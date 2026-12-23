"""共享 HTTP 连接池：外部服务聚合请求复用 keep-alive 连接。"""

from __future__ import annotations

from functools import lru_cache

import httpx

DEFAULT_TIMEOUT_S = 30.0


@lru_cache(maxsize=8)
def shared_client(
    *,
    trust_env: bool = False,
    follow_redirects: bool = False,
) -> httpx.Client:
    """按配置复用 httpx.Client；单次请求通过 timeout 覆盖超时。"""
    return httpx.Client(
        timeout=httpx.Timeout(DEFAULT_TIMEOUT_S),
        trust_env=trust_env,
        follow_redirects=follow_redirects,
        limits=httpx.Limits(
            max_connections=100,
            max_keepalive_connections=20,
        ),
    )
