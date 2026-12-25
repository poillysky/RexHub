//! Query builders: ILIKE patterns, boundary regex, SQL continuation reject
//! (`app/search/av/patterns.py`).

use regex::Regex;
use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use super::parse::{maker_code_parts, normalize_maker_code, parse_maker_code};
use super::prefixes::{prefix_aliases, prefix_key, prefixes_equivalent};
use crate::pyutil::{next_boundary, next_char};

/// Escape `\`, `%`, `_` for ILIKE … ESCAPE '\' (`app.search.constants.escape_ilike`).
pub fn escape_ilike(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            other => out.push(other),
        }
    }
    out
}

fn parts_for_patterns(canonical: &str, shape: &str) -> Vec<String> {
    static FC2PPV: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AFC2-PPV-(\d+)\z").unwrap());
    static FC2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\AFC2-(\d+)\z").unwrap());
    static DATE6: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A([A-Z0-9]+)-(\d{6})-(\d{2,3})\z").unwrap());
    static TH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\ATOKYOHOT[-_.\s]?N?(\d{3,5})\z").unwrap());
    static MESU: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AMESUBUTA[-_.\s]?(\d{6})[-_.\s](\d{2,3})\z").unwrap());
    static W4: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A([A-Z]{2,24})[._\-](19\d{2}|20\d{2})[._\-](\d{2})[._\-](\d{2})\z")
            .unwrap()
    });
    static W2: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A([A-Z]{2,24})[._\-](\d{2})[._\-](\d{2})[._\-](\d{2})\z").unwrap()
    });
    static W6: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A([A-Z]{2,24})[-_.](\d{6})\z").unwrap());
    static WYM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A([A-Z]{2,24})[._\-](19\d{2}|20\d{2})[._\-](\d{2})\z").unwrap()
    });
    static WY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A([A-Z]{2,24})[._\-](19\d{2}|20\d{2})\z").unwrap());

    if shape == "fc2ppv"
        && let Some(m) = FC2PPV.captures(canonical)
    {
        return vec!["FC2".into(), "PPV".into(), m[1].into()];
    }
    if shape == "fc2"
        && let Some(m) = FC2.captures(canonical)
    {
        return vec!["FC2".into(), m[1].into()];
    }
    if shape == "date6"
        && let Some(m) = DATE6.captures(canonical)
    {
        return vec![m[1].into(), m[2].into(), m[3].into()];
    }
    if shape == "fixed_std" {
        if let Some(m) = TH.captures(canonical) {
            return vec!["TOKYOHOT".into(), format!("N{}", &m[1])];
        }
        if let Some(m) = MESU.captures(canonical) {
            return vec!["MESUBUTA".into(), m[1].into(), m[2].into()];
        }
    }
    if shape == "western_date" {
        if let Some(m) = W4.captures(canonical) {
            return vec![m[1].to_uppercase(), m[2].into(), m[3].into(), m[4].into()];
        }
        if let Some(m) = W2.captures(canonical) {
            return vec![m[1].to_uppercase(), format!("{}{}{}", &m[2], &m[3], &m[4])];
        }
        if let Some(m) = W6.captures(canonical) {
            return vec![m[1].to_uppercase(), m[2].into()];
        }
    }
    if shape == "western_ym"
        && let Some(m) = WYM.captures(canonical)
    {
        return vec![m[1].to_uppercase(), m[2].into(), m[3].into()];
    }
    if shape == "western_year"
        && let Some(m) = WY.captures(canonical)
    {
        return vec![m[1].to_uppercase(), m[2].into()];
    }
    maker_code_parts(canonical)
}

fn search_prefix_heads(keyword: &str, head: &str) -> Vec<String> {
    let mut heads = BTreeSet::new();
    if !head.is_empty() {
        heads.insert(prefix_key(head));
        heads.extend(prefix_aliases(head));
    }
    let raw = normalize_maker_code(keyword)
        .to_uppercase()
        .replace('_', "-");
    static HEAD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{2,3}[A-Z]{2,20})").unwrap());
    static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+").unwrap());
    if let Some(m) = HEAD_RE.captures(&raw) {
        let hub = m[1].to_string();
        heads.insert(hub.clone());
        let letter = LETTERS.replace(&hub, "").into_owned();
        if !letter.is_empty() {
            heads.insert(letter.clone());
            heads.extend(prefix_aliases(&letter));
        }
    }
    let mut out: Vec<String> = heads.into_iter().filter(|h| !h.is_empty()).collect();
    out.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.cmp(b))
    });
    out
}

fn is_all_ascii_digit(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn fc2_id_digits(parts: &[String], shape: &str) -> String {
    if shape == "fc2ppv" && parts.len() >= 3 && is_all_ascii_digit(&parts[parts.len() - 1]) {
        return parts[parts.len() - 1].clone();
    }
    if shape == "fc2" && parts.len() >= 2 && is_all_ascii_digit(&parts[parts.len() - 1]) {
        return parts[parts.len() - 1].clone();
    }
    if parts.last().is_some_and(|p| is_all_ascii_digit(p)) {
        return parts.last().unwrap().clone();
    }
    String::new()
}

fn part_lists_for_search(keyword: &str, parts: &[String], shape: &str) -> Vec<Vec<String>> {
    if parts.is_empty() {
        return Vec::new();
    }
    if matches!(shape, "fc2" | "fc2ppv") {
        let digits = fc2_id_digits(parts, shape);
        if !digits.is_empty() {
            let variants = if shape == "fc2" {
                vec![
                    vec!["FC2".to_string(), digits.clone()],
                    vec!["FC2".to_string(), "PPV".to_string(), digits],
                ]
            } else {
                vec![
                    vec!["FC2".to_string(), "PPV".to_string(), digits.clone()],
                    vec!["FC2".to_string(), digits],
                ]
            };
            let mut seen = HashSet::new();
            return variants
                .into_iter()
                .filter(|row| seen.insert(row.clone()))
                .collect();
        }
    }
    let head = &parts[0];
    let tail = parts[1..].to_vec();
    let mut heads = search_prefix_heads(keyword, head);
    if heads.is_empty() {
        heads = vec![head.clone()];
    }
    let mut bodies: Vec<Vec<String>> = vec![tail.clone()];
    if shape == "fixed_std" && prefixes_equivalent(head, "TOKYOHOT") && !tail.is_empty() {
        let dig = tail[0].trim_start_matches(['N', 'n']);
        if is_all_ascii_digit(dig) {
            bodies = vec![vec![format!("N{dig}")], vec![dig.to_string()]];
        }
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut seen = HashSet::new();
    for h in heads {
        for body in &bodies {
            let mut row = vec![h.clone()];
            row.extend(body.clone());
            if seen.insert(row.clone()) {
                out.push(row);
            }
        }
    }
    if out.is_empty() {
        vec![parts.to_vec()]
    } else {
        out
    }
}

fn strip_leading_n(s: &str) -> String {
    let t = s.strip_prefix(['N', 'n']).unwrap_or(s);
    t.to_string()
}

fn ilike_patterns_for_parts(parts: &[String], shape: &str) -> Vec<String> {
    let esc: Vec<String> = parts.iter().map(|p| escape_ilike(p)).collect();
    if esc.is_empty() {
        return Vec::new();
    }
    if esc.len() == 1 {
        return vec![format!("%{}%", esc[0])];
    }
    let mut out = vec![
        format!("%{}%", esc.join("-")),
        format!("%{}%", esc.concat()),
        format!("%{}%", esc.join("_")),
        format!("%{}%", esc.join(" ")),
    ];
    if esc.len() >= 3 {
        let head = esc[..esc.len() - 1].concat();
        let num = &esc[esc.len() - 1];
        out.push(format!("%{head}_{num}%"));
        out.push(format!("%{head}-{num}%"));
    }
    if shape == "std" && parts.len() == 2 && is_all_ascii_digit(&parts[1]) {
        let pref = &parts[0];
        let num = &parts[1];
        let bare_trimmed = num.trim_start_matches('0');
        let bare = if bare_trimmed.is_empty() {
            "0"
        } else {
            bare_trimmed
        };
        let mut variants = BTreeSet::new();
        variants.insert(num.clone());
        variants.insert(bare.to_string());
        for w in [2usize, 3, 4, 5, 6] {
            if bare.len() <= w && w <= 6 {
                variants.insert(format!("{bare:0>w$}", w = w));
            }
        }
        let ep = escape_ilike(pref);
        for v in variants {
            let ev = escape_ilike(&v);
            out.extend([
                format!("%{ep}-{ev}%"),
                format!("%{ep}{ev}%"),
                format!("%{ep}_{ev}%"),
                format!("%{ep} {ev}%"),
            ]);
        }
    }
    if shape == "western_date" && parts.len() == 2 && parts[1].chars().count() == 6 {
        let pc: Vec<char> = esc[1].chars().collect();
        if pc.len() < 6 {
            return out;
        }
        let (y_s, mo_s, d_s): (String, String, String) = (
            pc[..2].iter().collect(),
            pc[2..4].iter().collect(),
            pc[4..6].iter().collect(),
        );
        let (y, mo, d) = (y_s.as_str(), mo_s.as_str(), d_s.as_str());
        let studio = &esc[0];
        out.extend([
            format!("%{studio}.{y}.{mo}.{d}%"),
            format!("%{studio}_{y}.{mo}.{d}%"),
            format!("%{studio}-{y}-{mo}-{d}%"),
        ]);
    }
    if shape == "western_date" && parts.len() == 4 {
        let (studio, yyyy, mo, d) = (&esc[0], &esc[1], &esc[2], &esc[3]);
        out.extend([
            format!("%{studio}.{yyyy}.{mo}.{d}%"),
            format!("%{studio}_{yyyy}.{mo}.{d}%"),
            format!("%{studio}-{yyyy}-{mo}-{d}%"),
        ]);
    }
    if matches!(shape, "western_ym" | "western_year" | "western_ep") && esc.len() >= 2 {
        out.push(format!("%{}%", esc.join(".")));
        out.push(format!("%{}_{}%", esc[0], esc[1..].join(".")));
    }
    if shape == "date6" && parts.len() == 3 {
        out.push(format!("%{}-{}%", esc[1], esc[2]));
        out.push(format!("%{}_{}%", esc[1], esc[2]));
    }
    if shape == "fixed_std" && parts.len() == 2 && prefixes_equivalent(&parts[0], "TOKYOHOT") {
        let dig = strip_leading_n(&parts[1]);
        let ed = escape_ilike(&dig);
        out.extend([
            format!("%TOKYO HOT%{ed}%"),
            format!("%TOKYO-HOT-{ed}%"),
            format!("%TOKYO-HOT-N{ed}%"),
        ]);
    }
    out
}

pub fn build_av_code_ilike_patterns(canonical: &str) -> Vec<String> {
    let parsed = parse_maker_code(canonical);
    let shape = parsed.as_ref().map(|p| p.shape.as_str()).unwrap_or("std");
    let base_src = parsed
        .as_ref()
        .filter(|p| !p.canonical.is_empty())
        .map(|p| p.canonical.as_str())
        .unwrap_or(canonical);
    let parts = parts_for_patterns(base_src, shape);
    if parts.is_empty() {
        let u = normalize_maker_code(canonical).to_uppercase();
        return if u.is_empty() {
            Vec::new()
        } else {
            vec![format!("%{}%", escape_ilike(&u))]
        };
    }
    let mut out = Vec::new();
    for plist in part_lists_for_search(canonical, &parts, shape) {
        out.extend(ilike_patterns_for_parts(&plist, shape));
    }
    let mut seen = HashSet::new();
    out.into_iter().filter(|p| seen.insert(p.clone())).collect()
}

fn escape_alts(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| regex::escape(p))
        .collect::<Vec<_>>()
        .join("[-_.\\s]?")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailCheck {
    NotAsciiAlnum,
    NotAsciiDigit,
}

/// Equivalent of Python `build_av_code_boundary_re` compiled pattern.
///
/// Rust `regex` has no lookahead; `.pattern()` keeps the Python pattern string for SQL/debug
/// while `is_match` applies the exact lookahead tail predicate.
#[derive(Debug, Clone)]
pub struct AvCodeBoundaryRe {
    pattern: String,
    inner: Option<Regex>,
    tail: TailCheck,
}

impl AvCodeBoundaryRe {
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn is_match(&self, text: &str) -> bool {
        let Some(re) = &self.inner else {
            return false;
        };
        let mut pos = 0usize;
        while pos <= text.len() {
            let Some(m) = re.find_at(text, pos) else {
                return false;
            };
            let after = &text[m.end()..];
            let ok = match self.tail {
                TailCheck::NotAsciiAlnum => {
                    !next_char(after, 0).is_some_and(|c| c.is_ascii_alphanumeric())
                }
                TailCheck::NotAsciiDigit => {
                    !next_char(after, 0).is_some_and(|c| c.is_ascii_digit())
                }
            };
            if ok {
                return true;
            }
            pos = next_boundary(text, m.start());
        }
        false
    }
}

pub fn build_av_code_boundary_re(canonical: &str) -> AvCodeBoundaryRe {
    let parsed = parse_maker_code(canonical);
    let shape = parsed.as_ref().map(|p| p.shape.as_str()).unwrap_or("std");
    let base_src = parsed
        .as_ref()
        .filter(|p| !p.canonical.is_empty())
        .map(|p| p.canonical.as_str())
        .unwrap_or(canonical);
    let parts = parts_for_patterns(base_src, shape);
    let tail_look = |last: &str| -> &'static str {
        static HAS_ALPHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[A-Z]").unwrap());
        if HAS_ALPHA.is_match(last) {
            "(?![A-Za-z0-9])"
        } else {
            "(?![0-9])"
        }
    };
    if parts.is_empty() {
        return AvCodeBoundaryRe {
            pattern: "(?!)".to_string(),
            inner: None,
            tail: TailCheck::NotAsciiAlnum,
        };
    }

    let mut alts: Vec<String> = Vec::new();
    static ALL_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d+\z").unwrap());
    for plist in part_lists_for_search(canonical, &parts, shape) {
        alts.push(escape_alts(&plist));
        if shape == "std" && plist.len() == 2 && ALL_DIGITS.is_match(&plist[1]) {
            let pref = regex::escape(&plist[0]);
            let trimmed = plist[1].trim_start_matches('0');
            let bare = if trimmed.is_empty() { "0" } else { trimmed };
            alts.push(format!(r"{pref}[-_.\s]?0*{}", regex::escape(bare)));
        }
        if shape == "western_date" && plist.len() == 2 && plist[1].chars().count() == 6 {
            let pc: Vec<char> = plist[1].chars().collect();
            if pc.len() < 6 {
                continue;
            }
            let (y_s, mo_s, d_s): (String, String, String) = (
                pc[..2].iter().collect(),
                pc[2..4].iter().collect(),
                pc[4..6].iter().collect(),
            );
            let (y, mo, d) = (y_s.as_str(), mo_s.as_str(), d_s.as_str());
            let studio = regex::escape(&plist[0]);
            alts.push(format!(
                r"{studio}[._\-\s]?{}[._\-]{}[._\-]{}",
                regex::escape(y),
                regex::escape(mo),
                regex::escape(d)
            ));
        }
        if shape == "western_date" && plist.len() == 4 && plist[1].starts_with("20") {
            let (studio, yyyy, mo, d) = (
                regex::escape(&plist[0]),
                regex::escape(&plist[1][2..]),
                regex::escape(&plist[2]),
                regex::escape(&plist[3]),
            );
            alts.push(format!(r"{studio}[._\-\s]?{yyyy}[._\-]{mo}[._\-]{d}"));
        }
    }
    if shape == "fixed_std" && prefixes_equivalent(&parts[0], "TOKYOHOT") {
        let dig = strip_leading_n(if parts.len() > 1 { &parts[1] } else { "" });
        if is_all_ascii_digit(&dig) {
            alts.push(format!(
                r"(?:TOKYO[-_\s]?HOT|TOKYOHOT)[-_.\s]?N?{}",
                regex::escape(&dig)
            ));
        }
    }
    let mut seen_a = HashSet::new();
    let uniq_alts: Vec<String> = alts
        .into_iter()
        .filter(|a| seen_a.insert(a.clone()))
        .collect();
    if uniq_alts.is_empty() {
        return AvCodeBoundaryRe {
            pattern: "(?!)".to_string(),
            inner: None,
            tail: TailCheck::NotAsciiAlnum,
        };
    }
    let body = format!("(?:{})", uniq_alts.join("|"));
    let cid = if shape == "std" { r"(?:\d{2,3})?" } else { "" };
    let mut tail = tail_look(&parts[parts.len() - 1]);
    if shape == "western_date" && uniq_alts.len() > 1 {
        tail = r"(?![0-9])";
    }
    if shape == "fixed_std" && prefixes_equivalent(&parts[0], "TOKYOHOT") {
        tail = r"(?![0-9])";
    }
    let pattern = format!(r"(^|[^A-Za-z0-9]){cid}{body}{tail}");
    let inner = Regex::new(&format!(r"(?i)(?:^|[^A-Za-z0-9]){cid}{body}")).ok();
    AvCodeBoundaryRe {
        pattern,
        inner,
        tail: if tail.contains("A-Z") {
            TailCheck::NotAsciiAlnum
        } else {
            TailCheck::NotAsciiDigit
        },
    }
}

pub fn build_av_code_continuation_reject(canonical: &str) -> Option<String> {
    static LAST_ALPHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[A-Z]").unwrap());
    static LAST_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d+\z").unwrap());
    static LAST_STD_DIGITS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AN?\d+\z").unwrap());

    let parsed = parse_maker_code(canonical);
    let shape = parsed.as_ref().map(|p| p.shape.as_str()).unwrap_or("std");
    let base_src = parsed
        .as_ref()
        .filter(|p| !p.canonical.is_empty())
        .map(|p| p.canonical.as_str())
        .unwrap_or(canonical);
    let parts = parts_for_patterns(base_src, shape);
    if parts.is_empty() {
        return None;
    }
    let last = parts.last().unwrap();
    let heads = search_prefix_heads(canonical, &parts[0]);
    let pref = if heads.len() > 1 {
        format!(
            "(?:{})",
            heads
                .iter()
                .map(|h| regex::escape(h))
                .collect::<Vec<_>>()
                .join("|")
        )
    } else {
        regex::escape(&parts[0])
    };
    let rest = &parts[1..];
    let body = if !rest.is_empty() {
        format!(
            "{}[-_.[:space:]]?{}",
            pref,
            rest.iter()
                .map(|p| regex::escape(p))
                .collect::<Vec<_>>()
                .join("[-_.[:space:]]?")
        )
    } else {
        pref
    };
    if shape == "fixed_std" && prefixes_equivalent(&parts[0], "TOKYOHOT") {
        let dig = strip_leading_n(last);
        if is_all_ascii_digit(&dig) {
            let b = format!(
                r"(?:TOKYO[-_[:space:]]?HOT|TOKYOHOT)[-_.[:space:]]?N?{}",
                regex::escape(&dig)
            );
            return Some(format!(r"{b}\d"));
        }
    }
    if LAST_ALPHA.is_match(last) {
        return Some(format!("{body}[A-Za-z0-9]"));
    }
    if LAST_DIGITS.is_match(last) || (shape == "fixed_std" && LAST_STD_DIGITS.is_match(last)) {
        return Some(format!(r"{body}\d"));
    }
    None
}
