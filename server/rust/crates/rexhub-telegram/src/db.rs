//! Telegram 下载器 SQLite 存储（独立于 RexHub meta.db）。

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

pub fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

pub async fn open_db(path: &Path) -> anyhow::Result<SqlitePool> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create telegram db dir {:?}", parent))?;
    }
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_millis(30_000));
    let pool = SqlitePoolOptions::new()
        .max_connections(6)
        .connect_with(opts)
        .await
        .context("open telegram db")?;
    init_schema(&pool).await?;
    Ok(pool)
}

async fn init_schema(pool: &SqlitePool) -> anyhow::Result<()> {
    let stmts = [
        r#"CREATE TABLE IF NOT EXISTS tasks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chat_id TEXT NOT NULL,
            chat_title TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'pending',
            media_types TEXT NOT NULL DEFAULT '["photo","video","document","audio","voice","video_note"]',
            use_text_as_folder INTEGER NOT NULL DEFAULT 1,
            min_folder_title_len INTEGER NOT NULL DEFAULT 2,
            start_message_id INTEGER NOT NULL DEFAULT 0,
            end_message_id INTEGER,
            start_date TEXT,
            end_date TEXT,
            last_message_id INTEGER NOT NULL DEFAULT 0,
            current_folder TEXT,
            processed_count INTEGER NOT NULL DEFAULT 0,
            downloaded_count INTEGER NOT NULL DEFAULT 0,
            failed_count INTEGER NOT NULL DEFAULT 0,
            skipped_count INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            last_log TEXT,
            download_order TEXT NOT NULL DEFAULT 'added_first',
            test_mode INTEGER NOT NULL DEFAULT 0,
            test_duration_sec INTEGER NOT NULL DEFAULT 10,
            concurrency INTEGER NOT NULL DEFAULT 2,
            file_formats TEXT NOT NULL DEFAULT '[]',
            min_file_bytes INTEGER NOT NULL DEFAULT 0,
            max_file_bytes INTEGER NOT NULL DEFAULT 0,
            max_messages INTEGER,
            delay_min REAL NOT NULL DEFAULT 0.5,
            delay_max REAL NOT NULL DEFAULT 0.5,
            folder_mode TEXT NOT NULL DEFAULT 'tag',
            include_tags TEXT NOT NULL DEFAULT '[]',
            caption_keywords TEXT NOT NULL DEFAULT '[]',
            tag_match_mode TEXT NOT NULL DEFAULT 'any',
            download_mode TEXT NOT NULL DEFAULT 'sequential',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS downloaded (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id INTEGER NOT NULL,
            message_id INTEGER NOT NULL,
            chat_id TEXT,
            chat_title TEXT NOT NULL DEFAULT '',
            file_name TEXT NOT NULL DEFAULT '',
            file_path TEXT NOT NULL DEFAULT '',
            media_type TEXT NOT NULL DEFAULT '',
            size INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'done',
            error TEXT,
            created_at TEXT NOT NULL,
            UNIQUE(task_id, message_id)
        )"#,
        r#"CREATE TABLE IF NOT EXISTS chat_completed (
            chat_id TEXT NOT NULL,
            message_id INTEGER NOT NULL,
            file_path TEXT,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (chat_id, message_id)
        )"#,
        r#"CREATE TABLE IF NOT EXISTS chat_index_meta (
            chat_id TEXT PRIMARY KEY,
            chat_title TEXT NOT NULL DEFAULT '',
            last_scan_at TEXT,
            last_message_id INTEGER NOT NULL DEFAULT 0,
            media_count INTEGER NOT NULL DEFAULT 0,
            scanned_count INTEGER NOT NULL DEFAULT 0,
            last_caption_id INTEGER NOT NULL DEFAULT 0,
            auto_incremental INTEGER NOT NULL DEFAULT 0,
            auto_interval_min INTEGER NOT NULL DEFAULT 60,
            status TEXT NOT NULL DEFAULT 'idle',
            last_error TEXT,
            updated_at TEXT
        )"#,
        r#"CREATE TABLE IF NOT EXISTS chat_media_index (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chat_id TEXT NOT NULL,
            message_id INTEGER NOT NULL,
            grouped_id TEXT,
            media_type TEXT,
            caption TEXT NOT NULL DEFAULT '',
            tags TEXT NOT NULL DEFAULT '[]',
            msg_date TEXT,
            updated_at TEXT,
            UNIQUE(chat_id, message_id)
        )"#,
        r#"CREATE TABLE IF NOT EXISTS chat_tag_map (
            chat_id TEXT NOT NULL,
            tag TEXT NOT NULL,
            message_id INTEGER NOT NULL,
            PRIMARY KEY (chat_id, tag, message_id)
        )"#,
        r#"CREATE TABLE IF NOT EXISTS chat_tag_links (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chat_id TEXT NOT NULL,
            tags TEXT NOT NULL,
            created_at TEXT NOT NULL
        )"#,
        "CREATE INDEX IF NOT EXISTS idx_tg_downloaded_task ON downloaded(task_id)",
        "CREATE INDEX IF NOT EXISTS idx_tg_downloaded_status ON downloaded(status, id DESC)",
        "CREATE INDEX IF NOT EXISTS idx_tg_media_chat ON chat_media_index(chat_id)",
        "CREATE INDEX IF NOT EXISTS idx_tg_tag_chat ON chat_tag_map(chat_id, tag)",
        "CREATE INDEX IF NOT EXISTS idx_tg_tag_lower ON chat_tag_map(chat_id, lower(tag), message_id)",
        "CREATE INDEX IF NOT EXISTS idx_tg_tag_links_chat ON chat_tag_links(chat_id)",
    ];
    for stmt in stmts {
        sqlx::query(stmt).execute(pool).await?;
    }
    ensure_meta_columns(pool).await?;
    Ok(())
}

/// 旧库可能缺少后加字段，启动时按需补齐。
async fn ensure_meta_columns(pool: &SqlitePool) -> anyhow::Result<()> {
    let rows = sqlx::query("PRAGMA table_info(chat_index_meta)")
        .fetch_all(pool)
        .await?;
    let existing: std::collections::HashSet<String> =
        rows.iter().map(|r| r.get::<String, _>("name")).collect();
    let cols = [
        ("last_caption_id", "INTEGER NOT NULL DEFAULT 0"),
        ("auto_incremental", "INTEGER NOT NULL DEFAULT 0"),
        ("auto_interval_min", "INTEGER NOT NULL DEFAULT 60"),
    ];
    for (name, decl) in cols {
        if !existing.contains(name) {
            sqlx::query(&format!(
                "ALTER TABLE chat_index_meta ADD COLUMN {name} {decl}"
            ))
            .execute(pool)
            .await?;
        }
    }
    let task_rows = sqlx::query("PRAGMA table_info(tasks)")
        .fetch_all(pool)
        .await?;
    let task_cols: std::collections::HashSet<String> = task_rows
        .iter()
        .map(|r| r.get::<String, _>("name"))
        .collect();
    if !task_cols.contains("test_duration_sec") {
        sqlx::query("ALTER TABLE tasks ADD COLUMN test_duration_sec INTEGER NOT NULL DEFAULT 10")
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// 与 telegramdl `/api/tasks` 返回结构保持一致的任务视图（额外带 `live`）。
#[derive(Debug, Clone, Default)]
pub struct ArchivedTask {
    pub id: i64,
    pub chat_id: String,
    pub chat_title: String,
    pub status: String,
    pub media_types: Value,
    pub use_text_as_folder: bool,
    pub min_folder_title_len: i64,
    pub start_message_id: i64,
    pub end_message_id: Option<i64>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub last_message_id: i64,
    pub current_folder: Option<String>,
    pub processed_count: i64,
    pub downloaded_count: i64,
    pub failed_count: i64,
    pub skipped_count: i64,
    pub last_error: Option<String>,
    pub last_log: Option<String>,
    pub download_order: String,
    pub test_mode: bool,
    pub test_duration_sec: i64,
    pub concurrency: i64,
    pub file_formats: Value,
    pub min_file_bytes: i64,
    pub max_file_bytes: i64,
    pub max_messages: Option<i64>,
    pub delay_min: f64,
    pub delay_max: f64,
    pub folder_mode: String,
    pub include_tags: Value,
    pub caption_keywords: Value,
    pub tag_match_mode: String,
    pub download_mode: String,
    pub created_at: String,
    pub updated_at: String,
}

impl ArchivedTask {
    pub fn from_row(row: &sqlx::sqlite::SqliteRow) -> Self {
        let parse_json = |col: &str, fallback: Value| -> Value {
            row.get::<Option<String>, _>(col)
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(fallback)
        };
        Self {
            id: row.get("id"),
            chat_id: row.get("chat_id"),
            chat_title: row.get("chat_title"),
            status: row.get("status"),
            media_types: parse_json("media_types", json!([])),
            use_text_as_folder: row.get::<i64, _>("use_text_as_folder") != 0,
            min_folder_title_len: row.get("min_folder_title_len"),
            start_message_id: row.get("start_message_id"),
            end_message_id: row.get("end_message_id"),
            start_date: row.get("start_date"),
            end_date: row.get("end_date"),
            last_message_id: row.get("last_message_id"),
            current_folder: row.get("current_folder"),
            processed_count: row.get("processed_count"),
            downloaded_count: row.get("downloaded_count"),
            failed_count: row.get("failed_count"),
            skipped_count: row.get("skipped_count"),
            last_error: row.get("last_error"),
            last_log: row.get("last_log"),
            download_order: row.get("download_order"),
            test_mode: row.get::<i64, _>("test_mode") != 0,
            test_duration_sec: row.get("test_duration_sec"),
            concurrency: row.get("concurrency"),
            file_formats: parse_json("file_formats", json!([])),
            min_file_bytes: row.get("min_file_bytes"),
            max_file_bytes: row.get("max_file_bytes"),
            max_messages: row.get("max_messages"),
            delay_min: row.get("delay_min"),
            delay_max: row.get("delay_max"),
            folder_mode: row.get("folder_mode"),
            include_tags: parse_json("include_tags", json!([])),
            caption_keywords: parse_json("caption_keywords", json!([])),
            tag_match_mode: row.get("tag_match_mode"),
            download_mode: row.get("download_mode"),
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "chat_id": self.chat_id,
            "chat_title": self.chat_title,
            "status": self.status,
            "media_types": self.media_types,
            "use_text_as_folder": self.use_text_as_folder,
            "min_folder_title_len": self.min_folder_title_len,
            "start_message_id": self.start_message_id,
            "end_message_id": self.end_message_id,
            "start_date": self.start_date,
            "end_date": self.end_date,
            "last_message_id": self.last_message_id,
            "current_folder": self.current_folder,
            "processed_count": self.processed_count,
            "downloaded_count": self.downloaded_count,
            "failed_count": self.failed_count,
            "skipped_count": self.skipped_count,
            "last_error": self.last_error,
            "last_log": self.last_log,
            "download_order": self.download_order,
            "test_mode": self.test_mode,
            "test_duration_sec": self.test_duration_sec,
            "concurrency": self.concurrency,
            "file_formats": self.file_formats,
            "min_file_bytes": self.min_file_bytes,
            "max_file_bytes": self.max_file_bytes,
            "max_messages": self.max_messages,
            "delay_min": self.delay_min,
            "delay_max": self.delay_max,
            "folder_mode": self.folder_mode,
            "include_tags": self.include_tags,
            "caption_keywords": self.caption_keywords,
            "tag_match_mode": self.tag_match_mode,
            "download_mode": self.download_mode,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

pub async fn get_task(pool: &SqlitePool, id: i64) -> anyhow::Result<Option<ArchivedTask>> {
    let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(ArchivedTask::from_row))
}

pub async fn list_tasks(pool: &SqlitePool) -> anyhow::Result<Vec<ArchivedTask>> {
    let rows = sqlx::query("SELECT * FROM tasks ORDER BY id DESC")
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(ArchivedTask::from_row).collect())
}

#[derive(Debug, Clone, Default)]
pub struct TaskPatch {
    pub chat_title: Option<String>,
    pub status: Option<String>,
    pub media_types: Option<String>,
    pub start_message_id: Option<i64>,
    pub end_message_id: Option<i64>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub folder_mode: Option<String>,
    pub last_message_id: Option<i64>,
    pub current_folder: Option<String>,
    pub processed_count: Option<i64>,
    pub downloaded_count: Option<i64>,
    pub failed_count: Option<i64>,
    pub skipped_count: Option<i64>,
    pub last_error: Option<String>,
    pub last_log: Option<String>,
    pub include_tags: Option<String>,
    pub caption_keywords: Option<String>,
    pub tag_match_mode: Option<String>,
    pub concurrency: Option<i64>,
    pub file_formats: Option<String>,
    pub min_file_bytes: Option<i64>,
    pub max_file_bytes: Option<i64>,
    pub max_messages: Option<i64>,
    pub delay_min: Option<f64>,
    pub delay_max: Option<f64>,
    pub download_order: Option<String>,
    pub download_mode: Option<String>,
    pub test_mode: Option<bool>,
    pub test_duration_sec: Option<i64>,
}

pub async fn patch_task(pool: &SqlitePool, id: i64, p: &TaskPatch) -> anyhow::Result<()> {
    let now = now_iso();
    sqlx::query(
        r#"UPDATE tasks SET
            chat_title = COALESCE(?, chat_title),
            status = COALESCE(?, status),
            media_types = COALESCE(?, media_types),
            start_message_id = COALESCE(?, start_message_id),
            end_message_id = COALESCE(?, end_message_id),
            start_date = COALESCE(?, start_date),
            end_date = COALESCE(?, end_date),
            folder_mode = COALESCE(?, folder_mode),
            last_message_id = COALESCE(?, last_message_id),
            current_folder = COALESCE(?, current_folder),
            processed_count = COALESCE(?, processed_count),
            downloaded_count = COALESCE(?, downloaded_count),
            failed_count = COALESCE(?, failed_count),
            skipped_count = COALESCE(?, skipped_count),
            last_error = COALESCE(?, last_error),
            last_log = COALESCE(?, last_log),
            include_tags = COALESCE(?, include_tags),
            caption_keywords = COALESCE(?, caption_keywords),
            tag_match_mode = COALESCE(?, tag_match_mode),
            concurrency = COALESCE(?, concurrency),
            file_formats = COALESCE(?, file_formats),
            min_file_bytes = COALESCE(?, min_file_bytes),
            max_file_bytes = COALESCE(?, max_file_bytes),
            max_messages = COALESCE(?, max_messages),
            delay_min = COALESCE(?, delay_min),
            delay_max = COALESCE(?, delay_max),
            download_order = COALESCE(?, download_order),
            download_mode = COALESCE(?, download_mode),
            test_mode = COALESCE(?, test_mode),
            test_duration_sec = COALESCE(?, test_duration_sec),
            updated_at = ?
        WHERE id = ?"#,
    )
    .bind(p.chat_title.as_deref())
    .bind(p.status.as_deref())
    .bind(p.media_types.as_deref())
    .bind(p.start_message_id)
    .bind(p.end_message_id)
    .bind(p.start_date.as_deref())
    .bind(p.end_date.as_deref())
    .bind(p.folder_mode.as_deref())
    .bind(p.last_message_id)
    .bind(p.current_folder.as_deref())
    .bind(p.processed_count)
    .bind(p.downloaded_count)
    .bind(p.failed_count)
    .bind(p.skipped_count)
    .bind(p.last_error.as_deref())
    .bind(p.last_log.as_deref())
    .bind(p.include_tags.as_deref())
    .bind(p.caption_keywords.as_deref())
    .bind(p.tag_match_mode.as_deref())
    .bind(p.concurrency)
    .bind(p.file_formats.as_deref())
    .bind(p.min_file_bytes)
    .bind(p.max_file_bytes)
    .bind(p.max_messages)
    .bind(p.delay_min)
    .bind(p.delay_max)
    .bind(p.download_order.as_deref())
    .bind(p.download_mode.as_deref())
    .bind(p.test_mode.map(|b| if b { 1i64 } else { 0i64 }))
    .bind(p.test_duration_sec)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn append_log(pool: &SqlitePool, id: i64, line: &str) -> anyhow::Result<()> {
    let row = sqlx::query("SELECT last_log FROM tasks WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    let prev = row
        .and_then(|r| r.get::<Option<String>, _>("last_log"))
        .unwrap_or_default();
    let stamp = Utc::now().format("%H:%M:%S").to_string();
    let next = if prev.is_empty() {
        format!("[{stamp}] {line}")
    } else {
        format!("{prev}\n[{stamp}] {line}")
    };
    // 只保留最近 100 行
    let lines: Vec<&str> = next.lines().collect();
    let start = lines.len().saturating_sub(100);
    let trimmed = lines[start..].join("\n");
    sqlx::query("UPDATE tasks SET last_log = ?, updated_at = ? WHERE id = ?")
        .bind(&trimmed)
        .bind(now_iso())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_task_rows(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM downloaded WHERE task_id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM tasks WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn mark_downloaded(
    pool: &SqlitePool,
    task_id: i64,
    message_id: i64,
    chat_id: &str,
    chat_title: &str,
    file_name: &str,
    file_path: &str,
    media_type: &str,
    size: i64,
    status: &str,
    error: Option<&str>,
) -> anyhow::Result<()> {
    let now = now_iso();
    sqlx::query(
        r#"INSERT INTO downloaded
            (task_id, message_id, chat_id, chat_title, file_name, file_path, media_type, size, status, error, created_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT(task_id, message_id) DO UPDATE SET
            chat_id = excluded.chat_id,
            chat_title = excluded.chat_title,
            file_name = excluded.file_name,
            file_path = excluded.file_path,
            media_type = excluded.media_type,
            size = excluded.size,
            status = excluded.status,
            error = excluded.error"#,
    )
    .bind(task_id)
    .bind(message_id)
    .bind(chat_id)
    .bind(chat_title)
    .bind(file_name)
    .bind(file_path)
    .bind(media_type)
    .bind(size)
    .bind(status)
    .bind(error)
    .bind(&now)
    .execute(pool)
    .await?;
    if status == "done" {
        sqlx::query(
            r#"INSERT INTO chat_completed(chat_id, message_id, file_path, updated_at)
               VALUES (?, ?, ?, ?)
               ON CONFLICT(chat_id, message_id) DO UPDATE SET
                 file_path = excluded.file_path, updated_at = excluded.updated_at"#,
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(file_path)
        .bind(&now)
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub async fn get_chat_completed_path(
    pool: &SqlitePool,
    chat_id: &str,
    message_id: i64,
) -> anyhow::Result<Option<Option<String>>> {
    let row =
        sqlx::query("SELECT file_path FROM chat_completed WHERE chat_id = ? AND message_id = ?")
            .bind(chat_id)
            .bind(message_id)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|r| r.get::<Option<String>, _>("file_path")))
}

pub async fn is_message_done(
    pool: &SqlitePool,
    task_id: i64,
    message_id: i64,
) -> anyhow::Result<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(1) FROM downloaded WHERE task_id = ? AND message_id = ? AND status = 'done'",
    )
    .bind(task_id)
    .bind(message_id)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

pub async fn list_history(
    pool: &SqlitePool,
    q: &str,
    chat_id: &str,
    status: &str,
    media_type: &str,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<Value>, i64)> {
    let like = format!("%{}%", q.trim());
    let rows = sqlx::query(
        r#"SELECT * FROM downloaded
           WHERE (? = '' OR status = ?)
             AND (? = '' OR chat_id = ?)
             AND (? = '' OR media_type = ?)
             AND (? = '' OR file_name LIKE ? OR file_path LIKE ? OR chat_title LIKE ?)
           ORDER BY id DESC LIMIT ? OFFSET ?"#,
    )
    .bind(status)
    .bind(status)
    .bind(chat_id)
    .bind(chat_id)
    .bind(media_type)
    .bind(media_type)
    .bind(q.trim())
    .bind(&like)
    .bind(&like)
    .bind(&like)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(1) FROM downloaded
           WHERE (? = '' OR status = ?)
             AND (? = '' OR chat_id = ?)
             AND (? = '' OR media_type = ?)
             AND (? = '' OR file_name LIKE ? OR file_path LIKE ? OR chat_title LIKE ?)"#,
    )
    .bind(status)
    .bind(status)
    .bind(chat_id)
    .bind(chat_id)
    .bind(media_type)
    .bind(media_type)
    .bind(q.trim())
    .bind(&like)
    .bind(&like)
    .bind(&like)
    .fetch_one(pool)
    .await?;
    let items = rows
        .iter()
        .map(|r| {
            let status: String = r.get("status");
            let error: Option<String> = r.get("error");
            json!({
                "id": r.get::<i64, _>("id"),
                "task_id": r.get::<i64, _>("task_id"),
                "message_id": r.get::<i64, _>("message_id"),
                "chat_id": r.get::<String, _>("chat_id"),
                "chat_title": r.get::<String, _>("chat_title"),
                "file_name": r.get::<String, _>("file_name"),
                "file_path": r.get::<String, _>("file_path"),
                "media_type": r.get::<String, _>("media_type"),
                "size": r.get::<i64, _>("size"),
                "status": status,
                "error": error,
                "created_at": r.get::<String, _>("created_at"),
            })
        })
        .collect();
    Ok((items, total))
}

pub async fn history_groups(
    pool: &SqlitePool,
    q: &str,
    status: &str,
) -> anyhow::Result<Vec<Value>> {
    let like = format!("%{}%", q.trim());
    let rows = sqlx::query(
        r#"SELECT chat_id, MAX(chat_title) AS chat_title, COUNT(1) AS count
           FROM downloaded
           WHERE (? = '' OR status = ?)
             AND (? = '' OR file_name LIKE ? OR chat_title LIKE ?)
           GROUP BY chat_id ORDER BY count DESC"#,
    )
    .bind(status)
    .bind(status)
    .bind(q.trim())
    .bind(&like)
    .bind(&like)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "chat_id": r.get::<String, _>("chat_id"),
                "chat_title": r.get::<String, _>("chat_title"),
                "count": r.get::<i64, _>("count"),
            })
        })
        .collect())
}

pub async fn load_tag_groups(pool: &SqlitePool, chat_id: &str) -> anyhow::Result<Vec<Vec<String>>> {
    let rows = sqlx::query(
        "SELECT tags FROM chat_media_index WHERE chat_id = ? AND tags != '[]' AND tags IS NOT NULL",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await?;
    let mut groups = Vec::new();
    for r in rows {
        let raw: Option<String> = r.get("tags");
        let Some(raw) = raw else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let tags: Vec<String> = v
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !tags.is_empty() {
            groups.push(tags);
        }
    }
    Ok(groups)
}

pub async fn load_relation_tag_groups(
    pool: &SqlitePool,
    chat_id: &str,
) -> anyhow::Result<Vec<Vec<String>>> {
    let mut groups = load_tag_groups(pool, chat_id).await?;
    groups.extend(load_manual_tag_links(pool, chat_id).await?);
    Ok(groups)
}

pub fn manual_link_key(tags: &[String]) -> String {
    let mut keys: Vec<String> = tags
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    keys.sort();
    keys.dedup();
    keys.join("\u{1f}")
}

pub async fn load_manual_tag_links(
    pool: &SqlitePool,
    chat_id: &str,
) -> anyhow::Result<Vec<Vec<String>>> {
    let rows = sqlx::query("SELECT tags FROM chat_tag_links WHERE chat_id = ? ORDER BY id ASC")
        .bind(chat_id)
        .fetch_all(pool)
        .await?;
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for r in rows {
        let raw: String = r.get("tags");
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let tags = crate::organizer::normalize_tag_list(&v);
        if tags.len() < 2 {
            continue;
        }
        let key = manual_link_key(&tags);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(tags);
    }
    Ok(out)
}

pub async fn save_manual_tag_links(
    pool: &SqlitePool,
    chat_id: &str,
    links: Vec<Vec<String>>,
) -> anyhow::Result<Vec<Vec<String>>> {
    let mut cleaned: Vec<Vec<String>> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for link in links {
        let tags = crate::organizer::normalize_tag_list(&json!(link));
        if tags.len() < 2 {
            continue;
        }
        let key = manual_link_key(&tags);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        cleaned.push(tags);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM chat_tag_links WHERE chat_id = ?")
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
    let now = now_iso();
    for tags in &cleaned {
        sqlx::query("INSERT INTO chat_tag_links(chat_id, tags, created_at) VALUES (?, ?, ?)")
            .bind(chat_id)
            .bind(serde_json::to_string(tags).unwrap_or_else(|_| "[]".into()))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(cleaned)
}

pub async fn add_manual_tag_link(
    pool: &SqlitePool,
    chat_id: &str,
    raw_tags: &Value,
) -> Result<Vec<Vec<String>>, String> {
    let new_tags = crate::organizer::normalize_tag_list(raw_tags);
    if new_tags.len() < 2 {
        return Err("至少需要两个标签才能关联".to_string());
    }
    let new_set: std::collections::HashSet<String> =
        new_tags.iter().map(|t| t.to_lowercase()).collect();
    let current = load_manual_tag_links(pool, chat_id)
        .await
        .map_err(|e| format!("{e}"))?;
    let mut merged = new_tags;
    let mut kept: Vec<Vec<String>> = Vec::new();
    for link in current {
        let link_set: std::collections::HashSet<String> =
            link.iter().map(|t| t.to_lowercase()).collect();
        if link_set.is_disjoint(&new_set) {
            kept.push(link);
            continue;
        }
        for t in link {
            if !merged.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                merged.push(t);
            }
        }
    }
    kept.push(merged);
    save_manual_tag_links(pool, chat_id, kept)
        .await
        .map_err(|e| format!("{e}"))
}

pub async fn remove_manual_tag_link(
    pool: &SqlitePool,
    chat_id: &str,
    raw_tags: &Value,
) -> Result<Vec<Vec<String>>, String> {
    let target = crate::organizer::normalize_tag_list(raw_tags);
    if target.len() < 2 {
        return Err("标签无效".to_string());
    }
    let target_key = manual_link_key(&target);
    let current = load_manual_tag_links(pool, chat_id)
        .await
        .map_err(|e| format!("{e}"))?;
    let kept: Vec<Vec<String>> = current
        .into_iter()
        .filter(|link| manual_link_key(link) != target_key)
        .collect();
    save_manual_tag_links(pool, chat_id, kept)
        .await
        .map_err(|e| format!("{e}"))
}

pub async fn rewrite_file_paths_dir_move(
    pool: &SqlitePool,
    src: &std::path::Path,
    dst: &std::path::Path,
) -> anyhow::Result<()> {
    let src_s = src.to_string_lossy().to_string();
    let dst_s = dst.to_string_lossy().to_string();
    let like = format!("{src_s}%");
    let rows =
        sqlx::query("SELECT id, file_path FROM downloaded WHERE file_path = ? OR file_path LIKE ?")
            .bind(&src_s)
            .bind(&like)
            .fetch_all(pool)
            .await?;
    for r in rows {
        let id: i64 = r.get("id");
        let path: String = r.get("file_path");
        if let Some(rest) = path.strip_prefix(&src_s) {
            let next = format!("{dst_s}{rest}");
            sqlx::query("UPDATE downloaded SET file_path = ? WHERE id = ?")
                .bind(&next)
                .bind(id)
                .execute(pool)
                .await?;
        }
    }
    let rows = sqlx::query(
        "SELECT chat_id, message_id, file_path FROM chat_completed WHERE file_path = ? OR file_path LIKE ?",
    )
    .bind(&src_s)
    .bind(&like)
    .fetch_all(pool)
    .await?;
    for r in rows {
        let chat_id: String = r.get("chat_id");
        let message_id: i64 = r.get("message_id");
        let path: String = r.get("file_path");
        if let Some(rest) = path.strip_prefix(&src_s) {
            let next = format!("{dst_s}{rest}");
            sqlx::query(
                "UPDATE chat_completed SET file_path = ?, updated_at = ? WHERE chat_id = ? AND message_id = ?",
            )
            .bind(&next)
            .bind(now_iso())
            .bind(&chat_id)
            .bind(message_id)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

pub async fn clear_chat_index(pool: &SqlitePool, chat_id: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM chat_tag_map WHERE chat_id = ?")
        .bind(chat_id)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM chat_media_index WHERE chat_id = ?")
        .bind(chat_id)
        .execute(pool)
        .await?;
    sqlx::query(
        r#"UPDATE chat_index_meta
           SET media_count = 0, scanned_count = 0, last_message_id = 0,
               last_caption_id = 0, last_error = NULL, updated_at = ?
           WHERE chat_id = ?"#,
    )
    .bind(now_iso())
    .bind(chat_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn count_media_index(pool: &SqlitePool, chat_id: &str) -> anyhow::Result<i64> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(1) FROM chat_media_index WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_one(pool)
        .await?;
    Ok(n)
}

/// 索引中该消息的文案（用于回填/相册继承后的离线文案回查）。
pub async fn get_indexed_caption(
    pool: &SqlitePool,
    chat_id: &str,
    message_id: i64,
) -> anyhow::Result<Option<String>> {
    let cap: Option<String> = sqlx::query_scalar(
        "SELECT caption FROM chat_media_index WHERE chat_id = ? AND message_id = ? AND caption IS NOT NULL AND caption != ''",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    Ok(cap.filter(|s| !s.trim().is_empty()))
}

pub struct IndexWriteItem {
    pub message_id: i64,
    pub grouped_id: Option<String>,
    pub media_type: String,
    pub caption: String,
    pub tags: Vec<String>,
    pub msg_date: String,
}

/// 批量事务写入索引与标签映射（索引扫描/回填共用）。
pub async fn write_index_batch(
    pool: &SqlitePool,
    chat_id: &str,
    items: &[IndexWriteItem],
) -> anyhow::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let now = now_iso();
    let mut tx = pool.begin().await?;
    for it in items {
        sqlx::query(
            r#"INSERT INTO chat_media_index
                (chat_id, message_id, grouped_id, media_type, caption, tags, msg_date, updated_at)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?)
               ON CONFLICT(chat_id, message_id) DO UPDATE SET
                grouped_id = excluded.grouped_id,
                media_type = excluded.media_type,
                caption = excluded.caption,
                tags = excluded.tags,
                msg_date = excluded.msg_date,
                updated_at = excluded.updated_at"#,
        )
        .bind(chat_id)
        .bind(it.message_id)
        .bind(it.grouped_id.as_deref())
        .bind(&it.media_type)
        .bind(&it.caption)
        .bind(serde_json::to_string(&it.tags).unwrap_or_else(|_| "[]".into()))
        .bind(&it.msg_date)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM chat_tag_map WHERE chat_id = ? AND message_id = ?")
            .bind(chat_id)
            .bind(it.message_id)
            .execute(&mut *tx)
            .await?;
    }
    let mut tag_rows: Vec<(&str, &str, i64)> = Vec::new();
    for it in items {
        for tag in &it.tags {
            if !tag.trim().is_empty() {
                tag_rows.push((chat_id, tag.as_str(), it.message_id));
            }
        }
    }
    if !tag_rows.is_empty() {
        let mut qb = sqlx::QueryBuilder::new(
            "INSERT OR IGNORE INTO chat_tag_map(chat_id, tag, message_id) ",
        );
        qb.push_values(tag_rows.iter(), |mut b, (cid, tag, mid)| {
            b.push_bind(*cid).push_bind(*tag).push_bind(*mid);
        });
        qb.build().execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[allow(dead_code, clippy::too_many_arguments)]
pub async fn upsert_media_index_item(
    pool: &SqlitePool,
    chat_id: &str,
    message_id: i64,
    caption: &str,
    tags: &[String],
    grouped_id: Option<&str>,
    media_type: &str,
    msg_date: &str,
) -> anyhow::Result<()> {
    let item = IndexWriteItem {
        message_id,
        grouped_id: grouped_id.map(str::to_string),
        media_type: media_type.to_string(),
        caption: caption.to_string(),
        tags: tags.to_vec(),
        msg_date: msg_date.to_string(),
    };
    write_index_batch(pool, chat_id, &[item]).await
}

pub async fn get_last_caption_message_id(pool: &SqlitePool, chat_id: &str) -> anyhow::Result<i64> {
    let id: Option<i64> = sqlx::query_scalar(
        "SELECT message_id FROM chat_media_index WHERE chat_id = ? AND caption != '' ORDER BY message_id DESC LIMIT 1",
    )
    .bind(chat_id)
    .fetch_optional(pool)
    .await?;
    Ok(id.unwrap_or(0))
}

/// 两条文案之间无文案的视频归到下一条文案。
pub async fn backfill_empty_video_captions(
    pool: &SqlitePool,
    chat_id: &str,
    caption: &str,
    after_message_id: i64,
    before_message_id: i64,
) -> anyhow::Result<Vec<i64>> {
    let caption = caption.trim();
    if caption.is_empty() || before_message_id <= after_message_id + 1 {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        r#"SELECT message_id, grouped_id, media_type, msg_date
           FROM chat_media_index
           WHERE chat_id = ?
             AND message_id > ? AND message_id < ?
             AND (caption = '' OR caption IS NULL)
             AND media_type IN ('video', 'video_note')
           ORDER BY message_id ASC"#,
    )
    .bind(chat_id)
    .bind(after_message_id)
    .bind(before_message_id)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let tags = crate::organizer::extract_tags(caption);
    let mut updated = Vec::new();
    let mut items = Vec::new();
    for r in rows {
        let mid: i64 = r.get("message_id");
        let grouped: Option<String> = r.get("grouped_id");
        let media_type: Option<String> = r.get("media_type");
        let msg_date: Option<String> = r.get("msg_date");
        items.push(IndexWriteItem {
            message_id: mid,
            grouped_id: grouped,
            media_type: media_type.unwrap_or_default(),
            caption: caption.to_string(),
            tags: tags.clone(),
            msg_date: msg_date.unwrap_or_default(),
        });
        updated.push(mid);
    }
    write_index_batch(pool, chat_id, &items).await?;
    Ok(updated)
}

pub async fn set_auto_index(
    pool: &SqlitePool,
    chat_id: &str,
    enabled: bool,
    interval_min: i64,
    chat_title: &str,
) -> anyhow::Result<()> {
    let now = now_iso();
    sqlx::query(
        r#"INSERT INTO chat_index_meta
            (chat_id, chat_title, status, auto_incremental, auto_interval_min, updated_at)
           VALUES (?, ?, 'idle', ?, ?, ?)
           ON CONFLICT(chat_id) DO UPDATE SET
            auto_incremental = excluded.auto_incremental,
            auto_interval_min = excluded.auto_interval_min,
            chat_title = CASE WHEN excluded.chat_title != '' THEN excluded.chat_title ELSE chat_index_meta.chat_title END,
            updated_at = excluded.updated_at"#,
    )
    .bind(chat_id)
    .bind(chat_title)
    .bind(if enabled { 1i64 } else { 0i64 })
    .bind(interval_min)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_auto_index_chats(
    pool: &SqlitePool,
) -> anyhow::Result<Vec<(String, String, Option<String>, i64)>> {
    let rows = sqlx::query(
        "SELECT chat_id, chat_title, last_scan_at, auto_interval_min FROM chat_index_meta WHERE auto_incremental = 1 ORDER BY chat_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("chat_id"),
                r.get::<String, _>("chat_title"),
                r.get::<Option<String>, _>("last_scan_at"),
                r.get::<i64, _>("auto_interval_min"),
            )
        })
        .collect())
}

/// 扫描群组目录内文件名带消息 ID 的完整文件，写入 chat_completed；
/// 同时清理路径失效且本地找不到文件的过期完成记录（例如旧容器迁移的路径）。
pub async fn sync_local_completed_from_dir(
    pool: &SqlitePool,
    chat_id: &str,
    group_dir: &Path,
) -> anyhow::Result<(usize, usize)> {
    let known_rows = sqlx::query("SELECT message_id FROM chat_media_index WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_all(pool)
        .await?;
    let known: std::collections::HashSet<i64> = known_rows
        .iter()
        .map(|r| r.get::<i64, _>("message_id"))
        .collect();
    let dir = group_dir.to_path_buf();
    let known_clone = known.clone();
    let (found, local_all) = tokio::task::spawn_blocking(move || {
        let found = crate::organizer::collect_local_message_ids(&dir, Some(&known_clone));
        let local_all = crate::organizer::collect_local_message_ids(&dir, None);
        (found, local_all)
    })
    .await
    .map_err(|e| anyhow::anyhow!("扫描本地文件失败：{e}"))?;
    let now = now_iso();
    let mut added = 0usize;
    let mut pruned = 0usize;
    let existing_rows =
        sqlx::query("SELECT message_id, file_path FROM chat_completed WHERE chat_id = ?")
            .bind(chat_id)
            .fetch_all(pool)
            .await?;
    let mut already = std::collections::HashSet::new();
    for r in &existing_rows {
        let mid: i64 = r.get("message_id");
        already.insert(mid);
        let path: Option<String> = r.get("file_path");
        let path_ok = path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(|p| crate::organizer::file_looks_complete(Path::new(p), 0))
            .unwrap_or(false);
        if path_ok || local_all.contains(&mid) {
            continue;
        }
        sqlx::query("DELETE FROM chat_completed WHERE chat_id = ? AND message_id = ?")
            .bind(chat_id)
            .bind(mid)
            .execute(pool)
            .await?;
        pruned += 1;
    }
    for mid in found {
        if already.contains(&mid) {
            continue;
        }
        sqlx::query(
            "INSERT OR IGNORE INTO chat_completed(chat_id, message_id, file_path, updated_at) VALUES (?, ?, NULL, ?)",
        )
        .bind(chat_id)
        .bind(mid)
        .bind(&now)
        .execute(pool)
        .await?;
        added += 1;
    }
    Ok((added, pruned))
}

/// 监控/队列统计：命中过滤条件且未完成的本地索引条数。
#[allow(clippy::too_many_arguments)]
pub async fn count_index_pending(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    keywords: &[String],
    kw_mode: &str,
    media_types: &[String],
) -> anyhow::Result<i64> {
    let mut qb =
        sqlx::QueryBuilder::new("SELECT COUNT(1) FROM chat_media_index m WHERE m.chat_id = ");
    qb.push_bind(chat_id.to_string());
    qb.push(
        " AND NOT EXISTS (SELECT 1 FROM chat_completed c WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id)",
    );
    qb.push(" AND NOT EXISTS (SELECT 1 FROM downloaded d WHERE d.task_id = ");
    qb.push_bind(task_id);
    qb.push(" AND d.message_id = m.message_id AND d.status = 'done')");
    push_index_match_filters(
        &mut qb,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    );
    Ok(qb.build_query_scalar().fetch_one(pool).await.unwrap_or(0))
}

pub struct GapRow {
    pub message_id: i64,
    pub caption: String,
    pub media_type: Option<String>,
    pub msg_date: Option<String>,
}

pub async fn count_failed(pool: &SqlitePool, task_id: i64) -> anyhow::Result<i64> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(1) FROM downloaded WHERE task_id = ? AND status = 'failed'",
    )
    .bind(task_id)
    .fetch_one(pool)
    .await?;
    Ok(n)
}

/// 监控任务差集：本地索引中命中过滤条件且未被群组/任务记录为完成的媒体。
#[allow(clippy::too_many_arguments)]
pub async fn list_index_gap_rows(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    keywords: &[String],
    kw_mode: &str,
    media_types: &[String],
    limit: i64,
    order: &str,
) -> anyhow::Result<Vec<GapRow>> {
    let mut qb = sqlx::QueryBuilder::new(
        "SELECT m.message_id, m.caption, m.media_type, m.msg_date FROM chat_media_index m WHERE m.chat_id = ",
    );
    qb.push_bind(chat_id.to_string());
    qb.push(
        " AND NOT EXISTS (SELECT 1 FROM chat_completed c WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id)",
    );
    qb.push(" AND NOT EXISTS (SELECT 1 FROM downloaded d WHERE d.task_id = ");
    qb.push_bind(task_id);
    qb.push(" AND d.message_id = m.message_id AND d.status = 'done')");
    if !media_types.is_empty() {
        qb.push(" AND LOWER(COALESCE(m.media_type, '')) IN (");
        let mut sep = qb.separated(", ");
        for t in media_types {
            sep.push_bind(t.to_lowercase());
        }
        sep.push_unseparated(")");
    }
    if !tags.is_empty() {
        if tag_mode == "all" {
            for t in tags {
                qb.push(
                    " AND m.message_id IN (SELECT tm.message_id FROM chat_tag_map tm WHERE tm.chat_id = ",
                );
                qb.push_bind(chat_id.to_string());
                qb.push(" AND lower(tm.tag) = lower(");
                qb.push_bind(t.clone());
                qb.push("))");
            }
        } else {
            qb.push(
                " AND m.message_id IN (SELECT tm.message_id FROM chat_tag_map tm WHERE tm.chat_id = ",
            );
            qb.push_bind(chat_id.to_string());
            qb.push(" AND lower(tm.tag) IN (");
            let mut sep = qb.separated(", ");
            for t in tags {
                sep.push_bind(t.to_lowercase());
            }
            sep.push_unseparated("))");
        }
    }
    if !keywords.is_empty() {
        if kw_mode == "all" {
            for k in keywords {
                qb.push(" AND LOWER(m.caption) LIKE ");
                qb.push_bind(format!("%{}%", k.to_lowercase()));
            }
        } else {
            qb.push(" AND (");
            let mut sep = qb.separated(" OR ");
            for k in keywords {
                sep.push("LOWER(m.caption) LIKE ");
                sep.push_bind(format!("%{}%", k.to_lowercase()));
            }
            sep.push_unseparated(")");
        }
    }
    match order {
        "newest_first" => qb.push(" ORDER BY m.message_id DESC"),
        "added_first" => qb.push(" ORDER BY m.id ASC"),
        _ => qb.push(" ORDER BY m.message_id ASC"),
    };
    if limit > 0 {
        qb.push(" LIMIT ");
        qb.push_bind(limit);
    }
    let rows = qb.build().fetch_all(pool).await?;
    Ok(rows
        .iter()
        .map(|r| GapRow {
            message_id: r.get("message_id"),
            caption: r.get::<Option<String>, _>("caption").unwrap_or_default(),
            media_type: r.get("media_type"),
            msg_date: r.get("msg_date"),
        })
        .collect())
}

fn push_index_match_filters<'a>(
    qb: &mut sqlx::QueryBuilder<'a, sqlx::Sqlite>,
    chat_id: &str,
    tags: &'a [String],
    tag_mode: &str,
    keywords: &'a [String],
    kw_mode: &str,
    media_types: &'a [String],
) {
    if !media_types.is_empty() {
        qb.push(" AND LOWER(COALESCE(m.media_type, '')) IN (");
        let mut sep = qb.separated(", ");
        for t in media_types {
            sep.push_bind(t.to_lowercase());
        }
        sep.push_unseparated(")");
    }
    if !tags.is_empty() {
        if tag_mode == "all" {
            for t in tags {
                qb.push(
                    " AND m.message_id IN (SELECT tm.message_id FROM chat_tag_map tm WHERE tm.chat_id = ",
                );
                qb.push_bind(chat_id.to_string());
                qb.push(" AND lower(tm.tag) = lower(");
                qb.push_bind(t.clone());
                qb.push("))");
            }
        } else {
            qb.push(
                " AND m.message_id IN (SELECT tm.message_id FROM chat_tag_map tm WHERE tm.chat_id = ",
            );
            qb.push_bind(chat_id.to_string());
            qb.push(" AND lower(tm.tag) IN (");
            let mut sep = qb.separated(", ");
            for t in tags {
                sep.push_bind(t.to_lowercase());
            }
            sep.push_unseparated("))");
        }
    }
    if !keywords.is_empty() {
        if kw_mode == "all" {
            for k in keywords {
                qb.push(" AND LOWER(m.caption) LIKE ");
                qb.push_bind(format!("%{}%", k.to_lowercase()));
            }
        } else {
            qb.push(" AND (");
            let mut sep = qb.separated(" OR ");
            for k in keywords {
                sep.push("LOWER(m.caption) LIKE ");
                sep.push_bind(format!("%{}%", k.to_lowercase()));
            }
            sep.push_unseparated(")");
        }
    }
}

/// 任务匹配/队列文件列表（SQL 过滤后分页，total 准确）。
#[allow(clippy::too_many_arguments)]
pub async fn list_task_index_files(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    keywords: &[String],
    kw_mode: &str,
    media_types: &[String],
    queue_only: bool,
    newest_first: bool,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<Value>, i64)> {
    let mut rows_query = sqlx::QueryBuilder::new(
        "SELECT m.message_id, m.media_type, m.caption, m.tags, m.msg_date, (EXISTS (SELECT 1 FROM chat_completed c WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id) OR EXISTS (SELECT 1 FROM downloaded d WHERE d.task_id = ",
    );
    rows_query.push_bind(task_id);
    rows_query.push(
        " AND d.message_id = m.message_id AND d.status = 'done')) AS completed FROM chat_media_index m WHERE m.chat_id = ",
    );
    rows_query.push_bind(chat_id.to_string());
    if queue_only {
        rows_query.push(" AND NOT (EXISTS (SELECT 1 FROM chat_completed c WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id) OR EXISTS (SELECT 1 FROM downloaded d WHERE d.task_id = ");
        rows_query.push_bind(task_id);
        rows_query.push(" AND d.message_id = m.message_id AND d.status = 'done'))");
    }
    push_index_match_filters(
        &mut rows_query,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    );
    rows_query.push(if newest_first {
        " ORDER BY m.message_id DESC LIMIT "
    } else {
        " ORDER BY m.id ASC LIMIT "
    });
    rows_query.push_bind(limit);
    rows_query.push(" OFFSET ");
    rows_query.push_bind(offset);
    let rows = rows_query.build().fetch_all(pool).await?;

    let mut count_query =
        sqlx::QueryBuilder::new("SELECT COUNT(1) FROM chat_media_index m WHERE m.chat_id = ");
    count_query.push_bind(chat_id.to_string());
    if queue_only {
        count_query.push(" AND NOT (EXISTS (SELECT 1 FROM chat_completed c WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id) OR EXISTS (SELECT 1 FROM downloaded d WHERE d.task_id = ");
        count_query.push_bind(task_id);
        count_query.push(" AND d.message_id = m.message_id AND d.status = 'done'))");
    }
    push_index_match_filters(
        &mut count_query,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    );
    let total: i64 = count_query
        .build_query_scalar()
        .fetch_one(pool)
        .await
        .unwrap_or(0);

    let items = rows
        .iter()
        .map(|r| {
            let tags_val: Value = r
                .get::<String, _>("tags")
                .parse::<Value>()
                .unwrap_or_else(|_| json!([]));
            json!({
                "message_id": r.get::<i64, _>("message_id"),
                "media_type": r.get::<Option<String>, _>("media_type"),
                "caption": r.get::<String, _>("caption"),
                "tags": tags_val,
                "msg_date": r.get::<Option<String>, _>("msg_date"),
                "completed": r.get::<i64, _>("completed") != 0,
            })
        })
        .collect();
    Ok((items, total))
}

/// 已处理（本任务 done 或群组完成记录）且命中索引过滤的条数。
#[allow(clippy::too_many_arguments)]
pub async fn count_index_done(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    keywords: &[String],
    kw_mode: &str,
    media_types: &[String],
) -> anyhow::Result<i64> {
    let mut qb =
        sqlx::QueryBuilder::new("SELECT COUNT(1) FROM chat_media_index m WHERE m.chat_id = ");
    qb.push_bind(chat_id.to_string());
    push_index_match_filters(
        &mut qb,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    );
    qb.push(" AND (m.message_id IN (SELECT message_id FROM downloaded WHERE task_id = ");
    qb.push_bind(task_id);
    qb.push(" AND status = 'done') OR m.message_id IN (SELECT message_id FROM chat_completed WHERE chat_id = ");
    qb.push_bind(chat_id.to_string());
    qb.push("))");
    Ok(qb.build_query_scalar().fetch_one(pool).await.unwrap_or(0))
}

/// 已处理文件列表：索引命中且（任务 done 或群组完成记录）。
#[allow(clippy::too_many_arguments)]
pub async fn list_task_done_items(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    keywords: &[String],
    kw_mode: &str,
    media_types: &[String],
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<Value>, i64)> {
    let mut rows_query = sqlx::QueryBuilder::new(
        "SELECT m.message_id, m.grouped_id, m.media_type, m.caption, m.tags, m.msg_date, \
         COALESCE(c.file_path, d.file_path, '') AS file_path, \
         COALESCE(c.updated_at, d.created_at, '') AS created_at \
         FROM chat_media_index m \
         LEFT JOIN chat_completed c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         LEFT JOIN downloaded d ON d.task_id = ",
    );
    rows_query.push_bind(task_id);
    rows_query.push(
        " AND d.message_id = m.message_id AND d.status = 'done' \
         WHERE m.chat_id = ",
    );
    rows_query.push_bind(chat_id.to_string());
    push_index_match_filters(
        &mut rows_query,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    );
    rows_query.push(" AND (c.message_id IS NOT NULL OR d.message_id IS NOT NULL)");
    rows_query.push(" ORDER BY COALESCE(c.updated_at, d.created_at, '') DESC LIMIT ");
    rows_query.push_bind(limit);
    rows_query.push(" OFFSET ");
    rows_query.push_bind(offset);
    let rows = rows_query.build().fetch_all(pool).await?;
    let total = count_index_done(
        pool,
        task_id,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    )
    .await
    .unwrap_or(0);
    let items = rows
        .iter()
        .map(|r| {
            let tags_val: Value = r
                .get::<String, _>("tags")
                .parse::<Value>()
                .unwrap_or_else(|_| json!([]));
            let file_path: String = r.get("file_path");
            let file_name = std::path::Path::new(&file_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            json!({
                "message_id": r.get::<i64, _>("message_id"),
                "grouped_id": r.get::<Option<String>, _>("grouped_id"),
                "media_type": r.get::<Option<String>, _>("media_type"),
                "caption": r.get::<String, _>("caption"),
                "tags": tags_val,
                "msg_date": r.get::<Option<String>, _>("msg_date"),
                "file_path": file_path,
                "file_name": file_name,
                "created_at": r.get::<String, _>("created_at"),
                "completed": true,
            })
        })
        .collect();
    Ok((items, total))
}

/// 未完成（failed/partial）任务行，用于启动时优先续传。
pub async fn list_resume_rows(
    pool: &SqlitePool,
    task_id: i64,
) -> anyhow::Result<Vec<(i64, String, String, String, i64)>> {
    let rows = sqlx::query(
        "SELECT message_id, file_path, file_name, media_type, size FROM downloaded \
         WHERE task_id = ? AND status IN ('failed', 'partial') ORDER BY id ASC",
    )
    .bind(task_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get::<i64, _>("message_id"),
                r.get::<String, _>("file_path"),
                r.get::<String, _>("file_name"),
                r.get::<String, _>("media_type"),
                r.get::<i64, _>("size"),
            )
        })
        .collect())
}

/// 非 done 行的目标文件名 → 消息 ID 映射（`.part` 无消息 ID 时按文件名回查）。
pub async fn map_basenames_to_undone_message_ids(
    pool: &SqlitePool,
    task_id: i64,
    basenames: &[String],
) -> anyhow::Result<std::collections::HashMap<String, i64>> {
    let want: std::collections::HashSet<String> = basenames
        .iter()
        .map(|b| b.trim().to_lowercase())
        .filter(|b| !b.is_empty())
        .collect();
    let mut out = std::collections::HashMap::new();
    if want.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(
        "SELECT message_id, file_path FROM downloaded \
         WHERE task_id = ? AND status != 'done' AND file_path IS NOT NULL AND file_path != ''",
    )
    .bind(task_id)
    .fetch_all(pool)
    .await?;
    for r in rows {
        let mid: i64 = r.get("message_id");
        let path: String = r.get("file_path");
        let name = std::path::Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if want.contains(&name) {
            out.entry(name).or_insert(mid);
        }
    }
    Ok(out)
}

/// 本任务已完成行的目标文件名集合（用于清理临时目录冗余 `.part`）。
pub async fn list_done_basenames(
    pool: &SqlitePool,
    task_id: i64,
) -> anyhow::Result<std::collections::HashSet<String>> {
    let rows = sqlx::query(
        "SELECT file_path FROM downloaded \
         WHERE task_id = ? AND status = 'done' AND file_path IS NOT NULL AND file_path != ''",
    )
    .bind(task_id)
    .fetch_all(pool)
    .await?;
    let mut out = std::collections::HashSet::new();
    for r in rows {
        let p: String = r.get("file_path");
        if let Some(name) = std::path::Path::new(&p)
            .file_name()
            .and_then(|s| s.to_str())
        {
            out.insert(name.to_lowercase());
        }
    }
    Ok(out)
}

pub async fn count_task_index_matches(
    pool: &SqlitePool,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    keywords: &[String],
    kw_mode: &str,
    media_types: &[String],
) -> anyhow::Result<i64> {
    let mut qb =
        sqlx::QueryBuilder::new("SELECT COUNT(1) FROM chat_media_index m WHERE m.chat_id = ");
    qb.push_bind(chat_id.to_string());
    push_index_match_filters(
        &mut qb,
        chat_id,
        tags,
        tag_mode,
        keywords,
        kw_mode,
        media_types,
    );
    Ok(qb.build_query_scalar().fetch_one(pool).await.unwrap_or(0))
}

pub async fn get_download(pool: &SqlitePool, id: i64) -> anyhow::Result<Option<Value>> {
    let row = sqlx::query("SELECT * FROM downloaded WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| {
        json!({
            "id": r.get::<i64, _>("id"),
            "file_path": r.get::<String, _>("file_path"),
            "file_name": r.get::<String, _>("file_name"),
            "chat_title": r.get::<String, _>("chat_title"),
            "chat_id": r.get::<String, _>("chat_id"),
            "size": r.get::<i64, _>("size"),
            "media_type": r.get::<String, _>("media_type"),
            "status": r.get::<String, _>("status"),
            "created_at": r.get::<String, _>("created_at"),
        })
    }))
}
