use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::P115Client;
use crate::client::DEFAULT_UA;
use crate::cookies::normalize_cookie;
use crate::errno::{errcode_of, human_error};
use crate::error::{P115Error, P115Result};

pub const QR_DEFAULT_APP: &str = "alipaymini";

pub const QR_APPS: &[(&str, &str)] = &[
    ("alipaymini", "115生活 · 支付宝小程序"),
    ("wechatmini", "115生活 · 微信小程序"),
    ("web", "网页版（Cookie）"),
    ("ios", "115生活 · 苹果端"),
    ("115ios", "115 · 苹果端"),
    ("android", "115生活 · 安卓端"),
    ("115android", "115 · 安卓端"),
    ("qandroid", "115管理 · 安卓端"),
    ("qios", "115管理 · 苹果端"),
    ("harmony", "115 · 鸿蒙端"),
];

pub fn qr_apps() -> Vec<Value> {
    QR_APPS
        .iter()
        .map(|(k, label)| json!({ "key": k, "label": label }))
        .collect()
}

pub fn normalize_qr_app(app: Option<&str>) -> String {
    let device = app.unwrap_or(QR_DEFAULT_APP).trim().to_lowercase();
    if QR_APPS.iter().any(|(k, _)| *k == device) {
        device
    } else {
        QR_DEFAULT_APP.to_string()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QrStart {
    pub ok: bool,
    pub uid: String,
    pub time: String,
    pub sign: String,
    pub qrcode: String,
    pub app: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QrStatus {
    pub ok: bool,
    pub status: Option<i64>,
    pub status_label: String,
    pub done: bool,
    pub expired: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QrComplete {
    pub ok: bool,
    pub cookie: String,
    pub app: String,
    pub user_id: String,
    pub message: String,
}

fn status_label(status: Option<i64>) -> String {
    match status {
        Some(0) => "等待扫码".to_string(),
        Some(1) => "已扫码，请在手机上确认".to_string(),
        Some(2) => "已确认".to_string(),
        Some(-1) => "二维码已过期".to_string(),
        Some(-2) => "已取消扫码".to_string(),
        Some(other) => format!("状态 {other}"),
        None => "等待扫码".to_string(),
    }
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

impl P115Client {
    /// Start QR login (`qrlogin.py::start_qrlogin` + `p115client.login_qrcode_token`):
    /// `GET {qrcode}/api/1.0/{app}/1.0/token/`. QR content is always `https://yun.115.com/scan/dg-{uid}`.
    pub async fn qr_start(&self, app: &str) -> P115Result<QrStart> {
        let device = normalize_qr_app(Some(app));
        let token = crate::vendor115::driver::qr::token_raw(&self.vendor(), &device).await?;
        if token.get("state").and_then(Value::as_bool) != Some(true) {
            return Err(P115Error::api(
                errcode_of(&token),
                human_error(&token, "获取二维码失败"),
                token,
            ));
        }
        let data = token.get("data").cloned().unwrap_or(Value::Null);
        let uid = val_str(data.get("uid")).trim().to_string();
        if uid.is_empty() {
            return Err(P115Error::message("获取二维码失败：缺少 uid"));
        }
        if val_str(data.get("qrcode")).is_empty() {
            let label = QR_APPS
                .iter()
                .find(|(k, _)| *k == device)
                .map(|(_, l)| *l)
                .unwrap_or(device.as_str());
            return Err(P115Error::message(format!(
                "{label} 不支持手机扫码登录，请换一个扫码端"
            )));
        }
        let time = val_str(data.get("time"));
        let sign = val_str(data.get("sign")).trim().to_string();
        Ok(QrStart {
            ok: true,
            qrcode: format!("https://yun.115.com/scan/dg-{uid}"),
            uid,
            time,
            sign,
            app: device,
            message: "请使用 115 App 扫码".to_string(),
        })
    }

    /// Poll scan status (`GET {qrcode}/get/status/` with `uid`, `time`, `sign`).
    pub async fn qr_status(&self, uid: &str, time: &str, sign: &str) -> P115Result<QrStatus> {
        let uid = uid.trim();
        let sign = sign.trim();
        if uid.is_empty() || time.trim().is_empty() || sign.is_empty() {
            return Err(P115Error::message("缺少扫码参数"));
        }
        let data = crate::vendor115::driver::qr::status_raw(&self.vendor(), uid, time.trim(), sign)
            .await?;
        if !data.is_object() {
            return Err(P115Error::message("扫码状态响应异常"));
        }
        let inner = data.get("data").cloned().unwrap_or(Value::Null);
        let status = match inner.get("status") {
            Some(Value::Number(n)) => n.as_i64(),
            Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
            _ => None,
        };
        if status.is_none() && data.get("state") == Some(&Value::Bool(false)) {
            return Err(P115Error::api(
                errcode_of(&data),
                human_error(&data, "查询扫码状态失败"),
                data,
            ));
        }
        let label = status_label(status);
        Ok(QrStatus {
            ok: true,
            status,
            done: status == Some(2),
            expired: matches!(status, Some(-1) | Some(-2)),
            status_label: label.clone(),
            message: label,
        })
    }

    /// Complete QR login (`POST {qrcode}/app/1.0/{app}/1.0/login/qrcode/` with `account={uid}`).
    /// Also updates this client's own cookie jar on success.
    pub async fn qr_complete(&self, uid: &str, app: &str) -> P115Result<QrComplete> {
        let uid = uid.trim();
        if uid.is_empty() {
            return Err(P115Error::message("缺少二维码 uid"));
        }
        let device = normalize_qr_app(Some(app));
        let mut path_app = device.clone();
        let mut ua_override: Option<&str> = None;
        match device.as_str() {
            "ios" | "qios" | "ipad" | "qipad" => {
                ua_override = Some(match device.as_str() {
                    "ios" => "UPhone/1.0.0",
                    "qios" => "OfficePhone/1.0.0",
                    "ipad" => "UPad/1.0.0",
                    _ => "OfficePad/1.0.0",
                });
                path_app = "ios".to_string();
            }
            _ => {}
        }
        let data = crate::vendor115::driver::qr::login_cookie_raw(
            &self.vendor(),
            &path_app,
            uid,
            ua_override.unwrap_or(DEFAULT_UA),
        )
        .await?;
        if !data.is_object() {
            return Err(P115Error::message("登录响应异常"));
        }
        let inner = data.get("data").cloned().unwrap_or(Value::Null);
        let cookie_map = inner.get("cookie").and_then(Value::as_object);
        let Some(cookie_map) = cookie_map.filter(|m| !m.is_empty()) else {
            return Err(P115Error::api(
                errcode_of(&data),
                human_error(&data, "扫码登录未返回 Cookie"),
                data,
            ));
        };

        let mut parts: Vec<String> = Vec::new();
        for key in ["UID", "CID", "SEID", "KID"] {
            if let Some(v) = cookie_map.get(key).filter(|v| !v.is_null()) {
                parts.push(format!("{key}={}", val_str(Some(v))));
            }
        }
        for (key, val) in cookie_map {
            if matches!(key.to_uppercase().as_str(), "UID" | "CID" | "SEID" | "KID") {
                continue;
            }
            parts.push(format!("{key}={}", val_str(Some(val))));
        }
        let cookie = normalize_cookie(&parts.join("; "));
        if cookie.is_empty() {
            return Err(P115Error::message("Cookie 为空"));
        }
        let user_id = {
            let u = val_str(inner.get("user_id"));
            if u.is_empty() {
                val_str(cookie_map.get("UID"))
            } else {
                u
            }
        };
        self.set_cookie(&cookie);
        Ok(QrComplete {
            ok: true,
            cookie,
            app: device,
            user_id,
            message: "扫码登录成功".to_string(),
        })
    }
}
