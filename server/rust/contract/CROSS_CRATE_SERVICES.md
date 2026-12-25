# 跨 Crate 公开服务接口契约（search / media / ai / pan / server）【统一签名版】

> 目的：让 `server` 的 MCP `McpServiceBackend` 适配器能够跨 crate 直接调用真实业务服务，同时保持依赖无环。
> **统一约定**：所有下列服务方法均为 `async fn`，签名统一为 `(&self, args: &serde_json::Value) -> rexhub_core::ApiResult<serde_json::Value>`。`args` 是 JSON 对象，字段名与下方列出的 Python 参数名完全一致（蛇形命名；值为 Null 表示 Python `None`）。
> 各 Service struct 均 `#[derive(Clone)]`（或内部全 Arc）且 `Clone`，内部共享 `CoreState` 的池/缓存，绝不每次调用新建 HTTP client 或 DB pool。错误用 `rexhub_core::ApiError`（`detail` 保留中文文本）。

## 1. `rexhub-search`（crate 依赖：`rexhub-core`, `rexhub-text`）

- `pub struct SearchService`（Clone），`pub fn new(state: CoreState) -> Self`
- `pub fn router(state: CoreState) -> axum::Router`（挂载本 crate 的 28 个 `/api` 端点，内部用 `SearchService::new(state)`；返回的 `axum::Router` 已 `.with_state(...)` 即 `Router<()>`）
- `SearchService` 方法（全部 `async fn (&self, args: &Value) -> ApiResult<Value>`）：
  1. `search_resources`：args 含 `keyword, p, ps, sort_type, filter_time, filter_size, match_mode, with_total_count, region`（`region` 可为 Null）。对应 Python `resource_service.search_resources`，返回与 Python 相同的 dict（含 `resources` 等）。
  2. `resource_by_hash`：args 含 `hash`。**找不到时返回 `Ok(Value::Null)`**（MCP `tools.rs` 已自行处理 Null 并报 `色花堂资源不存在: {hash}`）；HTTP `/api/resources/{hash}` 路由层自行把 Null 转 404（按 Python 原 status/detail）。
  3. `browse_resources`：args 含 `p, ps, keyword, link_kind, board, board_fid, board_parent, with_total_count`（前 5 个字符串字段值可为 Null，表示不过滤）。
  4. `bitmagnet_search`：args 含 `keyword, page, sort_type, filter_time, filter_size`；对应 `bitmagnet_client.search` 返回 dict。
  5. `bitmagnet_get`：args 含 `hash`；对应 `bitmagnet_client.get`。
  6. `cloudsaver_search`：args 含 `keyword`；对应 `cloudsaver_client.search`。
  7. `run_scope_search`：args 含 `scope, keyword, page, page_size, sort_type, filter_time, filter_size, source`；返回**裸聚合结果 dict**（`items`, `sourceErrors`, `hasMore` 等，与 Python `scope_routes.run_scope_search` 返回值一致，不是 HTTP envelope）。HTTP `GET /api/search/scope` 路由按 Python 原样返回（注意 `scope_routes.py` 路由函数是返回裸 dict 还是包 envelope，照 Python 源码写）。

## 2. `rexhub-media`（crate 依赖：`rexhub-core`, `rexhub-text`）

- `pub struct MediaService`（Clone），`pub fn new(state: CoreState) -> Self`
- `pub fn router(state: CoreState) -> axum::Router`（63 个 `/api` 端点，`Router<()>`）
- `pub mod mcp_tools`：MCP 只读工具 `run_media_search/run_media_detail/run_media_person_works/run_av_search/run_av_movie/run_av_actor_works/run_web_search` 与 `settings_router`（`/api/settings/web-search`）。
- `MediaService` 方法（全部 `async fn (&self, args: &Value) -> ApiResult<Value>`）：
  1. `fetch_browse`：args 含 `category, group, tag_id, tag_ids, actor_id, year, main_filter, month, duration, maker_id, director_id, list_id, publisher_id, series_id, series_type, sort_by, order_by, page, limit`（注意这些筛选键在 `tools.rs` 里传的是**字符串**，空串 `""` 表示 Python 对应默认值 `""`；`page`/`limit` 是整数）。返回与 `makers/service.py::fetch_browse` 相同的原始 dict（含 `items` 数组、`hasMore` 等）。
  2. `fetch_tags`：args 含 `category`（字符串 `"0"`..`"4"`）。返回 `{category, categoryLabel, categories:[...]}`。
  3. `fetch_maker_movies`：args 含 `name`（字符串）、`page`（整数）、`limit`（整数）。返回 `{items, hasMore, makerId}`。
  4. `fetch_rank`：args 含 `category`（字符串）、`period`（字符串）。返回 `{items, category, categoryLabel, period, periodLabel, supported}`。
  5. `fetch_latest`：args 含 `category`（字符串）、`page`（整数）、`limit`（整数）、`sort_by`（字符串）、`filter_by`（字符串）。返回 `{items, hasMore, ...}`。
  6. `fetch_entity`：args 含 `kind`（`maker|director|series`）、`id`（字符串）。返回实体原始 dict。
  7. `fetch_list_detail`：args 含 `id`（字符串）。返回片单原始 dict。
  8. `fetch_media_list`：args 含 `path`（字符串，如 `"discover/tmdb_movies"`）、`params`（JSON 对象 `{k: "v"}`，值为字符串）。返回 JSON **数组** Value，与 `app.core.moviepilot_http._fetch_list(path, params)` 返回值完全一致。

## 3. `rexhub-pan`（crate 依赖：`rexhub-core`, `rexhub-text`, `rexhub-drive115`）

- `pub struct PanService`（Clone），`pub fn new(state: CoreState) -> Self`
- `pub fn router(&self) -> axum::Router`（35 个 `/api` 端点，`Router<()>`）
- 解压 worker 生命周期：`pub async fn start_background_workers(&self)` 显式启动（不要在 `new()` 或 `router()` 里自动启动，避免测试多实例重复消费解压队列）；单实例互斥锁保护。生产 server 启动时调用一次。
- MCP 只读边界：MCP 适配器不暴露任何 115 写入接口（原 AI 助手的 `p115_save` 已随 `rexhub-ai` 一并移除）。

## 5. `rexhub-server` MCP 适配器约定（22 个 backend op）

`McpServiceBackend::invoke(&self, op, args)` 直接 `match op` 一行映射（因为 `rexhub-mcp/src/tools.rs` 传给 `invoke` 的 `args` 字段名已与下表 1:1 对齐，无需再转换）：
- `run_scope_search` -> `search.run_scope_search(&args)`
- `search_resources` -> `search.search_resources(&args)`
- `resource_by_hash` -> `search.resource_by_hash(&args)`（内部找不到返回 `Ok(Value::Null)`，tools.rs 会自动报不存在）
- `browse_resources` -> `search.browse_resources(&args)`
- `bitmagnet_search` -> `search.bitmagnet_search(&args)`
- `bitmagnet_get` -> `search.bitmagnet_get(&args)`
- `cloudsaver_search` -> `search.cloudsaver_search(&args)`
- `fetch_browse` -> `media.fetch_browse(&args)`
- `fetch_tags` -> `media.fetch_tags(&args)`
- `fetch_maker_movies` -> `media.fetch_maker_movies(&args)`
- `fetch_rank` -> `media.fetch_rank(&args)`
- `fetch_latest` -> `media.fetch_latest(&args)`
- `fetch_entity` -> `media.fetch_entity(&args)`
- `fetch_list_detail` -> `media.fetch_list_detail(&args)`
- `fetch_media_list` -> `media.fetch_media_list(&args)`
- `run_media_search` / `run_media_detail` / `run_media_person_works` / `run_av_search` / `run_av_movie` / `run_av_actor_works` / `run_web_search` -> `rexhub_media::mcp_tools::run_xxx(&media, &args)`
- 所有 `Err(ApiError)` 转 `Err(String)`：优先 `e.detail_str().map(str::to_string)`，否则 `serde_json::to_string(&e.detail).unwrap_or_else(|_| "internal error".into())`。
- 必须跑通 `contract/mcp_tool_output_vectors.json` 的 32 组向量与 `tools/mcp_e2e.py`。

---

## 补充 A：MCP 检索工具依赖的跨 crate 补充方法（统一签名 `(&self, args: &Value) -> ApiResult<Value>`）

以下方法由对应 Service 公开实现，供 `rexhub-media::mcp_tools` 的 MCP 只读检索工具内部调用（返回值仍按 Python `app/mcp_api/search_tools.py` 原样）：

### `rexhub-media` 的 `MediaService` 额外方法
1. `mp_media_search`：args `{source: &str, query: &str, page: i64}`；返回 Python `core/moviepilot_routes.py` 的 `moviepilot_media_search(source, query, page)` 返回值中的 **`data` 对象**（含 `items` 数组的那个 dict；若 HTTP handler 复用它再包 Envelope）。同时 HTTP 路由 `/api/moviepilot/media-search` 的 handler 用同一底层逻辑并返回 Python HTTP 原样响应（HTTP 返回 `{Envelope(data={"items":...}),...}` 时两边各自对齐）。
2. `mp_detail`：args `{source: &str, ident: &str, media_type: &str}`（`ident` 为纯数字 ID，`source` 如 `tmdb`/`douban`/`bangumi`/`anilist`，`media_type` 如 `movie`/`tv`）；返回 Python `moviepilot_detail(source, ident, media_type)` 返回值中的 **`data` 对象**（影人统一 TMDB 等规则与路由共享底层函数）。
3. `mp_person_credits`：args `{source: &str, ident: &str, page: i64}`；返回 Python `moviepilot_person_credits(source, ident, page)` 返回值中的 **`data` 对象**（含 `results`/`cast` 等 Python 实际返回的键）。
4. `fetch_movie_search`：args `{q: &str, page: i64, limit: i64, cnsub: bool, filter_by: &str, movie_type: &str, sort_by: &str}`；返回 Python `makers/service.py::fetch_movie_search(q, page, limit, cnsub, filter_by, movie_type, sort_by)` 的原始 dict。
5. `fetch_search`：args `{q: &str, search_type: &str}`；返回 Python `makers/service.py::fetch_search(q, search_type)` 的原始 dict。
6. `fetch_movie_detail`：args `{movie_id: &str}`；返回 Python `makers/service.py::fetch_movie_detail(movie_id)` 的原始 dict。

### `rexhub-pan` 的 `PanService` 额外方法
- 已无 AI 助手调用方；115 写操作仅通过 `/api/pan/*` HTTP 接口（管理员鉴权）提供，MCP 不暴露任何写入能力。

### MCP 7 个检索工具的底层来源映射（对应 Python `app/mcp_api/search_tools.py`）
- `media_search` -> `media.mp_media_search`
- `media_detail` -> `media.mp_detail`
- `media_person_works` -> `media.mp_person_credits`
- `av_search` -> `media.fetch_movie_search` 和/或 `media.fetch_search`
- `av_movie` -> `media.fetch_movie_detail`
- `av_actor_works` -> `media.fetch_browse`
- `web_search` -> `rexhub-media::mcp_tools` 内部实现（`resolve_web_search_config` + 配置的 SearXNG/Serper/Brave HTTP 上游）
