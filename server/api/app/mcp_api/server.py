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
首选 search_scope：movie（Bitmagnet+CloudSaver）/ maker（AVDB+Bitmagnet+色花堂）；细节按需用 sehuatang_*/bitmagnet_*/cloudsaver_*/media_*/av_*/web_search。本服务不能写入 115；写入用 115master MCP。不要编造链接/大小，ok:false 时如实转述 error。"""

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
        "【首选】RexHub 多源聚合搜索。scope='movie' 搜影视（Bitmagnet+CloudSaver），"
        "scope='maker' 搜番号/片商/女优相关资源（AVDB+Bitmagnet+色花堂）。"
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
        "按 AV 演员 id 列出参演影片。actor_id 来自 av_search(type='actor') 的 facts.results[].id。"
    ),
)
async def av_actor_works(
    actor_id: str,
    name: str = "",
    limit: int = 10,
) -> dict[str, Any]:
    """AV 演员作品（只读）。"""
    return await assistant_tools.run_av_actor_works(
        {
            "actor_id": (actor_id or "").strip(),
            "name": (name or "").strip(),
            "limit": _clamp(limit, 10, 1, 12),
        }
    )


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
