//! Parameter validation, clamping and output shaping for the 23 read-only MCP tools.
//!
//! Business data access is injected through `McpServiceBackend` so this crate stays
//! independent from search/media/pan compile graphs.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::transport::{BoxFuture, McpToolHandler};

pub trait McpServiceBackend: Send + Sync {
    /// Invoke a named read-only backend operation with named JSON parameters.
    fn invoke<'a>(&'a self, op: &'a str, args: Value) -> BoxFuture<'a, Result<Value, String>>;
}

pub struct McpToolService {
    backend: Arc<dyn McpServiceBackend>,
}

impl McpToolService {
    pub fn new(backend: Arc<dyn McpServiceBackend>) -> Self {
        Self { backend }
    }

    async fn invoke(&self, op: &str, args: Value) -> Result<Value, String> {
        self.backend.invoke(op, args).await
    }

    async fn dispatch(&self, name: &str, args: &Value) -> Result<Value, String> {
        match name {
            "search_scope" => {
                let kw = arg_str(args, "keyword", "").trim().to_string();
                if kw.is_empty() {
                    return Err("keyword 不能为空".into());
                }
                let page = clamp_val(args.get("page"), 1, 1, 100);
                let ps = clamp_val(args.get("page_size"), 10, 1, 20);
                let source = {
                    let s = arg_str(args, "source", "all").trim().to_string();
                    if s.is_empty() { "all".into() } else { s }
                };
                self.invoke(
                    "run_scope_search",
                    json!({
                        "scope": arg_str(args, "scope", "movie"),
                        "keyword": kw,
                        "page": page,
                        "page_size": ps,
                        "sort_type": arg_str(args, "sort_type", "relevance"),
                        "filter_time": arg_str(args, "filter_time", "all"),
                        "filter_size": arg_str(args, "filter_size", "all"),
                        "source": source,
                    }),
                )
                .await
            }
            "sehuatang_search" => {
                let kw = arg_str(args, "keyword", "").trim().to_string();
                if kw.chars().count() < 2 {
                    return Err("关键词至少 2 个字符".into());
                }
                let page = clamp_val(args.get("page"), 1, 1, 500);
                let ps = clamp_val(args.get("page_size"), 10, 1, 20);
                let region_s = arg_str(args, "region", "").trim().to_string();
                self.invoke(
                    "search_resources",
                    json!({
                        "keyword": kw,
                        "p": page,
                        "ps": ps,
                        "sort_type": arg_str(args, "sort_type", "relevance"),
                        "filter_time": arg_str(args, "filter_time", "all"),
                        "filter_size": arg_str(args, "filter_size", "all"),
                        "match_mode": "exact",
                        "with_total_count": true,
                        "region": opt_nonempty_str(&region_s),
                    }),
                )
                .await
            }
            "sehuatang_detail" => {
                let h = arg_str(args, "hash", "").trim().to_string();
                if h.is_empty() {
                    return Err("hash 不能为空".into());
                }
                let item = self.invoke("resource_by_hash", json!({"hash": h})).await?;
                if py_falsy(&item) {
                    return Err(format!("色花堂资源不存在: {h}"));
                }
                Ok(item)
            }
            "bitmagnet_search" => {
                let kw = arg_str(args, "keyword", "").trim().to_string();
                if kw.is_empty() {
                    return Err("keyword 不能为空".into());
                }
                let page = clamp_val(args.get("page"), 1, 1, 500);
                self.invoke(
                    "bitmagnet_search",
                    json!({
                        "keyword": kw,
                        "page": page,
                        "sort_type": arg_str(args, "sort_type", "default"),
                        "filter_time": arg_str(args, "filter_time", "all"),
                        "filter_size": arg_str(args, "filter_size", "all"),
                    }),
                )
                .await
            }
            "bitmagnet_detail" => {
                let h = arg_str(args, "hash", "").trim().to_string();
                if h.is_empty() {
                    return Err("hash 不能为空".into());
                }
                self.invoke("bitmagnet_get", json!({"hash": h})).await
            }
            "cloudsaver_search" => {
                let kw = arg_str(args, "keyword", "").trim().to_string();
                if kw.is_empty() {
                    return Err("keyword 不能为空".into());
                }
                self.invoke("cloudsaver_search", json!({"keyword": kw}))
                    .await
            }
            "sehuatang_browse" => {
                let page = clamp_val(args.get("page"), 1, 1, 500);
                let ps = clamp_val(args.get("page_size"), 10, 1, 20);
                self.invoke(
                    "browse_resources",
                    json!({
                        "p": page,
                        "ps": ps,
                        "keyword": opt_trimmed(args, "keyword"),
                        "link_kind": opt_trimmed(args, "link_kind"),
                        "board": opt_trimmed(args, "board"),
                        "board_fid": opt_trimmed(args, "board_fid"),
                        "board_parent": opt_trimmed(args, "board_parent"),
                        "with_total_count": false,
                    }),
                )
                .await
            }
            "media_search" => {
                let limit = clamp_val(args.get("limit"), 6, 1, 12);
                self.invoke(
                    "run_media_search",
                    json!({
                        "query": arg_str(args, "query", "").trim(),
                        "source": arg_str(args, "source", "tmdb"),
                        "limit": limit,
                    }),
                )
                .await
            }
            "media_detail" => {
                self.invoke(
                    "run_media_detail",
                    json!({"media_id": arg_str(args, "media_id", "").trim()}),
                )
                .await
            }
            "media_person_works" => {
                let limit = clamp_val(args.get("limit"), 8, 1, 12);
                self.invoke(
                    "run_media_person_works",
                    json!({
                        "person_id": arg_str(args, "person_id", "").trim(),
                        "name": arg_str(args, "name", "").trim(),
                        "limit": limit,
                    }),
                )
                .await
            }
            "av_search" => {
                let limit = clamp_val(args.get("limit"), 8, 1, 12);
                self.invoke(
                    "run_av_search",
                    json!({
                        "query": arg_str(args, "query", "").trim(),
                        "type": arg_str(args, "type", "code"),
                        "limit": limit,
                    }),
                )
                .await
            }
            "av_movie" => {
                let limit = clamp_val(args.get("limit"), 8, 1, 12);
                self.invoke(
                    "run_av_movie",
                    json!({
                        "movie_id": arg_str(args, "movie_id", "").trim(),
                        "limit": limit,
                    }),
                )
                .await
            }
            "av_actor_works" => {
                let limit = clamp_val(args.get("limit"), 10, 1, 12);
                let page = clamp_val(args.get("page"), 1, 1, 500);
                self.invoke(
                    "run_av_actor_works",
                    json!({
                        "actor_id": arg_str(args, "actor_id", "").trim(),
                        "name": arg_str(args, "name", "").trim(),
                        "limit": limit,
                        "page": page,
                    }),
                )
                .await
            }
            "av_browse" => {
                let page = clamp_val(args.get("page"), 1, 1, 500);
                let ps = clamp_val(args.get("limit"), 10, 1, 20);
                let data = self
                    .invoke(
                        "fetch_browse",
                        json!({
                            "category": arg_str(args, "category", "0"),
                            "group": arg_str(args, "group", ""),
                            "tag_id": arg_str(args, "tag_id", ""),
                            "tag_ids": arg_str(args, "tag_ids", ""),
                            "actor_id": arg_str(args, "actor_id", ""),
                            "year": arg_str(args, "year", ""),
                            "main_filter": arg_str(args, "main_filter", ""),
                            "month": arg_str(args, "month", ""),
                            "duration": arg_str(args, "duration", ""),
                            "maker_id": arg_str(args, "maker_id", ""),
                            "director_id": arg_str(args, "director_id", ""),
                            "list_id": arg_str(args, "list_id", ""),
                            "publisher_id": arg_str(args, "publisher_id", ""),
                            "series_id": arg_str(args, "series_id", ""),
                            "series_type": arg_str(args, "series_type", ""),
                            "sort_by": arg_str(args, "sort_by", ""),
                            "order_by": arg_str(args, "order_by", ""),
                            "page": page,
                            "limit": ps,
                        }),
                    )
                    .await?;
                let rows = av_rows(data.get("items"));
                let has_more = data.get("hasMore").map(py_bool).unwrap_or(false);
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": "browse",
                    "page": page,
                    "hasMore": has_more,
                    "total": rows.len(),
                    "facts": [{"page": page, "hasMore": has_more, "results": rows}],
                    "summary": format!("AV 浏览第 {} 页 {} 部", page, rows.len()),
                }))
            }
            "av_tags" => {
                let category = arg_str(args, "category", "0");
                let data = self
                    .invoke("fetch_tags", json!({"category": category}))
                    .await?;
                let categories = data
                    .get("categories")
                    .cloned()
                    .filter(|v| !py_falsy(v))
                    .unwrap_or_else(|| json!([]));
                let empty_cats = vec![];
                let cats_arr = categories.as_array().unwrap_or(&empty_cats);
                let total: usize = cats_arr
                    .iter()
                    .filter(|c| c.is_object())
                    .map(|c| {
                        c.get("tags")
                            .and_then(|t| t.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0)
                    })
                    .sum();
                let label = data.get("categoryLabel").cloned().unwrap_or(Value::Null);
                let label_or = if py_falsy(&label) {
                    json!(category)
                } else {
                    label
                };
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": "tags",
                    "category": data.get("category").cloned().unwrap_or(Value::Null),
                    "categoryLabel": data.get("categoryLabel").cloned().unwrap_or(Value::Null),
                    "categories": categories,
                    "facts": [{"categories": data.get("categories").cloned().unwrap_or_else(|| json!([]))}],
                    "summary": format!("{} 标签 {} 个", py_str(&label_or), total),
                }))
            }
            "av_maker_works" => {
                let maker = arg_str(args, "name", "").trim().to_string();
                if maker.is_empty() {
                    return Err("name 不能为空".into());
                }
                let page = clamp_val(args.get("page"), 1, 1, 500);
                let ps = clamp_val(args.get("limit"), 10, 1, 20);
                let data = self
                    .invoke(
                        "fetch_maker_movies",
                        json!({"name": maker, "page": page, "limit": ps}),
                    )
                    .await?;
                let rows = av_rows(data.get("items"));
                let has_more = data.get("hasMore").map(py_bool).unwrap_or(false);
                let maker_id = data.get("makerId").cloned().unwrap_or(Value::Null);
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": "maker",
                    "query": maker,
                    "makerId": maker_id,
                    "page": page,
                    "hasMore": has_more,
                    "total": rows.len(),
                    "facts": [{"maker": maker, "makerId": maker_id, "page": page, "hasMore": has_more, "results": rows}],
                    "summary": format!("片商「{}」第 {} 页 {} 部", maker, page, rows.len()),
                }))
            }
            "av_rank" => {
                let category = arg_str(args, "category", "0");
                let period = arg_str(args, "period", "daily");
                let data = self
                    .invoke(
                        "fetch_rank",
                        json!({"category": category, "period": period}),
                    )
                    .await?;
                let rows = av_rows(data.get("items"));
                let cl = or_fallback(data.get("categoryLabel"), &category);
                let pl = or_fallback(data.get("periodLabel"), &period);
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": "rank",
                    "category": data.get("category").cloned().unwrap_or(Value::Null),
                    "categoryLabel": data.get("categoryLabel").cloned().unwrap_or(Value::Null),
                    "period": data.get("period").cloned().unwrap_or(Value::Null),
                    "periodLabel": data.get("periodLabel").cloned().unwrap_or(Value::Null),
                    "supported": data.get("supported").map(py_bool).unwrap_or(false),
                    "total": rows.len(),
                    "facts": [{"results": rows}],
                    "summary": format!("{} {} {} 部", py_str(&cl), py_str(&pl), rows.len()),
                }))
            }
            "av_latest" => {
                let category = arg_str(args, "category", "0");
                let page = clamp_val(args.get("page"), 1, 1, 500);
                let ps = clamp_val(args.get("limit"), 10, 1, 20);
                let data = self
                    .invoke(
                        "fetch_latest",
                        json!({
                            "category": category,
                            "page": page,
                            "limit": ps,
                            "sort_by": arg_str(args, "sort_by", "update"),
                            "filter_by": arg_str(args, "filter_by", "all"),
                        }),
                    )
                    .await?;
                let rows = av_rows(data.get("items"));
                let has_more = data.get("hasMore").map(py_bool).unwrap_or(false);
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": "latest",
                    "category": data.get("category").cloned().unwrap_or(Value::Null),
                    "categoryLabel": data.get("categoryLabel").cloned().unwrap_or(Value::Null),
                    "page": page,
                    "hasMore": has_more,
                    "total": rows.len(),
                    "facts": [{"page": page, "hasMore": has_more, "results": rows}],
                    "summary": format!("{}最新第 {} 页 {} 部", py_str(&or_fallback(data.get("categoryLabel"), &category)), page, rows.len()),
                }))
            }
            "av_entity" => {
                let kind = arg_str(args, "kind", "");
                let eid = arg_str(args, "id", "").trim().to_string();
                if eid.is_empty() {
                    return Err("id 不能为空".into());
                }
                let data = self
                    .invoke("fetch_entity", json!({"kind": kind, "id": eid}))
                    .await?;
                let name_v = data.get("name").cloned().unwrap_or(Value::Null);
                let title = if py_falsy(&name_v) {
                    json!(eid)
                } else {
                    name_v
                };
                let videos = data
                    .get("videosCount")
                    .cloned()
                    .filter(|v| !py_falsy(v))
                    .unwrap_or_else(|| json!(0));
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": kind,
                    "entity": data,
                    "facts": [{"entity": data}],
                    "summary": format!("{}（{}）作品 {} 部", py_str(&title), kind, py_str(&videos)),
                }))
            }
            "av_list_detail" => {
                let lid = arg_str(args, "id", "").trim().to_string();
                if lid.is_empty() {
                    return Err("id 不能为空".into());
                }
                let data = self.invoke("fetch_list_detail", json!({"id": lid})).await?;
                let name_v = data.get("name").cloned().unwrap_or(Value::Null);
                let title = if py_falsy(&name_v) {
                    json!(lid)
                } else {
                    name_v
                };
                Ok(json!({
                    "ok": true,
                    "source": "av",
                    "mode": "list",
                    "list": data,
                    "facts": [{"list": data}],
                    "summary": format!("片单「{}」", py_str(&title)),
                }))
            }
            "media_discover" => {
                let source = arg_str(args, "source", "tmdb");
                let media_type = arg_str(args, "media_type", "movie");
                let page = clamp_val(args.get("page"), 1, 1, 100);
                let g = arg_str(args, "genre", "").trim().to_string();
                let y = arg_str(args, "year", "").trim().to_string();
                let s = arg_str(args, "sort", "").trim().to_string();
                let vote = arg_f64(args.get("vote_average"), 0.0);
                let mut params: Map<String, Value> = Map::new();
                params.insert("page".into(), json!(page.to_string()));
                let path = if source == "tmdb" {
                    let kind = if media_type == "movie" {
                        "movies"
                    } else {
                        "tvs"
                    };
                    params.insert(
                        "sort_by".into(),
                        json!(if s.is_empty() {
                            "popularity.desc".to_string()
                        } else {
                            s.clone()
                        }),
                    );
                    if !g.is_empty() {
                        params.insert("with_genres".into(), json!(g));
                    }
                    if vote > 0.0 {
                        params.insert("vote_average".into(), json!(py_float_str(vote)));
                    }
                    format!("discover/tmdb_{kind}")
                } else if source == "douban" {
                    let kind = if media_type == "movie" {
                        "movies"
                    } else {
                        "tvs"
                    };
                    params.insert("count".into(), json!("30"));
                    params.insert(
                        "sort".into(),
                        json!(if s.is_empty() {
                            "U".to_string()
                        } else {
                            s.clone()
                        }),
                    );
                    let mut tg = arg_str(args, "tags", "").trim().to_string();
                    if tg.is_empty() && (!g.is_empty() || !y.is_empty()) {
                        tg = if !g.is_empty() && !y.is_empty() {
                            format!("{g},,{y}")
                        } else if !g.is_empty() {
                            g.clone()
                        } else {
                            y.clone()
                        };
                    }
                    if !tg.is_empty() {
                        params.insert("tags".into(), json!(tg));
                    }
                    format!("discover/douban_{kind}")
                } else if source == "bangumi" {
                    params.insert("count".into(), json!("30"));
                    params.insert("type".into(), json!("2"));
                    params.insert(
                        "sort".into(),
                        json!(if s.is_empty() {
                            "rank".to_string()
                        } else {
                            s.clone()
                        }),
                    );
                    if !y.is_empty() {
                        params.insert("year".into(), json!(y));
                    }
                    if !g.is_empty() && g.chars().all(|c| c.is_ascii_digit()) {
                        params.insert("cat".into(), json!(g));
                    }
                    "discover/bangumi".to_string()
                } else {
                    params.insert(
                        "sort".into(),
                        json!(if s.is_empty() {
                            "POPULARITY_DESC".to_string()
                        } else {
                            s.clone()
                        }),
                    );
                    if !g.is_empty() {
                        params.insert("genre".into(), json!(g));
                    }
                    if !y.is_empty() {
                        params.insert("season_year".into(), json!(y));
                    }
                    "anilist/discover".to_string()
                };

                let items_val = self
                    .invoke(
                        "fetch_media_list",
                        json!({
                            "path": path,
                            "params": Value::Object(params),
                        }),
                    )
                    .await?;
                let mut rows = Vec::new();
                if let Some(items) = items_val.as_array() {
                    for it in items {
                        if !it.is_object() {
                            continue;
                        }
                        let mid = py_str(it.get("id").unwrap_or(&Value::Null))
                            .trim()
                            .to_string();
                        if mid.is_empty() {
                            continue;
                        }
                        let kind_raw = it.get("mediaType").cloned().unwrap_or(Value::Null);
                        let kind = if py_falsy(&kind_raw) {
                            media_type.to_string()
                        } else {
                            py_str(&kind_raw)
                        };
                        let media_id = if mid.contains(':') {
                            mid
                        } else {
                            format!("{source}:{kind}/{mid}")
                        };
                        let year_v = it.get("year").cloned().unwrap_or(Value::Null);
                        rows.push(json!({
                            "mediaId": media_id,
                            "title": py_str(it.get("title").unwrap_or(&Value::Null)),
                            "year": if py_falsy(&year_v) { "".to_string() } else { py_str(&year_v) },
                            "rating": it.get("rating").cloned().unwrap_or(Value::Null),
                            "mediaType": kind,
                        }));
                    }
                }
                Ok(json!({
                    "ok": true,
                    "source": "media",
                    "mode": format!("discover:{source}"),
                    "page": page,
                    "total": rows.len(),
                    "cards": [],
                    "facts": [{"results": rows}],
                    "summary": format!("影视发现({source}) 第 {page} 页 {} 条", rows.len()),
                }))
            }
            "sehuatang_boards" => Ok(boards_local()),
            "web_search" => {
                let limit = clamp_val(args.get("limit"), 5, 1, 8);
                self.invoke(
                    "run_web_search",
                    json!({
                        "query": arg_str(args, "query", "").trim(),
                        "limit": limit,
                    }),
                )
                .await
            }
            other => Err(format!("Unknown tool: {other}")),
        }
    }
}

impl McpToolHandler for McpToolService {
    fn call<'a>(&'a self, name: &'a str, arguments: Value) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.dispatch(name, &arguments).await })
    }
}

pub fn default_tool_definitions() -> Vec<Value> {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract/mcp_tools.json"
    )))
    .expect("embedded mcp_tools.json is valid")
}

fn boards_local() -> Value {
    let raw: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../maps/sites/sehuatang-forum.json"
    )))
    .unwrap_or_else(|_| json!([]));
    let mut categories = Vec::new();
    let mut board_total = 0usize;
    if let Some(arr) = raw.as_array() {
        for cat in arr {
            if !cat.is_object() {
                continue;
            }
            let mut boards = Vec::new();
            if let Some(bs) = cat.get("boards").and_then(|v| v.as_array()) {
                for b in bs {
                    if !b.is_object() {
                        continue;
                    }
                    let types: Vec<Value> =
                        b.get("types")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter().filter(|t| t.is_object()).map(|t| json!({
                            "key": py_str(t.get("key").unwrap_or(&Value::Null)),
                            "name": py_str(t.get("name").unwrap_or(&Value::Null)),
                            "fid": py_str(t.get("fid").unwrap_or(&Value::Null)),
                            "typeid": py_str(t.get("typeid").unwrap_or(&Value::Null)),
                        })).collect()
                            })
                            .unwrap_or_default();
                    boards.push(json!({
                        "name": py_str(b.get("name").unwrap_or(&Value::Null)),
                        "fid": py_str(b.get("fid").unwrap_or(&Value::Null)),
                        "types": types,
                    }));
                }
            }
            board_total += boards.len();
            categories.push(json!({
                "category": py_str(cat.get("category").unwrap_or(&Value::Null)),
                "boards": boards,
            }));
        }
    }
    json!({
        "ok": true,
        "source": "sehuatang",
        "mode": "boards",
        "categories": categories,
        "facts": [{"categories": categories}],
        "summary": format!("色花堂板块 {board_total} 个"),
    })
}

fn av_rows(items: Option<&Value>) -> Vec<Value> {
    items
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|it| it.is_object())
                .map(|it| {
                    let magnets = it.get("magnetsCount").map(py_int).unwrap_or(0);
                    json!({
                        "movieId": py_str_or_empty(it.get("id")),
                        "code": py_str_or_empty(it.get("number")),
                        "title": py_str_or_empty(it.get("title")),
                        "releaseDate": py_str_or_empty(it.get("releaseDate")),
                        "magnets": magnets,
                        "cnsub": it.get("hasCnsub").map(py_bool).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn py_str_or_empty(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(v) if py_falsy(v) => String::new(),
        Some(v) => py_str(v),
    }
}

fn py_int(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

fn py_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().map(|f| f == 0.0 || f.is_nan()).unwrap_or(true),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

fn py_bool(v: &Value) -> bool {
    !py_falsy(v)
}

fn py_float_str(f: f64) -> String {
    if f.fract() == 0.0 {
        format!("{:.1}", f)
    } else {
        format!("{}", f)
    }
}

fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}

fn arg_str(args: &Value, key: &str, default: &str) -> String {
    match args.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => default.to_string(),
        Some(v) => py_str(v),
    }
}

fn opt_trimmed(args: &Value, key: &str) -> Value {
    opt_nonempty_str(arg_str(args, key, "").trim())
}

fn opt_nonempty_str(s: &str) -> Value {
    if s.is_empty() { Value::Null } else { json!(s) }
}

fn clamp_val(v: Option<&Value>, default: i64, lo: i64, hi: i64) -> i64 {
    let n = match v {
        Some(Value::Number(num)) => num
            .as_i64()
            .or_else(|| num.as_f64().map(|f| f.trunc() as i64)),
        Some(Value::Bool(b)) => Some(if *b { 1 } else { 0 }),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.contains('.') || t.is_empty() {
                None
            } else {
                t.parse::<i64>().ok()
            }
        }
        _ => None,
    };
    n.unwrap_or(default).clamp(lo, hi)
}

fn arg_f64(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(default),
        _ => default,
    }
}

fn or_fallback(v: Option<&Value>, fallback: &str) -> Value {
    match v {
        Some(val) if !py_falsy(val) => val.clone(),
        _ => json!(fallback),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;

    struct ReplayBackend {
        // op -> queue of (expected_args, retval)
        expected: Mutex<HashMap<String, VecDeque<(Value, Value)>>>,
        observed_errors: Mutex<Vec<String>>,
    }

    impl ReplayBackend {
        fn from_vector(calls: &Value) -> Self {
            let mut map = HashMap::new();
            if let Some(obj) = calls.as_object() {
                for (op, list) in obj {
                    let mut q = VecDeque::new();
                    if let Some(arr) = list.as_array() {
                        for entry in arr {
                            q.push_back((combine_call_args(op, entry), entry["retval"].clone()));
                        }
                    }
                    map.insert(op.clone(), q);
                }
            }
            Self {
                expected: Mutex::new(map),
                observed_errors: Mutex::new(Vec::new()),
            }
        }
    }

    fn combine_call_args(op: &str, entry: &Value) -> Value {
        let args = entry["args"].as_array().cloned().unwrap_or_default();
        let mut map: Map<String, Value> = entry["kwargs"].as_object().cloned().unwrap_or_default();
        if op.starts_with("run_") && args.len() == 1 && args[0].is_object() {
            return args[0].clone();
        }
        let pos_names: &[&str] = match op {
            "bitmagnet_search" => &["keyword"],
            "bitmagnet_get" => &["hash"],
            "cloudsaver_search" => &["keyword"],
            "resource_by_hash" => &["hash"],
            "fetch_tags" => &["category"],
            "fetch_maker_movies" => &["name", "page", "limit"],
            "fetch_rank" => &["category", "period"],
            "fetch_latest" => &["category", "page", "limit", "sort_by", "filter_by"],
            "fetch_entity" => &["kind", "id"],
            "fetch_list_detail" => &["id"],
            "fetch_media_list" => &["path", "params"],
            _ => &[],
        };
        for (i, v) in args.into_iter().enumerate() {
            if let Some(k) = pos_names.get(i) {
                map.insert((*k).to_string(), v);
            }
        }
        Value::Object(map)
    }

    impl McpServiceBackend for ReplayBackend {
        fn invoke<'a>(&'a self, op: &'a str, args: Value) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(async move {
                let mut guard = self.expected.lock().unwrap();
                if let Some(q) = guard.get_mut(op)
                    && let Some((exp_args, ret)) = q.pop_front()
                {
                    if exp_args != args {
                        self.observed_errors.lock().unwrap().push(format!(
                            "{op} args mismatch: expected {exp_args}, got {args}"
                        ));
                    }
                    return Ok(ret);
                }
                Err(format!("unexpected backend call {op} with {args}"))
            })
        }
    }

    #[tokio::test]
    async fn all_32_golden_vectors_match() {
        let vectors: Vec<Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contract/mcp_tool_output_vectors.json"
        )))
        .unwrap();
        assert_eq!(vectors.len(), 32);

        for vec in &vectors {
            let tool = vec["tool"].as_str().unwrap().to_string();
            let backend = Arc::new(ReplayBackend::from_vector(&vec["calls"]));
            let service = McpToolService::new(backend.clone());
            let out = service.call(&tool, vec["input"].clone()).await;

            if vec["ok"].as_bool().unwrap() {
                let got = out.unwrap_or_else(|e| panic!("{tool} expected ok, got Err({e})"));
                assert_eq!(
                    got, vec["expected"],
                    "output mismatch for {tool} input {}",
                    vec["input"]
                );
            } else {
                let expected_err = vec["expected_error"].as_str().unwrap();
                assert_eq!(
                    out,
                    Err(expected_err.to_string()),
                    "error mismatch for {tool} input {}",
                    vec["input"]
                );
            }
            assert!(
                backend.observed_errors.lock().unwrap().is_empty(),
                "{:?}",
                backend.observed_errors.lock().unwrap()
            );
            let left_calls: usize = backend
                .expected
                .lock()
                .unwrap()
                .values()
                .map(|q| q.len())
                .sum();
            assert_eq!(
                left_calls, 0,
                "some expected backend calls were not made for {tool}"
            );
        }
    }

    #[test]
    fn clamp_matches_python_semantics() {
        assert_eq!(clamp_val(Some(&json!("3")), 1, 1, 20), 3);
        assert_eq!(clamp_val(Some(&json!(" 3 ")), 1, 1, 20), 3);
        assert_eq!(clamp_val(Some(&json!("3.5")), 7, 1, 20), 7);
        assert_eq!(clamp_val(Some(&json!(3.9)), 1, 1, 20), 3);
        assert_eq!(clamp_val(Some(&json!(true)), 1, 0, 20), 1);
        assert_eq!(clamp_val(Some(&json!(-5)), 1, 1, 20), 1);
    }
}
