#!/usr/bin/env python3
"""Read-only PostgreSQL comparison between Python reference and Rust backend.

- Reads DSNs from local `server/data/meta.db` in read-only mode (never prints secrets).
- Seeds two identical temporary SQLite DBs with resource_db/bitmagnet_db settings.
- Forces `default_transaction_read_only=on` and `PGOPTIONS` for connections.
- Installs socket guard allowing ONLY 127.0.0.1 and the specific PG host IP.
- Sends only GET requests with small page sizes.
"""

from __future__ import annotations

import argparse
import json
import shutil
import socket
import sqlite3
import sys
import tempfile
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract_harness as ch  # noqa: E402

REAL_DB = Path("/Volumes/vol1T/project/RexHub/server/data/meta.db")


def with_readonly_options(dsn: str) -> str:
    if not dsn:
        return dsn
    sep = "&" if "?" in dsn else "?"
    return f"{dsn}{sep}options={urllib.parse.quote('-c default_transaction_read_only=on -c statement_timeout=8000')}"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust-bin", required=True)
    args = ap.parse_args()

    ro = sqlite3.connect(f"file:{REAL_DB}?mode=ro", uri=True)
    raw_settings: dict[str, dict] = {}
    for key in ("resource_db", "bitmagnet_db"):
        row = ro.execute("SELECT value_json FROM app_settings WHERE key=?", (key,)).fetchone()
        if row:
            raw_settings[key] = json.loads(row[0])
    ro.close()
    for k, v in raw_settings.items():
        dsn = v.get("dsn") or ""
        p = urllib.parse.urlparse(dsn)
        print(f"{k}: host={p.hostname} port={p.port} db={p.path.lstrip('/')}")

    base = Path(tempfile.mkdtemp(prefix="rexhub-pg-readonly-"))
    mock = ch.MockUpstream()
    try:
        settings = ch.seed_settings(mock)
        for k, v in raw_settings.items():
            dsn = v.get("dsn") or ""
            enabled = bool(dsn)
            v2 = dict(v)
            if dsn:
                v2["dsn"] = with_readonly_options(dsn)
            v2["enabled"] = enabled
            settings[k] = v2

        db_py = base / "py.db"
        ch.create_seeded_db(db_py, settings)
        db_rs = base / "rs.db"
        shutil.copy2(db_py, db_rs)

        # Allow only loopback and the configured PG server IP (never 115/AVDB/etc.)
        pg_ips = set()
        for v in raw_settings.values():
            u = urllib.parse.urlparse(v.get("dsn") or "")
            if u.hostname:
                for info in socket.getaddrinfo(u.hostname, u.port or 5432, type=socket.SOCK_STREAM):
                    pg_ips.add(str(info[4][0]))
        allow_ips = ",".join(sorted({"127.0.0.1", "::1"} | pg_ips))
        print("sandbox allowed IPs:", allow_ips)

        pyroot = ch.prepare_python_tree(base / "pyroot")
        extra_py = {
            "PGOPTIONS": "-c default_transaction_read_only=on -c statement_timeout=8000",
            "REXHUB_DATA_DIR": str(pyroot / "data" / "rexhub"),
        }
        inst_py = ch.SandboxInstance("python", pyroot, db_py, ch.make_free_port(), allow_ips=allow_ips, extra_env=extra_py)

        rsroot = base / "rsroot"
        rsroot.mkdir(parents=True)
        # Symlink read-only maps for Rust
        for sub in ("maps", "config"):
            shutil.copytree(Path("/Volumes/vol1T/project/RexHub/server") / sub, rsroot / sub, dirs_exist_ok=True)
        pg_ports = sorted({str(urllib.parse.urlparse(v.get("dsn") or "").port or 5432) for v in raw_settings.values() if v.get("dsn")})
        extra_rs = {"REXHUB_APP_ROOT": str(rsroot), "REXHUB_SB_ALLOW_PORTS": ",".join(pg_ports)}
        inst_rs = ch.SandboxInstance("rust", rsroot, db_rs, ch.make_free_port(), allow_ips=allow_ips, rust_bin=Path(args.rust_bin), extra_env=extra_rs)
        inst_py.start()
        inst_rs.start()
        try:
            paths = [
                "/api/browse?p=1&ps=5&withTotalCount=0",
                "/api/browse?p=2&ps=5&withTotalCount=0",
                "/api/resources/search?keyword=ABC&p=1&ps=5",
                "/api/resources/search?keyword=SSIS-001&p=1&ps=5",
                "/api/prefix?prefix=SSIS",
                "/api/magnet/search?keyword=abc&page=1",
                "/api/resources/search?keyword=SSIS-001&p=1&ps=5&sortType=relevance&matchMode=smart",
                "/api/resources/search?keyword=%E4%B8%AD%E5%AD%97%E5%B9%95&p=1&ps=5",
                "/api/resources/search?keyword=SSIS&p=1&ps=5&region=japan_censored",
                "/api/resources/search?keyword=SSIS-001&p=1&ps=5&sortType=size",
                "/api/browse?p=1&ps=5&keyword=SSIS&withTotalCount=0",
                "/api/magnet/search?keyword=abc&page=1&sortType=date",
            ]
            # Discover real hash from first page to compare detail
            try:
                st, h, raw = ch.http_request(inst_py.base_url, "GET", "/api/browse?p=1&ps=3&withTotalCount=0", headers={"Authorization": "Bearer test-admin-token"}, timeout=30)
                body = json.loads(raw)
                data = body.get("data") or body
                items = data.get("resources") or data.get("items") or []
                if items and items[0].get("hash"):
                    paths.append("/api/resources/" + str(items[0]["hash"]))
            except Exception as e:  # noqa: BLE001
                print("hash discovery note:", e, flush=True)
            try:
                st, _, raw = ch.http_request(inst_py.base_url, "GET", "/api/magnet/search?keyword=abc&page=1", headers={"Authorization": "Bearer test-admin-token"}, timeout=30)
                b = json.loads(raw)
                data = b.get("data") or b
                items = data.get("items") or data.get("resources") or []
                if items:
                    ih = items[0].get("infohash") or items[0].get("infoHash") or items[0].get("hash")
                    if ih:
                        paths.append("/api/magnet/detail?hash=" + str(ih))
            except Exception as e:  # noqa: BLE001
                print("bm hash discovery note:", e, flush=True)

            ok_count = 0
            diffs = []
            for p in paths:
                import time

                def fetch_side(inst):
                    t0 = time.perf_counter()
                    try:
                        s, h, b = ch.http_request(inst.base_url, "GET", p, headers={"Authorization": "Bearer test-admin-token"}, timeout=45)
                        return s, h, b, int((time.perf_counter() - t0) * 1000)
                    except Exception as exc:  # noqa: BLE001
                        return -1, {}, str(exc).encode(), int((time.perf_counter() - t0) * 1000)

                s1, h1, b1, m1 = fetch_side(inst_py)
                s2, h2, b2, m2 = fetch_side(inst_rs)
                c1 = ch.canonical_body(b1, h1.get("content-type", ""), True)
                c2 = ch.canonical_body(b2, h2.get("content-type", ""), True)
                if s1 == s2 and c1 == c2 and s1 > 0:
                    ok_count += 1
                    print(f"MATCH {p}: status={s1} py={m1}ms rust={m2}ms", flush=True)
                else:
                    print(f"DIFF  {p}: status py={s1}({m1}ms) rust={s2}({m2}ms)", flush=True)
                    diffs.append({"path": p, "py_status": s1, "rust_status": s2, "python": c1, "rust": c2})
            (base / "pg_diffs.json").write_text(json.dumps(diffs, ensure_ascii=False, indent=2), encoding="utf-8")
            print(f"PG read-only matched {ok_count}/{len(paths)}; diffs file: {base / 'pg_diffs.json'}")
            if diffs:
                raise SystemExit(1)
        finally:
            inst_py.stop()
            inst_rs.stop()
    finally:
        mock.close()


if __name__ == "__main__":
    main()
