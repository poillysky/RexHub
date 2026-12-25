use std::time::Duration;

use futures::StreamExt;

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use regex::Regex;
use serde_json::{Value, json};

use rexhub_core::http::HttpClientOptions;
use rexhub_core::serde_util::QueryMap;
use rexhub_core::ssrf::{PinnedClientOptions, build_pinned_client_opts, resolve_public_host};
use rexhub_core::{ApiError, CoreState};

use crate::MediaService;
use crate::util::{bytes_response, q_i64, q_str, session_user};

const COVER_MAX_BYTES: usize = 8 * 1024 * 1024;
const COVER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const REDIRECT_CODES: [u16; 5] = [301, 302, 303, 307, 308];
const ALLOWED_MEDIA_TYPES: [&str; 7] = [
    "video/",
    "audio/",
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
    "application/dash+xml",
    "application/octet-stream",
    "binary/octet-stream",
];

pub fn test_allow_private() -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var("REXHUB_TEST_ALLOW_PRIVATE_PROXY")
            .map(|v| v == "1")
            .unwrap_or(false)
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

fn media_type_allowed(ct: &str) -> bool {
    ALLOWED_MEDIA_TYPES.iter().any(|p| ct.starts_with(p))
}

async fn resolve_url_host(
    url: &str,
    allow_private: bool,
    unsafe_detail: &str,
) -> Result<(url::Url, Vec<std::net::SocketAddr>), ApiError> {
    let parsed = url::Url::parse(url).map_err(|_| ApiError::bad_request(unsafe_detail))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::bad_request(unsafe_detail));
    }
    let Some(host) = parsed.host_str() else {
        return Err(ApiError::bad_request(unsafe_detail));
    };
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs = resolve_public_host(host, port, allow_private)
        .await
        .map_err(|_| ApiError::bad_request(unsafe_detail))?;
    Ok((parsed, addrs))
}

fn copy_header_if_present(
    from: &reqwest::header::HeaderMap,
    to: &mut HeaderMap,
    name: &'static str,
) {
    if let Some(val) = from.get(name)
        && let Ok(v) = HeaderValue::from_str(val.to_str().unwrap_or(""))
    {
        to.insert(HeaderName::from_static(name), v);
    }
}

const HLS_MAX_PLAYLIST_BYTES: usize = 16 * 1024 * 1024;

fn encode_query_value(v: &str) -> String {
    reqwest::Url::parse_with_params("http://localhost/", [("v", v)])
        .ok()
        .and_then(|u| u.query().map(str::to_string))
        .and_then(|q| q.strip_prefix("v=").map(str::to_string))
        .unwrap_or_default()
}

fn proxy_child_url(base_url: &str, target: &str) -> Option<String> {
    let t = target.trim();
    if t.is_empty() || t.starts_with("data:") {
        return None;
    }
    let abs = url::Url::parse(base_url).ok()?.join(t).ok()?;
    Some(format!(
        "/api/media/stream-proxy?url={}",
        encode_query_value(abs.as_str())
    ))
}

pub(crate) fn rewrite_m3u8_playlist(base_url: &str, text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let is_uri_tag = [
                "#EXT-X-KEY",
                "#EXT-X-MAP",
                "#EXT-X-MEDIA",
                "#EXT-X-I-FRAME-STREAM-INF",
                "#EXT-X-SESSION-KEY",
            ]
            .iter()
            .any(|p| trimmed.starts_with(p));
            if is_uri_tag && let Some(pos) = line.find("URI=\"") {
                let after = &line[pos + 5..];
                if let Some(end) = after.find('"') {
                    let uri = &after[..end];
                    if let Some(wrapped) = proxy_child_url(base_url, uri) {
                        out.push(format!("{}{}{}", &line[..pos + 5], wrapped, &after[end..]));
                        continue;
                    }
                }
            }
            out.push(line.to_string());
        } else if trimmed.is_empty() {
            out.push(line.to_string());
        } else if let Some(wrapped) = proxy_child_url(base_url, trimmed) {
            out.push(wrapped);
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

async fn fetch_media_upstream(
    start_url: &str,
    headers: &[(String, String)],
    allow_private: bool,
) -> Result<(String, reqwest::Response), ApiError> {
    let mut current = start_url.to_string();
    let mut headers: Vec<(String, String)> = headers.to_vec();
    for hop in 0..=3 {
        let (parsed, addrs) = resolve_url_host(
            &current,
            allow_private,
            if hop == 0 {
                "片源地址不安全"
            } else {
                "片源重定向到不安全地址"
            },
        )
        .await?;
        let host = parsed.host_str().unwrap_or("");
        // 流式响应只限制连接建立与相邻数据块读空闲超时，不限制整段视频总时长。
        let client = build_pinned_client_opts(
            host,
            &addrs,
            &PinnedClientOptions {
                total_timeout: None,
                connect_timeout: Duration::from_secs(15),
                read_timeout: Some(Duration::from_secs(120)),
                proxy_url: None,
            },
        )
        .map_err(|_| ApiError::bad_gateway("片源直链拉取失败"))?;
        let mut req = client.get(&current);
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|_| ApiError::bad_gateway("片源直链拉取失败"))?;
        let status = resp.status().as_u16();
        if REDIRECT_CODES.contains(&status) {
            let location = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            drop(resp);
            let Some(loc) = location.filter(|s| !s.is_empty()) else {
                return Err(ApiError::bad_gateway("片源重定向地址缺失"));
            };
            if hop == 3 {
                return Err(ApiError::bad_gateway("片源重定向次数过多"));
            }
            let next = parsed
                .join(&loc)
                .map_err(|_| ApiError::bad_request("片源重定向到不安全地址"))?;
            resolve_url_host(next.as_str(), allow_private, "片源重定向到不安全地址").await?;
            let next_host = next.host_str().unwrap_or("").to_string();
            if !host.eq_ignore_ascii_case(&next_host) {
                // 跨域重定向只透传必要请求头，避免 Cookie/Referer/Authorization 等泄漏到新主机。
                headers.retain(|(k, _)| {
                    ["user-agent", "accept", "range", "accept-language"]
                        .iter()
                        .any(|allowed| k.eq_ignore_ascii_case(allowed))
                });
            }
            current = next.to_string();
            continue;
        }
        return Ok((current, resp));
    }
    Err(ApiError::bad_gateway("片源重定向次数过多"))
}

pub async fn proxy_media_stream(
    _state: &CoreState,
    url: &str,
    extra_headers: &[(String, String)],
    fallback_content_type: &str,
    range_header: Option<&str>,
    allow_private: bool,
) -> Result<Response, ApiError> {
    let looks_hls_url = url::Url::parse(url)
        .ok()
        .map(|u| u.path().to_ascii_lowercase().ends_with(".m3u8"))
        .unwrap_or(false);
    let allow_hls_rewrite = fallback_content_type.is_empty();
    let (initial, _) = resolve_url_host(url, allow_private, "片源地址不安全").await?;
    let current = initial.to_string();
    let mut headers: Vec<(String, String)> = extra_headers.to_vec();
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("User-Agent"))
    {
        headers.push(("User-Agent".into(), "RexHub-Media/1.0".into()));
    }
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("Accept"))
    {
        headers.push(("Accept".into(), "*/*".into()));
    }
    if let Some(range) = range_header
        && !range.is_empty()
        && !(allow_hls_rewrite && looks_hls_url)
    {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("Range"));
        headers.push(("Range".into(), range.to_string()));
    }

    let (current, upstream) = fetch_media_upstream(&current, &headers, allow_private).await?;
    let code = upstream.status().as_u16();
    if code >= 400 {
        let detail = match code {
            429 => "片源直链被上游限流（429），请稍后重试或换一条片源".to_string(),
            401 | 403 => format!("片源直链需要鉴权或已失效（{code}），可换一条或外部打开"),
            _ => format!("片源直链返回 {code}，可能已失效，可换一条或外部打开"),
        };
        drop(upstream);
        return Err(ApiError::bad_gateway(detail));
    }
    let upstream_ct = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let ct_base = upstream_ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if allow_hls_rewrite && (ct_base.contains("mpegurl") || looks_hls_url) {
        let status_code = upstream.status();
        let upstream = if status_code.as_u16() == 206 {
            let no_range: Vec<(String, String)> = headers
                .into_iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("range"))
                .collect();
            fetch_media_upstream(&current, &no_range, allow_private)
                .await?
                .1
        } else {
            upstream
        };
        let status_code = upstream.status();
        let final_url = upstream.url().to_string();
        let mut buf: Vec<u8> = Vec::new();
        let mut stream = upstream.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ApiError::bad_gateway(format!("读取 m3u8 失败：{e}")))?;
            if buf.len() + chunk.len() > HLS_MAX_PLAYLIST_BYTES {
                return Err(ApiError::bad_gateway("m3u8 清单过大"));
            }
            buf.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&buf);
        if text
            .trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with("#EXTM3U")
        {
            let rewritten = rewrite_m3u8_playlist(&final_url, &text);
            let mut resp = Response::new(axum::body::Body::from(rewritten));
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.apple.mpegurl; charset=utf-8"),
            );
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=0"),
            );
            h.insert(
                "x-content-type-options",
                HeaderValue::from_static("nosniff"),
            );
            return Ok(resp);
        }
        // 非 #EXTM3U 内容不按上游 Content-Type 回传，避免同源 HTML/SVG 注入脚本。
        let mut resp = Response::new(axum::body::Body::from(buf));
        *resp.status_mut() = status_code;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        resp.headers_mut().insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=0"),
        );
        return Ok(resp);
    }
    if !ct_base.is_empty() && !media_type_allowed(&ct_base) {
        drop(upstream);
        return Err(ApiError::bad_gateway(format!(
            "片源返回的不是音视频流（{ct_base}），可外部打开"
        )));
    }
    let status = upstream.status();
    let mut out_headers = HeaderMap::new();
    out_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=0"),
    );
    if status.as_u16() == 206 {
        out_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    out_headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "etag",
        "last-modified",
    ] {
        copy_header_if_present(upstream.headers(), &mut out_headers, name);
    }
    if !fallback_content_type.is_empty() {
        let current_ct = out_headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if matches!(
            current_ct,
            "" | "application/octet-stream" | "binary/octet-stream"
        ) {
            out_headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(fallback_content_type)
                    .unwrap_or_else(|_| HeaderValue::from_static("video/mp4")),
            );
        }
    }
    let stream = upstream.bytes_stream();
    let body = axum::body::Body::from_stream(stream);
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    *resp.headers_mut() = out_headers;
    Ok(resp)
}

enum CoverAttemptError {
    Retry,
    Fatal(Response),
}

fn url_join(current: &str, location: &str) -> Option<String> {
    url::Url::parse(current)
        .ok()?
        .join(location)
        .ok()
        .map(|u| u.to_string())
}

async fn fetch_cover_once(
    url: &str,
    headers: &[(String, String)],
    allow_private: bool,
    proxy_url: Option<&str>,
) -> Result<(Vec<u8>, HeaderMap), CoverAttemptError> {
    let mut current = url.to_string();
    for _ in 0..4 {
        // 无论是否配置面板代理，都先本地解析并校验全部 IP，再用固定解析结果的客户端发起请求，
        // 防止 DNS 重绑定或内网地址经代理被访问。
        let (parsed, addrs) = resolve_url_host(&current, allow_private, "不支持代理内网地址")
            .await
            .map_err(|e| CoverAttemptError::Fatal(e.into_response()))?;
        let client = build_pinned_client_opts(
            parsed.host_str().unwrap_or(""),
            &addrs,
            &PinnedClientOptions {
                total_timeout: Some(Duration::from_secs(25)),
                connect_timeout: Duration::from_secs(10),
                read_timeout: None,
                proxy_url,
            },
        )
        .map_err(|_| {
            CoverAttemptError::Fatal(ApiError::bad_gateway("封面拉取失败").into_response())
        })?;
        let mut req = client.get(&current);
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let mut resp = req.send().await.map_err(|_| CoverAttemptError::Retry)?;
        let status = resp.status().as_u16();
        if REDIRECT_CODES.contains(&status) {
            let loc = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            drop(resp);
            let Some(loc) = loc.filter(|s| !s.is_empty()) else {
                return Err(CoverAttemptError::Fatal(
                    ApiError::bad_gateway("封面拉取失败").into_response(),
                ));
            };
            current = url_join(&current, &loc).ok_or_else(|| {
                CoverAttemptError::Fatal(ApiError::bad_gateway("封面拉取失败").into_response())
            })?;
            continue;
        }
        if status >= 400 {
            if matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504) {
                return Err(CoverAttemptError::Retry);
            }
            return Err(CoverAttemptError::Fatal(
                ApiError::bad_gateway("封面拉取失败").into_response(),
            ));
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| CoverAttemptError::Retry)? {
            if buf.len().saturating_add(chunk.len()) > COVER_MAX_BYTES {
                return Err(CoverAttemptError::Fatal(
                    rexhub_core::response::json_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        json!({"detail": "内容过大"}),
                    ),
                ));
            }
            buf.extend_from_slice(&chunk);
        }
        return Ok((buf, resp.headers().clone()));
    }
    Err(CoverAttemptError::Fatal(
        ApiError::bad_gateway("重定向次数过多").into_response(),
    ))
}

fn sniff_image_type(raw: &[u8]) -> &'static str {
    if raw.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        "image/webp"
    } else if raw.starts_with(b"GIF87a") || raw.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        ""
    }
}

fn resize_tmdb_poster(url: &str, width: i64) -> String {
    if width <= 0 {
        return url.to_string();
    }
    let size = if width <= 200 {
        "w185"
    } else if width <= 400 {
        "w342"
    } else if width <= 800 {
        "w500"
    } else {
        "w780"
    };
    static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^(https?://image\.tmdb\.org/t/p/)(?:original|w\d+|h\d+)(/.*)$").unwrap()
    });
    if RE.is_match(url) {
        RE.replace(url, format!("${{1}}{size}${{2}}").as_str())
            .to_string()
    } else {
        url.to_string()
    }
}

#[cfg(test)]
pub async fn fetch_cover_response(url: &str, w: i64, allow_private: bool) -> Response {
    fetch_cover_response_inner(None, url, w, allow_private).await
}

pub async fn fetch_cover_response_inner(
    state: Option<&CoreState>,
    url: &str,
    w: i64,
    allow_private: bool,
) -> Response {
    let parsed = match url::Url::parse(url) {
        Ok(p) => p,
        Err(_) => return ApiError::bad_request("仅支持 http(s) 图片地址").into_response(),
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return ApiError::bad_request("仅支持 http(s) 图片地址").into_response();
    }
    let host = parsed.host_str().unwrap_or("");
    let mut proxy_url: Option<String> = None;
    if let Some(st) = state
        && let Some(p) = st.http.proxy_url(&st.settings, &st.json, &st.paths).await
        && !p.trim().is_empty()
    {
        proxy_url = Some(p);
    }
    if let Err(e) = resolve_url_host(url, allow_private, "不支持代理内网地址").await {
        return e.into_response();
    }
    let target = resize_tmdb_poster(url, w);
    let netloc = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let headers = vec![
        ("User-Agent".to_string(), COVER_UA.to_string()),
        (
            "Accept".to_string(),
            "image/avif,image/webp,image/*,*/*;q=0.8".to_string(),
        ),
        (
            "Referer".to_string(),
            format!("{}://{netloc}/", parsed.scheme()),
        ),
    ];
    for attempt in 0..3 {
        match fetch_cover_once(&target, &headers, allow_private, proxy_url.as_deref()).await {
            Ok((raw, resp_headers)) => {
                let media_type = resp_headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                // 只允许位图类型，禁止把上游 image/svg+xml 等同源可执行内容原样回传。
                let safe_type = match media_type.as_str() {
                    "image/jpeg" | "image/jpg" | "image/png" | "image/webp" | "image/gif"
                    | "image/avif" | "image/bmp" => media_type.clone(),
                    _ => sniff_image_type(&raw).to_string(),
                };
                if safe_type.is_empty() {
                    return rexhub_core::response::json_response(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        json!({"detail": "该地址不是图片"}),
                    );
                }
                let mut resp =
                    bytes_response(StatusCode::OK, &safe_type, raw, "public, max-age=86400");
                resp.headers_mut().insert(
                    "x-content-type-options",
                    HeaderValue::from_static("nosniff"),
                );
                return resp;
            }
            Err(CoverAttemptError::Retry) => {
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(250 * (attempt + 1) as u64)).await;
                }
            }
            Err(CoverAttemptError::Fatal(r)) => return r,
        }
    }
    ApiError::bad_gateway("封面拉取失败").into_response()
}

pub fn services_router() -> Router<MediaService> {
    Router::new()
        .route("/api/media/cover-proxy", get(cover_h))
        .route("/api/media/stream-proxy", get(stream_proxy_h))
        .route("/api/services/{service_id}/media", get(service_media_h))
}

async fn cover_h(State(svc): State<MediaService>, headers: HeaderMap, raw: RawQuery) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let url = crate::resp_try!(q_str(&q, "url", "", true, Some(8), Some(1600)));
    let w = crate::resp_try!(q_i64(&q, "w", 0, Some(0), Some(1280)));
    if let Err(e) = session_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    fetch_cover_response_inner(Some(&svc.inner.state), &url, w, test_allow_private()).await
}

async fn stream_proxy_h(
    State(svc): State<MediaService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = QueryMap::from_raw_query(&raw);
    let url = crate::resp_try!(q_str(&q, "url", "", true, Some(8), Some(1600)));
    if let Err(e) = session_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    match proxy_media_stream(&svc.inner.state, &url, &[], "", range, test_allow_private()).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

/// 与 Python `network_store.open_url(req, timeout, target)` 一致：
/// 本机/内网直连；其余按 library 设置的 proxyTargets 开关决定是否走面板代理。
pub(crate) async fn proxy_for_host(
    inner: &crate::MediaInner,
    host: &str,
    target: &str,
) -> Option<String> {
    inner
        .state
        .http
        .proxy_url_for_target(
            &inner.state.settings,
            &inner.state.json,
            &inner.state.paths,
            host,
            target,
        )
        .await
}

async fn service_media_h(
    State(svc): State<MediaService>,
    axum::extract::Path(service_id): axum::extract::Path<String>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(e) = session_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    let q = QueryMap::from_raw_query(&raw);
    let path = crate::resp_try!(q_str(&q, "path", "", true, Some(1), Some(500)));
    let file = svc.inner.state.paths.rexhub_data_dir.join("services.json");
    let items = svc
        .inner
        .state
        .json
        .read_value(&file)
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let row = items
        .into_iter()
        .find(|it| it.get("id").and_then(Value::as_str) == Some(service_id.as_str()));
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
    if base.is_empty() {
        return ApiError::not_found("服务不存在").into_response();
    }
    if !path.starts_with('/') || path.starts_with("//") || path.split('/').any(|seg| seg == "..") {
        return ApiError::bad_request("非法资源路径").into_response();
    }
    let target = format!("{base}{path}");
    let host = url::Url::parse(&base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let proxy = proxy_for_host(&svc.inner, &host, "shortdrama").await;
    let client = svc.inner.state.http.client(HttpClientOptions {
        proxy_url: proxy,
        timeout_secs: 15,
        follow_redirects: true,
        max_redirects: 10,
        ..HttpClientOptions::default()
    });
    let upstream = match client.get(&target).header("Accept", "*/*").send().await {
        Ok(r) if r.status().as_u16() < 400 => r,
        Ok(_) => return ApiError::not_found("资源不存在").into_response(),
        Err(_) => return ApiError::service_unavailable("资源暂不可用").into_response(),
    };
    let mut ct = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    // Starlette StreamingResponse(media_type=...) appends charset to text/* without charset.
    if ct.starts_with("text/") && !ct.to_ascii_lowercase().contains("charset=") {
        ct.push_str("; charset=utf-8");
    }
    let status = upstream.status();
    let mut resp = Response::new(axum::body::Body::from_stream(upstream.bytes_stream()));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ct)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    resp
}
