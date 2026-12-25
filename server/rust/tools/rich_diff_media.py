#!/usr/bin/env python3
"""Rich non-empty differential audit for `rexhub-media` (61 /api routes + media settings).

Starts:
- a programmable local mock upstream on 127.0.0.1 (AVDB / MoviePilot / MorePlay / drama-hub / plugin / CDN),
- the Python reference FastAPI app in a loopback-only socket sandbox via contract_harness,
- the standalone `rexhub-media` example server (`rich_diff_media_server`) built offline.

All state (temp DBs, services.json, stream.key, brand assets) lives in a fresh temp dir
that is removed on exit. The real `server/data` is never read or written.
"""

from __future__ import annotations

import argparse
import collections
import copy
import hashlib
import hmac
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract_harness as ch  # noqa: E402

REPO_ROOT = ch.REPO_ROOT
RUST_WORKSPACE = REPO_ROOT / "server" / "rust"
BIN_PATH = Path("/tmp/rexhub-target-core/debug/examples/rich_diff_media_server")
STREAM_KEY = bytes(range(1, 33))

ADMIN_H = {"Authorization": "Bearer test-admin-token"}
USER_H = {"Authorization": "Bearer test-user-token"}


# ---------------------------------------------------------------------------
# Programmable rich mock upstream
# ---------------------------------------------------------------------------

class RichMock:
    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self.lock = threading.Lock()
        self.handler: Callable[[dict[str, Any]], Any] = lambda req: (200, {}, {"ok": True})
        outer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args: Any) -> None:
                pass

            def _handle(self) -> None:
                length = int(self.headers.get("content-length") or 0)
                raw = self.rfile.read(length) if length else b""
                parsed = urllib.parse.urlsplit(self.path)
                qmulti = urllib.parse.parse_qsl(parsed.query, keep_blank_values=True)
                q = {k: v for k, v in qmulti}
                rec = {
                    "method": self.command,
                    "path": parsed.path,
                    "query": q,
                    "qmulti": qmulti,
                    "raw_query": parsed.query,
                    "headers": {k.lower(): v for k, v in self.headers.items()},
                    "body": raw,
                }
                with outer.lock:
                    outer.requests.append(rec)
                try:
                    spec = outer.handler(rec)
                except Exception as exc:  # noqa: BLE001
                    spec = (500, {}, {"mock_error": str(exc)})
                if len(spec) == 4:
                    status, hdrs, body, delay_ms = spec
                else:
                    status, hdrs, body = spec
                    delay_ms = 0
                if delay_ms:
                    time.sleep(delay_ms / 1000.0)
                extra_h = {k: v for k, v in dict(hdrs or {}).items() if v is not None and not k.startswith("X-Mock-")}
                omit_cl = (hdrs or {}).get("X-Mock-Omit-CL") == "1"
                if isinstance(body, (dict, list)):
                    payload = json.dumps(body, ensure_ascii=False).encode("utf-8")
                    extra_h.setdefault("Content-Type", "application/json")
                elif isinstance(body, str):
                    payload = body.encode("utf-8")
                    extra_h.setdefault("Content-Type", "text/plain; charset=utf-8")
                else:
                    payload = bytes(body)
                    extra_h.setdefault("Content-Type", "application/octet-stream")
                self.send_response(int(status))
                for k, v in extra_h.items():
                    self.send_header(k, str(v))
                if not omit_cl and not any(k.lower() == "content-length" for k in extra_h):
                    self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                try:
                    if self.command != "HEAD":
                        self.wfile.write(payload)
                        self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError):
                    pass

            do_GET = _handle
            do_POST = _handle
            do_PUT = _handle
            do_DELETE = _handle
            do_HEAD = _handle

        class Server(ThreadingHTTPServer):
            daemon_threads = True

            def handle_error(self, request: Any, client_address: Any) -> None:
                import sys as _sys
                exc = _sys.exc_info()[1]
                if isinstance(exc, (ConnectionResetError, BrokenPipeError, TimeoutError)):
                    return
                super().handle_error(request, client_address)

        self.httpd = Server(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        self.port = int(self.httpd.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}"

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=3)


# ---------------------------------------------------------------------------
# Fixture builders
# ---------------------------------------------------------------------------

def avdb_movie(i: int, **kw: Any) -> dict[str, Any]:
    row = {
        "id": f"m{i:03d}",
        "number": f"IPZZ-{100 + i}",
        "title": f"测试影片标题 {i} 号",
        "cover_url": f"https://img.example.com/cover/{i}.jpg",
        "thumb_url": f"https://img.example.com/thumb/{i}.jpg",
        "release_date": f"2025-0{(i % 9) + 1}-15",
        "duration": 110 + i,
        "magnets_count": i * 3,
        "has_cnsub": i % 2 == 0,
        "preview_images": [
            {"thumb_url": f"https://img.example.com/p{i}a_t.jpg", "large_url": f"https://img.example.com/p{i}a_l.jpg"},
            {"thumb_url": f"https://img.example.com/p{i}b_t.jpg", "large_url": f"https://img.example.com/p{i}b_l.jpg"},
        ],
    }
    row.update(kw)
    return row


def mp_item(i: int, **kw: Any) -> dict[str, Any]:
    row = {
        "media_source": "themoviedb",
        "tmdb_id": 1000 + i,
        "type": "电影",
        "title": f"影视条目{i}",
        "original_title": f"Original Title {i}",
        "en_title": f"English Name {i}",
        "hk_title": f"港译{i}",
        "tw_title": f"台译{i}",
        "poster_path": f"https://image.tmdb.org/t/p/w500/p{i}.jpg",
        "release_date": f"2024-05-{10 + (i % 15):02d}",
        "vote_average": 7.5,
        "overview": f"这是第 {i} 部影片的简介。",
    }
    row.update(kw)
    return row


def make_moreplay_config(mock_base: str) -> dict[str, Any]:
    return {
        "sites": [
            {"api": f"{mock_base}/t4/vod?site=mp_fast", "name": "夸克快源", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_mid", "name": "115 专线", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_slow", "name": "百度慢源", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_nomatch", "name": "冷门站", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_util", "name": "工具站", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_notready", "name": "未就绪站", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_home", "name": "聚合｜首页导航", "searchable": True},
            {"api": f"{mock_base}/t4/vod?site=mp_nosearch", "name": "不可搜站", "searchable": False},
        ]
    }


# token -> (delay_ms, body_or_none)
PLAY_DELAYS: dict[str, tuple[int, Any]] = {
    "tok_hls": (10, {"url": "http://127.0.0.1:9/cdn/stream.m3u8", "header": {}}),
}

# Each play group emits at most 1 line per site; delays per group give 8 absolute finish times
# spaced by >= 80ms: 42, 142, 242, 322, 432, 592, 682, 772 ms.
GROUP_DELAY = {"g2": 20, "g1": 120, "g4": 220, "g0": 570, "ma": 200, "mb": 310, "sb": 20, "sc": 110}


def moreplay_play_delays(token: str) -> int:
    if token in PLAY_DELAYS:
        return PLAY_DELAYS[token][0]
    for k, v in GROUP_DELAY.items():
        if token.startswith("pt_" + k):
            return v
    return 25


def mp_detail_for(site: str) -> dict[str, Any]:
    if site == "mp_fast":
        return {
            "vod_name": "雾都夜行",
            "vod_play_from": "夸克原画$$$百度网盘$$$115网盘$$$极速转码$$$夸克（无限）$$$UC网盘$$$阿里网盘",
            "vod_play_url": (
                "正片$pt_g0_a#备用$pt_g0_b$$$"
                "第1集$pt_g1_a#第2集$pt_g1_b#第3集$pt_g1_c$$$"
                "S01E01$pt_g2_a#S01E02$pt_g2_b#S01E03$pt_g2_c$$$"
                "线路4$tok_hls$$$"
                "线路5a$pt_g4_a#线路5b$pt_g4_b"
            ),
        }
    if site == "mp_mid":
        return {
            "vod_name": "雾都夜行",
            "vod_play_from": "115高速$$$阿里原画",
            "vod_play_url": "线路A$pt_ma_1#线路B$pt_ma_2$$$第一集$pt_mb_1#第二集$pt_mb_2",
        }
    if site == "mp_slow":
        return {
            "vod_name": "雾都夜行 4K",
            "vod_play_from": "百度原画$$$$$$UC",
            "vod_play_url": "HD$pt_sb_1#SD$pt_sb_2$$$ep1$pt_sc_1#ep2$pt_sc_2",
        }
    return {"vod_name": "", "vod_play_from": "", "vod_play_url": ""}


HUB_HOME = {
    "class": [
        {"type_id": "101", "type_name": "都市爱情"},
        {"id": "102", "name": "古装穿越"},
        {"type_id": "101", "type_name": "重复分类跳过"},
    ],
    "rankings": [
        {"id": "hot", "name": "热播榜"},
        {"tid": "rise", "title": "飙升榜"},
    ],
    "filters": [
        {
            "key": "year",
            "name": "年份",
            "options": [{"value": "2025", "name": "2025年"}, {"id": "2024", "label": "2024年"}],
            "types": ["101", "102"],
        },
        {
            "name": "area",
            "label": "地区",
            "options": [{"value": "cn", "name": "大陆"}, {"value": "hk", "label": "香港"}],
        },
    ],
}


def setup_mock_routes(mock: RichMock) -> None:
    base = mock.base_url

    def handler(req: dict[str, Any]) -> Any:
        path = req["path"]
        q = req["query"]
        method = req["method"]

        # ---- MorePlay alternate base prefix (catalog 404 with JSON body) ----
        if path.startswith("/mp2/"):
            sub_req = dict(req, path=path[len("/mp2"):])
            if path == "/mp2/bridge/catalog":
                return 404, {"Content-Type": "application/json"}, {"sites": []}
            return handler(sub_req)

        # ---- Shortdrama probe with unhealthy hub ----
        if path == "/hubbad/api/health":
            return 200, {}, {"ok": False, "message": "backend down"}
        if path == "/hubbad/api/sources":
            return 200, {}, {"sources": [{"id": "x", "name": "X"}]}
        if path == "/hubbad2/api/health":
            return 200, {}, [1, 2, 3]
        if path == "/hubbad2/api/sources":
            return 200, {}, {"sources": []}

        # ---- MorePlay ----
        if path == "/health":
            return 200, {}, {"ok": True, "name": "CatVodSpiderios"}
        if path == "/t4/config.json":
            return 200, {}, make_moreplay_config(base)
        if path == "/bridge/catalog":
            return 200, {}, {
                "sites": [
                    {"id": "mp_fast", "searchable": True, "utility": False, "status": "ready"},
                    {"id": "mp_mid", "searchable": True, "status": "ready"},
                    {"id": "mp_slow", "searchable": True, "status": "ready"},
                    {"id": "mp_nomatch", "searchable": True, "status": "ready"},
                    {"id": "mp_util", "searchable": True, "utility": True, "status": "ready"},
                    {"id": "mp_notready", "searchable": True, "status": "building"},
                    {"id": "mp_home", "searchable": True, "status": "ready"},
                ]
            }
        if path == "/t4/vod":
            if "play" in q:
                tok = q["play"]
                body = PLAY_DELAYS[tok][1] if tok in PLAY_DELAYS else {"url": f"http://127.0.0.1:9/cdn/{tok}.mp4", "header": {"Cookie": "x"}}
                return 200, {}, body, moreplay_play_delays(tok)
            site = q.get("site", "")
            if q.get("ac") == "detail":
                if q.get("ids") == "vhls_only":
                    return 200, {}, {"list": [{"vod_name": "纯HLS片", "vod_play_from": "原画线路", "vod_play_url": "HD$tok_hls"}]}
                return 200, {}, {"list": [mp_detail_for(site)]}
            wd = q.get("wd", "")
            if site == "mp_nomatch" and wd == "纯HLS片":
                return 200, {}, {"list": [{"vod_id": "vhls_only", "vod_name": wd, "vod_year": "2024"}]}
            if site == "mp_nomatch" or wd == "无命中":
                return 200, {}, {"list": [{"vod_id": "x9", "vod_name": "完全不相干的片名", "vod_year": "2020"}]}
            if site == "mp_fast":
                delay = 20
            elif site == "mp_mid":
                delay = 120
            elif site == "mp_slow":
                delay = 660
            else:
                delay = 10
            rows = [
                {"vod_id": "v_suffix", "vod_name": wd + " 4K HDR", "vod_year": q.get("year") or "2024"},
                {"vod_id": "v_wrongyear", "vod_name": wd, "vod_year": "1998"},
                {"vod_id": "v1", "vod_name": wd, "vod_year": "2024"},
                {"vod_id": "v2", "vod_name": wd + " 第二季", "vod_year": "2024"},
            ]
            return 200, {}, {"list": rows}, delay

        # ---- AVDB ----
        if path.startswith("/api/v1/javdb/") or path.startswith("/api/v1/articles/") or path == "/api/v1/img-proxy/":
            if path == "/api/v1/img-proxy/":
                kind = q.get("url", "")
                if "notimage" in kind:
                    return 200, {"Content-Type": "image/jpeg"}, b"\xff\xd8\xff\xe0JPEG-DECODED-OK"
                if "webp" in kind:
                    return 200, {"Content-Type": "application/octet-stream"}, b"RIFF\x24\x00\x00\x00WEBPVP8-DATA"
                return 200, {"Content-Type": "application/octet-stream"}, b"\x89PNG\r\n\x1a\nPNG-BYTES-DECODED"
            if path == "/api/v1/articles/torrents":
                kw = q.get("keyword", "").lower()
                rows = [
                    {"id": "t1", "emby": 1, "number": "IPZZ-991,IPZZ-00991", "site": "站A", "website": "a.example",
                     "section": "高清", "category": "有码", "title": "IPZZ-991 高清字幕版", "size_mb": "4500.5",
                     "size_bytes": 4831838208, "post_time": "2025-03-01 12:00:00", "seeders": 120,
                     "download_url": "https://dl.example/t1.torrent", "preview_image": "https://img.example/t1.jpg",
                     "free": "1", "tags": ["中字", 4, " 4K ", None, ""], "chinese": True, "uncensored": False,
                     "uc": 0, "hd": 1, "uhd": False, "mosaic": True},
                    # exact duplicate by (number, website, sizeBytes, downloadUrl) -> deduped
                    {"id": "t1_dup", "emby": 0, "number": "IPZZ-991", "website": "a.example", "title": "重复行不同番号别名",
                     "size_bytes": 4831838208, "download_url": "https://dl.example/t1.torrent", "post_time": "2025-03-01 12:00:00",
                     "seeders": 5},
                    {"id": "t2", "number": "IPZZ-991", "website": "b.example", "title": "IPZZ-991 无码流出",
                     "size_mb": 2100, "size_bytes": 2200000000, "post_time": "2025-03-02 08:00:00", "seeders": 45,
                     "download_url": "magnet:?xt=urn:btih:abcdef1234567890", "free": False, "tags": "not-a-list",
                     "chinese": "true", "hd": "yes"},
                    {"id": "t3", "number": "ABP-200", "website": "c.example", "title": "ABP-200 合集",
                     "size_mb": "bad", "post_time": "2025-03-02 08:00:00", "seeders": 90,
                     "download_url": "magnet:?xt=urn:btih:1111", "hd": "0"},
                ]
                # Sort order note: t2 & t3 same post_time, seeders 45 vs 90 -> t3 before t2.
                if kw.startswith("nomatch"):
                    return 200, {}, {"code": 0, "data": []}
                return 200, {}, {"code": 0, "data": rows}
            if path == "/api/v1/javdb/rankings":
                return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(i) for i in range(1, 7)]}}
            if path == "/api/v1/javdb/rankings/playback":
                return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(i, has_cnsub="true") for i in range(2, 8)]}}
            if path == "/api/v1/javdb/movies/latest":
                n = min(int(q.get("limit", 24)), 30)
                return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(i, coverUrl="https://img.example.com/alt.jpg", thumbUrl="https://img.example.com/alt_t.jpg") for i in range(20, 20 + n)]}}
            if path == "/api/v1/javdb/movies/top":
                if q.get("type") == "year":
                    pg = int(q.get("page", 1))
                    if pg == 1:
                        return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(i) for i in range(1, 6)]}}
                    return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(9), avdb_movie(10)]}}
                sr = int(q.get("start_rank", 1))
                lim = int(q.get("limit", 50))
                return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(i) for i in range(sr, sr + lim)]}}
            if path == "/api/v1/javdb/movies/recommend":
                # bare array payload (not wrapped in {"movies": ...})
                return 200, {}, {"code": 0, "data": [avdb_movie(i, movie_id=f"m{i:03d}") for i in range(3, 8)]}
            if path == "/api/v1/javdb/reviews/hotly":
                return 200, {}, {"code": 0, "data": {"reviews": [
                    {"id": "rv1", "username": "影评人甲", "content": "非常精彩，推荐！", "score": "4.61", "likes_count": "23",
                     "created_at": "2025-02-10 10:00:00",
                     "movie": {"id": "m011", "number": "IPZZ-111", "title": "热评影片", "score": "4.6",
                               "thumb_url": "https://img.example/t1.jpg", "release_date": "2025-01-01"}},
                    {"id": 42, "username": "乙", "content": "一般般", "score": None, "likes_count": 0,
                     "movie": {"id": "m012", "number": "IPZZ-112", "title": "另一部"}},
                    {"id": "rv_bad", "content": "无movie快照应跳过"},
                ]}}
            if path.endswith("/reviews"):
                if "/upstream500/" in path:
                    return 500, {}, {"detail": "上游内部故障详情"}
                if "/upstream401/" in path:
                    return 401, {}, {"message": "bad key"}
                if "/errmsg/" in path:
                    return 400, {}, {"message": "参数格式不被接受"}
                return 200, {}, {"code": 0, "data": {"reviews": [
                    {"id": 7, "username": "短评人", "content": "不错", "score": 3.8, "likes_count": 4,
                     "created_at": "2025-01-20", "status_title": "已看"},
                    {"id": "r8", "username": "长评人", "content": "详细点评...", "score": "4.2", "status_title": ""},
                ]}}
            if path == "/api/v1/javdb/actors":
                return 200, {}, {"code": 0, "data": {"actors": [
                    {"id": "a1", "name": "星野 遥", "avatar_url": "https://img.example/a1.jpg", "videos_count": "88"},
                    {"id": "a2", "name": "佐藤 葵", "avatarUrl": "https://img.example/a2.jpg", "videos_count": 42},
                    {"id": "a_no_name", "videos_count": 5},
                ]}}
            if path == "/api/v1/javdb/actors/recommend":
                item = {"id": "a9", "name": "推荐演员", "other_name": "Other", "avatar_url": "https://img.example/a9.jpg", "videos_count": 12}
                return 200, {}, {"code": 0, "data": {"new_actors": [item], "monthly_actors": [dict(item, id="a10")], "recommend_actors": [dict(item, id="a11"), {"id": "", "name": "缺ID跳过"}]}}
            if re.fullmatch(r"/api/v1/javdb/actors/[^/]+", path):
                return 200, {}, {"code": 0, "data": {
                    "actor": {
                        "id": "a1", "type": "1", "name": "星野 遥", "name_zht": "星野遥", "other_name": "Hoshino Haruka",
                        "avatar_url": "https://img.example/a1.jpg", "birthday": "1998-08-15", "age": "27",
                        "cons": "狮子座", "blood_type": "O", "height": "165", "bust": 88, "cup": "E",
                        "waist": 58, "hips": 88, "birthplace": "东京都", "twitter_id": "hoshino",
                        "instagram_id": "haruka_ig", "videos_count": 128,
                    },
                    "share_info": "快来看看 https://javdb.com/actors/a1 这部合集",
                    "tags": [{"id": "t1", "name": "美少女", "videos_count": 50}, {"id": "t2", "name": "单体作品", "videos_count": 30}],
                    "filter_tags": [{"id": "f1", "name": "中字"}, {"id": "f2", "name": "高清"}],
                }}
            if path == "/api/v1/javdb/tags":
                cat = q.get("type", "0")
                return 200, {}, {"code": 0, "data": {"categories": [
                    {"id": "main", "type": cat, "name": "基本", "tags": [{"id": "cnsub", "name": "含字幕"}, {"id": "play", "name": "可播放"}]},
                    {"id": "genre", "type": cat, "name": "类型", "tags": [{"id": "g1", "name": "剧情"}, {"id": "g2", "name": "爱情"}]},
                    {"id": "year", "type": cat, "name": "年份", "tags": [{"id": "2024", "name": "2024"}, {"id": "2025", "name": "2025"}, {"id": "2001", "name": "2001"}]},
                    {"id": "other_type", "type": "9" if cat != "9" else "8", "name": "其他类别不应混入", "tags": [{"id": "x", "name": "X"}]},
                ]}}
            if path == "/api/v1/javdb/movies/tags":
                items = [avdb_movie(i) for i in range(30, 30 + min(int(q.get("limit", 24)), 10))]
                return 200, {}, {"code": 0, "data": {"movies": items}}
            if path == "/api/v1/javdb/search":
                if q.get("q") == "avdb401":
                    return 401, {}, {}
                if q.get("q") == "avdbcode":
                    return 200, {}, {"code": 123, "message": "业务自定义错误码提示"}
                st = q.get("type", "maker")
                if st == "maker":
                    return 200, {}, {"code": 0, "data": {"makers": [
                        {"id": "mk_big", "name": "IdeaPocket 子品牌", "videos_count": 9999},
                        {"id": "mk1", "name": "IDEA POCKET", "videos_count": "1200"},
                        {"id": "mk_no", "name": "无关片商", "videos_count": 3},
                    ]}}
                if st == "actor":
                    return 200, {}, {"code": 0, "data": {"actors": [{"id": "a1", "name": "星野遥", "videos_count": 120, "avatar_url": "https://img.example/a1.jpg"}]}}
                if st == "list":
                    return 200, {}, {"code": 0, "data": {"lists": [{"id": "l1", "name": "经典合集", "movies_count": "45"}]}}
                if st == "series":
                    return 200, {}, {"code": 0, "data": {"series": [{"id": "se1", "name": "人气系列", "videos_count": 33}]}}
                if st == "director":
                    return 200, {}, {"code": 0, "data": {"directors": [{"id": "d1", "name": "知名导演", "movies_count": 67}]}}
                if st == "code":
                    return 200, {}, {"code": 0, "data": {"codes": [{"id": "c1", "name": "IPZZ", "videos_count": 400}]}}
                if st == "movie":
                    if "itemsonly" in q.get("q", ""):
                        return 200, {}, {"code": 0, "data": {"movies": [], "items": [avdb_movie(75, id="mi_75"), avdb_movie(76, id="mi_76")]}}
                    if "cnsub_edge" in q.get("q", ""):
                        return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(70, has_cnsub=False, hasCnsub=True), avdb_movie(71, has_cnsub="0", hasCnsub=True)]}}
                    # Fallback branch returns items instead of movies when q contains fallback marker
                    if "fallback" in q.get("q", ""):
                        return 200, {}, {"code": 0, "data": {"items": [avdb_movie(61), avdb_movie(62)]}}
                    return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(i) for i in range(50, 50 + min(int(q.get("limit", 24)), 12))]}}
            if path.endswith("/magnets"):
                return 200, {}, {"code": 0, "data": {"magnets": [
                    {"name": "IPZZ-001-C 字幕组 4K", "magnet_url": "magnet:?xt=urn:btih:aaa111", "size_bytes": 6442450944,
                     "created_at": "2025-01-05", "files_count": 3, "cnsub": 1, "hd": True},
                    {"title": "小体积版", "url": "magnet:?xt=urn:btih:bbb222", "size": "800", "sizeBytes": 838860800, "cnsub": "false", "hd": "0"},
                    {"name": "无链接磁力应过滤", "size": "1.2 GB"},
                ]}}
            if path.endswith("/comment-resources"):
                if "nores" in path:
                    return 500, {}, {"detail": "comment resources boom"}
                return 200, {}, {"code": 0, "data": {"resources": [
                    {"id": 501, "resource_type": "ed2k", "resource_url": "ed2k://|file|IPZZ-001.mp4|123|hash|/", "name": "电驴资源A",
                     "size_bytes": "1073741824", "hash": "h123", "source_label": "评论区", "hd": 1, "comment_date": "2025-01-08"},
                    {"id": "res2", "type": "magnet", "url": "magnet:?xt=urn:btih:res2", "name": "磁链资源B", "size_bytes": 0},
                    {"id": "bad", "name": "缺URL跳过"},
                ]}}
            if path.endswith("/play"):
                sid = q.get("source_id", "")
                if sid == "ps_bad":
                    return 404, {}, {"detail": "play source gone"}
                if sid == "ps_empty":
                    return 200, {}, {"code": 0, "data": {"note": "no video url here"}}
                if sid == "ps2":
                    return 200, {}, {"code": 0, "data": {"nested": [{"src": "https://cdn.example.com/stream2.m3u8"}]}}
                return 200, {}, {"code": 0, "data": {"play_url": "https://cdn.example.com/stream1.m3u8", "extra": "https://cdn.example.com/ignore.m3u8"}}
            if re.fullmatch(r"/api/v1/javdb/movies/[^/]+", path):
                mid = path.rsplit("/", 1)[-1]
                if mid == "m_psfallback":
                    return 200, {}, {"code": 0, "data": {
                        "movie": {"id": "m_psfallback", "number": "MPS-001", "title": "内外源测试", "play_sources": [{"id": "ps2", "name": "内层源"}]},
                        "play_sources": [],
                    }}
                if mid == "m_flat":
                    # flat detail with top-level fields and maker dict + string actors
                    return 200, {}, {"code": 0, "data": {
                        "id": "m_flat", "number": "ABP-991", "title": "平铺详情片", "coverUrl": "https://img.example/c.jpg",
                        "magnets_count": 0, "has_cnsub": "yes", "summary": "一句话简介",
                        "maker": {"id": "mk9", "name": "单体片商"}, "actors": ["纯名字演员", {"actor_id": "a55", "actor_name": "字段演员", "image": "https://img.example/av.jpg"}],
                        "tags": ["剧情", {"tag": "高清"}], "score": 4.3, "reviews_count": "12", "comments_count": 8,
                        "want_watch_count": 100, "watched_count": 250, "share_info": "链接: https://javdb.com/v/m_flat",
                        "play_sources": [{"id": "ps1", "name": "主源"}, {"id": "ps2"}, {"id": "ps_empty", "name": "空源"}, {"id": "ps_bad", "name": "坏源"}],
                    }}
                return 200, {}, {"code": 0, "data": {
                    "movie": {
                        "id": "m_detail", "number": "IPZZ-991", "title": "详细影片标题", "summary": "剧情梗概全文",
                        "cover_url": "https://img.example/dcover.jpg", "thumb_url": "https://img.example/dthumb.jpg",
                        "duration": 145, "magnets_count": 7, "score": "4.52", "release_date": "2025-01-11",
                        "has_cnsub": True, "publisher_name": "发行厂牌", "director_name": "导演X", "series_name": "系列Y",
                        "preview_images": [{"thumb_url": "https://img.example/p1s.jpg", "large_url": "https://img.example/p1l.jpg"}, {"large_url": "https://img.example/p2only_l.jpg"}],
                        "relative_movies": [avdb_movie(81), avdb_movie(82)],
                        "has_preview_video": 0, "has_local_subtitle": True,
                    },
                    "actors": [{"id": "a1", "name": "主演A", "avatar_url": "https://img.example/a1.jpg"}, {"id": "a2", "actor_name": "主演B"}],
                    "tags": ["中文字幕", {"name": "高清"}],
                    "maker_id": "mk1", "publisher_id": "pub1", "director_id": "dir1", "series_id": "ser1", "series_type": "1",
                    "has_preview_video": True, "preview_video_url": "https://cdn.example/preview.mp4", "can_play": "true",
                    "play_sources": [{"id": "ps1", "title": "播放源一"}, {"id": "ps2", "name": "播放源二"}],
                    "top_rankings": [{"type": "0", "period": "daily", "rank": "3", "category": "有码"}],
                    "actor_movies": [{"id": "m_am1", "number": "IPZZ-888", "title": "演员其它作品", "thumb_url": "https://img.example/am.jpg", "cover_url": "https://img.example/amc.jpg"}],
                }}
            if path == "/api/v1/javdb/lists/related":
                return 200, {}, {"code": 0, "data": {"lists": [
                    {"id": "l10", "name": "相似片单1", "description": "精选", "movies_count": 20, "views_count": "5000",
                     "collections_count": 33, "is_default": "1", "share_info": "访问 https://javdb.com/lists/l10", "created_at": "2024-12-01"},
                    {"id": "l11", "name": "相似片单2"},
                    {"id": "no_name"},
                ]}}
            if re.fullmatch(r"/api/v1/javdb/lists/[^/]+", path):
                return 200, {}, {"code": 0, "data": {
                    "list": {"id": "l10", "name": "片单详情标题", "description": "片单描述", "movies_count": 88,
                             "views_count": 12345, "collections_count": 67, "is_default": False,
                             "share_info": "https://javdb.com/lists/l10", "created_at": "2024-11-11"},
                    "is_creator": "true", "has_collected": False,
                }}
            if path == "/api/v1/javdb/users/recent_viewed":
                return 200, {}, {"code": 0, "data": {"movies": [avdb_movie(90), avdb_movie(91), avdb_movie(92)]}}
            if path == "/api/v1/javdb/account":
                return 200, {}, {"code": 0, "data": {"logged_in": "true", "username": "avdb_vip", "is_vip": 1}}
            for kind, seg in (("makers", "maker"), ("directors", "director"), ("series", "series")):
                if path.startswith(f"/api/v1/javdb/{kind}/"):
                    eid = path.rsplit("/", 1)[-1]
                    if eid == "missingname":
                        return 200, {}, {"code": 0, "data": {seg: {"id": eid}}}
                    if eid == "listdata":
                        return 200, {}, {"code": 0, "data": [1, 2]}
                    return 200, {}, {"code": 0, "data": {
                        seg: {"id": eid, "type": 2, "name": f"{kind}详情-{eid}", "videos_count": "321"},
                        "share_info": f"https://javdb.com/{kind}/{eid}", "has_collected": 1,
                    }}
            return 500, {}, {"detail": f"unhandled AVDB path {path}"}

        # ---- TMDB direct person search (only Rust uses mock baseUrl; Python hardcodes official host) ----
        if path == "/3/search/person":
            kw_name = q.get("query", "")
            if "未匹配" in kw_name:
                return 200, {}, {"page": 1, "results": []}
            # Partial name with huge popularity (50+) must lose to exact name (+1000 exact bonus).
            return 200, {}, {"page": 1, "results": [
                {"id": 9003, "name": kw_name + "外传", "original_name": "Partial", "popularity": 50.0},
                {"id": 9001, "name": kw_name, "original_name": "Exact", "popularity": 4.0, "also_known_as": ["别名"]},
                {"id": 9002, "name": "完全无关的人", "original_name": "Other", "popularity": 999.0},
            ]}

        # ---- MoviePilot ----
        if path.startswith("/api/v1/"):
            if path == "/api/v1/user/":
                if q.get("apikey") == "bad-key":
                    return 401, {}, {"success": False, "message": "bad token"}
                return 200, {}, {"success": True, "data": [{"id": 1, "username": "admin"}, {"id": 2, "username": "u2"}]}
            if path.startswith("/api/v1/recommend/") or path.startswith("/api/v1/discover/") or path.startswith("/api/v1/anilist/"):
                rows = [
                    mp_item(1),
                    mp_item(2, type="电视剧", media_source="tmdb", en_title="", hk_title="Original Title 1", tw_title="", vote_average=0, year="", first_air_date="2023-08-01"),
                    mp_item(3, media_source="douban", douban_id="35000001", tmdb_id=None, type="剧集", title="  豆瓣剧集标题  "),
                    mp_item(1),  # duplicate source:id -> dedup
                    mp_item(4, media_source="unknown_src", title="未知来源跳过"),
                    mp_item(5, title=""),
                ]
                return 200, {}, {"success": True, "data": rows}
            if path.startswith("/api/v1/media/") and path != "/api/v1/media/search":
                mid = path.rsplit("/", 1)[-1]
                is_tv = q.get("type_name") == "电视剧"
                detail = {
                    "title": f"详情电影{mid}" if not is_tv else f"详情剧集{mid}",
                    "original_title": f"Detail Original {mid}",
                    "original_name": f"Detail Name {mid}",
                    "en_title": f"EN {mid}",
                    "names": [f"又名{i}" for i in range(1, 12)],
                    "genres": [{"name": "剧情"}, "悬疑", "剧情", {"name": "犯罪"}],
                    "production_countries": [{"name": "中国大陆"}, "美国", "中国大陆"],
                    "runtime": None if is_tv else 118.9,
                    "episode_run_time": [45, 50] if is_tv else [],
                    "vote_average": "8.25",
                    "release_date": "" if is_tv else "2023-11-20",
                    "first_air_date": "2022-09-01" if is_tv else "",
                    "poster_path": f"/tmdb/poster/{mid}.jpg",
                    "overview": "  一段带空白的剧情简介  ",
                    "actors": [
                        {"id": 11, "name": "主演甲", "profile_path": "/profile/a.jpg"},
                        {"id": "12", "name": "主演乙", "images": {"medium": "https://img.example/m.jpg", "small": "https://img.example/s.jpg"}},
                        {"name": "无头像演员", "avatar": "https://img.example/av2.png"},
                        {"id": 99, "name": ""},
                    ],
                    "imdb_id": "tt998877",
                }
                return 200, {}, {"success": True, "data": detail}
            if path.startswith("/api/v1/tmdb/recommend/") or path.startswith("/api/v1/tmdb/similar/"):
                if "/similar/simfail/" in path:
                    return 500, {}, {"success": False, "message": "similar backend down"}
                tag = "rec" if "recommend" in path else "sim"
                return 200, {}, {"success": True, "data": [
                    mp_item(30, title=f"{tag}推荐1"), mp_item(31, title=f"{tag}推荐2"), mp_item(30, title=f"{tag}推荐1重复")
                ]}
            if path.startswith("/api/v1/douban/recommend/") or path.startswith("/api/v1/bangumi/recommend/") or path.startswith("/api/v1/anilist/recommend/"):
                src = "douban" if "douban" in path else ("bangumi" if "bangumi" in path else "anilist")
                idf = f"{src}_id"
                return 200, {}, {"success": True, "data": [
                    mp_item(40, media_source=src, tmdb_id=None, **{idf: "db99"}, title=f"{src}推荐片"),
                ]}
            if re.fullmatch(r"/api/v1/(tmdb|douban|bangumi|anilist)/person/[^/]+", path):
                src = path.split("/")[3]
                if src == "tmdb":
                    data = {
                        "name": "陈 同名", "original_name": "Chen Same", "profile_path": "/tmdb/actor.jpg",
                        "birthday": "1985-06-01", "deathday": "", "place_of_birth": "上海", "gender": 2,
                        "known_for_department": "Acting", "also_known_as": ["陈别名一", "陈别名二"],
                        "biography": "演员传记正文", "imdb_id": "nm123456",
                    }
                elif src == "douban":
                    pid_val = path.rsplit("/", 1)[-1]
                    if pid_val == "noname_person":
                        return 200, {}, {"success": True, "data": {"name": None}}
                    data = {
                        "name": ("未匹配豆瓣影人" if "fallback" in pid_val else "豆瓣陈同名"),
                        "profile_path": "", "images": {"large": "https://img.example/douban_l.jpg"},
                        "gender": 0,
                        "also_known_as": ["性别：男", "出生日期：1990-02-03", "出生地：北京", "IMDb编号：nm777",
                                           "更多中文名：别名甲/别名乙、别名丙", "更多外文名：NameA / NameB", "家庭成员：配偶某某",
                                           "空值：", "标签：", "普通别名"],
                    }
                elif src == "bangumi":
                    pid_val = path.rsplit("/", 1)[-1]
                    data = {"name": ("未匹配BG影人" if "fallback" in pid_val else "Bangumi影人"), "gender": "female", "known_for_department": "Directing", "avatar": "https://img.example/bg.jpg"}
                else:
                    data = {"name": "AniList影人", "gender": "NonBinary"}
                return 200, {}, {"success": True, "data": data}
            if "/person/credits/" in path:
                src = path.split("/")[3]
                pid = path.rsplit("/", 1)[-1]
                pg = int(q.get("page", "1") or "1")
                if src == "tmdb":
                    # 24 items page 1 -> hasMore True; page 2 -> 24; page 3 -> 5 -> exercise 24-item boundary too
                    if pid == "person_many" and pg == 1:
                        rows = [mp_item(100 + i) for i in range(24)]
                    elif pid == "person_many" and pg == 2:
                        rows = [mp_item(100 + i) for i in range(20, 36)]
                    elif pid == "person_many" and pg == 3:
                        rows = [mp_item(200 + i) for i in range(4)]
                    elif pid == "9001" and pg == 1:
                        rows = [mp_item(600 + i) for i in range(24)]
                    elif pid == "9001" and pg == 2:
                        rows = [mp_item(600 + i) for i in range(10, 34)]
                    elif pid == "9001" and pg == 3:
                        rows = [mp_item(700 + i) for i in range(5)]
                    else:
                        rows = [mp_item(300 + i) for i in range(8)]
                elif src == "douban":
                    rows = [mp_item(400 + i, media_source="douban", tmdb_id=None, douban_id=f"db_c_{i}", title=f"豆瓣参演{i}") for i in range(6)]
                else:
                    rows = [mp_item(500 + i, media_source="bangumi", tmdb_id=None, bangumi_id=f"bg_c_{i}", title=f"BG参演{i}") for i in range(3)]
                return 200, {}, {"success": True, "data": rows}
            if path == "/api/v1/media/search":
                title = q.get("title", "")
                if "MP_FAIL" in title:
                    return 200, {}, {"success": False, "message": "媒体搜索源暂时超时"}
                if "MP_500" in title:
                    return 500, {}, {"detail": "internal mp crash"}
                if "空结果" in title:
                    return 200, {}, {"success": True, "data": []}
                base_i = (sum(ord(c) for c in title) % 50) + 600
                return 200, {}, {"success": True, "data": [mp_item(base_i, title=f"{title} 的结果A"), mp_item(base_i + 1, title=f"{title} 的结果B"), mp_item(base_i, title=f"{title} 的重复A")]}
            if path == "/api/v1/search/title" or path.startswith("/api/v1/search/media/"):
                if q.get("keyword") == "PT_FAIL":
                    return 200, {}, {"success": False, "message": "PT站点均无响应"}
                pg = int(q.get("page", "1") or "1")
                if pg == 1:
                    rows = [
                        {"torrent_info": {"title": "Movie.Name.2024.1080p.BluRay.x264-GROUP", "site_name": "站点甲", "description": "蓝光原盘压制 " + "长" * 10, "category": "电影",
                                          "size": 5368709120, "seeders": 10, "peers": 3, "grabs": 100, "pubdate": "2024-06-01", "date_elapsed": "1个月前",
                                          "volume_factor": "普通", "downloadvolumefactor": 1, "hit_and_run": False,
                                          "labels": ["官方", "DIY"], "page_url": "https://pt1.example/t/1", "enclosure": "https://pt1.example/dl/1.torrent"},
                         "meta_info": {"season_episode": "S01", "resource_team": "GROUP", "web_source": "BluRay", "edition": "加长版", "resource_pix": "1080p", "video_encode": "x264"},
                         "media_info": {"title": "电影甲", "year": "2024", "tmdb_id": 7001}},
                        # Same normalized title on site 乙 with 免费 promo and higher seeders -> merged into first
                        {"torrent_info": {"title": "movie name 2024 1080p blu ray x264 group", "site_name": "站点乙", "size": "5368709000",
                                          "seeders": 88, "peers": 12, "grabs": 40, "volume_factor": "免费", "downloadvolumefactor": 0,
                                          "hit_and_run": True, "labels": ["DIY", "官种"], "page_url": "https://pt2.example/t/9",
                                          "description": "", "category": ""},
                         "meta_info": {}},
                        # Distinct title 2
                        {"torrent_info": {"title": "Another.Show.S02E03.2160p.WEB-DL", "site_name": "站点甲", "size": 2147483648,
                                          "seeders": "33", "peers": "5", "grabs": 12, "volume_factor": "50%", "downloadvolumefactor": 0.5,
                                          "labels": None, "page_url": "", "enclosure": "magnet:?xt=urn:btih:2222"},
                         "meta_info": {"resource_pix": "2160p"}},
                        # Missing torrent title -> skipped
                        {"torrent_info": {"site_name": "站点丙"}},
                    ]
                    return 200, {}, {"success": True, "data": rows}
                # Page 2 repeats same titles -> fresh.is_empty() stops pagination
                if pg == 2:
                    return 200, {}, {"success": True, "data": [
                        {"torrent_info": {"title": "Movie.Name.2024.1080p.BluRay.x264-GROUP", "site_name": "站点丙", "size": 1, "seeders": 999}}
                    ]}
                return 200, {}, {"success": True, "data": []}
            if path == "/api/v1/download" and method == "POST":
                b = json.loads(req["body"].decode("utf-8") or "{}")
                if (b.get("downloader") or "") == "faildl":
                    return 200, {}, {"success": False, "message": "下载器返回配额已满"}
                return 200, {}, {"success": True, "data": {"download_id": "TASK-HASH-ABCDEF"}}
            if path == "/api/v1/download" and method == "GET":
                return 200, {}, {"success": True, "data": [
                    {"hash": "AbCdEf123456", "title": "Movie.Name.2024.1080p", "state": "downloading", "progress": 0.375,
                     "size": 5368709120, "downloader": "qBittorrent", "dlspeed": "2.5 MB/s", "left_time": "8分钟"},
                    {"hash": "ffff0000", "name": "备用任务名", "state": "pausedDL", "progress": 1.0, "size": 1024},
                ]}
            # Python official TMDB lookup does not hit mock; unexpected MP path returns 500
            return 500, {}, {"success": False, "message": f"unexpected MP path {path}"}

        # ---- Shortdrama: drama-hub ----
        if path == "/api/health":
            return 200, {}, {"ok": True, "name": "聚合短剧引擎", "version": "v2.4.1"}
        if path == "/api/sources":
            return 200, {}, {"sources": [
                {"id": "hongguo", "name": "红果免费短剧", "tier": "serious", "enabled": True, "description": "全网热门爽剧"},
                {"id": "huangguoai", "name": "黄瓜剧场", "tier": "serious", "enabled": True, "content": "精选好剧内容"},
                {"id": "yeguo", "name": "夜果剧场", "tier": "private", "enabled": True},
                {"id": "disabled_hub_src", "name": "已停用源", "enabled": False},
            ]}
        if path == "/api/home":
            return 200, {}, {"sources": [{"home": HUB_HOME}]}
        if path == "/api/category":
            wd_key = q.get("tid", "")
            if wd_key == "emptycat":
                return 200, {}, {"items": [], "hasMore": False}
            items = [
                {"id": "s101", "name": "总裁的替嫁娇妻", "pic": "/covers/hub1.jpg", "remarks": "全80集", "episodeCount": 0},
                {"id": "s102", "name": "重生八零年代", "pic": f"{base}/covers/hub2.jpg", "remarks": "更新至35集", "episodeCount": 35},
                {"id": "s103", "name": "外站封面剧", "pic": "https://cdn.example.com/pic.jpg", "remarks": "共24集 已完结"},
                {"id": "s_rel", "name": "协议封面地址", "pic": "//cdn.example.com/p.jpg", "remarks": "热播中"},
                {"id": "s_neg", "name": "负数集数边界剧", "pic": "/covers/neg.jpg", "remarks": "共30集", "episodeCount": -1},
            ]
            return 200, {}, {"items": items, "hasMore": True}
        if path == "/api/search":
            wd = q.get("wd", "")
            src = q.get("source", "")
            if wd == "跨源命中" and src == "hongguo":
                return 200, {}, {"items": [], "hasMore": False}
            return 200, {}, {"items": [
                {"id": f"sr_{src}", "name": f"{wd}的搜索结果({src})", "pic": f"{base}/covers/s.jpg", "remarks": "共36集"},
            ], "hasMore": False}
        if path == "/api/detail":
            sid = q.get("id", "")
            if sid == "baddetail":
                return 200, {}, {}
        if path == "/api/hub_stream_404":
            return 404, {"Content-Type": "application/json"}, {"error": {"message": "源播放地址已失效"}}
            return 200, {}, {
                "id": sid, "name": "豪门复仇记", "pic": f"{base}/covers/detail.jpg",
                "remarks": "全2集", "desc": "豪门恩怨详细剧情描述",
                "routes": [{"episodes": [{"id": "ep1", "name": "第一集：归来"}, {"id": "ep2"}, {"name": "无ID集跳过"}]}],
            }
        if path == "/api/play":
            eid = q.get("id", "")
            if eid == "bad404":
                return 200, {}, {"url": f"{base}/api/hub_stream_404"}
            if eid == "nourl":
                return 200, {}, {"kind": "mp4"}
            if eid.startswith("mp4"):
                return 200, {}, {"url": "/media/direct_clip.mp4", "directUrl": "", "quality": "720p"}
            return 200, {}, {
                "url": f"{base}/media/hub_play.m3u8?ep={eid}",
                "directUrl": f"{base}/media/hub_play.m3u8?ep={eid}",
                "quality": "1080p", "degraded": False,
            }
        if path in ("/media/hub_play.m3u8", "/api/sub_playlist.m3u8"):
            pl = (
                "#EXTM3U\n"
                "#EXT-X-TARGETDURATION:10\n"
                '#EXT-X-KEY:METHOD=AES-128,URI="key.bin",IV=0x1234\n'
                '#EXT-X-MAP:URI="../init/hdr.mp4"\n'
                "#EXTINF:10.0,\n"
                "seg1.ts\n"
                "#EXTINF:10.0,\n"
                "./seg2.ts?foo=bar&baz=2\n"
                "#EXTINF:8.0,\n"
                f"{base}/api/cdn_seg/seg3.ts?sign=abc\n"
                "#EXTINF:8.0,\n"
                f"{base}/cdn_external/seg4.ts\n"
                "#EXTINF:8.0,\n"
                "https://external.example.com/seg5.ts\n"
                "#EXT-X-ENDLIST\n"
            )
            return 200, {"Content-Type": "application/vnd.apple.mpegurl", "Cache-Control": "public, max-age=60"}, pl

        # ---- Shortdrama: legacy plugin (leg1 defaults, leg2 partial endpoints) ----
        if path == "/v1/categories":
            return 200, {}, {"dimensions": [
                {"key": "genre", "title": "题材", "items": [{"id": "urban", "title": "都市"}, {"id": "costume", "title": "古装"}, {"id": "skip1", "title": ""}]},
                {"key": "sort", "title": "", "items": [{"id": "new", "title": "最新"}]},
                {"key": "", "items": [{"id": "x", "title": "Y"}]},
                {"key": "no_items", "items": []},
            ]}
        if path == "/v1/catalog":
            items = [
                {"id": "d1", "title": "都市龙王的逆袭", "cover": "/covers/leg_d1.jpg", "description": "赘婿逆袭爽剧", "season": 1, "episodeCount": 60},
                {"id": "d2", "title": "仙尊重生录", "cover": "https://cdn.example.com/d2.jpg", "description": "", "season": 0, "total": 40},
                {"id": "d3", "title": "甜宠日常", "cover": "", "season": "bad", "episode_count": 22},
                {"id": "d4", "title": "零集数回退总数", "cover": "/covers/d4.jpg", "season": 1, "episodeCount": 0, "total": 40},
            ]
            if q.get("category"):
                # rank fallback branch when shortdrama.ranks is not declared
                items = [dict(it, title=f"{it['title']}[{q['category']}]") for it in items]
            return 200, {}, {"items": items, "hasMore": False, "next_page": 5}
        if path == "/v1/search":
            return 200, {}, {"items": [
                {"id": "ds1", "title": f"{q.get('q', '')} 短剧结果", "cover": "/covers/s1.jpg", "description": "搜索结果简介", "episodeCount": 12},
                {"id": "ds2", "title": "第二条结果", "cover": "/covers/s2.jpg"},
            ], "hasMore": True}
        if path == "/v1/rankings":
            if "page" in q:
                return 200, {}, {"items": [
                    {"id": "rk1", "title": "榜单剧一", "cover": "/covers/rk1.jpg", "episodeCount": 50},
                ], "hasMore": False}
            return 200, {}, {"groups": [
                {"id": "g1", "title": "官方榜", "ranks": [
                    {"id": "hot", "title": "人气榜", "filters": [{"title": "年份", "items": [{"id": "2025", "title": "2025"}, {"id": "2024", "title": "2024"}]}]},
                    {"id": "new", "title": "新剧榜", "filters": []},
                ]},
            ]}
        if path == "/no_cat/v1/catalog":
            return 200, {}, {"items": [{"id": "nc1", "title": "无分类插件目录剧", "episodeCount": 10}]}
        if path == "/no_cat/v1/categories":
            return 404, {}, {"error": {"message": "categories unsupported"}}
        if path == "/custom/search":
            return 200, {}, {"items": [{"id": "cs1", "title": "别名搜索命中", "cover": "/covers/cs1.jpg", "episodeCount": 18}], "hasMore": False}
        if path == "/custom/catalog":
            return 200, {}, {"items": [{"id": "cc1", "title": "别名目录命中", "cover": "/covers/cc1.jpg", "episodeCount": 25}], "nextPage": 2}
        if path == "/custom/categories":
            return 200, {}, {"dimensions": [{"key": "ck", "title": "别名分类", "items": [{"id": "ci", "title": "别名项"}]}]}
        if re.fullmatch(r"/v1/series/[^/]+", path):
            if path.endswith("/badlist"):
                return 200, {}, []
            return 200, {}, {
                "id": "d1", "title": "都市龙王的逆袭", "cover": "/covers/leg_d1.jpg", "description": "龙王归来", "season": 1,
                "episodeCount": 0, "finished": False,
                "episodes": [
                    {"id": "ep1", "title": "第1集", "episode": 1, "duration": "95", "disabled": False},
                    {"id": "ep2", "title": "第2集", "episode": 0, "duration": 102},
                    {"id": "ep3", "title": "番外", "episode": "abc"},
                ],
                "seasons": [{"id": "sea1", "title": "第一季", "episodeCount": 30}, {"id": "sea2", "title": "第二季", "episodeCount": 20}],
            }
        if re.fullmatch(r"/v1/episodes/[^/]+/stream", path):
            eid = path.split("/")[-2]
            if q.get("json") == "1":
                if eid == "ep_hls":
                    return 200, {"Content-Type": "application/json"}, {"url": f"{base}/cdn/play.m3u8"}
                if eid == "ep_probe302":
                    return 302, {"Location": f"{base}/cdn/probe_redirect.m3u8"}, b""
                if eid == "ep_probed":
                    return 200, {"Content-Type": "text/plain"}, "#EXTM3U\n"
                return 200, {"Content-Type": "application/json"}, {"url": f"{base}/cdn/play.mp4"}
            if eid == "ep_404":
                return 404, {"Content-Type": "application/json"}, {"error": "not found"}
            if eid == "ep_empty":
                return 200, {"Content-Type": "video/mp4"}, b""
            if eid == "ep_json":
                return 200, {"Content-Type": "application/json"}, {"code": 1, "msg": "decrypt failed"}
            if eid == "ep_302":
                return 302, {"Location": f"{base}/cdn/after302.mp4"}, b""
            if eid in ("ep_mp4", "ep_range"):
                data = b"\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09VIDEO-PAYLOAD-END"
                if "range" in req["headers"]:
                    return 206, {"Content-Type": "video/mp4", "Content-Range": "bytes 0-9/24", "Accept-Ranges": "bytes"}, data[:10]
                return 200, {"Content-Type": "video/mp4"}, data
            # default HLS stream without PLAYLIST-TYPE served as text/plain
            pl = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\npart1.ts\n#EXTINF:6,\npart2.ts\n#EXT-X-ENDLIST\n"
            return 200, {"Content-Type": "text/plain"}, pl
        if path == "/cdn/after302.mp4":
            return 200, {"Content-Type": "video/mp4"}, b"REDIRECTED-MP4-BYTES"

        # ---- Generic service media / covers / error boundaries ----
        if path.startswith("/covers/") or path == "/covers/drama_hub_logo.png" or path.startswith("/brand/drama/"):
            return 200, {"Content-Type": "image/jpeg"}, b"\xff\xd8\xff\xe0COVERS-IMAGE-BYTES"
        if path == "/covers/missing.jpg":
            return 404, {}, {"err": "no"}
        if path == "/covers/plain.txt":
            return 200, {"Content-Type": "text/plain"}, "plain-text-asset"
        return 200, {}, {"ok": True}

    # Note: /covers/missing.jpg must precede generic prefix match -> handled inside by ordering above
    mock.handler = handler


# Fix prefix ordering by wrapping handler for specific missing cover path
_orig_setup_mock_routes = setup_mock_routes


def build_services(mock_base: str) -> list[dict[str, Any]]:
    return [
        {
            "id": "drama-hub", "name": "聚合短剧", "category": "source", "section": "general",
            "api_base": mock_base, "source_kind": "shortdrama", "protocol": "drama-hub", "enabled": True,
        },
        {
            "id": "leg1", "name": "传统插件一号", "category": "source", "source_kind": "shortdrama",
            "api_base": mock_base, "enabled": True,
            "ui": {"shortdrama": {"logo": "/brand/logo-leg1.png", "tagline": "好剧天天看"}, "theme": "warm"},
        },
        {
            "id": "leg2", "name": "传统插件二号", "category": "source", "source_kind": "shortdrama",
            "api_base": mock_base, "enabled": True,
            "endpoints": {"shortdrama.catalog": {"path": "/v1/catalog", "method": "GET"}},
        },
        {
            "id": "leg_off", "name": "停用插件", "category": "source", "source_kind": "shortdrama",
            "api_base": mock_base, "enabled": False,
        },
        {
            "id": "dead_svc", "name": "不可达服务", "category": "other",
            "api_base": "http://127.0.0.1:1", "enabled": True,
        },
        {
            "id": "leg_cat404", "name": "无分类端点插件", "category": "source", "source_kind": "shortdrama",
            "api_base": mock_base + "/no_cat", "enabled": True,
        },
        {
            "id": "leg_alias", "name": "别名能力插件", "category": "source", "source_kind": "shortdrama",
            "api_base": mock_base, "enabled": True,
            "endpoints": {
                "video.search": "/custom/search",
                "studio.catalog": "/custom/catalog",
                "shortdrama.categories": "/custom/categories",
            },
        },
    ]


# Patch missing-cover route precedence cleanly
def install_mock(mock: RichMock) -> None:
    setup_mock_routes(mock)
    base_handler = mock.handler

    def wrapped(req: dict[str, Any]) -> Any:
        if req["path"] == "/covers/missing.jpg":
            return 404, {}, {"err": "missing cover"}
        if req["path"] == "/covers/plain.txt":
            return 200, {"Content-Type": "text/plain"}, "plain-text-asset"
        return base_handler(req)

    mock.handler = wrapped


# ---------------------------------------------------------------------------
# Deep diff helpers
# ---------------------------------------------------------------------------

def first_diffs(a: Any, b: Any, path: str = "$", out: list[str] | None = None, limit: int = 4) -> list[str]:
    if out is None:
        out = []
    if len(out) >= limit:
        return out
    if type(a) is not type(b):
        # bool is subclass of int: type check already separates bool/int; int vs float equal values ok
        if isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool) and not isinstance(b, bool) and a == b:
            return out
        out.append(f"{path}: type {type(a).__name__} ({a!r}) != {type(b).__name__} ({b!r})")
        return out
    if isinstance(a, dict):
        ka, kb = set(a.keys()), set(b.keys())
        for k in sorted(ka - kb):
            out.append(f"{path}.{k}: only in python -> {a[k]!r}"[:300])
            if len(out) >= limit:
                return out
        for k in sorted(kb - ka):
            out.append(f"{path}.{k}: only in rust -> {b[k]!r}"[:300])
            if len(out) >= limit:
                return out
        for k in sorted(ka & kb):
            first_diffs(a[k], b[k], f"{path}.{k}", out, limit)
            if len(out) >= limit:
                return out
    elif isinstance(a, list):
        if len(a) != len(b):
            out.append(f"{path}: list len {len(a)} != {len(b)}")
        for i, (x, y) in enumerate(zip(a, b)):
            first_diffs(x, y, f"{path}[{i}]", out, limit)
            if len(out) >= limit:
                break
    else:
        if a != b:
            out.append(f"{path}: {a!r} != {b!r}"[:400])
    return out


TOKEN_RE = re.compile(r"(\?token=|&token=)([^&\s\"']+)")


def tokens_equivalent(a: str, b: str) -> bool:
    pa = a.split(".")
    pb = b.split(".")
    if len(pa) != 3 or len(pb) != 3:
        return False
    uid_a, exp_a, sig_a = pa
    uid_b, exp_b, sig_b = pb
    if uid_a != uid_b or not exp_a.isdigit() or not exp_b.isdigit():
        return False
    if abs(int(exp_a) - int(exp_b)) > 3:
        return False
    for exp_t, sig_t in ((exp_a, sig_a), (exp_b, sig_b)):
        payload = f"{uid_a}.{exp_t}".encode("utf-8")
        want = hmac.new(STREAM_KEY, payload, hashlib.sha256).hexdigest()
        if not hmac.compare_digest(sig_t, want):
            return False
    return True


def norm_token_strings(val: str, other: str) -> str:
    """Replace tokens that only differ due to 1-3s clock rollover with placeholder; validate HMAC first."""
    ma = TOKEN_RE.search(val)
    mb = TOKEN_RE.search(other)
    if not ma or not mb:
        return val
    ta = urllib.parse.unquote_plus(ma.group(2))
    tb = urllib.parse.unquote_plus(mb.group(2))
    if ta == tb or not tokens_equivalent(ta, tb):
        return val
    return TOKEN_RE.sub(lambda m: m.group(1) + "<ROLLOVER_TOKEN>", val)


def align_tokens(a: Any, b: Any) -> tuple[Any, Any]:
    if isinstance(a, str) and isinstance(b, str) and "token=" in a and "token=" in b:
        na, nb = norm_token_strings(a, b), norm_token_strings(b, a)
        return na, nb
    if isinstance(a, dict) and isinstance(b, dict):
        ra, rb = {}, {}
        for k in a.keys() | b.keys():
            xa, xb = align_tokens(a.get(k), b.get(k)) if k in a and k in b else (a.get(k), b.get(k))
            ra[k], rb[k] = xa, xb
        return ra, rb
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        pairs = [align_tokens(x, y) for x, y in zip(a, b)]
        return [p[0] for p in pairs], [p[1] for p in pairs]
    return a, b


def m3u8_with_aligned_tokens(text_a: str, text_b: str) -> tuple[str, str]:
    # Only normalize if all differing token params are valid clock-rollover equivalents
    return norm_token_strings(text_a, text_b), norm_token_strings(text_b, text_a)


HDR_KEYS = ("content-type", "cache-control", "x-accel-buffering", "content-range", "accept-ranges", "content-disposition")


def selected_hdrs(h: dict[str, str]) -> dict[str, str]:
    return {k: h[k] for k in HDR_KEYS if k in h}


def req_signature(rec: dict[str, Any]) -> tuple[Any, ...]:
    body_key = None
    if rec["body"]:
        try:
            body_key = json.dumps(json.loads(rec["body"].decode("utf-8")), sort_keys=True, ensure_ascii=False)
        except Exception:
            body_key = rec["body"].decode("utf-8", "replace")
    return (
        rec["method"],
        rec["path"],
        tuple(sorted(rec["qmulti"])),
        body_key,
    )


# Known intentional differences where Python reference hardcodes external hostnames unreachable
# in loopback-only sandbox and Rust supports local baseUrl override:
UPSTREAM_IGNORE_PATHS = {"/3/search/person"}


class RichDiffRunner:
    def __init__(self, py: ch.SandboxInstance, rs: ch.SandboxInstance, mock: RichMock, base_dir: Path) -> None:
        self.py = py
        self.rs = rs
        self.mock = mock
        self.base_dir = base_dir
        self.diffs: list[dict[str, Any]] = []
        self.whitelisted: list[dict[str, Any]] = []
        self.stats = collections.Counter()
        self.covered_routes: set[tuple[str, str]] = set()
        self.current_label = ""

    def req(self, side: str, method: str, path: str, role: str, body: Any, headers: dict[str, str] | None) -> tuple[int, dict[str, str], bytes]:
        hdrs = dict(headers or {})
        tok = {"admin": "test-admin-token", "user": "test-user-token"}.get(role, "")
        if tok and "Cookie" not in hdrs:
            hdrs["Authorization"] = f"Bearer {tok}"
        base = self.py.base_url if side == "py" else self.rs.base_url
        safe_path = urllib.parse.quote(path, safe="/%?=&+:,@!~*'()$-._")
        return ch.http_request(base, method, safe_path, headers=hdrs, body=body, timeout=30.0)

    def run(
        self,
        label: str,
        method: str,
        path: str,
        *,
        route_key: str | None = None,
        role: str = "user",
        body: Any = None,
        headers: dict[str, str] | None = None,
        kind: str = "json",
        expect_status: int | None = None,
        require_non_empty: bool = False,
        check_upstream: bool = True,
        whitelist_reason: str = "",
    ) -> tuple[int, Any, bytes]:
        self.current_label = label
        with self.mock.lock:
            n0 = len(self.mock.requests)
        s_py, h_py, b_py = self.req("py", method, path, role, body, headers)
        with self.mock.lock:
            n1 = len(self.mock.requests)
            py_up = list(self.mock.requests[n0:n1])
        s_rs, h_rs, b_rs = self.req("rs", method, path, role, body, headers)
        with self.mock.lock:
            n2 = len(self.mock.requests)
            rs_up = list(self.mock.requests[n1:n2])

        if route_key:
            self.covered_routes.add((method, route_key))
        cat = "error" if (expect_status or 200) >= 400 else ("ndjson" if kind == "ndjson" else ("m3u8" if kind == "m3u8" else ("bytes" if kind == "bytes" else "rich200")))
        self.stats[cat] += 1
        if expect_status is not None:
            cat_b = "boundary"
            self.stats[cat_b] += 1

        problems: list[str] = []
        if s_py != s_rs:
            problems.append(f"status py={s_py} rs={s_rs}")
        if expect_status is not None and (s_py != expect_status or s_rs != expect_status):
            problems.append(f"expected status {expect_status} got py={s_py} rs={s_rs}")

        hp, hr = selected_hdrs(h_py), selected_hdrs(h_rs)
        if hp != hr:
            problems.append(f"headers py={hp} rs={hr}")

        def norm_self(v: Any, prefix: str) -> Any:
            if isinstance(v, str):
                return v.replace(prefix, "<SELF>")
            if isinstance(v, list):
                return [norm_self(x, prefix) for x in v]
            if isinstance(v, dict):
                return {k: norm_self(x, prefix) for k, x in v.items()}
            return v

        parsed_py: Any = None
        if kind == "json":
            try:
                parsed_py = json.loads(b_py.decode("utf-8")) if b_py else None
            except Exception as exc:  # noqa: BLE001
                problems.append(f"py invalid json: {exc}: {b_py[:200]!r}")
            try:
                parsed_rs = json.loads(b_rs.decode("utf-8")) if b_rs else None
            except Exception as exc:  # noqa: BLE001
                problems.append(f"rs invalid json: {exc}: {b_rs[:200]!r}")
                parsed_rs = None
            if isinstance(parsed_py, (dict, list)) and isinstance(parsed_rs, (dict, list)):
                py_t, rs_t = align_tokens(
                    norm_self(parsed_py, self.py.base_url),
                    norm_self(parsed_rs, self.rs.base_url),
                )
                for d in first_diffs(py_t, rs_t):
                    problems.append("json " + d)
            if require_non_empty and s_py == 200 and not whitelist_reason:
                # Must contain non-empty array or object content
                blob = json.dumps(parsed_py, ensure_ascii=False) if parsed_py is not None else ""
                arr_lens = []

                def count_nonempty(v: Any) -> None:
                    if isinstance(v, list):
                        if v:
                            arr_lens.append(len(v))
                    if isinstance(v, dict):
                        for x in v.values():
                            count_nonempty(x)

                count_nonempty(parsed_py)
                if not arr_lens and (not isinstance(parsed_py, dict) or not parsed_py):
                    problems.append(f"case marked require_non_empty but payload looks empty: {blob[:200]}")
        elif kind in ("bytes", "m3u8"):
            if kind == "m3u8":
                ta = b_py.decode("utf-8", "replace").replace(self.py.base_url, "<SELF>")
                tb = b_rs.decode("utf-8", "replace").replace(self.rs.base_url, "<SELF>")
                ta, tb = m3u8_with_aligned_tokens(ta, tb)
                if ta != tb:
                    problems.append(f"m3u8 body differs:\nPY:\n{ta[:600]}\nRS:\n{tb[:600]}")
                if "content-length" in h_py and "content-length" in h_rs and h_py["content-length"] != h_rs["content-length"]:
                    problems.append(f"content-length py={h_py['content-length']} rs={h_rs['content-length']}")
            elif b_py != b_rs:
                problems.append(f"bytes differ len py={len(b_py)} rs={len(b_rs)}")
        elif kind == "ndjson":
            lines_py = [ln for ln in b_py.decode("utf-8").splitlines() if ln.strip()]
            lines_rs = [ln for ln in b_rs.decode("utf-8").splitlines() if ln.strip()]
            ev_py, ev_rs = [], []
            for ln in lines_py:
                try:
                    ev_py.append(json.loads(ln))
                except Exception as exc:  # noqa: BLE001
                    problems.append(f"py bad ndjson line {ln[:120]}: {exc}")
            for ln in lines_rs:
                try:
                    ev_rs.append(json.loads(ln))
                except Exception as exc:  # noqa: BLE001
                    problems.append(f"rs bad ndjson line {ln[:120]}: {exc}")
            if not ev_py or ev_py[-1].get("type") != "done":
                problems.append(f"py ndjson last event not done: {ev_py[-1] if ev_py else None}")
            if not ev_rs or ev_rs[-1].get("type") != "done":
                problems.append(f"rs ndjson last event not done: {ev_rs[-1] if ev_rs else None}")
            py_t, rs_t = align_tokens(norm_self(ev_py, self.py.base_url), norm_self(ev_rs, self.rs.base_url))
            for d in first_diffs(py_t, rs_t, "$ndjson", limit=6):
                problems.append("ndjson " + d)
            parsed_py = ev_py

        if check_upstream:
            py_c = collections.Counter(req_signature(r) for r in py_up if r["path"] not in UPSTREAM_IGNORE_PATHS)
            rs_c = collections.Counter(req_signature(r) for r in rs_up if r["path"] not in UPSTREAM_IGNORE_PATHS)
            if py_c != rs_c:
                only_py = list((py_c - rs_c).elements())[:4]
                only_rs = list((rs_c - py_c).elements())[:4]
                problems.append(f"upstream requests mismatch: only_py={only_py} only_rs={only_rs}")

        if problems:
            entry = {"label": label, "method": method, "path": path, "problems": problems}
            if whitelist_reason:
                entry["whitelist_reason"] = whitelist_reason
                self.whitelisted.append(entry)
            else:
                self.diffs.append(entry)
        return s_py, parsed_py, b_py


# ---------------------------------------------------------------------------
# Main differential scenario sequence
# ---------------------------------------------------------------------------

def execute_suite(run: RichDiffRunner, mock: RichMock) -> None:
    mp = "/api/makers"
    mpv = "/api/moviepilot"

    # ================= MAKERS (25 routes) =================
    run.run("makers rank default", "GET", f"{mp}/rank", route_key="/api/makers/rank", require_non_empty=True)
    run.run("makers rank cat1 monthly", "GET", f"{mp}/rank?category=1&period=monthly", route_key="/api/makers/rank", require_non_empty=True)
    run.run("makers rank cat3", "GET", f"{mp}/rank?category=3&period=weekly", route_key="/api/makers/rank", require_non_empty=True)
    run.run("makers rank cat4 unsupported", "GET", f"{mp}/rank?category=4&period=weekly", route_key="/api/makers/rank")
    run.run("makers rank invalid params fallback", "GET", f"{mp}/rank?category=99&period=bogus", route_key="/api/makers/rank", require_non_empty=True)
    run.run("makers rank anon 401", "GET", f"{mp}/rank", route_key="/api/makers/rank", role="anon", expect_status=401)
    run.run("makers rank 403? user ok", "GET", f"{mp}/rank", route_key="/api/makers/rank", role="user", expect_status=200)

    run.run("playback default", "GET", f"{mp}/playback", route_key="/api/makers/playback", require_non_empty=True)
    run.run("playback weekly high_score", "GET", f"{mp}/playback?period=weekly&filter_by=high_score", route_key="/api/makers/playback", require_non_empty=True)
    run.run("playback invalid fallback", "GET", f"{mp}/playback?period=yearly&filter_by=nope", route_key="/api/makers/playback", require_non_empty=True)

    run.run("latest default", "GET", f"{mp}/latest", route_key="/api/makers/latest", require_non_empty=True)
    run.run("latest cat3 release magnets", "GET", f"{mp}/latest?category=3&page=2&limit=5&sort_by=release&filter_by=magnets", route_key="/api/makers/latest", require_non_empty=True)
    run.run("latest subtitle filter", "GET", f"{mp}/latest?category=2&sort_by=bogus&filter_by=subtitle&limit=4", route_key="/api/makers/latest", require_non_empty=True)
    run.run("latest limit > 48 -> 422", "GET", f"{mp}/latest?limit=49", route_key="/api/makers/latest", expect_status=422)

    run.run("top default", "GET", f"{mp}/top", route_key="/api/makers/top", require_non_empty=True)
    run.run("top page3 limit20", "GET", f"{mp}/top?category=2&page=3&limit=20", route_key="/api/makers/top", require_non_empty=True)
    run.run("top year 2024 prefetch next page", "GET", f"{mp}/top?category=3&year=2024&page=1&limit=5", route_key="/api/makers/top", require_non_empty=True)
    run.run("top year 2007 invalid -> cat branch", "GET", f"{mp}/top?category=1&year=2007", route_key="/api/makers/top", require_non_empty=True)
    run.run("top cat4 unsupported", "GET", f"{mp}/top?category=4", route_key="/api/makers/top")

    run.run("years", "GET", f"{mp}/years", route_key="/api/makers/years", require_non_empty=True)
    run.run("recommend bare array", "GET", f"{mp}/recommend", route_key="/api/makers/recommend", require_non_empty=True)
    run.run("hot-reviews default", "GET", f"{mp}/hot-reviews", route_key="/api/makers/hot-reviews", require_non_empty=True)
    run.run("hot-reviews monthly", "GET", f"{mp}/hot-reviews?period=monthly", route_key="/api/makers/hot-reviews", require_non_empty=True)
    run.run("reviews rich", "GET", f"{mp}/reviews?movie_id=m_detail&page=2&limit=5", route_key="/api/makers/reviews", require_non_empty=True)

    run.run("actors cat1", "GET", f"{mp}/actors?category=1&page=1&limit=2", route_key="/api/makers/actors", require_non_empty=True)
    run.run("actors cat4", "GET", f"{mp}/actors?category=4", route_key="/api/makers/actors", require_non_empty=True)
    run.run("tags cat0", "GET", f"{mp}/tags?category=0", route_key="/api/makers/tags", require_non_empty=True)
    run.run("tags cat3", "GET", f"{mp}/tags?category=3", route_key="/api/makers/tags", require_non_empty=True)

    run.run("browse tag_ids multi", "GET", f"{mp}/browse?category=1&group=genre&tag_ids=g1,g2,%20g3%20&tag_id=t_fallback&page=2&limit=6", route_key="/api/makers/browse", require_non_empty=True)
    run.run("browse group main multi + main_filter override", "GET", f"{mp}/browse?category=0&group=main&tag_ids=cnsub,play&main_filter=cnsub&year=2025&month=2025-03&duration=120&sort_by=release&order_by=asc", route_key="/api/makers/browse", require_non_empty=True)
    run.run("browse group year tag_ids takes first", "GET", f"{mp}/browse?category=2&group=year&tag_ids=2023,2022&order_by=desc", route_key="/api/makers/browse", require_non_empty=True)
    run.run("browse dimensions series + maker director list publisher", "GET", f"{mp}/browse?series_id=se1&series_type=1&maker_id=mk1&director_id=dir1&list_id=l1&publisher_id=pub1&actor_id=a1&limit=3", route_key="/api/makers/browse", require_non_empty=True)
    run.run("browse series without series_type", "GET", f"{mp}/browse?series_id=se2&tag_id=g9", route_key="/api/makers/browse", require_non_empty=True)

    # Image proxy (AVDB img-proxy local mock is allowed -> real 200 binary success!)
    s, _, b = run.run("makers image png sniff", "GET", f"{mp}/image?url=https%3A%2F%2Fcover.example.com%2Fpic1.jpg", route_key="/api/makers/image", kind="bytes", expect_status=200)
    run.run("makers image webp w=300", "GET", f"{mp}/image?url=https%3A%2F%2Fcover.example.com%2Fwebp1.webp&w=300", route_key="/api/makers/image", kind="bytes", expect_status=200)
    run.run("makers image invalid scheme 400", "GET", f"{mp}/image?url=ftp%3A%2F%2Fexample.com%2Fa.jpg", route_key="/api/makers/image", expect_status=400)

    run.run("search maker", "GET", f"{mp}/search?q=IdeaPocket&type=maker", route_key="/api/makers/search", require_non_empty=True)
    run.run("search actor avatarUrl", "GET", f"{mp}/search?q=%E6%98%9F%E9%87%8E&type=actor", route_key="/api/makers/search", require_non_empty=True)
    run.run("search list", "GET", f"{mp}/search?q=%E5%90%88%E9%9B%86&type=list", route_key="/api/makers/search", require_non_empty=True)
    run.run("search director movies_count fallback", "GET", f"{mp}/search?q=%E5%AF%BC%E6%BC%94&type=director", route_key="/api/makers/search", require_non_empty=True)
    run.run("search series", "GET", f"{mp}/search?q=%E7%B3%BB%E5%88%97&type=series", route_key="/api/makers/search", require_non_empty=True)
    run.run("search code", "GET", f"{mp}/search?q=IPZZ&type=code", route_key="/api/makers/search", require_non_empty=True)
    run.run("search unknown type -> maker", "GET", f"{mp}/search?q=test&type=weird", route_key="/api/makers/search", require_non_empty=True)

    run.run("movie-search basic", "GET", f"{mp}/movie-search?q=IPZZ&page=1&limit=5", route_key="/api/makers/movie-search", require_non_empty=True)
    run.run("movie-search cnsub true", "GET", f"{mp}/movie-search?q=IPZZ&cnsub=true&movie_type=1&sort_by=release&limit=4", route_key="/api/makers/movie-search", require_non_empty=True)
    run.run("movie-search explicit filter overrides cnsub", "GET", f"{mp}/movie-search?q=IPZZ&cnsub=true&filter_by=magnets&sort_by=relevance", route_key="/api/makers/movie-search", require_non_empty=True)
    run.run("movie-search invalid filter with cnsub", "GET", f"{mp}/movie-search?q=IPZZ&cnsub=1&filter_by=bogus&movie_type=9&sort_by=bogus", route_key="/api/makers/movie-search", require_non_empty=True)

    run.run("movies maker resolved by words (not higher count subset)", "GET", f"{mp}/movies?name=IdeaPocket&page=1&limit=4", route_key="/api/makers/movies", require_non_empty=True)
    run.run("movies maker head split separator", "GET", f"{mp}/movies?name=IDEA%20POCKET%20%2F%20Sub&page=1&limit=3", route_key="/api/makers/movies", require_non_empty=True)
    run.run("movies maker unresolved -> search fallback (movie branch)", "GET", f"{mp}/movies?name=UnknownMakerXYZ&limit=4", route_key="/api/makers/movies", require_non_empty=True)

    run.run("torrents fuzzy sorted + dedup", "GET", f"{mp}/torrents?keyword=IPZZ&page=1&limit=2", route_key="/api/makers/torrents", require_non_empty=True)
    run.run("torrents exact=true filters multi-number", "GET", f"{mp}/torrents?keyword=ipzz-991&exact=true&page=1&limit=10", route_key="/api/makers/torrents", require_non_empty=True)
    run.run("torrents exact=false multi-number kept", "GET", f"{mp}/torrents?keyword=IPZZ-991&exact=false", route_key="/api/makers/torrents", require_non_empty=True)
    run.run("torrents page 2 slice", "GET", f"{mp}/torrents?keyword=IPZZ&page=2&limit=1", route_key="/api/makers/torrents")

    run.run("movie detail nested rich", "GET", f"{mp}/movie/m_detail", route_key="/api/makers/movie/{movie_id}", require_non_empty=True)
    run.run("movie detail flat + comment-resources 500 fallback", "GET", f"{mp}/movie/m_flat", route_key="/api/makers/movie/{movie_id}", require_non_empty=True)
    run.run("movie detail m_nores resources fail ok", "GET", f"{mp}/movie/m_nores", route_key="/api/makers/movie/{movie_id}", require_non_empty=True)

    run.run("play-sources rich + reasons join", "GET", f"{mp}/movie/m_flat/play-sources?number=ABP-991&title=t", route_key="/api/makers/movie/{movie_id}/play-sources")
    run.run("play-sources detail branch", "GET", f"{mp}/movie/m_detail/play-sources", route_key="/api/makers/movie/{movie_id}/play-sources")

    run.run("entity maker", "GET", f"{mp}/entity?kind=maker&id=mk1", route_key="/api/makers/entity")
    run.run("entity director", "GET", f"{mp}/entity?kind=director&id=d1", route_key="/api/makers/entity")
    run.run("entity series", "GET", f"{mp}/entity?kind=series&id=se1", route_key="/api/makers/entity")
    run.run("entity bad kind 400", "GET", f"{mp}/entity?kind=actor&id=a1", route_key="/api/makers/entity", expect_status=400)

    run.run("actor-detail", "GET", f"{mp}/actor-detail?id=a1", route_key="/api/makers/actor-detail", require_non_empty=True)
    run.run("actor-recommend", "GET", f"{mp}/actor-recommend", route_key="/api/makers/actor-recommend", require_non_empty=True)
    run.run("lists/related", "GET", f"{mp}/lists/related?movie_id=m_detail&page=1&limit=2", route_key="/api/makers/lists/related", require_non_empty=True)
    run.run("list-detail", "GET", f"{mp}/list-detail?id=l10", route_key="/api/makers/list-detail", require_non_empty=True)
    run.run("recent-viewed", "GET", f"{mp}/recent-viewed", route_key="/api/makers/recent-viewed", require_non_empty=True)
    run.run("account", "GET", f"{mp}/account", route_key="/api/makers/account")

    # ================= MOVIE PILOT (11 of 61 + settings) =================
    run.run("mp settings get", "GET", "/api/settings/moviepilot", route_key="/api/settings/moviepilot", role="user")
    run.run("mp settings put user 403", "PUT", "/api/settings/moviepilot", route_key="/api/settings/moviepilot", role="user", body={"baseUrl": mock.base_url}, expect_status=403)
    run.run("mp settings put admin saved", "PUT", "/api/settings/moviepilot", route_key="/api/settings/moviepilot", role="admin", body={"enabled": True, "baseUrl": mock.base_url + "/", "apiKey": "", "timeoutSec": 20, "note": "  note text  "}, expect_status=200)

    # ================= WEB SEARCH SETTINGS (MCP web_search config) =================
    run.run("web-search settings get", "GET", "/api/settings/web-search", route_key="/api/settings/web-search")
    run.run("web-search settings put user 403", "PUT", "/api/settings/web-search", route_key="/api/settings/web-search", role="user", body={"enabled": True, "provider": "searxng", "baseUrl": mock.base_url}, expect_status=403)
    run.run("web-search settings put admin saved", "PUT", "/api/settings/web-search", route_key="/api/settings/web-search", role="admin", body={"enabled": True, "provider": "searxng", "baseUrl": mock.base_url, "apiKey": ""}, expect_status=200)
    run.run("web-search settings get after put", "GET", "/api/settings/web-search", route_key="/api/settings/web-search")

    run.run("mp test default", "POST", f"{mpv}/test", route_key="/api/moviepilot/test", role="admin", body={}, expect_status=200)
    run.run("mp test user 403", "POST", f"{mpv}/test", route_key="/api/moviepilot/test", role="user", body={}, expect_status=403)
    run.run("mp test bad apikey probe ok:false", "POST", f"{mpv}/test", route_key="/api/moviepilot/test", role="admin", body={"baseUrl": mock.base_url, "apiKey": "bad-key"}, expect_status=200)
    run.run("mp test invalid base 400", "POST", f"{mpv}/test", route_key="/api/moviepilot/test", role="admin", body={"baseUrl": "ftp://x"}, expect_status=400)

    run.run("mp list recommend", "GET", f"{mpv}/list?path=recommend/tmdb_movies&page=2&count=12&year=2024&hack_param=1&tags=a%2Cb", route_key="/api/moviepilot/list", require_non_empty=True)
    run.run("mp list discover anilist style", "GET", f"{mpv}/list?path=%20discover/popular%20&sort=score&genre=18", route_key="/api/moviepilot/list", require_non_empty=True)
    run.run("mp list anilist prefix", "GET", f"{mpv}/list?path=anilist/trending&format=TV&season=WINTER", route_key="/api/moviepilot/list", require_non_empty=True)
    run.run("mp list forbidden path 400", "GET", f"{mpv}/list?path=media/search", route_key="/api/moviepilot/list", expect_status=400)
    run.run("mp list traversal 400", "GET", f"{mpv}/list?path=recommend/../evil", route_key="/api/moviepilot/list", expect_status=400)

    run.run("mp detail movie", "GET", f"{mpv}/detail?source=tmdb&id=777&mediaType=movie", route_key="/api/moviepilot/detail", require_non_empty=True)
    run.run("mp detail tv douban", "GET", f"{mpv}/detail?source=douban&id=db123&mediaType=tv", route_key="/api/moviepilot/detail", require_non_empty=True)
    run.run("mp detail invalid mediaType fallback movie", "GET", f"{mpv}/detail?source=bangumi&id=bg1&mediaType=anime", route_key="/api/moviepilot/detail")
    run.run("mp detail anilist", "GET", f"{mpv}/detail?source=anilist&id=55&mediaType=movie", route_key="/api/moviepilot/detail")
    run.run("mp detail bad source 400", "GET", f"{mpv}/detail?source=netflix&id=1", route_key="/api/moviepilot/detail", expect_status=400)
    run.run("mp detail seg slash 400", "GET", f"{mpv}/detail?source=tmdb&id=a%2Fb", route_key="/api/moviepilot/detail", expect_status=400)

    run.run("mp related tmdb movie", "GET", f"{mpv}/related?source=tmdb&id=777&mediaType=movie", route_key="/api/moviepilot/related", require_non_empty=True)
    run.run("mp related tmdb tv", "GET", f"{mpv}/related?source=tmdb&id=778&mediaType=tv", route_key="/api/moviepilot/related", require_non_empty=True)
    run.run("mp related douban", "GET", f"{mpv}/related?source=douban&id=db123", route_key="/api/moviepilot/related", require_non_empty=True)
    run.run("mp related bangumi", "GET", f"{mpv}/related?source=bangumi&id=bg123", route_key="/api/moviepilot/related", require_non_empty=True)
    run.run("mp related anilist", "GET", f"{mpv}/related?source=anilist&id=an123", route_key="/api/moviepilot/related", require_non_empty=True)

    # TMDB person by id
    run.run("mp person tmdb", "GET", f"{mpv}/person?source=tmdb&id=888", route_key="/api/moviepilot/person", require_non_empty=True)
    run.run("mp person themoviedb alias", "GET", f"{mpv}/person?source=themoviedb&id=889", route_key="/api/moviepilot/person")
    run.run("mp person bad source 400", "GET", f"{mpv}/person?source=imdb&id=1", route_key="/api/moviepilot/person", expect_status=400)

    # Non-TMDB person: Python hardcodes https://api.themoviedb.org (sandbox blocks non-loopback) -> falls back to MP.
    # Rust uses tmdb.baseUrl mock for /3/search/person -> returns TMDB person whereas Python falls back.
    # That is a sandbox/environment artifact of Python hardcoding official URL (documented intentional override).
    run.run("mp person douban tmdb lookup env-diff", "GET", f"{mpv}/person?source=douban&id=db_douban1", route_key="/api/moviepilot/person",
            whitelist_reason="Python hardcodes https://api.themoviedb.org blocked by loopback sandbox; Rust uses configurable tmdb.baseUrl -> mock",
            check_upstream=False)
    run.run("mp person bangumi fallback tmdb lookup env-diff", "GET", f"{mpv}/person?source=bangumi&id=bg_bangumi1", route_key="/api/moviepilot/person",
            whitelist_reason="same hardcoded api.themoviedb.org sandbox limitation", check_upstream=False)

    run.run("mp person credits tmdb page1 hasMore", "GET", f"{mpv}/person/credits?source=tmdb&id=person_many&page=1", route_key="/api/moviepilot/person/credits", require_non_empty=True)
    run.run("mp person credits tmdb page2 dedupe", "GET", f"{mpv}/person/credits?source=tmdb&id=person_many&page=2", route_key="/api/moviepilot/person/credits", require_non_empty=True)
    run.run("mp person credits tmdb page clamp >50", "GET", f"{mpv}/person/credits?source=tmdb&id=888&page=99", route_key="/api/moviepilot/person/credits", require_non_empty=True)

    # ASCII comma title (prompt example): both send full string upstream
    run.run("mp media-search ascii comma multi-title", "GET", f"{mpv}/media-search?source=tmdb&keyword={urllib.parse.quote('剧名中文,Original Title')}&page=1", route_key="/api/moviepilot/media-search", require_non_empty=True)
    run.run("mp media-search douban", "GET", f"{mpv}/media-search?source=douban&keyword=%E5%96%9C%E5%89%A7&page=2", route_key="/api/moviepilot/media-search", require_non_empty=True)
    run.run("mp media-search themoviedb alias", "GET", f"{mpv}/media-search?source=themoviedb&keyword=Action", route_key="/api/moviepilot/media-search")
    run.run("mp media-search page clamp", "GET", f"{mpv}/media-search?source=tmdb&keyword=PageClamp&page=88", route_key="/api/moviepilot/media-search")

    # PT search multi-page + cross-site merge + variants
    s, pt_py, _ = run.run("mp PT search title multi-page merge", "GET", f"{mpv}/search?keyword={urllib.parse.quote('Movie.Name 2024')}", route_key="/api/moviepilot/search", require_non_empty=True)
    run.run("mp PT search imdbid mode", "GET", f"{mpv}/search?area=imdbid&id=tt1234567&source=tmdb&mediaType=movie", route_key="/api/moviepilot/search", require_non_empty=True)
    run.run("mp PT search imdbid tv fallback area title when source empty", "GET", f"{mpv}/search?area=imdbid&id=tt123&source=&keyword=FallbackKW", route_key="/api/moviepilot/search", require_non_empty=True)
    run.run("mp PT search empty keyword 400", "GET", f"{mpv}/search?keyword=%20", route_key="/api/moviepilot/search", expect_status=400)

    # Download flow using deterministic downloadKey from PT search response
    if isinstance(pt_py, dict):
        items = pt_py.get("data", {}).get("items", [])
        if items:
            key0 = items[0]["downloadKey"]
            var_key = items[0].get("variants", [{}])[0].get("downloadKey", key0)
            run.run("mp download primary key", "POST", f"{mpv}/download", route_key="/api/moviepilot/download", body={"key": key0, "source": "tmdb", "mediaId": "7001", "mediaType": "movie", "title": "电影甲", "originalTitle": "Movie Name", "year": "2024", "posterUrl": "https://img.example/p.jpg", "downloader": "qb1", "savePath": "/dl/movies"}, expect_status=200)
            run.run("mp download variant key tv", "POST", f"{mpv}/download", route_key="/api/moviepilot/download", body={"key": var_key, "source": "douban", "mediaId": "35000", "mediaType": "tv", "title": "剧乙", "downloader": "tr"}, expect_status=200)
            run.run("mp download fail upstream success=false 400", "POST", f"{mpv}/download", route_key="/api/moviepilot/download", body={"key": key0, "title": "X", "downloader": "faildl"}, expect_status=400)
            run.run("mp download missing key 404", "POST", f"{mpv}/download", route_key="/api/moviepilot/download", body={"key": "0" * 24}, expect_status=404)
            run.run("mp download bad source still ok", "POST", f"{mpv}/download", route_key="/api/moviepilot/download", body={"key": items[1]["downloadKey"], "source": "weird", "mediaId": "x", "mediaType": "tv"}, expect_status=200)
    run.run("mp download invalid body 422", "POST", f"{mpv}/download", route_key="/api/moviepilot/download", body={"key": ""}, expect_status=422)

    run.run("mp download status by hash ci", "GET", f"{mpv}/download/status?downloadId=ABCDEF123456", route_key="/api/moviepilot/download/status")
    run.run("mp download status by title prefix", "GET", f"{mpv}/download/status?title=备用任务", route_key="/api/moviepilot/download/status")
    run.run("mp download status not found", "GET", f"{mpv}/download/status?downloadId=nope&title=nope", route_key="/api/moviepilot/download/status")

    # ================= MOREPLAY (7 routes) =================
    run.run("moreplay settings get", "GET", "/api/settings/moreplay", route_key="/api/settings/moreplay")
    run.run("moreplay settings put bare host auto http ok", "PUT", "/api/settings/moreplay", role="admin", body={"baseUrl": "localhost:1", "searchSites": []}, route_key="/api/settings/moreplay", expect_status=200)
    run.run("moreplay settings put invalid base 400", "PUT", "/api/settings/moreplay", role="admin", body={"baseUrl": "http://", "searchSites": []}, route_key="/api/settings/moreplay", expect_status=400)
    run.run("moreplay settings restore base after invalid", "PUT", "/api/settings/moreplay", role="admin", body={"baseUrl": mock.base_url, "searchSites": []}, route_key="/api/settings/moreplay", expect_status=200)
    run.run("moreplay settings put user 403", "PUT", "/api/settings/moreplay", role="user", body={"baseUrl": mock.base_url}, route_key="/api/settings/moreplay", expect_status=403)
    run.run("moreplay settings put custom order saved", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url + "/", "timeoutSec": 25, "searchSite": "mp_mid", "searchSites": ["mp_mid", "mp_fast", "mp_mid", "mp_slow", "mp_nomatch"]}, route_key="/api/settings/moreplay", expect_status=200)
    run.run("moreplay settings get after put", "GET", "/api/settings/moreplay", route_key="/api/settings/moreplay")
    # Reset searchSites to empty so default first-3 attempts used for interleaving test
    run.run("moreplay settings reset default sites", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "timeoutSec": 15, "searchSites": []}, route_key="/api/settings/moreplay", expect_status=200)

    run.run("moreplay test default", "POST", "/api/moreplay/test", role="admin", body={}, route_key="/api/moreplay/test", expect_status=200)
    run.run("moreplay test draft base", "POST", "/api/moreplay/test", role="admin", body={"baseUrl": mock.base_url + "/", "timeoutSec": 10}, route_key="/api/moreplay/test", expect_status=200)
    run.run("moreplay test user 403", "POST", "/api/moreplay/test", role="user", body={}, route_key="/api/moreplay/test", expect_status=403)

    run.run("moreplay sites filtered catalog", "GET", "/api/moreplay/sites", route_key="/api/moreplay/sites", expect_status=200, require_non_empty=True)

    _, more_streams_py, _ = run.run("moreplay streams movie default", "GET", "/api/media/moreplay/streams?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C&year=2024", route_key="/api/media/moreplay/streams", expect_status=200, require_non_empty=True)
    run.run("moreplay streams tv S01E02 episode select", "GET", "/api/media/moreplay/streams?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C&mediaType=tv&season=1&episode=2", route_key="/api/media/moreplay/streams", expect_status=200, require_non_empty=True)
    run.run("moreplay streams no match", "GET", "/api/media/moreplay/streams?title=%E6%97%A0%E5%91%BD%E4%B8%AD", route_key="/api/media/moreplay/streams", expect_status=200)

    # NDJSON live: deterministic delays, Python emits in completion order; compare exact sequence
    run.run("moreplay live ndjson movie completion order", "GET", "/api/media/moreplay/streams/live?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C&year=2024", route_key="/api/media/moreplay/streams/live", kind="ndjson")
    run.run("moreplay live ndjson tv S01E03", "GET", "/api/media/moreplay/streams/live?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C&mediaType=tv&season=1&episode=3", route_key="/api/media/moreplay/streams/live", kind="ndjson")

    # Use a cached proxy URL from the streams response to verify both sides cached the exact same key (SSRF parity 400)
    first_proxy_url = more_streams_py["streams"][0]["url"] if isinstance(more_streams_py, dict) and more_streams_py.get("streams") else "/api/media/moreplay-proxy?key=0"
    run.run("moreplay proxy cached key SSRF parity 400", "GET", first_proxy_url, route_key="/api/media/moreplay-proxy", expect_status=400)
    run.run("moreplay proxy missing key 404", "GET", "/api/media/moreplay-proxy?key=000000000000000000000000", route_key="/api/media/moreplay-proxy", expect_status=404)

    # MorePlay disabled / empty config paths (restore at end)
    run.run("moreplay settings put disabled", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": False, "baseUrl": mock.base_url}, route_key="/api/settings/moreplay")
    run.run("moreplay streams disabled reason", "GET", "/api/media/moreplay/streams?title=X", route_key="/api/media/moreplay/streams")
    run.run("moreplay live disabled ndjson", "GET", "/api/media/moreplay/streams/live?title=X", route_key="/api/media/moreplay/streams/live", kind="ndjson")
    run.run("moreplay settings put restore enabled", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "searchSite": "mp_mid", "searchSites": ["mp_mid", "mp_fast"]}, route_key="/api/settings/moreplay")
    run.run("moreplay streams custom searchSites order", "GET", "/api/media/moreplay/streams?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C", route_key="/api/media/moreplay/streams", require_non_empty=True)
    run.run("moreplay live custom searchSites tried order", "GET", "/api/media/moreplay/streams/live?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C", route_key="/api/media/moreplay/streams/live", kind="ndjson")
    run.run("moreplay settings restore default all", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "searchSites": []}, route_key="/api/settings/moreplay")

    # ================= MEDIA PROXY + SERVICES MEDIA (3 of 61) =================
    run.run("cover proxy non-http 400", "GET", "/api/media/cover-proxy?url=ftp%3A%2F%2Fexample.com%2Fa.jpg", route_key="/api/media/cover-proxy", expect_status=400)
    run.run("cover proxy loopback 400", "GET", f"/api/media/cover-proxy?url={urllib.parse.quote(mock.base_url + '/covers/hub1.jpg', safe='')}", route_key="/api/media/cover-proxy", expect_status=400)
    run.run("cover proxy localhost 400", "GET", "/api/media/cover-proxy?url=http%3A%2F%2Flocalhost%3A9%2Fa.jpg", route_key="/api/media/cover-proxy", expect_status=400)
    run.run("cover proxy 192.168 400", "GET", "/api/media/cover-proxy?url=http%3A%2F%2F192.168.1.10%2Fa.jpg&w=300", route_key="/api/media/cover-proxy", expect_status=400)
    run.run("cover proxy w out of bounds 422", "GET", "/api/media/cover-proxy?url=http%3A%2F%2Fexample.com%2Fa.jpg&w=2000", route_key="/api/media/cover-proxy", expect_status=422)

    run.run("stream proxy loopback SSRF 400", "GET", f"/api/media/stream-proxy?url={urllib.parse.quote(mock.base_url + '/cdn/after302.mp4', safe='')}", route_key="/api/media/stream-proxy", expect_status=400)
    run.run("stream proxy non-http SSRF 400", "GET", "/api/media/stream-proxy?url=ftp%3A%2F%2Fexample.com%2Fa.mp4", route_key="/api/media/stream-proxy", expect_status=400)

    run.run("service media image bytes 200", "GET", "/api/services/drama-hub/media?path=%2Fcovers%2Fhub1.jpg", route_key="/api/services/{service_id}/media", kind="bytes", expect_status=200)
    run.run("service media hub logo path from site card", "GET", "/api/services/drama-hub/media?path=%2Fbrand%2Fdrama%2Fhongguo.png", route_key="/api/services/{service_id}/media", kind="bytes", expect_status=200)
    run.run("service media text content-type", "GET", "/api/services/leg1/media?path=%2Fcovers%2Fplain.txt", route_key="/api/services/{service_id}/media", kind="bytes", expect_status=200)
    run.run("service media traversal 400", "GET", "/api/services/drama-hub/media?path=%2F..%2Fsecret", route_key="/api/services/{service_id}/media", expect_status=400)
    run.run("service media double slash 400", "GET", "/api/services/drama-hub/media?path=%2F%2Fevil.com%2Fx", route_key="/api/services/{service_id}/media", expect_status=400)
    run.run("service media missing service 404", "GET", "/api/services/no_such_service/media?path=%2Fa.jpg", route_key="/api/services/{service_id}/media", expect_status=404)
    run.run("service media upstream 404 -> 404", "GET", "/api/services/drama-hub/media?path=%2Fcovers%2Fmissing.jpg", route_key="/api/services/{service_id}/media", expect_status=404)
    run.run("service media dead upstream 503", "GET", "/api/services/dead_svc/media?path=%2Fa.jpg", route_key="/api/services/{service_id}/media", expect_status=503)

    # Whitelisted env-artifact test for non-TMDB credits (Rust tmdb.baseUrl mock returns 3-page merged credits;
    # verified in detail after run.run loop below):
    run.run(
        "mp person/credits tmdb-name exact+popularity+multipage (whitelist env-only comparison)",
        "GET", f"{mpv}/person/credits?source=douban&id=db_douban1&page=1",
        route_key="/api/moviepilot/person/credits",
        whitelist_reason="Python hardcodes https://api.themoviedb.org/3/search/person (blocked by loopback sandbox), Rust queries configured tmdb.baseUrl mock",
        check_upstream=False,
    )

    # ================= SHORTDRAMA (14 routes) =================
    sd = "/api/shortdrama"
    run.run("sd settings get", "GET", f"{sd}/settings", route_key="/api/shortdrama/settings")
    run.run("sd sites hub cards + legacy cards", "GET", f"{sd}/sites", route_key="/api/shortdrama/sites", require_non_empty=True)

    run.run("sd test admin ok", "POST", f"{sd}/test", role="admin", body={"baseUrl": mock.base_url}, route_key="/api/shortdrama/test")
    run.run("sd test empty uses saved hub", "POST", f"{sd}/test", role="admin", body={}, route_key="/api/shortdrama/test")
    run.run("sd test invalid url 400", "POST", f"{sd}/test", role="admin", body={"baseUrl": "ftp://bad"}, route_key="/api/shortdrama/test", expect_status=400)
    run.run("sd test user 403", "POST", f"{sd}/test", role="user", body={"baseUrl": mock.base_url}, route_key="/api/shortdrama/test", expect_status=403)

    # Brand logo from copied repo assets
    brand_file = sorted((REPO_ROOT / "server" / "web" / "public" / "brand" / "drama").glob("*.png"))[0].name
    run.run("sd brand png real asset", "GET", f"{sd}/brand/{brand_file}", route_key="/api/shortdrama/brand/{filename}", kind="bytes", expect_status=200)
    run.run("sd brand invalid chars 404", "GET", f"{sd}/brand/BADNAME!.png", route_key="/api/shortdrama/brand/{filename}", expect_status=404)
    run.run("sd brand wrong ext 404", "GET", f"{sd}/brand/hongguo.jpg", route_key="/api/shortdrama/brand/{filename}", expect_status=404)
    run.run("sd brand nonexistent png 404", "GET", f"{sd}/brand/nope_missing.png", route_key="/api/shortdrama/brand/{filename}", expect_status=404)

    run.run("sd global search hub first hit", "GET", f"{sd}/search?q=%E9%83%BD%E5%B8%82", route_key="/api/shortdrama/search", require_non_empty=True)
    run.run("sd global search tier private", "GET", f"{sd}/search?q=%E5%B0%8F%E4%BC%97&tier=private&page=2&limit=1", route_key="/api/shortdrama/search", require_non_empty=True)
    run.run("sd global search cross-source fallback to huangguoai", "GET", f"{sd}/search?q=%E8%B7%A8%E6%BA%90%E5%91%BD%E4%B8%AD", route_key="/api/shortdrama/search", require_non_empty=True)
    run.run("sd global search tier nonexistent falls back legacy", "GET", f"{sd}/search?q=%E4%BC%A0%E7%BB%9F&tier=nosuchtier&limit=1", route_key="/api/shortdrama/search", require_non_empty=True)

    # Hub site routes (hongguo, yeguo)
    run.run("sd hub categories", "GET", f"{sd}/hongguo/categories", route_key="/api/shortdrama/{site}/categories", require_non_empty=True)
    run.run("sd hub catalog basic + filters + tid all", "GET", f"{sd}/hongguo/catalog?tid=all&f_year=2025&f_area=cn&page=2&limit=2", route_key="/api/shortdrama/{site}/catalog", require_non_empty=True)
    run.run("sd hub catalog category alias + f_slot suffix", "GET", f"{sd}/hongguo/catalog?category=101&f_year@slot1=2024&limit=10", route_key="/api/shortdrama/{site}/catalog", require_non_empty=True)
    run.run("sd hub lists groups classes rankings filters", "GET", f"{sd}/hongguo/lists", route_key="/api/shortdrama/{site}/lists", require_non_empty=True)
    run.run("sd hub rank with f_ filters", "GET", f"{sd}/hongguo/rank?group=shelf&rank=hot&page=1&f_year=2024&limit=3", route_key="/api/shortdrama/{site}/rank", require_non_empty=True)
    run.run("sd hub rank legacy filter param reverse lookup", "GET", f"{sd}/hongguo/rank?group=shelf&rank=rise&filter=cn", route_key="/api/shortdrama/{site}/rank", require_non_empty=True)
    run.run("sd hub site search", "GET", f"{sd}/hongguo/search?q=%E9%87%8D%E7%94%9F&page=1&limit=1", route_key="/api/shortdrama/{site}/search", require_non_empty=True)
    run.run("sd hub series detail via routes episodes", "GET", f"{sd}/hongguo/series/s101", route_key="/api/shortdrama/{site}/series/{series_id}", require_non_empty=True)

    # Legacy site routes
    run.run("sd legacy categories", "GET", f"{sd}/leg1/categories", route_key="/api/shortdrama/{site}/categories", require_non_empty=True)
    run.run("sd legacy catalog custom dims passthrough", "GET", f"{sd}/leg1/catalog?page=2&limit=2&theme=%E7%94%9C%E5%AE%A0&genre=all&emptydim=", route_key="/api/shortdrama/{site}/catalog", require_non_empty=True)
    run.run("sd legacy lists ranks groups", "GET", f"{sd}/leg1/lists", route_key="/api/shortdrama/{site}/lists", require_non_empty=True)
    run.run("sd legacy2 lists default synthesized (no ranks endpoint)", "GET", f"{sd}/leg2/lists", route_key="/api/shortdrama/{site}/lists")
    run.run("sd legacy2 rank fallback to catalog", "GET", f"{sd}/leg2/rank?group=default&rank=hot&filter=x&page=1", route_key="/api/shortdrama/{site}/rank", require_non_empty=True)
    run.run("sd legacy rank with ranks endpoint", "GET", f"{sd}/leg1/rank?group=g1&rank=hot&filter=2025&page=2", route_key="/api/shortdrama/{site}/rank", require_non_empty=True)
    run.run("sd legacy site search", "GET", f"{sd}/leg1/search?q=%E9%9C%B8%E6%80%BB&page=1&limit=1", route_key="/api/shortdrama/{site}/search", require_non_empty=True)
    run.run("sd legacy series detail finished fallback", "GET", f"{sd}/leg1/series/d1", route_key="/api/shortdrama/{site}/series/{series_id}", require_non_empty=True)
    run.run("sd legacy disabled site 503", "GET", f"{sd}/leg_off/catalog", route_key="/api/shortdrama/{site}/catalog", expect_status=503)
    run.run("sd unknown site 404", "GET", f"{sd}/totally_missing/catalog", route_key="/api/shortdrama/{site}/catalog", expect_status=404)

    # Play endpoints: extract stream URLs (with signed tokens) and fetch /stream for HLS + MP4 + sub rewriting
    for label, site, ep in [
        ("hub hls", "hongguo", "ep1"),
        ("hub mp4 direct", "hongguo", "mp4_ep1"),
        ("legacy hls probe", "leg1", "ep_hls"),
        ("legacy mp4 probe", "leg1", "ep_mp4"),
        ("legacy probe 302", "leg1", "ep_probe302"),
        ("legacy probe text m3u8", "leg1", "ep_probed"),
    ]:
        st_py, info_py, _ = run.run(f"sd play {label}", "GET", f"{sd}/{site}/episodes/{ep}/play", route_key="/api/shortdrama/{site}/episodes/{episode_id}/play")
        if isinstance(info_py, dict) and isinstance(info_py.get("url"), str):
            u = urllib.parse.urlsplit(info_py["url"])
            stream_path = u.path + "?" + u.query
            if site.startswith("leg") and ep in ("ep_hls", "ep_mp4"):
                run.run(f"sd legacy stream via play token {label}", "GET", stream_path, route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream",
                        kind=("m3u8" if ep == "ep_hls" else "bytes"), expect_status=200)
            elif site == "hongguo" and ep == "ep1":
                run.run("sd hub stream m3u8 rewrite via play token", "GET", stream_path, route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream",
                        kind="m3u8", expect_status=200)
                # Also with session Bearer auth (fresh token) -> normalized by token verifier
                run.run("sd hub stream m3u8 rewrite with session auth", "GET", u.path, route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", kind="m3u8")


    # Sub playlist under hub /api/ -> valid _validate_sub; its own segments also get wrapped (nested sub URLs)
    sub_target = urllib.parse.quote(f"{mock.base_url}/api/sub_playlist.m3u8", safe="")
    run.run("sd hub stream sub= valid playlist with nested rewrite", "GET", f"{sd}/hongguo/episodes/ep1/stream?sub={sub_target}", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", kind="m3u8")
    # Stream upstream returning JSON error over hub /api/play url? Hub /api/play fixed; test sub pointing to JSON endpoint /api/health (valid prefix /api/!)
    sub_json = urllib.parse.quote(f"{mock.base_url}/api/health", safe="")
    run.run("sd hub stream sub= valid prefix but JSON body 502", "GET", f"{sd}/hongguo/episodes/ep1/stream?sub={sub_json}", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=502)
    # Hub direct mp4 stream (from play kind mp4)
    run.run("sd hub stream mp4 direct bytes", "GET", f"{sd}/hongguo/episodes/mp4_ep1/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", kind="bytes")

    run.run("sd legacy stream mp4 200", "GET", f"{sd}/leg1/episodes/ep_mp4/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", kind="bytes")
    run.run("sd legacy stream range 206", "GET", f"{sd}/leg1/episodes/ep_range/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", headers={"Range": "bytes=0-9"}, kind="bytes")
    run.run("sd legacy stream 302 follow mp4", "GET", f"{sd}/leg1/episodes/ep_302/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", kind="bytes")
    run.run("sd legacy stream m3u8 VOD normalize", "GET", f"{sd}/leg1/episodes/ep_other/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", kind="m3u8")
    run.run("sd legacy stream empty 502", "GET", f"{sd}/leg1/episodes/ep_empty/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=502)
    run.run("sd legacy stream json error 502", "GET", f"{sd}/leg1/episodes/ep_json/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=502)
    run.run("sd legacy stream upstream 404 -> 502", "GET", f"{sd}/leg1/episodes/ep_404/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=502)

    # Hub stream error boundaries and sub validation
    run.run("sd hub stream invalid sub external host 400", "GET", f"{sd}/hongguo/episodes/ep1/stream?sub={urllib.parse.quote('https://evil.example.com/api/x.m3u8', safe='')}", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=400)
    run.run("sd hub stream sub non-/api path 400", "GET", f"{sd}/hongguo/episodes/ep1/stream?sub={urllib.parse.quote(mock.base_url + '/cdn_external/x.m3u8', safe='')}", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=400)
    run.run("sd hub stream without auth or token 401", "GET", f"{sd}/hongguo/episodes/ep1/stream", role="anon", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=401)

    # Settings PUT roundtrip at very end (so subsequent cases not affected)
    run.run("sd settings put user 403", "PUT", f"{sd}/settings", role="user", body={"baseUrl": mock.base_url}, route_key="/api/shortdrama/settings", expect_status=403)
    run.run("sd settings put empty base 400", "PUT", f"{sd}/settings", role="admin", body={"baseUrl": "  "}, route_key="/api/shortdrama/settings", expect_status=400)
    run.run("sd settings put admin saved", "PUT", f"{sd}/settings", role="admin", body={"enabled": True, "baseUrl": mock.base_url + "/"}, route_key="/api/shortdrama/settings", expect_status=200)
    run.run("sd settings get after put", "GET", f"{sd}/settings", route_key="/api/shortdrama/settings")

    # Additional targeted regression cases for edge mappings
    run.run("movie-search has_cnsub falsy fallback to hasCnsub", "GET", f"{mp}/movie-search?q=cnsub_edge&limit=2", require_non_empty=True)
    run.run("play-sources empty root play_sources fallback to movie.play_sources", "GET", f"{mp}/movie/m_psfallback/play-sources")
    run.run("sd test hub health ok:false 200 -> not passed", "POST", f"{sd}/test", role="admin", body={"baseUrl": mock.base_url + "/hubbad"}, expect_status=200)
    run.run("sd test hub health non-dict json -> not passed", "POST", f"{sd}/test", role="admin", body={"baseUrl": mock.base_url + "/hubbad2"}, expect_status=200)

    # MorePlay catalog 404 with JSON sites body
    run.run("moreplay put base /mp2 for catalog test", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url + "/mp2"}, route_key="/api/settings/moreplay")
    run.run("moreplay sites bridge/catalog 404 JSON body handling", "GET", "/api/moreplay/sites", route_key="/api/moreplay/sites")
    run.run("moreplay live when all sites filtered by catalog", "GET", "/api/media/moreplay/streams/live?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C", route_key="/api/media/moreplay/streams/live", kind="ndjson")
    run.run("moreplay put restore after /mp2 test", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url}, route_key="/api/settings/moreplay")

    # Batch 2 extra edge cases
    run.run("top page10 limit25 exact 250 hasMore boundary", "GET", f"{mp}/top?page=10&limit=25", require_non_empty=True)
    run.run("top page10 limit24 below boundary", "GET", f"{mp}/top?page=10&limit=24", require_non_empty=True)
    run.run("browse duration multi takes first", "GET", f"{mp}/browse?group=duration&tag_ids=60-90,90-120&limit=2", require_non_empty=True)
    run.run("browse month multi takes first", "GET", f"{mp}/browse?group=month&tag_ids=2025-01,2025-02&limit=2", require_non_empty=True)
    run.run("movies fallback items when movies empty", "GET", f"{mp}/movies?name=%E6%9C%AA%E7%9F%A5%E7%89%87%E5%95%86itemsonly&limit=4", require_non_empty=True)
    run.run("reviews upstream 500 detail propagated", "GET", f"{mp}/reviews?movie_id=upstream500", expect_status=502)
    run.run("reviews upstream 401 fixed message", "GET", f"{mp}/reviews?movie_id=upstream401", expect_status=502)
    run.run("reviews upstream 400 message field", "GET", f"{mp}/reviews?movie_id=errmsg", expect_status=502)
    run.run("movie-search avdb 401", "GET", f"{mp}/movie-search?q=avdb401", expect_status=502)
    run.run("movie-search avdb code!=0 custom message", "GET", f"{mp}/movie-search?q=avdbcode", expect_status=502)
    run.run("entity missing name -> 404", "GET", f"{mp}/entity?kind=maker&id=missingname", expect_status=404)
    run.run("entity data list non-dict -> 404", "GET", f"{mp}/entity?kind=maker&id=listdata", expect_status=404)

    run.run("mp related similar 500 swallowed", "GET", f"{mpv}/related?source=tmdb&id=simfail", require_non_empty=True)
    run.run("mp media-search upstream success=false 502 message", "GET", f"{mpv}/media-search?source=tmdb&keyword=MP_FAIL", expect_status=502)
    run.run("mp media-search upstream HTTP 500 -> 502 fixed msg", "GET", f"{mpv}/media-search?source=tmdb&keyword=MP_500", expect_status=502)
    run.run("mp PT search page1 failure propagates 502", "GET", f"{mpv}/search?keyword=PT_FAIL", expect_status=502)

    # Non-TMDB person where TMDB search mock returns 0 results -> both strictly fall back to MP original source!
    run.run("mp person douban fallback (TMDB no match) aliases metadata split", "GET", f"{mpv}/person?source=douban&id=douban_fallback_1", route_key="/api/moviepilot/person", require_non_empty=True)
    run.run("mp person bangumi fallback (TMDB no match) female/directing", "GET", f"{mpv}/person?source=bangumi&id=bg_fallback_1", route_key="/api/moviepilot/person", require_non_empty=True)
    run.run("mp person credits douban fallback (TMDB no match)", "GET", f"{mpv}/person/credits?source=douban&id=douban_fallback_1&page=3", route_key="/api/moviepilot/person/credits", require_non_empty=True)
    run.run("mp person douban name null + no personage mapping -> 404", "GET", f"{mpv}/person?source=douban&id=noname_person", route_key="/api/moviepilot/person", expect_status=404, check_upstream=False)

    # MorePlay extra parameter & reason boundaries
    # Python caches _sites_cache in one process-global slot (so /mp2 test evicted mock_base and forces refetch),
    # Rust caches per-base (avoids refetch). Response bodies are identical; skip upstream-count equality here.
    run.run("moreplay streams tv season mismatch explicit SxxExx skipped partial", "GET", "/api/media/moreplay/streams?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C&mediaType=tv&season=2&episode=1", check_upstream=False)
    run.run("moreplay streams mediaType TV uppercase treated movie", "GET", "/api/media/moreplay/streams?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C&mediaType=TV", require_non_empty=True)
    run.run("moreplay put searchSites only nomatch", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "searchSites": ["mp_nomatch"]}, route_key="/api/settings/moreplay")
    run.run("moreplay streams nomatch reason tried list", "GET", "/api/media/moreplay/streams?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C")
    run.run("moreplay live nomatch tried list", "GET", "/api/media/moreplay/streams/live?title=%E9%9B%BE%E9%83%BD%E5%A4%9C%E8%A1%8C", route_key="/api/media/moreplay/streams/live", kind="ndjson")
    run.run("moreplay put restore searchSites empty", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "searchSites": []}, route_key="/api/settings/moreplay")

    # m3u8 URL resolution is skipped by both (only direct MP4 lines kept)
    run.run("moreplay put searchSites mp_nomatch for hls skip", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "searchSites": ["mp_nomatch"]}, route_key="/api/settings/moreplay")
    run.run("moreplay streams skips m3u8 url results", "GET", "/api/media/moreplay/streams?title=%E7%BA%AFHLS%E7%89%87")
    run.run("moreplay live skips m3u8 url results ndjson", "GET", "/api/media/moreplay/streams/live?title=%E7%BA%AFHLS%E7%89%87", route_key="/api/media/moreplay/streams/live", kind="ndjson")
    run.run("moreplay put restore default after hls skip", "PUT", "/api/settings/moreplay", role="admin", body={"enabled": True, "baseUrl": mock.base_url, "searchSites": []}, route_key="/api/settings/moreplay")

    # Shortdrama extra upstream shapes & errors
    run.run("sd sites includes alias & no_cat legacy cards", "GET", f"{sd}/sites", route_key="/api/shortdrama/sites", require_non_empty=True)
    run.run("sd legacy categories upstream 404 -> empty dimensions 200", "GET", f"{sd}/leg_cat404/categories", route_key="/api/shortdrama/{site}/categories", expect_status=200)
    run.run("sd legacy alias search via video.search", "GET", f"{sd}/leg_alias/search?q=test&page=1", route_key="/api/shortdrama/{site}/search", require_non_empty=True)
    run.run("sd legacy alias catalog via studio.catalog", "GET", f"{sd}/leg_alias/catalog", route_key="/api/shortdrama/{site}/catalog", require_non_empty=True)
    run.run("sd legacy string endpoint categories", "GET", f"{sd}/leg_alias/categories", route_key="/api/shortdrama/{site}/categories", require_non_empty=True)
    run.run("sd legacy series upstream non-dict list 502", "GET", f"{sd}/leg1/series/badlist", route_key="/api/shortdrama/{site}/series/{series_id}", expect_status=502)
    run.run("sd hub series missing id & name -> 502", "GET", f"{sd}/hongguo/series/baddetail", route_key="/api/shortdrama/{site}/series/{series_id}", expect_status=502)
    run.run("sd hub play no url -> 502", "GET", f"{sd}/hongguo/episodes/nourl/play", route_key="/api/shortdrama/{site}/episodes/{episode_id}/play", expect_status=502)
    run.run("sd hub stream upstream 404 error.message passthrough 502", "GET", f"{sd}/hongguo/episodes/bad404/stream", route_key="/api/shortdrama/{site}/episodes/{episode_id}/stream", expect_status=502)



    # Explicitly verify Rust-only TMDB-by-name branch behavior against rich mock (not in Python sandbox reach):
    st_p, _, b_p = run.req("rs", "GET", f"{mpv}/person?source=douban&id=db_extra_check", "user", None, None)
    st_c, _, b_c = run.req("rs", "GET", f"{mpv}/person/credits?source=douban&id=db_extra_check", "user", None, None)
    pj = json.loads(b_p) if b_p else {}
    cj = json.loads(b_c) if b_c else {}
    ids = [it.get("id") for it in (cj.get("data", {}) or {}).get("items", [])] if isinstance(cj.get("data"), dict) else []
    with run.mock.lock:
        pages = [r["query"].get("page") for r in run.mock.requests if r["path"] == "/api/v1/tmdb/person/credits/9001"]
    errs = []
    if not (st_p == 200 and pj.get("data", {}).get("id") == "9001" and pj.get("data", {}).get("source") == "tmdb"):
        errs.append(f"Rust TMDB exact+popularity match failed: {pj}")
    if not (st_c == 200 and cj.get("data", {}).get("page") == 1 and cj.get("data", {}).get("hasMore") is False):
        errs.append(f"Rust TMDB full credits failed: {cj}")
    if not (len(ids) == len(set(ids)) and len(ids) == 39):
        errs.append(f"Expected 39 deduped credits from 3 pages (24+10+5), got {len(ids)}: {ids}")
    if pages[-3:] != ["1", "2", "3"]:
        errs.append(f"Expected 3 credit pages fetched, got {pages}")
    if errs:
        run.diffs.append({"label": "Rust TMDB-by-name multi-page credits & exact match", "method": "GET", "path": f"{mpv}/person/credits", "problems": errs})


def ensure_binary() -> None:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = "/tmp/rexhub-target-core"
    env["CARGO_BUILD_JOBS"] = "2"
    subprocess.run(
        ["cargo", "build", "-p", "rexhub-media", "--example", "rich_diff_media_server", "--offline", "--color", "never"],
        cwd=str(RUST_WORKSPACE), env=env, check=True, timeout=600,
    )
    if not BIN_PATH.exists():
        raise FileNotFoundError(f"expected example binary not found at {BIN_PATH}")


def main() -> int:
    ensure_binary()

    base = Path(tempfile.mkdtemp(prefix="rexhub-media-rich-diff-"))
    mock = RichMock()
    install_mock(mock)
    py_inst: ch.SandboxInstance | None = None
    rs_inst: ch.SandboxInstance | None = None
    rc = 1
    try:
        pyroot = ch.prepare_python_tree(base / "pyroot")
        brand_src = REPO_ROOT / "server" / "web" / "public" / "brand" / "drama"
        shutil.copytree(brand_src, pyroot / "web" / "public" / "brand" / "drama", dirs_exist_ok=True)

        rsroot = base / "rsroot"
        rsroot.mkdir(parents=True, exist_ok=True)
        for sub in ("maps", "config"):
            shutil.copytree(REPO_ROOT / "server" / sub, rsroot / sub, dirs_exist_ok=True)
        shutil.copytree(brand_src, rsroot / "web" / "public" / "brand" / "drama", dirs_exist_ok=True)

        py_rex_data = base / "py_data" / "rexhub"
        rs_rex_data = base / "rs_data" / "rexhub"
        py_rex_data.mkdir(parents=True, exist_ok=True)
        rs_rex_data.mkdir(parents=True, exist_ok=True)
        (py_rex_data / "stream.key").write_bytes(STREAM_KEY)
        (rs_rex_data / "stream.key").write_bytes(STREAM_KEY)
        services = build_services(mock.base_url)
        (py_rex_data / "services.json").write_text(json.dumps(services, ensure_ascii=False, indent=2), encoding="utf-8")
        (rs_rex_data / "services.json").write_text(json.dumps(services, ensure_ascii=False, indent=2), encoding="utf-8")
        os.chmod(py_rex_data / "services.json", 0o600)
        os.chmod(rs_rex_data / "services.json", 0o600)

        settings = {
            "avdb": {"enabled": True, "baseUrl": mock.base_url, "apiKey": "mock-avdb-key", "timeoutSec": 15},
            "moviepilot": {"enabled": True, "baseUrl": mock.base_url, "apiKey": "mock-mp-key", "timeoutSec": 15},
            "moreplay": {"enabled": True, "baseUrl": mock.base_url, "apiKey": "", "timeoutSec": 15, "searchSite": "", "searchSites": []},
            "tmdb": {"enabled": True, "baseUrl": mock.base_url, "apiKey": "mock-tmdb-key", "timeoutSec": 15},
            "network": {"proxyEnabled": False, "proxyUrl": "", "flareEnabled": False, "flaresolverrUrl": ""},
            "resource_db": {"enabled": False, "dsn": ""},
            "bitmagnet_db": {"enabled": False, "dsn": ""},
        }
        db_py = base / "py_meta.db"
        db_rs = base / "rs_meta.db"
        ch.create_seeded_db(db_py, settings)
        shutil.copy2(db_py, db_rs)

        py_inst = ch.SandboxInstance(
            "python", pyroot, db_py, ch.make_free_port(),
            extra_env={"REXHUB_DATA_DIR": str(py_rex_data)},
        )
        # Copy binary to private temp dir so parallel cargo builds cannot replace the running inode
        local_bin = base / "rich_diff_media_server_bin"
        shutil.copy2(BIN_PATH, local_bin)
        os.chmod(local_bin, 0o755)
        rs_inst = ch.SandboxInstance(
            "rust", rsroot, db_rs, ch.make_free_port(),
            rust_bin=local_bin,
            extra_env={"REXHUB_APP_ROOT": str(rsroot), "REXHUB_DATA_DIR": str(rs_rex_data), "RUST_LOG": "warn"},
        )
        py_inst.start()
        rs_inst.start()

        runner = RichDiffRunner(py_inst, rs_inst, mock, base)
        try:
            execute_suite(runner, mock)
        except Exception as exc:  # noqa: BLE001
            import traceback
            traceback.print_exc()
            print(f"SUITE EXCEPTION (label={runner.current_label}): {type(exc).__name__}: {exc}")
            print("--- Python log tail ---")
            print(py_inst.tail_log(40))
            print("--- Rust log tail ---")
            print(rs_inst.tail_log(40))
            rc = 2
        else:
            print("\n=== Rich Media Differential Summary ===")
            print(f"Total cases: {runner.stats.total()}")
            print(f"  rich 200 non-empty cases: {runner.stats['rich200']} (require_non_empty checked)")
            print(f"  NDJSON live cases: {runner.stats['ndjson']}")
            print(f"  m3u8 playlist cases: {runner.stats['m3u8']}")
            print(f"  binary/bytes proxy cases: {runner.stats['bytes']}")
            print(f"  explicit error/boundary cases: {runner.stats['boundary']}")
            print(f"  routes covered by explicit cases: {len(runner.covered_routes)}")
            # Compare against crate_route_ownership routes
            own = json.loads((RUST_WORKSPACE / "contract" / "crate_route_ownership.json").read_text())["rexhub-media"]
            owned_set = {(x.split(" ")[0], x.split(" ")[1]) for x in own}
            missing = owned_set - runner.covered_routes
            print(f"  owned {len(owned_set)} routes missing explicit cases: {sorted(missing)}")
            print(f"Whitelisted (documented env-only) cases: {len(runner.whitelisted)}")
            print(f"Non-whitelisted diff cases: {len(runner.diffs)}")

            if runner.diffs:
                print("\n=== Differences ===")
                for i, d in enumerate(runner.diffs[:80], 1):
                    print(f"[{i}] {d['method']} {d['path']} ({d['label']})")
                    for p in d["problems"][:8]:
                        print(f"    {p}")
                rc = 1
            else:
                rc = 0
    finally:
        for inst in (py_inst, rs_inst):
            if inst is not None:
                inst.stop()
        mock.close()
        shutil.rmtree(base, ignore_errors=True)
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
