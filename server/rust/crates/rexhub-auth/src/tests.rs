use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use rexhub_core::{AppPaths, CoreState};
use serde_json::{Value, json};
use sqlx::Row;
use tower::ServiceExt;

use super::router;

struct TestApp {
    _dir: tempfile::TempDir,
    state: CoreState,
    app: Router,
}

async fn new_app() -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = CoreState::init_with_paths(AppPaths::for_test(dir.path()))
        .await
        .expect("init core state");
    let app = router(state.clone());
    TestApp {
        _dir: dir,
        state,
        app,
    }
}

struct HttpReply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl HttpReply {
    fn detail(&self) -> &str {
        self.body["detail"].as_str().unwrap_or("")
    }

    fn set_cookies(&self) -> Vec<&str> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect()
    }

    fn token(&self) -> String {
        self.body["data"]["token"]
            .as_str()
            .expect("token in response")
            .to_string()
    }
}

async fn send_full(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
    peer: Option<SocketAddr>,
) -> HttpReply {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let mut req = builder.body(body).expect("request");
    if let Some(addr) = peer {
        req.extensions_mut().insert(ConnectInfo(addr));
    }
    let resp = app.clone().oneshot(req).await.expect("router oneshot");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .expect("body bytes");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("json response body")
    };
    HttpReply {
        status,
        headers,
        body: value,
    }
}

async fn post(
    app: &Router,
    uri: &str,
    body: Value,
    headers: &[(&str, &str)],
    peer: Option<SocketAddr>,
) -> HttpReply {
    send_full(app, Method::POST, uri, Some(body), headers, peer).await
}

async fn get(app: &Router, uri: &str, headers: &[(&str, &str)]) -> HttpReply {
    send_full(app, Method::GET, uri, None, headers, None).await
}

fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3])), port)
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn assert_no_secrets(v: &Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                assert_ne!(k, "password_hash", "leaked password_hash in {v}");
                assert_ne!(k, "token_hash", "leaked token_hash in {v}");
                assert_ne!(k, "token_hash_hex", "leaked token hash in {v}");
                assert_no_secrets(val);
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_no_secrets(item);
            }
        }
        _ => {}
    }
}

fn user_keys(v: &Value) -> HashSet<&str> {
    v.as_object()
        .expect("user object")
        .keys()
        .map(String::as_str)
        .collect()
}

async fn register_admin(app: &Router) -> (String, i64) {
    let r = post(
        app,
        "/api/auth/register",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[],
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "register: {:?}", r.body);
    assert_eq!(r.body["status"], 201);
    assert_eq!(r.body["message"], "registered");
    let uid = r.body["data"]["id"].as_i64().unwrap();
    (r.token(), uid)
}

#[tokio::test]
async fn status_register_login_and_cookie_attributes() {
    let t = new_app().await;

    let st = get(&t.app, "/api/auth/status", &[]).await;
    assert_eq!(st.status, StatusCode::OK);
    assert_eq!(
        st.body,
        json!({"data": {"has_users": false}, "message": "ok", "status": 200})
    );

    // 无账号时登录失败
    let no_user_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[],
        None,
    )
    .await;
    assert_eq!(no_user_login.status, StatusCode::UNAUTHORIZED);
    assert_eq!(no_user_login.detail(), "用户名或密码错误");

    // Pydantic 字段约束 -> 422（在限流与业务校验之前）
    let empty_name = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "", "password": "password123"}),
        &[],
        Some(addr([127, 0, 0, 1], 10001)),
    )
    .await;
    assert_eq!(empty_name.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        empty_name.detail(),
        "String should have at least 1 character"
    );

    let long_pw = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "admin", "password": "x".repeat(129)}),
        &[],
        Some(addr([127, 0, 0, 1], 10001)),
    )
    .await;
    assert_eq!(long_pw.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        long_pw.detail(),
        "String should have at most 128 characters"
    );

    // store.validate_password -> 400（用户名 3 位限制与密码 8 位限制）
    let bad_name = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "ab", "password": "password123"}),
        &[],
        Some(addr([127, 0, 0, 1], 10001)),
    )
    .await;
    assert_eq!(bad_name.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_name.detail(), "用户名须为 3–32 位字母/数字/下划线");

    let short_pw = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "admin", "password": "short"}),
        &[],
        Some(addr([127, 0, 0, 1], 10001)),
    )
    .await;
    assert_eq!(short_pw.status, StatusCode::BAD_REQUEST);
    assert_eq!(short_pw.detail(), "密码须为 8–128 位");

    // 首次创建管理员：HTTP 201 + body status 201 + Cookie（https via X-Forwarded-Proto）
    let reg = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "Admin", "password": "admin-pass-123"}),
        &[("X-Forwarded-Proto", "https, http")],
        Some(addr([10, 0, 0, 8], 12345)),
    )
    .await;
    assert_eq!(reg.status, StatusCode::CREATED);
    assert_eq!(reg.body["status"], 201);
    assert_eq!(reg.body["message"], "registered");
    assert_eq!(reg.body["data"]["username"], "Admin");
    assert_eq!(reg.body["data"]["is_admin"], true);
    assert!(reg.body["data"]["created_at"].is_string());
    assert_eq!(user_keys(&reg.body["data"]).len(), 5);
    assert_no_secrets(&reg.body);
    let reg_token = reg.token();
    assert_eq!(
        reg.set_cookies(),
        vec![format!(
            "sns_session={reg_token}; HttpOnly; Max-Age=2592000; Path=/; SameSite=lax; Secure"
        )]
    );

    // 会话过期时间 30 天（YYYY-MM-DD HH:MM:SS 格式）
    let exp: String = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE token_hash = ?")
        .bind(t.state.auth.hash_token(&reg_token))
        .fetch_one(&t.state.sqlite)
        .await
        .unwrap();
    assert_eq!(exp.len(), 19);
    assert_eq!(exp.as_bytes()[4], b'-');
    assert_eq!(exp.as_bytes()[13], b':');

    // 已初始化后禁止再注册
    let again = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "other", "password": "password123"}),
        &[],
        None,
    )
    .await;
    assert_eq!(again.status, StatusCode::FORBIDDEN);
    assert_eq!(again.detail(), "系统已初始化，请使用账号登录");

    let st2 = get(&t.app, "/api/auth/status", &[]).await;
    assert_eq!(st2.body["data"]["has_users"], true);

    // 大小写不敏感登录 + 非 Secure Cookie（x-forwarded-proto 首段为 http）
    let bad_pw = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "wrong-password"}),
        &[],
        Some(addr([10, 0, 0, 8], 12345)),
    )
    .await;
    assert_eq!(bad_pw.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bad_pw.detail(), "用户名或密码错误");

    let login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "  ADMIN  ", "password": "admin-pass-123"}),
        &[("X-Forwarded-Proto", "http, https")],
        Some(addr([10, 0, 0, 8], 12345)),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK);
    assert_eq!(login.body["status"], 200);
    assert_eq!(login.body["message"], "ok");
    assert_eq!(login.body["data"]["username"], "Admin");
    assert_no_secrets(&login.body);
    let login_token = login.token();
    assert_eq!(
        login.set_cookies(),
        vec![format!(
            "sns_session={login_token}; HttpOnly; Max-Age=2592000; Path=/; SameSite=lax"
        )]
    );

    // 无 X-Forwarded-Proto 且 uri 非 https -> 非 Secure
    let login_plain = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[],
        None,
    )
    .await;
    assert_eq!(login_plain.status, StatusCode::OK);
    assert!(!login_plain.set_cookies()[0].contains("Secure"));

    // 用户名/密码规则与超长 bcrypt 字节保护
    let t72 = "密".repeat(25); // 75 字节、25 字符，<=128 字符
    let long_bytes = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": t72}),
        &[],
        Some(addr([10, 0, 0, 99], 12345)),
    )
    .await;
    assert_eq!(long_bytes.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn me_cookie_over_bearer_logout_and_expired_session() {
    let t = new_app().await;
    let (admin_tok, _) = register_admin(&t.app).await;

    let created = post(
        &t.app,
        "/api/auth/users",
        json!({"username": "alice", "password": "alice-pass-123", "is_admin": false}),
        &[("Authorization", &bearer(&admin_tok))],
        None,
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);

    let user_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "alice", "password": "alice-pass-123"}),
        &[],
        None,
    )
    .await;
    let user_tok = user_login.token();

    // Cookie 优先于 Bearer
    let me = get(
        &t.app,
        "/api/auth/me",
        &[
            ("Cookie", &format!("sns_session={user_tok}")),
            ("Authorization", &bearer(&admin_tok)),
        ],
    )
    .await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["data"]["username"], "alice");
    assert_eq!(me.body["data"]["is_admin"], false);
    assert_eq!(
        user_keys(&me.body["data"]),
        HashSet::from(["id", "username", "is_admin", "created_at"])
    );
    assert_no_secrets(&me.body);

    // Cookie 存在但无效时也不回退 Bearer（与 Python session_token 一致）
    let stale_cookie = get(
        &t.app,
        "/api/auth/me",
        &[
            ("Cookie", "sns_session=invalid-cookie-token"),
            ("Authorization", &bearer(&admin_tok)),
        ],
    )
    .await;
    assert_eq!(stale_cookie.status, StatusCode::UNAUTHORIZED);
    assert_eq!(stale_cookie.detail(), "未登录");

    // Bearer 单独鉴权可用
    let me_admin = get(
        &t.app,
        "/api/auth/me",
        &[("Authorization", &bearer(&admin_tok))],
    )
    .await;
    assert_eq!(me_admin.body["data"]["username"], "admin");
    assert_eq!(me_admin.body["data"]["is_admin"], true);

    // 匿名 me 401 文案
    let anon = get(&t.app, "/api/auth/me", &[]).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    assert_eq!(anon.detail(), "未登录");

    // 登出撤销 session 并清除 Cookie；匿名登出幂等 200
    let out = post(
        &t.app,
        "/api/auth/logout",
        Value::Null,
        &[("Cookie", &format!("sns_session={user_tok}"))],
        None,
    )
    .await;
    assert_eq!(out.status, StatusCode::OK);
    assert_eq!(
        out.body,
        json!({"data": null, "message": "logged_out", "status": 200})
    );
    let cleared = out.set_cookies();
    assert_eq!(cleared.len(), 1);
    assert!(cleared[0].starts_with("sns_session=\"\"; expires="));
    assert!(cleared[0].ends_with("; HttpOnly; Max-Age=0; Path=/; SameSite=lax"));

    let after_out = get(
        &t.app,
        "/api/auth/me",
        &[("Cookie", &format!("sns_session={user_tok}"))],
    )
    .await;
    assert_eq!(after_out.status, StatusCode::UNAUTHORIZED);

    // 匿名 logout 也返回 200
    let anon_out = post(&t.app, "/api/auth/logout", json!({}), &[], None).await;
    assert_eq!(anon_out.status, StatusCode::OK);
    assert_eq!(anon_out.body["message"], "logged_out");

    // 过期 session 拒绝，且不计入 list_users 活跃会话数
    let raw_exp = "expired-session-token-for-test";
    sqlx::query(
        "INSERT INTO sessions (user_id, token_hash, expires_at) VALUES (1, ?, '2000-01-01 00:00:00')",
    )
    .bind(t.state.auth.hash_token(raw_exp))
    .execute(&t.state.sqlite)
    .await
    .unwrap();
    let exp_me = get(
        &t.app,
        "/api/auth/me",
        &[("Authorization", &bearer(raw_exp))],
    )
    .await;
    assert_eq!(exp_me.status, StatusCode::UNAUTHORIZED);

    let users = get(
        &t.app,
        "/api/auth/users",
        &[("Authorization", &bearer(&admin_tok))],
    )
    .await;
    assert_eq!(users.status, StatusCode::OK);
    let admin_row = users.body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["username"] == "admin")
        .unwrap();
    assert_eq!(admin_row["sessions"], 1);
    assert_no_secrets(&users.body);
}

#[tokio::test]
async fn change_password_keeps_current_session_and_revokes_others() {
    let t = new_app().await;
    let (admin_tok, _) = register_admin(&t.app).await;
    post(
        &t.app,
        "/api/auth/users",
        json!({"username": "alice", "password": "alice-pass-123"}),
        &[("Authorization", &bearer(&admin_tok))],
        None,
    )
    .await;

    let login1 = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "alice", "password": "alice-pass-123"}),
        &[],
        None,
    )
    .await;
    let login2 = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "alice", "password": "alice-pass-123"}),
        &[],
        None,
    )
    .await;
    let tok1 = login1.token();
    let tok2 = login2.token();

    let wrong_old = post(
        &t.app,
        "/api/auth/password",
        json!({"current_password": "wrong-old-pw", "new_password": "new-alice-pass-456"}),
        &[("Authorization", &bearer(&tok1))],
        None,
    )
    .await;
    assert_eq!(wrong_old.status, StatusCode::BAD_REQUEST);
    assert_eq!(wrong_old.detail(), "当前密码不正确");

    let same_pw = post(
        &t.app,
        "/api/auth/password",
        json!({"current_password": "alice-pass-123", "new_password": "alice-pass-123"}),
        &[("Authorization", &bearer(&tok1))],
        None,
    )
    .await;
    assert_eq!(same_pw.status, StatusCode::BAD_REQUEST);
    assert_eq!(same_pw.detail(), "新密码不能与当前密码相同");

    // 中文超 72 字节但字符数 <= 128 -> 业务 400
    let too_bytes = post(
        &t.app,
        "/api/auth/password",
        json!({"current_password": "alice-pass-123", "new_password": "汉".repeat(25)}),
        &[("Authorization", &bearer(&tok1))],
        None,
    )
    .await;
    assert_eq!(too_bytes.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        too_bytes.detail(),
        "密码过长：最多 72 字节（中文约 24 个字符）"
    );

    // 通过当前会话改密（Cookie 中的 raw token 作为 keep_token）
    let changed = post(
        &t.app,
        "/api/auth/password",
        json!({"current_password": "alice-pass-123", "new_password": "new-alice-pass-456"}),
        &[("Cookie", &format!("sns_session={tok1}"))],
        None,
    )
    .await;
    assert_eq!(changed.status, StatusCode::OK);
    assert_eq!(
        changed.body,
        json!({"data": null, "message": "password_changed", "status": 200})
    );

    let s1 = get(&t.app, "/api/auth/me", &[("Authorization", &bearer(&tok1))]).await;
    assert_eq!(s1.status, StatusCode::OK);
    let s2 = get(&t.app, "/api/auth/me", &[("Authorization", &bearer(&tok2))]).await;
    assert_eq!(s2.status, StatusCode::UNAUTHORIZED);

    let old_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "alice", "password": "alice-pass-123"}),
        &[],
        Some(addr([10, 1, 1, 2], 1)),
    )
    .await;
    assert_eq!(old_login.status, StatusCode::UNAUTHORIZED);
    let new_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "alice", "password": "new-alice-pass-456"}),
        &[],
        Some(addr([10, 1, 1, 2], 1)),
    )
    .await;
    assert_eq!(new_login.status, StatusCode::OK);
}

#[tokio::test]
async fn rbac_admin_management_and_protections() {
    let t = new_app().await;
    let (admin_tok, admin_id) = register_admin(&t.app).await;
    let admin_auth = bearer(&admin_tok);

    // 未登录 401，普通用户 403，文案区分
    let anon = get(&t.app, "/api/auth/users", &[]).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    assert_eq!(anon.detail(), "未登录");

    let create_bob = post(
        &t.app,
        "/api/auth/users",
        json!({"username": "bob", "password": "bob-pass-12345"}),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(create_bob.status, StatusCode::CREATED);
    assert_eq!(create_bob.body["message"], "created");
    assert_eq!(create_bob.body["status"], 201);
    assert_eq!(create_bob.body["data"]["is_admin"], false);
    assert_no_secrets(&create_bob.body);
    let bob_id = create_bob.body["data"]["id"].as_i64().unwrap();

    let dup = post(
        &t.app,
        "/api/auth/users",
        json!({"username": "BOB", "password": "bob-pass-99999"}),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(dup.status, StatusCode::BAD_REQUEST);
    assert_eq!(dup.detail(), "用户名已被占用");

    let bob_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "bob", "password": "bob-pass-12345"}),
        &[],
        None,
    )
    .await;
    let bob_tok = bob_login.token();
    let bob_auth = bearer(&bob_tok);

    for r in [
        get(&t.app, "/api/auth/users", &[("Authorization", &bob_auth)]).await,
        post(
            &t.app,
            "/api/auth/users",
            json!({"username": "eve", "password": "password123"}),
            &[("Authorization", &bob_auth)],
            None,
        )
        .await,
        send_full(
            &t.app,
            Method::PUT,
            &format!("/api/auth/users/{admin_id}/role"),
            Some(json!({"is_admin": false})),
            &[("Authorization", &bob_auth)],
            None,
        )
        .await,
        post(
            &t.app,
            &format!("/api/auth/users/{admin_id}/sessions/revoke"),
            Value::Null,
            &[("Authorization", &bob_auth)],
            None,
        )
        .await,
        send_full(
            &t.app,
            Method::DELETE,
            &format!("/api/auth/users/{admin_id}"),
            None,
            &[("Authorization", &bob_auth)],
            None,
        )
        .await,
        post(
            &t.app,
            &format!("/api/auth/users/{admin_id}/password"),
            json!({"new_password": "hacked-password-1"}),
            &[("Authorization", &bob_auth)],
            None,
        )
        .await,
    ] {
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert_eq!(r.detail(), "需要管理员权限");
    }

    // 非数字路径参数 -> 422（不是 404/500）
    let bad_uid = send_full(
        &t.app,
        Method::PUT,
        "/api/auth/users/abc/role",
        Some(json!({"is_admin": false})),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(bad_uid.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        bad_uid.detail(),
        "Input should be a valid integer, unable to parse string as an integer"
    );
    let bad_uid_del = send_full(
        &t.app,
        Method::DELETE,
        "/api/auth/users/12.5",
        None,
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(bad_uid_del.status, StatusCode::UNPROCESSABLE_ENTITY);

    // 必填字段校验
    let missing_role = send_full(
        &t.app,
        Method::PUT,
        &format!("/api/auth/users/{bob_id}/role"),
        Some(json!({})),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(missing_role.status, StatusCode::UNPROCESSABLE_ENTITY);

    // 角色管理：不能取消自己；提升/降级他人；最后管理员事务保护单请求语义
    let self_demote = send_full(
        &t.app,
        Method::PUT,
        &format!("/api/auth/users/{admin_id}/role"),
        Some(json!({"is_admin": false})),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(self_demote.status, StatusCode::BAD_REQUEST);
    assert_eq!(self_demote.detail(), "不能取消自己的管理员权限");

    let promote = send_full(
        &t.app,
        Method::PUT,
        &format!("/api/auth/users/{bob_id}/role"),
        Some(json!({"is_admin": true})),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(promote.status, StatusCode::OK);
    assert_eq!(promote.body["message"], "role_updated");
    assert_eq!(promote.body["data"]["is_admin"], true);

    let demote = send_full(
        &t.app,
        Method::PUT,
        &format!("/api/auth/users/{bob_id}/role"),
        Some(json!({"is_admin": false})),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(demote.status, StatusCode::OK);
    assert_eq!(demote.body["data"]["is_admin"], false);

    let role_missing = send_full(
        &t.app,
        Method::PUT,
        "/api/auth/users/99999/role",
        Some(json!({"is_admin": false})),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(role_missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(role_missing.detail(), "用户不存在");

    // 撤销会话保护：自己走 logout，不能自我 revoke
    let self_revoke = post(
        &t.app,
        &format!("/api/auth/users/{admin_id}/sessions/revoke"),
        Value::Null,
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(self_revoke.status, StatusCode::BAD_REQUEST);
    assert_eq!(self_revoke.detail(), "请使用「退出登录」下线自己的会话");

    let revoke_bob = post(
        &t.app,
        &format!("/api/auth/users/{bob_id}/sessions/revoke"),
        Value::Null,
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(revoke_bob.status, StatusCode::OK);
    assert_eq!(revoke_bob.body["message"], "sessions_revoked");
    assert_eq!(revoke_bob.body["data"]["revoked"], 1);
    let bob_after_revoke = get(&t.app, "/api/auth/me", &[("Authorization", &bob_auth)]).await;
    assert_eq!(bob_after_revoke.status, StatusCode::UNAUTHORIZED);

    // 管理员重置密码：自己拒绝，重置他人后吊销其全部会话
    let reset_self = post(
        &t.app,
        &format!("/api/auth/users/{admin_id}/password"),
        json!({"new_password": "brand-new-admin-pw"}),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(reset_self.status, StatusCode::BAD_REQUEST);
    assert_eq!(reset_self.detail(), "修改自己的密码请使用「修改密码」");

    let bob_login2 = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "bob", "password": "bob-pass-12345"}),
        &[],
        None,
    )
    .await;
    let bob_tok2 = bob_login2.token();

    let reset_bob = post(
        &t.app,
        &format!("/api/auth/users/{bob_id}/password"),
        json!({"new_password": "bob-reset-pass-789"}),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(reset_bob.status, StatusCode::OK);
    assert_eq!(reset_bob.body["message"], "password_reset");
    let old_bob_me = get(
        &t.app,
        "/api/auth/me",
        &[("Authorization", &bearer(&bob_tok2))],
    )
    .await;
    assert_eq!(old_bob_me.status, StatusCode::UNAUTHORIZED);

    let reset_missing = post(
        &t.app,
        "/api/auth/users/99999/password",
        json!({"new_password": "bob-reset-pass-789"}),
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(reset_missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(reset_missing.detail(), "用户不存在");

    // 删除保护
    let del_self = send_full(
        &t.app,
        Method::DELETE,
        &format!("/api/auth/users/{admin_id}"),
        None,
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(del_self.status, StatusCode::BAD_REQUEST);
    assert_eq!(del_self.detail(), "不能删除当前登录账号");

    let del_bob = send_full(
        &t.app,
        Method::DELETE,
        &format!("/api/auth/users/{bob_id}"),
        None,
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(del_bob.status, StatusCode::OK);
    assert_eq!(
        del_bob.body,
        json!({"data": null, "message": "deleted", "status": 200})
    );

    let del_bob_again = send_full(
        &t.app,
        Method::DELETE,
        &format!("/api/auth/users/{bob_id}"),
        None,
        &[("Authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(del_bob_again.status, StatusCode::BAD_REQUEST);
    assert_eq!(del_bob_again.detail(), "用户不存在");
}

#[tokio::test]
async fn api_tokens_lifecycle_hash_storage_and_auth() {
    let t = new_app().await;
    let (admin_tok, _) = register_admin(&t.app).await;
    let auth = bearer(&admin_tok);

    let created = post(
        &t.app,
        "/api/auth/api-tokens",
        json!({"name": "  CI Key  "}),
        &[("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.body["message"], "created");
    assert_eq!(created.body["status"], 201);
    assert_eq!(created.body["data"]["name"], "CI Key");
    assert_eq!(created.body["data"]["last_used_at"], Value::Null);
    let raw = created.body["data"]["token"].as_str().unwrap().to_string();
    assert!(raw.starts_with("rxh_"));
    assert_eq!(raw.len(), 47);
    assert_eq!(created.body["data"]["prefix"].as_str().unwrap(), &raw[..10]);
    assert_eq!(
        user_keys(&created.body["data"]),
        HashSet::from([
            "id",
            "name",
            "prefix",
            "scope",
            "expires_at",
            "created_at",
            "last_used_at",
            "token"
        ])
    );
    assert_no_secrets(&created.body);
    let token_id = created.body["data"]["id"].as_i64().unwrap();

    // 数据库只存 SHA256 hex，不存明文
    let row = sqlx::query("SELECT token_hash, token_prefix FROM api_tokens WHERE id = ?")
        .bind(token_id)
        .fetch_one(&t.state.sqlite)
        .await
        .unwrap();
    let stored_hash: String = row.get("token_hash");
    let stored_prefix: String = row.get("token_prefix");
    assert_eq!(stored_hash, t.state.auth.hash_token(&raw));
    assert_eq!(stored_hash.len(), 64);
    assert_ne!(stored_hash, raw);
    assert_eq!(stored_prefix, raw[..10]);

    // 列表不含 token 明文或哈希，按 id DESC
    post(
        &t.app,
        "/api/auth/api-tokens",
        json!({"name": "second"}),
        &[("Authorization", &auth)],
        None,
    )
    .await;
    let list = get(&t.app, "/api/auth/api-tokens", &[("Authorization", &auth)]).await;
    assert_eq!(list.status, StatusCode::OK);
    let arr = list.body["data"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["name"], "second");
    assert_eq!(arr[1]["name"], "CI Key");
    for item in arr {
        assert_eq!(
            item.as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<HashSet<_>>(),
            HashSet::from([
                "id",
                "name",
                "prefix",
                "scope",
                "expires_at",
                "created_at",
                "last_used_at"
            ])
        );
    }
    assert_no_secrets(&list.body);

    // Bearer rxh_... 可通过 CoreState.auth.user_from_token 与 /me 鉴权，并刷新 last_used_at
    let via_auth_service = t.state.auth.user_from_token(&raw).await.unwrap().unwrap();
    assert_eq!(via_auth_service.username, "admin");
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE id = ?")
            .bind(token_id)
            .fetch_one(&t.state.sqlite)
            .await
            .unwrap();
    assert!(used_at.is_some());

    let me_key = get(&t.app, "/api/auth/me", &[("Authorization", &bearer(&raw))]).await;
    assert_eq!(me_key.status, StatusCode::OK);
    assert_eq!(me_key.body["data"]["username"], "admin");

    // 其他用户不能删除该 Key（404），名称空白 400，超长 422
    post(
        &t.app,
        "/api/auth/users",
        json!({"username": "carol", "password": "carol-pass-123"}),
        &[("Authorization", &auth)],
        None,
    )
    .await;
    let carol_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "carol", "password": "carol-pass-123"}),
        &[],
        None,
    )
    .await;
    let carol_auth = bearer(&carol_login.token());
    let del_other = send_full(
        &t.app,
        Method::DELETE,
        &format!("/api/auth/api-tokens/{token_id}"),
        None,
        &[("Authorization", &carol_auth)],
        None,
    )
    .await;
    assert_eq!(del_other.status, StatusCode::NOT_FOUND);
    assert_eq!(del_other.detail(), "令牌不存在");
    assert!(t.state.auth.user_from_token(&raw).await.unwrap().is_some());

    let blank_name = post(
        &t.app,
        "/api/auth/api-tokens",
        json!({"name": "   "}),
        &[("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(blank_name.status, StatusCode::BAD_REQUEST);
    assert_eq!(blank_name.detail(), "请填写令牌名称");

    let long_name = post(
        &t.app,
        "/api/auth/api-tokens",
        json!({"name": "x".repeat(41)}),
        &[("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(long_name.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        long_name.detail(),
        "String should have at most 40 characters"
    );

    // 删除后立即失效
    let del = send_full(
        &t.app,
        Method::DELETE,
        &format!("/api/auth/api-tokens/{token_id}"),
        None,
        &[("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(del.status, StatusCode::OK);
    assert_eq!(del.body["message"], "deleted");
    assert!(t.state.auth.user_from_token(&raw).await.unwrap().is_none());
    let me_after_del = get(&t.app, "/api/auth/me", &[("Authorization", &bearer(&raw))]).await;
    assert_eq!(me_after_del.status, StatusCode::UNAUTHORIZED);

    let bad_token_id = send_full(
        &t.app,
        Method::DELETE,
        "/api/auth/api-tokens/not-int",
        None,
        &[("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(bad_token_id.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn login_rate_limit_11th_429_retry_after_and_ip_xff_rules() {
    let t = new_app().await;
    let (admin_tok, _) = register_admin(&t.app).await;

    // 同一 IP 连续 10 次失败 -> 401；第 11 次 -> 429 + Retry-After
    let ip1 = addr([192, 168, 50, 1], 5000);
    for i in 0..10 {
        let r = post(
            &t.app,
            "/api/auth/login",
            json!({"username": format!("user{i}"), "password": "wrong-pass-1"}),
            &[],
            Some(ip1),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    let r11 = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[],
        Some(ip1),
    )
    .await;
    assert_eq!(r11.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r11.detail(), "操作过于频繁，请稍后再试");
    let retry_after = r11
        .headers
        .get("retry-after")
        .expect("Retry-After header")
        .to_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    assert!((1..=60).contains(&retry_after));

    // 同 IP 换用户名仍共享 IP 桶；不同 IP 隔离不受影响
    let other_user_same_ip = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "nobody", "password": "admin-pass-123"}),
        &[],
        Some(ip1),
    )
    .await;
    assert_eq!(other_user_same_ip.status, StatusCode::TOO_MANY_REQUESTS);

    let ip2_ok = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[],
        Some(addr([192, 168, 50, 2], 5001)),
    )
    .await;
    assert_eq!(ip2_ok.status, StatusCode::OK);

    // SQLite rate_limit_hits 行 scope/key 兼容
    let scopes: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT scope, key FROM rate_limit_hits WHERE scope = 'auth:login' ORDER BY key",
    )
    .fetch_all(&t.state.sqlite)
    .await
    .unwrap();
    assert!(scopes.contains(&("auth:login".to_string(), "192.168.50.1".to_string())));

    // 可信代理（回环）信任 XFF 最右一跳；不同 XFF 键隔离
    let proxy_peer = Some(addr([127, 0, 0, 1], 8000));
    for _ in 0..10 {
        let r = post(
            &t.app,
            "/api/auth/login",
            json!({"username": "admin", "password": "bad-pass-1234"}),
            &[("X-Forwarded-For", "203.0.113.1, 198.51.100.7")],
            proxy_peer,
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    // 最右一跳相同 -> 429
    let xff_same_last = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "bad-pass-1234"}),
        &[("X-Forwarded-For", "192.0.2.99, 198.51.100.7")],
        proxy_peer,
    )
    .await;
    assert_eq!(xff_same_last.status, StatusCode::TOO_MANY_REQUESTS);
    // 最右一跳不同 -> 键不同，未限流
    let xff_diff_last = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "bad-pass-1234"}),
        &[("X-Forwarded-For", "198.51.100.7, 203.0.113.88")],
        proxy_peer,
    )
    .await;
    assert_eq!(xff_diff_last.status, StatusCode::UNAUTHORIZED);

    // 公网直连 IP 不信任伪造 XFF：key 仍是连接 IP
    let pub_peer = Some(addr([203, 0, 113, 45], 9000));
    let pub_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[
            ("X-Forwarded-For", "10.99.99.99"),
            ("Authorization", &bearer(&admin_tok)),
        ],
        pub_peer,
    )
    .await;
    assert_eq!(pub_login.status, StatusCode::OK);
    let key_row: Option<String> = sqlx::query_scalar(
        "SELECT key FROM rate_limit_hits WHERE scope = 'auth:login' AND key = '203.0.113.45'",
    )
    .fetch_optional(&t.state.sqlite)
    .await
    .unwrap();
    assert_eq!(key_row.as_deref(), Some("203.0.113.45"));

    // 局域网直连也不能用 XFF 伪造客户端地址绕过限流
    let lan_peer = Some(addr([192, 168, 50, 9], 9100));
    let lan_login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "admin", "password": "admin-pass-123"}),
        &[("X-Forwarded-For", "198.51.100.200")],
        lan_peer,
    )
    .await;
    assert_eq!(lan_login.status, StatusCode::OK);
    let lan_key: Option<String> = sqlx::query_scalar(
        "SELECT key FROM rate_limit_hits WHERE scope = 'auth:login' AND key = '192.168.50.9'",
    )
    .fetch_optional(&t.state.sqlite)
    .await
    .unwrap();
    assert_eq!(lan_key.as_deref(), Some("192.168.50.9"));
    let spoofed_key: Option<String> = sqlx::query_scalar(
        "SELECT key FROM rate_limit_hits WHERE scope = 'auth:login' AND key = '198.51.100.200'",
    )
    .fetch_optional(&t.state.sqlite)
    .await
    .unwrap();
    assert!(spoofed_key.is_none());
}

#[tokio::test]
async fn register_rate_limit_and_scope_isolation() {
    let t = new_app().await;
    // register scope 独立：5 次消耗后第 6 次 429，login 桶不受影响
    let peer = Some(addr([172, 16, 8, 8], 7000));
    for _ in 0..5 {
        let r = post(
            &t.app,
            "/api/auth/register",
            json!({"username": "abc", "password": "bad"}),
            &[],
            peer,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let sixth = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "validuser", "password": "valid-pass-123"}),
        &[],
        peer,
    )
    .await;
    assert_eq!(sixth.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(sixth.headers.get("retry-after").is_some());

    // login scope 独立，该 IP 登录仍可用
    let login = post(
        &t.app,
        "/api/auth/login",
        json!({"username": "any", "password": "any-pass-123"}),
        &[],
        peer,
    )
    .await;
    assert_eq!(login.status, StatusCode::UNAUTHORIZED);

    // 不同 IP 的 register 桶独立，可成功首注
    let other_ip = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "validuser", "password": "valid-pass-123"}),
        &[],
        Some(addr([172, 16, 8, 9], 7000)),
    )
    .await;
    assert_eq!(other_ip.status, StatusCode::CREATED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_admin_creates_only_one() {
    let t = new_app().await;
    let r1 = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "admin_one", "password": "password-one-123"}),
        &[],
        Some(addr([10, 0, 1, 1], 1)),
    );
    let r2 = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "admin_two", "password": "password-two-123"}),
        &[],
        Some(addr([10, 0, 1, 2], 1)),
    );
    let (a, b) = tokio::join!(r1, r2);
    let statuses = [a.status.as_u16(), b.status.as_u16()];
    assert!(
        statuses.contains(&201) && statuses.contains(&403),
        "statuses: {statuses:?}"
    );
    assert_eq!(t.state.auth.user_count().await.unwrap(), 1);
    let admins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1")
        .fetch_one(&t.state.sqlite)
        .await
        .unwrap();
    assert_eq!(admins, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_two_admins_mutual_demote_and_delete_keep_last_admin() {
    for round in 0..4 {
        let t = new_app().await;
        let (tok_a, id_a) = register_admin(&t.app).await;
        let create_b = post(
            &t.app,
            "/api/auth/users",
            json!({"username": "admin_b", "password": "admin-b-pass-123", "is_admin": true}),
            &[("Authorization", &bearer(&tok_a))],
            None,
        )
        .await;
        assert_eq!(create_b.status, StatusCode::CREATED);
        let id_b = create_b.body["data"]["id"].as_i64().unwrap();
        let login_b = post(
            &t.app,
            "/api/auth/login",
            json!({"username": "admin_b", "password": "admin-b-pass-123"}),
            &[],
            Some(addr([10, 0, 0, 50], 1234)),
        )
        .await;
        let tok_b = login_b.token();
        let hdr_a = bearer(&tok_a);
        let hdr_b = bearer(&tok_b);
        let auth_a = [("Authorization", hdr_a.as_str())];
        let auth_b = [("Authorization", hdr_b.as_str())];

        // 两个管理员互相降级对方（对各自 actor 都不是自己）
        let url_b_role = format!("/api/auth/users/{id_b}/role");
        let url_a_role = format!("/api/auth/users/{id_a}/role");
        let demote_b_by_a = send_full(
            &t.app,
            Method::PUT,
            &url_b_role,
            Some(json!({"is_admin": false})),
            &auth_a,
            Some(addr([10, 0, 0, 1], 1)),
        );
        let demote_a_by_b = send_full(
            &t.app,
            Method::PUT,
            &url_a_role,
            Some(json!({"is_admin": false})),
            &auth_b,
            Some(addr([10, 0, 0, 2], 2)),
        );
        let (d1, d2) = tokio::join!(demote_b_by_a, demote_a_by_b);
        let mut st = [d1.status.as_u16(), d2.status.as_u16()];
        st.sort_unstable();
        // 事务内复查 actor 管理员身份：后进入事务的一方已被对方降级，结果稳定为 403
        assert_eq!(st, [200, 403], "round {round} demote statuses: {st:?}");
        let err = if d1.status == StatusCode::FORBIDDEN {
            &d1
        } else {
            &d2
        };
        assert_eq!(err.detail(), "需要管理员权限");
        let admin_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1")
            .fetch_one(&t.state.sqlite)
            .await
            .unwrap();
        assert_eq!(admin_cnt, 1, "at least one admin must survive");

        // 重新恢复 2 个管理员，测试并发互相删除
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id IN (?, ?)")
            .bind(id_a)
            .bind(id_b)
            .execute(&t.state.sqlite)
            .await
            .unwrap();
        let url_b_del = format!("/api/auth/users/{id_b}");
        let url_a_del = format!("/api/auth/users/{id_a}");
        let del_b_by_a = send_full(
            &t.app,
            Method::DELETE,
            &url_b_del,
            None,
            &auth_a,
            Some(addr([10, 0, 0, 3], 3)),
        );
        let del_a_by_b = send_full(
            &t.app,
            Method::DELETE,
            &url_a_del,
            None,
            &auth_b,
            Some(addr([10, 0, 0, 4], 4)),
        );
        let (x1, x2) = tokio::join!(del_b_by_a, del_a_by_b);
        let mut dst = [x1.status.as_u16(), x2.status.as_u16()];
        dst.sort_unstable();
        // 胜者 200；败者会话可能已被先删（401），或进入事务时 actor 已非管理员（403）
        assert_eq!(dst[0], 200, "round {round} delete statuses: {dst:?}");
        assert!(
            matches!(dst[1], 401 | 403),
            "round {round} delete statuses: {dst:?}"
        );
        let derr = if x1.status == StatusCode::OK {
            &x2
        } else {
            &x1
        };
        let expected = if derr.status == StatusCode::UNAUTHORIZED {
            "未登录"
        } else {
            "需要管理员权限"
        };
        assert_eq!(derr.detail(), expected);
        let admin_cnt2: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1")
            .fetch_one(&t.state.sqlite)
            .await
            .unwrap();
        assert_eq!(admin_cnt2, 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_loopback_server_connect_info_and_cookie_end_to_end() {
    let t = new_app().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_addr = listener.local_addr().unwrap();
    let app = router(t.state.clone());
    let handle = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{bind_addr}");
    let reg = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username": "realadmin", "password": "real-pass-1234"}))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), reqwest::StatusCode::CREATED);
    let set_cookie = reg
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly; Max-Age=2592000; Path=/; SameSite=lax"));
    let body: Value = reg.json().await.unwrap();
    let tok = body["data"]["token"].as_str().unwrap();

    // 真实 TCP 连接无 X-Forwarded-For -> 限流键为 127.0.0.1
    let me = client
        .get(format!("{base}/api/auth/me"))
        .header(header::COOKIE, format!("sns_session={tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), reqwest::StatusCode::OK);
    let me_body: Value = me.json().await.unwrap();
    assert_eq!(me_body["data"]["username"], "realadmin");

    handle.abort();
}

#[tokio::test]
async fn pydantic_full_validation_shapes_regression() {
    let t = new_app().await;
    let reg = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "admin", "password": "AdminPass!123"}),
        &[],
        Some(addr([203, 0, 113, 99], 4321)),
    )
    .await;
    let admin_tok = reg.token();
    let admin = bearer(&admin_tok);

    // Missing all required fields collects every error in model order.
    let empty_obj = send_full(
        &t.app,
        Method::POST,
        "/api/auth/users",
        Some(json!({})),
        &[("Authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(empty_obj.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(empty_obj.detail(), "缺少必填参数：username");
    assert_eq!(empty_obj.body["errors"].as_array().unwrap().len(), 2);
    assert_eq!(
        empty_obj.body["errors"][1]["loc"],
        json!(["body", "password"])
    );

    // Field type errors and bool_parsing match Pydantic + main.py handler.
    let types_err = send_full(
        &t.app,
        Method::POST,
        "/api/auth/users",
        Some(json!({"username": 12345, "password": "Passw0rd!123", "is_admin": "notabool"})),
        &[("Authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(types_err.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(types_err.detail(), "参数类型不正确：username");
    assert_eq!(types_err.body["errors"][0]["type"], "string_type");
    assert_eq!(
        types_err.body["errors"][0]["msg"],
        "Input should be a valid string"
    );
    assert_eq!(types_err.body["errors"][1]["type"], "bool_parsing");
    assert_eq!(
        types_err.body["errors"][1]["msg"],
        "Input should be a valid boolean, unable to interpret input"
    );

    // bool_type (JSON null) keeps raw Pydantic msg in detail.
    let null_bool = send_full(
        &t.app,
        Method::PUT,
        "/api/auth/users/2/role",
        Some(json!({"is_admin": null})),
        &[("Authorization", &admin)],
        None,
    )
    .await;
    assert_eq!(null_bool.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(null_bool.detail(), "Input should be a valid boolean");
    assert_eq!(null_bool.body["errors"][0]["type"], "bool_type");

    // Empty body vs malformed JSON vs non-object JSON have distinct Python 422 shapes.
    for (raw, detail, etype) in [
        (&b""[..], "缺少必填参数：参数", "missing"),
        (&b"{bad"[..], "JSON decode error", "json_invalid"),
        (
            &b"null"[..],
            "Input should be a valid dictionary or object to extract fields from",
            "model_attributes_type",
        ),
    ] {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-forwarded-for", "203.0.113.241")
            .body(Body::from(raw.to_vec()))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(addr([10, 1, 2, 3], 5555)));
        let resp = t.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["detail"], detail, "raw={raw:?}");
        assert_eq!(v["errors"][0]["type"], etype);
        if etype == "json_invalid" {
            assert_eq!(v["errors"][0]["loc"], json!(["body", "1"]));
        }
    }
}

#[tokio::test]
async fn rate_limit_retry_after_is_full_window_seconds_regression() {
    let t = new_app().await;
    let peer = Some(addr([172, 20, 30, 40], 9000));
    for i in 0..5 {
        let r = post(
            &t.app,
            "/api/auth/register",
            json!({"username": format!("user{i}"), "password": "short"}),
            &[],
            peer,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let blocked = post(
        &t.app,
        "/api/auth/register",
        json!({"username": "user6", "password": "Passw0rd!123"}),
        &[],
        peer,
    )
    .await;
    assert_eq!(blocked.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        blocked
            .headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("600")
    );
}
