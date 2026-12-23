import asyncio
import os
import unittest
from unittest.mock import patch

from app.mcp_api import auth, server


class _EchoApp:
    def __init__(self):
        self.called = False

    async def __call__(self, scope, receive, send):
        self.called = True
        await send({"type": "http.response.start", "status": 200, "headers": []})
        await send({"type": "http.response.body", "body": b"ok"})


def _scope(authorization: str | None = None) -> dict:
    headers = []
    if authorization is not None:
        headers.append((b"authorization", authorization.encode("latin-1")))
    return {
        "type": "http",
        "method": "POST",
        "path": "/api/mcp",
        "headers": headers,
    }


async def _run_middleware(app, scope):
    messages = []

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(message):
        messages.append(message)

    await app(scope, receive, send)
    return messages


class MCPAuthTest(unittest.IsolatedAsyncioTestCase):
    async def test_missing_token_rejected(self):
        inner = _EchoApp()
        messages = await _run_middleware(auth.MCPAuthMiddleware(inner), _scope())
        self.assertEqual(messages[0]["status"], 401)
        self.assertFalse(inner.called)

    async def test_wrong_token_rejected(self):
        inner = _EchoApp()
        with patch.dict(os.environ, {"REXHUB_MCP_TOKEN": "secret"}, clear=False), patch.object(
            auth.auth_store, "user_from_token", return_value=None
        ):
            messages = await _run_middleware(
                auth.MCPAuthMiddleware(inner), _scope("Bearer nope")
            )
        self.assertEqual(messages[0]["status"], 401)
        self.assertFalse(inner.called)

    async def test_static_token_accepted(self):
        inner = _EchoApp()
        with patch.dict(os.environ, {"REXHUB_MCP_TOKEN": "secret"}, clear=False):
            messages = await _run_middleware(
                auth.MCPAuthMiddleware(inner), _scope("Bearer secret")
            )
        self.assertEqual(messages[0]["status"], 200)
        self.assertTrue(inner.called)

    async def test_session_token_accepted(self):
        inner = _EchoApp()
        with patch.dict(os.environ, {"REXHUB_MCP_TOKEN": ""}, clear=False), patch.object(
            auth.auth_store, "user_from_token", return_value={"id": 1}
        ) as lookup:
            messages = await _run_middleware(
                auth.MCPAuthMiddleware(inner), _scope("Bearer session-token")
            )
        self.assertEqual(messages[0]["status"], 200)
        self.assertTrue(inner.called)
        lookup.assert_called_once_with("session-token")


class MCPServerRegistryTest(unittest.IsolatedAsyncioTestCase):
    async def test_read_only_tools_registered(self):
        tools = await server.mcp.list_tools()
        names = {t.name for t in tools}
        self.assertEqual(
            names,
            {
                "search_scope",
                "sehuatang_search",
                "sehuatang_detail",
                "sehuatang_browse",
                "bitmagnet_search",
                "bitmagnet_detail",
                "cloudsaver_search",
                "media_search",
                "media_detail",
                "media_person_works",
                "av_search",
                "av_movie",
                "av_actor_works",
                "av_browse",
                "av_tags",
                "av_maker_works",
                "av_rank",
                "av_latest",
                "av_entity",
                "av_list_detail",
                "media_discover",
                "sehuatang_boards",
                "web_search",
            },
        )
        instructions = server.mcp.instructions
        assert instructions is not None
        self.assertIn("只读", instructions)

    async def test_search_scope_empty_keyword_rejected(self):
        from mcp.server.mcpserver.exceptions import ToolError

        with self.assertRaises(ToolError):
            await server.search_scope(keyword="   ")


if __name__ == "__main__":
    unittest.main()
