use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub fn envelope(data: Value) -> Value {
    json!({ "data": data, "message": "ok", "status": 200 })
}

pub fn envelope_parts(data: Value, message: &str, status: u16) -> Value {
    json!({ "data": data, "message": message, "status": status })
}

pub fn envelope_response(data: Value) -> Response {
    Json(envelope(data)).into_response()
}

pub fn raw_json_response(value: Value) -> Response {
    Json(value).into_response()
}

pub fn json_response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

#[derive(Debug, Clone)]
pub struct ApiJsonRejection {
    pub status: StatusCode,
    pub body: Value,
}

impl IntoResponse for ApiJsonRejection {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

impl ApiJsonRejection {
    pub fn validation(detail: &str, errors: Vec<Value>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            body: json!({ "detail": detail, "errors": errors }),
        }
    }

    pub fn into_api_error(self) -> crate::error::ApiError {
        let detail = self
            .body
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| self.body.to_string());
        crate::error::ApiError::new(self.status, detail)
    }
}

/// Build a FastAPI-compatible 422 JSON response with top-level `detail` and `errors` keys.
/// Handlers returning `Response` (or `Result<Response, ApiError>`) can return this directly.
pub fn validation_error_response(detail: &str, errors: Vec<Value>) -> Response {
    ApiJsonRejection::validation(detail, errors).into_response()
}

/// Python `main.py` `_validation_message` logic. `loc` may include `"body"` which is
/// filtered out when composing `field` (`field` defaults to `"参数"`).
pub fn validation_detail(
    etype: &str,
    loc: &[String],
    msg: &str,
    max_len: Option<i64>,
    min_len: Option<i64>,
) -> String {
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

    if etype == "too_long" && max_len.is_some() {
        let limit = max_len.unwrap_or_default();
        if field == "urls" {
            return format!("单批链接过多（上限 {limit} 条），请分批提交");
        }
        return format!("{field} 过长（上限 {limit}）");
    }
    if etype == "too_short" && min_len.is_some() {
        let limit = min_len.unwrap_or_default();
        if field == "urls" {
            return "请至少提供 1 条可转存链接".to_string();
        }
        return format!("{field} 过短（至少 {limit}）");
    }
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
    if msg.trim().is_empty() {
        "请求参数不合法".to_string()
    } else {
        msg.to_string()
    }
}

fn strip_location_suffix(msg: &str) -> String {
    if let Some(idx) = msg.rfind(" at line ") {
        msg[..idx].to_string()
    } else {
        msg.to_string()
    }
}

fn extract_quoted_after(msg: &str, prefix: &str) -> Option<String> {
    let rest = msg.strip_prefix(prefix)?;
    let rest = rest.strip_prefix('`')?;
    let end = rest.find('`')?;
    Some(rest[..end].to_string())
}

/// Map a `serde_json::Error` from body deserialization into Python-style 422 payload.
pub fn serde_error_to_rejection(err: &serde_json::Error) -> ApiJsonRejection {
    let raw_full = err.to_string();
    let msg = strip_location_suffix(&raw_full);

    if err.is_syntax() || err.is_eof() {
        return ApiJsonRejection::validation(
            "请求 JSON 格式不正确",
            vec![json!({
                "loc": ["body"],
                "type": "json_invalid",
                "msg": msg,
            })],
        );
    }

    if let Some(field) = extract_quoted_after(&msg, "missing field ") {
        let loc = vec!["body".to_string(), field];
        let detail = validation_detail("missing", &loc, "", None, None);
        return ApiJsonRejection::validation(
            &detail,
            vec![json!({
                "loc": loc,
                "type": "missing",
                "msg": "Field required",
            })],
        );
    }

    if msg.starts_with("invalid type:") {
        let etype = if msg.contains("expected a string") {
            "string_type"
        } else if msg.contains("expected i")
            || msg.contains("expected u")
            || msg.contains("expected integer")
        {
            "int_type"
        } else if msg.contains("expected f32") || msg.contains("expected f64") {
            "float_type"
        } else if msg.contains("expected a boolean") {
            "bool_type"
        } else if msg.contains("expected a sequence") {
            "list_type"
        } else if msg.contains("expected a map") || msg.contains("expected a struct") {
            "dict_type"
        } else {
            "type_error"
        };
        let loc = vec!["body".to_string()];
        let detail = validation_detail(etype, &loc, &msg, None, None);
        return ApiJsonRejection::validation(
            &detail,
            vec![json!({
                "loc": loc,
                "type": etype,
                "msg": msg,
            })],
        );
    }

    if msg.starts_with("invalid value:") {
        return ApiJsonRejection::validation(
            &msg,
            vec![json!({
                "loc": ["body"],
                "type": "value_error",
                "msg": msg,
            })],
        );
    }

    ApiJsonRejection::validation(
        "请求参数不合法",
        vec![json!({
            "loc": ["body"],
            "type": "value_error",
            "msg": msg,
        })],
    )
}

#[derive(Debug, Clone)]
pub struct ApiJson<T>(pub T);

impl<T> std::ops::Deref for ApiJson<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> std::ops::DerefMut for ApiJson<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> From<T> for ApiJson<T> {
    fn from(v: T) -> Self {
        Self(v)
    }
}

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiJsonRejection;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| ApiJsonRejection {
                status: StatusCode::BAD_REQUEST,
                body: json!({ "detail": format!("读取请求体失败: {e}") }),
            })?;
        serde_json::from_slice::<T>(&bytes)
            .map(ApiJson)
            .map_err(|e| serde_error_to_rejection(&e))
    }
}
