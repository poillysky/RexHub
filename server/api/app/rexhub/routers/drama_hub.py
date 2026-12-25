"""drama-hub 短剧聚合服务适配层。

服务管理里 ``source_kind=shortdrama`` 且 ``protocol=drama-hub`` 的服务行指向
独立的 drama-hub 实例：每个 JS 内容源是一个站点（``/api/sources``），并用
``tier`` 区分常规（``serious``）与私密（``private``）。

本模块负责把 drama-hub 的协议翻译成 RexHub 短剧路由的数据结构，并承接
播放代理：RexHub 只把 drama-hub 当上游，令牌、解密、m3u8 重写仍由 drama-hub
完成；清单里的分片地址会重写成 RexHub 自己的代理地址，避免客户端直连内网服务。
"""


from __future__ import annotations

import asyncio
import json
import re
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass

from fastapi import HTTPException, Request
from fastapi.responses import StreamingResponse

from app.rexhub import network_store, services_store

PROTOCOL = "drama-hub"
SOURCE_KIND = "shortdrama"
TIMEOUT = 25
SOURCES_TTL = 30
HOME_TTL = 60
PLAY_TTL = 240
CACHE_MAX = 512
PLAYLIST_MAX = 4 * 1024 * 1024
UPSTREAM_STREAM_HEADERS = (
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "cache-control",
)
_EPISODE_TOTAL_RE = re.compile(r"(?:全|共|更新至|更新)\s*(\d+)\s*集")
_URI_ATTR_RE = re.compile(r'(URI=")([^"]+)(")')


def _is_hls_target(target: str) -> bool:
    path = urllib.parse.urlparse(target or "").path.lower()
    return path.endswith((".m3u8", ".m3u"))

# 首页片源卡片置顶顺序（未列出的源按 drama-hub 返回顺序排在后面）
SITE_PIN_ORDER = ("hongguo", "huangguoai")

_cache: dict[str, tuple[float, object]] = {}
_cache_lock = threading.Lock()


@dataclass(frozen=True)
class HubSite:
    service_id: str
    base: str
    source: dict

    @property
    def site(self) -> str:
        return str(self.source.get("id") or "")

    @property
    def name(self) -> str:
        return str(self.source.get("name") or self.site)

    @property
    def tier(self) -> str:
        return str(self.source.get("tier") or "serious")


def is_hub(row: dict) -> bool:
    return str(row.get("protocol") or "").strip().lower() == PROTOCOL


def _base_of(row: dict) -> str:
    return str(row.get("api_base") or row.get("url") or "").strip().rstrip("/")


def _open(url: str, timeout: float, headers: dict | None = None, method: str = "GET"):
    request = urllib.request.Request(url, headers=headers or {}, method=method)
    host = urllib.parse.urlparse(url).hostname or ""
    if network_store.is_local_host(host):
        return network_store.open_direct(request, timeout)
    return network_store.open_url(request, timeout, "shortdrama")


def clear_cache() -> None:
    """短剧服务配置变更后清空源列表/首页缓存。"""
    with _cache_lock:
        _cache.clear()


def _cached(key: str, ttl: float, loader):
    now = time.time()
    with _cache_lock:
        hit = _cache.get(key)
        if hit and now - hit[0] < ttl:
            return hit[1]
    value = loader()
    with _cache_lock:
        _cache[key] = (now, value)
        while len(_cache) > CACHE_MAX:
            _cache.pop(next(iter(_cache)))
    return value


def _error_message(error: urllib.error.HTTPError) -> str:
    try:
        body = error.read().decode("utf-8", errors="ignore")
    except Exception:  # noqa: BLE001
        body = ""
    if not body:
        return ""
    try:
        payload = json.loads(body)
    except json.JSONDecodeError:
        payload = None
    if isinstance(payload, dict):
        raw = payload.get("error")
        if isinstance(raw, dict):
            return str(raw.get("message") or raw.get("code") or "").strip()
        if isinstance(raw, str):
            return raw.strip()
    text = body.strip()
    if text and len(text) <= 120 and "<" not in text:
        return text
    return ""


def _get_json(base: str, path: str, params: dict | None = None) -> dict:
    clean = {
        key: value
        for key, value in (params or {}).items()
        if value is not None and value != ""
    }
    query = urllib.parse.urlencode(clean)
    url = base + path + (("?" + query) if query else "")
    try:
        with _open(url, TIMEOUT, headers={"Accept": "application/json"}) as response:
            return json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        message = _error_message(error)
        error.close()
        if error.code == 404:
            raise HTTPException(
                status_code=404, detail=message or "短剧源不存在"
            ) from error
        raise HTTPException(
            status_code=502, detail=message or "短剧服务返回异常"
        ) from error
    except (urllib.error.URLError, TimeoutError, OSError, json.JSONDecodeError) as error:
        raise HTTPException(status_code=503, detail="短剧服务暂不可用") from error


def hub_rows() -> list[dict]:
    return [row for row in services_store.list_sources(SOURCE_KIND) if is_hub(row)]


def _sources_of(row: dict) -> list[dict]:
    base = _base_of(row)
    if not base:
        return []

    def load() -> list[dict]:
        payload = _get_json(base, "/api/sources")
        rows = payload.get("sources") if isinstance(payload, dict) else []
        return [
            item
            for item in (rows if isinstance(rows, list) else [])
            if isinstance(item, dict) and item.get("id")
        ]

    return _cached(f"sources|{base}", SOURCES_TTL, load)


def site_cards(row: dict) -> list[dict]:
    """把一个 drama-hub 服务展开成多个站点卡片（每个源一张）。"""
    if not _base_of(row):
        return []
    sources = _sources_of(row)
    cards: list[dict] = []
    for source in sources:
        if not bool(source.get("enabled", True)):
            continue
        site = str(source.get("id") or "").strip()
        if not site:
            continue
        desc = str(source.get("description") or source.get("content") or "").strip()
        shortdrama_ui: dict[str, str] = {"subtitle": desc}
        service_id = str(row.get("id") or "").strip()
        if service_id:
            # 图标直接取 drama-hub 服务里的 web/brand/drama/<site>.png，经 RexHub 鉴权代理
            logo_path = urllib.parse.quote(f"/brand/drama/{site}.png", safe="")
            shortdrama_ui["logo"] = (
                f"/api/services/{urllib.parse.quote(service_id, safe='')}/media"
                f"?path={logo_path}"
            )
        cards.append(
            {
                "id": site,
                "name": str(source.get("name") or site),
                "enabled": True,
                "capabilities": ["catalog", "search", "series", "stream"],
                "tier": str(source.get("tier") or "serious"),
                "ui": {"shortdrama": shortdrama_ui},
            }
        )
    rank = {site: index for index, site in enumerate(SITE_PIN_ORDER)}
    cards.sort(key=lambda card: rank.get(card["id"], len(rank)))
    return cards


def _iter_sites() -> list[HubSite]:
    out: list[HubSite] = []
    for row in hub_rows():
        base = _base_of(row)
        if not base:
            continue
        try:
            sources = _sources_of(row)
        except HTTPException:
            continue
        service_id = str(row.get("id") or "")
        for source in sources:
            if not bool(source.get("enabled", True)):
                continue
            if str(source.get("id") or "").strip():
                out.append(HubSite(service_id=service_id, base=base, source=source))
    return out


def resolve_site(site: str) -> HubSite | None:
    error: HTTPException | None = None
    for row in hub_rows():
        base = _base_of(row)
        if not base:
            continue
        try:
            sources = _sources_of(row)
        except HTTPException as exc:
            error = error or exc
            continue
        service_id = str(row.get("id") or "")
        for source in sources:
            if not bool(source.get("enabled", True)):
                continue
            sid = str(source.get("id") or "")
            if f"hub:{service_id}:{sid}" == site or sid.strip() == site:
                return HubSite(service_id=service_id, base=base, source=source)
    if error is not None:
        raise error
    return None


def sites_by_tier(tier: str) -> list[HubSite]:
    return [ctx for ctx in _iter_sites() if ctx.tier == tier]


def _media_url(ctx: HubSite, value: object) -> str:
    text = str(value or "").strip()
    if not text:
        return ""
    path = ""
    if text.startswith(ctx.base):
        path = text[len(ctx.base):]
    elif text.startswith("/") and not text.startswith("//"):
        path = text
    if path.startswith("/"):
        return (
            f"/api/services/{urllib.parse.quote(ctx.service_id, safe='')}/media"
            f"?path={urllib.parse.quote(path, safe='')}"
        )
    return text


def _safe_int(value: object, default: int = 0) -> int:
    try:
        return int(value)  # type: ignore[arg-type]
    except (TypeError, ValueError):
        return default


def _episode_count(remarks: str) -> int:
    match = _EPISODE_TOTAL_RE.search(remarks or "")
    return int(match.group(1)) if match else 0


def _card(ctx: HubSite, item: dict) -> dict:
    remarks = str(item.get("remarks") or "")
    return {
        "site": ctx.site,
        "siteName": ctx.name,
        "id": str(item.get("id") or ""),
        "title": str(item.get("name") or item.get("title") or ""),
        "cover": _media_url(ctx, item.get("pic") or item.get("cover")),
        "description": remarks,
        "season": 1,
        "episodeCount": _safe_int(item.get("episodeCount")) or _episode_count(remarks),
    }


def _page(ctx: HubSite, payload: dict, page: int, limit: int = 0) -> dict:
    raw_items = payload.get("items") if isinstance(payload.get("items"), list) else []
    items = [
        _card(ctx, item)
        for item in raw_items
        if isinstance(item, dict) and item.get("id")
    ]
    if limit > 0:
        items = items[:limit]
    has_more = bool(payload.get("hasMore"))
    return {
        "site": ctx.site,
        "siteName": ctx.name,
        "items": items,
        "hasMore": has_more,
        "nextPage": page + 1 if has_more else None,
    }


def _home(ctx: HubSite) -> dict:
    def load() -> dict:
        payload = _get_json(ctx.base, "/api/home", {"source": ctx.site})
        rows = payload.get("sources") if isinstance(payload, dict) else []
        home = rows[0].get("home") if rows and isinstance(rows[0], dict) else {}
        return home if isinstance(home, dict) else {}

    return _cached(f"home|{ctx.base}|{ctx.site}", HOME_TTL, load)


def _classes(home: dict) -> list[dict]:
    rows = home.get("class") if isinstance(home.get("class"), list) else []
    out: list[dict] = []
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            continue
        raw_id = row.get("type_id")
        if raw_id is None:
            raw_id = row.get("id")
        tid = str(raw_id if raw_id is not None else "").strip()
        title = str(row.get("type_name") or row.get("name") or "").strip()
        if not tid or not title or tid in seen:
            continue
        seen.add(tid)
        out.append({"id": tid, "title": title})
    return out


def _rankings(home: dict) -> list[dict]:
    rows = home.get("rankings") if isinstance(home.get("rankings"), list) else []
    out: list[dict] = []
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            continue
        raw_id = row.get("id")
        if raw_id is None:
            raw_id = row.get("tid")
        rid = str(raw_id if raw_id is not None else "").strip()
        title = str(row.get("name") or row.get("title") or "").strip()
        if not rid or not title or rid in seen:
            continue
        seen.add(rid)
        out.append({"id": rid, "title": title})
    return out


def _filters(home: dict) -> list[dict]:
    raw = home.get("filters")
    groups: list[tuple[str, str, object, object]] = []
    if isinstance(raw, list):
        for group in raw:
            if not isinstance(group, dict):
                continue
            key = str(group.get("key") or group.get("name") or "").strip()
            if not key:
                continue
            title = str(group.get("name") or group.get("label") or key).strip()
            groups.append((key, title, group.get("options"), group.get("types")))
    elif isinstance(raw, dict):
        for key, options in raw.items():
            groups.append((str(key), str(key), options, None))

    out: list[dict] = []
    for key, title, options, types in groups:
        items: list[dict] = []
        seen: set[str] = set()
        for option in options if isinstance(options, list) else []:
            if not isinstance(option, dict):
                continue
            raw_value = option.get("value")
            if raw_value is None:
                raw_value = option.get("id")
            value = str(raw_value if raw_value is not None else "").strip()
            name = str(option.get("name") or option.get("label") or value).strip()
            if not value or value in seen:
                continue
            seen.add(value)
            items.append({"id": value, "title": name or value})
        if not items:
            continue
        row = {"key": key, "title": title, "items": items}
        scope = (
            [str(item) for item in types if str(item)]
            if isinstance(types, list)
            else []
        )
        if scope:
            row["types"] = scope
        out.append(row)
    return out


def lists(ctx: HubSite) -> dict:
    home = _home(ctx)
    classes = _classes(home)
    rankings = _rankings(home)
    filters = _filters(home)
    rank_rows = rankings or classes
    groups: list[dict] = []
    if rank_rows:
        groups.append(
            {
                "id": "shelf",
                "title": "榜单" if rankings else "分类",
                "ranks": [
                    {"id": row["id"], "title": row["title"], "filters": []}
                    for row in rank_rows
                ],
            }
        )
    return {
        "groups": groups,
        "classes": classes,
        "rankings": rankings,
        "filters": filters,
    }


def dimensions(ctx: HubSite) -> list[dict]:
    home = _home(ctx)
    return [
        {"key": row["key"], "title": row["title"], "items": row["items"]}
        for row in _filters(home)
    ]


def parse_filters(query_params) -> dict[str, str]:
    """drama-hub 筛选协议：``f_<key>[@<slot>]=<value>``，同 key 保留最后一个。"""
    result: dict[str, str] = {}
    for name, value in query_params.items():
        if not name.startswith("f_"):
            continue
        text = str(value or "").strip()
        if not text:
            continue
        key = name[2:].split("@")[0]
        if key:
            result[key] = text
    return result


def filter_from_legacy(ctx: HubSite, value: str) -> dict[str, str]:
    """兼容旧客户端的单个 ``filter`` 参数：按候选项反查所属维度。"""
    text = str(value or "").strip()
    if not text:
        return {}
    for group in _filters(_home(ctx)):
        if any(option["id"] == text for option in group["items"]):
            return {group["key"]: text}
    return {}


def category(
    ctx: HubSite,
    tid: str,
    page: int,
    filters: dict[str, str] | None = None,
    limit: int = 0,
) -> dict:
    params: dict[str, object] = {"source": ctx.site, "tid": tid or "", "page": page}
    for key, value in (filters or {}).items():
        params[f"f_{key}"] = value
    payload = _get_json(ctx.base, "/api/category", params)
    return _page(ctx, payload, page, limit)


def search(ctx: HubSite, keyword: str, page: int, limit: int = 0) -> dict:
    payload = _get_json(
        ctx.base, "/api/search", {"source": ctx.site, "wd": keyword, "page": page}
    )
    return _page(ctx, payload, page, limit)


def detail(ctx: HubSite, series_id: str) -> dict:
    payload = _get_json(ctx.base, "/api/detail", {"source": ctx.site, "id": series_id})
    if not isinstance(payload, dict) or not (payload.get("id") or payload.get("name")):
        raise HTTPException(status_code=502, detail="短剧详情返回异常")
    raw_episodes = payload.get("episodes")
    if not isinstance(raw_episodes, list):
        routes = payload.get("routes")
        first = (
            routes[0].get("episodes")
            if isinstance(routes, list) and routes and isinstance(routes[0], dict)
            else []
        )
        raw_episodes = first if isinstance(first, list) else []
    episodes = []
    for index, item in enumerate(raw_episodes):
        if not isinstance(item, dict) or not item.get("id"):
            continue
        episodes.append(
            {
                "id": str(item.get("id")),
                "title": str(
                    item.get("name") or item.get("title") or f"第{index + 1}集"
                ),
                "episode": index + 1,
                "duration": 0,
                "disabled": False,
            }
        )
    card = _card(
        ctx,
        {
            "id": payload.get("id") or series_id,
            "name": payload.get("name") or payload.get("title") or "",
            "pic": payload.get("pic") or payload.get("cover") or "",
            "remarks": payload.get("remarks") or "",
        },
    )
    card["episodeCount"] = card["episodeCount"] or len(episodes)
    return {
        "site": card["site"],
        "siteName": card["siteName"],
        "id": card["id"],
        "title": card["title"],
        "cover": card["cover"],
        "description": str(payload.get("desc") or payload.get("description") or ""),
        "season": 1,
        "episodeCount": card["episodeCount"],
        "albumId": "",
        "complete": True,
        "episodes": episodes,
        "seasons": [card],
    }


def resolve_play(ctx: HubSite, episode_id: str) -> dict:
    key = f"play|{ctx.base}|{ctx.site}|{episode_id}"

    def load() -> dict:
        payload = _get_json(
            ctx.base, "/api/play", {"source": ctx.site, "id": episode_id}
        )
        url = str(payload.get("url") or "") if isinstance(payload, dict) else ""
        if not url:
            raise HTTPException(status_code=502, detail="源没有返回可播放地址")
        if url.startswith("/"):
            url = ctx.base + url
        direct = str(payload.get("directUrl") or "")
        path = urllib.parse.urlparse(direct or url).path.lower()
        kind = "hls" if path.endswith((".m3u8", ".m3u")) else "mp4"
        return {
            "url": url,
            "directUrl": direct,
            "kind": kind,
            "quality": str(payload.get("quality") or ""),
            "degraded": bool(payload.get("degraded")),
        }

    return _cached(key, PLAY_TTL, load)


def hls_with_vod_type(first: bytes, content_length: str | None) -> bytes | None:
    """给缺 ``#EXT-X-PLAYLIST-TYPE`` 的静态 HLS 清单补上 ``VOD``（同短剧通用归一化）。"""
    try:
        expected = int(content_length) if content_length else -1
    except ValueError:
        expected = -1
    if expected > len(first):
        return None
    text = first.decode("utf-8", "ignore")
    if "#EXTM3U" not in text or "#EXT-X-ENDLIST" not in text:
        return None
    if "#EXT-X-PLAYLIST-TYPE" in text:
        return None
    lines = text.splitlines(keepends=True)
    insert_at = None
    for index, line in enumerate(lines):
        stripped = line.strip()
        if not stripped:
            continue
        if stripped.startswith("#EXTINF") or not stripped.startswith("#"):
            insert_at = index
            break
    if insert_at is None:
        return None
    lines.insert(insert_at, "#EXT-X-PLAYLIST-TYPE:VOD\n")
    return "".join(lines).encode("utf-8")


def _validate_sub(ctx: HubSite, sub: str) -> str:
    target = str(sub or "").strip()
    parsed = urllib.parse.urlparse(target)
    base = urllib.parse.urlparse(ctx.base)
    prefix = (base.path.rstrip("/") or "") + "/api/"
    if (
        parsed.scheme not in {"http", "https"}
        or parsed.netloc != base.netloc
        or not parsed.path.startswith(prefix)
    ):
        raise HTTPException(status_code=400, detail="非法播放地址")
    return target


def _sub_url(ctx: HubSite, episode_id: str, target: str, token_query: str) -> str:
    if not target.startswith(ctx.base + "/api/"):
        return target
    params = {"sub": target}
    if token_query:
        params["token"] = token_query
    return (
        f"/api/shortdrama/{urllib.parse.quote(ctx.site, safe='')}"
        f"/episodes/{urllib.parse.quote(episode_id, safe='')}/stream"
        f"?{urllib.parse.urlencode(params)}"
    )


def _rewrite_playlist(text: str, base_url: str, wrap) -> str:
    def resolve(raw: str) -> str:
        try:
            return urllib.parse.urljoin(base_url, raw)
        except ValueError:
            return ""

    def attr(match: re.Match[str]) -> str:
        target = resolve(match.group(2))
        return match.group(1) + (wrap(target) if target else match.group(2)) + match.group(3)

    def line(match: re.Match[str]) -> str:
        uri = match.group(1).strip()
        if not uri:
            return match.group(0)
        target = resolve(uri)
        return wrap(target) if target else match.group(0)

    text = _URI_ATTR_RE.sub(attr, text)
    return re.sub(r"^(?!#)(.+)$", line, text, flags=re.M)


def _read_playlist(upstream, first: bytes) -> tuple[bytes, bool]:
    buffer = bytearray(first)
    while len(buffer) < PLAYLIST_MAX:
        chunk = upstream.read(64 * 1024)
        if not chunk:
            return bytes(buffer), True
        buffer.extend(chunk)
    return bytes(buffer), False


async def stream_response(
    ctx: HubSite,
    episode_id: str,
    request: Request,
    token_query: str = "",
    sub: str = "",
):
    if sub:
        target = _validate_sub(ctx, sub)
    else:
        info = await asyncio.to_thread(resolve_play, ctx, episode_id)
        target = info["url"]

    headers = {"Accept": "*/*"}
    range_header = request.headers.get("range")
    if range_header and not _is_hls_target(target):
        headers["Range"] = range_header

    try:
        upstream = await asyncio.to_thread(_open, target, 30, headers)
    except urllib.error.HTTPError as error:
        message = _error_message(error)
        error.close()
        raise HTTPException(status_code=502, detail=message or "播放源请求失败") from error
    except (urllib.error.URLError, TimeoutError, OSError) as error:
        raise HTTPException(status_code=503, detail="播放源暂不可用") from error

    content_type = (
        str(upstream.headers.get("content-type") or "").split(";")[0].strip().lower()
    )
    first = await asyncio.to_thread(upstream.read, 64 * 1024)
    if not first:
        upstream.close()
        raise HTTPException(status_code=502, detail="播放源返回空内容")

    head = first.lstrip()[:16]
    if content_type in {"", "text/plain", "application/octet-stream"} and head.startswith(
        b"#EXTM3U"
    ):
        content_type = "application/vnd.apple.mpegurl"

    if content_type == "application/vnd.apple.mpegurl" or head.startswith(b"#EXTM3U"):
        playlist, complete = await asyncio.to_thread(_read_playlist, upstream, first)
        upstream.close()
        if not complete:
            raise HTTPException(status_code=502, detail="播放清单过大")
        text = playlist.decode("utf-8", "ignore")
        rewritten = _rewrite_playlist(
            text,
            target,
            lambda absolute: _sub_url(ctx, episode_id, absolute, token_query),
        )
        data = rewritten.encode("utf-8")
        normalized = hls_with_vod_type(data, str(len(data)))
        if normalized is not None:
            data = normalized
        return StreamingResponse(
            iter([data]),
            status_code=200,
            headers={
                "content-type": "application/vnd.apple.mpegurl; charset=utf-8",
                "content-length": str(len(data)),
                "cache-control": "no-store",
            },
            media_type="application/vnd.apple.mpegurl",
        )

    if content_type in {"application/json", "text/html", "text/plain", ""}:
        if head.startswith((b"{", b"[", b"<")):
            upstream.close()
            raise HTTPException(
                status_code=502, detail="播放源返回异常内容，请切换剧集重试"
            )

    response_headers = {
        key: upstream.headers.get(key)
        for key in UPSTREAM_STREAM_HEADERS
        if upstream.headers.get(key)
    }
    if (
        content_type.startswith(("video/", "audio/"))
        and "accept-ranges" not in response_headers
    ):
        response_headers["accept-ranges"] = "bytes"

    def chunks():
        try:
            yield first
            while True:
                chunk = upstream.read(64 * 1024)
                if not chunk:
                    break
                yield chunk
        finally:
            upstream.close()

    status = getattr(upstream, "status", None) or upstream.getcode() or 200
    return StreamingResponse(
        chunks(),
        status_code=status,
        headers=response_headers,
        media_type=content_type or "video/mp4",
    )
