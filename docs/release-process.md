# RexHub 发布流程

标准发版路径：本地校验 → 推送 GitHub → Actions 构建推送镜像 → NAS 拉取部署 → 收尾验证。

## 0. 版本号约定

版本号格式 `X.Y.Z`（当前示例 `1.0.20`）。升版本时以下文件需全部同步替换：

- `.github/workflows/docker-build.yml`（注释、workflow_dispatch 描述、`DEFAULT_VERSION`）
- `deploy/docker-compose.rexhub.yml`（注释与 `image:`）
- `deploy/nas-docker-compose.yml`（`image:`）
- `docs/docker-cicd.md`（当前版本、tag 示例）
- `server/Dockerfile`（首行构建注释）
- `server/docker-compose.yml`（`image:`）
- `server/package.json`
- `server/rust/Cargo.toml`（workspace 统一版本）
- `server/rust/Cargo.lock`（各 `rexhub-*` crate 版本）
- `server/rust/contract/openapi.json`（`info.version`）
- `server/web/package.json`

一键替换（在仓库根目录执行）：

```bash
OLD=1.0.19 NEW=1.0.20
for f in \
  .github/workflows/docker-build.yml \
  deploy/docker-compose.rexhub.yml \
  deploy/nas-docker-compose.yml \
  docs/docker-cicd.md \
  server/Dockerfile \
  server/docker-compose.yml \
  server/package.json \
  server/rust/Cargo.toml \
  server/rust/contract/openapi.json \
  server/web/package.json; do
  perl -pi -e "s/\Q$OLD\E/$NEW/g" "$f"
done
# Cargo.lock 仅替换 rexhub-* 自身版本，避免误改第三方依赖（如 itoa 1.0.19）
perl -0pi -e "s/(name = \"rexhub-[^\"]+\"\nversion = \")$OLD\"/\${1}$NEW\"/g" server/rust/Cargo.lock
git grep -n "$OLD" -- ':!refs'   # 应无输出
cargo check --workspace --locked --manifest-path server/rust/Cargo.toml   # 必须通过，确认锁文件未损坏
```

## 1. 本地门禁校验

与 `.github/workflows/docker-build.yml` 的 verify job 保持一致：

```bash
cd server/rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo check --workspace --locked

cd ../web
npm run sync-maps
npx tsc --noEmit
```

> 建议先提交功能改动 commit，再单独提交 `release: vX.Y.Z` 版本号 commit，便于回溯。

## 2. 同步 GitHub 并打 tag

```bash
git add -A
git commit -m "release: vX.Y.Z"
git tag vX.Y.Z
git push origin main
git push origin vX.Y.Z
```

推送 main 与 tag 都会触发 `.github/workflows/docker-build.yml`；生成的镜像 tag 包括 `X.Y.Z` / `vX.Y.Z` / `latest` / `main`。

## 3. 等待 Actions 构建完成

- 网页查看：`https://github.com/poillysky/RexHub/actions`
- 未登录 GitHub API 易触发 60 次/小时的限流；必要时改用 IPv4 抓取 Actions 页面并确认最近两次 run（main + tag）均为 `completed successfully`。
- 本地网络访问 `hub.docker.com` 或 `registry-1.docker.io` 可能超时，属网络问题，不代表镜像未推送；以 Actions 结果为准。
- 构建耗时参考：约 10–30 分钟（缓存命中/runner 排队影响）。

## 4. NAS 部署

NAS：`192.168.2.38`，SSH 用户 `poilly`（密码单独保管，不写入仓库文档）。
部署目录：`/vol1/1000/Docker/rexhub/`。

关键挂载（修改 compose 时必须保留）：

- `./data:/app/data`
- `./config:/app/config`
- `/vol2/1000/Sync/telegramdl:/vol2/1000/Sync/telegramdl`（Telegram 成品下载目录）
- `/vol1/1000/Docker/rexhub/data/telegram-temp:/vol2/1000/Sync/telegram-temp`（Telegram 临时目录，宿主机 SSD 路径）

步骤（Docker 操作需 sudo）：

```bash
ssh poilly@192.168.2.38
cd /vol1/1000/Docker/rexhub
sed -i 's#poillysky/rexhub:OLD#poillysky/rexhub:NEW#g' docker-compose.yml
grep -n 'rexhub:' docker-compose.yml
sudo docker compose pull
sudo docker compose up -d
```

## 5. 部署后验证与收尾

```bash
sudo docker ps --filter name=rexhub --format '{{.Names}} {{.Image}} {{.Status}}'
# 期望：rexhub poillysky/rexhub:X.Y.Z Up ... (healthy)
sudo docker logs --tail 20 rexhub
# 期望看到 rexhub Rust server listening addr=127.0.0.1:8020、Next.js Ready、api/web RUNNING

curl -s -o /dev/null -w '%{http_code}\n' http://192.168.2.38:3020/
# 期望：200
```

收尾注意：

- **同一 Telegram 会话不能同时被本机后端与 NAS 容器使用**，否则互顶、断连。NAS 部署完成后务必停掉本机开发后端：`pkill -f 'target/debug/rexhub-server'`。
- 本机如需调试前端，可只启动 web（3020）指向 NAS 或临时启动后端，但不要长期与 NAS 同时连接 Telegram。
- 回滚：把 NAS `docker-compose.yml` 的镜像 tag 改回上一版本，`sudo docker compose pull && sudo docker compose up -d` 即可；上一版本镜像仍保留在 Docker Hub。

## 6. 本次发布记录（v1.0.18）

- 功能：Telegram 本地录制目录去掉 `#` 前缀并兼容旧目录；新增临时目录死文件自动清理（仅删除无法续录的文件）；运行设置页新增「临时目录自动清理间隔（秒）」，默认 7200，范围 300–86400，保存后立即生效。
- 流程：提交 `b890060`（功能）→ `5ce60cc`（release v1.0.18）→ tag `v1.0.18` → Actions 构建成功 → NAS 更新 compose 并部署 `poillysky/rexhub:1.0.18`，容器 healthy，`http://192.168.2.38:3020/` 返回 200。

## 7. 本次发布记录（v1.0.19）

- 功能：多源搜索去重规则优化（色花堂按 forum_id+tid 帖子维度保留同 hash 不同帖子、CloudSaver 保留全部网盘链接类型、去除仅按标题+大小的跨源误删）；P2P Search 无 ed2k 时用 40 位 info hash 生成 magnet 兜底；单源聚合预算提升至 35 秒；所有来源失败时展示错误提示与重试按钮；标签管理胶囊高度统一。
- 流程：提交 `63d67fe`（功能）→ `fd5d86d`（release v1.0.19）→ tag `v1.0.19` → Actions 两次均 completed successfully → NAS 更新 compose 并部署 `poillysky/rexhub:1.0.19`，容器 healthy，`http://192.168.2.38:3020/` 返回 200；已停掉本机开发后端避免 Telegram 会话互顶。
- NAS 执行 docker 需密码：`echo '<NAS密码>' | sudo -S docker ...`（密码见本机 `~/.dsh/skills/nas-assistant.md`，不写入仓库）。

## 8. 本次发布记录（v1.0.20）

- 修复：Telegram 监控循环与顺序任务热重载仅在原始标签配置变化时重建标签共现并查集，解决监控空转时每秒全量计算导致的 NAS 持续 2%–3% CPU 占用；过滤条件变化判断纳入 `tag_match_mode`；监控状态与计数未变化时跳过 `patch_task` 写库，消除空转心跳的无效磁盘写入。
- 流程：提交 `154c080`（修复）→ `8c3cd98`（release v1.0.20）→ 发现升版脚本误改 `Cargo.lock` 中第三方 `itoa 1.0.19` 版本 → `4d3b1ed` 修复锁文件并移动 tag `v1.0.20` → Actions 新两次（main + tag）均 `completed successfully`（旧失败 run 已自动作废）→ NAS 部署 `poillysky/rexhub:1.0.20`，容器 healthy，3020 返回 200，监控任务自动恢复，空转 CPU 从约 10%–12% 单核降至 0.04%。
- 经验：升版替换 `Cargo.lock` 时必须仅替换 `rexhub-*` 自身版本，并在提交前执行 `cargo check --workspace --locked` 校验锁文件，文档一键脚本已同步修正。
