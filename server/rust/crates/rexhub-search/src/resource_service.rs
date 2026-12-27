use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use serde_json::{Map, Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgRow;

use rexhub_core::CoreState;
use rexhub_text::av::{is_av_code_keyword, is_uncensored_maker_code};

use crate::common::py_str_or_empty;
use crate::keyword_sql::{
    build_candidate_clause, build_cjk_bigram_clause, build_relevance_order_by_with_title,
    build_search_source_fast,
};
use crate::pgutil::{
    PgParam, RESOURCE_DB_UNAVAILABLE, is_timeout_msg, pg_query_rows, renumber_fragment, row_i64,
    row_opt_i64, row_str, row_str_vec, row_ts_iso,
};
use crate::region::{board_fid_allowed, normalize_search_region, region_allowlist_sql};
use crate::resource_sql::{
    ED2K_RESOURCES, MAX_SEARCH_OFFSET, ai_fast_search_sql, bm_arm_order, bm_count_query,
    build_browse_plan, build_prefer_filter_sql, detail_select_sql, ed2k_time_filter_sql,
    format_bm_search_list_sql, format_search_list_sql, public_resource_filter, search_count_sql,
    size_filter_sql, sort_sql,
};
use crate::row_format::{download_hashes_of_row, format_resource, format_resources, is_hash_str};
use sqlx::Row;

pub const BROWSE_TIMEOUT_MS: u64 = 8000;
const SEARCH_LIST_TIMEOUT_MS: u64 = 8000;
const SEARCH_COUNT_TIMEOUT_MS: u64 = 2500;
const SEARCH_COUNT_CAP: i64 = 1000;
const SEARCH_CACHE_TTL_S: u64 = 30;
const SEARCH_CACHE_MAX: usize = 64;

#[derive(Debug)]
pub enum SvcError {
    Unavailable(String),
    ValueError(String),
    Db(String),
}

impl SvcError {
    pub fn db_msg(&self) -> &str {
        match self {
            SvcError::Unavailable(m) | SvcError::ValueError(m) | SvcError::Db(m) => m,
        }
    }
}

static SEARCH_CACHE: LazyLock<Mutex<HashMap<String, (Instant, Value)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
type ExtFlags = (u64, Option<bool>, Option<bool>);
static EXT_STATE: LazyLock<Mutex<ExtFlags>> = LazyLock::new(|| Mutex::new((0, None, None)));

async fn resource_pool(state: &CoreState) -> Result<PgPool, SvcError> {
    state
        .pg
        .pool(&state.settings, "resource_db")
        .await
        .map_err(|e| {
            SvcError::Unavailable(
                e.detail_str()
                    .unwrap_or(RESOURCE_DB_UNAVAILABLE)
                    .to_string(),
            )
        })?
        .ok_or_else(|| SvcError::Unavailable(RESOURCE_DB_UNAVAILABLE.to_string()))
}

async fn pg_trgm_available(state: &CoreState, pool: &PgPool) -> bool {
    let pool_gen = state.pg.pool_generation("resource_db");
    {
        let st = EXT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.0 == pool_gen
            && let Some(v) = st.1
        {
            return v;
        }
    }
    let ok = pg_query_rows(
        pool,
        "SELECT 1 FROM pg_extension WHERE extname = 'pg_trgm' LIMIT 1",
        &[],
        Some(5000),
        false,
    )
    .await
    .map(|r| !r.is_empty())
    .unwrap_or(false);
    let mut st = EXT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.0 != pool_gen {
        *st = (pool_gen, None, None);
    }
    st.1 = Some(ok);
    ok
}

async fn cjk_bigram_available(state: &CoreState, pool: &PgPool) -> bool {
    let pool_gen = state.pg.pool_generation("resource_db");
    {
        let st = EXT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.0 == pool_gen
            && let Some(v) = st.2
        {
            return v;
        }
    }
    let ok = pg_query_rows(
        pool,
        "SELECT 1 FROM pg_proc WHERE proname = 'cjk_bigrams' LIMIT 1",
        &[],
        Some(5000),
        false,
    )
    .await
    .map(|r| !r.is_empty())
    .unwrap_or(false);
    let mut st = EXT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.0 != pool_gen {
        *st = (pool_gen, None, None);
    }
    st.2 = Some(ok);
    ok
}

fn cache_get(key: &str) -> Option<Value> {
    let mut map = SEARCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some((ts, v)) = map.get(key)
        && now.duration_since(*ts).as_secs_f64() <= SEARCH_CACHE_TTL_S as f64
    {
        return Some(v.clone());
    }
    map.remove(key);
    None
}

fn cache_set(key: String, val: Value) {
    let mut map = SEARCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= SEARCH_CACHE_MAX
        && !map.contains_key(&key)
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (ts, _))| *ts)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.insert(key, (Instant::now(), val));
}

static FORUM_MAP_NAMES: LazyLock<Option<HashMap<String, String>>> = LazyLock::new(|| {
    let content = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../maps/sites/sehuatang-forum.json"
    ));
    Some(parse_board_names_map(
        &serde_json::from_str::<Value>(content).ok()?,
    ))
});

/// fid → 该板块/子板在 article 表中的 section 名。
/// 历史数据已统一回填为旧格式「主板块 · 子板」，子板只匹配带前缀的 name。
fn parse_board_names_map(raw: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(cats) = raw.as_array() {
        for cat in cats {
            if let Some(boards) = cat.get("boards").and_then(Value::as_array) {
                for board in boards {
                    let fid = py_str_or_empty(board.get("fid")).trim().to_string();
                    let name = py_str_or_empty(board.get("name")).trim().to_string();
                    if !fid.is_empty() && !name.is_empty() {
                        out.insert(fid, name);
                    }
                    if let Some(types) = board.get("types").and_then(Value::as_array) {
                        for t in types {
                            let key = py_str_or_empty(t.get("key")).trim().to_string();
                            let tname = py_str_or_empty(t.get("name")).trim().to_string();
                            if !key.is_empty() && !tname.is_empty() {
                                out.insert(key, tname);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn board_section_names(state: &CoreState, fid: &str) -> Vec<String> {
    // Prefer maps_dir override when present (tests / deployments), fallback to embedded map.
    let disk_map: Option<HashMap<String, String>> =
        std::fs::read_to_string(state.paths.maps_dir.join("sites/sehuatang-forum.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .map(|v| parse_board_names_map(&v));
    let empty = HashMap::new();
    let mapping = disk_map
        .as_ref()
        .or(FORUM_MAP_NAMES.as_ref())
        .unwrap_or(&empty);

    let mut names: Vec<String> = Vec::new();
    if let Some(exact) = mapping.get(fid)
        && !exact.is_empty()
    {
        names.push(exact.clone());
    }
    let prefix = format!("{fid}:");
    for (k, n) in mapping {
        if k.starts_with(&prefix) && !names.contains(n) {
            names.push(n.clone());
        }
    }
    names
}

fn list_row_to_json(r: &PgRow) -> Value {
    let tid = row_opt_i64(r, "tid");
    let published_at = row_ts_iso(r, "published_at");
    let mut obj = Map::new();
    obj.insert("hash".into(), Value::String(row_str(r, "hash")));
    obj.insert("filename".into(), Value::String(row_str(r, "filename")));
    obj.insert("size".into(), Value::String(row_str(r, "size")));
    obj.insert("ed2k_link".into(), Value::String(row_str(r, "ed2k_link")));
    obj.insert("extension".into(), Value::String(row_str(r, "extension")));
    obj.insert("created_at".into(), row_ts_iso(r, "created_at"));
    obj.insert("updated_at".into(), row_ts_iso(r, "updated_at"));
    obj.insert("tid".into(), tid.map(Value::from).unwrap_or(Value::Null));
    obj.insert("title".into(), Value::String(row_str(r, "title")));
    obj.insert(
        "description".into(),
        Value::String(row_str(r, "description")),
    );
    obj.insert("source_url".into(), Value::String(row_str(r, "source_url")));
    obj.insert("board_fid".into(), Value::String(row_str(r, "board_fid")));
    obj.insert("board_name".into(), Value::String(row_str(r, "board_name")));
    obj.insert("forum_id".into(), Value::String(row_str(r, "forum_id")));
    obj.insert(
        "row_index".into(),
        row_opt_i64(r, "row_index")
            .map(Value::from)
            .unwrap_or(Value::Null),
    );
    obj.insert("published_at".into(), published_at);
    obj.insert(
        "preview_images".into(),
        json!(row_str_vec(r, "preview_images")),
    );
    obj.insert("ed2k_links".into(), json!(row_str_vec(r, "ed2k_links")));
    obj.insert(
        "post_ed2k_links".into(),
        json!(row_str_vec(r, "post_ed2k_links")),
    );
    obj.insert(
        "post_resource_names".into(),
        json!(row_str_vec(r, "post_resource_names")),
    );
    obj.insert(
        "post_resource_count".into(),
        Value::from(row_i64(r, "post_resource_count")),
    );
    obj.insert(
        "extract_password".into(),
        Value::String(row_str(r, "extract_password")),
    );
    if let Ok(Some(t)) = r.try_get::<Option<i32>, _>("__total") {
        obj.insert("__total".into(), Value::from(t));
    } else if let Ok(Some(t)) = r.try_get::<Option<i64>, _>("__total") {
        obj.insert("__total".into(), Value::from(t));
    }
    if let Ok(Some(pg)) = r.try_get::<Option<bool>, _>("_post_grouped")
        && pg
    {
        obj.insert("_post_grouped".into(), Value::Bool(true));
    }
    Value::Object(obj)
}

async fn pack_unsplit_hashes(pool: &PgPool, rows: &[Value]) -> HashSet<String> {
    let mut cand: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        let hashes = download_hashes_of_row(row);
        if hashes.len() > 1 {
            cand.insert(py_str_or_empty(row.get("hash")).to_uppercase(), hashes);
        }
    }
    if cand.is_empty() {
        return HashSet::new();
    }
    let mut all_hashes: Vec<String> = cand.values().flat_map(|v| v.iter().cloned()).collect();
    all_hashes.sort();
    all_hashes.dedup();
    let sql = format!("SELECT hash FROM {ED2K_RESOURCES} r WHERE hash = ANY($1)");
    let found_rows = match pg_query_rows(
        pool,
        &sql,
        &[PgParam::TextArray(all_hashes)],
        Some(8000),
        false,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return HashSet::new(),
    };
    let found: HashSet<String> = found_rows
        .iter()
        .map(|r| row_str(r, "hash").to_uppercase())
        .collect();
    cand.into_iter()
        .filter(|(_, hs)| hs.iter().any(|h| !found.contains(h)))
        .map(|(k, _)| k)
        .collect()
}

async fn format_rows_with_pool(pool: &PgPool, rows: &[Value]) -> Vec<Value> {
    let unsplit = pack_unsplit_hashes(pool, rows).await;
    format_resources(rows, &unsplit)
}

pub async fn resource_by_hash(state: &CoreState, hash_: &str) -> Result<Option<Value>, SvcError> {
    let h = hash_.trim().to_uppercase();
    if h.is_empty() {
        return Ok(None);
    }
    let pool = resource_pool(state).await?;
    let rows = pg_query_rows(
        &pool,
        &detail_select_sql(),
        &[PgParam::Text(h)],
        None,
        false,
    )
    .await
    .map_err(SvcError::Db)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut row = list_row_to_json(&rows[0]);
    let post_links: Vec<String> = row
        .get("post_ed2k_links")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| py_str_or_empty(Some(v))).collect())
        .unwrap_or_default();
    if !post_links.is_empty() {
        row["ed2k_links"] = json!(post_links);
    }

    let tid = row_opt_i64(&rows[0], "tid").unwrap_or(0);
    if tid != 0 {
        // 详情行来自 META_LATERAL_BASE：forum_id 已优先取 article.forum_id（回退 website）
        let mut forum_id = row_str(&rows[0], "forum_id");
        if forum_id.is_empty() {
            forum_id = "sehuatang".to_string();
        }
        let res_pg = pg_query_rows(
            &pool,
            "SELECT row_index, COALESCE(resource_name, '') AS resource_name, COALESCE(link_count, 0) AS link_count, COALESCE(size_bytes, label_size, 0) AS size_bytes, COALESCE(preview_images, '') AS preview_images FROM article_resources WHERE forum_id = $1 AND tid = $2 ORDER BY row_index ASC LIMIT 5000",
            &[PgParam::Text(forum_id.clone()), PgParam::Int(tid)],
            Some(8000),
            false,
        )
        .await
        .map_err(SvcError::Db)?;
        let link_pg = pg_query_rows(
            &pool,
            "SELECT row_index, COALESCE(filename, '') AS filename, link, hash, COALESCE(preview_images, '') AS preview_images FROM article_links WHERE forum_id = $1 AND tid = $2 AND COALESCE(link, '') <> '' ORDER BY row_index ASC, is_primary DESC, ordinal ASC, id ASC LIMIT 20000",
            &[PgParam::Text(forum_id), PgParam::Int(tid)],
            Some(8000),
            false,
        )
        .await
        .map_err(SvcError::Db)?;
        let res_json: Vec<Value> = res_pg
            .iter()
            .map(|r| {
                json!({
                    "row_index": row_i64(r, "row_index"),
                    "resource_name": row_str(r, "resource_name"),
                    "link_count": row_i64(r, "link_count"),
                    "size_bytes": row_i64(r, "size_bytes"),
                    "preview_images": row_str(r, "preview_images"),
                })
            })
            .collect();
        let link_json: Vec<Value> = link_pg
            .iter()
            .map(|r| {
                json!({
                    "row_index": row_i64(r, "row_index"),
                    "filename": row_str(r, "filename"),
                    "link": row_str(r, "link"),
                    "hash": row_str(r, "hash"),
                    "preview_images": row_str(r, "preview_images"),
                })
            })
            .collect();
        row["resources"] = Value::Array(build_detail_resources(&res_json, &link_json));
    }

    Ok(Some(format_resource(&row, true)))
}

/// Pure group assembly by `article_resources.row_index` (browse.py detail grouping).
/// `resource_name` wins; only empty resource_name falls back to first link's filename.
pub fn build_detail_resources(res_rows: &[Value], link_rows: &[Value]) -> Vec<Value> {
    let mut links_by_group: BTreeMap<i64, Vec<&Value>> = BTreeMap::new();
    for lr in link_rows {
        let idx = crate::pgutil::row_val_i64(lr.get("row_index"));
        links_by_group.entry(idx).or_default().push(lr);
    }

    let mut groups: Vec<(i64, String, i64, i64, String)> = Vec::new();
    let mut seen_idx: HashSet<i64> = HashSet::new();
    for rr in res_rows {
        let idx = crate::pgutil::row_val_i64(rr.get("row_index"));
        seen_idx.insert(idx);
        groups.push((
            idx,
            py_str_or_empty(rr.get("resource_name")).trim().to_string(),
            crate::pgutil::row_val_i64(rr.get("link_count")),
            crate::pgutil::row_val_i64(rr.get("size_bytes")),
            py_str_or_empty(rr.get("preview_images")).trim().to_string(),
        ));
    }
    for (idx, grp) in &links_by_group {
        if seen_idx.contains(idx) || grp.is_empty() {
            continue;
        }
        let first = grp[0];
        groups.push((
            *idx,
            py_str_or_empty(first.get("filename")).trim().to_string(),
            grp.len() as i64,
            0,
            py_str_or_empty(first.get("preview_images"))
                .trim()
                .to_string(),
        ));
    }
    groups.sort_by_key(|g| g.0);

    let mut resources = Vec::new();
    for (idx, resource_name, link_count, size_bytes, raw_resource_images) in groups {
        let group_rows = links_by_group.get(&idx).cloned().unwrap_or_default();
        let mut links: Vec<Value> = Vec::new();
        let mut images: Vec<String> = Vec::new();
        let mut seen_images: HashSet<String> = HashSet::new();
        for lr in &group_rows {
            let link = py_str_or_empty(lr.get("link")).trim().to_string();
            if !link.is_empty() {
                links.push(json!({
                    "link": link,
                    "hash": py_str_or_empty(lr.get("hash")).trim().to_uppercase(),
                    "filename": py_str_or_empty(lr.get("filename")).trim(),
                }));
            }
            for img in py_str_or_empty(lr.get("preview_images")).split(',') {
                let im = img.trim().to_string();
                if !im.is_empty() && seen_images.insert(im.clone()) {
                    images.push(im);
                }
            }
        }
        let resource_images: Vec<String> = raw_resource_images
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !resource_images.is_empty() {
            images = resource_images;
        }
        let filename = group_rows
            .first()
            .map(|lr| py_str_or_empty(lr.get("filename")).trim().to_string())
            .unwrap_or_default();
        let name = if resource_name.is_empty() {
            filename.clone()
        } else {
            resource_name
        };
        let first_link = links
            .first()
            .and_then(|l| l.get("link"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let first_hash = group_rows
            .first()
            .map(|lr| py_str_or_empty(lr.get("hash")).trim().to_uppercase())
            .unwrap_or_default();
        resources.push(json!({
            "name": name,
            "filename": filename,
            "link": first_link,
            "links": links,
            "link_count": if link_count != 0 { link_count } else { links.len() as i64 },
            "size_bytes": size_bytes,
            "hash": first_hash,
            "images": images,
        }));
    }
    resources
}

pub struct SearchParams {
    pub keyword: String,
    pub p: i64,
    pub ps: i64,
    pub sort_type: String,
    pub filter_time: String,
    pub filter_size: String,
    pub match_mode: String,
    pub with_total_count: bool,
    pub count_only: bool,
    pub prefer_chinese: bool,
    pub prefer_crack: bool,
    pub japan_censored: bool,
    pub region: Option<String>,
    pub include_optional_boards: bool,
    pub ai_fast: bool,
}

fn normalize_match_mode(value: &str) -> String {
    let _ = value;
    "exact".to_string()
}

fn normalize_sort_type(value: &str) -> &'static str {
    match value.trim().to_lowercase().as_str() {
        "date" => "date",
        "size" => "size",
        "relevance" => "relevance",
        _ => "relevance",
    }
}

async fn kw_filter_search(
    kw_items: &[Value],
    mode: &str,
    full_plain: &str,
) -> (String, Vec<PgParam>) {
    let (sql, params, _) =
        rexhub_text::keywords::build_keyword_filter(kw_items, mode, Some(full_plain), "search");
    (sql, params.iter().map(PgParam::from_json).collect())
}

async fn candidate_clause(
    state: &CoreState,
    pool: &PgPool,
    kw: &str,
    kw_items: &[Value],
    full_plain: &str,
) -> (String, Vec<PgParam>) {
    if rexhub_text::keywords::has_cjk(kw) {
        if cjk_bigram_available(state, pool).await {
            return build_cjk_bigram_clause(kw_items, full_plain);
        }
        let (sql, ps) = kw_filter_search(kw_items, "exact", full_plain).await;
        return (sql, ps);
    }
    build_candidate_clause(kw_items, full_plain)
}

#[allow(clippy::too_many_arguments)]
pub async fn browse_resources(
    state: &CoreState,
    p: i64,
    ps: i64,
    link_kind: Option<&str>,
    board_fid: Option<&str>,
    board: Option<&str>,
    board_parent: Option<&str>,
    keyword: Option<&str>,
    with_total_count: bool,
) -> Result<Value, SvcError> {
    let fid_clean = board_fid.unwrap_or("").trim().to_string();
    let fid_sections = if !fid_clean.is_empty() {
        board_section_names(state, &fid_clean)
    } else {
        Vec::new()
    };
    // 板块/最新列表的同一页请求在短时间内容易反复触发（返回、切板、翻回），
    // 复用搜索缓存做 30s 短缓存，降低 PG 重复扫描。
    let cache_key = {
        let mut ck = BTreeMap::new();
        ck.insert("kind", json!("browse"));
        ck.insert("pool_gen", json!(state.pg.pool_generation("resource_db")));
        ck.insert("p", json!(p));
        ck.insert("ps", json!(ps));
        ck.insert("lk", json!(link_kind.unwrap_or("").trim()));
        ck.insert("fid", json!(fid_clean));
        ck.insert("board", json!(board.unwrap_or("").trim()));
        ck.insert("parent", json!(board_parent.unwrap_or("").trim()));
        ck.insert("kw", json!(keyword.unwrap_or("").trim()));
        ck.insert("wtc", json!(with_total_count));
        serde_json::to_string(&ck).unwrap_or_default()
    };
    if let Some(hit) = cache_get(&cache_key) {
        return Ok(hit);
    }
    let plan = build_browse_plan(&crate::resource_sql::BrowseQuery {
        p,
        ps,
        link_kind,
        board_fid,
        board,
        board_parent,
        keyword,
        with_total_count,
        fid_sections,
    });
    if plan.beyond_cap {
        return Ok(json!({
            "resources": [],
            "total_count": plan.offset,
            "page": plan.page,
            "page_size": plan.page_size,
            "has_more": false,
        }));
    }
    let pool = resource_pool(state).await?;

    let raw_rows = pg_query_rows(
        &pool,
        &plan.list_sql,
        &plan.list_params,
        Some(BROWSE_TIMEOUT_MS),
        false,
    )
    .await
    .map_err(SvcError::Db)?;

    let (total, has_more, out_rows): (i64, bool, Vec<PgRow>) = if with_total_count {
        let mut rows_vec = raw_rows;
        if let Some(csql) = &plan.count_sql {
            match pg_query_rows(
                &pool,
                csql,
                &plan.count_params,
                Some(BROWSE_TIMEOUT_MS),
                false,
            )
            .await
            {
                Ok(crows) => {
                    let total = crows
                        .first()
                        .map(|r| row_i64(r, "total_count"))
                        .unwrap_or(0);
                    let hm = plan.offset + (rows_vec.len() as i64) < total;
                    rows_vec.truncate(plan.page_size.max(0) as usize);
                    (total, hm, rows_vec)
                }
                Err(e) => {
                    if !is_timeout_msg(&e) {
                        return Err(SvcError::Db(e));
                    }
                    let total = plan.offset + rows_vec.len() as i64;
                    rows_vec.truncate(plan.page_size.max(0) as usize);
                    (total, true, rows_vec)
                }
            }
        } else {
            let n = rows_vec.len();
            (n as i64, false, rows_vec)
        }
    } else {
        let mut rows_vec = raw_rows;
        let hm = rows_vec.len() as i64 > plan.page_size;
        rows_vec.truncate(plan.page_size.max(0) as usize);
        let n = rows_vec.len() as i64;
        let total = plan.offset + n + if hm { 1 } else { 0 };
        (total, hm, rows_vec)
    };

    let json_rows: Vec<Value> = out_rows.iter().map(list_row_to_json).collect();
    let formatted = format_rows_with_pool(&pool, &json_rows).await;
    let payload = json!({
        "resources": formatted,
        "total_count": total,
        "page": plan.page,
        "page_size": plan.page_size,
        "has_more": has_more,
    });
    cache_set(cache_key, payload.clone());
    Ok(payload)
}

pub async fn search_resources(state: &CoreState, sp: &SearchParams) -> Result<Value, SvcError> {
    let kw = sp.keyword.trim().to_string();
    if kw.chars().count() < 2 {
        return Err(SvcError::ValueError("关键词至少 2 个字符".to_string()));
    }
    let page = sp.p.max(1);
    let page_size = sp.ps.clamp(1, 80);
    let raw_offset = page.saturating_sub(1).saturating_mul(page_size);
    let offset = raw_offset.min(MAX_SEARCH_OFFSET);
    let beyond_cap = raw_offset > MAX_SEARCH_OFFSET;
    let mode = normalize_match_mode(&sp.match_mode);
    let sort_key = normalize_sort_type(&sp.sort_type);

    let mut ck_map = BTreeMap::new();
    ck_map.insert("pool_gen", json!(state.pg.pool_generation("resource_db")));
    ck_map.insert("kw", json!(kw));
    ck_map.insert("p", json!(page));
    ck_map.insert("ps", json!(page_size));
    ck_map.insert("sort", json!(sp.sort_type));
    ck_map.insert("time", json!(sp.filter_time));
    ck_map.insert("size", json!(sp.filter_size));
    ck_map.insert("mode", json!(mode));
    ck_map.insert("wtc", json!(sp.with_total_count));
    ck_map.insert("co", json!(sp.count_only));
    ck_map.insert("cn", json!(sp.prefer_chinese));
    ck_map.insert("ck", json!(sp.prefer_crack));
    ck_map.insert("yc", json!(sp.japan_censored));
    ck_map.insert("region", json!(sp.region.clone().unwrap_or_default()));
    ck_map.insert("optb", json!(sp.include_optional_boards));
    ck_map.insert("aif", json!(sp.ai_fast));
    let cache_key = serde_json::to_string(&ck_map).unwrap_or_default();
    if let Some(hit) = cache_get(&cache_key) {
        return Ok(hit);
    }

    // Non-hash keywords beyond the deep-paging cap return a cached empty page without touching PG.
    if beyond_cap && !is_hash_str(&kw) {
        let kw_items: Vec<Value> = rexhub_text::keywords::extract_keywords(&kw, &mode);
        let kw_names: Vec<Value> = kw_items
            .iter()
            .map(|x| x.get("keyword").cloned().unwrap_or(Value::Null))
            .collect();
        let payload = json!({
            "keywords": kw_names,
            "resources": [],
            "total_count": offset,
            "has_more": false,
            "page": page,
            "page_size": page_size,
            "match_mode": mode,
        });
        cache_set(cache_key, payload.clone());
        return Ok(payload);
    }

    let pool = resource_pool(state).await?;

    let trgm_ok = pg_trgm_available(state, &pool).await;
    let trgm_usable = rexhub_text::keywords::trgm_usable(&kw);
    let use_trgm = trgm_ok && trgm_usable && !is_av_code_keyword(&kw);
    let cjk_kw = rexhub_text::keywords::has_cjk(&kw);
    let bigram_ok = if cjk_kw {
        cjk_bigram_available(state, &pool).await
    } else {
        false
    };
    let force_ordered = !trgm_usable && !(cjk_kw && bigram_ok);
    let full_plain = kw.replace('"', "").trim().to_string();

    if is_hash_str(&kw) {
        let one = resource_by_hash(state, &kw).await?;
        let items: Vec<Value> = one.into_iter().collect();
        let total = items.len() as i64;
        let payload = json!({
            "keywords": [kw.to_uppercase()],
            "resources": if sp.count_only { Vec::<Value>::new() } else { items },
            "total_count": total,
            "has_more": false,
            "page": 1,
            "page_size": page_size,
            "match_mode": mode,
        });
        cache_set(cache_key, payload.clone());
        return Ok(payload);
    }

    let crack = sp.prefer_crack && !is_uncensored_maker_code(&kw);
    let resolved_region = normalize_search_region(sp.region.as_deref()).or_else(|| {
        if sp.japan_censored {
            Some("japan_censored".to_string())
        } else {
            None
        }
    });

    let kw_items: Vec<Value> = rexhub_text::keywords::extract_keywords(&kw, &mode);
    let kw_names: Vec<Value> = kw_items
        .iter()
        .map(|x| x.get("keyword").cloned().unwrap_or(Value::Null))
        .collect();

    if beyond_cap {
        let payload = json!({
            "keywords": kw_names,
            "resources": [],
            "total_count": offset,
            "has_more": false,
            "page": page,
            "page_size": page_size,
            "match_mode": mode,
        });
        cache_set(cache_key, payload.clone());
        return Ok(payload);
    }

    // 单关键词精确检索快路径：三分支直接 UNION ALL 命中行，避免 hash 二次回查大表。
    let (source_sql, fast_source_params): (String, Option<Vec<PgParam>>) =
        match build_search_source_fast(&kw_items, &mode, &full_plain, cjk_kw && bigram_ok) {
            Some((src, ps)) => {
                let (renum, ordered) = renumber_fragment(&src, &ps, 0);
                (renum, Some(ordered))
            }
            None => (ED2K_RESOURCES.to_string(), None),
        };

    // Region SQL depends on forum.sehuatang settings; build with inline fid literals.
    let region_sql_owned = if let Some(ref rk) = resolved_region {
        // Only non-empty when settings provide overrides; compute below with map loaded lazily.
        let map = crate::region::forum_region_by_key(state).await;
        region_allowlist_sql(rk, &map)
    } else {
        String::new()
    };
    let prefer_sql = build_prefer_filter_sql(sp.prefer_chinese, crack);
    let extra_filters = format!(
        "{}\n{}",
        ed2k_time_filter_sql(&sp.filter_time),
        size_filter_sql(&sp.filter_size)
    );

    let use_bitmagnet = prefer_sql.trim().is_empty()
        && region_sql_owned.trim().is_empty()
        && matches!(sort_key, "default" | "date" | "size");

    if use_bitmagnet && sp.ai_fast && !cjk_kw {
        let mut seen_kw = std::collections::HashSet::new();
        let mut kws: Vec<String> = Vec::new();
        for item in &kw_items {
            let t = crate::common::py_str_or_empty(item.get("keyword"));
            let t = t.trim();
            if !t.is_empty() && seen_kw.insert(t.to_string()) {
                kws.push(t.to_string());
            }
            if kws.len() >= 4 {
                break;
            }
        }
        if kws.is_empty() && !full_plain.is_empty() {
            kws.push(full_plain.clone());
        }
        let patterns: Vec<PgParam> = kws
            .iter()
            .map(|s| PgParam::Text(format!("%{}%", crate::common::escape_ilike(s))))
            .collect();
        let kw_count = patterns.len().max(1);
        let order = if sort_key == "size" {
            sort_sql("size")
        } else {
            sort_sql("date")
        };
        let sql = ai_fast_search_sql(kw_count, order, kw_count + 1, kw_count + 2);
        let mut params = if patterns.is_empty() {
            vec![PgParam::Text("%".to_string())]
        } else {
            patterns
        };
        params.push(PgParam::Int(page_size));
        params.push(PgParam::Int(offset));
        let rows_raw = pg_query_rows(&pool, &sql, &params, Some(SEARCH_LIST_TIMEOUT_MS), false)
            .await
            .map_err(SvcError::Db)?;
        let mut page_rows: Vec<Value> = rows_raw.iter().map(list_row_to_json).collect();
        let mut total = page_rows
            .first()
            .map(|r| crate::pgutil::row_val_i64(r.get("__total")))
            .unwrap_or(0);
        for r in &mut page_rows {
            if let Some(obj) = r.as_object_mut() {
                obj.remove("__total");
            }
        }
        let has_more = offset + (page_rows.len() as i64) < total;
        if total < offset + page_rows.len() as i64 {
            total = offset + page_rows.len() as i64;
        }
        let formatted = if sp.count_only {
            Vec::new()
        } else {
            format_rows_with_pool(&pool, &page_rows).await
        };
        let payload = json!({
            "keywords": kw_names,
            "resources": formatted,
            "total_count": total,
            "has_more": has_more && !sp.count_only,
            "page": page,
            "page_size": page_size,
            "match_mode": mode,
        });
        cache_set(cache_key, payload.clone());
        return Ok(payload);
    }

    if use_bitmagnet {
        let fast_active = fast_source_params.is_some();
        let (cand_sql, cand_params) = if let Some(ref ps) = fast_source_params {
            ("TRUE".to_string(), ps.clone())
        } else if cjk_kw {
            candidate_clause(state, &pool, &kw, &kw_items, &full_plain).await
        } else {
            kw_filter_search(&kw_items, &mode, &full_plain).await
        };
        let (w_sql, w_params) = if fast_active {
            (cand_sql.clone(), cand_params.clone())
        } else {
            renumber_fragment(&cand_sql, &cand_params, 0)
        };

        if sp.count_only {
            let total = match bm_search_count(&pool, &source_sql, &w_sql, &w_params, &extra_filters)
                .await
            {
                Ok(t) => t,
                Err(e) if is_timeout_msg(&e) => offset + page_size,
                Err(e) => return Err(SvcError::Db(e)),
            };
            let payload = json!({
                "keywords": kw_names,
                "resources": [],
                "total_count": total,
                "has_more": offset + page_size < total,
                "page": page,
                "page_size": page_size,
                "match_mode": mode,
            });
            cache_set(cache_key, payload.clone());
            return Ok(payload);
        }

        let base_fetch = if sp.with_total_count {
            page_size
        } else {
            page_size + 1
        };
        let fetch_n = if resolved_region.is_some() {
            (base_fetch * 8).max(base_fetch + 40).min(240)
        } else {
            base_fetch
        };
        let need_count = sp.with_total_count && resolved_region.is_none();
        let lim_n = w_params.len() + 1;
        let off_n = lim_n + 1;
        let order = if sort_key == "date" {
            sort_sql("date")
        } else {
            bm_arm_order(sort_key)
        };
        let list_sql = format_bm_search_list_sql(
            &source_sql,
            &w_sql,
            &extra_filters,
            order,
            "",
            need_count,
            lim_n,
            off_n,
        );
        let mut list_params = w_params.clone();
        list_params.push(PgParam::Int(fetch_n));
        list_params.push(PgParam::Int(offset));

        let rows_raw = pg_query_rows(
            &pool,
            &list_sql,
            &list_params,
            Some(SEARCH_LIST_TIMEOUT_MS),
            force_ordered && matches!(sort_key, "default" | "date"),
        )
        .await
        .map_err(SvcError::Db)?;

        let mut rows: Vec<Value> = rows_raw.iter().map(list_row_to_json).collect();
        let window_full = rows.len() as i64 >= fetch_n;
        if let Some(ref rk) = resolved_region {
            let map = crate::region::forum_region_by_key(state).await;
            rows.retain(|r| {
                board_fid_allowed(
                    r.get("board_fid").and_then(Value::as_str),
                    Some(rk),
                    Some(&map),
                )
            });
        }

        let (total, has_more, page_rows): (i64, bool, Vec<Value>) = if need_count {
            let mut t: i64 = rows
                .first()
                .and_then(|r| r.get("__total"))
                .map(|v| crate::pgutil::row_val_i64(Some(v)))
                .unwrap_or(-1);
            if t < 0 {
                match bm_search_count(&pool, &source_sql, &w_sql, &w_params, &extra_filters).await {
                    Ok(c) => t = c,
                    Err(e) if is_timeout_msg(&e) => {
                        t = offset + (rows.len() as i64).min(page_size) + 1;
                    }
                    Err(e) => return Err(SvcError::Db(e)),
                }
            }
            let hm = offset + (rows.len() as i64).min(page_size) < t;
            rows.truncate(page_size.max(0) as usize);
            (t, hm, rows)
        } else {
            let overflow = rows.len() as i64 > page_size;
            let maybe_more =
                resolved_region.is_some() && window_full && rows.len() as i64 <= page_size;
            let hm = overflow || maybe_more;
            rows.truncate(page_size.max(0) as usize);
            let total = offset + rows.len() as i64 + if hm { 1 } else { 0 };
            (total, hm, rows)
        };

        let formatted = format_rows_with_pool(&pool, &page_rows).await;
        let payload = json!({
            "keywords": kw_names,
            "resources": formatted,
            "total_count": total,
            "has_more": has_more,
            "page": page,
            "page_size": page_size,
            "match_mode": mode,
        });
        cache_set(cache_key, payload.clone());
        return Ok(payload);
    }

    // General two-phase path (prefer / region / relevance / count).
    let prefer_or_region_non_empty =
        !prefer_sql.trim().is_empty() || !region_sql_owned.trim().is_empty();
    let need_meta = prefer_or_region_non_empty || matches!(sort_key, "count" | "relevance");
    let fast_active = fast_source_params.is_some();
    let (cand_sql, cand_params) = if let Some(ref ps) = fast_source_params {
        ("TRUE".to_string(), ps.clone())
    } else if cjk_kw {
        candidate_clause(state, &pool, &kw, &kw_items, &full_plain).await
    } else {
        kw_filter_search(&kw_items, &mode, &full_plain).await
    };

    let meta_sql = format!("{prefer_sql}\n{region_sql_owned}");
    let pub_filter = public_resource_filter("r.ed2k_link");
    let (cand_sql_norm, cand_params) = if fast_active {
        (cand_sql.clone(), cand_params)
    } else {
        renumber_fragment(&cand_sql, &cand_params, 0)
    };
    let time_s = ed2k_time_filter_sql(&sp.filter_time);
    let size_s = size_filter_sql(&sp.filter_size);
    let mut where_parts = vec![
        "TRUE".to_string(),
        pub_filter.trim().to_string(),
        format!("AND ({cand_sql_norm})"),
    ];
    if !time_s.is_empty() {
        where_parts.push(time_s.to_string());
    }
    if !size_s.is_empty() {
        where_parts.push(size_s.to_string());
    }
    let where_sql = where_parts.join("\n");

    if sp.count_only {
        let csql = search_count_sql(
            &source_sql,
            &where_sql,
            if need_meta { &meta_sql } else { "" },
        );
        let crows = pg_query_rows(
            &pool,
            &csql,
            &cand_params,
            Some(SEARCH_LIST_TIMEOUT_MS),
            false,
        )
        .await
        .map_err(SvcError::Db)?;
        let total = crows
            .first()
            .map(|r| row_i64(r, "total_count"))
            .unwrap_or(0);
        let payload = json!({
            "keywords": kw_names,
            "resources": [],
            "total_count": total,
            "has_more": offset + page_size < total,
            "page": page,
            "page_size": page_size,
            "match_mode": mode,
        });
        cache_set(cache_key, payload.clone());
        return Ok(payload);
    }

    let rel_title_expr = if prefer_or_region_non_empty {
        "rs.title"
    } else {
        "r.title"
    };
    let (order, order_params) = if sort_key == "relevance" {
        build_relevance_order_by_with_title(&kw_items, &full_plain, use_trgm, rel_title_expr)
    } else {
        (sort_sql(sort_key).to_string(), Vec::new())
    };

    let base_fetch = if sp.with_total_count {
        page_size
    } else {
        page_size + 1
    };
    let fetch_n = if resolved_region.is_some() {
        (base_fetch * 8).max(base_fetch + 40).min(240)
    } else {
        base_fetch
    };
    let want_win_total = sp.with_total_count && need_meta;

    // order 内部使用局部 $1..$m 占位符，必须与 where_sql 的 $1..$k 偏移拼接，否则会引用到 cand_params。
    let run_list = |ord: &str, ord_ps: &[PgParam]| -> (String, Vec<PgParam>) {
        let (shifted_ord, ordered_ord) = renumber_fragment(ord, ord_ps, cand_params.len());
        let lim_n = cand_params.len() + ordered_ord.len() + 1;
        let off_n = lim_n + 1;
        let sql = format_search_list_sql(
            &source_sql,
            &where_sql,
            &shifted_ord,
            &meta_sql,
            need_meta,
            want_win_total,
            lim_n,
            off_n,
        );
        let mut params = cand_params.clone();
        params.extend(ordered_ord);
        params.push(PgParam::Int(fetch_n));
        params.push(PgParam::Int(offset));
        (sql, params)
    };

    let (list_sql, all_params) = run_list(&order, &order_params);
    let raw_rows = match pg_query_rows(
        &pool,
        &list_sql,
        &all_params,
        Some(SEARCH_LIST_TIMEOUT_MS),
        false,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            if use_trgm && (e.contains("similarity")) {
                // Python disables trgm cache and retries non-trgm for relevance only.
                if sort_key == "relevance" {
                    let (ord2, op2) = build_relevance_order_by_with_title(
                        &kw_items,
                        &full_plain,
                        false,
                        rel_title_expr,
                    );
                    let (ls2, p2) = run_list(&ord2, &op2);
                    pg_query_rows(&pool, &ls2, &p2, Some(SEARCH_LIST_TIMEOUT_MS), false)
                        .await
                        .map_err(SvcError::Db)?
                } else {
                    return Err(SvcError::Db(e));
                }
            } else {
                return Err(SvcError::Db(e));
            }
        }
    };

    let mut rows: Vec<Value> = raw_rows.iter().map(list_row_to_json).collect();
    let (total, has_more, page_rows): (i64, bool, Vec<Value>) = if sp.with_total_count {
        let mut t: i64 = rows
            .first()
            .and_then(|r| r.get("__total"))
            .map(|v| crate::pgutil::row_val_i64(Some(v)))
            .unwrap_or(-1);
        if t < 0 && want_win_total && rows.is_empty() && offset == 0 {
            t = 0;
        } else if t < 0 {
            let csql = search_count_sql(
                &source_sql,
                &where_sql,
                if need_meta { &meta_sql } else { "" },
            );
            let crows = pg_query_rows(
                &pool,
                &csql,
                &cand_params,
                Some(SEARCH_LIST_TIMEOUT_MS),
                false,
            )
            .await
            .map_err(SvcError::Db)?;
            t = crows
                .first()
                .map(|r| row_i64(r, "total_count"))
                .unwrap_or(0);
        }
        let hm = offset + (rows.len() as i64).min(page_size) < t;
        rows.truncate(page_size.max(0) as usize);
        (t, hm, rows)
    } else {
        let hm = rows.len() as i64 > page_size;
        rows.truncate(page_size.max(0) as usize);
        let t = offset + rows.len() as i64 + if hm { 1 } else { 0 };
        (t, hm, rows)
    };

    let formatted = format_rows_with_pool(&pool, &page_rows).await;
    let payload = json!({
        "keywords": kw_names,
        "resources": formatted,
        "total_count": total,
        "has_more": has_more,
        "page": page,
        "page_size": page_size,
        "match_mode": mode,
    });
    cache_set(cache_key, payload.clone());
    Ok(payload)
}

async fn bm_search_count(
    pool: &PgPool,
    source: &str,
    where_sql: &str,
    params: &[PgParam],
    extra_where: &str,
) -> Result<i64, String> {
    let lim_ph = format!("${}", params.len() + 1);
    let mut args = params.to_vec();
    args.push(PgParam::Int(SEARCH_COUNT_CAP + 1));
    let sql = bm_count_query(source, where_sql, extra_where, "", &lim_ph);
    let rows = pg_query_rows(pool, &sql, &args, Some(SEARCH_COUNT_TIMEOUT_MS), false).await?;
    let n = rows.first().map(|r| row_i64(r, "total")).unwrap_or(0);
    Ok(n.min(SEARCH_COUNT_CAP))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_sections_match_prefixed_type_names_only() {
        let raw = serde_json::json!([
            {
                "category": "测试",
                "boards": [
                    {
                        "name": "综合讨论区",
                        "fid": "95",
                        "types": [
                            {"key": "95:716", "name": "综合讨论区 · 情色分享", "type_name": "情色分享"}
                        ]
                    },
                    {
                        "name": "4K原版",
                        "fid": "151",
                        "types": [
                            {"key": "151:824", "name": "4K原版 · 有码", "type_name": "有码"}
                        ]
                    }
                ]
            }
        ]);
        let map = parse_board_names_map(&raw);
        assert_eq!(
            map.get("95:716").map(String::as_str),
            Some("综合讨论区 · 情色分享")
        );
        assert_eq!(
            map.get("151:824").map(String::as_str),
            Some("4K原版 · 有码")
        );
    }

    #[test]
    fn embedded_map_uses_prefixed_type_names() {
        let map = FORUM_MAP_NAMES.as_ref().expect("embedded map");
        assert_eq!(
            map.get("95:716").map(String::as_str),
            Some("综合讨论区 · 情色分享")
        );
    }
}
