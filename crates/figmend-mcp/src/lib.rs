#![deny(clippy::print_stdout)]

//! `figmend-mcp`: MCP `stdio` JSON-RPC 2.0 server, `figmend://profiles` Resources,
//! full 29-tool [`FigmendService`](figmend_core::FigmendService) adapter, supersampled
//! preview downscaler, and `tiny-skia` diagnostic callout overlay engine.
//!
//! ## Phase A `rmcp` & Windows GNU Toolchain Spike Findings (`spike_report`)
//! - On `x86_64-pc-windows-gnu` (`rustc 1.99.1`) in sandboxed offline builds without external
//!   MinGW `dlltool.exe`, `tokio >= 1.44` / `mio >= 1.1` / `windows-sys >= 0.60` emit `raw-dylib`
//!   import directives requiring `dlltool.exe`, whereas pinning `tokio = "=1.42.0"`, `mio = "=1.0.3"`,
//!   `tempfile = "=3.14.0"`, and `blake3` (`pure`) links cleanly against prebuilt
//!   `windows_x86_64_gnu 0.52.6` `.a` archives.
//! - `rmcp` is not present in the offline Cargo cache and pulls newer `tokio` / macro transitive
//!   versions incompatible with the `windows-targets 0.52.6` offline lockset.
//! - `figmend-mcp` therefore implements a 100% pure-Rust, `rmcp`-compatible JSON-RPC 2.0 MCP
//!   `2024-11-05`, `2025-03-26`, & `2025-06-18` `stdio` engine ([`server::FigmendMcpServer`],
//!   [`server::McpHandler`], [`service_bridge::ServiceMcpHandler`], [`run_mcp_stdio`]) supporting
//!   `initialize`, `notifications/initialized`, `ping`, `notifications/cancelled`, dynamic
//!   `tools/list` capability filtering ([`ToolsExposureMode`], `schemars` `inputSchema`),
//!   `tools/call` (`structuredContent` + `Content::image` + `isError: true` domain recovery),
//!   `resources/list`, `resources/templates/list`, `resources/read`, and `catch_unwind`
//!   `oneshot`-bridged CPU worker isolation ([`server::spawn_cpu_isolated`]).

pub mod error;
pub mod glyphs;
pub mod overlay;
pub mod protocol;
pub mod server;
pub mod service_bridge;

/// Documented Phase A MCP transport & `x86_64-pc-windows-gnu` linking constants.
pub mod spike_report {
    pub const TOOLCHAIN_TARGET: &str = "x86_64-pc-windows-gnu";
    pub const PINNED_TOKIO_VERSION: &str = "1.42.0";
    pub const PINNED_MIO_VERSION: &str = "1.0.3";
    pub const RMCP_OFFLINE_CACHED: bool = false;
    pub const SUPPORTED_MCP_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
}

pub use error::{McpError, Result};
pub use overlay::{
    DiffRegionCallout, DownscaleFilter, FindingOverlay, OverlayMode, OverlaySeverity, PanelOverlay,
    RenderedOverlayImage, crop_and_downscale_preview, encode_rgba_to_png, render_diff_preview,
    render_preview_with_overlay,
};
pub use protocol::{
    CallToolParams, CallToolResult, CancelledNotificationParams, Implementation, InitializeParams,
    InitializeResult, JsonRpcErrorObject, JsonRpcMessage, JsonRpcResponse,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, MCP_PROTOCOL_2024_11_05,
    MCP_PROTOCOL_2025_03_26, MCP_PROTOCOL_2025_06_18, ReadResourceParams, ReadResourceResult,
    RequestId, ResourceContents, ResourceDescriptor, ResourceTemplateDescriptor,
    ServerCapabilities, ToolAnnotations, ToolContent, ToolDefinition,
    negotiate_mcp_protocol_version, tool_input_schema_for,
};
pub use server::{
    BoxFuture, CleanupSvgToolInput, DefaultMcpRegistry, FigmendMcpServer, McpHandler,
    spawn_cpu_isolated,
};
pub use service_bridge::{
    ArtboardParam, FlexibleSourceInput, GridInput, HEADLESS_TOOL_NAMES,
    ILLUSTRATOR_ONLY_TOOL_NAMES, ParseToolsExposureModeError, ServiceMcpHandler, ToolsExposureMode,
    build_service_mcp_server, build_service_mcp_server_with_mode, core_error_to_domain_result,
    is_headless_capable_tool, is_illustrator_only_tool, run_mcp_stdio, run_mcp_stdio_with_mode,
};
