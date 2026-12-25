"""MCP 只读检索工具实现（media / av / web_search）。"""

from __future__ import annotations

import asyncio
import re
from typing import Any, Literal
from urllib.parse import urlparse

import httpx

import app.core.settings_store as settings_store

WEB_SEARCH_KEY = "web.search"
LEGACY_WEB_SEARCH_KEY = "ai.webSearch"
DEFAULT_WEB_SEARCH_PROVIDER = "serper"
DEFAULT_SEARXNG_BASE = "http://192.168.2.38:8085"
WEB_SEARCH_PROVIDERS = frozenset({"serper", "brave", "searxng"})

CardSource = Literal["sehua", "magnet", "media", "web", "av", "stream", "cloud"]


def _strip(s: str | None) -> str:
    return str(s or "").strip()


def _api_key_hint(key: str) -> str:
    k = _strip(key)
    if not k:
        return ""
    if len(k) <= 10:
        return "****"
    return f"{k[:4]}…{k[-4:]}"


def _stored_web_search() -> dict[str, Any]:
    raw = settings_store.get_setting(WEB_SEARCH_KEY)
    if not isinstance(raw, dict) or not raw:
        raw = settings_store.get_setting(LEGACY_WEB_SEARCH_KEY)
    return raw if isinstance(raw, dict) else {}


def _merge_web_search_stored(stored: dict[str, Any]) -> dict[str, Any]:
    api_key = _strip(stored.get("apiKey") or stored.get("api_key"))
    provider = (
        _strip(stored.get("provider")) or DEFAULT_WEB_SEARCH_PROVIDER
    ).lower()
    if provider not in WEB_SEARCH_PROVIDERS:
        provider = DEFAULT_WEB_SEARCH_PROVIDER
    base_url = (
        _strip(stored.get("baseUrl") or stored.get("base_url"))
        or (DEFAULT_SEARXNG_BASE if provider == "searxng" else "")
    ).rstrip("/")
    enabled = bool(stored.get("enabled", False))
    if provider == "searxng":
        configured = bool(base_url)
    else:
        configured = bool(api_key)
    return {
        "enabled": enabled,
        "provider": provider,
        "apiKey": api_key,
        "baseUrl": base_url,
        "configured": configured,
        "fromEnvKey": False,
        "fromEnvBase": False,
    }


def resolve_web_search_config(*, include_secret: bool = False) -> dict[str, Any]:
    cfg = _merge_web_search_stored(_stored_web_search())
    if not include_secret:
        cfg.pop("apiKey", None)
    return cfg


def web_search_public(raw: dict[str, Any] | None = None) -> dict[str, Any]:
    stored = raw if isinstance(raw, dict) else _stored_web_search()
    cfg = _merge_web_search_stored(stored)
    return {
        "enabled": bool(cfg["enabled"]),
        "provider": cfg["provider"],
        "baseUrl": cfg.get("baseUrl") or "",
        "configured": bool(cfg["configured"]),
        "fromEnv": bool(cfg["fromEnvKey"] or cfg.get("fromEnvBase")),
        "apiKeyHint": _api_key_hint(str(cfg.get("apiKey") or "")),
    }


def card_id(source: str, key: str) -> str:
    return f"{source}:{key}"


def make_card(
    *,
    source: CardSource,
    title: str,
    open_payload: dict[str, Any],
    subtitle: str = "",
    meta: str = "",
    cover: str = "",
    score: float | None = None,
    key: str = "",
) -> dict[str, Any]:
    kid = key or str(open_payload.get("hash") or open_payload.get("id") or title)[:80]
    row: dict[str, Any] = {
        "id": card_id(source, kid),
        "source": source,
        "title": (title or "").strip() or kid,
        "subtitle": (subtitle or "").strip(),
        "meta": (meta or "").strip(),
        "cover": (cover or "").strip(),
        "open": open_payload,
    }
    if isinstance(score, (int, float)):
        row["score"] = round(float(score), 3)
    return row


def _limit(raw: Any, default: int = 6, hi: int = 12) -> int:
    try:
        n = int(raw)
    except (TypeError, ValueError):
        n = default
    return max(1, min(hi, n))


def _split_media_id(raw: str) -> tuple[str, str, str]:
    """``tmdb:movie/123`` → (tmdb, 123, movie)；普通数字按 tmdb 电影处理。"""
    text = str(raw or "").strip()
    source, rest = "tmdb", text
    if ":" in text:
        source, _, rest = text.partition(":")
        source = source.strip() or "tmdb"
    media_type = "movie"
    if "/" in rest:
        kind, _, ident = rest.partition("/")
        if kind in ("movie", "tv"):
            media_type, rest = kind, ident
    return source, rest, media_type


async def _media_top_cast(media_id: str) -> list[dict[str, Any]]:
    """尽量拉取作品主演（name + 影人 id），失败则空，不影响主流程。"""
    if not media_id:
        return []
    source, ident, media_type = _split_media_id(media_id)
    try:
        from app.core.moviepilot_routes import moviepilot_detail

        detail = moviepilot_detail(source, ident, media_type)["data"]
    except Exception:  # noqa: BLE001
        return []
    if not isinstance(detail, dict):
        return []
    cast = detail.get("cast") if isinstance(detail.get("cast"), list) else []
    people: list[dict[str, Any]] = []
    for person in cast:
        if not isinstance(person, dict):
            continue
        name = str(person.get("name") or "").strip()
        if not name:
            continue
        pid = str(person.get("id") or "").strip()
        people.append({"name": name, "id": f"{source}:{pid}" if pid else ""})
        if len(people) >= 5:
            break
    return people


async def run_media_search(args: dict[str, Any]) -> dict[str, Any]:
    q = str(args.get("query") or "").strip()
    if not q:
        return {"ok": False, "error": "空查询", "cards": [], "total": 0}
    source = str(args.get("source") or "tmdb").strip().lower() or "tmdb"
    if source not in {"tmdb", "douban", "bangumi", "anilist"}:
        source = "tmdb"
    limit = _limit(args.get("limit"), 6)
    try:
        from app.core.moviepilot_routes import moviepilot_media_search

        items = list(moviepilot_media_search(source, q, 1)["data"]["items"])
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "cards": [], "total": 0}
    items = items[:limit]
    cards: list[dict[str, Any]] = []
    for it in items:
        if not isinstance(it, dict):
            continue
        mid = str(it.get("id") or "").strip()
        title = str(it.get("title") or "").strip() or mid
        year = str(it.get("year") or "").strip()
        media_type = str(it.get("mediaType") or it.get("media_type") or "").strip()
        rating = it.get("rating")
        meta_parts = [year, media_type]
        if isinstance(rating, (int, float)):
            meta_parts.append(f"{float(rating):.1f}")
        cover = str(it.get("posterUrl") or it.get("poster_url") or it.get("poster") or "")
        full_id = mid if ":" in mid else f"{source}:{mid}"
        cards.append(
            make_card(
                source="media",
                title=title,
                subtitle=str(it.get("originalTitle") or it.get("overview") or "")[:40],
                meta=" · ".join(p for p in meta_parts if p),
                cover=cover,
                key=full_id,
                open_payload={"kind": "media", "item": {**it, "id": full_id}},
            )
        )

    facts: list[dict[str, Any]] = []
    if items:
        first = items[0]
        mid = str(first.get("id") or "").strip()
        full_id = mid if ":" in mid else f"{source}:{mid}"
        cast = await _media_top_cast(full_id)
        if cast:
            facts.append(
                {
                    "title": str(first.get("title") or q),
                    "year": str(first.get("year") or ""),
                    "cast": [c["name"] for c in cast],
                    "personIds": {c["name"]: c["id"] for c in cast if c.get("id")},
                    "hint": "若用户要该片主演的其他作品，下一步用 media_person_works(person_id=影人ID)",
                }
            )

    return {
        "ok": True,
        "source": "media",
        "mode": source,
        "query": q,
        "total": len(cards),
        "cards": cards,
        "facts": facts,
        "summary": f"影视({source})「{q}」{len(cards)} 条"
        + (f"；头条主演 {', '.join(facts[0]['cast'][:3])}" if facts else ""),
    }


async def run_media_detail(args: dict[str, Any]) -> dict[str, Any]:
    raw_id = str(args.get("media_id") or args.get("id") or "").strip()
    if not raw_id:
        return {"ok": False, "error": "缺少 media_id", "cards": [], "total": 0}
    try:
        source, ident, media_type = _split_media_id(raw_id)
        from app.core.moviepilot_routes import moviepilot_detail

        raw = await asyncio.to_thread(moviepilot_detail, source, ident, media_type)
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "cards": [], "total": 0, "summary": f"影视详情失败：{e}"}
    detail = raw.get("data") if isinstance(raw, dict) else None
    if not isinstance(detail, dict) or not detail:
        return {"ok": False, "error": "未找到影视详情", "cards": [], "total": 0}

    full_id = str(detail.get("id") or raw_id)
    title = str(detail.get("title") or "")
    cast_people: list[dict[str, str]] = []
    for c in detail.get("cast") or []:
        if not isinstance(c, dict):
            continue
        pid = str(c.get("id") or "").strip()
        name = str(c.get("name") or "").strip()
        if not pid or not name:
            continue
        cast_people.append(
            {"name": name, "personId": pid if ":" in pid else f"{source}:{pid}"}
        )
        if len(cast_people) >= 8:
            break
    item = {**detail, "id": full_id}
    card = make_card(
        source="media",
        title=title or full_id,
        subtitle=str(detail.get("originalTitle") or ""),
        meta=str(detail.get("year") or ""),
        cover=str(detail.get("posterUrl") or ""),
        key=full_id,
        open_payload={"kind": "media", "item": item},
    )
    facts = {
        "title": title,
        "originalTitle": str(detail.get("originalTitle") or ""),
        "year": str(detail.get("year") or ""),
        "rating": detail.get("rating"),
        "runtime": detail.get("runtime"),
        "genres": detail.get("genres") or [],
        "countries": detail.get("countries") or [],
        "overview": str(detail.get("overview") or "")[:400],
        "imdbId": str(detail.get("imdbId") or ""),
        "cast": cast_people,
    }
    return {
        "ok": True,
        "source": "media",
        "mode": "detail",
        "query": title or full_id,
        "total": 1,
        "cards": [card],
        "facts": [facts],
        "summary": f"影视详情「{title or full_id}」",
    }


async def run_media_person_works(args: dict[str, Any]) -> dict[str, Any]:
    name = str(args.get("name") or args.get("q") or "").strip()
    person_id = str(args.get("person_id") or args.get("personId") or "").strip()
    if not name and not person_id:
        return {"ok": False, "error": "需要影人 ID（可从影视详情 castPeople 获得）", "cards": [], "total": 0}
    limit = _limit(args.get("limit"), 8)
    target = person_id.strip()
    if not target:
        return {
            "ok": False,
            "error": f"缺少影人 ID，请先 media_search 后从 castPeople 取 {name} 的 ID",
            "cards": [],
            "total": 0,
            "summary": f"暂无「{name}」的影人 ID",
        }
    try:
        from app.core.moviepilot_routes import moviepilot_person_credits

        source, ident, _media_type = _split_media_id(target)
        data = moviepilot_person_credits(source, ident, 1)["data"]
    except Exception as e:  # noqa: BLE001
        err = str(getattr(e, "detail", None) or e)
        return {"ok": False, "error": err, "cards": [], "total": 0, "summary": err}
    if not isinstance(data, dict):
        return {"ok": False, "error": "影人作品无数据", "cards": [], "total": 0}
    display = str(data.get("name") or name or person_id)
    items = list(data.get("items") or [])[:limit]
    cards: list[dict[str, Any]] = []
    titles: list[str] = []
    for it in items:
        if not isinstance(it, dict):
            continue
        mid = str(it.get("id") or "").strip()
        title = str(it.get("title") or "").strip() or mid
        if title:
            titles.append(title)
        year = str(it.get("year") or "").strip()
        media_type = str(it.get("mediaType") or it.get("media_type") or "").strip()
        rating = it.get("rating")
        meta_parts = [year, media_type]
        if isinstance(rating, (int, float)):
            meta_parts.append(f"{float(rating):.1f}")
        cover = str(it.get("posterUrl") or it.get("poster_url") or it.get("poster") or "")
        item_source = str(it.get("source") or source).strip() or "tmdb"
        item_type = str(it.get("mediaType") or it.get("media_type") or "movie").strip()
        full_id = mid if ":" in mid else f"{item_source}:{item_type}/{mid}"
        cards.append(
            make_card(
                source="media",
                title=title,
                subtitle=display[:40],
                meta=" · ".join(p for p in meta_parts if p),
                cover=cover,
                key=full_id or f"person-work:{title}",
                open_payload={"kind": "media", "item": {**it, "id": full_id}},
            )
        )
    facts = [{"person": display, "works": titles[:8]}]
    return {
        "ok": True,
        "source": "media",
        "mode": "person_works",
        "query": name or person_id,
        "total": len(cards),
        "cards": cards,
        "facts": facts,
        "summary": f"影人「{display}」作品 {len(cards)} 部",
    }


async def run_av_search(args: dict[str, Any]) -> dict[str, Any]:
    q = str(args.get("query") or "").strip()
    if not q:
        return {"ok": False, "error": "空查询", "cards": [], "total": 0}
    kind = str(args.get("type") or "code").strip().lower()
    limit = _limit(args.get("limit"), 8)
    try:
        from app.makers.service import fetch_movie_search, fetch_search

        if kind in {"code", "movie", "all"}:
            data = await asyncio.to_thread(
                fetch_movie_search, q, 1, limit, False, "all", "", "relevance"
            )
            rows = [
                {
                    "movieId": str(it.get("id") or ""),
                    "code": str(it.get("number") or ""),
                    "title": str(it.get("title") or ""),
                    "releaseDate": str(it.get("releaseDate") or ""),
                    "magnets": int(it.get("magnetsCount") or 0),
                    "cnsub": bool(it.get("hasCnsub")),
                }
                for it in (data.get("items") or [])
                if isinstance(it, dict)
            ]
            mode = "movie"
        else:
            data = await asyncio.to_thread(fetch_search, q, kind)
            rows = [
                {
                    "id": str(it.get("id") or ""),
                    "name": str(it.get("name") or ""),
                    "kind": str(it.get("kind") or kind),
                    "count": int(it.get("count") or 0),
                }
                for it in (data.get("items") or [])
                if isinstance(it, dict)
            ]
            mode = kind
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "cards": [], "total": 0, "summary": f"AV 搜索失败：{e}"}
    return {
        "ok": True,
        "source": "av",
        "mode": mode,
        "query": q,
        "total": len(rows),
        "cards": [],
        "facts": [{"mode": mode, "results": rows}],
        "summary": f"AV「{q}」{len(rows)} 条",
    }


_MAGNET_HASH_RE = re.compile(r"urn:btih:([0-9a-fA-F]{32,40})")


def _hash_from_magnet(url: str) -> str:
    m = _MAGNET_HASH_RE.search(str(url or ""))
    return m.group(1).lower() if m else ""


async def run_av_movie(args: dict[str, Any]) -> dict[str, Any]:
    mid = str(args.get("movie_id") or args.get("id") or "").strip()
    if not mid:
        return {"ok": False, "error": "缺少 movie_id", "cards": [], "total": 0}
    limit = _limit(args.get("limit"), 8)
    try:
        from app.makers.service import fetch_movie_detail

        detail = await asyncio.to_thread(fetch_movie_detail, mid)
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "cards": [], "total": 0, "summary": f"AV 详情失败：{e}"}

    magnets_out: list[dict[str, Any]] = []
    cards: list[dict[str, Any]] = []
    for m in (detail.get("magnets") or [])[:limit]:
        if not isinstance(m, dict):
            continue
        url = str(m.get("url") or "")
        h = _hash_from_magnet(url)
        name = str(m.get("name") or m.get("title") or detail.get("number") or mid)
        size = str(m.get("sizeText") or m.get("size") or "")
        magnets_out.append({"name": name, "size": size, "url": url})
        if h:
            cards.append(
                make_card(
                    source="av",
                    title=name,
                    subtitle=size,
                    meta=str(detail.get("number") or ""),
                    key=h,
                    open_payload={"kind": "avMagnet", "hash": h, "url": url, "title": name.strip()},
                )
            )
    actors = [
        {"name": str(a.get("name") or ""), "id": str(a.get("id") or "")}
        for a in (detail.get("actors") or [])
        if isinstance(a, dict) and a.get("name")
    ]
    facts = {
        "movieId": str(detail.get("id") or mid),
        "code": str(detail.get("number") or ""),
        "title": str(detail.get("title") or ""),
        "summary": str(detail.get("summary") or "")[:300],
        "releaseDate": str(detail.get("releaseDate") or ""),
        "duration": detail.get("duration"),
        "score": detail.get("score"),
        "makers": detail.get("makers") or [],
        "actors": actors[:8],
        "tags": detail.get("tags") or [],
        "magnets": magnets_out,
        "resources": [
            {"name": str(r.get("name") or ""), "url": str(r.get("url") or "")}
            for r in (detail.get("resources") or [])[:6]
            if isinstance(r, dict)
        ],
    }
    return {
        "ok": True,
        "source": "av",
        "mode": "movie",
        "query": facts["code"] or facts["title"] or mid,
        "total": len(magnets_out),
        "cards": cards[:limit],
        "facts": [facts],
        "summary": f"AV「{facts['code'] or facts['title'] or mid}」种子 {len(magnets_out)} 条",
    }


async def run_av_actor_works(args: dict[str, Any]) -> dict[str, Any]:
    aid = str(args.get("actor_id") or args.get("id") or "").strip()
    if not aid:
        return {"ok": False, "error": "缺少 actor_id", "cards": [], "total": 0}
    name = str(args.get("name") or "").strip()
    limit = _limit(args.get("limit"), 10)
    try:
        page = max(1, min(500, int(args.get("page") or 1)))
    except (TypeError, ValueError):
        page = 1
    try:
        from app.makers.service import fetch_browse

        data = await asyncio.to_thread(
            fetch_browse,
            category="0",
            group="",
            tag_id="",
            tag_ids="",
            actor_id=aid,
            year="",
            main_filter="",
            month="",
            duration="",
            maker_id="",
            director_id="",
            list_id="",
            publisher_id="",
            series_id="",
            series_type="",
            sort_by="release",
            order_by="desc",
            page=page,
            limit=limit,
        )
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "cards": [], "total": 0, "summary": f"女优作品失败：{e}"}
    rows = [
        {
            "movieId": str(it.get("id") or ""),
            "code": str(it.get("number") or ""),
            "title": str(it.get("title") or ""),
            "releaseDate": str(it.get("releaseDate") or ""),
            "magnets": int(it.get("magnetsCount") or 0),
        }
        for it in (data.get("items") or [])
        if isinstance(it, dict)
    ]
    label = name or aid
    return {
        "ok": True,
        "source": "av",
        "mode": "actor",
        "query": label,
        "page": page,
        "total": len(rows),
        "cards": [],
        "facts": [
            {
                "actor": label,
                "actorId": aid,
                "page": page,
                "hasMore": bool(data.get("hasMore")),
                "results": rows,
            }
        ],
        "summary": f"「{label}」作品第 {page} 页 {len(rows)} 部",
    }


_WEB_META_LABELS = (
    "导演",
    "主演",
    "演员",
    "类型",
    "制片国家/地区",
    "制片国家",
    "地区",
    "上映日期",
    "片长",
    "年份",
    "评分",
    "评语",
)


def _web_host(url: str) -> str:
    try:
        host = (urlparse(url).hostname or "").strip().lower()
    except Exception:  # noqa: BLE001
        return ""
    if host.startswith("www."):
        host = host[4:]
    return host


def _format_web_meta(snippet: str) -> str:
    text = re.sub(r"\s+", " ", str(snippet or "")).strip()
    if not text:
        return ""
    for label in _WEB_META_LABELS:
        text = re.sub(
            rf"(?<![·\s])\s*({re.escape(label)})\s*[:：]",
            rf" · \1：",
            text,
        )
    text = re.sub(r"^(?:\s*·\s*)+", "", text)
    text = re.sub(r"(?:\s*·\s*){2,}", " · ", text)
    return text[:160].rstrip(" ·")


async def _searxng_search(query: str, *, base_url: str, limit: int) -> list[dict[str, str]]:
    root = base_url.rstrip("/")
    async with httpx.AsyncClient(timeout=httpx.Timeout(25.0, connect=8.0)) as client:
        r = await client.get(
            f"{root}/search",
            params={"q": query, "format": "json", "language": "zh-CN"},
        )
    if not r.is_success:
        raise RuntimeError(f"SearXNG {r.status_code}: {r.text[:160]}")
    data = r.json() or {}
    rows = data.get("results") or []
    out: list[dict[str, str]] = []
    for row in rows[:limit]:
        if not isinstance(row, dict):
            continue
        url = str(row.get("url") or "").strip()
        if not url:
            continue
        out.append(
            {
                "title": str(row.get("title") or url).strip(),
                "url": url,
                "snippet": str(row.get("content") or row.get("snippet") or "").strip(),
            }
        )
    return out


async def _serper_search(query: str, *, api_key: str, limit: int) -> list[dict[str, str]]:
    async with httpx.AsyncClient(timeout=httpx.Timeout(20.0, connect=8.0)) as client:
        r = await client.post(
            "https://google.serper.dev/search",
            headers={"X-API-KEY": api_key, "Content-Type": "application/json"},
            json={"q": query, "num": limit},
        )
    if r.status_code == 401:
        raise RuntimeError("Serper API Key 无效")
    if not r.is_success:
        raise RuntimeError(f"Serper {r.status_code}: {r.text[:160]}")
    data = r.json() or {}
    organic = data.get("organic") or []
    out: list[dict[str, str]] = []
    for row in organic[:limit]:
        if not isinstance(row, dict):
            continue
        out.append(
            {
                "title": str(row.get("title") or ""),
                "url": str(row.get("link") or ""),
                "snippet": str(row.get("snippet") or ""),
            }
        )
    return out


async def _brave_search(query: str, *, api_key: str, limit: int) -> list[dict[str, str]]:
    async with httpx.AsyncClient(timeout=httpx.Timeout(20.0, connect=8.0)) as client:
        r = await client.get(
            "https://api.search.brave.com/res/v1/web/search",
            headers={
                "Accept": "application/json",
                "X-Subscription-Token": api_key,
            },
            params={"q": query, "count": limit},
        )
    if r.status_code == 401:
        raise RuntimeError("Brave API Key 无效")
    if not r.is_success:
        raise RuntimeError(f"Brave {r.status_code}: {r.text[:160]}")
    data = r.json() or {}
    web = (data.get("web") or {}).get("results") or []
    out: list[dict[str, str]] = []
    for row in web[:limit]:
        if not isinstance(row, dict):
            continue
        out.append(
            {
                "title": str(row.get("title") or ""),
                "url": str(row.get("url") or ""),
                "snippet": str(row.get("description") or ""),
            }
        )
    return out


async def run_web_search(args: dict[str, Any]) -> dict[str, Any]:
    cfg = resolve_web_search_config(include_secret=True)
    if not cfg.get("enabled"):
        return {
            "ok": False,
            "error": "网络搜索未启用",
            "cards": [],
            "total": 0,
            "summary": "请在 设置 → 网络搜索 中启用网络搜索",
        }
    provider = str(cfg.get("provider") or "serper").strip().lower()
    api_key = str(cfg.get("apiKey") or "").strip()
    base_url = str(cfg.get("baseUrl") or "").strip().rstrip("/")
    if provider == "searxng":
        if not base_url:
            return {
                "ok": False,
                "error": "未配置 SearXNG 地址",
                "cards": [],
                "total": 0,
                "summary": "请填写 SearXNG 服务地址，例如 http://192.168.2.38:8085",
            }
    elif not api_key:
        return {
            "ok": False,
            "error": "未配置网络搜索 API Key",
            "cards": [],
            "total": 0,
            "summary": "未配置网络搜索 API Key",
        }
    q = str(args.get("query") or "").strip()
    if not q:
        return {"ok": False, "error": "空查询", "cards": [], "total": 0}
    limit = _limit(args.get("limit"), 5, hi=8)
    try:
        if provider == "searxng":
            hits = await _searxng_search(q, base_url=base_url, limit=limit)
        elif provider == "brave":
            hits = await _brave_search(q, api_key=api_key, limit=limit)
        else:
            hits = await _serper_search(q, api_key=api_key, limit=limit)
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": str(e), "cards": [], "total": 0, "summary": f"网络搜索失败：{e}"}

    cards: list[dict[str, Any]] = []
    for h in hits:
        url = str(h.get("url") or "").strip()
        if not url:
            continue
        title = str(h.get("title") or url).strip()
        snippet = _format_web_meta(str(h.get("snippet") or ""))
        host = _web_host(url)
        cards.append(
            make_card(
                source="web",
                title=title,
                subtitle=host,
                meta=snippet,
                cover="",
                key=url,
                open_payload={"kind": "url", "url": url, "title": title},
            )
        )
    return {
        "ok": True,
        "source": "web",
        "mode": provider,
        "query": q,
        "total": len(cards),
        "cards": cards,
        "summary": f"网络({provider})「{q}」{len(cards)} 条",
    }
