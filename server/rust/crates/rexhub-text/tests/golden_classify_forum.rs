use rexhub_text::classify::classify_maker_kind_with_board_map;
use rexhub_text::forum_title::clean_forum_zh_title;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

fn contract_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contract")
        .join(name)
}

#[test]
fn classify_contract_vectors() {
    let raw = std::fs::read_to_string(contract_path("classify_vectors.json")).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    let mut overrides_map = HashMap::new();
    for (k, v) in doc["board_region_overrides"].as_object().unwrap() {
        overrides_map.insert(k.clone(), v.as_str().unwrap().to_string());
    }
    let vectors = doc["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 844);
    let mut tested = 0usize;
    let mut failed = Vec::new();
    for (i, v) in vectors.iter().enumerate() {
        let inp = &v["input"];
        let text = inp["text"].as_str().unwrap_or("");
        let urls: Vec<String> = inp["urls"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let got = classify_maker_kind_with_board_map(
            text,
            &urls,
            inp["kind_hint"].as_str(),
            inp["region_hint"].as_str(),
            inp["board_fid"].as_str(),
            Some(&overrides_map),
        );
        let expected = v["expected"].as_str().map(str::to_string);
        if got != expected {
            failed.push(format!(
                "#{i} input={inp} expected={expected:?} got={got:?}"
            ));
        }
        tested += 1;
    }
    assert_eq!(tested, 844);
    assert!(
        failed.is_empty(),
        "{} / {} classify vectors failed:\n{}",
        failed.len(),
        vectors.len(),
        failed
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn forum_title_contract_vectors() {
    let raw = std::fs::read_to_string(contract_path("forum_title_vectors.json")).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    let vectors = doc["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 768);
    let mut tested = 0usize;
    let mut failed = Vec::new();
    for (i, v) in vectors.iter().enumerate() {
        let inp = &v["input"];
        let actors: Option<Vec<String>> = inp["actors"].as_array().map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
        let got = clean_forum_zh_title(
            inp["raw"].as_str().unwrap_or(""),
            inp["code"].as_str().unwrap_or(""),
            actors.as_deref(),
            inp["allow_weak"].as_bool().unwrap_or(false),
        );
        let expected = v["expected"].as_str().unwrap_or("");
        if got != expected {
            failed.push(format!(
                "#{i} raw={:?} code={:?} actors={:?} weak={} expected={expected:?} got={got:?}",
                inp["raw"].as_str(),
                inp["code"].as_str(),
                inp["actors"],
                inp["allow_weak"],
            ));
        }
        tested += 1;
    }
    assert_eq!(tested, 768);
    assert!(
        failed.is_empty(),
        "{} / {} forum_title vectors failed:\n{}",
        failed.len(),
        vectors.len(),
        failed
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
