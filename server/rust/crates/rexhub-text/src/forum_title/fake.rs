//! Fake title shell detection (`app/search/forum_title/fake.py`).

use regex::Regex;
use std::sync::LazyLock;

use super::codes::{needle_ext_is_full_match, strip_code_tokens};
use super::patterns::{
    BARE_EDGE_STRIP, FORUM_GENERIC_ONLY_RE, FORUM_META_ZH_JUNK_RE, FORUM_PACK_NOISE_RE,
    META_SHELL_FAKE_LEN, WS_NICK_RE, WS_RE,
};
use super::shells::is_ai_resolution_shell;
use crate::pyutil::{is_full_match, py_char_len, py_trim};

static COMPACT_SEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s\x{1c}-\x{1f}_\-]+").unwrap());
static SHORT_KANA_FULL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\u3040-\u30ff\u31f0-\u31ffー·・\s\x{1c}-\x{1f}　]{1,10}").unwrap()
});
static CODE_MEDIA_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[A-Z0-9]{2,12}[\s\-_]?0*\d{1,6}(?:\s*(?:MP4|MKV|AVI|FHD|HD|4K|UHD))?").unwrap()
});
static CLIP_SHELL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s\x{1c}-\x{1f}\-–—])(?:4K(?:60)?\s*)?修复片段|修復片段|剪辑片段|合集片段|C-4K修复片段|片段\s*\d+\s*$",
    )
    .unwrap()
});
static CLIP_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:剪辑片段|修复片段|修復片段)").unwrap());
static PACK_EXTRA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:橙子整理|含单体|DMM原档|截止\s*$|合集更新至|作品合集|系列合集|-999汇总|汇总【)",
    )
    .unwrap()
});
static TB_PACK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\d+(?:\.\d+)?\s*TB\s*/|\d{2,}\s*V\s*/\s*\d|【\s*\d+(?:\.\d+)?\s*TB)")
        .unwrap()
});
static MAGNET_SHELL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:磁力链接无资源|补个有资源的链接|论坛上有另一个帖子的磁力|只有磁力|无种子|死链)")
        .unwrap()
});
static MAGNET_CODE_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:【?\s*(?:磁力|磁链|BT)[^】\]]{0,12}】?\s*)+[A-Z0-9][A-Z0-9\-_ ]{2,20}(?:\s*【?\s*(?:FHD|HD|4K|MP4)[^】\]]{0,8}】?)?",
    )
    .unwrap()
});
static MEDIA_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:MP4|MKV|AVI|ISO|FHD|HD|4K|UHD|1080[Pp]|720[Pp]|2160[Pp])(?:\s*/\s*\S+)?")
        .unwrap()
});
static CJK_KANA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\u4e00-\u9fff\u3040-\u30ff]").unwrap());
static BARE_META_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:亚洲无码|亞洲無碼|日本无码|日本無碼|【[^】]{0,40}】|\[[^\]]{0,40}\]|\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?|\d+\s*V|\d+\s*分|[FHDC4KUhdPp]+)",
    )
    .unwrap()
});
static CODE_NEAR_CUTOFF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z]{2,}\s*-?\s*\d{2,}").unwrap());

pub fn is_short_kana_nick(title: &str) -> bool {
    let s = py_trim(title);
    if s.is_empty() || !is_full_match(&SHORT_KANA_FULL_RE, s) {
        return false;
    }
    let core = WS_NICK_RE.replace_all(s, "");
    let len = py_char_len(&core);
    (1..=6).contains(&len)
}

pub fn is_fake_forum_title_fast(title: &str, code: &str) -> bool {
    let t = py_trim(title);
    if t.is_empty() {
        return true;
    }
    let needle = py_trim(code).to_uppercase();
    let compact = COMPACT_SEP_RE.replace_all(t, "").to_uppercase();
    let needle_compact = if needle.is_empty() {
        String::new()
    } else {
        COMPACT_SEP_RE.replace_all(&needle, "").into_owned()
    };
    if !needle_compact.is_empty()
        && (compact == needle_compact
            || compact == format!("{needle_compact}MP4")
            || compact == format!("{needle_compact}MKV")
            || compact == format!("{needle_compact}AVI")
            || compact == format!("{needle_compact}FHD")
            || compact == format!("{needle_compact}HD")
            || compact == format!("{needle_compact}4K"))
    {
        return true;
    }
    if is_full_match(&CODE_MEDIA_ONLY_RE, t) {
        return true;
    }
    if !needle.is_empty() && needle_ext_is_full_match(&needle, t) {
        return true;
    }
    if CLIP_SHELL_RE.is_match(t) || is_full_match(&CLIP_ONLY_RE, t) {
        return true;
    }
    if FORUM_PACK_NOISE_RE.is_match(t) || PACK_EXTRA_RE.is_match(t) {
        return true;
    }
    let t_len = py_char_len(t);
    if FORUM_META_ZH_JUNK_RE.is_match(t)
        && (t_len < META_SHELL_FAKE_LEN
            || t.matches('+').count() >= 2
            || t.matches('＋').count() >= 2)
    {
        return true;
    }
    if t.contains("截止") && CODE_NEAR_CUTOFF_RE.is_match(t) {
        return true;
    }
    if TB_PACK_RE.is_match(t) {
        return true;
    }
    if MAGNET_SHELL_RE.is_match(t) || is_full_match(&MAGNET_CODE_ONLY_RE, t) {
        return true;
    }
    if is_full_match(&MEDIA_ONLY_RE, t) || is_full_match(&FORUM_GENERIC_ONLY_RE, t) {
        return true;
    }
    if t_len < 2 {
        return true;
    }
    if t_len <= 3 && !CJK_KANA_RE.is_match(t) {
        return true;
    }
    if is_short_kana_nick(t) {
        return true;
    }
    false
}

pub fn is_fake_forum_title(title: &str, code: &str) -> bool {
    let t = py_trim(title);
    if t.is_empty() {
        return true;
    }
    if is_fake_forum_title_fast(t, code) {
        return true;
    }
    let needle = py_trim(code).to_uppercase();
    if is_ai_resolution_shell(t, &needle) {
        return true;
    }
    let bare = BARE_META_STRIP_RE.replace_all(t, " ");
    let bare = strip_code_tokens(&bare, code);
    let bare_collapsed = WS_RE.replace_all(&bare, " ");
    let bare_trimmed = bare_collapsed.trim_matches(|c: char| BARE_EDGE_STRIP.contains(c));
    py_char_len(bare_trimmed) < 2
}
