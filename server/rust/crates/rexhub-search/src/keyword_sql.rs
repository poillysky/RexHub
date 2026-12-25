use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::common::{escape_ilike, py_str_or_empty};
use crate::pgutil::PgParam;

const ILIKE_ESC: &str = "ESCAPE '\\'";

static CJK_RUN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\u{4e00}-\u{9fff}]+").unwrap());

fn run_bigrams(text: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for cap in CJK_RUN_RE.find_iter(text) {
        let run: Vec<char> = cap.as_str().chars().collect();
        for w in run.windows(2) {
            out.insert(w.iter().collect());
        }
    }
    out.into_iter().collect()
}

fn strip_token(s: &str) -> String {
    s.trim()
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '，' | '、' | '；'))
        .to_string()
}

fn like_contains(keyword: &str) -> String {
    format!("%{}%", escape_ilike(keyword))
}

fn alias_terms(full_keyword: &str) -> Vec<String> {
    rexhub_text::keywords::split_alias_query_terms(full_keyword, 2)
}

pub fn search_hash_clause(like: &str, grams: Option<&[String]>) -> (String, Vec<PgParam>) {
    let mut parts: Vec<String> = Vec::new();
    let mut params: Vec<PgParam> = Vec::new();
    let targets = [
        ("article_links al", "al.filename", ""),
        (
            "article a JOIN article_links al ON al.forum_id = a.forum_id AND al.tid = a.tid",
            "a.title",
            "a.rejected = false AND ",
        ),
        (
            "article a JOIN article_links al ON al.forum_id = a.forum_id AND al.tid = a.tid",
            "a.description",
            "a.rejected = false AND ",
        ),
    ];
    for (from, col, filter) in targets {
        if let Some(g) = grams.filter(|g| !g.is_empty()) {
            let n1 = params.len() + 1;
            let n2 = params.len() + 2;
            parts.push(format!(
                "SELECT al.hash FROM {from} WHERE {filter}cjk_bigrams({col}) @> ${n1}::text[] AND {col} ILIKE ${n2} {ILIKE_ESC} "
            ));
            params.push(PgParam::TextArray(g.to_vec()));
            params.push(PgParam::Text(like.to_string()));
        } else {
            let n1 = params.len() + 1;
            parts.push(format!(
                "SELECT al.hash FROM {from} WHERE {filter}{col} ILIKE ${n1} {ILIKE_ESC} "
            ));
            params.push(PgParam::Text(like.to_string()));
        }
    }
    (format!("r.hash IN ({})", parts.join(" UNION ")), params)
}

pub fn build_candidate_clause(keywords: &[Value], full_keyword: &str) -> (String, Vec<PgParam>) {
    let terms = alias_terms(full_keyword);
    let mut raw: Vec<String> = keywords
        .iter()
        .map(|i| py_str_or_empty(i.get("keyword")))
        .collect();
    if terms.len() > 1 {
        raw.extend(terms);
    }
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    let mut params = Vec::new();
    for kw in raw {
        if kw.trim().is_empty() || !seen.insert(kw.clone()) {
            continue;
        }
        let (sql, ps) = search_hash_clause(&like_contains(&kw), None);
        parts.push(sql);
        params.extend(ps);
    }
    if parts.is_empty() {
        return ("TRUE".to_string(), Vec::new());
    }
    (format!("({})", parts.join(" OR ")), params)
}

fn search_source_branch_sql(cond: &str) -> String {
    format!(
        r#"SELECT
    al.hash AS hash,
    al.filename AS filename,
    COALESCE(al.size_bytes, a.size_bytes, 0) AS size,
    al.link AS ed2k_link,
    COALESCE(al.extension, '') AS extension,
    al.tid AS tid,
    al.row_index AS row_index,
    al.is_primary AS is_primary,
    COALESCE(a.title, '') AS title,
    a.publish_date AS published_at,
    a.create_time AS created_at,
    COALESCE(a.update_time, al.updated_at) AS updated_at
  FROM article_links al
  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid
  WHERE a.rejected = false AND COALESCE(al.link, '') <> '' AND {cond}"#
    )
}

/// 单关键词精确搜索的直达行集：直接对 filename / title / description 三个分支分别命中后
/// UNION ALL（每支走各自的 GIN 索引），避免先算候选 hash 再逐个用 hash 回查 article_links
/// 的随机 IO。返回 `(子查询 SQL, 参数)`；不满足条件时返回 None 走原有 `r.hash IN (...)` 路径。
pub fn build_search_source_fast(
    kw_items: &[Value],
    mode: &str,
    full_plain: &str,
    use_bigram: bool,
) -> Option<(String, Vec<PgParam>)> {
    if mode != "exact" || kw_items.len() != 1 {
        return None;
    }
    if alias_terms(full_plain).len() > 1 {
        return None;
    }
    let item_kw = py_str_or_empty(kw_items.first()?.get("keyword"));
    let cleaned = {
        let t = item_kw.trim();
        t.trim_matches(|c: char| ".,;:!?，、；".contains(c))
    };
    if cleaned.is_empty() {
        return None;
    }
    let n_chars = cleaned.chars().count();
    if n_chars < 3
        && cleaned.chars().all(|c| c.is_ascii_alphabetic())
        && cleaned.chars().all(|c| c.is_ascii_uppercase())
    {
        return None;
    }
    let like = like_contains(cleaned);
    let grams: Vec<String> = if use_bigram {
        run_bigrams(&item_kw)
    } else {
        Vec::new()
    };
    let mut params: Vec<PgParam> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    for col in ["al.filename", "a.title", "a.description"] {
        let mut cond = String::new();
        if !grams.is_empty() {
            params.push(PgParam::TextArray(grams.clone()));
            cond.push_str(&format!("cjk_bigrams({col}) @> %s::text[] AND "));
        }
        params.push(PgParam::Text(like.clone()));
        cond.push_str(&format!("{col} ILIKE %s ESCAPE '\\'"));
        parts.push(search_source_branch_sql(&cond));
    }
    Some((format!("({})", parts.join(" UNION ALL ")), params))
}

pub fn build_cjk_bigram_clause(keywords: &[Value], full_keyword: &str) -> (String, Vec<PgParam>) {
    let terms = alias_terms(full_keyword);
    let alias_mode = terms.len() > 1;
    let raw: Vec<String> = if alias_mode {
        terms
    } else {
        keywords
            .iter()
            .map(|i| py_str_or_empty(i.get("keyword")))
            .collect()
    };
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    let mut params = Vec::new();
    for kw in raw {
        if kw.trim().is_empty() || !seen.insert(kw.clone()) {
            continue;
        }
        let cleaned = strip_token(&kw);
        let like = like_contains(&cleaned);
        let grams = run_bigrams(&kw);
        let (sql, ps) = if grams.is_empty() {
            search_hash_clause(&like, None)
        } else {
            search_hash_clause(&like, Some(&grams))
        };
        parts.push(sql);
        params.extend(ps);
    }
    if parts.is_empty() {
        return ("TRUE".to_string(), Vec::new());
    }
    (
        format!(
            "({})",
            parts.join(if alias_mode { " OR " } else { " AND " })
        ),
        params,
    )
}

fn name_rank_case_sql(expr: &str) -> String {
    // 注意：不能用行尾 `\` 续行，否则 Rust 会吞掉下一行前导空格，把 `THEN 0` 与 `WHEN` 粘成 `0WHEN`。
    format!(
        "CASE WHEN lower({expr}) = lower($P0) THEN 0
         WHEN regexp_replace(lower({expr}), $P1, '') = lower($P2) THEN 0
         WHEN regexp_replace(regexp_replace(lower({expr}), $P3, ''), $P4, '', 'g') = $P5 THEN 1
         WHEN {expr} ~* $P6 THEN 2
         WHEN {expr} ~* $P7 THEN 3
         WHEN {expr} ILIKE $P8 THEN 4
         WHEN {expr} ILIKE $P9 THEN 5
         ELSE 6 END"
    )
}

fn normalize_name(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| {
            c.is_ascii_alphanumeric()
                || ('\u{2160}'..='\u{217f}').contains(c)
                || ('\u{ff10}'..='\u{ff19}').contains(c)
                || ('\u{4e00}'..='\u{9fff}').contains(c)
        })
        .collect()
}

fn name_rank_params(term: &str) -> Vec<PgParam> {
    let strip = "[^0-9a-z\u{2160}-\u{217f}\u{ff10}-\u{ff19}\u{4e00}-\u{9fff}]";
    let esc = regex::escape(term);
    let like_esc = escape_ilike(term);
    vec![
        PgParam::Text(term.to_string()),
        PgParam::Text(r"\.[a-z0-9]{1,6}$".to_string()),
        PgParam::Text(term.to_string()),
        PgParam::Text(r"\.[a-z0-9]{1,6}$".to_string()),
        PgParam::Text(strip.to_string()),
        PgParam::Text(normalize_name(term)),
        PgParam::Text(format!("^{esc}({strip}|$)")),
        PgParam::Text(format!("(^|{strip}){esc}({strip}|$)")),
        PgParam::Text(format!("{like_esc}%")),
        PgParam::Text(format!("%{like_esc}%")),
    ]
}

/// Build relevance ORDER BY with `$n` placeholders local to the returned fragment.
/// Parameter order matches SQL text appearance (`title_rank`, `file_rank` inside LEAST,
/// second `file_rank`, then `score`).
pub fn build_relevance_order_by(
    keywords: &[Value],
    full_keyword: &str,
    use_trgm: bool,
) -> (String, Vec<PgParam>) {
    let kw = full_keyword.trim();
    let mut terms = alias_terms(kw);
    if terms.is_empty() {
        terms = vec![kw.to_string()];
    }
    let alias_mode = terms.len() > 1;

    let build_rank = |expr: &str, params: &mut Vec<PgParam>| -> String {
        let mut cases = Vec::new();
        for t in &terms {
            let mut tpl = name_rank_case_sql(expr);
            for (i, p) in name_rank_params(t).into_iter().enumerate() {
                let key = format!("$P{i}");
                let ph = format!("${}", params.len() + 1);
                tpl = tpl.replace(&key, &ph);
                params.push(p);
            }
            cases.push(tpl);
        }
        if cases.len() == 1 {
            cases[0].clone()
        } else {
            format!("LEAST({})", cases.join(", "))
        }
    };

    let mut params: Vec<PgParam> = Vec::new();
    let title_rank = build_rank("rs.title", &mut params);
    let file_rank_1 = build_rank("r.filename", &mut params);
    let file_rank_2 = build_rank("r.filename", &mut params);

    let mut score_parts: Vec<String> = Vec::new();
    if alias_mode {
        let mut aliases = Vec::new();
        for t in &terms {
            let idx = params.len() + 1;
            params.push(PgParam::Text(like_contains(&strip_token(t))));
            aliases.push(format!(
                "(CASE WHEN (r.filename ILIKE ${idx} ESCAPE '\\' OR rs.title ILIKE ${idx} ESCAPE '\\') THEN 10 ELSE 0 END)"
            ));
        }
        score_parts.push(format!("GREATEST({})", aliases.join(", ")));
    } else {
        let mut token_parts = Vec::new();
        for (i, item) in keywords.iter().enumerate() {
            let weight = if i == 0 {
                10
            } else if item
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                3
            } else {
                1
            };
            let idx = params.len() + 1;
            params.push(PgParam::Text(like_contains(&strip_token(
                &py_str_or_empty(item.get("keyword")),
            ))));
            token_parts.push(format!(
                "(CASE WHEN (r.filename ILIKE ${idx} ESCAPE '\\' OR rs.title ILIKE ${idx} ESCAPE '\\') THEN {weight} ELSE 0 END)"
            ));
        }
        score_parts.push(if token_parts.is_empty() {
            "0".to_string()
        } else {
            token_parts.join(" + ")
        });
    }

    if use_trgm {
        let name_expr = "(COALESCE(r.filename, '') || E'\\n' || COALESCE(rs.title, ''))";
        if alias_mode {
            let mut sims = Vec::new();
            for t in &terms {
                let i1 = params.len() + 1;
                params.push(PgParam::Text(t.clone()));
                let i2 = params.len() + 1;
                params.push(PgParam::Text(t.clone()));
                sims.push(format!(
                    "(COALESCE(word_similarity(${i1}, {name_expr}), 0) * 20 + COALESCE(similarity({name_expr}, ${i2}), 0) * 10)"
                ));
            }
            score_parts.push(format!("GREATEST({})", sims.join(", ")));
        } else {
            let i1 = params.len() + 1;
            params.push(PgParam::Text(kw.to_string()));
            let i2 = params.len() + 1;
            params.push(PgParam::Text(kw.to_string()));
            score_parts.push(format!(
                "(COALESCE(word_similarity(${i1}, {name_expr}), 0) * 20 + COALESCE(similarity({name_expr}, ${i2}), 0) * 10)"
            ));
        }
    }

    let score_expr = if score_parts.len() == 1 {
        score_parts.pop().unwrap()
    } else {
        format!("({})", score_parts.join(" + "))
    };
    let tier = format!("LEAST({title_rank}, {file_rank_1})");
    let order = format!(
        "{tier} ASC, {file_rank_2} ASC, ({score_expr}) DESC, length(r.filename) ASC, r.size DESC NULLS LAST, r.created_at DESC, r.hash ASC"
    );
    (order, params)
}

/// 与 `build_relevance_order_by` 相同，但允许替换标题列表达式（无 meta 时用候选行的 `r.title`，
/// 避免对全部候选执行 FILTER_META_JOIN LATERAL）。
pub fn build_relevance_order_by_with_title(
    keywords: &[Value],
    full_keyword: &str,
    use_trgm: bool,
    title_expr: &str,
) -> (String, Vec<PgParam>) {
    let (order, params) = build_relevance_order_by(keywords, full_keyword, use_trgm);
    if title_expr == "rs.title" {
        return (order, params);
    }
    (order.replace("rs.title", title_expr), params)
}

#[cfg(test)]
pub fn max_placeholder(sql: &str) -> usize {
    let mut max_n = 0;
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
            let s = i + 1;
            let mut e = s;
            while e < b.len() && b[e].is_ascii_digit() {
                e += 1;
            }
            if let Ok(n) = sql[s..e].parse::<usize>() {
                max_n = max_n.max(n);
            }
            i = e;
        } else {
            i += 1;
        }
    }
    max_n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bigram_and_candidate_clauses_bind_counts() {
        let kws = vec![serde_json::json!({"keyword": "流浪地球", "required": true})];
        let (sql, params) = build_cjk_bigram_clause(&kws, "流浪地球");
        assert!(sql.contains("cjk_bigrams("));
        assert!(sql.contains("ILIKE"));
        assert_eq!(params.len(), 6);
        assert_eq!(max_placeholder(&sql), params.len());
    }

    #[test]
    fn relevance_order_params_sequential() {
        let kws = vec![serde_json::json!({"keyword": "abc", "required": true})];
        for use_trgm in [false, true] {
            let (sql, params) = build_relevance_order_by(&kws, "abc", use_trgm);
            assert_eq!(max_placeholder(&sql), params.len(), "sql={sql}");
        }
        let (sql_a, params_a) = build_relevance_order_by(&kws, "片甲，Another Name", true);
        assert_eq!(max_placeholder(&sql_a), params_a.len(), "sql={sql_a}");
    }
}

#[cfg(test)]
mod sql_spacing_tests {
    #[test]
    fn name_rank_sql_has_no_glued_tokens_and_sequential_placeholders() {
        let items = vec![serde_json::json!({"keyword": "SSIS-001", "required": true})];
        let (sql, params) = super::build_relevance_order_by(&items, "SSIS-001", false);
        assert!(!sql.contains("0WHEN"), "tokens glued in SQL: {sql}");
        assert!(!sql.contains("$P"), "unreplaced P placeholders: {sql}");
        for n in 1..=10 {
            assert!(sql.contains(&format!("${n}")), "missing ${n} in {sql}");
        }
        assert!(params.len() >= 10);
    }
}
