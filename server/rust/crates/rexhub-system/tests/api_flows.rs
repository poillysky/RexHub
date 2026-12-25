mod common;

use axum::http::Method;
use axum::routing::any;
use serde_json::{Value, json};

use common::{backups_dir, call, call_json, get, make_env, multipart_body};

#[tokio::test]
async fn network_put_merge_proxy_mask_github_and_validation() {
    let env = make_env().await;
    env.core
        .settings
        .put(
            "library",
            json!({
                "proxy_url": "http://olduser:oldpass@127.0.0.1:7890",
                "proxy_enabled": false,
                "proxyTargets": {"search": false, "115": true},
                "custom_key": "keep-me",
            }),
        )
        .await
        .unwrap();

    // Same host:port without credentials retains stored auth and overrides legacy snake_case.
    let r1 = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({"proxyUrl": "127.0.0.1:7890"}),
    )
    .await;
    assert_eq!(r1.status, 200, "{:?}", r1.json());
    let j1 = r1.json();
    assert_eq!(j1["message"], "saved");
    assert_eq!(j1["data"]["proxyUrl"], "127.0.0.1:7890");
    assert_eq!(j1["data"]["proxyEnabled"], true);
    assert_eq!(j1["data"]["configured"], true);
    assert!(j1["data"]["updated_at"].is_string());
    assert_eq!(j1["data"]["githubApiUrl"], "https://api.github.com");
    assert_eq!(j1["data"]["githubTokenSet"], false);
    assert_eq!(
        j1["data"]["githubMirrorPresets"].as_array().unwrap().len(),
        6
    );

    let stored = env.core.settings.get("library").await.unwrap().unwrap();
    assert_eq!(stored["proxyUrl"], "http://olduser:oldpass@127.0.0.1:7890");
    assert!(stored.get("proxy_url").is_none());
    assert!(stored.get("proxy_enabled").is_none());
    assert_eq!(stored["proxyTargets"]["search"], false);
    assert_eq!(stored["custom_key"], "keep-me");

    // Different host:port without credentials drops old auth; host:port view never shows auth.
    let r2 = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({
            "proxyUrl": "http://127.0.0.1:7891",
            "proxyEnabled": false,
            "flareSolverrUrl": "127.0.0.1:8191/v1",
            "githubApiUrl": "https://api.github.local/",
            "githubToken": "gh-token-secret",
            "githubMirror": "https://ghfast.top/",
        }),
    )
    .await;
    assert_eq!(r2.status, 200);
    let d2 = &r2.json()["data"];
    assert_eq!(d2["proxyUrl"], "127.0.0.1:7891");
    assert_eq!(d2["proxyEnabled"], false);
    assert_eq!(d2["flareSolverrUrl"], "127.0.0.1:8191");
    assert_eq!(d2["flareSolverrEnabled"], true); // auto-enabled when new URL set and no explicit switch

    let stored2 = env.core.settings.get("library").await.unwrap().unwrap();
    assert_eq!(stored2["proxyUrl"], "http://127.0.0.1:7891");

    let net_json_path = env.core.paths.network_json_path();
    assert!(net_json_path.exists());
    let net_file: Value =
        serde_json::from_str(&std::fs::read_to_string(&net_json_path).unwrap()).unwrap();
    assert_eq!(net_file["github_api"], "https://api.github.local");
    assert_eq!(net_file["github_mirror"], "https://ghfast.top");
    assert_eq!(net_file["github_token"], "gh-token-secret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&net_json_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // Invalid proxy / flare URLs -> exact 400 messages.
    for bad in [
        "ftp://127.0.0.1:21",
        "http://127.0.0.1",
        "http://127.0.0.1:99999",
    ] {
        let rb = call_json(
            &env.app,
            Method::PUT,
            "/api/settings/network",
            Some(&env.admin_token),
            json!({"proxyUrl": bad}),
        )
        .await;
        assert_eq!(rb.status, 400, "proxy {bad} -> {:?}", rb.json());
        assert_eq!(
            rb.detail(),
            "代理地址需为 http(s):// 或 socks5:// 开头的有效地址"
        );
    }
    let rf = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({"flareSolverrUrl": "http://127.0.0.1"}),
    )
    .await;
    assert_eq!(rf.status, 400);
    assert_eq!(rf.detail(), "FlareSolverr 地址需为 http:// 开头的有效地址");

    // Invalid github mirror -> 400.
    let rm = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({"githubMirror": "https://evil.mirror.local"}),
    )
    .await;
    assert_eq!(rm.status, 400);
    assert_eq!(rm.detail(), "请选择列表中的 GitHub 加速镜像");

    // Clear proxy with "" -> disabled and empty.
    let rc = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({"proxyUrl": ""}),
    )
    .await;
    assert_eq!(rc.json()["data"]["proxyUrl"], "");
    assert_eq!(rc.json()["data"]["proxyEnabled"], false);
    assert_eq!(rc.json()["message"], "saved");
}

#[tokio::test]
async fn network_test_and_flare_test_local_mock_and_error_paths() {
    let env = make_env().await;

    // Empty proxy on both draft and stored -> 400.
    let t_empty = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/test",
        Some(&env.admin_token),
        json!({}),
    )
    .await;
    assert_eq!(t_empty.status, 400);
    assert_eq!(t_empty.detail(), "请先填写代理地址");

    // Unreachable proxy at 127.0.0.1:1 fails immediately without any external traffic.
    let t_refused = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/test",
        Some(&env.admin_token),
        json!({"proxyUrl": "http://127.0.0.1:1"}),
    )
    .await;
    assert_eq!(t_refused.status, 502);
    assert!(t_refused.detail().starts_with("代理测试失败："));

    // FlareSolverr not configured -> explicit 400 prompt.
    let f_empty = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/flare-test",
        Some(&env.admin_token),
        json!({}),
    )
    .await;
    assert_eq!(f_empty.status, 400);
    assert_eq!(f_empty.detail(), "请先填写 FlareSolverr 地址");

    // Local mock FlareSolverr HTTP server.
    let mock_app = axum::Router::new()
        .route(
            "/v1",
            any(|axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["cmd"], "sessions.list");
                axum::Json(json!({"status": "ok", "version": "3.5.0", "sessions": ["abc"]}))
            }),
        )
        .route(
            "/err/v1",
            any(|| async { axum::Json(json!({"status": "error", "message": "not supported"})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });
    let base = format!("http://{addr}");

    // Draft URL with trailing /v1 is normalized before ping.
    let f_ok = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/flare-test",
        Some(&env.admin_token),
        json!({"flareSolverrUrl": format!("{base}/v1")}),
    )
    .await;
    assert_eq!(f_ok.status, 200, "{:?}", f_ok.json());
    let fj = f_ok.json();
    assert_eq!(fj["data"]["ok"], true);
    assert_eq!(
        fj["data"]["flareSolverrUrl"],
        base.trim_start_matches("http://")
    );
    assert_eq!(fj["data"]["detail"]["version"], "3.5.0");
    assert_eq!(fj["data"]["detail"]["sessions"], json!(["abc"]));
    assert_eq!(fj["message"], "FlareSolverr 正常");

    let f_err = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/flare-test",
        Some(&env.admin_token),
        json!({"flareSolverrUrl": format!("{base}/err")}),
    )
    .await;
    assert_eq!(f_err.status, 502);
    assert!(
        f_err.detail().contains("FlareSolverr 失败：not supported"),
        "{:?}",
        f_err.json()
    );

    let f_dead = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/flare-test",
        Some(&env.admin_token),
        json!({"flareSolverrUrl": "http://127.0.0.1:1"}),
    )
    .await;
    assert_eq!(f_dead.status, 502);
    assert!(f_dead.detail().starts_with("FlareSolverr 测试失败："));

    handle.abort();
}

#[tokio::test]
async fn icon_libraries_routes_and_proxy_guards() {
    let env = make_env().await;

    let g0 = get(
        &env.app,
        "/api/settings/icon-libraries",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(g0.status, 200);
    let j0 = g0.json();
    assert_eq!(j0["urls"].as_array().unwrap().len(), 4);
    assert_eq!(j0["defaults"].as_array().unwrap().len(), 4);
    assert!(j0.get("data").is_none(), "icon-libraries uses bare JSON");

    // Bad URL fails whole save without partial write.
    let bad = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/icon-libraries",
        Some(&env.admin_token),
        json!({"urls": ["https://example.com/ok", "javascript:alert(1)"]}),
    )
    .await;
    assert_eq!(bad.status, 400);
    assert_eq!(
        bad.detail(),
        "图标库地址必须是 http 或 https 开头的完整链接"
    );
    let still_default = get(
        &env.app,
        "/api/settings/icon-libraries",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(still_default.json()["urls"].as_array().unwrap().len(), 4);

    // Explicit empty list means "no online icon libraries" (persisted as []).
    let put_empty = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/icon-libraries",
        Some(&env.admin_token),
        json!({"urls": []}),
    )
    .await;
    assert_eq!(put_empty.status, 200);
    assert_eq!(put_empty.json()["urls"], json!([]));
    let g1 = get(
        &env.app,
        "/api/settings/icon-libraries",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(g1.json()["urls"], json!([]));

    // Missing url query -> 422; invalid non-GitHub url -> 400; asset host allowlist 400; thumb ext check.
    let q_missing = get(
        &env.app,
        "/api/settings/icon-libraries/preview",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(q_missing.status, 422);
    assert_eq!(q_missing.detail(), "缺少必填参数：query.url");

    let pv_bad = get(
        &env.app,
        "/api/settings/icon-libraries/preview?url=https%3A%2F%2Fexample.com%2Frepo",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(pv_bad.status, 400);
    assert_eq!(pv_bad.detail(), "仅支持 GitHub 仓库或 JSON 清单在线预览");

    let asset_bad = get(
        &env.app,
        "/api/settings/icon-libraries/asset?url=http%3A%2F%2F127.0.0.1%3A1%2Fa.png",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(asset_bad.status, 400);
    assert_eq!(asset_bad.detail(), "不支持的图标地址");

    let thumb_bad = get(
        &env.app,
        "/api/settings/icon-libraries/thumb?repo=owner%2Frepo&path=readme.txt",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(thumb_bad.status, 400);
    assert_eq!(thumb_bad.detail(), "参数不合法");

    let info_bad = get(
        &env.app,
        "/api/settings/icon-libraries/info?url=not-a-repo",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(info_bad.status, 200);
    assert_eq!(info_bad.json(), json!({"description": ""}));
}

#[tokio::test]
async fn pg_db_settings_rbac_dsn_masking_test_and_backups_errors() {
    let env = make_env().await;
    for (prefix, setting_key, refused_hint, dsn_detail) in [
        (
            "/api/settings/resource-db",
            "resource_db",
            "连接被拒绝：请确认 Postgres 已启动且端口正确（色花常用 5435）",
            "请先启用并保存色花资源库连接",
        ),
        (
            "/api/settings/bitmagnet-db",
            "bitmagnet_db",
            "连接被拒绝：请确认 Bitmagnet Postgres 已启动且端口正确（默认 5432）",
            "请先启用并保存 Bitmagnet 连接",
        ),
    ] {
        let g0 = get(&env.app, prefix, Some(&env.user_token)).await;
        assert_eq!(g0.status, 200);
        assert_eq!(g0.json()["message"], "not_configured");
        assert_eq!(g0.json()["data"]["dsn"], "");
        assert_eq!(g0.json()["data"]["configured"], false);

        // PUT replaces whole object and returns full DSN + configured + updated_at.
        let p1 = call_json(
            &env.app,
            Method::PUT,
            prefix,
            Some(&env.admin_token),
            json!({"enabled": true, "dsn": "postgresql://u:topsecret@127.0.0.1:1/db", "note": "备注"}),
        )
        .await;
        assert_eq!(p1.status, 200);
        assert_eq!(p1.json()["message"], "saved");
        assert_eq!(p1.json()["data"]["configured"], true);
        assert_eq!(
            p1.json()["data"]["dsn"],
            "postgresql://u:topsecret@127.0.0.1:1/db"
        );
        let stored = env.core.settings.get(setting_key).await.unwrap().unwrap();
        assert_eq!(stored["note"], "备注");
        assert_eq!(stored.as_object().unwrap().len(), 3);

        let g_admin = get(&env.app, prefix, Some(&env.admin_token)).await;
        assert_eq!(
            g_admin.json()["data"]["dsn"],
            "postgresql://u:topsecret@127.0.0.1:1/db"
        );
        assert_eq!(g_admin.json()["message"], "configured");
        let g_user = get(&env.app, prefix, Some(&env.user_token)).await;
        assert_eq!(g_user.json()["data"]["dsn"], "");
        assert_eq!(g_user.json()["data"]["configured"], true);

        // DSN test: empty -> 400; refused 127.0.0.1:1 -> HTTP 200 Envelope(status=200, ok:false).
        let te = call_json(
            &env.app,
            Method::POST,
            &format!("{prefix}/test"),
            Some(&env.admin_token),
            json!({"dsn": "  "}),
        )
        .await;
        assert_eq!(te.status, 400);
        assert_eq!(te.detail(), "请填写连接信息");

        let tr = call_json(
            &env.app,
            Method::POST,
            &format!("{prefix}/test"),
            Some(&env.admin_token),
            json!({"dsn": "postgresql://u:topsecret@127.0.0.1:1/db"}),
        )
        .await;
        assert_eq!(tr.status, 200);
        let trj = tr.json();
        assert_eq!(trj["status"], 200);
        assert_eq!(trj["data"]["ok"], false);
        assert_eq!(trj["message"], refused_hint);
        assert!(!trj["message"].as_str().unwrap_or("").contains("topsecret"));

        // Empty backup list & idle progress (admin only, Envelope shell).
        let bl = get(
            &env.app,
            &format!("{prefix}/backups"),
            Some(&env.admin_token),
        )
        .await;
        assert_eq!(bl.status, 200);
        assert_eq!(bl.json()["data"], json!({"items": []}));
        assert_eq!(bl.json()["message"], "ok");
        let bp = get(
            &env.app,
            &format!("{prefix}/backups/progress"),
            Some(&env.admin_token),
        )
        .await;
        assert_eq!(
            bp.json()["data"],
            json!({"action": null, "percent": 0, "message": "", "running": false})
        );

        // Bad import filename paths.
        for fname in ["../evil.zip", "foo/bar.zip", ".hidden.zip"] {
            let r = call_json(
                &env.app,
                Method::POST,
                &format!("{prefix}/backups/import"),
                Some(&env.admin_token),
                json!({"filename": fname}),
            )
            .await;
            assert_eq!(r.status, 400, "{fname} -> {:?}", r.json());
            assert_eq!(r.detail(), "无效的备份文件名");
        }
        let r_empty_name = call_json(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/import"),
            Some(&env.admin_token),
            json!({"filename": ""}),
        )
        .await;
        assert_eq!(r_empty_name.status, 422);
        let r_missing = call_json(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/import"),
            Some(&env.admin_token),
            json!({"filename": "missing.zip"}),
        )
        .await;
        assert_eq!(r_missing.status, 400);
        assert_eq!(r_missing.detail(), "备份文件不存在");

        // Upload-import via multipart field `file`: wrong kind & bad zip & too small.
        let kind_root = backups_dir(&env.core).join(prefix.trim_start_matches("/api/settings/"));
        std::fs::create_dir_all(&kind_root).unwrap();
        let canonical_zip = kind_root
            .join("resource-db.zip")
            .with_file_name(format!("{}.zip", prefix.rsplit('/').next().unwrap()));
        std::fs::write(&canonical_zip, b"ORIGINAL").unwrap();

        let boundary = "BNDRY123";
        let ct = format!("multipart/form-data; boundary={boundary}");
        let tiny = multipart_body(boundary, &[("file", Some("a.zip"), b"small")]);
        let up_small = call(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/upload-import"),
            Some(&env.admin_token),
            Some(&ct),
            tiny,
        )
        .await;
        assert_eq!(up_small.status, 400);
        assert_eq!(up_small.detail(), "上传文件过小，不是有效备份");

        // Multipart field named wrong -> 422 missing file.
        let wrong_field = multipart_body(boundary, &[("upload", Some("a.zip"), b"small")]);
        let up_wf = call(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/upload-import"),
            Some(&env.admin_token),
            Some(&ct),
            wrong_field,
        )
        .await;
        assert_eq!(up_wf.status, 422);

        // Pre-existing canonical zip preserved and no leftover partial uploads.
        assert_eq!(std::fs::read(&canonical_zip).unwrap(), b"ORIGINAL");
        for e in std::fs::read_dir(&kind_root).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            assert!(
                !n.starts_with(".upload_") && !n.ends_with(".partial.zip"),
                "leftover {n}"
            );
        }

        // Unconfigured DSN branch for the other kind detail checks via clearing setting:
        env.core
            .settings
            .put(
                setting_key,
                json!({"enabled": false, "dsn": "", "note": ""}),
            )
            .await
            .unwrap();
        let ex = call_json(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/export"),
            Some(&env.admin_token),
            json!({}),
        )
        .await;
        assert_eq!(ex.status, 500);
        assert_eq!(ex.detail(), format!("导出失败：400: {dsn_detail}"));
        let im = call_json(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/import"),
            Some(&env.admin_token),
            json!({"filename": "x.zip"}),
        )
        .await;
        assert_eq!(im.status, 500);
        assert_eq!(im.detail(), format!("导入失败：400: {dsn_detail}"));
        // upload-import calls _dsn_or_400 outside try -> plain 400 with dsn_required_detail.
        let up = multipart_body(boundary, &[("file", Some("a.zip"), b"small")]);
        let udsn = call(
            &env.app,
            Method::POST,
            &format!("{prefix}/backups/upload-import"),
            Some(&env.admin_token),
            Some(&ct),
            up,
        )
        .await;
        assert_eq!(udsn.status, 400);
        assert_eq!(udsn.detail(), dsn_detail);
    }
}

#[tokio::test]
async fn upload_import_kind_mismatch_via_multipart() {
    let env = make_env().await;
    let prefix = "/api/settings/resource-db";
    call_json(
        &env.app,
        Method::PUT,
        prefix,
        Some(&env.admin_token),
        json!({
            "enabled": true, "dsn": "postgresql://u:p@127.0.0.1:1/db", "note": ""
        }),
    )
    .await;

    // Build a small valid zip in memory with bitmagnet kind.
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    w.start_file("manifest.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    use std::io::Write;
    let manifest = json!({"kind": "bitmagnet-db", "version": 1, "format": "copy-binary-zip-v1", "tables": [{"name": "torrents"}]});
    w.write_all(serde_json::to_vec(&manifest).unwrap().as_slice())
        .unwrap();
    let zip_bytes = w.finish().unwrap().into_inner();

    let boundary = "KINDMISMATCH";
    let body = multipart_body(boundary, &[("file", Some("bm.zip"), &zip_bytes)]);
    let ct = format!("multipart/form-data; boundary={boundary}");
    let r = call(
        &env.app,
        Method::POST,
        &format!("{prefix}/backups/upload-import"),
        Some(&env.admin_token),
        Some(&ct),
        body,
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(
        r.detail(),
        "备份类型不匹配：文件是 bitmagnet-db，当前是 resource-db"
    );
}

#[tokio::test]
async fn services_crud_probe_and_app_cards() {
    let env = make_env().await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Closed port: bind a second listener then drop it to get a currently unbound port.
    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let create = call_json(
        &env.app,
        Method::POST,
        "/api/admin/services",
        Some(&env.admin_token),
        json!({
            "name": "Open NAS Service", "category": "media", "host": "127.0.0.1", "port": port,
            "username": "u1", "password": "pw1", "api_key": "ak1", "database": "db1",
            "section": "nas", "notes": "hello", "endpoints": {"web": "/ui"}, "ui": {"color": "blue"}
        }),
    )
    .await;
    assert_eq!(create.status, 200, "{:?}", create.json());
    assert_eq!(create.json()["created"], true);
    let sid = create.json()["id"].as_str().unwrap().to_string();
    assert_eq!(sid, "open-nas-service");

    // Public admin list filters out credentials.
    let adm_list = get(&env.app, "/api/admin/services", Some(&env.admin_token)).await;
    assert_eq!(adm_list.status, 200);
    let items = adm_list.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["categoryLabel"], "媒体服务");
    assert!(items[0].get("password").is_none());
    assert!(items[0].get("username").is_none());
    assert!(items[0].get("api_key").is_none());
    assert!(items[0].get("database").is_none());

    // Admin list categories/sourceKinds metadata.
    let aj = adm_list.json();
    assert_eq!(aj["categories"].as_array().unwrap().len(), 8);
    assert_eq!(
        aj["sourceKinds"],
        json!([{"key": "shortdrama", "label": "短剧源"}])
    );

    // Shortdrama source via same store is readable in services.json with exact snake_case keys.
    let sd = call_json(
        &env.app,
        Method::POST,
        "/api/admin/services",
        Some(&env.admin_token),
        json!({
            "name": "短剧源A", "category": "source", "source_kind": "shortdrama",
            "api_base": format!("http://127.0.0.1:{closed_port}"), "enabled": true,
            "ui": {"badge": "HD"}
        }),
    )
    .await;
    assert_eq!(sd.status, 200, "{:?}", sd.json());
    let raw_services: Value = serde_json::from_str(
        &std::fs::read_to_string(env.core.paths.rexhub_data_dir.join("services.json")).unwrap(),
    )
    .unwrap();
    let sd_row = raw_services
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["source_kind"] == "shortdrama")
        .unwrap();
    assert_eq!(sd_row["category"], "source");
    assert_eq!(sd_row["enabled"], true);
    assert_eq!(
        sd_row["api_base"],
        format!("http://127.0.0.1:{closed_port}")
    );

    // Probe target: open TCP vs closed TCP, and HTTP body check via probe endpoint.
    let p_open = call_json(
        &env.app,
        Method::POST,
        "/api/admin/services/probe",
        Some(&env.admin_token),
        json!({"host": "127.0.0.1", "port": port}),
    )
    .await;
    assert_eq!(p_open.status, 200);
    assert_eq!(p_open.json()["online"], true);
    assert!(p_open.json()["latency"].as_i64().is_some());

    let p_closed = call_json(
        &env.app,
        Method::POST,
        "/api/admin/services/probe",
        Some(&env.admin_token),
        json!({"host": "127.0.0.1", "port": closed_port}),
    )
    .await;
    assert_eq!(p_closed.json()["online"], false);
    assert_eq!(p_closed.json()["latency"], Value::Null);

    // GET /api/services cards: all ServiceCard fields present, credentials excluded, bare JSON.
    let cards = get(&env.app, "/api/services", Some(&env.user_token)).await;
    assert_eq!(cards.status, 200);
    let cj = cards.json();
    let carr = cj["items"].as_array().unwrap();
    assert_eq!(carr.len(), 2);
    let open_card = carr.iter().find(|c| c["id"] == sid).unwrap();
    for k in [
        "id",
        "name",
        "category",
        "categoryLabel",
        "section",
        "host",
        "port",
        "url",
        "api_base",
        "source_kind",
        "protocol",
        "enabled",
        "ui",
        "notes",
        "online",
        "latency",
    ] {
        assert!(
            open_card.get(k).is_some(),
            "ServiceCard missing {k}: {open_card}"
        );
    }
    assert_eq!(open_card["online"], true);
    assert!(open_card["latency"].is_i64());
    assert!(open_card.get("password").is_none());

    // Delete existing -> {"ok": true}, delete again -> 404 "服务不存在".
    let d1 = call(
        &env.app,
        Method::DELETE,
        &format!("/api/admin/services/{sid}"),
        Some(&env.admin_token),
        None,
        vec![],
    )
    .await;
    assert_eq!(d1.status, 200);
    assert_eq!(d1.json(), json!({"ok": true}));
    let d2 = call(
        &env.app,
        Method::DELETE,
        &format!("/api/admin/services/{sid}"),
        Some(&env.admin_token),
        None,
        vec![],
    )
    .await;
    assert_eq!(d2.status, 404);
    assert_eq!(d2.detail(), "服务不存在");

    drop(listener);
}
