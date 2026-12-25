use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use chrono::Utc;
use futures::stream;
use md5::Digest as _;
use rexhub_core::paths::AppPaths;
use rexhub_core::state::CoreState;
use rexhub_drive115::P115Endpoints;
use rexhub_drive115::pickcode::id_to_pickcode;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;

use crate::{ExtractQuotas, PanOptions, PanService};

fn sample_pickcode(id: u64) -> String {
    id_to_pickcode(id, "0000", "a").unwrap()
}

#[derive(Clone)]
struct MockStore {
    fail_files: bool,
    fail_space: bool,
    vip: bool,
    init_status: i64,
    offline_code: i64,
    share_empty: bool,
    share_fail: bool,
    big_share: bool,
    slow_download: bool,
    folder_items: HashMap<String, Vec<Value>>,
    folder_names: HashMap<String, String>,
    offline_tasks: Vec<Value>,
    deleted_ids: Vec<String>,
    next_id: u64,
    add_share_archive_to_dest: bool,
    insert_on_offline_add: bool,
    archive_bytes: Arc<Vec<u8>>,
}

impl Default for MockStore {
    fn default() -> Self {
        Self {
            fail_files: false,
            fail_space: false,
            vip: true,
            init_status: 2,
            offline_code: 0,
            share_empty: false,
            share_fail: false,
            big_share: false,
            slow_download: false,
            folder_items: HashMap::new(),
            folder_names: HashMap::new(),
            offline_tasks: Vec::new(),
            deleted_ids: Vec::new(),
            next_id: 9000,
            add_share_archive_to_dest: false,
            insert_on_offline_add: false,
            archive_bytes: Arc::new(Vec::new()),
        }
    }
}

struct MockState {
    store: Arc<Mutex<MockStore>>,
    base: String,
    records: Arc<Mutex<Vec<ReqRecord>>>,
}

#[derive(Clone, Debug)]
struct ReqRecord {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    _headers: HeaderMap,
    body: Vec<u8>,
}

impl ReqRecord {
    fn q(&self, key: &str) -> Option<String> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    fn form(&self) -> Vec<(String, String)> {
        serde_urlencoded::from_bytes::<Vec<(String, String)>>(&self.body).unwrap_or_default()
    }

    fn form_get(&self, key: &str) -> Option<String> {
        self.form()
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

struct MockReply {
    status: u16,
    content_type: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockReply {
    fn json(v: &Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json; charset=utf-8".into(),
            headers: Vec::new(),
            body: serde_json::to_vec(v).unwrap(),
        }
    }

    fn xml(s: &str) -> Self {
        Self {
            status: 200,
            content_type: "application/xml".into(),
            headers: Vec::new(),
            body: s.as_bytes().to_vec(),
        }
    }
}

impl IntoResponse for MockReply {
    fn into_response(self) -> Response {
        let mut r = Response::new(Body::from(self.body));
        *r.status_mut() = StatusCode::from_u16(self.status).unwrap_or(StatusCode::OK);
        r.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_str(&self.content_type).unwrap(),
        );
        for (k, v) in self.headers {
            r.headers_mut().append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(&v).unwrap(),
            );
        }
        r
    }
}

struct MockServer {
    base: String,
    store: Arc<Mutex<MockStore>>,
    records: Arc<Mutex<Vec<ReqRecord>>>,
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

impl MockServer {
    fn path_count(&self, path: &str) -> usize {
        self.records
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == path)
            .count()
    }

    fn find_records(&self, method: &str, path: &str) -> Vec<ReqRecord> {
        self.records
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == method && r.path == path)
            .cloned()
            .collect()
    }

    async fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let store = Arc::new(Mutex::new(MockStore::default()));
        let records = Arc::new(Mutex::new(Vec::new()));
        let st = Arc::new(MockState {
            store: store.clone(),
            base: base.clone(),
            records: records.clone(),
        });
        let app = Router::new().fallback(any(mock_dispatch)).with_state(st);
        let cancel = CancellationToken::new();
        let child = cancel.clone();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move { child.cancelled().await })
                .await;
        });
        Self {
            base,
            store,
            records,
            cancel,
            handle: Some(handle),
        }
    }
}

fn share_page_items(store: &MockStore, offset: u64) -> (Vec<Value>, usize) {
    if store.share_empty {
        return (Vec::new(), 0);
    }
    if !store.big_share {
        return (
            vec![json!({"fid": "f_root_1", "n": "pack.zip", "s": 123})],
            1,
        );
    }
    // 230 unique IDs spread across offsets 0 (100), 100 (100 overlapping 100), 200 (31).
    let total_ids = 230u64;
    let mut all = Vec::new();
    for id in 1..=100u64 {
        all.push(id);
    }
    for id in 100..200u64 {
        all.push(id);
    }
    for id in 200..=230u64 {
        all.push(id);
    }
    let list: Vec<Value> = all
        .into_iter()
        .skip(offset as usize)
        .take(100)
        .map(|id| json!({"fid": format!("{id}"), "n": format!("f{id}.zip")}))
        .collect();
    (list, total_ids as usize)
}

async fn mock_dispatch(State(st): State<Arc<MockState>>, req: axum::extract::Request) -> Response {
    let method = req.method().as_str().to_string();
    let uri: Uri = req.uri().clone();
    let path = uri.path().to_string();
    let query: Vec<(String, String)> = uri
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let headers = req.headers().clone();
    let body = to_bytes(req.into_body(), 128 * 1024 * 1024)
        .await
        .unwrap_or_default();
    st.records.lock().unwrap().push(ReqRecord {
        method: method.clone(),
        path: path.clone(),
        query: query.clone(),
        _headers: headers,
        body: body.to_vec(),
    });

    if path == "/thumb.png" {
        return MockReply {
            status: 200,
            content_type: "image/png".into(),
            headers: Vec::new(),
            body: vec![0x89, b'P', b'N', b'G', 1, 2, 3],
        }
        .into_response();
    }
    if path == "/cdn/archive.zip" || path == "/cdn/slow.zip" {
        let slow = path == "/cdn/slow.zip";
        let bytes = st.store.lock().unwrap().archive_bytes.clone();
        if slow {
            let data = bytes.to_vec();
            let s = stream::unfold(0usize, move |pos| {
                let d = data.clone();
                async move {
                    if pos >= d.len() {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let end = (pos + 256).min(d.len());
                    Some((
                        Ok::<Bytes, std::io::Error>(Bytes::from(d[pos..end].to_vec())),
                        end,
                    ))
                }
            });
            let mut resp = Response::new(Body::from_stream(s));
            resp.headers_mut().insert(
                axum::http::header::CONTENT_LENGTH,
                HeaderValue::from_str(&bytes.len().to_string()).unwrap(),
            );
            resp.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            );
            return resp;
        }
        return Response::builder()
            .status(200)
            .header("Content-Type", "application/zip")
            .header("Content-Length", bytes.len().to_string())
            .body(Body::from(bytes.as_ref().clone()))
            .unwrap();
    }
    // OSS data plane (path-style local bucket).
    if path.starts_with("/bucket1/") {
        let qmap: BTreeMap<String, String> = query.iter().cloned().collect();
        if method == "POST" && qmap.get("uploads").map(String::as_str) == Some("1") {
            return MockReply::xml("<InitiateMultipartUploadResult><UploadId>up-1</UploadId></InitiateMultipartUploadResult>").into_response();
        }
        if method == "PUT" {
            let etag = format!("\"{}\"", hex::encode_upper(md5::Md5::digest(&body)));
            return MockReply {
                status: 200,
                content_type: "application/xml".into(),
                headers: vec![("ETag".into(), etag)],
                body: Vec::new(),
            }
            .into_response();
        }
        if method == "POST" && qmap.contains_key("uploadId") {
            return MockReply::xml(
                "<CompleteMultipartUploadResult><ETag>ok</ETag></CompleteMultipartUploadResult>",
            )
            .into_response();
        }
    }

    let mut store = st.store.lock().unwrap();
    let qget = |k: &str| {
        query
            .iter()
            .find(|(qk, _)| qk == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let reply = match (method.as_str(), path.as_str()) {
        ("GET", "/android/user/space_info") => {
            if store.fail_space {
                MockReply::json(&json!({"state": false, "errno": 99, "message": "重新登录"}))
            } else {
                MockReply::json(
                    &json!({"state": true, "data": {"rt_space_info": {"all_total": "10737418240", "all_used": "1073741824"}}}),
                )
            }
        }
        ("GET", "/app/1.0/user/info") => MockReply::json(&json!({
            "state": true,
            "user_id": "12345",
            "user_name": "RexUser",
            "face_m": "https://mock/avatar.jpg",
            "vip": if store.vip { 1 } else { 0 },
            "forever": 0,
            "expire": "1893456000"
        })),
        ("GET", "/files/index_info") => {
            if store.fail_files {
                MockReply::json(&json!({"state": false, "errno": -1, "message": "Cookie 无效"}))
            } else {
                MockReply::json(&json!({
                    "state": true,
                    "data": {"space_info": {
                        "all_total": {"size": "10737418240", "size_format": "10.0 GB"},
                        "all_use": {"size": "1073741824", "size_format": "1.0 GB"},
                        "all_remain": {"size": "9663676416", "size_format": "9.0 GB"}
                    }}
                }))
            }
        }
        ("GET", "/files") => {
            if store.fail_files {
                MockReply::json(
                    &json!({"state": false, "errno": -1, "errcode": -1, "message": "Cookie 无效或已过期"}),
                )
            } else {
                let cid = qget("cid");
                let cid = if cid.is_empty() { "0" } else { cid };
                let rows = store.folder_items.get(cid).cloned().unwrap_or_default();
                let pname = store
                    .folder_names
                    .get(cid)
                    .cloned()
                    .unwrap_or_else(|| format!("目录{cid}"));
                let path_arr = if cid == "0" {
                    json!([{"cid": "0", "name": "根目录"}])
                } else {
                    json!([{"cid": "0", "name": "根目录"}, {"cid": cid, "name": pname}])
                };
                MockReply::json(
                    &json!({"state": true, "count": rows.len(), "data": rows, "path": path_arr}),
                )
            }
        }
        ("POST", "/files/add") => {
            if store.fail_files {
                return MockReply::json(
                    &json!({"state": false, "errno": -1, "message": "模拟新建失败"}),
                )
                .into_response();
            }
            let f: HashMap<String, String> =
                serde_urlencoded::from_bytes(&body).unwrap_or_default();
            let pid = f.get("pid").cloned().unwrap_or_else(|| "0".into());
            let cname = f.get("cname").cloned().unwrap_or_default();
            store.next_id += 1;
            let cid = store.next_id.to_string();
            store
                .folder_items
                .entry(pid)
                .or_default()
                .push(json!({"cid": cid, "n": cname, "s": 0}));
            MockReply::json(&json!({"state": true, "cid": cid, "data": {"cid": cid}}))
        }
        ("POST", "/files/batch_rename") => {
            let pairs: Vec<(String, String)> =
                serde_urlencoded::from_bytes(&body).unwrap_or_default();
            for (k, name) in pairs {
                if let Some(fid) = k
                    .strip_prefix("files_new_name[")
                    .and_then(|s| s.strip_suffix(']'))
                {
                    for rows in store.folder_items.values_mut() {
                        for row in rows.iter_mut() {
                            let match_id = row.get("fid").map(rexhub_str) == Some(fid.to_string())
                                || row.get("cid").map(rexhub_str) == Some(fid.to_string());
                            if match_id {
                                row["n"] = Value::String(name.clone());
                            }
                        }
                    }
                }
            }
            MockReply::json(&json!({"state": true}))
        }
        ("POST", "/rb/delete") => {
            let pairs: Vec<(String, String)> =
                serde_urlencoded::from_bytes(&body).unwrap_or_default();
            let ids: Vec<String> = pairs
                .into_iter()
                .filter(|(k, _)| k.starts_with("fid["))
                .map(|(_, v)| v)
                .collect();
            store.deleted_ids.extend(ids.clone());
            for rows in store.folder_items.values_mut() {
                rows.retain(|r| {
                    let fid = r.get("fid").map(rexhub_str).unwrap_or_default();
                    let cid = r.get("cid").map(rexhub_str).unwrap_or_default();
                    !ids.contains(&fid) && !ids.contains(&cid)
                });
            }
            MockReply::json(&json!({"state": true}))
        }
        ("POST", "/files/move") | ("POST", "/files/copy") => {
            MockReply::json(&json!({"state": true}))
        }
        ("GET", "/share/snap") => {
            let offset = qget("offset").parse::<u64>().unwrap_or(0);
            let (list, count) = share_page_items(&store, offset);
            MockReply::json(&json!({"state": true, "data": {"list": list, "count": count}}))
        }
        ("POST", "/share/receive") => {
            if store.share_fail {
                MockReply::json(
                    &json!({"state": false, "errcode": 41001, "message": "分享转存失败原因"}),
                )
            } else {
                if store.add_share_archive_to_dest {
                    let f: HashMap<String, String> =
                        serde_urlencoded::from_bytes(&body).unwrap_or_default();
                    let cid = f.get("cid").cloned().unwrap_or_else(|| "0".into());
                    store.next_id += 1;
                    let fid = format!("recv{}", store.next_id);
                    store
                        .folder_items
                        .entry(cid)
                        .or_default()
                        .push(json!({"fid": fid, "n": "Movie.zip", "s": 4096, "pc": sample_pickcode(500)}));
                }
                MockReply::json(&json!({"state": true}))
            }
        }
        ("GET", "/") if qget("ac") == "space" => MockReply::json(&json!({
            "state": true,
            "sign": "mock-sign",
            "time": "1700000000",
            "quota": 12,
            "quota_total": 20,
            "limit": 1073741824,
            "size": "9GB"
        })),
        ("POST", "/lixianssp/") => {
            // lixianssp 响应外层 data 为空字符串 -> Python 与 Rust 均跳过内层 rsa_decrypt
            MockReply::json(&json!({"state": true, "data": ""}))
        }
        ("GET", "/web/lixian/") if qget("ac") == "task_lists" => MockReply::json(&json!({
            "state": true,
            "quota": 12,
            "total": 20,
            "count": store.offline_tasks.len(),
            "page": 1,
            "page_count": 1,
            "tasks": store.offline_tasks,
        })),
        ("POST", "/web/lixian/") => {
            let ac = qget("ac").to_string();
            if ac == "add_task_url" || ac == "add_task_urls" {
                if store.insert_on_offline_add {
                    let f: HashMap<String, String> =
                        serde_urlencoded::from_bytes(&body).unwrap_or_default();
                    let pid = f.get("wp_path_id").cloned().unwrap_or_else(|| "0".into());
                    store
                        .folder_items
                        .entry(pid)
                        .or_default()
                        .push(json!({"fid": "offNew1", "n": "OfflinePack.zip", "s": 123}));
                }
                if store.offline_code != 0 {
                    MockReply::json(
                        &json!({"state": false, "errcode": store.offline_code, "message": "云下载任务已存在"}),
                    )
                } else {
                    MockReply::json(
                        &json!({"state": true, "errcode": 0, "result": [{"state": true}]}),
                    )
                }
            } else {
                MockReply::json(&json!({"state": true, "errcode": 0}))
            }
        }
        ("GET", "/web/") => {
            let ac = qget("ac");
            if ac == "task_lists" {
                MockReply::json(&json!({
                    "state": true, "page": 1, "page_count": 1, "quota": 15, "total": 20,
                    "tasks": [{"info_hash": "h1", "name": "task-a", "size": "100", "add_time": "10", "display_status": "downloading", "status_text": "下载中", "display_percent": "40", "url": "magnet:x", "available_actions": ["delete"]}]
                }))
            } else {
                MockReply::json(
                    &json!({"state": true, "total_count": 5, "downloading_count": 2, "failed_count": 1, "finished_count": 2}),
                )
            }
        }
        ("POST", "/web/") => MockReply::json(&json!({"state": true, "errcode": 0})),
        ("POST", "/4.0/initupload.php") => {
            if store.init_status == 1 {
                MockReply::json(&json!({
                    "state": true, "status": 1, "pickcode": sample_pickcode(77777),
                    "bucket": "bucket1", "object": "obj1",
                    "callback": {"callback": "{\"status\":\"ok\"}", "callback_var": "{\"x\":1}"}
                }))
            } else {
                MockReply::json(
                    &json!({"state": true, "status": 2, "pickcode": sample_pickcode(77777)}),
                )
            }
        }
        ("GET", "/files/uploadinfo") => {
            MockReply::json(&json!({"state": true, "userkey": "0123456789abcdef0123456789abcdef"}))
        }
        ("GET", "/3.0/gettoken.php") => MockReply::json(&json!({
            "AccessKeyId": "AKIDMOCK", "AccessKeySecret": "SECRETMOCK",
            "SecurityToken": "TOKENMOCK", "Expiration": "2099-01-01T00:00:00Z"
        })),
        ("POST", "/files/download") => {
            let path_name = if store.slow_download {
                "/cdn/slow.zip"
            } else {
                "/cdn/archive.zip"
            };
            MockReply::json(&json!({
                "state": true,
                "data": {"file_url": format!("{}{}?t={}&f=1", st.base, path_name, Utc::now().timestamp() + 3600)}
            }))
        }
        ("POST", "/ajax_request/get_pic_url") => MockReply::json(&json!({
            "state": true, "data": {"json": [format!("{}/thumb.png?a=1", st.base)]}
        })),
        ("POST", "/api/1.0/web/1.0/imgload/get_pic_url") => MockReply::json(&json!({
            "state": true, "data": [{"json": format!("{}/thumb.png?a=0", st.base)}]
        })),
        ("GET", "/api/1.0/alipaymini/1.0/token/") | ("GET", "/api/1.0/web/1.0/token/") => {
            MockReply::json(&json!({
                "state": true, "data": {"uid": "qr-uid-1", "time": "1700000000", "sign": "qr-sign", "qrcode": "https://115.com/scan/x"}
            }))
        }
        ("GET", "/get/status/") => MockReply::json(&json!({"state": true, "data": {"status": 2}})),
        ("POST", "/app/1.0/alipaymini/1.0/login/qrcode/")
        | ("POST", "/app/1.0/web/1.0/login/qrcode/") => MockReply::json(&json!({
            "state": true,
            "data": {"user_id": "12345", "cookie": {"KID": "kid-v", "SEID": "seid-v", "CID": "cid-v", "UID": "12345_uid"}}
        })),
        // Extraction cloud endpoints (VIP tests)
        ("POST", "/files/push_extract") => {
            MockReply::json(&json!({"state": true, "unzip_status": 4}))
        }
        ("GET", "/files/push_extract") => {
            MockReply::json(&json!({"state": true, "unzip_status": 4}))
        }
        ("GET", "/files/extract_info") => MockReply::json(&json!({
            "state": true, "data": {"list": [{"file_name": "hello.txt", "file_category": 1}], "next_marker": ""}
        })),
        ("POST", "/files/add_extract_file") => {
            let f: HashMap<String, String> =
                serde_urlencoded::from_bytes(&body).unwrap_or_default();
            let to_pid = f.get("to_pid").cloned().unwrap_or_else(|| "0".into());
            let sz = store
                .folder_items
                .values()
                .flat_map(|r| r.iter())
                .map(|r| r.get("s").and_then(Value::as_i64).unwrap_or(0))
                .max()
                .unwrap_or(20_000)
                .max(20_000);
            store
                .folder_items
                .entry(to_pid)
                .or_default()
                .push(json!({"fid": "cloudOut1", "n": "hello.txt", "s": sz}));
            MockReply::json(&json!({"state": true, "extract_id": "ex-1"}))
        }
        ("GET", "/files/add_extract") => {
            MockReply::json(&json!({"state": true, "data": {"progress": 100}}))
        }
        _ => MockReply {
            status: 404,
            content_type: "application/json".into(),
            headers: Vec::new(),
            body: b"{\"state\":false,\"error\":\"not mocked\"}".to_vec(),
        },
    };
    reply.into_response()
}

fn rexhub_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

struct TestApp {
    base: String,
    client: reqwest::Client,
    state: CoreState,
    _temp: TempDir,
    mock: MockServer,
    admin_token: String,
    user_token: String,
    app_cancel: CancellationToken,
    app_handle: Option<JoinHandle<()>>,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        self.app_cancel.cancel();
        if let Some(h) = self.app_handle.take() {
            h.abort();
        }
    }
}

impl TestApp {
    async fn new(opts: Option<PanOptions>) -> Self {
        let mock = MockServer::spawn().await;
        Self::with_mock(mock, opts).await
    }

    async fn with_mock(mock: MockServer, opts: Option<PanOptions>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_test(temp.path());
        let state = CoreState::init_with_paths(paths).await.unwrap();
        sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, ?)")
            .bind("admin")
            .bind("x")
            .bind(1)
            .execute(&state.sqlite)
            .await
            .unwrap();
        sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, ?)")
            .bind("user")
            .bind("x")
            .bind(0)
            .execute(&state.sqlite)
            .await
            .unwrap();
        let admin_token = state.auth.create_session(1, 30).await.unwrap();
        let user_token = state.auth.create_session(2, 30).await.unwrap();

        let mut pan_opts = PanOptions {
            min_request_interval: Duration::from_millis(1),
            share_page_interval: Duration::from_millis(1),
            offline_request_gap: Duration::from_millis(1),
            rename_poll_interval: Duration::from_millis(20),
            rename_settle_delay: Duration::from_millis(10),
            cloud_poll_interval: Duration::from_millis(20),
            cloud_ready_wait: Duration::from_millis(50),
            cloud_verify_settle: Duration::from_millis(30),
            ..Default::default()
        };
        if let Some(custom) = opts {
            pan_opts = custom;
            if pan_opts.min_request_interval.is_zero() {
                pan_opts.min_request_interval = Duration::from_millis(1);
            }
        }
        let endpoints = P115Endpoints::for_base(&mock.base);
        let svc = PanService::with_options(state.clone(), endpoints, pan_opts);
        let router: Router = svc.router();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app_cancel = CancellationToken::new();
        let child = app_cancel.clone();
        let app_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { child.cancelled().await })
                .await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        Self {
            base,
            client,
            state,
            _temp: temp,
            mock,
            admin_token,
            user_token,
            app_cancel,
            app_handle: Some(app_handle),
        }
    }

    async fn seed_cookie(&self) {
        self.seed_cookie_full("UID=12345_abc; CID=12345; SEID=seid123; KID=kid1")
            .await;
    }

    async fn seed_cookie_full(&self, cookie: &str) {
        self.state
            .settings
            .put("p115", json!({"cookie": cookie, "folder_cid": "0", "folder_name": "", "targets": {"search": {"folder_cid": "0", "folder_name": ""}}}))
            .await
            .unwrap();
    }

    fn req(
        &self,
        method: &str,
        path: &str,
        who: Option<&str>,
        body: Option<Value>,
    ) -> reqwest::RequestBuilder {
        let mut b = self.client.request(
            method.parse::<reqwest::Method>().unwrap(),
            format!("{}{}", self.base, path),
        );
        if let Some(t) = who {
            b = b.bearer_auth(t);
        }
        if let Some(v) = body {
            b = b.json(&v);
        }
        b
    }

    async fn admin(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let resp = self
            .req(method, path, Some(&self.admin_token), body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let v = resp.json::<Value>().await.unwrap_or(Value::Null);
        (status, v)
    }
}

#[tokio::test]
async fn routes_match_ownership_and_rbac_matrix() {
    let app = TestApp::new(None).await;
    app.seed_cookie().await;
    let ownership: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract/crate_route_ownership.json"
    )))
    .unwrap();
    let owned: BTreeSet<String> = ownership["rexhub-pan"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(owned.len(), 35, "ownership set must have 35 routes");
    let hardcoded: BTreeSet<String> = [
        "GET /api/pan/account",
        "GET /api/pan/cloud",
        "POST /api/pan/cloud",
        "POST /api/pan/cloud/clear",
        "POST /api/pan/cloud/delete",
        "POST /api/pan/cloud/retry",
        "POST /api/pan/copy",
        "POST /api/pan/delete",
        "GET /api/pan/extract/config",
        "PUT /api/pan/extract/config",
        "GET /api/pan/extract/preview",
        "POST /api/pan/extract/start",
        "GET /api/pan/extract/status",
        "POST /api/pan/extract/stop",
        "POST /api/pan/folder",
        "GET /api/pan/list",
        "POST /api/pan/move",
        "POST /api/pan/offline",
        "GET /api/pan/play",
        "GET /api/pan/progress",
        "PUT /api/pan/progress",
        "POST /api/pan/rename",
        "POST /api/pan/rename-batch",
        "POST /api/pan/save",
        "POST /api/pan/share",
        "GET /api/pan/thumb",
        "POST /api/pan/upload",
        "GET /api/settings/p115",
        "PUT /api/settings/p115",
        "POST /api/settings/p115/folders",
        "POST /api/settings/p115/qrcode/complete",
        "POST /api/settings/p115/qrcode/start",
        "POST /api/settings/p115/qrcode/status",
        "GET /api/settings/p115/status",
        "POST /api/settings/p115/validate",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(owned, hardcoded);

    let rbac: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract/rbac_matrix.json"
    )))
    .unwrap();
    let mut checked = 0usize;
    for row in rbac["routes"].as_array().unwrap() {
        let method = row["method"].as_str().unwrap();
        let path = row["path"].as_str().unwrap();
        let key = format!("{method} {path}");
        if !owned.contains(&key) {
            continue;
        }
        checked += 1;
        let expected_auth = row["auth"].as_str().unwrap();
        // Python 手动鉴权路由在 body 参数校验之后鉴权：这里给满足约束的 body 测 RBAC 401/403
        let valid_body = if path == "/api/pan/offline" || path == "/api/pan/share" {
            json!({"urls": ["magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]})
        } else {
            json!({})
        };
        // Anonymous -> 401
        let r = app
            .req(method, path, None, Some(valid_body.clone()))
            .send()
            .await
            .unwrap();
        if path == "/api/pan/upload" {
            // 非 multipart 缺少 file 字段时 Python FastAPI 同样先返回 422（缺少必填参数：file）
            assert_eq!(
                r.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "anonymous {key}"
            );
            continue;
        }
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "anonymous {key}");
        let body: Value = r.json().await.unwrap();
        let want_detail = if path.starts_with("/api/settings/") {
            "未登录"
        } else {
            "登录已过期，请重新登录"
        };
        assert_eq!(body["detail"], want_detail, "{key} 401 detail");

        // Normal user
        let r = app
            .req(method, path, Some(&app.user_token), Some(valid_body))
            .send()
            .await
            .unwrap();
        let st = r.status();
        if expected_auth == "admin" {
            assert_eq!(st, StatusCode::FORBIDDEN, "normal user {key}");
            let body: Value = r.json().await.unwrap();
            assert_eq!(body["detail"], "需要管理员权限");
        } else {
            assert_ne!(st, StatusCode::UNAUTHORIZED, "session user {key}");
            assert_ne!(st, StatusCode::FORBIDDEN, "session user {key}");
            assert_ne!(st, StatusCode::NOT_FOUND, "route missing {key}");
            assert_ne!(st, StatusCode::METHOD_NOT_ALLOWED, "method missing {key}");
        }
    }
    assert_eq!(checked, 35);

    // Wrong methods on registered paths are not accidentally accepted.
    assert_eq!(
        app.req("GET", "/api/pan/save", Some(&app.admin_token), None)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        app.req("PUT", "/api/pan/account", Some(&app.admin_token), None)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        app.req("DELETE", "/api/settings/p115", Some(&app.admin_token), None)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );

    // Query validation returns top-level detail + errors and Chinese detail.
    let r = app
        .client
        .get(format!("{}/api/pan/list?limit=0", app.base))
        .bearer_auth(&app.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let v: Value = r.json().await.unwrap();
    assert!(v["detail"].as_str().unwrap().contains("limit"));
    assert!(v["errors"].is_array());
    let r = app
        .client
        .get(format!("{}/api/pan/play", app.base))
        .bearer_auth(&app.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.json::<Value>().await.unwrap()["detail"],
        "缺少必填参数：query.pickcode"
    );

    // Body length limits and type errors.
    let (st, v) = app
        .admin("POST", "/api/pan/share", Some(json!({"urls": []})))
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(v["detail"], "请至少提供 1 条可转存链接");
    assert!(v["errors"].is_array());
    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/offline",
            Some(json!({"urls": vec!["magnet:x"; 51]})),
        )
        .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(v["detail"], "单批链接过多（上限 50 条），请分批提交");
}

#[tokio::test]
async fn settings_p115_crud_status_folders_validate_and_qr() {
    let app = TestApp::new(None).await;
    // Unconfigured GET and status
    let (st, v) = app.admin("GET", "/api/settings/p115", None).await;
    assert_eq!(st, 200);
    assert_eq!(v["status"], 200);
    assert_eq!(v["message"], "not_configured");
    assert_eq!(v["data"]["hasCookie"], false);
    assert_eq!(v["data"]["makerKinds"].as_array().unwrap().len(), 6);

    let (st, v) = app
        .admin(
            "PUT",
            "/api/settings/p115",
            Some(json!({"cookie": "", "validate": false})),
        )
        .await;
    assert_eq!(st, 400);
    assert_eq!(v["detail"], "请先填写 Cookie");

    let cookie = "UID=12345_abcdef; CID=12345; SEID=xyz; KID=k";
    let (st, v) = app.admin("PUT", "/api/settings/p115", Some(json!({
        "cookie": cookie,
        "folderCid": "321",
        "label": "主盘",
        "validate": false,
        "makerTargets": {"china": {"folderCid": "901", "folderName": "国产"}, "western": {"folderCid": "", "folderName": ""}}
    }))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["message"], "已保存");
    assert_eq!(v["data"]["configured"], true);
    assert_eq!(v["data"]["folderCid"], "321");
    assert_eq!(v["data"]["label"], "主盘");
    assert_eq!(v["data"]["cookieHint"], "12345_abcdef");
    assert!(
        v["data"].get("cookie").is_none(),
        "cookie plaintext must not leak"
    );
    assert_eq!(v["data"]["makerTargets"]["china"]["folderCid"], "901");

    // Empty cookie retains previous cookie.
    let (st, v) = app
        .admin(
            "PUT",
            "/api/settings/p115",
            Some(json!({"cookie": "", "label": "改名", "validate": false})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["data"]["label"], "改名");
    assert_eq!(v["data"]["hasCookie"], true);
    assert_eq!(app.state.settings.get_dict("p115").await["cookie"], cookie);

    // Validate via mock: require_cookie_parts + /files + sign/quota/space.
    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/validate",
            Some(json!({"folderCid": "321"})),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["folderName"], "目录321");
    assert_eq!(v["data"]["quota"], 12);
    assert_eq!(v["data"]["offlineLimit"], 1073741824);
    assert_eq!(v["data"]["spaceTotalText"], "10.0 GB");

    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/validate",
            Some(json!({"cookie": "UID=12345_only"})),
        )
        .await;
    assert_eq!(st, 400);
    assert!(v["detail"].as_str().unwrap().contains("Cookie 缺少 CID"));

    // Status live endpoint
    let files_before = app.mock.path_count("/files");
    let sign_before = app.mock.path_count("/");
    let quota_before = app.mock.path_count("/web/lixian/");
    let space_before = app.mock.path_count("/files/index_info");
    let (st, v) = app.admin("GET", "/api/settings/p115/status", None).await;
    assert_eq!(st, 200);
    assert_eq!(v["data"]["authOk"], true);
    assert_eq!(v["data"]["quota"], 12);
    assert_eq!(v["data"]["spaceUsedText"], "1.0 GB");
    assert_eq!(v["data"]["offlineLimit"], 1073741824);
    // 状态接口复用校验结果，不应重复请求离线签名/额度/空间接口
    assert_eq!(app.mock.path_count("/files") - files_before, 1);
    assert_eq!(app.mock.path_count("/") - sign_before, 1);
    assert_eq!(app.mock.path_count("/web/lixian/") - quota_before, 1);
    assert_eq!(app.mock.path_count("/files/index_info") - space_before, 1);

    app.mock.store.lock().unwrap().fail_files = true;
    let (_, v) = app.admin("GET", "/api/settings/p115/status", None).await;
    assert_eq!(v["message"], "auth_failed");
    assert_eq!(v["data"]["authOk"], false);
    assert_eq!(v["data"]["quota"], Value::Null);
    app.mock.store.lock().unwrap().fail_files = false;

    // Folders filters directories only
    app.mock.store.lock().unwrap().folder_items.insert(
        "0".into(),
        vec![
            json!({"cid": "11", "n": "DirA"}),
            json!({"fid": "99", "cid": "11", "n": "FileB"}),
        ],
    );
    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/folders",
            Some(json!({"cid": "0"})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["data"]["folders"], json!([{"cid": "11", "name": "DirA"}]));
    assert_eq!(v["data"]["path"][0]["name"], "根目录");

    // PUT with validate=true auto-fills folder name
    let (st, v) = app
        .admin(
            "PUT",
            "/api/settings/p115",
            Some(json!({"cookie": cookie, "folderCid": "321", "validate": true})),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["folderName"], "目录321");
    assert_eq!(v["message"], "连通正常（目录 + 离线签名）");

    // QR start -> status -> complete saves cookie, never returns cookie string.
    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/qrcode/start",
            Some(json!({"app": "alipaymini"})),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["uid"], "qr-uid-1");
    assert_eq!(v["data"]["qrcode"], "https://yun.115.com/scan/dg-qr-uid-1");
    assert_eq!(v["data"]["apps"].as_array().unwrap().len(), 10);
    assert!(v["data"].get("qrImage").is_some());

    // Optional body can be omitted entirely.
    let r = app
        .client
        .post(format!("{}/api/settings/p115/qrcode/start", app.base))
        .bearer_auth(&app.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/qrcode/status",
            Some(json!({"uid": "qr-uid-1", "time": 1700000000, "sign": "qr-sign"})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["data"]["status"], 2);
    assert_eq!(v["data"]["statusLabel"], "已确认");
    assert_eq!(v["data"]["done"], true);
    assert_eq!(v["data"]["expired"], false);

    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/qrcode/complete",
            Some(json!({"uid": "qr-uid-1", "app": "alipaymini", "save": true})),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["message"], "扫码登录成功，已保存 Cookie");
    assert_eq!(v["data"]["saved"], true);
    assert!(v["data"].get("cookie").is_none());
    assert_eq!(v["data"]["folderCid"], "321");
    let stored_cookie = app.state.settings.get_dict("p115").await["cookie"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        stored_cookie.starts_with("UID=12345_uid; CID=cid-v; SEID=seid-v; KID=kid-v"),
        "{stored_cookie}"
    );

    // Save=false does not overwrite stored cookie.
    let prev = stored_cookie.clone();
    let (st, v) = app
        .admin(
            "POST",
            "/api/settings/p115/qrcode/complete",
            Some(json!({"uid": "qr-uid-1", "save": false})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["data"]["saved"], false);
    assert_eq!(app.state.settings.get_dict("p115").await["cookie"], prev);
}

#[tokio::test]
async fn account_list_and_file_operations_and_progress() {
    let app = TestApp::new(None).await;
    // Unbound account returns snapshot unbound, and list returns 409.
    let (st, v) = app.admin("GET", "/api/pan/account", None).await;
    assert_eq!(st, 200);
    assert_eq!(v["bound"], false);
    assert_eq!(v["status"], "unbound");
    assert_eq!(app.admin("GET", "/api/pan/list", None).await.0, 409);
    assert!(
        app.admin("GET", "/api/pan/list", None).await.1["detail"]
            .as_str()
            .unwrap()
            .contains("尚未绑定")
    );

    app.seed_cookie().await;
    // 并发刷新账号卡片时单飞：两个请求只应触发一次上游账号/空间查询
    let space_before = app.mock.path_count("/android/user/space_info");
    let info_before = app.mock.path_count("/app/1.0/user/info");
    let (a, b) = tokio::join!(
        app.admin("GET", "/api/pan/account", None),
        app.admin("GET", "/api/pan/account", None),
    );
    assert_eq!(a.0, 200);
    assert_eq!(b.0, 200);
    assert_eq!(a.1["status"], "ok");
    assert_eq!(b.1["status"], "ok");
    assert_eq!(
        app.mock.path_count("/android/user/space_info") - space_before,
        1
    );
    assert_eq!(app.mock.path_count("/app/1.0/user/info") - info_before, 1);

    let (st, v) = app.admin("GET", "/api/pan/account", None).await;
    assert_eq!(st, 200);
    assert_eq!(v["status"], "ok");
    assert_eq!(v["username"], "RexUser");
    assert_eq!(v["total"], 10737418240i64);
    assert_eq!(v["used"], 1073741824i64);
    assert_eq!(v["vip_active"], true);
    assert!(
        app.state
            .paths
            .rexhub_data_dir
            .join("115_pan.json")
            .exists()
    );
    let raw_cache =
        fs::read_to_string(app.state.paths.rexhub_data_dir.join("115_pan.json")).unwrap();
    assert!(
        !raw_cache.contains("SEID"),
        "auth cache file must never store cookie"
    );

    app.mock.store.lock().unwrap().folder_items.insert("0".into(), vec![
        json!({"cid": "10", "n": "FolderA", "s": "0", "te": "100"}),
        json!({"fid": "20", "n": "Video.mp4", "s": "2048", "pc": "pc123", "sha": "SH", "tp": "200"}),
    ]);
    let (st, v) = app
        .admin("GET", "/api/pan/list?cid=0&offset=0&limit=50", None)
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["total"], 2);
    assert_eq!(
        v["items"][0],
        json!({"id": "10", "name": "FolderA", "is_dir": true, "size": 0, "pickcode": "", "sha1": "", "updated_at": 100})
    );
    assert_eq!(v["items"][1]["is_dir"], false);
    assert_eq!(v["items"][1]["pickcode"], "pc123");

    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/folder",
            Some(json!({"cid": "0", "name": "新目录"})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["ok"], true);
    assert!(!v["cid"].as_str().unwrap().is_empty());
    assert_eq!(
        app.admin(
            "POST",
            "/api/pan/folder",
            Some(json!({"cid": "0", "name": ""}))
        )
        .await
        .1["detail"],
        "请输入文件夹名称"
    );
    assert_eq!(
        app.admin(
            "POST",
            "/api/pan/folder",
            Some(json!({"cid": "0", "name": "a<b"}))
        )
        .await
        .1["detail"],
        "文件夹名称不能包含 < > \" 字符"
    );

    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/rename",
            Some(json!({"id": "20", "name": "Movie.mp4"})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v, json!({"ok": true, "id": "20", "name": "Movie.mp4"}));
    let ren_recs = app.mock.find_records("POST", "/files/batch_rename");
    assert_eq!(
        ren_recs
            .last()
            .unwrap()
            .form_get("files_new_name[20]")
            .as_deref(),
        Some("Movie.mp4")
    );

    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/rename-batch",
            Some(json!({"items": [{"id": "20", "name": "B.mp4"}, {"id": "21", "name": "C.mkv"}]})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v, json!({"ok": true, "count": 2}));

    for ep in ["move", "copy"] {
        let (st, v) = app
            .admin(
                "POST",
                &format!("/api/pan/{ep}"),
                Some(json!({"ids": ["20", " 21 "], "cid": "77"})),
            )
            .await;
        assert_eq!(st, 200);
        assert_eq!(v, json!({"ok": true, "count": 2}));
        let recs = app.mock.find_records("POST", &format!("/files/{ep}"));
        let last = recs.last().unwrap();
        assert_eq!(last.form_get("fid[0]").as_deref(), Some("20"));
        assert_eq!(last.form_get("fid[1]").as_deref(), Some("21"));
        assert_eq!(last.form_get("pid").as_deref(), Some("77"));
    }

    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/delete",
            Some(json!({"ids": ["20", "10"]})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v, json!({"ok": true, "count": 2}));
    let del = app.mock.find_records("POST", "/rb/delete");
    assert_eq!(
        del.last().unwrap().form_get("fid[0]").as_deref(),
        Some("20")
    );

    // Upstream failure mapping to 502 with Chinese detail.
    app.mock.store.lock().unwrap().fail_files = true;
    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/folder",
            Some(json!({"cid": "0", "name": "WillFailDir"})),
        )
        .await;
    assert_eq!(st, 502);
    assert!(v["detail"].as_str().unwrap().contains("新建文件夹失败"));
    app.mock.store.lock().unwrap().fail_files = false;

    // Progress per user + legacy admin visibility + auto-delete finished.
    let (st, v) = app
        .admin(
            "PUT",
            "/api/pan/progress",
            Some(json!({"pickcode": "pc1", "position": 12.5, "duration": 100})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["item"]["pickcode"], "pc1");
    let items = app.admin("GET", "/api/pan/progress", None).await.1;
    assert_eq!(items["items"].as_array().unwrap().len(), 1);

    let u_resp = app
        .req("GET", "/api/pan/progress", Some(&app.user_token), None)
        .send()
        .await
        .unwrap();
    assert_eq!(u_resp.json::<Value>().await.unwrap()["items"], json!([]));
    let u_put = app
        .client
        .put(format!("{}/api/pan/progress", app.base))
        .bearer_auth(&app.user_token)
        .json(&json!({"pickcode": "upc", "position": 30, "duration": 100}))
        .send()
        .await
        .unwrap();
    assert_eq!(u_put.status(), StatusCode::OK);
    assert_eq!(
        app.admin("GET", "/api/pan/progress", None).await.1["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Seed legacy non-scoped progress record; only admin includes it.
    let pfile = app.state.paths.rexhub_data_dir.join("progress.json");
    app.state
        .json
        .write_value(
            &pfile,
            &json!({"items": {
                "legacyCode": {"position": 15, "duration": 100, "updated_at": 9999999999.0}
            }}),
        )
        .unwrap();
    assert_eq!(
        app.admin("GET", "/api/pan/progress", None).await.1["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let user_items = app
        .client
        .get(format!("{}/api/pan/progress", app.base))
        .bearer_auth(&app.user_token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(user_items["items"], json!([]));

    // Position near end removes record.
    let v = app
        .admin(
            "PUT",
            "/api/pan/progress",
            Some(json!({"pickcode": "upc", "position": 98, "duration": 100})),
        )
        .await
        .1;
    assert_eq!(v, json!({"item": Value::Null}));
    assert_eq!(
        app.admin("PUT", "/api/pan/progress", Some(json!({"pickcode": "  "})))
            .await
            .0,
        400
    );
}

#[tokio::test]
async fn save_to_drive_share_pagination_password_and_target_resolution() {
    let opts = PanOptions {
        min_request_interval: Duration::from_millis(1),
        share_page_interval: Duration::from_millis(2),
        offline_request_gap: Duration::from_millis(1),
        rename_poll_interval: Duration::from_millis(10),
        rename_settle_delay: Duration::from_millis(5),
        ..Default::default()
    };
    let app = TestApp::new(Some(opts)).await;
    app.seed_cookie().await;
    app.mock.store.lock().unwrap().big_share = true;
    app.mock.store.lock().unwrap().add_share_archive_to_dest = true;

    // Configure source-specific and maker region directories.
    let (st, _) = app.admin("PUT", "/api/settings/p115", Some(json!({
        "validate": false,
        "targets": {
            "search": {"folderCid": "10", "folderName": "搜索目录"},
            "movie": {"folderCid": "20", "folderName": "电影目录"},
            "media": {"folderCid": "70", "folderName": "影视兜底"}
        },
        "makerTargets": {"china": {"folderCid": "901", "folderName": "国产"}, "western": {"folderCid": "902", "folderName": "欧美"}}
    }))).await;
    assert_eq!(st, 200);

    // Share link with URL password -> /api/pan/share to maker china target, password tags newly received archive.
    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/share",
            Some(json!({
                "urls": ["https://115.com/s/AbCdEf12?password=urlPwd"],
                "source": "maker",
                "kindHint": "china",
                "password": "pwTag"
            })),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["status"], 200);
    assert_eq!(v["data"]["ok"], true);
    assert_eq!(v["data"]["destCid"], "901");
    assert_eq!(v["data"]["destName"], "国产");
    assert_eq!(v["data"]["makerKind"], "china");
    assert_eq!(v["data"]["received"], 1);
    assert_eq!(v["data"]["tagged"], 1);
    assert!(v["message"].as_str().unwrap().contains("直存「国产」"));
    // 3 pages fetched with offsets 0, 100, 200
    let snaps = app.mock.find_records("GET", "/share/snap");
    let offsets: Vec<String> = snaps.iter().filter_map(|r| r.q("offset")).collect();
    assert_eq!(offsets, vec!["0", "100", "200"]);
    let receive = app.mock.find_records("POST", "/share/receive");
    let last_recv = receive.last().unwrap();
    let fid_joined = last_recv.form_get("file_id").unwrap();
    let file_ids: Vec<&str> = fid_joined.split(',').collect();
    assert_eq!(
        file_ids.len(),
        230,
        "expected deduped 230 IDs across 3 pages"
    );
    let unique: HashSet<&str> = file_ids.iter().copied().collect();
    assert_eq!(unique.len(), 230);
    assert_eq!(
        last_recv.form_get("receive_code").as_deref(),
        Some("urlPwd")
    );
    assert_eq!(last_recv.form_get("cid").as_deref(), Some("901"));
    let tagged_names: Vec<String> = app.mock.store.lock().unwrap().folder_items["901"]
        .iter()
        .map(|r| rexhub_str(&r["n"]))
        .collect();
    assert!(
        tagged_names.iter().any(|n| n == "Movie [密码 pwTag].zip"),
        "{tagged_names:?}"
    );

    // Explicit fallback password overrides URL password in `save_to_drive`, share-only mode.
    app.mock.store.lock().unwrap().folder_items.remove("10");
    // Use HTTP /api/pan/save to verify route envelope/raw shape and mixed mode.
    app.mock.store.lock().unwrap().offline_tasks.clear();
    let (st, v) = app.admin("POST", "/api/pan/save", Some(json!({
        "urls": ["https://115.com/s/ShareZ9?password=urlpw", "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"],
        "password": "explicit",
        "cid": "10"
    }))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["mode"], "mixed");
    assert_eq!(v["received"], 1);
    assert_eq!(v["cloud"], 1);
    assert_eq!(v["count"], 2);
    assert_eq!(v["errors"], json!([]));
    let last_recv = app
        .mock
        .find_records("POST", "/share/receive")
        .pop()
        .unwrap();
    assert_eq!(
        last_recv.form_get("receive_code").as_deref(),
        Some("explicit")
    );
    assert_eq!(last_recv.form_get("cid").as_deref(), Some("10"));

    // Direct cross-crate method signature & dict shape (share only).
    let endpoints = P115Endpoints::for_base(&app.mock.base);
    let fast = PanOptions {
        min_request_interval: Duration::from_millis(1),
        share_page_interval: Duration::from_millis(1),
        ..Default::default()
    };
    let direct_svc = PanService::with_options(app.state.clone(), endpoints.clone(), fast);
    let direct = direct_svc
        .save_to_drive(&json!({"urls": ["https://115.com/s/Direct9"], "password": "", "cid": "10"}))
        .await
        .unwrap();
    assert_eq!(direct["mode"], "share");
    assert_eq!(direct["received"], 1);
    assert!(direct.get("cloud").is_some() && direct.get("errors").is_some());

    // Empty share fails with 502 and Chinese detail on HTTP route and ApiError on direct call.
    app.mock.store.lock().unwrap().share_empty = true;
    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/save",
            Some(json!({"urls": ["https://115.com/s/EmptyOne"], "cid": "10"})),
        )
        .await;
    assert_eq!(st, 502);
    assert_eq!(v["detail"], "分享内容为空或已失效");
    let err = direct_svc
        .save_to_drive(&json!({"urls": [], "password": "", "cid": "0"}))
        .await
        .unwrap_err();
    assert_eq!(err.status, StatusCode::BAD_GATEWAY);
    assert_eq!(err.detail_str(), Some("没有可转存的链接"));

    // Offline route: link filtering, explicit folderCid override and soft-ok 10008.
    app.mock.store.lock().unwrap().offline_code = 10008;
    let (st, v) = app.admin("POST", "/api/pan/offline", Some(json!({
        "urls": ["https://115.com/s/notOffline", "magnet:?xt=urn:btih:1111111111111111111111111111111111111111"],
        "folderCid": "777",
        "source": "movie"
    }))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["ok"], true, "{v}");
    assert_eq!(v["data"]["destCid"], "777");
    assert_eq!(v["data"]["renameScheduled"], false);

    // Deferred password rename on offline completion: mock adds new archive into folder and task completes.
    app.mock.store.lock().unwrap().offline_code = 0;
    app.mock
        .store
        .lock()
        .unwrap()
        .folder_items
        .insert("778".into(), Vec::new());
    let magnet_hash = "2222222222222222222222222222222222222222";
    app.mock.store.lock().unwrap().offline_tasks = vec![json!({
        "info_hash": magnet_hash, "status": 2, "percentDone": 100
    })];
    // Simulate 115 placing an archive into folder 778 after `before_ids` snapshot.
    app.mock.store.lock().unwrap().insert_on_offline_add = true;
    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/offline",
            Some(json!({
                "urls": [format!("magnet:?xt=urn:btih:{magnet_hash}")],
                "folderCid": "778",
                "password": "latePw"
            })),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["renameScheduled"], true);
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("完成后自动给压缩包标注密码")
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    let rows = &app.mock.store.lock().unwrap().folder_items["778"];
    assert_eq!(rows[0]["n"], "OfflinePack [密码 latePw].zip", "{rows:?}");
}

#[tokio::test]
async fn cloud_crud_play_and_thumb_cache_behavior() {
    let app = TestApp::new(None).await;
    app.seed_cookie().await;

    let (st, v) = app
        .admin("GET", "/api/pan/cloud?stat=0&page=1&page_size=30", None)
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["counts"]["total"], 5);
    assert_eq!(v["quota"]["remaining"], 15);
    assert_eq!(v["tasks"][0]["info_hash"], "h1");
    assert_eq!(v["tasks"][0]["status"], "downloading");

    let (st, v) = app.admin("POST", "/api/pan/cloud", Some(json!({"urls": ["magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"], "cid": "5"}))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v, json!({"count": 1}));
    let lixian_posts = app.mock.find_records("POST", "/lixianssp/");
    assert!(
        lixian_posts
            .iter()
            .any(|r| r.form_get("data").map(|v| !v.is_empty()).unwrap_or(false))
    );

    assert_eq!(
        app.admin(
            "POST",
            "/api/pan/cloud/retry",
            Some(json!({"info_hash": "h1"}))
        )
        .await
        .1,
        json!({"ok": true})
    );
    let retry = app
        .mock
        .find_records("POST", "/web/")
        .into_iter()
        .find(|r| r.form_get("ac").as_deref() == Some("restart"))
        .unwrap();
    assert_eq!(retry.form_get("info_hash").as_deref(), Some("h1"));

    assert_eq!(
        app.admin(
            "POST",
            "/api/pan/cloud/delete",
            Some(json!({"info_hash": "h1"}))
        )
        .await
        .1,
        json!({"ok": true})
    );
    let del = app
        .mock
        .find_records("POST", "/web/")
        .into_iter()
        .find(|r| r.form_get("ac").as_deref() == Some("task_del"))
        .unwrap();
    assert_eq!(del.form_get("hash[0]").as_deref(), Some("h1"));

    let (st, v) = app
        .admin(
            "POST",
            "/api/pan/cloud/clear",
            Some(json!({"mode": "done"})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["ok"], true);
    assert_eq!(v["mode"], "done");
    assert_eq!(v["flag"], 0);
    assert_eq!(v["message"], "已清理已完成任务");
    assert_eq!(
        app.admin("POST", "/api/pan/cloud/clear", Some(json!({"mode": "bad"})))
            .await
            .0,
        502
    );

    // Play returns direct link + required headers without proxying stream.
    let (st, v) = app
        .admin("GET", "/api/pan/play?pickcode=pcPlay123", None)
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(v["url"].as_str().unwrap().contains("/cdn/archive.zip"));
    assert_eq!(v["headers"]["User-Agent"], crate::util::IOS_UA);
    assert!(v["expires_in"].as_i64().unwrap() > 0);
    assert_eq!(
        app.admin("GET", "/api/pan/play?pickcode=%20", None).await.0,
        400
    );

    // Thumb image proxy: content-type, cache header and cache hit.
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let r = app
        .client
        .get(format!("{}/api/pan/thumb?sha1={sha}", app.base))
        .bearer_auth(&app.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(
        r.headers().get("cache-control").unwrap(),
        "private, max-age=86400"
    );
    assert_eq!(r.bytes().await.unwrap().len(), 7);
    let r = app
        .client
        .get(format!("{}/api/pan/thumb?sha1={sha}", app.base))
        .bearer_auth(&app.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let total_pic_calls = app.mock.path_count("/ajax_request/get_pic_url")
        + app.mock.path_count("/api/1.0/web/1.0/imgload/get_pic_url");
    assert_eq!(total_pic_calls, 1, "second thumb must hit LRU cache");
    assert_eq!(app.admin("GET", "/api/pan/thumb", None).await.0, 400);
}

#[tokio::test]
async fn upload_multipart_status2_status1_and_size_limits() {
    let app = TestApp::new(None).await;
    app.seed_cookie().await;

    // status=2 instant upload (秒传)
    let form = reqwest::multipart::Form::new().text("cid", "12345").part(
        "file",
        reqwest::multipart::Part::bytes(b"hello upload".to_vec()).file_name("hello.txt"),
    );
    let r = app
        .client
        .post(format!("{}/api/pan/upload", app.base))
        .bearer_auth(&app.admin_token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "{}",
        r.text().await.unwrap_or_default()
    );
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"ok": true}));
    assert_eq!(app.mock.path_count("/4.0/initupload.php"), 1);
    assert_eq!(app.mock.path_count("/files/uploadinfo"), 1);

    // status=1 + OSS multipart PUT/init/complete path; userkey cached in KV so no second uploadinfo fetch.
    app.mock.store.lock().unwrap().init_status = 1;
    let form = reqwest::multipart::Form::new().text("cid", "12345").part(
        "file",
        reqwest::multipart::Part::bytes(vec![7u8; 4096]).file_name("actual.bin"),
    );
    let r = app
        .client
        .post(format!("{}/api/pan/upload", app.base))
        .bearer_auth(&app.admin_token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"ok": true}));
    assert!(app.mock.path_count("/3.0/gettoken.php") >= 1);
    let oss_reqs: Vec<ReqRecord> = app
        .mock
        .records
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path.starts_with("/bucket1/"))
        .cloned()
        .collect();
    assert!(
        oss_reqs.iter().any(|r| r.method == "PUT"),
        "OSS PUT part expected: {oss_reqs:?}"
    );
    assert_eq!(app.mock.path_count("/files/uploadinfo"), 1);
    assert!(
        app.state
            .paths
            .rexhub_data_dir
            .join("p115cache/userkey_stable_points.json")
            .exists()
    );

    // Oversized upload -> 413 and temporary file cleaned.
    let tmp_dir = std::env::temp_dir();
    let before: HashSet<PathBuf> = fs::read_dir(&tmp_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "upload"))
        .collect();
    let small_opts = PanOptions {
        min_request_interval: Duration::from_millis(1),
        upload_max_bytes: 64,
        upload_min_free_bytes: 0,
        ..Default::default()
    };
    let svc_small = PanService::with_options(
        app.state.clone(),
        P115Endpoints::for_base(&app.mock.base),
        small_opts,
    );
    let (small_base, small_cancel, small_handle) = spawn_single_router(svc_small.router()).await;
    let r = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{small_base}/api/pan/upload"))
        .bearer_auth(&app.admin_token)
        .multipart(reqwest::multipart::Form::new().part(
            "file",
            reqwest::multipart::Part::bytes(vec![1u8; 500]).file_name("big.bin"),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        r.json::<Value>().await.unwrap()["detail"]
            .as_str()
            .unwrap()
            .contains("上限")
    );
    let after: HashSet<PathBuf> = fs::read_dir(&tmp_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "upload"))
        .collect();
    assert_eq!(before, after, "oversized upload left temp files behind");
    small_cancel.cancel();
    let _ = small_handle.await;

    // Disk reserve insufficient -> 507.
    let disk_opts = PanOptions {
        upload_min_free_bytes: u64::MAX,
        ..Default::default()
    };
    let svc_disk = PanService::with_options(
        app.state.clone(),
        P115Endpoints::for_base(&app.mock.base),
        disk_opts,
    );
    let (disk_base, disk_cancel, disk_handle) = spawn_single_router(svc_disk.router()).await;
    let r = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{disk_base}/api/pan/upload"))
        .bearer_auth(&app.admin_token)
        .multipart(reqwest::multipart::Form::new().part(
            "file",
            reqwest::multipart::Part::bytes(vec![1u8; 16]).file_name("d.bin"),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 507);
    assert_eq!(
        r.json::<Value>().await.unwrap()["detail"],
        "服务端临时空间不足，暂时无法上传"
    );
    disk_cancel.cancel();
    let _ = disk_handle.await;
}

async fn spawn_single_router(router: Router) -> (String, CancellationToken, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let cancel = CancellationToken::new();
    let child = cancel.clone();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { child.cancelled().await })
            .await;
    });
    (base, cancel, handle)
}

#[test]
fn member_target_rejects_traversal_absolute_drive_and_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("out");
    fs::create_dir_all(&base).unwrap();
    let ok = crate::member_target(&base, "sub/dir/ok.txt").unwrap();
    assert_eq!(ok, base.join("sub/dir/ok.txt"));
    for bad in [
        "../evil.txt",
        "a/../../evil",
        "/etc/passwd",
        "C:\\Windows\\evil.dll",
        "\\\\server\\share\\x",
        "a/../..",
    ] {
        let err = crate::member_target(&base, bad).unwrap_err();
        assert!(err.contains("压缩包内路径非法"), "{bad} -> {err}");
    }

    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, base.join("linkdir")).unwrap();
        assert!(crate::member_target(&base, "linkdir/pwn.txt").is_err());
    }
}

fn make_zip_bytes(entries: &[(&str, &[u8])], password: Option<&str>) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        let o = match password {
            Some(p) => opts.with_aes_encryption(zip::AesMode::Aes256, p),
            None => opts,
        };
        zw.start_file(*name, o).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap().into_inner()
}

#[test]
fn zip_and_7z_extraction_roundtrip_password_slip_and_quotas() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let quotas = ExtractQuotas::default();

    // Zip plain + subdirectories
    let zip1 = make_zip_bytes(
        &[
            ("sub/hello.txt", b"hello zip world"),
            ("root.txt", b"root data"),
        ],
        None,
    );
    let p1 = tmp.path().join("a.zip");
    fs::write(&p1, &zip1).unwrap();
    let out1 = tmp.path().join("out1");
    crate::extract_zip(&p1, &out1, "", &quotas, &cancel).unwrap();
    assert_eq!(
        fs::read(out1.join("sub/hello.txt")).unwrap(),
        b"hello zip world"
    );
    assert_eq!(fs::read(out1.join("root.txt")).unwrap(), b"root data");

    // AES-256 encrypted zip roundtrip and wrong password rejection
    let zip2 = make_zip_bytes(&[("secret/a.txt", b"secret payload")], Some("pw256"));
    let p2 = tmp.path().join("enc.zip");
    fs::write(&p2, &zip2).unwrap();
    let out2 = tmp.path().join("out2");
    crate::extract_zip(&p2, &out2, "pw256", &quotas, &cancel).unwrap();
    assert_eq!(
        fs::read(out2.join("secret/a.txt")).unwrap(),
        b"secret payload"
    );
    let out2_bad = tmp.path().join("out2bad");
    assert!(crate::extract_zip(&p2, &out2_bad, "wrong-pw", &quotas, &cancel).is_err());

    // Malicious zip-slip entry rejected before any file is written
    let evil_zip = make_zip_bytes(&[("../outside_evil.txt", b"evil")], None);
    let pe = tmp.path().join("evil.zip");
    fs::write(&pe, &evil_zip).unwrap();
    let out_evil = tmp.path().join("out_evil");
    fs::create_dir_all(&out_evil).unwrap();
    let err = crate::extract_zip(&pe, &out_evil, "", &quotas, &cancel).unwrap_err();
    assert!(err.contains("压缩包内路径非法"), "{err}");
    assert!(!tmp.path().join("outside_evil.txt").exists());

    // Entry-count and total-byte quotas
    let q_small = ExtractQuotas {
        max_entries: 1,
        ..quotas
    };
    assert!(
        crate::extract_zip(&p1, &tmp.path().join("q1"), "", &q_small, &cancel)
            .unwrap_err()
            .contains("条目数超过上限")
    );
    let q_bytes = ExtractQuotas {
        max_total_bytes: 5,
        ..quotas
    };
    assert!(crate::extract_zip(&p1, &tmp.path().join("q2"), "", &q_bytes, &cancel).is_err());

    // 7z roundtrip unencrypted + encrypted
    let src_dir = tmp.path().join("src7");
    fs::create_dir_all(src_dir.join("sub")).unwrap();
    fs::write(src_dir.join("sub/a.txt"), b"seven zip content").unwrap();
    let f7 = File::create(tmp.path().join("plain.7z")).unwrap();
    let f7 = sevenz_rust2::compress(&src_dir, f7).unwrap();
    f7.sync_all().unwrap();
    let out7 = tmp.path().join("out7");
    crate::extract_7z(&tmp.path().join("plain.7z"), &out7, "", &quotas, &cancel).unwrap();
    let found7 = find_file_named(&out7, "a.txt").expect("7z extracted a.txt");
    assert_eq!(fs::read(found7).unwrap(), b"seven zip content");

    let f7e_path = tmp.path().join("enc.7z");
    let f7e = File::create(&f7e_path).unwrap();
    let f7e =
        sevenz_rust2::compress_encrypted(&src_dir, f7e, sevenz_rust2::Password::new("7zpass"))
            .unwrap();
    f7e.sync_all().unwrap();
    let out7e = tmp.path().join("out7e");
    crate::extract_7z(&f7e_path, &out7e, "7zpass", &quotas, &cancel).unwrap();
    assert!(find_file_named(&out7e, "a.txt").is_some());
    assert!(
        crate::extract_7z(
            &f7e_path,
            &tmp.path().join("out7bad"),
            "badpass",
            &quotas,
            &cancel
        )
        .is_err()
    );

    // 7z traversal entry constructed directly via ArchiveWriter
    let mut w = sevenz_rust2::ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    let entry = sevenz_rust2::ArchiveEntry::new_file("../evil7_escape.txt");
    w.push_archive_entry(entry, Some(std::io::Cursor::new(b"bad".to_vec())))
        .unwrap();
    let mut cur = w.finish().unwrap();
    let mut raw7 = Vec::new();
    cur.rewind().unwrap();
    std::io::Read::read_to_end(&mut cur, &mut raw7).unwrap();
    let evil7_path = tmp.path().join("evil7.7z");
    fs::write(&evil7_path, &raw7).unwrap();
    assert!(
        crate::extract_7z(
            &evil7_path,
            &tmp.path().join("out7evil"),
            "",
            &quotas,
            &cancel
        )
        .is_err()
    );
    assert!(!tmp.path().join("evil7_escape.txt").exists());

    // Unsupported format message aligned with Python
    let txt = tmp.path().join("note.txt");
    fs::write(&txt, b"not archive").unwrap();
    assert_eq!(
        crate::extract_archive(&txt, &tmp.path().join("txtout"), "", &quotas, &cancel).unwrap_err(),
        "不支持的压缩格式：.txt"
    );
}

fn find_file_named(root: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).ok()? {
            let p = e.ok()?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                return Some(p);
            }
        }
    }
    None
}

use std::fs::File;
use std::io::Seek;

async fn wait_extract_done(app: &TestApp, timeout_ms: u64) -> Value {
    let start = tokio::time::Instant::now();
    loop {
        let (_, v) = app.admin("GET", "/api/pan/extract/status", None).await;
        if v["running"] == false && v["counts"]["total"].as_u64().unwrap_or(0) > 0 {
            return v;
        }
        if start.elapsed() > Duration::from_millis(timeout_ms) {
            panic!("extract worker timed out: {v}");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn extract_config_preview_and_local_worker_password_and_recovery() {
    let app = TestApp::new(None).await;
    app.seed_cookie().await;

    // Config CRUD masks password only in status snapshot, get_config returns stored password.
    let (st, cfg) = app
        .admin(
            "PUT",
            "/api/pan/extract/config",
            Some(json!({"folderCid": "500", "folderName": "源目录", "password": "cfgFallback"})),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(
        cfg,
        json!({"folderCid": "500", "folderName": "源目录", "password": "cfgFallback"})
    );
    assert_eq!(
        app.admin("GET", "/api/pan/extract/config", None).await.1["password"],
        "cfgFallback"
    );

    // Encrypted AES zip whose filename carries preferred password tag.
    let content = vec![b'Z'; 120_000];
    let zip_bytes = make_zip_bytes(&[("inner/hello.txt", content.as_slice())], Some("pw123"));
    let archive_size = zip_bytes.len() as u64;
    let pc = sample_pickcode(88801);
    {
        let mut store = app.mock.store.lock().unwrap();
        store.vip = false; // Python non-VIP shortcut -> local extraction lane
        store.archive_bytes = Arc::new(zip_bytes);
        store.folder_items.insert("500".into(), vec![
            json!({"fid": "arcZip1", "n": "pack【密码:pw123】.zip", "s": archive_size, "pc": pc}),
            json!({"fid": "skipPart1", "n": "multi.part1.rar", "s": 10, "pc": sample_pickcode(88802)}),
            json!({"fid": "skipTxt", "n": "readme.txt", "s": 10, "pc": sample_pickcode(88803)}),
        ]);
    }
    // Clear config password so preferred tag is tried first cleanly (also tests candidate order separately in unit).
    app.admin(
        "PUT",
        "/api/pan/extract/config",
        Some(json!({"folderCid": "500", "folderName": "源目录", "password": ""})),
    )
    .await;

    // Preview creates batch without starting worker.
    let (st, prev) = app
        .admin("GET", "/api/pan/extract/preview?cid=500", None)
        .await;
    assert_eq!(st, 200, "{prev}");
    assert_eq!(prev["folderCid"], "500");
    assert_eq!(prev["items"].as_array().unwrap().len(), 2);
    assert_eq!(prev["items"][0]["state"], "queued");
    assert_eq!(prev["items"][1]["state"], "failed");
    assert_eq!(prev["items"][1]["stage"], "跳过");
    assert!(
        prev["items"][0].get("pwd").is_none(),
        "internal pwd never exposed in public items"
    );

    // new()/router()/preview/start_background_workers must NOT consume queue.
    app.admin("GET", "/api/pan/extract/status", None).await;
    assert!(!app.mock.store.lock().unwrap().folder_items.is_empty());
    app.start_bg_twice_test().await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        app.mock
            .records
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == "/cdn/archive.zip")
            .count(),
        0
    );
    assert_eq!(
        app.admin("GET", "/api/pan/extract/status", None).await.1["running"],
        false
    );

    // Reuse previewed items and run worker; verify password tag used, target folder cleaned of tag, upload + delete original.
    let (st, started) = app.admin("POST", "/api/pan/extract/start", None).await;
    assert_eq!(st, 200, "{started}");
    assert_eq!(
        started["config"]["password"], "",
        "status snapshot must mask password"
    );
    let done_snap = wait_extract_done(&app, 8000).await;
    assert_eq!(done_snap["counts"]["done"], 1, "{done_snap}");
    assert_eq!(done_snap["items"][0]["state"], "done");
    let msg = done_snap["items"][0]["message"].as_str().unwrap();
    assert!(
        msg.contains("本地解压并上传完成") && msg.contains("已使用密码解压"),
        "{msg}"
    );
    for it in done_snap["items"].as_array().unwrap() {
        assert!(
            !it["message"].as_str().unwrap_or("").contains("pw123"),
            "password leaked in message"
        );
        assert!(it.get("pwd").is_none());
    }
    assert_eq!(done_snap["config"]["password"], "");
    assert!(
        app.mock
            .store
            .lock()
            .unwrap()
            .deleted_ids
            .contains(&"arcZip1".to_string())
    );
    assert!(app.mock.path_count("/4.0/initupload.php") >= 1);
    let dirs500: Vec<String> = app.mock.store.lock().unwrap().folder_items["500"]
        .iter()
        .filter(|r| r.get("cid").is_some())
        .map(|r| rexhub_str(&r["n"]))
        .collect();
    assert!(
        dirs500.iter().any(|n| n == "pack"),
        "folder label should strip password tag: {dirs500:?}"
    );
    let leftovers: Vec<String> = fs::read_dir(app.state.paths.extract_dir.clone())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("item-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary item workdirs left behind: {leftovers:?}"
    );

    // Persisted state reload in a new PanService instance.
    let svc2 = PanService::with_options(
        app.state.clone(),
        P115Endpoints::for_base(&app.mock.base),
        PanOptions {
            min_request_interval: Duration::from_millis(1),
            ..Default::default()
        },
    );
    let (base2, cancel2, handle2) = spawn_single_router(svc2.router()).await;
    let snap2: Value = app
        .client
        .get(format!("{base2}/api/pan/extract/status"))
        .bearer_auth(&app.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap2["items"][0]["state"], "done");
    assert_eq!(snap2["running"], false);
    cancel2.cancel();
    let _ = handle2.await;
}

impl TestApp {
    async fn start_bg_twice_test(&self) {
        let svc = PanService::with_options(
            self.state.clone(),
            P115Endpoints::for_base(&self.mock.base),
            PanOptions::default(),
        );
        svc.start_background_workers().await;
        svc.start_background_workers().await;
    }
}

#[tokio::test]
async fn extract_worker_cloud_vip_and_stop_cancel_and_state_recovery() {
    // 1) Cloud VIP happy path (two-stage push + extract_info + add_extract_file + progress + delete original).
    let app = TestApp::new(None).await;
    app.seed_cookie().await;
    let pc = sample_pickcode(88810);
    app.mock.store.lock().unwrap().folder_items.insert(
        "600".into(),
        vec![json!({"fid": "cloudArc1", "n": "cloud.zip", "s": 20_000, "pc": pc})],
    );
    app.admin(
        "PUT",
        "/api/pan/extract/config",
        Some(json!({"folderCid": "600", "folderName": "云目录"})),
    )
    .await;
    app.start_bg_twice_test().await;
    let (st, v) = app.admin("POST", "/api/pan/extract/start", None).await;
    assert_eq!(st, 200, "{v}");
    let done = wait_extract_done(&app, 8000).await;
    assert_eq!(done["counts"]["done"], 1, "{done}");
    assert!(
        done["items"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("云端解压完成")
    );
    assert!(app.mock.path_count("/files/push_extract") >= 1);
    assert!(
        app.mock
            .store
            .lock()
            .unwrap()
            .deleted_ids
            .contains(&"cloudArc1".to_string())
    );
    assert_eq!(
        app.mock
            .records
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == "/cdn/archive.zip")
            .count(),
        0
    );

    // 2) Stop cancels in-flight local download and marks items 已停止.
    let opts = PanOptions {
        min_request_interval: Duration::from_millis(1),
        share_page_interval: Duration::from_millis(1),
        offline_request_gap: Duration::from_millis(1),
        cloud_poll_interval: Duration::from_millis(20),
        local_min_free_bytes: 0,
        ..Default::default()
    };
    let app2 = TestApp::new(Some(opts)).await;
    app2.seed_cookie().await;
    let slow_bytes = vec![1u8; 400_000];
    {
        let mut s = app2.mock.store.lock().unwrap();
        s.vip = false;
        s.slow_download = true;
        s.archive_bytes = Arc::new(slow_bytes);
        s.folder_items.insert("700".into(), vec![json!({"fid": "slow1", "n": "slow.zip", "s": 400_000, "pc": sample_pickcode(88820)})]);
    }
    app2.admin(
        "PUT",
        "/api/pan/extract/config",
        Some(json!({"folderCid": "700", "folderName": "慢速"})),
    )
    .await;
    app2.admin("POST", "/api/pan/extract/start", None).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (_, prev_during) = app2
        .admin("GET", "/api/pan/extract/preview?cid=700", None)
        .await;
    assert_eq!(prev_during["detail"], "解压任务进行中，请先停止再重新扫描");
    let (st, stopped) = app2.admin("POST", "/api/pan/extract/stop", None).await;
    assert_eq!(st, 200);
    assert_eq!(stopped["running"], false);
    assert_eq!(stopped["items"][0]["state"], "failed");
    assert_eq!(stopped["items"][0]["stage"], "已停止");
    assert_eq!(stopped["items"][0]["message"], "任务已手动停止");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after = app2.admin("GET", "/api/pan/extract/status", None).await.1;
    assert_eq!(after["running"], false);
    assert_eq!(after["items"][0]["stage"], "已停止");
    let leftovers: Vec<_> = fs::read_dir(app2.state.paths.extract_dir.clone())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("item-"))
        .collect();
    assert!(leftovers.is_empty());

    // 3) Startup recovery maps persisted `running` items back to `queued` and never auto-runs.
    let state_path = app2.state.paths.data_dir.join("p115-extract-state.json");
    app2.state.json.write_value(&state_path, &json!({
        "startedAt": 100, "finishedAt": 0, "folderCid": "700", "folderName": "慢速",
        "items": [{"id": "interrupted", "name": "i.zip", "size": 100, "state": "running", "stage": "云端解压中", "message": "", "percent": 42, "lane": "cloud", "phase": "extract"}],
        "preview": null, "previewCid": ""
    })).unwrap();
    let svc3 = PanService::with_options(
        app2.state.clone(),
        P115Endpoints::for_base(&app2.mock.base),
        PanOptions::default(),
    );
    svc3.start_background_workers().await;
    let (base3, cancel3, handle3) = spawn_single_router(svc3.router()).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let snap3: Value = app2
        .client
        .get(format!("{base3}/api/pan/extract/status"))
        .bearer_auth(&app2.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap3["running"], false);
    assert_eq!(snap3["items"][0]["state"], "queued");
    assert_eq!(snap3["items"][0]["stage"], "等待解压");
    assert_eq!(snap3["items"][0]["message"], "上次中断，重新开始后继续");
    assert_eq!(snap3["items"][0]["percent"], 0.0);
    cancel3.cancel();
    let _ = handle3.await;
}

#[tokio::test]
async fn t4_extract_cloud_and_local_lanes_run_concurrently() {
    let opts = PanOptions {
        min_request_interval: Duration::from_millis(1),
        share_page_interval: Duration::from_millis(1),
        offline_request_gap: Duration::from_millis(1),
        cloud_poll_interval: Duration::from_millis(20),
        local_min_free_bytes: 0,
        ..Default::default()
    };
    let app = TestApp::new(Some(opts)).await;
    app.seed_cookie().await;
    {
        let mut s = app.mock.store.lock().unwrap();
        s.vip = true;
        s.slow_download = true;
        s.archive_bytes = Arc::new(vec![1u8; 400_000]);
        s.folder_items.insert(
            "801".into(),
            vec![
                json!({"fid": "localSlow1", "n": "localbig.zip", "s": 22_000_000_000i64, "pc": sample_pickcode(88830)}),
                json!({"fid": "cloudFast2", "n": "cloudok.zip", "s": 20_000, "pc": sample_pickcode(88831)}),
            ],
        );
    }
    app.admin(
        "PUT",
        "/api/pan/extract/config",
        Some(json!({"folderCid": "801", "folderName": "双通道"})),
    )
    .await;
    app.start_bg_twice_test().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (st, v) = app.admin("POST", "/api/pan/extract/start", None).await;
    assert_eq!(st, 200, "{v}");

    let start = tokio::time::Instant::now();
    let mut cloud_done = false;
    let mut local_state = String::new();
    while start.elapsed() < Duration::from_secs(8) {
        let (_, snap) = app.admin("GET", "/api/pan/extract/status", None).await;
        let arr = snap["items"].as_array().cloned().unwrap_or_default();
        for it in &arr {
            match it.get("id").and_then(Value::as_str) {
                Some("cloudFast2") => {
                    if it.get("state").and_then(Value::as_str) == Some("done") {
                        cloud_done = true;
                    }
                }
                Some("localSlow1") => {
                    local_state = it
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                _ => {}
            }
        }
        if cloud_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        cloud_done,
        "cloud lane must finish while local slow download is still running (elapsed {:?}, local={local_state}, items={:?})",
        start.elapsed(),
        app.admin("GET", "/api/pan/extract/status", None).await.1["items"]
    );
    assert_eq!(
        local_state, "running",
        "local slow item should still be downloading when cloud item finished"
    );

    let (st, stopped) = app.admin("POST", "/api/pan/extract/stop", None).await;
    assert_eq!(st, 200);
    assert_eq!(stopped["running"], false);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_, after) = app.admin("GET", "/api/pan/extract/status", None).await;
    assert_eq!(after["running"], false);
}

#[test]
fn pure_share_password_and_naming_rules() {
    use crate::util::{
        parse_share_link_for_save, password_labelled_name, same_name_folder_label,
        tagged_received_name,
    };
    // Explicit password overrides URL query password.
    assert_eq!(
        parse_share_link_for_save("https://115.com/s/Ab_c-1?password=urlpw", "given").unwrap(),
        ("Ab_c-1".to_string(), "given".to_string())
    );
    // URL password priority password > pwd > passcode > code; fragment fallback.
    assert_eq!(
        parse_share_link_for_save("https://115cdn.com/s/XYZ99?pwd=p2&passcode=p3", "").unwrap(),
        ("XYZ99".to_string(), "p2".to_string())
    );
    assert_eq!(
        parse_share_link_for_save("https://sub.115.com/s/S1#password=frag", "").unwrap(),
        ("S1".to_string(), "frag".to_string())
    );
    assert!(parse_share_link_for_save("magnet:?xt=1", "pw").is_none());

    assert_eq!(
        password_labelled_name("Movie.7z", "pw"),
        "Movie [密码 pw].7z"
    );
    assert_eq!(password_labelled_name("Movie [密码 old].zip", "pw"), "");
    assert_eq!(password_labelled_name("Movie.part1.rar", "pw"), "");
    assert_eq!(
        tagged_received_name("Folder", true, "pw"),
        "Folder [密码 pw]"
    );
    assert_eq!(
        tagged_received_name("A.zip", false, "pw"),
        "A [密码 pw].zip"
    );
    assert_eq!(tagged_received_name("A.mp4", false, "pw"), "");
    assert_eq!(same_name_folder_label("pack【密码:abc】.zip", None), "pack");
    assert_eq!(same_name_folder_label("a<b>z.rar", None), "a_b_z");
}

#[test]
fn rar_without_valid_archive_never_fakes_success() {
    let tmp = tempfile::tempdir().unwrap();
    let rar = tmp.path().join("broken.rar");
    fs::write(&rar, b"not a real rar archive").unwrap();
    let err = crate::extract_archive(
        &rar,
        &tmp.path().join("rarout"),
        "",
        &ExtractQuotas::default(),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert!(
        err.contains("RAR") || err.contains("unrar"),
        "unexpected rar error: {err}"
    );
}

#[test]
fn offline_task_done_failed_match_python_polling() {
    use crate::pan_api::{is_task_done, is_task_failed};

    // is_task_done：status==2（数字/字符串 "2"）或 percentDone/percent_done >= 100
    assert!(is_task_done(&json!({"status": 2})));
    assert!(is_task_done(&json!({"status": "2"})));
    assert!(is_task_done(&json!({"percentDone": 100})));
    assert!(is_task_done(&json!({"percent_done": "100.0"})));
    assert!(!is_task_done(&json!({"status": 1, "percentDone": 99.9})));
    assert!(!is_task_done(&json!({})));
    assert!(!is_task_done(&json!({"status": null})));
    assert!(!is_task_done(&json!({"percentDone": "abc"})));
    assert!(!is_task_done(&json!([])));

    // is_task_failed：int(status or 0) < 0；缺失/非数字不算失败
    assert!(is_task_failed(&json!({"status": -1})));
    assert!(is_task_failed(&json!({"status": "-2"})));
    assert!(!is_task_failed(&json!({"status": 0})));
    assert!(!is_task_failed(&json!({"status": 2})));
    assert!(!is_task_failed(&json!({})));
    assert!(!is_task_failed(&json!({"status": null})));
    assert!(!is_task_failed(&json!({"status": "abc"})));
    assert!(!is_task_failed(&json!([])));
    // 关键回归：缺失 status 的任务不能被判为失败而提前结束轮询
    assert!(!(is_task_done(&json!({})) || is_task_failed(&json!({}))));
}
