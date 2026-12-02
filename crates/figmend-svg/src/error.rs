use thiserror::Error;

/// Errors returned by `figmend-svg` inspection, cleanup, and render-diff operations.
#[derive(Debug, Error)]
pub enum SvgError {
    /// Input XML/SVG could not be parsed.
    #[error("failed to parse SVG XML: {0}")]
    XmlParse(#[from] roxmltree::Error),

    /// Cleaned SVG XML could not be serialized.
    #[error("failed to serialize SVG XML: {0}")]
    XmlWrite(#[from] quick_xml::Error),

    /// Serialized XML buffer was not valid UTF-8.
    #[error("serialized SVG was not valid UTF-8: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),

    /// Filesystem I/O failure when reading or writing SVG files.
    #[error("SVG I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The document nests elements deeper than the parser will follow.
    #[error("SVG nests elements {depth} levels deep (limit {limit}); refusing to process it")]
    TooDeep { depth: usize, limit: usize },

    /// Root element of the XML document is not `<svg>`.
    #[error("root XML element must be <svg>")]
    MissingRootSvg,

    /// Headless `usvg`/`resvg` rasterization failed.
    #[error("SVG rasterization failed: {0}")]
    Render(String),

    /// Structural SSIM comparison failed.
    #[error("SSIM image comparison failed: {0}")]
    ImageCompare(String),

    /// Caller supplied invalid cleanup options.
    #[error("invalid SVG cleanup options: {0}")]
    InvalidOptions(String),
}

/// Alias for `std::result::Result<T, SvgError>`.
pub type Result<T> = std::result::Result<T, SvgError>;
