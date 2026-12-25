use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use axum::body::Bytes;
use rexhub_core::http::HttpClientOptions;
use rexhub_core::serde_util::QueryMap;
use rexhub_core::{ApiError, ApiResult, SettingsStore};

use crate::MediaService;
use crate::util::{
    b_bool, b_f64_opt, b_required_str, b_str, body_obj, guard_path, normalize_base, py_truthy,
    q_i64, q_str, raw_json, seg, session_admin, session_user, wrap, wrap_message,
};

pub const MOVIE_PILOT_KEY: &str = "moviepilot";
const CACHE_TTL: u64 = 300;
const SEARCH_CACHE_TTL: u64 = 120;
const DOWNLOAD_CACHE_TTL: u64 = 1800;
const PERSON_PAGE_SIZE: usize = 24;
const PERSON_ALL_PAGES_MAX: i64 = 50;
const MEDIA_SEARCH_PAGE_SIZE: usize = 20;

fn default_timeout() -> f64 {
    15.0
}

pub async fn read_service(
    store: &SettingsStore,
    key: &str,
    default_timeout: f64,
    min_timeout: f64,
    max_timeout: f64,
) -> (Map<String, Value>, Value) {
    let raw_v = store.get_dict(key).await;
    let raw = raw_v.as_object().cloned().unwrap_or_default();
    let enabled = raw.get("enabled").map(py_truthy).unwrap_or(true);
    let timeout = raw
        .get("timeoutSec")
        .filter(|v| py_truthy(v))
        .and_then(|v| crate::util::f_field(Some(v)))
        .unwrap_or(default_timeout)
        .clamp(min_timeout, max_timeout);
    let note = raw
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let base = raw
        .get("baseUrl")
        .map(|v| {
            if let Some(s) = v.as_str() {
                s.trim().to_string()
            } else {
                crate::util::py_str(Some(v))
            }
        })
        .unwrap_or_default();
    (
        raw,
        json!({
            "enabled": enabled,
            "baseUrl": base,
            "timeoutSec": timeout,
            "note": note,
        }),
    )
}

pub async fn mp_config(store: &SettingsStore, include_secrets: bool) -> Value {
    let (raw, mut view) = read_service(store, MOVIE_PILOT_KEY, default_timeout(), 5.0, 120.0).await;
    let base_raw = view.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let base = normalize_base(base_raw);
    let key_text = raw
        .get("apiKey")
        .filter(|v| py_truthy(v))
        .map(|v| crate::util::py_str(Some(v)))
        .unwrap_or_default();
    let key = key_text.trim();
    view["baseUrl"] = json!(base);
    view["hasApiKey"] = json!(!key.is_empty());
    if include_secrets {
        view["apiKey"] = json!(key);
    }
    view
}

fn detail_source(source: &str) -> Option<&'static str> {
    match source.trim().to_ascii_lowercase().as_str() {
        "tmdb" => Some("themoviedb"),
        "douban" => Some("douban"),
        "bangumi" => Some("bangumi"),
        "anilist" => Some("anilist"),
        _ => None,
    }
}

fn person_source(source: &str) -> Option<&'static str> {
    match source.trim().to_ascii_lowercase().as_str() {
        "tmdb" | "themoviedb" => Some("tmdb"),
        "douban" => Some("douban"),
        "bangumi" => Some("bangumi"),
        "anilist" => Some("anilist"),
        _ => None,
    }
}

fn media_search_source(source: &str) -> Option<&'static str> {
    match source.trim().to_ascii_lowercase().as_str() {
        "tmdb" | "themoviedb" => Some("themoviedb"),
        "douban" => Some("douban"),
        "bangumi" => Some("bangumi"),
        "anilist" => Some("anilist"),
        _ => None,
    }
}

fn norm_media_source(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "themoviedb" | "tmdb" => Some("tmdb"),
        "douban" => Some("douban"),
        "bangumi" => Some("bangumi"),
        "anilist" => Some("anilist"),
        _ => None,
    }
}

fn media_kind(raw: &Value) -> &'static str {
    let kind = raw
        .get("type")
        .map(|v| crate::util::py_str(Some(v)))
        .unwrap_or_default();
    if kind.contains('剧') || matches!(kind.to_ascii_lowercase().as_str(), "tv" | "series") {
        "tv"
    } else {
        "movie"
    }
}

fn id_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => crate::util::py_str(Some(other)),
    }
}

pub fn normalize_item(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let source = norm_media_source(
        obj.get("media_source")
            .map(|v| id_text(Some(v)))
            .unwrap_or_default()
            .as_str(),
    )?;
    let id_field = match source {
        "tmdb" => "tmdb_id",
        "douban" => "douban_id",
        "bangumi" => "bangumi_id",
        _ => "anilist_id",
    };
    let mid = id_text(obj.get(id_field));
    if mid.trim().is_empty() {
        return None;
    }
    let title = obj
        .get("title")
        .map(|v| id_text(Some(v)))
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    let mut aka = Vec::new();
    for key in ["en_title", "hk_title", "tw_title", "sg_title"] {
        let value = id_text(obj.get(key)).trim().to_string();
        if !value.is_empty() && value != title && !aka.contains(&value) {
            aka.push(value);
        }
    }
    let rating = crate::util::f_field(obj.get("vote_average")).filter(|r| *r > 0.0);
    let mut year = id_text(obj.get("year")).trim().to_string();
    if year.is_empty() {
        let date = obj
            .get("release_date")
            .or_else(|| obj.get("first_air_date"))
            .map(|v| id_text(Some(v)))
            .unwrap_or_default();
        year = year_prefix(&date);
    }
    let poster = id_text(obj.get("poster_path")).trim().to_string();
    let orig = id_text(obj.get("original_title")).trim().to_string();
    let overview = id_text(obj.get("overview")).trim().to_string();
    Some(json!({
        "source": source, "id": mid.trim(), "mediaType": media_kind(raw), "title": title,
        "originalTitle": if orig.is_empty() { Value::Null } else { json!(orig) },
        "aka": aka,
        "posterUrl": if poster.is_empty() { Value::Null } else { json!(poster) },
        "year": if year.is_empty() { Value::Null } else { json!(year) },
        "rating": rating.map(|r| json!(r)).unwrap_or(Value::Null),
        "overview": if overview.is_empty() { Value::Null } else { json!(overview) },
    }))
}

fn text_trim(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn avatar_url(person: &Value) -> Value {
    let profile = text_trim(person.get("profile_path"));
    if !profile.is_empty() {
        if profile.starts_with("http://") || profile.starts_with("https://") {
            return json!(profile);
        }
        return json!(format!("https://image.tmdb.org/t/p/w185{profile}"));
    }
    for key in ["images", "avatar"] {
        if let Some(value) = person.get(key) {
            if let Some(s) = value.as_str()
                && !s.trim().is_empty()
            {
                return json!(s.trim());
            }
            if let Some(obj) = value.as_object() {
                for size in ["large", "medium", "normal", "small", "grid"] {
                    let url = text_trim(obj.get(size));
                    if !url.is_empty() {
                        return json!(url);
                    }
                }
            }
        }
    }
    Value::Null
}

fn cast_rows(raw: Option<&Value>) -> Vec<Value> {
    crate::util::first_arr_str(raw).iter().filter(|p| p.is_object()).filter_map(|person| {
        let name = text_trim(person.get("name"));
        if name.is_empty() { return None; }
        let id = text_trim(person.get("id"));
        Some(json!({"id": if id.is_empty() { Value::Null } else { json!(id) }, "name": name, "avatarUrl": avatar_url(person)}))
    }).collect()
}

fn normalize_detail(raw: &Value, source: &str, media_id: &str, media_type: &str) -> Value {
    let row = raw.as_object();
    let title = row
        .map(|r| {
            let t = text_trim(r.get("title"));
            if t.is_empty() {
                text_trim(r.get("name"))
            } else {
                t
            }
        })
        .unwrap_or_default();
    let original = row
        .map(|r| {
            let t = text_trim(r.get("original_title"));
            if t.is_empty() {
                text_trim(r.get("original_name"))
            } else {
                t
            }
        })
        .unwrap_or_default();
    let mut aka: Vec<String> = Vec::new();
    if let Some(r) = row {
        let mut vals = vec![original.clone(), text_trim(r.get("en_title"))];
        vals.extend(
            crate::util::first_arr_str(r.get("names"))
                .iter()
                .map(|v| text_trim(Some(v))),
        );
        for value in vals {
            if value.is_empty() || value == title || aka.contains(&value) {
                continue;
            }
            aka.push(value);
            if aka.len() >= 8 {
                break;
            }
        }
    }
    let mut genres: Vec<String> = Vec::new();
    if let Some(r) = row {
        for g in crate::util::first_arr_str(r.get("genres")) {
            let text = if let Some(obj) = g.as_object() {
                text_trim(obj.get("name"))
            } else {
                text_trim(Some(g))
            };
            if !text.is_empty() && !genres.contains(&text) {
                genres.push(text);
            }
        }
    }
    let mut countries: Vec<String> = Vec::new();
    if let Some(r) = row {
        for c in crate::util::first_arr_str(r.get("production_countries")) {
            let text = if let Some(obj) = c.as_object() {
                text_trim(obj.get("name"))
            } else {
                text_trim(Some(c))
            };
            if !text.is_empty() && !countries.contains(&text) {
                countries.push(text);
            }
        }
    }
    let runtime = row.and_then(|r| {
        let rt = r.get("runtime").filter(|v| crate::util::py_truthy(v));
        let rt = rt.or_else(|| crate::util::first_arr_str(r.get("episode_run_time")).first());
        rt.and_then(|v| crate::util::f_field(Some(v)))
            .map(|f| f as i64)
    });
    let rating = row
        .and_then(|r| crate::util::f_field(r.get("vote_average")))
        .filter(|r| *r > 0.0);
    let mut year = row.map(|r| text_trim(r.get("year"))).unwrap_or_default();
    if year.is_empty()
        && let Some(r) = row
    {
        let first = text_trim(r.get("release_date"));
        let date = if first.is_empty() {
            text_trim(r.get("first_air_date"))
        } else {
            first
        };
        year = year_prefix(&date);
    }
    let poster = row
        .map(|r| text_trim(r.get("poster_path")))
        .unwrap_or_default();
    json!({
        "source": source, "id": media_id, "mediaType": media_type, "title": title,
        "originalTitle": if original.is_empty() { Value::Null } else { json!(original) },
        "aka": aka, "posterUrl": if poster.is_empty() { Value::Null } else { json!(poster) },
        "year": if year.is_empty() { Value::Null } else { json!(year) },
        "rating": rating.map(|r| json!(r)).unwrap_or(Value::Null),
        "overview": row.map(|r| { let s = text_trim(r.get("overview")); if s.is_empty() { Value::Null } else { json!(s) } }).unwrap_or(Value::Null),
        "cast": cast_rows(row.and_then(|r| r.get("actors"))),
        "genres": genres, "runtime": runtime.map(|r| json!(r)).unwrap_or(Value::Null), "countries": countries,
        "imdbId": row.map(|r| { let s = text_trim(r.get("imdb_id")); if s.is_empty() { Value::Null } else { json!(s) } }).unwrap_or(Value::Null),
    })
}

pub(crate) fn media_uniq_key(item: &Value) -> String {
    format!(
        "{}:{}:{}",
        item.get("source").and_then(Value::as_str).unwrap_or(""),
        item.get("mediaType").and_then(Value::as_str).unwrap_or(""),
        item.get("id").and_then(Value::as_str).unwrap_or("")
    )
}

fn normalize_related(rows: &[Value]) -> Vec<Value> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        if let Some(item) = normalize_item(row) {
            let uniq = media_uniq_key(&item);
            if seen.insert(uniq) {
                items.push(item);
            }
        }
    }
    items
}

fn person_gender(v: Option<&Value>) -> String {
    let text = text_trim(v);
    if text.is_empty() {
        return String::new();
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return match text.as_str() {
            "1" => "女",
            "2" => "男",
            _ => "",
        }
        .to_string();
    }
    match text.to_ascii_lowercase().as_str() {
        "male" | "man" => "男",
        "female" | "woman" => "女",
        _ => return text,
    }
    .to_string()
}

fn normalize_person(raw: &Value, source: &str, person_id: &str) -> Value {
    let empty = Map::new();
    let row = raw.as_object().unwrap_or(&empty);
    let mut birthday = text_trim(row.get("birthday"));
    let deathday = text_trim(row.get("deathday"));
    let mut place = text_trim(row.get("place_of_birth"));
    let mut gender = person_gender(row.get("gender"));
    let mut imdb_id = text_trim(row.get("imdb_id"));
    let mut aliases: Vec<String> = Vec::new();
    for value in crate::util::first_arr_str(row.get("also_known_as")) {
        let text = text_trim(Some(value));
        if text.is_empty() {
            continue;
        }
        if let Some((label, val)) = text.split_once('：') {
            let val = val.trim();
            if !val.is_empty() {
                match label {
                    "性别" if gender.is_empty() => gender = val.to_string(),
                    "出生日期" if birthday.is_empty() => birthday = val.to_string(),
                    "出生地" if place.is_empty() => place = val.to_string(),
                    "IMDb编号" if imdb_id.is_empty() => imdb_id = val.to_string(),
                    "更多中文名" | "更多外文名" => {
                        for part in val
                            .split(['/', '、'])
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if !aliases.contains(&part.to_string()) {
                                aliases.push(part.to_string());
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
        }
        if !aliases.contains(&text) {
            aliases.push(text);
        }
    }
    aliases.truncate(8);
    let department = text_trim(row.get("known_for_department"));
    let dep_label = match department.to_ascii_lowercase().as_str() {
        "acting" => "演员",
        "directing" => "导演",
        "writing" => "编剧",
        "production" => "制片",
        "camera" => "摄影",
        "sound" => "音效",
        "art" => "美术",
        "editing" => "剪辑",
        "costume & make-up" => "服装",
        _ => department.as_str(),
    };
    let name = {
        let n = text_trim(row.get("name"));
        if n.is_empty() {
            text_trim(row.get("original_name"))
        } else {
            n
        }
    };
    json!({
        "source": source, "id": person_id, "name": name,
        "originalName": ({ let s = text_trim(row.get("original_name")); if s.is_empty() { Value::Null } else { json!(s) } }),
        "avatarUrl": avatar_url(raw),
        "birthday": if birthday.is_empty() { Value::Null } else { json!(birthday) },
        "deathday": if deathday.is_empty() { Value::Null } else { json!(deathday) },
        "placeOfBirth": if place.is_empty() { Value::Null } else { json!(place) },
        "gender": if gender.is_empty() { Value::Null } else { json!(gender) },
        "department": if dep_label.is_empty() { Value::Null } else { json!(dep_label) },
        "aliases": aliases,
        "biography": ({ let s = text_trim(row.get("biography")); if s.is_empty() { Value::Null } else { json!(s) } }),
        "imdbId": if imdb_id.is_empty() { Value::Null } else { json!(imdb_id) },
    })
}

fn promo_rank(v: Option<&Value>) -> i64 {
    let text = text_trim(v).to_uppercase();
    if text.is_empty() {
        0
    } else if text.contains("免费") {
        3
    } else if text.contains("2X") || text.contains('%') {
        2
    } else {
        1
    }
}

fn normalize_torrent(raw: &Value) -> Option<Value> {
    let info = raw.get("torrent_info").filter(|v| v.is_object())?;
    let title = text_trim(info.get("title"));
    if title.is_empty() {
        return None;
    }
    let site = {
        let s = text_trim(info.get("site_name"));
        if s.is_empty() {
            text_trim(info.get("site"))
        } else {
            s
        }
    };
    let desc = text_trim(info.get("description"));
    let desc_short: String = desc.chars().take(400).collect();
    let meta = raw.get("meta_info").filter(|m| m.is_object());
    let mt = |k: &str| meta.map(|m| text_trim(m.get(k))).unwrap_or_default();
    let opt = |s: String| if s.is_empty() { Value::Null } else { json!(s) };
    Some(json!({
        "site": site, "title": title,
        "description": if desc_short.is_empty() { Value::Null } else { json!(desc_short) },
        "category": opt(text_trim(info.get("category"))),
        "size": crate::util::f_field(info.get("size")).map(|f| json!(f)).unwrap_or(Value::Null),
        "seeders": crate::util::f_field(info.get("seeders")).unwrap_or(0.0) as i64,
        "peers": crate::util::f_field(info.get("peers")).unwrap_or(0.0) as i64,
        "grabs": crate::util::f_field(info.get("grabs")).unwrap_or(0.0) as i64,
        "pubdate": opt(text_trim(info.get("pubdate"))),
        "dateElapsed": opt(text_trim(info.get("date_elapsed"))),
        "volumeFactor": opt(text_trim(info.get("volume_factor"))),
        "seasonEpisode": opt(mt("season_episode")), "releaseGroup": opt(mt("resource_team")),
        "webSource": opt(mt("web_source")), "edition": opt(mt("edition")),
        "resolution": opt(mt("resource_pix")), "videoCode": opt(mt("video_encode")),
        "downloadVolumeFactor": crate::util::f_field(info.get("downloadvolumefactor")).map(|f| json!(f)).unwrap_or(Value::Null),
        "hitAndRun": info.get("hit_and_run").map(py_truthy).unwrap_or(false),
        "labels": crate::util::first_arr_str(info.get("labels")).iter().map(|v| json!(text_trim(Some(v)))).collect::<Vec<_>>(),
        "pageUrl": opt(text_trim(info.get("page_url"))), "downloadUrl": opt(text_trim(info.get("enclosure"))),
    }))
}

fn sha1_24(text: &str) -> String {
    let digest = Sha1::digest(text.as_bytes());
    hex::encode(digest)[..24].to_string()
}

fn norm_person_name(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| {
            !matches!(
                c,
                ' ' | '\t' | '\r' | '\n' | '·' | '•' | '.' | '．' | '-' | '_'
            )
        })
        .collect()
}

fn merge_key(item: &Value) -> String {
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"[^0-9a-z\u{4e00}-\u{9fff}]+").unwrap());
    let title = item
        .get("title")
        .map(|v| id_text(Some(v)))
        .unwrap_or_default()
        .to_lowercase();
    let clean = RE.replace_all(&title, "").to_string();
    if !clean.is_empty() {
        clean
    } else {
        format!(
            "|{}",
            item.get("size")
                .map(|v| id_text(Some(v)))
                .unwrap_or_else(|| "0".into())
        )
    }
}

fn year_prefix(date: &str) -> String {
    let head: String = date.chars().take(4).collect();
    if head.chars().count() == 4 && head.chars().all(|c| c.is_ascii_digit()) {
        head
    } else {
        String::new()
    }
}

fn type_name(mt: &str) -> &'static str {
    if mt == "tv" { "电视剧" } else { "电影" }
}

impl crate::MediaInner {
    pub fn mp_http_client(&self, timeout_s: f64, follow: bool) -> reqwest::Client {
        self.state.http.client(HttpClientOptions {
            timeout_secs: timeout_s.max(1.0).ceil() as u64,
            connect_timeout_secs: Some(10),
            follow_redirects: follow,
            max_redirects: 10,
            ..HttpClientOptions::default()
        })
    }

    pub async fn mp_get(
        &self,
        path: &str,
        params: Option<&Value>,
        timeout_s: Option<f64>,
    ) -> ApiResult<Value> {
        let path = guard_path(path)?;
        let cfg = mp_config(&self.state.settings, true).await;
        if !cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            return Err(ApiError::bad_request("MoviePilot 未启用"));
        }
        let base = cfg.get("baseUrl").and_then(Value::as_str).unwrap_or("");
        if base.is_empty() {
            return Err(ApiError::bad_request("MoviePilot 未配置服务地址"));
        }
        let timeout = timeout_s.unwrap_or_else(|| {
            cfg.get("timeoutSec")
                .and_then(Value::as_f64)
                .unwrap_or(15.0)
        });
        let client = self.mp_http_client(timeout, true);
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(obj) = params.and_then(Value::as_object) {
            for (k, v) in obj {
                if !v.is_null() {
                    pairs.push((
                        k.clone(),
                        match v {
                            Value::String(s) => s.clone(),
                            other => crate::util::py_str(Some(other)),
                        },
                    ));
                }
            }
        }
        pairs.push((
            "apikey".into(),
            cfg.get("apiKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ));
        let url = format!("{base}/api/v1/{path}");
        let resp = client.get(&url).query(&pairs).send().await.map_err(|e| {
            ApiError::bad_gateway(format!(
                "MoviePilot 请求失败: {}",
                rexhub_core::error::sanitize_reqwest_error(&e)
            ))
        })?;
        let status = resp.status();
        if status.as_u16() >= 400 {
            return Err(ApiError::bad_gateway(format!(
                "MoviePilot 返回 HTTP {}",
                status.as_u16()
            )));
        }
        let payload: Value = resp
            .json()
            .await
            .map_err(|_| ApiError::bad_gateway("MoviePilot 响应不是 JSON"))?;
        if payload.is_object() && payload.get("success") == Some(&Value::Bool(false)) {
            let msg = payload
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("MoviePilot 接口返回异常");
            return Err(ApiError::bad_gateway(msg));
        }
        Ok(if payload.is_object() {
            payload.get("data").cloned().unwrap_or(Value::Null)
        } else {
            payload
        })
    }

    pub async fn mp_post(
        &self,
        path: &str,
        body: &Value,
        timeout_s: Option<f64>,
    ) -> ApiResult<Value> {
        let path = guard_path(path)?;
        let cfg = mp_config(&self.state.settings, true).await;
        if !cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            return Err(ApiError::bad_request("MoviePilot 未启用"));
        }
        let base = cfg.get("baseUrl").and_then(Value::as_str).unwrap_or("");
        if base.is_empty() {
            return Err(ApiError::bad_request("MoviePilot 未配置服务地址"));
        }
        let timeout = timeout_s.unwrap_or_else(|| {
            cfg.get("timeoutSec")
                .and_then(Value::as_f64)
                .unwrap_or(15.0)
        });
        let client = self.mp_http_client(timeout, true);
        let key = cfg.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let resp = client
            .post(format!("{base}/api/v1/{path}"))
            .query(&[("apikey", key)])
            .json(body)
            .send()
            .await
            .map_err(|e| {
                ApiError::bad_gateway(format!(
                    "MoviePilot 请求失败: {}",
                    rexhub_core::error::sanitize_reqwest_error(&e)
                ))
            })?;
        let status = resp.status();
        if status.as_u16() == 401 {
            return Err(ApiError::bad_gateway("MoviePilot 令牌无效（401）"));
        }
        let text = resp.text().await.map_err(|_| {
            ApiError::bad_gateway(format!("MoviePilot 返回 HTTP {}", status.as_u16()))
        })?;
        let payload: Value = serde_json::from_str(&text).map_err(|_| {
            ApiError::bad_gateway(format!("MoviePilot 返回 HTTP {}", status.as_u16()))
        })?;
        if !payload.is_object() {
            return Err(ApiError::bad_gateway("MoviePilot 响应格式异常"));
        }
        Ok(payload)
    }

    pub async fn mp_get_rows(&self, path: &str) -> Vec<Value> {
        match self.mp_get(path, None, None).await {
            Ok(Value::Array(rows)) => rows.into_iter().filter(|r| r.is_object()).collect(),
            _ => Vec::new(),
        }
    }

    pub async fn fetch_media_list(&self, path: &str, params: &Value) -> ApiResult<Value> {
        let clean = guard_path(path)?;
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(obj) = params.as_object() {
            for (k, v) in obj {
                if v.is_null() {
                    continue;
                }
                let s = match v {
                    Value::String(s) => s.clone(),
                    other => crate::util::py_str(Some(other)),
                };
                pairs.push((k.clone(), s));
            }
        }
        let mut sorted = pairs.clone();
        sorted.sort();
        let key = format!(
            "{clean}?{}",
            sorted
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&")
        );
        if let Some(hit) = self.mp_list_cache.get(&key, CACHE_TTL).await {
            return Ok(hit);
        }
        let cfg = mp_config(&self.state.settings, true).await;
        if !cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            return Err(ApiError::bad_request("MoviePilot 未启用"));
        }
        let base = cfg.get("baseUrl").and_then(Value::as_str).unwrap_or("");
        if base.is_empty() {
            return Err(ApiError::bad_request("MoviePilot 未配置服务地址"));
        }
        let timeout = cfg
            .get("timeoutSec")
            .and_then(Value::as_f64)
            .unwrap_or(15.0);
        let mut q = pairs;
        q.push((
            "apikey".into(),
            cfg.get("apiKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ));
        let resp = self
            .mp_http_client(timeout, true)
            .get(format!("{base}/api/v1/{clean}"))
            .query(&q)
            .send()
            .await
            .map_err(|e| {
                ApiError::bad_gateway(format!(
                    "MoviePilot 请求失败: {}",
                    rexhub_core::error::sanitize_reqwest_error(&e)
                ))
            })?;
        let status = resp.status();
        if status.as_u16() >= 400 {
            return Err(ApiError::bad_gateway(format!(
                "MoviePilot 返回 HTTP {}",
                status.as_u16()
            )));
        }
        let payload: Value = resp
            .json()
            .await
            .map_err(|_| ApiError::bad_gateway("MoviePilot 响应不是 JSON"))?;
        if !payload.is_object() {
            return Err(ApiError::bad_gateway("MoviePilot 响应格式异常"));
        }
        if payload.get("success") == Some(&Value::Bool(false)) {
            let msg = payload
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("MoviePilot 接口返回异常");
            return Err(ApiError::bad_gateway(msg));
        }
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for raw in crate::util::first_arr_str(payload.get("data")) {
            if let Some(item) = normalize_item(raw) {
                // 对齐 Python `_fetch_list`：按 source:id 去重（同一 TMDB id 的电影/剧集需同时保留）。
                let uniq = format!(
                    "{}:{}",
                    item.get("source").and_then(Value::as_str).unwrap_or(""),
                    item.get("id").and_then(Value::as_str).unwrap_or("")
                );
                if seen.insert(uniq) {
                    items.push(item);
                }
            }
        }
        let out = Value::Array(items);
        self.mp_list_cache.put(key, out.clone(), 256).await;
        Ok(out)
    }

    async fn douban_personage_id(&self, celebrity_id: &str) -> Option<String> {
        let key = celebrity_id.trim();
        if key.is_empty() {
            return None;
        }
        if let Some(hit) = self
            .douban_person_cache
            .get(&format!("douban-map:{key}"), 86400)
            .await
        {
            return hit.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        }
        let raw = self.state.settings.get_dict("douban").await;
        let custom = raw
            .get("rexxarBaseUrl")
            .or_else(|| raw.get("baseUrl"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
        let base = if !custom.is_empty() {
            custom.to_string()
        } else if cfg!(not(debug_assertions)) {
            "https://m.douban.com".to_string()
        } else {
            String::new()
        };
        let mut resolved: Option<String> = None;
        if !base.is_empty() {
            let client = self.mp_http_client(8.0, true);
            let url = format!("{base}/rexxar/api/v2/celebrity/{key}");
            if let Ok(resp) = client.get(&url)
                .header("User-Agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 16_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.0 Mobile/15E148 Safari/604.1")
                .header("Referer", format!("https://m.douban.com/movie/celebrity/{key}/")).send().await
                && resp.status().as_u16() < 400
                && let Ok(payload) = resp.json::<Value>().await
                && payload.get("subtype").map(|v| id_text(Some(v))).as_deref() == Some("person")
            {
                let pid = text_trim(payload.get("id"));
                if !pid.is_empty() && pid != key { resolved = Some(pid); }
            }
        }
        self.douban_person_cache
            .put(format!("douban-map:{key}"), json!(resolved), 512)
            .await;
        resolved
    }

    async fn tmdb_person_id_by_name(&self, name: &str) -> Option<i64> {
        let key = name.trim();
        if key.is_empty() {
            return None;
        }
        let ck = format!("tmdb-name:{key}");
        if let Some(hit) = self.tmdb_person_cache.get(&ck, 86400).await {
            return hit.as_i64();
        }
        let tmdb_cfg = self.state.settings.get_dict("tmdb").await;
        let api_key = {
            let a = tmdb_cfg
                .get("apiKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if a.is_empty() {
                tmdb_cfg
                    .get("api_key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
            } else {
                a
            }
        };
        let mut resolved: Option<i64> = None;
        let mut lookup_ok = false;
        if !api_key.is_empty() {
            let raw_base = tmdb_cfg
                .get("baseUrl")
                .or_else(|| tmdb_cfg.get("apiBase"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .trim_end_matches('/');
            let endpoint = if raw_base.is_empty() {
                "https://api.themoviedb.org/3/search/person".to_string()
            } else if raw_base.ends_with("/search/person") {
                raw_base.to_string()
            } else if raw_base.ends_with("/3") {
                format!("{raw_base}/search/person")
            } else {
                format!("{raw_base}/3/search/person")
            };
            let proxy = self
                .state
                .http
                .proxy_url(&self.state.settings, &self.state.json, &self.state.paths)
                .await;
            let client = self.state.http.client(HttpClientOptions {
                proxy_url: proxy,
                timeout_secs: 12,
                connect_timeout_secs: Some(4),
                follow_redirects: true,
                max_redirects: 10,
                ..HttpClientOptions::default()
            });
            let req = client.get(&endpoint).query(&[
                ("api_key", api_key),
                ("query", key),
                ("language", "zh-CN"),
                ("include_adult", "false"),
            ]);
            if let Ok(resp) = req.send().await
                && resp.status().as_u16() < 400
                && let Ok(payload) = resp.json::<Value>().await
            {
                lookup_ok = true;
                let target = norm_person_name(key);
                let mut best_score = -1.0;
                for row in crate::util::first_arr_str(payload.get("results")) {
                    if !row.is_object() {
                        continue;
                    }
                    let rid =
                        rexhub_core::serde_util::parse_i64(row.get("id").unwrap_or(&Value::Null));
                    let Some(rid) = rid else {
                        continue;
                    };
                    let mut names = vec![
                        text_trim(row.get("name")),
                        text_trim(row.get("original_name")),
                    ];
                    names.extend(
                        crate::util::first_arr_str(row.get("also_known_as"))
                            .iter()
                            .map(|v| text_trim(Some(v))),
                    );
                    let normed: Vec<String> = names
                        .into_iter()
                        .filter(|n| !n.trim().is_empty())
                        .map(|n| norm_person_name(&n))
                        .collect();
                    if target.is_empty() || normed.is_empty() {
                        continue;
                    }
                    let exact = normed.contains(&target);
                    if !exact {
                        continue;
                    }
                    let pop = crate::util::f_field(row.get("popularity")).unwrap_or(0.0);
                    if pop > best_score {
                        best_score = pop;
                        resolved = Some(rid);
                    }
                }
            }
        }
        if lookup_ok {
            self.tmdb_person_cache.put(ck, json!(resolved), 256).await;
        }
        resolved
    }

    async fn person_name_from_mp(&self, src: &str, pid: &str) -> String {
        let cache_key = format!("mp-person-raw:{src}:{pid}");
        if let Some(hit) = self.mp_person_cache.get(&cache_key, CACHE_TTL).await {
            let name = hit
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !name.is_empty() {
                return name;
            }
        }
        let mut candidates = vec![pid.to_string()];
        if src == "douban"
            && let Some(mapped) = self.douban_personage_id(pid).await
            && !candidates.contains(&mapped)
        {
            candidates.push(mapped);
        }
        for cand in candidates {
            let Ok(seg) = seg(&cand, "影人 ID") else {
                continue;
            };
            let Ok(raw) = self
                .mp_get(&format!("{src}/person/{seg}"), None, None)
                .await
            else {
                continue;
            };
            let person = normalize_person(&raw, src, pid);
            let name = person
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if !name.is_empty() {
                self.mp_person_cache
                    .put(cache_key.clone(), person, 128)
                    .await;
                return name;
            }
        }
        String::new()
    }

    async fn tmdb_person_full_credits(&self, tmdb_id: i64) -> ApiResult<Vec<Value>> {
        let sid = seg(&tmdb_id.to_string(), "影人 ID")?;
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for page_no in 1..=PERSON_ALL_PAGES_MAX {
            let raw_rows = match self
                .mp_get(
                    &format!("tmdb/person/credits/{sid}"),
                    Some(&json!({"page": page_no.to_string()})),
                    None,
                )
                .await
            {
                Ok(v) => v,
                Err(_) => {
                    self.mp_get(
                        &format!("tmdb/person/credits/{sid}"),
                        Some(&json!({"page": page_no.to_string()})),
                        None,
                    )
                    .await?
                }
            };
            let rows = raw_rows.as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                break;
            }
            let raw_len = rows.len();
            for raw in &rows {
                if let Some(item) = normalize_item(raw) {
                    let uniq = media_uniq_key(&item);
                    if seen.insert(uniq) {
                        items.push(item);
                    }
                }
            }
            if raw_len < PERSON_PAGE_SIZE {
                break;
            }
        }
        Ok(items)
    }

    async fn tmdb_full_credits_for_person(
        &self,
        src: &str,
        pid: &str,
    ) -> ApiResult<Option<Vec<Value>>> {
        let name = self.person_name_from_mp(src, pid).await;
        if name.is_empty() {
            return Ok(None);
        }
        let Some(tmdb_id) = self.tmdb_person_id_by_name(&name).await else {
            return Ok(None);
        };
        self.tmdb_person_full_credits(tmdb_id).await.map(Some)
    }

    async fn tmdb_person_detail_for(&self, src: &str, pid: &str) -> Option<Value> {
        let name = self.person_name_from_mp(src, pid).await;
        if name.is_empty() {
            return None;
        }
        let tmdb_id = self.tmdb_person_id_by_name(&name).await?;
        let sid = seg(&tmdb_id.to_string(), "影人 ID").ok()?;
        let raw = self
            .mp_get(&format!("tmdb/person/{sid}"), None, None)
            .await
            .ok()?;
        let person = normalize_person(&raw, "tmdb", &tmdb_id.to_string());
        if person
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            return None;
        }
        Some(person)
    }

    async fn resolve_person_id(&self, src: &str, person_id: &str) -> String {
        if src != "douban" {
            return person_id.to_string();
        }
        self.douban_personage_id(person_id)
            .await
            .unwrap_or_else(|| person_id.to_string())
    }

    pub async fn mp_person(&self, source: &str, id: &str) -> ApiResult<Value> {
        let Some(src) = person_source(source) else {
            return Err(ApiError::bad_request("不支持的影人数据源"));
        };
        let key_source = if src == "themoviedb" { "tmdb" } else { src };
        let mut pid = id.trim().to_string();
        if pid.is_empty() {
            return Err(ApiError::bad_request("缺少影人 ID"));
        }
        let cache_key = format!("person:{src}:{pid}");
        if let Some(hit) = self.mp_person_cache.get(&cache_key, CACHE_TTL).await {
            return Ok(hit);
        }
        if src != "tmdb"
            && let Some(tmdb_person) = self.tmdb_person_detail_for(src, &pid).await
        {
            self.mp_person_cache
                .put(cache_key, tmdb_person.clone(), 128)
                .await;
            return Ok(tmdb_person);
        }
        let mut person = normalize_person(
            &self
                .mp_get(
                    &format!("{src}/person/{}", seg(&pid, "影人 ID")?),
                    None,
                    None,
                )
                .await?,
            key_source,
            &pid,
        );
        if person
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
            && key_source == "douban"
            && let Some(mapped) = self.douban_personage_id(&pid).await
        {
            pid = mapped;
            person = normalize_person(
                &self
                    .mp_get(
                        &format!("{src}/person/{}", seg(&pid, "影人 ID")?),
                        None,
                        None,
                    )
                    .await?,
                key_source,
                &pid,
            );
        }
        if person
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            return Err(ApiError::not_found("MoviePilot 未找到该影人"));
        }
        if src == "tmdb" {
            self.mp_person_cache
                .put(cache_key, person.clone(), 128)
                .await;
        }
        Ok(person)
    }

    pub async fn mp_person_credits_data(
        &self,
        source: &str,
        id: &str,
        page: i64,
    ) -> ApiResult<Value> {
        let Some(src) = person_source(source) else {
            return Err(ApiError::bad_request("不支持的影人数据源"));
        };
        let pid = id.trim();
        if pid.is_empty() {
            return Err(ApiError::bad_request("缺少影人 ID"));
        }
        let page_no = page.clamp(1, 50);
        let cache_key = format!("person-credits:{src}:{pid}:{page_no}");
        if let Some(hit) = self.mp_person_cache.get(&cache_key, CACHE_TTL).await {
            return Ok(hit);
        }
        if src == "tmdb" {
            let tmdb_id = pid
                .parse::<i64>()
                .map_err(|_| ApiError::bad_request("影人 ID 无效"))?;
            let full_items = self.tmdb_person_full_credits(tmdb_id).await?;
            let data = json!({"personId": pid, "page": 1, "items": full_items, "hasMore": false});
            self.mp_person_cache.put(cache_key, data.clone(), 128).await;
            return Ok(data);
        }
        if let Some(full_items) = self.tmdb_full_credits_for_person(src, pid).await?
            && !full_items.is_empty()
        {
            let data = json!({"personId": pid, "page": 1, "items": full_items, "hasMore": false});
            self.mp_person_cache.put(cache_key, data.clone(), 128).await;
            return Ok(data);
        }
        let resolved = self.resolve_person_id(src, pid).await;
        let path = format!("{src}/person/credits/{}", seg(&resolved, "影人 ID")?);
        let rows = self
            .mp_get(&path, Some(&json!({"page": page_no.to_string()})), None)
            .await?;
        let raw_rows = rows.as_array().cloned().unwrap_or_default();
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for raw in &raw_rows {
            if let Some(item) = normalize_item(raw) {
                let uniq = media_uniq_key(&item);
                if seen.insert(uniq) {
                    items.push(item);
                }
            }
        }
        let has_more = raw_rows.len() >= PERSON_PAGE_SIZE;
        let data = json!({"personId": pid, "page": page_no, "items": items, "hasMore": has_more});
        self.mp_person_cache.put(cache_key, data.clone(), 128).await;
        Ok(data)
    }

    pub async fn mp_media_search_data(
        &self,
        source: &str,
        keyword: &str,
        page: i64,
    ) -> ApiResult<Value> {
        let Some(mp_source) = media_search_source(source) else {
            return Err(ApiError::bad_request("不支持的搜索数据源"));
        };
        let kw = keyword.trim();
        if kw.is_empty() {
            return Err(ApiError::bad_request("请输入搜索关键词"));
        }
        let page_no = page.clamp(1, 50);
        let cache_key = format!("media-search:{mp_source}:{kw}:{page_no}");
        if let Some(hit) = self.mp_search_cache.get(&cache_key, SEARCH_CACHE_TTL).await {
            return Ok(hit);
        }
        let mut terms: Vec<String> = Vec::new();
        for t in kw
            .split(['，', '、', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ts = t.to_string();
            if !terms.contains(&ts) {
                terms.push(ts);
            }
        }
        if terms.is_empty() {
            terms.push(kw.to_string());
        }
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut ok_terms = 0usize;
        let mut first_err: Option<ApiError> = None;
        for term in &terms {
            match self.mp_get("media/search", Some(&json!({
                "title": term, "page": page_no.to_string(), "count": MEDIA_SEARCH_PAGE_SIZE.to_string(), "media_source": mp_source,
            })), None).await {
                Ok(rows) => {
                    ok_terms += 1;
                    for raw in crate::util::first_arr_str(Some(&rows)) {
                        if let Some(item) = normalize_item(raw) {
                            let uniq = media_uniq_key(&item);
                            if seen.insert(uniq) {
                                items.push(item);
                            }
                        }
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if ok_terms == 0 {
            return Err(first_err.unwrap_or_else(|| ApiError::bad_gateway("搜索失败")));
        }
        let data = json!({
            "source": if mp_source == "themoviedb" { "tmdb" } else { mp_source },
            "keyword": kw, "terms": terms, "page": page_no, "items": items, "hasMore": false,
        });
        self.mp_search_cache.put(cache_key, data.clone(), 128).await;
        Ok(data)
    }

    pub async fn mp_detail_data(
        &self,
        source: &str,
        id: &str,
        media_type: &str,
    ) -> ApiResult<Value> {
        let key_source = source.trim().to_ascii_lowercase();
        let Some(mapped_source) = detail_source(&key_source) else {
            return Err(ApiError::bad_request("不支持的数据源"));
        };
        let mt = if matches!(media_type, "movie" | "tv") {
            media_type
        } else {
            "movie"
        };
        let media_id = id.trim();
        if media_id.is_empty() {
            return Err(ApiError::bad_request("缺少条目 ID"));
        }
        let media_seg = seg(media_id, "条目 ID")?;
        let cache_key = format!("detail:{key_source}:{media_id}:{mt}");
        if let Some(hit) = self.mp_detail_cache.get(&cache_key, CACHE_TTL).await {
            return Ok(hit);
        }
        let raw = self
            .mp_get(
                &format!("media/{media_seg}"),
                Some(&json!({"media_source": mapped_source, "type_name": type_name(mt)})),
                None,
            )
            .await?;
        let item = normalize_detail(&raw, &key_source, media_id, mt);
        self.mp_detail_cache.put(cache_key, item.clone(), 256).await;
        Ok(item)
    }

    pub async fn mp_related_data(
        &self,
        source: &str,
        id: &str,
        media_type: &str,
    ) -> ApiResult<Value> {
        let key_source = source.trim().to_ascii_lowercase();
        if detail_source(&key_source).is_none() {
            return Err(ApiError::bad_request("不支持的数据源"));
        }
        let mt = if matches!(media_type, "movie" | "tv") {
            media_type
        } else {
            "movie"
        };
        let media_id = id.trim();
        if media_id.is_empty() {
            return Err(ApiError::bad_request("缺少条目 ID"));
        }
        let media_seg = seg(media_id, "条目 ID")?;
        let cache_key = format!("related:{key_source}:{media_id}:{mt}");
        if let Some(hit) = self.mp_detail_cache.get(&cache_key, CACHE_TTL).await {
            return Ok(hit);
        }
        let kind = if mt == "tv" { "tv" } else { "movie" };
        let mut similar = Vec::new();
        let recommendations;
        match key_source.as_str() {
            "tmdb" => {
                let rec_path = format!("tmdb/recommend/{media_seg}/{kind}");
                let sim_path = format!("tmdb/similar/{media_seg}/{kind}");
                let (rec_rows, sim_rows) =
                    tokio::join!(self.mp_get_rows(&rec_path), self.mp_get_rows(&sim_path),);
                recommendations = normalize_related(&rec_rows);
                similar = normalize_related(&sim_rows);
            }
            "douban" => {
                recommendations = normalize_related(
                    &self
                        .mp_get_rows(&format!("douban/recommend/{media_seg}/{kind}"))
                        .await,
                )
            }
            "bangumi" => {
                recommendations = normalize_related(
                    &self
                        .mp_get_rows(&format!("bangumi/recommend/{media_seg}"))
                        .await,
                )
            }
            _ => {
                recommendations = normalize_related(
                    &self
                        .mp_get_rows(&format!("anilist/recommend/{media_seg}"))
                        .await,
                )
            }
        }
        let data = json!({"similar": similar, "recommendations": recommendations});
        self.mp_detail_cache.put(cache_key, data.clone(), 256).await;
        Ok(data)
    }

    pub async fn pt_search_data(
        &self,
        keyword: &str,
        source: &str,
        id: &str,
        media_type: &str,
        area: &str,
    ) -> ApiResult<Value> {
        let media_id = id.trim();
        let mp_source = detail_source(source);
        let mp_type = if media_type.trim().eq_ignore_ascii_case("tv") {
            "tv"
        } else {
            "movie"
        };
        let by_imdb = area.trim().eq_ignore_ascii_case("imdbid")
            && !media_id.is_empty()
            && mp_source.is_some();
        let (path, base_params, cache_key, label) = if by_imdb {
            let ms = mp_source.unwrap_or("");
            (
                format!("search/media/{}", seg(media_id, "IMDb ID")?),
                json!({"media_source": ms, "mtype": mp_type, "area": "imdbid"}),
                format!("ptsearch:id:{ms}:{media_id}:{mp_type}"),
                media_id.to_string(),
            )
        } else {
            let kw = keyword.trim();
            if kw.is_empty() {
                return Err(ApiError::bad_request("请输入搜索关键词"));
            }
            (
                "search/title".to_string(),
                json!({"keyword": kw}),
                format!("ptsearch:{kw}"),
                kw.to_string(),
            )
        };
        if let Some(hit) = self.mp_search_cache.get(&cache_key, SEARCH_CACHE_TTL).await {
            return Ok(hit);
        }
        let cfg = mp_config(&self.state.settings, true).await;
        let timeout_s = cfg
            .get("timeoutSec")
            .and_then(Value::as_f64)
            .unwrap_or(15.0)
            .max(60.0);
        let deadline = Instant::now() + Duration::from_secs(30);
        let terms: Vec<String> = if !by_imdb && label.contains('，') {
            label
                .split('，')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            vec![label.clone()]
        };
        let mut rows: Vec<Value> = Vec::new();
        let mut seen_titles: HashSet<String> = HashSet::new();
        for term in &terms {
            let mut params = base_params.clone();
            if !by_imdb {
                params["keyword"] = json!(term);
            }
            for page_no in 1..=10 {
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64();
                if remaining <= 1.0 {
                    break;
                }
                let mut p = params.clone();
                p["page"] = json!(page_no.to_string());
                let chunk = match self
                    .mp_get(&path, Some(&p), Some(timeout_s.min(remaining)))
                    .await
                {
                    Ok(c) => c,
                    Err(e) => {
                        if page_no == 1 {
                            return Err(e);
                        }
                        break;
                    }
                };
                let Some(arr) = chunk.as_array() else {
                    break;
                };
                if arr.is_empty() {
                    break;
                }
                let titles: HashSet<String> = arr
                    .iter()
                    .filter(|r| r.is_object())
                    .map(|r| text_trim(r.get("torrent_info").and_then(|t| t.get("title"))))
                    .collect();
                let fresh: HashSet<&String> = titles.difference(&seen_titles).collect();
                if page_no > 1 && fresh.is_empty() {
                    break;
                }
                for t in &titles {
                    seen_titles.insert(t.clone());
                }
                rows.extend(arr.iter().cloned());
            }
        }
        let mut merged: Vec<Value> = Vec::new();
        let mut merged_index: HashMap<String, usize> = HashMap::new();
        let mut raw_candidates: HashMap<String, Vec<Value>> = HashMap::new();
        let mut variant_meta: HashMap<String, Vec<Value>> = HashMap::new();
        let mut variant_cands: HashMap<String, Vec<Value>> = HashMap::new();
        for raw in &rows {
            let Some(mut item) = normalize_torrent(raw) else {
                continue;
            };
            let uniq = merge_key(&item);
            let raw_torrent = raw.get("torrent_info").filter(|t| t.is_object());
            let candidate = raw_torrent.map(|rt| {
                let media = raw
                    .get("media_info")
                    .filter(|m| m.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                json!([rt, media])
            });
            if let Some(c) = &candidate {
                raw_candidates
                    .entry(uniq.clone())
                    .or_default()
                    .push(c.clone());
            }
            let site = item
                .get("site")
                .map(|v| text_trim(Some(v)))
                .unwrap_or_default();
            let vm = variant_meta.entry(uniq.clone()).or_default();
            let vc = variant_cands.entry(uniq.clone()).or_default();
            if let Some(c) = &candidate
                && !site.is_empty()
                && !vm
                    .iter()
                    .any(|v| v.get("site").and_then(Value::as_str) == Some(site.as_str()))
            {
                vm.push(json!({
                    "site": site, "size": item.get("size").cloned().unwrap_or(Value::Null),
                    "seeders": item.get("seeders").cloned().unwrap_or(json!(0)), "peers": item.get("peers").cloned().unwrap_or(json!(0)),
                    "volumeFactor": item.get("volumeFactor").cloned().unwrap_or(Value::Null),
                    "downloadVolumeFactor": item.get("downloadVolumeFactor").cloned().unwrap_or(Value::Null),
                    "hitAndRun": item.get("hitAndRun").map(py_truthy).unwrap_or(false),
                    "pageUrl": item.get("pageUrl").cloned().unwrap_or(Value::Null),
                }));
                vc.push(c.clone());
            }
            if let Some(&idx) = merged_index.get(&uniq) {
                let cur = &mut merged[idx];
                let mut sites: Vec<Value> = cur
                    .get("sites")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if !site.is_empty() && !sites.iter().any(|s| s.as_str() == Some(site.as_str())) {
                    sites.push(json!(site));
                }
                cur["sites"] = json!(sites);
                if promo_rank(item.get("volumeFactor")) > promo_rank(cur.get("volumeFactor")) {
                    cur["volumeFactor"] = item.get("volumeFactor").cloned().unwrap_or(Value::Null);
                    cur["downloadVolumeFactor"] = item
                        .get("downloadVolumeFactor")
                        .cloned()
                        .unwrap_or(Value::Null);
                }
                for key in ["seeders", "peers", "grabs"] {
                    let a = cur.get(key).and_then(Value::as_i64).unwrap_or(0);
                    let b = item.get(key).and_then(Value::as_i64).unwrap_or(0);
                    cur[key] = json!(a.max(b));
                }
                cur["hitAndRun"] = json!(
                    cur.get("hitAndRun").map(py_truthy).unwrap_or(false)
                        || item.get("hitAndRun").map(py_truthy).unwrap_or(false)
                );
                let mut labels: Vec<Value> = cur
                    .get("labels")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for l in crate::util::first_arr_str(item.get("labels")) {
                    if !labels.contains(l) {
                        labels.push(l.clone());
                    }
                }
                cur["labels"] = json!(labels);
                for key in [
                    "pageUrl",
                    "downloadUrl",
                    "dateElapsed",
                    "pubdate",
                    "category",
                    "seasonEpisode",
                    "releaseGroup",
                    "webSource",
                    "edition",
                    "resolution",
                    "videoCode",
                ] {
                    if !cur.get(key).map(py_truthy).unwrap_or(false)
                        && item.get(key).map(py_truthy).unwrap_or(false)
                    {
                        cur[key] = item.get(key).cloned().unwrap_or(Value::Null);
                    }
                }
            } else {
                item["sites"] = if site.is_empty() {
                    json!([])
                } else {
                    json!([site])
                };
                merged_index.insert(uniq, merged.len());
                merged.push(item);
            }
        }
        for (key, item) in merged.iter_mut().enumerate().map(|(i, m)| {
            let k = merged_index
                .iter()
                .find(|(_, idx)| **idx == i)
                .map(|(k, _)| k.clone())
                .unwrap_or_default();
            (k, m)
        }) {
            let token = sha1_24(&key);
            item["downloadKey"] = json!(token.clone());
            let cands = raw_candidates.get(&key).cloned().unwrap_or_default();
            self.mp_download_cache
                .put(token, Value::Array(cands), 8192)
                .await;
            let mut sources = Vec::new();
            let vms = variant_meta.get(&key).cloned().unwrap_or_default();
            let vcs = variant_cands.get(&key).cloned().unwrap_or_default();
            for (index, mut variant) in vms.into_iter().enumerate() {
                let site_name = variant.get("site").and_then(Value::as_str).unwrap_or("");
                let vtoken = sha1_24(&format!("{key}|{site_name}|{index}"));
                variant["downloadKey"] = json!(vtoken.clone());
                let cand = vcs.get(index).cloned().into_iter().collect::<Vec<_>>();
                self.mp_download_cache
                    .put(vtoken, Value::Array(cand), 8192)
                    .await;
                sources.push(variant);
            }
            item["variants"] = Value::Array(sources);
        }
        let data = json!({"keyword": label, "mode": if by_imdb { "imdbid" } else { "title" }, "page": 1, "total": merged.len(), "items": merged});
        self.mp_search_cache.put(cache_key, data.clone(), 128).await;
        Ok(data)
    }

    pub async fn mp_download(&self, body: &Value) -> ApiResult<Value> {
        let key = body.get("key").and_then(Value::as_str).unwrap_or("").trim();
        let Some(cands) = self.mp_download_cache.get(key, DOWNLOAD_CACHE_TTL).await else {
            self.mp_download_cache.remove(key).await;
            return Err(ApiError::not_found("资源信息已过期，请重新搜索"));
        };
        let mut best: Option<(&Value, i64, i64)> = None;
        for pair in crate::util::first_arr_str(Some(&cands)) {
            let Some(t) = pair.get(0).filter(|v| v.is_object()) else {
                continue;
            };
            let score = (
                promo_rank(t.get("volume_factor")),
                crate::util::f_field(t.get("seeders")).unwrap_or(0.0) as i64,
            );
            if best
                .map(|(_, a, b)| (score.0, score.1) > (a, b))
                .unwrap_or(true)
            {
                best = Some((t, score.0, score.1));
            }
        }
        let Some((torrent_in, _, _)) = best else {
            return Err(ApiError::not_found("资源信息不完整，请重新搜索"));
        };
        let b = body
            .get("mediaType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("tv");
        let mut media = json!({"type": if b { "电视剧" } else { "电影" }});
        for (field, target) in [
            ("title", "title"),
            ("originalTitle", "en_title"),
            ("year", "year"),
            ("posterUrl", "poster_path"),
        ] {
            let s = body.get(field).and_then(Value::as_str).unwrap_or("").trim();
            if !s.is_empty() {
                media[target] = json!(s);
            }
        }
        let src = body.get("source").and_then(Value::as_str).unwrap_or("");
        let mid = body
            .get("mediaId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if let Some(ms) = detail_source(src)
            && !mid.is_empty()
        {
            media["media_source"] = json!(ms);
            media["media_id"] = json!(mid);
            if mid.chars().all(|c| c.is_ascii_digit())
                && let Ok(n) = mid.parse::<i64>()
            {
                match ms {
                    "themoviedb" => media["tmdb_id"] = json!(n),
                    "bangumi" => media["bangumi_id"] = json!(n),
                    "anilist" => media["anilist_id"] = json!(n),
                    _ => {}
                }
            }
            if ms == "douban" {
                media["douban_id"] = json!(mid);
            }
        }
        let mut payload = json!({"media_in": media, "torrent_in": torrent_in});
        let downloader = body
            .get("downloader")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !downloader.is_empty() {
            payload["downloader"] = json!(downloader);
        }
        let save_path = body
            .get("savePath")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !save_path.is_empty() {
            payload["save_path"] = json!(save_path);
        }
        let resp = self.mp_post("download/", &payload, Some(60.0)).await?;
        if resp.get("success") == Some(&Value::Bool(false)) {
            let msg = resp
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("MoviePilot 添加下载失败");
            return Err(ApiError::bad_request(msg));
        }
        let data = resp.get("data").filter(|v| v.is_object());
        let dl_id = data
            .map(|d| text_trim(d.get("download_id")))
            .unwrap_or_default();
        Ok(wrap(json!({
            "downloadId": dl_id, "title": text_trim(torrent_in.get("title")), "site": text_trim(torrent_in.get("site_name")),
        })))
    }

    pub async fn mp_download_status(&self, download_id: &str, title: &str) -> ApiResult<Value> {
        let rows = self.mp_get_rows("download/").await;
        let hash_key = download_id.trim().to_lowercase();
        let title_key = title.trim().to_lowercase();
        let mut found = None;
        if !hash_key.is_empty() {
            found = rows
                .iter()
                .find(|r| text_trim(r.get("hash")).to_lowercase() == hash_key);
        }
        if found.is_none() && !title_key.is_empty() {
            found = rows.iter().find(|r| {
                ["title", "name"].iter().any(|f| {
                    let name = text_trim(r.get(*f)).to_lowercase();
                    !name.is_empty() && (name.starts_with(&title_key) || name.contains(&title_key))
                })
            });
        }
        let Some(m) = found else {
            return Ok(wrap(json!({"found": false, "total": rows.len()})));
        };
        let opt_text = |k: &str| {
            let s = text_trim(m.get(k));
            if s.is_empty() { Value::Null } else { json!(s) }
        };
        let title_out = {
            let a = text_trim(m.get("title"));
            let b = if a.is_empty() {
                text_trim(m.get("name"))
            } else {
                a
            };
            if b.is_empty() { Value::Null } else { json!(b) }
        };
        Ok(wrap(json!({
            "found": true, "hash": opt_text("hash"), "title": title_out, "state": opt_text("state"),
            "progress": crate::util::f_field(m.get("progress")).unwrap_or(0.0), "size": crate::util::f_field(m.get("size")).map(|f| json!(f)).unwrap_or(Value::Null),
            "downloader": opt_text("downloader"), "dlspeed": opt_text("dlspeed"), "leftTime": opt_text("left_time"),
        })))
    }
}

fn validate_mp_config(v: &Value) -> Result<Value, Response> {
    let o = body_obj(v)?;
    Ok(json!({
        "enabled": b_bool(o, "enabled", true)?,
        "baseUrl": b_str(o, "baseUrl", "", None, Some(300))?,
        "apiKey": b_str(o, "apiKey", "", None, Some(200))?,
        "timeoutSec": b_f64_opt(o, "timeoutSec", Some(15.0), 5.0, 120.0)?.unwrap_or(15.0),
        "note": match o.get("note") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(s)) => { crate::util::check_str_len(s, &["body", "note"], None, Some(200))?; json!(s) }
            _ => return Err(crate::util::validation_err("string_type", &["body", "note"], "Input should be a valid string", None)),
        },
    }))
}

fn validate_mp_test(v: &Value) -> Result<Value, Response> {
    let o = body_obj(v)?;
    Ok(json!({
        "baseUrl": b_str(o, "baseUrl", "", None, Some(300))?,
        "apiKey": b_str(o, "apiKey", "", None, Some(200))?,
        "timeoutSec": b_f64_opt(o, "timeoutSec", None, 5.0, 120.0)?,
    }))
}

fn validate_download(v: &Value) -> Result<Value, Response> {
    let o = body_obj(v)?;
    Ok(json!({
        "key": b_required_str(o, "key", Some(1), Some(64))?,
        "source": b_str(o, "source", "", None, Some(40))?,
        "mediaId": b_str(o, "mediaId", "", None, Some(40))?,
        "mediaType": b_str(o, "mediaType", "", None, Some(20))?,
        "title": b_str(o, "title", "", None, Some(300))?,
        "originalTitle": b_str(o, "originalTitle", "", None, Some(300))?,
        "year": b_str(o, "year", "", None, Some(10))?,
        "posterUrl": b_str(o, "posterUrl", "", None, Some(600))?,
        "downloader": b_str(o, "downloader", "", None, Some(80))?,
        "savePath": b_str(o, "savePath", "", None, Some(300))?,
    }))
}

pub fn router() -> Router<MediaService> {
    Router::new()
        .route(
            "/api/settings/moviepilot",
            get(get_settings_h).put(put_settings_h),
        )
        .route("/api/moviepilot/test", post(test_h))
        .route("/api/moviepilot/list", get(list_h))
        .route("/api/moviepilot/detail", get(detail_h))
        .route("/api/moviepilot/related", get(related_h))
        .route("/api/moviepilot/person", get(person_h))
        .route("/api/moviepilot/person/credits", get(person_credits_h))
        .route("/api/moviepilot/media-search", get(media_search_h))
        .route("/api/moviepilot/search", get(search_h))
        .route("/api/moviepilot/download", post(download_h))
        .route("/api/moviepilot/download/status", get(download_status_h))
}

async fn mp_session(svc: &MediaService, headers: &axum::http::HeaderMap) -> Result<(), Response> {
    session_user(&svc.inner.state, headers)
        .await
        .map(|_| ())
        .map_err(|e| e.into_response())
}

async fn mp_admin(svc: &MediaService, headers: &axum::http::HeaderMap) -> Result<(), Response> {
    session_admin(&svc.inner.state, headers)
        .await
        .map(|_| ())
        .map_err(|e| e.into_response())
}

fn json_res(r: ApiResult<Value>) -> Response {
    match r {
        Ok(v) => raw_json(v),
        Err(e) => e.into_response(),
    }
}

async fn get_settings_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    raw_json(wrap(mp_config(&svc.inner.state.settings, false).await))
}

async fn put_settings_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    crate::resp_try!(mp_admin(&svc, &headers).await);
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let b = crate::resp_try!(validate_mp_config(&body_val));
    let base = normalize_base(b.get("baseUrl").and_then(Value::as_str).unwrap_or(""));
    if base.is_empty() {
        return ApiError::bad_request("地址需为 http(s):// 开头的有效地址").into_response();
    }
    let api_key = b.get("apiKey").and_then(Value::as_str).unwrap_or("").trim();
    let note = b
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_string);
    let enabled = b.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let timeout = b.get("timeoutSec").and_then(Value::as_f64).unwrap_or(15.0);
    let res = svc.inner.state.settings.update(MOVIE_PILOT_KEY, move |prev| {
        let old_key = prev.get("apiKey").and_then(Value::as_str).unwrap_or("").to_string();
        let old_note = prev.get("note").and_then(Value::as_str).unwrap_or("").to_string();
        json!({
            "enabled": enabled, "baseUrl": base, "apiKey": if api_key.is_empty() { old_key } else { api_key.to_string() },
            "timeoutSec": timeout, "note": note.unwrap_or(old_note),
        })
    }).await;
    if let Err(e) = res {
        return e.into_response();
    }
    // 地址/令牌/超时变更后清空 MoviePilot 实例缓存，避免继续展示旧实例内容。
    svc.inner.mp_list_cache.clear().await;
    svc.inner.mp_detail_cache.clear().await;
    svc.inner.mp_person_cache.clear().await;
    svc.inner.mp_search_cache.clear().await;
    svc.inner.mp_download_cache.clear().await;
    raw_json(wrap_message(
        mp_config(&svc.inner.state.settings, false).await,
        "saved",
    ))
}

async fn test_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    crate::resp_try!(mp_admin(&svc, &headers).await);
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let b = crate::resp_try!(validate_mp_test(&body_val));
    let prev = mp_config(&svc.inner.state.settings, true).await;
    let raw_base = b
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let base = if !raw_base.is_empty() {
        let n = normalize_base(raw_base);
        if n.is_empty() {
            return ApiError::bad_request("地址需为 http(s):// 开头的有效地址").into_response();
        }
        n
    } else {
        prev.get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if base.is_empty() {
        return ApiError::bad_request("请填写服务地址").into_response();
    }
    let draft_key = b.get("apiKey").and_then(Value::as_str).unwrap_or("").trim();
    let api_key = if !draft_key.is_empty() {
        draft_key
    } else {
        prev.get("apiKey").and_then(Value::as_str).unwrap_or("")
    };
    if api_key.is_empty() {
        return ApiError::bad_request("请填写 API 令牌").into_response();
    }
    let timeout = b
        .get("timeoutSec")
        .and_then(Value::as_f64)
        .or_else(|| prev.get("timeoutSec").and_then(Value::as_f64))
        .unwrap_or(15.0);
    let client = svc.inner.mp_http_client(timeout, true);
    let result = match client
        .get(format!("{base}/api/v1/user/"))
        .query(&[("apikey", api_key)])
        .send()
        .await
    {
        Err(e) => {
            json!({"ok": false, "message": format!("连接失败: {}", rexhub_core::error::sanitize_reqwest_error(&e))})
        }
        Ok(resp) if resp.status().as_u16() == 401 => {
            json!({"ok": false, "message": "令牌无效（401）"})
        }
        Ok(resp) if resp.status().as_u16() >= 400 => {
            json!({"ok": false, "message": format!("HTTP {}", resp.status().as_u16())})
        }
        Ok(resp) => match resp.json::<Value>().await {
            Err(_) => json!({"ok": false, "message": "响应不是 JSON"}),
            Ok(payload) if !payload.is_object() => json!({"ok": false, "message": "响应格式异常"}),
            Ok(payload) if payload.get("success") == Some(&Value::Bool(false)) => {
                let msg = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("接口返回异常");
                json!({"ok": false, "message": msg})
            }
            Ok(payload) => {
                json!({"ok": true, "message": "连接成功", "userCount": payload.get("data").and_then(Value::as_array).map(Vec::len).unwrap_or(0)})
            }
        },
    };
    raw_json(wrap(result))
}

async fn list_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let path = crate::resp_try!(q_str(&q, "path", "", true, None, None));
    let clean = path.trim().trim_matches('/');
    if !(clean.starts_with("recommend/")
        || clean.starts_with("discover/")
        || clean.starts_with("anilist/"))
    {
        return ApiError::bad_request("不支持的 MoviePilot 列表路径").into_response();
    }
    let allowed = [
        "page",
        "count",
        "sort",
        "tags",
        "sort_by",
        "with_genres",
        "with_original_language",
        "with_keywords",
        "with_watch_providers",
        "vote_average",
        "vote_count",
        "release_date",
        "type",
        "cat",
        "year",
        "genre",
        "format",
        "season",
        "season_year",
        "status",
        "country",
    ];
    let mut params = Map::new();
    for k in allowed {
        if let Some(v) = q.get(k)
            && !v.trim().is_empty()
        {
            params.insert(k.into(), json!(v));
        }
    }
    let items = match svc
        .inner
        .fetch_media_list(clean, &Value::Object(params))
        .await
    {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let total = items.as_array().map(Vec::len).unwrap_or(0);
    raw_json(wrap(json!({"path": clean, "items": items, "total": total})))
}

async fn detail_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let source = crate::resp_try!(q_str(&q, "source", "", true, None, None));
    let id = crate::resp_try!(q_str(&q, "id", "", true, None, None));
    let mt = crate::resp_try!(q_str(&q, "mediaType", "movie", false, None, None));
    json_res(svc.inner.mp_detail_data(&source, &id, &mt).await.map(wrap))
}

async fn related_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let source = crate::resp_try!(q_str(&q, "source", "", true, None, None));
    let id = crate::resp_try!(q_str(&q, "id", "", true, None, None));
    let mt = crate::resp_try!(q_str(&q, "mediaType", "movie", false, None, None));
    json_res(svc.inner.mp_related_data(&source, &id, &mt).await.map(wrap))
}

async fn person_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let source = crate::resp_try!(q_str(&q, "source", "", true, None, None));
    let id = crate::resp_try!(q_str(&q, "id", "", true, None, None));
    json_res(svc.inner.mp_person(&source, &id).await.map(wrap))
}

async fn person_credits_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let source = crate::resp_try!(q_str(&q, "source", "", true, None, None));
    let id = crate::resp_try!(q_str(&q, "id", "", true, None, None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, None, None));
    json_res(
        svc.inner
            .mp_person_credits_data(&source, &id, page)
            .await
            .map(wrap),
    )
}

async fn media_search_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let source = crate::resp_try!(q_str(&q, "source", "", true, None, None));
    let keyword = crate::resp_try!(q_str(&q, "keyword", "", true, None, None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, None, None));
    json_res(
        svc.inner
            .mp_media_search_data(&source, &keyword, page)
            .await
            .map(wrap),
    )
}

async fn search_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let keyword = crate::resp_try!(q_str(&q, "keyword", "", false, None, None));
    let source = crate::resp_try!(q_str(&q, "source", "", false, None, None));
    let id = crate::resp_try!(q_str(&q, "id", "", false, None, None));
    let mt = crate::resp_try!(q_str(&q, "mediaType", "", false, None, None));
    let area = crate::resp_try!(q_str(&q, "area", "title", false, None, None));
    json_res(
        svc.inner
            .pt_search_data(&keyword, &source, &id, &mt, &area)
            .await
            .map(wrap),
    )
}

async fn download_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let b = crate::resp_try!(validate_download(&body_val));
    json_res(svc.inner.mp_download(&b).await)
}

async fn download_status_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    crate::resp_try!(mp_session(&svc, &headers).await);
    let q = QueryMap::from_raw_query(&raw);
    let id = crate::resp_try!(q_str(&q, "downloadId", "", false, None, None));
    let title = crate::resp_try!(q_str(&q, "title", "", false, None, None));
    json_res(svc.inner.mp_download_status(&id, &title).await)
}
