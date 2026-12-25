//! Prefix tables and canonical mappings (port of `app/search/av/prefixes.py`).

use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use crate::pyutil::{is_py_ws, prefix_dash_key, py_trim};

const SHAPES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/prefixes/code-shapes.json"
));
const WESTERN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/makers/av-makers.western.json"
));
const CHINA_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/makers/av-makers.china.json"
));

/// Python `_western_key`: `re.sub(r"[_\-\s]", "", prefix.strip().upper())`.
pub fn western_key(prefix: &str) -> String {
    py_trim(prefix)
        .to_uppercase()
        .chars()
        .filter(|c| *c != '_' && *c != '-' && !is_py_ws(*c))
        .collect()
}

/// Python `_prefix_key`: `re.sub(r"[_\s]+", "-", prefix.strip().upper())`.
pub fn prefix_key(prefix: &str) -> String {
    prefix_dash_key(prefix)
}

struct PrefixTables {
    western: HashSet<String>,
    date6_labels: HashMap<String, String>,
    canonical: HashMap<String, String>,
    shapes: HashMap<String, String>,
    china: HashSet<String>,
}

static TABLES: LazyLock<PrefixTables> = LazyLock::new(|| {
    let doc: Value = serde_json::from_str(SHAPES_JSON).expect("valid code-shapes.json");
    let mut western: HashSet<String> = doc
        .get("westernPrefixes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let date6_labels: HashMap<String, String> = doc
        .get("date6Labels")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let canonical: HashMap<String, String> = doc
        .get("canonical")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut shapes: HashMap<String, String> = doc
        .get("shapes")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();

    // Merge av-makers.western.json prefixes into western set and shapes (config wins).
    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(WESTERN_JSON) {
        for item in items {
            if let Some(prefixes) = item.get("prefixes").and_then(Value::as_array) {
                for p in prefixes.iter().filter_map(Value::as_str) {
                    let wk = western_key(p);
                    if wk.is_empty() {
                        continue;
                    }
                    western.insert(wk.clone());
                    shapes.insert(wk, "western_date".to_string());
                    shapes.insert(prefix_key(p), "western_date".to_string());
                }
            }
        }
    }

    let mut china = HashSet::new();
    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(CHINA_JSON) {
        for item in items {
            if let Some(prefixes) = item.get("prefixes").and_then(Value::as_array) {
                for p in prefixes.iter().filter_map(Value::as_str) {
                    let k = py_trim(p).to_uppercase().replace('_', "-");
                    if !k.is_empty() {
                        china.insert(k);
                    }
                }
            }
        }
    }

    PrefixTables {
        western,
        date6_labels,
        canonical,
        shapes,
        china,
    }
});

pub fn western_studio_prefixes() -> &'static HashSet<String> {
    &TABLES.western
}

pub fn date6_prefix_labels() -> &'static HashMap<String, String> {
    &TABLES.date6_labels
}

pub fn prefix_canonical_map() -> &'static HashMap<String, String> {
    &TABLES.canonical
}

pub fn prefix_shape_map() -> &'static HashMap<String, String> {
    &TABLES.shapes
}

pub(crate) fn china_prefix_set() -> &'static HashSet<String> {
    &TABLES.china
}

/// 别名 → 规范前缀（1PONDO→1PON、GACHINCO→GACHI、TOKYO-HOT→TOKYOHOT）.
pub fn canonical_prefix(prefix: &str) -> String {
    let key = prefix_key(prefix);
    let compact = western_key(prefix);
    if key.is_empty() && compact.is_empty() {
        return String::new();
    }
    if let Some(v) = TABLES.canonical.get(&key) {
        return v.clone();
    }
    if let Some(v) = TABLES.canonical.get(&compact) {
        return v.clone();
    }
    if !key.is_empty() { key } else { compact }
}

pub fn prefixes_equivalent(a: &str, b: &str) -> bool {
    let ca = canonical_prefix(a);
    let cb = canonical_prefix(b);
    !ca.is_empty() && ca == cb
}

/// All spellings belonging to the same canonical prefix group (sorted set).
pub fn prefix_aliases(prefix: &str) -> BTreeSet<String> {
    let can = canonical_prefix(prefix);
    if can.is_empty() {
        return BTreeSet::new();
    }
    let mut out = BTreeSet::new();
    out.insert(can.clone());
    out.insert(prefix_key(prefix));
    out.insert(western_key(prefix));
    for (k, v) in &TABLES.canonical {
        if *v == can {
            out.insert(k.clone());
            out.insert(western_key(k));
        }
    }
    out.remove("");
    out
}

pub fn is_western_studio_prefix(prefix: &str) -> bool {
    TABLES.western.contains(&western_key(prefix))
}

pub fn resolve_maker_shape(prefix: &str) -> &'static str {
    let key = prefix_key(prefix);
    let compact = western_key(prefix);
    if let Some(s) = TABLES.shapes.get(&key) {
        return s;
    }
    if let Some(s) = TABLES.shapes.get(&compact) {
        return s;
    }
    if key == "FC2-PPV" || compact == "FC2PPV" {
        return "fc2ppv";
    }
    if is_western_studio_prefix(prefix) {
        return "western_date";
    }
    "std"
}
