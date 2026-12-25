use serde_json::{Map, Value};

/// Python `bool(x)` truthiness (non-empty string is True even if it says "false").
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

/// Python `str(v or "")` for JSON values.
pub fn py_str_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(b)) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::String(s)) => {
            if s.is_empty() {
                String::new()
            } else {
                s.clone()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Python `str(v)` where v may be null -> `"None"` in a few spots; we only use for non-null keys.
/// Port of `app.core.service_config.normalize_base`.
pub fn normalize_base(url: &str) -> String {
    rexhub_core::avdb::normalize_base(url)
}

pub struct ServiceCommon {
    pub enabled: bool,
    pub base_url: String,
    pub timeout_sec: f64,
    pub note: String,
}

pub fn read_service_common(
    raw: &Value,
    default_timeout: f64,
    min_t: f64,
    max_t: f64,
) -> ServiceCommon {
    let empty = Value::Object(Map::new());
    let raw = if raw.is_object() { raw } else { &empty };
    let enabled = match raw.get("enabled") {
        None | Some(Value::Null) => true,
        Some(v) => py_truthy(v),
    };
    let timeout = raw
        .get("timeoutSec")
        .filter(|v| py_truthy(v))
        .and_then(rexhub_core::serde_util::parse_f64)
        .filter(|t| t.is_finite())
        .unwrap_or(default_timeout)
        .clamp(min_t, max_t);
    ServiceCommon {
        enabled,
        base_url: normalize_base(py_str_or_empty(raw.get("baseUrl")).trim()),
        timeout_sec: timeout,
        note: py_str_or_empty(raw.get("note")),
    }
}

pub fn escape_ilike(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Python `urllib.parse.quote(s, safe='')` for UTF-8 strings.
pub fn quote_safe(s: &str) -> String {
    const SAFE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    percent_encoding::utf8_percent_encode(s, SAFE).to_string()
}

/// Python `urllib.parse.quote(s, safe='/')` (default safe set) for magnet dn=.
pub fn quote_default(s: &str) -> String {
    const SAFE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~')
        .remove(b'/');
    percent_encoding::utf8_percent_encode(s, SAFE).to_string()
}
