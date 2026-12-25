//! Pickcode stable-point and upload `userkey` persistent KV storage.
//!
//! Path compatibility with `app/rexhub/pan115.py::_redirect_client_cache`:
//! Python sets `cache_dir = config.DATA_DIR / "p115cache"` where `config.DATA_DIR`
//! resolves `REXHUB_DATA_DIR` (default `<app_root>/data/rexhub`). In Rust this is
//! `AppPaths::rexhub_data_dir`, giving:
//! - `<rexhub_data_dir>/p115cache/pickcode_stable_points.json` (uid -> 4-char point)
//! - `<rexhub_data_dir>/p115cache/userkey_stable_points.json` (uid -> userkey)

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rexhub_core::json_store::JsonStore;
use rexhub_core::paths::AppPaths;
use serde_json::{Map, Value, json};

use crate::error::{P115Error, P115Result};
use crate::pickcode;

pub fn pickcode_stable_points_path(paths: &AppPaths) -> PathBuf {
    paths
        .rexhub_data_dir
        .join("p115cache")
        .join("pickcode_stable_points.json")
}

pub fn userkey_stable_points_path(paths: &AppPaths) -> PathBuf {
    paths
        .rexhub_data_dir
        .join("p115cache")
        .join("userkey_stable_points.json")
}

#[derive(Clone)]
pub struct StableKv {
    json: JsonStore,
    pickcode_path: Option<PathBuf>,
    userkey_path: Option<PathBuf>,
    memory: Arc<Mutex<BTreeMap<String, String>>>,
}

impl StableKv {
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self {
            json: JsonStore::new(),
            pickcode_path: Some(pickcode_stable_points_path(paths)),
            userkey_path: Some(userkey_stable_points_path(paths)),
            memory: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn from_json_and_paths(json: JsonStore, paths: &AppPaths) -> Self {
        Self {
            json,
            pickcode_path: Some(pickcode_stable_points_path(paths)),
            userkey_path: Some(userkey_stable_points_path(paths)),
            memory: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// In-memory KV (used when `AppPaths` is not supplied to the client).
    pub fn in_memory() -> Self {
        Self {
            json: JsonStore::new(),
            pickcode_path: None,
            userkey_path: None,
            memory: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn pickcode_file(&self) -> Option<&std::path::Path> {
        self.pickcode_path.as_deref()
    }

    pub fn userkey_file(&self) -> Option<&std::path::Path> {
        self.userkey_path.as_deref()
    }

    async fn get_mem(&self, path: &Option<PathBuf>, mem_key: &str, uid: &str) -> Option<String> {
        let Some(p) = path else {
            return self
                .memory
                .lock()
                .ok()
                .and_then(|m| m.get(&format!("{mem_key}:{uid}")).cloned());
        };
        self.json
            .read_value_async(p)
            .await
            .and_then(|v| v.get(uid).and_then(Value::as_str).map(str::to_string))
    }

    async fn set_mem(
        &self,
        path: &Option<PathBuf>,
        mem_key: &str,
        uid: &str,
        value: &str,
    ) -> P115Result<()> {
        let Some(p) = path else {
            if let Ok(mut m) = self.memory.lock() {
                m.insert(format!("{mem_key}:{uid}"), value.to_string());
            }
            return Ok(());
        };
        let uid = uid.to_string();
        let value = value.to_string();
        self.json
            .update_value_async(p, json!({}), move |cur| {
                let mut map: Map<String, Value> = cur.as_object().cloned().unwrap_or_default();
                map.insert(uid, Value::String(value));
                Value::Object(map)
            })
            .await
            .map_err(|e| P115Error::message(format!("写入 stable-point KV 失败: {e}")))?;
        Ok(())
    }

    pub async fn get_stable_point(&self, user_id: &str) -> Option<String> {
        self.get_mem(&self.pickcode_path, "point", user_id).await
    }

    /// `p115client.util.set_stable_point`: extracts the 4-char point from a pickcode (or
    /// point string) and persists it under `user_id`. Returns the stored point.
    pub async fn set_stable_point(
        &self,
        user_id: &str,
        point_or_pickcode: &str,
    ) -> P115Result<String> {
        let point = pickcode::get_stable_point(point_or_pickcode)?;
        self.set_mem(&self.pickcode_path, "point", user_id, &point)
            .await?;
        Ok(point)
    }

    pub async fn get_user_key(&self, user_id: &str) -> Option<String> {
        self.get_mem(&self.userkey_path, "userkey", user_id)
            .await
            .filter(|s| !s.is_empty())
    }

    pub async fn set_user_key(&self, user_id: &str, user_key: &str) -> P115Result<String> {
        self.set_mem(&self.userkey_path, "userkey", user_id, user_key)
            .await?;
        Ok(user_key.to_string())
    }
}
