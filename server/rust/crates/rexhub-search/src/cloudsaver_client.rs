use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};

use rexhub_core::CoreState;
use rexhub_core::error::sanitize_reqwest_error;
use rexhub_core::http::HttpClientOptions;

use crate::common::{py_str_or_empty, py_truthy, read_service_common};

pub const CLOUDSAVER_KEY: &str = "cloudsaver";
pub const DEFAULT_TIMEOUT_S: f64 = 60.0;

const POOL_ROUNDS: usize = 20;
const POOL_MAX: usize = 32;
const POOL_TTL_S: u64 = 120;

struct PoolState {
    born: Instant,
    items: Vec<Value>,
    ids: HashSet<String>,
    /// Insertion-ordered cursor map (mirrors Python dict order on cursor rounds).
    cursors: Vec<(String, String)>,
    seeded: bool,
}

fn cursor_upsert(cursors: &mut Vec<(String, String)>, cid: String, cursor: String) {
    if let Some(entry) = cursors.iter_mut().find(|(k, _)| k == &cid) {
        entry.1 = cursor;
    } else {
        cursors.push((cid, cursor));
    }
}

fn cursor_remove(cursors: &mut Vec<(String, String)>, cid: &str) {
    cursors.retain(|(k, _)| k != cid);
}

fn pick_truthy<'a>(vals: &[Option<&'a Value>]) -> Option<&'a Value> {
    vals.iter().flatten().copied().find(|v| py_truthy(v))
}

static CLOUD_POOLS: LazyLock<Mutex<HashMap<String, PoolState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LOGIN_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
/// 按 base|关键词 串行化 CloudSaver 状态池读写，避免并发请求互相覆盖。
type CloudKeyLocks = HashMap<String, Arc<tokio::sync::Mutex<()>>>;
static CLOUD_LOCKS: LazyLock<Mutex<CloudKeyLocks>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn cloud_key_lock(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = CLOUD_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if locks.len() >= 64 && !locks.contains_key(key) {
        locks.retain(|_, v| Arc::strong_count(v) > 1);
    }
    locks
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn cloud_pool_store(key: &str, st: PoolState) {
    let mut pools = CLOUD_POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if pools.len() >= POOL_MAX
        && !pools.contains_key(key)
        && let Some(oldest) = pools
            .iter()
            .min_by_key(|(_, p)| p.born)
            .map(|(k, _)| k.clone())
    {
        pools.remove(&oldest);
    }
    pools.insert(key.to_string(), st);
}

#[derive(Debug)]
pub struct CloudError(pub String, pub bool);

impl CloudError {
    pub fn msg(&self) -> &str {
        &self.0
    }
}

fn err(msg: impl Into<String>) -> CloudError {
    CloudError(msg.into(), false)
}

fn auth_err(msg: impl Into<String>) -> CloudError {
    CloudError(msg.into(), true)
}

pub async fn get_config(state: &CoreState, include_secrets: bool) -> Value {
    let raw = state.settings.get_dict(CLOUDSAVER_KEY).await;
    let common = read_service_common(&raw, DEFAULT_TIMEOUT_S, 8.0, 180.0);
    let password = py_str_or_empty(raw.get("password"));
    let mut cfg = json!({
        "enabled": common.enabled,
        "baseUrl": common.base_url,
        "timeoutSec": common.timeout_sec,
        "note": common.note,
        "username": py_str_or_empty(raw.get("username")).trim(),
        "hasPassword": !password.is_empty(),
    });
    if include_secrets {
        cfg["password"] = Value::String(password);
        cfg["token"] = Value::String(py_str_or_empty(raw.get("token")).trim().to_string());
    }
    cfg
}

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static AMP_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&amp;").unwrap());

fn strip_html(s: &str) -> String {
    let no_tags = TAG_RE.replace_all(s, "");
    html_unescape(&no_tags).trim().to_string()
}

pub(crate) fn html_unescape(s: &str) -> String {
    // Common named entities (replace &amp; last so single-pass semantics match Python html.unescape).
    let mut out = s.to_string();
    for (ent, val) in [
        ("&nbsp;", "\u{00A0}"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&copy;", "©"),
        ("&reg;", "®"),
        ("&trade;", "™"),
        ("&hellip;", "…"),
        ("&mdash;", "—"),
        ("&ndash;", "–"),
        ("&lsquo;", "‘"),
        ("&rsquo;", "’"),
        ("&ldquo;", "“"),
        ("&rdquo;", "”"),
        ("&middot;", "·"),
        ("&bull;", "•"),
        ("&sect;", "§"),
        ("&times;", "×"),
        ("&divide;", "÷"),
    ] {
        out = out.replace(ent, val);
    }
    static NUM_ENT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&#([xX][0-9a-fA-F]+|[0-9]+);?").unwrap());
    let mut rebuilt = String::new();
    let mut last = 0;
    for c in NUM_ENT_RE.captures_iter(&out) {
        let m = c.get(0).unwrap();
        if m.start() < last {
            continue;
        }
        rebuilt.push_str(&out[last..m.start()]);
        let hex_mode = c[1].starts_with('x') || c[1].starts_with('X');
        let digits = if hex_mode { &c[1][1..] } else { &c[1] };
        let ch = u32::from_str_radix(digits, if hex_mode { 16 } else { 10 })
            .ok()
            .and_then(char::from_u32)
            .unwrap_or('\u{FFFD}');
        rebuilt.push(ch);
        last = m.end();
    }
    if last > 0 {
        rebuilt.push_str(&out[last..]);
        out = rebuilt;
    }
    out.replace("&amp;", "&")
}

pub fn cloud_label(type_key: &str) -> String {
    let k = type_key.trim().to_lowercase();
    let label = match k.as_str() {
        "baidu" => "百度",
        "aliyun" => "阿里",
        "quark" => "夸克",
        "uc" => "UC",
        "xunlei" => "迅雷",
        "tianyi" => "天翼",
        "mobile" => "移动",
        "115" => "115",
        "123" => "123",
        "pikpak" => "PikPak",
        "guangya" => "光鸭",
        "magnet" => "磁力",
        "ed2k" => "ED2K",
        _ => {
            return if k.is_empty() {
                "其他".to_string()
            } else {
                type_key.to_string()
            };
        }
    };
    label.to_string()
}

pub fn normalize_cloud_type(type_key: &str, url: &str) -> String {
    let t = type_key.trim().to_lowercase();
    let u = url.trim().to_lowercase();
    let alias = match t.as_str() {
        "quark" => Some("quark"),
        "baidu" => Some("baidu"),
        "aliyun" | "ali" | "alipan" => Some("aliyun"),
        "uc" => Some("uc"),
        "xunlei" => Some("xunlei"),
        "tianyi" | "cloud189" => Some("tianyi"),
        "115" | "pan115" | "share115" => Some("115"),
        "123" => Some("123"),
        "pikpak" => Some("pikpak"),
        "magnet" => Some("magnet"),
        "ed2k" => Some("ed2k"),
        _ => None,
    };
    if let Some(a) = alias {
        return a.to_string();
    }
    if u.starts_with("magnet:") {
        "magnet".to_string()
    } else if u.starts_with("ed2k:") {
        "ed2k".to_string()
    } else if u.contains("pan.quark.cn") {
        "quark".to_string()
    } else if u.contains("pan.baidu.com") {
        "baidu".to_string()
    } else if u.contains("alipan.com") || u.contains("aliyundrive.com") {
        "aliyun".to_string()
    } else if u.contains("drive.uc.cn") {
        "uc".to_string()
    } else if u.contains("115.com") || u.contains("anxia.com") {
        "115".to_string()
    } else if u.contains("cloud.189.cn") {
        "tianyi".to_string()
    } else if !t.is_empty() {
        t
    } else {
        "other".to_string()
    }
}

fn login_timeout_client(state: &CoreState) -> reqwest::Client {
    state.http.client(
        HttpClientOptions::new()
            .with_timeout_secs(30)
            .with_redirects(false, 0),
    )
}

async fn login_request(
    state: &CoreState,
    base: &str,
    username: &str,
    password: &str,
    timeout: f64,
) -> Result<String, CloudError> {
    let client = login_timeout_client(state);
    let resp = client
        .post(format!("{base}/api/user/login"))
        .json(&json!({"username": username, "password": password}))
        .timeout(Duration::from_secs_f64(timeout.clamp(1.0, 20.0)))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                err("CloudSaver 登录超时")
            } else {
                err(format!(
                    "无法连接 CloudSaver: {}",
                    sanitize_reqwest_error(&e)
                ))
            }
        })?;
    let status = resp.status().as_u16();
    if status >= 400 {
        return Err(err(format!("CloudSaver 登录 HTTP {status}")));
    }
    let text = resp
        .text()
        .await
        .map_err(|_| err("CloudSaver 登录返回非 JSON"))?;
    let body: Value = serde_json::from_str(&text).map_err(|_| err("CloudSaver 登录返回非 JSON"))?;
    if !body.get("success").map(py_truthy).unwrap_or(false) {
        let m = py_str_or_empty(body.get("message"));
        return Err(err(if m.is_empty() {
            "CloudSaver 登录失败".into()
        } else {
            m
        }));
    }
    let token = py_str_or_empty(body.get("data").and_then(|d| d.get("token")))
        .trim()
        .to_string();
    if token.is_empty() {
        return Err(err("CloudSaver 未返回 token"));
    }
    Ok(token)
}

async fn save_token(state: &CoreState, token: &str) {
    let t = token.trim().to_string();
    let _ = state
        .settings
        .update(CLOUDSAVER_KEY, move |mut prev| {
            if !prev.is_object() {
                prev = json!({});
            }
            prev["token"] = Value::String(t.clone());
            prev
        })
        .await;
}

async fn login(state: &CoreState, force: bool) -> Result<String, CloudError> {
    let _guard = LOGIN_LOCK.lock().await;
    let cfg = get_config(state, true).await;
    if !cfg.get("enabled").map(py_truthy).unwrap_or(false) {
        return Err(err("CloudSaver 未启用"));
    }
    let base = py_str_or_empty(cfg.get("baseUrl"));
    if base.is_empty() {
        return Err(err("未配置 CloudSaver 地址"));
    }
    let username = py_str_or_empty(cfg.get("username"));
    let password = py_str_or_empty(cfg.get("password"));
    if username.is_empty() || password.is_empty() {
        return Err(err("未配置 CloudSaver 账号密码"));
    }
    let cached_token = py_str_or_empty(cfg.get("token")).trim().to_string();
    if !force && !cached_token.is_empty() {
        return Ok(cached_token);
    }
    let timeout = cfg
        .get("timeoutSec")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_TIMEOUT_S);
    let token = login_request(state, &base, &username, &password, timeout).await?;
    save_token(state, &token).await;
    Ok(token)
}

pub async fn test_login(
    state: &CoreState,
    base_url: &str,
    username: &str,
    password: &str,
    timeout_sec: Option<f64>,
) -> Result<(), CloudError> {
    let cfg = get_config(state, true).await;
    let base = {
        let raw = base_url.trim();
        if raw.is_empty() {
            py_str_or_empty(cfg.get("baseUrl"))
        } else {
            let n = crate::common::normalize_base(raw);
            if n.is_empty() {
                return Err(err("CloudSaver 地址无效，请填写 http(s):// 完整地址"));
            }
            n
        }
    };
    let user = {
        let u = username.trim();
        if u.is_empty() {
            py_str_or_empty(cfg.get("username"))
        } else {
            u.to_string()
        }
    };
    let pwd = if password.trim().is_empty() {
        py_str_or_empty(cfg.get("password"))
    } else {
        password.to_string()
    };
    if base.is_empty() {
        return Err(err("未配置 CloudSaver 地址"));
    }
    if user.is_empty() || pwd.is_empty() {
        return Err(err("未配置 CloudSaver 账号密码"));
    }
    let timeout = timeout_sec.unwrap_or_else(|| {
        cfg.get("timeoutSec")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_TIMEOUT_S)
    });
    login_request(state, &base, &user, &pwd, timeout)
        .await
        .map(|_| ())
}

fn auth_failed(body: &Value, status: u16) -> bool {
    if status == 401 || status == 403 {
        return true;
    }
    let msg = py_str_or_empty(body.get("message"));
    let low = msg.to_lowercase();
    let code_bad = match body.get("code") {
        Some(Value::Number(n)) => n.as_f64() == Some(401.0) || n.as_f64() == Some(40100.0),
        Some(Value::String(s)) => s == "401" || s == "40100",
        _ => false,
    };
    code_bad
        || msg.contains("无效的 token")
        || msg.contains("未提供 token")
        || msg.contains("未登录")
        || (low.contains("token")
            && (msg.contains("无效") || msg.contains("过期") || msg.contains("未提供")))
}

async fn request_search(
    state: &CoreState,
    keyword: &str,
    token: &str,
    timeout: f64,
    base: &str,
    channel_id: &str,
    last_message_id: &str,
) -> Result<(Value, u16), CloudError> {
    let client = state.http.client(
        HttpClientOptions::new()
            .with_timeout_secs(timeout.ceil().max(1.0) as u64)
            .with_redirects(true, 10),
    );
    let mut params: Vec<(&str, String)> = vec![("keyword", keyword.to_string())];
    if !channel_id.is_empty() {
        params.push(("channelId", channel_id.to_string()));
    }
    if !last_message_id.is_empty() {
        params.push(("lastMessageId", last_message_id.to_string()));
    }
    let resp = client
        .get(format!("{base}/api/search"))
        .query(&params)
        .header("Authorization", format!("Bearer {token}"))
        .timeout(Duration::from_secs_f64(timeout.max(1.0)))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                err("CloudSaver 搜索超时")
            } else {
                err(format!(
                    "无法连接 CloudSaver: {}",
                    sanitize_reqwest_error(&e)
                ))
            }
        })?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| {
        if e.is_timeout() {
            err("CloudSaver 搜索超时")
        } else {
            err(format!(
                "无法连接 CloudSaver: {}",
                sanitize_reqwest_error(&e)
            ))
        }
    })?;
    let mut body: Value = if bytes.is_empty() {
        json!({})
    } else {
        // Python: JSON decode failure -> {}; valid JSON non-dict -> CloudSaver 返回非 JSON.
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
    };
    if !body.is_object() {
        body = json!({"success": false, "message": "CloudSaver 返回非 JSON"});
    }
    Ok((body, status))
}

async fn fetch_page(
    state: &CoreState,
    keyword: &str,
    token: &str,
    timeout: f64,
    base: &str,
    channel_id: &str,
    last_message_id: &str,
) -> Result<Value, CloudError> {
    let (body, status) = request_search(
        state,
        keyword,
        token,
        timeout,
        base,
        channel_id,
        last_message_id,
    )
    .await?;
    let success = body.get("success").map(py_truthy).unwrap_or(false);
    if (!success || status >= 400) && auth_failed(&body, status) {
        let m = py_str_or_empty(body.get("message"));
        return Err(auth_err(if m.is_empty() {
            "CloudSaver 登录已失效".into()
        } else {
            m
        }));
    }
    if status >= 400 && !success {
        let m = py_str_or_empty(body.get("message"));
        return Err(err(if m.is_empty() {
            format!("CloudSaver HTTP {status}")
        } else {
            m
        }));
    }
    if !success {
        let m = py_str_or_empty(body.get("message"));
        return Err(err(if m.is_empty() {
            "CloudSaver 搜索失败".into()
        } else {
            m
        }));
    }
    Ok(body)
}

fn flatten(raw_data: &Value) -> Vec<Value> {
    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let Some(channels) = raw_data.as_array() else {
        return items;
    };
    for ch in channels {
        let Some(rows) = ch.get("list").and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            if !row.is_object() {
                continue;
            }
            let title = strip_html(&py_str_or_empty(row.get("title")));
            let mut links: Vec<Value> = Vec::new();
            let mut seen_urls: HashSet<String> = HashSet::new();
            if let Some(cloud_links) = row.get("cloudLinks").and_then(Value::as_array) {
                for lk in cloud_links {
                    if !lk.is_object() {
                        continue;
                    }
                    let raw_url = py_str_or_empty(pick_truthy(&[lk.get("link"), lk.get("url")]));
                    let url = AMP_RE.replace_all(raw_url.trim(), "&").to_string();
                    if url.is_empty() || !seen_urls.insert(url.clone()) {
                        continue;
                    }
                    let t = normalize_cloud_type(
                        &py_str_or_empty(pick_truthy(&[lk.get("cloudType"), lk.get("type")])),
                        &url,
                    );
                    links.push(json!({
                        "type": if t.is_empty() { "other" } else { &t },
                        "url": url,
                        "password": py_str_or_empty(pick_truthy(&[lk.get("password"), lk.get("code")])).trim(),
                        "workTitle": "",
                        "label": cloud_label(&t),
                    }));
                }
            }
            let raw_magnet = py_str_or_empty(row.get("magnetLink")).trim().to_string();
            let magnet = AMP_RE.replace_all(&raw_magnet, "&").to_string();
            if magnet.starts_with("magnet:") && !seen_urls.contains(&magnet) {
                links.push(json!({
                    "type": "magnet",
                    "url": magnet,
                    "password": "",
                    "workTitle": "",
                    "label": cloud_label("magnet"),
                }));
            }
            if links.is_empty() {
                continue;
            }
            let mid = py_str_or_empty(pick_truthy(&[row.get("messageId")]))
                .trim()
                .to_string();
            let uid = if mid.is_empty() {
                format!("{}|{}", title, links[0]["url"].as_str().unwrap_or(""))
            } else {
                mid
            };
            if !seen.insert(uid.clone()) {
                continue;
            }
            let channel = py_str_or_empty(pick_truthy(&[
                row.get("channel"),
                row.get("channelId"),
                ch.get("name"),
            ]))
            .trim()
            .to_string();
            let tags: Vec<Value> = row
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|t| !py_str_or_empty(Some(t)).trim().is_empty())
                        .map(|t| strip_html(&py_str_or_empty(Some(t))))
                        .take(8)
                        .map(Value::String)
                        .collect()
                })
                .unwrap_or_default();
            items.push(json!({
                "id": uid,
                "title": if title.is_empty() { "未命名资源".to_string() } else { title },
                "content": strip_html(&py_str_or_empty(row.get("content"))),
                "channel": channel,
                "datetime": py_str_or_empty(row.get("pubDate")).trim(),
                "tags": tags,
                "links": links,
            }));
        }
    }
    items
}

fn absorb(raw_data: &Value, st: &mut PoolState) -> usize {
    let mut added = 0;
    let Some(groups) = raw_data.as_array() else {
        return 0;
    };
    for group in groups {
        if !group.is_object() {
            continue;
        }
        let info = group.get("channelInfo");
        let info_id = info.and_then(|i| i.get("id")).filter(|v| py_truthy(v));
        let cid_val = info_id.or_else(|| group.get("id").filter(|v| py_truthy(v)));
        let channel_id = py_str_or_empty(cid_val).trim().to_string();
        let single_arr = Value::Array(vec![group.clone()]);
        for item in flatten(&single_arr) {
            let id = py_str_or_empty(item.get("id"));
            if st.ids.insert(id) {
                st.items.push(item);
                added += 1;
            }
        }
        let cursor = py_str_or_empty(group.get("nextMessageId"))
            .trim()
            .to_string();
        let has_more = group.get("hasMore").map(py_truthy).unwrap_or(false);
        if !channel_id.is_empty() && has_more && !cursor.is_empty() {
            cursor_upsert(&mut st.cursors, channel_id, cursor);
        } else if !channel_id.is_empty() {
            cursor_remove(&mut st.cursors, &channel_id);
        }
    }
    added
}

pub async fn search(state: &CoreState, keyword: &str, min_items: i64) -> Result<Value, String> {
    let cfg = get_config(state, true).await;
    if !cfg.get("enabled").map(py_truthy).unwrap_or(false) {
        return Err("CloudSaver 未启用".to_string());
    }
    let base = py_str_or_empty(cfg.get("baseUrl"));
    if base.is_empty() {
        return Err("未配置 CloudSaver 地址".to_string());
    }
    let kw = keyword.trim().to_string();
    if kw.is_empty() {
        return Err("关键词为空".to_string());
    }
    let want = if min_items <= 0 { 0 } else { min_items };
    let key = format!("{base}|{}", kw.to_lowercase());
    let key_lock = cloud_key_lock(&key);
    let _key_guard = key_lock.lock().await;
    let timeout = cfg
        .get("timeoutSec")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_TIMEOUT_S);
    let mut token = login(state, false).await.map_err(|e| e.0)?;

    for attempt in 0..2 {
        let mut st = {
            let mut pools = CLOUD_POOLS.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let found = pools
                .get(&key)
                .map(|p| now.duration_since(p.born).as_secs_f64() <= POOL_TTL_S as f64);
            if found == Some(false) {
                pools.remove(&key);
            }
            pools.remove(&key).unwrap_or_else(|| PoolState {
                born: now,
                items: Vec::new(),
                ids: HashSet::new(),
                cursors: Vec::new(),
                seeded: false,
            })
        };

        let run: Result<(), CloudError> = async {
            if !st.seeded {
                let body = fetch_page(state, &kw, &token, timeout, &base, "", "").await?;
                absorb(body.get("data").unwrap_or(&Value::Null), &mut st);
                st.seeded = true;
            }
            let mut rounds = 0;
            while !st.cursors.is_empty() && rounds < POOL_ROUNDS && (st.items.len() as i64) < want {
                rounds += 1;
                let targets: Vec<(String, String)> = std::mem::take(&mut st.cursors);
                let mut added = 0;
                for (cid, cursor) in targets {
                    match fetch_page(state, &kw, &token, timeout, &base, &cid, &cursor).await {
                        Ok(body) => {
                            added += absorb(body.get("data").unwrap_or(&Value::Null), &mut st);
                        }
                        Err(e) if e.1 => return Err(e),
                        Err(_) => continue,
                    }
                }
                if added == 0 {
                    st.cursors.clear();
                    break;
                }
            }
            Ok(())
        }
        .await;

        if let Err(mut e) = run {
            if e.1 {
                {
                    let mut pools = CLOUD_POOLS.lock().unwrap_or_else(|e| e.into_inner());
                    pools.remove(&key);
                }
                if attempt == 1 {
                    return Err(std::mem::take(&mut e.0));
                }
                token = login(state, true).await.map_err(|le| le.0)?;
                continue;
            }
            st.born = Instant::now();
            cloud_pool_store(
                &key,
                PoolState {
                    born: st.born,
                    items: st.items.clone(),
                    ids: st.ids.clone(),
                    cursors: st.cursors.clone(),
                    seeded: st.seeded,
                },
            );
            return Err(std::mem::take(&mut e.0));
        }

        st.born = Instant::now();
        cloud_pool_store(
            &key,
            PoolState {
                born: st.born,
                items: st.items.clone(),
                ids: st.ids.clone(),
                cursors: st.cursors.clone(),
                seeded: st.seeded,
            },
        );

        let host = url::Url::parse(&base)
            .ok()
            .and_then(|u| {
                let h = u.host_str()?.to_string();
                Some(match u.port() {
                    Some(p) => format!("{h}:{p}"),
                    None => h,
                })
            })
            .unwrap_or_else(|| base.clone());
        let total = st.items.len();
        return Ok(json!({
            "keyword": kw,
            "source": "cloudsaver",
            "baseUrl": base,
            "host": host,
            "total": total,
            "items": st.items,
        }));
    }
    Err("CloudSaver 鉴权失败".to_string())
}

pub async fn health(state: &CoreState) -> Value {
    let cfg = get_config(state, true).await;
    let base = py_str_or_empty(cfg.get("baseUrl"));
    if !cfg.get("enabled").map(py_truthy).unwrap_or(false) || base.is_empty() {
        return json!({"ok": false, "configured": false, "baseUrl": base, "message": "未配置"});
    }
    let username = py_str_or_empty(cfg.get("username"));
    if username.is_empty() || py_str_or_empty(cfg.get("password")).is_empty() {
        return json!({
            "ok": false, "configured": false, "baseUrl": base, "message": "未配置账号密码"
        });
    }
    match login(state, false).await {
        Ok(_) => json!({
            "ok": true, "configured": true, "baseUrl": base, "username": username, "message": "ok"
        }),
        Err(e) => json!({
            "ok": false, "configured": true, "baseUrl": base, "username": username, "message": e.0
        }),
    }
}

pub async fn put_config(
    state: &CoreState,
    enabled: bool,
    base: &str,
    username: &str,
    password: &str,
    timeout_sec: f64,
    note: &str,
) -> Result<Value, rexhub_core::ApiError> {
    let username = username.trim().to_string();
    let password = password.to_string();
    let note = note.trim().to_string();
    state
        .settings
        .update(CLOUDSAVER_KEY, move |prev| {
            let old_pwd = py_str_or_empty(prev.get("password"));
            let pwd = if password.trim().is_empty() {
                old_pwd
            } else {
                password.clone()
            };
            let _ = &prev;
            json!({
                "enabled": enabled,
                "baseUrl": base,
                "username": username,
                "password": pwd,
                "timeoutSec": timeout_sec,
                "note": note,
                "token": "",
            })
        })
        .await?;
    // 切换地址/账号后旧实例的游标缓存立即作废，避免继续返回上一实例的结果。
    clear_cache();
    Ok(get_config(state, false).await)
}

pub fn clear_cache() {
    CLOUD_POOLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
