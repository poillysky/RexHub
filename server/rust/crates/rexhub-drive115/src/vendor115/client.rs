//! HTTP/config facade for the vendored driver. Every request is executed by
//! `crate::client::ClientInner::execute_gated` on the shared `P115Client` state.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::client::{ClientInner, ExecOptions, P115ClientConfig, RequestBody};
use crate::endpoints::P115Endpoints;
use crate::error::{P115Error, P115Result};

use super::driver::UA;

#[derive(Clone)]
pub struct Client {
    pub http: reqwest::Client,
    pub cfg: Arc<Config>,
    pub(crate) core: Option<Arc<ClientInner>>,
    pub base_override: Option<String>,
    pub(crate) endpoint_map: Vec<(String, String)>,
}

impl Client {
    pub fn new(cookie: &str) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::limited(5))
            .user_agent(UA)
            .build()
            .expect("failed to build HTTP client");
        let p115 = crate::P115Client::with_config(P115ClientConfig {
            cookie: cookie.to_string(),
            http_client: Some(http.clone()),
            timeout: Duration::from_secs(60),
            user_agent: UA.to_string(),
            ..Default::default()
        })
        .expect("failed to build shared risk-gate client");
        let out = Self::from_inner(Arc::clone(&p115.inner), http);
        out.set_cookie(cookie);
        out
    }

    pub(crate) fn from_p115(p115: &crate::P115Client) -> Self {
        Self::from_inner(Arc::clone(&p115.inner), p115.inner.http.clone())
    }

    fn from_inner(core: Arc<ClientInner>, http: reqwest::Client) -> Self {
        let cookie = core
            .cookies
            .read()
            .map(|jar| jar.header_value())
            .unwrap_or_default();
        let mut cfg = Config::default();
        cfg.set_cookie(&cookie);
        let endpoints = &core.endpoints;
        let default_endpoints = P115Endpoints::default();
        let base_override = (endpoints != &default_endpoints)
            .then(|| endpoints.webapi.trim_end_matches('/').to_string());
        let endpoint_map = vec![
            (
                "https://webapi.115.com".into(),
                endpoints.webapi.trim_end_matches('/').to_string(),
            ),
            (
                "http://webapi.115.com".into(),
                endpoints.webapi.trim_end_matches('/').to_string(),
            ),
            (
                "https://proapi.115.com".into(),
                endpoints.proapi.trim_end_matches('/').to_string(),
            ),
            (
                "https://uplb.115.com".into(),
                endpoints.uplb.trim_end_matches('/').to_string(),
            ),
            (
                "https://qrcodeapi.115.com".into(),
                endpoints.qrcode.trim_end_matches('/').to_string(),
            ),
            (
                "https://passportapi.115.com".into(),
                endpoints.passport.trim_end_matches('/').to_string(),
            ),
            (
                "https://clouddownload.115.com".into(),
                endpoints.clouddownload.trim_end_matches('/').to_string(),
            ),
            (
                "https://my.115.com".into(),
                endpoints.my.trim_end_matches('/').to_string(),
            ),
            (
                "https://115.com".into(),
                endpoints.lixian.trim_end_matches('/').to_string(),
            ),
            (
                "https://points.115.com".into(),
                endpoints.webapi.trim_end_matches('/').to_string(),
            ),
            (
                "http://oss-cn-shenzhen.aliyuncs.com".into(),
                endpoints.oss_endpoint.trim_end_matches('/').to_string(),
            ),
            (
                "https://oss-cn-shenzhen.aliyuncs.com".into(),
                endpoints.oss_endpoint.trim_end_matches('/').to_string(),
            ),
        ];
        Self {
            http,
            cfg: Arc::new(cfg),
            core: Some(core),
            base_override,
            endpoint_map,
        }
    }

    pub fn set_cookie(&self, cookie: &str) {
        if let Ok(mut g) = self.cfg.data.write() {
            *g = cookie_config_value(cookie);
        }
        if let Some(core) = &self.core
            && let Ok(mut jar) = core.cookies.write()
        {
            jar.set_from_str(cookie);
        }
    }

    pub fn get(&self, url: impl AsRef<str>) -> VendorBuilder {
        self.request(Method::GET, url.as_ref())
    }

    pub fn post(&self, url: impl AsRef<str>) -> VendorBuilder {
        self.request(Method::POST, url.as_ref())
    }

    pub fn request(&self, method: Method, url: &str) -> VendorBuilder {
        self.builder_on(&self.http, method, url)
    }

    pub(crate) fn builder_on(
        &self,
        http: &reqwest::Client,
        method: Method,
        url: &str,
    ) -> VendorBuilder {
        let resolved = self.resolve_url(url);
        VendorBuilder {
            builder: http.request(method, resolved),
            http_client: http.clone(),
            core: self.core.clone(),
            with_cookie: true,
        }
    }

    pub(crate) fn resolve_url(&self, url: &str) -> String {
        for (from, to) in &self.endpoint_map {
            if let Some(rest) = strip_base_prefix(url, from) {
                return format!("{}{rest}", to.trim_end_matches('/'));
            }
        }
        if let Some(base) = self.base_override.as_deref()
            && let Some(rest) = url_after_origin(url)
        {
            return format!("{}{rest}", base.trim_end_matches('/'));
        }
        url.to_string()
    }
}

fn strip_base_prefix<'a>(url: &'a str, base: &str) -> Option<&'a str> {
    let rest = url.strip_prefix(base)?;
    if rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') {
        Some(rest)
    } else {
        None
    }
}

fn url_after_origin(url: &str) -> Option<&str> {
    let (_, after_scheme) = url.split_once("://")?;
    match after_scheme.find(['/', '?']) {
        Some(pos) => Some(&after_scheme[pos..]),
        None => Some(""),
    }
}

fn cookie_config_value(cookie: &str) -> Value {
    json!({
        "settings_115": [{
            "name": "115",
            "cookies": cookie,
            "status": true,
        }]
    })
}

/// Drop-in replacement for the small reqwest::RequestBuilder surface used by
/// driver115. It extracts the finalized request and sends it via `ClientInner`.
pub struct VendorBuilder {
    builder: reqwest::RequestBuilder,
    http_client: reqwest::Client,
    core: Option<Arc<ClientInner>>,
    with_cookie: bool,
}

impl VendorBuilder {
    pub fn header(mut self, key: &str, value: impl AsRef<str>) -> Self {
        self.builder = self.builder.header(key, value.as_ref());
        self
    }

    pub fn query<T: Serialize + ?Sized>(mut self, query: &T) -> Self {
        self.builder = self.builder.query(query);
        self
    }

    pub fn form<T: Serialize + ?Sized>(mut self, form: &T) -> Self {
        self.builder = self.builder.form(form);
        self
    }

    pub fn json<T: Serialize + ?Sized>(mut self, json: &T) -> Self {
        self.builder = self.builder.json(json);
        self
    }

    pub fn bearer_auth<T: std::fmt::Display>(mut self, token: T) -> Self {
        self.builder = self.builder.bearer_auth(token);
        self
    }

    pub fn multipart(mut self, form: reqwest::multipart::Form) -> Self {
        self.builder = self.builder.multipart(form);
        self
    }

    pub fn body<T: Into<reqwest::Body>>(mut self, body: T) -> Self {
        self.builder = self.builder.body(body);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.builder = self.builder.timeout(timeout);
        self
    }

    pub fn with_cookie(mut self, with_cookie: bool) -> Self {
        self.with_cookie = with_cookie;
        self
    }

    pub async fn send(self) -> P115Result<VendorResponse> {
        let core = self
            .core
            .ok_or_else(|| P115Error::Message("vendor115 客户端未绑定统一风控核心".to_string()))?;
        let req = self.builder.build().map_err(P115Error::from)?;
        let method = req.method().clone();
        let url = req.url().to_string();
        let timeout = req.timeout().copied();
        let headers: Vec<(String, String)> = req
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let body = match req.body() {
            None => RequestBody::Empty,
            Some(b) => {
                let bytes = b.as_bytes().ok_or_else(|| {
                    P115Error::Message("vendor115 仅支持内存缓冲请求体".to_string())
                })?;
                if bytes.is_empty() {
                    RequestBody::Empty
                } else {
                    RequestBody::Bytes(bytes.to_vec())
                }
            }
        };
        let idempotent = method == Method::GET || method == Method::HEAD;
        let data = core
            .execute_gated(
                method,
                &url,
                &[],
                &headers,
                body,
                ExecOptions {
                    with_cookie: self.with_cookie,
                    timeout,
                    idempotent,
                },
                Some(&self.http_client),
            )
            .await?;
        Ok(VendorResponse::from_data(
            data.status,
            &data.headers,
            data.body,
        ))
    }
}

pub struct VendorResponse {
    status: StatusCode,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
}

impl VendorResponse {
    fn from_data(status: u16, raw_headers: &[(String, String)], body: Vec<u8>) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        for (k, v) in raw_headers {
            if let (Ok(name), Ok(value)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                headers.append(name, value);
            }
        }
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            headers,
            body,
        }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &reqwest::header::HeaderMap {
        &self.headers
    }

    pub async fn text(self) -> std::io::Result<String> {
        Ok(String::from_utf8_lossy(&self.body).into_owned())
    }

    pub async fn bytes(self) -> std::io::Result<Vec<u8>> {
        Ok(self.body)
    }
}

#[derive(Debug, Default)]
pub struct Config {
    pub(crate) data: RwLock<Value>,
}

impl Config {
    fn set_cookie(&mut self, cookie: &str) {
        self.data = RwLock::new(cookie_config_value(cookie));
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.data.read().ok()?.get(key).cloned()
    }

    pub fn update<F>(&self, f: F) -> super::error::Result<()>
    where
        F: FnOnce(&mut Value),
    {
        let mut g = self
            .data
            .write()
            .map_err(|_| super::error::Error::Config("配置锁已损坏".to_string()))?;
        f(&mut g);
        Ok(())
    }
}
