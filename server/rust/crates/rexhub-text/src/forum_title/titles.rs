//! Language detection and Chinese title preference (`forum_title/titles.py` +
//! `forum_seed.py::_looks_like_bare_actor_title` pure check).

use regex::Regex;
use std::sync::LazyLock;

use super::fake::{is_fake_forum_title, is_short_kana_nick};
use super::patterns::{FORUM_META_ZH_JUNK_RE, WS_NICK_RE};
use crate::pyutil::{is_full_match, is_py_ws, py_char_len, py_trim};

static KANA_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\u3040-\u30ff]").unwrap());
static CJK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\u4e00-\u9fff]").unwrap());
static KANA_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\u3040-\u30ff\u31f0-\u31ff]").unwrap());
static ZONE_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:无码|有码|無碼|有碼|中字|字幕|破解|增强|合集)").unwrap());
static PLUS_SLASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[+\u{ff0b}/｜|]").unwrap());
static PAREN_INNER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[（(]([^）)]{4,80})[）)]").unwrap());
static LEADING_KANA_LATIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\u3040-\u30ff\u31f0-\u31ffA-Za-z0-9\s\x{1c}-\x{1f}　·・]+").unwrap()
});
static EM_DASH_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[–—]\s*|\s+-\s+").unwrap());
static SHORT_ZH_FULL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\u4e00-\u9fff]{2,7}").unwrap());
static BODY_STRIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s\x{1c}-\x{1f}・･·‧\-–—:：|/／～~]").unwrap());

// Pure actor-name shape checks ported from app/search/forum_seed.py
static TITLE_CONTENT_HINT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[的了是与和在被把给跟對对]|[！!？?…—\-~～「」『』《》【】]|流出|盗撮|中出|解禁|专属|專屬|性交|性爱|诱惑|誘惑|毕业|卒業").unwrap()
});
static ACTOR_META_JUNK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\d+\s*歳|歳|結婚\d*|未婚|既婚|勤務|店員|看護師|介護|教師|学生|社員|ネイリスト|トレーナー|ダンサ|アパレル|クリニック|ナース|美容師|受付|秘書|主婦|人妻|軟派|初撮|ナンパ|連れ込み|ヤリ部屋|隠し撮り|素人|未知|不详|不詳|スペシャル|SPECIAL|BEST|ドキュメント|潮水|壯觀|壮观|プロフィール|プロファイル)",
    )
    .unwrap()
});
static TITLE_TAIL_JUNK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:传媒|视频|先生|工作室|系列|合集|性交|性爱|中出|解禁|专属|專屬|字幕|破解|无码|有码|增强|修复|片段|耐久|赛|賽|温泉|包场|志愿|女子|美少女|女教师|女教師|風俗嬢|ラウンジ嬢|グラドル|女優|女优|モニタリング|ベスト|コンプリート|前編|後編|后编|前编|総集編|総集编|エステ|サロン|回春|倶楽部|クラブ|ライブ|全部されたい|エロいこと|新人|専属|やまと|なでしこ|ラウンジ|アップ|作戦|解禁|ドキュメント|企画|記念|变化|変化|精子|濃厚|誘惑|抱擁|一緒|お風呂|幼い|頃|現役|女子大生|大生|未公開|公開|儿子|兒子|顔射|禁欲|トップ|彼女|私|僕|俺|自分|母子|総集|吐息|体温|呼吸|距離|空間|時間|覚悟|離婚|宝物|形見|屈辱|面接|母乳|友達|ミルク|密室|密着|筆おろし|おろし|癒し|軟派|ナンパ|連れ込み|ヤリ部屋|初撮|隠し撮り|ラグジュ|グラマラス|フェロモン|オトナ|悪い|食い物)",
    )
    .unwrap()
});
static ACTOR_PARTICLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[がをに][\u4e00-\u9fffぁ-んァ-ン]").unwrap());
static ACTOR_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(性交|性爱|中出|解禁|专属|專屬|字幕|腿こき|顔騎|笔おろし|気持ち|すぎる|おぼれる|むんむん|されたい|したい|射精|弄り|発蒸|蜜写|失神|悶絶|刺激)$").unwrap()
});
static ACTOR_SENTENCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(されたい|したい|してる|しましょう|しま$|ってよ|して$|で最高|を外|更新至|発蒸中|らしい$|たいらしい$|(?:せ|れ|め|て|す)る$)").unwrap()
});
static ACTOR_HONORIFIC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\u4e00-\u9fffぁ-んァ-ン]{1,8}(?:ちゃん|さん|くん)").unwrap());
static SHORT_KANA_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ぁ-んァ-ンヴー]{2,6}").unwrap());
static LONG_KATAKANA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ァ-ンヴー]{7,10}").unwrap());
static ASCII_ALNUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9]").unwrap());

fn is_actor_name(name: &str) -> bool {
    let n = name.trim_matches(|c: char| matches!(c, ' ' | '.' | '　' | '·' | '・'));
    let len = py_char_len(n);
    if n.is_empty() || !(2..=16).contains(&len) {
        return false;
    }
    let has_cjk = n.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    let has_kana = n.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c));
    if !(has_cjk || has_kana) || ASCII_ALNUM_RE.is_match(n) {
        return false;
    }
    if ACTOR_PARTICLE_RE.is_match(n)
        || ACTOR_META_JUNK_RE.is_match(n)
        || TITLE_TAIL_JUNK_RE.is_match(n)
    {
        return false;
    }
    if is_full_match(&ACTOR_HONORIFIC_RE, n) {
        return true;
    }
    if !n.contains('・') && !n.contains('·') && len > 8 {
        return false;
    }
    if ACTOR_SUFFIX_RE.is_match(n) || ACTOR_SENTENCE_RE.is_match(n) {
        return false;
    }
    if is_full_match(&SHORT_KANA_NAME_RE, n) {
        return true;
    }
    if is_full_match(&LONG_KATAKANA_RE, n) {
        return false;
    }
    let kana_n = n
        .chars()
        .filter(|c| ('\u{3040}'..='\u{30ff}').contains(c))
        .count();
    !(len >= 8 && kana_n >= 4 && !n.contains('・') && !n.contains('·'))
}

pub fn looks_like_bare_actor_title(t: &str) -> bool {
    let s = py_trim(t);
    let len = py_char_len(s);
    if s.is_empty() || !(2..=8).contains(&len) {
        return false;
    }
    if TITLE_CONTENT_HINT_RE.is_match(s) || s.chars().any(is_py_ws) {
        return false;
    }
    is_actor_name(s)
}

fn usable_zh(s: &str) -> bool {
    let s = py_trim(s);
    if !is_likely_chinese(s) {
        return false;
    }
    if is_full_match(&ZONE_ONLY_RE, s) || FORUM_META_ZH_JUNK_RE.is_match(s) {
        return false;
    }
    if looks_like_bare_actor_title(s) {
        return false;
    }
    let len = py_char_len(s);
    if len < 8 {
        return is_full_match(&SHORT_ZH_FULL_RE, s);
    }
    if len < 12 && PLUS_SLASH_RE.is_match(s) {
        return false;
    }
    true
}

pub fn prefer_chinese_segment(t: &str) -> String {
    let raw = py_trim(t);
    if raw.is_empty() {
        return String::new();
    }
    for m in PAREN_INNER_RE.captures_iter(raw) {
        let inner = py_trim(&m[1]);
        if usable_zh(inner) {
            return inner.to_string();
        }
    }
    if EM_DASH_SPLIT_RE.is_match(raw) {
        let parts: Vec<&str> = EM_DASH_SPLIT_RE.splitn(raw, 2).collect();
        let left = py_trim(parts.first().copied().unwrap_or(""));
        let right = py_trim(parts.get(1).copied().unwrap_or(""));
        if usable_zh(right) {
            return right.to_string();
        }
        for m in PAREN_INNER_RE.captures_iter(right) {
            let inner = py_trim(&m[1]);
            if usable_zh(inner) {
                return inner.to_string();
            }
        }
        let right_stripped = LEADING_KANA_LATIN_RE.replace(right, "");
        let right_stripped =
            right_stripped.trim_matches(|c: char| matches!(c, ' ' | '（' | '(' | ')' | '）'));
        if usable_zh(right_stripped) {
            return right_stripped.to_string();
        }
        if py_char_len(left) >= 4 {
            return left.to_string();
        }
    }
    if KANA_RE.is_match(raw) && CJK_RE.is_match(raw) {
        let zh_parts: Vec<&str> = raw
            .split(|c: char| is_py_ws(c) || c == '　')
            .filter(|p| !p.is_empty() && usable_zh(p))
            .collect();
        if !zh_parts.is_empty() {
            let joined = zh_parts.join(" ");
            if usable_zh(&joined) || is_likely_chinese(&joined) {
                return joined;
            }
        }
    }
    raw.to_string()
}

pub fn is_likely_chinese(title: &str) -> bool {
    let t = py_trim(title);
    if t.is_empty() || !CJK_RE.is_match(t) {
        return false;
    }
    let body = BODY_STRIP_RE.replace_all(t, "");
    if KANA_RE.is_match(&body) {
        return false;
    }
    let cjk = t
        .chars()
        .filter(|ch| ('\u{4e00}'..='\u{9fff}').contains(ch))
        .count();
    let len = py_char_len(t).max(1);
    !((cjk as f64) / (len as f64) < 0.35 && cjk < 8)
}

pub fn is_likely_japanese(title: &str) -> bool {
    let t = py_trim(title);
    if t.is_empty() || is_likely_chinese(t) {
        return false;
    }
    KANA_EXT_RE.is_match(t)
}

pub fn is_indexable_forum_title(title: &str, code: &str, assume_not_fake: bool) -> bool {
    let t = py_trim(title);
    if t.is_empty() {
        return false;
    }
    if !assume_not_fake && is_fake_forum_title(t, code) {
        return false;
    }
    if is_short_kana_nick(t) {
        return false;
    }
    if is_likely_chinese(t) {
        return true;
    }
    if is_likely_japanese(t) {
        let core = WS_NICK_RE.replace_all(t, "");
        return py_char_len(&core) >= 5;
    }
    CJK_RE.is_match(t) && py_char_len(t) >= 4
}
