#!/usr/bin/env python3
"""Rich-mock differential audit for rexhub-search (28 /api routes).

Compares the Python reference app (isolated sandbox, loopback-only sockets) with the
standalone rexhub-search router binary (`rich_diff_search_server` example) using
rich, non-empty, deterministic local upstream mocks. Never touches real server/data
or external PG. Cleans up its temporary workspace on exit.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract_harness as ch  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[3]
SERVER_DIR = REPO_ROOT / "server"
RUST_DIR = SERVER_DIR / "rust"
TARGET_DIR = Path(os.environ.get("CARGO_TARGET_DIR", "/tmp/rexhub-target-core"))
BIN_PATH = TARGET_DIR / "debug" / "examples" / "rich_diff_search_server"

ADMIN_H = {"Authorization": "Bearer test-admin-token"}
USER_H = {"Authorization": "Bearer test-user-token"}

VOLATILE_KEYS = {
    "costMs",
    "elapsed_ms",
    "elapsedMs",
    "duration_ms",
    "tookMs",
    "timestamp",
    "checked_at",
}

MB = 1024 * 1024
GB = 1024 * MB


def sha(s: str) -> str:
    return hashlib.sha256(s.encode("utf-8")).hexdigest()


def hex40(i: int) -> str:
    return f"{(0x1000 + i) * 7919:040x}"[-40:]


# ---------------------------------------------------------------------------
# Programmable rich mock server (pure functions of method/path/query/headers/body)
# ---------------------------------------------------------------------------


class MockResp:
    def __init__(
        self,
        body: Any,
        status: int = 200,
        headers: dict[str, str] | None = None,
        delay: float = 0.0,
        raw: bool = False,
    ) -> None:
        self.body = body
        self.status = status
        self.headers = headers or {}
        self.delay = delay
        self.raw = raw


CtxFn = Callable[[dict[str, Any]], MockResp]


class RichMockServer:
    def __init__(self) -> None:
        self.routes: list[tuple[str, str, CtxFn]] = []
        self.requests: list[dict[str, Any]] = []
        self.lock = threading.Lock()
        outer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_a: Any) -> None:
                pass

            def _handle(self) -> None:
                length = int(self.headers.get("content-length") or 0)
                raw_body = self.rfile.read(length) if length else b""
                parsed = urllib.parse.urlsplit(self.path)
                qsl = urllib.parse.parse_qsl(parsed.query, keep_blank_values=True)
                qdict: dict[str, list[str]] = {}
                for k, v in qsl:
                    qdict.setdefault(k, []).append(v)
                jbody: Any = None
                if raw_body:
                    try:
                        jbody = json.loads(raw_body.decode("utf-8"))
                    except Exception:
                        jbody = None
                ctx = {
                    "method": self.command,
                    "path": parsed.path,
                    "qsl": qsl,
                    "q": qdict,
                    "q1": lambda name, default="": (qdict.get(name) or [default])[0],
                    "headers": {k.lower(): v for k, v in self.headers.items()},
                    "body": raw_body,
                    "json": jbody,
                }
                with outer.lock:
                    outer.requests.append(
                        {
                            "method": self.command,
                            "path": parsed.path,
                            "query": qsl,
                            "body": raw_body.decode("utf-8", "replace")[:2000],
                            "x_api_key": ctx["headers"].get("x-api-key", ""),
                            "authorization": ctx["headers"].get("authorization", ""),
                        }
                    )
                    routes = list(outer.routes)
                resp = None
                for method, prefix, fn in sorted(routes, key=lambda r: -len(r[1])):
                    if self.command == method and (
                        parsed.path == prefix
                        or parsed.path.startswith(prefix.rstrip("/") + "/")
                    ):
                        resp = fn(ctx)
                        break
                if resp is None:
                    resp = MockResp({"ok": False, "unmocked": parsed.path}, status=404)
                if resp.delay > 0:
                    time.sleep(resp.delay)
                if resp.raw or isinstance(resp.body, (bytes, bytearray, str)):
                    payload = (
                        resp.body.encode("utf-8")
                        if isinstance(resp.body, str)
                        else bytes(resp.body)
                    )
                    ctype = resp.headers.get("Content-Type", "application/json; charset=utf-8")
                else:
                    payload = json.dumps(resp.body, ensure_ascii=False).encode("utf-8")
                    ctype = resp.headers.get("Content-Type", "application/json")
                self.send_response(resp.status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(payload)))
                for k, v in resp.headers.items():
                    if k.lower() != "content-type":
                        self.send_header(k, v)
                self.end_headers()
                try:
                    self.wfile.write(payload)
                except (BrokenPipeError, ConnectionResetError):
                    pass

            do_GET = _handle
            do_POST = _handle
            do_PUT = _handle
            do_DELETE = _handle

        class QuietHTTPServer(ThreadingHTTPServer):
            def handle_error(self, *_args: Any) -> None:
                pass

        self.httpd = QuietHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        self.port = int(self.httpd.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}"

    def route(self, method: str, prefix: str, fn: CtxFn) -> None:
        with self.lock:
            self.routes.append((method, prefix, fn))

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=3)


# ---------------------------------------------------------------------------
# Rich upstream fixtures
# ---------------------------------------------------------------------------

POST_TIMES = [
    "2025-06-10T12:30:45Z",
    "2025-06-12T05:30:00+08:00",  # local date 12, UTC date 11 -> tests tz date formatting
    "2025-06-11 08:15:30",
    "2025-06-13T09:20:10",  # naive ISO with T separator
    "2025-06-09",
    "2025/06/08 10:00:00",
    "2025-06-07 23:59:59",
    "not-a-date",
    "",
]

DL_URLS = [
    "magnet:?xt=urn:btih:{h}&dn=av{idx}",
    "ed2k://|file|av{idx}.mp4|734003200|{ed2k}|/",
    "https://dl.example.com/file/{idx}.torrent",
]


def avdb_rows(keyword: str) -> list[dict[str, Any]]:
    rows = []
    size_cycle = [0, 50 * MB, 200 * MB, 600 * MB, 2 * GB, 6 * GB, 10485760, 1023, 1024, "734003200"]
    for i in range(64):
        size_b = size_cycle[i % len(size_cycle)]
        dl_tmpl = DL_URLS[i % 3]
        dl = dl_tmpl.format(h=hex40(i + 1), idx=i, ed2k=sha(f"ed2k-{i}")[:32])
        if i in (10, 11):
            # same title and size, different id/download -> source-internal pair dedupe in scope
            dl = f"magnet:?xt=urn:btih:{hex40(i + 1)}&dn=pair"
        rows.append(
            {
                "id": ("" if i % 17 == 5 else (10000 + i)),
                "number": f"ssis-{3000 + (i % 55):04d}" if i % 19 != 18 else "",
                "title": (
                    ""
                    if i % 23 == 7
                    else ("重复标题作品" if i in (10, 11) else f"AVDB 作品标题 {keyword[:6]} #{i}")
                ),
                "size_bytes": size_b,
                "size_mb": f"{float(size_b or 0) / MB:.2f}",
                "post_time": POST_TIMES[i % len(POST_TIMES)] or None,
                "seeders": (i * 13) % 97,
                "download_url": dl,
                "preview_image": (f"https://img.example.com/{i}.jpg" if i % 4 != 0 else ""),
                "tags": ["高清", 1080, "  中字  ", "", None],
                "free": i % 5 == 0,
                "hd": True,
                "chinese": i % 3 == 0,
            }
        )
    # duplicate id entry to exercise seen/dedupe_torrents
    rows.append(dict(rows[2], title="复制ID条目但不同标题"))
    rows.append(dict(rows[3], id=None))
    return rows


def avdb_handler(ctx: dict[str, Any]) -> MockResp:
    path = ctx["path"]
    kw = ctx["q1"]("keyword")
    key = ctx["headers"].get("x-api-key", "")
    if key == "bad-key" or path.startswith("/avdb401"):
        return MockResp({"detail": "令牌无效"}, status=401)
    if path.startswith("/avdb503"):
        return MockResp({"detail": "后端维护中"}, status=503)
    if path.startswith("/avdb500err"):
        return MockResp({"error": "err", "message": "上游故障"}, status=500)
    if path.startswith("/avdb_nonjson"):
        return MockResp("<html>not json</html>", raw=True, headers={"Content-Type": "text/html"})
    if path.startswith("/avdb_bizcode"):
        return MockResp({"code": 10086, "message": "AVDB 业务错误提示"})
    if kw == "SSIS-001":
        return MockResp({"code": 0, "message": "ok", "data": avdb_rows("probe")[:5]})
    if "AV401" in kw:
        return MockResp({"detail": "令牌过期"}, status=401)
    if "AV404" in kw:
        return MockResp({"message": "missing"}, status=404)
    if "AV500" in kw:
        return MockResp({"message": "AVDB 内部爆炸"}, status=502)
    if "AVBIZ" in kw:
        return MockResp({"code": 42, "message": "AVDB 自定义业务异常"})
    if "AVBIZNOMSG" in kw:
        return MockResp({"code": 43})
    if "AVNONJSON" in kw:
        return MockResp("this is not json", raw=True, headers={"Content-Type": "text/plain"})
    if "AVCODEFLOAT" in kw:
        return MockResp({"code": 0.0, "data": avdb_rows(kw)[:6]})
    return MockResp({"code": 0, "message": "success", "data": avdb_rows(kw)})


CS_CHANNELS = [
    ("c1", {"id": "c1", "name": "115频道A"}),
    ("c2", {"id": "c2", "name": "综合频道B"}),
    ("c4", None),  # channelInfo absent -> fallback group.id & ch.name? group.name set
]


def cs_row(ch_idx: int, page: int, i: int, kw: str) -> dict[str, Any]:
    n = ch_idx * 100 + page * 10 + i
    h = hex40(500 + n)
    magnet = f"magnet:?xt=urn:btih:{h}&dn=cs{n}"
    title = [
        f"<b>{kw[:8]}</b> 电影合集 {n} &amp; 番外&nbsp;特别篇",
        f"【中字】{kw[:6]} 第{n}部 提取码：pw{n}xy",
        f"&lt;高清&gt; 片名 &#39;quoted&#39; {n}",
        "",  # empty title
    ][i % 4]
    pub = [
        f"2025-07-{10 + (n % 15):02d} 12:30:00",
        f"2025-07-{12 + (n % 10):02d}T09:15:00",  # naive ISO with T
        "2025-08-02T05:00:00+08:00",  # tz offset
        "2025-07-05",
    ][(page + i) % 4]
    cloud_links: list[dict[str, Any]] = []
    if n % 3 != 2:
        cloud_links.append(
            {
                "cloudType": "pan115" if n % 2 == 0 else "115",
                "link": f"https://115.com/s/{ch_idx}{page}{i}?password=pw{n}&amp;pickcode=k{n}",
                "password": f"pw{n}",
            }
        )
        # duplicate URL inside same row
        cloud_links.append(
            {
                "cloudType": "pan115",
                "link": f"https://115.com/s/{ch_idx}{page}{i}?password=pw{n}&amp;pickcode=k{n}",
            }
        )
    if n % 2 == 1:
        cloud_links.append(
            {"cloudType": "quark", "link": f"https://pan.quark.cn/s/q{n}", "code": f"qc{n}"}
        )
    if i == 3:
        # link empty -> fallback url
        cloud_links.append(
            {"cloudType": "pan115", "link": "", "url": f"https://anxia.com/s/fallback{n}"}
        )
        # type fallback when cloudType empty
        cloud_links.append({"cloudType": "", "type": "alipan", "link": f"https://alipan.com/s/{n}"})
        # type inferred from URL
        cloud_links.append({"cloudType": "", "link": f"https://www.115.com/s/infer{n}?a=1&amp;b=2"})
    row: dict[str, Any] = {
        "title": title,
        "content": f"简介 <p>内容{n}</p> &amp; 备注",
        "cloudLinks": cloud_links,
        "pubDate": pub,
        "tags": ["电影", f" 标签{n} ", "<i>标签HTML</i>", ""] if n % 2 == 0 else ["x" * 3] * 0 + [f"t{j}" for j in range(10)],
    }
    if n % 4 != 1:
        row["messageId"] = f"m-{ch_idx}-{page}-{i}"
    if n % 3 != 0 or not cloud_links:
        row["magnetLink"] = magnet if n % 3 != 2 else f"magnet:?xt=urn:btih:{hex40(900 + n)}"
    # add magnet to cloudLinks too for n%9==0 to test magnet dedupe vs magnetLink
    if n % 9 == 0:
        row["cloudLinks"].append({"cloudType": "magnet", "link": magnet})
    return row


def cs_group(ch_key: str, ch_info: dict[str, Any] | None, page: int, kw: str, has_more: bool, next_id: str, count: int) -> dict[str, Any]:
    ch_idx = int(ch_key[1:])
    rows = [cs_row(ch_idx, page, i, kw) for i in range(count)]
    if ch_info is None:
        return {
            "id": ch_key,
            "name": f"回退频道{ch_key}",
            "list": rows,
            "hasMore": has_more,
            "nextMessageId": next_id,
        }
    return {
        "channelInfo": ch_info,
        "list": rows,
        "hasMore": has_more,
        "nextMessageId": next_id,
    }


def cloudsaver_search_handler(ctx: dict[str, Any]) -> MockResp:
    path = ctx["path"]
    kw = ctx["q1"]("keyword")
    cid = ctx["q1"]("channelId")
    last_mid = ctx["q1"]("lastMessageId")
    token = ctx["headers"].get("authorization", "").removeprefix("Bearer ").strip()

    if token == "stale-token":
        return MockResp({"success": False, "message": "无效的 token", "code": 40100}, status=200)
    if token == "bad-http-token":
        return MockResp({"success": False, "message": "登录已过期"}, status=401)
    if "CSHTTP401" in kw:
        return MockResp({"success": False, "message": "token 无效或过期"}, status=401)
    if "CSBIZ" in kw:
        return MockResp({"success": False, "message": "CloudSaver 业务搜索失败"})
    if "CSHTTP500" in kw:
        return MockResp({"success": False, "message": "CloudSaver 网关错误"}, status=503)
    if "CSHTTP500NOMSG" in kw:
        return MockResp({"success": False}, status=500)
    if "CSNONJSON" in kw:
        return MockResp("not-json-response", raw=True, headers={"Content-Type": "text/plain"})
    if "CSARRAY" in kw:
        return MockResp([1, 2, 3])
    if "CS400OK" in kw:
        return MockResp({"success": True, "data": [cs_group("c1", {"id": "c1", "name": "400但成功"}, 1, kw, False, "", 3)]}, status=400)
    if "CSSTR40100" in kw:
        return MockResp({"success": False, "message": "鉴权失败", "code": "40100"})
    if "CSTOKENEXP" in kw:
        return MockResp({"success": False, "message": "token 已过期"})
    if "CSSLOWBUDGET" in kw:
        return MockResp({"success": True, "data": []}, delay=26.5)

    if not cid:
        groups = []
        for key, info in CS_CHANNELS:
            # initial page sizes: c1=5, c2=4, c4=3 -> 12 rows
            cnt = {"c1": 5, "c2": 4, "c4": 3}[key]
            groups.append(cs_group(key, info, 1, kw, key != "c4", f"{key}_p2" if key != "c4" else "", cnt))
        return MockResp({"success": True, "data": groups})

    # Special duplicate-only cursor page to test added==0 break
    if "CSDUPCUR" in kw and cid and last_mid:
        info_d = next((i for k, i in CS_CHANNELS if k == cid), None)
        return MockResp({"success": True, "data": [cs_group(cid, info_d, 1, kw, True, f"{cid}_dupnext", 3)]})

    # Generic cursor pages cX_pN (N=2..6)
    import re as _re
    mcur = _re.search(r"^(c\d+)_p(\d+)$", last_mid) if (cid and last_mid) else None
    if mcur:
        page_no = int(mcur.group(2))
        cnt = {"c1": 4, "c2": 4, "c4": 3}.get(cid, 3)
        more = page_no < 5
        nxt = f"{cid}_p{page_no + 1}" if more else ""
        info = next((i for k, i in CS_CHANNELS if k == cid), None)
        return MockResp({"success": True, "data": [cs_group(cid, info, page_no, kw, more, nxt, cnt)]})

    if last_mid.endswith("_p2"):
        page_no, nxt, more, cnt = 2, last_mid.replace("_p2", "_p3"), True, {"c1": 4, "c2": 3, "c4": 2}[cid]
    elif last_mid.endswith("_p3"):
        page_no, nxt, more, cnt = 3, last_mid.replace("_p3", "_p4"), True, {"c1": 3, "c2": 3, "c4": 2}[cid]
    else:
        page_no, nxt, more, cnt = 4, "", False, 3

    info = next((i for k, i in CS_CHANNELS if k == cid), None)
    # c2 page 3 returns duplicates only? Keep c1 4 pages, others 2-3 pages.
    if cid == "c2" and page_no >= 2:
        more = False
        nxt = ""
        cnt = 3
    if cid == "c4" and page_no >= 2:
        more = False
        nxt = ""
    # Duplicate messageIds on c1_p3 to test cross-page dedupe (added may still be >0)
    grp = cs_group(cid, info, page_no, kw, more, nxt, cnt)
    if cid == "c1" and page_no == 3:
        # half duplicates of page 1 items (same messageId m-0-1-0..2) plus new ones
        dups = [cs_row(0, 1, i, kw) for i in range(2)]
        grp["list"] = dups + grp["list"][:1]
    return MockResp({"success": True, "data": [grp]})


def cs_login_handler(ctx: dict[str, Any]) -> MockResp:
    path = ctx["path"]
    body = ctx["json"] if isinstance(ctx["json"], dict) else {}
    user = body.get("username", "")
    pwd = body.get("password", "")
    if path.startswith("/cs_login500"):
        return MockResp({"success": False, "message": "登录接口内部错误"}, status=500)
    if path.startswith("/cs_loginnonjson"):
        return MockResp("login non json", raw=True, headers={"Content-Type": "text/plain"})
    if path.startswith("/cs_loginnodata"):
        return MockResp({"success": True, "data": {}})
    if user == "spacer" and pwd != " spaced-pass ":
        return MockResp({"success": False, "message": f"密码含空格未被原样提交（收到[{pwd}]）"})
    if user == "baduser" or pwd == "badpass":
        return MockResp({"success": False, "message": "账号或密码不正确"})
    if not user or not pwd:
        return MockResp({"success": False, "message": "用户名不能为空"})
    tok = "tok-" + sha(f"{user}:{pwd}")[:10]
    return MockResp({"success": True, "message": "ok", "data": {"token": tok, "expire": 3600}})


def p2p_search_handler(ctx: dict[str, Any]) -> MockResp:
    q = ctx["q1"]("q")
    if "P2PHTTP500" in q:
        return MockResp({"error": "", "message": "P2P 索引服务异常"}, status=500)
    if "P2PERROR" in q:
        return MockResp({"error": "P2P 自定义 error 字段"}, status=502)
    if "P2PNONJSON" in q:
        return MockResp("oops", raw=True, headers={"Content-Type": "text/plain"})
    if "P2PARR" in q:
        return MockResp([1, 2, 3])
    if "P2PWRAP" in q:
        return MockResp({"ok": True, "data": [1, 2]})  # no results list -> []

    sizes = [
        50 * MB,
        100 * MB - 1,
        100 * MB,
        300 * MB,
        500 * MB - 1,
        500 * MB,
        900 * MB,
        1024 * MB - 1,
        1024 * MB,
        2 * GB,
        5 * GB - 1,
        5 * GB,
        8 * GB,
        0,
        -100,
        "209715200",
    ]
    results: list[Any] = []
    for i in range(36):
        h = sha(f"p2p-{i % 32}").upper()
        if i % 7 == 0:
            h = h.lower()  # case duplicates
        row = {
            "hash": h,
            "size": sizes[i % len(sizes)],
            "ed2k": f"ed2k://|file|p2p{i}.mkv|{(sizes[i % len(sizes)] if isinstance(sizes[i % len(sizes)], int) else 734003200)}|{sha(f'p2p-{i % 32}')[:32]}|/" if i % 5 != 4 else "",
            "filename": f"P2P 视频文件 {q[:6]} {i}.mkv" if i % 4 != 3 else "",
            "title": f"P2P 标题 {i}",
        }
        if i % 11 == 10:
            row["hash"] = ""
        results.append(row)
    results.extend([None, "not-a-dict", 123, [1]])
    return MockResp({"results": results, "took_ms": 12})


def p2p_health_handler(ctx: dict[str, Any]) -> MockResp:
    path = ctx["path"]
    if path.startswith("/p2pnotready"):
        return MockResp({"ok": False, "status": "warming"})
    if path.startswith("/p2p401"):
        return MockResp({"message": "P2P 鉴权失败"}, status=401)
    if path.startswith("/p2p500"):
        return MockResp({"error": "", "message": "P2P 健康检查异常"}, status=500)
    return MockResp({"ok": True, "service": "p2p-search", "queue": 3})


# Native CloudSaver (app/rexhub/resource_search/cloudsaver.py) — links and data shape
# is the same CloudSaver API response shape, filtered to 115/magnet and deduped by title.
def native_cs_search_handler(ctx: dict[str, Any]) -> MockResp:
    path = ctx["path"]
    base_prefix = path[: -len("/api/search")]
    kw = ctx["q1"]("keyword")
    cid = ctx["q1"]("channelId")
    last_mid = ctx["q1"]("lastMessageId")
    if "CSNativeAuth" in kw and ctx["headers"].get("authorization") == "Bearer wrong-native-key":
        return MockResp({"message": "invalid api key"}, status=401)
    auth_hdr = ctx["headers"].get("authorization", "")
    if auth_hdr == "Bearer force-jwt-401":
        return MockResp({"message": "JWT 令牌已失效", "code": 40100}, status=401)
    if auth_hdr == "Bearer force-jwt-401-empty":
        return MockResp({"message": ""}, status=401)
    if auth_hdr == "Bearer force-login-bad" :
        pass
    if "CSNativeBadCode" in kw:
        return MockResp({"code": 5001, "message": "原生接口业务码失败", "data": []})

    shared_magnet = f"magnet:?xt=urn:btih:{hex40(777)}&dn=shared"
    shared_magnet2 = f"magnet:?xt=urn:btih:{hex40(778)}&dn=shared2"

    def make_group(gid: str, page: int, n: int, has_more: bool, nxt: str) -> dict[str, Any]:
        rows = []
        for i in range(n):
            idx = page * 20 + i
            title = [
                f"原生 {kw[:6]} 共享磁力片 {idx % 3} 解压密码: pass{idx}",
                f"原生 {kw[:6]} 网盘资源 {gid}-{idx}（附密码：pwd{idx}）",
                f"&mdash;原生片名&hellip;{gid}-{idx}&copy; 2025",
            ][i % 3]
            links: list[dict[str, Any]] = []
            if i % 4 == 1:
                links.append({"cloudType": "quark", "link": f"https://pan.quark.cn/s/skip{idx}"})
                # only magnet below survives
            elif i % 4 == 2:
                # link_password priority & blank skip tests: pwd first in URL, password later
                links.append(
                    {
                        "cloudType": "115",
                        "link": f"https://115.com/s/u{gid}{idx}?pwd=firstpwd&password=mainpwd&code=thirdcode",
                    }
                )
                links.append(
                    {
                        "cloudType": "pan115",
                        "link": f"https://115.com/s/v{gid}{idx}?password=&pwd=nonblank{idx}",
                    }
                )
            else:
                links.append(
                    {
                        "cloudType": "pan115",
                        "link": f"https://115.com/s/p{gid}{idx}?code=c{idx}&amp;x=1",
                    }
                )
            row = {
                "title": title,
                "cloudLinks": links,
                "pubDate": f"2025-09-{10 + (idx % 15):02d} 10:00:00",
                "messageId": f"n-{gid}-{page}-{i}",
            }
            if i % 4 == 1 or (gid == "g2" and i == 0):
                row["magnetLink"] = shared_magnet if idx % 2 == 0 else shared_magnet2
            elif i % 5 == 4:
                row["magnetLink"] = f"magnet:?xt=urn:btih:{hex40(3000 + idx)}"
            rows.append(row)
        grp: dict[str, Any] = {"list": rows, "hasMore": has_more, "nextMessageId": nxt}
        if gid == "g1":
            grp["channelInfo"] = {"id": "g1", "name": "原生一组"}
        else:
            grp["id"] = "g2"
        return grp

    if not cid:
        return MockResp(
            {
                "code": 0,
                "data": [
                    make_group("g1", 1, 6, True, "g1_n2"),
                    make_group("g2", 1, 5, True, "g2_n2"),
                ],
            }
        )
    if last_mid.endswith("_n2"):
        return MockResp({"code": 0, "data": [make_group(cid, 2, 6, True, f"{cid}_n3")]})
    return MockResp({"code": 200, "data": [make_group(cid, 3, 4, False, "")]})


def native_cs_login_handler(ctx: dict[str, Any]) -> MockResp:
    if ctx["path"].startswith("/cs_nlogin401"):
        return MockResp({"message": "账号锁定"}, status=401)
    if ctx["path"].startswith("/cs_nlogin500"):
        return MockResp({"message": "登录服务器错误"}, status=500)
    return MockResp({"success": True, "data": {"token": "native-login-tok-9"}})


# ---------------------------------------------------------------------------
# Instance management
# ---------------------------------------------------------------------------


class Instances:
    def __init__(self, base: Path, mock: RichMockServer, settings_override: dict[str, Any] | None = None) -> None:
        self.base = base
        self.mock = mock
        settings = ch.seed_settings(type("M", (), {"base_url": mock.base_url})())
        settings["avdb"] = {"enabled": True, "baseUrl": f"{mock.base_url}/avdb", "apiKey": "mock-avdb-key", "timeoutSec": 15.0, "note": "初始AVDB备注"}
        settings["cloudsaver"] = {
            "enabled": True,
            "baseUrl": f"{mock.base_url}/cs",
            "username": "csadmin",
            "password": "cssecret",
            "timeoutSec": 30.0,
            "note": "初始CS备注",
            "token": "",
        }
        settings["p2psearch"] = {"enabled": True, "baseUrl": f"{mock.base_url}/p2p", "apiKey": "mock-p2p-key", "timeoutSec": 30.0, "note": "P2P备注"}
        settings["resource_db"] = {"enabled": False, "dsn": ""}
        settings["bitmagnet_db"] = {"enabled": False, "dsn": ""}
        if settings_override:
            for k, v in settings_override.items():
                if isinstance(v, dict) and isinstance(settings.get(k), dict):
                    merged = dict(settings[k])
                    merged.update(v)
                    settings[k] = merged
                else:
                    settings[k] = v

        pyroot = ch.prepare_python_tree(base / "py")
        rsroot = base / "rs"
        rsroot.mkdir(parents=True, exist_ok=True)
        self.pyroot = pyroot
        self.rsroot = rsroot
        self.db_py = base / "py.db"
        self.db_rs = base / "rs.db"
        ch.create_seeded_db(self.db_py, settings)
        shutil.copy2(self.db_py, self.db_rs)

        for r in (pyroot, rsroot):
            kd = r / "data" / "rexhub"
            kd.mkdir(parents=True, exist_ok=True)
            services = build_native_services(mock.base_url)
            (kd / "services.json").write_text(json.dumps(services, ensure_ascii=False, indent=2), encoding="utf-8")

        self.inst_py = ch.SandboxInstance("python", pyroot, self.db_py, ch.make_free_port())
        self.inst_rs = ch.SandboxInstance(
            "rust",
            rsroot,
            self.db_rs,
            ch.make_free_port(),
            rust_bin=BIN_PATH,
            extra_env={"REXHUB_DISABLE_SANDBOX_EXEC": "1", "RUST_LOG": "warn"},
        )

    def start(self) -> None:
        self.inst_py.start()
        self.inst_rs.start()

    def stop(self) -> None:
        self.inst_rs.stop()
        self.inst_py.stop()


def build_native_services(mock_base: str) -> list[dict[str, Any]]:
    return [
        {
            "id": "cs-alpha",
            "name": "CloudSaver 主力网盘源",
            "category": "source",
            "notes": "主搜索源",
            "url": f"{mock_base}/cs_native1",
            "api_key": "native-api-key-1",
        },
        {
            "id": "cs-beta",
            "name": "备用 CloudSaver 源",
            "category": "api",
            "database": "cloudsaver",
            "notes": "",
            "url": f"{mock_base}/cs_native2",
            "username": "nativeuser",
            "password": "nativepass",
        },
        {
            "id": "cs-nocred",
            "name": "缺凭据 CloudSaver",
            "category": "other",
            "database": "cloudsaver",
            "url": f"{mock_base}/cs_native3",
        },
        {
            "id": "cs-emptyurl",
            "name": "无地址 CloudSaver",
            "category": "indexer",
            "notes": "cloudsaver",
        },
        {
            "id": "cs-jwtbad",
            "name": "JWT失效源",
            "category": "source",
            "notes": "cloudsaver jwt",
            "url": f"{mock_base}/cs_native1",
            "api_key": "force-jwt-401",
        },
        {
            "id": "cs-jwtempty",
            "name": "JWT空消息源",
            "category": "source",
            "notes": "cloudsaver jwt",
            "url": f"{mock_base}/cs_native1",
            "api_key": "force-jwt-401-empty",
        },
        {
            "id": "cs-login401",
            "name": "账密401源",
            "category": "database",
            "database": "cloudsaver",
            "url": f"{mock_base}/cs_nlogin401",
            "username": "u",
            "password": "p",
        },
        {
            "id": "cs-login500",
            "name": "账密500源",
            "category": "database",
            "database": "cloudsaver",
            "url": f"{mock_base}/cs_nlogin500",
            "username": "u",
            "password": "p",
        },
        {
            "id": "plain-web",
            "name": "普通网页服务",
            "category": "media",
            "notes": "不参与搜索",
            "url": f"{mock_base}/unused",
        },
    ]


def setup_routes(mock: RichMockServer) -> None:
    mock.route("GET", "/api/v1/articles/torrents", lambda c: MockResp(404))  # not used; avdb base has prefix
    for p in ("/avdb", "/avdb401", "/avdb503", "/avdb500err", "/avdb_nonjson", "/avdb_bizcode"):
        mock.route("GET", f"{p}/api/v1/articles/torrents", avdb_handler)
    for p in ("/cs", "/cs_login500", "/cs_loginnonjson", "/cs_loginnodata"):
        mock.route("POST", f"{p}/api/user/login", cs_login_handler)
        mock.route("GET", f"{p}/api/search", cloudsaver_search_handler)
    mock.route("GET", "/p2p/health", p2p_health_handler)
    mock.route("GET", "/p2p/api/search", p2p_search_handler)
    for p in ("/p2pnotready", "/p2p401", "/p2p500"):
        mock.route("GET", f"{p}/health", p2p_health_handler)
    for p in ("/cs_native1", "/cs_native2", "/cs_native3", "/cs_nlogin401", "/cs_nlogin500"):
        mock.route("GET", f"{p}/api/search", native_cs_search_handler)
        mock.route("POST", f"{p}/api/user/login", native_cs_login_handler)


# ---------------------------------------------------------------------------
# Normalization & comparison
# ---------------------------------------------------------------------------

def normalize(val: Any, inst_root: Path, meta_db: Path, key_hint: str = "") -> Any:
    if isinstance(val, dict):
        out = {}
        for k, v in val.items():
            if k in VOLATILE_KEYS:
                out[k] = "<VOLATILE>"
            else:
                out[k] = normalize(v, inst_root, meta_db, k)
        return out
    if isinstance(val, list):
        return [normalize(x, inst_root, meta_db, key_hint) for x in val]
    if isinstance(val, str):
        for p in sorted({str(inst_root), str(inst_root.resolve())}, key=len, reverse=True):
            val = val.replace(p, "<ROOT>")
        for p in sorted({str(meta_db), str(meta_db.resolve())}, key=len, reverse=True):
            val = val.replace(p, "<META_DB>")
        return val
    return val


def compare_resp(
    name: str,
    category: str,
    r1: tuple[int, dict[str, str], bytes],
    r2: tuple[int, dict[str, str], bytes],
    inst: Instances,
) -> dict[str, Any] | None:
    s1, h1, b1 = r1
    s2, h2, b2 = r2
    ct1 = h1.get("content-type", "").split(";")[0].strip().lower()
    ct2 = h2.get("content-type", "").split(";")[0].strip().lower()

    def body_repr(raw: bytes, ct: str, root: Path, db: Path) -> Any:
        if "application/json" in ct:
            try:
                return normalize(json.loads(raw.decode("utf-8")), root, db)
            except Exception:
                return {"__raw_text": raw.decode("utf-8", "replace")[:3000]}
        text = raw.decode("utf-8", "replace")
        return normalize({"__text": text[:3000]}, root, db)

    py_body = body_repr(b1, ct1, inst.pyroot, inst.db_py)
    rs_body = body_repr(b2, ct2, inst.rsroot, inst.db_rs)
    hdr1 = {k: h1[k] for k in ("content-type", "cache-control", "content-disposition") if k in h1}
    hdr2 = {k: h2[k] for k in ("content-type", "cache-control", "content-disposition") if k in h2}

    def first_diff(a: Any, b: Any, path: str = "") -> str | None:
        if type(a) is not type(b):
            return f"{path}: type py={type(a).__name__}({a!r:.80}) rust={type(b).__name__}({b!r:.80})"
        if isinstance(a, dict):
            ka, kb = set(a), set(b)
            if ka != kb:
                return f"{path}: keys only_py={sorted(ka - kb)} only_rust={sorted(kb - ka)}"
            for k in sorted(a):
                d = first_diff(a[k], b[k], f"{path}.{k}" if path else k)
                if d:
                    return d
            return None
        if isinstance(a, list):
            if len(a) != len(b):
                return f"{path}: len py={len(a)} rust={len(b)}"
            for i, (x, y) in enumerate(zip(a, b)):
                d = first_diff(x, y, f"{path}[{i}]")
                if d:
                    return d
            return None
        if a != b:
            return f"{path}: py={a!r:.120} rust={b!r:.120}"
        return None

    diff_reasons = []
    if s1 != s2:
        diff_reasons.append(f"status py={s1} rust={s2}")
    if ct1 != ct2 or any(hdr1.get(k) != hdr2.get(k) for k in set(hdr1) | set(hdr2)):
        diff_reasons.append(f"headers py={hdr1} rust={hdr2}")
    if py_body != rs_body:
        d = first_diff(py_body, rs_body)
        diff_reasons.append(f"body {d}")

    # track whether response is a rich non-empty 200
    nonempty = False
    if s1 == 200 and isinstance(py_body, dict):
        cand = py_body.get("data") if isinstance(py_body.get("data"), dict) else py_body
        if isinstance(cand, dict):
            for lk in ("items", "results", "groups", "screenshots"):
                if isinstance(cand.get(lk), list) and len(cand[lk]) > 0:
                    nonempty = True
                    if lk == "items" and isinstance(cand["items"][0], dict) and "links" in cand["items"][0]:
                        # check items not all empty (always non-empty list is non-empty data)
                        pass
            if isinstance(cand.get("ranges"), dict) and cand["ranges"]:
                # prefix-range wraps range directly
                pass
        # scope items or search groups with items
        if isinstance(py_body.get("items"), list) and py_body["items"]:
            nonempty = True
        if isinstance(py_body.get("groups"), list) and any(g.get("items") for g in py_body["groups"] if isinstance(g, dict)):
            nonempty = True
        if "from" in cand and "to" in cand and isinstance(py_body.get("data"), dict) and not cand.get("skip"):
            nonempty = True

    if diff_reasons:
        return {
            "name": name,
            "category": category,
            "py_status": s1,
            "rs_status": s2,
            "reasons": diff_reasons,
            "py_sample": json.dumps(py_body, ensure_ascii=False)[:1200],
            "rs_sample": json.dumps(rs_body, ensure_ascii=False)[:1200],
            "nonempty_200": nonempty,
        }
    return None


# ---------------------------------------------------------------------------
# Test case definitions
# ---------------------------------------------------------------------------


class Runner:
    def __init__(self, inst: Instances) -> None:
        self.inst = inst
        self.diffs: list[dict[str, Any]] = []
        self.total = 0
        self.by_cat: dict[str, int] = {}
        self.nonempty200 = 0
        self.route_hits: set[str] = set()

    def call(
        self,
        name: str,
        method: str,
        path: str,
        *,
        category: str = "other",
        body: Any = None,
        role: str = "user",
        headers: dict[str, str] | None = None,
        timeout: float = 40.0,
    ) -> tuple[int, dict[str, str], bytes]:
        self.total += 1
        path = urllib.parse.quote(path, safe="/:?=&%+,;@!$'()*-._~")
        self.by_cat[category] = self.by_cat.get(category, 0) + 1
        hdrs = dict(headers or {})
        if role == "admin":
            hdrs = {**ADMIN_H, **hdrs}
        elif role == "user":
            hdrs = {**USER_H, **hdrs}
        r1 = ch.http_request(self.inst.inst_py.base_url, method, path, headers=hdrs, body=body, timeout=timeout)
        r2 = ch.http_request(self.inst.inst_rs.base_url, method, path, headers=hdrs, body=body, timeout=timeout)
        # derive route template for coverage accounting
        p = path.split("?")[0]
        for tmpl in [
            "/api/resources/search",
            "/api/search/scope",
            "/api/search/services",
            "/api/search",
            "/api/browse",
            "/api/prefix-covers",
            "/api/prefix-range",
            "/api/prefix",
            "/api/resources/{hash}",
            "/api/magnet/detail",
            "/api/magnet/meta",
            "/api/magnet/preview",
            "/api/magnet/resolve",
            "/api/magnet/search",
            "/api/avdb/health",
            "/api/avdb/test",
            "/api/settings/avdb",
            "/api/cloudsaver/health",
            "/api/cloudsaver/search",
            "/api/cloudsaver/test",
            "/api/settings/cloudsaver",
            "/api/p2psearch/search",
            "/api/p2psearch/test",
            "/api/settings/p2psearch",
        ]:
            if p == tmpl or (tmpl == "/api/resources/{hash}" and p.startswith("/api/resources/")):
                self.route_hits.add(f"{method} {tmpl}")
                break
        diff = compare_resp(name, category, r1, r2, self.inst)
        if diff:
            self.diffs.append(diff)
        if diff is None and category == "rich_200":
            nonempty = True
            try:
                j = json.loads(r1[2])
                d = j.get("data") if isinstance(j.get("data"), dict) else j
                if isinstance(d, dict):
                    # determine non-emptiness explicitly per endpoint payload
                    if "items" in d and not d["items"]:
                        nonempty = False
                    if "results" in d and not d["results"]:
                        nonempty = False
                    if "groups" in d and not any(g.get("items") for g in d["groups"] if isinstance(g, dict)):
                        nonempty = False
                    if "items" not in d and "results" not in d and "groups" not in d and "resources" not in d and "screenshots" not in d and "from" not in d and "ok" not in d and "enabled" not in d:
                        # config dicts / meta are non-empty dicts
                        if len(d) == 0:
                            nonempty = False
            except Exception:
                pass
            if nonempty:
                self.nonempty200 += 1
        return r1


def q(params: dict[str, Any]) -> str:
    return urllib.parse.urlencode(params)


def run_suite(inst: Instances, mock: RichMockServer) -> Runner:
    r = Runner(inst)
    m = mock.base_url

    # ---- Auth & guards across endpoints ----
    for role, path, label in [
        ("anon", "/api/avdb/health", "avdb_health_anon"),
        ("anon", "/api/cloudsaver/health", "cs_health_anon"),
        ("anon", "/api/search/services", "native_services_anon"),
        ("anon", "/api/search?q=abc", "native_search_anon"),
        ("anon", "/api/magnet/meta", "magnet_meta_anon"),
        ("anon", "/api/settings/p2psearch", "p2p_get_anon"),
    ]:
        r.call(label, "GET", path, category="error", role=role)
    r.call("avdb_put_user403", "PUT", "/api/settings/avdb", body={"baseUrl": m + "/avdb"}, role="user", category="error")
    r.call("cs_put_user403", "PUT", "/api/settings/cloudsaver", body={"baseUrl": m + "/cs"}, role="user", category="error")
    r.call("p2p_test_user403", "POST", "/api/p2psearch/test", body={}, role="user", category="error")
    r.call("avdb_test_user403", "POST", "/api/avdb/test", body={}, role="user", category="error")
    r.call("cs_test_user403", "POST", "/api/cloudsaver/test", body={}, role="user", category="error")
    r.call("pr_put_user403", "PUT", "/api/prefix-range?prefix=SONE&pad=4", body=None, role="user", category="error")

    # ---- AVDB settings / health / test ----
    r.call("avdb_get_initial", "GET", "/api/settings/avdb", category="rich_200")
    r.call("avdb_health_initial", "GET", "/api/avdb/health", category="rich_200")
    r.call("avdb_test_default", "POST", "/api/avdb/test", body={}, role="admin", category="rich_200")
    r.call("avdb_test_draft_url", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb/"}, role="admin", category="rich_200")
    r.call("avdb_test_draft_key", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb", "apiKey": "  new-key  ", "timeoutSec": 12}, role="admin", category="rich_200")
    r.call("avdb_test_401", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb401"}, role="admin", category="rich_200")
    r.call("avdb_test_bad_key_401", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb", "apiKey": "bad-key"}, role="admin", category="rich_200")
    r.call("avdb_test_503", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb503"}, role="admin", category="rich_200")
    r.call("avdb_test_nonjson", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb_nonjson"}, role="admin", category="rich_200")
    r.call("avdb_test_bizcode", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb_bizcode"}, role="admin", category="rich_200")
    r.call("avdb_test_500err", "POST", "/api/avdb/test", body={"baseUrl": m + "/avdb500err"}, role="admin", category="rich_200")
    r.call("avdb_test_no_base", "POST", "/api/avdb/test", body={"baseUrl": "javascript:alert(1)"}, role="admin", category="error")
    r.call("avdb_test_bad_timeout_422", "POST", "/api/avdb/test", body={"timeoutSec": 2}, role="admin", category="error")
    r.call("avdb_test_timeout_str_422", "POST", "/api/avdb/test", body={"timeoutSec": "abc"}, role="admin", category="error")
    r.call("avdb_test_empty_body_422", "POST", "/api/avdb/test", body=None, role="admin", category="error", headers={"Content-Type": "application/json"})
    r.call("avdb_test_bad_json_422", "POST", "/api/avdb/test", body="{bad", role="admin", category="error", headers={"Content-Type": "application/json"})
    r.call("avdb_test_list_body_422", "POST", "/api/avdb/test", body=[1, 2], role="admin", category="error")

    r.call("avdb_put_ok", "PUT", "/api/settings/avdb", body={"enabled": True, "baseUrl": m + "/avdb/", "note": "  新备注  ", "timeoutSec": 20, "apiKey": ""}, role="admin", category="rich_200")
    r.call("avdb_get_after_put", "GET", "/api/settings/avdb", category="rich_200")
    r.call("avdb_put_note_null", "PUT", "/api/settings/avdb", body={"enabled": False, "baseUrl": m + "/avdb", "note": None, "timeoutSec": "25"}, role="admin", category="rich_200")
    r.call("avdb_health_disabled", "GET", "/api/avdb/health", category="rich_200")
    r.call("avdb_put_restore_enabled", "PUT", "/api/settings/avdb", body={"enabled": True, "baseUrl": m + "/avdb"}, role="admin", category="rich_200")
    r.call("avdb_put_bad_url", "PUT", "/api/settings/avdb", body={"baseUrl": "file:///tmp/x"}, role="admin", category="error")
    r.call("avdb_put_missing_base_defaults", "PUT", "/api/settings/avdb", body={}, role="admin", category="error")

    # ---- CloudSaver settings / health / test / search ----
    r.call("cs_get_initial", "GET", "/api/settings/cloudsaver", category="rich_200")
    r.call("cs_health_initial", "GET", "/api/cloudsaver/health", category="rich_200")
    r.call("cs_test_default", "POST", "/api/cloudsaver/test", body={}, role="admin", category="rich_200")
    r.call("cs_test_draft_user", "POST", "/api/cloudsaver/test", body={"username": "anotheruser", "password": "pw2"}, role="admin", category="rich_200")
    r.call("cs_test_bad_user", "POST", "/api/cloudsaver/test", body={"username": "baduser"}, role="admin", category="rich_200")
    r.call("cs_test_login500", "POST", "/api/cloudsaver/test", body={"baseUrl": m + "/cs_login500"}, role="admin", category="rich_200")
    r.call("cs_test_login_nonjson", "POST", "/api/cloudsaver/test", body={"baseUrl": m + "/cs_loginnonjson"}, role="admin", category="rich_200")
    r.call("cs_test_login_notoken", "POST", "/api/cloudsaver/test", body={"baseUrl": m + "/cs_loginnodata"}, role="admin", category="rich_200")
    r.call("cs_test_bad_url_fallback", "POST", "/api/cloudsaver/test", body={"baseUrl": "not a url ://"}, role="admin", category="rich_200")
    r.call("cs_test_timeout_422", "POST", "/api/cloudsaver/test", body={"timeoutSec": 3}, role="admin", category="error")

    r.call("cs_search_rich1", "GET", "/api/cloudsaver/search?" + q({"keyword": "流浪地球"}), category="rich_200")
    r.call("cs_search_rich2_special", "GET", "/api/cloudsaver/search?" + q({"keyword": "星际穿越 & 盗梦空间"}), category="rich_200")
    r.call("cs_search_biz_err", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSBIZ测试"}), category="rich_200")
    r.call("cs_search_500_err", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSHTTP500测试"}), category="rich_200")
    r.call("cs_search_500_nomsg", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSHTTP500NOMSG"}), category="error")
    r.call("cs_search_nonjson", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSNONJSON"}), category="rich_200")
    r.call("cs_search_array", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSARRAY"}), category="rich_200")
    r.call("cs_search_401", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSHTTP401"}), category="rich_200")
    r.call("cs_search_short_kw_422", "GET", "/api/cloudsaver/search?keyword=", category="error")
    r.call("cs_search_long_kw_422", "GET", "/api/cloudsaver/search?" + q({"keyword": "x" * 201}), category="error")

    r.call("cs_put_change_user", "PUT", "/api/settings/cloudsaver", body={"enabled": True, "baseUrl": m + "/cs", "username": "csadmin2", "password": "", "timeoutSec": 45, "note": "  cs note  "}, role="admin", category="rich_200")
    r.call("cs_health_after_put", "GET", "/api/cloudsaver/health", category="rich_200")
    r.call("cs_search_after_pw_keep", "GET", "/api/cloudsaver/search?" + q({"keyword": "密码沿用关键词"}), category="rich_200")
    r.call("cs_put_bad_base", "PUT", "/api/settings/cloudsaver", body={"baseUrl": "javascript:x"}, role="admin", category="error")
    r.call("cs_put_timeout_low", "PUT", "/api/settings/cloudsaver", body={"baseUrl": m + "/cs", "timeoutSec": 5}, role="admin", category="error")
    r.call("cs_put_restore", "PUT", "/api/settings/cloudsaver", body={"enabled": True, "baseUrl": m + "/cs", "username": "csadmin", "password": "cssecret", "timeoutSec": 30}, role="admin", category="rich_200")

    # ---- P2P settings / test / search ----
    r.call("p2p_get_initial", "GET", "/api/settings/p2psearch", category="rich_200")
    r.call("p2p_test_default", "POST", "/api/p2psearch/test", body={}, role="admin", category="rich_200")
    r.call("p2p_test_draft_key_ok", "POST", "/api/p2psearch/test", body={"baseUrl": m + "/p2p/", "apiKey": "another-key"}, role="admin", category="rich_200")
    r.call("p2p_test_401", "POST", "/api/p2psearch/test", body={"baseUrl": m + "/p2p401"}, role="admin", category="rich_200")
    r.call("p2p_test_notready", "POST", "/api/p2psearch/test", body={"baseUrl": m + "/p2pnotready"}, role="admin", category="rich_200")
    r.call("p2p_test_500_err_fallback", "POST", "/api/p2psearch/test", body={"baseUrl": m + "/p2p500"}, role="admin", category="rich_200")
    r.call("p2p_test_timeout_low_422", "POST", "/api/p2psearch/test", body={"timeoutSec": 2}, role="admin", category="error")

    r.call("p2p_search_rich", "GET", "/api/p2psearch/search?" + q({"keyword": "仓木麻衣", "limit": 30, "wait": 5}), category="rich_200")
    r.call("p2p_search_limit_small", "GET", "/api/p2psearch/search?" + q({"keyword": "limit测试", "limit": 5, "wait": 2}), category="rich_200")
    r.call("p2p_search_limit_200", "GET", "/api/p2psearch/search?" + q({"keyword": "limit200测试", "limit": 200, "wait": 10}), category="rich_200")
    r.call("p2p_search_err_fallback", "GET", "/api/p2psearch/search?" + q({"keyword": "P2PHTTP500"}), category="error")
    r.call("p2p_search_err_field", "GET", "/api/p2psearch/search?" + q({"keyword": "P2PERROR"}), category="error")
    r.call("p2p_search_nonjson", "GET", "/api/p2psearch/search?" + q({"keyword": "P2PNONJSON"}), category="error")
    r.call("p2p_search_array", "GET", "/api/p2psearch/search?" + q({"keyword": "P2PARR"}), category="error")
    r.call("p2p_search_noresults", "GET", "/api/p2psearch/search?" + q({"keyword": "P2PWRAP"}), category="rich_200")
    r.call("p2p_search_limit0_422", "GET", "/api/p2psearch/search?keyword=abc&limit=0", category="error")
    r.call("p2p_search_wait31_422", "GET", "/api/p2psearch/search?keyword=abc&wait=31", category="error")
    r.call("p2p_search_float_limit_422", "GET", "/api/p2psearch/search?keyword=abc&limit=1.5", category="error")

    r.call("p2p_put_ok_keep_key", "PUT", "/api/settings/p2psearch", body={"enabled": True, "baseUrl": m + "/p2p/", "apiKey": "  ", "timeoutSec": 25, "note": "  备注改  "}, role="admin", category="rich_200")
    r.call("p2p_put_new_key", "PUT", "/api/settings/p2psearch", body={"enabled": True, "baseUrl": m + "/p2p", "apiKey": "new-p2p-key", "timeoutSec": 35}, role="admin", category="rich_200")
    r.call("p2p_search_with_new_key", "GET", "/api/p2psearch/search?" + q({"keyword": "换密钥后搜索"}), category="rich_200")
    r.call("p2p_put_bad_base", "PUT", "/api/settings/p2psearch", body={"baseUrl": ""}, role="admin", category="error")
    r.call("p2p_put_restore_key", "PUT", "/api/settings/p2psearch", body={"baseUrl": m + "/p2p", "apiKey": "mock-p2p-key"}, role="admin", category="rich_200")

    # ---- Magnet routes ----
    h40 = hex40(42)
    r.call("magnet_meta_unconfigured", "GET", "/api/magnet/meta", category="rich_200")
    r.call("magnet_resolve_plain", "GET", "/api/magnet/resolve?" + q({"path": h40.upper()}), category="rich_200")
    r.call("magnet_resolve_detail_prefix", "GET", "/api/magnet/resolve?" + q({"path": f"  /detail/{h40}  ", "keyword": "忽略关键词"}), category="rich_200")
    r.call("magnet_resolve_invalid", "GET", "/api/magnet/resolve?path=magnet:?xt=urn:btih:123", category="error")
    r.call("magnet_resolve_short_422", "GET", "/api/magnet/resolve?path=abc", category="error")
    r.call("magnet_search_unconfigured", "GET", "/api/magnet/search?keyword=SSIS001", category="error")
    r.call("magnet_search_hash_unconfigured", "GET", f"/api/magnet/search?keyword={h40.upper()}", category="rich_200")
    r.call("magnet_search_cjk_unconfigured", "GET", "/api/magnet/search?" + q({"keyword": "中文番号"}), category="error")
    r.call("magnet_search_page500", "GET", "/api/magnet/search?" + q({"keyword": "测试排序", "page": 500, "sortType": "size", "filterTime": "gt-7day", "filterSize": "gt1gb"}), category="error")
    r.call("magnet_search_page501_422", "GET", "/api/magnet/search?keyword=abc&page=501", category="error")
    r.call("magnet_detail_invalid_hash", "GET", "/api/magnet/detail?hash=nothex40nothex40nothex40nothex40", category="error")
    r.call("magnet_detail_unconfigured", "GET", f"/api/magnet/detail?hash={h40}", category="error")
    r.call("magnet_preview_bad_hash", "GET", "/api/magnet/preview?hash=zzz", category="error")
    r.call("magnet_preview_short_422", "GET", "/api/magnet/preview?hash=abc", category="error")
    r.call("magnet_preview_long_422", "GET", f"/api/magnet/preview?hash={'a' * 65}", category="error")

    # ---- Native /api/search/services and /api/search ----
    r.call("native_services_list", "GET", "/api/search/services", category="rich_200")
    r.call("native_search_all_services", "GET", "/api/search?" + q({"q": "向日葵"}), category="rich_200")
    r.call("native_search_picked_alpha", "GET", "/api/search?" + q({"q": "向日葵", "svc": "cs-alpha"}), category="rich_200")
    r.call("native_search_picked_beta_trim", "GET", "/api/search?" + q({"q": "向日葵", "svc": " cs-beta , unknown "}), category="rich_200")
    r.call("native_search_offset_10", "GET", "/api/search?" + q({"q": "向日葵", "offset": 10}), category="rich_200")
    r.call("native_search_cursor_offset50_a", "GET", "/api/search?" + q({"q": "游标翻页关键词", "svc": "cs-alpha,cs-beta"}), category="rich_200")
    r.call("native_search_cursor_offset50_b", "GET", "/api/search?" + q({"q": "游标翻页关键词", "svc": "cs-alpha,cs-beta", "offset": 55}), category="rich_200")
    r.call("native_search_cursor_offset120", "GET", "/api/search?" + q({"q": "游标翻页关键词", "svc": "cs-alpha,cs-beta", "offset": 120}), category="rich_200")
    r.call("native_search_offset_negative", "GET", "/api/search?" + q({"q": "负数偏移", "offset": -5}), category="rich_200")
    r.call("native_search_keyword_trim_120", "GET", "/api/search?" + q({"q": "  " + "关键词🚀" * 30 + "  ", "svc": "cs-alpha"}), category="rich_200")
    r.call("native_search_auth_err_group", "GET", "/api/search?" + q({"q": "CSNativeAuth", "svc": "cs-alpha"}), category="rich_200")
    r.call("native_search_bad_code_group", "GET", "/api/search?" + q({"q": "CSNativeBadCode", "svc": "cs-alpha"}), category="rich_200")
    r.call("native_search_empty_q", "GET", "/api/search?q=   ", category="error")
    r.call("native_search_missing_q", "GET", "/api/search", category="error")
    r.call("native_search_bad_svc", "GET", "/api/search?q=abc&svc=not-exist", category="error")
    r.call("native_search_plain_svc", "GET", "/api/search?q=abc&svc=plain-web", category="error")
    r.call("native_search_offset_422", "GET", "/api/search?q=abc&offset=xyz", category="error")

    orig_svc = (inst.pyroot / "data/rexhub/services.json").read_text(encoding="utf-8")
    (inst.pyroot / "data/rexhub/services.json").write_text(json.dumps([{"id": "plain", "name": "普通", "notes": "none"}]), encoding="utf-8")
    (inst.rsroot / "data/rexhub/services.json").write_text(json.dumps([{"id": "plain", "name": "普通", "notes": "none"}]), encoding="utf-8")
    r.call("native_search_no_available_400", "GET", "/api/search?q=abc", category="error")
    (inst.pyroot / "data/rexhub/services.json").write_text(orig_svc, encoding="utf-8")
    (inst.rsroot / "data/rexhub/services.json").write_text(orig_svc, encoding="utf-8")

    # ---- Scope aggregation ----
    scope_cases = [
        ("scope_movie_rel_p1", {"scope": "movie", "keyword": "流浪地球聚合1", "page": 1, "page_size": 20}),
        ("scope_movie_rel_p2", {"scope": "movie", "keyword": "流浪地球聚合1", "page": 2, "page_size": 20}),
        ("scope_movie_size_sort", {"scope": "movie", "keyword": "聚合尺寸排序", "sort_type": "size", "page_size": 25}),
        ("scope_movie_date_sort", {"scope": "movie", "keyword": "聚合日期排序", "sort_type": "date", "page_size": 25}),
        ("scope_movie_invalid_sort_defaults_rel", {"scope": "movie", "keyword": "非法排序参数", "sort_type": "bogus"}),
        ("scope_movie_source_cloudsaver", {"scope": "movie", "keyword": "纯网盘源", "source": "cloudsaver", "page_size": 15}),
        ("scope_movie_source_p2p_size", {"scope": "movie", "keyword": "纯P2P源容量筛选", "source": "p2psearch", "filter_size": "gt1gb-lt5gb", "page_size": 12}),
        ("scope_movie_source_p2p_time_size", {"scope": "movie", "keyword": "纯P2P源时间跳过", "source": "p2psearch", "filter_time": "gt-1day", "filter_size": "lt100mb", "page_size": 12}),
        ("scope_movie_source_cs_time", {"scope": "movie", "keyword": "网盘源时间过滤", "source": "cloudsaver", "filter_time": "gt-365day", "page_size": 10}),
        ("scope_movie_unknown_source_all", {"scope": "movie", "keyword": "未知来源回退", "source": "unknown_src", "page_size": 10}),
        ("scope_movie_invalid_scope_defaults_movie", {"scope": "weird_scope", "keyword": "非法范围回退", "source": "cloudsaver"}),
        ("scope_movie_multi_term_cn_comma", {"scope": "movie", "keyword": "流浪地球，The Wandering Earth，多余第三词", "source": "cloudsaver", "page_size": 25}),
        ("scope_movie_multi_term_semicolon", {"scope": "movie", "keyword": "阿尔法; Beta; gamma", "source": "cloudsaver", "page_size": 25}),
        ("scope_movie_short_kw_1char", {"scope": "movie", "keyword": "猫", "page_size": 10}),
        ("scope_movie_cs_error_isolated", {"scope": "movie", "keyword": "CSBIZ隔离错误源", "source": "cloudsaver"}),
        ("scope_movie_cs_auth_expired", {"scope": "movie", "keyword": "CSHTTP401鉴权失效", "source": "cloudsaver"}),
        ("scope_movie_avdb_err_in_movie_ignored", {"scope": "movie", "keyword": "AV500不在movie范围", "source": "avdb"}),
        ("scope_maker_all_sources", {"scope": "maker", "keyword": "SSIS-300", "page": 1, "page_size": 30}),
        ("scope_maker_sort_size", {"scope": "maker", "keyword": "片商尺寸排序", "sort_type": "size", "page_size": 40}),
        ("scope_maker_sort_date", {"scope": "maker", "keyword": "片商日期排序", "sort_type": "date", "page_size": 40}),
        ("scope_maker_source_avdb_only", {"scope": "maker", "keyword": "AVDB片商源", "source": "avdb", "page_size": 20}),
        ("scope_maker_source_avdb_p2", {"scope": "maker", "keyword": "AVDB片商源", "source": "avdb", "page": 2, "page_size": 20}),
        ("scope_maker_avdb_filters", {"scope": "maker", "keyword": "AVDB筛选片商", "source": "avdb", "filter_size": "gt500mb-lt1gb", "filter_time": "gt-365day", "page_size": 25}),
        ("scope_maker_avdb_size_gt5gb", {"scope": "maker", "keyword": "AVDB大于5G", "source": "avdb", "filter_size": "gt5gb", "page_size": 15}),
        ("scope_maker_avdb_size_lt100", {"scope": "maker", "keyword": "AVDB小于100M", "source": "avdb", "filter_size": "lt100mb", "page_size": 15}),
        ("scope_maker_avdb_err_bizcode", {"scope": "maker", "keyword": "AVBIZ触发业务错", "source": "avdb"}),
        ("scope_maker_avdb_404", {"scope": "maker", "keyword": "AV404触发未找到", "source": "avdb"}),
        ("scope_maker_avdb_nonjson", {"scope": "maker", "keyword": "AVNONJSON非JSON", "source": "avdb"}),
        ("scope_maker_sehuatang_unavail", {"scope": "maker", "keyword": "色花堂源未启用", "source": "sehuatang"}),
        ("scope_maker_bitmagnet_unavail", {"scope": "maker", "keyword": "BT源未启用", "source": "bitmagnet"}),
        ("scope_maker_p2p_only", {"scope": "maker", "keyword": "片商P2P源", "source": "p2psearch", "filter_size": "gt100mb-lt500mb", "page_size": 18}),
        ("scope_deep_page_offset", {"scope": "movie", "keyword": "深翻页聚合", "page": 4, "page_size": 15, "source": "cloudsaver"}),
        ("scope_page_at_max100", {"scope": "movie", "keyword": "最大页码边界", "page": 100, "page_size": 2, "source": "p2psearch"}),
        ("scope_page_101_422", {"scope": "movie", "keyword": "页码超限", "page": 101}),
        ("scope_page_size_101_422", {"scope": "movie", "keyword": "每页超限", "page_size": 101}),
        ("scope_page_abc_422", {"scope": "movie", "keyword": "页码非数", "page": "abc"}),
    ]
    for name, params in scope_cases:
        cat = "rich_200" if "422" not in name and "unavail" not in name and "err_" not in name and "cs_error" not in name else "boundary_200_or_err"
        r.call(name, "GET", "/api/search/scope?" + q(params), category=cat)
    r.call("scope_missing_keyword_422", "GET", "/api/search/scope?" + q({"scope": "movie"}), category="error")
    r.call("scope_empty_keyword_422", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": ""}), category="error")
    r.call("scope_whitespace_keyword", "GET", "/api/search/scope?keyword=%20%20%20", category="error")

    # ---- Prefix ranges (file-backed, non-PG) ----
    r.call("prefix_range_sone", "GET", "/api/prefix-range?prefix=sone", category="rich_200")
    r.call("prefix_range_unknown", "GET", "/api/prefix-range?" + q({"prefix": "ZZUNKN"}), category="rich_200")
    r.call("prefix_range_refresh_user", "GET", "/api/prefix-range?prefix=SSIS&refresh=1", role="user", category="rich_200")
    r.call("prefix_range_refresh_admin", "GET", "/api/prefix-range?prefix=SSIS&refresh=1", role="admin", category="rich_200")
    r.call("prefix_range_put_pad4", "PUT", "/api/prefix-range?prefix=zzcustom1&pad=4&lock=1", role="admin", category="rich_200")
    r.call("prefix_range_get_after_put", "GET", "/api/prefix-range?prefix=ZZCUSTOM1", category="rich_200")
    r.call("prefix_range_put_lock0", "PUT", "/api/prefix-range?prefix=zzcustom1&pad=5&lock=0", role="admin", category="rich_200")
    r.call("prefix_range_put_digit_prefix", "PUT", "/api/prefix-range?prefix=3d&pad=3", role="admin", category="rich_200")
    r.call("prefix_range_put_missing_pad_422", "PUT", "/api/prefix-range?prefix=SONE", role="admin", category="error")
    r.call("prefix_range_put_pad0_422", "PUT", "/api/prefix-range?prefix=SONE&pad=0", role="admin", category="error")
    r.call("prefix_range_put_pad9_422", "PUT", "/api/prefix-range?prefix=SONE&pad=9", role="admin", category="error")
    r.call("prefix_range_get_prefix_long_422", "GET", "/api/prefix-range?prefix=" + "A" * 41, category="error")
    shapes = json.loads((SERVER_DIR / "maps/prefixes/code-shapes.json").read_text(encoding="utf-8"))
    skip_list = shapes.get("skipPrefixes") or []
    if skip_list:
        sk = skip_list[0]
        r.call("prefix_range_skip_get", "GET", "/api/prefix-range?" + q({"prefix": sk}), category="rich_200")
        r.call("prefix_range_skip_put_404", "PUT", "/api/prefix-range?" + q({"prefix": sk, "pad": 4}), role="admin", category="error")

    # ---- PG-disabled error paths & beyond_cap non-PG success paths ----
    r.call("browse_unavailable_p1", "GET", "/api/browse?p=1&ps=10", category="error")
    r.call("browse_beyond_cap_200", "GET", "/api/browse?p=2001&ps=10&link_kind=magnet&board_fid=2&keyword=测试", category="rich_200")
    r.call("browse_beyond_cap_exact", "GET", "/api/browse?p=101&ps=100", category="rich_200")
    r.call("browse_ps501_422", "GET", "/api/browse?p=1&ps=501", category="error")
    r.call("prefix_unavailable", "GET", "/api/prefix?prefix=SONE&p=2&ps=30", category="error")
    r.call("prefix_bust_user_ignored", "GET", "/api/prefix?prefix=SONE&bust=1&region=japan_censored", role="user", category="error")
    r.call("prefix_covers_unavailable", "GET", "/api/prefix-covers?prefix=SSIS&codes=SSIS-001, SSIS-002,,ssis-003&region=china", category="error")
    r.call("prefix_covers_bust_admin", "GET", "/api/prefix-covers?prefix=SSIS&codes=SSIS-001&bust=true", role="admin", category="error")
    r.call("prefix_covers_missing_codes_422", "GET", "/api/prefix-covers?prefix=SSIS", category="error")
    r.call("resources_search_unavailable", "GET", "/api/resources/search?" + q({"keyword": "色花搜索不可用"}), category="error")
    r.call("resources_search_short_kw_422", "GET", "/api/resources/search?keyword=a", category="error")
    r.call("resources_search_strip_short_400", "GET", "/api/resources/search?" + q({"keyword": " 猫 "}), category="error")
    r.call("resources_search_beyond_cap_200", "GET", "/api/resources/search?" + q({"keyword": "深翻页关键词", "p": 501, "ps": 20, "sortType": "date", "matchMode": "fuzzy"}), category="rich_200")
    r.call("resources_search_beyond_cap_ps80", "GET", "/api/resources/search?" + q({"keyword": "深翻页别名，Alias", "p": 130, "ps": 80, "matchMode": "split"}), category="rich_200")
    r.call("resources_search_ps81_422", "GET", "/api/resources/search?keyword=abcd&ps=81", category="error")
    r.call("resource_detail_unavailable", "GET", "/api/resources/" + hex40(9), category="error")
    r.call("resource_detail_arbitrary_hash", "GET", "/api/resources/not-a-hash", category="error")

    # ================= Wave 2: deeper edge & formatting cases =================
    # Repeated query params (first vs last value) and special characters decoding
    r.call("q_dup_keyword_cloudsaver", "GET", "/api/cloudsaver/search?keyword=alpha&keyword=流浪地球", category="rich_200")
    r.call("q_plus_and_special_p2p", "GET", "/api/p2psearch/search?" + q({"keyword": "C++ & 100% / SONE"}), category="rich_200")
    r.call("q_encoded_plus_literal", "GET", "/api/p2psearch/search?q=a%2Bb%2Bc&limit=10", category="rich_200")
    r.call("q_extra_unknown_params", "GET", "/api/cloudsaver/search?foo=bar&keyword=%E4%B8%8A%E6%B5%B7%E7%B1%B3&bust=1", category="rich_200")
    r.call("q_int_float_str_accepted", "GET", "/api/search/scope?" + q({"keyword": "浮点整数字符串", "page": "1.0", "page_size": "20.0", "source": "p2psearch"}), category="rich_200")
    r.call("q_int_float_nonint_422", "GET", "/api/search/scope?keyword=abc&page=1.5", category="error")

    # CloudSaver client edge branches
    r.call("cs_400_but_success_true", "GET", "/api/cloudsaver/search?" + q({"keyword": "CS400OK特殊响应"}), category="rich_200")
    r.call("cs_str_code_40100", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSSTR40100字符串码"}), category="error")
    r.call("cs_token_exp_msg", "GET", "/api/cloudsaver/search?" + q({"keyword": "CSTOKENEXP过期文案"}), category="error")
    r.call("cs_scope_400_but_ok", "GET", "/api/search/scope?" + q({"keyword": "CS400OK聚合", "source": "cloudsaver", "page_size": 8}), category="rich_200")
    r.call("cs_scope_str40100", "GET", "/api/search/scope?" + q({"keyword": "CSSTR40100聚合", "source": "cloudsaver", "page_size": 8}), category="boundary_200_or_err")
    r.call("cs_scope_tokenexp", "GET", "/api/search/scope?" + q({"keyword": "CSTOKENEXP聚合", "source": "cloudsaver", "page_size": 8}), category="boundary_200_or_err")
    r.call("cs_scope_dup_cursor_break", "GET", "/api/search/scope?" + q({"keyword": "CSDUPCUR重复游标页", "source": "cloudsaver", "page_size": 8}), category="rich_200")

    # Cross-endpoint pool reuse: scope fetches cursor pages into pool, then direct cs/search reuses pool
    r.call("cs_pool_cross_scope_first", "GET", "/api/search/scope?" + q({"keyword": "跨接口共享池词", "source": "cloudsaver", "page_size": 30}), category="rich_200")
    r.call("cs_pool_cross_direct_after", "GET", "/api/cloudsaver/search?" + q({"keyword": "跨接口共享池词"}), category="rich_200")
    r.call("cs_pool_direct_then_scope_a", "GET", "/api/cloudsaver/search?" + q({"keyword": "先直连后聚合池"}), category="rich_200")
    r.call("cs_pool_direct_then_scope_b", "GET", "/api/search/scope?" + q({"keyword": "先直连后聚合池", "source": "cloudsaver", "page_size": 35}), category="rich_200")
    r.call("cs_pool_direct_then_scope_c", "GET", "/api/cloudsaver/search?" + q({"keyword": "先直连后聚合池"}), category="rich_200")

    # CloudSaver settings bool coercion / note / password spacing
    r.call("cs_put_bool_str_false", "PUT", "/api/settings/cloudsaver", body={"enabled": "false", "baseUrl": m + "/cs", "note": "boolstr"}, role="admin", category="rich_200")
    r.call("cs_health_bool_str_false", "GET", "/api/cloudsaver/health", category="rich_200")
    r.call("cs_search_disabled_400", "GET", "/api/cloudsaver/search?keyword=禁用搜索", category="error")
    r.call("cs_scope_disabled_200", "GET", "/api/search/scope?" + q({"scope": "movie", "source": "cloudsaver", "keyword": "禁用源聚合"}), category="rich_200")
    r.call("cs_put_restore_enabled_true", "PUT", "/api/settings/cloudsaver", body={"enabled": "yes", "baseUrl": m + "/cs"}, role="admin", category="rich_200")
    r.call("cs_put_spaced_password", "PUT", "/api/settings/cloudsaver", body={"baseUrl": m + "/cs", "username": "spacer", "password": " spaced-pass "}, role="admin", category="rich_200")
    r.call("cs_search_after_spaced_pwd", "GET", "/api/cloudsaver/search?keyword=带空格密码登录", category="rich_200")
    r.call("cs_put_note_nonstr_422", "PUT", "/api/settings/cloudsaver", body={"baseUrl": m + "/cs", "note": 123}, role="admin", category="error")
    r.call("cs_put_username_nonstr_422", "PUT", "/api/settings/cloudsaver", body={"baseUrl": m + "/cs", "username": None}, role="admin", category="error")

    # AVDB note "" vs None and apiKey whitespace
    r.call("avdb_put_note_empty_str", "PUT", "/api/settings/avdb", body={"baseUrl": m + "/avdb", "note": ""}, role="admin", category="rich_200")
    r.call("avdb_put_note_spaces", "PUT", "/api/settings/avdb", body={"baseUrl": m + "/avdb", "note": "   "}, role="admin", category="rich_200")
    r.call("avdb_put_note_omit_keep", "PUT", "/api/settings/avdb", body={"baseUrl": m + "/avdb"}, role="admin", category="rich_200")
    r.call("avdb_put_enabled_str_0", "PUT", "/api/settings/avdb", body={"baseUrl": m + "/avdb", "enabled": "0"}, role="admin", category="rich_200")
    r.call("avdb_health_disabled_msg", "GET", "/api/avdb/health", category="rich_200")
    r.call("avdb_scope_disabled", "GET", "/api/search/scope?" + q({"scope": "maker", "source": "avdb", "keyword": "AVDB停用聚合"}), category="boundary_200_or_err")
    r.call("avdb_put_enable_back", "PUT", "/api/settings/avdb", body={"baseUrl": m + "/avdb", "enabled": True}, role="admin", category="rich_200")

    # P2P settings disabled + scope sourceErrors; enabled str bool
    r.call("p2p_put_disabled", "PUT", "/api/settings/p2psearch", body={"baseUrl": m + "/p2p", "enabled": False}, role="admin", category="rich_200")
    r.call("p2p_get_disabled", "GET", "/api/settings/p2psearch", category="rich_200")
    r.call("p2p_search_disabled_http", "GET", "/api/p2psearch/search?keyword=停用p2p", category="error")
    r.call("p2p_scope_disabled_http", "GET", "/api/search/scope?" + q({"scope": "movie", "source": "p2psearch", "keyword": "P2P停用源聚合"}), category="boundary_200_or_err")
    r.call("p2p_put_reenable_str", "PUT", "/api/settings/p2psearch", body={"baseUrl": m + "/p2p", "enabled": "true"}, role="admin", category="rich_200")

    # Scope deeper pages, sorts, unknown filters, multi-sep keywords
    r.call("scope_date_sort_p2", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "日期排序第二页", "sort_type": "date", "page": 2, "page_size": 8, "source": "cloudsaver"}), category="rich_200")
    r.call("scope_date_sort_p1_for_p2", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "日期排序第二页", "sort_type": "date", "page": 1, "page_size": 8, "source": "cloudsaver"}), category="rich_200")
    r.call("scope_date_sort_p2b", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "日期排序第二页", "sort_type": "date", "page": 2, "page_size": 8, "source": "cloudsaver"}), category="rich_200")
    r.call("scope_maker_date_sort_avdb", "GET", "/api/search/scope?" + q({"scope": "maker", "keyword": "AVDB日期精排", "sort_type": "date", "page_size": 35, "source": "avdb"}), category="rich_200")
    r.call("scope_maker_size_sort_avdb", "GET", "/api/search/scope?" + q({"scope": "maker", "keyword": "AVDB大小精排", "sort_type": "size", "page_size": 35, "source": "avdb"}), category="rich_200")
    r.call("scope_unknown_time_filter", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "未知时间筛选键", "source": "p2psearch", "filter_time": "gt-2day", "filter_size": "unknown_size_key"}), category="rich_200")
    r.call("scope_unknown_size_filter_p2p", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "未知容量筛选键", "source": "p2psearch", "filter_size": "huge_999"}), category="rich_200")
    r.call("scope_size_filter_lt100mb_exact", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "小于100M边界", "source": "p2psearch", "filter_size": "lt100mb", "page_size": 20}), category="rich_200")
    r.call("scope_size_filter_500_1g", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "五百兆到一G边界", "source": "p2psearch", "filter_size": "gt500mb-lt1gb", "page_size": 20}), category="rich_200")
    r.call("scope_1char_maker_avdb", "GET", "/api/search/scope?" + q({"scope": "maker", "keyword": "猫", "page_size": 10}), category="rich_200")
    r.call("scope_sep_only_keyword", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "，，；", "source": "cloudsaver", "page_size": 6}), category="rich_200")
    r.call("scope_dup_title_dedupe_cross_page", "GET", "/api/search/scope?" + q({"scope": "maker", "keyword": "跨源去重同名", "page_size": 50, "source": "all"}), category="rich_200")

    # Native search deeper offsets, entities, dedupe & specific auth groups
    r.call("native_search_offset_45", "GET", "/api/search?" + q({"q": "深偏移词", "svc": "cs-alpha,cs-beta", "offset": 45}), category="rich_200")
    r.call("native_search_offset_45_again", "GET", "/api/search?" + q({"q": "深偏移词", "svc": "cs-alpha,cs-beta", "offset": 45}), category="rich_200")
    r.call("native_search_offset_300", "GET", "/api/search?" + q({"q": "超远偏移词", "svc": "cs-alpha,cs-beta", "offset": 300}), category="rich_200")
    r.call("native_search_entitles_passwords", "GET", "/api/search?" + q({"q": "密码&+实体测试", "svc": "cs-alpha"}), category="rich_200")
    r.call("native_search_only_autherr_groups", "GET", "/api/search?" + q({"q": "鉴权组汇总", "svc": "cs-jwtbad,cs-jwtempty,cs-login401,cs-login500,cs-nocred,cs-emptyurl"}), category="rich_200")
    r.call("native_search_b32_magnet_identity", "GET", "/api/search?" + q({"q": "混合服务全部", "svc": "cs-alpha,cs-beta,cs-jwtbad"}), category="rich_200")

    # Prefix-range boundary & prefix underscore normalization
    r.call("prefix_range_underscore", "GET", "/api/prefix-range?prefix=zz_test_1", category="rich_200")
    r.call("prefix_range_put_pad_float_ok", "PUT", "/api/prefix-range?prefix=ZZFLOAT&pad=4.0", role="admin", category="rich_200")
    r.call("prefix_range_put_pad_abc_422", "PUT", "/api/prefix-range?prefix=ZZFLOAT&pad=abc", role="admin", category="error")
    r.call("prefix_range_put_lock_true_str_422", "PUT", "/api/prefix-range?prefix=ZZFLOAT&pad=4&lock=true", role="admin", category="error")
    r.call("browse_beyond_cap_boundary_true", "GET", "/api/browse?p=1002&ps=10", category="rich_200")
    r.call("browse_beyond_cap_at_exact_cap", "GET", "/api/browse?p=1001&ps=10", category="error")
    r.call("resources_beyond_cap_extract_kw", "GET", "/api/resources/search?" + q({"keyword": "关键词A 关键词B，关键词C", "p": 600, "ps": 20, "matchMode": "or"}), category="rich_200")
    r.call("magnet_search_kw_max200_400", "GET", "/api/magnet/search?" + q({"keyword": "长" * 200, "sortType": "count", "filterTime": "gt-1day", "filterSize": "gt100mb-lt500mb"}), category="error")
    r.call("magnet_search_kw_201_422", "GET", "/api/magnet/search?" + q({"keyword": "长" * 201}), category="error")

    # ================= Wave 3: body 422 types/nulls, unknown fields, timeout budget =================
    for tag, payload in [
        ("timeout_null", {"baseUrl": m + "/avdb", "timeoutSec": None}),
        ("timeout_bool", {"baseUrl": m + "/avdb", "timeoutSec": True}),
        ("enabled_null", {"baseUrl": m + "/avdb", "enabled": None}),
        ("base_long_301", {"baseUrl": "http://x" + "a" * 300}),
        ("key_long_201", {"baseUrl": m + "/avdb", "apiKey": "k" * 201}),
        ("timeout_float_ok", {"baseUrl": m + "/avdb", "timeoutSec": 5.5}),
        ("extra_unknown_field", {"baseUrl": m + "/avdb", "unknownField": "xyz", "timeoutSec": "15"}),
    ]:
        cat = "rich_200" if tag in ("timeout_float_ok", "extra_unknown_field") else "error"
        r.call(f"avdb_put_body_{tag}", "PUT", "/api/settings/avdb", body=payload, role="admin", category=cat)
    r.call("cs_put_body_empty_400", "PUT", "/api/settings/cloudsaver", body={}, role="admin", category="error")
    r.call("p2p_put_body_empty_400", "PUT", "/api/settings/p2psearch", body={}, role="admin", category="error")
    r.call("p2p_put_timeout_bool_422", "PUT", "/api/settings/p2psearch", body={"baseUrl": m + "/p2p", "timeoutSec": True}, role="admin", category="error")
    r.call("p2p_put_enabled_int2_422", "PUT", "/api/settings/p2psearch", body={"baseUrl": m + "/p2p", "enabled": 2}, role="admin", category="error")

    r.call("invalid_token_user_app", "GET", "/api/magnet/meta", headers={"Authorization": "Bearer totally-bogus"}, role="anon", category="error")
    r.call("invalid_token_session_guard", "GET", "/api/avdb/health", headers={"Authorization": "Bearer totally-bogus"}, role="anon", category="error")

    if skip_list:
        sk0 = skip_list[0]
        r.call("prefix_range_skip_refresh_admin", "GET", "/api/prefix-range?" + q({"prefix": sk0, "refresh": "1"}), role="admin", category="boundary_200_or_err")

    # Multi-source scope budget timeout: cloudsaver sleeps 26.5s, budget is 25s -> sourceErrors.cloudsaver = '搜索超时'
    r.call("scope_budget_timeout_partial", "GET", "/api/search/scope?" + q({"scope": "movie", "keyword": "CSSLOWBUDGET聚合预算超时", "source": "all", "page_size": 10}), category="rich_200", timeout=60.0)

    return r
    return r


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--skip-build", action="store_true")
    ap.add_argument("--max-print", type=int, default=30)
    args = ap.parse_args()

    if not args.skip_build:
        env = dict(os.environ)
        env["CARGO_TARGET_DIR"] = str(TARGET_DIR)
        env["CARGO_BUILD_JOBS"] = env.get("CARGO_BUILD_JOBS", "2")
        print(f"Building example rich_diff_search_server -> {TARGET_DIR} ...", flush=True)
        subprocess.run(
            ["cargo", "build", "-p", "rexhub-search", "--example", "rich_diff_search_server", "--offline", "--color", "never"],
            cwd=str(RUST_DIR),
            env=env,
            check=True,
            timeout=600,
        )

    mock = RichMockServer()
    setup_routes(mock)
    base = Path(tempfile.mkdtemp(prefix="rexhub-search-rich-diff-"))
    all_diffs: list[dict[str, Any]] = []
    total_cases = 0
    total_nonempty200 = 0
    combined_cats: dict[str, int] = {}
    all_route_hits: set[str] = set()

    try:
        # Phase 1: main rich settings
        inst = Instances(base / "phase1", mock)
        inst.start()
        try:
            r1 = run_suite(inst, mock)
            all_diffs.extend(r1.diffs)
            total_cases += r1.total
            total_nonempty200 += r1.nonempty200
            for k, v in r1.by_cat.items():
                combined_cats[k] = combined_cats.get(k, 0) + v
            all_route_hits |= r1.route_hits
        finally:
            inst.stop()

        # Phase 2: special initial settings (stale token refresh, missing AVDB key, disabled cloudsaver/p2p)
        inst2 = Instances(
            base / "phase2",
            mock,
            settings_override={
                "avdb": {"enabled": True, "baseUrl": mock.base_url + "/avdb", "apiKey": "", "timeoutSec": 15},
                "cloudsaver": {
                    "enabled": True,
                    "baseUrl": mock.base_url + "/cs",
                    "username": "csadmin",
                    "password": "cssecret",
                    "timeoutSec": 30,
                    "token": "stale-token",
                },
                "p2psearch": {"enabled": False, "baseUrl": mock.base_url + "/p2p", "apiKey": "k"},
            },
        )
        inst2.start()
        try:
            rr = Runner(inst2)
            rr.call("avdb_health_no_apikey", "GET", "/api/avdb/health", category="rich_200")
            rr.call("avdb_scope_with_no_key", "GET", "/api/search/scope?" + q({"scope": "maker", "source": "avdb", "keyword": "无密钥AVDB"}), category="boundary_200_or_err")
            rr.call("cs_search_stale_token_refresh", "GET", "/api/cloudsaver/search?" + q({"keyword": "过期令牌自动重登"}), category="rich_200")
            rr.call("cs_scope_stale_token_refresh", "GET", "/api/search/scope?" + q({"scope": "movie", "source": "cloudsaver", "keyword": "过期令牌聚合重登"}), category="rich_200")
            rr.call("p2p_search_disabled_400", "GET", "/api/p2psearch/search?keyword=abc", category="error")
            rr.call("p2p_scope_disabled_error", "GET", "/api/search/scope?" + q({"scope": "movie", "source": "p2psearch", "keyword": "P2P停用聚合"}), category="boundary_200_or_err")
            total_cases += rr.total
            total_nonempty200 += rr.nonempty200
            all_diffs.extend(rr.diffs)
            for k, v in rr.by_cat.items():
                combined_cats[k] = combined_cats.get(k, 0) + v
            all_route_hits |= rr.route_hits
        finally:
            inst2.stop()

        expected_routes = {
            "GET /api/avdb/health", "POST /api/avdb/test",
            "GET /api/browse", "GET /api/cloudsaver/health",
            "GET /api/cloudsaver/search", "POST /api/cloudsaver/test",
            "GET /api/magnet/detail", "GET /api/magnet/meta",
            "GET /api/magnet/preview", "GET /api/magnet/resolve",
            "GET /api/magnet/search", "GET /api/p2psearch/search",
            "POST /api/p2psearch/test", "GET /api/prefix",
            "GET /api/prefix-covers", "GET /api/prefix-range",
            "PUT /api/prefix-range", "GET /api/resources/search",
            "GET /api/resources/{hash}", "GET /api/search",
            "GET /api/search/scope", "GET /api/search/services",
            "GET /api/settings/avdb", "PUT /api/settings/avdb",
            "GET /api/settings/cloudsaver", "PUT /api/settings/cloudsaver",
            "GET /api/settings/p2psearch", "PUT /api/settings/p2psearch",
        }
        missing_routes = expected_routes - all_route_hits
        print("=" * 72)
        print(f"Total differential cases : {total_cases}")
        print(f"Category breakdown       : {json.dumps(combined_cats, ensure_ascii=False)}")
        print(f"Non-empty 200 cases      : {total_nonempty200}")
        print(f"Routes covered           : {len(all_route_hits & expected_routes)}/28 (missing: {sorted(missing_routes)})")
        print(f"Differences found        : {len(all_diffs)}")
        print("=" * 72)
        for i, d in enumerate(all_diffs[: args.max_print]):
            print(f"\n[{i + 1}] {d['name']} (cat={d['category']}, py={d['py_status']}, rs={d['rs_status']}, nonempty200={d['nonempty_200']})")
            for reason in d["reasons"]:
                print("   -", reason)
            if len(all_diffs) > args.max_print and i == args.max_print - 1:
                print(f"\n... and {len(all_diffs) - args.max_print} more diffs")
        return 0 if not all_diffs and not missing_routes else 1
    finally:
        mock.close()
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
