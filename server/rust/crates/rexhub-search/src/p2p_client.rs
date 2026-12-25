use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use rexhub_core::CoreState;
use rexhub_core::error::sanitize_reqwest_error;
use rexhub_core::http::HttpClientOptions;

use crate::common::{py_str_or_empty, py_truthy, read_service_common};

pub const P2PSEARCH_KEY: &str = "p2psearch";
pub const DEFAULT_TIMEOUT_S: f64 = 30.0;
pub const DEFAULT_SEARCH_WAIT_S: i64 = 5;

struct CacheEntry {
    expires: Instant,
    born: Instant,
    rows: Vec<Value>,
}

static SEARCH_CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub async fn get_config(state: &CoreState, include_secrets: bool) -> Value {
    let raw = state.settings.get_dict(P2PSEARCH_KEY).await;
    let common = read_service_common(&raw, DEFAULT_TIMEOUT_S, 5.0, 120.0);
    let api_key = py_str_or_empty(raw.get("apiKey")).trim().to_string();
    let mut cfg = json!({
        "enabled": common.enabled,
        "baseUrl": common.base_url,
        "timeoutSec": common.timeout_sec,
        "note": common.note,
        "hasApiKey": !api_key.is_empty(),
    });
    if include_secrets {
        cfg["apiKey"] = Value::String(api_key);
    }
    cfg
}

async fn request(
    state: &CoreState,
    base: &str,
    path: &str,
    params: &[(String, String)],
    api_key: &str,
    timeout: f64,
) -> Result<Value, String> {
    let client = state.http.client(
        HttpClientOptions::new()
            .with_timeout_secs(timeout.ceil().max(1.0) as u64)
            .with_redirects(false, 0),
    );
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Accept",
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    if !api_key.is_empty()
        && let Ok(hv) = reqwest::header::HeaderValue::from_str(api_key)
    {
        headers.insert("X-API-Key", hv);
    }
    let dur = Duration::from_secs_f64(timeout.max(1.0));
    let resp = client
        .get(format!("{base}{path}"))
        .query(params)
        .headers(headers)
        .timeout(dur)
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            if e.is_timeout() {
                return Err("P2P Search 请求超时".to_string());
            }
            return Err(format!(
                "无法连接 P2P Search: {}",
                sanitize_reqwest_error(&e)
            ));
        }
    };
    let status = resp.status().as_u16();
    let text = resp.text().await.map_err(|e| {
        if e.is_timeout() {
            "P2P Search 请求超时".to_string()
        } else {
            format!("无法连接 P2P Search: {}", sanitize_reqwest_error(&e))
        }
    })?;
    let body: Value = if text.is_empty() {
        json!({})
    } else {
        serde_json::from_str(&text).map_err(|_| "P2P Search 返回非 JSON".to_string())?
    };
    if status >= 400 {
        let pick = match body.get("error").filter(|v| py_truthy(v)) {
            Some(v) => Some(v),
            None => body.get("message").filter(|v| py_truthy(v)),
        };
        let msg = pick.map(|v| py_str_or_empty(Some(v))).unwrap_or_default();
        return Err(if msg.is_empty() {
            format!("P2P Search HTTP {status}")
        } else {
            msg
        });
    }
    if !body.is_object() {
        return Err("P2P Search 返回格式错误".to_string());
    }
    Ok(body)
}

pub async fn test_connection(
    state: &CoreState,
    base_url: &str,
    api_key: &str,
    timeout_sec: Option<f64>,
) -> Result<Value, String> {
    let cfg = get_config(state, true).await;
    let base = normalize_base_or(base_url, &cfg);
    let key_trim = api_key.trim();
    let key = if !key_trim.is_empty() {
        key_trim.to_string()
    } else {
        py_str_or_empty(cfg.get("apiKey"))
    };
    if base.is_empty() {
        return Err("未配置 P2P Search 地址".to_string());
    }
    let timeout = timeout_sec.unwrap_or_else(|| {
        cfg.get("timeoutSec")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_TIMEOUT_S)
    });
    let body = request(state, &base, "/health", &[], &key, timeout).await?;
    if !body.get("ok").map(py_truthy).unwrap_or(false) {
        return Err("P2P Search 服务未就绪".to_string());
    }
    Ok(body)
}

fn normalize_base_or(input: &str, cfg: &Value) -> String {
    let n = crate::common::normalize_base(input);
    if !n.is_empty() {
        n
    } else {
        py_str_or_empty(cfg.get("baseUrl"))
    }
}

pub async fn search(
    state: &CoreState,
    keyword: &str,
    limit: i64,
    wait: i64,
    mode: &str,
) -> Result<Vec<Value>, String> {
    let cfg = get_config(state, true).await;
    if !cfg.get("enabled").map(py_truthy).unwrap_or(false) {
        return Err("P2P Search 未启用".to_string());
    }
    let base = py_str_or_empty(cfg.get("baseUrl"));
    if base.is_empty() {
        return Err("未配置 P2P Search 地址".to_string());
    }
    let kw = keyword.trim();
    if kw.is_empty() {
        return Ok(Vec::new());
    }
    let timeout = cfg
        .get("timeoutSec")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_TIMEOUT_S);
    let wait_s = wait.max(1).min(timeout as i64).max(1);
    let limit_n = limit.clamp(1, 200);
    let mode_eff = if mode.is_empty() { "smart" } else { mode };
    let cache_key = format!("{base}|{}|{limit_n}|{wait_s}|{mode_eff}", kw.to_lowercase());

    let now = Instant::now();
    {
        let mut cache = SEARCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&cache_key)
            && entry.expires > now
        {
            return Ok(entry.rows.clone());
        }
        cache.remove(&cache_key);
    }

    let params = vec![
        ("q".to_string(), kw.to_string()),
        ("wait".to_string(), wait_s.to_string()),
        ("limit".to_string(), limit_n.to_string()),
        ("mode".to_string(), mode_eff.to_string()),
    ];
    let api_key = py_str_or_empty(cfg.get("apiKey"));
    let body = request(state, &base, "/api/search", &params, &api_key, timeout).await?;
    let rows: Vec<Value> = body
        .get("results")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter(|r| r.is_object()).cloned().collect())
        .unwrap_or_default();

    {
        let mut cache = SEARCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        cache.retain(|_, e| e.expires > now);
        if cache.len() >= 128
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, e)| e.born)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            cache_key,
            CacheEntry {
                expires: now + Duration::from_secs(15),
                born: now,
                rows: rows.clone(),
            },
        );
    }
    Ok(rows)
}

pub async fn put_config(
    state: &CoreState,
    enabled: bool,
    base: &str,
    api_key: &str,
    timeout_sec: f64,
    note: &str,
) -> Result<Value, rexhub_core::ApiError> {
    let api_key = api_key.trim().to_string();
    let note = note.trim().to_string();
    state
        .settings
        .update(P2PSEARCH_KEY, move |prev| {
            let prev_key = prev
                .get("apiKey")
                .map(|v| py_str_or_empty(Some(v)))
                .unwrap_or_default();
            json!({
                "enabled": enabled,
                "baseUrl": base,
                "apiKey": if api_key.is_empty() { prev_key } else { api_key.clone() },
                "timeoutSec": timeout_sec,
                "note": note,
            })
        })
        .await?;
    clear_cache();
    Ok(get_config(state, false).await)
}

pub fn clear_cache() {
    SEARCH_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
