#!/usr/bin/env python3
"""Low-frequency, strictly read-only live 115 verification for the Rust server.

Safety rules:
- Cookie is read from local real `server/data/meta.db` in SQLite read-only mode and NEVER printed.
- Only three HTTP GET endpoints are issued serially with >=1.0s spacing:
  `/api/pan/account`, `/api/pan/list?cid=0&limit=10`, `/api/pan/cloud?page=1&page_size=10`.
- Zero write endpoints are ever called; background extract worker is disabled.
- Output contains ONLY HTTP status, envelope status, field keys and counts (no filenames,
  no URLs with tokens, no cookies).
"""

from __future__ import annotations

import argparse
import json
import shutil
import sqlite3
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract_harness as ch  # noqa: E402

REAL_DB = Path("/Volumes/vol1T/project/RexHub/server/data/meta.db")


def summarize_body(raw: bytes) -> dict:
    try:
        body = json.loads(raw.decode("utf-8"))
    except Exception:
        return {"parse_error": True, "len": len(raw)}
    if not isinstance(body, dict):
        return {"type": type(body).__name__}
    out = {"top_keys": sorted(body.keys())}
    for k in ("status", "message", "detail"):
        if k in body and isinstance(body[k], (int, str)):
            out[k] = body[k] if k != "detail" else "<omitted_detail>"
    data = body.get("data", body)
    if isinstance(data, dict):
        out["data_keys"] = sorted(data.keys())[:30]
        for ck in ("count", "total", "total_count", "space", "quota"):
            v = data.get(ck)
            if isinstance(v, (int, float, dict)):
                out[f"data.{ck}"] = v if not isinstance(v, dict) else sorted(v.keys())[:10]
        for lk in ("list", "items", "files", "tasks", "data"):
            if isinstance(data.get(lk), list):
                out[f"data.{lk}_len"] = len(data[lk])
                if data[lk] and isinstance(data[lk][0], dict):
                    out[f"data.{lk}[0]_keys"] = sorted(data[lk][0].keys())[:20]
    elif isinstance(data, list):
        out["data_list_len"] = len(data)
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust-bin", required=True)
    args = ap.parse_args()

    ro = sqlite3.connect(f"file:{REAL_DB}?mode=ro", uri=True)
    row = ro.execute("SELECT value_json FROM app_settings WHERE key='p115'").fetchone()
    ro.close()
    if not row:
        print("no p115 settings in local meta.db; skipping live test")
        return 2
    p115_cfg = json.loads(row[0])
    cookie = str(p115_cfg.get("cookie") or "").strip()
    if len(cookie) < 10:
        print("p115 cookie empty in local meta.db; skipping live test")
        return 2
    print(f"p115 cookie present (length={len(cookie)}); starting isolated read-only instance")

    base = Path(tempfile.mkdtemp(prefix="rexhub-115-ro-"))
    mock = ch.MockUpstream()
    try:
        settings = ch.seed_settings(mock)
        settings["p115"] = p115_cfg  # real cookie for read-only verification
        db = base / "meta.db"
        ch.create_seeded_db(db, settings)
        rsroot = base / "rsroot"
        rsroot.mkdir(parents=True, exist_ok=True)
        for sub in ("maps", "config"):
            shutil.copytree(Path("/Volumes/vol1T/project/RexHub/server") / sub, rsroot / sub, dirs_exist_ok=True)
        inst = ch.SandboxInstance(
            "rust", rsroot, db, ch.make_free_port(),
            rust_bin=Path(args.rust_bin).resolve(),
            extra_env={
                "REXHUB_APP_ROOT": str(rsroot),
                "REXHUB_DISABLE_SANDBOX_EXEC": "1",  # bypass loopback-only sandbox for HTTPS to real 115
                "REXHUB_LIVE_UPSTREAM": "1",
                "REXHUB_DISABLE_PAN_WORKER": "1",
                "RUST_LOG": "warn",
            },
        )
        inst.start()
        results = {}
        try:
            paths = [
                "/api/pan/account",
                "/api/pan/list?cid=0&offset=0&limit=10",
                "/api/pan/cloud?stat=0&page=1&page_size=10",
            ]
            hdrs = {"Authorization": "Bearer test-admin-token"}
            for i, p in enumerate(paths):
                if i > 0:
                    time.sleep(1.2)
                t0 = time.perf_counter()
                st, h, raw = ch.http_request(inst.base_url, "GET", p, headers=hdrs, timeout=25)
                dt_ms = int((time.perf_counter() - t0) * 1000)
                results[p] = {"http_status": st, "elapsed_ms": dt_ms, "summary": summarize_body(raw)}
                print(f"GET {p} -> http={st} ms={dt_ms} summary={json.dumps(results[p]['summary'], ensure_ascii=False)[:400]}")
            out = base / "live_115_readonly.json"
            out.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")
            print(f"saved summary (no secrets/filenames): {out}")
            ok_all = all(v["http_status"] == 200 for v in results.values())
            return 0 if ok_all else 1
        finally:
            inst.stop()
    finally:
        mock.close()


if __name__ == "__main__":
    raise SystemExit(main())
