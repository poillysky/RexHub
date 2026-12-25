//! `rexhub-system` — TMDB/网络设置、图标库设置与资源代理、外部 PG 连接设置与备份、
//! NAS 服务卡片管理/探活（共 35 个 `/api` 端点）。

mod backup;
mod conn_settings;
mod db_settings;
mod icons;
mod network_store;
mod services;
mod state;
mod util;

use axum::Router;

use rexhub_core::CoreState;

use state::SystemState;

pub fn router(state: CoreState) -> Router {
    let shared = SystemState::new(state);
    Router::new()
        .merge(conn_settings::router())
        .merge(icons::router())
        .merge(db_settings::router())
        .merge(services::router())
        .with_state(shared)
}
