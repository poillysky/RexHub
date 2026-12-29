use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use rexhub_drive115::P115Client;
use rexhub_drive115::endpoints::P115Endpoints;
use rexhub_drive115::errno::human_error;
use rexhub_drive115::upload::UploadOptions;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::archive::{ExtractQuotas, extract_archive};
use crate::pan_api::account_check;
use crate::util::{
    ARCHIVE_RE, error_resp, fmt_size, is_multipart_archive, is_truthy, now_f64, now_secs, num_i64,
    p115_msg, password_tag, raw_json, require_admin_session, safe_local_name,
    same_name_folder_label, str_of,
};
use crate::validate::{one_field_err, read_body_json, str_field};
use crate::{PanInner, PanService};

const SIZE_TOLERANCE: f64 = 0.02;
const CLOUD_MAX_ARCHIVE_BYTES: u64 = 20 * 1024 * 1024 * 1024;
const LOCAL_FREE_CHECK_STEP: u64 = 256 * 1024 * 1024;
const CLOUD_READY_BACKOFF_S: [u64; 3] = [120, 300, 600];
const CLOUD_READY_MAX_TRIES: i64 = 12;
const CLOUD_READY_MAX_S: f64 = 2.0 * 3600.0;
const CLOUD_EXTRACT_DEADLINE_S: f64 = 30.0 * 60.0;
const CLOUD_EXTRACT_HARD_DEADLINE_S: f64 = 6.0 * 3600.0;
const CLOUD_STALL_LIMIT_S: f64 = 15.0 * 60.0;
const DEFAULT_PASSWORDS: [&str; 10] = [
    "1998@www.98t.la",
    "www.98t.la@",
    "1314",
    "www.98t.la@8858",
    "www.98t.la",
    "teenmegaworld@sehuatang",
    "sehuatang",
    "www.98t.la@1",
    "1024",
    "98tang",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractConfigPublic {
    pub folder_cid: String,
    pub folder_name: String,
    pub password: String,
}

async fn load_config(state: &rexhub_core::CoreState) -> ExtractConfigPublic {
    let raw = state.settings.get_dict("p115").await;
    let ext = raw.get("extract").filter(|v| v.is_object());
    let cid_v = ext.and_then(|e| {
        e.get("folder_cid")
            .filter(|v| is_truthy(Some(v)))
            .or_else(|| e.get("folderCid"))
    });
    let cid = cid_v.map(|v| str_of(Some(v))).unwrap_or_else(|| "0".into());
    let name = ext
        .map(|e| str_of(e.get("folder_name").or_else(|| e.get("folderName"))))
        .unwrap_or_default();
    let pwd = ext.map(|e| str_of(e.get("password"))).unwrap_or_default();
    ExtractConfigPublic {
        folder_cid: if cid.is_empty() { "0".into() } else { cid },
        folder_name: name,
        password: pwd,
    }
}

#[derive(Clone)]
struct ExtractData {
    running: bool,
    stopped: bool,
    started_at: f64,
    finished_at: f64,
    folder_cid: String,
    folder_name: String,
    scanning: bool,
    current: Option<Value>,
    items: Vec<Value>,
    preview: Option<Value>,
    preview_cid: String,
    last_saved: f64,
}

impl Default for ExtractData {
    fn default() -> Self {
        Self {
            running: false,
            stopped: false,
            started_at: 0.0,
            finished_at: 0.0,
            folder_cid: "0".into(),
            folder_name: String::new(),
            scanning: false,
            current: None,
            items: Vec::new(),
            preview: None,
            preview_cid: String::new(),
            last_saved: 0.0,
        }
    }
}

struct WorkerLifecycle {
    handle: Option<JoinHandle<()>>,
    cancel: CancellationToken,
}

pub struct ExtractManager {
    state: AsyncMutex<ExtractData>,
    lifecycle: Mutex<WorkerLifecycle>,
    start_lock: AsyncMutex<()>,
}

impl Drop for ExtractManager {
    fn drop(&mut self) {
        if let Ok(mut lc) = self.lifecycle.lock()
            && let Some(h) = lc.handle.take()
        {
            lc.cancel.cancel();
            h.abort();
        }
    }
}

fn work_root(inner: &PanInner) -> PathBuf {
    let dir = inner.state.paths.extract_dir.clone();
    let _ = fs::create_dir_all(&dir);
    dir
}

fn public_item(item: &Value) -> Value {
    let st_raw = str_of(item.get("state"));
    let st = if st_raw.is_empty() {
        "queued"
    } else {
        st_raw.as_str()
    };
    let lane_raw = str_of(item.get("lane"));
    let lane = if lane_raw.is_empty() {
        "cloud"
    } else {
        lane_raw.as_str()
    };
    json!({
        "id": str_of(item.get("id")),
        "name": str_of(item.get("name")),
        "size": num_i64(item.get("size")).unwrap_or(0),
        "state": st,
        "stage": str_of(item.get("stage")),
        "message": str_of(item.get("message")),
        "attempts": num_i64(item.get("attempts")).unwrap_or(0),
        "percent": item.get("percent").and_then(Value::as_f64).unwrap_or(0.0),
        "lane": lane,
        "phase": str_of(item.get("phase")),
    })
}

impl ExtractManager {
    pub fn new(state: &rexhub_core::CoreState) -> Self {
        let path = state.paths.data_dir.join("p115-extract-state.json");
        let mut data = ExtractData::default();
        if let Some(raw) = state.json.read_value(&path).filter(|v| v.is_object()) {
            data.started_at = raw.get("startedAt").and_then(Value::as_f64).unwrap_or(0.0);
            data.finished_at = raw.get("finishedAt").and_then(Value::as_f64).unwrap_or(0.0);
            data.folder_cid = raw
                .get("folderCid")
                .map(|v| str_of(Some(v)))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "0".into());
            data.folder_name = str_of(raw.get("folderName"));
            let mut items: Vec<Value> = raw
                .get("items")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter(|v| v.is_object()).cloned().collect())
                .unwrap_or_default();
            for item in &mut items {
                if item.get("state").and_then(Value::as_str) == Some("running") {
                    item["state"] = json!("queued");
                    item["stage"] = json!("等待解压");
                    item["message"] = json!("上次中断，重新开始后继续");
                    item["percent"] = json!(0.0);
                }
            }
            data.items = items;
            data.preview = raw.get("preview").filter(|v| v.is_array()).cloned();
            data.preview_cid = str_of(raw.get("previewCid"));
        }
        Self {
            state: AsyncMutex::new(data),
            lifecycle: Mutex::new(WorkerLifecycle {
                handle: None,
                cancel: CancellationToken::new(),
            }),
            start_lock: AsyncMutex::new(()),
        }
    }

    fn persist_locked(&self, st: &mut ExtractData, inner: &PanInner, force: bool) {
        let now = now_f64();
        if !force && now - st.last_saved < 1.0 {
            return;
        }
        st.last_saved = now;
        let payload = json!({
            "startedAt": st.started_at,
            "finishedAt": st.finished_at,
            "folderCid": st.folder_cid,
            "folderName": st.folder_name,
            "items": st.items,
            "preview": st.preview,
            "previewCid": st.preview_cid,
        });
        let path = inner.extract_state_path();
        let _ = PanInner::ensure_parent(&path);
        if let Err(e) = inner.state.json.write_value(&path, &payload) {
            tracing::warn!(error = %e, "save extract state failed");
        }
    }

    async fn is_alive(&self) -> bool {
        let lc = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        lc.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub async fn snapshot(&self, inner: &PanInner) -> Value {
        let st = self.state.lock().await.clone();
        let cfg = load_config(&inner.state).await;
        let mut counts =
            json!({"total": st.items.len(), "done": 0, "failed": 0, "waiting": 0, "queued": 0});
        for item in &st.items {
            let s = str_of(item.get("state"));
            let key = match s.as_str() {
                "done" => Some("done"),
                "failed" => Some("failed"),
                "waiting" => Some("waiting"),
                "queued" | "running" => Some("queued"),
                _ => None,
            };
            if let Some(k) = key {
                let n = counts[k].as_u64().unwrap_or(0) + 1;
                counts[k] = json!(n);
            }
        }
        json!({
            "running": st.running,
            "scanning": st.scanning,
            "workDir": work_root(inner).to_string_lossy(),
            "startedAt": st.started_at,
            "finishedAt": st.finished_at,
            "folderCid": st.folder_cid,
            "folderName": st.folder_name,
            "current": st.current.as_ref().map(public_item).unwrap_or(Value::Null),
            "items": st.items.iter().map(public_item).collect::<Vec<_>>(),
            "counts": counts,
            "preview": st.preview.clone().unwrap_or(Value::Null),
            "previewCid": st.preview_cid,
            "config": {"folderCid": cfg.folder_cid, "folderName": cfg.folder_name, "password": ""},
        })
    }

    async fn patch_item(&self, inner: &PanInner, id: &str, patch: Value, force: bool) {
        let mut st = self.state.lock().await;
        if let Some(pos) = st.items.iter().position(|i| str_of(i.get("id")) == id) {
            if let Some(item) = st.items.get_mut(pos)
                && let (Some(dst), Some(src)) = (item.as_object_mut(), patch.as_object())
            {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            if st
                .current
                .as_ref()
                .and_then(|c| c.get("id"))
                .and_then(Value::as_str)
                == Some(id)
            {
                st.current = st.items.get(pos).cloned();
            }
            self.persist_locked(&mut st, inner, force);
        }
    }

    async fn get_item(&self, id: &str) -> Option<Value> {
        let st = self.state.lock().await;
        st.items.iter().find(|i| str_of(i.get("id")) == id).cloned()
    }

    async fn preview_scan(&self, inner: &Arc<PanInner>, folder_cid: &str) -> Result<Value, String> {
        if self.is_alive().await {
            return Err("解压任务进行中，请先停止再重新扫描".to_string());
        }
        let cookie = inner.cookie_string().await;
        if cookie.is_empty() {
            return Err("尚未登录 115，请先在概览页扫码或粘贴 Cookie".to_string());
        }
        let cfg = load_config(&inner.state).await;
        let cid = if folder_cid.trim().is_empty() {
            cfg.folder_cid.clone()
        } else {
            folder_cid.trim().to_string()
        };
        let client = inner.client_for_cookie(&cookie).await?;
        let rows = scan_folder_rows(&client, &cid).await?;
        let items = build_items(&rows);
        let public: Vec<Value> = items.iter().map(public_item).collect();
        {
            let mut st = self.state.lock().await;
            st.started_at = now_f64();
            st.finished_at = 0.0;
            st.folder_cid = cid.clone();
            st.folder_name = if cid == cfg.folder_cid {
                cfg.folder_name
            } else {
                String::new()
            };
            st.current = None;
            st.items = items;
            st.preview = Some(Value::Array(public.clone()));
            st.preview_cid = cid.clone();
            self.persist_locked(&mut st, inner, true);
        }
        Ok(json!({"folderCid": cid, "items": public}))
    }

    async fn start(&self, inner: &Arc<PanInner>) -> Result<Value, String> {
        let _start_guard = self.start_lock.lock().await;
        if self.is_alive().await {
            return Ok(self.snapshot(inner).await);
        }
        let cookie = inner.cookie_string().await;
        if cookie.is_empty() {
            return Err("尚未登录 115，请先在概览页扫码或粘贴 Cookie".to_string());
        }
        let cfg = load_config(&inner.state).await;
        let reuse;
        {
            let mut st = self.state.lock().await;
            reuse = st
                .items
                .iter()
                .any(|i| matches!(str_of(i.get("state")).as_str(), "queued" | "waiting"))
                && st.folder_cid == cfg.folder_cid;
            st.running = true;
            st.stopped = false;
            st.started_at = now_f64();
            st.finished_at = 0.0;
            st.folder_cid = cfg.folder_cid.clone();
            st.folder_name = cfg.folder_name.clone();
            st.scanning = !reuse;
            st.current = None;
            if !reuse {
                st.items.clear();
            }
            self.persist_locked(&mut st, inner, true);
        }
        let token = CancellationToken::new();
        let child = token.clone();
        let inner_c = Arc::clone(inner);
        let cfg_c = cfg.clone();
        let handle = tokio::spawn(async move {
            run_queue(inner_c, cfg_c, reuse, child).await;
        });
        {
            let mut lc = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
            lc.cancel = token;
            lc.handle = Some(handle);
        }
        Ok(self.snapshot(inner).await)
    }

    async fn stop(&self, inner: &Arc<PanInner>) -> Value {
        {
            let mut st = self.state.lock().await;
            st.stopped = true;
            for item in &mut st.items {
                if matches!(
                    str_of(item.get("state")).as_str(),
                    "queued" | "waiting" | "running"
                ) && let Some(obj) = item.as_object_mut()
                {
                    obj.insert("state".into(), json!("failed"));
                    obj.insert("stage".into(), json!("已停止"));
                    obj.insert("message".into(), json!("任务已手动停止"));
                }
            }
            st.running = false;
            self.persist_locked(&mut st, inner, true);
        }
        {
            let lc = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
            lc.cancel.cancel();
        }
        self.snapshot(inner).await
    }

    pub async fn supervise_once(&self, svc: &PanService) {
        let running = { self.state.lock().await.running };
        if running && !self.is_alive().await {
            let _ = self.start(&svc.inner).await;
        }
    }
}

pub async fn config_get(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let cfg = load_config(&svc.inner.state).await;
    raw_json(serde_json::to_value(cfg).unwrap_or_else(|_| json!({})))
}

pub async fn config_put(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let cid = match str_field(&obj, &["folder_cid", "folderCid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return one_field_err(e),
    };
    let name = match str_field(&obj, &["folder_name", "folderName"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let password = match str_field(&obj, &["password"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let folder_cid = {
        let t = cid.trim();
        if t.is_empty() {
            "0".to_string()
        } else {
            t.to_string()
        }
    };
    let folder_name = name.trim().to_string();
    let saved = svc
        .inner
        .state
        .settings
        .update("p115", move |cur| {
            let mut base = cur.as_object().cloned().unwrap_or_default();
            base.insert(
                "extract".into(),
                json!({
                    "folder_cid": folder_cid,
                    "folder_name": folder_name,
                    "password": password,
                }),
            );
            Value::Object(base)
        })
        .await;
    match saved {
        Ok(_) => {
            let cfg = load_config(&svc.inner.state).await;
            raw_json(serde_json::to_value(cfg).unwrap_or_else(|_| json!({})))
        }
        Err(e) => e.into_response(),
    }
}

pub async fn preview_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let q = rexhub_core::serde_util::QueryMap::parse(req.uri().query().unwrap_or(""));
    let cid = q.get("cid").unwrap_or("");
    match svc.inner.extract.preview_scan(&svc.inner, cid).await {
        Ok(v) => raw_json(v),
        Err(e)
            if e.contains("网络请求失败")
                || e.contains("error sending request")
                || e.contains("error trying to connect") =>
        {
            // Python preview 中 httpx 连接异常未被 `except RuntimeError` 捕获，落 FastAPI 默认 500 text/plain
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; charset=utf-8",
                )],
                "Internal Server Error",
            )
                .into_response()
        }
        Err(e) => error_resp(StatusCode::CONFLICT, &e),
    }
}

pub async fn start_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    match svc.inner.extract.start(&svc.inner).await {
        Ok(v) => raw_json(v),
        Err(e) => error_resp(StatusCode::CONFLICT, &e),
    }
}

pub async fn status_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    raw_json(svc.inner.extract.snapshot(&svc.inner).await)
}

pub async fn stop_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    raw_json(svc.inner.extract.stop(&svc.inner).await)
}

fn candidate_passwords(configured: &str, preferred: &str) -> Vec<String> {
    let configured = configured.trim();
    let preferred = preferred.trim();
    let mut order = Vec::new();
    if !preferred.is_empty() {
        order.push(preferred.to_string());
    }
    if !configured.is_empty() {
        order.push(configured.to_string());
    }
    order.push(String::new());
    for p in DEFAULT_PASSWORDS {
        order.push(p.to_string());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in order {
        if seen.insert(p.to_lowercase()) {
            out.push(p);
        }
    }
    out
}

/// 115 对已经预解析成功的压缩包再次 POST `/files/push_extract` 会返回 `unzip_status=6`
/// （即便传的是错误密码或空密码），此时不能直接判定密码错误，需要用进度接口复核真实状态。
fn resolve_push_status(push_status: i64, probed: Option<i64>) -> i64 {
    if push_status == 6
        && let Some(probed) = probed.filter(|s| (0..=4).contains(s))
    {
        probed
    } else {
        push_status
    }
}

fn is_password_error(msg: &str) -> bool {
    [
        "密码错误",
        "密码不正确",
        "密码无效",
        "密码有误",
        "请输入密码",
        "需要密码",
        "密码不能为空",
    ]
    .iter()
    .any(|h| msg.contains(h))
}

fn is_fatal_cloud_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    [
        "会员",
        "vip",
        "权限",
        "空间",
        "容量",
        "超过",
        "不支持",
        "格式",
        "不存在",
        "找不到",
    ]
    .iter()
    .any(|h| m.contains(&h.to_lowercase()))
}

fn has_space_err(msg: &str) -> bool {
    ["空间", "容量", "已满"].iter().any(|h| msg.contains(h))
}

fn pwd_note(pwd: &str) -> &'static str {
    if pwd.is_empty() {
        ""
    } else {
        "，已使用密码解压"
    }
}

fn size_ok(out_size: u64, size: u64) -> bool {
    if out_size == 0 {
        return false;
    }
    if size == 0 {
        return true;
    }
    (out_size as f64) >= (size as f64) * (1.0 - SIZE_TOLERANCE)
}

fn build_items(rows: &[Value]) -> Vec<Value> {
    let mut items = Vec::new();
    for row in rows {
        if !row.is_object() || is_truthy(row.get("ns")) {
            continue;
        }
        let fid = str_of(row.get("fid"));
        if fid.is_empty() {
            continue;
        }
        let name = {
            let n = str_of(row.get("n"));
            if n.is_empty() {
                str_of(row.get("name"))
            } else {
                n
            }
        };
        let pick = {
            let p = str_of(row.get("pc"));
            if p.is_empty() {
                str_of(row.get("pick_code"))
            } else {
                p
            }
        };
        if name.is_empty() || pick.is_empty() || !ARCHIVE_RE.is_match(&name) {
            continue;
        }
        let size = num_i64(row.get("s")).unwrap_or(0).max(0);
        let pwd = password_tag(&name);
        let base = json!({
            "id": fid,
            "name": name,
            "pickCode": pick,
            "fid": fid,
            "size": size,
            "attempts": 0,
            "nextAt": 0.0,
            "percent": 0.0,
            "pwd": pwd,
            "phase": "",
        });
        let mut item = base;
        if is_multipart_archive(&name) {
            let obj = item.as_object_mut().unwrap();
            obj.insert("state".into(), json!("failed"));
            obj.insert("stage".into(), json!("跳过"));
            obj.insert("lane".into(), json!("cloud"));
            obj.insert("message".into(), json!("分卷压缩包不支持解压"));
        } else if size as u64 > CLOUD_MAX_ARCHIVE_BYTES {
            let obj = item.as_object_mut().unwrap();
            obj.insert("state".into(), json!("queued"));
            obj.insert("stage".into(), json!("等待本地解压"));
            obj.insert("lane".into(), json!("local"));
            obj.insert(
                "message".into(),
                json!("超过 115 云解压 20GB 上限，改为本地解压"),
            );
        } else {
            let obj = item.as_object_mut().unwrap();
            obj.insert("state".into(), json!("queued"));
            obj.insert("stage".into(), json!("待解压"));
            obj.insert("lane".into(), json!("cloud"));
            obj.insert("message".into(), json!(""));
        }
        items.push(item);
    }
    items
}

async fn scan_folder_rows(client: &P115Client, cid: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut offset = 0u64;
    for _ in 0..20 {
        let extra = [
            ("offset".to_string(), offset.to_string()),
            ("limit".to_string(), "200".to_string()),
        ];
        let data = client.list_files_raw(cid, &extra).await.map_err(p115_msg)?;
        let batch = data
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if batch.is_empty() {
            break;
        }
        let len = batch.len();
        out.extend(batch);
        if len < 200 {
            break;
        }
        offset += 200;
    }
    Ok(out)
}

async fn run_queue(
    inner: Arc<PanInner>,
    cfg: ExtractConfigPublic,
    reuse: bool,
    token: CancellationToken,
) {
    let mgr = &inner.extract;
    if !reuse {
        let scan = match inner.client_for_cookie(&inner.cookie_string().await).await {
            Ok(client) => scan_folder_rows(&client, &cfg.folder_cid).await,
            Err(e) => Err(e),
        };
        match scan {
            Ok(rows) => {
                let items = build_items(&rows);
                let mut st = mgr.state.lock().await;
                st.items = items;
                st.scanning = false;
                mgr.persist_locked(&mut st, &inner, true);
            }
            Err(e) => {
                let mut st = mgr.state.lock().await;
                st.items.push(json!({
                    "id": format!("error:{}", now_secs()),
                    "name": "任务异常",
                    "size": 0,
                    "state": "failed",
                    "stage": "失败",
                    "message": if e.is_empty() { "解压任务异常".into() } else { e },
                    "attempts": 0,
                    "percent": 0,
                    "lane": "cloud",
                    "phase": "",
                }));
                st.running = false;
                st.scanning = false;
                st.finished_at = now_f64();
                st.current = None;
                mgr.persist_locked(&mut st, &inner, true);
                return;
            }
        }
    } else {
        mgr.state.lock().await.scanning = false;
    }

    // 云端与本地双通道并发调度：各自只领取本 lane 任务，云端每轮推进一步后让出，
    // 交接给 local lane 的任务不内联执行，避免本地慢下载阻塞后续云端解压。
    let (cloud_done_tx, cloud_done_rx) = tokio::sync::watch::channel(false);
    let idle_tick = inner
        .opts
        .cloud_poll_interval
        .min(Duration::from_secs(1))
        .max(Duration::from_millis(10));

    let cloud_loop = async {
        loop {
            if token.is_cancelled() {
                break;
            }
            match pick_lane_item(mgr, &inner, "cloud").await {
                LanePick::Stop | LanePick::Empty => break,
                LanePick::Wait(secs) => {
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs_f64(secs)) => {}
                    }
                }
                LanePick::Item(item) => {
                    let id = str_of(item.get("id"));
                    let Some(cur) = mgr.get_item(&id).await else {
                        continue;
                    };
                    if str_of(cur.get("lane")) == "local" || str_of(cur.get("state")) != "running" {
                        continue;
                    }
                    let phase = str_of(cur.get("phase"));
                    match phase.as_str() {
                        "extract" => cloud_extract_step(&inner, &cfg, &cur).await,
                        "verify" => {
                            cloud_verify(&inner, &cfg, &cur, None, &verify_reason_of(&cur)).await
                        }
                        _ => cloud_prepare_step(&inner, &cfg, &cur).await,
                    }
                    if let Some(after) = mgr.get_item(&id).await
                        && str_after_running_cloud(&after)
                    {
                        tokio::select! {
                            _ = token.cancelled() => break,
                            _ = tokio::time::sleep(inner.opts.cloud_poll_interval) => {}
                        }
                    }
                }
            }
        }
        let _ = cloud_done_tx.send(true);
    };

    let local_loop = async {
        loop {
            if token.is_cancelled() {
                break;
            }
            match pick_lane_item(mgr, &inner, "local").await {
                LanePick::Stop => break,
                LanePick::Wait(secs) => {
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs_f64(secs)) => {}
                    }
                }
                LanePick::Item(item) => {
                    let id = str_of(item.get("id"));
                    local_fallback(&inner, &cfg, &id, &token).await;
                }
                LanePick::Empty => {
                    if *cloud_done_rx.borrow() {
                        break;
                    }
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(idle_tick) => {}
                    }
                }
            }
        }
    };

    tokio::join!(cloud_loop, local_loop);

    {
        let mut st = mgr.state.lock().await;
        st.running = false;
        st.scanning = false;
        st.finished_at = now_f64();
        st.current = None;
        mgr.persist_locked(&mut st, &inner, true);
    }
}

enum LanePick {
    Item(Value),
    Wait(f64),
    Empty,
    Stop,
}

fn item_lane(item: &Value) -> String {
    let l = str_of(item.get("lane"));
    if l.is_empty() { "cloud".into() } else { l }
}

/// 对齐 Python `_next_item_locked(lane)`：本 lane running 续跑优先，其次 queued，
/// 再到期的 waiting；仅有未来 waiting 时返回有界等待秒数。
async fn pick_lane_item(mgr: &ExtractManager, inner: &PanInner, lane: &str) -> LanePick {
    let mut st = mgr.state.lock().await;
    if st.stopped {
        return LanePick::Stop;
    }
    let now = now_f64();
    let chosen = st
        .items
        .iter()
        .position(|i| item_lane(i) == lane && str_of(i.get("state")) == "running");
    let chosen = chosen.or_else(|| {
        st.items
            .iter()
            .position(|i| item_lane(i) == lane && str_of(i.get("state")) == "queued")
    });
    let chosen = chosen.or_else(|| {
        st.items.iter().position(|i| {
            item_lane(i) == lane
                && str_of(i.get("state")) == "waiting"
                && i.get("nextAt").and_then(Value::as_f64).unwrap_or(0.0) <= now
        })
    });
    if let Some(idx) = chosen {
        let was_waiting = str_of(st.items[idx].get("state")) == "waiting";
        st.items[idx]["state"] = json!("running");
        st.items[idx]["stage"] = json!(if was_waiting {
            "重试中"
        } else {
            "准备中"
        });
        st.current = Some(st.items[idx].clone());
        mgr.persist_locked(&mut st, inner, false);
        return LanePick::Item(st.items[idx].clone());
    }
    let mut wait_until = 0.0_f64;
    for i in &st.items {
        if item_lane(i) == lane && str_of(i.get("state")) == "waiting" {
            let next_at = i.get("nextAt").and_then(Value::as_f64).unwrap_or(0.0);
            if next_at > 0.0 && (wait_until == 0.0 || next_at < wait_until) {
                wait_until = next_at;
            }
        }
    }
    if wait_until > 0.0 {
        LanePick::Wait((wait_until - now).clamp(1.0, 30.0))
    } else {
        LanePick::Empty
    }
}

fn str_after_running_cloud(item: &Value) -> bool {
    str_of(item.get("state")) == "running" && item_lane(item) != "local"
}

fn handoff_local_patch(message: &str) -> Value {
    json!({
        "lane": "local",
        "state": "queued",
        "stage": "等待本地解压",
        "percent": 0.0,
        "message": message,
        "nextAt": 0.0,
        "phase": "",
        "extractId": "",
        "destCid": "",
        "pollAt": 0.0,
        "pollPct": 0.0,
        "readyTries": 0,
        "verifyTries": 0,
        "verifyReason": "",
    })
}

async fn defer_item(
    mgr: &ExtractManager,
    inner: &PanInner,
    id: &str,
    delay_s: f64,
    stage: &str,
    message: &str,
    mut extra: Value,
) {
    if let Some(obj) = extra.as_object_mut() {
        obj.insert("state".into(), json!("waiting"));
        obj.insert("stage".into(), json!(stage));
        obj.insert("message".into(), json!(message));
        obj.insert("nextAt".into(), json!(now_f64() + delay_s.max(1.0)));
    }
    mgr.patch_item(inner, id, extra, false).await;
}

async fn retry_with_next_password(
    mgr: &ExtractManager,
    inner: &PanInner,
    item: &Value,
    passwords: &[String],
    idx: usize,
    reason: &str,
) {
    let next_idx = idx + 1;
    let id = str_of(item.get("id"));
    if next_idx >= passwords.len() {
        mgr.patch_item(
            inner,
            &id,
            json!({
                "state": "failed",
                "stage": "失败",
                "message": format!("{reason}，候选密码已全部失败，跳过（不转本地）"),
            }),
            true,
        )
        .await;
        return;
    }
    mgr.patch_item(
        inner,
        &id,
        json!({
            "state": "queued",
            "stage": "等待解压",
            "percent": 0.0,
            "nextAt": 0.0,
            "phase": "",
            "extractId": "",
            "destCid": "",
            "pollAt": 0.0,
            "pollPct": 0.0,
            "readyTries": 0,
            "verifyTries": 0,
            "verifyReason": "",
            "pwdIndex": next_idx,
            "message": format!("{reason}，换密码重试（还有 {} 个）", passwords.len() - next_idx),
        }),
        true,
    )
    .await;
}

async fn cloud_unavailable(mgr: &ExtractManager, inner: &PanInner, item: &Value, msg: &str) {
    let id = str_of(item.get("id"));
    if has_space_err(msg) {
        mgr.patch_item(
            inner,
            &id,
            json!({"state": "failed", "stage": "失败", "message": msg}),
            true,
        )
        .await;
    } else {
        mgr.patch_item(inner, &id, handoff_local_patch(msg), true)
            .await;
    }
}

fn unzip_status_of(v: &Value) -> i64 {
    let inner = v.get("data").filter(|d| d.is_object());
    let nested = inner
        .and_then(|i| i.get("extract_status"))
        .filter(|d| d.is_object());
    for src in [nested, inner, Some(v)].into_iter().flatten() {
        if let Some(n) = num_i64(src.get("unzip_status")) {
            return n;
        }
    }
    -1
}

async fn push_extract(client: &P115Client, pick: &str, password: &str) -> Value {
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files/push_extract");
    let form = [
        ("pick_code".to_string(), pick.to_string()),
        ("secret".to_string(), password.to_string()),
    ];
    let data = match client.post_form_json(&url, &[], &form, &[]).await {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "message": p115_msg(e)}),
    };
    let ok = data.get("state") == Some(&Value::Bool(true))
        || num_i64(data.get("state")) == Some(1)
        || num_i64(data.get("errno")) == Some(0);
    if ok {
        json!({"ok": true, "message": "已推送云解压", "unzipStatus": unzip_status_of(&data)})
    } else {
        json!({"ok": false, "message": human_error(&data, "推送云解压失败")})
    }
}

async fn read_push_progress(client: &P115Client, pick: &str) -> Value {
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files/push_extract");
    let q = [("pick_code".to_string(), pick.to_string())];
    match client.get_json(&url, &q).await {
        Ok(data) => json!({
            "ok": !(data.get("state") == Some(&Value::Bool(false)) || (is_truthy(data.get("errno")) && unzip_status_of(&data) < 0)),
            "unzipStatus": unzip_status_of(&data),
        }),
        Err(e) => json!({"ok": false, "message": p115_msg(e), "unzipStatus": -1}),
    }
}

async fn extract_info_all(client: &P115Client, pick: &str) -> Value {
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files/extract_info");
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut seen_f = HashSet::new();
    let mut seen_d = HashSet::new();
    let mut marker = String::new();
    let mut last_err = String::new();
    for _ in 0..50 {
        let q = [
            ("pick_code".to_string(), pick.to_string()),
            ("file_name".to_string(), String::new()),
            ("next_marker".to_string(), marker.clone()),
            ("page_count".to_string(), "999".to_string()),
            ("paths".to_string(), "文件".to_string()),
        ];
        let data = match client.get_json(&url, &q).await {
            Ok(v) => v,
            Err(e) => {
                last_err = p115_msg(e);
                break;
            }
        };
        if data.get("state") == Some(&Value::Bool(false)) || is_truthy(data.get("errno")) {
            last_err = human_error(&data, "读取压缩包目录失败（可能尚未就绪）");
            break;
        }
        let inner = data.get("data").filter(|d| d.is_object());
        let lst = inner
            .and_then(|i| i.get("list").or_else(|| i.get("files")))
            .or_else(|| data.get("list").or_else(|| data.get("files")))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in &lst {
            let name = {
                let a = str_of(item.get("file_name"));
                if !a.is_empty() {
                    a
                } else {
                    let b = str_of(item.get("n"));
                    if b.is_empty() {
                        str_of(item.get("name"))
                    } else {
                        b
                    }
                }
            }
            .trim()
            .to_string();
            if name.is_empty() {
                continue;
            }
            let is_dir = num_i64(item.get("file_category")) == Some(0)
                || is_truthy(item.get("ns"))
                || name.ends_with('/');
            if is_dir {
                let d = name.trim_end_matches('/').to_string();
                if !d.is_empty() && seen_d.insert(d.clone()) {
                    dirs.push(Value::String(d));
                }
            } else if seen_f.insert(name.clone()) {
                files.push(Value::String(name));
            }
        }
        let nxt = inner
            .and_then(|i| i.get("next_marker"))
            .or_else(|| data.get("next_marker"))
            .map(|v| str_of(Some(v)))
            .unwrap_or_default();
        let nxt = nxt.trim().to_string();
        if nxt.is_empty() || nxt == marker {
            return json!({"files": files, "dirs": dirs});
        }
        marker = nxt;
    }
    if !files.is_empty() || !dirs.is_empty() {
        return json!({"files": files, "dirs": dirs, "truncated": true});
    }
    json!({"files": [], "dirs": [], "message": if last_err.is_empty() { "读取压缩包目录失败（可能尚未就绪）".into() } else { last_err }})
}

async fn add_extract_file(
    client: &P115Client,
    pick: &str,
    to_pid: &str,
    files: &[Value],
    dirs: &[Value],
) -> Value {
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files/add_extract_file");
    let mut form = vec![
        ("pick_code".to_string(), pick.to_string()),
        ("paths".to_string(), "文件".to_string()),
        (
            "to_pid".to_string(),
            if to_pid.is_empty() {
                "0".into()
            } else {
                to_pid.to_string()
            },
        ),
    ];
    if files.is_empty() && dirs.is_empty() {
        form.push(("extract_file[]".to_string(), String::new()));
    } else {
        for f in files {
            form.push(("extract_file[]".to_string(), str_of(Some(f))));
        }
        for d in dirs {
            form.push(("extract_dir[]".to_string(), str_of(Some(d))));
        }
    }
    match client.post_form_json(&url, &[], &form, &[]).await {
        Ok(data) => {
            let eid = data
                .get("extract_id")
                .filter(|v| !v.is_null())
                .cloned()
                .or_else(|| {
                    data.get("data")
                        .and_then(|d| d.get("extract_id"))
                        .filter(|v| !v.is_null())
                        .cloned()
                });
            let ok = data.get("state") == Some(&Value::Bool(true))
                || num_i64(data.get("state")) == Some(1)
                || num_i64(data.get("errno")) == Some(0)
                || eid.is_some();
            if ok {
                json!({"ok": true, "message": "已提交解压到目录", "extractId": eid.map(|v| str_of(Some(&v))).unwrap_or_default()})
            } else {
                json!({"ok": false, "message": human_error(&data, "解压到目录失败")})
            }
        }
        Err(e) => json!({"ok": false, "message": p115_msg(e)}),
    }
}

async fn list_public_rows(client: &P115Client, cid: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut offset = 0u64;
    while offset < 20 * 200 {
        match client.list_files(cid, offset, 200).await {
            Ok(data) => {
                let len = data.items.len();
                for item in data.items {
                    rows.push(json!({"id": item.id, "name": item.name, "is_dir": item.is_dir, "size": item.size}));
                }
                if len < 200 {
                    break;
                }
                offset += 200;
            }
            Err(_) => break,
        }
    }
    rows
}

async fn ensure_target_folder(
    client: &P115Client,
    parent_cid: &str,
    name: &str,
) -> Result<String, String> {
    for row in list_public_rows(client, parent_cid).await {
        if row.get("is_dir").and_then(Value::as_bool) == Some(true)
            && str_of(row.get("name")) == name
        {
            return Ok(str_of(row.get("id")));
        }
    }
    let resp = client.mkdir(parent_cid, name).await.map_err(p115_msg)?;
    let cid = str_of(resp.get("cid")).or_else_if_empty(|| str_of(resp.get("file_id")));
    let cid = if cid.is_empty() {
        resp.get("data")
            .map(|d| {
                let a = str_of(d.get("cid"));
                if a.is_empty() {
                    str_of(d.get("file_id"))
                } else {
                    a
                }
            })
            .unwrap_or_default()
    } else {
        cid
    };
    if !cid.is_empty() {
        return Ok(cid);
    }
    // mkdir failed with ok response or missing cid -> re-scan once for concurrent creator
    for row in list_public_rows(client, parent_cid).await {
        if row.get("is_dir").and_then(Value::as_bool) == Some(true)
            && str_of(row.get("name")) == name
        {
            return Ok(str_of(row.get("id")));
        }
    }
    Err("创建同名文件夹失败".to_string())
}

trait OrElseIfEmpty {
    fn or_else_if_empty<F: FnOnce() -> String>(self, f: F) -> String;
}
impl OrElseIfEmpty for String {
    fn or_else_if_empty<F: FnOnce() -> String>(self, f: F) -> String {
        if self.is_empty() { f() } else { self }
    }
}

async fn overwrite_targets(client: &P115Client, dest_cid: &str, paths: &[String]) {
    if dest_cid.is_empty() || paths.is_empty() {
        return;
    }
    let names: HashSet<String> = paths
        .iter()
        .map(|p| {
            p.trim()
                .trim_matches('/')
                .split('/')
                .next()
                .unwrap_or("")
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .collect();
    let victims: Vec<String> = list_public_rows(client, dest_cid)
        .await
        .into_iter()
        .filter(|r| names.contains(&str_of(r.get("name"))))
        .map(|r| str_of(r.get("id")))
        .filter(|s| !s.is_empty())
        .collect();
    if !victims.is_empty() {
        let _ = client.delete_files(&victims).await;
    }
}

async fn folder_size_recursive(client: &P115Client, cid: &str) -> u64 {
    if cid.is_empty() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![cid.to_string()];
    let mut seen = HashSet::new();
    while let Some(cur) = stack.pop() {
        if cur.is_empty() || !seen.insert(cur.clone()) || seen.len() > 10_000 {
            continue;
        }
        for row in list_public_rows(client, &cur).await {
            if row.get("is_dir").and_then(Value::as_bool) == Some(true) {
                stack.push(str_of(row.get("id")));
            } else {
                total = total.saturating_add(num_i64(row.get("size")).unwrap_or(0).max(0) as u64);
            }
        }
    }
    total
}

async fn cloud_prepare_step(inner: &Arc<PanInner>, cfg: &ExtractConfigPublic, item: &Value) {
    let mgr = &inner.extract;
    let id = str_of(item.get("id"));
    let pick = str_of(item.get("pickCode"));
    let name = str_of(item.get("name"));
    let Ok(client) = inner.client_for_cookie(&inner.cookie_string().await).await else {
        mgr.patch_item(inner, &id, handoff_local_patch("尚未绑定 115 网盘"), true)
            .await;
        return;
    };
    let passwords = candidate_passwords(&cfg.password, &str_of(item.get("pwd")));
    let mut idx = item.get("pwdIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
    if idx >= passwords.len() {
        mgr.patch_item(inner, &id, json!({"state": "failed", "stage": "失败", "message": "所有候选密码在云端均未通过，跳过（不转本地）"}), true).await;
        return;
    }
    let phase = str_of(item.get("phase"));
    let now = now_f64();
    if phase != "prepare" {
        let snap = account_check(inner, false).await;
        if snap.get("bound").and_then(Value::as_bool) == Some(true)
            && is_truthy(snap.get("checked_at"))
            && snap.get("status").and_then(Value::as_str) == Some("ok")
            && snap.get("vip_active").and_then(Value::as_bool) != Some(true)
        {
            mgr.patch_item(
                inner,
                &id,
                handoff_local_patch("115 云解压仅会员可用（当前账号未开通），改为本地解压"),
                true,
            )
            .await;
            return;
        }
        mgr.patch_item(
            inner,
            &id,
            json!({"stage": "云端准备中", "percent": 0.0, "message": ""}),
            false,
        )
        .await;
        let mut status = -1i64;
        while idx < passwords.len() {
            let push = push_extract(&client, &pick, &passwords[idx]).await;
            if push.get("ok").and_then(Value::as_bool) == Some(true) {
                let raw_status = num_i64(push.get("unzipStatus")).unwrap_or(-1);
                status = if raw_status == 6 {
                    let prog = read_push_progress(&client, &pick).await;
                    resolve_push_status(raw_status, num_i64(prog.get("unzipStatus")))
                } else {
                    raw_status
                };
                break;
            }
            let msg = str_of(push.get("message"));
            if !is_password_error(&msg) {
                if is_fatal_cloud_error(&msg) {
                    cloud_unavailable(mgr, inner, item, &msg).await;
                    return;
                }
                if msg.contains("404") || msg.contains("HTTP 4") || msg.contains("HTTP 5") {
                    mgr.patch_item(
                        inner,
                        &id,
                        handoff_local_patch(&format!("云端接口不可用：{msg}")),
                        true,
                    )
                    .await;
                    return;
                }
                let tries = item.get("readyTries").and_then(Value::as_i64).unwrap_or(0) + 1;
                if tries > CLOUD_READY_MAX_TRIES {
                    mgr.patch_item(
                        inner,
                        &id,
                        handoff_local_patch(&format!("云端持续无法开始预解析：{msg}")),
                        true,
                    )
                    .await;
                    return;
                }
                let delay = CLOUD_READY_BACKOFF_S[((tries - 1).min(2)) as usize] as f64;
                defer_item(
                    mgr,
                    inner,
                    &id,
                    delay,
                    "等待云端准备",
                    &msg,
                    json!({"readyTries": tries}),
                )
                .await;
                return;
            }
            idx += 1;
        }
        if idx >= passwords.len() {
            mgr.patch_item(inner, &id, json!({"state": "failed", "stage": "失败", "message": "云端拒绝了所有候选密码，跳过（不转本地）"}), true).await;
            return;
        }
        mgr.patch_item(
            inner,
            &id,
            json!({"pwdIndex": idx, "phase": "prepare", "pushAt": now, "readyTries": 0}),
            false,
        )
        .await;
        if status == 6 {
            let reason = if passwords[idx].is_empty() {
                "该压缩包需要密码".to_string()
            } else {
                "115 云解压失败（密码可能不对）".to_string()
            };
            retry_with_next_password(mgr, inner, item, &passwords, idx, &reason).await;
            return;
        }
        if status != 4 {
            defer_item(
                mgr,
                inner,
                &id,
                inner.opts.cloud_ready_wait.as_secs_f64(),
                "等待云端准备",
                "115 还在后台预解析，10 分钟后复查",
                json!({"phase": "prepare", "pwdIndex": idx, "pushAt": now}),
            )
            .await;
            return;
        }
    } else {
        mgr.patch_item(inner, &id, json!({"stage": "云端准备中"}), false)
            .await;
        let prog = read_push_progress(&client, &pick).await;
        let status = num_i64(prog.get("unzipStatus")).unwrap_or(-1);
        if status == 6 {
            let reason = if passwords[idx].is_empty() {
                "该压缩包需要密码".to_string()
            } else {
                "115 云解压失败（密码可能不对）".to_string()
            };
            retry_with_next_password(mgr, inner, item, &passwords, idx, &reason).await;
            return;
        }
        if status != 4 {
            let tries = item.get("readyTries").and_then(Value::as_i64).unwrap_or(0) + 1;
            let pushed_at = item.get("pushAt").and_then(Value::as_f64).unwrap_or(now);
            if tries > CLOUD_READY_MAX_TRIES || now - pushed_at > CLOUD_READY_MAX_S {
                mgr.patch_item(
                    inner,
                    &id,
                    handoff_local_patch("云端长时间未完成预解析，改用本地解压"),
                    true,
                )
                .await;
                return;
            }
            defer_item(
                mgr,
                inner,
                &id,
                inner.opts.cloud_ready_wait.as_secs_f64(),
                "等待云端准备",
                "115 还在后台预解析，10 分钟后复查",
                json!({"readyTries": tries}),
            )
            .await;
            return;
        }
    }

    let info = extract_info_all(&client, &pick).await;
    let truncated = info
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let files = if truncated {
        Vec::new()
    } else {
        info.get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let dirs = if truncated {
        Vec::new()
    } else {
        info.get("dirs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    if !truncated && files.is_empty() && dirs.is_empty() {
        let message = str_of(info.get("message"));
        if message.is_empty() || is_password_error(&message) {
            retry_with_next_password(
                mgr,
                inner,
                item,
                &passwords,
                idx,
                "云端未解析出文件（密码可能不对）",
            )
            .await;
            return;
        }
        if is_fatal_cloud_error(&message) {
            cloud_unavailable(mgr, inner, item, &message).await;
            return;
        }
        let tries = item.get("readyTries").and_then(Value::as_i64).unwrap_or(0) + 1;
        if tries > CLOUD_READY_MAX_TRIES {
            mgr.patch_item(inner, &id, handoff_local_patch(&message), true)
                .await;
            return;
        }
        let delay = CLOUD_READY_BACKOFF_S[((tries - 1).min(2)) as usize] as f64;
        defer_item(
            mgr,
            inner,
            &id,
            delay,
            "等待云端准备",
            &message,
            json!({"readyTries": tries}),
        )
        .await;
        return;
    }
    let dest_name = same_name_folder_label(&name, None);
    let dest_cid = match ensure_target_folder(&client, &cfg.folder_cid, &dest_name).await {
        Ok(c) => c,
        Err(message) => {
            if is_fatal_cloud_error(&message) {
                cloud_unavailable(mgr, inner, item, &message).await;
                return;
            }
            let tries = item.get("readyTries").and_then(Value::as_i64).unwrap_or(0) + 1;
            if tries > CLOUD_READY_MAX_TRIES {
                mgr.patch_item(inner, &id, handoff_local_patch(&message), true)
                    .await;
                return;
            }
            let delay = CLOUD_READY_BACKOFF_S[((tries - 1).min(2)) as usize] as f64;
            defer_item(
                mgr,
                inner,
                &id,
                delay,
                "等待云端准备",
                &message,
                json!({"readyTries": tries}),
            )
            .await;
            return;
        }
    };
    if !truncated {
        let mut paths: Vec<String> = files.iter().map(|v| str_of(Some(v))).collect();
        paths.extend(dirs.iter().map(|v| str_of(Some(v))));
        overwrite_targets(&client, &dest_cid, &paths).await;
    }
    let add = add_extract_file(&client, &pick, &dest_cid, &files, &dirs).await;
    if add.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = str_of(add.get("message"));
        if is_password_error(&message) {
            retry_with_next_password(mgr, inner, item, &passwords, idx, "云端拒绝该密码").await;
            return;
        }
        if is_fatal_cloud_error(&message) {
            cloud_unavailable(mgr, inner, item, &message).await;
            return;
        }
        let tries = item.get("readyTries").and_then(Value::as_i64).unwrap_or(0) + 1;
        if tries > CLOUD_READY_MAX_TRIES {
            mgr.patch_item(inner, &id, handoff_local_patch(&message), true)
                .await;
            return;
        }
        let delay = CLOUD_READY_BACKOFF_S[((tries - 1).min(2)) as usize] as f64;
        defer_item(
            mgr,
            inner,
            &id,
            delay,
            "等待云端准备",
            &message,
            json!({"readyTries": tries}),
        )
        .await;
        return;
    }
    mgr.patch_item(
        inner,
        &id,
        json!({
            "state": "running",
            "stage": "云端解压中",
            "message": "已提交解压，正在等待 115 返回进度",
            "phase": "extract",
            "extractId": str_of(add.get("extractId")),
            "destCid": dest_cid,
            "submittedAt": now_f64(),
            "pollAt": 0.0,
            "pollPct": 0.0,
            "readyTries": 0,
            "verifyTries": 0,
            "pwdIndex": idx,
        }),
        true,
    )
    .await;
}

fn parse_extract_progress(data: &Value) -> (Option<f64>, Option<i64>, i64, bool) {
    let inner = data.get("data").filter(|d| d.is_object());
    let nested = inner
        .and_then(|i| i.get("extract_status"))
        .filter(|d| d.is_object());
    let pick_val = |keys: &[&str]| -> Option<&Value> {
        for src in [nested, inner, Some(data)].into_iter().flatten() {
            for k in keys {
                if let Some(v) = src.get(*k).filter(|v| !v.is_null()) {
                    return Some(v);
                }
            }
        }
        None
    };
    let pct = pick_val(&["progress", "percent", "percentDone"]).and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    });
    let bytes =
        pick_val(&["extract_size", "extracted_size", "done_size", "unzip_size"]).and_then(|v| {
            match v {
                Value::Number(n) => n.as_f64().map(|f| f as i64),
                Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
                _ => None,
            }
        });
    let status = unzip_status_of(data);
    (pct, bytes, status, pct.is_some_and(|p| p >= 100.0))
}

async fn extract_progress_once(client: &P115Client, extract_id: &str) -> Value {
    if extract_id.is_empty() {
        return json!({"ok": true, "percent": Value::Null, "bytes": Value::Null, "done": false, "unzipStatus": -1});
    }
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files/add_extract");
    let q = [("extract_id".to_string(), extract_id.to_string())];
    match client.get_json(&url, &q).await {
        Ok(data) => {
            if data.get("state") == Some(&Value::Bool(false)) && is_truthy(data.get("errno")) {
                return json!({"ok": false, "message": human_error(&data, "查询解压进度失败")});
            }
            let (pct, bytes, status, done) = parse_extract_progress(&data);
            json!({"ok": true, "percent": pct, "bytes": bytes, "unzipStatus": status, "done": done})
        }
        Err(e) => json!({"ok": false, "message": format!("查询解压进度失败：{}", p115_msg(e))}),
    }
}

async fn cloud_extract_step(inner: &Arc<PanInner>, cfg: &ExtractConfigPublic, item: &Value) {
    let mgr = &inner.extract;
    let id = str_of(item.get("id"));
    let client = match inner.client_for_cookie(&inner.cookie_string().await).await {
        Ok(c) => c,
        Err(_) => return,
    };
    mgr.patch_item(inner, &id, json!({"stage": "云端解压中"}), false)
        .await;
    let prog = extract_progress_once(&client, &str_of(item.get("extractId"))).await;
    if prog.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = str_of(prog.get("message"));
        if is_fatal_cloud_error(&message) {
            cloud_unavailable(mgr, inner, item, &message).await;
            return;
        }
        let tries = item.get("readyTries").and_then(Value::as_i64).unwrap_or(0) + 1;
        if tries > CLOUD_READY_MAX_TRIES {
            cloud_verify(inner, cfg, item, None, "timeout").await;
            return;
        }
        let delay = CLOUD_READY_BACKOFF_S[((tries - 1).min(2)) as usize] as f64;
        defer_item(
            mgr,
            inner,
            &id,
            delay,
            "进度查询失败",
            &message,
            json!({"readyTries": tries}),
        )
        .await;
        return;
    }
    mgr.patch_item(inner, &id, json!({"readyTries": 0}), false)
        .await;
    let status = num_i64(prog.get("unzipStatus")).unwrap_or(-1);
    let passwords = candidate_passwords(&cfg.password, &str_of(item.get("pwd")));
    let idx = item.get("pwdIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
    if status == 6 {
        let reason = if passwords.get(idx).map(String::as_str) == Some("") {
            "该压缩包需要密码"
        } else {
            "115 云解压失败（密码可能不对）"
        };
        retry_with_next_password(mgr, inner, item, &passwords, idx, reason).await;
        return;
    }
    let target = num_i64(item.get("size")).unwrap_or(0).max(0) as u64;
    let dest_cid = str_of(item.get("destCid"));
    let submitted = item
        .get("submittedAt")
        .and_then(Value::as_f64)
        .unwrap_or(now_f64());
    let now = now_f64();
    let prev_at = item.get("pollAt").and_then(Value::as_f64).unwrap_or(0.0);
    let prev_ratio = item
        .get("pollPct")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(0.0)
        / 100.0;
    let mut ratio = prog
        .get("percent")
        .and_then(Value::as_f64)
        .map(|p| p / 100.0);
    if ratio.is_none()
        && let Some(b) = prog
            .get("bytes")
            .and_then(Value::as_f64)
            .filter(|_| target > 0)
    {
        ratio = Some(b / target as f64);
    }
    if prog.get("done").and_then(Value::as_bool) == Some(true) {
        ratio = Some(1.0);
    }
    if ratio.is_none() && status == 1 {
        if now - submitted >= CLOUD_EXTRACT_DEADLINE_S {
            cloud_verify(inner, cfg, item, None, "timeout").await;
            return;
        }
        defer_item(
            mgr,
            inner,
            &id,
            inner.opts.cloud_ready_wait.as_secs_f64(),
            "等待云端解压",
            "115 仍在服务器端解压，10 分钟后复查",
            json!({}),
        )
        .await;
        return;
    }
    let mut measured: Option<u64> = None;
    if ratio.is_none() && !dest_cid.is_empty() && target > 0 {
        let m = folder_size_recursive(&client, &dest_cid).await;
        measured = Some(m);
        ratio = Some(m as f64 / target as f64);
    }
    let ratio = ratio.unwrap_or(prev_ratio).clamp(0.0, 1.0);
    if let Some(m) = measured {
        if size_ok(m, target) {
            cloud_verify(inner, cfg, item, Some(m), "complete").await;
            return;
        }
    } else if ratio >= 1.0 {
        cloud_verify(inner, cfg, item, None, "complete").await;
        return;
    }
    if now - submitted >= CLOUD_EXTRACT_HARD_DEADLINE_S {
        cloud_verify(inner, cfg, item, None, "timeout").await;
        return;
    }
    let changed = prev_at <= 0.0 || (ratio - prev_ratio).abs() > 1e-4;
    let poll_at = if changed { now } else { prev_at };
    if !changed && now - poll_at >= CLOUD_STALL_LIMIT_S {
        cloud_verify(inner, cfg, item, None, "stalled").await;
        return;
    }
    let pct_text = (ratio * 100.0) as i64;
    let (stage, message) = if ratio <= 0.0 {
        (
            "等待重试".to_string(),
            "暂未产生解压产物，115 可能还在后台处理".to_string(),
        )
    } else if changed && ratio > prev_ratio {
        (
            format!("云端解压中 {pct_text}%"),
            format!("已解压 {pct_text}%"),
        )
    } else {
        (
            format!("云端解压中 {pct_text}%"),
            format!("已解压 {pct_text}%，进度暂未变化"),
        )
    };
    mgr.patch_item(
        inner,
        &id,
        json!({
            "state": "running",
            "stage": stage,
            "message": message,
            "percent": ratio * 100.0,
            "pollAt": poll_at,
            "pollPct": ratio * 100.0,
            "readyTries": 0,
        }),
        false,
    )
    .await;
}

fn verify_reason_of(item: &Value) -> String {
    let reason = str_of(item.get("verifyReason"));
    if reason.is_empty() {
        "complete".to_string()
    } else {
        reason
    }
}

async fn cloud_verify(
    inner: &Arc<PanInner>,
    cfg: &ExtractConfigPublic,
    item: &Value,
    out_size: Option<u64>,
    reason: &str,
) {
    let mgr = &inner.extract;
    let id = str_of(item.get("id"));
    let target = num_i64(item.get("size")).unwrap_or(0).max(0) as u64;
    let dest_cid = str_of(item.get("destCid"));
    let client = match inner.client_for_cookie(&inner.cookie_string().await).await {
        Ok(c) => c,
        Err(_) => return,
    };
    let out_size = match out_size {
        Some(s) => s,
        None => folder_size_recursive(&client, &dest_cid).await,
    };
    let passwords = candidate_passwords(&cfg.password, &str_of(item.get("pwd")));
    let idx = item.get("pwdIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
    if size_ok(out_size, target) {
        let _ = client.delete_files(&[str_of(item.get("fid"))]).await;
        let pwd = passwords.get(idx).map(String::as_str).unwrap_or("");
        mgr.patch_item(inner, &id, json!({
            "state": "done", "stage": "完成", "percent": 100.0, "nextAt": 0.0,
            "phase": "", "extractId": "", "destCid": "", "pollAt": 0.0, "pollPct": 0.0,
            "message": format!("云端解压完成（{}），已删除原文件{}", fmt_size(out_size), pwd_note(pwd)),
        }), true).await;
        return;
    }
    if item.get("verifyTries").and_then(Value::as_i64).unwrap_or(0) == 0 {
        let detail = if out_size == 0 {
            "产物尚未落地".to_string()
        } else {
            format!(
                "产物 {} 小于原文件 {}",
                fmt_size(out_size),
                fmt_size(target)
            )
        };
        defer_item(
            mgr,
            inner,
            &id,
            inner.opts.cloud_verify_settle.as_secs_f64(),
            "核对产物",
            &format!("{detail}，稍后复核"),
            json!({
                "phase": "verify", "verifyTries": 1, "verifyReason": reason,
            }),
        )
        .await;
        return;
    }
    if out_size == 0 {
        if reason == "timeout" {
            mgr.patch_item(
                inner,
                &id,
                handoff_local_patch("云端长时间未产出文件（115 仍显示解压中），改用本地解压"),
                true,
            )
            .await;
            return;
        }
        if idx + 1 < passwords.len() {
            retry_with_next_password(
                mgr,
                inner,
                item,
                &passwords,
                idx,
                "云端未产生解压产物（密码可能不对）",
            )
            .await;
            return;
        }
        mgr.patch_item(inner, &id, json!({"state": "failed", "stage": "失败", "message": "云端未产生解压产物，候选密码已全部失败，跳过（不转本地）"}), true).await;
        return;
    }
    if !dest_cid.is_empty() {
        let _ = client.delete_files(&[dest_cid]).await;
    }
    let reason_text = match reason {
        "complete" => "进度已到 100%",
        "timeout" => "等待超时",
        "stalled" => "长时间无进展",
        "empty" => "未产生产物",
        other => other,
    };
    mgr.patch_item(
        inner,
        &id,
        handoff_local_patch(&format!(
            "云端产物 {} 小于原文件 {}（{}），改用本地解压",
            fmt_size(out_size),
            fmt_size(target),
            reason_text
        )),
        true,
    )
    .await;
}

async fn download_archive(
    inner: &Arc<PanInner>,
    client: &P115Client,
    pick: &str,
    target: &Path,
    item_id: &str,
    token: &CancellationToken,
) -> Result<(), String> {
    let ua = client.ios_user_agent().await;
    let info = client.play_url(pick, Some(&ua)).await.map_err(p115_msg)?;
    let mut headers = axum::http::HeaderMap::new();
    for (k, v) in &info.headers {
        if let (Ok(name), Ok(val)) = (
            axum::http::header::HeaderName::from_bytes(k.as_bytes()),
            axum::http::header::HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    let proxy = inner
        .state
        .http
        .proxy_url_for_target(
            &inner.state.settings,
            &inner.state.json,
            &inner.state.paths,
            "",
            "115",
        )
        .await;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(60))
        // 对齐 Python httpx.Timeout(60, read=300)：不限制总时长，但读空闲超时 300s。
        .read_timeout(Duration::from_secs(300));
    if let Some(p) = proxy.filter(|s| !s.trim().is_empty())
        && let Ok(px) = reqwest::Proxy::all(p)
    {
        builder = builder.proxy(px);
    }
    let http = builder.build().map_err(|e| e.to_string())?;
    let resp = http
        .get(&info.url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("下载失败：HTTP {}", resp.status().as_u16()));
    }
    let total = resp.content_length().unwrap_or(0);
    let dir = target.parent().unwrap_or(Path::new("."));
    let free = fs2::available_space(dir).unwrap_or(0);
    if total > 0 && total.saturating_add(inner.opts.local_min_free_bytes) > free {
        return Err("本地磁盘空间不足，无法下载压缩包".to_string());
    }
    let mut file = tokio::fs::File::create(target)
        .await
        .map_err(|e| format!("创建下载文件失败：{e}"))?;
    let mut stream = resp.bytes_stream();
    let mut done = 0u64;
    let mut checked = 0u64;
    let mut last_pct = -1i64;
    while let Some(next) = tokio::select! {
        _ = token.cancelled() => None,
        c = stream.next() => c,
    } {
        let chunk = next.map_err(|e| format!("下载中断：{e}"))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入下载文件失败：{e}"))?;
        done = done.saturating_add(chunk.len() as u64);
        if done >= checked.saturating_add(LOCAL_FREE_CHECK_STEP) {
            checked = done;
            if fs2::available_space(dir).unwrap_or(0) < inner.opts.local_min_free_bytes {
                return Err("本地磁盘空间不足，已停止下载".to_string());
            }
        }
        if total > 0 {
            let pct = (done as f64 * 100.0 / total as f64).min(99.0) as i64;
            if pct != last_pct {
                last_pct = pct;
                inner
                    .extract
                    .patch_item(
                        inner,
                        item_id,
                        json!({"percent": (done as f64 * 100.0 / total as f64).min(99.0)}),
                        false,
                    )
                    .await;
            }
        }
    }
    if token.is_cancelled() {
        return Err("任务已取消".to_string());
    }
    file.flush().await.map_err(|e| e.to_string())?;
    Ok(())
}

fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = fs::read_dir(d) {
            for entry in rd.flatten() {
                if let Ok(md) = entry.metadata() {
                    if md.is_dir() {
                        stack.push(entry.path());
                    } else if md.is_file() {
                        total = total.saturating_add(md.len());
                    }
                }
            }
        }
    }
    total
}

async fn collect_paths(root: &Path) -> Vec<PathBuf> {
    fn walk(cur: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = fs::read_dir(cur) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let Ok(md) = fs::symlink_metadata(&p) {
                    if md.is_dir() {
                        out.push(p.clone());
                        walk(&p, out);
                    } else if md.is_file() {
                        out.push(p);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort_by_key(|p| {
        let depth = p
            .strip_prefix(root)
            .map(|r| r.components().count())
            .unwrap_or(0);
        (depth, p.to_string_lossy().to_string())
    });
    out
}

async fn upload_tree(
    inner: &Arc<PanInner>,
    client: &P115Client,
    root: &Path,
    parent_cid: &str,
    item_id: &str,
    token: &CancellationToken,
) -> Result<(), String> {
    let entries = collect_paths(root).await;
    let mut cid_map: HashMap<PathBuf, String> =
        HashMap::from([(root.to_path_buf(), parent_cid.to_string())]);
    let file_count = entries.iter().filter(|p| p.is_file()).count().max(1);
    let mut caches: HashMap<String, HashMap<String, String>> = HashMap::new();
    async fn children_cached(
        client: &P115Client,
        caches: &mut HashMap<String, HashMap<String, String>>,
        cid: &str,
        want_dir: bool,
    ) -> HashMap<String, String> {
        let key = format!("{}:{}", cid, if want_dir { 'd' } else { 'f' });
        if let Some(c) = caches.get(&key) {
            return c.clone();
        }
        let map: HashMap<String, String> = list_public_rows(client, cid)
            .await
            .into_iter()
            .filter(|r| r.get("is_dir").and_then(Value::as_bool) == Some(want_dir))
            .map(|r| (str_of(r.get("name")), str_of(r.get("id"))))
            .collect();
        caches.insert(key, map.clone());
        map
    }
    let mut done = 0usize;
    for entry in entries {
        if token.is_cancelled() {
            return Err("任务已取消".to_string());
        }
        let parent_path = entry.parent().unwrap_or(root).to_path_buf();
        let parent_cid_cur = cid_map
            .get(&parent_path)
            .cloned()
            .unwrap_or_else(|| parent_cid.to_string());
        let name = entry
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if entry.is_dir() {
            if entry == root {
                continue;
            }
            let dirs = children_cached(client, &mut caches, &parent_cid_cur, true).await;
            let cid = match dirs.get(&name).cloned().filter(|c| !c.is_empty()) {
                Some(c) => c,
                None => {
                    let resp = client
                        .mkdir(&parent_cid_cur, &name)
                        .await
                        .map_err(p115_msg)?;
                    let new_cid = {
                        let top = str_of(resp.get("cid"))
                            .or_else_if_empty(|| str_of(resp.get("file_id")));
                        if !top.is_empty() {
                            top
                        } else {
                            resp.get("data")
                                .map(|d| {
                                    let a = str_of(d.get("cid"));
                                    if a.is_empty() {
                                        str_of(d.get("file_id"))
                                    } else {
                                        a
                                    }
                                })
                                .unwrap_or_default()
                        }
                    };
                    if !new_cid.is_empty() {
                        let mut m =
                            children_cached(client, &mut caches, &parent_cid_cur, true).await;
                        m.insert(name.clone(), new_cid.clone());
                        caches.insert(format!("{}:d", parent_cid_cur), m);
                        new_cid
                    } else {
                        return Err(format!("创建目录失败：{name}"));
                    }
                }
            };
            cid_map.insert(entry.clone(), cid);
            continue;
        }
        if token.is_cancelled() {
            return Err("任务已取消".to_string());
        }
        let mut files = children_cached(client, &mut caches, &parent_cid_cur, false).await;
        if let Some(old_id) = files.remove(&name).filter(|s| !s.is_empty()) {
            let _ = client.delete_files(&[old_id]).await;
        }
        caches.insert(format!("{}:f", parent_cid_cur), files);
        client
            .upload_file(
                &entry,
                &parent_cid_cur,
                Some(&name),
                UploadOptions::default(),
            )
            .await
            .map_err(p115_msg)?;
        done += 1;
        inner
            .extract
            .patch_item(
                inner,
                item_id,
                json!({"percent": (done as f64 * 100.0 / file_count as f64).min(99.0)}),
                false,
            )
            .await;
    }
    Ok(())
}

async fn local_fallback(
    inner: &Arc<PanInner>,
    cfg: &ExtractConfigPublic,
    item_id: &str,
    token: &CancellationToken,
) {
    let mgr = &inner.extract;
    let Some(item) = mgr.get_item(item_id).await else {
        return;
    };
    let name = str_of(item.get("name"));
    let size = num_i64(item.get("size")).unwrap_or(0).max(0) as u64;
    let folder_cid = cfg.folder_cid.clone();
    let Ok(workdir) = tempfile::Builder::new()
        .prefix("item-")
        .tempdir_in(work_root(inner))
    else {
        mgr.patch_item(
            inner,
            item_id,
            json!({"state": "failed", "stage": "失败", "message": "创建本地临时目录失败"}),
            true,
        )
        .await;
        return;
    };
    let Ok(client) = inner.client_for_cookie(&inner.cookie_string().await).await else {
        mgr.patch_item(
            inner,
            item_id,
            json!({"state": "failed", "stage": "失败", "message": "尚未绑定 115 网盘"}),
            true,
        )
        .await;
        return;
    };
    let archive_path = workdir.path().join(safe_local_name(&name));
    mgr.patch_item(
        inner,
        item_id,
        json!({"stage": "下载原文件", "percent": 0.0}),
        false,
    )
    .await;
    if let Err(e) = download_archive(
        inner,
        &client,
        &str_of(item.get("pickCode")),
        &archive_path,
        item_id,
        token,
    )
    .await
    {
        if !token.is_cancelled() {
            mgr.patch_item(
                inner,
                item_id,
                json!({"state": "failed", "stage": "失败", "message": e}),
                true,
            )
            .await;
        }
        return;
    }

    let out_dir = workdir.path().join("out");
    let passwords = candidate_passwords(&cfg.password, &str_of(item.get("pwd")));
    let mut last_err = String::new();
    for pwd in passwords {
        if token.is_cancelled() {
            return;
        }
        mgr.patch_item(
            inner,
            item_id,
            json!({"stage": "本地解压", "percent": 0.0, "message": ""}),
            false,
        )
        .await;
        let _ = fs::remove_dir_all(&out_dir);
        if let Err(e) = fs::create_dir_all(&out_dir) {
            last_err = e.to_string();
            continue;
        }
        let ap = archive_path.clone();
        let od = out_dir.clone();
        let pwd_c = pwd.clone();
        let quotas: ExtractQuotas = inner.opts.quotas;
        let tok = token.clone();
        let extracted =
            tokio::task::spawn_blocking(move || extract_archive(&ap, &od, &pwd_c, &quotas, &tok))
                .await;
        if let Err(e) = match extracted {
            Ok(Ok(())) => Ok(()),
            Ok(Err(msg)) => Err(msg),
            Err(je) => Err(format!("解压任务异常：{je}")),
        } {
            last_err = if e.is_empty() {
                "解压失败".into()
            } else {
                e
            };
            continue;
        }
        let out_size = dir_size(&out_dir);
        if !size_ok(out_size, size) {
            last_err = format!(
                "本地解压产物 {} 小于原文件 {}",
                fmt_size(out_size),
                fmt_size(size)
            );
            continue;
        }
        mgr.patch_item(
            inner,
            item_id,
            json!({"stage": "上传解压文件", "percent": 0.0}),
            false,
        )
        .await;
        let dest_name = same_name_folder_label(&name, None);
        let dest_cid = match ensure_target_folder(&client, &folder_cid, &dest_name).await {
            Ok(c) => c,
            Err(e) => {
                mgr.patch_item(inner, item_id, json!({"state": "failed", "stage": "失败", "message": format!("创建同名文件夹失败：{e}")}), true).await;
                return;
            }
        };
        let dest_cid = if dest_cid.is_empty() {
            folder_cid.clone()
        } else {
            dest_cid
        };
        if let Err(e) = upload_tree(inner, &client, &out_dir, &dest_cid, item_id, token).await {
            if token.is_cancelled() {
                return;
            }
            mgr.patch_item(
                inner,
                item_id,
                json!({"state": "failed", "stage": "失败", "message": e}),
                true,
            )
            .await;
            return;
        }
        if token.is_cancelled() {
            return;
        }
        if let Err(e) = client.delete_files(&[str_of(item.get("fid"))]).await {
            if token.is_cancelled() {
                return;
            }
            mgr.patch_item(
                inner,
                item_id,
                json!({"state": "failed", "stage": "失败", "message": p115_msg(e)}),
                true,
            )
            .await;
            return;
        }
        if token.is_cancelled() {
            return;
        }
        mgr.patch_item(inner, item_id, json!({
            "state": "done", "stage": "完成", "percent": 100.0,
            "message": format!("本地解压并上传完成（{}），已删除原文件{}", fmt_size(out_size), pwd_note(&pwd)),
        }), true).await;
        return;
    }
    let _ = fs::remove_dir_all(&out_dir);
    let reason = if last_err.is_empty() {
        "所有预设密码均未通过".to_string()
    } else {
        last_err
    };
    mgr.patch_item(
        inner,
        item_id,
        json!({
            "state": "failed", "stage": "失败",
            "message": format!("本地解压失败：{reason}，已清理产物"),
        }),
        true,
    )
    .await;
}

#[cfg(test)]
mod candidate_tests {
    use super::{candidate_passwords, resolve_push_status, verify_reason_of};
    use serde_json::json;

    #[test]
    fn duplicate_push_status_is_rechecked() {
        assert_eq!(resolve_push_status(6, Some(4)), 4);
        assert_eq!(resolve_push_status(6, Some(1)), 1);
        assert_eq!(resolve_push_status(6, Some(0)), 0);
        assert_eq!(resolve_push_status(6, Some(6)), 6);
        assert_eq!(resolve_push_status(6, None), 6);
        assert_eq!(resolve_push_status(6, Some(-1)), 6);
        assert_eq!(resolve_push_status(4, Some(6)), 4);
        assert_eq!(resolve_push_status(-1, Some(4)), -1);
    }

    #[test]
    fn verify_reason_reads_deferred_reason() {
        assert_eq!(verify_reason_of(&json!({})), "complete");
        assert_eq!(verify_reason_of(&json!({"verifyReason": ""})), "complete");
        assert_eq!(
            verify_reason_of(&json!({"verifyReason": "timeout"})),
            "timeout"
        );
        assert_eq!(
            verify_reason_of(&json!({"verifyReason": "stalled"})),
            "stalled"
        );
    }

    #[test]
    fn candidate_password_order_and_case_dedup() {
        let list = candidate_passwords("CfgPass", "NamePass");
        assert_eq!(list[0], "NamePass");
        assert_eq!(list[1], "CfgPass");
        assert_eq!(list[2], "");
        assert!(list.iter().any(|p| p == "sehuatang"));
        let dup = candidate_passwords("sehuatang", "SEHUATANG");
        assert_eq!(dup[0], "SEHUATANG");
        assert_eq!(
            dup.iter()
                .filter(|p| p.eq_ignore_ascii_case("sehuatang"))
                .count(),
            1
        );
    }
}
