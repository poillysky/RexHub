//! 缩略图/图片链接获取（对齐 `p115client.tool.download.get_pic_url`）：
//! 4 接口轮转分散风控（life_v1 / life_v2 / note_v1 / note_v2），单接口失败时按轮转顺序兜底，
//! `formalize_sha1` 与 Python 完全一致（纯大写 A-Z 尝试 base32 解码、40 位 hex 转大写、非 fhn* 前缀补 fhnfile_）。

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use crate::client::P115Client;
use crate::endpoints::P115Endpoints;
use crate::errno::check_response;
use crate::error::{P115Error, P115Result};

const SELECTS: [&str; 4] = ["life_v1", "life_v2", "note_v1", "note_v2"];
static NEXT_IDX: AtomicUsize = AtomicUsize::new(0);

fn base32_upper_to_hex(s: &str) -> Option<String> {
    // Python b32decode 允许带 '=' 填充或不带填充的标准长度
    let clean = s.trim_end_matches('=');
    let mut bits = 0u32;
    let mut nbits = 0u32;
    let mut out: Vec<u8> = Vec::with_capacity(clean.len() * 5 / 8 + 1);
    for ch in clean.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'2'..=b'7' => ch - b'2' + 26,
            _ => return None,
        } as u32;
        bits = (bits << 5) | val;
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            out.push(((bits >> nbits) & 0xFF) as u8);
        }
    }
    Some(hex::encode_upper(out))
}

fn has_fhn_prefix(s: &str) -> bool {
    let rest = match s.strip_prefix("fhn") {
        Some(r) => r,
        None => return false,
    };
    let letters: usize = rest.bytes().take_while(|b| b.is_ascii_lowercase()).count();
    letters >= 1 && rest.as_bytes().get(letters) == Some(&b'_')
}

pub fn formalize_sha1(sha1: &str) -> String {
    if !sha1.is_empty()
        && sha1.bytes().all(|b| b.is_ascii_uppercase())
        && let Some(h) = base32_upper_to_hex(sha1)
    {
        return h;
    }
    if sha1.len() == 40 && sha1.chars().all(|c| c.is_ascii_hexdigit()) {
        return sha1.to_uppercase();
    }
    if !has_fhn_prefix(sha1) {
        return format!("fhnfile_{sha1}");
    }
    sha1.to_string()
}

fn first_url_of(select: &str, resp: &Value, q_base: &str) -> Option<String> {
    match select {
        "life_v1" => resp
            .get("data")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|u| u.get("json"))
            .and_then(Value::as_str)
            .map(|u| u.replace("&i=0", "&i=1")),
        "life_v2" => resp
            .get("data")
            .and_then(|d| d.get("json"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(|u| format!("{u}&i=1")),
        "note_v1" | "note_v2" => resp
            .get("data")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(|u| {
                let tail = match u.find('&') {
                    Some(i) => &u[i + 1..],
                    None => u,
                };
                format!("{q_base}/imgload?{tail}&i=1")
            }),
        _ => None,
    }
}

impl P115Client {
    /// 获取单个文件/图片的预览图 URL（对应 `get_pic_url(client, sha1)`）。
    pub async fn get_pic_url(&self, sha1: &str) -> P115Result<String> {
        let formal = formalize_sha1(sha1.trim());
        let form = [("rs".to_string(), formal)];
        let ep = self.endpoints();
        let q_base = ep.q.trim_end_matches('/').to_string();
        let start = NEXT_IDX.fetch_add(1, Ordering::Relaxed) % SELECTS.len();

        let mut last_err = P115Error::api(Some(-1), "获取缩略图地址失败", Value::Null);
        for offset in 0..SELECTS.len() {
            let idx = (start + offset) % SELECTS.len();
            let sel = SELECTS[idx];
            let call: P115Result<Value> = match sel {
                "life_v1" => {
                    let url = P115Endpoints::join(
                        ep.life.as_str(),
                        "/api/1.0/web/1.0/imgload/get_pic_url",
                    );
                    self.post_form_json(&url, &[], &form, &[]).await
                }
                "life_v2" => {
                    let url = P115Endpoints::join(ep.q.as_str(), "/ajax_request/get_pic_url");
                    self.post_form_json(&url, &[], &form, &[]).await
                }
                "note_v1" => {
                    let url = P115Endpoints::join(ep.note.as_str(), "");
                    let query = [
                        ("ct".into(), "note".into()),
                        ("ac".into(), "get_pic_url".into()),
                    ];
                    self.post_form_json(&url, &query, &form, &[]).await
                }
                _ => {
                    let url = P115Endpoints::join(ep.note.as_str(), "/api/2.0/api.php");
                    let query = [("ac".into(), "get_pic_url".into())];
                    self.post_form_json(&url, &query, &form, &[]).await
                }
            };
            match call {
                Ok(resp) => {
                    if let Err(e) = check_response(&resp, "获取缩略图地址失败") {
                        last_err = e;
                        continue;
                    }
                    if let Some(u) = first_url_of(sel, &resp, &q_base)
                        && u.starts_with("http")
                    {
                        return Ok(u);
                    }
                    last_err = P115Error::api(Some(-1), "获取缩略图地址失败", resp);
                }
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formalize_sha1_matches_python_rules() {
        let h40 = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(formalize_sha1(h40), h40.to_uppercase());
        assert_eq!(formalize_sha1("fhnfile_abc123"), "fhnfile_abc123");
        assert_eq!(formalize_sha1("fhnabc_def"), "fhnabc_def");
        assert_eq!(formalize_sha1("plainobject"), "fhnfile_plainobject");
    }
}
