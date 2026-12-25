#!/usr/bin/env bash
# 本地一键启动：API（8020）+ PWA Web（3020）。Ctrl+C 同时退出。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
API_PORT="${API_PORT:-8020}"
WEB_PORT="${WEB_PORT:-3020}"

# Node 装在 ~/.local/node（未进系统 PATH 时也能跑）
if ! command -v node >/dev/null 2>&1; then
  export PATH="$HOME/.local/node/bin:$PATH"
fi

if [ ! -d "$ROOT/web/node_modules" ]; then
  echo "缺少 web/node_modules，请先执行：cd web && npm install"
  exit 1
fi

cleanup() {
  trap - INT TERM EXIT
  kill 0
}
trap cleanup INT TERM EXIT

echo "API(Rust) -> http://127.0.0.1:${API_PORT}"
echo "Web       -> http://0.0.0.0:${WEB_PORT}"

(
  cd "$ROOT/rust"
  cargo build -p rexhub-server --locked
  TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/rust/target}"
  REXHUB_APP_ROOT="$ROOT" REXHUB_BIND_ADDR="127.0.0.1:${API_PORT}" \
    "$TARGET_DIR/debug/rexhub-server"
) &

(cd "$ROOT/web" && API_INTERNAL_BASE="http://127.0.0.1:${API_PORT}" \
  npm run dev) &

wait
