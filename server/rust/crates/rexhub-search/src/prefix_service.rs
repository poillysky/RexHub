use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use regex::Regex;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgRow;

use rexhub_core::CoreState;
use rexhub_text::av::{
    code_sort_key, is_western_studio_prefix, std_code_key, std_code_key_default,
};

use crate::common::{escape_ilike, py_str_or_empty};
use crate::pack::{
    image_url_matches_maker_code, is_jacket_cover_url, own_maker_codes_for_index_row,
    pick_covers_for_code,
};
use crate::pgutil::{
    PgParam, RESOURCE_DB_UNAVAILABLE, pg_query_rows, row_str, row_str_vec, row_ts_iso, ts_millis,
};
use crate::region::{board_fid_allowed, forum_region_by_key, normalize_search_region};

const PREFIX_SCAN_ROW_CAP: i64 = 20000;
const PREFIX_SCAN_TIMEOUT_MS: u64 = 20_000;
const PREFIX_CACHE_TTL_S: u64 = 300;
const PREFIX_CACHE_MAX: usize = 256;

static CACHE: LazyLock<Mutex<HashMap<String, (Instant, Value)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SCAN_SEM: LazyLock<tokio::sync::Semaphore> =
    LazyLock::new(|| tokio::sync::Semaphore::new(4));

static FLAKY_HOST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)xms45\.com|imghost\.biz|gifyu\.com|imagetwist\.com").unwrap()
});
static JAPAN_CENSORED_STYLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9]{1,11}$").unwrap());

const BT_BOARD_ROOTS: [&str; 11] = [
    "2", "36", "37", "38", "39", "103", "104", "107", "151", "152", "160",
];

fn is_fc2_prefix(prefix: &str) -> bool {
    matches!(prefix.trim().to_uppercase().as_str(), "FC2" | "FC2PPV")
}

fn prefix_like_patterns(prefix: &str) -> Vec<String> {
    let raw = prefix.trim();
    let upper = raw.to_uppercase();
    if raw.is_empty() {
        return Vec::new();
    }
    if upper == "FC2PPV" {
        return [
            "FC2PPV%",
            "%FC2PPV%",
            "%FC2-PPV%",
            "%FC2 PPV%",
            "FC2-PPV%",
            "FC2 PPV%",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
    }
    if upper == "FC2" {
        return ["FC2-%", "%FC2-%", "FC2 %", "%FC2 %"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    }
    let esc = escape_ilike(raw);
    if is_western_studio_prefix(raw) {
        let mut out: Vec<String> = vec![
            format!("%{esc}.%"),
            format!("%{esc}-%"),
            format!("%{esc}_%"),
            format!("{esc}.%"),
            format!("{esc}-%"),
            format!("{esc}_%"),
        ];
        if raw.chars().count() >= 5 {
            out.extend([format!("%{esc} %"), format!("{esc} %"), format!("%{esc}%")]);
        }
        return out;
    }
    vec![format!("{esc}-%"), format!("%{esc}-%")]
}

fn prefix_exclude_like_patterns(prefix: &str) -> Vec<String> {
    match prefix.trim().to_uppercase().as_str() {
        "FC2" => [
            "%FC2PPV%",
            "FC2PPV%",
            "%FC2-PPV%",
            "FC2-PPV%",
            "%FC2 PPV%",
            "FC2 PPV%",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        "BLACKED" => ["%BlackedRaw%", "%BLACKEDRAW%", "%blackedraw%"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

fn is_japan_censored_style_prefix(prefix: &str) -> bool {
    let raw = prefix.trim();
    if raw.is_empty() || is_fc2_prefix(raw) || is_western_studio_prefix(raw) {
        return false;
    }
    JAPAN_CENSORED_STYLE_RE.is_match(raw)
}

fn is_bt_board_fid(fid: &str) -> bool {
    let raw = fid.trim();
    if raw.is_empty() {
        return false;
    }
    let root = raw.split(':').next().unwrap_or("");
    BT_BOARD_ROOTS.contains(&root)
}

fn is_flaky_cover_host(url: &str) -> bool {
    FLAKY_HOST_RE.is_match(url)
}

fn prefer_stable_cover_urls(urls: Vec<String>) -> Vec<String> {
    let good: Vec<String> = urls
        .iter()
        .filter(|u| !u.is_empty() && !is_flaky_cover_host(u))
        .cloned()
        .collect();
    let flaky: Vec<String> = urls
        .into_iter()
        .filter(|u| !u.is_empty() && is_flaky_cover_host(u))
        .collect();
    good.into_iter().chain(flaky).collect()
}

fn is_gif_url(url: &str) -> bool {
    url.to_lowercase()
        .split('?')
        .next()
        .unwrap_or("")
        .ends_with(".gif")
}

fn append_cover_fallbacks(prev: &[String], nxt: &[String], code: &str) -> Vec<String> {
    let mut out = prev.to_vec();
    let mut seen: HashSet<String> = out.iter().cloned().collect();
    for u in nxt {
        if u.is_empty() || !seen.insert(u.clone()) {
            continue;
        }
        if !code.is_empty() && is_jacket_cover_url(u) && !image_url_matches_maker_code(u, code) {
            continue;
        }
        out.push(u.clone());
        if out.len() >= 6 {
            break;
        }
    }
    prefer_stable_cover_urls(out)
}

fn prefix_tile_covers(code: &str, images: &Value, pack: bool) -> Vec<String> {
    let ordered = pick_covers_for_code(code, Some(images), 4);
    let ordered = if pack {
        ordered
            .into_iter()
            .filter(|u| image_url_matches_maker_code(u, code))
            .collect()
    } else {
        ordered
    };
    if ordered.is_empty() {
        return Vec::new();
    }
    let stills: Vec<String> = ordered.iter().filter(|u| !is_gif_url(u)).cloned().collect();
    let pool = if stills.is_empty() { ordered } else { stills };
    prefer_stable_cover_urls(pool).into_iter().take(4).collect()
}

fn strip_shared_junk_covers(items: &mut [Value]) {
    let mut url_codes: HashMap<String, HashSet<String>> = HashMap::new();
    for it in items.iter() {
        let code = py_str_or_empty(it.get("code"));
        if let Some(urls) = it.get("coverUrls").and_then(Value::as_array) {
            for u in urls {
                let s = py_str_or_empty(Some(u));
                if !s.is_empty() {
                    url_codes.entry(s).or_default().insert(code.clone());
                }
            }
        }
    }
    let junk: HashSet<String> = url_codes
        .into_iter()
        .filter(|(_, codes)| codes.len() >= 4)
        .map(|(u, _)| u)
        .collect();
    if junk.is_empty() {
        return;
    }
    for it in items.iter_mut() {
        let cur = it
            .get("coverUrls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let next: Vec<Value> = cur
            .into_iter()
            .filter(|u| !junk.contains(&py_str_or_empty(Some(u))))
            .take(6)
            .collect();
        it["coverUrls"] = Value::Array(next.clone());
        it["coverUrl"] = next.first().cloned().unwrap_or(Value::Null);
    }
}

fn public_filter() -> &'static str {
    "AND (lower(COALESCE(r.ed2k_link, '')) LIKE 'ed2k://%' OR lower(COALESCE(r.ed2k_link, '')) LIKE 'magnet:%' OR lower(COALESCE(r.ed2k_link, '')) LIKE '%115cdn.com/s/%' OR lower(COALESCE(r.ed2k_link, '')) LIKE '%115.com/s/%' OR lower(COALESCE(r.ed2k_link, '')) LIKE 'unavailable:%')"
}

fn prefix_meta_lateral() -> String {
    let resource_sources = crate::resource_sql::RESOURCE_SOURCES;
    format!(
        r#"
LEFT JOIN LATERAL (
  SELECT title, description, preview_images, board_fid, board_name, ed2k_links
  FROM {resource_sources} rs_src
  WHERE hash = r.hash
  ORDER BY
    CASE
      WHEN (description ILIKE '%影片名称%' OR description ILIKE '%影片名稱%')
        AND description ~ '[一-龥]'
        AND description !~ '[ぁ-んァ-ン]' THEN 0
      WHEN title ~ '[一-龥]' AND title !~ '[ぁ-んァ-ン]' THEN 1
      WHEN description ILIKE '%影片名称%'
        OR description ILIKE '%影片名稱%' THEN 2
      ELSE 3
    END,
    CASE
      WHEN description ILIKE '%出演女优%'
        OR description ILIKE '%出演女優%' THEN 0
      ELSE 1
    END,
    CASE WHEN coalesce(array_length(ed2k_links, 1), 0) <= 1 THEN 0 ELSE 1 END,
    coalesce(array_length(preview_images, 1), 0) DESC,
    created_at DESC
  LIMIT 1
) rs ON true"#
    )
}

fn row_select() -> &'static str {
    "  r.hash,\n  r.filename,\n  r.created_at,\n  rs.title,\n  rs.description,\n  rs.preview_images,\n  rs.board_fid,\n  rs.board_name,\n  rs.ed2k_links\n"
}

pub fn build_prefix_scan_sql(prefix: &str) -> (String, Vec<PgParam>) {
    let excludes = prefix_exclude_like_patterns(prefix);
    let use_anchored =
        !is_fc2_prefix(prefix) && !is_western_studio_prefix(prefix) && excludes.is_empty();
    let ed2k = crate::resource_sql::ED2K_RESOURCES;
    let sources = crate::resource_sql::RESOURCE_SOURCES;
    let pub_f = public_filter();
    let sel = row_select();
    let lateral = prefix_meta_lateral();
    let cap = PREFIX_SCAN_ROW_CAP;
    let result_cap = cap;

    if use_anchored {
        let esc = escape_ilike(prefix);
        let starts = format!("{esc}-%");
        let contains = format!("%{esc}-%");
        let tail = (cap / 2).max(400);
        let sql = format!(
            r#"WITH hashes AS (
  (SELECT r.hash FROM {ed2k} r WHERE TRUE {pub_f} AND r.filename ILIKE $1 ESCAPE '\' LIMIT $2)
  UNION
  (SELECT r.hash FROM {ed2k} r WHERE TRUE {pub_f} AND r.filename ILIKE $3 ESCAPE '\' AND r.filename NOT ILIKE $4 ESCAPE '\' LIMIT $5)
  UNION
  (SELECT rs.hash FROM {sources} rs WHERE rs.title ILIKE $6 ESCAPE '\' LIMIT $7)
)
SELECT
{sel}
FROM hashes h
JOIN {ed2k} r ON r.hash = h.hash
{lateral}
WHERE TRUE
{pub_f}
LIMIT $8"#
        );
        let params = vec![
            PgParam::Text(starts.clone()),
            PgParam::Int(cap),
            PgParam::Text(contains.clone()),
            PgParam::Text(starts.clone()),
            PgParam::Int(tail),
            PgParam::Text(contains),
            PgParam::Int(tail),
            PgParam::Int(result_cap),
        ];
        return (sql, params);
    }

    let likes = prefix_like_patterns(prefix);
    let per = if is_fc2_prefix(prefix) {
        (cap / likes.len().max(1) as i64).max(5000)
    } else {
        (cap / (likes.len() * 2).max(1) as i64).max(800)
    };
    let mut n = 0;
    let mut next_bind = || {
        n += 1;
        format!("${n}")
    };
    let mut params: Vec<PgParam> = Vec::new();
    let mut union_parts: Vec<String> = Vec::new();
    for pat in &likes {
        let p1 = next_bind();
        let l1 = next_bind();
        params.push(PgParam::Text(pat.clone()));
        params.push(PgParam::Int(per));
        union_parts.push(format!(
            "(SELECT r.hash FROM {ed2k} r WHERE TRUE {pub_f} AND r.filename ILIKE {p1} ESCAPE '\\' LIMIT {l1})"
        ));
        let p2 = next_bind();
        let l2 = next_bind();
        params.push(PgParam::Text(pat.clone()));
        params.push(PgParam::Int(per));
        union_parts.push(format!(
            "(SELECT rs.hash FROM {sources} rs WHERE rs.title ILIKE {p2} ESCAPE '\\' LIMIT {l2})"
        ));
    }
    let mut exclude_sql = String::new();
    for ex in &excludes {
        let e1 = next_bind();
        let e2 = next_bind();
        params.push(PgParam::Text(ex.clone()));
        params.push(PgParam::Text(ex.clone()));
        exclude_sql.push_str(&format!(
            " AND COALESCE(r.filename, '') NOT ILIKE {e1} ESCAPE '\\'\n  AND COALESCE(rs.title, '') NOT ILIKE {e2} ESCAPE '\\'\n"
        ));
    }
    let result_ph = next_bind();
    params.push(PgParam::Int(result_cap));
    let sql = format!(
        r#"WITH hashes AS (
{}
)
SELECT
{sel}
FROM hashes h
JOIN {ed2k} r ON r.hash = h.hash
{lateral}
WHERE TRUE
{pub_f}
{exclude_sql}
LIMIT {result_ph}"#,
        union_parts.join(" UNION ")
    );
    (sql, params)
}

fn scan_row_to_json(r: &PgRow) -> Value {
    json!({
        "hash": row_str(r, "hash"),
        "filename": row_str(r, "filename"),
        "created_at": row_ts_iso(r, "created_at"),
        "title": row_str(r, "title"),
        "description": row_str(r, "description"),
        "preview_images": row_str_vec(r, "preview_images"),
        "board_fid": row_str(r, "board_fid"),
        "board_name": row_str(r, "board_name"),
        "ed2k_links": row_str_vec(r, "ed2k_links"),
    })
}

fn build_index(
    prefix: &str,
    rows: &[Value],
    region: Option<&str>,
    region_map: &HashMap<String, String>,
) -> Value {
    let mut indexed_rows: Vec<(usize, &Value)> = rows.iter().enumerate().collect();
    indexed_rows.sort_by(|a, b| {
        let fa = py_str_or_empty(a.1.get("board_fid"));
        let fb = py_str_or_empty(b.1.get("board_fid"));
        let bta = if is_bt_board_fid(&fa) { 1 } else { 0 };
        let btb = if is_bt_board_fid(&fb) { 1 } else { 0 };
        let ma = ts_millis(a.1.get("created_at").unwrap_or(&Value::Null));
        let mb = ts_millis(b.1.get("created_at").unwrap_or(&Value::Null));
        bta.cmp(&btb)
            .then_with(|| mb.partial_cmp(&ma).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.cmp(&b.0))
    });

    let region_key = normalize_search_region(region);
    let skip_foreign = region_key.is_none() && is_japan_censored_style_prefix(prefix);
    let mut by_code: BTreeMap<String, Value> = BTreeMap::new();

    for (_, row) in indexed_rows {
        let fid = py_str_or_empty(row.get("board_fid"));
        let mut cover_ok = true;
        if let Some(ref rk) = region_key
            && !board_fid_allowed(Some(&fid), Some(rk), Some(region_map))
        {
            cover_ok = false;
        }
        if skip_foreign && board_fid_allowed(Some(&fid), Some("japan_censored"), Some(region_map)) {
            cover_ok = false;
        }

        let desc = py_str_or_empty(row.get("description"));
        let post_title = py_str_or_empty(row.get("title")).trim().to_string();
        let filename = py_str_or_empty(row.get("filename")).trim().to_string();
        let film = crate::pack::get_description_field(Some(&desc), "影片名称")
            .or_else(|| crate::pack::get_description_field(Some(&desc), "影片名稱"))
            .unwrap_or_default();
        let resource = crate::pack::get_description_field(Some(&desc), "资源名称")
            .or_else(|| crate::pack::get_description_field(Some(&desc), "资源名稱"))
            .unwrap_or_default();
        let (codes, pack) = own_maker_codes_for_index_row(
            prefix,
            Some(&filename),
            Some(&post_title),
            Some(&film),
            Some(&resource),
            Some(&desc),
            Some(&py_str_or_empty(row.get("hash"))),
            row.get("ed2k_links"),
            Some(""),
        );
        if codes.is_empty() {
            continue;
        }
        for code in codes {
            let ckey = std_code_key(&code, 0);
            if ckey.is_empty() {
                continue;
            }
            if !cover_ok {
                continue;
            }
            let images = row.get("preview_images").cloned().unwrap_or(json!([]));
            let covers = prefix_tile_covers(&ckey, &images, pack);
            match by_code.get_mut(&ckey) {
                None => {
                    by_code.insert(
                        ckey.clone(),
                        json!({
                            "code": ckey,
                            "coverUrl": covers.first().cloned().map(Value::String).unwrap_or(Value::Null),
                            "coverUrls": covers,
                        }),
                    );
                }
                Some(prev) => {
                    if covers.is_empty() {
                        continue;
                    }
                    let prev_urls: Vec<String> = prev
                        .get("coverUrls")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().map(|v| py_str_or_empty(Some(v))).collect())
                        .unwrap_or_default();
                    let prev_has_still = prev_urls.iter().any(|u| !is_gif_url(u));
                    let new_has_still = covers.iter().any(|u| !is_gif_url(u));
                    if new_has_still && !prev_has_still {
                        prev["coverUrl"] = Value::String(covers[0].clone());
                        prev["coverUrls"] = json!(covers);
                    } else {
                        let merged = append_cover_fallbacks(&prev_urls, &covers, &ckey);
                        prev["coverUrl"] = merged
                            .first()
                            .cloned()
                            .map(Value::String)
                            .unwrap_or(Value::Null);
                        prev["coverUrls"] = json!(merged);
                    }
                }
            }
        }
    }

    let mut items: Vec<Value> = by_code.into_values().collect();
    items.sort_by_key(|it| code_sort_key(&py_str_or_empty(it.get("code"))));
    strip_shared_junk_covers(&mut items);
    json!({"items": items, "matchedRows": rows.len()})
}

fn build_by_code_index(items: &[Value]) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    for it in items {
        let key = std_code_key_default(&py_str_or_empty(it.get("code")));
        if key.is_empty() || map.contains_key(&key) {
            continue;
        }
        let urls: Vec<Value> = it
            .get("coverUrls")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter(|u| crate::common::py_truthy(u))
                    .take(6)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let cover_url = urls
            .first()
            .cloned()
            .or_else(|| it.get("coverUrl").cloned())
            .unwrap_or(Value::Null);
        map.insert(
            key,
            json!({
                "code": it.get("code").cloned().unwrap_or(Value::Null),
                "coverUrl": cover_url,
                "coverUrls": urls,
            }),
        );
    }
    map
}

fn cache_key(prefix: &str, region: Option<&str>, pool_gen: u64) -> String {
    let p = prefix.trim().to_uppercase();
    let r = region.unwrap_or("").trim().to_lowercase();
    if r.is_empty() {
        format!("{pool_gen}|{p}")
    } else {
        format!("{pool_gen}|{p}|{r}")
    }
}

pub fn clear_prefix_cache(prefix: &str, region: Option<&str>) {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let p = prefix.trim().to_uppercase();
    let r = region.unwrap_or("").trim().to_lowercase();
    let suffix = if r.is_empty() {
        format!("|{p}")
    } else {
        format!("|{p}|{r}")
    };
    cache.retain(|k, _| !k.ends_with(&suffix) && k != &p);
    if !r.is_empty() {
        let legacy = format!("|{p}");
        cache.retain(|k, _| !k.ends_with(&legacy));
    }
}

async fn load_cached(
    state: &CoreState,
    pool: &PgPool,
    prefix: &str,
    bust: bool,
    region: Option<&str>,
) -> Result<Value, String> {
    let pool_gen = state.pg.pool_generation("resource_db");
    let key = cache_key(prefix, region, pool_gen);
    let now = Instant::now();
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .retain(|_, (ts, _)| now.duration_since(*ts).as_secs_f64() < PREFIX_CACHE_TTL_S as f64);
        if bust {
            cache.remove(&key);
        }
        if let Some((_, data)) = cache.get(&key) {
            return Ok(data.clone());
        }
    }

    let _permit = SCAN_SEM.acquire().await.ok();
    // Double-check after acquiring scan permit (coalesces concurrent misses for the same key).
    {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ts, data)) = cache.get(&key)
            && Instant::now().duration_since(*ts).as_secs_f64() < PREFIX_CACHE_TTL_S as f64
        {
            return Ok(data.clone());
        }
    }

    let region_map = forum_region_by_key(state).await;
    let (sql, params) = build_prefix_scan_sql(prefix);
    let rows = pg_query_rows(pool, &sql, &params, Some(PREFIX_SCAN_TIMEOUT_MS), false).await?;
    let json_rows: Vec<Value> = rows.iter().map(scan_row_to_json).collect();
    let mut indexed = build_index(prefix, &json_rows, region, &region_map);
    let by_code = build_by_code_index(
        indexed
            .get("items")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or(&[]),
    );
    indexed["byCode"] = serde_json::to_value(by_code).unwrap_or_else(|_| json!({}));

    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= PREFIX_CACHE_MAX
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, (Instant::now(), indexed.clone()));
    }
    Ok(indexed)
}

pub async fn list_prefix_resources(
    state: &CoreState,
    prefix: &str,
    limit: i64,
    offset: i64,
    bust: bool,
    region: Option<&str>,
) -> Result<Value, (u16, String)> {
    let needle = prefix.trim();
    if needle.is_empty() {
        return Ok(json!({"items": [], "total_count": 0, "matched_rows": 0}));
    }
    let safe_limit = limit.clamp(1, 200);
    let safe_offset = offset.max(0);
    let pool = state
        .pg
        .pool(&state.settings, "resource_db")
        .await
        .map_err(|e| {
            (
                503u16,
                e.detail_str()
                    .unwrap_or(RESOURCE_DB_UNAVAILABLE)
                    .to_string(),
            )
        })?
        .ok_or_else(|| (503u16, RESOURCE_DB_UNAVAILABLE.to_string()))?;

    let indexed = load_cached(state, &pool, needle, bust, region)
        .await
        .map_err(|e| (500u16, format!("Failed to list prefix resources: {e}")))?;
    let empty_items = Vec::new();
    let items = indexed
        .get("items")
        .and_then(Value::as_array)
        .unwrap_or(&empty_items);
    let page: Vec<Value> = items
        .iter()
        .skip(safe_offset as usize)
        .take(safe_limit as usize)
        .map(|it| {
            json!({
                "code": it.get("code").cloned().unwrap_or(Value::Null),
                "coverUrl": it.get("coverUrl").cloned().unwrap_or(Value::Null),
                "coverUrls": it.get("coverUrls").and_then(Value::as_array).cloned().unwrap_or_default(),
            })
        })
        .collect();
    let matched_rows = indexed
        .get("matchedRows")
        .map(|v| crate::pgutil::row_val_i64(Some(v)))
        .unwrap_or(0);
    Ok(json!({
        "items": page,
        "total_count": items.len(),
        "matched_rows": matched_rows,
    }))
}

pub async fn covers_for_codes(
    state: &CoreState,
    prefix: &str,
    codes: &[String],
    bust: bool,
    region: Option<&str>,
) -> Result<Value, (u16, String)> {
    let needle = prefix.trim();
    let wanted: Vec<String> = codes
        .iter()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    if needle.is_empty() || wanted.is_empty() {
        return Ok(json!({"prefix": needle, "items": []}));
    }
    let pool = state
        .pg
        .pool(&state.settings, "resource_db")
        .await
        .map_err(|e| {
            (
                503u16,
                e.detail_str()
                    .unwrap_or(RESOURCE_DB_UNAVAILABLE)
                    .to_string(),
            )
        })?
        .ok_or_else(|| (503u16, RESOURCE_DB_UNAVAILABLE.to_string()))?;

    let indexed = load_cached(state, &pool, needle, bust, region)
        .await
        .map_err(|e| (500u16, e))?;
    let empty_map = serde_json::Map::new();
    let by_key = indexed
        .get("byCode")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);
    let items: Vec<Value> = wanted
        .iter()
        .take(200)
        .map(|code| {
            let key = std_code_key_default(code);
            if let Some(hit) = by_key.get(&key) {
                json!({
                    "code": code,
                    "coverUrl": hit.get("coverUrl").cloned().unwrap_or(Value::Null),
                    "coverUrls": hit.get("coverUrls").and_then(Value::as_array).cloned().unwrap_or_default(),
                })
            } else {
                json!({"code": code, "coverUrl": Value::Null, "coverUrls": []})
            }
        })
        .collect();
    Ok(json!({"prefix": needle, "items": items}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyword_sql::max_placeholder;

    #[test]
    fn scan_sql_bounded_and_params_match() {
        for p in ["SSIS", "FC2", "FC2PPV", "BLACKED"] {
            let (sql, params) = build_prefix_scan_sql(p);
            assert_eq!(max_placeholder(&sql), params.len(), "prefix={p} sql={sql}");
            assert!(sql.contains("LIMIT"));
            assert!(!sql.contains("%%"));
            assert!(!sql.contains("statement_timeout"));
        }
    }

    #[test]
    fn prefix_patterns_western_and_fc2() {
        assert!(!prefix_like_patterns("FC2PPV").is_empty());
        assert_eq!(prefix_like_patterns("ABP"), vec!["ABP-%", "%ABP-%"]);
    }
}
