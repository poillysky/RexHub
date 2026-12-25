use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use rexhub_core::CoreState;

use crate::common::{py_str_or_empty, py_truthy};
use crate::pgutil::{PgParam, row_str};

const HEADROOM_MIN: i64 = 10;
const HEADROOM_PCT: f64 = 0.03;
const ROUND_STEP: i64 = 10;
const SERIAL_GAP_ABS: i64 = 50;
const SERIAL_GAP_REL: f64 = 0.35;
const SERIAL_GAP_ABS_CAP: i64 = 120;
const SERIAL_CLUSTER_MIN: usize = 3;
const SERIAL_CLUSTER_MIN_FRAC: f64 = 0.05;
/// 增量刷新只扫描最近一批帖子：旧前缀的既有范围会保留，无需每次全库取 20 万行。
const PREFIX_REFRESH_RECENT_POSTS: i64 = 5000;

static CODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^A-Z0-9\-_])([A-Z]{2,12}|\d{2,3}[A-Z]{2,10}|[A-Z]+\d+[A-Z]*)[-_\s]?(\d{2,6})",
    )
    .unwrap()
});

pub fn cache_path(state: &CoreState) -> PathBuf {
    state.paths.data_dir.join("prefix").join("code-ranges.json")
}

pub fn norm_prefix(prefix: &str) -> String {
    prefix.trim().to_uppercase().replace('_', "-")
}

pub fn estimate_to(db_max: i64) -> i64 {
    if db_max <= 0 {
        return 0;
    }
    let buf = HEADROOM_MIN.max((db_max as f64 * HEADROOM_PCT + 0.999) as i64);
    let raw = db_max + buf;
    ((raw + ROUND_STEP - 1) / ROUND_STEP) * ROUND_STEP
}

pub fn robust_serial_max(nums: &[i64]) -> i64 {
    let mut uniq: Vec<i64> = nums.iter().copied().filter(|n| *n > 0).collect();
    uniq.sort_unstable();
    uniq.dedup();
    if uniq.is_empty() {
        return 0;
    }
    if uniq.len() == 1 {
        return uniq[0];
    }
    let mut clusters: Vec<Vec<i64>> = vec![vec![uniq[0]]];
    for &x in &uniq[1..] {
        let prev = *clusters.last().unwrap().last().unwrap();
        let thr = (prev as f64 * SERIAL_GAP_REL) as i64;
        let thr = thr.clamp(SERIAL_GAP_ABS, SERIAL_GAP_ABS_CAP);
        if x - prev > thr {
            clusters.push(vec![x]);
        } else {
            clusters.last_mut().unwrap().push(x);
        }
    }
    let total = uniq.len();
    let min_size =
        SERIAL_CLUSTER_MIN.max((total as f64 * SERIAL_CLUSTER_MIN_FRAC + 0.999) as usize);
    let mut candidates: Vec<Vec<i64>> = clusters
        .iter()
        .filter(|c| c.len() >= min_size)
        .cloned()
        .collect();
    if candidates.is_empty()
        && let Some(big) = clusters.iter().max_by_key(|c| c.len())
    {
        candidates.push(big.clone());
    }
    candidates.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| b.last().cmp(&a.last())));
    let mut best = candidates[0].clone();
    if candidates.len() > 1 {
        let second = &candidates[1];
        if second.len() * 10 >= best.len() * 9 && second.last() > best.last() {
            best = second.clone();
        }
    }
    *best.last().unwrap_or(&0)
}

pub fn choose_pad(prefix: &str, to: i64) -> i64 {
    if prefix
        .chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        if to < 10000 {
            4
        } else {
            to.to_string().len().max(4) as i64
        }
    } else {
        3
    }
}

pub fn skip_and_noise(state: &CoreState) -> (HashSet<String>, HashSet<String>) {
    const EMBED: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../maps/prefixes/code-shapes.json"
    ));
    let disk = std::fs::read_to_string(state.paths.maps_dir.join("prefixes/code-shapes.json")).ok();
    let doc: Value = disk
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .or_else(|| serde_json::from_str(EMBED).ok())
        .unwrap_or(json!({}));
    let to_set = |key: &str| {
        doc.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| py_str_or_empty(Some(v))).collect())
            .unwrap_or_default()
    };
    (to_set("skipPrefixes"), to_set("noiseTokens"))
}

fn load_maker_prefixes(state: &CoreState) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for region in ["japan", "china", "western"] {
        let path = state
            .paths
            .maps_dir
            .join("makers")
            .join(format!("av-makers.{region}.json"));
        let raw = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        if let Some(arr) = raw.and_then(|v| v.as_array().cloned()) {
            for m in arr {
                if let Some(ps) = m.get("prefixes").and_then(Value::as_array) {
                    for p in ps {
                        let k = norm_prefix(&py_str_or_empty(Some(p)));
                        if !k.is_empty() && seen.insert(k.clone()) {
                            out.push(k);
                        }
                    }
                }
            }
        }
    }
    out
}

fn empty_doc(skip: &HashSet<String>) -> Value {
    let mut s: Vec<String> = skip.iter().cloned().collect();
    s.sort();
    json!({
        "version": "dbmax-daily-v2",
        "updated": "",
        "principle": "to 由库内流水主簇稳健上限 + 余量估算；大空洞后的离群高号不计；每日增量上调，离群修正可下调",
        "format": "CODE = PREFIX + '-' + zeroPad(n, pad)",
        "ranges": {},
        "skip": s,
    })
}

fn read_doc_file(state: &CoreState, path: &std::path::Path) -> Option<Value> {
    let v = state.json.read_value(path)?;
    if v.is_object() && v.get("ranges").map(Value::is_object).unwrap_or(false) {
        Some(v)
    } else {
        None
    }
}

pub fn ensure_loaded(state: &CoreState) -> Value {
    let cp = cache_path(state);
    if let Some(doc) = read_doc_file(state, &cp) {
        return doc;
    }
    let (skip, _) = skip_and_noise(state);
    let seed_path = state.paths.maps_dir.join("prefixes/code-ranges.json");
    let doc = read_doc_file(state, &seed_path).unwrap_or_else(|| empty_doc(&skip));
    if let Some(parent) = cp.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = state.json.write_value(&cp, &doc);
    doc
}

pub fn get_range(state: &CoreState, prefix: &str) -> Option<Value> {
    let key = norm_prefix(prefix);
    if key.is_empty() {
        return None;
    }
    let (skip_set, _) = skip_and_noise(state);
    let doc = ensure_loaded(state);
    let in_doc_skip = doc
        .get("skip")
        .and_then(Value::as_array)
        .map(|a| a.iter().any(|v| v.as_str() == Some(&key)))
        .unwrap_or(false);
    if in_doc_skip || skip_set.contains(&key) {
        return None;
    }
    let updated = doc
        .get("updated")
        .filter(|v| py_truthy(v))
        .cloned()
        .or_else(|| doc.get("updated_at").cloned())
        .unwrap_or(Value::Null);
    if let Some(r) = doc.get("ranges").and_then(|rs| rs.get(&key)) {
        let frm = row_val_i64_field(r.get("from"), 1).max(1);
        let to = row_val_i64_field(r.get("to"), frm).max(frm);
        let pad = row_val_i64_field(r.get("pad"), 3).clamp(1, 8);
        return Some(json!({
            "prefix": key,
            "from": frm,
            "to": to,
            "pad": pad,
            "total": to - frm + 1,
            "db_max": r.get("db_max").cloned().unwrap_or(Value::Null),
            "source": r.get("source").cloned().unwrap_or(Value::Null),
            "padLocked": r.get("padLocked").map(py_truthy).unwrap_or(false),
            "updated": updated,
            "sample": format!("{key}-{}", pad_zeros(1, pad as usize)),
        }));
    }
    let pad = choose_pad(&key, 99);
    Some(json!({
        "prefix": key,
        "from": 1,
        "to": 99,
        "pad": pad,
        "total": 99,
        "db_max": Value::Null,
        "source": "default",
        "padLocked": false,
        "updated": updated,
        "sample": format!("{key}-{}", pad_zeros(1, pad as usize)),
    }))
}

fn pad_zeros(n: i64, width: usize) -> String {
    format!("{n:0width$}", width = width)
}

fn row_val_i64_field(v: Option<&Value>, default: i64) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(default),
        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(default),
        _ => default,
    }
}

pub fn set_pad(state: &CoreState, prefix: &str, pad: i64, lock: bool) -> Option<Value> {
    let key = norm_prefix(prefix);
    let (skip_set, _) = skip_and_noise(state);
    if key.is_empty() || skip_set.contains(&key) {
        return None;
    }
    let width = pad.clamp(1, 8);
    let cp = cache_path(state);
    if let Some(parent) = cp.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = ensure_loaded(state);
    let now_str = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let key_in = key.clone();
    let res = state.json.update_value(&cp, json!({}), move |mut doc| {
        if !doc.is_object() {
            doc = json!({"ranges": {}});
        }
        let mut ranges = doc
            .get("ranges")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut entry = ranges
            .get(&key_in)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(|| {
                let mut m = Map::new();
                m.insert("from".into(), json!(1));
                m.insert("to".into(), json!(99));
                m.insert("pad".into(), json!(width));
                m.insert("source".into(), json!("user-pad"));
                m
            });
        entry.insert("pad".into(), json!(width));
        if lock {
            entry.insert("padLocked".into(), Value::Bool(true));
        } else {
            entry.remove("padLocked");
        }
        let src = py_str_or_empty(entry.get("source"));
        entry.insert(
            "source".into(),
            json!(if src.is_empty() { "user-pad" } else { &src }),
        );
        ranges.insert(key_in.clone(), Value::Object(entry));
        // BTreeMap-backed Map keeps keys sorted like Python dict(sorted(ranges.items())).
        let sorted: Map<String, Value> = ranges.into_iter().collect();
        doc["ranges"] = Value::Object(sorted);
        doc["updated_at"] = Value::String(now_str.clone());
        doc
    });
    if res.is_err() {
        return None;
    }
    get_range(state, &key)
}

/// Pure merge port of `ranges.refresh_from_db` document assembly.
pub fn merge_ranges_doc(
    prev_ranges: &Value,
    maxima: &HashMap<String, i64>,
    prefixes: &[String],
    skip_prefixes: &HashSet<String>,
    incremental: bool,
) -> Value {
    let mut skip: Vec<String> = prefixes
        .iter()
        .filter(|p| skip_prefixes.contains(*p) || skip_prefixes.contains(&p.replace('-', "")))
        .cloned()
        .collect();
    skip.sort();
    skip.dedup();

    let mut ranges = BTreeMap::new();
    for p in prefixes {
        if skip_prefixes.contains(p) || skip_prefixes.contains(&p.replace('-', "")) {
            continue;
        }
        let db_max = maxima.get(p).copied().unwrap_or(0);
        let old = prev_ranges.get(p).cloned().unwrap_or(json!({}));
        let old_to = row_val_i64_field(old.get("to"), 0);
        let old_from = row_val_i64_field(old.get("from"), 1).max(1);
        let old_db = row_val_i64_field(old.get("db_max"), 0);
        let pad_locked = old.get("padLocked").map(py_truthy).unwrap_or(false);

        let to: i64;
        let source: String;
        if db_max > 0 {
            let est = estimate_to(db_max);
            let outlier_trim = incremental
                && old_to > 0
                && db_max < old_db
                && est < old_to
                && (old_db - db_max) >= SERIAL_GAP_ABS;
            to = if incremental && !outlier_trim {
                est.max(old_to)
            } else {
                est
            };
            source = if outlier_trim {
                format!("db_max={db_max} → to={to} (outlier trim)")
            } else {
                format!("db_max={db_max} → to={to}")
            };
        } else if old_to > 0 {
            let src_raw = py_str_or_empty(old.get("source"));
            let src_t = src_raw.trim();
            source = if src_t.is_empty() {
                format!("keep to={old_to}")
            } else {
                src_t.to_string()
            };
            let mut frm = 1;
            let mut to_m = old_to;
            if old_from > 1 {
                frm = old_from;
                if to_m < frm {
                    to_m = frm;
                }
            }
            let pad = if pad_locked {
                row_val_i64_field(old.get("pad"), 3).clamp(1, 8)
            } else {
                choose_pad(p, to_m)
            };
            let mut entry = json!({"from": frm, "to": to_m, "pad": pad, "source": source});
            if pad_locked {
                entry["padLocked"] = Value::Bool(true);
            }
            ranges.insert(p.clone(), entry);
            continue;
        } else {
            to = 99;
            source = "default 1..99（库内无命中）".to_string();
        }

        let mut frm = 1;
        let mut to_mut = to;
        if db_max <= 0 && old_from > 1 {
            frm = old_from;
            if to_mut < frm {
                to_mut = frm;
            }
        }
        let pad = if pad_locked {
            row_val_i64_field(old.get("pad"), 3).clamp(1, 8)
        } else {
            choose_pad(p, to_mut)
        };
        let mut entry = json!({
            "from": frm,
            "to": to_mut,
            "pad": pad,
            "source": source,
        });
        if pad_locked {
            entry["padLocked"] = Value::Bool(true);
        }
        if db_max > 0 {
            entry["db_max"] = Value::from(db_max);
        }
        ranges.insert(p.clone(), entry);
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let now_s = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    json!({
        "version": "dbmax-daily-v2",
        "updated": today,
        "updated_at": now_s,
        "principle": "to 由库内流水主簇稳健上限 + 余量估算；大空洞后的离群高号不计；每日增量上调，离群修正可下调",
        "format": "CODE = PREFIX + '-' + zeroPad(n, pad)",
        "ranges": ranges,
        "skip": skip,
    })
}

pub async fn refresh_from_db(state: &CoreState, incremental: bool) -> Value {
    let (skip_set, noise_set) = skip_and_noise(state);
    let prefixes = load_maker_prefixes(state);
    let known: HashSet<String> = prefixes
        .iter()
        .filter(|p| !skip_set.contains(*p) && !skip_set.contains(&p.replace('-', "")))
        .cloned()
        .collect();

    let mut maxima: HashMap<String, i64> = HashMap::new();
    if let Ok(Some(pool)) = state.pg.pool(&state.settings, "resource_db").await {
        // 只取最近更新的 5000 个帖子做增量刷新：避免 20 万行全库扫描与无排序取样，
        // 未命中前缀在 merge 阶段保留旧范围。
        let sql = r#"WITH picked AS MATERIALIZED (
  SELECT forum_id, tid, COALESCE(title, '') AS title
  FROM article
  WHERE rejected = false
  ORDER BY COALESCE(update_time, create_time) DESC NULLS LAST, tid DESC
  LIMIT $1
)
SELECT COALESCE(al.filename, '') AS filename, a.title
FROM picked a
JOIN article_links al ON al.forum_id = a.forum_id AND al.tid = a.tid
WHERE COALESCE(al.link, '') <> ''"#;
        if let Ok(rows) = crate::pgutil::pg_query_rows(
            &pool,
            sql,
            &[PgParam::Int(PREFIX_REFRESH_RECENT_POSTS)],
            Some(20_000),
            false,
        )
        .await
        {
            let mut serials: HashMap<String, HashSet<i64>> = HashMap::new();
            for r in &rows {
                let text =
                    format!("{}\n{}", row_str(r, "filename"), row_str(r, "title")).to_uppercase();
                for cap in CODE_RE.captures_iter(&text) {
                    let p = cap[1].to_uppercase().replace('_', "-");
                    if !known.contains(&p) || noise_set.contains(&p) || skip_set.contains(&p) {
                        continue;
                    }
                    let m_end = cap.get(0).map(|m| m.end()).unwrap_or(0);
                    let rest_text = &text[m_end..];
                    if rest_text
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_digit())
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    let after: String = rest_text.chars().take(12).collect();
                    let Some(clamped) = rexhub_text::av::clamp_std_code_digits(&p, &cap[2], &after)
                    else {
                        continue;
                    };
                    let Ok(n) = clamped.parse::<i64>() else {
                        continue;
                    };
                    if n > 0 && n <= 999_999 {
                        serials.entry(p).or_default().insert(n);
                    }
                }
            }
            for (p, nums) in serials {
                let vec: Vec<i64> = nums.into_iter().collect();
                let rob = robust_serial_max(&vec);
                if rob > 0 {
                    maxima.insert(p, rob);
                }
            }
        }
    }

    let prev = ensure_loaded(state);
    let prev_ranges = prev.get("ranges").cloned().unwrap_or(json!({}));
    let doc = merge_ranges_doc(&prev_ranges, &maxima, &prefixes, &skip_set, incremental);
    let cp = cache_path(state);
    if let Some(parent) = cp.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = state.json.write_value(&cp, &doc);
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robust_max_ignores_outlier() {
        let mut v: Vec<i64> = (270..=286).collect();
        v.push(726);
        assert_eq!(robust_serial_max(&v), 286);
        assert_eq!(estimate_to(286), 300);
    }

    #[test]
    fn merge_ranges_incremental() {
        let mut maxima = HashMap::new();
        maxima.insert("SONE".to_string(), 1200i64);
        let prefixes = vec!["SONE".to_string(), "ABP".to_string()];
        let skip = HashSet::new();
        let doc = merge_ranges_doc(
            &json!({"SONE": {"to": 5000, "from": 1, "pad": 3}}),
            &maxima,
            &prefixes,
            &skip,
            true,
        );
        assert_eq!(doc["ranges"]["SONE"]["to"], 5000);
        assert_eq!(doc["ranges"]["ABP"]["to"], 99);
    }
}
