//! AV code parsing (`app/search/av/parse.py`).

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use super::prefixes::{
    china_prefix_set, date6_prefix_labels, is_western_studio_prefix, prefix_key, prefix_shape_map,
    resolve_maker_shape, western_key,
};
use crate::pyutil::{is_nd_digit, is_py_ws, py_trim, py_trim_start};

pub const UNCENSORED_PREFIX_RE_STR: &str = r"^N\d{2,}";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedMakerCode {
    pub shape: String,
    pub canonical: String,
    pub parts: Vec<String>,
    pub prefix: String,
}

impl ParsedMakerCode {
    fn new(shape: &str, canonical: String, parts: Vec<String>, prefix: &str) -> Self {
        Self {
            shape: shape.to_string(),
            canonical,
            parts,
            prefix: prefix.to_string(),
        }
    }
}

/// Trim + normalize dash variants and fullwidth alphanumeric characters.
pub fn normalize_maker_code(keyword: &str) -> String {
    py_trim(keyword)
        .chars()
        .map(|c| {
            let o = c as u32;
            match c {
                '－' | '—' | '–' | '﹣' => '-',
                '\u{FF10}'..='\u{FF19}' | '\u{FF21}'..='\u{FF3A}' | '\u{FF41}'..='\u{FF5A}' => {
                    char::from_u32(o - 0xFEE0).unwrap_or(c)
                }
                _ => c,
            }
        })
        .collect()
}

pub fn maker_code_parts(code: &str) -> Vec<String> {
    let raw = normalize_maker_code(code).to_uppercase();
    let spaced: Vec<String> = raw
        .split(|c: char| c == '-' || c == '_' || c == '.' || is_py_ws(c))
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    if spaced.len() >= 2 {
        return spaced;
    }
    let piece = spaced.first().map(String::as_str).unwrap_or(raw.as_str());
    if piece.is_empty() {
        return Vec::new();
    }
    if piece.chars().all(is_nd_digit) {
        return vec![piece.to_string()];
    }
    static GLUED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A([A-Z]{2,20})(\d{2,10})\z").unwrap());
    if let Some(m) = GLUED.captures(piece) {
        return vec![m[1].to_string(), m[2].to_string()];
    }
    vec![piece.to_string()]
}

fn parse_fc2(u: &str) -> Option<ParsedMakerCode> {
    static PPV: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AFC2[-_\s.]?PPV[-_\s.]?(\d{5,10})\z").unwrap());
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AFC2([-_\s.]?)(\d{5,10})\z").unwrap());
    static PPV_LOOKAHEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A[-_\s.]?PPV").unwrap());
    if let Some(m) = PPV.captures(u) {
        return Some(ParsedMakerCode::new(
            "fc2ppv",
            format!("FC2-PPV-{}", &m[1]),
            vec!["FC2".into(), "PPV".into(), m[1].to_string()],
            "FC2PPV",
        ));
    }
    if let Some(m) = PLAIN.captures(u)
        && !PPV_LOOKAHEAD.is_match(&u[3..])
    {
        let num = m[2].to_string();
        return Some(ParsedMakerCode::new(
            "fc2",
            format!("FC2-{num}"),
            vec!["FC2".into(), num],
            "FC2",
        ));
    }
    None
}

fn parse_date6(u: &str) -> Option<ParsedMakerCode> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\A([A-Z0-9]{2,20})[-_\s.]?(\d{6})[-_\s.](\d{2,3})(?:[-_\s.]?[A-Z]{0,2})?\z",
        )
        .unwrap()
    });
    let m = RE.captures(u)?;
    let pk = prefix_key(&m[1]);
    let wk = western_key(&m[1]);
    let labels = date6_prefix_labels();
    let label = labels
        .get(&pk)
        .or_else(|| labels.get(&wk))
        .cloned()
        .unwrap_or_else(|| pk.clone());
    let label_known = labels.values().any(|v| *v == label);
    if prefix_shape_map().get(&pk).map(String::as_str) == Some("date6") || label_known {
        return Some(ParsedMakerCode::new(
            "date6",
            format!("{label}-{}-{}", &m[2], &m[3]),
            vec![label.clone(), m[2].to_string(), m[3].to_string()],
            &label,
        ));
    }
    None
}

fn parse_alnum(u: &str) -> Option<ParsedMakerCode> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A([HC]0930|H4610)[-_\s.]?([A-Z0-9]{3,24})\z").unwrap());
    let m = RE.captures(u)?;
    let prefix = m[1].to_uppercase();
    let ident = m[2].to_uppercase();
    Some(ParsedMakerCode::new(
        "alnum_id",
        format!("{prefix}-{ident}"),
        vec![prefix.clone(), ident],
        &prefix,
    ))
}

fn parse_tokyohot(u: &str) -> Option<ParsedMakerCode> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\ATOKYO[-_\s]?HOT[-_\s.]?N?(\d{3,5})\z").unwrap());
    let m = RE.captures(u)?;
    let body = format!("N{}", &m[1]);
    Some(ParsedMakerCode::new(
        "fixed_std",
        format!("TOKYOHOT-{body}"),
        vec!["TOKYOHOT".into(), body],
        "TOKYOHOT",
    ))
}

fn parse_mesubuta(u: &str) -> Option<ParsedMakerCode> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AMESUBUTA[-_\s.]?(\d{6})[-_\s.](\d{2,3})\z").unwrap());
    let m = RE.captures(u)?;
    let can = format!("MESUBUTA-{}-{}", &m[1], &m[2]);
    Some(ParsedMakerCode::new(
        "fixed_std",
        can,
        vec!["MESUBUTA".into(), m[1].to_string(), m[2].to_string()],
        "MESUBUTA",
    ))
}

fn parse_gachi(u: &str) -> Option<ParsedMakerCode> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\AGACHI(?:NCO)?[-_\s.]?(\d{3,5})\z").unwrap());
    let m = RE.captures(u)?;
    let can = format!("GACHI-{}", &m[1]);
    Some(ParsedMakerCode::new(
        "std",
        can,
        vec!["GACHI".into(), m[1].to_string()],
        "GACHI",
    ))
}

pub(crate) fn western_yyyy(yy_or_yyyy: &str) -> String {
    let s = py_trim(yy_or_yyyy);
    let b = s.as_bytes();
    if b.len() == 4
        && (s.starts_with("19") || s.starts_with("20"))
        && b[2..].iter().all(u8::is_ascii_digit)
    {
        return s.to_string();
    }
    if b.len() == 2 && b.iter().all(u8::is_ascii_digit) {
        return format!("20{s}");
    }
    s.to_string()
}

fn parse_western(u: &str) -> Option<ParsedMakerCode> {
    static YMD4: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A([A-Z]{2,24})[._\-\s]?(19\d{2}|20\d{2})[._\-](\d{2})[._\-](\d{2})\z")
            .unwrap()
    });
    static YMD2: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A([A-Z]{2,24})[._\-\s]?(\d{2})[._\-](\d{2})[._\-](\d{2})\z").unwrap()
    });
    static YMD6: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A([A-Z]{2,24})[-_\s.](\d{6})\z").unwrap());
    static YM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A([A-Z]{2,24})[._\-\s]?(19\d{2}|20\d{2})[._\-](\d{2})\z").unwrap()
    });
    static YEAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\A([A-Z]{2,24})[._\-\s]?(19\d{2}|20\d{2})\z").unwrap());

    if let Some(m) = YMD4.captures(u)
        && is_western_studio_prefix(&m[1])
    {
        let key = western_key(&m[1]);
        let can = format!("{key}.{}.{}.{}", &m[2], &m[3], &m[4]);
        return Some(ParsedMakerCode::new(
            "western_date",
            can,
            vec![key.clone(), m[2].into(), m[3].into(), m[4].into()],
            &key,
        ));
    }
    if let Some(m) = YMD2.captures(u)
        && is_western_studio_prefix(&m[1])
    {
        let y = &m[2];
        if y != "19" && y != "20" {
            let key = western_key(&m[1]);
            let yyyy = western_yyyy(y);
            let can = format!("{key}.{yyyy}.{}.{}", &m[3], &m[4]);
            return Some(ParsedMakerCode::new(
                "western_date",
                can,
                vec![key.clone(), yyyy, m[3].into(), m[4].into()],
                &key,
            ));
        }
        return None;
    }
    if let Some(m) = YMD6.captures(u)
        && is_western_studio_prefix(&m[1])
    {
        let key = western_key(&m[1]);
        let ymd = &m[2];
        // `\d` 在 Rust regex 中匹配 Unicode 数字，不能按字节下标切片。
        let chars: Vec<char> = ymd.chars().collect();
        if chars.len() < 6 {
            return None;
        }
        let y_s: String = chars[..2].iter().collect();
        let mo_s: String = chars[2..4].iter().collect();
        let d_s: String = chars[4..6].iter().collect();
        let yyyy = western_yyyy(&y_s);
        let can = format!("{key}.{yyyy}.{mo_s}.{d_s}");
        return Some(ParsedMakerCode::new(
            "western_date",
            can,
            vec![key.clone(), yyyy, mo_s, d_s],
            &key,
        ));
    }
    if let Some(m) = YM.captures(u)
        && is_western_studio_prefix(&m[1])
    {
        let key = western_key(&m[1]);
        let can = format!("{key}.{}.{}", &m[2], &m[3]);
        return Some(ParsedMakerCode::new(
            "western_ym",
            can,
            vec![key.clone(), m[2].into(), m[3].into()],
            &key,
        ));
    }
    if let Some(m) = YEAR.captures(u)
        && is_western_studio_prefix(&m[1])
    {
        let key = western_key(&m[1]);
        let can = format!("{key}.{}", &m[2]);
        return Some(ParsedMakerCode::new(
            "western_year",
            can,
            vec![key.clone(), m[2].into()],
            &key,
        ));
    }
    None
}

fn parse_std(u: &str) -> Option<ParsedMakerCode> {
    static EP_TAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)[-_\s.](?:EP|E)[-_\s.]?\d{1,2}$").unwrap());
    static VOL_TAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^([A-Z0-9]+[-_\s.]\d{2,10})[-_\s.]\d{1,2}$").unwrap());
    static STD_FULL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\A(?:(\d{2,3}))?([A-Z]{2,20})[-_\s.]?(\d{2,10})(?:[-_\s.]?([A-Z0-9]{1,6}))?\z",
        )
        .unwrap()
    });

    let mut t = EP_TAIL.replace(u, "").into_owned();
    t = VOL_TAIL.replace(&t, "${1}").into_owned();
    let m = STD_FULL.captures(&t)?;
    let leading = py_trim_start(m.get(1).map_or("", |x| x.as_str())).to_string();
    let letters = m[2].to_uppercase();
    let num = m[3].to_string();
    let mut prefix = letters.clone();
    if !leading.is_empty() {
        let combined = format!("{leading}{letters}");
        if china_prefix_set().contains(&combined) {
            prefix = combined;
        }
    }
    let shape = resolve_maker_shape(&prefix);
    if matches!(shape, "fc2" | "fc2ppv" | "date6" | "alnum_id") {
        return None;
    }
    Some(ParsedMakerCode::new(
        "std",
        format!("{prefix}-{num}"),
        vec![prefix.clone(), num],
        &prefix,
    ))
}

pub fn parse_maker_code(keyword: &str) -> Option<ParsedMakerCode> {
    let raw = normalize_maker_code(keyword);
    if raw.is_empty() || raw.chars().count() > 48 {
        return None;
    }
    let u = raw.to_uppercase();
    parse_fc2(&u)
        .or_else(|| parse_alnum(&u))
        .or_else(|| parse_date6(&u))
        .or_else(|| parse_tokyohot(&u))
        .or_else(|| parse_mesubuta(&u))
        .or_else(|| parse_gachi(&u))
        .or_else(|| parse_western(&u))
        .or_else(|| parse_std(&u))
}

pub fn is_av_code_keyword(keyword: &str) -> bool {
    parse_maker_code(keyword).is_some()
}

pub fn is_uncensored_maker_code(keyword: &str) -> bool {
    if let Some(parsed) = parse_maker_code(keyword)
        && matches!(
            parsed.shape.as_str(),
            "fc2" | "fc2ppv" | "date6" | "alnum_id"
        )
    {
        return true;
    }
    let u = normalize_maker_code(keyword);
    if !u.starts_with('N') {
        return false;
    }
    let rest = &u[1..];
    rest.chars().take_while(|c| is_nd_digit(*c)).count() >= 2
}
