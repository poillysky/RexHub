use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::common::{py_str_or_empty, py_truthy};
use crate::pack;
use crate::pgutil::{row_val_i64, to_epoch_seconds};

static HASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-fA-F]{32,40}$").unwrap());
static EXT_HINT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[.\s\[\(（_/|=-])(mp4|mkv|avi|wmv|rmvb|m2ts|ts|mov|flv|mpeg|mpg|m4v|webm|rm|zip|rar|7z|iso)(?:$|[.\s\]\)）_/|=-])").unwrap()
});
static PATH_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.([a-z0-9]{2,5})\s*$").unwrap());

pub fn is_hash_str(s: &str) -> bool {
    HASH_RE.is_match(s.trim())
}

pub fn link_kind_of(link: &str) -> &'static str {
    let low = link.to_lowercase();
    if low.starts_with("magnet:") {
        "magnet"
    } else if low.starts_with("ed2k://") {
        "ed2k"
    } else if low.contains("115.com/s/") || low.contains("115cdn.com/s/") {
        "share115"
    } else if low.starts_with("unavailable://") {
        "unavailable"
    } else {
        "other"
    }
}

fn guess_ext(blobs: &[&str]) -> String {
    for blob in blobs {
        if blob.is_empty() {
            continue;
        }
        let base = blob
            .replace('\\', "/")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string();
        if let Some(m) = PATH_EXT_RE.captures(&base) {
            return m[1].to_lowercase();
        }
        if let Some(h) = EXT_HINT_RE.captures(blob) {
            return h[1].to_lowercase();
        }
    }
    String::new()
}

fn str_trimmed(row: &Value, key: &str) -> String {
    py_str_or_empty(row.get(key)).trim().to_string()
}

fn opt_truthy_str(row: &Value, key: &str) -> Value {
    let s = py_str_or_empty(row.get(key));
    if s.is_empty() {
        Value::Null
    } else {
        Value::String(s)
    }
}

pub fn format_resource(row: &Value, keep_all_links: bool) -> Value {
    let raw_title_opt = {
        let t = str_trimmed(row, "title");
        if t.is_empty() { None } else { Some(t) }
    };
    let raw_desc_opt = {
        let d = str_trimmed(row, "description");
        if d.is_empty() { None } else { Some(d) }
    };
    let raw_link = str_trimmed(row, "ed2k_link");
    let hash_ = py_str_or_empty(row.get("hash")).to_uppercase();
    let filename = py_str_or_empty(row.get("filename"));
    let is_stub = raw_link.to_lowercase().starts_with("unavailable://");
    let raw_ed2k_links = row.get("ed2k_links");
    let raw_title_s = raw_title_opt.as_deref().unwrap_or("");
    let raw_desc_s = raw_desc_opt.as_deref().unwrap_or("");

    let unsplit =
        pack::is_unsplit_multi_hash_row(&hash_, &filename, raw_title_s, raw_ed2k_links, &raw_link);
    let pack_bleed = !unsplit
        && pack::is_pack_bleed_item(
            raw_title_opt.as_deref(),
            Some(&filename),
            raw_desc_opt.as_deref(),
            Some(&hash_),
            Some(&raw_link),
            raw_ed2k_links,
        );

    let ed2k_links = pack::links_for_resource_hash(
        &hash_,
        raw_ed2k_links,
        &raw_link,
        &filename,
        raw_title_s,
        if keep_all_links { Some(true) } else { None },
    );

    let primary =
        if pack::is_public_download_link(Some(&raw_link)) && ed2k_links.contains(&raw_link) {
            raw_link.clone()
        } else if let Some(first) = ed2k_links.first() {
            first.clone()
        } else if is_stub {
            raw_link.clone()
        } else {
            String::new()
        };

    let row_size = row_val_i64(row.get("size"));
    let mut files: Vec<Value> = Vec::new();
    let mut magnet_hashes: Vec<String> = Vec::new();

    for (i, link) in ed2k_links.iter().enumerate() {
        let parsed = pack::parse_ed2k_link(link);
        let magnet = if parsed.is_none() {
            pack::parse_magnet_link(link)
        } else {
            None
        };
        if let Some(m) = &magnet {
            let mh = py_str_or_empty(m.get("hash"));
            if !mh.is_empty() {
                magnet_hashes.push(mh);
            }
        }

        let (path, size) = if let Some(p) = &parsed {
            (
                py_str_or_empty(p.get("filename")),
                row_val_i64(p.get("size")),
            )
        } else if let Some(m) = &magnet {
            let mp = py_str_or_empty(m.get("filename")).trim().to_string();
            let msize = row_val_i64(m.get("size"));
            (mp, if msize != 0 { msize } else { row_size })
        } else {
            (
                if !filename.is_empty() {
                    filename.clone()
                } else {
                    raw_title_s.to_string()
                },
                row_size,
            )
        };

        let mut ext = py_str_or_empty(row.get("extension"))
            .trim()
            .trim_start_matches('.')
            .to_lowercase();
        if ext.contains(' ') || ext.chars().count() > 8 {
            ext.clear();
        }
        if ext.is_empty() {
            ext = guess_ext(&[path.as_str(), filename.as_str(), raw_title_s, raw_desc_s]);
        }
        files.push(json!({
            "index": i + 1,
            "path": path,
            "size": size,
            "extension": ext,
        }));
    }

    let files: Vec<Value> = files
        .into_iter()
        .filter(|f| !py_str_or_empty(f.get("path")).trim().is_empty())
        .collect();

    let display_size = if row.get("size").map(py_truthy).unwrap_or(false) {
        row_size
    } else {
        files
            .iter()
            .map(|f| row_val_i64(f.get("size")))
            .max()
            .unwrap_or(0)
    };

    let previews_raw = match row.get("preview_images").and_then(Value::as_array) {
        Some(arr) => Value::Array(arr.clone()),
        None => json!([]),
    };

    let (title, description, preview_images, extract_password) = if pack_bleed {
        let title = if raw_title_opt.is_some() {
            raw_title_s.to_string()
        } else {
            filename.clone()
        };
        let size_text = pack::format_size_gb(display_size as f64);
        let desc_lines = [
            format!("【资源名称】：{filename}"),
            if size_text.is_empty() {
                String::new()
            } else {
                format!("【资源大小】：{size_text}")
            },
        ];
        let description = desc_lines
            .into_iter()
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let imgs = pack::pick_previews_for_resource(
            &hash_,
            &filename,
            raw_ed2k_links,
            &raw_link,
            &previews_raw,
            Some(raw_title_s),
        );
        let pwd = str_trimmed(row, "extract_password");
        (
            Value::String(title),
            Value::String(description),
            json!(imgs),
            if pwd.is_empty() {
                Value::Null
            } else {
                Value::String(pwd)
            },
        )
    } else {
        let pwd = str_trimmed(row, "extract_password");
        (
            raw_title_opt
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
            raw_desc_opt
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
            json!(pack::gallery_preview_images(Some(&previews_raw))),
            if pwd.is_empty() {
                Value::Null
            } else {
                Value::String(pwd)
            },
        )
    };
    let _ = magnet_hashes;

    let board_raw = str_trimmed(row, "board_name");
    let board = if board_raw.is_empty() {
        Value::Null
    } else {
        let formatted = if board_raw.contains('-') && !board_raw.contains(" · ") {
            board_raw.replacen('-', " · ", 1)
        } else {
            board_raw
        };
        Value::String(formatted)
    };

    let published_at = match row.get("published_at") {
        None | Some(Value::Null) => Value::Null,
        Some(v) => {
            let t = py_str_or_empty(Some(v));
            let trimmed = t.trim();
            if trimmed.is_empty() {
                Value::Null
            } else {
                Value::String(trimmed.chars().take(10).collect())
            }
        }
    };

    let resource_names: Vec<Value> = row
        .get("post_resource_names")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|x| py_str_or_empty(Some(x)))
                .filter(|s| !s.trim().is_empty())
                .map(Value::String)
                .collect()
        })
        .unwrap_or_default();

    let links_len = ed2k_links.len();
    let files_len = files.len();

    json!({
        "hash": hash_,
        "name": filename,
        "title": title,
        "description": description,
        "source_url": opt_truthy_str(row, "source_url"),
        "board_fid": opt_truthy_str(row, "board_fid"),
        "board_name": board,
        "forum_id": opt_truthy_str(row, "forum_id"),
        "extract_password": extract_password,
        "preview_images": preview_images,
        "ed2k_links": ed2k_links,
        "size": display_size,
        "ed2k_link": primary,
        "link_kind": link_kind_of(&primary),
        "single_file": if !files.is_empty() { files_len <= 1 } else { links_len <= 1 },
        "files_count": if files_len > 0 { files_len } else { links_len },
        "files": files,
        "created_at": to_epoch_seconds(row.get("created_at").unwrap_or(&Value::Null)),
        "updated_at": to_epoch_seconds(row.get("updated_at").unwrap_or(&Value::Null)),
        "published_at": published_at,
        "resource_names": resource_names,
        "resource_count": row_val_i64(row.get("post_resource_count")),
        "resources": row.get("resources").cloned().filter(py_truthy).unwrap_or_else(|| json!([])),
    })
}

pub fn format_resources(rows: &[Value], unsplit_hashes: &HashSet<String>) -> Vec<Value> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for r in rows {
        let h = py_str_or_empty(r.get("hash")).to_uppercase();
        let src = str_trimmed(r, "source_url");
        let key = if src.is_empty() {
            format!("hash:{h}")
        } else {
            src
        };
        if !grouped.contains_key(&key) {
            order.push(key.clone());
        }
        grouped.entry(key).or_default().push(r.clone());
    }

    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for key in order {
        let group = grouped.remove(&key).unwrap_or_default();
        if group.is_empty() {
            continue;
        }
        let mut base = group[0].clone();
        let keep_all_flag = group[0]
            .get("_post_grouped")
            .map(py_truthy)
            .unwrap_or(false);
        let mut keep_all = keep_all_flag;
        if keep_all {
            let links = pack::normalize_ed2k_links(
                base.get("post_ed2k_links"),
                &py_str_or_empty(base.get("ed2k_link")),
            );
            if !links.is_empty() {
                base["ed2k_link"] = Value::String(links[0].clone());
                base["ed2k_links"] = Value::Array(links.into_iter().map(Value::String).collect());
            }
        } else if group.len() > 1 {
            let mut links: Vec<String> = Vec::new();
            let mut seen_links: HashSet<String> = HashSet::new();
            for row in &group {
                let row_link = py_str_or_empty(row.get("ed2k_link")).trim().to_string();
                let mut candidates = pack::normalize_ed2k_links(row.get("ed2k_links"), &row_link);
                if !row_link.is_empty()
                    && !candidates.contains(&row_link)
                    && pack::is_public_download_link(Some(&row_link))
                {
                    candidates.insert(0, row_link.clone());
                }
                for link in candidates {
                    if seen_links.insert(link.clone()) {
                        links.push(link);
                    }
                }
            }
            if !links.is_empty() {
                base["ed2k_link"] = Value::String(links[0].clone());
                base["ed2k_links"] = Value::Array(links.into_iter().map(Value::String).collect());
            }
            keep_all = true;
        }
        let h = py_str_or_empty(base.get("hash")).to_uppercase();
        if !h.is_empty() {
            if seen_hashes.contains(&h) {
                continue;
            }
            seen_hashes.insert(h.clone());
        }
        out.push(format_resource(
            &base,
            keep_all || unsplit_hashes.contains(&h),
        ));
    }
    out
}

pub fn download_hashes_of_row(row: &Value) -> Vec<String> {
    let raw = pack::normalize_ed2k_links(
        row.get("ed2k_links"),
        &py_str_or_empty(row.get("ed2k_link")),
    );
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for link in raw {
        let mut lh = String::new();
        if let Some(ed) = pack::parse_ed2k_link(&link) {
            lh = py_str_or_empty(ed.get("hash")).to_uppercase();
        }
        if lh.is_empty()
            && let Some(mg) = pack::parse_magnet_link(&link)
        {
            lh = py_str_or_empty(mg.get("hash")).to_uppercase();
        }
        if !lh.is_empty() && seen.insert(lh.clone()) {
            out.push(lh);
        }
    }
    out
}
