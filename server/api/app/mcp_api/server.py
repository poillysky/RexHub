"""RexHub 原生 MCP 服务（Streamable HTTP）：只读资源检索工具。

工具只调用 RexHub 已有的检索实现（色花堂 / Bitmagnet / CloudSaver / AVDB），
不包含任何设置、用户管理或 115 写入能力。
"""

from __future__ import annotations

import asyncio
from typing import Any, Literal

from mcp.server.mcpserver import MCPServer
from mcp.server.mcpserver.exceptions import ToolError
from mcp.server.transport_security import TransportSecuritySettings

import app.search.bitmagnet_client as bitmagnet_client
import app.search.cloudsaver_client as cloudsaver_client
import app.search.resource_service as resource_service
from app.ai import assistant_tools
from app.search.scope_routes import run_scope_search

MCP_MAX_PAGE_SIZE = 20

INSTRUCTIONS = """RexHub 资源检索 MCP（只读）。工具按需加载：仅在用户明确要搜索/查找资源时加载所需工具，平时不要加载。
首选 search_scope：movie（Bitmagnet+CloudSaver+P2P Search）/ maker（AVDB+Bitmagnet+色花堂+P2P Search）；细节按需用 sehuatang_*/bitmagnet_*/cloudsaver_*/media_*/av_*/web_search。
按演员/片商/类型/年份等结构化筛选：av_search 取 ID → av_tags / av_browse / av_maker_works / av_actor_works / av_entity / av_list_detail；榜单与最新用 av_rank / av_latest；影视按类型发现用 media_discover；色花堂板块清单用 sehuatang_boards。
本服务不能写入 115；写入用 115master MCP。不要编造链接/大小，ok:false 时如实转述 error。"""

mcp = MCPServer(
    name="rexhub",
    title="RexHub 资源检索",
    description="RexHub 多源资源搜索（只读）：色花堂 / Bitmagnet / CloudSaver / AVDB",
    instructions=INSTRUCTIONS,
    version="1.0.0",
)


def _clamp(value: Any, default: int, lo: int, hi: int) -> int:
    try:
        n = int(value)
    except (TypeError, ValueError):
        n = default
    return max(lo, min(hi, n))


def _error_text(exc: Exception) -> str:
    detail = getattr(exc, "detail", None)
    return str(detail or exc or type(exc).__name__)


async def _run_sync(fn, /, *args, **kwargs):
    try:
        return await asyncio.to_thread(fn, *args, **kwargs)
    except Exception as exc:  # noqa: BLE001
        raise ToolError(_error_text(exc)) from exc


@mcp.tool(
    name="search_scope",
    description=(
        "【首选】RexHub 多源聚合搜索。scope='movie' 搜影视（Bitmagnet+CloudSaver+P2P Search），"
        "scope='maker' 搜番号/片商/女优相关资源（AVDB+Bitmagnet+色花堂+P2P Search）。"
        "返回 items（含 title/sizeLabel/source/magnet/ed2k/links/hash/detailKind/detailId）、"
        "sourceErrors、hasMore。keyword 为必填关键词；page 从 1 开始；page_size 1-20。"
    ),
)
async def search_scope(
    keyword: str,
    scope: Literal["movie", "maker"] = "movie",
    page: int = 1,
    page_size: int = 10,
    sort_type: Literal["relevance", "date", "size"] = "relevance",
    filter_time: Literal["all", "gt-1day", "gt-7day", "gt-31day", "gt-365day"] = "all",
    filter_size: Literal[
        "all",
        "lt100mb",
        "gt100mb-lt500mb",
        "gt500mb-lt1gb",
        "gt1gb-lt5gb",
        "gt5gb",
    ] = "all",
    source: str = "all",
) -> dict[str, Any]:
    """多源聚合搜索（只读）。"""
    kw = (keyword or "").strip()
    if not kw:
        raise ToolError("keyword 不能为空")
    page_no = _clamp(page, 1, 1, 500)
    ps = _clamp(page_size, 10, 1, MCP_MAX_PAGE_SIZE)
    return await _run_sync(
        run_scope_search,
        scope=scope,
        keyword=kw,
        page=page_no,
        page_size=ps,
        sort_type=sort_type,
        filter_time=filter_time,
        filter_size=filter_size,
        source=(source or "all").strip() or "all",
    )


@mcp.tool(
    name="sehuatang_search",
    description=(
        "直接检索色花堂资源库（关键词至少 2 个字符；返回 resources/total_count/has_more）。"
        "支持 sort_type=relevance|date|size，filter_time/filter_size 同 search_scope；"
        "region 可选 japan_censored/japan_uncensored/china/western。"
    ),
)
async def sehuatang_search(
    keyword: str,
    page: int = 1,
    page_size: int = 10,
    sort_type: Literal["relevance", "date", "size"] = "relevance",
    filter_time: Literal["all", "gt-1day", "gt-7day", "gt-31day", "gt-365day"] = "all",
    filter_size: Literal[
        "all",
        "lt100mb",
        "gt100mb-lt500mb",
        "gt500mb-lt1gb",
        "gt1gb-lt5gb",
        "gt5gb",
    ] = "all",
    region: str = "",
) -> dict[str, Any]:
    """色花堂资源库直查（只读）。"""
    kw = (keyword or "").strip()
    if len(kw) < 2:
        raise ToolError("关键词至少 2 个字符")
    page_no = _clamp(page, 1, 1, 500)
    ps = _clamp(page_size, 10, 1, MCP_MAX_PAGE_SIZE)
    return await _run_sync(
        resource_service.search_resources,
        keyword=kw,
        p=page_no,
        ps=ps,
        sort_type=sort_type,
        filter_time=filter_time,
        filter_size=filter_size,
        match_mode="exact",
        with_total_count=True,
        region=(region or "").strip() or None,
    )


@mcp.tool(
    name="sehuatang_detail",
    description="按色花堂资源 hash 获取详情（标题、大小、链接、预览图等）。",
)
async def sehuatang_detail(hash: str) -> dict[str, Any]:
    """色花堂资源详情（只读）。"""
    h = (hash or "").strip()
    if not h:
        raise ToolError("hash 不能为空")
    item = await _run_sync(resource_service.resource_by_hash, h)
    if not item:
        raise ToolError(f"色花堂资源不存在: {h}")
    return item


@mcp.tool(
    name="bitmagnet_search",
    description=(
        "直接检索 Bitmagnet 本地磁力库（返回 items 含 infohash/magnet/文件列表等）。"
        "适合电影/剧集种子、蓝光、infohash；page 从 1 开始。"
    ),
)
async def bitmagnet_search(
    keyword: str,
    page: int = 1,
    sort_type: Literal["default", "relevance", "date", "size"] = "default",
    filter_time: Literal["all", "gt-1day", "gt-7day", "gt-31day", "gt-365day"] = "all",
    filter_size: Literal[
        "all",
        "lt100mb",
        "gt100mb-lt500mb",
        "gt500mb-lt1gb",
        "gt1gb-lt5gb",
        "gt5gb",
    ] = "all",
) -> dict[str, Any]:
    """Bitmagnet 本地磁力库直查（只读）。"""
    kw = (keyword or "").strip()
    if not kw:
        raise ToolError("keyword 不能为空")
    page_no = _clamp(page, 1, 1, 500)
    return await _run_sync(
        bitmagnet_client.search,
        kw,
        page=page_no,
        sort_type=sort_type,
        filter_time=filter_time,
        filter_size=filter_size,
    )


@mcp.tool(
    name="bitmagnet_detail",
    description="按 infohash 获取 Bitmagnet 种子详情（文件列表、大小、磁力链接等）。",
)
async def bitmagnet_detail(hash: str) -> dict[str, Any]:
    """Bitmagnet 种子详情（只读）。"""
    h = (hash or "").strip()
    if not h:
        raise ToolError("hash 不能为空")
    return await _run_sync(bitmagnet_client.get, h)


@mcp.tool(
    name="cloudsaver_search",
    description="直接检索 CloudSaver 网盘资源搜索（返回网盘分享/磁力链接条目）。",
)
async def cloudsaver_search(keyword: str) -> dict[str, Any]:
    """CloudSaver 直查（只读）。"""
    kw = (keyword or "").strip()
    if not kw:
        raise ToolError("keyword 不能为空")
    return await _run_sync(cloudsaver_client.search, kw)


@mcp.tool(
    name="sehuatang_browse",
    description=(
        "浏览色花堂资源库（最新/按板块/按关键词/按链接类型）。仅一层分页，返回 resources。"
        "page_size 1-20；link_kind 可选 magnet/ed2k；board_fid/board/board_parent 可选板块过滤。"
    ),
)
async def sehuatang_browse(
    page: int = 1,
    page_size: int = 10,
    keyword: str = "",
    link_kind: Literal["", "magnet", "ed2k"] = "",
    board: str = "",
    board_fid: str = "",
    board_parent: str = "",
) -> dict[str, Any]:
    """色花堂资源库浏览（只读）。"""
    page_no = _clamp(page, 1, 1, 500)
    ps = _clamp(page_size, 10, 1, MCP_MAX_PAGE_SIZE)
    return await _run_sync(
        resource_service.browse_resources,
        p=page_no,
        ps=ps,
        keyword=(keyword or "").strip() or None,
        link_kind=(link_kind or "").strip() or None,
        board=(board or "").strip() or None,
        board_fid=(board_fid or "").strip() or None,
        board_parent=(board_parent or "").strip() or None,
        with_total_count=False,
    )


@mcp.tool(
    name="media_search",
    description=(
        "影视元数据搜索（TMDB/豆瓣/Bangumi/AniList，经 RexHub MoviePilot）。"
        "返回 cards 与 facts；facts 可能包含头条主演姓名与影人 ID，供 media_person_works 多跳查询。"
        "source 默认 tmdb，limit 1-12。"
    ),
)
async def media_search(
    query: str,
    source: Literal["tmdb", "douban", "bangumi", "anilist"] = "tmdb",
    limit: int = 6,
) -> dict[str, Any]:
    """影视元数据搜索（只读）。"""
    return await assistant_tools.run_media_search(
        {
            "query": (query or "").strip(),
            "source": source,
            "limit": _clamp(limit, 6, 1, 12),
        }
    )


@mcp.tool(
    name="media_detail",
    description=(
        "影视详情（简介、评分、类型、片长、主演/影人 ID、IMDb ID）。"
        "media_id 形如 tmdb:movie/123，来自 media_search 结果。"
    ),
)
async def media_detail(media_id: str) -> dict[str, Any]:
    """影视元数据详情（只读）。"""
    return await assistant_tools.run_media_detail({"media_id": (media_id or "").strip()})


@mcp.tool(
    name="media_person_works",
    description=(
        "按影人 ID 列出参演/相关影视作品。person_id 来自 media_search 的 facts.personIds "
        "或 media_detail 的 cast 里的 personId。"
    ),
)
async def media_person_works(
    person_id: str,
    name: str = "",
    limit: int = 8,
) -> dict[str, Any]:
    """影人作品（只读）。"""
    return await assistant_tools.run_media_person_works(
        {
            "person_id": (person_id or "").strip(),
            "name": (name or "").strip(),
            "limit": _clamp(limit, 8, 1, 12),
        }
    )


@mcp.tool(
    name="av_search",
    description=(
        "AV 片库搜索（JavDB/AVDB）：番号、片名、片商、演员、系列、片单、导演。"
        "type 默认 code；普通片名用 movie；查演员先 type=actor 拿 id 再调 av_actor_works。"
        "返回 facts.results（电影含 movieId/code/title）。"
    ),
)
async def av_search(
    query: str,
    type: Literal["code", "movie", "actor", "maker", "series", "director", "list"] = "code",
    limit: int = 8,
) -> dict[str, Any]:
    """AV 片库搜索（只读）。"""
    return await assistant_tools.run_av_search(
        {
            "query": (query or "").strip(),
            "type": type,
            "limit": _clamp(limit, 8, 1, 12),
        }
    )


@mcp.tool(
    name="av_movie",
    description=(
        "AV 影片详情与种子列表。movie_id 来自 av_search 的 facts.results[].movieId；"
        "返回片商/演员/标签/磁力种子等。"
    ),
)
async def av_movie(movie_id: str, limit: int = 8) -> dict[str, Any]:
    """AV 影片详情（只读）。"""
    return await assistant_tools.run_av_movie(
        {
            "movie_id": (movie_id or "").strip(),
            "limit": _clamp(limit, 8, 1, 12),
        }
    )


@mcp.tool(
    name="av_actor_works",
    description=(
        "按 AV 演员 id 列出参演影片（支持翻页）。actor_id 来自 av_search(type='actor') 的 facts.results[].id。"
        "page 从 1 开始；limit 1-12。"
    ),
)
async def av_actor_works(
    actor_id: str,
    name: str = "",
    limit: int = 10,
    page: int = 1,
) -> dict[str, Any]:
    """AV 演员作品（只读）。"""
    return await assistant_tools.run_av_actor_works(
        {
            "actor_id": (actor_id or "").strip(),
            "name": (name or "").strip(),
            "limit": _clamp(limit, 10, 1, 12),
            "page": _clamp(page, 1, 1, 500),
        }
    )


def _av_rows(items: list[Any]) -> list[dict[str, Any]]:
    return [
        {
            "movieId": str(it.get("id") or ""),
            "code": str(it.get("number") or ""),
            "title": str(it.get("title") or ""),
            "releaseDate": str(it.get("releaseDate") or ""),
            "magnets": int(it.get("magnetsCount") or 0),
            "cnsub": bool(it.get("hasCnsub")),
        }
        for it in items
        if isinstance(it, dict)
    ]


@mcp.tool(
    name="av_browse",
    description=(
        "AV 结构化浏览（JavDB/AVDB）：按演员/片商/标签/年份/月份/时长/导演/系列/片单筛选，支持翻页。"
        "actor_id/maker_id/tag_id/director_id/series_id/list_id 来自 av_search / av_tags / av_entity。"
        "category: 0 有码 / 1 无码 / 2 欧美 / 3 FC2 / 4 动漫；"
        "标签筛选时 group 传 av_tags 返回的分类 id（main/year/month/duration/subject 等），tag_id 传标签 id；"
        "main/year/month/duration 组只支持单选，普通标签组（subject/role/...）可用 tag_ids 逗号分隔多选；"
        "sort_by 仅 release；order_by asc/desc；page 从 1 开始；limit 1-20。"
    ),
)
async def av_browse(
    category: str = "0",
    actor_id: str = "",
    maker_id: str = "",
    tag_id: str = "",
    tag_ids: str = "",
    group: str = "",
    year: str = "",
    month: str = "",
    duration: str = "",
    main_filter: str = "",
    director_id: str = "",
    series_id: str = "",
    series_type: str = "",
    list_id: str = "",
    publisher_id: str = "",
    sort_by: str = "",
    order_by: str = "",
    page: int = 1,
    limit: int = 10,
) -> dict[str, Any]:
    """AV 结构化浏览（只读）。"""
    from app.makers.service import fetch_browse

    page_no = _clamp(page, 1, 1, 500)
    ps = _clamp(limit, 10, 1, 20)
    data = await _run_sync(
        fetch_browse,
        category=category,
        group=group,
        tag_id=tag_id,
        tag_ids=tag_ids,
        actor_id=actor_id,
        year=year,
        main_filter=main_filter,
        month=month,
        duration=duration,
        maker_id=maker_id,
        director_id=director_id,
        list_id=list_id,
        publisher_id=publisher_id,
        series_id=series_id,
        series_type=series_type,
        sort_by=sort_by,
        order_by=order_by,
        page=page_no,
        limit=ps,
    )
    rows = _av_rows(data.get("items") or [])
    has_more = bool(data.get("hasMore"))
    return {
        "ok": True,
        "source": "av",
        "mode": "browse",
        "page": page_no,
        "hasMore": has_more,
        "total": len(rows),
        "facts": [{"page": page_no, "hasMore": has_more, "results": rows}],
        "summary": f"AV 浏览第 {page_no} 页 {len(rows)} 部",
    }


@mcp.tool(
    name="av_tags",
    description=(
        "AV 分类/标签清单（JavDB/AVDB）。category: 0 有码 / 1 无码 / 2 欧美 / 3 FC2 / 4 动漫。"
        "返回 categories[]（id 为分类/分组 id，name 为名称）与 tags[]（id/name）。"
        "按类型筛选时把分类 id 作为 av_browse 的 group，标签 id 作为 tag_id；main/year/month/duration 组单选，普通标签组可传 tag_ids 多选。"
    ),
)
async def av_tags(category: str = "0") -> dict[str, Any]:
    """AV 标签清单（只读）。"""
    from app.makers.service import fetch_tags

    data = await _run_sync(fetch_tags, category)
    categories = data.get("categories") or []
    total = sum(len(c.get("tags") or []) for c in categories if isinstance(c, dict))
    return {
        "ok": True,
        "source": "av",
        "mode": "tags",
        "category": data.get("category"),
        "categoryLabel": data.get("categoryLabel"),
        "categories": categories,
        "facts": [{"categories": categories}],
        "summary": f"{data.get('categoryLabel') or category} 标签 {total} 个",
    }


@mcp.tool(
    name="av_maker_works",
    description=(
        "某片商的影片列表（完整片库，按发行日期倒序，支持翻页）。name 为片商名（可用 av_search(type='maker') 确认）。"
        "page 从 1 开始；limit 1-20。"
    ),
)
async def av_maker_works(name: str, page: int = 1, limit: int = 10) -> dict[str, Any]:
    """AV 片商作品（只读）。"""
    from app.makers.service import fetch_maker_movies

    maker = (name or "").strip()
    if not maker:
        raise ToolError("name 不能为空")
    page_no = _clamp(page, 1, 1, 500)
    ps = _clamp(limit, 10, 1, 20)
    data = await _run_sync(fetch_maker_movies, maker, page_no, ps)
    rows = _av_rows(data.get("items") or [])
    has_more = bool(data.get("hasMore"))
    maker_id = data.get("makerId")
    return {
        "ok": True,
        "source": "av",
        "mode": "maker",
        "query": maker,
        "makerId": maker_id,
        "page": page_no,
        "hasMore": has_more,
        "total": len(rows),
        "facts": [
            {
                "maker": maker,
                "makerId": maker_id,
                "page": page_no,
                "hasMore": has_more,
                "results": rows,
            }
        ],
        "summary": f"片商「{maker}」第 {page_no} 页 {len(rows)} 部",
    }


@mcp.tool(
    name="av_rank",
    description=(
        "AV 排行榜（AVDB rankings）。category: 0 有码 / 1 无码 / 2 欧美 / 3 FC2（4 动漫无独立榜单）；"
        "period: daily / weekly / monthly。"
    ),
)
async def av_rank(category: str = "0", period: str = "daily") -> dict[str, Any]:
    """AV 排行榜（只读）。"""
    from app.makers.service import fetch_rank

    data = await _run_sync(fetch_rank, category, period)
    rows = _av_rows(data.get("items") or [])
    return {
        "ok": True,
        "source": "av",
        "mode": "rank",
        "category": data.get("category"),
        "categoryLabel": data.get("categoryLabel"),
        "period": data.get("period"),
        "periodLabel": data.get("periodLabel"),
        "supported": bool(data.get("supported")),
        "total": len(rows),
        "facts": [{"results": rows}],
        "summary": f"{data.get('categoryLabel') or category} {data.get('periodLabel') or period} {len(rows)} 部",
    }


@mcp.tool(
    name="av_latest",
    description=(
        "AV 最新影片（AVDB movies/latest）。category: 0 有码 / 1 无码 / 2 欧美 / 3 FC2 / 4 动漫；"
        "sort_by: update 更新 / release 发行；filter_by: all / magnets 含磁链 / subtitle 含字幕；"
        "page 从 1 开始；limit 1-20。"
    ),
)
async def av_latest(
    category: str = "0",
    page: int = 1,
    limit: int = 10,
    sort_by: str = "update",
    filter_by: str = "all",
) -> dict[str, Any]:
    """AV 最新影片（只读）。"""
    from app.makers.service import fetch_latest

    page_no = _clamp(page, 1, 1, 500)
    ps = _clamp(limit, 10, 1, 20)
    data = await _run_sync(fetch_latest, category, page_no, ps, sort_by, filter_by)
    rows = _av_rows(data.get("items") or [])
    has_more = bool(data.get("hasMore"))
    return {
        "ok": True,
        "source": "av",
        "mode": "latest",
        "category": data.get("category"),
        "categoryLabel": data.get("categoryLabel"),
        "page": page_no,
        "hasMore": has_more,
        "total": len(rows),
        "facts": [{"page": page_no, "hasMore": has_more, "results": rows}],
        "summary": f"{data.get('categoryLabel') or category}最新第 {page_no} 页 {len(rows)} 部",
    }


@mcp.tool(
    name="av_entity",
    description=(
        "AV 实体详情：kind=maker 片商 / director 导演 / series 系列，id 来自 av_search 或 av_browse。"
        "返回名称、作品数等。"
    ),
)
async def av_entity(kind: Literal["maker", "director", "series"], id: str) -> dict[str, Any]:
    """AV 实体详情（只读）。"""
    from app.makers.service import fetch_entity

    eid = (id or "").strip()
    if not eid:
        raise ToolError("id 不能为空")
    data = await _run_sync(fetch_entity, kind, eid)
    return {
        "ok": True,
        "source": "av",
        "mode": kind,
        "entity": data,
        "facts": [{"entity": data}],
        "summary": f"{data.get('name') or eid}（{kind}）作品 {data.get('videosCount') or 0} 部",
    }


@mcp.tool(
    name="av_list_detail",
    description=(
        "AV 片单详情（JavDB/AVDB lists/{id}）：片单信息。id 来自 av_search(type='list')；"
        "片单内影片用 av_browse(list_id=...) 浏览。"
    ),
)
async def av_list_detail(id: str) -> dict[str, Any]:
    """AV 片单详情（只读）。"""
    from app.makers.service import fetch_list_detail

    lid = (id or "").strip()
    if not lid:
        raise ToolError("id 不能为空")
    data = await _run_sync(fetch_list_detail, lid)
    return {
        "ok": True,
        "source": "av",
        "mode": "list",
        "list": data,
        "facts": [{"list": data}],
        "summary": f"片单「{data.get('name') or lid}」",
    }


@mcp.tool(
    name="media_discover",
    description=(
        "影视/动漫按类型发现（MoviePilot discover）。source=tmdb|douban|bangumi|anilist；"
        "media_type=movie|tv（tmdb/douban）；genre 类型（tmdb 传类型 id，anilist 传英文类型如 Action）；"
        "sort 排序（tmdb 如 popularity.desc，douban U/T/S，bangumi rank，anilist POPULARITY_DESC）；"
        "year 年份（douban/bangumi/anilist 支持，tmdb 不支持）；"
        "tags 仅 douban：'类型,地区,年份'；vote_average 仅 tmdb：最低评分；page 从 1 开始。"
        "结果 mediaId 可直接传给 media_detail。"
    ),
)
async def media_discover(
    source: Literal["tmdb", "douban", "bangumi", "anilist"] = "tmdb",
    media_type: Literal["movie", "tv"] = "movie",
    genre: str = "",
    year: str = "",
    sort: str = "",
    tags: str = "",
    vote_average: float = 0,
    page: int = 1,
) -> dict[str, Any]:
    """影视/动漫按类型发现（只读）。"""
    from app.core.moviepilot_http import _fetch_list

    page_no = _clamp(page, 1, 1, 100)
    g = (genre or "").strip()
    y = (year or "").strip()
    s = (sort or "").strip()
    params: dict[str, str] = {"page": str(page_no)}
    if source == "tmdb":
        kind = "movies" if media_type == "movie" else "tvs"
        path = f"discover/tmdb_{kind}"
        params["sort_by"] = s or "popularity.desc"
        if g:
            params["with_genres"] = g
        if vote_average > 0:
            params["vote_average"] = str(vote_average)
    elif source == "douban":
        kind = "movies" if media_type == "movie" else "tvs"
        path = f"discover/douban_{kind}"
        params["count"] = "30"
        params["sort"] = s or "U"
        tg = (tags or "").strip()
        if not tg and (g or y):
            tg = f"{g},,{y}" if g and y else (g or y)
        if tg:
            params["tags"] = tg
    elif source == "bangumi":
        path = "discover/bangumi"
        params["count"] = "30"
        params["type"] = "2"
        params["sort"] = s or "rank"
        if y:
            params["year"] = y
        if g.isdigit():
            params["cat"] = g
    else:
        path = "anilist/discover"
        params["sort"] = s or "POPULARITY_DESC"
        if g:
            params["genre"] = g
        if y:
            params["season_year"] = y

    items = await _run_sync(_fetch_list, path, params)
    rows: list[dict[str, Any]] = []
    for it in items:
        if not isinstance(it, dict):
            continue
        mid = str(it.get("id") or "").strip()
        if not mid:
            continue
        kind = str(it.get("mediaType") or media_type)
        rows.append(
            {
                "mediaId": mid if ":" in mid else f"{source}:{kind}/{mid}",
                "title": str(it.get("title") or ""),
                "year": str(it.get("year") or ""),
                "rating": it.get("rating"),
                "mediaType": kind,
            }
        )
    return {
        "ok": True,
        "source": "media",
        "mode": f"discover:{source}",
        "page": page_no,
        "total": len(rows),
        "cards": [],
        "facts": [{"results": rows}],
        "summary": f"影视发现({source}) 第 {page_no} 页 {len(rows)} 条",
    }


@mcp.tool(
    name="sehuatang_boards",
    description=(
        "色花堂论坛板块清单（分区 → 板块 → 子分类）。返回的 board_fid 可直接传给 sehuatang_browse。"
    ),
)
async def sehuatang_boards() -> dict[str, Any]:
    """色花堂板块清单（只读）。"""
    from app.core.maps_paths import load_json_map

    raw = load_json_map("sehuatang-forum.json")
    categories: list[dict[str, Any]] = []
    board_total = 0
    for cat in raw if isinstance(raw, list) else []:
        if not isinstance(cat, dict):
            continue
        boards = []
        for b in cat.get("boards") or []:
            if not isinstance(b, dict):
                continue
            types = [
                {
                    "key": str(t.get("key") or ""),
                    "name": str(t.get("name") or ""),
                    "fid": str(t.get("fid") or ""),
                    "typeid": str(t.get("typeid") or ""),
                }
                for t in (b.get("types") or [])
                if isinstance(t, dict)
            ]
            boards.append(
                {
                    "name": str(b.get("name") or ""),
                    "fid": str(b.get("fid") or ""),
                    "types": types,
                }
            )
        board_total += len(boards)
        categories.append({"category": str(cat.get("category") or ""), "boards": boards})
    return {
        "ok": True,
        "source": "sehuatang",
        "mode": "boards",
        "categories": categories,
        "facts": [{"categories": categories}],
        "summary": f"色花堂板块 {board_total} 个",
    }


@mcp.tool(
    name="web_search",
    description=(
        "公开网络搜索（RexHub 已配置的 SearXNG / Serper / Brave）。"
        "查演员资料、片名确认、网上热门；若 RexHub 未启用网络搜索会返回 ok:false。"
    ),
)
async def web_search(query: str, limit: int = 5) -> dict[str, Any]:
    """公开网络搜索（只读）。"""
    return await assistant_tools.run_web_search(
        {
            "query": (query or "").strip(),
            "limit": _clamp(limit, 5, 1, 8),
        }
    )


def create_mcp_http_app():
    """返回已完成鉴权包装的 MCP Streamable HTTP ASGI app（挂载在 /api 下）。"""
    from app.mcp_api.auth import MCPAuthMiddleware

    http_app = mcp.streamable_http_app(
        streamable_http_path="/mcp",
        json_response=True,
        stateless_http=False,
        transport_security=TransportSecuritySettings(
            enable_dns_rebinding_protection=False,
        ),
    )
    return MCPAuthMiddleware(http_app)


mcp_http_app = create_mcp_http_app()
