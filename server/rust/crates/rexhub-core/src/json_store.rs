use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

/// Python `app/rexhub/config.py` uses `Path(str(target) + ".lock")`.
pub fn lock_path_for(path: &Path) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "state".to_string());
    path.with_file_name(format!(".{fname}.{}.tmp", Uuid::new_v4().simple()))
}

struct FlockGuard(Option<File>);

impl FlockGuard {
    fn acquire(target: &Path) -> io::Result<Self> {
        let lock_path = lock_path_for(target);
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&lock_path)?;
        file.lock_exclusive()?;
        Ok(Self(Some(file)))
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            let _ = FileExt::unlock(f);
        }
    }
}

fn atomic_write_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.is_dir()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = tmp_path_for(path);
    let write_result = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_result
}

/// Stateless JSON file store with `.lock` flock read-modify-write, 0600 permissions
/// and atomic tmp→rename replacement (compatible with Python `app/rexhub/config.py`).
#[derive(Clone, Default)]
pub struct JsonStore;

impl JsonStore {
    pub fn new() -> Self {
        Self
    }

    pub fn read_value(&self, path: &Path) -> Option<Value> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn read_json<T: DeserializeOwned>(&self, path: &Path) -> Option<T> {
        let v = self.read_value(path)?;
        serde_json::from_value(v).ok()
    }

    pub fn write_value(&self, path: &Path, value: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(value)?;
        let _guard = FlockGuard::acquire(path)?;
        atomic_write_bytes(path, &bytes)
    }

    pub fn write_json<T: Serialize>(&self, path: &Path, value: &T) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(value)?;
        let _guard = FlockGuard::acquire(path)?;
        atomic_write_bytes(path, &bytes)
    }

    fn write_value_unlocked(&self, path: &Path, value: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(value)?;
        atomic_write_bytes(path, &bytes)
    }

    /// Locked read-modify-write: reads current JSON (falls back to `default` when missing or
    /// corrupt JSON), invokes `f`, atomically writes result with 0600, releases lock.
    pub fn update_value<F>(&self, path: &Path, default: Value, f: F) -> io::Result<Value>
    where
        F: FnOnce(Value) -> Value,
    {
        let _guard = FlockGuard::acquire(path)?;
        let current = self.read_value(path).unwrap_or(default);
        let next = f(current);
        self.write_value_unlocked(path, &next)?;
        Ok(next)
    }

    pub async fn update_value_async<F>(
        &self,
        path: &Path,
        default: Value,
        f: F,
    ) -> io::Result<Value>
    where
        F: FnOnce(Value) -> Value + Send + 'static,
    {
        let js = self.clone();
        let p = path.to_path_buf();
        tokio::task::spawn_blocking(move || js.update_value(&p, default, f))
            .await
            .map_err(io::Error::other)?
    }

    pub async fn read_value_async(&self, path: &Path) -> Option<Value> {
        let js = self.clone();
        let p = path.to_path_buf();
        tokio::task::spawn_blocking(move || js.read_value(&p))
            .await
            .ok()
            .flatten()
    }

    pub async fn write_value_async(&self, path: &Path, value: Value) -> io::Result<()> {
        let js = self.clone();
        let p = path.to_path_buf();
        tokio::task::spawn_blocking(move || js.write_value(&p, &value))
            .await
            .map_err(io::Error::other)?
    }
}
