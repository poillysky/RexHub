//! Keyword extraction and PostgreSQL ILIKE WHERE builders (`app/search/keywords.py`, `jieba_cut.py`).
//!
//! SQL fragments use `%s` placeholders exactly as in Python (search adapts to `$1..$n`).

use caseless::default_case_fold_str;
use jieba_rs::Jieba;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::av::{build_av_code_ilike_patterns, escape_ilike, is_av_code_keyword};
use crate::pyutil::{
    QUOTED_RE, is_rei_lower_alnum, next_boundary, next_char, prev_char, py_char_len, py_str,
    py_trim, py_truthy,
};

const ILIKE_ESC: &str = "ESCAPE '\\'";
const REQUIRED_TAGS: [&str; 7] = ["n", "nr", "ns", "nt", "nz", "vn", "x"];

static ALIAS_QUERY_SEP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[,;，、；|｜/\n\r]+").unwrap());
static MAKER_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z]{2,8}\z").unwrap());
static SPLIT_REGEX_EXACT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"[.,!?;—()\[\]{}<>@#%^&*~`"'|，。！？；“”‘’「」『』《》、【】……（）·\s\x{1c}-\x{1f}]"#,
    )
    .unwrap()
});
static SPLIT_REGEX_FUZZY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"[.,!?;—()\[\]{}<>@#%^&*~`"'|\-，。！？；“”‘’「」『』《》、【】……（）·\s\x{1c}-\x{1f}]"#,
    )
    .unwrap()
});
static CJK_RUN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\u{4e00}-\u{9fff}]+").unwrap());

static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);

fn kw_item(keyword: impl Into<String>, required: bool) -> Value {
    json!({ "keyword": keyword.into(), "required": required })
}

fn item_keyword(item: &Value) -> String {
    item.get("keyword").map(py_str).unwrap_or_default()
}

fn item_required(item: &Value) -> bool {
    item.get("required").map(py_truthy).unwrap_or(false)
}

fn is_required_tag(tag: &str) -> bool {
    REQUIRED_TAGS.contains(&tag)
}

/// `jieba_cut.py` cut returning lightweight `(word, required)` pairs.
pub fn cut_words(text: &str) -> Vec<(String, bool)> {
    let t = py_trim(text);
    if t.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<(String, bool)> = Vec::new();
    for w in JIEBA.tag(t, true) {
        let word = py_trim(w.word);
        if word.is_empty() {
            continue;
        }
        out.push((word.to_string(), is_required_tag(w.tag)));
    }
    if out.is_empty() {
        out.push((t.to_string(), true));
    }
    out
}

/// `jieba_cut.py` `jieba_cut`: `[{"keyword": ..., "required": ...}]`.
pub fn jieba_cut(text: &str) -> Vec<Value> {
    cut_words(text)
        .into_iter()
        .map(|(w, req)| kw_item(w, req))
        .collect()
}

fn strip_alias_punct(s: &str) -> &str {
    py_trim(s).trim_matches(|c: char| ".,;:!?，、；".contains(c))
}

/// Comma/semicolon/strong separator split of multi-title queries (default limit 2 in Python).
pub fn split_alias_query_terms(q: &str, limit: usize) -> Vec<String> {
    let s = py_trim(q);
    if s.is_empty() {
        return Vec::new();
    }
    if !ALIAS_QUERY_SEP.is_match(s) {
        let t = strip_alias_punct(s);
        return if t.is_empty() {
            Vec::new()
        } else {
            vec![t.to_string()]
        };
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for part in ALIAS_QUERY_SEP.split(s) {
        let t = strip_alias_punct(part);
        if py_char_len(t) < 2 {
            continue;
        }
        let key = default_case_fold_str(t);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        out.push(t.to_string());
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn is_fuzzy_stopword(lower: &str) -> bool {
    matches!(
        lower,
        "的" | "了" | "和" | "与" | "之" | "在" | "是" | "the" | "a" | "an" | "of" | "and" | "or"
    )
}

/// Continuous CJK runs -> character bigrams (`split_chinese_bigrams`).
pub fn split_chinese_bigrams(text: &str) -> Vec<Value> {
    cjk_bigram_strings(text)
        .into_iter()
        .map(|s| kw_item(s, false))
        .collect()
}

fn cjk_bigram_strings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in CJK_RUN_RE.find_iter(text) {
        let chars: Vec<char> = m.as_str().chars().collect();
        for pair in chars.windows(2) {
            out.push(pair.iter().collect::<String>());
        }
    }
    out
}

fn prune_subsumed_pairs(items: &[(String, bool)]) -> Vec<(String, bool)> {
    let low: Vec<String> = items.iter().map(|(k, _)| k.to_lowercase()).collect();
    let low_char_lens: Vec<usize> = low.iter().map(|s| py_char_len(s)).collect();
    let mut keep = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut subsumed = false;
        for (j, lj) in low.iter().enumerate() {
            if i != j && low_char_lens[j] > low_char_lens[i] && lj.contains(&low[i]) {
                subsumed = true;
                break;
            }
        }
        if !subsumed {
            keep.push(item.clone());
        }
    }
    if keep.is_empty() {
        items.to_vec()
    } else {
        keep
    }
}

fn prune_subsumed_values(items: &[Value]) -> Vec<Value> {
    let pairs: Vec<(String, bool)> = items
        .iter()
        .map(|v| (item_keyword(v), item_required(v)))
        .collect();
    prune_subsumed_pairs(&pairs)
        .into_iter()
        .map(|(k, r)| kw_item(k, r))
        .collect()
}

/// `extract_keywords(keyword, match_mode)` from `keywords.py` (default Python mode `"exact"`).
pub fn extract_keywords(q: &str, mode: &str) -> Vec<Value> {
    extract_keywords_with_cut(q, mode, cut_words)
}

fn extract_keywords_with_cut<F>(q: &str, mode: &str, cut: F) -> Vec<Value>
where
    F: Fn(&str) -> Vec<(String, bool)>,
{
    if is_av_code_keyword(q) {
        return vec![kw_item(py_trim(q), true)];
    }
    let alias_terms = split_alias_query_terms(q, 2);
    if alias_terms.len() > 1 {
        return alias_terms.into_iter().map(|t| kw_item(t, false)).collect();
    }

    let mut raw_items: Vec<(String, bool)> = Vec::new();
    for caps in QUOTED_RE.captures_iter(q) {
        if let Some(g) = caps.get(1) {
            raw_items.push((g.as_str().to_string(), true));
        }
    }
    let remaining = QUOTED_RE.replace_all(q, "");
    let plain = py_trim(&remaining);
    let plain_len = py_char_len(plain);
    let split_re = if mode == "exact" {
        &*SPLIT_REGEX_EXACT
    } else {
        &*SPLIT_REGEX_FUZZY
    };
    for k in split_re.split(plain) {
        if !k.is_empty() {
            raw_items.push((k.to_string(), mode == "exact"));
        }
    }

    if (mode == "fuzzy" && plain_len >= 2)
        || (mode == "smart" && raw_items.len() == 1 && plain_len >= 4)
    {
        raw_items.extend(cut(plain));
    }
    if mode == "fuzzy" && plain_len >= 4 {
        for b in cjk_bigram_strings(plain) {
            raw_items.push((b, false));
        }
    }

    let min_len = if mode == "fuzzy" { 1 } else { 2 };
    let mut entries: Vec<(String, bool)> = Vec::new();
    let mut entry_idx: HashMap<String, usize> = HashMap::new();
    for (kw_raw, req) in raw_items {
        let kw = py_trim(&kw_raw).to_string();
        if py_char_len(&kw) < min_len || is_fuzzy_stopword(&kw.to_lowercase()) {
            continue;
        }
        if let Some(&i) = entry_idx.get(&kw) {
            // Python dict assignment updates value in place, keeps first-insertion key position.
            entries[i].1 = req;
        } else {
            entry_idx.insert(kw.clone(), entries.len());
            entries.push((kw, req));
        }
    }

    if mode == "fuzzy" {
        let kept = prune_subsumed_pairs(&entries);
        if kept.is_empty() {
            let fb = if plain.is_empty() { q } else { plain };
            return vec![kw_item(fb, false)];
        }
        return kept.into_iter().map(|(k, r)| kw_item(k, r)).collect();
    }

    if mode == "exact" {
        if entries.is_empty() {
            let fb = if plain.is_empty() { q } else { plain };
            return vec![kw_item(fb, true)];
        }
        return entries.into_iter().map(|(k, _)| kw_item(k, true)).collect();
    }

    let mut kws = entries;
    if !kws.is_empty() && !kws.iter().any(|(_, r)| *r) {
        let n = ((kws.len() as f64) / 3.0).ceil().max(1.0) as usize;
        let mut idxs: Vec<usize> = (0..kws.len()).collect();
        idxs.sort_by_key(|&i| std::cmp::Reverse(py_char_len(&kws[i].0)));
        for &i in idxs.iter().take(n.max(1)) {
            kws[i].1 = true;
        }
    }
    let full: String = q.chars().filter(|&c| c != '"').collect();
    if !kws.iter().any(|(k, _)| *k == full) {
        kws.insert(0, (full, false));
    }
    kws.into_iter().map(|(k, r)| kw_item(k, r)).collect()
}

pub fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

pub fn trgm_usable(keyword: &str) -> bool {
    !has_cjk(keyword)
}

fn like_contains(keyword: &str) -> String {
    format!("%{}%", escape_ilike(keyword))
}

fn params_for_like(like: &str, field: &str) -> Vec<Value> {
    match field {
        "search" => vec![json!(like), json!(like), json!(like)],
        "both" => vec![json!(like), json!(like)],
        _ => vec![json!(like)],
    }
}

fn search_hash_clause_like() -> String {
    let p1 =
        format!("SELECT al.hash FROM article_links al WHERE al.filename ILIKE %s {ILIKE_ESC} ");
    let p2 = format!(
        "SELECT al.hash FROM article a JOIN article_links al ON al.forum_id = a.forum_id AND al.tid = a.tid WHERE a.rejected = false AND a.title ILIKE %s {ILIKE_ESC} "
    );
    let p3 = format!(
        "SELECT al.hash FROM article a JOIN article_links al ON al.forum_id = a.forum_id AND al.tid = a.tid WHERE a.rejected = false AND a.description ILIKE %s {ILIKE_ESC}"
    );
    format!("r.hash IN ({} UNION {} UNION {})", p1, p2, p3)
}

fn token_match_clause(field: &str) -> String {
    match field {
        "filename" => format!("(r.filename ILIKE %s {ILIKE_ESC})"),
        "title" => format!("(rs.title ILIKE %s {ILIKE_ESC})"),
        "search" => search_hash_clause_like(),
        _ => format!("(r.filename ILIKE %s {ILIKE_ESC} OR rs.title ILIKE %s {ILIKE_ESC})"),
    }
}

fn is_maker_prefix_token(keyword: &str) -> bool {
    let s = py_trim(keyword);
    MAKER_PREFIX_RE.is_match(s)
        && s.chars().any(|c| c.is_ascii_uppercase())
        && !s.chars().any(|c| c.is_ascii_lowercase())
}

fn maker_prefix_like_patterns(keyword: &str) -> Vec<String> {
    let esc = escape_ilike(py_trim(keyword));
    vec![
        format!("{esc}%"),
        format!("%{esc}-%"),
        format!("%{esc} %"),
        format!("%[{esc}%"),
        format!("%({esc}%"),
        format!("%.{esc}%"),
    ]
}

fn token_or_clause(keyword: &str, field: &str) -> (String, Vec<Value>) {
    let kw = strip_alias_punct(keyword);
    let clause = token_match_clause(field);
    if is_maker_prefix_token(kw) && field == "search" && py_char_len(kw) < 3 {
        let mut parts: Vec<String> = Vec::new();
        let mut params: Vec<Value> = Vec::new();
        for pat in maker_prefix_like_patterns(kw) {
            parts.push(clause.clone());
            params.extend(params_for_like(&pat, field));
        }
        return (format!("({})", parts.join(" OR ")), params);
    }
    let like = like_contains(kw);
    (clause, params_for_like(&like, field))
}

fn build_exact_keyword_clause(
    keywords: &[Value],
    field: &str,
) -> (String, Vec<Value>, Vec<String>) {
    if keywords.is_empty() {
        return ("FALSE".to_string(), Vec::new(), Vec::new());
    }
    let mut parts: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    let mut code_bound: Vec<String> = Vec::new();
    let clause = token_match_clause(field);
    for item in keywords {
        let kw = item_keyword(item);
        if is_av_code_keyword(&kw) && field != "search" {
            let patterns = build_av_code_ilike_patterns(&kw);
            let or_parts: Vec<String> = patterns.iter().map(|_| clause.clone()).collect();
            for pat in &patterns {
                params.extend(params_for_like(pat, field));
            }
            parts.push(format!("({})", or_parts.join(" OR ")));
            code_bound.push(kw);
        } else {
            let (frag, frag_params) = token_or_clause(&kw, field);
            parts.push(frag);
            params.extend(frag_params);
        }
    }
    (parts.join(" AND "), params, code_bound)
}

fn build_alias_or_clause(terms: &[String], field: &str) -> (String, Vec<Value>, Vec<String>) {
    if terms.is_empty() {
        return ("FALSE".to_string(), Vec::new(), Vec::new());
    }
    let mut parts: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    for t in terms {
        let (frag, frag_params) = token_or_clause(t, field);
        parts.push(frag);
        params.extend(frag_params);
    }
    (format!("({})", parts.join(" OR ")), params, Vec::new())
}

/// `build_keyword_filter(keywords, match_mode, full_keyword, field)`.
///
/// Returns `(sql, params_json, code_bound_keywords)`. SQL uses Python `%s` placeholders
/// (field supports `"both" | "filename" | "title" | "search"`; unknown defaults to `both` in clause helper).
pub fn build_keyword_filter(
    keywords: &[Value],
    match_mode: &str,
    full_keyword: Option<&str>,
    field: &str,
) -> (String, Vec<Value>, Vec<String>) {
    if keywords.is_empty() {
        return ("FALSE".to_string(), Vec::new(), Vec::new());
    }

    let alias_terms = split_alias_query_terms(full_keyword.unwrap_or(""), 2);
    if alias_terms.len() > 1 {
        return build_alias_or_clause(&alias_terms, field);
    }

    if match_mode == "exact" {
        return build_exact_keyword_clause(keywords, field);
    }

    if match_mode == "fuzzy" {
        let pruned = prune_subsumed_values(keywords);
        let mut clauses: Vec<String> = Vec::new();
        let mut params: Vec<Value> = Vec::new();
        for item in &pruned {
            let (frag, frag_params) = token_or_clause(&item_keyword(item), field);
            clauses.push(frag);
            params.extend(frag_params);
        }
        let ratio = (clauses.len() as f64 * 0.6).ceil() as i64;
        let min_matches = if clauses.len() >= 3 {
            2_i64.max(ratio)
        } else {
            1_i64.max(ratio)
        };
        if min_matches >= clauses.len() as i64 {
            let wrapped: Vec<String> = clauses.iter().map(|c| format!("({c})")).collect();
            return (wrapped.join(" AND "), params, Vec::new());
        }
        let case_parts: Vec<String> = clauses
            .iter()
            .map(|c| format!("(CASE WHEN {c} THEN 1 ELSE 0 END)"))
            .collect();
        let token_match = format!("(({}) >= {})", case_parts.join(" + "), min_matches);
        return (token_match, params, Vec::new());
    }

    // smart — required AND + optional OR
    let mut required: Vec<String> = Vec::new();
    let mut optional: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    for item in keywords {
        let (frag, frag_params) = token_or_clause(&item_keyword(item), field);
        params.extend(frag_params);
        if item_required(item) {
            required.push(frag);
        } else {
            optional.push(frag);
        }
    }
    let mut parts = required;
    if !optional.is_empty() {
        optional.push("TRUE".to_string());
        parts.push(format!("({})", optional.join(" OR ")));
    }
    if parts.is_empty() {
        ("FALSE".to_string(), params, Vec::new())
    } else {
        (parts.join(" AND "), params, Vec::new())
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_digit()
        || c.is_ascii_lowercase()
        || ('\u{2160}'..='\u{217f}').contains(&c)
        || ('\u{ff10}'..='\u{ff19}').contains(&c)
        || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn normalize_name(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|&c| is_name_char(c))
        .collect()
}

fn stem_name(text: &str) -> String {
    let lower = text.to_lowercase();
    // re.sub(r"\.[a-z0-9]{1,6}$", "", lower, flags=re.I)
    if let Some(dot) = lower.rfind('.') {
        let tail = &lower[dot + 1..];
        let count = py_char_len(tail);
        if (1..=6).contains(&count)
            && tail.chars().all(is_rei_lower_alnum)
            && next_boundary(tail, tail.len()) == tail.len()
        {
            return lower[..dot].to_string();
        }
    }
    lower
}

/// Python `name_rank(name, keyword)` (0–6 tiers).
pub fn name_rank(name: &str, keyword: &str) -> i64 {
    let n = name.to_lowercase();
    let k = py_trim(keyword).to_lowercase();
    if k.is_empty() {
        return 6;
    }
    if n == k || stem_name(&n) == k {
        return 0;
    }
    if normalize_name(&stem_name(&n)) == normalize_name(&k) {
        return 1;
    }
    let mut pos = 0usize;
    while pos <= n.len() {
        let Some(rel) = n[pos..].find(&k) else { break };
        let idx = pos + rel;
        let end = idx + k.len();
        let left_ok = prev_char(&n, idx).is_none_or(|c| !is_name_char(c));
        let right_ok = next_char(&n, end).is_none_or(|c| !is_name_char(c));
        if left_ok && right_ok {
            return if idx == 0 { 2 } else { 3 };
        }
        pos = next_boundary(&n, idx);
    }
    if n.starts_with(&k) {
        return 4;
    }
    if n.contains(&k) {
        return 5;
    }
    6
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyutil::is_py_ws;

    fn mock_cut(text: &str) -> Vec<(String, bool)> {
        let t = py_trim(text);
        if t.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<(String, bool)> = Vec::new();
        let mut cur = String::new();
        for ch in t.chars() {
            if ch.is_ascii_alphanumeric() {
                cur.push(ch);
            } else {
                if !cur.is_empty() {
                    out.push((std::mem::take(&mut cur), false));
                }
                if !is_py_ws(ch) {
                    out.push((ch.to_string(), true));
                }
            }
        }
        if !cur.is_empty() {
            out.push((cur, false));
        }
        if out.is_empty() {
            out.push((t.to_string(), true));
        }
        out
    }

    #[test]
    fn extract_keywords_full_logic_python_vectors() {
        let doc: Value =
            serde_json::from_str(include_str!("../tests/data/keywords_pack_vectors.json")).unwrap();
        let cases = doc["extract_keywords_mock_cut"].as_array().unwrap();
        assert_eq!(cases.len(), 108);
        let mut tested = 0usize;
        for (i, v) in cases.iter().enumerate() {
            let q = v["input"]["q"].as_str().unwrap_or("");
            let mode = v["input"]["mode"].as_str().unwrap();
            let got = extract_keywords_with_cut(q, mode, mock_cut);
            assert_eq!(
                json!(got),
                v["expected"],
                "extract_keywords #{i} q={q:?} mode={mode}"
            );
            tested += 1;
        }
        assert_eq!(tested, 108);
    }
}
