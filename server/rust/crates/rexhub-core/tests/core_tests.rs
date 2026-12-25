use std::sync::{Arc, Barrier};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use rexhub_core::auth::{AuthService, COOKIE_NAME};
use rexhub_core::config;
use rexhub_core::db;
use rexhub_core::error::ApiError;
use rexhub_core::http::{HttpClientOptions, HttpManager, normalize_proxy_url};
use rexhub_core::json_store::JsonStore;
use rexhub_core::paths::AppPaths;
use rexhub_core::pg::{PgRegistry, dsn_from_config};
use rexhub_core::rate_limit::RateLimiter;
use rexhub_core::response::{self, ApiJson};
use rexhub_core::serde_util::{self, QueryMap};
use rexhub_core::settings::SettingsStore;
use rexhub_core::sse;
use rexhub_core::ssrf;

async fn init_pool(dir: &TempDir) -> (AppPaths, sqlx::SqlitePool) {
    let paths = AppPaths::for_test(dir.path());
    let pool = db::init_sqlite(&paths).await.expect("init sqlite");
    (paths, pool)
}

#[test]
fn paths_for_root_and_isolated() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let paths = AppPaths::for_test(&root);
    assert_eq!(paths.root, root);
    assert_eq!(paths.config_dir, root.join("config"));
    assert_eq!(paths.maps_dir, root.join("maps"));
    assert_eq!(paths.data_dir, root.join("data"));
    assert_eq!(paths.rexhub_data_dir, root.join("data/rexhub"));
    assert_eq!(paths.meta_db, root.join("data/meta.db"));
    assert_eq!(paths.presets_dir, root.join("data/presets"));
    assert_eq!(paths.backups_dir, root.join("backups"));
    assert_eq!(paths.extract_dir, root.join("data/p115-extract"));

    let custom_data = root.join("alt_data");
    let p2 = AppPaths::for_root(root.clone(), custom_data.clone(), root.join("custom.db"));
    assert_eq!(p2.data_dir, custom_data);
    assert_eq!(p2.rexhub_data_dir, root.join("alt_data/rexhub"));
    assert_eq!(p2.meta_db, root.join("custom.db"));
}

#[tokio::test]
async fn sqlite_schema_permissions_and_reentry() {
    let dir = TempDir::new().unwrap();
    let (paths, pool) = init_pool(&dir).await;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&paths.meta_db)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "new meta.db must be 0600");
    }

    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(fk, 1);

    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .fetch_all(&pool)
            .await
            .unwrap();
    for t in [
        "api_tokens",
        "app_settings",
        "rate_limit_hits",
        "sessions",
        "torrent_file_cache",
        "users",
    ] {
        assert!(tables.iter().any(|x| x == t), "missing table {t}");
    }

    let idx_names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type='index' AND name LIKE 'idx_%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for idx in [
        "idx_users_username_lower",
        "idx_sessions_user",
        "idx_api_tokens_user",
        "idx_rate_limit_lookup",
    ] {
        assert!(idx_names.iter().any(|n| n == idx), "missing index {idx}");
    }

    // LOWER(username) unique index
    sqlx::query("INSERT INTO users (username, password_hash) VALUES ('Alice', 'h')")
        .execute(&pool)
        .await
        .unwrap();
    let dup = sqlx::query("INSERT INTO users (username, password_hash) VALUES ('ALICE', 'h2')")
        .execute(&pool)
        .await;
    assert!(
        dup.is_err(),
        "case-insensitive username uniqueness enforced"
    );

    // FK ON DELETE CASCADE
    sqlx::query("INSERT INTO sessions (user_id, token_hash, expires_at) VALUES (1, 'th', '2099-01-01 00:00:00')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO api_tokens (user_id, name, token_hash, token_prefix) VALUES (1, 'k', 'at', 'rxh_a')")
        .execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    let s_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    let t_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((s_left, t_left), (0, 0));

    // Re-init must not drop data
    sqlx::query("INSERT INTO app_settings (key, value_json) VALUES ('keep', '1')")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let pool2 = db::init_sqlite(&paths).await.unwrap();
    let keep: String = sqlx::query_scalar("SELECT value_json FROM app_settings WHERE key='keep'")
        .fetch_one(&pool2)
        .await
        .unwrap();
    assert_eq!(keep, "1");
    pool2.close().await;
}

#[tokio::test]
async fn sqlite_incremental_ensure_is_admin_column() {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::for_test(dir.path());
    tokio::fs::create_dir_all(paths.meta_db.parent().unwrap())
        .await
        .unwrap();
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&paths.meta_db)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::query("CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL, password_hash TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)")
        .execute(&pool).await.unwrap();
    pool.close().await;

    let pool = db::init_sqlite(&paths).await.unwrap();
    sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES ('u1', 'h', 1)")
        .execute(&pool)
        .await
        .unwrap();
    let admin: i64 = sqlx::query_scalar("SELECT is_admin FROM users WHERE username='u1'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(admin, 1);
    pool.close().await;
}

#[tokio::test]
async fn config_merge_and_seed_semantics() {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::for_test(dir.path());
    tokio::fs::create_dir_all(&paths.config_dir).await.unwrap();
    tokio::fs::write(
        paths.config_path(),
        r#"{"settings":{"library":{"proxyUrl":"http://a:1","proxyEnabled":true},"tmdb":{"apiKey":"x"}},"seed_settings_on_boot":false,"arr":[1,2,3]}"#,
    ).await.unwrap();
    tokio::fs::write(
        paths.local_config_path(),
        r#"{"settings":{"library":{"proxyUrl":"http://b:2"}},"arr":[9]}"#,
    )
    .await
    .unwrap();

    let list = config::config_paths(&paths);
    assert_eq!(list.len(), 2);
    let cfg = config::load_config_from_paths(&list);
    assert_eq!(cfg["settings"]["library"]["proxyUrl"], json!("http://b:2"));
    assert_eq!(cfg["settings"]["library"]["proxyEnabled"], json!(true));
    assert_eq!(cfg["settings"]["tmdb"]["apiKey"], json!("x"));
    assert_eq!(cfg["arr"], json!([9]));

    let pool = db::init_sqlite(&paths).await.unwrap();
    let store = SettingsStore::new(pool.clone());

    let meta1 = config::seed_settings_detailed(&store, &paths, None)
        .await
        .unwrap();
    assert_eq!(meta1["forced"], json!(false));
    let seeded1 = meta1["seeded"].as_array().unwrap().clone();
    assert!(seeded1.contains(&json!("library")) && seeded1.contains(&json!("tmdb")));

    // User modification must survive non-forced re-seed
    store
        .put("tmdb", json!({"apiKey":"USER_EDITED"}))
        .await
        .unwrap();
    config::seed_settings_from_config(&store, &paths, false)
        .await
        .unwrap();
    assert_eq!(
        store.get("tmdb").await.unwrap(),
        Some(json!({"apiKey":"USER_EDITED"}))
    );
    // Library value used local.json merge
    assert_eq!(
        store.get_dict("library").await["proxyUrl"],
        json!("http://b:2")
    );

    // Force seed overwrites user value
    config::seed_settings_from_config(&store, &paths, true)
        .await
        .unwrap();
    assert_eq!(
        store.get("tmdb").await.unwrap(),
        Some(json!({"apiKey":"x"}))
    );

    // seed_settings_on_boot=true in config with force=None (false arg in from_config? false arg means use config)
    // Overwrite config app.json with seed_settings_on_boot=true
    tokio::fs::write(
        paths.config_path(),
        r#"{"settings":{"extra.k":"v1","skip.null":null," ":"blank"},"seed_settings_on_boot":true}"#,
    ).await.unwrap();
    tokio::fs::remove_file(paths.local_config_path())
        .await
        .unwrap();
    let detail = config::seed_settings_detailed(&store, &paths, None)
        .await
        .unwrap();
    assert_eq!(detail["forced"], json!(true));
    assert_eq!(store.get("extra.k").await.unwrap(), Some(json!("v1")));
    assert_eq!(store.get("skip.null").await.unwrap(), None);
    assert!(store.get("bootstrap_settings").await.unwrap().is_some());
    pool.close().await;
}

#[tokio::test]
async fn settings_cache_isolation_broadcast_and_update_concurrency() {
    let dir = TempDir::new().unwrap();
    let (paths, pool) = init_pool(&dir).await;
    let store = SettingsStore::new(pool.clone());
    let mut rx = store.subscribe();

    let v = store.put("k1", json!({"a": 1})).await.unwrap();
    assert_eq!(v, json!({"a": 1}));
    assert_eq!(rx.recv().await.unwrap(), "k1");

    // Cache isolation: mutating returned JSON must not pollute cache
    let mut got = store.get("k1").await.unwrap().unwrap();
    got["a"] = json!(999);
    got["injected"] = json!(true);
    assert_eq!(store.get("k1").await.unwrap(), Some(json!({"a": 1})));

    // updated_at format YYYY-MM-DDTHH:MM:SSZ
    let updated_at: String =
        sqlx::query_scalar("SELECT updated_at FROM app_settings WHERE key='k1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(updated_at.len(), 20);
    assert_eq!(&updated_at[10..11], "T");
    assert!(updated_at.ends_with('Z'));

    assert_eq!(store.get_dict("missing_key").await, json!({}));
    store.put("scalar", json!(42)).await.unwrap();
    assert_eq!(store.get_dict("scalar").await, json!({}));

    // External SQL change masked by TTL cache until invalidated
    sqlx::query("UPDATE app_settings SET value_json='{\"external\":true}' WHERE key='k1'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(store.get("k1").await.unwrap(), Some(json!({"a": 1})));
    store.invalidate_cache(Some("k1"));
    assert_eq!(
        store.get("k1").await.unwrap(),
        Some(json!({"external": true}))
    );

    // update on non-dict starts from {}
    store.put("plain", json!("hello")).await.unwrap();
    while rx.try_recv().is_ok() {}
    let updated = store
        .update("plain", |base| {
            assert_eq!(base, json!({}));
            json!({"ok": true})
        })
        .await
        .unwrap();
    assert_eq!(updated, json!({"ok": true}));
    assert_eq!(rx.recv().await.unwrap(), "plain");

    // Concurrent update with BEGIN IMMEDIATE: 32 writers increment counter without lost fields
    store
        .put("counter_cfg", json!({"n": 0, "keep": "yes"}))
        .await
        .unwrap();
    let mut handles = Vec::new();
    for i in 0..32 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            s.update("counter_cfg", move |mut v| {
                let cur = v["n"].as_i64().unwrap_or(0);
                v["n"] = json!(cur + 1);
                v[format!("last_writer_{i}")] = json!(i);
                v
            })
            .await
            .unwrap()
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let final_v = store.get("counter_cfg").await.unwrap().unwrap();
    assert_eq!(
        final_v["n"],
        json!(32),
        "concurrent updates must not lose increments"
    );
    assert_eq!(final_v["keep"], json!("yes"));

    // Cache size cap never breaks reads
    for i in 0..200 {
        store.put(&format!("cap_{i}"), json!(i)).await.unwrap();
        assert_eq!(
            store.get(&format!("cap_{i}")).await.unwrap(),
            Some(json!(i))
        );
    }

    drop(rx);
    pool.close().await;
    let _ = paths;
}

#[test]
fn pg_dsn_from_config_cases() {
    assert_eq!(
        dsn_from_config(
            "resource_db",
            &json!({"enabled": true, "dsn": "  postgresql://u:p@h:5432/db  "})
        ),
        Some("postgresql://u:p@h:5432/db".to_string())
    );
    assert_eq!(dsn_from_config("resource_db", &json!({"dsn": "  "})), None);
    assert_eq!(dsn_from_config("resource_db", &Value::Null), None);

    let built = dsn_from_config(
        "bitmagnet_db",
        &json!({
            "host": "db.internal",
            "port": "5433",
            "username": "user@name",
            "password": "p:a/ss@中",
            "database": "my db"
        }),
    )
    .unwrap();
    assert_eq!(
        built,
        "postgresql://user%40name:p%3Aa%2Fss%40%E4%B8%AD@db.internal:5433/my%20db"
    );

    let defaults = dsn_from_config(
        "resource_db",
        &json!({
            "host": "::1", "user": "postgres"
        }),
    )
    .unwrap();
    assert_eq!(defaults, "postgresql://postgres@[::1]:5432/postgres");

    let ssl = dsn_from_config(
        "resource_db",
        &json!({
            "host": "h", "password": "pw", "sslmode": "require"
        }),
    )
    .unwrap();
    assert_eq!(ssl, "postgresql://:pw@h:5432/postgres?sslmode=require");
}

#[tokio::test]
async fn pg_registry_lazy_reuse_and_generation() {
    let dir = TempDir::new().unwrap();
    let (_paths, pool) = init_pool(&dir).await;
    let store = SettingsStore::new(pool);
    let reg = PgRegistry::new();

    assert!(reg.pool(&store, "resource_db").await.unwrap().is_none());
    store
        .put(
            "resource_db",
            json!({"enabled": false, "dsn": "postgresql://u:p@127.0.0.1:1/db"}),
        )
        .await
        .unwrap();
    assert!(reg.pool(&store, "resource_db").await.unwrap().is_none());

    store
        .put(
            "resource_db",
            json!({"enabled": true, "dsn": "postgresql://u:p@127.0.0.1:1/db"}),
        )
        .await
        .unwrap();
    let p1 = reg.pool(&store, "resource_db").await.unwrap().unwrap();
    let g1 = reg.pool_generation("resource_db");
    let p1_again = reg.pool(&store, "resource_db").await.unwrap().unwrap();
    assert_eq!(reg.pool_generation("resource_db"), g1);
    assert!(!p1_again.is_closed());

    // Changing DSN replaces pool and closes old in background, increments generation
    store
        .put(
            "resource_db",
            json!({"enabled": true, "dsn": "postgresql://u:p@127.0.0.1:2/db"}),
        )
        .await
        .unwrap();
    let p2 = reg.pool(&store, "resource_db").await.unwrap().unwrap();
    assert!(reg.pool_generation("resource_db") > g1);
    for _ in 0..100 {
        if p1.is_closed() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        p1.is_closed(),
        "old pool closed in background on DSN change"
    );
    p2.close().await;

    // pool_for_dsn reuse & invalidate
    let dsn = "postgresql://u:p@127.0.0.1:5433/d1";
    let dp1 = reg.pool_for_dsn(dsn, 5, 20000).await.unwrap();
    let dp2 = reg.pool_for_dsn(dsn, 5, 20000).await.unwrap();
    assert!(!dp1.is_closed() && !dp2.is_closed());
    let gen_before = reg.generation();
    reg.invalidate_dsn(dsn);
    for _ in 0..100 {
        if dp1.is_closed() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(dp1.is_closed());
    assert!(reg.generation() > gen_before);
    reg.close_all().await;
}

#[test]
fn proxy_url_normalization_and_http_client_cache() {
    assert_eq!(
        normalize_proxy_url("127.0.0.1:7890"),
        "http://127.0.0.1:7890"
    );
    assert_eq!(
        normalize_proxy_url(" socks5://127.0.0.1:1080/ "),
        "socks5://127.0.0.1:1080"
    );
    assert_eq!(normalize_proxy_url("ftp://127.0.0.1:21"), "");
    assert_eq!(normalize_proxy_url(""), "");

    let hm = HttpManager::new();
    let d = HttpClientOptions::default();
    assert_eq!(d.timeout_secs, 30);
    assert!(!d.follow_redirects);
    assert!(d.proxy_url.is_none());
    let _c1 = hm.client(d.clone());
    let _c2 = hm.client(d);
    let _c3 = hm.client(HttpClientOptions::default().with_timeout_secs(31));
    let _def = hm.default_client();
}

#[tokio::test]
async fn http_manager_proxy_resolution_from_library_and_network_json() {
    let dir = TempDir::new().unwrap();
    let (paths, pool) = init_pool(&dir).await;
    let store = SettingsStore::new(pool.clone());
    let json = JsonStore::new();
    let hm = HttpManager::new();

    assert_eq!(hm.proxy_url(&store, &json, &paths).await, None);

    store
        .put(
            "library",
            json!({"proxyEnabled": true, "proxyUrl": "127.0.0.1:7890"}),
        )
        .await
        .unwrap();
    assert_eq!(
        hm.proxy_url(&store, &json, &paths).await,
        Some("http://127.0.0.1:7890".to_string())
    );

    store
        .put(
            "library",
            json!({"proxy_enabled": false, "proxy_url": "127.0.0.1:7890"}),
        )
        .await
        .unwrap();
    assert_eq!(hm.proxy_url(&store, &json, &paths).await, None);

    store
        .put(
            "library",
            json!({"proxyEnabled": "0", "proxyUrl": "127.0.0.1:7890"}),
        )
        .await
        .unwrap();
    assert_eq!(hm.proxy_url(&store, &json, &paths).await, None);

    // Legacy network.json["proxy"] is no longer a proxy source (Python uses library only).
    tokio::fs::create_dir_all(&paths.rexhub_data_dir)
        .await
        .unwrap();
    json.write_value(
        &paths.network_json_path(),
        &json!({"proxy": {"enabled": true, "url": "http://127.0.0.1:7891"}}),
    )
    .unwrap();
    hm.invalidate_proxy_cache();
    assert_eq!(hm.proxy_url(&store, &json, &paths).await, None);

    // proxyUrl 空串时应回退旧字段 proxy_url；proxyEnabled 为 null 时回退 proxy_enabled。
    store
        .put(
            "library",
            json!({
                "proxyUrl": "",
                "proxy_url": "127.0.0.1:7892",
                "proxyEnabled": null,
                "proxy_enabled": true,
            }),
        )
        .await
        .unwrap();
    hm.invalidate_proxy_cache();
    assert_eq!(
        hm.proxy_url(&store, &json, &paths).await,
        Some("http://127.0.0.1:7892".to_string())
    );
    // Python resolve_proxy_url 仅把 false/0/"0"/"false" 视为关闭。
    store
        .put(
            "library",
            json!({"proxyUrl": "127.0.0.1:7892", "proxyEnabled": "off"}),
        )
        .await
        .unwrap();
    hm.invalidate_proxy_cache();
    assert_eq!(
        hm.proxy_url(&store, &json, &paths).await,
        Some("http://127.0.0.1:7892".to_string())
    );
    pool.close().await;
}

#[tokio::test]
async fn proxy_url_for_target_respects_local_and_targets() {
    let dir = TempDir::new().unwrap();
    let (paths, pool) = init_pool(&dir).await;
    let store = SettingsStore::new(pool.clone());
    let json = JsonStore::new();
    let hm = HttpManager::new();
    store
        .put(
            "library",
            json!({
                "proxyEnabled": true,
                "proxyUrl": "127.0.0.1:7890",
                "proxyTargets": {"search": false, "shortdrama": true},
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        hm.proxy_url_for_target(&store, &json, &paths, "cloudsaver.example.com", "search")
            .await,
        None
    );
    assert_eq!(
        hm.proxy_url_for_target(&store, &json, &paths, "drama.example.com", "shortdrama")
            .await,
        Some("http://127.0.0.1:7890".to_string())
    );
    assert_eq!(
        hm.proxy_url_for_target(&store, &json, &paths, "127.0.0.1", "shortdrama")
            .await,
        None
    );
    assert_eq!(
        hm.proxy_url_for_target(&store, &json, &paths, "192.168.2.38", "shortdrama")
            .await,
        None
    );
    // 未配置该目标时默认走代理
    assert_eq!(
        hm.proxy_url_for_target(&store, &json, &paths, "115.com", "115")
            .await,
        Some("http://127.0.0.1:7890".to_string())
    );
    // 对齐 Python proxy_settings：字符串 "off" 视为关闭。
    store
        .put(
            "library",
            json!({"proxyEnabled": "off", "proxyUrl": "127.0.0.1:7890"}),
        )
        .await
        .unwrap();
    hm.invalidate_proxy_cache();
    assert_eq!(
        hm.proxy_url_for_target(&store, &json, &paths, "115.com", "115")
            .await,
        None
    );
    pool.close().await;
}

#[tokio::test]
async fn json_store_0600_atomic_flock_and_corrupt_fallback() {
    let dir = TempDir::new().unwrap();
    let js = JsonStore::new();
    let p = dir.path().join("sub").join("progress.json");

    js.write_value(&p, &json!({"items": [1, 2], "title": "中文"}))
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(js.read_value(&p).unwrap()["title"], json!("中文"));
    assert!(rexhub_core::json_store::lock_path_for(&p).ends_with("progress.json.lock"));

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct MyDoc {
        n: i64,
    }
    let p2 = dir.path().join("typed.json");
    js.write_json(&p2, &MyDoc { n: 7 }).unwrap();
    assert_eq!(js.read_json::<MyDoc>(&p2), Some(MyDoc { n: 7 }));

    // Corrupt JSON uses default
    tokio::fs::write(&p2, b"{not valid json").await.unwrap();
    let v = js
        .update_value(&p2, json!({"n": 0}), |mut v| {
            v["n"] = json!(5);
            v
        })
        .unwrap();
    assert_eq!(v, json!({"n": 5}));

    // Concurrent cross-thread flock increments via spawn_blocking
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let js_c = js.clone();
        let p_c = p.clone();
        let b = barrier.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            b.wait();
            for _ in 0..25 {
                js_c.update_value(&p_c, json!({"n": 0}), |mut v| {
                    let n = v["n"].as_i64().unwrap_or(0);
                    v["n"] = json!(n + 1);
                    v
                })
                .unwrap();
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let final_v = js.update_value_async(&p, json!({}), |v| v).await.unwrap();
    assert_eq!(final_v["n"], json!(200));

    // No leftover temp files
    let mut count = 0;
    for entry in std::fs::read_dir(p.parent().unwrap()).unwrap() {
        let e = entry.unwrap();
        count += 1;
        let name = e.file_name().to_string_lossy().to_string();
        assert!(!name.ends_with(".tmp"), "leftover temp file {name}");
    }
    assert_eq!(count, 2); // progress.json + progress.json.lock
}

#[tokio::test]
async fn rate_limiter_windows_and_memory_fallback() {
    let dir = TempDir::new().unwrap();
    let (_paths, pool) = init_pool(&dir).await;
    let rl = RateLimiter::new(pool.clone());

    for i in 0..3 {
        let d = rl.hit("auth:login", "1.2.3.4", 3, 60).await;
        assert!(d.allowed, "hit {i} should be allowed");
        assert_eq!(d.retry_after_secs, 0);
    }
    let d4 = rl.hit("auth:login", "1.2.3.4", 3, 60).await;
    assert!(!d4.allowed);
    assert!(d4.retry_after_secs >= 1 && d4.retry_after_secs <= 60);
    let err = d4.to_api_error();
    assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);

    // check does not record hits
    assert!(rl.check("auth:login", "other", 3, 60).await.allowed);
    assert!(rl.hit("auth:login", "other", 3, 60).await.allowed);

    // Cross-instance sharing through same SQLite
    let rl2 = RateLimiter::new(pool.clone());
    assert!(!rl2.check("auth:login", "1.2.3.4", 3, 60).await.allowed);

    // Window expiry
    let short_rl = RateLimiter::new(pool.clone());
    assert!(short_rl.hit("scope_short", "k", 1, 1).await.allowed);
    assert!(!short_rl.hit("scope_short", "k", 1, 1).await.allowed);
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert!(short_rl.hit("scope_short", "k", 1, 1).await.allowed);

    // Fallback when DB pool is closed
    pool.close().await;
    let rl_closed = RateLimiter::new(pool.clone());
    assert!(rl_closed.hit("fb", "a", 2, 60).await.allowed);
    assert!(rl_closed.hit("fb", "a", 2, 60).await.allowed);
    assert!(!rl_closed.hit("fb", "a", 2, 60).await.allowed);
}

async fn insert_user(pool: &sqlx::SqlitePool, name: &str, is_admin: bool) -> i64 {
    sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, 'h', ?)")
        .bind(name)
        .bind(if is_admin { 1 } else { 0 })
        .execute(pool)
        .await
        .unwrap()
        .last_insert_rowid()
}

#[tokio::test]
async fn auth_sessions_cookies_bearer_admin_revoke_expiry_prune() {
    let dir = TempDir::new().unwrap();
    let (_paths, pool) = init_pool(&dir).await;
    let auth = AuthService::new(pool.clone());
    let uid_admin = insert_user(&pool, "admin1", true).await;
    let uid_user = insert_user(&pool, "user1", false).await;

    let raw_admin = auth.create_session(uid_admin, 30).await.unwrap();
    let raw_user = auth.create_session(uid_user, 30).await.unwrap();

    let u = auth.user_from_token(&raw_admin).await.unwrap().unwrap();
    assert_eq!(u.username, "admin1");
    assert!(u.is_admin);
    assert!(u.created_at.is_some());

    // Hash vector
    assert_eq!(
        auth.hash_token("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(AuthService::hash_token_hex("abc"), auth.hash_token("abc"));

    // Token generation format
    let t1 = AuthService::generate_token();
    let t2 = AuthService::generate_token();
    assert_ne!(t1, t2);
    assert_eq!(t1.len(), 43);
    assert!(
        t1.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );

    // Cookie priority over Bearer
    let mut h = HeaderMap::new();
    h.insert(
        "cookie",
        HeaderValue::from_str(&format!("foo=bar; {COOKIE_NAME}={raw_admin}")).unwrap(),
    );
    h.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {raw_user}")).unwrap(),
    );
    assert_eq!(auth.token_from_headers(&h), raw_admin);
    let admin_u = auth.require_admin(&h).await.unwrap();
    assert_eq!(admin_u.id, uid_admin);

    // Bearer case-insensitive scheme
    let mut hb = HeaderMap::new();
    hb.insert(
        "authorization",
        HeaderValue::from_str(&format!("bearer {raw_user}")).unwrap(),
    );
    assert_eq!(auth.token_from_headers(&hb), raw_user);

    // Normal user denied admin (403)
    let err = auth.require_admin(&hb).await.unwrap_err();
    assert_eq!(err.status, StatusCode::FORBIDDEN);
    assert_eq!(err.detail, json!("需要管理员权限"));

    // Unauthenticated 401 detail variants
    let empty_h = HeaderMap::new();
    let e1 = auth.require_session(&empty_h).await.unwrap_err();
    assert_eq!(e1.status, StatusCode::UNAUTHORIZED);
    assert_eq!(e1.detail, json!("登录已过期，请重新登录"));
    let e2 = auth
        .require_session_with(&empty_h, "未登录")
        .await
        .unwrap_err();
    assert_eq!(e2.status, StatusCode::UNAUTHORIZED);
    assert_eq!(e2.detail, json!("未登录"));

    // Revoke
    auth.revoke_session(&raw_user).await.unwrap();
    assert!(auth.user_from_token(&raw_user).await.unwrap().is_none());

    // Expired session
    sqlx::query("INSERT INTO sessions (user_id, token_hash, expires_at) VALUES (?, ?, '2000-01-01 00:00:00')")
        .bind(uid_user)
        .bind(AuthService::hash_token_hex("expired_raw"))
        .execute(&pool).await.unwrap();
    assert!(auth.user_from_token("expired_raw").await.unwrap().is_none());
    let deleted = auth.prune_sessions().await.unwrap();
    assert_eq!(deleted, 1);
    assert!(auth.user_from_token(&raw_admin).await.unwrap().is_some());

    assert_eq!(AuthService::now_utc_sql().len(), 19);
    assert_eq!(AuthService::add_days_sql(1).len(), 19);
    pool.close().await;
}

#[tokio::test]
async fn auth_api_keys_last_used_and_bcrypt() {
    let dir = TempDir::new().unwrap();
    let (_paths, pool) = init_pool(&dir).await;
    let auth = AuthService::new(pool.clone());
    let uid = insert_user(&pool, "apiuser", false).await;

    let raw_api = format!("rxh_{}", AuthService::generate_token());
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, token_prefix) VALUES (?, 'n', ?, ?)",
    )
    .bind(uid)
    .bind(AuthService::hash_token_hex(&raw_api))
    .bind(&raw_api[..10])
    .execute(&pool)
    .await
    .unwrap();

    // Non-rxh raw token fails API key path
    assert!(
        auth.user_from_token("not_an_api_key")
            .await
            .unwrap()
            .is_none()
    );

    let mut h = HeaderMap::new();
    h.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {raw_api}")).unwrap(),
    );
    let u = auth.require_session(&h).await.unwrap();
    assert_eq!(u.id, uid);

    let lu1: Option<String> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE token_hash=?")
            .bind(AuthService::hash_token_hex(&raw_api))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(lu1.is_some(), "last_used_at populated on API key auth");

    // Bcrypt password hashing / verify (cost 12 in worker threads)
    let pw = "密码pass123";
    let hash = AuthService::hash_password(pw).await.unwrap();
    assert!(hash.starts_with("$2"));
    assert!(AuthService::verify_password(pw, &hash).await);
    assert!(!AuthService::verify_password("wrong", &hash).await);
    assert!(!AuthService::verify_password("pw", "not-a-hash").await);

    let long_pw = "x".repeat(73);
    assert!(AuthService::hash_password(&long_pw).await.is_err());
    assert!(!AuthService::verify_password(&long_pw, &hash).await);
    assert!(AuthService::validate_password(&long_pw).is_err());
    assert!(AuthService::validate_password("short").is_err());
    assert!(AuthService::validate_password("valid_pw_123").is_ok());
    assert!(AuthService::validate_username("ab").is_err());
    assert!(AuthService::validate_username("valid_user_1").is_ok());

    pool.close().await;
}

#[tokio::test]
async fn api_error_into_response_and_from_sqlx_and_reqwest() {
    let err = ApiError::service_unavailable("库未启用").with_header("Retry-After", "30");
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers().get("Retry-After").unwrap(), "30");
    let body = to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"detail": "库未启用"})
    );

    // Non-string detail serialized under "detail"
    let err2 = ApiError::json(StatusCode::BAD_REQUEST, json!({"code": 9}));
    let resp2 = err2.into_response();
    let body2 = to_bytes(resp2.into_body(), 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body2).unwrap(),
        json!({"detail": {"code": 9}})
    );

    // sqlx error maps to 500 without leaking SQL
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let sql_err = sqlx::query("SELECT * FROM nonexistent_table_secret_xyz")
        .execute(&pool)
        .await
        .unwrap_err();
    pool.close().await;
    let api_err: ApiError = sql_err.into();
    assert_eq!(api_err.status, StatusCode::INTERNAL_SERVER_ERROR);
    let r = api_err.into_response();
    let b = to_bytes(r.into_body(), 1024).await.unwrap();
    let s = String::from_utf8(b.to_vec()).unwrap();
    assert!(!s.contains("nonexistent_table_secret_xyz"));
    assert!(!s.contains("SQL"));

    // reqwest error to 502 strips query params (connect to a closed local port)
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let client = reqwest::Client::new();
    let rerr = client
        .get(format!("http://{addr}/path?token=supersecretquery"))
        .send()
        .await
        .unwrap_err();
    let uerr = ApiError::from(rerr);
    assert_eq!(uerr.status, StatusCode::BAD_GATEWAY);
    let detail = uerr.detail_str().unwrap().to_string();
    assert!(detail.starts_with("上游请求失败: "));
    assert!(
        !detail.contains("supersecretquery"),
        "query secret leaked: {detail}"
    );
}

#[derive(Debug, Deserialize)]
struct SampleBody {
    username: String,
    #[serde(default, deserialize_with = "serde_util::opt_lenient_i64")]
    page: Option<i64>,
    #[serde(default, deserialize_with = "serde_util::lenient_bool")]
    enabled: bool,
}

#[tokio::test]
async fn api_json_422_mapping_and_envelope_and_sse() {
    async fn handler(body: ApiJson<SampleBody>) -> String {
        format!(
            "{}:{}:{}",
            body.username,
            body.page.unwrap_or(0),
            body.enabled
        )
    }

    let app = Router::new().route("/t", post(handler));
    let req = Request::builder()
        .method("POST")
        .uri("/t")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"username":"bob","page":"7","enabled":"true"}"#,
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), 4096).await.unwrap();
    assert_eq!(&bytes[..], b"bob:7:true");

    // Missing field -> 422 with Chinese detail and errors structure
    let req2 = Request::builder()
        .method("POST")
        .uri("/t")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"page":2}"#))
        .unwrap();
    let resp2 = app.clone().oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let b2: Value =
        serde_json::from_slice(&to_bytes(resp2.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(b2["detail"], json!("缺少必填参数：username"));
    assert_eq!(b2["errors"][0]["type"], json!("missing"));
    assert!(
        b2["errors"][0]["loc"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "username")
    );

    // Wrong type -> 422 参数类型不正确
    let req3 = Request::builder()
        .method("POST")
        .uri("/t")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"username":123}"#))
        .unwrap();
    let resp3 = app.clone().oneshot(req3).await.unwrap();
    assert_eq!(resp3.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let b3: Value =
        serde_json::from_slice(&to_bytes(resp3.into_body(), 4096).await.unwrap()).unwrap();
    assert!(
        b3["detail"].as_str().unwrap().contains("参数类型不正确"),
        "{b3}"
    );

    // Syntax error -> 422 Chinese
    let req4 = Request::builder()
        .method("POST")
        .uri("/t")
        .header("content-type", "application/json")
        .body(Body::from("{bad"))
        .unwrap();
    let resp4 = app.oneshot(req4).await.unwrap();
    assert_eq!(resp4.status(), StatusCode::UNPROCESSABLE_ENTITY);

    assert_eq!(
        response::envelope(json!({"a": 1})),
        json!({"data": {"a": 1}, "message": "ok", "status": 200})
    );
    assert_eq!(
        response::envelope_parts(json!([1]), "hi", 201),
        json!({"data": [1], "message": "hi", "status": 201})
    );

    let frame = sse::sse_data_json(&json!({"event": "done", "data": {"中": 1}}));
    let s = std::str::from_utf8(&frame).unwrap();
    assert!(s.starts_with("data: ") && s.ends_with("\n\n"));
    let parsed: Value = serde_json::from_str(s.trim_start_matches("data: ").trim()).unwrap();
    assert_eq!(parsed["data"]["中"], json!(1));
    assert_eq!(&sse::sse_ping()[..], b": ping\n\n");
}

#[test]
fn serde_util_and_query_map() {
    assert!(serde_util::parse_python_bool(&json!("1")));
    assert!(serde_util::parse_python_bool(&json!("true")));
    assert!(!serde_util::parse_python_bool(&json!("false")));
    assert!(!serde_util::parse_python_bool(&json!("")));
    assert!(!serde_util::parse_python_bool(&json!(0)));
    assert!(serde_util::parse_python_bool(&json!(2)));
    assert!(!serde_util::parse_python_bool(&Value::Null));

    assert_eq!(serde_util::parse_i64(&json!("42")), Some(42));
    assert_eq!(serde_util::parse_i64(&json!("")), None);
    assert_eq!(serde_util::parse_i64(&json!("42.0")), Some(42));
    assert_eq!(serde_util::parse_i64(&json!(1.5)), None);

    let qm = QueryMap::parse("page=2&page=5&flag=true&kw=%E4%B8%AD%E6%96%87+x&empty=");
    assert_eq!(
        qm.get("page"),
        Some("5"),
        "repeated query key takes last value (Starlette)"
    );
    assert_eq!(qm.get_i64("page"), Some(5));
    assert_eq!(qm.get_bool("flag"), Some(true));
    assert_eq!(qm.get("kw"), Some("中文 x"));
    assert_eq!(qm.get("empty"), Some(""));
    assert_eq!(qm.get_all("page"), vec!["2", "5"]);
    assert_eq!(qm.get_i64_or("missing", 10), 10);
}

#[test]
fn ssrf_public_ip_vectors() {
    let non_public = [
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "10.255.255.255",
        "127.0.0.1",
        "127.255.1.2",
        "169.254.1.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "192.0.0.1",
        "192.0.0.8",
        "192.0.0.11",
        "192.0.0.170",
        "192.0.0.171",
        "192.0.2.1",
        "198.18.0.1",
        "198.19.255.1",
        "198.51.100.1",
        "203.0.113.1",
        "240.0.0.1",
        "255.255.255.255",
        "100.64.0.0",
        "100.64.0.1",
        "100.127.255.254",
        "::1",
        "::",
        "fc00::1",
        "fd12::1",
        "fe80::1",
        "2001:db8::1",
        "2001:10::1",
        "64:ff9b:1::1",
        "100::1",
        "2001:2::1",
        "2001:1::3",
        "2002::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.0.1",
        "::ffff:10.0.0.1",
    ];
    for s in non_public {
        let ip: std::net::IpAddr = s.parse().unwrap();
        assert!(!ssrf::is_public_ip(ip), "{s} must NOT be public");
    }

    let public = [
        "8.8.8.8",
        "1.1.1.1",
        "172.32.0.1",
        "172.15.255.255",
        "100.63.255.255",
        "100.128.0.0",
        "192.0.0.9",
        "192.0.0.10",
        "192.31.196.1",
        "192.52.193.1",
        "192.175.48.1",
        "224.0.0.1",
        "192.88.99.1",
        "2606:4700:4700::1111",
        "64:ff9b::1",
        "2001:1::1",
        "2001:1::2",
        "2001:3::1",
        "2001:4:112::1",
        "2001:20::1",
        "2001:30::1",
        "::ffff:8.8.8.8",
    ];
    for s in public {
        let ip: std::net::IpAddr = s.parse().unwrap();
        assert!(
            ssrf::is_public_ip(ip),
            "{s} must be public (Python is_global)"
        );
    }
}

#[tokio::test]
async fn ssrf_resolve_public_host_and_local_checks() {
    assert!(
        ssrf::resolve_public_host("127.0.0.1", 80, false)
            .await
            .is_err()
    );
    assert_eq!(
        ssrf::resolve_public_host("127.0.0.1", 8080, true)
            .await
            .unwrap(),
        vec!["127.0.0.1:8080".parse().unwrap()]
    );
    assert!(ssrf::resolve_public_host("[::1]", 80, false).await.is_err());
    assert!(
        ssrf::resolve_public_host("foo.localhost", 80, false)
            .await
            .is_err()
    );
    assert!(
        ssrf::resolve_public_host("localhost", 80, false)
            .await
            .is_err()
    );
    assert!(
        ssrf::resolve_public_host("8.8.8.8", 443, false)
            .await
            .is_ok()
    );
    assert!(
        ssrf::resolve_public_host("2001:4860:4860::8888", 443, false)
            .await
            .is_ok()
    );
    assert!(ssrf::resolve_public_host("", 80, false).await.is_err());
}
