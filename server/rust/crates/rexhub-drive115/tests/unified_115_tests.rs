use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Form, RawQuery, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::get;
use rexhub_drive115::{P115Client, P115ClientConfig, P115Endpoints};
use serde_json::json;

type ReqEntry = (String, String, HashMap<String, String>);
type ReqLog = Arc<Mutex<Vec<ReqEntry>>>;

#[derive(Default, Clone)]
struct MockState {
    requests: ReqLog,
}

async fn record(
    st: &MockState,
    method: &str,
    path_q: String,
    headers: HeaderMap,
    form: HashMap<String, String>,
) {
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut entry = (method.to_string(), path_q, form);
    entry.2.insert("__ua".into(), ua);
    st.requests.lock().unwrap().push(entry);
}

async fn space_handler(
    State(st): State<MockState>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> axum::response::Response {
    let full = format!("/?{}", q.unwrap_or_default());
    record(&st, "GET", full, headers, form).await;
    axum::Json(json!({"state": true, "sign": "s123", "time": 1700000123})).into_response()
}

async fn mock_router() -> (
    String,
    tokio::task::JoinHandle<()>,
    Arc<Mutex<Vec<(String, String, HashMap<String, String>)>>>,
) {
    let state = MockState::default();
    let reqs = state.requests.clone();
    let app = Router::new()
        .route("/", get(space_handler).post(space_handler))
        .route("/1.0/web/1.0/api/getMultiVer", get(async |State(st): State<MockState>| {
            record(&st, "GET", "getMultiVer".into(), HeaderMap::new(), HashMap::new()).await;
            axum::Json(json!({"state": true, "data": {"115wangpan_iOS": {"version_code": "36.9.88"}}}))
        }))
        .fallback(async |State(st): State<MockState>, method: axum::http::Method, uri: axum::http::Uri, headers: HeaderMap, Form(form): Form<HashMap<String, String>>| {
            let pq = format!("{}{}", uri.path(), uri.query().map(|q| format!("?{q}")).unwrap_or_default());
            record(&st, method.as_str(), pq.clone(), headers, form).await;
            if pq.starts_with("/web/lixian/") {
                return axum::Json(json!({"state": true, "result": [{"info_hash": "0123456789abcdef0123456789abcdef"}]})).into_response();
            }
            if pq == "/lixianssp/" {
                return axum::Json(json!({"state": true, "data": ""})).into_response();
            }
            axum::Json(json!({"state": true})).into_response()
        })
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, handle, reqs)
}

fn test_client(base: &str) -> P115Client {
    let cfg = P115ClientConfig {
        cookie: "UID=123456_A1; CID=c1; SEID=s1; KID=k1".to_string(),
        endpoints: P115Endpoints::for_base(base),
        min_request_interval: Duration::from_millis(1),
        offline_request_gap: Duration::from_millis(2),
        ..Default::default()
    };
    P115Client::with_config(cfg).unwrap()
}

#[tokio::test]
async fn ios_user_agent_fetches_version_and_caches() {
    let (base, srv, reqs) = mock_router().await;
    let c = test_client(&base);
    let ua1 = c.ios_user_agent().await;
    assert!(ua1.ends_with("115wangpan_ios/36.9.88"), "got {ua1}");
    let before = reqs
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.1.contains("getMultiVer"))
        .count();
    let ua2 = c.ios_user_agent().await;
    let after = reqs
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.1.contains("getMultiVer"))
        .count();
    assert_eq!(ua1, ua2);
    assert_eq!(before, after, "second UA read within 1h must use cache");
    srv.abort();
}

#[tokio::test]
async fn offline_add_tasks_batches_and_collects_hashes_via_drive115() {
    let (base, srv, reqs) = mock_router().await;
    let c = test_client(&base);
    let mut urls: Vec<String> = (0..20)
        .map(|i| format!("magnet:?xt=urn:btih:{i:040x}"))
        .collect();
    urls.push(urls[0].clone());
    let res = c.offline_add_tasks(&urls, "777").await;
    assert_eq!(res["ok"], json!(true), "{res}");
    assert_eq!(res["added"], json!(20), "{res}");
    let hashes = res["infoHashes"].as_array().unwrap();
    assert_eq!(
        hashes.len(),
        21,
        "20 magnet hashes + 1 hash returned by mock API: {hashes:?}"
    );
    let log = reqs.lock().unwrap();
    let has_space = log
        .iter()
        .any(|r| r.1.contains("ct=offline") && r.1.contains("ac=space"));
    assert!(
        has_space,
        "must fetch offline sign from space endpoint: {:?}",
        log.iter().map(|r| &r.1).collect::<Vec<_>>()
    );
    srv.abort();
}

#[tokio::test]
async fn cloud_task_add_urls_uses_lixianssp_rsa_form() {
    let (base, srv, reqs) = mock_router().await;
    let c = test_client(&base);
    let urls = vec!["magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()];
    let v = c.cloud_task_add_urls(&urls, 0).await.unwrap();
    assert_eq!(v["state"], json!(true));
    let log = reqs.lock().unwrap();
    let post = log
        .iter()
        .find(|r| r.1 == "/lixianssp/")
        .expect("lixianssp post recorded");
    assert!(post.2.get("data").map(|s| s.len() > 20).unwrap_or(false));
    assert!(
        post.2
            .get("__ua")
            .map(|s| s.contains("115disk/"))
            .unwrap_or(false)
    );
    srv.abort();
}
