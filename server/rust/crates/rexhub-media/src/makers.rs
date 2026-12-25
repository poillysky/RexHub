use std::collections::{BTreeMap, HashSet};

use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::Future;
use serde_json::{Map, Value, json};

use rexhub_core::ApiError;
use rexhub_core::avdb::{self, exact_torrents_from_raw};
use rexhub_core::serde_util::QueryMap;

use crate::MediaService;
use crate::util::{
    arg_i64, arg_str, b_field, f_field, first_arr_str, i_field, makers_user, py_str, py_truthy,
    q_bool, q_i64, q_str, raw_json, s_field, s_null,
};

pub const CATEGORIES: [(&str, &str); 5] = [
    ("0", "有码"),
    ("1", "无码"),
    ("2", "欧美"),
    ("3", "FC2"),
    ("4", "动漫"),
];
const RANK_CATEGORIES: [&str; 4] = ["0", "1", "2", "3"];
const PERIODS: [(&str, &str); 3] = [("daily", "日榜"), ("weekly", "周榜"), ("monthly", "月榜")];
const PLAYBACK_FILTERS: [(&str, &str); 2] = [("all", "热播"), ("high_score", "热门")];
const LATEST_FILTERS: [(&str, &str); 3] = [
    ("all", "全部"),
    ("magnets", "含磁链"),
    ("subtitle", "含字幕"),
];

fn category_label(cat: &str) -> &'static str {
    CATEGORIES
        .iter()
        .find(|(k, _)| *k == cat)
        .map(|(_, v)| *v)
        .unwrap_or("有码")
}

fn period_label(per: &str) -> &'static str {
    PERIODS
        .iter()
        .find(|(k, _)| *k == per)
        .map(|(_, v)| *v)
        .unwrap_or("日榜")
}

fn valid_cat(cat: &str) -> String {
    if CATEGORIES.iter().any(|(k, _)| *k == cat) {
        cat.to_string()
    } else {
        "0".to_string()
    }
}

fn avdb_err(e: ApiError) -> ApiError {
    ApiError::bad_gateway(e.detail_str().unwrap_or("AVDB 查询失败").to_string())
}

async fn cached_list<F>(
    inner: &crate::MediaInner,
    key: &str,
    fut: F,
) -> rexhub_core::ApiResult<Value>
where
    F: Future<Output = rexhub_core::ApiResult<Value>>,
{
    let base = inner.avdb.get_config(false).await.base_url;
    let full_key = format!("{base}|{key}");
    if let Some(hit) = inner.makers_cache.get(&full_key, avdb::LIST_TTL_SECS).await {
        return Ok(hit);
    }
    match fut.await {
        Ok(value) => {
            inner.makers_cache.put(full_key, value.clone(), 256).await;
            Ok(value)
        }
        Err(err) => {
            if let Some(stale) = inner.makers_cache.stale(&full_key).await {
                Ok(stale)
            } else {
                Err(avdb_err(err))
            }
        }
    }
}

fn norm_movie(raw: &Value) -> Value {
    let cover = s_field(raw, &["cover_url", "coverUrl", "cover"]);
    let preview = first_arr_str(raw.get("preview_images"))
        .first()
        .map(|p| s_field(p, &["thumb_url", "thumbUrl", "large_url"]))
        .unwrap_or_default();
    json!({
        "id": s_field(raw, &["id", "movie_id", "movieId", "code_id"]),
        "number": s_field(raw, &["number", "code", "movie_number"]),
        "title": s_field(raw, &["title", "name"]),
        "coverUrl": if cover.is_empty() { Value::Null } else { json!(cover) },
        "thumbUrl": s_null(raw, &["thumb_url", "thumbUrl"]),
        "previewUrl": if preview.is_empty() { Value::Null } else { json!(preview) },
        "releaseDate": s_null(raw, &["release_date", "releaseDate"]),
        "duration": i_field(raw.get("duration"), 0),
        "magnetsCount": i_field(raw.get("magnets_count").or_else(|| raw.get("magnetsCount")), 0),
        "hasCnsub": b_field(raw.get("has_cnsub").filter(|v| py_truthy(v)).or_else(|| raw.get("hasCnsub"))),
    })
}

fn movie_rows(data: &Value) -> Vec<Value> {
    let rows = data.get("movies").unwrap_or(data);
    first_arr_str(Some(rows))
        .iter()
        .filter(|r| r.is_object())
        .map(norm_movie)
        .filter(|m| {
            m.get("id")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        })
        .collect()
}

fn norm_person(raw: &Value) -> Option<Value> {
    if let Value::String(s) = raw {
        let name = s.trim();
        return if name.is_empty() {
            None
        } else {
            Some(json!({"id": "", "name": name, "avatarUrl": null}))
        };
    }
    if !raw.is_object() {
        return None;
    }
    let name = s_field(raw, &["name", "actor_name"]);
    if name.is_empty() {
        return None;
    }
    Some(json!({
        "id": s_field(raw, &["id", "actor_id"]),
        "name": name,
        "avatarUrl": s_null(raw, &["avatar_url", "avatarUrl", "image"]),
    }))
}

fn norm_tag(raw: &Value) -> String {
    match raw {
        Value::String(s) => s.trim().to_string(),
        Value::Object(_) => s_field(raw, &["name", "tag"]),
        _ => String::new(),
    }
}

fn norm_magnet(raw: &Value) -> Value {
    let mut size = s_field(raw, &["size"]);
    let size_bytes = i_field(raw.get("size_bytes").or_else(|| raw.get("sizeBytes")), 0);
    if size.is_empty() && size_bytes > 0 {
        size = format!("{:.1} GB", size_bytes as f64 / 1024f64.powi(3));
    } else if !size.is_empty() && size.chars().all(|c| c.is_ascii_digit()) {
        size = format!("{size} MB");
    }
    json!({
        "name": s_field(raw, &["name", "title"]),
        "url": s_field(raw, &["magnet_url", "magnetUrl", "url", "link"]),
        "size": if size.is_empty() { Value::Null } else { json!(size) },
        "sizeBytes": size_bytes,
        "createdAt": s_null(raw, &["created_at", "createdAt"]),
        "filesCount": i_field(raw.get("files_count").or_else(|| raw.get("filesCount")), 0),
        "hasCnsub": b_field(raw.get("cnsub")),
        "hd": b_field(raw.get("hd")),
    })
}

fn share_url(data: &Value) -> String {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"https?://\S+").unwrap());
    let text = s_field(data, &["share_info", "shareInfo"]);
    RE.find(&text)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

fn norm_entity(raw: Option<&Value>) -> Option<Value> {
    let raw = raw.filter(|v| v.is_object())?;
    let name = s_field(raw, &["name"]);
    if name.is_empty() {
        return None;
    }
    Some(json!({
        "id": s_field(raw, &["id"]),
        "type": i_field(raw.get("type"), -1),
        "name": name,
        "videosCount": i_field(raw.get("videos_count"), 0),
    }))
}

fn truthy_or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(v) if py_truthy(v) => Some(v),
        _ => b,
    }
}

fn norm_list(raw: Option<&Value>) -> Option<Value> {
    let raw = raw.filter(|v| v.is_object())?;
    let name = s_field(raw, &["name"]);
    let id = s_field(raw, &["id"]);
    if name.is_empty() || id.is_empty() {
        return None;
    }
    let share = share_url(raw);
    Some(json!({
        "id": id,
        "name": name,
        "description": s_null(raw, &["description"]),
        "moviesCount": i_field(raw.get("movies_count"), 0),
        "viewsCount": i_field(raw.get("views_count"), 0),
        "collectionsCount": i_field(raw.get("collections_count"), 0),
        "isDefault": b_field(raw.get("is_default")),
        "shareUrl": if share.is_empty() { Value::Null } else { json!(share) },
        "createdAt": s_null(raw, &["created_at"]),
    }))
}

fn sniff_image(raw: &[u8]) -> &'static str {
    if raw.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        "image/webp"
    } else if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if raw.starts_with(b"GIF") {
        "image/gif"
    } else if raw.starts_with(b"BM") {
        "image/bmp"
    } else {
        "image/jpeg"
    }
}

fn word_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric()
            || ('\u{3040}'..='\u{30ff}').contains(&ch)
            || ('\u{4e00}'..='\u{9fff}').contains(&ch)
        {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn resolve_maker_words(name: &str, row_name: &str) -> (i64, i64) {
    let a: HashSet<String> = word_tokens(name).into_iter().collect();
    let b: HashSet<String> = word_tokens(row_name).into_iter().collect();
    if a.is_empty() || b.is_empty() {
        return (0, 0);
    }
    let ca: String = a.iter().cloned().collect::<Vec<_>>().concat();
    let cb: String = b.iter().cloned().collect::<Vec<_>>().concat();
    let compact_a: String = word_tokens(name).concat();
    let compact_b: String = word_tokens(row_name).concat();
    if a == b || compact_a == compact_b || ca == cb {
        (3, 0)
    } else if a.is_subset(&b) {
        (2, 0)
    } else {
        (0, 0)
    }
}

fn sort_key_torrent(t: &Value) -> (String, i64) {
    (
        t.get("postTime")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        t.get("seeders").and_then(Value::as_i64).unwrap_or(0),
    )
}

const STREAM_URL_KEYS: [&str; 8] = [
    "m3u8",
    "play_url",
    "playUrl",
    "stream_url",
    "streamUrl",
    "src",
    "url",
    "link",
];

fn http_url(v: &Value) -> String {
    v.as_str()
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .unwrap_or("")
        .to_string()
}

fn find_play_url(data: &Value) -> String {
    match data {
        Value::String(_) => http_url(data),
        Value::Object(obj) => {
            for key in STREAM_URL_KEYS {
                let found = http_url(obj.get(key).unwrap_or(&Value::Null));
                if !found.is_empty() {
                    return found;
                }
            }
            for value in obj.values() {
                let found = find_play_url(value);
                if !found.is_empty() {
                    return found;
                }
            }
            String::new()
        }
        Value::Array(arr) => arr
            .iter()
            .map(find_play_url)
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn stream_item(url: &str, title: &str) -> Value {
    let playable = !url.is_empty();
    json!({
        "addon": "AVDB",
        "addonSlug": "avdb",
        "name": title,
        "title": title,
        "url": url,
        "externalUrl": if playable { "" } else { url },
        "infoHash": "",
        "fileIdx": null,
        "filename": "",
        "size": null,
        "kind": if playable { "direct" } else { "external" },
        "playable": playable,
        "source": "avdb",
    })
}

impl crate::MediaInner {
    pub async fn fetch_rank(&self, category: &str, period: &str) -> rexhub_core::ApiResult<Value> {
        let cat = valid_cat(category);
        let per = if PERIODS.iter().any(|(k, _)| *k == period) {
            period
        } else {
            "daily"
        };
        if !RANK_CATEGORIES.contains(&cat.as_str()) {
            return Ok(json!({
                "category": cat, "categoryLabel": category_label(&cat),
                "period": per, "periodLabel": period_label(per),
                "supported": false, "items": [],
            }));
        }
        let avdb = self.avdb.clone();
        let (c, p) = (cat.clone(), per.to_string());
        let items = cached_list(self, &format!("rank-{cat}-{per}"), async move {
            avdb.request_json(
                "/api/v1/javdb/rankings",
                Some(&json!({"type": c, "period": p})),
            )
            .await
            .map(|d| json!(movie_rows(&d)))
        })
        .await?;
        Ok(json!({
            "category": cat, "categoryLabel": category_label(&cat),
            "period": per, "periodLabel": period_label(per),
            "supported": true, "items": items,
        }))
    }

    pub async fn fetch_playback(
        &self,
        period: &str,
        filter_by: &str,
    ) -> rexhub_core::ApiResult<Value> {
        let per = if PERIODS.iter().any(|(k, _)| *k == period) {
            period
        } else {
            "daily"
        };
        let flt = if PLAYBACK_FILTERS.iter().any(|(k, _)| *k == filter_by) {
            filter_by
        } else {
            "all"
        };
        let avdb = self.avdb.clone();
        let (p, f) = (per.to_string(), flt.to_string());
        let items = cached_list(self, &format!("playback-{per}-{flt}"), async move {
            avdb.request_json(
                "/api/v1/javdb/rankings/playback",
                Some(&json!({"period": p, "filter_by": f})),
            )
            .await
            .map(|d| json!(movie_rows(&d)))
        })
        .await?;
        let flabel = PLAYBACK_FILTERS
            .iter()
            .find(|(k, _)| *k == flt)
            .map(|(_, v)| *v)
            .unwrap_or("热播");
        Ok(json!({
            "period": per, "periodLabel": period_label(per), "filterBy": flt,
            "filterLabel": flabel, "items": items,
        }))
    }

    pub async fn fetch_latest(
        &self,
        category: &str,
        page: i64,
        limit: i64,
        sort_by: &str,
        filter_by: &str,
    ) -> rexhub_core::ApiResult<Value> {
        let cat = valid_cat(category);
        let sort = if sort_by == "release" {
            "release"
        } else {
            "update"
        };
        let flt = if LATEST_FILTERS.iter().any(|(k, _)| *k == filter_by) {
            filter_by
        } else {
            "all"
        };
        let avdb = self.avdb.clone();
        let (c, s, f) = (cat.clone(), sort.to_string(), flt.to_string());
        let items = cached_list(
            self,
            &format!("latest-{cat}-{page}-{limit}-{sort}-{flt}"),
            async move {
                avdb.request_json(
                    "/api/v1/javdb/movies/latest",
                    Some(&json!({
                        "type": c, "page": page, "limit": limit, "sort_by": s, "filter_by": f,
                    })),
                )
                .await
                .map(|d| json!(movie_rows(&d)))
            },
        )
        .await?;
        let flabel = LATEST_FILTERS
            .iter()
            .find(|(k, _)| *k == flt)
            .map(|(_, v)| *v)
            .unwrap_or("全部");
        let len = items.as_array().map(Vec::len).unwrap_or(0) as i64;
        Ok(json!({
            "category": cat, "categoryLabel": category_label(&cat), "page": page,
            "sortBy": sort, "filterBy": flt, "filterLabel": flabel,
            "items": items, "hasMore": len >= limit,
        }))
    }

    pub async fn fetch_top(
        &self,
        category: &str,
        page: i64,
        limit: i64,
        year: &str,
    ) -> rexhub_core::ApiResult<Value> {
        let cat = valid_cat(category);
        let yr = year.trim();
        let yr_ok = yr.len() == 4
            && yr.chars().all(|c| c.is_ascii_digit())
            && yr.parse::<i32>().unwrap_or(0) >= 2008;
        if yr_ok {
            let avdb = self.avdb.clone();
            let (y1, y2) = (yr.to_string(), yr.to_string());
            let items = cached_list(self, &format!("top-year-{yr}-{page}-{limit}"), async move {
                avdb.request_json(
                    "/api/v1/javdb/movies/top",
                    Some(&json!({
                        "type": "year", "type_value": y1, "page": page, "limit": limit,
                    })),
                )
                .await
                .map(|d| json!(movie_rows(&d)))
            })
            .await?;
            let mut has_more = false;
            let len = items.as_array().map(Vec::len).unwrap_or(0) as i64;
            if len >= limit && page * limit < 250 {
                let avdb2 = self.avdb.clone();
                let next = cached_list(
                    self,
                    &format!("top-year-{yr}-{}-{limit}", page + 1),
                    async move {
                        avdb2.request_json("/api/v1/javdb/movies/top", Some(&json!({
                        "type": "year", "type_value": y2, "page": page + 1, "limit": limit,
                    }))).await.map(|d| json!(movie_rows(&d)))
                    },
                )
                .await?;
                has_more = next.as_array().map(|a| !a.is_empty()).unwrap_or(false);
            }
            return Ok(json!({
                "category": cat, "categoryLabel": category_label(&cat), "page": page, "year": yr,
                "startRank": (page - 1) * limit + 1, "supported": true, "items": items, "hasMore": has_more,
            }));
        }
        if !RANK_CATEGORIES.contains(&cat.as_str()) {
            return Ok(json!({
                "category": cat, "categoryLabel": category_label(&cat), "page": page, "year": "",
                "startRank": 0, "supported": false, "items": [], "hasMore": false,
            }));
        }
        let start_rank = (page - 1) * limit + 1;
        let avdb = self.avdb.clone();
        let c = cat.clone();
        let items = cached_list(
            self,
            &format!("top-{cat}-{start_rank}-{limit}"),
            async move {
                avdb.request_json(
                    "/api/v1/javdb/movies/top",
                    Some(&json!({
                        "type": c, "start_rank": start_rank, "page": 1, "limit": limit,
                    })),
                )
                .await
                .map(|d| json!(movie_rows(&d)))
            },
        )
        .await?;
        let len = items.as_array().map(Vec::len).unwrap_or(0) as i64;
        Ok(json!({
            "category": cat, "categoryLabel": category_label(&cat), "page": page, "year": "",
            "startRank": start_rank, "supported": true, "items": items, "hasMore": start_rank + len <= 250,
        }))
    }

    pub async fn fetch_years(&self) -> rexhub_core::ApiResult<Value> {
        let avdb = self.avdb.clone();
        let data = cached_list(self, "years", async move {
            avdb.request_json(
                "/api/v1/javdb/tags",
                Some(&json!({"type": "0", "include_main": "true"})),
            )
            .await
        })
        .await?;
        let mut years = BTreeMap::new();
        for c in first_arr_str(data.get("categories")) {
            if s_field(c, &["id"]) != "year" {
                continue;
            }
            for t in first_arr_str(c.get("tags")) {
                let val = {
                    let n = s_field(t, &["name"]);
                    if n.is_empty() { s_field(t, &["id"]) } else { n }
                };
                if val.chars().all(|ch| ch.is_ascii_digit())
                    && let Ok(n) = val.parse::<i64>()
                    && n >= 2008
                {
                    years.insert(n, ());
                }
            }
        }
        let mut list: Vec<String> = years.keys().rev().map(|n| n.to_string()).collect();
        list.shrink_to_fit();
        Ok(json!({"years": list}))
    }

    pub async fn fetch_recommend(&self) -> rexhub_core::ApiResult<Value> {
        let avdb = self.avdb.clone();
        let items = cached_list(self, "recommend", async move {
            avdb.request_json("/api/v1/javdb/movies/recommend", None)
                .await
                .map(|d| json!(movie_rows(&d)))
        })
        .await?;
        Ok(json!({"items": items}))
    }

    pub async fn fetch_hot_reviews(&self, period: &str) -> rexhub_core::ApiResult<Value> {
        let per = if PERIODS.iter().any(|(k, _)| *k == period) {
            period
        } else {
            "weekly"
        };
        let avdb = self.avdb.clone();
        let p = per.to_string();
        let data = cached_list(self, &format!("hot-reviews-{per}"), async move {
            avdb.request_json("/api/v1/javdb/reviews/hotly", Some(&json!({"period": p})))
                .await
        })
        .await?;
        let items: Vec<Value> = first_arr_str(data.get("reviews")).iter().filter_map(|r| {
            let movie = r.get("movie").filter(|m| m.is_object())?;
            if s_field(movie, &["id"]).is_empty() { return None; }
            Some(json!({
                "id": ({ let s = s_field(r, &["id"]); if s.is_empty() { py_str(r.get("id")) } else { s } }),
                "username": s_field(r, &["username"]),
                "content": s_field(r, &["content"]),
                "score": f_field(r.get("score")).unwrap_or(0.0),
                "likesCount": i_field(r.get("likes_count"), 0),
                "createdAt": s_null(r, &["created_at"]),
                "movie": {
                    "id": s_field(movie, &["id"]), "number": s_field(movie, &["number"]),
                    "title": s_field(movie, &["title"]), "score": movie.get("score").cloned().unwrap_or(Value::Null),
                    "thumbUrl": s_null(movie, &["thumb_url", "thumbUrl"]), "releaseDate": s_null(movie, &["release_date"]),
                }
            }))
        }).collect();
        Ok(json!({"period": per, "periodLabel": period_label(per), "items": items}))
    }

    pub async fn fetch_reviews(
        &self,
        movie_id: &str,
        page: i64,
        limit: i64,
    ) -> rexhub_core::ApiResult<Value> {
        let mid = movie_id.trim().to_string();
        let avdb = self.avdb.clone();
        let key = format!("reviews-{mid}-{page}-{limit}");
        cached_list(self, &key, async move {
            let data = avdb
                .request_json(
                    &format!("/api/v1/javdb/movies/{mid}/reviews"),
                    Some(&json!({"page": page, "limit": limit})),
                )
                .await
                .map_err(avdb_err)?;
            let items: Vec<Value> = first_arr_str(data.get("reviews")).iter().filter(|r| r.is_object()).map(|r| {
                json!({
                    "id": ({ let s = s_field(r, &["id"]); if s.is_empty() { py_str(r.get("id")) } else { s } }),
                    "username": s_field(r, &["username"]), "content": s_field(r, &["content"]),
                    "score": f_field(r.get("score")).unwrap_or(0.0), "likesCount": i_field(r.get("likes_count"), 0),
                    "createdAt": s_null(r, &["created_at"]), "statusTitle": s_null(r, &["status_title"]),
                })
            }).collect();
            let len = items.len() as i64;
            Ok(json!({"movieId": mid, "page": page, "items": items, "hasMore": len >= limit}))
        })
        .await
    }

    pub async fn fetch_actors(
        &self,
        category: &str,
        page: i64,
        limit: i64,
    ) -> rexhub_core::ApiResult<Value> {
        let cat = valid_cat(category);
        let avdb = self.avdb.clone();
        let c = cat.clone();
        let data = cached_list(self, &format!("actors-{cat}-{page}-{limit}"), async move {
            avdb.request_json(
                "/api/v1/javdb/actors",
                Some(&json!({"type": c, "page": page, "limit": limit})),
            )
            .await
        })
        .await?;
        let items: Vec<Value> = first_arr_str(data.get("actors")).iter().filter(|a| !s_field(a, &["id"]).is_empty() && !s_field(a, &["name"]).is_empty()).map(|a| json!({
            "id": s_field(a, &["id"]), "name": s_field(a, &["name"]),
            "avatarUrl": s_null(a, &["avatar_url", "avatarUrl"]), "videosCount": i_field(a.get("videos_count"), 0),
        })).collect();
        let len = items.len() as i64;
        Ok(json!({"category": cat, "page": page, "items": items, "hasMore": len >= limit}))
    }

    pub async fn fetch_tags(&self, category: &str) -> rexhub_core::ApiResult<Value> {
        let cat = valid_cat(category);
        let avdb = self.avdb.clone();
        let c = cat.clone();
        let data = cached_list(self, &format!("tags-{cat}"), async move {
            avdb.request_json(
                "/api/v1/javdb/tags",
                Some(&json!({"type": c, "include_main": "true"})),
            )
            .await
        })
        .await?;
        let mut categories = Vec::new();
        for c_row in first_arr_str(data.get("categories")) {
            if s_field(c_row, &["type"]) != cat
                || s_field(c_row, &["id"]).is_empty()
                || s_field(c_row, &["name"]).is_empty()
            {
                continue;
            }
            let tags: Vec<Value> = first_arr_str(c_row.get("tags"))
                .iter()
                .filter(|t| !s_field(t, &["id"]).is_empty() && !s_field(t, &["name"]).is_empty())
                .map(|t| json!({"id": s_field(t, &["id"]), "name": s_field(t, &["name"])}))
                .collect();
            categories.push(json!({"id": s_field(c_row, &["id"]), "name": s_field(c_row, &["name"]), "tags": tags}));
        }
        Ok(
            json!({"category": cat, "categoryLabel": category_label(&cat), "categories": categories}),
        )
    }

    pub async fn fetch_browse(&self, args: &Value) -> rexhub_core::ApiResult<Value> {
        let category = arg_str(args, "category", "0");
        let cat = valid_cat(&category);
        let page = arg_i64(args, "page", 1);
        let limit = arg_i64(args, "limit", 24);
        let group = arg_str(args, "group", "");
        let tag_id = arg_str(args, "tag_id", "");
        let tag_ids = arg_str(args, "tag_ids", "");
        let gid = group.trim();
        let param = match gid {
            "main" => "main_filter",
            "year" => "year",
            "month" => "month",
            "duration" => "duration",
            _ => "tag_id",
        };
        let mut params = Map::new();
        params.insert("type".into(), json!(cat));
        params.insert("page".into(), json!(page));
        params.insert("limit".into(), json!(limit));
        let multi: Vec<&str> = tag_ids
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !multi.is_empty() {
            if param == "tag_id" {
                params.insert("tag_ids".into(), json!(multi.join(",")));
            } else if param == "main_filter" {
                params.insert("main_filter".into(), json!(multi.join(",")));
            } else {
                params.insert(param.into(), json!(multi[0]));
            }
        } else if !tag_id.trim().is_empty() {
            params.insert(param.into(), json!(tag_id.trim()));
        }
        for key in [
            "year",
            "main_filter",
            "month",
            "duration",
            "actor_id",
            "maker_id",
            "director_id",
            "list_id",
            "publisher_id",
        ] {
            let val = arg_str(args, key, "");
            if !val.trim().is_empty() {
                params.insert(key.into(), json!(val.trim()));
            }
        }
        let series_id = arg_str(args, "series_id", "");
        if !series_id.trim().is_empty() {
            params.insert("series_id".into(), json!(series_id.trim()));
            let st = arg_str(args, "series_type", "");
            if !st.trim().is_empty() {
                params.insert("series_type".into(), json!(st.trim()));
            }
        }
        if arg_str(args, "sort_by", "").trim() == "release" {
            params.insert("sort_by".into(), json!("release"));
        }
        let order = arg_str(args, "order_by", "");
        if matches!(order.trim(), "asc" | "desc") {
            params.insert("order_by".into(), json!(order.trim()));
        }
        let cache_key = format!(
            "browse-{}",
            serde_json::to_string(&params).unwrap_or_default()
        );
        let avdb = self.avdb.clone();
        let p = Value::Object(params);
        let items = cached_list(self, &cache_key, async move {
            avdb.request_json("/api/v1/javdb/movies/tags", Some(&p))
                .await
                .map(|d| json!(movie_rows(&d)))
        })
        .await?;
        let len = items.as_array().map(Vec::len).unwrap_or(0) as i64;
        Ok(
            json!({"category": cat, "group": gid, "tagId": tag_id.trim(), "page": page, "items": items, "hasMore": len >= limit}),
        )
    }

    pub async fn fetch_image(
        &self,
        url: &str,
        w: i64,
    ) -> rexhub_core::ApiResult<(Vec<u8>, String)> {
        let target = url.trim();
        let Ok(parsed) = url::Url::parse(target) else {
            return Err(ApiError::bad_request("图片地址无效"));
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ApiError::bad_request("图片地址无效"));
        }
        // Python `params={"url": target, "w": w or None}`: httpx serializes None as empty `w=`.
        let params = if w != 0 {
            json!({"url": target, "w": w})
        } else {
            json!({"url": target, "w": ""})
        };
        // AVDB img-proxy 高并发拉图时偶发 502 / 超时，补一次重试再判定失败
        let mut last_err = ApiError::bad_gateway("图片拉取失败");
        for attempt in 0..2 {
            match self
                .avdb
                .request_bytes("/api/v1/img-proxy/", Some(&params))
                .await
            {
                Ok(raw) if !raw.is_empty() => {
                    let ct = sniff_image(&raw).to_string();
                    return Ok((raw, ct));
                }
                Ok(_) => last_err = ApiError::bad_gateway("图片拉取失败"),
                Err(e) => last_err = avdb_err(e),
            }
            if attempt == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
        Err(last_err)
    }

    pub async fn fetch_search(&self, q: &str, search_type: &str) -> rexhub_core::ApiResult<Value> {
        let mut kind = search_type.trim().to_ascii_lowercase();
        let field = match kind.as_str() {
            "maker" => "makers",
            "actor" => "actors",
            "list" => "lists",
            "series" => "series",
            "director" => "directors",
            "code" => "codes",
            _ => {
                kind = "maker".into();
                "makers"
            }
        };
        let query = q.trim().to_string();
        let avdb = self.avdb.clone();
        let key = format!("search-{kind}-{query}");
        cached_list(self, &key, async move {
            let data = avdb
                .request_json(
                    "/api/v1/javdb/search",
                    Some(&json!({"q": &query, "type": &kind})),
                )
                .await
                .map_err(avdb_err)?;
            let mut items = Vec::new();
            for r in first_arr_str(data.get(field)) {
                let id = s_field(r, &["id"]);
                let name = s_field(r, &["name"]);
                if id.is_empty() || name.is_empty() {
                    continue;
                }
                let mut count = i_field(r.get("videos_count"), 0);
                if count == 0 {
                    count = i_field(r.get("movies_count"), 0);
                }
                let mut item = json!({"id": id, "name": name, "kind": kind, "count": count});
                if kind == "actor" {
                    item["avatarUrl"] = json!(s_field(r, &["avatar_url"]));
                }
                items.push(item);
            }
            Ok(json!({"query": query, "type": kind, "items": items}))
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_movie_search(
        &self,
        q: &str,
        page: i64,
        limit: i64,
        cnsub: bool,
        filter_by: &str,
        movie_type: &str,
        sort_by: &str,
    ) -> rexhub_core::ApiResult<Value> {
        let query = q.trim().to_string();
        let mut params = json!({"q": &query, "type": "movie", "page": page, "limit": limit});
        let f = filter_by.trim();
        let flt = if matches!(f, "all" | "subtitle" | "magnets" | "playable") {
            f
        } else if cnsub {
            "subtitle"
        } else {
            "all"
        };
        if flt != "all" {
            params["movie_filter_by"] = json!(flt);
        }
        let mt = movie_type.trim();
        if CATEGORIES.iter().any(|(k, _)| *k == mt) {
            params["movie_type"] = json!(mt);
        }
        let sb = sort_by.trim();
        if matches!(sb, "release" | "update" | "relevance") {
            params["movie_sort_by"] = json!(sb);
        }
        let avdb = self.avdb.clone();
        let key = format!("movie-search-{query}-{page}-{limit}-{cnsub}-{flt}-{mt}-{sb}");
        cached_list(self, &key, async move {
            let data = avdb
                .request_json("/api/v1/javdb/search", Some(&params))
                .await
                .map_err(avdb_err)?;
            let raw: Vec<&Value> = first_arr_str(data.get("movies"))
                .iter()
                .filter(|r| r.is_object())
                .collect();
            let has_more = raw.len() as i64 >= limit;
            let items: Vec<Value> = raw.into_iter().map(norm_movie).collect();
            Ok(json!({"query": query, "page": page, "items": items, "hasMore": has_more}))
        })
        .await
    }

    async fn resolve_maker_id(&self, name: &str) -> String {
        let cache_key = name.trim().to_string();
        if let Some(hit) = self
            .maker_id_cache
            .get(&cache_key, 86400 * 365)
            .await
            .and_then(|v| v.as_str().map(str::to_string))
        {
            return hit;
        }
        let mut candidates = vec![name.trim().to_string()];
        for sep in ["/", "&", "（", "(", "·"] {
            if let Some(head) = name
                .split(sep)
                .next()
                .map(str::trim)
                .filter(|h| !h.is_empty() && !candidates.contains(&h.to_string()))
            {
                candidates.push(head.to_string());
            }
        }
        let mut best_id = String::new();
        let mut best_score: i64 = 0;
        for cand in candidates {
            if word_tokens(&cand).is_empty() {
                continue;
            }
            let Ok(data) = self
                .avdb
                .request_json(
                    "/api/v1/javdb/search",
                    Some(&json!({"q": cand, "type": "maker"})),
                )
                .await
            else {
                continue;
            };
            for row in first_arr_str(data.get("makers")) {
                let maker_name = s_field(row, &["name"]);
                let maker_id = s_field(row, &["id"]);
                if maker_id.is_empty() || maker_name.is_empty() {
                    continue;
                }
                let (base_score, _) = resolve_maker_words(&cand, &maker_name);
                if base_score == 0 {
                    continue;
                }
                let score =
                    base_score * 10_000_000 + i_field(row.get("videos_count"), 0).min(9_999_999);
                if score > best_score {
                    best_score = score;
                    best_id = maker_id;
                }
            }
        }
        if !best_id.is_empty() {
            self.maker_id_cache
                .put(cache_key, json!(best_id), 256)
                .await;
        }
        best_id
    }

    pub async fn fetch_maker_movies(
        &self,
        name: &str,
        page: i64,
        limit: i64,
    ) -> rexhub_core::ApiResult<Value> {
        let maker_id = self.resolve_maker_id(name).await;
        let maker_name = name.trim().to_string();
        let avdb = self.avdb.clone();
        let key = format!("maker-movies-{maker_name}-{page}-{limit}-{maker_id}");
        cached_list(self, &key, async move {
            let result = if !maker_id.is_empty() {
                avdb.request_json("/api/v1/javdb/movies/tags", Some(&json!({
                    "maker_id": &maker_id, "sort_by": "release", "order_by": "desc", "page": page, "limit": limit,
                }))).await
            } else {
                avdb.request_json("/api/v1/javdb/search", Some(&json!({
                    "q": &maker_name, "type": "movie", "page": page, "limit": limit,
                }))).await
            }.map_err(avdb_err)?;
            let rows = result
                .get("movies")
                .filter(|v| py_truthy(v))
                .or_else(|| result.get("items").filter(|v| py_truthy(v)))
                .unwrap_or(&result);
            let raw: Vec<&Value> = first_arr_str(Some(rows))
                .iter()
                .filter(|r| r.is_object())
                .collect();
            let has_more = raw.len() as i64 >= limit;
            let items: Vec<Value> = raw.into_iter().map(norm_movie).collect();
            Ok(json!({
                "maker": maker_name, "makerId": if maker_id.is_empty() { Value::Null } else { json!(maker_id) },
                "page": page, "items": items, "hasMore": has_more,
            }))
        })
        .await
    }

    pub async fn fetch_torrents(
        &self,
        keyword: &str,
        page: i64,
        limit: i64,
        exact: bool,
    ) -> rexhub_core::ApiResult<Value> {
        let kw = keyword.trim();
        if kw.is_empty() {
            return Err(ApiError::bad_request("缺少关键词"));
        }
        let mut items: Vec<Value> = if exact {
            let raw = cached_raw_torrents(self, kw).await?;
            exact_torrents_from_raw(&raw, kw)
        } else {
            let raw = cached_raw_torrents(self, kw).await?;
            avdb::dedupe_torrents(raw.iter().map(avdb::norm_torrent).collect())
        };
        items.sort_by_key(|t| std::cmp::Reverse(sort_key_torrent(t)));
        let total = items.len() as i64;
        let start = (page.max(1) - 1).saturating_mul(limit);
        let slice: Vec<Value> = if start >= total {
            Vec::new()
        } else {
            items
                .into_iter()
                .skip(start as usize)
                .take(limit.max(0) as usize)
                .collect()
        };
        Ok(
            json!({"keyword": kw, "exact": exact, "page": page, "total": total, "items": slice, "hasMore": start + limit < total}),
        )
    }

    pub async fn fetch_movie_detail(&self, movie_id: &str) -> rexhub_core::ApiResult<Value> {
        let mid = movie_id.trim();
        if mid.is_empty() {
            return Err(ApiError::bad_request("缺少影片 ID"));
        }
        let key = format!("movie-{mid}");
        cached_list(self, &key, self.fetch_movie_detail_uncached(mid)).await
    }

    async fn fetch_movie_detail_uncached(&self, movie_id: &str) -> rexhub_core::ApiResult<Value> {
        let mid = movie_id.trim();
        let avdb = self.avdb.clone();
        let (d_path, m_path, r_path) = (
            format!("/api/v1/javdb/movies/{mid}"),
            format!("/api/v1/javdb/movies/{mid}/magnets"),
            format!("/api/v1/javdb/movies/{mid}/comment-resources"),
        );
        // 详情返回后即可拿到番号，把较慢的种子列表与磁力/共享资源并行请求
        let avdb_torrents = avdb.clone();
        let detail_and_torrents = async move {
            let detail = avdb_torrents
                .request_json(&d_path, None)
                .await
                .map_err(avdb_err)?;
            let early_movie = detail
                .get("movie")
                .filter(|m| m.is_object())
                .unwrap_or(&detail);
            let early_number = s_field(early_movie, &["number"]);
            let torrents = if early_number.is_empty() {
                Vec::new()
            } else {
                avdb_torrents
                    .fetch_raw_torrents(&early_number)
                    .await
                    .map(|raw| exact_torrents_from_raw(&raw, &early_number))
                    .unwrap_or_default()
            };
            Ok::<_, ApiError>((detail, torrents))
        };
        let (mag_res, res_res, detail_bundle) = tokio::join!(
            avdb.request_json(&m_path, None),
            avdb.request_json(&r_path, None),
            detail_and_torrents,
        );
        let (detail, avdb_torrents) = detail_bundle?;
        let magnets_data = mag_res.map_err(avdb_err)?;
        let res_data = res_res.unwrap_or(Value::Null);
        let empty = Map::new();
        let data = detail.as_object().unwrap_or(&empty);
        let movie = data
            .get("movie")
            .filter(|m| m.is_object())
            .unwrap_or(&detail);
        let movie_obj = movie.as_object().unwrap_or(&empty);
        let movie_v = Value::Object(movie_obj.clone());
        let base = norm_movie(&movie_v);
        let mut makers_raw = truthy_or(data.get("makers"), data.get("maker"))
            .cloned()
            .unwrap_or(Value::Null);
        if makers_raw.is_object() {
            makers_raw = Value::Array(vec![makers_raw]);
        }
        let mut maker_list: Vec<Value> = first_arr_str(Some(&makers_raw))
            .iter()
            .filter(|m| !s_field(m, &["name"]).is_empty())
            .map(|m| json!({"id": s_field(m, &["id"]), "name": s_field(m, &["name"])}))
            .collect();
        let top_maker_name = s_field(&detail, &["maker_name", "makerName"]);
        let maker_name = if top_maker_name.is_empty() {
            s_field(&movie_v, &["maker_name"])
        } else {
            top_maker_name
        };
        if maker_list.is_empty() && !maker_name.is_empty() {
            maker_list.push(json!({"id": "", "name": maker_name}));
        }
        let actors_src = truthy_or(data.get("actors"), movie_v.get("actors"));
        let actors: Vec<Value> = first_arr_str(actors_src)
            .iter()
            .filter_map(norm_person)
            .collect();
        let tags: Vec<Value> = first_arr_str(truthy_or(data.get("tags"), movie_v.get("tags")))
            .iter()
            .map(norm_tag)
            .filter(|s| !s.is_empty())
            .map(Value::String)
            .collect();
        let magnets_raw = if magnets_data.is_object() {
            truthy_or(magnets_data.get("magnets"), magnets_data.get("items"))
                .unwrap_or(&magnets_data)
        } else {
            &magnets_data
        };
        let magnets: Vec<Value> = first_arr_str(Some(magnets_raw))
            .iter()
            .filter(|m| !s_field(m, &["magnet_url", "magnetUrl", "url", "link"]).is_empty())
            .map(norm_magnet)
            .collect();
        let resources_src = res_data.get("resources").unwrap_or(&res_data);
        let resources: Vec<Value> = first_arr_str(Some(resources_src)).iter().filter(|r| !s_field(r, &["resource_url", "url"]).is_empty()).map(|r| {
            let kind = { let s = s_field(r, &["resource_type", "type"]); if s.is_empty() { "ed2k".into() } else { s } };
            let hash = s_field(r, &["hash"]);
            json!({
                "id": py_str(r.get("id")), "type": kind, "url": s_field(r, &["resource_url", "url"]),
                "name": s_field(r, &["name"]), "sizeBytes": i_field(r.get("size_bytes"), 0),
                "hash": if hash.is_empty() { Value::Null } else { json!(hash) },
                "sourceLabel": s_null(r, &["source_label"]), "hd": b_field(r.get("hd")), "createdAt": s_null(r, &["comment_date"]),
            })
        }).collect();
        let previews_raw = truthy_or(movie_v.get("preview_images"), data.get("preview_images"));
        let previews: Vec<Value> = first_arr_str(previews_raw)
            .iter()
            .filter(|p| {
                !s_field(p, &["thumb_url", "thumbUrl"]).is_empty()
                    || !s_field(p, &["large_url", "largeUrl"]).is_empty()
            })
            .map(|p| {
                let thumb = s_field(p, &["thumb_url", "thumbUrl"]);
                let large = {
                    let s = s_field(p, &["large_url", "largeUrl"]);
                    if s.is_empty() { thumb.clone() } else { s }
                };
                json!({"thumb": thumb, "large": large})
            })
            .collect();
        let relative_raw = truthy_or(movie_v.get("relative_movies"), data.get("relative_movies"));
        let relative: Vec<Value> = first_arr_str(relative_raw)
            .iter()
            .filter(|r| !s_field(r, &["id"]).is_empty())
            .map(norm_movie)
            .collect();
        let actor_movies: Vec<Value> = first_arr_str(truthy_or(data.get("actor_movies"), movie_v.get("actor_movies"))).iter().filter(|a| !s_field(a, &["id"]).is_empty()).map(|a| json!({
            "id": s_field(a, &["id"]), "number": s_field(a, &["number"]), "title": s_field(a, &["title"]),
            "thumbUrl": s_null(a, &["thumb_url", "thumbUrl"]), "coverUrl": s_null(a, &["cover_url", "coverUrl"]),
        })).collect();
        let top_rankings: Vec<Value> = first_arr_str(truthy_or(data.get("top_rankings"), movie_v.get("top_rankings"))).iter().filter(|t| t.is_object()).map(|t| json!({
            "type": s_field(t, &["type"]), "period": s_field(t, &["period"]), "rank": i_field(t.get("rank"), 0), "category": s_null(t, &["category"]),
        })).collect();
        let share = share_url(&Value::Object(data.clone()));
        let maker_id = {
            let a = s_field(&detail, &["maker_id", "makerId"]);
            if a.is_empty() {
                s_field(&movie_v, &["maker_id"])
            } else {
                a
            }
        };
        let publisher_id = {
            let a = s_field(&detail, &["publisher_id", "publisherId"]);
            if a.is_empty() {
                s_field(&movie_v, &["publisher_id"])
            } else {
                a
            }
        };
        let director_id = {
            let a = s_field(&detail, &["director_id", "directorId"]);
            if a.is_empty() {
                s_field(&movie_v, &["director_id"])
            } else {
                a
            }
        };
        let series_id = {
            let a = s_field(&detail, &["series_id", "seriesId"]);
            if a.is_empty() {
                s_field(&movie_v, &["series_id"])
            } else {
                a
            }
        };
        let series_type = {
            let a = s_field(&detail, &["series_type", "seriesType"]);
            if a.is_empty() {
                s_field(&movie_v, &["series_type"])
            } else {
                a
            }
        };

        let has_preview =
            b_field(data.get("has_preview_video")) || b_field(movie_v.get("has_preview_video"));
        let preview_video_url = {
            let a = s_field(&detail, &["preview_video_url", "previewVideoUrl"]);
            if a.is_empty() {
                s_field(&movie_v, &["preview_video_url"])
            } else {
                a
            }
        };
        let can_play = b_field(data.get("can_play")) || b_field(movie_v.get("can_play"));
        let has_local_sub =
            b_field(data.get("has_local_subtitle")) || b_field(movie_v.get("has_local_subtitle"));
        let play_sources = truthy_or(data.get("play_sources"), movie_v.get("play_sources"))
            .filter(|v| v.is_array())
            .cloned()
            .unwrap_or(json!([]));
        let magnets_count = base
            .get("magnetsCount")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        Ok(json!({
            "id": ({ let s = base.get("id").and_then(Value::as_str).unwrap_or(""); if s.is_empty() { mid } else { s } }),
            "number": base.get("number").cloned().unwrap_or(json!("")),
            "title": base.get("title").cloned().unwrap_or(json!("")),
            "summary": s_null(&movie_v, &["summary", "description", "plot"]),
            "coverUrl": base.get("coverUrl").cloned().unwrap_or(Value::Null), "thumbUrl": base.get("thumbUrl").cloned().unwrap_or(Value::Null),
            "previewUrl": base.get("previewUrl").cloned().unwrap_or(Value::Null), "releaseDate": base.get("releaseDate").cloned().unwrap_or(Value::Null),
            "duration": base.get("duration").cloned().unwrap_or(json!(0)),
            "score": movie_v.get("score").cloned().unwrap_or(Value::Null),
            "reviewsCount": i_field(movie_v.get("reviews_count"), 0), "commentsCount": i_field(movie_v.get("comments_count"), 0),
            "wantWatchCount": i_field(movie_v.get("want_watch_count"), 0), "watchedCount": i_field(movie_v.get("watched_count"), 0),
            "magnetsCount": if magnets_count != 0 { magnets_count } else { magnets.len() as i64 },
            "hasCnsub": base.get("hasCnsub").cloned().unwrap_or(json!(false)),
            "makers": maker_list, "makerId": if maker_id.is_empty() { Value::Null } else { json!(maker_id) },
            "publisher": s_null(&movie_v, &["publisher_name", "publisher"]),
            "publisherId": if publisher_id.is_empty() { Value::Null } else { json!(publisher_id) },
            "director": s_null(&movie_v, &["director_name", "director"]),
            "directorId": if director_id.is_empty() { Value::Null } else { json!(director_id) },
            "series": s_null(&movie_v, &["series_name", "series"]),
            "seriesId": if series_id.is_empty() { Value::Null } else { json!(series_id) },
            "seriesType": if series_type.is_empty() { Value::Null } else { json!(series_type) },
            "actors": actors, "tags": tags, "shareUrl": if share.is_empty() { Value::Null } else { json!(share) },
            "magnets": magnets, "resources": resources, "previews": previews, "relativeMovies": relative,
            "actorMovies": actor_movies, "topRankings": top_rankings, "hasPreviewVideo": has_preview,
            "previewVideoUrl": if preview_video_url.is_empty() { Value::Null } else { json!(preview_video_url) },
            "canPlay": can_play, "playSources": play_sources, "hasLocalSubtitle": has_local_sub, "avdbTorrents": avdb_torrents,
        }))
    }

    pub async fn fetch_entity(&self, kind: &str, id: &str) -> rexhub_core::ApiResult<Value> {
        let k = kind.trim();
        let seg = match k {
            "maker" => "makers",
            "director" => "directors",
            "series" => "series",
            _ => return Err(ApiError::bad_request("不支持的实体类型")),
        };
        let eid = id.trim().to_string();
        let kind_s = k.to_string();
        let avdb = self.avdb.clone();
        cached_list(self, &format!("entity-{kind_s}-{eid}"), async move {
            let data = avdb
                .request_json(&format!("/api/v1/javdb/{seg}/{eid}"), None)
                .await
                .map_err(avdb_err)?;
            if !data.is_object() {
                return Err(ApiError::not_found("实体不存在"));
            }
            let Some(entity) = norm_entity(data.get(&kind_s)) else {
                return Err(ApiError::not_found("实体不存在"));
            };
            let eid_out = entity
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&eid);
            let share = share_url(&data);
            Ok(json!({
                "kind": kind_s, "id": eid_out, "type": entity.get("type").cloned().unwrap_or(json!(-1)),
                "name": entity.get("name").cloned().unwrap_or(json!("")), "videosCount": entity.get("videosCount").cloned().unwrap_or(json!(0)),
                "shareUrl": if share.is_empty() { Value::Null } else { json!(share) }, "hasCollected": b_field(data.get("has_collected")),
            }))
        })
        .await
    }

    pub async fn fetch_actor_detail(&self, id: &str) -> rexhub_core::ApiResult<Value> {
        let aid = id.trim().to_string();
        let avdb = self.avdb.clone();
        cached_list(self, &format!("actor-{aid}"), async move {
            let data = avdb
                .request_json(&format!("/api/v1/javdb/actors/{aid}"), None)
                .await
                .map_err(avdb_err)?;
            let actor = data
                .get("actor")
                .filter(|a| a.is_object())
                .ok_or_else(|| ApiError::not_found("演员不存在"))?;
            let id_out = {
                let s = s_field(actor, &["id"]);
                if s.is_empty() { aid } else { s }
            };
            let share = share_url(&data);
            let tags: Vec<Value> = first_arr_str(data.get("tags")).iter().filter(|t| !s_field(t, &["id"]).is_empty() && !s_field(t, &["name"]).is_empty()).map(|t| json!({"id": s_field(t, &["id"]), "name": s_field(t, &["name"]), "videosCount": i_field(t.get("videos_count"), 0)})).collect();
            let filter_tags: Vec<Value> = first_arr_str(data.get("filter_tags"))
                .iter()
                .filter(|t| !s_field(t, &["id"]).is_empty() && !s_field(t, &["name"]).is_empty())
                .map(|t| json!({"id": s_field(t, &["id"]), "name": s_field(t, &["name"])}))
                .collect();
            Ok(json!({
                "id": id_out, "type": i_field(actor.get("type"), -1), "name": s_field(actor, &["name"]),
                "nameZht": s_null(actor, &["name_zht"]), "otherName": s_null(actor, &["other_name"]),
                "avatarUrl": s_null(actor, &["avatar_url"]), "birthday": s_null(actor, &["birthday"]),
                "age": i_field(actor.get("age"), 0), "constellation": s_null(actor, &["cons"]),
                "bloodType": s_null(actor, &["blood_type"]), "height": i_field(actor.get("height"), 0),
                "bust": i_field(actor.get("bust"), 0), "cup": s_null(actor, &["cup"]), "waist": i_field(actor.get("waist"), 0),
                "hips": i_field(actor.get("hips"), 0), "birthplace": s_null(actor, &["birthplace"]),
                "twitterId": s_null(actor, &["twitter_id"]), "instagramId": s_null(actor, &["instagram_id"]),
                "videosCount": i_field(actor.get("videos_count"), 0), "shareUrl": if share.is_empty() { Value::Null } else { json!(share) },
                "tags": tags, "filterTags": filter_tags,
            }))
        })
        .await
    }

    pub async fn fetch_actor_recommend(&self) -> rexhub_core::ApiResult<Value> {
        let avdb = self.avdb.clone();
        cached_list(self, "actor-recommend", async move {
            let data = avdb
                .request_json("/api/v1/javdb/actors/recommend", None)
                .await
                .map_err(avdb_err)?;
            let norm = |key: &str| -> Vec<Value> {
                first_arr_str(data.get(key)).iter().filter(|a| !s_field(a, &["id"]).is_empty() && !s_field(a, &["name"]).is_empty()).map(|a| json!({"id": s_field(a, &["id"]), "name": s_field(a, &["name"]), "otherName": s_null(a, &["other_name"]), "avatarUrl": s_null(a, &["avatar_url"]), "videosCount": i_field(a.get("videos_count"), 0)})).collect()
            };
            Ok(json!({"newActors": norm("new_actors"), "monthlyActors": norm("monthly_actors"), "recommendActors": norm("recommend_actors")}))
        })
        .await
    }

    pub async fn fetch_related_lists(
        &self,
        movie_id: &str,
        page: i64,
        limit: i64,
    ) -> rexhub_core::ApiResult<Value> {
        let mid = movie_id.trim().to_string();
        let avdb = self.avdb.clone();
        cached_list(
            self,
            &format!("related-lists-{mid}-{page}-{limit}"),
            async move {
                let data = avdb
                    .request_json(
                        "/api/v1/javdb/lists/related",
                        Some(&json!({"movie_id": mid, "page": page, "limit": limit})),
                    )
                    .await
                    .map_err(avdb_err)?;
                let items: Vec<Value> = first_arr_str(data.get("lists"))
                    .iter()
                    .filter_map(|r| norm_list(Some(r)))
                    .collect();
                let len = items.len() as i64;
                Ok(json!({"movieId": mid, "page": page, "items": items, "hasMore": len >= limit}))
            },
        )
        .await
    }

    pub async fn fetch_list_detail(&self, id: &str) -> rexhub_core::ApiResult<Value> {
        let lid = id.trim().to_string();
        let avdb = self.avdb.clone();
        cached_list(self, &format!("list-{lid}"), async move {
            let data = avdb
                .request_json(&format!("/api/v1/javdb/lists/{lid}"), None)
                .await
                .map_err(avdb_err)?;
            if !data.is_object() {
                return Err(ApiError::not_found("片单不存在"));
            }
            let Some(mut detail) = norm_list(data.get("list")) else {
                return Err(ApiError::not_found("片单不存在"));
            };
            detail["isCreator"] = json!(b_field(data.get("is_creator")));
            detail["hasCollected"] = json!(b_field(data.get("has_collected")));
            Ok(detail)
        })
        .await
    }

    pub async fn fetch_recent_viewed(&self) -> rexhub_core::ApiResult<Value> {
        let data = self
            .avdb
            .request_json("/api/v1/javdb/users/recent_viewed", None)
            .await
            .map_err(avdb_err)?;
        let items: Vec<Value> = first_arr_str(data.get("movies"))
            .iter()
            .filter(|r| !s_field(r, &["id"]).is_empty())
            .map(norm_movie)
            .collect();
        Ok(json!({"items": items}))
    }

    pub async fn fetch_account(&self) -> rexhub_core::ApiResult<Value> {
        let data = self
            .avdb
            .request_json("/api/v1/javdb/account", None)
            .await
            .map_err(avdb_err)?;
        if !data.is_object() {
            return Ok(json!({"loggedIn": false, "username": null, "isVip": false}));
        }
        Ok(
            json!({"loggedIn": b_field(data.get("logged_in")), "username": s_null(&data, &["username"]), "isVip": b_field(data.get("is_vip"))}),
        )
    }

    pub async fn fetch_play_sources(
        &self,
        movie_id: &str,
        _number: &str,
        _title: &str,
    ) -> rexhub_core::ApiResult<Value> {
        let mid = movie_id.trim().to_string();
        if mid.is_empty() {
            return Ok(json!({
                "streams": [],
                "total": 0,
                "reason": "缺少影片 ID，无法匹配片源",
            }));
        }
        let avdb = self.avdb.clone();
        cached_list(self, &format!("play-sources-{mid}"), async move {
            let mut streams = Vec::new();
            let mut seen = HashSet::new();
            let mut reasons = Vec::new();
            match avdb
                .request_json(&format!("/api/v1/javdb/movies/{mid}"), None)
                .await
            {
                Ok(detail) => {
                    let movie = detail
                        .get("movie")
                        .filter(|m| m.is_object())
                        .unwrap_or(&detail);
                    let sources: Vec<(String, Value)> = first_arr_str(
                        detail
                            .get("play_sources")
                            .filter(|v| py_truthy(v))
                            .or_else(|| movie.get("play_sources")),
                    )
                    .iter()
                    .filter(|source| source.is_object())
                    .map(|source| {
                        let mut name = s_field(source, &["name", "title"]);
                        if name.is_empty() {
                            name = "AVDB 播放源".into();
                        }
                        (name, source.get("id").cloned().unwrap_or(Value::Null))
                    })
                    .collect();
                    // 各播放源互不依赖，并行请求，避免多个源串行累加等待
                    let results =
                        futures::future::join_all(sources.into_iter().map(|(name, source_id)| {
                            let avdb = avdb.clone();
                            let path = format!("/api/v1/javdb/movies/{mid}/play");
                            async move {
                                let res = avdb
                                    .request_json(&path, Some(&json!({"source_id": source_id})))
                                    .await;
                                (name, res)
                            }
                        }))
                        .await;
                    for (name, res) in results {
                        match res {
                            Ok(played) => {
                                let url = find_play_url(&played);
                                if url.is_empty() {
                                    reasons.push(format!("AVDB {name}: 未获取到播放地址"));
                                } else if seen.insert(url.clone()) {
                                    streams.push(stream_item(&url, &name));
                                }
                            }
                            Err(e) => reasons.push(format!(
                                "AVDB {name}: {}",
                                e.detail_str().unwrap_or("AVDB 查询失败")
                            )),
                        }
                    }
                }
                Err(e) => reasons.push(format!(
                    "AVDB: {}",
                    e.detail_str().unwrap_or("AVDB 查询失败")
                )),
            }
            let total = streams.len();
            Ok(json!({"streams": streams, "total": total, "reason": reasons.join("；")}))
        })
        .await
    }
}

async fn cached_raw_torrents(
    inner: &crate::MediaInner,
    kw: &str,
) -> rexhub_core::ApiResult<Vec<Value>> {
    inner.avdb.fetch_raw_torrents(kw).await.map_err(avdb_err)
}

pub fn router() -> Router<MediaService> {
    Router::new()
        .route("/api/makers/rank", get(rank_handler))
        .route("/api/makers/playback", get(playback_h))
        .route("/api/makers/latest", get(latest_h))
        .route("/api/makers/top", get(top_h))
        .route("/api/makers/years", get(years_h))
        .route("/api/makers/recommend", get(recommend_h))
        .route("/api/makers/hot-reviews", get(hot_reviews_h))
        .route("/api/makers/reviews", get(reviews_h))
        .route("/api/makers/actors", get(actors_h))
        .route("/api/makers/tags", get(tags_h))
        .route("/api/makers/browse", get(browse_h))
        .route("/api/makers/image", get(image_h))
        .route("/api/makers/search", get(search_h))
        .route("/api/makers/movie-search", get(movie_search_h))
        .route("/api/makers/movies", get(movies_h))
        .route("/api/makers/torrents", get(torrents_h))
        .route("/api/makers/movie/{movie_id}", get(movie_h))
        .route(
            "/api/makers/movie/{movie_id}/play-sources",
            get(play_sources_h),
        )
        .route("/api/makers/entity", get(entity_h))
        .route("/api/makers/actor-detail", get(actor_detail_h))
        .route("/api/makers/actor-recommend", get(actor_recommend_h))
        .route("/api/makers/lists/related", get(related_lists_h))
        .route("/api/makers/list-detail", get(list_detail_h))
        .route("/api/makers/recent-viewed", get(recent_viewed_h))
        .route("/api/makers/account", get(account_h))
}

async fn auth_q(
    svc: &MediaService,
    headers: &axum::http::HeaderMap,
    raw: &RawQuery,
) -> Result<QueryMap, Response> {
    makers_user(&svc.inner.state, headers)
        .await
        .map_err(|e| e.into_response())?;
    Ok(QueryMap::from_raw_query(raw))
}

async fn rank_handler(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let category = crate::resp_try!(q_str(&q, "category", "0", false, None, None));
    let period = crate::resp_try!(q_str(&q, "period", "daily", false, None, None));
    api_resp(svc.inner.fetch_rank(&category, &period).await)
}

fn api_resp(r: rexhub_core::ApiResult<Value>) -> Response {
    match r {
        Ok(v) => raw_json(v),
        Err(e) => e.into_response(),
    }
}

async fn playback_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let period = crate::resp_try!(q_str(&q, "period", "daily", false, None, None));
    let filter = crate::resp_try!(q_str(&q, "filter_by", "all", false, None, None));
    api_resp(svc.inner.fetch_playback(&period, &filter).await)
}

async fn latest_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let category = crate::resp_try!(q_str(&q, "category", "0", false, None, None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 24, Some(1), Some(48)));
    let sort_by = crate::resp_try!(q_str(&q, "sort_by", "update", false, None, None));
    let filter_by = crate::resp_try!(q_str(&q, "filter_by", "all", false, None, None));
    api_resp(
        svc.inner
            .fetch_latest(&category, page, limit, &sort_by, &filter_by)
            .await,
    )
}

async fn top_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let category = crate::resp_try!(q_str(&q, "category", "0", false, None, None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(10)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 50, Some(1), Some(50)));
    let year = crate::resp_try!(q_str(&q, "year", "", false, None, Some(4)));
    api_resp(svc.inner.fetch_top(&category, page, limit, &year).await)
}

async fn years_h(State(svc): State<MediaService>, headers: axum::http::HeaderMap) -> Response {
    if let Err(e) = makers_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    api_resp(svc.inner.fetch_years().await)
}
async fn recommend_h(State(svc): State<MediaService>, headers: axum::http::HeaderMap) -> Response {
    if let Err(e) = makers_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    api_resp(svc.inner.fetch_recommend().await)
}
async fn hot_reviews_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let period = crate::resp_try!(q_str(&q, "period", "weekly", false, None, None));
    api_resp(svc.inner.fetch_hot_reviews(&period).await)
}
async fn reviews_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let id = crate::resp_try!(q_str(&q, "movie_id", "", true, Some(1), None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 20, Some(1), Some(100)));
    api_resp(svc.inner.fetch_reviews(&id, page, limit).await)
}
async fn actors_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let category = crate::resp_try!(q_str(&q, "category", "0", false, None, None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 24, Some(1), Some(100)));
    api_resp(svc.inner.fetch_actors(&category, page, limit).await)
}
async fn tags_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let category = crate::resp_try!(q_str(&q, "category", "0", false, None, None));
    api_resp(svc.inner.fetch_tags(&category).await)
}
async fn browse_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let mut args = Map::new();
    for (key, def, max) in [
        ("category", "0", None),
        ("group", "", Some(40)),
        ("tag_id", "", Some(120)),
        ("tag_ids", "", Some(400)),
        ("actor_id", "", Some(64)),
        ("year", "", Some(4)),
        ("main_filter", "", Some(120)),
        ("month", "", Some(32)),
        ("duration", "", Some(64)),
        ("maker_id", "", Some(64)),
        ("director_id", "", Some(64)),
        ("list_id", "", Some(64)),
        ("publisher_id", "", Some(64)),
        ("series_id", "", Some(64)),
        ("series_type", "", Some(8)),
        ("sort_by", "", Some(16)),
        ("order_by", "", Some(8)),
    ] {
        args.insert(
            key.into(),
            json!(crate::resp_try!(q_str(&q, key, def, false, None, max))),
        );
    }
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 24, Some(1), Some(48)));
    args.insert("page".into(), json!(page));
    args.insert("limit".into(), json!(limit));
    api_resp(svc.inner.fetch_browse(&Value::Object(args)).await)
}
async fn image_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let url = crate::resp_try!(q_str(&q, "url", "", true, Some(8), Some(1600)));
    let w = crate::resp_try!(q_i64(&q, "w", 0, Some(0), Some(2000)));
    match svc.inner.fetch_image(&url, w).await {
        Ok((raw, ct)) => crate::util::bytes_response(
            axum::http::StatusCode::OK,
            &ct,
            raw,
            "public, max-age=86400",
        ),
        Err(e) => e.into_response(),
    }
}
async fn search_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let text = crate::resp_try!(q_str(&q, "q", "", true, Some(1), None));
    let kind = crate::resp_try!(q_str(&q, "type", "maker", false, None, None));
    api_resp(svc.inner.fetch_search(&text, &kind).await)
}
async fn movie_search_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let text = crate::resp_try!(q_str(&q, "q", "", true, Some(1), None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 24, Some(1), Some(48)));
    let cnsub = crate::resp_try!(q_bool(&q, "cnsub", false));
    let filter = crate::resp_try!(q_str(&q, "filter_by", "all", false, None, Some(16)));
    let mt = crate::resp_try!(q_str(&q, "movie_type", "", false, None, Some(8)));
    let sort = crate::resp_try!(q_str(&q, "sort_by", "", false, None, Some(16)));
    api_resp(
        svc.inner
            .fetch_movie_search(&text, page, limit, cnsub, &filter, &mt, &sort)
            .await,
    )
}
async fn movies_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let name = crate::resp_try!(q_str(&q, "name", "", true, Some(1), None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(500)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 24, Some(1), Some(48)));
    api_resp(svc.inner.fetch_maker_movies(&name, page, limit).await)
}
async fn torrents_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let keyword = crate::resp_try!(q_str(&q, "keyword", "", true, Some(1), Some(120)));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 24, Some(1), Some(48)));
    let exact = crate::resp_try!(q_bool(&q, "exact", false));
    api_resp(svc.inner.fetch_torrents(&keyword, page, limit, exact).await)
}
async fn movie_h(
    State(svc): State<MediaService>,
    Path(movie_id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = makers_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    api_resp(svc.inner.fetch_movie_detail(&movie_id).await)
}
async fn play_sources_h(
    State(svc): State<MediaService>,
    Path(movie_id): Path<String>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let number = crate::resp_try!(q_str(&q, "number", "", false, None, Some(40)));
    let title = crate::resp_try!(q_str(&q, "title", "", false, None, Some(200)));
    api_resp(
        svc.inner
            .fetch_play_sources(&movie_id, &number, &title)
            .await,
    )
}
async fn entity_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let kind = crate::resp_try!(q_str(&q, "kind", "maker", false, None, None));
    let id = crate::resp_try!(q_str(&q, "id", "", true, Some(1), Some(64)));
    api_resp(svc.inner.fetch_entity(&kind, &id).await)
}
async fn actor_detail_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let id = crate::resp_try!(q_str(&q, "id", "", true, Some(1), Some(64)));
    api_resp(svc.inner.fetch_actor_detail(&id).await)
}
async fn actor_recommend_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = makers_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    api_resp(svc.inner.fetch_actor_recommend().await)
}
async fn related_lists_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let movie_id = crate::resp_try!(q_str(&q, "movie_id", "", true, Some(1), None));
    let page = crate::resp_try!(q_i64(&q, "page", 1, Some(1), Some(9999)));
    let limit = crate::resp_try!(q_i64(&q, "limit", 10, Some(1), Some(50)));
    api_resp(svc.inner.fetch_related_lists(&movie_id, page, limit).await)
}
async fn list_detail_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
    raw: RawQuery,
) -> Response {
    let q = crate::resp_try!(auth_q(&svc, &headers, &raw).await);
    let id = crate::resp_try!(q_str(&q, "id", "", true, Some(1), Some(64)));
    api_resp(svc.inner.fetch_list_detail(&id).await)
}
async fn recent_viewed_h(
    State(svc): State<MediaService>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(e) = makers_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    api_resp(svc.inner.fetch_recent_viewed().await)
}
async fn account_h(State(svc): State<MediaService>, headers: axum::http::HeaderMap) -> Response {
    if let Err(e) = makers_user(&svc.inner.state, &headers).await {
        return e.into_response();
    }
    api_resp(svc.inner.fetch_account().await)
}
