#![deny(clippy::print_stdout)]

//! `figmend-svg`: Headless AI-SVG pathology detector and live-text-preserving cleanup pipeline.
//!
//! ## Architectural Invariant (`no_text_outlines`)
//! All XML/SVG parsing, inspection, and cleanup mutations operate on an owned mutable [`ast::SvgDocument`]
//! (`roxmltree` + `quick-xml` + `svgtypes` + `kurbo`) that preserves `<text>` and `<tspan>` elements
//! 100% live and editable. `usvg::Tree` + `resvg` (`tiny-skia`) + `image-compare` are used strictly
//! as the in-memory before/after visual rasterization SSIM oracle in [`render`].

pub mod ast;
pub mod cleanup;
pub mod detect;
pub mod error;
pub mod path_ops;
pub mod render;
pub mod style;

pub use ast::{SvgAttr, SvgDocument, SvgElement, SvgNode, ViewBoxRect};
pub use cleanup::{CleanupOptions, CleanupOutcome, CleanupStep, cleanup_svg, cleanup_svg_file};
pub use detect::{
    IssueKind, IssueSeverity, SvgIssue, SvgIssueReport, detect_issues, detect_issues_in_doc,
};
pub use error::{Result, SvgError};
pub use render::{RenderComparison, compare_svg_renders, render_svg_to_pixmap};
