use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::pin::Pin;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use fs2::FileExt;
use futures::{Stream, StreamExt};
use rand::RngCore;
use regex::Regex;
use serde_json::{Map, Value, json};

use rexhub_core::http::HttpClientOptions;
// JSON bodies are parsed after auth so unauthenticated requests keep 401 semantics.
use rexhub_core::serde_util::QueryMap;
use rexhub_core::{ApiError, ApiResult};
use rexhub_text::stream as text_stream;

use crate::MediaService;
use crate::util::{
    b_bool, b_str, body_obj, clean_bool, i_field, now_secs_f64, py_str, py_truthy, q_i64, q_str,
    quote_component, quote_plus, raw_json, session_admin, session_user, wrap, wrap_message,
};

const TIMEOUT: u64 = 15;
const CACHE_TTL: u64 = 60;
const CACHE_MAX: usize = 256;
const HUB_TIMEOUT: u64 = 25;
const SOURCES_TTL: u64 = 30;
const HOME_TTL: u64 = 60;
const PLAY_TTL: u64 = 240;
const HUB_CACHE_MAX: usize = 512;
const PLAYLIST_MAX: usize = 4 * 1024 * 1024;
const SERVICE_ID_HUB: &str = "drama-hub";
const UPSTREAM_STREAM_HEADERS: [&str; 5] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "cache-control",
];

fn services_path(inner: &crate::MediaInner) -> std::path::PathBuf {
    inner.state.paths.rexhub_data_dir.join("services.json")
}

fn list_services(inner: &crate::MediaInner) -> Vec<Value> {
    let path = services_path(inner);
    inner
        .state
        .json
        .read_value(&path)
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|it| it.is_object() && py_truthy(it.get("id").unwrap_or(&Value::Null)))
        .collect()
}

fn get_service(inner: &crate::MediaInner, sid: &str) -> Option<Value> {
    list_services(inner)
        .into_iter()
        .find(|it| it.get("id").and_then(Value::as_str) == Some(sid))
}

fn list_sources(inner: &crate::MediaInner, kind: &str) -> Vec<Value> {
    list_services(inner)
        .into_iter()
        .filter(|it| {
            it.get("source_kind").and_then(Value::as_str).unwrap_or("") == kind
                && clean_bool(it.get("enabled"), true)
        })
        .collect()
}

fn text_key(v: &Value, key: &str, limit: usize) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .map(|s| crate::util::truncate_chars(s.trim(), limit))
        .unwrap_or_default()
}

fn clean_port(v: Option<&Value>) -> i64 {
    let p = i_field(v, 0);
    if (1..65536).contains(&p) { p } else { 0 }
}

fn save_service(inner: &crate::MediaInner, payload: Value) -> Result<Value, String> {
    let p = payload.as_object().cloned().unwrap_or_default();
    let sid = text_key(&payload, "id", 64);
    let name = text_key(&payload, "name", 64);
    if name.is_empty() {
        return Err("请填写服务名称".into());
    }
    let raw_base = {
        let b = text_key(&payload, "api_base", 300);
        if b.is_empty() {
            text_key(&payload, "url", 300)
        } else {
            b
        }
    };
    let api_base = raw_base.trim_end_matches('/').to_string();
    let host_in = text_key(&payload, "host", 128);
    let port_in = clean_port(p.get("port"));
    let (host, port) = if host_in.is_empty() && !api_base.is_empty() {
        let u = url::Url::parse(&api_base).ok();
        let h = u
            .as_ref()
            .and_then(|u| u.host_str())
            .unwrap_or("")
            .to_string();
        let pt = if port_in != 0 {
            port_in
        } else {
            u.and_then(|u| u.port()).map(i64::from).unwrap_or(0)
        };
        (h, pt)
    } else {
        (host_in, port_in)
    };
    if host.is_empty() && api_base.is_empty() {
        return Err("请填写主机地址或服务地址".into());
    }
    if port == 0 && api_base.is_empty() {
        return Err("请填写有效端口".into());
    }
    let now = crate::util::now_unix();
    let sid_result = sid.clone();
    let payload2 = payload.clone();
    inner
        .state
        .json
        .update_value(&services_path(inner), json!([]), move |cur| {
            let mut items: Vec<Value> = cur
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|it| it.is_object())
                .collect();
            let pos = items
                .iter()
                .position(|it| it.get("id").and_then(Value::as_str) == Some(sid.as_str()));
            let mut row = if let Some(i) = pos {
                items[i].clone()
            } else {
                let base_id = if sid.is_empty() {
                    static SLUG: std::sync::LazyLock<Regex> =
                        std::sync::LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
                    let b = SLUG
                        .replace_all(&name.to_ascii_lowercase(), "-")
                        .trim_matches('-')
                        .to_string();
                    if b.is_empty() {
                        format!("svc-{now}")
                    } else {
                        b
                    }
                } else {
                    sid.clone()
                };
                let unique = if items
                    .iter()
                    .any(|it| it.get("id").and_then(Value::as_str) == Some(base_id.as_str()))
                {
                    format!("{base_id}-{now}")
                } else {
                    base_id
                };
                json!({"id": unique, "password": ""})
            };
            row["name"] = json!(name);
            let category = text_key(&payload2, "category", 24);
            row["category"] = json!(if category.is_empty() {
                "other".to_string()
            } else {
                category
            });
            row["host"] = json!(host);
            row["port"] = json!(port);
            row["url"] = json!(text_key(&payload2, "url", 300));
            row["api_base"] = json!(api_base);
            row["source_kind"] = json!(text_key(&payload2, "source_kind", 32));
            row["protocol"] = json!(text_key(&payload2, "protocol", 32));
            row["notes"] = json!(text_key(&payload2, "notes", 300));
            row["updated_at"] = json!(now);
            let section = text_key(&payload2, "section", 24);
            if !section.is_empty() {
                row["section"] = json!(section);
            }
            if let Some(ep) = payload2
                .get("endpoints")
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty())
            {
                row["endpoints"] = Value::Object(ep.clone());
            }
            if let Some(ui) = payload2
                .get("ui")
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty())
            {
                row["ui"] = Value::Object(ui.clone());
            }
            row["enabled"] = json!(clean_bool(
                payload2.get("enabled"),
                clean_bool(row.get("enabled"), true)
            ));
            if let Some(i) = pos {
                items[i] = row;
            } else {
                items.push(row);
            }
            json!(items)
        })
        .map_err(|e| e.to_string())?;
    Ok(json!({"ok": true, "id": sid_result, "created": true}))
}

fn is_hub(row: &Value) -> bool {
    row.get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("drama-hub")
}

fn base_of(row: &Value) -> String {
    let api = row
        .get("api_base")
        .map(|v| py_str(Some(v)))
        .unwrap_or_default();
    let raw = if api.trim().is_empty() {
        py_str(row.get("url"))
    } else {
        api
    };
    raw.trim().trim_end_matches('/').to_string()
}

fn non_empty_or(v: String, fallback: &str) -> String {
    if v.is_empty() {
        fallback.to_string()
    } else {
        v
    }
}

async fn sd_proxy_for(inner: &crate::MediaInner, target: &str) -> Option<String> {
    let host = url::Url::parse(target)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))?;
    crate::proxy::proxy_for_host(inner, &host, "shortdrama").await
}

async fn sd_client(
    inner: &crate::MediaInner,
    target: &str,
    timeout_secs: u64,
    redirect: bool,
    stream_mode: bool,
) -> reqwest::Client {
    let proxy_url = sd_proxy_for(inner, target).await;
    if stream_mode {
        // 流式传输只限制连接建立与相邻数据块读空闲超时，不限制整段视频总时长。
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(timeout_secs.max(1)))
            .redirect(if redirect {
                reqwest::redirect::Policy::limited(10)
            } else {
                reqwest::redirect::Policy::none()
            });
        if let Some(p) = proxy_url.filter(|s| !s.trim().is_empty())
            && let Ok(px) = reqwest::Proxy::all(p)
        {
            builder = builder.proxy(px);
        }
        return builder.build().unwrap_or_default();
    }
    let opts = HttpClientOptions {
        proxy_url,
        timeout_secs,
        read_timeout_secs: None,
        connect_timeout_secs: None,
        follow_redirects: redirect,
        max_redirects: 10,
        user_agent: None,
    };
    inner.state.http.client(opts)
}

fn error_message_from_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    if let Ok(v) = serde_json::from_str::<Value>(text)
        && let Some(err) = v.get("error")
    {
        if let Some(obj) = err.as_object() {
            let m = text_msg(obj.get("message").or_else(|| obj.get("code")));
            if !m.is_empty() {
                return m;
            }
        } else if let Some(s) = err.as_str() {
            return s.trim().to_string();
        }
    }
    let t = text.trim();
    if !t.is_empty() && t.chars().count() <= 120 && !t.contains('<') {
        t.to_string()
    } else {
        String::new()
    }
}

fn text_msg(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").trim().to_string()
}

async fn http_json(
    inner: &crate::MediaInner,
    base: &str,
    path: &str,
    timeout: u64,
    hub: bool,
) -> ApiResult<Value> {
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = sd_client(inner, &url, timeout, true, false).await;
    let resp = match client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Err(ApiError::service_unavailable("短剧服务暂不可用")),
    };
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| ApiError::service_unavailable("短剧服务暂不可用"))?;
    if status >= 400 {
        let text = String::from_utf8_lossy(&bytes);
        if hub {
            let msg = error_message_from_text(&text);
            if status == 404 {
                return Err(ApiError::not_found(if msg.is_empty() {
                    "短剧源不存在"
                } else {
                    &msg
                }));
            }
            return Err(ApiError::bad_gateway(if msg.is_empty() {
                "短剧服务返回异常"
            } else {
                &msg
            }));
        }
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "短剧服务返回异常".into());
        if status == 404 {
            return Err(ApiError::not_found(msg));
        }
        return Err(ApiError::bad_gateway(msg));
    }
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| ApiError::service_unavailable("短剧服务暂不可用"))
}

fn hub_cache_key(base: &str, path: &str, params: &[(String, String)]) -> String {
    let query = params
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    format!("get|{}|{path}|{query}", base.trim_end_matches('/'))
}

async fn hub_get_cached(
    inner: &crate::MediaInner,
    base: &str,
    path: &str,
    params: &[(String, String)],
    ttl: u64,
) -> ApiResult<Value> {
    let key = hub_cache_key(base, path, params);
    if let Some(hit) = inner.hub_cache.get(&key, ttl).await {
        return Ok(hit);
    }
    let value = hub_get(inner, base, path, params).await?;
    inner.hub_cache.put(key, value.clone(), HUB_CACHE_MAX).await;
    Ok(value)
}

async fn hub_get(
    inner: &crate::MediaInner,
    base: &str,
    path: &str,
    params: &[(String, String)],
) -> ApiResult<Value> {
    let clean: Vec<(String, String)> = params
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .cloned()
        .collect();
    let suffix = if clean.is_empty() {
        String::new()
    } else {
        format!(
            "?{}",
            clean
                .iter()
                .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v)))
                .collect::<Vec<_>>()
                .join("&")
        )
    };
    http_json(inner, base, &format!("{path}{suffix}"), HUB_TIMEOUT, true).await
}

async fn legacy_fetch(
    inner: &crate::MediaInner,
    base: &str,
    path_and_query: &str,
) -> ApiResult<Value> {
    let key = format!("{}|{}", base.trim_end_matches('/'), path_and_query);
    if let Some(hit) = inner.sd_cache.get(&key, CACHE_TTL).await {
        return Ok(hit);
    }
    let value = http_json(inner, base, path_and_query, TIMEOUT, false).await?;
    inner.sd_cache.put(key, value.clone(), CACHE_MAX).await;
    Ok(value)
}

fn legacy_service_row(inner: &crate::MediaInner, site: &str) -> Option<Value> {
    if let Some(row) = get_service(inner, site) {
        return Some(row);
    }
    let rest = site.strip_prefix("legacy:")?;
    if rest.is_empty() {
        return None;
    }
    get_service(inner, rest)
}

async fn legacy_row(inner: &crate::MediaInner, site: &str) -> ApiResult<Value> {
    let row =
        legacy_service_row(inner, site).ok_or_else(|| ApiError::not_found("短剧站点不存在"))?;
    if row.get("source_kind").and_then(Value::as_str).unwrap_or("") != "shortdrama" {
        return Err(ApiError::not_found("短剧站点不存在"));
    }
    if !clean_bool(row.get("enabled"), true) {
        let name = {
            let n = py_str(row.get("name"));
            if n.is_empty() { site.to_string() } else { n }
        };
        return Err(ApiError::service_unavailable(format!(
            "{name} 已停用，请到 设置 → 服务管理 启用"
        )));
    }
    Ok(row)
}

fn raw_endpoint(row: &Value, capability: &str) -> Option<(String, String)> {
    let spec = row.get("endpoints")?.as_object()?.get(capability)?;
    if let Some(s) = spec.as_str() {
        let p = s.trim();
        return if p.is_empty() {
            None
        } else {
            Some((p.to_string(), "GET".into()))
        };
    }
    if let Some(obj) = spec.as_object() {
        let p = obj
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if p.is_empty() {
            return None;
        }
        let m = obj
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_uppercase();
        return Some((p, m));
    }
    None
}

fn default_endpoint(capability: &str) -> Option<&'static str> {
    match capability {
        "shortdrama.ranks" => Some("/v1/rankings"),
        "shortdrama.catalog" => Some("/v1/catalog"),
        "shortdrama.search" => Some("/v1/search"),
        "shortdrama.detail" => Some("/v1/series/{id}"),
        "shortdrama.stream" => Some("/v1/episodes/{id}/stream"),
        _ => None,
    }
}

fn endpoint(row: &Value, capability: &str) -> Option<(String, String)> {
    if let Some(spec) = raw_endpoint(row, capability) {
        return Some(spec);
    }
    let endpoints = row.get("endpoints").and_then(Value::as_object);
    let suffix = capability.rsplit('.').next().unwrap_or("");
    let mut candidates: Vec<String> = match capability {
        "shortdrama.ranks" => vec!["video.ranks", "studio.ranks", "ranks"],
        "shortdrama.catalog" => vec![
            "video.catalog",
            "studio.catalog",
            "resource.list",
            "catalog",
        ],
        "shortdrama.categories" => vec!["video.categories", "studio.categories", "categories"],
        "shortdrama.search" => vec!["video.search", "studio.search", "resource.search", "search"],
        "shortdrama.detail" => vec!["video.detail", "studio.detail", "detail"],
        "shortdrama.stream" => vec!["video.stream", "studio.stream", "playback.stream", "stream"],
        _ => Vec::new(),
    }
    .into_iter()
    .map(str::to_string)
    .collect();
    if let Some(obj) = endpoints.filter(|o| !o.is_empty()) {
        for name in obj.keys() {
            if name.ends_with(&format!(".{suffix}")) {
                candidates.push(name.clone());
            }
        }
        for name in candidates {
            if let Some(spec) = raw_endpoint(row, &name) {
                return Some(spec);
            }
        }
        return None;
    }
    default_endpoint(capability).map(|p| (p.to_string(), "GET".into()))
}

fn row_base(row: &Value) -> ApiResult<String> {
    let base = {
        let api = row
            .get("api_base")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if api.is_empty() {
            row.get("url").and_then(Value::as_str).unwrap_or("").trim()
        } else {
            api
        }
    }
    .trim_end_matches('/')
    .to_string();
    if base.is_empty() {
        let name = {
            let n = py_str(row.get("name"));
            if n.is_empty() {
                let id = py_str(row.get("id"));
                if id.is_empty() { "短剧".into() } else { id }
            } else {
                n
            }
        };
        return Err(ApiError::service_unavailable(format!(
            "{name} 未配置服务地址"
        )));
    }
    Ok(base)
}

fn fill_path(template: &str, params: &Value) -> String {
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\{([A-Za-z0-9_.-]+)\}").unwrap());
    let obj = params.as_object();
    RE.replace_all(template, |caps: &regex::Captures| {
        let v = obj
            .and_then(|m| m.get(&caps[1]))
            .map(|v| py_str(Some(v)))
            .unwrap_or_default();
        quote_component(&v)
    })
    .to_string()
}

async fn legacy_call(
    inner: &crate::MediaInner,
    row: &Value,
    capability: &str,
    params: &Value,
) -> ApiResult<Value> {
    let Some((template, _)) = endpoint(row, capability) else {
        return Err(ApiError::not_found(format!("服务未声明 {capability} 接口")));
    };
    let mut path = fill_path(&template, params);
    let mut qparts: Vec<String> = Vec::new();
    let empty = Map::new();
    for (k, v) in params.as_object().unwrap_or(&empty) {
        if v.is_null() || v == &Value::String(String::new()) || v.is_array() || v.is_object() {
            continue;
        }
        qparts.push(format!(
            "{}={}",
            quote_plus(k),
            quote_plus(&py_str(Some(v)))
        ));
    }
    if !qparts.is_empty() {
        path.push(if path.contains('?') { '&' } else { '?' });
        path.push_str(&qparts.join("&"));
    }
    let base = row_base(row)?;
    legacy_fetch(inner, &base, &path).await
}

fn py_int(v: Option<&Value>, default: i64) -> i64 {
    let Some(v) = v else { return default };
    match v {
        Value::Bool(b) => {
            if *b {
                1
            } else {
                0
            }
        }
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f.abs() < 9.0e18 {
                    f.trunc() as i64
                } else {
                    default
                }
            } else {
                default
            }
        }
        Value::String(s) => {
            let t = s.trim();
            let (neg, body) = if let Some(r) = t.strip_prefix('-') {
                (true, r)
            } else if let Some(r) = t.strip_prefix('+') {
                (false, r)
            } else {
                (false, t)
            };
            if body.is_empty() {
                return default;
            }
            // Python int() 允许数字之间的单个下划线，不支持科学计数法和小数字符串
            let bytes = body.as_bytes();
            for (i, b) in bytes.iter().enumerate() {
                if *b == b'_' {
                    if i == 0
                        || i + 1 == bytes.len()
                        || !bytes[i - 1].is_ascii_digit()
                        || !bytes[i + 1].is_ascii_digit()
                    {
                        return default;
                    }
                } else if !b.is_ascii_digit() {
                    return default;
                }
            }
            let clean: String = body.chars().filter(|c| *c != '_').collect();
            let parsed: i64 = clean
                .parse::<i64>()
                .unwrap_or(if neg { i64::MIN } else { i64::MAX });
            if neg { parsed.saturating_neg() } else { parsed }
        }
        _ => default,
    }
}

fn safe_int(v: Option<&Value>, default: i64) -> i64 {
    py_int(v, default)
}

fn cover_url(site: &str, value: Option<&Value>) -> String {
    let text = py_str(value).trim().to_string();
    if text.starts_with("http://") || text.starts_with("https://") {
        return text;
    }
    if text.starts_with('/') && !text.starts_with("//") {
        return format!(
            "/api/services/{}/media?path={}",
            quote_component(site),
            quote_component(&text)
        );
    }
    String::new()
}

fn drama_card(site: &str, site_name: &str, item: &Value) -> Value {
    let ep = safe_int(
        item.get("episodeCount")
            .filter(|v| py_truthy(v))
            .or_else(|| item.get("total").filter(|v| py_truthy(v)))
            .or_else(|| item.get("episode_count")),
        0,
    );
    let season = safe_int(item.get("season"), 1);
    json!({
        "site": site, "siteName": site_name, "id": py_str(item.get("id")), "title": py_str(item.get("title")),
        "cover": cover_url(site, item.get("cover")), "description": py_str(item.get("description")),
        "season": if season == 0 { 1 } else { season }, "episodeCount": ep,
    })
}

fn legacy_page(payload: &Value, _page: i64, site: &str, site_name: &str, limit: i64) -> Value {
    let mut items: Vec<Value> = crate::util::first_arr_str(payload.get("items"))
        .iter()
        .filter(|it| it.is_object() && py_truthy(it.get("id").unwrap_or(&Value::Null)))
        .map(|it| drama_card(site, site_name, it))
        .collect();
    if limit > 0 {
        items.truncate(limit as usize);
    }
    let np = safe_int(
        payload
            .get("nextPage")
            .filter(|v| py_truthy(v))
            .or_else(|| payload.get("next_page")),
        0,
    );
    let has_more = py_truthy(payload.get("hasMore").unwrap_or(&Value::Null))
        || py_truthy(payload.get("has_more").unwrap_or(&Value::Null))
        || np > 0;
    json!({"site": site, "siteName": site_name, "items": items, "hasMore": has_more, "nextPage": if has_more { json!(np) } else { Value::Null }})
}

fn site_meta(row: &Value) -> (String, String) {
    let id = py_str(row.get("id"));
    let name = {
        let n = py_str(row.get("name"));
        if n.is_empty() { id.clone() } else { n }
    };
    (id, name)
}

fn dimensions_from_payload(payload: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for group in crate::util::first_arr_str(payload.get("dimensions")) {
        let Some(key) = group
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let items: Vec<Value> = crate::util::first_arr_str(group.get("items"))
            .iter()
            .filter(|it| {
                it.is_object()
                    && py_truthy(it.get("id").unwrap_or(&Value::Null))
                    && py_truthy(it.get("title").unwrap_or(&Value::Null))
            })
            .map(|it| json!({"id": py_str(it.get("id")), "title": py_str(it.get("title"))}))
            .collect();
        if items.is_empty() {
            continue;
        }
        let title = non_empty_or(py_str(group.get("title")), key);
        out.push(json!({"key": key, "title": title, "items": items}));
    }
    out
}

fn site_ui(row: &Value) -> Value {
    let mut ui = row
        .get("ui")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut block = ui
        .get("shortdrama")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let logo = py_str(block.get("logo"));
    if logo.starts_with('/') && !logo.starts_with("//") {
        let (id, _) = site_meta(row);
        block.insert(
            "logo".into(),
            json!(format!(
                "/api/services/{}/media?path={}",
                quote_component(&id),
                quote_component(&logo)
            )),
        );
    }
    ui.insert("shortdrama".into(), Value::Object(block));
    Value::Object(ui)
}

#[derive(Clone)]
struct HubSite {
    service_id: String,
    base: String,
    source: Value,
}
impl HubSite {
    fn site(&self) -> String {
        py_str(self.source.get("id"))
    }
    fn name(&self) -> String {
        let n = py_str(self.source.get("name"));
        if n.is_empty() { self.site() } else { n }
    }
    fn tier(&self) -> String {
        let t = py_str(self.source.get("tier"));
        if t.is_empty() { "serious".into() } else { t }
    }
}

fn hub_rows(inner: &crate::MediaInner) -> Vec<Value> {
    list_sources(inner, "shortdrama")
        .into_iter()
        .filter(is_hub)
        .collect()
}

async fn hub_sources(inner: &crate::MediaInner, row: &Value) -> ApiResult<Vec<Value>> {
    let base = base_of(row);
    if base.is_empty() {
        return Ok(Vec::new());
    }
    let key = format!("sources|{base}");
    if let Some(hit) = inner.hub_cache.get(&key, SOURCES_TTL).await {
        return Ok(crate::util::first_arr_str(Some(&hit)).to_vec());
    }
    let payload = hub_get(inner, &base, "/api/sources", &[]).await?;
    let rows: Vec<Value> = crate::util::first_arr_str(payload.get("sources"))
        .iter()
        .filter(|it| it.is_object() && py_truthy(it.get("id").unwrap_or(&Value::Null)))
        .cloned()
        .collect();
    inner
        .hub_cache
        .put(key, Value::Array(rows.clone()), HUB_CACHE_MAX)
        .await;
    Ok(rows)
}

fn hub_site_cards(row: &Value, sources: &[Value]) -> Vec<Value> {
    let mut cards = Vec::new();
    let service_id = py_str(row.get("id")).trim().to_string();
    for source in sources {
        if !clean_bool(source.get("enabled"), true) {
            continue;
        }
        let site = py_str(source.get("id")).trim().to_string();
        if site.is_empty() {
            continue;
        }
        let desc = {
            let d = py_str(source.get("description"));
            let d = if d.is_empty() {
                py_str(source.get("content"))
            } else {
                d
            };
            d.trim().to_string()
        };
        let mut sd_ui = Map::new();
        sd_ui.insert("subtitle".into(), json!(desc));
        if !service_id.is_empty() {
            let lp = quote_component(&format!("/brand/drama/{site}.png"));
            sd_ui.insert(
                "logo".into(),
                json!(format!(
                    "/api/services/{}/media?path={lp}",
                    quote_component(&service_id)
                )),
            );
        }
        let tier = non_empty_or(py_str(source.get("tier")), "serious");
        let card_name = non_empty_or(py_str(source.get("name")), &site);
        cards.push(json!({"id": site, "name": card_name, "enabled": true, "capabilities": ["catalog", "search", "series", "stream"], "tier": tier, "ui": {"shortdrama": Value::Object(sd_ui)}}));
    }
    cards.sort_by_key(
        |c| match c.get("id").and_then(Value::as_str).unwrap_or("") {
            "hongguo" => 0,
            "huangguoai" => 1,
            _ => 2,
        },
    );
    cards
}

async fn iter_hubs(inner: &crate::MediaInner) -> Vec<HubSite> {
    let rows = hub_rows(inner);
    // 多个短剧 Hub 源并行拉取 sources（各自有 30s 缓存），保持原有顺序拼接
    let lists = futures::future::join_all(rows.into_iter().map(|row| async move {
        let base = base_of(&row);
        if base.is_empty() {
            return Vec::new();
        }
        let service_id = py_str(row.get("id"));
        let Ok(sources) = hub_sources(inner, &row).await else {
            return Vec::new();
        };
        sources
            .into_iter()
            .filter(|source| {
                clean_bool(source.get("enabled"), true)
                    && !py_str(source.get("id")).trim().is_empty()
            })
            .map(|source| HubSite {
                service_id: service_id.clone(),
                base: base.clone(),
                source,
            })
            .collect::<Vec<_>>()
    }))
    .await;
    lists.into_iter().flatten().collect()
}

async fn resolve_hub_site(inner: &crate::MediaInner, site: &str) -> ApiResult<Option<HubSite>> {
    let mut err = None;
    for row in hub_rows(inner) {
        let base = base_of(&row);
        if base.is_empty() {
            continue;
        }
        let sources = match hub_sources(inner, &row).await {
            Ok(s) => s,
            Err(e) => {
                if err.is_none() {
                    err = Some(e);
                }
                continue;
            }
        };
        for source in sources {
            if !clean_bool(source.get("enabled"), true)
                || py_str(source.get("id")).trim().is_empty()
            {
                continue;
            }
            let row_sid = py_str(row.get("id"));
            let src_id = py_str(source.get("id"));
            let composite = format!("hub:{row_sid}:{}", src_id.trim());
            if composite == site || py_str(source.get("id")).trim() == site {
                return Ok(Some(HubSite {
                    service_id: row_sid,
                    base: base.clone(),
                    source,
                }));
            }
        }
    }
    if let Some(e) = err {
        return Err(e);
    }
    Ok(None)
}

async fn hub_ctx(inner: &crate::MediaInner, site: &str) -> ApiResult<Option<HubSite>> {
    // 冲突消歧后的 legacy 复合 routeId 直接走旧站点逻辑，避免 hub 不可达时把错误盖住
    if let Some(rest) = site.strip_prefix("legacy:")
        && !rest.is_empty()
        && legacy_service_row(inner, site).is_some()
    {
        return Ok(None);
    }
    match resolve_hub_site(inner, site).await {
        Ok(v) => Ok(v),
        Err(e) => {
            if legacy_service_row(inner, site).is_some() {
                Ok(None)
            } else {
                Err(e)
            }
        }
    }
}

fn hub_media_url(ctx: &HubSite, value: Option<&Value>) -> String {
    let text = py_str(value).trim().to_string();
    if text.is_empty() {
        return String::new();
    }
    let path = if text.starts_with(&ctx.base) {
        &text[ctx.base.len()..]
    } else if text.starts_with('/') && !text.starts_with("//") {
        &text[..]
    } else {
        ""
    };
    if path.starts_with('/') {
        format!(
            "/api/services/{}/media?path={}",
            quote_component(&ctx.service_id),
            quote_component(path)
        )
    } else {
        text
    }
}

fn hub_card(ctx: &HubSite, item: &Value) -> Value {
    let remarks = py_str(item.get("remarks"));
    let count = safe_int(item.get("episodeCount"), 0);
    let count2 = if count != 0 {
        count
    } else {
        static RE: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new(r"(?:全|共|更新至|更新)\s*(\d+)\s*集").unwrap());
        RE.captures(&remarks)
            .and_then(|c| c[1].parse::<i64>().ok())
            .unwrap_or(0)
    };
    let title = {
        let n = py_str(item.get("name"));
        if n.is_empty() {
            py_str(item.get("title"))
        } else {
            n
        }
    };
    json!({
        "site": ctx.site(), "siteName": ctx.name(), "id": py_str(item.get("id")), "title": title,
        "cover": hub_media_url(ctx, item.get("pic").filter(|v| py_truthy(v)).or_else(|| item.get("cover"))),
        "description": remarks, "season": 1, "episodeCount": count2,
    })
}

fn hub_page(ctx: &HubSite, payload: &Value, _page: i64, limit: i64) -> Value {
    let mut items: Vec<Value> = crate::util::first_arr_str(payload.get("items"))
        .iter()
        .filter(|it| it.is_object() && py_truthy(it.get("id").unwrap_or(&Value::Null)))
        .map(|it| hub_card(ctx, it))
        .collect();
    if limit > 0 {
        items.truncate(limit as usize);
    }
    let next_page = payload
        .get("nextPage")
        .filter(|v| py_truthy(v))
        .or_else(|| payload.get("next_page").filter(|v| py_truthy(v)))
        .map(|v| safe_int(Some(v), 0))
        .unwrap_or(0);
    let has_more = py_truthy(payload.get("hasMore").unwrap_or(&Value::Null))
        || py_truthy(payload.get("has_more").unwrap_or(&Value::Null))
        || next_page > 0;
    let next_page_out = if has_more && next_page > 0 {
        json!(next_page)
    } else {
        Value::Null
    };
    json!({"site": ctx.site(), "siteName": ctx.name(), "items": items, "hasMore": has_more, "nextPage": next_page_out})
}

async fn hub_home(inner: &crate::MediaInner, ctx: &HubSite) -> ApiResult<Value> {
    let key = format!("home|{}|{}", ctx.base, ctx.site());
    if let Some(hit) = inner.hub_cache.get(&key, HOME_TTL).await {
        return Ok(hit);
    }
    let payload = hub_get(
        inner,
        &ctx.base,
        "/api/home",
        &[("source".into(), ctx.site())],
    )
    .await?;
    let home = payload
        .get("sources")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|r| r.get("home"))
        .filter(|h| h.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    inner.hub_cache.put(key, home.clone(), HUB_CACHE_MAX).await;
    Ok(home)
}

fn home_classes(home: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in crate::util::first_arr_str(home.get("class")) {
        let raw = row
            .get("type_id")
            .filter(|v| !v.is_null())
            .or_else(|| row.get("id"));
        let tid = py_str(raw).trim().to_string();
        let title = {
            let a = py_str(row.get("type_name")).trim().to_string();
            if a.is_empty() {
                py_str(row.get("name")).trim().to_string()
            } else {
                a
            }
        };
        if !tid.is_empty() && !title.is_empty() && seen.insert(tid.clone()) {
            out.push(json!({"id": tid, "title": title}));
        }
    }
    out
}

fn home_rankings(home: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in crate::util::first_arr_str(home.get("rankings")) {
        let raw = row
            .get("id")
            .filter(|v| !v.is_null())
            .or_else(|| row.get("tid"));
        let rid = py_str(raw).trim().to_string();
        let title = {
            let a = py_str(row.get("name")).trim().to_string();
            if a.is_empty() {
                py_str(row.get("title")).trim().to_string()
            } else {
                a
            }
        };
        if !rid.is_empty() && !title.is_empty() && seen.insert(rid.clone()) {
            out.push(json!({"id": rid, "title": title}));
        }
    }
    out
}

fn home_filters(home: &Value) -> Vec<Value> {
    let mut groups: Vec<(String, String, Option<&Value>, Option<&Value>)> = Vec::new();
    if let Some(arr) = home.get("filters").and_then(Value::as_array) {
        for group in arr {
            let key = {
                let a = py_str(group.get("key")).trim().to_string();
                if a.is_empty() {
                    py_str(group.get("name")).trim().to_string()
                } else {
                    a
                }
            };
            if key.is_empty() {
                continue;
            }
            let title = {
                let a = py_str(group.get("name")).trim().to_string();
                if a.is_empty() {
                    let b = py_str(group.get("label")).trim().to_string();
                    if b.is_empty() { key.clone() } else { b }
                } else {
                    a
                }
            };
            groups.push((key, title, group.get("options"), group.get("types")));
        }
    } else if let Some(obj) = home.get("filters").and_then(Value::as_object) {
        for (k, v) in obj {
            groups.push((k.clone(), k.clone(), Some(v), None));
        }
    }
    let mut out = Vec::new();
    for (key, title, options, types) in groups {
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for option in crate::util::first_arr_str(options) {
            let raw = option
                .get("value")
                .filter(|v| !v.is_null())
                .or_else(|| option.get("id"));
            let value = py_str(raw).trim().to_string();
            let name = {
                let a = py_str(option.get("name")).trim().to_string();
                if a.is_empty() {
                    py_str(option.get("label")).trim().to_string()
                } else {
                    a
                }
            };
            if !value.is_empty() && seen.insert(value.clone()) {
                out_title_push(&mut items, &value, &name);
            }
        }
        if items.is_empty() {
            continue;
        }
        let mut row = json!({"key": key, "title": title, "items": items});
        let scope: Vec<Value> = crate::util::first_arr_str(types)
            .iter()
            .map(|v| py_str(Some(v)))
            .filter(|s| !s.is_empty())
            .map(Value::String)
            .collect();
        if !scope.is_empty() {
            row["types"] = Value::Array(scope);
        }
        out.push(row);
    }
    out
}

fn out_title_push(items: &mut Vec<Value>, value: &str, name: &str) {
    items.push(json!({"id": value, "title": if name.is_empty() { value } else { name }}));
}

fn parse_filters(q: &QueryMap) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, value) in q.iter() {
        if let Some(rest) = name.strip_prefix("f_") {
            let text = value.trim();
            let key = rest.split('@').next().unwrap_or("");
            if !text.is_empty() && !key.is_empty() {
                out.insert(key.to_string(), json!(text));
            }
        }
    }
    out
}

async fn hub_category(
    inner: &crate::MediaInner,
    ctx: &HubSite,
    tid: &str,
    page: i64,
    filters: &Map<String, Value>,
    limit: i64,
) -> ApiResult<Value> {
    let mut params = vec![
        ("source".into(), ctx.site()),
        ("tid".into(), tid.to_string()),
        ("page".into(), page.to_string()),
    ];
    for (k, v) in filters {
        params.push((format!("f_{k}"), py_str(Some(v))));
    }
    let payload = hub_get_cached(inner, &ctx.base, "/api/category", &params, HOME_TTL).await?;
    Ok(hub_page(ctx, &payload, page, limit))
}

async fn hub_search(
    inner: &crate::MediaInner,
    ctx: &HubSite,
    keyword: &str,
    page: i64,
    limit: i64,
) -> ApiResult<Value> {
    let payload = hub_get_cached(
        inner,
        &ctx.base,
        "/api/search",
        &[
            ("source".into(), ctx.site()),
            ("wd".into(), keyword.to_string()),
            ("page".into(), page.to_string()),
        ],
        HOME_TTL,
    )
    .await?;
    Ok(hub_page(ctx, &payload, page, limit))
}

async fn hub_detail(inner: &crate::MediaInner, ctx: &HubSite, series_id: &str) -> ApiResult<Value> {
    let payload = hub_get_cached(
        inner,
        &ctx.base,
        "/api/detail",
        &[
            ("source".into(), ctx.site()),
            ("id".into(), series_id.to_string()),
        ],
        PLAY_TTL,
    )
    .await?;
    if !payload.is_object()
        || (!py_truthy(payload.get("id").unwrap_or(&Value::Null))
            && !py_truthy(payload.get("name").unwrap_or(&Value::Null)))
    {
        return Err(ApiError::bad_gateway("短剧详情返回异常"));
    }
    let raw_episodes: &[Value] = if let Some(a) = payload.get("episodes").and_then(Value::as_array)
    {
        a
    } else {
        crate::util::first_arr_str(payload.get("routes"))
            .first()
            .and_then(|r| r.get("episodes"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    };
    let mut episodes = Vec::new();
    for (index, item) in raw_episodes.iter().enumerate() {
        if !py_truthy(item.get("id").unwrap_or(&Value::Null)) {
            continue;
        }
        let title = {
            let n = py_str(item.get("name"));
            if n.is_empty() {
                let t = py_str(item.get("title"));
                if t.is_empty() {
                    format!("第{}集", index + 1)
                } else {
                    t
                }
            } else {
                n
            }
        };
        episodes.push(json!({"id": py_str(item.get("id")), "title": title, "episode": index + 1, "duration": 0, "disabled": false}));
    }
    let cid = non_empty_or(py_str(payload.get("id")), series_id);
    let cname = {
        let n = py_str(payload.get("name"));
        if n.is_empty() {
            py_str(payload.get("title"))
        } else {
            n
        }
    };
    let pic = item_or(payload.get("pic"), payload.get("cover"));
    let mut card = hub_card(
        ctx,
        &json!({"id": cid, "name": cname, "pic": pic, "remarks": py_str(payload.get("remarks"))}),
    );
    let ep_count = card
        .get("episodeCount")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if ep_count == 0 {
        card["episodeCount"] = json!(episodes.len());
    }
    Ok(json!({
        "site": card.get("site").cloned().unwrap_or(json!("")), "siteName": card.get("siteName").cloned().unwrap_or(json!("")),
        "id": card.get("id").cloned().unwrap_or(json!("")), "title": card.get("title").cloned().unwrap_or(json!("")),
        "cover": card.get("cover").cloned().unwrap_or(json!("")),
        "description": ({ let d = py_str(payload.get("desc")); if d.is_empty() { py_str(payload.get("description")) } else { d } }),
        "season": 1, "episodeCount": card.get("episodeCount").cloned().unwrap_or(json!(0)), "albumId": "", "complete": true,
        "episodes": episodes, "seasons": [card],
    }))
}

fn item_or(a: Option<&Value>, b: Option<&Value>) -> Value {
    match a {
        Some(v) if py_truthy(v) => v.clone(),
        _ => b.cloned().unwrap_or(Value::Null),
    }
}

async fn hub_resolve_play(
    inner: &crate::MediaInner,
    ctx: &HubSite,
    episode_id: &str,
) -> ApiResult<Value> {
    let key = format!("play|{}|{}|{episode_id}", ctx.base, ctx.site());
    if let Some(hit) = inner.hub_cache.get(&key, PLAY_TTL).await {
        return Ok(hit);
    }
    let payload = hub_get(
        inner,
        &ctx.base,
        "/api/play",
        &[
            ("source".into(), ctx.site()),
            ("id".into(), episode_id.to_string()),
        ],
    )
    .await?;
    let mut url = py_str(payload.get("url"));
    if url.is_empty() {
        return Err(ApiError::bad_gateway("源没有返回可播放地址"));
    }
    if url.starts_with('/') {
        url = format!("{}{url}", ctx.base);
    }
    let direct = py_str(payload.get("directUrl"));
    let check = if !direct.is_empty() { &direct } else { &url };
    let path = url::Url::parse(check)
        .ok()
        .map(|u| u.path().to_lowercase())
        .unwrap_or_else(|| check.to_lowercase());
    let kind = if path.ends_with(".m3u8") || path.ends_with(".m3u") {
        "hls"
    } else {
        "mp4"
    };
    let out = json!({"url": url, "directUrl": direct, "kind": kind, "quality": py_str(payload.get("quality")), "degraded": py_truthy(payload.get("degraded").unwrap_or(&Value::Null))});
    inner.hub_cache.put(key, out.clone(), HUB_CACHE_MAX).await;
    Ok(out)
}

fn load_stream_key_sync(path: &std::path::Path) -> io::Result<Vec<u8>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = std::path::PathBuf::from(format!("{}.lock", path.display()));
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)?;
    lock_file.lock_exclusive()?;
    let mut raw = std::fs::read(path).unwrap_or_default();
    if raw.len() < 32 {
        raw = vec![0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(&raw)?;
        f.flush()?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    let _ = FileExt::unlock(&lock_file);
    drop(lock_file);
    Ok(raw)
}

impl crate::MediaInner {
    pub async fn stream_key(&self) -> ApiResult<Vec<u8>> {
        if let Ok(guard) = self.stream_key_cache.lock()
            && let Some(k) = guard.as_ref()
        {
            return Ok(k.clone());
        }
        let path = self.state.paths.rexhub_data_dir.join("stream.key");
        let key = tokio::task::spawn_blocking(move || load_stream_key_sync(&path))
            .await
            .map_err(|_| ApiError::internal("读取签名密钥失败"))?
            .map_err(|_| ApiError::internal("读取签名密钥失败"))?;
        if let Ok(mut guard) = self.stream_key_cache.lock() {
            *guard = Some(key.clone());
        }
        Ok(key)
    }

    pub async fn sign_shortdrama_token(&self, uid: &str) -> ApiResult<String> {
        let key = self.stream_key().await?;
        Ok(text_stream::sign_stream_token_with(
            uid,
            &key,
            now_secs_f64(),
        ))
    }

    pub async fn verify_shortdrama_token(&self, raw: &str) -> ApiResult<Option<String>> {
        let key = self.stream_key().await?;
        Ok(text_stream::verify_stream_token_with(
            Some(raw.trim()),
            &key,
            now_secs_f64(),
        ))
    }
}

type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

fn boxed_reqwest_stream(resp: reqwest::Response) -> ByteStream {
    Box::pin(resp.bytes_stream().map(|r| r.map_err(io::Error::other)))
}

async fn read_initial(stream: &mut ByteStream, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < max_bytes {
        match stream.next().await {
            Some(Ok(chunk)) if !chunk.is_empty() => out.extend_from_slice(&chunk),
            Some(Ok(_)) => continue,
            _ => break,
        }
    }
    out
}

async fn read_playlist(mut first: Vec<u8>, stream: &mut ByteStream) -> (Vec<u8>, bool) {
    while first.len() < PLAYLIST_MAX {
        match stream.next().await {
            Some(Ok(chunk)) => first.extend_from_slice(&chunk),
            Some(Err(_)) => return (first, false),
            None => return (first, true),
        }
    }
    (first, false)
}

fn chain_prefix(first: Vec<u8>, stream: ByteStream) -> ByteStream {
    if first.is_empty() {
        return stream;
    }
    Box::pin(
        futures::stream::once(async move { Ok::<Bytes, io::Error>(Bytes::from(first)) })
            .chain(stream),
    )
}

fn passthrough_response(
    status: reqwest::StatusCode,
    ct: &str,
    upstream_headers: &reqwest::header::HeaderMap,
    body: ByteStream,
    add_ranges: bool,
) -> Response {
    let mut resp = Response::new(axum::body::Body::from_stream(body));
    *resp.status_mut() = status;
    for key in UPSTREAM_STREAM_HEADERS {
        if let Some(v) = upstream_headers.get(key).filter(|v| !v.is_empty()) {
            resp.headers_mut()
                .insert(header::HeaderName::from_static(key), v.clone());
        }
    }
    if !resp.headers().contains_key(header::CONTENT_TYPE) {
        let effective_ct = if ct.is_empty() { "video/mp4" } else { ct };
        if let Ok(v) = HeaderValue::from_str(effective_ct) {
            resp.headers_mut().insert(header::CONTENT_TYPE, v);
        }
    }
    if add_ranges && !resp.headers().contains_key(header::ACCEPT_RANGES) {
        resp.headers_mut()
            .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    resp
}

fn is_hls_target(target: &str) -> bool {
    let path = url::Url::parse(target)
        .map(|u| u.path().to_lowercase())
        .unwrap_or_else(|_| target.split('?').next().unwrap_or(target).to_lowercase());
    path.ends_with(".m3u8") || path.ends_with(".m3u")
}

fn validate_sub(ctx: &HubSite, sub: &str) -> ApiResult<String> {
    text_stream::validate_sub(&ctx.base, sub).map_err(|code| {
        ApiError::new(
            axum::http::StatusCode::from_u16(code).unwrap_or(axum::http::StatusCode::BAD_REQUEST),
            "非法播放地址",
        )
    })
}

fn sub_url(ctx: &HubSite, episode_id: &str, target: &str, token_query: &str) -> String {
    text_stream::default_sub_url(&ctx.base, &ctx.site(), episode_id, target, token_query)
}

async fn hub_stream_response(
    inner: &crate::MediaInner,
    ctx: &HubSite,
    episode_id: &str,
    range: Option<&str>,
    token_query: &str,
    sub: &str,
) -> ApiResult<Response> {
    let target = if !sub.is_empty() {
        validate_sub(ctx, sub)?
    } else {
        py_str(hub_resolve_play(inner, ctx, episode_id).await?.get("url"))
    };
    let mut req = sd_client(inner, &target, 30, true, true)
        .await
        .get(&target)
        .header("Accept", "*/*");
    if let Some(r) = range.filter(|s| !s.is_empty())
        && !is_hls_target(&target)
    {
        req = req.header("Range", r);
    }
    let upstream = match req.send().await {
        Ok(r) => r,
        Err(_) => return Err(ApiError::service_unavailable("播放源暂不可用")),
    };
    if upstream.status().as_u16() >= 400 {
        let bytes = upstream.bytes().await.unwrap_or_default();
        let msg = error_message_from_text(&String::from_utf8_lossy(&bytes));
        return Err(ApiError::bad_gateway(if msg.is_empty() {
            "播放源请求失败"
        } else {
            &msg
        }));
    }
    let mut ct = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let upstream_headers = upstream.headers().clone();
    let status = upstream.status();
    let mut stream = boxed_reqwest_stream(upstream);
    let first = read_initial(&mut stream, 65536).await;
    if first.is_empty() {
        return Err(ApiError::bad_gateway("播放源返回空内容"));
    }
    let head: String = String::from_utf8_lossy(&first)
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take(16)
        .collect();
    if matches!(ct.as_str(), "" | "text/plain" | "application/octet-stream")
        && head.starts_with("#EXTM3U")
    {
        ct = "application/vnd.apple.mpegurl".into();
    }
    if ct == "application/vnd.apple.mpegurl" || head.starts_with("#EXTM3U") {
        let (playlist, complete) = read_playlist(first, &mut stream).await;
        if !complete {
            return Err(ApiError::bad_gateway("播放清单过大"));
        }
        let text = String::from_utf8_lossy(&playlist);
        let rewritten = text_stream::rewrite_playlist(&text, &target, |abs| {
            sub_url(ctx, episode_id, abs, token_query)
        });
        let mut data = rewritten.into_bytes();
        let len_s = data.len().to_string();
        if let Some(norm) = text_stream::hls_with_vod_type(&data, Some(&len_s)) {
            data = norm;
        }
        let mut resp = Response::new(axum::body::Body::from(data.clone()));
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.apple.mpegurl; charset=utf-8"),
        );
        resp.headers_mut().insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&data.len().to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(resp);
    }
    if matches!(
        ct.as_str(),
        "application/json" | "text/html" | "text/plain" | ""
    ) && matches!(
        head.as_bytes().first(),
        Some(b'{') | Some(b'[') | Some(b'<')
    ) {
        return Err(ApiError::bad_gateway("播放源返回异常内容，请切换剧集重试"));
    }
    let add_ranges = ct.starts_with("video/") || ct.starts_with("audio/");
    Ok(passthrough_response(
        status,
        &ct,
        &upstream_headers,
        chain_prefix(first, stream),
        add_ranges,
    ))
}

async fn legacy_stream_response(
    inner: &crate::MediaInner,
    url: &str,
    range: Option<&str>,
) -> ApiResult<Response> {
    let client_direct = sd_client(inner, url, 20, false, true).await;
    let mut req = client_direct.get(url);
    if let Some(r) = range.filter(|s| !s.is_empty())
        && !is_hls_target(url)
    {
        req = req.header("Range", r);
    }
    let first_resp = req
        .send()
        .await
        .map_err(|_| ApiError::service_unavailable("播放源暂不可用"))?;
    let code = first_resp.status().as_u16();
    let upstream = if [301, 302, 303, 307, 308].contains(&code) {
        let loc = first_resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        drop(first_resp);
        let Some(loc) = loc.filter(|s| !s.is_empty()) else {
            return Err(ApiError::bad_gateway("播放源请求失败"));
        };
        let base_url = url::Url::parse(url).ok();
        let target = base_url
            .and_then(|b| b.join(&loc).ok())
            .map(|u| u.to_string())
            .unwrap_or(loc);
        let follow_client = sd_client(inner, &target, 30, true, true).await;
        let mut freq = follow_client.get(&target)
            .header("User-Agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1")
            .header("Accept", "*/*");
        if let Some(r) = range.filter(|s| !s.is_empty())
            && !is_hls_target(&target)
        {
            freq = freq.header("Range", r);
        }
        freq.send()
            .await
            .map_err(|_| ApiError::service_unavailable("播放源暂不可用"))?
    } else {
        first_resp
    };
    if upstream.status().as_u16() >= 400 {
        return Err(ApiError::bad_gateway("播放源请求失败"));
    }
    let mut ct = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let mut upstream_headers = upstream.headers().clone();
    let status = upstream.status();
    let content_length = upstream
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut stream = boxed_reqwest_stream(upstream);
    let first = read_initial(&mut stream, 65536).await;
    if first.is_empty() {
        return Err(ApiError::bad_gateway("播放源返回空内容"));
    }
    let head_bytes: Vec<u8> = String::from_utf8_lossy(&first)
        .trim_start()
        .bytes()
        .take(16)
        .collect();
    if matches!(
        ct.as_str(),
        "application/json" | "text/html" | "text/plain" | ""
    ) {
        if head_bytes.starts_with(b"#EXTM3U") {
            ct = "application/vnd.apple.mpegurl".into();
            upstream_headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.apple.mpegurl"),
            );
        } else if matches!(head_bytes.first(), Some(b'{') | Some(b'[') | Some(b'<')) {
            return Err(ApiError::bad_gateway("播放源返回异常内容，请切换剧集重试"));
        }
    }
    if ct == "application/vnd.apple.mpegurl" {
        let (playlist, complete) = read_playlist(first, &mut stream).await;
        if complete {
            let mut body = playlist;
            if let Some(norm) = text_stream::hls_with_vod_type(&body, content_length.as_deref()) {
                body = norm;
            }
            let body_len = body.len();
            upstream_headers.remove(header::CONTENT_RANGE);
            if let Ok(v) = HeaderValue::from_str(&body_len.to_string()) {
                upstream_headers.insert(header::CONTENT_LENGTH, v);
            }
            return Ok(passthrough_response(
                StatusCode::OK,
                &ct,
                &upstream_headers,
                chain_prefix(body, stream),
                false,
            ));
        }
        // 清单超过上限：已读部分与剩余流一起透传，保留上游原始头避免 Content-Length 截断
        return Ok(passthrough_response(
            status,
            &ct,
            &upstream_headers,
            chain_prefix(playlist, stream),
            false,
        ));
    }
    let add_ranges = ct.starts_with("video/") || ct.starts_with("audio/");
    Ok(passthrough_response(
        status,
        &ct,
        &upstream_headers,
        chain_prefix(first, stream),
        add_ranges,
    ))
}

fn normalize_short_base(value: &str) -> ApiResult<String> {
    let base = value.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(String::new());
    }
    let parsed = url::Url::parse(base)
        .map_err(|_| ApiError::bad_request("地址需为 http(s):// 开头的有效地址"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ApiError::bad_request("地址需为 http(s):// 开头的有效地址"));
    }
    Ok(base.to_string())
}

fn hub_service_row(inner: &crate::MediaInner) -> Option<Value> {
    let rows = list_services(inner);
    rows.iter()
        .find(|r| {
            r.get("source_kind").and_then(Value::as_str) == Some("shortdrama")
                && (r.get("protocol").and_then(Value::as_str) == Some("drama-hub")
                    || r.get("id").and_then(Value::as_str) == Some(SERVICE_ID_HUB))
        })
        .cloned()
        .or_else(|| {
            rows.into_iter()
                .find(|r| r.get("source_kind").and_then(Value::as_str) == Some("shortdrama"))
        })
}

fn visible_rows(inner: &crate::MediaInner) -> Vec<Value> {
    list_sources(inner, "shortdrama")
        .into_iter()
        .filter(|r| is_hub(r) || endpoint(r, "shortdrama.catalog").is_some())
        .collect()
}

async fn probe_hub(inner: &crate::MediaInner, base: &str) -> Value {
    let c1 = sd_client(inner, base, 8, true, false)
        .await
        .get(format!("{base}/api/health"))
        .header("Accept", "application/json")
        .send()
        .await;
    let health = match c1 {
        Err(e) => {
            return json!({"ok": false, "message": format!("连接失败：{}", rexhub_core::error::sanitize_reqwest_error(&e))});
        }
        Ok(r) if r.status().as_u16() >= 400 => {
            return json!({"ok": false, "message": format!("连接失败：HTTP {}", r.status().as_u16())});
        }
        Ok(r) => match r.json::<Value>().await {
            Ok(v) => v,
            Err(e) => {
                return json!({"ok": false, "message": format!("连接失败：{}", rexhub_core::error::sanitize_reqwest_error(&e))});
            }
        },
    };
    let c2 = sd_client(inner, base, 12, true, false)
        .await
        .get(format!("{base}/api/sources"))
        .header("Accept", "application/json")
        .send()
        .await;
    let payload = match c2 {
        Err(e) => {
            return json!({"ok": false, "message": format!("连接失败：{}", rexhub_core::error::sanitize_reqwest_error(&e))});
        }
        Ok(r) if r.status().as_u16() >= 400 => {
            return json!({"ok": false, "message": format!("连接失败：HTTP {}", r.status().as_u16())});
        }
        Ok(r) => match r.json::<Value>().await {
            Ok(v) => v,
            Err(e) => {
                return json!({"ok": false, "message": format!("连接失败：{}", rexhub_core::error::sanitize_reqwest_error(&e))});
            }
        },
    };
    if !health.is_object() || health.get("ok") == Some(&Value::Bool(false)) {
        return json!({"ok": false, "message": "健康检查未通过"});
    }
    let sources: Vec<&Value> = crate::util::first_arr_str(payload.get("sources"))
        .iter()
        .filter(|s| s.is_object())
        .collect();
    let private = sources
        .iter()
        .filter(|s| py_str(s.get("tier")) == "private")
        .count();
    let serious = sources.len() - private;
    let mut out = json!({
        "ok": true, "message": "连接成功",
        "serviceName": non_empty_or(py_str(health.get("name")), "聚合短剧"),
        "siteCount": sources.len(), "seriousCount": serious, "privateCount": private,
    });
    let version = py_str(health.get("version")).trim().to_string();
    if !version.is_empty() {
        out["version"] = json!(version);
    }
    out
}

async fn probe_stream_kind(inner: &crate::MediaInner, base: &str, path: &str) -> String {
    let url = format!("{base}{path}");
    let probe = format!("{url}{}json=1", if url.contains('?') { "&" } else { "?" });
    let client = sd_client(inner, &probe, 8, false, false).await;
    let Ok(mut resp) = client
        .get(&probe)
        .header("Accept", "application/json, */*")
        .send()
        .await
    else {
        return "mp4".into();
    };
    if [301, 302, 303, 307, 308].contains(&resp.status().as_u16()) {
        let loc = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        return if is_hls_target(loc) { "hls" } else { "mp4" }.into();
    }
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if ct == "application/json" {
        let mut body: Vec<u8> = Vec::new();
        while body.len() < 64 * 1024 {
            match tokio::time::timeout(Duration::from_secs(8), resp.chunk()).await {
                Ok(Ok(Some(c))) if !c.is_empty() => body.extend_from_slice(&c),
                _ => break,
            }
        }
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            return "mp4".into();
        };
        return if is_hls_target(&py_str(v.get("url"))) {
            "hls"
        } else {
            "mp4"
        }
        .into();
    }
    if ct == "application/vnd.apple.mpegurl" {
        return "hls".into();
    }
    if ct.starts_with("video/") || ct.starts_with("audio/") {
        return "mp4".into();
    }
    let mut first: Vec<u8> = Vec::new();
    while first.len() < 4096 {
        match tokio::time::timeout(Duration::from_secs(8), resp.chunk()).await {
            Ok(Ok(Some(c))) if !c.is_empty() => {
                first.extend_from_slice(&c);
                if String::from_utf8_lossy(&first)
                    .trim_start()
                    .starts_with("#EXTM3U")
                {
                    break;
                }
            }
            _ => break,
        }
    }
    if String::from_utf8_lossy(&first)
        .trim_start()
        .starts_with("#EXTM3U")
    {
        "hls".into()
    } else {
        "mp4".into()
    }
}

fn public_stream_url(headers: &HeaderMap, site: &str, episode_id: &str, token: &str) -> String {
    format!(
        "{}/api/shortdrama/{}/episodes/{}/stream?{}",
        crate::util::base_url_from_headers(headers),
        quote_component(site),
        quote_component(episode_id),
        serde_urlencoded::to_string([("token", token)]).unwrap_or_default()
    )
}

pub fn router() -> Router<MediaService> {
    Router::new()
        .route(
            "/api/shortdrama/settings",
            get(settings_get_h).put(settings_put_h),
        )
        .route("/api/shortdrama/sites", get(sites_h))
        .route("/api/shortdrama/test", post(test_h))
        .route("/api/shortdrama/brand/{filename}", get(brand_h))
        .route("/api/shortdrama/search", get(search_all_h))
        .route("/api/shortdrama/{site}/categories", get(categories_h))
        .route("/api/shortdrama/{site}/catalog", get(catalog_h))
        .route("/api/shortdrama/{site}/lists", get(lists_h))
        .route("/api/shortdrama/{site}/rank", get(rank_h))
        .route("/api/shortdrama/{site}/search", get(site_search_h))
        .route("/api/shortdrama/{site}/series/{series_id}", get(series_h))
        .route(
            "/api/shortdrama/{site}/episodes/{episode_id}/play",
            get(play_h),
        )
        .route(
            "/api/shortdrama/{site}/episodes/{episode_id}/stream",
            get(stream_h),
        )
}

async fn sd_session(svc: &MediaService, headers: &HeaderMap) -> Result<(), Response> {
    session_user(&svc.inner.state, headers)
        .await
        .map(|_| ())
        .map_err(|e| e.into_response())
}
async fn sd_admin(svc: &MediaService, headers: &HeaderMap) -> Result<(), Response> {
    session_admin(&svc.inner.state, headers)
        .await
        .map(|_| ())
        .map_err(|e| e.into_response())
}
fn to_resp(r: ApiResult<Value>) -> Response {
    match r {
        Ok(v) => raw_json(v),
        Err(e) => e.into_response(),
    }
}

async fn settings_get_h(State(svc): State<MediaService>, headers: HeaderMap) -> Response {
    crate::resp_try!(sd_session(&svc, &headers).await);
    let row = hub_service_row(&svc.inner);
    let base = row
        .as_ref()
        .map(|r| {
            let ab = r
                .get("api_base")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if ab.is_empty() {
                r.get("url").and_then(Value::as_str).unwrap_or("")
            } else {
                ab
            }
        })
        .unwrap_or("")
        .trim()
        .trim_end_matches('/')
        .to_string();
    let enabled = row
        .as_ref()
        .map(|r| clean_bool(r.get("enabled"), true))
        .unwrap_or(true);
    raw_json(wrap(
        json!({"enabled": enabled, "baseUrl": base, "configured": !base.is_empty()}),
    ))
}

async fn settings_put_h(
    State(svc): State<MediaService>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    crate::resp_try!(sd_admin(&svc, &headers).await);
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let o = crate::resp_try!(body_obj(&body_val));
    let raw_base = if let Some(v) = o.get("baseUrl") {
        let Some(s) = v.as_str() else {
            return crate::util::validation_err(
                "string_type",
                &["body", "baseUrl"],
                "Input should be a valid string",
                None,
            );
        };
        s.to_string()
    } else {
        crate::resp_try!(b_str(o, "base_url", "", None, None))
    };
    let base = match normalize_short_base(&raw_base) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    if base.is_empty() {
        return ApiError::bad_request("请填写服务地址").into_response();
    }
    let enabled = crate::resp_try!(b_bool(o, "enabled", true));
    let prev = hub_service_row(&svc.inner).unwrap_or_else(|| json!({}));
    let mut payload = json!({
        "id": non_empty_or(py_str(prev.get("id")), SERVICE_ID_HUB),
        "name": non_empty_or(py_str(prev.get("name")), "聚合短剧"),
        "category": non_empty_or(py_str(prev.get("category")), "source"),
        "section": non_empty_or(py_str(prev.get("section")), "general"),
        "host": "", "port": 0, "url": py_str(prev.get("url")), "api_base": base,
        "source_kind": "shortdrama", "protocol": "drama-hub",
        "notes": non_empty_or(py_str(prev.get("notes")), "drama-hub 短剧聚合服务（按源分常规 / 私密）"),
        "enabled": enabled,
    });
    if let Some(ui) = prev
        .get("ui")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        payload["ui"] = Value::Object(ui.clone());
    }
    if let Err(e) = save_service(&svc.inner, payload) {
        return ApiError::bad_request(e).into_response();
    }
    svc.inner.sd_cache.clear().await;
    svc.inner.hub_cache.clear().await;
    raw_json(wrap_message(
        json!({"enabled": enabled, "baseUrl": base, "configured": true}),
        "saved",
    ))
}

async fn test_h(State(svc): State<MediaService>, headers: HeaderMap, body: Bytes) -> Response {
    crate::resp_try!(sd_admin(&svc, &headers).await);
    let body_val = crate::resp_try!(crate::util::parse_json_body(&body));
    let o = crate::resp_try!(body_obj(&body_val));
    let raw = if o.get("baseUrl").is_some() {
        crate::resp_try!(b_str(o, "baseUrl", "", None, None))
            .trim()
            .to_string()
    } else {
        crate::resp_try!(b_str(o, "base_url", "", None, None))
            .trim()
            .to_string()
    };
    let base = if !raw.is_empty() {
        match normalize_short_base(&raw) {
            Ok(b) => b,
            Err(e) => return e.into_response(),
        }
    } else {
        let saved = hub_service_row(&svc.inner)
            .and_then(|r| {
                r.get("api_base")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/')
            .to_string();
        if !saved.is_empty()
            && let Err(e) = normalize_short_base(&saved)
        {
            return e.into_response();
        }
        saved
    };
    if base.is_empty() {
        return ApiError::bad_request("请填写服务地址").into_response();
    }
    raw_json(wrap(probe_hub(&svc.inner, &base).await))
}

async fn brand_h(
    State(svc): State<MediaService>,
    Path(filename): Path<String>,
    headers: HeaderMap,
) -> Response {
    crate::resp_try!(sd_session(&svc, &headers).await);
    static RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^[a-z0-9_-]{1,40}\.png$").unwrap());
    if !RE.is_match(&filename) {
        return ApiError::not_found("图标不存在").into_response();
    }
    let target = svc
        .inner
        .state
        .paths
        .root
        .join("web/public/brand/drama")
        .join(&filename);
    match tokio::fs::metadata(&target).await {
        Ok(m) if m.is_file() => match tokio::fs::read(&target).await {
            Ok(bytes) => {
                let mut resp = crate::util::bytes_response(
                    StatusCode::OK,
                    "image/png",
                    bytes,
                    "private, max-age=86400",
                );
                // Starlette FileResponse always advertises byte ranges.
                resp.headers_mut()
                    .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                resp
            }
            Err(_) => ApiError::not_found("图标不存在").into_response(),
        },
        _ => ApiError::not_found("图标不存在").into_response(),
    }
}

async fn sites_h(State(svc): State<MediaService>, headers: HeaderMap) -> Response {
    crate::resp_try!(sd_session(&svc, &headers).await);
    let rows = visible_rows(&svc.inner);
    let mut items: Vec<Value> = Vec::new();
    let mut owners: Vec<String> = Vec::new();
    let mut hub_error: Option<ApiError> = None;
    for row in rows.iter().filter(|r| is_hub(r)) {
        let sources_res = hub_sources(&svc.inner, row).await;
        match sources_res {
            Ok(sources) if !base_of(row).is_empty() => {
                let cards = hub_site_cards(row, &sources);
                for c in cards {
                    items.push(c);
                    owners.push(py_str(row.get("id")));
                }
            }
            Ok(_) => {}
            Err(e) => {
                if hub_error.is_none() {
                    hub_error = Some(e);
                }
            }
        }
    }
    for row in rows.iter().filter(|r| !is_hub(r)) {
        if row_base(row).is_err() {
            continue;
        }
        let (id, name) = site_meta(row);
        items.push(json!({"id": id, "name": name, "enabled": true, "capabilities": ["catalog", "search", "series", "stream"], "tier": "serious", "ui": site_ui(row)}));
        owners.push(String::new());
    }
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for it in &items {
        *counts.entry(py_str(it.get("id"))).or_insert(0) += 1;
    }
    for (i, it) in items.iter_mut().enumerate() {
        let id = py_str(it.get("id"));
        let route_id = if counts.get(&id).copied().unwrap_or(0) > 1 {
            if !owners[i].is_empty() {
                format!("hub:{}:{}", owners[i], id)
            } else {
                format!("legacy:{id}")
            }
        } else {
            id
        };
        it["routeId"] = json!(route_id);
    }
    if items.is_empty()
        && let Some(e) = hub_error
    {
        return e.into_response();
    }
    raw_json(json!({"items": items}))
}

async fn search_all_h(
    State(svc): State<MediaService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let keyword = crate::resp_try!(q_str(&q, "q", "", true, Some(1), Some(100)));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), None));
    let limit = crate::resp_try!(q_i64(&q, "limit", 0, Some(0), Some(24)));
    let tier = crate::resp_try!(q_str(&q, "tier", "serious", false, None, Some(20)));
    crate::resp_try!(sd_session(&svc, &headers).await);
    let mut last_error: Option<ApiError> = None;
    let mut first_payload: Option<Value> = None;
    let hubs: Vec<HubSite> = iter_hubs(&svc.inner)
        .await
        .into_iter()
        .filter(|c| c.tier() == tier)
        .collect();
    if !hubs.is_empty() {
        // 多 Hub 源并行搜索：任一源先返回非空结果即可立即响应，避免空源串行等待
        let mut pending = futures::stream::FuturesUnordered::new();
        for (idx, ctx) in hubs.into_iter().enumerate() {
            let inner = svc.inner.clone();
            let kw = keyword.clone();
            pending.push(async move {
                let res = hub_search(&inner, &ctx, &kw, page, limit).await;
                (idx, res)
            });
        }
        let mut first_empty: Option<(usize, Value)> = None;
        while let Some((idx, res)) = pending.next().await {
            match res {
                Ok(payload) => {
                    let has_items = payload
                        .get("items")
                        .and_then(Value::as_array)
                        .map(|a| !a.is_empty())
                        .unwrap_or(false);
                    if has_items {
                        return raw_json(payload);
                    }
                    if first_empty.as_ref().is_none_or(|(i, _)| idx < *i) {
                        first_empty = Some((idx, payload));
                    }
                }
                Err(e) if matches!(e.status.as_u16(), 404 | 502 | 503) => {
                    if last_error.is_none() {
                        last_error = Some(e);
                    }
                }
                Err(e) => return e.into_response(),
            }
        }
        if let Some((_, first)) = first_empty {
            first_payload = Some(first);
        }
    }
    if let Some(first) = first_payload {
        return raw_json(first);
    }
    let mut first_legacy_empty: Option<Value> = None;
    for row in visible_rows(&svc.inner).into_iter().filter(|r| !is_hub(r)) {
        let (id, name) = site_meta(&row);
        let params = json!({"q": keyword, "page": page});
        match legacy_call(&svc.inner, &row, "shortdrama.search", &params).await {
            Ok(payload) => {
                let page_data = legacy_page(&payload, page, &id, &name, limit);
                if crate::util::first_arr_str(page_data.get("items")).is_empty() {
                    if first_legacy_empty.is_none() {
                        first_legacy_empty = Some(page_data);
                    }
                    continue;
                }
                return raw_json(page_data);
            }
            Err(e) if matches!(e.status.as_u16(), 404 | 502 | 503) => {
                if last_error.is_none() {
                    last_error = Some(e);
                }
            }
            Err(e) => return e.into_response(),
        }
    }
    if let Some(first) = first_legacy_empty {
        return raw_json(first);
    }
    if let Some(e) = last_error {
        return e.into_response();
    }
    ApiError::service_unavailable("暂无可用的短剧服务源").into_response()
}

async fn categories_h(
    State(svc): State<MediaService>,
    Path(site): Path<String>,
    headers: HeaderMap,
) -> Response {
    crate::resp_try!(sd_session(&svc, &headers).await);
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => {
            let home = match hub_home(&svc.inner, &ctx).await {
                Ok(h) => h,
                Err(e) => return e.into_response(),
            };
            let dims: Vec<Value> = home_filters(&home).into_iter().map(|f| json!({"key": f.get("key").cloned().unwrap_or(json!("")), "title": f.get("title").cloned().unwrap_or(json!("")), "items": f.get("items").cloned().unwrap_or(json!([]))})).collect();
            return raw_json(json!({"dimensions": dims}));
        }
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }
    let row = match legacy_row(&svc.inner, &site).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let payload = if endpoint(&row, "shortdrama.categories").is_some() {
        match legacy_call(&svc.inner, &row, "shortdrama.categories", &json!({})).await {
            Ok(p) => p,
            Err(e) => return e.into_response(),
        }
    } else {
        let base = match row_base(&row) {
            Ok(b) => b,
            Err(e) => return e.into_response(),
        };
        match legacy_fetch(&svc.inner, &base, "/v1/categories").await {
            Ok(p) => p,
            Err(e) if e.status.as_u16() == 404 => return raw_json(json!({"dimensions": []})),
            Err(e) => return e.into_response(),
        }
    };
    raw_json(json!({"dimensions": dimensions_from_payload(&payload)}))
}

async fn catalog_h(
    State(svc): State<MediaService>,
    Path(site): Path<String>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), None));
    let limit = crate::resp_try!(q_i64(&q, "limit", 0, Some(0), Some(24)));
    crate::resp_try!(sd_session(&svc, &headers).await);
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => {
            let mut tid = q
                .get("tid")
                .or_else(|| q.get("category"))
                .unwrap_or("")
                .trim()
                .to_string();
            if tid.eq_ignore_ascii_case("all") {
                tid.clear();
            }
            match hub_category(&svc.inner, &ctx, &tid, page, &parse_filters(&q), limit).await {
                Ok(p) => raw_json(p),
                Err(e) => e.into_response(),
            }
        }
        Ok(None) => {
            let row = match legacy_row(&svc.inner, &site).await {
                Ok(r) => r,
                Err(e) => return e.into_response(),
            };
            let (id, name) = site_meta(&row);
            let mut params = json!({"page": page});
            for (k, v) in q.iter() {
                if k == "page" || k == "limit" {
                    continue;
                }
                let text = v.trim();
                if !text.is_empty() && !text.eq_ignore_ascii_case("all") {
                    params[k] = json!(text);
                }
            }
            match legacy_call(&svc.inner, &row, "shortdrama.catalog", &params).await {
                Ok(p) => raw_json(legacy_page(&p, page, &id, &name, limit)),
                Err(e) => e.into_response(),
            }
        }
        Err(e) => e.into_response(),
    }
}

async fn site_search_h(
    State(svc): State<MediaService>,
    Path(site): Path<String>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let keyword = crate::resp_try!(q_str(&q, "q", "", true, Some(1), Some(100)));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), None));
    let limit = crate::resp_try!(q_i64(&q, "limit", 0, Some(0), Some(24)));
    crate::resp_try!(sd_session(&svc, &headers).await);
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => to_resp(hub_search(&svc.inner, &ctx, &keyword, page, limit).await),
        Ok(None) => {
            let row = match legacy_row(&svc.inner, &site).await {
                Ok(r) => r,
                Err(e) => return e.into_response(),
            };
            let (id, name) = site_meta(&row);
            let params = json!({"q": keyword, "page": page});
            match legacy_call(&svc.inner, &row, "shortdrama.search", &params).await {
                Ok(p) => raw_json(legacy_page(&p, page, &id, &name, limit)),
                Err(e) => e.into_response(),
            }
        }
        Err(e) => e.into_response(),
    }
}

async fn lists_h(
    State(svc): State<MediaService>,
    Path(site): Path<String>,
    headers: HeaderMap,
) -> Response {
    crate::resp_try!(sd_session(&svc, &headers).await);
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => {
            let home = match hub_home(&svc.inner, &ctx).await {
                Ok(h) => h,
                Err(e) => return e.into_response(),
            };
            let classes = home_classes(&home);
            let rankings = home_rankings(&home);
            let filters = home_filters(&home);
            let rank_rows = if !rankings.is_empty() {
                rankings.clone()
            } else {
                classes.clone()
            };
            let mut groups = Vec::new();
            if !rank_rows.is_empty() {
                let ranks: Vec<Value> = rank_rows.iter().map(|r| json!({"id": r.get("id").cloned().unwrap_or(json!("")), "title": r.get("title").cloned().unwrap_or(json!("")), "filters": []})).collect();
                groups.push(json!({"id": "shelf", "title": if !rankings.is_empty() { "榜单" } else { "分类" }, "ranks": ranks}));
            }
            return raw_json(
                json!({"groups": groups, "classes": classes, "rankings": rankings, "filters": filters}),
            );
        }
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }
    let row = match legacy_row(&svc.inner, &site).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    if endpoint(&row, "shortdrama.ranks").is_none() {
        return raw_json(
            json!({"groups": [{"id": "default", "title": "推荐", "ranks": [{"id": "hot", "title": "热门", "filters": []}, {"id": "new", "title": "最新", "filters": []}]}]}),
        );
    }
    let payload = match legacy_call(&svc.inner, &row, "shortdrama.ranks", &json!({})).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let mut groups = Vec::new();
    for group in crate::util::first_arr_str(payload.get("groups")) {
        let mut ranks = Vec::new();
        for item in crate::util::first_arr_str(group.get("ranks")) {
            if !py_truthy(item.get("id").unwrap_or(&Value::Null)) {
                continue;
            }
            let mut filters = Vec::new();
            for fg in crate::util::first_arr_str(item.get("filters")) {
                let fitems: Vec<Value> = crate::util::first_arr_str(fg.get("items"))
                    .iter()
                    .filter(|o| o.is_object())
                    .map(|o| json!({"id": py_str(o.get("id")), "title": py_str(o.get("title"))}))
                    .collect();
                if !fitems.is_empty() {
                    filters.push(json!({"title": py_str(fg.get("title")), "items": fitems}));
                }
            }
            ranks.push(json!({"id": py_str(item.get("id")), "title": py_str(item.get("title")), "filters": filters}));
        }
        if !ranks.is_empty() {
            groups.push(json!({"id": py_str(group.get("id")), "title": py_str(group.get("title")), "ranks": ranks}));
        }
    }
    raw_json(json!({"groups": groups}))
}

async fn rank_h(
    State(svc): State<MediaService>,
    Path(site): Path<String>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let group = crate::resp_try!(q_str(&q, "group", "", true, Some(1), Some(60)));
    let rank = crate::resp_try!(q_str(&q, "rank", "", true, Some(1), Some(60)));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), None));
    let filter_id = crate::resp_try!(q_str(&q, "filter", "", false, None, Some(60)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 0, Some(0), Some(24)));
    crate::resp_try!(sd_session(&svc, &headers).await);
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => {
            let mut filters = parse_filters(&q);
            if filters.is_empty()
                && !filter_id.is_empty()
                && let Ok(home) = hub_home(&svc.inner, &ctx).await
            {
                for group in home_filters(&home) {
                    if crate::util::first_arr_str(group.get("items"))
                        .iter()
                        .any(|o| o.get("id").and_then(Value::as_str) == Some(filter_id.as_str()))
                    {
                        if let Some(k) = group.get("key").and_then(Value::as_str) {
                            filters.insert(k.to_string(), json!(filter_id));
                        }
                        break;
                    }
                }
            }
            to_resp(hub_category(&svc.inner, &ctx, &rank, page, &filters, limit).await)
        }
        Ok(None) => {
            let row = match legacy_row(&svc.inner, &site).await {
                Ok(r) => r,
                Err(e) => return e.into_response(),
            };
            let (id, name) = site_meta(&row);
            let payload = if endpoint(&row, "shortdrama.ranks").is_some() {
                legacy_call(
                    &svc.inner,
                    &row,
                    "shortdrama.ranks",
                    &json!({"group": group, "rank": rank, "filter": filter_id, "page": page}),
                )
                .await
            } else {
                let cat = if rank.is_empty() {
                    "hot"
                } else {
                    rank.as_str()
                };
                legacy_call(
                    &svc.inner,
                    &row,
                    "shortdrama.catalog",
                    &json!({"category": cat, "page": page}),
                )
                .await
            };
            match payload {
                Ok(p) => raw_json(legacy_page(&p, page, &id, &name, limit)),
                Err(e) => e.into_response(),
            }
        }
        Err(e) => e.into_response(),
    }
}

async fn series_h(
    State(svc): State<MediaService>,
    Path((site, series_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    crate::resp_try!(sd_session(&svc, &headers).await);
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => return to_resp(hub_detail(&svc.inner, &ctx, &series_id).await),
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }
    let row = match legacy_row(&svc.inner, &site).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let (id, name) = site_meta(&row);
    let payload = match legacy_call(
        &svc.inner,
        &row,
        "shortdrama.detail",
        &json!({"id": series_id}),
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    if !payload.is_object() {
        return ApiError::bad_gateway("短剧详情返回异常").into_response();
    }
    let card = drama_card(&id, &name, &payload);
    let mut episodes = Vec::new();
    for (index, item) in crate::util::first_arr_str(payload.get("episodes"))
        .iter()
        .filter(|it| it.is_object() && it.get("id").map(py_truthy).unwrap_or(false))
        .enumerate()
    {
        let ep_num = {
            let n = safe_int(item.get("episode"), (index + 1) as i64);
            if n == 0 { (index + 1) as i64 } else { n }
        };
        episodes.push(json!({"id": py_str(item.get("id")), "title": py_str(item.get("title")), "episode": ep_num, "duration": safe_int(item.get("duration"), 0), "disabled": py_truthy(item.get("disabled").unwrap_or(&Value::Null))}));
    }
    let mut seasons: Vec<Value> = crate::util::first_arr_str(payload.get("seasons"))
        .iter()
        .filter(|it| it.is_object() && py_truthy(it.get("id").unwrap_or(&Value::Null)))
        .map(|it| drama_card(&id, &name, it))
        .collect();
    if seasons.is_empty() {
        seasons.push(card.clone());
    }
    let card_id = {
        let s = py_str(card.get("id"));
        non_empty_or(s, &series_id)
    };
    let card_ep = safe_int(card.get("episodeCount"), 0);
    let complete = match payload.get("complete") {
        Some(v) => py_truthy(v),
        None => match payload.get("finished") {
            Some(v) => py_truthy(v),
            None => true,
        },
    };
    raw_json(json!({
        "site": card.get("site").cloned().unwrap_or(json!(id)), "siteName": card.get("siteName").cloned().unwrap_or(json!(name)),
        "id": card_id, "title": card.get("title").cloned().unwrap_or(json!("")), "cover": card.get("cover").cloned().unwrap_or(json!("")),
        "description": card.get("description").cloned().unwrap_or(json!("")), "season": card.get("season").cloned().unwrap_or(json!(1)),
        "episodeCount": if card_ep != 0 { card_ep } else { episodes.len() as i64 }, "albumId": "", "complete": complete,
        "episodes": episodes, "seasons": seasons,
    }))
}

async fn play_h(
    State(svc): State<MediaService>,
    Path((site, episode_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let user = match session_user(&svc.inner.state, &headers).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let uid = if user.id != 0 {
        user.id.to_string()
    } else {
        user.username.clone()
    };
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => {
            let info = match hub_resolve_play(&svc.inner, &ctx, &episode_id).await {
                Ok(i) => i,
                Err(e) => return e.into_response(),
            };
            let token = match svc.inner.sign_shortdrama_token(&uid).await {
                Ok(t) => t,
                Err(e) => return e.into_response(),
            };
            let url = public_stream_url(&headers, &site, &episode_id, &token);
            return raw_json(
                json!({"url": url, "headers": {}, "kind": info.get("kind").and_then(Value::as_str).unwrap_or("mp4")}),
            );
        }
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }
    let row = match legacy_row(&svc.inner, &site).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let Some((template, _)) = endpoint(&row, "shortdrama.stream") else {
        return ApiError::not_found("服务未声明播放接口").into_response();
    };
    let base = match row_base(&row) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let token = match svc.inner.sign_shortdrama_token(&uid).await {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let kind = probe_stream_kind(
        &svc.inner,
        &base,
        &fill_path(&template, &json!({"id": episode_id})),
    )
    .await;
    raw_json(
        json!({"url": public_stream_url(&headers, &site, &episode_id, &token), "headers": {}, "kind": kind}),
    )
}

async fn stream_h(
    State(svc): State<MediaService>,
    Path((site, episode_id)): Path<(String, String)>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let token_param = q.get("token").map(str::to_string);
    let signed_uid = match &token_param {
        Some(t) => match svc.inner.verify_shortdrama_token(t).await {
            Ok(u) => u,
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    let token_query = if let Some(uid) = signed_uid {
        let _ = uid;
        token_param.unwrap_or_default()
    } else {
        let user = match session_user(&svc.inner.state, &headers).await {
            Ok(u) => u,
            Err(e) => return e.into_response(),
        };
        let uid = if user.id != 0 {
            user.id.to_string()
        } else {
            user.username.clone()
        };
        match svc.inner.sign_shortdrama_token(&uid).await {
            Ok(t) => t,
            Err(e) => return e.into_response(),
        }
    };
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    match hub_ctx(&svc.inner, &site).await {
        Ok(Some(ctx)) => {
            let sub = q.get("sub").unwrap_or("");
            return match hub_stream_response(
                &svc.inner,
                &ctx,
                &episode_id,
                range,
                &token_query,
                sub,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => e.into_response(),
            };
        }
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }
    let row = match legacy_row(&svc.inner, &site).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let Some((template, _)) = endpoint(&row, "shortdrama.stream") else {
        return ApiError::not_found("服务未声明播放接口").into_response();
    };
    let base = match row_base(&row) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let url = format!("{base}{}", fill_path(&template, &json!({"id": episode_id})));
    match legacy_stream_response(&svc.inner, &url, range).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}
