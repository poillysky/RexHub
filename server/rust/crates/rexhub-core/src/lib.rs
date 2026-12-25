//! rexhub-core — RexHub Rust 后端共享基础设施层。
//!
//! 提供路径解析、SQLite 元库、配置播种、SettingsStore、PG 动态连接池、HTTP 客户端管理、
//! SSRF 校验、JSON flock 原子存储、滑动窗口限流、会话/API Key 鉴权、宽松参数解析、
//! 统一响应外壳、SSE 辅助与 AVDB 客户端。

pub mod auth;
pub mod avdb;
pub mod config;
pub mod db;
pub mod error;
pub mod http;
pub mod json_store;
pub mod paths;
pub mod pg;
pub mod rate_limit;
pub mod response;
pub mod serde_util;
pub mod settings;
pub mod sse;
pub mod ssrf;
pub mod state;

pub use error::{ApiError, ApiResult};
pub use paths::AppPaths;
pub use settings::SettingsStore;
pub use state::CoreState;
