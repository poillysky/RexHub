//! 将 `rexhub-mcp` 的 22 个只读后端 op 直通映射到真实业务 Service。

use rexhub_core::ApiError;
use rexhub_mcp::tools::McpServiceBackend;
use rexhub_mcp::transport::BoxFuture;
use rexhub_media::MediaService;
use rexhub_media::mcp_tools;
use rexhub_search::SearchService;
use serde_json::Value;

pub struct RexhubMcpBackend {
    pub search: SearchService,
    pub media: MediaService,
}

fn err_text(e: ApiError) -> String {
    e.detail_str().map(str::to_string).unwrap_or_else(|| {
        serde_json::to_string(&e.detail).unwrap_or_else(|_| "internal error".into())
    })
}

impl McpServiceBackend for RexhubMcpBackend {
    fn invoke<'a>(&'a self, op: &'a str, args: Value) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let r = match op {
                "run_scope_search" => self.search.run_scope_search(&args).await,
                "search_resources" => self.search.search_resources(&args).await,
                "resource_by_hash" => self.search.resource_by_hash(&args).await,
                "browse_resources" => self.search.browse_resources(&args).await,
                "bitmagnet_search" => self.search.bitmagnet_search(&args).await,
                "bitmagnet_get" => self.search.bitmagnet_get(&args).await,
                "cloudsaver_search" => self.search.cloudsaver_search(&args).await,
                "fetch_browse" => self.media.fetch_browse(&args).await,
                "fetch_tags" => self.media.fetch_tags(&args).await,
                "fetch_maker_movies" => self.media.fetch_maker_movies(&args).await,
                "fetch_rank" => self.media.fetch_rank(&args).await,
                "fetch_latest" => self.media.fetch_latest(&args).await,
                "fetch_entity" => self.media.fetch_entity(&args).await,
                "fetch_list_detail" => self.media.fetch_list_detail(&args).await,
                "fetch_media_list" => self.media.fetch_media_list(&args).await,
                "run_media_search" => mcp_tools::run_media_search(&self.media, &args).await,
                "run_media_detail" => mcp_tools::run_media_detail(&self.media, &args).await,
                "run_media_person_works" => {
                    mcp_tools::run_media_person_works(&self.media, &args).await
                }
                "run_av_search" => mcp_tools::run_av_search(&self.media, &args).await,
                "run_av_movie" => mcp_tools::run_av_movie(&self.media, &args).await,
                "run_av_actor_works" => mcp_tools::run_av_actor_works(&self.media, &args).await,
                "run_web_search" => mcp_tools::run_web_search(&self.media, &args).await,
                other => return Err(format!("unknown backend op: {other}")),
            };
            r.map_err(err_text)
        })
    }
}
