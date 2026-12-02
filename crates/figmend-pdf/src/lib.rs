//! `figmend-pdf`: 100% pure-Rust PDF & PDF-compatible `.ai` inspector, `FigureModel` mapper,
//! `hayro` rasterizer, compact `LZW`
//! (`Predictor = 2`) scientific TIFF/PNG exporter, `finish_pdf_and_rasterize` pipeline, and
//! hardened `-dSAFER` Ghostscript runner.
//!
//! Zero C/C++ FFI libraries are linked in this crate (`hayro`, `lopdf`, `ttf-parser`,
//! `tiff`, `image`, and pure-Rust `blake3`).

#![deny(clippy::print_stdout)]

pub mod error;
pub mod finish;
pub mod geometry;
pub mod ghostscript;
pub mod inspector;
pub mod model_bridge;
pub mod pdf_stamper;
pub mod rasterizer;
pub mod tiff_export;

pub use error::PdfError;
pub use finish::{
    FinishPdfOptions, FinishPdfOutcome, PdfLopdfVerification, finish_pdf_and_rasterize,
    verify_exported_pdf_lopdf,
};
pub use geometry::{
    MM_PER_INCH, MM_PER_PT, Matrix2D, PT_PER_INCH, PT_PER_MM, RectMm, mm_to_pt, pt_to_mm,
};
pub use ghostscript::{
    GhostscriptJob, GhostscriptProbe, GhostscriptResult, GsColorStrategy, build_ghostscript_args,
    discover_ghostscript_binary, probe_ghostscript, probe_ghostscript_with_binary,
    run_ghostscript_finish, validate_console_ghostscript_binary,
};
pub use inspector::{
    AiCompatibility, EmbeddedFontMetrics, ExtractedRasterImage, ExtractedStroke, ExtractedTextRun,
    PdfColorSpace, PdfFontInfo, PdfFontSubtype, PdfInspectionReport, PdfPageInfo,
    detect_ai_compatibility, inspect_pdf_bytes, inspect_pdf_file, split_subset_font_name,
};
pub use lopdf;
pub use model_bridge::{
    MULTI_PAGE_GAP_MM, inspection_to_figure_model, inspection_to_figure_model_with_source,
};
pub use pdf_stamper::{
    PdfFontSource, ResolvedTrueTypeFont, Type0FontEmbedder, VectorFillStyle, VectorLineCap,
    VectorLineJoin, VectorPathPrimitive, VectorPathSegment, VectorPdfBuilder, VectorPrimitive,
    VectorStrokeStyle, VectorTextAnchor, VectorTextPrimitive, apply_pdf_backend_ops,
    apply_pdf_backend_ops_with_fonts, build_minimal_truetype_font_for_chars,
    render_vector_primitives_to_pdf_bytes, resolve_truetype_font,
};
pub use rasterizer::{PdfRenderOptions, RenderedPage, render_pdf_page};
pub use tiff_export::{
    RasterExportReport, TiffExportOptions, encode_png_with_dpi, encode_rgb_tiff_lzw_bytes,
    encode_tiff_with_options, export_pdf_page_to_tiff, export_tiff_file,
};

/// Alias for [`PdfInspectionReport`] (`&PdfInspection`).
pub type PdfInspection = PdfInspectionReport;
