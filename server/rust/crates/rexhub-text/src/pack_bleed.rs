//! Pack-bleed / multi-resource alignment (`app/search/pack_bleed.py`).
//!
//! Parameters corresponding to Python `Any` list arguments (`ed2k_links`, `images`) take
//! `Option<&serde_json::Value>` so non-array inputs are handled with Python's exact semantics.

use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

use crate::av::{extract_maker_codes, normalize_maker_code, parse_maker_code};
use crate::pyutil::{
    is_nd_digit, is_py_ws, next_boundary, next_char, py_str, py_trim, py_truthy, py_unquote,
};

pub const MAX_PREVIEW_IMAGES: usize = 5;

const DISPLAY_DESCRIPTION_LABELS: [&str; 9] = [
    "资源名称",
    "影片名称",
    "资源大小",
    "出演女优",
    "资源类型",
    "是否有码",
    "有无水印",
    "资源数量",
    "解压密码",
];

const INVALID_IMAGE_MARKERS: [&str; 10] = [
    "filetype",
    "hrline",
    "smiley",
    "/static/image/common/",
    "static/image/",
    "avatar",
    "attachment/common/",
    "usergroup_icon",
    "groupicon",
    "favicon",
];

fn description_label_alias(label: &str) -> &str {
    match label {
        "有无第三方水印" => "有无水印",
        "影片容量" | "影片大小" | "文件大小" => "资源大小",
        "提取密码" | "资源密码" | "资源解压密码" => "解压密码",
        "影片名稱" | "作品名称" | "作品名稱" | "片名" => "影片名称",
        "資源名稱" | "资源名" => "资源名称",
        "女优名称" | "女优" | "女優" | "女優名" | "女优名" | "AV女优" | "AV女優" | "演员"
        | "主演" | "演出者" | "出演者" | "出演" | "表演者" | "艺人" | "演员姓名" => {
            "出演女优"
        }
        other => other,
    }
}

static MAKER_CODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\A|[^A-Za-z0-9])([A-Za-z]{2,15}[-_\s]?\d{2,8}|FC2[-_\s]?PPV[-_\s]?\d{5,10})",
    )
    .unwrap()
});
static ED2K_LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)ed2k://\|file\|([^|]+)\|(\d+)\|([A-Fa-f0-9]{32})\|").unwrap()
});
static MAGNET_HASH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)magnet:\?xt=urn:btih:([a-fA-F0-9]{40}|[a-zA-Z2-7]{32})").unwrap()
});
static IMAGE_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(jpe?g|png|gif|webp|bmp)(\?|#|$)").unwrap());
static FORUM_COVER_HOST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)sehuatang\.(net|org)|picdcd\.com|adipcd\.com|pkapic\.cc|imgccc\.com|11img\.com|yichkp\.com|ewrewej\.la|ymawv\.la|ldkms\.la|qpic\.ws|gdvdvb\.com|img906\.com|microsoftsa\.com|xunse\.pics|023pic3\.cc|pic26077\.cc|pic2607a\.cc|pic505hz\.cc|pid505st\.cc|djhdhs\.us",
    )
    .unwrap()
});
static UNRELIABLE_COVER_HOST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)dmm\.co\.jp|netcdn\.space|imagetwist\.com|gifyu\.com|imghost\.biz").unwrap()
});
static JACKET_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[/_\-]pl\.(jpe?g|png|webp)(\?|#|$)").unwrap());
static DESC_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A【([^】]+)】(.*)\z").unwrap());
static PACK_TITLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)BT种子|合集|黑客最新|\d+[\s\x{1c}-\x{1f}]*部|部1080|打包").unwrap()
});
static NETCDN_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A([A-Z]{2,15})[-_\s]?(\d{2,5})\z").unwrap());

pub fn format_size_gb(size: f64) -> String {
    if size.is_nan() || size <= 0.0 {
        return String::new();
    }
    format!("{:.2}GB", size / 1024.0 / 1024.0 / 1024.0)
}

pub fn is_public_download_link(link: Option<&str>) -> bool {
    let lower = py_trim(link.unwrap_or("")).to_lowercase();
    if lower.is_empty() || lower.starts_with("unavailable://") {
        return false;
    }
    if lower.starts_with("ed2k://") || lower.starts_with("magnet:") {
        return true;
    }
    lower.contains("115cdn.com/s/") || lower.contains("115.com/s/")
}

pub fn parse_ed2k_link(link: &str) -> Option<Value> {
    let caps = ED2K_LINK_RE.captures(link)?;
    let name = py_unquote(caps.get(1)?.as_str());
    let size: i64 = caps.get(2)?.as_str().parse().ok()?;
    let hash = caps.get(3)?.as_str().to_uppercase();
    Some(json!({
        "filename": name,
        "size": size,
        "hash": hash,
        "link": link,
    }))
}

pub fn parse_magnet_link(link: &str) -> Option<Value> {
    let raw = py_trim(link);
    let caps = MAGNET_HASH_RE.captures(raw)?;
    let raw_hash = caps.get(1)?.as_str();
    let info_hash = if raw_hash.chars().count() == 40 {
        raw_hash.to_uppercase()
    } else {
        raw_hash.to_string()
    };

    let query = raw.split_once('?').map(|(_, r)| r).unwrap_or("");
    let mut dn_first: Option<&str> = None;
    let mut xl_first: Option<&str> = None;
    for part in query.split('&') {
        if part.is_empty() || !part.contains('=') {
            continue;
        }
        let (k, v) = part.split_once('=').unwrap_or(("", ""));
        let key = py_unquote(k).to_lowercase();
        if key == "dn" && dn_first.is_none() {
            dn_first = Some(v);
        } else if key == "xl" && xl_first.is_none() {
            xl_first = Some(v);
        }
    }

    let mut out = serde_json::Map::new();
    out.insert("hash".to_string(), Value::String(info_hash));
    out.insert("link".to_string(), Value::String(raw.to_string()));
    if let Some(dn) = dn_first {
        let decoded = py_unquote(&dn.replace('+', " "));
        let name = py_trim(&decoded);
        if !name.is_empty() {
            out.insert("filename".to_string(), Value::String(name.to_string()));
        }
    }
    if let Some(xl) = xl_first
        && let Some(size) = py_parse_int(xl)
    {
        out.insert("size".to_string(), Value::Number(size.into()));
    }
    Some(Value::Object(out))
}

fn py_parse_int(s: &str) -> Option<i64> {
    let t = py_trim(s).replace('_', "");
    t.parse::<i64>().ok()
}

/// `normalize_ed2k_links(ed2k_links=None, fallback_link=None)`.
pub fn normalize_ed2k_links(
    ed2k_links: Option<&Value>,
    fallback_link: Option<&str>,
) -> Vec<String> {
    let raw: Vec<String> = if let Some(arr) = ed2k_links
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        arr.iter().filter(|x| py_truthy(x)).map(py_str).collect()
    } else if let Some(fb) = fallback_link.filter(|s| !s.is_empty()) {
        vec![fb.to_string()]
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for link in raw {
        let link = py_trim(&link);
        if link.is_empty() || seen.contains(link) {
            continue;
        }
        if !is_public_download_link(Some(link)) {
            continue;
        }
        seen.insert(link.to_string());
        out.push(link.to_string());
    }
    out
}

pub fn link_matches_hash(link: Option<&str>, hash: Option<&str>) -> bool {
    let h = py_trim(hash.unwrap_or("")).to_uppercase();
    if h.is_empty() {
        return true;
    }
    let raw = py_trim(link.unwrap_or(""));
    if raw.is_empty() {
        return false;
    }
    if let Some(ed2k) = parse_ed2k_link(raw)
        && let Some(hv) = ed2k.get("hash").and_then(Value::as_str)
    {
        return hv.to_uppercase() == h;
    }
    if let Some(m) = parse_magnet_link(raw)
        && let Some(hv) = m.get("hash").and_then(Value::as_str)
    {
        return hv.to_uppercase() == h;
    }
    true
}

fn link_hash_upper(link: &str) -> Option<String> {
    if let Some(ed2k) = parse_ed2k_link(link)
        && let Some(hv) = ed2k.get("hash").and_then(Value::as_str)
    {
        return Some(hv.to_uppercase());
    }
    if let Some(m) = parse_magnet_link(link)
        && let Some(hv) = m.get("hash").and_then(Value::as_str)
    {
        return Some(hv.to_uppercase());
    }
    None
}

pub fn distinct_download_hash_count(
    ed2k_links: Option<&Value>,
    fallback_link: Option<&str>,
) -> usize {
    let raw = normalize_ed2k_links(ed2k_links, fallback_link);
    let mut hashes: HashSet<String> = HashSet::new();
    for link in raw {
        if let Some(h) = link_hash_upper(&link) {
            hashes.insert(h);
        }
    }
    hashes.len()
}

fn push_download_link(link: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    if link.is_empty() || seen.contains(link) {
        return;
    }
    let low = link.to_lowercase();
    if !(is_public_download_link(Some(link)) || low.starts_with("unavailable://")) {
        return;
    }
    seen.insert(link.to_string());
    out.push(link.to_string());
}

fn _matched_download_names(links: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for link in links {
        let ed2k = parse_ed2k_link(link);
        let magnet = if ed2k.is_some() {
            None
        } else {
            parse_magnet_link(link)
        };
        let name = ed2k
            .as_ref()
            .and_then(|v| v.get("filename"))
            .and_then(Value::as_str)
            .or_else(|| {
                magnet
                    .as_ref()
                    .and_then(|v| v.get("filename"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        let name = py_trim(name);
        if !name.is_empty() {
            names.push(name.to_string());
        }
    }
    names
}

pub fn is_unsplit_multi_hash_row(
    hash_: Option<&str>,
    filename: Option<&str>,
    title: Option<&str>,
    ed2k_links: Option<&Value>,
    fallback_link: Option<&str>,
) -> bool {
    if distinct_download_hash_count(ed2k_links, fallback_link) <= 1 {
        return false;
    }
    let primary = py_trim(fallback_link.unwrap_or(""));
    let from_meta = normalize_ed2k_links(ed2k_links, None);
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if !primary.is_empty() {
        push_download_link(primary, &mut out, &mut seen);
    }
    for link in &from_meta {
        push_download_link(link, &mut out, &mut seen);
    }

    let h = py_trim(hash_.unwrap_or("")).to_uppercase();
    if h.is_empty() || out.is_empty() {
        return false;
    }
    let hashable: Vec<String> = out
        .iter()
        .filter(|l| link_hash_upper(l).is_some())
        .cloned()
        .collect();
    let matched: Vec<String> = hashable
        .iter()
        .filter(|l| link_matches_hash(Some(l), Some(&h)))
        .cloned()
        .collect();
    if matched.is_empty() || matched.len() >= hashable.len() {
        return false;
    }

    let fn_s = py_trim(filename.unwrap_or(""));
    let tit = py_trim(title.unwrap_or(""));
    if !tit.is_empty() && !fn_s.is_empty() && tit == fn_s {
        return true;
    }
    let matched_names = _matched_download_names(&matched);
    !fn_s.is_empty()
        && !matched_names.is_empty()
        && !matched_names.iter().any(|n| resource_names_align(fn_s, n))
}

#[allow(clippy::too_many_arguments)]
pub fn links_for_resource_hash(
    hash_: Option<&str>,
    ed2k_links: Option<&Value>,
    fallback_link: Option<&str>,
    filename: Option<&str>,
    title: Option<&str>,
    unsplit: Option<bool>,
) -> Vec<String> {
    let primary = py_trim(fallback_link.unwrap_or(""));
    let from_meta = normalize_ed2k_links(ed2k_links, None);

    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if !primary.is_empty() {
        push_download_link(primary, &mut out, &mut seen);
    }
    for link in &from_meta {
        push_download_link(link, &mut out, &mut seen);
    }
    if out.is_empty() && !primary.is_empty() {
        return vec![primary.to_string()];
    }

    let h = py_trim(hash_.unwrap_or("")).to_uppercase();
    if h.is_empty() {
        return out;
    }

    let mut matched: Vec<String> = Vec::new();
    let mut hashable_count = 0usize;
    for link in &out {
        match link_hash_upper(link) {
            Some(lh) => {
                hashable_count += 1;
                if lh == h {
                    matched.push(link.clone());
                }
            }
            None => continue,
        }
    }
    if hashable_count == 0 {
        return out;
    }

    if !matched.is_empty() {
        let u = unsplit.unwrap_or_else(|| {
            is_unsplit_multi_hash_row(hash_, filename, title, ed2k_links, fallback_link)
        });
        if u {
            return out;
        }
        return matched;
    }
    if !primary.is_empty() {
        vec![primary.to_string()]
    } else {
        Vec::new()
    }
}

fn description_pairs(text: &str) -> Vec<(String, String)> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut collected: Vec<(String, String)> = Vec::new();
    for raw_line in text.split('\n') {
        let line = py_trim(raw_line);
        let Some(caps) = DESC_LINE_RE.captures(line) else {
            continue;
        };
        let raw_label = py_trim(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
        if raw_label.is_empty() {
            continue;
        }
        let label = description_label_alias(raw_label).to_string();
        if seen.contains(&label) {
            continue;
        }
        let g2 = py_trim(caps.get(2).map(|m| m.as_str()).unwrap_or(""));
        let value = g2.trim_start_matches([':', '：']);
        if value.is_empty() {
            continue;
        }
        seen.insert(label.clone());
        collected.push((label, value.to_string()));
    }
    if collected.is_empty() {
        return Vec::new();
    }
    let mut known = Vec::new();
    let mut rest = Vec::new();
    for item in collected {
        if let Some(idx) = DISPLAY_DESCRIPTION_LABELS.iter().position(|&l| l == item.0) {
            known.push((idx, item));
        } else {
            rest.push(item);
        }
    }
    known.sort_by_key(|(i, _)| *i);
    let mut out: Vec<(String, String)> = known.into_iter().map(|(_, it)| it).collect();
    out.extend(rest);
    out
}

pub fn get_description_field(description: Option<&str>, label: &str) -> Option<String> {
    let text = py_trim(description.unwrap_or(""));
    if text.is_empty() {
        return None;
    }
    description_pairs(text)
        .into_iter()
        .find(|(found, _)| found == label)
        .map(|(_, value)| value)
}

pub fn first_maker_code_in(text: &str) -> Option<String> {
    let raw = normalize_maker_code(text);
    if raw.is_empty() {
        return None;
    }
    if let Some(whole) = parse_maker_code(&raw) {
        return Some(whole.canonical);
    }
    let mut pos = 0usize;
    while pos <= raw.len() {
        let Some(caps) = MAKER_CODE_RE.captures_at(&raw, pos) else {
            break;
        };
        let whole = caps.get(0).unwrap();
        let g1 = caps.get(1).unwrap();
        // Emulate negative lookahead (?![0-9]) after group 1.
        let next_ok = next_char(&raw, g1.end()).is_none_or(|c| !c.is_ascii_digit());
        if next_ok {
            if let Some(parsed) = parse_maker_code(g1.as_str()) {
                return Some(parsed.canonical);
            }
            pos = whole.end();
        } else {
            pos = next_boundary(&raw, whole.start());
        }
    }
    None
}

pub fn resource_names_align(a: &str, b: &str) -> bool {
    let ca = first_maker_code_in(a);
    let cb = if a == b {
        ca.clone()
    } else {
        first_maker_code_in(b)
    };
    if let (Some(x), Some(y)) = (&ca, &cb) {
        return x == y;
    }
    let na = py_trim(a).to_lowercase();
    let nb = py_trim(b).to_lowercase();
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    let pa: String = na.chars().take(24).collect();
    let pb: String = nb.chars().take(24).collect();
    na == nb || na.contains(&pb) || nb.contains(&pa)
}

pub fn is_pack_style_title(title: &str) -> bool {
    PACK_TITLE_RE.is_match(title)
}

#[allow(clippy::too_many_arguments)]
pub fn own_maker_codes_for_index_row(
    prefix: &str,
    filename: Option<&str>,
    title: Option<&str>,
    film: Option<&str>,
    resource: Option<&str>,
    description: Option<&str>,
    hash_: Option<&str>,
    ed2k_links: Option<&Value>,
    ed2k_link: Option<&str>,
) -> (Vec<String>, bool) {
    let name = py_trim(filename.unwrap_or(""));
    let post_title = py_trim(title.unwrap_or(""));
    let film_s = py_trim(film.unwrap_or(""));
    let resource_s = py_trim(resource.unwrap_or(""));
    let pack = is_pack_bleed_item(
        Some(post_title),
        Some(name),
        description,
        hash_,
        ed2k_link,
        ed2k_links,
    ) || is_pack_style_title(post_title);

    if pack {
        let mut texts: Vec<String> = Vec::new();
        if !name.is_empty() {
            texts.push(name.to_string());
        }
        for link in links_for_resource_hash(hash_, ed2k_links, ed2k_link, None, None, None) {
            let parsed = parse_ed2k_link(&link);
            let fn_s = parsed
                .as_ref()
                .and_then(|v| v.get("filename"))
                .and_then(Value::as_str)
                .map(py_trim)
                .unwrap_or("");
            if !fn_s.is_empty() {
                texts.push(fn_s.to_string());
            }
        }
        let blob = texts.join("\n");
        let mut codes = if !blob.is_empty() {
            extract_maker_codes(&blob, prefix)
        } else {
            Vec::new()
        };
        if codes.is_empty() && !post_title.is_empty() && first_maker_code_in(name).is_none() {
            let title_codes = extract_maker_codes(post_title, prefix);
            if title_codes.len() == 1 {
                codes = title_codes;
            }
        }
        return (codes, true);
    }

    let blob = [name, post_title, film_s, resource_s]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if blob.is_empty() {
        return (Vec::new(), false);
    }
    (extract_maker_codes(&blob, prefix), false)
}

pub fn is_pack_bleed_item(
    title: Option<&str>,
    name: Option<&str>,
    description: Option<&str>,
    _hash_: Option<&str>,
    ed2k_link: Option<&str>,
    ed2k_links: Option<&Value>,
) -> bool {
    let name_s = py_trim(name.unwrap_or(""));
    let title_s = py_trim(title.unwrap_or(""));
    let from_desc = get_description_field(description, "资源名称")
        .or_else(|| get_description_field(description, "影片名称"))
        .unwrap_or_default();
    if distinct_download_hash_count(ed2k_links, ed2k_link) > 1 {
        return true;
    }
    if !name_s.is_empty() && !from_desc.is_empty() && !resource_names_align(&from_desc, name_s) {
        return true;
    }
    if !name_s.is_empty() && is_pack_style_title(title_s) && !resource_names_align(title_s, name_s)
    {
        return true;
    }
    false
}

fn path_contains_needle(path: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut pos = 0usize;
    while pos <= path.len() {
        let Some(rel) = path[pos..].find(needle) else {
            return false;
        };
        let idx = pos + rel;
        if idx > 0 && path.as_bytes()[idx - 1].is_ascii_digit() {
            pos = next_boundary(path, idx);
            continue;
        }
        let after = idx + needle.len();
        if after < path.len() && path.as_bytes()[after].is_ascii_digit() {
            pos = next_boundary(path, idx);
            continue;
        }
        return true;
    }
    false
}

pub fn image_url_matches_maker_code(url: &str, code: &str) -> bool {
    let raw = py_trim(code);
    if raw.is_empty() || url.is_empty() {
        return false;
    }
    let compact: String = raw
        .chars()
        .filter(|c| *c != '-' && *c != '_' && !is_py_ws(*c))
        .collect::<String>()
        .to_lowercase();
    let parsed = parse_maker_code(raw);
    let prefix = parsed
        .as_ref()
        .map(|p| p.prefix.to_lowercase())
        .unwrap_or_default();
    let num_raw = parsed
        .as_ref()
        .and_then(|p| p.parts.last())
        .map(String::as_str)
        .unwrap_or("");
    let num_stripped = num_raw.trim_start_matches('0');
    let num = if num_stripped.is_empty() {
        num_raw
    } else {
        num_stripped
    };

    let mut needles: HashSet<String> = HashSet::new();
    needles.insert(compact);
    needles.insert(raw.to_lowercase());
    needles.insert(raw.replace('-', "").to_lowercase());
    if !prefix.is_empty() && !num.is_empty() {
        needles.insert(format!("{prefix}{num}"));
        let z3 = format!("{:0>3}", num);
        let z5 = format!("{:0>5}", num);
        needles.insert(format!("{prefix}{z3}"));
        needles.insert(format!("{prefix}{z5}"));
    }
    let path: String = url
        .to_lowercase()
        .chars()
        .filter(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '/' | '_' | '-')
        })
        .collect();
    needles.iter().any(|n| path_contains_needle(&path, n))
}

fn zfill(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        return s.to_string();
    }
    format!("{}{}", "0".repeat(width - len), s)
}

pub fn guess_netcdn_jacket_urls(code: &str) -> Vec<String> {
    let raw = py_trim(code).to_uppercase();
    if raw.is_empty() {
        return Vec::new();
    }
    if raw.starts_with("FC2") || (!raw.is_empty() && raw.chars().all(is_nd_digit)) {
        return Vec::new();
    }
    let Some(caps) = NETCDN_CODE_RE.captures(&raw) else {
        return Vec::new();
    };
    let prefix = caps
        .get(1)
        .map(|m| m.as_str().to_lowercase())
        .unwrap_or_default();
    let num_raw = caps.get(2).map(|m| m.as_str()).unwrap_or("");
    let num_trim = num_raw.trim_start_matches('0');
    let num = if num_trim.is_empty() { "0" } else { num_trim };
    let pad = zfill(num, 5);
    let cid = format!("{prefix}{pad}");
    vec![format!(
        "https://jp.netcdn.space/digital/video/{cid}/{cid}pl.jpg"
    )]
}

pub fn is_valid_preview_url(src: &str) -> bool {
    let lower = src.to_lowercase();
    if INVALID_IMAGE_MARKERS.iter().any(|m| lower.contains(m)) {
        return false;
    }
    if lower.contains(".txt") {
        return false;
    }
    IMAGE_EXT_RE.is_match(&lower)
        || lower.contains("/tupian/forum/")
        || lower.starts_with("/covers/")
}

pub fn is_jacket_cover_url(url: &str) -> bool {
    let u = url.to_lowercase();
    if u.contains("/covers/") {
        return true;
    }
    if u.contains("netcdn.space") || u.contains("pics.dmm.co.jp") || u.contains(".dmm.co.jp") {
        return true;
    }
    JACKET_SUFFIX_RE.is_match(&u)
}

pub fn is_forum_cover_host(url: &str) -> bool {
    FORUM_COVER_HOST_RE.is_match(url)
}

pub fn is_unreliable_cover_host(url: &str) -> bool {
    UNRELIABLE_COVER_HOST_RE.is_match(url)
}

pub fn filter_preview_images_in_order(images: Option<&Value>, limit: usize) -> Vec<String> {
    filter_preview_slice(images.and_then(Value::as_array), limit)
}

fn filter_preview_slice(arr: Option<&Vec<Value>>, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let Some(items) = arr else { return out };
    for src in items {
        let raw = if py_truthy(src) {
            py_str(src)
        } else {
            String::new()
        };
        let s = py_trim(&raw);
        if s.is_empty() || !is_valid_preview_url(s) {
            continue;
        }
        out.push(s.to_string());
        if out.len() >= limit {
            break;
        }
    }
    out
}

pub fn gallery_preview_images(images: Option<&Value>) -> Vec<String> {
    gallery_from_ordered(filter_preview_images_in_order(images, MAX_PREVIEW_IMAGES))
}

fn gallery_from_ordered(ordered: Vec<String>) -> Vec<String> {
    let preferred: Vec<String> = ordered
        .iter()
        .filter(|u| {
            is_jacket_cover_url(u) || is_forum_cover_host(u) || !is_unreliable_cover_host(u)
        })
        .cloned()
        .collect();
    if preferred.is_empty() {
        ordered
    } else {
        preferred
    }
}

pub fn pick_covers_for_code(code: &str, images: Option<&Value>, limit: usize) -> Vec<String> {
    let gallery = gallery_preview_images(images);
    pick_covers_from_gallery(code, &gallery, limit)
}

fn pick_covers_from_gallery(code: &str, gallery: &[String], limit: usize) -> Vec<String> {
    let cap = limit.max(MAX_PREVIEW_IMAGES);
    let imgs: Vec<String> = gallery.iter().take(cap).cloned().collect();
    if imgs.is_empty() {
        return Vec::new();
    }
    let matched: Vec<String> = imgs
        .iter()
        .filter(|u| image_url_matches_maker_code(u, code))
        .cloned()
        .collect();
    if !matched.is_empty() {
        return matched.into_iter().take(limit).collect();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for u in &imgs {
        if u.is_empty() || seen.contains(u) {
            continue;
        }
        if is_jacket_cover_url(u) && !image_url_matches_maker_code(u, code) {
            continue;
        }
        seen.insert(u.clone());
        out.push(u.clone());
        if out.len() >= limit {
            return out;
        }
    }
    if !out.is_empty() {
        return out;
    }
    guess_netcdn_jacket_urls(code)
        .into_iter()
        .take(limit)
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn pick_previews_for_resource(
    hash_: &str,
    name: Option<&str>,
    ed2k_links: Option<&Value>,
    fallback_link: Option<&str>,
    preview_images: Option<&Value>,
    title: Option<&str>,
) -> Vec<String> {
    let imgs: Vec<String> = preview_images
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|u| py_truthy(u))
                .map(py_str)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let ed2k_names_blob = || -> String {
        let links = normalize_ed2k_links(ed2k_links, fallback_link);
        let names: Vec<String> = links
            .iter()
            .map(|l| {
                parse_ed2k_link(l)
                    .as_ref()
                    .and_then(|v| v.get("filename"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        names.join("\n")
    };

    let code = first_maker_code_in(name.unwrap_or(""))
        .or_else(|| first_maker_code_in(title.unwrap_or("")))
        .or_else(|| first_maker_code_in(&ed2k_names_blob()));

    if let Some(code) = &code
        && !imgs.is_empty()
    {
        let gallery = gallery_preview_images(Some(&Value::Array(
            imgs.iter().cloned().map(Value::String).collect(),
        )));
        let matched: Vec<String> = gallery
            .iter()
            .filter(|u| image_url_matches_maker_code(u, code))
            .cloned()
            .collect();
        if !matched.is_empty() {
            return matched.into_iter().take(MAX_PREVIEW_IMAGES).collect();
        }
        let by_code = pick_covers_from_gallery(code, &gallery, MAX_PREVIEW_IMAGES);
        if !by_code.is_empty() {
            return by_code;
        }
    }

    let raw_links = normalize_ed2k_links(ed2k_links, fallback_link);
    let h = py_trim(hash_).to_uppercase();
    if !h.is_empty()
        && !imgs.is_empty()
        && !raw_links.is_empty()
        && let Some(idx) = raw_links
            .iter()
            .position(|link| link_matches_hash(Some(link), Some(&h)))
        && idx < imgs.len()
        && !imgs[idx].is_empty()
    {
        let single = Value::Array(vec![Value::String(imgs[idx].clone())]);
        return gallery_preview_images(Some(&single));
    }

    if let Some(code) = &code {
        let guesses = guess_netcdn_jacket_urls(code);
        if !guesses.is_empty() {
            return guesses;
        }
    }
    if imgs.len() == 1 {
        let single = Value::Array(vec![Value::String(imgs[0].clone())]);
        return gallery_preview_images(Some(&single));
    }
    Vec::new()
}
