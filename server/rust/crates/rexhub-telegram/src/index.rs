//! 群组文案索引：扫描消息建立标签/关键词索引，供任务标签筛选与历史队列查看。

use chrono::{FixedOffset, TimeZone};
use serde_json::json;
use sqlx::Row;
use tokio_util::sync::CancellationToken;

use crate::TelegramService;
use crate::db::{self, now_iso};
use crate::organizer;
use crate::tg::media_meta;

fn date_str(ts_sec: i64) -> String {
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    tz.timestamp_opt(ts_sec, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

pub fn spawn_scan(
    service: &TelegramService,
    chat_id: String,
    chat_title: String,
    full: bool,
) -> Result<(), String> {
    if let Some(t) = service.inner.scans.get(&chat_id)
        && !t.is_cancelled()
    {
        return Err("该群组已在扫描中".to_string());
    }
    let token = CancellationToken::new();
    service.inner.scans.insert(chat_id.clone(), token.clone());
    service.invalidate_tag_cache(Some(&chat_id));
    let svc = service.clone();
    let cid = chat_id.clone();
    tokio::spawn(async move {
        scan_chat(svc.clone(), cid.clone(), chat_title, full, token).await;
        svc.inner.scans.remove(&cid);
    });
    Ok(())
}

struct PendingItem {
    message_id: i64,
    grouped_id: Option<i64>,
    media_type: String,
    caption: String,
    msg_date: String,
}

fn queue_index_item(item: &PendingItem, buf: &mut Vec<db::IndexWriteItem>) {
    let tags = organizer::extract_tags(&item.caption);
    buf.push(db::IndexWriteItem {
        message_id: item.message_id,
        grouped_id: item.grouped_id.map(|g| g.to_string()),
        media_type: item.media_type.clone(),
        caption: item.caption.clone(),
        tags,
        msg_date: item.msg_date.clone(),
    });
}

async fn flush_index_writes(
    pool: &sqlx::SqlitePool,
    chat_id: &str,
    buf: &mut Vec<db::IndexWriteItem>,
) {
    if buf.is_empty() {
        return;
    }
    let items = std::mem::take(buf);
    if let Err(e) = db::write_index_batch(pool, chat_id, &items).await {
        tracing::warn!("telegram index batch write failed: {e}");
    }
}

async fn on_caption_seen(
    pool: &sqlx::SqlitePool,
    chat_id: &str,
    caption: &str,
    caption_message_id: i64,
    prev_caption_id: i64,
) -> i64 {
    let caption = caption.trim();
    if caption.is_empty() {
        return prev_caption_id;
    }
    if let Ok(updated) = db::backfill_empty_video_captions(
        pool,
        chat_id,
        caption,
        prev_caption_id,
        caption_message_id,
    )
    .await
        && !updated.is_empty()
    {
        tracing::info!(
            "telegram index next-caption rule: chat={} caption_msg={} filled={}",
            chat_id,
            caption_message_id,
            updated.len()
        );
    }
    caption_message_id
}

async fn lookup_album_caption(
    client: &grammers_client::Client,
    peer_ref: grammers_client::session::types::PeerRef,
    message_id: i32,
    grouped_id: i64,
) -> String {
    let start = (message_id - 12).max(1);
    let end = message_id + 12;
    let ids: Vec<i32> = (start..=end).collect();
    let Ok(msgs) = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        client.get_messages_by_id(peer_ref, &ids),
    )
    .await
    else {
        return String::new();
    };
    let Ok(msgs) = msgs else {
        return String::new();
    };
    for m in msgs.into_iter().flatten() {
        if m.grouped_id() != Some(grouped_id) {
            continue;
        }
        let t = m.text().to_string();
        if !t.trim().is_empty() {
            return t;
        }
    }
    String::new()
}

pub async fn scan_chat(
    service: TelegramService,
    chat_id: String,
    chat_title: String,
    full: bool,
    token: CancellationToken,
) {
    service.invalidate_tag_cache(Some(&chat_id));
    let Ok(pool) = service.db().await else {
        return;
    };
    let pool = pool.clone();
    let Ok(cid_num) = chat_id.parse::<i64>() else {
        return;
    };
    let (client, peer_ref) = match service.inner.tg.peer_ref(cid_num).await {
        Ok(x) => x,
        Err(e) => {
            let _ = sqlx::query(
                "UPDATE chat_index_meta SET status='failed', last_error=?, updated_at=? WHERE chat_id=?",
            )
            .bind(&e)
            .bind(now_iso())
            .bind(&chat_id)
            .execute(&pool)
            .await;
            return;
        }
    };
    if full {
        let _ = db::clear_chat_index(&pool, &chat_id).await;
    }
    let now = now_iso();
    let _ = sqlx::query(
        r#"INSERT INTO chat_index_meta(chat_id, chat_title, status, updated_at)
           VALUES (?, ?, 'scanning', ?)
           ON CONFLICT(chat_id) DO UPDATE SET
             chat_title = CASE WHEN excluded.chat_title != '' THEN excluded.chat_title ELSE chat_index_meta.chat_title END,
             status = 'scanning', last_error = NULL, updated_at = excluded.updated_at"#,
    )
    .bind(&chat_id)
    .bind(&chat_title)
    .bind(&now)
    .execute(&pool)
    .await;

    let meta_row = sqlx::query(
        "SELECT last_message_id, scanned_count, media_count FROM chat_index_meta WHERE chat_id = ?",
    )
    .bind(&chat_id)
    .fetch_optional(&pool)
    .await
    .ok()
    .flatten();
    let (meta_last, meta_scanned): (i64, i64) = match &meta_row {
        Some(r) => (r.get("last_message_id"), r.get("scanned_count")),
        None => (0, 0),
    };
    let mut min_id = if full { 0 } else { meta_last };
    let mut scanned = if full { 0 } else { meta_scanned };
    let mut max_seen_id = min_id;
    let mut media_count = if full {
        0
    } else {
        db::count_media_index(&pool, &chat_id).await.unwrap_or(0)
    };
    let mut prev_caption_id = if full {
        0
    } else {
        db::get_last_caption_message_id(&pool, &chat_id)
            .await
            .unwrap_or(0)
    };
    let cfg = crate::load_config(&service.inner.state).await;
    let max_flood_wait = cfg.max_flood_wait.max(30) as u64;

    let mut album_captions: std::collections::HashMap<i64, String> =
        std::collections::HashMap::new();
    let mut pending_album: std::collections::HashMap<i64, Vec<PendingItem>> =
        std::collections::HashMap::new();
    let mut written: std::collections::HashSet<i64> = std::collections::HashSet::new();
    let mut write_buf: Vec<db::IndexWriteItem> = Vec::new();
    let mut failed_error: Option<String> = None;

    'scan: loop {
        if token.is_cancelled() {
            break;
        }
        let mut iter = client.iter_messages(peer_ref).reverse(true);
        if min_id > 0 {
            iter = iter.offset_id(min_id.min(i32::MAX as i64) as i32);
        }
        loop {
            if token.is_cancelled() {
                break 'scan;
            }
            let next = tokio::select! {
                _ = token.cancelled() => break 'scan,
                r = iter.next() => r,
            };
            let msg = match next {
                Ok(Some(m)) => m,
                Ok(None) => break 'scan,
                Err(e) => {
                    let err_s = e.to_string();
                    if let Some(seconds) = crate::tg::parse_flood_wait(&err_s) {
                        let wait_s = (seconds + 1).min(max_flood_wait);
                        let _ = sqlx::query(
                            "UPDATE chat_index_meta SET last_error=?, scanned_count=?, media_count=?, last_message_id=?, last_caption_id=?, updated_at=? WHERE chat_id=?",
                        )
                        .bind(format!("FloodWait {wait_s}s，等待中"))
                        .bind(scanned)
                        .bind(media_count)
                        .bind(max_seen_id)
                        .bind(prev_caption_id)
                        .bind(now_iso())
                        .bind(&chat_id)
                        .execute(&pool)
                        .await;
                        if max_seen_id > min_id {
                            min_id = max_seen_id;
                        }
                        let cancelled = tokio::select! {
                            _ = token.cancelled() => true,
                            _ = tokio::time::sleep(std::time::Duration::from_secs(wait_s)) => false,
                        };
                        if cancelled {
                            break 'scan;
                        }
                        continue 'scan;
                    }
                    failed_error = Some(format!("读取消息失败：{err_s}"));
                    break 'scan;
                }
            };
            let mid = msg.id() as i64;
            if mid <= min_id {
                continue;
            }
            scanned += 1;
            if mid > max_seen_id {
                max_seen_id = mid;
            }

            let text = msg.text().to_string();
            let Some(meta) = media_meta(&msg) else {
                if !text.trim().is_empty() {
                    flush_index_writes(&pool, &chat_id, &mut write_buf).await;
                    prev_caption_id =
                        on_caption_seen(&pool, &chat_id, &text, mid, prev_caption_id).await;
                }
                if scanned % 80 == 0 {
                    let _ = sqlx::query(
                        "UPDATE chat_index_meta SET last_message_id=?, scanned_count=?, media_count=?, last_caption_id=?, updated_at=? WHERE chat_id=?",
                    )
                    .bind(max_seen_id)
                    .bind(scanned)
                    .bind(media_count)
                    .bind(prev_caption_id)
                    .bind(now_iso())
                    .bind(&chat_id)
                    .execute(&pool)
                    .await;
                }
                continue;
            };
            let grouped = msg.grouped_id();
            let mut caption = text.clone();
            if let Some(gid) = grouped
                && !caption.trim().is_empty()
            {
                if album_captions.len() > 800 {
                    album_captions.clear();
                }
                album_captions.insert(gid, caption.clone());
            }
            if caption.trim().is_empty()
                && let Some(gid) = grouped
            {
                caption = album_captions.get(&gid).cloned().unwrap_or_default();
            }
            let item = PendingItem {
                message_id: mid,
                grouped_id: grouped,
                media_type: meta.media_type.clone(),
                caption: caption.clone(),
                msg_date: date_str(msg.date().as_second()),
            };

            if let Some(gid) = grouped
                && item.caption.trim().is_empty()
            {
                let pending = pending_album.entry(gid).or_default();
                pending.push(item);
                if pending.len() == 1 {
                    let cap = lookup_album_caption(&client, peer_ref, msg.id(), gid).await;
                    if !cap.trim().is_empty() {
                        album_captions.insert(gid, cap.clone());
                        for mut p in pending_album.remove(&gid).unwrap_or_default() {
                            p.caption = cap.clone();
                            if written.insert(p.message_id) {
                                media_count += 1;
                            }
                            queue_index_item(&p, &mut write_buf);
                        }
                        flush_index_writes(&pool, &chat_id, &mut write_buf).await;
                        prev_caption_id =
                            on_caption_seen(&pool, &chat_id, &cap, mid, prev_caption_id).await;
                    }
                }
            } else {
                if let Some(gid) = grouped
                    && !item.caption.trim().is_empty()
                {
                    album_captions.insert(gid, item.caption.clone());
                    for mut p in pending_album.remove(&gid).unwrap_or_default() {
                        p.caption = item.caption.clone();
                        if written.insert(p.message_id) {
                            media_count += 1;
                        }
                        queue_index_item(&p, &mut write_buf);
                    }
                }
                if written.insert(item.message_id) {
                    media_count += 1;
                }
                queue_index_item(&item, &mut write_buf);
                if !item.caption.trim().is_empty() {
                    flush_index_writes(&pool, &chat_id, &mut write_buf).await;
                    prev_caption_id =
                        on_caption_seen(&pool, &chat_id, &item.caption, mid, prev_caption_id).await;
                } else if write_buf.len() >= 80 {
                    flush_index_writes(&pool, &chat_id, &mut write_buf).await;
                }
            }
            if scanned % 80 == 0 {
                let _ = sqlx::query(
                    "UPDATE chat_index_meta SET last_message_id=?, scanned_count=?, media_count=?, last_caption_id=?, updated_at=? WHERE chat_id=?",
                )
                .bind(max_seen_id)
                .bind(scanned)
                .bind(media_count)
                .bind(prev_caption_id)
                .bind(now_iso())
                .bind(&chat_id)
                .execute(&pool)
                .await;
            }
        }
    }

    // 未找到文案的相册成员兜底落库
    for (gid, items) in pending_album.drain() {
        let cap = album_captions.get(&gid).cloned().unwrap_or_default();
        for mut p in items {
            p.caption = cap.clone();
            if written.insert(p.message_id) {
                media_count += 1;
            }
            queue_index_item(&p, &mut write_buf);
        }
    }
    flush_index_writes(&pool, &chat_id, &mut write_buf).await;
    if let Some(err) = failed_error {
        let _ = sqlx::query(
            r#"UPDATE chat_index_meta SET status='failed', last_error=?, last_message_id=?,
                 scanned_count=?, media_count=?, last_caption_id=?, updated_at=? WHERE chat_id=?"#,
        )
        .bind(&err)
        .bind(max_seen_id)
        .bind(scanned)
        .bind(media_count)
        .bind(prev_caption_id)
        .bind(now_iso())
        .bind(&chat_id)
        .execute(&pool)
        .await;
        service.invalidate_tag_cache(Some(&chat_id));
        return;
    }
    let exact_media = db::count_media_index(&pool, &chat_id)
        .await
        .unwrap_or(media_count);
    if token.is_cancelled() {
        let _ = sqlx::query(
            r#"UPDATE chat_index_meta SET status='idle', last_error='已停止', last_message_id=?,
                 scanned_count=?, media_count=?, last_caption_id=?, updated_at=? WHERE chat_id=?"#,
        )
        .bind(max_seen_id)
        .bind(scanned)
        .bind(exact_media)
        .bind(prev_caption_id)
        .bind(now_iso())
        .bind(&chat_id)
        .execute(&pool)
        .await;
    } else {
        let _ = sqlx::query(
            r#"UPDATE chat_index_meta SET status='idle', last_error=NULL, last_scan_at=?,
                 last_message_id=?, scanned_count=?, media_count=?, last_caption_id=?, updated_at=?
               WHERE chat_id=?"#,
        )
        .bind(now_iso())
        .bind(max_seen_id)
        .bind(scanned)
        .bind(exact_media)
        .bind(prev_caption_id)
        .bind(now_iso())
        .bind(&chat_id)
        .execute(&pool)
        .await;
    }
    service.invalidate_tag_cache(Some(&chat_id));
    if !token.is_cancelled() {
        notify_index_chat(&service, &chat_id);
    }
}

pub async fn index_meta_json(service: &TelegramService, chat_id: &str) -> serde_json::Value {
    let Ok(pool) = service.db().await else {
        return json!({"ok": false, "message": "数据库不可用"});
    };
    let row = sqlx::query("SELECT * FROM chat_index_meta WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let scanning = service
        .inner
        .scans
        .get(chat_id)
        .map(|t| !t.is_cancelled())
        .unwrap_or(false);
    let (
        chat_title,
        last_scan_at,
        last_message_id,
        media_count,
        scanned_count,
        status,
        last_error,
        auto_incremental,
        auto_interval_min,
    ) = match row {
        Some(r) => (
            r.get::<String, _>("chat_title"),
            r.get::<Option<String>, _>("last_scan_at"),
            r.get::<i64, _>("last_message_id"),
            r.get::<i64, _>("media_count"),
            r.get::<i64, _>("scanned_count"),
            r.get::<String, _>("status"),
            r.get::<Option<String>, _>("last_error"),
            r.get::<i64, _>("auto_incremental") != 0,
            r.get::<i64, _>("auto_interval_min"),
        ),
        None => (
            String::new(),
            None,
            0,
            0,
            0,
            "idle".to_string(),
            None,
            false,
            60,
        ),
    };
    json!({
        "ok": true,
        "chat_id": chat_id,
        "chat_title": chat_title,
        "last_scan_at": last_scan_at,
        "last_message_id": last_message_id,
        "media_count": media_count,
        "scanned_count": scanned_count,
        "status": if scanning { "scanning" } else { status.as_str() },
        "scanning": scanning,
        "last_error": last_error,
        "auto_incremental": auto_incremental,
        "auto_interval_min": auto_interval_min,
    })
}

/// 拉取群组最新消息 ID（失败返回 0）。
pub async fn chat_latest_message_id(service: &TelegramService, chat_id: &str) -> i64 {
    let Ok(cid_num) = chat_id.parse::<i64>() else {
        return 0;
    };
    let Ok((client, peer_ref)) = service.inner.tg.peer_ref(cid_num).await else {
        return 0;
    };
    let res = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let mut iter = client.iter_messages(peer_ref).limit(1);
        iter.next().await
    })
    .await;
    match res {
        Ok(Ok(Some(m))) => m.id() as i64,
        _ => 0,
    }
}

/// 评估索引覆盖率：本地高水位与群最新消息对比。
pub async fn assess_index_coverage(service: &TelegramService, chat_id: &str) -> serde_json::Value {
    let meta = index_meta_json(service, chat_id).await;
    let media_count = meta
        .get("media_count")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let indexed_last = meta
        .get("last_message_id")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let last_scan_at = meta.get("last_scan_at").cloned().unwrap_or(json!(null));
    let status = meta
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("idle")
        .to_string();
    let chat_latest = chat_latest_message_id(service, chat_id).await;
    let (complete, action, reason, behind) = if chat_latest <= 0 {
        if last_scan_at.is_string() || media_count > 0 || indexed_last > 0 {
            (true, "none", "无法核对群最新消息，沿用现有索引", 0)
        } else {
            (false, "full", "尚未建立索引", 0)
        }
    } else if status == "failed" && media_count <= 0 && indexed_last <= 0 {
        (false, "full", "索引出错且无可用数据", chat_latest)
    } else if indexed_last <= 0 && media_count <= 0 && !last_scan_at.is_string() {
        (false, "full", "尚未建立索引", chat_latest)
    } else if indexed_last < chat_latest {
        let behind = chat_latest - indexed_last;
        (
            false,
            if indexed_last > 0 || media_count > 0 {
                "incremental"
            } else {
                "full"
            },
            "索引未覆盖全群",
            behind,
        )
    } else {
        (true, "none", "索引已覆盖当前可访问的全部消息", 0)
    };
    json!({
        "ok": true,
        "chat_id": chat_id,
        "indexed_last": indexed_last,
        "chat_latest": chat_latest,
        "behind": behind,
        "media_count": media_count,
        "complete": complete,
        "action": action,
        "reason": reason,
    })
}

pub async fn index_overview_json(service: &TelegramService, chat_id: &str) -> serde_json::Value {
    let meta = index_meta_json(service, chat_id).await;
    let coverage = assess_index_coverage(service, chat_id).await;
    let tags = index_tags_json(service, chat_id).await;
    json!({
        "ok": true,
        "meta": meta,
        "coverage": coverage,
        "tags": tags.get("tags").cloned().unwrap_or_else(|| json!([])),
        "bundles": tags.get("bundles").cloned().unwrap_or_else(|| json!([])),
        "related": tags.get("related").cloned().unwrap_or_else(|| json!({})),
        "manual_links": tags.get("manual_links").cloned().unwrap_or_else(|| json!([])),
    })
}

/// 后台自动增量扫描循环：按各群组 auto_interval_min 定时触发。
pub async fn auto_scan_loop(service: TelegramService) {
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    loop {
        let Ok(pool) = service.db().await else {
            tokio::time::sleep(std::time::Duration::from_secs(45)).await;
            continue;
        };
        if let Ok(rows) = db::list_auto_index_chats(pool).await
            && !rows.is_empty()
        {
            let mut connected: Option<bool> = None;
            let now = chrono::Utc::now();
            for (chat_id, chat_title, last_scan_at, interval_min) in rows {
                if service
                    .inner
                    .scans
                    .get(&chat_id)
                    .is_some_and(|t| !t.is_cancelled())
                {
                    continue;
                }
                let interval = interval_min.clamp(5, 24 * 60);
                if let Some(raw) = last_scan_at.as_deref()
                    && let Ok(last) = chrono::DateTime::parse_from_rfc3339(raw)
                    && (now - last.with_timezone(&chrono::Utc)).num_seconds() < interval * 60
                {
                    continue;
                }
                let is_connected = match connected {
                    Some(v) => v,
                    None => {
                        let v = service
                            .inner
                            .tg
                            .status()
                            .await
                            .get("authorized")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        connected = Some(v);
                        v
                    }
                };
                if !is_connected {
                    break;
                }
                let _ = spawn_scan(&service, chat_id, chat_title, false);
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(45)).await;
    }
}

/// 索引/标签变化后通知该群组监控任务。
pub fn notify_index_chat(service: &TelegramService, chat_id: &str) {
    *service
        .inner
        .index_chat_ver
        .entry(chat_id.to_string())
        .or_insert(0) += 1;
    service.chat_notify(chat_id).notify_waiters();
    service.invalidate_task_counts(None);
}

/// 全局配置（如标签黑名单）变化后通知所有监控任务。
pub fn notify_index_all(service: &TelegramService) {
    service
        .inner
        .index_global_ver
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    for entry in service.inner.chat_notify.iter() {
        entry.value().notify_waiters();
    }
    service.invalidate_task_counts(None);
}

pub fn index_bump_state(service: &TelegramService, chat_id: &str) -> (u64, u64) {
    let chat_ver = service
        .inner
        .index_chat_ver
        .get(chat_id)
        .map(|v| *v)
        .unwrap_or(0);
    let global_ver = service
        .inner
        .index_global_ver
        .load(std::sync::atomic::Ordering::SeqCst);
    (chat_ver, global_ver)
}

const TAG_CACHE_TTL_SECS: u64 = 300;

pub async fn index_tags_json(service: &TelegramService, chat_id: &str) -> serde_json::Value {
    if let Some(entry) = service.inner.tag_cache.get(chat_id)
        && entry.0.elapsed() < std::time::Duration::from_secs(TAG_CACHE_TTL_SECS)
    {
        return entry.1.clone();
    }
    let value = build_index_tags_json(service, chat_id).await;
    if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        service.inner.tag_cache.insert(
            chat_id.to_string(),
            (std::time::Instant::now(), value.clone()),
        );
    }
    value
}

async fn build_index_tags_json(service: &TelegramService, chat_id: &str) -> serde_json::Value {
    let Ok(pool) = service.db().await else {
        return json!({"ok": false, "tags": [], "bundles": [], "manual_links": [], "blacklist": []});
    };
    let blacklist = crate::load_blacklist(&service.inner.state).await;
    let rows = sqlx::query(
        "SELECT tag, COUNT(1) AS cnt FROM chat_tag_map WHERE chat_id = ? GROUP BY tag ORDER BY cnt DESC, tag ASC",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let tags: Vec<serde_json::Value> = rows
        .iter()
        .filter_map(|r| {
            let tag = r.get::<String, _>("tag");
            if tag.trim().is_empty() || blacklist.contains(&tag.trim().to_lowercase()) {
                return None;
            }
            Some(json!({
                "tag": tag,
                "count": r.get::<i64, _>("cnt"),
            }))
        })
        .collect();
    let manual_links = db::load_manual_tag_links(pool, chat_id)
        .await
        .unwrap_or_default();
    let mut related = serde_json::Map::new();
    let mut bundles: Vec<serde_json::Value> = Vec::new();
    if let Ok(groups) = db::load_tag_groups(pool, chat_id).await {
        let mut relation_groups = groups.clone();
        relation_groups.extend(manual_links.iter().cloned());
        let mut uf = organizer::build_tag_uf_from_tag_groups(&relation_groups, &blacklist);
        for members in uf.components() {
            for m in &members {
                let others: Vec<String> = members
                    .iter()
                    .filter(|x| !x.eq_ignore_ascii_case(m))
                    .cloned()
                    .collect();
                if !others.is_empty() {
                    related.insert(m.clone(), json!(others));
                }
            }
        }
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut display: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for group in &groups {
            let cleaned = organizer::strip_relation_blacklist(group, &blacklist);
            if cleaned.len() < 2 {
                continue;
            }
            let mut key_parts: Vec<String> = cleaned.iter().map(|t| t.to_lowercase()).collect();
            key_parts.sort();
            key_parts.dedup();
            if key_parts.len() < 2 {
                continue;
            }
            let key = key_parts.join("\u{1f}");
            *counts.entry(key.clone()).or_insert(0) += 1;
            display.entry(key).or_insert_with(|| cleaned.join("\u{1f}"));
        }
        let mut manual_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        for link in &manual_links {
            let cleaned = organizer::strip_relation_blacklist(link, &blacklist);
            if cleaned.len() < 2 {
                continue;
            }
            let mut key_parts: Vec<String> = cleaned.iter().map(|t| t.to_lowercase()).collect();
            key_parts.sort();
            key_parts.dedup();
            if key_parts.len() < 2 {
                continue;
            }
            let key = key_parts.join("\u{1f}");
            manual_keys.insert(key.clone());
            let cur = *counts.get(&key).unwrap_or(&0);
            let next = if cur == 0 { 2 } else { cur * 2 };
            counts.insert(key.clone(), next);
            display.entry(key).or_insert_with(|| cleaned.join("\u{1f}"));
        }
        let mut list: Vec<(String, usize, Vec<String>)> = counts
            .into_iter()
            .map(|(key, count)| {
                let tags = display
                    .get(&key)
                    .cloned()
                    .unwrap_or_default()
                    .split('\u{1f}')
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                (key, count, tags)
            })
            .collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        bundles = list
            .into_iter()
            .take(400)
            .map(|(key, count, tags)| {
                let mut item = json!({"tags": tags, "count": count});
                if manual_keys.contains(&key) {
                    item["manual"] = json!(true);
                }
                item
            })
            .collect();
    }
    let mut bl_list: Vec<String> = blacklist.into_iter().collect();
    bl_list.sort();
    json!({
        "ok": true,
        "tags": tags,
        "bundles": bundles,
        "related": related,
        "manual_links": manual_links,
        "blacklist": bl_list
    })
}

pub async fn index_tag_suggest_json(
    service: &TelegramService,
    chat_id: &str,
    q: &str,
    limit: i64,
) -> serde_json::Value {
    let base = index_tags_json(service, chat_id).await;
    let related = base.get("related").cloned().unwrap_or_else(|| json!({}));
    let query = q.trim().trim_start_matches('#').to_lowercase();
    let mut list: Vec<(String, i64, bool)> = Vec::new();
    if let Some(arr) = base.get("tags").and_then(|v| v.as_array()) {
        for it in arr {
            let tag = it.get("tag").and_then(|v| v.as_str()).unwrap_or("");
            let count = it.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
            if tag.is_empty() {
                continue;
            }
            let low = tag.to_lowercase();
            if !query.is_empty() && !low.contains(&query) {
                continue;
            }
            list.push((tag.to_string(), count, low.starts_with(&query)));
        }
    }
    list.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    let limit = limit.clamp(1, 50) as usize;
    let out: Vec<serde_json::Value> = list
        .into_iter()
        .take(limit)
        .map(|(tag, count, _)| {
            let rel = related
                .get(&tag)
                .or_else(|| related.get(tag.to_lowercase()))
                .cloned()
                .unwrap_or_else(|| json!([]));
            json!({"tag": tag, "count": count, "related": rel})
        })
        .collect();
    json!({"ok": true, "tags": out})
}

pub async fn index_tag_related_json(
    service: &TelegramService,
    chat_id: &str,
    tag: &str,
) -> serde_json::Value {
    let base = index_tags_json(service, chat_id).await;
    let name = organizer::normalize_tag_name(tag);
    let related = base
        .get("related")
        .and_then(|v| v.as_object())
        .and_then(|m| {
            m.get(&name)
                .or_else(|| m.get(&name.to_lowercase()))
                .cloned()
        })
        .unwrap_or_else(|| json!([]));
    json!({"ok": true, "tag": name, "related": related})
}

#[allow(clippy::too_many_arguments)]
pub async fn index_items_json(
    service: &TelegramService,
    chat_id: &str,
    tags: &[String],
    tag_mode: &str,
    q: &str,
    limit: i64,
    offset: i64,
) -> serde_json::Value {
    let Ok(pool) = service.db().await else {
        return json!({"ok": false, "items": [], "total": 0});
    };
    let tags: Vec<String> = organizer::normalize_tag_list(&json!(tags));
    let mode = if tag_mode.trim().eq_ignore_ascii_case("all") {
        "all"
    } else {
        "any"
    };
    let query = q.trim();
    let q_like = format!("%{query}%");
    let push_filters = |qb: &mut sqlx::QueryBuilder<'_, sqlx::Sqlite>| {
        if !query.is_empty() {
            qb.push(" AND m.caption LIKE ");
            qb.push_bind(q_like.clone());
        }
        if !tags.is_empty() {
            if mode == "all" {
                for t in &tags {
                    qb.push(
                        " AND m.message_id IN (SELECT tm.message_id FROM chat_tag_map tm WHERE tm.chat_id = ",
                    );
                    qb.push_bind(chat_id.to_string());
                    qb.push(" AND lower(tm.tag) = lower(");
                    qb.push_bind(t.clone());
                    qb.push("))");
                }
            } else {
                qb.push(
                    " AND m.message_id IN (SELECT tm.message_id FROM chat_tag_map tm WHERE tm.chat_id = ",
                );
                qb.push_bind(chat_id.to_string());
                qb.push(" AND lower(tm.tag) IN (");
                let mut sep = qb.separated(", ");
                for t in &tags {
                    sep.push_bind(t.to_lowercase());
                }
                sep.push_unseparated("))");
            }
        }
    };
    let mut rows_qb = sqlx::QueryBuilder::new(
        "SELECT m.message_id, m.media_type, m.caption, m.tags, m.msg_date, m.grouped_id FROM chat_media_index m WHERE m.chat_id = ",
    );
    rows_qb.push_bind(chat_id.to_string());
    push_filters(&mut rows_qb);
    rows_qb.push(" ORDER BY m.message_id DESC LIMIT ");
    rows_qb.push_bind(limit);
    rows_qb.push(" OFFSET ");
    rows_qb.push_bind(offset);
    let rows = rows_qb.build().fetch_all(pool).await.unwrap_or_default();
    let mut count_qb =
        sqlx::QueryBuilder::new("SELECT COUNT(1) FROM chat_media_index m WHERE m.chat_id = ");
    count_qb.push_bind(chat_id.to_string());
    push_filters(&mut count_qb);
    let total: i64 = count_qb
        .build_query_scalar()
        .fetch_one(pool)
        .await
        .unwrap_or(0);
    let items: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            let tags_val: serde_json::Value = r
                .get::<String, _>("tags")
                .parse::<serde_json::Value>()
                .unwrap_or_else(|_| json!([]));
            json!({
                "message_id": r.get::<i64, _>("message_id"),
                "media_type": r.get::<Option<String>, _>("media_type"),
                "caption": r.get::<String, _>("caption"),
                "tags": tags_val,
                "msg_date": r.get::<Option<String>, _>("msg_date"),
                "grouped_id": r.get::<Option<String>, _>("grouped_id"),
            })
        })
        .collect();
    json!({"ok": true, "items": items, "total": total, "limit": limit, "offset": offset})
}

pub fn _unused(_: &db::ArchivedTask) {}
