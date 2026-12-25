use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tower::ServiceExt;

use rexhub_core::{AppPaths, CoreState};

use crate::MediaService;

#[derive(Clone)]
struct MockReq {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
}

impl MockReq {
    fn q(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

type MockHandler = dyn Fn(&MockReq) -> Response + Send + Sync;

struct MockState {
    calls: StdMutex<Vec<MockReq>>,
    handler: Box<MockHandler>,
}

struct MockServer {
    base: String,
    calls: Arc<MockState>,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

async fn mock_dispatch(State(state): State<Arc<MockState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, 32 * 1024 * 1024).await.unwrap_or_default();
    let query = parts
        .uri
        .query()
        .map(|q| serde_urlencoded::from_str::<Vec<(String, String)>>(q).unwrap_or_default())
        .unwrap_or_default();
    let rec = MockReq {
        method: parts.method.as_str().to_string(),
        path: parts.uri.path().to_string(),
        query,
        headers: parts.headers,
        body: bytes,
    };
    let out = (state.handler)(&rec);
    state.calls.lock().unwrap().push(rec);
    out
}

impl MockServer {
    async fn spawn<F>(handler: F) -> Self
    where
        F: Fn(&MockReq) -> Response + Send + Sync + 'static,
    {
        let state = Arc::new(MockState {
            calls: StdMutex::new(Vec::new()),
            handler: Box::new(handler),
        });
        let app = Router::new()
            .fallback(mock_dispatch)
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            base: format!("http://{addr}"),
            calls: state,
            shutdown: Some(tx),
            task,
        }
    }
    fn calls(&self) -> Vec<MockReq> {
        self.calls.calls.lock().unwrap().clone()
    }
    async fn finish(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), &mut self.task).await;
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if self.shutdown.is_none() {
            self.task.abort();
        }
    }
}

fn jresp(status: u16, value: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), Json(value)).into_response()
}
fn okj(value: Value) -> Response {
    jresp(200, value)
}
fn text_resp(status: u16, ct: &str, body: impl Into<Body>) -> Response {
    let mut r = Response::new(body.into());
    *r.status_mut() = StatusCode::from_u16(status).unwrap();
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
    r
}

struct TestEnv {
    _temp: TempDir,
    state: CoreState,
    admin: String,
    user: String,
    app: Router,
}

async fn test_env() -> TestEnv {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::for_test(temp.path());
    let state = CoreState::init_with_paths(paths).await.unwrap();
    let admin_id: i64 = sqlx::query(
        "INSERT INTO users (username, password_hash, is_admin) VALUES ('admin', 'x', 1)",
    )
    .execute(&state.sqlite)
    .await
    .unwrap()
    .last_insert_rowid();
    let user_id: i64 = sqlx::query(
        "INSERT INTO users (username, password_hash, is_admin) VALUES ('user', 'x', 0)",
    )
    .execute(&state.sqlite)
    .await
    .unwrap()
    .last_insert_rowid();
    let admin = state.auth.create_session(admin_id, 30).await.unwrap();
    let user = state.auth.create_session(user_id, 30).await.unwrap();
    let app = crate::router(state.clone());
    TestEnv {
        _temp: temp,
        state,
        admin,
        user,
        app,
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Bytes) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes)
}

fn jbody(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(bytes)))
}

fn sample_paths(pattern: &str) -> String {
    pattern
        .replace("{movie_id}", "m1")
        .replace("{service_id}", "svc1")
        .replace("{filename}", "logo.png")
        .replace("{site}", "s1")
        .replace("{episode_id}", "e1")
        .replace("{series_id}", "sr1")
}

#[tokio::test]
async fn routes_all_61_auth_rbac_and_static_priority() {
    let env = test_env().await;
    let ownership: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contract/crate_route_ownership.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let routes = ownership
        .get("rexhub-media")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(routes.len(), 63);
    let mut seen = HashSet::new();
    for r in routes {
        let s = r.as_str().unwrap();
        assert!(seen.insert(s.to_string()));
        let (method, path) = s.split_once(' ').unwrap();
        let mut uri = sample_paths(path);
        match path {
            "/api/media/cover-proxy" | "/api/media/stream-proxy" => {
                uri.push_str("?url=https://example.com/a.jpg");
            }
            "/api/media/moreplay-proxy" => {
                uri.push_str("?key=12345678");
            }
            "/api/shortdrama/search" | "/api/shortdrama/{site}/search" => {
                uri.push_str("?q=test");
            }
            "/api/shortdrama/{site}/rank" => {
                uri.push_str("?group=g&rank=r");
            }
            _ => {}
        }
        let body = if path == "/api/moreplay/test" || path == "/api/settings/moreplay" {
            Some(json!({}))
        } else {
            None
        };
        let (st, _, bytes) = call(&env.app, method, &uri, None, body).await;
        assert_eq!(
            st,
            StatusCode::UNAUTHORIZED,
            "{s}: {}",
            String::from_utf8_lossy(&bytes)
        );
        let detail = jbody(&bytes)
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if path.starts_with("/api/makers/")
            || path == "/api/moreplay/test"
            || (path == "/api/settings/moreplay" && method == "PUT")
            || path == "/api/settings/web-search"
        {
            assert_eq!(detail, "未登录", "{s}");
        } else {
            assert_eq!(detail, "登录已过期，请重新登录", "{s}");
        }
    }
    // Python 手动调用 require_session 的路由：缺少必填 query 时 FastAPI 先返回 422
    let (st_422, _, _) = call(&env.app, "GET", "/api/media/cover-proxy", None, None).await;
    assert_eq!(st_422, StatusCode::UNPROCESSABLE_ENTITY);
    let (st, _, _) = call(&env.app, "GET", "/api/not-a-real-route", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    for uri in ["/api/makers/rank", "/api/makers/image"] {
        let (st, _, b) = call(&env.app, "GET", uri, Some(&env.user), None).await;
        assert_ne!(st, StatusCode::UNAUTHORIZED);
        if st == StatusCode::UNPROCESSABLE_ENTITY {
            assert!(jbody(&b).get("errors").unwrap().is_array());
        }
    }
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/makers/latest?page=0",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(jbody(&b).get("errors").unwrap().is_array());

    for (method, uri, body) in [
        (
            "PUT",
            "/api/settings/moviepilot",
            Some(json!({"baseUrl":"http://x.test"})),
        ),
        ("POST", "/api/moviepilot/test", Some(json!({}))),
        (
            "PUT",
            "/api/settings/moreplay",
            Some(json!({"baseUrl":"http://x.test"})),
        ),
        ("POST", "/api/moreplay/test", Some(json!({}))),
        (
            "PUT",
            "/api/shortdrama/settings",
            Some(json!({"baseUrl":"http://x.test"})),
        ),
        ("POST", "/api/shortdrama/test", Some(json!({}))),
    ] {
        let (st, _, b) = call(&env.app, method, uri, Some(&env.user), body).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{method} {uri}: {}",
            String::from_utf8_lossy(&b)
        );
        assert_eq!(jbody(&b)["detail"], "需要管理员权限");
    }

    // Static settings/search handlers win and do not get interpreted as a {site} parameter.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/settings",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    assert_eq!(jbody(&b)["data"]["configured"], json!(false));
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/search",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(jbody(&b).get("errors").is_some());

    // 422 from body validation preserves top-level errors.
    let (st, _, b) = call(
        &env.app,
        "POST",
        "/api/moviepilot/download",
        Some(&env.user),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(jbody(&b).get("errors").unwrap().is_array());
}

#[tokio::test]
async fn makers_service_and_http_shapes_regions_browse_and_image() {
    let avdb = MockServer::spawn(|req| {
        let ok = |data: Value| okj(json!({"code": 0, "message": "ok", "data": data}));
        match req.path.as_str() {
            "/api/v1/javdb/rankings" => {
                let cat = req.q("type").unwrap_or("0");
                ok(json!({"movies": [{"id": format!("{cat}-1"), "number": "ABC-1", "title": "片A", "cover_url": "https://img/a.jpg", "duration": 95}]}))
            }
            "/api/v1/javdb/movies/tags" => {
                assert_eq!(req.q("type"), Some("1"));
                assert_eq!(req.q("main_filter"), Some("c1,c2"));
                assert_eq!(req.q("year"), Some("2024"));
                ok(json!({"movies": [
                    {"id":"a1","number":"A-1","title":"甲","release_date":"2024-01-01"},
                    {"id":"a2","number":"A-2","title":"乙","thumb_url":"https://img/t.jpg"}
                ]}))
            }
            "/api/v1/javdb/tags" => ok(json!({"categories": [
                {"id":"main","name":"基本","type":"0","tags":[{"id":"c1","name":"可播放"}]},
                {"id":"main1","name":"基本1","type":"1","tags":[{"id":"z","name":"标签Z"}]},
                {"id":"year","name":"年份","type":"0","tags":[{"id":"y2024","name":"2024"},{"id":"y2005","name":"2005"}]}
            ]})),
            "/api/v1/img-proxy/" => text_resp(200, "application/octet-stream", vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10, 1, 2]),
            "/api/v1/articles/torrents" => ok(json!([
                {"id":1,"number":"ABC-1","title":"t","website":"s","size_bytes":1024,"download_url":"magnet:x","post_time":"2024-01-01","seeders":5},
                {"id":2,"number":"ABC-10","title":"t10","website":"s","size_bytes":1024,"download_url":"magnet:y"}
            ])),
            _ => ok(json!({"makers": [], "movies": []})),
        }
    }).await;
    let env = test_env().await;
    env.state
        .settings
        .put(
            "avdb",
            json!({"enabled": true, "baseUrl": avdb.base, "apiKey": "k", "timeoutSec": 10}),
        )
        .await
        .unwrap();
    let svc = MediaService::new(env.state.clone());

    let rank = svc
        .fetch_rank(&json!({"category":"0","period":"weekly"}))
        .await
        .unwrap();
    assert_eq!(rank["categoryLabel"], "有码");
    assert_eq!(rank["periodLabel"], "周榜");
    assert_eq!(rank["items"][0]["id"], "0-1");
    assert_eq!(rank["items"][0]["duration"], 95);
    let unsupported = svc
        .fetch_rank(&json!({"category":"4","period":"monthly"}))
        .await
        .unwrap();
    assert_eq!(unsupported["supported"], false);
    assert_eq!(unsupported["categoryLabel"], "动漫");

    let mut labels = Vec::new();
    for c in ["0", "1", "2", "3", "4"] {
        let tags = svc.fetch_tags(&json!({"category":c})).await.unwrap();
        labels.push(tags["categoryLabel"].as_str().unwrap().to_string());
    }
    assert_eq!(labels, vec!["有码", "无码", "欧美", "FC2", "动漫"]);
    let tags0 = svc.fetch_tags(&json!({"category":"0"})).await.unwrap();
    assert_eq!(tags0["categories"].as_array().unwrap().len(), 2);

    let browse = svc.fetch_browse(&json!({
        "category":"1", "group":"main", "tag_id":"", "tag_ids":"c1, c2, ", "actor_id":"", "year":"2024",
        "main_filter":"", "month":"", "duration":"", "maker_id":"", "director_id":"", "list_id":"",
        "publisher_id":"", "series_id":"", "series_type":"", "sort_by":"", "order_by":"", "page":1, "limit":2
    })).await.unwrap();
    assert_eq!(browse["items"].as_array().unwrap().len(), 2);
    assert_eq!(browse["hasMore"], true);
    assert_eq!(browse["group"], "main");
    assert_eq!(browse["tagId"], "");

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/makers/browse?category=1&group=main&tag_ids=c1,c2&year=2024&limit=2",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let raw = jbody(&b);
    assert_eq!(raw["hasMore"], true);
    assert!(raw.get("data").is_none(), "makers routes return bare dicts");

    let years = svc_fetch_years_via_route(&env.app, &env.user).await;
    assert_eq!(years, json!(["2024"]));

    let (st, headers, b) = call(
        &env.app,
        "GET",
        &format!(
            "/api/makers/image?url={}",
            urlencoding_encode("https://cdn.example/cover.jpg")
        ),
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=86400"
    );
    assert_eq!(&b[..4], b"\x89PNG");

    let torrents = env.app.clone();
    let (st, _, b) = call(
        &torrents,
        "GET",
        "/api/makers/torrents?keyword=ABC-1&exact=true",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["total"], 1);
    avdb.finish().await;
}

fn urlencoding_encode(s: &str) -> String {
    crate::util::quote_component(s)
}

async fn svc_fetch_years_via_route(app: &Router, token: &str) -> Value {
    let (st, _, b) = call(app, "GET", "/api/makers/years", Some(token), None).await;
    assert_eq!(st, StatusCode::OK);
    jbody(&b)["years"].clone()
}

fn mp_item(id: i64, title: &str) -> Value {
    json!({"media_source":"themoviedb", "tmdb_id": id, "title": title, "type":"电影", "vote_average": 7.5})
}

#[tokio::test]
async fn moviepilot_tmdb_exact_high_popularity_paged_credits_fallback_and_lists() {
    let mp = MockServer::spawn(|req| match req.path.as_str() {
        "/3/search/person" => {
            let q = req.q("query").unwrap_or("");
            if q == "不存在的人XYZ" { return okj(json!({"results": []})); }
            assert_eq!(q, "山田 太郎");
            okj(json!({"results": [
                {"id": 40, "name": "山田太郎子", "popularity": 50.0},
                {"id": 41, "name": "山田太郎", "popularity": 10.0},
                {"id": 42, "name": "山田太郎", "popularity": 90.0, "also_known_as": ["山田 太郎"]}
            ]}))
        }
        "/api/v1/douban/person/d1" => okj(json!({"success": true, "data": {"name": "山田 太郎", "gender": 2, "also_known_as": ["别名A"]}})),
        "/api/v1/tmdb/person/42" => okj(json!({"success": true, "data": {"name": "山田太郎", "gender": 2, "known_for_department": "Acting", "also_known_as": ["别名A"]}})),
        "/api/v1/tmdb/person/credits/42" => {
            let page = req.q("page").unwrap_or("1");
            let mut items = Vec::new();
            if page == "1" {
                for i in 1..=24 { items.push(mp_item(i, &format!("作品{i}"))); }
            } else if page == "2" {
                for i in 1..=4 { items.push(mp_item(i, &format!("重复{i}"))); }
                items.push(mp_item(25, "作品25"));
            }
            okj(json!({"success": true, "data": items}))
        }
        "/api/v1/bangumi/person/b1" => okj(json!({"success": true, "data": {"name": "不存在的人XYZ", "gender": 1}})),
        "/api/v1/bangumi/person/credits/b1" => okj(json!({"success": true, "data": [mp_item(88, "回退作品")]})),
        "/api/v1/media/search" => {
            let title = req.q("title").unwrap_or("");
            let id = if title == "第一" { 101 } else { 102 };
            okj(json!({"success": true, "data": [mp_item(id, title), mp_item(id, title)]}))
        }
        "/api/v1/discover/tmdb_movies" => okj(json!({"success": true, "data": [mp_item(7, "探索A"), mp_item(7, "探索A重复")]})),
        "/api/v1/media/123" => okj(json!({"success": true, "data": {"title": "详情片", "genres": [{"name":"剧情"}], "actors": [{"id":1,"name":"演员甲"}]}})),
        "/api/v1/user/" => okj(json!({"success": true, "data": [1, 2]})),
        _ => okj(json!({"success": false, "message": format!("unexpected {}", req.path)})),
    }).await;

    let env = test_env().await;
    let base = mp.base.clone();
    // Settings roundtrip, secret masking and admin RBAC.
    let (st, _, b) = call(
        &env.app,
        "PUT",
        "/api/settings/moviepilot",
        Some(&env.admin),
        Some(json!({
            "enabled": true, "baseUrl": base, "apiKey": "mp-secret", "timeoutSec": 20, "note": "n"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let settings_body = jbody(&b);
    assert_eq!(settings_body["message"], "saved");
    assert_eq!(settings_body["data"]["hasApiKey"], true);
    assert!(settings_body["data"].get("apiKey").is_none());

    let (st, _, b) = call(
        &env.app,
        "POST",
        "/api/moviepilot/test",
        Some(&env.admin),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["ok"], true);
    assert_eq!(jbody(&b)["data"]["userCount"], 2);

    env.state
        .settings
        .put("tmdb", json!({"apiKey": "tmdb-key", "baseUrl": base}))
        .await
        .unwrap();
    let svc = MediaService::new(env.state.clone());

    // Non-TMDB credits resolve by exact name (prefer exact over high-popularity partial) and fetch all pages.
    let credits = svc
        .mp_person_credits(&json!({"source":"douban", "ident":"d1", "page": 2}))
        .await
        .unwrap_or_else(|e| {
            panic!(
                "err {e:?} calls {:?}",
                mp.calls()
                    .iter()
                    .map(|r| format!("{} {:?}", r.path, r.query))
                    .collect::<Vec<_>>()
            )
        });
    assert_eq!(
        credits["personId"],
        "d1",
        "calls: {:?}",
        mp.calls()
            .iter()
            .map(|r| r.path.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(credits["page"], 1);
    assert_eq!(credits["hasMore"], false);
    assert_eq!(credits["items"].as_array().unwrap().len(), 25);
    let page_calls: Vec<String> = mp
        .calls()
        .iter()
        .filter(|r| r.path == "/api/v1/tmdb/person/credits/42")
        .map(|r| r.q("page").unwrap_or("").to_string())
        .collect();
    assert_eq!(page_calls, vec!["1", "2"]);

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/person?source=douban&id=d1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let person = jbody(&b);
    assert_eq!(person["data"]["source"], "tmdb");
    assert_eq!(person["data"]["id"], "42");
    assert_eq!(person["data"]["department"], "演员");

    // TMDB has no match -> falls back to original Bangumi endpoints.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/person?source=bangumi&id=b1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["source"], "bangumi");
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/person/credits?source=bangumi&id=b1&page=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["items"][0]["id"], "88");

    // Chinese comma separated media search merges and dedupes.
    let (st, _, b) = call(&env.app, "GET", "/api/moviepilot/media-search?source=tmdb&keyword=%E7%AC%AC%E4%B8%80%EF%BC%8C%E7%AC%AC%E4%BA%8C", Some(&env.user), None).await;
    assert_eq!(st, StatusCode::OK);
    let ms = jbody(&b);
    assert_eq!(ms["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(ms["data"]["keyword"], "第一，第二");

    // fetch_media_list returns a bare array and dedupes; HTTP list wraps it.
    let list = svc
        .fetch_media_list(&json!({"path":"discover/tmdb_movies", "params":{"page":"1"}}))
        .await
        .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/list?path=discover/tmdb_movies&page=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["total"], 1);
    let (st, _, _) = call(
        &env.app,
        "GET",
        "/api/moviepilot/list?path=evil/path",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/detail?source=tmdb&id=123&mediaType=movie",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["title"], "详情片");
    let mp_detail_ai = svc
        .mp_detail(&json!({"source":"tmdb","ident":"123","media_type":"movie"}))
        .await
        .unwrap();
    assert_eq!(mp_detail_ai["title"], "详情片");
    mp.finish().await;
}

#[tokio::test]
async fn moviepilot_pt_merge_download_and_status() {
    let mp = MockServer::spawn(|req| match req.path.as_str() {
        "/api/v1/search/title" => {
            let page = req.q("page").unwrap_or("1");
            if page != "1" { return okj(json!({"success": true, "data": []})); }
            okj(json!({"success": true, "data": [
                {"torrent_info": {"title":"Movie 2024 1080p", "site_name":"站A", "size":1000, "seeders":5, "volume_factor":"普通", "enclosure":"https://x/a.torrent"}, "media_info": {"title":"Movie"}},
                {"torrent_info": {"title":"Movie-2024-1080p", "site_name":"站B", "size":1000, "seeders":9, "volume_factor":"免费", "enclosure":"https://x/b.torrent"}, "media_info": {"title":"Movie"}}
            ]}))
        }
        "/api/v1/download" | "/api/v1/download/" => {
            if req.method == "POST" { okj(json!({"success": true, "data": {"download_id": "hash-abc"}})) }
            else { okj(json!({"success": true, "data": [{"hash":"hash-abc", "title":"Movie 2024", "state":"downloading", "progress": 42.5}]})) }
        }
        _ => okj(json!({"success": true, "data": []})),
    }).await;
    let env = test_env().await;
    env.state
        .settings
        .put(
            "moviepilot",
            json!({"enabled": true, "baseUrl": mp.base, "apiKey": "k", "timeoutSec": 10}),
        )
        .await
        .unwrap();
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/search?keyword=Movie",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let search = jbody(&b);
    assert_eq!(
        search["data"]["total"], 1,
        "punctuation-normalized titles merge"
    );
    let item = &search["data"]["items"][0];
    assert_eq!(item["seeders"], 9);
    assert_eq!(item["volumeFactor"], "免费");
    assert_eq!(item["sites"].as_array().unwrap().len(), 2);
    let key = item["downloadKey"].as_str().unwrap();
    let (st, _, b) = call(&env.app, "POST", "/api/moviepilot/download", Some(&env.user), Some(json!({
        "key": key, "source": "tmdb", "mediaId": "123", "title": "Movie 2024", "mediaType": "movie"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    assert_eq!(jbody(&b)["data"]["downloadId"], "hash-abc");
    let post_body = mp
        .calls()
        .into_iter()
        .find(|r| r.method == "POST")
        .map(|r| r.json())
        .unwrap();
    assert_eq!(post_body["media_in"]["tmdb_id"], 123);
    assert_eq!(
        post_body["torrent_in"]["site_name"], "站B",
        "free candidate wins over seeders"
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moviepilot/download/status?downloadId=hash-abc",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["progress"], 42.5);
    mp.finish().await;
}

#[tokio::test]
async fn moreplay_settings_sites_ndjson_and_aggregate_streams() {
    let base_slot = Arc::new(StdMutex::new(String::new()));
    let slot2 = base_slot.clone();
    let mp = MockServer::spawn(move |req| {
        let base = slot2.lock().unwrap().clone();
        if req.path == "/t4/config.json" {
            return okj(json!({"sites": [
                {"api": format!("{base}/t4/vod?site=s1"), "searchable": true, "name": "源A"},
                {"api": format!("{base}/t4/vod?site=hidden"), "searchable": true, "name": "不可搜"}
            ]}));
        }
        if req.path == "/bridge/catalog" {
            return okj(json!({"sites": [{"id":"s1","searchable":true,"utility":false,"status":"ready"}, {"id":"hidden","searchable":false}]}));
        }
        if req.path == "/t4/vod" {
            if req.q("play") == Some("tok1") {
                return okj(json!({"url": format!("{base}/video.mp4"), "header": {"Cookie": "pan=abc"}}));
            }
            if req.q("ac") == Some("detail") {
                return okj(json!({"list": [{"vod_id":"v1", "vod_name":"测试片", "vod_play_from":"夸克", "vod_play_url":"第1集$tok1"}]}));
            }
            return okj(json!({"list": [{"vod_id":"v1", "vod_name":"测试片", "vod_year":"2024"}]}));
        }
        okj(json!({}))
    }).await;
    *base_slot.lock().unwrap() = mp.base.clone();

    let env = test_env().await;
    let (st, _, b) = call(
        &env.app,
        "PUT",
        "/api/settings/moreplay",
        Some(&env.admin),
        Some(json!({
            "enabled": true, "baseUrl": mp.base, "timeoutSec": 15, "searchSites": ["s1", "s1"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    assert_eq!(jbody(&b)["data"]["searchSite"], "s1");
    assert_eq!(
        jbody(&b)["data"]["searchSites"].as_array().unwrap().len(),
        1
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moreplay/sites",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["sites"].as_array().unwrap().len(), 1);
    assert_eq!(jbody(&b)["data"]["sites"][0]["id"], "s1");

    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/media/moreplay/streams/live?title=%E6%B5%8B%E8%AF%95%E7%89%87&year=2024",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "application/x-ndjson");
    assert_eq!(h.get("x-accel-buffering").unwrap(), "no");
    let text = String::from_utf8(b.to_vec()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    for line in &lines {
        let v: Value = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), *line, "compact NDJSON");
    }
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["type"], "site");
    assert_eq!(first["site"], "源A");
    assert_eq!(first["siteId"], "s1");
    assert_eq!(first["streams"][0]["kind"], "moreplay");
    assert_eq!(first["streams"][0]["playable"], true);
    assert!(
        first["streams"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with("/api/media/moreplay-proxy?key=")
    );
    let last: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(last, json!({"type":"done", "tried":["源A"]}));

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/media/moreplay/streams?title=%E6%B5%8B%E8%AF%95%E7%89%87&year=2024",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let agg = jbody(&b);
    assert_eq!(agg["total"], 1);
    assert_eq!(agg["addons"], 1);
    assert!(agg.get("data").is_none());

    // Expired / unknown proxy key -> 404 with Python detail.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/media/moreplay-proxy?key=1234567890123456",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(jbody(&b)["detail"], "片源已过期，请重新加载");
    mp.finish().await;
}

#[tokio::test]
async fn shortdrama_stream_key_tokens_m3u8_brand_and_legacy_routes() {
    let env = test_env().await;
    let svc1 = MediaService::new(env.state.clone());
    let svc2 = MediaService::new(env.state.clone());
    let (k1, k2) = tokio::join!(svc1.inner.stream_key(), svc2.inner.stream_key());
    let k1 = k1.unwrap();
    let k2 = k2.unwrap();
    assert!(k1.len() >= 32);
    assert_eq!(
        k1, k2,
        "cross-instance stream.key is reused, never overwritten"
    );
    let key_path = env.state.paths.rexhub_data_dir.join("stream.key");
    assert_eq!(std::fs::read(&key_path).unwrap(), k1);
    assert_eq!(
        std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let token = svc1.inner.sign_shortdrama_token("user-7").await.unwrap();
    assert_eq!(
        svc2.inner
            .verify_shortdrama_token(&token)
            .await
            .unwrap()
            .as_deref(),
        Some("user-7")
    );
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap_or('0');
    tampered.push(if last == '0' { '1' } else { '0' });
    assert!(
        svc2.inner
            .verify_shortdrama_token(&tampered)
            .await
            .unwrap()
            .is_none()
    );
    let expired = rexhub_text::stream::sign_stream_token_with(
        "user-7",
        &k1,
        crate::util::now_secs_f64() - 7.0 * 3600.0,
    );
    assert!(
        svc2.inner
            .verify_shortdrama_token(&expired)
            .await
            .unwrap()
            .is_none()
    );

    let brand_dir = env.state.paths.root.join("web/public/brand/drama");
    std::fs::create_dir_all(&brand_dir).unwrap();
    std::fs::write(brand_dir.join("hongguo.png"), b"PNGDATA").unwrap();
    std::fs::write(brand_dir.join("UPPER.png"), b"UPPER").unwrap();
    std::fs::write(env.state.paths.root.join("web/secret.png"), b"SECRET").unwrap();

    let hub_base_slot = Arc::new(StdMutex::new(String::new()));
    let slot = hub_base_slot.clone();
    let mock = MockServer::spawn(move |req| {
        let base = slot.lock().unwrap().clone();
        match req.path.as_str() {
            "/api/sources" => okj(json!({"sources": [{"id":"hongguo", "name":"红果", "tier":"serious", "enabled":true}]})),
            "/api/play" => okj(json!({"url": format!("{base}/api/play/ep1/index.m3u8")})),
            "/api/play/ep1/index.m3u8" => text_resp(200, "text/plain", "#EXTM3U\n#EXTINF:4.0,第一段\nseg0.ts\n#EXT-X-ENDLIST\n"),
            "/api/search" => okj(json!({"items": [{"id":"d1", "name":"短剧甲", "pic":"/pic.jpg", "remarks":"全12集"}], "hasMore": false})),
            "/api/health" => okj(json!({"name":"Hub", "version":"1.0"})),
            "/v1/catalog" => okj(json!({"items": [{"id":"l1", "title":"旧源剧", "total": 8}], "hasMore": true})),
            _ => okj(json!({})),
        }
    }).await;
    *hub_base_slot.lock().unwrap() = mock.base.clone();

    let services = json!([
        {"id":"drama-hub", "name":"聚合短剧", "api_base": mock.base, "url":"", "source_kind":"shortdrama", "protocol":"drama-hub", "enabled":true},
        {"id":"legacy1", "name":"旧短剧", "api_base": mock.base, "url":"", "source_kind":"shortdrama", "enabled":true}
    ]);
    env.state
        .json
        .write_value(
            &env.state.paths.rexhub_data_dir.join("services.json"),
            &services,
        )
        .unwrap();

    // Token-only stream access, HLS proxy URL signing and VOD normalization.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/hongguo/episodes/ep1/play",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let play = jbody(&b);
    assert_eq!(play["kind"], "hls");
    let play_url = play["url"].as_str().unwrap();
    let parsed = url::Url::parse(play_url).unwrap();
    let stream_uri = format!("{}?{}", parsed.path(), parsed.query().unwrap_or(""));
    let (st, headers, body) = call(&env.app, "GET", &stream_uri, None, None).await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "application/vnd.apple.mpegurl; charset=utf-8"
    );
    let playlist = String::from_utf8(body.to_vec()).unwrap();
    assert!(playlist.contains("#EXT-X-PLAYLIST-TYPE:VOD"), "{playlist}");
    assert!(
        playlist.contains("/api/shortdrama/hongguo/episodes/ep1/stream?sub="),
        "{playlist}"
    );
    assert!(
        playlist.contains("token="),
        "rewritten segment URLs carry signed token: {playlist}"
    );
    assert!(
        !playlist.contains("seg0.ts\n"),
        "relative segment should be rewritten"
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        &format!("{stream_uri}&sub=https%3A%2F%2Fevil.example%2Fa.ts"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(jbody(&b)["detail"], "非法播放地址");

    // Invalid stream token cannot bypass session auth.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/hongguo/episodes/ep1/stream?token=bad.token.sig",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(jbody(&b)["detail"], "登录已过期，请重新登录");

    // Brand static file and traversal/regex rejection.
    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/brand/hongguo.png",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(&b[..], b"PNGDATA");
    for uri in [
        "/api/shortdrama/brand/UPPER.png",
        "/api/shortdrama/brand/..%2fsecret.png",
        "/api/shortdrama/brand/missing.png",
    ] {
        let (st, _, b) = call(&env.app, "GET", uri, Some(&env.user), None).await;
        assert_ne!(st, StatusCode::OK, "{uri} must not leak files");
        assert!(!b.windows(6).any(|w| w == b"SECRET"));
    }

    // Legacy non-hub site still works and wraps DramaPage fields.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/legacy1/catalog?page=1&limit=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let page = jbody(&b);
    assert_eq!(page["site"], "legacy1");
    assert_eq!(page["items"][0]["episodeCount"], 8);
    assert_eq!(page["nextPage"], 0);

    // Global static search route hits drama-hub tier search, not a site literally named search.
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/search?q=%E7%9F%AD",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["items"][0]["id"], "d1");

    // Settings probe + PUT writes services.json and clears caches.
    let (st, _, b) = call(
        &env.app,
        "POST",
        "/api/shortdrama/test",
        Some(&env.admin),
        Some(json!({"baseUrl": mock.base})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["siteCount"], 1);
    let (st, _, b) = call(
        &env.app,
        "PUT",
        "/api/shortdrama/settings",
        Some(&env.admin),
        Some(json!({"baseUrl": mock.base, "enabled": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["message"], "saved");

    mock.finish().await;
}

#[tokio::test]
async fn services_media_proxy_streams_content_and_guards_paths() {
    let mock = MockServer::spawn(|req| {
        if req.path == "/logo.png" {
            text_resp(200, "image/png", b"LOGO".to_vec())
        } else {
            text_resp(404, "text/plain", b"missing".to_vec())
        }
    })
    .await;
    let env = test_env().await;
    env.state
        .json
        .write_value(
            &env.state.paths.rexhub_data_dir.join("services.json"),
            &json!([
                {"id":"svc-media", "api_base": mock.base, "enabled": true}
            ]),
        )
        .unwrap();
    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/services/svc-media/media?path=%2Flogo.png",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(&b[..], b"LOGO");
    assert_eq!(
        h.get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=86400"
    );
    let (st, _, _) = call(
        &env.app,
        "GET",
        "/api/services/svc-media/media?path=..%2Fsecret",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        &env.app,
        "GET",
        "/api/services/nope/media?path=%2Flogo.png",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    mock.finish().await;
}

struct StreamDropGuard(Option<oneshot::Sender<()>>);
impl Drop for StreamDropGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

#[tokio::test]
async fn stream_and_cover_proxy_range_ssrf_content_type_and_disconnect() {
    let target_base_slot = Arc::new(StdMutex::new(String::new()));
    let tslot = target_base_slot.clone();
    let target = MockServer::spawn(move |req| match req.path.as_str() {
        "/range" => {
            assert_eq!(
                req.headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
                Some("bytes=0-9")
            );
            let mut r = text_resp(206, "video/mp4", b"0123456789".to_vec());
            r.headers_mut()
                .insert("content-range", HeaderValue::from_static("bytes 0-9/100"));
            r.headers_mut()
                .insert("content-length", HeaderValue::from_static("10"));
            r
        }
        "/html" => text_resp(
            200,
            "text/html; charset=utf-8",
            b"<html>bad</html>".to_vec(),
        ),
        "/redir" => {
            let dst = tslot.lock().unwrap().clone();
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::FOUND;
            r.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("{dst}/cookie-check")).unwrap(),
            );
            r
        }
        "/cookie-check" => {
            assert!(
                req.headers.get(header::COOKIE).is_none(),
                "cross-host redirect strips Cookie"
            );
            assert!(
                req.headers.get(header::REFERER).is_none(),
                "cross-host redirect strips Referer"
            );
            text_resp(200, "video/mp4", b"ok-body".to_vec())
        }
        _ => text_resp(200, "application/json", b"not-video".to_vec()),
    })
    .await;
    *target_base_slot.lock().unwrap() = target.base.clone();

    let env = test_env().await;
    let state = &env.state;
    // Range + 206 passthrough with explicit test-only allow_private argument (no set_var).
    let mut range_hdr = HeaderMap::new();
    range_hdr.insert(header::RANGE, HeaderValue::from_static("bytes=0-9"));
    let range_str = range_hdr.get(header::RANGE).unwrap().to_str().ok();
    let resp = crate::proxy::proxy_media_stream(
        state,
        &format!("{}/range", target.base),
        &[],
        "",
        range_str,
        true,
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get("content-range").unwrap(),
        "bytes 0-9/100"
    );
    assert!(resp.headers().contains_key(header::ACCEPT_RANGES));
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"0123456789");

    // Default production SSRF path rejects loopback on both public handlers.
    let (st, _, b) = call(
        &env.app,
        "GET",
        &format!(
            "/api/media/stream-proxy?url={}",
            urlencoding_encode(&format!("{}/range", target.base))
        ),
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&b)
    );
    assert_eq!(jbody(&b)["detail"], "片源地址不安全");
    let (st, _, b) = call(
        &env.app,
        "GET",
        &format!(
            "/api/media/cover-proxy?url={}",
            urlencoding_encode(&format!("{}/range", target.base))
        ),
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(jbody(&b)["detail"], "不支持代理内网地址");

    // Non-media content type is rejected before streaming.
    let err = match crate::proxy::proxy_media_stream(
        state,
        &format!("{}/html", target.base),
        &[],
        "",
        None,
        true,
    )
    .await
    {
        Ok(_) => panic!("text/html must be rejected"),
        Err(e) => e,
    };
    assert_eq!(err.status, StatusCode::BAD_GATEWAY);
    assert!(err.detail_str().unwrap().contains("片源返回的不是音视频流"));

    // Cross-host redirect from localhost -> 127.0.0.1 strips Cookie/Referer and streams body.
    let src_url = format!(
        "http://localhost:{}/redir",
        target.base.trim_start_matches("http://127.0.0.1:")
    );
    let extra = vec![
        ("Cookie".into(), "secret=1".into()),
        ("Referer".into(), "https://private.local/".into()),
    ];
    let resp = crate::proxy::proxy_media_stream(state, &src_url, &extra, "", None, true)
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"ok-body");

    // Cover proxy sniffs/accepts images, rejects non-images with 415 and oversized with 413.
    let cover_png = MockServer::spawn(|req| match req.path.as_str() {
        "/img" => text_resp(
            200,
            "text/plain",
            vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10, 1],
        ),
        "/notimg" => text_resp(200, "text/plain", b"plain text not image".to_vec()),
        "/big" => text_resp(200, "image/png", vec![1u8; 8 * 1024 * 1024 + 1]),
        _ => text_resp(404, "text/plain", b"404".to_vec()),
    })
    .await;
    let (st, h, _) = {
        let r =
            crate::proxy::fetch_cover_response(&format!("{}/img", cover_png.base), 0, true).await;
        (r.status(), r.headers().clone(), ())
    };
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "image/png");
    let r =
        crate::proxy::fetch_cover_response(&format!("{}/notimg", cover_png.base), 0, true).await;
    assert_eq!(r.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let r = crate::proxy::fetch_cover_response(&format!("{}/big", cover_png.base), 0, true).await;
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // Slow endless stream: dropping downstream body closes/releases upstream body stream.
    let (drop_tx, drop_rx) = oneshot::channel::<()>();
    let drop_slot = Arc::new(StdMutex::new(Some(drop_tx)));
    let slow = MockServer::spawn(move |_| {
        let guard = StreamDropGuard(drop_slot.lock().unwrap().take());
        let s = async_stream::stream! {
            let _guard = guard;
            yield Ok::<Bytes, std::io::Error>(Bytes::from(vec![7u8; 4096]));
            futures::future::pending::<()>().await;
        };
        text_resp(200, "video/mp4", Body::from_stream(s))
    })
    .await;
    let resp = crate::proxy::proxy_media_stream(
        state,
        &format!("{}/slow", slow.base),
        &[],
        "",
        None,
        true,
    )
    .await
    .unwrap();
    let mut body = resp.into_body();
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(first.data_ref().is_some());
    drop(body);
    tokio::time::timeout(Duration::from_secs(3), drop_rx)
        .await
        .expect("upstream body dropped after downstream disconnect")
        .unwrap();

    target.finish().await;
    cover_png.finish().await;
    slow.finish().await;
}

#[test]
fn shortdrama_token_and_playlist_golden_vectors_match() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../contract/shortdrama_stream_vectors.json"
    ))
    .unwrap();
    for tv in vectors["token_vectors"].as_array().unwrap() {
        let input = &tv["input"];
        let key = hex::decode(input["key_hex"].as_str().unwrap()).unwrap();
        let uid = crate::util::py_str(input.get("user_id"));
        if let (Some(expected_token), Some(sign_time)) =
            (tv["expected_token"].as_str(), input["sign_time"].as_f64())
        {
            let token = rexhub_text::stream::sign_stream_token_with(&uid, &key, sign_time);
            assert_eq!(token, expected_token, "{}", tv["label"]);
        }
        assert_eq!(
            rexhub_text::stream::verify_stream_token_with(
                input["verify_token"].as_str(),
                &key,
                input["verify_time"].as_f64().unwrap()
            )
            .as_deref(),
            tv["expected"].as_str()
        );
    }
    for mv in vectors["m3u8_vectors"].as_array().unwrap() {
        let i = &mv["input"];
        let base_target = if i["sub"].as_str().unwrap_or("").is_empty() {
            i["default_play_url"].as_str().unwrap()
        } else {
            i["sub"].as_str().unwrap()
        };
        let hub_base = i["hub_base"].as_str().unwrap();
        let ep = i["episode_id"].as_str().unwrap();
        let tok = i["token_query"].as_str().unwrap();
        let rewritten = rexhub_text::stream::rewrite_playlist(
            i["text"].as_str().unwrap(),
            base_target,
            |abs| {
                rexhub_text::stream::default_sub_url(
                    hub_base,
                    i["site"].as_str().unwrap(),
                    ep,
                    abs,
                    tok,
                )
            },
        );
        let mut data = rewritten.into_bytes();
        let len_s = data.len().to_string();
        if let Some(n) = rexhub_text::stream::hls_with_vod_type(&data, Some(&len_s)) {
            data = n;
        }
        assert_eq!(
            String::from_utf8(data).unwrap(),
            mv["expected"].as_str().unwrap(),
            "{}",
            mv["label"]
        );
    }
}

#[tokio::test]
async fn makers_extended_public_methods_and_detail_aggregation() {
    let avdb = MockServer::spawn(|req| {
        let ok = |data: Value| okj(json!({"code": 0, "data": data}));
        match req.path.as_str() {
            "/api/v1/javdb/search" => match req.q("type") {
                Some("maker") => ok(json!({"makers": [
                    {"id":"m-low", "name":"Idea Pocket", "videos_count": 10},
                    {"id":"m-best", "name":"Idea Pocket", "videos_count": 99},
                    {"id":"m-other", "name":"Other Studio", "videos_count": 500}
                ]})),
                Some("actor") => ok(json!({"actors": [{"id":"a1", "name":"演员", "movies_count":"7", "avatar_url":"https://img/a.jpg"}]})),
                _ => ok(json!({"movies": [{"id":"s1", "number":"SSIS-1", "title":"搜索片"}]})),
            },
            "/api/v1/javdb/movies/tags" => ok(json!({"movies": [{"id":"t1", "number":"IPX-1", "title":"片商片"}]})),
            "/api/v1/javdb/movies/d9" => ok(json!({
                "movie": {"id":"d9", "number":"IPX-9", "title":"详情", "cover_url":"https://img/c.jpg", "magnets_count": 1, "has_cnsub": true, "score": 4.5},
                "makers": [{"id":"mk1", "name":"片商"}], "actors": ["演员A"], "tags": [{"name":"剧情"}],
                "share_info": "去看 https://av.example/d9 谢谢", "has_preview_video": true,
                "preview_images": [{"thumb_url":"https://img/p1.jpg", "large_url":"https://img/p1-big.jpg"}]
            })),
            "/api/v1/javdb/movies/d9/magnets" => ok(json!({"magnets": [{"name":"mag", "magnet_url":"magnet:?xt=1", "size":"1024"}]})),
            "/api/v1/javdb/movies/d9/comment-resources" => ok(json!({"resources": [{"id":5, "resource_url":"ed2k://x", "size_bytes":10}]})),
            "/api/v1/articles/torrents" => ok(json!([
                {"id":1,"number":"IPX-9","title":"exact","size_bytes":100,"download_url":"u","seeders":3},
                {"id":2,"number":"IPX-90","title":"other","size_bytes":100,"download_url":"v","seeders":9}
            ])),
            "/api/v1/javdb/actors/ac1" => ok(json!({"actor": {"id":"ac1","name":"详情演员","videos_count":12,"height":"160"}, "tags":[{"id":"t","name":"标签","videos_count":4}]})),
            "/api/v1/javdb/javdb/makers/mk1" => ok(json!({})),
            "/api/v1/javdb/makers/mk1" => ok(json!({"maker":{"id":"mk1","name":"片商","videos_count":42}, "has_collected":true})),
            "/api/v1/javdb/lists/l1" => ok(json!({"list":{"id":"l1","name":"片单","movies_count":3}, "is_creator":true})),
            _ => ok(json!({})),
        }
    }).await;
    let env = test_env().await;
    env.state
        .settings
        .put(
            "avdb",
            json!({"enabled": true, "baseUrl": avdb.base, "apiKey": "k", "timeoutSec": 10}),
        )
        .await
        .unwrap();
    let svc = MediaService::new(env.state.clone());

    let found = svc
        .fetch_search(&json!({"q":"演员", "search_type":"actor"}))
        .await
        .unwrap();
    assert_eq!(
        found["items"][0],
        json!({"id":"a1","name":"演员","kind":"actor","count":7,"avatarUrl":"https://img/a.jpg"})
    );
    let ms = svc
        .fetch_movie_search(
            &json!({"q":"SSIS", "page":1, "limit":24, "cnsub":true, "filter_by":"all"}),
        )
        .await
        .unwrap();
    assert_eq!(ms["query"], "SSIS");
    assert_eq!(ms["items"][0]["id"], "s1");

    let mm = svc
        .fetch_maker_movies(&json!({"name":"Idea Pocket"}))
        .await
        .unwrap();
    assert_eq!(
        mm["makerId"], "m-best",
        "same-score tie chooses most videos"
    );
    assert_eq!(mm["items"][0]["id"], "t1");

    let detail = svc
        .fetch_movie_detail(&json!({"movie_id":"d9"}))
        .await
        .unwrap();
    assert_eq!(detail["number"], "IPX-9");
    assert_eq!(detail["hasCnsub"], true);
    assert_eq!(detail["shareUrl"], "https://av.example/d9");
    assert_eq!(detail["actors"][0]["name"], "演员A");
    assert_eq!(detail["tags"][0], "剧情");
    assert_eq!(detail["magnets"][0]["size"], "1024 MB");
    assert_eq!(detail["resources"].as_array().unwrap().len(), 1);
    assert_eq!(
        detail["avdbTorrents"].as_array().unwrap().len(),
        1,
        "exact number excludes IPX-90"
    );
    assert_eq!(detail["previews"][0]["large"], "https://img/p1-big.jpg");

    let actor = svc.inner.fetch_actor_detail("ac1").await.unwrap();
    assert_eq!(actor["height"], 160);
    let entity = svc
        .fetch_entity(&json!({"kind":"maker", "id":"mk1"}))
        .await
        .unwrap();
    assert_eq!(entity["videosCount"], 42);
    assert_eq!(entity["hasCollected"], true);
    let list = svc.fetch_list_detail(&json!({"id":"l1"})).await.unwrap();
    assert_eq!(list["isCreator"], true);

    let (st, _, _) = call(
        &env.app,
        "GET",
        "/api/makers/movie/d9/play-sources",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    avdb.finish().await;
}

#[tokio::test]
async fn shortdrama_legacy_site_dimensions_series_lists_rank_and_stream() {
    let mock = MockServer::spawn(|req| match req.path.as_str() {
        "/v1/categories" => okj(json!({"dimensions": [{"key":"theme", "title":"题材", "items":[{"id":"t1","title":"甜宠"},{"id":"","title":"空"}]}, {"key":"empty","items":[]}]})),
        "/v1/catalog" => okj(json!({"items": [{"id":"s1","title":"剧一","total":"20"}], "hasMore": true, "nextPage": 2})),
        "/v1/series/s1" => okj(json!({
            "id":"s1", "title":"剧一", "cover":"https://img/c.jpg", "total": 1, "finished": false,
            "episodes": [{"id":"e1", "title":"第1集", "episode": 1}]
        })),
        "/v1/episodes/e1/stream" => {
            assert!(req.q("id").is_none());
            text_resp(206, "video/mp4", b"chunk-data".to_vec())
        }
        _ => okj(json!({"items": []})),
    }).await;
    let env = test_env().await;
    env.state.json.write_value(&env.state.paths.rexhub_data_dir.join("services.json"), &json!([
        {"id":"leg", "name":"本地插件", "api_base": mock.base, "source_kind":"shortdrama", "enabled":true,
         "endpoints": {"shortdrama.catalog": "/v1/catalog", "shortdrama.detail": "/v1/series/{id}", "shortdrama.stream": "/v1/episodes/{id}/stream"},
         "ui": {"shortdrama": {"logo":"/logo.png"}}}
    ])).unwrap();

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/sites",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let site = &jbody(&b)["items"][0];
    assert_eq!(site["id"], "leg");
    assert_eq!(site["tier"], "serious");
    assert_eq!(
        site["ui"]["shortdrama"]["logo"],
        "/api/services/leg/media?path=%2Flogo.png"
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/categories",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["dimensions"].as_array().unwrap().len(), 1);
    assert_eq!(
        jbody(&b)["dimensions"][0]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/rank?group=default&rank=hot&page=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["items"][0]["id"], "s1");
    assert_eq!(jbody(&b)["nextPage"], 2);

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/lists",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["groups"][0]["ranks"].as_array().unwrap().len(), 2);

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/series/s1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["complete"], false);
    assert_eq!(jbody(&b)["episodes"][0]["id"], "e1");

    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/episodes/e1/stream",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "video/mp4");
    assert_eq!(h.get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(&b[..], b"chunk-data");

    // Disabled site reports 503 with exact Python message.
    env.state.json.write_value(&env.state.paths.rexhub_data_dir.join("services.json"), &json!([
        {"id":"leg", "name":"本地插件", "api_base": mock.base, "source_kind":"shortdrama", "enabled":false}
    ])).unwrap();
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/catalog",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(jbody(&b)["detail"].as_str().unwrap().contains("已停用"));
    mock.finish().await;
}

#[tokio::test]
async fn rich_regression_makers_cnsub_w_param_and_play_sources_fallback() {
    let avdb = MockServer::spawn(|req| {
        let ok = |data: Value| okj(json!({"code": 0, "data": data}));
        match req.path.as_str() {
            "/api/v1/javdb/search" => ok(json!({"movies": [
                {"id":"x1","number":"A-1","title":"字幕字段A","has_cnsub":false,"hasCnsub":true},
                {"id":"x2","number":"A-2","title":"字幕字段B","has_cnsub":"0","hasCnsub":true}
            ]})),
            "/api/v1/img-proxy/" => {
                text_resp(200, "application/octet-stream", b"\x89PNG\r\n\x1a\nDATA".to_vec())
            }
            "/api/v1/javdb/movies/m_ps" => ok(json!({
                "movie": {"id":"m_ps","number":"X-1","play_sources":[{"id":"ps_inner","name":"内层源"}]},
                "play_sources": []
            })),
            "/api/v1/javdb/movies/m_ps/play" => {
                assert_eq!(req.q("source_id"), Some("ps_inner"));
                ok(json!({"play_url": "https://cdn.example/inner.m3u8"}))
            }
            _ => ok(json!({})),
        }
    })
    .await;
    let env = test_env().await;
    env.state
        .settings
        .put(
            "avdb",
            json!({"enabled": true, "baseUrl": avdb.base, "apiKey": "k"}),
        )
        .await
        .unwrap();

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/makers/movie-search?q=cnsubedge&limit=2",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = jbody(&b)["items"].clone();
    assert_eq!(
        items[0]["hasCnsub"], true,
        "false or hasCnsub must use fallback"
    );
    assert_eq!(
        items[1]["hasCnsub"], false,
        "'0' string is truthy for 'or' then _bool('0') is False"
    );

    let (st, _, _) = call(
        &env.app,
        "GET",
        &format!(
            "/api/makers/image?url={}&w=0",
            urlencoding_encode("https://img.example/a.jpg")
        ),
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let img_calls: Vec<MockReq> = avdb
        .calls()
        .into_iter()
        .filter(|r| r.path == "/api/v1/img-proxy/")
        .collect();
    assert_eq!(img_calls.len(), 1);
    assert_eq!(
        img_calls[0].q("w"),
        Some(""),
        "httpx params w=None serializes as w= (empty value present)"
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/makers/movie/m_ps/play-sources",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ps = jbody(&b);
    assert_eq!(ps["total"], 1, "{ps}");
    assert_eq!(ps["streams"][0]["name"], "内层源");
    assert_eq!(ps["streams"][0]["url"], "https://cdn.example/inner.m3u8");
    avdb.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rich_regression_moreplay_completion_order_empty_label_and_catalog_404_json() {
    let base_slot = Arc::new(StdMutex::new(String::new()));
    let slot2 = base_slot.clone();
    let mp = MockServer::spawn(move |req| {
        let base = slot2.lock().unwrap().clone();
        if req.path == "/t4/config.json" {
            return okj(json!({"sites": [
                {"api": format!("{base}/t4/vod?site=s1"), "searchable": true, "name": "站一"}
            ]}));
        }
        if req.path == "/bridge/catalog" {
            return okj(json!({"sites": [{"id":"s1","searchable":true,"status":"ready"}]}));
        }
        if req.path == "/t4/vod" {
            if let Some(tok) = req.q("play") {
                if tok == "slow_tok" {
                    std::thread::sleep(Duration::from_millis(120));
                } else if tok == "fast_tok" {
                    std::thread::sleep(Duration::from_millis(10));
                }
                return okj(json!({"url": format!("{base}/{tok}.mp4")}));
            }
            if req.q("ac") == Some("detail") {
                return okj(json!({"list": [{
                    "vod_name": "测试剧",
                    "vod_play_from": "网盘A$$$$$$",
                    "vod_play_url": "第1集$slow_tok$$$ep1$fast_tok"
                }]}));
            }
            return okj(json!({"list": [{"vod_id":"v1","vod_name":"测试剧","vod_year":"2024"}]}));
        }
        okj(json!({}))
    })
    .await;
    *base_slot.lock().unwrap() = mp.base.clone();

    let mp2 = MockServer::spawn(|req| {
        if req.path == "/t4/config.json" {
            return okj(json!({"sites": [
                {"api": "http://127.0.0.1/t4/vod?site=z1", "searchable": true, "name": "被目录过滤站"}
            ]}));
        }
        if req.path == "/bridge/catalog" {
            return jresp(404, json!({"sites": []}));
        }
        okj(json!({}))
    })
    .await;

    let env = test_env().await;
    env.state
        .settings
        .put(
            "moreplay",
            json!({"enabled": true, "baseUrl": mp.base, "timeoutSec": 15, "searchSites": []}),
        )
        .await
        .unwrap();

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/media/moreplay/streams/live?title=%E6%B5%8B%E8%AF%95%E5%89%A7",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let text = String::from_utf8(b.to_vec()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(lines[0]["type"], "site");
    assert_eq!(lines[1]["type"], "site");
    // 两条线路并发解析，完成顺序受调度影响可能互换；只断言两条都到达且空 label 保持为空。
    let mut names: Vec<&str> = lines[..2]
        .iter()
        .map(|l| l["streams"][0]["name"].as_str().unwrap_or(""))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["", "网盘A"],
        "empty label must stay empty (not default 猫源)"
    );
    for line in &lines[..2] {
        let name = line["streams"][0]["name"].as_str().unwrap_or("");
        assert_eq!(line["streams"][0]["title"], format!("测试剧 · {name}"));
    }
    assert_eq!(lines[2], json!({"type": "done", "tried": ["站一"]}));

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/media/moreplay/streams?title=%E6%B5%8B%E8%AF%95%E5%89%A7",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let agg = jbody(&b);
    assert_eq!(agg["total"], 2);
    let mut agg_names: Vec<&str> = agg["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or(""))
        .collect();
    agg_names.sort_unstable();
    assert_eq!(agg_names, ["", "网盘A"]);

    // bridge/catalog returns HTTP 404 with a valid JSON body {"sites": []} -> Python still parses body and filters all
    env.state
        .settings
        .put(
            "moreplay",
            json!({"enabled": true, "baseUrl": mp2.base, "timeoutSec": 15}),
        )
        .await
        .unwrap();
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/moreplay/sites",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jbody(&b)["data"]["sites"], json!([]));

    mp.finish().await;
    mp2.finish().await;
}

#[tokio::test]
async fn rich_regression_shortdrama_counts_health_and_brand_headers() {
    let mock = MockServer::spawn(|req| match req.path.as_str() {
        "/api/health" => okj(json!({"ok": false, "message": "downstream degraded"})),
        "/api/sources" => {
            okj(json!({"sources": [{"id":"hongguo","name":"红果","tier":"serious"}]}))
        }
        "/api/category" => okj(json!({"items": [
            {"id":"neg","name":"负集数","episodeCount":-1,"remarks":"共30集"},
            {"id":"zero","name":"零集数","remarks":"共20集","episodeCount":0}
        ], "hasMore": false})),
        "/v1/catalog" => okj(json!({"items": [
            {"id":"l1","title":"零集数回退total","episodeCount":0,"total":40},
            {"id":"l2","title":"空串回退episode_count","episodeCount":"","episode_count":12}
        ]})),
        _ => okj(json!({})),
    })
    .await;
    let env = test_env().await;
    env.state.json.write_value(
        &env.state.paths.rexhub_data_dir.join("services.json"),
        &json!([
            {"id":"drama-hub","name":"聚合","api_base":mock.base,"source_kind":"shortdrama","protocol":"drama-hub","enabled":true},
            {"id":"leg","name":"插件","api_base":mock.base,"source_kind":"shortdrama","enabled":true}
        ]),
    ).unwrap();

    let (st, _, b) = call(
        &env.app,
        "POST",
        "/api/shortdrama/test",
        Some(&env.admin),
        Some(json!({"baseUrl": mock.base})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        jbody(&b)["data"],
        json!({"ok": false, "message": "健康检查未通过"})
    );

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/hongguo/catalog",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let hub_items = jbody(&b)["items"].clone();
    assert_eq!(
        hub_items[0]["episodeCount"], -1,
        "negative truthy count must not be clamped to 0"
    );
    assert_eq!(hub_items[1]["episodeCount"], 20);

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/catalog",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let leg_items = jbody(&b)["items"].clone();
    assert_eq!(
        leg_items[0]["episodeCount"], 40,
        "episodeCount 0 is falsy -> falls back to total 40"
    );
    assert_eq!(
        leg_items[1]["episodeCount"], 12,
        "empty string episodeCount -> falls back to episode_count 12"
    );

    let brand_dir = env.state.paths.root.join("web/public/brand/drama");
    std::fs::create_dir_all(&brand_dir).unwrap();
    std::fs::write(brand_dir.join("testlogo.png"), b"PNG-BRAND-BYTES").unwrap();
    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/brand/testlogo.png",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(
        h.get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=86400"
    );
    assert_eq!(h.get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(&b[..], b"PNG-BRAND-BYTES");
    mock.finish().await;
}

#[tokio::test]
async fn rich_regression_service_media_charset_and_private_cover_stream_helpers() {
    let mock = MockServer::spawn(|req| match req.path.as_str() {
        "/t.txt" => text_resp(200, "text/plain", b"plain-body".to_vec()),
        "/cover" => text_resp(
            200,
            "application/octet-stream",
            b"\xff\xd8\xff\xe0JPEGDATA".to_vec(),
        ),
        "/notimg" => text_resp(200, "text/plain", b"not an image".to_vec()),
        "/vid" => {
            assert_eq!(
                req.headers.get("range").and_then(|v| v.to_str().ok()),
                Some("bytes=2-5")
            );
            text_resp(206, "application/octet-stream", b"2345".to_vec())
        }
        _ => text_resp(404, "text/plain", b"nf".to_vec()),
    })
    .await;
    let env = test_env().await;
    env.state
        .json
        .write_value(
            &env.state.paths.rexhub_data_dir.join("services.json"),
            &json!([{"id":"svc1", "api_base": mock.base, "enabled": true}]),
        )
        .unwrap();

    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/services/svc1/media?path=%2Ft.txt",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        h.get(header::CONTENT_TYPE).unwrap(),
        "text/plain; charset=utf-8"
    );
    assert_eq!(&b[..], b"plain-body");

    // Direct helper calls with allow_private=true (no std::env::set_var in tests)
    let cover_url = format!("{}/cover", mock.base);
    let resp = crate::proxy::fetch_cover_response(&cover_url, 0, true).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/jpeg"
    );
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=86400"
    );
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(&body[..], b"\xff\xd8\xff\xe0JPEGDATA");

    let not_img =
        crate::proxy::fetch_cover_response(&format!("{}/notimg", mock.base), 0, true).await;
    assert_eq!(not_img.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let vid_url = format!("{}/vid", mock.base);
    let resp = crate::proxy::proxy_media_stream(
        &env.state,
        &vid_url,
        &[],
        "video/mp4",
        Some("bytes=2-5"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "video/mp4"
    );
    assert_eq!(resp.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(&body[..], b"2345");
    mock.finish().await;
}

#[tokio::test]
async fn t1_person_cache_exact_match_transient_no_neg_cache() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mp = MockServer::spawn(|req| match req.path.as_str() {
        "/api/v1/douban/person/d1" => {
            okj(json!({"success": true, "data": {"name": "山田 太郎", "gender": 2}}))
        }
        "/api/v1/douban/person/d_part" => {
            okj(json!({"success": true, "data": {"name": "仅部分名", "gender": 2}}))
        }
        "/api/v1/douban/person/credits/d1" => {
            okj(json!({"success": true, "data": [mp_item(9, "原源作品")]}))
        }
        "/api/v1/douban/person/credits/d_part" => {
            okj(json!({"success": true, "data": [mp_item(10, "原源作品2")]}))
        }
        "/api/v1/tmdb/person/888" => {
            okj(json!({"success": true, "data": {"name": "山田 太郎", "gender": 2}}))
        }
        "/api/v1/tmdb/person/credits/888" => {
            okj(json!({"success": true, "data": [mp_item(1, "TMDB作品")]}))
        }
        "/3/search/person" => {
            let q = req.q("query").unwrap_or("");
            if q == "山田 太郎" {
                return okj(json!({"results": [
                    {"id": 999, "name": "山田 太郎 子", "popularity": 5000.0},
                    {"id": 888, "name": "山田 太郎", "popularity": 1.0}
                ]}));
            }
            if q == "仅部分名" {
                return okj(
                    json!({"results": [{"id": 777, "name": "仅部分名 子", "popularity": 300.0}]}),
                );
            }
            okj(json!({"results": []}))
        }
        _ => okj(json!({"success": false, "message": "unexpected"})),
    })
    .await;

    let env = test_env().await;
    env.state
        .settings
        .put(
            "moviepilot",
            json!({"enabled": true, "baseUrl": mp.base, "apiKey": "k"}),
        )
        .await
        .unwrap();
    env.state
        .settings
        .put("tmdb", json!({"apiKey": "tk", "baseUrl": mp.base}))
        .await
        .unwrap();
    let svc = MediaService::new(env.state.clone());

    // T1-01 + T1-02: credits first then person on same instance resolves exact 888 (not partial 999, not polluted raw cache).
    let credits = svc
        .inner
        .mp_person_credits_data("douban", "d1", 1)
        .await
        .unwrap();
    assert_eq!(credits["page"], 1);
    assert_eq!(credits["items"][0]["id"], "1");
    let person = svc.inner.mp_person("douban", "d1").await.unwrap();
    assert_eq!(person["id"], "888", "person detail wrong: {person}");
    assert_eq!(person["source"], "tmdb");

    // Partial-only never matches.
    let p_part = svc.inner.mp_person("douban", "d_part").await.unwrap();
    assert_ne!(
        p_part["id"], "777",
        "partial-only wrongly matched: {p_part}"
    );

    // T1-11: transient TMDB HTTP failure must NOT be cached as negative result.
    let fail_once = Arc::new(AtomicUsize::new(0));
    let f = fail_once.clone();
    let mp2 = MockServer::spawn(move |req| match req.path.as_str() {
        "/api/v1/douban/person/d_neg" => {
            okj(json!({"success": true, "data": {"name": "临时失败名", "gender": 2}}))
        }
        "/api/v1/tmdb/person/555" => okj(json!({"success": true, "data": {"name": "临时失败名"}})),
        "/3/search/person" => {
            if f.fetch_add(1, Ordering::SeqCst) == 0 {
                return text_resp(500, "application/json", "{}");
            }
            okj(json!({"results": [{"id": 555, "name": "临时失败名", "popularity": 3.0}]}))
        }
        _ => okj(json!({"success": false})),
    })
    .await;
    env.state
        .settings
        .put(
            "moviepilot",
            json!({"enabled": true, "baseUrl": mp2.base, "apiKey": "k"}),
        )
        .await
        .unwrap();
    env.state
        .settings
        .put("tmdb", json!({"apiKey": "tk", "baseUrl": mp2.base}))
        .await
        .unwrap();
    let first = svc.inner.mp_person("douban", "d_neg").await.unwrap();
    assert_ne!(first["id"], "555");
    let second = svc.inner.mp_person("douban", "d_neg").await.unwrap();
    assert_eq!(
        second["id"], "555",
        "transient failure cached negative: {second}"
    );
    mp.finish().await;
    mp2.finish().await;
}

#[tokio::test]
async fn t1_tmdb_credits_full_and_media_type_dedupe_and_search_terms() {
    let mp = MockServer::spawn(|req| match req.path.as_str() {
        "/api/v1/tmdb/person/credits/42" => {
            if req.q("page") == Some("1") {
                let mut arr: Vec<Value> = (1..=24).map(|i| mp_item(i, &format!("m{i}"))).collect();
                arr.push(json!({"media_source":"themoviedb", "tmdb_id": 900, "title": "剧集900", "type": "电视剧"}));
                okj(json!({"success": true, "data": arr}))
            } else if req.q("page") == Some("2") {
                // include tv id=1 (same numeric id as movie 1 on page 1)
                okj(json!({"success": true, "data": [json!({"media_source":"themoviedb", "tmdb_id": 1, "title": "剧集1", "type": "电视剧"}), mp_item(500, "作品500")]}))
            } else {
                okj(json!({"success": true, "data": []}))
            }
        }
        "/api/v1/tmdb/person/credits/43" => {
            if req.q("page") == Some("1") {
                let arr: Vec<Value> = (1..=24).map(|i| mp_item(i, &format!("x{i}"))).collect();
                okj(json!({"success": true, "data": arr}))
            } else {
                text_resp(500, "application/json", "{\"boom\":1}")
            }
        }
        "/api/v1/media/search" => {
            let title = req.q("title").unwrap_or("");
            if title == "坏词" {
                return text_resp(502, "application/json", "{\"err\":\"bad\"}");
            }
            let id = 77;
            let mut item = mp_item(id, title);
            if title.contains("剧集") {
                item["type"] = json!("电视剧");
            }
            okj(json!({"success": true, "data": [item]}))
        }
        _ => okj(json!({"success": false})),
    }).await;
    let env = test_env().await;
    env.state
        .settings
        .put(
            "moviepilot",
            json!({"enabled": true, "baseUrl": mp.base, "apiKey": "k"}),
        )
        .await
        .unwrap();
    let svc = MediaService::new(env.state.clone());

    // T1-03/T1-04: src=tmdb server-side full pages; movie 1 & tv 1 both kept.
    let full = svc
        .inner
        .mp_person_credits_data("tmdb", "42", 1)
        .await
        .unwrap();
    assert_eq!(full["hasMore"], false);
    assert_eq!(full["page"], 1);
    let items = full["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        27,
        "expected 25 movies + 2 tvs with id 1 collision preserved: {}",
        items.len()
    );

    // T1-03: page 2 persistent 500 must surface error after retry instead of fake complete list.
    let err = svc.inner.mp_person_credits_data("tmdb", "43", 1).await;
    assert!(
        err.is_err(),
        "expected error on persistent page failure, got {err:?}"
    );
    let page2_calls = mp
        .calls()
        .iter()
        .filter(|r| r.path == "/api/v1/tmdb/person/credits/43" && r.q("page") == Some("2"))
        .count();
    assert_eq!(page2_calls, 2, "expected 1 retry for page 2");

    // T1-06: multi delimiters, terms returned, partial term failure tolerated, all failed -> error.
    let data = svc
        .inner
        .mp_media_search_data("tmdb", "电影A、剧集B，坏词,电影A", 1)
        .await
        .unwrap();
    assert_eq!(data["terms"], json!(["电影A", "剧集B", "坏词"]));
    let arr = data["items"].as_array().unwrap();
    assert_eq!(
        arr.len(),
        2,
        "expected movie 77 and tv 77 both kept: {arr:?}"
    );
    assert!(
        svc.inner
            .mp_media_search_data("tmdb", "坏词", 1)
            .await
            .is_err()
    );
    mp.finish().await;
}

#[tokio::test]
async fn t1_stream_proxy_m3u8_rewrite_and_range_safety() {
    use axum::http::header as h;
    let mock = MockServer::spawn(|req| match req.path.as_str() {
        "/vod/index.m3u8" => {
            if req.headers.get(h::RANGE).is_some() {
                // If backend wrongly forwards Range to m3u8, simulate partial 206 text/plain
                return text_resp(206, "text/plain", "#E");
            }
            text_resp(200, "text/plain", "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:6,\nsub/seg1.ts\nhttps://other.example.com/abs.ts\n#EXT-X-ENDLIST\n")
        }
        _ => text_resp(200, "video/mp4", "0123456789"),
    }).await;
    let env = test_env().await;

    // Direct stream-proxy call with Range on an m3u8 url: must return full 200 rewritten playlist.
    let url = format!("{}/vod/index.m3u8", mock.base);
    let resp = crate::proxy::proxy_media_stream(&env.state, &url, &[], "", Some("bytes=0-1"), true)
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(ct.contains("mpegurl"), "ct={ct}");
    let body = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.starts_with("#EXTM3U"), "body={text}");
    assert!(
        text.contains("/api/media/stream-proxy?url="),
        "not rewritten: {text}"
    );
    assert!(
        text.contains("key.bin") || text.contains("%2Fkey.bin"),
        "key URI not rewritten: {text}"
    );
    assert!(
        !text.contains("sub/seg1.ts\n"),
        "relative segment left unwrapped: {text}"
    );

    // Non-m3u8 binary stream keeps byte passthrough.
    let mp4_url = format!("{}/video.mp4", mock.base);
    let r2 = crate::proxy::proxy_media_stream(&env.state, &mp4_url, &[], "", None, true)
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let b2 = to_bytes(r2.into_body(), 1024).await.unwrap();
    assert_eq!(&b2[..], b"0123456789");
    mock.finish().await;
}

#[tokio::test]
async fn t1_cover_proxy_uses_configured_library_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
    let seen_c = seen.clone();
    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let seen_s = seen_c.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                seen_s.lock().unwrap().push(head);
                let png: &[u8] = b"\x89PNG\r\n\x1a\nPNGDATA";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    png.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(png).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let env = test_env().await;
    env.state
        .settings
        .put(
            "library",
            json!({
                "proxyEnabled": true,
                "proxyUrl": format!("http://127.0.0.1:{port}")
            }),
        )
        .await
        .unwrap();

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/media/cover-proxy?url=http%3A%2F%2F93.184.216.34%2Ft%2Fp%2Fw342%2Ftest.jpg&w=185",
        Some(&env.user),
        None,
    )
    .await;
    proxy_task.abort();
    assert_eq!(st, StatusCode::OK, "body={}", String::from_utf8_lossy(&b));
    assert!(
        b.starts_with(b"\x89PNG"),
        "unexpected image bytes: {:?}",
        &b[..b.len().min(16)]
    );
    let reqs = seen.lock().unwrap();
    assert!(!reqs.is_empty(), "proxy server received zero requests");
    assert!(
        reqs.iter().any(|r| r.contains("93.184.216.34")),
        "proxy did not see target host: {reqs:?}"
    );
}

#[tokio::test]
async fn shortdrama_duplicate_site_ids_legacy_route_id_resolves_correctly() {
    let mock = MockServer::spawn(|req| match req.path.as_str() {
        "/api/sources" => okj(json!({"sources": [
            {"id":"dup", "name":"Hub 同名源", "tier":"serious", "enabled":true}
        ]})),
        "/api/category" => okj(json!({"items": [
            {"id":"h1", "name":"Hub 剧", "remarks":"共3集"}
        ], "hasMore": false})),
        "/v1/catalog" => okj(json!({"items": [
            {"id":"l1", "title":"旧源剧", "total": 5}
        ], "hasMore": false})),
        _ => okj(json!({})),
    })
    .await;
    let env = test_env().await;
    env.state
        .json
        .write_value(
            &env.state.paths.rexhub_data_dir.join("services.json"),
            &json!([
                {"id":"drama-hub", "name":"聚合短剧", "api_base": mock.base, "url":"", "source_kind":"shortdrama", "protocol":"drama-hub", "enabled":true},
                {"id":"dup", "name":"同 id 旧站", "api_base": mock.base, "url":"", "source_kind":"shortdrama", "enabled":true}
            ]),
        )
        .unwrap();

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/sites",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = jbody(&b)["items"].as_array().unwrap().clone();
    let routes: Vec<&str> = items
        .iter()
        .map(|it| it["routeId"].as_str().unwrap_or(""))
        .collect();
    assert!(routes.contains(&"hub:drama-hub:dup"), "{routes:?}");
    assert!(routes.contains(&"legacy:dup"), "{routes:?}");

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/legacy:dup/catalog?page=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    assert_eq!(jbody(&b)["items"][0]["id"], "l1");

    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/hub:drama-hub:dup/catalog?page=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    assert_eq!(jbody(&b)["items"][0]["id"], "h1");

    // 旧书签裸 id 仍按 hub 优先回退
    let (st, _, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/dup/catalog?page=1",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    assert_eq!(jbody(&b)["items"][0]["id"], "h1");

    let paths: Vec<String> = mock.calls().iter().map(|c| c.path.clone()).collect();
    assert!(paths.iter().any(|p| p == "/v1/catalog"));
    assert!(paths.iter().any(|p| p == "/api/category"));
    mock.finish().await;
}

#[tokio::test]
async fn shortdrama_legacy_oversized_playlist_passthrough_keeps_full_length() {
    let mut playlist = String::with_capacity(4 * 1024 * 1024 + 4096);
    playlist.push_str("#EXTM3U\n");
    while playlist.len() < 4 * 1024 * 1024 + 1024 {
        playlist.push_str("#EXTINF:1.0,\nseg.ts\n");
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    let expected_len = playlist.len();
    let mock = MockServer::spawn(move |_req| {
        let mut resp = text_resp(
            200,
            "application/vnd.apple.mpegurl",
            playlist.clone().into_bytes(),
        );
        resp.headers_mut().insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&expected_len.to_string()).unwrap(),
        );
        resp
    })
    .await;
    let env = test_env().await;
    env.state
        .json
        .write_value(
            &env.state.paths.rexhub_data_dir.join("services.json"),
            &json!([
                {"id":"leg", "name":"本地插件", "api_base": mock.base, "source_kind":"shortdrama", "enabled":true}
            ]),
        )
        .unwrap();
    let (st, h, b) = call(
        &env.app,
        "GET",
        "/api/shortdrama/leg/episodes/e1/stream",
        Some(&env.user),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        h.get(header::CONTENT_TYPE).unwrap(),
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(
        h.get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok()),
        Some(expected_len)
    );
    assert_eq!(b.len(), expected_len);
    mock.finish().await;
}
