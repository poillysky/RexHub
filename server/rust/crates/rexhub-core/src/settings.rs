use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::SqlitePool;
use tokio::sync::broadcast;

use crate::error::{ApiError, ApiResult};

pub const SETTING_TTL_SECS: u64 = 3;
pub const SETTING_CACHE_MAX: usize = 128;
pub const RESOURCE_DB_KEY: &str = "resource_db";
pub const BITMAGNET_DB_KEY: &str = "bitmagnet_db";
pub const LIBRARY_KEY: &str = "library";

pub fn now_iso_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

struct CacheEntry {
    stored_at: Instant,
    expires_at: Instant,
    payload: Option<String>,
}

struct SettingsInner {
    pool: SqlitePool,
    cache: Mutex<HashMap<String, CacheEntry>>,
    tx: broadcast::Sender<String>,
    /// 每次失效/写入递增，用于阻止查询期间发生的写入被旧值回填缓存。
    version: AtomicU64,
}

/// Async settings reader/writer for `app_settings` with short TTL raw-JSON cache and
/// broadcast notifications on writes.
#[derive(Clone)]
pub struct SettingsStore {
    inner: Arc<SettingsInner>,
}

impl SettingsStore {
    pub fn new(pool: SqlitePool) -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(SettingsInner {
                pool,
                cache: Mutex::new(HashMap::new()),
                tx,
                version: AtomicU64::new(0),
            }),
        }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.inner.pool
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.inner.tx.subscribe()
    }

    /// Invalidate cache; pass `None` to clear all cached keys.
    pub fn invalidate_cache(&self, key: Option<&str>) {
        self.inner.version.fetch_add(1, Ordering::SeqCst);
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        match key {
            Some(k) => {
                cache.remove(k);
            }
            None => cache.clear(),
        }
    }

    pub async fn get(&self, key: &str) -> ApiResult<Option<Value>> {
        let now = Instant::now();
        let query_started = now;
        let version_before = self.inner.version.load(Ordering::SeqCst);
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get(key) {
                if entry.expires_at > now {
                    return Ok(entry
                        .payload
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok()));
                }
                cache.remove(key);
            }
        }

        let row: Option<String> =
            sqlx::query_scalar("SELECT value_json FROM app_settings WHERE key = ?")
                .bind(key)
                .fetch_optional(&self.inner.pool)
                .await
                .map_err(ApiError::from)?;

        {
            // 查询期间发生过写入/失效：不要把旧值写回缓存（否则会覆盖新值并存活 TTL）。
            if self.inner.version.load(Ordering::SeqCst) != version_before {
                return match row {
                    None => Ok(None),
                    Some(s) => serde_json::from_str::<Value>(&s)
                        .map(Some)
                        .map_err(|e| ApiError::internal(format!("配置 JSON 解析失败: {e}"))),
                };
            }
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            // Do not overwrite a newer value written while we were querying SQLite.
            if let Some(existing) = cache.get(key)
                && existing.stored_at >= query_started
                && existing.expires_at > now
            {
                return Ok(existing
                    .payload
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok()));
            }
            if cache.len() >= SETTING_CACHE_MAX && !cache.contains_key(key) {
                let expired_now = Instant::now();
                cache.retain(|_, v| v.expires_at > expired_now);
            }
            while cache.len() >= SETTING_CACHE_MAX {
                let oldest_key = cache
                    .iter()
                    .min_by_key(|(_, v)| v.stored_at)
                    .map(|(k, _)| k.clone());
                match oldest_key {
                    Some(k) => {
                        cache.remove(&k);
                    }
                    None => break,
                }
            }
            cache.insert(
                key.to_string(),
                CacheEntry {
                    stored_at: Instant::now(),
                    expires_at: Instant::now() + Duration::from_secs(SETTING_TTL_SECS),
                    payload: row.clone(),
                },
            );
        }

        match row {
            None => Ok(None),
            Some(s) => serde_json::from_str::<Value>(&s)
                .map(Some)
                .map_err(|e| ApiError::internal(format!("配置 JSON 解析失败: {e}"))),
        }
    }

    /// Returns the value when it is a JSON object; otherwise returns `{}`.
    pub async fn get_dict(&self, key: &str) -> Value {
        match self.get(key).await {
            Ok(Some(v @ Value::Object(_))) => v,
            _ => json!({}),
        }
    }

    /// Upsert a setting. Returns the stored `value` itself (not the wrapper row).
    pub async fn put(&self, key: &str, value: Value) -> ApiResult<Value> {
        let payload = serde_json::to_string(&value)
            .map_err(|e| ApiError::internal(format!("配置序列化失败: {e}")))?;
        let now = now_iso_utc();
        sqlx::query(
            r#"INSERT INTO app_settings (key, value_json, updated_at)
               VALUES (?, ?, ?)
               ON CONFLICT(key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = excluded.updated_at"#,
        )
        .bind(key)
        .bind(&payload)
        .bind(&now)
        .execute(&self.inner.pool)
        .await
        .map_err(ApiError::from)?;

        self.invalidate_cache(Some(key));
        let _ = self.inner.tx.send(key.to_string());
        Ok(value)
    }

    /// Atomic read-modify-write using `BEGIN IMMEDIATE` on a dedicated connection so
    /// concurrent writers (including other processes) never lose fields.
    /// Non-dict existing values are treated as `{}` before invoking `f`.
    /// Returns the newly stored value.
    pub async fn update<F>(&self, key: &str, f: F) -> ApiResult<Value>
    where
        F: FnOnce(Value) -> Value + Send,
    {
        let mut conn = self.inner.pool.acquire().await.map_err(ApiError::from)?;
        let mut tx = (*conn)
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(ApiError::from)?;

        let raw: Option<String> =
            sqlx::query_scalar("SELECT value_json FROM app_settings WHERE key = ?")
                .bind(key)
                .fetch_optional(&mut *tx)
                .await
                .map_err(ApiError::from)?;

        let base = raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({}));

        let next = f(base);
        let payload = serde_json::to_string(&next)
            .map_err(|e| ApiError::internal(format!("配置序列化失败: {e}")))?;
        let now = now_iso_utc();
        sqlx::query(
            r#"INSERT INTO app_settings (key, value_json, updated_at)
               VALUES (?, ?, ?)
               ON CONFLICT(key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = excluded.updated_at"#,
        )
        .bind(key)
        .bind(&payload)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::from)?;

        tx.commit().await.map_err(ApiError::from)?;
        self.invalidate_cache(Some(key));
        let _ = self.inner.tx.send(key.to_string());
        Ok(next)
    }
}
