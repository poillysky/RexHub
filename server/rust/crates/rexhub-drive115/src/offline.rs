use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::P115Client;
use crate::cookies::extract_uid;
use crate::endpoints::P115Endpoints;
use crate::errno::{errcode_of, human_error, is_add_ok, is_task_ok};
use crate::error::{P115Error, P115Result};

pub const OFFLINE_BATCH_LIMIT: usize = 15;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OfflineSign {
    pub sign: String,
    pub time: String,
    pub quota: Option<i64>,
    pub quota_total: Option<i64>,
    pub space_remain: Option<f64>,
    pub raw: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OfflineFailure {
    pub url: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OfflineAddResult {
    pub ok: bool,
    pub added: usize,
    pub failed: Vec<OfflineFailure>,
    pub info_hashes: Vec<String>,
    pub message: String,
}

fn num_i64(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if v.is_boolean() || v.is_null() {
        return None;
    }
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}

fn val_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn contains_any_lower(text: &str, keywords: &[&str]) -> bool {
    let lower = text.to_lowercase();
    keywords.iter().any(|kw| lower.contains(&kw.to_lowercase()))
}

fn clean_urls(urls: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in urls {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let lower = s.to_lowercase();
        let ok_scheme = ["magnet:", "ed2k://", "https://", "http://", "ftp://"]
            .iter()
            .any(|p| lower.starts_with(p));
        if !ok_scheme || lower.contains("115cdn.com/s/") || lower.contains("115.com/s/") {
            continue;
        }
        if seen.insert(s.to_string()) {
            out.push(s.to_string());
        }
    }
    out
}

fn hashes_from_urls(urls: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in urls {
        let lower = u.to_lowercase();
        let mut found = String::new();
        if lower.starts_with("ed2k://") {
            let parts: Vec<&str> = u.split('|').collect();
            if parts.len() >= 5 {
                let cand = parts[4].trim();
                if cand.len() == 32 && cand.chars().all(|c| c.is_ascii_hexdigit()) {
                    found = cand.to_lowercase();
                }
            }
        } else if lower.starts_with("magnet:")
            && let Some(pos) = lower.find("xt=urn:btih:")
        {
            let tail = &u[pos + "xt=urn:btih:".len()..];
            let token: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if token.len() == 40 || token.len() == 32 {
                found = token.to_lowercase();
            }
        }
        if !found.is_empty() && !out.contains(&found) {
            out.push(found);
        }
    }
    out
}

fn collect_info_hashes(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::String(s) => {
            let t = s.trim();
            if (t.len() == 32 || t.len() == 40) && t.chars().all(|c| c.is_ascii_hexdigit()) {
                let low = t.to_lowercase();
                if !out.contains(&low) {
                    out.push(low);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_info_hashes(item, out);
            }
        }
        Value::Object(map) => {
            for k in ["info_hash", "infoHash", "hash"] {
                if let Some(Value::String(h)) = map.get(k)
                    && h.len() >= 32
                {
                    let low = h.trim().to_lowercase();
                    if !out.contains(&low) {
                        out.push(low);
                    }
                }
            }
            for k in ["result", "data"] {
                if let Some(child) = map.get(k) {
                    collect_info_hashes(child, out);
                }
            }
        }
        _ => {}
    }
}

struct AddAttempt {
    ok: bool,
    message: String,
    per_url: Vec<OfflineFailure>,
    raw: Value,
}

impl P115Client {
    /// `app/p115/client.py::fetch_offline_sign` (`GET {lixian}/?ct=offline&ac=space`).
    pub async fn offline_sign(&self) -> P115Result<OfflineSign> {
        let url = P115Endpoints::join(&self.endpoints().lixian, "/");
        let query = [
            ("ct".to_string(), "offline".to_string()),
            ("ac".to_string(), "space".to_string()),
        ];
        let referer = format!(
            "{}/web/lixian/",
            self.endpoints().lixian.trim_end_matches('/')
        );
        let headers = [("Referer".to_string(), referer)];
        let (value, _) = self
            .request_json_value(
                reqwest::Method::GET,
                &url,
                &query,
                crate::client::RequestBody::Empty,
                &headers,
                None,
            )
            .await?;
        if !value.is_object() {
            return Err(P115Error::message("获取离线签名失败"));
        }
        let sign = val_string(value.get("sign"));
        let time = val_string(value.get("time"));
        let state_false = value.get("state") == Some(&Value::Bool(false));
        let errno_nonzero = errcode_of(&value).is_some_and(|c| c != 0)
            || num_i64(value.get("errno")).is_some_and(|c| c != 0);
        if state_false || (sign.is_empty() && errno_nonzero) {
            return Err(P115Error::api(
                errcode_of(&value),
                human_error(&value, "获取离线签名失败（Cookie 可能过期）"),
                value,
            ));
        }
        if sign.is_empty() || time.is_empty() {
            return Err(P115Error::message(human_error(
                &value,
                "离线签名为空，请重新登录 115 复制 Cookie",
            )));
        }
        let inner = value.get("data").filter(|d| d.is_object());
        let quota = inner
            .and_then(|d| num_i64(d.get("count")))
            .or_else(|| num_i64(value.get("quota")));
        let quota_total = inner
            .and_then(|d| num_i64(d.get("size")))
            .or_else(|| num_i64(value.get("quota_total")))
            .or_else(|| num_i64(value.get("total")));
        let space_remain = value.get("data").and_then(Value::as_f64);
        Ok(OfflineSign {
            sign,
            time,
            quota,
            quota_total,
            space_remain,
            raw: value,
        })
    }

    /// Add magnet/ed2k/http links to offline tasks (`app/p115/offline.py::add_offline_tasks`).
    pub async fn offline_add(&self, urls: &[String], pid: &str) -> P115Result<OfflineAddResult> {
        let cleaned = clean_urls(urls);
        if cleaned.is_empty() {
            return Err(P115Error::message("没有可转存的磁力/ED2K/HTTP 链接"));
        }
        let cid = if pid.trim().is_empty() {
            "0".to_string()
        } else {
            pid.trim().to_string()
        };
        let sign: Option<OfflineSign> = match self.offline_sign().await {
            Ok(s) => Some(s),
            Err(e) => {
                let msg = e.to_string();
                if contains_any_lower(
                    &msg,
                    &["Cookie", "过期", "签名", "验证码", "911", "登录", "凭证"],
                ) {
                    return Err(e);
                }
                None
            }
        };

        let mut failed: Vec<OfflineFailure> = Vec::new();
        let mut info_hashes: Vec<String> = Vec::new();
        let mut added: usize = 0;

        let chunks: Vec<&[String]> = cleaned.chunks(OFFLINE_BATCH_LIMIT).collect();
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            if chunk_idx > 0 && !self.inner.offline_request_gap.is_zero() {
                tokio::time::sleep(self.inner.offline_request_gap).await;
            }
            let attempt = self.add_url_chunk(chunk, &cid, sign.as_ref()).await;
            match attempt {
                Ok(a) if a.ok => {
                    collect_info_hashes(&a.raw, &mut info_hashes);
                    added += chunk.len().saturating_sub(a.per_url.len());
                    failed.extend(a.per_url);
                }
                _ if chunk.len() == 1 => {
                    let msg = attempt.map(|a| a.message).unwrap_or_else(|e| e.to_string());
                    failed.push(OfflineFailure {
                        url: chunk[0].clone(),
                        message: if msg.is_empty() {
                            "添加失败".into()
                        } else {
                            msg
                        },
                    });
                }
                _ => {
                    for one in chunk.iter() {
                        if !self.inner.offline_request_gap.is_zero() {
                            tokio::time::sleep(self.inner.offline_request_gap).await;
                        }
                        match self
                            .add_url_chunk(std::slice::from_ref(one), &cid, sign.as_ref())
                            .await
                        {
                            Ok(a) if a.ok => {
                                collect_info_hashes(&a.raw, &mut info_hashes);
                                added += 1;
                            }
                            Ok(a) => failed.push(OfflineFailure {
                                url: one.clone(),
                                message: if a.message.is_empty() {
                                    "添加失败".into()
                                } else {
                                    a.message
                                },
                            }),
                            Err(e) => failed.push(OfflineFailure {
                                url: one.clone(),
                                message: e.to_string(),
                            }),
                        }
                    }
                }
            }
        }

        for h in hashes_from_urls(&cleaned) {
            if !info_hashes.contains(&h) {
                info_hashes.push(h);
            }
        }

        let ok = added > 0;
        let message = if ok {
            if failed.is_empty() {
                format!("已转存 {added} 条到 115 云下载")
            } else if failed.iter().any(|f| f.message.contains("已存在")) {
                format!("已提交 {added} 条（部分任务已存在）· 失败 {}", failed.len())
            } else {
                format!(
                    "转存完成：成功 {added} · 失败 {}（例：{}）",
                    failed.len(),
                    failed[0].message
                )
            }
        } else {
            failed
                .first()
                .map(|f| f.message.clone())
                .unwrap_or_else(|| "转存失败".to_string())
        };

        Ok(OfflineAddResult {
            ok,
            added,
            failed,
            info_hashes,
            message,
        })
    }

    async fn add_url_chunk(
        &self,
        urls: &[String],
        cid: &str,
        sign: Option<&OfflineSign>,
    ) -> P115Result<AddAttempt> {
        if let Some(sign) = sign {
            let primary = self.add_via_lixian(urls, cid, sign).await;
            match &primary {
                Ok(a) if a.ok => return primary,
                Ok(a) => {
                    if contains_any_lower(
                        &a.message,
                        &[
                            "签名",
                            "Cookie",
                            "过期",
                            "验证码",
                            "911",
                            "配额",
                            "空间不足",
                        ],
                    ) {
                        return primary;
                    }
                }
                Err(_) => {
                    // Fall back to clouddownload endpoint just like `offline.py`.
                }
            }
        }
        self.add_via_clouddownload(urls, cid).await
    }

    async fn add_via_lixian(
        &self,
        urls: &[String],
        cid: &str,
        sign: &OfflineSign,
    ) -> P115Result<AddAttempt> {
        let uid = extract_uid(&self.cookie_string());
        let multi = urls.len() > 1;
        let ac = if multi {
            "add_task_urls"
        } else {
            "add_task_url"
        };
        let query = [
            ("ct".to_string(), "lixian".to_string()),
            ("ac".to_string(), ac.to_string()),
        ];
        let mut form = vec![
            ("uid".to_string(), uid),
            ("sign".to_string(), sign.sign.clone()),
            ("time".to_string(), sign.time.clone()),
            ("wp_path_id".to_string(), cid.to_string()),
        ];
        if multi {
            for (i, u) in urls.iter().enumerate() {
                form.push((format!("url[{i}]"), u.clone()));
            }
        } else if let Some(first) = urls.first() {
            form.push(("url".to_string(), first.clone()));
        }
        let referer = format!(
            "{}/web/lixian/",
            self.endpoints().lixian.trim_end_matches('/')
        );
        let headers = [("Referer".to_string(), referer)];
        let url = P115Endpoints::join(&self.endpoints().lixian, "/web/lixian/");
        let data = self.post_form_json(&url, &query, &form, &headers).await?;
        Ok(lixian_add_result(&data, urls))
    }

    async fn add_via_clouddownload(&self, urls: &[String], cid: &str) -> P115Result<AddAttempt> {
        let multi = urls.len() > 1;
        let ac = if multi {
            "add_task_urls"
        } else {
            "add_task_url"
        };
        let mut form = vec![
            ("ac".to_string(), ac.to_string()),
            ("wp_path_id".to_string(), cid.to_string()),
        ];
        if multi {
            for (i, u) in urls.iter().enumerate() {
                form.push((format!("url[{i}]"), u.clone()));
            }
        } else if let Some(first) = urls.first() {
            form.push(("url".to_string(), first.clone()));
        }
        let url = P115Endpoints::join(&self.endpoints().clouddownload, "/web/");
        let data = self.post_form_json(&url, &[], &form, &[]).await?;
        let ok = is_add_ok(&data);
        let message = if ok {
            if multi {
                format!("已提交 {} 条到云下载", urls.len())
            } else {
                "已加入云下载".to_string()
            }
        } else {
            human_error(&data, "clouddownload 添加失败")
        };
        Ok(AddAttempt {
            ok,
            message,
            per_url: Vec::new(),
            raw: data,
        })
    }

    /// Offline task list (`GET {lixian}/web/lixian/?ct=lixian&ac=task_lists`, `offline.py::fetch_task_lists_once`).
    pub async fn offline_list(&self, page: u64, page_size: u64) -> P115Result<Value> {
        let value = crate::vendor115::driver::offline::task_lists_lixian_raw(
            &self.vendor(),
            page,
            page_size,
        )
        .await?;
        if value.get("state") == Some(&Value::Bool(false)) {
            return Err(P115Error::api(
                errcode_of(&value),
                human_error(&value, "获取云转存任务列表失败"),
                value,
            ));
        }
        Ok(value)
    }

    /// Delete offline tasks by `info_hash` (`hash[i]` form fields).
    pub async fn offline_delete(&self, info_hashes: &[String]) -> P115Result<Value> {
        let hashes: Vec<&str> = info_hashes
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if hashes.is_empty() {
            return Err(P115Error::message("任务已失效，请刷新后重试"));
        }
        let mut form: Vec<(String, String)> = hashes
            .iter()
            .enumerate()
            .map(|(i, h)| (format!("hash[{i}]"), (*h).to_string()))
            .collect();
        let vendor = self.vendor();
        let primary = crate::vendor115::driver::offline::task_del_lixian_raw(&vendor, &form).await;
        if let Ok(p) = &primary
            && is_task_ok(p)
        {
            return Ok(p.clone());
        }
        let msg = primary
            .as_ref()
            .map(|p| human_error(p, "删除离线任务失败"))
            .unwrap_or_else(|e| e.to_string());
        if contains_any_lower(&msg, &["Cookie", "过期", "验证码", "911", "登录", "凭证"]) {
            return Err(P115Error::message(msg));
        }
        form.push(("ac".to_string(), "task_del".to_string()));
        let fb = crate::vendor115::driver::offline::task_del_cloud_raw(&vendor, &form).await?;
        if is_task_ok(&fb) {
            Ok(fb)
        } else {
            Err(P115Error::api(
                errcode_of(&fb),
                human_error(&fb, "删除离线任务失败"),
                fb,
            ))
        }
    }

    /// Clear offline tasks by mode: `"done"` (flag 0), `"all"` (flag 1), `"failed"` (flag 2).
    pub async fn offline_clear(&self, mode: &str) -> P115Result<Value> {
        let key = mode.trim().to_lowercase();
        let flag = match key.as_str() {
            "done" => 0,
            "all" => 1,
            "failed" => 2,
            _ => {
                return Err(P115Error::message(
                    "清理类型无效（支持 done / failed / all）",
                ));
            }
        };
        let vendor = self.vendor();
        let mut result =
            crate::vendor115::driver::offline::task_clear_lixian_raw(&vendor, flag).await?;
        if is_task_ok(&result) {
            if let Some(obj) = result.as_object_mut() {
                obj.insert("mode".to_string(), Value::String(key.clone()));
                obj.insert("flag".to_string(), json!(flag));
            }
            return Ok(result);
        }
        let msg = human_error(&result, "lixian 清理失败");
        if contains_any_lower(&msg, &["Cookie", "过期", "验证码", "911", "登录", "凭证"]) {
            return Err(P115Error::api(errcode_of(&result), msg, result));
        }
        let mut fb = crate::vendor115::driver::offline::task_clear_cloud_raw(&vendor, flag).await?;
        if !is_task_ok(&fb) {
            return Err(P115Error::api(
                errcode_of(&fb),
                human_error(&fb, "lixian 清理失败"),
                fb,
            ));
        }
        if let Some(obj) = fb.as_object_mut() {
            obj.insert("mode".to_string(), Value::String(key));
            obj.insert("flag".to_string(), json!(flag));
        }
        Ok(fb)
    }
}

fn lixian_add_result(data: &Value, urls: &[String]) -> AddAttempt {
    if is_add_ok(data) {
        let mut per_url = Vec::new();
        if let Some(rows) = data.get("result").and_then(Value::as_array) {
            for (i, row) in rows.iter().enumerate() {
                if !row.is_object() {
                    continue;
                }
                let u = {
                    let s = val_string(row.get("url"));
                    if s.is_empty() {
                        urls.get(i).cloned().unwrap_or_default()
                    } else {
                        s
                    }
                };
                let row_code = errcode_of(row);
                if row_code == Some(10008) {
                    continue;
                }
                let has_err_msg = row
                    .get("error_msg")
                    .map(|v| match v {
                        Value::String(s) => !s.trim().is_empty(),
                        Value::Null => false,
                        other => !other.is_null(),
                    })
                    .unwrap_or(false);
                let failed_state = row.get("state") == Some(&Value::Bool(false))
                    && val_string(row.get("info_hash")).is_empty();
                if has_err_msg || failed_state {
                    per_url.push(OfflineFailure {
                        url: u,
                        message: human_error(row, "添加失败"),
                    });
                }
            }
        }
        if !per_url.is_empty() && per_url.len() >= urls.len() {
            let msg = per_url[0].message.clone();
            return AddAttempt {
                ok: false,
                message: msg,
                per_url,
                raw: data.clone(),
            };
        }
        let code = errcode_of(data);
        let message = if code == Some(10008) {
            "云下载任务已存在".to_string()
        } else if urls.len() > 1 {
            format!("已提交 {} 条到云下载", urls.len())
        } else {
            "已加入云下载".to_string()
        };
        return AddAttempt {
            ok: true,
            message,
            per_url,
            raw: data.clone(),
        };
    }
    AddAttempt {
        ok: false,
        message: human_error(data, "lixian 添加失败"),
        per_url: Vec::new(),
        raw: data.clone(),
    }
}
