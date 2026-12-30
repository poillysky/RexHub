//! 群组文案 → 目录 / 文件名规则（移植自 telegramdl `app/organizer.py` 的核心约定）。

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

static INVALID_PATH_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[<>:"/\\|?*\x00-\x1f]"#).expect("invalid path regex"));
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("ws regex"));
static HASHTAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"#([^\s#@/\\<>:|?*【】［］〖〗〔〕〈〉《》\[\]（）()『』「」，。.;；!！?？、~～^"'“”‘’`]+)"#,
    )
    .expect("hashtag regex")
});
static TAG_PUNCT_STOP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[\s,，。.;；!！?？:：、~～^@#|<>/\\*"'“”‘’`]"#).expect("tag punct regex")
});
static DATE_DOT_RANGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d{1,2}\.\d{1,2})\s*[-~～—–至到]\s*(\d{1,2}\.\d{1,2})").expect("date range regex")
});
static DATE_DOT_SAME_MONTH_RANGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d{1,2})\.(\d{1,2})\s*[-~～—–至到]\s*(\d{1,2})").expect("date same month regex")
});
static DATE_CN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d{1,2})月(\d{1,2})[日号]?").expect("date cn regex"));
static DATE_CN_RANGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d{1,2})月(\d{1,2})[日号]?\s*[-~～—–至到]\s*(\d{1,2})月(\d{1,2})[日号]?")
        .expect("date cn range regex")
});
static DATE_DOT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d{1,2}\.\d{1,2})").expect("date dot regex"));
static TAG_CUT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[】］〗〕〉》\]）)』」].*$").expect("tag cut regex"));
static TAG_OPEN_CUT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[【［〖〔〈《\[（(『「].*$").expect("tag open regex"));
static TAG_DATE_TAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([\u{4e00}-\u{9fff}])\d{1,2}[-./月]\d{1,2}").expect("tag date regex")
});
static FILENAME_YMD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(20\d{2})[._\- ]?(0[1-9]|1[0-2])[._\- ]?(0[1-9]|[12]\d|3[01])")
        .expect("filename ymd regex")
});

pub fn normalize_tag_name(raw: &str) -> String {
    let mut tag = raw.trim().trim_start_matches('#').trim().to_string();
    if tag.is_empty() {
        return tag;
    }
    if let Some(m) = TAG_CUT_RE.find(&tag) {
        tag.truncate(m.start());
    }
    if let Some(m) = TAG_OPEN_CUT_RE.find(&tag) {
        tag.truncate(m.start());
    }
    if let Some(c) = TAG_DATE_TAIL_RE.captures(&tag)
        && let Some(m) = TAG_DATE_TAIL_RE.find(&tag)
    {
        // 保留中文字符本身，裁掉紧随其后的日期尾巴
        let keep = c.get(1).map(|x| x.end()).unwrap_or(m.start());
        tag.truncate(keep);
    }
    if let Some(m) = TAG_PUNCT_STOP_RE.find(&tag) {
        tag.truncate(m.start());
    }
    tag = tag
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '.' | '-' | '_' | '·' | '#' | '，' | ','))
        .to_string();
    tag
}

pub fn sanitize_name(name: &str, max_len: usize) -> String {
    let cleaned = name.replace(['\n', '\r'], " ");
    let cleaned = WHITESPACE.replace_all(cleaned.trim(), " ");
    let cleaned = INVALID_PATH_CHARS.replace_all(&cleaned, "_");
    let cleaned = cleaned.trim_matches(|c: char| c == ' ' || c == '.');
    if cleaned.is_empty() {
        return "_未命名".to_string();
    }
    let out: String = cleaned.chars().take(max_len).collect();
    out.trim_end_matches([' ', '.']).to_string()
}

pub fn extract_tags(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for cap in HASHTAG_RE.captures_iter(text) {
        let tag = normalize_tag_name(cap.get(1).map(|m| m.as_str()).unwrap_or(""));
        if tag.is_empty() {
            continue;
        }
        let key = tag.to_lowercase();
        if seen.insert(key) {
            out.push(tag);
        }
    }
    out
}

pub fn normalize_tag_list(raw: &serde_json::Value) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    match raw {
        serde_json::Value::String(s) => {
            for p in s.split(|c: char| c == ',' || c == '，' || c.is_whitespace()) {
                parts.push(p.to_string());
            }
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                let s = v.as_str().unwrap_or("").trim().to_string();
                if s.is_empty() {
                    continue;
                }
                if s.contains(',') || s.contains('，') || s.chars().any(char::is_whitespace) {
                    for p in s.split(|c: char| c == ',' || c == '，' || c.is_whitespace()) {
                        parts.push(p.to_string());
                    }
                } else {
                    parts.push(s);
                }
            }
        }
        _ => {}
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for p in parts {
        let tag = normalize_tag_name(&p);
        if tag.is_empty() {
            continue;
        }
        let key = tag.to_lowercase();
        if seen.insert(key) {
            out.push(tag);
        }
    }
    out
}

pub fn normalize_keyword_list(raw: &serde_json::Value) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    match raw {
        serde_json::Value::String(s) => {
            for p in s.split([',', '，']) {
                parts.push(p.to_string());
            }
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                parts.push(v.as_str().unwrap_or("").to_string());
            }
        }
        _ => {}
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for p in parts {
        let kw = p.trim().to_string();
        if kw.is_empty() {
            continue;
        }
        let key = kw.to_lowercase();
        if seen.insert(key) {
            out.push(kw);
        }
    }
    out
}

fn valid_month_day(month: u32, day: u32) -> bool {
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

pub fn extract_date_token(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    if let Some(c) = DATE_DOT_RANGE_RE.captures(text) {
        return Some(format!("{}-{}", &c[1], &c[2]));
    }
    if let Some(c) = DATE_DOT_SAME_MONTH_RANGE_RE.captures(text) {
        let m: u32 = c[1].parse().ok()?;
        let d1: u32 = c[2].parse().ok()?;
        let d2: u32 = c[3].parse().ok()?;
        if valid_month_day(m, d1) && (1..=31).contains(&d2) {
            return Some(format!("{m}.{d1}-{m}.{d2}"));
        }
    }
    if let Some(c) = DATE_CN_RANGE_RE.captures(text) {
        return Some(format!("{}.{}-{}.{}", &c[1], &c[2], &c[3], &c[4]));
    }
    if let Some(c) = DATE_CN_RE.captures(text) {
        let m: u32 = c[1].parse().ok()?;
        let d: u32 = c[2].parse().ok()?;
        if valid_month_day(m, d) {
            return Some(format!("{m}.{d}"));
        }
    }
    if let Some(c) = DATE_DOT_RE.captures(text) {
        return Some(c[1].to_string());
    }
    None
}

pub fn filename_ymd(name: &str) -> Option<(i32, u32, u32)> {
    let c = FILENAME_YMD_RE.captures(name)?;
    let y: i32 = c[1].parse().ok()?;
    let m: u32 = c[2].parse().ok()?;
    let d: u32 = c[3].parse().ok()?;
    ((2000..=2100).contains(&y) && valid_month_day(m, d)).then_some((y, m, d))
}

/// 文案月日 + 文件名年份 → 目录日期（如 `2026.7.18`）。
pub fn resolve_date_folder(caption: &str, filename: Option<&str>) -> Option<String> {
    let token = extract_date_token(caption)?;
    let year = filename.and_then(filename_ymd).map(|x| x.0);
    let Some(y) = year else {
        return Some(token);
    };
    if token.contains('-') {
        let mut parts = token.splitn(2, '-');
        let left = parts.next().unwrap_or("");
        let right = parts.next().unwrap_or("");
        let wrap = |s: &str| -> String {
            if s.contains('.') && s.split('.').next().map(|v| v.len()) == Some(4) {
                s.to_string()
            } else {
                format!("{y}.{s}")
            }
        };
        return Some(format!("{}-{}", wrap(left), wrap(right)));
    }
    if token.split('.').next().map(|v| v.len()) == Some(4) {
        Some(token)
    } else {
        Some(format!("{y}.{token}"))
    }
}

pub fn format_merged_folder_name(tags: &[String]) -> String {
    let mut uniq: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for t in tags {
        let cleaned = t.trim().trim_start_matches('#').trim().to_string();
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.to_lowercase()) {
            uniq.push(cleaned);
        }
    }
    uniq.sort_by(|a, b| {
        let na = a.parse::<i64>().ok();
        let nb = b.parse::<i64>().ok();
        match (na, nb) {
            (Some(x), Some(y)) => x
                .cmp(&y)
                .then_with(|| a.to_lowercase().cmp(&b.to_lowercase())),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.to_lowercase().cmp(&b.to_lowercase()),
        }
    });
    if uniq.is_empty() {
        return "_未分类".to_string();
    }
    let name = uniq.join(" ");
    sanitize_name(&name, 180)
}

/// 从标签目录名解析标签（新布局无 `#` 前缀，兼容旧 `#标签` 目录名）。
pub fn folder_name_tags(name: &str) -> Vec<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "_未分类" || looks_like_date_folder(trimmed) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in trimmed.split_whitespace() {
        let tag = normalize_tag_name(raw.trim_start_matches('#'));
        if tag.is_empty() {
            continue;
        }
        if seen.insert(tag.to_lowercase()) {
            out.push(tag);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 跨消息标签并查集 / 关联目录合并（移植自 telegramdl organizer.py）
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct TagUnionFind {
    parent: std::collections::HashMap<String, String>,
    display: std::collections::HashMap<String, String>,
}

impl TagUnionFind {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(tag: &str) -> String {
        tag.trim().trim_start_matches('#').trim().to_lowercase()
    }

    pub fn add(&mut self, tag: &str) -> String {
        let key = Self::key(tag);
        if key.is_empty() {
            return key;
        }
        if !self.parent.contains_key(&key) {
            self.parent.insert(key.clone(), key.clone());
            self.display.insert(
                key.clone(),
                tag.trim().trim_start_matches('#').trim().to_string(),
            );
        }
        key
    }

    pub fn find(&mut self, tag: &str) -> String {
        let key = self.add(tag);
        if key.is_empty() {
            return key;
        }
        let mut cur = key.clone();
        while let Some(p) = self.parent.get(&cur)
            && *p != cur
        {
            let mut root = p.clone();
            while let Some(next) = self.parent.get(&root)
                && *next != root
            {
                root = next.clone();
            }
            self.parent.insert(cur.clone(), root.clone());
            cur = root;
        }
        cur
    }

    pub fn union(&mut self, a: &str, b: &str) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra.is_empty() || rb.is_empty() || ra == rb {
            return;
        }
        self.parent.insert(rb, ra);
    }

    pub fn union_group(&mut self, tags: &[String]) {
        let cleaned: Vec<String> = tags
            .iter()
            .filter(|t| !Self::key(t).is_empty())
            .cloned()
            .collect();
        let Some(first) = cleaned.first() else {
            return;
        };
        self.add(first);
        for t in cleaned.iter().skip(1) {
            self.union(first, t);
        }
    }

    pub fn components(&mut self) -> Vec<Vec<String>> {
        let keys: Vec<String> = self.parent.keys().cloned().collect();
        let mut groups: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for key in keys {
            let root = self.find(&key);
            let name = self
                .display
                .get(&key)
                .cloned()
                .unwrap_or_else(|| key.clone());
            let list = groups.entry(root).or_default();
            if !list.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
                list.push(name);
            }
        }
        let mut out: Vec<Vec<String>> = Vec::new();
        for (_, mut members) in groups {
            members.sort_by(|a, b| {
                let na = a.parse::<i64>().ok();
                let nb = b.parse::<i64>().ok();
                match (na, nb) {
                    (Some(x), Some(y)) => x
                        .cmp(&y)
                        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase())),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => a.to_lowercase().cmp(&b.to_lowercase()),
                }
            });
            out.push(members);
        }
        out.sort_by_key(|a| a.join(" "));
        out
    }

    pub fn build_tag_to_folder(&mut self) -> std::collections::HashMap<String, String> {
        let comps = self.components();
        let mut out = std::collections::HashMap::new();
        for members in comps {
            let folder = format_merged_folder_name(&members);
            for m in &members {
                out.insert(m.clone(), folder.clone());
                out.insert(m.to_lowercase(), folder.clone());
            }
        }
        out
    }

    pub fn expand_seeds(&mut self, seeds: &[String]) -> Vec<String> {
        if seeds.is_empty() {
            return Vec::new();
        }
        let comps = self.components();
        let mut out: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for seed in seeds {
            let key = Self::key(seed);
            if key.is_empty() {
                continue;
            }
            let display = seed.trim().trim_start_matches('#').trim().to_string();
            if seen.insert(key.clone()) {
                out.push(display);
            }
            let comp = comps
                .iter()
                .find(|members| members.iter().any(|m| m.to_lowercase() == key));
            if let Some(members) = comp {
                for m in members {
                    let lk = m.to_lowercase();
                    if seen.insert(lk) {
                        out.push(m.clone());
                    }
                }
            }
        }
        out
    }
}

pub fn strip_relation_blacklist(tags: &[String], blacklist: &HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in tags {
        let name = normalize_tag_name(t);
        if name.is_empty() {
            continue;
        }
        let key = name.to_lowercase();
        if blacklist.contains(&key) || !seen.insert(key) {
            continue;
        }
        out.push(name);
    }
    out
}

pub fn build_tag_uf_from_tag_groups(
    groups: &[Vec<String>],
    blacklist: &HashSet<String>,
) -> TagUnionFind {
    let mut uf = TagUnionFind::new();
    for group in groups {
        let tags = strip_relation_blacklist(group, blacklist);
        if !tags.is_empty() {
            uf.union_group(&tags);
        }
    }
    uf
}

pub fn build_tag_folder_map_from_texts(
    texts: &[String],
    blacklist: &HashSet<String>,
) -> std::collections::HashMap<String, String> {
    let mut uf = TagUnionFind::new();
    for text in texts {
        let tags = strip_relation_blacklist(&extract_tags(text), blacklist);
        if !tags.is_empty() {
            uf.union_group(&tags);
        }
    }
    uf.build_tag_to_folder()
}

fn tag_uf_from_group_dir(
    group_dir: Option<&std::path::Path>,
    extra_groups: &[Vec<String>],
    blacklist: &HashSet<String>,
) -> TagUnionFind {
    let mut uf = TagUnionFind::new();
    if let Some(dir) = group_dir
        && dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                let tags = strip_relation_blacklist(&folder_name_tags(name), blacklist);
                if !tags.is_empty() {
                    uf.union_group(&tags);
                }
            }
        }
    }
    for group in extra_groups {
        let tags = strip_relation_blacklist(group, blacklist);
        if !tags.is_empty() {
            uf.union_group(&tags);
        }
    }
    uf
}

pub fn build_tag_folder_map_from_groups(
    groups: &[Vec<String>],
    group_dir: Option<&std::path::Path>,
    blacklist: &HashSet<String>,
) -> std::collections::HashMap<String, String> {
    let mut uf = tag_uf_from_group_dir(group_dir, &[], blacklist);
    for group in groups {
        let tags = strip_relation_blacklist(group, blacklist);
        if !tags.is_empty() {
            uf.union_group(&tags);
        }
    }
    uf.build_tag_to_folder()
}

pub fn expand_tags_via_cooccurrence(
    seeds: &[String],
    groups: &[Vec<String>],
    blacklist: &HashSet<String>,
) -> Vec<String> {
    let seed_list = {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for s in seeds {
            let name = normalize_tag_name(s);
            if !name.is_empty() && seen.insert(name.to_lowercase()) {
                out.push(name);
            }
        }
        out
    };
    if seed_list.is_empty() {
        return Vec::new();
    }
    let mut uf = build_tag_uf_from_tag_groups(groups, blacklist);
    uf.expand_seeds(&seed_list)
}

fn folder_map_lookup<'a>(
    map: &'a std::collections::HashMap<String, String>,
    tag: &str,
) -> Option<&'a String> {
    if map.is_empty() || tag.is_empty() {
        return None;
    }
    if let Some(v) = map.get(tag) {
        return Some(v);
    }
    let key = tag.trim().trim_start_matches('#').to_lowercase();
    if let Some(v) = map.get(&key) {
        return Some(v);
    }
    map.iter()
        .find(|(k, _)| k.to_lowercase() == key)
        .map(|(_, v)| v)
}

pub fn resolve_related_folder_name(
    tags: &[String],
    tag_folder_map: Option<&std::collections::HashMap<String, String>>,
    blacklist: &HashSet<String>,
) -> String {
    let ordered = strip_relation_blacklist(tags, blacklist);
    if ordered.is_empty() {
        return "_未分类".to_string();
    }
    let mut best: Option<String> = None;
    let mut best_n: i32 = -1;
    if let Some(map) = tag_folder_map {
        for t in &ordered {
            if let Some(mapped) = folder_map_lookup(map, t) {
                let n = folder_name_tags(mapped).len() as i32;
                if n > best_n {
                    best_n = n;
                    best = Some(mapped.clone());
                }
            }
        }
    }
    if let Some(best) = best {
        let mut members = strip_relation_blacklist(&folder_name_tags(&best), blacklist);
        let have: HashSet<String> = members.iter().map(|m| m.to_lowercase()).collect();
        let extra: Vec<String> = ordered
            .into_iter()
            .filter(|t| !have.contains(&t.to_lowercase()))
            .collect();
        if !extra.is_empty() {
            members.extend(extra);
            return format_merged_folder_name(&members);
        }
        if members.is_empty() {
            return "_未分类".to_string();
        }
        return format_merged_folder_name(&members);
    }
    format_merged_folder_name(&ordered)
}

pub fn canonical_tag_folder(
    group_dir: Option<&std::path::Path>,
    tags: &[String],
    tag_folder_map: Option<&std::collections::HashMap<String, String>>,
    blacklist: &HashSet<String>,
) -> String {
    if tags.is_empty() {
        return "_未分类".to_string();
    }
    let mut mapping = tag_folder_map.cloned().unwrap_or_default();
    if let Some(dir) = group_dir {
        let disk_map =
            tag_uf_from_group_dir(Some(dir), &[tags.to_vec()], blacklist).build_tag_to_folder();
        for (tag, folder) in disk_map {
            let prev = folder_map_lookup(&mapping, &tag).cloned();
            let newer = prev
                .as_ref()
                .map(|p| folder_name_tags(&folder).len() >= folder_name_tags(p).len())
                .unwrap_or(true);
            if newer {
                mapping.insert(tag.clone(), folder.clone());
                mapping.insert(tag.to_lowercase(), folder);
            }
        }
    }
    resolve_related_folder_name(
        tags,
        if mapping.is_empty() {
            None
        } else {
            Some(&mapping)
        },
        blacklist,
    )
}

/// 目录合并结果：(日志行, 原目录, 目标目录)
pub type FolderMove = (String, std::path::PathBuf, std::path::PathBuf);

/// 旧版日期子目录名：7.11 / 7.11-7.14 / 2025.7.11 / 2025.7.11-2025.7.14 / 7.11-14
static DATE_FOLDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:20\d{2}\.)?\d{1,2}\.\d{1,2}(?:-(?:(?:20\d{2}\.)?\d{1,2}(?:\.\d{1,2})?|\d{1,2}))?$",
    )
    .expect("date folder regex")
});

pub fn looks_like_date_folder(name: &str) -> bool {
    DATE_FOLDER_RE.is_match(name.trim())
}

pub fn prune_empty_dirs(root: &std::path::Path, stop_at: Option<&std::path::Path>) -> usize {
    if !root.is_dir() {
        return 0;
    }
    let mut removed = 0usize;
    let stop = stop_at.and_then(|p| p.canonicalize().ok());
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                removed += prune_empty_dirs(&p, stop_at);
            }
        }
    }
    let is_stop = stop.is_some()
        && root
            .canonicalize()
            .map(|p| Some(p) == stop)
            .unwrap_or(false);
    if !is_stop
        && std::fs::read_dir(root)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
        && std::fs::remove_dir(root).is_ok()
    {
        removed += 1;
    }
    removed
}

/// 把日期命名子目录里的内容上移到父目录（旧版布局迁移）。
pub fn flatten_date_dirs_under_group(group_dir: &std::path::Path) -> Vec<FolderMove> {
    if !group_dir.is_dir() {
        return Vec::new();
    }
    let mut parents = vec![group_dir.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(group_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                parents.push(p);
            }
        }
    }
    let mut moves = Vec::new();
    for parent in parents {
        let Ok(entries) = std::fs::read_dir(&parent) else {
            continue;
        };
        for e in entries.flatten() {
            let child = e.path();
            if !child.is_dir() {
                continue;
            }
            let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !looks_like_date_folder(name) {
                continue;
            }
            if merge_tree_into(&child, &parent).is_err() {
                continue;
            }
            let line = if parent == group_dir {
                format!("日期子目录已合并: {name} → （群根）")
            } else {
                let pname = parent
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                format!("日期子目录已合并: {pname}/{name} → {pname}/")
            };
            moves.push((line, child, parent.clone()));
        }
    }
    moves
}

const LEGACY_MEDIA_TYPE_DIRS: &[&str] = &[
    "photo",
    "video",
    "document",
    "audio",
    "voice",
    "video_note",
    "file",
    "sticker",
];

/// 旧版媒体类型目录收敛到 `_未分类`。
pub fn collapse_legacy_media_dirs(group_dir: &std::path::Path) -> Vec<FolderMove> {
    if !group_dir.is_dir() {
        return Vec::new();
    }
    let dst = group_dir.join("_未分类");
    let mut moves = Vec::new();
    let Ok(entries) = std::fs::read_dir(group_dir) else {
        return Vec::new();
    };
    for e in entries.flatten() {
        let child = e.path();
        if !child.is_dir() {
            continue;
        }
        let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !LEGACY_MEDIA_TYPE_DIRS.contains(&name) {
            continue;
        }
        if merge_tree_into(&child, &dst).is_err() {
            continue;
        }
        moves.push((
            format!("类型目录已合并: {name}/ → _未分类/"),
            child,
            dst.clone(),
        ));
    }
    moves
}

/// 将已有群组目录整理为标签单一布局：扁平化日期子目录、收敛旧类型目录。
pub fn reorganize_group_to_tag_layout(group_dir: &std::path::Path) -> Vec<FolderMove> {
    if !group_dir.is_dir() {
        return Vec::new();
    }
    let mut moves = Vec::new();
    for _ in 0..4 {
        let batch = flatten_date_dirs_under_group(group_dir);
        if batch.is_empty() {
            break;
        }
        moves.extend(batch);
    }
    moves.extend(collapse_legacy_media_dirs(group_dir));
    for _ in 0..4 {
        let batch = flatten_date_dirs_under_group(group_dir);
        if batch.is_empty() {
            break;
        }
        moves.extend(batch);
    }
    moves
}

fn move_path_unique(src: &std::path::Path, dst_dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst_dir)?;
    let name = src
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let mut target = dst_dir.join(&name);
    if target.exists() {
        let p = std::path::Path::new(&name);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(&name);
        let ext = p.extension().and_then(|s| s.to_str());
        let mut i = 1;
        loop {
            let alt_name = match ext {
                Some(e) if !e.is_empty() => format!("{stem}_{i}.{e}"),
                _ => format!("{stem}_{i}"),
            };
            let alt = dst_dir.join(alt_name);
            if !alt.exists() {
                target = alt;
                break;
            }
            i += 1;
        }
    }
    std::fs::rename(src, target)
}

fn merge_tree_into(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            merge_tree_into(&p, &dst.join(entry.file_name()))?;
        } else {
            move_path_unique(&p, dst)?;
        }
    }
    if std::fs::read_dir(src)?.next().is_none() {
        let _ = std::fs::remove_dir(src);
    }
    Ok(())
}

pub fn merge_related_tag_folders(
    group_dir: &std::path::Path,
    extra_tag_groups: &[Vec<String>],
    blacklist: &HashSet<String>,
) -> Vec<FolderMove> {
    if !group_dir.is_dir() {
        return Vec::new();
    }
    let mut tag_dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(group_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir()
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
                && !folder_name_tags(name).is_empty()
            {
                tag_dirs.push(p);
            }
        }
    }
    if tag_dirs.len() < 2 && extra_tag_groups.is_empty() {
        return Vec::new();
    }
    let tag_to_folder =
        build_tag_folder_map_from_groups(extra_tag_groups, Some(group_dir), blacklist);
    if tag_to_folder.is_empty() {
        return Vec::new();
    }
    let mut plan: Vec<(std::path::PathBuf, String)> = Vec::new();
    for d in &tag_dirs {
        let Some(name) = d.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let tags = folder_name_tags(name);
        let target = resolve_related_folder_name(&tags, Some(&tag_to_folder), blacklist);
        if !target.is_empty() && target != name && target != "_未分类" {
            plan.push((d.clone(), target));
        }
    }
    if plan.is_empty() {
        return Vec::new();
    }
    let mut moves = Vec::new();
    for (src, target_name) in plan {
        if !src.exists() {
            continue;
        }
        let dst = group_dir.join(&target_name);
        if merge_tree_into(&src, &dst).is_ok() {
            let old_name = src
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            moves.push((format!("合并目录: {old_name} → {target_name}"), src, dst));
        }
    }
    moves
}

/// 标签目录 + 日期子目录。黑名单中的 hub 标签不参与建夹。
pub fn resolve_folder_parts(
    caption: &str,
    filename: Option<&str>,
    blacklist: &HashSet<String>,
) -> Vec<String> {
    let tags = extract_tags(caption);
    let filtered: Vec<String> = tags
        .into_iter()
        .filter(|t| !blacklist.contains(&t.to_lowercase()))
        .collect();
    let tag_dir = if filtered.is_empty() {
        "_未分类".to_string()
    } else {
        format_merged_folder_name(&filtered)
    };
    let mut parts = vec![sanitize_name(&tag_dir, 120)];
    if let Some(date) = resolve_date_folder(caption, filename) {
        parts.push(sanitize_name(&date, 60));
    }
    parts
}

pub fn default_extension(media_type: &str) -> &'static str {
    match media_type {
        "photo" => "jpg",
        "video" | "video_note" => "mp4",
        "voice" => "ogg",
        "audio" => "mp3",
        "sticker" => "webp",
        _ => "",
    }
}

pub fn build_filename(
    original_name: Option<&str>,
    _caption: &str,
    media_type: &str,
    message_id: i32,
) -> String {
    if let Some(name) = original_name.filter(|s| !s.trim().is_empty()) {
        return sanitize_name(name, 180);
    }
    let ext = default_extension(media_type);
    let ty = if media_type.is_empty() {
        "file"
    } else {
        media_type
    };
    if ext.is_empty() {
        format!("{ty}_{message_id}")
    } else {
        format!("{ty}_{message_id}.{ext}")
    }
}

pub fn matches_include_tags(
    caption: &str,
    include_tags: &[String],
    mode: &str,
    blacklist: &HashSet<String>,
) -> bool {
    if include_tags.is_empty() {
        return true;
    }
    let cap_tags: Vec<String> = extract_tags(caption)
        .into_iter()
        .map(|t| t.to_lowercase())
        .collect();
    let wanted: Vec<String> = include_tags
        .iter()
        .map(|t| normalize_tag_name(t).to_lowercase())
        .filter(|t| !t.is_empty() && !blacklist.contains(t))
        .collect();
    if wanted.is_empty() {
        return true;
    }
    if mode == "all" {
        wanted.iter().all(|w| cap_tags.contains(w))
    } else {
        wanted.iter().any(|w| cap_tags.contains(w))
    }
}

pub fn matches_keywords(caption: &str, keywords: &[String], mode: &str) -> bool {
    if keywords.is_empty() {
        return true;
    }
    let lower = caption.to_lowercase();
    if mode == "all" {
        keywords.iter().all(|k| lower.contains(&k.to_lowercase()))
    } else {
        keywords.iter().any(|k| lower.contains(&k.to_lowercase()))
    }
}

pub fn matches_file_size(size: u64, min_bytes: u64, max_bytes: u64) -> bool {
    if size == 0 {
        return true;
    }
    if min_bytes > 0 && size < min_bytes {
        return false;
    }
    if max_bytes > 0 && size > max_bytes {
        return false;
    }
    true
}

pub fn matches_file_formats(ext: &str, media_type: &str, formats: &serde_json::Value) -> bool {
    let ext = ext.trim_start_matches('.').to_lowercase();
    let media_type = media_type.to_lowercase();
    let check = |allowed: &[String]| -> bool {
        allowed.is_empty()
            || allowed.iter().any(|a| {
                let a = a.trim().trim_start_matches('.').to_lowercase();
                !a.is_empty()
                    && (a == ext || (ext.is_empty() && media_type == "photo" && a == "jpg"))
            })
    };
    match formats {
        serde_json::Value::Object(map) => {
            let Some(v) = map
                .get(&media_type)
                .or_else(|| map.get(&media_type.to_lowercase()))
            else {
                return true;
            };
            let allowed: Vec<String> = match v {
                serde_json::Value::Array(arr) => arr
                    .iter()
                    .map(|x| x.as_str().unwrap_or("").to_string())
                    .collect(),
                serde_json::Value::String(s) => s
                    .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
                    .map(|x| x.to_string())
                    .collect(),
                _ => Vec::new(),
            };
            check(&allowed)
        }
        serde_json::Value::Array(arr) => {
            let allowed: Vec<String> = arr
                .iter()
                .map(|x| x.as_str().unwrap_or("").to_string())
                .collect();
            check(&allowed)
        }
        serde_json::Value::String(s) => {
            let allowed: Vec<String> = s
                .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
                .map(|x| x.to_string())
                .collect();
            check(&allowed)
        }
        _ => true,
    }
}

static LOCAL_MSG_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"_(\d+)(?:_\d+)?\.[^.]+$").expect("local msg id regex"));

/// 从文件名解析内嵌的消息 ID（`name_123.mp4` / `name_123_1.mp4` / `photo_123.jpg.part`）。
pub fn message_id_from_filename(name: &str) -> Option<i64> {
    let base = name.strip_suffix(".part").unwrap_or(name);
    LOCAL_MSG_ID_RE
        .captures(base)
        .and_then(|c| c[1].parse::<i64>().ok())
}

/// 下载模式归一：legacy `all/date` → sequential，`tags` → monitor。
pub fn normalize_download_mode(value: &str) -> &'static str {
    match value.trim().to_lowercase().as_str() {
        "monitor" | "tags" => "monitor",
        _ => "sequential",
    }
}

/// 扫描目录内文件名带消息 ID 的完整文件。
pub fn collect_local_message_ids(
    group_dir: &std::path::Path,
    known_message_ids: Option<&HashSet<i64>>,
) -> HashSet<i64> {
    let mut found = HashSet::new();
    if !group_dir.exists() {
        return found;
    }
    let mut stack = vec![group_dir.to_path_buf()];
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
            if name.ends_with(".part") {
                continue;
            }
            let Some(cap) = LOCAL_MSG_ID_RE.captures(name) else {
                continue;
            };
            let Ok(mid) = cap[1].parse::<i64>() else {
                continue;
            };
            if let Some(known) = known_message_ids
                && !known.contains(&mid)
            {
                continue;
            }
            found.insert(mid);
        }
    }
    found
}

/// 在群组目录内查找指定消息 ID 对应的已完成文件。
pub fn find_local_file_for_message(
    group_dir: &std::path::Path,
    message_id: i64,
    expected_size: u64,
) -> Option<std::path::PathBuf> {
    if !group_dir.exists() {
        return None;
    }
    let suffix_re = format!(r"_{message_id}(?:_\d+)?\.[^.]+$");
    let Ok(re) = Regex::new(&suffix_re) else {
        return None;
    };
    let mut stack = vec![group_dir.to_path_buf()];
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
            if name.ends_with(".part") || !re.is_match(name) {
                continue;
            }
            if file_looks_complete(&path, expected_size) {
                return Some(path);
            }
        }
    }
    None
}

pub fn file_looks_complete(path: &std::path::Path, expected_size: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.ends_with(".part"))
    {
        return false;
    }
    let size = meta.len();
    if size == 0 {
        return false;
    }
    if expected_size > 0 && size != expected_size {
        return false;
    }
    true
}

pub fn build_identical_file_index(
    group_dir: &std::path::Path,
) -> std::collections::HashMap<(String, u64), std::path::PathBuf> {
    let mut index = std::collections::HashMap::new();
    if !group_dir.exists() {
        return index;
    }
    let mut stack = vec![group_dir.to_path_buf()];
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
            if name.ends_with(".part") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() == 0 {
                continue;
            }
            let key = (name.to_lowercase(), meta.len());
            index.entry(key).or_insert(path);
        }
    }
    index
}

pub fn find_identical_file(
    filename: &str,
    expected_size: u64,
    dup_index: Option<&std::collections::HashMap<(String, u64), std::path::PathBuf>>,
) -> Option<std::path::PathBuf> {
    let name = filename.trim();
    if name.is_empty() || name.ends_with(".part") || expected_size == 0 || dup_index.is_none() {
        return None;
    }
    let key = (name.to_lowercase(), expected_size);
    dup_index
        .and_then(|m| m.get(&key))
        .filter(|p| file_looks_complete(p, expected_size))
        .cloned()
}

/// 选择下载目标路径，返回 (路径, 是否已完整存在)。
pub fn resolve_download_path(
    directory: &std::path::Path,
    filename: &str,
    message_id: i32,
    expected_size: u64,
) -> (std::path::PathBuf, bool) {
    let _ = std::fs::create_dir_all(directory);
    let primary = directory.join(filename);
    let stem = primary
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let ext = primary.extension().and_then(|s| s.to_str());
    let with_id_name = match ext {
        Some(e) if !e.is_empty() => format!("{stem}_{message_id}.{e}"),
        _ => format!("{stem}_{message_id}"),
    };
    let with_id = directory.join(with_id_name);
    for candidate in [&primary, &with_id] {
        if file_looks_complete(candidate, expected_size) {
            return (candidate.clone(), true);
        }
    }
    if !primary.exists() {
        return (primary, false);
    }
    if !with_id.exists() {
        return (with_id, false);
    }
    let mut i = 1;
    loop {
        let alt_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem}_{message_id}_{i}.{e}"),
            _ => format!("{stem}_{message_id}_{i}"),
        };
        let alt = directory.join(alt_name);
        if file_looks_complete(&alt, expected_size) {
            return (alt, true);
        }
        if !alt.exists() {
            return (alt, false);
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_dates() {
        assert_eq!(
            extract_tags("#风流狗尾巴 7.18自录 #1#2"),
            vec!["风流狗尾巴", "1", "2"]
        );
        assert_eq!(
            extract_tags("#不是仙女！！后面文案 #coco~，#死鬼，测试 #a.b #带_下划线"),
            vec!["不是仙女", "coco", "死鬼", "a", "带_下划线"]
        );
        assert_eq!(extract_date_token("#a 7.24-8.25"), Some("7.24-8.25".into()));
        assert_eq!(extract_date_token("7月18日"), Some("7.18".into()));
        assert_eq!(
            resolve_date_folder("7.18", Some("VID_20260718_x.mp4")),
            Some("2026.7.18".into())
        );
        assert_eq!(format_merged_folder_name(&["2".into(), "1".into()]), "1 2");
        assert_eq!(folder_name_tags("#旧标签 新标签"), vec!["旧标签", "新标签"]);
        assert_eq!(sanitize_name("a/b:c", 120), "a_b_c");
    }
}
