# Telegram 下载任务 / 监控 / 索引完整化升级清单

对照旧项目 `refs/telegramdl`（Python 下载器、监控、索引器、Web）与当前 RexHub Rust/Next.js 实现，记录所有需要补齐与优化的项。按 P0 → P1 → P2 顺序推进，每项完成后勾选并验证。

## 结论

当前 `rexhub-telegram` 任务实现只覆盖“顺序扫描下载”最小闭环：

- `download_mode=monitor` 仅存储未执行；
- 没有失败重试、`.part` 续传、本地文件同步去重；
- live 进度只有单个文件，任务卡仅展示基础计数；
- 索引全量扫描不清理旧数据/不重置计数，无自动扫描、覆盖率；
- 运行设置多数未接入下载器（假配置）；
- 任务编辑、文件/队列查看、多 worker 进度等前端能力缺失。

## 一、P0：下载正确性与稳定性

### P0-1 索引器修复与补全
- [x] 全量扫描前清空 `chat_media_index`、`chat_tag_map`，并重置 `chat_index_meta` 计数（`scanned_count/media_count/last_message_id`）
- [x] 扫描结束写回精确计数，不再累加旧 meta 计数
- [x] 纯文本消息作为 caption 分界，支持后续无文案媒体归属到前一条文案
- [x] 相册（`grouped_id`）pending 缓冲：相册成员先到、caption 后到时不丢标签
- [x] 相册缺少 caption 时向附近消息（±12）回查同 `grouped_id` caption
- [x] 扫描过程处理 FloodWait（按 `max_flood_wait` 等待、可被 stop 取消）
- [x] 扫描过程定期更新 meta 进度（scanned/media/last_message_id）
- [x] 新增索引覆盖率评估：`indexed_last / chat_latest / behind / complete / action`
- [x] 新增 `GET /api/telegram/index/{chat_id}` 返回 meta + coverage + tags + related
- [x] `PATCH /api/telegram/index/{chat_id}/auto-scan` 真实保存 `auto_incremental/auto_interval_min`
- [x] 后台自动增量扫描循环：按群组间隔触发，避免重复扫描、支持停止
- [x] `index_meta_json` 返回真实 `auto_incremental/auto_interval_min`
- [x] 扫描结束/黑名单/手动标签变更时通知监控任务唤醒

### P0-2 监控模式（monitor）完整实现
- [x] `run_task` 根据 `download_mode` 分支执行，monitor 不再走 Telegram 全量顺序扫描
- [x] monitor 入口：确保/读取本地索引，按任务过滤条件查差集队列
- [x] 仅使用本地索引，不轮询 Telegram 消息；等待索引更新/心跳/标签更新唤醒
- [x] 监控无标签/无关键词时进入“未选标签，等待配置”状态，不把整个索引当命中
- [x] 支持监控任务热更新 include_tags / caption_keywords / media_types / 并发 / 延迟 / 文件过滤
- [x] 索引扫描完成（bump）唤醒 monitor，日志打印“待补下 N 条”
- [x] 标签更新热唤醒（running 时只唤醒补差；paused/completed/failed 只持久化并写日志）
- [x] 队列剩余/失败 cooldown sticky：同一批反复失败时按 `failed_retry_interval_sec` 冷却后再重试
- [x] 达到 `max_messages` 时监控任务转为 completed
- [x] monitor 空闲时 live 清理、任务卡显示“监控中”

### P0-3 失败重试与 .part 断点续传
- [x] 临时目录：统一 `download_root` 同级 `telegram-temp`，`.part` 按下载目录镜像存放
- [x] 下载前检查已有 `.part`：非空且小于总大小则断点续传（grammers 支持 offset / 或先保留现有字节再续拉；若库不支持则至少保留并续写）
- [x] 下载完成校验：0 字节拒绝、已知总大小不一致拒绝并保留 `.part`
- [x] 取消/暂停时保留 `.part`，不删除，不把半成品留在下载目录
- [x] 启动/继续任务时优先重试 `downloaded` 表中 `failed/partial` 消息与可续传 `.part` 残留
- [x] 顺序任务结束仍有失败项时，按 `failed_retry_interval_sec` 定时自动重试
- [x] 删除/暂停/启动时清理临时目录空目录、回收遗留下载目录的 `.part`
- [x] `.part` 已完成（大小匹配）时抢救提升为正式文件并标记 done
- [x] 下载失败三次重试之间处理 FloodWait（按配置等待，可取消）

### P0-4 本地文件同步与跨任务去重
- [x] 实现 `sync_local_completed_from_dir`：扫描群组目录内文件（按文件名/规范化名）写入 `chat_completed`
- [x] 任务开始、暂停恢复、queue/done 查询前触发本地同步（节流）
- [x] 下载前检查 `chat_completed` 消息：若已有记录且文件完整则直接标记 task done 并复用路径
- [x] 检查目标文件已存在且完整（按 expected_size）时跳过下载
- [x] `unique_path` 仅在确实存在未完成冲突文件时加后缀，避免重复文件
- [x] 跳过已下载消息时写 task 记录（done/复用路径），保证“已处理/队列”统计正确
- [x] `max_messages` 改为按成功下载数判断，而不是匹配数

### P0-5 暂停/恢复/重启/删除可靠性
- [x] 暂停时冻结 live 进度快照（phase=paused），保留 worker/file 进度显示
- [x] 取消时落盘已处理的 counters、last_message_id、current_folder
- [x] 启动时修复 stale running：DB running 但无 runner 的任务置为 paused 并记录日志
- [x] 服务启动把原 running 任务停为 paused；Telegram 重连成功后自动恢复并写日志；连接失败保持 paused
- [x] 删除任务等待 runner 取消/drain 后再删库，清理 live 与临时文件
- [x] 修复 `create_task auto_start=false` 竞态：不启动 runner；批量创建同样遵守 `auto_start`
- [x] worker generation/单任务单 runner 保护，避免旧 worker 清理新 worker 的状态
- [x] 任务顶层异常捕获：异常落库 failed + last_error + 日志 + 失败通知
- [x] 任务运行中定时检查取消并保存 checkpoint（每批/每条跳过消息）

### P0-6 调度器与运行设置真实接入
- [x] `max_parallel_chats` 全局信号量限制并行任务数，满位时写日志排队等待
- [x] `failed_retry_interval_sec` 接入定时失败重试（P0-3）
- [x] `monitor_heartbeat_sec` 接入监控心跳（P0-2）
- [x] `max_flood_wait` 接入下载/扫描 FloodWait 等待上限
- [x] `media_connections` / `download_pipeline` / `download_part_size`：接入 grammers 连接与下载并发/分片；若实现受限则从 runtime 返回与 UI 移除，禁止假配置
- [x] `media_connections` 等运行设置动态保存后热应用到当前客户端
- [x] 任务热更新：运行中修改 concurrency/delay/过滤条件无需重启（通过共享任务设置或 DB 轮询刷新）
- [x] 通知补齐 `task_failed` 事件，payload 对齐旧 `extra` 结构
- [x] `wait_or_cancel` 不再把等待时长截断到 60 秒

## 二、P1：任务卡 / 队列 / 表单 / 索引 UI

### P1-1 任务卡
- [x] 模式徽标：时间顺序 / 监控
- [x] 状态细分：启动中/索引中/监控中/下载中/暂停中/已完成/失败
- [x] 统计四项：命中 / 已处理 / 队列 / 索引
- [x] 统计项点击打开 matches/done/queue 文件弹窗
- [x] 监控任务未选标签提示，点击直达任务设置
- [x] 进度/日志双 Tab 内嵌展示
- [x] 日志支持清空（接入 clear-log）
- [x] 多 worker 进度槽位（W1..N）、多文件、速度、合计字节
- [x] 暂停冻结进度快照显示
- [x] 索引阶段进度：scanned/media/indexed_last/chat_latest/behind/percent/error
- [x] 启动/暂停按钮 loading 禁用态

### P1-2 任务 Files / Queue 接口与弹窗
- [x] `task_files` 支持全部 tags（any/all）、全部 keywords、全部 media_types
- [x] 正确 SQL 过滤与分页/total，不再先 LIMIT 后过滤
- [x] `matches / done / queue` 三类结果
- [x] 返回 `active` 正在下载文件列表和 `active_count`
- [x] queue 触发本地完成同步后再查询
- [x] `task_queue` 返回真实待下载队列/活跃下载/已完成统计
- [x] 前端任务卡统计点击弹窗展示上述列表并支持刷新/分页

### P1-3 新建/编辑任务表单
- [x] 下载模式切换（顺序 / 监控）
- [x] 自动开始开关
- [x] 起始/结束日期
- [x] 起始/结束消息 ID
- [x] `file_formats` 扩展名过滤
- [x] `min_file_bytes / max_file_bytes`（MB 输入）
- [x] 下载顺序三项：先入库先下 / 从旧到新 / 从新到旧
- [x] 标签匹配模式 any / all
- [x] 测试模式时长（后端实现 test_duration_sec）
- [x] 批量创建多群组任务 UI（后端 batch 已有）
- [x] 任务设置编辑弹窗（前端入口 + 保存 + 热生效 + 日志）
- [x] 后端 `update_task` 补齐 media_types、日期、消息边界、folder_mode 及 clear_* 语义
- [x] `create_task` 返回完整 task 对象；保存 include_tags 前过滤黑名单

### P1-4 任务响应字段 / 列表缓存
- [x] 任务列表/详情返回 `tag_match_count / tag_processed_count / index_media_count`
- [x] COUNT 计算缓存（stale-while-revalidate，避免每 2.5s 轮询大表）
- [x] task 列表 `last_log` 截断保留头部（避免大日志阻塞首屏）
- [x] 索引变化后清空任务计数缓存

### P1-5 索引页 UI
- [x] 群组卡显示自动扫描开关/间隔
- [x] 索引覆盖率（已到消息/群最新/落后/是否完整）
- [x] 扫描中显示实时扫描进度（scanned/media）
- [x] 提供手动增量/全量/停止（已有）+ 自动扫描配置
- [x] 索引页自动刷新扫描 meta

### P1-6 历史页
- [x] 历史分页/加载更多（当前固定 60 条）
- [x] 接入 `/history/groups` 群组筛选
- [x] 按 status / 媒体类型筛选
- [x] 展示失败记录与错误原因

## 三、P2：架构与性能优化

- [x] 事件驱动监控唤醒：每群组 `tokio::sync::Notify`/`watch`，替代共享 set/Event 标志
- [x] 统一顺序/监控 job pipeline（过滤、建夹、命名、去重、续传、重试、进度、日志）
- [x] live 进度统一结构（phase/workers/files/speed/received/total/percent/scan进度）
- [x] 进度上报节流（时间 350ms 或字节 256KB），速度 EMA 平滑
- [x] 服务端消息边界（min_id/max_id）扫描，避免全量遍历大群再本地过滤
- [x] SQLite 批处理：索引扫描事务批量写入、tag_map 批量删插、下载结果批量更新
- [x] 统一错误处理/通知/退出清理
- [x] 代码拆分：`tasks.rs` 拆分为 scheduler/downloader/progress/monitor 模块，控制单文件体积

## 四、建议实施批次

1. **批次 A（索引器 + 基础数据）**：P0-1、P0-4、P0-5 中 DB/状态修复；
2. **批次 B（下载可靠性）**：P0-3、P0-5、P0-6；
3. **批次 C（监控模式）**：P0-2 + 索引通知联动；
4. **批次 D（任务卡/前端 API）**：P1-1 ~ P1-6；
5. **批次 E（性能与架构整理）**：P2。

## 五、验收标准

- 全量索引扫描 2 次结果计数不翻倍、删除旧索引无残留；
- 监控任务在索引更新后自动补下差集，无新索引时不空转轮询；
- 暂停后继续不重复下载已完成/已存在文件，失败项可按间隔自动重试；
- 取消/重启后 `.part` 保留在临时目录并可续传，下载目录无半成品；
- 任务卡能实时看到多 worker 进度、速度、命中/已处理/队列/索引统计；
- 运行设置中每个可配置项都有真实行为，不存在无效假配置。

## 六、进度记录

- 2026-12-29：创建清单，开始按批次 A 推进。
- 2026-12-29：完成 P0-1 索引器主体（全量清理/精确计数/纯文本分界/相册缓冲与回查/FloodWait/进度/覆盖率/自动增量扫描）、P0-3 `.part` 临时目录续传与失败项重试、P0-4 本地同步与跨任务去重、P0-5 暂停冻结/取消落盘/启动恢复/删除等待/auto_start 修复；新增索引与文件辅助测试，`cargo test -p rexhub-telegram` 8 项通过。
- 2026-12-29：完成 P0-2 监控模式（本地索引差集查询、过滤/关键词/媒体类型、热更新、bump/标签唤醒、sticky 冷却、max_messages 完成、空闲监控 live）、P0-6 调度器接线（并行位限制/失败定时重试/监控心跳/FloodWait 上限/移除假配置字段），补充监控差集查询测试，`cargo test -p rexhub-telegram` 9 项通过。
- 2026-12-29：完成 P1-1/P1-2/P1-4 主体：任务响应补齐计数（命中/已处理/队列/索引），重写 task_files 为 SQL 过滤分页并支持 matches/done/queue + active，task_queue 返回真实队列统计；前端任务卡新增模式徽标、细分状态、四项统计点击弹窗（刷新/分页）、监控未选标签提示、日志清空，`npx tsc --noEmit` 与 `cargo test -p rexhub-telegram`（9 项）均通过。
- 2026-12-29：补齐剩余 P0/P1 与部分 P2：临时目录空壳回收与 .part 回收、worker generation 与顶层 panic 捕获、task_failed 通知、顺序任务热更新与 Download 顺序三项、test_duration_sec、任务设置弹窗、新建表单完整字段与批量创建、索引页自动扫描/覆盖率/扫描进度、历史页分页/群组/状态/媒体类型筛选与失败展示、任务多 worker 实时进度（合并 active、速度 EMA、350ms/256KB 节流）、索引阶段 live 进度、任务计数缓存/log 截断、每群组 Notify 唤醒、服务端 offset_id 边界扫描；`cargo test -p rexhub-telegram` 9 项与 `npx tsc --noEmit` 通过。
- 2026-12-29：完成全部剩余 P2：顺序/监控共用 `plan_download_target` 与共享下载/结果处理 pipeline；索引写入改为 `write_index_batch` 事务批量写入并批量插入 tag_map，回填同样批量；新增 `fail_task` 统一失败落库/日志/task_failed 通知/live与临时目录清理；拆分 `tasks.rs` 为 `tasks.rs`(1244行) + `monitor.rs`(720行) + `downloader.rs`(310行) + `progress.rs`(139行)；`cargo test -p rexhub-telegram` 9 项通过。
- 2026-12-29：重启本地后端（127.0.0.1:8020）完成真实链路验证：Telegram 已授权连接；任务列表/任务详情/任务文件/队列接口毫秒级响应；索引概览覆盖率评估 `indexed_last=chat_latest=61943、behind=0、complete=true`；创建并运行监控任务（标签「00后妮妮」、test_mode、max_messages=1、auto_start=false）实测日志 `进入监控 → 待补下 1 条 → 已下载 → 已达上限 1 个文件，监控结束`，状态转 completed，文件/队列统计正确，随后清理测试任务、测试文件与临时会话。验证中发现并修复两项问题：1）标签 SQL 过滤使用相关 EXISTS + LOWER(column) 导致全表 N² 扫描、接口 30s 超时与 CPU 飙高，改写为 IN 子查询并新增 `idx_tg_tag_lower(chat_id, lower(tag), message_id)` 表达式索引；2）监控模式未处理 test_mode 会真实下载，已补上测试模式空文件分支。
