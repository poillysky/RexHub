use rexhub_text::pan_targets::{
    normalize_source, p115_maker_targets, p115_targets, resolve_p115_folder,
};
use rexhub_text::stream::{
    default_sub_url, hls_with_vod_type, rewrite_playlist, sign_stream_token_with, validate_sub,
    verify_stream_token_with,
};
use serde_json::Value;

fn load_contract(name: &str) -> Value {
    let raw = std::fs::read_to_string(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract/").to_string() + name,
    )
    .unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn pan_targets_contract_vectors() {
    let doc = load_contract("pan_targets_vectors.json");

    let targets_cases = doc["p115_targets_vectors"].as_array().unwrap();
    assert_eq!(targets_cases.len(), 23);
    let mut tested_targets = 0usize;
    let mut failed = Vec::new();
    for (i, v) in targets_cases.iter().enumerate() {
        let got = p115_targets(if v["input"].is_null() {
            None
        } else {
            Some(&v["input"])
        });
        if got != v["expected"] {
            failed.push(format!(
                "#targets[{i}] input={} expected={} got={}",
                v["input"], v["expected"], got
            ));
        }
        tested_targets += 1;
    }
    assert!(
        failed.is_empty(),
        "{}",
        failed
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(tested_targets, targets_cases.len());

    let maker_cases = doc["p115_maker_targets_vectors"].as_array().unwrap();
    assert_eq!(maker_cases.len(), 22);
    let mut tested_maker = 0usize;
    for (i, v) in maker_cases.iter().enumerate() {
        let got = p115_maker_targets(if v["input"].is_null() {
            None
        } else {
            Some(&v["input"])
        });
        assert_eq!(got, v["expected"], "maker_targets #{i}");
        tested_maker += 1;
    }
    assert_eq!(tested_maker, maker_cases.len());

    let vectors = doc["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 1035);
    let mut tested = 0usize;
    failed.clear();
    for (i, v) in vectors.iter().enumerate() {
        let inp = &v["input"];
        let raw = if inp["raw"].is_null() {
            None
        } else {
            Some(&inp["raw"])
        };
        let scalar_str = |key: &str| -> Option<String> {
            match &inp[key] {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }
        };
        let s_source = scalar_str("source");
        let s_region = scalar_str("region");
        let s_kind = scalar_str("maker_kind");
        let s_cid = scalar_str("folder_cid");
        let got = resolve_p115_folder(
            raw,
            s_source.as_deref(),
            s_region.as_deref(),
            s_kind.as_deref(),
            s_cid.as_deref(),
        );
        let exp_arr = v["expected"].as_array().unwrap();
        let exp = (
            exp_arr[0].as_str().unwrap().to_string(),
            exp_arr[1].as_str().unwrap().to_string(),
        );
        if got != exp {
            failed.push(format!(
                "#resolve[{i}] input={inp} expected={exp:?} got={got:?}"
            ));
        }
        tested += 1;
    }
    assert!(
        failed.is_empty(),
        "{}/{} resolve failed:\n{}",
        failed.len(),
        vectors.len(),
        failed
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(tested, 1035);

    assert_eq!(normalize_source(Some("japan_censored"), None), "maker");
}

#[test]
fn shortdrama_stream_contract_vectors() {
    let doc = load_contract("shortdrama_stream_vectors.json");

    let token_vectors = doc["token_vectors"].as_array().unwrap();
    assert_eq!(token_vectors.len(), 15);
    let mut tested_token = 0usize;
    for (i, v) in token_vectors.iter().enumerate() {
        let inp = &v["input"];
        let key = hex_decode(inp["key_hex"].as_str().unwrap());
        let user_id_v = &inp["user_id"];
        let user_id = match user_id_v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => "None".to_string(),
        };
        if !inp["sign_time"].is_null() {
            let sign_time = inp["sign_time"].as_f64().unwrap();
            let got_token = sign_stream_token_with(&user_id, &key, sign_time);
            assert_eq!(
                Some(got_token.as_str()),
                v["expected_token"].as_str(),
                "token #{i} ({})",
                v["label"]
            );
        } else {
            assert!(v["expected_token"].is_null());
        }
        let verify_token: Option<String> = match &inp["verify_token"] {
            Value::String(s) => Some(s.clone()),
            _ => None,
        };
        let verify_time = inp["verify_time"].as_f64().unwrap();
        let got = verify_stream_token_with(verify_token.as_deref(), &key, verify_time);
        assert_eq!(
            got.as_deref(),
            v["expected"].as_str(),
            "verify #{i} ({})",
            v["label"]
        );
        tested_token += 1;
    }
    assert_eq!(tested_token, 15);

    let m3u8_vectors = doc["m3u8_vectors"].as_array().unwrap();
    assert_eq!(m3u8_vectors.len(), 24);
    let mut tested_m3u8 = 0usize;
    for (i, v) in m3u8_vectors.iter().enumerate() {
        let inp = &v["input"];
        let hub_base = inp["hub_base"].as_str().unwrap();
        let sub = inp["sub"].as_str().unwrap_or("");
        let target = if !sub.is_empty() {
            validate_sub(hub_base, sub).expect("m3u8 sub override valid")
        } else {
            inp["default_play_url"].as_str().unwrap().to_string()
        };
        assert_eq!(
            target,
            v["resolved_base_url"].as_str().unwrap(),
            "base_url #{i}"
        );
        let site = inp["site"].as_str().unwrap();
        let ep_id = inp["episode_id"].as_str().unwrap();
        let token_q = inp["token_query"].as_str().unwrap_or("");
        let rewritten = rewrite_playlist(inp["text"].as_str().unwrap(), &target, |absolute| {
            default_sub_url(hub_base, site, ep_id, absolute, token_q)
        });
        assert_eq!(
            rewritten,
            v["expected_rewrite"].as_str().unwrap(),
            "rewrite #{i} ({})",
            v["label"]
        );
        let raw_bytes = rewritten.as_bytes();
        let clen = raw_bytes.len().to_string();
        let normalized = hls_with_vod_type(raw_bytes, Some(&clen));
        assert_eq!(
            normalized.is_some(),
            v["expected_vod_normalized_applied"].as_bool().unwrap(),
            "vod applied #{i}"
        );
        let final_bytes = normalized.unwrap_or_else(|| raw_bytes.to_vec());
        assert_eq!(
            String::from_utf8(final_bytes).unwrap(),
            v["expected"].as_str().unwrap(),
            "final #{i} ({})",
            v["label"]
        );
        tested_m3u8 += 1;
    }
    assert_eq!(tested_m3u8, 24);

    let sub_vectors = doc["validate_sub_vectors"].as_array().unwrap();
    assert_eq!(sub_vectors.len(), 9);
    let mut tested_sub = 0usize;
    for (i, v) in sub_vectors.iter().enumerate() {
        let inp = &v["input"];
        let got = validate_sub(
            inp["hub_base"].as_str().unwrap(),
            inp["sub"].as_str().unwrap_or(""),
        );
        if let Some(status) = v["expected_error_status"].as_u64() {
            assert_eq!(got, Err(status as u16), "validate_sub #{i}");
            assert!(v["expected"].is_null());
        } else {
            assert_eq!(
                got.as_deref(),
                Ok(v["expected"].as_str().unwrap()),
                "validate_sub #{i}"
            );
        }
        tested_sub += 1;
    }
    assert_eq!(tested_sub, 9);
}

fn hex_decode(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
