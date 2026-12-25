//! AI-enhancement / resolution / ED2K technical shells (`app/search/forum_title/shells.py`).

use regex::Regex;
use std::sync::LazyLock;

use super::china::strip_china_studio_and_code;
use super::patterns::{BARE_EDGE_STRIP, WS_RE};
use crate::pyutil::{
    is_py_ws, is_rei_upper_alnum, next_char, prev_char, py_char_len, py_trim, replace_filtered,
};

const BARE_EDGE: &str = BARE_EDGE_STRIP;

static AI_RES_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)",
        r"[【\[]\s*(?:AI\s*)?(?:增强|加強|画质|畫质|修复|修復)[^】\]]{0,24}[】\]]",
        r"|[【\[]\s*(?:ed2k|115(?:网盘|sha1)?|磁力|磁链|BT)[^】\]]{0,16}[】\]]",
        r"|[【\[]\s*(?:1080|720|2160|4K|UHD|FHD|HD)\s*[Pp]?[^】\]]{0,12}[】\]]",
        r"|[【\[]\s*\d+\s*V\s*/\s*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?[^】\]]{0,20}[】\]]",
        r"|(?P<lb4>)\d{3,4}\s*[xX×]\s*\d{3,4}(?P<la4>)",
        r"|[（(]\s*(?:1080|720|2160)\s*[Pp]?\s*(?:全高清|高清)?\s*[）)]",
        r"|(?:^|[\s\x{1c}-\x{1f}_/\-])(?:1080|720|2160)\s*[Pp]?(?:\s*全高清)?(?P<la6>)",
        r"|(?:^|[\s\x{1c}-\x{1f}_])(?:AI\s*)?(?:增强|加強|画质增强|畫质增强)(?P<la7>)",
    ))
    .unwrap()
});

static AI_SHELL_COMPACT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s\x{1c}-\x{1f}_./|·・\-–—:：]+").unwrap());
static AI_SHELL_TECH_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\A(?:ed2k|ai|mp4|mkv|avi|fhd|hd|4k|uhd|1080p?|720p?|2160p?)+\z").unwrap()
});

fn strip_ai_noise_once(s: &str) -> String {
    replace_filtered(&AI_RES_NOISE_RE, s, |text, caps| {
        if let Some(lb) = caps.name("lb4") {
            // Resolution branch: (?<![A-Za-z0-9])...(?! [A-Za-z0-9])
            let left_ok = prev_char(text, lb.start()).is_none_or(|c| !is_rei_upper_alnum(c));
            let la_end = caps.name("la4").map_or(0, |m| m.end());
            let right_ok = next_char(text, la_end).is_none_or(|c| !is_rei_upper_alnum(c));
            if !(left_ok && right_ok) {
                return None;
            }
        } else if let Some(la6) = caps.name("la6") {
            let ok = next_char(text, la6.end())
                .is_none_or(|c| is_py_ws(c) || matches!(c, '/' | '_' | '-'));
            if !ok {
                return None;
            }
        } else if let Some(la7) = caps.name("la7") {
            let ok = next_char(text, la7.end())
                .is_none_or(|c| is_py_ws(c) || matches!(c, '_' | '/' | '【' | '['));
            if !ok {
                return None;
            }
        }
        Some(" ".to_string())
    })
}

pub fn strip_ai_resolution_noise(t: &str) -> String {
    let mut s = py_trim(t).to_string();
    if s.is_empty() {
        return s;
    }
    for _ in 0..5 {
        let nxt_ws = strip_ai_noise_once(&s);
        let nxt = WS_RE
            .replace_all(&nxt_ws, " ")
            .trim_matches(|c: char| BARE_EDGE.contains(c))
            .to_string();
        if nxt == s {
            break;
        }
        s = nxt;
    }
    s
}

pub fn is_ai_resolution_shell(title: &str, code: &str) -> bool {
    let s = strip_ai_resolution_noise(title);
    let s = strip_china_studio_and_code(&s, code);
    let s = AI_SHELL_COMPACT_RE.replace_all(&s, "");
    if s.is_empty() || py_char_len(&s) < 2 {
        return true;
    }
    AI_SHELL_TECH_ONLY_RE.is_match(&s)
}
