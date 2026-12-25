//! 云下载添加任务 `lixianssp` RSA 加密通道（对齐 `p115client.clouddownload_task_add_urls` type=ssp）。

use serde_json::{Map, Value};

use crate::client::P115Client;
use crate::crypto::{rsa_decrypt, rsa_encrypt};
use crate::endpoints::P115Endpoints;
use crate::errno::check_response;
use crate::error::{P115Error, P115Result};

const APP_VER: &str = "36.2.28";

impl P115Client {
    /// 通过 `POST {clouddownload}/lixianssp/` 提交云下载任务并校验返回状态。
    pub async fn cloud_task_add_urls(&self, urls: &[String], wp_path_id: i64) -> P115Result<Value> {
        let url = P115Endpoints::join(&self.endpoints().clouddownload, "/lixianssp/");
        let mut payload = Map::new();
        for (i, u) in urls.iter().enumerate() {
            payload.insert(format!("url[{i}]"), Value::String(u.clone()));
        }
        payload.insert(
            "wp_path_id".to_string(),
            Value::String(wp_path_id.to_string()),
        );
        payload.insert("ac".to_string(), Value::String("add_task_urls".to_string()));
        payload.insert("app_ver".to_string(), Value::String(APP_VER.to_string()));

        let plain = serde_json::to_vec(&Value::Object(payload))
            .map_err(|e| P115Error::message(e.to_string()))?;
        let enc = rsa_encrypt(&plain)?;
        let enc_str = String::from_utf8(enc).map_err(|e| P115Error::message(e.to_string()))?;

        let ua = format!(
            "Mozilla/5.0 115disk/{APP_VER} 115Browser/{APP_VER} 115wangpan_android/{APP_VER}"
        );
        let headers = [("User-Agent".to_string(), ua)];
        let form = [("data".to_string(), enc_str)];
        let mut resp = self.post_form_json(&url, &[], &form, &headers).await?;

        // Python parse：若 json["data"] 非空则 rsa_decrypt 后回填 JSON
        if let Some(data_str) = resp.get("data").and_then(Value::as_str)
            && !data_str.is_empty()
            && let Ok(plain_data) = rsa_decrypt(data_str.as_bytes())
            && let Ok(parsed_data) = serde_json::from_slice::<Value>(&plain_data)
        {
            resp["data"] = parsed_data;
        }

        check_response(&resp, "添加云下载失败")?;
        Ok(resp)
    }
}
