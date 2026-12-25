//! Pure region metadata and forum board region tag rules.
//!
//! Ports `app/core/region_meta.py` and the pure functions from
//! `app/search/forum_region_tags.py` (in-memory `regionByKey` overrides passed by caller).

use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use crate::pyutil::py_trim;

const REGIONS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/regions/regions.json"
));

struct RegionDoc {
    aliases: Vec<(String, String)>,
    order: Vec<String>,
    meta: Vec<(String, String)>, // (rid, label)
    meta_ids: HashMap<String, ()>,
}

static DOC: LazyLock<RegionDoc> = LazyLock::new(|| {
    let v: Value = serde_json::from_str(REGIONS_JSON).expect("valid regions.json");
    let mut aliases = Vec::new();
    if let Some(obj) = v.get("aliases").and_then(Value::as_object) {
        for (k, val) in obj {
            let ks = py_trim(k).to_lowercase();
            let vs = py_trim(val.as_str().unwrap_or_default());
            if !ks.is_empty() && !vs.is_empty() {
                aliases.push((ks, vs.to_string()));
            }
        }
    }
    let order: Vec<String> = v
        .get("order")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut meta = Vec::new();
    let mut meta_ids = HashMap::new();
    if let Some(obj) = v.get("regions").and_then(Value::as_object) {
        for (rid, m) in obj {
            meta_ids.insert(rid.clone(), ());
            let label = m
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or(rid)
                .to_string();
            meta.push((rid.clone(), label));
        }
    }
    RegionDoc {
        aliases,
        order,
        meta,
        meta_ids,
    }
});

/// Six canonical region ids in `regions.json` order.
pub fn region_order() -> &'static [String] {
    &DOC.order
}

/// Metadata label lookup for a canonical six-region id.
pub fn region_label(rid: &str) -> Option<&'static str> {
    DOC.meta
        .iter()
        .find(|(id, _)| id == rid)
        .map(|(_, label)| label.as_str())
}

/// Port of `app.core.region_meta.resolve_fs_region` (写真 merged into 日本有码).
pub fn resolve_fs_region(region: Option<&str>) -> Option<String> {
    let raw = py_trim(region.unwrap_or(""));
    if raw.is_empty() {
        return None;
    }
    let mut key = raw.to_lowercase();
    if let Some((_, mapped)) = DOC.aliases.iter().find(|(k, _)| *k == key) {
        if DOC.meta_ids.contains_key(mapped) {
            return Some(mapped.clone());
        }
        key = mapped.to_lowercase();
    }
    const LEGACY: [(&str, &str); 4] = [
        ("japan_gravure", "japan_censored"),
        ("gravure", "japan_censored"),
        ("写真", "japan_censored"),
        ("日本写真", "japan_censored"),
    ];
    if let Some((_, target)) = LEGACY.iter().find(|(k, _)| *k == raw) {
        return Some((*target).to_string());
    }
    if let Some((_, target)) = LEGACY.iter().find(|(k, _)| *k == key.as_str()) {
        return Some((*target).to_string());
    }
    if key == "amateur" || key == "素人" {
        return Some("japan_amateur".to_string());
    }
    if key == "fc2ppv" {
        return Some("fc2".to_string());
    }
    if DOC.meta_ids.contains_key(&key) {
        return Some(key);
    }
    for (rid, label) in &DOC.meta {
        if raw == label || key == label.to_lowercase() {
            return Some(rid.clone());
        }
    }
    None
}

/// Whether a resolved region indexes forum actor names (`japan_censored` only).
pub fn indexes_forum_actors(region: Option<&str>) -> bool {
    resolve_fs_region(region).as_deref() == Some("japan_censored")
}

const FORUM_REGION_IDS: [&str; 5] = ["japan", "china", "western", "mixed", "other"];

/// Search region -> coarse forum region (`japan`/`china`/`western` or `None`).
pub fn coarse_forum_region(search_region: Option<&str>) -> Option<&'static str> {
    let key = py_trim(search_region.unwrap_or("")).to_lowercase();
    match key.as_str() {
        "japan" | "japan_censored" | "japan_uncensored" | "japan_amateur" | "fc2" => Some("japan"),
        "china" => Some("china"),
        "western" => Some("western"),
        _ => None,
    }
}

/// Python `_norm_key`: `fid` -> `fid:`, `fid:sub:extra` -> `fid:sub`.
pub fn norm_board_key(board_fid: Option<&str>) -> String {
    let s = py_trim(board_fid.unwrap_or(""));
    if s.is_empty() {
        return String::new();
    }
    if let Some((root, rest)) = s.split_once(':') {
        let root = py_trim(root);
        let typ = py_trim(rest.split(':').next().unwrap_or(""));
        if typ.is_empty() {
            format!("{root}:")
        } else {
            format!("{root}:{typ}")
        }
    } else {
        format!("{s}:")
    }
}

fn lookup_normalized(map: &HashMap<String, String>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| {
        let r = py_trim(v).to_lowercase();
        if FORUM_REGION_IDS.contains(&r.as_str()) {
            Some(r)
        } else {
            None
        }
    })
}

/// Port of `resolve_forum_region(board_fid)` with injected `regionByKey` map.
/// Keys in `region_by_key` may be raw (`"1001"` or `"1001:7"`); values restricted to
/// `japan|china|western|mixed|other`. Defaults to `"other"` when absent/unconfigured.
pub fn resolve_forum_region(
    board_fid: Option<&str>,
    region_by_key: Option<&HashMap<String, String>>,
) -> String {
    let key = norm_board_key(board_fid);
    if key.is_empty() {
        return "other".to_string();
    }
    if let Some(map) = region_by_key {
        let norm_map: HashMap<String, String> = map
            .iter()
            .map(|(k, v)| (norm_board_key(Some(k)), v.clone()))
            .collect();
        if let Some(r) = lookup_normalized(&norm_map, &key) {
            return r;
        }
        let root = key.split(':').next().unwrap_or("");
        let parent = format!("{root}:");
        if parent != key
            && let Some(r) = lookup_normalized(&norm_map, &parent)
        {
            return r;
        }
    }
    "other".to_string()
}

/// Resolve with raw `regionByKey` JSON object from settings (`regionByKey` or `region_by_key`).
pub fn resolve_forum_region_from_value(
    board_fid: Option<&str>,
    settings_value: Option<&Value>,
) -> String {
    let obj = settings_value
        .and_then(|v| v.get("regionByKey").or_else(|| v.get("region_by_key")))
        .and_then(Value::as_object);
    let map: HashMap<String, String> = obj
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();
    resolve_forum_region(board_fid, Some(&map))
}

/// Port of `forum_region_allows_search`.
pub fn forum_region_allows_search(
    board_fid: Option<&str>,
    search_region: Option<&str>,
    region_by_key: Option<&HashMap<String, String>>,
) -> bool {
    let Some(coarse) = coarse_forum_region(search_region) else {
        return true;
    };
    let tag = resolve_forum_region(board_fid, region_by_key);
    if tag == "other" {
        return false;
    }
    if tag == "mixed" {
        return true;
    }
    tag == coarse
}

/// Normalized keys of configured overrides, sorted.
pub fn known_forum_leaf_keys(region_by_key: Option<&HashMap<String, String>>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(map) = region_by_key {
        for (k, v) in map {
            let key = norm_board_key(Some(k));
            let region = py_trim(v).to_lowercase();
            if !key.is_empty() && FORUM_REGION_IDS.contains(&region.as_str()) {
                out.insert(key);
            }
        }
    }
    out
}

/// Port of `forum_exclude_specs_for_search` (sorted unique specs).
pub fn forum_exclude_specs_for_search(
    search_region: Option<&str>,
    region_by_key: Option<&HashMap<String, String>>,
) -> Vec<String> {
    let mut out = BTreeSet::new();
    if let Some(coarse) = coarse_forum_region(search_region) {
        for key in known_forum_leaf_keys(region_by_key) {
            let tag = resolve_forum_region(Some(&key), region_by_key);
            if tag == "mixed" || tag == coarse {
                continue;
            }
            out.insert(key.strip_suffix(':').unwrap_or(&key).to_string());
        }
    }
    out.into_iter().collect()
}

/// Port of `forum_allow_specs_for_search` (sorted unique specs).
pub fn forum_allow_specs_for_search(
    search_region: Option<&str>,
    region_by_key: Option<&HashMap<String, String>>,
) -> Vec<String> {
    let mut out = BTreeSet::new();
    let Some(coarse) = coarse_forum_region(search_region) else {
        return Vec::new();
    };
    let keys = known_forum_leaf_keys(region_by_key);
    let typed_roots: BTreeSet<&str> = keys
        .iter()
        .filter(|k| k.contains(':') && !k.ends_with(':'))
        .map(|k| k.split(':').next().unwrap_or(""))
        .collect();
    for key in &keys {
        let tag = resolve_forum_region(Some(key), region_by_key);
        if tag != coarse && tag != "mixed" {
            continue;
        }
        if let Some(root) = key.strip_suffix(':') {
            if !typed_roots.contains(root) && !root.is_empty() {
                out.insert(root.to_string());
            }
        } else {
            out.insert(key.clone());
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_region_aliases_and_labels() {
        assert_eq!(
            resolve_fs_region(Some("写真")).as_deref(),
            Some("japan_censored")
        );
        assert_eq!(
            resolve_fs_region(Some("gravure")).as_deref(),
            Some("japan_censored")
        );
        assert_eq!(
            resolve_fs_region(Some("素人")).as_deref(),
            Some("japan_amateur")
        );
        assert_eq!(resolve_fs_region(Some("fc2ppv")).as_deref(), Some("fc2"));
        assert_eq!(
            resolve_fs_region(Some("日本有码")).as_deref(),
            Some("japan_censored")
        );
        assert_eq!(resolve_fs_region(Some("japan")), None);
        assert_eq!(resolve_fs_region(Some("有码")), None);
        assert_eq!(resolve_fs_region(None), None);
        assert!(indexes_forum_actors(Some("写真")));
        assert!(!indexes_forum_actors(Some("fc2")));
    }

    #[test]
    fn forum_region_resolution_and_rules() {
        let mut map = HashMap::new();
        map.insert("1001".to_string(), "japan".to_string());
        map.insert("1001:7".to_string(), "china".to_string());
        map.insert("1002".to_string(), "china".to_string());
        map.insert("1004".to_string(), "mixed".to_string());
        assert_eq!(resolve_forum_region(Some("1001"), Some(&map)), "japan");
        assert_eq!(resolve_forum_region(Some("1001:7"), Some(&map)), "china");
        assert_eq!(resolve_forum_region(Some("1001:8"), Some(&map)), "japan");
        assert_eq!(resolve_forum_region(Some("9999"), Some(&map)), "other");
        assert_eq!(resolve_forum_region(None, Some(&map)), "other");
        assert!(forum_region_allows_search(
            Some("1001:8"),
            Some("japan_uncensored"),
            Some(&map)
        ));
        assert!(!forum_region_allows_search(
            Some("1001"),
            Some("china"),
            Some(&map)
        ));
        assert!(forum_region_allows_search(
            Some("1004"),
            Some("china"),
            Some(&map)
        ));
        assert_eq!(
            forum_exclude_specs_for_search(Some("china"), Some(&map)),
            vec!["1001".to_string()]
        );
        assert_eq!(
            forum_allow_specs_for_search(Some("japan"), Some(&map)),
            vec!["1004".to_string()]
        );
        let mut root_only = HashMap::new();
        root_only.insert("1001".to_string(), "japan".to_string());
        assert_eq!(
            forum_allow_specs_for_search(Some("japan"), Some(&root_only)),
            vec!["1001".to_string()]
        );
    }
}
