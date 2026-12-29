//! `rexhub-server` 路由总装与应用装配。

pub mod mcp_backend;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rexhub_core::CoreState;
use rexhub_core::response::json_response;
use rexhub_mcp::guide::SessionVerifier;
use rexhub_mcp::tools::{McpToolService, default_tool_definitions};
use rexhub_mcp::transport::{AuthVerifier, McpTransportConfig, McpTransportState};
use rexhub_media::MediaService;
use rexhub_pan::PanService;
use rexhub_search::SearchService;
use serde_json::json;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

async fn health(State(state): State<CoreState>) -> axum::response::Response {
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "service": "rexhub-api",
            "rexhub_version": env!("CARGO_PKG_VERSION"),
            "meta_db": format!("sqlite:{}", state.paths.meta_db.display()),
            "phase": "search",
        }),
    )
}

async fn fallback(uri: Uri) -> Response {
    let path = uri.path();
    if path.len() > 1 && path.ends_with('/') {
        let trimmed = path.trim_end_matches('/');
        // 拒绝 `//host/` 这类协议相对地址，避免尾斜杠 307 变成开放重定向。
        if trimmed.starts_with("//") {
            return json_response(StatusCode::NOT_FOUND, json!({"detail": "Not Found"}));
        }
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

async fn api_token_scope_guard(
    State(state): State<CoreState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path();
    let safe_method = matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    let public_or_mcp = path == "/api/mcp"
        || path.starts_with("/api/mcp/")
        || matches!(
            path,
            "/health"
                | "/api/auth/login"
                | "/api/auth/register"
                | "/api/auth/logout"
                | "/api/auth/status"
        );
    if !safe_method && !public_or_mcp {
        let token = state.auth.token_from_headers(req.headers());
        if token.starts_with(rexhub_core::auth::API_TOKEN_PREFIX)
            && let Ok(Some(scope)) = state.auth.api_token_scope(&token).await
            && scope != rexhub_core::auth::API_TOKEN_SCOPE_FULL
        {
            return json_response(
                StatusCode::FORBIDDEN,
                json!({"detail": "只读令牌无权执行此操作"}),
            );
        }
    }
    next.run(req).await
}

fn cors_layer() -> CorsLayer {
    let raw = std::env::var("SNS_CORS_ORIGINS").unwrap_or_default();
    let origins: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let allow_origin = if origins.is_empty() || origins.iter().any(|o| o == "*") {
        AllowOrigin::any()
    } else {
        AllowOrigin::list(
            origins
                .iter()
                .filter_map(|s| s.parse::<axum::http::HeaderValue>().ok()),
        )
    };
    CorsLayer::new()
        .allow_origin(allow_origin)
        .allow_methods(Any)
        .allow_headers(Any)
}

/// 构建完整应用 Router（`Router<()>`），供 `main` 与集成测试共用。
pub fn build_app(state: CoreState) -> Router {
    build_app_with_services(state).0
}

/// 构建应用并返回已组装的 `PanService`（供 `main` 在启动后显式开启后台解压 worker）。
pub fn build_app_with_services(state: CoreState) -> (Router, PanService) {
    let search_svc = SearchService::new(state.clone());
    let media_svc = MediaService::new(state.clone());
    let pan_svc = PanService::new(state.clone());
    let tg_svc = rexhub_telegram::TelegramService::new(state.clone());
    if tokio::runtime::Handle::try_current().is_ok() {
        let auto = tg_svc.clone();
        tokio::spawn(async move {
            auto.auto_reconnect().await;
        });
    }

    let backend = Arc::new(mcp_backend::RexhubMcpBackend {
        search: search_svc,
        media: media_svc,
    });
    let tool_service = Arc::new(McpToolService::new(backend));

    let auth_for_bearer = state.auth.clone();
    let verify_bearer: AuthVerifier = Arc::new(move |token: String| {
        let auth = auth_for_bearer.clone();
        Box::pin(async move {
            if token.trim().is_empty() {
                return false;
            }
            matches!(auth.user_from_token(&token).await, Ok(Some(_)))
        })
    });

    let auth_for_session = state.auth.clone();
    let session_verifier: SessionVerifier = Arc::new(move |headers: HeaderMap| {
        let auth = auth_for_session.clone();
        Box::pin(async move {
            let token = auth.token_from_headers(&headers);
            if token.is_empty() {
                return false;
            }
            matches!(auth.user_from_token(&token).await, Ok(Some(_)))
        })
    });

    let mcp_cfg = McpTransportConfig {
        server_version: "1.0.0".to_string(),
        ..Default::default()
    };
    let static_token = std::env::var("REXHUB_MCP_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mcp_state = McpTransportState::new(
        mcp_cfg,
        default_tool_definitions(),
        tool_service,
        verify_bearer,
        static_token,
    );
    let mcp_routes = rexhub_mcp::guide::mcp_router(mcp_state, session_verifier);

    let health_router: Router = Router::new()
        .route("/health", get(health))
        .with_state(state.clone());
    let app = Router::new()
        .merge(health_router)
        .merge(rexhub_auth::router(state.clone()))
        .merge(rexhub_system::router(state.clone()))
        .merge(rexhub_search::router(state.clone()))
        .merge(rexhub_media::router(state.clone()))
        .merge(pan_svc.router())
        .merge(tg_svc.router())
        .merge(mcp_routes)
        .fallback(fallback)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            api_token_scope_guard,
        ))
        .layer(cors_layer());

    (app, pan_svc)
}
