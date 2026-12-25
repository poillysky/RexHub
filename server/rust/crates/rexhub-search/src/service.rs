use serde_json::Value;

use rexhub_core::serde_util::parse_i64;
use rexhub_core::{ApiError, ApiResult, CoreState};

use crate::common::py_str_or_empty;
use crate::resource_service::{SearchParams, SvcError};

fn opt_str_arg(args: &Value, key: &str) -> Option<String> {
    match args.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(py_str_or_empty(Some(other))),
    }
}

fn str_arg(args: &Value, key: &str, default: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| default.to_string())
}

fn i64_arg(args: &Value, key: &str, default: i64) -> i64 {
    args.get(key).and_then(parse_i64).unwrap_or(default)
}

fn bool_arg(args: &Value, key: &str, default: bool) -> bool {
    match args.get(key) {
        None | Some(Value::Null) => default,
        Some(v) => rexhub_core::serde_util::parse_python_bool(v),
    }
}

fn svc_err_to_api(e: SvcError) -> ApiError {
    match e {
        SvcError::Unavailable(msg) => ApiError::service_unavailable(msg),
        SvcError::ValueError(msg) => ApiError::bad_request(msg),
        SvcError::Db(msg) => ApiError::internal(msg),
    }
}

#[derive(Clone)]
pub struct SearchService {
    pub(crate) state: CoreState,
}

impl SearchService {
    pub fn new(state: CoreState) -> Self {
        Self { state }
    }

    pub async fn search_resources(&self, args: &Value) -> ApiResult<Value> {
        let region = opt_str_arg(args, "region")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let sp = SearchParams {
            keyword: str_arg(args, "keyword", ""),
            p: i64_arg(args, "p", 1),
            ps: i64_arg(args, "ps", 10),
            sort_type: str_arg(args, "sort_type", "default"),
            filter_time: str_arg(args, "filter_time", "all"),
            filter_size: str_arg(args, "filter_size", "all"),
            match_mode: str_arg(args, "match_mode", "exact"),
            with_total_count: bool_arg(args, "with_total_count", true),
            count_only: bool_arg(args, "count_only", false),
            prefer_chinese: bool_arg(args, "prefer_chinese", false),
            prefer_crack: bool_arg(args, "prefer_crack", false),
            japan_censored: bool_arg(args, "japan_censored", false),
            region,
            include_optional_boards: bool_arg(args, "include_optional_boards", true),
            ai_fast: bool_arg(args, "ai_fast", false),
        };
        crate::resource_service::search_resources(&self.state, &sp)
            .await
            .map_err(svc_err_to_api)
    }

    pub async fn resource_by_hash(&self, args: &Value) -> ApiResult<Value> {
        let hash = str_arg(args, "hash", "");
        match crate::resource_service::resource_by_hash(&self.state, &hash).await {
            Ok(Some(v)) => Ok(v),
            Ok(None) => Ok(Value::Null),
            Err(e) => Err(svc_err_to_api(e)),
        }
    }

    pub async fn browse_resources(&self, args: &Value) -> ApiResult<Value> {
        crate::resource_service::browse_resources(
            &self.state,
            i64_arg(args, "p", 1),
            i64_arg(args, "ps", 10),
            opt_str_arg(args, "link_kind").as_deref(),
            opt_str_arg(args, "board_fid").as_deref(),
            opt_str_arg(args, "board").as_deref(),
            opt_str_arg(args, "board_parent").as_deref(),
            opt_str_arg(args, "keyword").as_deref(),
            bool_arg(args, "with_total_count", false),
        )
        .await
        .map_err(svc_err_to_api)
    }

    pub async fn bitmagnet_search(&self, args: &Value) -> ApiResult<Value> {
        let kw = str_arg(args, "keyword", "");
        let res = crate::bm_client::search(
            &self.state,
            &kw,
            i64_arg(args, "page", 1),
            &str_arg(args, "sort_type", "default"),
            &str_arg(args, "filter_time", "all"),
            &str_arg(args, "filter_size", "all"),
            None,
        )
        .await;
        res.map_err(|msg| {
            let code = if msg.contains("未配置") || msg.contains("启用并填写") {
                400
            } else {
                502
            };
            ApiError::new(
                axum::http::StatusCode::from_u16(code)
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                msg,
            )
        })
    }

    pub async fn bitmagnet_get(&self, args: &Value) -> ApiResult<Value> {
        let hash = str_arg(args, "hash", "");
        crate::bm_client::get(&self.state, &hash)
            .await
            .map_err(|msg| {
                let code = if msg.contains("未找到") {
                    404
                } else if msg.contains("无效") || msg.contains("未配置") {
                    400
                } else {
                    502
                };
                ApiError::new(
                    axum::http::StatusCode::from_u16(code)
                        .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                    msg,
                )
            })
    }

    pub async fn cloudsaver_search(&self, args: &Value) -> ApiResult<Value> {
        let kw = str_arg(args, "keyword", "");
        crate::cloudsaver_client::search(&self.state, &kw, 0)
            .await
            .map_err(|msg| {
                let bad_input = msg.contains("未启用")
                    || msg.contains("未配置")
                    || msg.contains("为空")
                    || msg.contains("账号");
                if bad_input {
                    ApiError::bad_request(msg)
                } else {
                    ApiError::bad_gateway(msg)
                }
            })
    }

    pub async fn run_scope_search(&self, args: &Value) -> ApiResult<Value> {
        crate::scope::run_scope_search(&self.state, args).await
    }
}
