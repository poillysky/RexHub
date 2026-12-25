use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Query, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use rexhub_core::auth::AuthService;
use rexhub_core::avdb::{self, AvdbClient, norm_torrent};
use rexhub_core::http::HttpClientOptions;
use rexhub_core::paths::AppPaths;
use rexhub_core::ssrf::{build_pinned_client, resolve_public_host};
use rexhub_core::state::CoreState;

struct MockServer {
    addr: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl MockServer {
    async fn spawn(router: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let srv = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = rx.await;
            });
            let _ = srv.await;
        });
        Self {
            addr,
            shutdown: Some(tx),
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), &mut self.handle).await;
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[tokio::test]
async fn http_manager_redirect_policy_and_mock_proxy() {
    let router = Router::new()
        .route(
            "/redirect",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "/landing")
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route("/landing", get(|| async { "landed" }))
        .route(
            "/host",
            get(|headers: HeaderMap| async move {
                headers
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            }),
        );
    let server = MockServer::spawn(router).await;
    let hm = rexhub_core::http::HttpManager::new();

    let no_follow = hm.client(HttpClientOptions::default());
    let r1 = no_follow
        .get(format!("{}/redirect", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::FOUND);

    let follow = hm.client(HttpClientOptions {
        follow_redirects: true,
        max_redirects: 5,
        ..HttpClientOptions::default()
    });
    let r2 = follow
        .get(format!("{}/redirect", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.text().await.unwrap(), "landed");

    // build_pinned_client resolves unresolvable .invalid domain to local mock IP with Host header kept
    let pinned = build_pinned_client(
        "pinned-host.invalid",
        &[SocketAddr::from(([127, 0, 0, 1], server.addr.port()))],
        10,
    );
    let rp = pinned
        .get(format!(
            "http://pinned-host.invalid:{}/host",
            server.addr.port()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rp.status(), StatusCode::OK);
    let host_seen = rp.text().await.unwrap();
    assert!(
        host_seen.starts_with("pinned-host.invalid:"),
        "Host header preserved: {host_seen}"
    );

    server.stop().await;
}

#[tokio::test]
async fn http_manager_explicit_http_proxy_is_used() {
    // Minimal HTTP forward proxy that answers any absolute-URI GET directly.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                acc = listener.accept() => {
                    let Ok((mut stream, _)) = acc else { break; };
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 4096];
                        let mut total = 0;
                        loop {
                            let n = match stream.read(&mut buf[total..]).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => n,
                            };
                            total += n;
                            if total >= 4 && buf[total - 4..total] == *b"\r\n\r\n" {
                                break;
                            }
                            if total >= buf.len() { break; }
                        }
                        let head = String::from_utf8_lossy(&buf[..total]).to_string();
                        if head.starts_with("GET http://example.test/") {
                            let body = b"via-mock-proxy";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                            let _ = stream.flush().await;
                        }
                    });
                }
            }
        }
    });

    let hm = rexhub_core::http::HttpManager::new();
    let client = hm.client(HttpClientOptions {
        proxy_url: Some(format!("http://{proxy_addr}")),
        timeout_secs: 5,
        follow_redirects: false,
        max_redirects: 0,
        read_timeout_secs: Some(5),
        connect_timeout_secs: Some(3),
        user_agent: Some("RexHub-Test/1.0".into()),
    });
    let resp = client
        .get("http://example.test/data?x=1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.text().await.unwrap(), "via-mock-proxy");

    drop(client);
    let _ = stop_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
}

#[tokio::test]
async fn core_state_init_and_resource_unavailable() {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::for_test(dir.path());
    tokio::fs::create_dir_all(&paths.config_dir).await.unwrap();
    tokio::fs::write(
        paths.config_path(),
        r#"{"settings":{"custom.seed":"seeded_val"}}"#,
    )
    .await
    .unwrap();

    let state = CoreState::init_with_paths(paths.clone()).await.unwrap();
    assert_eq!(
        state.settings().get("custom.seed").await.unwrap(),
        Some(json!("seeded_val"))
    );
    assert_eq!(state.paths(), &paths);
    let _ = (
        state.sqlite(),
        state.settings(),
        state.pg(),
        state.http(),
        state.json(),
        state.rate_limit(),
        state.auth(),
    );

    let e1 = state.resource_pg().await.unwrap_err();
    assert_eq!(e1.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(e1.detail, json!("请先在设置中启用并填写资源库 DSN"));
    let e2 = state.bitmagnet_pg().await.unwrap_err();
    assert_eq!(e2.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(e2.detail, json!("请先在设置中启用并填写 Bitmagnet 库 DSN"));

    // Idempotent re-init with same meta.db
    let state2 = CoreState::init_with_paths(paths).await.unwrap();
    assert_eq!(
        state2.settings.get("custom.seed").await.unwrap(),
        Some(json!("seeded_val"))
    );
    let _ = state.auth.user_from_token("nonexistent").await.unwrap();
    assert_eq!(AuthService::now_utc_sql().len(), 19);
}

#[derive(Clone)]
struct AvdbMockState {
    hits: Arc<AtomicUsize>,
}

async fn mock_torrents(
    AxumState(st): AxumState<AvdbMockState>,
    headers: HeaderMap,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    st.hits.fetch_add(1, Ordering::Relaxed);
    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("secret-key") {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"detail": "bad key"})),
        )
            .into_response();
    }
    let kw = q.get("keyword").cloned().unwrap_or_default();
    match kw.as_str() {
        "FAIL" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"detail": "上游内部错误详情"})),
        )
            .into_response(),
        "BIZERR" => (
            StatusCode::OK,
            axum::Json(json!({"code": 77, "message": "业务校验失败"})),
        )
            .into_response(),
        "NOTJSON" => (StatusCode::OK, axum::Json(json!("not an object"))).into_response(),
        _ => {
            let rows = vec![
                json!({
                    "id": 101, "number": "ABC-123,XYZ-9", "site": "s1", "website": "w1",
                    "title": "T1", "size_mb": "1000.5", "size_bytes": 1048576000_i64,
                    "post_time": "2026-01-02 10:00:00", "seeders": 5,
                    "download_url": "magnet:?xt=u1", "preview_image": "http://img/1.jpg",
                    "free": "1", "hd": true, "tags": ["a", 2, "  "], "emby": "1"
                }),
                // Duplicate of 101 except id -> deduped
                {
                    let mut d = json!({
                        "id": 102, "number": "ABC-123,XYZ-9", "site": "s1", "website": "w1",
                        "title": "T1", "size_mb": "1000.5", "size_bytes": 1048576000_i64,
                        "post_time": "2026-01-02 10:00:00", "seeders": 5,
                        "download_url": "magnet:?xt=u1", "free": 0
                    });
                    d["id"] = json!(102);
                    d
                },
                json!({
                    "id": 103, "number": "ABC-1234", "website": "w1", "title": "T2",
                    "size_bytes": 100, "post_time": "2026-01-03 10:00:00", "seeders": 20,
                    "download_url": "magnet:?xt=u3"
                }),
                json!({
                    "id": 104, "number": "OTHER-1", "website": "w2", "title": "T3",
                    "size_bytes": 200, "post_time": "2026-01-04 10:00:00", "seeders": 1,
                    "download_url": "magnet:?xt=u4"
                }),
            ];
            (StatusCode::OK, axum::Json(json!({"code": 0, "data": rows}))).into_response()
        }
    }
}

#[tokio::test]
async fn avdb_client_config_requests_probe_and_torrents() {
    let st = AvdbMockState {
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let big_counter = Arc::new(AtomicUsize::new(0));
    let big_counter_for_route = big_counter.clone();
    let router = Router::new()
        .route("/api/v1/articles/torrents", get(mock_torrents))
        .route(
            "/api/v1/pic",
            get(|| async {
                (
                    StatusCode::OK,
                    [("content-type", "image/png")],
                    vec![1u8, 2, 3, 4],
                )
            }),
        )
        .route(
            "/api/v1/bigpic",
            get(move || {
                let c = big_counter_for_route.clone();
                async move {
                    c.fetch_add(1, Ordering::Relaxed);
                    vec![0u8; avdb::MAX_IMAGE_BYTES + 16]
                }
            }),
        )
        .with_state(st.clone());

    let server = MockServer::spawn(router).await;
    let dir = TempDir::new().unwrap();
    let state = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
        .await
        .unwrap();

    let client = AvdbClient::new(&state);
    // Missing avdb config defaults enabled=True per service_config.read_service -> complains about baseUrl.
    let e_unconfigured = client
        .request_json(avdb::TORRENTS_PATH, None)
        .await
        .unwrap_err();
    assert_eq!(e_unconfigured.status, StatusCode::BAD_GATEWAY);
    assert_eq!(e_unconfigured.detail, json!("未配置 AVDB 服务地址"));

    state
        .settings
        .put("avdb", json!({"enabled": false}))
        .await
        .unwrap();
    let e_disabled = client
        .request_json(avdb::TORRENTS_PATH, None)
        .await
        .unwrap_err();
    assert_eq!(e_disabled.detail, json!("AVDB 未启用"));

    state
        .settings
        .put(
            "avdb",
            json!({"enabled": true, "baseUrl": server.base_url()}),
        )
        .await
        .unwrap();
    let e_nokey = client
        .request_json(avdb::TORRENTS_PATH, Some(&json!({"keyword": "ABC"})))
        .await
        .unwrap_err();
    assert_eq!(e_nokey.detail, json!("未配置 AVDB API 令牌"));

    state
        .settings
        .put(
            "avdb",
            json!({
                "enabled": true, "baseUrl": server.base_url(), "apiKey": "wrong", "timeoutSec": 10
            }),
        )
        .await
        .unwrap();
    let e_401 = client
        .request_json(avdb::TORRENTS_PATH, Some(&json!({"keyword": "ABC"})))
        .await
        .unwrap_err();
    assert_eq!(e_401.detail, json!("AVDB 令牌无效（401）"));

    // Probe before fixing config
    let probe_bad = client.probe(&server.base_url(), "wrong", None).await;
    assert_eq!(probe_bad["ok"], json!(false));
    assert_eq!(probe_bad["message"], json!("令牌无效（401）"));

    // Correct config
    state.settings.put("avdb", json!({
        "enabled": true, "baseUrl": server.base_url(), "apiKey": "secret-key", "timeoutSec": 2, "note": "test"
    })).await.unwrap();
    let cfg_public = client.get_config(false).await;
    assert!(cfg_public.enabled && cfg_public.has_api_key);
    assert_eq!(
        cfg_public.api_key, None,
        "secrets omitted when include_secrets=false"
    );
    assert_eq!(
        cfg_public.token_page_url,
        format!("{}/tokens", server.base_url())
    );
    let cfg_secret = client.get_config(true).await;
    assert_eq!(cfg_secret.api_key.as_deref(), Some("secret-key"));

    let health = client.health().await;
    assert_eq!(health["ok"], json!(true));
    assert_eq!(health["message"], json!("令牌有效"));

    let probe_ok = client.probe(&server.base_url(), "secret-key", None).await;
    assert_eq!(probe_ok["ok"], json!(true));

    // request_json error mapping
    let e_500 = client
        .request_json(avdb::TORRENTS_PATH, Some(&json!({"keyword": "FAIL"})))
        .await
        .unwrap_err();
    assert_eq!(e_500.status, StatusCode::BAD_GATEWAY);
    assert_eq!(e_500.detail, json!("上游内部错误详情"));

    let e_biz = client
        .request_json(avdb::TORRENTS_PATH, Some(&json!({"keyword": "BIZERR"})))
        .await
        .unwrap_err();
    assert_eq!(e_biz.detail, json!("业务校验失败"));

    // request_bytes and size cap
    let pic = client.request_bytes("/api/v1/pic", None).await.unwrap();
    assert_eq!(pic, vec![1, 2, 3, 4]);
    let e_big = client
        .request_bytes("/api/v1/bigpic", None)
        .await
        .unwrap_err();
    assert_eq!(e_big.detail, json!("AVDB 返回内容过大，已拒绝"));
    assert_eq!(big_counter.load(Ordering::Relaxed), 1);

    // norm_torrent pure checks
    let sample = json!({
        "id": 55, "number": " X-1 ", "size_mb": "12.5", "size_bytes": 100,
        "free": "false", "hd": "y", "tags": ["t1", null]
    });
    let nt = norm_torrent(&sample);
    assert_eq!(nt["id"], json!("55"));
    assert_eq!(nt["sizeMb"], json!(12.5));
    assert_eq!(nt["free"], json!(false));
    assert_eq!(nt["hd"], json!(true));
    assert_eq!(nt["tags"], json!(["t1"]));
    assert_eq!(nt["postTime"], Value::Null);

    // fetch_torrents exact=false vs exact=true, dedupe, sort, pagination
    let t_all = client
        .fetch_torrents("abc-123", 1, 24, false)
        .await
        .unwrap();
    assert_eq!(t_all["keyword"], json!("abc-123"));
    assert_eq!(t_all["total"], json!(3)); // 4 rows -> 1 duplicate removed -> 3 items

    let t_exact = client.fetch_torrents("abc-123", 1, 24, true).await.unwrap();
    assert_eq!(
        t_exact["total"],
        json!(1),
        "only ABC-123,XYZ-9 matches exact target ABC-123"
    );
    assert_eq!(t_exact["items"][0]["number"], json!("ABC-123,XYZ-9"));

    let t_p1 = client.fetch_torrents("abc", 1, 2, false).await.unwrap();
    assert_eq!(t_p1["total"], json!(3));
    assert_eq!(t_p1["hasMore"], json!(true));
    assert_eq!(t_p1["items"].as_array().unwrap().len(), 2);
    // Sorted by postTime desc -> first item is OTHER-1 (2026-01-04)
    assert_eq!(t_p1["items"][0]["number"], json!("OTHER-1"));
    let t_p2 = client.fetch_torrents("abc", 2, 2, false).await.unwrap();
    assert_eq!(t_p2["hasMore"], json!(false));

    // TTL cache: repeated fetch for same keyword reuses cached raw list without extra hits
    let before_hits = st.hits.load(Ordering::Relaxed);
    let _ = client
        .fetch_torrents("abc-123", 1, 24, false)
        .await
        .unwrap();
    let after_hits = st.hits.load(Ordering::Relaxed);
    assert_eq!(
        before_hits, after_hits,
        "TTL cache should suppress upstream call"
    );

    // Empty keyword -> 400
    let e_empty = client
        .fetch_torrents("   ", 1, 24, false)
        .await
        .unwrap_err();
    assert_eq!(e_empty.status, StatusCode::BAD_REQUEST);
    assert_eq!(e_empty.detail, json!("缺少关键词"));

    drop(client);
    server.stop().await;
}

#[tokio::test]
async fn ssrf_local_resolve_and_allow_private() {
    let resolved = resolve_public_host("localhost", 12345, true).await.unwrap();
    assert!(!resolved.is_empty());
    assert!(resolved.iter().all(|a| a.port() == 12345));
}
