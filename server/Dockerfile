# syntax=docker/dockerfile:1
# Single image: web (Next.js 3020) + api (Rust rexhub-server 127.0.0.1:8020)
# Build（构建上下文 = server/）: docker build -t poillysky/rexhub:1.0.12 .
# 生产后端为 Rust 二进制，不运行 Python uvicorn；server/api 仅保留在仓库内作历史参考。

# ─── Web build ─────────────────────────────────────────────
FROM node:22-bookworm-slim AS web-builder
WORKDIR /src
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
# sync-maps.mjs 从 ../maps（即 /maps）复制 code-shapes / sehuatang-forum
COPY maps /maps
ENV NEXT_TELEMETRY_DISABLED=1 \
    NEXT_PUBLIC_API_BASE=/api \
    API_INTERNAL_BASE=http://127.0.0.1:8020
RUN npm run build

# ─── Rust build ────────────────────────────────────────────
# crates 内 include_str! 引用 ../../../maps（即 server/maps）与 rust/contract，
# 因此构建目录层级保持 /src/server/rust 与 /src/server/maps。
FROM rust:1-bookworm AS rust-builder
WORKDIR /src/server/rust
# 不复制 rust-toolchain.toml，让 rustup 使用官方镜像内已安装的默认 stable 工具链，
# 避免 channel="stable" 触发二次工具链下载；Cargo.toml rust-version=1.100 会兜底版本检查。
COPY maps /src/server/maps
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/crates ./crates
COPY rust/contract ./contract
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/server/rust/target \
    cargo build --release --locked -p rexhub-server && \
    cp target/release/rexhub-server /usr/local/bin/rexhub-server

# ─── Runtime (Rust binary + Node + supervisord) ─────────────
FROM debian:bookworm-slim

ENV NODE_ENV=production \
    NEXT_TELEMETRY_DISABLED=1 \
    NEXT_PUBLIC_API_BASE=/api \
    API_INTERNAL_BASE=http://127.0.0.1:8020 \
    WEB_PORT=3020 \
    REXHUB_BIND_ADDR=127.0.0.1:8020 \
    SNS_META_DB=/app/data/meta.db \
    RUST_LOG=info

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl gnupg supervisor \
      libvips42 tzdata \
    && curl -fsSL https://deb.nodesource.com/setup_22.x | bash - \
    && apt-get install -y --no-install-recommends nodejs \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# /app 即 Rust AppPaths::from_env() 识别的部署根（/app/config/app.json 存在 -> root=/app）
COPY maps /app/maps
COPY config /app/config
COPY web/src/config /app/web/src/config
COPY --from=rust-builder /usr/local/bin/rexhub-server /usr/local/bin/rexhub-server
RUN mkdir -p /app/data /app/backups

COPY --from=web-builder /src/public /app/web/public
COPY --from=web-builder /src/.next/standalone /app/web/
COPY --from=web-builder /src/.next/static /app/web/.next/static

COPY docker/supervisord.conf /etc/supervisor/supervisord.conf
COPY docker/entrypoint.sh /entrypoint.sh
COPY docker/healthcheck.sh /healthcheck.sh
RUN chmod +x /entrypoint.sh /healthcheck.sh

EXPOSE 3020
VOLUME ["/app/data"]

HEALTHCHECK --interval=30s --timeout=8s --start-period=60s --retries=3 \
  CMD /healthcheck.sh

ENTRYPOINT ["/entrypoint.sh"]
CMD ["supervisord", "-n", "-c", "/etc/supervisor/supervisord.conf"]
