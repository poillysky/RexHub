"""RexHub MCP 端点鉴权。

允许三种 Bearer：
- 环境变量 ``REXHUB_MCP_TOKEN``（给 DSH 用的长期静态 token）
- 有效的 RexHub 会话 token（登录接口签发的 30 天会话）
- 设置页生成的 API Key（长期有效，可随时撤销）

未授权一律 401，未设置 token 且会话无效时不开放。
"""

from __future__ import annotations

import hmac
import os

import app.auth.store as auth_store


def configured_token() -> str:
    return (os.environ.get("REXHUB_MCP_TOKEN") or "").strip()


def _bearer_token(scope: dict) -> str:
    for key, value in scope.get("headers") or []:
        if key.decode("latin-1").lower() != "authorization":
            continue
        raw = value.decode("latin-1").strip()
        scheme, _, token = raw.partition(" ")
        if scheme.lower() == "bearer":
            return token.strip()
        return ""
    return ""


def is_authorized(token: str) -> bool:
    """校验 MCP 请求 Bearer token。"""
    if not token:
        return False
    expected = configured_token()
    if expected and hmac.compare_digest(token, expected):
        return True
    try:
        return bool(auth_store.user_from_token(token))
    except Exception:
        return False


class MCPAuthMiddleware:
    """包在 MCP ASGI app 外层的 Bearer 鉴权。"""

    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        if scope.get("type") == "http":
            token = _bearer_token(scope)
            if not is_authorized(token):
                from starlette.responses import JSONResponse

                response = JSONResponse(
                    {
                        "detail": "MCP 未授权：需要 Authorization: Bearer "
                        "<REXHUB_MCP_TOKEN 或有效的 RexHub 会话 token>"
                    },
                    status_code=401,
                    headers={"WWW-Authenticate": "Bearer"},
                )
                await response(scope, receive, send)
                return
        await self.app(scope, receive, send)
