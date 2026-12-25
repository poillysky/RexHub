import ast
import asyncio
import os
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

from fastapi import FastAPI
from fastapi.testclient import TestClient

import app.core.db as db
from app.auth import store as auth_store
from app.auth.routes import require_user
from app.core import stream_proxy
from app.core.outbound_http import proxy as outbound_proxy
from app.mcp_api import server as mcp_server
from mcp.server.mcpserver.exceptions import ToolError
from app.rexhub import pan115
from app.search import scope_routes


class Pan115SharePaginationTest(unittest.TestCase):
    def test_multi_page_over_100_dedup_and_order(self):
        all_items = []
        for i in range(1, 251):
            if i % 5 == 0:
                all_items.append({"cid": str(10000 + i), "n": f"dir{i}"})
            else:
                all_items.append({"fid": str(i), "n": f"file{i}"})
        # 在第 2 页混入第 1 页已见过的重复 id，验证按 id 去重
        p0 = all_items[:100]
        p1 = all_items[100:190] + all_items[:10]
        p2 = all_items[190:]
        pages = {0: p0, 100: p1, 200: p2}

        calls = []

        class FakeClient:
            def share_snap(self, payload, **kwargs):
                calls.append(dict(payload))
                rows = pages.get(payload["offset"], [])
                return {"state": True, "data": {"list": rows, "count": len(all_items)}}

        with patch.object(pan115.time, "sleep") as sleep_mock:
            ids = pan115._share_file_ids(FakeClient(), "code", "pwd")

        expected = []
        for it in p0 + p1 + p2:
            val = str(it.get("fid") or it.get("cid"))
            if val not in expected:
                expected.append(val)
        self.assertEqual(ids, expected)
        self.assertEqual(len(ids), 250)
        self.assertEqual(len(calls), 3)
        self.assertEqual([c["offset"] for c in calls], [0, 100, 200])
        self.assertTrue(all(c["limit"] == 100 and c["cid"] == 0 for c in calls))
        self.assertEqual(sleep_mock.call_count, 2)

    def test_stops_when_total_reached_and_max_pages_guard(self):
        class FullClient:
            def __init__(self):
                self.offsets = []

            def share_snap(self, payload, **kwargs):
                self.offsets.append(payload["offset"])
                base = payload["offset"] + 1
                return {
                    "state": True,
                    "data": {
                        "list": [{"fid": str(base + i)} for i in range(100)],
                        "count": 150 if self.max_pages_case is False else 100000,
                    },
                }

        client = FullClient()
        client.max_pages_case = False
        with patch.object(pan115.time, "sleep"):
            ids = pan115._share_file_ids(client, "s", "p")
        # count=150 时即使第二页给满 100 条，达到 offset>=count 或满页边界应停止
        self.assertLessEqual(len(client.offsets), 3)
        self.assertTrue(ids)

        client2 = FullClient()
        client2.max_pages_case = True
        with patch.object(pan115, "_SHARE_MAX_PAGES", 4), patch.object(
            pan115.time, "sleep"
        ):
            ids2 = pan115._share_file_ids(client2, "s", "p")
        self.assertEqual(len(client2.offsets), 4)
        self.assertEqual(len(ids2), 400)


class ThumbCacheTest(unittest.TestCase):
    def setUp(self):
        self._p_budget = patch.object(pan115, "_THUMB_BYTES_BUDGET", 1000)
        self._p_budget.start()
        with pan115._thumbs_lock:
            pan115._thumbs.clear()
            pan115._thumbs_bytes = 0

    def tearDown(self):
        self._p_budget.stop()
        with pan115._thumbs_lock:
            pan115._thumbs.clear()
            pan115._thumbs_bytes = 0

    def test_evicts_by_byte_budget_and_updates_existing(self):
        pan115._remember_thumb("a", (b"x" * 400, "image/jpeg"))
        pan115._remember_thumb("b", (b"y" * 400, "image/jpeg"))
        pan115._remember_thumb("c", (b"z" * 400, "image/jpeg"))
        with pan115._thumbs_lock:
            self.assertEqual(list(pan115._thumbs.keys()), ["b", "c"])
            self.assertEqual(pan115._thumbs_bytes, 800)

        # 覆盖已有 key 不重复累计字节
        pan115._remember_thumb("b", (b"B" * 600, "image/png"))
        with pan115._thumbs_lock:
            self.assertEqual(pan115._thumbs_bytes, 1000)
            self.assertEqual(list(pan115._thumbs.keys()), ["c", "b"])

        # 单张超过 _THUMB_MAX_BYTES 不写入
        pan115._remember_thumb("huge", (b"q" * (pan115._THUMB_MAX_BYTES + 1), "image/jpeg"))
        self.assertNotIn("huge", pan115._thumbs)

    def test_hit_moves_to_end_and_thread_safety(self):
        with patch.object(pan115, "_THUMB_BYTES_BUDGET", 64 * 1024):
            for i in range(10):
                pan115._remember_thumb(f"k{i}", (bytes([i]) * 1024, "image/jpeg"))
            with patch.object(pan115, "_bound_client", side_effect=AssertionError("miss")):
                data, ct = pan115.thumbnail("k3")
            self.assertEqual(ct, "image/jpeg")
            self.assertEqual(list(pan115._thumbs.keys())[-1], "k3")

            errors = []

            def worker(tid: int):
                try:
                    for i in range(200):
                        key = f"t{(tid * 7 + i) % 30}"
                        pan115._remember_thumb(key, (b"a" * 1024, "image/jpeg"))
                        with pan115._thumbs_lock:
                            hit = pan115._thumbs.get(key)
                            if hit:
                                pan115._thumbs.move_to_end(key)
                except Exception as exc:  # noqa: BLE001
                    errors.append(exc)

            threads = [threading.Thread(target=worker, args=(t,)) for t in range(12)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=10)
            self.assertEqual(errors, [])
            with pan115._thumbs_lock:
                self.assertEqual(
                    pan115._thumbs_bytes,
                    sum(len(v[0]) for v in pan115._thumbs.values()),
                )
                self.assertLessEqual(len(pan115._thumbs), pan115._THUMB_LIMIT)


class LastAdminTransactionTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self._old_db = os.environ.get("SNS_META_DB")
        os.environ["SNS_META_DB"] = str(Path(self._tmp.name) / "meta.db")
        self._p_init = patch.object(db, "_initialized", False)
        self._p_wal = patch.object(db, "_wal_ready", False)
        self._p_init.start()
        self._p_wal.start()
        db.init_db()
        with db.connect() as conn:
            for uid, name, adm in ((1, "admin1", 1), (2, "admin2", 1), (3, "user3", 0)):
                conn.execute(
                    "INSERT INTO users (id, username, password_hash, is_admin) VALUES (?, ?, 'x', ?)",
                    (uid, name, adm),
                )
            conn.commit()

    def tearDown(self):
        self._p_init.stop()
        self._p_wal.stop()
        if self._old_db is None:
            os.environ.pop("SNS_META_DB", None)
        else:
            os.environ["SNS_META_DB"] = self._old_db
        self._tmp.cleanup()

    def _run_race(self, fn1, fn2):
        barrier = threading.Barrier(2)
        outcomes = []

        def wrap(fn):
            barrier.wait(timeout=5)
            try:
                fn()
                outcomes.append("ok")
            except ValueError as exc:
                outcomes.append(str(exc))

        t1 = threading.Thread(target=wrap, args=(fn1,))
        t2 = threading.Thread(target=wrap, args=(fn2,))
        t1.start()
        t2.start()
        t1.join(timeout=15)
        t2.join(timeout=15)
        self.assertFalse(t1.is_alive() or t2.is_alive(), "事务并发不应死锁")
        return outcomes

    def test_concurrent_demote_two_admins_keeps_at_least_one(self):
        for _ in range(10):
            with db.connect() as conn:
                conn.execute("UPDATE users SET is_admin = 1 WHERE id IN (1, 2)")
                conn.commit()
            outcomes = self._run_race(
                lambda: auth_store.set_user_role(1, False, actor_id=99),
                lambda: auth_store.set_user_role(2, False, actor_id=99),
            )
            self.assertEqual(sorted(outcomes), ["ok", "不能取消最后一个管理员"])
            self.assertGreaterEqual(auth_store.admin_count(), 1)

    def test_concurrent_demote_and_delete_keeps_at_least_one(self):
        for _ in range(10):
            # 每轮重置确保 1、2 号均为管理员
            with db.connect() as conn:
                conn.execute("DELETE FROM users WHERE id = 2")
                conn.execute("UPDATE users SET is_admin = 1 WHERE id = 1")
                conn.execute(
                    "INSERT INTO users (id, username, password_hash, is_admin) VALUES (2, 'admin2', 'x', 1)"
                )
                conn.commit()
            outcomes = self._run_race(
                lambda: auth_store.set_user_role(1, False, actor_id=99),
                lambda: auth_store.delete_user(2, actor_id=99),
            )
            self.assertEqual(outcomes.count("ok"), 1)
            self.assertTrue(
                any(
                    msg in ("不能删除最后一个管理员", "不能取消最后一个管理员")
                    for msg in outcomes
                )
            )
            self.assertGreaterEqual(auth_store.admin_count(), 1)


class ScopeSearchGuardTest(unittest.TestCase):
    def setUp(self):
        with scope_routes._SCOPE_CACHE_LOCK:
            scope_routes._SCOPE_CACHE.clear()
            scope_routes._SCOPE_INFLIGHT.clear()

    def tearDown(self):
        with scope_routes._SCOPE_CACHE_LOCK:
            scope_routes._SCOPE_CACHE.clear()
            scope_routes._SCOPE_INFLIGHT.clear()

    def test_route_le_limits_return_422(self):
        app = FastAPI()
        app.include_router(scope_routes.router)
        app.dependency_overrides[require_user] = lambda: {"id": 1}
        client = TestClient(app)
        self.assertEqual(client.get("/search/scope?keyword=abc&page=101").status_code, 422)
        self.assertEqual(
            client.get("/search/scope?keyword=abc&page_size=101").status_code, 422
        )

    def test_direct_call_value_error_and_mcp_compatible(self):
        for kwargs in ({"page": 101}, {"page_size": 101}, {"page": 0}, {"page_size": 0}):
            with self.assertRaises(ValueError) as cm:
                scope_routes.run_scope_search(keyword="测试词", **kwargs)
            self.assertTrue(str(cm.exception))

        # MCP 侧 page 同步 clamp 到 100，使用 mock 避免触达真实搜索源
        with patch.object(
            mcp_server, "run_scope_search", return_value={"items": []}
        ) as mocked_run:
            out = asyncio.run(mcp_server.search_scope(keyword="测试词", page=200))
        self.assertEqual(out, {"items": []})
        self.assertEqual(mocked_run.call_args.kwargs["page"], 100)

        with self.assertRaises(ToolError):
            asyncio.run(mcp_server.search_scope(keyword="   "))

    def test_max_want_hard_cap(self):
        seen_wants = []

        def fake_fetch(keyword, want, **kwargs):
            seen_wants.append(want)
            return []

        with patch.dict(scope_routes._FETCHERS, {"bitmagnet": fake_fetch}):
            scope_routes.run_scope_search(
                keyword="测试词", page=100, page_size=100, source="bitmagnet"
            )
        self.assertEqual(seen_wants, [scope_routes._SCOPE_MAX_WANT])
        self.assertEqual(scope_routes._SCOPE_MAX_WANT, 5000)

    def test_single_flight_computes_once_for_concurrent_callers(self):
        calls = 0
        lock = threading.Lock()

        def slow_fetch(keyword, want, **kwargs):
            nonlocal calls
            with lock:
                calls += 1
            time.sleep(0.15)
            return [
                {
                    "title": "资源A",
                    "sizeBytes": 100,
                    "links": [],
                    "_published": None,
                }
            ]

        results = []
        barrier = threading.Barrier(10)

        def worker():
            barrier.wait(timeout=5)
            results.append(
                scope_routes.run_scope_search(
                    keyword="并发词", source="bitmagnet", page=1, page_size=20
                )
            )

        with patch.dict(scope_routes._FETCHERS, {"bitmagnet": slow_fetch}):
            threads = [threading.Thread(target=worker) for _ in range(10)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=10)

        self.assertEqual(len(results), 10)
        self.assertEqual(calls, 1)
        self.assertTrue(all(r["items"][0]["title"] == "资源A" for r in results))

    def test_single_flight_source_errors_not_cached_but_shared(self):
        calls = 0
        lock = threading.Lock()

        def failing_fetch(keyword, want, **kwargs):
            nonlocal calls
            with lock:
                calls += 1
            time.sleep(0.1)
            raise RuntimeError("上游故障")

        results = []
        barrier = threading.Barrier(6)

        def worker():
            barrier.wait(timeout=5)
            results.append(
                scope_routes.run_scope_search(keyword="故障词", source="bitmagnet")
            )

        with patch.dict(scope_routes._FETCHERS, {"bitmagnet": failing_fetch}):
            threads = [threading.Thread(target=worker) for _ in range(6)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=10)

        self.assertEqual(calls, 1)
        self.assertTrue(all(r["sourceErrors"] for r in results))
        self.assertEqual(len(scope_routes._SCOPE_CACHE), 0)

    def test_single_flight_wait_timeout_does_not_deadlock(self):
        started = threading.Event()
        release = threading.Event()

        def stuck_fetch(keyword, want, **kwargs):
            started.set()
            release.wait(timeout=5)
            return []

        def other_fetch(keyword, want, **kwargs):
            return []

        with patch.dict(
            scope_routes._FETCHERS,
            {"bitmagnet": stuck_fetch, "cloudsaver": other_fetch, "p2psearch": other_fetch},
        ), patch.object(scope_routes, "_SCOPE_SINGLEFLIGHT_TIMEOUT_S", 0.1):
            t = threading.Thread(
                target=lambda: scope_routes.run_scope_search(
                    keyword="超时词", source="bitmagnet"
                )
            )
            t.start()
            self.assertTrue(started.wait(timeout=5))
            # 第二调用方等待 0.1s 超时后自行重算并返回，不等首请求释放
            out = scope_routes.run_scope_search(keyword="超时词", source="bitmagnet")
            self.assertIn("items", out)
            release.set()
            t.join(timeout=5)
            self.assertFalse(t.is_alive())


class OutboundProxyTTLTest(unittest.TestCase):
    def tearDown(self):
        outbound_proxy.invalidate_outbound_config_cache()

    def test_cache_ttl_expiry_reloads_without_change_hook(self):
        cfg = {"proxyEnabled": True, "proxyUrl": "http://127.0.0.1:7890"}
        reads = 0

        def fake_get_setting(key):
            nonlocal reads
            reads += 1
            return dict(cfg)

        with patch.object(outbound_proxy.settings_store, "get_setting", fake_get_setting), patch.object(
            outbound_proxy, "_CFG_TTL_SEC", 0.05
        ):
            outbound_proxy.invalidate_outbound_config_cache()
            self.assertEqual(outbound_proxy.resolve_proxy_url(), "http://127.0.0.1:7890")
            self.assertEqual(outbound_proxy.resolve_proxy_url(), "http://127.0.0.1:7890")
            self.assertEqual(reads, 1)

            # 跨进程直接改库，不触发本进程 change hook；TTL 到期后自动重读
            cfg["proxyUrl"] = "http://127.0.0.1:7891"
            time.sleep(0.07)
            self.assertEqual(outbound_proxy.resolve_proxy_url(), "http://127.0.0.1:7891")
            self.assertEqual(reads, 2)

    def test_change_hook_invalidates_immediately(self):
        cfg = {"proxyEnabled": True, "proxyUrl": "http://127.0.0.1:7890"}
        with patch.object(outbound_proxy.settings_store, "get_setting", lambda k: dict(cfg)):
            outbound_proxy.invalidate_outbound_config_cache()
            self.assertEqual(outbound_proxy.resolve_proxy_url(), "http://127.0.0.1:7890")
            cfg["proxyUrl"] = "http://127.0.0.1:7892"
            self.assertEqual(outbound_proxy.resolve_proxy_url(), "http://127.0.0.1:7890")
            outbound_proxy.invalidate_outbound_config_cache()
            self.assertEqual(outbound_proxy.resolve_proxy_url(), "http://127.0.0.1:7892")


class _CountingHTTPServer(ThreadingHTTPServer):
    def __init__(self, addr, handler_cls):
        super().__init__(addr, handler_cls)
        self.connections = 0
        self.conn_lock = threading.Lock()

    def get_request(self):
        with self.conn_lock:
            self.connections += 1
        return super().get_request()


class StreamProxySharedClientTest(unittest.TestCase):
    def tearDown(self):
        stream_proxy.close_shared_client()

    def test_reuses_client_and_connection_and_closes_only_response(self):
        payload = b"0123456789abcdef" * 4096

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "video/mp4")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *args):
                pass

        server = _CountingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            port = server.server_address[1]
            url = f"http://127.0.0.1:{port}/media.mp4"
            from fastapi import Request

            req = Request({"type": "http", "headers": []})
            with patch.object(stream_proxy, "is_safe_media_url", return_value=True):
                client_before = stream_proxy.get_shared_client()
                for _ in range(3):
                    resp = stream_proxy.proxy_media_stream(req, url)
                    chunks = []

                    async def _drain():
                        async for chunk in resp.body_iterator:
                            chunks.append(chunk)

                    asyncio.run(_drain())
                    self.assertEqual(b"".join(chunks), payload)
                    self.assertFalse(client_before.is_closed)
                self.assertIs(stream_proxy.get_shared_client(), client_before)
            self.assertEqual(server.connections, 1, "keep-alive 下应复用同一上游连接")
        finally:
            server.shutdown()
            server.server_close()

    def test_error_status_closes_response_but_keeps_client(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(403)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            from fastapi import HTTPException, Request

            req = Request({"type": "http", "headers": []})
            client = stream_proxy.get_shared_client()
            with patch.object(stream_proxy, "is_safe_media_url", return_value=True):
                with self.assertRaises(HTTPException) as cm:
                    stream_proxy.proxy_media_stream(
                        req, f"http://127.0.0.1:{server.server_address[1]}/x"
                    )
            self.assertEqual(cm.exception.status_code, 502)
            self.assertFalse(client.is_closed)
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
