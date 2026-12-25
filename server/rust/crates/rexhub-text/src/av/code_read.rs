//! Prefix digit-reading profiles (`app/prefix/code_read.py` pure logic + seed `to` ranges).

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use super::prefixes::resolve_maker_shape;
use crate::pyutil::{py_int, py_trim, py_truthy};

const CODE_READ_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/prefixes/code-read.json"
));
const CODE_RANGES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/prefixes/code-ranges.json"
));
const SHAPES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/prefixes/code-shapes.json"
));

#[derive(Debug, Clone)]
pub struct CodeReadProfile {
    pub id: String,
    pub pad: i64,
    pub cid_width: i64,
    pub leading_zero: String,
    pub max_serial: Option<i64>,
    pub measure_glue: bool,
}

struct ReadTables {
    presets: HashMap<String, Value>,
    valid_ids: HashSet<String>,
    std3_open: HashSet<String>,
    amateur4: HashSet<String>,
    shape_to_preset: HashMap<String, String>,
    range_to: HashMap<String, i64>,
    skip: HashSet<String>,
}

static TABLES: LazyLock<ReadTables> = LazyLock::new(|| {
    let doc: Value = serde_json::from_str(CODE_READ_JSON).expect("valid code-read.json");
    let presets: HashMap<String, Value> = doc
        .get("presets")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let valid_ids = presets.keys().cloned().collect();
    let group_set = |name: &str| -> HashSet<String> {
        doc.get("groups")
            .and_then(|g| g.get(name))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let shape_to_preset = doc
        .get("shapeToPreset")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let ranges_v: Value = serde_json::from_str(CODE_RANGES_JSON).unwrap_or(Value::Null);
    let mut range_to = HashMap::new();
    if let Some(obj) = ranges_v.get("ranges").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(to) = v.get("to").and_then(Value::as_i64) {
                range_to.insert(k.clone(), to);
            }
        }
    }
    let shapes_v: Value = serde_json::from_str(SHAPES_JSON).unwrap_or(Value::Null);
    let mut skip: HashSet<String> = ranges_v
        .get("skip")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    for p in shapes_v
        .get("skipPrefixes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        skip.insert(p.to_string());
    }

    ReadTables {
        presets,
        valid_ids,
        std3_open: group_set("std3_open"),
        amateur4: group_set("amateur4"),
        shape_to_preset,
        range_to,
        skip,
    }
});

fn cr_prefix_key(prefix: &str) -> String {
    py_trim(prefix)
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .collect()
}

fn letter_core(key: &str) -> String {
    let bytes = key.as_bytes();
    let mut digit_end = 0usize;
    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if (2..=3).contains(&digit_end)
        && digit_end < bytes.len()
        && key.len() - digit_end >= 2
        && key.len() - digit_end <= 14
        && bytes[digit_end..].iter().all(|b| b.is_ascii_uppercase())
    {
        return key[digit_end..].to_string();
    }
    key.to_string()
}

pub fn infer_code_read(prefix: &str, entry: Option<&Value>) -> String {
    let ent_pad_fallback = entry
        .and_then(|e| e.get("prefix"))
        .filter(|v| py_truthy(v))
        .map(|v| v.to_string())
        .unwrap_or_default();
    let pref_source = if !py_trim(prefix).is_empty() {
        prefix
    } else {
        ent_pad_fallback.as_str()
    };
    let key = cr_prefix_key(pref_source);
    let core = letter_core(&key);
    let shape = resolve_maker_shape(if !key.is_empty() {
        key.as_str()
    } else {
        pref_source
    });
    if let Some(mapped) = TABLES.shape_to_preset.get(shape) {
        return mapped.clone();
    }
    if TABLES.std3_open.contains(&key) || TABLES.std3_open.contains(&core) {
        return "std3_open".to_string();
    }
    if TABLES.amateur4.contains(&key) || TABLES.amateur4.contains(&core) {
        return "amateur4".to_string();
    }
    let pad = entry
        .and_then(|e| e.get("pad"))
        .filter(|v| py_truthy(v))
        .and_then(py_int)
        .unwrap_or(3);
    if pad >= 4 {
        "std4".to_string()
    } else {
        "std3_dmm".to_string()
    }
}

pub fn resolve_code_read(prefix: &str) -> CodeReadProfile {
    resolve_code_read_with_entry(prefix, None)
}

pub fn resolve_code_read_with_entry(prefix: &str, entry: Option<&Value>) -> CodeReadProfile {
    let mut raw_id = entry
        .and_then(|e| e.get("code_read"))
        .filter(|v| py_truthy(v))
        .map(|v| py_trim(&v.to_string()).to_string())
        .unwrap_or_default();
    if !TABLES.valid_ids.contains(&raw_id) {
        raw_id = infer_code_read(prefix, entry);
    }
    let base = TABLES
        .presets
        .get(&raw_id)
        .or_else(|| TABLES.presets.get("std3_dmm"));
    let field_i64 = |name: &str, def: i64| -> i64 {
        base.and_then(|b| b.get(name))
            .filter(|v| py_truthy(v))
            .and_then(py_int)
            .unwrap_or(def)
    };
    let mut pad = field_i64("pad", 3);
    let mut cid_width = field_i64("cid_width", 0);
    let mut max_serial = base.and_then(|b| b.get("max_serial")).and_then(py_int);

    if let Some(ent) = entry {
        if let Some(v) = ent.get("code_read_max").filter(|v| py_truthy(v))
            && let Some(n) = py_int(v)
        {
            max_serial = Some(n);
        }
        if let Some(v) = ent.get("code_read_cid").filter(|v| py_truthy(v))
            && let Some(n) = py_int(v)
        {
            cid_width = n.clamp(0, 8);
        }
        if let Some(v) = ent.get("pad") {
            let p = py_int(v).unwrap_or(0);
            if p > 0 {
                pad = p.clamp(1, 8);
            }
        }
    }

    CodeReadProfile {
        id: raw_id,
        pad,
        cid_width,
        leading_zero: base
            .and_then(|b| b.get("leading_zero").and_then(Value::as_str))
            .unwrap_or("int")
            .to_string(),
        max_serial,
        measure_glue: base
            .and_then(|b| b.get("measure_glue"))
            .map(py_truthy)
            .unwrap_or(false),
    }
}

/// Seed `to` range for `norm_prefix` key (returns None if skipped or no entry).
pub(crate) fn seed_range_to(prefix: &str) -> Option<i64> {
    let key = py_trim(prefix).to_uppercase().replace('_', "-");
    if key.is_empty() || TABLES.skip.contains(&key) {
        return None;
    }
    Some(TABLES.range_to.get(&key).copied().unwrap_or(99))
}
