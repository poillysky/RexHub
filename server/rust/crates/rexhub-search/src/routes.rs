use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use regex::Regex;
use serde_json::{Value, json};

use rexhub_core::auth::AuthUser;
use rexhub_core::avdb::{AVDB_KEY, AvdbClient, normalize_base as avdb_normalize_base};
use rexhub_core::response::{envelope_parts, raw_json_response};
use rexhub_core::serde_util::QueryMap;
use rexhub_core::{ApiError, CoreState};

use crate::common::{py_str_or_empty, py_truthy, quote_safe};
use crate::resource_service::{SearchParams, SvcError};
use crate::service::SearchService;
use crate::validate::{Body, Q};
use crate::{
    bm_client, cloudsaver_client as cs, native_search, p2p_client, prefix_ranges, prefix_service,
    resource_service, scope,
};

static HASH_40_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"^[a-fA-F0-9]{40}$").unwrap());

fn env_wrap(data: Value, message: &str) -> Response {
    axum::Json(envelope_parts(data, message, 200)).into_response()
}

fn api_err(e: ApiError) -> Response {
    e.into_response()
}

fn http_err(status: u16, detail: impl Into<String>) -> Response {
    ApiError::new(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        detail,
    )
    .into_response()
}

async fn user_app(state: &CoreState, headers: &HeaderMap) -> Result<AuthUser, Response> {
    state
        .auth
        .require_session_with(headers, "未登录")
        .await
        .map_err(api_err)
}

async fn admin_app(state: &CoreState, headers: &HeaderMap) -> Result<AuthUser, Response> {
    let u = user_app(state, headers).await?;
    if !u.is_admin {
        return Err(api_err(ApiError::forbidden("需要管理员权限")));
    }
    Ok(u)
}

async fn session_guard(state: &CoreState, headers: &HeaderMap) -> Result<AuthUser, Response> {
    state.auth.require_session(headers).await.map_err(api_err)
}

fn flag_str(s: &str) -> bool {
    matches!(s, "1" | "true" | "True")
}

fn opt_trim_nonempty(s: Option<&str>) -> Option<String> {
    let t = s.unwrap_or("").trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

// ---------------------------------------------------------------------------
// Prefix & PG resources (resource_routes.py — require_user / require_admin from app.auth.routes)
// ---------------------------------------------------------------------------

async fn r_prefix_covers(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let user = match user_app(&svc.state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let prefix = q.req_str("prefix", Some(1), Some(40));
    let codes = q.req_str("codes", Some(1), None);
    let bust = q.str_or("bust", "0", None);
    let region = q.str_or("region", "", None);
    let prefix = match q.finish(prefix) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let do_bust = flag_str(&bust) && user.is_admin;
    let code_list: Vec<String> = codes
        .split(',')
        .map(|c| c.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let region_key = opt_trim_nonempty(Some(&region));
    match prefix_service::covers_for_codes(
        &svc.state,
        &prefix,
        &code_list,
        do_bust,
        region_key.as_deref(),
    )
    .await
    {
        Ok(data) => env_wrap(data, "success"),
        Err((code, msg)) => http_err(code, msg),
    }
}

async fn r_prefix_range_get(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    let user = match user_app(&svc.state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let prefix = q.req_str("prefix", Some(1), Some(40));
    let refresh = q.str_or("refresh", "0", None);
    let prefix = match q.finish(prefix) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if flag_str(&refresh) && user.is_admin {
        let has_pool = svc
            .state
            .pg
            .pool(&svc.state.settings, "resource_db")
            .await
            .ok()
            .flatten()
            .is_some();
        if !has_pool {
            // Python refresh_from_db raises ResourceDbUnavailable; route falls back to
            // cached range if present, otherwise returns 503 with the DB message.
            return match prefix_ranges::get_range(&svc.state, &prefix) {
                Some(data) => env_wrap(data, "success"),
                None => http_err(503, crate::pgutil::RESOURCE_DB_UNAVAILABLE),
            };
        }
        prefix_ranges::refresh_from_db(&svc.state, true).await;
    }
    match prefix_ranges::get_range(&svc.state, &prefix) {
        Some(data) => env_wrap(data, "success"),
        None => env_wrap(
            json!({
                "prefix": prefix_ranges::norm_prefix(&prefix),
                "from": 0, "to": 0, "pad": 3, "total": 0, "skip": true
            }),
            "success",
        ),
    }
}

async fn r_prefix_range_put(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let prefix = q.req_str("prefix", Some(1), Some(40));
    let pad = q.req_int("pad", Some(1), Some(8));
    let lock = q.int_or("lock", 1, Some(0), Some(1));
    let prefix = match q.finish((prefix, pad, lock)) {
        Ok(v) => v.0,
        Err(r) => return r,
    };
    match prefix_ranges::set_pad(&svc.state, &prefix, pad, lock != 0) {
        Some(data) => env_wrap(data, "success"),
        None => http_err(404, "未知前缀"),
    }
}

async fn r_prefix(State(svc): State<SearchService>, headers: HeaderMap, raw: RawQuery) -> Response {
    let user = match user_app(&svc.state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let prefix = q.req_str("prefix", Some(1), Some(40));
    let p = q.int_or("p", 1, Some(1), None);
    let ps = q.int_or("ps", 60, Some(1), Some(120));
    let bust = q.str_or("bust", "0", None);
    let region = q.str_or("region", "", None);
    let (prefix, p, ps) = match q.finish((prefix, p, ps)) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let do_bust = flag_str(&bust) && user.is_admin;
    let region_key = opt_trim_nonempty(Some(&region));
    if do_bust {
        prefix_service::clear_prefix_cache(&prefix, region_key.as_deref());
    }
    let offset = (p - 1).saturating_mul(ps);
    match prefix_service::list_prefix_resources(
        &svc.state,
        &prefix,
        ps,
        offset,
        do_bust,
        region_key.as_deref(),
    )
    .await
    {
        Ok(data) => {
            let mut obj = data.as_object().cloned().unwrap_or_default();
            obj.insert("page".into(), json!(p));
            obj.insert("page_size".into(), json!(ps));
            obj.insert("prefix".into(), json!(prefix.trim()));
            env_wrap(Value::Object(obj), "success")
        }
        Err((code, msg)) => http_err(code, msg),
    }
}

async fn r_browse(State(svc): State<SearchService>, headers: HeaderMap, raw: RawQuery) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let p = q.int_or("p", 1, Some(1), None);
    let ps = q.int_or("ps", 10, Some(1), Some(500));
    let link_kind = q.opt_str("link_kind", None, None);
    let board_fid = q.opt_str("board_fid", None, None);
    let board = q.opt_str("board", None, None);
    let board_parent = q.opt_str("board_parent", None, None);
    let keyword = q.opt_str("keyword", None, Some(100));
    let wtc = q.str_or("withTotalCount", "0", None);
    let (p, ps) = match q.finish((p, ps)) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match resource_service::browse_resources(
        &svc.state,
        p,
        ps,
        link_kind.as_deref(),
        board_fid.as_deref(),
        board.as_deref(),
        board_parent.as_deref(),
        keyword.as_deref(),
        flag_str(&wtc),
    )
    .await
    {
        Ok(data) => env_wrap(data, "success"),
        Err(SvcError::Unavailable(m)) => http_err(503, m),
        Err(e) => {
            let msg = e.db_msg().to_string();
            if msg.contains("statement timeout") || msg.contains("canceling statement") {
                http_err(500, "浏览查询超时，请稍后重试或缩小范围".to_string())
            } else {
                http_err(500, msg)
            }
        }
    }
}

async fn r_resources_search(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let keyword = q.req_str("keyword", Some(2), Some(160));
    let p = q.int_or("p", 1, Some(1), None);
    let ps = q.int_or("ps", 10, Some(1), Some(80));
    let sort_type = q.str_or("sortType", "default", None);
    let filter_time = q.str_or("filterTime", "all", None);
    let filter_size = q.str_or("filterSize", "all", None);
    let match_mode = q.str_or("matchMode", "exact", None);
    let wtc = q.str_or("withTotalCount", "1", None);
    let count_only_s = q.str_or("countOnly", "0", None);
    let jp = q.str_or("jp", "0", None);
    let cn = q.str_or("cn", "0", None);
    let ck = q.str_or("ck", "0", None);
    let yc = q.str_or("yc", "0", None);
    let region = q.str_or("region", "", None);
    let optb = q.str_or("optb", "1", None);
    let (keyword, p, ps) = match q.finish((keyword, p, ps)) {
        Ok(v) => v,
        Err(r) => return r,
    };

    let count_only = count_only_s == "1";
    let japan = jp == "1";
    let sp = SearchParams {
        keyword: keyword.clone(),
        p,
        ps,
        sort_type: sort_type.clone(),
        filter_time,
        filter_size,
        match_mode: match_mode.clone(),
        with_total_count: if count_only { true } else { wtc != "0" },
        count_only,
        prefer_chinese: japan && cn == "1",
        prefer_crack: japan && ck == "1",
        japan_censored: yc == "1",
        region: opt_trim_nonempty(Some(&region)),
        include_optional_boards: optb != "0",
        ai_fast: false,
    };
    match resource_service::search_resources(&svc.state, &sp).await {
        Ok(data) => env_wrap(data, "success"),
        Err(SvcError::ValueError(m)) => http_err(400, m),
        Err(SvcError::Unavailable(m)) => http_err(503, m),
        Err(SvcError::Db(m)) => {
            let low = m.to_lowercase();
            if low.contains("statement timeout") || low.contains("canceling statement") {
                env_wrap(
                    json!({
                        "keywords": [keyword],
                        "resources": [],
                        "total_count": 0,
                        "has_more": false,
                        "page": p.max(1),
                        "page_size": ps,
                        "match_mode": match_mode,
                        "timedOut": true,
                    }),
                    "色花堂搜索超时",
                )
            } else {
                http_err(500, m)
            }
        }
    }
}

async fn r_resource_detail(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    Path(hash): Path<String>,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    match svc.resource_by_hash(&json!({"hash": hash})).await {
        Ok(v) if v.is_null() => http_err(404, "资源不存在"),
        Ok(v) => env_wrap(v, "success"),
        Err(e) => api_err(e),
    }
}

// ---------------------------------------------------------------------------
// Magnet / Bitmagnet (magnet_routes.py)
// ---------------------------------------------------------------------------

async fn r_magnet_search(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let keyword = q.req_str("keyword", Some(1), Some(200));
    let page = q.int_or("page", 1, Some(1), Some(500));
    let sort_type = q.str_or("sortType", "default", Some(20));
    let filter_time = q.str_or("filterTime", "all", Some(20));
    let filter_size = q.str_or("filterSize", "all", Some(20));
    let (keyword, page) = match q.finish((keyword, page)) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match bm_client::search(
        &svc.state,
        &keyword,
        page,
        &sort_type,
        &filter_time,
        &filter_size,
        None,
    )
    .await
    {
        Ok(data) => env_wrap(data, "success"),
        Err(msg) => {
            let code = if msg.contains("未配置") || msg.contains("启用并填写") {
                400
            } else {
                502
            };
            http_err(code, msg)
        }
    }
}

async fn r_magnet_detail(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let hash = q.req_str("hash", Some(8), Some(64));
    let hash = match q.finish(hash) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match bm_client::get(&svc.state, &hash).await {
        Ok(data) => env_wrap(data, "success"),
        Err(msg) => {
            let code = if msg.contains("未找到") {
                404
            } else if msg.contains("无效") || msg.contains("未配置") {
                400
            } else {
                502
            };
            http_err(code, msg)
        }
    }
}

async fn r_magnet_resolve(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let path = q.req_str("path", Some(8), Some(200));
    let _keyword = q.str_or("keyword", "", Some(120));
    let path = match q.finish(path) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let lower = path.trim().to_lowercase();
    let h = lower.strip_prefix("/detail/").unwrap_or(&lower).to_string();
    if !HASH_40_RE.is_match(&h) {
        return http_err(400, "无效 infoHash");
    }
    let magnet = bm_client::magnet_uri(&h, &h, 0);
    env_wrap(
        json!({
            "path": h,
            "magnet": magnet,
            "magnets": [magnet],
            "detailUrl": "",
            "cached": true,
        }),
        "bitmagnet 无需 resolve，已由 infoHash 生成",
    )
}

pub(crate) async fn magnet_preview_inner(
    state: &CoreState,
    hash_raw: &str,
    url_override: Option<&str>,
) -> Response {
    let h = hash_raw.trim().to_lowercase();
    if !HASH_40_RE.is_match(&h) {
        return http_err(400, "无效 infoHash");
    }
    let empty_base = || {
        json!({
            "hash": h, "name": "", "file_type": "unknown", "screenshots": [], "error": ""
        })
    };

    let magnet = format!("magnet:?xt=urn:btih:{h}");
    let url = url_override.map(str::to_string).unwrap_or_else(|| {
        format!(
            "https://whatslink.info/api/v1/link?url={}",
            quote_safe(&magnet)
        )
    });

    let proxy_url = state
        .http
        .proxy_url(&state.settings, &state.json, &state.paths)
        .await;
    let mut last_err = String::new();
    let mut fetched: Option<Value> = None;

    let mut modes: Vec<Option<String>> = Vec::new();
    if proxy_url.is_some() {
        modes.push(proxy_url.clone());
    }
    modes.push(None);

    for mode_proxy in modes {
        let mut opts = rexhub_core::http::HttpClientOptions::new()
            .with_timeout_secs(8)
            .with_redirects(true, 10);
        if let Some(ref p) = mode_proxy {
            opts = opts.with_proxy(p.clone());
        }
        let client = state.http.client(opts);
        let result = tokio::time::timeout(Duration::from_secs(9), async {
            client.get(&url).send().await
        })
        .await;
        let resp = match result {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                last_err = rexhub_core::error::sanitize_reqwest_error(&e);
                continue;
            }
            Err(_) => {
                last_err = "timed out".to_string();
                continue;
            }
        };
        let status = resp.status().as_u16();
        if status >= 400 {
            last_err = format!("status {status}");
            continue;
        }
        match resp.json::<Value>().await {
            Ok(v) => {
                fetched = Some(v);
                break;
            }
            Err(e) => {
                last_err = rexhub_core::error::sanitize_reqwest_error(&e);
            }
        }
    }

    let Some(raw) = fetched else {
        let mut out = empty_base();
        out["error"] = Value::String(last_err);
        return env_wrap(out, "empty");
    };

    if !raw.is_object() || raw.get("error").map(py_truthy).unwrap_or(false) {
        let mut out = empty_base();
        if raw.is_object() {
            let e_str = py_str_or_empty(raw.get("error"));
            out["error"] = Value::String(if e_str.is_empty() {
                "invalid".to_string()
            } else {
                e_str
            });
        } else {
            out["error"] = Value::String("invalid".to_string());
        }
        return env_wrap(out, "empty");
    }

    let mut screenshots = Vec::new();
    if let Some(arr) = raw.get("screenshots").and_then(Value::as_array) {
        for item in arr {
            if !item.is_object() {
                continue;
            }
            let shot = py_str_or_empty(item.get("screenshot")).trim().to_string();
            if shot.is_empty() {
                continue;
            }
            screenshots.push(json!({
                "time": item.get("time").cloned().unwrap_or(Value::Null),
                "screenshot": shot,
            }));
        }
    }
    let file_type = py_str_or_empty(raw.get("file_type"));
    let out = json!({
        "hash": h,
        "name": py_str_or_empty(raw.get("name")),
        "file_type": if file_type.is_empty() { "unknown" } else { &file_type },
        "size": raw.get("size").cloned().unwrap_or(Value::Null),
        "count": raw.get("count").cloned().unwrap_or(Value::Null),
        "screenshots": screenshots,
        "error": "",
    });
    let msg = if screenshots.is_empty() {
        "empty"
    } else {
        "success"
    };
    env_wrap(out, msg)
}

async fn r_magnet_preview(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let hash = q.req_str("hash", Some(8), Some(64));
    let hash = match q.finish(hash) {
        Ok(v) => v,
        Err(r) => return r,
    };
    magnet_preview_inner(&svc.state, &hash, None).await
}

async fn r_magnet_meta(State(svc): State<SearchService>, headers: HeaderMap) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    env_wrap(bm_client::meta(&svc.state).await, "success")
}

// ---------------------------------------------------------------------------
// Scope search (scope_routes.py — bare dict)
// ---------------------------------------------------------------------------

async fn r_search_scope(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let scope_p = q.str_or("scope", "movie", None);
    let keyword = q.req_str("keyword", Some(1), None);
    let page = q.int_or("page", 1, Some(1), Some(scope::SCOPE_MAX_PAGE));
    let page_size = q.int_or("page_size", 20, Some(1), Some(scope::SCOPE_MAX_PAGE_SIZE));
    let sort_type = q.str_or("sort_type", "relevance", None);
    let filter_time = q.str_or("filter_time", "all", None);
    let filter_size = q.str_or("filter_size", "all", None);
    let source = q.str_or("source", "all", None);
    let (keyword, page, page_size) = match q.finish((keyword, page, page_size)) {
        Ok(v) => v,
        Err(r) => return r,
    };

    match svc
        .run_scope_search(&json!({
            "scope": scope_p,
            "keyword": keyword,
            "page": page,
            "page_size": page_size,
            "sort_type": sort_type,
            "filter_time": filter_time,
            "filter_size": filter_size,
            "source": source,
        }))
        .await
    {
        Ok(val) => raw_json_response(val),
        Err(e)
            if e.status == StatusCode::BAD_REQUEST && e.detail_str() == Some("关键词不能为空") =>
        {
            // Python route raises uncaught ValueError for whitespace-only keyword -> 500 text/plain.
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
        Err(e) => api_err(e),
    }
}

// ---------------------------------------------------------------------------
// Native App search (rexhub/routers/search.py — bare response_model)
// ---------------------------------------------------------------------------

async fn r_native_search(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let qs = q.str_or("q", "", None);
    let svc_ids = q.str_or("svc", "", None);
    let offset = q.int_or("offset", 0, None, None);
    if let Err(r) = q.finish(()) {
        return r;
    }

    let trimmed: String = qs.trim().chars().take(120).collect();
    if trimmed.is_empty() {
        return http_err(400, "请输入搜索关键词");
    }
    let available = native_search::searchable_services(&svc.state);
    if available.is_empty() {
        return http_err(400, "还没有可搜索的服务，请先在服务管理里添加");
    }
    let chosen: std::collections::HashSet<String> = svc_ids
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let picked: Vec<Value> = available
        .into_iter()
        .filter(|it| chosen.is_empty() || chosen.contains(&py_str_or_empty(it.get("id"))))
        .collect();
    if picked.is_empty() {
        return http_err(400, "所选服务不可用于搜索");
    }
    let groups =
        native_search::run_native_search(&svc.state, &picked, &trimmed, offset.max(0)).await;
    raw_json_response(json!({"keyword": trimmed, "groups": groups}))
}

async fn r_native_search_services(
    State(svc): State<SearchService>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    raw_json_response(native_search::search_services_payload(&svc.state))
}

// ---------------------------------------------------------------------------
// AVDB settings / test / health (avdb_routes.py)
// ---------------------------------------------------------------------------

async fn r_avdb_health(State(svc): State<SearchService>, headers: HeaderMap) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    let client = AvdbClient::new(&svc.state);
    let cfg = client.get_config(true).await;
    if cfg.enabled
        && !cfg.base_url.is_empty()
        && cfg.api_key.as_deref().unwrap_or("").trim().is_empty()
    {
        // Python avdb_client.probe returns configured=False when api_key is missing.
        return env_wrap(
            json!({
                "ok": false,
                "configured": false,
                "baseUrl": cfg.base_url,
                "message": "未配置 API 令牌",
            }),
            "ok",
        );
    }
    env_wrap(client.health().await, "ok")
}

async fn r_avdb_get(State(svc): State<SearchService>, headers: HeaderMap) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    let client = AvdbClient::new(&svc.state);
    match serde_json::to_value(client.get_config(false).await) {
        Ok(v) => env_wrap(v, "ok"),
        Err(e) => http_err(500, e.to_string()),
    }
}

struct AvdbTestBodyData {
    base_url: String,
    api_key: String,
    timeout_sec: Option<f64>,
}

fn parse_avdb_test_body(bytes: &[u8]) -> Result<AvdbTestBodyData, Response> {
    let mut b = Body::parse_bytes(bytes)?;
    let base_url = b.str_or("baseUrl", "", 300);
    let api_key = b.str_or("apiKey", "", 200);
    let timeout_sec = b.opt_f64("timeoutSec", 5.0, 120.0);
    b.finish(AvdbTestBodyData {
        base_url,
        api_key,
        timeout_sec,
    })
}

async fn r_avdb_test(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let body = match parse_avdb_test_body(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let client = AvdbClient::new(&svc.state);
    let prev = client.get_config(true).await;
    let base = if body.base_url.trim().is_empty() {
        prev.base_url.clone()
    } else {
        let b = avdb_normalize_base(&body.base_url);
        if b.is_empty() {
            return http_err(400, "地址需为 http(s):// 开头的有效地址");
        }
        b
    };
    if base.is_empty() {
        return http_err(400, "请填写服务地址");
    }
    let key_trim = body.api_key.trim();
    let api_key = if key_trim.is_empty() {
        prev.api_key.clone().unwrap_or_default()
    } else {
        key_trim.to_string()
    };
    if api_key.is_empty() {
        return http_err(400, "请填写 API 令牌");
    }
    let timeout = body.timeout_sec.unwrap_or(prev.timeout_sec);
    env_wrap(client.probe(&base, &api_key, Some(timeout)).await, "ok")
}

struct AvdbPutData {
    enabled: bool,
    base_url: String,
    api_key: String,
    timeout_sec: f64,
    note: Option<String>,
}

fn parse_avdb_put_body(bytes: &[u8]) -> Result<AvdbPutData, Response> {
    let mut b = Body::parse_bytes(bytes)?;
    let enabled = b.bool_or("enabled", true);
    let base_url = b.str_or("baseUrl", "", 300);
    let api_key = b.str_or("apiKey", "", 200);
    let timeout_sec = b.f64_or("timeoutSec", 15.0, 5.0, 120.0);
    let note = b.opt_str("note", 200);
    b.finish(AvdbPutData {
        enabled,
        base_url,
        api_key,
        timeout_sec,
        note,
    })
}

async fn r_avdb_put(State(svc): State<SearchService>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let d = match parse_avdb_put_body(&body) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let base = avdb_normalize_base(&d.base_url);
    if base.is_empty() {
        return http_err(400, "地址需为 http(s):// 开头的有效地址");
    }
    let api_key_trim = d.api_key.trim().to_string();
    let note = d.note.map(|s| s.trim().to_string());
    let res = svc
        .state
        .settings
        .update(AVDB_KEY, move |prev| {
            let prev_key = py_str_or_empty(prev.get("apiKey"));
            let prev_note = py_str_or_empty(prev.get("note"));
            json!({
                "enabled": d.enabled,
                "baseUrl": base,
                "apiKey": if api_key_trim.is_empty() { prev_key } else { api_key_trim.clone() },
                "timeoutSec": d.timeout_sec,
                "note": note.clone().unwrap_or(prev_note),
            })
        })
        .await;
    if let Err(e) = res {
        return api_err(e);
    }
    let client = AvdbClient::new(&svc.state);
    match serde_json::to_value(client.get_config(false).await) {
        Ok(v) => env_wrap(v, "saved"),
        Err(e) => http_err(500, e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// CloudSaver (cloudsaver_routes.py)
// ---------------------------------------------------------------------------

async fn r_cs_health(State(svc): State<SearchService>, headers: HeaderMap) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    env_wrap(cs::health(&svc.state).await, "ok")
}

struct CsTestData {
    base_url: String,
    username: String,
    password: String,
    timeout_sec: Option<f64>,
}

fn parse_cs_test_body(bytes: &[u8]) -> Result<CsTestData, Response> {
    let mut b = Body::parse_bytes(bytes)?;
    let base_url = b.str_or("baseUrl", "", 300);
    let username = b.str_or("username", "", 80);
    let password = b.str_or("password", "", 200);
    let timeout_sec = b.opt_f64("timeoutSec", 8.0, 180.0);
    b.finish(CsTestData {
        base_url,
        username,
        password,
        timeout_sec,
    })
}

async fn r_cs_test(State(svc): State<SearchService>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let d = match parse_cs_test_body(&body) {
        Ok(d) => d,
        Err(r) => return r,
    };
    match cs::test_login(
        &svc.state,
        &d.base_url,
        &d.username,
        &d.password,
        d.timeout_sec,
    )
    .await
    {
        Ok(()) => env_wrap(json!({"ok": true, "message": "登录成功"}), "ok"),
        Err(e) => env_wrap(json!({"ok": false, "message": e.msg()}), "ok"),
    }
}

async fn r_cs_search(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let keyword = q.req_str("keyword", Some(1), Some(200));
    let keyword = match q.finish(keyword) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match cs::search(&svc.state, &keyword, 0).await {
        Ok(data) => env_wrap(data, "success"),
        Err(msg) => {
            let code = if msg.contains("未启用")
                || msg.contains("未配置")
                || msg.contains("为空")
                || msg.contains("账号")
            {
                400
            } else {
                502
            };
            http_err(code, msg)
        }
    }
}

async fn r_cs_get(State(svc): State<SearchService>, headers: HeaderMap) -> Response {
    if let Err(r) = session_guard(&svc.state, &headers).await {
        return r;
    }
    env_wrap(cs::get_config(&svc.state, false).await, "ok")
}

struct CsPutData {
    enabled: bool,
    base_url: String,
    username: String,
    password: String,
    timeout_sec: f64,
    note: String,
}

fn parse_cs_put_body(bytes: &[u8]) -> Result<CsPutData, Response> {
    let mut b = Body::parse_bytes(bytes)?;
    let enabled = b.bool_or("enabled", true);
    let base_url = b.str_or("baseUrl", "", 300);
    let username = b.str_or("username", "", 80);
    let password = b.str_or("password", "", 200);
    let timeout_sec = b.f64_or("timeoutSec", 60.0, 8.0, 180.0);
    let note = b.str_or("note", "", 200);
    b.finish(CsPutData {
        enabled,
        base_url,
        username,
        password,
        timeout_sec,
        note,
    })
}

async fn r_cs_put(State(svc): State<SearchService>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let d = match parse_cs_put_body(&body) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let base = crate::common::normalize_base(&d.base_url);
    if base.is_empty() {
        return http_err(400, "baseUrl 不能为空");
    }
    match cs::put_config(
        &svc.state,
        d.enabled,
        &base,
        &d.username,
        &d.password,
        d.timeout_sec,
        &d.note,
    )
    .await
    {
        Ok(cfg) => env_wrap(cfg, "saved"),
        Err(e) => api_err(e),
    }
}

// ---------------------------------------------------------------------------
// P2P Search (p2psearch_routes.py)
// ---------------------------------------------------------------------------

async fn r_p2p_get(State(svc): State<SearchService>, headers: HeaderMap) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    env_wrap(p2p_client::get_config(&svc.state, false).await, "ok")
}

struct P2PPutData {
    enabled: bool,
    base_url: String,
    api_key: String,
    timeout_sec: f64,
    note: String,
}

fn parse_p2p_put_body(bytes: &[u8]) -> Result<P2PPutData, Response> {
    let mut b = Body::parse_bytes(bytes)?;
    let enabled = b.bool_or("enabled", true);
    let base_url = b.str_or("baseUrl", "", 300);
    let api_key = b.str_or("apiKey", "", 200);
    let timeout_sec = b.f64_or("timeoutSec", 30.0, 5.0, 120.0);
    let note = b.str_or("note", "", 200);
    b.finish(P2PPutData {
        enabled,
        base_url,
        api_key,
        timeout_sec,
        note,
    })
}

async fn r_p2p_put(State(svc): State<SearchService>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let d = match parse_p2p_put_body(&body) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let base = crate::common::normalize_base(&d.base_url);
    if base.is_empty() {
        return http_err(400, "baseUrl 不能为空");
    }
    match p2p_client::put_config(
        &svc.state,
        d.enabled,
        &base,
        &d.api_key,
        d.timeout_sec,
        &d.note,
    )
    .await
    {
        Ok(cfg) => env_wrap(cfg, "saved"),
        Err(e) => api_err(e),
    }
}

struct P2PTestData {
    base_url: String,
    api_key: String,
    timeout_sec: Option<f64>,
}

fn parse_p2p_test_body(bytes: &[u8]) -> Result<P2PTestData, Response> {
    let mut b = Body::parse_bytes(bytes)?;
    let base_url = b.str_or("baseUrl", "", 300);
    let api_key = b.str_or("apiKey", "", 200);
    let timeout_sec = b.opt_f64("timeoutSec", 5.0, 120.0);
    b.finish(P2PTestData {
        base_url,
        api_key,
        timeout_sec,
    })
}

async fn r_p2p_test(State(svc): State<SearchService>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(r) = admin_app(&svc.state, &headers).await {
        return r;
    }
    let d = match parse_p2p_test_body(&body) {
        Ok(d) => d,
        Err(r) => return r,
    };
    match p2p_client::test_connection(&svc.state, &d.base_url, &d.api_key, d.timeout_sec).await {
        Ok(_) => env_wrap(json!({"ok": true, "message": "连接成功"}), "ok"),
        Err(msg) => env_wrap(json!({"ok": false, "message": msg}), "ok"),
    }
}

async fn r_p2p_search(
    State(svc): State<SearchService>,
    headers: HeaderMap,
    raw: RawQuery,
) -> Response {
    if let Err(r) = user_app(&svc.state, &headers).await {
        return r;
    }
    let qm = QueryMap::from_raw_query(&raw);
    let mut q = Q::new(&qm);
    let keyword = q.req_str("keyword", Some(1), Some(200));
    let limit = q.int_or("limit", 20, Some(1), Some(200));
    let wait = q.int_or("wait", p2p_client::DEFAULT_SEARCH_WAIT_S, Some(1), Some(30));
    let (keyword, limit, wait) = match q.finish((keyword, limit, wait)) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match p2p_client::search(&svc.state, &keyword, limit, wait, "smart").await {
        Ok(rows) => env_wrap(json!({"results": rows}), "success"),
        Err(msg) => http_err(502, msg),
    }
}

pub fn build_router(svc: SearchService) -> Router {
    Router::new()
        .route("/api/avdb/health", get(r_avdb_health))
        .route("/api/avdb/test", axum::routing::post(r_avdb_test))
        .route("/api/browse", get(r_browse))
        .route("/api/cloudsaver/health", get(r_cs_health))
        .route("/api/cloudsaver/search", get(r_cs_search))
        .route("/api/cloudsaver/test", axum::routing::post(r_cs_test))
        .route("/api/magnet/detail", get(r_magnet_detail))
        .route("/api/magnet/meta", get(r_magnet_meta))
        .route("/api/magnet/preview", get(r_magnet_preview))
        .route("/api/magnet/resolve", get(r_magnet_resolve))
        .route("/api/magnet/search", get(r_magnet_search))
        .route("/api/p2psearch/search", get(r_p2p_search))
        .route("/api/p2psearch/test", axum::routing::post(r_p2p_test))
        .route("/api/prefix", get(r_prefix))
        .route("/api/prefix-covers", get(r_prefix_covers))
        .route(
            "/api/prefix-range",
            get(r_prefix_range_get).put(r_prefix_range_put),
        )
        .route("/api/resources/search", get(r_resources_search))
        .route("/api/resources/{hash}", get(r_resource_detail))
        .route("/api/search", get(r_native_search))
        .route("/api/search/scope", get(r_search_scope))
        .route("/api/search/services", get(r_native_search_services))
        .route("/api/settings/avdb", get(r_avdb_get).put(r_avdb_put))
        .route("/api/settings/cloudsaver", get(r_cs_get).put(r_cs_put))
        .route("/api/settings/p2psearch", get(r_p2p_get).put(r_p2p_put))
        .with_state(svc)
}
