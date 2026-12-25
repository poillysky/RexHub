use std::sync::{Arc, Mutex};

use axum::Router;
use serde_json::{Value, json};

use rexhub_core::avdb::AvdbClient;
use rexhub_core::serde_util::parse_python_bool;
use rexhub_core::{ApiResult, CoreState};

mod makers;
pub mod mcp_tools;
mod moreplay;
mod moviepilot;
mod proxy;
mod shortdrama;
mod util;

#[cfg(test)]
mod tests;

use util::Cache;

pub(crate) struct MediaInner {
    pub(crate) state: CoreState,
    pub(crate) avdb: AvdbClient,
    pub(crate) makers_cache: Cache,
    pub(crate) maker_id_cache: Cache,
    pub(crate) mp_list_cache: Cache,
    pub(crate) mp_detail_cache: Cache,
    pub(crate) mp_person_cache: Cache,
    pub(crate) mp_search_cache: Cache,
    pub(crate) mp_download_cache: Cache,
    pub(crate) tmdb_person_cache: Cache,
    pub(crate) douban_person_cache: Cache,
    pub(crate) moreplay_sites_cache: Cache,
    pub(crate) moreplay_play_cache: Cache,
    pub(crate) sd_cache: Cache,
    pub(crate) hub_cache: Cache,
    pub(crate) stream_key_cache: Mutex<Option<Vec<u8>>>,
}

#[derive(Clone)]
pub struct MediaService {
    pub(crate) inner: Arc<MediaInner>,
}

impl MediaService {
    pub fn new(state: CoreState) -> Self {
        let avdb = AvdbClient::new(&state);
        Self {
            inner: Arc::new(MediaInner {
                state,
                avdb,
                makers_cache: Cache::default(),
                maker_id_cache: Cache::default(),
                mp_list_cache: Cache::default(),
                mp_detail_cache: Cache::default(),
                mp_person_cache: Cache::default(),
                mp_search_cache: Cache::default(),
                mp_download_cache: Cache::default(),
                tmdb_person_cache: Cache::default(),
                douban_person_cache: Cache::default(),
                moreplay_sites_cache: Cache::default(),
                moreplay_play_cache: Cache::default(),
                sd_cache: Cache::default(),
                hub_cache: Cache::default(),
                stream_key_cache: Mutex::new(None),
            }),
        }
    }

    pub fn router(state: CoreState) -> Router {
        router(state)
    }

    pub async fn fetch_browse(&self, args: &Value) -> ApiResult<Value> {
        self.inner.fetch_browse(args).await
    }

    pub async fn fetch_tags(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_tags(&util::arg_str(args, "category", "0"))
            .await
    }

    pub async fn fetch_maker_movies(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_maker_movies(
                &util::arg_str(args, "name", ""),
                util::arg_i64(args, "page", 1),
                util::arg_i64(args, "limit", 24),
            )
            .await
    }

    pub async fn fetch_rank(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_rank(
                &util::arg_str(args, "category", "0"),
                &util::arg_str(args, "period", "daily"),
            )
            .await
    }

    pub async fn fetch_latest(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_latest(
                &util::arg_str(args, "category", "0"),
                util::arg_i64(args, "page", 1),
                util::arg_i64(args, "limit", 24),
                &util::arg_str(args, "sort_by", "update"),
                &util::arg_str(args, "filter_by", "all"),
            )
            .await
    }

    pub async fn fetch_entity(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_entity(
                &util::arg_str(args, "kind", "maker"),
                &util::arg_str(args, "id", ""),
            )
            .await
    }

    pub async fn fetch_list_detail(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_list_detail(&util::arg_str(args, "id", ""))
            .await
    }

    pub async fn fetch_media_list(&self, args: &Value) -> ApiResult<Value> {
        let params = args
            .get("params")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        self.inner
            .fetch_media_list(&util::arg_str(args, "path", ""), &params)
            .await
    }

    pub async fn mp_media_search(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .mp_media_search_data(
                &util::arg_str(args, "source", ""),
                &util::arg_str(args, "query", ""),
                util::arg_i64(args, "page", 1),
            )
            .await
    }

    pub async fn mp_detail(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .mp_detail_data(
                &util::arg_str(args, "source", ""),
                &util::arg_str(args, "ident", ""),
                &util::arg_str(args, "media_type", "movie"),
            )
            .await
    }

    pub async fn mp_person_credits(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .mp_person_credits_data(
                &util::arg_str(args, "source", ""),
                &util::arg_str(args, "ident", ""),
                util::arg_i64(args, "page", 1),
            )
            .await
    }

    pub async fn fetch_movie_search(&self, args: &Value) -> ApiResult<Value> {
        let cnsub = args.get("cnsub").map(parse_python_bool).unwrap_or(false);
        self.inner
            .fetch_movie_search(
                &util::arg_str(args, "q", ""),
                util::arg_i64(args, "page", 1),
                util::arg_i64(args, "limit", 24),
                cnsub,
                &util::arg_str(args, "filter_by", "all"),
                &util::arg_str(args, "movie_type", ""),
                &util::arg_str(args, "sort_by", ""),
            )
            .await
    }

    pub async fn fetch_search(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_search(
                &util::arg_str(args, "q", ""),
                &util::arg_str(args, "search_type", "maker"),
            )
            .await
    }

    pub async fn fetch_movie_detail(&self, args: &Value) -> ApiResult<Value> {
        self.inner
            .fetch_movie_detail(&util::arg_str(args, "movie_id", ""))
            .await
    }
}

pub fn router(state: CoreState) -> Router {
    let service = MediaService::new(state);
    Router::new()
        .merge(makers::router())
        .merge(moviepilot::router())
        .merge(moreplay::router())
        .merge(shortdrama::router())
        .merge(proxy::services_router())
        .merge(mcp_tools::settings_router())
        .with_state(service)
}
