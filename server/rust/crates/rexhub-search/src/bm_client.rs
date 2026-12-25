use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use regex::Regex;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;

use rexhub_core::CoreState;

use crate::common::quote_safe;
use crate::pgutil::{
    BITMAGNET_DB_UNAVAILABLE, PgParam, SqlBuilder, pg_query_rows, row_i64, row_str, row_unix,
};

pub const PAGE_SIZE: i64 = 10;
pub const SEARCH_FILES_MAX: usize = 8;
pub const SEARCH_FILES_FETCH: i64 = 80;
pub const DETAIL_FILES_MAX: i64 = 2000;
const SEARCH_TIMEOUT_MS: u64 = 25_000;

static HASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-fA-F0-9]{40}$").unwrap());
static ALIAS_SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[,;，、；|｜/\n\r]+").unwrap());
static CJK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\u{3400}-\u{4dbf}\u{4e00}-\u{9fff}\u{f900}-\u{faff}]").unwrap());
static PADDING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(_____padding_file_|\.pad/\d+)").unwrap());
static JUNK_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\.(png|jpe?g|gif|webp|bmp|nfo|txt|url|html?|srt|ass|ssa|vtt|ico)$").unwrap()
});
static EXT_TAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.([a-z0-9]{2,5})\s*$").unwrap());

const JUNK_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "nfo", "txt", "url", "html", "htm", "srt", "ass",
    "ssa", "vtt", "ico",
];
const VIDEO_EXTS_LIST: &[&str] = &[
    "mp4", "mkv", "avi", "wmv", "rmvb", "m2ts", "ts", "mov", "flv", "mpeg", "mpg", "m4v", "webm",
    "rm",
];
const CORE_EXTS_LIST: &[&str] = &[
    "mp4", "mkv", "avi", "wmv", "rmvb", "m2ts", "ts", "mov", "flv", "mpeg", "mpg", "m4v", "webm",
    "rm", "iso", "zip", "rar", "7z",
];

static CJK_INDEX_CACHE: LazyLock<Mutex<HashMap<String, (u64, bool)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn magnet_uri(info_hash_hex: &str, name: &str, size: i64) -> String {
    let h = info_hash_hex.trim().to_lowercase();
    let dn = if name.is_empty() { h.as_str() } else { name };
    format!("magnet:?xt=urn:btih:{h}&dn={}&xl={size}", quote_safe(dn))
}

pub fn format_size(n: i64) -> String {
    if n < 0 {
        return String::new();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    for (i, u) in units.iter().enumerate() {
        if v < 1024.0 || i == units.len() - 1 {
            if *u == "B" {
                return format!("{} {u}", v as i64);
            }
            return format!("{v:.1} {u}");
        }
        v /= 1024.0;
    }
    format!("{n} B")
}

fn like_pattern(keyword: &str) -> String {
    format!("%{}%", crate::common::escape_ilike(keyword.trim()))
}

fn normalize_search_term(term: &str) -> String {
    term.trim()
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '，' | '、' | '；'))
        .to_string()
}

pub fn split_alias_terms(q: &str, limit: usize) -> Vec<String> {
    let s = q.trim();
    if s.is_empty() {
        return Vec::new();
    }
    if !ALIAS_SEP.is_match(s) {
        let t = normalize_search_term(s);
        return if t.is_empty() { Vec::new() } else { vec![t] };
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in ALIAS_SEP.split(s) {
        let t = normalize_search_term(part);
        if t.chars().count() < 2 {
            continue;
        }
        if !seen.insert(t.to_lowercase()) {
            continue;
        }
        out.push(t);
        if out.len() >= limit {
            break;
        }
    }
    if out.is_empty() {
        let t = normalize_search_term(s);
        if !t.is_empty() {
            out.push(t);
        }
    }
    out
}

fn cjk_bigrams(text: &str) -> Vec<String> {
    let chars: Vec<char> = text
        .chars()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .collect();
    let mut set = std::collections::BTreeSet::new();
    for pair in chars.windows(2) {
        set.insert(pair.iter().collect::<String>());
    }
    set.into_iter().collect()
}

async fn cjk_index_ready(state: &CoreState) -> bool {
    let pool_gen = state.pg.pool_generation("bitmagnet_db");
    {
        let cache = CJK_INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((g, ok)) = cache.get("cjk")
            && *g == pool_gen
        {
            return *ok;
        }
    }
    let mut ok = false;
    if let Ok(Some(pool)) = state.pg.pool(&state.settings, "bitmagnet_db").await {
        ok = pg_query_rows(
            &pool,
            "SELECT 1 FROM pg_proc WHERE proname = 'cjk_bigrams' LIMIT 1",
            &[],
            Some(5000),
            false,
        )
        .await
        .map(|r| !r.is_empty())
        .unwrap_or(false);
    }
    let mut cache = CJK_INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert("cjk".to_string(), (pool_gen, ok));
    ok
}

async fn term_name_predicate(state: &CoreState, term: &str) -> (String, Vec<PgParam>) {
    let raw = normalize_search_term(term);
    if raw.is_empty() {
        return ("FALSE".to_string(), Vec::new());
    }
    let mut where_sql = "t.name ILIKE $1 ESCAPE '\\'".to_string();
    let mut params = vec![PgParam::Text(like_pattern(&raw))];
    if CJK_RE.is_match(&raw) && cjk_index_ready(state).await {
        let grams = cjk_bigrams(&raw);
        if !grams.is_empty() {
            where_sql = format!("({where_sql} AND cjk_bigrams(t.name) @> $2::text[])");
            params.push(PgParam::TextArray(grams));
        }
    }
    (where_sql, params)
}

fn name_strip_pattern() -> String {
    "[^0-9a-z\u{2160}-\u{217f}\u{ff10}-\u{ff19}\u{4e00}-\u{9fff}]".to_string()
}

fn normalize_name(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| {
            c.is_ascii_alphanumeric()
                || ('\u{2160}'..='\u{217f}').contains(c)
                || ('\u{ff10}'..='\u{ff19}').contains(c)
                || ('\u{4e00}'..='\u{9fff}').contains(c)
        })
        .collect()
}

fn name_rank_case_sql(expr: &str) -> String {
    format!(
        "CASE WHEN lower({expr}) = lower($P0) THEN 0         WHEN regexp_replace(lower({expr}), $P1, '') = lower($P2) THEN 0         WHEN regexp_replace(regexp_replace(lower({expr}), $P3, ''), $P4, '', 'g') = lower($P5) THEN 1         WHEN {expr} ~* $P6 THEN 2         WHEN {expr} ~* $P7 THEN 3         WHEN {expr} ILIKE $P8 THEN 4         WHEN {expr} ILIKE $P9 THEN 5         ELSE 6 END"
    )
}

fn name_rank_params(term: &str) -> Vec<PgParam> {
    let strip = name_strip_pattern();
    let esc = regex::escape(term);
    let like_esc = crate::common::escape_ilike(term);
    vec![
        PgParam::Text(term.to_string()),
        PgParam::Text(r"\.[a-z0-9]{1,6}$".to_string()),
        PgParam::Text(term.to_string()),
        PgParam::Text(r"\.[a-z0-9]{1,6}$".to_string()),
        PgParam::Text(strip.clone()),
        PgParam::Text(normalize_name(term)),
        PgParam::Text(format!("^{esc}({strip}|$)")),
        PgParam::Text(format!("(^|{strip}){esc}({strip}|$)")),
        PgParam::Text(format!("{like_esc}%")),
        PgParam::Text(format!("%{like_esc}%")),
    ]
}

fn relevance_order_sql(sb: &mut SqlBuilder, terms: &[String]) -> String {
    let mut cases = Vec::new();
    for t in terms {
        let mut tpl = name_rank_case_sql("t.name");
        let params = name_rank_params(t);
        let base = sb.params.len();
        for (i, p) in params.into_iter().enumerate() {
            let key = format!("$P{i}");
            let ph = format!("${}", base + i + 1);
            tpl = tpl.replace(&key, &ph);
            let _ = sb.push_bind(p);
        }
        cases.push(tpl);
    }
    let tier = if cases.len() == 1 {
        cases[0].clone()
    } else {
        format!("LEAST({})", cases.join(", "))
    };
    format!("{tier}, length(t.name) ASC, t.created_at DESC, t.info_hash ASC")
}

fn attach_files_sql(sb_sql: &mut String) {
    let ext_list: Vec<String> = CORE_EXTS_LIST.iter().map(|e| format!("'{e}'")).collect();
    let ext_sql = ext_list.join(", ");
    sb_sql.push_str(&format!(
        r#"
            SELECT
              encode(filtered.info_hash, 'hex') AS info_hash,
              filtered.name,
              filtered.size,
              filtered.files_count,
              filtered.files_status::text AS files_status,
              filtered.extension,
              filtered.created_at,
              filtered.updated_at,
              COALESCE(
                (
                  SELECT json_agg(json_build_object(
                    'index', f.index,
                    'path', f.path,
                    'size', f.size,
                    'extension', f.extension
                  ) ORDER BY
                    CASE WHEN lower(COALESCE(f.extension, '')) IN ({ext_sql}) THEN 0 ELSE 1 END,
                    COALESCE(f.size, 0) DESC,
                    f.index
                  )
                  FROM (
                    SELECT index, path, size, extension
                    FROM torrent_files
                    WHERE info_hash = filtered.info_hash
                      AND path !~* '_____padding_file_|\.pad/'
                    ORDER BY
                      CASE WHEN lower(COALESCE(extension, '')) IN ({ext_sql}) THEN 0 ELSE 1 END,
                      COALESCE(size, 0) DESC NULLS LAST,
                      index
                    LIMIT {fetch}
                  ) f
                ),
                '[]'::json
              )::text AS files
            FROM filtered
    "#,
        fetch = SEARCH_FILES_FETCH
    ));
}

fn file_ext(f: &Value) -> String {
    let ext = f
        .get("extension")
        .map(|v| crate::common::py_str_or_empty(Some(v)))
        .unwrap_or_default()
        .trim()
        .trim_start_matches('.')
        .to_lowercase();
    if !ext.is_empty() && !ext.contains(' ') && ext.len() <= 8 && ext.is_ascii() {
        return ext;
    }
    let path = f
        .get("path")
        .map(|v| crate::common::py_str_or_empty(Some(v)))
        .unwrap_or_default()
        .replace(['．', '。'], ".")
        .replace('\\', "/");
    let base = path.rsplit('/').next().unwrap_or("").trim().to_string();
    if let Some(c) = EXT_TAIL_RE.captures(&base) {
        return c[1].to_lowercase();
    }
    if base.contains('.') {
        let tail = base.rsplit('.').next().unwrap_or("").trim().to_lowercase();
        if !tail.is_empty() && !tail.contains(' ') && tail.len() <= 8 && tail.is_ascii() {
            return tail;
        }
    }
    String::new()
}

fn is_padding(path: &str) -> bool {
    PADDING_RE.is_match(&path.replace('\\', "/"))
}

fn is_junk_file(f: &Value) -> bool {
    let path = f
        .get("path")
        .map(|v| crate::common::py_str_or_empty(Some(v)))
        .unwrap_or_default();
    if is_padding(&path) {
        return true;
    }
    let ext = file_ext(f);
    if JUNK_EXTS.contains(&ext.as_str()) {
        return true;
    }
    JUNK_PATH_RE.is_match(&path.replace('\\', "/"))
}

fn normalize_files(raw: &Value) -> Vec<Value> {
    let arr = if let Some(s) = raw.as_str() {
        serde_json::from_str::<Value>(s)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    } else {
        raw.as_array().cloned().unwrap_or_default()
    };
    arr.into_iter()
        .filter_map(|item| {
            if !item.is_object() {
                return None;
            }
            let path = crate::common::py_str_or_empty(item.get("path"))
                .trim()
                .to_string();
            if path.is_empty() || path.to_lowercase() == "null" {
                return None;
            }
            let ext = file_ext(&item);
            Some(json!({
                "index": crate::pgutil::row_val_i64(item.get("index")),
                "path": path,
                "size": crate::pgutil::row_val_i64(item.get("size")),
                "extension": ext,
            }))
        })
        .collect()
}

fn sort_files_bm(files: &mut [Value]) {
    files.sort_by_key(|f| {
        let path = crate::common::py_str_or_empty(f.get("path"));
        let pad = if is_padding(&path) { 1 } else { 0 };
        let no_ext = if file_ext(f).is_empty() { 1 } else { 0 };
        let idx = crate::pgutil::row_val_i64(f.get("index"));
        (pad, no_ext, idx)
    });
}

fn single_from_torrent_name(
    name: &str,
    size: i64,
    torrent_ext: &str,
    require_ext: bool,
) -> Option<Value> {
    let path = name.trim();
    if path.is_empty() {
        return None;
    }
    let mut ext = torrent_ext.trim().trim_start_matches('.').to_lowercase();
    if ext.is_empty() {
        ext = file_ext(&json!({"path": path, "extension": ""}));
    }
    if require_ext && ext.is_empty() {
        return None;
    }
    Some(json!({"index": 0, "path": path, "size": size, "extension": ext}))
}

fn pick_core_files(files: &[Value], cap: usize) -> Vec<Value> {
    let min_size = 100 * 1024 * 1024i64;
    let usable: Vec<&Value> = files.iter().filter(|f| !is_junk_file(f)).collect();
    let with_ext_idx: HashSet<usize> = usable
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            CORE_EXTS_LIST.contains(&file_ext(f).as_str())
                && crate::pgutil::row_val_i64(f.get("size")) >= min_size
        })
        .map(|(i, _)| i)
        .collect();
    let mut pool: Vec<Value> = if !with_ext_idx.is_empty() {
        usable
            .iter()
            .enumerate()
            .filter(|(i, _)| with_ext_idx.contains(i))
            .map(|(_, f)| (*f).clone())
            .collect()
    } else {
        usable
            .iter()
            .enumerate()
            .filter(|(i, f)| {
                !with_ext_idx.contains(i)
                    && crate::pgutil::row_val_i64(f.get("size")) >= min_size
                    && !file_ext(f).is_empty()
            })
            .map(|(_, f)| (*f).clone())
            .collect()
    };
    if pool.is_empty() {
        return Vec::new();
    }
    pool.sort_by_key(|f| {
        let ext = file_ext(f);
        let pri = if VIDEO_EXTS_LIST.contains(&ext.as_str()) {
            0
        } else if CORE_EXTS_LIST.contains(&ext.as_str()) {
            1
        } else {
            2
        };
        (pri, -crate::pgutil::row_val_i64(f.get("size")))
    });
    pool.truncate(cap.max(1));
    pool
}

pub fn resolve_files(row: &Value, files_cap: Option<usize>) -> (Vec<Value>, i64, bool) {
    let name = crate::common::py_str_or_empty(row.get("name"));
    let size = crate::pgutil::row_val_i64(row.get("size"));
    let status = crate::common::py_str_or_empty(row.get("files_status"))
        .trim()
        .to_lowercase();
    let torrent_ext = crate::common::py_str_or_empty(row.get("extension"))
        .trim()
        .trim_start_matches('.')
        .to_lowercase();
    let mut files_count = crate::pgutil::row_val_i64(row.get("files_count"));
    let db_files = normalize_files(row.get("files").unwrap_or(&Value::Null));
    let mut files = db_files.clone();

    if status == "single" {
        let one = single_from_torrent_name(&name, size, &torrent_ext, false);
        if one.is_some() {
            files = one.into_iter().collect();
        }
        files_count = files_count.max(1);
    } else if status == "no_info" {
        if files.is_empty() {
            files = single_from_torrent_name(&name, size, &torrent_ext, true)
                .into_iter()
                .collect();
        }
        if files_count == 0 {
            files_count = files.len() as i64;
        }
    } else if status == "multi" || status == "over_threshold" {
        files = db_files;
        if files_count == 0 {
            files_count = files.len() as i64;
        }
    } else if !files.is_empty() {
        if files_count == 0 {
            files_count = files.len() as i64;
        }
    } else if files_count <= 0 {
        files = single_from_torrent_name(&name, size, &torrent_ext, false)
            .into_iter()
            .collect();
        files_count = if files.is_empty() { 0 } else { 1 };
    } else {
        files = Vec::new();
    }

    sort_files_bm(&mut files);
    if let Some(cap) = files_cap {
        files = pick_core_files(&files, cap);
    }
    let single = status == "single" || (files_count <= 1 && files.len() <= 1);
    let fc = files_count.max(files.len() as i64);
    (files, fc, single)
}

pub fn item_from_row(row: &Value, files_cap: Option<usize>) -> Value {
    let info_hash = crate::common::py_str_or_empty(row.get("info_hash")).to_lowercase();
    let name = {
        let n = crate::common::py_str_or_empty(row.get("name"));
        if n.is_empty() { info_hash.clone() } else { n }
    };
    let size = crate::pgutil::row_val_i64(row.get("size"));
    let (files, files_count, single) = resolve_files(row, files_cap);
    let magnet = magnet_uri(&info_hash, &name, size);
    json!({
        "hash": info_hash,
        "name": name,
        "title": name,
        "path": info_hash,
        "infoHash": info_hash,
        "detailUrl": "",
        "size": size,
        "sizeText": format_size(size),
        "fileCount": files_count,
        "files_count": files_count,
        "files": files,
        "files_status": crate::common::py_str_or_empty(row.get("files_status")),
        "single_file": single,
        "seeders": Value::Null,
        "leechers": Value::Null,
        "created_at": crate::pgutil::row_val_i64(row.get("created_at")),
        "updated_at": crate::pgutil::row_val_i64(row.get("updated_at")),
        "createdAt": "",
        "magnet": magnet,
        "magnet_uri": magnet,
        "magnets": [magnet],
    })
}

fn bm_row_to_json(row: &PgRow) -> Value {
    let hex_h = row
        .try_get::<Option<Vec<u8>>, _>("info_hash")
        .ok()
        .flatten()
        .map(hex::encode)
        .unwrap_or_else(|| row_str(row, "info_hash"));
    json!({
        "info_hash": hex_h,
        "name": row_str(row, "name"),
        "size": row_i64(row, "size"),
        "files_count": row_i64(row, "files_count"),
        "files_status": row_str(row, "files_status"),
        "extension": row_str(row, "extension"),
        "created_at": row_unix(row, "created_at"),
        "updated_at": row_unix(row, "updated_at"),
    })
}

fn rows_with_files(rows: &[PgRow]) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            let mut v = bm_row_to_json(r);
            v["files"] =
                serde_json::from_str::<Value>(&row_str(r, "files")).unwrap_or(Value::Array(vec![]));
            v
        })
        .collect()
}

fn time_sql(key: &str) -> &'static str {
    match key {
        "gt-1day" => "AND t.created_at > now() - interval '1 day'",
        "gt-7day" => "AND t.created_at > now() - interval '1 week'",
        "gt-31day" => "AND t.created_at > now() - interval '1 month'",
        "gt-365day" => "AND t.created_at > now() - interval '1 year'",
        _ => "",
    }
}

fn size_sql(key: &str) -> &'static str {
    match key {
        "lt100mb" => "AND t.size < 100 * 1024 * 1024::bigint",
        "gt100mb-lt500mb" => {
            "AND t.size BETWEEN 100 * 1024 * 1024::bigint AND 500 * 1024 * 1024::bigint"
        }
        "gt500mb-lt1gb" => {
            "AND t.size BETWEEN 500 * 1024 * 1024::bigint AND 1024 * 1024 * 1024::bigint"
        }
        "gt1gb-lt5gb" => {
            "AND t.size BETWEEN 1 * 1024 * 1024 * 1024::bigint AND 5 * 1024 * 1024 * 1024::bigint"
        }
        "gt5gb" => "AND t.size > 5 * 1024 * 1024 * 1024::bigint",
        _ => "",
    }
}

fn is_stmt_timeout(msg: &str) -> bool {
    let low = msg.to_lowercase();
    low.contains("statement timeout") || low.contains("canceling statement")
}

pub async fn get(state: &CoreState, hash_hex: &str) -> Result<Value, String> {
    let h = hash_hex.trim().to_lowercase();
    if !HASH_RE.is_match(&h) {
        return Err("无效 infoHash".to_string());
    }
    let pool = state
        .pg
        .pool(&state.settings, "bitmagnet_db")
        .await
        .map_err(|e| {
            e.detail_str()
                .unwrap_or(BITMAGNET_DB_UNAVAILABLE)
                .to_string()
        })?
        .ok_or_else(|| BITMAGNET_DB_UNAVAILABLE.to_string())?;

    let sql = r#"
            SELECT
              encode(t.info_hash, 'hex') AS info_hash_hex,
              t.name,
              t.size,
              t.files_count,
              t.files_status::text AS files_status,
              t.extension,
              t.created_at,
              t.updated_at,
              COALESCE(
                (
                  SELECT json_agg(json_build_object(
                    'index', f.index,
                    'path', f.path,
                    'size', f.size,
                    'extension', f.extension
                  ) ORDER BY f.index)
                  FROM (
                    SELECT index, path, size, extension
                    FROM torrent_files
                    WHERE info_hash = t.info_hash
                    ORDER BY index
                    LIMIT $1
                  ) f
                ),
                '[]'::json
              )::text AS files
            FROM torrents t
            WHERE t.info_hash = decode($2, 'hex')
            LIMIT 1
            "#;
    let params = [PgParam::Int(DETAIL_FILES_MAX), PgParam::Text(h.clone())];
    let rows = pg_query_rows(&pool, sql, &params, Some(20_000), false)
        .await
        .map_err(|e| format!("Bitmagnet 详情失败: {e}"))?;
    if rows.is_empty() {
        return Err("未找到该种子".to_string());
    }
    let r = &rows[0];
    let row_json = json!({
        "info_hash": row_str(r, "info_hash_hex"),
        "name": row_str(r, "name"),
        "size": row_i64(r, "size"),
        "files_count": row_i64(r, "files_count"),
        "files_status": row_str(r, "files_status"),
        "extension": row_str(r, "extension"),
        "files": serde_json::from_str::<Value>(&row_str(r, "files")).unwrap_or(json!([])),
        "created_at": row_unix(r, "created_at"),
        "updated_at": row_unix(r, "updated_at"),
    });
    Ok(item_from_row(&row_json, None))
}

pub async fn search(
    state: &CoreState,
    keyword: &str,
    page: i64,
    sort_type: &str,
    filter_time: &str,
    filter_size: &str,
    limit: Option<i64>,
) -> Result<Value, String> {
    let t0 = Instant::now();
    let kw = keyword.trim();
    if kw.is_empty() {
        return Err("请输入关键词".to_string());
    }
    let page = page.max(1);
    let size = match limit {
        None => PAGE_SIZE,
        Some(l) => l.max(1),
    };
    let offset = if limit.is_some() {
        0
    } else {
        (page - 1) * PAGE_SIZE
    };

    if HASH_RE.is_match(kw) {
        let item = get(state, kw).await.ok();
        let items: Vec<Value> = item.clone().into_iter().collect();
        let cost_ms = t0.elapsed().as_millis() as i64;
        let n = items.len();
        return Ok(json!({
            "keyword": kw,
            "keywords": [kw],
            "page": 1,
            "source": "bitmagnet",
            "baseUrl": "",
            "openUrl": "",
            "items": items,
            "total": n,
            "hasMore": false,
            "costMs": cost_ms,
        }));
    }

    let mut terms = split_alias_terms(kw, 2);
    if terms.is_empty() {
        return Err("请输入关键词".to_string());
    }
    let mut and_terms: Vec<String> = Vec::new();
    if terms.len() == 1 {
        and_terms = terms[0]
            .split_whitespace()
            .filter(|t| t.chars().count() >= 2)
            .take(3)
            .map(str::to_string)
            .collect();
    }
    if and_terms.len() > 1 {
        terms = and_terms.clone();
    }
    let multi_and = and_terms.len() > 1;

    let time_sql = time_sql(filter_time);
    let size_sql = size_sql(filter_size);
    let mut term_preds = Vec::new();
    for t in &terms {
        term_preds.push(term_name_predicate(state, t).await);
    }

    let pool_res = state.pg.pool(&state.settings, "bitmagnet_db").await;
    let pool = match pool_res {
        Ok(Some(p)) => p,
        Ok(None) => return Err(BITMAGNET_DB_UNAVAILABLE.to_string()),
        Err(e) => {
            return Err(e
                .detail_str()
                .unwrap_or(BITMAGNET_DB_UNAVAILABLE)
                .to_string());
        }
    };

    let fetch_n = size + 1;
    let query_result: Result<Vec<Value>, String> = async {
        if term_preds.len() == 1 || multi_and {
            let mut wsb = SqlBuilder::new();
            if multi_and {
                let mut combined = Vec::new();
                let mut comb_params = Vec::new();
                for (w, ps) in &term_preds {
                    let (rsql, rps) = crate::pgutil::renumber_fragment(w, ps, comb_params.len());
                    combined.push(format!("({rsql})"));
                    comb_params.extend(rps);
                }
                wsb.sql = combined.join(" AND ");
                wsb.params = comb_params;
            } else {
                wsb.push_fragment(&term_preds[0].0, term_preds[0].1.clone());
            }
            let order_sql = if sort_type == "relevance" || sort_type == "default" {
                relevance_order_sql(&mut wsb, &terms)
            } else {
                match sort_type {
                    "size" => "t.size DESC".to_string(),
                    "count" => "COALESCE(t.files_count, 0) DESC".to_string(),
                    _ => "t.created_at DESC".to_string(),
                }
            };
            let lim_ph = wsb.push_bind(PgParam::Int(fetch_n));
            let off_ph = wsb.push_bind(PgParam::Int(offset));
            let mut full_sql = format!(
                "WITH filtered AS (SELECT t.info_hash, t.name, t.size, t.files_count, t.files_status, t.extension, t.created_at, t.updated_at FROM torrents t WHERE {} {time_sql} {size_sql} ORDER BY {order_sql} LIMIT {lim_ph} OFFSET {off_ph})",
                wsb.sql
            );
            attach_files_sql(&mut full_sql);
            let rows = pg_query_rows(&pool, &full_sql, &wsb.params, Some(SEARCH_TIMEOUT_MS), false).await?;
            Ok(rows_with_files(&rows))
        } else {
            let per = (offset + fetch_n).max(30);
            let mut tasks = futures::future::join_all(term_preds.iter().enumerate().map(|(i, (w, ps))| {
                let pool = pool.clone();
                let terms_t = terms[i].clone();
                let st = sort_type.to_string();
                let ts = time_sql.to_string();
                let ss = size_sql.to_string();
                let ps = ps.clone();
                async move {
                    let mut sb = SqlBuilder::new();
                    for p in ps {
                        sb.params.push(p);
                    }
                    let ord = if st == "relevance" || st == "default" {
                        relevance_order_sql(&mut sb, &[terms_t])
                    } else {
                        match st.as_str() {
                            "size" => "t.size DESC".to_string(),
                            "count" => "COALESCE(t.files_count, 0) DESC".to_string(),
                            _ => "t.created_at DESC".to_string(),
                        }
                    };
                    let lim_ph = sb.push_bind(PgParam::Int(per));
                    let sql = format!(
                        "SELECT t.info_hash, t.name, t.size, t.files_count, t.files_status, t.extension, t.created_at, t.updated_at FROM torrents t WHERE {w} {ts} {ss} ORDER BY {ord} LIMIT {lim_ph}"
                    );
                    let rows = pg_query_rows(&pool, &sql, &sb.params, Some(SEARCH_TIMEOUT_MS), false).await?;
                    Ok(rows.iter().map(bm_row_to_json).collect::<Vec<Value>>())
                }
            }))
            .await;

            let mut merged: Vec<Value> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            let mut parts_count = 0;
            let mut first_err: Option<String> = None;
            for res in tasks.drain(..) {
                match res {
                    Ok(rows) => {
                        parts_count += 1;
                        for r in rows {
                            let h = crate::common::py_str_or_empty(r.get("info_hash"));
                            if seen.insert(h) {
                                merged.push(r);
                            }
                        }
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }
            if first_err.is_some() && parts_count == 0 {
                return Err(first_err.unwrap_or_else(|| "Bitmagnet 查询失败".into()));
            }

            if sort_type == "relevance" || sort_type == "default" {
                merged.sort_by_key(|r| {
                    let name = crate::common::py_str_or_empty(r.get("name"));
                    let rank = terms
                        .iter()
                        .map(|t| rexhub_text::keywords::name_rank(&name, t))
                        .min()
                        .unwrap_or(6);
                    (
                        rank,
                        name.chars().count() as i64,
                        -crate::pgutil::row_val_i64(r.get("created_at")),
                        crate::common::py_str_or_empty(r.get("info_hash")),
                    )
                });
            } else {
                merged.sort_by_key(|r| {
                    let primary = match sort_type {
                        "size" => crate::pgutil::row_val_i64(r.get("size")),
                        "count" => crate::pgutil::row_val_i64(r.get("files_count")),
                        _ => crate::pgutil::row_val_i64(r.get("created_at")),
                    };
                    std::cmp::Reverse(primary)
                });
            }

            let page_rows: Vec<Value> = merged
                .into_iter()
                .skip(offset.max(0) as usize)
                .take(fetch_n.max(0) as usize)
                .collect();
            if page_rows.is_empty() {
                return Ok(Vec::new());
            }
            let mut sb = SqlBuilder::new();
            let mut vals = Vec::new();
            for (i, r) in page_rows.iter().enumerate() {
                let hex_h = crate::common::py_str_or_empty(r.get("info_hash"));
                let ph1 = sb.push_bind(PgParam::Text(hex_h));
                let ph2 = sb.push_bind(PgParam::Int(i as i64));
                vals.push(format!("(decode({ph1}, 'hex'), {ph2}::int)"));
            }
            sb.sql.push_str(&format!(
                "WITH filtered AS (SELECT t.info_hash, t.name, t.size, t.files_count, t.files_status, t.extension, t.created_at, t.updated_at, v.ord FROM (VALUES {}) AS v(info_hash, ord) JOIN torrents t ON t.info_hash = v.info_hash ORDER BY v.ord) ",
                vals.join(", ")
            ));
            let mut attach = String::new();
            attach_files_sql(&mut attach);
            sb.sql.push_str(&attach);
            sb.sql.push_str(" ORDER BY filtered.ord");
            let rows = pg_query_rows(&pool, &sb.sql, &sb.params, Some(SEARCH_TIMEOUT_MS), false).await?;
            Ok(rows_with_files(&rows))
        }
    }
    .await;

    let rows = query_result.map_err(|e| {
        if is_stmt_timeout(&e) {
            "BT 库搜索超时，请缩短关键词或稍后再试".to_string()
        } else {
            format!("Bitmagnet 查询失败: {e}")
        }
    })?;

    let has_more = (rows.len() as i64) > size;
    let page_rows: Vec<Value> = rows.into_iter().take(size as usize).collect();
    let items: Vec<Value> = page_rows
        .iter()
        .map(|r| item_from_row(r, Some(SEARCH_FILES_MAX)))
        .collect();
    let cost_ms = t0.elapsed().as_millis() as i64;
    let total = offset + items.len() as i64 + if has_more { size } else { 0 };
    Ok(json!({
        "keyword": kw,
        "keywords": terms,
        "page": page,
        "source": "bitmagnet",
        "baseUrl": "",
        "openUrl": "",
        "items": items,
        "total": total,
        "hasMore": has_more,
        "costMs": cost_ms,
    }))
}

pub async fn meta(state: &CoreState) -> Value {
    let configured = crate::pgutil::bm_is_configured(state).await;
    json!({
        "source": "bitmagnet",
        "configured": configured,
        "baseUrl": "",
        "openUrl": "",
    })
}
