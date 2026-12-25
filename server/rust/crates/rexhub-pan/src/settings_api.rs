use std::collections::BTreeMap;

use axum::body::to_bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use rexhub_core::settings::now_iso_utc;
use rexhub_drive115::P115Client;
use rexhub_drive115::cookies::{extract_uid, require_cookie_parts};
use rexhub_drive115::endpoints::P115Endpoints;
use rexhub_drive115::errno::human_error;
use rexhub_text::classify::maker_kind_options;
use rexhub_text::pan_targets::{p115_maker_targets, p115_targets};
use serde_json::{Map, Value, json};

use crate::PanService;
use crate::util::{
    P115_KEY, envelope_json, error_resp, is_truthy, num_i64, p115_msg, require_admin_user,
    require_user, str_of,
};
use crate::validate::{
    FieldError, bool_field, missing_err, parse_json_map, read_body_json, str_field,
    validation_response,
};

pub const P115_SOURCES: [&str; 7] = ["search", "paste", "boards", "movie", "tv", "maker", "media"];

pub fn p115_public(raw: &Value, include_cookie: bool) -> Value {
    let cookie = raw
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let upper = cookie.to_uppercase();
    let configured = !cookie.is_empty() && upper.contains("UID=");
    let targets = p115_targets(Some(raw));
    let search = targets.get("search").cloned().unwrap_or_else(|| json!({}));
    let mut data = json!({
        "folderCid": search.get("folderCid").and_then(Value::as_str).unwrap_or("0"),
        "folderName": search.get("folderName").and_then(Value::as_str).unwrap_or(""),
        "label": raw.get("label").and_then(Value::as_str).unwrap_or(""),
        "targets": targets,
        "makerTargets": p115_maker_targets(Some(raw)),
        "makerKinds": serde_json::to_value(maker_kind_options()).unwrap_or_else(|_| json!([])),
        "hasCookie": !cookie.is_empty(),
        "cookieHint": if configured { cookie_hint(cookie) } else { String::new() },
        "configured": configured,
    });
    if include_cookie {
        data["cookie"] = Value::String(cookie.to_string());
    }
    data
}

fn cookie_hint(cookie: &str) -> String {
    for part in cookie.split(';') {
        let p = part.trim();
        if p.len() >= 4 && p.as_bytes()[..4].eq_ignore_ascii_case(b"uid=") {
            let val = p.get(4..).unwrap_or("");
            return val.chars().take(16).collect();
        }
    }
    String::new()
}

pub async fn fetch_offline_sign(client: &P115Client) -> Value {
    match client.offline_sign().await {
        Ok(s) => {
            let raw = &s.raw;
            let offline_limit = num_i64(raw.get("limit"));
            let size_text = raw
                .get("size")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_default();
            json!({
                "ok": true,
                "sign": s.sign,
                "time": s.time,
                "quota": s.quota,
                "quotaTotal": s.quota_total,
                "spaceRemain": s.space_remain,
                "spaceRemainText": if size_text.is_empty() { Value::Null } else { Value::String(size_text) },
                "offlineLimit": offline_limit,
            })
        }
        Err(e) => json!({"ok": false, "message": p115_msg(e)}),
    }
}

pub async fn fetch_offline_quota(client: &P115Client) -> Value {
    let url = P115Endpoints::join(&client.endpoints().lixian, "/web/lixian/");
    let query = [
        ("ct".to_string(), "lixian".to_string()),
        ("ac".to_string(), "task_lists".to_string()),
        ("page".to_string(), "1".to_string()),
    ];
    let data = match client.get_json(&url, &query).await {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "message": p115_msg(e)}),
    };
    if !data.is_object() {
        return json!({"ok": false, "message": "云转存额度响应异常"});
    }
    if data.get("state") == Some(&Value::Bool(false)) || is_truthy(data.get("errno")) {
        return json!({"ok": false, "message": human_error(&data, "获取云转存额度失败（Cookie 可能过期）")});
    }
    let quota = num_i64(data.get("quota"));
    let total = num_i64(data.get("total")).or_else(|| num_i64(data.get("quota_total")));
    if quota.is_none() && total.is_none() {
        return json!({"ok": false, "message": "未返回云转存额度字段"});
    }
    json!({
        "ok": true,
        "quota": quota,
        "quotaTotal": total,
        "taskCount": num_i64(data.get("count")),
    })
}

fn pick_space_node(v: Option<&Value>) -> (Option<f64>, Option<String>) {
    let Some(obj) = v.and_then(Value::as_object) else {
        return (None, None);
    };
    let num = obj.get("size").and_then(|x| match x {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    });
    let text = obj
        .get("size_format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (num, text)
}

pub async fn fetch_space_info(client: &P115Client) -> Value {
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files/index_info");
    let data = match client.get_json(&url, &[]).await {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "message": p115_msg(e)}),
    };
    if !data.is_object() || data.get("state") == Some(&Value::Bool(false)) {
        return json!({"ok": false, "message": human_error(&data, "获取网盘空间失败")});
    }
    let body = data.get("data").filter(|v| v.is_object()).unwrap_or(&data);
    let space = body.get("space_info").filter(|v| v.is_object());
    let (total, total_t) = pick_space_node(space.and_then(|s| s.get("all_total")));
    let (used, used_t) = pick_space_node(space.and_then(|s| s.get("all_use")));
    let (remain, remain_t) = pick_space_node(space.and_then(|s| s.get("all_remain")));
    if total.is_none() && used.is_none() && remain.is_none() {
        return json!({"ok": false, "message": "未返回网盘空间字段"});
    }
    json!({
        "ok": true,
        "spaceTotal": total,
        "spaceTotalText": total_t,
        "spaceUsed": used,
        "spaceUsedText": used_t,
        "spaceRemain": remain,
        "spaceRemainText": remain_t,
    })
}

pub struct ValidateP115Bundle {
    pub result: Value,
    pub sign_res: Value,
    pub quota_res: Value,
    pub space_res: Value,
}

fn failed_validate_bundle(result: Value) -> ValidateP115Bundle {
    ValidateP115Bundle {
        result,
        sign_res: json!({"ok": false}),
        quota_res: json!({"ok": false}),
        space_res: json!({"ok": false}),
    }
}

/// 一次验证同时返回内部三路上游结果，供 `/settings/p115/status` 复用，
/// 避免同一次状态查询重复请求离线签名/额度/空间接口。
pub async fn validate_p115_bundle(
    client: &P115Client,
    cookie: &str,
    folder_cid: &str,
) -> ValidateP115Bundle {
    if let Some(bad) = require_cookie_parts(cookie) {
        return failed_validate_bundle(json!({"ok": false, "message": bad}));
    }
    let cid = {
        let t = folder_cid.trim();
        if t.is_empty() {
            "0".to_string()
        } else {
            t.to_string()
        }
    };
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files");
    let query = [
        ("aid".to_string(), "1".to_string()),
        ("cid".to_string(), cid.clone()),
        ("o".to_string(), "user_ptime".to_string()),
        ("asc".to_string(), "1".to_string()),
        ("offset".to_string(), "0".to_string()),
        ("show_dir".to_string(), "1".to_string()),
        ("limit".to_string(), "1".to_string()),
        ("type".to_string(), "0".to_string()),
        ("format".to_string(), "json".to_string()),
    ];
    let data = match client.get_json(&url, &query).await {
        Ok(v) => v,
        Err(e) => return failed_validate_bundle(json!({"ok": false, "message": p115_msg(e)})),
    };
    if data.get("state") == Some(&Value::Bool(false)) || is_truthy(data.get("errno")) {
        return failed_validate_bundle(
            json!({"ok": false, "message": human_error(&data, "Cookie 无效或已过期")}),
        );
    }
    let folder_name = if cid == "0" {
        "根目录".to_string()
    } else {
        data.get("path")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
            .map(|last| {
                let a = str_of(last.get("name"));
                if !a.is_empty() {
                    a
                } else {
                    str_of(last.get("n"))
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let n = str_of(data.get("name"));
                if !n.is_empty() {
                    n
                } else {
                    format!("CID {cid}")
                }
            })
    };

    // Sequential calls match `client.py::validate_p115` deterministic upstream order.
    let sign_res = fetch_offline_sign(client).await;
    let quota_res = fetch_offline_quota(client).await;
    let space_res = fetch_space_info(client).await;
    let quota = if quota_res.get("ok").and_then(Value::as_bool) == Some(true) {
        quota_res.get("quota").cloned().unwrap_or(Value::Null)
    } else {
        sign_res.get("quota").cloned().unwrap_or(Value::Null)
    };
    let quota_total = if quota_res.get("ok").and_then(Value::as_bool) == Some(true) {
        quota_res.get("quotaTotal").cloned().unwrap_or(Value::Null)
    } else {
        sign_res.get("quotaTotal").cloned().unwrap_or(Value::Null)
    };
    let mut out = if sign_res.get("ok").and_then(Value::as_bool) == Some(true) {
        json!({
            "ok": true,
            "message": "连通正常（目录 + 离线签名）",
            "userId": extract_uid(cookie),
            "folderCid": cid,
            "folderName": folder_name,
            "quota": quota,
            "quotaTotal": quota_total,
            "offlineLimit": sign_res.get("offlineLimit").cloned().unwrap_or(Value::Null),
        })
    } else {
        json!({
            "ok": true,
            "message": format!("目录可读，但离线签名失败：{}", str_of(sign_res.get("message"))),
            "userId": extract_uid(cookie),
            "folderCid": cid,
            "folderName": folder_name,
            "quota": quota,
            "quotaTotal": quota_total,
        })
    };
    if space_res.get("ok").and_then(Value::as_bool) == Some(true)
        && let Some(obj) = out.as_object_mut()
    {
        for key in [
            "spaceTotal",
            "spaceTotalText",
            "spaceUsed",
            "spaceUsedText",
            "spaceRemain",
            "spaceRemainText",
        ] {
            if let Some(v) = space_res.get(key) {
                obj.insert(key.to_string(), v.clone());
            }
        }
    }
    ValidateP115Bundle {
        result: out,
        sign_res,
        quota_res,
        space_res,
    }
}

pub async fn validate_p115(client: &P115Client, cookie: &str, folder_cid: &str) -> Value {
    validate_p115_bundle(client, cookie, folder_cid)
        .await
        .result
}

pub async fn list_folders(client: &P115Client, parent_cid: &str, offset: i64) -> Value {
    if let Some(bad) = require_cookie_parts(&client.cookie_string()) {
        return json!({"ok": false, "message": bad, "parentCid": "0", "path": [], "folders": [], "hasMore": false});
    }
    let cid = {
        let t = parent_cid.trim();
        if t.is_empty() {
            "0".to_string()
        } else {
            t.to_string()
        }
    };
    let url = P115Endpoints::join(&client.endpoints().webapi, "/files");
    let query = [
        ("aid".to_string(), "1".to_string()),
        ("cid".to_string(), cid.clone()),
        ("o".to_string(), "user_ptime".to_string()),
        ("asc".to_string(), "1".to_string()),
        ("offset".to_string(), offset.max(0).to_string()),
        ("show_dir".to_string(), "1".to_string()),
        ("limit".to_string(), "100".to_string()),
        ("type".to_string(), "0".to_string()),
        ("format".to_string(), "json".to_string()),
        ("star".to_string(), "0".to_string()),
        ("natsort".to_string(), "0".to_string()),
        ("fc_mix".to_string(), "0".to_string()),
    ];
    let data = match client.get_json(&url, &query).await {
        Ok(v) => v,
        Err(e) => {
            return json!({"ok": false, "message": p115_msg(e), "parentCid": cid, "path": [], "folders": [], "hasMore": false});
        }
    };
    if data.get("state") == Some(&Value::Bool(false)) || is_truthy(data.get("errno")) {
        return json!({"ok": false, "message": human_error(&data, "获取目录失败"), "parentCid": cid, "path": [], "folders": [], "hasMore": false});
    }
    let mut folders = Vec::new();
    if let Some(rows) = data.get("data").and_then(Value::as_array) {
        for item in rows {
            let cid_v = item.get("cid").cloned().unwrap_or(Value::Null);
            if cid_v.is_null() || str_of(Some(&cid_v)).is_empty() {
                continue;
            }
            if is_truthy(item.get("fid")) || is_truthy(item.get("sha")) {
                continue;
            }
            let id_str = str_of(Some(&cid_v));
            let n = str_of(item.get("n"));
            let name = if !n.is_empty() {
                n
            } else {
                let nm = str_of(item.get("name"));
                if !nm.is_empty() { nm } else { id_str.clone() }
            };
            folders.push(json!({"cid": id_str, "name": name}));
        }
    }
    let mut path: Vec<Value> = data
        .get("path")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|p| p.is_object())
                .map(|p| {
                    let default_zero = Value::String("0".to_string());
                    let cid_raw = p
                        .get("cid")
                        .filter(|v| !v.is_null())
                        .unwrap_or(&default_zero);
                    let cid_str = if str_of(Some(cid_raw)).is_empty() {
                        "0".to_string()
                    } else {
                        str_of(Some(cid_raw))
                    };
                    let n = str_of(p.get("name"));
                    let name = if !n.is_empty() {
                        n
                    } else {
                        let alt = str_of(p.get("n"));
                        if alt.is_empty() {
                            "根目录".into()
                        } else {
                            alt
                        }
                    };
                    json!({"cid": cid_str, "name": name})
                })
                .collect()
        })
        .unwrap_or_default();
    if path.is_empty() {
        path.push(json!({"cid": "0", "name": "根目录"}));
    }
    let raw_len = data
        .get("data")
        .and_then(Value::as_array)
        .map(|a| a.len() as i64)
        .unwrap_or(0);
    let count_num = {
        let v = data.get("count").or_else(|| data.get("total"));
        match v {
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
            Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
            _ => 0,
        }
    };
    let has_more = if count_num > 0 {
        offset.max(0) + raw_len < count_num
    } else {
        raw_len >= 100
    };
    json!({"ok": true, "message": "ok", "parentCid": cid, "path": path, "folders": folders, "hasMore": has_more})
}

pub async fn get_p115(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let raw = svc.inner.settings_p115().await;
    let data = p115_public(&raw, false);
    let configured = data
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    envelope_json(
        data,
        if configured {
            "configured"
        } else {
            "not_configured"
        },
        200,
    )
}

pub async fn get_p115_status(
    State(svc): State<PanService>,
    req: axum::extract::Request,
) -> Response {
    if let Err(r) = require_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let raw = svc.inner.settings_p115().await;
    let mut data = p115_public(&raw, false);
    data["authOk"] = json!(false);
    data["authError"] = json!("");
    if data.get("configured").and_then(Value::as_bool) != Some(true) {
        return envelope_json(data, "not_configured", 200);
    }
    let cookie = str_of(raw.get("cookie"));
    let cookie = cookie.trim().to_string();
    if cookie.is_empty() {
        return envelope_json(data, "not_configured", 200);
    }
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
    };
    let folder_cid = data
        .get("folderCid")
        .and_then(Value::as_str)
        .unwrap_or("0")
        .to_string();
    let bundle = validate_p115_bundle(&client, &cookie, &folder_cid).await;
    let auth_res = &bundle.result;
    if auth_res.get("ok").and_then(Value::as_bool) != Some(true) {
        let msg = {
            let m = str_of(auth_res.get("message"));
            if m.is_empty() {
                "Cookie 无效或已过期".into()
            } else {
                m
            }
        };
        data["authError"] = json!(msg);
        data["quota"] = Value::Null;
        data["quotaTotal"] = Value::Null;
        return envelope_json(data, "auth_failed", 200);
    }
    data["authOk"] = json!(true);
    let quota_res = &bundle.quota_res;
    if quota_res.get("ok").and_then(Value::as_bool) == Some(true) {
        data["quota"] = quota_res.get("quota").cloned().unwrap_or(Value::Null);
        data["quotaTotal"] = quota_res.get("quotaTotal").cloned().unwrap_or(Value::Null);
    } else {
        data["quota"] = Value::Null;
        data["quotaTotal"] = Value::Null;
        let m = str_of(quota_res.get("message"));
        data["quotaError"] = json!(if m.is_empty() {
            "额度读取失败".into()
        } else {
            m
        });
    }
    let space_res = &bundle.space_res;
    if space_res.get("ok").and_then(Value::as_bool) == Some(true) {
        for key in [
            "spaceTotal",
            "spaceTotalText",
            "spaceUsed",
            "spaceUsedText",
            "spaceRemain",
            "spaceRemainText",
        ] {
            if let Some(v) = space_res.get(key) {
                data[key] = v.clone();
            }
        }
    } else if is_truthy(auth_res.get("spaceTotalText")) {
        for key in [
            "spaceTotal",
            "spaceTotalText",
            "spaceUsed",
            "spaceUsedText",
            "spaceRemain",
            "spaceRemainText",
        ] {
            if let Some(v) = auth_res.get(key).filter(|v| !v.is_null()) {
                data[key] = v.clone();
            }
        }
    }
    let sign_res = &bundle.sign_res;
    if sign_res.get("ok").and_then(Value::as_bool) == Some(true)
        && sign_res.get("offlineLimit").is_some_and(|v| !v.is_null())
    {
        data["offlineLimit"] = sign_res["offlineLimit"].clone();
    }
    envelope_json(data, "ok", 200)
}

type TargetMap = BTreeMap<String, BTreeMap<String, String>>;

fn camel_targets_to_store(v: &Value) -> TargetMap {
    let mut out = TargetMap::new();
    if let Some(m) = v.as_object() {
        for (k, val) in m {
            let cid = val
                .get("folderCid")
                .and_then(Value::as_str)
                .unwrap_or("0")
                .to_string();
            let name = val
                .get("folderName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            out.insert(
                k.clone(),
                BTreeMap::from([
                    ("folder_cid".to_string(), cid),
                    ("folder_name".to_string(), name),
                ]),
            );
        }
    }
    out
}

fn store_targets_to_value(map: &TargetMap) -> Value {
    let mut out = Map::new();
    for (k, v) in map {
        out.insert(
            k.clone(),
            json!({
                "folder_cid": v.get("folder_cid").cloned().unwrap_or_default(),
                "folder_name": v.get("folder_name").cloned().unwrap_or_default(),
            }),
        );
    }
    Value::Object(out)
}

type BodyTargets = BTreeMap<String, (String, String)>;

fn parse_target_map(
    obj: &Map<String, Value>,
    names: &[&str],
) -> Result<Option<BodyTargets>, Response> {
    for name in names {
        if let Some(v) = obj.get(*name) {
            if v.is_null() {
                return Ok(None);
            }
            let Some(map) = v.as_object() else {
                return Err(validation_response(vec![FieldError::new(
                    vec!["body".to_string(), (*name).to_string()],
                    "dict_type",
                    "Input should be a valid dictionary",
                )]));
            };
            let mut out = BTreeMap::new();
            for (k, item) in map {
                if !item.is_object() {
                    return Err(validation_response(vec![FieldError::new(
                        vec!["body".to_string(), (*name).to_string(), k.clone()],
                        "dict_type",
                        "Input should be a valid dictionary",
                    )]));
                }
                match str_field(
                    item.as_object().unwrap(),
                    &["folder_cid", "folderCid"],
                    Some("0"),
                    true,
                ) {
                    Ok(cid) => match str_field(
                        item.as_object().unwrap(),
                        &["folder_name", "folderName"],
                        Some(""),
                        true,
                    ) {
                        Ok(fname) => {
                            out.insert(
                                k.clone(),
                                (cid.unwrap_or_else(|| "0".into()), fname.unwrap_or_default()),
                            );
                        }
                        Err(e) => {
                            return Err(crate::validate::one_field_err(FieldError {
                                loc: {
                                    let mut l = vec!["body".into(), (*name).to_string(), k.clone()];
                                    l.extend(e.loc.into_iter().skip(2));
                                    l
                                },
                                ..e
                            }));
                        }
                    },
                    Err(e) => return Err(crate::validate::one_field_err(e)),
                }
            }
            return Ok(Some(out));
        }
    }
    Ok(None)
}

fn targets_for_store(
    body_targets: Option<&BTreeMap<String, (String, String)>>,
    prev: &Value,
    fallback_cid: &str,
    fallback_name: &str,
) -> TargetMap {
    let mut merged = camel_targets_to_store(&p115_targets(Some(prev)));
    let empty = match body_targets {
        None => true,
        Some(m) => m.is_empty(),
    };
    if empty {
        merged.insert(
            "search".to_string(),
            BTreeMap::from([
                ("folder_cid".to_string(), fallback_cid.to_string()),
                ("folder_name".to_string(), fallback_name.to_string()),
            ]),
        );
    } else if let Some(items) = body_targets {
        for key in P115_SOURCES {
            if let Some((cid, name)) = items.get(key) {
                let c = cid.trim();
                merged.insert(
                    key.to_string(),
                    BTreeMap::from([
                        (
                            "folder_cid".to_string(),
                            if c.is_empty() {
                                "0".into()
                            } else {
                                c.to_string()
                            },
                        ),
                        ("folder_name".to_string(), name.trim().to_string()),
                    ]),
                );
            }
        }
    }
    merged
}

fn maker_targets_for_store(
    body_targets: Option<&BTreeMap<String, (String, String)>>,
    prev: &Value,
) -> Value {
    let raw_maker = p115_maker_targets(Some(prev));
    let mut merged: BTreeMap<String, (String, String)> = BTreeMap::new();
    if let Some(m) = raw_maker.as_object() {
        for (k, v) in m {
            merged.insert(
                k.clone(),
                (
                    v.get("folderCid")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    v.get("folderName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
            );
        }
    }
    if let Some(items) = body_targets
        && !items.is_empty()
    {
        for (rid, (cid, name)) in items {
            if let Some(entry) = merged.get_mut(rid) {
                let c = cid.trim();
                let n = name.trim();
                entry.0 = if !c.is_empty() {
                    c.to_string()
                } else if n.is_empty() {
                    String::new()
                } else {
                    "0".to_string()
                };
                entry.1 = n.to_string();
            }
        }
    }
    let mut out = Map::new();
    for (k, (cid, name)) in merged {
        if !cid.is_empty() || !name.is_empty() {
            out.insert(k, json!({"folder_cid": cid, "folder_name": name}));
        }
    }
    Value::Object(out)
}

pub async fn put_p115(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let cookie_in = match str_field(&obj, &["cookie"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let folder_cid_in = match str_field(&obj, &["folder_cid", "folderCid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let folder_name_in = match str_field(&obj, &["folder_name", "folderName"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let label_in = match str_field(&obj, &["label"], Some(""), false) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let do_validate = match bool_field(&obj, &["do_validate", "validate"], true) {
        Ok(v) => v,
        Err(e) => return crate::validate::one_field_err(e),
    };
    let body_targets = match parse_target_map(&obj, &["targets"]) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let body_maker = match parse_target_map(&obj, &["maker_targets", "makerTargets"]) {
        Ok(v) => v,
        Err(r) => return r,
    };

    let prev = svc.inner.settings_p115().await;
    let prev_cookie = prev
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let cookie = if cookie_in.trim().is_empty() {
        prev_cookie
    } else {
        cookie_in.trim().to_string()
    };
    let stored_targets = targets_for_store(
        body_targets.as_ref(),
        &prev,
        if folder_cid_in.trim().is_empty() {
            "0"
        } else {
            folder_cid_in.trim()
        },
        folder_name_in.trim(),
    );
    let search = stored_targets.get("search").cloned().unwrap_or_default();
    let mut folder_cid = search
        .get("folder_cid")
        .cloned()
        .unwrap_or_else(|| "0".into());
    if folder_cid.trim().is_empty() {
        folder_cid = "0".to_string();
    }
    let mut folder_name = search.get("folder_name").cloned().unwrap_or_default();
    let label = if label_in.trim().is_empty() {
        prev.get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        label_in.trim().to_string()
    };
    if cookie.is_empty() {
        return error_resp(axum::http::StatusCode::BAD_REQUEST, "请先填写 Cookie");
    }

    let mut quota = Value::Null;
    let mut quota_total = Value::Null;
    let mut message = "已保存".to_string();
    let mut extra = Map::new();
    if do_validate {
        let client = match svc.inner.client_for_cookie(&cookie).await {
            Ok(c) => c,
            Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
        };
        let check = validate_p115(&client, &cookie, &folder_cid).await;
        if check.get("ok").and_then(Value::as_bool) != Some(true) {
            let m = str_of(check.get("message"));
            return error_resp(
                axum::http::StatusCode::BAD_REQUEST,
                if m.is_empty() { "验证失败" } else { &m },
            );
        }
        if folder_name.is_empty() {
            folder_name = str_of(check.get("folderName"));
        }
        quota = check.get("quota").cloned().unwrap_or(Value::Null);
        quota_total = check.get("quotaTotal").cloned().unwrap_or(Value::Null);
        let m = str_of(check.get("message"));
        if !m.is_empty() {
            message = m;
        }
        for key in [
            "spaceTotal",
            "spaceTotalText",
            "spaceUsed",
            "spaceUsedText",
            "spaceRemain",
            "spaceRemainText",
            "offlineLimit",
        ] {
            if let Some(v) = check.get(key) {
                extra.insert(key.to_string(), v.clone());
            }
        }
    }
    let mut stored_targets = stored_targets;
    if let Some(search_entry) = stored_targets.get_mut("search") {
        search_entry.insert("folder_cid".to_string(), folder_cid.clone());
        search_entry.insert("folder_name".to_string(), folder_name.clone());
    }
    let targets_val = store_targets_to_value(&stored_targets);
    let maker_val = maker_targets_for_store(body_maker.as_ref(), &prev);
    let value = json!({
        "cookie": cookie,
        "folder_cid": folder_cid,
        "folder_name": folder_name,
        "label": label,
        "targets": targets_val,
        "maker_targets": maker_val,
    });
    let saved = match svc
        .inner
        .state
        .settings
        .update(P115_KEY, move |cur| {
            let mut base = cur.as_object().cloned().unwrap_or_default();
            if let Some(v) = value.as_object() {
                for (k, val) in v {
                    base.insert(k.clone(), val.clone());
                }
            }
            Value::Object(base)
        })
        .await
    {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    {
        let _fetch_guard = svc.inner.account_fetch_lock.lock().await;
        *svc.inner.account_cache.lock().await = None;
    }
    let mut data = p115_public(&saved, false);
    data["updated_at"] = json!(now_iso_utc());
    data["quota"] = quota;
    data["quotaTotal"] = quota_total;
    if let Some(obj) = data.as_object_mut() {
        for (k, v) in extra {
            obj.insert(k, v);
        }
    }
    envelope_json(data, &message, 200)
}

pub async fn p115_folders(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let cid = match str_field(&obj, &["cid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let cookie_body = match str_field(&obj, &["cookie"], None, true) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let prev = svc.inner.settings_p115().await;
    let prev_cookie = str_of(prev.get("cookie"));
    let cookie = if cookie_body.trim().is_empty() {
        prev_cookie.trim().to_string()
    } else {
        cookie_body.trim().to_string()
    };
    if cookie.is_empty() {
        return error_resp(axum::http::StatusCode::BAD_REQUEST, "请先配置 115 Cookie");
    }
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
    };
    let offset_raw = obj.get("offset").filter(|v| !v.is_null());
    let offset_val = offset_raw.and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    });
    let offset = match offset_val {
        Some(v) if v >= 0 => v,
        Some(_) => {
            return crate::validate::one_field_err(crate::validate::FieldError::new(
                vec!["body".to_string(), "offset".to_string()],
                "greater_than_equal",
                "Input should be greater than or equal to 0",
            ));
        }
        None if offset_raw.is_none() => 0,
        None => {
            return crate::validate::one_field_err(crate::validate::FieldError::new(
                vec!["body".to_string(), "offset".to_string()],
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            ));
        }
    };
    let result = list_folders(&client, &cid, offset).await;
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        let m = str_of(result.get("message"));
        return error_resp(
            axum::http::StatusCode::BAD_REQUEST,
            if m.is_empty() {
                "获取目录失败"
            } else {
                &m
            },
        );
    }
    let msg = str_of(result.get("message"));
    envelope_json(result, if msg.is_empty() { "ok" } else { &msg }, 200)
}

pub async fn p115_validate(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let cookie_body = match str_field(&obj, &["cookie"], None, true) {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let folder_cid_in = match str_field(&obj, &["folder_cid", "folderCid"], Some("0"), false) {
        Ok(v) => v.unwrap_or_else(|| "0".into()),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let prev = svc.inner.settings_p115().await;
    let prev_cookie = str_of(prev.get("cookie"));
    let cookie = if cookie_body.trim().is_empty() {
        prev_cookie.trim().to_string()
    } else {
        cookie_body.trim().to_string()
    };
    let folder_cid = if folder_cid_in.trim().is_empty() {
        let p = prev
            .get("folder_cid")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .trim();
        if p.is_empty() {
            "0".into()
        } else {
            p.to_string()
        }
    } else {
        folder_cid_in.trim().to_string()
    };
    if cookie.is_empty() {
        return error_resp(axum::http::StatusCode::BAD_REQUEST, "请先填写 115 Cookie");
    }
    let client = match svc.inner.client_for_cookie(&cookie).await {
        Ok(c) => c,
        Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
    };
    let result = validate_p115(&client, &cookie, &folder_cid).await;
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        let m = str_of(result.get("message"));
        return error_resp(
            axum::http::StatusCode::BAD_REQUEST,
            if m.is_empty() { "测试失败" } else { &m },
        );
    }
    let msg = str_of(result.get("message"));
    envelope_json(result, if msg.is_empty() { "ok" } else { &msg }, 200)
}

pub async fn qrcode_start(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let bytes = match to_bytes(req.into_body(), 4 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return error_resp(
                axum::http::StatusCode::BAD_REQUEST,
                &format!("读取请求体失败：{e}"),
            );
        }
    };
    let trimmed = bytes
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let obj = if trimmed.is_empty() || trimmed == b"null" {
        Map::new()
    } else {
        match parse_json_map(&bytes, true) {
            Ok(o) => o,
            Err(r) => return r,
        }
    };
    let app = match str_field(&obj, &["app"], Some("alipaymini"), false) {
        Ok(v) => v.unwrap_or_else(|| "alipaymini".into()),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let client = match svc.inner.client_for_cookie("").await {
        Ok(c) => c,
        Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
    };
    match client.qr_start(&app).await {
        Ok(res) => envelope_json(
            json!({
                "uid": res.uid,
                "time": res.time,
                "sign": res.sign,
                "qrImage": qr_svg_data_uri(&res.qrcode),
                "qrcode": res.qrcode,
                "app": res.app,
                "apps": rexhub_drive115::qr::qr_apps(),
            }),
            if res.message.is_empty() {
                "ok"
            } else {
                &res.message
            },
            200,
        ),
        Err(e) => {
            let m = p115_msg(e);
            let detail = if m.is_empty() {
                "获取二维码失败".to_string()
            } else {
                format!("无法获取二维码：{m}")
            };
            error_resp(axum::http::StatusCode::BAD_REQUEST, &detail)
        }
    }
}

pub async fn qrcode_status(State(svc): State<PanService>, req: axum::extract::Request) -> Response {
    if let Err(r) = require_admin_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let uid = match obj.get("uid") {
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return crate::validate::one_field_err(FieldError::new(
                vec!["body".into(), "uid".into()],
                "string_type",
                "Input should be a valid string",
            ));
        }
        None => return crate::validate::one_field_err(missing_err("body", "uid")),
    };
    let time = match obj.get("time") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => {
            return crate::validate::one_field_err(FieldError::new(
                vec!["body".into(), "time".into()],
                "string_type",
                "time 应为字符串或整数",
            ));
        }
        None => return crate::validate::one_field_err(missing_err("body", "time")),
    };
    let sign = match obj.get("sign") {
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return crate::validate::one_field_err(FieldError::new(
                vec!["body".into(), "sign".into()],
                "string_type",
                "Input should be a valid string",
            ));
        }
        None => return crate::validate::one_field_err(missing_err("body", "sign")),
    };
    let client = match svc.inner.client_for_cookie("").await {
        Ok(c) => c,
        Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
    };
    match client.qr_status(&uid, &time, &sign).await {
        Ok(res) if res.ok => envelope_json(
            json!({"status": res.status, "statusLabel": res.status_label, "done": res.done, "expired": res.expired}),
            if res.message.is_empty() {
                "ok"
            } else {
                &res.message
            },
            200,
        ),
        Ok(res) => error_resp(axum::http::StatusCode::BAD_REQUEST, &res.message),
        Err(e) => {
            let m = p115_msg(e);
            error_resp(
                axum::http::StatusCode::BAD_REQUEST,
                if m.is_empty() {
                    "查询扫码状态失败"
                } else {
                    &m
                },
            )
        }
    }
}

pub async fn qrcode_complete(
    State(svc): State<PanService>,
    req: axum::extract::Request,
) -> Response {
    if let Err(r) = require_admin_user(&svc.inner.state, req.headers()).await {
        return r;
    }
    let obj = match read_body_json(req, false).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let uid = match obj.get("uid") {
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return crate::validate::one_field_err(FieldError::new(
                vec!["body".into(), "uid".into()],
                "string_type",
                "Input should be a valid string",
            ));
        }
        None => return crate::validate::one_field_err(missing_err("body", "uid")),
    };
    let app = match str_field(&obj, &["app"], Some("alipaymini"), false) {
        Ok(v) => v.unwrap_or_else(|| "alipaymini".into()),
        Err(e) => return crate::validate::one_field_err(e),
    };
    let save = match bool_field(&obj, &["save"], true) {
        Ok(v) => v,
        Err(e) => return crate::validate::one_field_err(e),
    };
    let client = match svc.inner.client_for_cookie("").await {
        Ok(c) => c,
        Err(e) => return error_resp(axum::http::StatusCode::BAD_REQUEST, &e),
    };
    let result = match client.qr_complete(&uid, &app).await {
        Ok(r) if r.ok => r,
        Ok(r) => {
            return error_resp(
                axum::http::StatusCode::BAD_REQUEST,
                if r.message.is_empty() {
                    "扫码登录失败"
                } else {
                    &r.message
                },
            );
        }
        Err(e) => {
            let m = p115_msg(e);
            return error_resp(
                axum::http::StatusCode::BAD_REQUEST,
                if m.is_empty() {
                    "扫码登录失败"
                } else {
                    &m
                },
            );
        }
    };
    let cookie = result.cookie.trim().to_string();
    if save && !cookie.is_empty() {
        let prev = svc.inner.settings_p115().await;
        let targets_norm = p115_targets(Some(&prev));
        let search = targets_norm
            .get("search")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let search_cid = search
            .get("folderCid")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string();
        let search_name = search
            .get("folderName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let targets = targets_for_store(None, &prev, &search_cid, &search_name);
        let value = json!({
            "cookie": cookie,
            "folder_cid": search_cid,
            "folder_name": search_name,
            "label": str_of(prev.get("label")),
            "targets": store_targets_to_value(&targets),
        });
        let saved = match svc
            .inner
            .state
            .settings
            .update(P115_KEY, move |cur| {
                let mut base = cur.as_object().cloned().unwrap_or_default();
                if let Some(v) = value.as_object() {
                    for (k, val) in v {
                        base.insert(k.clone(), val.clone());
                    }
                }
                Value::Object(base)
            })
            .await
        {
            Ok(v) => v,
            Err(e) => return e.into_response(),
        };
        {
            let _fetch_guard = svc.inner.account_fetch_lock.lock().await;
            *svc.inner.account_cache.lock().await = None;
        }
        let mut public = p115_public(&saved, false);
        public["updated_at"] = json!(now_iso_utc());
        public["saved"] = json!(true);
        return envelope_json(public, "扫码登录成功，已保存 Cookie", 200);
    }
    envelope_json(
        json!({"app": result.app, "hasCookie": !cookie.is_empty(), "saved": false}),
        if result.message.is_empty() {
            "扫码登录成功"
        } else {
            &result.message
        },
        200,
    )
}

/// 生成与 Python `qrlogin.qr_image` 等价的 SVG data URL（ECC level M、scale=4、border=0、深/浅色一致）。
pub(crate) fn qr_svg_data_uri(text: &str) -> Value {
    if text.trim().is_empty() {
        return Value::Null;
    }
    let Ok(code) = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
    else {
        return Value::Null;
    };
    let w = code.width();
    let mut d = String::with_capacity(w * w * 3);
    for y in 0..w {
        let mut x = 0;
        while x < w {
            if code[(x, y)] == qrcode::types::Color::Dark {
                let start = x;
                while x < w && code[(x, y)] == qrcode::types::Color::Dark {
                    x += 1;
                }
                let len = x - start;
                d.push_str(&format!("M{start} {y}h{len}v1h-{len}z"));
            } else {
                x += 1;
            }
        }
    }
    let side = w * 4;
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{side}' height='{side}' viewBox='0 0 {w} {w}' class='segno'><rect width='{w}' height='{w}' fill='#FFFFFF'/><path fill='#0F172A' d='{d}'/></svg>"
    );
    const SVG_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'<')
        .add(b'>')
        .add(b'\'')
        .add(b'"')
        .add(b'#')
        .add(b'%');
    let enc = percent_encoding::utf8_percent_encode(&svg, SVG_SET);
    Value::String(format!("data:image/svg+xml;charset=utf-8,{enc}"))
}

#[cfg(test)]
mod qr_tests {
    #[test]
    fn qr_svg_uri_is_valid_and_nonempty() {
        let v = super::qr_svg_data_uri("https://example.com/abc");
        let s = v.as_str().expect("qrImage is a data URI string");
        assert!(s.starts_with("data:image/svg+xml;charset=utf-8,%3Csvg"));
        assert!(s.contains("%230F172A"));
        assert!(super::qr_svg_data_uri("").is_null());
    }
}
