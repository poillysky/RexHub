//! 115 网盘与 P115 设置服务（对齐 `app/rexhub/pan115.py`、`routers/pan.py` 与 `conn_settings_routes.py`）。

mod archive;
mod extract;
mod pan_api;
mod settings_api;
#[cfg(test)]
mod tests;
mod util;
mod validate;

pub use archive::{
    DEFAULT_MAX_ARCHIVE_ENTRIES, DEFAULT_MAX_SINGLE_ENTRY_BYTES, DEFAULT_MAX_UNCOMPRESSED_BYTES,
    ExtractQuotas, extract_7z, extract_archive, extract_rar, extract_zip, member_target,
};
pub use extract::ExtractConfigPublic;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use dashmap::DashMap;
use rexhub_core::{ApiResult, CoreState};
use rexhub_drive115::{P115Client, P115ClientConfig, P115Endpoints};
use serde_json::Value;

/// Tunable runtime parameters. Defaults match Python; tests inject short intervals and
/// bounded upload/disk limits without touching process environment variables.
#[derive(Clone)]
pub struct PanOptions {
    pub min_request_interval: Duration,
    pub share_page_interval: Duration,
    pub offline_request_gap: Duration,
    pub rename_poll_interval: Duration,
    pub rename_settle_delay: Duration,
    pub cloud_poll_interval: Duration,
    pub cloud_ready_wait: Duration,
    pub cloud_verify_settle: Duration,
    pub upload_max_bytes: u64,
    pub upload_min_free_bytes: u64,
    pub local_min_free_bytes: u64,
    pub quotas: ExtractQuotas,
    pub download_data_decrypt: Option<rexhub_drive115::client::DownloadDataDecryptor>,
}

impl std::fmt::Debug for PanOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PanOptions")
            .field("min_request_interval", &self.min_request_interval)
            .field("share_page_interval", &self.share_page_interval)
            .field("offline_request_gap", &self.offline_request_gap)
            .finish_non_exhaustive()
    }
}

impl Default for PanOptions {
    fn default() -> Self {
        Self {
            min_request_interval: Duration::from_millis(80),
            share_page_interval: Duration::from_millis(200),
            offline_request_gap: Duration::from_millis(400),
            rename_poll_interval: Duration::from_secs(3),
            rename_settle_delay: Duration::from_millis(1500),
            cloud_poll_interval: Duration::from_secs(10),
            cloud_ready_wait: Duration::from_secs(600),
            cloud_verify_settle: Duration::from_secs(30),
            upload_max_bytes: 20 * 1024 * 1024 * 1024,
            upload_min_free_bytes: 1024 * 1024 * 1024,
            local_min_free_bytes: 2 * 1024 * 1024 * 1024,
            quotas: ExtractQuotas::default(),
            download_data_decrypt: None,
        }
    }
}

pub(crate) type CloudCacheMap =
    std::collections::HashMap<(String, i64, i64, i64), (std::time::Instant, Value)>;

pub(crate) struct PanInner {
    pub state: CoreState,
    pub endpoints: P115Endpoints,
    pub opts: PanOptions,
    pub clients: DashMap<String, P115Client>,
    pub cloud_cache: Mutex<CloudCacheMap>,
    pub account_cache: tokio::sync::Mutex<Option<pan_api::AccountCacheEntry>>,
    pub account_fetch_lock: tokio::sync::Mutex<()>,
    pub thumbs: std::sync::Mutex<pan_api::ThumbCache>,
    pub progress_lock: std::sync::Mutex<()>,
    pub extract: extract::ExtractManager,
    pub bg_started: AtomicBool,
}

#[derive(Clone)]
pub struct PanService {
    pub(crate) inner: Arc<PanInner>,
}

impl PanService {
    pub fn new(state: CoreState) -> Self {
        Self::with_endpoints(state, P115Endpoints::default())
    }

    pub fn with_endpoints(state: CoreState, endpoints: P115Endpoints) -> Self {
        Self::with_options(state, endpoints, PanOptions::default())
    }

    pub fn with_options(state: CoreState, endpoints: P115Endpoints, opts: PanOptions) -> Self {
        let extract = extract::ExtractManager::new(&state);
        Self {
            inner: Arc::new(PanInner {
                state,
                endpoints,
                opts,
                clients: DashMap::new(),
                cloud_cache: Mutex::new(std::collections::HashMap::new()),
                account_cache: tokio::sync::Mutex::new(None),
                account_fetch_lock: tokio::sync::Mutex::new(()),
                thumbs: std::sync::Mutex::new(pan_api::ThumbCache::new()),
                progress_lock: std::sync::Mutex::new(()),
                extract,
                bg_started: AtomicBool::new(false),
            }),
        }
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/api/pan/account", get(pan_api::account))
            .route(
                "/api/pan/cloud",
                get(pan_api::cloud_list).post(pan_api::cloud_add_route),
            )
            .route("/api/pan/cloud/clear", post(pan_api::cloud_clear))
            .route("/api/pan/cloud/delete", post(pan_api::cloud_delete))
            .route("/api/pan/cloud/retry", post(pan_api::cloud_retry))
            .route("/api/pan/copy", post(pan_api::copy_items))
            .route("/api/pan/delete", post(pan_api::delete_items))
            .route(
                "/api/pan/extract/config",
                get(extract::config_get).put(extract::config_put),
            )
            .route("/api/pan/extract/preview", get(extract::preview_route))
            .route("/api/pan/extract/start", post(extract::start_route))
            .route("/api/pan/extract/status", get(extract::status_route))
            .route("/api/pan/extract/stop", post(extract::stop_route))
            .route("/api/pan/folder", post(pan_api::folder_create))
            .route("/api/pan/list", get(pan_api::list_dir))
            .route("/api/pan/move", post(pan_api::move_items))
            .route("/api/pan/offline", post(pan_api::offline_route))
            .route("/api/pan/play", get(pan_api::play))
            .route(
                "/api/pan/progress",
                get(pan_api::progress_get).put(pan_api::progress_put),
            )
            .route("/api/pan/rename", post(pan_api::rename_item))
            .route("/api/pan/rename-batch", post(pan_api::rename_batch))
            .route("/api/pan/save", post(pan_api::save_route))
            .route("/api/pan/share", post(pan_api::share_route))
            .route("/api/pan/thumb", get(pan_api::thumb))
            .route(
                "/api/pan/upload",
                post(pan_api::upload).layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/settings/p115",
                get(settings_api::get_p115).put(settings_api::put_p115),
            )
            .route(
                "/api/settings/p115/folders",
                post(settings_api::p115_folders),
            )
            .route(
                "/api/settings/p115/qrcode/complete",
                post(settings_api::qrcode_complete),
            )
            .route(
                "/api/settings/p115/qrcode/start",
                post(settings_api::qrcode_start),
            )
            .route(
                "/api/settings/p115/qrcode/status",
                post(settings_api::qrcode_status),
            )
            .route(
                "/api/settings/p115/status",
                get(settings_api::get_p115_status),
            )
            .route(
                "/api/settings/p115/validate",
                post(settings_api::p115_validate),
            )
            .with_state(self.clone())
    }

    /// Explicitly start the supervisor background task. Idempotent per `PanService` instance;
    /// never called implicitly by `new` or `router`.
    pub async fn start_background_workers(&self) {
        if self
            .inner
            .bg_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let svc = PanService { inner };
                svc.inner.extract.supervise_once(&svc).await;
            }
        });
    }

    pub async fn save_to_drive(&self, args: &Value) -> ApiResult<Value> {
        let urls: Vec<String> = args
            .get("urls")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let password = args.get("password").and_then(Value::as_str).unwrap_or("");
        let cid = match args.get("cid") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => "0".to_string(),
        };
        pan_api::save_to_drive(&self.inner, &urls, password, &cid)
            .await
            .map_err(|msg| util::upstream_error(&msg))
    }
}

impl PanInner {
    pub(crate) async fn settings_p115(&self) -> Value {
        self.state.settings.get_dict("p115").await
    }

    pub(crate) async fn cookie_string(&self) -> String {
        let raw = self.settings_p115().await;
        raw.get("cookie")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    }

    pub(crate) async fn client_for_cookie(&self, cookie: &str) -> Result<P115Client, String> {
        let cookie = cookie.trim();
        if let Some(existing) = self.clients.get(cookie) {
            return Ok(existing.clone());
        }
        let cfg = P115ClientConfig {
            cookie: cookie.to_string(),
            endpoints: self.endpoints.clone(),
            paths: Some(self.state.paths.clone()),
            min_request_interval: self.opts.min_request_interval,
            share_page_interval: self.opts.share_page_interval,
            offline_request_gap: self.opts.offline_request_gap,
            download_data_decrypt: self.opts.download_data_decrypt.clone(),
            ..Default::default()
        };
        let client = P115Client::with_config(cfg).map_err(util::p115_msg)?;
        let ua = client.ios_user_agent().await;
        client.set_user_agent(&ua);
        if self.clients.len() >= 16 {
            self.clients.clear();
        }
        self.clients.insert(cookie.to_string(), client.clone());
        Ok(client)
    }

    pub(crate) async fn bound_client(&self) -> Result<P115Client, String> {
        let cookie = self.cookie_string().await;
        if cookie.is_empty() {
            return Err("尚未绑定 115 网盘，请先在设置页配置 Cookie".to_string());
        }
        self.client_for_cookie(&cookie).await
    }

    pub(crate) async fn download_http_client(&self, timeout_secs: u64) -> reqwest::Client {
        // 与 Python network_store.open_url(target="115") 一致：尊重全局代理与 proxyTargets["115"] 开关；
        // 通过 core HttpManager 共享连接池与代理缓存，绝不每次请求新建独立 reqwest::Client。
        let mut opts = rexhub_core::http::HttpClientOptions::new()
            .with_timeout_secs(timeout_secs.max(1))
            .with_connect_timeout_secs(20)
            .with_redirects(true, 5);
        if let Some(p) = self
            .state
            .http
            .proxy_url_for_target(
                &self.state.settings,
                &self.state.json,
                &self.state.paths,
                "",
                "115",
            )
            .await
        {
            opts = opts.with_proxy(p);
        }
        self.state.http.client(opts)
    }

    pub(crate) fn progress_path(&self) -> std::path::PathBuf {
        self.state.paths.rexhub_data_dir.join("progress.json")
    }

    pub(crate) fn auth_cache_path(&self) -> std::path::PathBuf {
        self.state.paths.rexhub_data_dir.join("115_pan.json")
    }

    pub(crate) fn extract_state_path(&self) -> std::path::PathBuf {
        self.state.paths.data_dir.join("p115-extract-state.json")
    }

    pub(crate) fn ensure_parent(path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(())
    }
}
