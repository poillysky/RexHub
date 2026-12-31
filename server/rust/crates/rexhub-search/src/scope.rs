use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use rexhub_core::avdb::{AvdbClient, TORRENT_LIMIT_MAX};
use rexhub_core::serde_util::parse_i64;
use rexhub_core::{ApiError, ApiResult, CoreState};

use crate::common::{py_str_or_empty, py_truthy};
use crate::pgutil::row_val_i64;
use crate::resource_service::{SearchParams, search_resources};

pub const SCOPE_MAX_PAGE: i64 = 100;
pub const SCOPE_MAX_PAGE_SIZE: i64 = 100;
pub const SCOPE_MAX_WANT: i64 = 5000;
const SCOPE_BUDGET_S: f64 = 35.0;
const SCOPE_BUDGET_MAX_S: f64 = 60.0;
const SCOPE_CACHE_TTL_S: u64 = 10;
const SCOPE_CACHE_MAX: usize = 64;
const SCOPE_SINGLEFLIGHT_TIMEOUT_S: f64 = 75.0;

fn scope_sources(scope_key: &str) -> Vec<&'static str> {
    match scope_key {
        "maker" => vec!["avdb", "bitmagnet", "sehuatang", "p2psearch"],
        _ => vec!["bitmagnet", "cloudsaver", "p2psearch"],
    }
}

fn source_label(src: &str) -> &'static str {
    match src {
        "bitmagnet" => "Bitmagnet",
        "cloudsaver" => "CloudSaver",
        "sehuatang" => "色花堂",
        "avdb" => "AVDB",
        "p2psearch" => "P2P Search",
        _ => "其他",
    }
}

struct CacheEntry {
    expires: Instant,
    val: Value,
}

struct Flight {
    tx: tokio::sync::watch::Sender<Option<Result<Value, ()>>>,
}

/// 单飞登记的守卫：首请求被取消/panic 时也要移除 inflight 并唤醒等待者，
/// 否则后续同参数请求会一直等到单飞超时（75s）才自行计算。
struct FlightGuard {
    key: String,
    flight: Arc<Flight>,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        {
            let mut inflight = SCOPE_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            if inflight
                .get(&self.key)
                .map(|cur| Arc::ptr_eq(cur, &self.flight))
                .unwrap_or(false)
            {
                inflight.remove(&self.key);
            }
        }
        // leader 被取消/panic 时未发送结果，通知等待者立即自行计算，避免阻塞到单飞超时。
        let pending = self.flight.tx.borrow().is_none();
        if pending {
            let _ = self.flight.tx.send(Some(Err(())));
        }
    }
}

static SCOPE_CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SCOPE_INFLIGHT: LazyLock<Mutex<HashMap<String, Arc<Flight>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Copy, Debug, Default)]
pub struct ScopeTestConfig {
    pub budget_s: Option<f64>,
    pub singleflight_timeout_s: Option<f64>,
}

#[allow(dead_code)]
pub fn clear_scope_caches() {
    SCOPE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    SCOPE_INFLIGHT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn time_cutoff(key: &str) -> Option<f64> {
    match key {
        "gt-1day" => Some(86400.0),
        "gt-7day" => Some(7.0 * 86400.0),
        "gt-31day" => Some(31.0 * 86400.0),
        "gt-365day" => Some(365.0 * 86400.0),
        _ => None,
    }
}

fn size_range(key: &str) -> Option<(i64, Option<i64>)> {
    let mb = 1024i64 * 1024;
    match key {
        "lt100mb" => Some((0, Some(100 * mb))),
        "gt100mb-lt500mb" => Some((100 * mb, Some(500 * mb))),
        "gt500mb-lt1gb" => Some((500 * mb, Some(1024 * mb))),
        "gt1gb-lt5gb" => Some((1024 * mb, Some(5 * 1024 * mb))),
        "gt5gb" => Some((5 * 1024 * mb, None)),
        _ => None,
    }
}

fn size_label(size: i64) -> String {
    if size <= 0 {
        return "0 B".to_string();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut n = size as f64;
    let mut idx = 0;
    while n >= 1024.0 && idx < units.len() - 1 {
        n /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} B", n as i64)
    } else {
        format!("{n:.1} {}", units[idx])
    }
}

#[derive(Clone)]
struct ParsedDt {
    ts: f64,
    date_str: String,
}

fn naive_to_parsed(dt: NaiveDateTime) -> ParsedDt {
    let utc = dt.and_utc();
    ParsedDt {
        ts: utc.timestamp() as f64,
        date_str: utc.format("%Y-%m-%d").to_string(),
    }
}

fn parse_epoch_datetime(f: f64) -> Option<ParsedDt> {
    if !f.is_finite() || f <= 0.0 {
        return None;
    }
    let secs_f = if f.abs() >= 1e11 { f / 1000.0 } else { f };
    if secs_f <= 0.0 || secs_f >= 1e11 {
        return None;
    }
    let secs = secs_f.trunc() as i64;
    let nanos = (((secs_f - secs as f64) * 1e9) as u32).min(999_999_999);
    DateTime::from_timestamp(secs, nanos).map(|d| ParsedDt {
        ts: d.timestamp() as f64 + d.timestamp_subsec_nanos() as f64 / 1e9,
        date_str: d.format("%Y-%m-%d").to_string(),
    })
}

fn parse_datetime(v: Option<&Value>) -> Option<ParsedDt> {
    if let Some(Value::Number(n)) = v {
        return parse_epoch_datetime(n.as_f64().unwrap_or(0.0));
    }
    let text = py_str_or_empty(v).trim().to_string();
    if text.is_empty() {
        return None;
    }
    if text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && let Ok(f) = text.parse::<f64>()
    {
        return parse_epoch_datetime(f);
    }
    let norm = text
        .strip_suffix('Z')
        .map(|s| format!("{s}+00:00"))
        .unwrap_or_else(|| text.clone());
    if let Ok(dt) = DateTime::parse_from_rfc3339(&norm) {
        // Python preserves the original tzinfo when formatting published.strftime('%Y-%m-%d').
        return Some(ParsedDt {
            ts: dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9,
            date_str: dt.format("%Y-%m-%d").to_string(),
        });
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y/%m/%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&norm, fmt) {
            return Some(ParsedDt {
                ts: dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9,
                date_str: dt.format("%Y-%m-%d").to_string(),
            });
        }
    }
    // Python datetime.fromisoformat also accepts naive ISO datetimes (e.g. '2025-06-13T09:20:10'),
    // treating them as UTC in _finish.
    if let Ok(dt) = NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(&text, "%Y-%m-%d %H:%M:%S%.f"))
        .or_else(|_| NaiveDateTime::parse_from_str(&text, "%Y/%m/%d %H:%M:%S%.f"))
    {
        return Some(naive_to_parsed(dt));
    }
    let chars: Vec<char> = text.chars().collect();
    let take_chars = |n: usize| -> String { chars.iter().take(n).collect() };
    for (s, fmt) in [
        (take_chars(19), "%Y-%m-%d %H:%M:%S"),
        (take_chars(19), "%Y/%m/%d %H:%M:%S"),
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(&s, fmt) {
            return Some(naive_to_parsed(dt));
        }
    }
    for (s, fmt) in [(take_chars(10), "%Y-%m-%d"), (take_chars(10), "%Y/%m/%d")] {
        if let Ok(d) = NaiveDate::parse_from_str(&s, fmt)
            && let Some(dt) = d.and_hms_opt(0, 0, 0)
        {
            return Some(naive_to_parsed(dt));
        }
    }
    None
}

fn passes_filters(item: &Value, filter_time: &str, filter_size: &str) -> bool {
    if filter_time != "all"
        && let Some(secs) = time_cutoff(filter_time)
    {
        let pub_ts = item
            .get("_published")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if pub_ts <= 0.0 {
            return false;
        }
        let age = Utc::now().timestamp() as f64 - pub_ts;
        if age > secs {
            return false;
        }
    }
    if filter_size != "all" {
        let (lo, hi) = size_range(filter_size).unwrap_or((0, None));
        let size = row_val_i64(item.get("sizeBytes"));
        if size <= 0 {
            return false;
        }
        if size < lo || hi.map(|h| size >= h).unwrap_or(false) {
            return false;
        }
    }
    true
}

struct MakeItemArgs<'a> {
    source: &'a str,
    category: &'a str,
    item_id: String,
    title: String,
    size_bytes: i64,
    published: Option<ParsedDt>,
    magnet: Option<String>,
    ed2k: Option<String>,
    links: Vec<Value>,
    thumb_url: Option<String>,
    info_hash: Option<String>,
    board_fid: Option<String>,
    resource_names: Vec<String>,
    resource_count: i64,
}

fn make_item(a: MakeItemArgs<'_>) -> Value {
    let size = a.size_bytes.max(0);
    let published_at = a.published.as_ref().map(|p| p.date_str.clone());
    let non_empty = |s: Option<String>| {
        s.filter(|x| !x.is_empty())
            .map(Value::String)
            .unwrap_or(Value::Null)
    };
    json!({
        "id": format!("{}:{}", a.source, a.item_id),
        "hash": non_empty(a.info_hash),
        "source": a.source,
        "sourceLabel": source_label(a.source),
        "category": a.category,
        "title": a.title,
        "sizeBytes": size,
        "sizeLabel": size_label(size),
        "publishedAt": published_at.map(Value::String).unwrap_or(Value::Null),
        "magnet": non_empty(a.magnet),
        "ed2k": non_empty(a.ed2k),
        "links": a.links,
        "thumbUrl": non_empty(a.thumb_url),
        "detailKind": Value::Null,
        "detailId": Value::Null,
        "boardFid": non_empty(a.board_fid),
        "resourceNames": a.resource_names,
        "resourceCount": a.resource_count,
        "_published": a.published.map(|p| json!(p.ts)).unwrap_or(Value::Null),
    })
}

fn cloudsaver_base_id(row: &Value, links: &[Value]) -> String {
    let id_raw = py_str_or_empty(row.get("id"));
    if !id_raw.is_empty() {
        return id_raw;
    }
    let title_raw = py_str_or_empty(row.get("title"));
    let first_url = links
        .first()
        .map(|l| py_str_or_empty(l.get("url")))
        .unwrap_or_default();
    sha1_hex16(&format!("{title_raw}{first_url}"))
}

fn sha1_hex16(input: &str) -> String {
    let mut msg = input.as_bytes().to_vec();
    let bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (slot, val) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(val);
        }
    }
    let hex = format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}",
        h[0], h[1], h[2], h[3], h[4]
    );
    hex[..16].to_string()
}

static KEYWORD_TERM_SEP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[,;，、；|｜/\n\r]+").unwrap());

fn keyword_terms(keyword: &str) -> Vec<String> {
    let raw = keyword.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for part in KEYWORD_TERM_SEP.split(raw) {
        let term = part.trim();
        if term.chars().count() < 2 {
            continue;
        }
        if !seen.insert(term.to_lowercase()) {
            continue;
        }
        out.push(term.to_string());
        if out.len() >= 2 {
            break;
        }
    }
    if out.is_empty() {
        vec![raw.to_string()]
    } else {
        out
    }
}

async fn fetch_bitmagnet(
    state: &CoreState,
    kw: &str,
    want: i64,
    sort_type: &str,
    filter_time: &str,
    filter_size: &str,
) -> Result<Vec<Value>, String> {
    if kw.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let data = crate::bm_client::search(
        state,
        kw,
        1,
        sort_type,
        filter_time,
        filter_size,
        Some(want + 20),
    )
    .await?;
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in data
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let ih = py_str_or_empty(row.get("hash"));
        let ih_alt = py_str_or_empty(row.get("infoHash"));
        let info_hash = if !ih.trim().is_empty() {
            ih.trim().to_string()
        } else {
            ih_alt.trim().to_string()
        };
        if info_hash.is_empty() || !seen.insert(info_hash.trim().to_uppercase()) {
            continue;
        }
        let name = py_str_or_empty(row.get("name"));
        let title_s = py_str_or_empty(row.get("title"));
        let title = if !name.is_empty() {
            name
        } else if !title_s.is_empty() {
            title_s
        } else {
            info_hash.clone()
        };
        let magnet = {
            let m1 = py_str_or_empty(row.get("magnet"));
            if !m1.is_empty() {
                Some(m1)
            } else {
                let m2 = py_str_or_empty(row.get("magnet_uri"));
                if m2.is_empty() { None } else { Some(m2) }
            }
        };
        out.push(make_item(MakeItemArgs {
            source: "bitmagnet",
            category: "torrent",
            item_id: info_hash.clone(),
            title,
            size_bytes: row_val_i64(row.get("size")),
            published: parse_datetime(row.get("created_at")),
            magnet,
            ed2k: None,
            links: Vec::new(),
            thumb_url: None,
            info_hash: Some(info_hash),
            board_fid: None,
            resource_names: Vec::new(),
            resource_count: 0,
        }));
    }
    out.truncate(want.max(0) as usize);
    Ok(out)
}

async fn fetch_cloudsaver(
    state: &CoreState,
    kw: &str,
    want: i64,
    filter_time: &str,
    filter_size: &str,
) -> Result<Vec<Value>, String> {
    let fetch_want = (if filter_time == "all" && filter_size == "all" {
        want
    } else {
        want * 3
    }) + 20;
    let terms = keyword_terms(kw);
    let mut datasets = Vec::new();
    if terms.len() <= 1 {
        let data = crate::cloudsaver_client::search(
            state,
            &terms.first().cloned().unwrap_or_default(),
            fetch_want,
        )
        .await?;
        datasets.push(data);
    } else {
        let futs: Vec<_> = terms
            .iter()
            .map(|t| crate::cloudsaver_client::search(state, t, fetch_want))
            .collect();
        for res in futures::future::join_all(futs).await {
            datasets.push(res?);
        }
    }

    let mut seen_rows: HashSet<String> = HashSet::new();
    let mut rows: Vec<Value> = Vec::new();
    for data in datasets {
        for row in data
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let row_id = py_str_or_empty(row.get("id"));
            let title_key = py_str_or_empty(row.get("title"));
            let first_url = row
                .get("links")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .map(|l| py_str_or_empty(l.get("url")))
                .unwrap_or_default();
            let uid = if row_id.trim().is_empty() {
                format!("{}|{}", title_key.trim(), first_url.trim())
            } else {
                row_id.trim().to_string()
            };
            if !uid.is_empty() && !seen_rows.insert(uid) {
                continue;
            }
            rows.push(row.clone());
        }
    }

    let mut items = Vec::new();
    for row in rows {
        let mut links: Vec<Value> = Vec::new();
        let mut magnet: Option<String> = None;
        for link in row
            .get("links")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let url = py_str_or_empty(link.get("url")).trim().to_string();
            if url.is_empty() {
                continue;
            }
            let label_raw = py_str_or_empty(link.get("label"));
            let label = if label_raw.is_empty() {
                let lt = py_str_or_empty(link.get("type"));
                if lt.is_empty() {
                    "链接".to_string()
                } else {
                    lt
                }
            } else {
                label_raw
            };
            links.push(json!({
                "label": label,
                "url": url,
                "password": py_str_or_empty(link.get("password")).trim(),
            }));
            if magnet.is_none() && url.starts_with("magnet:") {
                magnet = Some(url.clone());
            }
        }
        if links.is_empty() {
            continue;
        }
        let title_raw = py_str_or_empty(row.get("title"));
        let base_id = cloudsaver_base_id(&row, &links);
        let item = make_item(MakeItemArgs {
            source: "cloudsaver",
            category: "pan",
            item_id: base_id,
            title: if title_raw.is_empty() {
                "未命名资源".to_string()
            } else {
                title_raw
            },
            size_bytes: 0,
            published: parse_datetime(row.get("datetime")),
            magnet,
            ed2k: None,
            links,
            thumb_url: None,
            info_hash: None,
            board_fid: None,
            resource_names: Vec::new(),
            resource_count: 0,
        });
        if passes_filters(&item, filter_time, filter_size) {
            items.push(item);
        }
    }
    items.truncate(want.max(0) as usize);
    Ok(items)
}

fn sehuatang_published(row: &Value) -> Option<ParsedDt> {
    parse_datetime(row.get("published_at")).or_else(|| parse_datetime(row.get("created_at")))
}

fn scope_link_label(url: &str, hint: &str) -> String {
    if url.starts_with("ed2k://")
        && let Some(ed) = crate::pack::parse_ed2k_link(url)
    {
        let name = py_str_or_empty(ed.get("filename"));
        if !name.trim().is_empty() {
            return name;
        }
    }
    if url.starts_with("magnet:")
        && let Some(mg) = crate::pack::parse_magnet_link(url)
    {
        let name = py_str_or_empty(mg.get("filename"));
        if !name.trim().is_empty() {
            return name;
        }
    }
    if !hint.trim().is_empty() {
        return hint.trim().to_string();
    }
    "链接".to_string()
}

fn build_scope_links(pairs: &[(String, String)]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (url, hint) in pairs {
        let u = url.trim();
        if !crate::pack::is_public_download_link(Some(u)) {
            continue;
        }
        if !seen.insert(u.to_string()) {
            continue;
        }
        let label = scope_link_label(u, hint);
        out.push(json!({"label": label, "url": u, "password": ""}));
    }
    out
}

const SEHUATANG_POST_LINKS_SQL: &str = "\
SELECT l.hash AS match_hash, l2.link AS link, COALESCE(l2.filename, '') AS filename \
FROM (SELECT DISTINCT hash, forum_id, tid FROM article_links WHERE hash = ANY($1::text[]) AND COALESCE(hash, '') <> '') l \
JOIN article a ON a.forum_id = l.forum_id AND a.tid = l.tid AND a.rejected = false \
JOIN article_links l2 ON l2.forum_id = l.forum_id AND l2.tid = l.tid AND COALESCE(l2.link, '') <> '' \
ORDER BY l.tid ASC, l2.row_index ASC, l2.is_primary DESC, l2.ordinal ASC, l2.id ASC";

async fn fetch_post_links_by_hashes(
    state: &CoreState,
    hashes: &[String],
) -> HashMap<String, Vec<(String, String)>> {
    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    if hashes.is_empty() {
        return out;
    }
    let Ok(Some(pool)) = state.pg.pool(&state.settings, "resource_db").await else {
        return out;
    };
    let params = [crate::pgutil::PgParam::TextArray(hashes.to_vec())];
    let Ok(rows) =
        crate::pgutil::pg_query_rows(&pool, SEHUATANG_POST_LINKS_SQL, &params, Some(4000), false)
            .await
    else {
        return out;
    };
    for r in &rows {
        let mh = crate::pgutil::row_str(r, "match_hash")
            .trim()
            .to_uppercase();
        let link = crate::pgutil::row_str(r, "link").trim().to_string();
        let hint = crate::pgutil::row_str(r, "filename").trim().to_string();
        if mh.is_empty() || !crate::pack::is_public_download_link(Some(&link)) {
            continue;
        }
        let entry = out.entry(mh).or_default();
        if !entry.iter().any(|(u, _)| u == &link) {
            entry.push((link, hint));
        }
    }
    out
}

async fn fetch_sehuatang(
    state: &CoreState,
    kw: &str,
    want: i64,
    sort_type: &str,
    filter_time: &str,
    filter_size: &str,
) -> Result<Vec<Value>, String> {
    if kw.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let mut items: Vec<Value> = Vec::new();
    let mut fallbacks: Vec<Vec<(String, String)>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut page = 1i64;
    let step = 20i64;
    while (items.len() as i64) < want {
        let sp = SearchParams {
            keyword: kw.to_string(),
            p: page,
            ps: step,
            sort_type: sort_type.to_string(),
            filter_time: filter_time.to_string(),
            filter_size: filter_size.to_string(),
            match_mode: "exact".to_string(),
            with_total_count: false,
            count_only: false,
            prefer_chinese: false,
            prefer_crack: false,
            japan_censored: false,
            region: None,
            include_optional_boards: true,
            ai_fast: false,
        };
        let data = match search_resources(state, &sp).await {
            Ok(d) => d,
            Err(e) => {
                if !items.is_empty() {
                    break;
                }
                let msg = e.db_msg();
                if crate::pgutil::is_timeout_msg(msg) || msg.contains("超时") {
                    return Err("色花堂搜索超时".to_string());
                }
                return Err(msg.to_string());
            }
        };
        let rows = data
            .get("resources")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let n_rows = rows.len();
        for row in rows {
            let link = py_str_or_empty(row.get("ed2k_link")).trim().to_string();
            let magnet_from_links = row
                .get("ed2k_links")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|x| py_str_or_empty(Some(x)))
                .find(|s| s.starts_with("magnet:"))
                .unwrap_or_default();
            let rh = py_str_or_empty(row.get("hash")).trim().to_string();
            let rname = py_str_or_empty(row.get("name"));
            let hard_id = if !rh.is_empty() {
                rh.clone()
            } else if !link.is_empty() {
                link.clone()
            } else {
                rname.clone()
            };
            let rtitle = py_str_or_empty(row.get("title"));
            let title = if !rtitle.is_empty() {
                rtitle
            } else if !rname.is_empty() {
                rname.clone()
            } else {
                hard_id.clone()
            };
            // 色花堂按帖子维度去重：同一 hash 出现在不同帖子时都要保留，不得互相拦截。
            let forum_id = py_str_or_empty(row.get("forum_id")).trim().to_string();
            let tid = row.get("tid").and_then(Value::as_i64).unwrap_or(0);
            let post_key = if tid > 0 {
                format!("{forum_id}:{tid}")
            } else {
                String::new()
            };
            let identity = if post_key.is_empty() {
                hard_id.clone()
            } else {
                format!("{post_key}#{hard_id}")
            };
            if hard_id.is_empty() || !seen.insert(identity.clone()) {
                continue;
            }
            let magnet = if !magnet_from_links.is_empty() {
                Some(magnet_from_links)
            } else if link.starts_with("magnet:") {
                Some(link.clone())
            } else {
                None
            };
            let ed2k = if link.starts_with("ed2k://") {
                Some(link.clone())
            } else {
                None
            };
            let mut fb: Vec<(String, String)> = Vec::new();
            if !link.is_empty() {
                fb.push((link.clone(), rname.clone()));
            }
            if let Some(arr) = row.get("ed2k_links").and_then(Value::as_array) {
                for x in arr {
                    let u = py_str_or_empty(Some(x)).trim().to_string();
                    if !u.is_empty() && !fb.iter().any(|(existing, _)| existing == &u) {
                        fb.push((u, rname.clone()));
                    }
                }
            }
            let thumb = row
                .get("preview_images")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .map(|v| py_str_or_empty(Some(v)))
                .filter(|s| !s.is_empty());
            let board_fid = {
                let f = py_str_or_empty(row.get("board_fid")).trim().to_string();
                if f.is_empty() { None } else { Some(f) }
            };
            let resource_names: Vec<String> = row
                .get("resource_names")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|x| py_str_or_empty(Some(x)))
                        .filter(|s| !s.trim().is_empty())
                        .collect()
                })
                .unwrap_or_default();
            items.push(make_item(MakeItemArgs {
                source: "sehuatang",
                category: "torrent",
                item_id: identity,
                title,
                size_bytes: row_val_i64(row.get("size")),
                published: sehuatang_published(&row),
                magnet,
                ed2k,
                links: Vec::new(),
                thumb_url: thumb,
                info_hash: if rh.trim().is_empty() {
                    None
                } else {
                    Some(rh.trim().to_string())
                },
                board_fid,
                resource_names,
                resource_count: row_val_i64(row.get("resource_count")),
            }));
            fallbacks.push(fb);
        }
        if n_rows < step as usize {
            break;
        }
        page += 1;
        if page > 200 {
            break;
        }
    }
    items.truncate(want.max(0) as usize);
    fallbacks.truncate(items.len());
    let mut hashes: Vec<String> = items
        .iter()
        .map(|it| py_str_or_empty(it.get("hash")).trim().to_uppercase())
        .filter(|h| !h.is_empty())
        .collect();
    hashes.sort();
    hashes.dedup();
    let post_map = fetch_post_links_by_hashes(state, &hashes).await;
    for (idx, item) in items.iter_mut().enumerate() {
        let h = py_str_or_empty(item.get("hash")).trim().to_uppercase();
        let pairs: &[(String, String)] = match post_map.get(&h) {
            Some(post) if !post.is_empty() => post.as_slice(),
            _ => fallbacks.get(idx).map(|v| v.as_slice()).unwrap_or(&[]),
        };
        if let Some(obj) = item.as_object_mut() {
            obj.insert("links".to_string(), Value::Array(build_scope_links(pairs)));
        }
    }
    Ok(items)
}

async fn fetch_avdb(
    state: &CoreState,
    kw: &str,
    want: i64,
    filter_time: &str,
    filter_size: &str,
) -> Result<Vec<Value>, String> {
    let client = AvdbClient::new(state);
    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut page = 1i64;
    let step = TORRENT_LIMIT_MAX;
    while (items.len() as i64) < want {
        let data = client
            .fetch_torrents(kw, page, step, false)
            .await
            .map_err(|e| e.detail_str().unwrap_or("AVDB 查询失败").to_string())?;
        let rows = data
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let n_rows = rows.len();
        let has_more = data.get("hasMore").map(py_truthy).unwrap_or(false);
        for row in rows {
            let download = py_str_or_empty(row.get("downloadUrl")).trim().to_string();
            let row_id = py_str_or_empty(row.get("id"));
            let row_num = py_str_or_empty(row.get("number"));
            let dedupe_key = if !row_id.trim().is_empty() {
                row_id.trim().to_string()
            } else if !download.is_empty() {
                download.clone()
            } else {
                row_num.trim().to_string()
            };
            let title_raw = py_str_or_empty(row.get("title"));
            let title = if !title_raw.is_empty() {
                title_raw
            } else if !row_num.is_empty() {
                row_num
            } else {
                "未命名资源".to_string()
            };
            if !dedupe_key.is_empty() && !seen.insert(dedupe_key.clone()) {
                continue;
            }
            let links = if !download.is_empty()
                && !download.starts_with("magnet:")
                && !download.starts_with("ed2k://")
            {
                vec![json!({"label": "下载", "url": download, "password": ""})]
            } else {
                Vec::new()
            };
            let magnet = if download.starts_with("magnet:") {
                Some(download.clone())
            } else {
                None
            };
            let ed2k = if download.starts_with("ed2k://") {
                Some(download)
            } else {
                None
            };
            let thumb = row
                .get("previewImage")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let item_id = if dedupe_key.is_empty() {
                "item".to_string()
            } else {
                dedupe_key
            };
            let item = make_item(MakeItemArgs {
                source: "avdb",
                category: "torrent",
                item_id: format!("{item_id}#{}", items.len()),
                title,
                size_bytes: row_val_i64(row.get("sizeBytes")),
                published: parse_datetime(row.get("postTime")),
                magnet,
                ed2k,
                links,
                thumb_url: thumb,
                info_hash: None,
                board_fid: None,
                resource_names: Vec::new(),
                resource_count: 0,
            });
            if !passes_filters(&item, filter_time, filter_size) {
                continue;
            }
            items.push(item);
            if (items.len() as i64) >= want {
                break;
            }
        }
        if !has_more || n_rows == 0 {
            break;
        }
        page += 1;
        if page > 500 {
            break;
        }
    }
    items.truncate(want.max(0) as usize);
    Ok(items)
}

async fn fetch_p2psearch(
    state: &CoreState,
    kw: &str,
    want: i64,
    filter_size: &str,
) -> Result<Vec<Value>, String> {
    if kw.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let limit = (want * 2).clamp(20, 200);
    let rows = crate::p2p_client::search(state, kw, limit, 5, "smart").await?;
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in rows {
        let info_hash = py_str_or_empty(row.get("hash")).trim().to_uppercase();
        if info_hash.is_empty() || !seen.insert(info_hash.clone()) {
            continue;
        }
        let ed2k = py_str_or_empty(row.get("ed2k")).trim().to_string();
        // 优先使用上游返回的 magnet；缺失且无 ed2k 时用 40 位 info hash 兜底拼磁力链，
        // 避免 P2P Search 条目在前端因没有任何下载链接而显示“暂无可用下载链接”。
        let raw_magnet = py_str_or_empty(row.get("magnet")).trim().to_string();
        let fallback_magnet = if ed2k.is_empty()
            && info_hash.len() == 40
            && info_hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            format!("magnet:?xt=urn:btih:{info_hash}")
        } else {
            String::new()
        };
        let magnet = if raw_magnet.starts_with("magnet:") {
            Some(raw_magnet)
        } else if !fallback_magnet.is_empty() {
            Some(fallback_magnet)
        } else {
            None
        };
        let title_raw = py_str_or_empty(row.get("filename"));
        let title_alt = py_str_or_empty(row.get("title"));
        let title = if !title_raw.is_empty() {
            title_raw
        } else if !title_alt.is_empty() {
            title_alt
        } else {
            info_hash.clone()
        };
        let item = make_item(MakeItemArgs {
            source: "p2psearch",
            category: "torrent",
            item_id: info_hash.clone(),
            title,
            size_bytes: row_val_i64(row.get("size")),
            published: None,
            magnet,
            ed2k: if ed2k.is_empty() { None } else { Some(ed2k) },
            links: Vec::new(),
            thumb_url: None,
            info_hash: Some(info_hash),
            board_fid: None,
            resource_names: Vec::new(),
            resource_count: 0,
        });
        if !passes_filters(&item, "all", filter_size) {
            continue;
        }
        out.push(item);
        if (out.len() as i64) >= want {
            break;
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn cache_key_str(
    scope_key: &str,
    kw_lower: &str,
    page: i64,
    page_size: i64,
    sort_key: &str,
    filter_time: &str,
    filter_size: &str,
    source: &str,
) -> String {
    json!([
        scope_key,
        kw_lower,
        page,
        page_size,
        sort_key,
        filter_time,
        filter_size,
        source
    ])
    .to_string()
}

pub async fn run_scope_search(state: &CoreState, args: &Value) -> ApiResult<Value> {
    run_scope_search_with_cfg(state, args, &ScopeTestConfig::default()).await
}

pub(crate) async fn run_scope_search_with_cfg(
    state: &CoreState,
    args: &Value,
    cfg: &ScopeTestConfig,
) -> ApiResult<Value> {
    let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or("movie");
    let scope_key = if matches!(scope_raw, "movie" | "maker") {
        scope_raw
    } else {
        "movie"
    };
    let kw = py_str_or_empty(args.get("keyword")).trim().to_string();
    if kw.is_empty() {
        return Err(ApiError::bad_request("关键词不能为空"));
    }
    let page = args.get("page").and_then(parse_i64).unwrap_or(1);
    let page_size = args.get("page_size").and_then(parse_i64).unwrap_or(20);
    if !(1..=SCOPE_MAX_PAGE).contains(&page) {
        return Err(ApiError::bad_request(format!(
            "页码超出允许范围（1-{SCOPE_MAX_PAGE}）"
        )));
    }
    if !(1..=SCOPE_MAX_PAGE_SIZE).contains(&page_size) {
        return Err(ApiError::bad_request(format!(
            "每页条数超出允许范围（1-{SCOPE_MAX_PAGE_SIZE}）"
        )));
    }
    let sort_raw = args
        .get("sort_type")
        .and_then(Value::as_str)
        .unwrap_or("relevance");
    let sort_key = if matches!(sort_raw, "relevance" | "date" | "size") {
        sort_raw
    } else {
        "relevance"
    };
    let filter_time = args
        .get("filter_time")
        .and_then(Value::as_str)
        .unwrap_or("all");
    let filter_size = args
        .get("filter_size")
        .and_then(Value::as_str)
        .unwrap_or("all");
    let source = args.get("source").and_then(Value::as_str).unwrap_or("all");

    let ckey = cache_key_str(
        scope_key,
        &kw.to_lowercase(),
        page,
        page_size,
        sort_key,
        filter_time,
        filter_size,
        source,
    );

    {
        let mut cache = SCOPE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(entry) = cache.get(&ckey)
            && entry.expires > now
        {
            return Ok(entry.val.clone());
        }
        cache.remove(&ckey);
    }

    let (flight, is_leader) = {
        let mut inflight = SCOPE_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = inflight.get(&ckey) {
            (existing.clone(), false)
        } else {
            let (tx, _rx) = tokio::sync::watch::channel(None);
            let f = Arc::new(Flight { tx });
            inflight.insert(ckey.clone(), f.clone());
            (f, true)
        }
    };

    if !is_leader {
        let mut rx = flight.tx.subscribe();
        let wait_timeout = Duration::from_secs_f64(
            cfg.singleflight_timeout_s
                .unwrap_or(SCOPE_SINGLEFLIGHT_TIMEOUT_S)
                .max(0.01),
        );
        let got = tokio::time::timeout(wait_timeout, async {
            loop {
                match rx.borrow().clone() {
                    Some(Ok(v)) => return Some(v),
                    Some(Err(())) => return None,
                    None => {}
                }
                if rx.changed().await.is_err() {
                    return None;
                }
            }
        })
        .await;
        if let Ok(Some(val)) = got {
            return Ok(val);
        }
        return Ok(compute_scope_search(
            state,
            scope_key,
            &kw,
            page,
            page_size,
            sort_key,
            filter_time,
            filter_size,
            source,
            cfg.budget_s,
        )
        .await);
    }

    let _guard = FlightGuard {
        key: ckey.clone(),
        flight: flight.clone(),
    };
    let result = compute_scope_search(
        state,
        scope_key,
        &kw,
        page,
        page_size,
        sort_key,
        filter_time,
        filter_size,
        source,
        cfg.budget_s,
    )
    .await;

    let no_errors = result
        .get("sourceErrors")
        .and_then(Value::as_object)
        .map(|o| o.is_empty())
        .unwrap_or(true);
    if no_errors {
        let mut cache = SCOPE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        cache.retain(|_, e| e.expires > now);
        if cache.len() >= SCOPE_CACHE_MAX
            && !cache.contains_key(&ckey)
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, e)| e.expires)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            ckey.clone(),
            CacheEntry {
                expires: now + Duration::from_secs(SCOPE_CACHE_TTL_S),
                val: result.clone(),
            },
        );
    }

    // 先广播结果再销毁守卫；等待者即使抢在移除前订阅也能直接拿到结果。
    let _ = flight.tx.send(Some(Ok(result.clone())));
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
async fn compute_scope_search(
    state: &CoreState,
    scope_key: &str,
    kw: &str,
    page: i64,
    page_size: i64,
    sort_key: &str,
    filter_time: &str,
    filter_size: &str,
    source: &str,
    budget_override: Option<f64>,
) -> Value {
    let want = SCOPE_MAX_WANT.min(page * page_size + 1);
    let budget_s = budget_override
        .unwrap_or_else(|| (SCOPE_BUDGET_S + (page - 1) as f64 * 2.0).min(SCOPE_BUDGET_MAX_S));
    let all_sources = scope_sources(scope_key);
    let sources: Vec<&'static str> = if source != "all" && all_sources.contains(&source) {
        all_sources
            .iter()
            .copied()
            .filter(|s| *s == source)
            .collect()
    } else {
        all_sources
    };

    let mut joinset: JoinSet<(String, Result<Vec<Value>, String>)> = JoinSet::new();
    let mut names_by_task: HashMap<tokio::task::Id, &'static str> = HashMap::new();
    for &name in &sources {
        let st = state.clone();
        let k = kw.to_string();
        let sort_t = sort_key.to_string();
        let ft = filter_time.to_string();
        let fs = filter_size.to_string();
        let handle = joinset.spawn(async move {
            let r = match name {
                "bitmagnet" => fetch_bitmagnet(&st, &k, want, &sort_t, &ft, &fs).await,
                "cloudsaver" => fetch_cloudsaver(&st, &k, want, &ft, &fs).await,
                "sehuatang" => fetch_sehuatang(&st, &k, want, &sort_t, &ft, &fs).await,
                "avdb" => fetch_avdb(&st, &k, want, &ft, &fs).await,
                "p2psearch" => fetch_p2psearch(&st, &k, want, &fs).await,
                _ => Ok(Vec::new()),
            };
            (name.to_string(), r)
        });
        names_by_task.insert(handle.id(), name);
    }

    let mut results: HashMap<String, Vec<Value>> = HashMap::new();
    let mut source_errors: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();

    let collect = async {
        while let Some(joined) = joinset.join_next_with_id().await {
            match joined {
                Ok((id, (name, res))) => {
                    names_by_task.remove(&id);
                    match res {
                        Ok(items) => {
                            results.insert(name, items);
                        }
                        Err(e) => {
                            source_errors.insert(name, e);
                        }
                    }
                }
                Err(err) => {
                    names_by_task.remove(&err.id());
                }
            }
        }
    };

    if tokio::time::timeout(Duration::from_secs_f64(budget_s.max(0.001)), collect)
        .await
        .is_err()
    {
        joinset.abort_all();
    }

    // Any source still not completed (not in results and not already errored) timed out (or panicked).
    for name in &sources {
        if !results.contains_key(*name) && !source_errors.contains_key(*name) {
            source_errors.insert((*name).to_string(), "搜索超时".to_string());
        }
    }

    let mut merged: Vec<Value> = Vec::new();
    if sort_key == "relevance" {
        let queues: Vec<&[Value]> = sources
            .iter()
            .map(|n| results.get(*n).map(|v| v.as_slice()).unwrap_or(&[]))
            .collect();
        let mut row = 0usize;
        loop {
            let mut appended = false;
            for q in &queues {
                if row < q.len() {
                    merged.push(q[row].clone());
                    appended = true;
                }
            }
            if !appended {
                break;
            }
            row += 1;
        }
    } else {
        for name in &sources {
            if let Some(q) = results.get(*name) {
                merged.extend(q.iter().cloned());
            }
        }
    }

    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut deduped: Vec<Value> = Vec::new();
    for item in merged {
        let source = py_str_or_empty(item.get("source"));
        let hash = py_str_or_empty(item.get("hash")).trim().to_uppercase();
        let first_url = item
            .get("links")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .map(|l| py_str_or_empty(l.get("url")))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                ["magnet", "ed2k"]
                    .iter()
                    .map(|k| py_str_or_empty(item.get(*k)))
                    .find(|s| !s.is_empty())
            })
            .unwrap_or_default();
        // 合理去重：色花堂按帖子保留（同 hash 不同帖子不合并）；有 hash 的资源按 hash 合并；
        // 无 hash 的资源按「标题+大小+首个链接」去重，避免同名同大小但链接不同的资源被误删。
        let key = if source == "sehuatang" {
            (
                "sehuatang-post".to_string(),
                py_str_or_empty(item.get("id")),
            )
        } else if !hash.is_empty() {
            ("hash".to_string(), hash)
        } else {
            (
                "link".to_string(),
                format!(
                    "{}|{}|{}",
                    py_str_or_empty(item.get("title")).trim().to_lowercase(),
                    row_val_i64(item.get("sizeBytes")),
                    first_url
                ),
            )
        };
        if seen.insert(key) {
            deduped.push(item);
        }
    }

    if sort_key == "relevance" {
        let rank_terms = keyword_terms(kw);
        let rank_of = |it: &Value| -> (i64, i64) {
            let title = py_str_or_empty(it.get("title"));
            let rank = rank_terms
                .iter()
                .map(|t| rexhub_text::keywords::name_rank(&title, t))
                .min()
                .unwrap_or(6);
            (rank, title.chars().count() as i64)
        };
        deduped.sort_by(|a, b| {
            let (ra, la) = rank_of(a);
            let (rb, lb) = rank_of(b);
            ra.cmp(&rb).then(la.cmp(&lb))
        });
    } else if sort_key == "size" {
        deduped.sort_by_key(|it| std::cmp::Reverse(row_val_i64(it.get("sizeBytes"))));
    } else if sort_key == "date" {
        deduped.sort_by(|a, b| {
            let ta = a.get("_published").and_then(Value::as_f64).unwrap_or(0.0);
            let tb = b.get("_published").and_then(Value::as_f64).unwrap_or(0.0);
            tb.partial_cmp(&ta).unwrap_or(std::cmp::Ordering::Equal)
        });
    }

    let offset = ((page - 1) * page_size).max(0) as usize;
    let mut page_items: Vec<Value> = deduped
        .iter()
        .skip(offset)
        .take(page_size as usize)
        .cloned()
        .collect();
    for item in page_items.iter_mut() {
        if let Some(obj) = item.as_object_mut() {
            obj.remove("_published");
        }
    }

    let raw_more = sources.iter().any(|n| {
        results
            .get(*n)
            .map(|q| q.len() as i64 >= want)
            .unwrap_or(false)
    });
    let has_more = (deduped.len() as i64) > offset as i64 + page_items.len() as i64 || raw_more;

    json!({
        "scope": scope_key,
        "keyword": kw,
        "page": page,
        "sourceErrors": source_errors,
        "items": page_items,
        "hasMore": has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_datetime_keeps_local_offset_date_and_parses_naive_t() {
        let p = parse_datetime(Some(&json!("2025-08-02T05:00:00+08:00"))).unwrap();
        assert_eq!(p.date_str, "2025-08-02");
        let expect_ts = DateTime::parse_from_rfc3339("2025-08-02T05:00:00+08:00")
            .unwrap()
            .timestamp() as f64;
        assert_eq!(p.ts, expect_ts);

        let n = parse_datetime(Some(&json!("2025-06-13T09:20:10"))).unwrap();
        assert_eq!(n.date_str, "2025-06-13");
        let expected_naive = chrono::NaiveDate::from_ymd_opt(2025, 6, 13)
            .unwrap()
            .and_hms_opt(9, 20, 10)
            .unwrap()
            .and_utc()
            .timestamp() as f64;
        assert_eq!(n.ts, expected_naive);

        let d = parse_datetime(Some(&json!("2025/06/08 10:00:00"))).unwrap();
        assert_eq!(d.date_str, "2025-06-08");
        assert!(parse_datetime(Some(&json!("not-a-date"))).is_none());
        assert!(parse_datetime(Some(&Value::Null)).is_none());
    }

    #[test]
    fn parse_datetime_epoch_strings_and_millis_numbers() {
        // 2026-01-01 00:00:00 UTC
        let sec_ts = 1_767_225_600.0f64;
        for v in [
            json!("1767225600"),
            json!("1767225600000"),
            json!(1_767_225_600i64),
            json!(1_767_225_600_000i64),
            json!("1767225600.5"),
        ] {
            let p = parse_datetime(Some(&v)).unwrap_or_else(|| panic!("failed for {v}"));
            assert_eq!(p.date_str, "2026-01-01", "input={v}");
            if !v.as_str().unwrap_or("").contains('.') {
                assert!(
                    (p.ts - sec_ts).abs() < 0.001,
                    "ts mismatch for {v}: {}",
                    p.ts
                );
            }
        }
        assert!(parse_datetime(Some(&json!("0"))).is_none());
        assert!(parse_datetime(Some(&json!("-1767225600"))).is_none());
        assert!(parse_datetime(Some(&json!("99999999999999999999"))).is_none());
        assert!(parse_datetime(Some(&json!(1e15))).is_none());
    }

    #[test]
    fn sehuatang_published_prefers_publish_date_then_created_at() {
        let row = json!({"published_at": "2026-09-21", "created_at": 1_798_000_000i64});
        assert_eq!(sehuatang_published(&row).unwrap().date_str, "2026-09-21");
        for empty_pub in [Value::Null, json!(""), json!("   ")] {
            let r2 = json!({"published_at": empty_pub, "created_at": "2026-12-23 10:00:00"});
            assert_eq!(sehuatang_published(&r2).unwrap().date_str, "2026-12-23");
        }
        assert!(sehuatang_published(&json!({"published_at": Value::Null})).is_none());
    }

    #[test]
    fn cloudsaver_base_id_is_stable_and_has_no_insert_seq() {
        let links = vec![json!({"url": "https://115.com/s/abc", "label": "115"})];
        let r1 = json!({"id": "msg-42", "title": "同名"});
        assert_eq!(cloudsaver_base_id(&r1, &links), "msg-42");
        let r_no_id = json!({"title": "同名"});
        let b1 = cloudsaver_base_id(&r_no_id, &links);
        let b2 = cloudsaver_base_id(&r_no_id, &links);
        assert_eq!(b1, b2);
        assert_eq!(b1.len(), 16);
        assert!(b1.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!b1.contains('#'));
        let links2 = vec![json!({"url": "https://115.com/s/other"})];
        assert_ne!(cloudsaver_base_id(&r_no_id, &links2), b1);
        assert_eq!(sha1_hex16("abc"), "a9993e364706816a");
        assert_eq!(sha1_hex16(""), "da39a3ee5e6b4b0d");
    }

    #[test]
    fn build_scope_links_keeps_all_public_deduped_in_order() {
        let ed1 = "ed2k://|file|FileA.mkv|1048576|0123456789ABCDEF0123456789ABCD01|/";
        let ed2 = "ed2k://|file|FileB.mkv|1048576|0123456789ABCDEF0123456789ABCD02|/";
        let mg = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=MagA.mp4";
        let s115 = "https://115.com/s/sw123?password=p";
        let pairs = vec![
            (ed1.to_string(), "fallback".to_string()),
            (ed2.to_string(), String::new()),
            (mg.to_string(), String::new()),
            (s115.to_string(), "115 分享".to_string()),
            ("unavailable://dead".to_string(), String::new()),
            (ed1.to_string(), "dup".to_string()),
        ];
        let links = build_scope_links(&pairs);
        assert_eq!(links.len(), 4, "{links:?}");
        assert_eq!(
            links[0],
            json!({"label": "FileA.mkv", "url": ed1, "password": ""})
        );
        assert_eq!(links[1]["label"], json!("FileB.mkv"));
        assert_eq!(links[2]["label"], json!("MagA.mp4"));
        assert_eq!(links[3]["label"], json!("115 分享"));
        assert_eq!(links[3]["password"], json!(""));
        assert!(
            build_scope_links(&[("https://other.example/x".to_string(), "x".to_string())])
                .is_empty()
        );
    }
}
