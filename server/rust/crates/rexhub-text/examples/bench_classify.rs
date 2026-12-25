use rexhub_text::classify::classify_maker_kind;
use rexhub_text::forum_title::clean_forum_zh_title;
use serde_json::Value;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let corpus_raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract/classify_bench_corpus.json"
    ));
    let corpus: Vec<String> = serde_json::from_str::<Value>(corpus_raw)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();

    let baseline_raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract/python_bench_baseline.json"
    ));
    let baseline: Value = serde_json::from_str(baseline_raw).unwrap();
    let py_classify_ms = baseline["classify_maker_kind"]["elapsed_ms"]
        .as_f64()
        .unwrap();
    let py_classify_ns = baseline["classify_maker_kind"]["ns_per_call"]
        .as_f64()
        .unwrap();

    for k in 0..600 {
        black_box(classify_maker_kind(
            black_box(&corpus[k % corpus.len()]),
            &[],
            None,
            None,
            None,
        ));
    }

    let iterations = 10_000usize;
    let t0 = Instant::now();
    let mut non_null = 0usize;
    for k in 0..iterations {
        let r = classify_maker_kind(black_box(&corpus[k % corpus.len()]), &[], None, None, None);
        if black_box(&r).is_some() {
            non_null += 1;
        }
    }
    let elapsed = t0.elapsed();
    let ms = elapsed.as_secs_f64() * 1000.0;
    let ns_per_call = elapsed.as_nanos() as f64 / iterations as f64;
    let speedup = py_classify_ms / ms;
    let ns_speedup = py_classify_ns / ns_per_call;
    println!(
        "classify_maker_kind rust release: iterations={iterations}, non_null={non_null}, elapsed_ms={ms:.3}, ns_per_call={ns_per_call:.1}, calls_per_second={:.1}",
        iterations as f64 / elapsed.as_secs_f64()
    );
    println!(
        "classify_maker_kind python baseline: elapsed_ms={py_classify_ms:.3}, ns_per_call={py_classify_ns:.1}, speedup_by_ms={speedup:.2}x, speedup_by_ns={ns_speedup:.2}x"
    );

    let forum_raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract/forum_title_vectors.json"
    ));
    let fdoc: Value = serde_json::from_str(forum_raw).unwrap();
    let fvec = fdoc["vectors"].as_array().unwrap();
    let clean_cases: Vec<(String, String)> = fvec
        .iter()
        .map(|v| {
            (
                v["input"]["raw"].as_str().unwrap_or("").to_string(),
                v["input"]["code"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    for k in 0..1000 {
        let (r, c) = &clean_cases[k % clean_cases.len()];
        black_box(clean_forum_zh_title(
            black_box(r),
            black_box(c),
            None,
            false,
        ));
    }
    let py_clean_ms = baseline["clean_forum_zh_title"]["elapsed_ms"]
        .as_f64()
        .unwrap();
    let clean_iters = 20_000usize;
    let t1 = Instant::now();
    for k in 0..clean_iters {
        let (r, c) = &clean_cases[k % clean_cases.len()];
        black_box(clean_forum_zh_title(
            black_box(r),
            black_box(c),
            None,
            false,
        ));
    }
    let clean_elapsed = t1.elapsed();
    let clean_ms = clean_elapsed.as_secs_f64() * 1000.0;
    println!(
        "clean_forum_zh_title rust release (vectors raw/code, actors=None): elapsed_ms={clean_ms:.3}, ns_per_call={:.1}, speedup_by_ms={:.2}x (python={py_clean_ms:.3}ms)",
        clean_elapsed.as_nanos() as f64 / clean_iters as f64,
        py_clean_ms / clean_ms
    );
}
