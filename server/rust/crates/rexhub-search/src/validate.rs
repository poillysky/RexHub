use axum::response::Response;
use serde_json::{Map, Value, json};

use rexhub_core::response::{validation_detail, validation_error_response};
use rexhub_core::serde_util::{QueryMap, parse_i64};

pub fn query_validation_error(errors: Vec<Value>) -> Response {
    let first = &errors[0];
    let etype = first.get("type").and_then(Value::as_str).unwrap_or("");
    let msg = first.get("msg").and_then(Value::as_str).unwrap_or("");
    let loc: Vec<String> = first
        .get("loc")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    // Exact port of app.main._validation_message (notably float_type/bool_type fall through to msg).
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
    let detail = match etype {
        "too_long" => msg.to_string(),
        "missing" => format!("缺少必填参数：{field}"),
        "string_type" | "int_type" | "list_type" | "dict_type" => {
            format!("参数类型不正确：{field}")
        }
        "value_error" => {
            let clean = msg.replace("Value error, ", "");
            let trimmed = clean.trim();
            if trimmed.is_empty() {
                if msg.trim().is_empty() {
                    "请求参数不合法".to_string()
                } else {
                    msg.to_string()
                }
            } else {
                trimmed.to_string()
            }
        }
        _ => {
            if msg.trim().is_empty() {
                "请求参数不合法".to_string()
            } else {
                msg.to_string()
            }
        }
    };
    validation_error_response(&detail, errors)
}

fn q_err(loc: &[&str], etype: &str, msg: &str) -> Value {
    json!({ "loc": loc, "type": etype, "msg": msg })
}

pub fn parse_lax_int(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.contains('e') || t.contains('E') {
        return None;
    }
    parse_i64(&Value::String(t.to_string()))
}

pub fn parse_lax_f64_str(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|f| f.is_finite())
}

pub struct Q<'a> {
    pub qm: &'a QueryMap,
    pub errors: Vec<Value>,
}

impl<'a> Q<'a> {
    pub fn new(qm: &'a QueryMap) -> Self {
        Self {
            qm,
            errors: Vec::new(),
        }
    }

    fn param(&self, name: &str) -> Option<&'a str> {
        // Starlette QueryParams.get returns the LAST repeated query parameter value.
        self.qm
            .iter()
            .filter(|(k, _)| *k == name)
            .map(|(_, v)| v)
            .last()
    }

    fn check_str_bounds(
        &mut self,
        name: &str,
        val: &str,
        min_len: Option<usize>,
        max_len: Option<usize>,
    ) {
        let len = val.chars().count();
        if let Some(min) = min_len
            && len < min
        {
            let unit = if min == 1 { "character" } else { "characters" };
            self.errors.push(q_err(
                &["query", name],
                "string_too_short",
                &format!("String should have at least {min} {unit}"),
            ));
            return;
        }
        if let Some(max) = max_len
            && len > max
        {
            let unit = if max == 1 { "character" } else { "characters" };
            self.errors.push(q_err(
                &["query", name],
                "string_too_long",
                &format!("String should have at most {max} {unit}"),
            ));
        }
    }

    pub fn req_str(
        &mut self,
        name: &str,
        min_len: Option<usize>,
        max_len: Option<usize>,
    ) -> String {
        match self.param(name) {
            None => {
                self.errors
                    .push(q_err(&["query", name], "missing", "Field required"));
                String::new()
            }
            Some(s) => {
                self.check_str_bounds(name, s, min_len, max_len);
                s.to_string()
            }
        }
    }

    pub fn str_or(&mut self, name: &str, default: &str, max_len: Option<usize>) -> String {
        match self.param(name) {
            None => default.to_string(),
            Some(s) => {
                self.check_str_bounds(name, s, None, max_len);
                s.to_string()
            }
        }
    }

    pub fn opt_str(
        &mut self,
        name: &str,
        min_len: Option<usize>,
        max_len: Option<usize>,
    ) -> Option<String> {
        self.param(name).map(|s| {
            self.check_str_bounds(name, s, min_len, max_len);
            s.to_string()
        })
    }

    fn check_int_bounds(&mut self, name: &str, n: i64, min: Option<i64>, max: Option<i64>) {
        if let Some(lo) = min
            && n < lo
        {
            self.errors.push(q_err(
                &["query", name],
                "greater_than_equal",
                &format!("Input should be greater than or equal to {lo}"),
            ));
            return;
        }
        if let Some(hi) = max
            && n > hi
        {
            self.errors.push(q_err(
                &["query", name],
                "less_than_equal",
                &format!("Input should be less than or equal to {hi}"),
            ));
        }
    }

    pub fn int_or(&mut self, name: &str, default: i64, min: Option<i64>, max: Option<i64>) -> i64 {
        match self.param(name) {
            None => default,
            Some(s) => match parse_lax_int(s) {
                Some(n) => {
                    self.check_int_bounds(name, n, min, max);
                    n
                }
                None => {
                    self.errors.push(q_err(
                        &["query", name],
                        "int_parsing",
                        "Input should be a valid integer, unable to parse string as an integer",
                    ));
                    default
                }
            },
        }
    }

    pub fn req_int(&mut self, name: &str, min: Option<i64>, max: Option<i64>) -> i64 {
        match self.param(name) {
            None => {
                self.errors
                    .push(q_err(&["query", name], "missing", "Field required"));
                0
            }
            Some(s) => match parse_lax_int(s) {
                Some(n) => {
                    self.check_int_bounds(name, n, min, max);
                    n
                }
                None => {
                    self.errors.push(q_err(
                        &["query", name],
                        "int_parsing",
                        "Input should be a valid integer, unable to parse string as an integer",
                    ));
                    0
                }
            },
        }
    }

    pub fn finish<T>(self, val: T) -> Result<T, Response> {
        if self.errors.is_empty() {
            Ok(val)
        } else {
            Err(query_validation_error(self.errors))
        }
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        v.to_string()
    }
}

pub struct Body {
    pub obj: Map<String, Value>,
    pub errors: Vec<Value>,
}

impl Body {
    pub fn parse_bytes(bytes: &[u8]) -> Result<Self, Response> {
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Err(validation_error_response(
                &validation_detail(
                    "missing",
                    &["body".to_string()],
                    "Field required",
                    None,
                    None,
                ),
                vec![q_err(&["body"], "missing", "Field required")],
            ));
        }
        let val: Value = serde_json::from_slice(bytes).map_err(|e| {
            // Match Python stdlib json.JSONDecodeError pos (0-based char offset).
            let pos = if e.is_eof() {
                let text = String::from_utf8_lossy(bytes);
                text.chars().count()
            } else {
                let text = String::from_utf8_lossy(bytes);
                let target_line = e.line().max(1);
                let raw = text.as_bytes();
                let mut idx = 0usize;
                let mut nl_seen = 0usize;
                while nl_seen + 1 < target_line && idx < raw.len() {
                    if raw[idx] == b'\n' {
                        nl_seen += 1;
                    }
                    idx += 1;
                }
                let prefix_chars = text[..idx].chars().count();
                prefix_chars + e.column().saturating_sub(1)
            };
            let pos_str = pos.to_string();
            validation_error_response(
                "JSON decode error",
                vec![json!({
                    "loc": ["body", pos_str],
                    "type": "json_invalid",
                    "msg": "JSON decode error",
                })],
            )
        })?;
        match val {
            Value::Object(obj) => Ok(Self {
                obj,
                errors: Vec::new(),
            }),
            _ => Err(validation_error_response(
                "Input should be a valid dictionary or object to extract fields from",
                vec![q_err(
                    &["body"],
                    "model_attributes_type",
                    "Input should be a valid dictionary or object to extract fields from",
                )],
            )),
        }
    }

    fn b_err(&mut self, name: &str, etype: &str, msg: &str) {
        self.errors.push(q_err(&["body", name], etype, msg));
    }

    pub fn bool_or(&mut self, name: &str, default: bool) -> bool {
        let Some(v) = self.obj.get(name).cloned() else {
            return default;
        };
        match &v {
            Value::Bool(b) => *b,
            Value::Number(n) => match n.as_f64() {
                Some(0.0) => false,
                Some(1.0) => true,
                _ => {
                    self.b_err(
                        name,
                        "bool_parsing",
                        "Input should be a valid boolean, unable to interpret input",
                    );
                    default
                }
            },
            Value::String(s) => {
                let t = s.trim().to_ascii_lowercase();
                if matches!(t.as_str(), "1" | "true" | "yes" | "on") {
                    true
                } else if matches!(t.as_str(), "0" | "false" | "no" | "off") {
                    false
                } else {
                    self.b_err(
                        name,
                        "bool_parsing",
                        "Input should be a valid boolean, unable to interpret input",
                    );
                    default
                }
            }
            _ => {
                self.b_err(name, "bool_type", "Input should be a valid boolean");
                default
            }
        }
    }

    pub fn str_or(&mut self, name: &str, default: &str, max_len: usize) -> String {
        let v_cloned = self.obj.get(name).cloned();
        match v_cloned {
            None => default.to_string(),
            Some(Value::String(s)) => {
                if s.chars().count() > max_len {
                    self.b_err(
                        name,
                        "string_too_long",
                        &format!("String should have at most {max_len} characters"),
                    );
                }
                s
            }
            Some(_) => {
                self.b_err(name, "string_type", "Input should be a valid string");
                default.to_string()
            }
        }
    }

    pub fn opt_str(&mut self, name: &str, max_len: usize) -> Option<String> {
        let v_cloned = self.obj.get(name).cloned();
        match v_cloned {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if s.chars().count() > max_len {
                    self.b_err(
                        name,
                        "string_too_long",
                        &format!("String should have at most {max_len} characters"),
                    );
                }
                Some(s)
            }
            Some(_) => {
                self.b_err(name, "string_type", "Input should be a valid string");
                None
            }
        }
    }

    fn f64_from(&mut self, name: &str, v: &Value) -> Option<f64> {
        match v {
            Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Value::String(s) => match parse_lax_f64_str(s) {
                Some(f) => Some(f),
                None => {
                    self.b_err(
                        name,
                        "float_parsing",
                        "Input should be a valid number, unable to parse string as a number",
                    );
                    None
                }
            },
            _ => {
                self.b_err(name, "float_type", "Input should be a valid number");
                None
            }
        }
    }

    fn check_f64_bounds(&mut self, name: &str, n: f64, min: Option<f64>, max: Option<f64>) {
        if let Some(lo) = min
            && n < lo
        {
            self.b_err(
                name,
                "greater_than_equal",
                &format!("Input should be greater than or equal to {}", fmt_num(lo)),
            );
            return;
        }
        if let Some(hi) = max
            && n > hi
        {
            self.b_err(
                name,
                "less_than_equal",
                &format!("Input should be less than or equal to {}", fmt_num(hi)),
            );
        }
    }

    pub fn f64_or(&mut self, name: &str, default: f64, min: f64, max: f64) -> f64 {
        let Some(v) = self.obj.get(name).cloned() else {
            return default;
        };
        if let Some(n) = self.f64_from(name, &v) {
            self.check_f64_bounds(name, n, Some(min), Some(max));
            return n;
        }
        default
    }

    pub fn opt_f64(&mut self, name: &str, min: f64, max: f64) -> Option<f64> {
        let v = self.obj.get(name)?.clone();
        if v.is_null() {
            return None;
        }
        let n = self.f64_from(name, &v)?;
        self.check_f64_bounds(name, n, Some(min), Some(max));
        Some(n)
    }

    pub fn finish<T>(self, val: T) -> Result<T, Response> {
        if self.errors.is_empty() {
            Ok(val)
        } else {
            Err(query_validation_error(self.errors))
        }
    }
}
