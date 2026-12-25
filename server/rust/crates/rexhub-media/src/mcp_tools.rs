//! MCP 只读检索工具（media / av / web_search）与网络搜索设置。
//!
//! 原实现位于已删除的 `rexhub-ai` crate，仅保留 MCP 23 个只读工具依赖的部分；
//! 所有大模型 / 助手 / 翻译 / 对话预设能力均已移除。

use std::sync::OnceLock;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use regex::Regex;
use serde_json::{Map, Value, json};

use rexhub_core::error::ApiError;
use rexhub_core::http::HttpClientOptions;
use rexhub_core::response::{
    serde_error_to_rejection, validation_detail, validation_error_response,
};
use rexhub_core::settings::SettingsStore;
use rexhub_core::{ApiResult, CoreState};

use crate::MediaService;
use crate::util::{raw_json, wrap, wrap_message};

pub const WEB_SEARCH_KEY: &str = "web.search";
/// 兼容旧版本保存的配置键（仅读取回退，不再写入）。
pub const LEGACY_WEB_SEARCH_KEY: &str = "ai.webSearch";
const DEFAULT_WEB_SEARCH_PROVIDER: &str = "serper";
const DEFAULT_SEARXNG_BASE: &str = "http://192.168.2.38:8085";
const WEB_SEARCH_PROVIDER_VALUES: [&str; 3] = ["serper", "brave", "searxng"];

// ---------------------------------------------------------------------------
// 基础 helpers
// ---------------------------------------------------------------------------

fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        Some(other) => other.to_string(),
    }
}

fn py_int_opt(v: Option<&Value>) -> Option<i64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(if *b { 1 } else { 0 }),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Some(i)
            } else {
                n.as_f64().and_then(|f| {
                    if f.is_finite() && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                        Some(f.trunc() as i64)
                    } else {
                        None
                    }
                })
            }
        }
        Some(Value::String(s)) => {
            let t = s.trim();
            if let Ok(i) = t.parse::<i64>() {
                Some(i)
            } else {
                t.parse::<f64>().ok().and_then(|f| {
                    if f.is_finite() && f.fract() == 0.0 {
                        Some(f as i64)
                    } else {
                        None
                    }
                })
            }
        }
        _ => None,
    }
}

fn py_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn py_falsy(v: Option<&Value>) -> bool {
    !py_truthy(v)
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn err_detail_str(e: &ApiError) -> String {
    if let Some(s) = e.detail_str() {
        s.to_string()
    } else {
        e.detail.to_string()
    }
}

fn strip_val(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string().trim().to_string(),
    }
}

fn pick_strip(map: &Map<String, Value>, keys: &[&str]) -> String {
    for k in keys {
        let s = strip_val(map.get(*k));
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn api_key_hint(key: &str) -> String {
    let k = key.trim();
    let count = k.chars().count();
    if count == 0 {
        return String::new();
    }
    if count <= 10 {
        return "****".to_string();
    }
    let prefix: String = k.chars().take(4).collect();
    let suffix: Vec<char> = k.chars().skip(count - 4).collect();
    format!("{prefix}…{}", suffix.into_iter().collect::<String>())
}

fn card_id(source: &str, key: &str) -> String {
    format!("{source}:{key}")
}

struct CardSpec<'a> {
    source: &'a str,
    title: &'a str,
    open_payload: Value,
    subtitle: &'a str,
    meta: &'a str,
    cover: &'a str,
    score: Option<f64>,
    key: &'a str,
}

fn make_card(spec: CardSpec<'_>) -> Value {
    let payload = if spec.open_payload.is_object() {
        spec.open_payload
    } else {
        json!({})
    };
    let kid_raw = if !spec.key.is_empty() {
        spec.key.to_string()
    } else {
        let h = payload.get("hash").cloned().unwrap_or(Value::Null);
        let id = payload.get("id").cloned().unwrap_or(Value::Null);
        if !py_falsy(Some(&h)) {
            py_str(Some(&h))
        } else if !py_falsy(Some(&id)) {
            py_str(Some(&id))
        } else {
            spec.title.to_string()
        }
    };
    let kid: String = kid_raw.chars().take(80).collect();
    let title_trim = spec.title.trim();
    let mut row = Map::new();
    row.insert("id".into(), json!(card_id(spec.source, &kid)));
    row.insert("source".into(), json!(spec.source));
    row.insert(
        "title".into(),
        json!(if title_trim.is_empty() {
            kid.as_str()
        } else {
            title_trim
        }),
    );
    row.insert("subtitle".into(), json!(spec.subtitle.trim()));
    row.insert("meta".into(), json!(spec.meta.trim()));
    row.insert("cover".into(), json!(spec.cover.trim()));
    row.insert("open".into(), payload);
    if let Some(sc) = spec.score {
        let rounded = (sc * 1000.0).round() / 1000.0;
        row.insert("score".into(), json!(rounded));
    }
    Value::Object(row)
}

fn limit_arg(raw: Option<&Value>, default: i64, hi: i64) -> i64 {
    py_int_opt(raw).unwrap_or(default).clamp(1, hi)
}

fn ok_err(msg: impl Into<String>) -> Value {
    let m = msg.into();
    json!({"ok": false, "error": m, "cards": [], "total": 0})
}

fn pick_str(m: &Map<String, Value>, keys: &[&str]) -> String {
    for k in keys {
        if let Some(v) = m.get(*k)
            && py_truthy(Some(v))
        {
            return py_str(Some(v));
        }
    }
    String::new()
}

fn num_as_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

fn py_str_ref(v: &Value) -> String {
    py_str(Some(v))
}

// ---------------------------------------------------------------------------
// media / av 工具
// ---------------------------------------------------------------------------

fn split_media_id(raw: &str) -> (String, String, String) {
    let text = raw.trim();
    let mut source = "tmdb".to_string();
    let mut rest = text.to_string();
    if let Some((s, r)) = text.split_once(':') {
        let s_trim = s.trim();
        source = if s_trim.is_empty() {
            "tmdb".to_string()
        } else {
            s_trim.to_string()
        };
        rest = r.to_string();
    }
    let mut media_type = "movie".to_string();
    if let Some((kind, ident)) = rest.split_once('/')
        && (kind == "movie" || kind == "tv")
    {
        media_type = kind.to_string();
        rest = ident.to_string();
    }
    (source, rest, media_type)
}

async fn media_top_cast(svc: &MediaService, media_id: &str) -> Vec<Map<String, Value>> {
    if media_id.is_empty() {
        return Vec::new();
    }
    let (source, ident, media_type) = split_media_id(media_id);
    let detail = svc
        .mp_detail(&json!({"source": source, "ident": ident, "media_type": media_type}))
        .await;
    let Ok(detail) = detail else {
        return Vec::new();
    };
    let mut people = Vec::new();
    if let Some(arr) = detail.get("cast").and_then(Value::as_array) {
        for p in arr {
            let Some(pm) = p.as_object() else { continue };
            let name = py_str(pm.get("name")).trim().to_string();
            if name.is_empty() {
                continue;
            }
            let pid = py_str(pm.get("id")).trim().to_string();
            let full_pid = if pid.is_empty() {
                String::new()
            } else {
                format!("{source}:{pid}")
            };
            people.push(
                json!({"name": name, "id": full_pid})
                    .as_object()
                    .cloned()
                    .unwrap(),
            );
            if people.len() >= 5 {
                break;
            }
        }
    }
    people
}

pub async fn run_media_search(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let q = py_str(args.get("query")).trim().to_string();
    if q.is_empty() {
        return Ok(ok_err("空查询"));
    }
    let mut source = py_str(args.get("source")).trim().to_lowercase();
    if source.is_empty() {
        source = "tmdb".to_string();
    }
    if !matches!(source.as_str(), "tmdb" | "douban" | "bangumi" | "anilist") {
        source = "tmdb".to_string();
    }
    let limit = limit_arg(args.get("limit"), 6, 12) as usize;
    let data = match svc
        .mp_media_search(&json!({"source": source, "query": q, "page": 1}))
        .await
    {
        Ok(d) => d,
        Err(e) => {
            return Ok(json!({"ok": false, "error": err_detail_str(&e), "cards": [], "total": 0}));
        }
    };
    let raw_items: Vec<Value> = data
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let items: Vec<Value> = raw_items.into_iter().take(limit).collect();
    let mut cards = Vec::new();
    for it in &items {
        let Some(m) = it.as_object() else { continue };
        let mid = py_str(m.get("id")).trim().to_string();
        let title_raw = py_str(m.get("title")).trim().to_string();
        let title = if title_raw.is_empty() {
            mid.clone()
        } else {
            title_raw
        };
        let year = py_str(m.get("year")).trim().to_string();
        let media_type = pick_str(m, &["mediaType", "media_type"]).trim().to_string();
        let mut meta_parts = vec![year, media_type];
        if let Some(r) = num_as_f64(m.get("rating")) {
            meta_parts.push(format!("{r:.1}"));
        }
        let meta = meta_parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let cover = pick_str(m, &["posterUrl", "poster_url", "poster"]);
        let full_id = if mid.contains(':') {
            mid.clone()
        } else {
            format!("{source}:{mid}")
        };
        let subtitle_src = pick_str(m, &["originalTitle", "overview"]);
        let subtitle: String = subtitle_src.chars().take(40).collect();
        let mut item_obj = m.clone();
        item_obj.insert("id".into(), Value::String(full_id.clone()));
        cards.push(make_card(CardSpec {
            source: "media",
            title: &title,
            subtitle: &subtitle,
            meta: &meta,
            cover: &cover,
            score: None,
            key: &full_id,
            open_payload: json!({"kind": "media", "item": item_obj}),
        }));
    }

    let mut facts = Vec::new();
    if let Some(first) = items.first() {
        let mid = py_str(first.get("id")).trim().to_string();
        let full_id = if mid.contains(':') {
            mid
        } else {
            format!("{source}:{mid}")
        };
        let cast = media_top_cast(svc, &full_id).await;
        if !cast.is_empty() {
            let names: Vec<Value> = cast
                .iter()
                .map(|c| c.get("name").cloned().unwrap_or(Value::Null))
                .collect();
            let mut pids = Map::new();
            for c in &cast {
                let n = py_str(c.get("name"));
                let id = py_str(c.get("id"));
                if !id.is_empty() {
                    pids.insert(n, Value::String(id));
                }
            }
            facts.push(json!({
                "title": ({
                    let t = py_str(first.get("title"));
                    if t.is_empty() { q.clone() } else { t }
                }),
                "year": py_str(first.get("year")),
                "cast": names,
                "personIds": pids,
                "hint": "若用户要该片主演的其他作品，下一步用 media_person_works(person_id=影人ID)",
            }));
        }
    }
    let mut summary = format!("影视({source})「{q}」{} 条", cards.len());
    if let Some(f0) = facts.first()
        && let Some(arr) = f0.get("cast").and_then(Value::as_array)
    {
        let top3: Vec<String> = arr.iter().take(3).map(py_str_ref).collect();
        summary.push_str(&format!("；头条主演 {}", top3.join(", ")));
    }
    Ok(json!({
        "ok": true, "source": "media", "mode": source, "query": q, "total": cards.len(),
        "cards": cards, "facts": facts, "summary": summary,
    }))
}

pub async fn run_media_detail(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let raw_id = pick_str(&obj(args), &["media_id", "id"]).trim().to_string();
    if raw_id.is_empty() {
        return Ok(ok_err("缺少 media_id"));
    }
    let (source, ident, media_type) = split_media_id(&raw_id);
    let detail = match svc
        .mp_detail(&json!({"source": source, "ident": ident, "media_type": media_type}))
        .await
    {
        Ok(d) => d,
        Err(e) => {
            let msg = err_detail_str(&e);
            return Ok(
                json!({"ok": false, "error": msg, "cards": [], "total": 0, "summary": format!("影视详情失败：{msg}")}),
            );
        }
    };
    if !detail.is_object() || detail.as_object().map(|m| m.is_empty()).unwrap_or(true) {
        return Ok(json!({"ok": false, "error": "未找到影视详情", "cards": [], "total": 0}));
    }
    let full_id_raw = py_str(detail.get("id"));
    let full_id = if full_id_raw.is_empty() {
        raw_id.clone()
    } else {
        full_id_raw
    };
    let title = py_str(detail.get("title"));
    let mut cast_people = Vec::new();
    if let Some(arr) = detail.get("cast").and_then(Value::as_array) {
        for c in arr {
            let Some(cm) = c.as_object() else { continue };
            let pid = py_str(cm.get("id")).trim().to_string();
            let name = py_str(cm.get("name")).trim().to_string();
            if pid.is_empty() || name.is_empty() {
                continue;
            }
            let person_id = if pid.contains(':') {
                pid
            } else {
                format!("{source}:{pid}")
            };
            cast_people.push(json!({"name": name, "personId": person_id}));
            if cast_people.len() >= 8 {
                break;
            }
        }
    }
    let mut item = obj(&detail);
    item.insert("id".into(), Value::String(full_id.clone()));
    let query_title = if title.is_empty() {
        full_id.clone()
    } else {
        title.clone()
    };
    let overview: String = py_str(detail.get("overview")).chars().take(400).collect();
    let facts = json!({
        "title": title,
        "originalTitle": py_str(detail.get("originalTitle")),
        "year": py_str(detail.get("year")),
        "rating": detail.get("rating").cloned().unwrap_or(Value::Null),
        "runtime": detail.get("runtime").cloned().unwrap_or(Value::Null),
        "genres": detail.get("genres").cloned().filter(|v| py_truthy(Some(v))).unwrap_or_else(|| json!([])),
        "countries": detail.get("countries").cloned().filter(|v| py_truthy(Some(v))).unwrap_or_else(|| json!([])),
        "overview": overview,
        "imdbId": py_str(detail.get("imdbId")),
        "cast": cast_people,
    });
    let card = make_card(CardSpec {
        source: "media",
        title: &query_title,
        subtitle: &py_str(detail.get("originalTitle")),
        meta: &py_str(detail.get("year")),
        cover: &py_str(detail.get("posterUrl")),
        score: None,
        key: &full_id,
        open_payload: json!({"kind": "media", "item": item}),
    });
    Ok(json!({
        "ok": true, "source": "media", "mode": "detail", "query": query_title, "total": 1,
        "cards": [card], "facts": [facts], "summary": format!("影视详情「{query_title}」"),
    }))
}

pub async fn run_media_person_works(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let name = pick_str(&obj(args), &["name", "q"]).trim().to_string();
    let person_id = pick_str(&obj(args), &["person_id", "personId"])
        .trim()
        .to_string();
    if name.is_empty() && person_id.is_empty() {
        return Ok(
            json!({"ok": false, "error": "需要影人 ID（可从影视详情 castPeople 获得）", "cards": [], "total": 0}),
        );
    }
    let limit = limit_arg(args.get("limit"), 8, 12) as usize;
    if person_id.is_empty() {
        return Ok(json!({
            "ok": false,
            "error": format!("缺少影人 ID，请先 media_search 后从 castPeople 取 {name} 的 ID"),
            "cards": [], "total": 0,
            "summary": format!("暂无「{name}」的影人 ID"),
        }));
    }
    let (source, ident, _) = split_media_id(&person_id);
    let data = match svc
        .mp_person_credits(&json!({"source": source, "ident": ident, "page": 1}))
        .await
    {
        Ok(d) => d,
        Err(e) => {
            let err = err_detail_str(&e);
            return Ok(json!({"ok": false, "error": err, "cards": [], "total": 0, "summary": err}));
        }
    };
    if !data.is_object() {
        return Ok(json!({"ok": false, "error": "影人作品无数据", "cards": [], "total": 0}));
    }
    let dname = py_str(data.get("name"));
    let display = if !dname.is_empty() {
        dname
    } else if !name.is_empty() {
        name.clone()
    } else {
        person_id.clone()
    };
    let items: Vec<Value> = data
        .get("items")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(limit).cloned().collect())
        .unwrap_or_default();
    let mut cards = Vec::new();
    let mut titles = Vec::new();
    for it in &items {
        let Some(m) = it.as_object() else { continue };
        let mid = py_str(m.get("id")).trim().to_string();
        let t = py_str(m.get("title")).trim().to_string();
        let title = if t.is_empty() { mid.clone() } else { t };
        if !title.is_empty() {
            titles.push(Value::String(title.clone()));
        }
        let year = py_str(m.get("year")).trim().to_string();
        let media_type = pick_str(m, &["mediaType", "media_type"]).trim().to_string();
        let mut meta_parts = vec![year, media_type.clone()];
        if let Some(r) = num_as_f64(m.get("rating")) {
            meta_parts.push(format!("{r:.1}"));
        }
        let meta = meta_parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let cover = pick_str(m, &["posterUrl", "poster_url", "poster"]);
        let item_source_raw = py_str(m.get("source")).trim().to_string();
        let item_source = if !item_source_raw.is_empty() {
            item_source_raw
        } else if !source.is_empty() {
            source.clone()
        } else {
            "tmdb".to_string()
        };
        let item_type_raw = pick_str(m, &["mediaType", "media_type"]).trim().to_string();
        let item_type = if item_type_raw.is_empty() {
            "movie".to_string()
        } else {
            item_type_raw
        };
        let full_id = if mid.contains(':') {
            mid.clone()
        } else {
            format!("{item_source}:{item_type}/{mid}")
        };
        let key = if !full_id.is_empty() {
            full_id.clone()
        } else {
            format!("person-work:{title}")
        };
        let mut item_obj = m.clone();
        item_obj.insert("id".into(), Value::String(full_id.clone()));
        let sub: String = display.chars().take(40).collect();
        cards.push(make_card(CardSpec {
            source: "media",
            title: &title,
            subtitle: &sub,
            meta: &meta,
            cover: &cover,
            score: None,
            key: &key,
            open_payload: json!({"kind": "media", "item": item_obj}),
        }));
    }
    let works: Vec<Value> = titles.into_iter().take(8).collect();
    let query = if !name.is_empty() { name } else { person_id };
    Ok(json!({
        "ok": true, "source": "media", "mode": "person_works", "query": query, "total": cards.len(),
        "cards": cards, "facts": [{"person": display, "works": works}],
        "summary": format!("影人「{display}」作品 {} 部", cards.len()),
    }))
}

pub async fn run_av_search(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let q = py_str(args.get("query")).trim().to_string();
    if q.is_empty() {
        return Ok(ok_err("空查询"));
    }
    let kind_raw = py_str(args.get("type")).trim().to_lowercase();
    let kind = if kind_raw.is_empty() {
        "code".to_string()
    } else {
        kind_raw
    };
    let limit = limit_arg(args.get("limit"), 8, 12);
    let (rows, mode): (Vec<Value>, String) = if matches!(kind.as_str(), "code" | "movie" | "all") {
        match svc
            .fetch_movie_search(&json!({
                "q": q, "page": 1, "limit": limit, "cnsub": false, "filter_by": "all", "movie_type": "", "sort_by": "relevance",
            }))
            .await
        {
            Ok(data) => {
                let r = data
                    .get("items")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter(|it| it.is_object())
                            .map(|it| {
                                json!({
                                    "movieId": py_str(it.get("id")),
                                    "code": py_str(it.get("number")),
                                    "title": py_str(it.get("title")),
                                    "releaseDate": py_str(it.get("releaseDate")),
                                    "magnets": py_int_opt(it.get("magnetsCount")).unwrap_or(0),
                                    "cnsub": py_truthy(it.get("hasCnsub")),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (r, "movie".to_string())
            }
            Err(e) => {
                let msg = err_detail_str(&e);
                return Ok(json!({"ok": false, "error": msg, "cards": [], "total": 0, "summary": format!("AV 搜索失败：{msg}")}));
            }
        }
    } else {
        match svc
            .fetch_search(&json!({"q": q, "search_type": kind}))
            .await
        {
            Ok(data) => {
                let r = data
                    .get("items")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter(|it| it.is_object())
                            .map(|it| {
                                let k = pick_str(&obj(it), &["kind"]);
                                json!({
                                    "id": py_str(it.get("id")),
                                    "name": py_str(it.get("name")),
                                    "kind": if k.is_empty() { kind.clone() } else { k },
                                    "count": py_int_opt(it.get("count")).unwrap_or(0),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (r, kind.clone())
            }
            Err(e) => {
                let msg = err_detail_str(&e);
                return Ok(
                    json!({"ok": false, "error": msg, "cards": [], "total": 0, "summary": format!("AV 搜索失败：{msg}")}),
                );
            }
        }
    };
    Ok(json!({
        "ok": true, "source": "av", "mode": mode, "query": q, "total": rows.len(), "cards": [],
        "facts": [{"mode": mode, "results": rows}], "summary": format!("AV「{q}」{} 条", rows.len()),
    }))
}

fn hash_from_magnet(url: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r"urn:btih:([0-9a-fA-F]{32,40})").unwrap());
    re.captures(url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_lowercase())
        .unwrap_or_default()
}

pub async fn run_av_movie(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let mid = pick_str(&obj(args), &["movie_id", "id"]).trim().to_string();
    if mid.is_empty() {
        return Ok(ok_err("缺少 movie_id"));
    }
    let limit = limit_arg(args.get("limit"), 8, 12) as usize;
    let detail = match svc.fetch_movie_detail(&json!({"movie_id": mid})).await {
        Ok(d) => d,
        Err(e) => {
            let msg = err_detail_str(&e);
            return Ok(
                json!({"ok": false, "error": msg, "cards": [], "total": 0, "summary": format!("AV 详情失败：{msg}")}),
            );
        }
    };
    let mut magnets_out = Vec::new();
    let mut cards = Vec::new();
    if let Some(arr) = detail.get("magnets").and_then(Value::as_array) {
        for m in arr.iter().take(limit) {
            let Some(mm) = m.as_object() else { continue };
            let url = py_str(mm.get("url"));
            let h = hash_from_magnet(&url);
            let name = {
                let a = pick_str(mm, &["name", "title"]);
                if !a.is_empty() {
                    a
                } else {
                    let b = py_str(detail.get("number"));
                    if !b.is_empty() { b } else { mid.clone() }
                }
            };
            let size = py_str(
                mm.get("sizeText")
                    .filter(|v| py_truthy(Some(v)))
                    .or_else(|| mm.get("size")),
            );
            magnets_out.push(json!({"name": name, "size": size, "url": url}));
            if !h.is_empty() {
                let card_title = name.trim();
                cards.push(make_card(CardSpec {
                    source: "av",
                    title: card_title,
                    subtitle: &size,
                    meta: &py_str(detail.get("number")),
                    cover: "",
                    score: None,
                    key: &h,
                    open_payload: json!({"kind": "avMagnet", "hash": &h, "url": &url, "title": card_title}),
                }));
            }
        }
    }
    let actors: Vec<Value> = detail
        .get("actors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|a| a.get("name").map(|n| py_truthy(Some(n))).unwrap_or(false))
        .map(|a| json!({"name": py_str(a.get("name")), "id": py_str(a.get("id"))}))
        .take(8)
        .collect();
    let code = py_str(detail.get("number"));
    let title = py_str(detail.get("title"));
    let query = if !code.is_empty() {
        code.clone()
    } else if !title.is_empty() {
        title.clone()
    } else {
        mid.clone()
    };
    let total_m = magnets_out.len();
    let summary = format!("AV「{query}」种子 {total_m} 条");
    let movie_id_out = {
        let i = py_str(detail.get("id"));
        if i.is_empty() { mid } else { i }
    };
    let summary_text: String = py_str(detail.get("summary")).chars().take(300).collect();
    let resources_out: Vec<Value> = detail
        .get("resources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(6)
                .filter(|r| r.is_object())
                .map(|r| json!({"name": py_str(r.get("name")), "url": py_str(r.get("url"))}))
                .collect()
        })
        .unwrap_or_default();
    let facts = json!({
        "movieId": movie_id_out,
        "code": code,
        "title": title,
        "summary": summary_text,
        "releaseDate": py_str(detail.get("releaseDate")),
        "duration": detail.get("duration").cloned().unwrap_or(Value::Null),
        "score": detail.get("score").cloned().unwrap_or(Value::Null),
        "makers": detail.get("makers").filter(|v| py_truthy(Some(v))).cloned().unwrap_or_else(|| json!([])),
        "actors": actors,
        "tags": detail.get("tags").filter(|v| py_truthy(Some(v))).cloned().unwrap_or_else(|| json!([])),
        "magnets": magnets_out,
        "resources": resources_out,
    });
    let cards: Vec<Value> = cards.into_iter().take(limit).collect();
    Ok(json!({
        "ok": true, "source": "av", "mode": "movie", "query": query, "total": total_m,
        "cards": cards, "facts": [facts], "summary": summary,
    }))
}

pub async fn run_av_actor_works(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let aid = pick_str(&obj(args), &["actor_id", "id"]).trim().to_string();
    if aid.is_empty() {
        return Ok(ok_err("缺少 actor_id"));
    }
    let name = py_str(args.get("name")).trim().to_string();
    let limit = limit_arg(args.get("limit"), 10, 12);
    let page = py_int_opt(args.get("page").filter(|v| py_truthy(Some(v))))
        .unwrap_or(1)
        .clamp(1, 500);
    let data = match svc
        .fetch_browse(&json!({
            "category": "0", "group": "", "tag_id": "", "tag_ids": "", "actor_id": aid,
            "year": "", "main_filter": "", "month": "", "duration": "", "maker_id": "",
            "director_id": "", "list_id": "", "publisher_id": "", "series_id": "", "series_type": "",
            "sort_by": "release", "order_by": "desc", "page": page, "limit": limit,
        }))
        .await
    {
        Ok(d) => d,
        Err(e) => {
            let msg = err_detail_str(&e);
            return Ok(json!({"ok": false, "error": msg, "cards": [], "total": 0, "summary": format!("女优作品失败：{msg}")}));
        }
    };
    let rows: Vec<Value> = data
        .get("items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|it| it.is_object())
                .map(|it| {
                    json!({
                        "movieId": py_str(it.get("id")),
                        "code": py_str(it.get("number")),
                        "title": py_str(it.get("title")),
                        "releaseDate": py_str(it.get("releaseDate")),
                        "magnets": py_int_opt(it.get("magnetsCount")).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let label = if !name.is_empty() { name } else { aid.clone() };
    let n = rows.len();
    Ok(json!({
        "ok": true, "source": "av", "mode": "actor", "query": label, "page": page, "total": n, "cards": [],
        "facts": [{"actor": label, "actorId": aid, "page": page, "hasMore": py_truthy(data.get("hasMore")), "results": rows}],
        "summary": format!("「{label}」作品第 {page} 页 {n} 部"),
    }))
}

// ---------------------------------------------------------------------------
// web_search 工具
// ---------------------------------------------------------------------------

fn web_host(url: &str) -> String {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_lowercase))
        .unwrap_or_default();
    host.strip_prefix("www.")
        .map(str::to_string)
        .unwrap_or(host)
}

fn format_web_meta(snippet: &str) -> String {
    let text = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return String::new();
    }
    const LABELS: [&str; 12] = [
        "导演",
        "主演",
        "演员",
        "类型",
        "制片国家/地区",
        "制片国家",
        "地区",
        "上映日期",
        "片长",
        "年份",
        "评分",
        "评语",
    ];
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        let pat = LABELS
            .iter()
            .map(|l| regex::escape(l))
            .collect::<Vec<_>>()
            .join("|");
        Regex::new(&format!(r"({pat})\s*[:：]")).unwrap()
    });
    let mut clean = String::with_capacity(text.len() + 16);
    let mut cursor = 0usize;
    for m in re.find_iter(&text) {
        if m.start() < cursor {
            continue;
        }
        let mut ws_start = m.start();
        while ws_start > cursor {
            let ch = text[..ws_start].chars().next_back().unwrap_or(' ');
            if ch.is_whitespace() {
                ws_start -= ch.len_utf8();
            } else {
                break;
            }
        }
        clean.push_str(&text[cursor..ws_start]);
        let prev = if ws_start == 0 {
            None
        } else {
            text[..ws_start].chars().next_back()
        };
        if prev.is_some() && prev != Some('·') {
            clean.push_str(" · ");
        }
        let label = text[m.start()..m.end()]
            .trim_end()
            .trim_end_matches([':', '：'])
            .trim_end()
            .to_string();
        clean.push_str(&label);
        clean.push('：');
        cursor = m.end();
    }
    clean.push_str(&text[cursor..]);
    static LEAD_RE: OnceLock<Regex> = OnceLock::new();
    static DUP_RE: OnceLock<Regex> = OnceLock::new();
    let lead = LEAD_RE.get_or_init(|| Regex::new(r"^(?:\s*·\s*)+").unwrap());
    let dup = DUP_RE.get_or_init(|| Regex::new(r"(?:\s*·\s*){2,}").unwrap());
    let s = lead.replace(&clean, "");
    let s = dup.replace_all(&s, " · ");
    let s = s.trim_end_matches([' ', '·']).to_string();
    let s: String = s.chars().take(160).collect();
    s.trim_end_matches([' ', '·']).to_string()
}

async fn searxng_search(
    state: &CoreState,
    query: &str,
    base_url: &str,
    limit: usize,
) -> Result<Vec<Map<String, Value>>, String> {
    let root = base_url.trim_end_matches('/');
    let opts = HttpClientOptions::new()
        .with_timeout_secs(25)
        .with_connect_timeout_secs(8);
    let client = state.http.client(opts);
    let r = client
        .get(format!("{root}/search"))
        .query(&[("q", query), ("format", "json"), ("language", "zh-CN")])
        .send()
        .await
        .map_err(|e| rexhub_core::error::sanitize_reqwest_error(&e))?;
    let status = r.status();
    let body = r.bytes().await.unwrap_or_default();
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        let prev: String = text.chars().take(160).collect();
        return Err(format!("SearXNG {}: {prev}", status.as_u16()));
    }
    let data: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = data.get("results").and_then(Value::as_array) {
        for row in arr.iter().take(limit) {
            let Some(m) = row.as_object() else { continue };
            let url = py_str(m.get("url")).trim().to_string();
            if url.is_empty() {
                continue;
            }
            let title = py_str(m.get("title"));
            out.push(
                json!({
                    "title": if title.trim().is_empty() { url.clone() } else { title.trim().to_string() },
                    "url": url,
                    "snippet": pick_str(m, &["content", "snippet"]).trim(),
                })
                .as_object()
                .cloned()
                .unwrap(),
            );
        }
    }
    Ok(out)
}

async fn serper_search(
    state: &CoreState,
    query: &str,
    api_key: &str,
    limit: usize,
) -> Result<Vec<Map<String, Value>>, String> {
    let opts = HttpClientOptions::new()
        .with_timeout_secs(20)
        .with_connect_timeout_secs(8);
    let client = state.http.client(opts);
    let r = client
        .post("https://google.serper.dev/search")
        .header("X-API-KEY", api_key)
        .header("Content-Type", "application/json")
        .json(&json!({"q": query, "num": limit}))
        .send()
        .await
        .map_err(|e| rexhub_core::error::sanitize_reqwest_error(&e))?;
    let status = r.status();
    let body = r.bytes().await.unwrap_or_default();
    if status.as_u16() == 401 {
        return Err("Serper API Key 无效".to_string());
    }
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        let prev: String = text.chars().take(160).collect();
        return Err(format!("Serper {}: {prev}", status.as_u16()));
    }
    let data: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = data.get("organic").and_then(Value::as_array) {
        for row in arr.iter().take(limit) {
            let Some(m) = row.as_object() else { continue };
            out.push(
                json!({"title": py_str(m.get("title")), "url": py_str(m.get("link")), "snippet": py_str(m.get("snippet"))})
                    .as_object()
                    .cloned()
                    .unwrap(),
            );
        }
    }
    Ok(out)
}

async fn brave_search(
    state: &CoreState,
    query: &str,
    api_key: &str,
    limit: usize,
) -> Result<Vec<Map<String, Value>>, String> {
    let opts = HttpClientOptions::new()
        .with_timeout_secs(20)
        .with_connect_timeout_secs(8);
    let client = state.http.client(opts);
    let r = client
        .get("https://api.search.brave.com/res/v1/web/search")
        .header("Accept", "application/json")
        .header("X-Subscription-Token", api_key)
        .query(&[("q", query), ("count", &limit.to_string())])
        .send()
        .await
        .map_err(|e| rexhub_core::error::sanitize_reqwest_error(&e))?;
    let status = r.status();
    let body = r.bytes().await.unwrap_or_default();
    if status.as_u16() == 401 {
        return Err("Brave API Key 无效".to_string());
    }
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        let prev: String = text.chars().take(160).collect();
        return Err(format!("Brave {}: {prev}", status.as_u16()));
    }
    let data: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = data
        .get("web")
        .and_then(|w| w.get("results"))
        .and_then(Value::as_array)
    {
        for row in arr.iter().take(limit) {
            let Some(m) = row.as_object() else { continue };
            out.push(
                json!({"title": py_str(m.get("title")), "url": py_str(m.get("url")), "snippet": py_str(m.get("description"))})
                    .as_object()
                    .cloned()
                    .unwrap(),
            );
        }
    }
    Ok(out)
}

pub async fn run_web_search(svc: &MediaService, args: &Value) -> ApiResult<Value> {
    let cfg = resolve_web_search_config(&svc.inner.state.settings, true).await;
    if !py_truthy(cfg.get("enabled")) {
        return Ok(json!({
            "ok": false, "error": "网络搜索未启用", "cards": [], "total": 0,
            "summary": "请在 设置 → 网络搜索 中启用网络搜索",
        }));
    }
    let provider = py_str(cfg.get("provider")).trim().to_lowercase();
    let provider = if provider.is_empty() {
        "serper".to_string()
    } else {
        provider
    };
    let api_key = py_str(cfg.get("apiKey")).trim().to_string();
    let base_url = py_str(cfg.get("baseUrl"))
        .trim()
        .trim_end_matches('/')
        .to_string();
    if provider == "searxng" {
        if base_url.is_empty() {
            return Ok(json!({
                "ok": false, "error": "未配置 SearXNG 地址", "cards": [], "total": 0,
                "summary": "请填写 SearXNG 服务地址，例如 http://192.168.2.38:8085",
            }));
        }
    } else if api_key.is_empty() {
        return Ok(json!({
            "ok": false, "error": "未配置网络搜索 API Key", "cards": [], "total": 0,
            "summary": "未配置网络搜索 API Key",
        }));
    }
    let q = py_str(args.get("query")).trim().to_string();
    if q.is_empty() {
        return Ok(ok_err("空查询"));
    }
    let limit = limit_arg(args.get("limit"), 5, 8) as usize;
    let hits = match provider.as_str() {
        "searxng" => searxng_search(&svc.inner.state, &q, &base_url, limit).await,
        "brave" => brave_search(&svc.inner.state, &q, &api_key, limit).await,
        _ => serper_search(&svc.inner.state, &q, &api_key, limit).await,
    };
    let hits = match hits {
        Ok(h) => h,
        Err(e) => {
            return Ok(
                json!({"ok": false, "error": e, "cards": [], "total": 0, "summary": format!("网络搜索失败：{e}")}),
            );
        }
    };
    let mut cards = Vec::new();
    for h in &hits {
        let url = py_str(h.get("url")).trim().to_string();
        if url.is_empty() {
            continue;
        }
        let t = py_str(h.get("title")).trim().to_string();
        let title = if t.is_empty() { url.clone() } else { t };
        let snippet = format_web_meta(&py_str(h.get("snippet")));
        let host = web_host(&url);
        cards.push(make_card(CardSpec {
            source: "web",
            title: &title,
            subtitle: &host,
            meta: &snippet,
            cover: "",
            score: None,
            key: &url,
            open_payload: json!({"kind": "url", "url": url, "title": title}),
        }));
    }
    Ok(json!({
        "ok": true, "source": "web", "mode": provider, "query": q, "total": cards.len(),
        "cards": cards, "summary": format!("网络({provider})「{q}」{} 条", cards.len()),
    }))
}

// ---------------------------------------------------------------------------
// 网络搜索配置（/api/settings/web-search）
// ---------------------------------------------------------------------------

fn merge_web_search_stored(stored: &Map<String, Value>) -> Value {
    let api_key = pick_strip(stored, &["apiKey", "api_key"]);
    let mut provider = strip_val(stored.get("provider")).to_lowercase();
    if provider.is_empty() {
        provider = DEFAULT_WEB_SEARCH_PROVIDER.to_string();
    }
    if !WEB_SEARCH_PROVIDER_VALUES.contains(&provider.as_str()) {
        provider = DEFAULT_WEB_SEARCH_PROVIDER.to_string();
    }
    let raw_base = pick_strip(stored, &["baseUrl", "base_url"]);
    let base_url = if raw_base.is_empty() {
        if provider == "searxng" {
            DEFAULT_SEARXNG_BASE.to_string()
        } else {
            String::new()
        }
    } else {
        raw_base.trim_end_matches('/').to_string()
    };
    let enabled = stored
        .get("enabled")
        .map(|v| py_truthy(Some(v)))
        .unwrap_or(false);
    let configured = if provider == "searxng" {
        !base_url.is_empty()
    } else {
        !api_key.is_empty()
    };
    json!({
        "enabled": enabled,
        "provider": provider,
        "apiKey": api_key,
        "baseUrl": base_url,
        "configured": configured,
        "fromEnvKey": false,
        "fromEnvBase": false,
    })
}

async fn stored_web_search(store: &SettingsStore) -> Value {
    let cur = store.get_dict(WEB_SEARCH_KEY).await;
    if cur.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        cur
    } else {
        store.get_dict(LEGACY_WEB_SEARCH_KEY).await
    }
}

pub async fn resolve_web_search_config(store: &SettingsStore, include_secret: bool) -> Value {
    let raw = stored_web_search(store).await;
    let mut cfg = obj(&merge_web_search_stored(&obj(&raw)));
    if !include_secret {
        cfg.remove("apiKey");
    }
    Value::Object(cfg)
}

pub fn web_search_public_from(raw: &Map<String, Value>) -> Value {
    let cfg = obj(&merge_web_search_stored(raw));
    let key = cfg.get("apiKey").and_then(Value::as_str).unwrap_or("");
    json!({
        "enabled": cfg["enabled"],
        "provider": cfg["provider"],
        "baseUrl": cfg["baseUrl"],
        "configured": cfg["configured"],
        "fromEnv": false,
        "apiKeyHint": api_key_hint(key),
    })
}

pub async fn web_search_public(store: &SettingsStore) -> Value {
    let raw = stored_web_search(store).await;
    web_search_public_from(&obj(&raw))
}

async fn put_setting_with_ts(
    state: &CoreState,
    key: &str,
    value: Value,
) -> Result<Value, ApiError> {
    let saved = state.settings.put(key, value).await?;
    let updated_at: Option<String> =
        sqlx::query_scalar("SELECT updated_at FROM app_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&state.sqlite)
            .await
            .ok()
            .flatten();
    let mut out = obj(&saved);
    out.insert(
        "updated_at".into(),
        Value::String(updated_at.unwrap_or_else(rexhub_core::settings::now_iso_utc)),
    );
    Ok(Value::Object(out))
}

struct WebSearchBody {
    map: Map<String, Value>,
    errors: Vec<Value>,
}

impl WebSearchBody {
    fn from_bytes(bytes: &Bytes) -> Result<Self, Response> {
        let v: Value = serde_json::from_slice(bytes)
            .map_err(|e| serde_error_to_rejection(&e).into_response())?;
        match v {
            Value::Object(map) => Ok(Self {
                map,
                errors: Vec::new(),
            }),
            _ => {
                let loc = vec!["body".to_string()];
                let etype = "model_attributes_type";
                let msg = "Input should be a valid dictionary or object to extract fields from";
                let detail = validation_detail(etype, &loc, msg, None, None);
                Err(validation_error_response(
                    &detail,
                    vec![json!({"loc": loc, "type": etype, "msg": msg})],
                ))
            }
        }
    }

    fn push_err(&mut self, key: &str, etype: &str, msg: &str) {
        self.errors.push(json!({
            "loc": ["body", key],
            "type": etype,
            "msg": msg,
        }));
    }

    fn lookup(&self, keys: &[&str]) -> Option<&Value> {
        for k in keys {
            if let Some(v) = self.map.get(*k) {
                return Some(v);
            }
        }
        None
    }

    fn opt_str(&mut self, keys: &[&str]) -> Option<String> {
        let matched = keys.iter().copied().find(|k| self.map.contains_key(*k));
        let label = matched.unwrap_or(keys[0]);
        match self.lookup(keys) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => {
                self.push_err(label, "string_type", "Input should be a valid string");
                None
            }
        }
    }

    fn opt_bool(&mut self, keys: &[&str]) -> Option<bool> {
        match self.lookup(keys) {
            None | Some(Value::Null) => None,
            Some(v) => match lax_bool(v) {
                Some(b) => Some(b),
                None => {
                    self.push_err(
                        keys[0],
                        "bool_type",
                        "Input should be a valid boolean, unable to interpret input",
                    );
                    None
                }
            },
        }
    }

    fn finish(self) -> Result<Map<String, Value>, Response> {
        if self.errors.is_empty() {
            Ok(self.map)
        } else {
            let first = &self.errors[0];
            let etype = first["type"].as_str().unwrap_or("");
            let msg = first["msg"].as_str().unwrap_or("");
            let loc: Vec<String> = first["loc"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| x.as_str().unwrap_or("").to_string())
                        .collect()
                })
                .unwrap_or_default();
            let detail = validation_detail(etype, &loc, msg, None, None);
            Err(validation_error_response(&detail, self.errors))
        }
    }
}

fn lax_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => {
            let f = n.as_f64()?;
            if f == 0.0 {
                Some(false)
            } else if f == 1.0 {
                Some(true)
            } else {
                None
            }
        }
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
            "0" | "false" | "f" | "no" | "n" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

async fn require_web_search_admin(svc: &MediaService, headers: &HeaderMap) -> Result<(), Response> {
    let user = svc
        .inner
        .state
        .auth
        .require_session_with(headers, "未登录")
        .await
        .map_err(|e| e.into_response())?;
    if !user.is_admin {
        return Err(ApiError::forbidden("需要管理员权限").into_response());
    }
    Ok(())
}

pub fn settings_router() -> Router<MediaService> {
    Router::new().route(
        "/api/settings/web-search",
        get(get_web_search).put(put_web_search),
    )
}

async fn get_web_search(State(svc): State<MediaService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_web_search_admin(&svc, &headers).await {
        return r;
    }
    raw_json(wrap(web_search_public(&svc.inner.state.settings).await))
}

async fn put_web_search(
    State(svc): State<MediaService>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_web_search_admin(&svc, &headers).await {
        return r;
    }
    let mut v = match WebSearchBody::from_bytes(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let enabled = v.opt_bool(&["enabled"]);
    let provider_in = v.opt_str(&["provider"]);
    let api_key_in = v.opt_str(&["apiKey", "api_key"]);
    let base_url_in = v.opt_str(&["baseUrl", "base_url"]);
    if let Err(r) = v.finish() {
        return r;
    }
    let state = &svc.inner.state;
    let prev = stored_web_search(&state.settings).await;
    let prev_obj = obj(&prev);
    let prev_key = strip_val(prev_obj.get("apiKey").or_else(|| prev_obj.get("api_key")));
    let next_key = api_key_in.as_deref().unwrap_or("").trim().to_string();
    let prev_base = strip_val(prev_obj.get("baseUrl").or_else(|| prev_obj.get("base_url")))
        .trim_end_matches('/')
        .to_string();
    let provider_raw = provider_in
        .filter(|s| !s.is_empty())
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| strip_val(prev_obj.get("provider")).to_lowercase());
    let mut prev_provider = strip_val(prev_obj.get("provider")).trim().to_lowercase();
    if !WEB_SEARCH_PROVIDER_VALUES.contains(&prev_provider.as_str()) {
        prev_provider = DEFAULT_WEB_SEARCH_PROVIDER.to_string();
    }
    let mut provider = if provider_raw.is_empty() {
        prev_provider.clone()
    } else {
        provider_raw
    };
    if !WEB_SEARCH_PROVIDER_VALUES.contains(&provider.as_str()) {
        provider = DEFAULT_WEB_SEARCH_PROVIDER.to_string();
    }
    let provider_changed = provider != prev_provider;
    let key_out = if !next_key.is_empty() {
        next_key
    } else if provider_changed {
        if provider == "searxng" {
            String::new()
        } else {
            return ApiError::bad_request("请填写当前服务商的 API Key").into_response();
        }
    } else {
        prev_key
    };
    let base_out = match &base_url_in {
        Some(b) => b.trim().trim_end_matches('/').to_string(),
        None if provider_changed => String::new(),
        None => prev_base,
    };
    let next_cfg = json!({
        "enabled": enabled.unwrap_or_else(|| prev_obj.get("enabled").map(|v| py_truthy(Some(v))).unwrap_or(false)),
        "provider": provider,
        "apiKey": key_out,
        "baseUrl": base_out,
    });
    let saved = match put_setting_with_ts(state, WEB_SEARCH_KEY, next_cfg).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let mut data = obj(&web_search_public_from(&obj(&saved)));
    if let Some(ts) = saved.get("updated_at") {
        data.insert("updated_at".into(), ts.clone());
    }
    raw_json(wrap_message(Value::Object(data), "saved"))
}
