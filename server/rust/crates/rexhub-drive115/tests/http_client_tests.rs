use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use rexhub_core::paths::AppPaths;
use rexhub_drive115::constants::{AES_IV, AES_KEY};
use rexhub_drive115::cookies::{extract_uid, normalize_cookie};
use rexhub_drive115::crypto::{aes_cbc_decrypt, aes_cbc_encrypt};
use rexhub_drive115::endpoints::P115Endpoints;
use rexhub_drive115::errno::{errcode_hint, errcode_of, human_error, is_soft_ok_code};
use rexhub_drive115::error::P115Error;
use rexhub_drive115::pickcode::{id_to_pickcode, pickcode_to_id};
use rexhub_drive115::upload::UploadOptions;
use rexhub_drive115::{P115Client, P115ClientConfig};

type BoxHandler = Arc<dyn Fn(&RequestRecord, usize) -> MockReply + Send + Sync>;

#[derive(Clone, Debug)]
struct RequestRecord {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl RequestRecord {
    fn query_pairs(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .into_owned()
            .collect()
    }

    fn query_param(&self, key: &str) -> Option<String> {
        self.query_pairs()
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn form_pairs(&self) -> BTreeMap<String, String> {
        serde_urlencoded::from_bytes::<Vec<(String, String)>>(&self.body)
            .unwrap_or_default()
            .into_iter()
            .collect()
    }
}

struct MockReply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockReply {
    fn json(v: &Value) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: serde_json::to_vec(v).unwrap(),
        }
    }

    fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
}

impl IntoResponse for MockReply {
    fn into_response(self) -> Response {
        let mut resp = Response::new(Body::from(self.body));
        *resp.status_mut() = StatusCode::from_u16(self.status).unwrap_or(StatusCode::OK);
        let h = resp.headers_mut();
        for (k, v) in self.headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(&v),
            ) {
                h.append(name, val);
            }
        }
        if !h.contains_key(header::CONTENT_TYPE) {
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
        }
        resp
    }
}

struct MockState {
    hits: AtomicUsize,
    records: Mutex<Vec<RequestRecord>>,
    handler: RwLock<BoxHandler>,
}

struct MockServer {
    base_url: String,
    state: Arc<MockState>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl MockServer {
    async fn spawn(
        handler: impl Fn(&RequestRecord, usize) -> MockReply + Send + Sync + 'static,
    ) -> Self {
        let state = Arc::new(MockState {
            hits: AtomicUsize::new(0),
            records: Mutex::new(Vec::new()),
            handler: RwLock::new(Arc::new(handler)),
        });
        let app = Router::new()
            .fallback(any(mock_dispatch))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let srv = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = rx.await;
            });
            let _ = srv.await;
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            shutdown: Some(tx),
            handle,
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn hits(&self) -> usize {
        self.state.hits.load(Ordering::SeqCst)
    }

    fn records(&self) -> Vec<RequestRecord> {
        self.state.records.lock().unwrap().clone()
    }

    fn path_count(&self, path: &str) -> usize {
        self.records().iter().filter(|r| r.path == path).count()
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
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

async fn mock_dispatch(
    State(state): State<Arc<MockState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let hit_no = state.hits.fetch_add(1, Ordering::SeqCst);
    let mut hmap = BTreeMap::new();
    for (k, v) in &headers {
        hmap.insert(k.as_str().to_string(), v.to_str().unwrap_or("").to_string());
    }
    let record = RequestRecord {
        method: method.as_str().to_string(),
        path: uri.path().to_string(),
        query: uri.query().unwrap_or("").to_string(),
        headers: hmap,
        body: body.to_vec(),
    };
    state.records.lock().unwrap().push(record.clone());
    let handler = state.handler.read().unwrap().clone();
    handler(&record, hit_no).into_response()
}

fn mock_client_config(base: &str, cookie: &str) -> P115ClientConfig {
    P115ClientConfig {
        cookie: cookie.to_string(),
        endpoints: P115Endpoints::for_base(base),
        min_request_interval: Duration::ZERO,
        share_page_interval: Duration::from_millis(5),
        offline_request_gap: Duration::from_millis(5),
        ..Default::default()
    }
}

fn sample_pickcode(id: u64) -> String {
    id_to_pickcode(id, "0000", "a").unwrap()
}

fn lz4_literal_block(chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let len = chunk.len();
    if len < 15 {
        out.push((len as u8) << 4);
    } else {
        out.push(0xF0);
        let mut rem = len - 15;
        while rem >= 255 {
            out.push(255);
            rem -= 255;
        }
        out.push(rem as u8);
    }
    out.extend_from_slice(chunk);
    out
}

fn ecdh_lz4_encrypt_json(value: &Value) -> Vec<u8> {
    let raw = serde_json::to_vec(value).unwrap();
    let mut container = Vec::new();
    for chunk in raw.chunks(4000) {
        let block = lz4_literal_block(chunk);
        container.extend_from_slice(&(block.len() as u16).to_le_bytes());
        container.extend_from_slice(&block);
    }
    aes_cbc_encrypt(&container, &AES_KEY, &AES_IV).unwrap()
}

fn initupload_form(record: &RequestRecord) -> BTreeMap<String, String> {
    let plain = aes_cbc_decrypt(&record.body, &AES_KEY, &AES_IV).unwrap();
    serde_urlencoded::from_bytes::<Vec<(String, String)>>(&plain)
        .unwrap()
        .into_iter()
        .collect()
}

fn verify_oss_signature(record: &RequestRecord, secret: &str, canonical_resource: &str) -> bool {
    let Some(auth) = record.headers.get("authorization") else {
        return false;
    };
    let Some(given_sig) = auth.strip_prefix("OSS ").and_then(|s| s.split_once(':')) else {
        return false;
    };
    let get_h = |name: &str| record.headers.get(name).cloned().unwrap_or_default();
    let oss_headers: BTreeMap<&str, &str> = record
        .headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-oss-"))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let oss_canonical: String = oss_headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let date = if record.headers.contains_key("x-oss-date") {
        get_h("x-oss-date")
    } else {
        get_h("date")
    };
    // Match `p115oss` sorted subresource query string
    let mut sub_q: Vec<(String, String)> = record
        .query_pairs()
        .into_iter()
        .filter(|(k, _)| {
            matches!(
                k.as_str(),
                "partNumber" | "uploadId" | "uploads" | "sequential" | "acl" | "security-token"
            )
        })
        .collect();
    sub_q.sort();
    let sub_qs = sub_q
        .iter()
        .map(|(k, v)| format!("{}={}", py_quote(k), py_quote(v)))
        .collect::<Vec<_>>()
        .join("&");
    let suffix = if sub_qs.is_empty() {
        String::new()
    } else {
        format!("?{sub_qs}")
    };
    let string_to_sign = format!(
        "{}\n{}\n{}\n{}\n{}\n{}{}",
        record.method.to_ascii_uppercase(),
        get_h("content-md5"),
        get_h("content-type"),
        date,
        oss_canonical,
        canonical_resource,
        suffix
    );
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(string_to_sign.as_bytes());
    let expected = BASE64_STD.encode(mac.finalize().into_bytes());
    given_sig.1 == expected
}

fn py_quote(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match *b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(*b as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[test]
fn errno_mapping_cookie_normalization_and_soft_ok() {
    assert!(is_soft_ok_code(0));
    assert!(is_soft_ok_code(10008));
    assert!(!is_soft_ok_code(10004));
    assert_eq!(
        errcode_hint(911),
        Some("需要验证码，请先在 115 网页「云下载」通过验证后再试")
    );
    assert_eq!(errcode_of(&json!({"errcode": "10008"})), Some(10008));
    assert_eq!(errcode_of(&json!({"errno": 911})), Some(911));
    assert_eq!(errcode_of(&json!({})), None);
    assert_eq!(
        human_error(&json!({"errno": 10008}), "fallback"),
        "云下载任务已存在（可到 115 云下载查看）"
    );
    assert_eq!(
        human_error(&json!({"error_msg": "验证码错误"}), "fallback"),
        errcode_hint(911).unwrap()
    );
    assert_eq!(
        human_error(&json!({"error": "登录已过期"}), "fallback"),
        "Cookie 无效或已过期，请到设置重新粘贴"
    );
    assert_eq!(
        human_error(
            &json!({"result": [{"errno": 10004}, {"error_msg": "具体行错误"}]}),
            "fallback"
        ),
        "链接无效或不支持（请检查磁力/ED2K 是否完整）"
    );
    assert_eq!(
        human_error(&json!({"error": "自定义失败原因"}), "fallback"),
        "自定义失败原因"
    );

    assert_eq!(
        normalize_cookie("  UID=1\r\nCID=2;;\n SEID=3;  "),
        "UID=1; CID=2; SEID=3"
    );
    assert_eq!(extract_uid("UID=123456789_abcdef; CID=9"), "123456789");
    assert_eq!(extract_uid("CID=9"), "");
}

#[tokio::test]
async fn cookie_merge_uid_update_and_cookie_header_injection() {
    let server = MockServer::spawn(|_rec, _n| {
        MockReply::json(&json!({"state": true}))
            .with_header("Set-Cookie", "UID=777777_new; Path=/; HttpOnly")
            .with_header("Set-Cookie", "CID=777777; Path=/")
    })
    .await;

    let client = P115Client::with_config(mock_client_config(
        server.base_url(),
        "UID=123456_old; SEID=keepme; KID=k1",
    ))
    .unwrap();

    let v = client
        .get_json(&format!("{}/files", server.base_url()), &[])
        .await
        .unwrap();
    assert_eq!(v["state"], true);
    assert_eq!(client.uid(), "777777");
    assert_eq!(client.cookie_value("SEID"), "keepme");
    assert_eq!(client.cookie_value("KID"), "k1");

    client
        .get_json(&format!("{}/files", server.base_url()), &[])
        .await
        .unwrap();
    let recs = server.records();
    let second_cookie = recs[1].headers.get("cookie").cloned().unwrap_or_default();
    assert!(second_cookie.contains("UID=777777_new"), "{second_cookie}");
    assert!(second_cookie.contains("CID=777777"), "{second_cookie}");
    assert!(second_cookie.contains("SEID=keepme"), "{second_cookie}");
    assert!(!second_cookie.contains("UID=123456_old"), "{second_cookie}");

    assert_eq!(client.cookie_value("UID"), "777777_new");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrency_gate_and_interval_rate_limiter() {
    let inflight = Arc::new(AtomicUsize::new(0));
    let max_inflight = Arc::new(AtomicUsize::new(0));
    let inflight_c = inflight.clone();
    let max_c = max_inflight.clone();
    let server = MockServer::spawn(move |_rec, _n| {
        let cur = inflight_c.fetch_add(1, Ordering::SeqCst) + 1;
        max_c.fetch_max(cur, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        inflight_c.fetch_sub(1, Ordering::SeqCst);
        MockReply::json(&json!({"state": true, "data": []}))
    })
    .await;

    // 1) With generous rate settings, 6 concurrent reads overlap rather than serialize.
    let cfg = P115ClientConfig {
        max_concurrency: 16,
        min_request_interval: Duration::ZERO,
        ..mock_client_config(server.base_url(), "UID=123_a; CID=123; SEID=x")
    };
    let client = P115Client::with_config(cfg).unwrap();
    let url = format!("{}/files", server.base_url());
    let start = std::time::Instant::now();
    let futs: Vec<_> = (0..6)
        .map(|_| {
            let c = client.clone();
            let u = url.clone();
            async move { c.get_json(&u, &[]).await }
        })
        .collect();
    let results = futures::future::join_all(futs).await;
    let elapsed = start.elapsed();
    assert!(results.iter().all(Result::is_ok));
    assert!(
        max_inflight.load(Ordering::SeqCst) >= 2,
        "expected overlapping reads, max_inflight={}",
        max_inflight.load(Ordering::SeqCst)
    );
    assert!(elapsed < Duration::from_millis(400), "elapsed={elapsed:?}");

    // 2) Interval limiter spaces request starts (~40ms * 3 = 120ms for 4 requests).
    let cfg2 = P115ClientConfig {
        min_request_interval: Duration::from_millis(40),
        ..mock_client_config(server.base_url(), "UID=123_a; CID=123; SEID=x")
    };
    let client2 = P115Client::with_config(cfg2).unwrap();
    let t0 = std::time::Instant::now();
    for _ in 0..4 {
        client2.get_json(&url, &[]).await.unwrap();
    }
    assert!(
        t0.elapsed() >= Duration::from_millis(105),
        "t={:?}",
        t0.elapsed()
    );
    server.stop().await;
}

#[tokio::test]
async fn circuit_breaker_911_triggers_cooldown_and_fast_fails() {
    let server = MockServer::spawn(|rec, n| {
        if rec.path == "/files" && n < 1 {
            return MockReply::json(&json!({"state": false, "errno": 911, "error": "请验证账号"}));
        }
        MockReply::json(&json!({"state": true, "data": []}))
    })
    .await;
    let cfg = P115ClientConfig {
        risk_cooldown: Duration::from_millis(600),
        ..mock_client_config(server.base_url(), "UID=123_a; CID=123; SEID=x")
    };
    let client = P115Client::with_config(cfg).unwrap();

    let first = client.list_files("0", 0, 20).await;
    assert!(first.is_err());
    let first_err = first.unwrap_err();
    assert!(first_err.is_risk_control(), "unexpected err: {first_err}");
    assert_eq!(server.hits(), 1);

    // During cooldown: fast failure in Chinese without hitting server.
    for _ in 0..3 {
        let err = client
            .get_json(&format!("{}/files", server.base_url()), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, P115Error::CircuitOpen { .. }));
        assert!(err.to_string().contains("风控冷却"), "{err}");
        assert!(err.to_string().contains("验证"), "{err}");
    }
    assert_eq!(server.hits(), 1, "cooldown must prevent network requests");
    assert!(client.cooldown_remaining_secs().is_some());

    tokio::time::sleep(Duration::from_millis(680)).await;
    assert!(client.cooldown_remaining_secs().is_none());
    let ok = client
        .get_json(&format!("{}/files", server.base_url()), &[])
        .await
        .unwrap();
    assert_eq!(ok["state"], true);
    assert_eq!(server.hits(), 2);
    server.stop().await;
}

#[tokio::test]
async fn rate_limit_waf_and_frequent_errors_trip_progressive_cooldown() {
    let server = MockServer::spawn(|rec, _n| match rec.path.as_str() {
        "/rate" => MockReply {
            status: 429,
            headers: vec![("Retry-After".to_string(), "120".to_string())],
            body: b"Too Many Requests".to_vec(),
        },
        "/waf" => MockReply {
            status: 405,
            headers: Vec::new(),
            body: b"Method Not Allowed".to_vec(),
        },
        "/wafhtml" => MockReply {
            status: 200,
            headers: vec![("Content-Type".to_string(), "text/html".to_string())],
            body: b"<!doctype html><html><title>WAF</title>request blocked</html>".to_vec(),
        },
        "/frequent" => MockReply::json(&json!({
            "state": false,
            "errno": 590075,
            "error": "操作过于频繁，请稍后再试"
        })),
        _ => MockReply::json(&json!({"state": true, "data": []})),
    })
    .await;
    let cfg = P115ClientConfig {
        risk_cooldown: Duration::from_millis(50),
        min_request_interval: Duration::ZERO,
        ..mock_client_config(server.base_url(), "UID=123_a; CID=123; SEID=x")
    };
    for (path, reason_part, min_secs) in [
        ("/rate", "请求过于频繁", 120u64),
        ("/waf", "风控", 300u64),
        ("/wafhtml", "风控", 300u64),
        ("/frequent", "请求过于频繁", 60u64),
    ] {
        let client = P115Client::with_config(cfg.clone()).unwrap();
        let url = format!("{}{}", server.base_url(), path);
        let first = client.get_json(&url, &[]).await.unwrap_err();
        assert!(
            matches!(first, P115Error::RequestLimited { .. }),
            "{path}: {first:?}"
        );
        assert!(first.to_string().contains(reason_part), "{path}: {first}");
        assert!(
            client
                .cooldown_remaining_secs()
                .is_some_and(|s| s >= min_secs.saturating_sub(2)),
            "{path}: {:?}",
            client.cooldown_remaining_secs()
        );
        let hits = server.hits();
        let again = client.get_json(&url, &[]).await.unwrap_err();
        assert!(again.is_risk_control(), "{path}: {again:?}");
        assert_eq!(
            server.hits(),
            hits,
            "{path}: cooldown must prevent extra upstream requests"
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn idempotent_retry_on_5xx_but_no_blind_retry_on_write() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = attempts.clone();
    let server2 = MockServer::spawn(move |rec, _n| {
        if rec.path == "/flaky" {
            let n = a.fetch_add(1, Ordering::SeqCst);
            if n < 1 {
                return MockReply {
                    status: 503,
                    headers: Vec::new(),
                    body: b"Service Unavailable".to_vec(),
                };
            }
            return MockReply::json(&json!({"state": true, "data": [1]}));
        }
        MockReply {
            status: 502,
            headers: Vec::new(),
            body: b"Bad Gateway".to_vec(),
        }
    })
    .await;
    let client = P115Client::with_config(mock_client_config(
        server2.base_url(),
        "UID=123_a; CID=123; SEID=x",
    ))
    .unwrap();
    let v = client
        .get_json(&format!("{}/flaky", server2.base_url()), &[])
        .await
        .unwrap();
    assert_eq!(v["data"], json!([1]));
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "GET should retry once on 503"
    );

    let before = server2.hits();
    let err = client
        .post_form_json(
            &format!("{}/files/batch_rename", server2.base_url()),
            &[],
            &[("files_new_name[1]".into(), "x.mkv".into())],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(err["state"], Value::Bool(false));
    assert_eq!(
        server2.hits() - before,
        1,
        "POST write must not blindly retry on 5xx"
    );
    server2.stop().await;
}

#[tokio::test]
async fn share_full_pagination_dedup_count_limit_and_share_save() {
    // Build a dataset where count=230 forces stopping at offset>=230 even though page 3 returns 100 rows.
    let all_items: Vec<Value> = (0..300u32)
        .map(|i| {
            if i % 25 == 0 {
                json!({"cid": format!("{}", 9000 + i), "n": format!("dir{i}")})
            } else if i == 110 {
                // Duplicate fid from i == 10 to test dedupe.
                json!({"fid": "10010", "n": "dup_file"})
            } else {
                json!({"fid": format!("{}", 10000 + i), "n": format!("file{i}")})
            }
        })
        .collect();

    let items_for_mock = all_items.clone();
    let server = MockServer::spawn(move |rec, _n| {
        if rec.path == "/share/snap" {
            let offset: usize = rec
                .query_param("offset")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let limit: usize = rec
                .query_param("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(100);
            assert_eq!(limit, 100);
            let end = (offset + limit).min(items_for_mock.len());
            let list: Vec<Value> = if offset < items_for_mock.len() {
                items_for_mock[offset..end].to_vec()
            } else {
                Vec::new()
            };
            return MockReply::json(&json!({
                "state": true,
                "data": {"list": list, "count": 230}
            }));
        }
        if rec.path == "/share/receive" {
            return MockReply::json(&json!({"state": true, "data": {"status": 1}}));
        }
        MockReply::json(&json!({"state": true}))
    })
    .await;

    let client = P115Client::with_config(mock_client_config(
        server.base_url(),
        "UID=654321_abc; CID=654321; SEID=s",
    ))
    .unwrap();

    let ids = client.share_file_ids("sc123abc", "rc99").await.unwrap();
    // Offsets queried: 0, 100, 200 -> exactly 3 requests (4th page must NOT happen because 300 >= 230).
    let snap_records: Vec<_> = server
        .records()
        .into_iter()
        .filter(|r| r.path == "/share/snap")
        .collect();
    let offsets: Vec<_> = snap_records
        .iter()
        .map(|r| r.query_param("offset").unwrap_or_default())
        .collect();
    assert_eq!(offsets, vec!["0", "100", "200"]);
    assert!(
        snap_records
            .iter()
            .all(|r| r.query_param("receive_code").as_deref() == Some("rc99"))
    );

    // Unique ids from first 300 items (3 pages * 100):
    let mut expected = Vec::new();
    for item in all_items.iter().take(300) {
        if item.get("cid").is_some() {
            expected.push(item["cid"].as_str().unwrap().to_string());
        } else {
            let fid = item["fid"].as_str().unwrap().to_string();
            if fid != "10010" || !expected.contains(&fid) {
                expected.push(fid);
            }
        }
    }
    // i=10 fid is "10010", i=110 duplicate skipped -> unique count = 300 - 1 = 299
    assert_eq!(ids.len(), 299);
    assert_eq!(ids, expected);

    let before = server.records().len();
    let saved = client
        .share_save("sc123abc", "rc99", &[], "456789")
        .await
        .unwrap();
    assert_eq!(saved["state"], true);
    let after_recs = &server.records()[before..];
    // 3 snap calls + 1 receive POST
    assert_eq!(after_recs.len(), 4);
    let recv = &after_recs[3];
    assert_eq!(recv.path, "/share/receive");
    assert_eq!(recv.method, "POST");
    let form = recv.form_pairs();
    assert_eq!(form.get("user_id").map(String::as_str), Some("654321"));
    assert_eq!(form.get("share_code").map(String::as_str), Some("sc123abc"));
    assert_eq!(form.get("receive_code").map(String::as_str), Some("rc99"));
    assert_eq!(form.get("cid").map(String::as_str), Some("456789"));
    assert_eq!(
        form.get("file_id").map(String::as_str),
        Some(ids.join(",").as_str())
    );

    // Explicit file_ids skips pagination completely and encodes comma-separated file_id.
    let before_explicit = server.records().len();
    client
        .share_save("sc123abc", "rc99", &["11".into(), "22".into()], "0")
        .await
        .unwrap();
    let explicit_recs = &server.records()[before_explicit..];
    assert_eq!(explicit_recs.len(), 1);
    let ef = explicit_recs[0].form_pairs();
    assert_eq!(ef.get("file_id").map(String::as_str), Some("11,22"));
    assert_eq!(ef.get("cid").map(String::as_str), Some("0"));

    server.stop().await;
}

// Local test-only RSA-1024 keypair (generated offline, never 115's key). Used to emulate the
// server's RSA private-key signature `c = m^d mod n` so the client's public-exponent verifier
// (`pow(c, e, n)` + 115 inner XOR unwrap) runs the exact production byte-level code path.
const TEST_RSA_N_HEX: &str = "b099d048045633a7e09ab396c803aeefecfb67c6823df7020d1bf633765f72779460ababb060243dc2128f0be7baf39354c9affda6b67cdbb0f68d6ad9c4fe0972fcf44c0f592a4b101f2e40233968a79e7e2c2033b4d5e779323dcc0f5e9ed15e450b7a24e926573b50b3a791f5d4c5a3ba0200678d5c51caffe378f2da145b";
const TEST_RSA_D_HEX: &str = "48956f7daa0aa40083d811a80f5d3431787d7c11a2c645179abbbb5d3b71cf6246a1d4ed23f8dfec622fae8b7e1ae0b1d54f6ffe18df38423361a28e20234f25744afac16d9a13ef68a9dd9a80483f9bee71360c5d306308240f64b741b3d7753e48c42c09c5b08ffbf5d6da0602295c79cd1922219cdce91a9e83d02aabf2d";

fn test_rsa_n() -> num_bigint::BigUint {
    num_bigint::BigUint::parse_bytes(TEST_RSA_N_HEX.as_bytes(), 16).unwrap()
}

fn server_rsa_sign_b64(inner_json: &[u8]) -> String {
    use rexhub_drive115::constants::RSA_KEY;
    let randkey = [0u8; 16];
    let key_l = rexhub_drive115::crypto::rsa_gen_key(&randkey, 12).unwrap();
    let xored = rexhub_drive115::crypto::xor_bytes(inner_json, &RSA_KEY).unwrap();
    let tmp: Vec<u8> = xored.into_iter().rev().collect();
    let inner_xor = rexhub_drive115::crypto::xor_bytes(&tmp, &key_l).unwrap();
    let mut plain = randkey.to_vec();
    plain.extend_from_slice(&inner_xor);

    let n = test_rsa_n();
    let d = num_bigint::BigUint::parse_bytes(TEST_RSA_D_HEX.as_bytes(), 16).unwrap();
    let mut cipher = Vec::new();
    for chunk in plain.chunks(117) {
        let zeros = 128 - 2 - chunk.len();
        let mut padded = vec![0u8];
        padded.resize(1 + zeros, 0x02);
        padded.push(0x00);
        padded.extend_from_slice(chunk);
        assert_eq!(padded.len(), 128);
        let c = num_bigint::BigUint::from_bytes_be(&padded).modpow(&d, &n);
        let cb = c.to_bytes_be();
        cipher.resize(cipher.len() + (128 - cb.len()), 0);
        cipher.extend_from_slice(&cb);
    }
    BASE64_STD.encode(cipher)
}

fn client_rsa_verify_test_key(cipher_b64: &[u8]) -> rexhub_drive115::P115Result<Vec<u8>> {
    use rexhub_drive115::constants::RSA_KEY;
    let n = test_rsa_n();
    let e = num_bigint::BigUint::from(65537u64);
    let decoded = BASE64_STD
        .decode(cipher_b64)
        .map_err(|e| rexhub_drive115::P115Error::Crypto(e.to_string()))?;
    let mut data = Vec::new();
    for block in decoded.chunks(128) {
        let p = num_bigint::BigUint::from_bytes_be(block).modpow(&e, &n);
        let b = p.to_bytes_be();
        let pos = b
            .iter()
            .position(|&x| x == 0)
            .ok_or_else(|| rexhub_drive115::P115Error::Crypto("no zero separator".into()))?;
        data.extend_from_slice(&b[pos + 1..]);
    }
    let randkey_end = data.len().min(16);
    let randkey = data[..randkey_end].to_vec();
    let key_l = rexhub_drive115::crypto::rsa_gen_key(&randkey, 12)?;
    let rest = if data.len() > 16 { &data[16..] } else { &[] };
    let unxored = rexhub_drive115::crypto::xor_bytes(rest, &key_l)?;
    let tmp: Vec<u8> = unxored.into_iter().rev().collect();
    Ok(rexhub_drive115::crypto::xor_bytes(&tmp, &RSA_KEY)?)
}

#[tokio::test]
async fn download_url_web_rsa_decrypt_roundtrip_and_f3_headers_and_play_cache() {
    let server = MockServer::spawn(move |rec, _n| {
        assert_eq!(rec.path, "/files/download");
        assert_eq!(rec.method, "POST");
        let form = rec.form_pairs();
        let data_b64 = form.get("data").expect("data form field");
        // Request `data` is RSA-encrypted with 115's public key (`crypto::rsa_encrypt`); verify envelope.
        assert_eq!(
            BASE64_STD.decode(data_b64).unwrap().len() % 128,
            0,
            "request RSA ciphertext must be whole 128-byte blocks"
        );

        let now = chrono::Utc::now().timestamp();
        let inner = json!({
            "file_url": format!("https://cdn.example.com/dl/video.mkv?t={}&f=3&u=777", now + 1200),
            "file_id": "998877",
            "file_name": "video.mkv",
            "file_size": "987654321"
        });
        let enc_str = server_rsa_sign_b64(&serde_json::to_vec(&inner).unwrap());
        let sc = format!("{}={}; Path=/; HttpOnly", "a".repeat(32), "b".repeat(32));
        MockReply::json(&json!({"state": true, "data": enc_str})).with_header("Set-Cookie", &sc)
    })
    .await;

    let mut cfg = mock_client_config(server.base_url(), "UID=777_abc; CID=777; SEID=s");
    cfg.download_data_decrypt = Some(Arc::new(client_rsa_verify_test_key));
    let client = P115Client::with_config(cfg).unwrap();
    let pc = sample_pickcode(424242);

    let dl = client
        .download_url(&pc, "CustomPlayerUA/9.9", "web")
        .await
        .unwrap();
    assert!(dl.url.starts_with("https://cdn.example.com/dl/video.mkv?"));
    assert!(
        dl.expires_in > 1100 && dl.expires_in <= 1200,
        "expires_in={}",
        dl.expires_in
    );
    assert_eq!(
        dl.headers.get("User-Agent").map(String::as_str),
        Some("CustomPlayerUA/9.9")
    );
    assert_eq!(
        dl.headers.get("Cookie").map(String::as_str),
        Some(format!("{}={}; Path=/; HttpOnly", "a".repeat(32), "b".repeat(32)).as_str())
    );
    assert!(
        !client.cookie_string().contains(&"a".repeat(32)),
        "download-only authorization cookie must not pollute the account cookie jar"
    );
    assert_eq!(dl.file_name.as_deref(), Some("video.mkv"));
    assert_eq!(dl.file_size, Some(987654321));

    // play_url caches by (pickcode, UA): second call with same UA must NOT hit server again.
    let p1 = client.play_url(&pc, Some("PlayUA/1.0")).await.unwrap();
    let hits_after_first = server.path_count("/files/download");
    let p2 = client.play_url(&pc, Some("PlayUA/1.0")).await.unwrap();
    assert_eq!(p1.url, p2.url);
    assert_eq!(
        p2.headers.get("User-Agent").map(String::as_str),
        Some("PlayUA/1.0")
    );
    assert_eq!(server.path_count("/files/download"), hits_after_first);

    // Different UA invalidates cache key.
    let _ = client.play_url(&pc, Some("OtherUA/2.0")).await.unwrap();
    assert_eq!(server.path_count("/files/download"), hits_after_first + 1);

    server.stop().await;
}

fn write_test_file(dir: &TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.path().join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn make_file(bytes_len: usize) -> (TempDir, std::path::PathBuf, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..bytes_len)
        .map(|i| ((i * 131 + 17) % 251) as u8)
        .collect();
    let path = write_test_file(&dir, "local_sample.bin", &data);
    (dir, path, data)
}

fn setup_upload_routes(rec: &RequestRecord, _init_reply: &Value) -> Option<MockReply> {
    if rec.path == "/files/uploadinfo" {
        return Some(MockReply::json(&json!({
            "state": true,
            "userkey": "test_user_key_0123456789abcdef",
        })));
    }
    if rec.path == "/3.0/gettoken.php" {
        return Some(MockReply::json(&json!({
            "StatusCode": "200",
            "AccessKeyId": "LTAI5tMockAccessKey",
            "AccessKeySecret": "MockAccessSecret0123456789",
            "SecurityToken": "mock-security-token-abcdef",
            "Expiration": "2099-01-01T00:00:00Z"
        })));
    }
    None
}

#[tokio::test]
async fn upload_status2_instant_upload_and_userkey_kv_cache() {
    let init_calls = Arc::new(AtomicUsize::new(0));
    let ic = init_calls.clone();
    let pc = sample_pickcode(7777777);
    let pc_for_closure = pc.clone();
    let server = MockServer::spawn(move |rec, _n| {
        if rec.path == "/4.0/initupload.php" {
            ic.fetch_add(1, Ordering::SeqCst);
            assert!(rec.query_param("k_ec").is_some());
            assert!(rec.headers.get("user-agent").unwrap().contains("115disk/"));
            let form = initupload_form(rec);
            assert_eq!(form.get("target").map(String::as_str), Some("U_1_12345"));
            assert_eq!(form.get("filesize").map(String::as_str), Some("4096"));
            assert!(form.len() > 5);
            return MockReply {
                status: 200,
                headers: vec![("Content-Type".into(), "application/octet-stream".into())],
                body: ecdh_lz4_encrypt_json(&json!({
                    "status": 2,
                    "pickcode": pc_for_closure,
                    "state": true
                })),
            };
        }
        setup_upload_routes(rec, &json!({}))
            .unwrap_or_else(|| MockReply::json(&json!({"state": true})))
    })
    .await;

    let tmp_paths = tempfile::tempdir().unwrap();
    let paths = AppPaths::for_test(tmp_paths.path());
    let cfg = P115ClientConfig {
        paths: Some(paths.clone()),
        ..mock_client_config(server.base_url(), "UID=12345_xyz; CID=12345; SEID=s")
    };
    let client = P115Client::with_config(cfg).unwrap();

    let (_dir, file_path, _data) = make_file(4096);
    let res = client
        .upload_file(&file_path, "12345", None, UploadOptions::default())
        .await
        .unwrap();
    assert!(res.ok && res.state && res.reuse);
    assert_eq!(res.pickcode, pc);
    assert_eq!(res.id, "7777777");
    assert_eq!(
        pickcode_to_id(&res.pickcode).unwrap(),
        num_bigint::BigInt::from(7777777i64)
    );
    assert_eq!(res.sha1.len(), 40);
    assert_eq!(init_calls.load(Ordering::SeqCst), 1);

    // userkey cached to userkey_stable_points.json; subsequent user_key() does 0 HTTP calls.
    let uk1 = client.user_key().await.unwrap();
    assert_eq!(uk1, "test_user_key_0123456789abcdef");
    let before = server.path_count("/files/uploadinfo");
    let uk2 = client.user_key().await.unwrap();
    assert_eq!(uk1, uk2);
    assert_eq!(server.path_count("/files/uploadinfo"), before);
    assert!(
        paths
            .rexhub_data_dir
            .join("p115cache/userkey_stable_points.json")
            .is_file()
    );

    server.stop().await;
}

#[tokio::test]
async fn upload_status7_sign_check_then_single_oss_put_with_v1_signature() {
    let pc = sample_pickcode(555123);
    let pc_c = pc.clone();
    let init_count = Arc::new(AtomicUsize::new(0));
    let ic = init_count.clone();
    let expected_sign_val = Arc::new(Mutex::new(String::new()));
    let esv = expected_sign_val.clone();

    let (dir, file_path, data) = make_file(300);
    let expected_range_hash = hex::encode_upper(Sha1::digest(&data[10..100]));
    *expected_sign_val.lock().unwrap() = expected_range_hash.clone();

    let server = MockServer::spawn(move |rec, _n| {
        if let Some(r) = setup_upload_routes(rec, &json!({})) {
            return r;
        }
        if rec.path == "/4.0/initupload.php" {
            let idx = ic.fetch_add(1, Ordering::SeqCst);
            let form = initupload_form(rec);
            assert_eq!(
                form.get("filename").map(String::as_str),
                Some("custom_name.mkv")
            );
            assert_eq!(form.get("userid").map(String::as_str), Some("12345"));
            if idx == 0 {
                assert!(
                    form.get("sign_val")
                        .map(String::as_str)
                        .unwrap_or("")
                        .is_empty()
                );
                return MockReply {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/octet-stream".into())],
                    body: ecdh_lz4_encrypt_json(&json!({
                        "status": 7,
                        "sign_key": "sign-key-77",
                        "sign_check": "10-99",
                    })),
                };
            }
            assert_eq!(
                form.get("sign_key").map(String::as_str),
                Some("sign-key-77")
            );
            assert_eq!(
                form.get("sign_val").map(String::as_str),
                Some(esv.lock().unwrap().as_str())
            );
            return MockReply {
                status: 200,
                headers: vec![("Content-Type".into(), "application/octet-stream".into())],
                body: ecdh_lz4_encrypt_json(&json!({
                    "status": 1,
                    "bucket": "mockbucket",
                    "object": "objects/abcdef0123456789",
                    "pickcode": pc_c,
                    "callback": {
                        "callback": "{\"callbackUrl\":\"http://callback.example/\"}",
                        "callback_var": format!("{{\"x:pick_code\":\"{pc_c}\"}}")
                    }
                })),
            };
        }
        // OSS single PUT
        assert_eq!(rec.method, "PUT");
        assert_eq!(rec.path, "/mockbucket/objects/abcdef0123456789");
        assert_eq!(
            rec.headers.get("x-oss-security-token").map(String::as_str),
            Some("mock-security-token-abcdef")
        );
        let cb = rec.headers.get("x-oss-callback").unwrap();
        assert_eq!(
            String::from_utf8(BASE64_STD.decode(cb).unwrap()).unwrap(),
            "{\"callbackUrl\":\"http://callback.example/\"}"
        );
        assert!(verify_oss_signature(
            rec,
            "MockAccessSecret0123456789",
            "/mockbucket/objects/abcdef0123456789"
        ));
        MockReply {
            status: 200,
            headers: Vec::new(),
            body: b"<?xml version=\"1.0\"?><CallbackResult/>".to_vec(),
        }
    })
    .await;

    let client = P115Client::with_config(mock_client_config(
        server.base_url(),
        "UID=12345_xyz; CID=12345; SEID=s",
    ))
    .unwrap();

    let res = client
        .upload_file(
            &file_path,
            "12345",
            Some("custom_name.mkv"),
            UploadOptions::single_put(),
        )
        .await
        .unwrap();
    assert!(res.ok && !res.reuse);
    assert_eq!(res.pickcode, pc);
    assert_eq!(res.object, "objects/abcdef0123456789");
    assert_eq!(init_count.load(Ordering::SeqCst), 2);

    let oss_puts: Vec<_> = server
        .records()
        .into_iter()
        .filter(|r| r.method == "PUT" && r.path.starts_with("/mockbucket/"))
        .collect();
    assert_eq!(oss_puts.len(), 1);
    assert_eq!(oss_puts[0].body, data);
    // STS token fetched once for single PUT.
    assert_eq!(server.path_count("/3.0/gettoken.php"), 1);
    drop(dir);
    server.stop().await;
}

#[tokio::test]
async fn upload_multipart_init_parts_complete() {
    let pc = sample_pickcode(888123);
    let pc_c = pc.clone();
    let server = MockServer::spawn(move |rec, _n| {
        if let Some(r) = setup_upload_routes(rec, &json!({})) {
            return r;
        }
        if rec.path == "/4.0/initupload.php" {
            let form = initupload_form(rec);
            assert_eq!(form.get("filesize").map(String::as_str), Some("250000"));
            return MockReply {
                status: 200,
                headers: vec![("Content-Type".into(), "application/octet-stream".into())],
                body: ecdh_lz4_encrypt_json(&json!({
                    "status": 1,
                    "bucket": "mpbucket",
                    "object": "multipart_obj_key",
                    "pickcode": pc_c,
                    "callback": {
                        "callback": "{\"callbackUrl\":\"http://cb.example/mp\"}",
                        "callback_var": "{\"x:task\":\"1\"}"
                    }
                })),
            };
        }
        // Multipart initiate: POST with uploads subresource
        if rec.method == "POST" && rec.query_param("uploads").is_some() {
            assert_eq!(rec.query_param("sequential").as_deref(), Some("1"));
            assert!(verify_oss_signature(
                rec,
                "MockAccessSecret0123456789",
                "/mpbucket/multipart_obj_key"
            ));
            return MockReply {
                status: 200,
                headers: vec![("Content-Type".into(), "application/xml".into())],
                body: b"<InitiateMultipartUploadResult><Bucket>mpbucket</Bucket><Key>multipart_obj_key</Key><UploadId>MPU-UPLOAD-999</UploadId></InitiateMultipartUploadResult>".to_vec(),
            };
        }
        // Upload part: PUT with partNumber & uploadId
        if rec.method == "PUT" {
            assert_eq!(rec.query_param("uploadId").as_deref(), Some("MPU-UPLOAD-999"));
            let part_no: usize = rec.query_param("partNumber").unwrap().parse().unwrap();
            let expected_len = if part_no == 3 { 45200 } else { 102400 };
            assert_eq!(rec.body.len(), expected_len);
            let local_md5 = hex::encode(md5::Md5::digest(&rec.body));
            assert!(verify_oss_signature(
                rec,
                "MockAccessSecret0123456789",
                "/mpbucket/multipart_obj_key"
            ));
            return MockReply {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            }
            .with_header("ETag", &format!("\"{local_md5}\""));
        }
        // Complete: POST with uploadId (and no uploads param)
        if rec.method == "POST" && rec.query_param("uploadId").as_deref() == Some("MPU-UPLOAD-999") {
            let xml = String::from_utf8(rec.body.clone()).unwrap();
            assert!(xml.contains("<Part><PartNumber>1</PartNumber><ETag>\""));
            assert!(xml.contains("<PartNumber>2</PartNumber>"));
            assert!(xml.contains("<PartNumber>3</PartNumber>"));
            assert_eq!(xml.matches("<Part>").count(), 3);
            assert_eq!(rec.headers.get("content-type").map(String::as_str), Some("text/xml"));
            assert!(verify_oss_signature(
                rec,
                "MockAccessSecret0123456789",
                "/mpbucket/multipart_obj_key"
            ));
            return MockReply {
                status: 200,
                headers: vec![("Content-Type".into(), "application/xml".into())],
                body: b"<CompleteMultipartUploadResult><ETag>\"final\"</ETag></CompleteMultipartUploadResult>".to_vec(),
            };
        }
        MockReply {
            status: 404,
            headers: Vec::new(),
            body: b"unexpected route".to_vec(),
        }
    })
    .await;

    let client = P115Client::with_config(mock_client_config(
        server.base_url(),
        "UID=12345_xyz; CID=12345; SEID=s",
    ))
    .unwrap();
    let (_dir, path, data) = make_file(250_000);
    let res = client
        .upload_file(
            &path,
            "12345",
            Some("big.bin"),
            UploadOptions::default().with_partsize(102_400),
        )
        .await
        .unwrap();
    assert!(res.ok && !res.reuse);
    assert_eq!(res.filesize, 250_000);

    let part_bodies: Vec<Vec<u8>> = server
        .records()
        .into_iter()
        .filter(|r| r.method == "PUT")
        .map(|r| r.body)
        .collect();
    assert_eq!(part_bodies.len(), 3);
    assert_eq!(part_bodies[0], data[0..102400]);
    assert_eq!(part_bodies[1], data[102400..204800]);
    assert_eq!(part_bodies[2], data[204800..250000]);
    // STS cached across multipart initiate, 3 parts, complete.
    assert_eq!(server.path_count("/3.0/gettoken.php"), 1);
    server.stop().await;
}

#[tokio::test]
async fn stable_point_kv_persistence_and_expected_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::for_test(tmp.path());
    let expected_dir = paths.rexhub_data_dir.join("p115cache");
    assert_eq!(
        rexhub_drive115::stable::pickcode_stable_points_path(&paths),
        expected_dir.join("pickcode_stable_points.json")
    );

    let server = MockServer::spawn(|rec, _n| {
        if rec.path == "/files" {
            return MockReply::json(&json!({
                "state": true,
                "data": [{"pc": sample_pickcode(24680), "n": "x"}]
            }));
        }
        if rec.path == "/files/uploadinfo" {
            return MockReply::json(&json!({"state": true, "userkey": "persisted-uk-xyz"}));
        }
        MockReply::json(&json!({"state": true}))
    })
    .await;

    let c1 = P115Client::with_config(P115ClientConfig {
        paths: Some(paths.clone()),
        ..mock_client_config(server.base_url(), "UID=98765_x; CID=1; SEID=2")
    })
    .unwrap();

    // Fetch via API when KV empty -> derives 4-char point and persists.
    let sp1 = c1.pickcode_stable_point().await.unwrap();
    assert_eq!(sp1.len(), 4);
    assert!(expected_dir.join("pickcode_stable_points.json").is_file());
    assert_eq!(server.path_count("/files"), 1);

    // Second client sharing same paths reads KV without hitting /files.
    let c2 = P115Client::with_config(P115ClientConfig {
        paths: Some(paths.clone()),
        ..mock_client_config(server.base_url(), "UID=98765_x; CID=1; SEID=2")
    })
    .unwrap();
    let sp2 = c2.pickcode_stable_point().await.unwrap();
    assert_eq!(sp1, sp2);
    assert_eq!(server.path_count("/files"), 1);

    // userkey persisted and reused by a fresh client without HTTP.
    let uk1 = c1.user_key().await.unwrap();
    assert_eq!(uk1, "persisted-uk-xyz");
    assert!(expected_dir.join("userkey_stable_points.json").is_file());
    let c3 = P115Client::with_config(P115ClientConfig {
        paths: Some(paths.clone()),
        ..mock_client_config(server.base_url(), "UID=98765_x; CID=1; SEID=2")
    })
    .unwrap();
    assert_eq!(c3.user_key().await.unwrap(), uk1);
    assert_eq!(server.path_count("/files/uploadinfo"), 1);

    // StableKv direct set with a full pickcode extracts point and persists atomically.
    let kv = rexhub_drive115::stable::StableKv::from_paths(&paths);
    kv.set_user_key("999", "k999").await.unwrap();
    assert_eq!(kv.get_user_key("999").await.as_deref(), Some("k999"));
    server.stop().await;
}

#[tokio::test]
async fn fs_offline_account_and_qr_endpoints_smoke() {
    let file_pc = sample_pickcode(123321);
    let file_pc_for_mock = file_pc.clone();
    let server = MockServer::spawn(move |rec, _n| {
        match rec.path.as_str() {
            "/files" => MockReply::json(&json!({
                "state": true,
                "count": 2,
                "data": [
                    {"cid": "11", "pid": "0", "n": "目录A"},
                    {"fid": "22", "pid": "0", "aid": "1", "n": "movie.mkv", "s": "2048", "pc": file_pc_for_mock, "sha": "ABCD", "u": "987", "fc": "2048", "isf": "1"}
                ]
            })),
            "/files/add" => {
                let f = rec.form_pairs();
                assert_eq!(f.get("cname").map(String::as_str), Some("新目录"));
                MockReply::json(&json!({"state": true, "data": {"cid": "88"}}))
            }
            "/files/batch_rename" => {
                let f = rec.form_pairs();
                assert_eq!(f.get("files_new_name[22]").map(String::as_str), Some("new.mkv"));
                MockReply::json(&json!({"state": true}))
            }
            "/files/move" | "/files/copy" | "/rb/delete" => {
                let f = rec.form_pairs();
                assert!(f.contains_key("fid[0]"));
                MockReply::json(&json!({"state": true}))
            }
            "/files/get_info" => MockReply::json(&json!({"state": true, "data": [{"file_id": "22", "file_name": "movie.mkv"}]})),
            "/share/shareinfo" => MockReply::json(&json!({"state": true, "data": {"share_code": "abc"}})),
            "/" if rec.query_param("ct").as_deref() == Some("offline") => {
                MockReply::json(&json!({"state": true, "sign": "offline_sign_val", "time": 1700000000u64}))
            }
            "/web/lixian/" => {
                let ac = rec.query_param("ac").or_else(|| rec.form_pairs().get("ac").cloned());
                if ac.as_deref() == Some("add_task_url") || ac.as_deref() == Some("add_task_urls") {
                    let f = rec.form_pairs();
                    assert_eq!(f.get("sign").map(String::as_str), Some("offline_sign_val"));
                    assert_eq!(f.get("wp_path_id").map(String::as_str), Some("77"));
                    assert!(f.contains_key("url"));
                    return MockReply::json(&json!({"state": true, "errno": 0, "result": [{"state": true, "info_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}));
                }
                MockReply::json(&json!({"state": true, "tasks": [], "page": 1}))
            }
            "/android/user/space_info" => MockReply::json(&json!({
                "state": true,
                "data": {"rt_space_info": {"all_total": "1099511627776", "all_used": "5368709120"}}
            })),
            "/app/1.0/user/info" => MockReply::json(&json!({
                "state": true, "errno": 0, "user_id": 12345, "user_name": "115tester",
                "face_m": "https://img.example/face.jpg", "vip": 1, "forever": 0, "expire": "1893456000"
            })),
            "/api/1.0/alipaymini/1.0/token/" => MockReply::json(&json!({
                "state": true,
                "data": {"uid": "qr_uid_777", "time": 1700000009u64, "sign": "qrsign", "qrcode": "https://115.com/scan/dg-qr_uid_777"}
            })),
            "/get/status/" => MockReply::json(&json!({"state": true, "data": {"status": 2}})),
            "/app/1.0/alipaymini/1.0/login/qrcode/" => {
                assert_eq!(rec.form_pairs().get("account").map(String::as_str), Some("qr_uid_777"));
                MockReply::json(&json!({
                    "state": true,
                    "data": {
                        "user_id": 424242,
                        "cookie": {"SEID": "seid_val", "UID": "424242_uid", "CID": "424242", "KID": "kid_val"}
                    }
                }))
            }
            _ => MockReply {
                status: 404,
                headers: Vec::new(),
                body: format!("no route for {}", rec.path).into_bytes(),
            },
        }
    })
    .await;

    let client = P115Client::with_config(mock_client_config(
        server.base_url(),
        "UID=424242_old; CID=424242; SEID=old",
    ))
    .unwrap();

    let list = client.list_files("0", 0, 50).await.unwrap();
    assert_eq!(list.items.len(), 2);
    assert!(list.items[0].is_dir);
    assert_eq!(list.items[0].id, "11");
    let f = &list.items[1];
    assert!(!f.is_dir && f.size == 2048);
    assert_eq!(f.pickcode, file_pc);
    assert_eq!(f.raw.get("u").and_then(Value::as_str), Some("987"));
    assert_eq!(f.raw.get("isf").and_then(Value::as_str), Some("1"));

    assert_eq!(
        client.mkdir("0", "新目录").await.unwrap()["data"]["cid"],
        "88"
    );
    assert!(client.mkdir("0", "bad<>name").await.is_err());
    assert!(client.mkdir("0", "   ").await.is_err());
    client.rename("22", "new.mkv").await.unwrap();
    assert!(client.rename("22", "bad/name").await.is_err());
    client.move_files(&["22".into()], "11").await.unwrap();
    client.copy_files(&["22".into()], "11").await.unwrap();
    client.delete_files(&["22".into()]).await.unwrap();
    client.file_info("22").await.unwrap();
    client.share_info("abc").await.unwrap();

    let urls =
        vec!["magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&dn=test".to_string()];
    let add_res = client.offline_add(&urls, "77").await.unwrap();
    assert!(add_res.ok, "offline add failed: {}", add_res.message);
    assert_eq!(add_res.added, 1);
    assert_eq!(
        add_res.info_hashes,
        vec!["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]
    );
    assert_eq!(client.offline_list(1, 30).await.unwrap()["state"], true);

    let sp = client.space_info().await.unwrap();
    assert_eq!(sp.total, Some(1099511627776));
    assert_eq!(sp.used, Some(5368709120));
    let ui = client.user_info().await.unwrap();
    assert_eq!(ui.username, "115tester");
    assert!(ui.vip_active);

    let qr = client.qr_start("alipaymini").await.unwrap();
    assert_eq!(qr.qrcode, "https://yun.115.com/scan/dg-qr_uid_777");
    assert_eq!(qr.time, "1700000009");
    let st = client.qr_status(&qr.uid, &qr.time, &qr.sign).await.unwrap();
    assert!(st.done && st.ok && !st.expired);
    let done = client.qr_complete(&qr.uid, "alipaymini").await.unwrap();
    assert_eq!(
        done.cookie,
        "UID=424242_uid; CID=424242; SEID=seid_val; KID=kid_val"
    );
    assert_eq!(done.user_id, "424242");
    assert!(client.cookie_string().contains("UID=424242_uid"));

    server.stop().await;
}
