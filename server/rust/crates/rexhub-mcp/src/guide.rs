//! `GET /api/mcp/guide` and combined MCP router.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::transport::{McpTransportState, transport_router};

pub type BoxSessionFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Returns true when request headers carry a valid RexHub session or API key.
pub type SessionVerifier = Arc<dyn Fn(HeaderMap) -> BoxSessionFuture<bool> + Send + Sync>;

fn guide_payload() -> &'static Value {
    static PAYLOAD: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    PAYLOAD.get_or_init(|| {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contract/mcp_guide_response.json"
        )))
        .expect("embedded mcp_guide_response.json is valid")
    })
}

async fn handle_guide(State(verifier): State<SessionVerifier>, headers: HeaderMap) -> Response {
    if !(verifier)(headers).await {
        return (StatusCode::UNAUTHORIZED, Json(json!({"detail": "未登录"}))).into_response();
    }
    Json(guide_payload().clone()).into_response()
}

pub fn guide_router(verify_session: SessionVerifier) -> Router {
    Router::new()
        .route("/api/mcp/guide", get(handle_guide))
        .with_state(verify_session)
}

/// Combined MCP router: `/api/mcp/guide` plus `/api/mcp` Streamable HTTP.
pub fn mcp_router(state: Arc<McpTransportState>, verify_session: SessionVerifier) -> Router {
    transport_router(state).merge(guide_router(verify_session))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    #[tokio::test]
    async fn guide_matches_snapshot_and_requires_auth() {
        let verifier: SessionVerifier = Arc::new(|headers| {
            Box::pin(async move {
                headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v == "Bearer test-admin-token")
                    .unwrap_or(false)
            })
        });
        let r = guide_router(verifier);
        let resp = r
            .clone()
            .oneshot(
                axum::http::Request::get("/api/mcp/guide")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"detail": "未登录"})
        );

        let resp = r
            .oneshot(
                axum::http::Request::get("/api/mcp/guide")
                    .header("authorization", "Bearer test-admin-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let got: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(&got, guide_payload());
        assert_eq!(got["data"]["tools"].as_array().unwrap().len(), 23);
    }
}
