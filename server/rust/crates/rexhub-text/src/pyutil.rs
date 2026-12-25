//! Shared Python-compatible primitives (whitespace, case/char predicates, lookaround emulation).

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// Python `re` `\s` / `str.isspace()` whitespace (includes U+001C..U+001F).
pub fn is_py_ws(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

pub fn py_trim(s: &str) -> &str {
    s.trim_matches(is_py_ws)
}

pub fn py_trim_start(s: &str) -> &str {
    s.trim_start_matches(is_py_ws)
}

pub fn py_trim_end(s: &str) -> &str {
    s.trim_end_matches(is_py_ws)
}

pub fn py_char_len(s: &str) -> usize {
    s.chars().count()
}

pub fn prev_char(text: &str, byte_idx: usize) -> Option<char> {
    text.get(..byte_idx)?.chars().next_back()
}

pub fn next_char(text: &str, byte_idx: usize) -> Option<char> {
    text.get(byte_idx..)?.chars().next()
}

pub fn next_boundary(text: &str, byte_idx: usize) -> usize {
    if byte_idx >= text.len() {
        return text.len();
    }
    byte_idx + text[byte_idx..].chars().next().map_or(0, char::len_utf8)
}

// Unicode general category Nd (Decimal_Number), generated from Python 3.12 unicodedata.
const ND_RANGES: &[(u32, u32)] = &[
    (0x0030, 0x0039),
    (0x0660, 0x0669),
    (0x06F0, 0x06F9),
    (0x07C0, 0x07C9),
    (0x0966, 0x096F),
    (0x09E6, 0x09EF),
    (0x0A66, 0x0A6F),
    (0x0AE6, 0x0AEF),
    (0x0B66, 0x0B6F),
    (0x0BE6, 0x0BEF),
    (0x0C66, 0x0C6F),
    (0x0CE6, 0x0CEF),
    (0x0D66, 0x0D6F),
    (0x0DE6, 0x0DEF),
    (0x0E50, 0x0E59),
    (0x0ED0, 0x0ED9),
    (0x0F20, 0x0F29),
    (0x1040, 0x1049),
    (0x1090, 0x1099),
    (0x17E0, 0x17E9),
    (0x1810, 0x1819),
    (0x1946, 0x194F),
    (0x19D0, 0x19D9),
    (0x1A80, 0x1A89),
    (0x1A90, 0x1A99),
    (0x1B50, 0x1B59),
    (0x1BB0, 0x1BB9),
    (0x1C40, 0x1C49),
    (0x1C50, 0x1C59),
    (0xA620, 0xA629),
    (0xA8D0, 0xA8D9),
    (0xA900, 0xA909),
    (0xA9D0, 0xA9D9),
    (0xA9F0, 0xA9F9),
    (0xAA50, 0xAA59),
    (0xABF0, 0xABF9),
    (0xFF10, 0xFF19),
    (0x104A0, 0x104A9),
    (0x10D30, 0x10D39),
    (0x11066, 0x1106F),
    (0x110F0, 0x110F9),
    (0x11136, 0x1113F),
    (0x111D0, 0x111D9),
    (0x112F0, 0x112F9),
    (0x11450, 0x11459),
    (0x114D0, 0x114D9),
    (0x11650, 0x11659),
    (0x116C0, 0x116C9),
    (0x11730, 0x11739),
    (0x118E0, 0x118E9),
    (0x11950, 0x11959),
    (0x11C50, 0x11C59),
    (0x11D50, 0x11D59),
    (0x11DA0, 0x11DA9),
    (0x11F50, 0x11F59),
    (0x16A60, 0x16A69),
    (0x16AC0, 0x16AC9),
    (0x16B50, 0x16B59),
    (0x1D7CE, 0x1D7FF),
    (0x1E140, 0x1E149),
    (0x1E2F0, 0x1E2F9),
    (0x1E4F0, 0x1E4F9),
    (0x1E950, 0x1E959),
    (0x1FBF0, 0x1FBF9),
];

/// Python `re` `\d` (Unicode category Nd), unlike `char::is_numeric` which also accepts ²/Ⅻ.
pub fn is_nd_digit(c: char) -> bool {
    let cp = c as u32;
    ND_RANGES
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                std::cmp::Ordering::Greater
            } else if cp > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Python `re.I` character class `[A-Z0-9]` membership (includes the 4 Unicode special folds).
pub fn is_rei_upper_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, 'ſ' | 'ı' | 'K' | 'İ')
}

/// Python `re.I` `[a-z0-9]` membership.
pub fn is_rei_lower_alnum(c: char) -> bool {
    is_rei_upper_alnum(c)
}

pub fn is_py_word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// Python `urllib.parse.unquote` (UTF-8 with replacement, `+` preserved).
pub fn py_unquote(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// Python truthiness of a JSON value.
pub fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python `str(value)` for JSON scalars.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Python `int(value)` (returns None on failure).
pub fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i)
            } else {
                n.as_f64().map(|f| f as i64)
            }
        }
        Value::String(s) => s.trim_matches(is_py_ws).parse::<i64>().ok(),
        _ => None,
    }
}

pub fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim_matches(is_py_ws).parse::<f64>().ok(),
        _ => None,
    }
}

/// Apply a regex replacement while emulating fixed lookbehind/lookahead predicates.
///
/// On boundary rejection the search cursor advances by one character from the rejected
/// match start so nested/overlapping matches remain discoverable, matching Python `re.sub`.
pub fn replace_bounded<L, R>(
    re: &Regex,
    text: &str,
    left_ok: L,
    right_ok: R,
    replacement: &str,
) -> String
where
    L: Fn(Option<char>) -> bool,
    R: Fn(&str) -> bool,
{
    replace_bounded_with(re, text, left_ok, right_ok, |m| {
        let _ = m;
        replacement.to_string()
    })
}

pub fn replace_bounded_with<L, R, F>(
    re: &Regex,
    text: &str,
    left_ok: L,
    right_ok: R,
    mut repl: F,
) -> String
where
    L: Fn(Option<char>) -> bool,
    R: Fn(&str) -> bool,
    F: FnMut(&regex::Captures<'_>) -> String,
{
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(caps) = re.captures_at(text, search_pos) else {
            break;
        };
        let whole = caps.get(0).expect("group 0 always present");
        let (s, e) = (whole.start(), whole.end());
        let left = prev_char(text, s);
        let after = &text[e..];
        if left_ok(left) && right_ok(after) {
            out.push_str(&text[copied..s]);
            out.push_str(&repl(&caps));
            copied = e;
            search_pos = if e > s { e } else { next_boundary(text, e) };
        } else {
            search_pos = next_boundary(text, s);
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// First match range satisfying boundary predicates (searching from `from`).
pub fn find_bounded<L, R>(
    re: &Regex,
    text: &str,
    from: usize,
    left_ok: L,
    right_ok: R,
) -> Option<(usize, usize)>
where
    L: Fn(Option<char>) -> bool,
    R: Fn(&str) -> bool,
{
    let mut pos = from;
    while pos <= text.len() {
        let m = re.find_at(text, pos)?;
        if left_ok(prev_char(text, m.start())) && right_ok(&text[m.end()..]) {
            return Some((m.start(), m.end()));
        }
        pos = next_boundary(text, m.start());
    }
    None
}

/// Like `replace_bounded`, but uses optional named marker groups `lb` / `la` for
/// lookbehind/lookahead positions inside a match that consumes adjacent characters.
pub fn replace_marked<L, R, F>(
    re: &Regex,
    text: &str,
    left_ok: L,
    right_ok: R,
    mut repl: F,
) -> String
where
    L: Fn(Option<char>) -> bool,
    R: Fn(&str) -> bool,
    F: FnMut(&regex::Captures<'_>) -> String,
{
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(caps) = re.captures_at(text, search_pos) else {
            break;
        };
        let whole = caps.get(0).expect("group 0 always present");
        let (s, e) = (whole.start(), whole.end());
        let lb_pos = caps.name("lb").map_or(s, |m| m.start());
        let la_pos = caps.name("la").map_or(e, |m| m.end());
        let after_la = &text[la_pos..];
        if left_ok(prev_char(text, lb_pos)) && right_ok(after_la) {
            out.push_str(&text[copied..s]);
            out.push_str(&repl(&caps));
            copied = e;
            search_pos = if e > s { e } else { next_boundary(text, e) };
        } else {
            search_pos = next_boundary(text, s);
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Full-string match check (Python `re.fullmatch`).
pub fn is_full_match(re: &Regex, text: &str) -> bool {
    re.find(text)
        .is_some_and(|m| m.start() == 0 && m.end() == text.len())
}

/// Flexible non-overlapping substitution: closure returns `Some(replacement)` to accept
/// a candidate match or `None` to reject it (advancing search one char from match start).
pub fn replace_filtered<F>(re: &Regex, text: &str, mut f: F) -> String
where
    F: FnMut(&str, &regex::Captures<'_>) -> Option<String>,
{
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(caps) = re.captures_at(text, search_pos) else {
            break;
        };
        let whole = caps.get(0).expect("group 0 always present");
        let (s, e) = (whole.start(), whole.end());
        match f(text, &caps) {
            Some(rep) => {
                out.push_str(&text[copied..s]);
                out.push_str(&rep);
                copied = e;
                search_pos = if e > s { e } else { next_boundary(text, e) };
            }
            None => {
                search_pos = next_boundary(text, s);
            }
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Bounded thread-safe cache for per-key compiled regex sets.
pub struct BoundedRegexCache<T> {
    inner: std::sync::Mutex<std::collections::BTreeMap<String, std::sync::Arc<T>>>,
    cap: usize,
}

impl<T> BoundedRegexCache<T> {
    pub const fn new(cap: usize) -> Self {
        Self {
            inner: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            cap,
        }
    }

    pub fn get_or_build(&self, key: &str, build: impl FnOnce(&str) -> T) -> std::sync::Arc<T> {
        if let Ok(map) = self.inner.lock()
            && let Some(v) = map.get(key)
        {
            return std::sync::Arc::clone(v);
        }
        let built = std::sync::Arc::new(build(key));
        if let Ok(mut map) = self.inner.lock() {
            if map.len() >= self.cap {
                map.clear();
            }
            map.insert(key.to_string(), std::sync::Arc::clone(&built));
        }
        built
    }
}

/// Iterate matches left-to-right (non-overlapping after accepted matches), checking
/// boundary predicates on each candidate and advancing one char on rejection.
pub fn for_each_bounded_match<L, R, F>(re: &Regex, text: &str, left_ok: L, right_ok: R, mut f: F)
where
    L: Fn(Option<char>) -> bool,
    R: Fn(&str) -> bool,
    F: FnMut(&regex::Captures<'_>),
{
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(caps) = re.captures_at(text, search_pos) else {
            break;
        };
        let whole = caps.get(0).expect("group 0 always present");
        let (s, e) = (whole.start(), whole.end());
        if left_ok(prev_char(text, s)) && right_ok(&text[e..]) {
            f(&caps);
            search_pos = if e > s { e } else { next_boundary(text, e) };
        } else {
            search_pos = next_boundary(text, s);
        }
    }
}

/// Python `re.sub(r"[_\s]+", "-", s.strip().upper())`.
pub fn prefix_dash_key(raw: &str) -> String {
    let up = py_trim(raw).to_uppercase();
    let mut out = String::with_capacity(up.len());
    let mut sep = false;
    for c in up.chars() {
        if c == '_' || is_py_ws(c) {
            if !sep {
                out.push('-');
                sep = true;
            }
        } else {
            out.push(c);
            sep = false;
        }
    }
    out
}

pub static QUOTED_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]+)""#).unwrap());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nd_vs_numeric() {
        assert!(is_nd_digit('１'));
        assert!(is_nd_digit('١'));
        assert!(!is_nd_digit('²'));
        assert!(!is_nd_digit('Ⅻ'));
        assert!(is_py_ws('\u{1c}'));
        assert!(!is_py_ws('\u{200b}'));
    }

    #[test]
    fn dash_key_collapses() {
        assert_eq!(prefix_dash_key("  fc2 ppv_123 "), "FC2-PPV-123");
    }
}
