use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use reqwest::Method;
use rexhub_core::http::HttpClientOptions;
use rexhub_core::paths::AppPaths;
use rexhub_core::state::CoreState;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::cookies::{
    CookieStore, cookie_part as cookie_part_fn, extract_uid, is_account_cookie_name,
};
use crate::crypto::{content_maybe_decrypt, python_urlencode};
use crate::endpoints::P115Endpoints;
use crate::errno::{check_response, errcode_of, errno_from_check, non_json_value};
use crate::error::{P115Error, P115Result};
use crate::stable::StableKv;
use crate::upload::StsToken;

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";
pub const APP_VERSION: &str = "36.2.28";
/// Extra safety margin before a cached direct link expires (`play_url` cache).
pub const PLAY_URL_EXPIRE_MARGIN_SECS: i64 = 60;

pub type DownloadDataDecryptor = Arc<dyn Fn(&[u8]) -> P115Result<Vec<u8>> + Send + Sync>;

#[derive(Clone)]
pub struct P115ClientConfig {
    pub cookie: String,
    pub endpoints: P115Endpoints,
    pub paths: Option<AppPaths>,
    pub http_client: Option<reqwest::Client>,
    pub max_concurrency: usize,
    pub min_request_interval: Duration,
    pub risk_cooldown: Duration,
    pub timeout: Duration,
    pub max_retries: u32,
    pub user_agent: String,
    pub share_page_interval: Duration,
    pub offline_request_gap: Duration,
    /// Override response `data` RSA verifier (defaults to `crypto::rsa_decrypt` using 115's public
    /// key). Tests use this to verify against a locally generated RSA keypair because 115's private
    /// signing key is not available offline. Must never be set in production.
    pub download_data_decrypt: Option<DownloadDataDecryptor>,
}

impl Default for P115ClientConfig {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            endpoints: P115Endpoints::default(),
            paths: None,
            http_client: None,
            max_concurrency: 8,
            min_request_interval: Duration::from_millis(80),
            risk_cooldown: Duration::from_secs(60),
            timeout: Duration::from_secs(20),
            max_retries: 2,
            user_agent: DEFAULT_UA.to_string(),
            share_page_interval: Duration::from_millis(200),
            offline_request_gap: Duration::from_millis(400),
            download_data_decrypt: None,
        }
    }
}

impl P115ClientConfig {
    pub fn with_endpoints(mut self, endpoints: P115Endpoints) -> Self {
        self.endpoints = endpoints;
        self
    }

    pub fn with_paths(mut self, paths: AppPaths) -> Self {
        self.paths = Some(paths);
        self
    }

    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = Some(client);
        self
    }

    pub fn with_min_request_interval(mut self, interval: Duration) -> Self {
        self.min_request_interval = interval;
        self
    }

    pub fn with_risk_cooldown(mut self, cooldown: Duration) -> Self {
        self.risk_cooldown = cooldown;
        self
    }

    pub fn with_max_concurrency(mut self, max: usize) -> Self {
        self.max_concurrency = max;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }
}

pub(crate) struct CachedPlay {
    pub url: DownloadUrl,
    pub expires_at_unix: i64,
}

const RATE_COOLDOWN_STEPS_S: [u64; 4] = [60, 300, 900, 1800];
const WAF_COOLDOWN_STEPS_S: [u64; 3] = [300, 900, 1800];
const STRIKE_RESET_SECS: u64 = 1800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CooldownKind {
    Verify,
    Rate,
    Waf,
}

impl CooldownKind {
    fn reason(self) -> &'static str {
        match self {
            Self::Verify => "需要验证码",
            Self::Rate => "请求过于频繁",
            Self::Waf => "疑似风控拦截",
        }
    }
}

struct CooldownState {
    until: Option<tokio::time::Instant>,
    kind: CooldownKind,
    rate_strikes: u32,
    waf_strikes: u32,
    last_incident: Option<tokio::time::Instant>,
}

impl Default for CooldownState {
    fn default() -> Self {
        Self {
            until: None,
            kind: CooldownKind::Verify,
            rate_strikes: 0,
            waf_strikes: 0,
            last_incident: None,
        }
    }
}

pub(crate) struct ClientInner {
    pub http: reqwest::Client,
    pub endpoints: P115Endpoints,
    pub cookies: RwLock<CookieStore>,
    pub user_agent: RwLock<String>,
    pub semaphore: Semaphore,
    pub rate_interval: Duration,
    pub rate_next: Mutex<tokio::time::Instant>,
    pub risk_cooldown: Duration,
    cooldown: Mutex<CooldownState>,
    pub timeout: Duration,
    pub max_retries: u32,
    pub share_page_interval: Duration,
    pub offline_request_gap: Duration,
    pub stable_kv: StableKv,
    pub sts_cache: tokio::sync::Mutex<Option<StsToken>>,
    pub play_cache: Mutex<HashMap<String, CachedPlay>>,
    pub download_data_decrypt: Option<DownloadDataDecryptor>,
}

#[derive(Clone)]
pub struct P115Client {
    pub(crate) inner: Arc<ClientInner>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadUrl {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub expires_in: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    pub pickcode: String,
}

pub(crate) enum RequestBody {
    Empty,
    Bytes(Vec<u8>),
    FileWhole { path: PathBuf, size: u64 },
}

pub(crate) struct ExecOptions {
    pub with_cookie: bool,
    pub timeout: Option<Duration>,
    pub idempotent: bool,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            with_cookie: true,
            timeout: None,
            idempotent: false,
        }
    }
}

pub(crate) struct HttpResponseData {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponseData {
    pub fn all_headers(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

pub fn now_unix_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn retry_after_duration(headers: &[(String, String)]) -> Option<Duration> {
    let raw = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
        .map(|(_, v)| v.trim())?;
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<f64>()
        && seconds.is_finite()
        && seconds > 0.0
    {
        return Some(Duration::from_secs_f64(seconds.min(86_400.0)));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        let ms = (dt.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_milliseconds();
        if ms > 0 {
            return Some(Duration::from_millis(ms as u64));
        }
    }
    None
}

fn looks_waf_html(body: &[u8]) -> bool {
    let head = &body[..body.len().min(8192)];
    let Ok(text) = std::str::from_utf8(head) else {
        return false;
    };
    let trimmed = text.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    let html = lower.starts_with("<!doctype html")
        || lower.starts_with("<html")
        || lower.starts_with("<head")
        || lower.starts_with("<title")
        || lower.starts_with("<body");
    if !html {
        return false;
    }
    lower.contains("waf")
        || lower.contains("web application firewall")
        || lower.contains("request blocked")
        || trimmed.contains("访问过于频繁")
        || trimmed.contains("请求被拦截")
        || trimmed.contains("访问被阻断")
        || trimmed.contains("安全威胁")
        || trimmed.contains("安全防护")
}

fn parsed_is_frequent_error(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let message_frequent = ["error", "error_msg", "message", "msg"].iter().any(|k| {
        obj.get(*k).and_then(Value::as_str).is_some_and(|s| {
            s.contains("操作过于频繁") || s.contains("操作太频繁") || s.contains("频繁操作")
        })
    });
    if message_frequent {
        return true;
    }
    let code = errcode_of(value).or_else(|| errno_from_check(value));
    matches!(code, Some(590075 | 190044))
}

pub fn expires_in_of_url(url: &str) -> i64 {
    let Ok(parsed) = url::Url::parse(url) else {
        return 0;
    };
    let expiry = parsed
        .query_pairs()
        .find(|(k, _)| k == "t")
        .and_then(|(_, v)| v.parse::<i64>().ok())
        .unwrap_or(0);
    (expiry - now_unix_secs()).max(0)
}

pub(crate) fn expires_at_unix_of_url(url: &str) -> i64 {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "t")
                .and_then(|(_, v)| v.parse::<i64>().ok())
        })
        .unwrap_or_else(|| now_unix_secs() + 3600)
}

impl ClientInner {
    pub(crate) fn trip_cooldown(&self) {
        self.set_cooldown(CooldownKind::Verify, self.risk_cooldown);
    }

    fn set_cooldown(&self, kind: CooldownKind, duration: Duration) {
        let until = tokio::time::Instant::now() + duration;
        if let Ok(mut state) = self.cooldown.lock()
            && state.until.map(|old| old < until).unwrap_or(true)
        {
            state.until = Some(until);
            state.kind = kind;
        }
    }

    fn trip_ladder_cooldown(
        &self,
        kind: CooldownKind,
        steps: &[u64],
        retry_after: Option<Duration>,
    ) {
        let now = tokio::time::Instant::now();
        let Ok(mut state) = self.cooldown.lock() else {
            return;
        };
        if let Some(last) = state.last_incident
            && now.saturating_duration_since(last) > Duration::from_secs(STRIKE_RESET_SECS)
        {
            state.rate_strikes = 0;
            state.waf_strikes = 0;
        }
        state.last_incident = Some(now);
        let strike = match kind {
            CooldownKind::Rate => {
                state.rate_strikes = state.rate_strikes.saturating_add(1);
                state.rate_strikes
            }
            CooldownKind::Waf => {
                state.waf_strikes = state.waf_strikes.saturating_add(1);
                state.waf_strikes
            }
            CooldownKind::Verify => 1,
        };
        let steps = if steps.is_empty() { &[60][..] } else { steps };
        let idx = (strike.saturating_sub(1) as usize).min(steps.len() - 1);
        let mut duration = Duration::from_secs(steps[idx]);
        if let Some(ra) = retry_after.filter(|d| !d.is_zero())
            && ra > duration
        {
            duration = ra;
        }
        let until = now + duration;
        if state.until.map(|old| old < until).unwrap_or(true) {
            state.until = Some(until);
            state.kind = kind;
        }
    }

    pub(crate) fn trip_rate_cooldown(&self, retry_after: Option<Duration>) {
        self.trip_ladder_cooldown(CooldownKind::Rate, &RATE_COOLDOWN_STEPS_S, retry_after);
    }

    pub(crate) fn trip_waf_cooldown(&self, retry_after: Option<Duration>) {
        self.trip_ladder_cooldown(CooldownKind::Waf, &WAF_COOLDOWN_STEPS_S, retry_after);
    }

    pub(crate) fn check_cooldown(&self) -> P115Result<()> {
        let now = tokio::time::Instant::now();
        let active = self.cooldown.lock().ok().and_then(|state| {
            let until = state.until?;
            (until > now).then(|| (state.kind, (until - now).as_secs().max(1)))
        });
        if let Some((kind, secs)) = active {
            return match kind {
                CooldownKind::Verify => Err(P115Error::CircuitOpen {
                    retry_after_secs: secs,
                }),
                CooldownKind::Rate | CooldownKind::Waf => Err(P115Error::RequestLimited {
                    reason: kind.reason().to_string(),
                    retry_after_secs: secs,
                }),
            };
        }
        Ok(())
    }

    pub(crate) async fn throttle(&self) {
        let interval = self.rate_interval;
        if interval.is_zero() {
            return;
        }
        let wait = {
            let now = tokio::time::Instant::now();
            let mut next = match self.rate_next.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let scheduled = (*next).max(now);
            *next = scheduled + interval;
            scheduled.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    fn merge_response_cookies(&self, headers: &[(String, String)], download_endpoint: bool) {
        let set_values: Vec<&str> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.as_str())
            .collect();
        if let Ok(mut jar) = self.cookies.write() {
            for val in set_values {
                if download_endpoint {
                    let Some((name, _)) = val.split(';').next().and_then(|p| p.split_once('='))
                    else {
                        continue;
                    };
                    if !is_account_cookie_name(name) {
                        continue;
                    }
                }
                jar.merge_set_cookie(val);
            }
        }
    }

    pub(crate) fn remaining_cooldown_secs(&self) -> Option<u64> {
        let guard = self.cooldown.lock().ok()?;
        let until = guard.until?;
        let now = tokio::time::Instant::now();
        (until > now).then(|| (until - now).as_secs().max(1))
    }

    pub(crate) fn clear_cooldown(&self) {
        if let Ok(mut guard) = self.cooldown.lock() {
            *guard = CooldownState::default();
        }
    }

    /// Shared HTTP gate for both `P115Client` and the vendored driver. It enforces
    /// cooldown checks, the concurrency semaphore, minimum request interval,
    /// Set-Cookie merging and errno=911 circuit breaking on one `ClientInner`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_gated(
        &self,
        method: Method,
        url: &str,
        query: &[(String, String)],
        extra_headers: &[(String, String)],
        body: RequestBody,
        opts: ExecOptions,
        http_override: Option<&reqwest::Client>,
    ) -> P115Result<HttpResponseData> {
        let full_url = if query.is_empty() {
            url.to_string()
        } else {
            let sep = if url.contains('?') { '&' } else { '?' };
            format!("{url}{sep}{}", python_urlencode(query))
        };
        let max_retries = if opts.idempotent { self.max_retries } else { 0 };
        // 下载授权接口（/files/download 与 /?ct=download&ac=video）下发的文件级 Cookie
        // 不得写入全局账号 CookieStore，避免跨任务/跨账号污染。
        let download_endpoint = ::url::Url::parse(&full_url)
            .map(|u| {
                u.path() == "/files/download"
                    || (u.path() == "/"
                        && u.query_pairs().any(|(k, v)| k == "ct" && v == "download"))
            })
            .unwrap_or(false);
        let timeout = opts.timeout.unwrap_or(self.timeout);
        let http = http_override.unwrap_or(&self.http);
        let has_header = |name: &str| {
            extra_headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(name))
        };
        let default_ua = self
            .user_agent
            .read()
            .map(|ua| ua.clone())
            .unwrap_or_else(|_| DEFAULT_UA.to_string());
        let default_cookie = self
            .cookies
            .read()
            .map(|jar| jar.header_value())
            .unwrap_or_default();

        for attempt in 0..=max_retries {
            self.check_cooldown()?;
            let _permit = self.semaphore.acquire().await.ok();
            self.throttle().await;
            self.check_cooldown()?;

            let mut builder = http.request(method.clone(), &full_url);
            if !has_header("user-agent") {
                builder = builder.header("User-Agent", default_ua.as_str());
            }
            if !has_header("accept") {
                builder =
                    builder.header("Accept", "application/json, text/javascript, */*; q=0.01");
            }
            if opts.with_cookie && !has_header("cookie") && !default_cookie.is_empty() {
                builder = builder.header("Cookie", default_cookie.as_str());
            }
            if !has_header("referer") && opts.with_cookie {
                builder = builder.header("Referer", "https://115.com/");
            }
            if !has_header("accept-language") {
                builder = builder.header("Accept-Language", "zh-CN,zh;q=0.9");
            }
            for (k, v) in extra_headers {
                builder = builder.header(k.as_str(), v.as_str());
            }
            builder = builder.timeout(timeout);

            let req_body = match &body {
                RequestBody::Empty => None,
                RequestBody::Bytes(bytes) => Some(reqwest::Body::from(bytes.clone())),
                RequestBody::FileWhole { path, size } => {
                    let file = tokio::fs::File::open(path).await.map_err(P115Error::Io)?;
                    if !has_header("content-length") {
                        builder = builder.header("Content-Length", size.to_string());
                    }
                    let stream = tokio_util::io::ReaderStream::new(file);
                    Some(reqwest::Body::wrap_stream(stream))
                }
            };
            if let Some(b) = req_body {
                builder = builder.body(b);
            }

            let resp = match builder.send().await {
                Ok(r) => r,
                Err(e) => {
                    if attempt < max_retries {
                        tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                        continue;
                    }
                    return Err(P115Error::from(e));
                }
            };

            let status = resp.status().as_u16();
            let headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();
            if opts.with_cookie {
                self.merge_response_cookies(&headers, download_endpoint);
            }

            if status >= 500 && attempt < max_retries {
                tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                continue;
            }

            match resp.bytes().await {
                Ok(bytes) => {
                    let parsed = serde_json::from_slice::<Value>(&bytes).ok().or_else(|| {
                        content_maybe_decrypt(&bytes)
                            .ok()
                            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    });
                    let retry_after = retry_after_duration(&headers);
                    if status == 429 {
                        self.trip_rate_cooldown(retry_after);
                        let secs = self.remaining_cooldown_secs().unwrap_or(60);
                        return Err(P115Error::RequestLimited {
                            reason: CooldownKind::Rate.reason().to_string(),
                            retry_after_secs: secs,
                        });
                    }
                    if status == 405 || looks_waf_html(&bytes) {
                        self.trip_waf_cooldown(retry_after);
                        let secs = self.remaining_cooldown_secs().unwrap_or(300);
                        return Err(P115Error::RequestLimited {
                            reason: CooldownKind::Waf.reason().to_string(),
                            retry_after_secs: secs,
                        });
                    }
                    if parsed.as_ref().is_some_and(parsed_is_frequent_error) {
                        self.trip_rate_cooldown(retry_after);
                        let secs = self.remaining_cooldown_secs().unwrap_or(60);
                        return Err(P115Error::RequestLimited {
                            reason: CooldownKind::Rate.reason().to_string(),
                            retry_after_secs: secs,
                        });
                    }
                    let code = parsed
                        .as_ref()
                        .and_then(errcode_of)
                        .or_else(|| parsed.as_ref().and_then(errno_from_check));
                    let looks_captcha_html = parsed
                        .as_ref()
                        .and_then(|v| v.get("error"))
                        .and_then(Value::as_str)
                        .map(|s| {
                            let l = s.to_ascii_lowercase();
                            l.contains("captcha") || (s.contains("验证码") && l.contains("911"))
                        })
                        .unwrap_or(false);
                    if code == Some(911) || (status == 403 && looks_captcha_html) {
                        self.trip_cooldown();
                    }
                    return Ok(HttpResponseData {
                        status,
                        headers,
                        body: bytes.to_vec(),
                    });
                }
                Err(_) if attempt < max_retries => {
                    tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                    continue;
                }
                Err(e) => return Err(P115Error::from(e)),
            }
        }
        Err(P115Error::Network("请求重试后仍失败".to_string()))
    }
}

impl P115Client {
    pub fn new(cookie: &str) -> P115Result<Self> {
        Self::with_config(P115ClientConfig {
            cookie: cookie.to_string(),
            ..Default::default()
        })
    }

    pub fn from_core(core: &CoreState, cookie: &str) -> P115Result<Self> {
        let http = core.http.client(HttpClientOptions::default());
        Self::with_config(P115ClientConfig {
            cookie: cookie.to_string(),
            paths: Some(core.paths.clone()),
            http_client: Some(http),
            ..Default::default()
        })
    }

    pub fn with_config(config: P115ClientConfig) -> P115Result<Self> {
        let http = match config.http_client {
            Some(c) => c,
            None => reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::limited(5))
                .connect_timeout(Duration::from_secs(10))
                .timeout(config.timeout.max(Duration::from_secs(1)))
                .build()
                .map_err(|e| P115Error::Network(e.without_url().to_string()))?,
        };
        let stable_kv = match &config.paths {
            Some(paths) => StableKv::from_paths(paths),
            None => StableKv::in_memory(),
        };
        let max_concurrency = config.max_concurrency.max(1);
        Ok(Self {
            inner: Arc::new(ClientInner {
                http,
                endpoints: config.endpoints,
                cookies: RwLock::new(CookieStore::new(&config.cookie)),
                user_agent: RwLock::new(config.user_agent),
                semaphore: Semaphore::new(max_concurrency),
                rate_interval: config.min_request_interval,
                rate_next: Mutex::new(tokio::time::Instant::now()),
                risk_cooldown: config.risk_cooldown,
                cooldown: Mutex::new(CooldownState::default()),
                timeout: config.timeout,
                max_retries: config.max_retries,
                share_page_interval: config.share_page_interval,
                offline_request_gap: config.offline_request_gap,
                stable_kv,
                sts_cache: tokio::sync::Mutex::new(None),
                play_cache: Mutex::new(HashMap::new()),
                download_data_decrypt: config.download_data_decrypt,
            }),
        })
    }

    pub fn endpoints(&self) -> &P115Endpoints {
        &self.inner.endpoints
    }

    /// Vendored driver client sharing this client's HTTP pool, cookie jar and
    /// rate-limit / concurrency / 911 circuit-breaker state.
    pub fn vendor(&self) -> crate::vendor115::client::Client {
        crate::vendor115::client::Client::from_p115(self)
    }

    pub fn stable_kv(&self) -> &StableKv {
        &self.inner.stable_kv
    }

    pub fn set_cookie(&self, cookie: &str) {
        if let Ok(mut jar) = self.inner.cookies.write() {
            jar.set_from_str(cookie);
        }
        if let Ok(mut cache) = self.inner.play_cache.lock() {
            cache.clear();
        }
    }

    pub fn cookie_string(&self) -> String {
        self.inner
            .cookies
            .read()
            .map(|jar| jar.header_value())
            .unwrap_or_default()
    }

    pub fn cookies_map(&self) -> BTreeMap<String, String> {
        self.inner
            .cookies
            .read()
            .map(|jar| jar.to_map())
            .unwrap_or_default()
    }

    pub fn cookie_value(&self, key: &str) -> String {
        cookie_part_fn(&self.cookie_string(), key)
    }

    pub fn uid(&self) -> String {
        extract_uid(&self.cookie_string())
    }

    pub fn user_id(&self) -> P115Result<String> {
        let uid = self.uid();
        if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
            return Err(P115Error::message(
                "Cookie 缺少有效 UID（需含数字 UID 才能上传/获取下载链接）",
            ));
        }
        Ok(uid)
    }

    /// 离线批量任务间隔（对齐 Python `REQUEST_GAP_S`），可通过 `P115ClientConfig` 注入加速测试。
    pub fn offline_request_gap(&self) -> std::time::Duration {
        self.inner.offline_request_gap
    }

    pub fn user_agent(&self) -> String {
        self.inner
            .user_agent
            .read()
            .map(|ua| ua.clone())
            .unwrap_or_else(|_| DEFAULT_UA.to_string())
    }

    pub fn set_user_agent(&self, ua: &str) {
        if let Ok(mut slot) = self.inner.user_agent.write() {
            *slot = ua.to_string();
        }
    }

    pub fn cooldown_remaining_secs(&self) -> Option<u64> {
        self.inner.remaining_cooldown_secs()
    }

    pub fn clear_cooldown(&self) {
        self.inner.clear_cooldown();
    }

    pub(crate) fn trip_cooldown(&self) {
        self.inner.trip_cooldown();
    }

    pub(crate) async fn execute(
        &self,
        method: Method,
        url: &str,
        query: &[(String, String)],
        extra_headers: &[(String, String)],
        body: RequestBody,
        opts: ExecOptions,
    ) -> P115Result<HttpResponseData> {
        self.inner
            .execute_gated(method, url, query, extra_headers, body, opts, None)
            .await
    }

    /// Send request and decode JSON (supports plain JSON and `content_maybe_decrypt` ECDH/LZ4).
    pub(crate) async fn request_json_value(
        &self,
        method: Method,
        url: &str,
        query: &[(String, String)],
        body: RequestBody,
        extra_headers: &[(String, String)],
        timeout: Option<Duration>,
    ) -> P115Result<(Value, HttpResponseData)> {
        let idempotent = method == Method::GET || method == Method::HEAD;
        let resp = self
            .execute(
                method,
                url,
                query,
                extra_headers,
                body,
                ExecOptions {
                    with_cookie: true,
                    timeout,
                    idempotent,
                },
            )
            .await?;

        let parsed = serde_json::from_slice::<Value>(&resp.body)
            .ok()
            .or_else(|| {
                content_maybe_decrypt(&resp.body)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            })
            .unwrap_or_else(|| non_json_value(resp.status, &resp.body));

        let code = errcode_of(&parsed).or_else(|| errno_from_check(&parsed));
        let looks_captcha_html = parsed
            .get("error")
            .and_then(Value::as_str)
            .map(|s| {
                let l = s.to_ascii_lowercase();
                l.contains("captcha") || (s.contains("验证码") && l.contains("911"))
            })
            .unwrap_or(false);
        if code == Some(911) || (resp.status == 403 && looks_captcha_html) {
            self.trip_cooldown();
        }

        Ok((parsed, resp))
    }

    pub async fn get_json(&self, url: &str, query: &[(String, String)]) -> P115Result<Value> {
        let (value, _) = self
            .request_json_value(Method::GET, url, query, RequestBody::Empty, &[], None)
            .await?;
        Ok(value)
    }

    pub async fn post_form_json(
        &self,
        url: &str,
        query: &[(String, String)],
        form: &[(String, String)],
        extra_headers: &[(String, String)],
    ) -> P115Result<Value> {
        let mut headers = extra_headers.to_vec();
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded; charset=UTF-8".to_string(),
            ));
        }
        let body = if form.is_empty() {
            RequestBody::Empty
        } else {
            RequestBody::Bytes(python_urlencode(form).into_bytes())
        };
        let (value, _) = self
            .request_json_value(Method::POST, url, query, body, &headers, None)
            .await?;
        Ok(value)
    }

    pub(crate) async fn get_checked(
        &self,
        url: &str,
        query: &[(String, String)],
        fallback: &str,
    ) -> P115Result<Value> {
        let value = self.get_json(url, query).await?;
        check_response(&value, fallback)?;
        Ok(value)
    }

    pub async fn normalize_pickcode(&self, value: &str) -> P115Result<String> {
        let v = value.trim();
        if v.is_empty() {
            return Ok(String::new());
        }
        let first = v.chars().next().unwrap_or('0');
        if matches!(first, 'a'..='f') && crate::pickcode::is_valid_pickcode(v).unwrap_or(false) {
            return Ok(v.to_string());
        }
        if v.chars().all(|c| c.is_ascii_digit()) {
            let sp = self.pickcode_stable_point().await?;
            return Ok(crate::pickcode::to_pickcode(v, &sp, "")?);
        }
        Ok(v.to_string())
    }

    pub async fn upload_info(&self) -> P115Result<Value> {
        let url = P115Endpoints::join(&self.inner.endpoints.webapi, "/files/uploadinfo");
        self.get_checked(&url, &[], "获取上传信息失败").await
    }

    /// Python `P115Client.user_key`: KV lookup by UID, else `files/uploadinfo` `userkey`.
    pub async fn user_key(&self) -> P115Result<String> {
        let uid = self.user_id()?;
        if let Some(k) = self.inner.stable_kv.get_user_key(&uid).await {
            return Ok(k);
        }
        let info = self.upload_info().await?;
        let key = info
            .get("userkey")
            .and_then(Value::as_str)
            .or_else(|| {
                info.get("data")
                    .and_then(|d| d.get("userkey"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .to_string();
        if key.is_empty() {
            return Err(P115Error::message("uploadinfo 未返回 userkey"));
        }
        self.inner.stable_kv.set_user_key(&uid, &key).await
    }

    /// Python `P115Client.pickcode_stable_point`: KV lookup, else read root file `pc`.
    pub async fn pickcode_stable_point(&self) -> P115Result<String> {
        let uid = self.user_id()?;
        if let Some(p) = self.inner.stable_kv.get_stable_point(&uid).await
            && !p.is_empty()
        {
            return Ok(p);
        }
        let url = P115Endpoints::join(&self.inner.endpoints.webapi, "/files");
        let query = vec![
            ("cid".to_string(), "0".to_string()),
            ("show_dir".to_string(), "1".to_string()),
            ("limit".to_string(), "1".to_string()),
            ("aid".to_string(), "1".to_string()),
        ];
        let resp = self
            .get_checked(&url, &query, "获取 pickcode 不动点失败")
            .await?;
        let pc = resp
            .get("data")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("pc"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if pc.is_empty() {
            if let Some(sp) = self.inner.stable_kv.get_stable_point(&uid).await {
                return Ok(sp);
            }
            return Err(P115Error::message(
                "根目录为空且未缓存 pickcode 不动点，无法构造提取码",
            ));
        }
        self.inner.stable_kv.set_stable_point(&uid, pc).await
    }
}
