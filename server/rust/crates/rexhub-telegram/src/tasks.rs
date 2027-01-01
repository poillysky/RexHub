//! 下载任务执行器：扫描消息 → 过滤 → 文案目录归类 → 下载 → 记录历史。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{FixedOffset, TimeZone};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::db::{self, TaskPatch};
use crate::downloader::{JobOutcome, run_download_job};
use crate::monitor::MonitorCtx;
use crate::monitor::run_monitor_task;
pub(crate) use crate::progress::{cleanup_temp_for_group, reclaim_stray_parts};
use crate::progress::{cleanup_temp_group, list_resumable_parts};
use crate::{TelegramService, load_blacklist, organizer, tg::media_meta};

pub fn spawn_task(service: &TelegramService, task_id: i64) -> Result<(), String> {
    let inner = &service.inner;
    if let Some(h) = inner.runners.get(&task_id) {
        if !h.handle.is_finished() {
            return Ok(());
        }
        drop(h);
        inner.runners.remove(&task_id);
    }
    let token = CancellationToken::new();
    let svc = service.clone();
    let child = token.clone();
    let worker_gen = *svc
        .inner
        .generations
        .entry(task_id)
        .and_modify(|v| *v += 1)
        .or_insert(1);
    let handle = tokio::spawn(async move {
        let cfg = crate::load_config(&svc.inner.state).await;
        let limit = cfg.max_parallel_chats.max(1) as usize;
        let mut queued_logged = false;
        loop {
            let cur = svc
                .inner
                .active_tasks
                .load(std::sync::atomic::Ordering::SeqCst);
            if cur < limit
                && svc
                    .inner
                    .active_tasks
                    .compare_exchange(
                        cur,
                        cur + 1,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                    )
                    .is_ok()
            {
                break;
            }
            if !queued_logged {
                queued_logged = true;
                if let Ok(pool) = svc.db().await {
                    let _ = db::append_log(
                        pool,
                        task_id,
                        &format!("并行位已满（上限 {limit}），排队等待空位…"),
                    )
                    .await;
                }
            }
            tokio::select! {
                _ = child.cancelled() => {
                    if svc.inner.generations.get(&task_id).map(|v| *v) == Some(worker_gen) {
                        svc.inner.runners.remove(&task_id);
                    }
                    return;
                }
                _ = svc.inner.slot_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
        let inner_svc = svc.clone();
        let inner_token = child.clone();
        let joined = tokio::spawn(async move {
            run_task(inner_svc, task_id, inner_token).await;
        })
        .await;
        if let Err(join_err) = joined {
            let err = if join_err.is_panic() {
                "任务异常退出（内部 panic）".to_string()
            } else {
                format!("任务异常中断：{join_err}")
            };
            if let Ok(pool) = svc.db().await {
                let title = db::get_task(pool, task_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|t| t.chat_title)
                    .unwrap_or_default();
                fail_task(&svc, pool, task_id, &title, &err).await;
            }
        }
        svc.inner
            .active_tasks
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        svc.inner.slot_notify.notify_waiters();
        svc.inner.active_progress.remove(&task_id);
        if svc.inner.generations.get(&task_id).map(|v| *v) == Some(worker_gen) {
            svc.inner.runners.remove(&task_id);
        }
    });
    inner.runners.insert(
        task_id,
        crate::RunnerHandle {
            cancel: token,
            handle,
        },
    );
    Ok(())
}

/// 统一任务失败收口：落库 failed、写日志、发送 task_failed 通知并清理 live/临时目录。
pub(crate) async fn fail_task(
    service: &TelegramService,
    pool: &sqlx::SqlitePool,
    task_id: i64,
    title: &str,
    err: &str,
) {
    let _ = db::patch_task(
        pool,
        task_id,
        &TaskPatch {
            status: Some("failed".into()),
            last_error: Some(err.to_string()),
            ..Default::default()
        },
    )
    .await;
    let _ = db::append_log(pool, task_id, err).await;
    notify_task_event(
        service,
        "task_failed",
        task_id,
        title,
        err,
        json!({ "error": err }),
    )
    .await;
    service.inner.live.remove(&task_id);
    service.inner.active_progress.remove(&task_id);
    if !title.trim().is_empty() {
        cleanup_temp_for_group(
            &service.inner.download_root,
            &organizer::sanitize_name(title, 120),
        );
    }
}

pub async fn notify_task_event(
    service: &TelegramService,
    event: &str,
    task_id: i64,
    title: &str,
    message: &str,
    extra: serde_json::Value,
) {
    let cfg = crate::load_config(&service.inner.state).await;
    if !cfg.notify_enabled || cfg.notify_webhook.trim().is_empty() {
        return;
    }
    let client = service
        .inner
        .state
        .http
        .outbound_client(
            &service.inner.state.settings,
            &service.inner.state.json,
            &service.inner.state.paths,
        )
        .await;
    let payload = json!({
        "event": event,
        "task_id": task_id,
        "title": title,
        "message": message,
        "extra": extra,
    });
    let _ = client
        .post(cfg.notify_webhook.trim())
        .json(&payload)
        .send()
        .await;
}

pub fn stop_task(service: &TelegramService, task_id: i64) {
    if let Some(h) = service.inner.runners.get(&task_id) {
        h.cancel.cancel();
    }
}

/// 统一 FloodWait 等待：记录日志、设置 last_error、发送通知，可被取消。
pub(crate) async fn wait_flood(
    service: &TelegramService,
    pool: &sqlx::SqlitePool,
    task_id: i64,
    chat_title: &str,
    seconds: u64,
    token: &CancellationToken,
) -> bool {
    let cfg = crate::load_config(&service.inner.state).await;
    let raw_wait = seconds.saturating_add(1).max(1);
    let max_wait = cfg.max_flood_wait.max(60) as u64;
    let wait_u = raw_wait.min(max_wait);
    let capped = raw_wait > wait_u;
    let _ = db::append_log(
        pool,
        task_id,
        &format!(
            "触发限流，自动等待 {wait_u}s 后继续{}",
            if capped { "（已封顶）" } else { "" }
        ),
    )
    .await;
    let msg = format!("FloodWait {wait_u}s，自动等待中");
    let _ = sqlx::query("UPDATE tasks SET last_error = ?, updated_at = ? WHERE id = ?")
        .bind(&msg)
        .bind(db::now_iso())
        .bind(task_id)
        .execute(pool)
        .await;
    notify_task_event(
        service,
        "flood_wait",
        task_id,
        chat_title,
        &msg,
        json!({ "seconds": wait_u, "paused": false, "capped": capped }),
    )
    .await;
    let cancelled = tokio::select! {
        _ = token.cancelled() => true,
        _ = tokio::time::sleep(Duration::from_secs(wait_u)) => false,
    };
    if cancelled {
        return false;
    }
    let _ = sqlx::query("UPDATE tasks SET last_error = NULL, updated_at = ? WHERE id = ?")
        .bind(db::now_iso())
        .bind(task_id)
        .execute(pool)
        .await;
    let _ = db::append_log(pool, task_id, "限流等待结束，继续下载").await;
    true
}

fn test_placeholder(msg_id: i32, caption: &str) -> String {
    format!(
        "TEST_PLACEHOLDER\nmessage_id={msg_id}\ncaption={}\n",
        caption
    )
}

/// 读取消息文案；相册无文案时向附近 ±12 条消息回查同 grouped_id 的 sibling。
async fn ensure_caption(
    client: &grammers_client::Client,
    peer_ref: grammers_client::session::types::PeerRef,
    msg: &grammers_client::message::Message,
    album_captions: &mut HashMap<i64, String>,
) -> String {
    let text = msg.text().to_string();
    if !text.trim().is_empty() {
        if let Some(gid) = msg.grouped_id() {
            if album_captions.len() > 400 {
                album_captions.clear();
            }
            album_captions.insert(gid, text.clone());
        }
        return text.trim().to_string();
    }
    let Some(gid) = msg.grouped_id() else {
        return String::new();
    };
    if let Some(prev) = album_captions.get(&gid) {
        return prev.clone();
    }
    let start = (msg.id() - 12).max(1);
    let ids: Vec<i32> = (start..=msg.id() + 12).collect();
    if let Ok(Ok(msgs)) = tokio::time::timeout(
        Duration::from_secs(20),
        client.get_messages_by_id(peer_ref, &ids),
    )
    .await
    {
        for m in msgs.into_iter().flatten() {
            if m.grouped_id() != Some(gid) {
                continue;
            }
            let t = m.text().to_string();
            if !t.trim().is_empty() {
                album_captions.insert(gid, t.clone());
                return t.trim().to_string();
            }
        }
    }
    String::new()
}

/// 读取消息文案：先看消息自身/相册 sibling，再回退到本地索引已回填的文案。
async fn resolve_caption(
    pool: &sqlx::SqlitePool,
    chat_id: &str,
    client: &grammers_client::Client,
    peer_ref: grammers_client::session::types::PeerRef,
    msg: &grammers_client::message::Message,
    album_captions: &mut HashMap<i64, String>,
) -> String {
    let mut cap = ensure_caption(client, peer_ref, msg, album_captions).await;
    if cap.trim().is_empty()
        && let Ok(Some(c)) = db::get_indexed_caption(pool, chat_id, msg.id() as i64).await
    {
        cap = c;
    }
    cap
}

/// 整理下载目录与临时目录为标签单一布局，并同步改写历史路径。
pub(crate) async fn reorganize_group_layout(
    pool: &sqlx::SqlitePool,
    task_id: i64,
    download_root: &Path,
    group_dir: &Path,
    log_moves: bool,
) -> usize {
    let mut total = 0usize;
    let gd = group_dir.to_path_buf();
    if let Ok(moves) =
        tokio::task::spawn_blocking(move || organizer::reorganize_group_to_tag_layout(&gd)).await
        && !moves.is_empty()
    {
        total += moves.len();
        if log_moves {
            let _ = db::append_log(
                pool,
                task_id,
                &format!("本地 download 已整理（{} 处）", moves.len()),
            )
            .await;
        }
        for (line, src, dst) in moves {
            let _ = db::append_log(pool, task_id, &line).await;
            let _ = db::rewrite_file_paths_dir_move(pool, &src, &dst).await;
        }
    }
    let temp_group = download_root
        .with_file_name("telegram-temp")
        .join(group_dir.file_name().unwrap_or_default());
    if temp_group.is_dir() {
        let tg = temp_group.clone();
        if let Ok(moves) =
            tokio::task::spawn_blocking(move || organizer::reorganize_group_to_tag_layout(&tg))
                .await
            && !moves.is_empty()
        {
            total += moves.len();
            if log_moves {
                let _ = db::append_log(
                    pool,
                    task_id,
                    &format!("本地 temp 已整理（{} 处）", moves.len()),
                )
                .await;
            }
            for (line, _, _) in moves {
                let _ = db::append_log(pool, task_id, &format!("[temp] {line}")).await;
            }
        }
    }
    total
}

/// 顺序任务结束后仍有未完成项时，按失败重试间隔自动重试（仅 paused 状态）。
fn schedule_failed_retry(service: &TelegramService, task_id: i64) {
    let svc = service.clone();
    tokio::spawn(async move {
        let cfg = crate::load_config(&svc.inner.state).await;
        let sec = cfg.failed_retry_interval_sec.max(120) as u64;
        tokio::time::sleep(Duration::from_secs(sec)).await;
        let Ok(pool) = svc.db().await else {
            return;
        };
        let Ok(Some(t)) = db::get_task(pool, task_id).await else {
            return;
        };
        if t.status != "paused" {
            return;
        }
        if svc
            .inner
            .runners
            .get(&task_id)
            .is_some_and(|h| !h.handle.is_finished())
        {
            return;
        }
        let failed = db::count_failed(pool, task_id).await.unwrap_or(0);
        if failed <= 0 {
            return;
        }
        let _ = db::append_log(pool, task_id, &format!("定时自动重试 {failed} 条未完成项")).await;
        let _ = db::patch_task(
            pool,
            task_id,
            &TaskPatch {
                status: Some("running".into()),
                ..Default::default()
            },
        )
        .await;
        let _ = spawn_task(&svc, task_id);
    });
}

fn date_key(ts_sec: i64) -> String {
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    tz.timestamp_opt(ts_sec, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub(crate) fn parse_date_bound(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    // 接受 YYYY-MM-DD；其它格式忽略
    chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
        .ok()
        .map(|d| d.format("%Y-%m-%d").to_string())
}

fn complete_existing(
    group_dir: &Path,
    path: Option<&str>,
    message_id: i64,
    expected_size: u64,
) -> Option<PathBuf> {
    if let Some(p) = path.filter(|s| !s.trim().is_empty()) {
        let pb = PathBuf::from(p);
        if organizer::file_looks_complete(&pb, expected_size) {
            return Some(pb);
        }
    }
    organizer::find_local_file_for_message(group_dir, message_id, expected_size)
}

pub(crate) struct TargetPlan {
    pub(crate) filename: String,
    pub(crate) msg_tags: Vec<String>,
    pub(crate) parts: Vec<String>,
    pub(crate) dir: PathBuf,
    pub(crate) dest: PathBuf,
    pub(crate) existed_complete: bool,
}

/// 顺序与监控任务共用的目标路径规划（命名、标签目录、已存在文件检测）。
pub(crate) fn plan_download_target(
    group_dir: &Path,
    tag_folder_map: &HashMap<String, String>,
    blacklist: &HashSet<String>,
    caption: &str,
    meta: &crate::tg::MediaMeta,
    msg_id: i32,
) -> TargetPlan {
    let filename =
        organizer::build_filename(meta.filename.as_deref(), caption, &meta.media_type, msg_id);
    let msg_tags = organizer::extract_tags(caption);
    let tag_dir = if tag_folder_map.is_empty() {
        organizer::resolve_related_folder_name(&msg_tags, None, blacklist)
    } else {
        organizer::resolve_related_folder_name(&msg_tags, Some(tag_folder_map), blacklist)
    };
    let parts = vec![tag_dir];
    let mut dir = group_dir.to_path_buf();
    for p in &parts {
        dir.push(p);
    }
    let (dest, existed_complete) =
        organizer::resolve_download_path(&dir, &filename, msg_id, meta.size);
    TargetPlan {
        filename,
        msg_tags,
        parts,
        dir,
        dest,
        existed_complete,
    }
}

pub(crate) struct Counters {
    pub(crate) processed: i64,
    pub(crate) downloaded: i64,
    pub(crate) failed: i64,
    pub(crate) skipped: i64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_outcome(
    pool: &sqlx::SqlitePool,
    task_id: i64,
    chat_id: &str,
    chat_title: &str,
    outcome: JobOutcome,
    counters: &mut Counters,
    last_message_id: i64,
    log_label: &str,
) {
    if let Err(ref e) = outcome.result
        && e.contains("已取消")
    {
        return;
    }
    counters.processed += 1;
    match outcome.result {
        Ok(size) => {
            counters.downloaded += 1;
            let _ = db::mark_downloaded(
                pool,
                task_id,
                outcome.msg_id as i64,
                chat_id,
                chat_title,
                &outcome.filename,
                &outcome.dest,
                &outcome.media_type,
                size as i64,
                "done",
                None,
            )
            .await;
            let _ = db::append_log(
                pool,
                task_id,
                &format!(
                    "{log_label}: {}",
                    outcome.parts.join("/") + "/" + &outcome.filename
                ),
            )
            .await;
        }
        Err(e) => {
            counters.failed += 1;
            let _ = db::mark_downloaded(
                pool,
                task_id,
                outcome.msg_id as i64,
                chat_id,
                chat_title,
                &outcome.filename,
                &outcome.dest,
                &outcome.media_type,
                outcome.size,
                "failed",
                Some(&e),
            )
            .await;
            let _ = db::append_log(
                pool,
                task_id,
                &format!("下载失败 #{}：{}", outcome.msg_id, e),
            )
            .await;
        }
    }
    let _ = db::patch_task(
        pool,
        task_id,
        &TaskPatch {
            last_message_id: Some(last_message_id),
            current_folder: Some(outcome.parts.join("/")),
            processed_count: Some(counters.processed),
            downloaded_count: Some(counters.downloaded),
            failed_count: Some(counters.failed),
            skipped_count: Some(counters.skipped),
            ..Default::default()
        },
    )
    .await;
}

/// 启动时优先续传：failed/partial 任务行 + 临时目录中可续传的 `.part`。
/// 返回 false 表示过程中被取消。
#[allow(clippy::too_many_arguments)]
async fn priority_resume(
    service: &TelegramService,
    pool: &sqlx::SqlitePool,
    task_id: i64,
    client: &grammers_client::Client,
    peer_ref: grammers_client::session::types::PeerRef,
    group_dir: &Path,
    chat_id: &str,
    chat_title: &str,
    token: &CancellationToken,
    counters: &mut Counters,
    last_message_id: i64,
    tag_folder_map: &HashMap<String, String>,
    blacklist: &HashSet<String>,
    concurrency: usize,
    delay_min: f64,
    delay_max: f64,
    extra_ids: &[i64],
) -> bool {
    let rows = db::list_resume_rows(pool, task_id)
        .await
        .unwrap_or_default();
    let mut by_id: HashMap<i64, (String, String, String, u64)> = HashMap::new();
    let mut ordered: Vec<i64> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for (mid, path, name, media_type, size) in &rows {
        if seen.insert(*mid) {
            ordered.push(*mid);
        }
        by_id.insert(
            *mid,
            (
                path.clone(),
                name.clone(),
                media_type.clone(),
                (*size).max(0) as u64,
            ),
        );
    }
    // 索引已命中但尚未下载的消息（如历史跳过项、文案回填命中）
    let mut extra_added = 0usize;
    for mid in extra_ids {
        if seen.contains(mid)
            || db::is_message_done(pool, task_id, *mid)
                .await
                .unwrap_or(false)
        {
            continue;
        }
        seen.insert(*mid);
        ordered.push(*mid);
        extra_added += 1;
        by_id
            .entry(*mid)
            .or_insert_with(|| (String::new(), String::new(), String::new(), 0));
    }
    // 收集临时目录里可续传的 .part 残留
    let parts = list_resumable_parts(&service.inner.download_root, group_dir);
    if !parts.is_empty() {
        let mut need_bases: Vec<String> = Vec::new();
        let mut part_mids: Vec<i64> = Vec::new();
        for (_, mid, base, _) in &parts {
            if let Some(m) = mid {
                part_mids.push(*m);
            } else {
                need_bases.push(base.clone());
            }
        }
        if !need_bases.is_empty()
            && let Ok(mapped) =
                db::map_basenames_to_undone_message_ids(pool, task_id, &need_bases).await
        {
            part_mids.extend(mapped.values().copied());
        }
        for mid in part_mids {
            if seen.contains(&mid) {
                continue;
            }
            if db::is_message_done(pool, task_id, mid)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            let _ = db::mark_downloaded(
                pool,
                task_id,
                mid,
                chat_id,
                chat_title,
                "",
                "",
                "",
                0,
                "partial",
                Some("part_resume"),
            )
            .await;
            seen.insert(mid);
            ordered.push(mid);
            by_id
                .entry(mid)
                .or_insert_with(|| (String::new(), String::new(), String::new(), 0));
        }
    }
    if ordered.is_empty() {
        return true;
    }
    let _ = db::append_log(
        pool,
        task_id,
        &format!(
            "优先续传未完成消息 {} 条（.part/未完成 · 并发 {concurrency}）",
            ordered.len()
        ),
    )
    .await;
    if extra_added > 0 {
        let _ = db::append_log(pool, task_id, &format!("索引命中待补下 {extra_added} 条")).await;
    }
    let mut reserved: HashSet<PathBuf> = HashSet::new();
    let mut jobs: tokio::task::JoinSet<JobOutcome> = tokio::task::JoinSet::new();
    let mut album_caps: HashMap<i64, String> = HashMap::new();
    for chunk in ordered.chunks(80) {
        if token.is_cancelled() {
            break;
        }
        let id32: Vec<i32> = chunk.iter().map(|&v| v as i32).collect();
        let msgs = match client.get_messages_by_id(peer_ref, &id32).await {
            Ok(m) => m,
            Err(e) => {
                let err_s = e.to_string();
                if let Some(sec) = crate::tg::parse_flood_wait(&err_s) {
                    if !wait_flood(service, pool, task_id, chat_title, sec, token).await {
                        break;
                    }
                    if let Ok(m) = client.get_messages_by_id(peer_ref, &id32).await {
                        m
                    } else {
                        continue;
                    }
                } else {
                    let _ =
                        db::append_log(pool, task_id, &format!("优先续传读取消息失败：{err_s}"))
                            .await;
                    continue;
                }
            }
        };
        let map: HashMap<i32, grammers_client::message::Message> =
            msgs.into_iter().flatten().map(|m| (m.id(), m)).collect();
        for mid in chunk {
            if token.is_cancelled() {
                break;
            }
            let Some(msg) = map.get(&(*mid as i32)) else {
                continue;
            };
            let Some(meta_now) = media_meta(msg) else {
                continue;
            };
            let (stored_path, stored_name, stored_type, stored_size) =
                by_id.get(mid).cloned().unwrap_or_default();
            let mut meta = meta_now.clone();
            if !stored_type.is_empty() {
                meta.media_type = stored_type.clone();
            }
            if stored_size > 0 {
                meta.size = stored_size;
            }
            let caption =
                resolve_caption(pool, chat_id, client, peer_ref, msg, &mut album_caps).await;
            let (dest, filename, parts) = if !stored_path.trim().is_empty() {
                let dest = PathBuf::from(&stored_path);
                let filename = if stored_name.trim().is_empty() {
                    plan_download_target(
                        group_dir,
                        tag_folder_map,
                        blacklist,
                        &caption,
                        &meta,
                        msg.id(),
                    )
                    .filename
                } else {
                    stored_name.clone()
                };
                let mut parts: Vec<String> = Vec::new();
                if let Ok(rel) = dest.strip_prefix(group_dir)
                    && let Some(parent) = rel.parent()
                {
                    parts = parent
                        .components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
                        .collect();
                }
                (dest, filename, parts)
            } else {
                let plan = plan_download_target(
                    group_dir,
                    tag_folder_map,
                    blacklist,
                    &caption,
                    &meta,
                    msg.id(),
                );
                (plan.dest, plan.filename, plan.parts)
            };
            if reserved.contains(&dest) {
                continue;
            }
            reserved.insert(dest.clone());
            if let Some(parent) = dest.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let dest_str = dest.to_string_lossy().to_string();
            if db::is_message_done(pool, task_id, *mid)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            let _ = db::mark_downloaded(
                pool,
                task_id,
                *mid,
                chat_id,
                chat_title,
                &filename,
                &dest_str,
                &meta.media_type,
                meta.size as i64,
                "partial",
                Some("downloading"),
            )
            .await;
            let delay = if delay_max > delay_min {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as f64 / 1e9)
                    .unwrap_or(0.5);
                delay_min + (delay_max - delay_min) * seed
            } else {
                delay_min
            };
            let job = run_download_job(
                service.clone(),
                client.clone(),
                task_id,
                chat_title.to_string(),
                msg.clone(),
                dest,
                filename,
                meta,
                parts,
                token.clone(),
                delay,
            );
            if concurrency <= 1 {
                let outcome = job.await;
                apply_outcome(
                    pool,
                    task_id,
                    chat_id,
                    chat_title,
                    outcome,
                    counters,
                    last_message_id,
                    "重试成功",
                )
                .await;
            } else {
                jobs.spawn(job);
                if jobs.len() >= concurrency
                    && let Some(res) = jobs.join_next().await
                    && let Ok(outcome) = res
                {
                    apply_outcome(
                        pool,
                        task_id,
                        chat_id,
                        chat_title,
                        outcome,
                        counters,
                        last_message_id,
                        "重试成功",
                    )
                    .await;
                }
            }
        }
    }
    while let Some(res) = jobs.join_next().await {
        if let Ok(outcome) = res {
            apply_outcome(
                pool,
                task_id,
                chat_id,
                chat_title,
                outcome,
                counters,
                last_message_id,
                "重试成功",
            )
            .await;
        }
    }
    !token.is_cancelled()
}

pub async fn run_task(service: TelegramService, task_id: i64, token: CancellationToken) {
    let Ok(pool) = service.db().await else {
        return;
    };
    let pool = pool.clone();
    let Ok(Some(task)) = db::get_task(&pool, task_id).await else {
        return;
    };
    if !matches!(task.status.as_str(), "running" | "paused" | "pending") {
        return;
    }
    let _ = db::patch_task(
        &pool,
        task_id,
        &TaskPatch {
            status: Some("running".into()),
            ..Default::default()
        },
    )
    .await;

    let chat_id: i64 = task.chat_id.parse().unwrap_or(0);
    let (client, peer_ref) = match service.inner.tg.peer_ref(chat_id).await {
        Ok(x) => x,
        Err(e) => {
            fail_task(
                &service,
                &pool,
                task_id,
                &task.chat_title,
                &format!("启动失败：{e}"),
            )
            .await;
            return;
        }
    };
    let chat_title = if task.chat_title.trim().is_empty() {
        let t = service.inner.tg.get_chat_title(chat_id).await;
        let _ = db::patch_task(
            &pool,
            task_id,
            &TaskPatch {
                chat_title: Some(t.clone()),
                ..Default::default()
            },
        )
        .await;
        t
    } else {
        task.chat_title.clone()
    };
    let group_dir = service
        .inner
        .download_root
        .join(organizer::sanitize_name(&chat_title, 120));
    let _ = tokio::fs::create_dir_all(&group_dir).await;
    let _ = reclaim_stray_parts(&service.inner.download_root, &group_dir);
    if let Ok((n, pruned)) =
        db::sync_local_completed_from_dir(&pool, &task.chat_id, &group_dir).await
    {
        if n > 0 {
            let _ = db::append_log(
                &pool,
                task_id,
                &format!("本地文件同步：已标记 {n} 条已完成"),
            )
            .await;
        }
        if pruned > 0 {
            let _ = db::append_log(
                &pool,
                task_id,
                &format!("已清理 {pruned} 条失效的本地完成记录，将重新下载"),
            )
            .await;
        }
    }
    // 启动前整理本地/临时目录为标签单一布局（旧日期/类型目录迁移）
    let _ = reorganize_group_layout(
        &pool,
        task_id,
        &service.inner.download_root,
        &group_dir,
        true,
    )
    .await;
    // 清理已完成正式文件对应的冗余 .part 与零字节残留
    let done_names = db::list_done_basenames(&pool, task_id)
        .await
        .unwrap_or_default();
    let _ = cleanup_temp_group(&service.inner.download_root, &group_dir, &done_names);

    let blacklist = load_blacklist(&service.inner.state).await;
    let index_groups = db::load_relation_tag_groups(&pool, &task.chat_id)
        .await
        .unwrap_or_default();
    let tag_folder_map =
        organizer::build_tag_folder_map_from_groups(&index_groups, Some(&group_dir), &blacklist);
    if !tag_folder_map.is_empty() {
        let _ = db::append_log(
            &pool,
            task_id,
            &format!("关联目录映射已启用（{} 个标签）", tag_folder_map.len()),
        )
        .await;
    }
    let mut media_types: HashSet<String> = task
        .media_types
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let mut include_tags = organizer::normalize_tag_list(&task.include_tags);
    let mut keywords = organizer::normalize_keyword_list(&task.caption_keywords);
    let mut tag_mode = if task.tag_match_mode.is_empty() {
        "any".to_string()
    } else {
        task.tag_match_mode.clone()
    };
    if !include_tags.is_empty() {
        let expanded =
            organizer::expand_tags_via_cooccurrence(&include_tags, &index_groups, &blacklist);
        if expanded.len() > include_tags.len() {
            let extra: Vec<String> = expanded
                .iter()
                .filter(|t| !include_tags.iter().any(|x| x.eq_ignore_ascii_case(t)))
                .cloned()
                .collect();
            let _ = db::append_log(
                &pool,
                task_id,
                &format!(
                    "已自动关联相关标签: {}",
                    extra
                        .iter()
                        .take(20)
                        .map(|t| format!("#{t}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
            )
            .await;
            include_tags = expanded;
            tag_mode = "any".to_string();
        }
    }
    let mut runtime_groups: Vec<Vec<String>> = Vec::new();
    // 标签共现展开成本高，热重载时仅在原始标签配置变化后才重新计算。
    let mut raw_tags_snapshot: Option<Vec<String>> = None;
    let mut expanded_tags_cache: Vec<String> = Vec::new();
    let mut expanded_more_cache = false;
    let mut start_date = task.start_date.as_deref().and_then(parse_date_bound);
    let mut end_date = task.end_date.as_deref().and_then(parse_date_bound);
    let newest_first = task.download_order == "newest_first";
    let max_messages = task.max_messages.filter(|v| *v > 0);
    let mut cur_max_messages = max_messages;
    let mut cur_start_message_id = task.start_message_id;
    let mut cur_end_message_id = task.end_message_id;
    let mut cur_file_formats = task.file_formats.clone();
    let mut cur_min_file_bytes = task.min_file_bytes;
    let mut cur_max_file_bytes = task.max_file_bytes;
    let mut last_message_id = task.last_message_id;
    let mut counters = Counters {
        processed: task.processed_count,
        downloaded: task.downloaded_count,
        failed: task.failed_count,
        skipped: task.skipped_count,
    };
    let downloaded_start = counters.downloaded;
    let mut delay_min = task.delay_min.max(0.0);
    let mut delay_max = task.delay_max.max(delay_min);

    if organizer::normalize_download_mode(&task.download_mode) == "monitor" {
        let ctx = MonitorCtx {
            service: service.clone(),
            pool: pool.clone(),
            task: task.clone(),
            task_id,
            client: client.clone(),
            peer_ref,
            chat_title: chat_title.clone(),
            group_dir: group_dir.clone(),
            blacklist: blacklist.clone(),
            index_groups: index_groups.clone(),
            tag_folder_map: tag_folder_map.clone(),
            token: token.clone(),
        };
        run_monitor_task(
            ctx,
            include_tags,
            keywords,
            tag_mode,
            media_types,
            max_messages,
            counters,
        )
        .await;
        return;
    }

    let _ = db::append_log(
        &pool,
        task_id,
        &format!(
            "开始{}任务 · {} · 顺序{}",
            if task.processed_count > 0 {
                "继续"
            } else {
                "下载"
            },
            chat_title,
            if newest_first {
                "最新优先"
            } else {
                "从旧到新"
            }
        ),
    )
    .await;

    let mut stopped_by_cancel = false;
    let mut media_failed = false;
    let mut test_expired = false;
    let mut hit_max_limit = false;
    let mut album_captions: HashMap<i64, String> = HashMap::new();
    let mut concurrency = task.concurrency.clamp(1, 8) as usize;
    let mut jobs: tokio::task::JoinSet<JobOutcome> = tokio::task::JoinSet::new();
    let mut reserved_paths: HashSet<PathBuf> = HashSet::new();
    let mut tick = 0i64;
    let mut last_reload = std::time::Instant::now();
    let test_deadline = if task.test_mode && task.test_duration_sec > 0 {
        Some(std::time::Instant::now() + Duration::from_secs(task.test_duration_sec as u64))
    } else {
        None
    };

    // 优先续传 failed/partial、可续传 .part，以及索引已命中但尚未下载的消息
    // （仅在续跑已有游标时补下历史遗漏，避免新任务绕过流式顺序扫描）
    let mut seed_ids: Vec<i64> = Vec::new();
    if last_message_id > 0 && (!include_tags.is_empty() || !keywords.is_empty()) && !task.test_mode
    {
        let mt: Vec<String> = media_types.iter().cloned().collect();
        if let Ok(rows) = db::list_index_gap_rows(
            &pool,
            task_id,
            &task.chat_id,
            &include_tags,
            &tag_mode,
            &keywords,
            &tag_mode,
            &mt,
            5000,
            &task.download_order,
        )
        .await
        {
            for r in rows {
                if r.message_id > last_message_id {
                    continue;
                }
                if cur_start_message_id > 0 && r.message_id < cur_start_message_id {
                    continue;
                }
                if let Some(end) = cur_end_message_id
                    && r.message_id > end
                {
                    continue;
                }
                if let Some(day) = r.msg_date.as_deref().map(|s| &s[..s.len().min(10)]) {
                    if let Some(ref sd) = start_date
                        && day < sd.as_str()
                    {
                        continue;
                    }
                    if let Some(ref ed) = end_date
                        && day > ed.as_str()
                    {
                        continue;
                    }
                }
                seed_ids.push(r.message_id);
            }
        }
    }
    if !task.test_mode {
        let ok = priority_resume(
            &service,
            &pool,
            task_id,
            &client,
            peer_ref,
            &group_dir,
            &task.chat_id,
            &chat_title,
            &token,
            &mut counters,
            last_message_id,
            &tag_folder_map,
            &blacklist,
            concurrency,
            delay_min,
            delay_max,
            &seed_ids,
        )
        .await;
        if !ok {
            stopped_by_cancel = true;
        }
    }

    'scan: loop {
        if stopped_by_cancel || media_failed {
            break;
        }
        let mut iter = client.iter_messages(peer_ref);
        if !newest_first {
            iter = iter.reverse(true);
            if last_message_id > 0 {
                iter = iter.offset_id(last_message_id.min(i32::MAX as i64) as i32);
            }
        } else if last_message_id > 0 {
            iter = iter.offset_id(last_message_id.min(i32::MAX as i64) as i32);
        }
        let mut need_rescan = false;
        loop {
            if token.is_cancelled() {
                stopped_by_cancel = true;
                break;
            }
            if let Some(deadline) = test_deadline
                && std::time::Instant::now() >= deadline
            {
                test_expired = true;
                break 'scan;
            }
            if let Some(limit) = cur_max_messages
                && counters.downloaded - downloaded_start >= limit
            {
                hit_max_limit = true;
                break 'scan;
            }
            let msg = match tokio::select! {
                _ = token.cancelled() => { stopped_by_cancel = true; break 'scan; }
                r = iter.next() => r,
            } {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(e) => {
                    let err_s = e.to_string();
                    if let Some(sec) = crate::tg::parse_flood_wait(&err_s) {
                        // 先结算在途下载，再按上限等待后从游标续扫
                        while let Some(res) = jobs.join_next().await {
                            if let Ok(outcome) = res {
                                apply_outcome(
                                    &pool,
                                    task_id,
                                    &task.chat_id,
                                    &chat_title,
                                    outcome,
                                    &mut counters,
                                    last_message_id,
                                    "已下载",
                                )
                                .await;
                            }
                        }
                        let _ = db::patch_task(
                            &pool,
                            task_id,
                            &TaskPatch {
                                last_message_id: Some(last_message_id),
                                processed_count: Some(counters.processed),
                                downloaded_count: Some(counters.downloaded),
                                failed_count: Some(counters.failed),
                                skipped_count: Some(counters.skipped),
                                ..Default::default()
                            },
                        )
                        .await;
                        if !wait_flood(&service, &pool, task_id, &chat_title, sec, &token).await {
                            stopped_by_cancel = true;
                            break 'scan;
                        }
                        need_rescan = true;
                        break;
                    }
                    media_failed = true;
                    let _ = db::append_log(&pool, task_id, &format!("读取消息失败：{err_s}")).await;
                    let _ = db::patch_task(
                        &pool,
                        task_id,
                        &TaskPatch {
                            status: Some("failed".into()),
                            last_error: Some(format!("读取消息失败：{err_s}")),
                            ..Default::default()
                        },
                    )
                    .await;
                    break 'scan;
                }
            };
            let mid = msg.id() as i64;
            if newest_first {
                if last_message_id > 0 && mid >= last_message_id {
                    break;
                }
            } else if last_message_id > 0 && mid <= last_message_id {
                continue;
            }
            if cur_start_message_id > 0 && mid < cur_start_message_id {
                last_message_id = mid;
                continue;
            }
            if let Some(end) = cur_end_message_id
                && mid > end
            {
                if !newest_first {
                    last_message_id = mid;
                }
                continue;
            }
            tick += 1;
            if (tick % 25 == 0 || last_reload.elapsed() >= Duration::from_secs(3))
                && let Ok(Some(fresh)) = db::get_task(&pool, task_id).await
            {
                last_reload = std::time::Instant::now();
                concurrency = fresh.concurrency.clamp(1, 8) as usize;
                delay_min = fresh.delay_min.max(0.0);
                delay_max = fresh.delay_max.max(delay_min);
                cur_file_formats = fresh.file_formats.clone();
                cur_min_file_bytes = fresh.min_file_bytes;
                cur_max_file_bytes = fresh.max_file_bytes;
                cur_max_messages = fresh.max_messages.filter(|v| *v > 0);
                cur_start_message_id = fresh.start_message_id;
                cur_end_message_id = fresh.end_message_id;
                start_date = fresh.start_date.as_deref().and_then(parse_date_bound);
                end_date = fresh.end_date.as_deref().and_then(parse_date_bound);
                let raw_tags = organizer::normalize_tag_list(&fresh.include_tags);
                let new_kws = organizer::normalize_keyword_list(&fresh.caption_keywords);
                let raw_mode = if fresh.tag_match_mode.is_empty() {
                    "any".to_string()
                } else {
                    fresh.tag_match_mode.clone()
                };
                let (new_tags, expanded_more) = if raw_tags_snapshot.as_ref() == Some(&raw_tags) {
                    (expanded_tags_cache.clone(), expanded_more_cache)
                } else {
                    let mut tags = raw_tags.clone();
                    let mut more = false;
                    if !tags.is_empty() {
                        let expanded = organizer::expand_tags_via_cooccurrence(
                            &tags,
                            &index_groups,
                            &blacklist,
                        );
                        if expanded.len() > tags.len() {
                            tags = expanded;
                            more = true;
                        }
                    }
                    raw_tags_snapshot = Some(raw_tags);
                    expanded_tags_cache = tags.clone();
                    expanded_more_cache = more;
                    (tags, more)
                };
                let new_mode = if expanded_more {
                    "any".to_string()
                } else {
                    raw_mode
                };
                let new_media: HashSet<String> = fresh
                    .media_types
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .map(|s| s.to_lowercase())
                            .collect()
                    })
                    .unwrap_or_default();
                if new_tags != include_tags
                    || new_kws != keywords
                    || new_mode != tag_mode
                    || new_media != media_types
                {
                    include_tags = new_tags;
                    keywords = new_kws;
                    tag_mode = new_mode;
                    media_types = new_media;
                    let _ = db::append_log(&pool, task_id, "任务设置已更新并热生效").await;
                }
            }
            if tick % 100 == 0 {
                let _ = db::patch_task(
                    &pool,
                    task_id,
                    &TaskPatch {
                        last_message_id: Some(last_message_id),
                        processed_count: Some(counters.processed),
                        downloaded_count: Some(counters.downloaded),
                        failed_count: Some(counters.failed),
                        skipped_count: Some(counters.skipped),
                        ..Default::default()
                    },
                )
                .await;
            }

            let ts = msg.date().as_second();
            let day = date_key(ts);
            if let Some(ref sd) = start_date
                && &day < sd
            {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }
            if let Some(ref ed) = end_date
                && &day > ed
            {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }

            let Some(meta) = media_meta(&msg) else {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            };
            if !media_types.is_empty() && !media_types.contains(&meta.media_type.to_lowercase()) {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }
            if !organizer::matches_file_formats(&meta.ext, &meta.media_type, &cur_file_formats) {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }
            if !organizer::matches_file_size(
                meta.size,
                cur_min_file_bytes.max(0) as u64,
                cur_max_file_bytes.max(0) as u64,
            ) {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }
            let caption = resolve_caption(
                &pool,
                &task.chat_id,
                &client,
                peer_ref,
                &msg,
                &mut album_captions,
            )
            .await;
            if !organizer::matches_include_tags(&caption, &include_tags, &tag_mode, &blacklist) {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }
            if !organizer::matches_keywords(&caption, &keywords, &tag_mode) {
                last_message_id = mid;
                counters.skipped += 1;
                continue;
            }
            let plan = plan_download_target(
                &group_dir,
                &tag_folder_map,
                &blacklist,
                &caption,
                &meta,
                msg.id(),
            );
            let filename = plan.filename.clone();
            // 任务内已完成 / 群组已完成 / 本地已有文件：复用路径并记录 done
            let already_done = db::is_message_done(&pool, task_id, mid)
                .await
                .unwrap_or(false);
            let chat_completed = db::get_chat_completed_path(&pool, &task.chat_id, mid)
                .await
                .ok()
                .flatten();
            if already_done || chat_completed.is_some() {
                last_message_id = mid;
                let reuse = chat_completed
                    .as_ref()
                    .and_then(|p| p.as_deref())
                    .and_then(|p| complete_existing(&group_dir, Some(p), mid, meta.size))
                    .or_else(|| complete_existing(&group_dir, None, mid, meta.size));
                counters.processed += 1;
                counters.skipped += 1;
                let path_str = reuse
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                let _ = db::mark_downloaded(
                    &pool,
                    task_id,
                    mid,
                    &task.chat_id,
                    &chat_title,
                    &filename,
                    &path_str,
                    &meta.media_type,
                    meta.size as i64,
                    "done",
                    None,
                )
                .await;
                if counters.processed % 25 == 0 {
                    let _ = db::patch_task(
                        &pool,
                        task_id,
                        &TaskPatch {
                            last_message_id: Some(last_message_id),
                            processed_count: Some(counters.processed),
                            downloaded_count: Some(counters.downloaded),
                            failed_count: Some(counters.failed),
                            skipped_count: Some(counters.skipped),
                            ..Default::default()
                        },
                    )
                    .await;
                }
                continue;
            }
            let msg_tags = plan.msg_tags.clone();
            if !msg_tags.is_empty() {
                runtime_groups.push(msg_tags.clone());
            }
            let parts = plan.parts.clone();
            let dir = plan.dir.clone();
            let dest = plan.dest.clone();
            let existed_complete = plan.existed_complete;
            if existed_complete {
                last_message_id = mid;
                counters.processed += 1;
                counters.skipped += 1;
                let dest_str = dest.to_string_lossy().to_string();
                let _ = db::mark_downloaded(
                    &pool,
                    task_id,
                    mid,
                    &task.chat_id,
                    &chat_title,
                    &filename,
                    &dest_str,
                    &meta.media_type,
                    meta.size as i64,
                    "done",
                    None,
                )
                .await;
                continue;
            }
            reserved_paths.insert(dest.clone());
            let _ = tokio::fs::create_dir_all(&dir).await;
            let dest_str = dest.to_string_lossy().to_string();
            last_message_id = mid;

            let delay = if delay_max > delay_min {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as f64 / 1e9)
                    .unwrap_or(0.5);
                delay_min + (delay_max - delay_min) * seed
            } else {
                delay_min
            };

            if task.test_mode {
                let body = test_placeholder(msg.id(), &caption);
                let outcome = JobOutcome {
                    msg_id: msg.id(),
                    filename: filename.clone(),
                    dest: dest_str.clone(),
                    media_type: meta.media_type.clone(),
                    size: meta.size as i64,
                    parts: parts.clone(),
                    result: match tokio::fs::write(&dest, body.as_bytes()).await {
                        Ok(_) => Ok(body.len() as u64),
                        Err(e) => Err(format!("写入测试占位失败：{e}")),
                    },
                };
                apply_outcome(
                    &pool,
                    task_id,
                    &task.chat_id,
                    &chat_title,
                    outcome,
                    &mut counters,
                    last_message_id,
                    "测试占位",
                )
                .await;
            } else {
                // 下载前登记 partial，暂停/崩溃后下次启动优先续传
                let _ = db::mark_downloaded(
                    &pool,
                    task_id,
                    mid,
                    &task.chat_id,
                    &chat_title,
                    &filename,
                    &dest_str,
                    &meta.media_type,
                    meta.size as i64,
                    "partial",
                    Some("downloading"),
                )
                .await;
                // 热改并发：并发调小时先结算已有在途任务，再提交新任务
                while jobs.len() >= concurrency {
                    if let Some(res) = jobs.join_next().await {
                        if let Ok(outcome) = res {
                            apply_outcome(
                                &pool,
                                task_id,
                                &task.chat_id,
                                &chat_title,
                                outcome,
                                &mut counters,
                                last_message_id,
                                "已下载",
                            )
                            .await;
                        }
                    } else {
                        break;
                    }
                }
                if concurrency <= 1 {
                    let outcome = run_download_job(
                        service.clone(),
                        client.clone(),
                        task_id,
                        chat_title.clone(),
                        msg.clone(),
                        dest.clone(),
                        filename.clone(),
                        meta.clone(),
                        parts.clone(),
                        token.clone(),
                        delay,
                    )
                    .await;
                    apply_outcome(
                        &pool,
                        task_id,
                        &task.chat_id,
                        &chat_title,
                        outcome,
                        &mut counters,
                        last_message_id,
                        "已下载",
                    )
                    .await;
                } else {
                    jobs.spawn(run_download_job(
                        service.clone(),
                        client.clone(),
                        task_id,
                        chat_title.clone(),
                        msg.clone(),
                        dest.clone(),
                        filename.clone(),
                        meta.clone(),
                        parts.clone(),
                        token.clone(),
                        delay,
                    ));
                    if jobs.len() >= concurrency
                        && let Some(res) = jobs.join_next().await
                        && let Ok(outcome) = res
                    {
                        apply_outcome(
                            &pool,
                            task_id,
                            &task.chat_id,
                            &chat_title,
                            outcome,
                            &mut counters,
                            last_message_id,
                            "已下载",
                        )
                        .await;
                    }
                }
            }
            if token.is_cancelled() {
                stopped_by_cancel = true;
                break 'scan;
            }
        }
        if need_rescan {
            continue 'scan;
        }
        break 'scan;
    }

    // 等待剩余并发下载结束
    while let Some(res) = jobs.join_next().await {
        if let Ok(outcome) = res {
            apply_outcome(
                &pool,
                task_id,
                &task.chat_id,
                &chat_title,
                outcome,
                &mut counters,
                last_message_id,
                "已下载",
            )
            .await;
        }
    }

    // 合并同标签关联目录，并同步改写下载历史里的文件路径
    let mut merge_groups = index_groups.clone();
    merge_groups.extend(runtime_groups);
    let group_dir_merge = group_dir.clone();
    let blacklist_merge = blacklist.clone();
    if let Ok(moves) = tokio::task::spawn_blocking(move || {
        organizer::merge_related_tag_folders(&group_dir_merge, &merge_groups, &blacklist_merge)
    })
    .await
    {
        for (line, src, dst) in moves {
            let _ = db::rewrite_file_paths_dir_move(&pool, &src, &dst).await;
            let _ = db::append_log(&pool, task_id, &line).await;
        }
    }

    if stopped_by_cancel {
        let snapshot = service
            .inner
            .live
            .get(&task_id)
            .map(|v| v.value().clone())
            .unwrap_or_else(|| json!({"chat_title": chat_title, "current": []}));
        let mut snapshot = snapshot;
        if let Some(obj) = snapshot.as_object_mut() {
            obj.insert("phase".into(), json!("paused"));
        }
        service.inner.live.insert(task_id, snapshot);
        let _ = db::patch_task(
            &pool,
            task_id,
            &TaskPatch {
                last_message_id: Some(last_message_id),
                processed_count: Some(counters.processed),
                downloaded_count: Some(counters.downloaded),
                failed_count: Some(counters.failed),
                skipped_count: Some(counters.skipped),
                ..Default::default()
            },
        )
        .await;
        let _ = db::append_log(&pool, task_id, "已暂停下载").await;
        cleanup_temp_for_group(
            &service.inner.download_root,
            group_dir.file_name().and_then(|s| s.to_str()).unwrap_or(""),
        );
        // 暂停或停止由调用方写状态，这里不再覆盖
        return;
    }
    if test_expired {
        let _ = db::patch_task(
            &pool,
            task_id,
            &TaskPatch {
                status: Some("paused".into()),
                last_message_id: Some(last_message_id),
                processed_count: Some(counters.processed),
                downloaded_count: Some(counters.downloaded),
                failed_count: Some(counters.failed),
                skipped_count: Some(counters.skipped),
                ..Default::default()
            },
        )
        .await;
        let _ = db::append_log(&pool, task_id, "测试模式时间到，已停止（未下完整文件）").await;
        cleanup_temp_for_group(
            &service.inner.download_root,
            group_dir.file_name().and_then(|s| s.to_str()).unwrap_or(""),
        );
        return;
    }
    service.inner.live.remove(&task_id);
    cleanup_temp_for_group(
        &service.inner.download_root,
        group_dir.file_name().and_then(|s| s.to_str()).unwrap_or(""),
    );
    let done_names = db::list_done_basenames(&pool, task_id)
        .await
        .unwrap_or_default();
    let _ = cleanup_temp_group(&service.inner.download_root, &group_dir, &done_names);
    let failed_now = db::count_failed(&pool, task_id)
        .await
        .unwrap_or(counters.failed);
    counters.failed = failed_now;
    let _ = db::append_log(
        &pool,
        task_id,
        &format!(
            "任务结束：成功 {}，失败 {}，跳过 {}",
            counters.downloaded, counters.failed, counters.skipped
        ),
    )
    .await;
    if media_failed {
        let _ = db::patch_task(
            &pool,
            task_id,
            &TaskPatch {
                status: Some("failed".into()),
                last_message_id: Some(last_message_id),
                processed_count: Some(counters.processed),
                downloaded_count: Some(counters.downloaded),
                failed_count: Some(counters.failed),
                skipped_count: Some(counters.skipped),
                ..Default::default()
            },
        )
        .await;
        notify_task_event(
            &service,
            "task_failed",
            task_id,
            &chat_title,
            "任务执行失败",
            json!({ "error": "media_failed" }),
        )
        .await;
        return;
    }
    if failed_now > 0 && !hit_max_limit {
        // 仍有未完成项：置 paused 等待定时/手动继续重试，避免重复扫整群
        let _ = db::patch_task(
            &pool,
            task_id,
            &TaskPatch {
                status: Some("paused".into()),
                last_error: Some(format!("{failed_now} 条未完成待重试")),
                last_message_id: Some(last_message_id),
                processed_count: Some(counters.processed),
                downloaded_count: Some(counters.downloaded),
                failed_count: Some(counters.failed),
                skipped_count: Some(counters.skipped),
                ..Default::default()
            },
        )
        .await;
        let _ = db::append_log(
            &pool,
            task_id,
            &format!("仍有 {failed_now} 条未完成，已暂停；将定时自动重试，也可手动继续"),
        )
        .await;
        schedule_failed_retry(&service, task_id);
        return;
    }
    let _ = sqlx::query("UPDATE tasks SET last_error = NULL WHERE id = ?")
        .bind(task_id)
        .execute(&pool)
        .await;
    let _ = db::patch_task(
        &pool,
        task_id,
        &TaskPatch {
            status: Some("completed".into()),
            last_message_id: Some(last_message_id),
            processed_count: Some(counters.processed),
            downloaded_count: Some(counters.downloaded),
            failed_count: Some(counters.failed),
            skipped_count: Some(counters.skipped),
            ..Default::default()
        },
    )
    .await;
    if hit_max_limit {
        let limit = cur_max_messages.unwrap_or(0);
        let _ = db::append_log(
            &pool,
            task_id,
            &format!("已达上限 {limit} 个文件，任务完成"),
        )
        .await;
    } else {
        let _ = db::append_log(&pool, task_id, "任务完成").await;
    }
    notify_task_event(
        &service,
        "task_completed",
        task_id,
        &chat_title,
        &format!(
            "下载完成：成功 {}，失败 {}",
            counters.downloaded, counters.failed
        ),
        json!({
            "downloaded": counters.downloaded,
            "failed": counters.failed,
            "skipped": counters.skipped,
        }),
    )
    .await;
}
