//! Shared static regexes and thresholds (`app/search/forum_title/patterns.py`).

use regex::Regex;
use std::sync::LazyLock;

pub static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\x{1c}-\x{1f}]+").unwrap());
pub static WS_NICK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s\x{1c}-\x{1f}　·・]").unwrap());

pub const BARE_EDGE_STRIP: &str = " .·・-–—_/|";

pub static FORUM_GENERIC_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\A(?:一本道|加勒比|东京热|東京熱|パコパコママ|人妻斩|人妻斬|果冻传媒|星空传媒|蜜桃传媒|香蕉视频|麻豆传媒|天美传媒|杏吧传媒|爱豆传媒|愛豆傳媒|扣扣传媒|猫爪影像|精东影业|起点传媒|色控传媒|性视界传媒|大象传媒|萝莉社|蘿莉社|91制片厂|皇家华人|兔子先生|绝对领域|亚洲无码|亞洲無碼|日本无码|日本無碼|有码|无码|素人|中文字幕)\z",
    )
    .unwrap()
});

pub static FORUM_PACK_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:黑客最新發[布佈]|最新發布\d+部|合集打包|共\d+部|打包合集|汇总|合集更新至|作品合集|系列合集|\d+\s*部合集|二楼彩蛋|计\s*\d+\s*部|橙子整理|截止[A-Z]{2,15}[-_]?\d+|含单体\s*\+\s*共演|DMM原档|MOODYZ\s*DIVA|\d+(?:\.\d+)?\s*TB(?:\s*/\s*\d+\s*V)?|\d{2,}\s*V\s*/\s*\d+(?:\.\d+)?\s*(?:TB|GB|G)\b)",
    )
    .unwrap()
});

pub static FORUM_META_ZH_JUNK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:含单体|含單體|单体\s*[+＋]|單體\s*[+＋]|共演\s*[+＋]\s*写真|写真\s*[+＋]\s*共演|共演\s*[+＋]\s*寫真|寫真\s*[+＋]\s*共演|(?:竖版|橫版|横版|竖版)\s*[+＋/|丨].*(?:原档|原檔|封面)|(?:原档|原檔|封面)\s*[+＋/|丨].*(?:竖版|橫版|横版)|日亚封面|日亞封面|(?:截止|整理至?)\s*[A-Za-z0-9]|合集更新至|作品合集|合集打包|打包合集|共演\s*[+＋].{0,12}写真|写真.{0,12}共演\s*[+＋])",
    )
    .unwrap()
});

pub const META_SHELL_FAKE_LEN: usize = 28;
pub const META_SHELL_CLEAN_LEN: usize = 28;
pub const META_SHELL_SCORE_LEN: usize = 28;
