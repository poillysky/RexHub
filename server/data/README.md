# `data/` — 本机运行时（默认不进 git）

按用途分层；真相源映射在 `maps/`。路径定义见 `rust/crates/rexhub-core/src/paths.rs`。

```
data/
  meta.db                   # SQLite 元库：账号 / 会话 / 设置 / 种子文件缓存
  prefix/
    code-ranges.json        # 前缀流水号上限缓存（种子来自 maps/prefixes/code-ranges.json）
  p115-extract-state.json   # 115 解压任务进度（含 .lock）
  p115-extract/             # 115 解压临时目录
  rexhub/                   # 原 RexHub Server 的 JSON 存储（已迁入，可用 REXHUB_DATA_DIR 覆盖）
    secret.key              # Bearer token 签名密钥
    stream.key              # 媒体流签名密钥（含 .lock）
    services.json           # 资源服务配置（含 .lock）
    network.json            # 网络/代理设置
    appearance.json         # 外观设置
    115_pan.json            # 115 网盘登录态（含 .lock）
    progress.json           # 播放进度
    p115cache/              # 115 网盘缓存（pickcode stable-point 等）
  telegram.db               # Telegram 索引 / 任务 / 标签库
  telegram.session          # Telegram MTProto 登录会话
  telegram-downloads/       # Telegram 下载成品目录
  telegram-temp/            # Telegram 下载临时目录（.part 分片）
```

约定：`server/data/` 不入库，仅保留 `.gitkeep` 与本说明文件；演员/标签/标题映射统一放在 `../maps/`，详见 [`maps/README.md`](../maps/README.md)。
