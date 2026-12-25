mod common;

use std::collections::BTreeSet;

use axum::http::Method;
use serde_json::{Value, json};

use common::{call, call_json, get, make_env};

const EXPECTED_35: &[(Method, &str)] = &[
    (Method::GET, "/api/settings/tmdb"),
    (Method::PUT, "/api/settings/tmdb"),
    (Method::POST, "/api/settings/tmdb/test"),
    (Method::GET, "/api/settings/network"),
    (Method::PUT, "/api/settings/network"),
    (Method::POST, "/api/settings/network/test"),
    (Method::POST, "/api/settings/network/flare-test"),
    (Method::GET, "/api/settings/icon-libraries"),
    (Method::PUT, "/api/settings/icon-libraries"),
    (Method::GET, "/api/settings/icon-libraries/preview"),
    (Method::GET, "/api/settings/icon-libraries/thumb"),
    (Method::GET, "/api/settings/icon-libraries/asset"),
    (Method::GET, "/api/settings/icon-libraries/cover"),
    (Method::GET, "/api/settings/icon-libraries/info"),
    (Method::GET, "/api/settings/resource-db"),
    (Method::PUT, "/api/settings/resource-db"),
    (Method::POST, "/api/settings/resource-db/test"),
    (Method::GET, "/api/settings/resource-db/backups"),
    (Method::GET, "/api/settings/resource-db/backups/progress"),
    (Method::POST, "/api/settings/resource-db/backups/export"),
    (Method::POST, "/api/settings/resource-db/backups/import"),
    (
        Method::POST,
        "/api/settings/resource-db/backups/upload-import",
    ),
    (Method::GET, "/api/settings/bitmagnet-db"),
    (Method::PUT, "/api/settings/bitmagnet-db"),
    (Method::POST, "/api/settings/bitmagnet-db/test"),
    (Method::GET, "/api/settings/bitmagnet-db/backups"),
    (Method::GET, "/api/settings/bitmagnet-db/backups/progress"),
    (Method::POST, "/api/settings/bitmagnet-db/backups/export"),
    (Method::POST, "/api/settings/bitmagnet-db/backups/import"),
    (
        Method::POST,
        "/api/settings/bitmagnet-db/backups/upload-import",
    ),
    (Method::GET, "/api/admin/services"),
    (Method::POST, "/api/admin/services"),
    (Method::POST, "/api/admin/services/probe"),
    (Method::DELETE, "/api/admin/services/{service_id}"),
    (Method::GET, "/api/services"),
];

#[tokio::test]
async fn contract_manifest_and_router_have_exactly_35_routes() {
    assert_eq!(EXPECTED_35.len(), 35);
    let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contract/routes_manifest.json");
    let raw = std::fs::read_to_string(&manifest_path).unwrap();
    let manifest: Value = serde_json::from_str(&raw).unwrap();
    let routes = manifest["routes"].as_array().unwrap();

    let mut from_manifest: BTreeSet<(String, String)> = BTreeSet::new();
    for r in routes {
        let path = r["path"].as_str().unwrap_or("");
        let method = r["method"].as_str().unwrap_or("");
        let belongs = path == "/api/settings/tmdb"
            || path == "/api/settings/tmdb/test"
            || path == "/api/settings/network"
            || path == "/api/settings/network/test"
            || path == "/api/settings/network/flare-test"
            || path == "/api/settings/icon-libraries"
            || path.starts_with("/api/settings/icon-libraries/")
            || path.starts_with("/api/settings/resource-db")
            || path.starts_with("/api/settings/bitmagnet-db")
            || path.starts_with("/api/admin/services")
            || path == "/api/services";
        if belongs {
            from_manifest.insert((method.to_string(), path.to_string()));
        }
    }
    assert_eq!(
        from_manifest.len(),
        35,
        "manifest subset must be 35: {from_manifest:?}"
    );

    let expected_set: BTreeSet<(String, String)> = EXPECTED_35
        .iter()
        .map(|(m, p)| (m.as_str().to_string(), p.to_string()))
        .collect();
    assert_eq!(from_manifest, expected_set);

    let env = make_env().await;
    for (m, template) in EXPECTED_35 {
        let concrete = template.replace("{service_id}", "probe-nonexistent-id");
        let body = if concrete.ends_with("/upload-import") {
            vec![]
        } else {
            b"{}".to_vec()
        };
        let ct = if concrete.ends_with("/upload-import") {
            Some("multipart/form-data; boundary=none")
        } else {
            Some("application/json")
        };
        let resp = call(&env.app, m.clone(), &concrete, None, ct, body).await;
        assert_ne!(
            resp.status, 404,
            "route not registered: {m} {template} -> {}",
            resp.status
        );
        assert_ne!(
            resp.status, 405,
            "method not registered on route: {m} {template} -> {}",
            resp.status
        );
    }

    // Endpoints belonging to other crates must NOT be present here.
    assert_eq!(
        get(&env.app, "/api/services/some-id/media", None)
            .await
            .status,
        404
    );
    assert_eq!(get(&env.app, "/api/settings/p115", None).await.status, 404);
    assert_eq!(
        get(&env.app, "/api/settings/p115/status", None)
            .await
            .status,
        404
    );
    assert_eq!(
        call(
            &env.app,
            Method::POST,
            "/api/settings/p115/folders",
            None,
            Some("application/json"),
            b"{}".to_vec(),
        )
        .await
        .status,
        404
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthKind {
    Public,
    User401,     // require_user: 401 "未登录", any user ok
    RoutesAdmin, // require_admin from auth/routes.py: 401 "未登录", 403 "需要管理员权限"
    GuardUser,   // auth_guard.require_session: 401 "登录已过期，请重新登录"
    GuardAdmin,  // auth_guard.require_admin: 401 "登录已过期，请重新登录", 403 "需要管理员权限"
}

#[tokio::test]
async fn rbac_matrix_across_all_35_routes() {
    let env = make_env().await;
    let mut specs = Vec::new();
    for (m, p) in EXPECTED_35 {
        let kind = match (m.as_str(), *p) {
            ("GET", "/api/settings/tmdb") => AuthKind::Public,
            ("PUT", "/api/settings/tmdb") | ("POST", "/api/settings/tmdb/test") => {
                AuthKind::User401
            }
            ("GET", "/api/settings/network") => AuthKind::User401,
            ("GET", "/api/settings/resource-db") | ("GET", "/api/settings/bitmagnet-db") => {
                AuthKind::User401
            }
            ("GET", "/api/settings/icon-libraries") => AuthKind::GuardUser,
            ("GET", "/api/services") => AuthKind::GuardUser,
            ("GET", p) if p.starts_with("/api/settings/icon-libraries/") => AuthKind::GuardUser,
            ("PUT", "/api/settings/icon-libraries") => AuthKind::GuardAdmin,
            ("PUT", "/api/settings/network")
            | ("POST", "/api/settings/network/test")
            | ("POST", "/api/settings/network/flare-test") => AuthKind::RoutesAdmin,
            (_, p) if p.starts_with("/api/admin/services") => AuthKind::RoutesAdmin,
            (_, p)
                if p.starts_with("/api/settings/resource-db")
                    || p.starts_with("/api/settings/bitmagnet-db") =>
            {
                AuthKind::RoutesAdmin
            }
            _ => panic!("unclassified {m} {p}"),
        };
        specs.push((m.clone(), p.to_string(), kind));
    }

    for (method, template, kind) in &specs {
        let uri = template.replace("{service_id}", "missing-service");
        let body = if uri.ends_with("/backups/import") {
            json!({"filename": "missing.zip"})
        } else {
            json!({})
        };

        // Anonymous
        let anon = call_json(&env.app, method.clone(), &uri, None, body.clone()).await;
        if *kind == AuthKind::Public {
            assert_eq!(anon.status, 200, "{method} {uri} public GET");
        } else {
            let expected_detail = match kind {
                AuthKind::User401 | AuthKind::RoutesAdmin => "未登录",
                AuthKind::GuardUser | AuthKind::GuardAdmin => "登录已过期，请重新登录",
                AuthKind::Public => unreachable!(),
            };
            assert_eq!(
                anon.status,
                401,
                "{method} {uri} anon -> {} body={:?}",
                anon.status,
                anon.json()
            );
            assert_eq!(anon.detail(), expected_detail, "{method} {uri} anon detail");
        }

        // Regular user
        let normal = call_json(
            &env.app,
            method.clone(),
            &uri,
            Some(&env.user_token),
            body.clone(),
        )
        .await;
        let user_forbidden = matches!(kind, AuthKind::RoutesAdmin | AuthKind::GuardAdmin);
        if user_forbidden {
            assert_eq!(
                normal.status,
                403,
                "{method} {uri} normal -> {:?}",
                normal.json()
            );
            assert_eq!(normal.detail(), "需要管理员权限");
        } else {
            assert_ne!(
                normal.status,
                401,
                "{method} {uri} normal 401: {:?}",
                normal.json()
            );
            assert_ne!(
                normal.status,
                403,
                "{method} {uri} normal 403: {:?}",
                normal.json()
            );
        }

        // Admin: must pass authentication/authorization (never 401 or 403).
        let admin = call_json(&env.app, method.clone(), &uri, Some(&env.admin_token), body).await;
        assert_ne!(admin.status, 401, "{method} {uri} admin 401");
        assert_ne!(admin.status, 403, "{method} {uri} admin 403");
    }
}

#[tokio::test]
async fn tmdb_public_hint_and_merge_rules() {
    let env = make_env().await;
    let r0 = get(&env.app, "/api/settings/tmdb", None).await;
    assert_eq!(r0.status, 200);
    let j0 = r0.json();
    assert_eq!(j0["status"], 200);
    assert_eq!(j0["message"], "not_configured");
    assert_eq!(j0["data"]["apiKeyHint"], "");
    assert_eq!(j0["data"]["fromEnv"], false);

    env.core
        .settings
        .put("tmdb", json!({"api_key": "123456789012345", "legacy": 1}))
        .await
        .unwrap();
    let r1 = get(&env.app, "/api/settings/tmdb", Some(&env.user_token)).await;
    assert_eq!(r1.json()["data"]["apiKeyHint"], "1234…2345");
    assert_eq!(r1.json()["message"], "configured");

    // PUT is require_user (normal user allowed), empty submission preserves existing key.
    let put1 = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/tmdb",
        Some(&env.user_token),
        json!({"apiKey": "   "}),
    )
    .await;
    assert_eq!(put1.status, 200);
    assert_eq!(put1.json()["message"], "saved");
    assert_eq!(put1.json()["data"]["apiKeyHint"], "1234…2345");
    assert!(put1.json()["data"]["updated_at"].is_string());
    assert!(put1.json()["data"].get("apiKey").is_none());
    let stored = env.core.settings.get("tmdb").await.unwrap().unwrap();
    assert_eq!(stored, json!({"apiKey": "123456789012345"}));

    let put2 = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/tmdb",
        Some(&env.user_token),
        json!({"apiKey": "abcdefghijklmno"}),
    )
    .await;
    assert_eq!(put2.json()["data"]["apiKeyHint"], "abcd…lmno");

    // tmdb/test missing key -> 400; normal user allowed (only body key empty and stored empty check).
    env.core.settings.put("tmdb", json!({})).await.unwrap();
    let t0 = call_json(
        &env.app,
        Method::POST,
        "/api/settings/tmdb/test",
        Some(&env.user_token),
        json!({}),
    )
    .await;
    assert_eq!(t0.status, 400);
    assert_eq!(t0.detail(), "请先填写 TMDB API Key");
}
