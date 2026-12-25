use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::multipart::Field;
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::{HeaderMap, header};
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::postgres::{PgConnectOptions, PgConnection};

use rexhub_core::CoreState;
use rexhub_core::serde_util::parse_i64;
use rexhub_core::settings::{BITMAGNET_DB_KEY, RESOURCE_DB_KEY, now_iso_utc};

use crate::backup::{
    self, BackupError, get_progress, import_resource_zip, import_uploaded_stream, list_backups,
};
use crate::state::SystemState;
use crate::util::{
    HError, HResult, PField, as_bool, envelope_ok, envelope_ok200_fail, parse_pydantic_body,
    py_str, redact_dsn, require_admin_routes, require_user,
};

#[derive(Debug, Clone, Copy)]
pub struct DbSpec {
    pub prefix: &'static str,
    pub setting_key: &'static str,
    pub kind: &'static str,
    pub dsn_required_detail: &'static str,
    pub refused_hint: &'static str,
}

pub const RESOURCE_SPEC: DbSpec = DbSpec {
    prefix: "/api/settings/resource-db",
    setting_key: RESOURCE_DB_KEY,
    kind: backup::KIND_RESOURCE,
    dsn_required_detail: "请先启用并保存色花资源库连接",
    refused_hint: "连接被拒绝：请确认 Postgres 已启动且端口正确（色花常用 5435）",
};

pub const BITMAGNET_SPEC: DbSpec = DbSpec {
    prefix: "/api/settings/bitmagnet-db",
    setting_key: BITMAGNET_DB_KEY,
    kind: backup::KIND_BITMAGNET,
    dsn_required_detail: "请先启用并保存 Bitmagnet 连接",
    refused_hint: "连接被拒绝：请确认 Bitmagnet Postgres 已启动且端口正确（默认 5432）",
};

pub struct DbConfigBody {
    pub enabled: bool,
    pub dsn: String,
    pub note: String,
}

pub struct DbBackupImportBody {
    pub filename: String,
}

fn db_config_specs() -> [PField; 3] {
    [
        PField::Bool {
            name: "enabled",
            alias: None,
            default: Some(false),
        },
        PField::Str {
            name: "dsn",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
        PField::Str {
            name: "note",
            alias: None,
            required: false,
            min: 0,
            default: "",
        },
    ]
}

async fn parse_db_config_body(req: Request) -> HResult<DbConfigBody> {
    let vals = parse_pydantic_body(req, &db_config_specs()).await?;
    Ok(DbConfigBody {
        enabled: vals[0].as_bool().unwrap_or(false),
        dsn: vals[1].as_str().unwrap_or("").to_string(),
        note: vals[2].as_str().unwrap_or("").to_string(),
    })
}

async fn parse_import_body(req: Request) -> HResult<DbBackupImportBody> {
    let vals = parse_pydantic_body(
        req,
        &[PField::Str {
            name: "filename",
            alias: None,
            required: true,
            min: 1,
            default: "",
        }],
    )
    .await?;
    Ok(DbBackupImportBody {
        filename: vals
            .into_iter()
            .next()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
    })
}

pub fn router() -> axum::Router<Arc<SystemState>> {
    let mut r = axum::Router::new();
    for spec in [RESOURCE_SPEC, BITMAGNET_SPEC] {
        r = r.merge(build_db_router(spec));
    }
    r
}

fn map_backup_err(e: BackupError, prefix: &str) -> HError {
    match e {
        BackupError::Value(m) => HError::bad_request(m),
        BackupError::Other(m) => HError::internal(format!("{prefix}{}", redact_dsn(&m))),
    }
}

/// Python `export_backup` / `import_backup` put `_dsn_or_400()` inside `try ... except Exception`,
/// so FastAPI HTTPException(400) is caught by `except Exception` and re-raised as HTTP 500 with
/// `"导出失败：400: ..."` / `"导入失败：400: ..."`. `upload_import_backup` calls `_dsn_or_400()`
/// outside `try`, yielding a plain 400.
async fn dsn_for_export_or_import(core: &CoreState, spec: &DbSpec, verb: &str) -> HResult<String> {
    let raw = core.settings.get_dict(spec.setting_key).await;
    let dsn = py_str(raw.get("dsn")).trim().to_string();
    let enabled = as_bool(raw.get("enabled"), false);
    if !enabled || dsn.is_empty() {
        return Err(HError::internal(format!(
            "{verb}失败：400: {}",
            spec.dsn_required_detail
        )));
    }
    Ok(dsn)
}

async fn dsn_or_400_direct(core: &CoreState, spec: &DbSpec) -> HResult<String> {
    let raw = core.settings.get_dict(spec.setting_key).await;
    let dsn = py_str(raw.get("dsn")).trim().to_string();
    let enabled = as_bool(raw.get("enabled"), false);
    if !enabled || dsn.is_empty() {
        return Err(HError::bad_request(spec.dsn_required_detail));
    }
    Ok(dsn)
}

fn build_db_router(spec: DbSpec) -> axum::Router<Arc<SystemState>> {
    let base = spec.prefix;
    axum::Router::new()
        .route(base, get({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap| {
                async move {
                    let user = require_user(&app.core, &headers).await?;
                    let raw = app.core.settings.get(spec.setting_key).await?.unwrap_or_else(|| json!({}));
                    let enabled = as_bool(raw.get("enabled"), false);
                    let mut dsn = py_str(raw.get("dsn"));
                    let note = py_str(raw.get("note"));
                    let configured = enabled && !dsn.trim().is_empty();
                    if !user.is_admin {
                        dsn = String::new();
                    }
                    let msg = if configured { "configured" } else { "not_configured" };
                    Ok::<Response, HError>(envelope_ok(
                        json!({
                            "enabled": enabled,
                            "dsn": dsn,
                            "note": note,
                            "configured": configured,
                        }),
                        msg,
                    ))
                }
            }
        }).put({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap, req: Request| {
                async move {
                    require_admin_routes(&app.core, &headers).await?;
                    let body = parse_db_config_body(req).await?;
                    let val = json!({
                        "enabled": body.enabled,
                        "dsn": body.dsn,
                        "note": body.note,
                    });
                    let saved = app.core.settings.put(spec.setting_key, val).await?;
                    app.core.pg.invalidate_setting(spec.setting_key);
                    let configured = body.enabled && !body.dsn.trim().is_empty();
                    let mut data = saved.as_object().cloned().unwrap_or_default();
                    data.insert("configured".into(), Value::Bool(configured));
                    data.insert("updated_at".into(), Value::String(now_iso_utc()));
                    Ok::<Response, HError>(envelope_ok(Value::Object(data), "saved"))
                }
            }
        }))
        .route(&format!("{base}/test"), post({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap, req: Request| {
                async move {
                    require_admin_routes(&app.core, &headers).await?;
                    let body = parse_db_config_body(req).await?;
                    test_postgres_dsn(&body.dsn, spec.refused_hint).await
                }
            }
        }))
        .route(&format!("{base}/backups"), get({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap| {
                async move {
                    require_admin_routes(&app.core, &headers).await?;
                    let items = list_backups(&app.core, spec.kind)
                        .map_err(|e| map_backup_err(e, ""))?;
                    Ok::<Response, HError>(envelope_ok(json!({ "items": items }), "ok"))
                }
            }
        }))
        .route(&format!("{base}/backups/progress"), get({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap| {
                async move {
                    require_admin_routes(&app.core, &headers).await?;
                    Ok::<Response, HError>(envelope_ok(get_progress(&app.progress, spec.kind), "ok"))
                }
            }
        }))
        .route(&format!("{base}/backups/export"), post({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap| {
                async move {
                    require_admin_routes(&app.core, &headers).await?;
                    let dsn = dsn_for_export_or_import(&app.core, &spec, "导出").await?;
                    match backup::export_resource_zip(&app, &dsn, spec.kind).await {
                        Ok(res) => Ok::<Response, HError>(envelope_ok(res, "已导出到 backups")),
                        Err(e) => Err(map_backup_err(e, "导出失败：")),
                    }
                }
            }
        }))
        .route(&format!("{base}/backups/import"), post({
            move |State(app): State<Arc<SystemState>>, headers: HeaderMap, req: Request| {
                async move {
                    require_admin_routes(&app.core, &headers).await?;
                    let body = parse_import_body(req).await?;
                    let dsn = dsn_for_export_or_import(&app.core, &spec, "导入").await?;
                    match import_resource_zip(&app, &dsn, body.filename.trim(), spec.kind).await {
                        Ok(res) => Ok::<Response, HError>(envelope_ok(res, "已从备份恢复资源数据")),
                        Err(e) => Err(map_backup_err(e, "导入失败：")),
                    }
                }
            }
        }))
        .route(
            &format!("{base}/backups/upload-import"),
            post({
                move |State(app): State<Arc<SystemState>>, headers: HeaderMap, req: Request| {
                    async move {
                        require_admin_routes(&app.core, &headers).await?;
                        handle_upload_import(app, headers, req, spec).await
                    }
                }
            })
            .layer(axum::extract::DefaultBodyLimit::disable()),
        )
}

async fn handle_upload_import(
    app: Arc<SystemState>,
    _headers: HeaderMap,
    req: Request,
    spec: DbSpec,
) -> HResult<Response> {
    let mut multipart = Multipart::from_request(req, &())
        .await
        .map_err(|_| HError::missing_param("file", "body"))?;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| HError::bad_request(format!("读取上传内容失败: {e}")))?
    {
        if field.name() == Some("file") {
            return process_upload_field(app, field, spec).await;
        }
    }
    Err(HError::missing_param("file", "body"))
}

async fn process_upload_field(
    app: Arc<SystemState>,
    field: Field<'_>,
    spec: DbSpec,
) -> HResult<Response> {
    let expected_bytes: Option<u64> = field
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_i64(&Value::String(s.to_string())))
        .and_then(|n| u64::try_from(n).ok());
    let dsn = dsn_or_400_direct(&app.core, &spec).await?;
    let chunks = futures::stream::unfold(field, |mut f| async move {
        match f.chunk().await {
            Ok(Some(chunk)) => Some((Ok(chunk.to_vec()), f)),
            Ok(None) => None,
            Err(e) => {
                let err = BackupError::Other(format!("读取上传内容失败: {e}"));
                Some((Err(err), f))
            }
        }
    });
    match import_uploaded_stream(&app, spec.kind, &dsn, expected_bytes, chunks).await {
        Ok(restored) => Ok(envelope_ok(restored, "已上传并恢复资源数据")),
        Err(e) => Err(map_backup_err(e, "导入失败：")),
    }
}

pub async fn test_postgres_dsn(dsn: &str, refused_hint: &str) -> HResult<Response> {
    let trimmed = dsn.trim();
    if trimmed.is_empty() {
        return Err(HError::bad_request("请填写连接信息"));
    }
    let fut = async {
        let opts = PgConnectOptions::from_str(trimmed).map_err(|e| e.to_string())?;
        let mut conn = PgConnection::connect_with(&opts)
            .await
            .map_err(|e| e.to_string())?;
        let res = sqlx::query("SELECT 1")
            .execute(&mut conn)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string());
        let _ = conn.close().await;
        res
    };
    let outcome = tokio::time::timeout(Duration::from_secs(5), fut).await;
    let err_raw = match outcome {
        Ok(Ok(_)) => return Ok(envelope_ok(json!({ "ok": true }), "可以连接")),
        Ok(Err(raw)) => {
            if raw.trim().is_empty() {
                "连接失败".to_string()
            } else {
                raw
            }
        }
        Err(_) => "timeout".to_string(),
    };
    let low = err_raw.to_ascii_lowercase();
    let msg = if low.contains("password authentication failed") {
        "密码认证失败：密码不对，或该库实际需要密码".to_string()
    } else if low.contains("no password supplied") {
        "服务器要求密码：本机 psql 可能免密，但从本机 API 连 192.168.x 等远程地址通常必须填密码"
            .to_string()
    } else if low.contains("could not translate host")
        || low.contains("name or service not known")
        || low.contains("failed to lookup address information")
    {
        "主机无法解析：请检查主机地址".to_string()
    } else if low.contains("connection refused") {
        refused_hint.to_string()
    } else if low.contains("timeout") {
        "连接超时：请确认主机/防火墙/端口可达".to_string()
    } else {
        redact_dsn(&err_raw)
    };
    Ok(envelope_ok200_fail(&msg))
}
