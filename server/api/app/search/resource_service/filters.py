"""查询过滤与排序的 SQL 片段：时间 / 容量过滤、排序与列表 enrich 模板。"""


from app.search.resource_format import (
    FILTERED_CORE_COLS,
    LIST_META_JOIN,
    RESOURCE_SELECT,
)

# Bitmagnet service.ts 的 1 week / 1 month / 1 year 对应 7/31/365 day
TIME_FILTERS = {
    "gt-1day": "AND r.created_at > now() - interval '1 day'",
    "gt-7day": "AND r.created_at > now() - interval '1 week'",
    "gt-31day": "AND r.created_at > now() - interval '1 month'",
    "gt-365day": "AND r.created_at > now() - interval '1 year'",
}

# 色花非 BM 两阶段路径使用发布时间（publish_date）筛选；BM 路径仍用上面的 TIME_FILTERS
ED2K_TIME_FILTERS = {
    "gt-1day": "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 day'",
    "gt-7day": "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 week'",
    "gt-31day": "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 month'",
    "gt-365day": (
        "AND COALESCE(r.published_at, r.created_at::date) > now() - interval '1 year'"
    ),
}

# Bitmagnet 的大小过滤是 BETWEEN（两端 inclusive）；gt5gb 用 >
SIZE_FILTERS = {
    "lt100mb": "AND r.size < 100 * 1024 * 1024::bigint",
    "gt100mb-lt500mb": (
        "AND r.size BETWEEN 100 * 1024 * 1024::bigint "
        "AND 500 * 1024 * 1024::bigint"
    ),
    "gt500mb-lt1gb": (
        "AND r.size BETWEEN 500 * 1024 * 1024::bigint "
        "AND 1024 * 1024 * 1024::bigint"
    ),
    "gt1gb-lt5gb": (
        "AND r.size BETWEEN 1 * 1024 * 1024 * 1024::bigint "
        "AND 5 * 1024 * 1024 * 1024::bigint"
    ),
    "gt5gb": "AND r.size > 5 * 1024 * 1024 * 1024::bigint",
}

SORT_SQL = {
    "default": "r.created_at DESC",
    "size": "r.size DESC NULLS LAST, r.created_at DESC",
    # links_count 由 FILTER_META 提供；enrich 后 LIST_META 才有 links
    "count": "coalesce(rs.links_count, 1) DESC, r.created_at DESC",
    "date": "COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC",
}

# 单表检索排序（search_string 覆盖文件名+标题）
_BM_ARM_ORDER = {
    "default": "r.created_at DESC",
    "date": "r.created_at DESC",
    "size": "r.size DESC NULLS LAST, r.created_at DESC",
}

_ILIKE_ESC = "ESCAPE '\\'"


def _list_enrich_sql(
    from_filtered: str = "filtered", *, post_grouped: bool = False
) -> str:
    """Bitmagnet 的 CTE 结果接 LIST_META 以补齐列表字段。"""
    extra = ", TRUE AS _post_grouped" if post_grouped else ""
    return f"""
SELECT {RESOURCE_SELECT}{extra}
FROM {from_filtered} r
{LIST_META_JOIN}
"""


def _ai_fast_search_sql(kw_count: int, order: str) -> str:
    conds = " AND ".join(
        f"al.filename ILIKE %s {_ILIKE_ESC}" for _ in range(max(1, kw_count))
    )
    return f"""
WITH bh AS MATERIALIZED (
  SELECT al.hash FROM article_links al WHERE {conds} LIMIT 2000
),
matched AS MATERIALIZED (
  SELECT DISTINCT ON (al.hash)
         al.hash AS hash,
         al.filename AS filename,
         COALESCE(al.size_bytes, a.size_bytes, 0) AS size,
         al.link AS ed2k_link,
         COALESCE(al.extension, '') AS extension,
         a.create_time AS created_at,
         COALESCE(a.update_time, al.updated_at) AS updated_at,
         COALESCE(a.title, '') AS title,
         a.publish_date AS published_at
  FROM bh
  JOIN article_links al ON al.hash = bh.hash
  JOIN article a ON a.forum_id = al.forum_id AND a.tid = al.tid AND a.rejected = false
  WHERE COALESCE(al.link, '') <> ''
  ORDER BY al.hash, a.create_time DESC, COALESCE(a.update_time, al.updated_at) DESC NULLS LAST
),
filtered AS (
  SELECT {FILTERED_CORE_COLS}, count(*) OVER ()::int AS __total
  FROM matched r
  ORDER BY {order}
  LIMIT %s OFFSET %s
)
SELECT {RESOURCE_SELECT}, r.__total
FROM filtered r
{LIST_META_JOIN}
"""
