#!/usr/bin/env python3
"""Official Python MCP client end-to-end acceptance test for /api/mcp."""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
import urllib.error
import urllib.request
from pathlib import Path

from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from mcp.shared._httpx_utils import create_mcp_http_client

EXPECTED_TOOL_NAMES = {
    "search_scope", "sehuatang_search", "sehuatang_detail", "bitmagnet_search",
    "bitmagnet_detail", "cloudsaver_search", "sehuatang_browse", "media_search",
    "media_detail", "media_person_works", "av_search", "av_movie", "av_actor_works",
    "av_browse", "av_tags", "av_maker_works", "av_rank", "av_latest", "av_entity",
    "av_list_detail", "media_discover", "sehuatang_boards", "web_search",
}


def plain_post(url: str, payload: dict, bearer: str | None = None, session_id: str | None = None, timeout: float = 10.0) -> tuple[int, dict, dict | None, str]:
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    if bearer:
        headers["Authorization"] = f"Bearer {bearer}"
    if session_id:
        headers["Mcp-Session-Id"] = session_id
    req = urllib.request.Request(url, data=json.dumps(payload).encode("utf-8"), headers=headers, method="POST")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8")
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, (json.loads(raw) if raw else None), raw
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8")
        try:
            parsed = json.loads(raw) if raw else None
        except Exception:
            parsed = None
        return exc.code, {k.lower(): v for k, v in exc.headers.items()}, parsed, raw


async def run_e2e(base_url: str, bearer: str, success_tool: str | None, success_args: dict | None) -> None:
    mcp_url = base_url.rstrip("/") + "/api/mcp"
    # 1. Unauthorized request must be 401 + WWW-Authenticate: Bearer + JSON detail
    st, hdrs, parsed, _ = plain_post(
        mcp_url,
        {"jsonrpc": "2.0", "id": 99, "method": "ping"},
        bearer=None,
    )
    assert st == 401, f"expected 401 unauthorized, got {st}"
    assert hdrs.get("www-authenticate", "").lower().startswith("bearer"), hdrs
    assert isinstance(parsed, dict) and isinstance(parsed.get("detail"), str), parsed
    print("PASS unauthenticated 401 + WWW-Authenticate")

    # 2. Official MCP client handshake, list_tools, call_tool and session termination
    http_client = create_mcp_http_client(headers={"Authorization": f"Bearer {bearer}"})
    async with streamable_http_client(mcp_url, http_client=http_client, terminate_on_close=True) as streams:
        read_stream, write_stream = streams[0], streams[1]
        async with ClientSession(read_stream, write_stream) as session:
            init_result = await session.initialize()
            print("PASS initialize:", init_result.server_info.name, init_result.protocol_version)
            assert init_result.server_info.name == "rexhub", init_result.server_info

            tools = await session.list_tools()
            names = {t.name for t in tools.tools}
            assert names == EXPECTED_TOOL_NAMES, f"tool names mismatch: missing={EXPECTED_TOOL_NAMES - names}, extra={names - EXPECTED_TOOL_NAMES}"
            assert len(tools.tools) == 23
            for t in tools.tools:
                assert t.input_schema and isinstance(t.input_schema, dict), f"missing inputSchema for {t.name}"
            print("PASS tools/list 23 read-only tools with schemas")

            # Tool parameter validation error: must be MCP result isError=true, HTTP handled by SDK
            bad = await session.call_tool("sehuatang_search", {"keyword": "  "})
            assert bad.is_error is True, f"expected isError=True, got {bad}"
            text = bad.content[0].text if bad.content else ""
            assert "Error executing tool sehuatang_search" in text, text
            print("PASS tool validation error envelope")

            if success_tool:
                ok = await session.call_tool(success_tool, success_args or {})
                assert ok.is_error is False, f"expected success, got {ok.content}"
                assert isinstance(ok.structured_content, dict), f"missing structuredContent dict: {ok}"
                print(f"PASS call_tool({success_tool}) structuredContent dict")

            ping = await session.send_ping()
            assert ping is not None
            print("PASS session ping")

    # 3. Explicit session termination and reuse rejection via raw HTTP
    st, hdrs, body, _ = plain_post(
        mcp_url,
        {"jsonrpc": "2.0", "id": 100, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "probe", "version": "1"}}},
        bearer=bearer,
    )
    assert st == 200 and body and "result" in body, (st, body)
    sid = hdrs.get("mcp-session-id")
    assert sid and isinstance(sid, str), f"missing Mcp-Session-Id on initialize: {hdrs}"
    del_req = urllib.request.Request(mcp_url, headers={"Authorization": f"Bearer {bearer}", "Mcp-Session-Id": sid}, method="DELETE")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(del_req, timeout=10) as resp:
        assert resp.status == 200, f"DELETE expected 200, got {resp.status}"

    st_after, _, after_body, _ = plain_post(mcp_url, {"jsonrpc": "2.0", "id": 101, "method": "ping"}, bearer=bearer, session_id=sid)
    assert st_after == 404, f"expected 404 after DELETE session, got {st_after} {after_body}"
    print("PASS explicit DELETE session and subsequent 404")
    print("ALL MCP E2E CHECKS PASSED")


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--url", default="http://127.0.0.1:8020")
    p.add_argument("--bearer", required=True)
    p.add_argument("--success-tool", default="")
    p.add_argument("--success-args", default="{}")
    args = p.parse_args()
    asyncio.run(run_e2e(args.url, args.bearer, args.success_tool or None, json.loads(args.success_args)))


if __name__ == "__main__":
    main()
