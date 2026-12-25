"""P2P Search（ed2k 搜索服务）客户端。"""

from __future__ import annotations

import logging
import threading
import time
from typing import Any

import httpx

from app.core.http_pool import shared_client
from app.core.service_config import normalize_base, read_service

log = logging.getLogger("app.p2psearch")

P2PSEARCH_KEY = "p2psearch"
DEFAULT_TIMEOUT_S = 30.0
DEFAULT_SEARCH_WAIT_S = 5
_SEARCH_CACHE_TTL_S = 15.0
_SEARCH_CACHE_MAX = 128
_SEARCH_CACHE: dict[tuple[Any, ...], tuple[float, list[dict[str, Any]]]] = {}
_SEARCH_CACHE_LOCK = threading.Lock()


class P2PSearchError(Exception):
    pass


def clear_cache() -> None:
    """配置切换后清空搜索结果缓存。"""
    with _SEARCH_CACHE_LOCK:
        _SEARCH_CACHE.clear()


def get_config(*, include_secrets: bool = False) -> dict[str, Any]:
    raw, cfg = read_service(
        P2PSEARCH_KEY,
        default_timeout=DEFAULT_TIMEOUT_S,
        timeout_min=5.0,
        timeout_max=120.0,
    )
    cfg["baseUrl"] = normalize_base(cfg["baseUrl"])
    api_key = str(raw.get("apiKey") or "").strip()
    cfg["hasApiKey"] = bool(api_key)
    if include_secrets:
        cfg["apiKey"] = api_key
    return cfg


def _headers(api_key: str) -> dict[str, str]:
    headers = {"Accept": "application/json"}
    if api_key:
        headers["X-API-Key"] = api_key
    return headers


def _request(
    base: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    api_key: str = "",
    timeout: float = DEFAULT_TIMEOUT_S,
) -> dict[str, Any]:
    url = f"{base}{path}"
    try:
        client = shared_client(trust_env=False, follow_redirects=False)
        resp = client.get(
            url,
            params=params,
            headers=_headers(api_key),
            timeout=timeout,
        )
    except httpx.TimeoutException as e:
        raise P2PSearchError("P2P Search 请求超时") from e
    except httpx.HTTPError as e:
        raise P2PSearchError(f"无法连接 P2P Search: {e}") from e
    try:
        body = resp.json() if resp.content else {}
    except Exception as e:
        raise P2PSearchError("P2P Search 返回非 JSON") from e
    if resp.status_code >= 400:
        message = ""
        if isinstance(body, dict):
            message = str(body.get("error") or body.get("message") or "")
        raise P2PSearchError(message or f"P2P Search HTTP {resp.status_code}")
    if not isinstance(body, dict):
        raise P2PSearchError("P2P Search 返回格式错误")
    return body


def health(*, base_url: str = "", timeout_sec: float | None = None) -> dict[str, Any]:
    cfg = get_config(include_secrets=True)
    base = normalize_base(base_url) or cfg["baseUrl"]
    if not base:
        raise P2PSearchError("未配置 P2P Search 地址")
    timeout = float(timeout_sec or cfg["timeoutSec"])
    return _request(base, "/health", api_key=str(cfg.get("apiKey") or ""), timeout=timeout)


def test_connection(
    *,
    base_url: str = "",
    api_key: str = "",
    timeout_sec: float | None = None,
) -> dict[str, Any]:
    """用表单里未保存的地址与密钥测试连接；密钥留空沿用已存值。"""
    cfg = get_config(include_secrets=True)
    base = normalize_base(base_url) or cfg["baseUrl"]
    key = api_key.strip() if api_key.strip() else str(cfg.get("apiKey") or "")
    if not base:
        raise P2PSearchError("未配置 P2P Search 地址")
    timeout = float(timeout_sec or cfg["timeoutSec"])
    body = _request(base, "/health", api_key=key, timeout=timeout)
    if not body.get("ok"):
        raise P2PSearchError("P2P Search 服务未就绪")
    return body


def search(
    keyword: str,
    *,
    limit: int = 20,
    wait: int = DEFAULT_SEARCH_WAIT_S,
    mode: str = "smart",
) -> list[dict[str, Any]]:
    cfg = get_config(include_secrets=True)
    if not cfg["enabled"]:
        raise P2PSearchError("P2P Search 未启用")
    if not cfg["baseUrl"]:
        raise P2PSearchError("未配置 P2P Search 地址")
    kw = str(keyword or "").strip()
    if not kw:
        return []
    timeout = float(cfg["timeoutSec"])
    wait_s = max(1, min(int(wait), int(timeout)))
    limit_n = max(1, min(int(limit), 200))
    cache_key = (
        cfg["baseUrl"],
        kw.lower(),
        limit_n,
        wait_s,
        mode or "smart",
    )
    now = time.monotonic()
    with _SEARCH_CACHE_LOCK:
        cached = _SEARCH_CACHE.get(cache_key)
        if cached and cached[0] > now:
            return [dict(row) for row in cached[1]]
        if cached:
            _SEARCH_CACHE.pop(cache_key, None)

    params = {
        "q": kw,
        "wait": str(wait_s),
        "limit": str(limit_n),
        "mode": mode or "smart",
    }
    body = _request(
        cfg["baseUrl"],
        "/api/search",
        params=params,
        api_key=str(cfg.get("apiKey") or ""),
        timeout=timeout,
    )
    results = body.get("results")
    if not isinstance(results, list):
        return []
    rows = [row for row in results if isinstance(row, dict)]
    with _SEARCH_CACHE_LOCK:
        if len(_SEARCH_CACHE) >= _SEARCH_CACHE_MAX:
            oldest = min(_SEARCH_CACHE, key=lambda k: _SEARCH_CACHE[k][0])
            _SEARCH_CACHE.pop(oldest, None)
        _SEARCH_CACHE[cache_key] = (
            now + _SEARCH_CACHE_TTL_S,
            [dict(row) for row in rows],
        )
    return rows
