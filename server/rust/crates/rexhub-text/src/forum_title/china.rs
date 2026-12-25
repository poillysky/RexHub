//! China studio brand stripping (`app/search/forum_title/china.py`).

use regex::Regex;
use std::sync::LazyLock;

use super::codes::strip_code_tokens;
use crate::pyutil::{is_py_word, py_trim, replace_bounded};

static CHINA_91_FANS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*x?\s*91\s*fans?").unwrap());
static CHINA_PRODUCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A(?:最新)?(?:出品|上映)[\s\x{1c}-\x{1f}　\-–—_]*").unwrap());
static CHINA_STUDIO_BRAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:麻豆(?:传媒|傳媒)(?:映画|最新(?:出品|上映))?|果冻(?:传媒|傳媒)(?:最新出品)?|星空(?:无限|無限)?(?:传媒|傳媒)|蜜桃影像(?:传媒|傳媒)?|蜜桃(?:传媒|傳媒)|天美(?:传媒|傳媒)|杏吧(?:传媒|傳媒)|香蕉(?:视频|視頻|传媒|傳媒|秀)|皇家华人|皇家華人|爱豆(?:传媒|傳媒)|愛豆(?:传媒|傳媒)|扣扣(?:传媒|傳媒)|猫爪(?:影像|传媒|傳媒)|精东影业|精東影業|起点(?:传媒|傳媒)|色控(?:传媒|傳媒)|性视界(?:传媒|傳媒)|大象(?:传媒|傳媒)|大像(?:传媒|傳媒)|萝莉社|蘿莉社|91制片厂|91製片廠)[\s\x{1c}-\x{1f}　\-–—_·・✨❤]*[）)]?",
    )
    .unwrap()
});
static CHINA_STUDIO_LEADING_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:绝对领域|絕對領域|性世界|焦点(?:传媒|傳媒)?|色控|兔子先生)[\s\x{1c}-\x{1f}　\-–—_·・✨❤]*")
        .unwrap()
});

pub fn strip_china_studio_and_code(t: &str, code: &str) -> String {
    let mut s = py_trim(t).to_string();
    if s.is_empty() {
        return s;
    }
    for _ in 0..4 {
        let m = CHINA_STUDIO_LEADING_ONLY_RE
            .find(&s)
            .or_else(|| CHINA_STUDIO_BRAND_RE.find(&s).filter(|m| m.start() == 0));
        let Some(m) = m else { break };
        s = py_trim(&s[m.end()..]).to_string();
    }
    s = CHINA_STUDIO_BRAND_RE.replace_all(&s, " ").into_owned();
    s = replace_bounded(
        &CHINA_91_FANS_RE,
        &s,
        |_| true,
        |after| after.chars().next().is_none_or(|c| !is_py_word(c)),
        " ",
    );
    s = py_trim(&CHINA_PRODUCE_RE.replace_all(&s, "")).to_string();
    strip_code_tokens(&s, code)
}
