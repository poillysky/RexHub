use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use rexhub_core::{AppPaths, CoreState};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn test_state() -> (tempfile::TempDir, CoreState, String) {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::for_test(tmp.path()).with_mut(|p| {
        let repo_server = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        p.maps_dir = repo_server.join("maps");
        p.config_dir = repo_server.join("config");
    });
    let state = CoreState::init_with_paths(paths).await.unwrap();
    let pw = rexhub_core::auth::AuthService::hash_password("Passw0rd!")
        .await
        .unwrap();
    let now = rexhub_core::auth::AuthService::now_utc_sql();
    let exp = rexhub_core::auth::AuthService::add_days_sql(30);
    sqlx::query(
        "INSERT INTO users(id,username,password_hash,is_admin,created_at) VALUES(1,'admin',?,1,?), (2,'user',?,0,?)",
    )
    .bind(&pw)
    .bind(&now)
    .bind(&pw)
    .bind(&now)
    .execute(&state.sqlite)
    .await
    .unwrap();
    sqlx::query("INSERT INTO sessions(user_id,token_hash,expires_at) VALUES(1,?,?)")
        .bind(rexhub_core::auth::AuthService::hash_token_hex(
            "admin-session",
        ))
        .bind(&exp)
        .execute(&state.sqlite)
        .await
        .unwrap();
    (tmp, state, "admin-session".to_string())
}

fn sample_url(path: &str) -> String {
    let mut s = path.to_string();
    for seg in path.split('/') {
        if seg.starts_with('{') && seg.ends_with('}') {
            let key = &seg[1..seg.len() - 1];
            let val = if key.contains("id") || key.contains("cid") {
                "1"
            } else {
                "test"
            };
            s = s.replace(seg, val);
        }
    }
    s
}

#[tokio::test]
async fn health_and_mcp_guide_and_fallback_behave() {
    let (_tmp, state, token) = test_state().await;
    let app = rexhub_server::build_app(state);

    let r = app
        .clone()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let b = to_bytes(r.into_body(), 65536).await.unwrap();
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["ok"], json!(true));
    assert_eq!(v["service"], json!("rexhub-api"));
    assert_eq!(v["phase"], json!("search"));

    // 未登录访问 guide 必须 401 而非被 /api/mcp 挂载吞掉
    let r = app
        .clone()
        .oneshot(Request::get("/api/mcp/guide").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let r = app
        .clone()
        .oneshot(
            Request::get("/api/mcp/guide")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let b = to_bytes(r.into_body(), 8 * 1024 * 1024).await.unwrap();
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["data"]["tools"].as_array().unwrap().len(), 23);

    // 未知路由自定义 404
    let r = app
        .clone()
        .oneshot(
            Request::get("/api/definitely-not-a-route")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let b = to_bytes(r.into_body(), 65536).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&b).unwrap(),
        json!({"detail":"Not Found"})
    );

    // 尾斜杠重定向 307
    let r = app
        .oneshot(
            Request::get("/api/auth/status/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::TEMPORARY_REDIRECT);
}

#[tokio::test]
async fn every_manifest_api_route_is_mounted_and_hits_business_handler() {
    let (_tmp, state, token) = test_state().await;
    let app = rexhub_server::build_app(state);
    let raw = include_str!("../../../contract/routes_manifest.json");
    let parsed: Value = serde_json::from_str(raw).unwrap();
    let routes = parsed
        .as_array()
        .or_else(|| parsed.get("routes").and_then(Value::as_array))
        .unwrap();

    let mut missed = Vec::new();
    for item in routes {
        let method_str = item["method"].as_str().unwrap_or("GET");
        let path = item["path"].as_str().unwrap();
        let method = axum::http::Method::from_bytes(method_str.as_bytes()).unwrap();
        let url = sample_url(path);
        let has_body = item["has_request_body"].as_bool().unwrap_or(false);
        let mut builder = Request::builder()
            .method(method)
            .uri(&url)
            .header("authorization", format!("Bearer {token}"));
        let body = if has_body {
            builder = builder.header("content-type", "application/json");
            Body::from("{}")
        } else {
            Body::empty()
        };
        let fut = app.clone().oneshot(builder.body(body).unwrap());
        let resp = match tokio::time::timeout(std::time::Duration::from_secs(5), fut).await {
            Ok(r) => r.unwrap(),
            Err(_) => {
                missed.push(format!("{method_str} {path} -> TIMEOUT(5s)"));
                continue;
            }
        };
        let status = resp.status();
        let b = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        // 路由未注册时落到自定义 fallback（404 {"detail":"Not Found"}）
        let is_router_fallback = status == StatusCode::NOT_FOUND
            && serde_json::from_slice::<Value>(&b)
                .map(|v| v == json!({"detail": "Not Found"}))
                .unwrap_or(false);
        if is_router_fallback || status == StatusCode::METHOD_NOT_ALLOWED {
            missed.push(format!("{method_str} {path} -> {status}"));
        }
    }
    assert!(
        missed.is_empty(),
        "unmounted or shadowed routes: {missed:?}"
    );
}

#[tokio::test]
async fn api_token_scope_expiry_and_admin_guard() {
    let (_tmp, state, _token) = test_state().await;
    let exp = rexhub_core::auth::AuthService::add_days_sql(90);
    let expired = "2000-01-01 00:00:00";
    let read_raw = "rxh_read_token_0123456789abcdef";
    let full_raw = "rxh_full_token_0123456789abcdef";
    let expired_raw = "rxh_expired_token_0123456789abcdef";
    for (name, raw, scope, expires_at) in [
        ("read", read_raw, "read", exp.as_str()),
        ("full", full_raw, "full", exp.as_str()),
        ("expired", expired_raw, "full", expired),
    ] {
        sqlx::query(
            "INSERT INTO api_tokens(user_id,name,token_hash,token_prefix,scope,expires_at) VALUES(1,?,?,?,?,?)",
        )
        .bind(name)
        .bind(rexhub_core::auth::AuthService::hash_token_hex(raw))
        .bind(&raw[..10])
        .bind(scope)
        .bind(expires_at)
        .execute(&state.sqlite)
        .await
        .unwrap();
    }
    let app = rexhub_server::build_app(state);

    // 只读令牌可以读取普通接口，但管理员接口 403
    let r = app
        .clone()
        .oneshot(
            Request::get("/api/auth/me")
                .header("authorization", format!("Bearer {read_raw}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = app
        .clone()
        .oneshot(
            Request::get("/api/auth/users")
                .header("authorization", format!("Bearer {read_raw}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // 只读令牌禁止非安全方法（中间件 403）
    let r = app
        .clone()
        .oneshot(
            Request::post("/api/auth/api-tokens")
                .header("authorization", format!("Bearer {read_raw}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name":"x"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // 完整权限令牌可以访问管理员接口
    let r = app
        .clone()
        .oneshot(
            Request::get("/api/auth/users")
                .header("authorization", format!("Bearer {full_raw}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 过期令牌 401
    let r = app
        .clone()
        .oneshot(
            Request::get("/api/auth/me")
                .header("authorization", format!("Bearer {expired_raw}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // 修改密码吊销该用户全部 API 令牌
    let r = app
        .clone()
        .oneshot(
            Request::post("/api/auth/password")
                .header("authorization", "Bearer admin-session")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"current_password":"Passw0rd!","new_password":"Passw0rd!2"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = app
        .oneshot(
            Request::get("/api/auth/me")
                .header("authorization", format!("Bearer {full_raw}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}
