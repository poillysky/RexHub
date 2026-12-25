use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex as AsyncMutex;

use rexhub_core::auth::AuthUser;
use rexhub_core::response::{envelope_parts, validation_detail, validation_error_response};
use rexhub_core::serde_util::{QueryMap, parse_i64};
use rexhub_core::{ApiError, ApiResult, CoreState};

#[derive(Debug)]
pub struct Cache {
    inner: AsyncMutex<HashMap<String, (Instant, Value)>>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            inner: AsyncMutex::new(HashMap::new()),
        }
    }
}

impl Cache {
    pub async fn get(&self, key: &str, ttl_secs: u64) -> Option<Value> {
        let map = self.inner.lock().await;
        let now = Instant::now();
        let ttl = Duration::from_secs(ttl_secs);
        let found = map.get(key).and_then(|(at, v)| {
            if now.saturating_duration_since(*at) < ttl {
                Some(v.clone())
            } else {
                None
            }
        });
        if found.is_some() {
            return found;
        }
        None
    }

    pub async fn stale(&self, key: &str) -> Option<Value> {
        self.inner
            .lock()
            .await
            .get(key)
            .map(|(_, value)| value.clone())
    }

    pub async fn put(&self, key: String, value: Value, cap: usize) {
        let mut map = self.inner.lock().await;
        if map.len() >= cap
            && !map.contains_key(&key)
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(key, (Instant::now(), value));
    }

    pub async fn remove(&self, key: &str) {
        self.inner.lock().await.remove(key);
    }

    pub async fn clear(&self) {
        self.inner.lock().await.clear();
    }
}

pub fn now_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now_unix() -> i64 {
    now_secs_f64() as i64
}

pub fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn py_str(v: Option<&Value>) -> String {
    match v.unwrap_or(&Value::Null) {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        other => other.to_string(),
    }
}

pub fn s_field(obj: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(s)) = obj.get(key)
            && !s.trim().is_empty()
        {
            return s.trim().to_string();
        }
    }
    String::new()
}

pub fn s_null(obj: &Value, keys: &[&str]) -> Value {
    let s = s_field(obj, keys);
    if s.is_empty() { Value::Null } else { json!(s) }
}

pub fn i_field(v: Option<&Value>, default: i64) -> i64 {
    parse_i64(v.unwrap_or(&Value::Null)).unwrap_or(default)
}

pub fn f_field(v: Option<&Value>) -> Option<f64> {
    match v.unwrap_or(&Value::Null) {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

pub fn b_field(v: Option<&Value>) -> bool {
    match v.unwrap_or(&Value::Null) {
        Value::Bool(b) => *b,
        Value::String(s) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "y"
        ),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::Null => false,
        other => py_truthy(other),
    }
}

pub fn clean_bool(v: Option<&Value>, default: bool) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(default),
        _ => default,
    }
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub fn arg_str(args: &Value, key: &str, default: &str) -> String {
    match args.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => default.to_string(),
    }
}

pub fn arg_i64(args: &Value, key: &str, default: i64) -> i64 {
    parse_i64(args.get(key).unwrap_or(&Value::Null)).unwrap_or(default)
}

pub fn normalize_base(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return String::new();
    }
    if !s.contains("://") {
        s = format!("http://{s}");
    }
    let Ok(u) = url::Url::parse(&s) else {
        return String::new();
    };
    if !matches!(u.scheme(), "http" | "https")
        || u.host_str().map(str::is_empty).unwrap_or(true)
        || u.port().is_none() && s_port_invalid(&s)
    {
        return String::new();
    }
    s.trim_end_matches('/').to_string()
}

fn s_port_invalid(raw: &str) -> bool {
    raw.parse::<url::Url>().is_err()
}

pub fn quote_component(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub fn quote_plus(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else if *b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub fn seg(value: &str, field: &str) -> ApiResult<String> {
    let text = value.trim();
    if text.is_empty()
        || text.contains('/')
        || text.contains('\\')
        || text.contains('%')
        || text.contains("..")
    {
        return Err(ApiError::bad_request(format!("{field} 非法")));
    }
    Ok(quote_component(text))
}

pub fn guard_path(path: &str) -> ApiResult<String> {
    let text = path.trim().trim_matches('/');
    if text.is_empty() {
        return Err(ApiError::bad_request("非法的 MoviePilot 路径"));
    }
    for part in text.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\\') {
            return Err(ApiError::bad_request("非法的 MoviePilot 路径"));
        }
    }
    Ok(text.to_string())
}

pub fn base_url_from_headers(headers: &HeaderMap) -> String {
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .filter(|s| matches!(*s, "http" | "https"))
        .unwrap_or("http");
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("localhost");
    format!("{scheme}://{host}")
}

pub async fn session_user(state: &CoreState, headers: &HeaderMap) -> ApiResult<AuthUser> {
    state.auth.require_session(headers).await
}

pub async fn session_admin(state: &CoreState, headers: &HeaderMap) -> ApiResult<AuthUser> {
    let user = session_user(state, headers).await?;
    if !user.is_admin {
        return Err(ApiError::forbidden("需要管理员权限"));
    }
    Ok(user)
}

pub async fn makers_user(state: &CoreState, headers: &HeaderMap) -> ApiResult<AuthUser> {
    state.auth.require_session_with(headers, "未登录").await
}

pub fn raw_json(value: Value) -> Response {
    Json(value).into_response()
}

pub fn wrap(data: Value) -> Value {
    envelope_parts(data, "ok", 200)
}

pub fn wrap_message(data: Value, message: &str) -> Value {
    envelope_parts(data, message, 200)
}

pub fn validation_err(
    etype: &str,
    loc: &[&str],
    msg: impl Into<String>,
    detail: Option<String>,
) -> Response {
    let loc_str: Vec<String> = loc.iter().map(|s| (*s).to_string()).collect();
    let msg_owned = msg.into();
    let detail_owned =
        detail.unwrap_or_else(|| validation_detail(etype, &loc_str, &msg_owned, None, None));
    validation_error_response(
        &detail_owned,
        vec![json!({
            "loc": loc_str,
            "type": etype,
            "msg": msg_owned,
        })],
    )
}

fn too_short_response(loc: &[&str], min: usize) -> Response {
    let unit = if min == 1 { "character" } else { "characters" };
    let msg = format!("String should have at least {min} {unit}");
    validation_error_response(
        &msg,
        vec![json!({
            "loc": loc.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
            "type": "string_too_short",
            "msg": msg,
        })],
    )
}

fn too_long_response(loc: &[&str], max: usize) -> Response {
    let unit = if max == 1 { "character" } else { "characters" };
    let msg = format!("String should have at most {max} {unit}");
    validation_error_response(
        &msg,
        vec![json!({
            "loc": loc.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
            "type": "string_too_long",
            "msg": msg,
        })],
    )
}

pub fn check_str_len(
    s: &str,
    loc: &[&str],
    min: Option<usize>,
    max: Option<usize>,
) -> Result<(), Response> {
    let n = s.chars().count();
    if let Some(min) = min
        && n < min
    {
        return Err(too_short_response(loc, min));
    }
    if let Some(max) = max
        && n > max
    {
        return Err(too_long_response(loc, max));
    }
    Ok(())
}

pub fn q_str(
    q: &QueryMap,
    key: &str,
    default: &str,
    required: bool,
    min: Option<usize>,
    max: Option<usize>,
) -> Result<String, Response> {
    let Some(raw) = q.get(key) else {
        if required {
            return Err(validation_err(
                "missing",
                &["query", key],
                "Field required",
                None,
            ));
        }
        return Ok(default.to_string());
    };
    check_str_len(raw, &["query", key], min, max)?;
    Ok(raw.to_string())
}

pub fn q_i64(
    q: &QueryMap,
    key: &str,
    default: i64,
    min: Option<i64>,
    max: Option<i64>,
) -> Result<i64, Response> {
    let Some(raw) = q.get(key) else {
        return Ok(default);
    };
    let Ok(n) = raw.trim().parse::<i64>() else {
        return Err(validation_err(
            "int_parsing",
            &["query", key],
            "Input should be a valid integer, unable to parse string as an integer",
            None,
        ));
    };
    if let Some(min) = min
        && n < min
    {
        return Err(validation_err(
            "greater_than_equal",
            &["query", key],
            format!("Input should be greater than or equal to {min}"),
            None,
        ));
    }
    if let Some(max) = max
        && n > max
    {
        return Err(validation_err(
            "less_than_equal",
            &["query", key],
            format!("Input should be less than or equal to {max}"),
            None,
        ));
    }
    Ok(n)
}

pub fn q_bool(q: &QueryMap, key: &str, default: bool) -> Result<bool, Response> {
    let Some(raw) = q.get(key) else {
        return Ok(default);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Ok(true),
        "0" | "false" | "no" | "n" | "off" => Ok(false),
        _ => Err(validation_err(
            "bool_parsing",
            &["query", key],
            "Input should be a valid boolean, unable to interpret input",
            None,
        )),
    }
}

pub fn parse_json_body(bytes: &[u8]) -> Result<Value, Response> {
    serde_json::from_slice(bytes).map_err(|e| {
        validation_error_response(
            "请求 JSON 格式不正确",
            vec![json!({"loc": ["body"], "type": "json_invalid", "msg": e.to_string()})],
        )
    })
}

pub fn body_obj(v: &Value) -> Result<&Map<String, Value>, Response> {
    v.as_object().ok_or_else(|| {
        validation_err(
            "model_type",
            &["body"],
            "Input should be a valid dictionary or object to extract fields from",
            None,
        )
    })
}

pub fn b_str(
    obj: &Map<String, Value>,
    key: &str,
    default: &str,
    min: Option<usize>,
    max: Option<usize>,
) -> Result<String, Response> {
    let Some(v) = obj.get(key) else {
        return Ok(default.to_string());
    };
    let Some(s) = v.as_str() else {
        return Err(validation_err(
            "string_type",
            &["body", key],
            "Input should be a valid string",
            Some(format!("参数类型不正确：{key}")),
        ));
    };
    check_str_len(s, &["body", key], min, max)?;
    Ok(s.to_string())
}

pub fn b_required_str(
    obj: &Map<String, Value>,
    key: &str,
    min: Option<usize>,
    max: Option<usize>,
) -> Result<String, Response> {
    let Some(v) = obj.get(key) else {
        return Err(validation_err(
            "missing",
            &["body", key],
            "Field required",
            Some(format!("缺少必填参数：{key}")),
        ));
    };
    let Some(s) = v.as_str() else {
        return Err(validation_err(
            "string_type",
            &["body", key],
            "Input should be a valid string",
            Some(format!("参数类型不正确：{key}")),
        ));
    };
    check_str_len(s, &["body", key], min, max)?;
    Ok(s.to_string())
}

pub fn b_bool(obj: &Map<String, Value>, key: &str, default: bool) -> Result<bool, Response> {
    let Some(v) = obj.get(key) else {
        return Ok(default);
    };
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) if n.as_f64() == Some(1.0) => Ok(true),
        Value::Number(n) if n.as_f64() == Some(0.0) => Ok(false),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "y" | "on" => Ok(true),
            "0" | "false" | "no" | "n" | "off" => Ok(false),
            _ => Err(validation_err(
                "bool_parsing",
                &["body", key],
                "Input should be a valid boolean, unable to interpret input",
                None,
            )),
        },
        _ => Err(validation_err(
            "bool_type",
            &["body", key],
            "Input should be a valid boolean",
            Some(format!("参数类型不正确：{key}")),
        )),
    }
}

pub fn b_f64_opt(
    obj: &Map<String, Value>,
    key: &str,
    default: Option<f64>,
    min: f64,
    max: f64,
) -> Result<Option<f64>, Response> {
    let Some(v) = obj.get(key) else {
        return Ok(default);
    };
    if v.is_null() {
        return Ok(None);
    }
    let parsed = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(f) = parsed.filter(|f| f.is_finite()) else {
        return Err(validation_err(
            "float_parsing",
            &["body", key],
            "Input should be a valid number",
            None,
        ));
    };
    if f < min || f > max {
        return Err(validation_err(
            if f < min {
                "greater_than_equal"
            } else {
                "less_than_equal"
            },
            &["body", key],
            format!("Input should be between {min} and {max}"),
            None,
        ));
    }
    Ok(Some(f))
}

pub fn b_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, Response> {
    let Some(v) = obj.get(key) else {
        return Ok(Vec::new());
    };
    let Some(arr) = v.as_array() else {
        return Err(validation_err(
            "list_type",
            &["body", key],
            "Input should be a valid list",
            Some(format!("参数类型不正确：{key}")),
        ));
    };
    arr.iter()
        .map(|item| {
            item.as_str().map(str::to_string).ok_or_else(|| {
                validation_err(
                    "string_type",
                    &["body", key],
                    "Input should be a valid string",
                    Some(format!("参数类型不正确：{key}")),
                )
            })
        })
        .collect()
}

pub fn bytes_response(
    status: StatusCode,
    content_type: &str,
    bytes: Vec<u8>,
    cache: &str,
) -> Response {
    let mut resp = Response::new(axum::body::Body::from(bytes));
    *resp.status_mut() = status;
    let headers = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(cache) {
        headers.insert(header::CACHE_CONTROL, v);
    }
    resp
}

pub fn first_arr_str(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

#[macro_export]
macro_rules! resp_try {
    ($expr:expr) => {
        match $expr {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}
