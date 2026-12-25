#![allow(dead_code)]

use std::path::PathBuf;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

use rexhub_core::AppPaths;
use rexhub_core::CoreState;

pub struct Env {
    pub _dir: TempDir,
    pub core: CoreState,
    pub app: Router,
    pub admin_token: String,
    pub user_token: String,
}

pub async fn make_env() -> Env {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::for_test(dir.path());
    let core = CoreState::init_with_paths(paths).await.unwrap();
    let admin_id = create_user_row(&core, "admin", true).await;
    let user_id = create_user_row(&core, "alice", false).await;
    let admin_token = core.auth.create_session(admin_id, 30).await.unwrap();
    let user_token = core.auth.create_session(user_id, 30).await.unwrap();
    let app = rexhub_system::router(core.clone());
    Env {
        _dir: dir,
        core,
        app,
        admin_token,
        user_token,
    }
}

pub async fn create_user_row(core: &CoreState, username: &str, is_admin: bool) -> i64 {
    let res = sqlx::query("INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, ?)")
        .bind(username)
        .bind("test-hash")
        .bind(if is_admin { 1i64 } else { 0i64 })
        .execute(&core.sqlite)
        .await
        .unwrap();
    res.last_insert_rowid()
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub bytes: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|e| {
            panic!(
                "response not JSON ({e}): {:?}",
                String::from_utf8_lossy(&self.bytes)
            )
        })
    }

    pub fn detail(&self) -> String {
        self.json()["detail"].as_str().unwrap_or("").to_string()
    }
}

pub async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Resp {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        bytes,
    }
}

pub async fn call_json(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Value,
) -> Resp {
    call(
        app,
        method,
        uri,
        token,
        Some("application/json"),
        serde_json::to_vec(&body).unwrap(),
    )
    .await
}

pub async fn get(app: &Router, uri: &str, token: Option<&str>) -> Resp {
    call(app, Method::GET, uri, token, None, Vec::new()).await
}

pub fn multipart_body(boundary: &str, fields: &[(&str, Option<&str>, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, filename, data) in fields {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match filename {
            Some(fname) => {
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\nContent-Type: application/zip\r\n\r\n"
                    )
                    .as_bytes(),
                );
            }
            None => {
                out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                );
            }
        }
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

pub fn backups_dir(core: &CoreState) -> PathBuf {
    core.paths.backups_dir.clone()
}
