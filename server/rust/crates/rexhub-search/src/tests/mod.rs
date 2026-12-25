use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router as AxumRouter;
use axum::body::Body;
use axum::extract::{RawQuery, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use rexhub_core::CoreState;
use rexhub_core::paths::AppPaths;
use rexhub_core::serde_util::QueryMap;

use crate::{SearchService, bm_client, native_search, prefix_ranges, resource_service, row_format};

mod rich_regress;
mod scope_tests;

pub(super) struct TestCtx {
    pub _dir: tempfile::TempDir,
    pub state: CoreState,
    pub router: AxumRouter,
    pub admin_token: String,
    pub user_token: String,
}

pub(super) async fn make_ctx() -> TestCtx {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut paths = AppPaths::for_test(dir.path());
    paths.maps_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../maps");
    paths.maps_dir = std::fs::canonicalize(&paths.maps_dir).unwrap_or(paths.maps_dir);
    let state = CoreState::init_with_paths(paths).await.expect("init state");
    let admin_token = insert_user_token(&state, "admin1", true).await;
    let user_token = insert_user_token(&state, "user1", false).await;
    let router = crate::router(state.clone());
    TestCtx {
        _dir: dir,
        state,
        router,
        admin_token,
        user_token,
    }
}

pub(super) async fn insert_user_token(state: &CoreState, username: &str, is_admin: bool) -> String {
    let res = sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, ?)")
        .bind(username)
        .bind("hash")
        .bind(if is_admin { 1i64 } else { 0i64 })
        .execute(&state.sqlite)
        .await
        .expect("insert user");
    state
        .auth
        .create_session(res.last_insert_rowid(), 1)
        .await
        .expect("create session")
}

pub(super) async fn http_call(
    router: &AxumRouter,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    let req = if let Some(v) = body {
        b.header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read body");
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

pub(super) struct ServerGuard {
    pub base_url: String,
    pub handle: tokio::task::JoinHandle<()>,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(app: AxumRouter) -> ServerGuard {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ServerGuard {
        base_url: format!("http://{addr}"),
        handle,
    }
}

// ---------------- CloudSaver mock ----------------

#[derive(Default)]
pub(super) struct CsMockState {
    pub login_calls: AtomicUsize,
    pub search_calls: AtomicUsize,
    pub fail_login: AtomicBool,
    pub fail_search: AtomicBool,
    pub last_login_body: Mutex<Value>,
    pub last_auth: Mutex<String>,
    pub custom_search: Mutex<Option<Value>>,
}

pub(super) async fn start_cs_mock() -> (ServerGuard, Arc<CsMockState>) {
    let st = Arc::new(CsMockState::default());
    let st_clone = st.clone();
    let app = AxumRouter::new()
        .route(
            "/api/user/login",
            post({
                let st = st_clone.clone();
                move |Json(body): Json<Value>| {
                    let st = st.clone();
                    async move {
                        st.login_calls.fetch_add(1, Ordering::SeqCst);
                        *st.last_login_body.lock().unwrap() = body;
                        if st.fail_login.load(Ordering::SeqCst) {
                            Json(json!({"success": false, "message": "账号或密码错误"}))
                        } else {
                            Json(json!({"success": true, "data": {"token": "cs-token-abc"}}))
                        }
                    }
                }
            }),
        )
        .route(
            "/api/search",
            get({
                let st = st_clone.clone();
                move |headers: HeaderMap| {
                    let st = st.clone();
                    async move {
                        st.search_calls.fetch_add(1, Ordering::SeqCst);
                        let auth = headers
                            .get("Authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        *st.last_auth.lock().unwrap() = auth;
                        if st.fail_search.load(Ordering::SeqCst) {
                            return (
                                StatusCode::BAD_GATEWAY,
                                Json(json!({"success": false, "message": "上游搜索挂了"})),
                            )
                                .into_response();
                        }
                        if let Some(custom) = st.custom_search.lock().unwrap().clone() {
                            return Json(custom).into_response();
                        }
                        Json(json!({
                            "success": true,
                            "data": [{
                                "channelInfo": {"id": "ch1"},
                                "hasMore": false,
                                "list": [{
                                    "messageId": "m1",
                                    "title": "<b>电影A</b>",
                                    "pubDate": "2025-06-01 10:00:00",
                                    "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/abc?password=1", "password": "1"}]
                                }]
                            }]
                        }))
                        .into_response()
                    }
                }
            }),
        );
    let guard = spawn_server(app).await;
    (guard, st)
}

// ---------------- P2P mock ----------------

#[derive(Default)]
pub(super) struct P2pMockState {
    pub health_calls: AtomicUsize,
    pub search_calls: AtomicUsize,
    pub fail_search: AtomicBool,
    pub health_not_ok: AtomicBool,
    pub delay_ms: AtomicU64,
    pub custom_rows: Mutex<Option<Value>>,
    pub last_key: Mutex<String>,
    pub last_params: Mutex<HashMap<String, String>>,
}

pub(super) async fn start_p2p_mock() -> (ServerGuard, Arc<P2pMockState>) {
    let st = Arc::new(P2pMockState::default());
    let st2 = st.clone();
    let app = AxumRouter::new()
        .route(
            "/health",
            get({
                let st = st.clone();
                move |headers: HeaderMap| {
                    let st = st.clone();
                    async move {
                        st.health_calls.fetch_add(1, Ordering::SeqCst);
                        let key = headers
                            .get("X-API-Key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        *st.last_key.lock().unwrap() = key;
                        if st.health_not_ok.load(Ordering::SeqCst) {
                            Json(json!({"ok": false})).into_response()
                        } else {
                            Json(json!({"ok": true, "version": "mock"})).into_response()
                        }
                    }
                }
            }),
        )
        .route(
            "/api/search",
            get({
                let st = st2.clone();
                move |raw: RawQuery| {
                    let st = st.clone();
                    async move {
                        st.search_calls.fetch_add(1, Ordering::SeqCst);
                        let qm = QueryMap::from_raw_query(&raw);
                        let map: HashMap<String, String> = qm.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
                        *st.last_params.lock().unwrap() = map;
                        let delay = st.delay_ms.load(Ordering::SeqCst);
                        if delay > 0 {
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                        }
                        if st.fail_search.load(Ordering::SeqCst) {
                            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "上游故障"}))).into_response();
                        }
                        let rows = st.custom_rows.lock().unwrap().clone().unwrap_or_else(|| {
                            json!([{
                                "hash": "AABBCCDDEEFF00112233445566778899AABBCCDD",
                                "filename": "P2P资源.mkv",
                                "size": 209715200,
                                "ed2k": "ed2k://|file|a.mkv|209715200|1234567890abcdef1234567890abcdef|/"
                            }])
                        });
                        Json(json!({"results": rows})).into_response()
                    }
                }
            }),
        );
    let guard = spawn_server(app).await;
    (guard, st)
}

// ---------------- AVDB mock ----------------

#[derive(Default)]
pub(super) struct AvdbMockState {
    pub calls: AtomicUsize,
    pub reject_all: AtomicBool,
    pub expected_key: Mutex<String>,
    pub last_key: Mutex<String>,
    pub last_keyword: Mutex<String>,
    pub custom_data: Mutex<Option<Value>>,
}

pub(super) async fn start_avdb_mock() -> (ServerGuard, Arc<AvdbMockState>) {
    let st = Arc::new(AvdbMockState::default());
    let st2 = st.clone();
    let app = AxumRouter::new().route(
        "/api/v1/articles/torrents",
        get({
            let st = st2.clone();
            move |headers: HeaderMap, raw: RawQuery| {
                let st = st.clone();
                async move {
                    st.calls.fetch_add(1, Ordering::SeqCst);
                    let key = headers
                        .get("X-API-Key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    *st.last_key.lock().unwrap() = key.clone();
                    let qm = QueryMap::from_raw_query(&raw);
                    *st.last_keyword.lock().unwrap() = qm.get("keyword").unwrap_or("").to_string();
                    let expected = st.expected_key.lock().unwrap().clone();
                    if st.reject_all.load(Ordering::SeqCst)
                        || (!expected.is_empty() && key != expected)
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"detail": "bad token"})),
                        )
                            .into_response();
                    }
                    let data = st
                        .custom_data
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| json!([]));
                    Json(json!({"code": 0, "data": data})).into_response()
                }
            }
        }),
    );
    let guard = spawn_server(app).await;
    (guard, st)
}

// ===========================================================================
// 28 routes ownership, auth and 422 validation
// ===========================================================================

#[tokio::test]
async fn all_28_owned_routes_registered_and_auth_guarded() {
    let ctx = make_ctx().await;
    let own: Value = serde_json::from_str(include_str!(
        "../../../../contract/crate_route_ownership.json"
    ))
    .unwrap();
    let routes = own["rexhub-search"].as_array().unwrap();
    assert_eq!(routes.len(), 28);
    assert_eq!(own["rexhub-search"].as_array().unwrap().len(), 28);

    for entry in routes {
        let s = entry.as_str().unwrap();
        let (method, path) = s.split_once(' ').unwrap();
        let concrete = path.replace("{hash}", "0123456789abcdef0123456789abcdef01234567");
        let uri = match method {
            "GET" if path == "/api/resources/search" => format!("{concrete}?keyword=ab"),
            "GET" if path == "/api/search" => concrete,
            "GET" if path == "/api/search/scope" => format!("{concrete}?keyword=ab"),
            "GET"
                if path.contains("keyword")
                    || matches!(
                        path,
                        "/api/browse"
                            | "/api/cloudsaver/search"
                            | "/api/magnet/search"
                            | "/api/magnet/detail"
                            | "/api/magnet/preview"
                            | "/api/magnet/resolve"
                            | "/api/p2psearch/search"
                            | "/api/prefix"
                            | "/api/prefix-covers"
                            | "/api/prefix-range"
                    ) =>
            {
                format!(
                    "{concrete}?keyword=a&hash=abcdefgh&path=abcdefgh&prefix=SSIS&codes=SSIS-001"
                )
            }
            _ => concrete,
        };
        let (status, body) = http_call(&ctx.router, method, &uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "route {s} expected 401 got {status} body={body}"
        );
        let expected_detail = match (method, path) {
            (_, "/api/avdb/health")
            | (_, "/api/cloudsaver/health")
            | (_, "/api/cloudsaver/search")
            | ("GET", "/api/settings/avdb")
            | ("GET", "/api/settings/cloudsaver")
            | (_, "/api/search")
            | (_, "/api/search/services") => "登录已过期，请重新登录",
            _ => "未登录",
        };
        assert_eq!(body["detail"], expected_detail, "route {s} detail mismatch");
    }

    // Cross-check crate route count / uniqueness.
    let mut set = HashSet::new();
    for r in routes {
        assert!(set.insert(r.as_str().unwrap().to_string()));
    }
}

#[tokio::test]
async fn admin_403_and_user_bust_rules() {
    let ctx = make_ctx().await;
    let admin_paths_put = [
        (
            "/api/settings/avdb",
            json!({"baseUrl": "http://127.0.0.1:1"}),
        ),
        (
            "/api/settings/cloudsaver",
            json!({"baseUrl": "http://127.0.0.1:1"}),
        ),
        (
            "/api/settings/p2psearch",
            json!({"baseUrl": "http://127.0.0.1:1"}),
        ),
    ];
    for (path, body) in admin_paths_put {
        let (st, b) = http_call(&ctx.router, "PUT", path, Some(&ctx.user_token), Some(body)).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(b["detail"], "需要管理员权限");
        // Admin passes auth (may fail later with 400/422, never 403).
        let (st2, _) = http_call(
            &ctx.router,
            "PUT",
            path,
            Some(&ctx.admin_token),
            Some(json!({"baseUrl": ""})),
        )
        .await;
        assert_ne!(st2, StatusCode::UNAUTHORIZED);
        assert_ne!(st2, StatusCode::FORBIDDEN);
    }
    for path in [
        "/api/avdb/test",
        "/api/cloudsaver/test",
        "/api/p2psearch/test",
    ] {
        let (st, b) = http_call(
            &ctx.router,
            "POST",
            path,
            Some(&ctx.user_token),
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(b["detail"], "需要管理员权限");
    }
    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/prefix-range?prefix=SSIS&pad=3",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["detail"], "需要管理员权限");

    // Admin with non-integer query still gets 422 AFTER auth; non-admin gets 403 BEFORE query 422.
    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/prefix-range?prefix=SSIS&pad=bad",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["detail"], "需要管理员权限");
    let (st, _) = http_call(
        &ctx.router,
        "PUT",
        "/api/prefix-range?prefix=SSIS&pad=bad",
        Some(&ctx.admin_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Cookie session auth works too.
    let req = Request::builder()
        .uri("/api/avdb/health")
        .header("Cookie", format!("sns_session={}", ctx.admin_token))
        .body(Body::empty())
        .unwrap();
    let resp = ctx.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn query_and_body_422_and_business_400() {
    let ctx = make_ctx().await;
    let t = ctx.admin_token.as_str();

    for uri in [
        "/api/search/scope?keyword=abc&page=101",
        "/api/search/scope?keyword=abc&page=0",
        "/api/search/scope?keyword=abc&page_size=101",
        "/api/search/scope?keyword=abc&page_size=0",
        "/api/search/scope?keyword=abc&page=abc",
        "/api/browse?p=0",
        "/api/browse?ps=501",
        "/api/resources/search?keyword=a",
        "/api/resources/search?keyword=%E6%B5%8B%E8%AF%95&ps=81",
        "/api/magnet/search?keyword=x&page=501",
        "/api/p2psearch/search?keyword=x&limit=0",
        "/api/p2psearch/search?keyword=x&wait=31",
        "/api/search?offset=notanint",
        "/api/prefix?prefix=SSIS&ps=121",
        "/api/prefix-covers?prefix=SSIS&codes=",
    ] {
        let (st, body) = http_call(&ctx.router, "GET", uri, Some(t), None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{uri} got {body}");
        assert!(
            body.get("errors")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false),
            "{uri}"
        );
    }

    // Missing required query -> Chinese detail.
    let (st, body) = http_call(&ctx.router, "GET", "/api/search/scope", Some(t), None).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"], "缺少必填参数：query.keyword");
    assert_eq!(body["errors"][0]["loc"], json!(["query", "keyword"]));
    assert_eq!(body["errors"][0]["type"], "missing");

    // Multiple errors reported in parameter declaration order.
    let (st, body) = http_call(
        &ctx.router,
        "GET",
        "/api/search/scope?keyword=abc&page=0&page_size=101",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["errors"].as_array().unwrap().len(), 2);
    assert_eq!(body["errors"][0]["loc"], json!(["query", "page"]));
    assert_eq!(body["errors"][1]["loc"], json!(["query", "page_size"]));

    // PUT /prefix-range validation.
    for uri in [
        "/api/prefix-range?prefix=SSIS",
        "/api/prefix-range?prefix=SSIS&pad=0",
        "/api/prefix-range?prefix=SSIS&pad=9",
        "/api/prefix-range?prefix=SSIS&pad=3&lock=2",
    ] {
        let (st, _) = http_call(&ctx.router, "PUT", uri, Some(t), None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{uri}");
    }

    // Body validation.
    let (st, body) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(t),
        Some(json!({"baseUrl": 1})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"], "参数类型不正确：baseUrl");
    assert_eq!(body["errors"][0]["loc"], json!(["body", "baseUrl"]));
    assert_eq!(body["errors"][0]["type"], "string_type");

    let (st, _) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(t),
        Some(json!({"baseUrl": "http://x", "timeoutSec": 2})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let (st, _) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(t),
        Some(json!({"enabled": "nope"})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Business 400 errors (not 422, not 500).
    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(t),
        Some(json!({"baseUrl": "javascript:alert(1)"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "地址需为 http(s):// 开头的有效地址");

    let (st, b) = http_call(
        &ctx.router,
        "POST",
        "/api/avdb/test",
        Some(t),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "请填写服务地址");

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/magnet/resolve?path=/detail/nothex",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "无效 infoHash");

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/magnet/preview?hash=zzzzzzzzzzzz",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "无效 infoHash");

    let (st, b) = http_call(&ctx.router, "GET", "/api/search?q=%20%20%20", Some(t), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "请输入搜索关键词");

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/search?q=%E6%88%91%E7%88%B1%E4%BD%A0",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "还没有可搜索的服务，请先在服务管理里添加");

    let (st, _) = http_call(
        &ctx.router,
        "GET",
        "/api/search/services",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Native search services list & provider filter from isolated rexhub_data_dir/services.json.
    std::fs::create_dir_all(&ctx.state.paths.rexhub_data_dir).unwrap();
    std::fs::write(
        ctx.state.paths.rexhub_data_dir.join("services.json"),
        json!([
            {"id": "bm1", "name": "磁力库", "category": "database", "notes": "bitmagnet", "host": "127.0.0.1", "port": 5432},
            {"id": "other", "name": "普通网站", "category": "api"}
        ])
        .to_string(),
    )
    .unwrap();
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/search/services",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["items"].as_array().unwrap().len(), 1);
    assert_eq!(b["items"][0]["id"], "bm1");
    assert_eq!(b["items"][0]["categoryLabel"], "数据库");
    assert!(
        b.get("data").is_none(),
        "bare SearchServicesResponse, no envelope"
    );

    // q with valid service but selected invalid svc -> 400.
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/search?q=test&svc=nope",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "所选服务不可用于搜索");
}

// ===========================================================================
// Settings masking & mock upstream tests (AVDB / CloudSaver / P2P)
// ===========================================================================

#[tokio::test]
async fn avdb_settings_masking_and_probe_mock() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_avdb_mock().await;
    *mock.expected_key.lock().unwrap() = "key-123".to_string();

    // Disabled or default GET config.
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/settings/avdb",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["message"], "ok");
    assert_eq!(b["data"]["hasApiKey"], false);
    assert!(b["data"].get("apiKey").is_none());

    // Save config -> masked, password never echoed.
    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(&ctx.admin_token),
        Some(json!({"enabled": true, "baseUrl": format!("{}/", srv.base_url), "apiKey": "key-123", "timeoutSec": 10, "note": "hello"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["message"], "saved");
    assert_eq!(b["data"]["baseUrl"], srv.base_url);
    assert_eq!(b["data"]["hasApiKey"], true);
    assert_eq!(b["data"]["note"], "hello");
    assert!(b["data"].get("apiKey").is_none());

    // Test with blank apiKey reuses saved token against local mock.
    let (st, b) = http_call(
        &ctx.router,
        "POST",
        "/api/avdb/test",
        Some(&ctx.admin_token),
        Some(json!({"baseUrl": srv.base_url})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["ok"], true);
    assert_eq!(b["data"]["message"], "令牌有效");
    assert_eq!(*mock.last_key.lock().unwrap(), "key-123");
    assert_eq!(*mock.last_keyword.lock().unwrap(), "SSIS-001");

    // Probe wrong token -> ok:false with Chinese message (HTTP 200 envelope).
    let (st, b) = http_call(
        &ctx.router,
        "POST",
        "/api/avdb/test",
        Some(&ctx.admin_token),
        Some(json!({"baseUrl": srv.base_url, "apiKey": "wrong"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["ok"], false);
    assert_eq!(b["data"]["message"], "令牌无效（401）");

    // Health endpoint.
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/avdb/health",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["ok"], true);
}

#[tokio::test]
async fn cloudsaver_settings_masking_test_and_search_mock() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_cs_mock().await;

    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/cloudsaver",
        Some(&ctx.admin_token),
        Some(json!({"enabled": true, "baseUrl": srv.base_url, "username": " alice ", "password": "secret-pwd", "timeoutSec": 20, "note": "n"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["message"], "saved");
    assert_eq!(b["data"]["username"], "alice");
    assert_eq!(b["data"]["hasPassword"], true);
    assert!(b["data"].get("password").is_none());
    assert!(b["data"].get("token").is_none());

    // Empty password on PUT keeps saved password and resets token.
    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/cloudsaver",
        Some(&ctx.admin_token),
        Some(json!({"baseUrl": srv.base_url, "username": "alice", "password": "   ", "timeoutSec": 25})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let stored = ctx.state.settings.get_dict("cloudsaver").await;
    assert_eq!(stored["password"], "secret-pwd");
    assert_eq!(stored["token"], "");
    assert_eq!(b["data"]["timeoutSec"], 25.0);

    // Test login with empty password -> uses saved password.
    let (st, b) = http_call(
        &ctx.router,
        "POST",
        "/api/cloudsaver/test",
        Some(&ctx.admin_token),
        Some(json!({"baseUrl": srv.base_url})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"], json!({"ok": true, "message": "登录成功"}));
    assert_eq!(
        mock.last_login_body.lock().unwrap()["password"],
        "secret-pwd"
    );

    mock.fail_login.store(true, Ordering::SeqCst);
    let (_, b) = http_call(
        &ctx.router,
        "POST",
        "/api/cloudsaver/test",
        Some(&ctx.admin_token),
        Some(json!({"baseUrl": srv.base_url})),
    )
    .await;
    assert_eq!(b["data"]["ok"], false);
    assert_eq!(b["data"]["message"], "账号或密码错误");
    mock.fail_login.store(false, Ordering::SeqCst);

    // Search endpoint (require_session).
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/cloudsaver/search?keyword=%E7%94%B5%E5%BD%B1",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["message"], "success");
    assert_eq!(b["data"]["source"], "cloudsaver");
    assert_eq!(b["data"]["items"][0]["title"], "电影A");
    assert_eq!(b["data"]["items"][0]["links"][0]["type"], "115");
    assert_eq!(*mock.last_auth.lock().unwrap(), "Bearer cs-token-abc");

    // Failure mapping: upstream failure message without 未配置 keywords -> 502.
    mock.fail_search.store(true, Ordering::SeqCst);
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/cloudsaver/search?keyword=xyz",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(b["detail"], "上游搜索挂了");
    mock.fail_search.store(false, Ordering::SeqCst);

    // Disabled -> 400 "CloudSaver 未启用".
    let _ = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/cloudsaver",
        Some(&ctx.admin_token),
        Some(json!({"enabled": false, "baseUrl": srv.base_url, "password": "p"})),
    )
    .await;
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/cloudsaver/search?keyword=abc",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "CloudSaver 未启用");
}

#[tokio::test]
async fn p2p_settings_masking_test_and_search_cache() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_p2p_mock().await;

    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/p2psearch",
        Some(&ctx.admin_token),
        Some(json!({"enabled": true, "baseUrl": srv.base_url, "apiKey": "p2p-key-1", "timeoutSec": 10})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["message"], "saved");
    assert_eq!(b["data"]["hasApiKey"], true);
    assert!(b["data"].get("apiKey").is_none());

    // Blank key on PUT preserves previous key.
    let _ = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/p2psearch",
        Some(&ctx.admin_token),
        Some(json!({"baseUrl": srv.base_url, "apiKey": ""})),
    )
    .await;
    assert_eq!(
        ctx.state.settings.get_dict("p2psearch").await["apiKey"],
        "p2p-key-1"
    );

    // Test connection passes X-API-Key to /health.
    let (st, b) = http_call(
        &ctx.router,
        "POST",
        "/api/p2psearch/test",
        Some(&ctx.admin_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"], json!({"ok": true, "message": "连接成功"}));
    assert_eq!(*mock.last_key.lock().unwrap(), "p2p-key-1");

    mock.health_not_ok.store(true, Ordering::SeqCst);
    let (_, b) = http_call(
        &ctx.router,
        "POST",
        "/api/p2psearch/test",
        Some(&ctx.admin_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(b["data"]["ok"], false);
    assert_eq!(b["data"]["message"], "P2P Search 服务未就绪");
    mock.health_not_ok.store(false, Ordering::SeqCst);

    // Search endpoint wraps {results: ...} with 15s cache.
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/p2psearch/search?keyword=cachekey&limit=15&wait=3",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["message"], "success");
    assert_eq!(b["data"]["results"][0]["filename"], "P2P资源.mkv");
    let calls_after_first = mock.search_calls.load(Ordering::SeqCst);
    let (_, b2) = http_call(
        &ctx.router,
        "GET",
        "/api/p2psearch/search?keyword=cachekey&limit=15&wait=3",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(b2, b);
    assert_eq!(
        mock.search_calls.load(Ordering::SeqCst),
        calls_after_first,
        "P2P cache must prevent second upstream hit"
    );
    assert_eq!(mock.last_params.lock().unwrap()["limit"], "15");
    assert_eq!(mock.last_params.lock().unwrap()["wait"], "3");
}

// ===========================================================================
// PG-disabled invariants & Bitmagnet error mapping quirks & SearchService
// ===========================================================================

#[tokio::test]
async fn resource_db_unavailable_and_service_methods() {
    let ctx = make_ctx().await;
    let t = ctx.user_token.as_str();

    let (st, b) = http_call(&ctx.router, "GET", "/api/browse?p=1&ps=10", Some(t), None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(b["detail"], "请先在设置中启用并填写资源库 DSN");

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/resources/search?keyword=ab",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(b["detail"], "请先在设置中启用并填写资源库 DSN");

    let (st, _b) = http_call(
        &ctx.router,
        "GET",
        "/api/resources/0123456789abcdef0123456789abcdef01234567",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

    let (st, _b) = http_call(&ctx.router, "GET", "/api/prefix?prefix=SSIS", Some(t), None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    let (st, _) = http_call(
        &ctx.router,
        "GET",
        "/api/prefix-covers?prefix=SSIS&codes=SSIS-001",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

    // Public SearchService methods (uniform &Value -> ApiResult<Value>).
    let svc = SearchService::new(ctx.state.clone());
    let err = svc
        .search_resources(&json!({"keyword": "a"}))
        .await
        .unwrap_err();
    assert_eq!(err.status, StatusCode::BAD_REQUEST);
    assert_eq!(err.detail_str(), Some("关键词至少 2 个字符"));

    let err = svc
        .browse_resources(&json!({"p": 1, "ps": 10}))
        .await
        .unwrap_err();
    assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);

    let err = svc
        .bitmagnet_search(&json!({"keyword": "abc", "page": 1}))
        .await
        .unwrap_err();
    assert_eq!(err.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        err.detail_str(),
        Some("请先在设置中启用并填写 Bitmagnet 库 DSN")
    );

    // HTTP detail vs search route Bitmagnet unconfigured status-code quirk (502 vs 400).
    let h40 = "0123456789abcdef0123456789abcdef01234567";
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        &format!("/api/magnet/detail?hash={h40}"),
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(b["detail"], "请先在设置中启用并填写 Bitmagnet 库 DSN");
    let (st, _) = http_call(
        &ctx.router,
        "GET",
        "/api/magnet/search?keyword=abc",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, b) = http_call(&ctx.router, "GET", "/api/magnet/meta", Some(t), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["configured"], false);

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/cloudsaver/search?keyword=x",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["detail"], "未配置 CloudSaver 地址");
    let err = svc
        .cloudsaver_search(&json!({"keyword": "x"}))
        .await
        .unwrap_err();
    assert_eq!(err.detail_str(), Some("未配置 CloudSaver 地址"));

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/p2psearch/search?keyword=x",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(b["detail"], "未配置 P2P Search 地址");
}

#[tokio::test]
async fn prefix_ranges_file_persistence_and_skip_skeleton() {
    let ctx = make_ctx().await;
    // Choose a prefix in seed ranges; if skip set is non-empty verify skip branch too.
    let shapes_skip = prefix_ranges::skip_and_noise(&ctx.state)
        .0
        .into_iter()
        .next();
    if let Some(sk) = shapes_skip {
        let (st, b) = http_call(
            &ctx.router,
            "GET",
            &format!("/api/prefix-range?prefix={sk}"),
            Some(&ctx.user_token),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(b["data"]["skip"], true);
        assert_eq!(b["data"]["from"], 0);
        assert_eq!(b["message"], "success");
    }

    let pad_data = prefix_ranges::set_pad(&ctx.state, "ZZTEST", 5, true);
    assert!(pad_data.is_some());
    let g = prefix_ranges::get_range(&ctx.state, "zztest").unwrap();
    assert_eq!(g["pad"], 5);
    assert_eq!(g["padLocked"], true);
    assert_eq!(g["from"], 1);
    assert!(
        ctx.state
            .paths
            .data_dir
            .join("prefix/code-ranges.json")
            .is_file()
    );

    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/prefix-range?prefix=ZZTEST2&pad=4&lock=1",
        Some(&ctx.admin_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["pad"], 4);
    assert_eq!(b["data"]["sample"], "ZZTEST2-0001");

    // Unknown? Python set_pad creates skeleton for any non-skip prefix so not 404; empty/skip prefix is 404 (handled by validation min 1 for empty).
    // bust=1 non-admin silently ignored; admin bust on prefix-range with no PG still returns cached range or fallback.
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/prefix-range?prefix=ZZTEST&refresh=1",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["pad"], 5);
}

#[tokio::test]
async fn magnet_resolve_and_preview_whatslink_logic() {
    let ctx = make_ctx().await;
    let h40 = "0123456789abcdef0123456789abcdef01234567";
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        &format!("/api/magnet/resolve?path=/detail/{h40}"),
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["message"], "bitmagnet 无需 resolve，已由 infoHash 生成");
    assert_eq!(b["data"]["path"], h40);
    assert!(
        b["data"]["magnet"]
            .as_str()
            .unwrap()
            .starts_with("magnet:?xt=urn:btih:")
    );

    // Local WhatsLink mock server to verify preview parse and empty fallback without external network.
    let app = AxumRouter::new().route(
        "/wl",
        get(|uri: axum::http::Uri| async move {
            let q = uri.query().unwrap_or("");
            if q.contains("err") {
                Json(json!({"error": "not found"})).into_response()
            } else {
                Json(json!({"name": "Film", "file_type": "video", "size": 123, "count": 2, "screenshots": [{"time": 5, "screenshot": "https://img/1.jpg"}, {"screenshot": ""}, "bad"]})).into_response()
            }
        }),
    );
    let guard = spawn_server(app).await;
    // Direct call to inner with mock URL via crate-internal function.
    let ok_resp = crate::routes::magnet_preview_inner(
        &ctx.state,
        h40,
        Some(&format!("{}/wl?x=1", guard.base_url)),
    )
    .await;
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(ok_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["message"], "success");
    assert_eq!(v["data"]["screenshots"].as_array().unwrap().len(), 1);
    assert_eq!(v["data"]["name"], "Film");

    let err_resp = crate::routes::magnet_preview_inner(
        &ctx.state,
        h40,
        Some(&format!("{}/wl?err=1", guard.base_url)),
    )
    .await;
    let bytes = axum::body::to_bytes(err_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["message"], "empty");
    assert_eq!(v["data"]["error"], "not found");

    // Unreachable local port -> empty with message "empty", never 502.
    let down_resp =
        crate::routes::magnet_preview_inner(&ctx.state, h40, Some("http://127.0.0.1:1/wl")).await;
    assert_eq!(down_resp.status(), StatusCode::OK);
}

// ===========================================================================
// Pure formatting, detail grouping (row_index / resource_name) and PG SQL tests
// ===========================================================================

#[test]
fn detail_resources_row_index_and_name_priority() {
    let res_rows = vec![
        json!({"row_index": 1, "resource_name": "目录A", "link_count": 3, "size_bytes": 500, "preview_images": "https://res1.jpg"}),
        json!({"row_index": 2, "resource_name": "  ", "link_count": 0, "size_bytes": 0, "preview_images": ""}),
    ];
    let link_rows = vec![
        json!({"row_index": 2, "filename": "fallback-2.mkv", "link": "magnet:?xt=urn:btih:2", "hash": "hash2a", "preview_images": "https://l1.jpg,https://l2.jpg"}),
        json!({"row_index": 2, "filename": "fallback-2b.mkv", "link": "magnet:?xt=urn:btih:2b", "hash": "hash2b", "preview_images": "https://l2.jpg,https://l3.jpg"}),
        json!({"row_index": 1, "filename": "wrong-name.mkv", "link": "ed2k://|file|f1|100|1234567890abcdef1234567890abcdef|/", "hash": "1234567890abcdef1234567890abcdef", "preview_images": "https://should-not-use.jpg"}),
        json!({"row_index": 5, "filename": "only-links.mp4", "link": "magnet:?xt=urn:btih:5", "hash": "hash5", "preview_images": ""}),
    ];
    let out = resource_service::build_detail_resources(&res_rows, &link_rows);
    assert_eq!(out.len(), 3);
    assert_eq!(
        out[0]["name"], "目录A",
        "resource_name must win over link filename"
    );
    assert_eq!(out[0]["filename"], "wrong-name.mkv");
    assert_eq!(out[0]["link_count"], 3);
    assert_eq!(out[0]["images"], json!(["https://res1.jpg"]));

    // row_index 2 has blank resource_name -> falls back to first link filename; link_count 0 -> len(links)=2.
    assert_eq!(out[1]["name"], "fallback-2.mkv");
    assert_eq!(out[1]["link_count"], 2);
    assert_eq!(
        out[1]["images"],
        json!(["https://l1.jpg", "https://l2.jpg", "https://l3.jpg"])
    );

    assert_eq!(out[2]["name"], "only-links.mp4");
    assert_eq!(out[2]["hash"], "HASH5");
}

#[test]
fn resource_format_rows_and_grouping() {
    let h1 = "1234567890abcdef1234567890abcdef";
    let h2 = "abcdef0123456789abcdef0123456789";
    let l1 = format!("ed2k://|file|JUR-024.mp4|2147483648|{h1}|/");
    let l2 = format!("ed2k://|file|JUR-025.mkv|1073741824|{h2}|/");
    let row1 = json!({
        "hash": h1, "filename": "JUR-024.mp4", "size": "2147483648", "ed2k_link": l1,
        "ed2k_links": [l1, l2], "extension": "mp4", "title": "JUR-024 标题",
        "source_url": "https://sehuatang.net/thread-1.html", "created_at": "2025-01-02T03:04:05",
        "updated_at": "2025-01-03T00:00:00", "published_at": "2025-01-01 12:00:00+00:00",
        "post_resource_names": ["JUR-024.mp4", "JUR-025.mkv"], "post_resource_count": 2,
    });
    let out = row_format::format_resource(&row1, false);
    // Pack-bleed (sibling hash in ed2k_links) drops sibling link; links_for_resource_hash keeps only h1.
    assert_eq!(out["ed2k_links"], json!([l1]));
    assert_eq!(out["link_kind"], "ed2k");
    assert_eq!(out["size"], 2147483648i64);
    assert_eq!(out["files"][0]["path"], "JUR-024.mp4");
    assert_eq!(out["published_at"], "2025-01-01");
    assert_eq!(out["resource_count"], 2);
    assert_eq!(out["resource_names"], json!(["JUR-024.mp4", "JUR-025.mkv"]));

    let magnet_link =
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Test%20Name.mkv&xl=999";
    let row_m = json!({
        "hash": "0123456789abcdef0123456789abcdef01234567", "filename": "fallback", "size": 999,
        "ed2k_link": magnet_link, "ed2k_links": [magnet_link], "extension": "",
        "created_at": 1700000000, "updated_at": 1700000001
    });
    let out_m = row_format::format_resource(&row_m, false);
    assert_eq!(out_m["link_kind"], "magnet");
    assert_eq!(out_m["files"][0]["path"], "Test Name.mkv");
    assert_eq!(out_m["files"][0]["size"], 999);
    assert_eq!(out_m["created_at"], 1700000000);

    let share = json!({"hash": "AA", "filename": "s", "size": 1, "ed2k_link": "https://115.com/s/abc123?password=1"});
    assert_eq!(
        row_format::format_resource(&share, false)["link_kind"],
        "share115"
    );
    let stub = json!({"hash": "BB", "filename": "s", "size": 0, "ed2k_link": "unavailable://lost"});
    assert_eq!(
        row_format::format_resource(&stub, false)["link_kind"],
        "unavailable"
    );

    // Two links same post merge into one card; cross-post duplicate hash deduped.
    let r_a = row1.clone();
    let r_b = json!({
        "hash": h2, "filename": "JUR-025.mkv", "size": "1073741824", "ed2k_link": l2,
        "ed2k_links": [l2], "title": "JUR-024 标题", "source_url": "https://sehuatang.net/thread-1.html",
    });
    let merged = row_format::format_resources(&[r_a, r_b], &HashSet::new());
    assert_eq!(merged.len(), 1, "same post merges into one card");
}

#[test]
fn bitmagnet_files_status_and_pure_sql_builders() {
    assert_eq!(
        bm_client::magnet_uri("ABCDEF", "中文 名.mkv", 100),
        "magnet:?xt=urn:btih:abcdef&dn=%E4%B8%AD%E6%96%87%20%E5%90%8D.mkv&xl=100"
    );
    assert_eq!(bm_client::format_size(512), "512 B");
    assert_eq!(bm_client::format_size(2048), "2.0 KB");

    let single_row = json!({
        "name": "Movie.mkv", "size": 1000, "files_count": 3, "files_status": "single", "extension": "mkv",
        "files": [{"index": 1, "path": "other.mp4", "size": 50, "extension": "mp4"}]
    });
    let (files, fc, single) = bm_client::resolve_files(&single_row, None);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "Movie.mkv");
    assert_eq!(fc, 3);
    assert!(single);

    // Padding/junk files filtered in list core pick; large video chosen first.
    let multi_row = json!({
        "name": "Pack", "size": 999999999, "files_count": 4, "files_status": "multi", "extension": null,
        "files": [
            {"index": 1, "path": "readme.txt", "size": 10, "extension": "txt"},
            {"index": 2, "path": "_____padding_file_0_", "size": 500 * 1024 * 1024i64, "extension": ""},
            {"index": 3, "path": "small.mp4", "size": 1024, "extension": "mp4"},
            {"index": 4, "path": "big.mkv", "size": 2 * 1024 * 1024 * 1024i64, "extension": "mkv"}
        ]
    });
    let (f_multi, _, _) = bm_client::resolve_files(&multi_row, Some(8));
    assert_eq!(f_multi.len(), 1);
    assert_eq!(f_multi[0]["path"], "big.mkv");

    let item = bm_client::item_from_row(
        &serde_json::json!({
            "info_hash": "ABCDEF0123456789ABCDEF0123456789ABCDEF01", "name": "x", "size": 1024, "files_count": 1, "files_status": "single", "extension": "mkv"
        }),
        Some(8),
    );
    assert_eq!(item["hash"], "abcdef0123456789abcdef0123456789abcdef01");
    assert_eq!(item["magnet"], item["magnet_uri"]);

    // Pure SQL builders used by PG resource service: board feed index & publish_date ordering.
    let q = crate::resource_sql::BrowseQuery {
        p: 1,
        ps: 20,
        board_fid: Some("37"),
        keyword: Some("字幕"),
        with_total_count: true,
        fid_sections: vec!["中文字幕".to_string()],
        ..Default::default()
    };
    let plan = crate::resource_sql::build_browse_plan(&q);
    assert!(
        plan.list_sql
            .contains("COALESCE(NULLIF(a.section, ''), a.category) = $1")
    );
    assert!(
        plan.list_sql
            .contains("ORDER BY r.published_at DESC NULLS LAST, r.created_at DESC")
    );
    assert!(plan.list_sql.contains("DISTINCT ON (r.forum_id, r.tid)"));
    assert!(plan.list_sql.contains("a.title ILIKE"));
}

#[test]
fn renumber_and_link_identity_and_native_search_helpers() {
    use crate::pgutil::{PgParam, renumber_fragment};
    let (sql, ps) = renumber_fragment(
        "a = %s OR b = %s",
        &[PgParam::Text("x".into()), PgParam::Int(3)],
        2,
    );
    assert_eq!(sql, "a = $3 OR b = $4");
    assert_eq!(ps.len(), 2);
    let (sql2, ps2) = renumber_fragment(
        "a = $2 OR b = $1 OR c = $2",
        &[PgParam::Text("first".into()), PgParam::Int(9)],
        0,
    );
    assert_eq!(sql2, "a = $1 OR b = $2 OR c = $1");
    assert_eq!(ps2.len(), 2);
    assert!(matches!(ps2[0], PgParam::Int(9)));

    // base32 magnet identity decodes to uppercase hex.
    let b32 = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH";
    assert_eq!(
        native_search::link_identity(&format!("magnet:?xt=urn:btih:{b32}&dn=x")).as_deref(),
        Some("0123456789ABCDEF0123456789ABCDEF01234567")
    );
}
