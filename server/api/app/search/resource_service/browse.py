"""资源浏览与详情：最新列表、板块/关键词筛选与单条详情。"""


from functools import lru_cache
from typing import Any

import app.core.pg as pg
from app.core.maps_paths import load_json_map
from app.search.constants import MAX_SEARCH_OFFSET, escape_ilike
from app.search.keywords import _cjk_run_bigrams, has_cjk, search_hash_clause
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

from .cache import cjk_bigram_index_available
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
    names.extend(n for k, n in mapping.items() if k.startswith(prefix) and n not in names)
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
        grams = (
            list(dict.fromkeys(_cjk_run_bigrams(kw)))
            if has_cjk(kw) and cjk_bigram_index_available()
            else None
        )
        clause, kw_params = search_hash_clause(
            pat, grams, include_description=False
        )
        kw_sql = f"AND {clause}"

    fid = (board_fid or "").strip()
    board_name = (board or "").strip()
    parent = (board_parent or "").strip()
    fetch_limit = page_size if with_total_count else page_size + 1

    # 有 board_fid：按板块名走 idx_article_board_feed 索引取最新帖子，再按发帖时间倒序分页
    if fid:
        sections = _board_section_names(fid)
        if sections:
            picked_limit = offset + fetch_limit * 8 + 64
            list_sql = f"""
WITH picked AS (
{BOARD_FEED_ARTICLES}
),
ed2k AS (
  SELECT
    al.hash AS hash,
    al.filename AS filename,
    COALESCE(al.size_bytes, a.size_bytes, 0) AS size,
    al.link AS ed2k_link,
    COALESCE(al.extension, '') AS extension,
    a.create_time AS created_at,
    COALESCE(a.update_time, al.updated_at) AS updated_at
  FROM picked p
  JOIN article a ON a.tid = p.tid
  JOIN article_links al ON al.tid = p.tid
  WHERE COALESCE(al.link, '') <> ''
),
deduped AS (
  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}
  FROM ed2k r
  WHERE TRUE
  {PUBLIC_RESOURCE_FILTER}
  {link_sql}
  {kw_sql}
  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST
),
filtered AS (
  SELECT {FILTERED_CORE_COLS}
  FROM deduped r
  ORDER BY r.created_at DESC
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered")}
"""
            rows = pg.query(
                list_sql,
                [sections, picked_limit, *kw_params, fetch_limit, offset],
                statement_timeout_ms=_BROWSE_TIMEOUT_MS,
            )
            if with_total_count:
                count_sql = f"""
SELECT COUNT(DISTINCT r.hash)::int AS total_count
FROM (
  SELECT al.hash AS hash, al.link AS ed2k_link
  FROM article a
  JOIN article_links al ON al.tid = a.tid
  WHERE COALESCE(NULLIF(a.section, ''), a.category) = ANY(%s)
    AND a.rejected = false
    AND COALESCE(al.link, '') <> ''
) r
WHERE TRUE
{PUBLIC_RESOURCE_FILTER}
{link_sql}
{kw_sql}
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

        # 未知 fid（论坛板块树未收录）：退回 board_fid 匹配
        fid_params: list[Any] = [fid, f"{fid}:%%", *kw_params]
        list_sql = f"""
WITH deduped AS (
  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}
  FROM {RESOURCE_SOURCES} rs
  JOIN {ED2K_RESOURCES} r ON r.hash = rs.hash
  WHERE (rs.board_fid = %s OR rs.board_fid LIKE %s)
  {PUBLIC_RESOURCE_FILTER}
  {link_sql}
  {kw_sql}
  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST
),
filtered AS (
  SELECT {FILTERED_CORE_COLS}
  FROM deduped r
  ORDER BY r.created_at DESC
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered")}
"""
        rows = pg.query(
            list_sql,
            [*fid_params, fetch_limit, offset],
            statement_timeout_ms=_BROWSE_TIMEOUT_MS,
        )
        if with_total_count:
            count_sql = f"""
SELECT COUNT(DISTINCT r.hash)::int AS total_count
FROM {RESOURCE_SOURCES} rs
JOIN {ED2K_RESOURCES} r ON r.hash = rs.hash
WHERE (rs.board_fid = %s OR rs.board_fid LIKE %s)
{PUBLIC_RESOURCE_FILTER}
{link_sql}
{kw_sql}
"""
            try:
                total = int(
                    (
                        pg.query(
                            count_sql,
                            fid_params,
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
    where = ["TRUE", PUBLIC_RESOURCE_FILTER.strip()]
    params: list[Any] = []
    if link_sql:
        where.append(link_sql)
    need_meta = bool(board_name or parent)
    if parent:
        where.append(
            "AND (rs.board_name = %s OR rs.board_name LIKE %s OR rs.board_name LIKE %s)"
        )
        params.extend([parent, f"{parent} ? %", f"{parent}-%"])
    elif board_name:
        where.append(
            "AND replace(COALESCE(rs.board_name, ''), '-', ' ? ') = %s"
        )
        params.append(board_name.replace("-", " ? "))
    if kw_sql:
        where.append(kw_sql)
        params.extend(kw_params)

    where_sql = "\n".join(where)

    if need_meta:
        list_sql = f"""
WITH deduped AS (
  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}
  FROM {RESOURCE_SOURCES} rs
  JOIN {ED2K_RESOURCES} r ON r.hash = rs.hash
  WHERE {where_sql}
  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST
),
filtered AS (
  SELECT {FILTERED_CORE_COLS}
  FROM deduped r
  ORDER BY r.created_at DESC
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered")}
"""
    else:
        list_sql = f"""
WITH deduped AS (
  SELECT DISTINCT ON (r.hash) {FILTERED_CORE_COLS}
  FROM {ED2K_RESOURCES} r
  WHERE {where_sql}
  ORDER BY r.hash, r.created_at DESC, r.updated_at DESC NULLS LAST
),
filtered AS (
  SELECT {FILTERED_CORE_COLS}
  FROM deduped r
  ORDER BY r.created_at DESC
  LIMIT %s OFFSET %s
)
{_list_enrich_sql("filtered")}
"""

    rows = pg.query(
        list_sql,
        [*params, fetch_limit, offset],
        statement_timeout_ms=_BROWSE_TIMEOUT_MS,
    )
    if with_total_count:
        if need_meta:
            count_sql = f"""
SELECT COUNT(DISTINCT r.hash)::int AS total_count
FROM {RESOURCE_SOURCES} rs
JOIN {ED2K_RESOURCES} r ON r.hash = rs.hash
WHERE {where_sql}
"""
        else:
            count_sql = f"""
SELECT COUNT(DISTINCT r.hash)::int AS total_count
FROM {ED2K_RESOURCES} r
WHERE {where_sql}
"""
        try:
            total = int(
                (
                    pg.query(
                        count_sql,
                        params,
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
    return format_resource(
        row, enrich_magnets=False, keep_all_links=_pack_row_unsplit(row)
    )
