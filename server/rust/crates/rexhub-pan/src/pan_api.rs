use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Multipart, State, multipart::MultipartRejection};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use chrono::Utc;
use futures::StreamExt;
use lru::LruCache;
use rexhub_drive115::P115Client;
use rexhub_drive115::cookies::require_cookie_parts;
use rexhub_drive115::endpoints::P115Endpoints;
use rexhub_drive115::errno::check_response;
use rexhub_drive115::upload::UploadOptions;
use rexhub_text::classify::classify_maker_kind_with_board_map;
use rexhub_text::pan_targets::{normalize_source, resolve_p115_folder};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::util::{
    error_resp, hashes_from_offline_urls, is_115_share_link, is_offline_url, is_truthy, now_f64,
    now_secs, num_i64, p115_msg, parse_cid, parse_share_link_for_save, parse_share_url_115,
    password_labelled_name, public_envelope_response, public_result_clean, raw_json,
    require_admin_session, require_session, str_of, tagged_received_name, upstream_resp,
};
use crate::validate::{
    FieldError, float_field, one_field_err, query_i64, read_body_json, required_query_str,
    str_field, string_list_field, validation_response,
};
use crate::{PanInner, PanService};

pub(crate) struct AccountCacheEntry {
    pub at: f64,
    pub cookie: String,
    pub data: Value,
}

pub(crate) struct ThumbCache {
    map: LruCache<String, (Vec<u8>, String)>,
    bytes: usize,
}

impl ThumbCache {
    pub fn new() -> Self {
        Self {
            map: LruCache::new(NonZeroUsize::new(512).unwrap_or(NonZeroUsize::MIN)),
            bytes: 0,
        }
    }

    pub fn get(&mut self, key: &str) -> Option<(Vec<u8>, String)> {
        self.map.get(key).cloned()
    }

    pub fn insert(&mut self, key: String, value: (Vec<u8>, String)) {
        self.insert_with_limits(key, value, 64 * 1024 * 1024, 8 * 1024 * 1024, 512);
    }

    pub fn insert_with_limits(
        &mut self,
        key: String,
        value: (Vec<u8>, String),
        byte_budget: usize,
        max_item_bytes: usize,
        max_count: usize,
    ) {
        let size = value.0.len();
        if size > max_item_bytes || max_count == 0 {
            return;
        }
        if let Some(old) = self.map.pop(&key) {
            self.bytes = self.bytes.saturating_sub(old.0.len());
        }
        self.map.put(key, value);
        self.bytes += size;
        while self.map.len() > max_count || self.bytes > byte_budget {
            if let Some((_, evicted)) = self.map.pop_lru() {
                self.bytes = self.bytes.saturating_sub(evicted.0.len());
            } else {
                self.bytes = 0;
                break;
            }
        }
    }
}

fn unbound_snapshot() -> Value {
    json!({
        "bound": false,
        "status": "unbound",
        "username": "",
        "total": Value::Null,
        "used": Value::Null,
        "bound_at": Value::Null,
        "checked_at": Value::Null,
        "message": "",
        "avatar": "",
        "vip_active": false,
        "vip_forever": false,
        "vip_expire": "",
    })
}

fn read_auth_cache(inner: &PanInner) -> Value {
    inner
        .state
        .json
        .read_value(&inner.auth_cache_path())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

fn write_auth_cache(inner: &PanInner, data: &Value) {
    let mut clean = data.as_object().cloned().unwrap_or_default();
    clean.remove("cookies");
    if let Err(e) = inner
        .state
        .json
        .write_value(&inner.auth_cache_path(), &Value::Object(clean))
    {
        tracing::warn!(error = %e, "write 115_pan.json failed");
    }
}

pub async fn account_check(inner: &Arc<PanInner>, force: bool) -> Value {
    // 单飞：同一时刻只允许一次上游账号查询，避免多个面板并发刷新时重复请求 115。
    let _fetch_guard = inner.account_fetch_lock.lock().await;
    let cookie = inner.cookie_string().await;
    if cookie.is_empty() {
        return unbound_snapshot();
    }
    if !force {
        let guard = inner.account_cache.lock().await;
        if let Some(hit) = guard.as_ref()
            && hit.cookie == cookie
            && now_f64() - hit.at < 30.0
        {
            return hit.data.clone();
        }
    }
    let client = inner.client_for_cookie(&cookie).await;
    let now = now_secs();
    let prev = read_auth_cache(inner);
    let result = match client {
        Err(e) => {
            let mut auth = prev.clone();
            if let Some(obj) = auth.as_object_mut() {
                obj.insert("last_check".into(), json!(now));
                obj.insert("last_status".into(), json!("invalid"));
                obj.insert("last_message".into(), json!(e));
            }
            write_auth_cache(inner, &auth);
            snapshot_with_status(&auth, "invalid", &e, now)
        }
        Ok(client) => match client.space_info().await {
            Err(e) => {
                let msg = format!("无法连接 115：{}", p115_msg(e));
                let mut auth = prev.clone();
                if let Some(obj) = auth.as_object_mut() {
                    obj.insert("last_check".into(), json!(now));
                    obj.insert("last_status".into(), json!("invalid"));
                    obj.insert("last_message".into(), json!(&msg));
                }
                write_auth_cache(inner, &auth);
                snapshot_with_status(&auth, "invalid", &msg, now)
            }
            Ok(space) => {
                let ui = client.user_info().await.ok();
                let prev_username = str_of(prev.get("username"));
                let username = ui
                    .as_ref()
                    .map(|u| u.username.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(prev_username);
                let avatar = ui.as_ref().map(|u| u.avatar.clone()).unwrap_or_default();
                let vip_active = ui.as_ref().map(|u| u.vip_active).unwrap_or(false);
                let vip_forever = ui.as_ref().map(|u| u.vip_forever).unwrap_or(false);
                let vip_expire = ui
                    .as_ref()
                    .map(|u| u.vip_expire.clone())
                    .unwrap_or_default();
                let bound_at = prev
                    .get("bound_at")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!(now));
                let auth = json!({
                    "username": username,
                    "total": space.total,
                    "used": space.used,
                    "bound_at": bound_at,
                    "last_check": now,
                    "last_status": "ok",
                    "last_message": "",
                    "avatar": avatar,
                    "vip_active": vip_active,
                    "vip_forever": vip_forever,
                    "vip_expire": vip_expire,
                });
                write_auth_cache(inner, &auth);
                json!({
                    "bound": true,
                    "status": "ok",
                    "username": username,
                    "total": space.total,
                    "used": space.used,
                    "bound_at": bound_at,
                    "checked_at": now,
                    "message": "",
                    "avatar": avatar,
                    "vip_active": vip_active,
                    "vip_forever": vip_forever,
                    "vip_expire": vip_expire,
                })
            }
        },
    };
    let mut guard = inner.account_cache.lock().await;
    *guard = Some(AccountCacheEntry {
        at: now_f64(),
        cookie,
        data: result.clone(),
    });
    result
}

fn snapshot_with_status(auth: &Value, status: &str, message: &str, checked_at: i64) -> Value {
    json!({
        "bound": true,
        "status": status,
        "username": str_of(auth.get("username")),
        "total": auth.get("total").cloned().unwrap_or(Value::Null),
        "used": auth.get("used").cloned().unwrap_or(Value::Null),
        "bound_at": auth.get("bound_at").cloned().unwrap_or(Value::Null),
        "checked_at": checked_at,
        "message": message,
        "avatar": if is_truthy(auth.get("avatar")) { auth.get("avatar").cloned().unwrap_or(json!("")) } else { json!("") },
        "vip_active": auth.get("vip_active").and_then(Value::as_bool).unwrap_or(false),
        "vip_forever": auth.get("vip_forever").and_then(Value::as_bool).unwrap_or(false),
        "vip_expire": if is_truthy(auth.get("vip_expire")) { auth.get("vip_expire").cloned().unwrap_or(json!("")) } else { json!("") },
    })
}

pub async fn account(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    raw_json(account_check(&svc.inner, false).await)
}

fn num_or(v: Option<&Value>, default: i64) -> i64 {
    let n = num_i64(v).unwrap_or(0);
    if n == 0 { default } else { n }
}

pub async fn cloud_list(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let q = rexhub_core::serde_util::QueryMap::parse(req.uri().query().unwrap_or(""));
    let stat = match query_i64(&q, "stat", 0, None, None) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let page = match query_i64(&q, "page", 1, Some(1), None) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let page_size = match query_i64(&q, "page_size", 30, Some(1), Some(200)) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let cookie = svc.inner.cookie_string().await;
    if cookie.is_empty() {
        return upstream_resp("尚未绑定 115 网盘，请先在设置页配置 Cookie");
    }
    let key = (cookie.clone(), stat, page, page_size);
    if let Ok(cache) = svc.inner.cloud_cache.lock()
        && let Some((at, data)) = cache.get(&key)
        && at.elapsed().as_secs() < 10
    {
        return raw_json(data.clone());
    }
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let base_url = P115Endpoints::join(client.endpoints().clouddownload.as_str(), "/web/");
    let lq = [
        ("page".to_string(), page.to_string()),
        ("page_size".to_string(), page_size.to_string()),
        ("stat".to_string(), stat.to_string()),
        ("ac".to_string(), "task_lists".to_string()),
    ];
    let cq = [("ac".to_string(), "task_count".to_string())];
    let fetched = tokio::try_join!(
        client.get_json(&base_url, &lq),
        client.get_json(&base_url, &cq)
    );
    let (listing, counts) = match fetched {
        Ok(v) => v,
        Err(e) => return upstream_resp(&format!("读取云下载任务失败：{}", p115_msg(e))),
    };
    if let Err(e) = check_response(&listing, "获取云下载列表失败")
        .and_then(|_| check_response(&counts, "获取云下载计数失败"))
    {
        return upstream_resp(&format!("读取云下载任务失败：{}", p115_msg(e)));
    }
    let mut tasks = Vec::new();
    if let Some(rows) = listing.get("tasks").and_then(Value::as_array) {
        for task in rows {
            let ih = str_of(task.get("info_hash"));
            if ih.is_empty() {
                continue;
            }
            let name = str_of(task.get("name"));
            tasks.push(json!({
                "info_hash": ih,
                "name": if name.is_empty() { "未命名任务" } else { &name },
                "size": num_i64(task.get("size")).unwrap_or(0),
                "add_time": num_i64(task.get("add_time")).unwrap_or(0),
                "status": str_of(task.get("display_status")),
                "status_text": str_of(task.get("status_text")),
                "percent": num_i64(task.get("display_percent")).unwrap_or(0),
                "url": str_of(task.get("url")),
                "actions": task.get("available_actions").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!([])),
            }));
        }
    }
    let result = json!({
        "counts": {
            "total": num_i64(counts.get("total_count")).unwrap_or(0),
            "downloading": num_i64(counts.get("downloading_count")).unwrap_or(0),
            "failed": num_i64(counts.get("failed_count")).unwrap_or(0),
            "finished": num_i64(counts.get("finished_count")).unwrap_or(0),
        },
        "quota": {
            "remaining": num_i64(listing.get("quota")).unwrap_or(0),
            "total": num_i64(listing.get("total")).unwrap_or(0),
        },
        "page": num_or(listing.get("page"), 1),
        "page_count": num_or(listing.get("page_count"), 1),
        "tasks": tasks,
    });
    if let Ok(mut cache) = svc.inner.cloud_cache.lock() {
        if cache.len() >= 64 {
            cache.retain(|_, (at, _)| at.elapsed().as_secs() < 10);
            if cache.len() >= 64 {
                cache.clear();
            }
        }
        cache.insert(key, (Instant::now(), result.clone()));
    }
    raw_json(result)
}

fn parse_int_pid(cid: &str) -> Result<i64, String> {
    let t = cid.trim();
    if t.is_empty() || t == "0" {
        Ok(0)
    } else {
        t.parse::<i64>().map_err(|_| format!("无效目录 cid：{cid}"))
    }
}

async fn cloud_add_inner(
    inner: &Arc<PanInner>,
    urls: &[String],
    cid: &str,
) -> Result<usize, String> {
    let cleaned: Vec<String> = urls
        .iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err("请填写下载链接".to_string());
    }
    let pid_num = parse_int_pid(cid)?;
    let cookie = inner.cookie_string().await;
    if cookie.is_empty() {
        return Err("尚未绑定 115 网盘，请先在设置页配置 Cookie".to_string());
    }
    let client = inner.client_for_cookie(&cookie).await?;
    client
        .cloud_task_add_urls(&cleaned, pid_num)
        .await
        .map_err(|e| format!("添加云下载失败：{}", p115_msg(e)))?;
    if let Ok(mut cache) = inner.cloud_cache.lock() {
        cache.clear();
    }
    Ok(cleaned.len())
}

pub async fn cloud_add_route(
    State(svc): State<PanService>,
    req: axum::extract::Request,
) -> Response {
    let hdrs = req.headers().clone();
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let urls = match string_list_field(&obj, "urls", true, None, None) {
        Ok(v) => v,
        Err(e) => return validation_response(e),
    };
    let cid = match str_field(&obj, &["cid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return one_field_err(e),
    };
    if let Err(r) = require_admin_session(&svc.inner.state, &hdrs).await {
        return r;
    }
    match cloud_add_inner(&svc.inner, &urls, &cid).await {
        Ok(count) => raw_json(json!({"count": count})),
        Err(e) => upstream_resp(&e),
    }
}

pub async fn cloud_retry(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let info_hash = match str_field(&obj, &["info_hash"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    if info_hash.trim().is_empty() {
        return upstream_resp("任务已失效，请刷新后重试");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let url = P115Endpoints::join(&client.endpoints().clouddownload, "/web/");
    let form = [
        ("info_hash".to_string(), info_hash.trim().to_string()),
        ("ac".to_string(), "restart".to_string()),
    ];
    match client.post_form_json(&url, &[], &form, &[]).await {
        Ok(v) => {
            if let Err(e) = check_response(&v, "重试失败") {
                return upstream_resp(&format!("重试失败：{}", p115_msg(e)));
            }
        }
        Err(e) => return upstream_resp(&format!("重试失败：{}", p115_msg(e))),
    }
    if let Ok(mut cache) = svc.inner.cloud_cache.lock() {
        cache.clear();
    }
    raw_json(json!({"ok": true}))
}

pub async fn cloud_delete(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let info_hash = match str_field(&obj, &["info_hash"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    if info_hash.trim().is_empty() {
        return upstream_resp("任务已失效，请刷新后重试");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let url = P115Endpoints::join(&client.endpoints().clouddownload, "/web/");
    let form = [
        ("hash[0]".to_string(), info_hash.trim().to_string()),
        ("ac".to_string(), "task_del".to_string()),
    ];
    match client.post_form_json(&url, &[], &form, &[]).await {
        Ok(v) => {
            if let Err(e) = check_response(&v, "删除失败") {
                return upstream_resp(&format!("删除失败：{}", p115_msg(e)));
            }
        }
        Err(e) => return upstream_resp(&format!("删除失败：{}", p115_msg(e))),
    }
    if let Ok(mut cache) = svc.inner.cloud_cache.lock() {
        cache.clear();
    }
    raw_json(json!({"ok": true}))
}

pub async fn cloud_clear(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mode = match str_field(&obj, &["mode"], Some("done"), false) {
        Ok(v) => v.unwrap_or_else(|| "done".into()),
        Err(e) => return one_field_err(e),
    };
    let key = mode.trim().to_lowercase();
    let (flag, label) = match key.as_str() {
        "done" => (0, "已完成"),
        "all" => (1, "全部"),
        "failed" => (2, "已失败"),
        _ => return upstream_resp("清理类型无效（支持 done / failed / all）"),
    };
    let cookie = svc.inner.cookie_string().await;
    if let Some(bad) = require_cookie_parts(&cookie) {
        return error_resp(StatusCode::CONFLICT, &bad);
    }
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    match client.offline_clear(&key).await {
        Ok(_) => {
            if let Ok(mut cache) = svc.inner.cloud_cache.lock() {
                cache.clear();
            }
            raw_json(public_result_clean(&json!({
                "ok": true,
                "message": format!("已清理{label}任务"),
                "mode": key,
                "flag": flag,
            })))
        }
        Err(e) => {
            let msg = p115_msg(e);
            if msg.contains("Cookie") || msg.contains("登录") {
                error_resp(StatusCode::CONFLICT, &msg)
            } else {
                upstream_resp(&msg)
            }
        }
    }
}

struct SaveShareItem {
    link: String,
    code: String,
    rc: String,
}

pub async fn save_to_drive(
    inner: &Arc<PanInner>,
    links: &[String],
    password: &str,
    cid: &str,
) -> Result<Value, String> {
    let cleaned: Vec<String> = links
        .iter()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err("没有可转存的链接".to_string());
    }
    let mut shares: Vec<SaveShareItem> = Vec::new();
    let mut cloud_links: Vec<String> = Vec::new();
    for link in &cleaned {
        if let Some((code, rc)) = parse_share_link_for_save(link, password) {
            shares.push(SaveShareItem {
                link: link.clone(),
                code,
                rc,
            });
        } else {
            cloud_links.push(link.clone());
        }
    }
    let client = inner.bound_client().await?;
    let mut received = 0usize;
    let mut cloud_added = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for s in &shares {
        let _ = &s.link;
        let ids = match client.share_file_ids(&s.code, &s.rc).await {
            Ok(ids) => ids,
            Err(e) => {
                errors.push(p115_msg(e));
                continue;
            }
        };
        if ids.is_empty() {
            errors.push("分享内容为空或已失效".to_string());
            continue;
        }
        let cid_num = match parse_cid(cid) {
            Ok(c) => c,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        match client.share_save(&s.code, &s.rc, &ids, &cid_num).await {
            Ok(_) => received += 1,
            Err(e) => errors.push(p115_msg(e)),
        }
    }
    if !cloud_links.is_empty() {
        match cloud_add_inner(inner, &cloud_links, cid).await {
            Ok(n) => cloud_added = n,
            Err(e) => errors.push(e),
        }
    }
    if received == 0 && cloud_added == 0 {
        return Err(errors
            .first()
            .cloned()
            .unwrap_or_else(|| "转存失败，请稍后重试".to_string()));
    }
    let mode = if received > 0 && cloud_added > 0 {
        "mixed"
    } else if received > 0 {
        "share"
    } else {
        "cloud"
    };
    Ok(json!({
        "mode": mode,
        "count": received + cloud_added,
        "received": received,
        "cloud": cloud_added,
        "errors": errors,
    }))
}

pub async fn save_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let urls = match string_list_field(&obj, "urls", true, None, None) {
        Ok(v) => v,
        Err(e) => return validation_response(e),
    };
    let password = match str_field(&obj, &["password"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let cid = match str_field(&obj, &["cid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return one_field_err(e),
    };
    match save_to_drive(&svc.inner, &urls, &password, &cid).await {
        Ok(v) => raw_json(v),
        Err(e) => upstream_resp(&e),
    }
}

#[derive(Default)]
struct OfflineBody {
    urls: Vec<String>,
    folder_cid: Option<String>,
    source: Option<String>,
    password: Option<String>,
    region: Option<String>,
    title_hint: Option<String>,
    kind_hint: Option<String>,
    board_fid: Option<String>,
}

fn parse_offline_body(obj: &Map<String, Value>, max_urls: usize) -> Result<OfflineBody, Response> {
    let urls = string_list_field(obj, "urls", false, Some(1), Some(max_urls))
        .map_err(validation_response)?;
    macro_rules! opt_s {
        ($names:expr) => {
            match str_field(obj, $names, None, true) {
                Ok(v) => v,
                Err(e) => return Err(one_field_err(e)),
            }
        };
    }
    Ok(OfflineBody {
        urls,
        folder_cid: opt_s!(&["folder_cid", "folderCid"]),
        source: opt_s!(&["source"]),
        password: opt_s!(&["password"]),
        region: opt_s!(&["region"]),
        title_hint: opt_s!(&["title_hint", "titleHint"]),
        kind_hint: opt_s!(&["kind_hint", "kindHint"]),
        board_fid: opt_s!(&["board_fid", "boardFid"]),
    })
}

pub(crate) fn forum_region_overrides(forum_cfg: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(obj) = forum_cfg
        .get("regionByKey")
        .or_else(|| forum_cfg.get("region_by_key"))
        .and_then(Value::as_object)
    {
        for (k, v) in obj {
            let key = rexhub_text::region::norm_board_key(Some(k));
            let val = v.as_str().unwrap_or("").trim().to_ascii_lowercase();
            if !key.is_empty() && !val.is_empty() {
                out.insert(key, val);
            }
        }
    }
    out
}

fn maker_kind_for_save(body: &OfflineBody, urls: &[String], forum_cfg: &Value) -> Option<String> {
    if normalize_source(body.source.as_deref(), body.region.as_deref()) != "maker" {
        return None;
    }
    let map = forum_region_overrides(forum_cfg);
    classify_maker_kind_with_board_map(
        body.title_hint.as_deref().unwrap_or(""),
        urls,
        body.kind_hint.as_deref(),
        body.region.as_deref(),
        body.board_fid.as_deref(),
        Some(&map),
    )
}

pub async fn offline_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    let hdrs = req.headers().clone();
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let body = match parse_offline_body(&obj, 50) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Err(r) = require_admin_session(&svc.inner.state, &hdrs).await {
        return r;
    }
    let prev = svc.inner.settings_p115().await;
    let cookie = prev
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if cookie.is_empty() {
        return error_resp(
            StatusCode::BAD_REQUEST,
            "尚未配置 115，请先打开「设置」填写 Cookie",
        );
    }
    let urls: Vec<String> = body
        .urls
        .iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty() && is_offline_url(u) && !is_115_share_link(u))
        .collect();
    if urls.is_empty() {
        return error_resp(StatusCode::BAD_REQUEST, "没有可转存的磁力/ED2K 链接");
    }
    let forum_cfg = svc.inner.state.settings.get_dict("forum.sehuatang").await;
    let maker_kind = maker_kind_for_save(&body, &urls, &forum_cfg);
    let (dest_cid, dest_name) = resolve_p115_folder(
        Some(&prev),
        body.source.as_deref(),
        body.region.as_deref(),
        maker_kind.as_deref(),
        body.folder_cid.as_deref(),
    );
    let password = body.password.as_deref().unwrap_or("").trim().to_string();
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => {
            return public_envelope_response(
                &json!({"ok": false, "added": 0, "failed": [], "infoHashes": []}),
                &format!("转存异常：{e}"),
                400,
                json!({}),
            );
        }
    };
    let before_ids = if !password.is_empty() {
        folder_item_ids(&client, &dest_cid).await
    } else {
        None
    };
    let mut result = client.offline_add_tasks(&urls, &dest_cid).await;
    let mut info_hashes: Vec<String> = Vec::new();
    if let Some(arr) = result.get("infoHashes").and_then(Value::as_array) {
        for h in arr {
            let s = str_of(Some(h)).to_lowercase();
            if !s.is_empty() && !info_hashes.contains(&s) {
                info_hashes.push(s);
            }
        }
    }
    for h in hashes_from_offline_urls(&urls) {
        if !info_hashes.contains(&h) {
            info_hashes.push(h);
        }
    }
    result["infoHashes"] = json!(info_hashes);

    let mut rename_scheduled = false;
    if !password.is_empty()
        && let Some(before) = before_ids
        && result.get("ok").and_then(Value::as_bool) == Some(true)
    {
        let hashes: Vec<String> = result["infoHashes"]
            .as_array()
            .map(|a| a.iter().map(|v| str_of(Some(v))).collect())
            .unwrap_or_default();
        schedule_deferred_rename(
            Arc::clone(&svc.inner),
            cookie,
            dest_cid.clone(),
            password,
            hashes,
            body.title_hint.clone().unwrap_or_default(),
            before,
        );
        rename_scheduled = true;
    }

    let base_msg = str_of(result.get("message"));
    let dest_label = if dest_name.is_empty() {
        "指定目录"
    } else {
        &dest_name
    };
    let mut message = format!("{base_msg} · 直存「{dest_label}」");
    if rename_scheduled {
        message.push_str(" · 完成后自动给压缩包标注密码");
    }
    let status = if result.get("ok").and_then(Value::as_bool) == Some(true) {
        200
    } else {
        400
    };
    public_envelope_response(
        &result,
        &message,
        status,
        json!({
            "destCid": dest_cid,
            "destName": dest_name,
            "renameScheduled": rename_scheduled,
            "makerKind": maker_kind,
        }),
    )
}

pub async fn share_route(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    let hdrs = req.headers().clone();
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let body = match parse_offline_body(&obj, 20) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Err(r) = require_admin_session(&svc.inner.state, &hdrs).await {
        return r;
    }
    let prev = svc.inner.settings_p115().await;
    let cookie = prev
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if cookie.is_empty() {
        return error_resp(
            StatusCode::BAD_REQUEST,
            "尚未配置 115，请先打开「设置」填写 Cookie",
        );
    }
    let urls: Vec<String> = body
        .urls
        .iter()
        .map(|u| u.trim().to_string())
        .filter(|u| is_115_share_link(u))
        .collect();
    if urls.is_empty() {
        return error_resp(StatusCode::BAD_REQUEST, "没有可转存的 115 分享链接");
    }
    let forum_cfg = svc.inner.state.settings.get_dict("forum.sehuatang").await;
    let maker_kind = maker_kind_for_save(&body, &urls, &forum_cfg);
    let (dest_cid, dest_name) = resolve_p115_folder(
        Some(&prev),
        body.source.as_deref(),
        body.region.as_deref(),
        maker_kind.as_deref(),
        body.folder_cid.as_deref(),
    );
    let password = body.password.as_deref().unwrap_or("").trim().to_string();
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => {
            return public_envelope_response(
                &json!({"ok": false}),
                &format!("转存异常：{e}"),
                400,
                json!({}),
            );
        }
    };
    let result = receive_115_shares(&client, &urls, &dest_cid, &password).await;
    let base_msg = str_of(result.get("message"));
    let dest_label = if dest_name.is_empty() {
        "指定目录"
    } else {
        &dest_name
    };
    let message = format!("{base_msg} · 直存「{dest_label}」");
    let status = if result.get("ok").and_then(Value::as_bool) == Some(true) {
        200
    } else {
        400
    };
    public_envelope_response(
        &result,
        &message,
        status,
        json!({
            "destCid": dest_cid,
            "destName": dest_name,
            "makerKind": maker_kind,
        }),
    )
}

async fn list_all_share_ids(
    client: &P115Client,
    code: &str,
    rc: &str,
) -> Result<Vec<String>, String> {
    // 复用统一实现：每页间隔 share_page_interval（默认 200ms）、最多 50 页、按 id 去重。
    let ids = client.share_file_ids(code, rc).await.map_err(p115_msg)?;
    if ids.is_empty() {
        return Err("分享内容为空或无法读取文件列表".to_string());
    }
    Ok(ids)
}

async fn folder_snapshot(
    client: &P115Client,
    cid: &str,
) -> Option<HashMap<String, (String, bool)>> {
    let mut out = HashMap::new();
    let mut offset = 0u64;
    for _ in 0..20 {
        let data = client.list_files(cid, offset, 200).await.ok()?;
        let count = data.items.len();
        for item in data.items {
            if !item.id.is_empty() {
                out.insert(item.id, (item.name, item.is_dir));
            }
        }
        if count < 200 {
            break;
        }
        offset += 200;
    }
    Some(out)
}

async fn folder_item_ids(client: &P115Client, cid: &str) -> Option<HashSet<String>> {
    Some(folder_snapshot(client, cid).await?.into_keys().collect())
}

async fn list_all_public_items(
    client: &P115Client,
    cid: &str,
) -> Option<Vec<(String, String, bool)>> {
    let mut rows = Vec::new();
    let mut offset = 0u64;
    for _ in 0..20 {
        let data = client.list_files(cid, offset, 200).await.ok()?;
        let count = data.items.len();
        for item in data.items {
            if !item.id.is_empty() {
                rows.push((item.id, item.name, item.is_dir));
            }
        }
        if count < 200 {
            break;
        }
        offset += 200;
    }
    Some(rows)
}

async fn rename_items_raw(
    client: &P115Client,
    pairs: &[(String, String)],
) -> Result<usize, String> {
    if pairs.is_empty() {
        return Err("没有要重命名的项目".to_string());
    }
    client.batch_rename(pairs).await.map_err(p115_msg)?;
    Ok(pairs.len())
}

async fn tag_received_items(
    client: &P115Client,
    cid: &str,
    before: Option<&HashMap<String, (String, bool)>>,
    password: &str,
) -> usize {
    if password.trim().is_empty() {
        return 0;
    }
    let Some(before) = before else { return 0 };
    let Some(after) = folder_snapshot(client, cid).await else {
        return 0;
    };
    let mut pairs = Vec::new();
    for (fid, (name, is_dir)) in &after {
        if before.contains_key(fid) || name.is_empty() || has_password_tag(name) {
            continue;
        }
        let new_name = tagged_received_name(name, *is_dir, password);
        if !new_name.is_empty() && new_name != *name {
            pairs.push((fid.clone(), new_name));
        }
    }
    if pairs.is_empty() {
        return 0;
    }
    rename_items_raw(client, &pairs).await.unwrap_or(0)
}

fn has_password_tag(name: &str) -> bool {
    // password_labelled_name refuses already-tagged names, so use regex-equivalent check via tagged output comparison helper
    static TAG_CHECK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?:【\s*(?:解压)?密码\s*[:：]\s*[^】]*】|\[\s*密码\s*[:：]?\s*[^\]]*\])",
        )
        .unwrap()
    });
    TAG_CHECK.is_match(name)
}

async fn receive_115_shares(
    client: &P115Client,
    urls: &[String],
    folder_cid: &str,
    fallback_password: &str,
) -> Value {
    if client.cookie_string().is_empty() {
        return json!({"ok": false, "message": "Cookie 为空", "received": 0, "failed": []});
    }
    let mut failed = Vec::new();
    let mut received = 0usize;
    let mut tagged = 0usize;
    let mut seen = HashSet::new();
    for raw in urls {
        let Some(share) = parse_share_url_115(raw, fallback_password) else {
            failed.push(json!({"url": raw, "message": "不是有效的 115 分享链接"}));
            continue;
        };
        let key = format!("{}/{}", share.host, share.share_code).to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let ids = match list_all_share_ids(client, &share.share_code, &share.receive_code).await {
            Ok(ids) => ids,
            Err(e) => {
                failed.push(json!({"url": share.url, "message": e}));
                continue;
            }
        };
        let before = if !fallback_password.is_empty() {
            folder_snapshot(client, folder_cid).await
        } else {
            None
        };
        match client
            .share_save(&share.share_code, &share.receive_code, &ids, folder_cid)
            .await
        {
            Ok(_) => {
                received += 1;
                if !fallback_password.is_empty() {
                    tagged +=
                        tag_received_items(client, folder_cid, before.as_ref(), fallback_password)
                            .await;
                }
            }
            Err(e) => {
                failed.push(json!({"url": share.url, "message": p115_msg(e)}));
            }
        }
    }
    let tag_note = if tagged > 0 {
        format!("，{tagged} 个压缩包/文件夹已标注解压密码")
    } else {
        String::new()
    };
    if received > 0 && failed.is_empty() {
        json!({
            "ok": true,
            "message": format!("已转存 {received} 个 115 分享到网盘{tag_note}"),
            "received": received,
            "tagged": tagged,
            "failed": failed,
        })
    } else if received > 0 {
        json!({
            "ok": true,
            "message": format!("转存完成：成功 {received} · 失败 {}{}", failed.len(), tag_note),
            "received": received,
            "tagged": tagged,
            "failed": failed,
        })
    } else {
        let msg = failed
            .first()
            .map(|f| str_of(f.get("message")))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "分享转存失败".into());
        json!({"ok": false, "message": msg, "received": 0, "tagged": 0, "failed": failed})
    }
}

fn offline_status_int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 与 Python `app/p115/polling.py::is_task_done` 同义：status==2（含字符串 "2"）
/// 或 percentDone/percent_done >= 100 视为完成。
pub(crate) fn is_task_done(t: &Value) -> bool {
    if !t.is_object() {
        return false;
    }
    let status = offline_status_int(t.get("status")).unwrap_or(-99);
    if status == 2 || t.get("status").and_then(Value::as_str) == Some("2") {
        return true;
    }
    for key in ["percentDone", "percent_done"] {
        let pct = match t.get(key) {
            None | Some(Value::Null) => 0.0,
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
            Some(Value::Bool(b)) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            _ => continue,
        };
        if pct >= 100.0 {
            return true;
        }
    }
    false
}

/// 与 Python `app/p115/polling.py::is_task_failed` 同义：`int(status or 0) < 0`。
/// status 缺失/非数字时按 0 处理，不能当成失败提前结束轮询。
pub(crate) fn is_task_failed(t: &Value) -> bool {
    if !t.is_object() {
        return false;
    }
    offline_status_int(t.get("status")).unwrap_or(0) < 0
}

fn schedule_deferred_rename(
    inner: Arc<PanInner>,
    cookie: String,
    folder_cid: String,
    password: String,
    hashes: Vec<String>,
    _title_hint: String,
    before_ids: HashSet<String>,
) {
    tokio::spawn(async move {
        run_poll_then_rename(&inner, cookie, folder_cid, password, hashes, before_ids).await;
    });
}

async fn run_poll_then_rename(
    inner: &Arc<PanInner>,
    cookie: String,
    folder_cid: String,
    password: String,
    hashes: Vec<String>,
    before_ids: HashSet<String>,
) {
    let Ok(client) = inner.client_for_cookie(&cookie).await else {
        return;
    };
    let mut pending: HashSet<String> = hashes.into_iter().map(|h| h.to_lowercase()).collect();
    let started = Instant::now();
    let budget =
        Duration::from_secs_f64((90.0 + 60.0 * pending.len().max(1) as f64).clamp(120.0, 900.0));
    let cancel = CancellationToken::new();
    while !pending.is_empty() && started.elapsed() < budget {
        if let Ok(tasks) = list_offline_tasks_pages(&client).await {
            for t in tasks {
                let h = str_of(t.get("info_hash"));
                let h = if h.is_empty() {
                    str_of(t.get("infoHash"))
                } else {
                    h
                }
                .to_lowercase();
                if !pending.contains(&h) {
                    continue;
                }
                if is_task_done(&t) || is_task_failed(&t) {
                    pending.remove(&h);
                }
            }
        }
        if pending.is_empty() {
            break;
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(inner.opts.rename_poll_interval) => {}
        }
    }
    if !pending.is_empty() {
        return;
    }
    tokio::time::sleep(inner.opts.rename_settle_delay).await;
    let rows = list_all_public_items(&client, &folder_cid)
        .await
        .unwrap_or_default();
    let mut pairs = Vec::new();
    let mut scanned_dirs = 0usize;
    for (id, name, is_dir) in rows {
        if id.is_empty() || before_ids.contains(&id) {
            continue;
        }
        if is_dir {
            if scanned_dirs >= 20 {
                continue;
            }
            scanned_dirs += 1;
            let inner_rows = list_all_public_items(&client, &id)
                .await
                .unwrap_or_default();
            for (sub_id, sub_name, sub_is_dir) in inner_rows {
                if sub_is_dir || sub_id.is_empty() {
                    continue;
                }
                let nn = password_labelled_name(&sub_name, &password);
                if !nn.is_empty() {
                    pairs.push((sub_id, nn));
                }
            }
            continue;
        }
        let nn = password_labelled_name(&name, &password);
        if !nn.is_empty() {
            pairs.push((id, nn));
        }
    }
    if !pairs.is_empty() {
        let _ = rename_items_raw(&client, &pairs).await;
    }
}

pub(crate) async fn list_offline_tasks_pages(client: &P115Client) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=8u64 {
        let data = client.offline_list(page, 0).await.map_err(p115_msg)?;
        let batch: Vec<Value> = data
            .get("tasks")
            .and_then(Value::as_array)
            .or_else(|| {
                data.get("data")
                    .and_then(|d| d.get("tasks"))
                    .and_then(Value::as_array)
            })
            .or_else(|| data.get("list").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        if batch.is_empty() {
            break;
        }
        for t in &batch {
            let h = str_of(t.get("info_hash"));
            let key = if h.is_empty() {
                format!("{t}")
            } else {
                h.to_lowercase()
            };
            if seen.insert(key) {
                out.push(t.clone());
            }
        }
        if num_i64(data.get("page_count")).is_some_and(|pc| page >= pc as u64) || batch.len() < 30 {
            break;
        }
    }
    Ok(out)
}

pub async fn list_dir(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let q = rexhub_core::serde_util::QueryMap::parse(req.uri().query().unwrap_or(""));
    let cid_arg = q.get("cid").unwrap_or("0").to_string();
    let offset = match query_i64(&q, "offset", 0, Some(0), None) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let limit = match query_i64(&q, "limit", 200, Some(1), Some(1150)) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    match client
        .list_files(&cid_arg, offset as u64, limit as u64)
        .await
    {
        Ok(data) => {
            let items: Vec<Value> = data
                .items
                .into_iter()
                .filter(|i| !i.name.is_empty())
                .map(|i| {
                    json!({
                        "id": i.id,
                        "name": i.name,
                        "is_dir": i.is_dir,
                        "size": i.size,
                        "pickcode": i.pickcode,
                        "sha1": i.sha1,
                        "updated_at": i.updated_at,
                    })
                })
                .collect();
            raw_json(json!({
                "cid": if cid_arg.is_empty() { "0".to_string() } else { cid_arg },
                "offset": offset,
                "total": data.total,
                "items": items,
            }))
        }
        Err(e) => {
            if matches!(e.errno(), Some(99 | 911)) || e.is_auth_error() {
                upstream_resp("115 登录已过期，请重新绑定")
            } else if e.errno().is_none() {
                // Python pan115.list_files 对传输层异常统一包 `无法连接 115：...`
                upstream_resp(&format!("无法连接 115：{}", p115_msg(e)))
            } else {
                upstream_resp(&p115_msg(e))
            }
        }
    }
}

pub async fn folder_create(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let cid = match str_field(&obj, &["cid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return one_field_err(e),
    };
    let name_in = match str_field(&obj, &["name"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let folder = name_in.trim();
    if folder.is_empty() {
        return upstream_resp("请输入文件夹名称");
    }
    if folder.chars().count() > 255 {
        return upstream_resp("文件夹名称不能超过 255 个字符");
    }
    if folder.contains('<') || folder.contains('>') || folder.contains('"') {
        return upstream_resp("文件夹名称不能包含 < > \" 字符");
    }
    if parse_int_pid(&cid).is_err() {
        return upstream_resp("网盘目录无效");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    match client.mkdir(&cid, folder).await {
        Ok(resp) => {
            let new_cid = resp
                .get("data")
                .filter(|d| d.is_object())
                .map(|d| {
                    let a = str_of(d.get("cid"));
                    if a.is_empty() {
                        str_of(d.get("file_id"))
                    } else {
                        a
                    }
                })
                .unwrap_or_default();
            raw_json(json!({"ok": true, "cid": new_cid}))
        }
        Err(e) => upstream_resp(&format!("新建文件夹失败：{}", p115_msg(e))),
    }
}

pub async fn delete_items(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let ids = match string_list_field(&obj, "ids", true, None, None) {
        Ok(v) => v,
        Err(e) => return validation_response(e),
    };
    let file_ids: Vec<String> = ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if file_ids.is_empty() {
        return upstream_resp("请先选择要删除的项目");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    match client.delete_files(&file_ids).await {
        Ok(_) => raw_json(json!({"ok": true, "count": file_ids.len()})),
        Err(e) => upstream_resp(&format!("删除失败：{}", p115_msg(e))),
    }
}

pub async fn rename_item(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let id = match str_field(&obj, &["id"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let name = match str_field(&obj, &["name"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let file_id = id.trim().to_string();
    let new_name = name.trim().to_string();
    if file_id.is_empty() {
        return upstream_resp("缺少要重命名的项目");
    }
    if new_name.is_empty() {
        return upstream_resp("名称不能为空");
    }
    if new_name.contains('/') || new_name.contains('\\') {
        return upstream_resp("名称不能包含斜杠");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    match client.rename(&file_id, &new_name).await {
        Ok(_) => raw_json(json!({"ok": true, "id": file_id, "name": new_name})),
        Err(e) => upstream_resp(&format!("重命名失败：{}", p115_msg(e))),
    }
}

pub async fn rename_batch(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let items = match obj.get("items") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => {
            return one_field_err(FieldError::new(
                vec!["body".into(), "items".into()],
                "list_type",
                "Input should be a valid list",
            ));
        }
    };
    let mut pairs = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let empty = Map::new();
        let m = item.as_object().unwrap_or(&empty);
        let fid = match str_field(m, &["id"], Some(""), false) {
            Ok(v) => v.unwrap_or_default(),
            Err(mut e) => {
                e.loc = vec!["body".into(), "items".into(), i.to_string(), "id".into()];
                return one_field_err(e);
            }
        };
        let name = match str_field(m, &["name"], Some(""), false) {
            Ok(v) => v.unwrap_or_default(),
            Err(mut e) => {
                e.loc = vec!["body".into(), "items".into(), i.to_string(), "name".into()];
                return one_field_err(e);
            }
        };
        let f = fid.trim();
        let n = name.trim();
        if f.is_empty() || n.is_empty() {
            continue;
        }
        if n.contains('/') || n.contains('\\') {
            return upstream_resp("名称不能包含斜杠");
        }
        pairs.push((f.to_string(), n.to_string()));
    }
    if pairs.is_empty() {
        return upstream_resp("没有要重命名的项目");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    match client.batch_rename(&pairs).await {
        Ok(_) => raw_json(json!({"ok": true, "count": pairs.len()})),
        Err(e) => upstream_resp(&format!("重命名失败：{}", p115_msg(e))),
    }
}

async fn transfer_route(svc: PanService, req: axum::extract::Request, is_move: bool) -> Response {
    if let Err(r) = require_admin_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let action = if is_move { "移动" } else { "复制" };
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let ids = match string_list_field(&obj, "ids", true, None, None) {
        Ok(v) => v,
        Err(e) => return validation_response(e),
    };
    let cid = match str_field(&obj, &["cid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return one_field_err(e),
    };
    let file_ids: Vec<String> = ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if file_ids.is_empty() {
        return upstream_resp(&format!("请先选择要{action}的项目"));
    }
    let pid_num = match parse_int_pid(&cid) {
        Ok(n) => n,
        Err(_) => return upstream_resp("网盘目录无效"),
    };
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let res = if is_move {
        client.move_files(&file_ids, &pid_num.to_string()).await
    } else {
        client.copy_files(&file_ids, &pid_num.to_string()).await
    };
    match res {
        Ok(_) => raw_json(json!({"ok": true, "count": file_ids.len()})),
        Err(e) => upstream_resp(&format!("{action}失败：{}", p115_msg(e))),
    }
}

pub async fn move_items(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    transfer_route(svc, req, true).await
}

pub async fn copy_items(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    transfer_route(svc, req, false).await
}

fn progress_owner(user: &rexhub_core::auth::AuthUser) -> String {
    if user.id != 0 {
        user.id.to_string()
    } else {
        user.username.clone()
    }
}

fn read_progress_items(inner: &PanInner) -> Map<String, Value> {
    inner
        .state
        .json
        .read_value(&inner.progress_path())
        .and_then(|v| v.get("items").and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

fn write_progress_items(inner: &PanInner, items: &Map<String, Value>) -> std::io::Result<()> {
    PanInner::ensure_parent(&inner.progress_path())?;
    inner
        .state
        .json
        .write_value(&inner.progress_path(), &json!({"items": items}))
}

fn entry_from_raw(key: &str, raw: &Value) -> Option<(String, Value, f64)> {
    let obj = raw.as_object()?;
    let pos = obj.get("position").and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    })?;
    let dur = obj.get("duration").and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    })?;
    let updated = obj
        .get("updated_at")
        .and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            _ => None,
        })
        .unwrap_or(0.0);
    if !pos.is_finite() || !dur.is_finite() || !updated.is_finite() {
        return None;
    }
    if dur <= 0.0 || pos < 5.0 || pos >= dur - 3.0 {
        return None;
    }
    Some((
        key.to_string(),
        json!({"pickcode": key, "position": pos, "duration": dur, "updated_at": updated}),
        updated,
    ))
}

pub async fn progress_get(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    let user = match require_session(&svc.inner.state, req.headers()).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let owner = progress_owner(&user);
    let _guard = svc
        .inner
        .progress_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let items = read_progress_items(&svc.inner);
    let mut entries: Vec<(f64, Value)> = Vec::new();
    for (k, raw) in &items {
        let (code, include) = if let Some((prefix, code)) = k.split_once(':') {
            (code.to_string(), prefix == owner)
        } else {
            (k.clone(), user.is_admin)
        };
        if !include {
            continue;
        }
        if let Some((_, entry, ts)) = entry_from_raw(&code, raw) {
            entries.push((ts, entry));
        }
    }
    entries.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let arr: Vec<Value> = entries.into_iter().map(|(_, v)| v).collect();
    raw_json(json!({"items": arr}))
}

pub async fn progress_put(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    let user = match require_session(&svc.inner.state, req.headers()).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let pickcode = match str_field(&obj, &["pickcode"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return one_field_err(e),
    };
    let position = match float_field(&obj, "position", 0.0) {
        Ok(v) => v,
        Err(e) => return one_field_err(e),
    };
    let duration = match float_field(&obj, "duration", 0.0) {
        Ok(v) => v,
        Err(e) => return one_field_err(e),
    };
    let code = pickcode.trim();
    if code.is_empty() {
        return error_resp(StatusCode::BAD_REQUEST, "缺少 pickcode");
    }
    if !position.is_finite() {
        return raw_json(json!({"item": Value::Null}));
    }
    let owner = progress_owner(&user);
    let key = format!("{owner}:{code}");
    let finished =
        position < 5.0 || (duration.is_finite() && duration > 0.0 && position >= duration - 3.0);
    let now = now_f64();
    let item = {
        let _guard = svc
            .inner
            .progress_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut items = read_progress_items(&svc.inner);
        if finished {
            if items.remove(&key).is_some() && write_progress_items(&svc.inner, &items).is_err() {
                return error_resp(StatusCode::INTERNAL_SERVER_ERROR, "进度保存失败");
            }
            Value::Null
        } else if !duration.is_finite() || duration <= 0.0 {
            Value::Null
        } else {
            items.insert(
                key,
                json!({"position": position, "duration": duration, "updated_at": now}),
            );
            if items.len() > 2000 {
                let mut keyed: Vec<(String, f64)> = items
                    .iter()
                    .map(|(k, v)| {
                        let ts = v.get("updated_at").and_then(Value::as_f64).unwrap_or(0.0);
                        (k.clone(), ts)
                    })
                    .collect();
                keyed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                keyed.truncate(2000);
                let keep: HashSet<String> = keyed.into_iter().map(|(k, _)| k).collect();
                items.retain(|k, _| keep.contains(k));
            }
            if write_progress_items(&svc.inner, &items).is_err() {
                return error_resp(StatusCode::INTERNAL_SERVER_ERROR, "进度保存失败");
            }
            json!({"pickcode": code, "position": position, "duration": duration, "updated_at": now})
        }
    };
    raw_json(json!({"item": item}))
}

fn expires_in_of(url_str: &str) -> i64 {
    Url::parse(url_str)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "t")
                .and_then(|(_, v)| v.parse::<i64>().ok())
        })
        .map(|exp| (exp - Utc::now().timestamp()).max(0))
        .unwrap_or(0)
}

pub async fn play(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let q = rexhub_core::serde_util::QueryMap::parse(req.uri().query().unwrap_or(""));
    let pickcode = match required_query_str(&q, "pickcode") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if pickcode.trim().is_empty() {
        return error_resp(StatusCode::BAD_REQUEST, "缺少 pickcode");
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let ua = client.ios_user_agent().await;
    match client.play_url(&pickcode, Some(&ua)).await {
        Ok(d) if d.url.starts_with("http") => {
            let mut headers: BTreeMap<String, String> = d.headers.into_iter().collect();
            if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
                headers.insert("User-Agent".into(), ua.clone());
            }
            raw_json(json!({"url": d.url, "headers": headers, "expires_in": expires_in_of(&d.url)}))
        }
        Ok(_) => upstream_resp("获取播放直链失败，请重试"),
        Err(e) => upstream_resp(&format!("获取播放直链失败：{}", p115_msg(e))),
    }
}

async fn pic_url(client: &P115Client, sha1: &str) -> Result<String, String> {
    client.get_pic_url(sha1).await.map_err(p115_msg)
}

pub async fn thumb(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_session(&svc.inner.state, req.headers()).await {
        return r;
    }
    let q = rexhub_core::serde_util::QueryMap::parse(req.uri().query().unwrap_or(""));
    let sha1 = q.get("sha1").unwrap_or("").trim().to_string();
    if sha1.is_empty() {
        return error_resp(StatusCode::BAD_REQUEST, "缺少 sha1");
    }
    if sha1.len() > 64 {
        return upstream_resp("缺少缩略图标识");
    }
    if let Ok(mut cache) = svc.inner.thumbs.lock()
        && let Some((bytes, ct)) = cache.get(&sha1)
    {
        return thumb_response(bytes, &ct);
    }
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let link = match pic_url(&client, &sha1).await {
        Ok(l) if l.starts_with("http") => l,
        Ok(_) => return upstream_resp("获取缩略图地址失败"),
        Err(e) => return upstream_resp(&format!("获取缩略图失败：{e}")),
    };
    let mut headers = HeaderMap::new();
    let ua = client.ios_user_agent().await;
    if let Ok(v) = HeaderValue::from_str(&ua) {
        headers.insert(header::USER_AGENT, v);
    }
    headers.insert(
        header::REFERER,
        HeaderValue::from_static("https://115.com/"),
    );
    headers.insert(
        header::ACCEPT,
        HeaderValue::from_static("image/avif,image/webp,image/png,image/jpeg,*/*"),
    );
    if let Ok(v) = HeaderValue::from_str(&client.cookie_string()) {
        headers.insert(header::COOKIE, v);
    }
    let http = svc.inner.download_http_client(20).await;
    let resp = match http.get(&link).headers(headers).send().await {
        Ok(r) => r,
        Err(e) => {
            return upstream_resp(&format!(
                "获取缩略图失败：{}",
                rexhub_core::error::sanitize_reqwest_error(&e)
            ));
        }
    };
    if !resp.status().is_success() {
        return upstream_resp(&format!("获取缩略图失败：HTTP {}", resp.status().as_u16()));
    }
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    const MAX_THUMB: usize = 8 * 1024 * 1024;
    let mut stream = resp.bytes_stream();
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(c) => {
                if data.len() + c.len() > MAX_THUMB {
                    return upstream_resp("缩略图体积过大");
                }
                data.extend_from_slice(&c);
            }
            Err(e) => {
                return upstream_resp(&format!(
                    "获取缩略图失败：{}",
                    rexhub_core::error::sanitize_reqwest_error(&e)
                ));
            }
        }
    }
    if !content_type.starts_with("image/") {
        return upstream_resp("115 未返回图片数据");
    }
    if let Ok(mut cache) = svc.inner.thumbs.lock() {
        cache.insert(sha1, (data.clone(), content_type.clone()));
    }
    thumb_response(data, &content_type)
}

fn thumb_response(bytes: Vec<u8>, content_type: &str) -> Response {
    let mut resp = Response::new(Body::from(bytes));
    if let Ok(v) = HeaderValue::from_str(content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    resp
}

pub async fn upload(
    State(svc): State<PanService>,
    headers: HeaderMap,
    multipart: Result<Multipart, MultipartRejection>,
) -> Response {
    let mut multipart = match multipart {
        Ok(m) => m,
        Err(_) => {
            // Python FastAPI 在调用 handler 内 `_require_admin` 前先校验 multipart `file` 是否存在
            return rexhub_core::response::validation_error_response(
                "缺少必填参数：file",
                vec![json!({
                    "loc": ["body", "file"],
                    "type": "missing",
                    "msg": "Field required",
                })],
            );
        }
    };
    if let Err(r) = require_admin_session(&svc.inner.state, &headers).await {
        return r;
    }
    let mut cid = "0".to_string();
    let mut tmp_path: Option<tempfile::NamedTempFile> = None;
    let mut filename = "未命名文件".to_string();
    let mut file_seen = false;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return error_resp(StatusCode::BAD_REQUEST, &format!("读取上传内容失败：{e}"));
            }
        };
        let name = field.name().unwrap_or("").to_string();
        if name == "cid" {
            match field.text().await {
                Ok(t) => cid = t,
                Err(e) => {
                    return error_resp(StatusCode::BAD_REQUEST, &format!("读取 cid 失败：{e}"));
                }
            }
            continue;
        }
        if name != "file" {
            continue;
        }
        file_seen = true;
        let raw_name = field.file_name().unwrap_or("").trim().to_string();
        let base = raw_name.rsplit('/').next().unwrap_or("").trim();
        filename = if base.is_empty() {
            "未命名文件".into()
        } else {
            base.to_string()
        };

        let free = fs2::available_space(std::env::temp_dir()).unwrap_or(0);
        if free < svc.inner.opts.upload_min_free_bytes {
            return error_resp(
                StatusCode::from_u16(507).unwrap_or(StatusCode::INSUFFICIENT_STORAGE),
                "服务端临时空间不足，暂时无法上传",
            );
        }
        let mut tmp = match tempfile::Builder::new()
            .suffix(".upload")
            .tempfile_in(std::env::temp_dir())
        {
            Ok(t) => t,
            Err(e) => return upstream_resp(&format!("创建临时文件失败：{e}")),
        };
        let mut written = 0u64;
        let mut field = field;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    written = written.saturating_add(chunk.len() as u64);
                    if written > svc.inner.opts.upload_max_bytes {
                        let gb = svc.inner.opts.upload_max_bytes / (1u64 << 30);
                        drop(tmp);
                        return error_resp(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            &format!("文件超过 {gb}GB 上限"),
                        );
                    }
                    if let Err(e) = tmp.write_all(&chunk) {
                        drop(tmp);
                        return upstream_resp(&format!("写入临时文件失败：{e}"));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    drop(tmp);
                    return error_resp(StatusCode::BAD_REQUEST, &format!("读取上传文件失败：{e}"));
                }
            }
        }
        tmp_path = Some(tmp);
    }
    if !file_seen {
        return crate::validate::validation_response(vec![FieldError::new(
            vec!["body".into(), "file".into()],
            "missing",
            "Field required",
        )]);
    }
    let Some(tmp) = tmp_path else {
        return error_resp(StatusCode::BAD_REQUEST, "缺少上传文件");
    };
    let cid_num = match parse_int_pid(&cid) {
        Ok(n) => n,
        Err(_) => return upstream_resp("网盘目录无效"),
    };
    let client = match svc.inner.bound_client().await {
        Ok(c) => c,
        Err(e) => return upstream_resp(&e),
    };
    let opts = UploadOptions::default();
    match client
        .upload_file(tmp.path(), &cid_num.to_string(), Some(&filename), opts)
        .await
    {
        Ok(res) if res.ok => raw_json(json!({"ok": true})),
        Ok(_) => upstream_resp("上传失败：115 返回失败状态"),
        Err(e) => upstream_resp(&format!("上传失败：{}", p115_msg(e))),
    }
}

#[cfg(test)]
mod thumb_cache_tests {
    use super::ThumbCache;

    #[test]
    fn byte_budget_and_count_eviction_and_item_cap() {
        let mut cache = ThumbCache::new();
        cache.insert_with_limits("a".into(), (vec![1u8; 60], "image/png".into()), 100, 50, 10);
        assert_eq!(
            cache.map.len(),
            0,
            "over-sized entries above item cap are skipped"
        );

        cache.insert_with_limits(
            "a".into(),
            (vec![1u8; 60], "image/png".into()),
            100,
            100,
            10,
        );
        cache.insert_with_limits(
            "b".into(),
            (vec![2u8; 60], "image/png".into()),
            100,
            100,
            10,
        );
        assert_eq!(cache.bytes, 120 - 60);
        assert!(
            cache.get("a").is_none(),
            "oldest entry evicted by byte budget"
        );
        assert!(cache.get("b").is_some());

        cache.insert_with_limits("b".into(), (vec![3u8; 40], "image/png".into()), 200, 100, 2);
        cache.insert_with_limits("c".into(), (vec![4u8; 40], "image/png".into()), 200, 100, 2);
        assert_eq!(cache.map.len(), 2);
        assert_eq!(cache.bytes, 80);
    }
}

#[cfg(test)]
mod maker_kind_tests {
    #[test]
    fn maker_save_uses_region_by_key_board_overrides() {
        let make = |src: &str, fid: &str| {
            let v = serde_json::json!({
                "urls": ["magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"],
                "source": src, "titleHint": "MDL-001", "boardFid": fid
            });
            super::parse_offline_body(v.as_object().unwrap(), 50)
                .unwrap_or_else(|_| panic!("valid body expected"))
        };
        let forum_cfg = serde_json::json!({"regionByKey": {"95": "japan", "2": "china"}});
        let b1 = make("maker", "2");
        assert_eq!(
            super::maker_kind_for_save(&b1, &b1.urls, &forum_cfg).as_deref(),
            Some("china")
        );
        let b2 = make("maker", "95:716");
        assert_eq!(
            super::maker_kind_for_save(&b2, &b2.urls, &forum_cfg).as_deref(),
            Some("japan_censored")
        );
        let non_maker = make("search", "2");
        assert_eq!(
            super::maker_kind_for_save(&non_maker, &non_maker.urls, &forum_cfg),
            None
        );
    }
}
