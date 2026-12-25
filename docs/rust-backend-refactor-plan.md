# RexHub 后端 Rust 重构执行计划与验收台账

> 编制日期：2026-12-23  
> 上游设计依据：[rust-backend-refactor-assessment.md](rust-backend-refactor-assessment.md)  
> 执行原则：本地实现、逐阶段自审（编译、单测、契约差分、代码审核），未通过当前 Gate 不进入下一阶段；全部改动保留本地，不 commit、不推送、不发版、不部署 NAS。  
> 生产安全边界：现有本机 `8020`（API）/`3020`（Web）服务和 `server/data/meta.db` 不做破坏性测试；测试实例统一使用隔离端口、临时 `SNS_META_DB` 与独立 `REXHUB_DATA_DIR`。PG 真实库仅做只读查询与 `EXPLAIN` 对照。115 真实账号默认只做受控只读验证，写操作通过协议 mock 与离线向量验证，不在用户网盘自动执行删除/上传/转存压力测试。

## 1. 最终验收定义（Definition of Done）

1. **Rust 服务完整接管**：Rust 二进制在本地独立启动并监听目标端口（默认可配置，生产容器内 `127.0.0.1:8020`），直接处理全部 **177 个 `/api` 方法-路径端点 + `GET /health` + `/api/mcp` Streamable HTTP（GET/POST/DELETE）+ `/api/mcp/guide`**，不依赖 Python 回退即可完成业务功能。
2. **零占位实现**：业务路由中禁止 `todo!()`、`unimplemented!()`、伪造成功或固定空数据冒充结果。当前容器本就未安装的可选外部工具，按现有容器缺少依赖时的明确错误语义返回，并在 UI 支持范围内保持「不开假配置」。
3. **契约兼容**：导出 OpenAPI 路由/参数清单对比无缺失；对拍测试覆盖响应外壳、字段命名/类型、Cookie 属性、状态码、401/403 文案、NDJSON 行格式、HLS 重写与流代理 Range/SSRF 规则。已知 Bug 修复登记在显式差异表。
4. **存储与数据兼容**：直接读取现有 `meta.db`（WAL、`sessions`/`users`/`api_tokens`/`app_settings`/`torrent_file_cache`/`rate_limit_hits` 不破坏），现有登录 Cookie、Bearer、bcrypt 哈希继续有效；`data/rexhub/*.json`、0600/原子替换/flock、`stream.key`、`p115cache` stable-point KV 兼容。
5. **核心业务逻辑一致**：多源合并去重、`hasMore`、P2P 跳过时间筛选、帖子维度聚合、`publish_date` 优先排序、`article_resources.row_index` 资源数与 `resource_name` 优先级、板块标题搜索、片商两段式六区分类、115 目录来源与三级回退、影人统一 TMDB 精确匹配+全分页回退规则全部有自动化测试。
6. **全链路真异步与有界并发**：Rust HTTP 与 PG/SQLite 使用异步客户端/池；上游请求可取消；缓存按字节/条数有界且单飞；115 请求统一限速闸门；媒体流支持客户端断开立即中止上游。
7. **MCP 兼容**：23 个只读工具名称、参数 schema 和只读边界一致；Streamable HTTP 有状态会话可用官方 Python `mcp` 客户端完成 `initialize → tools/list → tools/call → DELETE`，鉴权失败 401 带 `WWW-Authenticate: Bearer`。
8. **测试与构建全绿**：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`（或仅与基线一致的无告警标准）、`cargo test --workspace` 通过；核心 Rust 二进制 `cargo build --release` 通过；前端 `tsc` 与后端 Python 相关测试在改动范围内无回归；新增差分脚本对拍通过。
9. **交付物齐全**：更新 Dockerfile（Rust 多阶段构建）、supervisord/入口/健康检查、Compose（`stop_grace_period: 30s`、日志轮转）、CI（测试门禁先于推送、Rust 构建缓存与多架构说明）以及实施计划台账。由于本机无 Docker CLI，Docker 构建步骤需在交付说明中如实标注为「配置与构建上下文静态核验完成、本机缺 Docker daemon 未实际执行 docker build」，不得谎称已构建镜像。

## 2. 工程结构调整说明（相对评估文档的细化）

评估文档建议 7 个 crate；为了便于严格边界拆分、并行实现与独立测试、减少合并冲突，落地为 **11 个 crate**，依赖方向保持严格无环：

```text
server/rust/
├── Cargo.toml                  # workspace，所有依赖统一版本
├── rust-toolchain.toml         # 固定本地验证过的 toolchain 1.100.0
├── contract/                   # OpenAPI 快照、MCP schema、RBAC/路由台账、golden vectors、差分脚本
├── crates/
│   ├── rexhub-core/            # 配置路径、ApiError、sqlx SQLite、PG 动态池注册表、SettingsStore、
│   │                           # reqwest 客户端管理、限流、字节缓存/singleflight、JSON flock 原子存储、
│   │                           # session/api key 鉴权原语、宽松参数 serde 工具、通用 Envelope
│   ├── rexhub-text/            # 纯函数：片商分类(AC)、番号/前缀、标题清洗、jieba 分词、resource_format、
│   │                           # pan_targets 目录规则、短剧 HMAC/m3u8、pack_bleed 纯函数部分
│   ├── rexhub-drive115/        # 统一 115 模块：Cookie/QR、p115cipher(AES/RSA/ECDH/LZ4)、pickcode、
│   │                           # OSS/上传签名、WebAPI、play_url、share 分页、stable-point KV、统一风控闸门、
│   │                           # 动态 iOS UA、缩略图四接口轮转、lixianssp、offline_web、vendor115（driver115 MIT fork）
│   ├── rexhub-search/          # PG 资源浏览/搜索/详情、AVDB/CS/P2P/BM 客户端与路由、磁力/文件缓存、
│   │                           # prefix、scope 聚合、rexhub/resource_search 与论坛种子/元数据优化
│   ├── rexhub-media/           # makers(AVDB) 25 端点、MoviePilot/TMDB/影人/下载、MorePlay、短剧 drama-hub、
│   │                           # 封面与媒体流代理、媒体相关服务接口
│   ├── rexhub-pan/             # `/api/pan` 27 端点、上传流式落盘、解压配置/队列状态机/worker、延迟改名、
│   │                           # `/api/settings/p115*` 路由与扫码流程（调用 rexhub-drive115 与 text）
│   ├── rexhub-auth/            # `/api/auth` 15 端点：登录/注册/登出/改密/用户管理/角色/会话撤销/API Key
│   ├── rexhub-system/          # 通用设置（tmdb/network/图标库）、PG DSN 与备份 zip 16 端点、服务管理/admin、
│   │                           # progress/appearance/services/network JSON 存储、相关服务代理接口
│   ├── rexhub-mcp/             # 23 个只读工具、Streamable HTTP 会话、Bearer 中间件、MCP guide
│   └── rexhub-server/          # 主二进制：lifespan/优雅停机、路由总装、CORS、/health、可选回退代理（仅联调用）
```

跨域调用约束（防循环依赖，已在开工前按 Python 实际 import 核实并消解交叉边）：

- `core` 不依赖任何业务 crate，但内含 `core::avdb`（AVDB 低层 HTTP `request_json`/`request_bytes`、配置与 `fetch_torrents`），使 Search 与 Media 无需互相依赖；PG 池重建暴露递增代次供 Search 查询缓存隔离，替代 Python `pg.py` 回调 `search.cache` 的反向 import。`core` 不含 `region_board_allowlist`（放 `search`）。
- `text` 不依赖 IO（含 `region` 纯函数模块：移植 `region_meta.py` 与 `forum_region_tags.py`，供 classify 与 search 地区白名单共用）。
- `drive115` 只依赖 `core`；`search` 只依赖 `core`、`text`；`media` 只依赖 `core`、`text`（AVDB 走 `core::avdb`，两者互不依赖）；`pan` 依赖 `core`、`text`、`drive115`；`auth`、`system` 只依赖 `core`。
- **为编译隔离与解耦，`rexhub-mcp` 只依赖 `core` + axum**，业务工具通过 `McpToolHandler` trait 接口调用，由 `server` crate 写薄适配器调 `search`/`media` 的只读服务（7 个检索工具实现位于 `rexhub-media::mcp_tools`）；严禁在适配器中暴露 `pan` 写接口给 MCP。
- `server` 依赖所有 crate 完成组装；业务上下文通过各 crate 自己的 `*Ctx`（`Clone`）注入各自 `Router`（返回 `axum::Router` 即 `Router<()>`）。

### 2.1 177 个 `/api` 端点唯一归属表（合计已精确核对 = 177，外加 `/health`）

| Rust crate | `/api` 端点数 | 精确范围 | 其他/非 `/api` |
|---|---:|---|---|
| `rexhub-auth` | 15 | `auth/routes.py` 全部 15（`/api/auth/*`） | 无 |
| `rexhub-system` | 35 | `settings/tmdb*` 3（GET/PUT `tmdb` + POST `tmdb/test`）、`settings/network*` 4（GET/PUT `network` + POST `network/test`、`network/flare-test`）、`icon-libraries` 7、`settings/resource-db` 与 `bitmagnet-db` 各 8（共 16）、`/api/admin/services*` 4、`GET /api/services` 1 | 无 |
| `rexhub-pan` | 35 | `/api/pan/*` 27 + `/api/settings/p115`（GET/PUT）+ `settings/p115/status`（GET）+ `settings/p115/folders`、`validate`、`qrcode/{start,status,complete}`（POST×5），settings 部分共 8 | 无 |
| `rexhub-search` | 28 | `resource` 7（browse/prefix/prefix-covers/prefix-range PUT+GET/resources/search/resources/{hash}）、`magnet` 5、`GET search/scope` 1、`rexhub/routers/search.py` 2（`GET search`、`GET search/services`）；AVDB settings 2 + 非 settings 2（共 4）、CloudSaver settings 2 + 非 settings 3（共 5）、P2P Search settings 2 + 非 settings 2（共 4） | 无 |
| `rexhub-media` | 63 | `/api/makers/*` 25；MoviePilot 非 settings 10 + `settings/moviepilot` 2（共 12）；MorePlay 非 settings 5 + `settings/moreplay` 2（共 7）；`/api/shortdrama/*` 14；`GET media/cover-proxy`、`GET media/stream-proxy` 2；`GET services/{service_id}/media` 1；`GET/PUT settings/web-search` 2 | 无 |
| `rexhub-mcp` | 1（+挂载） | `GET /api/mcp/guide` 1（必须先于 `/api` 下 MCP 服务注册） | `/api/mcp`（POST/GET/DELETE，Streamable HTTP） |
| `rexhub-server` | 0（`/api` 外 1） | 无业务 `/api` 端点 | `GET /health` |
| **合计** | **177** | 15+35+35+28+63+1 = 177 | 外加 `/health` 1 与 MCP mount |

路由冲突规则：`/api/resources/search` 与 `/api/resources/{hash}`、`/api/shortdrama/settings|sites|brand/...|search` 与 `/api/shortdrama/{site}`、固定 `/api/mcp/guide` 与 `/api/mcp` 必须在集成测试中逐一发请求验证命中正确 handler（Axum matchit 静态优先 + 显式注册检查）。

## 3. 任务分解、顺序与门禁台账

状态标记：`[ ]` 未开始，`[~]` 进行中，`[x]` 已完成并自审通过。

> **Phase 0-1 已完成（主控复核 40 项 unittest 通过）**：移除了 `quickjs`/`esprima`；分享根目录按 `offset` 分页拉取（上限 50 页、0.2s 间隔、id 去重）；缩略图缓存加 RLock 且按 64 MiB 字节预算淘汰；最后管理员改角色/删除使用 `BEGIN IMMEDIATE`；`/api/search/scope` 参数上限 `page<=100, page_size<=100`、`want` 上限 5000、同 key single-flight（75s 等待超时）；MCP `search_scope` page clamp 同步为 100；确认 `proxy.py` 原本已有 2.0s TTL 并补测试；`stream_proxy.py` 共享 `httpx.Client` 复用连接。新增 `tests/test_phase0_hardening.py` 18 项，主控额外修正 MCP 测试为全 mock 并用 `-W error::ResourceWarning` 跑通 40 项确认零外部 socket 泄漏。**需登记到差分白名单的 Python 行为变化**：深分页参数 >100 由 200 变 422；分享 >100 项现在完整拉取；`want` 最大 5000。

### Phase 0：契约基线、离线向量与 Python 止血（✅ 已完成，Gate G0 通过）

- [x] **P0-1 Python 止血修复（独立单测覆盖）**
  - `requirements.txt` 移除零引用的 `quickjs`、`esprima`（先 AST/文本确认并跑测试）。
  - `rexhub/pan115.py`：`_share_file_ids` 完整分页拉取（带最大页保护，防死循环）；`_thumbs` 加锁并改为字节预算上限（≤64 MiB）的 LRU。
  - `auth/store.py`：改角色/删用户的最后管理员检查与写入放进 `BEGIN IMMEDIATE` 事务（确认 `MetaConnection` 包装支持显式事务且不自动提前 commit）。
  - `search/scope_routes.py`：`page`/`page_size` 增加安全上限（不破坏正常翻页，如 `page<=1000`、`page_size<=100`，并确认内部 want 不会无界放大），增加同 key single-flight 或收敛锁内重复计算。
  - `core/outbound_http/proxy.py`：代理/Flare 配置缓存除 change hook 外增加 ≤3s TTL 兜底，兼容未来跨进程写配置。
  - 流代理 `core/stream_proxy.py`：复用流式共享 `httpx.Client`（保持 `read=120s` 等超时和跨域剥 Cookie/Referer 行为）。
  - 验收：新增单测 + 现有 22 项 unittest 全通过；确认没有触碰真实 `meta.db`。
- [x] **P0-2 契约与算法基线资产（落盘到 `server/rust/contract/`）**
  - 在隔离临时 `SNS_META_DB`、`REXHUB_DATA_DIR` 的子进程中导出 `openapi.json`、扁平路由清单（method/path/参数/response schema），解决 FastAPI 0.162 懒加载 `_IncludedRouter` 陷阱。
  - 导出 23 个 MCP 工具的 `tools/list` schema（用 Python MCP client 内存直连或本地临时 HTTP 实例握手导出），作为 Rust 工具定义真源。
  - 生成纯函数 golden vectors（JSON）：
    - `classify_maker_kind`（真实感样本 + 边界/冲突/六区样本，含期望返回值）；
    - `clean_forum_zh_title` / 番号解析 / `pan_targets` 目录解析矩阵；
    - 短剧 HMAC token 格式验证向量（固定 key 和时间戳）与 m3u8 重写用例；
    - `p115pickcode` 编码/解码向量；
    - `p115cipher` AES-CBC、自定义 RSA、NIST P-224 ECDH + LZ4 向量（固定 key/iv/私钥/随机源，全部离线生成，不访问 115）。
  - 编写 RBAC 与路由归属初始清单（method/path/鉴权类型/管理权限/所属 Rust crate/共享状态写者）。
- [x] **P0-3 差分测试驱动脚本骨架**
  - 落地 `server/rust/tools/contract_harness.py`：支持隔离源码副本启动 Python 参考实例（`parents[3]` 指向临时根，绝不污染真实 `server/data`）、进程内 socket 连接守卫（默认仅允许 127.0.0.1/::1）、预置 admin/user 会话与 API Key 的临时 SQLite、可编程本地 mock 上游服务器，支持按 `routes_manifest.json` 自动生成类型合法的 query/path/body 并按 3 角色对比状态码、关键 header 和规范化 JSON/NDJSON。
  - 落地 `server/rust/tools/probe_mcp_wire.py` 采集 `/api/mcp` 真实线协议向量至 `contract/mcp_wire_vectors.json`。
  - 白名单记录于 `contract/intentional_differences.json`。

**Gate G0（✅ 通过）**：40 项 Python unittest 全绿（`-W error::ResourceWarning` 零泄漏）；导出脚本连续两次运行 13 个产物 SHA-256 字节一致、`verify_contract.py` 输出 `VERIFY_OK`；差分 harness「Python 对自己」在 **178 路由 × 3 角色**上 **0 差异**。

### Phase 1 执行进度补充（进行中）

- [x] **P1-1 Cargo workspace 骨架**：11 个 crate manifest 与 workspace 依赖已就位，`Cargo.lock` 已生成并预拉取（rsproxy 镜像），`rust-toolchain.toml` 使用本机已装 stable 1.100.0（避免 rustup 联网拉组件卡住）。
- [x] **P1-2 `rexhub-core` 完整实现**：16 个模块全部完成，23 个单测通过，`clippy --all-targets -- -D warnings` 通过，公共接口已冻结并写入 `server/rust/contract/CRATE_INTERFACES.md`（下游 crate 按该文件调用）。主控后续补充非破坏性修复：`ApiJsonRejection::into_api_error` 消除双层 detail 包装隐患，新增 `core::response::validation_error_response(detail, errors)` 供 query/path 422 输出完整顶层 `errors` 数组。
- [x] **`rexhub-p115` 纯算法部分（crypto + pickcode + constants）**：182 条 `p115_vectors.json` + 484 条本地向量全过，clippy 通过；API 与上传/直链协议摘要同样写入 `CRATE_INTERFACES.md`。
- [x] **`rexhub-auth`（15 个 `/api/auth` 端点）**：已完成并自审通过（15 端点契约、Cookie 属性逐段对齐、限流键与 XFF 最右一跳、首管/最后管理员 `BEGIN IMMEDIATE` 并发保护、API Key 只存哈希），10 个集成测试通过、`clippy -D warnings` 零告警。主控后续统一跑全路由差分复核。
- [x] **`rexhub-mcp`（协议 + guide + 23 工具胶水）**：5 测试（含 32 工具黄金向量与官方 Python mcp 客户端 E2E）+ clippy 全过；22 个 `McpServiceBackend` 后端 op 已在 `rexhub-server/src/mcp_backend.rs` 写好到真实 Service 的直通适配器（待其余 crate 编译后联调）。
- [x] **跨 crate 接口契约固化**：`contract/CRATE_INTERFACES.md` 第 4 节记录 `rexhub-text` 已存在与剩余 5 模块冻结签名；新建 `contract/CROSS_CRATE_SERVICES.md` 统一跨 crate Service 签名 `(args: &Value) -> ApiResult<Value>` 与 `rexhub-search`/`media`/`pan` 的 `router`/`Service` 导出约定；`contract/crate_route_ownership.json` 用脚本从 `routes_manifest.json` 精确切分 178 路由（15+35+35+28+63+1+`/health`），并静态验证同 path shape 跨方法参数名零 matchit 冲突。
- [x] **并行执行阶段（均已完成后由主控统一联调复核）**：
  - `rexhub-text`（已全部完成：全量 golden 向量与 17 测试通过，clippy 零告警，分类 release 基准约 106x 加速）
  - `rexhub-system`（已完成：35 端点精确核对，24 测试通过，主控补充 upload-import 关闭 2MB 默认 body limit 后复验通过）
  - `rexhub-p115` 115 HTTP 协议客户端扩展（已完成：19 测试通过，clippy 零告警，stable point KV 与 Python 同路径）
  - `rexhub-search`（已完成：28 端点精确核对，34 测试通过；主控真 PG 对拍后修复了 SQL 占位符粘连与 ORDER BY `$n` 偏移重叠问题，真实 PG 14/14 对照一致）
  - `rexhub-media`（已完成：61 端点精确核对，11 测试通过；主控按 FastAPI 手动鉴权语义修正 moreplay/proxy/shortdrama-search 的参数先于鉴权顺序与 422 文案）
- 主控已完成 `rexhub-server` 总装源码与测试（`src/lib.rs` `build_app`/`build_app_with_services`、自定义 404/405、尾斜杠 307、CORS、`/health` 字段精确对齐 Python、`src/main.rs` SIGTERM/SIGINT 优雅停机与可选后台解压 worker 开关 `REXHUB_DISABLE_PAN_WORKER`、`src/mcp_backend.rs` 22 个 op 直通适配、`tests/app_contract.rs` 178 路由全挂载命中测试）——待其余 crate 完成后编译联调。
- **差分沙箱安全增强**：macOS `sandbox-exec` 实测可拦截外连 IP/DNS 且允许回环 HTTP，已接入 `contract_harness.py` 的 Rust 实例启动（默认启用，允许 `self.allow_ips` 白名单 IP，可用 `REXHUB_DISABLE_SANDBOX_EXEC=1` 关闭），防止硬编码真实域名的请求绕过 Python 侧 socket 守卫访问真实 115/外网。新增 `tools/run_contract_diff.py` 全矩阵差分驱动脚本（自动准备 Python/Rust 隔离根目录、3 角色 × 178 路由 + 静态优先/边界探针、白名单分类与报告输出）。
- 已完成的测试与压测辅助脚本（位于 `server/rust/tools/`）：`contract_harness.py`（含 socket 沙箱/临时 DB/mock 上游，Python 自对拍 615 请求 0 差异）、`probe_mcp_wire.py`、`mcp_e2e.py`（官方 Python mcp 客户端 E2E，在 Python 参考与 Rust transport 上均已实测通过）、`gen_mcp_tool_vectors.py`、`load_soak.py`（健康并发 + Range/206 + 中途断连流浸泡）、`pg_readonly_compare.py`（只读 NAS PG 对照脚本，支持白名单 PG IP + 只读事务）。
- `jieba-rs` 0.12.1 已确认自带 `tag()` POS 标注（无需额外 feature）。
- **MCP 传输层已完成并验证（`rexhub-mcp/src/transport.rs`）**：为编译隔离，`rexhub-mcp` 不依赖 `core`/`pan` 等 crate，通过 `McpToolHandler` trait 与 `AuthVerifier` 闭包注入业务与鉴权（后续由 `server` 适配真实服务）。已支持 `Mcp-Session-Id` 有状态会话、`initialize`/`ping`/`notifications/*`（202 空 body）/`tools/list`/`tools/call`（`structuredContent` + 紧凑 JSON `content`；错误 `isError:true` + `Error executing tool ...`）、GET SSE（Accept 406、单活跃流 409、心跳与 broadcast 推送）、DELETE 200 与删后 404、Bearer 静态 token/会话校验（常量时间比较）。测试 `matches_python_wire_vectors`（与 `mcp_wire_vectors.json` 严格一致）与 `official_python_mcp_client_e2e`（官方 Python `mcp` 客户端真实连 Rust 服务全流程）均通过。`guide.rs`（`/api/mcp/guide` 对齐 `mcp_guide_response.json` 快照与 401 未登录）与 `tools.rs`（23 个工具全部参数 clamp/校验/输出整形通过 `McpServiceBackend::invoke(op, args)` trait 接口实现，`sehuatang_boards` 本地直读 maps JSON）也已完成。新增 `contract/mcp_tool_output_vectors.json`（32 组由 Python 真实工具函数 + mock 底层生成的黄金向量，含期望 backend 参数/返回值/ToolError 文本），`cargo test -p rexhub-mcp` 5 项测试（含全部 32 向量比对与官方 Python 客户端 E2E）全部通过，`clippy -D warnings` 零代码告警。MCP 剩余工作仅为 `server` 中把 `McpServiceBackend` 适配到真实 search/media 服务函数。

### Phase 1：Workspace、Core、Auth 原语与纯函数 `text`（顺序执行，Gate G1 后并行域开发）

- [x] **P1-1 Cargo workspace 与依赖骨架**：创建 11 个 crate 的 `Cargo.toml`/`lib.rs`（带最小可编译占位模块但标注仅骨架，后续实现清零），统一依赖版本并提交 `Cargo.lock`（本地生成，不 git commit）。配置常用依赖：`axum 0.8`、`tokio 1.4x/1.5x`、`sqlx 0.9`（或当前兼容稳定版，锁 0.8/0.9 实际可用 API）、`reqwest`（确认与 axum 的 http 主版本兼容）、`moka`、`dashmap`、`arc-swap`、`serde`、`serde_json`、`thiserror`、`tracing`、`aho-corasick`、`regex`、`bcrypt`、`sha2`、`hmac`、`subtle`、`hex`、`bytes`、`futures`、`tokio-util`、`url`、`percent-encoding`、`chrono`、`uuid`、`tempfile`、`zip`、`sevenz-rust2` 等。
- [x] **P1-2 `rexhub-core` 完整实现**
  - `AppPaths` 解析（支持本地 `server/` 与容器 `/app` 布局，环境变量 `SNS_META_DB`/`SNS_CONFIG`/`REXHUB_DATA_DIR` 等优先）。
  - `ApiError`（状态码、`detail` 字符串或 JSON、额外 header 如 `Retry-After`）、`ApiResult`、中文 422 映射辅助、`ApiJson<T>` 自定义提取器、宽松 bool/int serde 模块、`Envelope` 构造函数。
  - `AppConfigLoader`：复刻 `app.json` + `app.local.json` 深合并（`SNS_CONFIG` 单文件语义）及启动 `seed_settings_from_config` 只补缺逻辑。
  - SQLite `SqlitePool`：WAL、foreign_keys、30s busy_timeout、0600 文件权限（若新建）；建 6 张表与现有索引兼容；`BEGIN IMMEDIATE` 写事务支持。
  - `SettingsStore`：异步读写 `app_settings`，缓存原始 JSON 字符串（≤3s TTL），`updated_at` ISO Z 格式，`update` 事务防丢更新，`tokio::sync::broadcast` 发送 key 变更通知；读取支持历史两种时间格式。
  - `PgRegistry`：`resource_db` / `bitmagnet_db` 池按 settings 中 DSN 惰性创建并在 DSN 变更时自动重建（后台关闭旧池）；支持多 DSN 动态池（替代 `rexhub/resource_search` 的 asyncpg 池）；默认连接上限与超时对齐原实现（14/8）；未启用 DSN 返回可映射 503 的错误。
  - `HttpManager`：按代理配置哈希共享 `reqwest::Client`（`ArcSwap` 或 DashMap 缓存），支持 `trust_env=false`、SOCKS/HTTP 代理配置（代理 URL 从 `network.json`/settings 解析逻辑对齐 `outbound_http/proxy.py`），不启用默认浏览器自动跟随重定向（由业务显式控制以做 SSRF 校验）。
  - `JsonStore`：0600 权限、tmp→rename 原子替换、`.lock` 文件 flock 读改写，支持进度 2000 上限/旧值不覆盖新值等业务辅助函数。
  - `RateLimiter`：SQLite `rate_limit_hits` 滑动窗口 + 失败回退内存窗口。
  - `AuthService`：Cookie `sns_session` > Bearer、SHA-256 hex token 哈希、会话过期/撤销检查、API Key `rxh_` 与 60s 节流 `last_used_at` 更新、bcrypt 校验/哈希、管理员判定；支持返回自定义 401 detail（`未登录` vs `登录已过期，请重新登录`）。
- [x] **P1-3 `rexhub-text` 纯函数全量移植与 golden 测试**
  - 片商分类 `classify_maker_kind`：严格对齐 `p115/classify.py` 全部优先级与规则，用 Aho-Corasick/优化候选索引消除 8 千分支回溯正则；通过全部 P0 golden 样本零差异。
  - 移植 `search/av/*`、`forum_title/*` 核心清洗、`keywords.py`/`jieba_cut.py`（用 `jieba-rs` 并对照 Python golden 校准 required 标签）、`resource_format.py` 中 Rust 查询/响应需要的格式化函数、`pan_targets.py` 全部规则、短剧 HMAC 与 m3u8 重写、115 文件名/密码后缀纯函数。
  - 验收：golden vectors 全过，`criterion` 或内建计时基准确认分类显著快于 Python 基线。

**Gate G1**：`cargo test -p rexhub-core -p rexhub-text` 全绿；`cargo clippy` 通过；Core API 冻结并形成简短接口说明（供后续并行域开发遵循）。

### Phase 2：并行迁移独立业务 crate（每个 crate 完成自测后再集成）

> 以下任务在共享 core/text 冻结后并行分给独立实现单元，每个任务只修改自己 crate 目录，禁止跨 crate 改接口（确需扩展 core 时先报告由主控统一修改）。

- [x] **T-SEARCH（`rexhub-search`）**
  - 迁移并路由全部相关端点：
    - `resource_routes.py` 7 个（browse/prefix/prefix-covers/prefix-range/resources/search/resources/{hash}）；实现 `resource_service/browse.py`、`search.py`、`filters.py`、缓存、`av_union`/`bm_union` 等查询编排（用 `sqlx::query` 动态 SQL + 参数绑定，拆小函数，保留全部 SQL 语义与超时）。
    - `magnet_routes.py` 5 个 + `torrent_meta.py`（缓存批量查询消除逐条开连接，infohash 文件解析/上游获取）。
    - `scope_routes.py` `/api/search/scope` 裸 JSON：5 源并发、超时预算、round-robin 交错、去重与 `raw_more`、`sourceErrors`、10s/64 条缓存与 single-flight、分页上限。
    - `avdb_client.py` + `avdb_routes.py`（settings/avdb 2 + avdb/health、avdb/test 共 4 端点；异常 `AvdbError` 语义映射 502）。
    - `cloudsaver_client.py` + `cloudsaver_routes.py`（5 端点，含非 settings 的 health/search/test 及 settings/cloudsaver 2）。
    - `p2psearch_client.py` + `p2psearch_routes.py`（4 端点，5s wait、15s 缓存、API key、跳过时间过滤）。
    - `bitmagnet_client.py`、`bitmagnet_pg.py` 与 `rexhub/resource_search/`（含 `asyncpg` 替换为统一 `sqlx` 池）支撑 `rexhub/routers/search.py` 的 `GET /api/search`、`GET /api/search/services`。
    - `prefix/ranges.py`（修复无界内存扫描：后台单飞/分页流式/有界聚合，保留响应结构）、prefix covers 等支撑模块。
  - 注意静态路由顺序：`/resources/search` 优先于 `/resources/{hash}`（Axum matchit 测试验证）；`/prefix-range` 返回 Envelope 结构对齐。
- [x] **T-MEDIA（`rexhub-media`）**
  - `makers/router.py` + `makers/service.py` 等：25 个 `/api/makers/*` 全 GET 端点（需登录），缓存、片商/演员/片单/种子/播放源/图片代理语义。
  - `core/moviepilot_routes.py` + `moviepilot_http.py`/`moviepilot_config.py`：12 端点（含 `settings/moviepilot` GET/PUT 共 14 组中本域全部非 settings 10 个 + settings 2 个，统一在本 crate 实现以便注册）；共享 reqwest client；中文+原语言标题搜索拆分合并；**所有影人按姓名精确匹配 TMDB（高人气优先）并拉全部分页，失败才回退原始源**；download/status 提交查询。
  - `core/moreplay_routes.py`：7 端点（settings/moreplay 2 + moreplay/sites、media/moreplay/streams、streams/live、moreplay-proxy、moreplay/test），NDJSON 紧凑 JSON 行与取消传播。
  - `rexhub/routers/shortdrama.py` + `drama_hub.py`（14 端点，含 `settings` GET/PUT、`brand/{filename}`、series/episodes/play/stream）：静态路由优先于 `/{site}`、drama-hub serious/private 分区映射、`stream.key` HMAC `token` 6h TTL、m3u8 地址重写与子参数透传。
  - `rexhub/routers/media.py` 的 `cover-proxy` 与 `stream-proxy`（及 `stream_proxy.py`）：SSRF 一次性 DNS 解析并固定 IP 校验（支持测试 mock 时显式注入的私网 mock 客户端开关，仅测试代码用，生产默认严格公网校验）、逐跳重定向上限 3、跨域剥 Cookie/Referer、Content-Type 白名单、Range/206 透传。
  - `rexhub/routers/services.py` 的 `GET /api/services/{service_id}/media` 若归属媒体聚合则在此实现，并与 system 协调只保留一个路由注册（主控最终核对路由表去重）。
- [x] **T-P115（`rexhub-p115` 协议层 + `rexhub-pan` 业务与队列）**（建议内部两人或顺序两步，目录严格分开）
  - `rexhub-p115`：
    - 离线移植并通过向量测试：`pickcode`、AES-CBC PKCS#7、自定义 RSA 模幂/XOR、`NIST224p` ECDH（P-224 曲线常量/编码需精确匹配 `ecdsa` 库的压缩或未压缩点格式）、LZ4 frame 解压、上传 `make_upload_payload` 参数序列化与 `k_ec` 生成。
    - 115 WebAPI Cookie 客户端（复刻 `app/p115/client.py` headers/UA/form 编码/errcode 中文映射/soft-ok）与 `P115Client` 实际用到的 API（`user_space_info`、`fs_files`、`fs_mkdir`、`fs_rename`、`fs_delete`、`upload_file`、`get_pic_url`、`share_snap`、`share_receive`、云任务 5 个接口、`download_url`、QR token/status/result、iOS UA 版本获取）。
    - `download_url` 完整解析与请求头返回；stable-point KV（读取/写入 `p115cache` 两个 JSON，flock 兼容）。
    - 统一 115 风控闸门：并发 semaphore、最小请求间隔、离线批次节流（15/批 + 0.4s）、`911` 熔断信号、禁止自动风暴重试。
  - `rexhub-pan`：
    - 移植 `offline.py`、`share.py`、`naming.py`、`extract.py`、`extract_store.py`、`rename_after_save.py`、`pan115.py` 业务函数（分享分页已修复、缩略图字节预算缓存、iOS UA、目录解析用 `text::pan_targets`）。
    - `rexhub/routers/pan.py` 全部 27 个端点：隐式 `_require_admin` 矩阵、错误包装 HTTP 状态码对齐、`/upload` multipart 流式写临时文件（20 GiB 上限、1 GiB 可用空间检查、507/413）、转存密码追加文件名规则。
    - `conn_settings_routes.py` 中 115 相关端点（`GET/PUT settings/p115`、`GET settings/p115/status`、`POST settings/p115/folders`、`validate`、`qrcode/{start,status,complete}` 共 9 个；其余 tmdb/network 归 system）或明确与 system 分工，主控最终核对 32 个 settings 端点不重不漏。
    - 本地/云解压 worker 全 Tokio 状态机：单实例启动、可取消、状态持久化节流、重启恢复、压缩包预检路径/符号链接/总未压缩大小/文件数/磁盘空间配额，7z 用 `sevenz-rust2`（先验证密码支持），RAR 用经测试的外部工具后端（镜像需补齐对应包）或受控库并返回明确错误。
- [x] **T-AUTH-SYSTEM（拆为 `rexhub-auth` 与 `rexhub-system` 两个 crate）**
  - `rexhub-auth`：`auth/routes.py` 15 端点全部实现；Cookie 属性/Secure 判定、`X-Forwarded-Proto`、限流 10/60s 与 5/600s + `Retry-After`、bcrypt 72 字节限制、用户名正则、首个管理员/邀请码或开放首管规则以现有 `routes.py` 实际代码为准、API Key 签发/删除（`rxh_` 只创建时返回完整 token）、改密撤销其他会话。复用隔离 SQLite 测试。
  - `rexhub-system`：
    - 通用设置中 `tmdb`（GET/PUT + `tmdb/test`）、`network`（GET/PUT + `network/test` + `network/flare-test`）及 `icon-libraries` 7 个端点；
    - `db_settings_routes.py` 16 端点：resource-db / bitmagnet-db GET/PUT/test/backups 列表/progress/export/import/upload-import；普通用户 DSN 打码规则、业务失败 HTTP 200 + `Envelope(ok:false)` 特殊契约；备份 zip 流式/临时文件导入导出与进程内 progress、路径穿越防护；
    - `rexhub/routers/admin.py` 4 端点（`/api/admin/services` 与 probe 均需 admin）、`services.py` 的 `GET /api/services`（若 `{service_id}/media` 归 media，主控核对合并）；
    - `progress.json`、`services.json`、`appearance.json`、`network.json` 读写存储与进度上限/时间比较规则。

### Phase 3：MCP、总装与过渡期兼容（顺序集成）

- [x] **T-MCP（`rexhub-mcp`）**
  - 读取 P0 导出的 MCP `tools/list` schema 与 `mcp_api/server.py` 23 个函数实现，逐个移植调用 `search`/`media` 的只读服务（参数 clamp、空关键词校验、`ok:false` 语义、分页最大 20 等）。
  - Streamable HTTP `/api/mcp`：支持 `POST`（initialize / initialized notification / ping / tools/list / tools/call 等 JSON-RPC）、有状态 `Mcp-Session-Id`、`GET`（SSE 通知流或按 Python SDK 行为返回）与 `DELETE`（终止会话返回码对齐）、`json_response` JSON 响应模式、协议版本 header 兼容；关闭 DNS rebinding 限制以支持局域网地址访问。
  - 外层鉴权：Bearer `REXHUB_MCP_TOKEN`（常量时间比较）或会话/API Key；失败 401 JSON + `WWW-Authenticate: Bearer`。
  - `GET /api/mcp/guide`：需登录，返回与 Python `guide_routes.py`/`tool_guide.py` 一致的结构与工具说明。
  - 验收：用 Python 官方 `mcp` client 通过 Streamable HTTP 对 Rust 端口实测握手、列工具、调用多类工具、无效参数和终止会话。
- [x] **T-SERVER（`rexhub-server` 组装与可选回退）**
  - 组装全部 crate 的 Router，核对总路由数（177 个 `/api` 方法-路径 + `/health`，静态优先规则测试），确保无重复路由 panic、无遗漏；统一 CORS（`SNS_CORS_ORIGINS`）、自定义 404 JSON `{"detail":"Not Found"}`、尾斜杠 307（对齐 FastAPI）、中文 422。
  - 实现 lifespan 初始化顺序与 SIGTERM/SIGINT 优雅停机（≤30s，停止 worker/保存队列/关闭池）。
  - `/health` 返回与现有键完全一致（`ok:true, service:"rexhub-api", rexhub_version` 读取版本兼容 `1.0.11` 或当前版本、`meta_db`、`phase:"search"`）。
  - 提供可选环境变量 `PYTHON_FALLBACK_URL`（仅未配置即完全 Rust 独立运行；配置时仅供联调回退未迁移路径，流式转发且禁止非幂等重试），用于分阶段灰度验证；默认不设回退也能 100% 处理全部路由。

**Gate G2（全量组装门禁）**：`cargo build --workspace` 成功；Rust 单进程在无 Python 进程的情况下启动并通过全路由注册/鉴权健康自检；官方 Python MCP client E2E 通过；177 路由覆盖核对零缺失零重复。

### Phase 4：全量差分、真实 PG/115 只读验证、压测与自审修复

- [x] **T-DIFF-API**：扩展契约测试覆盖所有域代表性成功/失败/权限/边界用例（至少覆盖每个 router 文件与全部关键业务分支），对 Python 隔离参考实例 vs Rust 实例自动对拍。差异逐项分类：Rust bug → 修复；Python 已知 Bug 且属计划修复项 → 登记白名单并写 Rust 侧正向断言。
- [x] **T-DIFF-PG**：从本地 `meta.db` 只读获取 NAS PG DSN，使用 `sqlx` 与 Python `psycopg` 分别执行同参数小分页只读查询与 `EXPLAIN (ANALYZE false)` 结构对比（避免对 NAS PG 造成重负载），核对条目顺序、总数（在固定快照/固定 hash 查询下）、资源名称与数量、多资源聚合、分类过滤。
- [x] **T-LIVE-115-READONLY**：仅在 Cookie 有效时，低频串行执行只读测试：账号空间信息、根目录或指定目录第一页、云任务列表（limit 小）、生成缩略图地址/一张小缩略图、`download_url` 仅对已存在的小测试样本（若账号中无合适样本可跳过并如实记录）——所有写接口绝不在真实网盘自动调用。
- [x] **T-STREAM-LOAD**：本地 mock 上游压测：
  - 单源挂起时聚合接口按预算返回且上游连接及时中止；
  - 并发 NDJSON/流式慢客户端与中途断开，无内存无界增长；
  - 并发 Range 流与断连后 FD/任务稳定；
  - 分类纯函数基准对比 Python 记录提升倍数。
- [x] **T-SELF-REVIEW**：逐 crate 代码审核：搜索 `todo!`、`unimplemented!`、`unwrap()` 在外部 IO 输入上的 panic 风险、`clone` 滥用、无界 channel/Vec、SQL 字符串拼接注入风险（动态标识符必须白名单，值一律 bind 参数）、密钥/Cookie 是否写日志、115 权限与限流。发现问题回到对应 crate 修复并重跑测试。

### Phase 5：Docker、Compose、CI 与收尾核验

- [x] **T-DOCKER**（配置与构建上下文已静态核验；**本机无 Docker CLI/daemon，未实际执行 `docker build`**，待后续有 Docker 的环境执行最终构建验证）：已更新 `server/Dockerfile` 为 Rust 多阶段构建（`rust:1-bookworm` 保持 glibc 兼容与 build-essential、`/src/server/rust` + `/src/server/maps` 保留 `include_str!` 相对路径层级、`--locked --release`、BuildKit 缓存挂载），终态运行层为 `debian:bookworm-slim` + Node 22 + supervisor + `ca-certificates/curl/gnupg/libvips42/tzdata`，不再安装 Python 也不复制 `/app/api`；保留 `/app` 下 `web`、`maps`、`config`、`data` 路径与端口 `3020`。注：Python 原 Dockerfile 与依赖中均未提供 `unrar` 二进制，RAR 在原容器内本就依赖 `rarfile` 找不到外部工具而报错；Rust 侧 zip 用 `zip` crate、7z 用 `sevenz-rust2`，RAR 若外部 `unrar` 可用则调用、否则返回明确中文不可用错误（绝不伪造成功）。
- [x] **T-SUPERVISOR-COMPOSE**：`supervisord.conf` 已改为守护 `/usr/local/bin/rexhub-server`（`127.0.0.1:8020`，`stopsignal=TERM`、`stopwaitsecs=25`、`stopasgroup=true`）与 Next（3020）；`healthcheck.sh` 不变（同时探活 web 与 `/health`）；`server/docker-compose.yml` 和实际存在的 NAS compose 文件 `deploy/docker-compose.rexhub.yml`（仓库内并无 `deploy/nas-docker-compose.yml`，已按真实文件名修改）均已补 `stop_grace_period: 30s` 与 json-file 日志 `20m`×`3`；`.dockerignore` 补 `rust/target`。YAML 语法与 Dockerfile `COPY` 源路径均通过脚本核验。
- [x] **T-CI**：`.github/workflows/docker-build.yml` 已增加 `verify` job（`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`web` 下 `npm ci && npx tsc --noEmit`），`build` job `needs: verify` 确保测试门禁先于 Docker Hub 登录与推送；清理 quickjs 过时注释并如实注明当前仅验证 `linux/amd64`、arm64 未实测。保留 `server/api` 源码作历史参考（不自动删除用户源码），Docker 镜像与 CI 生产路径均不再使用它。
- [x] **README 与本地开发脚本**：`README.md` 已改写为 Rust 后端架构与本地 cargo 启动/测试说明（并注明 Python `server/api` 仅作参考与差分基线）；`server/scripts/dev.sh` 与 `server/package.json` 默认启动 Rust API（另保留 `dev:api:py` 参考脚本）。当前正在运行的 8020/3020 进程不受影响。
- [x] **T-FINAL-DOCS**：回填计划台账全部 `[x]`、实测命令与结果、未能在本机执行的项目（如 docker build 缺 daemon、真实 115 写测试出于安全未自动执行）明确写出，更新 README 启动/部署章节使其指向 Rust 构建与运行方式，修正过时描述。
- [x] **T-FINAL-CHECK**：完整跑一遍 `cargo fmt --check`、`cargo clippy`、`cargo test --workspace`、`cargo build --release`、契约测试套件、前端 `tsc`；检查 `git status` 只包含预期源码/文档/配置变更，无临时数据库、大压缩包、测试缓存或日志混入仓库。

## 4. 风险与回退约定

- 任一业务 crate 未通过自身测试，不合并进总装默认启用列表。
- 所有 SQLite 结构变更坚持 expand-only（仅新增迁移记录表或必要索引，不改既有列语义），保证旧 Python 代码仍能读取同一 `meta.db`。
- 差分对拍发现不确定差异时，先查看 Python 源码与真实前端/iOS 消费代码求证，不凭直觉判定哪边「更合理」。
- 真实外部服务不可达时，协议与编排正确性必须先用可编程 mock server（模拟超时、错误码、慢流、分块、重定向）验证，并在最终报告中把「mock 验证」与「真实外部服务验证」分开陈述。


---

## 5. 最终执行结果与实测验收台账（2026-12-24 全部完成）

所有 Rust 实现与测试均已本地完成并自审通过。全部代码变更保留在本地工作区，**未 git commit、未 git push、未发版、未构建发布镜像、未同步或重启 NAS 容器**。

### Gate G1（通过）
- `rexhub-core` / `rexhub-text` / `rexhub-auth` / `rexhub-system` / `rexhub-p115` / `rexhub-mcp` 联合测试与 clippy 通过。
- `rexhub-text` 全量 golden 向量 100% 硬断言通过（分类 844 组、论坛标题清洗 768 组、pan 目录 1080 组、短剧 token/m3u8/sub 48 组，以及 keywords/pack_bleed/resource_format 额外生成向量）。`p115_vectors.json` 强制存在断言（已去掉缺文件跳过逻辑）。

### Gate G2（全量组装通过）
- `server/rust` 11 个 crate 全部完成；`rexhub-server` 二进制独立编译通过（release 二进制约 44MB），不依赖 Python 进程即可处理全部业务。
- 精确路由归属 `contract/crate_route_ownership.json`：15+35+35+28+63+1 = **177 个 `/api` 端点 + `/health` + `/api/mcp`（GET/POST/DELETE）+ `/api/mcp/guide`**，静态核对零重复零遗漏、同 path shape 跨方法参数名零 matchit 冲突。
- `crates/rexhub-server/tests/app_contract.rs` 实测 178 条 manifest 路由全部命中业务 handler（无路由级 404/405 fallback），`/health` 字段与 Python 完全一致，尾斜杠 307 与自定义 404/405 生效。

### 全工作区质量门禁（主控亲自执行，`CARGO_TARGET_DIR=/tmp/rexhub-target-core`）
- `cargo fmt --all -- --check`：通过。
- `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`：**exit 0 零告警**。
- `cargo test --workspace --locked --offline`：**34 个测试套件、176 项测试全部通过、0 失败**（含官方 Python `mcp` 客户端连接 Rust MCP transport 的 E2E 测试；CI `verify` 中显式创建 Python venv 并安装 `mcp` 保证该测试在干净环境也真实执行不跳过）。
- `cargo build --release --locked -p rexhub-server --offline`：通过。
- 全工作区 grep `todo!` / `unimplemented!` / `std::env::set_var`：**0 处**；无临时 DB/zip/target 产物混入仓库目录。

### Phase 4 实测验证结果
1. **HTTP 契约差分（Python 隔离参考 vs Rust 真二进制，debug 与 release 各跑一轮均一致）**：`tools/run_contract_diff.py`（Rust 进程套 macOS `sandbox-exec` 回环网络沙箱）覆盖主矩阵 198 路由 × 3 角色 + 7 条有会话破坏性的 auth 写接口在各自全新实例对里 × 3 角色 + 15 个静态优先级/深分页/自定义 404/login 探针 + extract start/stop 实时快照结构断言。**非白名单差异 = 0，退出码 0**；仅保留 2 条已显式断言验证的白名单差异（未匹配的 `/api/<unknown>` 在 Rust 返回计划要求的自定义 404 `{"detail":"Not Found"}`，而 Python 因 `app.mount("/api", mcp_http_app)` 挂载副作用返回 MCP 401 或 Starlette 纯文本 404）。沙箱拦截 115 硬编码外网时，仅对 Python requests 与 Rust reqwest 底层网络异常尾巴做归一化（中文前缀如 `无法连接 115：` / `读取云下载任务失败：` / `获取播放直链失败：` 仍严格比对一致）。
2. **MCP 对拍与官方 E2E**：
   - `tools/mcp_diff.py`：官方 Python `mcp` 客户端分别连接 Python 参考与 Rust 二进制，对全部 **23 个只读工具**逐一比对 `isError` 与 `structuredContent`（含 SearXNG 本地 mock 的真实 `web_search` 解析）-> **23/23 完全一致（0 差异）**。
   - `tools/mcp_e2e.py` 对 release 二进制运行 3 组（`sehuatang_boards`、`search_scope`、`media_discover`）：全部输出 `ALL MCP E2E CHECKS PASSED`（401 + `WWW-Authenticate: Bearer`、握手、`serverInfo.name="rexhub"`、23 工具 schema、参数校验 `isError` 信封、工具成功 `structuredContent`、session ping、DELETE 200 与删后 404）。
3. **真实 NAS PostgreSQL 只读对照（14/14 全部一致）**：`tools/pg_readonly_compare.py` 读取本地真实 `meta.db` 只读连接串（强制 `default_transaction_read_only=on`、DSN 带 `statement_timeout`、沙箱仅放行回环与 PG IP/端口），覆盖色花 browse 多页/关键词、resources/search（`ABC`、`SSIS-001`、CJK `中文字幕`、relevance+smart、region=japan_censored、size 排序）、资源详情、Bitmagnet search（default/date）与 detail、prefix 超时时的一致性——**14/14 状态码与规范化响应 100% 一致**。期间实测发现并修复了 3 个只有真 PG 才能发现的 Rust 问题：`name_rank_case_sql` 行尾 `\` 续行吞空格导致 `0WHEN` 语法错误、ORDER BY 局部 `$n` 与候选参数 `$n` 编号冲突重叠未偏移、`publish_date` 的 `NaiveDate` 解码缺失导致 `published_at=null` 与 sqlx 多余 `error returned from database:` 前缀。真实 PG 耗时对照（release 二进制）：`SSIS-001` 搜索 Python 6741ms vs Rust 193ms，`ABC` 1340ms vs 143ms，`中文字幕` 384ms vs 87ms，地区白名单搜索 3285ms vs 690ms，BM 搜索约 197ms vs 1437ms（PG 首轮/缓存波动下的代表性实测）。
4. **流代理与并发压测（`tools/load_soak.py`，已修复脚本内 `concurrent` 参数遮蔽模块的 bug）**：debug 二进制 + `REXHUB_TEST_ALLOW_PRIVATE_PROXY=1` 对本地 Range mock 压测：`/health` 1000 请求、并发 32，0 错误（约 579 rps，p50≈33ms）；`stream_range_and_abort`：Range 206 读满 1MiB **32/32 成功**，中途断连 **32/32 成功**，断连后 mock 端残留打开流 = **0**，`pass: true`（mock 端 stderr 的 BrokenPipe 日志为客户端主动断连的预期现象）。release 构建会忽略 `REXHUB_TEST_ALLOW_PRIVATE_PROXY`（`#[cfg(debug_assertions)]`），生产仍严格 SSRF 公网校验。
5. **真实 115 极低频只读验证（`tools/live_115_readonly.py`，release 二进制）**：从本地真实 `meta.db` 只读模式读取 Cookie（全程不打印 Cookie、文件名或带 token 的 URL），隔离临时 `meta.db`、关闭后台解压 worker，仅以 ≥1.2s 间隔串行发 **3 个 HTTP GET**：
   - `GET /api/pan/account` -> 200，`status="ok"`（349ms，返回账号容量等字段）；
   - `GET /api/pan/list?cid=0&offset=0&limit=10` -> 200，根目录 `total=8`、返回 8 个条目及预期字段键（250ms）；
   - `GET /api/pan/cloud?stat=0&page=1&page_size=10` -> 200，`tasks` 返回 10 条、含 `counts`/`quota`（288ms）。
   - **未在真实 115 网盘执行任何上传、转存、移动、删除、改名或扫码写入操作**；写路径与分享分页、扫码、直链、转存目录规则均由本地 mock 协议测试覆盖（`rexhub-p115` 19 测试、`rexhub-pan` 15 测试）。直链 `download_url` 真实 CDN 拉流未自动拉取（避免访问真实个人文件内容）。
6. **纯函数性能基准（release，同语料 1 万次）**：`classify_maker_kind` Rust **41.48ms** vs Python 基线 **4411.14ms**，加速 **106.34 倍**（`LazyLock` 静态预编译正则与 AC 自动机）；`clean_forum_zh_title` 约 254.5ms（约为 Python 基线的 4.03 倍速）。
7. **Python 参考与前端回归**：`server/api` 40 项 Python unittest 全绿；`server/web` `npx tsc --noEmit` 通过。

### Phase 5 交付物与已知边界（如实说明）
- 已更新 `server/Dockerfile`（Rust 多阶段 `--release --locked` 构建 -> Debian bookworm-slim + Node 22 + supervisor，不装 Python、不复制 `/app/api`）、`server/docker/supervisord.conf`（守护 `/usr/local/bin/rexhub-server` 与 Next，`stopwaitsecs=25`）、`server/.dockerignore`、`.gitignore`、`server/docker-compose.yml` 与 `deploy/docker-compose.rexhub.yml`（`stop_grace_period: 30s` + json-file `20m`×`3` 日志轮转）、`.github/workflows/docker-build.yml`（`verify` 测试/clippy/fmt/tsc 门禁 `needs: verify` 后才登录推送镜像）、`README.md`、`server/scripts/dev.sh` 与 `server/package.json`。
- **未执行 `docker build`**：本机没有 Docker CLI / daemon（`docker: command not found`）。已对 Dockerfile `COPY` 源路径、YAML 语法、`Cargo.lock` 与 `--locked --offline` 本地 release 构建做等价验证；首次在装有 Docker 的环境构建时若基础镜像拉取慢需正常联网拉取 `rust:1-bookworm` 与 crates。当前仅声明验证 `linux/amd64`（arm64 未实测）。
- **RAR 解压外部工具**：与当前 Python 容器一致，镜像未内置 `unrar`；Rust 侧 zip 用 `zip` crate（AES/ZipCrypto）、7z 用 `sevenz-rust2`（含 AES256），RAR 若系统提供 `unrar` 则受控调用，否则返回明确中文失败错误，绝不伪造成功。
- **保留 `server/api` Python 源码**作历史参考与差分基线；生产镜像、supervisord 与 CI 生产路径均不再运行 Python uvicorn。初版交付时本机 8020（Python `--reload`）/3020（Next）曾保持原样；随后按用户指令完成「只可以更优不可变差」深度对拍并已在本机将 **8020 正式切换为 Rust release 二进制**（3020 Next 保持原进程未中断），详见第 6 节。

---

## 6. 二轮深化验收：只可以更优不可变差、统一 `drive115` 与本机切换台账（2026-12-24）

本轮响应用户三条追加指令：① 本机切换 Rust 后端；② 全面对比 Rust 比 Python「差一点」的地方并补齐，只可以更优不可变差；③ 115 网盘统一收口到 `drive115` 模块，并在现成第三方库源码基础上加功能改造。全程仅在本地实现与验证，**未 git commit、未 git push、未发版、未构建发布镜像、未部署 NAS**。

### 6.1 统一 115 模块 `drive115`（crate 由 `rexhub-p115` 更名 `rexhub-drive115`）

- **第三方库事实核查**：crates.io 不存在名为 `drive115` 的 crate（404），实际存在的第三方 Rust 115 客户端为 **`driver115`**（v0.2.2，MIT，仓库 `github.com/dydydd/driver115`）；Python 侧成熟第三方库为 `p115client`（本机 `0.0.9.7.2`）。用户选定路线：**把 `driver115` 源码收进项目改造**。
- **vendor 收编**：`rexhub-drive115/src/vendor115/` 收录 `driver115` v0.2.2 完整源码 fork（commit `2b17904e42843d574db8b78c1ab6e4b109f082f9`），保留原 `LICENSE`（MIT，归属 `dydydd <admin@lidream.cn>`）与 `VENDORED_FROM.txt` 出处记录。
- **在 vendor 源码上叠加的功能**：
  - 全部 HTTP 请求（含 vendor 302 特殊分支）经 `VendorBuilder` 进入统一 `execute_gated` 风控闸门：共享并发 `Semaphore`、令牌间隔限速、911 熔断冷却、CookieStore Set-Cookie 合并与持久化状态共享（`P115Client::vendor()` 共享 `Arc<ClientInner>`）。
  - 支持域名注入（`base_override` 与 `P115Endpoints` 字段级覆盖 `appversion/life/q/note` 等），可在离线 mock 下测试全部 vendor 路径，生产默认严格指向 115 官方域名。
  - `P115Client` 高层方法（`list_files`、`mkdir`、`rename`/`batch_rename`、`move_files`、`copy_files`、`delete_files`、`file_info`、`user_info`、`space_info`、`files_index_info`、share 系列、`offline_list/delete/clear`、`qr_start/status/complete`）真实委托 vendor `*_raw` 函数执行；同时保留与 Python `p115client` 对齐的 `offline_add_tasks`（签名/分批/动态 UA/RSA lixianssp）、`download_url`/`play_url` 与 20GB 流式 `upload_file`（避免 vendor 实现丢签名/UA 或把大文件读入内存导致变差）。
  - 统一门面 `drive115::drive115` 与包名 `rexhub-drive115` 对外收口，`pan` 及业务层只依赖 `rexhub-drive115`，不散落直连 115。
- **对齐 `p115client` 补齐的「差一点」**（均在 vendor/自研合并层实现）：
  - 动态 iOS UA（`ua.rs`）：从 `appversion.115.com/.../getMultiVer` 拉 `115wangpan_iOS.version_code` 缓存 1h，失败回退 `36.2.20`（原先 Rust 写死 `36.2.20`），用于客户端 UA、`play_url`、缩略图请求头。
  - 缩略图 `get_pic_url`（`pic_url.rs`）：对齐 `p115client.tool.download.get_pic_url` 的 `life_v1`/`life_v2`/`note_v1`/`note_v2` 四接口轮转与失败兜底、`formalize_sha1`（含 `fhnabc_` 等前缀规则，URL 补 `&i=1`），图片下载支持 `library` 代理与 `proxyTargets["115"]`、走共享 HTTP 连接池，响应 `Cache-Control: private, max-age=86400`。
  - 云下载改走真实抓包接口 `lixianssp`（`lixianssp.rs`）：`POST /lixianssp/` RSA 加密 form `data` + `rsa_decrypt` 回填响应（原先误调明文 open 接口）。
  - `/api/pan/offline` 对齐 Python `add_offline_tasks` 完整逻辑（`offline_web.rs`：`?ct=offline&ac=space` 签名、15 条分批、批次间隔 400ms、lixian 主用 + clouddownload 回退、`perUrl` 失败项、`10008` soft-ok、`infoHashes` 并集、中文 message）；body 参数 422 校验先于管理员鉴权（对齐 FastAPI handler 内手动 `require_admin` 语义）。
  - 扫码 `qrcode/start` 返回真实 SVG data URI `qrImage`（`qrcode` crate，原先为 null 会导致前端扫码卡无图）；`list` 网络错误 detail 包装 `无法连接 115：…`；解压预览对齐 Python 网络异常 HTTP 500 `text/plain` `Internal Server Error`。

### 6.2 四个业务域「富非空数据成功路径」差分（不再用空 mock 掩盖差异）

| 域 | 脚本与覆盖 | 富数据与流式覆盖 | 非白名单差异 |
| --- | --- | --- | --- |
| search | `tools/rich_diff_search.py` | **275 用例**（163 `rich_200` 其中 146 非空 200、97 error、15 boundary），覆盖 **28/28 路由**，含 25s 预算部分源超时降级 `sourceErrors` | **0**（复跑确认） |
| media | `tools/rich_diff_media.py` | **363 用例**（富非空 200、7 条 NDJSON `streams/live` 逐行顺序比对、5 条 m3u8 HMAC 签名、11 条二进制/Range 206、错误/边界/RBAC，含网络搜索设置 GET/PUT 权限与保存回显），含上游请求多重集比对；覆盖 **63/63 路由** | **0**（复跑确认，3 处显式环境白名单） |
| system + auth | `tools/rich_diff_sysauth.py`（独立 examples `diff_system.rs`/`diff_auth.rs`） | **410 对请求**（两侧 820 次 HTTP，覆盖 50/50 端点），187 个双侧非空 200/201、31 项 SQLite/文件权限(`0600`)/落盘 JSON 断言、50 次上游请求方法/路径/query/body/鉴权头一致性比对 | **0**（core 改动后复跑确认，仅 13 次严格校验的显式驱动/解析器错误尾白名单） |

system 测试中硬编码上游地址仅通过**未设置即严格使用原常量**的进程级环境变量（`REXHUB_TMDB_TEST_ENDPOINT`、`REXHUB_ICON_JSDELIVR_*`、`REXHUB_ICON_GITHUB_RAW`、`REXHUB_PROXY_SAMPLE_URLS`）在测试子进程注入本地 mock；它们不是 UI 配置项，生产未设置，当前 8020 运行进程也未设置，不存在假配置/假实现。

### 6.3 深度对拍修复的主要「比 Python 差一点」问题（摘要）

- **115 / pan**：见 6.1（动态 UA、缩略图四接口轮转与 `fhn` 前缀、lixianssp RSA、离线分批完整语义、扫码 SVG、代理与预览 500 等）。
- **search**：重复 query 参数取最后值（Starlette `QueryParams.get` 语义）；深翻页 `offset>10000` 直接返回 200 空页（`total_count:10000`）防溢出；无时区 ISO `T` 解析与 `publishedAt` 按原时区偏移取日期；CloudSaver `&nbsp;` 解码为 NBSP（`\u{00A0}`）而非普通空格、实体补齐与 `or` 真值回退、`cursors` 保序 `Vec` 替代随机 `HashMap`、login 读 `timeoutSec`；P2P `error or message` 回退；原生 `/api/search` `link_password` 优先级 `password > pwd > code`、端口 0 不拼 `:0`；422 Pydantic 单复数/char 位置/float/bool lax/拒科学计数法 `"1e1"`；`avdb/health` 缺 key `configured:false`；纯空白 scope 词 HTTP 500；`prefix-range refresh=1` 503。
- **media**：MorePlay `streams/live` 改为单共享 reqwest client + 每站 worker + `FuturesUnordered` 逐线路即时下发（原先整站 `join_all` 按 token 顺序延迟吐出）；`play_tokens` 空串名称不误替换「猫源」；`_fetch_detail` 空 list 回退与 `load_sites` 不查 HTTP 状态直接解析目录；短剧 `episodeCount` truthy 回退与负数不钳 0、`probe_hub` 对 `health.ok is False` 返回 `{"ok":false,"message":"健康检查未通过"}`、brand 文件响应补 `accept-ranges: bytes`；服务媒体 `text/*` 自动补 `; charset=utf-8`；`makers/image` `w=0` 传 `w=` 空参、`hasCnsub` 与 `play_sources` falsy 回退；多处 query/body 校验与鉴权先后顺序对齐 FastAPI。
- **system + auth**：登录/注册限流 `Retry-After` 固定为窗口秒数（60/600）而非递减剩余秒；422 按模型字段声明顺序收集全部字段错误（含 FastAPI alias `apiKey` 等、数组下标字符串化）、精确区分 `string_type`/`int_parsing`/`int_from_float`/`bool_parsing`/`bool_type`/`dict_type`/`list_type`/空 body `missing`/非法 JSON `json_invalid`/非对象 `model_attributes_type`，路径参数错误 `int_parsing`；reqwest 错误 cause chain 解析使代理/TMDB 连接失败准确映射为 Python 的 `无法连接代理或目标站超时`；PG 备份 `open_backup_pool` 先单条直连探测不可达即快速失败（不再 pool timeout 重试 15s）；备份 `manifest.json` 非对象时对齐 Python AttributeError 的 500 文案。
- **core 跨 crate 统一修正**：`core::response::validation_detail` 移除误加的 `bool_type`/`float_type` 中文类型模板分支，与 `app/main.py:_validation_message` 完全一致（仅 `string_type`/`int_type`/`list_type`/`dict_type` 走 `参数类型不正确：…`）；`core::serde_util::QueryMap::get` 由取第一个值改为取**最后**一个值，严格匹配 Starlette `QueryParams.get`（已实测 `QueryParams('a=1&b=2&a=3').get('a') == '3'`），同步更新原错误断言为 `page=2&page=5 -> 5`。

### 6.4 全工作区质量门禁与基础回归（全部合并后最终实测）

- `cargo fmt --all -- --check`：**通过**。
- `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`：**退出码 0，零告警**（含所有 examples 与 tests）。
- `cargo test --workspace --locked --offline`：**全部通过（212 项测试，0 失败）**（初版为 176 项，净增 36 项回归测试）。
- `cargo build --release --locked -p rexhub-server --offline`：**通过**，产物 `/tmp/rexhub-target-core/release/rexhub-server`（约 44MB）。
- 回归（针对上述最终 release 二进制）：
  - `run_contract_diff.py`：非白名单差异 **0**（2 条既定自定义 404 白名单），退出码 0。
  - `mcp_diff.py`：**0/23** 工具差异。
  - `pg_readonly_compare.py`：真实 NAS PG 只读对照 **14/14 一致**。
  - `live_115_readonly.py`：真实 115 只读 **3/3 HTTP 200**（`pan/account` 526ms、`pan/list` 202ms、`pan/cloud` 300ms），全程未做任何 115 写操作。

### 6.5 本机 8020 正式由 Python 切换为 Rust

- **原 Python 进程**：`uvicorn app.main:app --host 0.0.0.0 --port 8020 --reload`（reloader PID 14842、worker 子进程 PID 7390、外层 shell 14840），已发 SIGTERM 优雅停止，8020 端口完全释放。
- **Rust 接管进程**：`/tmp/rexhub-target-core/release/rexhub-server`（PID **90500**），监听 `0.0.0.0:8020`（与原 Python 监听所有网卡一致），环境变量：
  - `REXHUB_APP_ROOT=/Volumes/vol1T/project/RexHub/server`
  - `REXHUB_DATA_DIR=/Volumes/vol1T/project/RexHub/server/data/rexhub`
  - `SNS_META_DB=/Volumes/vol1T/project/RexHub/server/data/meta.db`
  - `REXHUB_BIND_ADDR=0.0.0.0:8020`，`RUST_LOG=info`
  - 后台 pan worker 正常开启（Python 已停，无双实例消费）；`/health` 返回 `{"ok":true,"service":"rexhub-api","rexhub_version":"1.0.11",...}`。
  - 当前进程由 Trae 会话后台任务（`ykvshseesh`）托管常驻（曾测试 `nohup` 在交互 Shell 工具调用结束时被回收，故改用托管后台任务）。若 Mac 重启或该后台任务被终止，在终端执行以下命令即可独立常驻重启：
    `REXHUB_APP_ROOT=/Volumes/vol1T/project/RexHub/server REXHUB_DATA_DIR=/Volumes/vol1T/project/RexHub/server/data/rexhub SNS_META_DB=/Volumes/vol1T/project/RexHub/server/data/meta.db REXHUB_BIND_ADDR=0.0.0.0:8020 nohup /tmp/rexhub-target-core/release/rexhub-server >/tmp/rexhub-rust-8020.log 2>&1 &`
- **切换前后同 session token 真实对拍**：在 `meta.db` 临时插入一条管理员 session，先在 Python 采集 16 个只读端点基线，切到 Rust 后用**同一 token**（验证登录态跨后端延续）复测并比对：
  - **16/16 端点两侧均 HTTP 200**（含真实 PG browse/搜索、115 `pan/account` 与 `pan/list`、MCP guide、makers tags 等）。
  - 仅 2 处非代码差异，均已核实为运行时易变值：`/api/services` 实时探测 `latency` 毫秒数（9ms→5ms）；115 `pan/account` 头像 URL 自带的每次请求缓存戳 `?_t=`（对应请求发起时间，其余头像地址与字段完全一致）。
  - **Next 3020（原 PID 69829）未中断**，反代 Rust 验证通过：`http://127.0.0.1:3020/api/auth/status` 200、`http://127.0.0.1:3020/api/pan/account` 200，首页 `/` 200。
  - 临时 session 已按精确 `token_hash` 删除（`sessions` 行数 14→13，原有真实会话零影响），`/tmp` 下 token 文件已删除。

### 6.6 五 Tab 逐页深度审核与按文档顺序修复（本轮本地完成，未提交/未发版/未部署 NAS）

- 审计与执行依据：`docs/page-by-page-audit-and-fix-plan.md`（先完整落盘搜索/影视/片商/短剧/更多 5 页全部确认项与修复方案，再严格按页序与页内顺序逐项修复并回填附录 B 台账）。
- 关键改动范围：
  - 搜索（T0）：色花发布时间排序、CloudSaver 游标稳定去重、搜索来源 `saveSrc`/`mk` 显式目录标识与浮层 history 修复。
  - 影视（T1）：TMDB 影人精确姓名匹配 + 服务端全量拉页、详情缓存不写临时回退结果、中文/日/韩原语言多词搜索拆分、MorePlay 季标签与并发 token 独立建连（修复 hyper HTTP/1 连接池合并导致慢 token 串行阻塞快 token）、媒体流 m3u8 分片/key 重写与完整 200 清单、封面代理走面板代理且修复裸 `/path` TMDB 图地址。
  - 片商（T2）：115 转存厂牌分类接入板块地区 `regionByKey` 消歧、板块列表 section 标题与数量角标、合并基本组单行筛选、最近浏览立即刷新、browse 超时中文 detail（Py/Rs）。
  - 短剧（T3）：流式代理只限连接与读空闲超时不限整段时长、流 HLS 不带 Range 且返回完整 200 清单、`routeId` 跨源同名消歧、`py_int`/`endpoint({})`/`probe` 分块读取/`search_all` 空源跳过等 Py/Rs 对齐、短剧出站代理按 `proxyTargets.shortdrama` 且内网直连、`DramaVideo` hls.js 限次恢复与重试 UI、榜单 `filter` 筛选、多季切换、搜索竞态/URL 同步/重试/清空、预设参数清理之外的 SVG 最小消毒与 `09-drama.css` 4 档字号整改。
  - 更多（T4）：115 解压 `run_queue` 改云端/本地双 worker 并发（`tokio::join!` + lane 精确领取 + `watch` 完成通知），CS 测试非法草稿地址拒绝静默回退（Py/Rs），网络代理 `proxyScheme` 保持 socks5（Py/Rs）与端口解析，`githubMirror` 接入图标真实拉取（Py/Rs），网络搜索切 provider 防旧 Key 串用（Py/Rs），普通用户隐藏 115 解压 tab/禁用图标库写按钮，115 测试连接不提前解锁工作台、Cookie 去 onBlur 自动保存补显式保存按钮、扫码过期终态文案、MorePlay 保存后重拉站源、六区目录清除回默认与目录 `offset`/`hasMore` 分页加载更多（Py/Rs），设置与 115/登录 CSS 按 UI 规则收敛。
- 最终门禁（2026-12-24 本机实测）：
  - `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 退出码 0；`cargo test --workspace --locked --offline` **37 套件 229 项全过 0 失败**；`cargo build --release --locked -p rexhub-server --offline` 通过。
  - Python 参考 `.venv` 标准库 `unittest discover` **40/40 OK**（venv 未安装 pytest）。
  - 差分：`rich_diff_search` 275 例、`rich_diff_media` 363 例、`rich_diff_sysauth` 410 对、`run_contract_diff`（0 未分类）、`mcp_diff`（0/23）全部 **0 非白名单差异**。
  - 本机 8020 已运行最终 release 二进制（`/tmp/rexhub-target-core/release/rexhub-server`），Next 3020 未中断且反代正常；Chrome 实测五 Tab 切换、短剧真实起播、管理员与普通用户 RBAC 与预设交互通过。
  - 硬约束保持：仅本地修改，**未 `git commit`、未 `git push`、未构建发布镜像、未同步或重启 NAS 容器**。
