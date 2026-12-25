use rexhub_text::keywords::{
    build_keyword_filter, cut_words, extract_keywords, has_cjk, jieba_cut, name_rank,
    split_alias_query_terms, trgm_usable,
};
use rexhub_text::pack_bleed as pb;
use rexhub_text::resource_format as rf;
use serde_json::{Value, json};
use std::collections::HashSet;

fn load_vectors() -> Value {
    serde_json::from_str(include_str!("data/keywords_pack_vectors.json")).unwrap()
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn opt_val<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| !x.is_null())
}

#[test]
fn keywords_python_vectors() {
    let doc = load_vectors();
    let mut failed: Vec<String> = Vec::new();

    let cases = doc["split_alias_query_terms"].as_array().unwrap();
    for (i, v) in cases.iter().enumerate() {
        let got = split_alias_query_terms(
            v["input"]["q"].as_str().unwrap_or(""),
            v["input"]["limit"].as_u64().unwrap() as usize,
        );
        assert_eq!(json!(got), v["expected"], "split_alias_query_terms #{i}");
    }
    assert_eq!(cases.len(), 64);

    let cases = doc["build_keyword_filter"].as_array().unwrap();
    for (i, v) in cases.iter().enumerate() {
        let inp = &v["input"];
        let (sql, params, cb) = build_keyword_filter(
            inp["keywords"].as_array().unwrap(),
            inp["match_mode"].as_str().unwrap(),
            opt_str(inp, "full_keyword"),
            inp["field"].as_str().unwrap(),
        );
        assert_eq!(sql, v["expected"]["sql"].as_str().unwrap(), "sql #{i}");
        // Python builds variants from a `set`, whose order varies with PYTHONHASHSEED.
        // Compare exact param multiset (values + multiplicity) and exact code_bound.
        let mut got_sorted: Vec<String> = params.iter().map(|p| p.to_string()).collect();
        let mut exp_sorted: Vec<String> = v["expected"]["params"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.to_string())
            .collect();
        got_sorted.sort();
        exp_sorted.sort();
        assert_eq!(got_sorted, exp_sorted, "params multiset #{i}");
        assert_eq!(json!(cb), v["expected"]["code_bound"], "cb #{i}");
    }
    assert_eq!(cases.len(), 13);

    let cases = doc["name_rank"].as_array().unwrap();
    for (i, v) in cases.iter().enumerate() {
        let got = name_rank(
            v["input"]["name"].as_str().unwrap_or(""),
            v["input"]["keyword"].as_str().unwrap_or(""),
        );
        assert_eq!(got, v["expected"].as_i64().unwrap(), "name_rank #{i}");
    }
    assert_eq!(cases.len(), 14);

    let cases = doc["has_cjk_trgm"].as_array().unwrap();
    for v in cases {
        let s = v["input"].as_str().unwrap();
        assert_eq!(has_cjk(s), v["has_cjk"].as_bool().unwrap());
        assert_eq!(trgm_usable(s), v["trgm_usable"].as_bool().unwrap());
    }
    assert_eq!(cases.len(), 8);

    let cases = doc["extract_keywords_exact_only"].as_array().unwrap();
    for (i, v) in cases.iter().enumerate() {
        let q = v["input"]["q"].as_str().unwrap_or("");
        let mode = v["input"]["mode"].as_str().unwrap();
        let got = extract_keywords(q, mode);
        if json!(got) != v["expected"] {
            failed.push(format!(
                "#{i} q={q:?} mode={mode} expected={} got={}",
                v["expected"],
                json!(got)
            ));
        }
    }
    assert!(
        failed.is_empty(),
        "{}/{} extract_keywords failed:\n{}",
        failed.len(),
        cases.len(),
        failed
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(cases.len(), 36);

    // jieba_cut / cut_words structural invariants
    assert!(cut_words("").is_empty());
    assert_eq!(jieba_cut("   "), Vec::<Value>::new());
    let words = cut_words("三浦歩美出演的中文字幕电影");
    assert!(!words.is_empty());
    let expected_jc: Vec<Value> = words
        .iter()
        .map(|(w, r)| json!({ "keyword": w, "required": r }))
        .collect();
    assert_eq!(jieba_cut("三浦歩美出演的中文字幕电影"), expected_jc);
    assert!(extract_keywords("", "fuzzy")[0]["keyword"] == "");
}

#[test]
fn pack_bleed_python_vectors() {
    let doc = load_vectors();
    let mut total_asserted = 0usize;

    let cases = doc["normalize_ed2k_links"].as_array().unwrap();
    for v in cases {
        let inp = &v["input"];
        let got =
            pb::normalize_ed2k_links(opt_val(inp, "ed2k_links"), opt_str(inp, "fallback_link"));
        assert_eq!(json!(got), v["expected"]);
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 30);

    let cases = doc["parse_ed2k_link"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            pb::parse_ed2k_link(v["input"].as_str().unwrap()).unwrap_or(Value::Null),
            v["expected"]
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 9);

    let cases = doc["parse_magnet_link"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            pb::parse_magnet_link(v["input"].as_str().unwrap()).unwrap_or(Value::Null),
            v["expected"]
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 9);

    let cases = doc["link_matches_hash"].as_array().unwrap();
    for v in cases {
        let inp = &v["input"];
        assert_eq!(
            pb::link_matches_hash(opt_str(inp, "link"), opt_str(inp, "hash")),
            v["expected"].as_bool().unwrap()
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 25);

    let cases = doc["distinct_download_hash_count"].as_array().unwrap();
    for v in cases {
        let inp = &v["input"];
        assert_eq!(
            pb::distinct_download_hash_count(
                opt_val(inp, "ed2k_links"),
                opt_str(inp, "fallback_link")
            ) as u64,
            v["expected"].as_u64().unwrap()
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 12);

    let cases = doc["is_unsplit_multi_hash_row"].as_array().unwrap();
    for v in cases {
        let i = &v["input"];
        assert_eq!(
            pb::is_unsplit_multi_hash_row(
                opt_str(i, "hash_"),
                opt_str(i, "filename"),
                opt_str(i, "title"),
                opt_val(i, "ed2k_links"),
                opt_str(i, "fallback_link"),
            ),
            v["expected"].as_bool().unwrap(),
            "input={i}"
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 5);

    let cases = doc["links_for_resource_hash"].as_array().unwrap();
    for v in cases {
        let i = &v["input"];
        assert_eq!(
            pb::links_for_resource_hash(
                opt_str(i, "hash_"),
                opt_val(i, "ed2k_links"),
                opt_str(i, "fallback_link"),
                opt_str(i, "filename"),
                opt_str(i, "title"),
                i["unsplit"].as_bool(),
            ),
            serde_json::from_value::<Vec<String>>(v["expected"].clone()).unwrap(),
            "input={i}"
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 15);

    let cases = doc["is_pack_bleed_item"].as_array().unwrap();
    for (idx, v) in cases.iter().enumerate() {
        let i = &v["input"];
        let got = pb::is_pack_bleed_item(
            opt_str(i, "title"),
            opt_str(i, "filename"),
            opt_str(i, "description"),
            opt_str(i, "hash_"),
            opt_str(i, "ed2k_link"),
            opt_val(i, "ed2k_links"),
        );
        assert_eq!(got, v["expected"].as_bool().unwrap(), "#{idx} input={i}");
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 60);

    let cases = doc["get_description_field"].as_array().unwrap();
    for v in cases {
        let i = &v["input"];
        let got =
            pb::get_description_field(opt_str(i, "description"), i["label"].as_str().unwrap());
        assert_eq!(got, v["expected"].as_str().map(str::to_string), "input={i}");
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 36);

    let cases = doc["first_maker_code_in"].as_array().unwrap();
    for (idx, v) in cases.iter().enumerate() {
        let t = v["input"].as_str().unwrap_or("");
        assert_eq!(
            pb::first_maker_code_in(t)
                .map(Value::String)
                .unwrap_or(Value::Null),
            v["expected"],
            "first_maker_code_in #{idx} {t:?}"
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 13);

    let cases = doc["resource_names_align"].as_array().unwrap();
    for v in cases {
        let a = v["input"][0].as_str().unwrap();
        let b = v["input"][1].as_str().unwrap();
        assert_eq!(
            pb::resource_names_align(a, b),
            v["expected"].as_bool().unwrap()
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 6);

    let cases = doc["is_pack_style_title"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            pb::is_pack_style_title(v["input"].as_str().unwrap()),
            v["expected"].as_bool().unwrap()
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 7);

    let cases = doc["image_url_matches_maker_code"].as_array().unwrap();
    for (idx, v) in cases.iter().enumerate() {
        let i = &v["input"];
        assert_eq!(
            pb::image_url_matches_maker_code(
                i["url"].as_str().unwrap(),
                i["code"].as_str().unwrap()
            ),
            v["expected"].as_bool().unwrap(),
            "image_url #{idx} {i}"
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 6);

    let cases = doc["guess_netcdn_jacket_urls"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            json!(pb::guess_netcdn_jacket_urls(v["input"].as_str().unwrap())),
            v["expected"]
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 7);

    let cases = doc["filter_preview_images_in_order"].as_array().unwrap();
    for v in cases {
        let i = &v["input"];
        assert_eq!(
            json!(pb::filter_preview_images_in_order(
                opt_val(i, "images"),
                i["limit"].as_u64().unwrap() as usize
            )),
            v["expected"]
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 28);

    let cases = doc["gallery_preview_images"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            json!(pb::gallery_preview_images(if v["input"].is_null() {
                None
            } else {
                Some(&v["input"])
            })),
            v["expected"]
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 7);

    let cases = doc["preview_host_flags"].as_array().unwrap();
    for v in cases {
        let u = v["input"].as_str().unwrap();
        assert_eq!(
            pb::is_valid_preview_url(u),
            v["is_valid_preview_url"].as_bool().unwrap()
        );
        assert_eq!(
            pb::is_jacket_cover_url(u),
            v["is_jacket_cover_url"].as_bool().unwrap()
        );
        assert_eq!(
            pb::is_forum_cover_host(u),
            v["is_forum_cover_host"].as_bool().unwrap()
        );
        assert_eq!(
            pb::is_unreliable_cover_host(u),
            v["is_unreliable_cover_host"].as_bool().unwrap()
        );
        assert_eq!(
            pb::is_public_download_link(Some(u)),
            v["is_public_download_link"].as_bool().unwrap()
        );
        total_asserted += 5;
    }
    assert_eq!(cases.len(), 19);

    let cases = doc["pick_covers_for_code"].as_array().unwrap();
    for (idx, v) in cases.iter().enumerate() {
        let i = &v["input"];
        let got = pb::pick_covers_for_code(
            i["code"].as_str().unwrap(),
            opt_val(i, "images"),
            i["limit"].as_u64().unwrap() as usize,
        );
        assert_eq!(json!(got), v["expected"], "pick_covers #{idx} {i}");
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 28);

    let cases = doc["pick_previews_for_resource"].as_array().unwrap();
    for (idx, v) in cases.iter().enumerate() {
        let i = &v["input"];
        let got = pb::pick_previews_for_resource(
            i["hash_"].as_str().unwrap(),
            opt_str(i, "name"),
            opt_val(i, "ed2k_links"),
            opt_str(i, "fallback_link"),
            opt_val(i, "preview_images"),
            opt_str(i, "title"),
        );
        assert_eq!(json!(got), v["expected"], "pick_previews #{idx} {i}");
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 108);

    let cases = doc["format_size_gb"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            pb::format_size_gb(v["input"].as_f64().unwrap()),
            v["expected"].as_str().unwrap()
        );
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 7);

    let cases = doc["own_maker_codes_for_index_row"].as_array().unwrap();
    for (idx, v) in cases.iter().enumerate() {
        let i = &v["input"];
        let (codes, pack) = pb::own_maker_codes_for_index_row(
            i["prefix"].as_str().unwrap(),
            opt_str(i, "filename"),
            opt_str(i, "title"),
            None,
            None,
            opt_str(i, "description"),
            opt_str(i, "hash_"),
            opt_val(i, "ed2k_links"),
            opt_str(i, "ed2k_link"),
        );
        assert_eq!(json!([codes, pack]), v["expected"], "own_maker #{idx} {i}");
        total_asserted += 1;
    }
    assert_eq!(cases.len(), 6);

    assert!(
        total_asserted > 500,
        "expected >500 individual assertions, got {total_asserted}"
    );
}

#[test]
fn resource_format_python_vectors() {
    let doc = load_vectors();

    let cases = doc["to_epoch_seconds"].as_array().unwrap();
    for (i, v) in cases.iter().enumerate() {
        let got = rf::to_epoch_seconds(&v["input"]);
        assert_eq!(
            got,
            v["expected"].as_i64().unwrap(),
            "to_epoch_seconds #{i} input={}",
            v["input"]
        );
    }
    assert_eq!(cases.len(), 12);

    let cases = doc["link_kind_of"].as_array().unwrap();
    for v in cases {
        assert_eq!(
            rf::link_kind_of(v["input"].as_str().unwrap_or("")),
            v["expected"].as_str().unwrap()
        );
    }
    assert_eq!(cases.len(), 7);

    let cases = doc["parse_ed2k"].as_array().unwrap();
    for v in cases {
        let got = rf::parse_ed2k(v["input"].as_str().unwrap()).unwrap_or(Value::Null);
        assert_eq!(got, v["expected"], "parse_ed2k input={}", v["input"]);
    }
    assert_eq!(cases.len(), 10);

    // Pure pack_unsplit_hashes & pack_row_unsplit checks (no PG IO).
    let h1 = "A".repeat(32);
    let h2 = "B".repeat(32);
    let l1 = format!("ed2k://|file|a.mp4|100|{h1}|/");
    let l2 = format!("ed2k://|file|b.mp4|100|{h2}|/");
    let rows = vec![json!({"hash": h1, "ed2k_link": l1, "ed2k_links": [l1, l2]})];
    let mut known = HashSet::new();
    known.insert(h1.clone());
    known.insert(h2.clone());
    assert!(rf::pack_unsplit_hashes_with_known(&rows, &known).is_empty());
    assert!(rf::pack_unsplit_hashes_with_known(&rows, &HashSet::from([h1.clone()])).contains(&h1));
    assert!(rf::pack_row_unsplit(&rows[0]));
}
