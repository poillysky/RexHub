//! 离线转存批量任务（逐行对齐 Python `app/p115/offline.py` 的 `add_offline_tasks` 与回退链）。
//! 与 `p115` 的其它网络接口一样，所有 HTTP 都经过 `P115Client` 风控限速闸门与 Cookie 合并更新。

use std::collections::HashSet;

use regex::Regex;
use serde_json::{Value, json};

use crate::client::P115Client;
use crate::errno::{errcode_of, human_error, is_soft_ok_code};
use crate::error::P115Result;

const BATCH_LIMIT: usize = 15;

static LINK_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"(?i)^(magnet:|ed2k://|https?://|ftp://)").unwrap());
static SIGN_FATAL_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"(?i)Cookie|过期|签名|验证码|911|登录|凭证").unwrap());
static NO_FALLBACK_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"(?i)签名|Cookie|过期|验证码|911|配额|空间不足").unwrap()
});
static HASH32_40_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"(?i)^[a-f0-9]{32,40}$").unwrap());
static ED2K_HASH_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"(?i)^[a-f0-9]{32}$").unwrap());
static MAGNET_BT_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"(?i)xt=urn:btih:([a-f0-9]{40}|[a-z2-7]{32})").unwrap()
});

pub fn collect_info_hashes(raw: &Value) -> Vec<String> {
    fn dig(node: &Value, out: &mut Vec<String>, seen: &mut HashSet<String>) {
        match node {
            Value::Null => {}
            Value::String(s) => {
                if HASH32_40_RE.is_match(s) {
                    let low = s.to_lowercase();
                    if seen.insert(low.clone()) {
                        out.push(low);
                    }
                }
            }
            Value::Array(arr) => {
                for x in arr {
                    dig(x, out, seen);
                }
            }
            Value::Object(o) => {
                let h = o
                    .get("info_hash")
                    .filter(|v| !v.is_null())
                    .or_else(|| o.get("infoHash").filter(|v| !v.is_null()))
                    .or_else(|| o.get("hash").filter(|v| !v.is_null()));
                if let Some(Value::String(s)) = h
                    && s.chars().count() >= 32
                {
                    let low = s.to_lowercase();
                    if seen.insert(low.clone()) {
                        out.push(low);
                    }
                }
                if let Some(r) = o.get("result") {
                    dig(r, out, seen);
                }
                if let Some(d) = o.get("data") {
                    dig(d, out, seen);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    dig(raw, &mut out, &mut seen);
    out
}

pub fn hashes_from_offline_urls(urls: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in urls {
        let u = raw.trim();
        if u.is_empty() {
            continue;
        }
        let low = u.to_lowercase();
        let mut h = String::new();
        if low.starts_with("ed2k://") {
            let parts: Vec<&str> = u.split('|').collect();
            if parts.len() >= 5 {
                let cand = parts[4].trim();
                if ED2K_HASH_RE.is_match(cand) {
                    h = cand.to_lowercase();
                }
            }
        } else if low.starts_with("magnet:")
            && let Some(c) = MAGNET_BT_RE.captures(u).and_then(|c| c.get(1))
        {
            h = c.as_str().to_lowercase();
        }
        if !h.is_empty() && seen.insert(h.clone()) {
            out.push(h);
        }
    }
    out
}

fn is_add_ok(data: &Value) -> bool {
    if !data.is_object() {
        return false;
    }
    let code = errcode_of(data);
    if let Some(c) = code
        && c != 0
        && is_soft_ok_code(c)
    {
        return true;
    }
    if data.get("state").and_then(Value::as_bool) == Some(true)
        || data.get("state").and_then(Value::as_i64) == Some(1)
    {
        return true;
    }
    if code == Some(0) {
        return true;
    }
    if data
        .get("info_hash")
        .map(|v| !v.is_null() && !(v.is_string() && v.as_str() == Some("")))
        .unwrap_or(false)
        || (data
            .get("data")
            .and_then(|d| d.get("info_hash"))
            .map(|v| !v.is_null())
            .unwrap_or(false))
    {
        return true;
    }
    if let Some(rows) = data.get("result").and_then(Value::as_array) {
        for row in rows {
            if !row.is_object() {
                continue;
            }
            let rc = errcode_of(row);
            if let Some(c) = rc
                && c != 0
                && is_soft_ok_code(c)
            {
                return true;
            }
            let truthy_str = |k: &str| -> bool {
                match row.get(k) {
                    Some(Value::String(s)) => !s.is_empty(),
                    Some(Value::Null) | None => false,
                    Some(v) => v.as_bool().unwrap_or(true),
                }
            };
            if row.get("state").and_then(Value::as_bool) == Some(true)
                || rc == Some(0)
                || truthy_str("info_hash")
                || (!truthy_str("error_msg") && !truthy_str("error"))
            {
                return true;
            }
        }
    }
    false
}

struct ChunkAttempt {
    ok: bool,
    message: String,
    raw: Value,
    per_url: Vec<Value>,
}

async fn add_via_lixian(
    client: &P115Client,
    urls: &[String],
    folder_cid: &str,
    sign: &Value,
) -> P115Result<ChunkAttempt> {
    let uid = client.uid();
    let mut body: Vec<(String, String)> = vec![
        ("uid".into(), uid),
        (
            "sign".into(),
            sign.get("sign")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        (
            "time".into(),
            sign.get("time")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default(),
        ),
        (
            "wp_path_id".into(),
            if folder_cid.is_empty() {
                "0".into()
            } else {
                folder_cid.to_string()
            },
        ),
    ];
    let multi = urls.len() > 1;
    let ac = if multi {
        "add_task_urls"
    } else {
        "add_task_url"
    };
    let base = client.endpoints().lixian.trim_end_matches('/');
    let endpoint = format!("{base}/web/lixian/?ct=lixian&ac={ac}");
    if multi {
        for (i, u) in urls.iter().enumerate() {
            body.push((format!("url[{i}]"), u.clone()));
        }
    } else if let Some(u) = urls.first() {
        body.push(("url".into(), u.clone()));
    }
    let referer = format!("{base}/web/lixian/");
    let extra = [("Referer".to_string(), referer)];
    let data = client.post_form_json(&endpoint, &[], &body, &extra).await?;

    if is_add_ok(&data) {
        let mut per_url: Vec<Value> = Vec::new();
        if let Some(rows) = data.get("result").and_then(Value::as_array) {
            for (i, row) in rows.iter().enumerate() {
                if !row.is_object() {
                    continue;
                }
                let u = row
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| urls.get(i).cloned())
                    .unwrap_or_default();
                let rc = errcode_of(row);
                if let Some(c) = rc
                    && c != 0
                    && is_soft_ok_code(c)
                {
                    continue;
                }
                let has_err_msg = row
                    .get("error_msg")
                    .map(|v| !v.is_null() && !(v.is_string() && v.as_str() == Some("")))
                    .unwrap_or(false);
                let state_false_no_hash = row.get("state").and_then(Value::as_bool) == Some(false)
                    && row
                        .get("info_hash")
                        .map(|v| v.is_null() || v.as_str() == Some(""))
                        .unwrap_or(true);
                if has_err_msg || state_false_no_hash {
                    per_url.push(json!({"url": u, "message": human_error(row, "添加失败")}));
                }
            }
        }
        if !per_url.is_empty() && per_url.len() >= urls.len() {
            let msg = per_url[0]
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("添加失败")
                .to_string();
            return Ok(ChunkAttempt {
                ok: false,
                message: msg,
                raw: data,
                per_url,
            });
        }
        let ok_msg = if errcode_of(&data) == Some(10008) {
            "云下载任务已存在".to_string()
        } else if multi {
            format!("已提交 {} 条到云下载", urls.len())
        } else {
            "已加入云下载".to_string()
        };
        return Ok(ChunkAttempt {
            ok: true,
            message: ok_msg,
            raw: data,
            per_url,
        });
    }
    Ok(ChunkAttempt {
        ok: false,
        message: human_error(&data, "lixian 添加失败"),
        raw: data,
        per_url: Vec::new(),
    })
}

async fn add_via_clouddownload(
    client: &P115Client,
    urls: &[String],
    folder_cid: &str,
) -> P115Result<ChunkAttempt> {
    let multi = urls.len() > 1;
    let ac = if multi {
        "add_task_urls"
    } else {
        "add_task_url"
    };
    let mut body: Vec<(String, String)> = vec![
        ("ac".into(), ac.to_string()),
        (
            "wp_path_id".into(),
            if folder_cid.is_empty() {
                "0".into()
            } else {
                folder_cid.to_string()
            },
        ),
    ];
    if multi {
        for (i, u) in urls.iter().enumerate() {
            body.push((format!("url[{i}]"), u.clone()));
        }
    } else if let Some(u) = urls.first() {
        body.push(("url".into(), u.clone()));
    }
    let base = client.endpoints().clouddownload.trim_end_matches('/');
    let url = format!("{base}/web/");
    let referer = format!("{}/", client.endpoints().lixian.trim_end_matches('/'));
    let extra = [("Referer".to_string(), referer)];
    let data = client.post_form_json(&url, &[], &body, &extra).await?;
    if is_add_ok(&data) {
        let msg = if multi {
            format!("已提交 {} 条到云下载", urls.len())
        } else {
            "已加入云下载".to_string()
        };
        return Ok(ChunkAttempt {
            ok: true,
            message: msg,
            raw: data,
            per_url: Vec::new(),
        });
    }
    Ok(ChunkAttempt {
        ok: false,
        message: human_error(&data, "clouddownload 添加失败"),
        raw: data,
        per_url: Vec::new(),
    })
}

async fn add_url_chunk(
    client: &P115Client,
    urls: &[String],
    folder_cid: &str,
    sign: Option<&Value>,
) -> P115Result<ChunkAttempt> {
    if let Some(sign) = sign {
        match add_via_lixian(client, urls, folder_cid, sign).await {
            Ok(primary) => {
                if primary.ok || NO_FALLBACK_RE.is_match(&primary.message) {
                    return Ok(primary);
                }
            }
            Err(e) => {
                // 与 Python 对齐：传输异常不被当成可回退业务失败直接吞掉，返回 Err 让外层整批失败
                return Err(e);
            }
        }
    }
    add_via_clouddownload(client, urls, folder_cid).await
}

impl P115Client {
    /// 离线转存批量任务（返回与 Python `add_offline_tasks` 同构的 dict）。
    pub async fn offline_add_tasks(&self, urls: &[String], folder_cid: &str) -> Value {
        if let Some(bad) = crate::cookies::require_cookie_parts(&self.cookie_string()) {
            return json!({"ok": false, "message": bad, "added": 0, "failed": []});
        }

        let mut cleaned: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for raw in urls {
            let s = raw.trim();
            if s.is_empty() || !LINK_RE.is_match(s) {
                continue;
            }
            let low = s.to_lowercase();
            if low.contains("115cdn.com/s/") || low.contains("115.com/s/") {
                continue;
            }
            if seen.insert(s.to_string()) {
                cleaned.push(s.to_string());
            }
        }
        if cleaned.is_empty() {
            return json!({"ok": false, "message": "没有可转存的磁力/ED2K/HTTP 链接", "added": 0, "failed": []});
        }

        let cid = {
            let t = folder_cid.trim();
            if t.is_empty() { "0" } else { t }
        };
        let mut sign_value: Option<Value> = None;
        let mut sign_msg = String::new();
        let space_url = format!(
            "{}/?ct=offline&ac=space",
            self.endpoints().lixian.trim_end_matches('/')
        );
        match self.get_json(&space_url, &[]).await {
            Ok(data) => {
                let state_false = data.get("state").and_then(Value::as_bool) == Some(false);
                let no_sign_and_errno = data
                    .get("sign")
                    .map(|v| v.is_null() || v.as_str() == Some(""))
                    .unwrap_or(true)
                    && errcode_of(&data).is_some_and(|c| c != 0);
                if state_false || no_sign_and_errno {
                    sign_msg = human_error(&data, "获取离线签名失败（Cookie 可能过期）");
                } else {
                    let sign = data
                        .get("sign")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let time_str = match data.get("time") {
                        Some(Value::String(s)) => s.trim().to_string(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => String::new(),
                    };
                    if sign.is_empty() || time_str.is_empty() {
                        sign_msg = human_error(&data, "离线签名为空，请重新登录 115 复制 Cookie");
                    } else {
                        sign_value = Some(json!({"sign": sign, "time": time_str}));
                    }
                }
            }
            Err(e) => {
                sign_msg = e.to_string();
                if sign_msg.is_empty() {
                    sign_msg = "获取离线签名失败".into();
                }
            }
        }

        let sign_ok = sign_value.is_some();
        let sign: Option<Value> = sign_value;
        if !sign_ok && SIGN_FATAL_RE.is_match(&sign_msg) {
            return json!({
                "ok": false,
                "message": if sign_msg.is_empty() { "获取离线签名失败（Cookie 可能过期，请到设置重新粘贴）".to_string() } else { sign_msg.clone() },
                "added": 0,
                "failed": [],
                "infoHashes": [],
            });
        }

        let mut failed: Vec<Value> = Vec::new();
        let mut info_hashes: Vec<String> = Vec::new();
        let mut added: i64 = 0;
        let gap = self.inner.offline_request_gap;

        for (chunk_idx, chunk) in cleaned.chunks(BATCH_LIMIT).enumerate() {
            let offset = chunk_idx * BATCH_LIMIT;
            let res = add_url_chunk(self, chunk, cid, sign.as_ref()).await;
            match res {
                Ok(attempt) if attempt.ok => {
                    for h in collect_info_hashes(&attempt.raw) {
                        if !info_hashes.contains(&h) {
                            info_hashes.push(h);
                        }
                    }
                    let chunk_failed_len = attempt.per_url.len();
                    added += chunk.len() as i64 - chunk_failed_len as i64;
                    failed.extend(attempt.per_url);
                }
                Ok(attempt) => {
                    if chunk.len() == 1 {
                        failed.push(json!({"url": chunk[0], "message": if attempt.message.is_empty() { "添加失败".to_string() } else { attempt.message }}));
                    } else {
                        for url in chunk {
                            match add_url_chunk(self, std::slice::from_ref(url), cid, sign.as_ref()).await {
                                Ok(one) if one.ok => {
                                    added += 1;
                                    for h in collect_info_hashes(&one.raw) {
                                        if !info_hashes.contains(&h) {
                                            info_hashes.push(h);
                                        }
                                    }
                                }
                                Ok(one) => failed.push(json!({"url": url, "message": if one.message.is_empty() { "添加失败".to_string() } else { one.message }})),
                                Err(e) => failed.push(json!({"url": url, "message": e.to_string()})),
                            }
                            tokio::time::sleep(gap).await;
                        }
                    }
                }
                Err(e) => {
                    for url in chunk {
                        failed.push(json!({"url": url, "message": e.to_string()}));
                    }
                }
            }
            if offset + BATCH_LIMIT < cleaned.len() {
                tokio::time::sleep(gap).await;
            }
        }

        for h in hashes_from_offline_urls(&cleaned) {
            if !info_hashes.contains(&h) {
                info_hashes.push(h);
            }
        }

        if added > 0 {
            let soft = failed.iter().any(|f| {
                f.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .contains("已存在")
            });
            let message = if failed.is_empty() {
                format!("已转存 {added} 条到 115 云下载")
            } else if soft {
                format!("已提交 {added} 条（部分任务已存在）· 失败 {}", failed.len())
            } else {
                let example = failed[0]
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                format!(
                    "转存完成：成功 {added} · 失败 {}（例：{example}）",
                    failed.len()
                )
            };
            return json!({
                "ok": true,
                "message": message,
                "added": added,
                "failed": failed,
                "infoHashes": info_hashes,
            });
        }

        let msg = failed
            .first()
            .and_then(|f| f.get("message").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                if !sign_ok && !sign_msg.is_empty() {
                    Some(sign_msg.clone())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "转存失败".to_string());
        json!({
            "ok": false,
            "message": msg,
            "added": 0,
            "failed": failed,
            "infoHashes": info_hashes,
        })
    }
}
