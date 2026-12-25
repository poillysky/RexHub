//! rexhub_mcp — MCP Streamable HTTP transport, guide and read-only tools.

pub mod guide;
pub mod tools;
pub mod transport;

pub use tools::{McpServiceBackend, McpToolService, default_tool_definitions};
pub use transport::{
    AuthVerifier, McpToolHandler, McpTransportConfig, McpTransportState, transport_router,
};
