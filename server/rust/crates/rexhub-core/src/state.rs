use sqlx::SqlitePool;

use crate::auth::AuthService;
use crate::config::seed_settings_from_config;
use crate::db::init_sqlite;
use crate::error::{ApiError, ApiResult};
use crate::http::HttpManager;
use crate::json_store::JsonStore;
use crate::paths::AppPaths;
use crate::pg::PgRegistry;
use crate::rate_limit::RateLimiter;
use crate::settings::{BITMAGNET_DB_KEY, LIBRARY_KEY, RESOURCE_DB_KEY, SettingsStore};

pub const RESOURCE_DB_UNAVAILABLE_DETAIL: &str = "请先在设置中启用并填写资源库 DSN";
pub const BITMAGNET_DB_UNAVAILABLE_DETAIL: &str = "请先在设置中启用并填写 Bitmagnet 库 DSN";

/// Shared infrastructure context. Clone is cheap (Arc / pool handles internally).
#[derive(Clone)]
pub struct CoreState {
    pub paths: AppPaths,
    pub sqlite: SqlitePool,
    pub settings: SettingsStore,
    pub pg: PgRegistry,
    pub http: HttpManager,
    pub json: JsonStore,
    pub rate_limit: RateLimiter,
    pub auth: AuthService,
}

impl CoreState {
    /// Initialize with `AppPaths::from_env()` (SQLite schema, config seed, prune sessions).
    /// Does NOT start Flare monitor, connect to PG, or touch external network.
    pub async fn init() -> anyhow::Result<Self> {
        Self::init_with_paths(AppPaths::from_env()).await
    }

    /// Fully isolated initialization with explicit paths (no environment variable mutation).
    pub async fn init_with_paths(paths: AppPaths) -> anyhow::Result<Self> {
        let pool = init_sqlite(&paths).await?;
        let settings = SettingsStore::new(pool.clone());
        let auth = AuthService::new(pool.clone());

        seed_settings_from_config(&settings, &paths, false).await?;
        auth.prune_sessions().await?;

        Ok(Self {
            paths,
            rate_limit: RateLimiter::new(pool.clone()),
            sqlite: pool.clone(),
            settings,
            pg: PgRegistry::new(),
            http: HttpManager::new(),
            json: JsonStore::new(),
            auth,
        })
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn sqlite(&self) -> &SqlitePool {
        &self.sqlite
    }

    pub fn settings(&self) -> &SettingsStore {
        &self.settings
    }

    pub fn pg(&self) -> &PgRegistry {
        &self.pg
    }

    pub fn http(&self) -> &HttpManager {
        &self.http
    }

    pub fn json(&self) -> &JsonStore {
        &self.json
    }

    pub fn rate_limit(&self) -> &RateLimiter {
        &self.rate_limit
    }

    pub fn auth(&self) -> &AuthService {
        &self.auth
    }

    pub async fn resource_pg(&self) -> ApiResult<sqlx::PgPool> {
        self.pg
            .pool(&self.settings, RESOURCE_DB_KEY)
            .await?
            .ok_or_else(|| ApiError::service_unavailable(RESOURCE_DB_UNAVAILABLE_DETAIL))
    }

    pub async fn bitmagnet_pg(&self) -> ApiResult<sqlx::PgPool> {
        self.pg
            .pool(&self.settings, BITMAGNET_DB_KEY)
            .await?
            .ok_or_else(|| ApiError::service_unavailable(BITMAGNET_DB_UNAVAILABLE_DETAIL))
    }

    pub async fn library_dict(&self) -> serde_json::Value {
        self.settings.get_dict(LIBRARY_KEY).await
    }
}
