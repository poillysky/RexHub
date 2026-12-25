use std::time::Duration;

use anyhow::Context;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

use crate::paths::AppPaths;

pub const SQLITE_MAX_CONNECTIONS: u32 = 8;

pub async fn init_sqlite(paths: &AppPaths) -> anyhow::Result<SqlitePool> {
    if let Some(parent) = paths.meta_db.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create sqlite dir {:?}", parent))?;
    }
    let existed_before = tokio::fs::try_exists(&paths.meta_db).await.unwrap_or(false);

    let opts = SqliteConnectOptions::new()
        .filename(&paths.meta_db)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(30_000));

    let pool = SqlitePoolOptions::new()
        .max_connections(SQLITE_MAX_CONNECTIONS)
        .connect_with(opts)
        .await
        .context("open sqlite meta db")?;

    if !existed_before {
        set_private_permissions(&paths.meta_db);
    }

    create_schema(&pool).await?;
    Ok(pool)
}

#[cfg(unix)]
pub fn set_private_permissions(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!(path = %path.display(), error = %e, "set 0600 permissions failed");
    }
}

#[cfg(not(unix))]
pub fn set_private_permissions(_path: &std::path::Path) {}

async fn table_columns(pool: &SqlitePool, table: &str) -> anyhow::Result<Vec<String>> {
    // table name is only called with internal literals.
    let rows = sqlx::query(&format!("PRAGMA table_info({table})"))
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(|r| r.get::<String, _>("name")).collect())
}

async fn ensure_column(
    pool: &SqlitePool,
    table: &str,
    column: &str,
    decl: &str,
) -> anyhow::Result<()> {
    let cols = table_columns(pool, table).await?;
    if !cols.iter().any(|c| c == column) {
        sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))
            .execute(pool)
            .await?;
    }
    Ok(())
}

pub async fn create_schema(pool: &SqlitePool) -> anyhow::Result<()> {
    let statements = [
        r#"CREATE TABLE IF NOT EXISTS app_settings (
              key TEXT PRIMARY KEY,
              value_json TEXT NOT NULL,
              updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )"#,
        r#"CREATE TABLE IF NOT EXISTS users (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              username TEXT NOT NULL,
              password_hash TEXT NOT NULL,
              is_admin INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )"#,
    ];
    for stmt in statements {
        sqlx::query(stmt).execute(pool).await?;
    }
    ensure_column(pool, "users", "is_admin", "INTEGER NOT NULL DEFAULT 0").await?;

    let rest = [
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_username_lower ON users (LOWER(username))",
        r#"CREATE TABLE IF NOT EXISTS sessions (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
              token_hash TEXT NOT NULL UNIQUE,
              expires_at TEXT NOT NULL,
              created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
              revoked_at TEXT
            )"#,
        "CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id)",
        r#"CREATE TABLE IF NOT EXISTS api_tokens (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
              name TEXT NOT NULL,
              token_hash TEXT NOT NULL UNIQUE,
              token_prefix TEXT NOT NULL,
              scope TEXT NOT NULL DEFAULT 'read',
              expires_at TEXT NOT NULL DEFAULT (datetime('now', '+90 days')),
              created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
              last_used_at TEXT
            )"#,
        "CREATE INDEX IF NOT EXISTS idx_api_tokens_user ON api_tokens(user_id)",
        r#"CREATE TABLE IF NOT EXISTS torrent_file_cache (
              info_hash TEXT PRIMARY KEY,
              files_json TEXT NOT NULL,
              updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )"#,
        r#"CREATE TABLE IF NOT EXISTS rate_limit_hits (
              scope TEXT NOT NULL,
              key TEXT NOT NULL,
              hit_at REAL NOT NULL
            )"#,
        "CREATE INDEX IF NOT EXISTS idx_rate_limit_lookup ON rate_limit_hits(scope, key, hit_at)",
    ];
    for stmt in rest {
        sqlx::query(stmt).execute(pool).await?;
    }
    ensure_column(pool, "api_tokens", "scope", "TEXT NOT NULL DEFAULT 'read'").await?;
    ensure_column(pool, "api_tokens", "expires_at", "TEXT").await?;
    sqlx::query(
        "UPDATE api_tokens SET expires_at = datetime('now', '+90 days') \
         WHERE expires_at IS NULL OR expires_at = ''",
    )
    .execute(pool)
    .await?;
    Ok(())
}
