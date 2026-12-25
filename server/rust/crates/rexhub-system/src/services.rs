use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{delete, get, post};
use futures::StreamExt;
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::net::TcpStream;

use rexhub_core::CoreState;
use rexhub_core::http::HttpClientOptions;
use rexhub_core::serde_util::parse_i64;

use crate::state::{ProbeCacheEntry, SystemState};
use crate::util::{
    HError, HResult, PField, clean_port, json_resp, parse_pydantic_body, py_str, py_truthy,
    require_admin_routes, require_session_guard, truncate_chars,
};

pub const PROBE_TIMEOUT_SECS: f64 = 1.0;
pub const PROBE_TTL_SECS: f64 = 15.0;

pub const CATEGORIES: [(&str, &str); 8] = [
    ("indexer", "索引器"),
    ("database", "数据库"),
    ("media", "媒体服务"),
    ("playback", "在线播放"),
    ("download", "下载器"),
    ("source", "内容源"),
    ("api", "接口服务"),
    ("other", "其他"),
];

pub const SOURCE_KINDS: [(&str, &str); 1] = [("shortdrama", "短剧源")];

pub fn category_label(key: &str) -> &'static str {
    CATEGORIES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, label)| *label)
        .unwrap_or("其他")
}

#[derive(Debug, Clone)]
pub struct ServiceBody {
    pub id: String,
    pub name: String,
    pub category: String,
    pub section: String,
    pub host: String,
    pub port: i64,
    pub url: String,
    pub api_base: String,
    pub source_kind: String,
    pub protocol: String,
    pub enabled: bool,
    pub username: String,
    pub password: String,
    pub database: String,
    pub api_key: String,
    pub notes: String,
    pub endpoints: Map<String, Value>,
    pub ui: Map<String, Value>,
}

fn service_specs() -> Vec<PField> {
    vec![
        PField::Str {
            name: "id",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "name",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "category",
            alias: None,
            required: false,
            min: 0,
            default: "other",
        },
        PField::Str {
            name: "section",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "host",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Int {
            name: "port",
            default: 0,
        },
        PField::Str {
            name: "url",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "api_base",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "source_kind",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "protocol",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Bool {
            name: "enabled",
            alias: None,
            default: Some(true),
        },
        PField::Str {
            name: "username",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "password",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "database",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "api_key",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "notes",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Map { name: "endpoints" },
        PField::Map { name: "ui" },
    ]
}

async fn parse_service_body(req: Request) -> HResult<ServiceBody> {
    let mut it = parse_pydantic_body(req, &service_specs())
        .await?
        .into_iter();
    let next_s = |it: &mut std::vec::IntoIter<Value>| {
        it.next()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default()
    };
    let id = next_s(&mut it);
    let name = next_s(&mut it);
    let category = next_s(&mut it);
    let section = next_s(&mut it);
    let host = next_s(&mut it);
    let port = it.next().and_then(|v| v.as_i64()).unwrap_or(0);
    let url = next_s(&mut it);
    let api_base = next_s(&mut it);
    let source_kind = next_s(&mut it);
    let protocol = next_s(&mut it);
    let enabled = it.next().and_then(|v| v.as_bool()).unwrap_or(true);
    let username = next_s(&mut it);
    let password = next_s(&mut it);
    let database = next_s(&mut it);
    let api_key = next_s(&mut it);
    let notes = next_s(&mut it);
    let endpoints = it
        .next()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let ui = it
        .next()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    Ok(ServiceBody {
        id,
        name,
        category,
        section,
        host,
        port,
        url,
        api_base,
        source_kind,
        protocol,
        enabled,
        username,
        password,
        database,
        api_key,
        notes,
        endpoints,
        ui,
    })
}

async fn parse_service_probe_body(req: Request) -> HResult<ServiceProbeBody> {
    let specs = [
        PField::Str {
            name: "host",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Int {
            name: "port",
            default: 0,
        },
        PField::Str {
            name: "api_base",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "url",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
    ];
    let mut it = parse_pydantic_body(req, &specs).await?.into_iter();
    let host = it
        .next()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let port = it.next().and_then(|v| v.as_i64()).unwrap_or(0);
    let api_base = it
        .next()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let url = it
        .next()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    Ok(ServiceProbeBody {
        host,
        port,
        api_base,
        url,
    })
}

impl ServiceBody {
    /// Mirror FastAPI `body.model_dump()` (all keys present with defaults filled in).
    pub fn to_store_payload(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("name".into(), json!(self.name));
        m.insert("category".into(), json!(self.category));
        m.insert("section".into(), json!(self.section));
        m.insert("host".into(), json!(self.host));
        m.insert("port".into(), json!(self.port));
        m.insert("url".into(), json!(self.url));
        m.insert("api_base".into(), json!(self.api_base));
        m.insert("source_kind".into(), json!(self.source_kind));
        m.insert("protocol".into(), json!(self.protocol));
        m.insert("enabled".into(), json!(self.enabled));
        m.insert("username".into(), json!(self.username));
        m.insert("password".into(), json!(self.password));
        m.insert("database".into(), json!(self.database));
        m.insert("api_key".into(), json!(self.api_key));
        m.insert("notes".into(), json!(self.notes));
        m.insert("endpoints".into(), Value::Object(self.endpoints.clone()));
        m.insert("ui".into(), Value::Object(self.ui.clone()));
        m
    }
}

#[derive(Debug, Clone)]
pub struct ServiceProbeBody {
    pub host: String,
    pub port: i64,
    pub api_base: String,
    pub url: String,
}

pub fn router() -> Router<Arc<SystemState>> {
    Router::new()
        .route(
            "/api/admin/services",
            get(admin_list_services).post(admin_save_service),
        )
        .route("/api/admin/services/probe", post(admin_probe_service))
        .route(
            "/api/admin/services/{service_id}",
            delete(admin_delete_service),
        )
        .route("/api/services", get(app_list_services))
}

fn services_path(core: &CoreState) -> std::path::PathBuf {
    core.paths.rexhub_data_dir.join("services.json")
}

fn read_items_from_value(raw: Option<Value>) -> Vec<Map<String, Value>> {
    let Some(arr) = raw
        .filter(|v| v.is_array())
        .and_then(|v| v.as_array().cloned())
    else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|item| {
            let map = item.as_object()?.clone();
            if py_truthy(map.get("id")) {
                Some(map)
            } else {
                None
            }
        })
        .collect()
}

pub fn list_services_raw(core: &CoreState) -> Vec<Map<String, Value>> {
    read_items_from_value(core.json.read_value(&services_path(core)))
}

fn clean_text(payload: &Map<String, Value>, key: &str, limit: usize) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s.trim(), limit))
        .unwrap_or_default()
}

fn clean_bool_val(value: Option<&Value>, default: bool) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let t = s.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "1" | "true" | "yes" | "on") {
                true
            } else if matches!(t.as_str(), "0" | "false" | "no" | "off") {
                false
            } else {
                default
            }
        }
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(default),
        _ => default,
    }
}

fn clean_map(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn now_unix_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_unix_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

static SLUG_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());

fn slug(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let base = SLUG_RE
        .replace_all(&lower, "-")
        .trim_matches('-')
        .to_string();
    if base.is_empty() {
        format!("svc-{}", now_unix_secs())
    } else {
        base
    }
}

pub async fn save_service(
    app: &Arc<SystemState>,
    payload: &Map<String, Value>,
) -> Result<Value, (u16, String)> {
    let sid = clean_text(payload, "id", 64);
    let name = clean_text(payload, "name", 64);
    if name.is_empty() {
        return Err((400, "请填写服务名称".to_string()));
    }
    let a_api_base = clean_text(payload, "api_base", 300);
    let raw_base = if a_api_base.is_empty() {
        clean_text(payload, "url", 300)
    } else {
        a_api_base
    };
    let api_base = raw_base.trim_end_matches('/').to_string();
    let host_in = clean_text(payload, "host", 128);
    let port_in = clean_port(payload.get("port"));

    let (host, port) = if host_in.is_empty() && !api_base.is_empty() {
        let parsed = url::Url::parse(&api_base).ok();
        let h = parsed
            .as_ref()
            .and_then(|u| u.host_str())
            .unwrap_or("")
            .to_string();
        let p = if port_in != 0 {
            port_in
        } else {
            parsed.and_then(|u| u.port()).map(i64::from).unwrap_or(0)
        };
        (h, p)
    } else {
        (host_in, port_in)
    };

    if host.is_empty() && api_base.is_empty() {
        return Err((400, "请填写主机地址或服务地址".to_string()));
    }
    if port == 0 && api_base.is_empty() {
        return Err((400, "请填写有效端口".to_string()));
    }

    let result_slot: Arc<std::sync::Mutex<Option<(String, bool)>>> =
        Arc::new(std::sync::Mutex::new(None));
    let slot_for_closure = result_slot.clone();
    let payload_owned = payload.clone();
    let path = services_path(&app.core);
    app.core
        .json
        .update_value(&path, json!([]), move |cur| {
            let mut items = read_items_from_value(Some(cur));
            let pos = items
                .iter()
                .position(|it| it.get("id").and_then(Value::as_str) == Some(sid.as_str()));
            let is_new = pos.is_none();
            let mut row = match pos {
                Some(p) => items[p].clone(),
                None => {
                    let mut m = Map::new();
                    let base_id = if sid.is_empty() {
                        slug(&name)
                    } else {
                        sid.clone()
                    };
                    let unique_id = if items
                        .iter()
                        .any(|it| it.get("id").and_then(Value::as_str) == Some(base_id.as_str()))
                    {
                        format!("{base_id}-{}", now_unix_secs())
                    } else {
                        base_id
                    };
                    m.insert("id".into(), Value::String(unique_id));
                    m.insert("password".into(), Value::String(String::new()));
                    m
                }
            };
            row.insert("name".into(), Value::String(name.clone()));
            let cat = clean_text(&payload_owned, "category", 24);
            row.insert(
                "category".into(),
                Value::String(if cat.is_empty() {
                    "other".to_string()
                } else {
                    cat
                }),
            );
            row.insert("host".into(), Value::String(host.clone()));
            row.insert("port".into(), json!(port));
            row.insert(
                "url".into(),
                Value::String(clean_text(&payload_owned, "url", 300)),
            );
            row.insert("api_base".into(), Value::String(api_base.clone()));
            row.insert(
                "source_kind".into(),
                Value::String(clean_text(&payload_owned, "source_kind", 32)),
            );
            row.insert(
                "protocol".into(),
                Value::String(clean_text(&payload_owned, "protocol", 32)),
            );
            row.insert(
                "notes".into(),
                Value::String(clean_text(&payload_owned, "notes", 300)),
            );
            row.insert("updated_at".into(), json!(now_unix_secs()));

            for (key, limit) in [("username", 128), ("database", 128), ("api_key", 256)] {
                let value = clean_text(&payload_owned, key, limit);
                if !value.is_empty() {
                    row.insert(key.into(), Value::String(value));
                }
            }
            let section = clean_text(&payload_owned, "section", 24);
            if !section.is_empty() {
                row.insert("section".into(), Value::String(section));
            } else if payload_owned.contains_key("section") {
                row.remove("section");
            }
            let endpoints = clean_map(payload_owned.get("endpoints"));
            if !endpoints.is_empty() {
                row.insert("endpoints".into(), Value::Object(endpoints));
            } else if payload_owned.contains_key("endpoints") {
                row.remove("endpoints");
            }
            let ui = clean_map(payload_owned.get("ui"));
            if !ui.is_empty() {
                row.insert("ui".into(), Value::Object(ui));
            } else if payload_owned.contains_key("ui") {
                row.remove("ui");
            }
            let prev_enabled = row.get("enabled");
            let enabled = clean_bool_val(
                payload_owned.get("enabled"),
                clean_bool_val(prev_enabled, true),
            );
            row.insert("enabled".into(), Value::Bool(enabled));
            if let Some(pass) = payload_owned.get("password").and_then(Value::as_str) {
                let p = pass.trim();
                if !p.is_empty() {
                    row.insert("password".into(), Value::String(truncate_chars(p, 200)));
                }
            }
            let row_id = py_str(row.get("id"));
            match pos {
                Some(p) => items[p] = row.clone(),
                None => items.push(row.clone()),
            }
            if let Ok(mut slot) = slot_for_closure.lock() {
                *slot = Some((row_id, is_new));
            }
            let arr: Vec<Value> = items.into_iter().map(Value::Object).collect();
            Value::Array(arr)
        })
        .map_err(|e| (500, e.to_string()))?;

    let (row_id, is_new) = result_slot
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .unwrap_or_else(|| (String::new(), false));
    if let Ok(mut cache) = app.probe_cache.lock() {
        cache.remove(&row_id);
    }
    Ok(json!({ "ok": true, "id": row_id, "created": is_new }))
}

pub async fn delete_service(app: &Arc<SystemState>, sid: &str) -> Result<bool, String> {
    let sid_owned = sid.to_string();
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = deleted.clone();
    let path = services_path(&app.core);
    app.core
        .json
        .update_value(&path, json!([]), move |cur| {
            let items = read_items_from_value(Some(cur));
            let remain: Vec<Map<String, Value>> = items
                .iter()
                .filter(|it| it.get("id").and_then(Value::as_str) != Some(sid_owned.as_str()))
                .cloned()
                .collect();
            if remain.len() == items.len() {
                flag.store(false, std::sync::atomic::Ordering::SeqCst);
                return Value::Array(items.into_iter().map(Value::Object).collect());
            }
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Value::Array(remain.into_iter().map(Value::Object).collect())
        })
        .map_err(|e| e.to_string())?;
    let did = deleted.load(std::sync::atomic::Ordering::SeqCst);
    if did && let Ok(mut cache) = app.probe_cache.lock() {
        cache.remove(sid);
    }
    Ok(did)
}

async fn probe_host(core: &CoreState, host: &str, port: u16) -> Value {
    let _ = core;
    let started = Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs_f64(PROBE_TIMEOUT_SECS),
        TcpStream::connect((host, port)),
    )
    .await;
    match res {
        Ok(Ok(_stream)) => {
            let ms = started.elapsed().as_millis() as i64;
            json!({ "online": true, "latency": ms })
        }
        _ => json!({ "online": false, "latency": null }),
    }
}

async fn probe_http(core: &CoreState, url: &str) -> Value {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return json!({ "online": false, "latency": null });
    }
    let opts = HttpClientOptions::new()
        .with_timeout_secs(2)
        .with_connect_timeout_secs(1)
        .with_redirects(true, 5);
    let client = core.http.client(opts);
    let started = Instant::now();
    let res = client
        .head(url)
        .header(axum::http::header::ACCEPT, "*/*")
        .timeout(Duration::from_secs_f64(PROBE_TIMEOUT_SECS))
        .send()
        .await;
    match res {
        Ok(_) => {
            let ms = started.elapsed().as_millis() as i64;
            json!({ "online": true, "latency": ms })
        }
        Err(_) => json!({ "online": false, "latency": null }),
    }
}

pub async fn probe_target(
    core: &CoreState,
    host: &str,
    port: i64,
    api_base: &str,
    url: &str,
) -> Value {
    let clean_host = host.trim();
    let clean_port = clean_port(Some(&json!(port)));
    if !clean_host.is_empty() && clean_port != 0 {
        return probe_host(core, clean_host, clean_port as u16).await;
    }
    let base_raw = if !api_base.is_empty() { api_base } else { url };
    let mut target = base_raw.trim().trim_end_matches('/').to_string();
    if target.is_empty() && !clean_host.is_empty() {
        target = format!("http://{clean_host}");
    }
    if clean_port == 0
        && !target.is_empty()
        && let Ok(parsed) = url::Url::parse(&target)
        && let Some(p) = parsed.port()
        && p != 0
    {
        return probe_host(core, parsed.host_str().unwrap_or(""), p).await;
    }
    probe_http(core, &target).await
}

async fn probe_item(app: Arc<SystemState>, item: Map<String, Value>) -> (String, Value) {
    let id = py_str(item.get("id"));
    {
        let now = now_unix_f64();
        let cache = app.probe_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&id)
            && now - hit.at < PROBE_TTL_SECS
        {
            let mut v = json!({ "online": hit.online, "latency": hit.latency });
            v["at"] = json!(hit.at);
            return (id, v);
        }
    }
    let host = py_str(item.get("host"));
    let port = clean_port(item.get("port"));
    let result = if !host.is_empty() && port != 0 {
        probe_host(&app.core, &host, port as u16).await
    } else {
        let base = item
            .get("api_base")
            .filter(|v| py_truthy(Some(v)))
            .or_else(|| item.get("url"));
        probe_http(&app.core, &py_str(base)).await
    };
    let at = now_unix_f64();
    let online = result
        .get("online")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let latency = result.get("latency").and_then(Value::as_i64);
    if let Ok(mut cache) = app.probe_cache.lock() {
        cache.insert(
            id.clone(),
            ProbeCacheEntry {
                at,
                online,
                latency,
            },
        );
    }
    let mut v = result;
    v["at"] = json!(at);
    (id, v)
}

const PUBLIC_FIELDS: [&str; 17] = [
    "id",
    "name",
    "category",
    "section",
    "host",
    "port",
    "url",
    "api_base",
    "source_kind",
    "protocol",
    "enabled",
    "endpoints",
    "ui",
    "notes",
    "updated_at",
    "online",
    "latency",
];

fn public_service(item: &Map<String, Value>) -> Value {
    let mut view = Map::new();
    for key in PUBLIC_FIELDS {
        if let Some(v) = item.get(key) {
            view.insert(key.to_string(), v.clone());
        }
    }
    let cat = py_str(item.get("category").filter(|v| py_truthy(Some(v))));
    view.insert(
        "categoryLabel".into(),
        Value::String(category_label(&cat).to_string()),
    );
    Value::Object(view)
}

async fn admin_list_services(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
) -> HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let items: Vec<Value> = list_services_raw(&app.core)
        .iter()
        .map(public_service)
        .collect();
    let categories: Vec<Value> = CATEGORIES
        .iter()
        .map(|(k, l)| json!({ "key": k, "label": l }))
        .collect();
    let source_kinds: Vec<Value> = SOURCE_KINDS
        .iter()
        .map(|(k, l)| json!({ "key": k, "label": l }))
        .collect();
    Ok(json_resp(json!({
        "items": items,
        "categories": categories,
        "sourceKinds": source_kinds,
    })))
}

async fn admin_save_service(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let body = parse_service_body(req).await?;
    let payload = body.to_store_payload();
    match save_service(&app, &payload).await {
        Ok(v) => Ok(json_resp(v)),
        Err((status, msg)) => Err(HError::http(
            axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_REQUEST),
            msg,
        )),
    }
}

async fn admin_probe_service(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    req: Request,
) -> HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let body = parse_service_probe_body(req).await?;
    let res = probe_target(&app.core, &body.host, body.port, &body.api_base, &body.url).await;
    Ok(json_resp(res))
}

async fn admin_delete_service(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
    Path(service_id): Path<String>,
) -> HResult<Response> {
    require_admin_routes(&app.core, &headers).await?;
    let ok = delete_service(&app, &service_id)
        .await
        .map_err(HError::internal)?;
    if !ok {
        return Err(HError::not_found("服务不存在"));
    }
    Ok(json_resp(json!({ "ok": true })))
}

async fn app_list_services(
    State(app): State<Arc<SystemState>>,
    headers: HeaderMap,
) -> HResult<Response> {
    require_session_guard(&app.core, &headers).await?;
    let items = list_services_raw(&app.core);
    if items.is_empty() {
        return Ok(json_resp(json!({ "items": [] })));
    }
    let results: Vec<(String, Value)> = futures::stream::iter(
        items
            .iter()
            .cloned()
            .map(|it: Map<String, Value>| probe_item(app.clone(), it)),
    )
    .buffer_unordered(8)
    .collect()
    .await;
    let probes: HashMap<String, Value> = results.into_iter().collect();
    let cards: Vec<Value> = items
        .iter()
        .map(|item| {
            let id = py_str(item.get("id"));
            let cat_raw = item
                .get("category")
                .filter(|v| py_truthy(Some(v)))
                .map(|v| py_str(Some(v)))
                .unwrap_or_else(|| "other".to_string());
            let port = match item.get("port").filter(|v| py_truthy(Some(v))) {
                Some(v) => parse_i64(v).unwrap_or(0),
                None => 0,
            };
            let enabled = match item.get("enabled") {
                None => true,
                Some(v) => py_truthy(Some(v)),
            };
            let ui = item
                .get("ui")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let empty = json!({});
            let probe = probes.get(&id).unwrap_or(&empty);
            json!({
                "id": id,
                "name": py_str(item.get("name")),
                "category": cat_raw.clone(),
                "categoryLabel": category_label(&cat_raw),
                "section": py_str(item.get("section")),
                "host": py_str(item.get("host")),
                "port": port,
                "url": py_str(item.get("url")),
                "api_base": py_str(item.get("api_base")),
                "source_kind": py_str(item.get("source_kind")),
                "protocol": py_str(item.get("protocol")),
                "enabled": enabled,
                "ui": ui,
                "notes": py_str(item.get("notes")),
                "online": probe.get("online").and_then(Value::as_bool),
                "latency": probe.get("latency").and_then(Value::as_i64),
            })
        })
        .collect();
    Ok(json_resp(json!({ "items": cards })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rexhub_core::AppPaths;
    use tempfile::TempDir;

    async fn make_app() -> (TempDir, Arc<SystemState>) {
        let dir = TempDir::new().unwrap();
        let core = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
            .await
            .unwrap();
        let app = SystemState::new(core);
        (dir, app)
    }

    #[test]
    fn category_labels_and_store_payload_keys() {
        assert_eq!(category_label("indexer"), "索引器");
        assert_eq!(category_label("unknown-cat"), "其他");
        assert_eq!(category_label(""), "其他");
        assert_eq!(SOURCE_KINDS[0], ("shortdrama", "短剧源"));
        let body = ServiceBody {
            id: String::new(),
            name: "x".into(),
            category: "other".into(),
            section: String::new(),
            host: String::new(),
            port: 0,
            url: String::new(),
            api_base: String::new(),
            source_kind: String::new(),
            protocol: String::new(),
            enabled: true,
            username: String::new(),
            password: String::new(),
            database: String::new(),
            api_key: String::new(),
            notes: String::new(),
            endpoints: Map::new(),
            ui: Map::new(),
        };
        assert_eq!(body.to_store_payload().len(), 18);
    }

    #[tokio::test]
    async fn services_store_format_credentials_and_shortdrama_compat() {
        let (dir, app) = make_app().await;
        let mut body = ServiceBody {
            id: String::new(),
            name: "ShortDrama Hub".into(),
            category: "source".into(),
            section: "nas".into(),
            host: String::new(),
            port: 0,
            url: String::new(),
            api_base: "http://127.0.0.1:18999/api/".into(),
            source_kind: "shortdrama".into(),
            protocol: "http".into(),
            enabled: true,
            username: "admin".into(),
            password: "secret-pass".into(),
            database: "db1".into(),
            api_key: "key-abc".into(),
            notes: "note".into(),
            endpoints: Map::from_iter([("api".into(), json!("/v1"))]),
            ui: Map::from_iter([("color".into(), json!("#fff"))]),
        };
        let payload = body.to_store_payload();
        let created = save_service(&app, &payload).await.unwrap();
        assert_eq!(created["created"], true);
        let id1 = py_str(created.get("id"));
        assert_eq!(id1, "shortdrama-hub");

        let path = services_path(&app.core);
        assert!(path.starts_with(dir.path().join("data/rexhub")));
        let raw = app.core.json.read_value(&path).unwrap();
        let row = raw[0].as_object().unwrap();
        assert_eq!(row["source_kind"], "shortdrama");
        assert_eq!(row["api_base"], "http://127.0.0.1:18999/api");
        assert_eq!(row["host"], "127.0.0.1");
        assert_eq!(row["port"], 18999);
        assert_eq!(row["password"], "secret-pass");
        assert_eq!(row["api_key"], "key-abc");
        assert_eq!(row["section"], "nas");

        // Second save via full ServiceBody (empty creds, empty section/ui) preserves creds,
        // removes empty section/ui, preserves unknown custom keys.
        body.id = id1.clone();
        body.password.clear();
        body.api_key.clear();
        body.username.clear();
        body.section.clear();
        body.ui = Map::new();
        let payload2 = body.to_store_payload();
        let updated = save_service(&app, &payload2).await.unwrap();
        assert_eq!(updated["created"], false);
        assert_eq!(updated["id"], id1);

        let raw2 = app.core.json.read_value(&path).unwrap();
        let rows = raw2.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let r2 = rows[0].as_object().unwrap();
        assert_eq!(r2["password"], "secret-pass");
        assert_eq!(r2["api_key"], "key-abc");
        assert_eq!(r2["username"], "admin");
        assert!(!r2.contains_key("section"));
        assert!(!r2.contains_key("ui"));
        assert!(r2.contains_key("updated_at"));

        assert!(delete_service(&app, &id1).await.unwrap());
        assert!(!delete_service(&app, &id1).await.unwrap());
        assert_eq!(list_services_raw(&app.core).len(), 0);
    }

    #[tokio::test]
    async fn save_service_validation_messages() {
        let (_dir, app) = make_app().await;
        let mut m = Map::new();
        assert_eq!(
            save_service(&app, &m).await.unwrap_err().1,
            "请填写服务名称"
        );
        m.insert("name".into(), json!("svc"));
        assert_eq!(
            save_service(&app, &m).await.unwrap_err().1,
            "请填写主机地址或服务地址"
        );
        m.insert("host".into(), json!("192.168.1.5"));
        assert_eq!(
            save_service(&app, &m).await.unwrap_err().1,
            "请填写有效端口"
        );
    }

    #[tokio::test]
    async fn probe_target_tcp_open_and_closed_ports() {
        let (_dir, app) = make_app().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let open_res = probe_target(&app.core, "127.0.0.1", i64::from(port), "", "").await;
        assert_eq!(open_res["online"], true);
        assert!(open_res["latency"].as_i64().is_some());
        drop(listener);

        let closed_res = probe_target(&app.core, "127.0.0.1", i64::from(port), "", "").await;
        assert_eq!(closed_res["online"], false);
        assert_eq!(closed_res["latency"], Value::Null);
    }
}
