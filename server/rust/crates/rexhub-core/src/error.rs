use axum::Json;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde_json::{Value, json};

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub detail: Value,
    pub headers: Vec<(String, String)>,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: Value::String(detail.into()),
            headers: Vec::new(),
        }
    }

    pub fn json(status: StatusCode, detail: Value) -> Self {
        Self {
            status,
            detail,
            headers: Vec::new(),
        }
    }

    pub fn with_header(mut self, key: &str, value: &str) -> Self {
        self.headers.push((key.to_string(), value.to_string()));
        self
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, detail)
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, detail)
    }

    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, detail)
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, detail)
    }

    pub fn bad_gateway(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, detail)
    }

    pub fn service_unavailable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, detail)
    }

    pub fn too_many_requests(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, detail)
    }

    /// 502 Bad Gateway for upstream reqwest failures. Strips URL query string so
    /// secrets / tokens in query parameters never leak into error responses or logs.
    pub fn upstream(error: &reqwest::Error) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            format!("上游请求失败: {}", sanitize_reqwest_error(error)),
        )
    }

    pub fn detail_str(&self) -> Option<&str> {
        self.detail.as_str()
    }
}

pub fn sanitize_reqwest_error(err: &reqwest::Error) -> String {
    let raw = err.to_string();
    if let Some(u) = err.url() {
        let mut clean = u.clone();
        clean.set_query(None);
        clean.set_fragment(None);
        let _ = clean.set_password(None);
        return raw.replace(u.as_str(), clean.as_str());
    }
    raw
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.detail {
            Value::String(s) => write!(f, "HTTP {}: {}", self.status.as_u16(), s),
            other => write!(f, "HTTP {}: {}", self.status.as_u16(), other),
        }
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut resp = (self.status, Json(json!({ "detail": self.detail }))).into_response();
        for (k, v) in &self.headers {
            if let (Ok(name), Ok(val)) = (
                http::header::HeaderName::from_bytes(k.as_bytes()),
                http::header::HeaderValue::from_str(v),
            ) {
                resp.headers_mut().append(name, val);
            }
        }
        resp
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        tracing::warn!(error = %err, "sqlite/sqlx error");
        // Never leak SQL text, parameters, paths or credentials to clients.
        let detail = match &err {
            sqlx::Error::RowNotFound => "记录不存在",
            _ => "数据库操作失败，请稍后重试",
        };
        ApiError::internal(detail)
    }
}

impl From<reqwest::Error> for ApiError {
    fn from(err: reqwest::Error) -> Self {
        Self::upstream(&err)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        tracing::warn!(error = %err, "internal anyhow error");
        ApiError::internal("内部服务错误")
    }
}
