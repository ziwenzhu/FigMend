use thiserror::Error;

/// Errors returned by `figmend-pdf` inspection, rendering, ICC color management,
/// TIFF/PNG export, and Ghostscript execution.
#[derive(Debug, Error)]
pub enum PdfError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("file requires Adobe Illustrator or VectorCraft private-stream parser: {reason}")]
    NeedsIllustratorOrVc { reason: String },

    #[error("PDF syntax error: {0}")]
    Syntax(String),

    #[error("lopdf error: {0}")]
    Lopdf(#[from] lopdf::Error),

    #[error("ICC color management error: {0}")]
    Icc(String),

    #[error("TIFF encoding/decoding error: {0}")]
    Tiff(#[from] tiff::TiffError),

    #[error("image processing error: {0}")]
    Image(#[from] image::ImageError),

    #[error(
        "exported file size {actual_mb:.3} MB ({actual_bytes} bytes) exceeds journal limit {max_mb:.3} MB"
    )]
    FileSizeExceeded {
        actual_bytes: u64,
        actual_mb: f64,
        max_mb: f64,
    },

    #[error("Ghostscript console binary (gs / gswin64c.exe) was not found on this system")]
    GhostscriptNotFound,

    #[error(
        "Ghostscript binary `{0}` is a GUI executable; only console binaries (gs / gswin64c.exe) are permitted"
    )]
    UnsafeGhostscriptGuiBinary(String),

    #[error("Ghostscript timed out after {timeout_ms} ms")]
    GhostscriptTimeout { timeout_ms: u64 },

    #[error("Ghostscript failed (exit code {exit_code:?}): {stderr}")]
    GhostscriptFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}
