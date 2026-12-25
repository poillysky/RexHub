#!/usr/bin/env python3
"""重置本地账号密码 / 列出账号（直连 data/meta.db）。

用法（在 server/ 下）：
    .venv/bin/python scripts/reset_password.py --list
    .venv/bin/python scripts/reset_password.py poilly 'NewPass1234'
    .venv/bin/python scripts/reset_password.py poilly 'NewPass1234' --admin
    .venv/bin/python scripts/reset_password.py poilly --unlock   # 只吊销该用户全部会话

说明：
  - 直接写库，不经过 HTTP，因此不受登录限流影响。
  - 重置后该用户所有旧会话一并吊销，强制用新密码重新登录。
  - 密码规则与后端一致：8–128 位、UTF-8 不超过 72 字节。
  - 依赖 bcrypt（server/.venv 已包含）；元库默认 server/data/meta.db，可用 SNS_META_DB 覆盖。
"""

from __future__ import annotations

import argparse
import os
import sqlite3
import sys
from pathlib import Path

# 与 Rust 后端 bcrypt::DEFAULT_COST 保持一致
BCRYPT_ROUNDS = 12


def meta_db_path() -> Path:
    raw = (os.environ.get("SNS_META_DB") or "").strip()
    if raw:
        return Path(raw).expanduser()
    return Path(__file__).resolve().parents[1] / "data" / "meta.db"


def connect() -> sqlite3.Connection:
    path = meta_db_path()
    if not path.is_file():
        raise SystemExit(f"元库不存在：{path}")
    conn = sqlite3.connect(path)
    conn.row_factory = sqlite3.Row
    return conn


def validate_password(password: str) -> str | None:
    if len(password) < 8 or len(password) > 128:
        return "密码须为 8–128 位"
    # bcrypt 只使用前 72 字节，超出部分会被静默忽略，直接拒绝更安全
    if len(password.encode("utf-8")) > 72:
        return "密码过长：最多 72 字节（中文约 24 个字符）"
    return None


def hash_password(password: str) -> str:
    import bcrypt

    return bcrypt.hashpw(
        password.encode("utf-8"), bcrypt.gensalt(rounds=BCRYPT_ROUNDS)
    ).decode("ascii")


def cmd_list() -> int:
    conn = connect()
    try:
        rows = conn.execute(
            "SELECT id, username, is_admin, created_at FROM users "
            "ORDER BY is_admin DESC, id ASC"
        ).fetchall()
    finally:
        conn.close()
    if not rows:
        print("（无账号）")
        return 0
    print(f"{'id':>4}  {'username':<24} {'admin':<6} created_at")
    for u in rows:
        print(
            f"{int(u['id']):>4}  {u['username']:<24} "
            f"{'yes' if u['is_admin'] else 'no':<6} {u['created_at'] or ''}"
        )
    return 0


def cmd_reset(username: str, password: str | None, make_admin: bool | None) -> int:
    conn = connect()
    try:
        row = conn.execute(
            "SELECT id, is_admin FROM users WHERE LOWER(username) = LOWER(?)",
            (username.strip(),),
        ).fetchone()
        if not row:
            print(f"账号不存在：{username}", file=sys.stderr)
            return 1

        uid = int(row["id"])
        if password is not None:
            err = validate_password(password)
            if err:
                print(err, file=sys.stderr)
                return 1
            conn.execute(
                "UPDATE users SET password_hash = ? WHERE id = ?",
                (hash_password(password), uid),
            )
            conn.execute(
                "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP "
                "WHERE user_id = ? AND revoked_at IS NULL",
                (uid,),
            )
            conn.execute("DELETE FROM api_tokens WHERE user_id = ?", (uid,))
            conn.commit()
            print(f"已重置密码：{username} (id={uid})")

        if make_admin is not None:
            if int(row["is_admin"] or 0) == 1 and not make_admin:
                count = conn.execute(
                    "SELECT COUNT(*) AS c FROM users WHERE is_admin = 1"
                ).fetchone()
                if int(count["c"] or 0) <= 1:
                    print("不能取消最后一个管理员", file=sys.stderr)
                    return 1
            conn.execute(
                "UPDATE users SET is_admin = ? WHERE id = ?",
                (1 if make_admin else 0, uid),
            )
            conn.commit()
            print(f"角色已更新：{username} -> {'管理员' if make_admin else '普通用户'}")

        cur = conn.execute(
            "UPDATE sessions SET revoked_at = CURRENT_TIMESTAMP "
            "WHERE user_id = ? AND revoked_at IS NULL",
            (uid,),
        )
        conn.commit()
        print(f"已吊销会话：{cur.rowcount} 条")
        return 0
    finally:
        conn.close()


def main() -> int:
    ap = argparse.ArgumentParser(description="RexHub 账号密码重置 / 列表")
    ap.add_argument("username", nargs="?", help="目标账号用户名")
    ap.add_argument("password", nargs="?", help="新密码（8–128 位）")
    ap.add_argument("--list", "-l", action="store_true", help="列出所有账号")
    ap.add_argument("--admin", action="store_true", help="同时设为管理员")
    ap.add_argument("--no-admin", action="store_true", help="同时取消管理员")
    ap.add_argument("--unlock", action="store_true", help="只吊销会话，不改密码")
    args = ap.parse_args()

    if args.list or not args.username:
        return cmd_list()

    if args.admin and args.no_admin:
        print("--admin 与 --no-admin 不能同时使用", file=sys.stderr)
        return 1

    password = None if args.unlock else args.password
    if not args.unlock and not password:
        print("需要提供新密码，或用 --unlock 只吊销会话", file=sys.stderr)
        return 1

    make_admin = True if args.admin else (False if args.no_admin else None)
    return cmd_reset(args.username, password, make_admin)


if __name__ == "__main__":
    raise SystemExit(main())
