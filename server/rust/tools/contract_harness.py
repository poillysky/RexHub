#!/usr/bin/env python3
"""Black-box contract differential harness for Python (reference) vs Rust backend.

Safety guarantees:
- Python reference runs from a copied source tree under a temp dir so `parents[3]`
  based paths point to the temp root, never the real repo `server/data`.
- A socket-level guard installed before app import blocks every outbound socket
  connection except 127.0.0.1 / ::1 (and explicitly allowlisted IPs for PG tests).
- SQLite meta.db is a freshly seeded temporary file per instance (two identical
  copies for Python vs Rust comparisons).
- External upstream URLs are seeded in `app_settings` to a local programmable mock
  HTTP server bound on 127.0.0.1.
"""

from __future__ import annotations

import argparse
import contextlib
import copy
import hashlib
import json
import os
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
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable

REPO_ROOT = Path(__file__).resolve().parents[3]
PY_API = REPO_ROOT / "server" / "api"
VENV_PY = PY_API / ".venv" / "bin" / "python"

def sha256_hex(s: str) -> str:
    return hashlib.sha256(s.encode("utf-8")).hexdigest()


class MockUpstream:
    """Programmable HTTP mock server. All routes return deterministic data."""

    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self.lock = threading.Lock()
        self.routes: dict[str, tuple[int, Any, str]] = {}
        outer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args: Any) -> None:
                pass

            def _handle(self) -> None:
                length = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(length) if length else b""
                parsed = urllib.parse.urlsplit(self.path)
                with outer.lock:
                    outer.requests.append(
                        {
                            "method": self.command,
                            "path": parsed.path,
                            "query": dict(urllib.parse.parse_qsl(parsed.query)),
                            "body": body.decode("utf-8", "replace")[:4000],
                            "has_cookie": bool(self.headers.get("cookie")),
                            "has_auth": bool(self.headers.get("authorization")),
                            "api_key": self.headers.get("x-api-key", ""),
                        }
                    )
                status, payload, ctype = outer.match(parsed.path)
                if isinstance(payload, (bytes, bytearray)):
                    raw = bytes(payload)
                elif isinstance(payload, str) and ctype != "application/json":
                    raw = payload.encode("utf-8")
                else:
                    raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                try:
                    self.wfile.write(raw)
                except (BrokenPipeError, ConnectionResetError):
                    pass

            do_GET = _handle
            do_POST = _handle
            do_PUT = _handle
            do_DELETE = _handle
            do_PATCH = _handle
            do_HEAD = _handle

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        self.port = int(self.httpd.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}"

    def match(self, path: str) -> tuple[int, Any, str]:
        with self.lock:
            routes = dict(self.routes)
        for prefix, val in sorted(routes.items(), key=lambda kv: -len(kv[0])):
            if path == prefix or path.startswith(prefix.rstrip("/") + "/") or (prefix.endswith("*") and path.startswith(prefix[:-1])):
                return val
        # Sensible defaults for common upstream JSON APIs
        if "m3u8" in path or path.endswith(".m3u8"):
            return 200, "#EXTM3U\n#EXTINF:10,\nseg1.ts\n", "application/vnd.apple.mpegurl"
        if path.endswith(".ts") or ".mp4" in path or "/stream" in path:
            return 200, b"\x00\x01\x02\x03video-bytes", "video/mp4"
        return 200, {"state": True, "ok": True, "items": [], "data": [], "list": [], "movies": []}, "application/json"

    def set(self, prefix: str, status: int = 200, payload: Any = None, content_type: str = "application/json") -> None:
        with self.lock:
            self.routes[prefix] = (status, payload, content_type)

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=3)


BOOTSTRAP_PY = r"""
import os, socket, sys, json

_allowed = set(os.environ.get("TEST_ALLOW_IPS", "127.0.0.1,::1").split(","))
_allowed = {x.strip() for x in _allowed if x.strip()}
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

# Ensure uvicorn access logs do not leak anything and app uses our copied tree.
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


class SandboxInstance:
    def __init__(
        self,
        kind: str,
        root_dir: Path,
        meta_db: Path,
        port: int,
        allow_ips: str = "127.0.0.1,::1",
        rust_bin: Path | None = None,
        extra_env: dict[str, str] | None = None,
    ) -> None:
        self.kind = kind
        self.root_dir = root_dir
        self.meta_db = meta_db
        self.port = port
        self.allow_ips = allow_ips
        self.rust_bin = rust_bin
        self.extra_env = extra_env or {}
        self.proc: subprocess.Popen[str] | None = None
        self.log_file = root_dir / "server.log"

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def start(self, timeout_s: float = 60.0) -> None:
        env = os.environ.copy()
        live_upstream = self.extra_env.get("REXHUB_LIVE_UPSTREAM") == "1"
        for k in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            if live_upstream:
                env.pop(k, None)
            else:
                env[k] = "http://127.0.0.1:1"
        env["NO_PROXY"] = "127.0.0.1,localhost"
        env["no_proxy"] = "127.0.0.1,localhost"
        env["SNS_META_DB"] = str(self.meta_db)
        env["REXHUB_DATA_DIR"] = str(self.root_dir / "data" / "rexhub")
        env["SNS_CORS_ORIGINS"] = "*"
        env["SNS_COOKIE_SECURE"] = "0"
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env["TEST_ALLOW_IPS"] = self.allow_ips
        env.update(self.extra_env)
        self.log_file.parent.mkdir(parents=True, exist_ok=True)
        f = open(self.log_file, "w", encoding="utf-8")
        if self.kind == "python":
            env["PYTHONPATH"] = str(self.root_dir / "api")
            script_path = self.root_dir / "_sandbox_server.py"
            script_path.write_text(BOOTSTRAP_PY, encoding="utf-8")
            env["TEST_PORT"] = str(self.port)
            cmd = [str(VENV_PY), str(script_path)]
            cwd = str(self.root_dir / "api")
        else:
            env["REXHUB_BIND_ADDR"] = f"127.0.0.1:{self.port}"
            env.setdefault("RUST_LOG", "warn")
            cmd = [str(self.rust_bin)]
            disable_sb = os.environ.get("REXHUB_DISABLE_SANDBOX_EXEC") == "1" or self.extra_env.get("REXHUB_DISABLE_SANDBOX_EXEC") == "1"
            if not disable_sb and Path("/usr/bin/sandbox-exec").is_file():
                rules = '(allow network-outbound (remote ip "localhost:*"))'
                ports = [p.strip() for p in self.extra_env.get("REXHUB_SB_ALLOW_PORTS", "").split(",") if p.strip().isdigit()]
                for port in sorted(set(ports)):
                    rules += f'(allow network-outbound (remote ip "*:{port}"))'
                profile = (
                    "(version 1)(allow default)(deny network-outbound)"
                    + rules
                )
                cmd = ["/usr/bin/sandbox-exec", "-p", profile] + cmd
            cwd = str(self.root_dir)
        self.proc = subprocess.Popen(cmd, cwd=cwd, env=env, stdout=f, stderr=subprocess.STDOUT, text=True)
        self._log_fh = f
        deadline = time.monotonic() + timeout_s
        last_err = ""
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"{self.kind} exited early rc={self.proc.returncode}\n{self.tail_log(80)}")
            try:
                status, _, _ = http_request(self.base_url, "GET", "/health", timeout=1.0)
                if status == 200:
                    return
            except Exception as exc:  # noqa: BLE001
                last_err = str(exc)
            time.sleep(0.15)
        raise RuntimeError(f"{self.kind} failed to become healthy on {self.base_url}: {last_err}\n{self.tail_log(80)}")

    def tail_log(self, lines: int = 60) -> str:
        if not self.log_file.exists():
            return ""
        return "\n".join(self.log_file.read_text(errors="replace").splitlines()[-lines:])

    def stop(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        if hasattr(self, "_log_fh"):
            self._log_fh.close()


def make_free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = int(s.getsockname()[1])
    s.close()
    return p


def prepare_python_tree(base: Path) -> Path:
    """Copy app/maps/config to an isolated temp root so parents[3] is temp root."""
    root = base / "pyroot"
    root.mkdir(parents=True, exist_ok=True)
    shutil.copytree(PY_API / "app", root / "api" / "app", dirs_exist_ok=True)
    shutil.copytree(REPO_ROOT / "server" / "maps", root / "maps", dirs_exist_ok=True)
    shutil.copytree(REPO_ROOT / "server" / "config", root / "config", dirs_exist_ok=True)
    return root


def seed_settings(mock: MockUpstream) -> dict[str, Any]:
    b = mock.base_url
    return {
        "avdb": {"enabled": True, "baseUrl": b, "apiKey": "mock-avdb-key"},
        "cloudsaver": {"enabled": True, "baseUrl": b, "apiKey": "mock-cs-key"},
        "p2psearch": {"enabled": True, "baseUrl": b, "apiKey": "mock-p2p-key"},
        "tmdb": {"enabled": True, "baseUrl": b, "apiKey": "mock-tmdb-key"},
        "moviepilot": {"enabled": True, "baseUrl": b, "apiKey": "mock-mp-key"},
        "moreplay": {"enabled": True, "baseUrl": b},
        "web.search": {"enabled": True, "provider": "custom", "baseUrl": b, "apiKey": "mock-ws-key"},
        "p115": {
            "cookie": "UID=123456_A1; CID=mockcid; SEID=mockseid; KID=mockkid",
            "folder_cid": "0",
            "folder_name": "根目录",
            "targets": {
                "search": {"folder_cid": "11", "folder_name": "搜索"},
                "movie": {"folder_cid": "12", "folder_name": "电影"},
                "tv": {"folder_cid": "13", "folder_name": "电视剧"},
                "media": {"folder_cid": "15", "folder_name": "影视"},
                "maker": {"folder_cid": "14", "folder_name": "片商"},
            },
        },
        "resource_db": {"enabled": False, "dsn": ""},
        "bitmagnet_db": {"enabled": False, "dsn": ""},
        "network": {"proxyEnabled": False, "proxyUrl": "", "flareEnabled": False, "flaresolverrUrl": ""},
    }


def create_seeded_db(path: Path, settings: dict[str, Any]) -> None:
    """Create meta.db using the Python schema initializer in a clean subprocess."""
    script = Path(str(path) + ".seed.py")
    script.write_text(
        "import sqlite3, sys, json\n"
        "from app.core.db import init_db\n"
        "init_db()\n"
        "import bcrypt\n"
        "conn = sqlite3.connect(sys.argv[1])\n"
        "pw = bcrypt.hashpw(b'Passw0rd!', bcrypt.gensalt(rounds=4)).decode('ascii')\n"
        "conn.execute('INSERT INTO users(id,username,password_hash,is_admin) VALUES(?,?,?,?)', (1,'admin',pw,1))\n"
        "conn.execute('INSERT INTO users(id,username,password_hash,is_admin) VALUES(?,?,?,?)', (2,'user',pw,0))\n"
        "import hashlib\n"
        "th = lambda s: hashlib.sha256(s.encode()).hexdigest()\n"
        "exp = '2099-01-01 00:00:00'\n"
        "conn.execute('INSERT INTO sessions(user_id,token_hash,expires_at) VALUES(?,?,?)', (1, th('test-admin-token'), exp))\n"
        "conn.execute('INSERT INTO sessions(user_id,token_hash,expires_at) VALUES(?,?,?)', (2, th('test-user-token'), exp))\n"
        "conn.execute('INSERT INTO api_tokens(user_id,name,token_hash,token_prefix) VALUES(?,?,?,?)', (1, 'mcp-key', th('rxh_test_admin_key_0123456789abcdef'), 'rxh_test_a'))\n"
        "settings = json.loads(sys.argv[2])\n"
        "for k, v in settings.items():\n"
        "    conn.execute('INSERT INTO app_settings(key,value_json) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json', (k, json.dumps(v, ensure_ascii=False)))\n"
        "conn.commit()\n"
        "conn.close()\n",
        encoding="utf-8",
    )
    env = os.environ.copy()
    env["SNS_META_DB"] = str(path)
    env["PYTHONPATH"] = str(PY_API)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    subprocess.run([str(VENV_PY), str(script), str(path), json.dumps(settings, ensure_ascii=False)], cwd=str(PY_API), env=env, check=True, capture_output=True, text=True)
    script.unlink(missing_ok=True)
    os.chmod(path, 0o600)


def http_request(
    base_url: str,
    method: str,
    path: str,
    *,
    headers: dict[str, str] | None = None,
    body: Any = None,
    timeout: float = 8.0,
) -> tuple[int, dict[str, str], bytes]:
    hdrs = dict(headers or {})
    data: bytes | None = None
    if body is not None:
        if isinstance(body, (bytes, bytearray)):
            data = bytes(body)
            hdrs.setdefault("Content-Type", "application/octet-stream")
        elif isinstance(body, str):
            data = body.encode("utf-8")
            hdrs.setdefault("Content-Type", "application/json")
        else:
            data = json.dumps(body, ensure_ascii=False).encode("utf-8")
            hdrs.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(base_url + path, data=data, headers=hdrs, method=method)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read(4 * 1024 * 1024)
            return int(resp.status), {k.lower(): v for k, v in resp.headers.items()}, raw
    except urllib.error.HTTPError as exc:
        raw = exc.read(4 * 1024 * 1024)
        return int(exc.code), {k.lower(): v for k, v in exc.headers.items()}, raw


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


VOLATILE_KEYS = {"expires_in", "updated_at", "last_used_at", "created_at", "expires_at", "token", "costMs", "elapsedMs", "tookMs"}


def normalize_json(val: Any, mask_volatile: bool = False) -> Any:
    if isinstance(val, dict):
        out = {}
        for k, v in val.items():
            if mask_volatile and k in VOLATILE_KEYS:
                out[k] = "<volatile>"
            else:
                out[k] = normalize_json(v, mask_volatile)
        return out
    if isinstance(val, list):
        return [normalize_json(x, mask_volatile) for x in val]
    return val


def canonical_body(raw: bytes, content_type: str, mask_volatile: bool = False) -> Any:
    ctype = content_type.lower()
    if "application/json" in ctype:
        try:
            return normalize_json(json.loads(raw.decode("utf-8")), mask_volatile)
        except Exception:
            return raw.decode("utf-8", "replace")[:2000]
    text = raw.decode("utf-8", "replace")
    if text.startswith("data: ") or text.startswith(": ping"):
        frames = []
        for line in text.splitlines():
            if line.startswith("data:"):
                s = line[5:].strip()
                try:
                    frames.append(normalize_json(json.loads(s), True))
                except Exception:
                    frames.append(s)
            elif line.strip():
                frames.append(line)
        return {"stream_kind": "sse", "frames": frames[:50]}
    if "x-ndjson" in ctype:
        lines = [ln for ln in text.splitlines() if ln.strip()]
        parsed = []
        for ln in lines[:100]:
            try:
                parsed.append(normalize_json(json.loads(ln), True))
            except Exception:
                parsed.append(ln)
        return {"stream_kind": "ndjson", "lines": parsed}
    if len(raw) <= 8192:
        return {"body_text": text[:8192]}
    return {"body_sha256": hashlib.sha256(raw).hexdigest(), "body_len": len(raw)}


HEADER_WHITELIST = {
    "content-type",
    "cache-control",
    "x-accel-buffering",
    "www-authenticate",
    "retry-after",
    "content-disposition",
    "accept-ranges",
    "content-range",
}


import re

_ADDR_RE = re.compile(r"0x[0-9a-fA-F]{6,}")


def normalize_instance_body(raw: bytes, content_type: str, inst: SandboxInstance, mask_volatile: bool) -> Any:
    val = canonical_body(raw, content_type, mask_volatile)
    prefixes = sorted({str(inst.root_dir), str(inst.root_dir.resolve())}, key=len, reverse=True)
    db_strs = {str(inst.meta_db), str(inst.meta_db.resolve())}

    def walk(v: Any, key: str = "") -> Any:
        if isinstance(v, dict):
            return {k: walk(x, k) for k, x in v.items()}
        if isinstance(v, list):
            return [walk(x) for x in v]
        if isinstance(v, str):
            if key == "meta_db":
                return "<META_DB>"
            if key == "prefix" and v.startswith("rxh_"):
                return "<TOKEN_PREFIX>"
            for p in prefixes:
                v = v.replace(p, "<TMP>")
            for db in db_strs:
                v = v.replace(db, "<META_DB_PATH>")
            return _ADDR_RE.sub("0xADDR", v)
        if isinstance(v, int) and key in ("checked_at",) and v > 1_700_000_000:
            return "<EPOCH>"
        return v

    return walk(val)


def selected_headers(h: dict[str, str], check_cookies: bool = True) -> dict[str, str]:
    out = {k: v for k, v in h.items() if k in HEADER_WHITELIST}
    if check_cookies and "set-cookie" in h:
        out["set-cookie"] = h["set-cookie"]
    return out


def sample_value_for_schema(schema: dict[str, Any]) -> Any:
    if "default" in schema and schema["default"] is not None:
        return schema["default"]
    t = schema.get("type")
    if isinstance(schema.get("anyOf"), list):
        for sub in schema["anyOf"]:
            if sub.get("type") != "null":
                return sample_value_for_schema(sub)
    if "enum" in schema and schema["enum"]:
        return schema["enum"][0]
    if t == "integer":
        return schema.get("minimum", 1) if schema.get("minimum", 1) > 0 else 1
    if t == "number":
        return 1.0
    if t == "boolean":
        return True
    if t == "array":
        return [sample_value_for_schema(schema.get("items") or {"type": "string"})]
    fmt = schema.get("format")
    if fmt == "date-time":
        return "2026-01-01T00:00:00Z"
    return "test"


def build_path_and_query(op: dict[str, Any], path: str, include_optional_query: bool = False) -> str:
    params = op.get("parameters") or []
    out_path = path
    query: list[tuple[str, str]] = []
    for p in params:
        if p["in"] == "path":
            val = str(sample_value_for_schema(p.get("schema") or {}))
            out_path = out_path.replace("{" + p["name"] + "}", urllib.parse.quote(val, safe=""))
        elif p["in"] == "query" and (p.get("required") or include_optional_query):
            schema = p.get("schema") or {}
            v = sample_value_for_schema(schema)
            if isinstance(v, bool):
                vs = "true" if v else "false"
            elif isinstance(v, list):
                vs = json.dumps(v)
            else:
                vs = str(v)
            query.append((p["name"], vs))
    if query:
        return out_path + "?" + urllib.parse.urlencode(query)
    return out_path


def body_for_operation(op: dict[str, Any]) -> Any:
    rb = op.get("requestBody") or {}
    content = rb.get("content") or {}
    if "multipart/form-data" in content:
        return b""
    schema = ((content.get("application/json") or {}).get("schema")) or None
    if schema is None:
        return None
    val = sample_from_schema(schema)
    return val


def sample_from_schema(schema: dict[str, Any], depth: int = 0) -> Any:
    if depth > 4:
        return {}
    if "$ref" in schema:
        return {"__ref__": schema["$ref"].split("/")[-1]}
    if "anyOf" in schema:
        for s in schema["anyOf"]:
            if s.get("type") != "null":
                return sample_from_schema(s, depth + 1)
    t = schema.get("type")
    if t == "object" or "properties" in schema:
        props = schema.get("properties") or {}
        req = schema.get("required") or []
        return {k: sample_from_schema(v, depth + 1) for k, v in props.items() if k in req}
    if t == "array":
        return []
    if t == "integer":
        return 1
    if t == "number":
        return 1.0
    if t == "boolean":
        return False
    return "test"


def load_manifest(path: Path) -> list[dict[str, Any]]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(data, dict) and "routes" in data:
        data = data["routes"]
    return data


def run_route_matrix(
    ref: SandboxInstance,
    cand: SandboxInstance,
    manifest: list[dict[str, Any]],
    openapi_spec: dict[str, Any],
    *,
    mask_volatile: bool = True,
    roles: tuple[str, ...] = ("anon",),
    timeout: float = 6.0,
    ignore_paths: set[str] | None = None,
) -> list[dict[str, Any]]:
    schemas = openapi_spec.get("components", {}).get("schemas", {})

    def resolve_ref(v: Any) -> Any:
        if isinstance(v, dict) and "$ref" in v:
            return schemas.get(v["$ref"].split("/")[-1], v)
        if isinstance(v, dict):
            return {k: resolve_ref(x) for k, x in v.items()}
        if isinstance(v, list):
            return [resolve_ref(x) for x in v]
        return v

    ignore_paths = ignore_paths or set()
    by_method_path = {}
    for item in manifest:
        method = item.get("method", "GET").upper()
        path = item.get("path", "")
        by_method_path[(method, path)] = item

    diffs: list[dict[str, Any]] = []
    op_lookup = {}
    for p, ops in openapi_spec.get("paths", {}).items():
        for m, op in ops.items():
            if m.upper() in ("GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"):
                op_lookup[(m.upper(), p)] = op

    for (method, path) in sorted(by_method_path.keys()):
        if path in ignore_paths:
            continue
        op = op_lookup.get((method, path), {})
        url_path = build_path_and_query(op, path)
        raw_body = body_for_operation(resolve_ref(op))
        # If body contains unresolved refs fallback to {}
        if raw_body is not None and isinstance(raw_body, dict) and raw_body.get("__ref__"):
            raw_body = {}
        body_bytes = None
        if method in ("POST", "PUT", "PATCH", "DELETE") and raw_body is not None and not (isinstance(raw_body, bytes) and not raw_body):
            body_bytes = json.dumps(raw_body, ensure_ascii=False).encode("utf-8")

        for role in roles:
            hdrs: dict[str, str] = {}
            if role == "user":
                hdrs["Authorization"] = "Bearer test-user-token"
            elif role == "admin":
                hdrs["Authorization"] = "Bearer test-admin-token"
            send_body: Any = raw_body
            if isinstance(raw_body, bytes):
                send_body = raw_body if raw_body else None
            if send_body is not None and method in ("POST", "PUT", "PATCH", "DELETE"):
                hdrs.setdefault("Content-Type", "application/json")
            try:
                s1, h1, b1 = http_request(ref.base_url, method, url_path, headers=dict(hdrs), body=send_body, timeout=timeout)
            except Exception as exc:  # noqa: BLE001
                s1, h1, b1 = -1, {}, str(exc).encode()
            try:
                s2, h2, b2 = http_request(cand.base_url, method, url_path, headers=dict(hdrs), body=send_body, timeout=timeout)
            except Exception as exc:  # noqa: BLE001
                s2, h2, b2 = -1, {}, str(exc).encode()

            b1n = normalize_instance_body(b1, h1.get("content-type", ""), ref, mask_volatile)
            b2n = normalize_instance_body(b2, h2.get("content-type", ""), cand, mask_volatile)
            # Generic unmatched-route signature on Axum vs FastAPI differs; normalize both to explicit marker
            entry = {
                "method": method,
                "path": url_path,
                "role": role,
                "python": {"status": s1, "headers": selected_headers(h1), "body": b1n},
                "rust": {"status": s2, "headers": selected_headers(h2), "body": b2n},
            }
            if s1 != s2 or entry["python"]["headers"] != entry["rust"]["headers"] or b1n != b2n:
                diffs.append(entry)
    return diffs


def self_check(base: Path, manifest_path: Path) -> int:
    manifest = load_manifest(manifest_path)
    spec = json.loads((manifest_path.parent / "openapi.json").read_text(encoding="utf-8"))
    mock = MockUpstream()
    try:
        db1 = base / "a.db"
        create_seeded_db(db1, seed_settings(mock))
        db2 = base / "b.db"
        shutil.copy2(db1, db2)
        pyroot1 = prepare_python_tree(base / "r1")
        pyroot2 = prepare_python_tree(base / "r2")
        inst1 = SandboxInstance("python", pyroot1, db1, make_free_port())
        inst2 = SandboxInstance("python", pyroot2, db2, make_free_port())
        inst1.start()
        inst2.start()
        try:
            diffs = run_route_matrix(inst1, inst2, manifest, spec, roles=("anon", "user", "admin"), timeout=8.0)
        finally:
            inst1.stop()
            inst2.stop()
        out = base / "self_check_diffs.json"
        out.write_text(json.dumps(diffs, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"self-check diffs: {len(diffs)}; written {out}")
        for d in diffs[:10]:
            print(d["method"], d["path"], d["role"], d["python"]["status"], d["rust"]["status"])
        return 0 if not diffs else 1
    finally:
        mock.close()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-check", action="store_true")
    ap.add_argument("--manifest", default=str(Path(__file__).resolve().parents[1] / "contract" / "routes_manifest.json"))
    ap.add_argument("--out", default="")
    args = ap.parse_args()
    base = Path(tempfile.mkdtemp(prefix="rexhub-contract-"))
    print(f"contract workspace: {base}")
    if args.self_check:
        return self_check(base, Path(args.manifest))
    ap.error("specify --self-check (or run programmatic functions from another script)")


if __name__ == "__main__":
    raise SystemExit(main())
