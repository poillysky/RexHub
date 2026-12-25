#!/usr/bin/env python3
"""Concurrency and stream-cancellation soak tests for an isolated server instance.

Run against a local test instance (never against a production instance you care about).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import statistics
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class RangeMock:
    def __init__(self, chunk_delay_ms: float = 2.0) -> None:
        self.chunk_delay_ms = chunk_delay_ms
        self.open_streams = 0
        self.total_requests = 0
        self.lock = threading.Lock()
        outer = self

        class H(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_a: object) -> None:
                pass

            def do_GET(self) -> None:
                with outer.lock:
                    outer.total_requests += 1
                total = 4 * 1024 * 1024
                start, end = 0, total - 1
                rh = self.headers.get("Range")
                status = 200
                if rh and rh.startswith("bytes="):
                    parts = rh[6:].split("-", 1)
                    start = int(parts[0] or 0)
                    end = min(int(parts[1]) if parts[1] else total - 1, total - 1)
                    status = 206
                length = max(0, end - start + 1)
                self.send_response(status)
                self.send_header("Content-Type", "video/mp4")
                self.send_header("Accept-Ranges", "bytes")
                self.send_header("Content-Length", str(length))
                if status == 206:
                    self.send_header("Content-Range", f"bytes {start}-{end}/{total}")
                self.end_headers()
                with outer.lock:
                    outer.open_streams += 1
                try:
                    remaining = length
                    block = b"x" * 65536
                    while remaining > 0:
                        n = min(len(block), remaining)
                        self.wfile.write(block[:n])
                        self.wfile.flush()
                        remaining -= n
                        if outer.chunk_delay_ms > 0:
                            time.sleep(outer.chunk_delay_ms / 1000.0)
                except (BrokenPipeError, ConnectionResetError):
                    pass
                finally:
                    with outer.lock:
                        outer.open_streams -= 1

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.port = self.srv.server_address[1]
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}/video.mp4"

    def close(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()


def pct(sorted_vals: list[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = min(len(sorted_vals) - 1, max(0, int(len(sorted_vals) * p)))
    return sorted_vals[idx]


def bench_health(base: str, total: int, concurrency: int) -> dict:
    lat = []
    errs = 0
    lock = threading.Lock()

    def one(_: int) -> None:
        nonlocal errs
        t0 = time.perf_counter()
        req = urllib.request.Request(base + "/health", method="GET")
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(req, timeout=10) as r:
                r.read()
                if r.status != 200:
                    raise RuntimeError(f"status {r.status}")
            dt = (time.perf_counter() - t0) * 1000
            with lock:
                lat.append(dt)
        except Exception:
            with lock:
                errs += 1

    t0 = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as ex:
        list(ex.map(one, range(total)))
    wall = time.perf_counter() - t0
    lat.sort()
    return {
        "scenario": "health",
        "total": total,
        "concurrency": concurrency,
        "errors": errs,
        "wall_s": round(wall, 3),
        "rps": round(total / wall, 1) if wall else 0,
        "p50_ms": round(pct(lat, 0.50), 2),
        "p95_ms": round(pct(lat, 0.95), 2),
        "p99_ms": round(pct(lat, 0.99), 2),
    }


def soak_stream_range_and_abort(base: str, token: str, mock: RangeMock, concurrency: int) -> dict:
    """Half of requests read fully with Range; half abort early and server must release upstream."""
    range_ok = 0
    abort_ok = 0
    errors: list[str] = []
    lock = threading.Lock()

    def worker(i: int) -> None:
        nonlocal range_ok, abort_ok
        url = base + "/api/media/stream-proxy?url=" + urllib.parse.quote(mock.url, safe="")
        hdrs = {"Authorization": f"Bearer {token}"}
        if i % 2 == 0:
            hdrs["Range"] = "bytes=0-1048575"
        req = urllib.request.Request(url, headers=hdrs, method="GET")
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(req, timeout=30) as r:
                if i % 2 == 0:
                    data = r.read()
                    if r.status == 206 and len(data) == 1048576:
                        with lock:
                            range_ok += 1
                    else:
                        with lock:
                            errors.append(f"range mismatch status={r.status} len={len(data)}")
                else:
                    chunk = r.read(65536 * 2)
                    if len(chunk) == 131072:
                        with lock:
                            abort_ok += 1
        except Exception as exc:  # noqa: BLE001
            with lock:
                errors.append(str(exc)[:120])

    t0 = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as ex:
        list(ex.map(worker, range(concurrency * 2)))
    # Wait briefly for server to drop aborted upstream streams
    deadline = time.monotonic() + 5.0
    baseline_open = 0
    while time.monotonic() < deadline:
        with mock.lock:
            cur = mock.open_streams
        if cur <= baseline_open:
            break
        time.sleep(0.1)
    with mock.lock:
        residual = mock.open_streams
    return {
        "scenario": "stream_range_and_abort",
        "range_ok": range_ok,
        "abort_ok": abort_ok,
        "expected_each": concurrency,
        "residual_mock_open_streams_after_abort": residual,
        "wall_s": round(time.perf_counter() - t0, 3),
        "errors": errors[:10],
        "pass": range_ok == concurrency and abort_ok == concurrency and residual == 0 and not errors,
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--token", default="test-admin-token")
    ap.add_argument("--concurrency", type=int, default=32)
    args = ap.parse_args()
    print(json.dumps(bench_health(args.url.rstrip("/"), 1000, args.concurrency), ensure_ascii=False))
    mock = RangeMock(chunk_delay_ms=1.0)
    try:
        res = soak_stream_range_and_abort(args.url.rstrip("/"), args.token, mock, args.concurrency)
        print(json.dumps(res, ensure_ascii=False))
        if not res["pass"]:
            raise SystemExit(1)
    finally:
        mock.close()


if __name__ == "__main__":
    main()
