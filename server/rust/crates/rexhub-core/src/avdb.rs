use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{ApiError, sanitize_reqwest_error};
use crate::http::{HttpClientOptions, HttpManager};
use crate::serde_util::{parse_f64, parse_i64};
use crate::settings::SettingsStore;
use crate::state::CoreState;

pub type AvdbResult<T> = Result<T, ApiError>;

pub const AVDB_KEY: &str = "avdb";
pub const DEFAULT_TIMEOUT_S: f64 = 15.0;
pub const TORRENTS_PATH: &str = "/api/v1/articles/torrents";
pub const PROBE_KEYWORD: &str = "SSIS-001";
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const TORRENT_LIMIT_MAX: i64 = 48;
pub const TORRENT_RAW_MAX: usize = 2000;
pub const LIST_TTL_SECS: u64 = 5 * 60;
const LIST_CACHE_MAX: usize = 256;

pub fn avdb_error(msg: impl Into<String>) -> ApiError {
    ApiError::bad_gateway(msg)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AvdbConfig {
    pub enabled: bool,
    pub base_url: String,
    pub timeout_sec: f64,
    pub note: String,
    pub has_api_key: bool,
    pub token_page_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn normalize_base(url: &str) -> String {
    let mut s = url.trim().to_string();
    if s.is_empty() {
        return String::new();
    }
    if !s.contains("://") {
        s = format!("http://{s}");
    }
    let Ok(parsed) = url::Url::parse(&s) else {
        return String::new();
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().map(|h| h.is_empty()).unwrap_or(true)
    {
        return String::new();
    }
    s.trim_end_matches('/').to_string()
}

pub async fn get_config(store: &SettingsStore, include_secrets: bool) -> AvdbConfig {
    let raw = store.get_dict(AVDB_KEY).await;
    let enabled = raw.get("enabled").map(py_truthy).unwrap_or(true);

    let timeout = raw
        .get("timeoutSec")
        .filter(|v| py_truthy(v))
        .and_then(parse_f64)
        .filter(|t| t.is_finite())
        .unwrap_or(DEFAULT_TIMEOUT_S)
        .clamp(5.0, 120.0);

    let base_url = normalize_base(raw.get("baseUrl").and_then(Value::as_str).unwrap_or(""));
    let api_key = raw
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let has_api_key = !api_key.is_empty();
    let token_page_url = if base_url.is_empty() {
        String::new()
    } else {
        format!("{base_url}/tokens")
    };

    AvdbConfig {
        enabled,
        base_url,
        timeout_sec: timeout,
        note: raw
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        has_api_key,
        token_page_url,
        api_key: if include_secrets {
            Some(api_key.to_string())
        } else {
            None
        },
    }
}

fn query_pairs(params: Option<&Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(obj) = params.and_then(Value::as_object) {
        for (k, v) in obj {
            let s = match v {
                Value::Null => continue,
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            out.push((k.clone(), s));
        }
    }
    out
}

fn avdb_client_for(
    http: &HttpManager,
    timeout_sec: f64,
    read_timeout_sec: Option<u64>,
) -> reqwest::Client {
    http.client(HttpClientOptions {
        proxy_url: None,
        timeout_secs: timeout_sec.ceil().max(1.0) as u64,
        read_timeout_secs: read_timeout_sec,
        connect_timeout_secs: Some(10),
        follow_redirects: true,
        max_redirects: 10,
        user_agent: None,
    })
}

fn check_cfg(cfg: &AvdbConfig) -> AvdbResult<String> {
    if !cfg.enabled {
        return Err(avdb_error("AVDB 未启用"));
    }
    let base = cfg.base_url.trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err(avdb_error("未配置 AVDB 服务地址"));
    }
    Ok(base)
}

fn check_api_key(cfg: &AvdbConfig) -> AvdbResult<String> {
    let key = cfg.api_key.clone().unwrap_or_default();
    if key.trim().is_empty() {
        return Err(avdb_error("未配置 AVDB API 令牌"));
    }
    Ok(key)
}

async fn http_error_detail(resp: reqwest::Response) -> String {
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        let detail = v
            .get("detail")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !detail.is_empty() {
            return detail.to_string();
        }
    }
    format!("AVDB HTTP {status}")
}

/// Perform an AVDB GET request and return `payload["data"]` (or `null` if absent).
pub async fn request_json_with_cfg(
    http: &HttpManager,
    cfg: &AvdbConfig,
    path: &str,
    params: Option<&Value>,
    timeout_sec: Option<f64>,
) -> AvdbResult<Value> {
    let base = check_cfg(cfg)?;
    let api_key = check_api_key(cfg)?;
    let t = timeout_sec.unwrap_or(cfg.timeout_sec).max(1.0);
    let client = avdb_client_for(http, t, None);
    let resp = client
        .get(format!("{base}{path}"))
        .query(&query_pairs(params))
        .header("X-API-Key", api_key)
        .send()
        .await
        .map_err(|e| avdb_error(format!("连接失败: {}", sanitize_reqwest_error(&e))))?;

    let status = resp.status();
    if status.as_u16() == 401 {
        return Err(avdb_error("AVDB 令牌无效（401）"));
    }
    if status.as_u16() == 404 {
        return Err(avdb_error("AVDB 未找到该资源（404）"));
    }
    if status.as_u16() >= 400 {
        return Err(avdb_error(http_error_detail(resp).await));
    }

    let text = resp
        .text()
        .await
        .map_err(|e| avdb_error(format!("连接失败: {}", sanitize_reqwest_error(&e))))?;
    let payload: Value =
        serde_json::from_str(&text).map_err(|_| avdb_error("AVDB 响应不是 JSON"))?;
    if !payload.is_object() {
        return Err(avdb_error("AVDB 响应不是 JSON 对象"));
    }
    if let Some(code) = payload.get("code") {
        let ok = match code {
            Value::Null => true,
            Value::Number(n) => n.as_f64() == Some(0.0),
            _ => false,
        };
        if !ok {
            let msg = payload
                .get("message")
                .map(|m| match m {
                    Value::String(s) if !s.is_empty() => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "AVDB 接口返回异常".to_string());
            return Err(avdb_error(msg));
        }
    }
    Ok(payload.get("data").cloned().unwrap_or(Value::Null))
}

pub async fn request_bytes_with_cfg(
    http: &HttpManager,
    cfg: &AvdbConfig,
    path: &str,
    params: Option<&Value>,
    timeout_sec: Option<f64>,
) -> AvdbResult<Vec<u8>> {
    let base = check_cfg(cfg)?;
    let api_key = check_api_key(cfg)?;
    let t = timeout_sec.unwrap_or(cfg.timeout_sec).max(1.0);
    let client = avdb_client_for(http, t, Some(30));

    let resp = client
        .get(format!("{base}{path}"))
        .query(&query_pairs(params))
        .header("X-API-Key", api_key)
        .send()
        .await
        .map_err(|e| avdb_error(format!("连接失败: {}", sanitize_reqwest_error(&e))))?;

    let status = resp.status().as_u16();
    if status == 401 {
        return Err(avdb_error("AVDB 令牌无效（401）"));
    }
    if status >= 400 {
        return Err(avdb_error(format!("AVDB HTTP {status}")));
    }

    if let Some(len) = resp
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        && len > MAX_IMAGE_BYTES as u64
    {
        return Err(avdb_error("AVDB 返回内容过大，已拒绝"));
    }

    let mut out: Vec<u8> = Vec::new();
    let mut resp = resp;
    loop {
        match tokio::time::timeout(Duration::from_secs(30), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if out.len() + chunk.len() > MAX_IMAGE_BYTES {
                    return Err(avdb_error("AVDB 返回内容过大，已拒绝"));
                }
                out.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                return Err(avdb_error(format!(
                    "连接失败: {}",
                    sanitize_reqwest_error(&e)
                )));
            }
            Err(_) => return Err(avdb_error("连接失败: 读取超时")),
        }
    }
    Ok(out)
}

pub async fn probe_with_http(
    http: &HttpManager,
    base_url: &str,
    api_key: &str,
    timeout_sec: Option<f64>,
) -> Value {
    let base = normalize_base(base_url);
    if base.is_empty() {
        return json!({
            "ok": false, "configured": false, "baseUrl": "", "message": "地址无效"
        });
    }
    let key = api_key.trim();
    if key.is_empty() {
        return json!({
            "ok": false, "configured": false, "baseUrl": base, "message": "未配置 API 令牌"
        });
    }

    let t = timeout_sec.unwrap_or(DEFAULT_TIMEOUT_S).max(1.0);
    let client = avdb_client_for(http, t, None);
    let send = client
        .get(format!("{base}{TORRENTS_PATH}"))
        .query(&[("keyword", PROBE_KEYWORD)])
        .header("X-API-Key", key)
        .send()
        .await;

    let resp = match send {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "ok": false, "configured": true, "baseUrl": base,
                "message": format!("连接失败: {}", sanitize_reqwest_error(&e))
            });
        }
    };
    if resp.status().as_u16() == 401 {
        return json!({
            "ok": false, "configured": true, "baseUrl": base, "message": "令牌无效（401）"
        });
    }
    if resp.status().as_u16() >= 400 {
        return json!({
            "ok": false, "configured": true, "baseUrl": base,
            "message": format!("HTTP {}", resp.status().as_u16())
        });
    }
    let text = resp.text().await.unwrap_or_default();
    let Ok(payload) = serde_json::from_str::<Value>(&text) else {
        return json!({
            "ok": false, "configured": true, "baseUrl": base, "message": "响应不是 JSON"
        });
    };
    if let Some(code) = payload.get("code") {
        let ok = match code {
            Value::Null => true,
            Value::Number(n) => n.as_f64() == Some(0.0),
            _ => false,
        };
        if !ok {
            let msg = payload
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("接口返回异常");
            return json!({
                "ok": false, "configured": true, "baseUrl": base, "message": msg
            });
        }
    }
    json!({
        "ok": true, "configured": true, "baseUrl": base, "message": "令牌有效"
    })
}

// ---- Torrent normalization / dedup / cached search (from makers/service.py + normalize.py) ----

fn s_field(row: &Map<String, Value>, keys: &[&str]) -> String {
    for k in keys {
        if let Some(Value::String(s)) = row.get(*k)
            && !s.trim().is_empty()
        {
            return s.trim().to_string();
        }
    }
    String::new()
}

fn s_or_null(row: &Map<String, Value>, keys: &[&str]) -> Value {
    let s = s_field(row, keys);
    if s.is_empty() {
        Value::Null
    } else {
        Value::String(s)
    }
}

fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

fn avdb_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "y"
            )
        }
        Some(other) => py_truthy(other),
        None => false,
    }
}

pub fn norm_torrent(raw: &Value) -> Value {
    let empty = Map::new();
    let obj = raw.as_object().unwrap_or(&empty);
    let size_bytes = parse_i64(obj.get("size_bytes").unwrap_or(&Value::Null)).unwrap_or(0);
    let size_mb_val = obj
        .get("size_mb")
        .and_then(|v| match v {
            Value::Number(_) | Value::String(_) => parse_f64(v),
            _ => None,
        })
        .unwrap_or(0.0);

    let tags: Vec<Value> = match obj.get("tags").and_then(Value::as_array) {
        Some(arr) => arr
            .iter()
            .filter(|t| matches!(t, Value::String(_) | Value::Number(_)))
            .map(|t| py_str(Some(t)))
            .filter_map(|s| {
                let t = s.trim().to_string();
                if t.is_empty() {
                    None
                } else {
                    Some(Value::String(t))
                }
            })
            .collect(),
        None => Vec::new(),
    };

    let raw_id = py_str(obj.get("id"));
    let id = if py_truthy(obj.get("id").unwrap_or(&Value::Null)) {
        raw_id
    } else {
        String::new()
    };

    json!({
        "id": id,
        "emby": parse_i64(obj.get("emby").unwrap_or(&Value::Null)).unwrap_or(0),
        "number": s_field(obj, &["number"]),
        "site": s_or_null(obj, &["site"]),
        "website": s_or_null(obj, &["website"]),
        "section": s_or_null(obj, &["section"]),
        "category": s_or_null(obj, &["category"]),
        "title": s_field(obj, &["title"]),
        "sizeMb": size_mb_val,
        "sizeBytes": size_bytes,
        "postTime": s_or_null(obj, &["post_time"]),
        "seeders": parse_i64(obj.get("seeders").unwrap_or(&Value::Null)).unwrap_or(0),
        "downloadUrl": s_field(obj, &["download_url"]),
        "previewImage": s_or_null(obj, &["preview_image"]),
        "free": avdb_bool(obj.get("free")),
        "tags": tags,
        "chinese": avdb_bool(obj.get("chinese")),
        "uncensored": avdb_bool(obj.get("uncensored")),
        "uc": avdb_bool(obj.get("uc")),
        "hd": avdb_bool(obj.get("hd")),
        "uhd": avdb_bool(obj.get("uhd")),
        "mosaic": avdb_bool(obj.get("mosaic")),
    })
}

pub fn torrent_numbers(number: &str) -> Vec<String> {
    number
        .split(',')
        .map(|p| p.trim().to_uppercase())
        .filter(|p| !p.is_empty())
        .collect()
}

pub fn dedupe_torrents(items: Vec<Value>) -> Vec<Value> {
    let mut seen: HashSet<(String, String, i64, String)> = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for t in items {
        let number = t
            .get("number")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let website = t
            .get("website")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let size = t.get("sizeBytes").and_then(Value::as_i64).unwrap_or(0);
        let url = t
            .get("downloadUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if seen.insert((number, website, size, url)) {
            out.push(t);
        }
    }
    out
}

type TorrentCacheMap = HashMap<String, (Instant, Vec<Value>)>;
static TORRENT_LIST_CACHE: LazyLock<Mutex<TorrentCacheMap>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Shared AVDB client used by `search` and `media` crates (avoids crate dependency cycles).
#[derive(Clone)]
pub struct AvdbClient {
    settings: SettingsStore,
    http: HttpManager,
}

impl AvdbClient {
    pub fn new(state: &CoreState) -> Self {
        Self {
            settings: state.settings.clone(),
            http: state.http.clone(),
        }
    }

    pub fn from_parts(settings: SettingsStore, http: HttpManager) -> Self {
        Self { settings, http }
    }

    pub fn http(&self) -> &HttpManager {
        &self.http
    }

    pub async fn get_config(&self, include_secrets: bool) -> AvdbConfig {
        get_config(&self.settings, include_secrets).await
    }

    pub async fn request_json(&self, path: &str, params: Option<&Value>) -> AvdbResult<Value> {
        let cfg = get_config(&self.settings, true).await;
        request_json_with_cfg(&self.http, &cfg, path, params, None).await
    }

    pub async fn request_json_timeout(
        &self,
        path: &str,
        params: Option<&Value>,
        timeout_sec: f64,
    ) -> AvdbResult<Value> {
        let cfg = get_config(&self.settings, true).await;
        request_json_with_cfg(&self.http, &cfg, path, params, Some(timeout_sec)).await
    }

    pub async fn request_bytes(&self, path: &str, params: Option<&Value>) -> AvdbResult<Vec<u8>> {
        let cfg = get_config(&self.settings, true).await;
        request_bytes_with_cfg(&self.http, &cfg, path, params, None).await
    }

    pub async fn probe(&self, base_url: &str, api_key: &str, timeout_sec: Option<f64>) -> Value {
        probe_with_http(&self.http, base_url, api_key, timeout_sec).await
    }

    pub async fn health(&self) -> Value {
        let cfg = get_config(&self.settings, true).await;
        if cfg.base_url.is_empty() {
            return json!({
                "ok": false, "configured": false, "baseUrl": "", "message": "未配置"
            });
        }
        if !cfg.enabled {
            return json!({
                "ok": false, "configured": false, "baseUrl": cfg.base_url, "message": "已停用"
            });
        }
        self.probe(
            &cfg.base_url,
            cfg.api_key.as_deref().unwrap_or(""),
            Some(cfg.timeout_sec),
        )
        .await
    }

    /// Cached raw torrent list (`articles/torrents?keyword=...`) with 5-minute TTL,
    /// 256-entry bound, 2000-row cap, and stale-on-error fallback.
    pub async fn fetch_raw_torrents(&self, keyword: &str) -> AvdbResult<Vec<Value>> {
        let kw = keyword.trim().to_string();
        let cfg = get_config(&self.settings, true).await;
        let cache_key = format!("{}\ntorrents-{}", cfg.base_url, kw.to_lowercase());

        let cached: Option<(Instant, Vec<Value>)> = {
            let mut map = TORRENT_LIST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let found = map.get(&cache_key).cloned();
            let ttl = Duration::from_secs(LIST_TTL_SECS);
            map.retain(|k, (ts, _)| k == &cache_key || now.duration_since(*ts) < ttl);
            found
        };

        let now = Instant::now();
        if let Some((ts, rows)) = &cached
            && now.duration_since(*ts) < Duration::from_secs(LIST_TTL_SECS)
        {
            return Ok(rows.clone());
        }

        let fetch_result = request_json_with_cfg(
            &self.http,
            &cfg,
            TORRENTS_PATH,
            Some(&json!({"keyword": kw})),
            None,
        )
        .await
        .map(|data| {
            data.as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|r| r.is_object())
                        .take(TORRENT_RAW_MAX)
                        .cloned()
                        .collect::<Vec<Value>>()
                })
                .unwrap_or_default()
        });

        match fetch_result {
            Ok(rows) => {
                {
                    let mut map = TORRENT_LIST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    if map.len() >= LIST_CACHE_MAX
                        && !map.contains_key(&cache_key)
                        && let Some(oldest_key) = map
                            .iter()
                            .min_by_key(|(_, (ts, _))| *ts)
                            .map(|(k, _)| k.clone())
                    {
                        map.remove(&oldest_key);
                    }
                    map.insert(cache_key, (Instant::now(), rows.clone()));
                }
                Ok(rows)
            }
            Err(e) => {
                if e.status == http::StatusCode::BAD_GATEWAY
                    && let Some((_, stale)) = cached
                {
                    return Ok(stale);
                }
                Err(e)
            }
        }
    }

    /// Port of `app.makers.service.fetch_torrents(keyword, page, limit, exact)`.
    /// Returns bare JSON `{"keyword", "exact", "page", "total", "items", "hasMore"}`.
    pub async fn fetch_torrents(
        &self,
        keyword: &str,
        page: i64,
        limit: i64,
        exact: bool,
    ) -> AvdbResult<Value> {
        let kw = keyword.trim();
        if kw.is_empty() {
            return Err(ApiError::bad_request("缺少关键词"));
        }

        let raw = self.fetch_raw_torrents(kw).await.map_err(|e| {
            ApiError::bad_gateway(e.detail_str().unwrap_or("AVDB 查询失败").to_string())
        })?;

        let mut items = dedupe_torrents(raw.iter().map(norm_torrent).collect());
        if exact {
            let target = kw.to_uppercase();
            items.retain(|t| {
                let num = t.get("number").and_then(Value::as_str).unwrap_or("");
                torrent_numbers(num).contains(&target)
            });
        }
        items.sort_by(|a, b| {
            let pa = a.get("postTime").and_then(Value::as_str).unwrap_or("");
            let pb = b.get("postTime").and_then(Value::as_str).unwrap_or("");
            let sa = a.get("seeders").and_then(Value::as_i64).unwrap_or(0);
            let sb = b.get("seeders").and_then(Value::as_i64).unwrap_or(0);
            pb.cmp(pa).then_with(|| sb.cmp(&sa))
        });

        let total = items.len() as i64;
        let page_safe = page.max(1);
        let limit_safe = limit.clamp(1, TORRENT_LIMIT_MAX);
        let start = (page_safe - 1).saturating_mul(limit_safe);
        let end = (start + limit_safe).min(total);
        let slice: Vec<Value> = if start >= total {
            Vec::new()
        } else {
            items[start as usize..end as usize].to_vec()
        };

        Ok(json!({
            "keyword": kw,
            "exact": exact,
            "page": page,
            "total": total,
            "items": slice,
            "hasMore": start + limit_safe < total,
        }))
    }
}

/// Pure helper mirroring exact-number filtering on raw torrent rows (used in movie detail aggregation).
pub fn exact_torrents_from_raw(raw: &[Value], number: &str) -> Vec<Value> {
    let target = number.trim().to_uppercase();
    if target.is_empty() {
        return Vec::new();
    }
    let norm: Vec<Value> = raw
        .iter()
        .map(norm_torrent)
        .filter(|item| {
            let num = item.get("number").and_then(Value::as_str).unwrap_or("");
            torrent_numbers(num).contains(&target)
        })
        .collect();
    let mut dedup = dedupe_torrents(norm);
    dedup.sort_by(|a, b| {
        let pa = a.get("postTime").and_then(Value::as_str).unwrap_or("");
        let pb = b.get("postTime").and_then(Value::as_str).unwrap_or("");
        let sa = a.get("seeders").and_then(Value::as_i64).unwrap_or(0);
        let sb = b.get("seeders").and_then(Value::as_i64).unwrap_or(0);
        pb.cmp(pa).then_with(|| sb.cmp(&sa))
    });
    dedup
}
