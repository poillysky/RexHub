use std::sync::LazyLock;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::{Value, json};

use rexhub_core::auth::AuthUser;
use rexhub_core::error::ApiError;
use rexhub_core::response::envelope_parts;
use rexhub_core::state::CoreState;

pub type HResult<T> = Result<T, HError>;

pub struct HError(pub Response);

impl std::fmt::Debug for HError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HError")
            .field("status", &self.0.status())
            .finish()
    }
}

impl HError {
    pub fn http(status: StatusCode, detail: impl Into<String>) -> Self {
        Self((status, Json(json!({ "detail": detail.into() }))).into_response())
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::http(StatusCode::BAD_REQUEST, detail)
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::http(StatusCode::FORBIDDEN, detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::http(StatusCode::NOT_FOUND, detail)
    }

    pub fn bad_gateway(detail: impl Into<String>) -> Self {
        Self::http(StatusCode::BAD_GATEWAY, detail)
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::http(StatusCode::INTERNAL_SERVER_ERROR, detail)
    }

    pub fn validation(detail: &str, loc: Vec<Value>, etype: &str, msg: &str) -> Self {
        Self(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "detail": detail,
                    "errors": [{ "loc": loc, "type": etype, "msg": msg }],
                })),
            )
                .into_response(),
        )
    }

    pub fn missing_param(field: &str, loc_kind: &str) -> Self {
        Self::validation(
            &format!("缺少必填参数：{field}"),
            vec![json!(loc_kind), json!(field)],
            "missing",
            "Field required",
        )
    }
}

impl From<ApiError> for HError {
    fn from(value: ApiError) -> Self {
        Self(value.into_response())
    }
}

impl IntoResponse for HError {
    fn into_response(self) -> Response {
        self.0
    }
}

pub fn envelope_ok(data: Value, message: &str) -> Response {
    Json(envelope_parts(data, message, 200)).into_response()
}

pub fn envelope_ok200_fail(message: &str) -> Response {
    Json(envelope_parts(json!({ "ok": false }), message, 200)).into_response()
}

pub fn json_resp(value: Value) -> Response {
    Json(value).into_response()
}

pub fn json_invalid_herror(e: &serde_json::Error, raw: &[u8]) -> HError {
    let line_start: usize = if e.line() > 1 {
        std::str::from_utf8(raw)
            .ok()
            .map(|s| {
                s.split_inclusive('\n')
                    .take(e.line().saturating_sub(1))
                    .map(str::len)
                    .sum()
            })
            .unwrap_or(0)
    } else {
        0
    };
    let pos = (line_start + e.column().saturating_sub(1)).min(raw.len());
    HError((
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "detail": "JSON decode error",
            "errors": [{"loc": ["body", pos.to_string()], "type": "json_invalid", "msg": "JSON decode error"}],
        })),
    )
        .into_response())
}

/// Exact `app.main._validation_message` logic (note bool_type/float_type are NOT in the Chinese type set).
pub fn py_validation_detail(etype: &str, loc: &[String], msg: &str) -> String {
    let parts: Vec<&str> = loc
        .iter()
        .map(String::as_str)
        .filter(|p| *p != "body")
        .collect();
    let field = if parts.is_empty() {
        "参数".to_string()
    } else {
        parts.join(".")
    };
    if etype == "missing" {
        return format!("缺少必填参数：{field}");
    }
    if matches!(
        etype,
        "string_type" | "int_type" | "list_type" | "dict_type"
    ) {
        return format!("参数类型不正确：{field}");
    }
    if etype == "value_error" {
        let clean = msg.replace("Value error, ", "");
        let trimmed = clean.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if msg.is_empty() {
        "请求参数不合法".to_string()
    } else {
        msg.to_string()
    }
}

pub fn missing_body_herror() -> HError {
    validation_errors_herror(vec![json!({
        "loc": ["body"], "type": "missing", "msg": "Field required",
    })])
}

pub fn validation_errors_herror(errors: Vec<Value>) -> HError {
    let Some(first) = errors.first() else {
        return HError(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "请求参数不合法", "errors": [] })),
            )
                .into_response(),
        );
    };
    let etype = first.get("type").and_then(Value::as_str).unwrap_or("");
    let msg = first.get("msg").and_then(Value::as_str).unwrap_or("");
    let loc_strs: Vec<String> = first
        .get("loc")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let detail = py_validation_detail(etype, &loc_strs, msg);
    HError(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": detail, "errors": errors })),
        )
            .into_response(),
    )
}

pub fn pydantic_lax_bool(v: &Value) -> Option<Result<bool, (&'static str, &'static str)>> {
    match v {
        Value::Bool(b) => Some(Ok(*b)),
        Value::String(s) => {
            let low = s.to_ascii_lowercase();
            if matches!(low.as_str(), "1" | "true" | "on" | "yes" | "y" | "t") {
                Some(Ok(true))
            } else if matches!(low.as_str(), "0" | "false" | "off" | "no" | "n" | "f") {
                Some(Ok(false))
            } else {
                Some(Err((
                    "bool_parsing",
                    "Input should be a valid boolean, unable to interpret input",
                )))
            }
        }
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f == 0.0 {
                Some(Ok(false))
            } else if f == 1.0 {
                Some(Ok(true))
            } else {
                Some(Err((
                    "bool_parsing",
                    "Input should be a valid boolean, unable to interpret input",
                )))
            }
        }
        _ => Some(Err(("bool_type", "Input should be a valid boolean"))),
    }
}

pub fn pydantic_lax_i64(v: &Value) -> Result<i64, (&'static str, &'static str)> {
    match v {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).map_err(|_| {
                    (
                        "int_parsing",
                        "Input should be a valid integer, unable to parse string as an integer",
                    )
                })
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                    Ok(f as i64)
                } else {
                    Err((
                        "int_from_float",
                        "Input should be a valid integer, got a number with a fractional part",
                    ))
                }
            } else {
                Err((
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                ))
            }
        }
        Value::String(s) => s.trim().parse::<i64>().map_err(|_| {
            (
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            )
        }),
        _ => Err(("int_type", "Input should be a valid integer")),
    }
}

pub enum PField {
    Str {
        name: &'static str,
        alias: Option<&'static str>,
        required: bool,
        min: usize,
        default: &'static str,
    },
    OptStr {
        name: &'static str,
        alias: Option<&'static str>,
    },
    Bool {
        name: &'static str,
        alias: Option<&'static str>,
        default: Option<bool>,
    },
    Int {
        name: &'static str,
        default: i64,
    },
    Map {
        name: &'static str,
    },
}

fn lookup_field<'a>(
    map: &'a serde_json::Map<String, Value>,
    name: &str,
    alias: Option<&str>,
) -> Option<(&'a Value, &'a str)> {
    if let Some(al) = alias
        && let Some((k, v)) = map.get_key_value(al)
    {
        return Some((v, k.as_str()));
    }
    map.get_key_value(name).map(|(k, v)| (v, k.as_str()))
}

pub fn parse_pydantic_body_bytes(raw: &[u8], specs: &[PField]) -> Result<Vec<Value>, HError> {
    if raw.is_empty() {
        return Err(missing_body_herror());
    }
    let val: Value = serde_json::from_slice(raw).map_err(|e| json_invalid_herror(&e, raw))?;
    let Some(map) = val.as_object() else {
        return Err(validation_errors_herror(vec![json!({
            "loc": ["body"],
            "type": "model_attributes_type",
            "msg": "Input should be a valid dictionary or object to extract fields from",
        })]));
    };
    let mut values = Vec::with_capacity(specs.len());
    let mut errors = Vec::new();
    for spec in specs {
        match spec {
            PField::Str {
                name,
                alias,
                required,
                min,
                default,
            } => {
                let found = lookup_field(map, name, *alias);
                let loc_name = found.map(|(_, k)| k).unwrap_or(name);
                match found.map(|(v, _)| v) {
                    None => {
                        if *required {
                            errors.push(json!({"loc": ["body", loc_name], "type": "missing", "msg": "Field required"}));
                            values.push(Value::Null);
                        } else {
                            values.push(Value::String((*default).to_string()));
                        }
                    }
                    Some(Value::String(s)) => {
                        let n = s.chars().count();
                        if n < *min {
                            let unit = if *min == 1 { "character" } else { "characters" };
                            errors.push(json!({
                                "loc": ["body", loc_name], "type": "string_too_short",
                                "msg": format!("String should have at least {min} {unit}"),
                            }));
                        }
                        values.push(Value::String(s.clone()));
                    }
                    Some(_) => {
                        errors.push(json!({"loc": ["body", loc_name], "type": "string_type", "msg": "Input should be a valid string"}));
                        values.push(Value::Null);
                    }
                }
            }
            PField::OptStr { name, alias } => match lookup_field(map, name, *alias) {
                None | Some((Value::Null, _)) => values.push(Value::Null),
                Some((Value::String(s), _)) => values.push(Value::String(s.clone())),
                Some((_, loc_name)) => {
                    errors.push(json!({"loc": ["body", loc_name], "type": "string_type", "msg": "Input should be a valid string"}));
                    values.push(Value::Null);
                }
            },
            PField::Bool {
                name,
                alias,
                default,
            } => match lookup_field(map, name, *alias) {
                None => match default {
                    Some(d) => values.push(Value::Bool(*d)),
                    None => values.push(Value::Null),
                },
                Some((Value::Null, _)) if default.is_none() => values.push(Value::Null),
                Some((v, loc_name)) => match pydantic_lax_bool(v) {
                    Some(Ok(b)) => values.push(Value::Bool(b)),
                    Some(Err((etype, msg))) => {
                        errors.push(json!({"loc": ["body", loc_name], "type": etype, "msg": msg}));
                        values.push(Value::Null);
                    }
                    None => {
                        errors.push(json!({"loc": ["body", loc_name], "type": "bool_type", "msg": "Input should be a valid boolean"}));
                        values.push(Value::Null);
                    }
                },
            },
            PField::Int { name, default } => match map.get(*name) {
                None => values.push(json!(*default)),
                Some(v) => match pydantic_lax_i64(v) {
                    Ok(n) => values.push(json!(n)),
                    Err((etype, msg)) => {
                        errors.push(json!({"loc": ["body", name], "type": etype, "msg": msg}));
                        values.push(Value::Null);
                    }
                },
            },
            PField::Map { name } => match map.get(*name) {
                None => values.push(Value::Object(serde_json::Map::new())),
                Some(v) if v.is_object() => values.push(v.clone()),
                Some(_) => {
                    errors.push(json!({"loc": ["body", name], "type": "dict_type", "msg": "Input should be a valid dictionary"}));
                    values.push(Value::Null);
                }
            },
        }
    }
    if !errors.is_empty() {
        return Err(validation_errors_herror(errors));
    }
    Ok(values)
}

pub async fn parse_pydantic_body(req: Request, specs: &[PField]) -> HResult<Vec<Value>> {
    let bytes = Bytes::from_request(req, &())
        .await
        .map_err(|e| HError::bad_request(format!("读取请求体失败: {e}")))?;
    parse_pydantic_body_bytes(&bytes, specs)
}

pub fn require_query<'a>(
    q: &'a rexhub_core::serde_util::QueryMap,
    field: &str,
) -> HResult<&'a str> {
    q.get(field).ok_or_else(|| {
        HError::validation(
            &format!("缺少必填参数：query.{field}"),
            vec![json!("query"), json!(field)],
            "missing",
            "Field required",
        )
    })
}

/// `app.auth.routes.require_user` (401 "未登录", any logged-in user).
pub async fn require_user(core: &CoreState, headers: &HeaderMap) -> HResult<AuthUser> {
    Ok(core.auth.require_session_with(headers, "未登录").await?)
}

/// `app.auth.routes.require_admin` (401 "未登录", 403 "需要管理员权限").
pub async fn require_admin_routes(core: &CoreState, headers: &HeaderMap) -> HResult<AuthUser> {
    let user = require_user(core, headers).await?;
    if !user.is_admin {
        return Err(HError::forbidden("需要管理员权限"));
    }
    Ok(user)
}

/// `app.rexhub.auth_guard.require_session` (401 "登录已过期，请重新登录").
pub async fn require_session_guard(core: &CoreState, headers: &HeaderMap) -> HResult<AuthUser> {
    Ok(core.auth.require_session(headers).await?)
}

/// `app.rexhub.auth_guard.require_admin` (401 "登录已过期，请重新登录", 403 "需要管理员权限").
pub async fn require_admin_guard(core: &CoreState, headers: &HeaderMap) -> HResult<AuthUser> {
    Ok(core.auth.require_admin(headers).await?)
}

pub fn py_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

pub fn as_bool(raw: Option<&Value>, default: bool) -> bool {
    match raw {
        None | Some(Value::Null) => default,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(default),
        Some(Value::String(s)) => {
            let t = s.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "1" | "true" | "yes" | "on") {
                true
            } else if matches!(t.as_str(), "0" | "false" | "no" | "off" | "") {
                false
            } else {
                default
            }
        }
        _ => default,
    }
}

pub fn clean_port(value: Option<&Value>) -> i64 {
    let Some(v) = value else { return 0 };
    let n = match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    };
    if (0 < n) && (n < 65536) { n } else { 0 }
}

pub fn truncate_chars(s: &str, limit: usize) -> String {
    s.chars().take(limit).collect()
}

pub const PYTHON_QUOTE_SAFE_NONE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub const PYTHON_QUOTE_SAFE_SLASH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

pub fn py_quote(s: &str) -> String {
    utf8_percent_encode(s, PYTHON_QUOTE_SAFE_NONE).to_string()
}

pub fn py_quote_path(s: &str) -> String {
    utf8_percent_encode(s, PYTHON_QUOTE_SAFE_SLASH).to_string()
}

pub fn normalize_proxy_url(raw: &str) -> String {
    rexhub_core::http::normalize_proxy_url(raw)
}

pub fn normalize_flare_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return String::new();
    }
    if !s.contains("://") {
        s = format!("http://{s}");
    }
    while s.ends_with('/') {
        s.pop();
    }
    if s.to_ascii_lowercase().ends_with("/v1") {
        s.truncate(s.len() - 3);
        while s.ends_with('/') {
            s.pop();
        }
    }
    match url::Url::parse(&s) {
        Ok(u)
            if matches!(u.scheme(), "http" | "https")
                && u.host_str().map(|h| !h.is_empty()).unwrap_or(false) =>
        {
            s
        }
        _ => String::new(),
    }
}

fn host_port_of(full: &str) -> String {
    let Ok(u) = url::Url::parse(full) else {
        return String::new();
    };
    let Some(host) = u.host_str().filter(|h| !h.is_empty()) else {
        return String::new();
    };
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match u.port() {
        Some(p) => format!("{host_fmt}:{p}"),
        None => host_fmt,
    }
}

pub fn proxy_host_port(raw: &str) -> String {
    let full = normalize_proxy_url(raw);
    if full.is_empty() {
        return String::new();
    }
    host_port_of(&full)
}

pub fn flare_host_port(raw: &str) -> String {
    let full = normalize_flare_url(raw);
    if full.is_empty() {
        return String::new();
    }
    host_port_of(&full)
}

pub fn valid_host_port(normalized: &str) -> bool {
    let Ok(u) = url::Url::parse(normalized) else {
        return false;
    };
    u.host_str().map(|h| !h.is_empty()).unwrap_or(false)
        && u.port().map(|p| (1..=65535).contains(&p)).unwrap_or(false)
}

pub fn keep_proxy_auth(previous: &str, current: &str) -> String {
    if current.is_empty() || current.contains('@') || previous.is_empty() {
        return current.to_string();
    }
    let (Ok(old), Ok(new)) = (url::Url::parse(previous), url::Url::parse(current)) else {
        return current.to_string();
    };
    if old.username().is_empty() {
        return current.to_string();
    }
    if (old.host_str(), old.port()) != (new.host_str(), new.port()) {
        return current.to_string();
    }
    // Splice authority in raw string (Python urlparse `_replace(netloc=...).geturl()` keeps exact formatting).
    let Some(scheme_end) = current.find("://") else {
        return current.to_string();
    };
    let ns = scheme_end + 3;
    let ne = current[ns..]
        .find(['/', '?', '#'])
        .map(|rel| ns + rel)
        .unwrap_or(current.len());
    let auth = match old.password() {
        Some(pass) => format!("{}:{}", old.username(), pass),
        None => old.username().to_string(),
    };
    format!(
        "{}{auth}@{}{}",
        &current[..ns],
        &current[ns..ne],
        &current[ne..]
    )
}

static CRED_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(://)[^/@\s]+@").unwrap());
static DSN_SECRET_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(://[^:/@\s]+:)[^@\s]+@").unwrap());

pub fn redact_url_creds(text: &str) -> String {
    CRED_RE.replace_all(text, "$1***@").to_string()
}

pub fn redact_dsn(text: &str) -> String {
    DSN_SECRET_RE.replace_all(text, "$1***@").to_string()
}

pub fn friendly_probe_error_text(raw: &str) -> String {
    let msg = redact_url_creds(raw.trim());
    let msg = if msg.is_empty() {
        "error"
    } else {
        msg.as_str()
    };
    let low = msg.to_ascii_lowercase();
    if low.contains("connect") || low.contains("timeout") {
        "无法连接代理或目标站超时".to_string()
    } else if low.contains("proxy") {
        format!("代理错误：{msg}")
    } else {
        msg.to_string()
    }
}

pub fn friendly_reqwest_error(e: &reqwest::Error) -> String {
    if e.is_timeout() || e.is_connect() {
        return "无法连接代理或目标站超时".to_string();
    }
    // Include the error source chain (e.g. "Connection refused") so network failures
    // map to the same friendly Chinese text as Python httpx/urllib errors.
    let mut chain = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(cause) = src {
        chain.push_str(": ");
        chain.push_str(&cause.to_string());
        src = std::error::Error::source(cause);
    }
    friendly_probe_error_text(&chain)
}

/// `outbound_http/proxy.py` `resolve_proxy_url`: active panel proxy in `library` settings only.
/// 复用 HttpManager 的 2s 缓存与写入即时失效，避免每次图标/元数据请求都查一次元库。
pub async fn resolve_library_proxy_url(core: &CoreState) -> String {
    core.http
        .proxy_url(&core.settings, &core.json, &core.paths)
        .await
        .unwrap_or_default()
}
