use std::net::SocketAddr;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rexhub_core::response::json_response;
use rexhub_core::{AppPaths, CoreState};
use serde_json::json;

async fn health(State(state): State<CoreState>) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "service": "rexhub-api",
            "rexhub_version": env!("CARGO_PKG_VERSION"),
            "meta_db": format!("sqlite:{}", state.paths.meta_db.display()),
            "phase": "media-rich-diff",
        }),
    )
}

async fn fallback(uri: Uri) -> Response {
    let path = uri.path();
    if path.len() > 1 && path.ends_with('/') {
        let trimmed = path.trim_end_matches('/');
        let target = match uri.query() {
            Some(q) if !q.is_empty() => format!("{trimmed}?{q}"),
            _ => trimmed.to_string(),
        };
        return axum::response::Response::builder()
            .status(StatusCode::TEMPORARY_REDIRECT)
            .header(header::LOCATION, target)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    json_response(StatusCode::NOT_FOUND, json!({"detail": "Not Found"}))
}

async fn method_not_allowed() -> Response {
    json_response(
        StatusCode::METHOD_NOT_ALLOWED,
        json!({"detail": "Method Not Allowed"}),
    )
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .expect("install SIGINT handler")
            .recv()
            .await;
    };
    let terminate = async {
        let _ = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = AppPaths::from_env();
    let state = CoreState::init_with_paths(paths).await?;
    let health_router: Router = Router::new()
        .route("/health", get(health))
        .with_state(state.clone());
    let app = Router::new()
        .merge(health_router)
        .merge(rexhub_media::router(state))
        .fallback(fallback)
        .method_not_allowed_fallback(method_not_allowed);

    let bind = std::env::var("REXHUB_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_string());
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}
