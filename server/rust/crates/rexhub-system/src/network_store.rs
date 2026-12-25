use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use rexhub_core::CoreState;

pub const GITHUB_MIRROR_PRESETS: [(&str, &str); 6] = [
    ("", "不使用镜像（直连 GitHub）"),
    ("https://ghfast.top", "ghfast.top"),
    ("https://gh-proxy.com", "gh-proxy.com"),
    ("https://ghproxy.net", "ghproxy.net"),
    ("https://github.moeyy.xyz", "github.moeyy.xyz"),
    ("https://gh.llkk.cc", "gh.llkk.cc"),
];

pub const DEFAULT_GITHUB_API: &str = "https://api.github.com";

fn is_mirror_allowed(url: &str) -> bool {
    GITHUB_MIRROR_PRESETS.iter().any(|(u, _)| *u == url)
}

pub fn network_json_path(core: &CoreState) -> PathBuf {
    core.paths.network_json_path()
}

/// Equivalent to `network_store._read()` (only the 4 canonical keys, defaults applied).
pub fn read_network_json(value: Option<Value>) -> Map<String, Value> {
    let raw = value.filter(|v| v.is_object());
    let obj = raw.as_ref().and_then(Value::as_object);
    let proxy = obj
        .and_then(|o| o.get("proxy"))
        .filter(|p| p.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mirror_raw = obj
        .and_then(|o| o.get("github_mirror"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let mirror_trim = mirror_raw.trim_end_matches('/').to_string();
    let mirror = if is_mirror_allowed(&mirror_trim) {
        mirror_trim
    } else {
        String::new()
    };
    let api_raw = obj
        .and_then(|o| o.get("github_api"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let api_trim = api_raw.trim_end_matches('/').to_string();
    let api = if is_valid_http_url(&api_trim) {
        api_trim
    } else {
        DEFAULT_GITHUB_API.to_string()
    };
    let token = truncate_token(
        obj.and_then(|o| o.get("github_token"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim(),
    );
    let mut out = Map::new();
    out.insert("proxy".into(), proxy);
    out.insert("github_mirror".into(), Value::String(mirror));
    out.insert("github_api".into(), Value::String(api));
    out.insert("github_token".into(), Value::String(token));
    out
}

fn truncate_token(s: &str) -> String {
    s.chars().take(500).collect()
}

fn is_valid_http_url(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    match url::Url::parse(value) {
        Ok(u) => {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().map(|h| !h.is_empty()).unwrap_or(false)
        }
        Err(_) => false,
    }
}

fn http_url_or_err(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let stripped = trimmed.trim_end_matches('/');
    if is_valid_http_url(stripped) {
        Ok(stripped.to_string())
    } else {
        Err("请填写 http(s) 开头的完整地址".to_string())
    }
}

/// Validate and compute the next `network.json` payload (`network_store.save_github`).
/// Returns `Err(message)` without writing anything on validation failure.
pub fn plan_github_save(
    current: Option<Value>,
    api_url: Option<&str>,
    token: Option<&str>,
    mirror: Option<&str>,
) -> Result<Map<String, Value>, String> {
    let mut data = read_network_json(current);
    if let Some(api) = api_url {
        let raw = api.trim();
        let next = if raw.is_empty() {
            String::new()
        } else {
            http_url_or_err(raw)?
        };
        data.insert("github_api".into(), Value::String(next));
    }
    if let Some(tok) = token {
        let t = tok.trim();
        if !t.is_empty() {
            data.insert("github_token".into(), Value::String(truncate_token(t)));
        }
    }
    if let Some(m) = mirror {
        let next = m.trim().trim_end_matches('/');
        if !is_mirror_allowed(next) {
            return Err("请选择列表中的 GitHub 加速镜像".to_string());
        }
        data.insert("github_mirror".into(), Value::String(next.to_string()));
    }
    // Python `_write` serializes `_read()` shape; if github_api became "" keep "" on disk
    // (`_read()` maps it back to DEFAULT_GITHUB_API on subsequent reads).
    Ok(data)
}

pub async fn save_github(
    core: &CoreState,
    api_url: Option<&str>,
    token: Option<&str>,
    mirror: Option<&str>,
) -> Result<(), String> {
    // Validation errors depend only on inputs; pre-validate so closure cannot fail and clobber file.
    plan_github_save(None, api_url, token, mirror)?;
    let path = network_json_path(core);
    let api_owned = api_url.map(str::to_string);
    let token_owned = token.map(str::to_string);
    let mirror_owned = mirror.map(str::to_string);
    core.json
        .update_value(&path, json!({}), move |cur| {
            let fallback = read_network_json(Some(cur.clone()));
            match plan_github_save(
                Some(cur),
                api_owned.as_deref(),
                token_owned.as_deref(),
                mirror_owned.as_deref(),
            ) {
                Ok(map) => Value::Object(map),
                Err(_) => Value::Object(fallback),
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn github_api(core: &CoreState) -> String {
    let path: &Path = &network_json_path(core);
    let m = read_network_json(core.json.read_value(path));
    m.get("github_api")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_GITHUB_API)
        .to_string()
}

pub fn github_token(core: &CoreState) -> String {
    let path: &Path = &network_json_path(core);
    let m = read_network_json(core.json.read_value(path));
    m.get("github_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub fn github_headers(core: &CoreState) -> Vec<(axum::http::HeaderName, axum::http::HeaderValue)> {
    let token = github_token(core);
    if token.is_empty() {
        return Vec::new();
    }
    match axum::http::HeaderValue::from_str(&format!("Bearer {token}")) {
        Ok(v) => vec![(axum::http::header::AUTHORIZATION, v)],
        Err(_) => Vec::new(),
    }
}

pub const GITHUB_HOSTS: [&str; 4] = [
    "github.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
];

pub fn rewrite_github_with_mirror(mirror: &str, url: &str) -> String {
    let mirror = mirror.trim().trim_end_matches('/');
    if mirror.is_empty() {
        return url.to_string();
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if !matches!(parsed.scheme(), "http" | "https") || !GITHUB_HOSTS.contains(&host.as_str()) {
        return url.to_string();
    }
    format!("{mirror}/{url}")
}

pub fn rewrite_github_url(core: &CoreState, url: &str) -> String {
    let gh = github_settings(core);
    let mirror = gh.get("mirror").and_then(Value::as_str).unwrap_or("");
    rewrite_github_with_mirror(mirror, url)
}

pub fn github_settings(core: &CoreState) -> Value {
    let path = network_json_path(core);
    let m = read_network_json(core.json.read_value(&path));
    let presets: Vec<Value> = GITHUB_MIRROR_PRESETS
        .iter()
        .map(|(url, label)| json!({ "url": url, "label": label }))
        .collect();
    json!({
        "api_url": m.get("github_api").and_then(Value::as_str).unwrap_or(DEFAULT_GITHUB_API),
        "token_set": m.get("github_token").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false),
        "mirror": m.get("github_mirror").and_then(Value::as_str).unwrap_or(""),
        "mirror_presets": presets,
    })
}

#[cfg(test)]
mod github_mirror_tests {
    use super::rewrite_github_with_mirror;

    #[test]
    fn github_mirror_rewrites_only_allowlisted_github_hosts() {
        let m = "https://ghfast.top/";
        assert_eq!(
            rewrite_github_with_mirror(m, "https://raw.githubusercontent.com/a/b/HEAD/i.png"),
            "https://ghfast.top/https://raw.githubusercontent.com/a/b/HEAD/i.png"
        );
        assert_eq!(
            rewrite_github_with_mirror(m, "https://github.com/a/b"),
            "https://ghfast.top/https://github.com/a/b"
        );
        assert_eq!(
            rewrite_github_with_mirror(m, "http://127.0.0.1:9999/raw/x.png"),
            "http://127.0.0.1:9999/raw/x.png"
        );
        assert_eq!(
            rewrite_github_with_mirror(m, "https://cdn.jsdelivr.net/gh/a/b/i.png"),
            "https://cdn.jsdelivr.net/gh/a/b/i.png"
        );
        assert_eq!(
            rewrite_github_with_mirror("", "https://github.com/a/b"),
            "https://github.com/a/b"
        );
    }
}
