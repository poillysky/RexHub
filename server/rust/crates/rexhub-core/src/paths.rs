use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    pub root: PathBuf,
    pub config_dir: PathBuf,
    pub maps_dir: PathBuf,
    pub data_dir: PathBuf,
    pub rexhub_data_dir: PathBuf,
    pub meta_db: PathBuf,
    pub presets_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub extract_dir: PathBuf,
}

fn env_trimmed(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn expand_path(raw: &str) -> PathBuf {
    let expanded = if raw == "~" || raw.starts_with("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            if raw == "~" {
                home
            } else {
                home.join(&raw[2..])
            }
        } else {
            PathBuf::from(raw)
        }
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&expanded))
            .unwrap_or(expanded)
    }
}

impl AppPaths {
    pub fn from_env() -> Self {
        let root = if let Some(raw) = env_trimmed("REXHUB_APP_ROOT") {
            expand_path(&raw)
        } else if Path::new("/app/config/app.json").is_file() {
            PathBuf::from("/app")
        } else {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/app"));
            cwd.ancestors()
                .find(|dir| dir.join("config/app.json").is_file())
                .map(Path::to_path_buf)
                .unwrap_or(cwd)
        };

        let data_dir = root.join("data");
        let rexhub_data_dir = env_trimmed("REXHUB_DATA_DIR")
            .map(|s| expand_path(&s))
            .unwrap_or_else(|| data_dir.join("rexhub"));
        let meta_db = env_trimmed("SNS_META_DB")
            .map(|s| expand_path(&s))
            .unwrap_or_else(|| data_dir.join("meta.db"));
        let extract_dir = env_trimmed("REXHUB_P115_EXTRACT_DIR")
            .map(|s| expand_path(&s))
            .unwrap_or_else(|| data_dir.join("p115-extract"));

        Self {
            config_dir: root.join("config"),
            maps_dir: root.join("maps"),
            backups_dir: root.join("backups"),
            presets_dir: data_dir.join("presets"),
            root,
            data_dir,
            rexhub_data_dir,
            meta_db,
            extract_dir,
        }
    }

    /// Build fully explicit paths (ignores environment variables for derived fields).
    pub fn for_root(root: PathBuf, data_dir: PathBuf, meta_db: PathBuf) -> Self {
        Self {
            config_dir: root.join("config"),
            maps_dir: root.join("maps"),
            backups_dir: root.join("backups"),
            rexhub_data_dir: data_dir.join("rexhub"),
            presets_dir: data_dir.join("presets"),
            extract_dir: data_dir.join("p115-extract"),
            root,
            data_dir,
            meta_db,
        }
    }

    /// Completely isolated layout rooted at `root` (safe for tests running in parallel).
    pub fn for_test(root: &Path) -> Self {
        Self::for_root(
            root.to_path_buf(),
            root.join("data"),
            root.join("data").join("meta.db"),
        )
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_dir.join("app.json")
    }

    pub fn local_config_path(&self) -> PathBuf {
        self.config_dir.join("app.local.json")
    }

    pub fn network_json_path(&self) -> PathBuf {
        self.rexhub_data_dir.join("network.json")
    }

    pub fn with_mut(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}
