use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use chrono::{NaiveDateTime, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::P115Client;
use crate::client::{APP_VERSION, ExecOptions, HttpResponseData, RequestBody};
use crate::constants::{AES_IV, AES_KEY};
use crate::crypto::{
    aes_cbc_decrypt, content_maybe_decrypt, ecdh_aes_decrypt, make_upload_payload,
};
use crate::endpoints::P115Endpoints;
use crate::errno::{errcode_of, human_error};
use crate::error::{P115Error, P115Result};
use crate::oss::{
    DEFAULT_OSS_BUCKET, MIN_PART_SIZE, determine_partsize, oss_object_url, oss_sign_headers,
    xml_tag_text,
};
use crate::pickcode::{pickcode_to_id, to_id};

#[derive(Clone, Debug)]
pub struct UploadOptions {
    /// Part size semantics from `p115oss` / `P115Client.upload_file`:
    /// `0` = single OSS PUT (no multipart); `< 0` = automatic multipart part size
    /// (`determine_partsize`, min 100 KiB); `> 0` = multipart with `max(partsize, 100 KiB)`.
    /// Default `-1` matches `pan115.upload_file(..., partsize=-1)`.
    pub partsize: i64,
    pub timeout: Duration,
    /// OSS endpoint override (scheme optional). Defaults to `P115Endpoints::oss_endpoint`.
    pub endpoint: Option<String>,
    /// Explicit `userkey` override (skips KV / `uploadinfo` lookup).
    pub user_key: Option<String>,
    pub appversion: String,
}

impl Default for UploadOptions {
    fn default() -> Self {
        Self {
            partsize: -1,
            timeout: Duration::from_secs(600),
            endpoint: None,
            user_key: None,
            appversion: APP_VERSION.to_string(),
        }
    }
}

impl UploadOptions {
    pub fn single_put() -> Self {
        Self {
            partsize: 0,
            ..Default::default()
        }
    }

    pub fn with_partsize(mut self, partsize: i64) -> Self {
        self.partsize = partsize;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UploadResult {
    pub ok: bool,
    pub state: bool,
    pub reuse: bool,
    pub pickcode: String,
    pub id: String,
    pub bucket: String,
    pub object: String,
    pub filesize: u64,
    pub sha1: String,
    pub raw: Value,
}

#[derive(Clone, Debug)]
pub(crate) struct StsToken {
    access_key_id: String,
    access_key_secret: String,
    security_token: String,
    expiration: String,
    fetched_at: std::time::Instant,
}

fn sha1_hex_upper(bytes: &[u8]) -> String {
    hex::encode_upper(Sha1::digest(bytes))
}

fn sha1_file_blocking(path: &Path) -> std::io::Result<(u64, String)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex::encode_upper(hasher.finalize())))
}

fn read_range_blocking(path: &Path, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut out = Vec::with_capacity(len.min(16 * 1024 * 1024) as usize);
    file.take(len).read_to_end(&mut out)?;
    Ok(out)
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn init_field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key)
        .or_else(|| v.get("data").and_then(|d| d.get(key)))
}

fn status_code_of(v: &Value) -> Option<i64> {
    let raw = init_field(v, "status")?;
    match raw {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_init_body(body: &[u8]) -> P115Result<Value> {
    if let Ok(plain) = ecdh_aes_decrypt(body)
        && let Ok(v) = serde_json::from_slice::<Value>(&plain)
    {
        return Ok(v);
    }
    if let Ok(plain) = aes_cbc_decrypt(body, &AES_KEY, &AES_IV)
        && let Ok(v) = serde_json::from_slice::<Value>(&plain)
    {
        return Ok(v);
    }
    if let Ok(plain) = content_maybe_decrypt(body)
        && let Ok(v) = serde_json::from_slice::<Value>(&plain)
    {
        return Ok(v);
    }
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        return Ok(v);
    }
    Err(P115Error::Decode(
        "initupload 响应解密或 JSON 解析失败".to_string(),
    ))
}

impl P115Client {
    pub async fn upload_file(
        &self,
        local_path: &Path,
        pid: &str,
        filename: Option<&str>,
        opts: UploadOptions,
    ) -> P115Result<UploadResult> {
        let meta = tokio::fs::metadata(local_path).await.map_err(|_| {
            P115Error::message(format!("待上传文件不存在: {}", local_path.display()))
        })?;
        if !meta.is_file() {
            return Err(P115Error::message("待上传文件不存在"));
        }
        let name = match filename.map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => n.to_string(),
            None => local_path
                .file_name()
                .map(|s| s.to_string_lossy().trim().to_string())
                .unwrap_or_default(),
        };
        if name.is_empty() {
            return Err(P115Error::message("文件名不能为空"));
        }

        let path_buf = local_path.to_path_buf();
        let (hashed_size, filesha1) =
            tokio::task::spawn_blocking(move || sha1_file_blocking(&path_buf))
                .await
                .map_err(|e| P115Error::message(format!("文件哈希任务失败: {e}")))?
                .map_err(P115Error::Io)?;
        let filesize = if meta.len() == 0 {
            hashed_size
        } else {
            meta.len()
        };

        let user_id = self.user_id()?;
        let user_key = match &opts.user_key {
            Some(k) if !k.is_empty() => k.clone(),
            _ => self.user_key().await?,
        };
        let pid_trim = pid.trim();
        let target = if pid_trim.starts_with("U_") || pid_trim.starts_with("S_") {
            pid_trim.to_string()
        } else {
            let pid_id = to_id(if pid_trim.is_empty() { "0" } else { pid_trim })?;
            format!("U_1_{pid_id}")
        };

        let mut payload: BTreeMap<String, String> = BTreeMap::from([
            ("appid".to_string(), "0".to_string()),
            ("appversion".to_string(), opts.appversion.clone()),
            ("fileid".to_string(), filesha1.clone()),
            ("filename".to_string(), name.clone()),
            ("filesize".to_string(), filesize.to_string()),
            ("path".to_string(), String::new()),
            ("sign_key".to_string(), String::new()),
            ("sign_val".to_string(), String::new()),
            ("target".to_string(), target),
            ("topupload".to_string(), "true".to_string()),
            ("userid".to_string(), user_id),
            ("userkey".to_string(), user_key),
        ]);

        let mut init_resp = self.upload_init_once(&payload, opts.timeout).await?;
        if status_code_of(&init_resp) == Some(7) {
            let sign_key = init_field(&init_resp, "sign_key")
                .map(|v| val_str(Some(v)))
                .unwrap_or_default();
            let sign_check = init_field(&init_resp, "sign_check")
                .map(|v| val_str(Some(v)))
                .unwrap_or_default();
            let (start, end) = parse_sign_check(&sign_check)?;
            if end < start || end - start > 64 * 1024 * 1024 {
                return Err(P115Error::message(format!(
                    "sign_check 区间异常: {sign_check}"
                )));
            }
            let len = end - start + 1;
            let p2 = local_path.to_path_buf();
            let range_bytes =
                tokio::task::spawn_blocking(move || read_range_blocking(&p2, start, len))
                    .await
                    .map_err(|e| P115Error::message(format!("读取 sign_check 分片失败: {e}")))?
                    .map_err(P115Error::Io)?;
            let sign_val = sha1_hex_upper(&range_bytes);
            payload.insert("sign_key".to_string(), sign_key);
            payload.insert("sign_val".to_string(), sign_val);
            init_resp = self.upload_init_once(&payload, opts.timeout).await?;
        }

        match status_code_of(&init_resp) {
            Some(2) => {
                let pickcode = init_field(&init_resp, "pickcode")
                    .or_else(|| init_field(&init_resp, "pick_code"))
                    .map(|v| val_str(Some(v)))
                    .unwrap_or_default();
                if pickcode.is_empty() {
                    return Err(P115Error::message("秒传响应缺少 pickcode"));
                }
                let id = pickcode_to_id(&pickcode)?.to_string();
                Ok(UploadResult {
                    ok: true,
                    state: true,
                    reuse: true,
                    pickcode,
                    id,
                    bucket: String::new(),
                    object: String::new(),
                    filesize,
                    sha1: filesha1,
                    raw: init_resp,
                })
            }
            Some(1) => {
                let pickcode = init_field(&init_resp, "pickcode")
                    .or_else(|| init_field(&init_resp, "pick_code"))
                    .map(|v| val_str(Some(v)))
                    .unwrap_or_default();
                let bucket = init_field(&init_resp, "bucket")
                    .map(|v| val_str(Some(v)))
                    .unwrap_or_default();
                let object = init_field(&init_resp, "object")
                    .map(|v| val_str(Some(v)))
                    .unwrap_or_default();
                let bucket = if bucket.is_empty() {
                    DEFAULT_OSS_BUCKET.to_string()
                } else {
                    bucket
                };
                if object.is_empty() {
                    return Err(P115Error::message("上传初始化响应缺少 object"));
                }
                let cb_obj = init_field(&init_resp, "callback")
                    .cloned()
                    .unwrap_or(Value::Null);
                let cb_b64 = callback_field_b64(&cb_obj, "callback")?;
                let cb_var_b64 = callback_field_b64(&cb_obj, "callback_var")?;
                let endpoint = opts
                    .endpoint
                    .clone()
                    .unwrap_or_else(|| self.endpoints().oss_endpoint.clone());
                let key = object.trim_start_matches('/').to_string();

                let job = OssJob {
                    key: &key,
                    bucket: &bucket,
                    endpoint: &endpoint,
                    cb_b64: &cb_b64,
                    cb_var_b64: &cb_var_b64,
                    opts: &opts,
                    local_path,
                    filesize,
                };
                if opts.partsize == 0 || filesize == 0 {
                    self.oss_single_put(&job).await?;
                } else {
                    let partsize = if opts.partsize < 0 {
                        determine_partsize(filesize)
                    } else {
                        (opts.partsize as u64).max(MIN_PART_SIZE)
                    };
                    self.oss_multipart_upload(&job, partsize).await?;
                }

                let id = if pickcode.is_empty() {
                    String::new()
                } else {
                    pickcode_to_id(&pickcode)
                        .map(|n| n.to_string())
                        .unwrap_or_default()
                };
                Ok(UploadResult {
                    ok: true,
                    state: true,
                    reuse: false,
                    pickcode,
                    id,
                    bucket,
                    object,
                    filesize,
                    sha1: filesha1,
                    raw: init_resp,
                })
            }
            other => {
                let msg = human_error(&init_resp, "上传初始化失败");
                Err(P115Error::api(
                    errcode_of(&init_resp),
                    format!("{msg}（status={other:?}）"),
                    init_resp,
                ))
            }
        }
    }

    async fn upload_init_once(
        &self,
        payload: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> P115Result<Value> {
        let up = make_upload_payload(payload)?;
        let url = P115Endpoints::join(&self.endpoints().uplb, "/4.0/initupload.php");
        let query = [("k_ec".to_string(), up.params.k_ec)];
        let appversion = payload
            .get("appversion")
            .map(String::as_str)
            .unwrap_or(APP_VERSION);
        let ua = format!(
            "Mozilla/5.0 115disk/{appversion} 115Browser/{appversion} 115wangpan_android/{appversion}"
        );
        let headers = [
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("User-Agent".to_string(), ua),
        ];
        for attempt in 0..=1 {
            let resp = self
                .execute(
                    Method::POST,
                    &url,
                    &query,
                    &headers,
                    RequestBody::Bytes(up.data.clone()),
                    ExecOptions {
                        with_cookie: true,
                        timeout: Some(timeout),
                        idempotent: false,
                    },
                )
                .await?;
            if resp.status == 401 && attempt == 0 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            if resp.status >= 500 {
                return Err(P115Error::Http {
                    status: resp.status,
                    message: "initupload HTTP 5xx".to_string(),
                });
            }
            let value = parse_init_body(&resp.body)?;
            if value.get("state") == Some(&Value::Bool(false)) && status_code_of(&value).is_none() {
                return Err(P115Error::api(
                    errcode_of(&value),
                    human_error(&value, "上传初始化失败"),
                    value,
                ));
            }
            return Ok(value);
        }
        Err(P115Error::Network("initupload 请求失败".to_string()))
    }

    async fn get_sts_token(&self) -> P115Result<StsToken> {
        {
            let guard = self.inner.sts_cache.lock().await;
            if let Some(tok) = guard.as_ref()
                && Self::sts_token_valid(tok)
            {
                return Ok(tok.clone());
            }
        }
        let url = P115Endpoints::join(&self.endpoints().uplb, "/3.0/gettoken.php");
        let resp = self.get_json(&url, &[]).await?;
        let access_key_id = val_str(resp.get("AccessKeyId"));
        let access_key_secret = val_str(resp.get("AccessKeySecret"));
        let security_token = val_str(resp.get("SecurityToken"));
        if access_key_id.is_empty() || access_key_secret.is_empty() {
            return Err(P115Error::api(
                errcode_of(&resp),
                human_error(&resp, "获取 STS 上传令牌失败"),
                resp,
            ));
        }
        let expiration = val_str(resp.get("Expiration"));
        let tok = StsToken {
            access_key_id,
            access_key_secret,
            security_token,
            expiration,
            fetched_at: std::time::Instant::now(),
        };
        let mut guard = self.inner.sts_cache.lock().await;
        *guard = Some(tok.clone());
        Ok(tok)
    }

    fn sts_token_valid(tok: &StsToken) -> bool {
        if tok.fetched_at.elapsed() >= Duration::from_secs(3600) {
            return false;
        }
        if !tok.expiration.is_empty()
            && let Ok(dt) = NaiveDateTime::parse_from_str(&tok.expiration, "%Y-%m-%dT%H:%M:%SZ")
        {
            let now = Utc::now().naive_utc();
            if dt <= now + chrono::Duration::minutes(5) {
                return false;
            }
        }
        true
    }

    async fn oss_request(
        &self,
        job: &OssJob<'_>,
        method: Method,
        query: &[(String, String)],
        extra_headers: &[(String, String)],
        body: RequestBody,
    ) -> P115Result<HttpResponseData> {
        let token = self.get_sts_token().await?;
        let url = oss_object_url(job.endpoint, job.bucket, job.key);
        let canonical_resource = format!("/{}/{}", job.bucket, job.key.trim_start_matches('/'));
        let signed = oss_sign_headers(
            &token.access_key_id,
            &token.access_key_secret,
            &token.security_token,
            method.as_str(),
            &canonical_resource,
            query,
            extra_headers,
        );
        self.execute(
            method,
            &url,
            query,
            &signed,
            body,
            ExecOptions {
                with_cookie: false,
                timeout: Some(job.opts.timeout),
                idempotent: false,
            },
        )
        .await
    }

    async fn oss_single_put(&self, job: &OssJob<'_>) -> P115Result<()> {
        let extra = [
            ("x-oss-callback".to_string(), job.cb_b64.to_string()),
            ("x-oss-callback-var".to_string(), job.cb_var_b64.to_string()),
        ];
        let resp = self
            .oss_request(
                job,
                Method::PUT,
                &[],
                &extra,
                RequestBody::FileWhole {
                    path: job.local_path.to_path_buf(),
                    size: job.filesize,
                },
            )
            .await?;
        if !(200..300).contains(&resp.status) {
            return Err(oss_error("OSS PUT 上传失败", &resp));
        }
        Ok(())
    }

    async fn oss_multipart_upload(&self, job: &OssJob<'_>, partsize: u64) -> P115Result<()> {
        let init_query = [
            ("sequential".to_string(), "1".to_string()),
            ("uploads".to_string(), "1".to_string()),
        ];
        let init_resp = self
            .oss_request(job, Method::POST, &init_query, &[], RequestBody::Empty)
            .await?;
        if !(200..300).contains(&init_resp.status) {
            return Err(oss_error("OSS multipart 初始化失败", &init_resp));
        }
        let init_xml = String::from_utf8_lossy(&init_resp.body);
        let upload_id = xml_tag_text(&init_xml, "UploadId")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| P115Error::Decode(format!("multipart 响应缺少 UploadId: {init_xml}")))?;

        let mut parts: Vec<(u64, String)> = Vec::new();
        let mut offset = 0u64;
        let mut part_no = 1u64;
        while offset < job.filesize {
            let len = (job.filesize - offset).min(partsize);
            let p2 = job.local_path.to_path_buf();
            let bytes = tokio::task::spawn_blocking(move || read_range_blocking(&p2, offset, len))
                .await
                .map_err(|e| P115Error::message(format!("读取上传分片失败: {e}")))?
                .map_err(P115Error::Io)?;
            if bytes.is_empty() {
                break;
            }
            let md5_upper = hex::encode_upper(md5::Md5::digest(&bytes));
            let q = [
                ("partNumber".to_string(), part_no.to_string()),
                ("uploadId".to_string(), upload_id.clone()),
            ];
            let resp = self
                .oss_request(job, Method::PUT, &q, &[], RequestBody::Bytes(bytes))
                .await?;
            if !(200..300).contains(&resp.status) {
                return Err(oss_error("OSS 分片上传失败", &resp));
            }
            let etag = resp
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
                .map(|(_, v)| v.clone())
                .ok_or_else(|| P115Error::message("OSS 分片响应缺少 ETag"))?;
            let server_md5 = etag.trim_matches('"').to_ascii_uppercase();
            if server_md5 != md5_upper {
                return Err(P115Error::message(format!(
                    "OSS 分片 ETag 校验不一致: {server_md5} != {md5_upper}"
                )));
            }
            parts.push((part_no, etag));
            offset += len;
            part_no += 1;
        }

        let mut xml = String::from("<CompleteMultipartUpload>");
        for (n, etag) in &parts {
            xml.push_str(&format!(
                "<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>"
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let q = [("uploadId".to_string(), upload_id.clone())];
        let extra = [
            ("x-oss-callback".to_string(), job.cb_b64.to_string()),
            ("x-oss-callback-var".to_string(), job.cb_var_b64.to_string()),
            ("content-type".to_string(), "text/xml".to_string()),
        ];
        let comp_resp = self
            .oss_request(
                job,
                Method::POST,
                &q,
                &extra,
                RequestBody::Bytes(xml.into_bytes()),
            )
            .await?;
        if !(200..300).contains(&comp_resp.status) {
            return Err(oss_error("OSS multipart 完成请求失败", &comp_resp));
        }
        let comp_text = String::from_utf8_lossy(&comp_resp.body);
        if comp_text.contains("<Error>") {
            return Err(P115Error::message(format!(
                "OSS multipart 完成返回错误: {comp_text}"
            )));
        }
        Ok(())
    }
}

struct OssJob<'a> {
    key: &'a str,
    bucket: &'a str,
    endpoint: &'a str,
    cb_b64: &'a str,
    cb_var_b64: &'a str,
    opts: &'a UploadOptions,
    local_path: &'a Path,
    filesize: u64,
}

fn callback_field_b64(cb_obj: &Value, field: &str) -> P115Result<String> {
    let raw = cb_obj.get(field).cloned().unwrap_or(Value::Null);
    let bytes = match raw {
        Value::String(s) => s.into_bytes(),
        Value::Null => Vec::new(),
        other => serde_json::to_vec(&other).map_err(|e| P115Error::Decode(e.to_string()))?,
    };
    if bytes.is_empty() && field == "callback" {
        return Err(P115Error::message("initupload 回调缺少 callback 字段"));
    }
    Ok(BASE64_STD.encode(bytes))
}

fn parse_sign_check(range: &str) -> P115Result<(u64, u64)> {
    let Some((a, b)) = range.trim().split_once('-') else {
        return Err(P115Error::message(format!("sign_check 格式错误: {range}")));
    };
    let start = a
        .trim()
        .parse::<u64>()
        .map_err(|_| P115Error::message(format!("sign_check start 无效: {range}")))?;
    let end = b
        .trim()
        .parse::<u64>()
        .map_err(|_| P115Error::message(format!("sign_check end 无效: {range}")))?;
    Ok((start, end))
}

fn oss_error(prefix: &str, resp: &HttpResponseData) -> P115Error {
    let snippet: String = String::from_utf8_lossy(&resp.body)
        .trim()
        .chars()
        .take(240)
        .collect();
    P115Error::Http {
        status: resp.status,
        message: format!("{prefix}: {snippet}"),
    }
}
