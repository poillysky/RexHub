"""色花资源库（SHTDB）查询适配层。

RexHub 的检索 / 浏览 / 前缀 / 详情查询按旧库口径编写，只认两张逻辑表：

- ``ed2k_resources``：一条链接一行（hash / filename / size / ed2k_link /
  extension / search_string / created_at / updated_at）
- ``resource_sources``：链接对应的帖子元数据（title / description / source_url /
  board_fid / board_name / forum_id / preview_images / ed2k_links / extract_password）

SHTDB 新库把帖子拆成 ``article``（帖子）/ ``article_links``（每条链接）/
``article_resources``（资源分组）/ ``article_sources``（来源与板块）。
这里用 SQL 子查询把两张逻辑表重新映射出来，外部 SQL 只需替换表名：

    FROM {ED2K_RESOURCES} r
    LEFT JOIN LATERAL (... FROM {RESOURCE_SOURCES} rs WHERE hash = r.hash ...) rs ON true

口径说明：
- 同一 hash 可能出现在多个帖子（跨帖转贴），这里按链接行原样返回，不在这层做
  DISTINCT ON / NOT EXISTS 去重：后者会让全表扫描退化成逐行子查询（实测 2s+）。
  列表结果由调用方按 hash 去重，计数用 COUNT(DISTINCT hash)。
- ``search_string`` 对齐旧库「文件名 + 帖子标题 + 正文」，供关键词 ILIKE 命中。
- ``preview_images`` / ``ed2k_links`` 保持 text[]，旧代码直接取数组与 array_length。
- 过滤 ``article.rejected = false`` 与空链接，与旧库只存有效资源一致。
"""

ED2K_RESOURCES = """(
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
)"""

# 板块浏览取帖子：按板块名命中 idx_article_board_feed（板块名, COALESCE(update_time, create_time) DESC, tid DESC），
# 先取最新帖子再关联链接，避免无索引的 board_fid 触发全表扫。
BOARD_FEED_ARTICLES = """
  SELECT a.tid, a.forum_id
  FROM article a
  WHERE COALESCE(NULLIF(a.section, ''), a.category) = ANY(%s)
    AND a.rejected = false
  ORDER BY a.publish_date DESC NULLS LAST,
           COALESCE(a.update_time, a.create_time) DESC NULLS LAST,
           a.tid DESC
  LIMIT %s
"""

RESOURCE_SOURCES = """(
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
      WHERE l2.forum_id = al.forum_id
        AND l2.tid = al.tid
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
)"""
