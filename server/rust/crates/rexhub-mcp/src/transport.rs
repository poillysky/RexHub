//! Streamable HTTP JSON-RPC transport compatible with Python `mcp` SDK server.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use dashmap::DashMap;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub type AuthVerifier = Arc<dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync>;

/// Business tool executor implemented by `tools.rs`.
pub trait McpToolHandler: Send + Sync {
    fn call<'a>(&'a self, name: &'a str, arguments: Value) -> BoxFuture<'a, Result<Value, String>>;
}

#[derive(Clone)]
pub struct McpTransportConfig {
    pub server_name: String,
    pub server_title: String,
    pub server_version: String,
    pub server_description: String,
    pub instructions: String,
    pub supported_protocol_versions: Vec<String>,
}

impl Default for McpTransportConfig {
    fn default() -> Self {
        Self {
            server_name: "rexhub".into(),
            server_title: "RexHub 资源检索".into(),
            server_version: "1.0.0".into(),
            server_description: "RexHub 多源资源搜索（只读）：色花堂 / Bitmagnet / CloudSaver / AVDB".into(),
            instructions: "RexHub 资源检索 MCP（只读）。工具按需加载：仅在用户明确要搜索/查找资源时加载所需工具，平时不要加载。\n首选 search_scope：movie（Bitmagnet+CloudSaver+P2P Search）/ maker（AVDB+Bitmagnet+色花堂+P2P Search）；细节按需用 sehuatang_*/bitmagnet_*/cloudsaver_*/media_*/av_*/web_search。\n按演员/片商/类型/年份等结构化筛选：av_search 取 ID → av_tags / av_browse / av_maker_works / av_actor_works / av_entity / av_list_detail；榜单与最新用 av_rank / av_latest；影视按类型发现用 media_discover；色花堂板块清单用 sehuatang_boards。\n本服务不能写入 115；写入用 115master MCP。不要编造链接/大小，ok:false 时如实转述 error。".into(),
            supported_protocol_versions: vec![
                "2025-11-25".into(),
                "2025-06-18".into(),
                "2025-03-26".into(),
                "2024-11-05".into(),
            ],
        }
    }
}

/// Upper bound for the in-memory MCP session table. Sessions are only removed by an explicit
/// `DELETE /api/mcp`; clients that drop without DELETE would otherwise grow the map forever.
const MAX_MCP_SESSIONS: usize = 256;

struct SessionState {
    sse_tx: tokio::sync::broadcast::Sender<String>,
    active_get_stream: AtomicBool,
}

pub struct McpTransportState {
    pub config: McpTransportConfig,
    pub tools: Arc<Vec<Value>>,
    pub handler: Arc<dyn McpToolHandler>,
    pub verify_bearer: AuthVerifier,
    pub static_token: std::sync::RwLock<Option<String>>,
    sessions: DashMap<String, SessionState>,
}

impl McpTransportState {
    pub fn new(
        config: McpTransportConfig,
        tools: Vec<Value>,
        handler: Arc<dyn McpToolHandler>,
        verify_bearer: AuthVerifier,
        static_token: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            tools: Arc::new(tools),
            handler,
            verify_bearer,
            static_token: std::sync::RwLock::new(static_token),
            sessions: DashMap::new(),
        })
    }

    /// Broadcast a server notification to an open GET SSE stream of a session.
    pub fn notify_session(&self, session_id: &str, message: &Value) {
        if let Some(entry) = self.sessions.get(session_id)
            && let Ok(text) = serde_json::to_string(message)
        {
            let _ = entry.sse_tx.send(text);
        }
    }
}

pub fn transport_router(state: Arc<McpTransportState>) -> Router {
    Router::new()
        .route(
            "/api/mcp",
            post(handle_post).get(handle_get).delete(handle_delete),
        )
        .route(
            "/api/mcp/",
            post(handle_post).get(handle_get).delete(handle_delete),
        )
        .with_state(state)
}

fn json_response(
    status: StatusCode,
    body: Option<Value>,
    session_id: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Response {
    let bytes = match body {
        Some(v) => serde_json::to_vec(&v).unwrap_or_else(|_| b"{}".to_vec()),
        None => Vec::new(),
    };
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    if let Some(sid) = session_id
        && let Ok(hv) = header::HeaderValue::from_str(sid)
    {
        h.insert("mcp-session-id", hv);
    }
    for (k, v) in extra_headers {
        if let (Ok(kk), Ok(vv)) = (
            header::HeaderName::from_bytes(k.as_bytes()),
            header::HeaderValue::from_str(v),
        ) {
            h.insert(kk, vv);
        }
    }
    resp
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}

fn unauthorized_response() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        Some(
            json!({"detail": "MCP 未授权：需要 Authorization: Bearer <REXHUB_MCP_TOKEN 或有效的 RexHub 会话 token>"}),
        ),
        None,
        &[("www-authenticate", "Bearer")],
    )
}

async fn authorized(state: &McpTransportState, headers: &HeaderMap) -> bool {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            let (scheme, rest) = s.split_once(' ')?;
            if scheme.eq_ignore_ascii_case("bearer") {
                let t = rest.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            } else {
                None
            }
        })
    else {
        return false;
    };

    let static_tok = state.static_token.read().ok().and_then(|g| g.clone());
    if let Some(expected) = static_tok.filter(|s| !s.is_empty())
        && bool::from(expected.as_bytes().ct_eq(token.as_bytes()))
    {
        return true;
    }
    (state.verify_bearer)(token).await
}

fn session_from(headers: &HeaderMap) -> Option<String> {
    headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn validate_session(state: &McpTransportState, headers: &HeaderMap) -> Result<String, Response> {
    let Some(sid) = session_from(headers) else {
        return Err(json_response(
            StatusCode::BAD_REQUEST,
            Some(rpc_error(
                Value::Null,
                -32600,
                "Bad Request: Missing session ID",
            )),
            None,
            &[],
        ));
    };
    if !state.sessions.contains_key(&sid) {
        return Err(json_response(
            StatusCode::NOT_FOUND,
            Some(rpc_error(Value::Null, -32600, "Session not found")),
            None,
            &[],
        ));
    }
    Ok(sid)
}

struct RpcReply {
    status: StatusCode,
    body: Option<Value>,
    session_id: Option<String>,
}

impl RpcReply {
    fn ok(body: Value) -> Self {
        Self {
            status: StatusCode::OK,
            body: Some(body),
            session_id: None,
        }
    }
    fn error(status: StatusCode, body: Value) -> Self {
        Self {
            status,
            body: Some(body),
            session_id: None,
        }
    }
}

async fn handle_post(
    State(state): State<Arc<McpTransportState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers).await {
        return unauthorized_response();
    }
    let value: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                Some(rpc_error(Value::Null, -32700, "Parse error")),
                None,
                &[],
            );
        }
    };

    if let Value::Array(items) = value {
        if items.is_empty() {
            return json_response(
                StatusCode::BAD_REQUEST,
                Some(rpc_error(Value::Null, -32600, "Invalid Request")),
                None,
                &[],
            );
        }
        let mut out = Vec::new();
        for item in items {
            if let Some(r) = process_single(&state, &headers, &item).await {
                if r.status != StatusCode::OK {
                    return json_response(
                        r.status,
                        r.body,
                        r.session_id
                            .as_deref()
                            .or(session_from(&headers).as_deref()),
                        &[],
                    );
                }
                if let Some(b) = r.body {
                    out.push(b);
                }
            }
        }
        let sid = session_from(&headers);
        if out.is_empty() {
            return json_response(StatusCode::ACCEPTED, None, sid.as_deref(), &[]);
        }
        return json_response(StatusCode::OK, Some(Value::Array(out)), sid.as_deref(), &[]);
    }

    match process_single(&state, &headers, &value).await {
        None => {
            let sid = session_from(&headers);
            json_response(StatusCode::ACCEPTED, None, sid.as_deref(), &[])
        }
        Some(reply) => {
            let sid = reply.session_id.or_else(|| session_from(&headers));
            json_response(reply.status, reply.body, sid.as_deref(), &[])
        }
    }
}

async fn process_single(
    state: &McpTransportState,
    headers: &HeaderMap,
    req: &Value,
) -> Option<RpcReply> {
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let has_id = req.get("id").map(|v| !v.is_null()).unwrap_or(false);
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let is_notification = !has_id;

    if method == "initialize" {
        let sid = uuid::Uuid::new_v4().simple().to_string();
        let req_proto = req
            .get("params")
            .and_then(|p| p.get("protocolVersion"))
            .and_then(|p| p.as_str())
            .unwrap_or("2025-03-26");
        let proto = if state
            .config
            .supported_protocol_versions
            .iter()
            .any(|v| v == req_proto)
        {
            req_proto.to_string()
        } else {
            "2025-03-26".to_string()
        };
        let (tx, _rx) = tokio::sync::broadcast::channel::<String>(64);
        state.sessions.insert(
            sid.clone(),
            SessionState {
                sse_tx: tx,
                active_get_stream: AtomicBool::new(false),
            },
        );
        if state.sessions.len() > MAX_MCP_SESSIONS {
            let excess = state.sessions.len() - MAX_MCP_SESSIONS;
            let victims: Vec<String> = state
                .sessions
                .iter()
                .filter(|e| e.key() != &sid)
                .take(excess)
                .map(|e| e.key().clone())
                .collect();
            for victim in victims {
                state.sessions.remove(&victim);
            }
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": proto,
                "capabilities": {
                    "prompts": {"listChanged": false},
                    "resources": {"listChanged": false, "subscribe": false},
                    "tools": {"listChanged": false}
                },
                "serverInfo": {
                    "name": state.config.server_name,
                    "title": state.config.server_title,
                    "version": state.config.server_version,
                    "description": state.config.server_description
                },
                "instructions": state.config.instructions
            }
        });
        return Some(RpcReply {
            status: StatusCode::OK,
            body: Some(body),
            session_id: Some(sid),
        });
    }

    let Some(sid) = session_from(headers) else {
        if is_notification {
            return None;
        }
        return Some(RpcReply::error(
            StatusCode::BAD_REQUEST,
            rpc_error(Value::Null, -32600, "Bad Request: Missing session ID"),
        ));
    };
    if !state.sessions.contains_key(&sid) {
        if is_notification {
            return None;
        }
        return Some(RpcReply::error(
            StatusCode::NOT_FOUND,
            rpc_error(Value::Null, -32600, "Session not found"),
        ));
    }

    if method.starts_with("notifications/") || is_notification {
        return None;
    }
    let reply = match method {
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": &*state.tools}
        }),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let name = params
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = match state.handler.call(&name, args).await {
                Ok(val) => {
                    let text = serde_json::to_string(&val).unwrap_or_else(|_| "{}".into());
                    let mut r = json!({
                        "content": [{"type": "text", "text": text}],
                        "isError": false
                    });
                    if val.is_object() {
                        r["structuredContent"] = val;
                    }
                    r
                }
                Err(err) => json!({
                    "content": [{"type": "text", "text": format!("Error executing tool {}: {}", name, err)}],
                    "isError": true
                }),
            };
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        }
        _ => rpc_error(id, -32601, "Method not found"),
    };
    Some(RpcReply::ok(reply))
}

struct GetStreamGuard {
    state: Arc<McpTransportState>,
    sid: String,
}

impl Drop for GetStreamGuard {
    fn drop(&mut self) {
        if let Some(entry) = self.state.sessions.get(&self.sid) {
            entry.active_get_stream.store(false, Ordering::SeqCst);
        }
    }
}

async fn handle_get(State(state): State<Arc<McpTransportState>>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers).await {
        return unauthorized_response();
    }
    let accepts_sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .any(|part| part.trim().starts_with("text/event-stream"))
        })
        .unwrap_or(false);
    if !accepts_sse {
        return json_response(
            StatusCode::NOT_ACCEPTABLE,
            Some(rpc_error(
                Value::Null,
                -32600,
                "Not Acceptable: Client must accept text/event-stream",
            )),
            None,
            &[],
        );
    }
    let sid = match validate_session(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let rx = {
        let Some(entry) = state.sessions.get(&sid) else {
            return json_response(
                StatusCode::NOT_FOUND,
                Some(rpc_error(Value::Null, -32600, "Session not found")),
                None,
                &[],
            );
        };
        if entry.active_get_stream.swap(true, Ordering::SeqCst) {
            return json_response(
                StatusCode::CONFLICT,
                Some(rpc_error(
                    Value::Null,
                    -32600,
                    "Conflict: Only one SSE stream is allowed per session",
                )),
                Some(&sid),
                &[],
            );
        }
        entry.sse_tx.subscribe()
    };
    let mut rx = rx;
    let guard = GetStreamGuard {
        state: state.clone(),
        sid: sid.clone(),
    };

    let stream = async_stream::stream! {
        let _guard = guard;
        yield Ok::<Bytes, Infallible>(Bytes::from_static(b": ping\n\n"));
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.tick().await;
        loop {
            tokio::select! {
                msg = rx.recv() => {
                    match msg {
                        Ok(payload) => {
                            let frame = format!("event: message\ndata: {}\n\n", payload);
                            yield Ok::<Bytes, Infallible>(Bytes::from(frame));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = interval.tick() => {
                    yield Ok::<Bytes, Infallible>(Bytes::from_static(b": ping\n\n"));
                }
            }
        }
    };

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    h.insert("connection", header::HeaderValue::from_static("keep-alive"));
    if let Ok(hv) = header::HeaderValue::from_str(&sid) {
        h.insert("mcp-session-id", hv);
    }
    resp
}

async fn handle_delete(
    State(state): State<Arc<McpTransportState>>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&state, &headers).await {
        return unauthorized_response();
    }
    match validate_session(&state, &headers) {
        Ok(sid) => {
            state.sessions.remove(&sid);
            json_response(StatusCode::OK, None, Some(&sid), &[])
        }
        Err(resp) => resp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use tower::ServiceExt;

    struct MockTools;

    impl McpToolHandler for MockTools {
        fn call<'a>(&'a self, name: &'a str, args: Value) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(async move {
                if name == "sehuatang_search" {
                    let kw = args.get("keyword").and_then(|v| v.as_str()).unwrap_or("");
                    if kw.trim().chars().count() < 2 {
                        return Err("关键词至少 2 个字符".to_string());
                    }
                }
                Ok(
                    json!({"ok": true, "tool": name, "keyword": args.get("keyword").cloned().unwrap_or(Value::Null)}),
                )
            })
        }
    }

    fn test_router() -> Router {
        let tools: Vec<Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contract/mcp_tools.json"
        )))
        .unwrap();
        let verifier: AuthVerifier = Arc::new(|token| {
            Box::pin(async move { token == "test-admin-token" || token.starts_with("rxh_") })
        });
        let state = McpTransportState::new(
            McpTransportConfig::default(),
            tools,
            Arc::new(MockTools),
            verifier,
            Some("static-mcp-secret".to_string()),
        );
        transport_router(state)
    }

    async fn send(
        router: &Router,
        method: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let mut b = Request::builder().method(method).uri("/api/mcp");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = if let Some(v) = body {
            b.header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap()))
                .unwrap()
        } else {
            b.body(Body::empty()).unwrap()
        };
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap();
        (status, headers, bytes)
    }

    #[tokio::test]
    async fn matches_python_wire_vectors() {
        let vectors: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contract/mcp_wire_vectors.json"
        )))
        .unwrap();
        let r = test_router();
        let accept = [("accept", "application/json, text/event-stream")];

        let (st, hdr, body) = send(&r, "POST", &accept, Some(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"probe","version":"1"}}}))).await;
        assert_eq!(st.as_u16(), 401);
        assert_eq!(hdr.get("www-authenticate").unwrap(), "Bearer");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            vectors["initialize_no_auth"]["body_json"]
        );

        let auth = [
            ("authorization", "Bearer test-admin-token"),
            ("accept", "application/json, text/event-stream"),
        ];
        let (st, hdr, body) = send(&r, "POST", &auth, Some(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"probe","version":"1"}}}))).await;
        assert_eq!(st.as_u16(), 200);
        let sid = hdr
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(sid.len(), 32);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            vectors["initialize_ok"]["body_json"]
        );

        let sess = [
            ("authorization", "Bearer test-admin-token"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-session-id", sid.as_str()),
        ];
        let (st, _, body) = send(
            &r,
            "POST",
            &sess,
            Some(json!({"jsonrpc":"2.0","method":"notifications/initialized"})),
        )
        .await;
        assert_eq!(st.as_u16(), 202);
        assert!(body.is_empty());

        let (st, _, body) = send(&r, "POST", &sess, Some(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"sehuatang_search","arguments":{"keyword":"  "}}}))).await;
        assert_eq!(st.as_u16(), 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            vectors["call_empty_keyword_error"]["body_json"]
        );

        let bad_sess = [
            ("authorization", "Bearer test-admin-token"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-session-id", "nonexistent-session-id"),
        ];
        let (st, _, body) = send(
            &r,
            "POST",
            &bad_sess,
            Some(json!({"jsonrpc":"2.0","id":1,"method":"ping"})),
        )
        .await;
        assert_eq!(st.as_u16(), 404);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            vectors["post_unknown_session"]["body_json"]
        );

        let (st, _, _) = send(&r, "DELETE", &sess, None).await;
        assert_eq!(st.as_u16(), 200);
        let (st, _, body) = send(
            &r,
            "POST",
            &sess,
            Some(json!({"jsonrpc":"2.0","id":5,"method":"ping"})),
        )
        .await;
        assert_eq!(st.as_u16(), 404);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            vectors["post_after_delete"]["body_json"]
        );

        // Static token works too
        let static_auth = [
            ("authorization", "Bearer static-mcp-secret"),
            ("accept", "application/json, text/event-stream"),
        ];
        let (st, _, _) = send(&r, "POST", &static_auth, Some(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))).await;
        assert_eq!(st.as_u16(), 200);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn official_python_mcp_client_e2e() {
        let r = test_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            axum::serve(listener, r).await.unwrap();
        });

        let py =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../api/.venv/bin/python");
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/mcp_e2e.py");
        assert!(py.exists(), "python venv not found at {}", py.display());
        let output = tokio::time::timeout(
            Duration::from_secs(45),
            tokio::process::Command::new(&py)
                .arg(&script)
                .arg("--url")
                .arg(format!("http://{}", addr))
                .arg("--bearer")
                .arg("test-admin-token")
                .arg("--success-tool")
                .arg("search_scope")
                .arg("--success-args")
                .arg(r#"{"keyword":"ABCD-123"}"#)
                .output(),
        )
        .await
        .expect("mcp_e2e timed out")
        .expect("failed to spawn python");

        srv.abort();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn session_table_is_bounded() {
        let r = test_router();
        let auth = [
            ("authorization", "Bearer test-admin-token"),
            ("accept", "application/json, text/event-stream"),
        ];
        let mut sids: Vec<String> = Vec::new();
        for i in 0..(MAX_MCP_SESSIONS + 4) {
            let (st, hdr, _) = send(
                &r,
                "POST",
                &auth,
                Some(json!({"jsonrpc":"2.0","id":i,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})),
            )
            .await;
            assert_eq!(st.as_u16(), 200);
            sids.push(
                hdr.get("mcp-session-id")
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string(),
            );
        }
        // 超出上限后旧会话被淘汰，表内只剩 MAX_MCP_SESSIONS 个可用的 session。
        let mut live = 0;
        for sid in &sids {
            let hdrs = [
                ("authorization", "Bearer test-admin-token"),
                ("accept", "application/json, text/event-stream"),
                ("mcp-session-id", sid.as_str()),
            ];
            let (st, _, _) = send(
                &r,
                "POST",
                &hdrs,
                Some(json!({"jsonrpc":"2.0","id":1,"method":"ping"})),
            )
            .await;
            if st.as_u16() == 200 {
                live += 1;
            }
        }
        assert_eq!(live, MAX_MCP_SESSIONS);
    }
}
