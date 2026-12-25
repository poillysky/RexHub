//! Search domain services and HTTP routes for RexHub (`rexhub-search`).

mod bm_client;
mod cloudsaver_client;
mod common;
mod keyword_sql;
mod native_search;
mod p2p_client;
mod pack;
mod pgutil;
mod prefix_ranges;
mod prefix_service;
mod region;
mod resource_service;
mod resource_sql;
mod row_format;
mod scope;
mod service;
mod validate;

pub mod routes;

pub use service::SearchService;

use rexhub_core::CoreState;

pub fn router(state: CoreState) -> axum::Router {
    routes::build_router(SearchService::new(state))
}

#[cfg(test)]
mod tests;
