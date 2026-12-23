#!/bin/sh
set -e
mkdir -p /app/data

# 刮削并发会吃大量 FD；默认 1024 易触发
# "unable to open database file" / Errno 24 Too many open files
if command -v ulimit >/dev/null 2>&1; then
  ulimit -n 65535 2>/dev/null || ulimit -n 1048576 2>/dev/null || true
fi

if [ "$#" -eq 0 ] || [ "$1" = "supervisord" ]; then
  exec supervisord -n -c /etc/supervisor/supervisord.conf
fi

exec "$@"
