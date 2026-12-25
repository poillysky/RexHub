use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use rexhub_core::CoreState;
use rexhub_core::error::sanitize_reqwest_error;
use rexhub_core::http::HttpClientOptions;
use rexhub_core::serde_util::{opt_lenient_bool, parse_i64};
use rexhub_core::settings::{LIBRARY_KEY, now_iso_utc};

use crate::network_store;
use crate::state::SystemState;
use crate::util::{
    HError, HResult, PField, as_bool, envelope_ok, flare_host_port, friendly_reqwest_error,
    normalize_flare_url, normalize_proxy_url, parse_pydantic_body, proxy_host_port,
    require_admin_routes, require_user, resolve_library_proxy_url, valid_host_port,
};

pub const TMDB_KEY: &str = "tmdb";
pub const PROXY_URL_ERROR: &str = "代理地址需为 http(s):// 或 socks5:// 开头的有效地址";
pub const FLARE_URL_ERROR: &str = "FlareSolverr 地址需为 http:// 开头的有效地址";
pub const TMDB_SEARCH_URL: &str = "https://api.themoviedb.org/3/search/multi";
pub const PROXY_SAMPLE_URLS: [&str; 3] = [
    "https://httpbin.org/ip",
    "https://api.ipify.org?format=json",
    "https://api.themoviedb.org/3",
];

#[derive(Debug, Clone, Deserialize)]
pub struct TmdbConfig {
    #[serde(default, alias = "apiKey")]
    pub api_key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NetworkConfig {
    #[serde(default, alias = "proxyUrl")]
    pub proxy_url: Option<String>,
    #[serde(default, alias = "proxyEnabled", deserialize_with = "opt_lenient_bool")]
    pub proxy_enabled: Option<bool>,
    #[serde(default, alias = "flareSolverrUrl")]
    pub flare_solverr_url: Option<String>,
    #[serde(
        default,
        alias = "flareSolverrEnabled",
        deserialize_with = "opt_lenient_bool"
    )]
    pub flare_solverr_enabled: Option<bool>,
    #[serde(default, alias = "githubApiUrl")]
    pub github_api_url: Option<String>,
    #[serde(default, alias = "githubToken")]
    pub github_token: Option<String>,
    #[serde(default, alias = "githubMirror")]
    pub github_mirror: Option<String>,
}

fn tmdb_specs() -> [PField; 1] {
    [PField::Str {
        name: "api_key",
        alias: Some("apiKey"),
        required: false,
        min: 0,
        default: "",
    }]
}

fn network_specs() -> [PField; 7] {
    [
        PField::OptStr {
            name: "proxy_url",
            alias: Some("proxyUrl"),
        },
        PField::Bool {
            name: "proxy_enabled",
            alias: Some("proxyEnabled"),
            default: None,
        },
        PField::OptStr {
            name: "flare_solverr_url",
            alias: Some("flareSolverrUrl"),
        },
        PField::Bool {
            name: "flare_solverr_enabled",
            alias: Some("flareSolverrEnabled"),
            default: None,
        },
        PField::OptStr {
            name: "github_api_url",
            alias: Some("githubApiUrl"),
        },
        PField::OptStr {
            name: "github_token",
            alias: Some("githubToken"),
        },
        PField::OptStr {
            name: "github_mirror",
            alias: Some("githubMirror"),
        },
    ]
}

async fn parse_tmdb_config(req: Request) -> HResult<TmdbConfig> {
    let mut vals = parse_pydantic_body(req, &tmdb_specs()).await?;
    Ok(TmdbConfig {
        api_key: vals.remove(0).as_str().unwrap_or("").to_string(),
    })
}

async fn parse_network_config(req: Request) -> HResult<NetworkConfig> {
    let vals = parse_pydantic_body(req, &network_specs()).await?;
    let mut it = vals.into_iter();
    let next_str =
        |it: &mut std::vec::IntoIter<Value>| it.next().and_then(|v| v.as_str().map(str::to_string));
    let proxy_url = next_str(&mut it);
    let proxy_enabled = it.next().and_then(|v| v.as_bool());
    let flare_solverr_url = next_str(&mut it);
    let flare_solverr_enabled = it.next().and_then(|v| v.as_bool());
    let github_api_url = next_str(&mut it);
    let github_token = next_str(&mut it);
    let github_mirror = next_str(&mut it);
    Ok(NetworkConfig {
        proxy_url,
        proxy_enabled,
        flare_solverr_url,
        flare_solverr_enabled,
        github_api_url,
        github_token,
        github_mirror,
    })
}

pub fn router() -> Router<std::sync::Arc<SystemState>> {
    Router::new()
        .route("/api/settings/tmdb", get(get_tmdb).put(put_tmdb))
        .route("/api/settings/tmdb/test", post(test_tmdb))
        .route("/api/settings/network", get(get_network).put(put_network))
        .route("/api/settings/network/test", post(test_network))
        .route("/api/settings/network/flare-test", post(test_flaresolverr))
}

pub fn tmdb_public(raw: Option<&Value>) -> Value {
    let stored = raw
        .and_then(|r| {
            let a = r.get("apiKey");
            if crate::util::py_truthy(a) {
                a
            } else {
                r.get("api_key")
            }
        })
        .map(|v| crate::util::py_str(Some(v)))
        .unwrap_or_default()
        .trim()
        .to_string();
    let hint = if stored.is_empty() {
        String::new()
    } else if stored.chars().count() > 10 {
        let chars: Vec<char> = stored.chars().collect();
        let first: String = chars[..4].iter().collect();
        let last: String = chars[chars.len() - 4..].iter().collect();
        format!("{first}…{last}")
    } else {
        "****".to_string()
    };
    json!({
        "configured": !stored.is_empty(),
        "fromEnv": false,
        "apiKeyHint": hint,
    })
}

fn stored_tmdb_key(raw: &Value) -> String {
    let a = raw.get("apiKey");
    let v = if crate::util::py_truthy(a) {
        a
    } else {
        raw.get("api_key")
    };
    crate::util::py_str(v).trim().to_string()
}

async fn get_tmdb(State(app): State<std::sync::Arc<SystemState>>) -> Response {
    let raw = app.core.settings.get(TMDB_KEY).await.unwrap_or(None);
    let data = tmdb_public(raw.as_ref());
    let msg = if data["configured"].as_bool().unwrap_or(false) {
        "configured"
    } else {
        "not_configured"
    };
    envelope_ok(data, msg)
}

async fn put_tmdb(
    State(app): State<std::sync::Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> crate::util::HResult<Response> {
    require_user(&app.core, &headers).await?;
    let body = parse_tmdb_config(req).await?;
    let prev = app.core.settings.get_dict(TMDB_KEY).await;
    let prev_key = stored_tmdb_key(&prev);
    let next_key = body.api_key.trim();
    let key = if next_key.is_empty() {
        prev_key
    } else {
        next_key.to_string()
    };
    let saved = app
        .core
        .settings
        .put(TMDB_KEY, json!({ "apiKey": key }))
        .await?;
    let mut data = tmdb_public(Some(&saved));
    data["updated_at"] = Value::String(now_iso_utc());
    Ok(envelope_ok(data, "saved"))
}

async fn test_tmdb(
    State(app): State<std::sync::Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> crate::util::HResult<Response> {
    require_user(&app.core, &headers).await?;
    let body = parse_tmdb_config(req).await?;
    let mut key = body.api_key.trim().to_string();
    if key.is_empty() {
        let stored = app.core.settings.get(TMDB_KEY).await.unwrap_or(None);
        if let Some(s) = stored.as_ref() {
            key = stored_tmdb_key(s);
        }
    }
    if key.is_empty() {
        return Err(HError::bad_request("请先填写 TMDB API Key"));
    }
    let endpoint = std::env::var("REXHUB_TMDB_TEST_ENDPOINT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| TMDB_SEARCH_URL.to_string());
    let (data, msg) = run_tmdb_test(&app.core, &key, &endpoint).await?;
    Ok(envelope_ok(data, &msg))
}

pub async fn run_tmdb_test(
    core: &CoreState,
    key: &str,
    endpoint: &str,
) -> crate::util::HResult<(Value, String)> {
    let proxy = resolve_library_proxy_url(core).await;
    let mut opts = HttpClientOptions::new()
        .with_timeout_secs(12)
        .with_connect_timeout_secs(4)
        .with_redirects(true, 10);
    if !proxy.is_empty() {
        opts = opts.with_proxy(proxy);
    }
    let client = core.http.client(opts);
    let res = client
        .get(endpoint)
        .query(&[
            ("api_key", key),
            ("query", "超人"),
            ("language", "zh-CN"),
            ("include_adult", "false"),
        ])
        .send()
        .await;
    let r = match res {
        Ok(r) => r,
        Err(e) => {
            return Err(HError::bad_gateway(format!(
                "无法连接 TMDB: {}",
                sanitize_reqwest_error(&e)
            )));
        }
    };
    let status = r.status();
    if status.as_u16() == 401 {
        return Err(HError::bad_request("API Key 无效"));
    }
    if !status.is_success() {
        return Err(HError::bad_gateway(format!(
            "TMDB 返回 {}",
            status.as_u16()
        )));
    }
    let body: Value = r.json().await.map_err(|_| {
        HError::http(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "内部服务错误",
        )
    })?;
    let total = match body.get("total_results") {
        Some(v) if crate::util::py_truthy(Some(v)) => parse_i64(v).unwrap_or(0),
        _ => 0,
    };
    Ok((
        json!({ "ok": true, "totalResults": total }),
        format!("测试成功，命中约 {total} 条"),
    ))
}

pub async fn network_public(core: &CoreState, raw: Option<&Value>) -> Value {
    let mut stored = String::new();
    let mut enabled_raw: Option<&Value> = None;
    let mut flare_stored = String::new();
    let mut flare_enabled_raw: Option<&Value> = None;
    if let Some(obj) = raw.and_then(Value::as_object) {
        let p = match obj
            .get("proxyUrl")
            .filter(|v| crate::util::py_truthy(Some(v)))
        {
            Some(v) => crate::util::py_str(Some(v)),
            None => crate::util::py_str(obj.get("proxy_url")),
        };
        stored = normalize_proxy_url(&p);
        enabled_raw = obj
            .get("proxyEnabled")
            .filter(|v| !v.is_null())
            .or_else(|| obj.get("proxy_enabled").filter(|v| !v.is_null()));
        let f = obj
            .get("flareSolverrUrl")
            .filter(|v| crate::util::py_truthy(Some(v)))
            .or_else(|| {
                obj.get("flare_solverr_url")
                    .filter(|v| crate::util::py_truthy(Some(v)))
            })
            .or_else(|| obj.get("flaresolverrUrl"));
        flare_stored = normalize_flare_url(&crate::util::py_str(f));
        flare_enabled_raw = obj
            .get("flareSolverrEnabled")
            .filter(|v| !v.is_null())
            .or_else(|| obj.get("flare_solverr_enabled").filter(|v| !v.is_null()));
    }
    let enabled = as_bool(enabled_raw, !stored.is_empty());
    let active = !stored.is_empty() && enabled;
    let flare_enabled = as_bool(flare_enabled_raw, !flare_stored.is_empty());
    let flare_active = !flare_stored.is_empty() && flare_enabled;
    let gh = network_store::github_settings(core);
    let proxy_scheme = stored
        .split_once("://")
        .map(|(s, _)| s.to_string())
        .unwrap_or_default();
    json!({
        "proxyUrl": proxy_host_port(&stored),
        "proxyScheme": proxy_scheme,
        "proxyEnabled": active,
        "configured": active,
        "flareSolverrUrl": flare_host_port(&flare_stored),
        "flareSolverrEnabled": flare_active,
        "flareSolverrConfigured": flare_active,
        "githubApiUrl": gh["api_url"],
        "githubTokenSet": gh["token_set"],
        "githubMirror": gh["mirror"],
        "githubMirrorPresets": gh["mirror_presets"],
    })
}

fn draft_proxy_url(raw: Option<&str>) -> HResult<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    if raw.trim().is_empty() {
        return Ok(Some(String::new()));
    }
    let normalized = normalize_proxy_url(raw);
    if normalized.is_empty() || !valid_host_port(&normalized) {
        return Err(HError::bad_request(PROXY_URL_ERROR));
    }
    Ok(Some(normalized))
}

fn draft_flare_url(raw: Option<&str>) -> HResult<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    if raw.trim().is_empty() {
        return Ok(Some(String::new()));
    }
    let normalized = normalize_flare_url(raw);
    if normalized.is_empty() || !valid_host_port(&normalized) {
        return Err(HError::bad_request(FLARE_URL_ERROR));
    }
    Ok(Some(normalized))
}

async fn get_network(
    State(app): State<std::sync::Arc<SystemState>>,
    headers: HeaderMap,
) -> crate::util::HResult<Response> {
    require_user(&app.core, &headers).await?;
    let raw = app.core.settings.get(LIBRARY_KEY).await.unwrap_or(None);
    let data = network_public(&app.core, raw.as_ref()).await;
    let msg = if data["configured"].as_bool().unwrap_or(false) {
        "configured"
    } else {
        "not_configured"
    };
    Ok(envelope_ok(data, msg))
}

async fn put_network(
    State(app): State<std::sync::Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> crate::util::HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let body = parse_network_config(req).await?;
    let proxy_new = draft_proxy_url(body.proxy_url.as_deref())?;
    let flare_new = draft_flare_url(body.flare_solverr_url.as_deref())?;

    network_store::save_github(
        &app.core,
        body.github_api_url.as_deref(),
        body.github_token.as_deref(),
        body.github_mirror.as_deref(),
    )
    .await
    .map_err(HError::bad_request)?;

    let proxy_enabled = body.proxy_enabled;
    let flare_enabled = body.flare_solverr_enabled;
    let saved = app
        .core
        .settings
        .update(LIBRARY_KEY, move |prev| {
            let mut next_val = prev.as_object().cloned().unwrap_or_default();
            if let Some(ref pn) = proxy_new {
                let prev_url = crate::util::py_str(
                    next_val
                        .get("proxyUrl")
                        .filter(|v| crate::util::py_truthy(Some(v)))
                        .or_else(|| next_val.get("proxy_url")),
                );
                let previous = normalize_proxy_url(&prev_url);
                let merged = crate::util::keep_proxy_auth(&previous, pn);
                next_val.insert("proxyUrl".into(), Value::String(merged));
                next_val.remove("proxy_url");
            }
            if let Some(b) = proxy_enabled {
                next_val.insert("proxyEnabled".into(), Value::Bool(b));
            } else if proxy_new.as_deref() == Some("") {
                next_val.insert("proxyEnabled".into(), Value::Bool(false));
            } else if proxy_new.is_some()
                && !next_val.contains_key("proxyEnabled")
                && !next_val.contains_key("proxy_enabled")
            {
                let enabled = next_val
                    .get("proxyUrl")
                    .map(|v| crate::util::py_truthy(Some(v)))
                    .unwrap_or(false);
                next_val.insert("proxyEnabled".into(), Value::Bool(enabled));
            }
            next_val.remove("proxy_enabled");

            if let Some(ref fn_url) = flare_new {
                let prev_flare_raw = crate::util::py_str(
                    next_val
                        .get("flareSolverrUrl")
                        .filter(|v| crate::util::py_truthy(Some(v)))
                        .or_else(|| next_val.get("flare_solverr_url")),
                );
                let previous = normalize_flare_url(&prev_flare_raw);
                let merged = crate::util::keep_proxy_auth(&previous, fn_url);
                next_val.insert("flareSolverrUrl".into(), Value::String(merged));
                next_val.remove("flare_solverr_url");
            }
            if let Some(b) = flare_enabled {
                next_val.insert("flareSolverrEnabled".into(), Value::Bool(b));
            } else if flare_new.as_deref() == Some("") {
                next_val.insert("flareSolverrEnabled".into(), Value::Bool(false));
            } else if flare_new.is_some()
                && !next_val.contains_key("flareSolverrEnabled")
                && !next_val.contains_key("flare_solverr_enabled")
            {
                let enabled = next_val
                    .get("flareSolverrUrl")
                    .map(|v| crate::util::py_truthy(Some(v)))
                    .unwrap_or(false);
                next_val.insert("flareSolverrEnabled".into(), Value::Bool(enabled));
            }
            next_val.remove("flare_solverr_enabled");
            Value::Object(next_val)
        })
        .await?;
    let mut data = network_public(&app.core, Some(&saved)).await;
    data["updated_at"] = Value::String(now_iso_utc());
    Ok(envelope_ok(data, "saved"))
}

async fn test_network(
    State(app): State<std::sync::Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> crate::util::HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let body = parse_network_config(req).await?;
    let raw = app.core.settings.get_dict(LIBRARY_KEY).await;
    let stored = normalize_proxy_url(&crate::util::py_str(
        raw.get("proxyUrl")
            .filter(|v| crate::util::py_truthy(Some(v)))
            .or_else(|| raw.get("proxy_url")),
    ));
    let proxy = match draft_proxy_url(body.proxy_url.as_deref())? {
        Some(s) if !s.is_empty() => crate::util::keep_proxy_auth(&stored, &s),
        _ => stored,
    };
    if proxy.is_empty() {
        return Err(HError::bad_request("请先填写代理地址"));
    }
    let urls_owned: Vec<String> = std::env::var("REXHUB_PROXY_SAMPLE_URLS")
        .ok()
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| PROXY_SAMPLE_URLS.iter().map(|s| s.to_string()).collect());
    let urls: Vec<&str> = urls_owned.iter().map(String::as_str).collect();
    let (data, msg) = run_network_test(&app.core, &proxy, &urls).await?;
    Ok(envelope_ok(data, &msg))
}

pub async fn run_network_test(
    core: &CoreState,
    proxy: &str,
    sample_urls: &[&str],
) -> crate::util::HResult<(Value, String)> {
    let opts = HttpClientOptions::new()
        .with_timeout_secs(12)
        .with_redirects(false, 0)
        .with_proxy(proxy);
    let client = core.http.client(opts);
    let mut last_err = String::new();
    for sample_url in sample_urls {
        match client.get(*sample_url).send().await {
            Ok(r) => {
                let status = r.status();
                let code = status.as_u16();
                let ok = code < 500;
                let bytes = r.bytes().await.unwrap_or_default();
                let detail = if !bytes.is_empty() {
                    serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .filter(|v| v.is_object())
                        .unwrap_or_else(|| json!({ "status": code }))
                } else {
                    json!({ "status": code })
                };
                let msg = if ok {
                    "代理正常".to_string()
                } else {
                    format!("代理失败（HTTP {code}）")
                };
                return Ok((
                    json!({
                        "ok": ok,
                        "proxyUrl": proxy_host_port(proxy),
                        "detail": detail,
                    }),
                    msg,
                ));
            }
            Err(e) => {
                last_err = friendly_reqwest_error(&e);
            }
        }
    }
    if last_err.is_empty() {
        last_err = "无法连接代理或目标站超时".to_string();
    }
    Err(HError::bad_gateway(format!("代理测试失败：{last_err}")))
}

async fn test_flaresolverr(
    State(app): State<std::sync::Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> crate::util::HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let body = parse_network_config(req).await?;
    let raw = app.core.settings.get_dict(LIBRARY_KEY).await;
    let stored = normalize_flare_url(&crate::util::py_str(
        raw.get("flareSolverrUrl")
            .filter(|v| crate::util::py_truthy(Some(v)))
            .or_else(|| raw.get("flare_solverr_url")),
    ));
    let flare = match draft_flare_url(body.flare_solverr_url.as_deref())? {
        Some(s) if !s.is_empty() => crate::util::keep_proxy_auth(&stored, &s),
        _ => stored,
    };
    if flare.is_empty() {
        return Err(HError::bad_request("请先填写 FlareSolverr 地址"));
    }
    match flaresolverr_ping(&app.core, &flare).await {
        Ok(detail) => Ok(envelope_ok(
            json!({
                "ok": true,
                "flareSolverrUrl": flare_host_port(&flare),
                "detail": detail,
            }),
            "FlareSolverr 正常",
        )),
        Err(msg) => Err(HError::bad_gateway(format!(
            "FlareSolverr 测试失败：{}",
            crate::util::friendly_probe_error_text(&msg)
        ))),
    }
}

pub async fn flaresolverr_ping(core: &CoreState, base_url: &str) -> Result<Value, String> {
    let base = normalize_flare_url(base_url);
    if base.is_empty() {
        return Err("请先填写 FlareSolverr 地址".to_string());
    }
    let opts = HttpClientOptions::new()
        .with_timeout_secs(12)
        .with_connect_timeout_secs(8)
        .with_redirects(false, 0);
    let client = core.http.client(opts);
    let endpoint = format!("{}/v1", base.trim_end_matches('/'));
    let r = client
        .post(&endpoint)
        .json(&json!({ "cmd": "sessions.list" }))
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| crate::util::friendly_reqwest_error(&e))?;
    let status = r.status();
    if status.as_u16() >= 400 {
        return Err(format!("FlareSolverr HTTP {}", status.as_u16()));
    }
    let bytes = r
        .bytes()
        .await
        .map_err(|e| crate::util::friendly_reqwest_error(&e))?;
    let data: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?
    };
    if !data.is_object() {
        return Err("FlareSolverr 响应无效".to_string());
    }
    let st = crate::util::py_str(
        data.get("status")
            .filter(|v| crate::util::py_truthy(Some(v))),
    )
    .to_ascii_lowercase();
    if st != "ok" {
        let msg_val = data
            .get("message")
            .filter(|v| crate::util::py_truthy(Some(v)))
            .or_else(|| {
                data.get("status")
                    .filter(|v| crate::util::py_truthy(Some(v)))
            });
        let msg = msg_val
            .map(|v| crate::util::py_str(Some(v)))
            .unwrap_or_else(|| "unknown".to_string());
        return Err(format!("FlareSolverr 失败：{msg}"));
    }
    let version = data
        .get("version")
        .filter(|v| crate::util::py_truthy(Some(v)))
        .or_else(|| data.get("startTimestamp"))
        .cloned()
        .unwrap_or(Value::Null);
    let sessions = data
        .get("sessions")
        .filter(|v| v.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]));
    Ok(json!({
        "ok": true,
        "version": version,
        "sessions": sessions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::any;
    use rexhub_core::AppPaths;
    use serde_json::json;
    use tempfile::TempDir;

    struct MockServer {
        base: String,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn spawn_mock(router: Router) -> MockServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        MockServer {
            base: format!("http://{addr}"),
            handle,
        }
    }

    async fn test_core() -> (TempDir, CoreState) {
        let dir = TempDir::new().unwrap();
        let state = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
            .await
            .unwrap();
        (dir, state)
    }

    #[test]
    fn pure_url_and_hint_helpers_match_python() {
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890/"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(normalize_proxy_url("ftp://a:21"), "");
        assert_eq!(
            proxy_host_port("http://user:pass@127.0.0.1:7890"),
            "127.0.0.1:7890"
        );
        assert_eq!(proxy_host_port("http://[::1]:7891"), "[::1]:7891");
        assert_eq!(
            normalize_flare_url("127.0.0.1:8191/v1/"),
            "http://127.0.0.1:8191"
        );
        assert_eq!(
            flare_host_port("http://user:pw@localhost:8191/v1"),
            "localhost:8191"
        );
        assert_eq!(
            crate::util::keep_proxy_auth("http://u:p@127.0.0.1:7890", "http://127.0.0.1:7890"),
            "http://u:p@127.0.0.1:7890"
        );
        assert_eq!(
            crate::util::keep_proxy_auth("http://u:p@127.0.0.1:7890", "http://127.0.0.1:7891"),
            "http://127.0.0.1:7891"
        );

        assert_eq!(
            tmdb_public(Some(&json!({"apiKey": "1234567890"})))["apiKeyHint"],
            "****"
        );
        assert_eq!(
            tmdb_public(Some(&json!({"api_key": "abcdefghijklmno"})))["apiKeyHint"],
            "abcd…lmno"
        );
        assert_eq!(
            tmdb_public(Some(&json!({"apiKey": "abcdefghijklmno"})))["configured"],
            true
        );
        assert!(
            tmdb_public(Some(&json!({"apiKey": "abcdefghijklmno"})))
                .get("apiKey")
                .is_none()
        );
    }

    #[tokio::test]
    async fn tmdb_test_against_local_mock_server() {
        let (_dir, core) = test_core().await;
        let mock = spawn_mock(
            Router::new()
                .route(
                    "/ok",
                    any(|| async { axum::Json(json!({"total_results": 1234})) }),
                )
                .route(
                    "/unauth",
                    any(|| async { (StatusCode::UNAUTHORIZED, "bad key").into_response() }),
                )
                .route(
                    "/fail",
                    any(|| async { (StatusCode::BAD_GATEWAY, "err").into_response() }),
                )
                .route(
                    "/zero",
                    any(|| async { axum::Json(json!({"total_results": null})) }),
                ),
        )
        .await;

        let (data, msg) = run_tmdb_test(&core, "key123", &format!("{}/ok", mock.base))
            .await
            .unwrap();
        assert_eq!(data, json!({"ok": true, "totalResults": 1234}));
        assert_eq!(msg, "测试成功，命中约 1234 条");

        let (data_zero, _) = run_tmdb_test(&core, "key123", &format!("{}/zero", mock.base))
            .await
            .unwrap();
        assert_eq!(data_zero["totalResults"], 0);

        let err = run_tmdb_test(&core, "key123", &format!("{}/unauth", mock.base))
            .await
            .unwrap_err();
        assert_eq!(err.0.status(), StatusCode::BAD_REQUEST);

        let err = run_tmdb_test(&core, "key123", &format!("{}/fail", mock.base))
            .await
            .unwrap_err();
        assert_eq!(err.0.status(), StatusCode::BAD_GATEWAY);

        let err = run_tmdb_test(&core, "key123", "http://127.0.0.1:1/unreachable")
            .await
            .unwrap_err();
        assert_eq!(err.0.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn network_test_with_local_mock_proxy_success_and_failure() {
        let (_dir, core) = test_core().await;
        let proxy_mock = spawn_mock(Router::new().fallback(any(|| async {
            axum::Json(json!({"origin": "mock-proxy"}))
        })))
        .await;
        let (data, msg) = run_network_test(
            &core,
            &proxy_mock.base,
            &["http://httpbin.local/ip", "http://other.local/"],
        )
        .await
        .unwrap();
        assert_eq!(data["ok"], true);
        assert_eq!(data["detail"]["origin"], "mock-proxy");
        assert_eq!(
            data["proxyUrl"],
            proxy_mock.base.trim_start_matches("http://")
        );
        assert_eq!(msg, "代理正常");

        let fail_proxy = spawn_mock(Router::new().fallback(any(|| async {
            (StatusCode::SERVICE_UNAVAILABLE, "down").into_response()
        })))
        .await;
        let (data, msg) = run_network_test(&core, &fail_proxy.base, &["http://httpbin.local/ip"])
            .await
            .unwrap();
        assert_eq!(data["ok"], false);
        assert_eq!(msg, "代理失败（HTTP 503）");

        let err = run_network_test(
            &core,
            "http://127.0.0.1:1",
            &["http://127.0.0.1:1/a", "http://127.0.0.1:1/b"],
        )
        .await
        .unwrap_err();
        assert_eq!(err.0.status(), StatusCode::BAD_GATEWAY);
    }
}
