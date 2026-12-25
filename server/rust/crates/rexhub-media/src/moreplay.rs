use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use http_body_util::BodyExt;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use axum::body::Bytes as AxBytes;
use rexhub_core::serde_util::QueryMap;
use rexhub_core::{ApiError, CoreState};

use crate::MediaService;
use crate::util::{
    b_bool, b_f64_opt, b_str, b_str_list, body_obj, normalize_base, py_str, py_truthy, q_i64,
    q_str, raw_json, session_user, wrap, wrap_message,
};

const MOREPLAY_KEY: &str = "moreplay";
const PLAY_CACHE_TTL: u64 = 900;
const MAX_SITE_SOURCES: usize = 6;
const MAX_PER_DRIVE: usize = 2;
const DRIVE_KEYS: [&str; 10] = [
    "百度", "115", "夸克", "uc", "天翼", "阿里", "迅雷", "123", "移动", "pikpak",
];

pub async fn get_config(store: &rexhub_core::SettingsStore) -> Value {
    let (raw, mut view) =
        crate::moviepilot::read_service(store, MOREPLAY_KEY, 15.0, 5.0, 120.0).await;
    let base = view.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    view["baseUrl"] = json!(normalize_base(base));
    let search_site = raw
        .get("searchSite")
        .filter(|v| py_truthy(v))
        .map(|v| py_str(Some(v)))
        .unwrap_or_default()
        .trim()
        .to_string();
    view["searchSite"] = json!(search_site);
    let mut sites = clean_search_sites(raw.get("searchSites"));
    if sites.is_empty() && !search_site.is_empty() {
        sites.push(Value::String(search_site));
    }
    view["searchSites"] = Value::Array(sites);
    view
}

fn clean_search_sites(raw: Option<&Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for v in crate::util::first_arr_str(raw) {
        let sid = if py_truthy(v) {
            py_str(Some(v))
        } else {
            String::new()
        }
        .trim()
        .to_string();
        if !sid.is_empty() && !out.iter().any(|x: &Value| x.as_str() == Some(sid.as_str())) {
            out.push(Value::String(sid));
        }
        if out.len() >= 3 {
            break;
        }
    }
    out
}

fn title_extra_ok(extra: &str) -> bool {
    static SEASON_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^第[一二三四五六七八九十0-9]+季$").unwrap());
    static YEAR_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^(19|20)\d{2}$").unwrap());
    if SEASON_RE.is_match(extra) || YEAR_RE.is_match(extra) {
        return true;
    }
    const MARKERS: [&str; 20] = [
        "导演剪辑版",
        "加长版",
        "完整版",
        "未删减",
        "国语版",
        "粤语版",
        "国语",
        "粤语",
        "臻彩",
        "蓝光",
        "高清",
        "杜比",
        "双语",
        "中字",
        "remux",
        "4k",
        "hdr",
        "dv",
        "hd",
        "tc",
    ];
    let mut rest = extra;
    while !rest.is_empty() {
        if let Some(marker) = MARKERS.iter().find(|m| rest.starts_with(**m)) {
            rest = &rest[marker.len()..];
        } else {
            return false;
        }
    }
    true
}

fn norm_title(value: &Value) -> String {
    py_str(Some(value))
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(c))
        .collect()
}

fn title_match(name: &Value, title: &str) -> bool {
    let left = norm_title(name);
    let right = norm_title(&Value::String(title.to_string()));
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    if let Some(extra) = left.strip_prefix(&right) {
        return title_extra_ok(extra);
    }
    false
}

fn episode_token(group: &str, is_tv: bool, season: i64, episode: i64) -> String {
    static SE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)S(\d{1,2})\s*[-_]?\s*E(\d{1,2})").unwrap());
    static EP: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"第\s*0*(\d{1,3})\s*集").unwrap());
    let items: Vec<&str> = group.split('#').filter(|s| !s.is_empty()).collect();
    if items.is_empty() {
        return String::new();
    }
    let after_dollar = |s: &str| {
        s.split_once('$')
            .map(|(_, t)| t.to_string())
            .unwrap_or_default()
    };
    if !is_tv {
        return after_dollar(items[0]);
    }
    let mut explicit = false;
    for item in &items {
        let label = item.split('$').next().unwrap_or("");
        if let Some(c) = SE.captures(label) {
            explicit = true;
            let s = c[1].parse::<i64>().unwrap_or(-1);
            let e = c[2].parse::<i64>().unwrap_or(-1);
            if s == season && e == episode {
                return after_dollar(item);
            }
        }
    }
    if explicit {
        return String::new();
    }
    static CN_SEASON: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"第\s*0*(\d{1,3})\s*季").unwrap());
    let mut has_cn_season_label = false;
    let mut season_matched_group = false;
    for item in &items {
        let label = item.split('$').next().unwrap_or("");
        if let Some(sc) = CN_SEASON.captures(label) {
            has_cn_season_label = true;
            let s = sc[1].parse::<i64>().unwrap_or(-1);
            if s != season {
                continue;
            }
            season_matched_group = true;
            if let Some(c) = EP.captures(label)
                && c[1].parse::<i64>().ok() == Some(episode)
            {
                return after_dollar(item);
            }
        }
    }
    if has_cn_season_label {
        if season_matched_group && episode > 0 {
            let group_items: Vec<&&str> = items
                .iter()
                .filter(|it| {
                    let l = it.split('$').next().unwrap_or("");
                    CN_SEASON
                        .captures(l)
                        .and_then(|c| c[1].parse::<i64>().ok())
                        .map(|s| s == season)
                        .unwrap_or(false)
                })
                .collect();
            if (episode as usize) <= group_items.len() {
                let it = group_items[(episode - 1) as usize];
                return after_dollar(it);
            }
        }
        return String::new();
    }
    for item in &items {
        let label = item.split('$').next().unwrap_or("");
        if let Some(c) = EP.captures(label)
            && c[1].parse::<i64>().ok() == Some(episode)
        {
            return after_dollar(item);
        }
    }
    if episode > 0 && (episode as usize) <= items.len() {
        return after_dollar(items[(episode - 1) as usize]);
    }
    String::new()
}

fn play_tokens(detail: &Value, is_tv: bool, season: i64, episode: i64) -> Vec<(String, String)> {
    let from = py_str(detail.get("vod_play_from"));
    let sources: Vec<&str> = from.split("$$$").collect();
    let url_str = py_str(detail.get("vod_play_url"));
    let mut out = Vec::new();
    for (index, group) in url_str.split("$$$").enumerate() {
        let token = episode_token(group, is_tv, season, episode);
        if !token.is_empty() {
            let label = sources.get(index).copied().unwrap_or("猫源");
            out.push((label.to_string(), token));
        }
    }
    out
}

fn strip_parens(label: &str) -> String {
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"（[^）]*）|\([^)]*\)").unwrap());
    RE.replace_all(label, "").trim().to_string()
}

fn drive_of(label: &str) -> String {
    let low = label.to_lowercase();
    for key in DRIVE_KEYS {
        if low.contains(key) {
            return key.to_string();
        }
    }
    strip_parens(label)
}

fn pick_tokens(tokens: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut picked = Vec::new();
    let mut seen = HashSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (label, token) in tokens {
        let low = label.to_lowercase();
        if ["极速", "转码", "m3u8"].iter().any(|m| low.contains(m)) {
            continue;
        }
        let base = strip_parens(&label);
        if !seen.insert(base) {
            continue;
        }
        let drive = drive_of(&label);
        if counts.get(&drive).copied().unwrap_or(0) >= MAX_PER_DRIVE {
            continue;
        }
        *counts.entry(drive).or_insert(0) += 1;
        picked.push((label, token));
        if picked.len() >= MAX_SITE_SOURCES {
            break;
        }
    }
    picked
}

fn remaining_secs(deadline: Instant, cap: f64) -> f64 {
    deadline
        .saturating_duration_since(Instant::now())
        .as_secs_f64()
        .max(0.5)
        .min(cap)
}

fn moreplay_client(_state: &CoreState, timeout: f64, follow: bool) -> reqwest::Client {
    // 独立建连（不复用空闲连接）：同一站点源并发解析多个播放 token 时，
    // 避免 reqwest/hyper 默认连接池把突发请求排到同一条 HTTP/1 连接上串行等待。
    let redirect_policy = if follow {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::none()
    };
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(timeout.ceil().max(1.0) as u64))
        .connect_timeout(Duration::from_secs(10))
        .redirect(redirect_policy)
        .build()
        .unwrap_or_default()
}

async fn load_sites(
    inner: &crate::MediaInner,
    base: &str,
    timeout: f64,
    force: bool,
) -> Result<Vec<Value>, String> {
    let key = format!("moreplay-sites:{base}");
    if !force && let Some(hit) = inner.moreplay_sites_cache.get(&key, 300).await {
        return Ok(crate::util::first_arr_str(Some(&hit)).to_vec());
    }
    let client = moreplay_client(&inner.state, timeout, false);
    let resp = client
        .get(format!("{base}/t4/config.json"))
        .send()
        .await
        .map_err(|e| rexhub_core::error::sanitize_reqwest_error(&e))?;
    if resp.status().as_u16() >= 400 {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| rexhub_core::error::sanitize_reqwest_error(&e))?;
    let raw = payload
        .get("sites")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let allowed: Option<HashSet<String>> =
        match client.get(format!("{base}/bridge/catalog")).send().await {
            Ok(r) => match r.json::<Value>().await {
                Ok(v) if v.is_object() => Some(
                    crate::util::first_arr_str(v.get("sites"))
                        .iter()
                        .filter(|s| {
                            s.get("searchable").map(py_truthy).unwrap_or(false)
                                && !s.get("utility").map(py_truthy).unwrap_or(false)
                                && s.get("status").and_then(Value::as_str) == Some("ready")
                        })
                        .map(|s| py_str(s.get("id")))
                        .collect(),
                ),
                _ => None,
            },
            _ => None,
        };
    let mut sites = Vec::new();
    for row in raw {
        let api = py_str(row.get("api")).trim().to_string();
        let sid = url::Url::parse(&api)
            .ok()
            .and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "site")
                    .map(|(_, v)| v.to_string())
            })
            .unwrap_or_default();
        if api.is_empty()
            || sid.is_empty()
            || !row.get("searchable").map(py_truthy).unwrap_or(false)
        {
            continue;
        }
        if let Some(set) = &allowed
            && !set.contains(&sid)
        {
            continue;
        }
        let name = {
            let n = py_str(row.get("name"));
            if n.is_empty() { sid.clone() } else { n }
        };
        if ["｜首页", "日期:", "配置｜"]
            .iter()
            .any(|m| name.contains(m))
        {
            continue;
        }
        sites.push(json!({"id": sid, "name": name}));
    }
    inner
        .moreplay_sites_cache
        .put(key, Value::Array(sites.clone()), 32)
        .await;
    Ok(sites)
}

async fn resolve_play(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    timeout: f64,
) -> Option<(String, Vec<(String, String)>)> {
    let url = format!("{base}/t4/vod?play={}", crate::util::quote_plus(token));
    let resp = client
        .get(&url)
        .timeout(Duration::from_secs_f64(timeout.max(0.5)))
        .send()
        .await
        .ok()?;
    if resp.status().as_u16() >= 400 {
        return None;
    }
    let payload: Value = resp.json().await.ok()?;
    let url = py_str(payload.get("url")).trim().to_string();
    let mut headers = Vec::new();
    if let Some(obj) = payload.get("header").and_then(Value::as_object) {
        for (k, v) in obj {
            if py_truthy(v) {
                headers.push((k.clone(), py_str(Some(v))));
            }
        }
    }
    Some((url, headers))
}

#[allow(clippy::too_many_arguments)]
async fn collect_site(
    client: reqwest::Client,
    inner: &crate::MediaInner,
    base: &str,
    site: &Value,
    params: SiteParams,
    deadline: Instant,
    timeout: f64,
    emit_tx: &tokio::sync::mpsc::UnboundedSender<Value>,
) {
    let title = params.title.as_str();
    let year = params.year.as_str();
    let is_tv = params.is_tv;
    let season = params.season;
    let ep = params.episode;
    let sid = py_str(site.get("id"));
    let sname = py_str(site.get("name"));
    let api = format!("{base}/t4/vod?site={sid}");
    let search_url = format!("{api}&wd={}", crate::util::quote_plus(title));
    let Ok(resp) = client
        .get(&search_url)
        .timeout(Duration::from_secs_f64(remaining_secs(deadline, timeout)))
        .send()
        .await
    else {
        return;
    };
    if resp.status().as_u16() >= 400 {
        return;
    }
    let Ok(payload) = resp.json::<Value>().await else {
        return;
    };
    let mut matched: Vec<Value> = crate::util::first_arr_str(payload.get("list"))
        .iter()
        .filter(|row| {
            row.is_object() && title_match(row.get("vod_name").unwrap_or(&Value::Null), title) && {
                let vy = py_str(row.get("vod_year")).trim().to_string();
                year.is_empty() || vy.is_empty() || vy == year
            }
        })
        .cloned()
        .collect();
    if matched.is_empty() {
        return;
    }
    let target_norm = norm_title(&Value::String(title.to_string()));
    matched.sort_by_key(|row| {
        if norm_title(row.get("vod_name").unwrap_or(&Value::Null)) == target_norm {
            0
        } else {
            1
        }
    });
    let vod_id = py_str(matched[0].get("vod_id")).trim().to_string();
    if vod_id.is_empty() {
        return;
    }
    let detail_url = format!("{api}&ac=detail&ids={}", crate::util::quote_plus(&vod_id));
    let Ok(dresp) = client
        .get(&detail_url)
        .timeout(Duration::from_secs_f64(remaining_secs(deadline, timeout)))
        .send()
        .await
    else {
        return;
    };
    if dresp.status().as_u16() >= 400 {
        return;
    }
    let Ok(detail_payload) = dresp.json::<Value>().await else {
        return;
    };
    // Python `_fetch_detail`: `rows[0] if isinstance(rows, list) and rows else {}`.
    let detail = detail_payload
        .get("list")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let vod_name = {
        let n = py_str(detail.get("vod_name"));
        if n.is_empty() {
            py_str(matched[0].get("vod_name"))
        } else {
            n
        }
    };
    let tokens = pick_tokens(play_tokens(&detail, is_tv, season, ep));
    if tokens.is_empty() {
        return;
    }
    // Emit each resolved line immediately in completion order (Python asyncio.wait FIRST_COMPLETED).
    let mut futs: FuturesUnordered<_> = tokens
        .into_iter()
        .map(|(label, token)| {
            let client = client.clone();
            let base = base.to_string();
            async move {
                let rem = remaining_secs(deadline, timeout);
                let res = resolve_play(&client, &base, &token, rem).await;
                (label, token, res)
            }
        })
        .collect();
    while let Some((label, token, res)) = futs.next().await {
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            break;
        }
        let Some((url, headers)) = res else {
            continue;
        };
        if url.is_empty() || url.to_lowercase().contains(".m3u8") {
            continue;
        }
        let key = hex::encode(Sha1::digest(token.as_bytes()))[..24].to_string();
        let header_obj: Map<String, Value> =
            headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        inner
            .moreplay_play_cache
            .put(key.clone(), json!({"url": url, "headers": header_obj}), 512)
            .await;
        let item = json!({
            "addon": sname, "addonSlug": sid, "name": label, "title": format!("{vod_name} · {label}"),
            "url": format!("/api/media/moreplay-proxy?key={key}"), "externalUrl": "", "infoHash": "",
            "fileIdx": null, "filename": vod_name, "size": null, "kind": "moreplay", "playable": true,
        });
        if emit_tx
            .send(json!({"type": "site", "site": sname, "siteId": sid, "streams": [item]}))
            .is_err()
        {
            return;
        }
    }
}

#[derive(Clone)]
struct SiteParams {
    title: String,
    year: String,
    is_tv: bool,
    season: i64,
    episode: i64,
}

async fn attempt_sites(
    inner: &crate::MediaInner,
    cfg: &Value,
) -> Result<(Vec<Value>, Vec<String>), String> {
    let base = py_str(cfg.get("baseUrl"));
    let timeout = cfg
        .get("timeoutSec")
        .and_then(Value::as_f64)
        .unwrap_or(15.0)
        .clamp(10.0, 20.0);
    let sites = load_sites(inner, &base, timeout, false).await?;
    if sites.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let by_id: HashMap<String, Value> = sites
        .iter()
        .map(|s| (py_str(s.get("id")), s.clone()))
        .collect();
    let mut attempts = Vec::new();
    for v in crate::util::first_arr_str(cfg.get("searchSites")) {
        let id = py_str(Some(v));
        if let Some(s) = by_id.get(&id) {
            attempts.push(s.clone());
        }
        if attempts.len() >= 3 {
            break;
        }
    }
    if attempts.is_empty() {
        attempts = sites.into_iter().take(3).collect();
    }
    let tried = attempts.iter().map(|s| py_str(s.get("name"))).collect();
    Ok((attempts, tried))
}

fn ndjson(event: &Value) -> Bytes {
    Bytes::from(format!(
        "{}\n",
        serde_json::to_string(event).unwrap_or_else(|_| "{}".into())
    ))
}

struct WorkerTasks(Vec<tokio::task::JoinHandle<()>>);

impl Drop for WorkerTasks {
    fn drop(&mut self) {
        for h in &self.0 {
            h.abort();
        }
    }
}

fn live_body(svc: MediaService, cfg: Value, params: SiteParams) -> axum::body::Body {
    let stream = async_stream::stream! {
        if !cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            yield Ok::<Bytes, Infallible>(ndjson(&json!({"type": "done", "reason": "MorePlay 未启用", "tried": []})));
            return;
        }
        if py_str(cfg.get("baseUrl")).is_empty() {
            yield Ok::<Bytes, Infallible>(ndjson(&json!({"type": "done", "reason": "MorePlay 未配置服务地址", "tried": []})));
            return;
        }
        let (attempts, tried) = match attempt_sites(&svc.inner, &cfg).await {
            Ok((a, _t)) if a.is_empty() => {
                yield Ok::<Bytes, Infallible>(ndjson(&json!({"type": "done", "reason": "MorePlay 没有可搜索站点", "tried": []})));
                return;
            }
            Ok(v) => v,
            Err(e) => {
                yield Ok::<Bytes, Infallible>(ndjson(&json!({"type": "done", "reason": format!("读取猫源站点失败: {e}"), "tried": []})));
                return;
            }
        };
        let base = py_str(cfg.get("baseUrl"));
        let timeout = cfg.get("timeoutSec").and_then(Value::as_f64).unwrap_or(15.0).clamp(10.0, 20.0);
        let deadline = Instant::now() + Duration::from_secs(30);
        let client = moreplay_client(&svc.inner.state, timeout.max(1.0), true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let mut tasks = WorkerTasks(Vec::new());
        for site in attempts {
            let tx_c = tx.clone();
            let inner_c = svc.inner.clone();
            let client_c = client.clone();
            let base_c = base.clone();
            let site_params = params.clone();
            tasks.0.push(tokio::spawn(async move {
                let inner_ref = inner_c.as_ref();
                collect_site(client_c, inner_ref, &base_c, &site, site_params, deadline, timeout, &tx_c).await;
            }));
        }
        drop(tx);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { break; }
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Some(event)) => yield Ok::<Bytes, Infallible>(ndjson(&event)),
                _ => break,
            }
        }
        yield Ok::<Bytes, Infallible>(ndjson(&json!({"type": "done", "tried": tried})));
    };
    axum::body::Body::from_stream(stream)
}

pub fn router() -> Router<MediaService> {
    Router::new()
        .route(
            "/api/settings/moreplay",
            get(get_settings_h).put(put_settings_h),
        )
        .route("/api/moreplay/test", post(test_h))
        .route("/api/moreplay/sites", get(sites_h))
        .route("/api/media/moreplay-proxy", get(proxy_h))
        .route("/api/media/moreplay/streams", get(streams_h))
        .route("/api/media/moreplay/streams/live", get(live_h))
}

async fn more_session(svc: &MediaService, headers: &axum::http::HeaderMap) -> Result<(), Response> {
    session_user(&svc.inner.state, headers)
        .await
        .map(|_| ())
        .map_err(|e| e.into_response())
}
async fn more_admin(svc: &MediaService, headers: &axum::http::HeaderMap) -> Result<(), Response> {
    // Python 这里调用 app.auth.routes.require_admin（401 "未登录"、403 "需要管理员权限"）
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

fn validate_config(v: &Value) -> Result<Value, Response> {
    let o = body_obj(v)?;
    Ok(json!({
        "enabled": b_bool(o, "enabled", true)?,
        "baseUrl": b_str(o, "baseUrl", "", None, Some(300))?,
        "timeoutSec": b_f64_opt(o, "timeoutSec", Some(15.0), 5.0, 120.0)?.unwrap_or(15.0),
        "searchSite": b_str(o, "searchSite", "", None, Some(80))?,
        "searchSites": b_str_list(o, "searchSites")?,
    }))
}

async fn get_settings_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
) -> Response {
    crate::resp_try!(more_session(&svc, &headers).await);
    raw_json(wrap(get_config(&svc.inner.state.settings).await))
}

async fn put_settings_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    body: AxBytes,
) -> Response {
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let b = crate::resp_try!(validate_config(&body_val));
    crate::resp_try!(more_admin(&svc, &headers).await);
    let base = normalize_base(b.get("baseUrl").and_then(Value::as_str).unwrap_or(""));
    if base.is_empty() {
        return ApiError::bad_request("地址需为 http(s):// 开头的有效地址").into_response();
    }
    let enabled = b.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let timeout = b.get("timeoutSec").and_then(Value::as_f64).unwrap_or(15.0);
    let mut ordered: Vec<Value> = Vec::new();
    for v in crate::util::first_arr_str(b.get("searchSites")) {
        let s = py_str(Some(v)).trim().to_string();
        if !s.is_empty() && !ordered.iter().any(|x| x.as_str() == Some(s.as_str())) {
            ordered.push(json!(s));
        }
        if ordered.len() >= 3 {
            break;
        }
    }
    if ordered.is_empty() {
        let single = b
            .get("searchSite")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !single.is_empty() {
            ordered.push(json!(single));
        }
    }
    let first_site = ordered
        .first()
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let res = svc.inner.state.settings.update(MOREPLAY_KEY, move |_| {
        json!({"enabled": enabled, "baseUrl": base, "timeoutSec": timeout, "searchSite": first_site, "searchSites": ordered})
    }).await;
    if let Err(e) = res {
        return e.into_response();
    }
    // 配置变更后清空站点缓存，确保立即切换到新地址/新站源（播放缓存保留，避免打断正在播放的线路）。
    svc.inner.moreplay_sites_cache.clear().await;
    raw_json(wrap_message(
        get_config(&svc.inner.state.settings).await,
        "saved",
    ))
}

async fn test_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    body: AxBytes,
) -> Response {
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let o = crate::resp_try!(body_obj(&body_val));
    let base_in = crate::resp_try!(b_str(o, "baseUrl", "", None, Some(300)));
    let timeout_draft = crate::resp_try!(b_f64_opt(o, "timeoutSec", None, 5.0, 120.0));
    crate::resp_try!(more_admin(&svc, &headers).await);
    let prev = get_config(&svc.inner.state.settings).await;
    let base = if !base_in.trim().is_empty() {
        let b = normalize_base(base_in.trim());
        if b.is_empty() {
            return ApiError::bad_request("地址需为 http(s):// 开头的有效地址").into_response();
        }
        b
    } else {
        py_str(prev.get("baseUrl"))
    };
    if base.is_empty() {
        return ApiError::bad_request("请填写服务地址").into_response();
    }
    let timeout = timeout_draft
        .or_else(|| prev.get("timeoutSec").and_then(Value::as_f64))
        .unwrap_or(15.0);
    let client = moreplay_client(&svc.inner.state, timeout, true);
    let health_res = client.get(format!("{base}/health")).send().await;
    let sites_res = client.get(format!("{base}/t4/config.json")).send().await;
    let (health, sites) = match health_res {
        Ok(h) => match sites_res {
            Ok(s) => (h, s),
            Err(e) => {
                return raw_json(wrap(
                    json!({"ok": false, "message": format!("连接失败: {}", rexhub_core::error::sanitize_reqwest_error(&e))}),
                ));
            }
        },
        Err(e) => {
            return raw_json(wrap(
                json!({"ok": false, "message": format!("连接失败: {}", rexhub_core::error::sanitize_reqwest_error(&e))}),
            ));
        }
    };
    if health.status().as_u16() >= 400 {
        return raw_json(wrap(
            json!({"ok": false, "message": format!("健康检查 HTTP {}", health.status().as_u16())}),
        ));
    }
    let payload: Value = match health.json().await {
        Ok(v) => v,
        Err(_) => {
            return raw_json(wrap(
                json!({"ok": false, "message": "健康检查响应不是 JSON"}),
            ));
        }
    };
    if !payload.is_object() {
        return raw_json(wrap(
            json!({"ok": false, "message": "健康检查响应格式异常"}),
        ));
    }
    if !payload.get("ok").map(py_truthy).unwrap_or(false) {
        let msg = {
            let s = py_str(payload.get("message"));
            if s.is_empty() {
                "服务未就绪".into()
            } else {
                s
            }
        };
        return raw_json(wrap(json!({"ok": false, "message": msg})));
    }
    let mut site_count = 0;
    if sites.status().as_u16() < 400
        && let Ok(v) = sites.json::<Value>().await
    {
        site_count = v
            .get("sites")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
    }
    raw_json(wrap(
        json!({"ok": true, "message": "连接成功", "serviceName": py_str(payload.get("name")), "siteCount": site_count}),
    ))
}

async fn sites_h(State(svc): State<MediaService>, headers: axum::http::HeaderMap) -> Response {
    crate::resp_try!(more_session(&svc, &headers).await);
    let cfg = get_config(&svc.inner.state.settings).await;
    let base = py_str(cfg.get("baseUrl"));
    if base.is_empty() {
        return ApiError::bad_request("请先配置 MorePlay 服务地址").into_response();
    }
    match load_sites(
        &svc.inner,
        &base,
        cfg.get("timeoutSec")
            .and_then(Value::as_f64)
            .unwrap_or(15.0),
        false,
    )
    .await
    {
        Ok(sites) => raw_json(wrap(json!({"sites": sites}))),
        Err(e) => ApiError::bad_gateway(format!("读取猫源站点失败: {e}")).into_response(),
    }
}

fn stream_query(q: &QueryMap) -> Result<SiteParams, Response> {
    Ok(SiteParams {
        title: q_str(q, "title", "", true, Some(1), Some(200))?,
        year: q_str(q, "year", "", false, None, Some(10))?,
        is_tv: q_str(q, "mediaType", "movie", false, None, Some(12))? == "tv",
        season: q_i64(q, "season", 0, Some(0), Some(99))?,
        episode: q_i64(q, "episode", 0, Some(0), Some(999))?,
    })
}

fn norm_stream_params(mut p: SiteParams) -> SiteParams {
    if p.season <= 0 {
        p.season = 1;
    }
    if p.episode <= 0 {
        p.episode = 1;
    }
    p
}

async fn streams_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(more_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let raw_params = crate::resp_try!(stream_query(&q));
    let params = norm_stream_params(raw_params);
    let cfg = get_config(&svc.inner.state.settings).await;
    if !cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return raw_json(
            json!({"streams": [], "total": 0, "addons": 0, "reason": "MorePlay 未启用"}),
        );
    }
    if py_str(cfg.get("baseUrl")).is_empty() {
        return raw_json(
            json!({"streams": [], "total": 0, "addons": 0, "reason": "MorePlay 未配置服务地址"}),
        );
    }
    let mut body = live_body(svc.clone(), cfg, params);
    let mut streams = Vec::new();
    let mut reason = String::new();
    let mut tried: Vec<String> = Vec::new();
    while let Some(Ok(frame)) = body.frame().await {
        let Some(chunk) = frame.data_ref() else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(chunk) else {
            continue;
        };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                if v.get("type").and_then(Value::as_str) == Some("site") {
                    if let Some(arr) = v.get("streams").and_then(Value::as_array) {
                        streams.extend(arr.iter().cloned());
                    }
                } else {
                    reason = py_str(v.get("reason"));
                    tried = crate::util::first_arr_str(v.get("tried"))
                        .iter()
                        .map(|x| py_str(Some(x)))
                        .collect();
                }
            }
        }
    }
    let addons = {
        let mut set = HashSet::new();
        for s in &streams {
            set.insert(py_str(s.get("addon")));
        }
        set.len()
    };
    let total = streams.len();
    let reason = if total > 0 {
        String::new()
    } else if !reason.is_empty() {
        reason
    } else {
        format!("已尝试 {}，未找到可播放的原画线路", tried.join("、"))
    };
    raw_json(json!({"streams": streams, "total": total, "addons": addons, "reason": reason}))
}

async fn live_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(more_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let params = norm_stream_params(crate::resp_try!(stream_query(&q)));
    let cfg = get_config(&svc.inner.state.settings).await;
    let body = live_body(svc.clone(), cfg, params);
    let mut resp = Response::new(body);
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

async fn proxy_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let key = crate::resp_try!(q_str(&q, "key", "", true, Some(8), Some(80)));
    crate::resp_try!(more_session(&svc, &headers).await);
    let Some(info) = svc
        .inner
        .moreplay_play_cache
        .get(&key, PLAY_CACHE_TTL)
        .await
    else {
        svc.inner.moreplay_play_cache.remove(&key).await;
        return ApiError::not_found("片源已过期，请重新加载").into_response();
    };
    let url = py_str(info.get("url"));
    let mut extra = Vec::new();
    if let Some(obj) = info.get("headers").and_then(Value::as_object) {
        for (k, v) in obj {
            extra.push((k.clone(), py_str(Some(v))));
        }
    }
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    match crate::proxy::proxy_media_stream(
        &svc.inner.state,
        &url,
        &extra,
        "video/mp4",
        range,
        crate::proxy::test_allow_private(),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod season_label_tests {
    #[test]
    fn cn_season_label_matches_target_season_not_first_group() {
        let g1 = "第1季第1集$tok_s1e1#第1季第2集$tok_s1e2";
        let g2 = "第2季第1集$tok_s2e1#第2季第2集$tok_s2e2";
        assert_eq!(super::episode_token(g1, true, 2, 1), "");
        assert_eq!(super::episode_token(g2, true, 2, 1), "tok_s2e1");
        assert_eq!(super::episode_token(g2, true, 2, 2), "tok_s2e2");
        // Plain unlabelled episode labels keep existing single-season fallback.
        let plain = "第1集$p1#第2集$p2";
        assert_eq!(super::episode_token(plain, true, 1, 2), "p2");
    }
}
