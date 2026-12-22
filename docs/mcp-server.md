# 原生 MCP 服务（只读资源检索）

RexHub 后端内置 Streamable HTTP MCP 端点，供 DeepSeek Harness（DSH）等 MCP 客户端直接接入，无需另写适配器进程。

- 端点：`http://<NAS_IP>:3020/api/mcp`（Web 3020 的 `/api/*` 反代到 API 8020，无需额外暴露端口）
- 传输：MCP Streamable HTTP（`json_response` 模式，支持会话）
- 鉴权：`Authorization: Bearer <token>`
  - 推荐：容器环境变量 `REXHUB_MCP_TOKEN` 配置长期静态 token
  - 也接受有效的 RexHub 登录会话 token（`POST /api/auth/login` 返回 `data.token`，30 天）
  - 两者都不匹配时返回 401
- 只读：仅暴露资源检索工具，不暴露设置、用户管理、115 写入接口

## 工具（14 个，全部只读）

### 聚合与本地资源库

| 工具 | 作用 |
|---|---|
| `search_scope` | **首选**。多源聚合搜索：`scope=movie`（Bitmagnet+CloudSaver）/ `scope=maker`（AVDB+Bitmagnet+色花堂）；支持 `page/page_size(1-20)/sort_type/filter_time/filter_size/source` |
| `sehuatang_search` | 色花堂资源库直查（关键词≥2 字符，可加 `region` 等筛选） |
| `sehuatang_browse` | 色花堂资源库浏览（板块 / 关键词 / magnet / ed2k 筛选） |
| `sehuatang_detail` | 按色花堂资源 hash 取详情（链接、文件、预览图等） |
| `bitmagnet_search` | Bitmagnet 本地磁力库直查 |
| `bitmagnet_detail` | 按 infohash 取种子详情（文件列表、磁力链接等） |
| `cloudsaver_search` | CloudSaver 网盘搜索直查（分享链接/提取码） |

### 影视元数据（经 MoviePilot）

| 工具 | 作用 |
|---|---|
| `media_search` | TMDB / 豆瓣 / Bangumi / AniList 元数据搜索（含头条主演与影人 ID） |
| `media_detail` | 影视详情（简介、评分、主演、IMDb ID） |
| `media_person_works` | 按影人 ID 列出参演/相关作品 |

### AV 片库（JavDB/AVDB）

| 工具 | 作用 |
|---|---|
| `av_search` | 按 `type=code/movie/actor/maker/series/director/list` 搜索 |
| `av_movie` | 影片详情 + 磁力种子列表 |
| `av_actor_works` | 按演员 id 列出作品 |

### 网络

| 工具 | 作用 |
|---|---|
| `web_search` | 公开网络搜索（SearXNG / Serper / Brave；需在 RexHub 设置里启用，未启用返回 `ok:false`） |

### 未通过 MCP 暴露的能力（有意保留）

| 能力 | 原因 |
|---|---|
| RexHub `p115_save`、`/api/p115/*`（115 文件/转存/离线） | 115 写入统一交给 115 网盘管理 MCP（`@115master/mcp`），避免同账号双客户端叠加请求 |
| MoviePilot PT 搜索/下载、MorePlay 播放源、短剧/片花、播放代理、翻译 | 非资源发现主链路，或涉及播放/写入 |
| 设置、用户、插件、服务管理接口 | 管理面不对外暴露 |
| 小花 AI 对话 | DSH 本身就是对话端，不需要再调 RexHub 的 LLM 对话接口 |
| AVDB 榜单/最新/演员库浏览等展示接口 | 已由 `scope=maker` + `av_*` 覆盖主要检索；需要可再加 |

## 鉴权与「API 直接登录」

- **DSH 推荐方式**：配置 `REXHUB_MCP_TOKEN` 静态 token，DSH 带 `Authorization: Bearer <token>` 直连，无需用户名密码。
- **REST / 需要用户会话的场景**：`POST /api/auth/login`（JSON：`{"username":"...","password":"..."}`）会返回 `data.token`，该 token 可直接作为 `Authorization: Bearer <token>` 调所有需要登录的 REST API 与 `/api/mcp`，有效期 30 天（Cookie 会话同源）。
- 如果希望把 MCP token 放进 RexHub 设置页管理（而不是 compose 环境变量），可后续再加设置项；当前实现以环境变量为准。

## 启用（NAS Docker）

1. 在 `/vol1/1000/Docker/rexhub/docker-compose.yml` 的 `environment` 增加：

```yaml
      REXHUB_MCP_TOKEN: "换成一串足够长的随机值"
```

2. 重建镜像并启动（镜像内已安装 `mcp` 依赖）：

```bash
cd /vol1/1000/Docker/rexhub
docker compose build && docker compose up -d
```

（若使用 GitHub Actions 推镜像，则 push 后 `docker compose pull && docker compose up -d`。）

3. 冒烟验证（无 token 应为 401，有 token 应返回 initialize + session id）：

```bash
curl -i -X POST http://192.168.2.38:3020/api/mcp \
  -H 'Authorization: Bearer <REXHUB_MCP_TOKEN>' \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}'
```

4. `web_search` 需要在 RexHub「设置 → AI 模型 → 小花」里启用网络搜索（NAS 上已有 SearXNG `http://192.168.2.38:8085`）；`media_*` 依赖 MoviePilot 设置（NAS 上已配置）。

## DSH 接入

在 DSH 的 `cordis.patch.yml` 增加：

```yaml
- insert:
    - id: mcp-rexhub
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: rexhub
        transport: streamable-http
        url: http://192.168.2.38:3020/api/mcp
        headers:
          Authorization: Bearer <REXHUB_MCP_TOKEN>
        toolLoading: on-demand   # 14 个工具，按需加载
        toolCallTimeoutMs: 90000
```

- `search_scope` 单次聚合预算最长 25s（深页 60s），`toolCallTimeoutMs` 建议 ≥ 90000。
- 不要把 MCP token 写入 Skill、聊天或截图；不要把 3020 直接暴露公网（该端点能读取资源搜索结果）。

## 测试

```bash
cd server/api
.venv/bin/python -m unittest discover -s tests
```

`tests/test_mcp_api.py` 覆盖 Bearer 鉴权与只读工具注册；本地已用 MCP Python SDK 验证直连与 Next `/api` 代理两种链路。
