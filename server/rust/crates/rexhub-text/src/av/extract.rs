//! Extract canonical codes from text for a maker prefix (`app/search/av/extract.py`).

use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use super::code_read::{CodeReadProfile, resolve_code_read, seed_range_to};
use super::parse::western_yyyy;
use super::prefixes::{
    china_prefix_set, date6_prefix_labels, prefix_key, resolve_maker_shape, western_key,
};
use crate::pyutil::{for_each_bounded_match, is_rei_upper_alnum, py_trim};

fn extract_fc2(upper: &str, want_ppv: bool, out: &mut BTreeSet<String>) {
    if want_ppv {
        static PPV: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)FC2[-_\s]?PPV[-_\s]?(\d{5,10})").unwrap());
        for m in PPV.captures_iter(upper) {
            out.insert(format!("FC2-PPV-{}", &m[1]));
        }
        return;
    }
    static HAS_PPV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)FC2[-_\s]?PPV").unwrap());
    if HAS_PPV.is_match(upper) {
        return;
    }
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)FC2([-_\s]?)(\d{5,10})").unwrap());
    for_each_bounded_match(
        &PLAIN,
        upper,
        |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        |caps| {
            out.insert(format!("FC2-{}", &caps[2]));
        },
    );
}

fn extract_date6(upper: &str, prefix: &str, out: &mut BTreeSet<String>) {
    let pk = prefix_key(prefix);
    let wk = western_key(prefix);
    let labels = date6_prefix_labels();
    let label = labels
        .get(&pk)
        .or_else(|| labels.get(&wk))
        .cloned()
        .unwrap_or_else(|| pk.clone());

    if upper.contains(&pk) || upper.contains(&wk) || upper.contains(&label) {
        static BARE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(\d{6})[-_](\d{2,3})").unwrap());
        for_each_bounded_match(
            &BARE,
            upper,
            |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c)),
            |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
            |caps| {
                out.insert(format!("{label}-{}-{}", &caps[1], &caps[2]));
            },
        );
    }
    let re = Regex::new(&format!(
        r"(?i){}[-_\s]?(\d{{6}})[-_](\d{{2,3}})",
        regex::escape(&pk)
    ))
    .unwrap();
    for_each_bounded_match(
        &re,
        upper,
        |_| true,
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        |m| {
            out.insert(format!("{label}-{}-{}", &m[1], &m[2]));
        },
    );
}

fn extract_alnum_id(upper: &str, prefix: &str, out: &mut BTreeSet<String>) {
    let p = prefix_key(prefix);
    let re = Regex::new(&format!(
        r"(?i){}[-_\s]?([A-Z]{{0,12}}\d[A-Z0-9]{{0,20}})",
        regex::escape(&p)
    ))
    .unwrap();
    for_each_bounded_match(
        &re,
        upper,
        |_| true,
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        |caps| {
            let ident = caps[1].to_uppercase();
            if !ident.bytes().any(|b| b.is_ascii_digit()) || ident.chars().count() < 3 {
                return;
            }
            out.insert(format!("{p}-{ident}"));
        },
    );
}

fn extract_western(upper: &str, prefix: &str, out: &mut BTreeSet<String>) {
    let key = western_key(prefix);
    let esc = regex::escape(&key);
    let re1 = Regex::new(&format!(
        r"(?i){esc}[._\-\s]?(19\d{{2}}|20\d{{2}})[._\-](\d{{2}})[._\-](\d{{2}})"
    ))
    .unwrap();
    for_each_bounded_match(
        &re1,
        upper,
        |_| true,
        |after| !after.chars().next().is_some_and(|c| c.is_ascii_digit()),
        |m| {
            out.insert(format!("{key}.{}.{}.{}", &m[1], &m[2], &m[3]));
        },
    );

    let re2 = Regex::new(&format!(
        r"(?i){esc}[._\-\s]?(\d{{2}})[._\-](\d{{2}})[._\-](\d{{2}})"
    ))
    .unwrap();
    for_each_bounded_match(
        &re2,
        upper,
        |_| true,
        |after| !after.chars().next().is_some_and(|c| c.is_ascii_digit()),
        |m| {
            if &m[1] == "19" || &m[1] == "20" {
                return;
            }
            let yyyy = western_yyyy(&m[1]);
            out.insert(format!("{key}.{yyyy}.{}.{}", &m[2], &m[3]));
        },
    );

    static TAIL_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[._\-]?\d").unwrap());
    let re3 = Regex::new(&format!(
        r"(?i){esc}[._\-\s]?(19\d{{2}}|20\d{{2}})[._\-](\d{{2}})"
    ))
    .unwrap();
    for_each_bounded_match(
        &re3,
        upper,
        |_| true,
        |after| !TAIL_DIGIT.is_match(after),
        |m| {
            out.insert(format!("{key}.{}.{}", &m[1], &m[2]));
        },
    );

    let re4 = Regex::new(&format!(r"(?i){esc}[._\-\s]?(19\d{{2}}|20\d{{2}})")).unwrap();
    for_each_bounded_match(
        &re4,
        upper,
        |_| true,
        |after| !TAIL_DIGIT.is_match(after),
        |m| {
            out.insert(format!("{key}.{}", &m[1]));
        },
    );

    let re5 = Regex::new(&format!(r"(?i){esc}[._\-\s]?(\d{{6}})")).unwrap();
    for_each_bounded_match(
        &re5,
        upper,
        |_| true,
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        |m| {
            let num = &m[1];
            // `\d` 在 Rust regex 中匹配 Unicode 数字，不能按字节下标切片。
            let chars: Vec<char> = num.chars().collect();
            if chars.len() < 6 {
                return;
            }
            let y_s: String = chars[..2].iter().collect();
            let mo_s: String = chars[2..4].iter().collect();
            let d_s: String = chars[4..6].iter().collect();
            let yyyy = western_yyyy(&y_s);
            let mo: u32 = mo_s.parse().unwrap_or(0);
            let d: u32 = d_s.parse().unwrap_or(0);
            if (1..=12).contains(&mo) && (1..=31).contains(&d) {
                out.insert(format!("{key}.{yyyy}.{mo_s}.{d_s}"));
            }
        },
    );
}

static UNIT_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\A(CM|MM|KG|MIN|FPS|MS)\z").unwrap());

fn measure_after_code(follow: &str) -> bool {
    // Regex: ^(?:\d{0,4})?(?:CM|MM|KG|MIN|FPS|秒|分|歳|才|P\b|K\b) with re.I
    let mut pos = 0usize;
    let mut count = 0usize;
    for ch in follow.chars() {
        if count < 4 && ch.is_ascii_digit() {
            pos += 1;
            count += 1;
        } else {
            break;
        }
    }
    let rest = &follow[pos..];
    let up = rest.to_ascii_uppercase();
    for kw in ["CM", "MM", "KG", "MIN", "FPS"] {
        if up.starts_with(kw) {
            return true;
        }
    }
    for kw in ["秒", "分", "歳", "才"] {
        if rest.starts_with(kw) {
            return true;
        }
    }
    if up.starts_with('P') || up.starts_with('K') {
        let first = rest.chars().next().unwrap_or(' ');
        let after = rest.get(first.len_utf8()..).unwrap_or("");
        let boundary_ok = after
            .chars()
            .next()
            .is_none_or(|c| c != '_' && !c.is_alphanumeric());
        if boundary_ok {
            return true;
        }
    }
    false
}

fn pad_for_extract(profile: &CodeReadProfile) -> usize {
    let pad = profile.pad;
    if pad > 0 { pad.clamp(1, 8) as usize } else { 3 }
}

pub fn clamp_std_code_digits(prefix: &str, raw_num: &str, following: &str) -> Option<String> {
    clamp_std_code_digits_with_profile(prefix, raw_num, following, None)
}

pub fn clamp_std_code_digits_with_profile(
    prefix: &str,
    raw_num: &str,
    following: &str,
    profile: Option<&CodeReadProfile>,
) -> Option<String> {
    if raw_num.len() < 2 || raw_num.len() > 6 || !raw_num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = raw_num.parse().ok()?;
    if n <= 0 {
        return None;
    }
    let default_prof;
    let prof = match profile {
        Some(p) => p,
        None => {
            default_prof = resolve_code_read(prefix);
            &default_prof
        }
    };
    let pad = pad_for_extract(prof);
    let cid_width = prof.cid_width;
    let leading_zero = prof.leading_zero.as_str();
    let measure_glue = prof.measure_glue;

    let zero_pad_hit = raw_num.starts_with('0')
        && (raw_num.len() > pad || (cid_width > 0 && raw_num.len() as i64 == cid_width));
    if zero_pad_hit {
        let (head, tail) = (
            raw_num.get(..pad).unwrap_or(raw_num),
            raw_num.get(pad..).unwrap_or(""),
        );
        let follow = format!("{tail}{following}");
        if measure_glue && measure_after_code(&follow) {
            return Some(head.to_string());
        }
        if leading_zero == "head" {
            return Some(head.to_string());
        }
        return Some(n.to_string());
    }
    if raw_num.len() <= pad {
        return Some(raw_num.to_string());
    }
    let (head, tail) = (
        raw_num.get(..pad).unwrap_or(raw_num),
        raw_num.get(pad..).unwrap_or(""),
    );
    let follow = format!("{tail}{following}");
    if measure_glue && measure_after_code(&follow) {
        return Some(head.to_string());
    }
    if measure_glue && raw_num.len() >= pad + 2 {
        let mut to = seed_range_to(prefix).unwrap_or(0);
        if let Some(max_serial) = prof.max_serial {
            to = if to <= 0 {
                max_serial
            } else {
                to.min(max_serial)
            };
        }
        let head_num: i64 = head.parse().unwrap_or(i64::MAX);
        if to <= 0 || head_num <= to {
            return Some(head.to_string());
        }
    }
    Some(raw_num.to_string())
}

fn extract_std(upper: &str, prefix: &str, out: &mut BTreeSet<String>) {
    let p = prefix_key(prefix);
    if p == "GACHI" || p == "GACHINCO" {
        static GACHI_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)GACHI(?:NCO)?[-_\s]?GACHI?(\d{3,5})").unwrap());
        for m in GACHI_RE.captures_iter(upper) {
            out.insert(format!("GACHI-{}", &m[1]));
        }
        if !out.is_empty() {
            return;
        }
    }
    let esc = regex::escape(&p);
    let china = china_prefix_set().contains(&p);
    if china {
        let re = Regex::new(&format!(
            r"(?i)(?:\d{{2,3}})?{esc}[-_\s]?(\d{{1,6}})(?:[-_\s]?(?:EP|E)[-_\s]?\d{{1,2}}|[-_]\d{{1,2}})?"
        ))
        .unwrap();
        for_each_bounded_match(
            &re,
            upper,
            |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c) && c != '-' && c != '_'),
            |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
            |m| {
                let raw_num = &m[1];
                if raw_num.len() > 6 || !raw_num.bytes().all(|b| b.is_ascii_digit()) {
                    return;
                }
                let n: i64 = raw_num.parse().unwrap_or(0);
                if n <= 0 {
                    return;
                }
                out.insert(format!("{p}-{raw_num}"));
            },
        );
        return;
    }
    let re = Regex::new(&format!(
        r"(?i)(?:\d{{2,3}})?{esc}[-_\s]?(\d{{2,6}})([A-Z]{{1,2}})?"
    ))
    .unwrap();
    for_each_bounded_match(
        &re,
        upper,
        |prev| prev.is_none_or(|c| !is_rei_upper_alnum(c) && c != '-' && c != '_'),
        |after| after.chars().next().is_none_or(|c| !is_rei_upper_alnum(c)),
        |m| {
            let whole = m.get(0).unwrap();
            let raw_num = m[1].to_string();
            let suf = m
                .get(2)
                .map(|x| x.as_str().to_uppercase())
                .unwrap_or_default();
            let unit = UNIT_SUFFIX_RE.is_match(&suf);
            let tail_after: String = upper[whole.end()..].chars().take(12).collect();
            let following = if unit {
                format!("{suf}{tail_after}")
            } else {
                tail_after
            };

            let n: i64 = raw_num.parse().unwrap_or(0);
            if matches!(n, 360 | 480 | 720 | 1080 | 1440 | 2160) {
                let mut fchars = following.chars();
                let first_p = fchars.next().is_some_and(|c| c.eq_ignore_ascii_case(&'P'));
                let second_ok = match fchars.next() {
                    None => true,
                    Some(c) => !(c.is_ascii_alphabetic() || matches!(c, 'ſ' | 'ı' | 'K' | 'İ')),
                };
                if (first_p && second_ok) || suf.eq_ignore_ascii_case("P") {
                    return;
                }
            }
            let Some(clamped) = clamp_std_code_digits(&p, &raw_num, &following) else {
                return;
            };
            if !suf.is_empty() && !unit && clamped.chars().count() == raw_num.chars().count() {
                out.insert(format!("{p}-{clamped}{suf}"));
            } else {
                out.insert(format!("{p}-{clamped}"));
            }
        },
    );
}

/// Extract canonical codes for `prefix` from filename/title blob (sorted, deduplicated).
pub fn extract_maker_codes(text: &str, prefix: &str) -> Vec<String> {
    let src = text;
    let p = py_trim(prefix);
    if src.is_empty() || p.is_empty() {
        return Vec::new();
    }
    let upper = src.to_uppercase();
    let shape = resolve_maker_shape(p);
    let mut out = BTreeSet::new();
    match shape {
        "fc2" => extract_fc2(&upper, false, &mut out),
        "fc2ppv" => extract_fc2(&upper, true, &mut out),
        "date6" => extract_date6(&upper, p, &mut out),
        "alnum_id" => extract_alnum_id(&upper, p, &mut out),
        "western_date" | "western_ep" => extract_western(&upper, p, &mut out),
        _ => extract_std(&upper, p, &mut out),
    }
    out.into_iter().collect()
}
