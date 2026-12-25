#!/usr/bin/env python3
"""Rich-data differential audit: Python reference vs isolated rexhub-auth / rexhub-system binaries.

Each scenario runs a fresh Python reference process (copied tree, temp SQLite DB, temp JSON dirs)
paired with a fresh single-crate Rust router binary (its own temp root / DB / data / backups).
All HTTP upstreams point at a programmable 127.0.0.1 mock server / HTTP proxy.
"""

from __future__ import annotations

import argparse
import datetime as dt
import email.utils
import io
import json
import os
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from contract_harness import (  # noqa: E402
    PY_API,
    REPO_ROOT,
    VENV_PY,
    create_seeded_db,
    http_request,
    make_free_port,
    normalize_instance_body,
    prepare_python_tree,
    selected_headers,
)

TARGET_DIR = Path("/tmp/rexhub-target-core")
PY_BASE_URL = "http://127.0.0.1"


def ensure_examples_built() -> None:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(TARGET_DIR)
    env["CARGO_BUILD_JOBS"] = "2"
    subprocess.run(
        [
            "cargo", "build", "-p", "rexhub-system", "-p", "rexhub-auth",
            "--examples", "--offline", "--color", "never",
        ],
        cwd=str(REPO_ROOT / "server" / "rust"),
        env=env,
        check=True,
        timeout=600,
    )


# ---------------------------------------------------------------------------
# Rich programmable mock HTTP server (also handles absolute-URI HTTP proxy reqs)
# ---------------------------------------------------------------------------

PNG_BYTES = b"\x89PNG\r\n\x1a\n" + b"rexhub-mock-png-payload-0123456789" * 4
SVG_BYTES = b'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M1 2h22v20H1z"/></svg>'
WEBP_BYTES = b"RIFF\x24\x00\x00\x00WEBPVP8 mock-webp-payload"


class RichMock:
    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self.lock = threading.Lock()
        self.proxy_mode = "json"  # json | nonjson | 503
        outer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args: Any) -> None:
                pass

            def handle_one_request(self) -> None:
                try:
                    super().handle_one_request()
                except (ConnectionResetError, BrokenPipeError):
                    self.close_connection = True

            def _handle(self) -> None:
                length = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(length) if length else b""
                raw_target = self.path
                split = urllib.parse.urlsplit(raw_target)
                is_abs = bool(split.scheme and split.netloc)
                if is_abs:
                    path = split.path or "/"
                    query_str = split.query
                    host = split.hostname or ""
                else:
                    path = split.path
                    query_str = split.query
                    host = self.headers.get("host", "").split(":")[0]
                query_pairs = urllib.parse.parse_qsl(query_str, keep_blank_values=True)
                query = dict(query_pairs)
                headers = {k.lower(): v for k, v in self.headers.items()}

                with outer.lock:
                    outer.requests.append(
                        {
                            "method": self.command,
                            "raw_target": raw_target,
                            "path": path,
                            "query": query,
                            "query_pairs": query_pairs,
                            "body": body.decode("utf-8", "replace"),
                            "body_bytes": body,
                            "headers": headers,
                            "is_abs": is_abs,
                            "host": host,
                        }
                    )

                status, payload, ctype, extra = outer.route(
                    self.command, path, query, body, is_abs, host
                )
                if isinstance(payload, (bytes, bytearray)):
                    raw = bytes(payload)
                elif isinstance(payload, str):
                    raw = payload.encode("utf-8")
                else:
                    raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
                self.send_response(status)
                if ctype:
                    self.send_header("Content-Type", ctype)
                for k, v in extra.items():
                    self.send_header(k, v)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                if self.command != "HEAD":
                    try:
                        self.wfile.write(raw)
                    except (BrokenPipeError, ConnectionResetError):
                        pass
                else:
                    self.close_connection = True

            do_GET = _handle
            do_POST = _handle
            do_PUT = _handle
            do_DELETE = _handle
            do_PATCH = _handle
            do_HEAD = _handle
            do_CONNECT = _handle

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        self.port = int(self.httpd.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}"

    def cursor(self) -> int:
        with self.lock:
            return len(self.requests)

    def since(self, start: int) -> list[dict[str, Any]]:
        with self.lock:
            return list(self.requests[start:])

    def route(
        self,
        method: str,
        path: str,
        query: dict[str, str],
        body: bytes,
        is_abs: bool,
        host: str,
    ) -> tuple[int, Any, str, dict[str, str]]:
        # Proxy-fetched public asset / manifest URLs (http://raw.githubusercontent.com/...)
        if is_abs and host in ("raw.githubusercontent.com", "cdn.jsdelivr.net", "github.com"):
            return self._public_asset(path)
        # Absolute-form proxy sample URLs rewritten by the harness
        if is_abs and host == "proxy-sample.test":
            if self.proxy_mode == "nonjson":
                return 200, "proxy-plain-text-pong", "text/plain", {}
            if self.proxy_mode == "503":
                return 503, {"error": "upstream unavailable", "origin": "proxy"}, "application/json", {}
            return 200, {"origin": "203.0.113.7", "proxied": True, "path": path}, "application/json", {}

        if path == "/3/search/multi":
            key = query.get("api_key", "")
            if key == "invalid-tmdb-key-01":
                return 401, {"status_code": 7, "status_message": "Invalid API key"}, "application/json", {}
            if key == "broken-tmdb-key-500":
                return 500, {"status_code": 34, "status_message": "Internal server error"}, "application/json", {}
            if key == "zero-tmdb-key-0000":
                return 200, {"page": 1, "total_results": 0, "total_pages": 0, "results": []}, "application/json", {}
            return (
                200,
                {
                    "page": 1,
                    "total_results": 4321,
                    "total_pages": 217,
                    "results": [
                        {"id": 101, "title": "超人", "media_type": "movie"},
                        {"id": 102, "title": "超人：钢铁之躯", "media_type": "movie"},
                    ],
                },
                "application/json",
                {},
            )

        # FlareSolverr mock endpoints (paths end in /v1)
        if path.endswith("/v1") and not path.startswith("/jsdelivr"):
            try:
                parsed_body = json.loads(body.decode("utf-8") or "{}")
            except Exception:
                parsed_body = {}
            if parsed_body.get("cmd") != "sessions.list":
                return 400, {"status": "error", "message": "unexpected cmd"}, "application/json", {}
            if path.startswith("/flare-err"):
                return 200, {"status": "error", "message": "chrome pool exhausted", "sessions": []}, "application/json", {}
            if path.startswith("/flare-http500"):
                return 500, {"status": "error", "message": "internal crash"}, "application/json", {}
            if path.startswith("/flare-nonjson"):
                return 200, [1, 2, 3], "application/json", {}
            if path.startswith("/flare-ts"):
                return 200, {"status": "OK", "startTimestamp": 1734567890, "sessions": ["s-1", "s-2"]}, "application/json", {}
            if path.startswith("/flare-empty-sessions"):
                return 200, {"status": "ok", "version": "3.5.1"}, "application/json", {}
            return 200, {"status": "ok", "version": "3.4.5", "sessions": ["sess-alpha", "sess-beta"]}, "application/json", {}

        # jsDelivr package metadata
        if path.startswith("/jsdelivr-data/"):
            sub = path[len("/jsdelivr-data/"):]
            if sub in ("acme/fallback-repo", "acme/empty-icons"):
                return 404, {"status": 404, "message": "package not found"}, "application/json", {}
            if "@" not in sub:
                return 200, {"type": "gh", "name": sub, "versions": [{"version": "v2.3.4"}, {"version": "v2.3.3"}]}, "application/json", {}
            if sub.endswith("@v2.3.4") and sub.startswith("acme/tie-repo"):
                return (
                    200,
                    {
                        "files": [
                            {
                                "type": "directory",
                                "name": "icons",
                                "files": [
                                    {"type": "file", "name": "a.png"},
                                    {"type": "directory", "name": "sub", "files": [{"type": "file", "name": "b.png"}]},
                                ],
                            }
                        ]
                    },
                    "application/json",
                    {},
                )
            if sub.endswith("@v2.3.4"):
                return (
                    200,
                    {
                        "files": [
                            {"type": "file", "name": "banner.png"},
                            {"type": "file", "name": "icons.svg"},
                            {"type": "file", "name": "readme.md"},
                            {
                                "type": "directory",
                                "name": "icons",
                                "files": [
                                    {"type": "file", "name": "b.png"},
                                    {"type": "file", "name": "a.svg"},
                                    {"type": "file", "name": "sprite.svg"},
                                    {
                                        "type": "directory",
                                        "name": "deep",
                                        "files": [{"type": "file", "name": "deep1.png"}, {"type": "file", "name": "deep2.png"}, {"type": "file", "name": "deep3.png"}],
                                    },
                                ],
                            },
                            {
                                "type": "directory",
                                "name": "icon-set",
                                "files": [{"type": "file", "name": "x.svg"}, {"type": "file", "name": "y.svg"}, {"type": "file", "name": "z.svg"}, {"type": "file", "name": "w.svg"}],
                            },
                        ]
                    },
                    "application/json",
                    {},
                )
            return 404, {"error": "no version"}, "application/json", {}

        # GitHub REST API (served over plain HTTP via network.json github_api)
        if path.startswith("/github-api/repos/"):
            if path.endswith("/contents"):
                repo = path.split("/repos/", 1)[1].split("/contents", 1)[0]
                if repo == "acme/fallback-repo":
                    return (
                        200,
                        [
                            {"type": "file", "name": "README.md", "path": "README.md"},
                            {"type": "dir", "name": ".github", "path": ".github"},
                            {"type": "dir", "name": "svg", "path": "svg"},
                            {"type": "dir", "name": "icons", "path": "icons"},
                        ],
                        "application/json",
                        {},
                    )
            if "/contents/" in path:
                return (
                    200,
                    [
                        {"type": "file", "name": "z.png", "path": "icons/z.png"},
                        {"type": "file", "name": "a.svg", "path": "icons/a.svg"},
                        {"type": "file", "name": "sprite.svg", "path": "icons/sprite.svg"},
                        {"type": "file", "name": "note.txt", "path": "icons/note.txt"},
                    ],
                    "application/json",
                    {},
                )
            if path.endswith("/repos/acme/icons"):
                return 200, {"id": 9001, "full_name": "acme/icons", "description": "  精选 SVG 图标库  "}, "application/json", {}
            if path.endswith("/repos/acme/fallback-repo"):
                return 200, {"id": 9002, "full_name": "acme/fallback-repo", "description": "Fallback repo desc"}, "application/json", {}
            return 404, {"message": "Not Found"}, "application/json", {}

        # CDN / raw image bytes
        if path.startswith("/jsdelivr-cdn/"):
            if path.endswith("icons/a.svg") or "fallback" in path:
                return 404, b"cdn-miss", "text/plain", {}
            return 200, PNG_BYTES, "image/png", {}
        if path.startswith("/github-raw/"):
            if path.endswith(".svg"):
                return 200, SVG_BYTES, "image/svg+xml; charset=utf-8", {}
            return 200, PNG_BYTES, "image/png", {}

        # JSON manifest fixtures hosted on public asset host via HTTP proxy
        if path.startswith("/manifest/"):
            return self._public_asset(path)

        return 200, {"ok": True, "path": path}, "application/json", {}

    def _public_asset(self, path: str) -> tuple[int, Any, str, dict[str, str]]:
        if path == "/manifest/good.json":
            manifest = {
                "name": "RexHub Test Icons",
                "description": "  云端彩色图标合集 · 2026  ",
                "icons": [
                    {"name": "Alpha", "url": "http://raw.githubusercontent.com/assets/lib/alpha.png"},
                    {"name": "   ", "url": "http://raw.githubusercontent.com/assets/lib/beta.svg"},
                    {"name": "", "url": "http://raw.githubusercontent.com/assets/lib/gamma.webp"},
                    {"name": "relative-skip", "url": "./relative.png"},
                    "not-an-object",
                    {"name": "empty-url-skip", "url": ""},
                ],
            }
            return 200, manifest, "application/json", {}
        if path == "/manifest/empty.json":
            return 200, {"description": "empty", "icons": []}, "application/json", {}
        if path == "/manifest/no-icons.json":
            return 200, {"description": "broken"}, "application/json", {}
        if path == "/manifest/bad-json.json":
            return 200, b"{not-valid-json", "application/json", {}
        if path == "/manifest/http404.json":
            return 404, {"error": "missing manifest"}, "application/json", {}
        if path == "/manifest/ssrf-redirect.json":
            return 302, b"", "text/plain", {"Location": "http://127.0.0.1:1/private-manifest.json"}
        if path == "/manifest/hop1.json":
            return 302, b"", "text/plain", {"Location": "hop2.json"}
        if path == "/manifest/hop2.json":
            return 302, b"", "text/plain", {"Location": "good.json"}
        if path == "/manifest/loop.json":
            return 302, b"", "text/plain", {"Location": "loop.json"}
        if path == "/redirect/loop.png":
            return 302, b"", "text/plain", {"Location": "loop.png"}
        if path == "/manifest/redirect-internal.json":
            return 200, {"icons": [{"name": "r", "url": "http://raw.githubusercontent.com/redirect/private.png"}]}, "application/json", {}
        if path == "/manifest/redirect-hop.json":
            return 200, {"icons": [{"name": "r", "url": "http://raw.githubusercontent.com/redirect/to-svg.png"}]}, "application/json", {}
        if path.endswith("alpha.png") or path.endswith("no-ct.png") or path.endswith("%E5%9B%BE%E6%A0%87%201.png"):
            if path.endswith("no-ct.png"):
                return 200, PNG_BYTES, "", {}
            return 200, PNG_BYTES, "image/png", {}
        if path.endswith("beta.svg") or path.endswith("/to-svg.png"):
            if "to-svg" in path:
                return 302, b"", "text/plain", {"Location": "http://cdn.jsdelivr.net/assets/final-icon.svg"}
            return 200, SVG_BYTES, "image/svg+xml", {}
        if path.endswith("final-icon.svg"):
            return 200, SVG_BYTES, "image/svg+xml; charset=utf-8", {}
        if path.endswith("gamma.webp"):
            return 200, WEBP_BYTES, "image/webp", {}
        if path.endswith("/not-image.png"):
            return 200, b"<html>not an image</html>", "text/plain; charset=utf-8", {}
        if path.endswith("/http500.png"):
            return 500, b"upstream asset failed", "text/plain", {}
        if path.endswith("/private.png"):
            return 302, b"", "text/plain", {"Location": "http://127.0.0.1:1/secret.png"}
        return 200, PNG_BYTES, "image/png", {}

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=3)


# ---------------------------------------------------------------------------
# Process isolation
# ---------------------------------------------------------------------------

PY_BOOTSTRAP = r"""
import os, socket, sys

_allowed = {x.strip() for x in os.environ.get("TEST_ALLOW_IPS", "127.0.0.1,::1").split(",") if x.strip()}
_orig_connect = socket.socket.connect
_orig_connect_ex = socket.socket.connect_ex

def _check_address(address):
    if not isinstance(address, tuple):
        return
    host, port = address[0], address[1]
    ips = set()
    try:
        for info in socket.getaddrinfo(host, port, type=socket.SOCK_STREAM):
            ips.add(str(info[4][0]).split("%")[0])
    except Exception:
        ips = {str(host)}
    for ip in ips:
        if ip not in _allowed:
            raise PermissionError(f"sandbox blocked non-loopback connect: {address} (resolved {ip})")

def _guard_connect(self, address):
    _check_address(address)
    return _orig_connect(self, address)

def _guard_connect_ex(self, address):
    try:
        _check_address(address)
    except PermissionError:
        return 13
    return _orig_connect_ex(self, address)

socket.socket.connect = _guard_connect
socket.socket.connect_ex = _guard_connect_ex

# Redirect fixed production HTTPS upstream URLs to our local mock HTTP server while
# preserving path and query. This only lives inside the sandbox child process.
import httpx
_mock_base = os.environ["REXHUB_MOCK_BASE"]
_tmdb_ep = os.environ.get("REXHUB_TMDB_TEST_ENDPOINT") or (_mock_base + "/3/search/multi")
_prefix_map = sorted([
    ("https://api.themoviedb.org/3/search/multi", _tmdb_ep),
    ("https://data.jsdelivr.com/v1/packages/gh", _mock_base + "/jsdelivr-data"),
    ("https://cdn.jsdelivr.net/gh", _mock_base + "/jsdelivr-cdn"),
    ("https://raw.githubusercontent.com", _mock_base + "/github-raw"),
    ("https://httpbin.org/ip", "http://proxy-sample.test/ip"),
    ("https://api.ipify.org", "http://proxy-sample.test/ipify"),
    ("https://api.themoviedb.org/3", "http://proxy-sample.test/tmdb"),
], key=lambda kv: -len(kv[0]))

def _rewrite_url(url):
    s = str(url)
    for old, new in _prefix_map:
        if s.startswith(old):
            # TMDB test endpoint is a complete URL
            if old == "https://api.themoviedb.org/3/search/multi":
                return new
            return new + s[len(old):]
    return s

_orig_async_request = httpx.AsyncClient.request
async def _patched_async_request(self, method, url, *args, **kwargs):
    return await _orig_async_request(self, method, _rewrite_url(url), *args, **kwargs)
httpx.AsyncClient.request = _patched_async_request

_orig_sync_request = httpx.Client.request
def _patched_sync_request(self, method, url, *args, **kwargs):
    return _orig_sync_request(self, method, _rewrite_url(url), *args, **kwargs)
httpx.Client.request = _patched_sync_request

import uvicorn
from app.main import app

config = uvicorn.Config(
    app,
    host="127.0.0.1",
    port=int(os.environ["TEST_PORT"]),
    log_level="warning",
    access_log=False,
    lifespan="on",
)
server = uvicorn.Server(config)
server.run()
"""


class Instance:
    def __init__(
        self,
        kind: str,
        base: Path,
        meta_db: Path,
        port: int,
        root_dir: Path,
        extra_env: dict[str, str] | None = None,
    ) -> None:
        self.kind = kind
        self.base = base
        self.meta_db = meta_db
        self.port = port
        self.root_dir = root_dir  # used for tmp-path normalization
        self.rexhub_data_dir = (
            base / "py-rexhub-data" if kind == "python" else base / "rs-rexhub-data"
        )
        self.backups_dir = (
            root_dir / "backups" if kind == "python" else base / "rs-root" / "backups"
        )
        self.extra_env = extra_env or {}
        self.proc: subprocess.Popen[str] | None = None
        self.log_path = base / f"{kind}.log"
        self._log_fh = None

    @property
    def base_url(self) -> str:
        return f"{PY_BASE_URL}:{self.port}"

    def start(self, rust_bin: Path | None = None) -> None:
        env = os.environ.copy()
        for k in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            env[k] = "http://127.0.0.1:1"
        env["NO_PROXY"] = "127.0.0.1,localhost"
        env["no_proxy"] = "127.0.0.1,localhost"
        env["SNS_META_DB"] = str(self.meta_db)
        env["REXHUB_DATA_DIR"] = str(self.rexhub_data_dir)
        env["SNS_CORS_ORIGINS"] = "*"
        env["SNS_COOKIE_SECURE"] = ""
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env.update(self.extra_env)
        self.rexhub_data_dir.mkdir(parents=True, exist_ok=True)
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self._log_fh = open(self.log_path, "w", encoding="utf-8")

        if self.kind == "python":
            pyroot = self.base / "py" / "pyroot"
            env["PYTHONPATH"] = str(pyroot / "api")
            env["TEST_PORT"] = str(self.port)
            env["TEST_ALLOW_IPS"] = "127.0.0.1,::1"
            script = pyroot / "_rich_sandbox_server.py"
            script.write_text(PY_BOOTSTRAP, encoding="utf-8")
            cmd = [str(VENV_PY), str(script)]
            cwd = str(pyroot / "api")
        else:
            assert rust_bin is not None
            env["REXHUB_BIND_ADDR"] = f"127.0.0.1:{self.port}"
            env["REXHUB_APP_ROOT"] = str(self.base / "rs-root")
            env["RUST_LOG"] = "warn"
            cmd = [str(rust_bin)]
            cwd = str(self.base)

        self.proc = subprocess.Popen(
            cmd, cwd=cwd, env=env, stdout=self._log_fh, stderr=subprocess.STDOUT
        )
        deadline = time.monotonic() + 60.0
        if self.kind == "python":
            probe_path = "/health"
        else:
            probe_path = "/api/auth/status" if rust_bin and rust_bin.name == "diff_auth" else "/api/settings/tmdb"
        last_err = ""
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"{self.kind} exited rc={self.proc.returncode}:\n{self.tail_log()}"
                )
            try:
                st, _, _ = http_request(self.base_url, "GET", probe_path, timeout=1.0)
                if st == 200:
                    return
            except Exception as exc:  # noqa: BLE001
                last_err = str(exc)
            time.sleep(0.1)
        raise RuntimeError(f"{self.kind} failed to become healthy: {last_err}\n{self.tail_log()}")

    def tail_log(self, n: int = 80) -> str:
        if not self.log_path.exists():
            return ""
        return "\n".join(self.log_path.read_text(errors="replace").splitlines()[-n:])

    def stop(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        if self._log_fh is not None:
            self._log_fh.close()
            self._log_fh = None


class Pair:
    """One Python reference instance + one Rust instance with identical initial state."""

    def __init__(
        self,
        root: Path,
        mock: RichMock,
        *,
        suite: str,
        settings: dict[str, Any] | None = None,
        seed_files: dict[str, Any] | None = None,
        seed_backups: dict[str, list[tuple[str, bytes, int]]] | None = None,
        empty_users: bool = False,
        extra_env: dict[str, str] | None = None,
        db_mutator: Any = None,
    ) -> None:
        self.root = root
        self.mock = mock
        self.suite = suite
        self.tmp = Path(tempfile.mkdtemp(prefix=f"{suite}-", dir=str(root)))

        py_root = prepare_python_tree(self.tmp / "py")
        # Rust root_dir for tmp normalization: use an explicit subdir for meta_db/backups.
        rs_root = self.tmp / "rs-work"
        rs_root.mkdir(parents=True, exist_ok=True)

        py_db = self.tmp / "py-meta.db"
        rs_db = self.tmp / "rs-meta.db"
        create_seeded_db(py_db, settings or {})
        shutil.copy2(py_db, rs_db)
        if empty_users:
            for db in (py_db, rs_db):
                conn = sqlite3.connect(db)
                conn.executescript(
                    "DELETE FROM api_tokens; DELETE FROM sessions; DELETE FROM users;"
                )
                conn.commit()
                conn.close()
        if db_mutator is not None:
            for db in (py_db, rs_db):
                conn = sqlite3.connect(db)
                db_mutator(conn)
                conn.commit()
                conn.close()

        py_rex_data = self.tmp / "py-rexhub-data"
        rs_rex_data = self.tmp / "rs-rexhub-data"
        py_rex_data.mkdir(parents=True, exist_ok=True)
        rs_rex_data.mkdir(parents=True, exist_ok=True)
        for name, content in (seed_files or {}).items():
            for d in (py_rex_data, rs_rex_data):
                (d / name).write_text(
                    json.dumps(content, ensure_ascii=False, indent=2), encoding="utf-8"
                )

        for kind_name, entries in (seed_backups or {}).items():
            # Python ROOT = pyroot (parents[3] of pyroot/api/app/core/db.py)
            py_bdir = py_root / "backups" / kind_name
            rs_bdir = self.tmp / "rs-root" / "backups" / kind_name
            for d in (py_bdir, rs_bdir):
                d.mkdir(parents=True, exist_ok=True)
                for fname, blob, mtime in entries:
                    p = d / fname
                    if fname.endswith(".dir"):
                        # special marker for directory named *.zip handled below
                        (d / fname[:-4]).mkdir(exist_ok=True)
                        os.utime(d / fname[:-4], (mtime, mtime))
                        continue
                    p.write_bytes(blob)
                    os.utime(p, (mtime, mtime))

        # Also ensure pyroot/data exists (init_db touches data_dir()).
        (py_root / "data").mkdir(parents=True, exist_ok=True)

        env = {
            "REXHUB_MOCK_BASE": mock.base_url,
            "REXHUB_TMDB_TEST_ENDPOINT": f"{mock.base_url}/3/search/multi",
            "REXHUB_ICON_JSDELIVR_DATA": f"{mock.base_url}/jsdelivr-data",
            "REXHUB_ICON_JSDELIVR_CDN": f"{mock.base_url}/jsdelivr-cdn",
            "REXHUB_ICON_GITHUB_RAW": f"{mock.base_url}/github-raw",
            "REXHUB_PROXY_SAMPLE_URLS": (
                "http://proxy-sample.test/ip,"
                "http://proxy-sample.test/ipify?format=json,"
                "http://proxy-sample.test/tmdb"
            ),
        }
        env.update(extra_env or {})

        self.py = Instance(
            "python", self.tmp, py_db, make_free_port(), self.tmp, extra_env=dict(env)
        )
        self.rs = Instance(
            "rust", self.tmp, rs_db, make_free_port(), self.tmp, extra_env=dict(env)
        )
        self.py_rex_data = py_rex_data
        self.rs_rex_data = rs_rex_data
        self._closed = False
        self.py.start()
        try:
            bin_name = "diff_auth" if suite.startswith("auth") else "diff_system"
            rust_bin = TARGET_DIR / "debug" / "examples" / bin_name
            if not rust_bin.is_file():
                rust_bin = TARGET_DIR / "examples" / bin_name
            self.rs.start(rust_bin)
        except Exception:
            self.py.stop()
            raise

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        self.rs.stop()
        self.py.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def __enter__(self) -> "Pair":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()


# ---------------------------------------------------------------------------
# Comparison engine
# ---------------------------------------------------------------------------

TS_SQL_RE = re.compile(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$")
TS_ISO_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
URLSAFE_TOKEN_RE = re.compile(r"^[A-Za-z0-9_-]{43}$")


class Reporter:
    def __init__(self) -> None:
        self.diffs: list[dict[str, Any]] = []
        self.requests = 0
        self.pairs = 0
        self.success_nonempty = 0
        self.flow_checks = 0
        self.upstream_checks = 0
        self.whitelist_hits: dict[str, int] = {}
        self.scenarios: list[str] = []

    def diff(self, label: str, msg: str, detail: Any = None) -> None:
        self.diffs.append({"label": label, "message": msg, "detail": detail})
        print(f"  [DIFF] {label}: {msg}" + (f" | {repr(detail)[:500]}" if detail is not None else ""))

    def whitelist(self, reason: str) -> None:
        self.whitelist_hits[reason] = self.whitelist_hits.get(reason, 0) + 1


def _is_volatile_sql_ts(key: str, v: Any) -> bool:
    return key in ("created_at", "last_used_at", "expires_at") and isinstance(v, str) and bool(TS_SQL_RE.match(v))


def compare_json(rep: Reporter, label: str, a: Any, b: Any, path: str = "$") -> None:
    if a is None or b is None:
        if a is not b:
            # Non-null last_used_at on both is handled below only if both non-null.
            rep.diff(label, f"type/null mismatch at {path}", {"py": a, "rs": b})
        return
    if isinstance(a, bool) or isinstance(b, bool):
        if type(a) is not type(b) or a != b:
            rep.diff(label, f"value mismatch at {path}", {"py": a, "rs": b})
        return
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        if path.endswith(".updated_at") and isinstance(a, int) and isinstance(b, int) and abs(a - b) <= 5:
            return
        if type(a) is not type(b) or a != b:
            rep.diff(label, f"numeric mismatch at {path}", {"py": a, "rs": b})
        return
    if type(a) is not type(b):
        rep.diff(label, f"type mismatch at {path}", {"py_type": type(a).__name__, "rs_type": type(b).__name__, "py": a, "rs": b})
        return
    if isinstance(a, dict):
        ka, kb = set(a.keys()), set(b.keys())
        if ka != kb:
            rep.diff(label, f"key set mismatch at {path}", {"only_py": sorted(ka - kb), "only_rs": sorted(kb - ka)})
        for k in sorted(ka & kb):
            compare_json(rep, label, a[k], b[k], f"{path}.{k}")
        return
    if isinstance(a, list):
        if len(a) != len(b):
            rep.diff(label, f"list length mismatch at {path}", {"py_len": len(a), "rs_len": len(b)})
        for i, (x, y) in enumerate(zip(a, b)):
            compare_json(rep, label, x, y, f"{path}[{i}]")
        return
    if isinstance(a, str):
        key = path.rsplit(".", 1)[-1]
        if key in ("created_at", "last_used_at", "expires_at") and TS_SQL_RE.match(a):
            compare_json_ts(rep, label, a, b, path)
            return
        if key == "updated_at" and TS_ISO_RE.match(a):
            compare_json_ts_iso(rep, label, a, b, path)
            return
        if key == "token":
            check_token_relationship(rep, label, a, b, path)
            return
        if key == "prefix" and a.startswith("rxh_"):
            if not (a.startswith("rxh_") and len(a) == 10 and b.startswith("rxh_") and len(b) == 10):
                rep.diff(label, f"token prefix format mismatch at {path}", (a, b))
            return
        if a != b:
            rep.diff(label, f"string mismatch at {path}", {"py": a, "rs": b})
        return
    if a != b:
        rep.diff(label, f"scalar mismatch at {path}", {"py": a, "rs": b})


def _parse_sql_ts(s: str) -> dt.datetime:
    return dt.datetime.strptime(s, "%Y-%m-%d %H:%M:%S").replace(tzinfo=dt.timezone.utc)


def compare_json_ts(rep: Reporter, label: str, a: str, b: str, path: str) -> None:
    if not TS_SQL_RE.match(b):
        rep.diff(label, f"SQL timestamp format mismatch at {path}", (a, b))
        return
    da, db = _parse_sql_ts(a), _parse_sql_ts(b)
    now = dt.datetime.now(dt.timezone.utc)
    if abs((now - da).total_seconds()) > 600 or abs((now - db).total_seconds()) > 600:
        # Seeded fixture timestamps far in the past (e.g. 2099) are equal already; only normalize near-now.
        if a != b:
            rep.diff(label, f"non-clock SQL timestamp mismatch at {path}", (a, b))
        return
    if abs((da - db).total_seconds()) > 10:
        rep.diff(label, f"SQL timestamps too far apart at {path}", (a, b))


def compare_json_ts_iso(rep: Reporter, label: str, a: str, b: str, path: str) -> None:
    if not TS_ISO_RE.match(b):
        rep.diff(label, f"ISO timestamp format mismatch at {path}", (a, b))
        return
    da = dt.datetime.strptime(a, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
    db = dt.datetime.strptime(b, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
    if abs((da - db).total_seconds()) > 10:
        rep.diff(label, f"ISO timestamps too far apart at {path}", (a, b))


def check_token_relationship(rep: Reporter, label: str, a: str, b: str, path: str) -> None:
    for tag, t in (("py", a), ("rs", b)):
        if t.startswith("rxh_"):
            if len(t) != 47 or not URLSAFE_TOKEN_RE.match(t[4:]):
                rep.diff(label, f"{tag} API token format bad at {path}", t)
        elif not URLSAFE_TOKEN_RE.match(t):
            rep.diff(label, f"{tag} session token format bad at {path}", t)


def normalize_cookie_for_compare(
    rep: Reporter, label: str, raw: str, body_json: Any, side: str
) -> str:
    parts = [p.strip() for p in raw.split(";")]
    head = parts[0]
    name, _, val = head.partition("=")
    if name != "sns_session":
        rep.diff(label, f"{side} unexpected cookie name {name}")
    raw_token = val.strip('"')
    if raw_token:
        if not URLSAFE_TOKEN_RE.match(raw_token):
            rep.diff(label, f"{side} cookie session token bad format", val)
        if isinstance(body_json, dict) and isinstance(body_json.get("data"), dict):
            bt = body_json["data"].get("token")
            if bt is not None and bt != raw_token:
                rep.diff(label, f"{side} Set-Cookie token != body data.token", (bt, raw_token))
    norm_parts = [f"{name}=<SESSION_TOKEN>" if raw_token else f"{name}=\"\""]
    attrs = []
    for attr in parts[1:]:
        if attr.lower().startswith("expires="):
            date_str = attr.split("=", 1)[1].strip('"')
            try:
                parsed = email.utils.parsedate_to_datetime(date_str)
                now_ts = dt.datetime.now(dt.timezone.utc).timestamp()
                if abs(parsed.timestamp() - now_ts) > 180:
                    rep.diff(label, f"{side} cookie expires too far from now", date_str)
            except Exception as exc:
                rep.diff(label, f"{side} cookie expires unparseable: {exc}", date_str)
            attrs.append("expires=<EXPIRES>")
        else:
            attrs.append(attr)
    # Keep attribute order exact; compare full string.
    norm_parts.extend(attrs)
    return "; ".join(norm_parts)


class Runner:
    def __init__(self, rep: Reporter, mock: RichMock) -> None:
        self.rep = rep
        self.mock = mock
        self.tokens: dict[str, tuple[str, str]] = {}

    def call(
        self,
        pair: Pair,
        label: str,
        method: str,
        path: str,
        *,
        headers: dict[str, str] | None = None,
        py_headers: dict[str, str] | None = None,
        rs_headers: dict[str, str] | None = None,
        body: Any = None,
        raw_body: bytes | None = None,
        timeout: float = 15.0,
        check_upstream: bool = True,
        detail_policy: str | None = None,
        latency_mask: bool = True,
        expect: tuple[int, Any] | None = None,
    ) -> tuple[tuple[int, dict[str, str], Any, Any], tuple[int, dict[str, str], Any, Any]]:
        """Execute same step on Python then Rust. Returns (py, rs) tuples of (status, hdrs, parsed, raw)."""
        self.rep.pairs += 1
        self.rep.requests += 2
        mc = self.mock.cursor()

        def send(inst: Instance, extra_hdrs: dict[str, str] | None, use_raw: bool) -> tuple[int, dict[str, str], Any, Any]:
            h = dict(headers or {})
            if extra_hdrs:
                h.update(extra_hdrs)
            payload: Any = body if not use_raw else raw_body
            if use_raw and "Content-Type" not in h:
                h["Content-Type"] = "application/json"
            try:
                st, hdrs, raw = http_request(inst.base_url, method, path, headers=h, body=payload, timeout=timeout)
            except Exception as exc:  # noqa: BLE001
                return -1, {"content-type": "text/plain"}, str(exc), str(exc).encode("utf-8")
            ct = hdrs.get("content-type", "")
            parsed: Any = None
            if "application/json" in ct:
                try:
                    parsed = json.loads(raw.decode("utf-8"))
                except Exception:
                    parsed = raw.decode("utf-8", "replace")
            else:
                parsed = raw
            if inst.kind == "python":
                # Reuse normalize_instance_body for instance path redaction on non-prefix payloads.
                if isinstance(parsed, (dict, list)) and b'"prefix"' not in raw:
                    parsed = normalize_instance_body(raw, ct, inst, False)
            else:
                if isinstance(parsed, (dict, list)) and b'"prefix"' not in raw:
                    parsed = normalize_instance_body(raw, ct, inst, False)
            return st, hdrs, parsed, raw

        py_res = send(pair.py, py_headers, raw_body is not None)
        rs_res = send(pair.rs, rs_headers, raw_body is not None)
        new_mock = self.mock.since(mc)

        p_st, p_h, p_b, p_raw = py_res
        r_st, r_h, r_b, r_raw = rs_res
        if p_st != r_st:
            self.rep.diff(label, "HTTP status mismatch", {"py": p_st, "rs": r_st, "py_body": p_b, "rs_body": r_b})
        if expect is not None:
            exp_st, exp_body = expect
            if p_st != exp_st or r_st != exp_st:
                self.rep.diff(label, f"expected HTTP {exp_st} not met", {"py": p_st, "rs": r_st})
            if exp_body is not None and p_b != exp_body and r_b != exp_body:
                pass  # detailed compare below

        for hname in ("content-type", "cache-control", "content-disposition", "www-authenticate", "retry-after"):
            pv = p_h.get(hname)
            rv = r_h.get(hname)
            if pv != rv:
                self.rep.diff(label, f"header {hname} mismatch", {"py": pv, "rs": rv})

        pc = p_h.get("set-cookie")
        rc = r_h.get("set-cookie")
        if (pc is None) != (rc is None):
            self.rep.diff(label, "Set-Cookie presence mismatch", {"py": pc, "rs": rc})
        elif pc is not None and rc is not None:
            pnc = normalize_cookie_for_compare(self.rep, label, pc, p_b, "py")
            rnc = normalize_cookie_for_compare(self.rep, label, rc, r_b, "rs")
            if pnc != rnc:
                self.rep.diff(label, "Set-Cookie attributes mismatch", {"py": pnc, "rs": rnc})

        if isinstance(p_b, (dict, list)) and isinstance(r_b, (dict, list)):
            self._compare_structures(label, p_b, r_b, detail_policy, latency_mask)
        elif p_b != r_b:
            self.rep.diff(label, "raw body mismatch", {"py_len": len(p_raw), "rs_len": len(r_raw)})

        # Non-empty success path accounting
        if p_st in (200, 201) and r_st in (200, 201):
            data = p_b.get("data", p_b) if isinstance(p_b, dict) else p_b
            nonempty = bool(data) and data != {"items": []}
            if isinstance(data, dict) and set(data.keys()) == {"items"} and isinstance(data["items"], list) and data["items"]:
                nonempty = True
            if isinstance(data, dict) and data.get("ok") is True:
                nonempty = True
            if nonempty:
                self.rep.success_nonempty += 1

        if check_upstream and new_mock:
            # Background flare monitor is kept disabled; verify upstream request parity.
            py_reqs: list[dict[str, Any]] = []
            rs_reqs: list[dict[str, Any]] = []
            # Requests arrive sequentially: first all Python's upstream calls, then Rust's.
            # Pair them by grouping on request sequence using structural signatures.
            sigs = [self._mock_sig(r) for r in new_mock]
            # Find split point minimizing multiset difference between first k and rest.
            best_split = None
            best_cost = 10**9
            from collections import Counter
            for k in range(len(sigs) + 1):
                c1, c2 = Counter(sigs[:k]), Counter(sigs[k:])
                cost = sum((c1 - c2).values()) + sum((c2 - c1).values())
                if cost < best_cost:
                    best_cost = cost
                    best_split = k
            k = best_split or 0
            py_reqs, rs_reqs = new_mock[:k], new_mock[k:]
            if py_reqs or rs_reqs:
                self.rep.upstream_checks += 1
                if len(py_reqs) != len(rs_reqs):
                    self.rep.diff(label, "upstream request count mismatch", {"py": len(py_reqs), "rs": len(rs_reqs), "paths_py": [r["path"] for r in py_reqs], "paths_rs": [r["path"] for r in rs_reqs]})
                else:
                    py_reqs = sorted(py_reqs, key=self._mock_sig)
                    rs_reqs = sorted(rs_reqs, key=self._mock_sig)
                    for i, (pr, rr) in enumerate(zip(py_reqs, rs_reqs)):
                        if pr["method"] != rr["method"] or pr["path"] != rr["path"] or pr["query_pairs"] != rr["query_pairs"]:
                            self.rep.diff(label, f"upstream request {i} target mismatch", {"py": (pr["method"], pr["raw_target"], pr["query_pairs"]), "rs": (rr["method"], rr["raw_target"], rr["query_pairs"])})
                        if pr["body"] != rr["body"]:
                            self.rep.diff(label, f"upstream request {i} JSON body mismatch", (pr["body"], rr["body"]))
                        for hk in ("authorization", "proxy-authorization"):
                            if pr["headers"].get(hk) != rr["headers"].get(hk):
                                self.rep.diff(label, f"upstream request {i} {hk} mismatch", (pr["headers"].get(hk), rr["headers"].get(hk)))

        return py_res, rs_res

    def _mock_sig(self, r: dict[str, Any]) -> tuple[Any, ...]:
        return (
            r["method"],
            r["path"],
            tuple(sorted(r["query_pairs"])),
            r["body"][:200],
        )

    def _compare_structures(
        self,
        label: str,
        p_b: Any,
        r_b: Any,
        detail_policy: str | None,
        latency_mask: bool,
    ) -> None:
        if detail_policy == "pg_driver" and isinstance(p_b, dict) and isinstance(r_b, dict):
            # Compare Envelope shell / error body keys; only driver-specific PG error tails
            # may differ (friendly Chinese mappings and status codes must match exactly).
            for k in set(p_b.keys()) | set(r_b.keys()):
                if k in ("message", "detail"):
                    pm, rm = p_b.get(k), r_b.get(k)
                    if pm == rm:
                        continue
                    if not (isinstance(pm, str) and isinstance(rm, str)) or not pm or not rm or "topsecret" in pm or "topsecret" in rm:
                        self.rep.diff(label, f"pg {k} mismatch/password leak", (pm, rm))
                        continue
                    if pm.startswith("导出失败：") or pm.startswith("导入失败："):
                        prefix = pm.split("：", 1)[0] + "："
                        if not rm.startswith(prefix):
                            self.rep.diff(label, f"{k} Chinese failure prefix mismatch", (pm, rm))
                        else:
                            self.rep.whitelist("pg_connection_error_tail")
                    elif pm[:1] and "\u4e00" <= pm[0] <= "\u9fff":
                        # Python mapped to a friendly Chinese message -> must be exact on Rust too
                        self.rep.diff(label, f"friendly Chinese PG message not matched on Rust", (pm, rm))
                    else:
                        self.rep.whitelist("pg_driver_raw_error_tail")
                else:
                    compare_json(self.rep, label, p_b.get(k), r_b.get(k), f"$.{k}")
            return

        if detail_policy == "json_decode" and isinstance(p_b, dict) and isinstance(r_b, dict):
            pm, rm = p_b.get("detail"), r_b.get("detail")
            if not (isinstance(pm, str) and isinstance(rm, str) and pm and rm and p_b.keys() == r_b.keys()):
                self.rep.diff(label, "bad manifest JSON error shape mismatch", (p_b, r_b))
            else:
                self.rep.whitelist("python_json_decoder_message")
            return

        if latency_mask:
            for side, obj in (("py", p_b), ("rs", r_b)):
                self._check_latency_values(obj, side, label)
            p_b = mask_latency_keys(p_b)
            r_b = mask_latency_keys(r_b)
        compare_json(self.rep, label, p_b, r_b)

    def _check_latency_values(self, obj: Any, side: str, label: str) -> None:
        if isinstance(obj, dict):
            for k, v in obj.items():
                if k == "latency":
                    if v is not None and (not isinstance(v, int) or isinstance(v, bool) or v < 0):
                        self.rep.diff(label, f"{side} invalid latency value", v)
                else:
                    self._check_latency_values(v, side, label)
        elif isinstance(obj, list):
            for item in obj:
                self._check_latency_values(item, side, label)

    def state_check(self, label: str, py_cond: bool, rs_cond: bool, detail: Any = None) -> None:
        self.rep.flow_checks += 1
        if not py_cond or not rs_cond:
            self.rep.diff(label, "state flow assertion failed on Python or Rust", detail)

    def assert_json_files(
        self, pair: Pair, label: str, rel_name: str
    ) -> None:
        py_p = pair.py_rex_data / rel_name
        rs_p = pair.rs_rex_data / rel_name
        self.rep.flow_checks += 1
        if py_p.exists() != rs_p.exists():
            self.rep.diff(label, f"JSON file existence mismatch {rel_name}", (py_p.exists(), rs_p.exists()))
            return
        if not py_p.exists():
            return
        py_val = json.loads(py_p.read_text("utf-8"))
        rs_val = json.loads(rs_p.read_text("utf-8"))

        def mask_epoch(v: Any, parent_key: str = "") -> Any:
            if isinstance(v, dict):
                return {k: mask_epoch(x, k) for k, x in v.items()}
            if isinstance(v, list):
                return [mask_epoch(x, parent_key) for x in v]
            if parent_key in ("updated_at",) and isinstance(v, int):
                now = int(time.time())
                # Freshly written timestamps vary by clock; untouched fixture epochs stay exact.
                if abs(now - v) <= 120:
                    return "<EPOCH_SEC>"
            return v

        compare_json(self.rep, label, mask_epoch(py_val), mask_epoch(rs_val), f"file:{rel_name}")
        # File permission check (0600 like Python _write)
        for tag, p in (("py", py_p), ("rs", rs_p)):
            mode = p.stat().st_mode & 0o777
            if mode != 0o600:
                self.rep.diff(label, f"{tag} {rel_name} mode expected 0600", oct(mode))

    def assert_setting_row(self, pair: Pair, label: str, key: str, expected: Any | None = None) -> None:
        self.rep.flow_checks += 1
        vals = []
        for db in (pair.py.meta_db, pair.rs.meta_db):
            conn = sqlite3.connect(db)
            row = conn.execute("SELECT value_json FROM app_settings WHERE key = ?", (key,)).fetchone()
            conn.close()
            vals.append(json.loads(row[0]) if row else None)
        compare_json(self.rep, label, vals[0], vals[1], f"app_settings.{key}")
        if expected is not None:
            compare_json(self.rep, label, vals[0], expected, f"app_settings.expected.{key}")


# Replace latency values structurally by key name
def mask_latency_keys(obj: Any, parent_key: str = "") -> Any:
    if isinstance(obj, dict):
        return {k: ("<LATENCY>" if k == "latency" and isinstance(v, int) and not isinstance(v, bool) and v >= 0 else mask_latency_keys(v, k)) for k, v in obj.items()}
    if isinstance(obj, list):
        return [mask_latency_keys(x, parent_key) for x in obj]
    return obj


def mk_multipart(field_name: str, filename: str, content: bytes, boundary: str = "----RexHubDiffBoundary42") -> tuple[bytes, str]:
    body = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="{field_name}"; filename="{filename}"\r\n'
        f"Content-Type: application/zip\r\n\r\n"
    ).encode("utf-8") + content + f"\r\n--{boundary}--\r\n".encode("utf-8")
    return body, f"multipart/form-data; boundary={boundary}"


def make_zip(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_STORED) as zf:
        for name, data in files.items():
            zf.writestr(name, data)
    return buf.getvalue()


def manifest_bytes(kind: str, fmt: str = "copy-binary-zip-v1", tables: list[dict[str, Any]] | None = None) -> bytes:
    m = {
        "kind": kind,
        "version": 1,
        "format": fmt,
        "createdAt": "2026-12-01T00:00:00Z",
        "database": "mockdb",
        "tables": tables if tables is not None else [{"name": "article", "rows": -1, "bytes": 16}],
    }
    return json.dumps(m, ensure_ascii=False, indent=2).encode("utf-8")


# ---------------------------------------------------------------------------
# rexhub-auth rich scenarios (15 endpoints, full state flows)
# ---------------------------------------------------------------------------

ADMIN_H = {"Authorization": "Bearer test-admin-token"}
USER_H = {"Authorization": "Bearer test-user-token"}


def auth_register_and_login(rep: Reporter, root: Path, mock: RichMock) -> None:
    name = "auth_register_login_cookie_flow"
    rep.scenarios.append(name)
    print(f"[SCENARIO] {name}")
    with Pair(root, mock, suite="auth-reg", empty_users=True) as pair:
        r = Runner(rep, mock)
        # 1. initial status (public)
        r.call(pair, f"{name}.status_empty", "GET", "/api/auth/status", expect=(200, None))
        # 2. Pydantic 422 vs store 400 boundaries (distinct XFF to isolate rate limit buckets)
        for idx, (uname, pw) in enumerate([
            ("", "Passw0rd!"),
            ("ab", "Passw0rd!"),
            ("a" * 33, "Passw0rd!"),
            ("a" * 65, "Passw0rd!"),
            ("bad-name", "Passw0rd!"),
            ("good_name", "1234567"),
            ("good_name", "p" * 129),
            ("中文用户名", "Passw0rd!"),
            ("good_name", "中" * 25),  # 25 chars <=128 but 75 utf8 bytes > 72
        ]):
            r.call(
                pair, f"{name}.reg_invalid_{idx}", "POST", "/api/auth/register",
                headers={"X-Forwarded-For": f"203.0.113.{10 + idx}"},
                body={"username": uname, "password": pw},
            )
        # 3. First admin creation with surrounding whitespace -> 201 + Set-Cookie
        (st, h, b, _), (rst, rh, rb, _) = r.call(
            pair, f"{name}.register_first_admin", "POST", "/api/auth/register",
            headers={"X-Forwarded-For": "203.0.113.50", "X-Forwarded-Proto": "https"},
            body={"username": "  RootAdmin  ", "password": "AdminPass!234"},
        )
        admin_tok_py, admin_tok_rs = b["data"]["token"], rb["data"]["token"]
        if b["data"]["username"] != "RootAdmin" or rb["data"]["username"] != "RootAdmin":
            rep.diff(name, "username not trimmed on first admin", (b, rb))
        # 4. Subsequent register forbidden (403 before store validation)
        r.call(pair, f"{name}.register_closed", "POST", "/api/auth/register", body={"username": "x", "password": "y"})
        r.call(pair, f"{name}.register_closed_valid", "POST", "/api/auth/register", body={"username": "another", "password": "Passw0rd!"})

        # 5. Login variants: case/whitespace, X-Forwarded-Proto https / http / comma chain
        r.call(pair, f"{name}.login_case_ws", "POST", "/api/auth/login", body={"username": "  rOOTaDMIN ", "password": "AdminPass!234"})
        r.call(
            pair, f"{name}.login_https_proto", "POST", "/api/auth/login",
            headers={"X-Forwarded-Proto": "https, http"},
            body={"username": "rootadmin", "password": "AdminPass!234"},
        )
        r.call(
            pair, f"{name}.login_http_proto", "POST", "/api/auth/login",
            headers={"X-Forwarded-Proto": "http"},
            body={"username": "ROOTADMIN", "password": "AdminPass!234"},
        )
        r.call(pair, f"{name}.login_wrong_pw", "POST", "/api/auth/login", body={"username": "rootadmin", "password": "wrong-password"})
        r.call(pair, f"{name}.login_unknown_user", "POST", "/api/auth/login", body={"username": "nobody", "password": "Passw0rd!"})

        # 6. /me via Bearer, Cookie, and Cookie-over-Bearer precedence
        r.call(
            pair, f"{name}.me_bearer", "GET", "/api/auth/me",
            py_headers={"Authorization": f"Bearer {admin_tok_py}"},
            rs_headers={"Authorization": f"Bearer {admin_tok_rs}"},
        )
        # Separate cookies per instance because session tokens differ!
        r.call(pair, f"{name}.me_cookie", "GET", "/api/auth/me", py_headers={"Cookie": f"sns_session={admin_tok_py}"}, rs_headers={"Cookie": f"sns_session={admin_tok_rs}"})
        r.call(pair, f"{name}.me_cookie_precedence", "GET", "/api/auth/me", py_headers={"Cookie": f"sns_session={admin_tok_py}"}, rs_headers={"Cookie": f"sns_session={admin_tok_rs}", "Authorization": "Bearer invalid-bearer"})
        r.call(pair, f"{name}.me_unauth", "GET", "/api/auth/me")

        # 7. Cookie secure flag with SNS_COOKIE_SECURE="" and XFF
        r.call(
            pair, f"{name}.login_xff_chain", "POST", "/api/auth/login",
            headers={"X-Forwarded-Proto": "https", "X-Forwarded-For": "198.51.100.7, 10.0.0.2"},
            body={"username": "rootadmin", "password": "AdminPass!234"},
        )

        # 8. Logout clears cookie & revokes session (use fresh sessions on each side)
        (lp, _, lb, _), (lr, _, lrb, _) = r.call(
            pair, f"{name}.login_for_logout", "POST", "/api/auth/login",
            body={"username": "rootadmin", "password": "AdminPass!234"},
        )
        tok_logout_py, tok_logout_rs = lb["data"]["token"], lrb["data"]["token"]
        r.call(
            pair, f"{name}.logout", "POST", "/api/auth/logout",
            py_headers={"Cookie": f"sns_session={tok_logout_py}"},
            rs_headers={"Cookie": f"sns_session={tok_logout_rs}"},
        )
        r.call(
            pair, f"{name}.me_after_logout_401", "GET", "/api/auth/me",
            py_headers={"Cookie": f"sns_session={tok_logout_py}"},
            rs_headers={"Cookie": f"sns_session={tok_logout_rs}"},
        )
        r.call(
            pair, f"{name}.logout_https_cookie", "POST", "/api/auth/logout",
            headers={"X-Forwarded-Proto": "https"},
            py_headers={"Cookie": f"sns_session={admin_tok_py}"},
            rs_headers={"Cookie": f"sns_session={admin_tok_rs}"},
        )

        # 9. Login rate limit boundary (10 allowed, 11th -> 429 + Retry-After: 60)
        statuses_py, statuses_rs = [], []
        for i in range(5):
            r.call(
                pair, f"{name}.register_ratelimit_fill_{i}", "POST", "/api/auth/register",
                headers={"X-Forwarded-For": "198.51.100.77"},
                body={"username": f"rluser{i}", "password": "Passw0rd!"},
            )
        for i in range(2):
            p, s = r.call(
                pair, f"{name}.register_ratelimit_check_{i}", "POST", "/api/auth/register",
                headers={"X-Forwarded-For": "198.51.100.77"},
                body={"username": f"rluser_extra{i}", "password": "Passw0rd!"},
            )
        # 5 register attempts from 198.51.100.77 all got 403 after initialization; 6th/7th must be 429.
        r.call(pair, f"{name}.status_after_register_rl", "GET", "/api/auth/status")
        for i in range(11):
            p, s = r.call(
                pair, f"{name}.login_ratelimit_shared_{i}", "POST", "/api/auth/login",
                headers={"X-Forwarded-For": "198.51.100.200"},
                body={"username": "rootadmin", "password": "AdminPass!234"},
            )
            statuses_py.append(p[0])
            statuses_rs.append(s[0])
        if statuses_py != statuses_rs or statuses_py[-1] != 429 or statuses_py[0] != 200:
            rep.diff(name, "login rate limit sequence wrong", (statuses_py, statuses_rs))

        # Keep initial admin token alive for sanity
        r.call(pair, f"{name}.status_has_users", "GET", "/api/auth/status", expect=(200, {"data": {"has_users": True}, "message": "ok", "status": 200}))


def auth_users_password_tokens(rep: Reporter, root: Path, mock: RichMock) -> None:
    name = "auth_users_password_api_tokens_flow"
    rep.scenarios.append(name)
    print(f"[SCENARIO] {name}")

    def seed_sessions(conn: sqlite3.Connection) -> None:
        # admin(id=1) has 2 valid sessions total after inserting 1 extra; user(id=2) has 1 valid + 1 expired + 1 revoked + 2 valid logins later
        conn.execute("INSERT INTO sessions(user_id,token_hash,expires_at,revoked_at) VALUES(2,'expired_hash','2000-01-01 00:00:00',NULL)")
        conn.execute("INSERT INTO sessions(user_id,token_hash,expires_at,revoked_at) VALUES(2,'revoked_hash','2099-01-01 00:00:00','2024-01-01 00:00:00')")
        conn.execute("INSERT INTO sessions(user_id,token_hash,expires_at,revoked_at) VALUES(2,'user_second_session','2099-01-01 00:00:00',NULL)")

    with Pair(root, mock, suite="auth-users", settings={"tmdb": {"apiKey": "k"}}, db_mutator=seed_sessions) as pair:
        r = Runner(rep, mock)
        # List users sessions count excludes expired/revoked
        r.call(pair, f"{name}.users_initial", "GET", "/api/auth/users", headers=ADMIN_H)
        r.call(pair, f"{name}.users_forbidden_nonadmin", "GET", "/api/auth/users", headers=USER_H)

        # Admin create user lifecycle
        created_ids: list[tuple[int, int]] = []
        (sp, _, bp, _), (sr, _, br, _) = r.call(
            pair, f"{name}.create_user_alice", "POST", "/api/auth/users", headers=ADMIN_H,
            body={"username": "  Alice_01 ", "password": "AlicePass!123", "is_admin": False},
        )
        uid_py, uid_rs = bp["data"]["id"], br["data"]["id"]
        if uid_py != uid_rs:
            rep.diff(name, "created user ids diverged", (uid_py, uid_rs))
        created_ids.append((uid_py, uid_rs))
        r.call(pair, f"{name}.create_duplicate_case", "POST", "/api/auth/users", headers=ADMIN_H, body={"username": "alice_01", "password": "AnotherPass1!"})
        for i, (uname, pw) in enumerate([
            ("ab", "Passw0rd!123"), ("a" * 33, "Passw0rd!123"), ("x-y", "Passw0rd!123"),
            ("validname2", "1234567"), ("validname3", "a" * 73),
        ]):
            r.call(pair, f"{name}.create_user_invalid_{i}", "POST", "/api/auth/users", headers=ADMIN_H, body={"username": uname, "password": pw})

        # Pydantic boundaries -> 422
        for i, body in enumerate([
            {"username": "", "password": "Passw0rd!"},
            {"username": "u" * 65, "password": "Passw0rd!"},
            {"username": "charlie", "password": ""},
            {"username": "charlie", "password": "p" * 129},
            {"username": 12345, "password": "Passw0rd!"},
            {"username": "charlie", "password": "Passw0rd!", "is_admin": "notabool"},
            {},
        ]):
            r.call(pair, f"{name}.create_user_422_{i}", "POST", "/api/auth/users", headers=ADMIN_H, body=body)

        # Alice logs in twice (2 sessions + existing seeded? Alice new user -> 2 sessions)
        alice_tokens_py, alice_tokens_rs = [], []
        for i in range(2):
            (sp, _, bp, _), (sr, _, br, _) = r.call(
                pair, f"{name}.alice_login_{i}", "POST", "/api/auth/login",
                body={"username": "ALICE_01", "password": "AlicePass!123"},
            )
            alice_tokens_py.append(bp["data"]["token"])
            alice_tokens_rs.append(br["data"]["token"])
        (up, _, ub_py, _), (ur, _, ub_rs, _) = r.call(pair, f"{name}.users_after_alice_sessions", "GET", "/api/auth/users", headers=ADMIN_H)
        for tag, rows in (("py", ub_py["data"]), ("rs", ub_rs["data"])):
            arow = next((x for x in rows if x["username"] == "Alice_01"), None)
            r.state_check(f"{name}.state_alice_2_sessions_{tag}", arow is not None and arow["sessions"] == 2 and arow["is_admin"] is False, True, arow)

        # Role change flow: promote Alice -> admin list order changes; self demote 400; demote Alice back
        r.call(pair, f"{name}.promote_alice", "PUT", f"/api/auth/users/{uid_py}/role", py_headers=ADMIN_H, rs_headers=ADMIN_H, body={"is_admin": True})
        (lp, _, lb_py, _), (lr, _, lb_rs, _) = r.call(pair, f"{name}.users_after_promote", "GET", "/api/auth/users", headers=ADMIN_H)
        r.state_check(
            f"{name}.state_alice_promoted",
            any(x["id"] == uid_py and x["is_admin"] is True for x in lb_py["data"]),
            any(x["id"] == uid_rs and x["is_admin"] is True for x in lb_rs["data"]),
        )
        r.call(pair, f"{name}.alice_admin_users_access", "GET", "/api/auth/users", py_headers={"Authorization": f"Bearer {alice_tokens_py[0]}"}, rs_headers={"Authorization": f"Bearer {alice_tokens_rs[0]}"})
        r.call(pair, f"{name}.demote_self_forbidden", "PUT", "/api/auth/users/1/role", headers=ADMIN_H, body={"is_admin": False})
        r.call(pair, f"{name}.demote_alice", "PUT", f"/api/auth/users/{uid_py}/role", headers=ADMIN_H, body={"is_admin": False})
        r.call(pair, f"{name}.alice_no_longer_admin", "GET", "/api/auth/users", py_headers={"Authorization": f"Bearer {alice_tokens_py[0]}"}, rs_headers={"Authorization": f"Bearer {alice_tokens_rs[0]}"})

        # Admin reset Alice password -> all Alice sessions revoked; old pw fails, new pw works
        r.call(pair, f"{name}.admin_reset_pw_self_forbidden", "POST", "/api/auth/users/1/password", headers=ADMIN_H, body={"new_password": "NewAdminPass!123"})
        r.call(pair, f"{name}.admin_reset_pw_alice", "POST", f"/api/auth/users/{uid_py}/password", headers=ADMIN_H, body={"new_password": "AliceReset!456"})
        for i in range(2):
            r.call(
                pair, f"{name}.alice_old_session_revoked_{i}", "GET", "/api/auth/me",
                py_headers={"Authorization": f"Bearer {alice_tokens_py[i]}"},
                rs_headers={"Authorization": f"Bearer {alice_tokens_rs[i]}"},
            )
        r.call(pair, f"{name}.alice_old_pw_login_401", "POST", "/api/auth/login", headers={"X-Forwarded-For": "203.0.113.61"}, body={"username": "alice_01", "password": "AlicePass!123"})
        (sp, _, bp, _), (sr, _, br, _) = r.call(
            pair, f"{name}.alice_new_pw_login", "POST", "/api/auth/login",
            headers={"X-Forwarded-For": "203.0.113.62"},
            body={"username": "alice_01", "password": "AliceReset!456"},
        )
        alice_tokens_py = [bp["data"]["token"]]
        alice_tokens_rs = [br["data"]["token"]]

        # Change password as Alice: wrong current, same password, other session revocation keeping current
        r.call(
            pair, f"{name}.alice_second_session", "POST", "/api/auth/login",
            headers={"X-Forwarded-For": "203.0.113.63"},
            body={"username": "alice_01", "password": "AliceReset!456"},
        )
        # Retrieve per-side second tokens from DB sessions by creating two explicit known sessions? Login response from separate calls:
        (sp, _, bp2, _), (sr, _, br2, _) = r.call(
            pair, f"{name}.alice_second_session_explicit", "POST", "/api/auth/login",
            headers={"X-Forwarded-For": "203.0.113.64"},
            body={"username": "alice_01", "password": "AliceReset!456"},
        )
        tok2_py, tok2_rs = bp2["data"]["token"], br2["data"]["token"]
        for i, (cur, new) in enumerate([
            ("WrongCurPass1!", "BrandNewPass!789"),
            ("AliceReset!456", "AliceReset!456"),
            ("AliceReset!456", "short"),
            ("AliceReset!456", "密" * 24 + "a"),  # 25 chars, 73 bytes -> >72 bytes
        ]):
            r.call(
                pair, f"{name}.change_pw_fail_{i}", "POST", "/api/auth/password",
                py_headers={"Authorization": f"Bearer {alice_tokens_py[0]}"},
                rs_headers={"Authorization": f"Bearer {alice_tokens_rs[0]}"},
                body={"current_password": cur, "new_password": new},
            )
        r.call(
            pair, f"{name}.change_pw_success", "POST", "/api/auth/password",
            py_headers={"Authorization": f"Bearer {alice_tokens_py[0]}"},
            rs_headers={"Authorization": f"Bearer {alice_tokens_rs[0]}"},
            body={"current_password": "AliceReset!456", "new_password": "BrandNewPass!789"},
        )
        r.call(
            pair, f"{name}.change_pw_current_kept", "GET", "/api/auth/me",
            py_headers={"Authorization": f"Bearer {alice_tokens_py[0]}"},
            rs_headers={"Authorization": f"Bearer {alice_tokens_rs[0]}"},
        )
        r.call(
            pair, f"{name}.change_pw_other_revoked", "GET", "/api/auth/me",
            py_headers={"Authorization": f"Bearer {tok2_py}"},
            rs_headers={"Authorization": f"Bearer {tok2_rs}"},
        )

        # Admin revoke user sessions (cannot self)
        r.call(pair, f"{name}.revoke_self_sessions_400", "POST", "/api/auth/users/1/sessions/revoke", headers=ADMIN_H)
        (sp, _, bp, _), (sr, _, br, _) = r.call(
            pair, f"{name}.revoke_revoke_count", "POST", f"/api/auth/users/{uid_py}/sessions/revoke", headers=ADMIN_H
        )
        if bp["data"]["revoked"] < 1:
            rep.diff(name, "expected at least 1 revoked session", bp)
        r.call(pair, f"{name}.revoke_missing_user_400", "POST", "/api/auth/users/999999/sessions/revoke", headers=ADMIN_H)

        # Delete user flow: non-admin forbidden, self delete 400, admin deletes Alice -> sessions gone
        r.call(pair, f"{name}.delete_self_400", "DELETE", "/api/auth/users/1", headers=ADMIN_H)
        r.call(pair, f"{name}.delete_alice_forbidden", "DELETE", f"/api/auth/users/{uid_py}", headers=USER_H)
        r.call(pair, f"{name}.delete_alice_ok", "DELETE", f"/api/auth/users/{uid_py}", headers=ADMIN_H)
        r.call(pair, f"{name}.delete_alice_again_400", "DELETE", f"/api/auth/users/{uid_py}", headers=ADMIN_H)
        (dp, _, db_py, _), (dr, _, db_rs, _) = r.call(pair, f"{name}.users_after_delete", "GET", "/api/auth/users", headers=ADMIN_H)
        r.state_check(
            f"{name}.state_alice_deleted",
            all(x["id"] != uid_py for x in db_py["data"]),
            all(x["id"] != uid_rs for x in db_rs["data"]),
        )

        # API tokens rich flow (as user id=2 and admin id=1 isolation)
        r.call(pair, f"{name}.api_tokens_initial_user", "GET", "/api/auth/api-tokens", headers=USER_H)
        r.call(pair, f"{name}.api_tokens_initial_admin", "GET", "/api/auth/api-tokens", headers=ADMIN_H)
        created_tok_ids: list[tuple[int, int]] = []
        raw_tokens: list[tuple[str, str]] = []
        for i, label_name in enumerate(["  CI 机器人令牌  ", "x" * 40]):
            (sp, _, bp, _), (sr, _, br, _) = r.call(
                pair, f"{name}.create_api_token_{i}", "POST", "/api/auth/api-tokens", headers=USER_H,
                body={"name": label_name},
            )
            for side, data in (("py", bp["data"]), ("rs", br["data"])):
                tok = data["token"]
                if not tok.startswith("rxh_") or len(tok) != 47 or data["prefix"] != tok[:10]:
                    rep.diff(name, f"{side} token/prefix relationship violated", data)
                if set(data.keys()) != {"id", "name", "prefix", "scope", "expires_at", "created_at", "last_used_at", "token"}:
                    rep.diff(name, f"{side} create token response keys wrong", sorted(data.keys()))
            if bp["data"]["name"] != br["data"]["name"]:
                rep.diff(name, "token trimmed name mismatch", (bp, br))
            created_tok_ids.append((bp["data"]["id"], br["data"]["id"]))
            raw_tokens.append((bp["data"]["token"], br["data"]["token"]))

        # Validate trimmed label boundary
        for i, nm in enumerate(["   ", "y" * 41, ""]):
            r.call(pair, f"{name}.create_api_token_bad_{i}", "POST", "/api/auth/api-tokens", headers=USER_H, body={"name": nm})

        # Use API token as Bearer on /me (triggers last_used_at update on both)
        r.call(
            pair, f"{name}.api_token_bearer_me", "GET", "/api/auth/me",
            py_headers={"Authorization": f"Bearer {raw_tokens[0][0]}"},
            rs_headers={"Authorization": f"Bearer {raw_tokens[0][1]}"},
        )
        r.call(pair, f"{name}.api_tokens_list_after_use", "GET", "/api/auth/api-tokens", headers=USER_H)

        # Cross-user isolation: admin cannot delete user's token
        r.call(pair, f"{name}.admin_cannot_delete_user_token", "DELETE", f"/api/auth/api-tokens/{created_tok_ids[0][0]}", headers=ADMIN_H)
        # User deletes token 0 -> subsequent Bearer fails -> delete again 404 -> list empty of token 0
        r.call(pair, f"{name}.delete_api_token_0", "DELETE", f"/api/auth/api-tokens/{created_tok_ids[0][0]}", headers=USER_H)
        r.call(
            pair, f"{name}.deleted_api_token_rejected", "GET", "/api/auth/me",
            py_headers={"Authorization": f"Bearer {raw_tokens[0][0]}"},
            rs_headers={"Authorization": f"Bearer {raw_tokens[0][1]}"},
        )
        r.call(pair, f"{name}.delete_api_token_0_again", "DELETE", f"/api/auth/api-tokens/{created_tok_ids[0][0]}", headers=USER_H)
        (tp, _, tb_py, _), (tr, _, tb_rs, _) = r.call(pair, f"{name}.api_tokens_final_user", "GET", "/api/auth/api-tokens", headers=USER_H)
        r.state_check(
            f"{name}.state_token0_absent_token1_present",
            [x["id"] for x in tb_py["data"]] == [created_tok_ids[1][0]],
            [x["id"] for x in tb_rs["data"]] == [created_tok_ids[1][1]],
        )

        # Path param int validation 422
        r.call(pair, f"{name}.path_user_id_422", "PUT", "/api/auth/users/not-an-int/role", headers=ADMIN_H, body={"is_admin": True})
        r.call(pair, f"{name}.path_token_id_422", "DELETE", "/api/auth/api-tokens/abc", headers=USER_H)

        # Malformed / non-object JSON bodies & multi-field 422 shapes
        for i, raw in enumerate([b"{bad", b"", b"null", b"[1]", b'"str"', b'{"username":123,"password":""}']):
            r.call(pair, f"{name}.login_raw_body_{i}", "POST", "/api/auth/login", raw_body=raw, headers={"Content-Type": "application/json", "X-Forwarded-For": f"198.18.0.{i + 1}"})
        r.call(pair, f"{name}.change_pw_multi_err_422", "POST", "/api/auth/password", raw_body=b'{"current_password":"","new_password":123}', py_headers=ADMIN_H, rs_headers=ADMIN_H)
        r.call(pair, f"{name}.role_bool_type_null_422", "PUT", "/api/auth/users/2/role", headers=ADMIN_H, body={"is_admin": None})
        r.call(pair, f"{name}.token_missing_name_422", "POST", "/api/auth/api-tokens", headers=USER_H, raw_body=b"{}")

        # Cookie parsing: duplicate sns_session cookie last wins; expired session rejected; Bearer scheme case
        exp_raw = "expired-session-token-abc123"
        import hashlib
        eh = hashlib.sha256(exp_raw.encode()).hexdigest()
        for db in (pair.py.meta_db, pair.rs.meta_db):
            conn = sqlite3.connect(db)
            conn.execute("INSERT INTO sessions(user_id,token_hash,expires_at) VALUES(1,?,?)", (eh, "2000-01-01 00:00:00"))
            conn.commit()
            conn.close()
        r.call(pair, f"{name}.me_expired_session_401", "GET", "/api/auth/me", headers={"Authorization": f"Bearer {exp_raw}"})
        r.call(
            pair, f"{name}.me_duplicate_cookie_last_wins", "GET", "/api/auth/me",
            py_headers={"Cookie": f"sns_session=bogus; sns_session=test-user-token"},
            rs_headers={"Cookie": f"sns_session=bogus; sns_session=test-user-token"},
        )
        r.call(pair, f"{name}.me_bearer_scheme_lower", "GET", "/api/auth/me", py_headers={"Authorization": "bearer test-admin-token"}, rs_headers={"Authorization": "bearer test-admin-token"})

    # Cookie Secure env override scenarios (fresh isolated instances per env)
    for override, expect_secure in [("true", True), ("no", False)]:
        sname = f"{name}_env_secure_{override}"
        rep.scenarios.append(sname)
        with Pair(root, mock, suite="auth-cookie-env", extra_env={"SNS_COOKIE_SECURE": override}) as pair:
            r2 = Runner(rep, mock)
            (sp, hp, bp, _), (sr, hr, br, _) = r2.call(
                pair, sname, "POST", "/api/auth/login",
                headers={"X-Forwarded-Proto": "http"},
                body={"username": "admin", "password": "Passw0rd!"},
            )
            ck = hp.get("set-cookie", "")
            if ("; Secure" in ck) != expect_secure:
                rep.diff(sname, "cookie Secure override mismatch with Python behavior", ck)


# ---------------------------------------------------------------------------
# rexhub-system rich scenarios (35 endpoints)
# ---------------------------------------------------------------------------


def sys_tmdb_and_network(rep: Reporter, root: Path, mock: RichMock) -> None:
    name = "sys_tmdb_network_rich_flow"
    rep.scenarios.append(name)
    print(f"[SCENARIO] {name}")
    lib_initial = {
        "proxyUrl": "http://olduser:oldpass@127.0.0.1:7890",
        "proxyEnabled": False,
        "proxyTargets": {"search": False, "115": True},
        "custom_preserve": {"nested": [1, 2, 3]},
        "flare_solverr_url": "127.0.0.1:8191/v1/",
        "flare_solverr_enabled": True,
    }
    settings = {"library": lib_initial, "tmdb": {"api_key": "stored_tmdb_api_key_abcdef123456"}}
    with Pair(root, mock, suite="sys-net", settings=settings, seed_files={"network.json": {"proxy": {"enabled": False}, "github_api": "https://api.github.com", "github_mirror": "", "github_token": ""}}) as pair:
        r = Runner(rep, mock)
        # TMDB public GET + key mask formats + PUT by regular user (require_user allows normal user!)
        r.call(pair, f"{name}.tmdb_get_configured", "GET", "/api/settings/tmdb")
        r.call(pair, f"{name}.tmdb_put_keep_old_user", "PUT", "/api/settings/tmdb", headers=USER_H, body={"apiKey": "   "})
        r.assert_setting_row(pair, f"{name}.tmdb_stored_keep", "tmdb", {"apiKey": "stored_tmdb_api_key_abcdef123456"})
        r.call(pair, f"{name}.tmdb_put_new_user", "PUT", "/api/settings/tmdb", headers=USER_H, body={"api_key": "  brand-new-tmdb-key-xyz98765  "})
        r.assert_setting_row(pair, f"{name}.tmdb_stored_new", "tmdb", {"apiKey": "brand-new-tmdb-key-xyz98765"})
        (_, _, tj_py, _), (_, _, tj_rs, _) = r.call(pair, f"{name}.tmdb_get_after_put", "GET", "/api/settings/tmdb")
        r.state_check(
            f"{name}.state_tmdb_hint_after_put",
            tj_py["data"].get("apiKeyHint") == "bran…8765",
            tj_rs["data"].get("apiKeyHint") == "bran…8765",
            (tj_py, tj_rs),
        )

        # TMDB test against local mock upstream (env endpoint override on Rust, prefix rewrite on Python)
        r.call(pair, f"{name}.tmdb_test_explicit_key", "POST", "/api/settings/tmdb/test", headers=USER_H, body={"apiKey": "explicit-live-key-123456789"})
        r.call(pair, f"{name}.tmdb_test_stored_fallback", "POST", "/api/settings/tmdb/test", headers=ADMIN_H, body={})
        r.call(pair, f"{name}.tmdb_test_zero_results", "POST", "/api/settings/tmdb/test", headers=USER_H, body={"apiKey": "zero-tmdb-key-0000"})
        r.call(pair, f"{name}.tmdb_test_401", "POST", "/api/settings/tmdb/test", headers=USER_H, body={"apiKey": "invalid-tmdb-key-01"})
        r.call(pair, f"{name}.tmdb_test_500", "POST", "/api/settings/tmdb/test", headers=USER_H, body={"apiKey": "broken-tmdb-key-500"})
        # Empty stored + empty draft -> 400
        r.call(pair, f"{name}.tmdb_put_initial_clear_check", "PUT", "/api/settings/tmdb", headers=ADMIN_H, body={"apiKey": ""})
        # Test when library proxy is disabled so TMDB test connects directly to mock HTTP

        # Network GET: stored proxy has auth, public shows host:port and active flags
        r.call(pair, f"{name}.network_get_initial", "GET", "/api/settings/network", headers=USER_H)
        # Merge proxy host:port preserving auth, explicit enabled True; flare disabled to keep monitor quiet
        r.call(
            pair, f"{name}.network_put_keep_auth_and_extra", "PUT", "/api/settings/network", headers=ADMIN_H,
            body={"proxyUrl": "127.0.0.1:7890", "proxyEnabled": True, "flareSolverrEnabled": False},
        )
        r.assert_setting_row(pair, f"{name}.library_merge_preserves_auth_and_custom", "library")
        conn_lib = sqlite3.connect(pair.py.meta_db)
        lib_py = json.loads(conn_lib.execute("SELECT value_json FROM app_settings WHERE key='library'").fetchone()[0])
        conn_lib.close()
        if lib_py.get("proxyUrl") != "http://olduser:oldpass@127.0.0.1:7890" or lib_py.get("custom_preserve") != {"nested": [1, 2, 3]} or "proxy_url" in lib_py or "flare_solverr_enabled" in lib_py:
            rep.diff(name, "library merge state semantic assertion failed", lib_py)

        r.call(pair, f"{name}.network_get_after_put1", "GET", "/api/settings/network", headers=USER_H)
        # Rich PUT with github settings and local mock FlareSolverr (keep flareSolverrEnabled False)
        r.call(
            pair, f"{name}.network_put_github_flare", "PUT", "/api/settings/network", headers=ADMIN_H,
            body={
                "proxyUrl": "http://127.0.0.1:7890/",
                "proxyEnabled": False,
                "flareSolverrUrl": f"{mock.base_url}/flare-ok/v1/",
                "flareSolverrEnabled": False,
                "githubApiUrl": f"{mock.base_url}/github-api/",
                "githubToken": "  ghp_localmocktoken987654321  ",
                "githubMirror": "https://ghfast.top/",
            },
        )
        r.assert_setting_row(pair, f"{name}.library_stored_after_put2", "library")
        r.assert_json_files(pair, f"{name}.network_json_file", "network.json")
        r.call(pair, f"{name}.network_get_github_token_set", "GET", "/api/settings/network", headers=USER_H)

        # Empty githubApiUrl clears on disk -> reads back default API URL
        r.call(
            pair, f"{name}.network_put_clear_github_api", "PUT", "/api/settings/network", headers=ADMIN_H,
            body={"githubApiUrl": "", "githubMirror": ""},
        )
        r.assert_json_files(pair, f"{name}.network_json_file_after_clear", "network.json")

        # Invalid draft URLs & github params
        for i, body in enumerate([
            {"proxyUrl": "ftp://127.0.0.1:21"},
            {"proxyUrl": "http://127.0.0.1"},
            {"proxyUrl": "http://127.0.0.1:99999"},
            {"proxyUrl": "http://127.0.0.1:0"},
            {"flareSolverrUrl": "https://127.0.0.1:8191"},
            {"flareSolverrUrl": "socks5://127.0.0.1:1080"},
            {"githubApiUrl": "not-a-url"},
            {"githubMirror": "https://evil-mirror.example.com"},
        ]):
            r.call(pair, f"{name}.network_put_invalid_{i}", "PUT", "/api/settings/network", headers=ADMIN_H, body=body)
        # network.json unchanged by failed save_github? Note save_github runs before proxy validation? Python validates proxy first.
        r.assert_json_files(pair, f"{name}.network_json_file_after_invalid", "network.json")

        # Proxy test via local mock HTTP proxy (absolute-URI HTTP sample URLs)
        for mode in ("json", "503", "nonjson"):
            mock.proxy_mode = mode
            r.call(
                pair, f"{name}.proxy_test_{mode}", "POST", "/api/settings/network/test", headers=ADMIN_H,
                body={"proxyUrl": mock.base_url},
            )
        mock.proxy_mode = "json"
        # Draft empty -> falls back to stored proxyUrl (currently http://127.0.0.1:7890 which is closed -> 502 friendly)
        r.call(pair, f"{name}.proxy_test_stored_unreachable", "POST", "/api/settings/network/test", headers=ADMIN_H, body={})
        r.call(pair, f"{name}.proxy_test_refused_port1", "POST", "/api/settings/network/test", headers=ADMIN_H, body={"proxyUrl": "http://127.0.0.1:1"})
        r.call(pair, f"{name}.proxy_test_with_auth", "POST", "/api/settings/network/test", headers=ADMIN_H, body={"proxyUrl": f"http://proxyuser:proxypass@127.0.0.1:{mock.port}"})

        # Clear stored proxy then test empty -> 400
        r.call(pair, f"{name}.network_clear_proxy", "PUT", "/api/settings/network", headers=ADMIN_H, body={"proxyUrl": ""})
        r.call(pair, f"{name}.proxy_test_empty_400", "POST", "/api/settings/network/test", headers=ADMIN_H, body={})

        # FlareSolverr tests against local mock endpoints
        for tag, suffix in [
            ("ok", "/flare-ok"),
            ("trailing_v1", "/flare-ok/v1"),
            ("ts_fallback", "/flare-ts"),
            ("empty_sessions", "/flare-empty-sessions"),
            ("err_status", "/flare-err"),
            ("http500", "/flare-http500"),
            ("nonjson_list", "/flare-nonjson"),
        ]:
            r.call(
                pair, f"{name}.flare_test_{tag}", "POST", "/api/settings/network/flare-test", headers=ADMIN_H,
                body={"flareSolverrUrl": f"{mock.base_url}{suffix}"},
            )
        r.call(pair, f"{name}.flare_test_refused_502", "POST", "/api/settings/network/flare-test", headers=ADMIN_H, body={"flareSolverrUrl": "http://127.0.0.1:1"})
        r.call(pair, f"{name}.flare_test_empty_400", "POST", "/api/settings/network/flare-test", headers=ADMIN_H, body={})

        # Network / Tmdb 422 type validations and non-object JSON bodies
        for i, body in enumerate([
            {"proxyUrl": 123}, {"proxyEnabled": "badbool"}, {"flareSolverrUrl": 12.5},
            {"proxyEnabled": None, "proxyUrl": None}, {"proxyUrl": 123, "flareSolverrUrl": True},
        ]):
            r.call(pair, f"{name}.network_put_type_{i}", "PUT", "/api/settings/network", headers=ADMIN_H, body=body)
        r.call(pair, f"{name}.network_put_nonobj_422", "PUT", "/api/settings/network", headers=ADMIN_H, body=[1, 2])
        r.call(pair, f"{name}.network_put_badjson_422", "PUT", "/api/settings/network", headers=ADMIN_H, raw_body=b"{bad")
        r.call(pair, f"{name}.tmdb_put_type_422", "PUT", "/api/settings/tmdb", headers=USER_H, body={"apiKey": 123})
        r.call(pair, f"{name}.tmdb_put_null_422", "PUT", "/api/settings/tmdb", headers=USER_H, body={"apiKey": None})
        r.call(pair, f"{name}.tmdb_put_badjson_422", "PUT", "/api/settings/tmdb", headers=USER_H, raw_body=b"{\"apiKey\": \"x\", \"y\": }")

        # TMDB hint char boundaries (1, 10, 11 chars and unicode char slicing)
        for i, key in enumerate(["x", "1234567890", "12345678901", "密钥密钥abcd1234中文"]):
            r.call(pair, f"{name}.tmdb_hint_put_{i}", "PUT", "/api/settings/tmdb", headers=USER_H, body={"apiKey": key})
            r.call(pair, f"{name}.tmdb_hint_get_{i}", "GET", "/api/settings/tmdb")

        # Normal user forbidden on admin network endpoints
        r.call(pair, f"{name}.network_put_user_403", "PUT", "/api/settings/network", headers=USER_H, body={"proxyEnabled": False})
        r.call(pair, f"{name}.flare_test_user_403", "POST", "/api/settings/network/flare-test", headers=USER_H, body={"flareSolverrUrl": mock.base_url})

        # Empty stored TMDB key scenario: overwrite DB settings directly for clean 400 branch
        for db in (pair.py.meta_db, pair.rs.meta_db):
            conn = sqlite3.connect(db)
            conn.execute("DELETE FROM app_settings WHERE key='tmdb'")
            conn.commit()
            conn.close()
        r.call(pair, f"{name}.tmdb_get_not_configured", "GET", "/api/settings/tmdb")
        r.call(pair, f"{name}.tmdb_test_no_key_400", "POST", "/api/settings/tmdb/test", headers=USER_H, body={"apiKey": ""})


def sys_icon_libraries(rep: Reporter, root: Path, mock: RichMock) -> None:
    name = "sys_icon_libraries_rich_proxy_and_github"
    rep.scenarios.append(name)
    print(f"[SCENARIO] {name}")
    settings = {
        "library": {"proxyUrl": mock.base_url, "proxyEnabled": True, "flareSolverrEnabled": False},
    }
    seed_appearance = {"icon_libraries": ["https://github.com/xushier/HD-Icons"], "other_key_keep": {"font": "large"}}
    with Pair(root, mock, suite="sys-icons", settings=settings, seed_files={"appearance.json": seed_appearance}) as pair:
        r = Runner(rep, mock)
        # 1. CRUD & file merge
        r.call(pair, f"{name}.get_seeded", "GET", "/api/settings/icon-libraries", headers=USER_H)
        r.call(
            pair, f"{name}.put_custom_list", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H,
            body={"urls": ["http://raw.githubusercontent.com/manifest/good.json", " https://github.com/acme/icons ", "https://github.com/acme/icons", "  "]},
        )
        r.assert_json_files(pair, f"{name}.appearance_json_preserve_other_key", "appearance.json")
        (_, _, ig_py, _), (_, _, ig_rs, _) = r.call(pair, f"{name}.get_after_custom_put", "GET", "/api/settings/icon-libraries", headers=USER_H)
        exp_urls = ["http://raw.githubusercontent.com/manifest/good.json", "https://github.com/acme/icons"]
        r.state_check(f"{name}.state_urls_dedup_trim", ig_py.get("urls") == exp_urls, ig_rs.get("urls") == exp_urls)
        r.call(pair, f"{name}.put_invalid_url", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": ["ftp://example.com/x"]})
        r.call(pair, f"{name}.put_too_many_400", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": [f"https://github.com/o/r{i}" for i in range(21)]})
        r.call(pair, f"{name}.put_non_string_422", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": [123]})
        r.call(pair, f"{name}.put_non_admin_403", "PUT", "/api/settings/icon-libraries", headers=USER_H, body={"urls": []})

        # 2. JSON manifest success via HTTP proxy (public hostname raw.githubusercontent.com)
        murl = urllib.parse.quote("http://raw.githubusercontent.com/manifest/good.json", safe="")
        r.call(pair, f"{name}.preview_json_good", "GET", f"/api/settings/icon-libraries/preview?url={murl}", headers=USER_H)
        r.call(pair, f"{name}.info_json_good", "GET", f"/api/settings/icon-libraries/info?url={murl}", headers=USER_H)
        r.call(pair, f"{name}.cover_json_good", "GET", f"/api/settings/icon-libraries/cover?url={murl}", headers=USER_H)
        r.call(pair, f"{name}.thumb_asset_png", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/assets/lib/alpha.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.thumb_asset_svg_ct", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/assets/lib/beta.svg', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.thumb_asset_webp", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/assets/lib/gamma.webp', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.asset_redirect_chain", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/redirect/to-svg.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.asset_non_image_400", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/assets/lib/not-image.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.asset_500_502", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/assets/lib/http500.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.asset_redirect_private_ssrf", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/redirect/private.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.asset_disallowed_host_400", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://example.com/a.png', safe='')}", headers=USER_H)

        # JSON error & SSRF cases
        for tag, raw_url in [
            ("empty_icons_cover", "http://raw.githubusercontent.com/manifest/empty.json"),
            ("no_icons", "http://raw.githubusercontent.com/manifest/no-icons.json"),
            ("bad_json", "http://raw.githubusercontent.com/manifest/bad-json.json"),
            ("http404", "http://raw.githubusercontent.com/manifest/http404.json"),
            ("ssrf_direct_local", f"http://127.0.0.1:{mock.port}/manifest/good.json"),
            ("ssrf_redirect", "http://raw.githubusercontent.com/manifest/ssrf-redirect.json"),
        ]:
            q = urllib.parse.quote(raw_url, safe="")
            r.call(pair, f"{name}.preview_{tag}", "GET", f"/api/settings/icon-libraries/preview?url={q}", headers=USER_H)
            r.call(pair, f"{name}.info_{tag}", "GET", f"/api/settings/icon-libraries/info?url={q}", headers=USER_H)
            if tag in ("empty_icons_cover", "bad_json", "ssrf_direct_local"):
                r.call(pair, f"{name}.cover_{tag}", "GET", f"/api/settings/icon-libraries/cover?url={q}", headers=USER_H)

        # 3. Disable proxy so GitHub repo flow via env-overridden CDN/data bases uses direct HTTP to mock
        r.call(pair, f"{name}.disable_library_proxy", "PUT", "/api/settings/network", headers=ADMIN_H, body={"proxyEnabled": False, "flareSolverrEnabled": False})
        # Set githubApiUrl to local mock GitHub API + token for Authorization header parity
        r.call(pair, f"{name}.set_github_api_mock", "PUT", "/api/settings/network", headers=ADMIN_H, body={"githubApiUrl": f"{mock.base_url}/github-api", "githubToken": "ghp_mocktoken123"})

        r.call(pair, f"{name}.gh_preview_jsdelivr", "GET", f"/api/settings/icon-libraries/preview?url={urllib.parse.quote('https://github.com/acme/icons', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.gh_preview_tie", "GET", f"/api/settings/icon-libraries/preview?url={urllib.parse.quote('https://github.com/acme/tie-repo', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.gh_preview_fallback_api", "GET", f"/api/settings/icon-libraries/preview?url={urllib.parse.quote('https://github.com/acme/fallback-repo', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.gh_thumb_jsdelivr_png", "GET", f"/api/settings/icon-libraries/thumb?repo=acme%2Ficons&path=icons%2Fb.png&ref=v2.3.4", headers=USER_H)
        r.call(pair, f"{name}.gh_thumb_fallback_raw_svg", "GET", f"/api/settings/icon-libraries/thumb?repo=acme%2Ficons&path=icons%2Fa.svg&ref=v2.3.4", headers=USER_H)
        r.call(pair, f"{name}.gh_thumb_default_ref", "GET", f"/api/settings/icon-libraries/thumb?repo=acme%2Ficons&path=icons%2Fb.png", headers=USER_H)
        r.call(pair, f"{name}.gh_cover_repo", "GET", f"/api/settings/icon-libraries/cover?url={urllib.parse.quote('https://github.com/acme/icons', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.gh_cover_fallback", "GET", f"/api/settings/icon-libraries/cover?url={urllib.parse.quote('https://github.com/acme/fallback-repo', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.gh_info_repo_desc", "GET", f"/api/settings/icon-libraries/info?url={urllib.parse.quote('https://github.com/acme/icons', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.gh_info_unknown_repo_empty", "GET", f"/api/settings/icon-libraries/info?url={urllib.parse.quote('https://github.com/acme/missing-info-repo', safe='')}", headers=USER_H)

        # Parameter validation / 422 / 400
        r.call(pair, f"{name}.preview_missing_url_422", "GET", "/api/settings/icon-libraries/preview", headers=USER_H)
        r.call(pair, f"{name}.thumb_missing_path_422", "GET", "/api/settings/icon-libraries/thumb?repo=acme/icons", headers=USER_H)
        r.call(pair, f"{name}.thumb_bad_ext_400", "GET", "/api/settings/icon-libraries/thumb?repo=acme/icons&path=icons%2Fa.txt", headers=USER_H)
        r.call(pair, f"{name}.thumb_repo_extra_slash_400", "GET", "/api/settings/icon-libraries/thumb?repo=acme&path=icons%2Fa.png", headers=USER_H)
        r.call(pair, f"{name}.preview_nonrepo_nonjson_400", "GET", f"/api/settings/icon-libraries/preview?url={urllib.parse.quote('https://example.com/foo', safe='')}", headers=USER_H)
        # Redirect-following manifest preview, relative Location, loop limits & default content-type via local HTTP proxy
        r.call(pair, f"{name}.enable_proxy_for_asset_cases", "PUT", "/api/settings/network", headers=ADMIN_H, body={"proxyEnabled": True})
        hop_url = urllib.parse.quote("http://raw.githubusercontent.com/manifest/hop1.json", safe="")
        loop_url = urllib.parse.quote("http://raw.githubusercontent.com/manifest/loop.json", safe="")
        r.call(pair, f"{name}.preview_json_relative_redirects", "GET", f"/api/settings/icon-libraries/preview?url={hop_url}", headers=USER_H)
        r.call(pair, f"{name}.preview_json_redirect_loop", "GET", f"/api/settings/icon-libraries/preview?url={loop_url}", headers=USER_H)
        r.call(pair, f"{name}.asset_missing_content_type_default_png", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/assets/lib/no-ct.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.asset_redirect_loop_502", "GET", f"/api/settings/icon-libraries/asset?url={urllib.parse.quote('http://raw.githubusercontent.com/redirect/loop.png', safe='')}", headers=USER_H)
        r.call(pair, f"{name}.disable_proxy_after_asset_cases", "PUT", "/api/settings/network", headers=ADMIN_H, body={"proxyEnabled": False})

        # Icon library CRUD empty-list persistence & non-object bodies
        r.call(pair, f"{name}.put_urls_empty_persist", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": []})
        (_, _, ue_py, _), (_, _, ue_rs, _) = r.call(pair, f"{name}.get_after_urls_empty", "GET", "/api/settings/icon-libraries", headers=USER_H)
        r.state_check(f"{name}.state_empty_urls_not_defaults", ue_py.get("urls") == [] and ue_py.get("defaults"), ue_rs.get("urls") == [] and ue_rs.get("defaults"))
        r.assert_json_files(pair, f"{name}.appearance_after_empty", "appearance.json")
        r.call(pair, f"{name}.put_missing_urls_default_empty", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={})
        r.call(pair, f"{name}.put_nonobj_icon_422", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body=[1])
        r.call(pair, f"{name}.put_urls_nonlist_422", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": "nope"})
        r.call(pair, f"{name}.put_multi_nonstring_422", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": ["ok", 1, None]})

        r.call(pair, f"{name}.thumb_unicode_quoted_path", "GET", f"/api/settings/icon-libraries/thumb?repo=acme/icons&path={urllib.parse.quote('icons/图标 1.png', safe='')}", headers=USER_H)

    # Read-time appearance.json filtering (duplicates, non-strings, invalid URLs skipped; explicit [] stays empty)
    seed_raw_app = {"icon_libraries": [" https://github.com/a/b ", "https://github.com/a/b", "javascript:x", 123, "http://ok.example/lib.json"], "keep": 1}
    with Pair(root, mock, suite="sys-icons-filter", seed_files={"appearance.json": seed_raw_app}) as pair2:
        r3 = Runner(rep, mock)
        r3.call(pair2, f"{name}.read_filter_mixed_appearance", "GET", "/api/settings/icon-libraries", headers=USER_H)
        r3.call(pair2, f"{name}.read_filter_put_preserves_other", "PUT", "/api/settings/icon-libraries", headers=ADMIN_H, body={"urls": ["http://ok.example/lib.json"]})
        r3.assert_json_files(pair2, f"{name}.appearance_filter_json", "appearance.json")


def sys_db_settings_and_backups(rep: Reporter, root: Path, mock: RichMock) -> None:
    name = "sys_resource_bitmagnet_db_and_backups"
    rep.scenarios.append(name)
    print(f"[SCENARIO] {name}")

    # Build deterministic zip fixtures (stored compression, fixed timestamps via utime)
    t_base = 1767225600  # 2026-01-01 00:00:00 UTC
    files_per_kind: dict[str, list[tuple[str, bytes, int]]] = {}
    for kind, allowed_table, other_kind in [
        ("resource-db", "article", "bitmagnet-db"),
        ("bitmagnet-db", "torrents", "resource-db"),
    ]:
        entries = [
            ("01-notzip.zip", b"this is definitely not a zip file but long enough to exceed sixty-four bytes limit" + b"x" * 20, t_base + 1),
            ("02-nomanifest.zip", make_zip({"data/x.bin": b"abc"}), t_base + 2),
            ("03-wrongkind.zip", make_zip({"manifest.json": manifest_bytes(other_kind)}), t_base + 3),
            ("04-badformat.zip", make_zip({"manifest.json": manifest_bytes(kind, fmt="wrong-format")}), t_base + 4),
            ("05-notables.zip", make_zip({"manifest.json": manifest_bytes(kind, tables=[])}), t_base + 5),
            ("06-badtables.zip", make_zip({"manifest.json": manifest_bytes(kind, tables=[{"name": "evil_a"}, {"name": "evil_b"}, {"name": "evil_c"}, {"name": "evil_d"}])}), t_base + 6),
            ("07-missingdata.zip", make_zip({"manifest.json": manifest_bytes(kind, tables=[{"name": allowed_table}])}), t_base + 7),
            ("08-validmanifest.zip", make_zip({"manifest.json": manifest_bytes(kind, tables=[{"name": allowed_table}]), f"data/{allowed_table}.bin": b"PGCOPY\n\xff\r\n\x00"}), t_base + 8),
            ("09-badmanifestjson.zip", make_zip({"manifest.json": b"{broken json", f"data/{allowed_table}.bin": b"abc"}), t_base + 9),
            ("10-listmanifest.zip", make_zip({"manifest.json": b"[1,2,3]", f"data/{allowed_table}.bin": b"abc"}), t_base + 10),
            ("11-version99.zip", make_zip({"manifest.json": manifest_bytes(kind).replace(b'"version": 1', b'"version": 99'), f"data/{allowed_table}.bin": b"abc"}), t_base + 11),
            (".hidden.zip", b"hidden", t_base + 12),
            ("notes.txt", b"ignore me", t_base + 13),
        ]
        files_per_kind[kind] = entries

    settings = {
        "resource_db": {"enabled": True, "dsn": "postgresql://dbuser:topsecret@127.0.0.1:1/resourcedb", "note": "初始备注"},
        "bitmagnet_db": {"enabled": False, "dsn": "", "note": "disabled"},
    }
    with Pair(root, mock, suite="sys-db", settings=settings, seed_backups=files_per_kind) as pair:
        r = Runner(rep, mock)
        for tag, prefix, hint in [
            ("resource", "/api/settings/resource-db", "连接被拒绝：请确认 Postgres 已启动且端口正确（色花常用 5435）"),
            ("bitmagnet", "/api/settings/bitmagnet-db", "连接被拒绝：请确认 Bitmagnet Postgres 已启动且端口正确（默认 5432）"),
        ]:
            # GET admin vs user (dsn masking)
            r.call(pair, f"{name}.{tag}_get_admin", "GET", prefix, headers=ADMIN_H)
            r.call(pair, f"{name}.{tag}_get_user", "GET", prefix, headers=USER_H)
            # PUT admin updates note/dsn/enabled; normal user sees masked dsn
            r.call(pair, f"{name}.{tag}_put_enable", "PUT", prefix, headers=ADMIN_H, body={"enabled": True, "dsn": "postgresql://dbuser:topsecret@127.0.0.1:1/testdb", "note": f"{tag} 新备注", "extra": "ignored"})
            r.assert_setting_row(pair, f"{name}.{tag}_db_setting_saved", "resource_db" if tag == "resource" else "bitmagnet_db")
            (_, _, ug_py, _), (_, _, ug_rs, _) = r.call(pair, f"{name}.{tag}_get_user_masked", "GET", prefix, headers=USER_H)
            r.state_check(
                f"{name}.{tag}_state_user_dsn_masked_configured_true",
                ug_py["data"]["dsn"] == "" and ug_py["data"]["configured"] is True,
                ug_rs["data"]["dsn"] == "" and ug_rs["data"]["configured"] is True,
            )
            r.call(pair, f"{name}.{tag}_put_user_403", "PUT", prefix, headers=USER_H, body={"enabled": False})

            # test DSN: empty 400, refused -> 200 ok:false exact hint, invalid string -> 200 ok:false (driver text)
            r.call(pair, f"{name}.{tag}_test_empty_400", "POST", f"{prefix}/test", headers=ADMIN_H, body={"dsn": "   "})
            p, s = r.call(pair, f"{name}.{tag}_test_refused", "POST", f"{prefix}/test", headers=ADMIN_H, body={"dsn": "postgresql://dbuser:topsecret@127.0.0.1:1/db"})
            for side, body in (("py", p[2]), ("rs", s[2])):
                if body != {"data": {"ok": False}, "message": hint, "status": 200}:
                    rep.diff(name, f"{side} refused DSN hint mismatch", body)
            r.call(pair, f"{name}.{tag}_test_bad_dsn_format", "POST", f"{prefix}/test", headers=ADMIN_H, body={"dsn": "postgresql://bad-dsn-without-host"}, detail_policy="pg_driver")
            r.call(pair, f"{name}.{tag}_test_unknown_host", "POST", f"{prefix}/test", headers=ADMIN_H, body={"dsn": "postgresql://u:topsecret@nonexistent-host-xyz.invalid:5432/db"}, detail_policy="pg_driver")

            # backups list (non-empty fixtures + dotfiles + txt filtering) & progress
            r.call(pair, f"{name}.{tag}_backups_list", "GET", f"{prefix}/backups", headers=ADMIN_H)
            r.call(pair, f"{name}.{tag}_progress_idle", "GET", f"{prefix}/backups/progress", headers=ADMIN_H)

            # import validation failures (all 400 before connecting PG, never touch real PG!)
            for fname in [
                "01-notzip.zip",
                "02-nomanifest.zip",
                "03-wrongkind.zip",
                "04-badformat.zip",
                "05-notables.zip",
                "06-badtables.zip",
                "07-missingdata.zip",
                "../escape.zip",
                ".hidden.zip",
                "nonexistent.zip",
            ]:
                r.call(pair, f"{name}.{tag}_import_reject_{fname}", "POST", f"{prefix}/backups/import", headers=ADMIN_H, body={"filename": fname})
                r.call(pair, f"{name}.{tag}_progress_after_reject_{fname}", "GET", f"{prefix}/backups/progress", headers=ADMIN_H)

            # Extra manifest edge cases & 422 body shapes
            r.call(pair, f"{name}.{tag}_import_bad_manifest_json", "POST", f"{prefix}/backups/import", headers=ADMIN_H, body={"filename": "09-badmanifestjson.zip"}, detail_policy="json_decode")
            r.call(pair, f"{name}.{tag}_import_list_manifest", "POST", f"{prefix}/backups/import", headers=ADMIN_H, body={"filename": "10-listmanifest.zip"})
            r.call(
                pair, f"{name}.{tag}_import_version99", "POST", f"{prefix}/backups/import",
                headers=ADMIN_H, body={"filename": "11-version99.zip"}, detail_policy="pg_driver",
            )
            for i, body in enumerate([{}, {"filename": ""}, {"filename": 12}, {"filename": None}, []]):
                r.call(pair, f"{name}.{tag}_import_422_{i}", "POST", f"{prefix}/backups/import", headers=ADMIN_H, body=body)
            r.call(
                pair, f"{name}.{tag}_put_dto_multi_422", "PUT", prefix, headers=ADMIN_H,
                body={"enabled": "badbool", "dsn": 12, "note": None},
            )
            r.call(pair, f"{name}.{tag}_test_dto_422", "POST", f"{prefix}/test", headers=ADMIN_H, body={"enabled": None, "dsn": [1]})
            r.call(pair, f"{name}.{tag}_upload_json_body_422", "POST", f"{prefix}/backups/upload-import", headers=ADMIN_H, body={})

            # 08-validmanifest passes zip validation, fails PG connect -> 500 with redacted detail (whitelist driver tail)
            r.call(
                pair, f"{name}.{tag}_import_pg_unreachable", "POST", f"{prefix}/backups/import",
                headers=ADMIN_H, body={"filename": "08-validmanifest.zip"},
                detail_policy="pg_driver",
            )
            r.call(pair, f"{name}.{tag}_progress_after_pg_fail", "GET", f"{prefix}/backups/progress", headers=ADMIN_H)

            # Upload import multipart rich failure cases (never PG on invalid zips)
            for fname in ["01-notzip.zip", "03-wrongkind.zip", "04-badformat.zip", "06-badtables.zip", "07-missingdata.zip", "08-validmanifest.zip", "09-badmanifestjson.zip", "10-listmanifest.zip"]:
                blob = (pair.tmp / "py" / "pyroot" / "backups" / ("resource-db" if tag == "resource" else "bitmagnet-db") / fname).read_bytes()
                mbody, ctype = mk_multipart("file", fname, blob)
                policy = "pg_driver" if fname == "08-validmanifest.zip" else ("json_decode" if fname == "09-badmanifestjson.zip" else None)
                r.call(
                    pair, f"{name}.{tag}_upload_reject_{fname}", "POST", f"{prefix}/backups/upload-import",
                    headers={"Content-Type": ctype}, raw_body=mbody, detail_policy=policy, timeout=25.0,
                )
            tiny_body, tiny_ct = mk_multipart("file", "tiny.zip", b"too-small")
            r.call(pair, f"{name}.{tag}_upload_too_small_400", "POST", f"{prefix}/backups/upload-import", headers={"Content-Type": tiny_ct}, raw_body=tiny_body)
            # Missing multipart file field
            empty_mp, empty_ct = mk_multipart("otherfield", "x.zip", b"data")
            r.call(pair, f"{name}.{tag}_upload_wrong_field_422", "POST", f"{prefix}/backups/upload-import", headers={"Content-Type": empty_ct}, raw_body=empty_mp)

            # Export with unreachable DSN -> 500 prefix & password redaction
            r.call(pair, f"{name}.{tag}_export_pg_unreachable", "POST", f"{prefix}/backups/export", headers=ADMIN_H, detail_policy="pg_driver", timeout=25.0)
            r.call(pair, f"{name}.{tag}_progress_after_export_fail", "GET", f"{prefix}/backups/progress", headers=ADMIN_H)

        # Disabled DSN exact 500 detail ("导出失败：400: ...") — Python catches HTTPException inside try
        r.call(pair, f"{name}.bitmagnet_put_disable", "PUT", "/api/settings/bitmagnet-db", headers=ADMIN_H, body={"enabled": False, "dsn": "postgresql://u:p@127.0.0.1:1/db", "note": "off"})
        r.call(pair, f"{name}.bitmagnet_export_disabled_exact_500", "POST", "/api/settings/bitmagnet-db/backups/export", headers=ADMIN_H)
        r.call(pair, f"{name}.bitmagnet_import_disabled_exact_500", "POST", "/api/settings/bitmagnet-db/backups/import", headers=ADMIN_H, body={"filename": "01-notzip.zip"})
        blob = b"x" * 200
        mbody, ctype = mk_multipart("file", "upload.zip", blob)
        r.call(pair, f"{name}.bitmagnet_upload_disabled_direct_400", "POST", "/api/settings/bitmagnet-db/backups/upload-import", headers={"Content-Type": ctype}, raw_body=mbody)


def sys_services(rep: Reporter, root: Path, mock: RichMock) -> None:
    name = "sys_admin_and_app_services_rich_flow"
    rep.scenarios.append(name)
    print(f"[SCENARIO] {name}")
    # Reserve an open port (mock HTTP server port is open for TCP) and a closed port
    closed_port = make_free_port()
    open_port = mock.port
    services_fixture = [
        {
            "id": "nas-jellyfin",
            "name": "Jellyfin 影院",
            "category": "media",
            "section": "影音",
            "host": "127.0.0.1",
            "port": open_port,
            "url": f"{mock.base_url}/ui",
            "api_base": f"{mock.base_url}",
            "protocol": "http",
            "enabled": True,
            "username": "secret-user-jelly",
            "password": "super-secret-pass-123",
            "database": "jellydb_secret",
            "api_key": "apikey-secret-abcdef",
            "notes": "客厅 NAS 主实例",
            "ui": {"color": "#00a4dc", "icon": "jelly"},
            "endpoints": {"web": "/web/index.html"},
            "updated_at": 1767000000,
            "custom_unknown": "must-not-leak",
            "online": False,
            "latency": 999,
        },
        {
            "id": "shortdrama-api",
            "name": "短剧内容源",
            "category": "source",
            "source_kind": "shortdrama",
            "host": "",
            "port": 0,
            "url": "",
            "api_base": f"{mock.base_url}/flare-ok",
            "enabled": False,
            "password": "another-pass",
            "api_key": "key-shortdrama",
            "notes": "外部源",
            "ui": {"badge": "短剧"},
        },
        {
            "id": "closed-svc",
            "name": "关闭的索引器",
            "category": "indexer",
            "host": "127.0.0.1",
            "port": closed_port,
            "url": "",
            "api_base": "",
            "category_extra": "x",
            "notes": "",
        },
        {
            "id": "unknown-cat-svc",
            "name": "自定义工具",
            "category": "custom-category-xyz",
            "section": "tools",
            "host": "127.0.0.1",
            "port": closed_port,
            "url": "http://example.internal",
            "protocol": "https",
            "enabled": 0,
            "ui": None,
            "notes": 12345,
        },
        {"id": "", "name": "无ID跳过"},
        "not-a-dict-skip",
    ]

    with Pair(root, mock, suite="sys-svc", seed_files={"services.json": services_fixture}) as pair:
        r = Runner(rep, mock)
        # Admin list: public field whitelist & category labels
        r.call(pair, f"{name}.admin_list_initial", "GET", "/api/admin/services", headers=ADMIN_H)
        # Verify secrets never appear in raw JSON
        for side, inst in (("py", pair.py), ("rs", pair.rs)):
            st, hdrs, raw = http_request(inst.base_url, "GET", "/api/admin/services", headers=ADMIN_H)
            for secret in (b"super-secret-pass-123", b"apikey-secret-abcdef", b"another-pass", b"secret-user-jelly", b"must-not-leak"):
                if secret in raw:
                    rep.diff(name, f"{side} leaked secret in /api/admin/services", secret.decode())

        # App services list with probes (TCP online/offline, HTTP probe for api_base with port)
        r.call(pair, f"{name}.app_list_initial", "GET", "/api/services", headers=USER_H)
        r.call(pair, f"{name}.app_list_anon_401", "GET", "/api/services")

        # Probe endpoint cases
        for i, body in enumerate([
            {"host": "127.0.0.1", "port": open_port},
            {"host": "127.0.0.1", "port": closed_port},
            {"host": " 127.0.0.1 ", "port": str(open_port)},
            {"host": "", "api_base": mock.base_url},
            {"host": "", "url": f"{mock.base_url}/some/path"},
            {"host": "127.0.0.1", "port": 0, "api_base": f"{mock.base_url}/sub"},
            {"host": "127.0.0.1", "port": 0, "url": "http://127.0.0.1"},  # default port 80 not open -> HTTP probe offline
            {"host": "", "api_base": "notaurl"},
            {},
        ]):
            r.call(pair, f"{name}.probe_target_{i}", "POST", "/api/admin/services/probe", headers=ADMIN_H, body=body)

        # Create rich service via POST (slug id auto-generated from name)
        create_body = {
            "name": "My New Indexer Pro",
            "category": "indexer",
            "host": "127.0.0.1",
            "port": open_port,
            "username": "svcuser1",
            "password": "   initial-pass-999   ",
            "api_key": "svc-key-111",
            "database": "idxdb",
            "section": "下载区",
            "notes": "初始备注",
            "endpoints": {"api": "/api/v2"},
            "ui": {"icon": "radar"},
            "enabled": True,
        }
        (sp, _, bp, _), (sr, _, br, _) = r.call(pair, f"{name}.create_service", "POST", "/api/admin/services", headers=ADMIN_H, body=create_body)
        sid_py, sid_rs = bp["id"], br["id"]
        if sid_py != sid_rs:
            rep.diff(name, "created service slug ids differ", (sid_py, sid_rs))
        r.assert_json_files(pair, f"{name}.services_json_after_create", "services.json")

        # Update same service: empty creds preserved, section/ui removed, unknown keys preserved, host parsed from api_base URL
        update_body = {
            "id": sid_py,
            "name": "My New Indexer Pro Updated",
            "category": "api",
            "api_base": f"{mock.base_url}/api-base-v2/",
            "url": f"{mock.base_url}/ui-v2/",
            "password": "",
            "username": "",
            "api_key": "",
            "section": "",
            "ui": {},
            "endpoints": {},
            "enabled": False,
            "notes": "更新后的备注",
        }
        r.call(pair, f"{name}.update_service_keep_creds", "POST", "/api/admin/services", headers=ADMIN_H, body=update_body)
        r.assert_json_files(pair, f"{name}.services_json_after_update", "services.json")
        # Verify unknown key preserved in raw file
        raw_py = json.loads((pair.py_rex_data / "services.json").read_text("utf-8"))
        raw_rs = json.loads((pair.rs_rex_data / "services.json").read_text("utf-8"))
        row_py = next(x for x in raw_py if x.get("id") == sid_py)
        row_rs = next(x for x in raw_rs if x.get("id") == sid_rs)
        if row_py.get("password") != "initial-pass-999" or row_rs.get("password") != "initial-pass-999":
            rep.diff(name, "password credential not preserved on empty update", (row_py.get("password"), row_rs.get("password")))
        if "section" in row_py or "section" in row_rs:
            rep.diff(name, "empty section not removed", (row_py, row_rs))

        # Validation & Pydantic boundaries
        for i, body in enumerate([
            {"name": "   ", "host": "1.2.3.4", "port": 8080},
            {"name": "no host", "host": "", "api_base": "", "url": ""},
            {"name": "bad port", "host": "1.2.3.4", "port": 70000},
            {"name": "bad port str", "host": "1.2.3.4", "port": "abc"},
            {"name": "port str ok", "host": "1.2.3.4", "port": "8080"},
            {"name": "port float", "host": "1.2.3.4", "port": 8080.5},
            {"name": "bool str off", "host": "1.2.3.4", "port": 8081, "enabled": "off"},
            {"name": "port", "host": "1.2.3.4", "port": True},
            {"name": 123, "host": "1.2.3.4", "port": 8082},
            {"name": "bad map", "host": "1.2.3.4", "port": 8083, "endpoints": [1]},
            {"name": "bad bool", "host": "1.2.3.4", "port": 8084, "enabled": "sometimes"},
            {"name": "null str", "host": "1.2.3.4", "port": 8085, "section": None},
            {"name": "port float str", "host": "1.2.3.4", "port": "80.5"},
            {"name": "probe bad port", "host": "1.2.3.4"},
            {"name": "x" * 65, "host": "1.2.3.4", "port": 8080},
        ]):
            r.call(pair, f"{name}.save_service_edge_{i}", "POST", "/api/admin/services", headers=ADMIN_H, body=body)
        r.assert_json_files(pair, f"{name}.services_json_after_edge_saves", "services.json")

        # Duplicate explicit id: updates existing row (not created) vs create new via different id
        r.call(pair, f"{name}.create_explicit_id", "POST", "/api/admin/services", headers=ADMIN_H, body={"id": "explicit-svc-1", "name": "Explicit", "host": "127.0.0.1", "port": closed_port})
        (ap, _, ab_py, _), (ar, _, ab_rs, _) = r.call(pair, f"{name}.app_list_after_mutations", "GET", "/api/services", headers=USER_H)
        (mp, _, mb_py, _), (mr, _, mb_rs, _) = r.call(pair, f"{name}.admin_list_after_mutations", "GET", "/api/admin/services", headers=ADMIN_H)
        for tag, cards in (("py", ab_py["items"]), ("rs", ab_rs["items"])):
            row = next((x for x in cards if x["id"] == sid_py), None)
            r.state_check(
                f"{name}.state_app_card_updated_no_creds_{tag}",
                row is not None and row["name"] == "My New Indexer Pro Updated" and row["enabled"] is False and "password" not in row and "api_key" not in row,
                True, row,
            )
        for tag, items in (("py", mb_py["items"]), ("rs", mb_rs["items"])):
            row = next((x for x in items if x["id"] == sid_py), None)
            r.state_check(
                f"{name}.state_admin_card_public_whitelist_{tag}",
                row is not None and row.get("categoryLabel") == "接口服务" and "password" not in row and "custom_unknown" not in row,
                True, row,
            )

        # Delete flow: delete nonexistent 404 -> delete existing 200 -> admin/app lists reflect -> delete again 404
        r.call(pair, f"{name}.delete_missing_404", "DELETE", "/api/admin/services/does-not-exist-xyz", headers=ADMIN_H)
        r.call(pair, f"{name}.delete_created_ok", "DELETE", f"/api/admin/services/{sid_py}", headers=ADMIN_H)
        r.assert_json_files(pair, f"{name}.services_json_after_delete", "services.json")
        r.call(pair, f"{name}.delete_created_again_404", "DELETE", f"/api/admin/services/{sid_py}", headers=ADMIN_H)
        (fp, _, fb_py, _), (fr, _, fb_rs, _) = r.call(pair, f"{name}.app_list_final", "GET", "/api/services", headers=USER_H)
        r.state_check(
            f"{name}.state_deleted_service_absent",
            all(x["id"] != sid_py for x in fb_py["items"]),
            all(x["id"] != sid_rs for x in fb_rs["items"]),
        )
        # Non-admin forbidden on admin endpoints
        r.call(pair, f"{name}.admin_list_user_403", "GET", "/api/admin/services", headers=USER_H)
        for i, body in enumerate([{"port": "abc"}, {"port": 1.5}, {"port": True}, {"host": 123}]):
            r.call(pair, f"{name}.probe_body_422_{i}", "POST", "/api/admin/services/probe", headers=ADMIN_H, body=body)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--only", choices=["auth", "system", "tmdb", "icons", "db", "services"], default=None)
    args = parser.parse_args()

    rep = Reporter()
    mock = RichMock()
    tmp_root = Path(tempfile.mkdtemp(prefix="rexhub-rich-diff-sysauth-"))
    t0 = time.monotonic()
    ensure_examples_built()
    print(f"Rich diff workspace: {tmp_root} (mock {mock.base_url})")
    try:
        if args.only in (None, "auth"):
            auth_register_and_login(rep, tmp_root, mock)
            auth_users_password_tokens(rep, tmp_root, mock)
        if args.only in (None, "system", "tmdb"):
            sys_tmdb_and_network(rep, tmp_root, mock)
        if args.only in (None, "system", "icons"):
            sys_icon_libraries(rep, tmp_root, mock)
        if args.only in (None, "system", "db"):
            sys_db_settings_and_backups(rep, tmp_root, mock)
        if args.only in (None, "system", "services"):
            sys_services(rep, tmp_root, mock)
    finally:
        mock.close()

    elapsed = time.monotonic() - t0
    print("\n==================== SUMMARY ====================")
    print(f"Scenarios run: {len(rep.scenarios)} -> {rep.scenarios}")
    print(f"Differential pairs (HTTP requests on each side): {rep.pairs} pairs ({rep.requests} HTTP requests total)")
    print(f"Non-empty 200/201 success responses on both sides: {rep.success_nonempty}")
    print(f"State/file/DB flow assertions: {rep.flow_checks}")
    print(f"Upstream request parity checks: {rep.upstream_checks}")
    print(f"Whitelisted normalizations: {rep.whitelist_hits}")
    print(f"Non-whitelisted differences: {len(rep.diffs)} (elapsed {elapsed:.1f}s)")
    if rep.diffs:
        out = tmp_root / "diff_report.json"
        out.write_text(json.dumps(rep.diffs, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"Full diff report saved at {out}")
        shutil.copy2(out, "/tmp/rexhub-rich-diff-sysauth-latest.json")
        return 1
    shutil.rmtree(tmp_root, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())


