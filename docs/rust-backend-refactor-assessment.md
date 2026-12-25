# RexHub 后端 Rust 重构整体审核评估与实施蓝图

> 审核日期：2026-12-23  
> 代码基线：`v1.0.11`，提交 `0e89a7f`（审计前工作区干净）  
> 审核范围：`server/api` Python 后端为主，联动核对 `server/web`（PWA）、`ios`、Docker/Compose、CI、MCP 与外部存储格式  
> 审核方式：源码与 AST 静态分析、FastAPI 运行时 `app.openapi()` 展开核验、离线单测、本机隔离微基准与 `cProfile` 采样、crates.io 实时元数据查询  
> 边界说明：本次**未修改任何业务代码、未连接 NAS 压测、未对 115 发起自动化写入测试**。文中的性能数字除明确标注的本地基线外均为「验收目标」，不是未经验证的收益承诺。  
> 执行约束：遵循仓库原则——先在本地验证、不自动提交、不发版、不部署 NAS，只有在明确要求后才发布；核心业务不变量先落成文档再写实现；不新增无效配置项。

---

## 1. 结论先行

### 1.1 总体判断

**值得用 Rust 重构后端，但不适合一次性推倒重写后直接切换生产流量。**

最合适的终态是：**Rust 模块化单体（Axum + Tokio）承载全部 HTTP 与 MCP 业务**，而不是拆成多个互相调用的微服务；最合适的迁移方式是 **契约冻结 + Python 先行止血 + Rust 占主端口渐进绞杀（Strangler）+ 按状态归属域整体切换 + 115 窄接口有界自研**。

推荐路线的五个核心决策：

1. **终态采用 Rust 模块化单体**：对外的 Next.js（`3020`）保持不变，Rust API 最终绑定 `127.0.0.1:8020`，内部按业务域分 crate/module，通过单进程共享连接池、配置快照和任务协调器工作。
2. **过渡期让 Rust 监听 `8020`，未迁移路由流式回退到 `127.0.0.1:8021` 的 Python**：
   - Next 的 `/api/:path*` rewrite 完全不改，PWA 和 iOS 无感；
   - 路由归属按「业务域/路由表」静态切换，**禁止根据请求失败或超时把非幂等请求自动重放到 Python**（否则一次 115 转存/离线添加可能被重复执行）；
   - Python 只是临时回退实例，**不作为长期双后端共存架构**。
3. **不按「看起来简单」切接口，而按「共享状态单写者」切业务域**：
   - 设置写入、DSN 连接池重建、解压后台队列、FlareSolverr 会话监控、PG 备份进度等机制都绑定进程内状态或钩子；
   - 每个状态域在任意时刻只能有一个写者/执行者，跨进程只靠 SQLite WAL、文件锁和显式版本号协调。
4. **115 不依赖未成熟 crate，也不照搬整个 `p115client`，而是自研窄接口客户端**：
   - `p115client` 包本身约 5.65 万行、552 个公开方法，但 RexHub 实际只用约 18 类能力，且大量云下载/目录 WebAPI 已经是 `app/p115/` 内的直接 HTTP 调用；
   - 关键加密与上传辅助包 `p115cipher`、`p115pickcode`、`p115oss` 在本机环境中均为**纯 Python 源码**（含 NIST P-224 ECDH、AES-CBC/PKCS#7、LZ4、自定义 RSA/XOR 与上传签名），可离线逐行移植并用测试向量验证，不需要先碰真实 115 接口；
   - 真正的长期风险不是算法黑盒，而是 **115 上游风控、UA/参数绑定、稳定点缓存与任务节流**，Rust 客户端必须把限流与配额收敛到统一出口。
5. **把「功能一致」定义成可执行的黑盒契约，而不是只看 OpenAPI 路径数**：
   - 当前只有 73 个操作声明返回 `Envelope`，其余是裸 JSON、其他模型、NDJSON、流或文件；
   - 同一个 JSON 里混有 camelCase 和 snake_case 字段（例如 `folderCid` 与 `total_count` 同时出现）；
   - 大量 `require_admin` 在函数体内调用，OpenAPI 看不出来；
   - FastAPI 与 Axum 在 `HEAD` 方法、尾斜杠 `307` 跳转、`404`/`422` 响应体、Pydantic 宽松类型转换上默认行为不同。以上全部纳入差分测试。

### 1.2 四种候选方案对比

| 方案 | 功能等价风险 | 性能与资源上限 | 状态一致性风险 | 部署与运维 | 结论 |
|---|---|---|---|---|---|
| A. 一次性全量重写、停 Python 直接替换 | 极高：177 个 `/api` 操作 + MCP 会话 + 大量隐式契约同时重写 | 上限高，但未经对拍容易「快但行为错」 | 首次切换集中爆发 | 单次镜像切换简单，但回滚范围巨大 | **不建议直接采用** |
| B. 长期 Rust 微服务 + Python 主后端双跑 | 中高：跨服务模型与错误转换长期漂移 | 部分链路变快，但跨进程调用抵消部分收益 | **高**：3s 配置缓存、change hook、JSON 文件、后台队列双写/双跑 | 两套依赖常驻，`2g` 内存容器内争抢；arm64 仍被 Python 依赖牵制 | **不建议作为终态**，仅短期过渡 |
| C. PyO3/maturin 把 Rust 编译成 Python 扩展 | 最低：HTTP、认证、MCP、存储完全不动 | 只加速纯计算；Python 线程池、取消不生效、同步流代理瓶颈仍在 | 最低 | 镜像仍带 Python，wheel 要匹配 cp312/glibc/CPU 架构 | **可选战术过渡**，非全 Rust 终态捷径 |
| D. **Rust 模块化单体 + 同容器临时回退代理（渐进绞杀）** | **可控**：按域对拍通过后逐块切流 | **高**：Tokio 真取消、共享连接池、无 GIL 纯 CPU 并发、流式背压 | **中且可设计消除**：靠单写者矩阵和整域切换 | 过渡期同容器多一个进程；终态删除 Python 运行时 | **推荐采用** |

### 1.3 一句话 ROI 判断

- 如果只想要「更快、更省内存、arm64 可构建」，**并不需要先重写全部后端**：删除未使用的 `quickjs`/`esprima`、补齐 SQLite 连接池与事务、修复流代理每请求新建 `httpx.Client`、限制深分页、优化分类正则，就能在 Python 里先拿走相当一部分收益。
- 如果还想要「长期可维护、强类型契约、原生异步取消、低内存多流并发、摆脱 Python/线程池/后台线程混用」，那么 Rust 模块化单体是值得投入的方向，且应借重构把 **SQL 慢查询、业务聚合规则、契约类型** 一并理顺，而不是逐行直译 Python。

---

## 2. 现有后端真实基线（已核验）

### 2.1 运行拓扑与部署形态

当前不是多服务微服务，而是**单容器、单 Python API worker、Next.js 反代**：

```text
浏览器 / PWA / iOS / DSH
        │  对外仅暴露 3020
        ▼
Next.js 16 standalone（0.0.0.0:3020）
  /api/:path* -> rewrite 到 API_INTERNAL_BASE（proxyTimeout 3,600,000 ms）
        │
        ▼
Uvicorn 单进程单 worker（127.0.0.1:8020，FastAPI）
  lifespan：init_db -> seed settings -> prune sessions
            -> start_flare_monitor -> rexhub_mcp.session_manager.run()
        ├── SQLite meta.db（WAL，会话/用户/Key/配置/限流/磁力文件缓存）
        ├── PostgreSQL（资源库 / Bitmagnet，可选外部服务）
        ├── data/rexhub/*.json（0600 原子替换 + flock，部分单进程内存假设）
        └── 外部服务（115、AVDB、CloudSaver、P2P Search、MoviePilot、MorePlay、网络搜索…）
```

证据文件：

- `server/docker/supervisord.conf`：同时托管 `api`（uvicorn `127.0.0.1:8020`，无 `--workers`）和 `web`（`node server.js`）。
- `server/web/next.config.ts:59-66`：`/api/:path*` 原样转发，`experimental.proxyTimeout = 3_600_000`；`reactStrictMode: false`（项目刻意关闭双挂载）。
- `server/Dockerfile:19-66`：运行层是 `python:3.12-slim-bookworm` + Node 22 + supervisor + `libvips42`；未安装 `unrar` / `unar` / `p7zip` / `libarchive-tools`。
- `server/docker/healthcheck.sh`：依次 `curl` Web 首页和 `8020/health`；`/health` 只返回进程信息与元库标签，不检查 PG、115、后台 worker。
- `server/docker-compose.yml` 与 `deploy/nas-docker-compose.yml`：内存上限 `2g`、`nofile=65535`；**仓库模板均未写入 `stop_grace_period` 和日志轮转**（此前 NAS 上的这两项优化只落在 NAS 本地 Compose，未回填仓库模板，下次按仓库模板重建会回退）。
- `.github/workflows/docker-build.yml`：只构建并推送 `linux/amd64` 镜像，**推送前没有运行后端测试或前端类型检查 job**；注释把仅 amd64 归因于 `quickjs` 无 arm64 wheel。

### 2.2 代码规模与耦合度

`server/api/app/` 下共 **147 个 `.py` 文件、37,652 行代码**：

| 一级/二级业务域 | 文件数 | 行数 | 主要内容 |
|---|---:|---:|---|
| `search` | 47 | 12,014 | PG 浏览/搜索、聚合 scope、Bitmagnet/AVDB/CS/P2P、番号解析、标题清洗、磁力元数据 |
| `core` | 31 | 6,820 | 配置存储、出站代理/Flare、MoviePilot、MorePlay、DB 设置与 PG 备份、流代理 |
| `p115` | 13 | 4,427 | 云下载/离线、分享、二维码登录、直链/上传辅助、解压状态机与 worker |
| `rexhub/routers` | 9 | 4,108 | 网盘、短剧、设置、媒体代理、服务、管理、搜索等路由 |
| `rexhub`（根模块） | 10 | 2,124 | `pan115.py`、目录映射、JSON 状态存储、签名/配置等 |
| `mcp_api` | 6 | 1,936 | 23 个只读 MCP 工具、Streamable HTTP 与 Bearer 鉴权 |
| `prefix` | 13 | 1,812 | 番号前缀范围、封面映射、库扫描上限 |
| `makers` | 4 | 1,779 | AVDB 片商/榜单/演员/片单/种子聚合 |
| `rexhub/resource_search` | 9 | 1,505 | 另一套基于 `asyncpg` 的资源检索与编排 |
| `auth` | 3 | 877 | 用户、会话、API Key、bcrypt、限流与 Cookie |
| `app` 根文件 | 2 | 250 | `main.py` 等 |
| **合计** | **147** | **37,652** | |

结构问题：

- **大文件多**：超过 700 行的文件 15 个；≥100 行的函数 27 个。最大文件包括：
  - `p115/extract_worker.py` 1293 行
  - `rexhub/routers/shortdrama.py` 1281 行
  - `makers/service.py` 1242 行
  - `core/moviepilot_routes.py` 991 行
  - `rexhub/pan115.py` 963 行
- **最长函数直接对应核心检索与工具链**：
  - `search/resource_service/browse.py:97` `browse_resources`：**483 行**
  - `search/resource_service/search.py:189` `search_resources`：**386 行**
  - `search/bitmagnet_client.py:593` `search`：246 行
  - `search/forum_title/clean.py:281` `clean_forum_zh_title`：212 行
- **横向耦合**：内部模块 import 有向对约 355 个；`core/settings_store.py` 被 24 个模块引用，`auth/routes.py` 被 19 个模块引用（鉴权依赖定义在路由模块里）。MCP 工具直接复用内部 service 函数，只暴露只读子集。

### 2.3 API 数量、响应外壳与路由陷阱

通过运行时 `app.openapi()` 展开（不是数装饰器文本，也不是看顶层 `app.routes`）实测：

- OpenAPI 业务路径 **158 条**，方法-路径操作共 **178 个**：
  - `/api` 下：**177 个方法-路径对，157 条不同路径**；
  - `/health`：1 个 GET；
  - 不含 `/docs`、`/redoc`、`/openapi.json` 等文档路由。
- 另有挂载在 `/api` 下的 **MCP Streamable HTTP 子应用**：内部路径 `/mcp`，即对外 `/api/mcp`（POST/GET/DELETE），以及先注册的 `/api/mcp/guide`。
- `/api` 方法分布与各域数量：

| 业务组 | `/api` 操作数 | 代表路径前缀 |
|---|---:|---|
| 认证与用户/API Key | 15 | `/api/auth/*` |
| 常规设置（含 115 扫码、图标库、网络搜索） | 34 | `/api/settings/*` |
| 外部 PG 连接与备份（两套工厂各 8） | 16 | `/api/settings/{resource-db,bitmagnet-db}/*` |
| 色花资源库/磁力/聚合/服务搜索 | 15 | `/api/browse`、`/api/resources/*`、`/api/magnet/*`、`/api/search*` |
| AVDB / CloudSaver / P2P Search 非设置接口 | 7 | `/api/avdb/*`、`/api/cloudsaver/*`、`/api/p2psearch/*` |
| MoviePilot 与 MorePlay 非设置接口 | 15 | `/api/moviepilot/*`、`/api/media/moreplay*`、`/api/moreplay/*` |
| AVDB 片商/榜单/演员/片单 | 25 | `/api/makers/*` |
| 115 网盘、云下载、上传、解压 | 27 | `/api/pan/*` |
| 短剧站点/目录/搜索/播放/流 | 14 | `/api/shortdrama/*` |
| 服务管理、封面与媒体流代理、后台探活 | 8 | `/api/services/*`、`/api/media/*`、`/api/admin/*` |
| MCP 指南 | 1 | `/api/mcp/guide` |
| **合计** | **177** | |

**响应外壳（OpenAPI 200 响应实测统计）**：

- `Envelope {data, message, status}`：**73** 个操作；
- 裸 object JSON（无 `Envelope` 包装）：**102** 个操作（含 `/health`）；
- 其他 Pydantic 模型引用：**14** 个操作；
- 无标准 JSON 200 schema 的流/文件/`Response`：**16** 个操作。

**必须在契约测试中专门处理的三个框架事实**：

1. **FastAPI 0.162 的延迟 `_IncludedRouter`**：本机环境是 FastAPI `0.162.7`，`include_router` 在 `app.routes` 中放的是 `_IncludedRouter` 占位对象，直接 `len(app.routes)` 只得到 **32**（含占位符、Mount 和文档路由），会严重误判路由数量。契约快照必须通过 `app.openapi()` 或 ASGI 请求解析生成。
2. **依赖版本未完全锁死**：`requirements.txt` 多数包是 `fastapi>=0.115.0`、`httpx>=0.27.0` 这类开放下界，只有 `p115client==0.0.9.7.2` 等少数锁定。不同日期构建出来的镜像，Pydantic/FastAPI 校验细节可能漂移。重构前应先冻结一套 Python 参考环境锁文件。
3. **OpenAPI 看不到函数体内鉴权**：很多 RexHub/MorePlay/媒体代理接口在函数体里手动调用 `require_session(request)` 或 `_require_admin(request)`（例如 `pan.py`、`shortdrama.py`、`media.py:208`）。只看 OpenAPI 安全声明会漏掉管理员门禁。

### 2.4 存储、配置与运行时状态

#### （1）SQLite 元库 `meta.db`

- 默认路径 `server/data/meta.db`（容器 `/app/data/meta.db`），可由 `SNS_META_DB` 覆盖。
- 6 张表：
  - `app_settings(key PK, value_json, updated_at)`：运行时配置真源；
  - `users(id PK, username, password_hash, is_admin, created_at)`：用户名有 `LOWER(username)` 唯一索引；
  - `sessions(id, user_id FK, token_hash UNIQUE, expires_at, created_at, revoked_at)`；
  - `api_tokens(id, user_id FK, name, token_hash UNIQUE, token_prefix, created_at, last_used_at)`；
  - `torrent_file_cache(info_hash PK, files_json, updated_at)`；
  - `rate_limit_hits(scope, key, hit_at)` + 复合索引。
- 连接参数：`PRAGMA foreign_keys=ON`、`busy_timeout=30000`（30 秒），WAL 在初始化时开启；**每次 `connect()` 新开 `sqlite3` 连接，退出上下文不自动 commit/rollback**，靠各调用点显式 `conn.commit()`。
- Schema 演进方式是 `PRAGMA table_info` 后 `ALTER TABLE ADD COLUMN`，**没有 schema 版本表**。
- 时间格式不统一：会话用 `YYYY-MM-DD HH:MM:SS`（UTC 无时区后缀），`app_settings.updated_at` 用 ISO `YYYY-MM-DDTHH:MM:SSZ`。

#### （2）配置加载与 `app_settings` 缓存/钩子

- 引导配置：`config/app.json` 深合并 `app.local.json`；若设置 `SNS_CONFIG` 则只读该单文件。
- 启动播种：`settings` 默认只补缺，不覆盖 SQLite 已有值（除非配置 `seed_settings_on_boot` / `force`）。
- 运行时真源是 SQLite `app_settings`，但 `core/settings_store.py` 有进程内 **3 秒 TTL、上限 128** 的缓存（存原始 JSON 字符串，`get` 时 `loads` 出新对象，等价于防共享污染）。
- **关键机制**：`put_setting` 在写库并失效本进程缓存后，会调用 `register_change_hook` 注册的回调。已核实的钩子包括 `core/outbound_http/proxy.py:67` 的出站代理/Flare 配置缓存失效；而 `get_setting` 的 **TTL 到期重读数据库时不会触发这些 change hook**。
- `update_setting`（`settings_store.py:117-125`）只用**进程内 `threading.RLock`** 包裹读-改-写，跨进程并发写同一 `app_settings` key 存在后写覆盖先写的丢失更新风险。

#### （3）文件与键值状态（迁移兼容重点）

| 路径（相对数据根） | 内容与约束 | 并发/持久化方式 |
|---|---|---|
| `data/rexhub/appearance.json` | 外观与图标库 | `0600`、tmp→replace 原子替换、`.lock` `fcntl.flock` |
| `data/rexhub/network.json` | 代理、GitHub 镜像与 Token | 同上 |
| `data/rexhub/progress.json` | 观看进度（上限 2000 条；仅较新记录覆盖旧记录） | 同上 |
| `data/rexhub/services.json` | NAS 服务卡片与凭据、短剧源配置（含 drama-hub `source_kind`/`api_base`） | 同上 |
| `data/rexhub/115_pan.json` | 115 账号资料/容量缓存，**明确不存 Cookie** | tmp→replace |
| `data/rexhub/stream.key` | 32 字节短剧流签名密钥，`0600` | 必须保留原文件，否则旧签名链接全失效 |
| `data/rexhub/p115cache/pickcode_stable_points.json`、`userkey_stable_points.json` | `p115client` 播放/直链稳定点 KV（`LockedJsonKV`） | 格式与文件锁必须兼容或显式迁移 |
| `data/p115-extract-state.json` | 解压队列状态（节流约 1s 落盘） | 后台 worker 单实例写 |
| `data/meta/cf-clearance.json` | Cloudflare clearance 缓存（0.25s Timer 延迟持久化） | 跨重启复用 Cookie/UA |
| `data/prefix/code-ranges.json` | 前缀上限估算表（种子来自 `maps/prefixes/code-ranges.json`） | 内存 `_doc` + 文件原子写 |
| PG 备份目录（`backups/resource-db`、`backups/bitmagnet`） | 导出/导入 zip，文件可达 GB 级 | `_OP_LOCK` `flock`，但**进度 `_progress` 存进程内存** |

注意 `pg_data_backup.py`：进度查询接口读的是本进程内存字典，而导出/导入锁部分用了跨进程 `flock`。因此 **备份写接口和 `/backups/progress` 查询必须同进程切换**，不能拆开落在不同进程。

#### （4）双套 PG 客户端并存

后端实际同时存在两种 PostgreSQL 访问栈：

1. 主检索栈：同步 `psycopg` + `psycopg_pool`（资源库 min1/max14、Bitmagnet max8，DSN 变化在锁内惰性重建池）；
2. `rexhub/resource_search/`：异步 `asyncpg.create_pool`，按 DSN 缓存并回收闲置池。

迁移到 Rust 时应统一为 `sqlx::PgPool`（PostgreSQL）注册表，按配置代次管理连接池与 `statement_timeout`，消除两套超时、取消与重建语义。

### 2.5 外部依赖与生态耦合度评估

| 外部能力 | 当前实现与协议 | 特殊规则/状态 | Rust 等价难度 |
|---|---|---|---|
| **115 网盘** | 两条线并存：`app/p115/*` 大量直接 `httpx` Cookie WebAPI；`rexhub/pan115.py` 与 `qrlogin.py` 使用 `p115client.P115Client` | Cookie `UID/CID/SEID`；伪造 iOS UA 并取 `115wangpan_ios` 版本；扫码 app 默认 `alipaymini`；`UID_TO_STABLE_POINT`/`UID_TO_USER_KEY` KV；离线批次与间隔（见 `offline.py` 15/批 + 0.4s）；errno 中文映射与 soft-ok `{0,10008}` | **高（可控，需专项）** |
| **115 本地/云解压** | 云端串行解压 + 服务端下载后用 `py7zr`/`rarfile` 本地解压再回传 | 单实例多 daemon 线程 + `Event` 协调；状态 JSON；`rename_after_save` 延迟改名轮询 | **高**：队列状态机、加密归档、外部解压工具与超时清理 |
| **色花堂资源库 / Bitmagnet** | 外部 PG 查询 + `article_resources` 等资源模型 | `publish_date` 排序、帖子聚合、`row_index` 资源数、中文 ILIKE + 可选 `cjk_bigrams` GIN 优化 | **中**：SQL 结果映射与性能调优比语言更关键 |
| **AVDB** | HTTP，`X-API-Key`；异常映射 502 | 榜单、演员、片商、片单、种子与播放源聚合；片商标识映射 | **中低**：HTTP 适配 + 缓存/分页 |
| **CloudSaver / P2P Search** | HTTP JSON；CS 部分正则清理文本 | P2P 默认等待 5s、15s 结果缓存（上限 128）、上游无发布时间因此跳过时间筛选 | **低**：非常适合第一批 Rust 化 |
| **MoviePilot / TMDB / 豆瓣 / Bangumi** | HTTP 代理与媒体/种子接口；部分请求新建同步 `httpx.Client` | 影视搜索「中文标题 + 原语言标题」（日文/韩文等原语言都保留，中文逗号拼接，后端拆词合并）；所有影人优先姓名精确匹配 TMDB（高人气优先）→ 拉全部参演分页，失败才回退原源 | **中**：TMDB 匹配与多页聚合规则需严格对齐 |
| **MorePlay / 短剧 drama-hub** | HTTP 适配 + TVBox 站点解析 + NDJSON 流式搜索 + 播放代理解析 | NDJSON `site`/`done` 紧凑 JSON 行；HLS m3u8 内地址重写为 RexHub 代理并附 HMAC `token`；签名密钥 `stream.key` | **中**：流取消、URL 重写与分片透传 |
| **FlareSolverr / 出站代理** | Flare 仅作 CF 兜底；代理/GitHub 镜像配置；clearance 缓存 | `_flare_lock` 内 `time.sleep` 间隔限速并执行多次上游请求（`flare.py:314-338`），并发串行化；Flare monitor 用 daemon `Timer` 每 30s 回收孤儿会话 | **中**：异步限速器 + 可取消等待 + 单实例监控归属 |
| **MCP 服务** | 官方 Python `mcp` SDK `streamable_http_app` | 固定 `/api/mcp`；`json_response=True`、`stateless_http=False`（有状态 `Mcp-Session-Id`）；23 个只读工具；Bearer 支持静态 `REXHUB_MCP_TOKEN` 或有效会话/API Key | **中**：`rmcp` 官方 Rust SDK 已成熟，但会话/响应模式必须与 DSH 实测对齐 |

### 2.6 测试、CI 与文档现状

- **后端测试**：`server/api/tests/` 6 个文件、**22 个 `unittest` 用例**。本次实测运行结果：`Ran 22 tests in 0.099s — OK`（全部为离线 mock/临时 SQLite 单测）。
  - 覆盖：鉴权 Cookie/Bearer 与忽略 query token、MCP Bearer 中间件与工具注册/空关键词校验、短剧流签名与分片同源校验、短剧站点排序筛选、115 目录映射基础用例、限流窗口。
  - **未覆盖**：登录/改密/最后管理员并发、177 个接口的响应契约快照、NDJSON 流中途取消、流代理 Range/206 与逐跳 SSRF、115 上传/分享/转存/解压、PG SQL 集成与备份 zip 导入导出、MCP `initialize → tools/list → tools/call` 有状态会话端到端。
- **PWA 测试**：0 个单测/E2E 脚本，只有 ESLint、TS strict 与 `next build`。
- **iOS 测试**：3 个测试文件共 15 个方法，主要测 `APIClient`/`AuthUser`/`ServerConfig` mock 行为，无法验证后端重构后的真实接口兼容。
- **文档漂移**：`README.md` 仍提到 `docs/backend/`、刮削 Worker 和不存在/过时的目录说明；`docs/architecture-review.md` 多处已过时——例如称「后端未发现自有测试」「认证层允许 query token 覆盖 Cookie/Bearer」（当前 `auth_guard.py:15-28` 明确**拒绝** query token，仅短剧流用独立 HMAC 签名）、称启动打印管理员邀请码（当前 `main.py:66-67` 只提示去登录页创建管理员）。
  - **结论**：旧架构文档只能做线索，不能当重写规格；本次文档与后续契约快照才是迁移基线。

---

## 3. 本地实测性能基线与代码级问题审核

### 3.1 本地只读基线数据（非 NAS 生产压测）

测试环境：本机 macOS arm64、Python 3.12 虚拟环境、单进程；不含真实上游网络延迟与 PG 大表负载。

| 项目 | 方法 | 实测结果 | 解读与边界 |
|---|---|---|---|
| 离线单测 | `.venv/bin/python -m unittest discover -s tests` | 22 项通过，约 0.10s | 覆盖面很窄，不能当回归安全网 |
| Python 冷进程导入与 OpenAPI | 子进程 `import app.main` 后调用 `app.openapi()` | import 0.883s，OpenAPI 0.122s，`ru_maxrss` 125.1 MB | 未跑 lifespan（未连 PG/未启动 Flare monitor），RSS 为 macOS 基线；仅作相对参照 |
| SQLite 点查连接开销 | 临时库 2000 次主键查询：每次开关连接 vs 常驻连接 | 109.2 ms vs 6.8 ms（约 **16.2 倍**） | 证明「每操作新建连接」放大开销；代码注释 `settings_store.py:25` 也记录裸开连接读设置约 9ms。Rust `sqlx` 池可直接消除 |
| 片商分类 `classify_maker_kind` | 预热后 10,000 次纯文本调用 | 6,892.7 ms（约 **0.69 ms/次**） | 单次转存只调一次尚可，但批量扫描/高频分类会累计；更重要的是其正则算法扩展性差 |
| 分类热点剖析 | `cProfile` 300 次带磁力 URL 的调用 | 总耗时 0.420s，其中 `_matched_prefixes` **0.383s（91%）**，CJK 厂牌名循环 0.031s（约 7%） | 瓶颈不是 Python 循环本身，而是包含数千分支 + lookbehind/lookahead 的 `re` 正则匹配 |
| 论坛标题清洗 `clean_forum_zh_title` | 预热后 20,000 次调用 | 1,058.2 ms（约 **53 µs/次**） | 可用线性正则 + 预编译规则集进一步优化，适合纯函数对拍 |

分类瓶颈源码根因（`p115/classify.py:144-170, 233-246`）：

- `std_re` 把全部非欧美前缀拼成一个超大 alternation（约 8 千个分支），并带 `(?<![A-Z0-9])` 后顾和 `(?=[-_\s.]?\d)` 前瞻；`western_re`、`ascii_re` 也采用同类结构。
- 当前 `prefix_regions` 规范化键约 **8,538** 个、`ascii_map` 627 个、`cjk_names` 232 个；`av-makers.japan.json` 为 850 个厂牌条目、原始前缀列表合计 8,467 项。
- Python `re` 是回溯引擎，面对巨大分支串匹配长文本会走大量回溯尝试；而这类「固定字符串候选 + 固定边界字符判断」根本不需要通用回溯引擎：
  - **Rust 最优实现**：`aho-corasick` 自动机（可配 `LeftmostLongest` 或长度优先策略）一次线性扫描拿到候选词及字节区间，再用 Rust 代码 O(1) 检查前后字节边界（是否字母数字、后续是否分隔符+数字）。
  - 这样**完全绕开 lookaround**（Rust 标准 `regex` crate 本身不支持 lookaround），无需为这两组规则引入回溯型 `fancy-regex`，也避免了正则 ReDoS 风险。
  - 大小写折叠注意：Python 用 `.casefold()`，Rust 的 `.to_lowercase()` 与 Unicode casefold 并不完全等价；可用 `caseless` crate 或经语料验证的规范化函数保持语义一致。

### 3.2 严重问题清单（按优先级）

下面每条都区分：**根因是什么、Rust 能不能根治、正确的修法是什么**。

#### P1-1 聚合搜索深分页无界，超时取消停不掉运行线程【高】

- **证据**：`search/scope_routes.py:565` `want = page * page_size + 1`；`scope_routes.py:694-695` `page` 和 `page_size` 只有 `ge=1`，**没有 `le` 上限**。
- 子线程池 `_SCOPE_POOL(32)` 和 `_TERM_POOL(8)`（`:52-54`）；`wait(futures, timeout=budget_s)` 超时后对 pending future 调 `future.cancel()`（`:604-616`）——对**已经在运行的线程，`cancel()` 不会生效**。
- 结果缓存命中与写入都做 `copy.deepcopy`（`:586, :685`），且无 single-flight：同一关键词并发未命中时会重复打上游。
- 影响：恶意或异常深页请求可让每个源抓取海量条目撑爆内存；慢源超时后线程继续占用 32 线程池或默认 executor，排队雪崩。
- **Rust 是否根治**：换 Tokio 只解决「取消不传播」，**不自动解决无界分页**。
- **正确做法**：
  1. 立即在 Python 侧给 `page`/`page_size` 增加合理上限并加同 key single-flight（属于接口边界安全收敛，需同步记录到变更日志）；
  2. Rust 侧用 `Semaphore` 限制总并发与单上游并发，`tokio::time::timeout` 包裹整源预算；超时直接 drop `reqwest` 响应 future（底层连接请求被中止，而非留一个继续跑的线程）；使用 `tokio::task::JoinSet` 并在请求取消/超时时 `abort_all()`。

#### P1-2 前缀上限全表扫描在请求内执行，内存放大且名不副实【高】

- **证据**：`prefix/ranges.py:224-258` `scan_db_maxima` 执行无 `LIMIT` 的全表 `LATERAL` 查询并取回全部行，在 Python 内对每行跑正则并向 `defaultdict(set)` 塞流水号集合。
- `refresh_from_db(incremental=True)`（`:276-287`）中的 `incremental` **只控制旧值合并策略，SQL 仍然每次全表扫描**。
- 触发点：`GET /api/prefix-range?refresh=1`（`resource_routes.py:53-64`），管理员请求线程内同步执行；接口 docstring 写「每日 00:00 增量刷新」，但**代码没有日更调度器**，只是管理员手动触发或缓存兜底。
- **Rust 是否根治**：换语言不能让无界全表扫描变成小查询。
- **正确做法**：
  1. 改为后台单任务（single-flight，重复触发直接复用进行中任务）异步执行，请求立即返回当前缓存或刷新状态；
  2. 数据库端用 SQL 聚合/流式游标分批取数，不在内存为每个前缀存完整 `set` 的原始流水（可维护有界直方图/高位桶 + 稳健分位数估计，或对明确候选前缀做 SQL `MAX` 分块查询）；
  3. 所有 PG 查询设置明确 `statement_timeout` 与最大扫描行数保护。修正前，「每日定时」文案与真实行为不一致，按「不开假配置/不做假承诺」原则统一口径。

#### P1-3 115 分享转存只取前 100 项，超量静默漏转【高，功能 Bug】

- **证据**：`rexhub/pan115.py:737-758` `_share_file_ids` 调 `share_snap` 固定传 `"limit": 100`，取 `data.list` 后直接返回，**没有翻页**；随后 `share_receive` 只接收这批 `file_id`（`:786-801`）。
- 影响：分享根目录超过 100 个条目时，接口返回转存成功但只接收了一部分。相比之下仓库另一模块 `p115/share.py` 已有更深的分页逻辑，属于两套实现不一致。
- **迁移原则**：这是已知 Bug，**不要在 Rust 里复刻 Bug**。将其列入 `intentional_differences`（有意行为差异白名单）：实现带最大页数保护、限速和去重的分页拉取；差分测试对该场景只比对「分页参数和完整接收数量」，并单独写 >100 项的测试用例。

#### P1-4 缩略图缓存无锁且理论上限 4 GiB，超过容器 2 GiB 限额【高，OOM 风险】

- **证据**：`rexhub/pan115.py:903-947` `_thumbs` 是模块级 `OrderedDict`，无锁；`_THUMB_LIMIT = 512`、单张 `_THUMB_MAX_BYTES = 8 MiB`。
- 理论最大占用 `512 × 8 MiB = 4 GiB`，远超容器 `mem_limit: 2g`（虽然普通缩略图远小于 8 MiB，但恶意/异常大图或集中请求可把进程推向 OOM）；多线程同时 `move_to_end`/`popitem` 还存在并发改字典风险。
- **Rust 正确做法**：用 `moka::future::Cache` 配置 **weigher 按字节权重计费**（内部硬编码预算如 64–128 MiB，不新增 UI 配置项），配合 `get_with` 同 key 单飞加载和流式字节上限截断。

#### P1-5 SQLite 连接频繁开关、最后管理员检查存在并发竞态、无版本迁移表【高】

- **证据**：
  - `core/db.py` 每次 `connect()` 新建连接；本次隔离微基准点查慢约 16 倍；`settings_store.py:25` 注释也记录单次裸查约 9ms。
  - `auth/store.py:449-466`（改角色）和 `:500-515`（删用户）对「不能取消/删除最后一个管理员」采用普通事务里的 `SELECT COUNT(*)` → `UPDATE/DELETE`。两个不同管理员并发互相取消管理员权限时，两个事务都可能读到 `count=2`，最终把管理员清零。首个管理员创建使用了 `BEGIN IMMEDIATE`，这两处却没有。
  - 时间字段格式混用（`YYYY-MM-DD HH:MM:SS` vs ISO `...Z`）。
- **Rust 正确做法**：
  - 使用 `sqlx::SqlitePool`（保持 WAL、外键、`busy_timeout=30s`）；
  - 所有「先读后写且依赖统计结果」的操作放进显式 `BEGIN IMMEDIATE` 事务；
  - 引入 `schema_migrations`（或 SQLite `PRAGMA user_version`），采用 **expand-contract（只增不破坏）** 迁移；已有表、列名、索引、`token_hash` 算法完全不变，确保回滚旧 Python 版本仍能读同一库；
  - 新写时间统一格式前，读取解析器必须同时兼容现有两种历史格式。

#### P1-6 本地压缩包解压缺少容量配额，RAR 后端在默认镜像中可能缺失【高】

- **证据**：`p115/extract_worker.py:1142-1186`：
  - 已有安全亮点：`_member_target` 用 `resolve()` + `is_relative_to(base)` 拦截路径穿越（**必须保留**），zip 有路径检查；
  - 但 7z/RAR 只做路径校验后 `extractall`，**未限制解压后总字节数、文件数量、单文件上限、压缩比、解压耗时**；密码候选重试会重复读取/尝试；
  - RAR 用 `rarfile.RarFile(...).extractall()`，`rarfile` 解压非固实/压缩数据依赖外部程序（`unrar`/`unar`/`7z`/`bsdtar`）；而 `server/Dockerfile:30-35` **没有安装任何一个外部解压后端**。
- 影响：压缩炸弹或超大包可写满 NAS 磁盘，多密码重试放大 CPU/IO；RAR 本地解压链路在标准镜像里可能直接报工具缺失（需在目标容器内用 `which unrar bsdtar 7z` 实测确认，不能只看本机 macOS）。
- **Rust 正确做法**：
  - 解压前统一预检：条目数上限、总未压缩字节预算、单文件上限、可用磁盘剩余空间门槛（参照上传接口思路）、拒绝绝对路径/`..`/符号链接逃逸；
  - 7z 可用 `sevenz-rust2`（当前 0.30.x）验证加密支持；ZIP 用 `zip`（当前 9.x，注意加密 ZIP 需对应 feature 并实测传统 ZipCrypto/AES）；RAR 需先实测选定方案（系统 `libarchive-tools`/`bsdtar` 或 `unrar` 工具、`unrar` crate 0.5.x 的 C++ 绑定及其许可证/加密 RAR 支持），**对加密 RAR 做真实夹具测试后再选型**；
  - 若调外部解压进程：参数白名单（绝不经 shell 拼接密码/文件名）、`tokio::process::Command` + `kill_on_drop(true)`、墙钟超时、独立临时目录、输出字节监控，密码不出现在进程命令行可被外部读取的位置（优先 stdin/配置文件权限 0600 或库调用，视工具支持）；
  - 解压临时目录用自动清理守卫，重启后孤儿临时目录按规则回收（沿用后端清理空目录/残留原则）。

#### P1-7 阻塞调用混入异步路径，流代理每请求新建连接池，长流走同步生成器【高】

- **证据**：
  - `core/stream_proxy.py:40` 在同步 `socket.getaddrinfo` 做 DNS；`:111` 每个播放代理请求 `httpx.Client(...)` 新建连接池；`:148-154` 用同步 generator 按 64 KiB `iter_bytes` 产出 `StreamingResponse`。
  - 同步路由和同步生成器在 Starlette 下依赖线程池调度：慢客户端消费时会反复占用 anyio 默认线程池执行下一次生成器迭代；同时大量 `asyncio.to_thread`（全项目静态统计 71 处）也共享默认线程池。
  - 静态 AST 扫描发现 **49 处**直接构造 `httpx.Client`/`AsyncClient` 的代码点，其中多处位于请求级函数内（如 `stream_proxy.py:111`、`moviepilot_http.py:69,108,157,210`），绕过了 `core/http_pool.py` 的共享池。
  - `pan115.py` 多处把 `p115client` 同步调用包进 `to_thread` 并加超时；超时后协程返回了，但底层同步 HTTP/上传线程仍在跑。
- **Rust 是否根治**：**能根治大部分**，前提是坚持全链路真异步，不再把阻塞 SDK 塞进 `spawn_blocking` 当主要实现。
- **正确做法**：
  - PG 全部走 `sqlx` 原生 async；出站 HTTP 全部走按配置代次共享的 `reqwest::Client`（`ArcSwap` 热替换）；
  - 媒体流用 `reqwest` `bytes_stream()` 直接映射为 Axum `Body` 流，天然背压；客户端断开导致响应流被 drop，上游 HTTP 连接立即释放；
  - 只有不可避免的短阻塞操作（如少量密码哈希、归档校验）才放入有界 `spawn_blocking`；bcrypt 校验可用 semaphore 限流防止 CPU 打满。

#### P2-1 流代理存在 DNS Rebinding（TOCTOU）窗口【安全加固，中】

- **证据**：`stream_proxy.py:29-59` 先 `socket.getaddrinfo` 判断公网 IP，随后 `httpx` 建连时再独立解析一次域名；重定向最多 3 跳且跨域剥 Cookie/Referer（`:69-87` 设计良好，需保留）。
- 风险：第一次校验解析到公网 IP、第二次真实连接解析到内网 IP 的 DNS rebinding 竞争窗口。同步解析还阻塞调用线程。
- **Rust 改进**：用 `hickory-resolver` 或 `tokio::net::lookup_host` 一次解析得到全部 IP → 校验**全部**为允许公网地址 → 通过 `reqwest` 的 `resolve(host, addr)` 或自定义 connector 固定连接到已校验 IP，同时保持原始 Host 与 TLS SNI；重定向每一跳重复该流程。注意区分「公网视频流代理」和「明确配置的 NAS 内网服务代理」，内网地址访问只能来自显式配置的服务适配器，不能放宽通用 URL 代理白名单。

#### P2-2 认证与 API Key 权限契约【兼容性边界，中高】

- 当前规则（已核实）：
  - 普通鉴权取 token 顺序为 **Cookie `sns_session` 优先 > `Authorization: Bearer`**（`auth_guard.py:21-28`），**明确忽略 query token**；
  - Bearer 既接受 30 天会话 token，也接受 `rxh_` 前缀 API Key；库中只存 token 的 **SHA-256 hex**，密码用 bcrypt；
  - **API Key 无独立 scope，直接继承所属用户的 `is_admin`**（`auth/store.py:341-353` + `user_from_token`）：管理员签发的 API Key 可调用 `require_admin` 接口。Rust 迁移默认必须保持此行为，否则现有外部集成可能断；若要引入 Key scope，属于单独的安全策略升级，需版本化并通知客户端；
  - 两套 401 文案并存：部分接口 `detail="未登录"`，部分为 `detail="登录已过期，请重新登录"`；管理员校验失败 403 `"需要管理员权限"`；
  - Cookie：`HttpOnly`、`SameSite=Lax`、`path=/`、`max_age=30 天`，`Secure` 按 `SNS_COOKIE_SECURE` 或 `X-Forwarded-Proto`/scheme 判定；
  - 改密码后吊销该用户其他会话、保留当前 token 对应会话（`auth/store.py:382-390`）；
  - 登录限流 10 次/60s、注册限流 5 次/600s，429 带 `Retry-After`，存储在 SQLite `rate_limit_hits`；仅当直连对端是私网/回环时才采信 `X-Forwarded-For` 最右一跳。
- **短剧流独立签名**：URL query `token` 格式 `<uid>.<exp>.<hmac-sha256 hex>`、TTL 6 小时、密钥文件 `data/rexhub/stream.key`（`0600`），只用于流/分片相关接口；m3u8 重写时需继续透传签名与 `sub` 等子参数。

#### P2-3 FlareSolverr 锁内睡眠与不可取消网络等待【中】

- **证据**：`core/outbound_http/flare.py:312-338` 在持有线程 `_flare_lock` 的情况下计算间隔并 `time.sleep(wait)`，随后在同一锁内执行可能重试的网络请求；`Timer` 线程每 30s 跑一次会话回收。
- **影响**：CF 拦截时单请求可能耗时很长，其他请求排队阻塞在不可中断的锁/睡眠上。
- **Rust 方案**：保留「Flare 仅作 CF 兜底、间隔限速、会话复用」策略，但改为基于 `tokio::sync::Mutex` 的**异步限速门**（`tokio::time::sleep` 与 `CancellationToken` 在 `tokio::select!` 中竞争，客户端断开就不再继续等锁/发 CF 请求）；会话监控改为 Tokio interval task，随应用生命周期优雅退出，并在过渡期确保只有单一进程运行监控器（避免把对方会话当孤儿回收）。

#### P2-4 未使用的重型/平台受限依赖卡住 arm64 镜像【立即可修】

- **证据**：`server/api/requirements.txt:14-15` 声明 `esprima>=4.0,<5`、`quickjs>=1.19,<2`；CI 注释也据此只构建 `linux/amd64`。但全量搜索 `server/api/app` 中 `quickjs`、`esprima` 的 import/动态引用结果均为 **0**。
- **结论**：当前 Python 镜像的 arm64 阻塞很可能只是**残留依赖声明**造成的（删除前还需检查 `p115client` 传递依赖如 `orjson`、`pycryptodome`、`bitarray`、`brotli` 在目标 Linux arm64 是否有 wheel 或能在镜像内编译——Docker 运行层目前没装编译器）。
- **建议**：不必等 Rust 完成才清理。先在独立分支/本地构建验证删除这两个包后功能无回归，并在 CI 验证 arm64 wheel 可用性。终态纯 Rust 镜像彻底不依赖 Python 包架构差异。

#### P2-5 超长函数、隐式契约与三端手写模型【维护性，高】

- `browse_resources` 483 行、`search_resources` 386 行，SQL 拼接、筛选、聚合、去重、降级分支混在一起；Rust 重写如果照抄函数结构，只会把技术债固化成静态类型代码。
- Pydantic / TypeScript / Swift 三份模型手工同步（`iOS` 的 `APIClient` 既兼容 `Envelope` 又兼容裸模型、兼容 snake_case 解码，而 PWA 很多接口直接读 camelCase 字段）。这种「客户端容错越宽，后端越不知道真实契约」的现象，是重写时最容易踩的坑。
- **改进**：Rust DTO 作为字段 SSOT 之一，结合 `utoipa` 导出 OpenAPI（当前 6.x），再生成/校验 TypeScript 类型（`openapi-typescript` 或 JSON Schema → TS）和 Swift 模型（`typeshare` 1.x 适合纯数据 struct/enum，复杂 snake/camel 混合字段仍需显式 `rename` 并跑 iOS 单测）。CI 中加契约 diff 检查，禁止后端字段悄悄改类型。

---

## 4. Python 侧可立即完成的止血项（不必等 Rust）

以下改进成本低、对线上稳定性有直接价值，且能**降低后续 Rust 迁移的复杂度**（先修 Bug，再对拍，避免 Rust 为兼容旧 Bug 写两套逻辑）：

| 优先级 | 改进项 | 对应证据 | 对迁移的帮助 |
|---|---|---|---|
| 立即 | 清理未引用的 `quickjs`、`esprima` 依赖与 CI 过时注释，本地验证 arm64 依赖可用性 | `requirements.txt:14-15`、CI `docker-build.yml` | 解除假 arm64 阻塞，减小 Python 过渡镜像体积 |
| 立即 | 修复 115 分享转存只取前 100 项（加受控分页） | `pan115.py:741-743` | 避免 Rust 重写时复制功能缺陷 |
| 立即 | 缩略图缓存加锁 + 按字节预算限额（或换 `cachetools.TTLCache` 按大小计量） | `pan115.py:903-947` | 消除 4 GiB 理论内存上限，Rust 按相同预算实现 |
| 立即 | 最后管理员降级/删除加 `BEGIN IMMEDIATE` 事务 | `auth/store.py:449-466,500-515` | 消除现有数据安全漏洞，Rust 直接对齐已修正语义 |
| 立即 | `/search/scope` 增加合理 `page`/`page_size` 上限与同 key single-flight | `scope_routes.py:565,690-699` | 明确合法参数边界，差分测试只需测合法边界 |
| 立即 | `stream_proxy.py` 复用流式共享 `httpx.Client`，DNS 解析移出阻塞线程 | `stream_proxy.py:40,111` | 减少现有流代理线程/连接开销 |
| 高 | 让 Python 出站代理配置缓存除 change hook 外也有 ≤3s TTL 兜底 | `core/outbound_http/proxy.py:67` | **过渡期关键**：使 Rust 写配置后，Python 未迁移路由也能在数秒内自动感知新代理配置 |
| 高 | 回填 Compose 运维基线：`stop_grace_period: 30s`、json-file 日志大小与数量上限 | `server/docker-compose.yml`、`deploy/nas-docker-compose.yml` | 仓库模板与 NAS 实际部署保持一致，Rust 停机信号处理有 30s 预算 |
| 高 | CI 在 build/push 前加入 Python 单测 + 前端 `tsc --noEmit` 门禁 | `.github/workflows/docker-build.yml` | 后续 Rust 迁移 PR 有自动化门禁底座 |
| 高 | 冻结 Python 参考依赖版本（生成 lock）并修正 README/架构文档明显错误 | `requirements.txt`、`README.md`、`architecture-review.md` | 固定差分测试的 Python 参考实现行为 |

> 注意：以上改动本次仅作为建议写入文档，**未代改代码**。如果后续启动重构，建议把这一组作为独立的「Phase 0 前置提交」先在本地验证。

---

## 5. 功能保持一致：必须冻结的业务与协议契约

本章是 Rust 开发的「不可随意发挥清单」。规则只有两类：**严格一致项**（差分测试必须零差异）和**有意差异项**（已批准的 Bug 修复或安全上限收敛，必须登记在版本化的 `contract/intentional_differences.yaml` 中并写明原因）。

### 5.1 HTTP / Axum 与 FastAPI 的默认行为差异（极易漏测）

| 场景 | 当前 FastAPI / Starlette 行为 | Axum 常见默认行为 | Rust 实现要求 |
|---|---|---|---|
| `HEAD` 请求 | FastAPI `@router.get` 的 route `methods` 只有 `GET`（实测 `/health` 为 `{'GET'}`），对 `HEAD` 常返回 `405` | Axum `routing::get(handler)` **默认同时接受 `GET` 和 `HEAD`** | 若要求严格一致，用 `on(MethodFilter::GET, handler)` 或显式禁用隐式 HEAD；契约测试逐个方法发请求核对 |
| 尾斜杠 `/api/foo/` | FastAPI `redirect_slashes=True` 默认返回 `307` 到无尾斜杠 URL（保留 query） | Axum 默认不自动 307，而是落入 404；`NormalizePathLayer` 是内部改写 URI 而非 307 | 用自定义 middleware 在 API 路由未命中时按 FastAPI 规则返回保留 method/query 的 `307`；不要把内部 rewrite 当跳转 |
| 未匹配路径 404 | JSON `{"detail":"Not Found"}` | Axum 默认纯文本或空 body | 全局自定义 fallback 返回 JSON `{"detail":"Not Found"}`（注意 `/api/mcp` 子应用自身 404 语义另测） |
| 参数校验 422 | 自定义 handler（`main.py:98-154`）：`{"detail": "中文提示", "errors": [{"loc":[...],"type":...,"msg":...}]}` | Axum `Json`/`Query` extractor 默认 rejection 多为纯文本或英文 JSON | 自定义 DTO extractor，把 serde/validator 错误映射到现有中文 `detail` 规则（如缺少必填参数、长度上限、类型错误、`Value error,` 前缀剥离）与 `loc` 结构（body 字段 `loc` 是否含 `"body"` 前缀要对拍） |
| Pydantic 宽松类型转换 | 非 strict 模式下 JSON `"1"` 可转 int、`1`/`"true"` 可转 bool、整数值浮点可转 int；默认忽略未知字段 | serde 默认严格区分 `"1"`（string）与 `1`（number） | 按实际 DTO 启用宽松反序列化辅助（如自定义 `deserialize_with` 或 `serde-aux` 仅用于验证过的字段）；**不要全局 `deny_unknown_fields`**，也不要全局 `rename_all` |
| JSON 字段命名 | 大量 camelCase，但同对象也混 snake_case：如同时返回 camelCase 与 `total_count` 一类 snake_case 字段；入参也常同时接受 `folder_cid`/`folderCid` | 容易图省事在 struct 上加 `#[serde(rename_all = "camelCase")]` | **逐字段写 `#[serde(rename = "...")]`**，输入别名用 `#[serde(alias = "...")]`，并以现有运行时响应快照为真源 |
| 字段 JSON 类型 | `folderCid` 返回字符串 `"0"`，另一些 `cid` 入参/返回是整数；`sizeBytes` 是大整数 | 易把 ID 统一改成 `u64` 导致前端/Swift 解码失败 | ID 类型（string vs integer）逐字段对齐；用字符串保留大整数精度的地方不能用数字 |
| 业务错误 HTTP 码 | 混用：直接 `HTTPException(400/404/409)`、`detail` 字符串；`db_settings_routes.py` 部分失败返回 **HTTP 200 + `Envelope(data={"ok":false}, message=...)`**；注册成功 HTTP **201** 且 body `status=201`；`AvdbError` 统一 **502 `{"detail":...}`** | 易统一成「全部非 200 用一套 Envelope 错误码」 | 不设计全局统一业务错误外壳；按路由返回类型对齐 |
| CORS | `SNS_CORS_ORIGINS` 逗号分隔，默认 `*`；`allow_credentials=false`，methods/headers `*` | tower-http CorsLayer 配置不当时自动带 credentials 或预检失败 | 对齐 `allow_credentials=false` 与默认 origins 行为；记住浏览器 Cookie 依赖同源 Next rewrite |

### 5.2 鉴权、权限与管理员矩阵

- 普通读接口：Cookie `sns_session` > Bearer（会话 token 或 `rxh_` Key）→ 查 SQLite `token_hash`（SHA-256 hex），校验 `revoked_at` 和 `expires_at`（UTC 字符串比较）→ API Key 每 60s 节流更新 `last_used_at`。
- 管理员接口：`is_admin=true`，否则 403 `"需要管理员权限"`。
- **典型容易漏的隐式管理员门禁**：
  - `/api/pan/*` 读操作要登录，写操作（`cloud` 添加、`retry`、`clear`、`delete`、`save`、`offline`、`share`、`folder`、`delete`、`rename`、`rename-batch`、`move`、`copy`、`upload`、`extract/start`、`extract/stop`、`progress` PUT 等）大量在函数体内 `_require_admin`；
  - 设置项写接口、PG DSN 测试/备份导入导出/上传恢复、`settings/p115/*` 写与扫码；
  - 但普通用户 `GET` 外部 DB 配置时 DSN 要打码/置空（`db_settings_routes.py` 行为需按现状逐字段对拍）。
- 契约测试必须生成一张显式 RBAC 矩阵 CSV/JSON：每个 `(method, path)` 对应 `anonymous`（无 Cookie/无 Bearer）、`user`（普通用户）、`admin`（管理员）三种身份的预期状态码集合。**不能只靠依赖注入列表判断**。

### 5.3 聚合搜索与外部源规则（高回归风险区）

以 `search/scope_routes.py` 和当前业务规则为准，Rust 必须保留：

1. **范围与来源**：`scope` 非 `SCOPE_SOURCES` 已知键时回退 `movie`（`:560`）；`source` 非该 scope 合法源时视为 `all`；关键词去空白后为空报错（直接接口与 MCP 调用层错误外壳各自不同：`search_scope` 参数层 `min_length=1`，`run_scope_search` 抛 `ValueError("关键词不能为空")`）。
2. **多词影视搜索**：前端传「中文标题 + 原语言标题」（日文、韩文等非中英原语言也保留，中文逗号 `，` 分隔，其余别名最多 2 个）；后端按中文逗号拆多词分别搜索后合并。重排时不要退回「只搜中文」或「只搜中英」。
3. **各源特殊过滤**：
   - P2P Search：关键词长度 `<2` 直接返回空；上游不返回发布时间，**跳过时间筛选**，仍执行大小筛选（`scope_routes.py:497-530`）；15s 结果缓存、默认搜索等待 5s；容量筛选与 `want` 截断规则保持。
4. **结果合并与排序**：
   - `relevance`：各源分数不可比，采用**按源轮转交错（round-robin）**，保证每个源第一页有机会出现（`:619-632`），不能改成简单拼接；
   - `size`：按 `sizeBytes` 倒序；`date`：按内部 `_published` 时间戳倒序，**返回前 `pop("_published")` 删除内部字段**（`:651-663`）。
5. **去重键**：`(title.strip().lower(), sizeBytes, tail)`；当 `sizeBytes` 为 0 时 `tail` 取首个链接 URL，避免同名不同大小的 115 网盘链接被合并（`:639-649`）。**不要做跨帖 hash 拦截**（项目既有原则：不同帖子即便磁力/hash 相同也属不同维度，不互相拦截）。
6. **分页与 `hasMore`**：抓取 `want = page * page_size + 1`；去重可能压缩结果数，因此 `hasMore = (去重后切片后仍有剩余) OR (任一来源返回数 >= want)`（`:665-677`），不能只按最终列表长度判断，否则第 2 页会误报无更多。
7. **响应与错误隔离**：`/api/search/scope` **返回裸 JSON**（无 Envelope），字段 `scope, keyword, page, sourceErrors, items, hasMore`；单源失败/超时不拖垮整页，错误文本写进 `sourceErrors`；只有直连 AVDB 路由的 `AvdbError` 才走全局 HTTP 502。
8. **缓存**：当前为 **10.0 秒 TTL、上限 64 条**的进程内短缓存（`scope_routes.py:57-58`），只对**无 `sourceErrors` 的完整响应**写缓存（`:678-686`）。Rust 缓存若直接存预序列化 JSON `Arc<Bytes>` 可省去每次 deepcopy/序列化；若未来响应按用户角色区分，缓存 key 必须含角色/用户维度，防止管理员字段泄露给普通用户。

### 5.4 资源列表、详情、板块与分类业务不变量

这些规则来自仓库既有约束与代码修复历史，是 Rust 重写 SQL/聚合时必须保留的核心业务逻辑：

1. **发布时间排序在 SQL 层完成**：帖子/资源列表必须先按 `publish_date` 倒序（同发布日期再按收录时间倒序兜底）取页，**禁止先按收录时间拉一批再到应用层排序**（旧 Bug 会导致列表只显示旧日期内容）。
2. **帖子维度聚合**：多资源帖子必须按帖子（`tid`/帖子地址）聚合成一张卡片/一个详情条目，分页也必须在聚合后按帖子维度进行，不能把同一帖子的不同链接拆到不同页重复出现。
3. **资源数与资源索引严格以 `article_resources` 表为准**：
   - 资源数 = 该帖子 `article_resources` 有效行数（按 `row_index`），**不能用链接条数推断**（单资源多链接不能被当成多资源）；
   - 资源模式区分：单资源单链接、单资源多链接、多资源单链接、多资源多链接，均由 `row_index` 分组与链接归属决定；
   - 资源名称优先 `article_resources.resource_name`，为空才回退链接中的文件名，禁止直接把链接 filename 当默认资源名；
   - 返回给前端的稳定唯一标识需包含 `hash + 帖子地址/ID + row_index` 等维度，避免前端只用 hash 当 key 产生重复 key。
4. **详情全局与单资源结构契约**：接口需返回帖子级公共信息（解压密码、板块、来源、收录时间、发布时间）与各资源独立块（资源名、对应预览图列表、对应下载链接列表）；解压密码在后端解析保留，转存压缩包时按现有逻辑追加到文件名。前端统一模板依赖这套字段结构，后端不能为不同平台拆出不同语义形状。
5. **板块搜索与查询性能**：
   - 板块关键词按**帖子标题**匹配，不按单条资源文件名匹配；
   - 板块列表查询沿用「板块 fid → 板块名映射 → 走现有索引」的优化路径，**禁止退化成对 `article_links.board_fid` 无索引全表过滤**（历史实测曾触发 22s 超时，优化后约 0.18s）；
   - 页面卡片列表聚合 SQL 重写后必须在真实数据量级 PG 上跑 `EXPLAIN (ANALYZE, BUFFERS)` 对比。
6. **详情数据源边界（与前端路由约定一致）**：仅 Bitmagnet、色花堂的 hash 结果查询本地资源详情；AVDB、CloudSaver、P2P Search 走聚合条目详情数据，不能因为 P2P 条目带 hash 就去本地 `hash` 表查然后返回「资源不存在」。
7. **片商分类两段式规则（`p115/classify.py`）**：
   - 顺序：显式 `kind_hint`/`region_hint` 命中 → 收集标题与 URL 文件名信号（解码 query `dn`/`filename`）→ **先地区识别（日本/国产/欧美），再地区内类别匹配**；
   - 跨地区冲突用板块 `board_fid` 信息消歧；无法确定返回 `None`（空），不强行猜测；
   - 日本地区同前缀跨类型优先级：`FC2 → 素人 → 无码 → 有码`（更具体的优先）；
   - 日本有码厂牌/前缀以 R18 主厂牌粒度映射为准，非日本有码分类不被 R18 数据覆盖；英文短厂牌名要求长度 ≥4 且整词边界，避免 `Red`/`AV` 误伤普通英文影音标题；CJK 厂牌名长度 ≥2。

### 5.5 115 转存目录解析精确规则（以当前代码与测试为准）

`rexhub/pan_targets.py` 的实际算法比早期口头描述更细，Rust 必须按以下规则实现并扩充 `test_pan_targets.py` 用例：

1. **来源白名单与别名归一（`_normalize_source`）**：
   - 合法入口：`search`、`paste`、`boards`、`movie`、`tv`、`maker`、`media`；
   - 别名：`warehouse → search`，`makers` 以及六个地区键（`japan_censored`、`japan_uncensored`、`japan_amateur`、`fc2`、`china`、`western`）作为 **source** 时归一为 `maker`；
   - 未识别 `source` 但传了非空 `region` → `maker`；其他情况 → `search`。
2. **显式 `folder_cid` 优先**：请求显式传非空 `folder_cid` 时直接用它（若与某 target 的 cid 相同且后者有名字则顺带补名），不覆盖配置。
3. **各入口 target 三级回退**（`_p115_targets`）：
   - `search` 未配 → 旧 `folder_cid/folder_name`；
   - `paste`、`boards` 未单独配 → 沿用 `search` 目录（即板块入口未单独配置时落搜索目录，单独配置了才走自己的目录）；
   - `movie`、`tv` 未配 → 先继承旧 `targets.media`，运行时若仍为空再落 `targets.media`（`_resolve_p115_folder:143-149`），再不行落 `folder_cid` 兜底；`media` 未配且 `targets.movie` 存在时可沿用 `movie`；
   - `maker` 目录本身未配时继承旧 `targets.makers` 或旧片商分区键，再不行落 `folder_cid`。
4. **片商六区细分目录**：`source` 解析为 `maker` 时，先取 `maker_kind`（或 `region`）查 `maker_targets[六区 id]`；该六区目录有有效 `folderCid` 或 `folderName` 才优先使用，**未配置时回退 `targets.maker`**（`:150-158`）。旧六个地区键既可作 source 别名，也可作 `maker_targets` 的六区目录键，两者层次不要混。
5. **来源传递显式化**：前端各入口传 `source`（`search/paste/boards/movie/tv/maker/media`）时按显式参数走，不依赖服务端 session 残留值；目录设置键名同时兼容 snake_case 与 camelCase 输入。

### 5.6 流式响应、代理与 MCP 线协议契约

1. **MorePlay NDJSON**（`/api/media/moreplay/streams/live`）：
   - `Content-Type: application/x-ndjson`，每行紧凑 JSON（`separators=(",", ":")`）+ `\n`（`moreplay_routes.py:669-672`）；
   - 未启用/未配置地址/站点加载失败/无站点时，首行直接下发 `{"type":"done","reason":"...","tried":[]}` 并结束；
   - 命中站点时按完成先后逐行下发 `{"type":"site","site":"<站点名>","siteId":"<站点ID>","streams":[<线路模型>, ...]}`（`moreplay_routes.py:518-521`），**注意 `site` 事件只带当次命中的 `streams` 子集，不是累计全集**；
   - 正常结束时最后一行是 `{"type":"done","tried":[...]}`（不带 `reason` 字段，`:563`），调用方取消生成器时取消未完成站点任务；
   - 响应头：`Cache-Control: no-store`、`X-Accel-Buffering: no`；客户端断开立即取消其余站点查询。
2. **媒体流与封面代理**：
   - 透传请求 `Range`，返回上游 `status_code`（含 **206**）与 `Content-Range`、`Content-Length`、`Accept-Ranges`、`ETag`、`Last-Modified`；
   - Content-Type 白名单前缀：`video/`、`audio/`、`application/vnd.apple.mpegurl`、`application/x-mpegurl`、`application/dash+xml`、`application/octet-stream`、`binary/octet-stream`；调用方指定 `fallback_content_type` 时按现有规则补齐；
   - 错误映射：上游 429 → 502（文案提示限流），上游 401/403 → 502（提示鉴权或失效），不安全地址 400 `"片源地址不安全"`，重定向 >3 跳 502；
   - 跨域重定向剥离上游 `Cookie`/`Referer`；**不能把上游 Set-Cookie 直接透传给浏览器**；图片代理限制最大字节数并嗅探非标准 Content-Type（`media.py`）。
3. **MCP Streamable HTTP**：
   - 端点固定 `/api/mcp`，`/api/mcp/guide` 必须在 `/api` mount 之前命中（`main.py:234-238`）；
   - 参数：`json_response=True`（JSON-RPC 响应为 JSON 而非强制 SSE）、`stateless_http=False`（有状态会话，`Mcp-Session-Id` header，依赖服务端 session manager 生命周期）、关闭 DNS rebinding 保护（容器内局域网访问场景现状）；
   - 客户端请求头兼容：`Accept: application/json, text/event-stream`，协议版本 header 与初始化流程按 Python SDK 实测；
   - 鉴权在 ASGI 外层 `MCPAuthMiddleware`：只认 `Authorization: Bearer`（静态环境变量 `REXHUB_MCP_TOKEN` 用常量时间比较，或有效会话/API Key），失败返回 HTTP 401 JSON `{"detail":...}` 并带 `WWW-Authenticate: Bearer`；
   - **工具集合固定 23 个只读工具**（名称见附录 B；测试 `test_mcp_api.py` 对工具注册有断言）：每个工具的名称、参数 JSON Schema、默认值、分页上限（最大分页 20，部分工具另有 clamp，如 `web_search` limit 1–8 默认 5）、只读边界和返回 JSON 结构必须保持；115 写入工具**绝不**加入 MCP。

### 5.7 环境变量与启动兼容

后端代码中实测直接读取的环境变量（AST 收集）：

- `REXHUB_DATA_DIR`（RexHub JSON 数据根覆盖）
- `REXHUB_HOST`
- `REXHUB_MCP_TOKEN`
- `REXHUB_P115_EXTRACT_DIR`
- `SNS_CONFIG`
- `SNS_COOKIE_SECURE`
- `SNS_CORS_ORIGINS`
- `SNS_META_DB`

此外部署脚本/容器还依赖 `WEB_PORT`、`API_INTERNAL_BASE`（Next rewrite 目标）以及可选 PG/Flare 相关配置文件字段。Rust 版启动器必须保持这些变量含义一致；Rust 内部日志过滤用标准 `RUST_LOG`（新增运维环境变量可以，但不要放进 UI 做无效配置框）。

---

## 6. Rust 目标架构设计

### 6.1 设计原则

1. **模块化单体，不拆业务微服务**：一个 Rust 二进制，内部 crate 边界清晰；进程内函数调用代替本不必要的 HTTP 内部调用。
2. **按业务域垂直切片，而不是按技术层横向堆叠**：每个域包含自己的 `routes.rs`、`dto.rs`、`service.rs`、`repo.rs`（或 SQL 查询模块）与单元测试，避免 400 行万能 router 文件重演。
3. **纯逻辑与 IO 分离**：分类、标题清洗、番号解析、目录映射、HMAC/m3u8、合并去重写成不依赖 Tokio/DB/HTTP 的纯函数，便于 property test 与差分 fuzz。
4. **所有并发有上限，所有等待可取消，所有流有背压**：任何 `Vec` 收集、分页深度、队列容量、缓存总字节、上传/解压磁盘占用都要有明确边界。
5. **不为了「Rust 风格」破坏既有接口**：内部代码再优雅，对外字段、错误体、Cookie 和流格式必须按第 5 章执行。

### 6.2 Cargo Workspace 结构（建议 7 个 crate，避免过碎或巨型单 crate）

建议放在 `server/rust/`（位于现有 `server/` Docker 构建上下文内，`Dockerfile` 不必改构建上下文根目录）：

```text
server/rust/
├── Cargo.toml                  # workspace + 统一依赖版本 + Cargo.lock 入库
├── rust-toolchain.toml         # 固定 Rust toolchain 版本，CI/本地一致
├── crates/
│   ├── rexhub-server/          # 唯一二进制：bootstrap、配置深合并/播种、生命周期、
│   │                           # 优雅停机、8020 监听、过渡期流式回退代理
│   ├── rexhub-api/             # axum routers、DTO serde 字段、自定义 422/404/307、
│   │                           # RBAC 中间件、NDJSON/文件下载响应封装
│   ├── rexhub-core/            # 共享基础设施：sqlx SQLite/PG 池注册表、settings 快照与 watch、
│   │                           # reqwest 客户端工厂、SSRF 安全解析、缓存/singleflight、限流、错误类型
│   ├── rexhub-text/            # 纯函数：片商六区分类(Aho-Corasick)、番号解析、论坛标题清洗、
│   │                           # jieba-rs 分词、resource_format、HMAC/m3u8 重写、115 目录映射
│   ├── rexhub-domain/          # 业务应用服务（内部按模块划分）：
│   │                           # search / makers / media / auth / settings / services
│   ├── rexhub-p115/            # 115 专项：Cookie/QR、p115cipher/pickcode 算法、OSS/分片上传、
│   │                           # 云下载/分享/转存、直链与 stable-point KV、统一风控闸门、解压队列状态机
│   └── rexhub-mcp/             # rmcp Streamable HTTP server + 23 个只读工具 + Bearer 鉴权包装
└── contract/                   # OpenAPI 快照、RBAC 矩阵、golden 向量与 Python 黑盒差分脚本
                            # （跨 crate 的 Rust 集成测试放 crates/rexhub-api/tests/，
                            #   或单独建不发布到 crates.io 的 test-only crate，否则虚拟 workspace 根 tests/ 不会被执行）
```

依赖方向（禁止反向和循环依赖）：

```text
rexhub-text   （零 IO 依赖，独立编译与基准测试）
     ▲
rexhub-core   （基础设施，不依赖业务域）
     ▲
rexhub-p115   （依赖 core 的 HTTP/限流/存储与 text 的规则；不依赖 api）
     ▲
rexhub-domain （组合 core / text / p115 实现业务用例）
     ▲
rexhub-mcp    （复用 domain 只读服务，绝不调用 p115 写入）
     ▲
rexhub-api    （薄路由层：鉴权 → DTO 校验 → 调 domain/p115 → 映射响应）
     ▲
rexhub-server （组装各 crate、启停顺序与回退代理）
```

> 初期 `rexhub-domain` 内部模块较多是刻意控制 crate 数量的权衡；如果后续编译增量变慢或某域边界完全独立，再拆 crate，不提前拆成 20 个互相传 DTO 的小 crate。

### 6.3 技术选型（2026-12-23 经 crates.io API 核验版本状态）

| 领域 | 推荐库与当前核验版本 | 选择理由与注意事项 |
|---|---|---|
| 异步运行时 | `tokio` 1.55 | 主流、生态最完整；显式配置 `worker_threads`（NAS 建议按 CPU 核数设合理上限而非默认拉满），启用 `macros, rt-multi-thread, signal, time, sync, fs, process` |
| HTTP 服务端 | `axum` 0.8.9 + `tower` / `tower-http` | 与 Tokio/hyper 生态契合；`tower-http` 用 `cors`、`request-id`、`trace`、`limit`；压缩层若启用需排除 NDJSON、媒体流和已压缩 zip |
| HTTP 客户端 | `reqwest` 0.13.5（`rustls-tls`、`stream`、`socks`、`gzip`、`brotli`、`zstd`） | 替代 `httpx` 与 `urllib`；按上游/代理配置生成共享 `Client` 并用 `ArcSwap` 原子替换；开启连接池 keepalive，设置 connect 与 read/total 分级超时 |
| SQL 数据库 | `sqlx` 0.9.1（`postgres`、`sqlite`、`runtime-tokio-rustls`、`migrate`） | 统一替代 `psycopg` + `asyncpg` 与 stdlib `sqlite3`；动态筛选 SQL 用运行时 `query`/`query_as`（保留参数绑定 `$1`/`?`），静态查询可选 `query!` 离线缓存（Docker 构建用 `.sqlx` 离线数据，避免构建时依赖真实 PG） |
| 缓存与单飞 | `moka` 0.12.16（`future`）+ `arc-swap` 1.9.5 | `get_with` 自带 per-key single-flight；weigher 按字节限容；配置/连接池快照用 `ArcSwap` 无锁读 |
| 正则与多模式匹配 | `regex` + `aho-corasick` 1.1.5（必要时少量 `fancy-regex` 0.22） | 优先 Aho-Corasick + 代码边界判断消除回溯；`regex` 线性时间防 ReDoS；所有正则启动时 `LazyLock` 预编译，禁止请求内编译 |
| Unicode 大小写折叠 | `caseless` 0.2.2 | 对齐 Python `.casefold()`，减少厂牌/标题匹配边缘差异（用真实语料验证） |
| 中文分词 | `jieba-rs` 0.12.1 | 纯 Rust 分词；但 `jieba_cut` 输出 `{keyword, required}` 且 `required` 依赖 POS 标签集合 `{n,nr,ns,nt,nz,vn,x}`（`jieba_cut.py:4-25`）——**必须验证 `jieba-rs` POS 标签词性与 Python `jieba.posseg` 是否完全一致**；若词性差异大，用 Python 离线生成大规模 `text → 关键词集合` golden fixtures 校准，或调整关键词策略并做回归评审 |
| 认证与签名 | `bcrypt` 0.19.3、`sha2`、`hmac`、`subtle`、`hex` | 兼容现有 bcrypt `$2a$/$2b$` 哈希与 SHA-256 token 哈希；`subtle` 常量时间比较 MCP 静态 token；HMAC-SHA256 保持短剧签名格式 |
| MCP | `rmcp` 3.17.0（官方 `modelcontextprotocol/rust-sdk`） | 官方维护、下载量与更新活跃度成熟（2026-12-22 仍有更新）；重点验证 Streamable HTTP 有状态 session、`json_response` 对应配置、自定义 Axum middleware 鉴权挂载方式 |
| OpenAPI / Schema | `utoipa` 6.x（或 `aide`）+ JSON Schema 导出 | 用于生成 OpenAPI 并与现有 OpenAPI 做 diff；`typeshare` 1.5 辅助生成 TS/Swift DTO 骨架，混合命名处必须显式 rename 后跑测试 |
| 压缩归档 | `zip` 9.x、`sevenz-rust2` 0.30.0；RAR 单独选型验证（系统 `bsdtar`/`unrar`/`7zz` 或 `unrar` 0.5.x） | RAR 加密解压与外部工具许可证/后端不能凭包名下注；先用固定夹具做支持矩阵测试 |
| 115 算法原语 | `aes` / `cbc`（PKCS#7）、`sha1`、`md-5`/`md5`、`crc32fast`、`num-bigint` 0.4（自定义大数模幂）、`lz4_flex` 0.14、P-224 ECDH 实现（`p224` 选稳定且带 `ecdh` feature 的版本，当前最新元数据含 `0.14.0-rc.15` 预发布，锁版本时优先验证 stable API） | 全部本地离线计算，逐行对齐 `p115cipher`/`p115pickcode`；不引入 `driver115`（当前 `0.2.2`，crates.io 累计下载仅约 100 次、单人新项目，未经社区验证） |
| 错误与遥测 | `thiserror`、`anyhow`（仅启动边界）、`tracing` + `tracing-subscriber`（`env-filter`） | 业务错误用 `thiserror` 枚举精确映射 HTTP 状态与中文 `detail`；`anyhow` 只用于 `main` 启动错误，不在 API 边界直接格式化泄露内部错误链 |

### 6.4 关键基础设施设计（写出「更优秀」的方式，而不是机械转写）

#### （1）配置与连接池热替换：`ArcSwap` + 内部 `watch` 代次通知

- 所有 `get_setting(key)` 走内存快照缓存（TTL ≤3s 或短 TTL + `updated_at` 版本检查），读到新 `updated_at`/内容哈希变化时：
  - 更新不可变配置快照（`Arc<ConfigSnapshot>`，用 `arc_swap::ArcSwap` 无锁读）；
  - 通过 `tokio::sync::watch` 通知订阅该 key 的客户端管理器。
- **出站 HTTP 客户端**：按 `(代理配置, TLS/cookie 策略, timeout 配置)` 哈希维护 `reqwest::Client`；配置变更时新建 `Arc<Client>` 放进 `ArcSwap`，新请求自动用新 client，旧请求持有旧 `Arc` 自然完成并释放旧连接池，不中断在途流。
- **PG 连接池**：按 `(DSN, pool options)` 建池，DSN 更新后新请求用新 `PgPool`，旧 `PgPool` 调用非阻塞的后台关闭/排空（`sqlx::PgPool::close()` 会等待已 checkout 连接归还，用 spawned task 执行，不阻塞新流量）。
- 注意区分两类 change 回调：
  - **资源池/客户端重建**：在 Rust 内部由配置版本 watch 自动完成，不依赖外部调用进程内 hook；
  - **剩余 Python 回退进程的池重建**：只有 Python 自己处理 `resource_db`/`bitmagnet_db` DSN 写入时才可靠调用 `close_pool()`。因此在 DSN 配置切换给 Rust 之前，所有依赖该 PG 池的 Python 查询域也应一并切完（见第 7 章状态归属矩阵）。

#### （2）并发与真取消模型

- 每个入站请求建立 `RequestContext { request_id, cancellation_token, deadline }`，`request_id` 兼容 iOS 已发送的 `X-Request-ID` header。
- 聚合搜索用 `tokio::task::JoinSet` spawn 各源任务（或不用 spawn 直接 `tokio::try_join`/`FuturesUnordered` 挂子 future，连任务分配都省掉），每个源 future 外层包 `tokio::time::timeout(remaining_budget, fetcher())`；一旦外层请求被 drop（客户端断开），所有子 future 同步被 drop，HTTP 请求立即中止。
- 三层并发限制：
  1. 全局/路由级并发 `Semaphore`（防止单接口突发打满连接池）；
  2. 每上游 host 并发 `Semaphore`（115 最严格）；
  3. 工具内部 fan-out `Semaphore`（如聚合检索同时请求最多 N 个源）。
- 所有 `mpsc` channel 都有界（`mpsc::channel(n)`），生产端用 `send().await` 受背压约束，禁止 `unbounded_channel` 承载媒体字节或大 JSON。

#### （3）内存与序列化优化

- 缓存命中直接返回 `Arc<bytes::Bytes>` 预序列化 JSON（适用于只读、无角色差异的短 TTL 响应，如聚合搜索、AVDB 榜单），消除 Python `deepcopy` 和重复 JSON 编码；角色相关响应先完成字段裁剪再按角色 key 缓存。
- 磁力/资源列表 DTO 直接 `serde::Serialize` 到 `BytesMut`/`Vec<u8>`，避免 `Value` 动态树来回转换；JSON 字段顺序不影响客户端，差分测试按解析后 JSON 比较。
- 不要过度 `clone()` 共享大配置或大列表；解析器借输入字符串切片（`&str`），转换后的模型再用 `String`（不过度引入自引用 lifetime 增加维护难度）。
- 文件上传（`/api/pan/upload`）与备份导入：Axum `Multipart` 逐 field 流式写 `tokio::fs::File`，1 MiB 块计数：
  - 保持 multipart 字段名 `file`、表单字段 `cid`（默认 `"0"`）；
  - 保持 `filename = basename(...)`；
  - 上传前与写入中检查临时盘剩余空间，低于 **1 GiB** 返回 **507**；文件超过 **20 GiB** 返回 **413**（常量见 `pan.py:44-45`）；
  - 临时文件用自动删除守卫（对应 `tempfile::NamedTempFile` 或自定义 drop guard），客户端中途断开也立即删除残留 `.upload` 文件。

#### （4）SQLite 与事务策略

- `SqlitePoolOptions`：WAL、`foreign_keys=ON`、`busy_timeout(Duration::from_secs(30))`、合理 `max_connections`（写密集 SQLite 连接不宜过多，建议读写统一小池并依靠 WAL + 短事务）。
- 事务模式：
  - 普通写：显式 `pool.begin()`，提交清晰；
  - 最后管理员保护、配额扣减、配置读-改-写：`sqlx::query("BEGIN IMMEDIATE")`（或用专门写连接执行串行写事务）确保跨事务互斥；同时 Rust 和 Python 过渡期间都使用同一 SQLite 锁语义，`update_setting` 若仍在过渡期由两方写同 key 则禁止并行归属。
- Schema 迁移：`sqlx::migrate!` 建独立迁移表记录版本，先备份 `meta.db`（用 SQLite Online Backup API 或停机一致性快照，不在写入中直接 `cp meta.db` 忽略 WAL）；迁移只做加表/加可空列，不改旧表列含义，保证回滚旧 Python 镜像仍能启动。

#### （5）优雅停机（对接 Docker 30s）

- 启动顺序：`init SQLite & migrations` → 加载配置快照与播种 → 清理过期会话 → 初始化 PG 池（惰性）→ 启动出站/115 限速器与获授权的后台 worker → 启动 MCP session 管理 → `axum::serve`。
- 停机信号（SIGTERM/SIGINT，由 Compose `stop_grace_period: 30s` 配合）：
  1. 置全局 shutdown `CancellationToken`，停止接收新连接与新后台任务（进入 draining）；
  2. 立即停止新的 115 离线/上传/解压提交，但给在途请求和可安全收尾的小任务有限宽限；
  3. 解压 worker 在当前原子步骤落盘 `p115-extract-state.json`（可恢复检查点）后退出，不硬杀到半写 JSON；
  4. 关闭 MCP session 清理任务、停止 Flare 监控；
  5. 超过内部宽限阈值主动 abort 剩余 task，确保进程在 30s 内退出。

### 6.5 115 专项：为什么能做成「纯 Rust 有界客户端」

#### （1）真实使用面远小于 `p115client` 全库

实测 `p115client==0.0.9.7.2`：31 个 `.py` 文件、56,479 行（单 `client.py` 31,656 行），`P115Client` 继承链有 **552 个公开方法**、35 个直接依赖声明。但扫描 RexHub 代码后：

- 通过 `_client()`/`P115Client` 调用的真实业务能力集中在以下集合（`pan115.py`、`qrlogin.py`、解压上传）：
  - 空间与账号：`user_space_info`、静态 `app_version_list2`；
  - 文件管理：`fs_files`、`fs_mkdir`、`fs_rename`、`fs_delete`；
  - 上传与缩略图：`upload_file`（传服务端本地路径，`timeout=600`，`partsize=-1`）、`tool.download.get_pic_url`；
  - 分享：`share_snap`、`share_receive`（Rust 版改为完整分页）；
  - 云下载任务：`clouddownload_task_count`、`clouddownload_task_list`、`clouddownload_task_add_urls`、`clouddownload_task_restart`、`clouddownload_task_del`；
  - 播放直链：`download_url(pickcode, user_agent=..., app="web")`；
  - 扫码登录：静态 `login_qrcode_token`、扫码状态/结果查询。
- 此外 `app/p115/client.py`、`offline.py`、`share.py`、`qrlogin.py` 的大量请求本来就是项目自己写的 Cookie WebAPI（直接 HTTP + 表单编码 + errno 中文提示），这些迁到 Rust `reqwest` 非常直接。

#### （2）加密、pickcode 与上传签名是纯 Python 源码，可离线精确移植

检查虚拟环境 `site-packages`：

- `p115pickcode/__init__.py`：约 9.5 KB 纯 Python（无 `.so`），负责 pickcode 与 file_id/参数映射；
- `p115cipher`：4 个源码文件，核心算法全部可读：
  - AES-CBC + 16 字节块 PKCS#7 填充（`util.py:38-50,100-106`，底层调 pycryptodome）；
  - `NIST224p` ECDH 生成共享密钥（`util.py:309-315`，依赖纯 Python `ecdsa` 包）；
  - 自定义 RSA 公钥大数运算 + XOR 反转混合（`__init__.py:39-81` 与 `util.py` 的 `rsa_encrypt_with_pubkey`，**不是直接调标准 PKCS#1 OAEP 接口就能等价**，要按 `num-bigint` 模幂和源码步骤逐行移植）；
  - AES 解密后 LZ4 解压（`__init__.py:116`），上传 `k_ec` token 与参数排序/`urlencode` 后 `latin-1` 编码（`__init__.py:153-170`）；
  - 内置固定常量 salt/key/pubkey 从源码静态提取为常量，**不写进日志、不写进仓库文档明文说明之外的位置**（这些本身是开源包内常量，但仍按敏感配置习惯不打日志）。
- `p115oss`：`upload.py`（25 KB）、`api.py`（13 KB）、`oss.py`（34 KB）纯 Python 源码，定义上传初始化、分片/OSS 请求与签名流程。

**移植方法（不碰真实 115 也能把正确率做到 100%）**：

1. 用 Python 离线脚本直接调用 `p115pickcode` 与 `p115cipher` 的纯函数，固定输入字节、固定随机种子/`rand_key`、固定时间戳，生成覆盖中文文件名、特殊字符、空值、大文件偏移、边界对齐长度的 **golden test vectors（JSON 存 `server/rust/crates/rexhub-p115/tests/vectors/`）**。
2. 对 `p224` 生成密钥对（随机部分在测试里固定私钥字节）与自定义 RSA 输入，验证 Rust 输出与 Python **字节级一致**（或按协议要求的结构/解密往返一致——固定私钥与固定随机源时可要求密文完全一致）。
3. 对 `p115oss` 的签名与表单字段构造，用录制的固定 HTTP 请求上下文生成请求描述快照，Rust 侧断言方法、URL path/query、headers、body 序列化一致。
4. 再对真实 115 做**受控、低频、先读后写**的人工授权验证（见 8.5 节），严禁 CI 定时跑高频 115 写入测试。

#### （3）稳定点缓存与风控是上线成败关键

- `_redirect_client_cache`（`pan115.py:26-43`）把 `UID_TO_STABLE_POINT` 与 `UID_TO_USER_KEY` 放到 `data/rexhub/p115cache/` 下的两个 JSON 文件（`pickcode_stable_points.json`、`userkey_stable_points.json`）。它们与 115 播放直链的 `download_url` 稳定性相关。Rust 必须：
  - 先读 `LockedJsonKV` 实际磁盘 JSON 结构，写出兼容读写器（带 `flock` 与原子替换）；
  - 或在首次启动 Rust 115 客户端前做一次性备份并执行明确的格式迁移，不能把 Python 已积累的稳定点文件当垃圾删掉。
- **统一 115 风控闸门**：所有 115 请求必须经过 `P115Gate`（内部唯一入口）：
  - 读、写、上传分片、离线添加、分享快照分别设置并发许可与最小间隔（保持/收敛到现有 `offline.py` 15/批 + 0.4s 等节流参数，写操作保守串行或小并发）；
  - 识别 `errno`（`99/911/990001/-1` 登录失效或验证码；`10008` 任务已存在视为 soft-ok；`10004/10007/10009` 映射现有中文提示；见 `app/p115/client.py:11-22`）；
  - 遇到 `911`（需验证码）或连续 `99` 风控信号时，按策略熔断/暂停后台自动重试并返回明确提示，**绝不用无限重试硬刚 115 风控**；
  - 保留 `_ios_user_agent` 的版本号来源与缓存策略（`pan115.py:145-168`），以及 `download_url` 对应 UA 绑定规则（播放直链请求头要带与解析一致的 UA）。

#### （4）115 后台任务归属

- 当前解压 worker 在进程内启动一组 daemon 线程（主 worker + cloud worker + local worker），`rename_after_save` 还有独立 2 线程池做最长 900s 的延迟改名轮询。
- Rust 将其重写为**单实例状态机 + Tokio tasks**：
  - 队列项状态（排队、云端准备、云解压轮询、本地备用、上传回 115、改名后处理、完成/失败）持久化到兼容的 `p115-extract-state.json`；
  - 每个阶段执行前检查取消标记，API 的 `/extract/stop` 发取消 token 并幂等更新状态；
  - 服务重启恢复时，处于「上传中」或「转存提交中」的条目不能盲目从头重放，先查远端目录/任务状态决定恢复点（防重复上传/重复离线）；
  - **同一时刻只能有一个进程启动解压 worker 和延迟改名 worker**：过渡期切到 Rust 时，必须通过 Python 配置/环境开关或干脆同步把 `/api/pan/extract/*` 与解压 worker 一起切到 Rust，关闭 Python 侧启动入口。

### 6.6 MCP 在 Rust 中的实现策略

`rmcp` 3.17 来自官方 `rust-sdk`，完全有能力做 Streamable HTTP 服务。风险不在「能不能写 MCP」，而在**客户端兼容性细节**（DSH、Claude/Codex 类客户端、Python `mcp` SDK 客户端）：

1. 使用 `rmcp` 的 Streamable HTTP server 集成进 Axum，而不是把子应用随意 `nest` 后丢掉 `/mcp` 内部路径语义：
   - 对外精确匹配 `/api/mcp` 和 `/api/mcp/`（含路径下钻行为）；
   - 保证 `/api/mcp/guide` 在普通 Axum 路由中优先注册并命中，不被 MCP handler 截获。
2. 会话模式对齐 Python 当前配置：有状态 session（返回并校验 `Mcp-Session-Id`）、`json_response` 行为一致；若 `rmcp` 默认无状态或 SSE 响应行为不同，按 `rmcp` 配置项显式开启并在真实客户端验证。服务重启后旧 session 失效要求客户端重新 `initialize`，这与 Python 内存 session 行为一致。
3. 23 个工具用宏/`#[tool]` 声明，参数 struct 的 JSON Schema 从现有 MCP `tools/list` 响应导出快照，逐个 diff：字段名、required、description、默认值、范围描述。工具返回内容（`content` text JSON 还是 structuredContent）与 `ok:false` / `ToolError` 语义必须按当前 `server.py` 逐工具对齐。
4. 鉴权使用外层 Axum middleware 包住 MCP router：只检查 `Authorization: Bearer`，支持 `REXHUB_MCP_TOKEN`（`subtle` 常量时间比较）或 `user_from_token`（会话或 `rxh_` Key）；失败返回 `401` + `WWW-Authenticate: Bearer` + JSON `{"detail":...}`。
5. 验收门槛：用当前 Python `mcp` 客户端 SDK 和真实 DSH 客户端分别执行 `initialize → notifications/initialized → tools/list → tools/call（含 search_scope、sehuatang_detail、media_person_works、web_search）→ 会话复用 → 错误参数 → 未授权 401 → DELETE 会话`，全部通过才允许切流。

---

## 7. 渐进迁移拓扑与共享状态单写者设计

### 7.1 过渡期容器内拓扑

```text
                   外部请求（浏览器 / iOS / DSH）
                              │ 3020
                              ▼
                   Next.js standalone（不变）
                     /api/:path* rewrite
                              │
                              ▼
        ┌─────────────────────────────────────────────┐
        │ Rust API（127.0.0.1:8020，对外等价唯一入口）  │
        │  1. /health                                  │
        │  2. 已迁移路由（显式 axum 路由表）            │
        │     └─→ Rust handlers → domain → pools/http  │
        │  3. 特殊优先级：/api/mcp/guide（若已迁移）    │
        │  4. fallback：未迁移路由流式反向代理          │
        └───────────────────┬─────────────────────────┘
                            │ 仅按「静态路由归属表」转发
                            ▼
        ┌─────────────────────────────────────────────┐
        │ Python Uvicorn（127.0.0.1:8021，仅回环可达）  │
        │  supervisord 托管，外部不可直连              │
        │  未迁移 handlers + 未移交的后台 worker       │
        └─────────────────────────────────────────────┘
```

为什么这样设计：

- Next `rewrites` 仍然只指向一个地址（Rust 8020），前端零改动；本机开发环境也可以让 Rust 跑 8022 或临时 8020、Python 跑 8021。
- 回退转发只在 `rust` 路由表没有匹配该 `(method, path)` 时触发，而不是请求失败后再重发。
- 回退完成后，路由归属表标记 100% Rust 且观察期无回退命中，Python supervisor program 从配置中移除；最终 `8021` 消失，Rust 独占 `8020`。

### 7.2 回退反向代理的实现硬要求

1. **流式双向转发，禁止缓冲整个 body**：请求体（可能 20 GiB 上传或数 GB PG 备份 zip）用 `Body` 流直接传给 `reqwest`；响应体（NDJSON、视频流、zip 下载）用 `reqwest` 的 `bytes_stream()` 逐块转成 `bytes::Bytes` 字节流，经 `axum::body::Body::from_stream(...)` 回给客户端。这样只桥接字节帧，不依赖 axum 与 reqwest 内部 `http-body` 版本是否完全一致（选型 lock 时仍应确认 `http` 主版本兼容）。
2. **保留方法与原始路径 query**：不要丢失百分号编码后的原始 query string；path 参数原样转发。
3. **Header 处理**：
   - 原样透传 `Cookie`、`Authorization`、`Content-Type`（含 multipart boundary）、`Range`、`Accept`、`X-Forwarded-Proto`、`X-Forwarded-For`、`Mcp-Session-Id`、客户端原始 `User-Agent`；
   - 回传上游响应时保留 `Set-Cookie`（多值不能合并丢属性）、`Content-Type`、`Content-Disposition`、`Content-Length`（若未改 body）、`Content-Range`、`Accept-Ranges`、`WWW-Authenticate`、`Retry-After`、`Mcp-Session-Id`、`Cache-Control`、`X-Accel-Buffering`；
   - 去除 hop-by-hop headers（`Connection`、`Keep-Alive`、`Transfer-Encoding`、`Upgrade` 等，以及 `Connection` header 点名列出的扩展头），避免 hyper/reqwest 协议错误；
   - 请求侧用内网回环直连（`trust_env=false` / 不读系统代理环境变量），避免把 `127.0.0.1:8021` 的内部请求发到外部代理。
4. **超时与取消**：回退 client 的 read timeout 对齐 Next 的 3600s 长任务上限（或按路径分组配置），客户端断开立即 drop 回退 future，中止到 Python 的回退请求，让 Python 端也收到断连并取消对应 `StreamingResponse`。
5. **非幂等请求铁律**：对于 POST/PUT/DELETE（尤其 `/api/pan/*`、115 转存、离线任务、备份恢复、用户管理），一旦请求已被转发到 Python 或 Rust，**网络超时、502、503、读取超时后绝不自动切换到另一端重试**。即使读操作也仅在「尚未向上游写出任何字节」的连接失败时可做有限重试。

### 7.3 过渡期状态单写者矩阵

任意时刻按这张表决定每个状态的所有者，**违反单写者规则比写错一个 handler 更危险**：

| 共享状态 / 资源 | 过渡期允许双进程并发读？ | 写者与协调规则 | 切换建议 |
|---|---|---|---|
| `meta.db` 中 `sessions` 鉴权查询 | 允许 | Python 改密/登出/撤销直接改库；Rust 每次查库（或极短 TTL，登出撤销不能靠长缓存）即可读到撤销状态 | 会话读取可以早期共享；认证写接口整组切换 |
| `users` / `api_tokens` | 允许 | API Key 的 `last_used_at` 双方都以 `WHERE last_used_at < now-60s` 节流更新，安全；但**用户/Key 创建、改密、删用户、撤销会话必须单一进程负责** | `/api/auth/*` 15 个接口一次性整体切到 Rust；存量 token 哈希不变，用户无需重新登录 |
| `app_settings`（通用配置） | 允许（缓存 ≤3s） | **同一 key 同一时刻只能一边写**（避免 `update_setting` 跨进程读-改-写覆盖）；Rust 写后 Python 的 `get_setting` 在 ≤3s TTL 后读到新 JSON | 每个顶层 settings 域连同其派生资源（PG 池、HTTP client、115 cookie 缓存）整组切；前提完成 Phase 0「Python 出站代理缓存加 TTL 兜底」 |
| `resource_db` / `bitmagnet_db` DSN 与 PG 连接池 | 库本身允许两池同时连 | Python 的池只在 Python 路由调 `close_pool()` 时重建；Rust 的池由 Rust 配置 watch 重建 | 等 Rust PG 查询域全部接管后再把 DSN 写路由交给 Rust；或保留 DSN 设置路由在 Python 直到最后一批 |
| `data/rexhub/*.json`（进度、服务、外观、网络） | 允许 | 双方都使用 `flock` `.lock` + tmp `0600` → `rename` 才安全；但进程内若有已缓存快照仍可能读旧 | 按文件粒度整组切（文件和对应 GET/PUT API 一起切），切完 Python 不再写该文件 |
| `stream.key` 与短剧 HMAC | 允许 | 只读同一 32B key，HMAC 算法一致则两进程签发的 token 互相可验 | 用跨语言测试向量先验证，过渡期内新旧链接均可播放 |
| PG 备份 zip 与 `progress` | zip 文件可共存 | 进度字典 `_progress` 是**进程内存**，且 `_OP_LOCK` 有文件锁 | `export`/`import`/`upload-import` 与 `backups/progress` 四个端点必须作为一个原子组切换 |
| 115 Cookie 与账号缓存 `_cache` | 允许 | Cookie 真源在 `app_settings.p115`；`pan115.py` 的账号状态内存缓存 30s、配置变更相关缓存 | 115 读配置接口可先切；Cookie 更新/扫码写入切给 Rust 时需确认 Python 回退 115 接口不会长时间用旧 Cookie（必要时同组切 115 核心接口） |
| 解压队列与 `p115-extract-state.json` | 状态查询可短期兼容 | **执行 worker 只能单实例运行**；`rename_after_save` 轮询也只能单实例 | 整组切换（extract API + worker + rename pool 同进同出），Python 侧提供关闭 worker 开关 |
| FlareSolverr session 与 30s monitor | 共享 clearance 文件需谨慎 | monitor 会把别的进程 session 当 orphan 回收（架构文档历史问题） | Flare monitor 与 CF clearance 使用方一起切；切换时 Python 停 monitor（提供开关），Rust 接管 |

---

## 8. 分阶段实施路线（按门禁推进，不做时间承诺）

> 每阶段只在满足退出条件（Gate）后进入下一阶段。复杂度用相对规模点表示（1 / 2 / 3 / 5 / 8，斐波那契相对规模，非工时）。每一阶段都可以独立回滚到上一稳定镜像或路由归属。

### 8.1 各业务域收益-难度-优先级矩阵

| 业务域 | 规模/范围 | 性能收益来源 | 实现复杂度（相对点） | 风险 | 建议批次 |
|---|---|---|---|---|---|
| 纯文本规则（分类、标题清洗、番号、目录映射、m3u8/HMAC） | `text` 模块 | Aho-Corasick 替代 8 千分支回溯正则、线性时间、无 GIL | 5 | 低（纯函数可 100% 语料对拍） | **第 1 批** |
| 聚合 scope 与外部搜索源（P2P、CS、AVDB 基础、BM 搜索编排） | 约 15–25 端点 + client | 真取消、单飞缓存、异步并发、连接池复用、深页上限 | 5 | 中低（合并/去重/`hasMore` 细节多） | **第 1 批** |
| 流代理、封面代理、MorePlay NDJSON、短剧流与 m3u8 | 约 10–14 端点 | 原生流背压、无每请求新建池、DNS pin SSRF、断连即释放 | 5 | 中（SSRF、Range、token 兼容） | **第 2 批** |
| PG 资源浏览/搜索/详情、磁力详情、片商 AVDB、MoviePilot/TMDB 读取 | 约 45–55 端点 | sqlx 池统一、消除 async 路由同步 PG、查询与缓存优化 | 8 | 中高（483/386 行 SQL 聚合函数需先拆清语义） | **第 2 批** |
| 认证用户、通用设置、服务/进度/外观、备份 | 约 75 端点 | 结构化事务、并发取消可控 | 8 | 高（写一致性、文件状态、hook、密钥） | **第 3 批（按写域整组切）** |
| 115 网盘全量（含 QR、上传、直链、分享、云下载）+ 解压后台队列 | 27 个 `/api/pan` 端点 + 若干 settings 端点 | 全异步 115 IO、统一风控、流式上传、安全归档、单进程状态机 | 8（最高风险） | **极高**（115 风控、算法向量、KV 与后台恢复） | **第 4 批（细分读/写子阶段）** |
| MCP `/api/mcp`（23 工具 + guide）与 Python 下线 | MCP mount + 收尾路由 | Rust 进程内直接复用已迁移 domain 只读服务，无跨语言调用 | 5 | 中高（客户端会话兼容） | **第 5 批（独立 E2E 门禁）** |

### 8.2 Phase 0：契约冻结、测试底座与 Python 止血

**目标**：先把 Python 现状变成「可度量、可对拍、无已知严重 Bug」的稳定参照系。

主要工作：

1. 冻结 Python 依赖版本（生成参考 lock），导出 `app.openapi()` 全量快照与运行时路由清单（method、完整 path、path/query 参数及约束、响应模型、200 内容类型）。
2. 人工审计生成 `rbac_matrix.json`（覆盖函数体内 `_require_admin`/`require_session`），并给每张表标注写入它的进程与函数。
3. 执行第 4 章「Python 侧可立即完成的止血项」，尤其是：
   - 删 `quickjs`/`esprima`；
   - 修分享 100 项截断、缩略图内存预算与锁、最后管理员 `BEGIN IMMEDIATE`；
   - scope 分页上限与 single-flight；
   - Python 出站代理缓存增加 TTL 兜底；
   - Compose 补 `stop_grace_period: 30s` 和日志轮转。
4. 建立 `contract/intentional_differences.yaml`：把 Phase 0 修掉的 Bug 与历史行为差异登记成明确条目。
5. 搭建黑盒差分测试框架（推荐用独立 Python 测试进程驱动真实 HTTP 服务，避免只测函数）：
   - Python 参考实例用临时复制/新建的 `meta.db`、独立 `REXHUB_DATA_DIR`、假 `stream.key`、本地 mock 上游 HTTP 服务器；
   - Rust 候选实例使用另一份从同一快照复制的临时 SQLite 和另一份独立 `DATA_DIR`（**差分测试禁止两边同时写同一个生产数据目录**，否则一边改进度/设置会污染另一边断言）。
6. 从 `p115cipher`/`p115pickcode`/`p115oss` 离线生成算法与请求构造测试向量；从真实匿名化标题/链接提取分类与标题清洗语料库（仓库内放精简脱敏 fixtures，全量语料放本地测试脚本读取，不入 git）。
7. 更新 CI：在 build/push 前强制跑 Python 单测、新契约单测与前端 `tsc --noEmit`；修正过时 README/架构文档条目。

**Gate G0（全部满足才进入 Phase 1）**：

- Python 参考实例对自己的差分自测（跑两遍）除时间戳/随机 token 掩码外 **0 非预期差异**；
- 177 个 `/api` 操作、`/health`、`/api/mcp` 会话基础握手都有归属标签与 RBAC 预期；
- Phase 0 修复后的 22 项旧测试 + 新增回归测试全绿；
- `meta.db` 与 `data/` 备份恢复演练成功一次（本地临时副本）。

### 8.3 Phase 1：Rust 骨架、`rexhub-text` 纯规则与第一批只读搜索

主要工作：

1. 建 `server/rust` workspace（第 6.2 节结构），固定 toolchain 与依赖版本；实现 `core` 的配置加载/深合并/播种语义、SQLite `SqlitePool` 读兼容、settings 快照与 watch、共享 `reqwest` 客户端工厂、统一错误映射（中文 422、`{"detail"}`）、`X-Request-ID` tracing。
2. 实现认证 middleware（`sns_session` > Bearer、SHA-256 token 查库、`rxh_` Key、bcrypt 校验、RBAC 401/403 文案对齐）。读会话已可共享 SQLite。
3. 实现 `rexhub-text`：
   - `classify_maker_kind` 用 Aho-Corasick 前缀候选 + 字节边界判断重写；
   - 论坛标题清洗多轮正则改为预编译 `regex` 线性规则集（遇到极少数 lookaround 先用等价字节/上下文判断消除）；
   - 番号解析、`format_resource`、目录映射 `_resolve_p115_folder`、短剧 HMAC 与 m3u8 URL 重写；
   - `jieba` 分词若 POS 词性对不齐，先用 golden fixtures 对齐策略并明确是否接受词集微差（不悄悄改关键词召回）。
4. 实现第 1 批只读 HTTP：P2P Search、CloudSaver 只读搜索/健康、聚合 `/api/search/scope`（裸 JSON）以及部分 AVDB 只读接口。Rust 路由未命中的流量回退到 `127.0.0.1:8021` 的 Python。
5. 过渡期 Python 监听改为 `127.0.0.1:8021` 只在测试/本地 Docker Compose override 启用，**默认不改变当前生产单 Python 部署**，避免未接入 Rust 时把线上端口弄断。

**Gate G1**：

- 纯规则在 golden 语料库上 **100% 一致**（或仅存在已批准的差异），并通过随机变异输入的差分 fuzz 无 panic；
- `criterion` 基准对比 Python 基线有显著提升（建议目标见 9.3）；
- `/api/search/scope` 差分测试覆盖：5 源组合、各源单独失败、单源超时挂起、大小/时间筛选、P2P 无时间跳过、同名无大小去重、第 1/2/深页 `hasMore`、裸 JSON 外壳，全部符合预期；
- 连续压测超时源时 Rust 任务数与内存不持续上涨，超时后上游 socket 被关闭。

### 8.4 Phase 2：PG 检索、片商/影视读取、流代理与短剧播放链

主要工作：

1. 统一 PG `sqlx` 池注册表，重写 `browse_resources`/`search_resources`（先写清 SQL 查询计划与帖子聚合步骤，拆成小函数/独立查询构建器，不搬 483 行巨函数）。
2. 落实 5.4 节资源不变量：`publish_date` SQL 层排序、帖子维度分页聚合、`article_resources.row_index` 资源数与 `resource_name` 优先级、板块名索引查询、板块标题关键词搜索。
3. 迁移 Bitmagnet 搜索/详情/文件预览、AVDB 片商 25 个端点、MoviePilot 列表/详情/相关/影人/作品/媒体搜索（影人 TMDB 精确姓名 + 高人气 + 全分页聚合 + 失败回退原源）、磁力文件缓存（`torrent_file_cache` 批量查询消除循环单条开连接）。
4. 迁移流代理、封面代理、MorePlay NDJSON 与播放代理、短剧站点/目录/榜单/搜索/详情/剧集与 HLS 流：
   - 实现 2.5/5.6 节的 SSRF DNS pin、跨域剥凭据、Range/206、Content-Type 白名单与 HMAC token；
   - 先验证 m3u8 子播放列表与分片绝对/相对 URL 拼接在含 query token 时不丢签名。
5. 前缀相关接口（`/prefix-range` 等）切换时同步实现第 3.2 节 P1-2 的后台刷新与流式/聚合扫描修复，并记录进有意差异。

**Gate G2**：

- PG 集成测试在相同 `pgvector/pgvector:0.8.6-pg16`、`lc_collate=C`/`lc_ctype=C` 配置的真实数据库副本上跑通；关键查询 `EXPLAIN ANALYZE` 不差于 Python SQL（或经索引优化明确更快）；
- 用真实浏览器验证 skill 在本地/测试容器完整走一遍 PWA 核心链路：登录 → 聚合搜索与筛选翻页 → 色花板块与帖子详情（多资源/多链接/解压密码）→ 片商与影人作品 → 短剧选集播放拖动进度条；
- iOS 客户端把服务地址临时指向测试实例，验证登录态（Bearer）、资源列表/详情解码、115 只读列表与流签名接口；
- 慢客户端 + 客户端中途断开流测试：上游连接在毫秒级释放，Rust 进程 RSS 与文件描述符不随反复拖动进度条累积。

### 8.5 Phase 3：认证写入、设置、本地 JSON 状态与备份按域整组切换

按子域原子批次推进，每个子批次内部不再跨进程拆写：

- **3A 认证写域**：`/api/auth/*` 全部切 Rust。因为 token 哈希、bcrypt、表结构完全兼容，切换瞬间已登录浏览器 Cookie 与 iOS Bearer 继续有效。重点回归改密保留当前会话、撤销他人会话、最后一个管理员保护、登录/注册 429 `Retry-After`、Cookie `Secure` 在 `X-Forwarded-Proto: https` 反代下正确。
- **3B 通用设置与网络配置**：设置读写 + 出站代理/Flare 配置 + change 失效统一在 Rust 内完成；若仍有 Python 回退路由读这些设置，确保 Python 侧缓存 TTL ≤3s 已生效，且 Python 不再写这些 key。
- **3C 服务/进度/外观/图标库与数据库备份**：对应 JSON 文件和接口整组切；备份 `export/import/upload-import` 与 `backups/progress` 一起切，大 zip 流式落盘并检查磁盘空间，导入恢复保持 manifest 校验、表名白名单、事务/清表顺序与失败回滚保护（先审清现有 `_import_zip_path` 的行为）。

**Gate G3**：各写域并发集成测试通过（改密与并发请求、最后管理员并发竞争、设置并发读改写不丢字段、进度只被新值覆盖）；切换前后同一浏览器/iOS 会话无感延续。

### 8.6 Phase 4：115 全量能力与解压状态机（拆 4A / 4B）

#### Phase 4A：115 只读与登录态（先验证协议与 KV 兼容）

- 账号信息 `account`、容量/空间探测、文件夹/目录列表、云下载列表与计数、`progress` 读取、`thumb` 缩略图（字节权重缓存 + 单飞）；
- 设置页 115 状态读取与目录列表（`/api/settings/p115/folders`、`validate`）；
- 扫码登录流程（`/settings/p115/qrcode/{start,status,complete}`）：二维码图片生成与 segno 等价 SVG/PNG 输出格式对拍，扫码 app 参数、状态轮询返回字段、Cookie 成功落库（只写 `app_settings.p115`，不写明文 Cookie 文件）；
- 直链解析 `play`（`download_url`）先灰度对比：同一 `pickcode` 分别用 Python 与 Rust 解析，验证 URL 域名/参数签名与附带请求头（UA）一致，**不批量高频请求**，失败可立即回退 Python；
- 验证 Rust 对 `p115cache` 两个 stable-point JSON KV 的读写与 Python 完全互操作（先用副本测试）。

#### Phase 4B：115 写入、上传、转存与解压后台

- 写入接口：`offline`、`save`、`share`（带完整分页修复）、`cloud` 添加/重试/清理/删除、`folder`、`delete`、`rename`、`rename-batch`、`move`、`copy`；
  - 保留 `pan.py` 中对应批量接口的超时、`to_thread` 语义转换后的异步并发上限（`pan115.py` 部分批量操作用小池并发，Rust 用 Semaphore 对齐）；
  - 管理员权限与显式 `folder_cid` / `source` 目录规则逐条过 5.5 节矩阵；
  - 同一 `urls` 请求数组的顺序、部分成功 `errors` 列表、soft-ok 计数与 `mode`（`share`/`cloud`/`mixed`）返回字段对齐。
- `/api/pan/upload`：流式落盘（20 GiB / 1 GiB 门槛）、Rust 自研 `upload_file` 移植（含 `p115oss` 分片/OSS 流程与 `make_upload_payload`），`timeout=600s` 与上游幂等/重试边界明确；用不同大小文件（空文件、1 MiB、跨分片边界、较大测试文件）在受控测试目录实测。
- 解压与改名后处理：整组切换 `/extract/config`（GET/PUT）、`/extract/preview`、`/extract/status`、`/extract/start`、`/extract/stop` + Rust 解压 worker + 延迟改名 worker，同时关闭 Python 对应 worker；完成 RAR 外部工具/库在 Docker 镜像中的实测支持。

**Gate G4**：

- 离线算法向量与 HTTP 请求快照 100% 通过；
- **受控真实 115 验证（需用户明确授权并提供测试目录）**：
  - 只读测试先行（空间、目录分页、云任务列表、缩略图、少量直链解析）；
  - 写测试默认关闭，只在手动指令下对专用测试文件夹执行单个小文件上传、单个测试链接转存、创建/重命名/移动/删除测试目录与文件，调用间隔严格受限，全程监控 `errno`；
  - 任一阶段出现 `911`、验证码或异常 `99` 风控立即中止全部后续写测试并暂停后台 worker，不带病重试；
- 压缩包测试集覆盖：正常 zip/7z、加密 zip/7z、可解压的 RAR（确认镜像后端）、`../` 路径穿越包、超大声明未压缩体积包、错误密码与多密码候选；
- 停机重启恢复测试：在本地临时模拟 worker 队列中断，重启后状态 JSON 可解析、不重复提交非幂等离线/上传任务。

### 8.7 Phase 5：MCP 切换与 Python 下线

主要工作：

1. 按 6.6 节实现 `rexhub-mcp` 23 个只读工具与 `/api/mcp/guide`（`guide` 中关于后端实现、工具描述与 P2P 时间筛选等说明保持准确）。
2. 先用 Python MCP 官方客户端对拍，再用真实 DSH 配置指向测试实例验证完整流程。
3. 全量路由表检查：确认 `177 + health`、MCP 全部方法、异常尾斜杠路径都由 Rust 显式处理，回退代理在一个完整使用观察周期内**命中次数为 0**（观察期长短由实际使用频率决定，以核心流程全部人工走过且 fallback 计数为 0 为准）。
4. 移除过渡期回退代理代码或默认关闭（保留内部源码历史即可，不留无人使用的回退地址死配置）；从 `supervisord` 删除 `program:api`（Python），把 Rust 二进制直接放 `8020`（可继续由 supervisor 守护与 Node 并排，进程模型最小改动）。
5. 精简运行镜像（见第 10 章），保留 `/app` 下目录与数据挂载契约；更新 `healthcheck.sh` 与 CI。

**Gate G5**：

- DSH 与 Python MCP 客户端 E2E 全通过；
- 连续全功能回归与压力浸泡测试无内存/FD/连接泄漏；
- 纯 Rust 镜像在 `linux/amd64` 和 `linux/arm64` 均构建成功并通过冒烟测试（除非仍有已证明的非 Rust 外部工具架构约束）；
- 回滚演练验证：把 NAS/测试环境切回保留 Python 的上一版镜像后，新写入的 `meta.db` 和 JSON 数据仍能被旧版正常读取。

---

## 9. 测试、契约对拍与性能验收体系

### 9.1 四层测试金字塔

1. **纯函数 Golden + Property 测试（Rust `cargo test` + `proptest`）**
   - 分类：地区冲突、六区优先级、英文短厂牌边界、R18 前缀覆盖、URL 编码 `dn` 文件名；所有输入不得 panic，未知返回 `None`。
   - 标题清洗/番号/资源格式化：固定真实样本 + 随机插入空白、括号、清晰度词、全角字符的变异测试，和 Python 函数双跑 diff。
   - 目录映射：把现有 `test_pan_targets.py` 4 组扩成覆盖全部 source、别名、六区 `maker_targets`、显式 `folder_cid`、旧字段继承的笛卡尔用例（几百个组合纯内存微秒级跑完）。
   - 115 密码学/pickcode：Python 离线生成的固定向量字节级比对 + `proptest` 随机输入跨语言一致性脚本。
   - HMAC 与 m3u8：含相对 URL、`../`、带 query 的分片、主 playlist 嵌套子 playlist、非法 scheme/`file:` URL 拒绝。

2. **黑盒差分测试（Python 参考服务 vs Rust 候选服务）**
   - 同一组 HTTP 场景脚本分别打两台隔离实例，比较：
     - HTTP 状态码；
     - 关键 headers（白名单式逐项核对 `Set-Cookie`、`Content-Type`、`Content-Disposition`、`WWW-Authenticate`、`Retry-After`、`Cache-Control`、`X-Accel-Buffering`、`Accept-Ranges`/`Content-Range` 等）；
     - JSON body（解析后结构化比较；仅对时间戳、随机 session id、`expires_in` 等登记过的易变路径做掩码）；
     - NDJSON 行序列（`site` 到达顺序本身并发无序时按集合/规则比，最后必须有 `done`）；
     - multipart 上传响应与落盘/远端 mock 收到的文件名、大小、字段。
   - Mock 上游服务器可控模拟：慢响应（10s）、立即 500、429、HTML 非 JSON、分块慢速流、302 跳内网地址、跨域 302 需剥 Cookie——这些是差分测试比人工点点点更有价值的地方。
   - 所有差异只允许两种结果：修复 Rust 使其一致，或在 `intentional_differences.yaml` 明确登记并经人工确认。

3. **真实存储与协议集成测试**
   - 临时 PG 16 容器（与 NAS 相同 `pgvector/pgvector:0.8.6-pg16`、`lc_collate=C`）加载脱敏表结构与小批量真实分布数据，测试索引命中、排序、分页不重复、`article_resources` 聚合、超时取消（`sqlx` query 取消后 PG `pg_stat_activity` 对应查询确实消失）。
   - SQLite 并发测试：两个连接池同时读写 `meta.db`（模拟过渡期残留 Python 只读会话 + Rust 写会话），验证 WAL、`busy_timeout` 与 `BEGIN IMMEDIATE` 不产生 `database is locked` 或丢更新。
   - MCP 端到端：Python `mcp` client + DSH 实测。
   - 前端验证：不引入重型浏览器到后端抓取链路；用本机真实浏览器会话（浏览器验证 skill）跑核心流程冒烟与控制台零报错检查，另加 iOS 模拟器/单测网络层验证。

4. **115 受控真实验证**：严格遵守「低频、专用目录、手动触发写测试、风控信号立即停」原则，禁止批量帖子爬取式测试（与项目既有 E2E 小批量原则一致）。

### 9.2 压测与故障注入场景

| 场景 | 负载与注入方式 | 重点观测指标 | 验收标准（目标值，需在基线机上验证） |
|---|---|---|---|
| 混合读接口并发 | mock 上游固定延迟 50ms，并发 10 / 50 / 100 打 `/search/scope`、浏览、片商列表 | p50/p95/p99、吞吐、RSS、CPU、打开 FD 数 | 吞吐显著高于单 worker Python；p95 不退化；RSS 稳定不随时间单调上涨 |
| 聚合单源卡死 | 5 源中 1 源挂起不响应，其余正常 | 整接口返回延迟、后台遗留请求数、线程/任务数 | 返回时间 ≤ 该页预算 + 合理调度余量（建议 `< budget + 300ms`）；超时后 1s 内无残留上游请求任务 |
| 重复并发请求缓存击穿 | 同一关键词 50 个并发同时请求 | mock 上游收到的实际请求次数 | single-flight 生效，上游收到接近 1 次/源而非 50 次 |
| NDJSON 慢客户端与断连 | 数百个 NDJSON 连接，部分停止读取、部分中途关闭 | 队列深度、RSS、上游连接关闭时间 | 有界 channel 满时产生背压而不爆内存；断开后上游流在亚秒级取消 |
| 媒体流代理多并发拖动 | 模拟 32~64 路流，频繁发 Range 请求并在下载 10% 后断开 | FD、TIME_WAIT、CPU、线程池占用、回源连接关闭 | 无 FD 泄漏；Rust 任务/内存平稳；Range 与 206 头 100% 透传正确 |
| 纯 CPU 分类基准 | 同一语料 100,000 次分类 | 单核吞吐与耗时 | 相对当前 `0.69ms/条`（约 1,450 条/s）目标提升 **10 倍以上**（目标 `< 0.05ms/条`，用 criterion 证明） |
| 停机优雅退出 | 运行中有在途 NDJSON/流式连接、流代理和可恢复后台任务时发 SIGTERM | 退出耗时、状态文件完整性、残留临时文件 | 在 `stop_grace_period`（30s）内退出；状态 JSON 可解析；无半截临时文件 |

### 9.3 性能收益合理预期（不夸大）

Rust 能带来明显收益的部分：

- **CPU 与规则匹配**：消除解释器循环与巨型回溯正则（分类热点 91% 的实测来源），加上自动机预过滤，提升一个数量级是合理工程目标，但必须以 benchmark 实测确认。
- **并发长连接与流**：Python 单 worker 下同步生成器/线程池/锁睡眠混合模型在连接数高时调度开销明显；Rust Tokio 在相同内存下支撑更多并发流式连接/流代理与检索任务，断连取消干净利落。
- **基础内存占用与常驻连接池**：Python 冷进程未连接外部池已约 125 MB max RSS；Rust API 进程在纯 Rust 终态稳态 RSS 有望降到几十至一百多 MB 量级（取决于 PG 池缓存、Jieba 词典、正则/AC 自动机大小与 moka 缓存预算）。注意：**词典和自动机本身是常驻内存**，若同时加载完整 jieba 词典 + 8,500 分支结构，需要实测总 RSS；不要只凭「Rust 省内存」拍脑袋定目标。建议目标设为「容器 2 GiB 限额下稳态 API RSS 留有数倍余量（例如内部目标 `< 300 MiB`，以实测调整）」。
- **镜像体积与启动**：去掉 Python 运行时与 site-packages（本机 macOS venv 为 179 MB，Linux 含原生依赖通常更大）可显著减小镜像与 Python 包漏洞面；但 Next standalone + Node 22 仍保留，镜像不会变成几 MB 的纯静态二进制，构建后应以 `docker images` 实测为准。

Rust **不会自动改善**的部分：

- 外部源响应慢、AVDB/CloudSaver 超时、115 风控；
- PG 中文 `ILIKE` 在无 `cjk_bigrams` GIN 函数时的全表扫描（`bitmagnet_client.py:184-229` 已说明单次可达 20s，Rust 并发更多反而可能把 PG CPU 打满——因此 Rust 版仍要保留该源的 statement timeout 与并发隔离）；
- `LATERAL` 大查询和不合理索引；
- PWA 前端 hydration 与客户端渲染速度（本次只重构后端）。

---

## 10. CI/CD、Docker 镜像与部署回滚设计

### 10.1 多阶段 Dockerfile 演进

#### 过渡期镜像（Python 回退仍存在）

- Stage 1：Next web-builder（完全不变）。
- Stage 2：Rust builder（`rust:bookworm` 固定 toolchain 版本，启用 BuildKit cache mount 缓存 cargo registry 与 target，或用 `cargo-chef` 预构建依赖层；`cargo build --release --locked`）。
- Stage 3：运行层继续沿用 `python:3.12-slim-bookworm` + Node 22 + supervisor + `libvips42`，额外加入：
  - `/usr/local/bin/rexhub-server` Rust 二进制；
  - 验证并安装实际需要的解压后端（经过许可证与 RAR 实测选定后再装，不盲装一堆包）；
- `supervisord.conf` 增加 `program:rust-api`（或 `program:api` 改为启动 Rust）绑定 `127.0.0.1:8020`，原 Python uvicorn 改为 `127.0.0.1:8021` 并设置启动顺序/健康依赖，确保 Rust 回退代理不会在 Python 尚未就绪时返回误导性错误（启动未就绪路由返回 503 而非重试 POST）。
- 注意过渡期内两个进程共享 `2g` 内存上限：必须限制 Python PG 池、Rust PG 池和缓存预算总和，不能各自按单机满额配缓存。若本地 NAS 测试发现 2 GiB 紧张，可在过渡期临时调整测试环境内存限额评估，正式切完 Python 后恢复并验证余量。

#### 终态纯 Rust + Node 镜像（Python 完全下线后）

- 运行基础镜像改为 `debian:bookworm-slim`（**与 Rust 构建镜像 glibc 主版本保持一致**，避免在新版 Debian/Ubuntu 上编译后报 `GLIBC_2.xx not found`；若改用 `rust:bookworm` 构建则天然一致）。
- 运行依赖只保留：`ca-certificates`、`curl`（healthcheck 用）、Node 22、supervisor、以及经实测确认必需的归档后端工具（若选纯库解压则连外部归档工具都不需要）。
- 不再 `pip install`、不复制 `api/` Python 源码、不需要 `requirements.txt`。
- **保持 `/app` 目录布局不变**：
  - `/app/rexhub-server`（或 `/app/server`）
  - `/app/web/`（Next standalone、`public`、`.next/static`）
  - `/app/maps`、`/app/web/src/config`
  - `/app/config`（挂载）、`/app/data`（挂载）
  - Rust 里配置根目录不要再用 Python 的 `Path(__file__).parents[3]` 隐式推导，改为显式默认 `/app`（本地开发默认取 workspace `server/` 或由环境变量/命令行指定），避免二进制位置变化导致路径推导错误。
- 非 root 运行安全建议：当前 supervisor 配置 `user=root`，而 NAS 挂载 `./data` 内文件可能已归属 root。为不让「改 UID 导致 data 目录权限拒绝」混入 Rust 切换，本次建议先保持与现网一致的用户运行，非 root 化作为后续独立运维项处理。

### 10.2 CI 流水线改造

`.github/workflows/docker-build.yml` 当前是 checkout → buildx → 直接 push。建议改为：

1. `backend-python-tests`（过渡期保留至 Python 下线）：跑单测与契约对拍工具自检。
2. `rust-check`：
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --locked -- -D warnings`
   - `cargo test --workspace --locked`
   - 对关键并发原语可补 `tokio::test` 取消/超时测试；涉及复杂无锁结构时再引入 `loom`（普通业务代码不需要）。
3. `contract-diff`：起 Python 参考 + mock 上游 + Rust 候选，跑黑盒差分套件；存在未登记差异直接失败。
4. `web-check`：`npm ci`、`tsc --noEmit`/现有 lint、必要 smoke build。
5. 以上全部通过后进入 `build-push`：
   - 平台支持 `linux/amd64,linux/arm64`；
   - 若过渡镜像仍带 Python 包：先在 arm64 构建中验证所有依赖 wheel/源码可编译，删掉 `quickjs` 后确认 glibc 与原生依赖（如 `libvips`）在 arm64 正常；
   - Rust 交叉编译不要用 QEMU 硬跑完整 Rust 编译（极慢）：优先使用原生 arm64 runner 或交叉编译工具链（`cross` / 预配置 target linker），cargo cache 按 target 三元组分键。

### 10.3 发布、NAS 同步与回滚 SOP（严格遵循项目发布纪律）

日常开发阶段：

1. 只在本机/本地 Docker 测试环境修改与验证；**不自动 git commit、不推 tag、不构建推 Docker Hub、不碰 NAS 容器**。
2. 每个 Phase 完成后向用户汇报实测差异报告、性能对比表和遗留风险，由用户决定是否进入下一批或合并发布。

正式发布阶段（仅在用户明确要求后执行）：

1. 确认 GitHub 代码同步、版本号升级策略与镜像 tag（参考现有 1.0.x 递增规则）。
2. 先在本地构建最终镜像并用本地数据副本验证，推镜像前确认 CI 测试全绿。
3. NAS 切换前备份（与此前 1.0.6/1.0.9 升级一致的稳妥做法，并加强 SQLite 一致性）：
   - 备份 `docker-compose.yml`（带时间戳）；
   - 用 SQLite Online Backup 或短暂停写方式备份 `data/meta.db`（连同 WAL 一致性），备份 `data/rexhub/*.json`、`data/rexhub/p115cache/`、`data/rexhub/stream.key`、`config/`；
   - 保留上一个可用镜像 tag（如当前稳定版本），不只留 `latest`。
4. 拉取新镜像后先启动观察：`docker logs` 无 panic/迁移失败；`/health` 正常；容器 `healthy`；检查回退代理命中率、115 风控日志、PG 慢查询日志。
5. **回滚路径**：
   - 单域功能异常且过渡期 Python 仍在：把该域路由归属切回 Python（只限静态路由表切换；在途已提交的非幂等写操作不重放），再修复 Rust；
   - 整体回滚：恢复备份的旧 Compose / 切回旧镜像 tag。因为数据库迁移坚持 **expand-only**、JSON 格式保持不变，旧 Python 代码能直接读迁移后的库；若发现必须改字段语义，先双写/双读过渡，绝不在第一版 Rust 迁移里删改旧列。

### 10.4 可观测性（不增加无效 UI 配置）

- `tracing` 结构化日志字段：`request_id`、method、route 模板（不要把带 token 的完整 URL query 打日志，尤其短剧签名链接和分享密码）、status、latency_ms、upstream、user_id（内部 id 即可），遵循用户要求「仅保留必要日志，删除调试打印与临时落盘」。
- 关键内部计数器通过日志/内部状态观测（不需要先做花哨监控页面）：
  - 回退到 Python 的请求数（过渡期核心指标，正常应逐批降到 0）；
  - `sourceErrors` 各源超时/失败次数；
  - 115 风控闸门排队长度、`errno 911/99` 次数、离线 soft-ok 比例；
  - PG pool checkout 等待时间、慢查询 `statement_timeout` 次数；
  - 流式连接活跃数与被取消任务数。
- 若接入 Prometheus `/metrics`，只绑定内网回环 `127.0.0.1` 或受保护端口，不公开暴露给局域网匿名用户；在确实接入采集前不为了好看加空指标页。

---

## 11. 风险登记册与「不建议做」清单

### 11.1 风险登记册

| 风险 | 概率 | 影响 | 缓解措施 | 触发回滚/暂停信号 |
|---|---|---|---|---|
| 115 私有算法移植边界差异导致上传/直链失败 | 中 | 高（核心转存/播放不可用） | 纯 Python 源码离线生成数千测试向量；只移植用到的窄接口；4A 只读直链灰度后再切写 | `download_url` 解密/签名错误或上传 errno 异常集中出现，立即切回 Python 115 |
| 115 上游风控升级（验证码 911 / 封控） | 中高 | 极高（账号风险） | 统一限速闸门、保留 UA/稳定点、禁止重试风暴、小批量手动写验证、监控熔断 | 出现 `911` 或非预期连续 `99`：立即停止测试与后台自动任务 |
| 隐式接口契约不匹配（字段名、401 文案、Envelope 混用、HEAD/307） | 高（不防必现） | 高（PWA/iOS 部分页面静默异常） | 黑盒差分 + RBAC 矩阵 + PWA/iOS 真实客户端联调；不全局 `rename_all`、不统一 Envelope | 差分出现未登记差异或客户端模型解码失败 |
| 过渡期双进程配置/队列双写 | 中 | 极高（配置回滚覆盖、重复离线/解压任务） | 严格第 7.3 节单写者矩阵；整域切换；Python worker 单实例开关；备份按 progress 同进程切 | 发现两边同时写同 JSON/同队列或日志出现重复任务 ID |
| RAR/加密归档在 Rust/镜像内解不开或炸盘 | 中 | 中高（本地解压失败、磁盘满） | 先测支持矩阵再选库/工具；解压前预检总大小与磁盘余量；外部进程超时 kill；保留云端解压主路径 | 压缩测试集失败或临时盘使用超过阈值 |
| `rmcp` 会话/响应细节与 DSH 不兼容 | 中 | 中（MCP 客户端断连或工具报错） | 固定 `rmcp` 版本；Python `mcp` 客户端 + DSH 双 E2E；最后一批独立切换 | DSH 握手/session 复用失败则 MCP 继续留 Python 路由回退 |
| SQLite 并发写锁竞争或迁移后无法回滚旧镜像 | 低-中 | 高（认证/设置不可用） | WAL + 30s busy_timeout + 短事务 + `BEGIN IMMEDIATE`；expand-only schema；Online Backup | 启动迁移报错或持续 `database is locked` 超阈值，回滚镜像与库备份 |
| 迁移中顺手「优化」SQL 改变排序/聚合语义 | 中 | 高（排序回退到旧日期、资源数错、跨帖误去重） | 第 5.4 节不变量逐条写 PG 集成测试；在真实数据副本 `EXPLAIN` 对比 | 列表首条日期、帖子卡片数量或 `row_index` 用例偏离基线 |

### 11.2 明确不建议做的事

1. **不建议在第一步删除 Python 并一次性上线全量 Rust**：测试覆盖当前只有 22 个离线单测，直接全切等于拿用户数据与 115 账号赌手写重写无误。
2. **不建议长期维护 Rust 微服务群 + Python 主服务**：会增加容器/进程间认证传递、配置同步、错误格式转换与部署复杂度，违背当前刚收敛为「单容器单 API 实例」的架构方向。
3. **不建议用 `driver115` 这类极新、低使用量 crate 直接承担生产 115 核心链路**：可作为阅读参考，不作为未经审计的信任依赖；自研窄接口客户端可控性更高。
4. **不建议为了「架构干净」全局统一响应 Envelope、字段 camelCase 或 HTTP 错误码**：那会同时改坏 PWA、iOS 与第三方调用方，违背「功能保持一致」。
5. **不建议把 Python 代码逐行直译成 Rust 的巨型函数和全局 `Mutex<HashMap>`**：那会得到编译慢、锁争用高、SQL 一样慢的新屎山。先理顺查询、状态机与边界，再写 Rust。
6. **不建议在过渡期靠「请求失败再转发另一边」做高可用**：非幂等 115 转存/上传/删除会重复执行。只能按静态路由归属分流。
7. **不建议在重构中顺便改大量 UI 交互或新增未实现的设置项**：本次范围是后端等价重构；若确有配置语义变更，单独列清单经用户确认后再调整 UI，遵守「不开假配置」。

---

## 12. 最终建议与下一步决策

### 12.1 推荐路线图总结

```text
Phase 0  契约冻结 + Python 快速止血 + 离线测试向量/语料 + CI 门禁
   │  （Gate G0：自对拍零差异、RBAC/状态归属清单齐全、备份恢复验证）
   ▼
Phase 1  Rust 工程骨架 + text 纯规则（Aho-Corasick 分类）+ scope 聚合搜索先跑起来
   │  （Gate G1：纯函数 100% 语料一致、取消真生效、差分通过）
   ▼
Phase 2  PG 资源检索 + 片商/影视读取 + 流代理/短剧/MorePlay 流
   │  （Gate G2：PG 真实索引与 SQL 性能验证、PWA/iOS 播放与详情联调通过）
   ▼
Phase 3  认证/设置/JSON 状态/备份按「单写者域」整组切换
   │  （Gate G3：存量会话无感延续、并发写与背压测试通过）
   ▼
Phase 4  115 专项：4A 只读/扫码/直链灰度 → 4B 上传/转存/分享/解压状态机
   │  （Gate G4：离线算法向量全过、受控真实 115 风控零异常、归档安全测试过）
   ▼
Phase 5  rmcp 23 工具切换 + DSH 实测 → 观察回退命中为 0 → 删除 Python 与 Python 镜像层
```

### 12.2 是否现在就该开始？

- 如果目标是解决当前线上卡顿、OOM 隐患和 arm64 构建：**先只做 Phase 0 就非常划算**，不依赖任何 Rust 决策。
- 如果确认要做 Rust 全后端终态：**建议立项直接走 Phase 0 → Phase 1 的 Rust 进程路线**，而不是先花大力气做 PyO3 绑定再往 Python 里嵌（PyO3 可以作为纯 CPU 应急工具，但对全后端迁移来说多数胶水代码最后会被扔掉）。
- 整个迁移最大的工作量不在普通 HTTP handler，而在：
  1. `search`/`browse` 那套复杂 PG 查询与帖子聚合语义的拆解与 SQL 优化；
  2. 115 窄客户端（协议算法可离线验证，主要成本在请求细节、上传 OSS 流程、稳定点 KV、风控与解压状态机）；
  3. 隐式契约（函数体内管理员权限、混合命名 JSON、NDJSON/代理头）的差分测试覆盖。

---

## 附录 A：177 个 `/api` 端点按文件归属速查

以下供迁移时建立「文件 → crate/module」映射索引（完整参数与模型以 Phase 0 导出的 `openapi.json` 快照为准）：

1. `auth/routes.py`（15，`/api/auth`）：`status`、`me`、`users`、`api-tokens`（GET）；`register`、`login`、`logout`、`password`、`users`、`api-tokens`、`users/{user_id}/password`、`users/{user_id}/sessions/revoke`（POST）；`users/{user_id}/role`（PUT）；`users/{user_id}`、`api-tokens/{token_id}`（DELETE）。
2. `core/conn_settings_routes.py`（15，`/api/settings`）：`GET/PUT tmdb`、`GET/PUT p115`、`GET p115/status`、`GET/PUT network`、`POST tmdb/test`、`POST p115/folders`、`POST p115/validate`、`POST p115/qrcode/{start,status,complete}`、`POST network/test`、`POST network/flare-test`。
3. 各源设置（每个 2 个，GET/PUT）：`search/avdb_routes.py`（`settings/avdb`）、`search/cloudsaver_routes.py`（`settings/cloudsaver`）、`search/p2psearch_routes.py`（`settings/p2psearch`）、`search/web_search_routes.py`（`settings/web-search`）、`core/moreplay_routes.py`（`settings/moreplay`）、`core/moviepilot_routes.py`（`settings/moviepilot`）。
4. `rexhub/routers/settings.py`（7）：`GET/PUT icon-libraries`；`GET icon-libraries/{preview,thumb,asset,cover,info}`。
5. `core/db_settings_routes.py` 参数化工厂（2×8=16）：`GET/PUT /settings/{resource-db,bitmagnet-db}`；`POST .../test`；`GET .../backups`、`GET .../backups/progress`、`POST .../backups/{export,import,upload-import}`。
6. 资源与磁力（15）：`search/resource_routes.py` 7（`GET browse,prefix,prefix-covers,prefix-range,resources/search,resources/{hash}`、`PUT prefix-range`）；`search/magnet_routes.py` 5（`GET magnet/{search,detail,resolve,preview,meta}`）；`search/scope_routes.py` 1（`GET /api/search/scope`）；`rexhub/routers/search.py` 2（`GET /api/search`、`GET /api/search/services`）。
7. 外部搜索健康/搜索（7）：`avdb/health`（GET）、`avdb/test`（POST）；`cloudsaver/health`（GET）、`cloudsaver/search`（GET）、`cloudsaver/test`（POST）；`p2psearch/search`（GET）、`p2psearch/test`（POST）。
8. `core/moviepilot_routes.py` 非设置（10）：`GET moviepilot/{list,detail,related,person,person/credits,media-search,search,download/status}`、`POST moviepilot/{download,test}`。`core/moreplay_routes.py` 非设置（5）：`GET moreplay/sites`、`GET media/moreplay/streams`、`GET media/moreplay/streams/live`、`GET media/moreplay-proxy`、`POST moreplay/test`。
9. `makers/router.py`（25，`/api/makers` 全 GET，需登录）：`rank,playback,latest,top,years,recommend,hot-reviews,reviews,actors,tags,browse,image,search,movie-search,movies,torrents,movie/{movie_id},movie/{movie_id}/play-sources,entity,actor-detail,actor-recommend,lists/related,list-detail,recent-viewed,account`。
10. `rexhub/routers/pan.py`（27，`/api/pan`）：`GET account,cloud,list,play,thumb,progress,extract/{config,preview,status}`；`POST cloud,cloud/{retry,clear,delete},save,offline,share,folder,delete,rename,rename-batch,move,copy,upload,extract/{start,stop}`；`PUT progress,extract/config`。
11. `rexhub/routers/shortdrama.py`（14，`/api/shortdrama`）：`GET sites,settings,brand/{filename},search,{site}/{categories,catalog,search,lists,rank},{site}/series/{series_id},{site}/episodes/{episode_id}/{play,stream}`；`PUT settings`；`POST test`。
12. 服务/媒体/后台（8）：`GET /api/services`、`GET /api/services/{service_id}/media`；`GET /api/media/cover-proxy`、`GET /api/media/stream-proxy`；`GET/POST /api/admin/services`、`POST /api/admin/services/probe`、`DELETE /api/admin/services/{service_id}`。
13. 其他（1）：`GET /api/mcp/guide`。另 `GET /health`。

> 注意静态/参数路由冲突检查：`resource_routes.py` 中 `/resources/search` 需先于 `/resources/{hash}` 命中；`shortdrama.py` 中 `/settings`、`/sites`、`/brand/{filename}`、`/search` 需避免被 `/{site}` 错误吞掉；Axum 的 `matchit` 通常静态优先，但仍需用测试请求验证 `/api/shortdrama/settings` 不被当成站点名 `settings` 处理。

---

## 附录 B：当前 23 个 MCP 只读工具名称

`mcp_api/server.py` 中 `@mcp.tool` 装饰器实测共 **23** 个，函数名即注册工具名（迁移时用 `tools/list` 实测再核对一遍 tool name override）：

```text
search_scope, sehuatang_search, sehuatang_detail, bitmagnet_search,
bitmagnet_detail, cloudsaver_search, sehuatang_browse, media_search,
media_detail, media_person_works, av_search, av_movie, av_actor_works,
av_browse, av_tags, av_maker_works, av_rank, av_latest, av_entity,
av_list_detail, media_discover, sehuatang_boards, web_search
```

注意：部分工具名带 `web_search`（调用网络搜索配置），虽然访问外部网络，但属于外部搜索只读语义；不得把 115 写入工具混入 MCP server。

---

## 附录 C：关键证据文件索引（便于后续逐条复核）

| 主题 | 文件与位置 |
|---|---|
| 应用入口、lifespan、中文 422、CORS、MCP 挂载 | `server/api/app/main.py:61-78, 89-163, 176-249` |
| Cookie/Bearer 优先级、忽略 query token、401 文案 | `server/api/app/rexhub/auth_guard.py:15-49` |
| 会话/API Key/bcrypt/最后管理员/改密撤会话 | `server/api/app/auth/store.py:331-353, 356-392, 440-515` |
| 短剧流签名（TTL、HMAC、`stream.key`）与流转发 | `server/api/app/rexhub/routers/shortdrama.py`（配合 `test_shortdrama_stream.py`） |
| SQLite 连接封装与 schema | `server/api/app/core/db.py:73-178, 209-291` |
| 设置缓存、change hook、进程内 RMW 锁 | `server/api/app/core/settings_store.py:24-125` |
| PG 池、双 PG 栈 | `server/api/app/core/pg.py`、`search/bitmagnet_pg.py`、`rexhub/resource_search/db_source.py:8-95` |
| 聚合深分页、线程取消、合并去重、`hasMore`、裸 JSON | `server/api/app/search/scope_routes.py:52-54, 489-712` |
| Bitmagnet 中文 ILIKE 与 `cjk_bigrams` 条件 | `server/api/app/search/bitmagnet_client.py:184-235` |
| 资源浏览/搜索巨函数 | `server/api/app/search/resource_service/browse.py:97`（483 行）、`search.py:189`（386 行） |
| 磁力文件缓存逐 hash 开 SQLite 连接 | `server/api/app/search/torrent_meta.py:195-240, 376-403` |
| 前缀全表 LATERAL 扫描与请求内刷新 | `server/api/app/prefix/ranges.py:219-288`、`search/resource_routes.py:53-85` |
| 片商分类正则与 CJK 扫描 | `server/api/app/p115/classify.py:101-190, 233-295` |
| jieba POS 分词输出契约 | `server/api/app/search/jieba_cut.py:1-27` |
| 115 目录来源、别名与三级回退 | `server/api/app/rexhub/pan_targets.py:11-159`、`tests/test_pan_targets.py` |
| 115 P115Client 封装、上传、分享 100 截断、缩略图缓存 | `server/api/app/rexhub/pan115.py:145-200, 449-473, 737-826, 877-960` |
| 115 Cookie WebAPI 直连、errno 提示与表单编码 | `server/api/app/p115/client.py:1-120` |
| 115 云下载批次节流与直链/分享辅助 | `server/api/app/p115/offline.py`、`share.py` |
| 解压状态机与归档检查 | `server/api/app/p115/extract_worker.py:171-305, 1135-1225` |
| 115 上传 20GiB/1GiB 限制与流式落盘 | `server/api/app/rexhub/routers/pan.py:44-45, 615-648` |
| 媒体流代理 SSRF、每请求新 client、同步 generator | `server/api/app/core/stream_proxy.py:15-183` |
| MorePlay NDJSON 行格式与响应头 | `server/api/app/core/moreplay_routes.py:669-707` |
| MCP 23 工具、Streamable HTTP 参数与 Bearer | `server/api/app/mcp_api/server.py:58-819`、`mcp_api/auth.py`、`main.py:234-238` |
| 115 纯 Python 算法包（离线可移植依据） | `.venv/lib/python3.12/site-packages/p115cipher/{__init__.py,util.py,aes.py}`、`p115pickcode/__init__.py`、`p115oss/`（外部依赖源码，不提交进本仓库） |
| Docker / Compose / Supervisor / CI | `server/Dockerfile`、`server/docker/supervisord.conf`、`server/docker-compose.yml`、`deploy/nas-docker-compose.yml`、`.github/workflows/docker-build.yml` |
