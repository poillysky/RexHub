use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use fs2::FileExt;
use futures::StreamExt;
use regex::Regex;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgPool, Row};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use rexhub_core::CoreState;
use rexhub_core::serde_util::{parse_i64, parse_python_bool};
use rexhub_core::settings::now_iso_utc;

use crate::state::SystemState;
use crate::util::{py_str, py_truthy, redact_dsn};

pub const KIND_RESOURCE: &str = "resource-db";
pub const KIND_BITMAGNET: &str = "bitmagnet-db";
pub const MAX_UPLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RESTORE_ENTRY_BYTES: u64 = 128 * 1024 * 1024 * 1024;
const MAX_RESTORE_TOTAL_BYTES: u64 = 512 * 1024 * 1024 * 1024;

fn read_entry_limited<R: Read>(reader: &mut R, max: u64) -> Result<Vec<u8>, BackupError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| BackupError::Value(e.to_string()))?;
        if n == 0 {
            break;
        }
        if buf.len() as u64 + n as u64 > max {
            return Err(BackupError::Value("备份文件条目过大".to_string()));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}
pub const COPY_FORMAT: &str = "copy-binary-zip-v1";

pub const RESOURCE_TABLES: [&str; 7] = [
    "article",
    "article_links",
    "article_resources",
    "article_sources",
    "sources",
    "collector_settings",
    "_sqlx_migrations",
];

pub const BITMAGNET_TABLES: [&str; 15] = [
    "torrent_files",
    "torrent_contents",
    "torrents",
    "torrents_torrent_sources",
    "content",
    "content_attributes",
    "content_collections_content",
    "content_collections",
    "torrent_sources",
    "metadata_sources",
    "torrent_tags",
    "bloom_filters",
    "key_values",
    "torrent_pieces",
    "torrent_hints",
];

#[derive(Debug)]
pub enum BackupError {
    Value(String),
    Other(String),
}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> Self {
        Self::Other(e.to_string())
    }
}

impl From<sqlx::Error> for BackupError {
    fn from(e: sqlx::Error) -> Self {
        Self::Other(e.to_string())
    }
}

impl From<zip::result::ZipError> for BackupError {
    fn from(e: zip::result::ZipError) -> Self {
        Self::Other(e.to_string())
    }
}

impl From<tokio::task::JoinError> for BackupError {
    fn from(e: tokio::task::JoinError) -> Self {
        Self::Other(e.to_string())
    }
}

pub fn wanted_tables(kind: &str) -> Result<&'static [&'static str], BackupError> {
    match kind {
        KIND_RESOURCE => Ok(&RESOURCE_TABLES),
        KIND_BITMAGNET => Ok(&BITMAGNET_TABLES),
        _ => Err(BackupError::Value(format!("未知备份类型：{kind}"))),
    }
}

pub fn backups_root(core: &CoreState, kind: &str) -> Result<PathBuf, BackupError> {
    wanted_tables(kind)?;
    let d = core.paths.backups_dir.join(kind);
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

fn canonical_zip_name(kind: &str) -> String {
    format!("{kind}.zip")
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

static SAFE_NAME_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,180}$").unwrap());

/// Equivalent to `_safe_backup_path`: strict filename whitelist + resolved path stays in root.
pub fn safe_backup_path(
    core: &CoreState,
    kind: &str,
    filename: &str,
) -> Result<PathBuf, BackupError> {
    let root = backups_root(core, kind)?;
    safe_backup_path_in(&root, filename)
}

pub fn safe_backup_path_in(root: &Path, filename: &str) -> Result<PathBuf, BackupError> {
    let name = filename.trim();
    if !SAFE_NAME_RE.is_match(name) || !name.ends_with(".zip") {
        return Err(BackupError::Value("无效的备份文件名".to_string()));
    }
    let root_canon = std::fs::canonicalize(root)?;
    let candidate = root_canon.join(name);
    let resolved = match std::fs::canonicalize(&candidate) {
        Ok(p) => p,
        Err(_) => return Err(BackupError::Value("备份文件不存在".to_string())),
    };
    if resolved.parent() != Some(root_canon.as_path()) || !resolved.is_file() {
        return Err(BackupError::Value("备份文件不存在".to_string()));
    }
    Ok(resolved)
}

pub fn list_backups(core: &CoreState, kind: &str) -> Result<Vec<Value>, BackupError> {
    let root = backups_root(core, kind)?;
    let mut entries: Vec<(PathBuf, SystemTime)> = Vec::new();
    for entry in std::fs::read_dir(&root)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with('.') || !fname.ends_with(".zip") {
            continue;
        }
        if let Ok(md) = std::fs::metadata(&path)
            && md.is_file()
        {
            let mtime = md.modified().unwrap_or(UNIX_EPOCH);
            entries.push((path, mtime));
        }
    }
    entries.sort_by_key(|(_, mtime)| std::cmp::Reverse(*mtime));
    let mut items = Vec::new();
    for (p, mtime) in entries {
        let fname = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let dt: DateTime<Utc> = mtime.into();
        items.push(json!({
            "filename": fname,
            "relPath": format!("backups/{kind}/{fname}"),
            "bytes": size,
            "mtime": dt.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        }));
    }
    Ok(items)
}

fn cleanup_other_zips(core: &CoreState, kind: &str, keep: &Path) -> Result<(), BackupError> {
    let root = backups_root(core, kind)?;
    let keep_canon = std::fs::canonicalize(keep).unwrap_or_else(|_| keep.to_path_buf());
    if let Ok(rd) = std::fs::read_dir(&root) {
        for entry in rd.flatten() {
            let p = entry.path();
            let fname = entry.file_name().to_string_lossy().to_string();
            if !fname.ends_with(".zip") {
                continue;
            }
            let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if canon == keep_canon {
                continue;
            }
            let _ = std::fs::remove_file(&p);
        }
    }
    Ok(())
}

pub fn set_progress(
    progress: &DashMap<String, Value>,
    kind: &str,
    action: &str,
    percent: i64,
    message: &str,
) {
    progress.insert(
        kind.to_string(),
        json!({
            "action": action,
            "percent": percent.clamp(0, 100),
            "message": message,
            "running": true,
        }),
    );
}

pub fn clear_progress(progress: &DashMap<String, Value>, kind: &str) {
    progress.remove(kind);
}

pub fn get_progress(progress: &DashMap<String, Value>, kind: &str) -> Value {
    progress
        .get(kind)
        .map(|r| r.value().clone())
        .unwrap_or_else(|| {
            json!({
                "action": null,
                "percent": 0,
                "message": "",
                "running": false,
            })
        })
}

struct OpLockGuard {
    _proc_guard: tokio::sync::OwnedMutexGuard<()>,
    file: Option<File>,
}

impl Drop for OpLockGuard {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            let _ = f.unlock();
        }
    }
}

async fn acquire_op_lock(app: &Arc<SystemState>, kind: &str) -> Result<OpLockGuard, BackupError> {
    let proc_guard = app.backup_op_lock.clone().lock_owned().await;
    let dir = app.core.paths.backups_dir.clone();
    let safe_kind: String = kind
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let file = tokio::task::spawn_blocking(move || -> std::io::Result<File> {
        std::fs::create_dir_all(&dir)?;
        let lock_path = dir.join(format!(".{safe_kind}.oplock"));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(&lock_path)?;
        f.lock_exclusive()?;
        Ok(f)
    })
    .await??;
    Ok(OpLockGuard {
        _proc_guard: proc_guard,
        file: Some(file),
    })
}

async fn list_existing_tables<'e, E>(
    executor: E,
    wanted: &[String],
) -> Result<Vec<String>, BackupError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<String> = sqlx::query_scalar(
        r#"SELECT c.relname::text
           FROM pg_class c
           JOIN pg_namespace n ON n.oid = c.relnamespace
           WHERE n.nspname = 'public'
             AND c.relkind = 'r'
             AND c.relname::text = ANY($1)
           ORDER BY c.relname"#,
    )
    .bind(wanted.to_vec())
    .fetch_all(executor)
    .await?;
    let found: HashSet<&str> = rows.iter().map(String::as_str).collect();
    Ok(wanted
        .iter()
        .filter(|t| found.contains(t.as_str()))
        .cloned()
        .collect())
}

async fn open_backup_pool(dsn: &str, max_conn: u32) -> Result<PgPool, BackupError> {
    use sqlx::postgres::PgConnection;

    let opts = PgConnectOptions::from_str(dsn.trim())
        .map_err(|e| BackupError::Other(redact_dsn(&e.to_string())))?
        .options([("statement_timeout", "0")]);
    // Probe with a single direct connection first so an unreachable DSN fails immediately
    // instead of retrying inside the pool until acquire_timeout (Python psycopg.connect behavior).
    let probe = tokio::time::timeout(Duration::from_secs(15), PgConnection::connect_with(&opts))
        .await
        .map_err(|_| BackupError::Other("连接超时：timeout after 15s".to_string()))?
        .map_err(|e| BackupError::Other(redact_dsn(&e.to_string())))?;
    let _ = probe.close().await;

    let pool = PgPoolOptions::new()
        .max_connections(max_conn.max(1))
        .min_connections(0)
        .acquire_timeout(Duration::from_secs(15))
        .connect_lazy_with(opts);
    Ok(pool)
}

pub async fn export_resource_zip(
    app: &Arc<SystemState>,
    dsn: &str,
    kind: &str,
) -> Result<Value, BackupError> {
    let _lock = acquire_op_lock(app, kind).await?;
    set_progress(&app.progress, kind, "export", 0, "准备导出");
    let res = export_resource_zip_inner(app, dsn, kind).await;
    clear_progress(&app.progress, kind);
    res
}

async fn export_resource_zip_inner(
    app: &Arc<SystemState>,
    dsn: &str,
    kind: &str,
) -> Result<Value, BackupError> {
    let dsn = dsn.trim();
    if dsn.is_empty() {
        return Err(BackupError::Value("DSN 未配置".to_string()));
    }
    let wanted = wanted_tables(kind)?;
    let root = backups_root(&app.core, kind)?;
    let work = root.join(format!(".tmp_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&work)?;
    let data_dir = work.join("data");
    std::fs::create_dir_all(&data_dir)?;
    let zip_name = canonical_zip_name(kind);
    let zip_path = root.join(&zip_name);
    let partial = root.join(format!(".{kind}_{}.partial.zip", Uuid::new_v4().simple()));

    let result = export_to_files(app, dsn, kind, wanted, &data_dir, &zip_path, &partial).await;
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    let _ = std::fs::remove_dir_all(&work);
    result
}

async fn export_to_files(
    app: &Arc<SystemState>,
    dsn: &str,
    kind: &str,
    wanted: &[&str],
    data_dir: &Path,
    zip_path: &Path,
    partial: &Path,
) -> Result<Value, BackupError> {
    let t0 = Instant::now();
    let pool = open_backup_pool(dsn, 4).await?;
    let dbname: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await?;
    let wanted_strings: Vec<String> = wanted.iter().map(|s| s.to_string()).collect();
    let tables = list_existing_tables(&pool, &wanted_strings).await?;
    if tables.is_empty() {
        pool.close().await;
        return Err(BackupError::Value("未找到可导出的资源表".to_string()));
    }
    let n_tables = tables.len();
    set_progress(
        &app.progress,
        kind,
        "export",
        5,
        &format!("准备导出 {n_tables} 张表"),
    );

    let mut table_meta: Vec<(usize, Value)> = Vec::new();
    let mut futs = futures::stream::iter(tables.into_iter().enumerate().map(
        |(idx, table): (usize, String)| {
            let pool = pool.clone();
            let dest = data_dir.join(format!("{table}.bin"));
            async move {
                let t_start = Instant::now();
                let mut conn = pool.acquire().await?;
                sqlx::query("SET statement_timeout = 0")
                    .execute(&mut *conn)
                    .await?;
                let copy_sql = format!(
                    "COPY {} TO STDOUT WITH (FORMAT binary)",
                    quote_ident(&table)
                );
                let mut stream = conn.copy_out_raw(&copy_sql).await?;
                let mut file = tokio::fs::File::create(&dest).await?;
                while let Some(item) = stream.next().await {
                    let chunk = item?;
                    file.write_all(&chunk).await?;
                }
                file.flush().await?;
                drop(file);
                let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                let elapsed_ms = t_start.elapsed().as_millis() as i64;
                Ok::<_, BackupError>((
                    idx,
                    json!({
                        "name": table,
                        "rows": -1,
                        "bytes": size,
                        "elapsedMs": elapsed_ms,
                    }),
                ))
            }
        },
    ))
    .buffer_unordered(3);

    let mut done = 0usize;
    while let Some(res) = futs.next().await {
        let item = res?;
        table_meta.push(item);
        done += 1;
        set_progress(
            &app.progress,
            kind,
            "export",
            5 + (55 * done as i64) / n_tables as i64,
            &format!("导出表 {done}/{n_tables}"),
        );
    }
    drop(futs);
    table_meta.sort_by_key(|(idx, _)| *idx);
    let table_meta_list: Vec<Value> = table_meta.into_iter().map(|(_, v)| v).collect();

    let seq_rows: Vec<String> = sqlx::query_scalar(
        r#"SELECT DISTINCT s.relname::text
           FROM pg_class t
           JOIN pg_namespace n ON n.oid = t.relnamespace
           JOIN pg_depend d ON d.refobjid = t.oid AND d.deptype = 'a'
           JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S'
           WHERE n.nspname = 'public'
             AND t.relkind = 'r'
             AND t.relname::text = ANY($1)
           ORDER BY 1"#,
    )
    .bind(wanted_strings.clone())
    .fetch_all(&pool)
    .await?;
    let mut sequences: Vec<Value> = Vec::new();
    for seq_name in seq_rows {
        let sql = format!(
            "SELECT last_value, is_called FROM {}",
            quote_ident(&seq_name)
        );
        let row = sqlx::query(&sql).fetch_one(&pool).await?;
        let last_val: i64 = row.get(0);
        let is_called: bool = row.get(1);
        sequences.push(json!({
            "name": seq_name,
            "lastValue": last_val,
            "isCalled": is_called,
        }));
    }
    pool.close().await;

    let created_at = now_iso_utc();
    let manifest = json!({
        "kind": kind,
        "version": 1,
        "format": COPY_FORMAT,
        "createdAt": created_at,
        "database": dbname,
        "tables": table_meta_list,
        "sequences": sequences,
    });
    let manifest_bytes = format!(
        "{}\n",
        serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{}".to_string())
    );
    let seq_bytes = if !sequences.is_empty() {
        let seq_str = serde_json::to_string_pretty(&sequences).unwrap_or_else(|_| "[]".to_string());
        Some(format!("{seq_str}\n").into_bytes())
    } else {
        None
    };
    set_progress(&app.progress, kind, "export", 62, "写入 zip");
    let partial_owned = partial.to_path_buf();
    let data_dir_owned = data_dir.to_path_buf();
    let manifest_for_zip = manifest_bytes.into_bytes();
    let names: Vec<String> = table_meta_list
        .iter()
        .map(|m| py_str(m.get("name")))
        .collect();
    let progress_clone = app.progress.clone();
    let kind_owned = kind.to_string();
    let n_names = names.len() as i64;

    tokio::task::spawn_blocking(move || -> Result<(), BackupError> {
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};
        let file = File::create(&partial_owned)?;
        let bw = std::io::BufWriter::new(file);
        let mut zf = ZipWriter::new(bw);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        zf.start_file("manifest.json", opts)?;
        zf.write_all(&manifest_for_zip)?;
        for (i, name) in names.iter().enumerate() {
            let arc = format!("data/{name}.bin");
            zf.start_file(&arc, opts)?;
            let f = File::open(data_dir_owned.join(format!("{name}.bin")))?;
            std::io::copy(&mut std::io::BufReader::new(f), &mut zf)?;
            let i_num = (i + 1) as i64;
            set_progress(
                &progress_clone,
                &kind_owned,
                "export",
                62 + (34 * i_num) / n_names.max(1),
                &format!("写入 zip {i_num}/{n_names}"),
            );
        }
        if let Some(ref sb) = seq_bytes {
            zf.start_file("sequences.json", opts)?;
            zf.write_all(sb)?;
        }
        let mut out = zf.finish()?;
        out.flush()?;
        Ok(())
    })
    .await??;

    set_progress(&app.progress, kind, "export", 98, "整理文件");
    tokio::fs::rename(partial, zip_path).await?;
    cleanup_other_zips(&app.core, kind, zip_path)?;

    let elapsed_ms = t0.elapsed().as_millis() as i64;
    let size = std::fs::metadata(zip_path).map(|m| m.len()).unwrap_or(0);
    let zip_name = canonical_zip_name(kind);
    Ok(json!({
        "filename": zip_path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        "relPath": format!("backups/{kind}/{zip_name}"),
        "bytes": size,
        "elapsedMs": elapsed_ms,
        "tables": table_meta_list,
        "createdAt": created_at,
    }))
}

fn non_object_manifest_err(v: &Value) -> Option<BackupError> {
    if v.is_object() {
        return None;
    }
    let py_ty = match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    };
    Some(BackupError::Other(format!(
        "'{py_ty}' object has no attribute 'get'"
    )))
}

pub fn peek_manifest_kind_from_reader<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
) -> Result<String, BackupError> {
    let mut f = match zip.by_name("manifest.json") {
        Ok(f) => f,
        Err(_) => return Err(BackupError::Value("备份缺少 manifest.json".to_string())),
    };
    let buf = read_entry_limited(&mut f, MAX_MANIFEST_BYTES)?;
    let manifest: Value =
        serde_json::from_slice(&buf).map_err(|e| BackupError::Value(e.to_string()))?;
    if let Some(e) = non_object_manifest_err(&manifest) {
        return Err(e);
    }
    let format = py_str(manifest.get("format"));
    if format != COPY_FORMAT {
        return Err(BackupError::Value("不支持的备份格式".to_string()));
    }
    Ok(py_str(manifest.get("kind").filter(|v| py_truthy(Some(v)))))
}

pub fn peek_manifest_kind(path: &Path) -> Result<String, BackupError> {
    let file = File::open(path)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|_| BackupError::Value("不是有效的 zip 备份".to_string()))?;
    peek_manifest_kind_from_reader(&mut zip)
}

fn py_list_repr(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect();
    format!("[{}]", parts.join(", "))
}

/// Validate manifest kind/format/table whitelist and return `(tables, sequences)` without PG access.
pub fn parse_and_validate_manifest<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    kind: &str,
) -> Result<(Vec<String>, Vec<Value>), BackupError> {
    let mut f = match zip.by_name("manifest.json") {
        Ok(f) => f,
        Err(_) => return Err(BackupError::Value("备份缺少 manifest.json".to_string())),
    };
    let buf = read_entry_limited(&mut f, MAX_MANIFEST_BYTES)?;
    drop(f);
    let manifest: Value =
        serde_json::from_slice(&buf).map_err(|e| BackupError::Value(e.to_string()))?;
    if let Some(e) = non_object_manifest_err(&manifest) {
        return Err(e);
    }
    if py_str(manifest.get("kind")) != kind {
        return Err(BackupError::Value("备份类型不匹配".to_string()));
    }
    if py_str(manifest.get("format")) != COPY_FORMAT {
        return Err(BackupError::Value("不支持的备份格式".to_string()));
    }
    let mut tables: Vec<String> = Vec::new();
    if let Some(arr) = manifest.get("tables").and_then(Value::as_array) {
        for t in arr {
            if let Some(name_val) = t.get("name").filter(|v| py_truthy(Some(v))) {
                tables.push(py_str(Some(name_val)));
            }
        }
    }
    if tables.is_empty() {
        return Err(BackupError::Value("备份没有表".to_string()));
    }
    let allowed: HashSet<&str> = wanted_tables(kind)?.iter().copied().collect();
    let bad: Vec<String> = tables
        .iter()
        .filter(|n| !allowed.contains(n.as_str()))
        .cloned()
        .collect();
    if !bad.is_empty() {
        let top: Vec<String> = bad.into_iter().take(3).collect();
        return Err(BackupError::Value(format!(
            "备份含不支持的表: {}",
            py_list_repr(&top)
        )));
    }
    let mut sequences: Vec<Value> = Vec::new();
    if let Ok(mut sf) = zip.by_name("sequences.json") {
        let sbuf = read_entry_limited(&mut sf, MAX_MANIFEST_BYTES)?;
        drop(sf);
        let parsed: Value =
            serde_json::from_slice(&sbuf).map_err(|e| BackupError::Value(e.to_string()))?;
        if let Some(arr) = parsed.as_array() {
            sequences = arr.clone();
        }
    }
    Ok((tables, sequences))
}

pub async fn import_resource_zip(
    app: &Arc<SystemState>,
    dsn: &str,
    filename: &str,
    kind: &str,
) -> Result<Value, BackupError> {
    let dsn_trim = dsn.trim();
    if dsn_trim.is_empty() {
        return Err(BackupError::Value("DSN 未配置".to_string()));
    }
    let zip_path = safe_backup_path(&app.core, kind, filename)?;
    let filename_clean = zip_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| canonical_zip_name(kind));
    let _lock = acquire_op_lock(app, kind).await?;
    set_progress(&app.progress, kind, "import", 0, "准备导入");
    let res = import_zip_path(app, &zip_path, kind, &filename_clean, dsn_trim).await;
    clear_progress(&app.progress, kind);
    res
}

pub async fn import_uploaded_stream<S>(
    app: &Arc<SystemState>,
    kind: &str,
    dsn: &str,
    expected_bytes: Option<u64>,
    chunks: S,
) -> Result<Value, BackupError>
where
    S: futures::Stream<Item = Result<Vec<u8>, BackupError>>,
{
    let dsn_trim = dsn.trim();
    if dsn_trim.is_empty() {
        return Err(BackupError::Value("DSN 未配置".to_string()));
    }
    wanted_tables(kind)?;
    let root = backups_root(&app.core, kind)?;
    let dest = root.join(canonical_zip_name(kind));
    let tmp = root.join(format!(".upload_{}.partial.zip", Uuid::new_v4().simple()));

    let _lock = acquire_op_lock(app, kind).await?;
    set_progress(&app.progress, kind, "import", 0, "接收上传文件");
    let res = async {
        let mut written: u64 = 0;
        let mut out = tokio::fs::File::create(&tmp).await?;
        let mut chunks = std::pin::pin!(chunks);
        while let Some(item) = chunks.next().await {
            let chunk = item?;
            written += chunk.len() as u64;
            if written > MAX_UPLOAD_BYTES {
                return Err(BackupError::Value(format!(
                    "上传文件超过上限 {}MB，已中断",
                    MAX_UPLOAD_BYTES / (1024 * 1024)
                )));
            }
            out.write_all(&chunk).await?;
            if let Some(exp) = expected_bytes.filter(|e| *e > 0) {
                let pct = (10 * written / exp).min(10) as i64;
                set_progress(
                    &app.progress,
                    kind,
                    "import",
                    pct,
                    &format!("接收上传文件 {}%", written * 100 / exp),
                );
            }
        }
        out.flush().await?;
        drop(out);

        set_progress(&app.progress, kind, "import", 10, "校验备份文件");
        let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
        if size < 64 {
            return Err(BackupError::Value("上传文件过小，不是有效备份".to_string()));
        }
        let peeked = peek_manifest_kind(&tmp)?;
        if peeked != kind {
            let shown = if peeked.is_empty() {
                "未知"
            } else {
                peeked.as_str()
            };
            return Err(BackupError::Value(format!(
                "备份类型不匹配：文件是 {shown}，当前是 {kind}"
            )));
        }
        let canon_name = canonical_zip_name(kind);
        let restored = import_zip_path(app, &tmp, kind, &canon_name, dsn_trim).await?;
        tokio::fs::rename(&tmp, &dest).await?;
        cleanup_other_zips(&app.core, kind, &dest)?;
        let mut map = restored.as_object().cloned().unwrap_or_default();
        map.insert("filename".into(), Value::String(canon_name));
        map.insert(
            "relPath".into(),
            Value::String(format!(
                "backups/{kind}/{}",
                dest.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default()
            )),
        );
        map.insert(
            "bytes".into(),
            json!(std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0)),
        );
        Ok(Value::Object(map))
    }
    .await;
    clear_progress(&app.progress, kind);
    if tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

async fn import_zip_path(
    app: &Arc<SystemState>,
    zip_path: &Path,
    kind: &str,
    filename: &str,
    dsn: &str,
) -> Result<Value, BackupError> {
    let t0 = Instant::now();
    let zip_path_owned = zip_path.to_path_buf();
    let progress_clone = app.progress.clone();
    let kind_owned = kind.to_string();
    let root = backups_root(&app.core, kind)?;
    let work = root.join(format!(".restore_{}", Uuid::new_v4().simple()));
    let work_in_task = work.clone();

    let prep_result = tokio::task::spawn_blocking(
        move || -> Result<(PathBuf, Vec<String>, Vec<Value>), BackupError> {
            std::fs::create_dir_all(&work_in_task)?;
            let data_dir = work_in_task.join("data");
            std::fs::create_dir_all(&data_dir)?;
            let file = File::open(&zip_path_owned)?;
            let mut zip = match zip::ZipArchive::new(file) {
                Ok(z) => z,
                Err(_) => return Err(BackupError::Value("不是有效的 zip 备份".to_string())),
            };
            let (tables, sequences) = parse_and_validate_manifest(&mut zip, &kind_owned)?;
            set_progress(&progress_clone, &kind_owned, "import", 10, "解压备份文件");
            let n_tables = tables.len() as i64;
            let mut total_unpacked: u64 = 0;
            for (i, name) in tables.iter().enumerate() {
                let arc = format!("data/{name}.bin");
                let entry = zip.by_name(&arc);
                let mut src = match entry {
                    Ok(s) => s,
                    Err(_) => return Err(BackupError::Value(format!("备份缺少 {arc}"))),
                };
                let target = data_dir.join(format!("{name}.bin"));
                let mut dst = File::create(&target)?;
                let mut written: u64 = 0;
                let mut chunk = [0u8; 1024 * 1024];
                loop {
                    let n = src
                        .read(&mut chunk)
                        .map_err(|e| BackupError::Value(e.to_string()))?;
                    if n == 0 {
                        break;
                    }
                    written += n as u64;
                    total_unpacked += n as u64;
                    if written > MAX_RESTORE_ENTRY_BYTES || total_unpacked > MAX_RESTORE_TOTAL_BYTES
                    {
                        return Err(BackupError::Value("备份解压内容超过大小上限".to_string()));
                    }
                    dst.write_all(&chunk[..n])?;
                }
                dst.flush()?;
                let i_num = (i + 1) as i64;
                set_progress(
                    &progress_clone,
                    &kind_owned,
                    "import",
                    10 + (10 * i_num) / n_tables.max(1),
                    &format!("解压 {i_num}/{n_tables}"),
                );
            }
            Ok((data_dir, tables, sequences))
        },
    )
    .await?;

    let (data_dir, tables, sequences) = match prep_result {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&work);
            return Err(e);
        }
    };
    let payload = ImportPayload {
        data_dir,
        tables,
        sequences,
        t0,
    };
    let result = import_into_pg(app, kind, filename, dsn, payload).await;
    let _ = std::fs::remove_dir_all(&work);
    result
}

struct ImportPayload {
    data_dir: PathBuf,
    tables: Vec<String>,
    sequences: Vec<Value>,
    t0: Instant,
}

async fn import_into_pg(
    app: &Arc<SystemState>,
    kind: &str,
    filename: &str,
    dsn: &str,
    payload: ImportPayload,
) -> Result<Value, BackupError> {
    let ImportPayload {
        data_dir,
        tables,
        sequences,
        t0,
    } = payload;
    set_progress(&app.progress, kind, "import", 22, "连接目标库");
    let pool = open_backup_pool(dsn, 2).await?;
    let mut pg_conn = pool.acquire().await?;
    sqlx::query("SET statement_timeout = 0")
        .execute(&mut *pg_conn)
        .await?;
    let mut replica = false;
    match sqlx::query("SET session_replication_role = replica")
        .execute(&mut *pg_conn)
        .await
    {
        Ok(_) => replica = true,
        Err(e) => {
            tracing::warn!(error = %e, "session_replication_role unavailable; normal import fallback");
            let _ = sqlx::query("ROLLBACK").execute(&mut *pg_conn).await;
        }
    }

    let existing = list_existing_tables(&mut *pg_conn, &tables).await?;
    let existing_set: HashSet<&str> = existing.iter().map(String::as_str).collect();
    let missing: Vec<String> = tables
        .iter()
        .filter(|t| !existing_set.contains(t.as_str()))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(BackupError::Value(format!(
            "目标库缺少表：{}",
            missing.join(", ")
        )));
    }

    let mut tx = pg_conn.begin().await?;
    if !existing.is_empty() {
        let quoted: Vec<String> = existing.iter().map(|t| quote_ident(t)).collect();
        let sql = format!("TRUNCATE {} RESTART IDENTITY CASCADE", quoted.join(", "));
        sqlx::query(&sql).execute(&mut *tx).await?;
    }
    set_progress(&app.progress, kind, "import", 28, "清空目标表");
    let n_tables = tables.len() as i64;
    let mut restored: Vec<Value> = Vec::new();
    for (i, name) in tables.iter().enumerate() {
        let path = data_dir.join(format!("{name}.bin"));
        let mut file = tokio::fs::File::open(&path).await?;
        let copy_sql = format!("COPY {} FROM STDIN WITH (FORMAT binary)", quote_ident(name));
        {
            let mut copy = tx.copy_in_raw(&copy_sql).await?;
            let mut buf = vec![0u8; 1024 * 1024];
            loop {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                copy.send(&buf[..n]).await?;
            }
            copy.finish().await?;
        }
        let cnt_sql = format!("SELECT count(*)::bigint FROM {}", quote_ident(name));
        let cnt: i64 = sqlx::query_scalar(&cnt_sql).fetch_one(&mut *tx).await?;
        restored.push(json!({ "name": name, "rows": cnt }));
        let i_num = (i + 1) as i64;
        set_progress(
            &app.progress,
            kind,
            "import",
            28 + (70 * i_num) / n_tables.max(1),
            &format!("导入表 {i_num}/{n_tables}"),
        );
    }

    set_progress(&app.progress, kind, "import", 99, "恢复序列");
    for seq in &sequences {
        let sname = py_str(seq.get("name").filter(|v| py_truthy(Some(v))));
        if sname.is_empty() {
            continue;
        }
        let exists = sqlx::query(
            "SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind = 'S' AND c.relname = $1",
        )
        .bind(&sname)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            continue;
        }
        let last = match seq.get("lastValue").filter(|v| py_truthy(Some(v))) {
            Some(v) => parse_i64(v).unwrap_or(1),
            None => 1,
        };
        let is_called = seq.get("isCalled").map(parse_python_bool).unwrap_or(true);
        sqlx::query("SELECT setval($1::regclass, $2, $3)")
            .bind(&sname)
            .bind(last)
            .bind(is_called)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    if replica {
        let _ = sqlx::query("SET session_replication_role = DEFAULT")
            .execute(&mut *pg_conn)
            .await;
    }
    drop(pg_conn);
    pool.close().await;

    let elapsed_ms = t0.elapsed().as_millis() as i64;
    Ok(json!({
        "filename": filename,
        "elapsedMs": elapsed_ms,
        "tables": restored,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    use rexhub_core::AppPaths;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    fn build_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        let out = w.finish().unwrap();
        out.into_inner()
    }

    fn manifest_bytes(kind: &str, format: &str, tables: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "kind": kind,
            "version": 1,
            "format": format,
            "createdAt": "2025-01-01T00:00:00Z",
            "database": "demo",
            "tables": tables,
            "sequences": [],
        }))
        .unwrap()
    }

    #[test]
    fn in_memory_zip_manifest_validation_and_table_whitelist() {
        let m = manifest_bytes(
            KIND_RESOURCE,
            COPY_FORMAT,
            json!([{"name": "article", "rows": -1}]),
        );
        let zip_bytes = build_zip(&[
            ("manifest.json", m.clone()),
            ("data/article.bin", vec![80, 71, 0, 0]),
        ]);
        let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes.clone())).unwrap();
        assert_eq!(
            peek_manifest_kind_from_reader(&mut archive).unwrap(),
            KIND_RESOURCE
        );
        let (tables, seqs) = parse_and_validate_manifest(&mut archive, KIND_RESOURCE).unwrap();
        assert_eq!(tables, vec!["article".to_string()]);
        assert!(seqs.is_empty());

        // Wrong kind in parse_and_validate_manifest.
        let wrong_kind = parse_and_validate_manifest(&mut archive, KIND_BITMAGNET).unwrap_err();
        assert!(matches!(wrong_kind, BackupError::Value(ref s) if s == "备份类型不匹配"));

        // Bad table name is rejected before any PG work.
        let bad_table_m = manifest_bytes(
            KIND_RESOURCE,
            COPY_FORMAT,
            json!([{"name": "../evil"}, {"name": "evil_table"}]),
        );
        let bad_zip = build_zip(&[("manifest.json", bad_table_m)]);
        let mut bad_archive = zip::ZipArchive::new(Cursor::new(bad_zip)).unwrap();
        let err = parse_and_validate_manifest(&mut bad_archive, KIND_RESOURCE).unwrap_err();
        assert!(
            matches!(err, BackupError::Value(ref s) if s == "备份含不支持的表: ['../evil', 'evil_table']")
        );

        // Empty table list / missing manifest / wrong format / bad zip.
        let empty_t = build_zip(&[(
            "manifest.json",
            manifest_bytes(KIND_RESOURCE, COPY_FORMAT, json!([])),
        )]);
        let mut a3 = zip::ZipArchive::new(Cursor::new(empty_t)).unwrap();
        assert!(
            matches!(parse_and_validate_manifest(&mut a3, KIND_RESOURCE).unwrap_err(), BackupError::Value(ref s) if s == "备份没有表")
        );

        let no_m = build_zip(&[("data/article.bin", vec![1, 2])]);
        let mut a4 = zip::ZipArchive::new(Cursor::new(no_m)).unwrap();
        assert!(
            matches!(peek_manifest_kind_from_reader(&mut a4).unwrap_err(), BackupError::Value(ref s) if s == "备份缺少 manifest.json")
        );

        let bad_fmt = build_zip(&[(
            "manifest.json",
            manifest_bytes(KIND_RESOURCE, "jsonl-v1", json!([{"name":"article"}])),
        )]);
        let mut a5 = zip::ZipArchive::new(Cursor::new(bad_fmt)).unwrap();
        assert!(
            matches!(peek_manifest_kind_from_reader(&mut a5).unwrap_err(), BackupError::Value(ref s) if s == "不支持的备份格式")
        );

        assert!(matches!(
            parse_and_validate_manifest(&mut archive, "unknown-kind"),
            Err(BackupError::Value(_))
        ));
        let unknown = wanted_tables("nope").unwrap_err();
        assert!(matches!(unknown, BackupError::Value(ref s) if s == "未知备份类型：nope"));
    }

    #[test]
    fn safe_backup_path_rejects_traversal_symlinks_and_bad_names() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("backups").join("resource-db");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("good.zip"), b"good").unwrap();
        std::fs::write(dir.path().join("outside.zip"), b"outside").unwrap();

        assert!(safe_backup_path_in(&root, "good.zip").is_ok());
        assert!(safe_backup_path_in(&root, " good.zip ").is_ok());
        for bad in [
            "../outside.zip",
            "../evil.zip",
            "./good.zip",
            "sub/good.zip",
            ".hidden.zip",
            "good.ZIP",
            "evil.zip\n",
            &format!("{}.zip", "a".repeat(180)),
        ] {
            assert!(
                safe_backup_path_in(&root, bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert!(safe_backup_path_in(&root, "missing.zip").is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(dir.path().join("outside.zip"), root.join("link.zip")).unwrap();
            // Symlink resolving outside root must be rejected.
            assert!(safe_backup_path_in(&root, "link.zip").is_err());
        }
    }

    #[tokio::test]
    async fn list_backups_sorts_mtime_desc_and_skips_hidden() {
        let dir = TempDir::new().unwrap();
        let core = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
            .await
            .unwrap();
        let root = backups_root(&core, KIND_RESOURCE).unwrap();
        let p1 = root.join("old.zip");
        let p2 = root.join("new.zip");
        std::fs::write(&p1, b"old-data").unwrap();
        std::fs::write(&p2, b"new-data-2").unwrap();
        std::fs::write(root.join(".hidden.zip"), b"hidden").unwrap();
        std::fs::write(root.join("notes.txt"), b"txt").unwrap();
        let f1 = OpenOptions::new().write(true).open(&p1).unwrap();
        f1.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        drop(f1);
        let f2 = OpenOptions::new().write(true).open(&p2).unwrap();
        f2.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_100))
            .unwrap();
        drop(f2);

        let items = list_backups(&core, KIND_RESOURCE).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["filename"], "new.zip");
        assert_eq!(items[1]["filename"], "old.zip");
        assert_eq!(items[0]["relPath"], "backups/resource-db/new.zip");
        assert_eq!(items[0]["mtime"], "2023-11-14T22:15:00Z");
        assert_eq!(items[0]["bytes"], 10);
    }

    fn byte_chunks(bytes: Vec<u8>) -> impl futures::Stream<Item = Result<Vec<u8>, BackupError>> {
        let chunks: Vec<Vec<u8>> = bytes.chunks(97).map(|c| c.to_vec()).collect();
        futures::stream::iter(chunks.into_iter().map(Ok))
    }

    #[tokio::test]
    async fn upload_import_failures_preserve_existing_zip_and_cleanup_temp() {
        let dir = TempDir::new().unwrap();
        let core = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
            .await
            .unwrap();
        let app = SystemState::new(core);
        let root = backups_root(&app.core, KIND_RESOURCE).unwrap();
        let dest = root.join("resource-db.zip");
        std::fs::write(&dest, b"OLD_BACKUP").unwrap();
        std::fs::write(root.join("other.zip"), b"OTHER").unwrap();

        let dsn = "postgresql://u:p@127.0.0.1:1/db";
        let mut cases: Vec<(Vec<u8>, String)> = Vec::new();
        cases.push((b"tiny".to_vec(), "上传文件过小，不是有效备份".to_string()));
        cases.push((vec![b'x'; 300], "不是有效的 zip 备份".to_string()));
        cases.push((
            build_zip(&[(
                "manifest.json",
                manifest_bytes(KIND_BITMAGNET, COPY_FORMAT, json!([{"name":"torrents"}])),
            )]),
            "备份类型不匹配：文件是 bitmagnet-db，当前是 resource-db".to_string(),
        ));
        cases.push((
            build_zip(&[("data/article.bin", vec![1, 2, 3])]),
            "备份缺少 manifest.json".to_string(),
        ));
        cases.push((
            build_zip(&[(
                "manifest.json",
                manifest_bytes(KIND_RESOURCE, COPY_FORMAT, json!([{"name":"article"}])),
            )]),
            "备份缺少 data/article.bin".to_string(),
        ));

        for (bytes, expected_msg) in cases {
            let err = import_uploaded_stream(&app, KIND_RESOURCE, dsn, None, byte_chunks(bytes))
                .await
                .unwrap_err();
            assert!(
                matches!(err, BackupError::Value(ref m) if m == &expected_msg),
                "unexpected error: {err:?}"
            );
            assert_eq!(std::fs::read(&dest).unwrap(), b"OLD_BACKUP");
            assert_eq!(get_progress(&app.progress, KIND_RESOURCE)["running"], false);
        }

        // Valid structure but PG at 127.0.0.1:1 refuses -> fails cleanly after extraction,
        // ignores zip-slip entries, leaves old canonical zip intact, cleans work dirs.
        let slip_zip = build_zip(&[
            (
                "manifest.json",
                manifest_bytes(KIND_RESOURCE, COPY_FORMAT, json!([{"name":"article"}])),
            ),
            ("data/article.bin", vec![80, 71, 67, 79, 80, 89]),
            ("../../escape.bin", b"evil".to_vec()),
        ]);
        let err = import_uploaded_stream(
            &app,
            KIND_RESOURCE,
            dsn,
            Some(slip_zip.len() as u64),
            byte_chunks(slip_zip),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BackupError::Other(_)));
        assert_eq!(std::fs::read(&dest).unwrap(), b"OLD_BACKUP");
        assert!(root.join("other.zip").exists());
        assert!(!dir.path().join("escape.bin").exists());
        assert_eq!(get_progress(&app.progress, KIND_RESOURCE)["running"], false);

        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with(".upload_"),
                "leftover upload file: {name}"
            );
            assert!(
                !name.starts_with(".restore_"),
                "leftover restore dir: {name}"
            );
        }
    }
}
