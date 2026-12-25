use axum::body::{Bytes, to_bytes};
use axum::response::Response;
use rexhub_core::response::{validation_detail, validation_error_response};
use rexhub_core::serde_util::{QueryMap, parse_f64, parse_python_bool};
use serde_json::{Map, Value, json};

#[derive(Debug, Clone)]
pub struct FieldError {
    pub loc: Vec<String>,
    pub etype: String,
    pub msg: String,
}

impl FieldError {
    pub fn new(loc: Vec<String>, etype: &str, msg: &str) -> Self {
        Self {
            loc,
            etype: etype.to_string(),
            msg: msg.to_string(),
        }
    }
}

pub fn validation_response(errors: Vec<FieldError>) -> Response {
    if errors.is_empty() {
        return validation_error_response("请求参数不合法", vec![]);
    }
    let first = &errors[0];
    let loc_str: Vec<String> = first
        .loc
        .iter()
        .map(String::as_str)
        .map(str::to_string)
        .collect();
    let limit_val = first
        .msg
        .split("上限 ")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| {
            let key = if first.etype == "too_short" {
                "at least "
            } else {
                "at most "
            };
            first
                .msg
                .split(key)
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse::<i64>().ok())
        });
    let max_len = if first.etype == "too_long" {
        limit_val
    } else {
        None
    };
    let min_len = if first.etype == "too_short" {
        limit_val
    } else {
        None
    };
    let detail = validation_detail(&first.etype, &loc_str, &first.msg, max_len, min_len);
    let detail = if matches!(
        first.etype.as_str(),
        "greater_than_equal" | "less_than_equal" | "float_type" | "bool_type"
    ) {
        first.msg.clone()
    } else {
        detail
    };
    let arr: Vec<Value> = errors
        .into_iter()
        .map(|e| {
            json!({
                "loc": e.loc,
                "type": e.etype,
                "msg": e.msg,
            })
        })
        .collect();
    validation_error_response(&detail, arr)
}

pub fn missing_err(part: &str, name: &str) -> FieldError {
    FieldError::new(
        vec![part.to_string(), name.to_string()],
        "missing",
        "Field required",
    )
}

pub async fn read_body_json(
    req: axum::extract::Request,
    allow_empty: bool,
) -> Result<Map<String, Value>, Response> {
    let bytes = to_bytes(req.into_body(), 32 * 1024 * 1024)
        .await
        .map_err(|e| {
            validation_response(vec![FieldError::new(
                vec!["body".to_string()],
                "value_error",
                &format!("读取请求体失败：{e}"),
            )])
        })?;
    parse_json_map(&bytes, allow_empty)
}

pub fn parse_json_map(bytes: &Bytes, allow_empty: bool) -> Result<Map<String, Value>, Response> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        if allow_empty {
            return Ok(Map::new());
        }
        return Err(validation_response(vec![FieldError::new(
            vec!["body".to_string()],
            "missing",
            "Field required",
        )]));
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(validation_response(vec![FieldError::new(
            vec!["body".to_string()],
            "dict_type",
            "Input should be a valid dictionary or object",
        )])),
        Err(e) => Err(validation_error_response(
            "请求 JSON 格式不正确",
            vec![json!({"loc":["body"], "type":"json_invalid", "msg": e.to_string()})],
        )),
    }
}

pub fn str_field(
    obj: &Map<String, Value>,
    names: &[&str],
    default: Option<&str>,
    nullable: bool,
) -> Result<Option<String>, FieldError> {
    for name in names {
        if let Some(v) = obj.get(*name) {
            if v.is_null() {
                if nullable {
                    return Ok(None);
                }
                return Err(FieldError::new(
                    vec!["body".to_string(), (*name).to_string()],
                    "string_type",
                    "Input should be a valid string",
                ));
            }
            return v.as_str().map(|s| Some(s.to_string())).ok_or_else(|| {
                FieldError::new(
                    vec!["body".to_string(), (*name).to_string()],
                    "string_type",
                    "Input should be a valid string",
                )
            });
        }
    }
    Ok(default.map(str::to_string))
}

pub fn bool_field(
    obj: &Map<String, Value>,
    names: &[&str],
    default: bool,
) -> Result<bool, FieldError> {
    for name in names {
        if let Some(v) = obj.get(*name) {
            if v.is_null() {
                return Err(FieldError::new(
                    vec!["body".to_string(), (*name).to_string()],
                    "bool_type",
                    "Input should be a valid boolean",
                ));
            }
            if matches!(v, Value::Bool(_) | Value::Number(_) | Value::String(_)) {
                return Ok(parse_python_bool(v));
            }
            return Err(FieldError::new(
                vec!["body".to_string(), (*name).to_string()],
                "bool_type",
                "Input should be a valid boolean",
            ));
        }
    }
    Ok(default)
}

pub fn string_list_field(
    obj: &Map<String, Value>,
    name: &str,
    default_empty: bool,
    min: Option<usize>,
    max: Option<usize>,
) -> Result<Vec<String>, Vec<FieldError>> {
    let Some(v) = obj.get(name) else {
        if default_empty {
            return Ok(Vec::new());
        }
        return Err(vec![missing_err("body", name)]);
    };
    if v.is_null() {
        return Err(vec![FieldError::new(
            vec!["body".to_string(), name.to_string()],
            "list_type",
            "Input should be a valid list",
        )]);
    }
    let Some(arr) = v.as_array() else {
        return Err(vec![FieldError::new(
            vec!["body".to_string(), name.to_string()],
            "list_type",
            "Input should be a valid list",
        )]);
    };
    let mut errors = Vec::new();
    if let Some(m) = min
        && arr.len() < m
    {
        let unit = if m == 1 { "item" } else { "items" };
        errors.push(FieldError::new(
            vec!["body".to_string(), name.to_string()],
            "too_short",
            &format!(
                "List should have at least {m} {unit} after validation, not {}",
                arr.len()
            ),
        ));
    }
    if let Some(m) = max
        && arr.len() > m
    {
        let unit = if m == 1 { "item" } else { "items" };
        errors.push(FieldError::new(
            vec!["body".to_string(), name.to_string()],
            "too_long",
            &format!(
                "List should have at most {m} {unit} after validation, not {}",
                arr.len()
            ),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        if let Some(s) = item.as_str() {
            out.push(s.to_string());
        } else {
            errors.push(FieldError::new(
                vec!["body".to_string(), name.to_string(), i.to_string()],
                "string_type",
                "Input should be a valid string",
            ));
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

pub fn query_i64(
    q: &QueryMap,
    name: &str,
    default: i64,
    min: Option<i64>,
    max: Option<i64>,
) -> Result<i64, Response> {
    let Some(raw) = q.get(name) else {
        return Ok(default);
    };
    let val = raw.trim().parse::<i64>().map_err(|_| {
        validation_response(vec![FieldError::new(
            vec!["query".to_string(), name.to_string()],
            "int_type",
            "Input should be a valid integer",
        )])
    })?;
    if let Some(m) = min
        && val < m
    {
        return Err(validation_response(vec![FieldError::new(
            vec!["query".to_string(), name.to_string()],
            "greater_than_equal",
            &format!("{name} 必须大于等于 {m}"),
        )]));
    }
    if let Some(m) = max
        && val > m
    {
        return Err(validation_response(vec![FieldError::new(
            vec!["query".to_string(), name.to_string()],
            "less_than_equal",
            &format!("{name} 必须小于等于 {m}"),
        )]));
    }
    Ok(val)
}

pub fn required_query_str(q: &QueryMap, name: &str) -> Result<String, Response> {
    q.get(name).map(str::to_string).ok_or_else(|| {
        validation_response(vec![FieldError::new(
            vec!["query".to_string(), name.to_string()],
            "missing",
            "Field required",
        )])
    })
}

pub fn float_field(obj: &Map<String, Value>, name: &str, default: f64) -> Result<f64, FieldError> {
    match obj.get(name) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(if *b { 1.0 } else { 0.0 }),
        Some(v) => parse_f64(v).ok_or_else(|| {
            FieldError::new(
                vec!["body".to_string(), name.to_string()],
                "float_type",
                &format!("{name} 参数类型不正确，应为数字"),
            )
        }),
    }
}

pub fn one_field_err(err: FieldError) -> Response {
    validation_response(vec![err])
}
