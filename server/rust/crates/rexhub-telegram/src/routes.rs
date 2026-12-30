//! `/api/telegram/*` 路由处理。

use std::collections::HashMap;
use std::path::PathBuf;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rexhub_core::CoreState;
use rexhub_core::auth::AuthUser;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::db::{self, ArchivedTask, TaskPatch, now_iso};
use crate::tg::{self, TgConfig};
use crate::{TelegramService, load_blacklist, load_config, organizer, save_blacklist, save_config};

async fn require_auth(state: &CoreState, headers: &HeaderMap) -> Result<AuthUser, Response> {
    state
        .auth
        .require_session_with(headers, "未登录")
        .await
        .map_err(IntoResponse::into_response)
}

fn ok_json(v: Value) -> Response {
    Json(v).into_response()
}

fn err_json(msg: impl Into<String>) -> Response {
    Json(json!({"ok": false, "message": msg.into()})).into_response()
}

fn as_i64(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key)
        .and_then(|x| {
            x.as_i64()
                .or_else(|| x.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(default)
}

fn as_f64(v: &Value, key: &str, default: f64) -> f64 {
    v.get(key)
        .and_then(|x| {
            x.as_f64()
                .or_else(|| x.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        })
        .unwrap_or(default)
}

fn as_str(v: &Value, key: &str, default: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => default.to_string(),
    }
}

fn as_bool(v: &Value, key: &str, default: bool) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(
            s.trim().to_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        ),
        _ => default,
    }
}

fn json_field_string(v: &Value, key: &str, fallback: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => serde_json::to_string(s).unwrap_or_else(|_| fallback.into()),
        Some(x) if x.is_array() => serde_json::to_string(x).unwrap_or_else(|_| fallback.into()),
        Some(x) if x.is_object() => serde_json::to_string(x).unwrap_or_else(|_| fallback.into()),
        _ => fallback.to_string(),
    }
}

pub async fn status(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(svc.inner.tg.status().await)
}

pub async fn account(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let st = svc.inner.tg.status().await;
    let cfg = load_config(&svc.inner.state).await;
    ok_json(json!({
        "ok": true,
        "status": st,
        "runtime": runtime_json(&cfg, &svc),
    }))
}

pub async fn send_code(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let phone = as_str(&body, "phone", "");
    let api_id = body.get("api_id").and_then(Value::as_i64);
    let api_hash = body.get("api_hash").and_then(Value::as_str);
    ok_json(svc.inner.tg.send_code(&phone, api_id, api_hash).await)
}

pub async fn sign_in(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let code = as_str(&body, "code", "");
    ok_json(svc.inner.tg.sign_in(&code).await)
}

pub async fn two_fa(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let password = as_str(&body, "password", "");
    ok_json(svc.inner.tg.sign_in_2fa(&password).await)
}

pub async fn logout(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(svc.inner.tg.logout().await)
}

pub async fn test_connection(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(svc.inner.tg.test_connection().await)
}

pub async fn reconnect(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(svc.inner.tg.reconnect().await)
}

pub async fn chats(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let query = q.get("q").cloned().unwrap_or_default();
    ok_json(svc.inner.tg.list_dialogs(&query).await)
}

struct TaskFilters {
    tags: Vec<String>,
    keywords: Vec<String>,
    media_types: Vec<String>,
    tag_mode: String,
}

fn task_filters(task: &ArchivedTask) -> TaskFilters {
    TaskFilters {
        tags: organizer::normalize_tag_list(&task.include_tags),
        keywords: organizer::normalize_keyword_list(&task.caption_keywords),
        media_types: task
            .media_types
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .map(|s| s.to_lowercase())
                    .collect()
            })
            .unwrap_or_default(),
        tag_mode: if task.tag_match_mode.is_empty() {
            "any".to_string()
        } else {
            task.tag_match_mode.clone()
        },
    }
}

fn monitor_no_filter(task: &ArchivedTask, f: &TaskFilters) -> bool {
    organizer::normalize_download_mode(&task.download_mode) == "monitor"
        && f.tags.is_empty()
        && f.keywords.is_empty()
}

async fn compute_task_counts(pool: &sqlx::SqlitePool, task: &ArchivedTask) -> Value {
    let f = task_filters(task);
    let index_media: i64 =
        sqlx::query_scalar("SELECT COUNT(1) FROM chat_media_index WHERE chat_id = ?")
            .bind(&task.chat_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0);
    if monitor_no_filter(task, &f) {
        return json!({
            "tag_processed_count": 0,
            "tag_match_count": 0,
            "index_media_count": index_media,
            "queue_count": 0,
        });
    }
    let match_count = db::count_task_index_matches(
        pool,
        &task.chat_id,
        &f.tags,
        &f.tag_mode,
        &f.keywords,
        &f.tag_mode,
        &f.media_types,
    )
    .await
    .unwrap_or(0);
    let done = if index_media > 0 {
        db::count_index_done(
            pool,
            task.id,
            &task.chat_id,
            &f.tags,
            &f.tag_mode,
            &f.keywords,
            &f.tag_mode,
            &f.media_types,
        )
        .await
        .unwrap_or(0)
    } else {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(1) FROM downloaded WHERE task_id = ? AND status = 'done'",
        )
        .bind(task.id)
        .fetch_one(pool)
        .await
        .unwrap_or(task.downloaded_count);
        n
    };
    let pending = db::count_index_pending(
        pool,
        task.id,
        &task.chat_id,
        &f.tags,
        &f.tag_mode,
        &f.keywords,
        &f.tag_mode,
        &f.media_types,
    )
    .await
    .unwrap_or(0);
    json!({
        "tag_processed_count": done,
        "tag_match_count": match_count,
        "index_media_count": index_media,
        "queue_count": pending,
    })
}

async fn task_json_with_live(svc: &TelegramService, task: &ArchivedTask) -> Value {
    let mut v = task.to_json();
    const COUNT_TTL: std::time::Duration = std::time::Duration::from_secs(12);
    let cached = svc
        .inner
        .task_count_cache
        .get(&task.id)
        .map(|e| (e.0, e.1.clone()));
    let (counts, need_refresh) = match cached {
        Some((at, val)) if at.elapsed() < COUNT_TTL => (val, false),
        Some((_, val)) => (val, true),
        None => (
            json!({
                "tag_processed_count": task.downloaded_count,
                "tag_match_count": 0,
                "index_media_count": 0,
                "queue_count": 0,
            }),
            true,
        ),
    };
    if need_refresh && svc.inner.refreshing_counts.insert(task.id) {
        let svc2 = svc.clone();
        let t2 = task.clone();
        tokio::spawn(async move {
            if let Ok(pool) = svc2.db().await {
                let fresh = compute_task_counts(pool, &t2).await;
                svc2.inner
                    .task_count_cache
                    .insert(t2.id, (std::time::Instant::now(), fresh));
            }
            svc2.inner.refreshing_counts.remove(&t2.id);
        });
    }
    if let (Some(obj), Some(cobj)) = (v.as_object_mut(), counts.as_object()) {
        for (k, val) in cobj {
            obj.insert(k.clone(), val.clone());
        }
    }
    if let Some(live) = svc.inner.live.get(&task.id)
        && let Some(obj) = v.as_object_mut()
    {
        obj.insert("live".into(), live.clone());
    }
    v
}

pub async fn list_tasks(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let tasks = db::list_tasks(pool).await.unwrap_or_default();
    let mut out = Vec::new();
    for t in &tasks {
        let mut v = task_json_with_live(&svc, t).await;
        if let Some(log) = v.get("last_log").and_then(Value::as_str)
            && log.len() > 4000
        {
            let head: String = log.chars().take(4000).collect();
            if let Some(obj) = v.as_object_mut() {
                obj.insert("last_log".into(), json!(format!("{head}\n…")));
            }
        }
        out.push(v);
    }
    ok_json(json!({"ok": true, "tasks": out}))
}

fn parse_task_body(body: &Value, chat_id: &str, chat_title: &str) -> TaskValues {
    let media_types = match body.get("media_types") {
        Some(Value::Array(a)) => Value::Array(a.clone()),
        _ => json!(["photo", "video", "document", "audio", "voice", "video_note"]),
    };
    TaskValues {
        chat_id: chat_id.to_string(),
        chat_title: chat_title.to_string(),
        media_types: serde_json::to_string(&media_types).unwrap_or_else(|_| "[]".into()),
        start_message_id: as_i64(body, "start_message_id", 0),
        end_message_id: body
            .get("end_message_id")
            .and_then(|v| if v.is_null() { None } else { v.as_i64() }),
        start_date: body
            .get("start_date")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        end_date: body
            .get("end_date")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        download_order: as_str(body, "download_order", "added_first"),
        test_mode: as_bool(body, "test_mode", false),
        test_duration_sec: as_i64(body, "test_duration_sec", 10).clamp(0, 3600),
        concurrency: as_i64(body, "concurrency", 2).clamp(1, 8),
        file_formats: json_field_string(body, "file_formats", "[]"),
        min_file_bytes: as_i64(body, "min_file_bytes", 0).max(0),
        max_file_bytes: as_i64(body, "max_file_bytes", 0).max(0),
        max_messages: body.get("max_messages").and_then(|v| {
            if v.is_null() {
                None
            } else {
                v.as_i64().filter(|n| *n > 0)
            }
        }),
        delay_min: as_f64(body, "delay_min", 0.5).max(0.0),
        delay_max: as_f64(body, "delay_max", 0.5).max(0.0),
        folder_mode: "tag".to_string(),
        include_tags: json_field_string(body, "include_tags", "[]"),
        caption_keywords: json_field_string(body, "caption_keywords", "[]"),
        tag_match_mode: as_str(body, "tag_match_mode", "any"),
        download_mode: organizer::normalize_download_mode(&as_str(
            body,
            "download_mode",
            "sequential",
        ))
        .to_string(),
    }
}

struct TaskValues {
    chat_id: String,
    chat_title: String,
    media_types: String,
    start_message_id: i64,
    end_message_id: Option<i64>,
    start_date: Option<String>,
    end_date: Option<String>,
    download_order: String,
    test_mode: bool,
    test_duration_sec: i64,
    concurrency: i64,
    file_formats: String,
    min_file_bytes: i64,
    max_file_bytes: i64,
    max_messages: Option<i64>,
    delay_min: f64,
    delay_max: f64,
    folder_mode: String,
    include_tags: String,
    caption_keywords: String,
    tag_match_mode: String,
    download_mode: String,
}

async fn insert_task(
    svc: &TelegramService,
    pool: &sqlx::SqlitePool,
    v: &TaskValues,
    auto_start: bool,
) -> Result<i64, String> {
    let now = now_iso();
    let res = sqlx::query(
        r#"INSERT INTO tasks
           (chat_id, chat_title, status, media_types, start_message_id, end_message_id,
            start_date, end_date, download_order, test_mode, test_duration_sec, concurrency, file_formats,
            min_file_bytes, max_file_bytes, max_messages, delay_min, delay_max,
            folder_mode, include_tags, caption_keywords, tag_match_mode, download_mode,
            created_at, updated_at)
           VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&v.chat_id)
    .bind(&v.chat_title)
    .bind(&v.media_types)
    .bind(v.start_message_id)
    .bind(v.end_message_id)
    .bind(v.start_date.as_deref())
    .bind(v.end_date.as_deref())
    .bind(&v.download_order)
    .bind(if v.test_mode { 1i64 } else { 0 })
    .bind(v.test_duration_sec)
    .bind(v.concurrency)
    .bind(&v.file_formats)
    .bind(v.min_file_bytes)
    .bind(v.max_file_bytes)
    .bind(v.max_messages)
    .bind(v.delay_min)
    .bind(v.delay_max)
    .bind(&v.folder_mode)
    .bind(&v.include_tags)
    .bind(&v.caption_keywords)
    .bind(&v.tag_match_mode)
    .bind(&v.download_mode)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|e| format!("创建任务失败：{e}"))?;
    let id = res.last_insert_rowid();
    if auto_start {
        let _ = crate::tasks::spawn_task(svc, id);
    }
    Ok(id)
}

async fn filter_include_tags(svc: &TelegramService, raw: &str) -> String {
    let value: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!([]));
    let tags = organizer::normalize_tag_list(&value);
    if tags.is_empty() {
        return "[]".to_string();
    }
    let blacklist = load_blacklist(&svc.inner.state).await;
    let kept: Vec<String> = tags
        .into_iter()
        .filter(|t| !blacklist.contains(&t.trim().to_lowercase()))
        .collect();
    serde_json::to_string(&kept).unwrap_or_else(|_| "[]".into())
}

pub async fn create_task(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let chat_id = as_str(&body, "chat_id", "");
    if chat_id.is_empty() {
        return err_json("请选择群组");
    }
    let mut chat_title = as_str(&body, "chat_title", "");
    if chat_title.trim().is_empty() {
        chat_title = svc
            .inner
            .tg
            .get_chat_title(chat_id.parse().unwrap_or(0))
            .await;
    }
    let mut values = parse_task_body(&body, &chat_id, &chat_title);
    values.include_tags = filter_include_tags(&svc, &values.include_tags).await;
    let auto = as_bool(&body, "auto_start", true);
    match insert_task(&svc, pool, &values, auto).await {
        Ok(id) => match db::get_task(pool, id).await.ok().flatten() {
            Some(t) => ok_json(json!({
                "ok": true, "id": id, "task_id": id,
                "task": task_json_with_live(&svc, &t).await
            })),
            None => ok_json(json!({"ok": true, "id": id, "task_id": id})),
        },
        Err(e) => err_json(e),
    }
}

async fn cancel_and_wait(svc: &TelegramService, id: i64) {
    if let Some(h) = svc.inner.runners.get(&id) {
        h.cancel.cancel();
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let Some(h) = svc.inner.runners.get(&id) else {
            break;
        };
        let finished = h.handle.is_finished();
        drop(h);
        if finished || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    svc.inner.runners.remove(&id);
    svc.inner.live.remove(&id);
    svc.inner.active_progress.remove(&id);
}

pub async fn create_tasks_batch(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let chats = body
        .get("chats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if chats.is_empty() {
        return err_json("请选择群组");
    }
    let mut ids = Vec::new();
    for c in chats.into_iter().take(30) {
        let chat_id = as_str(&c, "chat_id", "");
        if chat_id.is_empty() {
            continue;
        }
        let mut title = as_str(&c, "chat_title", "");
        if title.trim().is_empty() {
            title = svc
                .inner
                .tg
                .get_chat_title(chat_id.parse().unwrap_or(0))
                .await;
        }
        let mut values = parse_task_body(&body, &chat_id, &title);
        values.include_tags = filter_include_tags(&svc, &values.include_tags).await;
        let auto = as_bool(&body, "auto_start", true);
        if let Ok(id) = insert_task(&svc, pool, &values, auto).await {
            ids.push(id);
        }
    }
    ok_json(json!({"ok": true, "ids": ids, "count": ids.len()}))
}

pub async fn get_task(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    match db::get_task(pool, task_id).await.ok().flatten() {
        Some(t) => ok_json(task_json_with_live(&svc, &t).await),
        None => err_json("任务不存在"),
    }
}

pub async fn update_task(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    if db::get_task(pool, task_id).await.ok().flatten().is_none() {
        return err_json("任务不存在");
    }
    let mut p = TaskPatch::default();
    if body.get("include_tags").is_some() {
        let raw = json_field_string(&body, "include_tags", "[]");
        p.include_tags = Some(filter_include_tags(&svc, &raw).await);
    }
    if body.get("caption_keywords").is_some() {
        p.caption_keywords = Some(json_field_string(&body, "caption_keywords", "[]"));
    }
    if body.get("tag_match_mode").is_some() {
        p.tag_match_mode = Some(as_str(&body, "tag_match_mode", "any"));
    }
    if body.get("media_types").is_some() {
        p.media_types = Some(json_field_string(&body, "media_types", "[]"));
    }
    if body.get("start_message_id").is_some() {
        p.start_message_id = Some(as_i64(&body, "start_message_id", 0).max(0));
    }
    if body.get("end_message_id").is_some() {
        p.end_message_id = body.get("end_message_id").and_then(Value::as_i64);
    }
    if body.get("start_date").is_some() {
        p.start_date = body
            .get("start_date")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    if body.get("end_date").is_some() {
        p.end_date = body
            .get("end_date")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    if body.get("folder_mode").is_some() || body.get("use_text_as_folder").is_some() {
        p.folder_mode = Some("tag".into());
    }
    if body.get("concurrency").is_some() {
        p.concurrency = Some(as_i64(&body, "concurrency", 2).clamp(1, 8));
    }
    if body.get("file_formats").is_some() {
        p.file_formats = Some(json_field_string(&body, "file_formats", "[]"));
    }
    if body.get("min_file_bytes").is_some() {
        p.min_file_bytes = Some(as_i64(&body, "min_file_bytes", 0).max(0));
    }
    if body.get("max_file_bytes").is_some() {
        p.max_file_bytes = Some(as_i64(&body, "max_file_bytes", 0).max(0));
    }
    if body.get("max_messages").is_some() {
        p.max_messages = body.get("max_messages").and_then(|v| {
            if v.is_null() {
                None
            } else {
                v.as_i64().filter(|n| *n > 0)
            }
        });
    }
    if body.get("delay_min").is_some() {
        p.delay_min = Some(as_f64(&body, "delay_min", 0.5).max(0.0));
    }
    if body.get("delay_max").is_some() {
        p.delay_max = Some(as_f64(&body, "delay_max", 0.5).max(0.0));
    }
    if body.get("download_order").is_some() {
        p.download_order = Some(as_str(&body, "download_order", "added_first"));
    }
    if body.get("download_mode").is_some() {
        p.download_mode = Some(
            organizer::normalize_download_mode(&as_str(&body, "download_mode", "sequential"))
                .to_string(),
        );
    }
    if body.get("test_mode").is_some() {
        p.test_mode = Some(as_bool(&body, "test_mode", false));
    }
    if body.get("test_duration_sec").is_some() {
        p.test_duration_sec = Some(as_i64(&body, "test_duration_sec", 10).clamp(0, 3600));
    }
    if let Err(e) = db::patch_task(pool, task_id, &p).await {
        return err_json(format!("保存失败：{e}"));
    }
    // 支持显式清空可空字段
    if body.get("max_messages").is_some_and(Value::is_null) {
        let _ = sqlx::query("UPDATE tasks SET max_messages = NULL WHERE id = ?")
            .bind(task_id)
            .execute(pool)
            .await;
    }
    if body.get("end_message_id").is_some_and(Value::is_null) {
        let _ = sqlx::query("UPDATE tasks SET end_message_id = NULL WHERE id = ?")
            .bind(task_id)
            .execute(pool)
            .await;
    }
    if body.get("end_date").is_some_and(Value::is_null) {
        let _ = sqlx::query("UPDATE tasks SET end_date = NULL WHERE id = ?")
            .bind(task_id)
            .execute(pool)
            .await;
    }
    if body.get("start_date").is_some_and(Value::is_null) {
        let _ = sqlx::query("UPDATE tasks SET start_date = NULL WHERE id = ?")
            .bind(task_id)
            .execute(pool)
            .await;
    }
    match db::get_task(pool, task_id).await.ok().flatten() {
        Some(t) => {
            svc.invalidate_task_counts(Some(task_id));
            crate::index::notify_index_chat(&svc, &t.chat_id);
            ok_json(json!({"ok": true, "task": task_json_with_live(&svc, &t).await}))
        }
        None => err_json("任务不存在"),
    }
}

pub async fn start_task(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let Some(t) = db::get_task(pool, task_id).await.ok().flatten() else {
        return err_json("任务不存在");
    };
    if t.status == "running"
        && let Some(h) = svc.inner.runners.get(&task_id)
        && !h.handle.is_finished()
    {
        return ok_json(json!({"ok": true, "status": "running"}));
    }
    let _ = db::patch_task(
        pool,
        task_id,
        &TaskPatch {
            status: Some("running".into()),
            ..Default::default()
        },
    )
    .await;
    if let Err(e) = crate::tasks::spawn_task(&svc, task_id) {
        return err_json(e);
    }
    ok_json(json!({"ok": true, "status": "running"}))
}

pub async fn delete_task(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let task_title = db::get_task(pool, task_id)
        .await
        .ok()
        .flatten()
        .map(|t| t.chat_title)
        .unwrap_or_default();
    cancel_and_wait(&svc, task_id).await;
    if !task_title.trim().is_empty() {
        let group_name = organizer::sanitize_name(&task_title, 120);
        crate::progress::remove_temp_group(&svc.inner.download_root, &group_name);
    }
    if let Err(e) = db::delete_task_rows(pool, task_id).await {
        return err_json(format!("删除失败：{e}"));
    }
    svc.invalidate_task_counts(Some(task_id));
    ok_json(json!({"ok": true}))
}

pub async fn pause_task(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let _ = db::patch_task(
        pool,
        task_id,
        &TaskPatch {
            status: Some("paused".into()),
            ..Default::default()
        },
    )
    .await;
    crate::tasks::stop_task(&svc, task_id);
    if let Some(t) = db::get_task(pool, task_id).await.ok().flatten()
        && !t.chat_title.trim().is_empty()
    {
        crate::tasks::cleanup_temp_for_group(
            &svc.inner.download_root,
            &organizer::sanitize_name(&t.chat_title, 120),
        );
    }
    if let Some(mut v) = svc.inner.live.get(&task_id).map(|r| r.value().clone()) {
        if let Some(obj) = v.as_object_mut() {
            obj.insert("phase".into(), json!("paused"));
        }
        svc.inner.live.insert(task_id, v);
    }
    ok_json(json!({"ok": true, "status": "paused"}))
}

pub async fn clear_log(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let _ = db::patch_task(
        pool,
        task_id,
        &TaskPatch {
            last_log: Some(String::new()),
            ..Default::default()
        },
    )
    .await;
    ok_json(json!({"ok": true}))
}

pub async fn reorganize_local(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let Some(task) = db::get_task(pool, task_id).await.ok().flatten() else {
        return err_json("任务不存在");
    };
    if svc
        .inner
        .runners
        .get(&task_id)
        .is_some_and(|h| !h.handle.is_finished())
    {
        return err_json("请先暂停任务再整理本地目录");
    }
    let group_dir = svc
        .inner
        .download_root
        .join(organizer::sanitize_name(&task.chat_title, 120));
    let _ = tokio::fs::create_dir_all(&group_dir).await;
    let _ = db::append_log(pool, task_id, "开始整理本地目录…").await;
    let blacklist = load_blacklist(&svc.inner.state).await;
    let groups = db::load_relation_tag_groups(pool, &task.chat_id)
        .await
        .unwrap_or_default();
    let gd = group_dir.clone();
    let bl = blacklist.clone();
    let moves = tokio::task::spawn_blocking(move || {
        organizer::merge_related_tag_folders(&gd, &groups, &bl)
    })
    .await
    .unwrap_or_default();
    let mut count = 0usize;
    for (line, src, dst) in moves {
        let _ = db::rewrite_file_paths_dir_move(pool, &src, &dst).await;
        let _ = db::append_log(pool, task_id, &line).await;
        count += 1;
    }
    // 单一标签布局整理（扁平化日期子目录 / 收敛旧类型目录，含 temp 镜像）
    count += crate::tasks::reorganize_group_layout(
        pool,
        task_id,
        &svc.inner.download_root,
        &group_dir,
        true,
    )
    .await;
    let done_names = db::list_done_basenames(pool, task_id)
        .await
        .unwrap_or_default();
    let _ = crate::progress::cleanup_temp_group(&svc.inner.download_root, &group_dir, &done_names);
    if count == 0 {
        let _ = db::append_log(pool, task_id, "本地目录无需整理").await;
    }
    let _ = db::append_log(pool, task_id, "本地目录整理完成").await;
    let message = if count == 0 {
        "目录已是标准结构，无需整理".to_string()
    } else {
        format!("本地目录已整理 {count} 处")
    };
    ok_json(json!({"ok": true, "message": message, "moves": count}))
}

fn kind_needs_sync(q: &HashMap<String, String>) -> bool {
    matches!(
        q.get("kind").map(String::as_str),
        None | Some("queue") | Some("matches")
    )
}

pub async fn task_files(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let Some(task) = db::get_task(pool, task_id).await.ok().flatten() else {
        return err_json("任务不存在");
    };
    if kind_needs_sync(&q) {
        let group_dir = svc
            .inner
            .download_root
            .join(organizer::sanitize_name(&task.chat_title, 120));
        let _ = db::sync_local_completed_from_dir(pool, &task.chat_id, &group_dir).await;
    }
    let kind = q.get("kind").cloned().unwrap_or_else(|| "queue".into());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let filters = task_filters(&task);
    let live = svc
        .inner
        .live
        .get(&task_id)
        .map(|r| r.value().clone())
        .unwrap_or(Value::Null);
    let active: Vec<Value> = live
        .get("current")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let active_count = active.len();
    if kind == "done" {
        let (items, total) = db::list_task_done_items(
            pool,
            task_id,
            &task.chat_id,
            &filters.tags,
            &filters.tag_mode,
            &filters.keywords,
            &filters.tag_mode,
            &filters.media_types,
            limit,
            offset,
        )
        .await
        .unwrap_or((Vec::new(), 0));
        return ok_json(json!({
            "ok": true, "kind": kind, "chat_title": task.chat_title, "items": items,
            "total": total, "limit": limit, "offset": offset, "live": live,
            "active": active, "active_count": active_count
        }));
    }
    // matches / queue：从索引里按任务过滤器查询；监控未选过滤时不视为命中
    if monitor_no_filter(&task, &filters) {
        return ok_json(json!({
            "ok": true, "kind": kind, "chat_title": task.chat_title,
            "items": [], "total": 0, "limit": limit, "offset": offset, "live": live,
            "active": active, "active_count": active_count
        }));
    }
    let queue_only = kind == "queue";
    let newest_first = task.download_order == "newest_first";
    let (items, total) = db::list_task_index_files(
        pool,
        task_id,
        &task.chat_id,
        &filters.tags,
        &filters.tag_mode,
        &filters.keywords,
        &filters.tag_mode,
        &filters.media_types,
        queue_only,
        newest_first,
        limit,
        offset,
    )
    .await
    .unwrap_or((Vec::new(), 0));
    ok_json(json!({
        "ok": true, "kind": kind, "chat_title": task.chat_title, "items": items,
        "total": total, "limit": limit, "offset": offset, "live": live,
        "active": active, "active_count": active_count
    }))
}

pub async fn task_queue(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(task_id): Path<i64>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    if let Some(task) = db::get_task(pool, task_id).await.ok().flatten() {
        let group_dir = svc
            .inner
            .download_root
            .join(organizer::sanitize_name(&task.chat_title, 120));
        let _ = db::sync_local_completed_from_dir(pool, &task.chat_id, &group_dir).await;
    }
    let live = svc
        .inner
        .live
        .get(&task_id)
        .map(|r| r.value().clone())
        .unwrap_or(Value::Null);
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(1) FROM downloaded WHERE task_id = ? AND status = 'done'")
            .bind(task_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0);
    let failed: i64 = db::count_failed(pool, task_id).await.unwrap_or(0);
    let pending: i64 = match db::get_task(pool, task_id).await.ok().flatten() {
        Some(task) => {
            let f = task_filters(&task);
            if monitor_no_filter(&task, &f) {
                0
            } else {
                db::count_index_pending(
                    pool,
                    task_id,
                    &task.chat_id,
                    &f.tags,
                    &f.tag_mode,
                    &f.keywords,
                    &f.tag_mode,
                    &f.media_types,
                )
                .await
                .unwrap_or(0)
            }
        }
        None => 0,
    };
    let active: Vec<Value> = live
        .get("current")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let active_count = active.len();
    ok_json(json!({
        "ok": true, "task_id": task_id, "done": count,
        "pending": pending, "failed": failed,
        "queue": pending, "active": active, "active_count": active_count,
        "live": live
    }))
}

fn runtime_json(cfg: &TgConfig, svc: &TelegramService) -> Value {
    json!({
        "ok": true,
        "max_parallel_chats": cfg.max_parallel_chats,
        "max_parallel_chats_env_default": 1,
        "failed_retry_interval_sec": cfg.failed_retry_interval_sec,
        "monitor_heartbeat_sec": cfg.monitor_heartbeat_sec,
        "max_flood_wait": cfg.max_flood_wait,
        "temp_cleanup_interval_sec": cfg.temp_cleanup_interval_sec,
        "notify_enabled": cfg.notify_enabled,
        "notify_webhook": cfg.notify_webhook,
        "download_dir": svc.inner.download_root.to_string_lossy(),
        "temp_dir": svc.inner.download_root.with_file_name("telegram-temp").to_string_lossy(),
        "log_dir": svc.inner.state.paths.data_dir.join("telegram-logs").to_string_lossy(),
    })
}

pub async fn settings_defaults(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let cfg = load_config(&svc.inner.state).await;
    ok_json(json!({
        "ok": true,
        "settings": {
            "max_parallel_chats": cfg.max_parallel_chats,
            "download_delay": 0.5,
            "download_delay_min": 0.5,
            "download_delay_max": 0.5,
            "max_retries": 3,
            "min_folder_title_len": 2,
            "max_flood_wait": cfg.max_flood_wait,
            "temp_cleanup_interval_sec": cfg.temp_cleanup_interval_sec,
            "failed_retry_interval_sec": cfg.failed_retry_interval_sec,
            "monitor_heartbeat_sec": cfg.monitor_heartbeat_sec,
            "download_dir": svc.inner.download_root.to_string_lossy(),
            "test_mode": false,
            "test_duration_sec": 10,
        }
    }))
}

pub async fn get_runtime(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let cfg = load_config(&svc.inner.state).await;
    ok_json(runtime_json(&cfg, &svc))
}

pub async fn put_runtime(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let mut cfg = load_config(&svc.inner.state).await;
    cfg.max_parallel_chats =
        as_i64(&body, "max_parallel_chats", cfg.max_parallel_chats).clamp(1, 10);
    cfg.failed_retry_interval_sec = as_i64(
        &body,
        "failed_retry_interval_sec",
        cfg.failed_retry_interval_sec,
    )
    .clamp(120, 86400);
    cfg.monitor_heartbeat_sec =
        as_i64(&body, "monitor_heartbeat_sec", cfg.monitor_heartbeat_sec).clamp(60, 86400);
    cfg.max_flood_wait = as_i64(&body, "max_flood_wait", cfg.max_flood_wait).clamp(60, 86400);
    cfg.temp_cleanup_interval_sec = as_i64(
        &body,
        "temp_cleanup_interval_sec",
        cfg.temp_cleanup_interval_sec,
    )
    .clamp(300, 86400);
    cfg.notify_enabled = as_bool(&body, "notify_enabled", cfg.notify_enabled);
    if let Some(s) = body.get("notify_webhook").and_then(Value::as_str) {
        cfg.notify_webhook = s.trim().to_string();
    }
    if let Err(e) = save_config(&svc.inner.state, &cfg).await {
        return err_json(e);
    }
    svc.inner.slot_notify.notify_waiters();
    svc.inner.temp_cleanup_notify.notify_waiters();
    ok_json(runtime_json(&cfg, &svc))
}

pub async fn get_blacklist(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let set = load_blacklist(&svc.inner.state).await;
    let mut tags: Vec<String> = set.into_iter().collect();
    tags.sort();
    let defaults: Vec<String> = crate::DEFAULT_TAG_BLACKLIST
        .iter()
        .map(|s| s.to_string())
        .collect();
    ok_json(
        json!({"ok": true, "tags": tags, "count": tags.len(), "defaults": defaults, "default_count": defaults.len()}),
    )
}

pub async fn put_blacklist(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let tags = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    match save_blacklist(&svc.inner.state, &tags).await {
        Ok(tags) => {
            svc.invalidate_tag_cache(None);
            crate::index::notify_index_all(&svc);
            ok_json(json!({"ok": true, "tags": tags, "count": tags.len()}))
        }
        Err(e) => err_json(e),
    }
}

pub async fn add_blacklist(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let tag = as_str(&body, "tag", "");
    let name = organizer::normalize_tag_name(&tag);
    if name.is_empty() {
        return err_json("标签名不能为空");
    }
    let mut set = load_blacklist(&svc.inner.state).await;
    set.insert(name.to_lowercase());
    let tags: Vec<String> = set.into_iter().collect();
    match save_blacklist(&svc.inner.state, &tags).await {
        Ok(tags) => {
            svc.invalidate_tag_cache(None);
            crate::index::notify_index_all(&svc);
            ok_json(json!({"ok": true, "tag": name, "tags": tags, "count": tags.len()}))
        }
        Err(e) => err_json(e),
    }
}

pub async fn delete_blacklist(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(tag): Path<String>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let name = organizer::normalize_tag_name(&tag);
    let mut set = load_blacklist(&svc.inner.state).await;
    set.remove(&name.to_lowercase());
    let tags: Vec<String> = set.into_iter().collect();
    match save_blacklist(&svc.inner.state, &tags).await {
        Ok(tags) => {
            svc.invalidate_tag_cache(None);
            crate::index::notify_index_all(&svc);
            ok_json(json!({"ok": true, "tag": name, "tags": tags, "count": tags.len()}))
        }
        Err(e) => err_json(e),
    }
}

pub async fn reset_blacklist(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let tags: Vec<String> = crate::DEFAULT_TAG_BLACKLIST
        .iter()
        .map(|s| s.to_string())
        .collect();
    match save_blacklist(&svc.inner.state, &tags).await {
        Ok(tags) => {
            svc.invalidate_tag_cache(None);
            crate::index::notify_index_all(&svc);
            ok_json(json!({"ok": true, "tags": tags, "count": tags.len()}))
        }
        Err(e) => err_json(e),
    }
}

pub async fn history(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let query = q.get("q").cloned().unwrap_or_default();
    let chat_id = q.get("chat_id").cloned().unwrap_or_default();
    let status = q
        .get("status")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "done".into());
    let status = if status == "all" {
        String::new()
    } else {
        status
    };
    let media_type = q.get("media_type").cloned().unwrap_or_default();
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let (items, total) =
        db::list_history(pool, &query, &chat_id, &status, &media_type, limit, offset)
            .await
            .unwrap_or((Vec::new(), 0));
    let items: Vec<Value> = items
        .into_iter()
        .map(|mut it| {
            let path = it
                .get("file_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let ext = std::path::Path::new(&path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let kind = match ext.as_str() {
                "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" => "image",
                "mp4" | "webm" | "mkv" | "mov" | "m4v" => "video",
                "mp3" | "m4a" | "ogg" | "wav" | "flac" | "aac" | "opus" => "audio",
                _ => "file",
            };
            let previewable = kind != "file" && !path.is_empty();
            if let Some(obj) = it.as_object_mut() {
                obj.insert("media_kind".into(), json!(kind));
                obj.insert("previewable".into(), json!(previewable));
                obj.insert("file_missing".into(), json!(false));
            }
            it
        })
        .collect();
    ok_json(json!({
        "ok": true, "items": items, "total": total,
        "limit": limit, "offset": offset, "chat_id": chat_id
    }))
}

pub async fn history_groups(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let query = q.get("q").cloned().unwrap_or_default();
    let status = q
        .get("status")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "done".into());
    let status = if status == "all" {
        String::new()
    } else {
        status
    };
    let groups = db::history_groups(pool, &query, &status)
        .await
        .unwrap_or_default();
    let total_items: i64 = groups
        .iter()
        .filter_map(|g| g.get("count").and_then(Value::as_i64))
        .sum();
    ok_json(json!({
        "ok": true, "groups": groups,
        "total_groups": groups.len(), "total_items": total_items
    }))
}

fn guess_content_type(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    }
}

pub async fn history_file(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(item_id): Path<i64>,
    req_headers: HeaderMap,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let Some(row) = db::get_download(pool, item_id).await.ok().flatten() else {
        return (StatusCode::NOT_FOUND, "记录不存在").into_response();
    };
    let stored = row
        .get("file_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let root = svc
        .inner
        .download_root
        .canonicalize()
        .unwrap_or_else(|_| svc.inner.download_root.clone());
    let raw = PathBuf::from(stored.trim());
    let mut candidate = if raw.is_absolute() {
        raw.clone()
    } else {
        root.join(&raw)
    };
    if !candidate.exists()
        && let Some(name) = raw.file_name()
    {
        // 兼容旧记录：只按文件名在下载根目录下再试一次
        candidate = root.join(name);
    }
    let canon = match candidate.canonicalize() {
        Ok(p) => p,
        Err(_) => return (StatusCode::NOT_FOUND, "文件不存在").into_response(),
    };
    if !canon.starts_with(&root) {
        return (StatusCode::FORBIDDEN, "路径不允许").into_response();
    }
    let meta = match tokio::fs::metadata(&canon).await {
        Ok(m) => m,
        Err(_) => return (StatusCode::NOT_FOUND, "文件不存在").into_response(),
    };
    let total = meta.len();
    let ctype = guess_content_type(&canon);
    let filename = canon
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let range = req_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("bytes="))
        .and_then(|s| s.split(',').next())
        .and_then(|s| {
            let (start, end) = s.split_once('-')?;
            let start: u64 = start.trim().parse().ok()?;
            let end: u64 = if end.trim().is_empty() {
                total.saturating_sub(1)
            } else {
                end.trim().parse().ok()?
            };
            Some((start, end.min(total.saturating_sub(1))))
        });
    let (start, end, status) = match range {
        Some((s, e)) if s <= e && s < total => (s, e, StatusCode::PARTIAL_CONTENT),
        _ => (0, total.saturating_sub(1), StatusCode::OK),
    };
    let len = if total == 0 { 0 } else { end - start + 1 };
    let mut file = match tokio::fs::File::open(&canon).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "文件不存在").into_response(),
    };
    if start > 0 {
        let _ = file.seek(std::io::SeekFrom::Start(start)).await;
    }
    let reader = file.take(len);
    let stream = tokio_util::io::ReaderStream::new(reader);
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename*=UTF-8''{}", url_encode(&filename)),
        );
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        );
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub async fn index_meta(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(crate::index::index_meta_json(&svc, &chat_id).await)
}

pub async fn index_scan(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let full = as_bool(&body, "full", false);
    let title = as_str(&body, "chat_title", "");
    match crate::index::spawn_scan(&svc, chat_id, title, full) {
        Ok(_) => ok_json(json!({"ok": true, "status": "scanning"})),
        Err(e) => err_json(e),
    }
}

pub async fn index_stop(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    if let Some(t) = svc.inner.scans.get(&chat_id) {
        t.cancel();
    }
    ok_json(json!({"ok": true}))
}

pub async fn index_tags(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(crate::index::index_tags_json(&svc, &chat_id).await)
}

pub async fn index_tag_links(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    match db::load_manual_tag_links(pool, &chat_id).await {
        Ok(links) => ok_json(json!({"ok": true, "links": links})),
        Err(e) => err_json(format!("读取手动关联失败：{e}")),
    }
}

pub async fn create_tag_link(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let tags = body.get("tags").cloned().unwrap_or_else(|| json!([]));
    match db::add_manual_tag_link(pool, &chat_id, &tags).await {
        Ok(links) => {
            svc.invalidate_tag_cache(Some(&chat_id));
            crate::index::notify_index_chat(&svc, &chat_id);
            ok_json(json!({"ok": true, "links": links}))
        }
        Err(e) => err_json(e),
    }
}

pub async fn delete_tag_link(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let tags = body.get("tags").cloned().unwrap_or_else(|| json!([]));
    match db::remove_manual_tag_link(pool, &chat_id, &tags).await {
        Ok(links) => {
            svc.invalidate_tag_cache(Some(&chat_id));
            crate::index::notify_index_chat(&svc, &chat_id);
            ok_json(json!({"ok": true, "links": links}))
        }
        Err(e) => err_json(e),
    }
}

pub async fn index_tag_suggest(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let query = q.get("q").cloned().unwrap_or_default();
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20);
    ok_json(crate::index::index_tag_suggest_json(&svc, &chat_id, &query, limit).await)
}

pub async fn index_tag_related(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let tag = q.get("tag").cloned().unwrap_or_default();
    ok_json(crate::index::index_tag_related_json(&svc, &chat_id, &tag).await)
}

pub async fn index_items(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let mut tag_list =
        organizer::normalize_tag_list(&json!(q.get("tags").cloned().unwrap_or_default()));
    if tag_list.is_empty() {
        let tag = q.get("tag").cloned().unwrap_or_default();
        tag_list = organizer::normalize_tag_list(&json!(tag));
    }
    let mode = q
        .get("tag_match_mode")
        .cloned()
        .unwrap_or_else(|| "any".into());
    let query = q.get("q").cloned().unwrap_or_default();
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    ok_json(
        crate::index::index_items_json(&svc, &chat_id, &tag_list, &mode, &query, limit, offset)
            .await,
    )
}

pub async fn get_common_chats(State(svc): State<TelegramService>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let chats = tg::load_common_chats(&svc.inner.state).await;
    ok_json(json!({"ok": true, "chats": chats}))
}

pub async fn put_common_chats(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let chats = body
        .get("chats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| {
            let id = match c.get("id") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => return None,
            };
            if id.is_empty() {
                return None;
            }
            Some(json!({
                "id": id,
                "title": c.get("title").and_then(Value::as_str).unwrap_or(""),
                "username": c.get("username").and_then(Value::as_str).unwrap_or(""),
                "kind": c.get("kind").and_then(Value::as_str).unwrap_or(""),
            }))
        })
        .collect::<Vec<_>>();
    match tg::save_common_chats(&svc.inner.state, chats).await {
        Ok(chats) => ok_json(json!({"ok": true, "chats": chats})),
        Err(e) => err_json(e),
    }
}

pub async fn index_auto_scan(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    let Ok(pool) = svc.db().await else {
        return err_json("数据库不可用");
    };
    let enabled = as_bool(&body, "auto_incremental", false);
    let interval = as_i64(&body, "auto_interval_min", 60).clamp(5, 24 * 60);
    let title = as_str(&body, "chat_title", "");
    if let Err(e) = db::set_auto_index(pool, &chat_id, enabled, interval, &title).await {
        return err_json(format!("保存失败：{e}"));
    }
    ok_json(json!({
        "ok": true,
        "auto_incremental": enabled,
        "auto_interval_min": interval,
    }))
}

pub async fn index_overview(
    State(svc): State<TelegramService>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Response {
    if let Err(r) = require_auth(&svc.inner.state, &headers).await {
        return r;
    }
    ok_json(crate::index::index_overview_json(&svc, &chat_id).await)
}

pub fn _unused() {
    let _ = tg::TG_SETTING_KEY;
}
