use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::note::NotePayload;

/// Exact conversion constant: `1 in = 25.4 mm = 72 pt`.
pub const MM_PER_PT: f64 = 25.4 / 72.0;
/// Exact conversion constant: `72 / 25.4 pt` per millimeter.
pub const PT_PER_MM: f64 = 72.0 / 25.4;

/// Normalized top-left `+Y`-down rectangle in millimeters (`ArtboardMm`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRectMm {
    pub left_mm: f64,
    pub top_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
}

/// Converts an Illustrator `[left, top, right, bottom]` rectangle (`+Y` up, points)
/// relative to a reference top-left origin `[origin_left_pt, origin_top_pt]` (`+Y` up, points)
/// into normalized top-left `+Y`-down millimeters.
#[must_use]
pub fn normalize_illustrator_rect_mm(
    rect_pt: [f64; 4],
    origin_top_left_pt: [f64; 2],
) -> NormalizedRectMm {
    let min_x_pt = rect_pt[0].min(rect_pt[2]);
    let max_x_pt = rect_pt[0].max(rect_pt[2]);
    let max_y_pt = rect_pt[1].max(rect_pt[3]);
    let min_y_pt = rect_pt[1].min(rect_pt[3]);

    NormalizedRectMm {
        left_mm: (min_x_pt - origin_top_left_pt[0]) * MM_PER_PT,
        top_mm: (origin_top_left_pt[1] - max_y_pt) * MM_PER_PT,
        width_mm: (max_x_pt - min_x_pt) * MM_PER_PT,
        height_mm: (max_y_pt - min_y_pt) * MM_PER_PT,
    }
}

/// Computes closed-form 2x2 singular values `(sigma_min, sigma_max)` of a 2D affine matrix `[a, b, c, d, tx, ty]`.
#[must_use]
pub fn matrix_singular_values(m: [f64; 6]) -> (f64, f64) {
    let (a, b, c, d) = (m[0], m[1], m[2], m[3]);
    let e = 0.5 * (a + d);
    let f = 0.5 * (a - d);
    let g = 0.5 * (b + c);
    let h = 0.5 * (b - c);
    let q = e.hypot(h);
    let r = f.hypot(g);
    let s_max = q + r;
    let s_min = (q - r).abs();
    (s_min, s_max)
}

/// Fast structural document fingerprint checked during zero-mutation batch preflight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentFingerprint {
    pub doc_name: String,
    #[serde(default)]
    pub doc_path: Option<String>,
    pub modified: bool,
    pub artboard_count: usize,
    pub page_item_count: usize,
    pub text_frame_count: usize,
    pub path_item_count: usize,
    pub placed_item_count: usize,
    pub raster_item_count: usize,
    #[serde(default)]
    pub group_item_count: usize,
    /// When `false`, preflight verifies `artboard_count`, `page_item_count`, and `modified`
    /// without requiring per-collection subcounts (used when converting from [`figmend_model::FigureFingerprint`]).
    #[serde(default = "default_true")]
    pub check_subcounts: bool,
}

impl DocumentFingerprint {
    /// Converts a backend-neutral [`figmend_model::FigureFingerprint`] into a preflight expectation.
    #[must_use]
    pub fn from_figure_fingerprint(fp: &figmend_model::FigureFingerprint) -> Self {
        Self {
            doc_name: String::new(),
            doc_path: None,
            modified: fp.is_modified,
            artboard_count: fp.artboard_count,
            page_item_count: fp.item_count,
            text_frame_count: 0,
            path_item_count: 0,
            placed_item_count: 0,
            raster_item_count: 0,
            group_item_count: 0,
            check_subcounts: false,
        }
    }
}

/// Active document identity expectation checked during batch preflight.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_path: Option<String>,
}

/// Artboard descriptor from Illustrator's DOM dump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtboardDump {
    pub index: usize,
    pub name: String,
    /// Illustrator `[left, top, right, bottom]` in points (`+Y` up).
    pub rect_pt: [f64; 4],
}

impl ArtboardDump {
    /// Width and height of this artboard in millimeters.
    #[must_use]
    pub fn dimensions_mm(&self) -> (f64, f64) {
        let w = (self.rect_pt[2] - self.rect_pt[0]).abs() * MM_PER_PT;
        let h = (self.rect_pt[1] - self.rect_pt[3]).abs() * MM_PER_PT;
        (w, h)
    }

    /// Top-left corner `[left_pt, top_pt]` in Illustrator `+Y`-up points for normalizing child bounds.
    #[must_use]
    pub fn top_left_origin_pt(&self) -> [f64; 2] {
        [
            self.rect_pt[0].min(self.rect_pt[2]),
            self.rect_pt[1].max(self.rect_pt[3]),
        ]
    }
}

/// Color value dumped from Illustrator fill/stroke properties.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ColorDump {
    None,
    Rgb { r: f64, g: f64, b: f64 },
    Cmyk { c: f64, m: f64, y: f64, k: f64 },
    Gray { gray: f64 },
    Other { typename: String },
}

/// Contiguous character-attribute run inside a `TextFrame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextRunDump {
    pub start: usize,
    pub end: usize,
    pub contents: String,
    pub font_name: Option<String>,
    pub font_family: Option<String>,
    pub font_style: Option<String>,
    pub size_pt: f64,
    pub fill_color: Option<ColorDump>,
}

/// TextFrame object from Illustrator's DOM dump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextFrameDump {
    pub id: Option<String>,
    pub name: String,
    pub artboard_index: Option<usize>,
    pub layer_path: Vec<String>,
    pub locked: bool,
    pub geometric_bounds_pt: [f64; 4],
    pub matrix: [f64; 6],
    pub contents: String,
    pub kind: String,
    pub runs: Vec<TextRunDump>,
    pub note_payload: Option<NotePayload>,
}

impl TextFrameDump {
    /// Returns text content with ExtendScript `\r\n`/`\r` line breaks normalized to `\n`.
    #[must_use]
    pub fn canonical_contents(&self) -> String {
        self.contents.replace("\r\n", "\n").replace('\r', "\n")
    }

    /// Minimum rotation-invariant effective font size in points across runs (`size_pt * sigma_min`).
    #[must_use]
    pub fn min_effective_font_size_pt(&self) -> Option<f64> {
        let (sigma_min, _) = matrix_singular_values(self.matrix);
        self.runs
            .iter()
            .map(|r| r.size_pt * sigma_min)
            .reduce(f64::min)
    }
}

/// Stroked (or optionally filled) `PathItem` from Illustrator's DOM dump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrokeDump {
    pub id: Option<String>,
    pub name: String,
    pub artboard_index: Option<usize>,
    pub layer_path: Vec<String>,
    pub locked: bool,
    pub geometric_bounds_pt: [f64; 4],
    pub stroked: bool,
    pub stroke_width_pt: f64,
    pub stroke_color: Option<ColorDump>,
    pub filled: bool,
    pub fill_color: Option<ColorDump>,
    pub closed: bool,
    pub clipping: bool,
    pub anchor_count: usize,
    pub note_payload: Option<NotePayload>,
}

/// Whether an image item is a linked `PlacedItem` or an embedded/direct `RasterItem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Placed,
    Raster,
}

/// Placed or embedded image from Illustrator's DOM dump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageDump {
    pub id: Option<String>,
    pub kind: ImageKind,
    pub name: String,
    pub artboard_index: Option<usize>,
    pub layer_path: Vec<String>,
    pub locked: bool,
    pub geometric_bounds_pt: [f64; 4],
    pub matrix: [f64; 6],
    pub width_pt: f64,
    pub height_pt: f64,
    pub file_path: Option<String>,
    pub embedded: bool,
    pub pixel_width: Option<u32>,
    pub pixel_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3_file_hash: Option<String>,
    pub note_payload: Option<NotePayload>,
}

impl ImageDump {
    /// Computes effective print PPI `(ppi_x, ppi_y)` when raw pixel dimensions are known.
    #[must_use]
    pub fn effective_ppi(&self) -> Option<(f64, f64)> {
        let (px_w, px_h) = (self.pixel_width?, self.pixel_height?);
        let w_in = (self.geometric_bounds_pt[2] - self.geometric_bounds_pt[0]).abs() / 72.0;
        let h_in = (self.geometric_bounds_pt[1] - self.geometric_bounds_pt[3]).abs() / 72.0;
        if w_in <= 1e-6 || h_in <= 1e-6 {
            return None;
        }
        Some((f64::from(px_w) / w_in, f64::from(px_h) / h_in))
    }
}

/// Top-level or tagged `GroupItem` (used for panel slot & provenance tracking).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupDump {
    pub id: Option<String>,
    pub name: String,
    pub artboard_index: Option<usize>,
    pub layer_path: Vec<String>,
    pub locked: bool,
    pub clipped: bool,
    pub geometric_bounds_pt: [f64; 4],
    pub note_payload: Option<NotePayload>,
}

/// Complete multi-artboard UTF-8 document dump returned by `attach` and `dump`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentDump {
    pub document_name: String,
    pub document_path: Option<String>,
    pub color_space: String,
    pub raster_effects_dpi: Option<f64>,
    pub skipped_pasteboard_count: usize,
    pub fingerprint: DocumentFingerprint,
    pub artboards: Vec<ArtboardDump>,
    pub text_frames: Vec<TextFrameDump>,
    pub strokes: Vec<StrokeDump>,
    pub images: Vec<ImageDump>,
    pub groups: Vec<GroupDump>,
    /// Path to the write-once `.figmend-orig.ai` pristine backup created or verified during `attach`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
}

/// Options for `IllustratorBridge::attach`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachOptions {
    /// Optional path to open or activate in Illustrator (`None` attaches to `app.activeDocument`).
    pub open_path: Option<PathBuf>,
    /// Skip scratch items parked outside all artboards on the pasteboard.
    pub skip_pasteboard: bool,
    /// Tag untagged on-artboard unlocked items with `__FIGMEND_V1__:` IDs.
    pub tag_items: bool,
    /// Include unstroked filled `PathItem`s in `strokes` for background/outlined-text inspection.
    pub include_filled_paths: bool,
    /// Create write-once `<stem>.figmend-orig.ai` pristine backup when document path exists on disk.
    pub create_write_once_backup: bool,
}

impl Default for AttachOptions {
    fn default() -> Self {
        Self {
            open_path: None,
            skip_pasteboard: true,
            tag_items: true,
            include_filled_paths: false,
            create_write_once_backup: true,
        }
    }
}

/// Structured preflight failure entry returned when a batch is rejected before any mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightIssue {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub op_index: Option<usize>,
}

/// Updated geometry summary for an item mutated during `apply_batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangedItemSummary {
    pub id: Option<String>,
    pub typename: String,
    pub geometric_bounds_pt: [f64; 4],
}

/// Character-range font/size update inside a multi-styled `TextFrame` (e.g. leaving LaTeX math untouched).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanFontUpdate {
    pub start: usize,
    pub end: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_pt: Option<f64>,
}

/// Collinear or split text merge group for `BatchOp::ConsolidateText`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextConsolidationGroup {
    pub primary_id: String,
    pub merge_ids: Vec<String>,
    pub merged_contents: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_pt: Option<[f64; 2]>,
}

/// Panel label specification for `BatchOp::AddPanelLabels`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelLabelSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub text: String,
    pub x_pt: f64,
    pub y_pt: f64,
    pub font_name: String,
    pub size_pt: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_rgb: Option<[u8; 3]>,
}

/// Explicit item translation delta in Illustrator points (`+Y` up) for `BatchOp::AlignPanels`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemMoveSpec {
    pub target_id: String,
    pub dx_pt: f64,
    pub dy_pt: f64,
}

/// Synchronized vector-only RGB color mapping for `BatchOp::RemapColors`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RgbColorMapping {
    pub from_rgb: [u8; 3],
    pub to_rgb: [u8; 3],
}

/// Supported export formats in `BatchOp::Export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Pdf,
    Eps,
    Png,
    Tiff,
    Svg,
    Ai,
}

/// Strongly typed Illustrator batch operation covering all 19 `bridge.jsx` apply handlers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOp {
    /// Resize target artboard (and optionally scale on-artboard artwork) to a column width in mm.
    ResizeToWidth {
        artboard_index: usize,
        target_width_mm: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_height_mm: Option<f64>,
        #[serde(default = "default_true")]
        scale_artwork: bool,
        #[serde(default)]
        scale_strokes: bool,
    },
    /// Set font family/PostScript name and size, optionally writing Rust-transcoded canonical
    /// Unicode text first when legacy `Symbol`/`ZapfDingbats` glyphs were transcoded.
    SetFonts {
        target_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size_pt: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcoded_contents: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        span_updates: Vec<SpanFontUpdate>,
    },
    /// Raise strokes thinner than `min_width_pt` up to `target_width_pt` (or `min_width_pt`),
    /// or set exact width when `force_exact` is `true` (used by inverse `undo` ops).
    EnforceMinStroke {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_ids: Vec<String>,
        min_width_pt: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_width_pt: Option<f64>,
        #[serde(default, skip_serializing_if = "is_false")]
        force_exact: bool,
    },
    /// Set Document Raster Effects Settings resolution (e.g. raising 72 ppi -> 600 ppi).
    SetRasterEffectsDpi { dpi: f64 },
    /// Merge split collinear glyph/text runs into single live `TextFrame`s.
    ConsolidateText { groups: Vec<TextConsolidationGroup> },
    /// Replace ASCII hyphens (`U+002D`) on negative numbers/exponents with true minus signs (`U+2212` `'−'`),
    /// or write an explicit `replacement_text` computed by the planner.
    FixMicroTypography {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replacement_text: Option<String>,
    },
    /// Create or standardize panel labels (`a, b, c`) with consistent font, size, and corner offsets.
    AddPanelLabels {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer_name: Option<String>,
        labels: Vec<PanelLabelSpec>,
    },
    /// Align panels by explicit move vectors or along a shared edge (`"left"`, `"top"`, `"right"`, `"bottom"`).
    AlignPanels {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        axis: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate_pt: Option<f64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        moves: Vec<ItemMoveSpec>,
    },
    /// Distribute ordered panels with uniform horizontal or vertical gutter spacing.
    SetSpacing {
        target_ids: Vec<String>,
        direction: String,
        gutter_mm: f64,
    },
    /// Remap categorical vector series & legend swatches without ever touching raster image pixels.
    RemapColors {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_ids: Vec<String>,
        mappings: Vec<RgbColorMapping>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tolerance: Option<f64>,
    },
    /// Replace text contents (and optional position) on a single `TextFrame`.
    EditText {
        target_id: String,
        contents: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position_pt: Option<[f64; 2]>,
    },
    /// Exact substring find-and-replace across target (or all unlocked) `TextFrame`s.
    FindReplaceText {
        find: String,
        replace: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_ids: Vec<String>,
    },
    /// Translate target item(s) by `(dx_mm, dy_mm)` (`+Y` down) or explicit `(dx_pt, dy_pt)`.
    Move {
        target_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dx_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dy_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dx_pt: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dy_pt: Option<f64>,
    },
    /// Delete target item(s) from the document.
    Delete { target_ids: Vec<String> },
    /// Place and embed a plot PDF/EPS/SVG into a panel slot, recording provenance in `item.note`.
    PlacePanel {
        file_path: String,
        slot_rect_pt: [f64; 4],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer_name: Option<String>,
        #[serde(default = "default_true")]
        embed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assign_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        script: Option<String>,
    },
    /// Closed-loop Option A panel replacement: swap old panel for re-exported 100%-scale plot and transfer annotations.
    ReplacePanel {
        panel_id: String,
        new_file_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align_rect_pt: Option<[f64; 4]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        annotation_ids: Vec<String>,
        #[serde(default = "default_true")]
        embed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        script: Option<String>,
    },
    /// Import a cleaned SVG into Illustrator as tidy editable vector groups and live text.
    PlaceSvg {
        svg_path: String,
        target_rect_pt: [f64; 4],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assign_id: Option<String>,
    },
    /// Save an `.ai` copy (refusing to overwrite active master unless `allow_overwrite_active` is `true`).
    SaveCopy {
        output_path: String,
        #[serde(default = "default_true")]
        pdf_compatible: bool,
        #[serde(default)]
        allow_overwrite_active: bool,
    },
    /// Export an artboard or document to PDF, EPS, PNG, TIFF, SVG, or AI copy.
    Export {
        format: ExportFormat,
        output_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artboard_index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dpi: Option<f64>,
        #[serde(default)]
        transparent: bool,
        #[serde(default)]
        preserve_editability: bool,
    },
    /// Merge metadata (`recorded_fixes`, `panel_source`, `confirmed_raster_class`) into an item's
    /// `__FIGMEND_V1__:` `item.note` envelope while preserving any pre-existing user note prefix.
    SetNote {
        target_id: String,
        note_payload: NotePayload,
    },
}

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

/// Type alias matching Wave 2/3 orchestration naming for Illustrator dump responses.
pub type AttachOrDumpResponse = DocumentDump;

/// Type alias matching Wave 2/3 orchestration naming for Illustrator batch requests.
pub type BatchRequest = ApplyBatchRequest;

/// Preflighted batch request executed in one Illustrator round trip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyBatchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_document: Option<ExpectedDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_fingerprint: Option<DocumentFingerprint>,
    pub ops: Vec<BatchOp>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_true")]
    pub redraw_at_end: bool,
}

impl ApplyBatchRequest {
    /// Creates a new preflighted batch with a single final `app.redraw()`.
    #[must_use]
    pub fn new(ops: Vec<BatchOp>) -> Self {
        Self {
            expected_document: None,
            expected_fingerprint: None,
            ops,
            dry_run: false,
            redraw_at_end: true,
        }
    }
}

/// Successful outcome of `IllustratorBridge::apply_batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyBatchResult {
    pub stage: String,
    pub mutated: bool,
    pub applied_count: usize,
    pub changed_items: Vec<ChangedItemSummary>,
    pub fingerprint: DocumentFingerprint,
}

/// Health and reachability report returned by `probe_illustrator()` for `figmend doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeStatus {
    /// Whether Illustrator responded to a live ExtendScript probe.
    pub available: bool,
    /// Whether Illustrator appears registered/installed on this OS even if not currently open.
    pub installed: bool,
    /// Underlying OS transport name (`"windows-sta-com"`, `"macos-appleevents"`, `"mock"`, `"unsupported"`).
    pub platform_transport: String,
    pub app_name: Option<String>,
    pub app_version: Option<String>,
    pub open_documents: Option<usize>,
    pub fonts_available: BTreeMap<String, bool>,
    pub unavailable_reason: Option<String>,
}

/// Internal wire envelope serialized into the UTF-8 request temp file for `bridge.jsx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WireRequest {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_pasteboard: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_items: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_filled_paths: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check_fonts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_document: Option<ExpectedDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_fingerprint: Option<DocumentFingerprint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<BatchOp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redraw_at_end: Option<bool>,
}
