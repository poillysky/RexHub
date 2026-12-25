use std::collections::HashSet;

use serde_json::Value;

use crate::P115Client;
use crate::cookies::extract_uid;
use crate::errno::{errcode_of, human_error};
use crate::error::{P115Error, P115Result};
use crate::pickcode::to_id;

pub const SHARE_SNAP_LIMIT: u64 = 100;
pub const SHARE_MAX_PAGES: usize = 50;

fn num_opt(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}

fn id_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn is_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

impl P115Client {
    /// `GET {webapi}/share/shareinfo` (`p115client.share_info`).
    pub async fn share_info(&self, share_code: &str) -> P115Result<Value> {
        let value =
            crate::vendor115::driver::share::share_info_raw(&self.vendor(), share_code).await?;
        crate::errno::check_response(&value, "获取分享信息失败")?;
        Ok(value)
    }

    /// `GET {webapi}/share/snap` single page of a share's files (`app/p115/share.py::_fetch_share_snap`).
    pub async fn share_list(
        &self,
        share_code: &str,
        receive_code: &str,
        cid: &str,
        offset: u64,
        limit: u64,
    ) -> P115Result<Value> {
        let referer = self.share_referer(share_code, receive_code);
        let value = crate::vendor115::driver::share::share_snap_raw(
            &self.vendor(),
            share_code,
            receive_code,
            cid,
            offset,
            limit,
            &referer,
        )
        .await?;
        crate::errno::check_response(&value, "读取分享内容失败")?;
        Ok(value)
    }

    /// `GET {webapi}/share/slist` — list the current account's own shares.
    pub async fn share_slist(&self, offset: u64, limit: u64) -> P115Result<Value> {
        let value =
            crate::vendor115::driver::share::share_slist_raw(&self.vendor(), offset, limit).await?;
        crate::errno::check_response(&value, "获取分享列表失败")?;
        Ok(value)
    }

    /// Full root pagination of `pan115._share_file_ids`:
    /// page size 100, max 50 pages, `share_page_interval` (default 200ms) sleep between pages,
    /// dedupe by file/folder id, `offset += len(items)` and stop on short page or `count` reached.
    pub async fn share_file_ids(
        &self,
        share_code: &str,
        receive_code: &str,
    ) -> P115Result<Vec<String>> {
        let mut ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut offset: u64 = 0;

        for page_no in 0..SHARE_MAX_PAGES {
            if page_no > 0 && !self.inner.share_page_interval.is_zero() {
                tokio::time::sleep(self.inner.share_page_interval).await;
            }
            let snap = self
                .share_list(share_code, receive_code, "0", offset, SHARE_SNAP_LIMIT)
                .await?;
            let data = snap.get("data").cloned().unwrap_or(Value::Null);
            let items: Vec<Value> = if let Some(obj) = data.as_object() {
                obj.get("list")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            } else if let Some(arr) = data.as_array() {
                arr.clone()
            } else {
                Vec::new()
            };
            if items.is_empty() {
                break;
            }
            let total = num_opt(data.get("count")).or_else(|| num_opt(data.get("total")));

            for item in &items {
                if !item.is_object() {
                    continue;
                }
                let raw_fid = if is_truthy(item.get("fid")) {
                    id_str(item.get("fid"))
                } else {
                    id_str(item.get("file_id"))
                };
                let folder = id_str(item.get("cid"));
                let value = if !raw_fid.is_empty() && raw_fid != "0" {
                    raw_fid
                } else if !folder.is_empty() && folder != "0" {
                    folder
                } else {
                    String::new()
                };
                if !value.is_empty() && seen.insert(value.clone()) {
                    ids.push(value);
                }
            }

            offset += items.len() as u64;
            let short_page = (items.len() as u64) < SHARE_SNAP_LIMIT;
            let reached_total = total.is_some_and(|t| offset as i64 >= t);
            if short_page || reached_total {
                break;
            }
        }
        Ok(ids)
    }

    /// Receive (`转存`) a share into `target_cid` (`pan115.save_to_drive` / `share.py::_post_share_receive`).
    /// When `file_ids` is empty, fetches all root file/folder ids via [`Self::share_file_ids`].
    pub async fn share_save(
        &self,
        share_code: &str,
        receive_code: &str,
        file_ids: &[String],
        target_cid: &str,
    ) -> P115Result<Value> {
        let ids: Vec<String> = if file_ids.is_empty() {
            self.share_file_ids(share_code, receive_code).await?
        } else {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for id in file_ids {
                let t = id.trim();
                if !t.is_empty() && seen.insert(t.to_string()) {
                    out.push(t.to_string());
                }
            }
            out
        };
        if ids.is_empty() {
            return Err(P115Error::message("分享内容为空或已失效"));
        }
        let uid = extract_uid(&self.cookie_string());
        if uid.is_empty() {
            return Err(P115Error::message("Cookie 缺少 UID"));
        }
        let cid_trim = target_cid.trim();
        let cid = if cid_trim.is_empty() || cid_trim == "0" {
            "0".to_string()
        } else if cid_trim.chars().all(|c| c.is_ascii_digit()) {
            cid_trim
                .parse::<u64>()
                .map(|n| n.to_string())
                .unwrap_or_else(|_| cid_trim.to_string())
        } else {
            to_id(cid_trim)
                .map(|n| n.to_string())
                .map_err(|_| P115Error::message("网盘目录无效"))?
        };

        let form = [
            ("user_id".to_string(), uid),
            ("share_code".to_string(), share_code.to_string()),
            ("receive_code".to_string(), receive_code.to_string()),
            ("file_id".to_string(), ids.join(",")),
            ("cid".to_string(), cid),
        ];
        let referer = self.share_referer(share_code, receive_code);
        let value = crate::vendor115::driver::share::share_receive_form_raw(
            &self.vendor(),
            &form,
            &referer,
        )
        .await?;
        if is_truthy(value.get("state")) {
            return Ok(value);
        }
        let err = human_error(&value, "分享转存失败");
        if err.contains("无需重复接收") || err.contains("已经接收") || err.contains("已接收")
        {
            return Ok(value);
        }
        if errcode_of(&value).is_some_and(|c| crate::errno::is_soft_ok_code(c) && c != 0) {
            return Ok(value);
        }
        Err(P115Error::api(errcode_of(&value), err, value))
    }

    fn share_referer(&self, share_code: &str, receive_code: &str) -> String {
        let host_base = self.endpoints().lixian.trim_end_matches('/');
        format!("{host_base}/s/{share_code}?password={receive_code}&")
    }
}
