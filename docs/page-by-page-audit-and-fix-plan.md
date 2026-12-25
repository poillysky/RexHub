# RexHub 五 Tab 页面逐页深度审核与修复计划

> 审核对象：PWA（`server/web`）底部 5 个主 Tab：**搜索**（`/`）、**影视**（`/media` / `#media`）、**片商**（`/makers` / `#makers`）、**短剧**（`/drama` / `#drama`）、**更多**（`/settings` / `#settings`），以及它们各自调用的 Rust 后端接口与 Python 参考实现（`server/api/app`）。
> 流程约定（按用户要求）：**先完成全部 5 页审核并记录于本文档 → 再严格按本文档页序与条序依次修复 → 每页修完即做测试与回归并回填状态**。
> 硬约束：仅本地修改与验证；不 `git commit`、不 `git push`、不发版、不构建发布镜像、不部署/重启 NAS 容器；绝不在真实 115 网盘执行自动写测试；不杀 Next 3020 进程（3020 为 Next dev HMR 模式，前端修改自动热更新；Rust 8020 在二进制变更后仅重启自有 Rust 进程）。

---

## 0. 审核方法与判定准则

1. **方法**：
   - 5 个并行只读审计组逐文件通读对应 Tab 的前端组件、hooks、API 封装与共享库，并交叉阅读对应 Rust handler/service 与 Python FastAPI 路由/服务源码。
   - 使用隔离对照工具（临时目录 DB 副本 + 内置 `test-admin-token`/`test-user-token` + 本地 `MockUpstream` 富非空响应 + 真实 PG **只读事务且 8s statement_timeout** + 网络沙箱禁连真实 115）实测 Python 与 Rust 行为，并直接执行前端 TS 函数/组件逻辑做单测级验证。
   - 浏览器子代理对运行中的 `http://127.0.0.1:3020`（反代 Rust 8020）做了 5 个主 Tab 只读冒烟：**5 个主 Tab 首屏均 200、无 4xx/5xx 网络失败、无 console error**；截图确认首屏卡片/榜单/短剧源/设置入口均正常渲染（说明浅层烟测通过，问题集中在深层交互、特定参数组合、边界与后端分支）。片商页榜单标题存在「日榜·有码」等违反 UI 规则的「·」分隔文案。
2. **判定准则**（防止为「对齐」而把代码改差）：
   - **A 类：Rust 不如 Python / 漏传漏实现** → 必须修 Rust 对齐 Python（同时不破坏已过测试的契约）。
   - **B 类：前后端契约错位 / 前端逻辑 bug** → 修前端或 Rust 接口，使页面真实操作闭环正确。
   - **C 类：Python 与 Rust 共有缺陷，且违反项目 `memory` 硬规则或明确业务逻辑错误** → **同步修改 Rust 与 Python 参考源码**（Python 仅作参考与差分基线，不在生产运行），保证后续差分基线不因此回归。
   - **D 类：Rust 已优于 Python**（如 Python 遇裸数组 500 而 Rust 正常） → **不改 Rust 现有正确行为**，仅登记说明，必要时仅补 Python 参考源码的容错以保持基线。
   - **E 类：核实后排除/不改项**（非缺陷、假契约或需外部协议确认才动） → 集中列于附录 A，不进入修复队列。
3. **优先级**：P0 功能不可用/数据串台/安全 → P1 关键业务逻辑错误或关键分支缺失 → P2 契约细节、分页/缓存/筛选/边界缺陷 → P3 UI 规范与轻微体验问题。
4. **页内执行顺序**：严格按每节条目编号顺序修复；跨页共享文件（如 `scope.rs`/`resource_sql.rs`/`resource_service.rs`）在第 1 页统一改完后，第 3 页合并项只做复核不重复改。Python 参考侧同步修改时用 `server/api/.venv/bin/python` 运行 Python 既有测试与对拍脚本校验。
5. **UI 规则依据**（`.trae/rules/ui-quality.md`）：禁「·」分隔文案、不加多余解释性文案、Radix 色板（禁写死 hex/蓝色变体）、0.5px 边框、字号 ≤4 种且最小 12px、动画克制（必须加时 ease-out 250ms）、克制圆角与阴影。各页 UI 合规统一在该页最后一条集中处理并浏览器截图复核。

---

## 第 1 页：搜索 Tab（`/`）

前端主目录：`server/web/src/features/home/**`、`src/features/magnet/**`、`src/app/detail/[hash]/page.tsx`、`src/lib/api/{client,resource,scopeSearch,magnet,p115}.ts`、`src/lib/{resourceView,detailResource,p115Source,p115SaveClient,p115Paste}.ts`、`src/shell/**`。
对应后端：`rexhub-search`、`rexhub-pan`（转存目录解析）。
Python 参考：`app/search/**`、`app/p115/**`、`app/rexhub/routers/pan.py`、`pan_targets.py`。

### T0-01（P1 / C 类：双方共有，违反 memory 第 14 条；合并 T2-04）色花堂 `create_time`（收录时间）冒充发布时间展示、排序与时间筛选
- **证据**：
  - `rexhub-search/src/scope.rs:654` 与 `app/search/scope_routes.py:409` 用 `row.created_at` 生成范围卡片 `publishedAt`/`published`。
  - `app/search/resource_service/filters.py:10-14,36-40` 与 `rexhub-search/src/resource_sql.rs` 中 `TIME_FILTERS`（`gt-1day` 等）与 `SORT_SQL['date']`/`date` 排序均用 `r.created_at`；而 `ED2K_RESOURCES` 中 `created_at` 映射 `a.create_time`（入库时间），`published_at` 才是 `publish_date`。
  - 真实 PG 只读实测：hash `BA0793D1…` 的 `created_at` 日期为 `2026-12-23`，`published_at` 为 `2026-09-21`，卡片显示发布 12-23、点进详情发布日期却是 09-21。
- **修复方案**：
  - 范围 `fetch_sehuatang`（Rust `scope.rs` 与 Python `scope_routes.py`）：`publishedAt` 优先取 `row.published_at`，仅当其缺失/空时回退 `created_at` 日期部分。
  - **SQL 分支精确约束（主控已核查 `resource_service.rs:789-840,923-969`）**：`ED2K_RESOURCES` 中 `published_at = a.publish_date`（PG `date`）、`created_at = a.create_time`（timestamp）；而 `use_bitmagnet` 快路径（`:793-840`）使用 `time_filter_sql`（作为 `extra_filters` 拼入 BM SQL）和 `bm_arm_order`，其表别名 `r` 无 `published_at` 列（BM 的 `created_at` 本身是种子发布时间）。
  - 因此**不要直接改共用 `time_filter_sql`/`bm_arm_order`**：新增色花专用 `ed2k_time_filter_sql`（表达式用 `COALESCE(r.published_at, r.created_at::date)`）只传给非 BM 色花查询的时间过滤（`resource_service.rs:923` 处的 `time_s` 位置，并核对 `extra_filters` 在非 BM 分支未被重复拼接）；`sort_sql("date")` 仅被非 BM 分支（`:969`）调用，改为 `COALESCE(r.published_at, r.created_at::date) DESC, r.created_at DESC`（同发布时间再按收录时间兜底保证稳定）。Python `filters.py`/`resource_service` 按同样分支边界同步修改。
  - 详情的「收录时间」`created_at` 保持原义不变。若 `date` 相关排序 SQL 被 `browse` 共用导致性能回退，仅对搜索/范围日期排序与筛选改发布时间表达式，并实测 `/api/browse` 仍走原快索引路径。
- **验收**：构造 `publish_date` 早于 `create_time` 的真实 PG 样本，验证「1 天内」不再命中老帖、`sortType=date` 按 `publish_date` 倒序且同日期按收录倒序、范围卡片 `publishedAt` 与详情 `published_at` 一致；Rust 搜索测试与契约差分通过。

### T0-02（P1 / B 类）范围色花堂多资源卡片只带 1~2 条链接，「复制链接/转存 115」漏掉其余资源
- **证据**：`rexhub-search/src/scope.rs:586-667` 与 `app/search/scope_routes.py:387-421` 的 `_sehuatang_items` 只挑单个 magnet 或单个 ed2k，`links` 恒空；实测真实 PG 上 `resourceCount=5` 的 scope 条目按前端 `scopeUrls` 算出的可转存 URL 数为 1，而 `/api/resources/{hash}` 详情有完整 5 个资源链接。
- **修复方案**：
  - 后端 scope 色花条目的 `links`（或新增 `urls` 字段并保持 `links` 兼容）输出该条目可公开下载的全部链接（含 `ed2k_links` 与 115 分享链接，label 用资源文件名/序号），`ed2k`/`magnet` 主字段保留；Python 与 Rust 同步。
  - 若 `search_resources` 单行窗口内 `ed2k_links` 本身受分页窗口截断不全，在 scope 内对命中 tid 按帖子维度批量补齐（参考 browse 的 `post_ed2k_links` 思路），确保与详情链接集合一致。
  - 前端 `lib/api/scopeSearch.ts` 的 `ScopeSearchItem` 类型与 `ScopeResultList.tsx`/`detailResource.ts` 的 `scopeUrls`/`scopeResourceItem` 优先使用完整链接数组。
- **验收**：真实 PG 选一个 `resourceCount=5` 的多资源帖，`scopeUrls` 返回链接数与详情页全部下载链接一致（多链接不重复、按 `row_index` 顺序）；115 转存提交条数一致。

### T0-03（P1 / B+C 类）CloudSaver 游标补拉后重排导致跨页重复与永久漏项（含 T0-12 item.id 序号口径）
- **证据**：`scope.rs:407-539` 与 `scope_routes.py:277-351` 每次按 `fetch_want`（随页码增大）向游标池补拉更多页后对整池按 `pubDate` 重排再切 `offset..offset+limit`，`item.id` 又用排序前插入序号 `#{items.len()}`。可控游标实测：初始批 45 条旧日期 + 游标批 30 条新日期，第 1+2 页唯一标题仅 30 个（预期 40），20 条新数据永久缺席。`T0-12` 的过滤前后编号差异根因也在于依赖插入序号。
- **修复方案**（Rust 与 Python 参考同步，利用已核实的 append-only 池性质做最小且稳定的修改）：
  - 主控已核实 `cloudsaver_client::search`（`cloudsaver_client.rs:587-619,668-685`）底层游标池 `st.items` 只通过 `absorb` **尾部 `push` 且按 `id` 去重**，从不重排或覆盖已有元素，返回池的前缀切片；因此分页错位 100% 来自 `fetch_cloudsaver`（`scope.rs:534-538`）对每次取回的更大前缀再次按 `_published` 全局重排再 `truncate(want)`。
  1. **去掉 `fetch_cloudsaver` 中跨批次的全局 `sort_by(pubDate)`**，保留上游 append-only 返回顺序并 `truncate(want)`（过滤 `passes_filters` 逻辑保持不变；因池前缀性质，`filter(pool[..w1])` 必为 `filter(pool[..w2])` 的前缀，多页按 `page` 切 offset 也不会重排/漏项）。Python `scope_routes.py` 的 `fetch_cloudsaver` 同步去掉全局重排。
  2. **`item.id` 去掉插入序号后缀**：`item_id` 直接用 `base_id`（上游 `row.id`，缺失时用 `title + 首条链接 url` 的稳定哈希兜底防同标题碰撞），去掉 `format!("{base_id}#{}", items.len())` 中的 `#序号`（`row.id` 在池内已唯一）。`T0-12` 的过滤前后序号差异随之彻底消除。
- **验收**：重跑上述 45 旧 + 30 新游标 mock，page=1（20 条）与 page=2（20 条）交集为 0、并集恰为预期的 40 条（无永久漏项），page 重复请求结果幂等；`rich_diff_search.py` 复跑通过（或同步更新参考后一致）。

### T0-04（P1 / B 类）范围搜索无滚动条件自动连续拉取至 page=101 触发 422，「继续加载」死循环
- **证据**：`useHomeScreen.ts:676-684` 的 effect 在每批完成后固定 120ms 自动 `fetchNextPage`（浏览模式 `:699-724` 用的是 IntersectionObserver）；后端 `scope` `page` 上限 100（`le=100`），第 101 页 422，`useInfiniteQuery` 停在错误页码重复重试。
- **修复方案**：
  - 删除无滚动条件的自动续拉 effect；复用浏览模式的 IntersectionObserver sentinel，仅在 sentinel 可见、`hasNextPage` 且非 `isFetching`/非 `isError` 时触发 `fetchNextPage`。
  - `scopeLoadMore` 与 effect 双重限制 `pageParam < 100`；底部手动「继续加载」在错误态改走「重置页码重新加载」或提供「重新搜索」，不无限重试 page=101。
- **验收**：构造 `hasNextPage` 恒真的 mock，在 jsdom/代码审查与浏览器下确认未滚动到底不自动发第 2 页请求；滚到底页码到 100 后停止，绝不请求 page=101。

### T0-06（P1 / B 类；合并 T0-19）115 转存来源在深链/前进后退时读 sessionStorage 残留串台，且片商六区 `kindHint` 未显式随入口传递
- **证据**：`useHomeScreen.ts:312` 与 `:383`（URL 首次恢复与 `onPop`）调无参 `resolveP115SaveSource()` 回退读 sessionStorage `nextweb:p115-save-source`；`syncSearchUrl` 不写来源参数，导致地址栏完全相同的 URL 因历史 session 残留落点不同（违反 memory「不得依赖 session 残留值，显式传入来源标识」）。`mediaUi.ts:229-263` `openHomeSearch` 通过 sessionStorage + 自定义事件传递 `p115Source`，未带片商六区 `kindHint`，且 URL 不可复现。
- **修复方案**：
  1. `urlSync.ts` 与 `useHomeScreen.ts`：URL query 显式增加 `saveSrc`（仅允许 `search|movie|tv|maker`，缺省/非法一律为 `'search'`）与 `mk`（可选的片商六区 kindHint，白名单校验 `japan_censored`/`japan_amateur`/`japan_uncensored`/`fc2`/`western`/`china` 或代码实际六区键）。`syncSearchUrl` 持久化非默认 `saveSrc` 与有效 `mk`；手动提交搜索时固定 `saveSrc='search'`、清空 `mk`；hydration 与 `onPop` **只从 URL 解析**，彻底移除恢复路径上的无参 `resolveP115SaveSource()`。
  2. `mediaUi.ts` `openHomeSearch` 增加显式 `kindHint?: string` 选项；从影视/片商跳搜索除写内存事件外，也把 `saveSrc`/`mk` 写入首页结果 URL（`urlNav` push/replace 或传给首页 query），保证跨 Tab 跳转后立即在 URL 可见、刷新/前进后退不漂移。
  3. `ScopeResultList`/`ScopeDetailBody` 的 `P115SaveButton` 接收并传递 `kindHint={h.resultKindHint}`；离开搜索上下文或手动改搜时清空 `mk`。
- **验收**：模拟先访问影视跳转（`saveSrc=movie`）再直接打开 `/?keyword=foo`（无 `saveSrc`）→ 落点为 `search`；打开 `/?keyword=foo&saveSrc=movie` 刷新/后退/前进后落点仍为 `movie`；浏览器前进后退不会读到上一次 session 值。

### T0-07（P1 / B 类）AVDB 非磁力 HTTP 下载链接显示「转存 115」却被前端过滤导致必失败
- **证据**：`p115SaveClient.ts:201-210,232-239` 的 `offlineUrls` 只保留 `magnet`/`ed2k`，而 Rust `util.rs:203-215` `is_offline_url` 与 Python `pan.py:168` `_is_offline_url` 明确支持非 115 分享的 `http(s)://` 和 `ftp://` 链接。Node 实测 AVDB `.torrent` HTTP 链接点转存直接返回「仅支持磁力 / ED2K / 115 分享链接」且 0 网络请求。
- **修复方案**：`p115SaveClient.ts` 的 `offlineUrls` 过滤规则与后端 `is_offline_url` 完全对齐：`magnet:`、`ed2k://`、以及非 115 分享域名（排除 `115.com/s/`、`115cdn.com/s/`）且非 `unavailable://` 的 `http://`/`https://`/`ftp://` 链接；错误提示文案同步更新为准确描述支持范围。
- **验收**：`https://example.com/x.torrent` 与磁力混合时全部进入离线提交；115 分享链接仍走分享转存不重复进离线；`unavailable://` 被忽略。

### T0-08（P1 / A+B 类）范围色花源固定每次拉 80 条触发真实 PG 8s 超时并丢弃已取结果，裸英文 PG 报错直接显示
- **证据**：`scope.rs:556-580` 与 `scope_routes.py:369-386` 循环步长写死 `step=80`，首页 `want=21` 也取 80 行执行重型 LATERAL 元数据子查询；实测「老行家/小渣男私藏/尼特哥精选/SSIS」多次 8s `canceling statement due to statement timeout` 且 `?` 冒泡抹掉整个色花源已取结果，`sourceErrors` 英文原文在前端直接展示。
- **修复方案**：
  - `fetch_sehuatang`（Rust `scope.rs` + Python `scope_routes.py`）：步长改为小批量（如 `step = min(20, max(10, want - items.len()))` 或固定 20 分页拉取，避免窗口重叠导致翻页重复），贴近 `want` 按需拉取。
  - 循环内单页查询失败容错：若已收集 `items` 非空则保留并停止继续翻页；仅当首条即失败时将该源记入 `sourceErrors`。
  - 错误文案：后端把 PG statement timeout / canceling statement 映射为中文「色花堂搜索超时」类提示（不回显 SQL/驱动原文），前端 `部分来源失败` 展示中文。
- **验收**：真实只读 PG 重测上述超时关键词，`page_size=20` 第 1 页显著减少超时，超时情况下有中文提示且不再把已取数据清空；契约差分无新增未分类差异。

### T0-11（P2 / B 类）CloudSaver 纯磁力条目 `link_kind` 被硬编码为 `'115share'`，误显「网盘」且提示「115 分享已接收」
- **证据**：`ScopeResultList.tsx:131` 等处把 CloudSaver 条目 `link_kind` 写死为 `'115share'`，即使主链接是 `magnet:`。纯磁力条目卡片角标错、转存完成文案错。
- **修复方案**：`link_kind` 按主可转存 URL 的真实类型推导（用 `linkKindOf(primary)` 或后端 `item.magnet`/`item.links` 判定）：magnet/ed2k/http 离线链接给 `'magnet'`/`'ed2k'`（离线），只有确实是 115 分享链接时才给 `'115share'`；`ScopeDetailBody` 的「类型：网盘」标签同步按实际类型显示。同步核对后端 scope `link_kind` 输出是否也有同类硬编码（若 Python/Rust 同硬编码则一并修正保持 parity）。
- **验收**：纯磁力 CloudSaver 卡片显示磁力/离线类型而非网盘，转存成功文案为离线下载提示。

### T0-13（P2 / C 类）CloudSaver 数字 epoch `pubDate` 被转十进制字符串，`publishedAt` 变 null 并被时间筛选丢弃
- **证据**：`cloudsaver_client` flatten（Python `cloudsaver_client.py:315` / Rust `cloudsaver_client.rs:578`）把数字 `pubDate` 转成字符串，`scope` 的 `parse_datetime` 字符串分支不解析纯数字 epoch；毫秒级 epoch 也未除以 1000。
- **修复方案**：`parse_datetime` 字符串分支支持纯数字 epoch 识别（与数值分支共用一套换算），换算时支持秒与毫秒（绝对值 `>= 1e11` 视为毫秒除以 1000，再做合理年份范围保护）；Python 与 Rust 同步。
- **验收**：`pubDate` 为秒级整数、毫秒整数、数字字符串三种输入的 `publishedAt` 均正确生成且日期筛选不误删。

### T0-14（P2 / B 类）粘贴转存面板展示 `targets.paste` 目录，实际提交却按 `source='search'` 存入搜索目录
- **证据**：`P115PastePanel.tsx:30-48` `source='paste'` 读 `folderFor(data,'paste')` 展示目录，`:67` `runP115Save` 却写死 `source: 'search'`；当用户给「转存」配了独立目录时界面显示与实际落点不一致（memory 硬规则要求手动/粘贴统一走搜索目录）。【R4-01 更正：该结论误读 memory，原句为「转存入口、板块入口分别使用独立配置目录」；正确方向是把提交改为 `source='paste'`，已回退】
- **修复方案**：面板 `source` 统一改为 `'search'`，`folderFor(data, 'search')` 展示搜索目录（含回退 `folderCid`），`runP115Save` 保持 `source: 'search'`，清理过时的「独立转存/paste 目录」注释与变量名。
- **验收**：`targets.paste` 与 `targets.search` 不同 CID 时，面板展示名称/CID 与实际提交落点 CID 均为 `targets.search`。

### T0-15（P2 / B 类）`P115SaveButton` 部分链接失败仍只弹纯成功提示
- **证据**：`p115SaveClient.ts:298-324` 部分成功返回 `ok:true` 且带 `failed` 数组与含失败信息的 `message`，但 `P115SaveButton.tsx:75-94` 只读 `destName`/`kind` 拼纯成功文案，吞掉 `failed`。
- **修复方案**：`result.ok` 分支先判断 `result.failed?.length > 0`（或 `result.message` 含失败信息时优先透出 `result.message`），toast 展示「部分成功/失败 N 条 + 首个失败原因（截断保护）」，只有零失败时才显示原简洁成功文案。`P115PastePanel` 保持使用 `result.message`。
- **验收**：mock 混合链接部分失败时 toast 明确包含失败条数。

### T0-16（P2 / B 类）首页转存浮层与板块历史栈不一致（后退不关浮层、`goLanding` 残留多层 `#boards`）
- **证据**：`useHomeScreen.ts` `pasteOpen` 不进 history，`popstate` 不关闭；多层 `#boards` 下 `goLanding` 用 `replaceState` 只抹一层 hash 留中间历史项。
- **修复方案**：复用现有 `src/shell/nav/urlNav.ts` 与 `usePageHistory`/`navPush` 机制：打开转存浮层时推入可识别的 URL 参数或 `history.state` 标记，`popstate` 监听中同步关闭浮层（后退即关闭浮层且不触发其他页跳转）；`goLanding` 使用维护好的基础入口 history 标记一次性回退到板块打开前的历史项（不能简单 `history.go(-n)` 跨出本站或无标记时回错页面，优先用 `history.state` 深度标记回退 `delta` 层并兜底 `replaceState`）。改动保持在 `urlSync.ts`/`useHomeScreen.ts` 小范围，不破坏现有深链测试。
- **验收**：打开浮层按浏览器后退只关浮层；连进两层板块详情后点回首页落地一次回到干净状态，再按后退不弹回中间 `#boards`。

### T0-17（P3 / UI）搜索首屏骨架与真实卡片布局顺序不一致
- **证据**：`SearchResultsLoading.tsx` 使用「左封面大图+右文本」骨架，而真实卡片是无封面「标题+链接行+底栏按钮」（违反 memory 骨架与真实布局顺序一致规则）。
- **修复方案**：骨架复用 `.bm-card` 结构类：标题条 → 2~3 行带左侧短序号条的链接行骨架 → 底部胶囊按钮骨架，移除封面块；静态占位色或克制的 ease-out 过渡。

### T0-18（P3 / UI）搜索页违反 UI 规则（「·」分隔、<12px 字号、硬编码蓝色变体、非规范动画/色板）
- **证据**：`formatCardMeta` 与卡片 meta 拼接「 · 」；`11-home-search.css` 中卡片角标、meta、`links-more` 存在 10/10.5/11px 字号与 `#1a86ff`/`#0066d6` 等蓝色 hex 及非 250ms 动画。
- **修复方案**：文案去掉「·」分隔（改用顿号、空格或独立字段标签，注意 UI 规则禁解释文案）；相关字号统一提升至 12px（并保证单页字号档位 ≤4）；蓝色强调改用项目 Radix 语义 token（`var(--accent-...)` 或项目现有 Radix 变量）；动画收敛为 250ms ease-out 或静态。
- **验收**：浏览器打开搜索页执行一次搜索并截图复核排版不溢出不换行错乱；grep 无残留 `·` 拼接与 <12px 字号（除明确图标尺寸）。

---

## 第 2 页：影视 Tab（`/media` / `#media`）

前端主目录：`src/features/media/**`、`src/lib/api/media.ts`、`src/components/SoftImg.tsx`。
对应后端：`rexhub-media`（`moviepilot.rs`、`moreplay.rs`、`proxy.rs` 等）、`rexhub-pan`（直链/转存）。
Python 参考：`app/core/moviepilot_routes.py`、`moviepilot_normalize.py`、`moreplay_routes.py`、`stream_proxy.py`、`app/rexhub/routers/media.py` 及对应 service。

### T1-01（P1 / C 类，违反 memory 影人走 TMDB 规则）影人姓名解析缓存与对外影人详情缓存共用键，先拉作品会污染详情
- **证据**：`moviepilot.rs:993-1033,1124-1144,1209-1216` 与 Python `moviepilot_routes.py:379-480`：`person_name_from_mp` 把原源（豆瓣）原始 person 写入 `person:{src}:{pid}`，`mp_person` 命中该键直接返回，跳过 TMDB 匹配。实测先请求 `/person/credits`（内部已匹配到 TMDB id=42）再请求 `/person`，300s 内 `/person` 返回豆瓣原名原源而非 TMDB 详情（前端 `useMpPerson`/`useMpPersonWorks` 并发请求存在真实窗口）。
- **修复方案**：拆分缓存键：原源原始 person 缓存改为 `mp-person-raw:{src}:{pid}`，对外解析后详情缓存用 `person-detail-resolved:{src}:{pid}`（或者 `mp_person` 只信任显式 `resolved=true` 标记的结果缓存）；Python 参考同步拆分。补同一 `MediaService` 实例下 credits→person 顺序与并发请求的回归测试（避免现有测试用两个不同实例掩盖共享缓存问题）。
- **验收**：先 credits 后 person、先 person 后 credits、并发双请求三种顺序均返回 TMDB 影人详情；TMDB 匹配失败时仍回退原源。

### T1-02（P1 / C 类，违反 memory 仅精确姓名/别名规则）TMDB 影人姓名匹配放行子串 `partial` 命中，高人气误配不回退
- **证据**：`moviepilot.rs:945-987` 与 Python `moviepilot_routes.py:339-371` 有 `partial = n.contains(target) || target.contains(n)` 候选且 `score = popularity + (exact?1000:0)`。实测豆瓣「山田 太郎」被匹配到人气 5000 的「山田 太郎 子」而非人气 1 的精确同名「山田 太郎」；只有「仅部分名 子」时也会误配而不回退原源。
- **修复方案**：删除 `partial` 分支，只在姓名/别名归一化后精确相等的候选中按 `popularity` 最高选择；无精确候选时视为匹配失败走原源回退；Python 参考同步。补充「高人气部分同名 vs 低人气精确同名」与「仅部分同名回退」两组测试。
- **验收**：上述两组用例分别选中精确同名 id 与回退原源 id。

### T1-03（P2 / C 类，违反 memory 服务端拉全页规则）影人作品分页失败被静默截断并标 `hasMore=false`；`source=tmdb` 后端不一次拉全页
- **证据**：`moviepilot.rs:1039-1077,1209-1240`：任意分页 `mp_get` 失败直接 `break`，调用方把半截 items 当完整结果并标 `hasMore=false`；`src=="tmdb"` 分支只取单页返回让前端补页（memory 第 38 条要求匹配成功后服务端循环拉取全部分页、一次性返回完整列表，无需前端分页加载），且循环硬上限 20 页。
- **修复方案**（Rust + Python 参考同步，前端适配）：
  - `src=="tmdb"` 与匹配后 TMDB 作品统一走服务端全量聚合：读取上游 `total_pages`（有则按 `total_pages` 拉，否则按页拉至空页或页数硬上限），并发限流（如每次 4 页小批并发）拉取后去重（用 `source:mediaType:id` 键）一次性返回。
  - 分页失败处理：失败页做有限重试（1~2 次），仍失败则返回明确错误（502/上游错误），**禁止把半截列表伪装成 `hasMore=false`**。
  - 前端 `useMediaQueries.ts` 的 `useMpPersonWorks` 适配一次性完整结果（若返回 `hasMore=false` 且全量在 `items` 中，前端直接消费、不重复补页；对旧分页形状保持兼容）。
- **验收**：mock 第 2 页 HTTP 500 时接口返回错误而非半截列表；mock `total_pages=3` 时第 1 页接口直接返回全部页去重合并结果且 `hasMore=false`；前端影人页完整展示作品。

### T1-04（P2 / C 类）影视列表/推荐/多词搜索/影人作品按 `source:id` 去重漏 `mediaType`，同数字 ID 电影吞掉剧集
- **证据**：`moviepilot.rs:364-379,811-824,1062-1071,1226-1237,1277-1287` 与 Python `moviepilot_routes.py`/`moviepilot_normalize.py` 去重键为 `source:id`。实测电影 tmdb:550 与剧集 tmdb:550 混合时剧集被去重丢弃。
- **修复方案**：所有条目去重键统一改为 `${source}:${mediaType}:${id}`（`mediaType` 归一化后的 `'movie'`/`'tv'`），Rust 上述各处与 Python 参考同步，前端合并去重处同步检查（与 T1-08 统一 helper）。
- **验收**：同数字 ID 的电影和剧集在趋势列表、多词合并搜索、相关推荐、影人作品中均同时保留，完全重复项仍去重。

### T1-05（P2 / C 类）MorePlay「第N集」无 SxxExx 标签时 `episode_token` 忽略 `season`，选第 2 季返回第 1 季链接
- **证据**：`moreplay.rs:142-243` 与 Python `moreplay_routes.py:265-290`：不含显式 `SxxExx` 的分组只用 `第\d+集` 匹配 episode 或按索引取集，多个季分组都会命中，随后按线路名去重保留第一组（第 1 季）链接。实测 `season=2&episode=1` 返回第 1 季第 1 集 token 链接。
- **修复方案**（Rust + Python 参考同步）：
  - 分组标题解析 `第N季`/`Sxx` 季号；当请求 `season >= 1` 且分组的标题能识别出明确季号且不等于目标 `season` 时跳过该组。
  - 对完全没有季标识的 `第N集` 组：仅当所有候选组中**不存在能明确匹配目标季的组**且只有一个无季标识组（或可归属单季）时才回退匹配 `episode`；存在多个不同内容的无季组且指定 `season>1` 无法确认归属时，优先返回明确标注/不确定结果，绝不拿第 1 季冒充第 2 季。注意不要把原 Python 单季老剧常用路径改坏——单组场景保持兼容。
- **验收**：mock 两组不同内容的「第1集…第2集…」（或带季标题的多季线路），请求 `season=2&episode=1` 不再返回第 1 季的 token；单季 `season=1` 常规请求保持原行为。

### T1-06（P2 / B+C 类）多片名搜索契约不完整（前端写死 `terms=[q]`、顿号/英文逗号不拆、单词失败整请求 502）
- **证据**：`lib/api/media.ts:140-160` 返回 `terms: [opts.q]` 硬编码导致 `MediaSearchBody.tsx` `multi` 恒 false；后端 `mp_media_search_data`（`moviepilot.rs:1262-1292`）只拆 `'，'`，不拆 UI 文案承诺的 `、` 与 `,`，且不返回 `terms`；单词 `mp_get` 失败 `?` 直接冒泡整请求 502。Python `moviepilot_routes.py:595-625` 尚未做中文逗号拆分（Rust 已优于 Python，不回退此能力）。
- **修复方案**：
  - Rust 保持并扩展分隔符拆分（`，`、`、`、`,`，去空白与空段）并返回 `terms: Vec<String>`；循环内单个词搜索失败容错收集（全部词失败才返回错误，部分失败返回成功词的合并结果），去重键按 T1-04 的 `source:mediaType:id`。
  - Python 参考 `moviepilot_routes.py` 同步补齐逗号拆分（`，`、`、`、`,`）、`terms` 字段与单词容错，保持参考基线对齐（不回退 Rust 已有多词能力）。
  - 前端 `fetchMpMediaSearch` 读取后端 `data.terms`（缺省时按同一分隔符集合本地拆分兜底），多词合并时隐藏普通分页或按后端 `hasMore` 处理。
- **验收**：输入 `中文A，日本語B` / `中文A、日本語B` / `中文A,日本語B` 均拆为 2 词分别请求上游并合并，`terms` 返回 2 项、前端 `multi=true`；其中一词失败时另一词结果正常返回。

### T1-07（P2 / B 类）PT 搜索 `useMpSearch` queryKey 漏 `source`/`mediaType`，IMDb 模式跨类型/源串缓存
- **证据**：`useMediaQueries.ts:43-44,165-186` IMDb 模式 key 只有 `['media','pt-search','imdbid',id,page]`，但请求参数含 `source` 与 `mediaType`（后端 `moviepilot.rs:1408-1425` 按 `mtype`/`media_source` 请求），2 分钟 staleTime 内会串数据。
- **修复方案**：`mediaKeys.ptSearch` 包含 `area`、`source`、`mediaType`、以及 `keyword`（title 模式）或 `id`（imdbid 模式）和 `page`，与 `queryFn` 实际参数一一对应；同步检查调用处传入参数。

### T1-08（P2 / B 类）前端媒体身份键多处漏 `mediaType`（相关推荐误删剧集、详情 key 与异步回填 guard 串台）
- **证据**：`MediaDetailBody.tsx:81-96` 相关推荐按 `row.source-row.id` 去重并以 `row.id === item.id` 排除自身（电影 id=550 会误删剧集 id=550）；`MediaScreen.tsx:301-343,613-623` 详情弹层 key 为 `media-detail-{source}-{id}` 不含 `mediaType`，`.then` 回填只判 `prev.item.id === item.id`。
- **修复方案**：新增/复用一个 `mediaItemKey(it) = ${it.source}:${it.mediaType}:${it.id}` helper（放在 `mediaUi.ts` 或 `detailHelpers.ts`），统一用于 `MediaDetailBody` 相关推荐合并与排除自身、`MediaShelf`/`MediaSearchBody`/`MediaPersonBody` 列表 key/去重、`MediaScreen` 与 `MediaDetailBody` 的 React `key`（包含 `source`、`mediaType`、`id`）以及异步详情回填 guard（`prev.item.source === item.source && prev.item.mediaType === item.mediaType && prev.item.id === item.id`）。
- **验收**：从电影 `tmdb:550` 跳到剧集 `tmdb:550` 时详情组件正确刷新、相关推荐保留剧集且排除电影自身；慢请求返回不会覆盖新打开的同数字 id 异类型条目。

### T1-09（P2 / B 类）MorePlay 流式拉取中途报错覆盖已实时展示的片源列表
- **证据**：`MediaStreamsButton.tsx:44-51,89-102` 已逐条 `publish()` 出片源，`catch` 仍无条件 `setError`；`StreamPlayModal.tsx:255` 优先渲染整页 error 分支，把已展示片源全藏掉。
- **修复方案**：`MediaStreamsButton` 在 `catch` 中检查已收集 `streamsRef.current.length > 0`：有已收集结果时不设整页 `error`（设非阻断 `notice` 或仅停止 loading），保留列表；`StreamPlayModal` 渲染条件同步加固为 `error && visible.length === 0` 才整页错误，有列表时把提示以非阻断形式展示在列表上方（文案简洁、无「·」分隔、无多余解释文案）。
- **验收**：mock 流先推 2 条线路后断开连接，弹窗仍显示这 2 条线路可点击播放。

### T1-10（P2 / B 类）非 MorePlay HLS 播放直连上游且 `stream-proxy` 不重写 m3u8 分片导致 HLS 链路走不通
- **证据**：`StreamPlayModal.tsx:94-101,132-165` 对非 MorePlay 的 `isHls` 直连 `playing.url`（绕过代理的 UA/Referer/鉴权），但 `proxy.rs:175-234` `proxy_media_stream`（与 Python `stream_proxy.py`）只透传字节不重写 m3u8 内分片/子清单地址，相对分片会被解析到本站错误路径 404。影响使用 `StreamPlayModal` 的非 moreplay m3u8 来源（如片商播放源中的 m3u8）。
- **修复方案**：
  - 后端 `proxy_media_stream` 增加 HLS 清单处理：当上游响应 Content-Type 为 `application/vnd.apple.mpegurl`/`application/x-mpegURL`/`audio/mpegurl` 或 URL 明确为 `.m3u8` 且 body 为文本清单时，读取清单并重写非注释行 URI（含 `#EXT-X-KEY:METHOD=...,URI="..."`、`#EXT-X-MAP:URI="..."` 等标签内 URI）为经本站代理的安全 URL；非 HLS 响应保持原字节流、Range/206 与透传头不变。分片回源时必须携带与首次请求一致的上游 UA/Referer（通过受签名或加密保护的参数传递，防篡改与开放代理 SSRF；代理目标仍须通过现有 SSRF/内网校验）。Python `stream_proxy.py` 同步或保持非 m3u8 路径一致。
  - 前端 `StreamPlayModal` 非 MorePlay 的 HLS 统一经该代理 URL 播放（原生 HLS 与 hls.js 均使用代理后的清单地址；`describePlayError` 探测与之一致）。
- **验收**：本地 mock 返回嵌套 m3u8 + 相对 `.ts` 分片 + `EXT-X-KEY` 时，浏览器/hls.js 拉取清单后所有分片请求都打到本站代理并返回 200/206 内容；非 HLS MP4 Range 流压测 `load_soak.py` 保持 0 泄漏。

### T1-11（P3 / C 类）TMDB 影人姓名查询网络/HTTP 临时失败也把 None 负结果缓存 24h
- **证据**：`moviepilot.rs` 姓名匹配对 `mp_get` 临时失败与「确实无精确同名」都缓存 None 24h，导致一次网络抖动后 24h 内该影人一直回退原源。
- **修复方案**：区分「上游请求失败」（不缓存负结果，仅本次回退）与「请求成功但无精确命中」（可正常短 TTL 负缓存）；Python 参考同步对齐（若 Python 同样缓存临时失败）。

### T1-12（P3 / B 类）影视搜索深链关键词少于 2 字时永久显示骨架屏
- **证据**：`?q=a` 时查询 `enabled=false` 但页面 `loading` 状态恒为 true。
- **修复方案**：`loading` 计算加上 `enabled`（或 `isFetching && enabled`），关键词不足最小长度时展示与落地一致的非骨架状态（不新增解释性小字，可用简洁空态/提示沿用现有组件样式）。

### T1-13（P3 / B 类，已核实分支）`proxiedCoverUrl` 对 TMDB 裸相对 `poster_path`（`/xxx.jpg`）直接返回空串丢海报
- **证据**：`lib/api/media.ts:41-56` 对非 `/api`、`/covers/`、`/brand/` 的 `/` 开头路径返回 `""`；而后端 `normalize_item`（`moviepilot.rs:200-207`）直接透传上游 `poster_path`，若上游返回 `/abc.jpg` 裸路径，前端海报 URL 为空。
- **修复方案**：`proxiedCoverUrl` 对 `/` 开头但不属于本站 API/静态前缀的相对海报路径，映射为 `https://image.tmdb.org/t/p/w500${s}` 并走现有 `/media/cover-proxy?url=...`（带 SSRF 白名单的 cover-proxy 已支持 TMDB 图片域，先核对 `cover-proxy` 白名单包含 `image.tmdb.org`）；仍保留 `w` 参数拼接规则。
- **验收**：`proxiedCoverUrl('/abc.jpg')` 返回非空代理 URL 且含编码后的 TMDB 地址；原有绝对 https URL 与本站 `/api` 路径行为不变。

### T1-15（P1 / A 类：浏览器 QA 追加发现）封面代理 `cover-proxy` 不走面板代理导致 TMDB 海报整片 502
- **证据**：第 2 页修复后主控用本机 Chrome 实测影视 Tab，发现「豆瓣热门电影」海报正常而「TMDB 热门电影」整排 502 显示占位字；本机 `library.proxyEnabled=true` 已配置代理，Mac 直连 `image.tmdb.org` 失败。Python `app/rexhub/routers/media.py:82` `_fetch_capped` 注释明确「走面板里配置的代理：TMDB 等图床在直连网络下不可达，封面会整片空白」，而 Rust `proxy.rs` `fetch_cover_once` 用 `build_pinned_client` 直连完全未读 `proxy_url`。
- **修复方案**：新增 `fetch_cover_response_inner(Option<&CoreState>, ...)` 并在 `cover_h` 传入 `Some(&svc.inner.state)`：有面板代理（`state.http.proxy_url`）时复用带 `proxy_url` 的共享 reqwest client（`follow_redirects: false`、25s 超时）逐跳拉取，跳过本地 DNS 预解析（由代理解析），逐跳 URL scheme/host 私网正则校验；无代理时保持原 `build_pinned_client` 直连不变。`fetch_cover_response` 公开签名保持不变兼容既有测试。补本地 TCP HTTP 代理单测证明 `/api/media/cover-proxy` 请求确实经配置代理发出并返回图片。
- **验收**：单测通过；8020 更新后浏览器实测 TMDB 热门电影海报真实加载 200。

### T1-14（P3 / UI）影视页违反 UI 规则项整改
- **范围**：`src/features/media/**` 文案与 `styles/05a-media.css`、`05c-media-streams.css` 中影视相关样式。
- **修复方案**：清理「·」分隔文案与解释性小字（保留功能性状态标签）；<12px 字号提升到 12px 并将单页字号档收敛至 ≤4；硬编码 hex/蓝色变体换 Radix 语义 token；1px 描边改 0.5px（保留结构分隔处克制处理）；动画统一 250ms ease-out 或去除；多余阴影/左彩条样式按规则收敛。
- **验收**：`npx tsc --noEmit` 通过；浏览器影视 Hub、搜索、详情、影人、播放弹窗各截图一次确认无样式破版。

---

## 第 3 页：片商 Tab（`/makers` / `#makers`，含板块子页 `BoardsScreen`）

前端主目录：`src/features/makers/**`（`MakersScreen.tsx`、`MakerBodies.tsx`、`tags.tsx`、`useMakerQueries.ts` 等实际文件）、`src/lib/api/makers.ts`、`src/lib/makerCode.ts`、`src/features/boards/BoardsScreen.tsx`。
对应后端：`rexhub-media/src/makers.rs`、`rexhub-pan`（`pan_api.rs` 片商转存分类、`util.rs`）、`rexhub-text`（`classify.rs`、`pan_targets.rs`、`region.rs`）、`rexhub-search`（`resource_sql.rs`、`resource_service.rs` `/api/browse`）。
Python 参考：`app/makers/**`、`app/p115/classify.py`、`app/rexhub/routers/pan.py`、`pan_targets.py`、`app/search/browse.py`。

### T2-01（P1 / A 类：Rust 差于 Python）片商转存 `/pan/offline`、`/pan/share` 未注入论坛 `regionByKey`，跨区前缀消歧失效落错六区目录
- **证据**：`rexhub-pan/src/pan_api.rs:695-706` `maker_kind_for_save` 调 `classify_maker_kind` 时内部传 `None` board map（`classify.rs:412-422`），`resolve_forum_region` 因此恒返回 `'other'`，无视 settings 的 `forum.sehuatang.regionByKey`。隔离实测 `regionByKey={'95':'japan','2':'china'}`、`titleHint='MDL-001'`、`boardFid='2'`：Python `makerKind='china', destCid='205'`（国产），Rust `makerKind=null, destCid='14'`（错落片商兜底目录）。
- **修复方案**：在 `pan_api.rs` 从 settings 读取 `forum.sehuatang` 的 `regionByKey`/`region_by_key`（读取键名与类型先对齐 `pan.py:93-107` 及 search 中 `forum_region_by_key` 的构造方式，处理键字符串化与值映射），构造 `HashMap` 后改调 `classify_maker_kind_with_board_map`（或纯函数等价的 board map 参数版本），并在 `offline_route`、`share_route` 传入 `&state.settings`（或 settings snapshot）；与 Python 的 `regionByKey` 查找/键优先级完全一致。
- **验收**：新增 Rust 回归测试覆盖 `boardFid='2'`（china）与 `boardFid='95:716'`（japan_censored）下 `MDL-001` 的 `makerKind` 与 `destCid` 与 Python 一致；`pan` crate 15+ 测试与 mock 测试全过，全程用 mock 不连真实 115。

### T2-02（P1 / A+C 类）`/api/browse` 板块分支 `picked_limit` 强制下限 2000 导致慢查询超时 500；未知 fid/超时裸 PG 报错
- **证据**：`resource_sql.rs:431` 非关键词分支 `picked_limit` 强制 `.max(2000)`（Python `browse.py` 为 `offset + fetch_limit*8 + 64`，仅关键词 like 分支用更大窗口），叠加链接聚合去重导致 `board_fid=141` 实测 Rust 8.025s 500（Python 同轮 8.876s 内 200，下一轮 Rust 10.8s）；`board_fid=99999999` 两侧均 8s statement timeout 500 且返回英文 PG 报错。
- **修复方案**：
  - `resource_sql.rs` 非关键词 `picked_limit` 去掉无依据的 `.max(2000)` 下限，与 Python 公式对齐（关键词 like 存在时保留必要的候选窗口）。
  - 查询超时或未知 fid 兜底：对 PG statement timeout / canceling statement 错误返回中文友好 detail（如「板块查询超时，请稍后重试」）而非裸英文 SQL 报错；未知 `board_fid` 在板块映射查不到时避免无谓重型全表扫描（核对 Python 映射逻辑，不引入全表无索引扫）。
  - **不在真实 NAS PG 上执行 CREATE INDEX 等 DDL 写操作**（超范围且影响生产库），只改查询 SQL 生成逻辑。
- **验收**：`pg_readonly_compare.py` 14/14 通过；实测板块 141 多页 1/2/3 页结果正确且 `publish_date` 倒序、跨页 hash 重叠为 0、耗时下降；未知 fid 不再出现英文 PG 报错；`run_contract_diff.py` 无新增非白名单差异。

### T2-03（P2 / B 类，违反 memory 板块网格标题规则）板块子页列表区缺少 `.sht-section__label` 与 `.sht-section__count`
- **证据**：`BoardsScreen.tsx:426-449` 列表视图直接渲染 `.bm-result-list`，只有 Hub/子分类网格（`:279,:310`）有 section 标题角标。
- **修复方案**：列表视图结果列表外层包 `<div className="sht-section">`，在 `.bm-result-list` 上方加 `<p className="sht-section__label">{标题}<span className="sht-section__count">{数量}</span></p>`（标题用当前板块/筛选视图名且简洁无解释文案，数量取后端 `total` 或已加载数并避免无 total 时误导）。样式复用现有 `.sht-section__label`/`.sht-section__count`，不新造字号与彩色边条。
- **验收**：浏览器打开板块列表视图截图确认 section 标题与数量角标显示正常、样式与 Hub 网格一致。

### T2-05（P2 / B 类）片商「分类」面板 `main` 基本组重复渲染为「资源」+ 接口分组两行且单选/高亮互相干扰
- **证据**：`tags.tsx:11,34-38,89-91,267-289`：代码自建一行「资源」基本筛选行，又把上游 `id='main'` 分组渲染成另一行，`SINGLE_GROUPS` 把 `main` 设为单选而后端 `main_filter` 支持逗号多值，两行高亮/`allActive` 状态互相干扰。
- **修复方案**：统一只保留一行基本组筛选：合并时使用接口 `main` 分组的 tags 与自建常用项去重（按 tag id），不重复渲染两行；`main` 从 `SINGLE_GROUPS` 移除改为多选（后端 `main_filter` 已支持逗号分隔多 tag id），`allActive` 仅在该行自身无选中 tag 时点亮。
- **验收**：mock `categories` 含 `main` 分组时页面只出现一行资源/基本筛选行，可多选多个基本标签且请求参数与后端 `main_filter` 解析一致。

### T2-07（P3 / B 类）片商「最近浏览」无选中 Tab 态/返回入口且缓存不刷新
- **证据**：`MakersScreen` 最近浏览子视图在顶部 Tab 无对应选中态，返回后缓存不失效。
- **修复方案**：在最近浏览子视图打开时顶部 Tab 高亮与导航返回入口正确（或保持 Hub Tab 选中并在子页头部提供返回按钮），返回 Hub 或重新进入最近浏览时按最新本地浏览记录刷新数据。
- **验收**：进入最近浏览再返回片商 Hub 与返回栈行为符合预期，新浏览过的片商立即出现在列表顶部。

### T2-09（P3 / B 类）片商转存 `kindHint` 仅传厂牌名，跨类别/别名磁链落片商兜底而非六区目录
- **修复方案**（保守不猜测）：片商页当前已处于明确六区上下文（用户所在六区筛选 Tab/分类）时，把该六区标识作为显式 `kindHint`（或 `mk` 随上下文传递）传给 `P115SaveButton` 并传至后端；后端 `classify` 优先信显式合法的六区 `kindHint`，无明确上下文时保留现有厂牌名推导与片商兜底，不强行猜测。配合 T0-06 的 URL `mk` 参数使跨页跳转后也不丢失。
- **验收**：在明确六区 Tab 下转存无番号前缀的磁链落该六区目录；在「全部」无明确六区上下文时保持原厂牌推导与兜底。

### T2-10（P3 / B 类）片商封面/头像加载失败无备选图回退或破图占位
- **修复方案**：`MakerBodies.tsx`/`SoftImg` 使用中检查封面主图失败后回退备选 URL（若有 `coverUrl`/`thumbUrl`/`poster` 备选字段），无备选时隐藏破图图标或显示简洁中性占位底色；头像 `onError` 同样处理，避免浏览器默认破图图标外露。不增加解释文案。
- **验收**：浏览器 DevTools/mock 拦截首图 404 时无破图图标外露。

### T2-UI（P3 / UI，合并 T2-11、T2-12）片商与板块页 UI 规则整改
- **范围**：`MakersScreen.tsx`（含浏览器实测的「日榜·有码」「周榜·有码」等标签）、`MakerBodies.tsx`、`tags.tsx`、`BoardsScreen.tsx`、`styles/02-settings.css`/`03-push-115.css`/`04-common.css` 中片商与板块相关类。
- **修复方案**：去掉标签与文案中的「·」（如「日榜·有码」改为「日榜 有码」或两行/标签层级，选符合人群且简洁的形式）与搜索空态解释性小字；<12px 字号升至 12px、单页字号档收敛至 ≤4；1px 描边改 0.5px；非 Radix 硬编码色值替换为 Radix 语义 token；动画克制为 250ms ease-out。
- **验收**：`npx tsc --noEmit` 通过；浏览器片商各子 Tab（日榜/分类/演员/最近浏览）与板块子页截图复核无破版。

### 片商页与参考侧豁免说明（不进入 Rust 修复队列）
- `T2-04`：已合并到第 1 页 **T0-01** 一并修复，不在本页重复改。
- `T2-06`（`classify.rs` 编译期 `include_str!` 内嵌 maps）：经核实 `server/maps` 为静态映射数据集、Next 侧同样由 `scripts/sync-maps.mjs` 构建期同步到 `web/maps`，编译期内嵌保证 Rust 独立二进制部署一致，非运行时配置缺陷，**不修**。
- `T2-08`（Python AVDB `request_json` 遇顶层裸数组抛 `AttributeError` 500，Rust 已正常容错）：**Rust 已优于 Python**，生产 Rust 代码不改；仅给 Python 参考侧调用处补裸数组容错使参考不 500（或保持豁免记录，不影响线上）。

---

## 第 4 页：短剧 Tab（`/drama` / `#drama`）

前端主目录：`src/features/drama/**`、`src/lib/api/shortdrama.ts`。
对应后端：`rexhub-media/src/shortdrama.rs`（及 `proxy.rs` 媒体代理部分）、`rexhub-text` 短剧 token 纯函数。
Python 参考：`app/rexhub/routers/shortdrama.py`、`app/rexhub/routers/drama_hub.py`、`app/rexhub/network_store.py`、`services.py`。

### T3-01（P1 / A 类：Rust 长流中途硬断）短剧流代理用 reqwest 总超时 20s/30s 切断慢速长视频流
- **证据**：`shortdrama.rs:254-283` `client_for` 设 `timeout_secs` 20/30 作为整请求 body 总超时；实测上游以 1KB/s 持续推送 23.5KB MP4，Python 22.13s 完整返回 200（23552 字节），Rust 在 20.01s 关闭连接导致 `RemoteDisconnected`。Hub 流分支 `shortdrama.rs:1429` 同样机制。
- **修复方案**：reqwest `0.12.28` 支持 `read_timeout`：短剧流式请求专用 client（legacy 与 hub 流代理）改为只设 `connect_timeout`（约 10s）+ `read_timeout`（相邻数据块空闲超时，如 30s）+ 不设置覆盖整个 body 生命周期的总 `timeout`（检查 `HttpClientOptions` 结构，新增专用 options 或给 `client_for` 加流模式参数，勿把非流 API JSON 请求的无总超时改坏——API JSON 请求保留总超时防挂死）。下载/读取流时保持现有断连取消传播。
- **验收**：新增/执行慢速流测试（上游每 1s 发一块持续 >35s），Rust 完整接收全部字节不中断，同时上游完全不出块时读超时生效；`cargo test -p rexhub-media` 全过。

### T3-02（P1 / B 类）`DramaVideo` 探测异常或 hls.js fatal 后回落原生 `<video>` 播 m3u8，非 Safari 必败且无恢复
- **证据**：`DramaVideo.tsx:25-29,59-77,100-104`：非 native HLS 且 `Hls.isSupported()` 环境，探测 fetch 异常或 hls.js fatal 后把无扩展名 m3u8 地址交给原生 `<video>`，Chrome 等浏览器原生不支持 HLS 直接 error。
- **修复方案**：
  - 非 native HLS 且 `Hls.isSupported()` 时，HLS 只交给 hls.js（探测失败不直接放弃 hls.js，可交 hls.js 自行拉取清单；非 HLS 确认后才走原生 `<video>` 播 MP4 直链）。
  - hls.js fatal 恢复：`NETWORK_ERROR` 调 `hls.startLoad()`（限次，如 3 次退避）；`MEDIA_ERROR` 调 `hls.recoverMediaError()`；仍不可恢复再进入简洁错误态并提供「重试」按钮（销毁重建 Hls 实例）与「重播本集」。注意清理旧的 `onError` 定时器/监听器防重复触发。
  - 遵守 UI 规则：错误态文案简短、无「·」、无解释性段落。
- **验收**：在支持 hls.js 的 Chromium 浏览器中 mock 首次探测网络失败，hls.js 仍发起清单加载并能起播；模拟 fatal network error 触发自动恢复或显示可点击的重试按钮。

### T3-03（P1 / B+C 类）前端用 `Range: bytes=0-1` 探测流类型且后端透传 Range，m3u8 被截成 2 字节误判/坏清单
- **证据**：`DramaVideo.tsx:32-58` 探测发 `Range: bytes=0-1`；`shortdrama.rs:1432-1434,1475-1532` 与 Python `drama_hub.py:679-681` 原样透传 Range 给上游：支持 Range 且返回 `text/plain` 的 m3u8 返回 206 只有 2 字节（`'#E'`），前端据 206 判非 HLS；若 CT 为 mpegurl 又被改写成 200 的残缺清单。
- **修复方案**：
  - 前端 `DramaVideo` 探测**去掉 `Range` 头**（或直接用后端 `/play` 返回的 `kind` 字段判断后再决定加载器，减少二次嗅探——优先复用现有接口契约，不增加额外上游往返）。
  - 后端（Rust 与 Python 参考 `drama_hub.py`）在流响应识别为 HLS 清单（上游 CT 为 mpegurl 或嗅探以 `#EXTM3U` 开头）时，**不向客户端透传 Range 状态与头**，固定返回完整 `200` 清单（剥除 Range 请求头给上游或上游回 206 时去除客户端 Range 重取完整清单——最稳妥：识别为 m3u8 候选路径/扩展名时不向该上游请求带客户端 Range，清单类请求后端统一不带 Range 转发）。MP4/二进制分片请求仍正常透传 Range 支持 206。
- **验收**：对 `Content-Type: text/plain` 且支持 Range 的 m3u8 上游，即使客户端带 `Range: bytes=0-1` 请求短剧 stream，也返回 200 完整清单；MP4 带 Range 仍返回 206。

### T3-04（P1 / B+C 类）短剧站点 id 跨 Hub 或与 legacy 同名时不消歧，产生重复 React key 且打开错误源
- **证据**：配置两个 Hub 含同名 `dup_src`、以及 Hub 源与 legacy 插件同为 `hongguo` 时，两侧 `/sites` 返回重复 `id`；前端 `key={site.id}` 冲突，`/{site}/catalog` 解析先命中 Hub 导致点 legacy 同名卡实际打开 Hub 内容（上游 legacy URL 0 请求）。
- **修复方案**（向后兼容已有书签）：
  - 后端（Rust 与 Python 参考 `/sites` 及站点解析同步）给每个站点条目返回额外的 `routeId` 字段：默认等于原 `id`（无冲突时 URL 与旧书签完全不变）；当同一列表中出现重复 `id` 时，为冲突项分配确定性的复合 `routeId`（如 hub 源 `hub:{service_id}:{source_id}`、legacy `legacy:{plugin_id}`，并保证同名多次出现也不重复）。
  - 后端解析站点参数时先精确匹配 `routeId`，再回退按裸 `id` 匹配（保持旧 URL 可用）。
  - 前端 `shortdrama.ts` `Site` 类型加 `routeId?: string`，`DramaHub.tsx` 的 React `key`、卡片跳转路由参数、`useDramaScreen.ts` 缓存 key 与后续 `/api/shortdrama/{site}/...` 请求统一使用 `site.routeId || site.id`；Hub/列表合并缓存去重也按 `routeId`。
- **验收**：双 Hub 同名源 + legacy 同名源场景下 `/sites` 的 `routeId` 唯一、React 无重复 key 警告，点每个卡片请求上游到各自对应的源内容；无冲突的普通源 URL 保持不变。

### T3-07（P2 / A 类）Rust `endpoint()` 在显式空对象 `endpoints:{}` 时不回退默认端点导致站点消失/404
- **证据**：`shortdrama.rs:465-502` 对空 `{}` 返回 None；Python `shortdrama.py:460-461` 明确 `if not endpoints: return dict(DEFAULT_ENDPOINTS.get(capability) or {})`。实测 `leg_empty_ep`：Python `/sites` 含该源且 catalog/series/search 200，Rust `/sites` 缺失且三接口 404；`lists` 也因分歧一边 404 一边合成 200。
- **修复方案**：严格对齐 Python `shortdrama.py:446-462` `_endpoint` 顺序：1) 精确 capability 原始 spec（含 path 非空）；2) 别名与 `*.{suffix}` 候选匹配；3) **仅当 `endpoints` 为 None 或空对象 `{}` 时**回退 `default_endpoint(capability)`；非空 `endpoints` 但未声明该能力时返回 `None`/`{}`（不随意合成）。核对 `lists` 合成默认分组的分支也遵循同一 Python 判断条件。
- **验收**：`endpoints` 分别为缺省、`{}`、非空但缺 `catalog` 三种配置时，Rust `/sites`/catalog/lists/search 行为与 Python 完全一致；补 Rust 单测。

### T3-05（P2 / C 类）Hub 清单中非 `<base>/api/` 的同源分片/key 不代理且 `sub` 拒绝代理
- **证据**：`shortdrama.rs`（Hub m3u8 重写）与 `drama_hub.py` 只把 `<hub_base>/api/` 下分片包装进代理，`sub` 代理参数也仅放行该前缀，导致 Hub 同源非 `/api/` 路径的分片/密钥直连受跨域/混合内容限制。
- **修复方案**：扩展重写与 `sub` 校验白名单：**严格限制在受信同源集合内**——即该 Hub 源 `hub_base` 的 origin（scheme+host+port）与上游清单返回的同源相对地址（解析后仍属于该 Hub origin，或该 Hub 上游明确配置的分片域名白名单，防开放代理与 SSRF）；允许同源非 `/api/` 路径的分片/key 经服务端代理。非受信外站 URL 不擅自放开代理。
- **验收**：Hub base 为 `http://mock-hub/api/v1`（origin `http://mock-hub`）时，m3u8 中 `/segments/a.ts`（同源非 `/api/`）被重写为代理 URL 且能正常拉取；`sub=http://evil.example/x` 仍被拒绝。

### T3-06（P2 / C 类）Legacy 插件流返回 m3u8 时不重写分片 URI，浏览器解析到错误路径 404
- **证据**：Legacy 分支把上游 m3u8 原样下发，相对分片如 `seg/1.ts` 被浏览器按本站 `/api/shortdrama/.../seg/1.ts` 解析导致 404。
- **修复方案**：为 legacy 流代理增加与 Hub 类似的 m3u8 检测与 URI 重写（与 T3-03 的 HLS 完整 200 返回协同）：对非 `#` 的 URI 行及 `EXT-X-KEY`/`EXT-X-MAP` 的 `URI=`，用上游响应最终 URL（考虑 302 后的 base）`url::Url::join` 解析为绝对地址，若属于该插件受信 base origin（或相对路径解析后属于插件 origin）则包装为带受约束签名/token 的代理 URL；代理端点校验目标必须属于该插件 base origin，防 SSRF。外部绝对 URL 若可直接访问但需防盗链 Referer，也通过代理带上游必要 Referer/UA。Python 参考同步对齐。
- **验收**：mock legacy `/stream` 返回含相对分片与 key URI 的 m3u8，浏览器请求本页内重写的分片 URL 经后端代理返回 200，不解析到错误路径。

### T3-08（P2 / B+C 类）Hub 详情 `episodes:[]` 不回退 `routes`、`disabled` 硬编码 false、多线路只取 `routes[0]`
- **证据**：Hub 详情规范化在 `episodes` 为空数组时未检查 `routes`；剧集 `disabled` 硬编码为 `false`；多线路 `routes` 只取第一组，后续线路内容丢失。
- **修复方案**：先核对 Python `drama_hub.py` 的详情映射与前端 `DramaDetailBody`/`useDramaScreen` 对 `routes`/`episodes`/`disabled` 的消费方式。修改（Rust 与 Python 参考同步）：`episodes` 非数组或为空数组时回退从 `routes` 提取剧集（若 `routes[0]` 本身含 episodes/list 结构则正确解包）；`disabled` 从上游 `disabled`/`is_disabled` 字段映射（默认 false 仅缺失时）；多线路合并各线路剧集（保持集号顺序与去重）或保留线路信息供前端切换——若前端暂无线路切换控件，优先按「合并去重后可用剧集列表」处理，**不伪造前端线路 UI**。
- **验收**：`episodes:[]` 但 `routes` 非空时详情返回非空剧集；`disabled:true` 的剧集正确标记且前端不触发播放。

### T3-09（P2 / B+C 类）Legacy 详情剧集未过滤缺失/空 id 条目，产生多个 `id=""` 剧集与重复 key
- **证据**：`shortdrama.rs` `series_h` 与 Python `shortdrama.py` series 未过滤空 `id`，实测输出多个 `id:""` 剧集导致 React key 冲突，点击空 ID 播放 404。
- **修复方案**：Rust 与 Python 参考均过滤掉 `id` 为空/缺失/非字符串可转值的剧集项，同时保留原始顺序；前端 `DramaDetailBody` 映射剧集时兜底 `filter(Boolean)` 过滤空 id 并保证 React key 唯一（如 `${ep.id}-${idx}` 但优先过滤无效项后用 `ep.id`）。
- **验收**：mock 含空 id/null id 的剧集数组时详情与页面均无空 id 项。

### T3-10（P2 / A 类）Rust 短剧 `episodeCount`/`duration` 解析偏离 Python `int()` 语义
- **证据**：`shortdrama.rs:580-612,890-900,2404-2408`：`episodeCount: 12.9`（remarks 含「更新至15集」）Python=12，Rust hub=15、legacy=0；`"1e2"` Python=0（触发回退 30）而 Rust=100；`"1_2"` Python=12 而 Rust=0；`duration: 95.7` Python=95 而 Rust=0。
- **修复方案**：在 `shortdrama.rs` 模块内部实现专用 `py_int_trunc(v: &Value) -> Option<i64>`（**不改全局 `serde_util`**，避免影响其他 crate）：JSON 浮点数有限时 `trunc()` 转 i64；JSON 整数直接取；字符串去首尾空白后按 Python `int(str, 10)` 规则解析（支持可选正负号与数字间单个 `_` 分隔符，不支持 `1e2`、不支持 `"12.9"` 字符串小数）；解析失败返回 `None` 走原有回退逻辑。`duration` 同样使用。并同步 Python 参考确认既有 `int()` 行为不变（Python 无需改）。
- **验收**：补齐上述 4 组实测样本的单测并与 Python `int()` 对拍一致（hub 与 legacy 的 `episodeCount` 回退规则也分别核对一致）。

### T3-11（P2 / A 类）`_probe_stream_kind` 只读单 chunk 解析 JSON 或嗅探首块，分块到达误判 HLS 为 mp4
- **证据**：`shortdrama.rs:1743-1800` 单次 `resp.chunk()` 对分块到达的 `application/json` 直接解析失败或落入非 HLS 分支：上游先写 `{"url":"...m3u` flush 隔 0.4s 再写剩余时，Python `/play` 返回 `kind:"hls"`，Rust 返回 `kind:"mp4"`。
- **修复方案**：JSON Content-Type 分支循环 `resp.chunk()` 累计读取至 EOF（上限如 64KB 防超大响应）再解析 JSON 提取 url 并按 url 特征判 kind；非标准 CT 嗅探累计读取最多 4096 字节或直到 EOF/超时（首块不足时继续读，碰到 `#EXTM3U` 即可早判 hls，但若后续可能截断则读满若干字节确认无头后继续判）后判定。核对 Python `shortdrama.py:294-330` 的读取上限与判定时长保持一致。
- **验收**：上述分块 JSON 延迟 0.4s 的 mock 下，Rust `/play` 返回 `kind:"hls"`，与 Python 一致；正常大文件流探测不缓冲整个文件（达上限即停止读取并 drop 响应连接）。

### T3-12（P2 / A 类）短剧上游/流媒体忽略出站代理配置，而图片媒体代理误把 RFC1918 内网地址送进全局代理
- **证据**：Python `_get_json`/`drama_hub._open` 经 `network_store.open_url(...,'shortdrama')` 按 `proxyTargets` 决策且内网直连（`network_store.is_local_host` 含 192.168/10/172.16 等），legacy 流 302 走 `network_store.open_plugin_url`；Rust `client_for` 与 `proxy.rs` `service_media_h` 偏离（短剧 API/流未按配置走代理，图片代理把非 loopback 的内网段误走代理）。
- **修复方案**：对齐 `network_store` 逻辑到短剧 `client_for`/流请求与 `service_media_h`：
  - 内网主机判断函数复用/实现包含 loopback、`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`、`169.254.0.0/16`、`.local`/localhost（与 Python `network_store.is_local_host` 列表对齐）。
  - 内网地址强制直连不走代理；非内网地址按 `library`/`network` 的代理开关与 `proxyTargets`（含 `shortdrama` 键及 Python 实际 target key 名）决定是否挂 `proxy_url`；流式请求沿用 T3-01 的无总超时 read_timeout 客户端（代理与 read_timeout 可在同一 reqwest ClientBuilder 配置，无需每次请求新建）。
- **验收**：配置开启代理后，公网短剧上游请求携带代理配置而 `http://192.168.1.20/...` 与 `http://10.x` 请求直连；图片代理请求内网图床地址不经过代理（可用本地监听代理服务器统计连接次数验证）。

### T3-13（P2 / C 类）短剧图片/媒体代理与 `settings_get` 只认 `api_base` 不回落 `url`
- **证据**：`_base`（`shortdrama.py:466` / Rust `base_of`）已是 `api_base || url` 回退，但图片/媒体代理与设置读取处单独读 `api_base`：仅有 `url` 的旧服务目录能打开但封面/Logo 代理 404。
- **修复方案**：所有读取服务 base URL 的位置统一调用同一个 base helper（trim 非空 `api_base` 否则 `url`），Python 与 Rust 中不一致的直读处一并收敛。补「仅含 `url`」服务行的封面代理回归测试。

### T3-14（P2 / B 类）Legacy 榜单 `rank.filters` 后端有返回但前端未接，筛选参数链路断裂
- **修复前核实**：先读 `shortdrama.ts` 的 `fetchRank`/榜单 API 与后端 `rank` 路由接受的筛选参数名（`filter`? `filters`? 具体参数与值格式），以及 `rank.filters` 返回的元素结构（`key`/`value`/`label` 等），确认 Python 后端真实消费的参数键。
- **修复方案**：按核实后的真实参数契约在 `DramaRankBody.tsx` 渲染简洁筛选行（复用现有 `FilterChips`/标签行样式，不造新样式体系，字号 ≥12px、Radix 色板、无「·」与解释小字），选择后带真实参数请求榜单并重置分页；后端若 Rust 未透传该筛选参数给上游则同步对齐 Python 透传。若核实后端完全不接受筛选参数，则不造假 UI，在台账中注明并修正后端或关闭本项（不写死无效控件）。

### T3-15（P2 / B 类）详情返回 `seasons` 多季数据但前端无季切换入口
- **修复前核实**：查 `SeriesDetail`（`types.ts` 与后端 `series` 返回）中 `seasons` 元素结构及后端是否接受 `season`/`season_id` 参数返回对应季剧集。
- **修复方案**：仅当详情返回 `seasons.length > 1` 且后端存在对应季数据参数时，在详情剧集列表上方显示简洁季切换 chips（复用现有剧集/标签样式），切换后使用对应季的剧集数据（若 seasons 元素内嵌剧集列表则前端直接切换不重复请求；若后端需按季参数请求则调用真实接口并处理 loading/竞态）。
- **验收**：mock 两季详情的单测与浏览器交互可切换第 1/2 季且剧集列表随之正确更新。

### T3-16（P2 / B 类）短剧搜索切换关键词时未取消旧 `loadMore`，旧分页覆盖新词结果
- **证据**：`useDramaScreen.ts` 搜索分页 `loadMore` 异步闭包捕获旧 `query`，新词搜索开始后旧 `loadMore` resolve 直接 set 覆盖新列表。
- **修复方案**：为搜索与 `loadMore` 使用统一的 `AbortController`（新搜索/切站/卸载时 abort 旧请求）+ 请求代次 ref（`searchSeqRef` 自增，响应落地前核对代次与当前 `query` 一致），双重防护旧响应写入新状态。
- **验收**：模拟慢的第 1 页 `loadMore`（500ms）期间发起新关键词搜索（200ms 返回），旧请求返回后列表保持新关键词结果。

### T3-17（P2 / B 类）短剧搜索关键词与 URL 不同步、`initialQuery` 变化不响应、失败同词无法重试、清空按钮被禁用挡住
- **修复方案**：核对 `DramaSearchBody.tsx` 与 `useDramaScreen.ts` 的受控状态：1) `useEffect` 监听 `initialQuery` 变化同步到内部 query 状态；2) 搜索提交时把 `q` 写入短剧搜索子页 URL（用现有 `urlNav`/页面栈 replace/push 机制，不带多余参数），返回/前进恢复一致；3) 错误态重试按钮对相同关键词强制重新发起请求（不复用导致不重发的 cache key）；4) 输入框非空即允许点击清空（清空按钮 `disabled` 条件不包含 `busy`/loading）。
- **验收**：改 URL 参数后搜索框同步更新；失败后点重试确实发出新 HTTP 请求；搜索进行中也能点清空按钮重置。

### T3-19（P3 / A 类）`POST /api/shortdrama/test` 不兼容 snake_case `base_url`
- **证据**：`test_h` 只读 `baseUrl`，前端或外部调用传 `base_url` 被静默忽略改测已保存地址（`settings_put_h` 已做双键兼容）。
- **修复方案**：`test_h` 读取顺序与 `settings_put_h` 一致（`baseUrl` 优先，缺失取 `base_url`），类型校验一致；Python 若同样漏兼容可一并补齐（保持测试接口与保存接口语义一致）。

### T3-20（P3 / C 类）全局 `/api/shortdrama/search` legacy 回退遇到第一个空列表源就提前返回，不继续尝试后续源
- **证据**：legacy 回退循环第一个源返回 `items:[]` 即返回空结果，后续有结果的 legacy 源永远不被尝试。
- **修复方案**（Rust 与 Python 参考同步）：循环内记录 `first_payload`（首个成功但空的响应作为兜底），仅当 `items` 非空时立即返回；循环结束有 `first_payload` 则返回它，全部失败才返回最后错误/503。
- **验收**：源 A 返回空、源 B 返回 3 条时接口返回源 B 的 3 条；全部空时正常返回空列表而非报错。

### T3-21（P3 / C 类）Hub 健康检查口径分歧（`health.ok` 缺失处理与 `/sites` 过滤不一致）
- **修复方案**：先精确读取 Python `shortdrama.py:693-721`（`if not isinstance(health, dict) or health.get("ok") is False:`）与 Rust hub 健康检查代码逐行对比，使 Rust 的 `/sites` 过滤与内部健康判定和 Python 完全一致（Python 中 `ok` 缺失视为非 False，即不判死；只有显式 `ok === false` 或非 dict 响应才不通过）。若 Python 本身口径矛盾（探测接口与列表过滤不同），以 `shortdrama.py:701` 健康判定口径为准同步两侧一致，并补测试。
- **验收**：`health={}`（无 ok）、`health={"ok":false}`、`health={"ok":true}` 三种上游下两侧 `/sites` 结果一致。

### T3-22（P3 / A 类）短剧手动 `require_session(request)` 接口在 Rust 中未登录先 401 而 Python 先 422
- **证据**：`shortdrama.py` 所有相关路由都是 handler 函数体内手动 `require_session(request)`（第 33 行导入自 `auth_guard`），按 FastAPI `solve_dependencies` 规则 query/path 参数校验先于进入 handler，因此参数不合法时应 **422 优先于 401**；Rust 部分路由先 `sd_session` 后解析 query 导致未登录先 401。另注意非整型 path 参数（如 `{site}` 是字符串不受限）与 query（如 `page`/`limit` 非整数、`le/ge` 越界）的 422 文案要与 FastAPI 一致。
- **修复方案**：对照 Python `shortdrama.py` 每个路由的装饰器参数声明（`Query(ge=..., le=..., min_length=...)` 等），在 Rust 各 handler 中把 query 解析与范围/类型校验放在 `sd_session`/`require_session` **之前**（path 参数按 Python 声明处理），body 路由同理核对 422 顺序。登录态合法请求的行为完全不变。
- **验收**：未登录 + 非法 query（如 `page=0` 或 `page=abc`）在 Python 与 Rust 均返回 422 且 detail/errors 一致；未登录 + 合法 query 均返回 401；`run_contract_diff.py` 复跑 0 非白名单差异。

### T3-23（P3 / C 类）Hub home `classes/rankings/filters` 标题 `trim` 与 `or` 回退顺序差异
- **证据**：纯空白字符串标题时 Rust 先 trim 再判空回退、Python 先 `or` 再 strip（Python `or` 对 `'  '` 为真故保留原字符串或 strip 后成空标题）。
- **修复方案**：Rust 先按 Python `or` 真值语义取原值再 strip，与 Python `x or default` 后 `.strip()` 逐字符对齐；若 Python 会因此产生空标题，两侧统一改为 strip 后为空再回退默认标题（Rust 与 Python 参考同步）。
- **验收**：标题为 `'  '`、`''`、null、`' 热门 '` 四种值时两侧输出相同。

### T3-24（P3 / B 类）前端分页忽略后端 `nextPage` 恒请求 `page+1`
- **修复方案**：`useDramaScreen` 分页 state 与缓存条目保存 `nextPage`，`loadMore` 请求参数使用 `nextPage ?? page + 1`（若后端 `nextPage` 为 null/0 表示无下一页则停止加载），每次响应更新 `nextPage`。核对接口类型定义补 `nextPage?: number | null`。

### T3-25（P3 / B 类）通用服务管理增删改短剧源后短剧站点缓存最长 5 分钟才刷新
- **修复方案**：复用 `ShortDramaPanel` 已有的缓存失效事件机制（或提取为 `lib/api/shortdrama.ts` 导出的 `invalidateShortdramaSites()`）：在通用服务管理（`SettingsScreen`/服务编辑保存、删除、启停成功处）若操作的服务 `type`/`kind`/`source_kind` 属于短剧服务，则调用同一失效函数（同时清相关 `sites` 缓存与短剧列表缓存），或广播 `window.dispatchEvent(new Event('rexhub:shortdrama-sites'))` 让 `DramaHub`/`useDramaScreen` 监听并重新拉取。
- **验收**：在通用服务里新增/停用一个短剧源后切到短剧 Tab，站点卡片立即反映变更而不等 5 分钟。

### T3-26（P3 / UI，合并 T3-26 文案与 T3-27 样式）短剧页 UI 规则整改
- **修复方案**：清理短剧页面中的「·」分隔文案与解释性说明小字；`styles/09-drama.css` 中 10/10.5/11.5px 等过小字号统一提升到 ≥12px，并将单页字号档收敛至 ≤4（12px / 13~14px / 16px 或沿用现有大标题档，通过字重与颜色分层而非新增字号）；非 Radix 硬编码色换 Radix 语义变量；1px 描边改 0.5px；动画统一为 250ms ease-out 或去除；收敛过重阴影与过大圆角（避免破坏现有播放器与卡片网格布局，改后逐屏截图核对）。
- **验收**：`npx tsc --noEmit` 通过；浏览器短剧 Hub、源内榜单/分类、搜索、详情、播放页分别截图确认无文字截断/卡片错位。

### 短剧页补充小项（低优先安全/栈细节）
- `T3-28`（P3 安全加固）：`DramaHub.tsx` 对 `ui.shortdrama.icon` 直接 `dangerouslySetInnerHTML`：仅当该字段用于自定义 SVG 图标且值非空时做最小消毒（移除 `<script>`、`on*` 事件属性、`javascript:` href 或限制为已知安全 SVG 标签白名单），或直接提取为轻量 `sanitizeSvg` 纯函数并写单测，不改变正常 SVG 图标外观。
- `T3-29`（P3 导航一致性）：短剧 `tabReselect` 回 Hub 除 `setStack({kind:'hub'})` 外，复用 `usePageHistory` 已有的回根/历史清理能力（先读 `src/shell/nav/urlNav.ts` 中 `usePageHistory` 的实现选现有方法，若无现成回根方法则用 `replace` 同步 Hub URL，保证随后按系统返回键不会弹回多层旧子页 URL；若核实 `useTabUrlSync` 已同步 URL 则只记录不改）。

---

## 第 5 页：更多 Tab（`/settings` / `#settings`）

前端主目录：`src/features/settings/**`（含子目录 `connection/`、`p115/`）、`src/lib/api/{settings,settings-db,admin,auth,mcp,p115}.ts`、`src/providers/AuthProvider.tsx`、`AuthGate.tsx`、`src/features/auth/AuthScreen.tsx`、`src/hooks/useUiPreferences.ts`。
对应后端：`rexhub-system`、`rexhub-auth`、`rexhub-pan`（`settings_api.rs`、`extract.rs`）、`rexhub-media` 各设置接口、`rexhub-search`（CloudSaver 测试等）。
Python 参考：`app/core/conn_settings_routes.py`、`db_settings_routes.py`、`network_store.py`、`app/auth/routes.py`+`store.py`、`app/p115/extract_worker.py`+`extract_store.py`、`app/p115/extract.py`。

> 本页经 `AuditPair` 隔离实测确认：常规设置 RBAC（普通用户写接口 403）、用户生命周期管理（创建/提权/自改密保护/自降权保护/自撤销保护/删用户）、改密保留当前 session 吊销其他 session、DB 备份字段与 zip 安全、连接设置 lax 类型转换等后端契约 Python 与 Rust 一致（仅 JSON 键序与 mock 端口差异，不计差异）。问题集中在 **解压调度并发退化、网络代理 scheme 丢失与假镜像、服务商 Key 串用、测试语义误导、权限交互与 UI 规则**。

### T4-04（P1 / A 类：Rust 迁移回归）115 解压队列丢失云端/本地双 worker 并发，单循环内联跑本地兜底阻塞云端任务
- **证据**：
  - Python `app/p115/extract_worker.py:284-301` 启动 `_cloud_worker` 与 `_local_worker` 两个并发线程，`extract_store.py:217-244` `_next_item_locked(lane)` 严格按各自 lane 领取（本 lane `running` 优先续跑 → 本 lane `queued` → 本 lane `nextAt` 到期的 `waiting`），云端 `_process_one` 每轮只推进一步即返回，等待交给 `_defer`（`state="waiting"`+`nextAt`），本地兜底在本地线程内独立执行。
  - Rust `rexhub-pan/src/extract.rs:375` 只 spawn 一个 `run_queue`；`:765-785` 领取时跨 lane 取任意 `queued` 项，`:808-810` 遇到 `lane=="local"` 直接内联 `await local_fallback(...)`，`:854-859` 云端转本地后又立刻在同一任务里内联 `local_fallback(...).await`——本地下载/解压期间所有后续云端任务全部阻塞；内层云端轮询 loop（`:812-852`）在步骤未 defer 时也会对单包原地 sleep 轮询。前端文案却写「双通道各跑一个任务」。
- **修复方案**（对齐 Python 模型，利用现有步骤已会 `defer_item` 转 `waiting` 的机制）：
  - 在 `run_queue` 内（保持外层单个 lifecycle JoinHandle 与 `CancellationToken` 不变，内部用 `tokio::join!(cloud_loop, local_loop)` 并发跑两个子任务）：
    1. **cloud_loop**：加锁状态下先查 `stopped`/token；按 `_next_item_locked("cloud")` 精确顺序在锁内原子领取（lane 归一化空值为 `"cloud"`，`lane=="cloud"` 的 `running` → `queued`（标 `running`/「准备中」）→ `nextAt <= now` 的 `waiting`（标 `running`/「重试中」）），更新 `st.current` 并持久化后，**只执行一步**（`extract`/`verify`/prepare 对应现有 step 函数）后回到循环，不再内层死等轮询；若步骤交接出 `lane=="local"`（核对 `lane` 改为 local 时的状态为 `queued`/`waiting` 可交接态，若留在 `running` 则确保交接函数把状态改为可领取态），**云端任务不调用 `local_fallback`**，直接返回循环让后续云端任务先跑。无可领云端项时：有未来 `waiting` 项则按 Python `max(1.0, min(30.0, wait_until-now))` 有界休眠（`tokio::select!` 监听 token 取消）后继续，无 `queued`/`waiting` 云端项则退出并在 `cloud_done`（用 `tokio::sync::watch::channel(false)` 通知，避免 Notify 丢信号）置 true。
    2. **local_loop**：同样按 `_next_item_locked("local")` 领取本 lane 任务执行 `local_fallback(...).await`；本 lane 暂无可领项时，若 `cloud_done` 未置位则休眠 1s（监听取消）后继续等云端交接；若 `cloud_done` 已置位，再检查是否仍有本 lane `queued`/`waiting` 待重试项，有则按 `nextAt` 短休眠重试，无则退出。
    3. 两子任务都结束后走原有收尾块（`st.running=false`、`st.scanning=false`、`st.finished_at`、`st.current=None`、强制持久化）；`stop()` 的取消与状态标记行为保持不变。
  - 检查 `local_fallback` 内部和云端 step 内对 `mgr.state` 的访问均走原有锁与 `persist_locked`（不在持锁时跨 `.await` 做 HTTP，保持现有无死锁结构）；`st.current` 允许多 lane 并发时做只读汇总或最后一个领取项（Python 也是两线程各自写 `_state["current"]`，按最后写入即可，确保退出清理时仅在最后统一清空）。
- **验收**：新增 Rust 单元/集成测试（或可控 mock）：一个本地 lane 压缩包进入耗时本地兜底时，后续 `queued` 的云端任务在本地完成前已被领取推进；云端转本地交接的任务由本地 lane 执行且与云端后续任务并发；`start`/`stop`/重入幂等与持久化不回归，`cargo test -p rexhub-pan` 全过。

### T4-09（P2 / A+C 类）CloudSaver「测试登录」草稿地址非法时静默回退旧地址返回「登录成功」；`timeoutSec` 缺前端预检
- **证据**：`cloudsaver_client.rs:325-331`（Rust `test_login` 包装层，Python `cloudsaver_client.py:193` 同）写 `normalize_base(base_url) or cfg['baseUrl']`：传入 `"javascript:alert(1)"` 等非法草稿地址 `normalize_base` 得空串后回退数据库旧地址，实测 Python/Rust 均返回 200 `{ok:true, message:'登录成功'}`！前端 `CloudSaverPanel.tsx:46-60` 只校验非空；`timeoutSec` 后端限 8–180，前端无预检导致英文 422 `Input should be greater than or equal to 8` 直出。
- **修复方案**：
  - 后端测试入口（`rexhub-search` 对应 `/api/cloudsaver/test` handler 与 `cloudsaver_client` 测试函数，Python 参考同步）：仅当请求**未提供** `baseUrl`（字段缺失或 `null`）时才用已保存地址；若显式提供了非空 `baseUrl` 但 `normalize_base` 结果为空或非法，直接返回参数错误（与测试接口现有失败约定一致：若测试失败走 HTTP 200 `data.ok=false`+中文 message 则沿用该形式，若是参数校验错误则 400/422 中文 detail——先核对现有测试失败返回形式并保持）提示「CloudSaver 地址无效，请填写 http(s):// 完整地址」；显式传空串 `""` 代表清空/恢复默认时按原接口语义处理并测试。
  - 前端 `CloudSaverPanel.tsx` `onTest`/`onSave` 预检：`baseUrl` 用 `new URL` 校验 scheme 为 `http:`/`https:` 且 host 非空（非法弹中文提示不发请求）；`timeoutSec` 校验为 8–180 整数（非法提示「超时需在 8 到 180 秒之间」，不直接透英文 422；`parseError` 对数字范围类 422 若通用映射困难则在面板本地预检拦截）。
- **验收**：已保存正常地址时，测试传 `javascript:alert(1)` 或 `not-a-url` 不再返回「登录成功」，且 mock 旧地址的上游登录接口收到 0 次请求；`timeoutSec=3` 前端不发请求直接中文提示。

### T4-05（P2 / B 类）网络代理 SOCKS5 二次保存/开关后静默降级为 HTTP；`socks5h`/`socks4a` 被后端 400 拒绝；默认端口丢失
- **证据**：`network_public`（Rust `conn_settings.rs:347`、Python `conn_settings_routes.py:649`）返回 `proxyUrl = proxy_host_port(stored)`（只含 `host:port` 无 scheme），前端 `NetworkPanel` 回显该值，二次 `onToggle`/`onSave` 提交后后端补 `http://`，实测 SQLite `library` 落库变 `http://127.0.0.1:1080`；`parseAddr` 允许 `socks5h`/`socks4a` 而后端只收 `http/https/socks4/socks5`（实测 400）；`new URL().port` 把 `:80`/`:443` 默认端口归一为空导致校验误判。
- **修复方案**：
  - 后端 `network_public`（Rust 与 Python 参考同步）**新增返回字段 `proxyScheme`**（从 `stored` 解析的 scheme，如 `"socks5"`/`"http"`，无代理时为空串），保留 `proxyUrl` 原 `host:port` 字段不动（兼容既有契约）。同步补 SA 差分基线测试字段核对。
  - 前端 `NetworkPanel.tsx`：初始化回显用 `scheme = data.proxyScheme || 'http'` 与 `proxyUrl(host:port)` 拼成完整规范地址供表单/状态使用；`parseAddr` 解析逻辑改为：显式输入 `scheme://host:port` 时提取 scheme（限制 `http|https|socks4|socks5`）与 host/port；无 scheme 输入时沿用当前 `scheme` state（不强行补 `http`）；`onSave` 和 `onToggle` 提交时都拼完整 `scheme://host:port` 再 PUT；端口校验支持 IPv4/IPv6 主机与显式端口（不依赖 `URL.port` 对默认端口的归一化——可用正则或去掉默认端口替换前先记录原始 `:端口` 部分），允许合法默认端口 80/443；scheme 下拉/说明仅列后端支持的四种（去掉 `socks5h`/`socks4a`）。
- **验收**：`AuditPair` 保存 `socks5://127.0.0.1:1080` 后模拟前端回显再提交 → SQLite `proxyUrl` 仍为 `socks5://127.0.0.1:1080`；提交 `socks5h://...` 前端直接中文提示拦截不发请求；`http://host:80` 校验通过。Python/Rust GET `/settings/network` 对拍一致。

### T4-10（P2 / B+C 类）网络搜索切换服务商时若不重填 Key，后端把旧服务商 Key 配给新服务商
- **证据**：`rexhub-media/src/mcp_tools.rs` 与 Python `app/search/web_search_routes.py` 原先用 `next_key or prev_key` 不判断 provider 是否变化；实测先存 `serper`+`serper-secret-key`，再 PUT `provider='brave'` 不带 key → 落库 `provider='brave'` 且 key 仍为 `serper-secret-key`，后续把 Serper 凭据发给 Brave。
- **修复方案**（Rust 与 Python 参考同步）：
  - 判断 `provider != prev_provider`：当变更了 provider 时，不继承 `prev_key`（新 provider 需要 Key 而未提供非空新 Key 时返回 400 中文提示「请填写当前服务商的 API Key」——若 `searxng` 本身免 Key，按代码中 provider 列表区分，免 Key 的 provider 允许空 Key 且不继承旧 Key；若新 provider 自带免 Key 配置则同理）。
  - `baseUrl`：provider 变更且未显式传非空 `baseUrl` 时，回落新 provider 的默认地址（查代码中各 provider 默认 baseUrl 常量/函数；若原逻辑对空 baseUrl 有默认值处理则复用），不沿用上一服务商的自定义地址。
- **验收**：`AuditPair` 先存 serper+key 再 PUT brave 无 key → 返回 400 中文提示且库中配置未被改坏；PUT brave 带新 key → 落库新 key 不含旧 key；searxng 免 Key 正常保存。

### T4-07（P2 / 假配置）GitHub 加速镜像 `githubMirror` 只存不用
- **证据**：`NetworkPanel` 配置 `githubMirror` 写入 `network.json`，但 Rust 与 Python 的 `rewrite_github` 都没有实际业务调用方；而设置页「外观 → 图标库」拉取 GitHub raw 清单与图标资源（`icons.rs` 的 `github_raw` 相关 fetch）正是真实 GitHub 请求消费者。Python `network_store.py:182-190` 已有 `rewrite_github` 函数逻辑（`mirror` 非空且 URL host 属于 `GITHUB_HOSTS` 时返回 `f"{mirror}/{url}"`，否则原样返回）。
- **修复方案**（接通真实消费，不删配置）：
  - 在 Rust `network_store` 模块（查 `network_store.rs:106-131` 现有 `github_settings` 读取 `mirror` 的方法）提供 `pub fn rewrite_github_url(&self, url: &str) -> String`（或接收 mirror 字符串的纯函数，放 `network_store.rs` 或 `core::http` 均可，保持最小依赖）：先读 `github_mirror()` 的 mirror（与 `github_settings(core)["mirror"]` 同源），非空且 URL scheme 为 http/https 且 host 属于 Python `GITHUB_HOSTS` 同一集合时返回 `format!("{}/{}", mirror.trim_end_matches('/'), url)`，否则原样返回。
  - 在 Rust `icons.rs` 发起 GitHub 资源/清单请求处（`github_raw` 地址构建与请求发出前）应用该改写（内部 IP/本地测试 mock 地址因非 `GITHUB_HOSTS` 不会被改写——但注意 SA agent 图标测试用 `REXHUB_ICON_GITHUB_RAW` 环境变量指到 `127.0.0.1`，host 非 GitHub 所以不受影响；默认生产 URL `https://raw.githubusercontent.com/...` 属于 `GITHUB_HOSTS` 正常命中镜像）。Python 参考在对应图标 fetch 处同样接上已有的 `rewrite_github` 调用保持行为一致。
- **验收**：设置 `githubMirror` 后，图标库拉取 GitHub 文件经本地测试 mock 验证请求地址变为 `{mirror}/https://raw.githubusercontent.com/...`（mock 环境下临时将测试上游 host 纳入或用单测断言纯函数改写结果）；清空 mirror 后恢复直连。

### T4-11（P2 / B 类）普通用户可进入 115 面板「解压」页签并每 2 秒触发管理员接口 403 轮询
- **证据**：`P115Panel.tsx` 对非管理员开放「解压」tab，切到后 `useP115Panel.ts:748-796` 每 2s 调 `getP115ExtractConfig()`/`getP115ExtractStatus()`，而后端 `extract.rs:420,521`（与 Python `pan.py`）这两个接口要求 admin，普通用户持续 403。
- **修复方案**：前端在非管理员（从 `useAuth` 取 `isAdmin`）时隐藏「解压」页签入口（或仅 admin 才渲染/允许切换到 `extract` 视图，若已处于 extract 态在角色变化时切回 `overview`），并且 `useP115Panel` 的解压轮询 effect 增加 `isAdmin` 条件（非 admin 直接不启动定时器、不发配置/状态请求）。普通用户保留其本就有权限的概览与任务列表只读视图（后端允许 user 的接口不变）。
- **验收**：普通用户 token 登录打开更多 → 115 面板，不显示「解压」入口，无任何 `/pan/extract/*` 403 请求；管理员视图照常显示并轮询正常。

### T4-12（P2 / B 类）115「测试连接」用未落库草稿 Cookie 测通即展示已登录工作台（并写入面板缓存），后续业务仍用服务端旧 Cookie
- **证据**：`useP115Panel.ts:594-624` `onTest` 在 `r.ok` 时执行 `setConfigured(true); applyAuth(true); patchP115PanelCache({ configured: true })`，面板切工作台并隐藏登录卡（`configured && authOk`），但新 Cookie 未调 `putP115` 落库；工作台 `/pan/cloud` 用服务端旧 Cookie，且持久化缓存让重进面板仍误判已配置。
- **修复方案**：`onTest` 只报告验证结果本身：成功时 toast/消息提示「Cookie 可用，保存后生效」（附带容量信息用中文标点分隔，去掉 `' · '`），并把草稿 Cookie 验证返回的可用目录信息展示在登录/配置区；**不调用 `setConfigured(true)`/`applyAuth(true)`/`patchP115PanelCache({configured:true})` 解锁工作台**（若原本未配置则保持未配置状态直到 `onSave` 真正成功）。`onSave` 成功路径才写缓存并切换 `configured/authOk` 状态（核对 `onSave` 现有成功逻辑保持完整）。
- **验收**：未保存状态下输入新草稿 Cookie 点「测试连接」成功后，仍停留在配置/登录视图且提示保存后生效；点「保存」成功后才进入工作台。

### T4-08（P2 / A 类：短剧部分并入 T3-12 统一修）全局 HTTP 代理对短剧远端业务在 Rust 未生效
- **说明**：主控核实 AVDB、CloudSaver、P2P Search、MorePlay 客户端在 **Python 中同样显式 `trust_env=False` 不走代理**（Rust 与 Python 一致，不属于 Rust 回归，也不擅自把未经代理预期验证的内网采集服务强行送代理导致连不通）。**只有短剧远端聚合请求 Python 走 `network_store` 代理而 Rust 强制直连**（`shortdrama.rs:275` 注释），该部分已完整写入第 4 页 **T3-12** 修复方案（按 `proxyTargets` 作用范围与内网直连规则实现），在修第 4 页时统一完成，此处不重复改。
- **网络面板文案核对**：`NetworkPanel` 上代理作用范围的分业务勾选（`proxyTargets`）应与后端实际支持的 target key 对齐——修复 T3-12 时核对 `proxyTargets` 中 `shortdrama` 键名与 `NetworkPanel` 展示的作用范围项一致，若有 UI 列出但后端完全不消费的分业务 target 勾选框（如 AVDB/CS/P2P），则不展示无效勾选或修正文案使其与实际生效范围一致（UI 规则第 2 条与不开假配置原则）。

### T4-15（P2 / B 类）MorePlay 面板保存新服务地址后站源下拉框不重新拉取
- **证据**：`MoreplayPanel.tsx:46-57` 只在挂载 `useEffect` 调 `getMorePlaySites()`，`onSave`（:111-122）成功后未重新拉取；首次未配置时 `getMorePlaySites` 400 → `sites=[]` → 下拉框禁用，保存地址后依旧空/禁用直到重进面板。
- **修复方案**：在 `MoreplayPanel.tsx` `onSave` 保存成功分支里重新 `await getMorePlaySites()` 并 `setSites` 更新下拉选项（失败时保留面板提示但不置死下拉框，或清空旧 sites）；同时检查 `onTest` 成功后是否也应刷新（若地址已落库则同样刷新）。
- **验收**：初始无地址时下拉为空 → 输入 mock MorePlay 地址保存 → 无需重进面板，站源下拉立即出现 mock 返回的站点并可选择。

### T4-13（P3 / B 类）115 Cookie 输入框 `onBlur` 自动保存落库，并与点击「测试连接」并发抢跑
- **证据**：`P115LoginCard.tsx:133-139` Cookie 输入框 `onBlur` 只要非空就调 `onSave()`（带 `validate:true` 写库）；用户粘贴 Cookie 后点「测试连接」，mousedown 触发 input blur 先发起 PUT 保存，click 再发测试，用户没点保存也会把草稿 Cookie 写库替换线上 Cookie。
- **修复方案**：移除 Cookie 输入框的 `onBlur` 自动保存调用，Cookie 只由显式「保存」按钮落库（「测试连接」只调 `validate` 不写库——与 T4-12 语义一致）。扫码登录成功等已有明确落库路径不受影响。
- **验收**：粘贴新 Cookie 后点「测试连接」，mock fetch 只发出 `validate` 请求，未发出 `PUT /settings/p115` 保存请求；只有点「保存」才发 PUT。

### T4-14（P3 / B 类）115 扫码二维码累计过期 3 次后弹窗卡在「正在刷新…」配过期码
- **证据**：`useP115Panel.ts:465-498` 过期自动刷新逻辑：`expiredCount` 跨非连续过期累计不清零，达 3 次 `break` 时 `qrOpen` 仍 true、`qrSession` 为已过期码、`qrStatusLabel` 停在「正在刷新…」。
- **修复方案**：将过期计数改为「连续未成功获取新码的过期/失败次数」或在成功换发新二维码（`qr_start` 返回新码且未过期）时重置为 0；若连续失败达到上限退出自动刷新时，更新 `qrStatusLabel` 为明确终态文案（如「二维码已过期，点击刷新重试」）并保证弹窗内有可用的「刷新二维码」按钮与关闭按钮（弹窗标题右侧/关闭左侧布局按 memory 规则）。非连续过期换发成功后正常继续。
- **验收**：mock 第 1 次过期、第 2 次成功换发新码 → `expiredCount` 不累计误判；mock 连续过期达上限 → 状态文案变为明确可重试终态而非永久「正在刷新…」，点击刷新可重新获取新码。

### T4-16（P3 / B 类）外观面板在线图标库对普通用户开放添加/删除/恢复推荐控件（提交后 403 回滚）
- **修复方案**：`AppearancePanel.tsx:233-275,312-326` 从 `useAuth` 读取管理员标识，图标库的「添加」「删除」「恢复推荐」按钮对非管理员 `disabled={!isAdmin}`（或按现有面板惯例直接隐藏，优先 `disabled` 保持布局稳定且配合 Switch 一致的权限态），不让用户白填后报错回滚。只读预览/打开外链保持可用。
- **验收**：普通用户登录更多 → 外观，图标库不可编辑操作不触发 PUT 403；管理员正常可用。

### T4-18（P3 / B 类）115 六区目录无法清除恢复默认（选根目录写死「根目录」覆盖），子目录列表固定 100 条无分页
- **修复方案**：
  - `P115Overview.tsx:251-275` 片商六区目录项增加简洁「清除」操作（仅在该项已显式配置非默认目录时显示或可用），点击后将对应六区 target 目录配置清除（核对 `putP115` 提交 targets 时后端如何解析空/`null` 目录项——先读 Rust `settings_api.rs` PUT 解析与 `pan_targets.rs` `resolve` 对空 target 的回退规则：空 `folderCid`/`None` 是否回退到未配置的默认目录映射；若写空 CID 会导致落根目录而非回退默认，则按后端 targets 序列化删除该 key 的方式提交 `targets` 部分更新——确保后端 PUT targets 支持删除单项覆盖而不丢其他区配置，若现在是整表覆盖则前端提交完整 targets 副本但去掉该项 key，验证后端接受缺项并回落默认）。同时修正 `P115FolderBrowser.tsx` 选根目录时不再把 `folderName='根目录'` 当普通命名目标写死（按根目录 CID='0' 的语义正确保存）。
  - `list_folders` 分页：后端 `settings_api.rs:297-298`（Python 路由如有同限制则同步）支持 `offset`/`limit` 查询参数（默认 `offset=0, limit=100` 兼容旧契约，或 `all=1`），更简单且体验好的做法：目录选择器需要一次性浏览全部子目录时，后端在响应中包含 `hasMore`（依据返回条数是否达到 `limit` 且 115 返回的 `count` 更大判断），前端 `P115FolderBrowser` 在底部显示「加载更多」按钮追加下一页目录（去重按目录 id），直到没有更多。遵守 115 风控：仅用户点击「加载更多」或翻页时才发请求，不自动并发刷分页。
- **验收**：`AuditPair` mock 115 文件夹接口验证 `offset` 参数透传；超过 100 个目录的 mock 下点「加载更多」能选到第 101 个目录；六区目录「清除」后该项回到默认目录解析。

### T4-19（P3 / UI 规则 1）「更多」页与 115 面板文案去除「·」中点分隔符
- **范围**（含后端返回给 UI 拼接的 label 若有，优先改前端展示）：`SettingsScreen.tsx:100,132,150,159,168,177,192`；`UserManagePanel.tsx`（多处）；`AvdbPanel.tsx:142`；`MoviePilotPanel.tsx:143`；`MoreplayPanel.tsx:93,175`；`CloudSaverPanel.tsx:135`；`ShortDramaPanel.tsx:57,121`；`NetworkPanel.tsx:190,229`（若改文案）；`PostgresDbPanel.tsx:391`；`DbDataBackupSection.tsx:227,242`；`p115/` 下 `format.ts`/`useP115Panel.ts`（含 `onTest` message 拼接）/`P115Overview.tsx`/`P115ExtractTab.tsx`/`P115TasksTab.tsx`/`P115FlowTab.tsx` 等。
- **修复方案**：将文案中的 `' · '` 替换为符合语义的分隔：并列属性用顿号「、」或空格（短标签如状态+名称），完整短句用「，」或「；」，不要用连字符 `-` 或花哨符号；若为 `<span>` 分隔项可用 CSS `margin-left` 留白分隔替代字符。
- **验收**：grep 设置面板相关 TSX 文案字符串中无 `' · '` 拼接。

### T4-20（P3 / UI 规则 2）清理「更多」页多余解释性说明段落（保留必要功能标签与 placeholder）
- **范围与取舍**：规则第 2 条针对多余解释小字，但**不能粗暴删掉必要的用户操作指引导致功能不可理解**（例如 115 解压流程弹窗）。处理分级：
  - 直接删除的冗余说明：`MoreplayPanel.tsx:291-293`、`ShortDramaPanel.tsx:176-178`（重复解释控件用途的 `app-hint`）、`AppearancePanel.tsx:330,355-356` 纯重复性说明、`UserManagePanel` 各 `AppFootnote` 与表单无关的长解释（保留错误/权限不足提示！）、`P115TasksTab.tsx:247`/`DbDataBackupSection.tsx:250`/`ResourceDbPanel.tsx:22`/`BitmagnetDbPanel.tsx:20` 的非功能性啰嗦 footnote（保留「密码只保存在本地」等安全关键短提示时可压缩为短标签或按 UI 规则精简）。
  - `P115ExtractTab.tsx:339-341` 长串密码规则说明 → 精简为密码框 placeholder 或一句话内标签；`P115FlowTab.tsx` 整屏规则弹窗（约 150 行说明且部分与 Rust 并发行为矛盾）→ **修正与 T4-04 修复后真实并发行为一致的事实描述**，压缩为极简的步骤标题/列表（去掉大段解释段落，保留简洁「云端 / 本地」两通道状态与入口说明），删除其中的「·」与矛盾描述。若该弹窗是纯静态说明入口且页面其他位置已足够清晰，可保留精简后的弹窗而不直接删功能入口。
- **验收**：面板首屏无解释性段落堆砌；截图复核各设置面板干净清晰、表单标签完整。

### T4-21（P3 / UI 样式规则）`02-settings.css` / `03-push-115.css` / `10-auth.css` 样式合规整改
- **问题**：上述文件存在大量硬编码 hex（如 `#0071e3`/`#007aff` 蓝色变体，违 Radix 色板）、<12px 字号（9.5~11.5px）、单页 >10 种字号档、1px 描边、0.16~0.18s 非 250ms ease-out 过渡、115 任务卡左边缘彩色条、`AuthScreen.tsx:20` `PUSH_MS=360` 与 CSS `0.36s`/`0.75s` 动画。
- **修复方案**（保守可验证，不大改布局尺寸骨架）：
  - 颜色：把强调蓝/状态色等替换为项目现有 Radix 语义 CSS 变量（先读 `styles/01-base.css`/`globals.css` 里项目已定义的 Radix 变量命名，如 `--accent-9`、`--blue-9`、`--gray-a3` 等，复用项目既有变量而非新造一套）。
  - 字号：所有 `<12px` 字号提升到 `12px`；收敛字号种类到 4 档（建议 `12px`（辅助/meta/角标）、`14px`（正文/控件标签）、`16px`（面板小节标题/输入强调）、`20px` 或 `22px` 一档作大标题，具体以现有 Radix/项目主字号为基准把 `10/10.5/11/11.5`→`12`，`12.5/13/13.5`→就近归并到 `14`，`15`→`14` 或 `16`，`17/18`→`16`，`19/20/22`→统一一个标题档），用字重区分层级。改动集中在 class 选择器 font-size 声明，不动卡片固定宽高布局（若固定 height 因 12px 挤压文字则同步微调为 min-height 或 auto padding）。
  - 边框与圆角阴影：纯装饰描边 `1px` → `0.5px`（不用于强调选中态的 1px 高亮环若属于交互态可保留或改 box-shadow 克制表达）；去掉「卡片左边缘一条彩色线」（115 任务卡左边框彩色条），改用状态文字颜色或小型标签表达状态（Radix 色板）；阴影收敛为现有统一表面阴影。
  - 动画：`transition` 与 `animation` 时长非必要动画直接去掉（hover 色过渡可保留 `0.25s ease-out` 或按规则静态），`AuthScreen.tsx` `PUSH_MS` 与对应 CSS 同步改为 `250`/`250ms ease-out`，去掉 `0.75s` 慢弹动画（改为 250ms ease-out 或移除）。
- **验收**：浏览器逐面板截图核验（账号/权限、外观、115 各 tab、各连接设置、DB 备份、登录页），无文字溢出/重叠/被裁切，无左侧色条，字号均 ≥12px；`npx tsc --noEmit` 通过。

### Tab 4 豁免/不改动说明（与附录 A 同步）
- `T4-06`（FlareSolverr 地址与开关无业务消费）：用户明确硬约束「不引入 Playwright/FlareSolverr 重型浏览器，FlareSolverr 只保留原配置/测试兜底接口语义」，**保留现有配置与 ping/test 接口不动**。
- `T4-08` 中 AVDB/CloudSaver/P2P/MorePlay 不走全局代理：与 Python 完全一致，不改这些客户端网络路径（短剧部分在 T3-12 修）。
- `T4-22`（导入同 slug 预设覆盖同名预设）：SillyTavern 预设导入同名覆盖属参考设计，保持后端 ID 稳定（避免 activeId 失效）；多选导入结果提示已汇总导入数即可，不强制改唯一 ID。
- `T4-23`（图标库允许非 GitHub http(s) 地址）：图标库后端本支持自定义 JSON 清单/地址，`PUT /settings/tmdb` 普通用户可写亦与 Python 一致，无明确业务错误，**不改校验规则**（仅修 `T4-16` 的 UI 写权限展示一致性）。

---

## 附录 A：已核实排除 / 不在本轮修改项汇总

1. `T3-30`（跨源 `NEXT_PUBLIC_API_BASE` 缺 credentials）：已读 `src/lib/api/client.ts:58`，`apiFetch` 已全局设置 `credentials: 'include'`，**排除，不改**。
2. `T2-06`（`classify.rs` `include_str!` 内嵌 maps）：静态映射数据集构建期固化，保证 Rust 二进制独立一致部署，Next 侧同样构建期 `sync-maps.mjs` 同步，**非缺陷，不改**。
3. `T2-08`（Python AVDB 裸数组 500）：Rust 已正常容错且优于 Python，**Rust 生产代码不改**。
4. `T3-18`（`endpoints.method` 字段未用于 POST）：核实 Python `shortdrama.py` `_raw_endpoint` 同样只解析 `method` 而全文件无任何消费处，两侧协议均只实现 GET。无上游插件 POST 规范依据时不擅自发明 POST 请求契约（避免假实现/破坏现有插件），**本轮不改请求方法**；如后续提供插件 POST 协议规范再单独立项。
5. `T2-13`（实体作品列表 `category='0'` 与演员跳转怀疑项）：`MakersScreen.tsx:703` 已存在 `actor-detail` 跳转，`type=0` 在 AVDB/JAVDB 协议中常代表默认分类/全部，缺乏真实上游证据前盲改 `category` 风险大于收益，**列为观察项，不改代码**。

---

## 附录 B：执行与回填台账

修复严格按第 1 页 → 第 2 页 → 第 3 页 → 第 4 页 → 第 5 页顺序执行，每页内按节内条目顺序执行。每页完成后运行对应验证并回填「状态 / 实测结果」列。

| 阶段 | 范围 | 主要验证门禁 | 状态 | 实测结果摘要 |
| --- | --- | --- | --- | --- |
| P-搜索 | 第 1 页 T0-01 ~ T0-18 | `cargo test -p rexhub-search -p rexhub-pan`、`rich_diff_search.py`、契约差分、`npx tsc --noEmit` | 已修复并复验（8020 已换含此页修复的新二进制） | 后端 clippy 0 告警、86 项相关 crate 测试全过；`rich_diff_search` 275 例 0 差异；契约差分 0 未分类差异；红绿脚本 T0-01/03 全 PASS；前端 tsc 0 错误、Node 验证 14/14 PASS。备注：实测期间 NAS PG 因 shared_buffers 仅 128MB 冷缓存下对 `article_links` 选全表 Hash Join 致 Python/Rust browse 同时触发 8s statement timeout（Python `browse.py` 未改动，两侧一致超时，非本轮代码回归）。 |
| P-影视 | 第 2 页 T1-01 ~ T1-14 | `cargo test -p rexhub-media`、`rich_diff_media.py`、流代理并发 Range 回归、`npx tsc --noEmit` | 已修复并复验（8020 已换含第 2 页修复的新二进制） | media 19 项单测全过（新增 4 个聚焦测试 + MorePlay 季标签单测；修复了回退原源结果写详情缓存导致 128s 内不重试 TMDB 的附带问题）；`rich_diff_media` 359 例 0 差异；clippy `-D warnings` 0 告警；stream-proxy m3u8 支持清单分片/密钥 URI 重写与完整 200 返回、MP4 Range 32/32 并发全过；前端 tsc 0 错误、Node 验证全 PASS（`verify_fe_p2`/`verify_fe_p1`/`verify_fe_fixes` 共 0 失败）、eslint 0 告警；CSS 字号收敛为 12/14/16/32px 四档。注 T1-05 仅对带显式 `第N季` 标签的分组做季区分，纯 `第N集` 无标签分组保留原回退以防误伤单季列表。 |
| P-片商 | 第 3 页 T2-01 ~ T2-UI | `cargo test -p rexhub-pan -p rexhub-search`、clippy、`npx tsc --noEmit`、Chrome 浏览器片商与板块实测 | 已修复并复验（8020 已更新） | T2-01 注入 `forum.sehuatang.regionByKey` map 调 `classify_maker_kind_with_board_map`（新增单测覆盖 MDL-001 跨区消歧）；T2-02 经核实 Rust 非关键词 `picked_limit` 本就与 Python 相同（`.max(2000)` 只在关键词 like 分支且与 Python 一致），补了 browse 超时中文 detail（Py/Rs 同步「浏览查询超时，请稍后重试或缩小范围」，不在 NAS PG 做 DDL）；T2-03 板块列表补 `.sht-section`/`.sht-section__label`/`.sht-section__count`；T2-05 合并 `main` 基本组为单行多选（去重复两行干扰，实测页面只有一行合并资源标签）；T2-07 最近浏览高亮态 + `staleTime:0`/refetchOnMount 立即刷新；T2-UI 去全部「·」与字号 <12px 修正/蓝色 hex 换 `--brand`/0.5px 描边。pan 16 测试、search 51 测试全过，clippy 0 告警，tsc/eslint 通过，Chrome 实测片商「日榜 有码」等无中点、合并单行标签正常、零 console error/零失败请求。注：T2-09 因前端 `resources.tsx` 已传 `makerHint` 且番号/标题已够分类，不做猜测性映射改动（T2-09 关闭）。 |
| P-短剧 | 第 4 页 T3-01 ~ T3-29 | `cargo test -p rexhub-media`、`rich_diff_media.py`、契约差分（鉴权顺序）、`npx tsc --noEmit`、浏览器短剧列表与播放页交互 | 已修复并复验（8020 已更新） | T3-01 `sd_client` 流式模式独立 reqwest client 只设 10s 连接超时与读空闲超时（无整请求总超时，API JSON 保留总超时）；T3-02/03 `DramaVideo` 去 `Range: bytes=0-1` 探测、探测失败交 hls.js 不盲落原生 video、NETWORK_ERROR 退避重试 3 次/MEDIA_ERROR recover 2 次后给「重试」按钮（后端 HLS 清单去 Range 固定 200 完整返回）；T3-04 前后端 `routeId` 消歧并用于 React key、跳转与请求；T3-07 `endpoint` 空 `{}` 回退默认端点；T3-09 空 id 剧集前后端过滤；T3-10 `py_int` 对齐 Python `int()`；T3-11 `probe_stream_kind` 累计读取 JSON/嗅探块；T3-12 短剧出站代理按 `proxyTargets.shortdrama` 且内网 RFC1918 直连；T3-13 `service_media`/settings base 回退 `url`；T3-14 榜单 `rank.filters` chips 接入 `fetchDramaRank` `filter` 参数并重置分页；T3-15 `seasons.length>1` 按季 id 切换剧集数据（不造假后端参数）；T3-16/17 搜索 AbortController + seq 代次防旧分页覆盖、URL `q` replace 同步与 `initialQuery` 响应、同词「重试」强制重发、「清空」不受 loading 禁用；T3-19 `base_url`/`baseUrl` 双键；T3-20 legacy 全局搜索跳过空源继续尝试后续源（Py/Rs 同步）；T3-22 catalog/search/rank query 422 先于 401（与 FastAPI `Query` 声明顺序一致）；T3-24 `nextPage` 接入缓存与分页（兼容 legacy `nextPage=0` 回退 `page+1`）；T3-25 站点刷新事件同步清列表/分页缓存；T3-26 文案去「·」、SVG 最小消毒（T3-28）、`09-drama.css` 字号收敛 4 档 `{12,14,16,18}`/0.5px 描边/去蓝色与粉色 hex 渐变/`250ms ease-out`。验证：media 20 测试全过（含修复 MorePlay 连接池合并导致并发 token 串行化的根因：`moreplay_client` 设 `pool_max_idle_per_host(0)`，消除 120ms 慢流阻塞 10ms 快流的随机失败）；`rich_diff_media` 359 例 0 非白名单差异；契约差分 0 未分类差异；clippy/tsc/eslint 0 错误；纯函数断言全 PASS；Chrome 实测 Hub（7+4 源无「·」、零报错）、红果片单、搜索（URL 带 `q`、清空按钮可用）、详情 210 集并真实起播成功、Tab 重选回 Hub URL 为 `#drama`，截图逐屏核对正常。核实不改记录：T3-05 的 `sub` 白名单限 `<hub_base>/api/` 是 `rexhub-text` 与 Python `_validate_sub` 一致的防 SSRF/开放代理边界，不放宽；T3-06 legacy m3u8 清单不重写与 Python 参考一致；T3-08 `hub_detail` 已核对原本实现 Python 非数组 `episodes` 回退 `routes`/空 id 过滤/标题与序号回退/`disabled`（T3-08 原证据为误读）；T3-21 `test_h` 健康判定 `!is_object || ok==false` 已与 Python 一致；T3-29 `useTabUrlSync` 已通过 `navReplace` 同步 Hub URL（Chrome 实测返回 `#drama` 符合预期）。 |
| P-更多 | 第 5 页 T4-04、T4-09、T4-05、T4-10、T4-07、T4-11、T4-12、T4-08(短剧随T3-12)、T4-15、T4-13、T4-14、T4-16、T4-18、T4-19~21 | `cargo test -p rexhub-system -p rexhub-auth -p rexhub-pan -p rexhub-search`、`rich_diff_sysauth.py`、`npx tsc --noEmit`、浏览器更多各面板读写回显与权限测试 | 已修复并复验（8020 已更新） | T4-04 解压 `run_queue` 改为 `tokio::join!(cloud_loop, local_loop)` + `watch` `cloud_done`，`pick_lane_item` 严格对齐 Python `_next_item_locked`（本 lane running→queued→到期 waiting），云端每轮一步 defer 让出、交接 local 不内联、无云端待办时退出并唤醒本地收尾，新增并发单测（47s 慢本地下载未完时云端任务 1s 内完成）；T4-09 CS 测试显式非法 `baseUrl` 返回中文 `{ok:false}` 不再回退旧地址（Py/Rs 同步）+ 前端 URL 与 8–180s 预检；T4-05 `network_public` 增 `proxyScheme`（Py/Rs），前端协议下拉（http/https/socks4/socks5）+ `parseAddr` 直接解析端口不丢 `:80`、拦截 `socks5h/socks4a`；T4-10 web search 切 provider 不继承旧 Key（需 Key 未给新 Key 返回 400 中文且不改库）与默认 `baseUrl`（Py/Rs）；T4-07 `rewrite_github_url` 接通图标缩略图与 asset 拉取（Py/Rs，非 GitHub 域名不改写，含单测）；T4-11 非管理员隐藏 115 解压 tab 且不启动 403 轮询；T4-12 测试连接成功仅提示「Cookie 可用，保存后生效」不解锁工作台；T4-08 前端无 `proxyTargets` 勾选 UI、短剧 target 键 `shortdrama` 一致；T4-15 MorePlay 保存后重拉站源下拉；T4-13 去 Cookie `onBlur` 自动保存并补显式「保存」按钮（原来唯一落库路径就是 onBlur）；T4-14 换码成功重置连续过期计数 + 10 次总量风控上限 + 终态「刷新二维码重试」文案；T4-16 外观图标库非管理员禁用添加/删除/恢复推荐；T4-18 六区目录「清除」按后端既有的空值删除语义回默认 `maker` 目录，目录列表 `offset`/`hasMore`（Py/Rs 同步）与「加载更多」（仅点击时请求、去重、代次防竞态），根目录保存 `cid='0'` 不写死「根目录」名称；T4-19/20 更多与 115 全部去「·」、精简冗余 footnote/hint、重写 `P115FlowTab` 为与双通道并发一致的极简流程卡；T4-21 `02-settings.css`/`03-push-115.css`/`10-auth.css` 字号各收敛 4 档、蓝 hex 换 `var(--brand)`、0.5px 描边、250ms ease-out、去 `.p115-task::before` 左色条，`AuthScreen` `PUSH_MS`/`gateActions` 同步 250ms。验证：Rust 4 crate 单测 91 项全过、clippy 0 告警；`rich_diff_sysauth` 410 对 0 差异、`rich_diff_search` 275 例 0 差异、`mcp_diff` 23 项 0 差异、契约差分 0 未分类差异；隔离对拍 `/tmp/verify_t4_backend.py` 26 项断言在 Python 与 Rust 上全部通过且结果一致；前端 `tsc --noEmit` 0 错误、`parseAddr` 10/10 断言通过；Chrome 实测管理员/普通用户设置面板零 console error、零失败请求，非管理员无解压 tab/零 403、图标库全禁用，逐张截图核对排版清晰无截断。 |
| 最终门禁 | 全工作区 + 本机运行态 | `cargo fmt --all -- --check`、clippy `-D warnings` 零告警、`cargo test --workspace`、release 构建、MCP/HTTP/PG 回归、必要时更新本机 8020 Rust 二进制并验证 | 已完成并复验（8020 已切至最终 release 二进制） | `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 退出码 0；`cargo test --workspace --locked --offline` 退出码 0（37 个套件共 **229 项测试全过，0 失败**）；`cargo build --release -p rexhub-server --locked --offline` 退出码 0；Python 参考 `unittest discover` 40/40 OK。差分回归（均针对本轮最终代码/二进制）：`rich_diff_search` 275 例 0 差异、`rich_diff_ai` 45 项 0 差异、`rich_diff_media` 359 例 0 非白名单差异、`rich_diff_sysauth` 410 对 0 非白名单差异、`run_contract_diff` 0 未分类差异（2 条既定白名单）、`mcp_diff` 23 项 0 差异。本机 8020 已切换为最终 release `/tmp/rexhub-target-core/release/rexhub-server`（`/health` 200），Next 3020（PID 未动）反代 `/api/auth/status` 200；Chrome 实测 5 个 Tab 依次激活正常、零 pageerror/console.error/HTTP≥400 响应；管理员/普通用户双角色权限与图标库、预设 mock 路由交互断言全部通过。备注：`npx tsc --noEmit` 0 错误；本轮涉及目录（settings/drama/auth/drama CSS）eslint 0 告警，全仓 `eslint src/` 仅剩 `src/features/home/ResourceDetailBody.tsx:331` 存量 effect 内 setState 告警（非本轮触碰 hunk，未扩大改动范围处理）。全程未 commit、未 push、未发版、未部署 NAS；临时测试 session 与临时普通用户均已清理（残留 `qa_tmp_%` 用户为 0）。 |

---

## 第二轮追加：搜索 / 影视 / 片商 三 Tab 深度复审 · 115 转存一致性

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R2-01 | P1 / A 类（Rust 差于 Python） | `server/rust/crates/rexhub-pan/src/pan_api.rs` `run_poll_then_rename` | 原条件 `status = num_i64(...).unwrap_or(-99)` 后 `status < 0` 判终态：status 缺失/非数字被当失败提前 `pending.remove` 进入改名。Python `app/p115/polling.py::is_task_done/is_task_failed` 中缺失 status `is_task_done` 为 not done、`is_task_failed` 用 `int(status or 0)=0` 为 not failed | 新增 `is_task_done` / `is_task_failed`（+ `offline_status_int`），与 Python 逐义对齐（status==2 含字面 "2"、percentDone/percent_done >= 100、`int(status or 0) < 0`），轮询改用 `is_task_done(&t) || is_task_failed(&t)`；新增单测 `offline_task_done_failed_match_python_polling` | 已修复并验证（cargo test rexhub-pan 18 项全过、clippy -D warnings 0 告警、release 已重启 8020） |
| R2-02 | P1 / B 类 | `server/web/src/lib/p115SaveClient.ts` | 分批汇总用 `批次长度 - failed.length` 推成功数：`/pan/share` 按 host/shareCode 去重（重复静默 continue 不计 failed）、`/pan/offline` 过滤非法链接（不计 failed），会高估成功数 | 优先取响应数字字段：share 用 `data.received`、offline 用 `data.added`（`typeof === "number"` 才用），缺失才回退旧表达式；Envelope data 类型补 `received?: number; tagged?: number;` | 已修复并验证（tsc 0 错误、eslint 0 告警） |

其余 115 转存链路（pan_targets、classify、share/offline/add/rename/naming、`public_result_clean` 字段保留、前端 source 传递）已逐项与 Python 参考实现比对，无差异，无需改动。

### 追加：115 账号卡片状态缓存

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R3-01 | P1 / B 类 | `server/web/src/features/settings/p115/useP115Panel.ts`、`p115/P115Overview.tsx`、`settings/p115PanelCache.ts` | 每次进入 115 面板都重新 `GET /api/pan/account`（触发 115 上游 space_info/user_info 拉取头像与 VIP）；account 无缓存初值为 null 时 `p115-account__name` 落回 `hint`（cookieHint = UID 数字串），进入页面先显示一串编号 | `P115PanelSnapshot` 增 `account: Pan115Account | null` 并随面板缓存存取；state 初值读缓存；`loadAccount` 回写缓存；`applyStatusAuth` 仅 account 缺失或显式 `reloadAccount` 时才拉，刷新按钮传 `{ reloadAccount: true }`；改 Cookie/扫码换号/登录失效时清空 account；名字兜底改为「115 账号」、头像兜底「115」 | 已修复并 Playwright 实测：首次进入 early name=115 账号 → later poilly（1 次 /api/pan/account）；返回再进入 early name 直接 poilly 且 0 次请求；点刷新 1 次请求；console error 0 |

---

## 第三轮追加：搜索 / 影视 / 片商 三组转存目录与密码重命名复核

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R4-01 | P0 / B 类（前轮 T0-14 方向错误回归） | `server/web/src/features/home/P115PastePanel.tsx:66-67` | T0-14 把粘贴转存面板 `source` 改成 `'search'`，导致设置里「转存」目录（`paste`）变成死配置，违反 memory「转存入口、板块入口分别使用独立配置目录，不得混用」：用户给「转存」配独立目录后粘贴转存不会落该目录。原 HEAD 的展示/提交不一致应改提交为 `paste`，而非把展示改 `search` | `source` 改回 `'paste'`，`folderFor(data,'paste')` 展示目录与 `runP115Save({source})` 提交同值；`search` 仍走 `search`、板块仍走 `boards` | 已修复；tsc/eslint 通过 |
| R4-02 | 复核 | `rexhub-text/pan_targets.rs` ≡ `pan_targets.py`；`classify.rs` ≡ `classify.py`；`rename_after_save.rs` ≡ `rename_after_save.py`；`naming.py` 正则/`password_labelled_name`/`tagged_received_name` ≡ `util.rs` | 逐条比对 source 归一、`paste/boards` 回退 `search`、`movie/tv` 回退 `media`、`maker` 六区回退 `maker`、密码改名前缀/后缀规则（170/180 截断、`.partN` multipart、已有密码标记防重）、轮询后改名收集；均一致 | 无需改动。`pan_targets_contract_vectors` 单测通过（1 passed） | 已核 |

---

## 第四轮追加：115 解压（P115ExtractTab）实现深度复核

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R5-01 | P1 / A 类（Rust 差于 Python） | `server/rust/crates/rexhub-pan/src/extract.rs:789`；Python `server/api/app/p115/extract_worker.py:492-498` | `phase == "verify"` 重新领取任务时 Rust 固定传 `"complete"`，未读 defer 时写入的 `verifyReason`。后果：`cloud_verify` 的 `out_size <= 0 && reason == "timeout"` 分支是「115 仍显示解压中，不能当密码错，改走本地兜底」的唯一保险；丢 reason 后会走 `retry_with_next_password` 逐个消耗候选密码，最终 `failed`「云端未产生解压产物，候选密码已全部失败，跳过（不转本地）」，本地兜底失效；timeout/stalled 的文案也会误显示「进度已到 100%」 | 新增 `verify_reason_of(item)` 读取 `verifyReason`（空回退 `complete`），verify 分支用它传 `cloud_verify`；补单测 `verify_reason_reads_deferred_reason` | 已修复并验证（rexhub-pan 19 项测试全过，clippy -D warnings 0，release 已重启 8020 /health 200） |
| R5-02 | P2 / A 类（Rust 差于 Python） | `server/rust/crates/rexhub-pan/src/extract.rs` `cloud_extract_step` 进度查询成功分支；Python `extract_worker.py:748` `_set_item(item_id, readyTries=0)` | Rust 仅在函数底部某分支写 `readyTries=0`，`prog.ok` 通过后未重置。一次进度查询失败抬高 readyTries 后，后续查询成功也不清零，下次失败用旧计数 +1，提前耗尽 `CLOUD_READY_MAX_TRIES` 进 timeout，Python 成功一次即清零 | `prog.ok` 校验通过后补 `patch_item({"readyTries":0})` | 已修复并验证（cargo test 19 项全过 + clippy 0） |
| R5-03 | P3 / 前端展示 | `server/web/src/features/settings/p115/P115ExtractTab.tsx:213-215` | 扫描完成且目录无压缩包时 `extractPreview=[]` 为 truthy：列表区已显示「目录下没有可解压的压缩包」，头部计数却落「未扫描」，自相矛盾（与用户截图一致） | 计数三元链尾增一层 `extractPreview ? '无待解压压缩包' : '未扫描'` | 已修复；tsc/eslint 通过 |

复核一致项（无需改动）：时长/阈值常量（CLOUD_READY_BACKOFF_S、CLOUD_READY_MAX_TRIES、CLOUD_EXTRACT_DEADLINE_S、CLOUD_STALL_LIMIT_S、SIZE_TOLERANCE、CLOUD_MAX_ARCHIVE_BYTES 与 Python 对齐）；candidate_passwords 顺序与大小写去重；build_items/scan/preview/start/stop/状态持久化与重启恢复（running→queued 重置）；cloud_prepare_step/cloud_extract_step/cloud_verify 的分支与退避；local_fallback 下载/本地解压/上传/核验/清理；双通道调度（`tokio::join!(cloud_loop, local_loop)` + watch cloud_done / pick_lane_item）无丢失唤醒。

### 追加：115 片商六区目录「清除」按钮把整行挤变形

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R5-04 | P1 / 前端布局 | `server/web/src/features/settings/p115/P115Overview.tsx:47-52`；`server/web/src/app/styles/02-settings.css:1036-1048` | 六区行新增的「清除」复用 `.settings-text-link`（全局 `display:block; width:100%`），p115 覆盖规则只改了 margin/padding，且 inline 只设了 flexShrink:0。Chrome 实测：`settings-nav` 被压到 26px 宽（标题全被挤没），「清除」宽 396px 溢出整行（用户截图选中两条即此态） | 改挂 `settings-text-link p115-clear-link` 专用类：`display:inline-flex; align-items:center; align-self:center; width:auto; flex-shrink:0; min-height:26px; margin:0 8px 0 0; padding:0 4px; font-size:12px; white-space:nowrap`，移除原 inline style。（首版漏了 `align-self:center` 与右间距：仍继承 `.p115-console .settings-text-link` 的 align-self:flex-start 顶对齐、右贴边框，用户二次截图仍乱，已补） | 已修复；Chrome 566 宽实测 nav 484.2px、clear 31.8×26px 与 nav 垂直居中且右侧留 8px，行宽 532px 不溢出；tsc/eslint 通过 |

### 追加 2：115 源目录行补齐「清除」并与「更改」统一按钮样式

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R5-05 | P2 / 前端功能 | `server/web/src/features/settings/p115/P115Overview.tsx:258-274`；`server/web/src/features/settings/p115/useP115Panel.ts:619-622,1000-1002` | 搜索/转存/板块/影视/电影/电视剧/片商 7 个顶层目录行只有「更改」没有「清除」，仅六区子类有清除（用户点选 影视/板块/片商 行） | 新增 `onClearTarget(key)`：`{...targets,[key]:emptyTargets()[key]}` 经 onSave 提交；顶层组所有 SourceRow 在 `hasTarget`（folderCid!=='0'||folderName）时传 onClear | 已修复；Chrome 实测 7 顶层 + 6 六区共 13 个清除按钮 |
| R5-06 | P2 / 前端样式 | `server/web/src/features/settings/p115/P115Overview.tsx:47-52`；`server/web/src/app/styles/02-settings.css:1036-1040` | 「更改」是 `.settings-inline-action` 蓝胶囊(43.8×32, padding 0 10, radius999, fs12)，「清除」是 `.settings-text-link` 纯文字，两者不同款 | 清除按钮改 `className="settings-inline-action p115-clear-link"`，CSS 只留 `flex-shrink:0;margin:0 8px 0 0`；Chrome computed style 逐项与「更改」一致 | 已修复；566 宽 nav 472.2px 不溢出；tsc/eslint 通过 |

### 追加 3：115 任务列表项样式美化

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R5-07 | P1 / 前端样式 | `server/web/src/app/styles/02-settings.css:1659-1690` | `.p115-task` 缺 `display:flex`，Chrome 实测 display:list-item、高 124.7px：mark/body/chip/del 四个子块全部竖排、chip 和删除按钮被挤到正文下面（用户截图那条 li） | 加 `display:flex; align-items:center; gap:12px; min-height:56px`，body 改 flex 列；按 tone 加 3px 左色条（R5-09 已按用户要求移除） | 已修复；实测单条 63.7px 高、mark(30)→body(340.5)→chip(65.5)→del(32) 单行对齐；tsc/eslint 通过 |
| R5-08 | P2 / 前端图标 | `server/web/src/features/settings/p115/P115TasksTab.tsx:3-8, 187-189`；`02-settings.css:1696-1707` | 任务状态 mark 用 CircleAlert/CheckCircle2 等状态图标，用户要求改用仓库已有的标准网盘黄色文件夹图标 | 去掉状态 Lucide 图标，mark 内改 `<span className="file-type-icon" data-icon="folder" />`（复用 `public/file-type-icon/file-folder.svg`），mark 背景置透明、图标显示 block | 已修复；Chrome 实测 18×18 的 file-folder.svg 正常加载，任务行仍 63.7px 单行对齐；tsc/eslint 通过 |
| R5-09 | P2 / 前端样式 | `server/web/src/app/styles/02-settings.css:1659-1690` | 用户要求：删掉任务项 span 前面按 tone 的 3px 颜色竖条；黄色文件夹图标放大一倍 | 删除 4 条 `p115-task--*` 的 border-left 规则（保留原 0.5px 统一细边框）；`.p115-task__mark` 30→36px，`.p115-task__mark .file-type-icon` 18→36px | 已修复；Chrome 实测 borderLeft 1px 统一色、mark/icon 均 36×36、行高 63.7px 不变；tsc/eslint 通过 |
| R5-10 | P2 / 前端样式 | `server/web/src/app/styles/03-push-115.css:525-544` | 任务筛选按钮「已完成 134」文字与数字视觉上不垂直居中：按钮 line-height 21px、数字 span line-height 18px 且为普通 block | 按钮加 `line-height:1`，`.p115-tasks-filter__n` 改 `display:inline-flex; align-items:center; line-height:1` | 已修复；Chrome 实测按钮中心 200px，数字 span 194→206 中心 200，与文字行盒同中心 |

---

## 第 6 轮：第二轮全量深审（此前未覆盖的横切面）

> 触发：用户要求「再进行一遍深度审核，排查遗漏」。本轮不重复第 1–5 轮与追加 1–3 已修项，专查此前未覆盖的横切面：auth/session 全链路、rexhub-core（http/ssrf/rate_limit/auth）、rexhub-server 装配、MCP transport、前端 shell/导航/PWA（sw/manifest/next.config）、DB 设置与备份 zip 导入、部署配置。
> 审计方式：逐文件通读 + 全量 `cargo test --workspace --no-fail-fast` + `cargo clippy --workspace --all-targets -- -D warnings` 基线。

| 编号 | 级别 | 位置 | 问题（证据） | 修复 | 状态 |
| --- | --- | --- | --- | --- | --- |
| R6-01 | P1 / 测试基线 | `server/rust/crates/rexhub-text/tests/data/keywords_pack_vectors.json` | 第一轮 T0 给 `keywords.rs` 的 article 关联 SQL 补了 `al.forum_id = a.forum_id`（Python `search/keywords.py` 同步补了），但 golden 向量仍是旧 SQL：`cargo test --workspace --no-fail-fast` → `keywords_python_vectors FAILED`（sql #3 期望无 forum_id）。上一轮门禁漏跑此测试 | 向量文件 22 处 `ON al.tid = a.tid` 统一补成 `ON al.forum_id = a.forum_id AND al.tid = a.tid`（与现 Python 输出一致）；`cargo test -p rexhub-text --test golden_keywords_pack` 3/3 通过 | 已修复 |
| R6-02 | P2 / 测试稳定性 | `server/rust/crates/rexhub-media/src/tests.rs:1851-1873` | `rich_regression_moreplay_completion_order_empty_label_and_catalog_404_json` 偶发失败（连跑 15 次失败 4 次）：断言「fast line 必须第一」。mock 用 `std::thread::sleep` 阻塞 tokio worker，且同 host 请求可能复用同一条 HTTP/1.1 连接，完成顺序受调度影响 | 断言改为顺序无关：两条 site 行都在、名字集合 == {"", "网盘A"}、title == 「测试剧 · {name}」、第 3 行 done 不变；聚合接口同样按集合断言。修后连跑 25 次全过 | 已修复 |
| R6-03 | P2 / 资源泄漏 | `server/rust/crates/rexhub-mcp/src/transport.rs:57-69,343-349` | `McpTransportState.sessions: DashMap<String, SessionState>` 只有 `DELETE /api/mcp` 才 remove，无 TTL 也无容量上限：任意持有效 bearer 的客户端反复 `initialize` 即可无限撑大内存（每个 session 还带 broadcast::channel(64)） | 加 `MAX_MCP_SESSIONS = 256`，`initialize` 插入后超上限淘汰多余旧 session；新增单测 `session_table_is_bounded`（初始化 260 个后只剩 256 个可用返回 200，其余 404）。`cargo test -p rexhub-mcp` 6/6 通过 | 已修复 |

### 第 6 轮复核结论（审计过、未发现新缺陷，不改）

- auth/session：`rexhub-auth/src/lib.rs` 与 `app/auth/routes.py` 逐条核对（登录/注册/改密/登出/限流/Session 过期/管理员保护）无新增差异；cookie 优先级、bcrypt 72 字节上限、限流阈值一致。
- rexhub-core：http 共享客户端 / 代理缓存、ssrf 防 DNS rebinding（resolve_to_addrs 锁 IP）、rate_limit 双后端（sqlite/内存）、json_store 锁语义与 Python 一致，未发现可复现问题。
- 前端 shell/PWA：`useTabHistory/urlNav/TabPane/TabContext/AppShell`、`sw.js`、`manifest.json`、`next.config` 未见功能缺陷；`AppShell` 的 `vt-back` class 添加后未移除（仅独立页用，无实际影响）列观察不改。
- NDJSON 中途取消：moreplay `WorkerTasks::drop` abort 任务，无泄漏。
- DB 设置与备份 zip：`safe_backup_path` / manifest 表白名单 / zip 按名读取，无 zip-slip；未发现新问题。
- 部署配置：绑定地址、代理超长超时、端口转发与既有记录一致。

**第 6 轮门禁**：`cargo test --workspace --no-fail-fast` 全绿（修 R6-01/R6-02 后）；`cargo clippy --workspace --all-targets -- -D warnings` 0；`npx tsc --noEmit` 0。
