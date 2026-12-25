# RexHub

RexHub 一体化仓库：iOS App + PWA 前端（Next.js）+ 后端 API（Rust）。
生产与默认本地开发后端为 `server/rust` 下的 Rust workspace（`rexhub-server` 二进制，监听 8020）。
`server/api` 的 Python FastAPI 实现**已遗弃，不再维护**，仅作为历史留档保留，生产镜像不再运行它；后续开发只维护 Rust 后端与前端，不再同步 Python 侧代码。

## 目录

```
RexHub/
├── server/                NAS 部署单元（后端 + PWA + 配套资源，构建上下文就在这里）
│   ├── rust/             Rust 后端 workspace（core/text/drive115/pan/search/media/auth/system/mcp/server）
│   │                     其中 drive115 统一 115 网盘协议与业务入口，内含 vendor `driver115` MIT 源码改造（见 crates/rexhub-drive115/src/vendor115/LICENSE）
│   │   └── contract/     OpenAPI 快照、路由归属、MCP schema 与离线 golden 向量
│   ├── api/              Python FastAPI 历史参考实现（已遗弃，不再维护，不在生产运行）
│   │   ├── app/          业务域：search / media / prefix …
│   │   └── app/rexhub/   RexHub 原生能力参考：/api/*
│   ├── web/              PWA 前端（Next.js，端口 3020，/api 反代到后端）
│   ├── maps/             前端与后端共用的映射数据（构建时同步进 web/maps）
│   ├── config/           后端配置：app.json（公开默认）/ app.local.json（本机密钥，不入库）
│   ├── data/             运行时数据（元库 meta.db、data/rexhub/ JSON 存储）
│   ├── media/            STRM / 刮削库（体积大，不入库）
│   ├── docker/           entrypoint / supervisord / healthcheck 配套文件
│   ├── scripts/          本地一键启动（dev.sh / stop-dev.sh）
│   └── Dockerfile / docker-compose.yml / package.json
├── docs/
│   ├── backend/          后端文档（目录约定、刮削流水线等）
│   └── ios/              iOS 客户端重建设计报告
└── refs/                 本地参考，不入库：ios-legacy（旧 iOS 客户端）等
```

## 本地启动

依赖：Rust stable（>= 1.100，rustup/cargo）、Node 22（`~/.local/node/bin`）。
元库是本地 SQLite（默认 `server/data/meta.db`，可用 `SNS_META_DB` 指到别处）。

```bash
# 首次
cd server/web && npm install
cd ../rust && cargo build -p rexhub-server --locked

# 日常：Rust API(8020) + Web(3020) 一起起（在 server/ 下执行）
cd ..         && npm run dev     # = bash scripts/dev.sh
npm run stop                     # 停掉
```

单独启动 Rust API（自动识别 `server/` 为部署根，也可用 `REXHUB_APP_ROOT` 指定）：

```bash
cd server/rust
REXHUB_APP_ROOT="$(cd .. && pwd)" REXHUB_BIND_ADDR="127.0.0.1:8020" cargo run -p rexhub-server --locked
```

Python 参考后端已遗弃，不再维护；除非明确需要查看历史实现，否则不要启动或修改 `server/api`。

- API：<http://127.0.0.1:8020>（`/health`）
- 所有管理操作在 PWA 内完成（`/settings`「更多」页），不再提供 `/admin` 控制台
- PWA：<http://127.0.0.1:3020>

`server/web` 的 `/api/:path*` 会反代到 `API_INTERNAL_BASE`（见 `server/web/.env.local`，默认本机 8020）。

## Rust 后端开发与测试

```bash
cd server/rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --locked -p rexhub-server
```

Rust 后端完整读取现有 `meta.db`（SQLite WAL）与 `data/rexhub/*.json`、`stream.key`、p115 stable-point KV；
MCP 端点为 `/api/mcp`（Streamable HTTP）与 `/api/mcp/guide`。

### 首次登录（首个管理员）

新库（`users` 表为空）启动后，登录页只提供「创建管理员账号」入口，填写账号与密码即可创建首个管理员（免邀请码）。

库里已有账号后，登录页只保留「账号登录」；新增用户由管理员在「更多 → 权限管理 → 创建」里直接添加。

## iOS

SwiftUI 客户端（iPhone + iPad）在 `ios/`，设计基线见 `docs/ios/ios-redesign.md`。最低 iOS 18，播放内核 KSPlayer（GPL-3.0）。

```bash
cd ios
./tools/generate-project.sh     # XcodeGen 生成 RexHub.xcodeproj（真机需先设置 REXHUB_DEVELOPMENT_TEAM）
./tools/run-tests.sh            # 单测（默认 iPhone 17 模拟器）
```

模块：`RexCore`（模型 / 设计 token）、`RexNetworking`（HTTP）、`RexData`（Keychain / 会话 / 本地存储）、`RexUI`（组件）、`RexPlayer`（播放）、`RexFeatures`（页面）。当前完成 M0（登录 + 四 Tab 骨架）与 M1（搜索：范围 / 筛选 / 分页 / 最近搜索 + 资源详情）。

## 部署

`server/docker-compose.yml` 与 `deploy/docker-compose.rexhub.yml` 为单容器部署（Web 3020 + Rust API 127.0.0.1:8020，
supervisord 托管，元库 SQLite 挂载到 `/app/data`，可选 Postgres 资源库在设置页配置 DSN）。
镜像为多阶段构建（Rust `--release --locked` 二进制 + Next standalone），已配置 `stop_grace_period: 30s` 与日志轮转。
后端内置只读资源检索 MCP 端点（`/api/mcp`），接入方式见 `docs/mcp-server.md`。

## 迁移现状

- 生产与默认开发后端为 `server/rust` 的 Rust 服务；`server/api` 的 Python FastAPI 代码仅作历史参考与差分基线保留。
- 原 `RexHub/server` 的 `data/`（115 登录态、插件、服务配置、进度）位于 `server/data/rexhub/`。
