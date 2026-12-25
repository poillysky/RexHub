use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dashmap::DashMap;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::error::ApiError;
use crate::settings::{BITMAGNET_DB_KEY, RESOURCE_DB_KEY, SettingsStore};

pub const RESOURCE_MAX_CONNECTIONS: u32 = 14;
pub const RESOURCE_MIN_CONNECTIONS: u32 = 1;
pub const BITMAGNET_MAX_CONNECTIONS: u32 = 8;
pub const BITMAGNET_MIN_CONNECTIONS: u32 = 1;
pub const BITMAGNET_STATEMENT_TIMEOUT_MS: u64 = 20_000;

/// Equivalent to Python `urllib.parse.quote(s, safe="")`.
const PYTHON_QUOTE_SAFE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

fn encode_dsn_part(s: &str) -> String {
    utf8_percent_encode(s, PYTHON_QUOTE_SAFE).to_string()
}

fn str_field<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.trim());
        }
    }
    None
}

/// Pure DSN extraction from a `resource_db` / `bitmagnet_db` settings JSON value.
///
/// - Uses non-empty `dsn` directly (trimmed).
/// - Otherwise if `host` is set, assembles `postgresql://user:password@host:port/database`
///   (also accepts `user`/`dbname`, default port 5432, default database `postgres`,
///   percent-encoding user/password/database with Python `quote(safe="")` semantics,
///   wrapping bare IPv6 hosts in brackets, and appending `sslmode` query param if set).
/// - Returns `None` when neither DSN nor host is available (or `val` is not an object/string).
pub fn dsn_from_config(key: &str, val: &Value) -> Option<String> {
    let _ = key; // key reserved for future per-key schema differences.
    if let Some(s) = val.as_str() {
        let t = s.trim();
        return if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        };
    }
    let obj = val.as_object()?;
    if let Some(dsn) = obj.get("dsn").and_then(Value::as_str) {
        let t = dsn.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let host = str_field(val, &["host"])?;
    let port = obj
        .get("port")
        .and_then(|p| {
            p.as_u64()
                .or_else(|| p.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .filter(|p| *p > 0 && *p <= 65535)
        .unwrap_or(5432);
    let user = str_field(val, &["username", "user"]).unwrap_or("");
    let password = val.get("password").and_then(Value::as_str).unwrap_or("");
    let database = str_field(val, &["database", "dbname"]).unwrap_or("postgres");

    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };

    let auth = if password.is_empty() {
        encode_dsn_part(user)
    } else {
        format!("{}:{}", encode_dsn_part(user), encode_dsn_part(password))
    };
    let mut dsn = format!(
        "postgresql://{auth}@{host_fmt}:{port}/{}",
        encode_dsn_part(database)
    );
    if let Some(sslmode) = str_field(val, &["sslmode"]) {
        dsn.push_str(&format!("?sslmode={}", encode_dsn_part(sslmode)));
    }
    Some(dsn)
}

pub fn enabled_in_config(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    match obj.get("enabled") {
        None | Some(Value::Null) => false,
        Some(v) => crate::serde_util::parse_python_bool(v),
    }
}

/// Close a Postgres pool asynchronously on the current Tokio runtime (never panics).
pub fn sqlx_pool_close_in_background(pool: PgPool) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            pool.close().await;
        });
    }
}

struct NamedPoolEntry {
    dsn: String,
    pool: PgPool,
}

struct PgRegistryInner {
    by_setting: DashMap<String, NamedPoolEntry>,
    by_dsn: DashMap<String, PgPool>,
    /// 每个设置项当前对应的代际；代际只增不减，销毁连接池/换库后立刻推进，
    /// 避免缓存键回落到 0 而复用旧库结果。
    setting_generations: DashMap<String, u64>,
    build_lock: tokio::sync::Mutex<()>,
    generation: AtomicU64,
}

/// Lazily-created Postgres connection pool registry keyed by settings key or raw DSN.
#[derive(Clone)]
pub struct PgRegistry {
    inner: Arc<PgRegistryInner>,
}

impl Default for PgRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PgRegistry {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(PgRegistryInner {
                by_setting: DashMap::new(),
                by_dsn: DashMap::new(),
                setting_generations: DashMap::new(),
                build_lock: tokio::sync::Mutex::new(()),
                generation: AtomicU64::new(1),
            }),
        }
    }

    /// Monotonic generation counter incremented every time any managed pool is
    /// created or replaced due to a DSN change / invalidation. Safe to include in
    /// query cache keys to avoid cross-DSN stale cache pollution.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Relaxed)
    }

    fn next_generation(&self) -> u64 {
        self.inner.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 返回设置项的稳定代际：首次访问即分配，连接池销毁/重建后推进，绝不回落到 0。
    /// 查询缓存在取池前就调用此处，连接池随后复用同一代际，保证首查结果能命中缓存。
    pub fn pool_generation(&self, setting_key: &str) -> u64 {
        if let Some(g) = self.inner.setting_generations.get(setting_key) {
            return *g;
        }
        let g = self.next_generation();
        *self
            .inner
            .setting_generations
            .entry(setting_key.to_string())
            .or_insert(g)
    }

    fn build_pool(
        &self,
        dsn: &str,
        max_connections: u32,
        min_connections: u32,
        statement_timeout_ms: Option<u64>,
        acquire_timeout: Duration,
    ) -> Result<PgPool, ApiError> {
        let mut opts = PgConnectOptions::from_str(dsn).map_err(|e| {
            tracing::warn!(error = %e, "invalid postgres DSN format");
            ApiError::bad_request("数据库连接串格式无效（需为 postgresql:// 地址）")
        })?;
        if let Some(ms) = statement_timeout_ms.filter(|ms| *ms > 0) {
            opts = opts.options([("statement_timeout", format!("{ms}ms"))]);
        }

        Ok(PgPoolOptions::new()
            .max_connections(max_connections.max(1))
            .min_connections(min_connections.min(max_connections))
            .acquire_timeout(acquire_timeout)
            .connect_lazy_with(opts))
    }

    /// Get pool for a settings key (`resource_db` / `bitmagnet_db`).
    /// Returns `Ok(None)` if the setting is not an object, `enabled` is falsy, or no DSN is set.
    pub async fn pool(
        &self,
        store: &SettingsStore,
        setting_key: &str,
    ) -> Result<Option<PgPool>, ApiError> {
        let val = store.get(setting_key).await?;
        let Some(val) = val else {
            return Ok(None);
        };
        if !enabled_in_config(&val) {
            return Ok(None);
        }
        let Some(dsn) = dsn_from_config(setting_key, &val) else {
            return Ok(None);
        };
        let dsn = dsn.trim().to_string();
        if dsn.is_empty() {
            return Ok(None);
        }

        if let Some(existing) = self.inner.by_setting.get(setting_key)
            && existing.dsn == dsn
        {
            return Ok(Some(existing.pool.clone()));
        }

        let _guard = self.inner.build_lock.lock().await;
        // Double-check after acquiring build lock.
        if let Some(existing) = self.inner.by_setting.get(setting_key)
            && existing.dsn == dsn
        {
            return Ok(Some(existing.pool.clone()));
        }

        let (max_c, min_c, stmt_ms, acq_timeout) = match setting_key {
            RESOURCE_DB_KEY => (
                RESOURCE_MAX_CONNECTIONS,
                RESOURCE_MIN_CONNECTIONS,
                None,
                Duration::from_secs(60),
            ),
            BITMAGNET_DB_KEY => (
                BITMAGNET_MAX_CONNECTIONS,
                BITMAGNET_MIN_CONNECTIONS,
                Some(BITMAGNET_STATEMENT_TIMEOUT_MS),
                Duration::from_secs(30),
            ),
            _ => (
                10,
                1,
                Some(BITMAGNET_STATEMENT_TIMEOUT_MS),
                Duration::from_secs(30),
            ),
        };

        let pool = self.build_pool(&dsn, max_c, min_c, stmt_ms, acq_timeout)?;
        // 已有连接池但 DSN 变了（例如配置被外部写入）：推进代际并丢弃旧缓存。
        if self.inner.by_setting.contains_key(setting_key) {
            let g = self.next_generation();
            self.inner
                .setting_generations
                .insert(setting_key.to_string(), g);
        } else {
            let _ = self.pool_generation(setting_key);
        }
        let old = self.inner.by_setting.insert(
            setting_key.to_string(),
            NamedPoolEntry {
                dsn,
                pool: pool.clone(),
            },
        );
        if let Some(old) = old {
            sqlx_pool_close_in_background(old.pool);
        }
        Ok(Some(pool))
    }

    /// Pool keyed by DSN for multi-database search (replaces asyncpg pools in db_source.py).
    /// Cached by normalized DSN; reused until invalidated or DSN string changes.
    pub async fn pool_for_dsn(
        &self,
        dsn: &str,
        max_connections: u32,
        statement_timeout_ms: u64,
    ) -> Result<PgPool, ApiError> {
        let key = dsn.trim().to_string();
        if key.is_empty() {
            return Err(ApiError::bad_request("数据库连接串不能为空"));
        }
        if let Some(existing) = self.inner.by_dsn.get(&key) {
            return Ok(existing.value().clone());
        }

        let _guard = self.inner.build_lock.lock().await;
        if let Some(existing) = self.inner.by_dsn.get(&key) {
            return Ok(existing.value().clone());
        }
        let stmt = if statement_timeout_ms == 0 {
            None
        } else {
            Some(statement_timeout_ms)
        };
        let pool = self.build_pool(
            &key,
            max_connections.max(1),
            0,
            stmt,
            Duration::from_secs(10),
        )?;
        self.next_generation();
        let old = self.inner.by_dsn.insert(key, pool.clone());
        if let Some(old) = old {
            sqlx_pool_close_in_background(old);
        }
        Ok(pool)
    }

    pub fn invalidate_dsn(&self, dsn: &str) {
        let key = dsn.trim();
        if let Some((_, old)) = self.inner.by_dsn.remove(key) {
            sqlx_pool_close_in_background(old);
            self.next_generation();
        }
    }

    pub fn invalidate_setting(&self, setting_key: &str) {
        if let Some((_, old)) = self.inner.by_setting.remove(setting_key) {
            sqlx_pool_close_in_background(old.pool);
        }
        // 无论当前是否已建池都要推进代际：查询缓存在未建池时也会写入，
        // 必须让换库前的缓存键立即失效。
        let g = self.next_generation();
        self.inner
            .setting_generations
            .insert(setting_key.to_string(), g);
    }

    pub async fn close_all(&self) {
        let setting_pools: Vec<PgPool> = {
            let keys: Vec<String> = self
                .inner
                .by_setting
                .iter()
                .map(|r| r.key().clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| self.inner.by_setting.remove(&k).map(|(_, v)| v.pool))
                .collect()
        };
        let dsn_pools: Vec<PgPool> = {
            let keys: Vec<String> = self.inner.by_dsn.iter().map(|r| r.key().clone()).collect();
            keys.into_iter()
                .filter_map(|k| self.inner.by_dsn.remove(&k).map(|(_, v)| v))
                .collect()
        };
        self.inner.setting_generations.clear();
        self.next_generation();
        for p in setting_pools.into_iter().chain(dsn_pools) {
            p.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn setting_generation_is_stable_and_monotonic_across_invalidation() {
        let reg = PgRegistry::new();
        let g1 = reg.pool_generation(RESOURCE_DB_KEY);
        assert!(g1 > 0);
        assert_eq!(reg.pool_generation(RESOURCE_DB_KEY), g1);
        let g_other = reg.pool_generation(BITMAGNET_DB_KEY);
        assert_ne!(g_other, g1);
        assert_eq!(reg.pool_generation(RESOURCE_DB_KEY), g1);

        reg.invalidate_setting(RESOURCE_DB_KEY);
        let g2 = reg.pool_generation(RESOURCE_DB_KEY);
        assert!(g2 > g1);
        assert_eq!(reg.pool_generation(RESOURCE_DB_KEY), g2);
        // 其它设置项代际不受影响。
        assert_eq!(reg.pool_generation(BITMAGNET_DB_KEY), g_other);

        reg.close_all().await;
        let g3 = reg.pool_generation(RESOURCE_DB_KEY);
        assert!(g3 > g2);
        assert_eq!(reg.pool_generation(RESOURCE_DB_KEY), g3);
    }
}
