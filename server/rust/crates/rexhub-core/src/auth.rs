use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, NaiveDateTime, Utc};
use http::HeaderMap;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::SqlitePool;

use crate::error::{ApiError, ApiResult};

pub const SESSION_DAYS: i64 = 30;
pub const COOKIE_NAME: &str = "sns_session";
pub const API_TOKEN_PREFIX: &str = "rxh_";
pub const API_TOKEN_DAYS: i64 = 90;
pub const API_TOKEN_SCOPE_READ: &str = "read";
pub const API_TOKEN_SCOPE_FULL: &str = "full";
pub const BCRYPT_MAX_BYTES: usize = 72;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthUser {
    pub id: i64,
    pub username: String,
    pub is_admin: bool,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Clone)]
pub struct AuthService {
    pool: SqlitePool,
}

impl AuthService {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn hash_token(&self, raw: &str) -> String {
        Self::hash_token_hex(raw)
    }

    pub fn hash_token_hex(token: &str) -> String {
        hex::encode(Sha256::digest(token.as_bytes()))
    }

    /// Equivalent to Python `secrets.token_urlsafe(32)` (32 bytes, URL_SAFE base64 no pad).
    pub fn generate_token() -> String {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        URL_SAFE_NO_PAD.encode(bytes)
    }

    pub fn now_utc_sql() -> String {
        Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
    }

    pub fn add_days_sql(days: i64) -> String {
        (Utc::now() + Duration::days(days))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    pub fn validate_username(username: &str) -> Result<(), String> {
        let u = username.trim();
        if u.len() < 3 || u.len() > 32 || !u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err("用户名须为 3–32 位字母/数字/下划线".to_string());
        }
        Ok(())
    }

    pub fn validate_password(password: &str) -> Result<(), String> {
        let chars = password.chars().count();
        if !(8..=128).contains(&chars) {
            return Err("密码须为 8–128 位".to_string());
        }
        if password.len() > BCRYPT_MAX_BYTES {
            return Err("密码过长：最多 72 字节（中文约 24 个字符）".to_string());
        }
        Ok(())
    }

    /// Hash password using bcrypt ($2b$, cost 12) in a blocking worker thread.
    /// Passwords longer than 72 bytes are rejected, matching `store.validate_password`
    /// and Python `bcrypt>=4.2` `hashpw` ValueError behavior.
    pub async fn hash_password(pw: &str) -> Result<String, String> {
        if pw.len() > BCRYPT_MAX_BYTES {
            return Err("密码过长：最多 72 字节（中文约 24 个字符）".to_string());
        }
        let owned = pw.to_string();
        tokio::task::spawn_blocking(move || bcrypt::hash(owned.as_bytes(), bcrypt::DEFAULT_COST))
            .await
            .map_err(|e| format!("密码哈希任务失败: {e}"))?
            .map_err(|e| format!("密码哈希失败: {e}"))
    }

    /// Verify password in a blocking worker thread. Returns false for malformed hashes
    /// or passwords >72 bytes (matching Python `verify_password` catching ValueError).
    pub async fn verify_password(pw: &str, hashed: &str) -> bool {
        if pw.len() > BCRYPT_MAX_BYTES {
            return false;
        }
        let p = pw.to_string();
        let h = hashed.to_string();
        tokio::task::spawn_blocking(move || bcrypt::verify(p.as_bytes(), &h).unwrap_or(false))
            .await
            .unwrap_or(false)
    }

    pub async fn user_from_token(&self, raw: &str) -> ApiResult<Option<AuthUser>> {
        if raw.is_empty() {
            return Ok(None);
        }
        let token_hash = Self::hash_token_hex(raw);

        let session_row = sqlx::query(
            r#"SELECT u.id, u.username, u.is_admin, u.created_at, s.expires_at, s.revoked_at
               FROM sessions s
               JOIN users u ON u.id = s.user_id
               WHERE s.token_hash = ?"#,
        )
        .bind(&token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(ApiError::from)?;

        if let Some(row) = session_row {
            let revoked_at: Option<String> = row.get("revoked_at");
            let revoked = revoked_at
                .as_deref()
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            let expires_str: String = row.get("expires_at");
            if !revoked && !is_expired_sql(&expires_str) {
                return Ok(Some(user_from_row(&row)));
            }
        }

        if !raw.starts_with(API_TOKEN_PREFIX) {
            return Ok(None);
        }

        let token_row = sqlx::query(
            r#"SELECT u.id, u.username, u.is_admin, u.created_at, t.id AS token_id,
                      t.scope, t.expires_at
               FROM api_tokens t
               JOIN users u ON u.id = t.user_id
               WHERE t.token_hash = ?"#,
        )
        .bind(&token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(ApiError::from)?;

        if let Some(row) = token_row {
            let expires_at: Option<String> = row.get("expires_at");
            if expires_at.as_deref().map(is_expired_sql).unwrap_or(true) {
                return Ok(None);
            }
            let scope: String = row
                .try_get("scope")
                .unwrap_or_else(|_| API_TOKEN_SCOPE_READ.to_string());
            let scope = scope.trim().to_ascii_lowercase();
            let token_id: i64 = row.get("token_id");
            // Refresh usage at minute granularity; failure must not block authentication.
            if let Err(e) = sqlx::query(
                r#"UPDATE api_tokens
                   SET last_used_at = CURRENT_TIMESTAMP
                   WHERE id = ?
                     AND (last_used_at IS NULL OR last_used_at < datetime('now', '-60 seconds'))"#,
            )
            .bind(token_id)
            .execute(&self.pool)
            .await
            {
                tracing::warn!(error = %e, token_id, "update api_tokens.last_used_at failed");
            }
            let is_admin: i64 = row.get("is_admin");
            return Ok(Some(AuthUser {
                id: row.get("id"),
                username: row.get("username"),
                is_admin: is_admin != 0 && scope == API_TOKEN_SCOPE_FULL,
                created_at: row.get("created_at"),
            }));
        }

        Ok(None)
    }

    /// 返回有效 API Key 的 scope；会话 token、无效或已过期 token 返回 None。
    pub async fn api_token_scope(&self, raw: &str) -> ApiResult<Option<String>> {
        if !raw.starts_with(API_TOKEN_PREFIX) {
            return Ok(None);
        }
        let token_hash = Self::hash_token_hex(raw);
        let row = sqlx::query("SELECT scope, expires_at FROM api_tokens WHERE token_hash = ?")
            .bind(&token_hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(ApiError::from)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let expires_at: Option<String> = row.try_get("expires_at").ok().flatten();
        if expires_at.as_deref().map(is_expired_sql).unwrap_or(true) {
            return Ok(None);
        }
        let scope: String = row
            .try_get("scope")
            .unwrap_or_else(|_| API_TOKEN_SCOPE_READ.to_string());
        Ok(Some(scope.trim().to_ascii_lowercase()))
    }

    /// Cookie `sns_session` (non-empty, last occurrence like Starlette cookie dict)
    /// takes priority over `Authorization: Bearer <token>` (case-insensitive scheme).
    pub fn token_from_headers(&self, headers: &HeaderMap) -> String {
        let mut cookie_token = String::new();
        for val in headers.get_all(http::header::COOKIE) {
            if let Ok(s) = val.to_str() {
                for part in s.split(';') {
                    let part = part.trim();
                    if let Some((k, v)) = part.split_once('=')
                        && k.trim() == COOKIE_NAME
                    {
                        let mut v = v.trim();
                        if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
                            v = &v[1..v.len() - 1];
                        }
                        cookie_token = v.to_string();
                    }
                }
            }
        }
        if !cookie_token.is_empty() {
            return cookie_token;
        }

        if let Some(auth) = headers
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            && let Some((scheme, rest)) = auth.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
        {
            return rest.trim().to_string();
        }
        String::new()
    }

    pub async fn require_session(&self, headers: &HeaderMap) -> ApiResult<AuthUser> {
        self.require_session_with(headers, "登录已过期，请重新登录")
            .await
    }

    pub async fn require_session_with(
        &self,
        headers: &HeaderMap,
        detail: &str,
    ) -> ApiResult<AuthUser> {
        let token = self.token_from_headers(headers);
        if let Some(user) = self.user_from_token(&token).await? {
            return Ok(user);
        }
        Err(ApiError::unauthorized(detail))
    }

    pub async fn require_admin(&self, headers: &HeaderMap) -> ApiResult<AuthUser> {
        let user = self.require_session(headers).await?;
        if !user.is_admin {
            return Err(ApiError::forbidden("需要管理员权限"));
        }
        Ok(user)
    }

    /// Create a session row and return the raw opaque token.
    pub async fn create_session(&self, user_id: i64, days: i64) -> ApiResult<String> {
        let raw = Self::generate_token();
        let token_hash = Self::hash_token_hex(&raw);
        let expires = Self::add_days_sql(days);
        sqlx::query("INSERT INTO sessions (user_id, token_hash, expires_at) VALUES (?, ?, ?)")
            .bind(user_id)
            .bind(&token_hash)
            .bind(&expires)
            .execute(&self.pool)
            .await
            .map_err(ApiError::from)?;
        Ok(raw)
    }

    pub async fn revoke_session(&self, raw_token: &str) -> ApiResult<()> {
        if raw_token.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP WHERE token_hash = ? AND revoked_at IS NULL",
        )
        .bind(Self::hash_token_hex(raw_token))
        .execute(&self.pool)
        .await
        .map_err(ApiError::from)?;
        Ok(())
    }

    /// Delete expired sessions (Python `prune_sessions`: `expires_at <= now_utc_sql()`).
    pub async fn prune_sessions(&self) -> ApiResult<u64> {
        let res = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(Self::now_utc_sql())
            .execute(&self.pool)
            .await
            .map_err(ApiError::from)?;
        Ok(res.rows_affected())
    }

    pub async fn user_count(&self) -> ApiResult<i64> {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(ApiError::from)
    }
}

fn is_expired_sql(expires_at: &str) -> bool {
    let s = expires_at.get(..19).unwrap_or(expires_at);
    match NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        Ok(ts) => ts <= Utc::now().naive_utc(),
        Err(_) => true,
    }
}

fn user_from_row(row: &sqlx::sqlite::SqliteRow) -> AuthUser {
    let is_admin_int: i64 = row.get("is_admin");
    AuthUser {
        id: row.get("id"),
        username: row.get("username"),
        is_admin: is_admin_int != 0,
        created_at: row.get("created_at"),
    }
}

// Free-function aliases for convenience in auth routes.
pub async fn hash_password(pw: &str) -> Result<String, String> {
    AuthService::hash_password(pw).await
}

pub async fn verify_password(pw: &str, hashed: &str) -> bool {
    AuthService::verify_password(pw, hashed).await
}

pub fn hash_token_hex(token: &str) -> String {
    AuthService::hash_token_hex(token)
}

pub fn generate_token() -> String {
    AuthService::generate_token()
}
