"""滑动窗口限流（SQLite 元库共享，多实例一致）。

登录 / 注册等限流窗口写入 `meta.db` 的 `rate_limit_hits` 表，
`app` 与 `scrape-worker` 两个 API 实例共享同一份计数；
数据库不可用时自动退回进程内内存实现，不影响登录可用性。
"""

from __future__ import annotations

import logging
import threading
import time
from collections import deque

from app.core import db

log = logging.getLogger("app.rate_limit")

_lock = threading.Lock()
_windows: dict[tuple[str, str], deque[float]] = {}
_last_sweep = 0.0

# 所有窗口都不超过 10 分钟，超过该时长没命中的桶可以直接丢弃
_SWEEP_EVERY_S = 300.0
_STALE_S = 600.0
_SCHEMA_READY_PATH = ""
_SQLITE_SWEEP_EVERY_S = 300.0
_last_sqlite_sweep = 0.0


def _ensure_schema() -> None:
    """按当前 meta.db 路径惰性建表；路径变化（测试 / 换库）时重建。"""
    global _SCHEMA_READY_PATH
    path = str(db.meta_db_path())
    if _SCHEMA_READY_PATH == path:
        return
    with db.connect() as conn:
        conn.execute(
            """
            CREATE TABLE IF NOT EXISTS rate_limit_hits (
              scope TEXT NOT NULL,
              key TEXT NOT NULL,
              hit_at REAL NOT NULL
            )
            """
        )
        conn.execute(
            """
            CREATE INDEX IF NOT EXISTS idx_rate_limit_lookup
            ON rate_limit_hits(scope, key, hit_at)
            """
        )
        conn.commit()
    _SCHEMA_READY_PATH = path


def _allow_memory(scope: str, key: str, limit: int, window_s: float) -> bool:
    global _last_sweep
    now = time.monotonic()
    with _lock:
        if now - _last_sweep >= _SWEEP_EVERY_S:
            _last_sweep = now
            stale = [k for k, q in _windows.items() if not q or now - q[-1] > _STALE_S]
            for item in stale:
                _windows.pop(item, None)
        bucket = _windows.setdefault((scope, key), deque())
        while bucket and now - bucket[0] >= window_s:
            bucket.popleft()
        if len(bucket) >= limit:
            return False
        bucket.append(now)
        return True


def _allow_sqlite(scope: str, key: str, limit: int, window_s: float) -> bool:
    global _last_sqlite_sweep
    now = time.time()
    cutoff = now - window_s
    with db.connect() as conn:
        conn.execute("BEGIN IMMEDIATE")
        try:
            conn.execute(
                "DELETE FROM rate_limit_hits WHERE scope = ? AND key = ? AND hit_at <= ?",
                (scope, key, cutoff),
            )
            row = conn.execute(
                "SELECT COUNT(*) AS c FROM rate_limit_hits WHERE scope = ? AND key = ?",
                (scope, key),
            ).fetchone()
            count = int(row["c"] or 0) if row else 0
            if count >= limit:
                conn.commit()
                return False
            conn.execute(
                "INSERT INTO rate_limit_hits (scope, key, hit_at) VALUES (?, ?, ?)",
                (scope, key, now),
            )
            if now - _last_sqlite_sweep >= _SQLITE_SWEEP_EVERY_S:
                conn.execute(
                    "DELETE FROM rate_limit_hits WHERE hit_at <= ?",
                    (now - _STALE_S,),
                )
                _last_sqlite_sweep = now
            conn.commit()
            return True
        except Exception:
            conn.rollback()
            raise


def allow(scope: str, key: str, *, limit: int, window_s: float) -> bool:
    """窗口内未超限则记录本次命中并返回 True；超限返回 False（不记录）。"""
    try:
        _ensure_schema()
        return _allow_sqlite(scope, key, limit, window_s)
    except Exception as exc:  # noqa: BLE001
        log.warning("rate limit sqlite fallback: %s", exc)
        return _allow_memory(scope, key, limit, window_s)


def reset() -> None:
    """清空内存窗口并重置建表标记（测试用）。"""
    global _last_sweep, _last_sqlite_sweep, _SCHEMA_READY_PATH
    with _lock:
        _windows.clear()
        _last_sweep = 0.0
    _last_sqlite_sweep = 0.0
    _SCHEMA_READY_PATH = ""
