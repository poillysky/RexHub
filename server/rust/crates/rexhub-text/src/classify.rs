//! Two-stage maker-kind classification (`app/p115/classify.py`).
//!
//! Uses Aho-Corasick overlapping candidates ordered by `(start asc, end desc)` plus
//! explicit UTF-8 boundary predicates to reproduce Python `re.I` `finditer` semantics
//! without backtracking over an 8,000-branch regex.

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::av::prefixes::prefix_canonical_map;
use crate::pyutil::{
    find_bounded, is_nd_digit, is_py_ws, is_rei_upper_alnum, next_char, prefix_dash_key, prev_char,
    py_trim, py_unquote,
};
use crate::region::{resolve_forum_region, resolve_fs_region};
use caseless::default_case_fold_str;

const JAPAN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/makers/av-makers.japan.json"
));
const CHINA_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/makers/av-makers.china.json"
));
const WESTERN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../maps/makers/av-makers.western.json"
));

const KIND_TO_REGION: [(&str, &str); 6] = [
    ("有码", "japan_censored"),
    ("无码", "japan_uncensored"),
    ("素人", "japan_amateur"),
    ("FC2", "fc2"),
    ("国产", "china"),
    ("欧美", "western"),
];

const REGION_GROUP: [(&str, &str); 6] = [
    ("japan_censored", "japan"),
    ("japan_uncensored", "japan"),
    ("japan_amateur", "japan"),
    ("fc2", "japan"),
    ("china", "china"),
    ("western", "western"),
];

const COARSE_TO_GROUP: [(&str, &str); 3] = [
    ("japan", "japan"),
    ("china", "china"),
    ("western", "western"),
];

const JAPAN_TYPE_PRIORITY: [&str; 4] =
    ["fc2", "japan_amateur", "japan_uncensored", "japan_censored"];

fn kind_to_region(kind: &str) -> Option<&'static str> {
    KIND_TO_REGION
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, r)| *r)
}

fn region_group(region: &str) -> Option<&'static str> {
    REGION_GROUP
        .iter()
        .find(|(r, _)| *r == region)
        .map(|(_, g)| *g)
}

fn coarse_to_group(coarse: &str) -> Option<&'static str> {
    COARSE_TO_GROUP
        .iter()
        .find(|(c, _)| *c == coarse)
        .map(|(_, g)| *g)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MakerKindOption {
    pub id: String,
    pub category: String,
    #[serde(rename = "type")]
    pub kind_type: String,
    pub label: String,
}

/// 六区清单（分类 / 类型），顺序取 `regions.json` (`maker_kind_options`).
pub fn maker_kind_options() -> Vec<MakerKindOption> {
    static OPTS: LazyLock<Vec<MakerKindOption>> = LazyLock::new(|| {
        let doc: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../maps/regions/regions.json"
        )))
        .expect("regions.json");
        let order = doc
            .get("order")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let regions = doc.get("regions");
        let mut out = Vec::new();
        for rv in order {
            let Some(rid) = rv.as_str() else { continue };
            let Some(meta) = regions.and_then(|r| r.get(rid)).and_then(|m| m.as_object()) else {
                continue;
            };
            let nav_path = meta.get("navPath").and_then(|v| v.as_str()).unwrap_or("");
            let nav: Vec<&str> = nav_path.split('/').filter(|p| !p.is_empty()).collect();
            let (category, kind) = if nav.len() >= 3 {
                (nav[1].to_string(), nav[2].to_string())
            } else {
                (String::new(), String::new())
            };
            let label = meta
                .get("label")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(rid)
                .to_string();
            out.push(MakerKindOption {
                id: rid.to_string(),
                category: if category.is_empty() {
                    label.clone()
                } else {
                    category.clone()
                },
                kind_type: kind.clone(),
                label: if !category.is_empty() && !kind.is_empty() {
                    format!("{category} · {kind}")
                } else {
                    label
                },
            });
        }
        out
    });
    OPTS.clone()
}

fn hint_region(hint: Option<&str>) -> Option<String> {
    let h = py_trim(hint.unwrap_or(""));
    if h.is_empty() {
        return None;
    }
    if let Some(r) = kind_to_region(h) {
        return Some(r.to_string());
    }
    let rid = resolve_fs_region(Some(h))?;
    if maker_kind_options().iter().any(|o| o.id == rid) {
        Some(rid)
    } else {
        None
    }
}

struct MakerIndex {
    prefix_regions: HashMap<String, HashSet<String>>,
    std_ac: AhoCorasick,
    western_ac: AhoCorasick,
    ascii_map: HashMap<String, String>,
    ascii_ac: AhoCorasick,
    cjk_names: Vec<(String, String)>,
}

static INDEX: LazyLock<MakerIndex> = LazyLock::new(|| {
    let mut prefix_regions: HashMap<String, HashSet<String>> = HashMap::new();
    let mut western_prefixes: HashSet<String> = HashSet::new();
    let mut maker_names: Vec<(String, String, bool)> = Vec::new();

    for (region_file, raw_json) in [
        ("japan", JAPAN_JSON),
        ("china", CHINA_JSON),
        ("western", WESTERN_JSON),
    ] {
        let Ok(serde_json::Value::Array(items)) =
            serde_json::from_str::<serde_json::Value>(raw_json)
        else {
            continue;
        };
        for item in items {
            let Some(kind) = item.get("kind").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(region) = kind_to_region(py_trim(kind)) else {
                continue;
            };
            let maker = py_trim(item.get("maker").and_then(|v| v.as_str()).unwrap_or(""));
            let is_ascii = maker.is_ascii();
            let mlen = maker.chars().count();
            if (is_ascii && mlen >= 4) || (!is_ascii && mlen >= 2) {
                maker_names.push((default_case_fold_str(maker), region.to_string(), is_ascii));
            }
            if let Some(prefixes) = item.get("prefixes").and_then(|v| v.as_array()) {
                for p in prefixes.iter().filter_map(|v| v.as_str()) {
                    let p = py_trim(p);
                    if p.is_empty() {
                        continue;
                    }
                    let key = prefix_dash_key(p);
                    prefix_regions
                        .entry(key.clone())
                        .or_default()
                        .insert(region.to_string());
                    if region_file == "western" {
                        western_prefixes.insert(key);
                    }
                }
            }
        }
    }

    // Merge canonical aliases into prefix regions.
    for (alias, canonical) in prefix_canonical_map() {
        if let Some(regs) = prefix_regions.get(canonical).cloned() {
            prefix_regions
                .entry(alias.clone())
                .or_default()
                .extend(regs);
            if western_prefixes.contains(canonical) {
                western_prefixes.insert(alias.clone());
            }
        }
    }

    let mut std_keys: Vec<String> = prefix_regions
        .keys()
        .filter(|k| !western_prefixes.contains(*k))
        .cloned()
        .collect();
    std_keys.sort_by_key(|a| std::cmp::Reverse(a.len()));
    let mut western_keys: Vec<String> = western_prefixes.iter().cloned().collect();
    western_keys.sort_by_key(|a| std::cmp::Reverse(a.len()));

    let std_ac = AhoCorasickBuilder::new()
        .match_kind(MatchKind::Standard)
        .ascii_case_insensitive(true)
        .build(&std_keys)
        .expect("build std prefix AC");
    let western_ac = AhoCorasickBuilder::new()
        .match_kind(MatchKind::Standard)
        .ascii_case_insensitive(true)
        .build(&western_keys)
        .expect("build western prefix AC");

    // Stable length-desc sort (matches Python sort on tuple[0] length).
    maker_names.sort_by_key(|a| std::cmp::Reverse(a.0.chars().count()));
    let mut ascii_map = HashMap::new();
    let mut ascii_keys = Vec::new();
    let mut seen_ascii = HashSet::new();
    let mut cjk_names = Vec::new();
    for (name, reg, is_ascii) in &maker_names {
        if *is_ascii {
            ascii_map.insert(name.clone(), reg.clone());
            if seen_ascii.insert(name.clone()) {
                ascii_keys.push(name.clone());
            }
        } else {
            cjk_names.push((name.clone(), reg.clone()));
        }
    }
    let ascii_ac = AhoCorasickBuilder::new()
        .match_kind(MatchKind::Standard)
        .ascii_case_insensitive(true)
        .build(&ascii_keys)
        .expect("build ascii maker AC");

    MakerIndex {
        prefix_regions,
        std_ac,
        western_ac,
        ascii_map,
        ascii_ac,
        cjk_names,
    }
});

/// Python `re.I` `(?<![A-Z0-9])` satisfied for char before byte position `s`.
fn left_not_alnum(text: &str, s: usize) -> bool {
    prev_char(text, s).is_none_or(|c| !is_rei_upper_alnum(c))
}

fn right_not_alnum(text: &str, e: usize) -> bool {
    next_char(text, e).is_none_or(|c| !is_rei_upper_alnum(c))
}

/// Python `re.I` lookahead `(?=[-_\s.]?\d)` with Unicode `\s` and Nd `\d`.
fn std_right_lookahead(text: &str, e: usize) -> bool {
    let rest = &text[e..];
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first == '-' || first == '_' || first == '.' || is_py_ws(first) {
        chars.next().is_some_and(is_nd_digit)
    } else {
        is_nd_digit(first)
    }
}

fn matched_prefix_keys(blob: &str, index: &MakerIndex) -> HashSet<String> {
    let mut out = HashSet::new();
    for (ac, is_std) in [(&index.std_ac, true), (&index.western_ac, false)] {
        let mut cands: Vec<(usize, usize)> = ac
            .find_overlapping_iter(blob)
            .map(|m| (m.start(), m.end()))
            .collect();
        cands.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        let mut cursor = 0usize;
        for (s, e) in cands {
            if s < cursor || !left_not_alnum(blob, s) {
                continue;
            }
            let ok = if is_std {
                std_right_lookahead(blob, e)
            } else {
                right_not_alnum(blob, e)
            };
            if ok {
                let key = prefix_dash_key(&blob[s..e]);
                if !key.is_empty() {
                    out.insert(key);
                }
                cursor = e;
            }
        }
    }
    out
}

fn matched_maker_regions(blob: &str, index: &MakerIndex, out: &mut HashSet<String>) {
    if blob.is_empty() {
        return;
    }
    let folded = default_case_fold_str(blob);
    let mut cands: Vec<(usize, usize)> = index
        .ascii_ac
        .find_overlapping_iter(&folded)
        .map(|m| (m.start(), m.end()))
        .collect();
    cands.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut cursor = 0usize;
    for (s, e) in cands {
        if s < cursor {
            continue;
        }
        if left_not_alnum(&folded, s) && right_not_alnum(&folded, e) {
            if let Some(reg) = index.ascii_map.get(&folded[s..e]) {
                out.insert(reg.clone());
            }
            cursor = e;
        }
    }
    for (name, region) in &index.cjk_names {
        if folded.contains(name.as_str()) {
            out.insert(region.clone());
        }
    }
}

static FC2_PPV_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)FC2[-_\s\x1c-\x1f]?PPV").unwrap());
static FC2_BARE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)FC2").unwrap());

fn has_fc2_signal(blob: &str) -> bool {
    if FC2_PPV_RE.is_match(blob) {
        return true;
    }
    find_bounded(
        &FC2_BARE_RE,
        blob,
        0,
        |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
    )
    .is_some()
}

fn filename_from_url(url: &str) -> String {
    let u = py_trim(url);
    if u.is_empty() {
        return String::new();
    }
    let low = u.to_lowercase();
    if low.starts_with("ed2k://") {
        let parts: Vec<&str> = u.split('|').collect();
        if parts.len() >= 3 {
            return py_unquote(parts[2]);
        }
        return String::new();
    }
    if low.starts_with("magnet:") {
        let query = u.split_once('?').map(|(_, r)| r).unwrap_or("");
        let query = query.split('#').next().unwrap_or("");
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            // parse_qs(keep_blank_values=False) drops blank values and decodes '+' and '%XX'.
            if k == "dn" && !v.is_empty() {
                return py_unquote(&v);
            }
        }
        return String::new();
    }
    String::new()
}

/// Classify into one of the six region ids (`japan_censored`, `japan_uncensored`,
/// `japan_amateur`, `fc2`, `china`, `western`); `None` when undetermined.
///
/// `board_fid` uses an empty forum `regionByKey` map (pass overrides via
/// [`classify_maker_kind_with_board_map`] when forum settings are available).
pub fn classify_maker_kind(
    text: &str,
    urls: &[String],
    kind_hint: Option<&str>,
    region_hint: Option<&str>,
    board_fid: Option<&str>,
) -> Option<String> {
    classify_maker_kind_with_board_map(text, urls, kind_hint, region_hint, board_fid, None)
}

/// Same as [`classify_maker_kind`], injecting settings `forum.sehuatang.regionByKey`
/// overrides for `board_fid` disambiguation.
pub fn classify_maker_kind_with_board_map(
    text: &str,
    urls: &[String],
    kind_hint: Option<&str>,
    region_hint: Option<&str>,
    board_fid: Option<&str>,
    board_region_by_key: Option<&HashMap<String, String>>,
) -> Option<String> {
    for hint in [kind_hint, region_hint] {
        if let Some(rid) = hint_region(hint) {
            return Some(rid);
        }
    }

    let mut parts: Vec<String> = vec![text.to_string(), kind_hint.unwrap_or("").to_string()];
    for u in urls {
        parts.push(filename_from_url(u));
    }
    let joined = parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let blob = py_trim(&joined).to_string();

    let index = &*INDEX;
    let mut prefix_candidates: HashSet<String> = HashSet::new();
    let mut maker_candidates: HashSet<String> = HashSet::new();
    if !blob.is_empty() {
        if has_fc2_signal(&blob) {
            prefix_candidates.insert("fc2".to_string());
        }
        for key in matched_prefix_keys(&blob, index) {
            if let Some(regs) = index.prefix_regions.get(&key) {
                for r in regs {
                    prefix_candidates.insert(r.clone());
                }
            }
        }
        matched_maker_regions(&blob, index, &mut maker_candidates);
    }

    let coarse = board_fid
        .filter(|bf| !py_trim(bf).is_empty())
        .map(|bf| {
            let tag = resolve_forum_region(Some(bf), board_region_by_key);
            py_trim(&tag).to_lowercase()
        })
        .filter(|t| !t.is_empty());
    let board_group = coarse.as_deref().and_then(coarse_to_group);

    let prefix_groups: HashSet<&str> = prefix_candidates
        .iter()
        .filter_map(|r| region_group(r))
        .collect();
    let maker_groups: HashSet<&str> = maker_candidates
        .iter()
        .filter_map(|r| region_group(r))
        .collect();
    let candidate_groups: HashSet<&str> = prefix_groups
        .iter()
        .chain(maker_groups.iter())
        .copied()
        .collect();

    let resolved_group: &str = if maker_groups.len() == 1 {
        maker_groups.iter().next().unwrap()
    } else if candidate_groups.len() == 1 {
        candidate_groups.iter().next().unwrap()
    } else if candidate_groups.len() > 1 {
        board_group.filter(|bg| candidate_groups.contains(bg))?
    } else {
        let bg = board_group?;
        if bg == "japan" {
            return None;
        }
        return Some(bg.to_string());
    };

    let all_candidates: HashSet<&str> = prefix_candidates
        .iter()
        .chain(maker_candidates.iter())
        .map(String::as_str)
        .collect();
    let in_region: Vec<&str> = all_candidates
        .iter()
        .filter(|r| region_group(r) == Some(resolved_group))
        .copied()
        .collect();

    if in_region.is_empty() {
        return if resolved_group == "china" || resolved_group == "western" {
            Some(resolved_group.to_string())
        } else {
            None
        };
    }
    if resolved_group == "china" || resolved_group == "western" {
        return Some(resolved_group.to_string());
    }
    for rid in JAPAN_TYPE_PRIORITY {
        if in_region.contains(&rid) {
            return Some(rid.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_six_regions() {
        let opts = maker_kind_options();
        assert_eq!(opts.len(), 6);
        assert_eq!(opts[0].id, "japan_censored");
        assert_eq!(opts[0].label, "日本 · 有码");
        assert_eq!(opts[0].kind_type, "有码");
    }

    #[test]
    fn basic_classification() {
        assert_eq!(
            classify_maker_kind("SSIS-001 高清中文字幕", &[], None, None, None).as_deref(),
            Some("japan_censored")
        );
        assert_eq!(
            classify_maker_kind("FC2-PPV-1234567", &[], None, None, None).as_deref(),
            Some("fc2")
        );
        assert_eq!(
            classify_maker_kind("HEYZO-3291 IPX-123", &[], None, None, None).as_deref(),
            Some("japan_uncensored")
        );
        assert_eq!(
            classify_maker_kind("SIRO-4412 SSIS-001", &[], None, None, None).as_deref(),
            Some("japan_amateur")
        );
        assert_eq!(
            classify_maker_kind("AFC2B 粘连不算", &[], None, None, None),
            None
        );
        assert_eq!(
            classify_maker_kind("小月１２３", &[], None, None, None),
            None
        );
        // Unicode boundary cases: fullwidth digit after prefix should match lookahead.
        assert_eq!(
            classify_maker_kind("SSIS-１２３ 测试", &[], None, None, None).as_deref(),
            Some("japan_censored")
        );
        // Preceding ſ is excluded by Python re.I [A-Z0-9] lookbehind.
        assert_eq!(
            classify_maker_kind("ſSSIS-001", &[], None, None, None),
            None
        );
    }
}
