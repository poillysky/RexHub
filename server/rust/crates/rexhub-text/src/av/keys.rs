//! Code keys and natural sort key (`app/search/av/keys.py`).

use regex::Regex;
use std::sync::LazyLock;

use super::parse::parse_maker_code;
use crate::pyutil::{is_nd_digit, py_trim, replace_bounded};

/// 统一番号键（pad=3 默认见 `std_code_key_default`）.
pub fn std_code_key(code: &str, pad: i32) -> String {
    static EP_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)-(?:EP|E)?\d{1,2}$").unwrap());
    static PAIR_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A([A-Z0-9]+)-(\d+)\z").unwrap());

    let mut raw = py_trim(code).to_uppercase().replace('_', "-");
    raw = replace_bounded(
        &EP_RE,
        &raw,
        |prev| prev.is_some_and(is_nd_digit),
        |_| true,
        "",
    );
    if let Some(parsed) = parse_maker_code(&raw) {
        match parsed.shape.as_str() {
            "western_date" | "western_ym" | "western_year" | "western_ep" | "fc2" | "fc2ppv"
            | "alnum_id" | "date6" | "fixed_std" => return parsed.canonical,
            "std" if !parsed.canonical.is_empty() => raw = parsed.canonical,
            _ => {}
        }
    }
    let Some(m) = PAIR_RE.captures(&raw) else {
        return raw;
    };
    let prefix = &m[1];
    let num_s = &m[2];
    let bare_trimmed = num_s.trim_start_matches('0');
    let bare = if bare_trimmed.is_empty() {
        "0"
    } else {
        bare_trimmed
    };
    let bare_len = bare.len();
    let num_len = num_s.len();
    let width = if pad <= 0 {
        num_len.max(bare_len)
    } else if num_len > bare_len {
        num_len
    } else {
        num_len.max((pad as usize).max(1))
    };
    format!("{prefix}-{bare:0>width$}", width = width)
}

pub fn std_code_key_default(code: &str) -> String {
    std_code_key(code, 3)
}

/// Natural sort key `(first_num, second_num, UPPERCASE_CODE)` (`code_sort_key`).
pub fn code_sort_key(code: &str) -> (u64, u64, String) {
    static NUMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
    let up = code.to_uppercase();
    let nums: Vec<u64> = NUMS
        .find_iter(&up)
        .map(|m| m.as_str().parse::<u64>().unwrap_or(u64::MAX))
        .take(2)
        .collect();
    let a = nums.first().copied().unwrap_or(0);
    let b = nums.get(1).copied().unwrap_or(0);
    (a, b, up)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_examples() {
        assert_eq!(std_code_key("SONE-15", 3), "SONE-015");
        assert_eq!(std_code_key("JD-150", 3), "JD-150");
        assert_eq!(std_code_key("MDSR-0002", 3), "MDSR-0002");
        assert_eq!(std_code_key("IPZZ-599C", 3), "IPZZ-599");
        assert_eq!(std_code_key("SONE-12-EP2", 3), "SONE-012");
        assert_eq!(code_sort_key("IPX-123"), (123, 0, "IPX-123".to_string()));
    }
}
