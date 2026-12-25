#!/usr/bin/env python3
"""Differential check of all 23 MCP tools between Python reference and Rust binary.

Uses the official Python MCP Streamable HTTP client against two isolated instances
sharing identical seeded temp SQLite DBs and local mock upstreams.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import re
import shutil
import sys
import tempfile
from datetime import timedelta
from pathlib import Path
from typing import Any

from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from mcp.shared._httpx_utils import create_mcp_http_client

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract_harness as ch  # noqa: E402
from mcp_e2e import EXPECTED_TOOL_NAMES  # noqa: E402

ADDR_RE = re.compile(r"0x[0-9a-fA-F]{6,}")


def normalize(val: Any, inst: ch.SandboxInstance, key: str = "") -> Any:
    if isinstance(val, dict):
        out = {}
        for k, v in val.items():
            if k in ch.VOLATILE_KEYS:
                out[k] = "<volatile>"
            else:
                out[k] = normalize(v, inst, k)
        return out
    if isinstance(val, list):
        return [normalize(x, inst, key) for x in val]
    if isinstance(val, str):
        if key == "meta_db":
            return "<META_DB>"
        for p in sorted({str(inst.root_dir), str(inst.root_dir.resolve())}, key=len, reverse=True):
            val = val.replace(p, "<TMP>")
        val = val.replace(str(inst.meta_db), "<META_DB_PATH>")
        return ADDR_RE.sub("0xADDR", val)
    if isinstance(val, int) and key in ("checked_at",) and val > 1_700_000_000:
        return "<EPOCH>"
    return val


def tool_cases() -> dict[str, dict[str, Any]]:
    return {
        "search_scope": {"keyword": "ABC", "scope": "movie", "page": 1, "page_size": 10},
        "sehuatang_search": {"keyword": "ABC", "page": 1, "page_size": 10},
        "sehuatang_detail": {"hash": "0123456789abcdef0123456789abcdef"},
        "bitmagnet_search": {"keyword": "ABC", "page": 1},
        "bitmagnet_detail": {"hash": "0123456789abcdef0123456789abcdef"},
        "cloudsaver_search": {"keyword": "ABC"},
        "sehuatang_browse": {"page": 1, "page_size": 10},
        "media_search": {"query": "Inception", "source": "tmdb", "limit": 5},
        "media_detail": {"media_id": "tmdb:movie/123"},
        "media_person_works": {"person_id": "tmdb:person/42", "name": "Tom", "limit": 5},
        "av_search": {"query": "ABC-123", "type": "code", "limit": 5},
        "av_movie": {"movie_id": "12345", "limit": 5},
        "av_actor_works": {"actor_id": "a1", "name": "Actor", "limit": 5, "page": 1},
        "av_browse": {"category": "0", "page": 1, "limit": 5},
        "av_tags": {"category": "0"},
        "av_maker_works": {"name": "TestMaker", "page": 1, "limit": 5},
        "av_rank": {"category": "0", "period": "daily"},
        "av_latest": {"category": "0", "page": 1, "limit": 5, "sort_by": "update", "filter_by": "all"},
        "av_entity": {"kind": "maker", "id": "123"},
        "av_list_detail": {"id": "123"},
        "media_discover": {"source": "tmdb", "media_type": "movie", "page": 1},
        "sehuatang_boards": {},
        "web_search": {"query": "test", "limit": 3},
        # Validation failure probes
    }


async def collect_tools(base_url: str, bearer: str) -> dict[str, Any]:
    http_client = create_mcp_http_client(headers={"Authorization": f"Bearer {bearer}"})
    out: dict[str, Any] = {}
    async with streamable_http_client(base_url.rstrip("/") + "/api/mcp", http_client=http_client, terminate_on_close=True) as streams:
        read_stream, write_stream = streams[0], streams[1]
        async with ClientSession(read_stream, write_stream, read_timeout_seconds=45.0) as session:
            await session.initialize()
            tools = await session.list_tools()
            names = sorted(t.name for t in tools.tools)
            assert set(names) == EXPECTED_TOOL_NAMES and len(names) == 23, names
            for name, args in tool_cases().items():
                try:
                    res = await session.call_tool(name, args)
                    text = res.content[0].text if res.content and hasattr(res.content[0], "text") else None
                    parsed_text = None
                    if isinstance(text, str):
                        try:
                            parsed_text = json.loads(text)
                        except Exception:
                            parsed_text = text
                    out[name] = {
                        "is_error": bool(res.is_error),
                        "structured": res.structured_content,
                        "text": parsed_text,
                    }
                except Exception as exc:  # noqa: BLE001
                    out[name] = {"exception": f"{type(exc).__name__}: {exc}"}
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust-bin", required=True)
    ap.add_argument("--report", default="/tmp/rexhub-mcp-diffs.json")
    args = ap.parse_args()

    base = Path(tempfile.mkdtemp(prefix="rexhub-mcp-diff-"))
    mock = ch.MockUpstream()
    try:
        settings = ch.seed_settings(mock)
        # Route web_search to a local SearXNG mock so real result parsing is compared (no Serper outbound)
        settings["web.search"] = {"enabled": True, "provider": "searxng", "baseUrl": mock.base_url, "apiKey": ""}
        mock.set("/search", 200, {"results": [{"title": "Example Result", "url": "https://example.com/a", "content": "snippet"}]}, "application/json")
        db_py = base / "py.db"
        ch.create_seeded_db(db_py, settings)
        db_rs = base / "rs.db"
        shutil.copy2(db_py, db_rs)
        pyroot = ch.prepare_python_tree(base / "pyroot")
        rsroot = base / "rsroot"
        rsroot.mkdir(parents=True, exist_ok=True)
        for sub in ("maps", "config"):
            shutil.copytree(Path("/Volumes/vol1T/project/RexHub/server") / sub, rsroot / sub, dirs_exist_ok=True)

        inst_py = ch.SandboxInstance("python", pyroot, db_py, ch.make_free_port())
        inst_rs = ch.SandboxInstance(
            "rust", rsroot, db_rs, ch.make_free_port(),
            rust_bin=Path(args.rust_bin).resolve(),
            extra_env={"REXHUB_APP_ROOT": str(rsroot), "RUST_LOG": "warn"},
        )
        inst_py.start()
        inst_rs.start()
        try:
            py_res = asyncio.run(collect_tools(inst_py.base_url, "test-admin-token"))
            rs_res = asyncio.run(collect_tools(inst_rs.base_url, "test-admin-token"))
            diffs: dict[str, Any] = {}
            for name in sorted(EXPECTED_TOOL_NAMES | set(tool_cases())):
                p = normalize(py_res.get(name), inst_py)
                r = normalize(rs_res.get(name), inst_rs)
                # If both are validation errors, compare exact text (error messages are deterministic)
                if p != r:
                    diffs[name] = {"python": p, "rust": r}
            report = {
                "workspace": str(base),
                "total_tools": len(py_res),
                "matched": len(EXPECTED_TOOL_NAMES) - len(diffs),
                "diffs_count": len(diffs),
                "diffs": diffs,
            }
            Path(args.report).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
            print(f"MCP tool diffs: {len(diffs)}/{len(py_res)}; report={args.report}")
            for name, d in diffs.items():
                print(f"DIFF {name}:")
                print("  py  ", json.dumps(d["python"], ensure_ascii=False)[:400])
                print("  rust", json.dumps(d["rust"], ensure_ascii=False)[:400])
            return 0 if not diffs else 1
        finally:
            inst_py.stop()
            inst_rs.stop()
    finally:
        mock.close()


if __name__ == "__main__":
    raise SystemExit(main())
