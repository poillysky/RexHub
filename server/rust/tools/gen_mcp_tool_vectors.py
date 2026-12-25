#!/usr/bin/env python3
"""Generate golden vectors for the 23 MCP tool glue functions with mocked backends."""

from __future__ import annotations

import asyncio
import inspect
import json
import os
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

PY_API = Path("/Volumes/vol1T/project/RexHub/server/api")
sys.path.insert(0, str(PY_API))

_tmp = tempfile.mkdtemp(prefix="rexhub-mcp-vectors-")
os.environ["SNS_META_DB"] = str(Path(_tmp) / "meta.db")
os.environ["REXHUB_DATA_DIR"] = str(Path(_tmp) / "rexhub")

import app.mcp_api.server as srv  # noqa: E402
import app.search.resource_service as resource_service  # noqa: E402
import app.search.bitmagnet_client as bitmagnet_client  # noqa: E402
import app.search.cloudsaver_client as cloudsaver_client  # noqa: E402
import app.makers.service as makers_service  # noqa: E402
from app.mcp_api import search_tools  # noqa: E402
import app.core.moviepilot_http as moviepilot_http  # noqa: E402
from app.core.moviepilot_http import _fetch_list as real_fetch_list  # noqa: E402

MOVIE_ROW = {
    "id": "m-123",
    "number": "ABCD-123",
    "title": "测试影片标题",
    "releaseDate": "2025-12-01",
    "magnetsCount": 7,
    "hasCnsub": True,
}

SEARCH_RES = {
    "resources": [{"hash": "h1", "title": "样本"}],
    "total_count": 12,
    "page": 2,
    "page_size": 20,
    "has_more": True,
}

MAKERS_BROWSE = {
    "items": [MOVIE_ROW],
    "hasMore": True,
    "total": 99,
}


def make_recorder(key: str, store: dict, retval):
    def _fn(*args, **kwargs):
        store.setdefault(key, []).append({"args": list(args), "kwargs": dict(kwargs), "retval": retval})
        if isinstance(retval, Exception):
            raise retval
        return retval
    return _fn


async def call_case(tool_name: str, kwargs: dict, patches: list) -> dict:
    calls: dict = {}
    active = []
    try:
        for target, attr, key, retval in patches:
            mod_name = target.__name__ if hasattr(target, "__name__") else str(target)
            is_async = key in {
                "run_media_search", "run_media_detail", "run_media_person_works",
                "run_av_search", "run_av_movie", "run_av_actor_works", "run_web_search",
            }
            if is_async:
                async def _arec(*args, __key=key, __retval=retval, **kwargs):
                    calls.setdefault(__key, []).append({"args": list(args), "kwargs": dict(kwargs), "retval": __retval})
                    if isinstance(__retval, Exception):
                        raise __retval
                    return __retval
                p = patch(f"{mod_name}.{attr}", _arec)
            else:
                p = patch(f"{mod_name}.{attr}", make_recorder(key, calls, retval))
            p.start()
            active.append(p)
        fn = getattr(srv, tool_name)
        out = await fn(**kwargs)
        return {"tool": tool_name, "input": kwargs, "ok": True, "expected": out, "calls": calls}
    except Exception as exc:  # noqa: BLE001
        msg = getattr(exc, "detail", None) or str(exc)
        return {"tool": tool_name, "input": kwargs, "ok": False, "expected_error": str(msg), "error_type": type(exc).__name__, "calls": calls}
    finally:
        for p in reversed(active):
            p.stop()


async def main() -> None:
    cases = []
    p_base = [
        (srv, "run_scope_search", "run_scope_search", {"items": [{"title": "x"}], "sourceErrors": {}, "hasMore": False}),
        (resource_service, "search_resources", "search_resources", SEARCH_RES),
        (resource_service, "browse_resources", "browse_resources", SEARCH_RES),
        (resource_service, "resource_by_hash", "resource_by_hash", {"hash": "abc123", "title": "详情"}),
        (bitmagnet_client, "search", "bitmagnet_search", {"items": [{"infohash": "aa"}], "total": 1}),
        (bitmagnet_client, "get", "bitmagnet_get", {"infohash": "aa", "files": []}),
        (cloudsaver_client, "search", "cloudsaver_search", [{"title": "cs1"}]),
        (search_tools, "run_media_search", "run_media_search", {"ok": True, "facts": []}),
        (search_tools, "run_media_detail", "run_media_detail", {"ok": True, "title": "影视详情"}),
        (search_tools, "run_media_person_works", "run_media_person_works", {"ok": True, "works": []}),
        (search_tools, "run_av_search", "run_av_search", {"ok": True, "facts": {"results": []}}),
        (search_tools, "run_av_movie", "run_av_movie", {"ok": True, "magnets": []}),
        (search_tools, "run_av_actor_works", "run_av_actor_works", {"ok": True, "page": 1}),
        (search_tools, "run_web_search", "run_web_search", {"ok": True, "results": []}),
        (makers_service, "fetch_browse", "fetch_browse", MAKERS_BROWSE),
        (makers_service, "fetch_tags", "fetch_tags", {"category": "0", "categoryLabel": "有码", "categories": [{"id": "g1", "tags": [{"id": "t1"}, {"id": "t2"}]}]}),
        (makers_service, "fetch_maker_movies", "fetch_maker_movies", {"items": [MOVIE_ROW], "hasMore": True, "makerId": "mk1"}),
        (makers_service, "fetch_rank", "fetch_rank", {"category": "0", "categoryLabel": "有码", "period": "daily", "periodLabel": "日榜", "supported": True, "items": [MOVIE_ROW]}),
        (makers_service, "fetch_latest", "fetch_latest", {"category": "0", "categoryLabel": "有码", "items": [MOVIE_ROW], "hasMore": True}),
        (makers_service, "fetch_entity", "fetch_entity", {"name": "S1", "videosCount": 12}),
        (makers_service, "fetch_list_detail", "fetch_list_detail", {"name": "精选片单", "videosCount": 20}),
        (moviepilot_http, "_fetch_list", "fetch_media_list", [{"id": "12345", "title": "流浪地球", "year": "2019", "rating": 8.2, "mediaType": "movie"}, {"id": "tmdb:tv/99", "title": "剧集"}]),
    ]

    inputs = [
        ("search_scope", {"keyword": "  ABC-123  ", "scope": "maker", "page": 999, "page_size": 50, "sort_type": "date", "filter_time": "gt-7day", "filter_size": "gt1gb-lt5gb", "source": " "}),
        ("search_scope", {"keyword": "", "page": 0}),
        ("sehuatang_search", {"keyword": "东京", "page": 600, "page_size": 100, "region": " japan_censored "}),
        ("sehuatang_search", {"keyword": "一"}),
        ("sehuatang_detail", {"hash": " abc "}),
        ("sehuatang_detail", {"hash": "   "}),
        ("sehuatang_detail", {"hash": "missing"}),
        ("bitmagnet_search", {"keyword": " BluRay ", "page": 0, "sort_type": "size"}),
        ("bitmagnet_detail", {"hash": " HASH1 "}),
        ("cloudsaver_search", {"keyword": " 庆余年 "}),
        ("sehuatang_browse", {"page": 2, "page_size": 99, "keyword": " 关键词 ", "link_kind": "magnet", "board_fid": "123"}),
        ("media_search", {"query": " 流浪地球 ", "source": "douban", "limit": 100}),
        ("media_detail", {"media_id": " tmdb:movie/123 "}),
        ("media_person_works", {"person_id": " p1 ", "name": " 吴孟达 ", "limit": 0}),
        ("av_search", {"query": "SSIS", "type": "actor", "limit": 20}),
        ("av_movie", {"movie_id": " mid1 ", "limit": -5}),
        ("av_actor_works", {"actor_id": "a1", "name": " 某演员 ", "limit": 99, "page": 999}),
        ("av_browse", {"category": "1", "group": "subject", "tag_ids": "t1,t2", "page": 600, "limit": 100}),
        ("av_tags", {"category": "2"}),
        ("av_maker_works", {"name": " S1 ", "page": 0, "limit": 50}),
        ("av_maker_works", {"name": ""}),
        ("av_rank", {"category": "1", "period": "weekly"}),
        ("av_latest", {"category": "3", "page": 3, "limit": 15, "sort_by": "release", "filter_by": "magnets"}),
        ("av_entity", {"kind": "maker", "id": " mk9 "}),
        ("av_entity", {"kind": "director", "id": ""}),
        ("av_list_detail", {"id": " L88 "}),
        ("media_discover", {"source": "tmdb", "media_type": "tv", "genre": "18", "sort": "vote_average.desc", "vote_average": 7.5, "page": 999}),
        ("media_discover", {"source": "douban", "media_type": "movie", "genre": "喜剧", "year": "2024", "tags": "", "page": 0}),
        ("media_discover", {"source": "bangumi", "media_type": "tv", "genre": "4", "year": "2023"}),
        ("media_discover", {"source": "anilist", "media_type": "tv", "genre": "Action", "year": "2022"}),
        ("web_search", {"query": " 测试资料 ", "limit": 99}),
    ]

    for name, kw in inputs:
        patches = list(p_base)
        if name == "sehuatang_detail" and kw.get("hash") == "missing":
            patches = [(t, a, k, (None if (t is resource_service and a == "resource_by_hash") else r)) for (t, a, k, r) in patches]
        c = await call_case(name, kw, patches)
        cases.append(c)

    # Pure local boards tool (no backend calls)
    boards_out = await srv.sehuatang_boards()
    cases.append({"tool": "sehuatang_boards", "input": {}, "ok": True, "expected": boards_out, "calls": {}, "pure_local": True})

    out_path = Path("/Volumes/vol1T/project/RexHub/server/rust/contract/mcp_tool_output_vectors.json")
    out_path.write_text(json.dumps(cases, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"wrote {len(cases)} MCP tool vectors -> {out_path}; ok={sum(1 for c in cases if c['ok'])} err={sum(1 for c in cases if not c['ok'])}")


if __name__ == "__main__":
    asyncio.run(main())
