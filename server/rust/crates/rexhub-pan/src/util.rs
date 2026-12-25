use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use rexhub_core::ApiError;
use rexhub_core::auth::AuthUser;
use rexhub_core::response::{envelope_parts, json_response, raw_json_response};
use rexhub_drive115::P115Error;
use serde_json::{Value, json};

#[cfg(test)]
pub const IOS_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 115wangpan_ios/36.2.20";
pub const P115_KEY: &str = "p115";

pub static ARCHIVE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(zip|rar|7z)$").expect("archive regex"));
static MULTIPART_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\.part\d+\.rar$|\.r\d{2,}$|\.(?:zip|7z|rar)\.\d{3}$|\.z\d{2}$)")
        .expect("multipart regex")
});
static PASSWORD_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:【\s*(?:解压)?密码\s*[:：]\s*[^】]*】|\[\s*密码\s*[:：]?\s*[^\]]*\])")
        .expect("password tag regex")
});
static PASSWORD_CAPTURE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:【\s*(?:解压)?密码\s*[:：]\s*([^】]*?)\s*】|\[\s*密码\s*[:：]?\s*([^\]]*?)\s*\])",
    )
    .expect("password capture regex")
});
static SHARE_LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:[\w-]+\.)*115(?:cdn)?\.com/s/([0-9A-Za-z_-]+)")
        .expect("share link regex")
});
static SHARE_PASSWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[?&#](?:password|pwd|passcode|code)=([0-9A-Za-z]{1,10})")
        .expect("share password regex")
});
static SHARE_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:https?://)?(?:www\.)?(115cdn\.com|115\.com)/s/([A-Za-z0-9]+)(?:\?([^\s#]*))?",
    )
    .expect("share url regex")
});
static SAFE_ARCHIVE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[<>:"/\\|?*]"#).expect("safe name"));
static BAD_FOLDER_CHARS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[<>]").expect("bad folder chars"));
static BAD_FOLDER_OTHER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[/\\:*?|]"#).expect("bad folder other"));
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace regex"));

pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn str_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn num_i64(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if v.is_boolean() || v.is_null() {
        return None;
    }
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}

pub fn is_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn raw_json(v: Value) -> Response {
    raw_json_response(v)
}

pub fn envelope_json(data: Value, message: &str, status: u16) -> Response {
    let sc = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    json_response(sc, envelope_parts(data, message, status))
}

pub fn error_resp(status: StatusCode, detail: &str) -> Response {
    ApiError::new(status, detail).into_response()
}

pub fn upstream_error(detail: &str) -> ApiError {
    let msg = if detail.trim().is_empty() {
        "115 网盘请求失败"
    } else {
        detail
    };
    if msg.contains("尚未绑定") {
        ApiError::conflict(msg)
    } else {
        ApiError::bad_gateway(msg)
    }
}

pub fn upstream_resp(detail: &str) -> Response {
    upstream_error(detail).into_response()
}

pub fn p115_msg(err: P115Error) -> String {
    let s = err.to_string();
    if s.trim().is_empty() {
        "115 网盘请求失败".to_string()
    } else {
        s
    }
}

pub async fn require_session(
    state: &rexhub_core::CoreState,
    headers: &HeaderMap,
) -> Result<AuthUser, Response> {
    state
        .auth
        .require_session(headers)
        .await
        .map_err(IntoResponse::into_response)
}

pub async fn require_user(
    state: &rexhub_core::CoreState,
    headers: &HeaderMap,
) -> Result<AuthUser, Response> {
    state
        .auth
        .require_session_with(headers, "未登录")
        .await
        .map_err(IntoResponse::into_response)
}

pub async fn require_admin_session(
    state: &rexhub_core::CoreState,
    headers: &HeaderMap,
) -> Result<AuthUser, Response> {
    let user = require_session(state, headers).await?;
    if !user.is_admin {
        return Err(error_resp(StatusCode::FORBIDDEN, "需要管理员权限"));
    }
    Ok(user)
}

pub async fn require_admin_user(
    state: &rexhub_core::CoreState,
    headers: &HeaderMap,
) -> Result<AuthUser, Response> {
    let user = require_user(state, headers).await?;
    if !user.is_admin {
        return Err(error_resp(StatusCode::FORBIDDEN, "需要管理员权限"));
    }
    Ok(user)
}

pub fn parse_cid(value: &str) -> Result<String, String> {
    let text = value.trim();
    if text.is_empty() || text == "0" {
        return Ok("0".to_string());
    }
    if !text.chars().all(|c| c.is_ascii_digit()) {
        return Err("网盘目录无效".to_string());
    }
    text.parse::<u64>()
        .map(|n| n.to_string())
        .map_err(|_| "网盘目录无效".to_string())
}

pub fn is_115_share_link(link: &str) -> bool {
    let lower = link.trim().to_lowercase();
    lower.contains("115cdn.com/s/") || lower.contains("115.com/s/")
}

pub fn is_offline_url(link: &str) -> bool {
    let lower = link.trim().to_lowercase();
    if lower.is_empty() || lower.starts_with("unavailable://") {
        return false;
    }
    if lower.starts_with("ed2k://") || lower.starts_with("magnet:") {
        return true;
    }
    if lower.contains("115cdn.com/s/") || lower.contains("115.com/s/") {
        return false;
    }
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("ftp://")
}

fn query_code(url_or_query: &str, keys: &[&str]) -> String {
    let query = if let Ok(u) = url::Url::parse(url_or_query) {
        u.query().unwrap_or("").to_string()
    } else {
        url_or_query.trim_start_matches('?').to_string()
    };
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    for key in keys {
        for candidate in [*key, &key.to_uppercase(), &key.to_lowercase()] {
            if let Some((_, v)) = pairs.iter().find(|(k, _)| k == candidate)
                && !v.trim().is_empty()
            {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

/// `pan115._parse_share_link`: explicit password overrides URL password.
pub fn parse_share_link_for_save(link: &str, password: &str) -> Option<(String, String)> {
    let caps = SHARE_LINK_RE.captures(link)?;
    let share_code = caps.get(1)?.as_str().to_string();
    let mut code = password.trim().to_string();
    if code.is_empty() {
        code = query_code(link, &["password", "pwd", "passcode", "code"]);
    }
    if code.is_empty()
        && let Some(m) = SHARE_PASSWORD_RE.captures(link).and_then(|c| c.get(1))
    {
        code = m.as_str().to_string();
    }
    Some((share_code, code))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShareUrl {
    pub share_code: String,
    pub receive_code: String,
    pub host: String,
    pub url: String,
}

/// `p115/share.py::parse_115_share_url`.
pub fn parse_share_url_115(link: &str, fallback_password: &str) -> Option<ParsedShareUrl> {
    let raw = link.trim();
    let caps = SHARE_URL_RE.captures(raw)?;
    let host = caps.get(1)?.as_str().to_lowercase();
    let share_code = caps.get(2)?.as_str().trim().to_string();
    if share_code.is_empty() {
        return None;
    }
    let q = caps.get(3).map(|m| m.as_str()).unwrap_or("");
    let mut receive_code = query_code(q, &["password"]);
    if receive_code.is_empty() {
        receive_code = query_code(q, &["pwd"]);
    }
    if receive_code.is_empty() {
        receive_code = query_code(q, &["passwd"]);
    }
    if receive_code.is_empty() {
        receive_code = fallback_password.trim().to_string();
    }
    let url = if !receive_code.is_empty() {
        format!("https://{host}/s/{share_code}?password={receive_code}")
    } else {
        format!("https://{host}/s/{share_code}")
    };
    Some(ParsedShareUrl {
        share_code,
        receive_code,
        host,
        url,
    })
}

pub fn is_multipart_archive(name: &str) -> bool {
    MULTIPART_RE.is_match(name.trim())
}

pub fn password_tag(name: &str) -> String {
    PASSWORD_CAPTURE_RE
        .captures(name)
        .map(|c| {
            let a = c.get(1).map(|m| m.as_str()).unwrap_or("");
            let b = c.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("{a}{b}").trim().to_string()
        })
        .unwrap_or_default()
}

pub fn same_name_folder_label(archive_name: &str, title_hint: Option<&str>) -> String {
    let mut base = archive_name.trim().to_string();
    if !base.is_empty() {
        base = ARCHIVE_RE.replace(&base, "").to_string();
        base = PASSWORD_TAG_RE.replace_all(&base, "").trim().to_string();
    }
    if base.is_empty() {
        base = title_hint.unwrap_or("").trim().to_string();
        if base.is_empty() {
            base = "解压内容".to_string();
        }
    }
    let base = BAD_FOLDER_CHARS_RE.replace_all(&base, "_");
    let base = BAD_FOLDER_OTHER_RE.replace_all(&base, "_");
    let base = WHITESPACE_RE.replace_all(&base, " ");
    let trimmed: String = base.trim().chars().take(200).collect();
    if trimmed.is_empty() {
        "解压内容".to_string()
    } else {
        trimmed
    }
}

/// `share.py::_tagged_name` (folders also get tag).
pub fn tagged_received_name(name: &str, is_dir: bool, pwd: &str) -> String {
    let pwd = pwd.trim();
    if pwd.is_empty() || name.trim().is_empty() {
        return String::new();
    }
    let tag = format!(" [密码 {pwd}]");
    if is_dir {
        let stem: String = name.chars().take(180).collect();
        return format!("{stem}{tag}");
    }
    if is_multipart_archive(name) {
        return String::new();
    }
    if let Some(m) = ARCHIVE_RE.find(name) {
        let stem: String = name[..m.start()].chars().take(170).collect();
        format!("{stem}{tag}{}", m.as_str())
    } else {
        String::new()
    }
}

/// `rename_after_save.py::password_labelled_name` (archives only, skips already tagged).
pub fn password_labelled_name(name: &str, password: &str) -> String {
    let base = name.trim();
    let pwd = password.trim();
    if base.is_empty() || pwd.is_empty() || is_multipart_archive(base) {
        return String::new();
    }
    let Some(m) = ARCHIVE_RE.find(base) else {
        return String::new();
    };
    let stem = base[..m.start()].trim();
    if stem.is_empty() || PASSWORD_TAG_RE.is_match(stem) {
        return String::new();
    }
    let stem: String = stem.chars().take(170).collect();
    format!("{stem} [密码 {pwd}]{}", m.as_str())
}

pub fn safe_local_name(name: &str) -> String {
    let norm = name.replace('\\', "/");
    let base = norm.rsplit('/').next().unwrap_or("").trim();
    let base = if base.is_empty() { "archive" } else { base };
    SAFE_ARCHIVE_NAME_RE.replace_all(base, "_").to_string()
}

pub fn fmt_size(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || unit == "TB" {
            return if unit == "B" {
                format!("{v:.0} {unit}")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    format!("{v:.1} TB")
}

pub fn public_result_clean(result: &Value) -> Value {
    let mut obj = result.as_object().cloned().unwrap_or_default();
    obj.remove("raw");
    if let Some(Value::Array(rows)) = obj.get("failed").cloned() {
        let clean: Vec<Value> = rows
            .into_iter()
            .filter(|r| r.is_object())
            .map(|r| {
                let m = str_of(r.get("message"));
                let msg = if m.is_empty() {
                    "失败".to_string()
                } else {
                    m
                };
                json!({"url": str_of(r.get("url")), "message": msg})
            })
            .collect();
        obj.insert("failed".to_string(), Value::Array(clean));
    }
    if let Some(Value::Array(hashes)) = obj.get("infoHashes").cloned() {
        obj.insert(
            "infoHashes".to_string(),
            Value::Array(
                hashes
                    .into_iter()
                    .map(|h| Value::String(str_of(Some(&h))))
                    .filter(|h| !h.as_str().unwrap_or("").is_empty())
                    .collect(),
            ),
        );
    }
    if let Some(Value::Array(rows)) = obj.get("perUrl").cloned() {
        let clean: Vec<Value> = rows
            .into_iter()
            .filter(|r| r.is_object())
            .map(|r| {
                json!({
                    "url": str_of(r.get("url")),
                    "message": str_of(r.get("message")),
                })
            })
            .collect();
        obj.insert("perUrl".to_string(), Value::Array(clean));
    }
    Value::Object(obj)
}

pub fn public_envelope_response(
    result: &Value,
    message: &str,
    status: u16,
    extra: Value,
) -> Response {
    let mut data = public_result_clean(result);
    if let (Some(dst), Some(src)) = (data.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let _ = Json::<Value>(data.clone());
    envelope_json(data, message, status)
}

pub fn hashes_from_offline_urls(urls: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in urls {
        let u = raw.trim();
        let low = u.to_lowercase();
        let mut h = String::new();
        if low.starts_with("ed2k://") {
            let parts: Vec<&str> = u.split('|').collect();
            if parts.len() >= 5 {
                let cand = parts[4].trim();
                if cand.len() == 32 && cand.chars().all(|c| c.is_ascii_hexdigit()) {
                    h = cand.to_lowercase();
                }
            }
        } else if low.starts_with("magnet:") {
            static BTIH_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?i)xt=urn:btih:([A-Fa-f0-9]{40}|[A-Za-z2-7]{32})")
                    .expect("btih regex")
            });
            if let Some(c) = BTIH_RE.captures(u).and_then(|m| m.get(1)) {
                h = c.as_str().to_lowercase();
            }
        }
        if !h.is_empty() && !out.contains(&h) {
            out.push(h);
        }
    }
    out
}
