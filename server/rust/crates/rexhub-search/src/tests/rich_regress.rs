use super::*;
use axum::extract::Query;
use std::sync::Mutex as StdMutex;

async fn raw_http(
    router: &AxumRouter,
    method: &str,
    uri: &str,
    token: Option<&str>,
    raw_body: &str,
) -> (StatusCode, HeaderMap, String) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    let req = b
        .header("Content-Type", "application/json")
        .body(Body::from(raw_body.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read body");
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

#[test]
fn query_lax_int_and_repeated_param_last_wins() {
    use crate::validate::{Q, parse_lax_int};
    assert_eq!(parse_lax_int("1e1"), None);
    assert_eq!(parse_lax_int("1E2"), None);
    assert_eq!(parse_lax_int("1.0"), Some(1));
    assert_eq!(parse_lax_int("+3"), Some(3));

    let qm = QueryMap::parse("keyword=alpha&keyword=beta&page=2");
    let mut q = Q::new(&qm);
    let kw = q.req_str("keyword", Some(1), Some(200));
    let kw2 = q.str_or("keyword", "d", None);
    assert_eq!(kw, "beta");
    assert_eq!(kw2, "beta");
    q.finish(()).unwrap();
}

#[tokio::test]
async fn validation_422_messages_and_json_decode_match_python() {
    let ctx = make_ctx().await;
    let t = ctx.user_token.as_str();
    let ta = ctx.admin_token.as_str();

    let (st, body) = http_call(
        &ctx.router,
        "GET",
        "/api/cloudsaver/search?keyword=",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["errors"][0]["msg"],
        "String should have at least 1 character"
    );
    assert_eq!(body["detail"], "String should have at least 1 character");

    let (st, _, raw) = raw_http(&ctx.router, "POST", "/api/avdb/test", Some(ta), "{bad").await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["detail"], "JSON decode error");
    assert_eq!(v["errors"][0]["type"], "json_invalid");
    assert_eq!(v["errors"][0]["msg"], "JSON decode error");
    assert_eq!(v["errors"][0]["loc"], json!(["body", "1"]));

    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(ta),
        Some(json!({"baseUrl": "http://x", "timeoutSec": true})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(b["errors"][0]["type"], "greater_than_equal");
    assert_eq!(b["detail"], "Input should be greater than or equal to 5");

    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(ta),
        Some(json!({"baseUrl": "http://x", "timeoutSec": null})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(b["detail"], "Input should be a valid number");

    let (st, b) = http_call(
        &ctx.router,
        "PUT",
        "/api/settings/avdb",
        Some(ta),
        Some(json!({"baseUrl": "http://x", "enabled": null})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(b["detail"], "Input should be a valid boolean");

    // Scientific-notation integer query string rejected like Pydantic.
    let (st, _) = http_call(
        &ctx.router,
        "GET",
        "/api/search/scope?keyword=abc&page=1e1",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn avdb_health_missing_key_and_scope_whitespace_and_prefix_refresh() {
    let ctx = make_ctx().await;
    ctx.state
        .settings
        .update("avdb", |_| {
            json!({"enabled": true, "baseUrl": "http://127.0.0.1:9", "apiKey": "", "timeoutSec": 15})
        })
        .await
        .unwrap();
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/avdb/health",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["ok"], false);
    assert_eq!(b["data"]["configured"], false);
    assert_eq!(b["data"]["message"], "未配置 API 令牌");

    let (st, hdrs, raw) = raw_http(
        &ctx.router,
        "GET",
        "/api/search/scope?keyword=%20%20",
        Some(&ctx.user_token),
        "",
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(raw, "Internal Server Error");
    assert_eq!(
        hdrs.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );

    let skip = crate::prefix_ranges::skip_and_noise(&ctx.state).0;
    if let Some(sk) = skip.into_iter().next() {
        let (st, b) = http_call(
            &ctx.router,
            "GET",
            &format!("/api/prefix-range?prefix={sk}&refresh=1"),
            Some(&ctx.admin_token),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{b}");
        assert_eq!(b["detail"], "请先在设置中启用并填写资源库 DSN");
    }
    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/prefix-range?prefix=ZZNOOPREF&refresh=1",
        Some(&ctx.admin_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["data"]["prefix"], "ZZNOOPREF");
}

#[tokio::test]
async fn beyond_cap_returns_empty_200_without_pg() {
    let ctx = make_ctx().await;
    let t = ctx.user_token.as_str();

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/browse?p=2001&ps=10",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["resources"], json!([]));
    assert_eq!(b["data"]["total_count"], 10000);
    assert_eq!(b["data"]["page"], 2001);
    assert_eq!(b["data"]["has_more"], false);

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/resources/search?keyword=%E6%B7%B1%E7%BF%BB%E9%A1%B5&p=130&ps=80",
        Some(t),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["total_count"], 10000);
    assert_eq!(b["data"]["has_more"], false);
    assert!(
        b["data"]["keywords"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false)
    );

    // Normal page still requires PG and returns 503 when disabled.
    let (st, _) = http_call(&ctx.router, "GET", "/api/browse?p=1&ps=10", Some(t), None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn cloudsaver_nonjson_flatten_entities_and_cursor_order() {
    let ctx = make_ctx().await;
    let mode = Arc::new(StdMutex::new("rich".to_string()));
    let seen_channels: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));

    let mode1 = mode.clone();
    let seen1 = seen_channels.clone();
    let app = AxumRouter::new()
        .route(
            "/api/user/login",
            post(|| async { Json(json!({"success": true, "data": {"token": "tok-1"}})) }),
        )
        .route(
            "/api/search",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let mode = mode1.lock().unwrap().clone();
                let seen = seen1.clone();
                async move {
                    if let Some(cid) = params.get("channelId") {
                        seen.lock().unwrap().push(cid.clone());
                    }
                    match mode.as_str() {
                        "nonjson" => (StatusCode::OK, "not-json-body").into_response(),
                        "array" => Json(json!([1, 2, 3])).into_response(),
                        "cursor" => {
                            let last = params.get("lastMessageId").cloned().unwrap_or_default();
                            if last.is_empty() {
                                Json(json!({
                                    "success": true,
                                    "data": [
                                        {"channelInfo": {"id": "cB"}, "hasMore": true, "nextMessageId": "b2",
                                         "list": [{"messageId": "b1", "title": "B首", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/b1"}]}]},
                                        {"channelInfo": {"id": "cA"}, "hasMore": true, "nextMessageId": "a2",
                                         "list": [{"messageId": "a1", "title": "A首", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/a1"}]}]},
                                    ]
                                }))
                                .into_response()
                            } else if last == "b2" {
                                Json(json!({
                                    "success": true,
                                    "data": [{"channelInfo": {"id": "cB"}, "hasMore": false,
                                              "list": [{"messageId": "b2", "title": "B次", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/b2"}]}]}]
                                }))
                                .into_response()
                            } else {
                                Json(json!({
                                    "success": true,
                                    "data": [{"channelInfo": {"id": "cA"}, "hasMore": false,
                                              "list": [{"messageId": "a2", "title": "A次", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/a2"}]}]}]
                                }))
                                .into_response()
                            }
                        }
                        _ => Json(json!({
                            "success": true,
                            "data": [{
                                "name": "回退频道名",
                                "id": "ch_fallback",
                                "hasMore": false,
                                "list": [
                                    {
                                        "title": "标题&nbsp;保持&nbsp;非断行 &mdash; 破折 &#39;",
                                        "channel": "",
                                        "tags": ["<i></i>", "  ", "好"],
                                        "cloudLinks": [
                                            {"cloudType": "", "type": "pan115", "link": "", "url": "https://115.com/s/fb?a=1&AMP;b=2", "password": "", "code": "pw88"},
                                            {"cloudType": "quark", "link": "https://pan.quark.cn/s/q1"}
                                        ]
                                    }
                                ]
                            }]
                        }))
                        .into_response(),
                    }
                }
            }),
        );
    let guard = spawn_server(app).await;
    let base = guard.base_url.clone();
    ctx.state
        .settings
        .update("cloudsaver", move |_| {
            json!({"enabled": true, "baseUrl": base, "username": "u", "password": "p", "timeoutSec": 15})
        })
        .await
        .unwrap();

    // Rich flatten & fallback checks
    let r = crate::cloudsaver_client::search(&ctx.state, "rich_unique_kw", 0)
        .await
        .unwrap();
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "标题\u{00a0}保持\u{00a0}非断行 — 破折 '");
    assert_eq!(items[0]["channel"], "回退频道名");
    assert_eq!(items[0]["tags"], json!(["", "好"]));
    let links = items[0]["links"].as_array().unwrap();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0]["url"], "https://115.com/s/fb?a=1&b=2");
    assert_eq!(links[0]["type"], "115");
    assert_eq!(links[0]["password"], "pw88");

    // Non-JSON body vs valid JSON non-dict error text
    *mode.lock().unwrap() = "nonjson".into();
    let e1 = crate::cloudsaver_client::search(&ctx.state, "nonjson_kw", 0)
        .await
        .unwrap_err();
    assert_eq!(e1, "CloudSaver 搜索失败");

    *mode.lock().unwrap() = "array".into();
    let e2 = crate::cloudsaver_client::search(&ctx.state, "array_kw", 0)
        .await
        .unwrap_err();
    assert_eq!(e2, "CloudSaver 返回非 JSON");

    // Cursor fetch order must follow insertion order of channel cursors (cB then cA).
    *mode.lock().unwrap() = "cursor".into();
    seen_channels.lock().unwrap().clear();
    let r2 = crate::cloudsaver_client::search(&ctx.state, "cursor_order_kw", 10)
        .await
        .unwrap();
    assert_eq!(
        seen_channels.lock().unwrap().as_slice(),
        &["cB".to_string(), "cA".to_string()]
    );
    let titles: Vec<&str> = r2["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["B首", "A首", "B次", "A次"]);
}

#[tokio::test]
async fn p2p_http_error_falls_back_from_empty_error_to_message() {
    let ctx = make_ctx().await;
    let app = AxumRouter::new().route(
        "/api/search",
        get(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "", "message": "索引后端错误详情"})),
            )
        }),
    );
    let guard = spawn_server(app).await;
    let base = guard.base_url.clone();
    ctx.state
        .settings
        .update(
            "p2psearch",
            move |_| json!({"enabled": true, "baseUrl": base, "apiKey": "k", "timeoutSec": 30}),
        )
        .await
        .unwrap();
    let err = crate::p2p_client::search(&ctx.state, "kw_p2p_err", 10, 5, "smart")
        .await
        .unwrap_err();
    assert_eq!(err, "索引后端错误详情");
}

#[tokio::test]
async fn native_search_password_priority_entities_and_auth_errors() {
    let ctx = make_ctx().await;
    let app = AxumRouter::new().route(
        "/api/search",
        get(|headers: HeaderMap| async move {
            let auth = headers
                .get("Authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            if auth == "Bearer bad-jwt-key" {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"message": "JWT 已失效"})),
                )
                    .into_response();
            }
            Json(json!({
                "data": [{
                    "list": [
                        {
                            "title": "原生标题&mdash;副标题&copy;",
                            "cloudLinks": [
                                {"cloudType": "115", "link": "https://115.com/s/x?password=&pwd=winpwd&code=z"}
                            ]
                        },
                        {
                            "title": "第二个链接优先级",
                            "cloudLinks": [
                                {"cloudType": "115", "link": "https://115.com/s/y?pwd=a&password=b"}
                            ]
                        }
                    ]
                }]
            }))
            .into_response()
        }),
    );
    let guard = spawn_server(app).await;
    std::fs::create_dir_all(&ctx.state.paths.rexhub_data_dir).unwrap();
    std::fs::write(
        ctx.state.paths.rexhub_data_dir.join("services.json"),
        json!([
            {
                "id": "cs-rich-prio", "name": "密码优先级源", "category": "api",
                "notes": "cloudsaver", "url": guard.base_url, "api_key": "ok-key"
            },
            {
                "id": "cs-badjwt-group", "name": "坏JWT源", "category": "api",
                "notes": "cloudsaver", "url": guard.base_url, "api_key": "bad-jwt-key"
            }
        ])
        .to_string(),
    )
    .unwrap();

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/search?q=%E4%BC%98%E5%85%88%E7%BA%A7%E6%B5%8B%E8%AF%95",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let groups = b["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let g0_items = groups[0]["items"].as_array().unwrap();
    assert_eq!(g0_items.len(), 2);
    assert_eq!(g0_items[0]["password"], "winpwd");
    assert_eq!(g0_items[0]["title"], "原生标题—副标题©");
    assert_eq!(g0_items[1]["password"], "b");

    assert_eq!(groups[1]["items"], json!([]));
    assert_eq!(
        groups[1]["error"],
        "坏JWT源 鉴权失败：JWT 已失效，请更新 API Key 或账号密码"
    );
}
