use super::*;
use serde_json::json;

use crate::scope::{SCOPE_MAX_WANT, ScopeTestConfig, run_scope_search_with_cfg};

fn uniq(prefix: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(1);
    format!(
        "{prefix}{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_p2p_time_skip_size_filter_and_cache_hit() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_p2p_mock().await;
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": srv.base_url, "apiKey": "", "timeoutSec": 5}),
        )
        .await
        .unwrap();

    let kw = uniq("时间筛选跳过");
    let svc = SearchService::new(ctx.state.clone());
    let args = json!({
        "scope": "movie", "keyword": kw, "page": 1, "page_size": 10,
        "sort_type": "relevance", "filter_time": "gt-1day", "filter_size": "gt100mb-lt500mb", "source": "p2psearch"
    });
    let r1 = svc.run_scope_search(&args).await.expect("scope ok");
    assert_eq!(
        r1["sourceErrors"],
        json!({}),
        "no source errors expected: {r1}"
    );
    assert_eq!(
        r1["items"].as_array().unwrap().len(),
        1,
        "P2P skips time filter and 200MB passes size filter"
    );
    assert!(
        r1["items"][0].get("_published").is_none(),
        "_published popped"
    );
    assert!(
        r1.get("data").is_none(),
        "run_scope_search returns bare dict"
    );
    let calls = mock.search_calls.load(Ordering::SeqCst);

    // Cache hit within 10s does not hit upstream again.
    let r2 = svc.run_scope_search(&args).await.unwrap();
    assert_eq!(r1, r2);
    assert_eq!(
        mock.search_calls.load(Ordering::SeqCst),
        calls,
        "scope cache hit must skip upstream"
    );

    // Size filter is still applied to P2P -> empty results (new cache key).
    let r3 = svc
        .run_scope_search(&json!({
            "scope": "movie", "keyword": kw, "page": 1, "page_size": 10,
            "sort_type": "relevance", "filter_time": "gt-1day", "filter_size": "lt100mb", "source": "p2psearch"
        }))
        .await
        .unwrap();
    assert_eq!(r3["items"], json!([]));
    // P2P client 15s cache key does not include filter_size -> upstream is still not re-hit.
    assert_eq!(mock.search_calls.load(Ordering::SeqCst), calls);

    // HTTP /api/search/scope returns bare JSON (no envelope).
    let (st, _body) = http_call(
        &ctx.router,
        "GET",
        &format!("/api/search/scope?keyword={}&source=p2psearch&page=101", kw),
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, body) = http_call(
        &ctx.router,
        "GET",
        &format!("/api/search/scope?keyword={kw}&source=p2psearch"),
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.get("items").is_some());
    assert!(
        body.get("data").is_none(),
        "HTTP route returns bare aggregate dict"
    );
    assert_eq!(body["scope"], "movie");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_direct_validation_and_max_want() {
    let ctx = make_ctx().await;
    let svc = SearchService::new(ctx.state.clone());
    assert_eq!(SCOPE_MAX_WANT, 5000);

    for args in [
        json!({"keyword": "   "}),
        json!({"keyword": "abc", "page": 0}),
        json!({"keyword": "abc", "page": 101}),
        json!({"keyword": "abc", "page_size": 0}),
        json!({"keyword": "abc", "page_size": 101}),
    ] {
        let err = svc.run_scope_search(&args).await.unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST, "{err:?}");
        assert!(err.detail_str().map(|s| !s.is_empty()).unwrap_or(false));
    }
    let e = svc
        .run_scope_search(&json!({"keyword": "abc", "page": 101}))
        .await
        .unwrap_err();
    assert_eq!(e.detail_str(), Some("页码超出允许范围（1-100）"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_p2p_hash_only_builds_magnet_fallback() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_p2p_mock().await;
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": srv.base_url, "apiKey": "", "timeoutSec": 5}),
        )
        .await
        .unwrap();
    let hash = "0123456789ABCDEF0123456789ABCDEF01234567";
    *mock.custom_rows.lock().unwrap() = Some(json!([
        {"hash": hash, "filename": "仅 Hash 资源.mkv", "size": 123456}
    ]));
    let svc = SearchService::new(ctx.state.clone());
    let out = svc
        .run_scope_search(&json!({
            "scope": "movie", "keyword": uniq("P2P磁力兜底"), "page": 1, "page_size": 10,
            "source": "p2psearch"
        }))
        .await
        .unwrap();
    assert_eq!(out["sourceErrors"], json!({}));
    let item = &out["items"][0];
    assert_eq!(item["magnet"], json!(format!("magnet:?xt=urn:btih:{hash}")));
    assert!(item["ed2k"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_singleflight_success_computes_once_and_follower_timeout() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_p2p_mock().await;
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": srv.base_url, "timeoutSec": 5}),
        )
        .await
        .unwrap();
    mock.delay_ms.store(180, Ordering::SeqCst);

    let kw = uniq("单飞并发");
    let svc = SearchService::new(ctx.state.clone());
    let args = Arc::new(json!({"keyword": kw, "source": "p2psearch", "page": 1, "page_size": 5}));
    let mut handles = Vec::new();
    let barrier = Arc::new(tokio::sync::Barrier::new(8));
    for _ in 0..8 {
        let svc = svc.clone();
        let args = args.clone();
        let b = barrier.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            svc.run_scope_search(&args).await
        }));
    }
    for h in handles {
        let r = h.await.unwrap().unwrap();
        assert_eq!(r["items"].as_array().unwrap().len(), 1);
        assert_eq!(r["sourceErrors"], json!({}));
    }
    assert_eq!(
        mock.search_calls.load(Ordering::SeqCst),
        1,
        "8 concurrent callers share one flight"
    );

    // Follower wait timeout -> computes itself without deadlock; leader eventually finishes cleanly.
    mock.delay_ms.store(400, Ordering::SeqCst);
    let kw2 = uniq("跟随者超时");
    let leader_args = json!({"keyword": kw2, "source": "p2psearch", "page": 1, "page_size": 5});
    let st_leader = ctx.state.clone();
    let leader_cfg = ScopeTestConfig {
        budget_s: Some(5.0),
        singleflight_timeout_s: None,
    };
    let leader = tokio::spawn(async move {
        run_scope_search_with_cfg(&st_leader, &leader_args, &leader_cfg).await
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let f_cfg = ScopeTestConfig {
        budget_s: Some(5.0),
        singleflight_timeout_s: Some(0.05),
    };
    let follower_res = run_scope_search_with_cfg(
        &ctx.state,
        &json!({"keyword": kw2, "source": "p2psearch", "page": 1, "page_size": 5}),
        &f_cfg,
    )
    .await
    .unwrap();
    let leader_res = leader.await.unwrap().unwrap();
    assert_eq!(follower_res["items"].as_array().unwrap().len(), 1);
    assert_eq!(leader_res["items"].as_array().unwrap().len(), 1);
    assert!(
        mock.search_calls.load(Ordering::SeqCst) >= 3,
        "follower timeout must recompute itself"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_singleflight_source_error_shared_but_not_cached() {
    let ctx = make_ctx().await;
    let (srv, mock) = start_p2p_mock().await;
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": srv.base_url, "timeoutSec": 5}),
        )
        .await
        .unwrap();
    mock.fail_search.store(true, Ordering::SeqCst);
    mock.delay_ms.store(120, Ordering::SeqCst);

    let kw = uniq("故障词");
    let svc = SearchService::new(ctx.state.clone());
    let args = Arc::new(json!({"keyword": kw, "source": "p2psearch", "page": 1, "page_size": 20}));
    let barrier = Arc::new(tokio::sync::Barrier::new(6));
    let mut handles = Vec::new();
    for _ in 0..6 {
        let svc = svc.clone();
        let args = args.clone();
        let b = barrier.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            svc.run_scope_search(&args).await.unwrap()
        }));
    }
    for h in handles {
        let r = h.await.unwrap();
        assert!(
            r["sourceErrors"]
                .get("p2psearch")
                .and_then(Value::as_str)
                .is_some(),
            "{r}"
        );
        assert!(r["items"].as_array().unwrap().is_empty());
    }
    let calls_after_wave = mock.search_calls.load(Ordering::SeqCst);
    assert_eq!(
        calls_after_wave, 1,
        "concurrent failing callers share single-flight result"
    );

    // sourceErrors present -> NOT stored in 10s cache -> sequential retry hits upstream again.
    let r_again = svc.run_scope_search(&args).await.unwrap();
    assert!(r_again["sourceErrors"].get("p2psearch").is_some());
    assert_eq!(
        mock.search_calls.load(Ordering::SeqCst),
        calls_after_wave + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_budget_timeout_and_sehuatang_disabled_behavior() {
    let ctx = make_ctx().await;
    let (cs_srv, _cs_mock) = start_cs_mock().await;
    let (p2p_srv, p2p_mock) = start_p2p_mock().await;
    ctx.state
        .settings
        .put("cloudsaver", json!({"enabled": true, "baseUrl": cs_srv.base_url, "username": "u", "password": "p", "timeoutSec": 10}))
        .await
        .unwrap();
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": p2p_srv.base_url, "timeoutSec": 30}),
        )
        .await
        .unwrap();
    p2p_mock.delay_ms.store(2000, Ordering::SeqCst);

    let kw = uniq("预算超时隔离");
    let cfg = ScopeTestConfig {
        budget_s: Some(0.3),
        singleflight_timeout_s: None,
    };
    let start = Instant::now();
    let out = run_scope_search_with_cfg(
        &ctx.state,
        &json!({"scope": "movie", "keyword": kw, "page": 1, "page_size": 20, "source": "all"}),
        &cfg,
    )
    .await
    .unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "budget must cut off stuck source quickly"
    );
    assert_eq!(out["sourceErrors"]["p2psearch"], "搜索超时");
    assert_eq!(
        out["items"].as_array().unwrap().len(),
        1,
        "CloudSaver finished before budget and its items survive: {out}"
    );
    assert_eq!(out["items"][0]["title"], "电影A");

    // resource_db.enabled=false: sehuatang source goes into sourceErrors with Chinese DSN message.
    let kw2 = uniq("色花无库");
    let out2 = run_scope_search_with_cfg(
        &ctx.state,
        &json!({"scope": "maker", "keyword": kw2, "page": 1, "page_size": 10, "source": "sehuatang"}),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(
        out2["sourceErrors"]["sehuatang"],
        "请先在设置中启用并填写资源库 DSN"
    );
    assert_eq!(out2["items"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_round_robin_merge_case_dedupe_and_sorts() {
    let ctx = make_ctx().await;
    let (avdb_srv, avdb_mock) = start_avdb_mock().await;
    let (p2p_srv, p2p_mock) = start_p2p_mock().await;

    ctx.state
        .settings
        .put("avdb", json!({"enabled": true, "baseUrl": avdb_srv.base_url, "apiKey": "av-key", "timeoutSec": 10}))
        .await
        .unwrap();
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": p2p_srv.base_url, "timeoutSec": 5}),
        )
        .await
        .unwrap();

    // AVDB raw items (fetch_torrents sorts postTime desc -> A1, A2, A3).
    *avdb_mock.custom_data.lock().unwrap() = Some(json!([
        {"id": "a1", "number": "AAA-001", "title": "A1", "size_bytes": 101, "download_url": "magnet:?xt=urn:btih:1111111111111111111111111111111111111111", "post_time": "2025-03-03 00:00:00"},
        {"id": "a2", "number": "AAA-002", "title": "A2", "size_bytes": 102, "download_url": "magnet:?xt=urn:btih:2222222222222222222222222222222222222222", "post_time": "2025-03-02 00:00:00"},
        {"id": "a3", "number": "AAA-003", "title": "A3", "size_bytes": 103, "download_url": "magnet:?xt=urn:btih:3333333333333333333333333333333333333333", "post_time": "2025-03-01 00:00:00"}
    ]));
    *p2p_mock.custom_rows.lock().unwrap() = Some(json!([
        {"hash": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA01", "filename": "P1", "size": 201},
        {"hash": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA02", "filename": "P2", "size": 202},
        {"hash": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA03", "filename": "P3", "size": 203},
        {"hash": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA04", "filename": "a1", "size": 101}
    ]));

    let svc = SearchService::new(ctx.state.clone());
    let kw = uniq("轮转合并");
    let out = svc
        .run_scope_search(&json!({
            "scope": "maker", "keyword": kw, "page": 1, "page_size": 20,
            "sort_type": "relevance", "filter_time": "all", "filter_size": "all", "source": "all"
        }))
        .await
        .unwrap();
    let titles: Vec<String> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        titles,
        vec!["A1", "P1", "A2", "P2", "A3", "P3", "a1"],
        "round-robin interleaving；同名同大小但 hash/链接不同的资源不再跨源误删: {out}"
    );
    assert_eq!(out["hasMore"], false);
    assert!(
        out["sourceErrors"].get("bitmagnet").is_some(),
        "bitmagnet PG failure isolated into sourceErrors"
    );
    assert!(
        out["sourceErrors"].get("sehuatang").is_some(),
        "sehuatang PG failure isolated into sourceErrors"
    );
    assert!(out["sourceErrors"].get("avdb").is_none());
    assert!(out["sourceErrors"].get("p2psearch").is_none());

    // Page slicing + hasMore.
    let out_p2 = svc
        .run_scope_search(&json!({
            "scope": "maker", "keyword": kw, "page": 1, "page_size": 2,
            "sort_type": "relevance", "filter_time": "all", "filter_size": "all", "source": "all"
        }))
        .await
        .unwrap();
    assert_eq!(out_p2["items"].as_array().unwrap().len(), 2);
    assert_eq!(out_p2["hasMore"], true);

    // size sort descending; date sort puts dated AVDB items before undated P2P items.
    let out_size = svc
        .run_scope_search(&json!({
            "scope": "maker", "keyword": kw, "page": 1, "page_size": 20,
            "sort_type": "size", "filter_time": "all", "filter_size": "all", "source": "all"
        }))
        .await
        .unwrap();
    let sizes: Vec<i64> = out_size["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["sizeBytes"].as_i64().unwrap())
        .collect();
    let mut sorted = sizes.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(sizes, sorted);

    let out_date = svc
        .run_scope_search(&json!({
            "scope": "maker", "keyword": kw, "page": 1, "page_size": 20,
            "sort_type": "date", "filter_time": "all", "filter_size": "all", "source": "all"
        }))
        .await
        .unwrap();
    let srcs: Vec<&str> = out_date["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["source"].as_str().unwrap())
        .collect();
    assert_eq!(
        srcs,
        vec![
            "avdb",
            "avdb",
            "avdb",
            "p2psearch",
            "p2psearch",
            "p2psearch",
            "p2psearch"
        ]
    );
    assert!(out_date["items"][0].get("_published").is_none());
    assert_eq!(out_date["items"][0]["publishedAt"], "2025-03-03");

    // CloudSaver size filter when sizeBytes==0 drops items (unknown size not treated as 0B <100MB).
    let (cs_srv, _cs_mock) = start_cs_mock().await;
    ctx.state
        .settings
        .put("cloudsaver", json!({"enabled": true, "baseUrl": cs_srv.base_url, "username": "u", "password": "p", "timeoutSec": 10}))
        .await
        .unwrap();
    let out_cs_filter = svc
        .run_scope_search(&json!({
            "scope": "movie", "keyword": uniq("网盘容量筛选"), "page": 1, "page_size": 10,
            "sort_type": "relevance", "filter_time": "all", "filter_size": "lt100mb", "source": "cloudsaver"
        }))
        .await
        .unwrap();
    assert_eq!(
        out_cs_filter["items"],
        json!([]),
        "CloudSaver items have size 0 so size filter excludes them"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_link_tail_dedupe_and_raw_more_has_more() {
    let ctx = make_ctx().await;
    let (cs_srv, cs_mock) = start_cs_mock().await;
    ctx.state
        .settings
        .put("cloudsaver", json!({"enabled": true, "baseUrl": cs_srv.base_url, "username": "u", "password": "p", "timeoutSec": 10}))
        .await
        .unwrap();

    // 3 rows same title, distinct messageId, size 0; two distinct 115 urls -> keep 2, drop 3rd duplicate link.
    *cs_mock.custom_search.lock().unwrap() = Some(json!({
        "success": true,
        "data": [{"list": [
            {"messageId": "m1", "title": "同名网盘", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/AAA"}]},
            {"messageId": "m2", "title": "同名网盘", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/BBB"}]},
            {"messageId": "m3", "title": "同名网盘", "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/AAA"}]}
        ]}]
    }));
    let svc = SearchService::new(ctx.state.clone());
    let out = svc
        .run_scope_search(&json!({
            "scope": "movie", "keyword": uniq("无大小尾链去重"), "page": 1, "page_size": 10,
            "sort_type": "relevance", "filter_time": "all", "filter_size": "all", "source": "cloudsaver"
        }))
        .await
        .unwrap();
    assert_eq!(out["sourceErrors"], json!({}));
    assert_eq!(
        out["items"].as_array().unwrap().len(),
        2,
        "size=0 items deduped with first link url tail: {out}"
    );
    assert!(
        out["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["magnet"].is_null())
    );

    // raw_more rule: 6 distinct-hash P2P rows collapse to 1 after scope dedupe, but want=6 met -> hasMore true.
    let (p2p_srv, p2p_mock) = start_p2p_mock().await;
    ctx.state
        .settings
        .put(
            "p2psearch",
            json!({"enabled": true, "baseUrl": p2p_srv.base_url, "timeoutSec": 5}),
        )
        .await
        .unwrap();
    let rows: Vec<Value> = (0..6)
        .map(|i| {
            json!({
                "hash": format!("{:040X}", i + 1),
                "filename": "完全同名同大小",
                "size": 12345
            })
        })
        .collect();
    *p2p_mock.custom_rows.lock().unwrap() = Some(Value::Array(rows));
    let out_more = svc
        .run_scope_search(&json!({
            "scope": "movie", "keyword": uniq("raw_more规则"), "page": 1, "page_size": 5,
            "sort_type": "relevance", "filter_time": "all", "filter_size": "all", "source": "p2psearch"
        }))
        .await
        .unwrap();
    assert_eq!(out_more["items"].as_array().unwrap().len(), 5);
    assert_eq!(
        out_more["hasMore"], true,
        "raw_more must keep hasMore true when source returned >= want: {out_more}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_search_cloudsaver_service_with_local_mock() {
    let ctx = make_ctx().await;
    let (cs_srv, _mock) = start_cs_mock().await;
    std::fs::create_dir_all(&ctx.state.paths.rexhub_data_dir).unwrap();
    std::fs::write(
        ctx.state.paths.rexhub_data_dir.join("services.json"),
        json!([{
            "id": "cs-main", "name": "网盘搜索", "category": "api", "database": "cloudsaver",
            "url": cs_srv.base_url, "username": "u", "password": "p"
        }])
        .to_string(),
    )
    .unwrap();

    let (st, b) = http_call(
        &ctx.router,
        "GET",
        "/api/search?q=%E7%94%B5%E5%BD%B1",
        Some(&ctx.user_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(b["keyword"], "电影");
    let groups = b["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["id"], "cs-main");
    assert_eq!(groups[0]["error"], "");
    assert_eq!(groups[0]["items"][0]["title"], "电影A");
    assert_eq!(groups[0]["items"][0]["kind"], "115");
    // Password extracted from link query (?password=1) in _cloudsaver_items or text; link_password extracts '1'.
    assert_eq!(groups[0]["items"][0]["password"], "1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloudsaver_scope_stable_ids_epoch_pubdate_and_pool_order() {
    let ctx = make_ctx().await;
    let (cs_srv, cs_mock) = start_cs_mock().await;
    ctx.state
        .settings
        .put("cloudsaver", json!({"enabled": true, "baseUrl": cs_srv.base_url, "username": "u", "password": "p", "timeoutSec": 10}))
        .await
        .unwrap();
    // row1 早于 row2；若再次按 pubDate 全局倒序，row2 会排第一。
    // row1 为秒级 pubDate，row2 为毫秒级 pubDate（经 flatten 转字符串后也必须正确解析）。
    *cs_mock.custom_search.lock().unwrap() = Some(json!({
        "success": true,
        "data": [{"list": [
            {"messageId": "cs-a", "title": "稳定ID甲", "pubDate": 1767225600, "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/AAA"}]},
            {"messageId": "cs-b", "title": "稳定ID乙", "pubDate": 1772323200000i64, "cloudLinks": [{"cloudType": "115", "link": "https://115.com/s/BBB"}]}
        ]}]
    }));
    let svc = SearchService::new(ctx.state.clone());
    let kw = uniq("cs稳定id毫秒epoch");
    let mut first_ids = Vec::new();
    for round in 0..2 {
        let out = svc
            .run_scope_search(&json!({
                "scope": "movie", "keyword": kw, "page": 1, "page_size": 10,
                "sort_type": "relevance", "filter_time": "all", "filter_size": "all", "source": "cloudsaver"
            }))
            .await
            .unwrap();
        assert_eq!(out["sourceErrors"], json!({}));
        let items = out["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["title"], json!("稳定ID甲"));
        assert_eq!(items[1]["title"], json!("稳定ID乙"));
        assert_eq!(items[0]["publishedAt"], json!("2026-01-01"));
        assert_eq!(items[1]["publishedAt"], json!("2026-03-01"));
        let ids: Vec<String> = items
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect();
        assert!(
            ids.iter().all(|id| !id.contains('#')),
            "ids must not carry insertion seq: {ids:?}"
        );
        assert_eq!(ids[0], "cloudsaver:cs-a");
        if round == 0 {
            first_ids = ids;
        } else {
            assert_eq!(ids, first_ids);
        }
    }
}
