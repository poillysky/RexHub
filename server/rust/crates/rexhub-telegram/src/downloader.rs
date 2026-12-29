//! 媒体下载与断点续传。

use std::path::{Path, PathBuf};
use std::time::Duration;

use grammers_client::media::Media;
use grammers_client::message::Message;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::TelegramService;
use crate::progress::{clear_active_progress, refresh_live_active, set_active_progress};

async fn wait_or_cancel(seconds: f64, token: &CancellationToken) -> bool {
    if seconds <= 0.0 {
        return false;
    }
    tokio::select! {
        _ = token.cancelled() => true,
        _ = tokio::time::sleep(Duration::from_secs_f64(seconds.min(86400.0))) => false,
    }
}

fn flatten_media(media: &Media) -> Option<&Media> {
    Some(media)
}

const DOWNLOAD_CHUNK_SIZE: u64 = 512 * 1024;

fn part_path_for(download_root: &Path, dest: &Path) -> PathBuf {
    let temp_root = download_root.with_file_name("telegram-temp");
    let rel = dest.strip_prefix(download_root).unwrap_or_else(|_| {
        Path::new(dest.file_name().unwrap_or_default())
    });
    let mut part = temp_root.join(rel);
    let name = part
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    part.set_file_name(format!("{name}.part"));
    // 旧版 .part 与目标文件同目录，迁移到临时目录
    let legacy = dest.with_file_name(format!("{name}.part"));
    if legacy.is_file() && !part.exists() {
        if let Some(parent) = part.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::rename(&legacy, &part);
    }
    part
}

pub async fn download_media_to(
    service: &TelegramService,
    client: &grammers_client::Client,
    task_id: i64,
    chat_title: &str,
    message: &Message,
    dest: &Path,
    meta: &crate::tg::MediaMeta,
    token: &CancellationToken,
) -> Result<u64, String> {
    let Some(media) = message.media() else {
        return Err("消息不包含媒体".into());
    };
    let media = flatten_media(&media).cloned().ok_or("消息不包含媒体")?;
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建目录失败：{e}"))?;
    }
    let part = part_path_for(&service.inner.download_root, dest);
    if let Some(parent) = part.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建临时目录失败：{e}"))?;
    }
    let total = meta.size;
    let mut existing = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if total > 0 && existing > total {
        let _ = tokio::fs::remove_file(&part).await;
        existing = 0;
    }
    if total > 0 && existing == total && existing > 0 {
        if dest.exists() {
            let _ = tokio::fs::remove_file(dest).await;
        }
        tokio::fs::rename(&part, dest)
            .await
            .map_err(|e| format!("保存文件失败：{e}"))?;
        return Ok(existing);
    }
    let aligned = (existing / DOWNLOAD_CHUNK_SIZE) * DOWNLOAD_CHUNK_SIZE;
    let skip = (aligned / DOWNLOAD_CHUNK_SIZE) as i32;
    let mut file = if aligned > 0 {
        let f = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .await
            .map_err(|e| format!("打开临时文件失败：{e}"))?;
        f.set_len(aligned)
            .await
            .map_err(|e| format!("截断临时文件失败：{e}"))?;
        // 重新以追加模式打开
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await
            .map_err(|e| format!("打开临时文件失败：{e}"))?
    } else {
        tokio::fs::File::create(&part)
            .await
            .map_err(|e| format!("创建文件失败：{e}"))?
    };
    let mut download = client
        .iter_download(&media)
        .chunk_size(DOWNLOAD_CHUNK_SIZE as i32)
        .skip_chunks(skip);
    let mut done = aligned;
    let mut last_pct = -1i64;
    let mut speed_ema = 0.0f64;
    let mut last_t = std::time::Instant::now();
    let mut last_emit = std::time::Instant::now();
    let mut last_emit_done = aligned;
    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    set_active_progress(
        service,
        task_id,
        message.id(),
        json!({
            "message_id": message.id(),
            "file_name": file_name,
            "bytes": aligned,
            "size": total,
            "percent": if total > 0 { (aligned as f64 * 100.0 / total as f64).min(99.0) as i64 } else { 0 },
            "speed": 0,
        }),
    );
    refresh_live_active(service, task_id, chat_title);
    loop {
        let next = tokio::select! {
            _ = token.cancelled() => {
                let _ = file.flush().await;
                clear_active_progress(service, task_id, message.id(), chat_title);
                return Err("任务已取消".into());
            }
            r = download.next() => r,
        };
        match next {
            Ok(Some(chunk)) => {
                if let Err(e) = file.write_all(&chunk).await {
                    clear_active_progress(service, task_id, message.id(), chat_title);
                    return Err(format!("写入文件失败：{e}"));
                }
                done = done.saturating_add(chunk.len() as u64);
                let now = std::time::Instant::now();
                let dt = now.duration_since(last_t).as_secs_f64();
                if dt > 0.0 {
                    let inst = chunk.len() as f64 / dt;
                    if speed_ema <= 0.0 {
                        speed_ema = inst;
                    } else {
                        speed_ema = speed_ema * 0.7 + inst * 0.3;
                    }
                }
                last_t = now;
                let pct = if total > 0 {
                    (done as f64 * 100.0 / total as f64).min(99.0) as i64
                } else {
                    0
                };
                if pct != last_pct
                    && (last_emit.elapsed().as_millis() >= 350
                        || done.saturating_sub(last_emit_done) >= 256 * 1024)
                {
                    last_pct = pct;
                    last_emit = now;
                    last_emit_done = done;
                    set_active_progress(
                        service,
                        task_id,
                        message.id(),
                        json!({
                            "message_id": message.id(),
                            "file_name": file_name,
                            "bytes": done,
                            "size": total,
                            "percent": pct,
                            "speed": speed_ema.round() as u64,
                        }),
                    );
                    refresh_live_active(service, task_id, chat_title);
                }
            }
            Ok(None) => break,
            Err(e) => {
                let _ = file.flush().await;
                clear_active_progress(service, task_id, message.id(), chat_title);
                return Err(format!("下载失败：{e}"));
            }
        }
    }
    if let Err(e) = file.flush().await {
        clear_active_progress(service, task_id, message.id(), chat_title);
        return Err(format!("写入失败：{e}"));
    }
    drop(file);
    clear_active_progress(service, task_id, message.id(), chat_title);
    if done == 0 {
        return Err("下载内容为空".into());
    }
    if total > 0 && done != total {
        return Err(format!("文件大小不一致：已下载 {done}，预期 {total}"));
    }
    if dest.exists() {
        let _ = tokio::fs::remove_file(dest).await;
    }
    if let Err(e) = tokio::fs::rename(&part, dest).await {
        return Err(format!("保存文件失败：{e}"));
    }
    Ok(done)
}

pub(crate) struct JobOutcome {
    pub(crate) msg_id: i32,
    pub(crate) filename: String,
    pub(crate) dest: String,
    pub(crate) media_type: String,
    pub(crate) size: i64,
    pub(crate) parts: Vec<String>,
    pub(crate) result: Result<u64, String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_download_job(
    service: TelegramService,
    client: grammers_client::Client,
    task_id: i64,
    chat_title: String,
    msg: Message,
    dest: PathBuf,
    filename: String,
    meta: crate::tg::MediaMeta,
    parts: Vec<String>,
    token: CancellationToken,
    delay: f64,
) -> JobOutcome {
    let mut last_err = String::new();
    let mut ok = None;
    for attempt in 0..3 {
        if token.is_cancelled() {
            last_err = "任务已取消".into();
            break;
        }
        match download_media_to(
            &service,
            &client,
            task_id,
            &chat_title,
            &msg,
            &dest,
            &meta,
            &token,
        )
        .await
        {
            Ok(size) => {
                ok = Some(size);
                break;
            }
            Err(e) => {
                last_err = e;
                if last_err.contains("已取消") {
                    break;
                }
                if let Some(sec) = crate::tg::parse_flood_wait(&last_err) {
                    let waited = if let Ok(pool) = service.db().await {
                        crate::tasks::wait_flood(
                            &service,
                            pool,
                            task_id,
                            &chat_title,
                            sec,
                            &token,
                        )
                        .await
                    } else {
                        let cfg = crate::load_config(&service.inner.state).await;
                        let wait_u = sec.saturating_add(1).min(cfg.max_flood_wait.max(30) as u64);
                        !wait_or_cancel(wait_u as f64, &token).await
                    };
                    if !waited {
                        last_err = "任务已取消".into();
                        break;
                    }
                } else if attempt < 2 {
                    if let Ok(pool) = service.db().await {
                        let _ = crate::db::append_log(
                            pool,
                            task_id,
                            &format!(
                                "下载重试 {}/3 (msg {}): {}",
                                attempt + 1,
                                msg.id(),
                                last_err.chars().take(160).collect::<String>()
                            ),
                        )
                        .await;
                    }
                    let _ = wait_or_cancel(1.0 + attempt as f64, &token).await;
                }
            }
        }
    }
    if delay > 0.0 && !token.is_cancelled() {
        let _ = wait_or_cancel(delay, &token).await;
    }
    JobOutcome {
        msg_id: msg.id(),
        filename,
        dest: dest.to_string_lossy().to_string(),
        media_type: meta.media_type,
        size: meta.size as i64,
        parts,
        result: ok.ok_or(last_err),
    }
}

