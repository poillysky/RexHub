//! `rexhub-auth`: `/api/auth/*` HTTP 路由（对齐 `server/api/app/auth/routes.py` 与 `store.py`）。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use chrono::Utc;
use rexhub_core::auth::{
    API_TOKEN_DAYS, API_TOKEN_PREFIX, API_TOKEN_SCOPE_FULL, API_TOKEN_SCOPE_READ, AuthService,
    AuthUser, COOKIE_NAME, SESSION_DAYS,
};
use rexhub_core::response::{envelope, envelope_parts, json_response};
use rexhub_core::{ApiError, ApiResult, CoreState};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};

const REGISTER_LIMIT: i64 = 5;
const REGISTER_WINDOW_S: i64 = 600;
const LOGIN_LIMIT: i64 = 10;
const LOGIN_WINDOW_S: i64 = 60;

/// 导出全部 15 个 `/api/auth/*` 端点（完整路径，已绑定 state）。
pub fn router(state: CoreState) -> Router {
    Router::new()
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/register", post(register))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(me))
        .route("/api/auth/password", post(change_password))
        .route("/api/auth/users", get(list_users).post(admin_create_user))
        .route("/api/auth/users/{user_id}/role", put(admin_set_user_role))
        .route(
            "/api/auth/users/{user_id}/sessions/revoke",
            post(admin_revoke_sessions),
        )
        .route("/api/auth/users/{user_id}", delete(admin_delete_user))
        .route(
            "/api/auth/users/{user_id}/password",
            post(admin_reset_password),
        )
        .route(
            "/api/auth/api-tokens",
            get(list_api_tokens).post(create_api_token),
        )
        .route("/api/auth/api-tokens/{token_id}", delete(delete_api_token))
        .with_state(state)
}

/// 解析 Cookie（优先）或 Bearer token 对应的用户；匿名/无效 token 返回 `None`。
pub async fn optional_user(state: &CoreState, headers: &HeaderMap) -> Option<AuthUser> {
    let raw = state.auth.token_from_headers(headers);
    state.auth.user_from_token(&raw).await.ok().flatten()
}

async fn require_user(state: &CoreState, headers: &HeaderMap) -> ApiResult<AuthUser> {
    state.auth.require_session_with(headers, "未登录").await
}

async fn require_admin(state: &CoreState, headers: &HeaderMap) -> ApiResult<AuthUser> {
    let user = require_user(state, headers).await?;
    if !user.is_admin {
        return Err(ApiError::forbidden("需要管理员权限"));
    }
    Ok(user)
}

// ---------------------------------------------------------------------------
// 请求模型与校验
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct AuthBody {
    username: String,
    password: String,
}

#[derive(Debug, Deserialize)]
struct ChangePasswordBody {
    current_password: String,
    new_password: String,
}

#[derive(Debug, Deserialize)]
struct AdminCreateUserBody {
    username: String,
    password: String,
    #[serde(default)]
    is_admin: bool,
}

#[derive(Debug, Deserialize)]
struct AdminSetRoleBody {
    is_admin: bool,
}

#[derive(Debug, Deserialize)]
struct AdminResetPasswordBody {
    new_password: String,
}

#[derive(Debug, Deserialize)]
struct CreateApiTokenBody {
    name: String,
    scope: String,
}

enum FieldSpec {
    Str(&'static str, usize, usize),
    OptStr(&'static str, &'static str, usize),
    Bool(&'static str, Option<bool>),
}

fn pydantic_lax_bool(v: &Value) -> Option<Result<bool, (&'static str, &'static str)>> {
    match v {
        Value::Bool(b) => Some(Ok(*b)),
        Value::String(s) => {
            let low = s.to_ascii_lowercase();
            if matches!(low.as_str(), "1" | "true" | "on" | "yes" | "y" | "t") {
                Some(Ok(true))
            } else if matches!(low.as_str(), "0" | "false" | "off" | "no" | "n" | "f") {
                Some(Ok(false))
            } else {
                Some(Err((
                    "bool_parsing",
                    "Input should be a valid boolean, unable to interpret input",
                )))
            }
        }
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f == 0.0 {
                Some(Ok(false))
            } else if f == 1.0 {
                Some(Ok(true))
            } else {
                Some(Err((
                    "bool_parsing",
                    "Input should be a valid boolean, unable to interpret input",
                )))
            }
        }
        _ => Some(Err(("bool_type", "Input should be a valid boolean"))),
    }
}

fn py_validation_detail(etype: &str, loc: &[String], msg: &str) -> String {
    let parts: Vec<&str> = loc
        .iter()
        .map(String::as_str)
        .filter(|p| *p != "body")
        .collect();
    let field = if parts.is_empty() {
        "参数".to_string()
    } else {
        parts.join(".")
    };
    if etype == "missing" {
        return format!("缺少必填参数：{field}");
    }
    if matches!(
        etype,
        "string_type" | "int_type" | "list_type" | "dict_type"
    ) {
        return format!("参数类型不正确：{field}");
    }
    if etype == "value_error" {
        let clean = msg.replace("Value error, ", "");
        let trimmed = clean.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if msg.is_empty() {
        "请求参数不合法".to_string()
    } else {
        msg.to_string()
    }
}

/// Parse JSON object and validate all fields in declaration order like Pydantic v2 + main.py handler.
fn parse_fields_body(raw: &[u8], specs: &[FieldSpec]) -> Result<Vec<Value>, Response> {
    if raw.is_empty() {
        return Err(rexhub_core::response::validation_error_response(
            "缺少必填参数：参数",
            vec![json!({"loc": ["body"], "type": "missing", "msg": "Field required"})],
        ));
    }
    let v: Value = serde_json::from_slice(raw).map_err(|e| {
        let line_start: usize = if e.line() > 1 {
            std::str::from_utf8(raw)
                .ok()
                .map(|s| s.split_inclusive('\n').take(e.line().saturating_sub(1)).map(str::len).sum())
                .unwrap_or(0)
        } else {
            0
        };
        let pos = (line_start + e.column().saturating_sub(1)).min(raw.len());
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": "JSON decode error",
                "errors": [{"loc": ["body", pos.to_string()], "type": "json_invalid", "msg": "JSON decode error"}],
            })),
        )
            .into_response()
    })?;
    let Some(map) = v.as_object() else {
        return Err(rexhub_core::response::validation_error_response(
            "Input should be a valid dictionary or object to extract fields from",
            vec![json!({
                "loc": ["body"],
                "type": "model_attributes_type",
                "msg": "Input should be a valid dictionary or object to extract fields from",
            })],
        ));
    };

    let mut values: Vec<Value> = Vec::with_capacity(specs.len());
    let mut errors: Vec<Value> = Vec::new();
    for spec in specs {
        match spec {
            FieldSpec::Str(field, min, max) => {
                let loc = vec!["body".to_string(), (*field).to_string()];
                match map.get(*field) {
                    None => {
                        errors
                            .push(json!({"loc": loc, "type": "missing", "msg": "Field required"}));
                        values.push(Value::Null);
                    }
                    Some(Value::String(s)) => {
                        let n = s.chars().count();
                        if n < *min {
                            let unit = if *min == 1 { "character" } else { "characters" };
                            errors.push(json!({
                                "loc": loc,
                                "type": "string_too_short",
                                "msg": format!("String should have at least {min} {unit}"),
                            }));
                        } else if n > *max {
                            let unit = if *max == 1 { "character" } else { "characters" };
                            errors.push(json!({
                                "loc": loc,
                                "type": "string_too_long",
                                "msg": format!("String should have at most {max} {unit}"),
                            }));
                        }
                        values.push(Value::String(s.clone()));
                    }
                    Some(_) => {
                        errors.push(json!({
                            "loc": loc,
                            "type": "string_type",
                            "msg": "Input should be a valid string",
                        }));
                        values.push(Value::Null);
                    }
                }
            }
            FieldSpec::OptStr(field, default, max) => {
                let loc = vec!["body".to_string(), (*field).to_string()];
                match map.get(*field) {
                    None => values.push(Value::String((*default).to_string())),
                    Some(Value::String(s)) => {
                        let n = s.chars().count();
                        if n > *max {
                            errors.push(json!({
                                "loc": loc,
                                "type": "string_too_long",
                                "msg": format!("String should have at most {max} characters"),
                            }));
                            values.push(Value::Null);
                        } else {
                            values.push(Value::String(s.clone()));
                        }
                    }
                    Some(_) => {
                        errors.push(json!({
                            "loc": loc,
                            "type": "string_type",
                            "msg": "Input should be a valid string",
                        }));
                        values.push(Value::Null);
                    }
                }
            }
            FieldSpec::Bool(field, default) => {
                let loc = vec!["body".to_string(), (*field).to_string()];
                match map.get(*field) {
                    None => match default {
                        Some(d) => values.push(Value::Bool(*d)),
                        None => {
                            errors.push(
                                json!({"loc": loc, "type": "missing", "msg": "Field required"}),
                            );
                            values.push(Value::Null);
                        }
                    },
                    Some(val) => match pydantic_lax_bool(val) {
                        Some(Ok(b)) => values.push(Value::Bool(b)),
                        Some(Err((etype, msg))) => {
                            errors.push(json!({"loc": loc, "type": etype, "msg": msg}));
                            values.push(Value::Null);
                        }
                        None => {
                            errors.push(json!({"loc": loc, "type": "bool_type", "msg": "Input should be a valid boolean"}));
                            values.push(Value::Null);
                        }
                    },
                }
            }
        }
    }

    if !errors.is_empty() {
        let first = &errors[0];
        let etype = first.get("type").and_then(Value::as_str).unwrap_or("");
        let msg = first.get("msg").and_then(Value::as_str).unwrap_or("");
        let loc: Vec<String> = first
            .get("loc")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let detail = py_validation_detail(etype, &loc, msg);
        return Err(rexhub_core::response::validation_error_response(
            &detail, errors,
        ));
    }
    Ok(values)
}

fn body_str(v: Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn parse_auth_body_full(raw: &[u8]) -> Result<AuthBody, Response> {
    let mut vals = parse_fields_body(
        raw,
        &[
            FieldSpec::Str("username", 1, 64),
            FieldSpec::Str("password", 1, 128),
        ],
    )?;
    Ok(AuthBody {
        username: body_str(vals.remove(0)),
        password: body_str(vals.remove(0)),
    })
}

fn parse_change_password_body(raw: &[u8]) -> Result<ChangePasswordBody, Response> {
    let mut vals = parse_fields_body(
        raw,
        &[
            FieldSpec::Str("current_password", 1, 128),
            FieldSpec::Str("new_password", 1, 128),
        ],
    )?;
    Ok(ChangePasswordBody {
        current_password: body_str(vals.remove(0)),
        new_password: body_str(vals.remove(0)),
    })
}

fn parse_admin_create_user_body(raw: &[u8]) -> Result<AdminCreateUserBody, Response> {
    let mut vals = parse_fields_body(
        raw,
        &[
            FieldSpec::Str("username", 1, 64),
            FieldSpec::Str("password", 1, 128),
            FieldSpec::Bool("is_admin", Some(false)),
        ],
    )?;
    let is_admin = vals.remove(2).as_bool().unwrap_or(false);
    Ok(AdminCreateUserBody {
        username: body_str(vals.remove(0)),
        password: body_str(vals.remove(0)),
        is_admin,
    })
}

fn parse_admin_set_role_body(raw: &[u8]) -> Result<AdminSetRoleBody, Response> {
    let mut vals = parse_fields_body(raw, &[FieldSpec::Bool("is_admin", None)])?;
    Ok(AdminSetRoleBody {
        is_admin: vals.remove(0).as_bool().unwrap_or(false),
    })
}

fn parse_admin_reset_password_body(raw: &[u8]) -> Result<AdminResetPasswordBody, Response> {
    let mut vals = parse_fields_body(raw, &[FieldSpec::Str("new_password", 1, 128)])?;
    Ok(AdminResetPasswordBody {
        new_password: body_str(vals.remove(0)),
    })
}

fn parse_create_api_token_body(raw: &[u8]) -> Result<CreateApiTokenBody, Response> {
    let mut vals = parse_fields_body(
        raw,
        &[
            FieldSpec::Str("name", 1, 40),
            FieldSpec::OptStr("scope", API_TOKEN_SCOPE_READ, 16),
        ],
    )?;
    Ok(CreateApiTokenBody {
        name: body_str(vals.remove(0)),
        scope: body_str(vals.remove(0)),
    })
}

struct HttpErr(Response);

impl IntoResponse for HttpErr {
    fn into_response(self) -> Response {
        self.0
    }
}

impl From<Response> for HttpErr {
    fn from(r: Response) -> Self {
        Self(r)
    }
}

impl From<ApiError> for HttpErr {
    fn from(e: ApiError) -> Self {
        Self(e.into_response())
    }
}

impl From<sqlx::Error> for HttpErr {
    fn from(e: sqlx::Error) -> Self {
        Self(ApiError::from(e).into_response())
    }
}

fn parse_path_i64(params: &HashMap<String, String>, name: &str) -> Result<i64, Response> {
    let raw = params.get(name).map(String::as_str).unwrap_or("");
    match raw.trim().parse::<i64>() {
        Ok(v) => Ok(v),
        Err(_) => Err(rexhub_core::response::validation_error_response(
            "Input should be a valid integer, unable to parse string as an integer",
            vec![json!({
                "loc": ["path", name],
                "type": "int_parsing",
                "msg": "Input should be a valid integer, unable to parse string as an integer",
            })],
        )),
    }
}

// ---------------------------------------------------------------------------
// Cookie / IP / 限流
// ---------------------------------------------------------------------------

fn cookie_secure(headers: &HeaderMap, uri: &Uri) -> bool {
    let override_val = std::env::var("SNS_COOKIE_SECURE").unwrap_or_default();
    match override_val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => return true,
        "0" | "false" | "no" => return false,
        _ => {}
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !proto.is_empty() {
        return proto == "https";
    }
    uri.scheme_str() == Some("https")
}

fn session_cookie(raw: &str, secure: bool) -> String {
    let max_age = SESSION_DAYS * 24 * 60 * 60;
    let mut s = format!("{COOKIE_NAME}={raw}; HttpOnly; Max-Age={max_age}; Path=/; SameSite=lax");
    if secure {
        s.push_str("; Secure");
    }
    s
}

fn clear_session_cookie(secure: bool) -> String {
    let expires = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
    let mut s =
        format!("{COOKIE_NAME}=\"\"; expires={expires}; HttpOnly; Max-Age=0; Path=/; SameSite=lax");
    if secure {
        s.push_str("; Secure");
    }
    s
}

fn append_set_cookie(resp: &mut Response, value: String) {
    if let Ok(hv) = HeaderValue::from_str(&value) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    }
}

fn ip_in_cidr(ip: IpAddr, addr: &str, prefix: &str) -> bool {
    let Ok(net) = addr.parse::<IpAddr>() else {
        return false;
    };
    let Ok(bits) = prefix.parse::<u32>() else {
        return false;
    };
    match (normalize_ip(ip), normalize_ip(net)) {
        (IpAddr::V4(a), IpAddr::V4(b)) if bits <= 32 => {
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if bits <= 128 => {
            let mask = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - bits)
            };
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

fn is_trusted_proxy_ip(ip: IpAddr) -> bool {
    let ip = normalize_ip(ip);
    if ip.is_loopback() {
        return true;
    }
    let raw = std::env::var("SNS_TRUSTED_PROXIES").unwrap_or_default();
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|item| match item.split_once('/') {
            Some((addr, prefix)) => ip_in_cidr(ip, addr, prefix),
            None => item
                .parse::<IpAddr>()
                .map(normalize_ip)
                .map(|net| net == ip)
                .unwrap_or(false),
        })
}

fn client_key(headers: &HeaderMap, connect: Option<ConnectInfo<SocketAddr>>) -> String {
    let peer = connect
        .map(|ConnectInfo(addr)| addr.ip().to_string())
        .unwrap_or_default();
    if !peer.is_empty()
        && let Ok(ip) = peer.parse::<IpAddr>()
        && is_trusted_proxy_ip(ip)
    {
        let forwarded = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let mut fallback: Option<&str> = None;
        for raw in forwarded
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .rev()
        {
            fallback = Some(raw);
            if let Ok(hop) = raw.parse::<IpAddr>()
                && !is_trusted_proxy_ip(hop)
            {
                return normalize_ip(hop).to_string();
            }
        }
        if let Some(raw) = fallback {
            return raw.to_string();
        }
    }
    if peer.is_empty() {
        "unknown".to_string()
    } else {
        peer
    }
}

async fn enforce_rate_limit(
    state: &CoreState,
    headers: &HeaderMap,
    connect: Option<ConnectInfo<SocketAddr>>,
    scope: &str,
    limit: i64,
    window_s: i64,
) -> ApiResult<()> {
    let key = client_key(headers, connect);
    let decision = state.rate_limit.hit(scope, &key, limit, window_s).await;
    if !decision.allowed {
        let mut err = decision.to_api_error();
        err.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("retry-after"));
        err = err.with_header("Retry-After", &window_s.to_string());
        return Err(err);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DB helpers（参数绑定，绝不拼接用户输入）
// ---------------------------------------------------------------------------

fn public_user_json(user: &AuthUser) -> Value {
    json!({
        "id": user.id,
        "username": user.username,
        "is_admin": user.is_admin,
        "created_at": user.created_at,
    })
}

fn user_from_sqlite_row(row: &sqlx::sqlite::SqliteRow) -> AuthUser {
    let is_admin: i64 = row.get("is_admin");
    AuthUser {
        id: row.get("id"),
        username: row.get("username"),
        is_admin: is_admin != 0,
        created_at: row.get("created_at"),
    }
}

async fn fetch_user_by_id(pool: &SqlitePool, id: i64) -> ApiResult<Option<AuthUser>> {
    let row = sqlx::query("SELECT id, username, is_admin, created_at FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(user_from_sqlite_row))
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.is_unique_violation())
}

async fn begin_immediate(pool: &SqlitePool) -> ApiResult<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
    let mut conn = pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    Ok(conn)
}

async fn commit_or_rollback(
    mut conn: sqlx::pool::PoolConnection<sqlx::Sqlite>,
    ok: bool,
) -> ApiResult<()> {
    if ok && sqlx::query("COMMIT").execute(&mut *conn).await.is_ok() {
        return Ok(());
    }
    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
    if ok {
        return Err(ApiError::internal("数据库事务提交失败，请稍后重试"));
    }
    Ok(())
}

async fn create_user(
    state: &CoreState,
    username: &str,
    password: &str,
    is_admin: bool,
) -> ApiResult<AuthUser> {
    AuthService::validate_username(username).map_err(ApiError::bad_request)?;
    AuthService::validate_password(password).map_err(ApiError::bad_request)?;
    let uname = username.trim();

    let exists: Option<i64> =
        sqlx::query_scalar("SELECT id FROM users WHERE LOWER(username) = LOWER(?)")
            .bind(uname)
            .fetch_optional(&state.sqlite)
            .await?;
    if exists.is_some() {
        return Err(ApiError::bad_request("用户名已被占用"));
    }

    let password_hash = AuthService::hash_password(password)
        .await
        .map_err(ApiError::bad_request)?;

    let res = sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, ?)")
        .bind(uname)
        .bind(&password_hash)
        .bind(if is_admin { 1_i64 } else { 0_i64 })
        .execute(&state.sqlite)
        .await;
    let last_id = match res {
        Ok(r) => r.last_insert_rowid(),
        Err(e) if is_unique_violation(&e) => {
            return Err(ApiError::bad_request("用户名已被占用"));
        }
        Err(e) => return Err(e.into()),
    };

    fetch_user_by_id(&state.sqlite, last_id)
        .await?
        .ok_or_else(|| ApiError::internal("用户创建后未找到记录"))
}

/// 返回 `Ok(None)` 表示库中已有账号（`None` 与 Python `create_first_admin` 一致）。
async fn create_first_admin(
    state: &CoreState,
    username: &str,
    password: &str,
) -> ApiResult<Option<AuthUser>> {
    AuthService::validate_username(username).map_err(ApiError::bad_request)?;
    AuthService::validate_password(password).map_err(ApiError::bad_request)?;
    let uname = username.trim();
    let password_hash = AuthService::hash_password(password)
        .await
        .map_err(ApiError::bad_request)?;

    let mut conn = begin_immediate(&state.sqlite).await?;
    let result: ApiResult<Option<i64>> = async {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *conn)
            .await?;
        if count > 0 {
            return Ok(None);
        }
        let inserted =
            sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, 1)")
                .bind(uname)
                .bind(&password_hash)
                .execute(&mut *conn)
                .await
                .map_err(|e| {
                    if is_unique_violation(&e) {
                        ApiError::bad_request("用户名已被占用")
                    } else {
                        ApiError::from(e)
                    }
                })?;
        Ok(Some(inserted.last_insert_rowid()))
    }
    .await;

    match result {
        Ok(Some(id)) => {
            let row =
                sqlx::query("SELECT id, username, is_admin, created_at FROM users WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *conn)
                    .await?;
            commit_or_rollback(conn, true).await?;
            Ok(row.as_ref().map(user_from_sqlite_row))
        }
        Ok(None) => {
            commit_or_rollback(conn, false).await?;
            Ok(None)
        }
        Err(e) => {
            commit_or_rollback(conn, false).await?;
            Err(e)
        }
    }
}

async fn change_password_tx(
    pool: &SqlitePool,
    user_id: i64,
    current_password: &str,
    new_password: &str,
    keep_token: &str,
) -> ApiResult<()> {
    AuthService::validate_password(new_password).map_err(ApiError::bad_request)?;
    if current_password == new_password {
        return Err(ApiError::bad_request("新密码不能与当前密码相同"));
    }

    let row = sqlx::query("SELECT id, password_hash FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else {
        return Err(ApiError::bad_request("用户不存在"));
    };
    let password_hash: String = row.get("password_hash");
    if !AuthService::verify_password(current_password, &password_hash).await {
        return Err(ApiError::bad_request("当前密码不正确"));
    }
    let new_hash = AuthService::hash_password(new_password)
        .await
        .map_err(ApiError::bad_request)?;
    let keep_hash = state_hash_token(keep_token);

    let mut conn = begin_immediate(pool).await?;
    let result: ApiResult<()> = async {
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(&new_hash)
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP \
             WHERE user_id = ? AND revoked_at IS NULL AND token_hash != ?",
        )
        .bind(user_id)
        .bind(&keep_hash)
        .execute(&mut *conn)
        .await?;
        sqlx::query("DELETE FROM api_tokens WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }
    .await;
    commit_or_rollback(conn, result.is_ok()).await?;
    result
}

fn state_hash_token(raw: &str) -> String {
    AuthService::hash_token_hex(raw)
}

/// 事务内复查 actor 仍是管理员：并发互降/互删时，鉴权查询与写事务之间会有窗口，
/// 必须在拿到写锁后重新确认，否则后进入的一方可能以已失效的管理员身份继续执行。
async fn ensure_actor_admin(conn: &mut SqliteConnection, actor_id: i64) -> ApiResult<()> {
    let is_admin: Option<i64> = sqlx::query_scalar("SELECT is_admin FROM users WHERE id = ?")
        .bind(actor_id)
        .fetch_optional(&mut *conn)
        .await?;
    if is_admin != Some(1) {
        return Err(ApiError::forbidden("需要管理员权限"));
    }
    Ok(())
}

async fn set_user_role_tx(
    pool: &SqlitePool,
    user_id: i64,
    is_admin: bool,
    actor_id: i64,
) -> ApiResult<AuthUser> {
    if user_id == actor_id && !is_admin {
        return Err(ApiError::bad_request("不能取消自己的管理员权限"));
    }

    let mut conn = begin_immediate(pool).await?;
    let result: ApiResult<AuthUser> = async {
        ensure_actor_admin(&mut conn, actor_id).await?;
        set_user_role_inner(&mut conn, user_id, is_admin).await
    }
    .await;
    commit_or_rollback(conn, result.is_ok()).await?;
    result
}

async fn set_user_role_inner(
    conn: &mut SqliteConnection,
    user_id: i64,
    is_admin: bool,
) -> ApiResult<AuthUser> {
    let row = sqlx::query("SELECT id, is_admin FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else {
        return Err(ApiError::bad_request("用户不存在"));
    };
    let current_admin: i64 = row.get("is_admin");
    if current_admin == 1 && !is_admin {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1")
            .fetch_one(&mut *conn)
            .await?;
        if count <= 1 {
            return Err(ApiError::bad_request("不能取消最后一个管理员"));
        }
    }
    sqlx::query("UPDATE users SET is_admin = ? WHERE id = ?")
        .bind(if is_admin { 1_i64 } else { 0_i64 })
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    let updated = sqlx::query("SELECT id, username, is_admin, created_at FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(user_from_sqlite_row(&updated))
}

async fn revoke_user_sessions(pool: &SqlitePool, user_id: i64, actor_id: i64) -> ApiResult<u64> {
    if user_id == actor_id {
        return Err(ApiError::bad_request("请使用「退出登录」下线自己的会话"));
    }
    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    if exists.is_none() {
        return Err(ApiError::bad_request("用户不存在"));
    }
    let res = sqlx::query(
        "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP WHERE user_id = ? AND revoked_at IS NULL",
    )
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

async fn delete_user_tx(pool: &SqlitePool, user_id: i64, actor_id: i64) -> ApiResult<()> {
    if user_id == actor_id {
        return Err(ApiError::bad_request("不能删除当前登录账号"));
    }
    let mut conn = begin_immediate(pool).await?;
    let result: ApiResult<()> = async {
        ensure_actor_admin(&mut conn, actor_id).await?;
        let row = sqlx::query("SELECT id, is_admin FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(row) = row else {
            return Err(ApiError::bad_request("用户不存在"));
        };
        let is_admin: i64 = row.get("is_admin");
        if is_admin == 1 {
            let admin_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1")
                    .fetch_one(&mut *conn)
                    .await?;
            if admin_count <= 1 {
                return Err(ApiError::bad_request("不能删除最后一个管理员"));
            }
        }
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }
    .await;
    commit_or_rollback(conn, result.is_ok()).await?;
    result
}

async fn admin_set_password_tx(
    pool: &SqlitePool,
    user_id: i64,
    new_password: &str,
) -> ApiResult<()> {
    AuthService::validate_password(new_password).map_err(ApiError::bad_request)?;
    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    if exists.is_none() {
        return Err(ApiError::bad_request("用户不存在"));
    }
    let new_hash = AuthService::hash_password(new_password)
        .await
        .map_err(ApiError::bad_request)?;

    let mut conn = begin_immediate(pool).await?;
    let result: ApiResult<()> = async {
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(&new_hash)
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP WHERE user_id = ? AND revoked_at IS NULL",
        )
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
        sqlx::query("DELETE FROM api_tokens WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }
    .await;
    commit_or_rollback(conn, result.is_ok()).await?;
    result
}

fn api_token_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    let prefix: String = row.get("token_prefix");
    let last_used_at: Option<String> = row.get("last_used_at");
    json!({
        "id": row.get::<i64, _>("id"),
        "name": row.get::<String, _>("name"),
        "prefix": prefix,
        "scope": row.get::<Option<String>, _>("scope").unwrap_or_else(|| API_TOKEN_SCOPE_READ.to_string()),
        "expires_at": row.get::<Option<String>, _>("expires_at"),
        "created_at": row.get::<Option<String>, _>("created_at"),
        "last_used_at": last_used_at,
    })
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn auth_status(State(state): State<CoreState>) -> Result<Response, HttpErr> {
    let count = state.auth.user_count().await?;
    Ok(Json(envelope(json!({ "has_users": count > 0 }))).into_response())
}

async fn register(
    State(state): State<CoreState>,
    headers: HeaderMap,
    uri: Uri,
    connect: Result<ConnectInfo<SocketAddr>, axum::extract::rejection::ExtensionRejection>,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    let body = parse_auth_body_full(&raw_body).map_err(HttpErr)?;
    enforce_rate_limit(
        &state,
        &headers,
        connect.ok(),
        "auth:register",
        REGISTER_LIMIT,
        REGISTER_WINDOW_S,
    )
    .await?;
    if state.auth.user_count().await? > 0 {
        return Err(ApiError::forbidden("系统已初始化，请使用账号登录").into());
    }
    let Some(user) = create_first_admin(&state, &body.username, &body.password).await? else {
        return Err(ApiError::forbidden("系统已初始化，请使用账号登录").into());
    };
    let raw = state.auth.create_session(user.id, SESSION_DAYS).await?;
    let cookie = session_cookie(&raw, cookie_secure(&headers, &uri));
    let mut data = public_user_json(&user);
    data["token"] = json!(raw);
    let mut resp = json_response(StatusCode::CREATED, envelope_parts(data, "registered", 201));
    append_set_cookie(&mut resp, cookie);
    Ok(resp)
}

async fn login(
    State(state): State<CoreState>,
    headers: HeaderMap,
    uri: Uri,
    connect: Result<ConnectInfo<SocketAddr>, axum::extract::rejection::ExtensionRejection>,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    let body = parse_auth_body_full(&raw_body).map_err(HttpErr)?;
    enforce_rate_limit(
        &state,
        &headers,
        connect.ok(),
        "auth:login",
        LOGIN_LIMIT,
        LOGIN_WINDOW_S,
    )
    .await?;

    let row = sqlx::query(
        "SELECT id, username, password_hash, is_admin, created_at FROM users \
         WHERE LOWER(username) = LOWER(?)",
    )
    .bind(body.username.trim())
    .fetch_optional(&state.sqlite)
    .await?;

    let mut matched = None;
    if let Some(row) = row {
        let password_hash: String = row.get("password_hash");
        if AuthService::verify_password(&body.password, &password_hash).await {
            matched = Some(user_from_sqlite_row(&row));
        }
    }
    let Some(user) = matched else {
        return Err(ApiError::unauthorized("用户名或密码错误").into());
    };

    let raw = state.auth.create_session(user.id, SESSION_DAYS).await?;
    let cookie = session_cookie(&raw, cookie_secure(&headers, &uri));
    let mut data = public_user_json(&user);
    data["token"] = json!(raw);
    let mut resp = Json(envelope(data)).into_response();
    append_set_cookie(&mut resp, cookie);
    Ok(resp)
}

async fn logout(
    State(state): State<CoreState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, HttpErr> {
    let raw = state.auth.token_from_headers(&headers);
    state.auth.revoke_session(&raw).await?;
    let mut resp = Json(envelope_parts(Value::Null, "logged_out", 200)).into_response();
    append_set_cookie(
        &mut resp,
        clear_session_cookie(cookie_secure(&headers, &uri)),
    );
    Ok(resp)
}

async fn me(State(state): State<CoreState>, headers: HeaderMap) -> Result<Response, HttpErr> {
    let user = require_user(&state, &headers).await?;
    Ok(Json(envelope(public_user_json(&user))).into_response())
}

async fn change_password(
    State(state): State<CoreState>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    let user = require_user(&state, &headers).await?;
    let body = parse_change_password_body(&raw_body).map_err(HttpErr)?;
    let keep_token = state.auth.token_from_headers(&headers);
    change_password_tx(
        &state.sqlite,
        user.id,
        &body.current_password,
        &body.new_password,
        &keep_token,
    )
    .await?;
    Ok(Json(envelope_parts(Value::Null, "password_changed", 200)).into_response())
}

async fn list_users(
    State(state): State<CoreState>,
    headers: HeaderMap,
) -> Result<Response, HttpErr> {
    require_admin(&state, &headers).await?;
    let rows = sqlx::query(
        "SELECT u.id, u.username, u.is_admin, u.created_at, COUNT(s.id) AS sessions \
         FROM users u \
         LEFT JOIN sessions s ON s.user_id = u.id AND s.revoked_at IS NULL AND s.expires_at > ? \
         GROUP BY u.id \
         ORDER BY u.is_admin DESC, u.id ASC",
    )
    .bind(AuthService::now_utc_sql())
    .fetch_all(&state.sqlite)
    .await?;

    let mut users = Vec::with_capacity(rows.len());
    for row in &rows {
        let is_admin: i64 = row.get("is_admin");
        let sessions: i64 = row.get("sessions");
        users.push(json!({
            "id": row.get::<i64, _>("id"),
            "username": row.get::<String, _>("username"),
            "is_admin": is_admin != 0,
            "created_at": row.get::<Option<String>, _>("created_at"),
            "sessions": sessions,
        }));
    }
    Ok(Json(envelope(json!(users))).into_response())
}

async fn admin_create_user(
    State(state): State<CoreState>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    require_admin(&state, &headers).await?;
    let body = parse_admin_create_user_body(&raw_body).map_err(HttpErr)?;
    let user = create_user(&state, &body.username, &body.password, body.is_admin).await?;
    Ok(json_response(
        StatusCode::CREATED,
        envelope_parts(public_user_json(&user), "created", 201),
    ))
}

async fn admin_set_user_role(
    State(state): State<CoreState>,
    path: Path<HashMap<String, String>>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    let admin = require_admin(&state, &headers).await?;
    let user_id = parse_path_i64(&path, "user_id")?;
    let body = parse_admin_set_role_body(&raw_body).map_err(HttpErr)?;
    let user = set_user_role_tx(&state.sqlite, user_id, body.is_admin, admin.id).await?;
    Ok(Json(envelope_parts(public_user_json(&user), "role_updated", 200)).into_response())
}

async fn admin_revoke_sessions(
    State(state): State<CoreState>,
    path: Path<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, HttpErr> {
    let admin = require_admin(&state, &headers).await?;
    let user_id = parse_path_i64(&path, "user_id")?;
    let revoked = revoke_user_sessions(&state.sqlite, user_id, admin.id).await?;
    Ok(Json(envelope_parts(
        json!({ "revoked": revoked }),
        "sessions_revoked",
        200,
    ))
    .into_response())
}

async fn admin_delete_user(
    State(state): State<CoreState>,
    path: Path<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, HttpErr> {
    let admin = require_admin(&state, &headers).await?;
    let user_id = parse_path_i64(&path, "user_id")?;
    delete_user_tx(&state.sqlite, user_id, admin.id).await?;
    Ok(Json(envelope_parts(Value::Null, "deleted", 200)).into_response())
}

async fn admin_reset_password(
    State(state): State<CoreState>,
    path: Path<HashMap<String, String>>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    let admin = require_admin(&state, &headers).await?;
    let user_id = parse_path_i64(&path, "user_id")?;
    let body = parse_admin_reset_password_body(&raw_body).map_err(HttpErr)?;
    if user_id == admin.id {
        return Err(ApiError::bad_request("修改自己的密码请使用「修改密码」").into());
    }
    admin_set_password_tx(&state.sqlite, user_id, &body.new_password).await?;
    Ok(Json(envelope_parts(Value::Null, "password_reset", 200)).into_response())
}

async fn list_api_tokens(
    State(state): State<CoreState>,
    headers: HeaderMap,
) -> Result<Response, HttpErr> {
    let user = require_user(&state, &headers).await?;
    let rows = sqlx::query(
        "SELECT id, name, token_prefix, scope, expires_at, created_at, last_used_at \
         FROM api_tokens WHERE user_id = ? ORDER BY id DESC",
    )
    .bind(user.id)
    .fetch_all(&state.sqlite)
    .await?;
    let items: Vec<Value> = rows.iter().map(api_token_json).collect();
    Ok(Json(envelope(json!(items))).into_response())
}

async fn create_api_token(
    State(state): State<CoreState>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Result<Response, HttpErr> {
    let user = require_user(&state, &headers).await?;
    let body = parse_create_api_token_body(&raw_body).map_err(HttpErr)?;
    let label = body.name.trim();
    if label.is_empty() {
        return Err(ApiError::bad_request("请填写令牌名称").into());
    }
    if label.chars().count() > 40 {
        return Err(ApiError::bad_request("令牌名称最多 40 个字符").into());
    }
    let scope = body.scope.trim().to_ascii_lowercase();
    if scope != API_TOKEN_SCOPE_READ && scope != API_TOKEN_SCOPE_FULL {
        return Err(ApiError::bad_request("scope 必须是 read 或 full").into());
    }

    let raw = format!("{API_TOKEN_PREFIX}{}", AuthService::generate_token());
    let prefix = &raw[..API_TOKEN_PREFIX.len() + 6];
    let token_hash = state.auth.hash_token(&raw);
    let expires_at = AuthService::add_days_sql(API_TOKEN_DAYS);

    let inserted = sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, token_prefix, scope, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(label)
    .bind(&token_hash)
    .bind(prefix)
    .bind(&scope)
    .bind(&expires_at)
    .execute(&state.sqlite)
    .await?;
    let row = sqlx::query(
        "SELECT id, name, token_prefix, scope, expires_at, created_at, last_used_at \
         FROM api_tokens WHERE id = ?",
    )
    .bind(inserted.last_insert_rowid())
    .fetch_one(&state.sqlite)
    .await?;
    let mut data = api_token_json(&row);
    data["token"] = json!(raw);
    Ok(json_response(
        StatusCode::CREATED,
        envelope_parts(data, "created", 201),
    ))
}

async fn delete_api_token(
    State(state): State<CoreState>,
    path: Path<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, HttpErr> {
    let user = require_user(&state, &headers).await?;
    let token_id = parse_path_i64(&path, "token_id")?;
    let res = sqlx::query("DELETE FROM api_tokens WHERE id = ? AND user_id = ?")
        .bind(token_id)
        .bind(user.id)
        .execute(&state.sqlite)
        .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found("令牌不存在").into());
    }
    Ok(Json(envelope_parts(Value::Null, "deleted", 200)).into_response())
}

#[cfg(test)]
mod tests;
