use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;

use rexhub_core::CoreState;
use rexhub_core::http::HttpClientOptions;

use crate::common::{escape_ilike, py_str_or_empty, py_truthy, quote_default, quote_safe};
use crate::pgutil::{PgParam, pg_query_rows, row_i64, row_str, row_val_i64};
use crate::resource_sql::{ED2K_RESOURCES, RESOURCE_SOURCES};

const RESULT_LIMIT: i64 = 50;
const PAGE_CANDIDATES: i64 = 500;
const MAX_CANDIDATES: i64 = 3000;
const CANDIDATE_GROWTH: i64 = 2;
const MAX_TOKENS: usize = 4;
const STATEMENT_TIMEOUT_MS: u64 = 20_000;
const BITMAGNET_TIMEOUT_MS: u64 = 20_000;
const CACHE_TTL_S: u64 = 300;
const CACHE_MAX: usize = 64;

const CATEGORIES: [(&str, &str); 8] = [
    ("indexer", "索引器"),
    ("database", "数据库"),
    ("media", "媒体服务"),
    ("playback", "在线播放"),
    ("download", "下载器"),
    ("source", "内容源"),
    ("api", "接口服务"),
    ("other", "其他"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Bitmagnet,
    Sehuatang,
    CloudSaver,
}

pub fn resolve_provider(item: &Value) -> Option<Provider> {
    let label = format!(
        "{} {} {} {}",
        py_str_or_empty(item.get("id")),
        py_str_or_empty(item.get("notes")),
        py_str_or_empty(item.get("database")),
        py_str_or_empty(item.get("name"))
    )
    .to_lowercase();
    for (key, prov) in [
        ("bitmagnet", Provider::Bitmagnet),
        ("sehuatang", Provider::Sehuatang),
        ("ed2k", Provider::Sehuatang),
        ("cloudsaver", Provider::CloudSaver),
        ("cloud-saver", Provider::CloudSaver),
    ] {
        if label.contains(key) {
            return Some(prov);
        }
    }
    None
}

pub fn category_label(key: &str) -> &'static str {
    CATEGORIES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or("其他")
}

pub fn list_services(state: &CoreState) -> Vec<Value> {
    let path = state.paths.rexhub_data_dir.join("services.json");
    let raw = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    raw.and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|it| it.is_object() && it.get("id").map(py_truthy).unwrap_or(false))
        .collect()
}

pub fn searchable_services(state: &CoreState) -> Vec<Value> {
    list_services(state)
        .into_iter()
        .filter(|it| resolve_provider(it).is_some())
        .collect()
}

// ---------------------------------------------------------------------------
// Keywords & relevance (pure ports of resource_search/keywords.py & relevance.py)
// ---------------------------------------------------------------------------

static QUOTED_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]*)""#).unwrap());
static CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9]{1,9}-(\d{2,7})$").unwrap());

fn pattern(s: &str) -> String {
    format!("%{s}%", s = escape_ilike(s))
}

fn code_digits(token: &str) -> usize {
    CODE_RE
        .captures(&token.to_lowercase())
        .map(|c| c[1].len())
        .unwrap_or(0)
}

fn full_code_match(token: &str) -> bool {
    let low = token.to_lowercase();
    code_digits(&low) >= 3
        && low
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase())
            .unwrap_or(false)
}

fn split_keyword(keyword: &str) -> (Vec<String>, Vec<String>) {
    let phrases: Vec<String> = QUOTED_RE
        .captures_iter(keyword)
        .map(|m| m[1].trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let rest = QUOTED_RE.replace_all(keyword, " ");
    let words = rest.split_whitespace().map(str::to_string).collect();
    (phrases, words)
}

pub fn terms(keyword: &str) -> Vec<(String, bool)> {
    let (phrases, words) = split_keyword(keyword);
    let mut t: Vec<(String, bool)> = phrases.into_iter().map(|s| (s, true)).collect();
    t.extend(words.into_iter().map(|s| (s, false)));
    if t.is_empty() {
        let fb = keyword.trim();
        return if fb.is_empty() {
            Vec::new()
        } else {
            vec![(fb.to_string(), false)]
        };
    }
    t.truncate(MAX_TOKENS);
    t
}

fn joined(keyword: &str) -> String {
    let ts = terms(keyword);
    if ts.is_empty() {
        return keyword.trim().to_string();
    }
    let j = ts
        .iter()
        .map(|(s, _)| s.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if j.is_empty() {
        keyword.trim().to_string()
    } else {
        j
    }
}

fn levels(keyword: &str) -> Vec<Vec<(String, bool)>> {
    let t = terms(keyword);
    let mut out = vec![t.clone()];
    let words: Vec<&(String, bool)> = t.iter().filter(|(_, exact)| !exact).collect();
    if words.len() > 1 {
        let drop = words
            .iter()
            .min_by_key(|(s, _)| s.chars().count())
            .map(|(s, _)| s.as_str())
            .unwrap_or("");
        out.push(
            t.iter()
                .filter(|(text, exact)| *exact || text != drop)
                .cloned()
                .collect(),
        );
    }
    out
}

fn is_ascii_phrase(token: &str) -> bool {
    !token.is_empty()
        && token.is_ascii()
        && token.chars().all(|c| c.is_ascii_alphanumeric())
        && token.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_cjk_char(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c) || ('\u{f900}'..='\u{faff}').contains(&c)
}

pub fn where_clause(
    column: &str,
    t: &[(String, bool)],
    alt_column: &str,
) -> (String, Vec<PgParam>) {
    let targets: Vec<&str> = if alt_column.is_empty() {
        vec![column]
    } else {
        vec![column, alt_column]
    };
    if t.is_empty() {
        let pat = pattern("");
        if targets.len() > 1 {
            return (
                format!("({} ILIKE $1 OR {} ILIKE $1)", targets[0], targets[1]),
                vec![PgParam::Text(pat)],
            );
        }
        return (format!("{column} ILIKE $1"), vec![PgParam::Text(pat)]);
    }
    let mut args: Vec<PgParam> = Vec::new();
    let mut fields = Vec::new();
    for target in &targets {
        let mut clauses = Vec::new();
        for (token, exact) in t {
            args.push(PgParam::Text(pattern(token)));
            let i1 = args.len();
            clauses.push(format!("{target} ILIKE ${i1}"));
            if !exact && is_ascii_phrase(token) {
                args.push(PgParam::Text(format!(
                    "(^|[^a-z]){}([^a-z]|$)",
                    token.to_lowercase()
                )));
                let i2 = args.len();
                clauses.push(format!("{target} ~* ${i2}"));
            } else if !exact && full_code_match(token) {
                args.push(PgParam::Text(format!(
                    "(^|[^a-z0-9]){}([^0-9]|$)",
                    token.to_lowercase()
                )));
                let i2 = args.len();
                clauses.push(format!("{target} ~* ${i2}"));
            }
        }
        fields.push(format!("({})", clauses.join(" AND ")));
    }
    (fields.join(" OR "), args)
}

fn anchor(keyword: &str) -> String {
    let ts = terms(keyword);
    let texts: Vec<String> = ts.iter().map(|(s, _)| s.clone()).collect();
    if texts.is_empty() {
        return keyword.trim().to_string();
    }
    let exact: Vec<&String> = ts.iter().filter(|(_, e)| *e).map(|(s, _)| s).collect();
    if !exact.is_empty() {
        return exact
            .into_iter()
            .max_by_key(|s| s.chars().count())
            .cloned()
            .unwrap_or_default();
    }
    let cjk: Vec<&String> = texts
        .iter()
        .filter(|s| s.chars().any(is_cjk_char))
        .collect();
    cjk.into_iter()
        .chain(texts.iter())
        .max_by_key(|s| s.chars().count())
        .cloned()
        .unwrap_or_default()
}

fn bounded_at(chars: &[char], start_idx: usize, token_len: usize, token: &str) -> bool {
    let before = if start_idx > 0 {
        chars[start_idx - 1]
    } else {
        '\0'
    };
    let after = chars.get(start_idx + token_len).copied().unwrap_or('\0');
    if is_ascii_phrase(token) {
        let is_l = |c: char| c.is_ascii_alphabetic();
        !is_l(before) && !is_l(after)
    } else if full_code_match(token) {
        let alnum = |c: char| c != '\0' && c.is_ascii_alphanumeric();
        !alnum(before) && !after.is_ascii_digit()
    } else {
        !is_cjk_char(before) && !is_cjk_char(after)
    }
}

fn score_for(title: &str, keyword: &str) -> f64 {
    let text = title.to_lowercase();
    let anc = anchor(keyword).to_lowercase();
    if text.is_empty() || anc.is_empty() {
        return 0.0;
    }
    let chars: Vec<char> = text.chars().collect();
    let ac: Vec<char> = anc.chars().collect();
    let pos = chars.windows(ac.len()).position(|w| w == ac.as_slice());
    let Some(pos) = pos else { return 0.0 };
    let tlen = title.chars().count().max(1) as f64;
    let coverage = (joined(keyword).chars().count() as f64 / tlen).min(1.0);
    let placement = (1.0 - pos as f64 / 60.0).max(0.0);
    let boundary = if bounded_at(&chars, pos, ac.len(), &anc) {
        1.0
    } else {
        0.0
    };
    0.55 * coverage + 0.25 * placement + 0.20 * boundary
}

fn tail_kind(chars: &[char], end: usize) -> i64 {
    if end >= chars.len() {
        return 0;
    }
    let c = chars[end];
    if is_cjk_char(c) {
        return 2;
    }
    if c.is_ascii_digit() {
        let mut run = end;
        while run < chars.len() && chars[run].is_ascii_digit() {
            run += 1;
        }
        return if run - end <= 2 { 1 } else { 0 };
    }
    0
}

fn tier_key(title: &str, keyword: &str) -> (i64, i64, i64) {
    let text = title.to_lowercase().trim().to_string();
    let full = joined(keyword).to_lowercase();
    let anchor_s = {
        let a = anchor(keyword).to_lowercase();
        if a.trim().is_empty() {
            full.clone()
        } else {
            a.trim().to_string()
        }
    };
    if text.is_empty() {
        return (9, 0, 0);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lead = 0;
    while lead < chars.len() && !chars[lead].is_alphanumeric() && !is_cjk_char(chars[lead]) {
        lead += 1;
    }
    let body: String = chars[lead..].iter().collect();
    let blen = body.chars().count() as i64;
    let tlen = chars.len() as i64;
    if body == full || body == anchor_s {
        return (0, 0, tlen);
    }
    for token in [&full, &anchor_s] {
        if !token.is_empty() && body.starts_with(token.as_str()) {
            let tc: Vec<char> = token.chars().collect();
            return (1 + tail_kind(&chars[lead..], tc.len()), 0, blen);
        }
    }
    let ac: Vec<char> = anchor_s.chars().collect();
    let pos = if ac.is_empty() {
        Some(0)
    } else {
        chars.windows(ac.len()).position(|w| w == ac.as_slice())
    };
    (4, pos.map(|p| p as i64).unwrap_or(999), tlen)
}

type ScoredRow = (i64, (i64, i64, i64), OrderedF64, usize, Value);

fn rank_rows(keyword: &str, rows: Vec<Value>) -> Vec<Value> {
    let mut seen: HashSet<String> = HashSet::new();
    let ts = terms(keyword);
    let mut scored: Vec<ScoredRow> = Vec::new();
    for (idx, row) in rows.into_iter().enumerate() {
        let title = py_str_or_empty(row.get("title"));
        if let Some(id) = link_identity(&py_str_or_empty(row.get("link")))
            && !seen.insert(id)
        {
            continue;
        }
        let lowered = title.to_lowercase();
        let hits = ts
            .iter()
            .filter(|(t, _)| lowered.contains(&t.to_lowercase()))
            .count() as i64;
        scored.push((
            -hits,
            tier_key(&title, keyword),
            OrderedF64(score_for(&title, keyword)),
            idx,
            row,
        ));
    }
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    scored.into_iter().map(|(_, _, _, _, v)| v).collect()
}

#[derive(Clone, Copy, PartialEq)]
struct OrderedF64(f64);
impl Eq for OrderedF64 {}
impl PartialOrd for OrderedF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OrderedF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .partial_cmp(&other.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    }
}

static LINK_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)magnet:\?\S+|ed2k://\S+|(?:https?|115)://\S+").unwrap());
static BTIH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)urn:btih:([A-Za-z0-9]+)").unwrap());
static ED2K_HASH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"ed2k://\|file\|[^|]*\|\d+\|([0-9A-Fa-f]{32})\|").unwrap());

fn b32decode(s: &str) -> Option<Vec<u8>> {
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::new();
    for ch in s.chars() {
        if ch == '=' {
            break;
        }
        let val = match ch {
            'A'..='Z' => ch as u32 - 'A' as u32,
            '2'..='7' => ch as u32 - '2' as u32 + 26,
            _ => return None,
        };
        buf = (buf << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

pub fn link_identity(link: &str) -> Option<String> {
    let tokens: Vec<&str> = LINK_TOKEN_RE.find_iter(link).map(|m| m.as_str()).collect();
    if tokens.len() != 1 {
        return None;
    }
    let token = tokens[0];
    if let Some(m) = BTIH_RE.captures(token) {
        let raw = m[1].trim().to_string();
        if raw.len() == 32 {
            if let Some(bytes) = b32decode(&raw.to_uppercase()) {
                return Some(hex::encode(bytes).to_uppercase());
            }
            return Some(raw.to_uppercase());
        }
        return Some(raw.to_uppercase());
    }
    if let Some(m) = ED2K_HASH_RE.captures(token) {
        return Some(m[1].to_uppercase());
    }
    None
}

// ---------------------------------------------------------------------------
// Metadata / item assembly (pure ports of resource_search/metadata.py)
// ---------------------------------------------------------------------------

static PWD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:解压密码|解压码|压缩密码|提取码|提取密码|访问码|网盘密码|度盘密码)[^:：=\n]{0,10}[:：=]\s*([^\s，,、;；|/\\]{2,40})").unwrap()
});
static INFO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"【([^】\n]{1,10})】\s*[：:]\s*([^【\n]+)").unwrap());
static HEAD_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^([a-z][a-z0-9]{1,11}-\d{2,7})").unwrap());
static ACTRESS_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[、,，/／;；|｜]+").unwrap());

pub fn password_from_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let Some(c) = PWD_RE.captures(text) else {
        return String::new();
    };
    let val = c[1]
        .trim()
        .trim_matches(|ch: char| matches!(ch, '。' | '.' | ',' | '，' | ';' | '；'))
        .to_string();
    let low = val.to_lowercase();
    if val.is_empty()
        || matches!(
            low.as_str(),
            "无" | "无需" | "无需解压" | "无密码" | "不需要" | "none" | "null" | "-"
        )
    {
        return String::new();
    }
    if val.chars().any(is_cjk_char) || !val.chars().any(|ch| ch.is_alphanumeric()) {
        return String::new();
    }
    val
}

fn size_text(size: i64) -> String {
    if size <= 0 {
        return String::new();
    }
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut s = size as f64;
    let mut idx = 0;
    while s >= 1024.0 && idx < units.len() - 1 {
        s /= 1024.0;
        idx += 1;
    }
    if units[idx] == "B" || units[idx] == "KB" {
        format!("{s:.0} {}", units[idx])
    } else {
        format!("{s:.2} {}", units[idx])
    }
}

fn head_code(text: &str) -> String {
    HEAD_CODE_RE
        .captures(text.trim())
        .map(|m| m[1].to_uppercase())
        .unwrap_or_default()
}

fn info_fields(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for m in INFO_RE.captures_iter(text) {
        let label = m[1].trim();
        let key = match label {
            "影片名称" => "title",
            "出演女优" => "actresses",
            "影片容量" => "size",
            "是否有码" => "censored",
            "影片时间" => "runtime",
            "资源来源" => "origin",
            _ => continue,
        };
        if !out.contains_key(key) {
            let val = m[2].trim_matches(|c: char| {
                matches!(c, ' ' | '\t' | '\r' | '，' | ',' | '；' | ';' | '/')
            });
            out.insert(key.to_string(), val.to_string());
        }
    }
    out
}

fn actresses(s: &str) -> Vec<String> {
    ACTRESS_SPLIT_RE
        .split(s)
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && p.chars().count() <= 24)
        .take(8)
        .collect()
}

fn resolution(v: &Value) -> String {
    let mut text = py_str_or_empty(Some(v)).trim().to_string();
    if text.is_empty() {
        return String::new();
    }
    if text.to_lowercase().starts_with('v') && text.len() > 1 {
        text = text[1..].to_string();
    }
    if matches!(text.to_lowercase().as_str(), "other" | "unknown") {
        return String::new();
    }
    text
}

fn fmt_dt(row: &PgRow, key: &str) -> String {
    if let Ok(Some(dt)) = row.try_get::<Option<DateTime<Utc>>, _>(key) {
        return dt.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false);
    }
    if let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>(key) {
        return dt.format("%Y-%m-%dT%H:%M:%S").to_string();
    }
    row_str(row, key).trim().to_string()
}

fn bitmagnet_items(rows: &[PgRow], meta: &HashMap<String, Value>) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            let name = row_str(r, "name");
            let ih = row_str(r, "info_hash").to_lowercase();
            let empty = Value::Null;
            let extra = meta.get(&ih).unwrap_or(&empty);
            let size = row_i64(r, "size");
            json!({
                "title": name,
                "link": format!("magnet:?xt=urn:btih:{ih}&dn={}", quote_default(&name)),
                "kind": "磁力",
                "password": password_from_text(&name),
                "size": size,
                "sizeText": size_text(size),
                "filesCount": row_i64(r, "files_count"),
                "createdAt": fmt_dt(r, "created_at"),
                "seeders": extra.get("seeders").cloned().unwrap_or(Value::Null),
                "leechers": extra.get("leechers").cloned().unwrap_or(Value::Null),
                "resolution": resolution(extra.get("video_resolution").unwrap_or(&Value::Null)),
                "codec": py_str_or_empty(extra.get("video_codec")),
                "releaseGroup": py_str_or_empty(extra.get("release_group")),
                "code": head_code(&name),
            })
        })
        .collect()
}

fn ed2k_items(rows: &[PgRow], meta: &HashMap<String, Value>) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            let filename = row_str(r, "filename");
            let h = row_str(r, "hash").to_uppercase();
            let empty = Value::Null;
            let source = meta.get(&h).unwrap_or(&empty);
            let post_title = py_str_or_empty(source.get("title")).trim().to_string();
            let title = if post_title.is_empty() { filename.clone() } else { post_title.clone() };
            let description = py_str_or_empty(source.get("description"));
            let info = info_fields(&description);
            let images: Vec<Value> = source
                .get("preview_images")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|u| py_str_or_empty(Some(u)).trim().to_string())
                        .filter(|u| {
                            let l = u.to_lowercase();
                            l.starts_with("http://") || l.starts_with("https://")
                        })
                        .take(4)
                        .map(Value::String)
                        .collect()
                })
                .unwrap_or_default();
            let link = row_str(r, "ed2k_link");
            let extract_pwd = py_str_or_empty(source.get("extract_password")).trim().to_string();
            let pwd = if !extract_pwd.is_empty() {
                extract_pwd
            } else {
                let from_desc = password_from_text(&row_str(r, "search_string"));
                if !from_desc.is_empty() { from_desc } else { password_from_text(&title) }
            };
            let code = {
                let c1 = head_code(&filename);
                if c1.is_empty() { head_code(&info.get("title").cloned().unwrap_or_default()) } else { c1 }
            };
            let size = row_i64(r, "size");
            json!({
                "title": title,
                "resourceName": if !post_title.is_empty() && post_title != filename { filename } else { String::new() },
                "link": link,
                "kind": if link.to_lowercase().starts_with("magnet:") { "磁力" } else { "ed2k" },
                "password": pwd,
                "size": size,
                "sizeText": size_text(size),
                "createdAt": fmt_dt(r, "created_at"),
                "boardName": py_str_or_empty(source.get("board_name")),
                "sourceUrl": py_str_or_empty(source.get("source_url")),
                "description": description,
                "previewImages": images,
                "actresses": actresses(info.get("actresses").map(String::as_str).unwrap_or("")),
                "code": code,
                "censored": info.get("censored").cloned().unwrap_or_default(),
            })
        })
        .collect()
}

pub fn result_item(row: &Value) -> Value {
    let text = |k: &str| py_str_or_empty(row.get(k)).trim().to_string();
    let count = |k: &str| row_val_i64(row.get(k));
    let maybe_int = |k: &str| -> Value {
        match row.get(k) {
            None | Some(Value::Null) => Value::Null,
            Some(Value::Number(n)) => json!(
                n.as_i64()
                    .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64)
            ),
            Some(Value::Bool(b)) => json!(if *b { 1 } else { 0 }),
            Some(Value::String(s)) => match s.trim().parse::<i64>() {
                Ok(i) => json!(i),
                Err(_) => Value::Null,
            },
            _ => Value::Null,
        }
    };
    let strings = |k: &str| -> Vec<Value> {
        row.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|x| py_str_or_empty(Some(x)).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(Value::String)
                    .collect()
            })
            .unwrap_or_default()
    };
    let title = text("title");
    json!({
        "title": if title.is_empty() { "未命名资源".to_string() } else { title },
        "resourceName": text("resourceName"),
        "link": text("link"),
        "password": text("password"),
        "kind": text("kind"),
        "size": count("size"),
        "sizeText": text("sizeText"),
        "filesCount": count("filesCount"),
        "createdAt": text("createdAt"),
        "seeders": maybe_int("seeders"),
        "leechers": maybe_int("leechers"),
        "resolution": text("resolution"),
        "codec": text("codec"),
        "releaseGroup": text("releaseGroup"),
        "boardName": text("boardName"),
        "sourceUrl": text("sourceUrl"),
        "description": text("description"),
        "previewImages": strings("previewImages"),
        "actresses": strings("actresses"),
        "code": text("code"),
        "censored": text("censored"),
    })
}

// ---------------------------------------------------------------------------
// PG candidate fetching for bitmagnet / sehuatang
// ---------------------------------------------------------------------------

struct PoolEntry {
    born: Instant,
    rows: Vec<Value>,
    requested: i64,
    complete: Option<bool>,
}

static DB_POOLS: LazyLock<Mutex<HashMap<(String, String), PoolEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn item_dsn(item: &Value) -> String {
    let user = quote_safe(&py_str_or_empty(item.get("username")));
    let password = quote_safe(&py_str_or_empty(item.get("password")));
    let database = quote_safe(&py_str_or_empty(item.get("database")));
    format!(
        "postgresql://{user}:{password}@{host}:{port}/{database}",
        host = py_str_or_empty(item.get("host")),
        port = py_str_or_empty(item.get("port")),
    )
}

fn rank_expr(column: &str, param: usize) -> String {
    format!(
        "CASE WHEN strpos(lower({column}), lower(${param})) <= 6 THEN 0 ELSE 1 END, length({column})"
    )
}

fn match_rank_expr(columns: &[&str], param: usize, prefix: &str) -> String {
    let names: Vec<String> = columns.iter().map(|c| format!("{prefix}{c}")).collect();
    let mut branches = String::new();
    for (i, n) in names.iter().enumerate() {
        branches.push_str(&format!(
            " WHEN strpos(lower({n}), lower(${param})) > 0 THEN {i}"
        ));
    }
    format!(
        "CASE{branches} ELSE {} END, length({})",
        names.len(),
        names[0]
    )
}

async fn fetch_rows(
    state: &CoreState,
    dsn: &str,
    sql: &str,
    params: &[PgParam],
    timeout_ms: u64,
) -> Result<Vec<PgRow>, String> {
    let pool = state
        .pg
        .pool_for_dsn(dsn, 5, timeout_ms)
        .await
        .map_err(|e| e.detail_str().unwrap_or("检索失败").to_string())?;
    pg_query_rows(&pool, sql, params, Some(timeout_ms), false).await
}

#[allow(clippy::too_many_arguments)]
async fn search_db_rows(
    state: &CoreState,
    dsn: &str,
    keyword: &str,
    limit: i64,
    table: &str,
    columns: &str,
    column: &str,
    title_key: &str,
    extra: &str,
    tie: &str,
    dedupe: bool,
    dedupe_column: &str,
    alt_column: &str,
    rank_columns: &[&str],
    timeout_ms: u64,
) -> Result<(Vec<PgRow>, bool), String> {
    let tail = if tie.is_empty() {
        String::new()
    } else {
        format!(", {tie}")
    };
    let mut rows: Vec<PgRow> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for lv in levels(keyword) {
        let (where_sql, args) = where_clause(column, &lv, alt_column);
        let anchor_at = args.len() + 1;
        let limit_at = args.len() + 2;
        let sql = if dedupe {
            let key_column = if dedupe_column.is_empty() {
                column
            } else {
                dedupe_column
            };
            let partition = format!("lower({key_column})");
            let created = if columns.contains("created_at") {
                ""
            } else {
                ", created_at"
            };
            let (rank_inner, rank_outer) = if !rank_columns.is_empty() {
                (
                    match_rank_expr(rank_columns, anchor_at, ""),
                    match_rank_expr(rank_columns, anchor_at, "rex."),
                )
            } else {
                (
                    rank_expr(column, anchor_at),
                    rank_expr(&format!("rex.{column}"), anchor_at),
                )
            };
            format!(
                "SELECT {columns} FROM (SELECT {columns}{created}, row_number() OVER (PARTITION BY {partition} ORDER BY {rank_inner}, created_at DESC) AS rex_rn FROM {table} WHERE {where_sql}{extra}) rex WHERE rex_rn = 1 ORDER BY {rank_outer}, created_at DESC{tail} LIMIT ${limit_at}"
            )
        } else {
            let rank_inner = if !rank_columns.is_empty() {
                match_rank_expr(rank_columns, anchor_at, "")
            } else {
                rank_expr(column, anchor_at)
            };
            format!(
                "SELECT {columns} FROM {table} WHERE {where_sql}{extra} ORDER BY {rank_inner}, created_at DESC{tail} LIMIT ${limit_at}"
            )
        };
        let mut params = args;
        params.push(PgParam::Text(anchor(keyword)));
        params.push(PgParam::Int(limit));
        let got = fetch_rows(state, dsn, &sql, &params, timeout_ms).await?;
        let key_col = if !dedupe_column.is_empty() {
            dedupe_column
        } else {
            title_key
        };
        let n_got = got.len();
        for r in got {
            let raw = row_str(&r, key_col);
            let ident = link_identity(&raw).unwrap_or(raw);
            let key = ident.trim().to_lowercase();
            if seen.insert(key) {
                rows.push(r);
            }
        }
        if n_got as i64 >= limit {
            return Ok((rows, false));
        }
    }
    Ok((rows, true))
}

async fn bm_meta(state: &CoreState, dsn: &str, rows: &[PgRow]) -> HashMap<String, Value> {
    let mut hashes: Vec<Vec<u8>> = Vec::new();
    for r in rows {
        let ih = row_str(r, "info_hash");
        if let Ok(b) = hex::decode(ih) {
            hashes.push(b);
        }
    }
    let mut meta: HashMap<String, Value> = HashMap::new();
    if hashes.is_empty() {
        return meta;
    }
    let Ok(pool) = state.pg.pool_for_dsn(dsn, 5, BITMAGNET_TIMEOUT_MS).await else {
        return meta;
    };
    if let Ok(got) = pg_query_rows(
        &pool,
        "SELECT encode(info_hash, 'hex') AS info_hash, video_resolution, video_codec, release_group FROM torrent_contents WHERE info_hash = ANY($1::bytea[])",
        &[PgParam::BytesArray(hashes.clone())],
        Some(BITMAGNET_TIMEOUT_MS),
        false,
    )
    .await
    {
        for r in got {
            meta.insert(
                row_str(&r, "info_hash").to_lowercase(),
                json!({
                    "video_resolution": row_str(&r, "video_resolution"),
                    "video_codec": row_str(&r, "video_codec"),
                    "release_group": row_str(&r, "release_group"),
                }),
            );
        }
    }
    if let Ok(got) = pg_query_rows(
        &pool,
        "SELECT encode(info_hash, 'hex') AS info_hash, seeders, leechers FROM torrents_torrent_sources WHERE info_hash = ANY($1::bytea[])",
        &[PgParam::BytesArray(hashes)],
        Some(BITMAGNET_TIMEOUT_MS),
        false,
    )
    .await
    {
        for r in got {
            let k = row_str(&r, "info_hash").to_lowercase();
            let mut e = meta.get(&k).and_then(Value::as_object).cloned().unwrap_or_default();
            e.entry("seeders".to_string()).or_insert_with(|| json!(row_i64(&r, "seeders")));
            e.entry("leechers".to_string()).or_insert_with(|| json!(row_i64(&r, "leechers")));
            meta.insert(k, Value::Object(e));
        }
    }
    meta
}

async fn search_bm(
    state: &CoreState,
    item: &Value,
    keyword: &str,
    limit: i64,
) -> Result<(Vec<Value>, Option<bool>), String> {
    let dsn = item_dsn(item);
    let columns =
        "name, size, files_count, extension, created_at, encode(info_hash, 'hex') AS info_hash";
    let prefix = {
        let ts = terms(keyword);
        if ts.len() == 1 {
            Some(pattern(&ts[0].0).trim_start_matches('%').to_string())
        } else {
            None
        }
    };
    let mut seeded: Vec<PgRow> = Vec::new();
    let seed_opt = if let Some(pref) = &prefix {
        fetch_rows(
            state,
            &dsn,
            &format!("SELECT {columns} FROM torrents WHERE name ILIKE $1 ORDER BY created_at DESC, info_hash LIMIT $2"),
            &[PgParam::Text(pref.clone()), PgParam::Int(limit)],
            STATEMENT_TIMEOUT_MS,
        )
        .await
        .ok()
    } else {
        None
    };
    if let Some(s) = seed_opt {
        seeded = s;
    }
    let primary = search_db_rows(
        state,
        &dsn,
        keyword,
        limit,
        "torrents",
        columns,
        "name",
        "name",
        "",
        "info_hash",
        false,
        "info_hash",
        "",
        &[],
        BITMAGNET_TIMEOUT_MS,
    )
    .await;

    match primary {
        Ok((rows, complete)) => {
            let meta = bm_meta(state, &dsn, &rows).await;
            Ok((bitmagnet_items(&rows, &meta), Some(complete)))
        }
        Err(e) => {
            let low = e.to_lowercase();
            if (low.contains("canceling statement") || low.contains("statement timeout"))
                && !seeded.is_empty()
            {
                let meta = bm_meta(state, &dsn, &seeded).await;
                return Ok((bitmagnet_items(&seeded, &meta), None));
            }
            Err(e)
        }
    }
}

async fn search_sehua(
    state: &CoreState,
    item: &Value,
    keyword: &str,
    limit: i64,
) -> Result<(Vec<Value>, Option<bool>), String> {
    let dsn = item_dsn(item);
    let table = format!("{ED2K_RESOURCES} r");
    let (rows, complete) = search_db_rows(
        state,
        &dsn,
        keyword,
        limit,
        &table,
        "filename, ed2k_link, search_string, size, created_at, hash",
        "filename",
        "filename",
        "\n          AND ed2k_link NOT LIKE 'unavailable://%'",
        "ed2k_link",
        true,
        "ed2k_link",
        "search_string",
        &["filename"],
        STATEMENT_TIMEOUT_MS,
    )
    .await?;

    let hashes: Vec<String> = rows
        .iter()
        .map(|r| row_str(r, "hash").to_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    let mut meta: HashMap<String, Value> = HashMap::new();
    if !hashes.is_empty()
        && let Ok(pool) = state.pg.pool_for_dsn(&dsn, 5, STATEMENT_TIMEOUT_MS).await
    {
        let sql = format!(
            "SELECT DISTINCT ON (hash) hash, title, board_name, source_url, description, preview_images, extract_password FROM {RESOURCE_SOURCES} rs WHERE hash = ANY($1::text[]) ORDER BY hash, is_primary DESC, update_time DESC NULLS LAST, link_id DESC"
        );
        if let Ok(got) = pg_query_rows(
            &pool,
            &sql,
            &[PgParam::TextArray(hashes)],
            Some(STATEMENT_TIMEOUT_MS),
            false,
        )
        .await
        {
            for r in got {
                let imgs = r
                    .try_get::<Option<Vec<String>>, _>("preview_images")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                meta.insert(
                    row_str(&r, "hash").to_uppercase(),
                    json!({
                        "title": row_str(&r, "title"),
                        "board_name": row_str(&r, "board_name"),
                        "source_url": row_str(&r, "source_url"),
                        "description": row_str(&r, "description"),
                        "preview_images": imgs,
                        "extract_password": row_str(&r, "extract_password"),
                    }),
                );
            }
        }
    }
    Ok((ed2k_items(&rows, &meta), Some(complete)))
}

// ---------------------------------------------------------------------------
// CloudSaver external provider (resource_search/cloudsaver.py)
// ---------------------------------------------------------------------------

const CS_TIMEOUT: u64 = 20;
const CS_TOKEN_TTL: u64 = 1800;
const CS_ROUNDS: usize = 3;
const CS_POOL_MAX: usize = 400;
const CS_STATE_MAX: usize = 32;

static CS_TOKENS: LazyLock<Mutex<HashMap<String, (Instant, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct CsState {
    born: Instant,
    seeded: bool,
    rows: Vec<Value>,
    titles: HashSet<String>,
    cursors: Vec<(String, String)>,
}

static CS_POOLS: LazyLock<Mutex<HashMap<(String, String), CsState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// 按 (服务, 关键词) 串行化 CloudSaver 状态池读写，避免并发请求互相取走空状态/覆盖进度。
type CsKeyLocks = HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>;
static CS_LOCKS: LazyLock<Mutex<CsKeyLocks>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn cs_key_lock(key: &(String, String)) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = CS_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if locks.len() >= 64 && !locks.contains_key(key) {
        locks.retain(|_, v| Arc::strong_count(v) > 1);
    }
    locks
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn cs_pool_store(key: &(String, String), st: CsState) {
    let mut pools = CS_POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if pools.len() >= CS_STATE_MAX
        && !pools.contains_key(key)
        && let Some(oldest) = pools
            .iter()
            .min_by_key(|(_, s)| s.born)
            .map(|(k, _)| k.clone())
    {
        pools.remove(&oldest);
    }
    pools.insert(key.clone(), st);
}

enum CsFail {
    Auth(String),
    Other(String),
}

fn cs_base(item: &Value) -> String {
    let url = py_str_or_empty(item.get("url"))
        .trim()
        .trim_end_matches('/')
        .to_string();
    if !url.is_empty() {
        return url;
    }
    let host = py_str_or_empty(item.get("host")).trim().to_string();
    let port = py_str_or_empty(item.get("port")).trim().to_string();
    if host.is_empty() {
        return String::new();
    }
    if !item.get("port").map(py_truthy).unwrap_or(false) || port.is_empty() {
        format!("http://{host}")
    } else {
        format!("http://{host}:{port}")
    }
}

fn link_password(link: &str) -> String {
    if let Ok(u) = url::Url::parse(link) {
        // urllib.parse.parse_qs (keep_blank_values=False) then priority password > pwd > code.
        let pairs: Vec<(String, String)> = u
            .query_pairs()
            .into_owned()
            .filter(|(_, v)| !v.is_empty())
            .collect();
        for key in ["password", "pwd", "code"] {
            if let Some((_, v)) = pairs.iter().find(|(k, _)| k == key) {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

static TAG_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

fn simple_unescape(s: &str) -> String {
    crate::cloudsaver_client::html_unescape(s)
}

fn cs_sa_items(payload: &Value) -> Vec<Value> {
    let mut results = Vec::new();
    let Some(groups) = payload.get("data").and_then(Value::as_array) else {
        return results;
    };
    for group in groups {
        let Some(rows) = group.get("list").and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            let raw_title = simple_unescape(&py_str_or_empty(row.get("title")));
            let title = TAG_STRIP_RE.replace_all(&raw_title, "").trim().to_string();
            if title.is_empty() {
                continue;
            }
            let mut link = String::new();
            if let Some(clouds) = row.get("cloudLinks").and_then(Value::as_array) {
                for c in clouds {
                    let ct = py_str_or_empty(c.get("cloudType")).to_lowercase();
                    if ct == "pan115" || ct == "115" {
                        link = py_str_or_empty(c.get("link")).trim().to_string();
                        if !link.is_empty() {
                            break;
                        }
                    }
                }
            }
            if !link.is_empty() {
                results.push(json!({"title": title, "link": link, "kind": "115", "password": link_password(&link)}));
            } else {
                let m = py_str_or_empty(row.get("magnetLink")).trim().to_string();
                if !m.is_empty() {
                    results.push(json!({"title": title, "link": m, "kind": "磁力"}));
                }
            }
        }
    }
    results
}

async fn cs_http_json(
    state: &CoreState,
    url: &str,
    payload: Option<&Value>,
    token: &str,
) -> Result<Value, CsFail> {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let mut opts = HttpClientOptions::new()
        .with_timeout_secs(CS_TIMEOUT)
        .with_redirects(false, 0);
    if let Some(p) = state
        .http
        .proxy_url_for_target(&state.settings, &state.json, &state.paths, &host, "search")
        .await
    {
        opts = opts.with_proxy(p);
    }
    let client = state.http.client(opts);
    let mut req = if payload.is_some() {
        client.post(url)
    } else {
        client.get(url)
    }
    .header("Accept", "application/json")
    .timeout(Duration::from_secs(CS_TIMEOUT));
    if let Some(p) = payload {
        req = req.header("Content-Type", "application/json").json(p);
    }
    if !token.is_empty() {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let resp = req.send().await.map_err(|e| {
        if e.is_timeout() {
            CsFail::Other("连接超时，请检查服务是否在线".to_string())
        } else {
            // Python urllib raises URLError on non-timeout transport failures.
            CsFail::Other("检索失败：URLError".to_string())
        }
    })?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|_| CsFail::Other("CloudSaver 返回内容不是 JSON".into()))?;
    let body: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) if status >= 400 => json!({}),
        Err(_) => return Err(CsFail::Other("CloudSaver 返回内容不是 JSON".into())),
    };
    if status >= 400 {
        let msg = py_str_or_empty(body.get("message"));
        let msg = if msg.is_empty() {
            format!("HTTP {status}")
        } else {
            msg
        };
        let is_40100 = body.get("code").and_then(Value::as_f64) == Some(40100.0);
        return Err(if status == 401 || is_40100 {
            CsFail::Auth(msg)
        } else {
            CsFail::Other(msg)
        });
    }
    if !body.is_object() {
        return Err(CsFail::Other("CloudSaver 返回结构异常".into()));
    }
    Ok(body)
}

async fn cs_token(state: &CoreState, item: &Value, base: &str) -> Result<String, CsFail> {
    let api_key = py_str_or_empty(item.get("api_key")).trim().to_string();
    if !api_key.is_empty() {
        return Ok(api_key);
    }
    let username = py_str_or_empty(item.get("username")).trim().to_string();
    let password = py_str_or_empty(item.get("password"));
    if username.is_empty() || password.is_empty() {
        return Err(CsFail::Auth("未配置凭据".to_string()));
    }
    let key = format!("{base}|{username}");
    {
        let cache = CS_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ts, tok)) = cache.get(&key)
            && ts.elapsed().as_secs() < CS_TOKEN_TTL
        {
            return Ok(tok.clone());
        }
    }
    let body = cs_http_json(
        state,
        &format!("{base}/api/user/login"),
        Some(&json!({"username": username, "password": password})),
        "",
    )
    .await?;
    let token = py_str_or_empty(
        body.get("data")
            .and_then(|d| d.get("token"))
            .filter(|v| py_truthy(v)),
    )
    .trim()
    .to_string();
    if token.is_empty() {
        let m = py_str_or_empty(body.get("message"));
        return Err(CsFail::Auth(if m.is_empty() {
            "登录失败".to_string()
        } else {
            m
        }));
    }
    CS_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), token.clone()));
    Ok(token)
}

async fn cs_fetch(
    state: &CoreState,
    base: &str,
    token: &str,
    keyword: &str,
    channel_id: &str,
    last_message_id: &str,
) -> Result<Value, CsFail> {
    let mut params = vec![("keyword", keyword.to_string())];
    if !channel_id.is_empty() {
        params.push(("channelId", channel_id.to_string()));
    }
    if !last_message_id.is_empty() {
        params.push(("lastMessageId", last_message_id.to_string()));
    }
    let qs: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", quote_safe(k), quote_safe(v)))
        .collect();
    let url = format!("{base}/api/search?{}", qs.join("&"));
    let body = cs_http_json(state, &url, None, token).await?;
    let code_ok = match body.get("code") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_f64() == Some(0.0) || v.as_f64() == Some(200.0),
    };
    if !code_ok {
        let m = py_str_or_empty(body.get("message"));
        return Err(CsFail::Other(if m.is_empty() {
            format!("检索失败（{}）", py_str_or_empty(body.get("code")))
        } else {
            m
        }));
    }
    Ok(body)
}

fn cs_absorb(payload: &Value, st: &mut CsState) -> usize {
    let mut added = 0;
    let Some(groups) = payload.get("data").and_then(Value::as_array) else {
        return 0;
    };
    for group in groups {
        let cid = py_str_or_empty(
            group
                .get("channelInfo")
                .and_then(|i| i.get("id"))
                .or_else(|| group.get("id")),
        )
        .trim()
        .to_string();
        for row in cs_sa_items(&json!({"data": [group]})) {
            let k = py_str_or_empty(row.get("title")).to_lowercase();
            if st.titles.insert(k) {
                st.rows.push(row);
                added += 1;
            }
        }
        let cursor = py_str_or_empty(group.get("nextMessageId"))
            .trim()
            .to_string();
        if !cid.is_empty()
            && group.get("hasMore").map(py_truthy).unwrap_or(false)
            && !cursor.is_empty()
        {
            if let Some(entry) = st.cursors.iter_mut().find(|(k, _)| k == &cid) {
                entry.1 = cursor;
            } else {
                st.cursors.push((cid, cursor));
            }
        }
    }
    added
}

async fn search_cs(
    state: &CoreState,
    item: &Value,
    keyword: &str,
    need: i64,
) -> Result<(Vec<Value>, bool), CsFail> {
    let base = cs_base(item);
    if base.is_empty() {
        return Err(CsFail::Other("CloudSaver 未配置访问地址".into()));
    }
    let key = (
        py_str_or_empty(item.get("id")),
        keyword.trim().to_lowercase(),
    );
    let key_lock = cs_key_lock(&key);
    let _key_guard = key_lock.lock().await;
    for attempt in 0..2 {
        let token = cs_token(state, item, &base).await?;
        let cached = {
            let mut pools = CS_POOLS.lock().unwrap_or_else(|e| e.into_inner());
            let found = pools
                .get(&key)
                .map(|s| s.born.elapsed().as_secs() <= CACHE_TTL_S);
            if found == Some(false) {
                pools.remove(&key);
            }
            pools.remove(&key)
        };
        let first = cached.is_none();
        let mut st = cached.unwrap_or_else(|| CsState {
            born: Instant::now(),
            seeded: false,
            rows: Vec::new(),
            titles: HashSet::new(),
            cursors: Vec::new(),
        });
        let before = st.rows.len();

        let step: Result<(), CsFail> = async {
            if !st.seeded {
                let b = cs_fetch(state, &base, &token, keyword, "", "").await?;
                cs_absorb(&b, &mut st);
                st.seeded = true;
            }
            let mut rounds = 0;
            while !first
                && !st.cursors.is_empty()
                && rounds < CS_ROUNDS
                && (st.rows.len() as i64) < need.min(CS_POOL_MAX as i64)
            {
                rounds += 1;
                let targets = std::mem::take(&mut st.cursors);
                let futures = targets
                    .iter()
                    .map(|(cid, cursor)| cs_fetch(state, &base, &token, keyword, cid, cursor));
                let bodies = futures::future::join_all(futures).await;
                let mut added = 0;
                for b in bodies.into_iter().flatten() {
                    added += cs_absorb(&b, &mut st);
                }
                if added == 0 {
                    st.cursors.clear();
                    break;
                }
            }
            Ok(())
        }
        .await;

        if let Err(e) = step {
            match e {
                CsFail::Auth(msg) => {
                    CS_POOLS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                    if attempt == 1 || !py_str_or_empty(item.get("api_key")).trim().is_empty() {
                        return Err(CsFail::Auth(msg));
                    }
                    CS_TOKENS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&format!(
                            "{base}|{}",
                            py_str_or_empty(item.get("username")).trim()
                        ));
                    continue;
                }
                CsFail::Other(m) => {
                    // 非鉴权错误也写回已积累的状态，避免下次从第一页重来。
                    cs_pool_store(&key, st);
                    return Err(CsFail::Other(m));
                }
            }
        }

        let rows = st.rows.clone();
        let progressed = rows.len() > before;
        let has_more = (rows.len() as i64) > need
            || (progressed && !st.cursors.is_empty() && (rows.len() as i64) < CS_POOL_MAX as i64);
        st.born = Instant::now();
        cs_pool_store(&key, st);
        return Ok((rows, has_more));
    }
    Err(CsFail::Other("CloudSaver 鉴权失败".into()))
}

// ---------------------------------------------------------------------------
// Orchestrator (resource_search/orchestrator.py)
// ---------------------------------------------------------------------------

fn metadata_rich(row: &Value) -> bool {
    ["boardName", "sourceUrl", "description", "previewImages"]
        .iter()
        .any(|k| row.get(*k).map(py_truthy).unwrap_or(false))
}

fn merge_metadata(target: &mut Value, donor: &Value) {
    for key in [
        "seeders",
        "leechers",
        "resolution",
        "codec",
        "releaseGroup",
        "filesCount",
    ] {
        let val = donor.get(key).cloned().unwrap_or(Value::Null);
        if val.is_null() || val.as_str() == Some("") {
            continue;
        }
        let cur_empty = target
            .get(key)
            .map(|v| v.is_null() || v.as_str() == Some(""))
            .unwrap_or(true);
        if cur_empty {
            target[key] = val;
        }
    }
}

fn group_error_text(e: String) -> String {
    let low = e.to_lowercase();
    if low.contains("canceling statement due to statement timeout") {
        "检索超时，请换个更具体的关键词".to_string()
    } else if e == "连接超时，请检查服务是否在线" || e == "CloudSaver 连接失败" {
        "连接超时，请检查服务是否在线".to_string()
    } else if !e.is_empty() {
        e
    } else {
        "检索失败".to_string()
    }
}

async fn run_one(
    state: &CoreState,
    item: Value,
    keyword: String,
    offset: i64,
) -> (Value, Vec<Value>, String, bool, bool) {
    let Some(provider) = resolve_provider(&item) else {
        return (
            item,
            Vec::new(),
            "该服务尚未接入检索".to_string(),
            false,
            false,
        );
    };
    let limit = RESULT_LIMIT;
    let needed = offset.saturating_add(limit);
    match provider {
        Provider::CloudSaver => match search_cs(state, &item, &keyword, needed).await {
            Ok((mut rows, has_more)) => {
                for row in rows.iter_mut() {
                    let pwd_empty = py_str_or_empty(row.get("password")).trim().is_empty();
                    if pwd_empty {
                        let p = password_from_text(&py_str_or_empty(row.get("title")));
                        if !p.is_empty() {
                            row["password"] = Value::String(p);
                        }
                    }
                }
                let slice: Vec<Value> = rows
                    .into_iter()
                    .skip(offset as usize)
                    .take(limit as usize)
                    .collect();
                (item, slice, String::new(), has_more, false)
            }
            Err(CsFail::Auth(detail)) => {
                let label = py_str_or_empty(item.get("name"));
                let label = if label.is_empty() {
                    "该服务".to_string()
                } else {
                    label
                };
                let err = if !detail.is_empty() && detail != "未配置凭据" {
                    format!("{label} 鉴权失败：{detail}，请更新 API Key 或账号密码")
                } else {
                    format!("需要在服务管理里填写 {label} 的账号密码或 API Key")
                };
                (item, Vec::new(), err, false, false)
            }
            Err(CsFail::Other(m)) => (item, Vec::new(), group_error_text(m), false, false),
        },
        Provider::Bitmagnet | Provider::Sehuatang => {
            let dsn = item_dsn(&item);
            let cache_key = (dsn.clone(), keyword.trim().to_lowercase());
            let (mut rows, mut requested, mut complete) = {
                let cache = DB_POOLS.lock().unwrap_or_else(|e| e.into_inner());
                match cache.get(&cache_key) {
                    Some(entry) if entry.born.elapsed().as_secs() <= CACHE_TTL_S => {
                        (entry.rows.clone(), entry.requested, entry.complete)
                    }
                    _ => (Vec::new(), 0, Some(false)),
                }
            };

            let mut fetch_err: Option<String> = None;
            loop {
                let want: i64 = if requested == 0 {
                    PAGE_CANDIDATES
                } else if complete != Some(false)
                    || requested >= MAX_CANDIDATES
                    || rank_rows(&keyword, rows.clone()).len() as i64 > offset
                {
                    break;
                } else {
                    let w = MAX_CANDIDATES.min(needed.max(requested * CANDIDATE_GROWTH));
                    if w <= requested {
                        break;
                    }
                    w
                };

                let res = match provider {
                    Provider::Bitmagnet => search_bm(state, &item, &keyword, want).await,
                    _ => search_sehua(state, &item, &keyword, want).await,
                };
                match res {
                    Ok((new_rows, comp)) => {
                        rows = new_rows;
                        requested = want;
                        complete = comp;
                        let mut cache = DB_POOLS.lock().unwrap_or_else(|e| e.into_inner());
                        if cache.len() >= CACHE_MAX
                            && let Some(oldest) = cache
                                .iter()
                                .min_by_key(|(_, e)| e.born)
                                .map(|(k, _)| k.clone())
                        {
                            cache.remove(&oldest);
                        }
                        cache.insert(
                            cache_key.clone(),
                            PoolEntry {
                                born: Instant::now(),
                                rows: rows.clone(),
                                requested,
                                complete,
                            },
                        );
                    }
                    Err(e) => {
                        fetch_err = Some(e);
                        break;
                    }
                }
            }

            if let Some(e) = fetch_err {
                return (item, Vec::new(), group_error_text(e), false, false);
            }

            let full = rank_rows(&keyword, rows);
            let truncated =
                complete.is_none() || (complete == Some(false) && requested >= MAX_CANDIDATES);
            let has_more = (full.len() as i64) > needed
                || (complete == Some(false) && requested < MAX_CANDIDATES);
            let page_rows: Vec<Value> = full
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect();
            (item, page_rows, String::new(), has_more, truncated)
        }
    }
}

pub async fn run_native_search(
    state: &CoreState,
    picked: &[Value],
    keyword: &str,
    offset: i64,
) -> Vec<serde_json::Map<String, Value>> {
    let offset = offset.max(0);
    let futures = picked
        .iter()
        .map(|item| run_one(state, item.clone(), keyword.to_string(), offset));
    let mut outcomes: Vec<(Value, Vec<Value>, String, bool, bool)> =
        futures::future::join_all(futures).await;

    let mut picked_pos: HashMap<String, (usize, usize)> = HashMap::new();
    let mut identities: Vec<Vec<Option<String>>> = Vec::new();
    for gi in 0..outcomes.len() {
        let mut g_idents = Vec::new();
        for ri in 0..outcomes[gi].1.len() {
            let ident = link_identity(&py_str_or_empty(outcomes[gi].1[ri].get("link")));
            if let Some(ref id) = ident {
                match picked_pos.get(id).copied() {
                    None => {
                        picked_pos.insert(id.clone(), (gi, ri));
                    }
                    Some((pgi, pri)) => {
                        let this_rich = metadata_rich(&outcomes[gi].1[ri]);
                        let cur_rich = metadata_rich(&outcomes[pgi].1[pri]);
                        if this_rich && !cur_rich {
                            let donor = outcomes[pgi].1[pri].clone();
                            merge_metadata(&mut outcomes[gi].1[ri], &donor);
                            picked_pos.insert(id.clone(), (gi, ri));
                        } else {
                            let donor = outcomes[gi].1[ri].clone();
                            merge_metadata(&mut outcomes[pgi].1[pri], &donor);
                        }
                    }
                }
            }
            g_idents.push(ident);
        }
        identities.push(g_idents);
    }

    let mut groups = Vec::new();
    for (gi, (item, rows, error, has_more, truncated)) in outcomes.into_iter().enumerate() {
        let kept: Vec<Value> = rows
            .into_iter()
            .enumerate()
            .filter_map(|(ri, row)| {
                let id_opt = &identities[gi][ri];
                match id_opt {
                    None => Some(row),
                    Some(id) => {
                        if picked_pos.get(id).copied() == Some((gi, ri)) {
                            Some(row)
                        } else {
                            None
                        }
                    }
                }
            })
            .map(|r| result_item(&r))
            .collect();
        groups.push(serde_json::Map::from_iter([
            ("id".into(), Value::String(py_str_or_empty(item.get("id")))),
            (
                "name".into(),
                Value::String(py_str_or_empty(item.get("name"))),
            ),
            ("error".into(), Value::String(error)),
            ("hasMore".into(), Value::Bool(has_more)),
            ("truncated".into(), Value::Bool(truncated)),
            ("items".into(), Value::Array(kept)),
        ]));
    }
    groups
}

pub fn search_services_payload(state: &CoreState) -> Value {
    let items: Vec<Value> = searchable_services(state)
        .iter()
        .map(|it| {
            json!({
                "id": py_str_or_empty(it.get("id")),
                "name": py_str_or_empty(it.get("name")),
                "categoryLabel": category_label(&py_str_or_empty(it.get("category"))),
                "notes": py_str_or_empty(it.get("notes")),
            })
        })
        .collect();
    json!({"items": items})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_identity_extracts_btih_and_ed2k() {
        let h = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            link_identity(&format!("magnet:?xt=urn:btih:{h}&dn=x")).as_deref(),
            Some(h.to_uppercase().as_str())
        );
        let ed2k_h = "1234567890abcdef1234567890abcdef";
        assert_eq!(
            link_identity(&format!("ed2k://|file|abc.mp4|1234|{ed2k_h}|/")).as_deref(),
            Some(ed2k_h.to_uppercase().as_str())
        );
        assert_eq!(link_identity("https://115.com/s/abc?password=x"), None);
    }

    #[test]
    fn password_and_result_item_rules() {
        assert_eq!(password_from_text("【解压密码】：abcd1234"), "abcd1234");
        assert_eq!(password_from_text("密码房 讨论"), "");
        let row = json!({"title": "", "link": " magnet:?xt=urn:btih:AA ", "size": "10", "seeders": "5", "previewImages": [" u1 ", ""]});
        let out = result_item(&row);
        assert_eq!(out["title"], "未命名资源");
        assert_eq!(out["size"], 10);
        assert_eq!(out["seeders"], 5);
        assert_eq!(out["previewImages"], json!(["u1"]));
    }

    #[test]
    fn provider_label_matching() {
        assert_eq!(
            resolve_provider(&json!({"name": "我的 Bitmagnet 库"})),
            Some(Provider::Bitmagnet)
        );
        assert_eq!(
            resolve_provider(&json!({"id": "cs", "database": "CloudSaver"})),
            Some(Provider::CloudSaver)
        );
        assert_eq!(resolve_provider(&json!({"name": "web"})), None);
    }

    #[test]
    fn link_password_priority_blank_skip_and_plus() {
        assert_eq!(
            link_password("https://115.com/s/x?pwd=first&password=main&code=third"),
            "main"
        );
        assert_eq!(
            link_password("https://115.com/s/x?password=&pwd=nonblank"),
            "nonblank"
        );
        assert_eq!(link_password("https://115.com/s/x?pwd=&code=last"), "last");
        assert_eq!(link_password("https://115.com/s/x?code=a+b"), "a b");
        assert_eq!(link_password("https://115.com/s/x?password=%20&pwd=fb"), "");
        assert_eq!(link_password("https://115.com/s/x"), "");
    }

    #[test]
    fn cs_base_falsy_port_omitted() {
        assert_eq!(cs_base(&json!({"host": "h", "port": 0})), "http://h");
        assert_eq!(cs_base(&json!({"host": "h", "port": false})), "http://h");
        assert_eq!(
            cs_base(&json!({"host": "h", "port": 8080})),
            "http://h:8080"
        );
    }

    #[test]
    fn where_clause_placeholders_sequential() {
        let ts = terms("SSIS-001 abc");
        let (sql, params) = where_clause("name", &ts, "search_string");
        assert_eq!(
            crate::keyword_sql::max_placeholder(&sql),
            params.len(),
            "sql={sql}"
        );
    }
}
