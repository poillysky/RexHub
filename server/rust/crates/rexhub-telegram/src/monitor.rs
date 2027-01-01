//! 本地索引监控任务执行器。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use grammers_client::message::Message;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::db::{self, TaskPatch};
use crate::downloader::{JobOutcome, run_download_job};
use crate::progress::cleanup_temp_for_group;
use crate::tasks::{Counters, apply_outcome, parse_date_bound};
use crate::{TelegramService, organizer, tg::media_meta};

pub(crate) struct MonitorCtx {
    pub(crate) service: TelegramService,
    pub(crate) pool: sqlx::SqlitePool,
    pub(crate) task: db::ArchivedTask,
    pub(crate) task_id: i64,
    pub(crate) client: grammers_client::Client,
    pub(crate) peer_ref: grammers_client::session::types::PeerRef,
    pub(crate) chat_title: String,
    pub(crate) group_dir: PathBuf,
    pub(crate) blacklist: HashSet<String>,
    pub(crate) index_groups: Vec<Vec<String>>,
    pub(crate) tag_folder_map: HashMap<String, String>,
    pub(crate) token: CancellationToken,
}

fn monitor_idle_live(ctx: &MonitorCtx) {
    ctx.service.inner.live.insert(
        ctx.task_id,
        json!({
            "phase": "monitor",
            "chat_title": ctx.chat_title,
            "current": [],
        }),
    );
}

async fn process_monitor_gaps(
    ctx: &MonitorCtx,
    gaps: Vec<db::GapRow>,
    counters: &mut Counters,
    concurrency: usize,
    delay_min: f64,
    delay_max: f64,
    runtime_groups: &mut Vec<Vec<String>>,
) {
    let concurrency = concurrency.clamp(1, 8);
    let mut reserved_paths: HashSet<PathBuf> = HashSet::new();
    let mut jobs: tokio::task::JoinSet<JobOutcome> = tokio::task::JoinSet::new();
    let keep_last = ctx.task.last_message_id;
    let file_formats = ctx.task.file_formats.clone();
    for chunk in gaps.chunks(80) {
        if ctx.token.is_cancelled() {
            break;
        }
        let ids: Vec<i32> = chunk.iter().map(|g| g.message_id as i32).collect();
        let Ok(msgs) = ctx.client.get_messages_by_id(ctx.peer_ref, &ids).await else {
            let _ = db::append_log(&ctx.pool, ctx.task_id, "监控批量读取消息失败").await;
            continue;
        };
        let by_id: HashMap<i32, Message> =
            msgs.into_iter().flatten().map(|m| (m.id(), m)).collect();
        for gap in chunk {
            if ctx.token.is_cancelled() {
                break;
            }
            let mid = gap.message_id;
            let Some(msg) = by_id.get(&(mid as i32)) else {
                counters.failed += 1;
                let _ = db::mark_downloaded(
                    &ctx.pool,
                    ctx.task_id,
                    mid,
                    &ctx.task.chat_id,
                    &ctx.chat_title,
                    "",
                    "",
                    gap.media_type.as_deref().unwrap_or(""),
                    0,
                    "failed",
                    Some("消息不存在或不可访问"),
                )
                .await;
                continue;
            };
            let Some(meta) = media_meta(msg) else {
                counters.skipped += 1;
                continue;
            };
            if !organizer::matches_file_formats(&meta.ext, &meta.media_type, &file_formats) {
                counters.skipped += 1;
                continue;
            }
            if !organizer::matches_file_size(
                meta.size,
                ctx.task.min_file_bytes.max(0) as u64,
                ctx.task.max_file_bytes.max(0) as u64,
            ) {
                counters.skipped += 1;
                continue;
            }
            let caption = if gap.caption.trim().is_empty() {
                msg.text().to_string()
            } else {
                gap.caption.clone()
            };
            let plan = crate::tasks::plan_download_target(
                &ctx.group_dir,
                &ctx.tag_folder_map,
                &ctx.blacklist,
                &caption,
                &meta,
                msg.id(),
            );
            let filename = plan.filename;
            let msg_tags = plan.msg_tags;
            if !msg_tags.is_empty() {
                runtime_groups.push(msg_tags);
            }
            let parts = plan.parts;
            let dir = plan.dir;
            let dest = plan.dest;
            let existed_complete = plan.existed_complete;
            if existed_complete {
                counters.processed += 1;
                counters.skipped += 1;
                let dest_str = dest.to_string_lossy().to_string();
                let _ = db::mark_downloaded(
                    &ctx.pool,
                    ctx.task_id,
                    mid,
                    &ctx.task.chat_id,
                    &ctx.chat_title,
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
            if reserved_paths.contains(&dest) {
                continue;
            }
            reserved_paths.insert(dest.clone());
            let _ = tokio::fs::create_dir_all(&dir).await;
            let delay = if delay_max > delay_min {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as f64 / 1e9)
                    .unwrap_or(0.5);
                delay_min + (delay_max - delay_min) * seed
            } else {
                delay_min
            };
            if ctx.task.test_mode {
                let body = format!(
                    "TEST_PLACEHOLDER\nmessage_id={}\ncaption={}\n",
                    msg.id(),
                    caption
                );
                let outcome = JobOutcome {
                    msg_id: msg.id(),
                    filename: filename.clone(),
                    dest: dest.to_string_lossy().to_string(),
                    media_type: meta.media_type.clone(),
                    size: meta.size as i64,
                    parts,
                    result: match tokio::fs::write(&dest, body.as_bytes()).await {
                        Ok(_) => Ok(body.len() as u64),
                        Err(e) => Err(format!("写入测试占位失败：{e}")),
                    },
                };
                apply_outcome(
                    &ctx.pool,
                    ctx.task_id,
                    &ctx.task.chat_id,
                    &ctx.chat_title,
                    outcome,
                    counters,
                    keep_last,
                    "测试占位",
                )
                .await;
                continue;
            }
            let job = run_download_job(
                ctx.service.clone(),
                ctx.client.clone(),
                ctx.task_id,
                ctx.chat_title.clone(),
                msg.clone(),
                dest,
                filename,
                meta,
                parts,
                ctx.token.clone(),
                delay,
            );
            if concurrency <= 1 {
                let outcome = job.await;
                apply_outcome(
                    &ctx.pool,
                    ctx.task_id,
                    &ctx.task.chat_id,
                    &ctx.chat_title,
                    outcome,
                    counters,
                    keep_last,
                    "已下载",
                )
                .await;
            } else {
                jobs.spawn(job);
                if jobs.len() >= concurrency
                    && let Some(res) = jobs.join_next().await
                    && let Ok(outcome) = res
                {
                    apply_outcome(
                        &ctx.pool,
                        ctx.task_id,
                        &ctx.task.chat_id,
                        &ctx.chat_title,
                        outcome,
                        counters,
                        keep_last,
                        "已下载",
                    )
                    .await;
                }
            }
        }
    }
    while let Some(res) = jobs.join_next().await {
        if let Ok(outcome) = res {
            apply_outcome(
                &ctx.pool,
                ctx.task_id,
                &ctx.task.chat_id,
                &ctx.chat_title,
                outcome,
                counters,
                keep_last,
                "已下载",
            )
            .await;
        }
    }
    let mut merge_groups = ctx.index_groups.clone();
    merge_groups.extend(runtime_groups.clone());
    let group_dir_merge = ctx.group_dir.clone();
    let blacklist_merge = ctx.blacklist.clone();
    if let Ok(moves) = tokio::task::spawn_blocking(move || {
        organizer::merge_related_tag_folders(&group_dir_merge, &merge_groups, &blacklist_merge)
    })
    .await
    {
        for (line, src, dst) in moves {
            let _ = db::rewrite_file_paths_dir_move(&ctx.pool, &src, &dst).await;
            let _ = db::append_log(&ctx.pool, ctx.task_id, &line).await;
        }
    }
    let _ = db::patch_task(
        &ctx.pool,
        ctx.task_id,
        &TaskPatch {
            status: Some("running".into()),
            last_error: None,
            processed_count: Some(counters.processed),
            downloaded_count: Some(counters.downloaded),
            failed_count: Some(counters.failed),
            skipped_count: Some(counters.skipped),
            ..Default::default()
        },
    )
    .await;
}

pub(crate) async fn run_monitor_task(
    ctx: MonitorCtx,
    mut include_tags: Vec<String>,
    mut keywords: Vec<String>,
    mut tag_mode: String,
    mut media_types: HashSet<String>,
    max_messages: Option<i64>,
    mut counters: Counters,
) {
    let downloaded_start = counters.downloaded;
    let cfg = crate::load_config(&ctx.service.inner.state).await;
    let heartbeat = Duration::from_secs(cfg.monitor_heartbeat_sec.max(60) as u64);
    let retry_interval = Duration::from_secs(cfg.failed_retry_interval_sec.max(120) as u64);
    let mut seen = crate::index::index_bump_state(&ctx.service, &ctx.task.chat_id);
    let mut first_check = true;
    let mut last_heartbeat = std::time::Instant::now();
    let mut sticky: Option<(i64, std::time::Instant)> = None;
    let mut logged_no_tags = false;
    let mut standby_logged = false;
    let mut runtime_groups: Vec<Vec<String>> = Vec::new();
    let mut filters_snapshot = (
        include_tags.clone(),
        keywords.clone(),
        media_types.clone(),
        tag_mode.clone(),
    );
    // 标签共现展开涉及全量标签组并查集，只在原始标签配置变化时重算，避免监控空转时每秒重复计算。
    let mut raw_tags_snapshot: Option<Vec<String>> = None;
    let mut expanded_tags_cache: Vec<String> = Vec::new();
    let mut expanded_more_cache = false;

    // 确保本地索引存在；首次监控任务自动触发全量索引并展示索引进度
    let meta0 = crate::index::index_meta_json(&ctx.service, &ctx.task.chat_id).await;
    let has_index = meta0
        .get("media_count")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
        > 0
        || meta0
            .get("last_scan_at")
            .and_then(serde_json::Value::as_str)
            .is_some();
    if !has_index {
        let already = ctx
            .service
            .inner
            .scans
            .get(&ctx.task.chat_id)
            .is_some_and(|t| !t.is_cancelled());
        if !already {
            let _ = crate::index::spawn_scan(
                &ctx.service,
                ctx.task.chat_id.clone(),
                ctx.chat_title.clone(),
                true,
            );
            let _ = db::append_log(&ctx.pool, ctx.task_id, "正在建立群组索引…").await;
        }
        loop {
            if ctx.token.is_cancelled() {
                let _ = db::patch_task(
                    &ctx.pool,
                    ctx.task_id,
                    &TaskPatch {
                        processed_count: Some(counters.processed),
                        downloaded_count: Some(counters.downloaded),
                        failed_count: Some(counters.failed),
                        skipped_count: Some(counters.skipped),
                        ..Default::default()
                    },
                )
                .await;
                return;
            }
            let m = crate::index::index_meta_json(&ctx.service, &ctx.task.chat_id).await;
            let scanning = m
                .get("scanning")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            ctx.service.inner.live.insert(
                ctx.task_id,
                json!({
                    "phase": "indexing",
                    "chat_title": ctx.chat_title,
                    "current": [],
                    "index": {
                        "scanned_count": m.get("scanned_count").cloned().unwrap_or(json!(0)),
                        "media_count": m.get("media_count").cloned().unwrap_or(json!(0)),
                        "last_message_id": m.get("last_message_id").cloned().unwrap_or(json!(0)),
                        "status": m.get("status").cloned().unwrap_or(json!("scanning")),
                        "last_error": m.get("last_error").cloned().unwrap_or(json!(null)),
                    }
                }),
            );
            if !scanning {
                if let Some(err) = m.get("last_error").and_then(serde_json::Value::as_str)
                    && !err.is_empty()
                {
                    let _ = db::append_log(&ctx.pool, ctx.task_id, &format!("索引建立失败：{err}"))
                        .await;
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    let _ = db::append_log(
        &ctx.pool,
        ctx.task_id,
        if include_tags.is_empty() && keywords.is_empty() {
            "进入监控 · 未选标签"
        } else {
            "进入监控"
        },
    )
    .await;
    monitor_idle_live(&ctx);
    let test_deadline = if ctx.task.test_mode && ctx.task.test_duration_sec > 0 {
        Some(std::time::Instant::now() + Duration::from_secs(ctx.task.test_duration_sec as u64))
    } else {
        None
    };

    loop {
        if let Some(deadline) = test_deadline
            && std::time::Instant::now() >= deadline
        {
            let _ = db::patch_task(
                &ctx.pool,
                ctx.task_id,
                &TaskPatch {
                    status: Some("paused".into()),
                    processed_count: Some(counters.processed),
                    downloaded_count: Some(counters.downloaded),
                    failed_count: Some(counters.failed),
                    skipped_count: Some(counters.skipped),
                    ..Default::default()
                },
            )
            .await;
            let _ = db::append_log(&ctx.pool, ctx.task_id, "测试模式时间到，已停止").await;
            return;
        }
        if ctx.token.is_cancelled() {
            let snapshot = ctx
                .service
                .inner
                .live
                .get(&ctx.task_id)
                .map(|v| v.value().clone())
                .unwrap_or_else(|| json!({"chat_title": ctx.chat_title, "current": []}));
            let mut snapshot = snapshot;
            if let Some(obj) = snapshot.as_object_mut() {
                obj.insert("phase".into(), json!("paused"));
            }
            ctx.service.inner.live.insert(ctx.task_id, snapshot);
            let _ = db::patch_task(
                &ctx.pool,
                ctx.task_id,
                &TaskPatch {
                    processed_count: Some(counters.processed),
                    downloaded_count: Some(counters.downloaded),
                    failed_count: Some(counters.failed),
                    skipped_count: Some(counters.skipped),
                    ..Default::default()
                },
            )
            .await;
            cleanup_temp_for_group(
                &ctx.service.inner.download_root,
                ctx.group_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(""),
            );
            let _ = db::append_log(&ctx.pool, ctx.task_id, "监控已暂停").await;
            return;
        }

        let fresh = db::get_task(&ctx.pool, ctx.task_id).await.ok().flatten();
        let Some(fresh) = fresh else {
            return;
        };
        let raw_tags = organizer::normalize_tag_list(&fresh.include_tags);
        let fresh_kws = organizer::normalize_keyword_list(&fresh.caption_keywords);
        let fresh_media: HashSet<String> = fresh
            .media_types
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let raw_mode = if fresh.tag_match_mode.is_empty() {
            "any".to_string()
        } else {
            fresh.tag_match_mode.clone()
        };
        let (fresh_tags, expanded_more) = if raw_tags_snapshot.as_ref() == Some(&raw_tags) {
            (expanded_tags_cache.clone(), expanded_more_cache)
        } else {
            let mut tags = raw_tags.clone();
            let mut more = false;
            if !tags.is_empty() {
                let expanded = organizer::expand_tags_via_cooccurrence(
                    &tags,
                    &ctx.index_groups,
                    &ctx.blacklist,
                );
                if expanded.len() > tags.len() {
                    tags = expanded;
                    more = true;
                }
            }
            raw_tags_snapshot = Some(raw_tags.clone());
            expanded_tags_cache = tags.clone();
            expanded_more_cache = more;
            (tags, more)
        };
        let fresh_mode = if expanded_more {
            "any".to_string()
        } else {
            raw_mode
        };
        let filters_changed = fresh_tags != filters_snapshot.0
            || fresh_kws != filters_snapshot.1
            || fresh_media != filters_snapshot.2
            || fresh_mode != filters_snapshot.3;
        if filters_changed {
            filters_snapshot = (
                fresh_tags.clone(),
                fresh_kws.clone(),
                fresh_media.clone(),
                fresh_mode.clone(),
            );
            include_tags = fresh_tags;
            keywords = fresh_kws;
            media_types = fresh_media;
            tag_mode = fresh_mode;
            sticky = None;
            first_check = true;
            standby_logged = false;
            if include_tags.is_empty() && keywords.is_empty() {
                logged_no_tags = false;
            } else {
                logged_no_tags = false;
                let _ = db::append_log(&ctx.pool, ctx.task_id, "设置已更新，开始补下").await;
            }
        }

        if let Some(limit) = max_messages
            && counters.downloaded - downloaded_start >= limit
        {
            let _ = db::patch_task(
                &ctx.pool,
                ctx.task_id,
                &TaskPatch {
                    status: Some("completed".into()),
                    last_error: None,
                    processed_count: Some(counters.processed),
                    downloaded_count: Some(counters.downloaded),
                    failed_count: Some(counters.failed),
                    skipped_count: Some(counters.skipped),
                    ..Default::default()
                },
            )
            .await;
            let _ = db::append_log(
                &ctx.pool,
                ctx.task_id,
                &format!("已达上限 {limit} 个文件，监控结束"),
            )
            .await;
            ctx.service.inner.live.remove(&ctx.task_id);
            return;
        }

        let (chat_ver, global_ver) =
            crate::index::index_bump_state(&ctx.service, &ctx.task.chat_id);
        let bumped = chat_ver > seen.0 || global_ver > seen.1;
        let cooldown_due = sticky
            .map(|(_, at)| at.elapsed() >= retry_interval)
            .unwrap_or(false);
        let heartbeat_due = last_heartbeat.elapsed() >= heartbeat;
        let should_check =
            first_check || filters_changed || bumped || cooldown_due || heartbeat_due;
        if should_check {
            last_heartbeat = std::time::Instant::now();
            seen = (chat_ver, global_ver);
            first_check = false;
            if include_tags.is_empty() && keywords.is_empty() {
                if !logged_no_tags {
                    logged_no_tags = true;
                    let _ = db::append_log(&ctx.pool, ctx.task_id, "未选标签，等待配置").await;
                }
                sticky = None;
                monitor_idle_live(&ctx);
                // 状态与计数均未变化时不重复写库，避免空转心跳频繁触发磁盘写入。
                if fresh.status != "running"
                    || fresh.last_error.is_some()
                    || fresh.processed_count != counters.processed
                    || fresh.downloaded_count != counters.downloaded
                    || fresh.failed_count != counters.failed
                    || fresh.skipped_count != counters.skipped
                {
                    let _ = db::patch_task(
                        &ctx.pool,
                        ctx.task_id,
                        &TaskPatch {
                            status: Some("running".into()),
                            last_error: None,
                            processed_count: Some(counters.processed),
                            downloaded_count: Some(counters.downloaded),
                            failed_count: Some(counters.failed),
                            skipped_count: Some(counters.skipped),
                            ..Default::default()
                        },
                    )
                    .await;
                }
            } else {
                let wanted_tags: Vec<String> = include_tags
                    .iter()
                    .map(|t| organizer::normalize_tag_name(t).to_lowercase())
                    .filter(|t| !t.is_empty() && !ctx.blacklist.contains(t))
                    .collect();
                let kw_owned: Vec<String> = keywords.clone();
                let media_list: Vec<String> = media_types.iter().cloned().collect();
                let remaining_limit = max_messages
                    .map(|l| (l - (counters.downloaded - downloaded_start)).max(0))
                    .unwrap_or(0);
                let mut gaps = db::list_index_gap_rows(
                    &ctx.pool,
                    ctx.task_id,
                    &ctx.task.chat_id,
                    &wanted_tags,
                    &tag_mode,
                    &kw_owned,
                    &tag_mode,
                    &media_list,
                    remaining_limit,
                    &fresh.download_order,
                )
                .await
                .unwrap_or_default();
                let start_date = ctx.task.start_date.as_deref().and_then(parse_date_bound);
                let end_date = ctx.task.end_date.as_deref().and_then(parse_date_bound);
                gaps.retain(|g| {
                    if ctx.task.start_message_id > 0 && g.message_id < ctx.task.start_message_id {
                        return false;
                    }
                    if let Some(end) = ctx.task.end_message_id
                        && g.message_id > end
                    {
                        return false;
                    }
                    if let Some(day) = g.msg_date.as_deref().map(|s| &s[..s.len().min(10)]) {
                        if let Some(ref sd) = start_date
                            && day < sd.as_str()
                        {
                            return false;
                        }
                        if let Some(ref ed) = end_date
                            && day > ed.as_str()
                        {
                            return false;
                        }
                    }
                    true
                });
                let pending_n = gaps.len() as i64;
                let failed_n = db::count_failed(&ctx.pool, ctx.task_id).await.unwrap_or(0);
                let sticky_blocked = sticky.is_some_and(|(cnt, _)| {
                    pending_n > 0
                        && pending_n >= cnt
                        && !bumped
                        && !filters_changed
                        && !cooldown_due
                        && failed_n <= 0
                }) || (failed_n > 0
                    && sticky.is_some()
                    && !bumped
                    && !filters_changed
                    && !cooldown_due);
                if sticky_blocked {
                    if !standby_logged {
                        standby_logged = true;
                        let wait_m = sticky
                            .map(|(_, at)| {
                                retry_interval
                                    .saturating_sub(at.elapsed())
                                    .as_secs()
                                    .div_ceil(60)
                            })
                            .unwrap_or(1);
                        let _ = db::append_log(
                            &ctx.pool,
                            ctx.task_id,
                            &format!(
                                "队列仍有 {pending_n} 条{}，待命约 {wait_m} 分钟后自动重试",
                                if failed_n > 0 {
                                    format!("·未完成 {failed_n}")
                                } else {
                                    String::new()
                                }
                            ),
                        )
                        .await;
                    }
                    monitor_idle_live(&ctx);
                } else if pending_n > 0 || failed_n > 0 {
                    standby_logged = false;
                    if sticky.is_some() && cooldown_due && !bumped {
                        let _ = db::append_log(
                            &ctx.pool,
                            ctx.task_id,
                            &format!(
                                "定时自动重试未完成/待补项{}",
                                if failed_n > 0 {
                                    format!("（未完成 {failed_n}）")
                                } else {
                                    String::new()
                                }
                            ),
                        )
                        .await;
                    }
                    if pending_n > 0 {
                        let _ = db::append_log(
                            &ctx.pool,
                            ctx.task_id,
                            &format!("待补下 {pending_n} 条"),
                        )
                        .await;
                    }
                    sticky = Some((pending_n.max(failed_n), std::time::Instant::now()));
                    let concurrency = fresh.concurrency.clamp(1, 8) as usize;
                    let dmin = fresh.delay_min.max(0.0);
                    let dmax = fresh.delay_max.max(dmin);
                    runtime_groups.clear();
                    process_monitor_gaps(
                        &ctx,
                        gaps,
                        &mut counters,
                        concurrency,
                        dmin,
                        dmax,
                        &mut runtime_groups,
                    )
                    .await;
                } else {
                    if sticky.is_some() && cooldown_due {
                        let _ = db::append_log(&ctx.pool, ctx.task_id, "定时自动重试未完成/待补项")
                            .await;
                    }
                    sticky = None;
                    standby_logged = false;
                    monitor_idle_live(&ctx);
                    if fresh.status != "running"
                        || fresh.last_error.is_some()
                        || fresh.processed_count != counters.processed
                        || fresh.downloaded_count != counters.downloaded
                        || fresh.failed_count != counters.failed
                        || fresh.skipped_count != counters.skipped
                    {
                        let _ = db::patch_task(
                            &ctx.pool,
                            ctx.task_id,
                            &TaskPatch {
                                status: Some("running".into()),
                                last_error: None,
                                processed_count: Some(counters.processed),
                                downloaded_count: Some(counters.downloaded),
                                failed_count: Some(counters.failed),
                                skipped_count: Some(counters.skipped),
                                ..Default::default()
                            },
                        )
                        .await;
                    }
                }
            }
        }

        let notify = ctx.service.chat_notify(&ctx.task.chat_id);
        tokio::select! {
            _ = ctx.token.cancelled() => {},
            _ = notify.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(1)) => {},
        }
    }
}
