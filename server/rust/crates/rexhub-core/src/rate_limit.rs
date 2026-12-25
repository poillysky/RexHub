use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sqlx::Connection;
use sqlx::Row;
use sqlx::SqlitePool;

use crate::error::ApiError;

const SWEEP_EVERY_S: f64 = 300.0;
const STALE_S: f64 = 600.0;

fn monotonic_secs() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn epoch_secs() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1000.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitDecision {
    pub allowed: bool,
    pub retry_after_secs: i64,
}

impl RateLimitDecision {
    pub fn to_api_error(&self) -> ApiError {
        let retry = self.retry_after_secs.max(1);
        ApiError::too_many_requests("操作过于频繁，请稍后再试")
            .with_header("Retry-After", &retry.to_string())
    }
}

struct MemoryInner {
    windows: HashMap<(String, String), VecDeque<f64>>,
    last_sweep: f64,
}

struct RateLimiterInner {
    pool: Option<SqlitePool>,
    memory: Mutex<MemoryInner>,
    last_sqlite_sweep: Mutex<f64>,
}

/// Sliding-window rate limiter backed by SQLite `rate_limit_hits` (shared across processes)
/// with automatic fallback to in-process memory windows when SQLite fails.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<RateLimiterInner>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::memory_only()
    }
}

impl RateLimiter {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            inner: Arc::new(RateLimiterInner {
                pool: Some(pool),
                memory: Mutex::new(MemoryInner {
                    windows: HashMap::new(),
                    // 首次调用即触发清理，避免启动后前 300s 窗口无限增长。
                    last_sweep: -SWEEP_EVERY_S,
                }),
                last_sqlite_sweep: Mutex::new(0.0),
            }),
        }
    }

    pub fn memory_only() -> Self {
        Self {
            inner: Arc::new(RateLimiterInner {
                pool: None,
                memory: Mutex::new(MemoryInner {
                    windows: HashMap::new(),
                    last_sweep: -SWEEP_EVERY_S,
                }),
                last_sqlite_sweep: Mutex::new(0.0),
            }),
        }
    }

    pub fn reset(&self) {
        if let Ok(mut m) = self.inner.memory.lock() {
            m.windows.clear();
            m.last_sweep = 0.0;
        }
        if let Ok(mut s) = self.inner.last_sqlite_sweep.lock() {
            *s = 0.0;
        }
    }

    pub async fn hit(
        &self,
        scope: &str,
        key: &str,
        limit: i64,
        window_secs: i64,
    ) -> RateLimitDecision {
        if let Some(pool) = &self.inner.pool {
            match self.hit_sqlite(pool, scope, key, limit, window_secs).await {
                Ok(d) => return d,
                Err(e) => {
                    tracing::warn!(error = %e, scope, "rate limit sqlite failed, fallback to memory");
                }
            }
        }
        self.hit_memory(scope, key, limit, window_secs)
    }

    /// Read-only check: does not record a new hit.
    pub async fn check(
        &self,
        scope: &str,
        key: &str,
        limit: i64,
        window_secs: i64,
    ) -> RateLimitDecision {
        if let Some(pool) = &self.inner.pool {
            match self
                .check_sqlite(pool, scope, key, limit, window_secs)
                .await
            {
                Ok(d) => return d,
                Err(e) => {
                    tracing::warn!(error = %e, scope, "rate limit check sqlite failed, fallback to memory");
                }
            }
        }
        self.check_memory(scope, key, limit, window_secs)
    }

    async fn hit_sqlite(
        &self,
        pool: &SqlitePool,
        scope: &str,
        key: &str,
        limit: i64,
        window_secs: i64,
    ) -> Result<RateLimitDecision, sqlx::Error> {
        let now = epoch_secs();
        let cutoff = now - window_secs as f64;
        let mut conn = pool.acquire().await?;
        let mut tx = (*conn).begin_with("BEGIN IMMEDIATE").await?;

        sqlx::query("DELETE FROM rate_limit_hits WHERE scope = ? AND key = ? AND hit_at <= ?")
            .bind(scope)
            .bind(key)
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;

        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM rate_limit_hits WHERE scope = ? AND key = ?")
                .bind(scope)
                .bind(key)
                .fetch_one(&mut *tx)
                .await?;

        if count >= limit {
            let oldest: Option<f64> = sqlx::query_scalar(
                "SELECT MIN(hit_at) FROM rate_limit_hits WHERE scope = ? AND key = ?",
            )
            .bind(scope)
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            let retry = oldest
                .map(|o| ((o + window_secs as f64 - now).ceil() as i64).max(1))
                .unwrap_or_else(|| window_secs.max(1));
            return Ok(RateLimitDecision {
                allowed: false,
                retry_after_secs: retry,
            });
        }

        sqlx::query("INSERT INTO rate_limit_hits (scope, key, hit_at) VALUES (?, ?, ?)")
            .bind(scope)
            .bind(key)
            .bind(now)
            .execute(&mut *tx)
            .await?;

        let do_sweep = {
            let mut last = self
                .inner
                .last_sqlite_sweep
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if now - *last >= SWEEP_EVERY_S {
                *last = now;
                true
            } else {
                false
            }
        };
        if do_sweep {
            sqlx::query("DELETE FROM rate_limit_hits WHERE hit_at <= ?")
                .bind(now - STALE_S)
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;
        Ok(RateLimitDecision {
            allowed: true,
            retry_after_secs: 0,
        })
    }

    async fn check_sqlite(
        &self,
        pool: &SqlitePool,
        scope: &str,
        key: &str,
        limit: i64,
        window_secs: i64,
    ) -> Result<RateLimitDecision, sqlx::Error> {
        let now = epoch_secs();
        let cutoff = now - window_secs as f64;
        let row = sqlx::query(
            "SELECT COUNT(*) AS c, MIN(hit_at) AS oldest FROM rate_limit_hits WHERE scope = ? AND key = ? AND hit_at > ?",
        )
        .bind(scope)
        .bind(key)
        .bind(cutoff)
        .fetch_one(pool)
        .await?;
        let count: i64 = row.get("c");
        let oldest: Option<f64> = row.get("oldest");
        if count >= limit {
            let retry = oldest
                .map(|o| ((o + window_secs as f64 - now).ceil() as i64).max(1))
                .unwrap_or_else(|| window_secs.max(1));
            Ok(RateLimitDecision {
                allowed: false,
                retry_after_secs: retry,
            })
        } else {
            Ok(RateLimitDecision {
                allowed: true,
                retry_after_secs: 0,
            })
        }
    }

    fn hit_memory(
        &self,
        scope: &str,
        key: &str,
        limit: i64,
        window_secs: i64,
    ) -> RateLimitDecision {
        let now = monotonic_secs();
        let window_s = window_secs.max(0) as f64;
        let mut m = self.inner.memory.lock().unwrap_or_else(|e| e.into_inner());
        if now - m.last_sweep >= SWEEP_EVERY_S {
            m.last_sweep = now;
            m.windows
                .retain(|_, q| !q.is_empty() && now - *q.back().unwrap_or(&0.0) <= STALE_S);
        }
        let bucket = m
            .windows
            .entry((scope.to_string(), key.to_string()))
            .or_default();
        while bucket
            .front()
            .map(|t| now - *t >= window_s)
            .unwrap_or(false)
        {
            bucket.pop_front();
        }
        if bucket.len() as i64 >= limit {
            let retry = bucket
                .front()
                .map(|t| ((t + window_s - now).ceil() as i64).max(1))
                .unwrap_or_else(|| window_secs.max(1));
            return RateLimitDecision {
                allowed: false,
                retry_after_secs: retry,
            };
        }
        bucket.push_back(now);
        RateLimitDecision {
            allowed: true,
            retry_after_secs: 0,
        }
    }

    fn check_memory(
        &self,
        scope: &str,
        key: &str,
        limit: i64,
        window_secs: i64,
    ) -> RateLimitDecision {
        let now = monotonic_secs();
        let window_s = window_secs.max(0) as f64;
        let m = self.inner.memory.lock().unwrap_or_else(|e| e.into_inner());
        let mut live: Vec<f64> = Vec::new();
        if let Some(bucket) = m.windows.get(&(scope.to_string(), key.to_string())) {
            for t in bucket.iter().rev() {
                if now - *t < window_s {
                    live.push(*t);
                } else {
                    break;
                }
            }
        }
        if (live.len() as i64) >= limit {
            let oldest = live.last().copied();
            let retry = oldest
                .map(|t| ((t + window_s - now).ceil() as i64).max(1))
                .unwrap_or_else(|| window_secs.max(1));
            RateLimitDecision {
                allowed: false,
                retry_after_secs: retry,
            }
        } else {
            RateLimitDecision {
                allowed: true,
                retry_after_secs: 0,
            }
        }
    }
}
