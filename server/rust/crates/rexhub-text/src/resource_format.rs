//! Pure row-formatting helpers (`app/search/resource_format.py`).
//!
//! Bitmagnet / torrent-meta enrichment and PostgreSQL IO stay in `rexhub-search`.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

use crate::pack_bleed::{normalize_ed2k_links, parse_ed2k_link, parse_magnet_link};
use crate::pyutil::{py_float, py_str, py_trim, py_truthy, py_unquote};

static ED2K_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\Aed2k://\|file\|([^|]+)\|(\d+)\|([0-9a-fA-F]{32})\|").unwrap()
});

pub fn to_epoch_seconds(v: &Value) -> i64 {
    match v {
        Value::Null => 0,
        Value::Bool(b) => {
            if *b {
                1
            } else {
                0
            }
        }
        Value::Number(_) => {
            let f = py_float(v).unwrap_or(0.0);
            if f > 1_000_000_000_000.0 {
                (f / 1000.0) as i64
            } else {
                f as i64
            }
        }
        other => {
            let s = py_str(other).replace('Z', "+00:00");
            if let Ok(dt) = DateTime::parse_from_rfc3339(&s) {
                return dt.timestamp();
            }
            for fmt in [
                "%Y-%m-%d %H:%M:%S%.f%:z",
                "%Y-%m-%dT%H:%M:%S%.f%:z",
                "%Y-%m-%d %H:%M%:z",
            ] {
                if let Ok(dt) = DateTime::parse_from_str(&s, fmt) {
                    return dt.timestamp();
                }
            }
            for fmt in [
                "%Y-%m-%d %H:%M:%S%.f",
                "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%d %H:%M",
                "%Y-%m-%dT%H:%M",
            ] {
                if let Ok(ndt) = NaiveDateTime::parse_from_str(&s, fmt)
                    && let Some(dt) = ndt.and_local_timezone(Local).single()
                {
                    return dt.timestamp();
                }
            }
            if let Ok(d) = NaiveDate::parse_from_str(&s, "%Y-%m-%d")
                && let Some(ndt) = d.and_hms_opt(0, 0, 0)
                && let Some(dt) = ndt.and_local_timezone(Local).single()
            {
                return dt.timestamp();
            }
            0
        }
    }
}

pub fn link_kind_of(link: &str) -> String {
    let low = link.to_lowercase();
    if low.starts_with("magnet:") {
        "magnet".to_string()
    } else if low.starts_with("ed2k://") {
        "ed2k".to_string()
    } else if low.contains("115.com/s/") || low.contains("115cdn.com/s/") {
        "share115".to_string()
    } else if low.starts_with("unavailable://") {
        "unavailable".to_string()
    } else {
        "other".to_string()
    }
}

/// `resource_format.parse_ed2k`: `{filename, size, hash}` or `None`.
pub fn parse_ed2k(link: &str) -> Option<Value> {
    if let Some(p) = parse_ed2k_link(link) {
        return Some(json!({
            "filename": p.get("filename").cloned().unwrap_or(Value::Null),
            "size": p.get("size").cloned().unwrap_or(Value::Null),
            "hash": p.get("hash").cloned().unwrap_or(Value::Null),
        }));
    }
    let caps = ED2K_RE.captures(py_trim(link))?;
    let name = py_unquote(caps.get(1)?.as_str());
    let size: i64 = caps.get(2)?.as_str().parse().ok()?;
    let hash = caps.get(3)?.as_str().to_uppercase();
    Some(json!({ "filename": name, "size": size, "hash": hash }))
}

fn json_str_field_or_empty(row: &Value, key: &str) -> String {
    row.get(key)
        .filter(|v| py_truthy(v))
        .map(py_str)
        .unwrap_or_default()
}

fn download_hashes(row: &Value) -> Vec<String> {
    let links_val = row.get("ed2k_links");
    let raw_link = py_trim(&json_str_field_or_empty(row, "ed2k_link")).to_string();
    let raw = normalize_ed2k_links(links_val, Some(&raw_link));
    let mut out: Vec<String> = Vec::new();
    for link in raw {
        let link_hash = parse_ed2k_link(&link)
            .as_ref()
            .and_then(|e| e.get("hash"))
            .and_then(Value::as_str)
            .map(str::to_uppercase)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                parse_magnet_link(&link)
                    .as_ref()
                    .and_then(|m| m.get("hash"))
                    .and_then(Value::as_str)
                    .map(str::to_uppercase)
                    .filter(|s| !s.is_empty())
            });
        if let Some(h) = link_hash
            && !out.contains(&h)
        {
            out.push(h);
        }
    }
    out
}

fn pack_unsplit_hashes_iter<'a, I>(rows: I, known_hashes: &HashSet<String>) -> HashSet<String>
where
    I: Iterator<Item = &'a Value> + Clone,
{
    let mut cand: Vec<(String, Vec<String>)> = Vec::new();
    for row in rows {
        let hashes = download_hashes(row);
        if hashes.len() > 1 {
            cand.push((json_str_field_or_empty(row, "hash").to_uppercase(), hashes));
        }
    }
    cand.into_iter()
        .filter(|(_, hs)| hs.iter().any(|x| !known_hashes.contains(x)))
        .map(|(h, _)| h)
        .collect()
}

/// Pure in-memory version of `pack_unsplit_hashes(rows)` treating `hash` values present
/// in `rows` themselves as existing resource rows.
///
/// For full Python parity (PG `SELECT hash FROM ... WHERE hash = ANY(...)`) call
/// [`pack_unsplit_hashes_with_known`] with the DB lookup result.
pub fn pack_unsplit_hashes(rows: &[Value]) -> HashSet<String> {
    let known: HashSet<String> = rows
        .iter()
        .map(|r| json_str_field_or_empty(r, "hash").to_uppercase())
        .collect();
    pack_unsplit_hashes_iter(rows.iter(), &known)
}

/// Same predicate with caller-supplied set of sibling hashes known to exist in DB (`found`).
pub fn pack_unsplit_hashes_with_known(
    rows: &[Value],
    known_hashes: &HashSet<String>,
) -> HashSet<String> {
    pack_unsplit_hashes_iter(rows.iter(), known_hashes)
}

pub fn pack_row_unsplit(row: &Value) -> bool {
    let h = json_str_field_or_empty(row, "hash").to_uppercase();
    pack_unsplit_hashes(std::slice::from_ref(row)).contains(&h)
}
