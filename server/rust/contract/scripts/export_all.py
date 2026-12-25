#!/usr/bin/env python3
"""Export RexHub Python contracts and golden vectors into server/rust/contract/.

Usage (from any cwd):
    server/api/.venv/bin/python server/rust/contract/scripts/export_all.py [--force-bench]

The parent process spawns an isolated child interpreter with SNS_META_DB,
REXHUB_DATA_DIR and SNS_CONFIG pointed at a fresh temporary directory.  The child
never runs FastAPI lifespan (no Flare monitor / server startup) and blocks outbound
TCP sockets, so exports are deterministic and offline-only.
"""

from __future__ import annotations

import argparse
import ast
import asyncio
import functools
import hashlib
import inspect
import json
import os
import platform
import re
import socket
import struct
import subprocess
import sys
import tempfile
import textwrap
import time
from pathlib import Path
from typing import Any
from unittest.mock import patch

SCRIPT_PATH = Path(__file__).resolve()
CONTRACT_DIR = SCRIPT_PATH.parents[1]
REPO_ROOT = CONTRACT_DIR.parents[2]
API_DIR = REPO_ROOT / "server" / "api"
VENV_PYTHON = API_DIR / ".venv" / "bin" / "python"

HTTP_METHODS = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}
AUTH_FUNCS = {"require_session", "require_user", "require_admin", "_require_admin"}
ADMIN_FUNCS = {"require_admin", "_require_admin"}

# Fixed forum regionByKey config used in-memory (no SQLite / real meta.db reads).
BOARD_REGION_BY_KEY = {
    "1001": "japan",
    "1002": "china",
    "1003": "western",
    "1004": "mixed",
    "1005": "other",
    "1001:7": "china",  # leaf override beats root 1001: -> japan
}

FIXED_STREAM_KEY = bytes.fromhex("00112233445566778899aabbccddeeff0f1e2d3c4b5a69788796a5b4c3d2e1f0")
STREAM_SIGN_TIME = 1700000000


def write_json(path: Path, data: Any) -> None:
    text = json.dumps(data, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
    path.write_text(text, encoding="utf-8")


def call_name(node: ast.AST) -> str:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return ""


def dedupe(items: list[Any]) -> list[Any]:
    out = []
    seen = set()
    for item in items:
        key = json.dumps(item, ensure_ascii=False, sort_keys=True)
        if key not in seen:
            seen.add(key)
            out.append(item)
    return out


# ---------------------------------------------------------------------------
# 1. OpenAPI + routes_manifest
# ---------------------------------------------------------------------------


def export_openapi(app: Any) -> dict[str, Any]:
    spec = app.openapi()
    write_json(CONTRACT_DIR / "openapi.json", spec)

    schemas = (spec.get("components") or {}).get("schemas") or {}

    def brief_schema(sch: dict[str, Any] | None) -> str:
        if sch is None:
            return "no 200 response"
        if "$ref" in sch:
            name = sch["$ref"].rsplit("/", 1)[-1]
            model_props = (schemas.get(name) or {}).get("properties") or {}
            return f"model:{name} (props: {', '.join(model_props.keys()) or '-'})"
        t = sch.get("type")
        if t == "array":
            return f"array[{brief_schema(sch.get('items'))}]"
        if t == "object":
            props = sch.get("properties") or {}
            if props:
                return f"object (props: {', '.join(props.keys())})"
            if sch.get("additionalProperties") in (True, None):
                return "object (additionalProperties: true)"
            return f"object (additionalProperties: {json.dumps(sch.get('additionalProperties'))})"
        if not t and not sch:
            return "untyped JSON schema {}"
        if "anyOf" in sch:
            return "anyOf[" + ", ".join(brief_schema(x) for x in sch["anyOf"]) + "]"
        return f"{t or 'schema'} ({sch.get('title', '')})".strip()

    manifest_routes = []
    for path in sorted(spec.get("paths", {})):
        if path.startswith(("/docs", "/redoc", "/openapi.json")):
            continue
        item = spec["paths"][path]
        for method_lower in sorted(item, key=lambda m: (m not in HTTP_METHODS, m)):
            if method_lower not in HTTP_METHODS:
                continue
            op = item[method_lower]
            content = ((op.get("requestBody") or {}).get("content") or {})
            ct_list = sorted(content.keys())
            responses = op.get("responses") or {}
            r200 = responses.get("200")
            r200_content = (r200 or {}).get("content") or {}
            json_cts = sorted(c for c in r200_content if c == "application/json" or c.endswith("+json"))
            if not r200 or not json_cts:
                kind = "non_json"
                model_schema = brief_schema(None)
                raw_schema = None
            else:
                raw_schema = r200_content[json_cts[0]].get("schema") or {}
                ref = raw_schema.get("$ref", "")
                if ref.endswith("/Envelope"):
                    kind = "envelope"
                elif ref:
                    kind = "model:" + ref.rsplit("/", 1)[-1]
                else:
                    kind = "bare_object"
                model_schema = brief_schema(raw_schema)

            params = []
            for p in op.get("parameters") or []:
                params.append(
                    {
                        "name": p.get("name"),
                        "in": p.get("in"),
                        "required": bool(p.get("required", False)),
                        "schema": p.get("schema") or {},
                    }
                )
            params.sort(key=lambda p: (p["in"] or "", p["name"] or ""))
            rb = op.get("requestBody") or {}
            manifest_routes.append(
                {
                    "method": method_lower.upper(),
                    "path": path,
                    "operation_id": op.get("operationId"),
                    "tags": op.get("tags") or [],
                    "parameters": params,
                    "has_request_body": bool(rb),
                    "request_body_required": bool(rb.get("required", False)) if rb else False,
                    "request_body_content_types": ct_list,
                    "request_body_content_type": ct_list[0] if ct_list else None,
                    "response_200_kind": kind,
                    "response_200_content_types": sorted(r200_content.keys()),
                    "response_model_schema": model_schema,
                    "response_200_schema": raw_schema,
                }
            )

    manifest_routes.sort(key=lambda r: (r["path"], r["method"]))
    api_ops = [r for r in manifest_routes if r["path"].startswith("/api")]
    non_api = [r for r in manifest_routes if not r["path"].startswith("/api")]
    assert len(api_ops) == 177, f"expected 177 /api operations, got {len(api_ops)}"
    assert len(manifest_routes) == 178, f"expected 178 total operations, got {len(manifest_routes)}"
    assert non_api == [r for r in non_api if r["path"] == "/health"], "non-api operation other than /health"

    manifest = {
        "meta": {
            "source": "app.main:app.openapi() (FastAPI lazy _IncludedRouter expanded by OpenAPI)",
            "total_operations": len(manifest_routes),
            "api_operations": len(api_ops),
            "non_api_operations": len(non_api),
            "docs_paths_ignored": sorted(p for p in spec.get("paths", {}) if p.startswith(("/docs", "/redoc"))),
            "notes": [
                "response_200_kind 仅按 OpenAPI 200 content 分类：Envelope $ref=envelope，其它 $ref=model:<name>，其余 application/json（含 {} 与 type:object）=bare_object，无 JSON content=non_json。",
                "部分运行时返回流/文件的端点在 OpenAPI 中标注为 application/json（因此 response_200_kind=non_json 数量为 0，不代表没有流式响应），Rust 实现须结合源码核对（如图片/视频代理实际为二进制流）。",
                "app.mount('/api', mcp_http_app) 挂载的 /api/mcp Streamable HTTP（GET/POST/DELETE）不在 OpenAPI paths 内，不计入 177 个 /api 操作。",
            ],
        },
        "routes": manifest_routes,
    }
    write_json(CONTRACT_DIR / "routes_manifest.json", manifest)
    return manifest


# ---------------------------------------------------------------------------
# 2. MCP tools + guide snapshot
# ---------------------------------------------------------------------------


def export_mcp() -> tuple[int, int]:
    from app.mcp_api.guide_routes import mcp_guide
    from app.mcp_api.server import mcp

    src = (API_DIR / "app" / "mcp_api" / "server.py").read_text(encoding="utf-8")
    tree = ast.parse(src)
    decorator_count = 0
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for dec in node.decorator_list:
                if isinstance(dec, ast.Call) and isinstance(dec.func, ast.Attribute) and dec.func.attr == "tool":
                    decorator_count += 1

    async def _collect():
        tools = await mcp.list_tools()
        guide = await mcp_guide(_user={"id": 1, "username": "contract-export", "is_admin": True})
        return tools, guide

    tools, guide = asyncio.run(_collect())
    serialized = [t.model_dump(by_alias=True, exclude_none=True, mode="json") for t in tools]
    serialized.sort(key=lambda t: t["name"])
    assert len(serialized) == 23, f"expected 23 MCP tools, got {len(serialized)}"
    assert decorator_count == 23, f"expected 23 @mcp.tool decorators, got {decorator_count}"
    write_json(CONTRACT_DIR / "mcp_tools.json", serialized)
    guide_data = guide.model_dump(mode="json") if hasattr(guide, "model_dump") else guide
    write_json(CONTRACT_DIR / "mcp_guide_response.json", guide_data)
    return len(serialized), len(guide_data["data"]["tools"])


# ---------------------------------------------------------------------------
# 3. pan_targets vectors
# ---------------------------------------------------------------------------


def export_pan_targets() -> tuple[int, int, int]:
    from app.rexhub.pan_targets import _p115_maker_targets, _p115_targets, _resolve_p115_folder

    full_targets = {
        "search": {"folder_cid": "101", "folder_name": "搜索目录"},
        "paste": {"folder_cid": "102", "folder_name": "粘贴目录"},
        "boards": {"folder_cid": "103", "folder_name": "板块目录"},
        "movie": {"folder_cid": "104", "folder_name": "电影目录"},
        "tv": {"folder_cid": "105", "folder_name": "剧集目录"},
        "maker": {"folder_cid": "106", "folder_name": "片商目录"},
        "media": {"folder_cid": "107", "folder_name": "影视目录"},
    }
    six_kinds = ["japan_censored", "japan_uncensored", "japan_amateur", "fc2", "china", "western"]
    full_maker_targets = {
        k: {"folder_cid": f"20{i}", "folder_name": f"厂牌-{k}"} for i, k in enumerate(six_kinds)
    }

    raw_configs: list[Any] = [
        None,
        {},
        {"folder_cid": "0", "folder_name": ""},
        {"folder_cid": "900", "folder_name": "默认根目录"},
        {"folderCid": "901", "folderName": "驼峰默认目录"},
        {"folder_cid": "  902  ", "folder_name": "  带空格默认  "},
        {"folder_cid": "900", "folder_name": "默认目录", "targets": full_targets},
        {"folder_cid": "900", "folder_name": "默认目录", "targets": {"search": {"folder_cid": "101", "folder_name": "搜索"}}},
        {
            "folder_cid": "900",
            "folder_name": "默认目录",
            "targets": {
                "search": {"folder_cid": "101", "folder_name": "搜索"},
                "media": {"folder_cid": "107", "folder_name": "影视"},
                "maker": {"folder_cid": "106", "folder_name": "片商"},
            },
        },
        {
            "folder_cid": "0",
            "targets": {"movie": {"folder_cid": "104", "folder_name": "电影"}},
        },
        {
            "folder_cid": "0",
            "targets": {
                "tv": {"folder_cid": "105", "folder_name": "剧集"},
                "movie": {"folderCid": "104", "folderName": "驼峰电影"},
            },
        },
        {
            "folder_cid": "900",
            "folder_name": "默认目录",
            "targets": {
                "search": {"folder_cid": "", "folder_name": ""},
                "paste": {"folderCid": "", "folderName": "仅名称粘贴"},
                "media": {"folder_cid": "0", "folder_name": "影视零号"},
            },
        },
        {
            "folder_cid": "900",
            "folder_name": "默认目录",
            "targets": {
                "search": {"folder_cid": "101", "folder_name": "搜索"},
                "makers": {"folder_cid": "106", "folder_name": "旧 makers 目录"},
            },
        },
        {
            "folder_cid": "900",
            "targets": {
                "japan_censored": {"folder_cid": "111", "folder_name": "旧有码键"},
                "fc2": {"folder_cid": "112", "folder_name": "旧 FC2 键"},
            },
        },
        {"folder_cid": "900", "targets": full_targets, "maker_targets": full_maker_targets},
        {
            "folder_cid": "900",
            "folder_name": "默认目录",
            "targets": {"maker": {"folder_cid": "106", "folder_name": "片商目录"}, "media": {"folder_cid": "107", "folder_name": "影视"}},
            "maker_targets": {
                "japan_censored": {"folder_cid": "201", "folder_name": "有码"},
                "fc2": {"folderCid": "202", "folderName": "FC2 驼峰"},
            },
        },
        {
            "folder_cid": "900",
            "makerTargets": {
                "china": {"folder_cid": "203", "folder_name": "国产"},
                "western": {"folder_cid": "", "folder_name": "欧美仅名"},
                "japan_amateur": {"folder_cid": "0", "folder_name": ""},
            },
        },
        {
            "folder_cid": "900",
            "maker_targets": {
                k: {"folder_cid": f"30{i}", "folder_name": f"分区{i}"} for i, k in enumerate(six_kinds)
            },
        },
    ]

    sources = [
        None, "", "search", "paste", "boards", "movie", "tv", "maker", "media",
        "warehouse", "makers", "japan_censored", "japan_uncensored", "japan_amateur",
        "fc2", "china", "western", "unknown_source", " Movie ", "FC2",
    ]
    regions = [None, "japan_censored", "japan_uncensored", "fc2", "china", "western", "有码"]
    maker_kinds = [None, "japan_censored", "japan_uncensored", "japan_amateur", "fc2", "china", "western", "有码", "unknown_kind"]

    vectors: list[dict[str, Any]] = []

    def add(raw: Any, source: str | None, folder_cid: str | int | None = None,
            region: str | None = None, maker_kind: str | None = None) -> None:
        inp = {
            "raw": raw,
            "source": source,
            "folder_cid": folder_cid,
            "region": region,
            "maker_kind": maker_kind,
        }
        res = _resolve_p115_folder(
            raw, source=source, folder_cid=folder_cid, region=region, maker_kind=maker_kind
        )
        vectors.append({"input": inp, "expected": [res[0], res[1]]})

    # Core matrix over all raw configs x canonical sources and legacy aliases.
    for r_idx, raw in enumerate(raw_configs):
        for s in sources:
            add(raw, s)
        # Explicit folder_cid cases on this config
        for fc in ("0", "", "   ", "101", "104", "99999", " 104 ", 777):
            add(raw, "search", fc)
            add(raw, "maker", fc)
        if r_idx % 2 == 0:
            for reg in regions:
                add(raw, None, None, region=reg)
                add(raw, "unknown_source", None, region=reg)
                add(raw, "maker", None, region=reg)
            for mk in maker_kinds:
                add(raw, "maker", None, None, mk)
                add(raw, "makers", None, "fc2", mk)
                add(raw, "fc2", None, None, mk)

    vectors = dedupe(vectors)
    assert len(vectors) >= 120, f"pan_targets vectors too few: {len(vectors)}"

    target_inputs = list(raw_configs) + [
        {"targets": {"search": {"folderCid": 123, "folderName": 456}}},
        {"targets": "not-a-dict"},
        {"targets": {"paste": {"folder_name": "only name"}}},
        {"targets": {"japan_uncensored": {"folder_cid": "88", "folder_name": "旧无码"}, "makers": {"folder_cid": "99", "folder_name": "makers优先"}}},
        {"folderCid": "8080", "folderName": "camel root"},
    ]
    p115_targets_vectors = []
    for raw in dedupe(target_inputs):
        p115_targets_vectors.append({"input": raw, "expected": _p115_targets(raw)})

    maker_target_inputs = list(raw_configs) + [
        {"maker_targets": {}},
        {"maker_targets": {"fc2": {"folder_name": "FC2名"}, "china": {"folder_cid": 123}}},
        {"makerTargets": {"western": {"folderCid": "w1", "folderName": "欧美"}}},
        {"maker_targets": "bad"},
    ]
    p115_maker_targets_vectors = []
    for raw in dedupe(maker_target_inputs):
        p115_maker_targets_vectors.append({"input": raw, "expected": _p115_maker_targets(raw)})

    out = {
        "meta": {
            "function": "app.rexhub.pan_targets._resolve_p115_folder",
            "expected_format": "[folderCid, folderName]",
            "notes": [
                "explicit folder_cid 非空白时优先：若 cid 命中任一 targets 项且其 folderName 非空则返回该名称，否则名称返回空串。",
                "maker_kind 仅按 _p115_maker_targets 的六区英文 id 精确查表（小写前的 maker_kind 只 strip 不 lower）；kind 为空时才回退 region.lower()。",
                "_p115_targets 与 _p115_maker_targets 的直接向量分别位于 p115_targets_vectors / p115_maker_targets_vectors，input 即 raw 参数。",
            ],
        },
        "vectors": vectors,
        "p115_targets_vectors": p115_targets_vectors,
        "p115_maker_targets_vectors": p115_maker_targets_vectors,
    }
    write_json(CONTRACT_DIR / "pan_targets_vectors.json", out)
    return len(vectors), len(p115_targets_vectors), len(p115_maker_targets_vectors)


# ---------------------------------------------------------------------------
# 4. classify vectors + bench corpus + baseline
# ---------------------------------------------------------------------------

BOARD_REGION_OVERRIDES_FOR_META = {k: v for k, v in BOARD_REGION_BY_KEY.items()}


def export_classify(bench_iterations: int, clean_iterations: int) -> dict[str, Any]:
    from app.p115.classify import _maker_index, classify_maker_kind
    from app.search.forum_title.clean import clean_forum_zh_title

    idx = _maker_index()
    prefix_regions = idx["prefix_regions"]
    std_only = sorted(
        p for p, regs in prefix_regions.items()
        if len(regs) == 1 and len(p) >= 3 and " " not in p and re.fullmatch(r"[A-Z0-9]+", p)
    )
    # Deterministic sample of real prefixes from the index.
    step = max(1, len(std_only) // 45)
    sampled_prefixes = std_only[::step][:45]
    ascii_makers = sorted(n for n in idx["ascii_map"] if len(n) >= 4 and " " not in n and re.fullmatch(r"[a-z]+", n))
    m_step = max(1, len(ascii_makers) // 25)
    sampled_makers = ascii_makers[::m_step][:25]

    raw_vectors: list[dict[str, Any]] = []

    def add(text: str = "", urls: list[str] | None = None, kind_hint: str | None = None,
            region_hint: str | None = None, board_fid: str | None = None) -> None:
        inp = {"text": text, "urls": urls, "kind_hint": kind_hint, "region_hint": region_hint, "board_fid": board_fid}
        expected = classify_maker_kind(
            text, urls=urls, kind_hint=kind_hint, region_hint=region_hint, board_fid=board_fid
        )
        raw_vectors.append({"input": inp, "expected": expected})

    # A. Hints priority and Chinese/English hints.
    hints = ["有码", "无码", "素人", "FC2", "国产", "欧美", "japan_censored", "japan_uncensored",
             "japan_amateur", "fc2", "china", "western", "日本有码", "日本无码", "日本素人", "未知提示", ""]
    for h in hints:
        add("SSIS-001 普通标题", kind_hint=h)
        add("麻豆传媒 普通标题", kind_hint=h)
        add("", kind_hint=h)
        add("Brazzers 欧美片", kind_hint=None, region_hint=h)
        add("SSIS-001", kind_hint=h, region_hint="china", board_fid="1003")
    add("SSIS-001", kind_hint="未知提示", region_hint="国产")
    add("SSIS-001", kind_hint="  无码  ", region_hint="china")
    add("SSIS-001", kind_hint=None, region_hint=None, board_fid="1002")

    # B. Standard prefixes formatting / boundaries.
    for p in sampled_prefixes:
        num = "123"
        add(f"{p}-{num} 高清中文字幕")
        add(f"{p.lower()}-{num}")
        add(f"{p}_{num} 福利")
        add(f"{p} {num} 字幕版")
        add(f"{p}.{num} 1080p")
        add(f"【磁力】{p}{num} 无码")
        add(f"X{p}-{num} 前缀粘连测试")
        add(f"{p}-ABC 非数字后缀")

    # C. Western prefixes and maker names, short ascii maker exclusions.
    for m in sampled_makers:
        add(f"{m} exclusive scene")
        add(f"{m.upper()} - HD")
        add(f"pre{m}post no boundary")
        add(f"{m}123 embedded digits")
    for short in ("Red", "AV", "ARC", "VIP", "DOC", "SID", "TMA", "LEO"):
        add(f"{short} 生活记录与街景日常")
    add("Brazzers 欧美合集")
    add("BrazzersHD 连写测试")
    add("Vixen and Tushy")
    add("Reality Kings 热门")
    add("LegalPorno 作品")
    add("Brazzers SSIS-001 跨地区厂牌与前缀冲突")
    add("麻豆传媒 SSIS-001 国产厂牌名优先地区")
    add("一本道 HEYZO-3291 无码")
    add("加勒比 081023-001")
    add("人妻斩 C0930 ki231024")

    # D. FC2 and Japan internal type priorities.
    for t in ("FC2-PPV-1234567", "FC2PPV1234567", "fc2_ppv-99999", "FC2 PPV 888888", "FC2-1234567",
              "FC2 素人拍摄", "裸 FC2", "AFC2B 粘连不算", "FC2FC2 连写边界"):
        add(t)
    uncen_prefixes = sorted(
        p for p, regs in prefix_regions.items()
        if regs == {"japan_uncensored"} and re.fullmatch(r"[A-Z0-9]+", p) and len(p) >= 3
    )
    for p in uncen_prefixes[:20]:
        add(f"{p}-1234 无码高清")
        add(f"{p.lower()}-1234 字幕版")
    add("FC2-PPV-123456 IPX-123 同时含 FC2 与有码")
    add("HEYZO-3291 SSIS-001 无码优先于有码")
    add("SIRO-4412 SSIS-001 素人优先于有码")
    add("NNPJ-12345 SSIS-001 ナンパ番号跨素人与有码")
    add("HEYZO-3291 SIRO-4412 素人优先于无码")
    add("素人企划 SIRO-123")
    add("ナンパJAPAN NNPJ-200")
    add("舞ワイフ MYWIFE-123")
    add("赤面女子 SKMJ-001")

    # E. Cross-region shared prefixes and board_fid disambiguation.
    multi_prefixes = sorted(p for p, regs in prefix_regions.items() if len(regs) > 1 and re.fullmatch(r"[A-Z0-9]+", p))
    board_ids = [None, "", "1001", "1002", "1003", "1004", "1005", "9999", "1002:42", "1001:7", " 1001 "]
    for p in multi_prefixes[:16]:
        for b in board_ids:
            add(f"{p}-001 共享前缀消歧测试", board_fid=b)
    for t in ("麻豆传媒 果冻传媒 同地区两厂牌", "Brazzers Blacked 欧美两厂牌", "SSIS-001 IPX-123 同有码两番号"):
        add(t)
        add(t, board_fid="1003")

    # F. Board-only fallback when text has no signals.
    for b in board_ids:
        add("日常随拍记录无番号无厂牌", board_fid=b)
        add("", board_fid=b)

    # G. Magnet dn / ed2k filename extraction, percent encoding and double unquote.
    url_cases = [
        ("", ["magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&dn=IPX-123%20高清"]),
        ("", ["magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb&dn=FC2-PPV-1234567"]),
        ("", ["magnet:?xt=urn:btih:cccccccccccccccccccccccccccccccccccccccc&dn=%E9%BA%BB%E8%B1%86%E4%BC%A0%E5%AA%92%20SSIS-001"]),
        ("", ["magnet:?xt=urn:btih:dddddddddddddddddddddddddddddddddddddddd&dn=SSIS-001+test+name"]),
        ("", ["magnet:?xt=urn:btih:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee&dn=Brazzers%20Scene&dn=IPX-999"]),
        ("", ["magnet:?xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff&dn=FC2%252DPPV-1234567"]),
        ("", ["ed2k://|file|HEYZO-3291.mp4|123456789|ABCDEF1234567890ABCDEF1234567890|/"]),
        ("", ["ed2k://|file|%E4%B8%80%E6%9C%AC%E9%81%93-0123.mp4|12345|hash|/"]),
        ("", ["https://example.com/files/SSIS-001.mp4"]),
        ("无标题", ["https://example.com/Brazzers.mp4", "magnet:?xt=urn:btih:1111111111111111111111111111111111111111&dn=%D6%D0%CE%C4%FF"]),
        ("", []),
    ]
    for text, urls in url_cases:
        add(text, urls=urls)

    # H. Generic non-hits / edge strings.
    for t in ("", "   ", "高清中文字幕无码流出", "国产精品自拍日常", "欧美大片推荐", "日本素人街拍", "www.example.com", "abc-def-123"):
        add(t)

    vectors = dedupe(raw_vectors)
    assert len(vectors) >= 150, f"classify vectors too few: {len(vectors)}"
    dist: dict[str, int] = {}
    for v in vectors:
        key = "null" if v["expected"] is None else str(v["expected"])
        dist[key] = dist.get(key, 0) + 1

    # Bench corpus: exactly 500 diverse deterministic titles (strings).
    zh_parts = [
        "高清中文字幕", "无码破解流出", "美少女日常", "剧情片精选", "深夜剧场", "蓝光原盘",
        "听译修正版", "4K画质增强", "职人访谈", "街头搭讪", "校园青春", "剧情演绎",
    ]
    tag_parts = ["【中文字幕】", "[HD]", "【4K】", "", "[1080P]", "【自购】"]
    corpus: list[str] = []
    seen_corpus = set()
    i = 0
    while len(corpus) < 500:
        p = sampled_prefixes[i % len(sampled_prefixes)]
        m = sampled_makers[i % len(sampled_makers)]
        zh = zh_parts[(i // 7) % len(zh_parts)]
        tag = tag_parts[(i // 13) % len(tag_parts)]
        if i % 4 == 0:
            cand = f"{tag}{p}-{100 + (i * 37) % 900} {zh}"
        elif i % 4 == 1:
            cand = f"{m} {zh} {i % 29}"
        elif i % 4 == 2:
            cand = f"{tag}{p}_{100 + i} {m} {zh}"
        else:
            cand = f"FC2-PPV-{3100000 + i} {zh}" if i % 8 == 3 else f"{p.lower()}-{100 + i} {zh} 字幕版"
        i += 1
        if cand not in seen_corpus:
            seen_corpus.add(cand)
            corpus.append(cand)
    assert len(corpus) == 500 and len(set(corpus)) == 500
    write_json(CONTRACT_DIR / "classify_bench_corpus.json", corpus)

    clean_raws = [
        (f"【中文字幕】SSIS-{i:03d} 高清无码破解版 女大学生放学后 1.5GB", "SSIS-001")
        for i in range(1, 41)
    ] + [
        ("【BT种子】IPX-123 黄昏车站的爱情故事 1080P 2.3G", "IPX-123"),
        ("[HD/926MB] 麻豆传媒 MD-001 上海滩往事", "MD-001"),
        ("合集打包 50部 大合集", ""),
        ("简单生活记录 上海滩", ""),
    ]

    fp_payload = {
        "corpus_sha256": hashlib.sha256(json.dumps(corpus, ensure_ascii=False).encode("utf-8")).hexdigest(),
        "clean_sha256": hashlib.sha256(json.dumps(clean_raws, ensure_ascii=False).encode("utf-8")).hexdigest(),
        "python": platform.python_version(),
        "classify_iterations": bench_iterations,
        "clean_iterations": clean_iterations,
        "board_region_by_key": BOARD_REGION_BY_KEY,
    }
    fingerprint = hashlib.sha256(json.dumps(fp_payload, sort_keys=True).encode("utf-8")).hexdigest()

    bench_path = CONTRACT_DIR / "python_bench_baseline.json"
    existing_bench = json.loads(bench_path.read_text(encoding="utf-8")) if bench_path.is_file() else None
    if existing_bench and existing_bench.get("fingerprint") == fingerprint and not os.environ.get("REXHUB_FORCE_BENCH"):
        bench = existing_bench
    else:
        # Warmup JIT-free caches and regex compilation before measuring.
        for k in range(600):
            classify_maker_kind(corpus[k % len(corpus)])
        t0 = time.perf_counter()
        for k in range(bench_iterations):
            classify_maker_kind(corpus[k % len(corpus)])
        classify_elapsed = time.perf_counter() - t0

        for k in range(1000):
            raw, code = clean_raws[k % len(clean_raws)]
            clean_forum_zh_title(raw, code)
        t0 = time.perf_counter()
        for k in range(clean_iterations):
            raw, code = clean_raws[k % len(clean_raws)]
            clean_forum_zh_title(raw, code)
        clean_elapsed = time.perf_counter() - t0

        bench = {
            "fingerprint": fingerprint,
            "python": platform.python_version(),
            "notes": [
                "计时数值本身随机器负载波动：export_all.py 在 fingerprint 未变化时保留已有基线文件，确保重跑幂等；传 --force-bench 可强制重测。",
                "classify 基线调用 classify_maker_kind(corpus[i % 500])（仅 text 位置参数，其它参数默认）；clean 基线调用 clean_forum_zh_title(raw, code)。",
            ],
            "classify_maker_kind": {
                "mode": "classify_maker_kind(text)",
                "iterations": bench_iterations,
                "warmup_calls": 600,
                "elapsed_ms": round(classify_elapsed * 1000, 3),
                "ns_per_call": round(classify_elapsed * 1e9 / bench_iterations, 1),
                "calls_per_second": round(bench_iterations / classify_elapsed, 1),
            },
            "clean_forum_zh_title": {
                "mode": "clean_forum_zh_title(raw, code)",
                "iterations": clean_iterations,
                "warmup_calls": 1000,
                "elapsed_ms": round(clean_elapsed * 1000, 3),
                "ns_per_call": round(clean_elapsed * 1e9 / clean_iterations, 1),
                "calls_per_second": round(clean_iterations / clean_elapsed, 1),
            },
        }
        write_json(bench_path, bench)

    out = {
        "meta": {
            "function": "app.p115.classify.classify_maker_kind",
            "expected_none_meaning": "Python None 序列化为 JSON null（无法判断）",
            "notes": [
                "优先级：kind_hint -> region_hint -> 厂牌名地区(唯一时) > 合并候选地区 -> 日本内部 fc2 > japan_amateur > japan_uncensored > japan_censored。",
                "英文字母厂牌名需长度 >=4 且整词边界匹配；标准番号前缀要求后接 [-_\\s.]?数字；FC2 独立正则匹配。",
                "magnet 的 dn 参数先经 parse_qs 解码（含 + 转空格），代码又调用一次 unquote，存在二次解码行为；非 magnet/ed2k 的 URL 文件名被忽略。",
                "board_fid 通过 forum_region_tags.resolve_forum_region 解析，本次导出在内存中注入固定 regionByKey 配置（见 board_region_overrides），未读取真实 meta.db。",
            ],
            "expected_distribution": dist,
        },
        "board_region_overrides": BOARD_REGION_BY_KEY,
        "vectors": vectors,
    }
    write_json(CONTRACT_DIR / "classify_vectors.json", out)
    return {
        "classify_vectors": len(vectors),
        "classify_distribution": dist,
        "classify_bench": bench["classify_maker_kind"],
        "clean_bench": bench["clean_forum_zh_title"],
    }


# ---------------------------------------------------------------------------
# 5. clean_forum_zh_title vectors
# ---------------------------------------------------------------------------


def export_forum_title() -> int:
    from app.search.forum_title.clean import clean_forum_zh_title

    code_samples = [
        ("SSIS-001", "SSIS-001"),
        ("IPX-123", "IPX-123"),
        ("HEYZO-3291", "HEYZO-3291"),
        ("FC2-PPV-1234567", "FC2-PPV-1234567"),
        ("MIDV_456", "MIDV-456"),
        ("H0930-ki123456", "H0930-ki123456"),
        ("MD-012", "MD-012"),
        ("SONE-777", "SONE-777"),
    ]
    templates = [
        "{code} 清纯少女的爱情故事",
        "【中文字幕】{code} 高清无码破解版 1080P 2.35GB",
        "[BT种子]{code} 新婚夫妇的旅行日记 [MP4/1080P]",
        "【4K】{code} 【AI画质修复】 雨后街头的邂逅 4.2G",
        "{code} - 1080P - 1.5G",
        "{code}.mp4",
        "{code}",
        "{code} 汇总",
        "【合集】{code} 共10部 大合集打包",
        "黑客最新发布 50部 {code} 打包",
        "下载地址 {code} 作品合集更新至12月",
        "20240115★{code} 完整版中文字幕★",
        "2024-03-05 {code} 午夜食堂的秘密【1V/2.5GB】",
        "[HD/926MB] 【HD版/3.15GB】【磁 力】{code} 温柔的邻居太太",
        "亚洲无码 {code} 极品少妇的诱惑 3.8G/1V/25分钟",
        "【破解/调色/ED2K/Lada0.90】【CPU自转码H265/115ED2K链接】{code} 春日祭典 4.39 GB/1V/26分钟（无右括号",
        "SA國際傳媒) (20230104){code} 期末复习的夜晚",
        ") (20230104){code} 不完美的婚姻",
        "（果冻传媒）({code}) 上海滩往事",
        "果冻传媒 {code} 魔都夜色",
        "麻豆传媒 {code} 朋友的妻子【麻豆传媒】",
        "{code} 上海滩",
        "{code} 绿帽",
        "1{code} 初恋那件小事",
        "❤ -1 {code} 极品嫂子",
        "{code} 宫本-东京爱情故事 — 特别篇",
        "{code} 無修正 ブルーレイ 1080P 字幕版",
        "{code} 无码流出中文字幕听译修正版",
        "{code} 中文字幕 三上悠亚",
        "{code} 女大学生放学后 三上悠亞",
        "{code} 青涩回忆 明日花绮罗 1.8GB",
        "【自购】【115网盘】{code}【HD/3.2G】温泉旅馆的周末",
        "［BT磁力］{code} 桃子味的夏天 -4K60fps-",
        "增强ED2K】{code} 雨夜未班车",
        "【无码新片】{code}（无码新片）",
        "【】{code}（ ）午后阳光",
        "MP4/{code} 【MP4/中文字幕】春日野炊",
        "1080P - {code} 青涩时代",
        "{code} 1920x1080 (1080P) 日本女子的一天",
        "★★ {code} 夏日烟火大会 ★★",
        "{code} 年糕妈妈",
        "无码 {code} 绿野仙踪 0.8G",
        "{code} 麻豆传媒",
        "{code} 一本道",
        "麻豆传媒",
        "三上悠亚 26歳",
        "短",
        "",
    ]
    actors_variants: list[Any] = [None, ("三上悠亚",), ["三上悠亞", "三上悠亚"], ["明日花绮罗", "明日花キララ"]]
    raw_cases: list[tuple[str, str, Any, bool]] = []
    for code_in_raw, code_arg in code_samples:
        for t in templates:
            for aw in (False, True):
                act = actors_variants[len(raw_cases) % len(actors_variants)]
                raw_cases.append((t.format(code=code_in_raw), code_arg, act, aw))

    vectors = []
    for raw, code, actors, allow_weak in raw_cases:
        actors_in = list(actors) if actors is not None else None
        kwargs = {"allow_weak": allow_weak}
        if actors_in is not None:
            kwargs["actors"] = actors_in
        expected = clean_forum_zh_title(raw, code, **kwargs)
        vectors.append(
            {
                "input": {
                    "raw": raw,
                    "code": code,
                    "actors": actors_in,
                    "allow_weak": allow_weak,
                },
                "expected": expected,
            }
        )
    vectors = dedupe(vectors)
    assert len(vectors) >= 120, f"forum_title vectors too few: {len(vectors)}"
    non_empty = sum(1 for v in vectors if v["expected"])
    write_json(
        CONTRACT_DIR / "forum_title_vectors.json",
        {
            "meta": {
                "function": "app.search.forum_title.clean.clean_forum_zh_title",
                "notes": [
                    "input.actors 为 null 时不传 actors 参数（等价默认 None，不剥末尾女优）；非 null 时为 list，调用时传 actors=list(...)。",
                    "弱模式 allow_weak=True 可保留合集/短题片段，但假壳与元信息残渣仍可能返回空串。",
                ],
                "non_empty_expected_count": non_empty,
            },
            "vectors": vectors,
        },
    )
    return len(vectors)


# ---------------------------------------------------------------------------
# 6. shortdrama / drama_hub HMAC token + m3u8 rewrite vectors
# ---------------------------------------------------------------------------


def export_shortdrama() -> tuple[int, int]:
    from app.rexhub.routers import drama_hub, shortdrama

    token_vectors = []

    def record_sign_case(label: str, user_id: Any, sign_time: float, verify_time: float,
                         mutate=None, expected_uid_forced: Any = "UNSET") -> None:
        with patch.object(shortdrama, "_stream_key", FIXED_STREAM_KEY), patch("time.time", return_value=sign_time):
            token = shortdrama.sign_stream_token(user_id)
        verify_input = mutate(token) if mutate else token
        with patch.object(shortdrama, "_stream_key", FIXED_STREAM_KEY), patch("time.time", return_value=verify_time):
            verified = shortdrama.verify_stream_token(verify_input)
        expected = expected_uid_forced if expected_uid_forced != "UNSET" else verified
        token_vectors.append(
            {
                "label": label,
                "input": {
                    "key_hex": FIXED_STREAM_KEY.hex(),
                    "user_id": user_id,
                    "sign_time": sign_time,
                    "verify_time": verify_time,
                    "verify_token": verify_input,
                },
                "expected_token": token,
                "expected": expected,
            }
        )

    base = STREAM_SIGN_TIME
    ttl = shortdrama._STREAM_TOKEN_TTL
    record_sign_case("normal string uid", "user-001", base, base + 10)
    record_sign_case("integer uid 12", 12, base, base + 3600)
    record_sign_case("valid exactly at exp (exp < now is strict)", "u2", base, base + ttl)
    record_sign_case("expired one second after exp", "u3", base, base + ttl + 1)
    record_sign_case("verify time earlier than sign time still valid", "u4", base, base - 1000)
    record_sign_case("whitespace around token is stripped", "u5", base, base, lambda t: f"  {t}  ")
    record_sign_case("tampered last hex char of signature", "u6", base, base, lambda t: t[:-1] + ("0" if t[-1] != "0" else "1"))
    record_sign_case("uid swapped without re-signing", "1001", base, base, lambda t: "1002" + t[len("1001"):])
    record_sign_case("extra dot segment rejected", "u7", base, base, lambda t: t + ".extra")
    record_sign_case("empty string rejected", "u8", base, base, lambda _t: "")
    record_sign_case("None token rejected", "u9", base, base, lambda _t: None)
    record_sign_case("non-integer exp rejected", "u10", base, base, lambda t: t.split(".")[0] + ".abc." + t.split(".")[-1])
    record_sign_case("leading-zero exp uses raw exp_text in HMAC", "u11", base, base,
                     lambda t: (lambda p: f"{p[0]}.{int(p[1]) + 1000}." + p[2])(t.split(".")))
    # Build a properly signed token with leading-zero exp text by manual HMAC so it passes.
    import hmac as _hmac
    import hashlib as _hashlib
    uid_lz = "lzuid"
    exp_lz = base + ttl
    exp_text_lz = "0" + str(exp_lz)
    payload_lz = f"{uid_lz}.{exp_text_lz}"
    sig_lz = _hmac.new(FIXED_STREAM_KEY, payload_lz.encode("utf-8"), _hashlib.sha256).hexdigest()
    tok_lz = f"{payload_lz}.{sig_lz}"
    with patch.object(shortdrama, "_stream_key", FIXED_STREAM_KEY), patch("time.time", return_value=base):
        tok_vectors_result = shortdrama.verify_stream_token(tok_lz)
    token_vectors.append(
        {
            "label": "valid signature with leading-zero exp text accepted",
            "input": {"key_hex": FIXED_STREAM_KEY.hex(), "user_id": None, "sign_time": None,
                      "verify_time": base, "verify_token": tok_lz},
            "expected_token": None,
            "expected": tok_vectors_result,
        }
    )
    # Empty uid signs but verify returns uid or None -> None.
    record_sign_case("empty uid valid HMAC still returns None (uid or None)", "", base, base)
    assert len(token_vectors) >= 10

    m3u8_vectors = []
    ctx = drama_hub.HubSite(service_id="svc-drama", base="http://drama:8787", source={"id": "hongguo"})

    m3u8_cases = [
        ("simple relative segments", "http://drama:8787/api/play/101/index.m3u8", "", "",
         "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:4.0,第一段\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n#EXT-X-ENDLIST\n"),
        ("absolute URLs same hub api", "http://drama:8787/api/play/101/index.m3u8", "", "",
         "#EXTM3U\n#EXTINF:2,\nhttp://drama:8787/api/media/a.ts?x=1&y=2\nhttp://other:9000/api/media/b.ts\n#EXT-X-ENDLIST\n"),
        ("parent relative ../ and ./", "http://drama:8787/api/v2/stream/list.m3u8", "", "",
         "#EXTM3U\n../chunks/s1.ts\n./s2.ts\n../../root.ts\n#EXT-X-ENDLIST\n"),
        ("query strings on segments", "http://drama:8787/api/play/9/list.m3u8", "", "tok.query==",
         "#EXTM3U\nseg1.ts?expires=1700000000&sig=a+b%2Fc\nseg2.ts?bandwidth=1000\n"),
        ("nested playlist m3u8", "http://drama:8787/api/play/55/master.m3u8", "", "",
         "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1280000,RESOLUTION=1920x1080\nhd/playlist.m3u8?token=abc\n#EXT-X-STREAM-INF:BANDWIDTH=640000\nhttp://drama:8787/api/sub/sd.m3u8\n"),
        ("EXT-X-MAP and KEY URI attributes", "http://drama:8787/api/play/77/index.m3u8", "", "token-value-123",
         '#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="enc/key.bin?k=1",IV=0x1234\n#EXT-X-MAP:URI="init.mp4"\n#EXTINF:3.0,\nseg_0.m4s\n#EXT-X-ENDLIST\n'),
        ("external CDN absolute stays unwrapped", "http://drama:8787/api/play/77/index.m3u8", "", "tok",
         '#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="https://cdn.external.com/key.key"\nhttps://cdn.external.com/vid/seg0.ts\nseg1.ts\n'),
        ("non-media comment lines preserved", "http://drama:8787/api/play/77/index.m3u8", "", "",
         "#EXTM3U\n# custom comment with seg_fake.ts text\n#EXT-X-DISCONTINUITY\n#EXT-X-TARGETDURATION:10\nreal.ts\n"),
        ("CRLF and no trailing newline", "http://drama:8787/api/play/77/index.m3u8", "", "tok",
         "#EXTM3U\r\n#EXTINF:1.0,\r\nseg0.ts\r\n#EXTINF:1.0,\r\nseg1.ts"),
        ("already has VOD playlist type", "http://drama:8787/api/play/77/index.m3u8", "", "",
         "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:1,\nseg0.ts\n#EXT-X-ENDLIST\n"),
        ("event playlist lacks ENDLIST", "http://drama:8787/api/play/77/index.m3u8", "", "",
         "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\nseg0.ts\nseg1.ts\n"),
        ("live sliding window no ENDLIST", "http://drama:8787/api/play/77/index.m3u8", "", "",
         "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:42\nseg42.ts\nseg43.ts\n"),
        ("base URL with query string", "http://drama:8787/api/stream/abc.m3u8?sub=old&x=1", "", "",
         "#EXTM3U\nseg_00.ts\nseg_01.ts?part=2\n"),
        ("sub override valid same hub api", "http://drama:8787/api/play/default.m3u8", "http://drama:8787/api/custom/path/master.m3u8?x=1", "tok-sub-1",
         "#EXTM3U\n#EXTINF:2.0,\n../seg_a.ts\nseg_b.ts\n#EXT-X-ENDLIST\n"),
        ("sub override nested api path", "http://drama:8787/api/play/default.m3u8", "http://drama:8787/api/deep/nested/index.m3u8", "",
         "#EXTM3U\npart1.ts?a=1\n#EXT-X-ENDLIST\n"),
        ("sub override with Chinese percent encoding", "http://drama:8787/api/play/default.m3u8", "http://drama:8787/api/剧集/清单.m3u8", "uid.sig%3D",
         "#EXTM3U\n第一集.ts\n#EXT-X-ENDLIST\n"),
        ("site name requiring percent quote", "http://drama:8787/api/play/default.m3u8", "", "",
         "#EXTM3U\nseg0.ts\n#EXT-X-ENDLIST\n"),
        ("root relative upstream path outside /api not wrapped", "http://drama:8787/api/play/default.m3u8", "", "",
         "#EXTM3U\n/other/root.ts\nhttp://drama:8787/public/a.ts\nhttp://drama:8787/api/a.ts\n"),
        ("malformed IPv6 URL in URI attribute keeps original", "http://drama:8787/api/play/default.m3u8", "", "",
         '#EXTM3U\n#EXT-X-KEY:URI="http://[::1",METHOD=NONE\nbad-seg.ts\n'),
        ("empty line and whitespace-only line", "http://drama:8787/api/play/default.m3u8", "", "",
         "#EXTM3U\n\n   \nseg.ts\n\n"),
        ("only headers no segments no VOD insert", "http://drama:8787/api/play/default.m3u8", "", "",
         "#EXTM3U\n#EXT-X-TARGETDURATION:4\n"),
        ("single segment playlist with ENDLIST", "http://drama:8787/api/play/default.m3u8", "", "abc.def.ghi",
         "#EXTM3U\n#EXTINF:12.5,\nonly.ts\n#EXT-X-ENDLIST\n"),
        ("sub override deep subfolder", "http://drama:8787/api/play/default.m3u8", "http://drama:8787/api/a/b/c/list.m3u8", "tok-deep",
         "#EXTM3U\n../seg0.ts\nseg1.ts\n#EXT-X-ENDLIST\n"),
        ("URL encoded query params in segment preserved via urlencode", "http://drama:8787/api/play/default.m3u8", "", "raw token/+=?",
         "#EXTM3U\nseg%20name.ts?tag=%E4%B8%AD&plus=a+b\n"),
    ]
    for label, default_target, sub, token_query, text in m3u8_cases:
        local_ctx = ctx
        if label == "site name requiring percent quote":
            local_ctx = drama_hub.HubSite(service_id="svc-drama", base="http://drama:8787", source={"id": "红果 站点/a"})
        if sub:
            target = drama_hub._validate_sub(local_ctx, sub)
        else:
            target = default_target
        ep_id = "ep/1?x=中" if label == "site name requiring percent quote" else "ep-1001"
        rewritten = drama_hub._rewrite_playlist(
            text, target, lambda absolute: drama_hub._sub_url(local_ctx, ep_id, absolute, token_query)
        )
        raw_bytes = rewritten.encode("utf-8")
        normalized = drama_hub.hls_with_vod_type(raw_bytes, str(len(raw_bytes)))
        final_bytes = normalized if normalized is not None else raw_bytes
        m3u8_vectors.append(
            {
                "label": label,
                "input": {
                    "text": text,
                    "hub_base": local_ctx.base,
                    "site": local_ctx.site,
                    "episode_id": ep_id,
                    "token_query": token_query,
                    "sub": sub,
                    "default_play_url": default_target,
                },
                "resolved_base_url": target,
                "expected_rewrite": rewritten,
                "expected_vod_normalized_applied": normalized is not None,
                "expected": final_bytes.decode("utf-8"),
            }
        )
    assert len(m3u8_vectors) >= 20

    validate_sub_vectors = []
    for sub in (
        "http://drama:8787/api/media/a.ts",
        "http://drama:8787/api/play/a.m3u8?x=1",
        "http://evil:8787/api/a.ts",
        "http://drama:8787/secret",
        "http://drama:8787/apiary/list.m3u8",
        "http://drama:8788/api/a.ts",
        "https://drama:8787/api/a.ts",
        "",
        "not-a-url",
    ):
        err_status = None
        expected_val = None
        try:
            expected_val = drama_hub._validate_sub(ctx, sub)
        except Exception as exc:
            err_status = getattr(exc, "status_code", None)
        validate_sub_vectors.append(
            {"input": {"hub_base": ctx.base, "sub": sub}, "expected": expected_val, "expected_error_status": err_status}
        )

    out = {
        "meta": {
            "key_hex": FIXED_STREAM_KEY.hex(),
            "stream_token_ttl_seconds": ttl,
            "token_format": "<uid>.<exp>.<hmac_sha256_hex lowercase>",
            "notes": [
                "sign_stream_token 与 verify_stream_token 本身读取模块级 _stream_key 与 time.time；Rust 测试应直接以 input.key_hex 与 input.sign_time / verify_time 参数化纯函数。",
                "exp 过期判断为严格小于 exp < int(time.time())；HMAC 使用原始 exp_text 字符串拼接。",
                "m3u8 重写真实位置在 app.rexhub.routers/drama_hub.py 的 _rewrite_playlist / _sub_url，并由 shortdrama.stream 调用 drama_hub.stream_response；URI=\"...\" 属性与非 # 开头非空行都会重写。",
                "_sub_url 仅包装以 ctx.base + '/api/' 开头的目标；query 通过 urllib.parse.urlencode 编码（空格转 +、/ 编码为 %2F），token_query 为原始 token 字符串而非 'token=...'。",
                "final expected = _rewrite_playlist 结果再经 hls_with_vod_type 处理（仅当有 #EXTM3U 和 #EXT-X-ENDLIST 且无 PLAYLIST-TYPE 时插入 VOD 行）。",
            ],
        },
        "token_vectors": token_vectors,
        "m3u8_vectors": m3u8_vectors,
        "validate_sub_vectors": validate_sub_vectors,
    }
    write_json(CONTRACT_DIR / "shortdrama_stream_vectors.json", out)
    return len(token_vectors), len(m3u8_vectors)


# ---------------------------------------------------------------------------
# 7. p115 offline vectors (pickcode / AES / RSA / ECDH-LZ4 / upload payload)
# ---------------------------------------------------------------------------


def _lz4_literal_block(raw: bytes) -> bytes:
    n = len(raw)
    out = bytearray([min(n, 15) << 4])
    if n >= 15:
        rem = n - 15
        while rem >= 255:
            out.append(255)
            rem -= 255
        out.append(rem)
    out += raw
    return bytes(out)


def _lz4_container(raw: bytes, chunk_size: int = 0x2000) -> bytes:
    """Container format expected by p115cipher.util.lz4_decompress:
    repeated [uint16_le compressed_block_len][lz4 raw block]."""
    out = bytearray()
    for i in range(0, len(raw), chunk_size):
        block = _lz4_literal_block(raw[i:i + chunk_size])
        out += struct.pack("<H", len(block)) + block
    return bytes(out)


def _err_dict(exc: Exception) -> dict[str, str]:
    return {"type": type(exc).__name__, "message": str(exc)}


def export_p115() -> dict[str, int]:
    import p115cipher as c
    import p115pickcode as pc
    from p115cipher.util import (
        aes_cbc_decrypt,
        aes_cbc_encrypt,
        lz4_decompress,
        rsa_gen_key,
    )

    # pickcode
    def _safe_pc_checks(enc: str) -> dict[str, Any]:
        out: dict[str, Any] = {}
        for label, fn in (
            ("is_valid", pc.is_valid_pickcode),
            ("stable_point", pc.get_stable_point),
        ):
            try:
                out[label] = fn(enc)
                out[label + "_error"] = None
            except Exception as e:
                out[label] = None
                out[label + "_error"] = _err_dict(e)
        return out

    pickcode_vectors = []
    ids = [1, 2, 35, 36, 37, 1295, 1296, 12345, 54321, 999999, 2**31 - 1, 2**31, 2**53 - 1, 2**53, 123456789012345, 987654321098765432]
    combos = [
        ("0000", "a"), ("0000", ""), ("0000", "b"), ("0000", "c"), ("0000", "d"), ("0000", "e"),
        ("0000", "fa"), ("0000", "fb"), ("0000", "fc"), ("0000", "fd"), ("0000", "fe"),
        ("0abc", "a"), ("0xyz", "fa"), ("0123", ""), ("12", "b"), ("0abc", "fa"), ("0xyz", "b"),
    ]
    idx = 0
    for id_val in ids:
        for sp, pf in combos[:4]:
            use_w = idx % 2 == 1
            idx += 1
            enc = pc.to_pickcode(id_val, sp, prefix=pf) if use_w else pc.id_to_pickcode(id_val, sp, prefix=pf)
            dec = pc.pickcode_to_id(enc)
            checks = _safe_pc_checks(enc)
            pickcode_vectors.append(
                {
                    "input": {"id": id_val, "stable_point": sp, "prefix": pf, "use_to_pickcode_wrapper": use_w},
                    "expected": enc,
                    "expected_pickcode_to_id": dec,
                    "expected_is_valid_pickcode": checks["is_valid"],
                    "is_valid_pickcode_error": checks["is_valid_error"],
                    "expected_get_stable_point": checks["stable_point"],
                    "get_stable_point_error": checks["stable_point_error"],
                }
            )
    # Explicit extra combinations including stable_point given as another pickcode.
    extra_pc_inputs = [
        (123456789, "a1b2c3d4", "b"), (42, "fa12abcd", ""), (777, "0z9z", ""),
        (1000000, "abc", "c"), (0, "0000", "a"), (99999, "e1234xyz", "fa"),
        (358948273, "01ab", "e"), (7777777, "fb1234", "fa"),
    ]
    for id_val, sp, pf in extra_pc_inputs:
        for use_w in (False, True):
            enc = pc.to_pickcode(id_val, sp, prefix=pf) if use_w else pc.id_to_pickcode(id_val, sp, prefix=pf)
            dec = pc.pickcode_to_id(enc)
            checks = _safe_pc_checks(enc)
            pickcode_vectors.append(
                {
                    "input": {"id": id_val, "stable_point": sp, "prefix": pf, "use_to_pickcode_wrapper": use_w},
                    "expected": enc,
                    "expected_pickcode_to_id": dec,
                    "expected_is_valid_pickcode": checks["is_valid"],
                    "is_valid_pickcode_error": checks["is_valid_error"],
                    "expected_get_stable_point": checks["stable_point"],
                    "get_stable_point_error": checks["stable_point_error"],
                }
            )
    pickcode_to_id_vectors = []
    for val in ["", "0", "12345", "99999999", "a1234", "b5", "fa12345", "invalid!!", "0z9z"]:
        err = None
        out_id = None
        try:
            out_id = pc.to_id(val)
        except Exception as e:
            err = _err_dict(e)
        pickcode_to_id_vectors.append({"input": {"value": val}, "expected": out_id, "error": err})

    # AES-CBC
    fixed_key_hex = "00112233445566778899aabbccddeeff"
    fixed_iv_hex = "ffeeddccbbaa99887766554433221100"
    alt_key_hex = "0f1e2d3c4b5a69788796a5b4c3d2e1f00123456789abcdeffedcba9876543210"[:32]
    alt_iv_hex = "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5"
    plaintexts = [
        b"", b"a", b"\x00", b"123456789012345", b"1234567890123456", b"12345678901234567",
        b"0" * 31, b"0" * 32, b"0" * 33, b"\x00" * 16, b"\x00" * 32,
        "RexHub 115 中文测试：山丘与河川".encode("utf-8"),
        "中文八字节aaaa".encode("utf-8") + b"\x00\x00\xff",
        b"\x01" * 16, b"A" * 15 + b"\x01", b"A" * 14 + b"\x02\x02", b"\x10" * 16,
        bytes(range(16)), bytes(range(32)), bytes(range(64)), bytes(range(255))[:100],
        b"\x01" * 15 + b"\x01", b"hello\x00\x00\x00",
    ]
    aes_vectors = []
    for i, plain in enumerate(plaintexts):
        kh, ih = (fixed_key_hex, fixed_iv_hex) if i % 3 != 2 else (alt_key_hex, alt_iv_hex)
        key, iv = bytes.fromhex(kh), bytes.fromhex(ih)
        ct = aes_cbc_encrypt(plain, key, iv)
        dec_hex = None
        dec_err = None
        try:
            dec_hex = aes_cbc_decrypt(ct, key, iv).hex()
        except Exception as e:
            dec_err = _err_dict(e)
        aes_vectors.append(
            {
                "input": {"key_hex": kh, "iv_hex": ih, "plaintext_hex": plain.hex()},
                "expected_cipher_hex": ct.hex(),
                "expected_decrypt_hex": dec_hex,
                "decrypt_error": dec_err,
                "roundtrip_ok": dec_err is None and dec_hex == plain.hex(),
            }
        )
    # Self-check: ordinary non-boundary cases must roundtrip.
    ordinary = [v for v in aes_vectors if v["roundtrip_ok"]]
    assert len(ordinary) >= 10

    # RSA
    custom_rand = bytes.fromhex("102030405060708090a0b0c0d0e0f001")
    custom_rand2 = bytes.fromhex("00112233445566778899aabbccddeeff")
    rsa_messages = [
        b"", b"x", b"hello 115", b"0123456789abcdef", b"0123456789abcdefg",
        b"The quick brown fox jumps over the lazy dog. 1234567890",
        bytes(range(1, 80)), bytes(range(1, 102)), bytes(range(1, 120)),
    ]
    rsa_modes = [
        ("default", None, "use default parameter object RSA_RAND_KEY (identity check is branch key)"),
        ("explicit", bytes(16), "explicit bytes(16) is a different object from RSA_RAND_KEY, so takes rsa_gen_key branch"),
        ("explicit", custom_rand, "non-zero fixed rand_key covering rsa_gen_key"),
        ("explicit", custom_rand2, "another non-zero rand_key"),
    ]
    rsa_vectors = []
    for m_idx, msg in enumerate(rsa_messages):
        for mode_name, rk_bytes, mode_note in rsa_modes:
            if m_idx >= 5 and mode_name == "explicit" and rk_bytes == bytes(16):
                continue
            use_default_arg = mode_name == "default"
            if use_default_arg:
                enc = c.rsa_encrypt(msg)
            else:
                enc = c.rsa_encrypt(msg, rand_key=rk_bytes)
            # For rsa_decrypt, pass the same mode semantics.
            dec_hex, dec_err = None, None
            try:
                dec = c.rsa_decrypt(enc) if use_default_arg else c.rsa_decrypt(enc, rand_key=rk_bytes)
                dec_hex = dec.hex()
            except Exception as e:
                dec_err = _err_dict(e)
            key_for_branch = c.RSA_KEY if use_default_arg else rsa_gen_key(rk_bytes)
            rsa_vectors.append(
                {
                    "input": {
                        "plaintext_hex": msg.hex(),
                        "rand_key_mode": mode_name,
                        "rand_key_hex": None if rk_bytes is None else rk_bytes.hex(),
                    },
                    "branch_key_hex": bytes(key_for_branch).hex(),
                    "branch_note": mode_note,
                    "expected_encrypt_bytes_hex": enc.hex(),
                    "expected_encrypt_b64": enc.decode("ascii"),
                    "expected_decrypt_hex": dec_hex,
                    "decrypt_error": dec_err,
                    "roundtrip_ok": dec_err is None and dec_hex == msg.hex(),
                }
            )
    rsa_gen_key_vectors = []
    for rk in (bytes(16), custom_rand, custom_rand2, bytes(range(16))):
        for sk_len in (4, 12):
            rsa_gen_key_vectors.append(
                {"input": {"rand_key_hex": rk.hex(), "sk_len": sk_len}, "expected_key_hex": bytes(rsa_gen_key(rk, sk_len)).hex()}
            )

    # ECDH/AES/LZ4
    ecdh_key = bytes.fromhex("2b7e151628aed2a6abf7158809cf4f3c")
    ecdh_iv = bytes.fromhex("000102030405060708090a0b0c0d0e0f")
    ecdh_aes_encrypt_vectors = []
    raw_samples = [
        b"fileid=123&target=U0-0",
        b"",
        "appversion=1&target=%E4%B8%AD".encode("utf-8"),
        b"A" * 16, b"B" * 31, bytes(range(200)),
    ]
    for i, raw in enumerate(raw_samples):
        use_def = i % 3 == 0
        ct = c.ecdh_aes_encrypt(raw) if use_def else c.ecdh_aes_encrypt(raw, ecdh_key, ecdh_iv)
        ek = c.AES_KEY if use_def else ecdh_key
        eiv = c.AES_IV if use_def else ecdh_iv
        try:
            aes_only_hex = aes_cbc_decrypt(ct, ek, eiv).hex()
        except Exception:
            aes_only_hex = None
        # Also record what ecdh_aes_decrypt (which LZ4-decompresses) does on this ciphertext.
        ecdh_dec_hex, ecdh_dec_err = None, None
        try:
            ecdh_dec = c.ecdh_aes_decrypt(ct) if use_def else c.ecdh_aes_decrypt(ct, ecdh_key, ecdh_iv)
            ecdh_dec_hex = ecdh_dec.hex()
        except Exception as e:
            ecdh_dec_hex = None
            ecdh_dec_err = _err_dict(e)
        ecdh_aes_encrypt_vectors.append(
            {
                "input": {"plaintext_hex": raw.hex(), "use_default_key_iv": use_def,
                          "aes_key_hex": c.AES_KEY.hex() if use_def else ecdh_key.hex(),
                          "aes_iv_hex": c.AES_IV.hex() if use_def else ecdh_iv.hex()},
                "expected_cipher_hex": ct.hex(),
                "expected_aes_cbc_only_decrypt_hex": aes_only_hex,
                "expected_ecdh_aes_decrypt_hex": ecdh_dec_hex,
                "ecdh_aes_decrypt_error": ecdh_dec_err,
            }
        )

    ecdh_lz4_roundtrip_vectors = []
    for raw in (b"form-urlencoded-payload-for-115-upload", "中文上传参数".encode("utf-8") * 20,
                bytes((i * 7) % 256 for i in range(5000)), b"short"):
        container = _lz4_container(raw)
        assert lz4_decompress(container) == raw
        for use_def in (True, False):
            if use_def:
                ct = c.ecdh_aes_encrypt(container)
                back = c.ecdh_aes_decrypt(ct)
            else:
                ct = c.ecdh_aes_encrypt(container, ecdh_key, ecdh_iv)
                back = c.ecdh_aes_decrypt(ct, ecdh_key, ecdh_iv)
            assert back == raw
            ecdh_lz4_roundtrip_vectors.append(
                {
                    "input": {
                        "original_plaintext_hex": raw.hex(),
                        "lz4_container_hex": container.hex(),
                        "use_default_key_iv": use_def,
                        "aes_key_hex": c.AES_KEY.hex() if use_def else ecdh_key.hex(),
                        "aes_iv_hex": c.AES_IV.hex() if use_def else ecdh_iv.hex(),
                    },
                    "expected_cipher_hex": ct.hex(),
                    "expected_decrypted_plaintext_hex": back.hex(),
                }
            )

    # ECDH token (pure deterministic function of timestamp + pubkey, no RNG used).
    ecdh_token_vectors = []
    custom_pub = bytes(range(1, 31))
    for ts in (0, 1, 1700000000, 1735689600, 2147483647, 4294967295):
        for pk in (None, custom_pub):
            tok = c.ecdh_encode_token(ts) if pk is None else c.ecdh_encode_token(ts, pubkey=pk)
            dec_ts, dec_pk = c.ecdh_decode_token(tok)
            assert dec_ts == ts and dec_pk == (pk or c.AES_PUBKEY)
            ecdh_token_vectors.append(
                {
                    "input": {"timestamp": ts, "pubkey_hex": pk.hex() if pk else None,
                              "default_pubkey_hex": c.AES_PUBKEY.hex()},
                    "expected_token_b64": tok.decode("ascii"),
                    "expected_token_hex": tok.hex(),
                    "expected_decoded_timestamp": dec_ts,
                    "expected_decoded_pubkey_hex": dec_pk.hex(),
                }
            )

    # make_upload_payload with fixed module-level p115cipher.time.
    upload_payload_vectors = []
    payloads = [
        {
            "userkey": "abcdef0123456789", "userid": "123456", "fileid": "987654321",
            "target": "U123456-0", "filesize": "1048576", "sign_key": "sk-key", "sign_val": "sv-val",
            "appversion": "3.0.0",
        },
        {
            "userkey": "00112233445566778899aabbccddeeff", "userid": "80001234", "fileid": "1122334455",
            "target": "U80001234-12345", "filesize": "5368709120", "sign_key": "targetKey", "sign_val": "123456",
            "appversion": "3.0.0", "empty_field": "", "zero_str": "0",
        },
        {
            "userkey": "ffeeddccbbaa99887766554433221100", "userid": "654321", "fileid": "55667788",
            "target": "U654321-0", "filesize": "0", "sign_key": "abc", "sign_val": "def",
            "appversion": "37", "top_bd": "1",
        },
        {
            "userkey": "99999999999999999999999999999999", "userid": "777", "fileid": "888",
            "target": "U777-888", "filesize": "1024", "sign_key": "k", "sign_val": "v",
            "appversion": "3.0.0", "extra_z": "last", "extra_a": "first",
        },
    ]
    upload_times = [1700000000, 1700000123, 1735689600, 1800000000]
    for pld, fixed_t in zip(payloads, upload_times):
        work = dict(pld)
        orig_time = c.time
        c.time = lambda t=fixed_t: t
        try:
            res = c.make_upload_payload(work)
        finally:
            c.time = orig_time
        form_plain = aes_cbc_decrypt(res["data"], c.AES_KEY, c.AES_IV).decode("ascii")
        # Roundtrip via upload payload form decode for verification convenience
        upload_payload_vectors.append(
            {
                "input": {"payload": pld, "fixed_time": fixed_t},
                "expected_mutated_payload": work,
                "expected_params": res["params"],
                "expected_data_hex": res["data"].hex(),
                "expected_form_plaintext": form_plain,
            }
        )

    out = {
        "meta": {
            "offline_only": True,
            "pickcode_notes": [
                "p115pickcode 处理的是非负整数 id 与 pickcode 字符串（不是字节串）：id_to_pickcode(id, stable_point='0000', prefix='a')；to_pickcode 额外接受数字字符串或已是 pickcode 的字符串。",
                "use_to_pickcode_wrapper=false 对应 id_to_pickcode，true 对应 to_pickcode。",
            ],
            "aes_notes": [
                "util.aes_cbc_encrypt 仅当明文长度非 16 倍数时才追加 PKCS#7 填充（_pad 中 pad_size := -len(data) & 15 为 0 时直接原样返回）。因此空明文加密结果为 b''。",
                "util.aes_cbc_decrypt 先截断到 16 倍数再用 _unpad：若最后 1 字节值 n 满足 0<n<16 且最后 n 字节全等于 n，则剥掉末尾 n 字节。这会导致恰好 16/32 倍数且末尾碰巧像填充的明文 roundtrip 不还原（向量中如实记录 roundtrip_ok=false）。空密文 decrypt 抛 IndexError。",
            ],
            "rsa_notes": [
                "rsa_encrypt 内部返回的是 base64 编码后的 ASCII 字节串；expected_encrypt_bytes_hex 是该返回字节串的 .hex()，expected_encrypt_b64 为其 ASCII 文本。",
                "rand_key_mode='default' 调用时省略第二参，使 rand_key is RSA_RAND_KEY 成立走 RSA_KEY=b'\\x8d\\xa5\\xa5\\x8d' 分支；显式传 bytes(16)（不同对象）反而走 rsa_gen_key 分支。",
                "注意上游 p115cipher.util.rsa_decrypt_with_pubkey 计算 pow(cipher, e, n)（用的是公钥指数 e 而非私钥 d）并按 b.index(0)+1 去填充，因此多数 rsa_decrypt 结果与原文不同甚至抛 ValueError('subsection not found')；向量如实记录 Python 实际输出/异常，Rust 若需与 115 服务端互操作须特别知悉这一点。",
            ],
            "ecdh_notes": [
                "ecdh_aes_encrypt 就是 AES-CBC（util.aes_cbc_encrypt），不做 LZ4 压缩；ecdh_aes_decrypt 则是 AES-CBC 解密后再做 lz4_decompress。二者直接互逆只对已经是 LZ4 容器格式的数据成立。",
                "lz4_decompress 的输入不是标准 LZ4 frame，而是重复 [uint16_le 压缩块长度][LZ4 原始 block（非 frame）] 序列，每块解压上限 0x2000 字节。",
                "ecdh_encode_token(timestamp, pubkey=AES_PUBKEY) 完全确定性、不使用随机数或 ECDH 私钥：pubkey 应为 30 字节（generate_ecdh_pair 返回 2 字节头 [0x1d, 0x02|0x03] + 28 字节 X 坐标）。布局为 pubkey[:15] + b'\\x00s\\x00\\x00\\x00' + 小端u32时间戳 + pubkey[15:] + b'\\x00\\x01\\x00\\x00\\x00' + 小端CRC32(CRC_SALT+前44字节) 后 base64；decode 时以 data[15]、data[39] 作为异或掩码（默认恒为 0）。",
                "make_upload_payload 直接调用 ecdh_aes_encrypt(urlencode(...).encode('latin-1'))，即 data 是未做 LZ4 的纯 AES-CBC；签名 sig 是大写 SHA1 链，token 是小写 MD5 链（盐值与细节以 Python 输出为准），t=int(time()) 取自 p115cipher 模块命名空间的 time（本脚本已 monkeypatch p115cipher.time）。",
            ],
        },
        "constants": {
            "default_aes_key_hex": c.AES_KEY.hex(),
            "default_aes_iv_hex": c.AES_IV.hex(),
            "default_aes_pubkey_hex": c.AES_PUBKEY.hex(),
            "rsa_default_key_hex": c.RSA_KEY.hex(),
            "rsa_fixed_nonzero_rand_key_hex": custom_rand.hex(),
            "aes_fixed_key_hex": fixed_key_hex,
            "aes_fixed_iv_hex": fixed_iv_hex,
        },
        "pickcode": pickcode_vectors,
        "pickcode_to_id": pickcode_to_id_vectors,
        "aes_cbc": aes_vectors,
        "rsa": rsa_vectors,
        "rsa_gen_key": rsa_gen_key_vectors,
        "ecdh_aes_encrypt": ecdh_aes_encrypt_vectors,
        "ecdh_aes_lz4_roundtrip": ecdh_lz4_roundtrip_vectors,
        "ecdh_token": ecdh_token_vectors,
        "upload_payload": upload_payload_vectors,
    }
    write_json(CONTRACT_DIR / "p115_vectors.json", out)
    return {
        "pickcode": len(pickcode_vectors),
        "pickcode_to_id": len(pickcode_to_id_vectors),
        "aes_cbc": len(aes_vectors),
        "rsa": len(rsa_vectors),
        "ecdh_aes_lz4_roundtrip": len(ecdh_lz4_roundtrip_vectors),
        "ecdh_token": len(ecdh_token_vectors),
        "upload_payload": len(upload_payload_vectors),
    }


# ---------------------------------------------------------------------------
# 8. RBAC matrix via AST + live route join + manual review
# ---------------------------------------------------------------------------


def _rust_crate_for(path: str) -> str:
    rules = [
        ("/api/auth", "rexhub-auth"),
        ("/api/pan", "rexhub-pan"),
        ("/api/settings/p115", "rexhub-pan"),
        ("/api/makers", "rexhub-media"),
        ("/api/shortdrama", "rexhub-media"),
        ("/api/moviepilot", "rexhub-media"),
        ("/api/settings/moviepilot", "rexhub-media"),
        ("/api/moreplay", "rexhub-media"),
        ("/api/settings/moreplay", "rexhub-media"),
        ("/api/media/moreplay", "rexhub-media"),
        ("/api/media", "rexhub-media"),
        ("/api/settings/web-search", "rexhub-media"),
        ("/api/mcp", "rexhub-mcp"),
        ("/api/settings/resource-db", "rexhub-system"),
        ("/api/settings/bitmagnet-db", "rexhub-system"),
        ("/api/settings/network", "rexhub-system"),
        ("/api/settings/tmdb", "rexhub-system"),
        ("/api/settings/icon-libraries", "rexhub-system"),
        ("/api/admin", "rexhub-system"),
        ("/api/services", "rexhub-system"),
        ("/health", "rexhub-server"),
        ("/api/search", "rexhub-search"),
        ("/api/browse", "rexhub-search"),
        ("/api/resources", "rexhub-search"),
        ("/api/prefix", "rexhub-search"),
        ("/api/magnet", "rexhub-search"),
        ("/api/settings/avdb", "rexhub-search"),
        ("/api/avdb", "rexhub-search"),
        ("/api/settings/cloudsaver", "rexhub-search"),
        ("/api/cloudsaver", "rexhub-search"),
        ("/api/settings/p2psearch", "rexhub-search"),
        ("/api/p2psearch", "rexhub-search"),
    ]
    for prefix, crate in rules:
        if path == prefix or path.startswith(prefix + "/") or path.startswith(prefix + "-"):
            return crate
    return "rexhub-server"


MANUAL_PUBLIC = {
    ("GET", "/health"): "健康检查无需认证；公开返回 ok/service/rexhub_version/meta_db/phase。",
    ("GET", "/api/auth/status"): "公开状态接口：仅返回 has_users，无鉴权依赖，用于首登页判断是否已有账号。",
    ("POST", "/api/auth/login"): "登录接口本身公开：IP 滑动窗口限流 + 用户名密码校验，成功后下发 session Cookie 与 Bearer token。",
    ("POST", "/api/auth/logout"): "登出无强制登录依赖：revoke_session(session_token(request)) 对空 token 幂等，随后清 Cookie，匿名调用返回 ok。",
    ("POST", "/api/auth/register"): "注册/首管创建接口公开：仅在库里尚无账号时创建首个管理员（首管之后是否允许由 routes.py 内部 user_count 判断），不做登录校验。",
    ("GET", "/api/settings/tmdb"): "参数 _user 仅 Depends(get_optional_user) 可选识别用户，不强制登录；_tmdb_public 只返回 configured/apiKeyHint（前后 4 位提示），匿名与登录返回相同公开结构。",
}

SPECIAL_NOTES = [
    (lambda m, p: p in ("/api/settings/resource-db", "/api/settings/bitmagnet-db") and m == "GET",
     "仅登录可读（require_user）；普通用户 GET 时 dsn 被置为空串 \"\" 而非明文/部分掩码，admin 才返回完整 DSN；PUT 仅管理员。"),
    (lambda m, p: p in ("/api/settings/resource-db", "/api/settings/bitmagnet-db") and m == "PUT",
     "PUT 需管理员（require_admin）；修改 DSN 后立即 close_pool 重建连接池。"),
    (lambda m, p: p in ("/api/settings/resource-db/backups", "/api/settings/bitmagnet-db/backups") or p.startswith(("/api/settings/resource-db/backups/", "/api/settings/bitmagnet-db/backups/")) or p.startswith(("/api/settings/resource-db/backups/progress", "/api/settings/bitmagnet-db/backups/progress")) or p in ("/api/settings/resource-db/test", "/api/settings/bitmagnet-db/test"),
     "数据库备份/恢复/连通测试全部 require_admin；业务失败部分场景仍返回 HTTP 200 + Envelope(ok:false)。"),
    (lambda m, p: p == "/api/settings/p115" and m == "GET",
     "仅登录可读（require_user）；_p115_public 默认 include_cookie=False，不返回完整 Cookie 明文，只返回 hasCookie 与 cookieHint；PUT 才 include_cookie 且需 admin。"),
    (lambda m, p: p == "/api/settings/network" and m == "GET",
     "仅登录可读（require_user）；_network_public 只返回 proxyUrl host:port（_proxy_host_port 剥掉账密）与开关/GitHub 配置状态。"),
    (lambda m, p: p == "/api/shortdrama/{site}/episodes/{episode_id}/stream",
     "常规需登录（函数内 require_session），但查询参数 token 若通过短期 HMAC verify_stream_token 校验则直接以签名 uid 作为播放者、免 Cookie 会话；响应清单内分片地址统一换签名 token。"),
    (lambda m, p: p in ("/api/prefix-covers", "/api/prefix-range", "/api/prefix") and m == "GET",
     "仅登录可读（require_user）；bust/refresh=1 清缓存或增量刷新仅对 is_admin 用户生效，普通用户该参数被静默忽略。"),
    (lambda m, p: p == "/api/pan/progress" and m == "GET",
     "仅登录可读（require_session）；按当前用户 id 读取进度，include_legacy 仅对 is_admin 为 True。"),
    (lambda m, p: p.startswith("/api/makers"),
     "路由级 APIRouter(dependencies=[Depends(require_user)])，25 个 makers 端点全部仅登录可读。"),
    (lambda m, p: p.startswith("/api/moviepilot") or p == "/api/settings/moviepilot",
     "路由级 APIRouter(dependencies=[Depends(require_session)]) 已要求登录；额外管理员要求见 auth 列。"),
    (lambda m, p: p == "/api/mcp/guide",
     "仅登录可读（Depends(require_user)）；注意它与外层 MCP Bearer 中间件保护的 /api/mcp Streamable HTTP 是不同入口。"),
]


def export_rbac(manifest: dict[str, Any]) -> dict[str, int]:
    from app.main import app

    def unwrap(fn):
        while True:
            if isinstance(fn, functools.partial):
                fn = fn.func
                continue
            wrapped = getattr(fn, "__wrapped__", None)
            if wrapped is not None:
                fn = wrapped
                continue
            return fn

    def walk(routes, prefix=""):
        for r in routes:
            if type(r).__name__ == "_IncludedRouter":
                ctx = r.include_context
                yield from walk(r.original_router.routes, prefix + (getattr(ctx, "prefix", "") or ""))
            elif hasattr(r, "routes") and not hasattr(r, "methods"):
                yield from walk(r.routes, prefix + (getattr(r, "path", "") or ""))
            else:
                yield r, prefix

    # Global pure AST pass over decorated route functions across app/**/*.py.
    ast_decorated_count = 0
    ast_files_scanned = 0
    ast_files_with_routes = 0
    for py_file in sorted((API_DIR / "app").rglob("*.py")):
        try:
            text = py_file.read_text(encoding="utf-8")
            tree = ast.parse(text)
        except Exception:
            continue
        ast_files_scanned += 1
        file_has = False
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                is_route = False
                for dec in node.decorator_list:
                    target = dec.func if isinstance(dec, ast.Call) else dec
                    if isinstance(target, ast.Attribute) and target.attr in HTTP_METHODS:
                        is_route = True
                if is_route:
                    ast_decorated_count += 1
                    file_has = True
        if file_has:
            ast_files_with_routes += 1

    live_by_key: dict[tuple[str, str], Any] = {}
    for r, prefix in walk(app.routes):
        methods = getattr(r, "methods", None) or set()
        path = prefix + (getattr(r, "path", "") or "")
        for m in methods:
            live_by_key.setdefault((m, path), r)

    routes_out = []
    counts = {"public": 0, "session": 0, "admin": 0, "unknown_check_manually": 0}
    for item in manifest["routes"]:
        method, path = item["method"], item["path"]
        r = live_by_key.get((method, path))
        assert r is not None, f"live route missing for {method} {path}"
        fn = unwrap(getattr(r, "endpoint", None))
        source_file = Path(inspect.getsourcefile(fn)).resolve()
        rel_file = str(source_file.relative_to(REPO_ROOT))
        try:
            src_lines, first_lineno = inspect.getsourcelines(fn)
            src = textwrap.dedent("".join(src_lines))
            tree = ast.parse(src)
            func_node = next(n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)))
            body_auth_calls = []
            ast_depends = []
            ast_depends_all = []
            for n in ast.walk(func_node):
                if isinstance(n, ast.Call):
                    name = call_name(n.func)
                    if name in AUTH_FUNCS:
                        body_auth_calls.append({"name": name, "line": first_lineno + n.lineno - 1})
                    if name == "Depends" and n.args:
                        dep_name = call_name(n.args[0])
                        if dep_name:
                            ast_depends_all.append(dep_name)
                            if dep_name in AUTH_FUNCS:
                                ast_depends.append({"name": dep_name, "line": first_lineno + n.lineno - 1})
        except Exception as e:
            body_auth_calls, ast_depends, ast_depends_all = [], [], []
            first_lineno = fn.__code__.co_firstlineno if hasattr(fn, "__code__") else None

        live_deps = []
        dependant = getattr(r, "dependant", None)
        if dependant is not None:
            for d in dependant.dependencies:
                name = getattr(d.call, "__name__", None)
                if name:
                    live_deps.append(name)
        depends_auth = sorted({d["name"] for d in ast_depends} | {n for n in live_deps if n in AUTH_FUNCS})
        body_names = sorted({c["name"] for c in body_auth_calls})
        param_depends_all = sorted(set(ast_depends_all))

        if set(depends_auth) & ADMIN_FUNCS or set(body_names) & ADMIN_FUNCS:
            initial_auth = "admin"
        elif set(depends_auth) & (AUTH_FUNCS - ADMIN_FUNCS) or set(body_names) & (AUTH_FUNCS - ADMIN_FUNCS):
            initial_auth = "session"
        else:
            initial_auth = "unknown_check_manually"

        notes = []
        for pred, note in SPECIAL_NOTES:
            if pred(method, path):
                notes.append(note)

        if (method, path) in MANUAL_PUBLIC:
            final_auth = "public"
            basis = MANUAL_PUBLIC[(method, path)]
            classification_source = "manual_review"
        else:
            final_auth = initial_auth
            if final_auth == "admin":
                srcs = []
                if depends_auth and set(depends_auth) & ADMIN_FUNCS:
                    srcs.append(f"Depends({', '.join(sorted(set(depends_auth) & ADMIN_FUNCS))})")
                if set(body_names) & ADMIN_FUNCS:
                    srcs.append(f"函数体调用 {', '.join(sorted(set(body_names) & ADMIN_FUNCS))}（内部先验会话再校验 is_admin，非管理员 403）")
                basis = "；".join(srcs) + "；需管理员权限"
            elif final_auth == "session":
                which = sorted(set(depends_auth) | (set(body_names) & {"require_session", "require_user"}))
                basis = f"仅登录可读：{', '.join(sorted(set(depends_auth) | (set(body_names) & {'require_session', 'require_user'})))} 鉴权（Depends={sorted(set(depends_auth))}, body={body_names}）"
            else:
                basis = "AST 未在 Depends 或函数体内发现 require_session/require_user/require_admin/_require_admin，需人工复核"
            classification_source = "ast_auto" if final_auth != "unknown_check_manually" else "manual_review"

        counts[final_auth] += 1
        lineno = fn.__code__.co_firstlineno if hasattr(fn, "__code__") else first_lineno
        routes_out.append(
            {
                "method": method,
                "path": path,
                "auth": final_auth,
                "initial_ast_auth": initial_auth,
                "classification_source": classification_source,
                "basis": basis,
                "notes": notes,
                "rust_crate": _rust_crate_for(path),
                "source": {
                    "file": rel_file,
                    "line": lineno,
                    "module": fn.__module__,
                    "qualname": fn.__qualname__,
                },
                "ast_depends_auth": [d["name"] for d in ast_depends],
                "ast_depends_all": param_depends_all,
                "ast_body_auth_calls": body_names,
                "ast_body_auth_call_locations": body_auth_calls,
                "live_dependant_dependencies": sorted(set(live_deps)),
            }
        )

    routes_out.sort(key=lambda r: (r["path"], r["method"]))
    unknown = [r for r in routes_out if r["auth"] == "unknown_check_manually"]
    out = {
        "meta": {
            "total_routes": len(routes_out),
            "counts_by_auth": counts,
            "unknown_routes_remaining": len(unknown),
            "ast_files_scanned": ast_files_scanned,
            "ast_decorated_route_functions_found": ast_decorated_count,
            "ast_files_with_route_decorators": ast_files_with_routes,
            "auth_enum": ["public", "session", "admin"],
            "method": "以 OpenAPI 178 个 operation 为准，关联 FastAPI live route endpoint（含 include_context.prefix）与 AST 函数源码扫描（Depends(...) 参数/注解与函数体调用），并合并 router 级 dependencies；初稿 unknown 已逐个阅读源码后归入 public/session/admin。",
        },
        "routes": routes_out,
    }
    write_json(CONTRACT_DIR / "rbac_matrix.json", out)

    lines = [
        "# RexHub 后端 RBAC 矩阵（由 export_all.py 生成）",
        "",
        f"- 路由操作总数：**{len(routes_out)}**（`/api` 177 + `/health` 1）",
        f"- 分类统计：admin={counts['admin']}，session={counts['session']}，public={counts['public']}，unknown={counts['unknown_check_manually']}",
        "- AST 全局扫描文件数：" + str(ast_files_scanned) + f"，发现装饰器路由函数 {ast_decorated_count} 个（含工厂内重复模板/别名装饰器；唯一 OpenAPI 操作以本表 178 行为准）。",
        "",
        "| Method | Path | Auth | 分类来源 | Rust crate | 依据 | 补充说明 | 源码位置 |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for r in routes_out:
        basis = r["basis"].replace("|", "\\|")
        note = " ".join(r["notes"]).replace("|", "\\|")
        src = f"{r['source']['file']}:{r['source']['line']}"
        lines.append(f"| {r['method']} | `{r['path']}` | `{r['auth']}` | {r['classification_source']} | `{r['rust_crate']}` | {basis} | {note} | `{src}` |")
    (CONTRACT_DIR / "RBAC_MATRIX.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return {"total": len(routes_out), "by_auth": counts, "ast_files_scanned": ast_files_scanned}


# ---------------------------------------------------------------------------
# Child worker / parent orchestration
# ---------------------------------------------------------------------------


def run_worker(tmpdir: Path) -> None:
    os.chdir(API_DIR)
    sys.path.insert(0, str(API_DIR))

    # Hard block outbound TCP connections during contract generation.
    def _no_network(*args, **kwargs):
        raise RuntimeError("outbound socket.connect disabled during offline contract export")

    socket.socket.connect = _no_network  # type: ignore[method-assign]
    socket.socket.connect_ex = _no_network  # type: ignore[method-assign]

    # Avoid touching SQLite at all: settings_store.get_setting returns deterministic in-memory values.
    import app.core.settings_store as settings_store
    import app.search.forum_region_tags as forum_region_tags

    real_key_name = settings_store.FORUM_SEHUATANG_KEY

    def fake_get_setting(key: str):
        if key == real_key_name:
            return {"regionByKey": dict(BOARD_REGION_BY_KEY)}
        return None

    settings_store.get_setting = fake_get_setting  # type: ignore[assignment]
    forum_region_tags.invalidate_forum_region_cache()

    from app.main import app

    manifest = export_openapi(app)
    mcp_counts = export_mcp()
    pan_counts = export_pan_targets()
    classify_info = export_classify(bench_iterations=10_000, clean_iterations=20_000)
    forum_count = export_forum_title()
    sd_counts = export_shortdrama()
    p115_counts = export_p115()
    rbac_info = export_rbac(manifest)

    summary = {
        "manifest_routes": len(manifest["routes"]),
        "mcp": {"tools": mcp_counts[0], "guide_items": mcp_counts[1]},
        "pan_targets": {"resolve": pan_counts[0], "p115_targets": pan_counts[1], "p115_maker_targets": pan_counts[2]},
        "classify": classify_info,
        "forum_title_vectors": forum_count,
        "shortdrama": {"token_vectors": sd_counts[0], "m3u8_vectors": sd_counts[1]},
        "p115": p115_counts,
        "rbac": rbac_info,
        "meta_db_path_in_isolation": os.environ.get("SNS_META_DB"),
    }
    print("EXPORT_WORKER_SUMMARY " + json.dumps(summary, ensure_ascii=False, sort_keys=True))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--worker", action="store_true")
    parser.add_argument("--tmpdir", type=Path)
    parser.add_argument("--force-bench", action="store_true")
    args = parser.parse_args()

    if args.worker:
        assert args.tmpdir is not None
        run_worker(args.tmpdir)
        return

    python_bin = Path(sys.executable)
    if not python_bin.exists():
        python_bin = VENV_PYTHON
    out_dir = CONTRACT_DIR
    out_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="rexhub-contract-") as td:
        tmp = Path(td)
        cfg_file = tmp / "empty_config.json"
        cfg_file.write_text("{}", encoding="utf-8")
        data_dir = tmp / "rexhub_data"
        data_dir.mkdir()
        meta_db = tmp / "meta.db"
        env = os.environ.copy()
        env.update(
            {
                "SNS_META_DB": str(meta_db),
                "REXHUB_DATA_DIR": str(data_dir),
                "SNS_CONFIG": str(cfg_file),
                "PYTHONDONTWRITEBYTECODE": "1",
                "PYTHONHASHSEED": "0",
            }
        )
        if args.force_bench:
            env["REXHUB_FORCE_BENCH"] = "1"
        else:
            env.pop("REXHUB_FORCE_BENCH", None)

        cmd = [str(python_bin), "-B", str(SCRIPT_PATH), "--worker", "--tmpdir", str(tmp)]
        proc = subprocess.run(cmd, cwd=str(API_DIR), env=env, capture_output=True, text=True, timeout=300)
        if proc.stdout:
            print(proc.stdout, end="")
        if proc.returncode != 0:
            print(proc.stderr, file=sys.stderr)
            raise SystemExit(proc.returncode)

        # Confirm isolation never created meta.db (we stubbed settings_store.get_setting),
        # and never touched real server/data/meta.db.
        real_meta = REPO_ROOT / "server" / "data" / "meta.db"
        print(f"Isolation check: tmp SNS_META_DB exists={meta_db.exists()}, real meta.db still present={real_meta.exists()}")


if __name__ == "__main__":
    main()
