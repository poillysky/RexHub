#!/usr/bin/env python3
"""Offline verification of generated contract snapshots and golden vectors."""

from __future__ import annotations

import json
from pathlib import Path

CONTRACT_DIR = Path(__file__).resolve().parents[1]
HTTP_METHODS = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}


def load(name: str):
    p = CONTRACT_DIR / name
    assert p.is_file() and p.stat().st_size > 0, f"missing or empty: {p}"
    data = json.loads(p.read_text(encoding="utf-8"))
    assert data, f"JSON is empty: {name}"
    return data


def main() -> None:
    openapi = load("openapi.json")
    paths = openapi["paths"]
    api_ops = sum(
        1 for p, item in paths.items() if p.startswith("/api") for m in item if m in HTTP_METHODS
    )
    all_ops = sum(1 for _p, item in paths.items() for m in item if m in HTTP_METHODS)
    assert api_ops == 177, f"openapi /api operations = {api_ops}, expected 177"
    assert all_ops == 178, f"openapi total operations = {all_ops}, expected 178"
    assert (openapi.get("components") or {}).get("schemas"), "openapi components.schemas missing"

    manifest = load("routes_manifest.json")
    routes = manifest["routes"]
    assert len(routes) == 178
    keys = {(r["method"], r["path"]) for r in routes}
    assert len(keys) == 178, "duplicate method+path in routes_manifest"
    for r in routes:
        for k in ("method", "path", "operation_id", "tags", "parameters",
                  "request_body_required", "response_200_kind", "response_model_schema"):
            assert k in r, f"manifest route missing {k}: {r['path']}"
        assert r["method"] in {m.upper() for m in HTTP_METHODS}
        assert isinstance(r["request_body_required"], bool)
        assert r["response_200_kind"].startswith(("envelope", "bare_object", "model:", "non_json"))

    mcp = load("mcp_tools.json")
    assert isinstance(mcp, list) and len(mcp) == 23
    names = [t["name"] for t in mcp]
    assert names == sorted(names), "mcp_tools not sorted by name"
    assert len(set(names)) == 23
    for t in mcp:
        assert t.get("description"), f"MCP tool missing description: {t['name']}"
        assert isinstance(t.get("inputSchema"), dict) and "properties" in t["inputSchema"]

    guide = load("mcp_guide_response.json")
    assert guide.get("status") == 200 and guide.get("message") == "ok"
    guide_tools = guide["data"]["tools"]
    assert len(guide_tools) == 23
    assert sorted(t["name"] for t in guide_tools) == names

    pan = load("pan_targets_vectors.json")
    assert len(pan["vectors"]) >= 120
    for v in pan["vectors"]:
        assert set(v["input"]) == {"raw", "source", "folder_cid", "region", "maker_kind"}
        assert isinstance(v["expected"], list) and len(v["expected"]) == 2
        assert all(isinstance(x, str) for x in v["expected"])
    assert len(pan["p115_targets_vectors"]) >= 15
    assert len(pan["p115_maker_targets_vectors"]) >= 15
    sources_covered = {v["input"]["source"] for v in pan["vectors"]}
    for s in ("search", "paste", "boards", "movie", "tv", "maker", "media",
              "warehouse", "makers", "japan_censored", "japan_uncensored", "japan_amateur", "fc2", "china", "western"):
        assert s in sources_covered, f"missing source in pan vectors: {s}"

    cv = load("classify_vectors.json")
    assert len(cv["vectors"]) >= 150
    expected_vals = {v["expected"] for v in cv["vectors"]}
    for rid in ("japan_censored", "japan_uncensored", "japan_amateur", "fc2", "china", "western"):
        assert rid in expected_vals, f"classify missing expected region {rid}"
    assert None in expected_vals
    for v in cv["vectors"]:
        assert set(v["input"]) == {"text", "urls", "kind_hint", "region_hint", "board_fid"}
        if v["input"]["urls"] is not None:
            assert isinstance(v["input"]["urls"], list)
    assert any(v["input"]["board_fid"] for v in cv["vectors"])
    assert any(v["input"]["kind_hint"] for v in cv["vectors"])
    assert any(v["input"]["region_hint"] for v in cv["vectors"])

    corpus = load("classify_bench_corpus.json")
    assert isinstance(corpus, list) and len(corpus) >= 500 and len(set(corpus)) == len(corpus)
    assert all(isinstance(s, str) and s for s in corpus)

    bench = load("python_bench_baseline.json")
    assert bench["classify_maker_kind"]["iterations"] == 10000
    assert bench["clean_forum_zh_title"]["iterations"] == 20000
    assert bench["classify_maker_kind"]["elapsed_ms"] > 0
    assert bench["clean_forum_zh_title"]["elapsed_ms"] > 0

    ft = load("forum_title_vectors.json")
    assert len(ft["vectors"]) >= 120
    for v in ft["vectors"]:
        assert set(v["input"]) == {"raw", "code", "actors", "allow_weak"}
        assert isinstance(v["input"]["allow_weak"], bool)
        assert v["input"]["actors"] is None or isinstance(v["input"]["actors"], list)
        assert isinstance(v["expected"], str)
    assert any(v["input"]["actors"] for v in ft["vectors"])
    assert any(v["input"]["allow_weak"] for v in ft["vectors"])

    sd = load("shortdrama_stream_vectors.json")
    assert len(sd["token_vectors"]) >= 10
    assert len(sd["m3u8_vectors"]) >= 20
    assert len(sd["validate_sub_vectors"]) >= 5
    assert any(t["expected"] is None for t in sd["token_vectors"])
    assert any(t["expected"] is not None for t in sd["token_vectors"])
    for m in sd["m3u8_vectors"]:
        assert isinstance(m["expected"], str) and m["expected"]
        assert isinstance(m["expected_rewrite"], str)

    p115 = load("p115_vectors.json")
    assert len(p115["pickcode"]) >= 30
    assert len(p115["aes_cbc"]) >= 15
    assert sum(1 for v in p115["aes_cbc"] if v["roundtrip_ok"]) >= 10
    assert len(p115["rsa"]) >= 16
    assert any(v["input"]["rand_key_mode"] == "default" for v in p115["rsa"])
    assert any(v["input"]["rand_key_mode"] == "explicit" for v in p115["rsa"])
    assert len(p115["ecdh_token"]) >= 6
    assert len(p115["upload_payload"]) >= 3
    assert all("k_ec" in v["expected_params"] for v in p115["upload_payload"])
    assert len(p115["ecdh_aes_lz4_roundtrip"]) >= 6

    rbac = load("rbac_matrix.json")
    rr = rbac["routes"]
    assert len(rr) == 178
    assert {(r["method"], r["path"]) for r in rr} == keys
    for r in rr:
        assert r["auth"] in ("public", "session", "admin")
        assert r["basis"]
        assert r["source"]["file"].startswith("server/api/app/")
        assert isinstance(r["source"]["line"], int) and r["source"]["line"] > 0
        assert r["rust_crate"].startswith("rexhub-")
    assert rbac["meta"]["counts_by_auth"]["unknown_check_manually"] == 0
    md = (CONTRACT_DIR / "RBAC_MATRIX.md")
    assert md.is_file() and md.stat().st_size > 1000

    summary = {
        "openapi_api_ops": api_ops,
        "openapi_total_ops": all_ops,
        "mcp_tools": len(mcp),
        "pan_resolve_vectors": len(pan["vectors"]),
        "classify_vectors": len(cv["vectors"]),
        "classify_bench_corpus": len(corpus),
        "forum_title_vectors": len(ft["vectors"]),
        "shortdrama_token_vectors": len(sd["token_vectors"]),
        "shortdrama_m3u8_vectors": len(sd["m3u8_vectors"]),
        "p115_vectors": {k: len(p115[k]) for k in ("pickcode", "aes_cbc", "rsa", "ecdh_token", "upload_payload")},
        "rbac_counts": rbac["meta"]["counts_by_auth"],
        "python_bench": {
            "classify_ms": bench["classify_maker_kind"]["elapsed_ms"],
            "clean_ms": bench["clean_forum_zh_title"]["elapsed_ms"],
        },
    }
    print("VERIFY_OK " + json.dumps(summary, ensure_ascii=False, sort_keys=True))


if __name__ == "__main__":
    main()
