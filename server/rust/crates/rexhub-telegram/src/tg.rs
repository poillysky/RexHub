//! Telegram 客户端会话管理（grammers + SQLite session）。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grammers_client::media::Media;
use grammers_client::peer::Peer;
use grammers_client::sender::ConnectionParams;
use grammers_client::session::types::{
    ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState,
};
use grammers_client::session::{BoxFuture, Session, SessionData};
use grammers_client::tl;
use grammers_client::{Client, SenderPool, SignInError};
use rexhub_core::CoreState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

use crate::organizer;

#[derive(Debug)]
pub struct FileSessionError;
impl fmt::Display for FileSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session lock poisoned")
    }
}
impl std::error::Error for FileSessionError {}

#[derive(Serialize, Deserialize)]
struct SessionSnapshot {
    home_dc: i32,
    dc_options: HashMap<i32, DcOption>,
    peer_infos: HashMap<PeerId, PeerInfo>,
    updates_state: UpdatesState,
}

/// 不依赖 libsql 的文件会话：避免与 sqlx 内置 SQLite 符号冲突。
pub struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
    dirty: AtomicBool,
}

impl FileSession {
    pub fn load_or_new(path: &Path) -> Self {
        let data = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<SessionSnapshot>(&bytes).ok())
            .map(|s| SessionData {
                home_dc: s.home_dc,
                dc_options: s.dc_options,
                peer_infos: s.peer_infos,
                updates_state: s.updates_state,
            })
            .unwrap_or_default();
        Self {
            path: path.to_path_buf(),
            data: Mutex::new(data),
            dirty: AtomicBool::new(false),
        }
    }

    pub fn has_auth(path: &Path) -> bool {
        let Ok(bytes) = std::fs::read(path) else {
            return false;
        };
        let Ok(s) = serde_json::from_slice::<SessionSnapshot>(&bytes) else {
            return false;
        };
        s.dc_options.values().any(|dc| dc.auth_key.is_some())
    }

    pub async fn flush_if_dirty(&self) {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let snapshot = {
            let Ok(data) = self.data.lock() else {
                return;
            };
            SessionSnapshot {
                home_dc: data.home_dc,
                dc_options: data.dc_options.clone(),
                peer_infos: data.peer_infos.clone(),
                updates_state: data.updates_state.clone(),
            }
        };
        let Ok(json) = serde_json::to_vec(&snapshot) else {
            return;
        };
        let path = self.path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, &json).is_ok() {
                let _ = std::fs::rename(tmp, path);
            }
        })
        .await;
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }
}

impl Session for FileSession {
    type Error = FileSessionError;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        Ok(self.data.lock().map_err(|_| FileSessionError)?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.data.lock().map_err(|_| FileSessionError)?.home_dc = dc_id;
            self.mark_dirty();
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        Ok(self
            .data
            .lock()
            .map_err(|_| FileSessionError)?
            .dc_options
            .get(&dc_id)
            .cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.data
                .lock()
                .map_err(|_| FileSessionError)?
                .dc_options
                .insert(dc_option.id, dc_option);
            self.mark_dirty();
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move {
            Ok(self
                .data
                .lock()
                .map_err(|_| FileSessionError)?
                .peer_infos
                .get(&peer)
                .cloned())
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut data = self.data.lock().map_err(|_| FileSessionError)?;
            data.peer_infos
                .entry(peer.id())
                .or_insert_with(|| peer.clone())
                .extend_info(&peer);
            drop(data);
            self.mark_dirty();
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move {
            Ok(self
                .data
                .lock()
                .map_err(|_| FileSessionError)?
                .updates_state
                .clone())
        })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut data = self.data.lock().map_err(|_| FileSessionError)?;
            match update {
                UpdateState::All(s) => data.updates_state = s,
                UpdateState::Primary { pts, date, seq } => {
                    data.updates_state.pts = pts;
                    data.updates_state.date = date;
                    data.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => data.updates_state.qts = qts,
                UpdateState::Channel { id, pts } => {
                    data.updates_state.channels.retain(|c| c.id != id);
                    data.updates_state.channels.push(ChannelState { id, pts });
                }
            }
            drop(data);
            self.mark_dirty();
            Ok(())
        })
    }
}

pub const TG_SETTING_KEY: &str = "telegram";
pub const TG_BLACKLIST_KEY: &str = "telegram.tag_blacklist";
pub const TG_COMMON_CHATS_KEY: &str = "telegram.common_chats";

#[derive(Debug, Clone, Default)]
pub struct TgConfig {
    pub api_id: i64,
    pub api_hash: String,
    pub max_parallel_chats: i64,
    pub failed_retry_interval_sec: i64,
    pub monitor_heartbeat_sec: i64,
    pub max_flood_wait: i64,
    pub temp_cleanup_interval_sec: i64,
    pub notify_enabled: bool,
    pub notify_webhook: String,
}

impl TgConfig {
    pub fn from_value(v: &Value) -> Self {
        let mut c = Self {
            api_id: v.get("api_id").and_then(Value::as_i64).unwrap_or(0),
            api_hash: v
                .get("api_hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            max_parallel_chats: v
                .get("max_parallel_chats")
                .and_then(Value::as_i64)
                .unwrap_or(1),
            failed_retry_interval_sec: v
                .get("failed_retry_interval_sec")
                .and_then(Value::as_i64)
                .unwrap_or(900),
            monitor_heartbeat_sec: v
                .get("monitor_heartbeat_sec")
                .and_then(Value::as_i64)
                .unwrap_or(600),
            max_flood_wait: v
                .get("max_flood_wait")
                .and_then(Value::as_i64)
                .unwrap_or(1800),
            temp_cleanup_interval_sec: v
                .get("temp_cleanup_interval_sec")
                .and_then(Value::as_i64)
                .unwrap_or(7200),
            notify_enabled: v
                .get("notify_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            notify_webhook: v
                .get("notify_webhook")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
        };
        if c.max_parallel_chats <= 0 {
            c.max_parallel_chats = 1;
        }
        c
    }

    pub fn api_configured(&self) -> bool {
        self.api_id > 0 && !self.api_hash.is_empty()
    }
}

pub async fn load_config(state: &CoreState) -> TgConfig {
    TgConfig::from_value(&state.settings.get_dict(TG_SETTING_KEY).await)
}

pub async fn save_config(state: &CoreState, cfg: &TgConfig) -> Result<(), String> {
    let value = json!({
        "api_id": cfg.api_id,
        "api_hash": cfg.api_hash,
        "max_parallel_chats": cfg.max_parallel_chats,
        "failed_retry_interval_sec": cfg.failed_retry_interval_sec,
        "monitor_heartbeat_sec": cfg.monitor_heartbeat_sec,
        "max_flood_wait": cfg.max_flood_wait,
        "temp_cleanup_interval_sec": cfg.temp_cleanup_interval_sec,
        "notify_enabled": cfg.notify_enabled,
        "notify_webhook": cfg.notify_webhook,
    });
    state
        .settings
        .put(TG_SETTING_KEY, value)
        .await
        .map(|_| ())
        .map_err(|e| format!("{e}"))
}

pub async fn load_blacklist(state: &CoreState) -> std::collections::HashSet<String> {
    let raw = state.settings.get_dict(TG_BLACKLIST_KEY).await;
    let mut set: std::collections::HashSet<String> = raw
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if set.is_empty() {
        for t in crate::DEFAULT_TAG_BLACKLIST {
            set.insert(t.to_lowercase());
        }
    }
    set
}

pub async fn save_blacklist(state: &CoreState, tags: &[String]) -> Result<Vec<String>, String> {
    let mut cleaned: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for t in tags {
        let name = organizer::normalize_tag_name(t);
        if name.is_empty() {
            continue;
        }
        let key = name.to_lowercase();
        if seen.insert(key) {
            cleaned.push(name);
        }
    }
    cleaned.sort_by_key(|a| a.to_lowercase());
    state
        .settings
        .put(TG_BLACKLIST_KEY, json!({"tags": cleaned}))
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(cleaned)
}

pub async fn load_common_chats(state: &CoreState) -> Vec<Value> {
    let raw = state.settings.get_dict(TG_COMMON_CHATS_KEY).await;
    raw.get("chats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub async fn save_common_chats(state: &CoreState, chats: Vec<Value>) -> Result<Vec<Value>, String> {
    state
        .settings
        .put(TG_COMMON_CHATS_KEY, json!({"chats": chats}))
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(chats)
}

struct Active {
    client: Client,
    session: Arc<FileSession>,
    runner: JoinHandle<()>,
    flusher: JoinHandle<()>,
    api_id: i32,
    proxy: Option<String>,
}

enum AuthPhase {
    Idle,
    Code {
        phone: String,
        token: grammers_client::client::LoginToken,
    },
    Password {
        token: grammers_client::client::PasswordToken,
    },
}

pub struct TgManager {
    pub state: CoreState,
    active: AsyncMutex<Option<Active>>,
    auth: AsyncMutex<AuthPhase>,
    session_path: PathBuf,
}

impl TgManager {
    pub fn new(state: CoreState) -> Self {
        let session_path = state.paths.data_dir.join("telegram.session");
        Self {
            state,
            active: AsyncMutex::new(None),
            auth: AsyncMutex::new(AuthPhase::Idle),
            session_path,
        }
    }

    pub fn session_path(&self) -> &std::path::Path {
        &self.session_path
    }

    fn connection_params(proxy: Option<&str>) -> Result<ConnectionParams, String> {
        let mut params = ConnectionParams {
            device_model: "RexHub".to_string(),
            system_version: std::env::consts::OS.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            lang_code: "zh".to_string(),
            system_lang_code: "zh".to_string(),
            ..Default::default()
        };
        if let Some(p) = proxy.map(str::trim).filter(|s| !s.is_empty()) {
            let normalized = p.replacen("socks5h://", "socks5://", 1);
            if normalized.starts_with("socks5://") {
                params.proxy_url = Some(normalized);
            } else if normalized.starts_with("http://") || normalized.starts_with("https://") {
                // 面板代理常见为 Clash/混合端口，同端口通常也支持 SOCKS5
                let converted = normalized.replacen("https://", "socks5://", 1).replacen(
                    "http://",
                    "socks5://",
                    1,
                );
                params.proxy_url = Some(converted);
            } else {
                return Err(format!(
                    "全局代理 {p} 不受支持，Telegram MTProto 需要 SOCKS5/混合端口"
                ));
            }
        }
        Ok(params)
    }

    async fn global_proxy(&self) -> Option<String> {
        self.state
            .http
            .proxy_url_for_target(
                &self.state.settings,
                &self.state.json,
                &self.state.paths,
                "telegram.org",
                "telegram",
            )
            .await
    }

    async fn drop_active(&self) {
        let mut guard = self.active.lock().await;
        if let Some(a) = guard.take() {
            a.runner.abort();
            a.flusher.abort();
            a.session.flush_if_dirty().await;
        }
    }

    async fn ensure_active(&self) -> Result<(Client, Arc<FileSession>), String> {
        let cfg = load_config(&self.state).await;
        if !cfg.api_configured() {
            return Err("请先配置 API_ID 与 API_HASH".to_string());
        }
        let proxy = self.global_proxy().await;
        let mut guard = self.active.lock().await;
        if let Some(a) = guard.as_ref()
            && a.api_id == cfg.api_id as i32
            && a.proxy == proxy
        {
            return Ok((a.client.clone(), Arc::clone(&a.session)));
        }
        if let Some(a) = guard.take() {
            a.runner.abort();
            a.flusher.abort();
            a.session.flush_if_dirty().await;
        }
        let params = Self::connection_params(proxy.as_deref())?;
        if let Some(parent) = self.session_path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let session = Arc::new(FileSession::load_or_new(&self.session_path));
        let SenderPool { runner, handle, .. } =
            SenderPool::with_configuration(Arc::clone(&session), cfg.api_id as i32, params);
        let client = Client::new(handle);
        let runner_task = tokio::spawn(async move {
            let _ = runner.run().await;
        });
        let flush_session = Arc::clone(&session);
        let flusher = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                flush_session.flush_if_dirty().await;
            }
        });
        let active = Active {
            client: client.clone(),
            session: Arc::clone(&session),
            runner: runner_task,
            flusher,
            api_id: cfg.api_id as i32,
            proxy,
        };
        *guard = Some(active);
        Ok((client, session))
    }

    async fn ensure_authorized(&self) -> Result<(Client, Arc<FileSession>), String> {
        let (client, session) = self.ensure_active().await?;
        match tokio::time::timeout(Duration::from_secs(8), client.is_authorized()).await {
            Ok(Ok(true)) => Ok((client, session)),
            Ok(Ok(false)) => Err("请先登录 Telegram".to_string()),
            Ok(Err(e)) => Err(format!("Telegram 连接失败：{e}")),
            Err(_) => Err("Telegram 连接超时".to_string()),
        }
    }

    pub async fn status(&self) -> Value {
        let cfg = load_config(&self.state).await;
        let api_configured = cfg.api_configured();
        let proxy = self.global_proxy().await;
        let proxy_json = if proxy.as_deref().map(str::is_empty).unwrap_or(true) {
            Value::Null
        } else {
            json!(proxy)
        };
        let session_path = self.session_path.clone();
        let session_exists =
            tokio::task::spawn_blocking(move || FileSession::has_auth(&session_path))
                .await
                .unwrap_or(false);
        let active_client = {
            let guard = self.active.lock().await;
            guard
                .as_ref()
                .map(|a| (a.client.clone(), Arc::clone(&a.session)))
        };
        if let Some((client, _)) = active_client {
            match tokio::time::timeout(Duration::from_secs(4), client.is_authorized()).await {
                Ok(Ok(true)) => {
                    let me = tokio::time::timeout(Duration::from_secs(4), client.get_me()).await;
                    let user = match me {
                        Ok(Ok(me)) => json!({
                            "id": me.id().bot_api_dialog_id().unwrap_or(0),
                            "username": me.username(),
                            "first_name": me.first_name(),
                            "last_name": me.last_name(),
                            "full_name": me.full_name(),
                            "phone": me.phone(),
                        }),
                        _ => Value::Null,
                    };
                    return json!({
                        "ok": true,
                        "authorized": true,
                        "connected": true,
                        "need_api": false,
                        "message": "ok",
                        "user": user,
                        "api_configured": api_configured,
                        "proxy": proxy_json,
                    });
                }
                Ok(Ok(false)) => {
                    return json!({
                        "ok": true,
                        "authorized": false,
                        "connected": true,
                        "need_api": !api_configured,
                        "message": if api_configured { "需要登录" } else { "请配置 API_ID 与 API_HASH" },
                        "user": Value::Null,
                        "api_configured": api_configured,
                        "proxy": proxy_json,
                    });
                }
                _ => {}
            }
        }
        json!({
            "ok": true,
            "authorized": session_exists,
            "connected": false,
            "need_api": !api_configured,
            "message": if session_exists {
                if api_configured { "Telegram 连接中…" } else { "请配置 API_ID 与 API_HASH" }
            } else if api_configured {
                "需要登录"
            } else {
                "请配置 API_ID 与 API_HASH"
            },
            "user": Value::Null,
            "api_configured": api_configured,
            "proxy": proxy_json,
            "connecting": session_exists && api_configured,
        })
    }

    pub async fn reconnect(&self) -> Value {
        self.drop_active().await;
        match self.ensure_authorized().await {
            Ok(_) => {
                let st = self.status().await;
                json!({"ok": true, "message": "ok", "status": st})
            }
            Err(e) => json!({"ok": false, "reason": e, "message": e}),
        }
    }

    pub async fn test_connection(&self) -> Value {
        let proxy = self.global_proxy().await;
        let mode = if proxy.as_deref().unwrap_or("").is_empty() {
            "direct"
        } else {
            "proxy"
        };
        let proxy_val = proxy.clone().map(Value::String).unwrap_or(Value::Null);
        match self.ensure_active().await {
            Ok((client, _)) => match client.is_authorized().await {
                Ok(_) => {
                    json!({"ok": true, "mode": mode, "proxy": proxy_val, "message": "连接成功"})
                }
                Err(e) => {
                    json!({"ok": false, "mode": mode, "proxy": proxy_val, "message": format!("连接失败：{e}")})
                }
            },
            Err(e) => json!({"ok": false, "mode": mode, "proxy": proxy_val, "message": e}),
        }
    }

    pub async fn send_code(
        &self,
        phone: &str,
        api_id: Option<i64>,
        api_hash: Option<&str>,
    ) -> Value {
        let phone = phone.trim();
        if phone.is_empty() {
            return json!({"ok": false, "code": "bad_phone", "message": "请填写手机号"});
        }
        let mut cfg = load_config(&self.state).await;
        if let Some(id) = api_id.filter(|v| *v > 0) {
            cfg.api_id = id;
        }
        if let Some(h) = api_hash.map(str::trim).filter(|s| !s.is_empty()) {
            cfg.api_hash = h.to_string();
        }
        if !cfg.api_configured() {
            return json!({"ok": false, "code": "missing_api", "message": "请配置 API_ID 与 API_HASH"});
        }
        if let Err(e) = save_config(&self.state, &cfg).await {
            return json!({"ok": false, "code": "error", "message": e});
        }
        self.drop_active().await;
        let (client, _) = match self.ensure_active().await {
            Ok(x) => x,
            Err(e) => return json!({"ok": false, "code": "error", "message": e}),
        };
        match client.is_authorized().await {
            Ok(true) => return json!({"ok": true, "status": "already_authorized"}),
            Ok(false) => {}
            Err(e) => {
                return json!({"ok": false, "code": "error", "message": format!("连接失败：{e}")});
            }
        }
        match client.request_login_code(phone, &cfg.api_hash).await {
            Ok(token) => {
                *self.auth.lock().await = AuthPhase::Code {
                    phone: phone.to_string(),
                    token,
                };
                let proxy = self.global_proxy().await;
                json!({"ok": true, "status": "code_sent", "phone": phone, "proxy": proxy.map(Value::String).unwrap_or(Value::Null)})
            }
            Err(e) => {
                json!({"ok": false, "code": "error", "message": format!("发送验证码失败：{e}")})
            }
        }
    }

    pub async fn sign_in(&self, code: &str) -> Value {
        let (client, _) = match self.ensure_active().await {
            Ok(x) => x,
            Err(e) => return json!({"ok": false, "code": "error", "message": e}),
        };
        if matches!(client.is_authorized().await, Ok(true)) {
            return self.status().await;
        }
        let mut guard = self.auth.lock().await;
        let phase = std::mem::replace(&mut *guard, AuthPhase::Idle);
        let AuthPhase::Code { phone, token } = phase else {
            *guard = phase;
            return json!({"ok": false, "code": "no_pending", "message": "请先发送验证码"});
        };
        match client.sign_in(&token, code.trim()).await {
            Ok(_) => {
                drop(guard);
                let mut st = self.status().await;
                if let Some(obj) = st.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                st
            }
            Err(SignInError::PasswordRequired(pt)) => {
                let hint = pt.hint().map(str::to_string);
                *guard = AuthPhase::Password { token: pt };
                json!({"ok": true, "status": "need_2fa", "need_2fa": true, "hint": hint, "message": "该账号启用了两步验证，请提供密码"})
            }
            Err(SignInError::InvalidCode) => {
                *guard = AuthPhase::Code { phone, token };
                json!({"ok": false, "code": "bad_code", "message": "验证码错误"})
            }
            Err(e) => {
                *guard = AuthPhase::Code { phone, token };
                json!({"ok": false, "code": "error", "message": format!("登录失败：{e}")})
            }
        }
    }

    pub async fn sign_in_2fa(&self, password: &str) -> Value {
        let (client, _) = match self.ensure_active().await {
            Ok(x) => x,
            Err(e) => return json!({"ok": false, "code": "error", "message": e}),
        };
        let mut guard = self.auth.lock().await;
        let phase = std::mem::replace(&mut *guard, AuthPhase::Idle);
        let AuthPhase::Password { token } = phase else {
            *guard = phase;
            return json!({"ok": false, "code": "no_pending", "message": "请先发送验证码"});
        };
        match client.check_password(token, password).await {
            Ok(_) => {
                drop(guard);
                let mut st = self.status().await;
                if let Some(obj) = st.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                st
            }
            Err(SignInError::InvalidPassword(pt)) => {
                *guard = AuthPhase::Password { token: pt };
                json!({"ok": false, "code": "bad_2fa", "message": "两步验证密码错误"})
            }
            Err(e) => {
                *guard = AuthPhase::Idle;
                json!({"ok": false, "code": "error", "message": format!("两步验证失败：{e}")})
            }
        }
    }

    pub async fn logout(&self) -> Value {
        let active = self.active.lock().await.take();
        if let Some(a) = active {
            if matches!(a.client.is_authorized().await, Ok(true)) {
                let _ = a.client.invoke(&tl::functions::auth::LogOut {}).await;
            }
            a.runner.abort();
            a.flusher.abort();
        }
        *self.auth.lock().await = AuthPhase::Idle;
        let _ = tokio::fs::remove_file(&self.session_path).await;
        let _ = tokio::fs::remove_file(self.session_path.with_extension("tmp")).await;
        json!({"ok": true})
    }

    pub async fn list_dialogs(&self, q: &str) -> Value {
        let (client, _) = match self.ensure_authorized().await {
            Ok(x) => x,
            Err(e) => {
                return json!({"ok": false, "code": "unauthorized", "message": e, "chats": []});
            }
        };
        let q = q.trim().to_lowercase();
        let mut dialogs = client.iter_dialogs();
        let mut items: Vec<Value> = Vec::new();
        loop {
            match dialogs.next().await {
                Ok(Some(dialog)) => {
                    let peer = dialog.peer();
                    let kind = match peer {
                        Peer::Group(_) => "group",
                        Peer::Channel(_) => "channel",
                        _ => continue,
                    };
                    let id = dialog.peer_id().bot_api_dialog_id().unwrap_or(0);
                    if id == 0 {
                        continue;
                    }
                    let title = peer.name().unwrap_or("").to_string();
                    let username = peer.username().unwrap_or("").to_string();
                    if !q.is_empty()
                        && !title.to_lowercase().contains(&q)
                        && !username.to_lowercase().contains(&q)
                    {
                        continue;
                    }
                    items.push(json!({
                        "id": id,
                        "title": title,
                        "username": username,
                        "kind": kind,
                        "unread": 0,
                    }));
                }
                Ok(None) => break,
                Err(e) => {
                    return json!({"ok": false, "code": "error", "message": format!("读取群组失败：{e}"), "chats": items});
                }
            }
        }
        items.sort_by(|a, b| {
            a["title"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .cmp(&b["title"].as_str().unwrap_or("").to_lowercase())
        });
        json!({"ok": true, "chats": items})
    }

    pub async fn get_chat_title(&self, chat_id: i64) -> String {
        let Ok((client, _session)) = self.ensure_authorized().await else {
            return chat_id.to_string();
        };
        let Some(pid) = PeerId::from_bot_api_dialog_id(chat_id) else {
            return chat_id.to_string();
        };
        match client.resolve_peer(pid.to_ambient_ref()).await {
            Ok(peer) => peer
                .name()
                .map(str::to_string)
                .or_else(|| peer.username().map(str::to_string))
                .unwrap_or_else(|| chat_id.to_string()),
            Err(_) => chat_id.to_string(),
        }
    }

    pub async fn peer_ref(
        &self,
        chat_id: i64,
    ) -> Result<(Client, grammers_client::session::types::PeerRef), String> {
        let (client, session) = self.ensure_authorized().await?;
        let Some(pid) = PeerId::from_bot_api_dialog_id(chat_id) else {
            return Err(format!("无效的群组 ID：{chat_id}"));
        };
        if let Ok(Some(r)) = session.peer_ref(pid).await {
            return Ok((client, r));
        }
        let peer = client
            .resolve_peer(pid.to_ambient_ref())
            .await
            .map_err(|e| format!("解析群组失败：{e}"))?;
        let pref = peer
            .to_ref()
            .await
            .map_err(|e| format!("解析群组失败：{e}"))?
            .ok_or_else(|| "群组不可访问".to_string())?;
        Ok((client, pref))
    }
}

/// 从 RPC 错误文本中解析 FloodWait 等待秒数（grammers 的 RpcError.value）。
pub fn parse_flood_wait(err: &str) -> Option<u64> {
    if !err.contains("FLOOD_WAIT") && !err.contains("FLOOD_PREMIUM_WAIT") {
        return None;
    }
    if let Some(pos) = err.find("(value:") {
        let rest = err[pos + 7..].trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u64>() {
            return Some(n);
        }
    }
    if let Some(pos) = err.find("FLOOD_WAIT_") {
        let rest = &err[pos + "FLOOD_WAIT_".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u64>() {
            return Some(n);
        }
    }
    Some(30)
}

/// 从 grammers 消息中提取媒体类型、文件名、扩展名、大小。
#[derive(Clone)]
pub struct MediaMeta {
    pub media_type: String,
    pub filename: Option<String>,
    pub ext: String,
    pub size: u64,
}

pub fn media_meta(message: &grammers_client::message::Message) -> Option<MediaMeta> {
    let media = message.media()?;
    match media {
        Media::Photo(photo) => {
            let ext = "jpg".to_string();
            let filename = Some(format!("photo_{}.jpg", message.id()));
            Some(MediaMeta {
                media_type: "photo".to_string(),
                filename,
                ext,
                size: photo.size().unwrap_or(0) as u64,
            })
        }
        Media::Document(doc) => {
            let mut media_type = "document".to_string();
            let mut is_video_note = false;
            if let Some(tl::enums::Document::Document(raw)) = &doc.raw.document {
                let mut animated = false;
                for attr in &raw.attributes {
                    match attr {
                        tl::enums::DocumentAttribute::Audio(a) => {
                            media_type = if a.voice {
                                "voice".into()
                            } else {
                                "audio".into()
                            };
                        }
                        tl::enums::DocumentAttribute::Video(v) => {
                            if v.round_message {
                                is_video_note = true;
                                media_type = "video_note".into();
                            } else {
                                media_type = "video".into();
                            }
                        }
                        tl::enums::DocumentAttribute::Animated => {
                            animated = true;
                        }
                        _ => {}
                    }
                }
                if animated && media_type == "document" {
                    media_type = "video".into();
                }
            }
            let _ = is_video_note;
            let filename = doc.name().map(str::to_string);
            let mut ext = filename
                .as_deref()
                .and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_lowercase()))
                .unwrap_or_default();
            if ext.is_empty() {
                ext = organizer::default_extension(&media_type).to_string();
            }
            if media_type == "document"
                && ext.is_empty()
                && let Some(mime) = doc.mime_type()
                && let Some(sub) = mime.split('/').nth(1)
            {
                ext = sub.split(';').next().unwrap_or("").trim().to_lowercase();
            }
            Some(MediaMeta {
                media_type,
                filename,
                ext,
                size: doc.size().unwrap_or(0) as u64,
            })
        }
        Media::Sticker(sticker) => {
            let doc = &sticker.document;
            let filename = doc.name().map(str::to_string);
            let ext = filename
                .as_deref()
                .and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_lowercase()))
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "webp".to_string());
            Some(MediaMeta {
                media_type: "sticker".to_string(),
                filename,
                ext,
                size: doc.size().unwrap_or(0) as u64,
            })
        }
        _ => None,
    }
}
