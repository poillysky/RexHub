#!/usr/bin/env python3
"""Probe Python MCP Streamable HTTP wire behavior inside the isolated sandbox."""

from __future__ import annotations

import http.client
import json
import tempfile
import time
from pathlib import Path
import sys

TOOLS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS_DIR))
import contract_harness as ch  # noqa: E402


def raw_http(base: str, method: str, path: str, headers: dict[str, str], body: dict | None = None, read_limit: int = 65536) -> dict:
    host = "127.0.0.1"
    port = int(base.rsplit(":", 1)[1])
    conn = http.client.HTTPConnection(host, port, timeout=4.0)
    raw_body = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
    hdrs = dict(headers)
    if raw_body is not None:
        hdrs.setdefault("Content-Type", "application/json")
    try:
        conn.request(method, path, body=raw_body, headers=hdrs)
        resp = conn.getresponse()
        data = resp.read(read_limit)
        hdr_dict = {k.lower(): v for k, v in resp.getheaders()}
        parsed = None
        try:
            parsed = json.loads(data.decode("utf-8")) if data else None
        except Exception:
            parsed = None
        return {
            "status": resp.status,
            "headers": {k: v for k, v in hdr_dict.items() if k in ("content-type", "mcp-session-id", "mcp-protocol-version", "www-authenticate", "cache-control", "allow")},
            "body_json": parsed,
            "body_text_preview": data[:600].decode("utf-8", "replace") if parsed is None else None,
        }
    except Exception as exc:  # noqa: BLE001
        return {"exception": type(exc).__name__, "message": str(exc)[:200]}
    finally:
        conn.close()


def main() -> None:
    base_dir = Path(tempfile.mkdtemp(prefix="rexhub-mcp-probe-"))
    mock = ch.MockUpstream()
    try:
        db = base_dir / "meta.db"
        ch.create_seeded_db(db, ch.seed_settings(mock))
        pyroot = ch.prepare_python_tree(base_dir / "r")
        inst = ch.SandboxInstance("python", pyroot, db, ch.make_free_port())
        inst.start()
        try:
            accept = {"Accept": "application/json, text/event-stream"}
            auth = {"Authorization": "Bearer test-admin-token", **accept}
            init_req = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "contract-probe", "version": "1.0"},
                },
            }
            results: dict = {}
            results["initialize_no_auth"] = raw_http(inst.base_url, "POST", "/api/mcp", accept, init_req)
            init_resp = raw_http(inst.base_url, "POST", "/api/mcp", auth, init_req)
            results["initialize_ok"] = init_resp
            sid = (init_resp.get("headers") or {}).get("mcp-session-id", "")
            # normalize session id in stored vector
            sess = {**auth, "Mcp-Session-Id": sid} if sid else auth
            results["notification_initialized"] = raw_http(inst.base_url, "POST", "/api/mcp", sess, {"jsonrpc": "2.0", "method": "notifications/initialized"})
            results["ping"] = raw_http(inst.base_url, "POST", "/api/mcp", sess, {"jsonrpc": "2.0", "id": 2, "method": "ping"})
            tools_list = raw_http(inst.base_url, "POST", "/api/mcp", sess, {"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}})
            # Compact tools/list summary to avoid duplicating 20KB schema vector
            if tools_list.get("body_json"):
                tools = tools_list["body_json"].get("result", {}).get("tools", [])
                tools_list["tools_count"] = len(tools)
                tools_list["tool_names"] = [t.get("name") for t in tools]
                tools_list.pop("body_json", None)
            results["tools_list"] = tools_list
            results["call_empty_keyword_error"] = raw_http(
                inst.base_url, "POST", "/api/mcp", sess,
                {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "sehuatang_search", "arguments": {"keyword": "  "}}},
            )
            results["post_unknown_session"] = raw_http(
                inst.base_url, "POST", "/api/mcp", {**auth, "Mcp-Session-Id": "nonexistent-session-id"}, init_req
            )
            results["get_sse_without_accept"] = raw_http(inst.base_url, "GET", "/api/mcp", {**auth, "Accept": "application/json"})
            results["delete_session"] = raw_http(inst.base_url, "DELETE", "/api/mcp", sess)
            results["post_after_delete"] = raw_http(inst.base_url, "POST", "/api/mcp", sess, {"jsonrpc": "2.0", "id": 5, "method": "ping"})
            results["guide_no_auth"] = raw_http(inst.base_url, "GET", "/api/mcp/guide", {"Accept": "application/json"})
            guide_auth = raw_http(inst.base_url, "GET", "/api/mcp/guide", {"Authorization": "Bearer test-admin-token"})
            if guide_auth.get("body_json") is not None:
                bj = guide_auth["body_json"]
                guide_auth["body_json_type"] = type(bj).__name__
                guide_auth["body_json_keys"] = list(bj.keys())[:20] if isinstance(bj, dict) else None
                guide_auth.pop("body_json", None)
            results["guide_auth_summary"] = guide_auth
            out = Path("/Volumes/vol1T/project/RexHub/server/rust/contract/mcp_wire_vectors.json")
            out.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")
            print(json.dumps(results, ensure_ascii=False, indent=2)[:7000])
        finally:
            inst.stop()
    finally:
        mock.close()


if __name__ == "__main__":
    main()
