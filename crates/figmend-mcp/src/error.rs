use thiserror::Error;

/// Errors produced by `figmend-mcp` protocol framing, resource/tool dispatch, and preview overlays.
#[derive(Debug, Error)]
pub enum McpError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("PNG encoding error: {0}")]
    PngEncode(#[from] png::EncodingError),

    #[error("SVG engine error: {0}")]
    Svg(#[from] figmend_svg::SvgError),

    #[error("headless backend error: {0}")]
    Backend(#[from] figmend_model::BackendError),

    #[error(
        "invalid RGBA8 preview buffer: expected {expected} bytes for {width}x{height}, got {actual}"
    )]
    InvalidPreviewBuffer {
        expected: usize,
        actual: usize,
        width: u32,
        height: u32,
    },

    #[error("invalid image dimensions: {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("invalid crop region: {0}")]
    InvalidRegion(String),

    #[error("SSIM diff comparison failed: {0}")]
    ImageCompare(String),

    #[error("MCP protocol error: {0}")]
    Protocol(String),

    #[error("MCP resource not found: {0}")]
    ResourceNotFound(String),

    #[error("unknown MCP tool: {0}")]
    UnknownTool(String),

    #[error("request was cancelled by client")]
    Cancelled,

    #[error("isolated CPU worker caught panic: {0}")]
    WorkerPanic(String),
}

/// Alias for `std::result::Result<T, McpError>`.
pub type Result<T> = std::result::Result<T, McpError>;
