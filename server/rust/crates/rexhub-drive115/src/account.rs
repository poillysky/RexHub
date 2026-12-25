use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::P115Client;
use crate::errno::{check_response, errcode_of, human_error};
use crate::error::{P115Error, P115Result};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpaceInfo {
    pub total: Option<i64>,
    pub used: Option<i64>,
    pub remain: Option<i64>,
    pub raw: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserInfo {
    pub ok: bool,
    pub user_id: String,
    pub username: String,
    pub avatar: String,
    pub vip_active: bool,
    pub vip_forever: bool,
    pub vip_expire: String,
    pub raw: Value,
}

fn num(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if v.is_boolean() || v.is_null() {
        return None;
    }
    if let Some(dict) = v.as_object() {
        return num(dict.get("size").or_else(|| dict.get("total")));
    }
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| u as i64))
            .or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}

fn str_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

impl P115Client {
    /// `user_space_info` (`GET {proapi}/android/user/space_info`), parsing `rt_space_info`
    /// (or top-level `data`) with `pan115._extract_space` key fallbacks.
    pub async fn space_info(&self) -> P115Result<SpaceInfo> {
        let value = crate::vendor115::driver::account::space_info_raw(&self.vendor()).await?;
        check_response(&value, "获取网盘空间失败")?;
        let body = value.get("data").unwrap_or(&value);
        let space = body
            .get("rt_space_info")
            .filter(|s| s.is_object())
            .unwrap_or(body);
        let total = num(space.get("all_total"))
            .or_else(|| num(space.get("total")))
            .or_else(|| num(space.get("all_total_size")));
        let used = num(space.get("all_used"))
            .or_else(|| num(space.get("all_use")))
            .or_else(|| num(space.get("used")))
            .or_else(|| num(space.get("all_used_size")));
        let remain = num(space.get("all_remain"));
        Ok(SpaceInfo {
            total,
            used,
            remain,
            raw: value,
        })
    }

    /// Detailed `files/index_info` (`GET {webapi}/files/index_info`) raw response.
    pub async fn files_index_info(&self) -> P115Result<Value> {
        let value = crate::vendor115::driver::account::files_index_info_raw(&self.vendor()).await?;
        check_response(&value, "获取网盘空间失败")?;
        Ok(value)
    }

    /// `app/p115/client.py::fetch_user_info` (`GET {proapi}/app/1.0/user/info`).
    pub async fn user_info(&self) -> P115Result<UserInfo> {
        let value = crate::vendor115::driver::account::app_user_info_raw(&self.vendor()).await?;
        if !value.is_object() {
            return Err(P115Error::message("获取账号信息失败"));
        }
        let has_errno = errcode_of(&value).is_some_and(|c| c != 0);
        let state_false = value.get("state") == Some(&Value::Bool(false));
        if has_errno || state_false {
            let code = errcode_of(&value);
            return Err(P115Error::api(
                code,
                human_error(&value, "Cookie 无效或已过期"),
                value,
            ));
        }
        check_response(&value, "Cookie 无效或已过期")?;

        let expire_str = str_of(value.get("expire"));
        let mut expire_text = String::new();
        if let Ok(ts) = expire_str.trim().parse::<i64>()
            && ts > 0
            && let Some(dt) = Local.timestamp_opt(ts, 0).single()
        {
            expire_text = dt.format("%Y-%m-%d").to_string();
        }
        let face = str_of(value.get("face_m"));
        let avatar = if face.is_empty() {
            str_of(value.get("face_l"))
        } else {
            face
        };
        Ok(UserInfo {
            ok: true,
            user_id: str_of(value.get("user_id")),
            username: str_of(value.get("user_name")),
            avatar,
            vip_active: num(value.get("vip")).unwrap_or(0) != 0,
            vip_forever: num(value.get("forever")).unwrap_or(0) != 0,
            vip_expire: expire_text,
            raw: value,
        })
    }
}
