use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::json;
use tokio::net::TcpListener;

use rexhub_drive115::vendor115::driver;
use rexhub_drive115::{P115Client, P115ClientConfig, P115Endpoints};

#[derive(Default)]
struct MockState {
    hits: AtomicUsize,
    records: Mutex<Vec<(String, String, Vec<u8>)>>,
    times: Mutex<Vec<tokio::time::Instant>>,
}

async fn mock_dispatch(
    State(state): State<Arc<MockState>>,
    method: axum::http::Method,
    uri: Uri,
    _headers: HeaderMap,
    body: Bytes,
) -> Response {
    state.hits.fetch_add(1, Ordering::SeqCst);
    state
        .times
        .lock()
        .unwrap()
        .push(tokio::time::Instant::now());
    let path = uri.path().to_string();
    state.records.lock().unwrap().push((
        method.as_str().to_string(),
        uri.to_string(),
        body.to_vec(),
    ));

    if path.ends_with("/risk911") {
        let mut resp = axum::Json(json!({
            "state": false,
            "errno": 911,
            "error": "请完成安全验证"
        }))
        .into_response();
        resp.headers_mut().append(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_static("CID=vendor-merged; Path=/"),
        );
        return resp;
    }

    if path.ends_with("/token/") {
        return axum::Json(json!({
            "state": true,
            "data": {
                "uid": "vendor-qr-uid",
                "time": "1700000001",
                "sign": "vendor-sign",
                "qrcode": "https://115.com/scan/vendor-qr-uid"
            }
        }))
        .into_response();
    }
    if path.ends_with("/files/index_info") {
        return axum::Json(json!({
            "state": true,
            "data": {"space_info": {"all_total": {"size": "100"}}}
        }))
        .into_response();
    }
    if path.ends_with("/files/add") {
        return axum::Json(json!({"state": true, "data": {"cid": "321"}})).into_response();
    }
    if path.ends_with("/files") {
        return axum::Json(json!({
            "state": true,
            "count": 1,
            "data": [{"fid": "9", "cid": "0", "n": "a.mkv", "pc": "pc9", "s": 12}]
        }))
        .into_response();
    }
    axum::Json(json!({"state": true, "data": {"user_id": "123"}})).into_response()
}

async fn spawn_mock() -> (String, Arc<MockState>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(MockState::default());
    let app = Router::new()
        .fallback(any(mock_dispatch))
        .with_state(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    assert!(addr.ip().is_loopback());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state, handle)
}

fn mock_client(base: &str) -> P115Client {
    P115Client::with_config(P115ClientConfig {
        cookie: "UID=12345_A1; CID=old-cid; SEID=s1; KID=k1".into(),
        endpoints: P115Endpoints::for_base(base),
        min_request_interval: Duration::ZERO,
        risk_cooldown: Duration::from_secs(10),
        max_retries: 0,
        ..Default::default()
    })
    .unwrap()
}

#[tokio::test]
async fn vendor_911_trips_shared_breaker_and_blocks_without_new_hits() {
    let (base, state, server) = spawn_mock().await;
    let client = mock_client(&base);
    let vendor = client.vendor();
    assert_eq!(vendor.base_override.as_deref(), Some(base.as_str()));

    // Direct vendor client call using a production URL is rewritten to the mock.
    let resp = vendor
        .get("https://webapi.115.com/vendor/risk911")
        .send()
        .await
        .expect("HTTP 200 with errno=911 is a completed vendor HTTP response");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(client.cookie_value("CID"), "vendor-merged");
    assert!(client.cooldown_remaining_secs().is_some());
    assert_eq!(state.hits.load(Ordering::SeqCst), 1);

    // Both raw vendor driver functions, original String-error vendor functions and
    // the outer P115Client must fail immediately on the same breaker without I/O.
    let raw_err = driver::manage::file_info_raw(&vendor, "9")
        .await
        .expect_err("cooldown must reject vendor raw driver request");
    assert!(raw_err.is_risk_control(), "unexpected error: {raw_err}");
    let original_err = driver::manage::file_info(&vendor, "9")
        .await
        .expect_err("cooldown must reject original vendor function");
    assert!(original_err.contains("风控") || original_err.contains("冷却"));
    let outer_err = client
        .list_files("0", 0, 20)
        .await
        .expect_err("outer P115Client must share vendor cooldown");
    assert!(outer_err.is_risk_control());

    assert_eq!(
        state.hits.load(Ordering::SeqCst),
        1,
        "no vendor request may reach the network during cooldown"
    );
    server.abort();
}

#[tokio::test]
async fn vendor_concurrent_requests_share_rate_interval_and_base_override() {
    let (base, state, server) = spawn_mock().await;
    let client = P115Client::with_config(P115ClientConfig {
        cookie: "UID=12345_A1; CID=c; SEID=s; KID=k".into(),
        endpoints: P115Endpoints::for_base(&base),
        min_request_interval: Duration::from_millis(45),
        max_concurrency: 8,
        ..Default::default()
    })
    .unwrap();
    let vendor = client.vendor();

    let start = tokio::time::Instant::now();
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let v = client.vendor();
            tokio::spawn(
                async move { driver::manage::file_info_raw(&v, &format!("file-{i}")).await },
            )
        })
        .collect();
    for h in handles {
        let v = h.await.unwrap().expect("vendor mock request succeeds");
        assert_eq!(v["state"], json!(true));
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(210),
        "6 requests at 45ms interval must take >=210ms, took {elapsed:?}"
    );
    let times = state.times.lock().unwrap();
    assert_eq!(times.len(), 6);
    let span = times
        .last()
        .unwrap()
        .duration_since(*times.first().unwrap());
    assert!(
        span >= Duration::from_millis(210),
        "mock server arrival span was {span:?}"
    );
    drop(times);
    assert_eq!(vendor.base_override.as_deref(), Some(base.as_str()));
    assert_eq!(state.hits.load(Ordering::SeqCst), 6);
    server.abort();
}

#[tokio::test]
async fn p115client_delegated_methods_preserve_paths_params_and_responses() {
    let (base, state, server) = spawn_mock().await;
    let mut endpoints = P115Endpoints::for_base(&base);
    endpoints.webapi = format!("{base}/custom-webapi");
    endpoints.proapi = format!("{base}/custom-proapi");
    endpoints.lixian = format!("{base}/custom-lixian");
    endpoints.qrcode = format!("{base}/custom-qrcode");
    let client = P115Client::with_config(P115ClientConfig {
        cookie: "UID=12345_A1; CID=c; SEID=s; KID=k".into(),
        endpoints,
        min_request_interval: Duration::ZERO,
        share_page_interval: Duration::from_millis(1),
        max_retries: 0,
        ..Default::default()
    })
    .unwrap();

    assert_eq!(
        client.mkdir("0", "新目录").await.unwrap()["data"]["cid"],
        "321"
    );
    client.rename("9", "b.mkv").await.unwrap();
    client.move_files(&["9".into()], "77").await.unwrap();
    client.copy_files(&["9".into()], "77").await.unwrap();
    client.delete_files(&["9".into()]).await.unwrap();
    client.file_info("9").await.unwrap();
    let list = client.list_files("0", 0, 20).await.unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].name, "a.mkv");
    client.search("a.mkv", "0", 20, 0).await.unwrap();
    client.video_play("pc9").await.unwrap();
    client.user_info().await.unwrap();
    client.space_info().await.unwrap();
    client.files_index_info().await.unwrap();
    client.share_info("share-code").await.unwrap();
    client
        .share_list("share-code", "rc", "0", 0, 100)
        .await
        .unwrap();
    client.share_slist(0, 30).await.unwrap();
    client
        .share_save("share-code", "rc", &["9".to_string()], "77")
        .await
        .unwrap();
    client.offline_list(1, 20).await.unwrap();
    let qr = client.qr_start("alipaymini").await.unwrap();
    assert_eq!(qr.uid, "vendor-qr-uid");

    let records = state.records.lock().unwrap();
    let paths: Vec<&str> = records.iter().map(|r| r.1.as_str()).collect();
    for expected_prefix in [
        "/custom-webapi/files/add",
        "/custom-webapi/files/batch_rename",
        "/custom-webapi/files/move",
        "/custom-webapi/files/copy",
        "/custom-webapi/rb/delete",
        "/custom-webapi/files/get_info",
        "/custom-webapi/files/search",
        "/custom-webapi/files/video",
        "/custom-proapi/app/1.0/user/info",
        "/custom-proapi/android/user/space_info",
        "/custom-webapi/share/shareinfo",
        "/custom-webapi/share/snap",
        "/custom-webapi/share/slist",
        "/custom-webapi/share/receive",
        "/custom-lixian/web/lixian/",
        "/custom-qrcode/api/1.0/alipaymini/1.0/token/",
    ] {
        assert!(
            paths.iter().any(|p| p.starts_with(expected_prefix)),
            "missing {expected_prefix} in recorded paths: {paths:#?}"
        );
    }

    let form_of = |path: &str| -> HashMap<String, String> {
        let (_, _, body) = records
            .iter()
            .find(|r| r.1.starts_with(path))
            .unwrap_or_else(|| panic!("missing record for {path}"));
        serde_urlencoded::from_bytes(body).unwrap()
    };
    let rename_form = form_of("/custom-webapi/files/batch_rename");
    assert_eq!(
        rename_form.get("files_new_name[9]").map(String::as_str),
        Some("b.mkv")
    );
    let move_form = form_of("/custom-webapi/files/move");
    assert_eq!(move_form.get("fid[0]").map(String::as_str), Some("9"));
    assert_eq!(move_form.get("pid").map(String::as_str), Some("77"));
    assert!(!move_form.contains_key("cid"));
    let recv_form = form_of("/custom-webapi/share/receive");
    assert_eq!(recv_form.get("user_id").map(String::as_str), Some("12345"));
    assert_eq!(recv_form.get("cid").map(String::as_str), Some("77"));
    drop(records);
    server.abort();
}
