//! 动态 115 iOS User-Agent（对应 Python `pan115._ios_user_agent`，1 小时缓存 + 版本接口拉取 + 回退）。

use std::sync::{LazyLock, Mutex};

use serde_json::Value;

use crate::client::P115Client;
use crate::endpoints::P115Endpoints;

const FALLBACK_VERSION: &str = "36.2.20";
const CACHE_TTL_SECS: f64 = 3600.0;

static UA_CACHE: LazyLock<Mutex<(f64, String)>> =
    LazyLock::new(|| Mutex::new((0.0, String::new())));

pub fn build_ios_ua(version: &str) -> String {
    format!(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 115wangpan_ios/{version}"
    )
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl P115Client {
    /// 获取动态 iOS UA：优先读取 1h 缓存，其次通过统一风控闸门请求 `getMultiVer`，失败回退固定版本。
    pub async fn ios_user_agent(&self) -> String {
        let now = now_secs();
        if let Ok(cache) = UA_CACHE.lock()
            && !cache.1.is_empty()
            && now - cache.0 < CACHE_TTL_SECS
        {
            return cache.1.clone();
        }

        let mut version = FALLBACK_VERSION.to_string();
        let url = P115Endpoints::join(&self.endpoints().appversion, "/1.0/web/1.0/api/getMultiVer");
        if let Ok(resp) = self.get_json(&url, &[]).await
            && let Some(v) = resp
                .get("data")
                .and_then(|d| d.get("115wangpan_iOS"))
                .and_then(|d| d.get("version_code"))
                .and_then(|v| match v {
                    Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
        {
            version = v;
        }
        let ua = build_ios_ua(&version);
        if let Ok(mut cache) = UA_CACHE.lock() {
            *cache = (now, ua.clone());
        }
        ua
    }
}
