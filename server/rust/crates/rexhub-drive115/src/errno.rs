use serde_json::{Value, json};

use crate::error::{P115Error, P115Result};

/// Chinese error code hints from `app/p115/client.py` (`ERRCODE_HINT`).
pub const ERRCODE_HINT: &[(i64, &str)] = &[
    (911, "需要验证码，请先在 115 网页「云下载」通过验证后再试"),
    (10008, "云下载任务已存在（可到 115 云下载查看）"),
    (10004, "链接无效或不支持（请检查磁力/ED2K 是否完整）"),
    (10007, "115 空间不足，请清理后再转存"),
    (10009, "离线任务配额已满，请到 115 清理云下载任务后再试"),
    (990001, "Cookie 无效或已过期，请到设置重新粘贴"),
    (-1, "Cookie 无效或已过期，请到设置重新粘贴"),
];

/// Soft-success codes (`SOFT_OK_ERRCODES` in `app/p115/client.py`).
pub const SOFT_OK_ERRCODES: &[i64] = &[0, 10008];

pub fn errcode_hint(code: i64) -> Option<&'static str> {
    ERRCODE_HINT
        .iter()
        .find(|(k, _)| *k == code)
        .map(|(_, msg)| *msg)
}

pub fn is_soft_ok_code(code: i64) -> bool {
    SOFT_OK_ERRCODES.contains(&code)
}

fn value_to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|v| i64::try_from(v).ok()))
            .or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return None;
            }
            t.parse::<i64>()
                .ok()
                .or_else(|| t.parse::<f64>().ok().map(|f| f as i64))
        }
        _ => None,
    }
}

/// Python `errcode_of`: checks `errcode`, `errno`, `error_code` in order.
pub fn errcode_of(data: &Value) -> Option<i64> {
    let obj = data.as_object()?;
    for key in ["errcode", "errno", "error_code"] {
        if let Some(v) = obj.get(key) {
            if v.is_null() {
                continue;
            }
            if let Some(n) = value_to_i64(v) {
                return Some(n);
            }
        }
    }
    None
}

fn value_to_py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        other => other.to_string(),
    }
}

fn is_truthy_py(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn first_message<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(v) = obj.get(*key)
            && is_truthy_py(v)
        {
            return Some(v);
        }
    }
    None
}

/// Exact port of `human_error` in `app/p115/client.py`.
pub fn human_error(data: &Value, fallback: &str) -> String {
    let code = errcode_of(data);
    if let Some(code) = code
        && let Some(hint) = errcode_hint(code)
    {
        return hint.to_string();
    }

    let mut msg = String::new();
    if let Some(obj) = data.as_object() {
        if let Some(v) = first_message(obj, &["error_msg", "error", "message", "msg", "errMsg"]) {
            msg = value_to_py_str(v).trim().to_string();
        }
        if msg.is_empty()
            && let Some(rows) = obj.get("result").and_then(Value::as_array)
        {
            for row in rows {
                let Some(r_obj) = row.as_object() else {
                    continue;
                };
                if let Some(rc) = errcode_of(row)
                    && let Some(hint) = errcode_hint(rc)
                {
                    return hint.to_string();
                }
                if let Some(v) = first_message(r_obj, &["error_msg", "error", "message", "msg"]) {
                    msg = value_to_py_str(v).trim().to_string();
                }
                if !msg.is_empty() {
                    break;
                }
            }
        }
    }

    let lower = msg.to_lowercase();
    if lower.contains("captcha") || lower.contains("911") || msg.contains("验证码") {
        return errcode_hint(911).unwrap_or(fallback).to_string();
    }
    if lower.contains("cookie")
        || ["登录", "过期", "未登录", "凭证"]
            .iter()
            .any(|kw| msg.contains(kw))
    {
        return errcode_hint(-1).unwrap_or(fallback).to_string();
    }

    if msg.is_empty() {
        fallback.to_string()
    } else {
        msg
    }
}

pub fn errno_from_check(resp: &Value) -> Option<i64> {
    let obj = resp.as_object()?;
    for key in ["errno", "errNo", "errcode", "errCode", "code", "msg_code"] {
        if let Some(v) = obj.get(key) {
            if v.is_null() {
                continue;
            }
            if let Some(n) = value_to_i64(v) {
                return Some(n);
            }
        }
    }
    None
}

/// `p115client.check_response` + `errno` non-zero guard (for endpoints omitting `state`).
pub fn check_response(resp: &Value, fallback: &str) -> P115Result<()> {
    let Some(obj) = resp.as_object() else {
        return Err(P115Error::api(None, fallback, resp.clone()));
    };
    let state_ok = match obj.get("state") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => true,
    };
    let errno = errno_from_check(resp);
    let errno_bad = errno.is_some_and(|c| c != 0) && !obj.contains_key("state");
    if state_ok && !errno_bad {
        return Ok(());
    }
    if let Some(err) = obj.get("error").and_then(Value::as_str)
        && err == "更新的数据为空"
    {
        return Ok(());
    }
    Err(P115Error::api(
        errno,
        human_error(resp, fallback),
        resp.clone(),
    ))
}

/// Python `offline.py` `_is_add_ok` (soft-ok `10008` / `0` count as success).
pub fn is_add_ok(data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    let code = errcode_of(data);
    if code == Some(10008) {
        return true;
    }
    if obj.get("state") == Some(&Value::Bool(true))
        || obj.get("state").and_then(value_to_i64) == Some(1)
    {
        return true;
    }
    if code == Some(0) {
        return true;
    }
    if is_truthy_py(obj.get("info_hash").unwrap_or(&Value::Null))
        || obj
            .get("data")
            .and_then(Value::as_object)
            .and_then(|d| d.get("info_hash"))
            .is_some_and(is_truthy_py)
    {
        return true;
    }
    if let Some(rows) = obj.get("result").and_then(Value::as_array) {
        for row in rows {
            let Some(r) = row.as_object() else {
                continue;
            };
            let row_code = errcode_of(row);
            if row_code == Some(10008)
                || r.get("state") == Some(&Value::Bool(true))
                || row_code == Some(0)
                || is_truthy_py(r.get("info_hash").unwrap_or(&Value::Null))
                || (!is_truthy_py(r.get("error_msg").unwrap_or(&Value::Null))
                    && !is_truthy_py(r.get("error").unwrap_or(&Value::Null)))
            {
                return true;
            }
        }
    }
    false
}

/// Python `offline.py` `_is_task_ok` (shared by clear/delete).
pub fn is_task_ok(data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    if obj.get("state") == Some(&Value::Bool(true))
        || obj.get("state").and_then(value_to_i64) == Some(1)
    {
        return true;
    }
    errcode_of(data) == Some(0) && obj.get("state") != Some(&Value::Bool(false))
}

/// Fallback payload when an HTTP response body is not valid JSON (mirrors `_read_json`).
pub fn non_json_value(status: u16, body: &[u8]) -> Value {
    let text = String::from_utf8_lossy(body);
    let snippet: String = text.trim().chars().take(240).collect();
    json!({
        "state": false,
        "error": if snippet.is_empty() { format!("HTTP {status}") } else { snippet },
    })
}
