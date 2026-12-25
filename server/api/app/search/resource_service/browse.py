"""资源浏览与详情：最新列表、板块/关键词筛选与单条详情。"""


from functools import lru_cache
from typing import Any

import app.core.pg as pg
from app.core.maps_paths import load_json_map
from app.search.constants import MAX_SEARCH_OFFSET, escape_ilike
from app.search.resource_schema import (
    BOARD_FEED_ARTICLES,
    ED2K_RESOURCES,
    RESOURCE_SOURCES,
)
from app.search.resource_format import (
    FILTERED_CORE_COLS,
    PUBLIC_RESOURCE_FILTER,
    RESOURCE_SELECT,
    SOURCE_META_JOIN,
    format_resource,
    format_resources,
    pack_row_unsplit,
)

from .filters import _ILIKE_ESC, _list_enrich_sql


@lru_cache(maxsize=1)
def _board_names_by_fid() -> dict[str, str]:
    """board_fid → 数据库 article 的板块名（COALESCE(section, category)）。"""
    out: dict[str, str] = {}
    try:
        raw = load_json_map("sehuatang-forum.json")
    except Exception:
        return out
    for cat in raw if isinstance(raw, list) else []:
        if not isinstance(cat, dict):
            continue
        for board in cat.get("boards") or []:
            if not isinstance(board, dict):
                continue
            fid = str(board.get("fid") or "").strip()
            name = str(board.get("name") or "").strip()
            if fid and name:
                out[fid] = name
            for t in board.get("types") or []:
                if not isinstance(t, dict):
                    continue
                key = str(t.get("key") or "").strip()
                tname = str(t.get("name") or "").strip()
                if key and tname:
                    out[key] = tname
    return out


def _board_section_names(fid: str) -> list[str]:
    """fid → 板块名列表：精确板块 + 该板块的全部子板（95 → 95 与 95:*）。"""
    mapping = _board_names_by_fid()
    names: list[str] = []
    exact = mapping.get(fid)
    if exact:
        names.append(exact)
    prefix = f"{fid}:"
    names.extend(
        n for k, n in mapping.items() if k.startswith(prefix) and n not in names
    )
    return names


def _browse_page_params(p: int, ps: int) -> tuple[int, int, int]:
    page = max(1, int(p or 1))
    # 「最新」首屏可一次拉到 500
    page_size = min(max(int(ps or 10), 1), 500)
    offset = min((page - 1) * page_size, MAX_SEARCH_OFFSET)
    return page, page_size, offset


# 浏览查询兜底超时：深翻页/大表 COUNT 超时后不再无限挂起
_BROWSE_TIMEOUT_MS = 8000


def _empty_page(page: int, page_size: int, *, offset: int) -> dict[str, Any]:
    return {
        "resources": [],
        "total_count": offset,
        "page": page,
        "page_size": page_size,
        "has_more": False,
    }


def _is_timeout(exc: Exception) -> bool:
    msg = str(exc).lower()
    return "timeout" in msg or "canceling statement" in msg


def browse_resources(
    *,
    p: int = 1,
    ps: int = 10,
    link_kind: str | None = None,
    board_fid: str | None = None,
    board: str | None = None,
    board_parent: str | None = None,
    keyword: str | None = None,
    with_total_count: bool = False,
) -> dict[str, Any]:
    """分页浏览 / 条件筛选。

    以 board_fid 精确匹配 resource_sources 的 ``fid`` 或 ``fid:%`` 前缀，
    避免全表 COUNT；用 ``ps+1`` 判断 has_more；超时按 5～10s 兜底。
    """
    page, page_size, offset = _browse_page_params(p, ps)
    if (page - 1) * page_size != offset:
        # 超过深翻页上限：直接返回空页，避免 offset 被夹住后反复返回同一页
        return _empty_page(page, page_size, offset=offset)
    kind = (link_kind or "").strip()
    link_sql = ""
    if kind == "magnet":
        link_sql = "AND lower(COALESCE(r.ed2k_link, '')) LIKE 'magnet:%%'"
    elif kind == "ed2k":
        link_sql = "AND lower(COALESCE(r.ed2k_link, '')) LIKE 'ed2k://%%'"

    kw = (keyword or "").strip()
    kw_sql = ""
    kw_params: list[Any] = []
    if len(kw) >= 2:
        pat = f"%{escape_ilike(kw)}%"
        # 色花资源按帖子标题搜索
        kw_sql = f"AND r.title ILIKE %s {_ILIKE_ESC}"
        kw_params = [pat]

    fid = (board_fid or "").strip()
    board_name = (board or "").strip()
    parent = (board_parent or "").strip()
    fetch_limit = page_size if with_total_count else page_size + 1

    # 有 board_fid：按板块名走 idx_article_board_feed 索引取最新帖子，再按发帖时间倒序分页
    if fid:
        sections = _board_section_names(fid)
        if sections:
            picked_limit = offset + fetch_limit * 8 + 64
            picked_params: list[Any] = [sections]
            if kw_sql:
                # 关键词搜索先按标题命中帖子，避免只搜索最新一批帖子
                picked_sql = f"""
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE COALESCE(NULLIF(a.section, ''), a.category) = ANY(%s)
    AND a.rejected = false
    AND a.title ILIKE %s {_ILIKE_ESC}
  ORDER BY a.publish_date DESC NULLS LAST,
           COALESCE(a.update_time, a.create_time) DESC NULLS LAST,
           a.tid DESC
  LIMIT %s
"""
                picked_params.extend([kw_params[0], max(picked_limit, 2000)])
            else:
                picked_sql = BOARD_FEED_ARTICLES
                picked_params.append(picked_limit)
            list_sql = f"""
WITH picked AS (
{picked_sql}
),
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
),
matched AS (
  SELECT *
  FROM ed2k r
  WHERE TRUE
  {PUBLIC_RESOURCE_FILTER}
  {link_sql}
  {kw_sql}
),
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
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered", post_grouped=True)}
"""
            rows = pg.query(
                list_sql,
                [*picked_params, *kw_params, fetch_limit, offset],
                statement_timeout_ms=_BROWSE_TIMEOUT_MS,
            )
            if with_total_count:
                count_sql = f"""
SELECT COUNT(*)::int AS total_count
FROM article a
WHERE COALESCE(NULLIF(a.section, ''), a.category) = ANY(%s)
  AND a.rejected = false
  AND EXISTS (
    SELECT 1 FROM article_links al
    WHERE al.forum_id = a.forum_id AND al.tid = a.tid
      AND COALESCE(al.link, '') <> ''
      {PUBLIC_RESOURCE_FILTER.replace("r.ed2k_link", "al.link")}
      {link_sql.replace("r.ed2k_link", "al.link")}
      {kw_sql.replace("r.title", "a.title")}
  )
"""
                try:
                    total = int(
                        (
                            pg.query(
                                count_sql,
                                [sections, *kw_params],
                                statement_timeout_ms=_BROWSE_TIMEOUT_MS,
                            )
                            or [{}]
                        )[0].get("total_count", 0)
                        or 0
                    )
                    has_more = offset + len(rows) < total
                except Exception as exc:
                    if not _is_timeout(exc):
                        raise
                    total = offset + len(rows)
                    has_more = True
                rows = rows[:page_size]
            else:
                has_more = len(rows) > page_size
                rows = rows[:page_size]
                total = offset + len(rows) + (1 if has_more else 0)
            return {
                "resources": format_resources(rows, prefetch_torrents=False),
                "total_count": total,
                "page": page,
                "page_size": page_size,
                "has_more": has_more,
            }

        # 未知 fid（论坛板块树未收录）：按 article.board_fid 过滤，先取帖子再走复合索引关联
        picked_limit = offset + fetch_limit * 8 + 64
        picked_params: list[Any] = [fid, f"{fid}:%"]
        picked_kw = ""
        if kw_sql:
            picked_kw = f"AND a.title ILIKE %s {_ILIKE_ESC}"
            picked_params.append(kw_params[0])
        picked_params.append(picked_limit)
        list_sql = f"""
WITH picked AS (
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE (COALESCE(a.board_fid, '') = %s OR COALESCE(a.board_fid, '') LIKE %s)
    AND a.rejected = false
    {picked_kw}
  ORDER BY a.publish_date DESC NULLS LAST,
           COALESCE(a.update_time, a.create_time) DESC NULLS LAST,
           a.tid DESC
  LIMIT %s
),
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
),
matched AS (
  SELECT *
  FROM ed2k r
  WHERE TRUE
  {PUBLIC_RESOURCE_FILTER}
  {link_sql}
  {kw_sql}
),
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
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered", post_grouped=True)}
"""
        rows = pg.query(
            list_sql,
            [*picked_params, *kw_params, fetch_limit, offset],
            statement_timeout_ms=_BROWSE_TIMEOUT_MS,
        )
        if with_total_count:
            count_sql = f"""
SELECT COUNT(*)::int AS total_count
FROM article a
WHERE (COALESCE(a.board_fid, '') = %s OR COALESCE(a.board_fid, '') LIKE %s)
  AND a.rejected = false
  AND EXISTS (
    SELECT 1 FROM article_links al
    WHERE al.forum_id = a.forum_id AND al.tid = a.tid
      AND COALESCE(al.link, '') <> ''
      {PUBLIC_RESOURCE_FILTER.replace("r.ed2k_link", "al.link")}
      {link_sql.replace("r.ed2k_link", "al.link")}
      {kw_sql.replace("r.title", "a.title")}
  )
"""
            try:
                total = int(
                    (
                        pg.query(
                            count_sql,
                            [fid, f"{fid}:%", *kw_params],
                            statement_timeout_ms=_BROWSE_TIMEOUT_MS,
                        )
                        or [{}]
                    )[0].get("total_count", 0)
                    or 0
                )
                has_more = offset + len(rows) < total
            except Exception as exc:
                if not _is_timeout(exc):
                    raise
                # 计数超时不影响本页：给下界并允许继续翻页
                total = offset + len(rows)
                has_more = True
            rows = rows[:page_size]
        else:
            has_more = len(rows) > page_size
            rows = rows[:page_size]
            total = offset + len(rows) + (1 if has_more else 0)
        return {
            "resources": format_resources(rows, prefetch_torrents=False),
            "total_count": total,
            "page": page,
            "page_size": page_size,
            "has_more": has_more,
        }

    # 无筛选条件时也走统一 WHERE，避免 COUNT 全表
    need_meta = bool(board_name or parent)
    if need_meta:
        board_filters: list[str] = []
        board_params: list[Any] = []
        if parent:
            board_filters.append(
                "AND (COALESCE(NULLIF(a.section, ''), a.category) = %s "
                "OR COALESCE(NULLIF(a.section, ''), a.category) LIKE %s "
                "OR COALESCE(NULLIF(a.section, ''), a.category) LIKE %s)"
            )
            board_params.extend([parent, f"{parent} · %", f"{parent}-%"])
        elif board_name:
            board_filters.append(
                "AND replace(COALESCE(NULLIF(a.section, ''), a.category), '-', ' · ') = %s"
            )
            board_params.append(board_name.replace("-", " · "))
        board_sql = "\n".join(board_filters)
        picked_limit = offset + fetch_limit * 8 + 64
        picked_kw = f"AND a.title ILIKE %s {_ILIKE_ESC}" if kw_sql else ""
        picked_params: list[Any] = [*board_params, *kw_params, picked_limit]
        list_sql = f"""
WITH picked AS (
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE a.rejected = false
  {board_sql}
  {picked_kw}
  ORDER BY a.publish_date DESC NULLS LAST,
           COALESCE(a.update_time, a.create_time) DESC NULLS LAST,
           a.tid DESC
  LIMIT %s
),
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
),
matched AS (
  SELECT *
  FROM ed2k r
  WHERE TRUE
  {PUBLIC_RESOURCE_FILTER}
  {link_sql}
  {kw_sql}
),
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
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered", post_grouped=True)}
"""
        rows = pg.query(
            list_sql,
            [*picked_params, *kw_params, fetch_limit, offset],
            statement_timeout_ms=_BROWSE_TIMEOUT_MS,
        )
        if with_total_count:
            count_sql = f"""
SELECT COUNT(*)::int AS total_count
FROM article a
WHERE a.rejected = false
{board_sql}
  AND EXISTS (
    SELECT 1 FROM article_links al
    WHERE al.forum_id = a.forum_id AND al.tid = a.tid
      AND COALESCE(al.link, '') <> ''
      {PUBLIC_RESOURCE_FILTER.replace("r.ed2k_link", "al.link")}
      {link_sql.replace("r.ed2k_link", "al.link")}
      {kw_sql.replace("r.title", "a.title")}
  )
"""
            try:
                total = int(
                    (
                        pg.query(
                            count_sql,
                            [*board_params, *kw_params],
                            statement_timeout_ms=_BROWSE_TIMEOUT_MS,
                        )
                        or [{}]
                    )[0].get("total_count", 0)
                    or 0
                )
                has_more = offset + len(rows) < total
            except Exception as exc:
                if not _is_timeout(exc):
                    raise
                total = offset + len(rows)
                has_more = True
            rows = rows[:page_size]
        else:
            has_more = len(rows) > page_size
            rows = rows[:page_size]
            total = offset + len(rows) + (1 if has_more else 0)
        return {
            "resources": format_resources(rows, prefetch_torrents=False),
            "total_count": total,
            "page": page,
            "page_size": page_size,
            "has_more": has_more,
        }

    picked_limit = offset + fetch_limit * 8 + 64
    picked_kw = f"AND a.title ILIKE %s {_ILIKE_ESC}" if kw_sql else ""
    picked_params: list[Any] = [*kw_params, max(picked_limit, 2000) if kw_sql else picked_limit]
    list_sql = f"""
WITH picked AS (
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE a.rejected = false
  {picked_kw}
  ORDER BY a.publish_date DESC NULLS LAST,
           COALESCE(a.update_time, a.create_time) DESC NULLS LAST,
           a.tid DESC
  LIMIT %s
),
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
),
matched AS (
  SELECT *
  FROM ed2k r
  WHERE TRUE
  {PUBLIC_RESOURCE_FILTER}
  {link_sql}
  {kw_sql}
),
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
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered", post_grouped=True)}
"""

    rows = pg.query(
        list_sql,
        [*picked_params, *kw_params, fetch_limit, offset],
        statement_timeout_ms=_BROWSE_TIMEOUT_MS,
    )
    if with_total_count:
        count_sql = f"""
SELECT COUNT(*)::int AS total_count
FROM article a
WHERE a.rejected = false
  AND EXISTS (
    SELECT 1 FROM article_links al
    WHERE al.forum_id = a.forum_id AND al.tid = a.tid
      AND COALESCE(al.link, '') <> ''
      {PUBLIC_RESOURCE_FILTER.replace("r.ed2k_link", "al.link")}
      {link_sql.replace("r.ed2k_link", "al.link")}
      {kw_sql.replace("r.title", "a.title")}
  )
"""
        try:
            total = int(
                (
                    pg.query(
                        count_sql,
                        kw_params,
                        statement_timeout_ms=_BROWSE_TIMEOUT_MS,
                    )
                    or [{}]
                )[0].get("total_count", 0)
                or 0
            )
            has_more = offset + len(rows) < total
        except Exception as exc:
            if not _is_timeout(exc):
                raise
            total = offset + len(rows)
            has_more = True
        rows = rows[:page_size]
    else:
        has_more = len(rows) > page_size
        rows = rows[:page_size]
        total = offset + len(rows) + (1 if has_more else 0)

    return {
        "resources": format_resources(rows, prefetch_torrents=False),
        "total_count": total,
        "page": page,
        "page_size": page_size,
        "has_more": has_more,
    }


def _pack_row_unsplit(row: dict[str, Any]) -> bool:
    """兼容旧调用名；实现在 resource_format，列表/详情同口径。"""
    return pack_row_unsplit(row)


def resource_by_hash(hash_: str) -> dict[str, Any] | None:
    h = (hash_ or "").strip().upper()
    if not h:
        return None
    sql = f"""
SELECT {RESOURCE_SELECT}
FROM {ED2K_RESOURCES} r
{SOURCE_META_JOIN}
WHERE r.hash = %s
{PUBLIC_RESOURCE_FILTER}
LIMIT 1
"""
    rows = pg.query(sql, [h])
    if not rows:
        return None
    row = rows[0]
    # 色花详情不拉外网 .torrent 补文件树（会卡住首屏）；文件列表前端也不再展示
    post_links = row.get("post_ed2k_links")
    if isinstance(post_links, list) and post_links:
        row = {**row, "ed2k_links": post_links}
    resources: list[dict[str, Any]] = []
    tid = row.get("tid")
    if tid:
        forum_id = str(row.get("forum_id") or "") or "sehuatang"
        resource_rows = pg.query(
            """
SELECT row_index,
       COALESCE(resource_name, '') AS resource_name,
       COALESCE(link_count, 0) AS link_count,
       COALESCE(size_bytes, label_size, 0) AS size_bytes,
       COALESCE(preview_images, '') AS preview_images
FROM article_resources
WHERE forum_id = %s AND tid = %s
ORDER BY row_index ASC
""",
            [forum_id, tid],
        )
        link_rows = pg.query(
            """
SELECT row_index,
       COALESCE(filename, '') AS filename,
       link,
       hash,
       COALESCE(preview_images, '') AS preview_images
FROM article_links
WHERE forum_id = %s AND tid = %s
  AND COALESCE(link, '') <> ''
ORDER BY row_index ASC, is_primary DESC, ordinal ASC, id ASC
""",
            [forum_id, tid],
        )
        links_by_group: dict[int, list[dict[str, Any]]] = {}
        for link_row in link_rows:
            idx = int(link_row.get("row_index") or 0)
            links_by_group.setdefault(idx, []).append(link_row)
        groups: list[tuple[int, str, int, int, str]] = []
        seen_idx: set[int] = set()
        for resource_row in resource_rows:
            idx = int(resource_row.get("row_index") or 0)
            seen_idx.add(idx)
            groups.append(
                (
                    idx,
                    str(resource_row.get("resource_name") or "").strip(),
                    int(resource_row.get("link_count") or 0),
                    int(resource_row.get("size_bytes") or 0),
                    str(resource_row.get("preview_images") or "").strip(),
                )
            )
        for idx in sorted(links_by_group):
            if idx in seen_idx:
                continue
            first_link = links_by_group[idx][0]
            groups.append(
                (
                    idx,
                    str(first_link.get("filename") or "").strip(),
                    len(links_by_group[idx]),
                    0,
                    str(first_link.get("preview_images") or "").strip(),
                )
            )
        groups.sort(key=lambda item: item[0])
        for idx, resource_name, link_count, size_bytes, raw_resource_images in groups:
            group_rows = links_by_group.get(idx) or []
            links: list[dict[str, str]] = []
            images: list[str] = []
            seen_images: set[str] = set()
            for link_row in group_rows:
                link = str(link_row.get("link") or "").strip()
                if link:
                    links.append(
                        {
                            "link": link,
                            "hash": str(link_row.get("hash") or "").strip().upper(),
                            "filename": str(link_row.get("filename") or "").strip(),
                        }
                    )
                raw_images = str(link_row.get("preview_images") or "")
                for img in raw_images.split(","):
                    img = img.strip()
                    if img and img not in seen_images:
                        seen_images.add(img)
                        images.append(img)
            resource_images = [
                img.strip()
                for img in raw_resource_images.split(",")
                if img.strip()
            ]
            if resource_images:
                images = resource_images
            filename = (
                str(group_rows[0].get("filename") or "").strip() if group_rows else ""
            )
            name = resource_name or filename
            resources.append(
                {
                    "name": name,
                    "filename": filename,
                    "link": links[0]["link"] if links else "",
                    "links": links,
                    "link_count": link_count or len(links),
                    "size_bytes": size_bytes,
                    "hash": str(group_rows[0].get("hash") or "").strip().upper()
                    if group_rows
                    else "",
                    "images": images,
                }
            )
    row = {**row, "resources": resources}
    return format_resource(row, enrich_magnets=False, keep_all_links=True)
