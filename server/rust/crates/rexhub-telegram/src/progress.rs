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

pub(crate) fn clear_active_progress(
    service: &TelegramService,
    task_id: i64,
    message_id: i32,
    chat_title: &str,
) {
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
    let map = service.inner.active_progress.entry(task_id).or_default();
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

/// 删除临时目录中某个群组的全部残留（用于删除任务等不再续录的场景）。
pub fn remove_temp_group(download_root: &Path, group_name: &str) {
    let temp_group = download_root
        .with_file_name("telegram-temp")
        .join(group_name);
    if temp_group.is_dir() {
        let _ = std::fs::remove_dir_all(&temp_group);
    }
}

/// 判断临时文件是否仍可续录：仅非空 `.part` 且对应成品文件尚未生成时才保留。
fn temp_file_resumable(temp_group_root: &Path, download_group_dir: &Path, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some(base) = name.strip_suffix(".part") else {
        return false;
    };
    if base.is_empty() {
        return false;
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return false;
    }
    let rel = path.strip_prefix(temp_group_root).unwrap_or(path);
    let rel_parent = rel.parent().unwrap_or(Path::new(""));
    let dest = download_group_dir.join(rel_parent).join(base);
    !dest.is_file()
}

/// 清理临时群组目录中的死文件（无法再续录的文件），清理后产生的空目录一并收掉。
/// `download_group_dir` 为 None 表示该群组已无任何任务（孤儿群组），其文件全部为死文件。
/// 返回是否仍有保留的文件。
fn clean_dead_temp_tree(
    dir: &Path,
    temp_group_root: &Path,
    download_group_dir: Option<&Path>,
    removed: &mut usize,
) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut kept = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            kept = true;
            continue;
        };
        if ft.is_dir() {
            if clean_dead_temp_tree(&path, temp_group_root, download_group_dir, removed) {
                kept = true;
            } else if std::fs::remove_dir(&path).is_ok() {
                *removed += 1;
            }
            continue;
        }
        if !ft.is_file() {
            // 非普通文件保守保留
            kept = true;
            continue;
        }
        let resumable =
            download_group_dir.is_some_and(|g| temp_file_resumable(temp_group_root, g, &path));
        if resumable {
            kept = true;
        } else if std::fs::remove_file(&path).is_ok() {
            *removed += 1;
        }
    }
    kept
}

/// 自动清理临时目录中的死文件（无法再续录的文件），不误删可续录的 `.part`：
/// - `known_groups` 中不存在的群组（任务已删除）其文件全部视为死文件；
/// - 存活群组内仅保留可续录的 `.part`（>0 字节且对应成品文件尚未生成），
///   零字节 `.part`、非 `.part`、成品已存在的 `.part` 均视为死文件；
/// - 清理后产生的空目录一并收掉；`running_groups` 中运行中的群组整体跳过。
///
/// 返回清理的目录/文件数量。
pub fn cleanup_dead_temp_dirs(
    download_root: &Path,
    known_groups: &std::collections::HashSet<String>,
    running_groups: &std::collections::HashSet<String>,
) -> usize {
    let temp_root = download_root.with_file_name("telegram-temp");
    if !temp_root.is_dir() {
        return 0;
    }
    let mut removed = 0usize;
    let Ok(entries) = std::fs::read_dir(&temp_root) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if running_groups.contains(name) {
                continue;
            }
            let group_dir = known_groups
                .contains(name)
                .then(|| download_root.join(name));
            let kept = clean_dead_temp_tree(&path, &path, group_dir.as_deref(), &mut removed);
            if !kept && std::fs::remove_dir(&path).is_ok() {
                removed += 1;
            }
            continue;
        }
        // 临时根目录下的散落文件不属于任何群组，无法被续录逻辑命中，视为死文件
        if ft.is_file() && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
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
    out.sort_by_key(|x| std::cmp::Reverse(x.3));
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
            if (size == 0 || done) && std::fs::remove_file(&path).is_ok() {
                removed += 1;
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
    cleanup_temp_for_group(
        download_root,
        group_dir.file_name().and_then(|s| s.to_str()).unwrap_or(""),
    );
    moved
}
