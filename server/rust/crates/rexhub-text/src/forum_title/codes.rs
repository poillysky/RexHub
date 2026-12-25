//! Code / FC2 token stripping (`app/search/forum_title/codes.py`).

use regex::Regex;
use std::sync::{Arc, LazyLock};

use super::patterns::WS_RE;
use crate::pyutil::{
    BoundedRegexCache, is_full_match, is_nd_digit, is_py_ws, is_rei_upper_alnum, py_trim,
    replace_bounded, replace_marked,
};

pub(crate) const BARE_EDGE_STRIP_CHARS: &str = " .·・-–—";

static CODE_NEEDLE_PARSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\A([A-Z0-9]+)-0*(\d+)\z").unwrap());

pub static GENERIC_CODE_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:FC2(?:[-_]?PPV)?[-_]?\d{4,10}|[A-Z]{2,12}[-_\s]?\d{1,6})").unwrap()
});

struct CodeSpecificRes {
    code_re: Option<Regex>,
    fc2_re: Option<Regex>,
}

pub(crate) struct NeedleCleanRes {
    pub lead: Regex,
    mid: Regex,
    bare: Regex,
    paren: Regex,
}

static CODE_SPECIFIC_CACHE: BoundedRegexCache<CodeSpecificRes> = BoundedRegexCache::new(4096);
static NEEDLE_CLEAN_CACHE: BoundedRegexCache<NeedleCleanRes> = BoundedRegexCache::new(4096);
static NEEDLE_EXT_CACHE: BoundedRegexCache<Regex> = BoundedRegexCache::new(4096);

fn code_specific_res(needle: &str) -> Arc<CodeSpecificRes> {
    CODE_SPECIFIC_CACHE.get_or_build(needle, |n_raw| {
        let n = py_trim(n_raw).to_uppercase();
        let mut code_re = None;
        if !n.is_empty()
            && let Some(m) = CODE_NEEDLE_PARSE_RE.captures(&n) {
                let pref = regex::escape(&m[1]);
                let trimmed = m[2].trim_start_matches('0');
                let num_i = if trimmed.is_empty() { "0" } else { trimmed };
                code_re = Regex::new(&format!(
                    r"(?i)(?:[（(]\s*)?(?P<lb>)(?:\d{{2,3}})?{pref}[-_\s]?0*{num_i}(?P<la>)(?:\s*[）)])?"
                ))
                .ok();
            }
        let mut fc2_re = None;
        if n.starts_with("FC2") {
            let digits: String = n.chars().filter(|c| is_nd_digit(*c)).collect();
            if !digits.is_empty() {
                fc2_re = Regex::new(&format!(r"(?i)FC2(?:[-_]?PPV)?[-_]?{digits}")).ok();
            }
        }
        CodeSpecificRes { code_re, fc2_re }
    })
}

pub(crate) fn needle_clean_res(needle: &str) -> Arc<NeedleCleanRes> {
    NEEDLE_CLEAN_CACHE.get_or_build(needle, |needle| {
        let esc = regex::escape(py_trim(needle));
        NeedleCleanRes {
            lead: Regex::new(&format!(
                r"(?i)\A(?:[【\[]\s*)?{esc}(?:\s*[】\]])?[\s\-_:：.]*"
            ))
            .unwrap(),
            mid: Regex::new(&format!(r"(?i)(?:^|[\s\x{{1c}}-\x{{1f}}\-–—]){esc}")).unwrap(),
            bare: Regex::new(&format!(r"(?i){esc}")).unwrap(),
            paren: Regex::new(&format!(r"(?i)\({esc}\)|（{esc}）")).unwrap(),
        }
    })
}

pub(crate) fn apply_needle_mid_bare_paren(t: &str, r: &NeedleCleanRes) -> String {
    let mut s = replace_bounded(
        &r.mid,
        t,
        |_| true,
        |after| {
            after.is_empty()
                || after
                    .chars()
                    .next()
                    .is_some_and(|c| is_py_ws(c) || matches!(c, '-' | '–' | '—'))
        },
        " ",
    );
    s = replace_bounded(
        &r.bare,
        &s,
        |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        " ",
    );
    s = r.paren.replace_all(&s, " ").into_owned();
    s
}

pub fn needle_ext_is_full_match(needle: &str, t: &str) -> bool {
    let key = py_trim(needle).to_string();
    if key.is_empty() {
        return false;
    }
    let re = NEEDLE_EXT_CACHE.get_or_build(&key, |k| {
        let esc = regex::escape(k);
        Regex::new(&format!(r"(?i){esc}\.(?:mp4|mkv|avi|iso)")).unwrap()
    });
    is_full_match(&re, t)
}

/// `_strip_code_tokens(t, code)`.
pub fn strip_code_tokens(t: &str, code: &str) -> String {
    let mut s = py_trim(t).to_string();
    if s.is_empty() {
        return s;
    }
    let needle = py_trim(code).to_uppercase();
    if !needle.is_empty() {
        let res = code_specific_res(&needle);
        if let Some(re) = &res.code_re {
            s = replace_marked(
                re,
                &s,
                |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
                |after| after.chars().next().is_none_or(|c| !is_nd_digit(c)),
                |_| " ".to_string(),
            );
        }
        if let Some(re) = &res.fc2_re {
            s = replace_bounded(
                re,
                &s,
                |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
                |after| after.chars().next().is_none_or(|c| !is_nd_digit(c)),
                " ",
            );
        }
    }
    s = replace_bounded(
        &GENERIC_CODE_TOKEN_RE,
        &s,
        |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        " ",
    );
    let collapsed = WS_RE.replace_all(&s, " ");
    collapsed
        .trim_matches(|c: char| BARE_EDGE_STRIP_CHARS.contains(c))
        .to_string()
}
