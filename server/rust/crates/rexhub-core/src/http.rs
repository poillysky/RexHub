use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use serde_json::Value;

use crate::json_store::JsonStore;
use crate::paths::AppPaths;
use crate::settings::{LIBRARY_KEY, SettingsStore};

pub const HTTP_OPTIONS_CACHE_MAX: usize = 64;
pub const PROXY_CACHE_TTL: Duration = Duration::from_millis(2000);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HttpClientOptions {
    pub proxy_url: Option<String>,
    pub timeout_secs: u64,
    pub read_timeout_secs: Option<u64>,
    pub connect_timeout_secs: Option<u64>,
    pub follow_redirects: bool,
    pub max_redirects: usize,
    pub user_agent: Option<String>,
}

impl Default for HttpClientOptions {
    fn default() -> Self {
        Self {
            proxy_url: None,
            timeout_secs: 30,
            read_timeout_secs: None,
            connect_timeout_secs: None,
            follow_redirects: false,
            max_redirects: 5,
            user_agent: None,
        }
    }
}

impl HttpClientOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_proxy(mut self, proxy: impl Into<String>) -> Self {
        self.proxy_url = Some(proxy.into());
        self
    }

    pub fn with_timeout_secs(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }

    pub fn with_read_timeout_secs(mut self, secs: u64) -> Self {
        self.read_timeout_secs = Some(secs);
        self
    }

    pub fn with_connect_timeout_secs(mut self, secs: u64) -> Self {
        self.connect_timeout_secs = Some(secs);
        self
    }

    pub fn with_redirects(mut self, follow: bool, max_redirects: usize) -> Self {
        self.follow_redirects = follow;
        self.max_redirects = max_redirects;
        self
    }

    pub fn with_user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }
}

struct HttpManagerInner {
    clients: DashMap<HttpClientOptions, reqwest::Client>,
    default_client: OnceLock<reqwest::Client>,
    proxy_cache: Mutex<Option<(Instant, Option<String>)>>,
    settings_rx: Mutex<Option<tokio::sync::broadcast::Receiver<String>>>,
}

#[derive(Clone)]
pub struct HttpManager {
    inner: Arc<HttpManagerInner>,
}

impl Default for HttpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(HttpManagerInner {
                clients: DashMap::new(),
                default_client: OnceLock::new(),
                proxy_cache: Mutex::new(None),
                settings_rx: Mutex::new(None),
            }),
        }
    }

    fn build_client(opts: &HttpClientOptions) -> Result<reqwest::Client, String> {
        let mut b = reqwest::Client::builder()
            // Equivalent to trust_env=False: never read HTTP_PROXY / system proxies unless proxy_url set.
            .no_proxy()
            .timeout(Duration::from_secs(opts.timeout_secs.max(1)));

        if let Some(read_s) = opts.read_timeout_secs.filter(|s| *s > 0) {
            b = b.read_timeout(Duration::from_secs(read_s));
        }
        if let Some(conn_s) = opts.connect_timeout_secs.filter(|s| *s > 0) {
            b = b.connect_timeout(Duration::from_secs(conn_s));
        }
        b = if opts.follow_redirects {
            if opts.max_redirects == 0 {
                b.redirect(reqwest::redirect::Policy::none())
            } else {
                b.redirect(reqwest::redirect::Policy::limited(opts.max_redirects))
            }
        } else {
            b.redirect(reqwest::redirect::Policy::none())
        };

        if let Some(ua) = opts.user_agent.as_ref().filter(|s| !s.trim().is_empty()) {
            b = b.user_agent(ua.clone());
        }
        if let Some(p) = opts
            .proxy_url
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let proxy = reqwest::Proxy::all(p).map_err(|e| format!("proxy config failed: {e}"))?;
            b = b.proxy(proxy);
        }

        b.build().map_err(|e| e.to_string())
    }

    pub fn client(&self, opts: HttpClientOptions) -> reqwest::Client {
        if let Some(hit) = self.inner.clients.get(&opts) {
            return hit.value().clone();
        }

        let built = match Self::build_client(&opts) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "build reqwest client failed; falling back to default client");
                return self.default_client();
            }
        };

        if self.inner.clients.len() >= HTTP_OPTIONS_CACHE_MAX
            && !self.inner.clients.contains_key(&opts)
        {
            self.inner.clients.clear();
        }
        self.inner.clients.insert(opts, built.clone());
        built
    }

    pub fn default_client(&self) -> reqwest::Client {
        if let Some(c) = self.inner.default_client.get() {
            return c.clone();
        }
        let c = Self::build_client(&HttpClientOptions::default())
            .unwrap_or_else(|_| reqwest::Client::new());
        let _ = self.inner.default_client.set(c);
        self.inner.default_client.get().cloned().unwrap_or_default()
    }

    /// Resolve global outbound proxy URL from panel `library` settings (`proxyEnabled` / `proxyUrl`,
    /// snake_case aliases supported), with 2s TTL cache and optional legacy `network.json` fallback.
    pub async fn proxy_url(
        &self,
        store: &SettingsStore,
        json: &JsonStore,
        paths: &AppPaths,
    ) -> Option<String> {
        let _ = (json, paths);
        // Immediate invalidation on in-process settings writes (mirrors Python change hook),
        // in addition to the 2s TTL fallback for cross-process changes.
        if let Ok(mut slot) = self.inner.settings_rx.lock() {
            if slot.is_none() {
                *slot = Some(store.subscribe());
            }
            if let Some(rx) = slot.as_mut() {
                let mut had_change = false;
                while let Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) =
                    rx.try_recv()
                {
                    had_change = true;
                }
                if had_change {
                    self.invalidate_proxy_cache();
                }
            }
        }

        if let Ok(cache) = self.inner.proxy_cache.lock()
            && let Some((at, val)) = cache.as_ref()
            && at.elapsed() < PROXY_CACHE_TTL
        {
            return val.clone();
        }

        let resolved = self.compute_proxy_url(store).await;
        if let Ok(mut cache) = self.inner.proxy_cache.lock() {
            *cache = Some((Instant::now(), resolved.clone()));
        }
        resolved
    }

    /// 按服务目标决定是否走面板代理：本机/内网直连，其余遵守 library.proxyTargets 开关。
    /// 对齐 Python `network_store.open_url(req, timeout, target)`。
    pub async fn proxy_url_for_target(
        &self,
        store: &SettingsStore,
        json: &JsonStore,
        paths: &AppPaths,
        host: &str,
        target: &str,
    ) -> Option<String> {
        if is_local_host(host) {
            return None;
        }
        let lib = store.get_dict(LIBRARY_KEY).await;
        let enabled_raw = lib
            .get("proxyEnabled")
            .filter(|v| !v.is_null())
            .or_else(|| lib.get("proxy_enabled").filter(|v| !v.is_null()));
        // 对齐 Python `network_store.proxy_settings` 的开关口径（字符串先去空白转小写）。
        let enabled = match enabled_raw {
            Some(Value::String(s)) => !matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "" | "0" | "false" | "off"
            ),
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
            _ => true,
        };
        if !enabled {
            return None;
        }
        let target_on = match lib.get("proxyTargets").and_then(|t| t.get(target)) {
            None => true,
            Some(v) => json_truthy(v),
        };
        if !target_on {
            return None;
        }
        self.proxy_url(store, json, paths).await
    }

    pub fn invalidate_proxy_cache(&self) {
        if let Ok(mut cache) = self.inner.proxy_cache.lock() {
            *cache = None;
        }
    }

    async fn compute_proxy_url(&self, store: &SettingsStore) -> Option<String> {
        let lib = store.get_dict(LIBRARY_KEY).await;
        if lib.is_object() {
            let enabled_raw = lib
                .get("proxyEnabled")
                .filter(|v| !v.is_null())
                .or_else(|| lib.get("proxy_enabled").filter(|v| !v.is_null()));
            let url_val = lib
                .get("proxyUrl")
                .filter(|v| json_truthy(v))
                .or_else(|| lib.get("proxy_url").filter(|v| json_truthy(v)));
            let url_raw = url_val.map(py_str_like).unwrap_or_default();
            let norm = normalize_proxy_url(&url_raw);
            if !norm.is_empty() && proxy_enabled_from_value(enabled_raw) {
                return Some(norm);
            }
        }
        None
    }

    /// Convenience client mirroring `outbound_http/proxy.py` `httpx_client`:
    /// uses resolved panel proxy (if any), follows redirects, trust_env=false.
    pub async fn outbound_client(
        &self,
        store: &SettingsStore,
        json: &JsonStore,
        paths: &AppPaths,
    ) -> reqwest::Client {
        let proxy = self.proxy_url(store, json, paths).await;
        let opts = HttpClientOptions {
            proxy_url: proxy,
            follow_redirects: true,
            max_redirects: 10,
            ..HttpClientOptions::default()
        };
        self.client(opts)
    }
}

fn proxy_enabled_from_value(v: Option<&Value>) -> bool {
    // 对齐 Python `resolve_proxy_url`：仅 False / 0 / "0" / "false" 视为关闭。
    match v {
        Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => false,
        Some(Value::String(s)) if s == "0" || s == "false" => false,
        _ => true,
    }
}

fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn py_str_like(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn is_local_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_matches(&['[', ']'][..])
        .to_ascii_lowercase();
    if h == "localhost" || h == "::1" {
        return true;
    }
    for p in ["10.", "127.", "192.168.", "169.254."] {
        if h.starts_with(p) {
            return true;
        }
    }
    if let Some(rest) = h.strip_prefix("172.")
        && let Some(seg) = rest.split('.').next()
        && let Ok(n) = seg.parse::<u32>()
    {
        return (16..=31).contains(&n);
    }
    false
}

/// Python `normalize_proxy_url`: bare `host:port` -> `http://host:port`, strip trailing `/`,
/// allow schemes http/https/socks4/socks5 and require non-empty netloc/host.
pub fn normalize_proxy_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return String::new();
    }
    if !s.contains("://") {
        s = format!("http://{s}");
    }
    while s.ends_with('/') {
        s.pop();
    }
    match url::Url::parse(&s) {
        Ok(u)
            if matches!(u.scheme(), "http" | "https" | "socks4" | "socks5")
                && u.host_str().map(|h| !h.is_empty()).unwrap_or(false) =>
        {
            s
        }
        _ => String::new(),
    }
}
