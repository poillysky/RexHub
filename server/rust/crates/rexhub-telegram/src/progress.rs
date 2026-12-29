//! 任务进度与临时目录辅助。

use std::path::Path;

use serde_json::json;

use crate::TelegramService;

pub(crate) fn refresh_live_active(service: &TelegramService, task_id: i64, chat_title: &str) {
    let Some(map) = service.inner.active_progress.get(&task_id) else {
        return;
    };
    let mut current: Vec<serde_json::Value> =
        map.value().iter().map(|v| v.value().clone()).collect();
    drop(map);
    if current.is_empty() {
        service.inner.active_progress.remove(&task_id);
        if service
            .inner
            .live
            .get(&task_id)
            .is_some_and(|v| v.get("phase").and_then(|p| p.as_str()) == Some("download"))
        {
            service.inner.live.remove(&task_id);
        }
        return;
    }
    current.sort_by_key(|v| {
        v.get("message_id")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    });
    service.inner.live.insert(
        task_id,
        json!({
            "phase": "download",
            "chat_title": chat_title,
            "current": current,
        }),
    );
}

pub(crate) fn clear_active_progress(service: &TelegramService, task_id: i64, message_id: i32, chat_title: &str) {
    if let Some(map) = service.inner.active_progress.get(&task_id) {
        map.value().remove(&message_id);
    }
    refresh_live_active(service, task_id, chat_title);
}

pub(crate) fn set_active_progress(
    service: &TelegramService,
    task_id: i64,
    message_id: i32,
    value: serde_json::Value,
) {
    let map = service
        .inner
        .active_progress
        .entry(task_id)
        .or_default();
    map.insert(message_id, value);
}


fn remove_empty_dirs(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut had_entries = false;
    for entry in entries.flatten() {
        had_entries = true;
        let path = entry.path();
        if path.is_dir() {
            let _ = remove_empty_dirs(&path);
        }
    }
    if !had_entries {
        return std::fs::remove_dir(dir).is_ok();
    }
    // 子目录清理后目录可能为空，再次尝试删除
    std::fs::remove_dir(dir).is_ok()
}

/// 清理临时目录该群组下的空壳目录（保留未完成的 .part）。
pub fn cleanup_temp_for_group(download_root: &Path, group_name: &str) {
    let temp_group = download_root
        .with_file_name("telegram-temp")
        .join(group_name);
    if temp_group.is_dir() {
        let _ = remove_empty_dirs(&temp_group);
    }
}

/// 临时目录中可续传的 `.part`：返回 (路径, 解析出的消息 ID, 最终文件名, 字节数)。
pub fn list_resumable_parts(
    download_root: &Path,
    group_dir: &Path,
) -> Vec<(std::path::PathBuf, Option<i64>, String, u64)> {
    let temp_group = download_root
        .with_file_name("telegram-temp")
        .join(group_dir.file_name().unwrap_or_default());
    if !temp_group.is_dir() {
        return Vec::new();
    }
    let mut by_base: std::collections::HashMap<String, (std::path::PathBuf, Option<i64>, u64)> =
        std::collections::HashMap::new();
    let mut stack = vec![temp_group];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(base) = name.strip_suffix(".part") else {
                continue;
            };
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size == 0 {
                continue;
            }
            let mid = crate::organizer::message_id_from_filename(name);
            let prev = by_base.get(base);
            if prev.map(|p| size >= p.2).unwrap_or(true) {
                by_base.insert(base.to_string(), (path, mid, size));
            }
        }
    }
    let mut out: Vec<_> = by_base
        .into_iter()
        .map(|(base, (path, mid, size))| (path, mid, base, size))
        .collect();
    out.sort_by(|a, b| b.3.cmp(&a.3));
    out
}

/// 清理临时目录：删除零字节 `.part` 以及对已完成正式文件无用的 `.part`，并收掉空壳目录。
pub fn cleanup_temp_group(
    download_root: &Path,
    group_dir: &Path,
    completed_basenames: &std::collections::HashSet<String>,
) -> usize {
    let temp_group = download_root
        .with_file_name("telegram-temp")
        .join(group_dir.file_name().unwrap_or_default());
    if !temp_group.is_dir() {
        return 0;
    }
    let mut removed = 0usize;
    let mut stack = vec![temp_group.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(base) = name.strip_suffix(".part") else {
                continue;
            };
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let done = completed_basenames.contains(&base.to_lowercase());
            if size == 0 || done {
                if std::fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    let _ = crate::organizer::prune_empty_dirs(&temp_group, Some(&temp_group));
    removed
}

/// 回收遗留在下载目录的旧版 .part 到临时目录镜像路径。
pub fn reclaim_stray_parts(download_root: &Path, group_dir: &Path) -> usize {
    if !group_dir.is_dir() {
        return 0;
    }
    let temp_group = download_root
        .with_file_name("telegram-temp")
        .join(group_dir.file_name().unwrap_or_default());
    let mut stack = vec![group_dir.to_path_buf()];
    let mut moved = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.ends_with(".part") {
                continue;
            }
            let rel = path.strip_prefix(group_dir).unwrap_or(&path);
            let dest = temp_group.join(rel);
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if !dest.exists() && std::fs::rename(&path, &dest).is_ok() {
                moved += 1;
            }
        }
    }
    if moved > 0 {
        let _ = remove_empty_dirs(group_dir);
    }
    cleanup_temp_for_group(download_root, group_dir.file_name().and_then(|s| s.to_str()).unwrap_or(""));
    moved
}

