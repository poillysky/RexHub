//! Main Chinese forum title cleaning (`app/search/forum_title/clean.py`).

use regex::Regex;
use std::sync::LazyLock;

use super::actors::strip_trailing_actor_name;
use super::china::strip_china_studio_and_code;
use super::codes::{apply_needle_mid_bare_paren, needle_clean_res, strip_code_tokens};
use super::fake::is_fake_forum_title;
use super::patterns::{
    FORUM_GENERIC_ONLY_RE, FORUM_META_ZH_JUNK_RE, FORUM_PACK_NOISE_RE, META_SHELL_CLEAN_LEN, WS_RE,
};
use super::shells::strip_ai_resolution_noise;
use super::titles::prefer_chinese_segment;
use crate::pyutil::{is_full_match, next_char, py_char_len, py_trim, replace_marked};

static MP4_SLASH_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[【\[]\s*(?:MP4|MKV|AVI|ISO)\s*/\s*[^】\]]{1,20}[】\]]\s*").unwrap()
});
static LEADING_4K_BOOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\A4K(?:60(?:fps)?)?增强[\s\-–—_]*").unwrap());
static GENERIC_PREFIX_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\A[A-Z]{2,15}[-_ ]?\d{2,5}[A-Z]?\s*[-_:：.]?\s*").unwrap());
static BOARD_DATE_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[A-Z]{1,6}\d{0,4}\s+[A-Za-z]{0,4}\d{5,10}").unwrap());
static META_TAIL_BROKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[【\[]\s*(?:\d+\s*V\s*/\s*)?\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?[\d\s./V分帧幀KkUuHhDdPp]*[】\]]?\s*$").unwrap()
});
static META_TAIL_V_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[【\[]\s*\d+\s*V\s*/\s*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?[\w\s./分帧幀]*[】\]]?\s*$",
    )
    .unwrap()
});
static SHORT_CJK_TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\u4e00-\u9fff]{2,3}\z").unwrap());
static NO_CODE_NEW_PAREN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)（\s*无码新片\s*）|\(\s*无码新片\s*\)").unwrap());
static TRAILING_BANG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[！!]+\s*$").unwrap());
static TRAILING_PUNCT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[、,，\s/｜|。．.\-_:：]+$").unwrap());
static LEADING_PUNCT_CLEAN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\s\-_:：.]+").unwrap());
static EMOJI_EPISODE_ORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:[\u{2600}-\u{27BF}\u{1F300}-\u{1FAFF}❤♥♡⭐✨]+)\s*[-–—]?\d{1,2}[\s　.\-、:：)·）]*(?P<la>)",
    )
    .unwrap()
});
static LEADING_EPISODE_ORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[-–—]?[1-9](?P<after_digit>)[\s\x{1c}-\x{1f}　.\-、:：)·）]*(?P<la>)").unwrap()
});
static LEADING_ZONE_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\A(?:[（(]\s*)?(?:无码|有码|無碼|有碼)(?:\s*[）)])?[\s\-–—_]*").unwrap()
});
static RES_P_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\s\-–—_]*\d{3,4}\s*[Pp]?\s*(?:高清|蓝光|藍光)?版?\s*$").unwrap()
});
static VERSION_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:(?:无码|有码|無碼|有碼)?(?:破解|听译|聽譯|修正){1,3}(?:字幕|中字)?版?|(?:无码|有码|無碼|有碼)(?:流出|字幕|中字)版?|(?:破解|听译|聽譯|修正)(?:字幕|中字)?版?)\s*$",
    )
    .unwrap()
});
static FORUM_BOARD_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A[\s\x{1c}-\x{1f}　]*[【\[](?:BT(?:种子|種子|/磁力|/磁链|/磁力链接|/磁力鏈接)?|",
        r"磁链|磁力(?:链接|鏈接)?|今日新番|有码|无码|素人|",
        r"高清中文字幕|中文字幕|破解|合集|打包|自转|自购|自扒|转载|自译中字|",
        r"AI\s*画质修复|AI\s*畫质修复|画质修复|畫质修复|",
        r"(?:原汁原味\+?)?(?:AI\s*)?(?:增强|加強|畫质增强|画质增强|無碼增强|无码增强)",
        r"(?:4K|4k|60(?:fps|幀|帧)?)?(?:[丨+/]?(?:ED2K|115(?:网盘|sha1)?|磁力|磁链|4K(?:60(?:FPS|fps)?)?)){0,4}|",
        r"4K(?:60(?:fps|幀|帧)?)?(?:画质|畫质|无码|無碼)?(?:增强|加強)?(?:[丨+/]?(?:ED2K|115(?:网盘|sha1)?)){0,3}|",
        r"115(?:网盘|ED2K|sha1)?)[】\]]\s*[:：]?\s*",
    ))
    .unwrap()
});
static FORUM_BRACKET_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)[【\[]\s*(?:",
        r"AI\s*破解(?:版)?|破解(?:版)?|无码(?:流出|破解|新片)?|有码|",
        r"中文字幕|字幕版|听译(?:修正)?版?|修正版|完整版|自译中字|",
        r"高清|蓝光(?:版)?|藍光(?:版)?|蓝光iso底版|4K|UHD|1080[Pp]|720[Pp]|HD|FHD|",
        r"无修正|中字|繁中|简中|",
        r"BT(?:种子|種子|/磁力|/磁链|/磁力链接|/磁力鏈接)?|磁链|磁力(?:链接|鏈接)?|",
        r"自转|自购|自扒|转载|",
        r"AI\s*画质修复|AI\s*畫质修复|画质修复|畫质修复|",
        r"(?:原汁原味\+?)?(?:AI\s*)?(?:增强|加強|畫质增强|画质增强|無碼增强|无码增强)",
        r"(?:4K|4k|60(?:fps|幀|帧)?)?(?:[丨+/]?(?:ED2K|115(?:网盘|sha1)?|磁力|磁链|4K(?:60(?:FPS|fps)?)?)){0,4}|",
        r"4K(?:60(?:fps|幀|帧)?)?(?:画质|畫质|无码|無碼)?(?:增强|加強)?(?:[丨+/]?(?:ED2K|115(?:网盘|sha1)?)){0,3}|",
        r"115(?:网盘|ED2K|sha1)?",
        r")\s*[】\]]\s*[:：]?",
    ))
    .unwrap()
});
static FORUM_MEDIA_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)[\s\x{1c}-\x{1f}　]*[（(【\[]?\s*(?:",
        r"蓝光(?:光盘|碟|版)?|藍光(?:光碟|版)?|ブルーレイ(?:ディスク)?|",
        r"Blu-?ray|BD|DVD|4K|UHD|1080[Pp]|720[Pp]|HD|高清|",
        r"無碼流出|无码(?:流出|破解)?|有码|破解(?:版)?|AI\s*破解(?:版)?|",
        r"中文字幕|字幕版|听译(?:修正)?版?|修正版|完整版|中字|繁中|简中",
        r")\s*[）)】\]]?\s*$",
    ))
    .unwrap()
});
static FORUM_SIZE_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\s\x{1c}-\x{1f}　]*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?\s*$").unwrap()
});
static FORUM_DATE_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[\s\x{1c}-\x{1f}　]*(?:20\d{6}|20\d{2}[-/.]\d{1,2}[-/.]\d{1,2}|\d{1,2}/\d{1,2})\s*[★☆*]?\s*").unwrap()
});
static FORUM_ACTOR_AGE_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\u4e00-\u9fffA-Za-z·・\s　]{2,20}\d{2}\s*歳\s*\z").unwrap());
static FORUM_BROKEN_BRACKET_TAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[【\[][^】\]]{0,20}$").unwrap());
static FORUM_EMPTY_PAREN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[（(]\s*[）)]|[（(]\s*(?:果冻传媒|星空传媒|蜜桃传媒|麻豆传媒|香蕉视频)\s*[）)]")
        .unwrap()
});
static ORPHAN_LEADING_PAREN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[）)\s\x{1c}-\x{1f}　]+").unwrap());
static LEADING_DATE_PAREN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[（(]\s*(?:20\d{6}|20\d{2}[-/.]\d{1,2}[-/.]\d{1,2})\s*[）)][\s\x{1c}-\x{1f}　]*")
        .unwrap()
});
static LEADING_BRAND_ORPHAN_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A[A-Za-z0-9\u4e00-\u9fff·・\s\x{1c}-\x{1f}　]{1,28}[）)]\s*[（(]\s*(?:20\d{6}|20\d{2}[-/.]\d{1,2}[-/.]\d{1,2})\s*[）)][\s\x{1c}-\x{1f}　]*",
    )
    .unwrap()
});
static FORUM_LEADING_HD_SIZE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:[【\[]\s*磁\s*力\s*[】\]]\s*)?",
        r"[【\[]\s*(?:HD(?:版)?|FHD|FHDC|4K|UHD|BT|磁力|磁链)\s*",
        r"(?:[/丨|]\s*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?)?\s*[】\]]\s*",
    ))
    .unwrap()
});
static FORUM_LEADING_REGION_QUALITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\A(?:",
        r"(?:亚洲无码|亞洲無碼|日本无码|日本無碼|国产无码|國產無碼|欧美无码|歐美無碼)",
        r"|[【\[]\s*(?:FHDC|FHD|HD|4K|UHD|BT(?:\s*磁力)?|磁力|磁链)\s*[】\]]",
        r"|［\s*(?:BT(?:\s*磁力)?|磁力|磁链|FHDC|FHD)\s*］",
        r")[\s\x{1c}-\x{1f}　\-–—_:：]*",
    ))
    .unwrap()
});
static FORUM_BROKEN_META_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[【\[]\s*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?(?:\s*/\s*\d+\s*V)?(?:\s*/\s*\d+\s*(?:分|分钟|分鐘))?[^】\]]*$",
    )
    .unwrap()
});
static FORUM_TECH_SLASH_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[【\[][^】\]]{0,60}?(?:ED2K|115|破解|调色|轉码|转码|H\.?265|H\.?264|Lada|自整理|自购|增强|加強|磁力|磁链|BT种子|CPU)[^】\]]{0,60}?[】\]]\s*",
    )
    .unwrap()
});
static FORUM_STAR_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[★☆].*?[★☆]").unwrap());
static FORUM_INLINE_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)[【\[]\s*(?:",
        r"BT(?:种子|種子|/种子|/種子|/磁力|/磁链|/磁力链接|/磁力鏈接)?|磁链|磁力(?:链接|鏈接)?|今日新番|有码|无码|素人|",
        r"高清中文字幕|中文字幕|字幕(?:版)?|破解(?:版)?|合集|打包|",
        r"自购|自扒|自转|转载|首发|独家|分享|福利|自译中字|",
        r"AI\s*破解(?:版)?|无码(?:流出|破解|新片)?|无修正|",
        r"AI\s*画质修复|AI\s*畫质修复|画质修复|畫质修复|",
        r"Topaz(?:\s*AI)?(?:\s*\d{3,4}[Pp]?)?|",
        r"最新素人无码|日本素人|最新素人|",
        r"高清|蓝光(?:版)?|藍光(?:版)?|蓝光iso底版|Blu-?ray|BD|DVD|",
        r"HD版|MP4|MKV|",
        r"4K|UHD|1080[Pp]|720[Pp]|HD|FHD|",
        r"听译(?:修正)?版?|修正版|完整版|中字|繁中|简中|",
        r"(?:原汁原味\+?)?(?:AI\s*)?(?:增强|加強|畫质增强|画质增强|無碼增强|无码增强)",
        r"(?:4K|4k|60(?:fps|幀|帧)?)?(?:[丨+/]?(?:ED2K|115(?:网盘|sha1)?|磁力|磁链|4K(?:60(?:FPS|fps)?)?)){0,4}|",
        r"4K(?:60(?:fps|幀|帧)?)?(?:无码|無碼)?(?:增强|加強)?(?:[丨+/]?(?:ED2K|115(?:网盘|sha1)?)){0,3}|",
        r"115(?:网盘|ED2K|sha1)?",
        r")\s*[】\]]\s*[:：]?",
    ))
    .unwrap()
});
static FORUM_ORPHAN_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\A(?:[+\-]?\s*)?(?:增强|加強|AI\s*增强|AI\s*加強|4K(?:60(?:fps)?)?增强)[丨+/]?(?:ED2K|115)?[】\]]?\s*").unwrap()
});
static FORUM_TECH_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[【\[][^】\]]{0,40}(?:\d+(?:\.\d+)?\s*(?:GB|MB|G)|4K|60(?:fps|幀|帧)|MKV|MP4|ISO)[^】\]]{0,40}[】\]]\s*$",
    )
    .unwrap()
});
static FORUM_META_TAIL_BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[【\[]\s*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?(?:\s*/\s*\d+\s*V)?(?:\s*/\s*\d+\s*分)?(?:\s*/\s*(?:4K|UHD|1080[Pp]|720[Pp]|HD|FHD))?\s*[】\]]\s*$",
    )
    .unwrap()
});
static FORUM_META_TAIL_BRACKET_ALT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[【\[]\s*\d+\s*V\s*/\s*\d+(?:\.\d+)?\s*(?:GB|MB|G|M)(?:B)?\s*[】\]]\s*$")
        .unwrap()
});
static FORUM_SOURCE_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\A[\s\x{1c}-\x{1f}　]*(?:自购|自扒|自转|转载|首发|独家|福利|分享|最新(?:发布|發佈|上架|资源|資源|放送|投稿|出品))[\s:：\-–—]*",
    )
    .unwrap()
});
static FORUM_FILE_EXT_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\s.]*\.(?:mp4|mkv|avi|wmv|mov|ts|m2ts|rar|zip|7z|iso)\s*$").unwrap()
});
static FORUM_RES_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[\s_]*\d{3,4}\s*[xX×]\s*\d{3,4}(?:\s*[（(]?\s*(?:1080|720|2160|4K|UHD)?[Pp]?[^）)]{0,20}[）)]?)?\s*$",
    )
    .unwrap()
});
static FORUM_DASH_QUALITY_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\s\-–—_]+(?:1080[Pp]?|720[Pp]?|2160[Pp]?|4K|UHD|HD|FHD|MP4|MKV|AVI)\s*$")
        .unwrap()
});
static FORUM_LEADING_QUALITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\A(?:1080[Pp]?|720[Pp]?|2160[Pp]?|4K|UHD|HD|FHD|MP4|MKV|AVI)[\s\-–—_]+")
        .unwrap()
});
static FORUM_LEADING_PUNCT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\s\x{1c}-\x{1f}\-–—_·・:：.]+").unwrap());

fn trim_sub(re: &Regex, s: &str) -> String {
    py_trim(&re.replace_all(s, "")).to_string()
}

fn ws_trim_sub(re: &Regex, s: &str, replacement: &str) -> String {
    py_trim(&WS_RE.replace_all(&re.replace_all(s, replacement), " ")).to_string()
}

fn is_cjk_or_quote(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c) || matches!(c, '《' | '「' | '『')
}

fn apply_leading_episode_only(t: &str) -> String {
    crate::pyutil::replace_filtered(&LEADING_EPISODE_ORD_RE, t, |text, caps| {
        let after_digit = caps.name("after_digit").unwrap().start();
        let forbidden = "0123456789岁歲天日号號期禁届屆部集章篇制片製片";
        if next_char(text, after_digit).is_some_and(|c| forbidden.contains(c)) {
            return None;
        }
        let la = caps.name("la").unwrap().end();
        if next_char(text, la).is_some_and(is_cjk_or_quote) {
            Some(String::new())
        } else {
            None
        }
    })
}

fn apply_emoji_episode_only(t: &str) -> String {
    replace_marked(
        &EMOJI_EPISODE_ORD_RE,
        t,
        |_| true,
        |after| next_char(after, 0).is_some_and(is_cjk_or_quote),
        |_| " ".to_string(),
    )
}

fn strip_orphan_meta_prefix(t: &str) -> String {
    let mut s = py_trim(t).to_string();
    if s.is_empty() {
        return s;
    }
    for _ in 0..6 {
        let mut nxt = LEADING_BRAND_ORPHAN_DATE_RE
            .replace_all(&s, "")
            .into_owned();
        nxt = ORPHAN_LEADING_PAREN_RE.replace_all(&nxt, "").into_owned();
        nxt = LEADING_DATE_PAREN_RE.replace_all(&nxt, "").into_owned();
        nxt = FORUM_EMPTY_PAREN_RE.replace_all(&nxt, " ").into_owned();
        nxt = FORUM_DATE_PREFIX_RE.replace_all(&nxt, "").into_owned();
        nxt = py_trim(&WS_RE.replace_all(&nxt, " ")).to_string();
        if nxt == s {
            break;
        }
        s = nxt;
    }
    s
}

fn strip_inline_forum_tags(t: &str) -> String {
    let mut cur = t.to_string();
    for _ in 0..6 {
        let nxt = ws_trim_sub(&FORUM_INLINE_TAG_RE, &cur, " ");
        if nxt == cur {
            break;
        }
        cur = nxt;
    }
    cur
}

/// `clean_forum_zh_title(raw, code, actors, allow_weak)` (`actors=None` does not strip actors).
pub fn clean_forum_zh_title(
    raw: &str,
    code: &str,
    actors: Option<&[String]>,
    allow_weak: bool,
) -> String {
    let mut t = py_trim(raw).to_string();
    if t.is_empty() {
        return String::new();
    }
    t = py_trim(&WS_RE.replace_all(&t, " ")).to_string();
    let needle = py_trim(code).to_uppercase();
    let raw_keep = t.clone();

    if FORUM_PACK_NOISE_RE.is_match(&t) && !allow_weak {
        return String::new();
    }

    for _ in 0..3 {
        let nxt = trim_sub(&FORUM_LEADING_HD_SIZE_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }
    for _ in 0..4 {
        let nxt = trim_sub(&FORUM_LEADING_REGION_QUALITY_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }
    t = strip_ai_resolution_noise(&t);
    for _ in 0..4 {
        let nxt = ws_trim_sub(&FORUM_TECH_SLASH_TAG_RE, &t, " ");
        if nxt == t {
            break;
        }
        t = nxt;
    }
    t = ws_trim_sub(&MP4_SLASH_TAG_RE, &t, " ");

    for _ in 0..4 {
        let nxt = trim_sub(&FORUM_BOARD_TAG_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }

    t = strip_inline_forum_tags(&t);
    for _ in 0..3 {
        let nxt = trim_sub(&FORUM_ORPHAN_TAG_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }
    t = trim_sub(&LEADING_4K_BOOST_RE, &t);

    for _ in 0..3 {
        let nxt = trim_sub(&FORUM_SOURCE_PREFIX_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }

    t = strip_china_studio_and_code(&t, &needle);
    t = strip_code_tokens(&t, &needle);
    t = strip_orphan_meta_prefix(&t);

    for _ in 0..2 {
        let lead_stripped = py_trim(&apply_leading_episode_only(&t)).to_string();
        let emoji_sub = apply_emoji_episode_only(&lead_stripped);
        let nxt = py_trim(&WS_RE.replace_all(&emoji_sub, " ")).to_string();
        if nxt == t {
            break;
        }
        t = nxt;
    }

    t = py_trim(&WS_RE.replace_all(&FORUM_STAR_NOISE_RE.replace_all(&t, " "), " ")).to_string();
    let lead_stripped = py_trim(&apply_leading_episode_only(&t)).to_string();
    let emoji_sub = apply_emoji_episode_only(&lead_stripped);
    t = py_trim(&WS_RE.replace_all(&emoji_sub, " ")).to_string();
    t = py_trim(&FORUM_DATE_PREFIX_RE.replace_all(&t, "")).to_string();
    t = FORUM_EMPTY_PAREN_RE.replace_all(&t, " ").into_owned();
    t = strip_orphan_meta_prefix(&t);
    t = py_trim(&WS_RE.replace_all(&t, " ")).to_string();

    if !needle.is_empty() {
        let res = needle_clean_res(&needle);
        t = trim_sub(&res.lead, &t);
        t = trim_sub(&GENERIC_PREFIX_CODE_RE, &t);
        t = apply_needle_mid_bare_paren(&t, &res);
        t = replace_bounded_board_date(&t);
        t = py_trim(&WS_RE.replace_all(&t, " ")).to_string();
    }

    for _ in 0..4 {
        let nxt = ws_trim_sub(&FORUM_BRACKET_NOISE_RE, &t, " ");
        if nxt == t {
            break;
        }
        t = nxt;
    }

    t = trim_sub(&FORUM_SIZE_TAIL_RE, &t);
    for _ in 0..3 {
        let nxt = trim_sub(
            &FORUM_META_TAIL_BRACKET_ALT_RE,
            &trim_sub(&FORUM_META_TAIL_BRACKET_RE, &t),
        );
        if nxt == t {
            break;
        }
        t = nxt;
    }
    t = trim_sub(&META_TAIL_BROKEN_RE, &t);
    t = trim_sub(&META_TAIL_V_RE, &t);

    for _ in 0..4 {
        let nxt = trim_sub(&FORUM_MEDIA_SUFFIX_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }

    t = trim_sub(&LEADING_ZONE_STRIP_RE, &t);
    t = trim_sub(&FORUM_FILE_EXT_TAIL_RE, &t);
    t = trim_sub(&FORUM_DASH_QUALITY_TAIL_RE, &t);
    t = trim_sub(&FORUM_RES_TAIL_RE, &t);
    t = trim_sub(&RES_P_TAIL_RE, &t);
    t = trim_sub(&FORUM_TECH_TAIL_RE, &t);
    t = trim_sub(&FORUM_BROKEN_META_TAIL_RE, &t);
    t = trim_sub(&TRAILING_BANG_RE, &t);
    for _ in 0..3 {
        let nxt = trim_sub(&FORUM_LEADING_QUALITY_RE, &t);
        if nxt == t {
            break;
        }
        t = nxt;
    }

    t = trim_sub(&VERSION_TAIL_RE, &t);
    t = trim_sub(&NO_CODE_NEW_PAREN_RE, &t);

    let empty_actors: &[String] = &[];
    t = strip_trailing_actor_name(&t, actors.unwrap_or(empty_actors));

    t = prefer_chinese_segment(&t);

    t = trim_sub(&TRAILING_PUNCT_RE, &t);
    t = trim_sub(&LEADING_PUNCT_CLEAN_RE, &t);
    t = trim_sub(&FORUM_LEADING_PUNCT_RE, &t);
    t = py_trim(&apply_leading_episode_only(&t)).to_string();
    t = strip_orphan_meta_prefix(&t);
    t = strip_inline_forum_tags(&t);

    if py_char_len(&t) > 100 {
        let truncated: String = t.chars().take(100).collect();
        t = crate::pyutil::py_trim_end(&truncated).to_string();
    }
    if !needle.is_empty() && t.to_uppercase() == needle {
        return String::new();
    }
    if is_full_match(&FORUM_GENERIC_ONLY_RE, &t) && !allow_weak {
        return String::new();
    }
    if is_full_match(&FORUM_ACTOR_AGE_ONLY_RE, &t) && !allow_weak {
        return String::new();
    }
    t = trim_sub(&FORUM_BROKEN_BRACKET_TAIL_RE, &t);
    if !t.is_empty() && FORUM_META_ZH_JUNK_RE.is_match(&t) && py_char_len(&t) < META_SHELL_CLEAN_LEN
    {
        return String::new();
    }
    if py_char_len(&t) < 4 {
        if is_full_match(&SHORT_CJK_TITLE_RE, &t) {
            if is_fake_forum_title(&t, &needle) {
                return String::new();
            }
            return t;
        }
        if allow_weak {
            let mut weak = py_trim(&WS_RE.replace_all(&raw_keep, " ")).to_string();
            if !needle.is_empty() {
                weak = py_trim(&needle_clean_res(&needle).lead.replace_all(&weak, "")).to_string();
            }
            weak = strip_inline_forum_tags(&weak);
            weak = weak.chars().take(80).collect::<String>();
            weak = py_trim(&weak).to_string();
            if !weak.is_empty()
                && weak.to_uppercase() != needle
                && !is_fake_forum_title(&weak, &needle)
            {
                return weak;
            }
        }
        return String::new();
    }
    if is_fake_forum_title(&t, &needle) {
        return String::new();
    }
    t
}

fn replace_bounded_board_date(t: &str) -> String {
    crate::pyutil::replace_bounded(
        &BOARD_DATE_CODE_RE,
        t,
        |prev| prev.is_none_or(|c| c != '_' && !c.is_alphanumeric()),
        |after| {
            after
                .chars()
                .next()
                .is_none_or(|c| c != '_' && !c.is_alphanumeric())
        },
        " ",
    )
}
