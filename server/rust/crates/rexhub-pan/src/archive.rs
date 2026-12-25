use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use sevenz_rust2::{ExtractLimits, Password};
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;
use zip::read::ZipReadOptions;

/// Safe local extraction budgets. Python's worker relied on `zipfile`/`py7zr` without
/// explicit member budgets; RexHub enforces hard budgets before and during extraction.
pub const DEFAULT_MAX_ARCHIVE_ENTRIES: usize = 20_000;
pub const DEFAULT_MAX_UNCOMPRESSED_BYTES: u64 = 100 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_SINGLE_ENTRY_BYTES: u64 = 32 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractQuotas {
    pub max_entries: usize,
    pub max_total_bytes: u64,
    pub max_entry_bytes: u64,
}

impl Default for ExtractQuotas {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ARCHIVE_ENTRIES,
            max_total_bytes: DEFAULT_MAX_UNCOMPRESSED_BYTES,
            max_entry_bytes: DEFAULT_MAX_SINGLE_ENTRY_BYTES,
        }
    }
}

fn illegal(name: &str) -> String {
    format!("压缩包内路径非法：{name}")
}

/// Lexical + existing-symlink safe member resolution. Rejects `..`, absolute paths,
/// drive prefixes, NUL bytes and paths passing through symlinks below `base`.
pub fn member_target(base: &Path, name: &str) -> Result<PathBuf, String> {
    if name.contains('\0') {
        return Err(illegal(name));
    }
    let norm = name.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(illegal(name));
    }
    let mut rel = PathBuf::new();
    for part in norm.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return Err(illegal(name));
        }
        rel.push(part);
    }
    let candidate = base.join(&rel);
    if !candidate.starts_with(base) {
        return Err(illegal(name));
    }

    // Verify every already-existing component is a real directory (never a symlink).
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            if let Ok(md) = fs::symlink_metadata(&cur) {
                if md.file_type().is_symlink() {
                    return Err(illegal(name));
                }
                if !md.is_dir() && cur != candidate {
                    return Err(illegal(name));
                }
            }
        }
    }
    let base_canon = fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    if cur.exists() {
        let canon = fs::canonicalize(&cur).map_err(|_| illegal(name))?;
        if !canon.starts_with(&base_canon) {
            return Err(illegal(name));
        }
    }
    Ok(candidate)
}

fn check_common_meta(
    names: &[String],
    sizes: &[u64],
    quotas: &ExtractQuotas,
    base: &Path,
    symlink_flags: &[bool],
) -> Result<(), String> {
    if names.len() > quotas.max_entries {
        return Err(format!(
            "压缩包条目数超过上限（{}，最多 {} 条）",
            names.len(),
            quotas.max_entries
        ));
    }
    let mut total = 0u64;
    for (i, name) in names.iter().enumerate() {
        let target = member_target(base, name)?;
        let size = sizes.get(i).copied().unwrap_or(0);
        if !symlink_flags.get(i).copied().unwrap_or(false) && size > quotas.max_entry_bytes {
            return Err(format!("压缩包单文件超过大小配额：{name}"));
        }
        if !symlink_flags.get(i).copied().unwrap_or(false) {
            total = total
                .checked_add(size)
                .ok_or_else(|| "压缩包解压总大小超出配额".to_string())?;
        }
        if let Some(parent) = target.parent() {
            let _ = parent;
        }
    }
    if total > quotas.max_total_bytes {
        return Err(format!(
            "压缩包解压后总大小超过配额（{total} > {}）",
            quotas.max_total_bytes
        ));
    }
    Ok(())
}

fn ensure_clean_parent(base: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建解压目录失败：{e}"))?;
    }
    if let Ok(md) = fs::symlink_metadata(target) {
        if md.file_type().is_symlink() {
            return Err(illegal(&target.to_string_lossy()));
        }
        if md.is_file() {
            fs::remove_file(target).map_err(|e| format!("覆盖解压文件失败：{e}"))?;
        } else if md.is_dir() {
            return Err(illegal(&target.to_string_lossy()));
        }
    }
    let canon_base = fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    let canon_parent = fs::canonicalize(target.parent().unwrap_or(base))
        .map_err(|e| format!("解压目录校验失败：{e}"))?;
    if !canon_parent.starts_with(&canon_base) {
        return Err(illegal(&target.to_string_lossy()));
    }
    Ok(())
}

fn copy_bounded<R: Read + ?Sized>(
    reader: &mut R,
    target: &Path,
    limit: u64,
    written_total: &mut u64,
    total_limit: u64,
) -> Result<u64, String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|e| format!("写入解压文件失败：{e}"))?;
    let mut buf = vec![0u8; 64 * 1024].into_boxed_slice();
    let mut written = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取压缩包条目失败：{e}"))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > limit {
            let _ = file.flush();
            let _ = fs::remove_file(target);
            return Err("压缩包条目实际解压大小超过配额".to_string());
        }
        *written_total = written_total.saturating_add(n as u64);
        if *written_total > total_limit {
            let _ = fs::remove_file(target);
            return Err("压缩包实际解压总大小超过配额".to_string());
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入解压文件失败：{e}"))?;
    }
    file.flush().map_err(|e| format!("写入解压文件失败：{e}"))?;
    Ok(written)
}

pub fn extract_zip(
    archive_path: &Path,
    out_dir: &Path,
    password: &str,
    quotas: &ExtractQuotas,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|e| format!("打开压缩包失败：{e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("读取 zip 压缩包失败：{e}"))?;
    fs::create_dir_all(out_dir).map_err(|e| format!("创建解压目录失败：{e}"))?;

    let mut names = Vec::with_capacity(archive.len());
    let mut sizes = Vec::with_capacity(archive.len());
    let mut symlinks = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive
            .by_index_data(i)
            .map_err(|e| format!("读取 zip 条目失败：{e}"))?;
        names.push(entry.name().map(|s| s.into_owned()).unwrap_or_default());
        sizes.push(entry.size());
        let unix_link = entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000);
        symlinks.push(entry.is_symlink() || unix_link);
    }
    check_common_meta(&names, &sizes, quotas, out_dir, &symlinks)?;
    if symlinks.iter().any(|s| *s) {
        return Err("压缩包内包含不支持的符号链接条目".to_string());
    }

    let pwd = if password.is_empty() {
        None
    } else {
        Some(password.as_bytes())
    };
    let mut actual_total = 0u64;
    for (i, name) in names.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err("任务已取消".to_string());
        }
        let is_dir = {
            let entry = archive
                .by_index_data(i)
                .map_err(|e| format!("读取 zip 条目失败：{e}"))?;
            entry.is_dir()
        };
        let target = member_target(out_dir, name)?;
        if is_dir {
            if let Ok(md) = fs::symlink_metadata(&target)
                && md.file_type().is_symlink()
            {
                return Err(illegal(name));
            }
            fs::create_dir_all(&target).map_err(|e| format!("创建解压目录失败：{e}"))?;
            continue;
        }
        ensure_clean_parent(out_dir, &target)?;
        let opts = ZipReadOptions::new().password(pwd);
        let mut entry = archive
            .by_index_with_options(i, opts)
            .map_err(|e| format!("解压 zip 条目失败（密码可能错误）：{e}"))?;
        copy_bounded(
            &mut entry,
            &target,
            quotas.max_entry_bytes,
            &mut actual_total,
            quotas.max_total_bytes,
        )?;
    }
    Ok(())
}

pub fn extract_7z(
    archive_path: &Path,
    out_dir: &Path,
    password: &str,
    quotas: &ExtractQuotas,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|e| format!("打开 7z 压缩包失败：{e}"))?;
    fs::create_dir_all(out_dir).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let limits = ExtractLimits::new()
        .max_entries(quotas.max_entries)
        .max_total_size(quotas.max_total_bytes)
        .max_memory_kb(256 * 1024);
    let cancel = cancel.clone();
    let base = out_dir.to_path_buf();
    let quotas = *quotas;
    let mut actual_total = 0u64;
    let res = sevenz_rust2::decompress_with_extract_fn_password_and_limits(
        file,
        out_dir,
        Password::new(password),
        limits,
        move |entry, reader, _lib_target| {
            if cancel.is_cancelled() {
                return Err(io::Error::other("任务已取消").into());
            }
            let name = entry.name();
            if entry.is_directory() && name.trim_matches(['/', '\\', '.']).is_empty() {
                return Ok(true);
            }
            let target = member_target(&base, name).map_err(io::Error::other)?;
            if entry.is_directory() {
                if let Ok(md) = fs::symlink_metadata(&target)
                    && md.file_type().is_symlink()
                {
                    return Err(io::Error::other(illegal(name)).into());
                }
                fs::create_dir_all(&target)?;
                return Ok(true);
            }
            // 7z stores unix mode in high 16 bits of windows_attributes.
            if entry.windows_attributes >> 16 & 0o170000 == 0o120000 {
                return Err(
                    io::Error::other(format!("压缩包内包含不支持的符号链接：{name}")).into(),
                );
            }
            if entry.size() > quotas.max_entry_bytes {
                return Err(io::Error::other(format!("压缩包单文件超过大小配额：{name}")).into());
            }
            ensure_clean_parent(&base, &target).map_err(io::Error::other)?;
            copy_bounded(
                reader,
                &target,
                quotas.max_entry_bytes,
                &mut actual_total,
                quotas.max_total_bytes,
            )
            .map_err(io::Error::other)?;
            Ok(true)
        },
    );
    res.map_err(|e| format!("7z 解压失败：{e}"))
}

fn find_unrar() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("unrar");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn extract_rar(
    archive_path: &Path,
    out_dir: &Path,
    password: &str,
    quotas: &ExtractQuotas,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let Some(unrar) = find_unrar() else {
        return Err("服务端未安装 unrar，无法解压 RAR 压缩包".to_string());
    };
    let pass_arg = if password.is_empty() {
        "-p-".to_string()
    } else {
        format!("-p{password}")
    };
    let list_out = Command::new(&unrar)
        .arg("lb")
        .arg("-inul")
        .arg(&pass_arg)
        .arg(archive_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("调用 unrar 失败：{e}"))?;
    if !list_out.status.success() {
        let err = String::from_utf8_lossy(&list_out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "RAR 列表读取失败（密码可能错误或压缩包损坏）".to_string()
        } else {
            format!("RAR 密码错误或无法读取：{err}")
        });
    }
    let names: Vec<String> = String::from_utf8_lossy(&list_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let sizes = vec![0u64; names.len()];
    let symlinks = vec![false; names.len()];
    check_common_meta(&names, &sizes, quotas, out_dir, &symlinks)?;

    fs::create_dir_all(out_dir).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let mut out_arg = out_dir.to_string_lossy().replace('\\', "/");
    if !out_arg.ends_with('/') {
        out_arg.push('/');
    }
    let status = Command::new(&unrar)
        .arg("x")
        .arg("-inul")
        .arg("-o+")
        .arg(&pass_arg)
        .arg(archive_path)
        .arg(&out_arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("调用 unrar 解压失败：{e}"))?;
    if !status.status.success() {
        let err = String::from_utf8_lossy(&status.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "RAR 解压失败（密码可能错误）".to_string()
        } else {
            format!("RAR 解压失败：{err}")
        });
    }
    if cancel.is_cancelled() {
        return Err("任务已取消".to_string());
    }
    verify_extracted_tree(out_dir, quotas)?;
    Ok(())
}

fn verify_extracted_tree(out_dir: &Path, quotas: &ExtractQuotas) -> Result<(), String> {
    let mut count = 0usize;
    let mut total = 0u64;
    let mut stack = vec![out_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let md = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if md.file_type().is_symlink() {
                return Err(illegal(&path.to_string_lossy()));
            }
            if md.is_dir() {
                stack.push(path);
            } else if md.is_file() {
                count += 1;
                total = total.saturating_add(md.len());
                if count > quotas.max_entries || total > quotas.max_total_bytes {
                    return Err("RAR 解压结果超过配额".to_string());
                }
            }
        }
    }
    Ok(())
}

pub fn extract_archive(
    archive_path: &Path,
    out_dir: &Path,
    password: &str,
    quotas: &ExtractQuotas,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let suffix = archive_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{}", s.to_lowercase()))
        .unwrap_or_default();
    match suffix.as_str() {
        ".zip" => extract_zip(archive_path, out_dir, password, quotas, cancel),
        ".7z" => extract_7z(archive_path, out_dir, password, quotas, cancel),
        ".rar" => extract_rar(archive_path, out_dir, password, quotas, cancel),
        _ => Err(format!(
            "不支持的压缩格式：{}",
            if suffix.is_empty() { "未知" } else { &suffix }
        )),
    }
}
