use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::P115Client;
use crate::client::{
    DownloadUrl, ExecOptions, PLAY_URL_EXPIRE_MARGIN_SECS, RequestBody, expires_at_unix_of_url,
    expires_in_of_url, now_unix_secs,
};
use crate::cookies::{extract_uid, is_account_cookie_name, set_cookie_pair};
use crate::crypto::{
    content_maybe_decrypt, ecdh_aes_encrypt, ecdh_encode_token, python_urlencode, rsa_decrypt,
    rsa_encrypt,
};
use crate::endpoints::P115Endpoints;
use crate::errno::{check_response, human_error};
use crate::error::{P115Error, P115Result};
use crate::pickcode::{to_id, to_pickcode};

/// 直链缓存条数上限，防止长期运行时 HashMap 无限增长。
const PLAY_CACHE_MAX: usize = 256;

#[derive(Clone, Debug)]
pub struct ListFilesOptions {
    pub offset: u64,
    pub limit: u64,
    pub show_dir: u8,
    pub order: String,
    pub asc: u8,
    pub aid: u32,
    pub extra_query: Vec<(String, String)>,
}

impl Default for ListFilesOptions {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: 200,
            show_dir: 1,
            order: "user_ptime".to_string(),
            asc: 0,
            aid: 1,
            extra_query: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileItem {
    pub id: String,
    pub cid: Option<String>,
    pub fid: Option<String>,
    pub pid: String,
    pub aid: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub pickcode: String,
    pub sha1: String,
    pub updated_at: i64,
    /// Full original item dictionary (`fid/pid/aid/n/s/pc/u/fc/isf/...` preserved).
    pub raw: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileList {
    pub cid: String,
    pub offset: u64,
    pub total: u64,
    pub count: u64,
    pub items: Vec<FileItem>,
    /// Full original response dictionary (`data`, `count`, `path`, etc.).
    pub raw: Value,
}

fn num_i64(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<f64>().ok().map(|f| f as i64);
    }
    None
}

fn num_u64(v: Option<&Value>) -> Option<u64> {
    num_i64(v).map(|n| n.max(0) as u64)
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn pid_number_str(pid: &str) -> P115Result<String> {
    let t = pid.trim();
    if t.is_empty() || t == "0" {
        return Ok("0".to_string());
    }
    let n = to_id(t)?;
    if n < num_bigint::BigInt::from(0) {
        return Err(P115Error::message("网盘目录无效"));
    }
    Ok(n.to_string())
}

impl P115Client {
    pub async fn list_files(
        &self,
        path_or_pid: &str,
        offset: u64,
        limit: u64,
    ) -> P115Result<FileList> {
        self.list_files_with(
            path_or_pid,
            ListFilesOptions {
                offset,
                limit: if limit == 0 { 200 } else { limit },
                ..Default::default()
            },
        )
        .await
    }

    pub async fn list_files_with(
        &self,
        path_or_pid: &str,
        opts: ListFilesOptions,
    ) -> P115Result<FileList> {
        let raw_cid = path_or_pid.trim();
        let cid = if raw_cid.is_empty() {
            "0".to_string()
        } else if raw_cid.chars().all(|c| c.is_ascii_digit()) {
            raw_cid.to_string()
        } else {
            to_id(raw_cid)
                .map(|n| n.to_string())
                .unwrap_or_else(|_| raw_cid.to_string())
        };
        let limit = opts.limit.clamp(1, 1150);
        let mut query = vec![
            ("aid".to_string(), opts.aid.to_string()),
            ("cid".to_string(), cid.clone()),
            ("offset".to_string(), opts.offset.to_string()),
            ("limit".to_string(), limit.to_string()),
            ("show_dir".to_string(), opts.show_dir.to_string()),
            ("count_folders".to_string(), "1".to_string()),
            ("format".to_string(), "json".to_string()),
        ];
        if !opts.order.is_empty() {
            query.push(("o".to_string(), opts.order.clone()));
        }
        query.push(("asc".to_string(), opts.asc.to_string()));
        query.push(("custom_order".to_string(), "2".to_string()));
        for (k, v) in &opts.extra_query {
            if let Some(slot) = query.iter_mut().find(|(qk, _)| qk == k) {
                slot.1 = v.clone();
            } else {
                query.push((k.clone(), v.clone()));
            }
        }

        let value = crate::vendor115::driver::manage::list_page_raw(&self.vendor(), &query).await?;
        check_response(&value, "获取文件列表失败")?;
        let items_raw = value
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut items = Vec::with_capacity(items_raw.len());
        for raw in &items_raw {
            if !raw.is_object() {
                continue;
            }
            let name = val_str(raw.get("n"));
            if name.is_empty() {
                continue;
            }
            let fid = val_str(raw.get("fid"));
            let cid_item = val_str(raw.get("cid"));
            let is_dir = fid.is_empty();
            let id = if is_dir {
                if cid_item.is_empty() {
                    val_str(raw.get("file_id"))
                } else {
                    cid_item.clone()
                }
            } else {
                fid.clone()
            };
            let updated_at = num_i64(raw.get("te"))
                .or_else(|| num_i64(raw.get("tp")))
                .unwrap_or(0);
            items.push(FileItem {
                id,
                cid: if cid_item.is_empty() {
                    None
                } else {
                    Some(cid_item)
                },
                fid: if fid.is_empty() { None } else { Some(fid) },
                pid: val_str(raw.get("pid")),
                aid: val_str(raw.get("aid")),
                name,
                is_dir,
                size: num_u64(raw.get("s")).unwrap_or(0),
                pickcode: val_str(raw.get("pc")),
                sha1: val_str(raw.get("sha")),
                updated_at,
                raw: raw.clone(),
            });
        }
        let count = num_u64(value.get("count")).unwrap_or(items.len() as u64);
        let total = num_u64(value.get("count")).unwrap_or(opts.offset + items.len() as u64);
        Ok(FileList {
            cid,
            offset: opts.offset,
            total,
            count,
            items,
            raw: value,
        })
    }

    pub async fn list_files_raw(
        &self,
        path_or_pid: &str,
        extra_query: &[(String, String)],
    ) -> P115Result<Value> {
        let cid = if path_or_pid.trim().is_empty() {
            "0".to_string()
        } else {
            path_or_pid.trim().to_string()
        };
        let mut query = vec![
            ("aid".to_string(), "1".to_string()),
            ("cid".to_string(), cid),
            ("offset".to_string(), "0".to_string()),
            ("limit".to_string(), "200".to_string()),
            ("show_dir".to_string(), "1".to_string()),
            ("o".to_string(), "user_ptime".to_string()),
            ("asc".to_string(), "0".to_string()),
            ("format".to_string(), "json".to_string()),
        ];
        for (k, v) in extra_query {
            if let Some(slot) = query.iter_mut().find(|(qk, _)| qk == k) {
                slot.1 = v.clone();
            } else {
                query.push((k.clone(), v.clone()));
            }
        }
        let value = crate::vendor115::driver::manage::list_page_raw(&self.vendor(), &query).await?;
        check_response(&value, "获取文件列表失败")?;
        Ok(value)
    }

    pub async fn mkdir(&self, pid: &str, name: &str) -> P115Result<Value> {
        let folder = name.trim();
        if folder.is_empty() {
            return Err(P115Error::message("请输入文件夹名称"));
        }
        if folder.chars().count() > 255 {
            return Err(P115Error::message("文件夹名称不能超过 255 个字符"));
        }
        if folder.contains('<') || folder.contains('>') || folder.contains('"') {
            return Err(P115Error::message("文件夹名称不能包含 < > \" 字符"));
        }
        let pid_num = pid_number_str(pid)?;
        let value =
            crate::vendor115::driver::manage::mkdir_raw(&self.vendor(), &pid_num, folder).await?;
        check_response(&value, "新建文件夹失败")?;
        Ok(value)
    }

    pub async fn rename(&self, fid: &str, name: &str) -> P115Result<Value> {
        self.batch_rename(&[(fid.trim().to_string(), name.trim().to_string())])
            .await
    }

    pub async fn batch_rename(&self, pairs: &[(String, String)]) -> P115Result<Value> {
        let mut form = Vec::new();
        for (fid, name) in pairs {
            let f = fid.trim();
            let n = name.trim();
            if f.is_empty() || n.is_empty() {
                continue;
            }
            if n.contains('/') || n.contains('\\') {
                return Err(P115Error::message("名称不能包含斜杠"));
            }
            form.push((format!("files_new_name[{f}]"), n.to_string()));
        }
        if form.is_empty() {
            return Err(P115Error::message("没有要重命名的项目"));
        }
        let value =
            crate::vendor115::driver::manage::rename_files_raw(&self.vendor(), pairs).await?;
        check_response(&value, "重命名失败")?;
        Ok(value)
    }

    async fn transfer_ids(&self, ids: &[String], pid: &str, is_move: bool) -> P115Result<Value> {
        let mut form: Vec<(String, String)> = Vec::new();
        for id in ids {
            let id = id.trim();
            if !id.is_empty() {
                let idx = form.len();
                form.push((format!("fid[{idx}]"), id.to_string()));
            }
        }
        if form.is_empty() {
            return Err(P115Error::message(if is_move {
                "请先选择要移动的项目"
            } else {
                "请先选择要复制的项目"
            }));
        }
        let pid_num = pid_number_str(pid)?;
        let value = if is_move {
            crate::vendor115::driver::manage::move_files_raw(&self.vendor(), ids, &pid_num).await?
        } else {
            crate::vendor115::driver::manage::copy_files_raw(&self.vendor(), ids, &pid_num).await?
        };
        check_response(
            &value,
            if is_move {
                "移动失败"
            } else {
                "复制失败"
            },
        )?;
        Ok(value)
    }

    pub async fn move_files(&self, ids: &[String], pid: &str) -> P115Result<Value> {
        self.transfer_ids(ids, pid, true).await
    }

    pub async fn copy_files(&self, ids: &[String], pid: &str) -> P115Result<Value> {
        self.transfer_ids(ids, pid, false).await
    }

    pub async fn delete_files(&self, ids: &[String]) -> P115Result<Value> {
        let mut form = Vec::new();
        for id in ids {
            let id = id.trim();
            if !id.is_empty() {
                let idx = form.len();
                form.push((format!("fid[{idx}]"), id.to_string()));
            }
        }
        if form.is_empty() {
            return Err(P115Error::message("请先选择要删除的项目"));
        }
        let value = crate::vendor115::driver::manage::delete_files_raw(&self.vendor(), ids).await?;
        check_response(&value, "删除失败")?;
        Ok(value)
    }

    pub async fn file_info(&self, file_id: &str) -> P115Result<Value> {
        let value =
            crate::vendor115::driver::manage::file_info_raw(&self.vendor(), file_id).await?;
        check_response(&value, "获取文件信息失败")?;
        Ok(value)
    }

    pub async fn search(
        &self,
        keyword: &str,
        cid: &str,
        limit: u64,
        offset: u64,
    ) -> P115Result<Value> {
        let value = crate::vendor115::driver::manage::search_raw(
            &self.vendor(),
            keyword,
            cid,
            limit,
            offset,
        )
        .await?;
        check_response(&value, "搜索失败")?;
        Ok(value)
    }

    pub async fn video_play(&self, pickcode: &str) -> P115Result<Value> {
        let value =
            crate::vendor115::driver::manage::video_play_raw(&self.vendor(), pickcode).await?;
        check_response(&value, "获取播放信息失败")?;
        Ok(value)
    }

    /// Resolve download direct link. `app = "web"` uses the RSA webapi route
    /// (`POST /files/download`); `"web2"`/`"video"` use `/?ct=download&ac=video`; other values
    /// follow the `proapi` app route (`download_url_app` in `p115client`).
    pub async fn download_url(
        &self,
        pickcode: &str,
        user_agent: &str,
        app: &str,
    ) -> P115Result<DownloadUrl> {
        let ua = if user_agent.trim().is_empty() {
            self.user_agent()
        } else {
            user_agent.to_string()
        };
        let pc = self.normalize_pickcode(pickcode).await?;
        match app {
            "" | "web" | "desktop" | "aps" => self.download_url_web(&pc, &ua).await,
            "web2" | "video" => self.download_url_web2(&pc, &ua).await,
            _ => self.download_url_app(&pc, &ua, app).await,
        }
    }

    async fn download_url_web(&self, pc: &str, ua: &str) -> P115Result<DownloadUrl> {
        let payload = serde_json::to_vec(&json!({ "pickcode": pc }))
            .map_err(|e| P115Error::Decode(e.to_string()))?;
        let enc = rsa_encrypt(&payload)?;
        let enc_str = String::from_utf8(enc).map_err(|e| P115Error::Crypto(e.to_string()))?;
        let form_body = python_urlencode(&[("data".to_string(), enc_str)]);
        let url = P115Endpoints::join(&self.endpoints().download, "/files/download");
        let headers = [
            ("User-Agent".to_string(), ua.to_string()),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Origin".to_string(), "https://115.com".to_string()),
        ];
        let resp = self
            .execute(
                Method::POST,
                &url,
                &[],
                &headers,
                RequestBody::Bytes(form_body.into_bytes()),
                ExecOptions {
                    with_cookie: true,
                    timeout: None,
                    idempotent: false,
                },
            )
            .await?;
        let mut value = parse_maybe_json(&resp.body)?;
        if value.get("state").and_then(Value::as_bool).unwrap_or(false)
            && let Some(data_str) = value.get("data").and_then(Value::as_str)
            && !data_str.is_empty()
        {
            let plain = match &self.inner.download_data_decrypt {
                Some(dec) => dec(data_str.as_bytes())?,
                None => rsa_decrypt(data_str.as_bytes())?,
            };
            let inner: Value =
                serde_json::from_slice(&plain).map_err(|e| P115Error::Decode(e.to_string()))?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("data".to_string(), inner);
            }
        }
        check_response(&value, "获取播放直链失败")?;
        let data = value.get("data").unwrap_or(&value);
        let link = data
            .get("file_url")
            .and_then(Value::as_str)
            .or_else(|| value.get("url").and_then(Value::as_str))
            .unwrap_or("");
        if !link.starts_with("http") {
            return Err(P115Error::message("获取播放直链失败，请重试"));
        }
        let mut dl_headers = BTreeMap::new();
        dl_headers.insert("User-Agent".to_string(), ua.to_string());

        // CRE_SET_COOKIE: r"[0-9a-f]{32}=[0-9a-f]{32}.*" — cookie returned for f=3 links.
        static RE_SET_COOKIE: OnceLock<Regex> = OnceLock::new();
        let re = RE_SET_COOKIE.get_or_init(|| {
            Regex::new(r"[0-9a-f]{32}=[0-9a-f]{32}.*").expect("valid cookie regex")
        });
        for sc in resp.all_headers("set-cookie") {
            if let Some(m) = re.find(sc) {
                dl_headers.insert("Cookie".to_string(), m.as_str().to_string());
            }
        }
        let f_param = url::Url::parse(link).ok().and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "f")
                .map(|(_, v)| v.into_owned())
        });
        if f_param.as_deref() == Some("3") && !dl_headers.contains_key("Cookie") {
            dl_headers.insert("Cookie".to_string(), self.cookie_string());
        }
        Ok(DownloadUrl {
            url: link.to_string(),
            headers: dl_headers,
            expires_in: expires_in_of_url(link),
            file_id: nonempty_str(data.get("file_id")),
            file_name: nonempty_str(data.get("file_name")),
            file_size: num_u64(data.get("file_size")),
            pickcode: pc.to_string(),
        })
    }

    async fn download_url_web2(&self, pc: &str, ua: &str) -> P115Result<DownloadUrl> {
        let base = if self.endpoints().lixian.is_empty() {
            self.endpoints().webapi.clone()
        } else {
            self.endpoints().lixian.clone()
        };
        let url = P115Endpoints::join(&base, "/");
        let query = [
            ("ct".to_string(), "download".to_string()),
            ("ac".to_string(), "video".to_string()),
            ("pickcode".to_string(), pc.to_string()),
        ];
        let headers = [("User-Agent".to_string(), ua.to_string())];
        let resp = self
            .execute(
                Method::GET,
                &url,
                &query,
                &headers,
                RequestBody::Empty,
                ExecOptions {
                    with_cookie: true,
                    timeout: None,
                    idempotent: true,
                },
            )
            .await?;
        let mut value = parse_maybe_json(&resp.body)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("pickcode".to_string(), Value::String(pc.to_string()));
        }
        check_response(&value, "获取播放直链失败")?;
        let link = value.get("url").and_then(Value::as_str).unwrap_or("");
        if !link.starts_with("http") {
            return Err(P115Error::message("获取播放直链失败，请重试"));
        }
        let mut dl_headers = BTreeMap::new();
        dl_headers.insert("User-Agent".to_string(), ua.to_string());
        let mut cookie_pairs = Vec::new();
        for sc in resp.all_headers("set-cookie") {
            if let Some(pair) = set_cookie_pair(sc) {
                let name = pair.split_once('=').map(|(n, _)| n).unwrap_or("");
                if !is_account_cookie_name(name)
                    || !cookie_pairs
                        .iter()
                        .any(|p: &String| p.split_once('=').map(|(n, _)| n) == Some(name))
                {
                    cookie_pairs.push(pair);
                }
            }
        }
        if !cookie_pairs.is_empty() {
            dl_headers.insert("Cookie".to_string(), cookie_pairs.join("; "));
        }
        Ok(DownloadUrl {
            url: link.to_string(),
            headers: dl_headers,
            expires_in: expires_in_of_url(link),
            file_id: None,
            file_name: None,
            file_size: None,
            pickcode: pc.to_string(),
        })
    }

    async fn download_url_app(&self, pc: &str, ua: &str, app: &str) -> P115Result<DownloadUrl> {
        let uid = self
            .user_id()
            .unwrap_or_else(|_| extract_uid(&self.cookie_string()));
        let mut app_norm = app.to_string();
        let mut headers = vec![("User-Agent".to_string(), ua.to_string())];
        if app_norm == "chrome" || app_norm.is_empty() {
            app_norm = "chrome".to_string();
        } else if matches!(app_norm.as_str(), "windows" | "mac" | "linux") {
            app_norm = format!("os_{app_norm}");
        }

        let (api, query, body) = if app_norm == "chrome" {
            let api = P115Endpoints::join(&self.endpoints().proapi, "/app/chrome/downurl");
            let payload = serde_json::to_vec(&json!({ "pickcode": pc, "user_id": uid }))
                .map_err(|e| P115Error::Decode(e.to_string()))?;
            let enc = rsa_encrypt(&payload)?;
            let enc_str = String::from_utf8(enc).map_err(|e| P115Error::Crypto(e.to_string()))?;
            (
                api,
                Vec::new(),
                RequestBody::Bytes(python_urlencode(&[("data".to_string(), enc_str)]).into_bytes()),
            )
        } else if app_norm.starts_with("os_") {
            let api = P115Endpoints::join(
                &self.endpoints().proapi,
                &format!("/{app_norm}/2.0/ufile/downurl"),
            );
            let normalized_pc = normalize_f_pickcode(pc);
            let payload = serde_json::to_vec(&json!({ "pickcode": normalized_pc, "user_id": uid }))
                .map_err(|e| P115Error::Decode(e.to_string()))?;
            let enc = rsa_encrypt(&payload)?;
            let enc_str = String::from_utf8(enc).map_err(|e| P115Error::Crypto(e.to_string()))?;
            let mut form_str = python_urlencode(&[("data".to_string(), enc_str)]);
            form_str.push('&');
            let body = ecdh_aes_encrypt(form_str.as_bytes())?;
            let k_ec = ecdh_encode_token(0, None)?;
            (
                api,
                vec![("k_ec".to_string(), k_ec)],
                RequestBody::Bytes(body),
            )
        } else {
            let api = P115Endpoints::join(
                &self.endpoints().proapi,
                &format!("/{app_norm}/2.0/ufile/download"),
            );
            let payload = serde_json::to_vec(&json!({ "pick_code": pc, "user_id": uid }))
                .map_err(|e| P115Error::Decode(e.to_string()))?;
            let enc = rsa_encrypt(&payload)?;
            let enc_str = String::from_utf8(enc).map_err(|e| P115Error::Crypto(e.to_string()))?;
            (
                api,
                Vec::new(),
                RequestBody::Bytes(python_urlencode(&[("data".to_string(), enc_str)]).into_bytes()),
            )
        };

        let mut ct_set = false;
        for (k, _) in &headers {
            if k.eq_ignore_ascii_case("content-type") {
                ct_set = true;
            }
        }
        if !ct_set {
            headers.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
        }
        let resp = self
            .execute(
                Method::POST,
                &api,
                &query,
                &headers,
                body,
                ExecOptions {
                    with_cookie: true,
                    timeout: Some(Duration::from_secs(20)),
                    idempotent: false,
                },
            )
            .await?;
        let mut value = parse_maybe_json(&resp.body)?;
        if value.get("state").and_then(Value::as_bool).unwrap_or(false)
            && let Some(data_str) = value.get("data").and_then(Value::as_str)
            && !data_str.is_empty()
        {
            let plain = rsa_decrypt(data_str.as_bytes())?;
            if let Ok(inner) = serde_json::from_slice::<Value>(&plain)
                && let Some(obj) = value.as_object_mut()
            {
                obj.insert("data".to_string(), inner);
            }
        }
        check_response(&value, "获取播放直链失败")?;
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        if data.is_null() || (data.is_object() && data.as_object().is_some_and(|o| o.is_empty())) {
            return Err(P115Error::api(
                Some(50015),
                "文件不存在、是目录或者不支持此操作",
                value,
            ));
        }
        let link = extract_app_link(&data).unwrap_or_default();
        if !link.starts_with("http") {
            return Err(P115Error::message("获取播放直链失败，请重试"));
        }
        let mut dl_headers = BTreeMap::new();
        dl_headers.insert("User-Agent".to_string(), ua.to_string());
        let f_param = url::Url::parse(&link).ok().and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "f")
                .map(|(_, v)| v.into_owned())
        });
        if f_param.as_deref() == Some("3") {
            dl_headers.insert("Cookie".to_string(), self.cookie_string());
        }
        Ok(DownloadUrl {
            url: link.clone(),
            headers: dl_headers,
            expires_in: expires_in_of_url(&link),
            file_id: None,
            file_name: None,
            file_size: None,
            pickcode: pc.to_string(),
        })
    }

    /// Cached direct link (`play_url` in `pan115`): app defaults to `"web"`, cache key is
    /// `pickcode + user_agent`, and cached links are refreshed `PLAY_URL_EXPIRE_MARGIN_SECS` early.
    pub async fn play_url(
        &self,
        pickcode: &str,
        user_agent: Option<&str>,
    ) -> P115Result<DownloadUrl> {
        let ua = match user_agent {
            Some(u) if !u.trim().is_empty() => u.to_string(),
            _ => self.user_agent(),
        };
        let key = format!("{pickcode}\n{ua}");
        if let Ok(mut cache) = self.inner.play_cache.lock() {
            let mut expired_key = false;
            if let Some(hit) = cache.get(&key) {
                let now = now_unix_secs();
                if hit.expires_at_unix == 0 {
                    let mut out = hit.url.clone();
                    out.expires_in = expires_in_of_url(&out.url);
                    return Ok(out);
                }
                if hit.expires_at_unix - now > PLAY_URL_EXPIRE_MARGIN_SECS {
                    let mut out = hit.url.clone();
                    out.expires_in = (hit.expires_at_unix - now).max(0);
                    return Ok(out);
                }
                expired_key = true;
            }
            if expired_key {
                cache.remove(&key);
            }
        }
        let resolved = self.download_url(pickcode, &ua, "web").await?;
        let expires_at = expires_at_unix_of_url(&resolved.url);
        if let Ok(mut cache) = self.inner.play_cache.lock() {
            if cache.len() >= PLAY_CACHE_MAX {
                let now = now_unix_secs();
                cache.retain(|_, v| {
                    v.expires_at_unix == 0 || v.expires_at_unix > now + PLAY_URL_EXPIRE_MARGIN_SECS
                });
            }
            while cache.len() >= PLAY_CACHE_MAX {
                let Some(oldest_key) = cache
                    .iter()
                    .min_by_key(|(_, v)| v.expires_at_unix)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                cache.remove(&oldest_key);
            }
            cache.insert(
                key,
                super::client::CachedPlay {
                    url: resolved.clone(),
                    expires_at_unix: expires_at,
                },
            );
        }
        Ok(resolved)
    }

    pub fn invalidate_play_cache(&self) {
        if let Ok(mut cache) = self.inner.play_cache.lock() {
            cache.clear();
        }
    }
}

fn nonempty_str(v: Option<&Value>) -> Option<String> {
    let s = val_str(v);
    if s.is_empty() { None } else { Some(s) }
}

fn parse_maybe_json(body: &[u8]) -> P115Result<Value> {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        return Ok(v);
    }
    let plain = content_maybe_decrypt(body).map_err(|e| P115Error::Crypto(e.to_string()))?;
    serde_json::from_slice::<Value>(&plain).map_err(|e| {
        let fallback = human_error(
            &json!({"state": false, "error": String::from_utf8_lossy(body)}),
            "响应不是有效 JSON",
        );
        P115Error::Decode(format!("{e}; {fallback}"))
    })
}

fn normalize_f_pickcode(pc: &str) -> String {
    if !pc.starts_with('f') {
        return pc.to_string();
    }
    if let Ok(id) = crate::pickcode::to_id(pc)
        && let Ok(sp_pc) = to_pickcode(&id.to_string(), pc, "")
    {
        return sp_pc;
    }
    pc.to_string()
}

fn extract_app_link(data: &Value) -> Option<String> {
    if let Some(url) = data.get("url") {
        if let Some(s) = url.as_str() {
            return Some(s.to_string());
        }
        if let Some(s) = url.get("url").and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    if let Some(map) = data.as_object()
        && let Some((_, info)) = map.iter().next()
    {
        if let Some(s) = info.get("url").and_then(Value::as_str) {
            return Some(s.to_string());
        }
        if let Some(u) = info
            .get("url")
            .and_then(|u| u.get("url"))
            .and_then(Value::as_str)
        {
            return Some(u.to_string());
        }
    }
    None
}
