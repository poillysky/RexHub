//! Trailing actor-name stripping with variant folding (`app/search/forum_title/actors.py`).

use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

use crate::pyutil::{BoundedRegexCache, py_char_len, py_trim};

const ACTOR_VARIANT_PAIRS: [(&str, &str); 5] = [
    ("薫", "薰"),
    ("薰", "薫"),
    ("熏", "薰"),
    ("恵", "惠"),
    ("惠", "恵"),
];

// Python file lists 5 pairs; check source order (凪/澪, 咲/笑 also present in source):
const EXTRA_VARIANT_PAIRS: [(&str, &str); 4] =
    [("凪", "澪"), ("澪", "凪"), ("咲", "笑"), ("笑", "咲")];

static TRAILING_CJK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([\u4e00-\u9fff\u3040-\u30ff]{2,8})$").unwrap());
static TRAILING_ACTOR_CACHE: BoundedRegexCache<Regex> = BoundedRegexCache::new(4096);

fn actor_strip_variants(name: &str) -> HashSet<String> {
    let raw = py_trim(name);
    let mut out = HashSet::new();
    if raw.is_empty() {
        return out;
    }
    out.insert(raw.to_string());
    out.insert(raw.nfkc().collect::<String>());
    let pool: Vec<String> = out.iter().cloned().collect();
    for base in pool {
        for (a, b) in ACTOR_VARIANT_PAIRS.iter().chain(EXTRA_VARIANT_PAIRS.iter()) {
            if base.contains(a) {
                out.insert(base.replace(a, b));
            }
            if base.contains(b) {
                out.insert(base.replace(b, a));
            }
        }
    }
    out.into_iter().filter(|x| py_char_len(x) >= 2).collect()
}

fn actor_names_match(a: &str, b: &str) -> bool {
    let aa = py_trim(a);
    let bb = py_trim(b);
    if aa.is_empty() || bb.is_empty() {
        return false;
    }
    if aa == bb {
        return true;
    }
    let va = actor_strip_variants(aa);
    let vb = actor_strip_variants(bb);
    va.iter().any(|x| vb.contains(x))
}

pub fn strip_trailing_actor_name(t: &str, actors: &[String]) -> String {
    let names: Vec<String> = actors
        .iter()
        .map(|a| py_trim(a).to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if t.is_empty() || names.is_empty() {
        return t.to_string();
    }
    let mut all_variants: HashSet<String> = HashSet::new();
    for name in &names {
        all_variants.extend(actor_strip_variants(name));
    }
    let mut ordered: Vec<String> = all_variants.into_iter().collect();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.chars().count()));

    let mut s = t.to_string();
    for _ in 0..4 {
        let mut changed = false;
        for name in &ordered {
            if name.chars().count() < 2 {
                continue;
            }
            let re = TRAILING_ACTOR_CACHE.get_or_build(name, |n| {
                Regex::new(&format!(
                    r"(?:[\s\x{{1c}}-\x{{1f}}　]*[、,，/｜|。．.·・][\s\x{{1c}}-\x{{1f}}　]*)?{}\s*$",
                    regex::escape(n)
                ))
                .unwrap()
            });
            let nxt = py_trim(&re.replace_all(&s, "")).to_string();
            if nxt != s && py_char_len(&nxt) >= 4 {
                s = nxt;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if let Some(caps) = TRAILING_CJK_RE.captures(&s) {
        let tail = &caps[1];
        if names.iter().any(|n| actor_names_match(tail, n)) {
            let start = caps.get(0).unwrap().start();
            s = py_trim(&s[..start]).to_string();
        }
    }
    s
}
