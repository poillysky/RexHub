use crate::pgutil::PgParam;

pub const MAX_SEARCH_OFFSET: i64 = 10000;

pub const ED2K_RESOURCES: &str = r#"(
  SELECT
    al.hash AS hash,
    al.filename AS filename,
    COALESCE(al.size_bytes, a.size_bytes, 0) AS size,
    al.link AS ed2k_link,
    COALESCE(al.extension, '') AS extension,
    al.tid AS tid,
    al.row_index AS row_index,
    al.is_primary AS is_primary,
    COALESCE(a.title, '') AS title,
    COALESCE(a.description, '') AS description,
    a.publish_date AS published_at,
    concat_ws(
      ' ',
      COALESCE(NULLIF(al.filename, ''), ''),
      COALESCE(a.title, ''),
      COALESCE(a.description, '')
    ) AS search_string,
    a.create_time AS created_at,
    COALESCE(a.update_time, al.updated_at) AS updated_at
  FROM article_links al
  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid
  WHERE a.rejected = false
    AND COALESCE(al.link, '') <> ''
)"#;

pub const RESOURCE_SOURCES: &str = r#"(
  SELECT
    al.hash AS hash,
    al.tid AS tid,
    al.row_index AS row_index,
    a.title AS title,
    a.description AS description,
    COALESCE(a.detail_url, '') AS source_url,
    COALESCE(a.board_fid, '') AS board_fid,
    COALESCE(NULLIF(a.section, ''), a.category, '') AS board_name,
    COALESCE(NULLIF(a.forum_id, ''), a.website, '') AS forum_id,
    ARRAY(
      SELECT btrim(x)
      FROM unnest(string_to_array(COALESCE(a.preview_images, ''), ',')) AS x
      WHERE btrim(x) <> ''
    ) AS preview_images,
    ARRAY(
      SELECT l2.link
      FROM article_links l2
      WHERE l2.forum_id = al.forum_id AND l2.tid = al.tid
        AND l2.row_index = al.row_index
        AND COALESCE(l2.link, '') <> ''
      ORDER BY l2.is_primary DESC, l2.ordinal ASC, l2.id ASC
    ) AS ed2k_links,
    COALESCE(a.extract_password, '') AS extract_password,
    a.publish_date AS published_at,
    COALESCE(a.create_time, al.created_at) AS created_at,
    al.is_primary AS is_primary,
    a.update_time AS update_time,
    al.id AS link_id
  FROM article_links al
  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid
  WHERE a.rejected = false
    AND COALESCE(al.link, '') <> ''
)"#;

const META_LATERAL_BASE: &str = r#"
  SELECT a.tid AS tid, a.title, a.description, COALESCE(a.detail_url, '') AS source_url,
         COALESCE(a.board_fid, '') AS board_fid,
         COALESCE(NULLIF(a.section, ''), a.category, '') AS board_name,
         COALESCE(NULLIF(a.forum_id, ''), a.website, '') AS forum_id,
         al.row_index AS row_index,
         a.publish_date AS published_at,
         ARRAY(
           SELECT btrim(x)
           FROM unnest(string_to_array(COALESCE(a.preview_images, ''), ',')) AS x
           WHERE btrim(x) <> ''
         ) AS preview_images,
         ARRAY(
           SELECT l2.link
           FROM article_links l2
           WHERE l2.forum_id = a.forum_id AND l2.tid = a.tid
             AND l2.row_index = al.row_index
             AND COALESCE(l2.link, '') <> ''
           ORDER BY l2.is_primary DESC, l2.ordinal ASC, l2.id ASC
         ) AS ed2k_links,
         ARRAY(
           SELECT l2.link
           FROM article_links l2
           WHERE l2.forum_id = a.forum_id AND l2.tid = a.tid
             AND COALESCE(l2.link, '') <> ''
           ORDER BY l2.is_primary DESC, l2.row_index ASC, l2.ordinal ASC, l2.id ASC
         ) AS post_ed2k_links,
         ARRAY(
           SELECT COALESCE(NULLIF(r2.resource_name, ''), l2.filename, '')
           FROM article_resources r2
           LEFT JOIN LATERAL (
             SELECT l2.filename
             FROM article_links l2
             WHERE l2.forum_id = r2.forum_id AND l2.tid = r2.tid
               AND l2.row_index = r2.row_index
               AND COALESCE(l2.link, '') <> ''
             ORDER BY l2.is_primary DESC, l2.ordinal ASC, l2.id ASC
             LIMIT 1
           ) l2 ON true
           WHERE r2.forum_id = a.forum_id AND r2.tid = a.tid
           ORDER BY r2.row_index ASC
           LIMIT 3
         ) AS post_resource_names,
         (
           SELECT count(*)::int
           FROM article_resources r2
           WHERE r2.forum_id = a.forum_id AND r2.tid = a.tid
         ) AS post_resource_count,
         COALESCE(a.extract_password, '') AS extract_password
  FROM article_links al
  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid
  WHERE al.hash = r.hash AND a.rejected = false AND COALESCE(al.link, '') <> ''
  ORDER BY al.is_primary DESC, a.update_time DESC NULLS LAST, al.id DESC
  LIMIT 1
"#;

pub fn list_meta_join() -> String {
    format!("LEFT JOIN LATERAL (\n{META_LATERAL_BASE}\n) rs ON true")
}

pub const FILTER_META_JOIN: &str = r#"
LEFT JOIN LATERAL (
  SELECT a.title,
         COALESCE(a.board_fid, '') AS board_fid,
         COALESCE(NULLIF(a.section, ''), a.category, '') AS board_name,
         (
           SELECT count(*)::int FROM article_links l2
           WHERE l2.forum_id = al.forum_id AND l2.tid = al.tid AND l2.row_index = al.row_index
         ) AS links_count
  FROM article_links al
  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid
  WHERE al.hash = r.hash AND a.rejected = false AND COALESCE(al.link, '') <> ''
  ORDER BY al.is_primary DESC, a.update_time DESC NULLS LAST, al.id DESC
  LIMIT 1
) rs ON true
"#;

pub const FILTERED_CORE_COLS: &str = r#"
    r.hash,
    r.filename,
    r.title,
    r.size,
    r.ed2k_link,
    r.extension,
    r.created_at,
    r.updated_at,
    r.published_at
"#;

pub const RESOURCE_SELECT: &str = r#"
  r.hash,
  r.filename,
  r.size::text,
  r.ed2k_link,
  r.extension,
  r.created_at,
  r.updated_at,
  rs.tid,
  rs.title,
  rs.description,
  rs.source_url,
  rs.board_fid,
  rs.board_name,
  rs.forum_id,
  rs.row_index,
  rs.published_at,
  rs.preview_images,
  rs.ed2k_links,
  rs.post_ed2k_links,
  rs.post_resource_names,
  rs.post_resource_count,
  rs.extract_password
"#;

pub fn public_resource_filter(alias: &str) -> String {
    format!(
        "AND (\n    lower(COALESCE({alias}, '')) LIKE 'ed2k://%'\n    OR lower(COALESCE({alias}, '')) LIKE 'magnet:%'\n    OR lower(COALESCE({alias}, '')) LIKE '%115cdn.com/s/%'\n    OR lower(COALESCE({alias}, '')) LIKE '%115.com/s/%'\n    OR lower(COALESCE({alias}, '')) LIKE 'unavailable:%'\n  )"
    )
}

pub fn list_enrich_sql(from_filtered: &str, post_grouped: bool) -> String {
    let extra = if post_grouped {
        ", TRUE AS _post_grouped"
    } else {
        ""
    };
    format!(
        "SELECT {RESOURCE_SELECT}{extra}\nFROM {from_filtered} r\n{}",
        list_meta_join()
    )
}

#[allow(dead_code)]
pub fn time_filter_sql(key: &str) -> &'static str {
    match key {
        "gt-1day" => "AND r.created_at > now() - interval '1 day'",
        "gt-7day" => "AND r.created_at > now() - interval '1 week'",
        "gt-31day" => "AND r.created_at > now() - interval '1 month'",
        "gt-365day" => "AND r.created_at > now() - interval '1 year'",
        _ => "",
    }
}

pub fn ed2k_time_filter_sql(key: &str) -> &'static str {
    match key {
        "gt-1day" => "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 day'",
        "gt-7day" => "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 week'",
        "gt-31day" => {
            "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 month'"
        }
        "gt-365day" => {
            "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 year'"
        }
        _ => "",
    }
}

pub fn ai_fast_search_sql(kw_count: usize, order: &str, lim_n: usize, off_n: usize) -> String {
    let conds: Vec<String> = (1..=kw_count.max(1))
        .map(|i| format!("al.filename ILIKE ${i} ESCAPE '\\'"))
        .collect();
    format!(
        "WITH bh AS MATERIALIZED (\n  SELECT al.hash FROM article_links al WHERE {conds} LIMIT 2000\n),\nmatched AS MATERIALIZED (\n  SELECT DISTINCT ON (al.hash)\n         al.hash AS hash,\n         al.filename AS filename,\n         COALESCE(al.size_bytes, a.size_bytes, 0) AS size,\n         al.link AS ed2k_link,\n         COALESCE(al.extension, '') AS extension,\n         a.create_time AS created_at,\n         COALESCE(a.update_time, al.updated_at) AS updated_at,\n         COALESCE(a.title, '') AS title,\n         a.publish_date AS published_at\n  FROM bh\n  JOIN article_links al ON al.hash = bh.hash\n  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid AND a.rejected = false\n  WHERE COALESCE(al.link, '') <> ''\n  ORDER BY al.hash, a.create_time DESC, COALESCE(a.update_time, al.updated_at) DESC NULLS LAST\n),\nfiltered AS (\n  SELECT {FILTERED_CORE_COLS}, count(*) OVER ()::int AS __total\n  FROM matched r\n  ORDER BY {order}\n  LIMIT ${lim_n} OFFSET ${off_n}\n)\nSELECT {RESOURCE_SELECT}, r.__total\nFROM filtered r\n{join}\n",
        conds = conds.join(" AND "),
        join = list_meta_join()
    )
}

pub fn size_filter_sql(key: &str) -> &'static str {
    match key {
        "lt100mb" => "AND r.size < 100 * 1024 * 1024::bigint",
        "gt100mb-lt500mb" => {
            "AND r.size BETWEEN 100 * 1024 * 1024::bigint AND 500 * 1024 * 1024::bigint"
        }
        "gt500mb-lt1gb" => {
            "AND r.size BETWEEN 500 * 1024 * 1024::bigint AND 1024 * 1024 * 1024::bigint"
        }
        "gt1gb-lt5gb" => {
            "AND r.size BETWEEN 1 * 1024 * 1024 * 1024::bigint AND 5 * 1024 * 1024 * 1024::bigint"
        }
        "gt5gb" => "AND r.size > 5 * 1024 * 1024 * 1024::bigint",
        _ => "",
    }
}

pub fn sort_sql(key: &str) -> &'static str {
    match key {
        "date" => "COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC",
        "default" => "r.created_at DESC",
        "size" => "r.size DESC NULLS LAST, r.created_at DESC",
        "count" => "coalesce(rs.links_count, 1) DESC, r.created_at DESC",
        _ => "r.created_at DESC",
    }
}

pub fn bm_arm_order(key: &str) -> &'static str {
    match key {
        "size" => "r.size DESC NULLS LAST, r.created_at DESC",
        _ => "r.created_at DESC",
    }
}

const SEARCH_NAME_EXPR: &str = "(COALESCE(r.filename, '') || E'\\n' || COALESCE(rs.title, ''))";

pub fn chinese_prefer_predicate_sql() -> String {
    format!(
        r#"(
    COALESCE(rs.board_name, '') LIKE '%高清中文字幕%'
    OR COALESCE(rs.board_fid, '') = '103'
    OR COALESCE(rs.board_fid, '') LIKE '103:%'
    OR {SEARCH_NAME_EXPR} ~* '-[0-9]{{2,6}}(CX|C)([._[:space:]-]|$)'
    OR r.filename ILIKE '%-C%'
    OR COALESCE(rs.title, '') ILIKE '%-C%'
    OR (
      (
        r.filename ILIKE '%字幕%'
        OR COALESCE(rs.title, '') ILIKE '%字幕%'
        OR r.filename ILIKE '%中文%'
        OR COALESCE(rs.title, '') ILIKE '%中文%'
      )
      AND r.filename NOT ILIKE '%无字幕%'
      AND COALESCE(rs.title, '') NOT ILIKE '%无字幕%'
    )
  )"#
    )
}

pub fn crack_prefer_predicate_sql() -> String {
    format!(
        r#"(
    COALESCE(rs.board_fid, '') = '103:481'
    OR COALESCE(rs.board_name, '') ~ '无码高清|無碼高清|高清中文字幕.*无码|高清中文字幕.*無碼|无码破解|無碼破解|无码流出|無碼流出'
    OR {SEARCH_NAME_EXPR} ~* '-[0-9]{{2,6}}(CX|UC|U)([._[:space:]-]|$)'
    OR r.filename ILIKE '%-U%'
    OR r.filename ILIKE '%_U%'
    OR COALESCE(rs.title, '') ILIKE '%-U%'
    OR COALESCE(rs.title, '') ILIKE '%_U%'
    OR r.filename ILIKE '%破解%'
    OR COALESCE(rs.title, '') ILIKE '%破解%'
    OR r.filename ILIKE '%马赛克破坏%'
    OR COALESCE(rs.title, '') ILIKE '%马赛克破坏%'
    OR r.filename ILIKE '%馬賽克破壞%'
    OR COALESCE(rs.title, '') ILIKE '%馬賽克破壞%'
  )"#
    )
}

pub fn build_prefer_filter_sql(prefer_chinese: bool, prefer_crack: bool) -> String {
    let mut parts = Vec::new();
    if prefer_chinese {
        parts.push(format!("AND {}", chinese_prefer_predicate_sql()));
    }
    if prefer_crack {
        parts.push(format!("AND {}", crack_prefer_predicate_sql()));
    }
    parts.join("\n")
}

struct B {
    sql: String,
    params: Vec<PgParam>,
}

impl B {
    fn new() -> Self {
        Self {
            sql: String::new(),
            params: Vec::new(),
        }
    }
    fn bind(&mut self, p: PgParam) -> String {
        self.params.push(p);
        format!("${}", self.params.len())
    }
}

#[derive(Debug, Clone)]
pub struct BrowsePlan {
    pub list_sql: String,
    pub list_params: Vec<PgParam>,
    pub count_sql: Option<String>,
    pub count_params: Vec<PgParam>,
    pub page: i64,
    pub page_size: i64,
    pub offset: i64,
    pub beyond_cap: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BrowseQuery<'a> {
    pub p: i64,
    pub ps: i64,
    pub link_kind: Option<&'a str>,
    pub board_fid: Option<&'a str>,
    pub board: Option<&'a str>,
    pub board_parent: Option<&'a str>,
    pub keyword: Option<&'a str>,
    pub with_total_count: bool,
    pub fid_sections: Vec<String>,
}

const ED2K_FROM_ARTICLE: &str = r#"
ed2k AS (
  SELECT
    al.hash AS hash,
    al.filename AS filename,
    COALESCE(al.size_bytes, a.size_bytes, 0) AS size,
    al.link AS ed2k_link,
    COALESCE(al.extension, '') AS extension,
    a.create_time AS created_at,
    COALESCE(a.update_time, al.updated_at) AS updated_at,
    a.publish_date AS published_at,
    a.title AS title,
    al.tid AS tid,
    al.forum_id AS forum_id,
    al.row_index AS row_index,
    al.is_primary AS is_primary
  FROM picked p
  JOIN article a ON a.forum_id = p.forum_id AND a.tid = p.tid
  JOIN article_links al ON al.forum_id = p.forum_id AND al.tid = p.tid
  WHERE COALESCE(al.link, '') <> ''
)"#;

fn browse_tail(lim_ph: &str, off_ph: &str) -> String {
    format!(
        r#",
grouped AS (
  SELECT DISTINCT ON (r.forum_id, r.tid) {FILTERED_CORE_COLS}
  FROM matched r
  ORDER BY r.forum_id, r.tid, r.is_primary DESC NULLS LAST, r.created_at DESC, r.updated_at DESC NULLS LAST
),
deduped AS (
  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}
  FROM grouped r
  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST
),
filtered AS (
  SELECT {FILTERED_CORE_COLS}
  FROM deduped r
  ORDER BY r.published_at DESC NULLS LAST, r.created_at DESC
  LIMIT {lim_ph} OFFSET {off_ph}
)
{enrich}"#,
        enrich = list_enrich_sql("filtered", true)
    )
}

pub fn build_browse_plan(q: &BrowseQuery) -> BrowsePlan {
    let page = q.p.max(1);
    let page_size = q.ps.clamp(1, 500);
    let raw_offset = page.saturating_sub(1).saturating_mul(page_size);
    let offset = raw_offset.min(MAX_SEARCH_OFFSET);
    if raw_offset != offset {
        return BrowsePlan {
            list_sql: String::new(),
            list_params: Vec::new(),
            count_sql: None,
            count_params: Vec::new(),
            page,
            page_size,
            offset,
            beyond_cap: true,
        };
    }

    let kind = q.link_kind.unwrap_or("").trim();
    let link_sql = if kind == "magnet" {
        "AND lower(COALESCE(r.ed2k_link, '')) LIKE 'magnet:%'"
    } else if kind == "ed2k" {
        "AND lower(COALESCE(r.ed2k_link, '')) LIKE 'ed2k://%'"
    } else {
        ""
    };
    let kw = q.keyword.unwrap_or("").trim().to_string();
    let kw_like = if kw.chars().count() >= 2 {
        Some(format!("%{}%", crate::common::escape_ilike(&kw)))
    } else {
        None
    };
    let fid = q.board_fid.unwrap_or("").trim().to_string();
    let board_name = q.board.unwrap_or("").trim().to_string();
    let parent = q.board_parent.unwrap_or("").trim().to_string();
    let fetch_limit = if q.with_total_count {
        page_size
    } else {
        page_size + 1
    };

    let mut b = B::new();

    if !fid.is_empty() && !q.fid_sections.is_empty() {
        // 单板块用等值条件，能命中 (板块表达式, publish_date DESC) 索引按序取数；
        // 多子板合并时仍用 ANY(...)。
        let sec_cond = if q.fid_sections.len() == 1 {
            let p_sec = b.bind(PgParam::Text(q.fid_sections[0].clone()));
            format!("COALESCE(NULLIF(a.section, ''), a.category) = {p_sec}")
        } else {
            let p_sec = b.bind(PgParam::TextArray(q.fid_sections.clone()));
            format!("COALESCE(NULLIF(a.section, ''), a.category) = ANY({p_sec})")
        };
        // 与 Python 对齐：仅关键词搜索需要放大候选集，普通板块浏览按当前页少量取帖子，
        // 避免一次关联过多 article_links 导致板块列表 5～8 秒甚至超时。
        let base_picked = offset + fetch_limit * 8 + 64;
        let picked_limit = if kw_like.is_some() {
            base_picked.max(2000)
        } else {
            base_picked
        };
        let picked_kw = if let Some(ref k) = kw_like {
            let ph = b.bind(PgParam::Text(k.clone()));
            format!("AND a.title ILIKE {ph} ESCAPE '\\'")
        } else {
            String::new()
        };
        let p_lim = b.bind(PgParam::Int(picked_limit));
        b.sql.push_str(&format!(
            r#"WITH picked AS (
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE {sec_cond}
    AND a.rejected = false
    {picked_kw}
  ORDER BY a.publish_date DESC NULLS LAST, COALESCE(a.update_time, a.create_time) DESC NULLS LAST, a.tid DESC
  LIMIT {p_lim}
),
{ED2K_FROM_ARTICLE},
matched AS (
  SELECT * FROM ed2k r WHERE TRUE
  {pub_f}
  {link_sql}
"#,
            pub_f = public_resource_filter("r.ed2k_link")
        ));
        if let Some(ref k) = kw_like {
            let ph = b.bind(PgParam::Text(k.clone()));
            b.sql
                .push_str(&format!("AND r.title ILIKE {ph} ESCAPE '\\'\n"));
        }
        b.sql.push(')');
        let lim_ph = b.bind(PgParam::Int(fetch_limit));
        let off_ph = b.bind(PgParam::Int(offset));
        b.sql.push_str(&browse_tail(&lim_ph, &off_ph));

        let mut count = None;
        let mut cparams = Vec::new();
        if q.with_total_count {
            let mut cs = B::new();
            let cs_sec_cond = if q.fid_sections.len() == 1 {
                let cs_sec = cs.bind(PgParam::Text(q.fid_sections[0].clone()));
                format!("COALESCE(NULLIF(a.section, ''), a.category) = {cs_sec}")
            } else {
                let cs_sec = cs.bind(PgParam::TextArray(q.fid_sections.clone()));
                format!("COALESCE(NULLIF(a.section, ''), a.category) = ANY({cs_sec})")
            };
            cs.sql.push_str(&format!(
                "SELECT COUNT(*)::int AS total_count FROM article a WHERE {cs_sec_cond} AND a.rejected = false AND EXISTS (SELECT 1 FROM article_links al WHERE al.forum_id = a.forum_id AND al.tid = a.tid AND COALESCE(al.link, '') <> ''\n"
            ));
            cs.sql.push_str(&format!(
                "{}\n{}\n",
                public_resource_filter("al.link"),
                link_sql.replace("r.ed2k_link", "al.link")
            ));
            if let Some(ref k) = kw_like {
                let ph = cs.bind(PgParam::Text(k.clone()));
                cs.sql
                    .push_str(&format!("AND a.title ILIKE {ph} ESCAPE '\\'\n"));
            }
            cs.sql.push(')');
            cparams = cs.params;
            count = Some(cs.sql);
        }
        return BrowsePlan {
            list_sql: b.sql,
            list_params: b.params,
            count_sql: count,
            count_params: cparams,
            page,
            page_size,
            offset,
            beyond_cap: false,
        };
    }

    if !fid.is_empty() {
        let p_fid = b.bind(PgParam::Text(fid.clone()));
        let p_fid_like = b.bind(PgParam::Text(format!("{fid}:%")));
        let picked_limit = offset + fetch_limit * 8 + 64;
        let picked_kw = if let Some(ref k) = kw_like {
            let ph = b.bind(PgParam::Text(k.clone()));
            format!("AND a.title ILIKE {ph} ESCAPE '\\'")
        } else {
            String::new()
        };
        let p_lim = b.bind(PgParam::Int(picked_limit));
        b.sql.push_str(&format!(
            r#"WITH picked AS (
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE (COALESCE(a.board_fid, '') = {p_fid} OR COALESCE(a.board_fid, '') LIKE {p_fid_like})
    AND a.rejected = false
    {picked_kw}
  ORDER BY a.publish_date DESC NULLS LAST, COALESCE(a.update_time, a.create_time) DESC NULLS LAST, a.tid DESC
  LIMIT {p_lim}
),
{ED2K_FROM_ARTICLE},
matched AS (
  SELECT * FROM ed2k r WHERE TRUE
  {pub_f}
  {link_sql}
"#,
            pub_f = public_resource_filter("r.ed2k_link")
        ));
        if let Some(ref k) = kw_like {
            let ph = b.bind(PgParam::Text(k.clone()));
            b.sql
                .push_str(&format!("AND r.title ILIKE {ph} ESCAPE '\\'\n"));
        }
        b.sql.push(')');
        let lim_ph = b.bind(PgParam::Int(fetch_limit));
        let off_ph = b.bind(PgParam::Int(offset));
        b.sql.push_str(&browse_tail(&lim_ph, &off_ph));

        let mut count = None;
        let mut cparams = Vec::new();
        if q.with_total_count {
            let mut cs = B::new();
            let cf = cs.bind(PgParam::Text(fid.clone()));
            let cfl = cs.bind(PgParam::Text(format!("{fid}:%")));
            cs.sql.push_str(&format!(
                "SELECT COUNT(*)::int AS total_count FROM article a WHERE (COALESCE(a.board_fid, '') = {cf} OR COALESCE(a.board_fid, '') LIKE {cfl}) AND a.rejected = false AND EXISTS (SELECT 1 FROM article_links al WHERE al.forum_id = a.forum_id AND al.tid = a.tid AND COALESCE(al.link, '') <> ''\n"
            ));
            cs.sql.push_str(&format!(
                "{}\n{}\n",
                public_resource_filter("al.link"),
                link_sql.replace("r.ed2k_link", "al.link")
            ));
            if let Some(ref k) = kw_like {
                let ph = cs.bind(PgParam::Text(k.clone()));
                cs.sql
                    .push_str(&format!("AND a.title ILIKE {ph} ESCAPE '\\'\n"));
            }
            cs.sql.push(')');
            cparams = cs.params;
            count = Some(cs.sql);
        }
        return BrowsePlan {
            list_sql: b.sql,
            list_params: b.params,
            count_sql: count,
            count_params: cparams,
            page,
            page_size,
            offset,
            beyond_cap: false,
        };
    }

    // Branches with optional board / board_parent (or plain browse).
    let need_board = !board_name.is_empty() || !parent.is_empty();
    let mut board_sql = String::new();
    if need_board {
        if !parent.is_empty() {
            let p1 = b.bind(PgParam::Text(parent.clone()));
            let p2 = b.bind(PgParam::Text(format!("{parent} · %")));
            let p3 = b.bind(PgParam::Text(format!("{parent}-%")));
            board_sql.push_str(&format!(
                "AND (COALESCE(NULLIF(a.section, ''), a.category) = {p1} OR COALESCE(NULLIF(a.section, ''), a.category) LIKE {p2} OR COALESCE(NULLIF(a.section, ''), a.category) LIKE {p3})"
            ));
        } else {
            let ph = b.bind(PgParam::Text(board_name.replace('-', " · ")));
            board_sql.push_str(&format!(
                "AND replace(COALESCE(NULLIF(a.section, ''), a.category), '-', ' · ') = {ph}"
            ));
        }
    }

    let picked_limit = offset + fetch_limit * 8 + 64;
    let picked_kw = if let Some(ref k) = kw_like {
        let ph = b.bind(PgParam::Text(k.clone()));
        format!("AND a.title ILIKE {ph} ESCAPE '\\'")
    } else {
        String::new()
    };
    let p_lim = b.bind(PgParam::Int(picked_limit));
    b.sql.push_str(&format!(
        r#"WITH picked AS (
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE a.rejected = false
  {board_sql}
  {picked_kw}
  ORDER BY a.publish_date DESC NULLS LAST, COALESCE(a.update_time, a.create_time) DESC NULLS LAST, a.tid DESC
  LIMIT {p_lim}
),
{ED2K_FROM_ARTICLE},
matched AS (
  SELECT * FROM ed2k r WHERE TRUE
  {pub_f}
  {link_sql}
"#,
        pub_f = public_resource_filter("r.ed2k_link")
    ));
    if let Some(ref k) = kw_like {
        let ph = b.bind(PgParam::Text(k.clone()));
        b.sql
            .push_str(&format!("AND r.title ILIKE {ph} ESCAPE '\\'\n"));
    }
    b.sql.push(')');
    let lim_ph = b.bind(PgParam::Int(fetch_limit));
    let off_ph = b.bind(PgParam::Int(offset));
    b.sql.push_str(&browse_tail(&lim_ph, &off_ph));

    let mut count = None;
    let mut cparams = Vec::new();
    if q.with_total_count {
        let mut cs = B::new();
        cs.sql.push_str(
            "SELECT COUNT(*)::int AS total_count FROM article a WHERE a.rejected = false AND TRUE\n",
        );
        let mut c_board_sql = String::new();
        if !parent.is_empty() {
            let q1 = cs.bind(PgParam::Text(parent.clone()));
            let q2 = cs.bind(PgParam::Text(format!("{parent} · %")));
            let q3 = cs.bind(PgParam::Text(format!("{parent}-%")));
            c_board_sql.push_str(&format!(
                "AND (COALESCE(NULLIF(a.section, ''), a.category) = {q1} OR COALESCE(NULLIF(a.section, ''), a.category) LIKE {q2} OR COALESCE(NULLIF(a.section, ''), a.category) LIKE {q3})"
            ));
        } else if !board_name.is_empty() {
            let q1 = cs.bind(PgParam::Text(board_name.replace('-', " · ")));
            c_board_sql.push_str(&format!(
                "AND replace(COALESCE(NULLIF(a.section, ''), a.category), '-', ' · ') = {q1}"
            ));
        }
        cs.sql.push_str(&format!("{c_board_sql}\n"));
        cs.sql.push_str(
            "AND EXISTS (SELECT 1 FROM article_links al WHERE al.forum_id = a.forum_id AND al.tid = a.tid AND COALESCE(al.link, '') <> ''\n",
        );
        cs.sql.push_str(&format!(
            "{}\n{}\n",
            public_resource_filter("al.link"),
            link_sql.replace("r.ed2k_link", "al.link")
        ));
        if let Some(ref k) = kw_like {
            let ph = cs.bind(PgParam::Text(k.clone()));
            cs.sql
                .push_str(&format!("AND a.title ILIKE {ph} ESCAPE '\\'\n"));
        }
        cs.sql.push(')');
        cparams = cs.params;
        count = Some(cs.sql);
    }

    BrowsePlan {
        list_sql: b.sql,
        list_params: b.params,
        count_sql: count,
        count_params: cparams,
        page,
        page_size,
        offset,
        beyond_cap: false,
    }
}

pub fn search_count_sql(source: &str, where_sql: &str, meta_sql: &str) -> String {
    if meta_sql.trim().is_empty() {
        return format!(
            "SELECT COUNT(DISTINCT r.hash)::int AS total_count FROM {source} r WHERE {where_sql}"
        );
    }
    format!(
        "WITH cand AS MATERIALIZED (SELECT r.hash, r.filename FROM {source} r WHERE {where_sql}) SELECT COUNT(DISTINCT r.hash)::int AS total_count FROM cand r {FILTER_META_JOIN} WHERE TRUE {meta_sql}"
    )
}

#[allow(clippy::too_many_arguments)]
pub fn format_search_list_sql(
    source: &str,
    where_sql: &str,
    order: &str,
    meta_sql: &str,
    with_meta: bool,
    with_total: bool,
    lim_n: usize,
    off_n: usize,
) -> String {
    let meta_needed = with_meta && (!meta_sql.trim().is_empty() || order.contains("rs."));
    if !meta_needed {
        if with_total {
            return format!(
                "WITH matched AS MATERIALIZED (\n  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}\n  FROM {source} r\n  WHERE {where_sql}\n  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST\n),\nfiltered AS (\n  SELECT {FILTERED_CORE_COLS}\n  FROM matched r\n  ORDER BY {order}\n  LIMIT ${lim_n} OFFSET ${off_n}\n)\nSELECT {RESOURCE_SELECT}, (SELECT count(*)::int FROM matched) AS __total\nFROM filtered r\n{}",
                list_meta_join()
            );
        }
        return format!(
            "WITH deduped AS (\n  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}\n  FROM {source} r\n  WHERE {where_sql}\n  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST\n),\nfiltered AS (\n  SELECT {FILTERED_CORE_COLS}\n  FROM deduped r\n  ORDER BY {order}\n  LIMIT ${lim_n} OFFSET ${off_n}\n)\n{}",
            list_enrich_sql("filtered", false)
        );
    }
    if with_total {
        return format!(
            "WITH cand AS MATERIALIZED (\n  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}\n  FROM {source} r\n  WHERE {where_sql}\n  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST\n),\nmatched AS MATERIALIZED (\n  SELECT {FILTERED_CORE_COLS}\n  FROM cand r\n  {FILTER_META_JOIN}\n  WHERE TRUE\n  {meta_sql}\n),\nfiltered AS (\n  SELECT {FILTERED_CORE_COLS}\n  FROM matched r\n  {FILTER_META_JOIN}\n  ORDER BY {order}\n  LIMIT ${lim_n} OFFSET ${off_n}\n)\nSELECT {RESOURCE_SELECT}, (SELECT count(*)::int FROM matched) AS __total\nFROM filtered r\n{}",
            list_meta_join()
        );
    }
    format!(
        "WITH cand AS MATERIALIZED (\n  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}\n  FROM {source} r\n  WHERE {where_sql}\n  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST\n),\nfiltered AS (\n  SELECT {FILTERED_CORE_COLS}\n  FROM cand r\n  {FILTER_META_JOIN}\n  WHERE TRUE\n  {meta_sql}\n  ORDER BY {order}\n  LIMIT ${lim_n} OFFSET ${off_n}\n)\n{}",
        list_enrich_sql("filtered", false)
    )
}

#[allow(clippy::too_many_arguments)]
pub fn format_bm_search_list_sql(
    source: &str,
    where_sql: &str,
    extra_where: &str,
    order: &str,
    meta_where: &str,
    with_total: bool,
    lim_n: usize,
    off_n: usize,
) -> String {
    let public_f = public_resource_filter("r.ed2k_link");
    if !meta_where.trim().is_empty() {
        let cand = format!(
            "SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS} FROM {source} r WHERE ({where_sql})\n{public_f}\n{extra_where}\nORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST"
        );
        if with_total {
            return format!(
                "WITH cand AS MATERIALIZED (\n{cand}\n),\nmatched AS MATERIALIZED (\nSELECT {FILTERED_CORE_COLS} FROM cand r\n{FILTER_META_JOIN}\nWHERE ({meta_where})\n),\nfiltered AS (\nSELECT {FILTERED_CORE_COLS} FROM matched r\nORDER BY {order}\nLIMIT ${lim_n} OFFSET ${off_n}\n)\nSELECT {RESOURCE_SELECT}, (SELECT count(*)::int FROM matched) AS __total\nFROM filtered r\n{}",
                list_meta_join()
            );
        }
        return format!(
            "WITH cand AS MATERIALIZED (\n{cand}\n),\nmatched AS MATERIALIZED (\nSELECT {FILTERED_CORE_COLS} FROM cand r\n{FILTER_META_JOIN}\nWHERE ({meta_where})\n),\nfiltered AS (\nSELECT {FILTERED_CORE_COLS} FROM matched r\nORDER BY {order}\nLIMIT ${lim_n} OFFSET ${off_n}\n)\n{}",
            list_enrich_sql("filtered", false)
        );
    }
    let inner = format!(
        "SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS} FROM {source} r WHERE ({where_sql})\n{public_f}\n{extra_where}\nORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST"
    );
    let cte_name = if with_total { "matched" } else { "deduped" };
    if with_total {
        format!(
            "WITH matched AS MATERIALIZED (\n{inner}\n),\nfiltered AS (\nSELECT {FILTERED_CORE_COLS} FROM {cte_name} r\nORDER BY {order}\nLIMIT ${lim_n} OFFSET ${off_n}\n)\nSELECT {RESOURCE_SELECT}, (SELECT count(*)::int FROM matched) AS __total\nFROM filtered r\n{}",
            list_meta_join()
        )
    } else {
        format!(
            "WITH deduped AS (\n{inner}\n),\nfiltered AS (\nSELECT {FILTERED_CORE_COLS} FROM deduped r\nORDER BY {order}\nLIMIT ${lim_n} OFFSET ${off_n}\n)\n{}",
            list_enrich_sql("filtered", false)
        )
    }
}

pub fn bm_count_query(
    source: &str,
    where_sql: &str,
    extra_where: &str,
    meta_where: &str,
    lim_ph: &str,
) -> String {
    if !meta_where.trim().is_empty() {
        format!(
            "WITH cand AS MATERIALIZED (\n  SELECT r.hash, r.filename\n  FROM {source} r\n  WHERE ({where_sql})\n  {}\n  {extra_where}\n  LIMIT {lim_ph}\n)\nSELECT COUNT(DISTINCT r.hash)::int AS total\nFROM cand r\n{FILTER_META_JOIN}\nWHERE ({meta_where})\n",
            public_resource_filter("r.ed2k_link")
        )
    } else {
        format!(
            "SELECT COUNT(DISTINCT hash)::int AS total FROM (\n  SELECT r.hash FROM {source} r\n  WHERE ({where_sql})\n  {}\n  {extra_where}\n  LIMIT {lim_ph}\n) t\n",
            public_resource_filter("r.ed2k_link")
        )
    }
}

pub fn detail_select_sql() -> String {
    format!(
        "SELECT {RESOURCE_SELECT}\nFROM {ED2K_RESOURCES} r\n{}\nWHERE r.hash = $1\n{}\nLIMIT 1",
        list_meta_join(),
        public_resource_filter("r.ed2k_link")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_contiguous(sql: &str, expected: usize) {
        let mut nums = std::collections::BTreeSet::new();
        let b = sql.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'$' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
                let s = i + 1;
                let mut e = s;
                while e < b.len() && b[e].is_ascii_digit() {
                    e += 1;
                }
                nums.insert(sql[s..e].parse::<usize>().unwrap());
                i = e;
            } else {
                i += 1;
            }
        }
        let expect_set: std::collections::BTreeSet<usize> = (1..=expected).collect();
        assert_eq!(nums, expect_set, "sql={sql}");
        assert!(!sql.contains("%%"));
        assert!(!sql.contains(" $P") && !sql.contains("= $B"));
    }

    #[test]
    fn browse_plans_contiguous_placeholders() {
        let cases = [
            BrowseQuery {
                p: 1,
                ps: 10,
                board_fid: Some("37"),
                keyword: Some("测试词"),
                with_total_count: true,
                fid_sections: vec!["测试".into(), "测试-子".into()],
                ..Default::default()
            },
            BrowseQuery {
                p: 2,
                ps: 20,
                board_fid: Some("99999"),
                with_total_count: true,
                keyword: Some("abc"),
                ..Default::default()
            },
            BrowseQuery {
                p: 1,
                ps: 10,
                board: Some("中文字幕"),
                with_total_count: true,
                keyword: Some("abc"),
                ..Default::default()
            },
            BrowseQuery {
                p: 1,
                ps: 10,
                board_parent: Some("日本"),
                with_total_count: true,
                keyword: Some("abc"),
                ..Default::default()
            },
            BrowseQuery {
                p: 1,
                ps: 10,
                with_total_count: true,
                keyword: Some("SSIS-001"),
                ..Default::default()
            },
        ];
        for q in &cases {
            let plan = build_browse_plan(q);
            assert_contiguous(&plan.list_sql, plan.list_params.len());
            if let Some(cs) = &plan.count_sql {
                assert_contiguous(cs, plan.count_params.len());
            }
        }
        let plan = build_browse_plan(&BrowseQuery {
            board_fid: Some("37"),
            fid_sections: vec!["日本有码".into()],
            ..Default::default()
        });
        assert!(
            plan.list_sql
                .contains("COALESCE(NULLIF(a.section, ''), a.category) = $1")
        );
        assert!(
            plan.list_sql
                .contains("ORDER BY r.published_at DESC NULLS LAST, r.created_at DESC")
        );
    }

    #[test]
    fn board_browse_without_keyword_keeps_candidate_limit_small() {
        let q = BrowseQuery {
            board_fid: Some("95:716"),
            ps: 15,
            fid_sections: vec!["综合讨论区 · 情色分享".into()],
            ..Default::default()
        };
        let plan = build_browse_plan(&q);
        assert!(
            plan.list_params
                .iter()
                .any(|p| matches!(p, PgParam::Int(192)))
        );
        assert!(
            !plan
                .list_params
                .iter()
                .any(|p| matches!(p, PgParam::Int(2000)))
        );

        let kw = BrowseQuery {
            keyword: Some("测试"),
            ..q
        };
        let plan = build_browse_plan(&kw);
        assert!(
            plan.list_params
                .iter()
                .any(|p| matches!(p, PgParam::Int(2000)))
        );

        let multi = BrowseQuery {
            board_fid: Some("95"),
            fid_sections: vec!["综合讨论区".into(), "综合讨论区 · 情色分享".into()],
            ..Default::default()
        };
        let plan = build_browse_plan(&multi);
        assert!(
            plan.list_sql
                .contains("COALESCE(NULLIF(a.section, ''), a.category) = ANY($1)")
        );
    }

    #[test]
    fn ed2k_time_filter_and_date_sort_are_scoped_to_non_bm() {
        assert_eq!(
            ed2k_time_filter_sql("gt-1day"),
            "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 day'"
        );
        assert_eq!(
            ed2k_time_filter_sql("gt-7day"),
            "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 week'"
        );
        assert_eq!(
            ed2k_time_filter_sql("gt-31day"),
            "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 month'"
        );
        assert_eq!(
            ed2k_time_filter_sql("gt-365day"),
            "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 year'"
        );
        assert_eq!(ed2k_time_filter_sql("all"), "");
        assert_eq!(ed2k_time_filter_sql("bogus"), "");

        // BM 分支仍按种子发布时间（r.created_at）过滤与排序，绝不引用 published_at。
        assert_eq!(
            time_filter_sql("gt-1day"),
            "AND r.created_at > now() - interval '1 day'"
        );
        assert_eq!(bm_arm_order("date"), "r.created_at DESC");
        assert_eq!(bm_arm_order("default"), "r.created_at DESC");
        assert_eq!(
            bm_arm_order("size"),
            "r.size DESC NULLS LAST, r.created_at DESC"
        );

        assert_eq!(
            sort_sql("date"),
            "COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC"
        );
        assert_eq!(sort_sql("default"), "r.created_at DESC");

        let non_bm_list = format_search_list_sql(
            ED2K_RESOURCES,
            &format!("TRUE\n{}", ed2k_time_filter_sql("gt-1day")),
            sort_sql("date"),
            "",
            false,
            false,
            3,
            4,
        );
        assert!(non_bm_list.contains("COALESCE(r.published_at, r.created_at::date) > now()"));
        assert!(non_bm_list.contains(
            "ORDER BY COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC"
        ));

        let fast_list = format_bm_search_list_sql(
            ED2K_RESOURCES,
            "r.hash IN (SELECT al.hash FROM article_links al LIMIT 10)",
            ed2k_time_filter_sql("gt-1day"),
            sort_sql("date"),
            "",
            false,
            3,
            4,
        );
        assert!(fast_list.contains("COALESCE(r.published_at, r.created_at::date) > now()"));
        assert!(fast_list.contains(
            "ORDER BY COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC"
        ));
    }

    #[test]
    fn ai_fast_search_sql_uses_bounded_cte_and_window_total() {
        let sql = ai_fast_search_sql(1, sort_sql("date"), 2, 3);
        assert!(sql.contains("WITH bh AS MATERIALIZED"));
        assert!(sql.contains("al.filename ILIKE $1 ESCAPE '\\'"));
        assert!(sql.contains("LIMIT 2000"));
        assert!(sql.contains("JOIN article_links al ON al.hash = bh.hash"));
        assert!(sql.contains("count(*) OVER ()::int AS __total"));
        assert!(sql.contains(
            "ORDER BY COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC"
        ));
        assert!(sql.contains("LIMIT $2 OFFSET $3"));
        assert!(
            !sql.contains("UNION")
                && !sql.contains("public_resource_filter")
                && !sql.contains("lower(COALESCE")
        );
    }

    #[test]
    fn general_search_sql_formats() {
        let s = format_search_list_sql(
            ED2K_RESOURCES,
            "TRUE AND (r.title ILIKE $1)",
            "r.created_at DESC",
            "",
            false,
            false,
            5,
            6,
        );
        assert!(s.contains("LIMIT $5 OFFSET $6"));
        assert!(!s.contains("$7"));
    }
}
