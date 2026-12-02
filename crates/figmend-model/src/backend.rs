use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::geometry::{ArtboardRect, PointMm};
use crate::locator::Locator;
use crate::model::{ColorMode, ColorSpec, FigureModel};
use crate::provenance::ProvenanceManifest;
use crate::units::{ArtboardMm, EffectivePt, Ppi};

/// Errors produced by a [`HeadlessBackend`] implementation (`figmend-vc` or `figmend-pdf`).
#[derive(Debug, Error)]
pub enum BackendError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("file '{path}' has no readable PDF stream and requires Adobe Illustrator: {reason}")]
    NeedsIllustrator { path: PathBuf, reason: String },

    #[error("genuine target font(s) required for submission export are not installed: {fonts:?}")]
    MissingGenuineFonts { fonts: Vec<String> },

    #[error("exported file size ({actual_bytes} B) exceeds profile limit ({limit_bytes} B)")]
    FileSizeExceeded { actual_bytes: u64, limit_bytes: u64 },

    #[error("unsupported figure format: {0}")]
    UnsupportedFormat(String),

    #[error("document parse error: {0}")]
    Parse(String),

    #[error("preview render error: {0}")]
    Render(String),

    #[error("export error: {0}")]
    Export(String),

    #[error("headless backend unavailable: {0}")]
    Unavailable(String),

    #[error("backend worker caught internal panic: {0}")]
    InternalPanic(String),
}

/// Options controlling supersampled artboard preview rendering (`render_preview`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RenderOpts {
    /// Target artboard index (`0` by default).
    #[serde(default)]
    pub artboard_index: usize,
    /// Optional sub-region in normalized [`ArtboardMm`] to crop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_mm: Option<ArtboardRect>,
    /// Output width in pixels (`800` by default).
    pub target_width_px: u32,
    /// Supersampling multiplier (`2` or `3` so `0.25 pt` hairlines survive downscaling).
    pub supersample_factor: u8,
}

impl Default for RenderOpts {
    fn default() -> Self {
        Self {
            artboard_index: 0,
            region_mm: None,
            target_width_px: 800,
            supersample_factor: 2,
        }
    }
}

/// In-memory RGBA8 buffer produced by [`HeadlessBackend::render_preview`].
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedPreview {
    pub width_px: u32,
    pub height_px: u32,
    /// Premultiplied or straight RGBA8 pixel buffer (`width_px * height_px * 4` bytes).
    pub rgba: Vec<u8>,
    pub artboard_index: usize,
    pub bounds_mm: ArtboardRect,
}

/// Output file format for headless or Illustrator exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Pdf,
    Eps,
    Svg,
    Tiff,
    Png,
    Jpeg,
    AiDraft,
}

/// TIFF lossless compression strategy (`LzwPredictor2` by default for compact 600+ dpi output).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TiffCompression {
    #[default]
    LzwPredictor2,
    Lzw,
    Deflate,
    Uncompressed,
}

/// Specification for exporting a submission-ready figure artifact (`export` / `fix_for_submission`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportSpec {
    pub output_path: PathBuf,
    pub format: ExportFormat,
    /// `None` exports all artboards; `Some(idx)` exports a single artboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artboard_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<Ppi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_color_mode: Option<ColorMode>,
    pub embed_fonts: bool,
    /// When `true` (default), refuses to silently substitute metric-equivalent `Liberation Sans`
    /// when a journal mandates genuine `Arial`.
    pub require_genuine_fonts: bool,
    #[serde(default)]
    pub tiff_compression: TiffCompression,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_size_bytes: Option<u64>,
}

impl ExportSpec {
    pub fn new(output_path: impl Into<PathBuf>, format: ExportFormat) -> Self {
        Self {
            output_path: output_path.into(),
            format,
            artboard_index: None,
            dpi: None,
            target_color_mode: None,
            embed_fonts: true,
            require_genuine_fonts: true,
            tiff_compression: TiffCompression::LzwPredictor2,
            max_file_size_bytes: None,
        }
    }
}

/// Completed export artifact and its verified cryptographic [`ProvenanceManifest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportArtifact {
    pub output_path: PathBuf,
    pub format: ExportFormat,
    pub byte_size: u64,
    pub provenance: ProvenanceManifest,
}

/// Target item reference inside a [`BackendOp`] (either an attached FigMend ID or a cross-engine [`Locator`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "by", content = "value", rename_all = "snake_case")]
pub enum OpTarget {
    Id(String),
    Locator(Box<Locator>),
}

/// Backend-neutral mutation operation executable either in Illustrator (`figmend-ai`)
/// or on an in-memory VectorCraft copy (`figmend-vc`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BackendOp {
    ResizeToWidth {
        artboard_index: usize,
        target_width: ArtboardMm,
    },
    SetFonts {
        target: OpTarget,
        font_family: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<EffectivePt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcoded_text: Option<String>,
    },
    EnforceMinStroke {
        target: OpTarget,
        min_width: EffectivePt,
    },
    SetRasterEffectsDpi {
        dpi: Ppi,
    },
    ConsolidateText {
        artboard_index: usize,
    },
    FixMicroTypography {
        target: OpTarget,
        replacement_text: String,
    },
    AddPanelLabels {
        artboard_index: usize,
        labels: Vec<(String, PointMm)>,
        font_family: String,
        size: EffectivePt,
        bold: bool,
    },
    RemapColors {
        mappings: Vec<(ColorSpec, ColorSpec)>,
    },
    EditText {
        target: OpTarget,
        new_text: String,
    },
    MoveItem {
        target: OpTarget,
        delta: PointMm,
    },
    DeleteItem {
        target: OpTarget,
    },
}

/// Feature matrix advertised by a [`HeadlessBackend`] implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct BackendCapabilities {
    pub reads_ai_private_stream: bool,
    pub reads_pdf_stream: bool,
    pub renders_preview: bool,
    pub applies_batch_ops: bool,
    pub exports_submission_files: bool,
    pub saves_ai_draft: bool,
}

/// Thread-safe (`Send + Sync`) abstraction isolating `figmend-vc` / `figmend-pdf` from
/// `figmend-rules`, `figmend-plan`, `figmend-core`, and `figmend-mcp`.
pub trait HeadlessBackend: Send + Sync {
    /// Human-readable backend identifier (e.g., `"vectorcraft-inproc"`, `"pdf-pure-rust"`).
    fn name(&self) -> &'static str;

    /// Advertised backend capabilities.
    fn capabilities(&self) -> BackendCapabilities;

    /// Parses a `.ai` or `.pdf` file on disk into a normalized multi-artboard [`FigureModel`].
    fn inspect_file(&self, path: &Path) -> Result<FigureModel, BackendError>;

    /// Parses in-memory `.ai` or `.pdf` bytes into a normalized [`FigureModel`].
    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_hint: Option<&Path>,
    ) -> Result<FigureModel, BackendError>;

    /// Renders a supersampled RGBA8 preview of the requested artboard or sub-region.
    fn render_preview(
        &self,
        path: &Path,
        opts: &RenderOpts,
    ) -> Result<RenderedPreview, BackendError>;

    /// Applies `ops` to an in-memory copy of `path` (never mutating the source file) and exports
    /// a submission artifact plus cryptographic [`ProvenanceManifest`].
    fn export_figure(
        &self,
        path: &Path,
        ops: &[BackendOp],
        spec: &ExportSpec,
    ) -> Result<ExportArtifact, BackendError>;
}
