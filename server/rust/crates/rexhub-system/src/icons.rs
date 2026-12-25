use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};

use rexhub_core::CoreState;
use rexhub_core::error::{ApiError, sanitize_reqwest_error};
use rexhub_core::http::HttpClientOptions;
use rexhub_core::serde_util::QueryMap;
use rexhub_core::ssrf::{PinnedClientOptions, build_pinned_client_opts, is_public_ip};

use crate::network_store;
use crate::state::SystemState;
use crate::util::{
    HError, HResult, json_resp, py_quote, py_quote_path, py_str, py_truthy, require_admin_guard,
    require_query, require_session_guard, resolve_library_proxy_url,
};

pub const MAX_ICON_LIBRARIES: usize = 20;
pub const DEFAULT_ICON_LIBRARIES: [&str; 4] = [
    "https://github.com/xushier/HD-Icons",
    "https://github.com/homarr-labs/dashboard-icons",
    "https://github.com/icons8/flat-color-icons",
    "https://github.com/xandemon/developer-icons",
];
const IMAGE_EXT: [&str; 6] = [".png", ".jpg", ".jpeg", ".svg", ".webp", ".gif"];
const ASSET_HOSTS: [&str; 3] = [
    "raw.githubusercontent.com",
    "cdn.jsdelivr.net",
    "github.com",
];
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICON_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;
const MEDIA_CACHE_MAX: usize = 256;
const MEDIA_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const META_TTL_SECS: u64 = 600;
const JSON_DOCS_MAX: usize = 32;
const REPO_DESCS_MAX: usize = 256;
const PREVIEW_LIMIT: usize = 1000;
const AGGREGATE_NAMES: [&str; 4] = ["icons.svg", "sprite.svg", "all.svg", "icon-set.svg"];
const JSDELIVR_DATA: &str = "https://data.jsdelivr.com/v1/packages/gh";
const JSDELIVR_CDN: &str = "https://cdn.jsdelivr.net/gh";
const GITHUB_RAW: &str = "https://raw.githubusercontent.com";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchPolicy {
    pub allow_private: bool,
    pub allow_any_asset_host: bool,
}

impl FetchPolicy {
    pub const STRICT: Self = Self {
        allow_private: false,
        allow_any_asset_host: false,
    };

    pub fn cache_tag(&self) -> &'static str {
        if self.allow_private || self.allow_any_asset_host {
            "local"
        } else {
            "strict"
        }
    }
}

#[derive(Clone, Debug)]
pub struct IconUpstreamBases {
    pub jsdelivr_data: String,
    pub jsdelivr_cdn: String,
    pub github_raw: String,
}

impl Default for IconUpstreamBases {
    fn default() -> Self {
        // Optional process-env overrides let isolated diff harnesses point fixed upstream
        // origins at 127.0.0.1 mock servers without `set_var` in Rust tests.
        let base = |key: &str, default: &str| {
            std::env::var(key)
                .ok()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default.to_string())
        };
        Self {
            jsdelivr_data: base("REXHUB_ICON_JSDELIVR_DATA", JSDELIVR_DATA),
            jsdelivr_cdn: base("REXHUB_ICON_JSDELIVR_CDN", JSDELIVR_CDN),
            github_raw: base("REXHUB_ICON_GITHUB_RAW", GITHUB_RAW),
        }
    }
}

#[derive(Deserialize)]
struct IconLibrariesPayload {
    #[serde(default)]
    urls: Vec<String>,
}

async fn parse_icon_libraries_body(req: axum::extract::Request) -> HResult<IconLibrariesPayload> {
    let bytes = axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024)
        .await
        .map_err(|_| HError::bad_request("读取请求体失败"))?;
    if bytes.is_empty() {
        return Err(crate::util::missing_body_herror());
    }
    let val: Value =
        serde_json::from_slice(&bytes).map_err(|e| crate::util::json_invalid_herror(&e, &bytes))?;
    let Some(obj) = val.as_object() else {
        return Err(crate::util::validation_errors_herror(vec![json!({
            "loc": ["body"],
            "type": "model_attributes_type",
            "msg": "Input should be a valid dictionary or object to extract fields from",
        })]));
    };
    let Some(urls_val) = obj.get("urls") else {
        return Ok(IconLibrariesPayload { urls: Vec::new() });
    };
    let Some(arr) = urls_val.as_array() else {
        return Err(crate::util::validation_errors_herror(vec![json!({
            "loc": ["body", "urls"], "type": "list_type", "msg": "Input should be a valid list",
        })]));
    };
    let mut urls = Vec::with_capacity(arr.len());
    let mut errors = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        match item.as_str() {
            Some(s) => urls.push(s.to_string()),
            None => errors.push(json!({
                "loc": ["body", "urls", i.to_string()],
                "type": "string_type",
                "msg": "Input should be a valid string",
            })),
        }
    }
    if !errors.is_empty() {
        return Err(crate::util::validation_errors_herror(errors));
    }
    Ok(IconLibrariesPayload { urls })
}

pub fn router() -> Router<Arc<SystemState>> {
    Router::new()
        .route(
            "/api/settings/icon-libraries",
            get(get_icon_libraries).put(put_icon_libraries),
        )
        .route(
            "/api/settings/icon-libraries/preview",
            get(preview_icon_library),
        )
        .route(
            "/api/settings/icon-libraries/thumb",
            get(icon_library_thumb),
        )
        .route(
            "/api/settings/icon-libraries/asset",
            get(icon_library_asset),
        )
        .route(
            "/api/settings/icon-libraries/cover",
            get(icon_library_cover),
        )
        .route("/api/settings/icon-libraries/info", get(icon_library_info))
}

fn appearance_path(core: &CoreState) -> std::path::PathBuf {
    core.paths.rexhub_data_dir.join("appearance.json")
}

fn is_valid_icon_url(url: &str) -> bool {
    match url::Url::parse(url) {
        Ok(u) => {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().map(|h| !h.is_empty()).unwrap_or(false)
        }
        Err(_) => false,
    }
}

pub fn default_icon_libraries() -> Vec<String> {
    DEFAULT_ICON_LIBRARIES
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn icon_libraries(core: &CoreState) -> Vec<String> {
    let path = appearance_path(core);
    let raw = core.json.read_value(&path);
    let Some(arr) = raw
        .as_ref()
        .and_then(|r| r.get("icon_libraries"))
        .and_then(Value::as_array)
    else {
        return default_icon_libraries();
    };
    let mut urls: Vec<String> = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            let value = s.trim();
            if is_valid_icon_url(value) && !urls.iter().any(|u| u == value) {
                urls.push(value.to_string());
            }
        }
    }
    urls
}

pub fn save_icon_libraries(core: &CoreState, urls: &[String]) -> Result<Vec<String>, String> {
    let mut cleaned: Vec<String> = Vec::new();
    for item in urls {
        let value = item.trim();
        if value.is_empty() {
            continue;
        }
        if !is_valid_icon_url(value) {
            return Err("图标库地址必须是 http 或 https 开头的完整链接".to_string());
        }
        if !cleaned.iter().any(|u| u == value) {
            cleaned.push(value.to_string());
        }
    }
    if cleaned.len() > MAX_ICON_LIBRARIES {
        return Err(format!("图标库最多配置 {MAX_ICON_LIBRARIES} 个"));
    }
    let to_store = cleaned.clone();
    core.json
        .update_value(&appearance_path(core), json!({}), move |cur| {
            let mut map = cur.as_object().cloned().unwrap_or_default();
            map.insert("icon_libraries".into(), json!(to_store));
            Value::Object(map)
        })
        .map_err(|e| e.to_string())?;
    Ok(cleaned)
}

async fn get_icon_libraries(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    Ok(json_resp(json!({
        "urls": icon_libraries(&app.core),
        "defaults": default_icon_libraries(),
    })))
}

async fn put_icon_libraries(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    req: axum::extract::Request,
) -> HResult<Response> {
    require_admin_guard(&app.core, &headers).await?;
    let payload = parse_icon_libraries_body(req).await?;
    let urls = save_icon_libraries(&app.core, &payload.urls).map_err(HError::bad_request)?;
    Ok(json_resp(json!({
        "urls": urls,
        "defaults": default_icon_libraries(),
    })))
}

fn is_json_library(url: &str) -> bool {
    let s = url.trim();
    match url::Url::parse(s) {
        Ok(u) => u.path().to_ascii_lowercase().ends_with(".json"),
        Err(_) => {
            let p = s.split(['?', '#']).next().unwrap_or(s);
            p.to_ascii_lowercase().ends_with(".json")
        }
    }
}

fn github_repo(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url.trim()).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    if host != "github.com" && host != "www.github.com" {
        return None;
    }
    let parts: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let name = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
    Some((parts[0].to_string(), name.to_string()))
}

async fn outbound_client(core: &CoreState, follow_redirects: bool) -> reqwest::Client {
    let proxy = resolve_library_proxy_url(core).await;
    let mut opts = HttpClientOptions::new()
        .with_timeout_secs(15)
        .with_connect_timeout_secs(6)
        .with_redirects(follow_redirects, if follow_redirects { 10 } else { 0 })
        .with_user_agent("RexHub");
    if !proxy.is_empty() {
        opts = opts.with_proxy(proxy);
    }
    core.http.client(opts)
}

fn icon_get(client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
    client
        .get(url)
        .header(header::ACCEPT, "application/vnd.github+json")
}

fn is_public_icon_ip(ip: IpAddr) -> bool {
    is_public_ip(ip) && !ip.is_multicast()
}

/// 解析并校验图标目标地址，返回固定 IP 的客户端，避免校验后再次 DNS 解析被重绑定。
async fn pinned_icon_client(
    app: &Arc<SystemState>,
    url: &str,
    policy: FetchPolicy,
    timeout_secs: u64,
) -> Result<reqwest::Client, ApiError> {
    let s = url.trim();
    let parsed = url::Url::parse(s).map_err(|_| ApiError::bad_request("图标库地址不合法"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().map(|h| h.is_empty()).unwrap_or(true)
    {
        return Err(ApiError::bad_request(
            "图标库地址必须是 http 或 https 开头的完整链接",
        ));
    }
    let host = parsed.host_str().unwrap_or("").to_string();
    let port = parsed
        .port()
        .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
    let ips: Vec<IpAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![ip]
    } else {
        let addrs = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|_| ApiError::bad_gateway("无法解析图标库域名"))?;
        addrs.map(|a: SocketAddr| a.ip()).collect()
    };
    if ips.is_empty() {
        return Err(ApiError::bad_gateway("无法解析图标库域名"));
    }
    if !policy.allow_private {
        for ip in &ips {
            if !is_public_icon_ip(*ip) {
                return Err(ApiError::bad_request("图标库地址不能指向本机或内网"));
            }
        }
    }
    let addrs: Vec<SocketAddr> = ips
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    let proxy = resolve_library_proxy_url(&app.core).await;
    let proxy_ref = if proxy.trim().is_empty() {
        None
    } else {
        Some(proxy.as_str())
    };
    build_pinned_client_opts(
        &host,
        &addrs,
        &PinnedClientOptions {
            total_timeout: Some(Duration::from_secs(timeout_secs.max(1))),
            connect_timeout: Duration::from_secs(8),
            read_timeout: None,
            proxy_url: proxy_ref,
        },
    )
    .map_err(|_| ApiError::bad_gateway("图标库连接初始化失败"))
}

fn join_url(base: &str, location: &str) -> String {
    url::Url::parse(base)
        .ok()
        .and_then(|b| b.join(location).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| location.to_string())
}

async fn read_json_library(
    app: &Arc<SystemState>,
    url: &str,
    policy: FetchPolicy,
) -> Result<Value, ApiError> {
    let mut current = url.trim().to_string();
    for _ in 0..=MAX_REDIRECTS {
        let client = pinned_icon_client(app, &current, policy, 15).await?;
        let res = icon_get(&client, &current).send().await.map_err(|e| {
            ApiError::bad_gateway(format!("无法读取图标库：{}", sanitize_reqwest_error(&e)))
        })?;
        let status = res.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = res
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            match location {
                Some(loc) => {
                    current = join_url(&current, &loc);
                    continue;
                }
                None => return Err(ApiError::bad_gateway(format!("图标库返回 HTTP {status}"))),
            }
        }
        if status >= 400 {
            return Err(ApiError::bad_gateway(format!("图标库返回 HTTP {status}")));
        }
        let mut stream = res.bytes_stream();
        let mut payload: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                ApiError::bad_gateway(format!("无法读取图标库：{}", sanitize_reqwest_error(&e)))
            })?;
            payload.extend_from_slice(&chunk);
            if payload.len() > MAX_JSON_BYTES {
                return Err(ApiError::bad_request("图标库文件过大（上限 2MB）"));
            }
        }
        return serde_json::from_slice(&payload)
            .map_err(|_| ApiError::bad_request("图标库不是有效的 JSON"));
    }
    Err(ApiError::bad_gateway("图标库跳转次数过多"))
}

async fn read_json_library_file(
    app: &Arc<SystemState>,
    url: &str,
    policy: FetchPolicy,
) -> Result<Value, ApiError> {
    let cache_key = format!("{}|{url}", policy.cache_tag());
    {
        let mut cache = app
            .icon_caches
            .json_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&cache_key, META_TTL_SECS, Instant::now()) {
            return Ok(hit);
        }
    }
    let data = read_json_library(app, url, policy).await?;
    {
        let mut cache = app
            .icon_caches
            .json_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.put(cache_key, data.clone(), JSON_DOCS_MAX, Instant::now());
    }
    Ok(data)
}

fn json_icons(data: &Value) -> Result<Vec<Value>, ApiError> {
    let Some(entries) = data.get("icons").and_then(Value::as_array) else {
        return Err(ApiError::bad_request("JSON 里没有 icons 列表"));
    };
    let mut icons = Vec::new();
    for entry in entries {
        if !entry.is_object() {
            continue;
        }
        let name = py_str(entry.get("name").filter(|v| py_truthy(Some(v))))
            .trim()
            .to_string();
        let src = py_str(entry.get("url").filter(|v| py_truthy(Some(v))))
            .trim()
            .to_string();
        if !src.starts_with("http://") && !src.starts_with("https://") {
            continue;
        }
        let fallback_name = src.rsplit('/').next().unwrap_or("").to_string();
        let final_name = if name.is_empty() { fallback_name } else { name };
        icons.push(json!({
            "name": final_name,
            "repo": "",
            "path": src,
            "src": format!("/settings/icon-libraries/asset?url={}", py_quote(&src)),
        }));
    }
    Ok(icons)
}

fn image_response(data: &[u8], media_type: &str) -> Response {
    let mut resp = Response::new(Body::from(data.to_vec()));
    *resp.status_mut() = StatusCode::OK;
    let ct = header::HeaderValue::from_str(media_type)
        .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream"));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, ct);
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("public, max-age=86400"),
    );
    h.insert(
        "x-content-type-options",
        header::HeaderValue::from_static("nosniff"),
    );
    // SVG 图标直接打开时禁止执行脚本。
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    resp
}

fn cached_media(app: &Arc<SystemState>, key: &str) -> Option<(Bytes, String)> {
    let mut cache = app
        .icon_caches
        .media
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache.map.contains_key(key) {
        let mut new_order = VecDeque::new();
        for k in cache.order.drain(..) {
            if k != key {
                new_order.push_back(k);
            }
        }
        new_order.push_back(key.to_string());
        cache.order = new_order;
        return cache.map.get(key).cloned();
    }
    None
}

fn remember_media(app: &Arc<SystemState>, key: String, data: Bytes, media_type: String) {
    let mut cache = app
        .icon_caches
        .media
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(old) = cache.map.remove(&key) {
        cache.total_bytes = cache.total_bytes.saturating_sub(old.0.len());
        cache.order.retain(|k| k != &key);
    }
    let len = data.len();
    cache.order.push_back(key.clone());
    cache.map.insert(key, (data, media_type));
    cache.total_bytes += len;
    while !cache.map.is_empty()
        && (cache.map.len() > MEDIA_CACHE_MAX || cache.total_bytes > MEDIA_CACHE_MAX_BYTES)
    {
        if let Some(oldest) = cache.order.pop_front() {
            if let Some((evicted, _)) = cache.map.remove(&oldest) {
                cache.total_bytes = cache.total_bytes.saturating_sub(evicted.len());
            }
        } else {
            break;
        }
    }
}

async fn contents(
    app: &Arc<SystemState>,
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    path: &str,
) -> Result<Vec<Value>, ApiError> {
    let mut url = format!(
        "{}/repos/{owner}/{repo}/contents",
        network_store::github_api(&app.core)
    );
    if !path.is_empty() {
        url = format!("{url}/{}", py_quote_path(path));
    }
    let mut req = icon_get(client, &url);
    for (k, v) in network_store::github_headers(&app.core) {
        req = req.header(k, v);
    }
    let res = req.send().await.map_err(|e| {
        ApiError::bad_gateway(format!("无法连接 GitHub：{}", sanitize_reqwest_error(&e)))
    })?;
    let code = res.status().as_u16();
    if code == 404 {
        return Err(ApiError::not_found("仓库不存在或无法访问"));
    }
    if code == 403 {
        return Err(ApiError::too_many_requests("GitHub 接口限流，请稍后重试"));
    }
    if code >= 400 {
        return Err(ApiError::bad_gateway(format!("GitHub 返回 {code}")));
    }
    let data: Value = res.json().await.map_err(|e| {
        ApiError::bad_gateway(format!("无法连接 GitHub：{}", sanitize_reqwest_error(&e)))
    })?;
    Ok(data.as_array().cloned().unwrap_or_default())
}

fn pick_images(entries: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for e in entries {
        if e.get("type").and_then(Value::as_str) != Some("file") {
            continue;
        }
        let name = py_str(e.get("name")).to_ascii_lowercase();
        if IMAGE_EXT.iter().any(|ext| name.ends_with(ext)) {
            out.push(py_str(e.get("path")));
        }
    }
    out
}

fn flatten_into(files: &[Value], prefix: &str, out: &mut Vec<String>) {
    for entry in files {
        if !entry.is_object() {
            continue;
        }
        let name = py_str(entry.get("name"));
        if name.is_empty() {
            continue;
        }
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if entry.get("type").and_then(Value::as_str) == Some("directory") {
            let children = entry
                .get("files")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            flatten_into(&children, &path, out);
        } else {
            out.push(path);
        }
    }
}

fn is_aggregate(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let last = lower.rsplit('/').next().unwrap_or("");
    AGGREGATE_NAMES.contains(&last) || lower.starts_with("icon-set/")
}

fn ends_image(p: &str) -> bool {
    let lower = p.to_ascii_lowercase();
    IMAGE_EXT.iter().any(|ext| lower.ends_with(ext))
}

async fn icons_via_jsdelivr(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    bases: &IconUpstreamBases,
) -> Option<(Vec<String>, String)> {
    let meta = icon_get(client, &format!("{}/{owner}/{repo}", bases.jsdelivr_data))
        .send()
        .await
        .ok()?;
    if meta.status().as_u16() >= 400 {
        return None;
    }
    let meta_json: Value = meta.json().await.ok()?;
    let versions = meta_json.get("versions")?.as_array()?;
    let first = versions.first()?;
    let version_val = first.get("version")?;
    if !py_truthy(Some(version_val)) {
        return None;
    }
    let version = py_str(Some(version_val));
    let res = icon_get(
        client,
        &format!("{}/{owner}/{repo}@{version}", bases.jsdelivr_data),
    )
    .send()
    .await
    .ok()?;
    if res.status().as_u16() >= 400 {
        return None;
    }
    let data: Value = res.json().await.ok()?;
    let files = data
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut flat = Vec::new();
    flatten_into(&files, "", &mut flat);
    let icons = flat.into_iter().filter(|p| ends_image(p)).collect();
    Some((icons, version))
}

async fn github_icon_paths(
    app: &Arc<SystemState>,
    client: &reqwest::Client,
    owner: &str,
    name: &str,
    bases: &IconUpstreamBases,
) -> Result<(Vec<String>, String), ApiError> {
    if let Some((icons, version)) = icons_via_jsdelivr(client, owner, name, bases).await {
        let icons: Vec<String> = icons.into_iter().filter(|p| !is_aggregate(p)).collect();
        if icons.is_empty() {
            return Ok((Vec::new(), version));
        }
        // Preserve insertion order of depth buckets for Python `max` tie-breaking.
        let mut buckets: Vec<(usize, Vec<String>)> = Vec::new();
        for p in icons {
            let depth = p.matches('/').count();
            if let Some(b) = buckets.iter_mut().find(|(d, _)| *d == depth) {
                b.1.push(p);
            } else {
                buckets.push((depth, vec![p]));
            }
        }
        let mut best_score = 0usize;
        let mut chosen_idx = 0usize;
        for (i, (d, items)) in buckets.iter().enumerate() {
            let score = if *d > 0 { items.len() } else { 0 };
            if score > best_score {
                best_score = score;
                chosen_idx = i;
            }
        }
        let mut result = buckets.swap_remove(chosen_idx).1;
        result.sort();
        return Ok((result, version));
    }
    let entries = contents(app, client, owner, name, "").await?;
    let paths: Vec<String> = pick_images(&entries)
        .into_iter()
        .filter(|p| !is_aggregate(p))
        .collect();
    if !paths.is_empty() {
        let mut sorted = paths;
        sorted.sort();
        return Ok((sorted, "HEAD".to_string()));
    }
    let mut dirs: Vec<(String, String)> = entries
        .iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("dir"))
        .filter(|e| !py_str(e.get("name")).starts_with('.'))
        .map(|e| {
            (
                py_str(e.get("name")).to_ascii_lowercase(),
                py_str(e.get("path")),
            )
        })
        .collect();
    let preferred = ["svg", "png", "webp", "icons", "icon"];
    dirs.sort_by_key(|(lname, _)| !preferred.contains(&lname.as_str()));
    for (_, dir_path) in dirs.into_iter().take(6) {
        let Ok(found) = contents(app, client, owner, name, &dir_path).await else {
            continue;
        };
        let mut found_paths: Vec<String> = pick_images(&found)
            .into_iter()
            .filter(|p| !is_aggregate(p))
            .collect();
        if !found_paths.is_empty() {
            found_paths.sort();
            return Ok((found_paths, "HEAD".to_string()));
        }
    }
    Ok((Vec::new(), "HEAD".to_string()))
}

async fn preview_json_library(app: &Arc<SystemState>, url: &str) -> Result<Value, ApiError> {
    let data = read_json_library_file(app, url, FetchPolicy::STRICT).await?;
    let icons = json_icons(&data)?;
    let total = icons.len();
    let limited: Vec<Value> = icons.into_iter().take(PREVIEW_LIMIT).collect();
    Ok(json!({ "total": total, "version": "JSON", "icons": limited }))
}

async fn preview_icon_library(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    let q = QueryMap::from_raw_query(&raw_query);
    let url = require_query(&q, "url")?;
    if is_json_library(url) {
        return Ok(json_resp(preview_json_library(&app, url.trim()).await?));
    }
    let Some((owner, name)) = github_repo(url) else {
        return Err(HError::bad_request(
            "仅支持 GitHub 仓库或 JSON 清单在线预览",
        ));
    };
    let client = outbound_client(&app.core, true).await;
    let (paths, version) =
        github_icon_paths(&app, &client, &owner, &name, &IconUpstreamBases::default())
            .await
            .map_err(HError::from)?;
    let icons: Vec<Value> = paths
        .iter()
        .take(PREVIEW_LIMIT)
        .map(|p| {
            let fname = p.rsplit('/').next().unwrap_or(p.as_str());
            json!({ "name": fname, "repo": format!("{owner}/{name}"), "path": p })
        })
        .collect();
    Ok(json_resp(json!({
        "total": paths.len(),
        "version": version,
        "icons": icons,
    })))
}

async fn thumb_bytes_with(
    app: &Arc<SystemState>,
    owner: &str,
    name: &str,
    path: &str,
    r: &str,
    bases: &IconUpstreamBases,
) -> Result<(Bytes, String), ApiError> {
    let encoded = py_quote_path(path);
    let r_trim = r.trim();
    let r_eff = if r_trim.is_empty() { "HEAD" } else { r_trim };
    let encoded_ref = py_quote_path(r_eff);
    let key = format!("thumb\0{owner}\0{name}\0{path}\0{encoded_ref}");
    if let Some(hit) = cached_media(app, &key) {
        return Ok(hit);
    }
    let sources: Vec<String> = [
        format!(
            "{}/{owner}/{name}@{encoded_ref}/{encoded}",
            bases.jsdelivr_cdn
        ),
        format!(
            "{}/{owner}/{name}/{encoded_ref}/{encoded}",
            bases.github_raw
        ),
    ]
    .iter()
    .map(|s| network_store::rewrite_github_url(&app.core, s))
    .collect();
    let mut last_error = "图片获取失败".to_string();
    let client = outbound_client(&app.core, true).await;
    for src in &sources {
        match icon_get(&client, src).send().await {
            Ok(res) => {
                let code = res.status().as_u16();
                if code < 400 {
                    let media_type = res
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("image/png")
                        .to_string();
                    let mut bytes = Vec::new();
                    let mut stream = res.bytes_stream();
                    while let Some(chunk) = stream.next().await {
                        let chunk = chunk.map_err(|e| {
                            ApiError::bad_gateway(format!(
                                "图片获取失败：{}",
                                sanitize_reqwest_error(&e)
                            ))
                        })?;
                        if bytes.len().saturating_add(chunk.len()) > MAX_ICON_BYTES {
                            return Err(ApiError::bad_request("图片内容过大"));
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    let bytes = Bytes::from(bytes);
                    remember_media(app, key, bytes.clone(), media_type.clone());
                    return Ok((bytes, media_type));
                }
                last_error = format!("图片获取失败（HTTP {code}）");
            }
            Err(e) => {
                last_error = format!("图片获取失败：{}", sanitize_reqwest_error(&e));
                break;
            }
        }
    }
    Err(ApiError::bad_gateway(last_error))
}

async fn thumb_bytes(
    app: &Arc<SystemState>,
    owner: &str,
    name: &str,
    path: &str,
    r: &str,
) -> Result<(Bytes, String), ApiError> {
    thumb_bytes_with(app, owner, name, path, r, &IconUpstreamBases::default()).await
}

async fn icon_library_thumb(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    let q = QueryMap::from_raw_query(&raw_query);
    let repo = require_query(&q, "repo")?;
    let path = require_query(&q, "path")?;
    let r = q.get("ref").unwrap_or("HEAD");
    let (owner, name) = repo.split_once('/').unwrap_or((repo, ""));
    let lower = path.to_ascii_lowercase();
    if owner.is_empty() || name.is_empty() || !IMAGE_EXT.iter().any(|ext| lower.ends_with(ext)) {
        return Err(HError::bad_request("参数不合法"));
    }
    let (data, media_type) = thumb_bytes(&app, owner, name, path, r).await?;
    Ok(image_response(&data, &media_type))
}

pub async fn asset_bytes(
    app: &Arc<SystemState>,
    url: &str,
    policy: FetchPolicy,
) -> Result<(Bytes, String), ApiError> {
    let trimmed = url.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            ApiError::bad_request("参数不合法")
        } else {
            ApiError::bad_request("不支持的图标地址")
        }
    })?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if !matches!(parsed.scheme(), "http" | "https")
        || (!policy.allow_any_asset_host && !ASSET_HOSTS.contains(&host.as_str()))
    {
        return Err(ApiError::bad_request("不支持的图标地址"));
    }
    let key = format!("asset\0{}\0{url}", policy.cache_tag());
    if let Some(hit) = cached_media(app, &key) {
        return Ok(hit);
    }
    let mut current = network_store::rewrite_github_url(&app.core, trimmed);
    let mut final_res: Option<reqwest::Response> = None;
    for _ in 0..=MAX_REDIRECTS {
        let client = pinned_icon_client(app, &current, policy, 30).await?;
        let res = icon_get(&client, &current).send().await.map_err(|e| {
            ApiError::bad_gateway(format!("图片获取失败：{}", sanitize_reqwest_error(&e)))
        })?;
        let code = res.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            let location = res
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            match location {
                Some(loc) => {
                    current = join_url(&current, &loc);
                    continue;
                }
                None => return Err(ApiError::bad_gateway("图片地址跳转异常")),
            }
        }
        final_res = Some(res);
        break;
    }
    let res = final_res.ok_or_else(|| ApiError::bad_gateway("图片地址跳转次数过多"))?;
    let code = res.status().as_u16();
    if code >= 400 {
        return Err(ApiError::bad_gateway(format!(
            "图片获取失败（HTTP {code}）"
        )));
    }
    let ct_header = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/png");
    let media_type = ct_header
        .split(';')
        .next()
        .unwrap_or("image/png")
        .to_string();
    if !media_type.starts_with("image/") {
        return Err(ApiError::bad_request("该地址不是图片资源"));
    }
    let mut raw = Vec::new();
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            ApiError::bad_gateway(format!("图片获取失败：{}", sanitize_reqwest_error(&e)))
        })?;
        if raw.len().saturating_add(chunk.len()) > MAX_ICON_BYTES {
            return Err(ApiError::bad_request("图片内容过大"));
        }
        raw.extend_from_slice(&chunk);
    }
    let bytes = Bytes::from(raw);
    remember_media(app, key, bytes.clone(), media_type.clone());
    Ok((bytes, media_type))
}

async fn icon_library_asset(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    let q = QueryMap::from_raw_query(&raw_query);
    let url = require_query(&q, "url")?;
    let (data, media_type) = asset_bytes(&app, url, FetchPolicy::STRICT).await?;
    Ok(image_response(&data, &media_type))
}

async fn icon_library_cover(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    let q = QueryMap::from_raw_query(&raw_query);
    let url = require_query(&q, "url")?.trim().to_string();
    if is_json_library(&url) {
        let data = read_json_library_file(&app, &url, FetchPolicy::STRICT).await?;
        let icons = json_icons(&data)?;
        let Some(first) = icons.first() else {
            return Err(HError::http(StatusCode::NOT_FOUND, "图标库没有可用图标"));
        };
        let first_path = py_str(first.get("path"));
        let (bytes, mt) = asset_bytes(&app, &first_path, FetchPolicy::STRICT).await?;
        return Ok(image_response(&bytes, &mt));
    }
    let Some((owner, name)) = github_repo(&url) else {
        return Err(HError::bad_request("仅支持 GitHub 仓库或 JSON 清单"));
    };
    let client = outbound_client(&app.core, true).await;
    let (paths, version) =
        github_icon_paths(&app, &client, &owner, &name, &IconUpstreamBases::default()).await?;
    let Some(first) = paths.first() else {
        return Err(HError::http(StatusCode::NOT_FOUND, "仓库里没有图标"));
    };
    let (bytes, mt) = thumb_bytes(&app, &owner, &name, first, &version).await?;
    Ok(image_response(&bytes, &mt))
}

async fn repo_description(app: &Arc<SystemState>, owner: &str, name: &str) -> String {
    let key = format!("{owner}/{name}").to_ascii_lowercase();
    {
        let mut cache = app
            .icon_caches
            .repo_descs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&key, META_TTL_SECS, Instant::now()) {
            return hit;
        }
    }
    let client = outbound_client(&app.core, true).await;
    let url = format!(
        "{}/repos/{owner}/{name}",
        network_store::github_api(&app.core)
    );
    let mut req = icon_get(&client, &url);
    for (k, v) in network_store::github_headers(&app.core) {
        req = req.header(k, v);
    }
    let desc = match req.send().await {
        Ok(res) => {
            let code = res.status().as_u16();
            let data: Value = if code < 400 {
                res.json().await.unwrap_or_else(|_| json!({}))
            } else {
                json!({})
            };
            if data.is_object() {
                py_str(data.get("description").filter(|v| py_truthy(Some(v))))
                    .trim()
                    .to_string()
            } else {
                String::new()
            }
        }
        Err(_) => return String::new(),
    };
    {
        let mut cache = app
            .icon_caches
            .repo_descs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.put(key, desc.clone(), REPO_DESCS_MAX, Instant::now());
    }
    desc
}

async fn icon_library_info(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    let q = QueryMap::from_raw_query(&raw_query);
    let url = require_query(&q, "url")?.trim().to_string();
    if is_json_library(&url) {
        let data = read_json_library_file(&app, &url, FetchPolicy::STRICT).await;
        let desc = match data {
            Ok(v) if v.is_object() => py_str(v.get("description").filter(|v| py_truthy(Some(v))))
                .trim()
                .to_string(),
            _ => String::new(),
        };
        return Ok(json_resp(json!({ "description": desc })));
    }
    let Some((owner, name)) = github_repo(&url) else {
        return Ok(json_resp(json!({ "description": "" })));
    };
    Ok(json_resp(
        json!({ "description": repo_description(&app, &owner, &name).await }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::response::IntoResponse;
    use axum::routing::any;
    use rexhub_core::AppPaths;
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

    async fn make_app() -> (TempDir, Arc<SystemState>) {
        let dir = TempDir::new().unwrap();
        let core = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
            .await
            .unwrap();
        let app = SystemState::new(core);
        (dir, app)
    }

    fn local_policy() -> FetchPolicy {
        FetchPolicy {
            allow_private: true,
            allow_any_asset_host: true,
        }
    }

    #[tokio::test]
    async fn appearance_defaults_dedup_limits_and_file_format() {
        let (dir, app) = make_app().await;
        assert_eq!(icon_libraries(&app.core).len(), 4);
        assert_eq!(icon_libraries(&app.core), default_icon_libraries());

        let saved = save_icon_libraries(
            &app.core,
            &[
                "  https://example.com/a  ".to_string(),
                "https://example.com/a".to_string(),
                "".to_string(),
                "https://example.com/b".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(icon_libraries(&app.core), saved);
        assert_eq!(icon_libraries(&app.core), icon_libraries(&app.core));

        save_icon_libraries(&app.core, &[]).unwrap();
        assert!(icon_libraries(&app.core).is_empty());

        let bad = save_icon_libraries(&app.core, &["ftp://example.com".to_string()]);
        assert!(bad.is_err());
        assert!(icon_libraries(&app.core).is_empty());

        let many: Vec<String> = (0..21)
            .map(|i| format!("https://example.com/{i}"))
            .collect();
        let err = save_icon_libraries(&app.core, &many).unwrap_err();
        assert_eq!(err, "图标库最多配置 20 个");

        // Other keys in appearance.json must survive icon_libraries writes.
        let p = appearance_path(&app.core);
        app.core
            .json
            .write_value(&p, &json!({"theme": "dark"}))
            .unwrap();
        save_icon_libraries(&app.core, &["https://example.com/x".to_string()]).unwrap();
        let raw = app.core.json.read_value(&p).unwrap();
        assert_eq!(raw["theme"], "dark");
        assert_eq!(raw["icon_libraries"][0], "https://example.com/x");
        assert!(p.starts_with(dir.path().join("data/rexhub")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[tokio::test]
    async fn json_library_read_limits_redirects_and_icons_normalization() {
        let (dir, app) = make_app().await;
        let _ = &dir;
        let mock = spawn_mock(
            Router::new()
                .route(
                    "/icons.json",
                    any(|| async {
                        axum::Json(json!({
                            "description": "  Demo Icons  ",
                            "icons": [
                                {"name": " Icon A ", "url": "http://127.0.0.1/a.png"},
                                {"name": "", "url": "http://127.0.0.1/pic.svg"},
                                {"name": "bad", "url": "ftp://not-allowed/x.png"},
                            ]
                        }))
                    }),
                )
                .route(
                    "/big.json",
                    any(|| async {
                        let big = "a".repeat(MAX_JSON_BYTES + 10);
                        axum::Json(json!({"padding": big}))
                    }),
                )
                .route(
                    "/bad.json",
                    any(|| async { ([(header::CONTENT_TYPE, "application/json")], "{not json") }),
                )
                .route("/404.json", any(|| async { StatusCode::NOT_FOUND }))
                .route(
                    "/r1.json",
                    any(|| async { (StatusCode::FOUND, [(header::LOCATION, "/r2.json")]) }),
                )
                .route(
                    "/r2.json",
                    any(|| async { (StatusCode::FOUND, [(header::LOCATION, "/icons.json")]) }),
                )
                .route(
                    "/loop.json",
                    any(|| async { (StatusCode::FOUND, [(header::LOCATION, "/loop.json")]) }),
                ),
        )
        .await;

        let data = read_json_library(&app, &format!("{}/icons.json", mock.base), local_policy())
            .await
            .unwrap();
        let icons = json_icons(&data).unwrap();
        assert_eq!(icons.len(), 2);
        assert_eq!(icons[0]["name"], "Icon A");
        assert_eq!(icons[1]["name"], "pic.svg");
        assert_eq!(
            icons[1]["src"],
            format!(
                "/settings/icon-libraries/asset?url={}",
                py_quote("http://127.0.0.1/pic.svg")
            )
        );

        // Redirect chain within 3 hops succeeds.
        let redir = read_json_library(&app, &format!("{}/r1.json", mock.base), local_policy())
            .await
            .unwrap();
        assert_eq!(redir["description"], "  Demo Icons  ");

        // Strict policy refuses loopback IP literal.
        let strict_err = read_json_library(
            &app,
            &format!("{}/icons.json", mock.base),
            FetchPolicy::STRICT,
        )
        .await
        .unwrap_err();
        assert_eq!(strict_err.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            strict_err.detail_str(),
            Some("图标库地址不能指向本机或内网")
        );

        let big_err = read_json_library(&app, &format!("{}/big.json", mock.base), local_policy())
            .await
            .unwrap_err();
        assert_eq!(big_err.status, StatusCode::BAD_REQUEST);
        assert_eq!(big_err.detail_str(), Some("图标库文件过大（上限 2MB）"));

        let bad_err = read_json_library(&app, &format!("{}/bad.json", mock.base), local_policy())
            .await
            .unwrap_err();
        assert_eq!(bad_err.detail_str(), Some("图标库不是有效的 JSON"));

        let notfound_err =
            read_json_library(&app, &format!("{}/404.json", mock.base), local_policy())
                .await
                .unwrap_err();
        assert_eq!(notfound_err.detail_str(), Some("图标库返回 HTTP 404"));

        let loop_err = read_json_library(&app, &format!("{}/loop.json", mock.base), local_policy())
            .await
            .unwrap_err();
        assert_eq!(loop_err.detail_str(), Some("图标库跳转次数过多"));

        let missing_icons = json_icons(&json!({"foo": 1})).unwrap_err();
        assert_eq!(missing_icons.detail_str(), Some("JSON 里没有 icons 列表"));
    }

    #[tokio::test]
    async fn asset_proxy_content_type_cache_and_non_image_rejection() {
        let (_dir, app) = make_app().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_route = hits.clone();
        let mock = spawn_mock(
            Router::new()
                .route(
                    "/pic.png",
                    any(move || {
                        let c = hits_route.clone();
                        async move {
                            c.fetch_add(1, Ordering::SeqCst);
                            (
                                [(header::CONTENT_TYPE, "image/png; charset=utf-8")],
                                vec![1u8, 2, 3, 4],
                            )
                        }
                    }),
                )
                .route(
                    "/text",
                    any(|| async { ([(header::CONTENT_TYPE, "text/plain")], "hello") }),
                )
                .route("/missing.png", any(|| async { StatusCode::NOT_FOUND })),
        )
        .await;

        let (bytes, mt) = asset_bytes(&app, &format!("{}/pic.png", mock.base), local_policy())
            .await
            .unwrap();
        assert_eq!(&bytes[..], &[1, 2, 3, 4]);
        assert_eq!(mt, "image/png");
        let resp = image_response(&bytes, &mt);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            resp.headers()[header::CACHE_CONTROL],
            "public, max-age=86400"
        );

        // Second call served from cache without hitting mock again.
        let _ = asset_bytes(&app, &format!("{}/pic.png", mock.base), local_policy())
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let err = asset_bytes(&app, &format!("{}/text", mock.base), local_policy())
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.detail_str(), Some("该地址不是图片资源"));

        let err = asset_bytes(&app, &format!("{}/missing.png", mock.base), local_policy())
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
        assert_eq!(err.detail_str(), Some("图片获取失败（HTTP 404）"));

        // Strict policy rejects non-allowlisted asset host even if URL is https public.
        let strict_err = asset_bytes(&app, "https://evil.example.com/x.png", FetchPolicy::STRICT)
            .await
            .unwrap_err();
        assert_eq!(strict_err.detail_str(), Some("不支持的图标地址"));
    }

    #[tokio::test]
    async fn thumb_fallback_and_github_paths_with_local_bases() {
        let (_dir, app) = make_app().await;
        let r = Router::new()
            .route("/cdn/fail", any(|| async { StatusCode::NOT_FOUND }))
            .fallback(any(move |uri: axum::http::Uri| {
                let p = uri.path().to_string();
                async move {
                    if p.starts_with("/cdn/") {
                        return (StatusCode::NOT_FOUND, Vec::new()).into_response();
                    }
                    if p.starts_with("/raw/") {
                        return (
                            [(header::CONTENT_TYPE, "image/webp")],
                            vec![9u8, 8].into_response().into_body(),
                        )
                            .into_response();
                    }
                    if p.starts_with("/js/org/repo") {
                        if p.contains("@v1.2") {
                            return axum::Json(json!({
                                "files": [
                                    {"name": "icons.svg", "type": "file"},
                                    {"name": "a.png", "type": "file"},
                                    {"name": "icons", "type": "directory", "files": [
                                        {"name": "b.png", "type": "file"},
                                        {"name": "a.png", "type": "file"}
                                    ]},
                                    {"name": "icon-set", "type": "directory", "files": [
                                        {"name": "x.svg", "type": "file"}
                                    ]}
                                ]
                            }))
                            .into_response();
                        }
                        return axum::Json(json!({"versions": [{"version": "v1.2"}]}))
                            .into_response();
                    }
                    if p.starts_with("/gh/repos/o/r/contents") {
                        return axum::Json(json!([
                            {"name": "root.png", "type": "file", "path": "root.png"},
                            {"name": "icons.svg", "type": "file", "path": "icons.svg"},
                        ]))
                        .into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                }
            }));
        let server = spawn_mock(r).await;

        network_store::save_github(&app.core, Some(&format!("{}/gh", server.base)), None, None)
            .await
            .unwrap();

        let bases = IconUpstreamBases {
            jsdelivr_data: format!("{}/js", server.base),
            jsdelivr_cdn: format!("{}/cdn", server.base),
            github_raw: format!("{}/raw", server.base),
        };
        let client = outbound_client(&app.core, true).await;
        let (paths, version) = github_icon_paths(&app, &client, "org", "repo", &bases)
            .await
            .unwrap();
        assert_eq!(version, "v1.2");
        assert_eq!(
            paths,
            vec!["icons/a.png".to_string(), "icons/b.png".to_string()]
        );

        // Fallback when jsdelivr fails -> GitHub API contents, filtering aggregate icons.svg.
        let bases_fallback = IconUpstreamBases {
            jsdelivr_data: format!("{}/js-missing", server.base),
            ..bases.clone()
        };
        let (paths2, version2) = github_icon_paths(&app, &client, "o", "r", &bases_fallback)
            .await
            .unwrap();
        assert_eq!(version2, "HEAD");
        assert_eq!(paths2, vec!["root.png".to_string()]);

        // Thumb fallback from failing jsdelivr CDN to raw base.
        let (bytes, ct) = thumb_bytes_with(&app, "o", "r", "sub/a.png", "HEAD", &bases)
            .await
            .unwrap();
        assert_eq!(&bytes[..], &[9, 8]);
        assert_eq!(ct, "image/webp");
        assert!(is_aggregate("Icon-Set/x.svg"));
        assert!(is_aggregate("icons.svg"));
        assert!(!is_aggregate("icons/icon.png"));
    }
}
