use bytes::Bytes;
use serde::Serialize;
use serde_json::Value;

pub const SSE_PING_FRAME: &[u8] = b": ping\n\n";

/// Compact JSON SSE frame `data: {...}\n\n` (clients parse JSON identically to Python's
/// default `json.dumps(..., ensure_ascii=False)` spacing).
pub fn sse_data_json(value: &Value) -> Bytes {
    sse_json_bytes(value)
}

pub fn sse_json_bytes<T: Serialize>(value: &T) -> Bytes {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(b"data: ");
    match serde_json::to_vec(value) {
        Ok(b) => out.extend_from_slice(&b),
        Err(_) => out.extend_from_slice(b"null"),
    }
    out.extend_from_slice(b"\n\n");
    Bytes::from(out)
}

pub fn sse_ping() -> Bytes {
    Bytes::from_static(SSE_PING_FRAME)
}

pub fn sse_headers() -> [(http::HeaderName, &'static str); 4] {
    [
        (
            http::header::CONTENT_TYPE,
            "text/event-stream; charset=utf-8",
        ),
        (http::header::CACHE_CONTROL, "no-cache"),
        (
            http::header::HeaderName::from_static("x-accel-buffering"),
            "no",
        ),
        (http::header::CONNECTION, "keep-alive"),
    ]
}
