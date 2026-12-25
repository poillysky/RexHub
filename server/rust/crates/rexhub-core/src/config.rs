use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::{Map, Value, json};
use sqlx::SqlitePool;

use crate::error::ApiResult;
use crate::paths::AppPaths;
use crate::settings::SettingsStore;

pub const SETTINGS_SEED_META_KEY: &str = "bootstrap_settings";

/// Recursive dict merge; overlay replaces base for non-dict values (arrays replaced).
pub fn deep_merge(base: &Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                let merged = match out.get(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => overlay.clone(),
    }
}

pub fn config_paths(paths: &AppPaths) -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("SNS_CONFIG")
        && !raw.trim().is_empty()
    {
        return vec![PathBuf::from(raw.trim())];
    }
    let mut out = vec![paths.config_path()];
    let local = paths.local_config_path();
    if local.is_file() {
        out.push(local);
    }
    out
}

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    if !path.is_file() {
        return None;
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "skip unreadable config file");
            return None;
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Some(map),
        Ok(_) => {
            tracing::warn!(path = %path.display(), "skip non-object config file");
            None
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "skip invalid JSON config file");
            None
        }
    }
}

/// Load config from paths (respects `SNS_CONFIG` if set). Unreadable files are skipped.
pub fn load_config(paths: &AppPaths) -> Value {
    let list = config_paths(paths);
    load_config_from_paths(&list)
}

pub fn load_config_from_paths(paths: &[PathBuf]) -> Value {
    let mut cfg = Value::Object(Map::new());
    for p in paths {
        if let Some(map) = read_json_object(p) {
            cfg = deep_merge(&cfg, &Value::Object(map));
        }
    }
    cfg
}

/// Insert-only seed of a config `settings` map into `app_settings`.
/// Returns `(seeded_keys, skipped_keys)`. Null values and blank keys are ignored.
pub async fn seed_settings_map(
    pool: &SqlitePool,
    settings: &Map<String, Value>,
    force: bool,
) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let now = crate::settings::now_iso_utc();
    let mut seeded = Vec::new();
    let mut skipped = Vec::new();
    for (key, value) in settings {
        let k = key.trim();
        if k.is_empty() || value.is_null() {
            continue;
        }
        if !force {
            let existing: Option<String> =
                sqlx::query_scalar("SELECT value_json FROM app_settings WHERE key = ?")
                    .bind(k)
                    .fetch_optional(pool)
                    .await?;
            if existing.is_some() {
                skipped.push(k.to_string());
                continue;
            }
        }
        let payload = serde_json::to_string(value)?;
        sqlx::query(
            r#"INSERT INTO app_settings (key, value_json, updated_at)
               VALUES (?, ?, ?)
               ON CONFLICT(key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = excluded.updated_at"#,
        )
        .bind(k)
        .bind(&payload)
        .bind(&now)
        .execute(pool)
        .await?;
        seeded.push(k.to_string());
    }
    Ok((seeded, skipped))
}

/// Detailed seed matching Python `bootstrap.seed_settings_from_config` (returns meta dict and
/// also persists it under `bootstrap_settings`).
pub async fn seed_settings_detailed(
    store: &SettingsStore,
    paths: &AppPaths,
    force: Option<bool>,
) -> anyhow::Result<Value> {
    let cfg = load_config(paths);
    let force_flag = force.unwrap_or_else(|| {
        cfg.get("seed_settings_on_boot")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    let sources: Vec<Value> = config_paths(paths)
        .iter()
        .map(|p| Value::String(p.display().to_string()))
        .collect();

    let Some(raw_settings) = cfg.get("settings").and_then(Value::as_object) else {
        return Ok(json!({
            "seeded": [],
            "skipped": [],
            "forced": force_flag,
            "source": sources,
        }));
    };
    if raw_settings.is_empty() {
        return Ok(json!({
            "seeded": [],
            "skipped": [],
            "forced": force_flag,
            "source": sources,
        }));
    }

    let (seeded, skipped) = seed_settings_map(store.pool(), raw_settings, force_flag)
        .await
        .context("seed settings from config")?;
    // Direct SQL seeding bypassed put(); clear the TTL cache so it is immediately visible.
    store.invalidate_cache(None);
    let meta = json!({
        "seeded": seeded,
        "skipped": skipped,
        "forced": force_flag,
        "source": sources,
    });
    store
        .put(SETTINGS_SEED_META_KEY, meta.clone())
        .await
        .map_err(|e| anyhow::anyhow!("write bootstrap_settings meta failed: {e}"))?;
    Ok(meta)
}

/// Seed settings from `app.json` (+ `app.local.json`), only filling missing keys unless
/// `force_default=true` or config `seed_settings_on_boot=true` enables overwrite.
pub async fn seed_settings_from_config(
    store: &SettingsStore,
    paths: &AppPaths,
    force_default: bool,
) -> anyhow::Result<()> {
    let force = if force_default { Some(true) } else { None };
    seed_settings_detailed(store, paths, force)
        .await
        .map(|_| ())
        .context("seed_settings_from_config")
}

/// Convenience SQL-level seed returning count of seeded keys (skips existing unless force).
pub async fn seed_settings(pool: &SqlitePool, paths: &AppPaths, force: bool) -> ApiResult<usize> {
    let cfg = load_config(paths);
    let Some(settings) = cfg.get("settings").and_then(Value::as_object) else {
        return Ok(0);
    };
    let (seeded, _) = seed_settings_map(pool, settings, force)
        .await
        .map_err(crate::error::ApiError::from)?;
    Ok(seeded.len())
}
