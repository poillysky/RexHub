mod common;

use std::io::Cursor;

use axum::http::Method;
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;

use common::{backups_dir, call, call_json, get, make_env};

fn make_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zf = zip::ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            zf.start_file(*name, opts).unwrap();
            std::io::Write::write_all(&mut zf, data).unwrap();
        }
        zf.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn query_and_body_422_shapes_match_python_fastapi() {
    let env = make_env().await;

    let q = get(
        &env.app,
        "/api/settings/icon-libraries/preview",
        Some(&env.user_token),
    )
    .await;
    assert_eq!(q.status, 422);
    assert_eq!(
        q.json(),
        json!({
            "detail": "缺少必填参数：query.url",
            "errors": [{"loc": ["query", "url"], "type": "missing", "msg": "Field required"}],
        })
    );

    let r = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/icon-libraries",
        Some(&env.admin_token),
        json!({"urls": [123, "ok", Value::Null]}),
    )
    .await;
    assert_eq!(r.status, 422);
    let j = r.json();
    assert_eq!(j["detail"], "参数类型不正确：urls.0");
    assert_eq!(j["errors"].as_array().unwrap().len(), 2);
    assert_eq!(j["errors"][0]["loc"], json!(["body", "urls", "0"]));
    assert_eq!(j["errors"][1]["loc"], json!(["body", "urls", "2"]));

    let list_err = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/icon-libraries",
        Some(&env.admin_token),
        json!({"urls": "notlist"}),
    )
    .await;
    assert_eq!(list_err.json()["detail"], "参数类型不正确：urls");
    assert_eq!(list_err.json()["errors"][0]["type"], "list_type");

    // Empty body -> missing body field, bad JSON -> json_invalid with position.
    let empty = call(
        &env.app,
        Method::PUT,
        "/api/settings/icon-libraries",
        Some(&env.admin_token),
        Some("application/json"),
        vec![],
    )
    .await;
    assert_eq!(empty.status, 422);
    assert_eq!(empty.json()["detail"], "缺少必填参数：参数");
    assert_eq!(empty.json()["errors"][0]["type"], "missing");

    let badjson = call(
        &env.app,
        Method::PUT,
        "/api/settings/icon-libraries",
        Some(&env.admin_token),
        Some("application/json"),
        b"{bad".to_vec(),
    )
    .await;
    assert_eq!(badjson.status, 422);
    assert_eq!(badjson.json()["detail"], "JSON decode error");
    assert_eq!(badjson.json()["errors"][0]["loc"], json!(["body", "1"]));

    // Multi-field model validation collects errors in declaration order and keeps aliases.
    let multi = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/resource-db",
        Some(&env.admin_token),
        json!({"enabled": "badbool", "dsn": 12, "note": Value::Null}),
    )
    .await;
    assert_eq!(multi.status, 422);
    assert_eq!(
        multi.detail(),
        "Input should be a valid boolean, unable to interpret input"
    );
    assert_eq!(multi.json()["errors"].as_array().unwrap().len(), 3);
    assert_eq!(multi.json()["errors"][0]["type"], "bool_parsing");
    assert_eq!(multi.json()["errors"][1]["type"], "string_type");
    assert_eq!(multi.json()["errors"][2]["type"], "string_type");

    let null_bool = call_json(
        &env.app,
        Method::POST,
        "/api/settings/resource-db/test",
        Some(&env.admin_token),
        json!({"enabled": Value::Null}),
    )
    .await;
    assert_eq!(null_bool.status, 422);
    assert_eq!(null_bool.detail(), "Input should be a valid boolean");
    assert_eq!(null_bool.json()["errors"][0]["type"], "bool_type");

    let imp_missing = call_json(
        &env.app,
        Method::POST,
        "/api/settings/resource-db/backups/import",
        Some(&env.admin_token),
        json!({}),
    )
    .await;
    assert_eq!(imp_missing.detail(), "缺少必填参数：filename");
    let imp_short = call_json(
        &env.app,
        Method::POST,
        "/api/settings/resource-db/backups/import",
        Some(&env.admin_token),
        json!({"filename": ""}),
    )
    .await;
    assert_eq!(
        imp_short.detail(),
        "String should have at least 1 character"
    );
    assert_eq!(imp_short.json()["errors"][0]["type"], "string_too_short");

    // NetworkConfig alias in loc and nullable fields accepted.
    let net_type = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({"proxyUrl": 123}),
    )
    .await;
    assert_eq!(net_type.detail(), "参数类型不正确：proxyUrl");
    assert_eq!(
        net_type.json()["errors"][0]["loc"],
        json!(["body", "proxyUrl"])
    );
    let net_null = call_json(
        &env.app,
        Method::PUT,
        "/api/settings/network",
        Some(&env.admin_token),
        json!({"proxyUrl": Value::Null, "proxyEnabled": Value::Null}),
    )
    .await;
    assert_eq!(net_null.status, 200);

    // ServiceBody int/int_from_float/dict_type/bool_type exact Pydantic tags & messages.
    for (body, etype, detail, msg) in [
        (
            json!({"name": "s", "host": "1.2.3.4", "port": "abc"}),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            "Input should be a valid integer, unable to parse string as an integer",
        ),
        (
            json!({"name": "s", "host": "1.2.3.4", "port": 80.5}),
            "int_from_float",
            "Input should be a valid integer, got a number with a fractional part",
            "Input should be a valid integer, got a number with a fractional part",
        ),
        (
            json!({"name": "s", "host": "1.2.3.4", "port": "80.5"}),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            "Input should be a valid integer, unable to parse string as an integer",
        ),
        (
            json!({"name": "s", "host": "1.2.3.4", "port": 8080, "endpoints": [1]}),
            "dict_type",
            "参数类型不正确：endpoints",
            "Input should be a valid dictionary",
        ),
        (
            json!({"name": "s", "host": "1.2.3.4", "port": 8080, "enabled": Value::Null}),
            "bool_type",
            "Input should be a valid boolean",
            "Input should be a valid boolean",
        ),
    ] {
        let sr = call_json(
            &env.app,
            Method::POST,
            "/api/admin/services",
            Some(&env.admin_token),
            body.clone(),
        )
        .await;
        assert_eq!(sr.status, 422, "{body}");
        assert_eq!(sr.detail(), detail, "{:?}", sr.json());
        assert_eq!(sr.json()["errors"][0]["type"], etype, "{body}");
        assert_eq!(sr.json()["errors"][0]["msg"], msg, "{body}");
    }
}

#[tokio::test]
async fn friendly_network_errors_and_non_object_manifest_and_fast_fail_dsn() {
    let env = make_env().await;

    // Unreachable proxy & FlareSolverr map to the exact friendly Chinese error text.
    let p = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/test",
        Some(&env.admin_token),
        json!({"proxyUrl": "http://127.0.0.1:1"}),
    )
    .await;
    assert_eq!(p.status, 502);
    assert_eq!(p.detail(), "代理测试失败：无法连接代理或目标站超时");

    let f = call_json(
        &env.app,
        Method::POST,
        "/api/settings/network/flare-test",
        Some(&env.admin_token),
        json!({"flareSolverrUrl": "http://127.0.0.1:1"}),
    )
    .await;
    assert_eq!(f.status, 502);
    assert_eq!(
        f.detail(),
        "FlareSolverr 测试失败：无法连接代理或目标站超时"
    );

    // Non-object manifest.json mirrors Python AttributeError -> HTTP 500 with exact detail.
    env.core
        .settings
        .put(
            "resource_db",
            json!({"enabled": true, "dsn": "postgresql://u:topsecret@127.0.0.1:1/db", "note": ""}),
        )
        .await
        .unwrap();
    let bdir = backups_dir(&env.core).join("resource-db");
    std::fs::create_dir_all(&bdir).unwrap();
    let list_zip = make_zip_bytes(&[("manifest.json", b"[1,2,3]")]);
    std::fs::write(bdir.join("list-manifest.zip"), list_zip).unwrap();

    let imp = call_json(
        &env.app,
        Method::POST,
        "/api/settings/resource-db/backups/import",
        Some(&env.admin_token),
        json!({"filename": "list-manifest.zip"}),
    )
    .await;
    assert_eq!(imp.status, 500, "{:?}", imp.json());
    assert_eq!(
        imp.detail(),
        "导入失败：'list' object has no attribute 'get'"
    );

    // Unreachable PG for export fails fast (direct connection probe, no 15s pool acquire timeout)
    // and redacts password in driver detail.
    let start = std::time::Instant::now();
    let exp = call_json(
        &env.app,
        Method::POST,
        "/api/settings/resource-db/backups/export",
        Some(&env.admin_token),
        json!({}),
    )
    .await;
    assert_eq!(exp.status, 500, "{:?}", exp.json());
    assert!(
        start.elapsed().as_secs() < 8,
        "export DSN failure took too long"
    );
    assert!(exp.detail().starts_with("导出失败："), "{:?}", exp.json());
    assert!(!exp.detail().contains("topsecret"));
    assert!(!exp.detail().contains("pool timed out"));
}
