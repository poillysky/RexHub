#!/usr/bin/env python3
"""Run full Python-reference vs Rust-binary contract differential comparison.

- Main matrix runs non-session-destructive routes with live admin/user sessions.
- Session-destructive auth routes run on isolated fresh instance pairs so they cannot
  revoke tokens / delete admins for unrelated routes.
- Rust process runs under macOS `sandbox-exec` loopback-only network sandbox.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any, Callable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract_harness as ch  # noqa: E402

ISOLATED_AUTH_ROUTES: set[tuple[str, str]] = {
    ("POST", "/api/auth/logout"),
    ("POST", "/api/auth/password"),
    ("DELETE", "/api/auth/users/{user_id}"),
    ("PUT", "/api/auth/users/{user_id}/role"),
    ("POST", "/api/auth/users/{user_id}/sessions/revoke"),
    ("POST", "/api/auth/users/{user_id}/password"),
    ("POST", "/api/auth/users"),
}

ASYNC_SNAPSHOT_ROUTES: set[tuple[str, str]] = {
    ("POST", "/api/pan/extract/start"),
    ("POST", "/api/pan/extract/stop"),
}

NET_MARKERS = (
    "HTTPSConnectionPool(",
    "Max retries exceeded",
    "error sending request",
    "All connection attempts failed",
    "Network is unreachable",
    "sandbox blocked",
)

URL_RE = re.compile(r"\(Caused by .*$")


def norm_net_text(s: str) -> str:
    if "HTTPSConnectionPool(" in s:
        # Preserve Chinese prefix before the host/exception details
        idx = s.index("HTTPSConnectionPool(")
        prefix = URL_RE.sub("", s[:idx]).rstrip()
        return prefix + "<NET_ERR>"
    if "error sending request" in s or "Max retries exceeded" in s or "All connection attempts failed" in s:
        s2 = re.sub(r"\s*for url \(https?://[^)]*\)", "", s)
        idx = s2.index("error sending request") if "error sending request" in s2 else 0
        prefix = re.sub(r"网络请求失败[:：]\s*$", "", s2[:idx]).rstrip()
        return prefix + "<NET_ERR>"
    if "sandbox blocked" in s:
        return re.sub(r"sandbox blocked.*$", "<NET_ERR>", s)
    if s.startswith("无法连接 TMDB"):
        return "无法连接 TMDB:<NET_ERR>"
    return s


def normalize_net_deep(v: Any) -> Any:
    if isinstance(v, dict):
        return {k: normalize_net_deep(x) for k, x in v.items()}
    if isinstance(v, list):
        return [normalize_net_deep(x) for x in v]
    if isinstance(v, str):
        if any(m in v for m in NET_MARKERS) or v.startswith("无法连接 TMDB"):
            return norm_net_text(v)
    return v


def path_template_matches(template: str, url_path: str) -> bool:
    pure = url_path.split("?", 1)[0]
    regex = "^" + re.sub(r"\{[^}]+\}", "[^/]+", template) + "$"
    return re.match(regex, pure) is not None


def make_pair_factory(base: Path, manifest: Path, rust_bin: Path, settings: dict[str, Any]):
    spec_template_db = base / "template.db"
    ch.create_seeded_db(spec_template_db, settings)
    rs_template_db = base / "template_rs.db"
    shutil.copy2(spec_template_db, rs_template_db)
    repo_server = Path("/Volumes/vol1T/project/RexHub/server")
    counter = [0]

    def run_with_pair(label: str, fn: Callable[[ch.SandboxInstance, ch.SandboxInstance], Any]) -> Any:
        counter[0] += 1
        sub = base / f"{label}-{counter[0]}"
        sub.mkdir(parents=True, exist_ok=True)
        pyroot = ch.prepare_python_tree(sub / "pyroot")
        rsroot = sub / "rsroot"
        rsroot.mkdir(parents=True, exist_ok=True)
        for s in ("maps", "config"):
            shutil.copytree(repo_server / s, rsroot / s, dirs_exist_ok=True)
        (rsroot / "data").mkdir(parents=True, exist_ok=True)
        db_py = sub / "py.db"
        db_rs = sub / "rs.db"
        shutil.copy2(spec_template_db, db_py)
        shutil.copy2(rs_template_db, db_rs)

        inst_py = ch.SandboxInstance("python", pyroot, db_py, ch.make_free_port())
        inst_rs = ch.SandboxInstance(
            "rust", rsroot, db_rs, ch.make_free_port(),
            rust_bin=rust_bin,
            extra_env={"REXHUB_APP_ROOT": str(rsroot), "RUST_LOG": "warn"},
        )
        inst_py.start()
        inst_rs.start()
        try:
            return fn(inst_py, inst_rs)
        finally:
            inst_py.stop()
            inst_rs.stop()

    return run_with_pair


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust-bin", required=True)
    ap.add_argument("--manifest", default=str(Path(__file__).resolve().parents[1] / "contract" / "routes_manifest.json"))
    ap.add_argument("--roles", default="anon,user,admin")
    ap.add_argument("--timeout", type=float, default=8.0)
    ap.add_argument("--report", default="/tmp/rexhub-contract-diffs.json")
    args = ap.parse_args()

    base = Path(tempfile.mkdtemp(prefix="rexhub-full-diff-"))
    print(f"workspace: {base}", flush=True)
    manifest = ch.load_manifest(Path(args.manifest))
    spec = json.loads((Path(args.manifest).parent / "openapi.json").read_text(encoding="utf-8"))
    intentional = json.loads((Path(args.manifest).parent / "intentional_differences.json").read_text(encoding="utf-8"))["entries"]

    mock = ch.MockUpstream()
    try:
        settings = ch.seed_settings(mock)
        run_with_pair = make_pair_factory(base, Path(args.manifest), Path(args.rust_bin).resolve(), settings)
        roles = tuple(r.strip() for r in args.roles.split(",") if r.strip())

        main_manifest = [
            x for x in manifest
            if (x["method"].upper(), x["path"]) not in ISOLATED_AUTH_ROUTES
            and (x["method"].upper(), x["path"]) not in ASYNC_SNAPSHOT_ROUTES
        ]
        diffs: list[dict[str, Any]] = []
        isolated_count = 0

        def run_matrix_on(py_inst, rs_inst, entries):
            nonlocal diffs
            d = ch.run_route_matrix(py_inst, rs_inst, entries, spec, roles=roles, timeout=args.timeout)
            diffs.extend(d)

        run_with_pair("main-matrix", run_matrix_on_main_factory(main_manifest, spec, roles, args.timeout, diffs))

        # Each session-destructive route gets fresh instance pairs (one per role)
        op_lookup = {}
        for p, ops in spec.get("paths", {}).items():
            for m, op in ops.items():
                op_lookup[(m.upper(), p)] = op
        schemas = spec.get("components", {}).get("schemas", {})

        def resolve_ref(v):
            if isinstance(v, dict) and "$ref" in v:
                return schemas.get(v["$ref"].split("/")[-1], v)
            if isinstance(v, dict):
                return {k: resolve_ref(x) for k, x in v.items()}
            if isinstance(v, list):
                return [resolve_ref(x) for x in v]
            return v

        for method, path in sorted(ISOLATED_AUTH_ROUTES):
            if not any(x["method"].upper() == method and x["path"] == path for x in manifest):
                continue
            op = op_lookup.get((method, path), {})
            url_path = ch.build_path_and_query(op, path)
            raw_body = ch.body_for_operation(resolve_ref(op))
            body = None if method not in ("POST", "PUT", "PATCH", "DELETE") else raw_body
            for role in roles:
                def one_role(py_inst, rs_inst, method=method, url_path=url_path, body=body, role=role):
                    hdrs: dict[str, str] = {}
                    if role == "user":
                        hdrs["Authorization"] = "Bearer test-user-token"
                    elif role == "admin":
                        hdrs["Authorization"] = "Bearer test-admin-token"
                    if body is not None and not (isinstance(body, bytes) and not body):
                        hdrs["Content-Type"] = "application/json"
                    send_body = None if (isinstance(body, bytes) and not body) else body
                    s1, h1, b1 = ch.http_request(py_inst.base_url, method, url_path, headers=hdrs, body=send_body, timeout=args.timeout)
                    s2, h2, b2 = ch.http_request(rs_inst.base_url, method, url_path, headers=hdrs, body=send_body, timeout=args.timeout)
                    b1n = ch.normalize_instance_body(b1, h1.get("content-type", ""), py_inst, True)
                    b2n = ch.normalize_instance_body(b2, h2.get("content-type", ""), rs_inst, True)
                    if s1 != s2 or ch.selected_headers(h1) != ch.selected_headers(h2) or b1n != b2n:
                        diffs.append({"method": method, "path": url_path, "role": role, "python": {"status": s1, "headers": ch.selected_headers(h1), "body": b1n}, "rust": {"status": s2, "headers": ch.selected_headers(h2), "body": b2n}})
                run_with_pair(f"auth-{method}-{path.strip('/').replace('/','_')}", one_role)
                isolated_count += 1

        extra_cases = [
            ("GET", "/health", "anon"),
            ("GET", "/api/resources/search?keyword=test&p=1&ps=5", "admin"),
            ("GET", "/api/shortdrama/settings", "admin"),
            ("GET", "/api/shortdrama/sites", "admin"),
            ("GET", "/api/shortdrama/search?q=test", "admin"),
            ("GET", "/api/shortdrama/search?q=test", "user"),
            ("GET", "/api/shortdrama/search", "admin"),
            ("GET", "/api/mcp/guide", "user"),
            ("GET", "/api/search/scope?page=101&keyword=test", "admin"),
            ("GET", "/api/search/scope?page_size=101&keyword=test", "admin"),
            ("GET", "/api/nonexistent-contract-probe", "admin"),
            ("GET", "/api/nonexistent-contract-probe", "anon"),
            ("POST", "/api/auth/login", "anon"),
        ]

        def run_extra(py_inst, rs_inst):
            nonlocal diffs
            for method, p, role in extra_cases:
                hdrs: dict[str, str] = {}
                if role == "user":
                    hdrs["Authorization"] = "Bearer test-user-token"
                elif role == "admin":
                    hdrs["Authorization"] = "Bearer test-admin-token"
                body_val = {} if method == "POST" else None
                if body_val is not None:
                    hdrs["Content-Type"] = "application/json"
                s1, h1, b1 = ch.http_request(py_inst.base_url, method, p, headers=hdrs, body=body_val, timeout=args.timeout)
                s2, h2, b2 = ch.http_request(rs_inst.base_url, method, p, headers=hdrs, body=body_val, timeout=args.timeout)
                b1n = ch.normalize_instance_body(b1, h1.get("content-type", ""), py_inst, True)
                b2n = ch.normalize_instance_body(b2, h2.get("content-type", ""), rs_inst, True)
                if s1 != s2 or ch.selected_headers(h1) != ch.selected_headers(h2) or b1n != b2n:
                    diffs.append({"method": method, "path": p, "role": role, "python": {"status": s1, "headers": ch.selected_headers(h1), "body": b1n}, "rust": {"status": s2, "headers": ch.selected_headers(h2), "body": b2n}})

        run_with_pair("extra-probes", run_extra)

        # Async background scan start/stop snapshots are timing-dependent (background thread
        # progresses while response serializes). Verify deterministic HTTP 200 + schema shape on both.
        extract_async_diffs = []

        def run_extract_async(py_inst, rs_inst):
            hdrs = {"Authorization": "Bearer test-admin-token", "Content-Type": "application/json"}
            for path in ("/api/pan/extract/start", "/api/pan/extract/stop"):
                py_results, rs_results = {}, {}
                for label, inst in (("python", py_inst), ("rust", rs_inst)):
                    st, _, raw = ch.http_request(inst.base_url, "POST", path, headers=hdrs, body={}, timeout=15)
                    ok_shape = False
                    try:
                        v = json.loads(raw)
                        ok_shape = isinstance(v, dict) and isinstance(v.get("items"), list) and isinstance(v.get("counts"), dict)
                    except Exception:
                        pass
                    if label == "python":
                        py_results = {"status": st, "ok_shape": ok_shape}
                    else:
                        rs_results = {"status": st, "ok_shape": ok_shape}
                if py_results != rs_results or py_results.get("status") != 200 or not py_results.get("ok_shape"):
                    extract_async_diffs.append({
                        "method": "POST", "path": path, "role": "schema",
                        "python": {"status": py_results.get("status"), "headers": {}, "body": py_results},
                        "rust": {"status": rs_results.get("status"), "headers": {}, "body": rs_results},
                    })

        run_with_pair("extract-async-schema", run_extract_async)
        diffs.extend(extract_async_diffs)

        # Apply sandbox network error tail normalization before classification and re-filter equal entries
        for d in diffs:
            d["python"]["body"] = normalize_net_deep(d["python"]["body"])
            d["rust"]["body"] = normalize_net_deep(d["rust"]["body"])
        diffs = [
            d for d in diffs
            if d["python"]["status"] != d["rust"]["status"]
            or d["python"]["headers"] != d["rust"]["headers"]
            or d["python"]["body"] != d["rust"]["body"]
        ]

        unclassified: list[dict[str, Any]] = []
        whitelisted: list[dict[str, Any]] = []
        for d in diffs:
            p_status, r_status = d["python"]["status"], d["rust"]["status"]
            p_body, r_body = d["python"]["body"], d["rust"]["body"]
            # Explicit verified custom 404 vs Python MCP mount catch-all
            if (
                r_status == 404 and r_body == {"detail": "Not Found"}
                and (
                    (p_status == 401 and isinstance(p_body, dict) and str(p_body.get("detail", "")).startswith("MCP 未授权"))
                    or (p_status == 404 and p_body in ({"body_text": "Not Found"}, {"detail": "Not Found"}))
                )
            ):
                d["whitelist_ids"] = ["api-unmatched-mcp-mount-catchall"]
                whitelisted.append(d)
                continue
            matched = [
                e["id"] for e in intentional
                if e["paths"] and any(path_template_matches(t, d["path"]) for t in e["paths"])
                and d["method"] == "GET"  # Phase 0 HTTP 差异均为 GET 参数上限
            ]
            if matched:
                d["whitelist_ids"] = matched
                whitelisted.append(d)
            else:
                unclassified.append(d)

        status_pairs: dict[str, int] = {}
        for d in unclassified:
            k = f"py={d['python']['status']} rust={d['rust']['status']}"
            status_pairs[k] = status_pairs.get(k, 0) + 1

        report = {
            "workspace": str(base),
            "isolated_auth_cases": isolated_count,
            "total_diffs": len(diffs),
            "whitelisted_diffs": len(whitelisted),
            "unclassified_diffs": len(unclassified),
            "status_pairs": status_pairs,
            "diffs": unclassified,
            "whitelisted": whitelisted,
        }
        Path(args.report).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"total diffs={len(diffs)} whitelisted={len(whitelisted)} unclassified={len(unclassified)}")
        print("status pairs:", json.dumps(status_pairs, sort_keys=True))
        print(f"full report: {args.report}")
        for d in unclassified[:20]:
            print("DIFF", d["role"], d["method"], d["path"])
            print("  py  ", d["python"]["status"], json.dumps(d["python"]["body"], ensure_ascii=False)[:240])
            print("  rust", d["rust"]["status"], json.dumps(d["rust"]["body"], ensure_ascii=False)[:240])
        return 0 if not unclassified else 1
    finally:
        mock.close()


def run_matrix_on_main_factory(entries, spec, roles, timeout, out_list):
    def _run(py_inst, rs_inst):
        out_list.extend(ch.run_route_matrix(py_inst, rs_inst, entries, spec, roles=roles, timeout=timeout))
    return _run


if __name__ == "__main__":
    raise SystemExit(main())
