use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::fonts::FontEncodingClass;
use crate::geometry::{Artboard, ArtboardRect, Placement};
use crate::locator::{canonicalize_text_for_hash, hash_canonical_text_blake3};
use crate::note::{NotePayload, PanelProvenance};
use crate::transform::Transform2D;
use crate::units::{EffectivePt, LocalPt, Ppi};

/// Computes a 64-character lowercase hexadecimal `blake3` digest of raw byte or pixel data.
#[inline]
pub fn compute_blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Semantic role of a text run within a scientific figure or embedded plot panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextRole {
    /// Subfigure label (`a`, `b`, `c` or `A`, `B`, `C`).
    PanelLabel,
    /// Plot X/Y/colorbar axis title (e.g., `"Time (ms)"`, `"Concentration (μM)"`).
    AxisTitle,
    /// Numeric or categorical axis tick label (`"0"`, `"10⁻³"`, `"WT"`).
    TickLabel,
    /// Legend label inside or adjacent to a plot.
    Legend,
    /// Panel or figure heading.
    Title,
    /// Significance stars, p-values, scale-bar labels, or callout annotations.
    Annotation,
    /// Schematic label or general body text.
    Body,
    /// Unclassified text run.
    #[default]
    Unknown,
}

/// Font weight classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FontWeight {
    Light,
    #[default]
    Regular,
    Medium,
    SemiBold,
    Bold,
    Black,
}

impl FontWeight {
    #[inline]
    pub const fn is_bold(self) -> bool {
        matches!(self, Self::SemiBold | Self::Bold | Self::Black)
    }
}

/// Color mode of a document, raster image, or vector paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    #[default]
    Rgb,
    Cmyk,
    Grayscale,
    Spot,
    Lab,
    Indexed,
    Mixed,
    Unknown,
}

/// Normalized color value carried by vector fills, strokes, and palette summaries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "space", rename_all = "snake_case")]
pub enum ColorSpec {
    Rgb { r: u8, g: u8, b: u8 },
    Cmyk { c: f64, m: f64, y: f64, k: f64 },
    Gray { v: f64 },
}

impl ColorSpec {
    /// Approximate sRGB 8-bit conversion for preview and quick palette comparisons.
    pub fn to_approx_srgb8(&self) -> [u8; 3] {
        match *self {
            Self::Rgb { r, g, b } => [r, g, b],
            Self::Gray { v } => {
                let byte = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                [byte, byte, byte]
            }
            Self::Cmyk { c, m, y, k } => {
                let inv_k = 1.0 - k.clamp(0.0, 1.0);
                let r = ((1.0 - c.clamp(0.0, 1.0)) * inv_k * 255.0).round() as u8;
                let g = ((1.0 - m.clamp(0.0, 1.0)) * inv_k * 255.0).round() as u8;
                let b = ((1.0 - y.clamp(0.0, 1.0)) * inv_k * 255.0).round() as u8;
                [r, g, b]
            }
        }
    }
}

/// Aggregated color and color-space entry used across a figure or panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ColorUsage {
    pub color: ColorSpec,
    pub color_mode: ColorMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icc_profile: Option<String>,
    pub usage_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artboard_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    #[serde(default)]
    pub used_in_strokes: bool,
    #[serde(default)]
    pub used_in_fills: bool,
}

/// A live (or detected outlined) text run extracted from `.ai`, `.pdf`, or VectorCraft.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TextRun {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: String,
    pub font_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postscript_name: Option<String>,
    #[serde(default)]
    pub weight: FontWeight,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub encoding_class: FontEncodingClass,
    /// Count of `.notdef` (missing tofu box) glyphs rendered in this text run.
    #[serde(default)]
    pub notdef_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_embedded: Option<bool>,
    #[serde(default)]
    pub is_type3_font: bool,
    #[serde(default)]
    pub is_outlined: bool,
    pub local_size: LocalPt,
    pub effective_size: EffectivePt,
    #[serde(default)]
    pub transform: Transform2D,
    pub bounds: ArtboardRect,
    pub placement: Placement,
    #[serde(default)]
    pub role: TextRole,
    /// Visual line this run belongs to. PDF writers (Illustrator above all) often emit one
    /// run per word or per glyph; runs sharing a `line_id` are pieces of one line and are
    /// checked together through [`FigureModel::text_lines`]. `None` means the run is whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<ColorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layer_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<NotePayload>,
}

/// One visual line of text, rebuilt from the runs that share a `line_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLine {
    /// The line as a single run: text joined with spaces restored, bounds unioned, and every
    /// other attribute taken from the first piece (whose `id` it keeps).
    pub run: TextRun,
    /// Indices into [`FigureModel::texts`] of the pieces, in reading order.
    pub run_indices: Vec<usize>,
}

impl TextLine {
    /// True when the source stores this line as several separately positioned pieces. Editing
    /// one piece's text or size would then break the line, so such lines are not auto-fixed.
    pub fn is_split(&self) -> bool {
        self.run_indices.len() > 1
    }
}

const MM_PER_PT: f64 = 25.4 / 72.0;

/// Unit vector of a run's reading direction (`None` for a degenerate transform).
fn reading_direction(t: &Transform2D) -> Option<(f64, f64)> {
    let (a, b) = (t.0[0], t.0[1]);
    let len = a.hypot(b);
    (len > 1e-9 && len.is_finite()).then(|| (a / len, b / len))
}

/// Extent of `rect` along unit vector `u`, as `(start, end)` in millimetres.
fn extent_along(rect: &ArtboardRect, u: (f64, f64)) -> (f64, f64) {
    let xs = [rect.left.value(), rect.right.value()];
    let ys = [rect.top.value(), rect.bottom.value()];
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for x in xs {
        for y in ys {
            let p = x * u.0 + y * u.1;
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    (lo, hi)
}

/// Gap in em between the end of `prev` and the start of `next` along the reading direction,
/// or `None` when the two runs cannot be pieces of one line.
fn same_line_gap_em(prev: &TextRun, next: &TextRun) -> Option<f64> {
    // Font, weight and size may change inside a line (a bold gene name, a superscript), so
    // they do not separate pieces. Encoding does: a Symbol or math-font piece is kept apart so
    // the rules that exist for those fonts still see it.
    if prev.placement != next.placement
        || prev.encoding_class != next.encoding_class
        || prev.is_type3_font != next.is_type3_font
    {
        return None;
    }
    let (prev_size, next_size) = (prev.effective_size.value(), next.effective_size.value());
    if !(prev_size.is_finite() && prev_size > 0.0 && next_size.is_finite() && next_size > 0.0) {
        return None;
    }
    let same_style = prev.postscript_name == next.postscript_name
        && prev.font_family == next.font_family
        && (next_size - prev_size).abs() <= 0.01 * prev_size;
    let size = prev_size.max(next_size);
    let u = reading_direction(&prev.transform)?;
    let v = reading_direction(&next.transform)?;
    if u.0 * v.0 + u.1 * v.1 < 0.999 {
        return None;
    }
    // Baselines must coincide: compare the run origins across the reading direction (points).
    let (dx, dy) = (
        next.transform.0[4] - prev.transform.0[4],
        next.transform.0[5] - prev.transform.0[5],
    );
    // Same style: baselines must coincide. Different style: allow the shift of a superscript
    // or subscript, which stays well inside one line (the next line down is a full leading away).
    let across = (-u.1 * dx + u.0 * dy).abs();
    let across_limit = if same_style { 0.08 } else { 0.45 };
    if across > across_limit * size {
        return None;
    }
    // Adjacency is measured in the smaller piece's em, so a large letter does not pull in
    // small text that merely sits near it.
    let em_mm = prev_size.min(next_size) * MM_PER_PT;
    let (_, prev_end) = extent_along(&prev.bounds, u);
    let (next_start, _) = extent_along(&next.bounds, u);
    let gap_em = (next_start - prev_end) / em_mm;
    (-0.6..=0.6).contains(&gap_em).then_some(gap_em)
}

/// Assigns a shared `line_id` to consecutive runs that are pieces of one visual line.
///
/// Only consecutive runs are joined: writers that split text keep the pieces of a line together
/// in content order, and requiring that keeps unrelated labels on the same baseline apart.
pub fn assign_text_line_ids(texts: &mut [TextRun]) {
    let mut next_id: u32 = 0;
    for i in 0..texts.len() {
        let joins_previous = i > 0 && same_line_gap_em(&texts[i - 1], &texts[i]).is_some();
        if !joins_previous {
            next_id += 1;
        }
        texts[i].line_id = Some(next_id);
    }
}

/// Joins the pieces of one line into a single run (see [`TextLine::run`]).
///
/// # Panics
/// Panics if `pieces` is empty.
pub fn merge_text_line_pieces(pieces: &[&TextRun]) -> TextRun {
    let mut merged = pieces[0].clone();
    for pair in pieces.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        let needs_space = same_line_gap_em(prev, next).is_some_and(|gap| gap > 0.22)
            && !merged.content.ends_with(char::is_whitespace)
            && !next.content.starts_with(char::is_whitespace);
        if needs_space {
            merged.content.push(' ');
        }
        merged.content.push_str(&next.content);
        merged.bounds = ArtboardRect::from_mm(
            merged.bounds.left.value().min(next.bounds.left.value()),
            merged.bounds.top.value().min(next.bounds.top.value()),
            merged.bounds.right.value().max(next.bounds.right.value()),
            merged.bounds.bottom.value().max(next.bounds.bottom.value()),
        );
        merged.notdef_count += next.notdef_count;
    }
    merged
}

impl TextRun {
    #[inline]
    pub fn canonical_text(&self) -> String {
        canonicalize_text_for_hash(&self.content)
    }

    #[inline]
    pub fn canonical_text_blake3(&self) -> String {
        hash_canonical_text_blake3(&self.content)
    }
}

/// A stroked vector path item on an artboard or pasteboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StrokeItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub local_width: LocalPt,
    pub effective_width: EffectivePt,
    #[serde(default)]
    pub transform: Transform2D,
    pub bounds: ArtboardRect,
    pub placement: Placement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_color: Option<ColorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<ColorSpec>,
    #[serde(default)]
    pub anchor_count: usize,
    #[serde(default)]
    pub subpath_count: usize,
    #[serde(default)]
    pub is_clipping_mask: bool,
    #[serde(default)]
    pub is_background_rect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layer_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<NotePayload>,
}

/// Journal DPI threshold category (`photo` = ~300 dpi, `combination` = ~600 dpi, `line_art` = ~1000 dpi).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RasterDpiCategory {
    Photo,
    Combination,
    LineArt,
}

/// Research-integrity & compliance classification for placed or embedded raster images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RasterClass {
    /// Experimental data image (micrograph, western blot, gel, medical scan): NEVER traced.
    #[default]
    DataImage,
    /// Continuous-tone photograph: NEVER traced.
    Photo,
    /// Bitmap combining halftone imagery with overlaid text or linework (~600 dpi rule).
    Combination,
    /// Monochrome or flat-color schematic/diagram (~1000 dpi rule; future vectorization candidate).
    LineArt,
    /// Chart or plot exported as a bitmap instead of PDF/SVG (recommends Option A re-plot).
    PlotAsImage,
    /// Unclassified raster (treated conservatively as `DataImage` for research-integrity rules).
    Unknown,
}

impl RasterClass {
    /// Returns `true` ONLY for confirmed non-data line-art illustrations.
    /// Experimental data images (`DataImage`, `Photo`, `Unknown`) strictly return `false`.
    #[inline]
    pub const fn is_trace_candidate(self) -> bool {
        matches!(self, Self::LineArt)
    }

    #[inline]
    pub const fn dpi_category(self) -> RasterDpiCategory {
        match self {
            Self::DataImage | Self::Photo | Self::Unknown => RasterDpiCategory::Photo,
            Self::Combination | Self::PlotAsImage => RasterDpiCategory::Combination,
            Self::LineArt => RasterDpiCategory::LineArt,
        }
    }
}

/// A placed or embedded raster image with raw pixel dimensions, `blake3` integrity digest, and effective `Ppi`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RasterItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub width_px: u32,
    pub height_px: u32,
    /// 64-character hex `blake3` digest of raw unmodified source pixels.
    pub blake3_hex: String,
    pub effective_ppi: Ppi,
    #[serde(default)]
    pub class: RasterClass,
    #[serde(default)]
    pub class_confirmed: bool,
    #[serde(default)]
    pub color_mode: ColorMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icc_profile_name: Option<String>,
    #[serde(default)]
    pub is_embedded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default)]
    pub transform: Transform2D,
    pub bounds: ArtboardRect,
    pub placement: Placement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layer_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<NotePayload>,
}

/// Detected or explicitly tagged subfigure panel on an artboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Panel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub artboard_index: usize,
    pub bounds: ArtboardRect,
    /// Optional inner plot axes box used by `replace_panel` to align re-exported plots accurately
    /// even when outer label margins grow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_axes_bounds: Option<ArtboardRect>,
    #[serde(default)]
    pub transform: Transform2D,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<PanelProvenance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotation_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded_fixes: Vec<String>,
}

/// Optimistic-concurrency and cache-invalidation fingerprint of a figure state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct FigureFingerprint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_blake3_hex: Option<String>,
    pub artboard_count: usize,
    pub item_count: usize,
    #[serde(default)]
    pub is_modified: bool,
}

impl FigureFingerprint {
    pub fn from_file_bytes(bytes: &[u8], artboard_count: usize, item_count: usize) -> Self {
        Self {
            file_blake3_hex: Some(compute_blake3_hex(bytes)),
            artboard_count,
            item_count,
            is_modified: false,
        }
    }

    /// Returns `true` if `self` and `other` represent the same unmodified figure snapshot.
    pub fn matches(&self, other: &Self) -> bool {
        let hash_ok = match (&self.file_blake3_hex, &other.file_blake3_hex) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        hash_ok
            && self.artboard_count == other.artboard_count
            && self.item_count == other.item_count
            && self.is_modified == other.is_modified
    }
}

/// Engine or pipeline that produced a [`FigureModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    VectorCraft,
    PdfFallback,
    IllustratorLive,
    IllustratorReferenceDump,
    #[default]
    Synthetic,
}

/// Unified, strongly typed multi-artboard scientific figure representation shared across
/// `figmend-vc`, `figmend-pdf`, `figmend-ai`, `figmend-rules`, and `figmend-plan`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct FigureModel {
    pub artboards: Vec<Artboard>,
    /// Document Raster Effects Settings resolution (`rasterEffectSettings.resolution` in `.ai`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster_effects_dpi: Option<Ppi>,
    pub texts: Vec<TextRun>,
    pub strokes: Vec<StrokeItem>,
    pub rasters: Vec<RasterItem>,
    pub colors: Vec<ColorUsage>,
    #[serde(default)]
    pub document_color_mode: ColorMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icc_profile_name: Option<String>,
    pub panels: Vec<Panel>,
    pub fingerprint: FigureFingerprint,
    pub source: ModelSource,
}

impl FigureModel {
    /// Recomputes [`Placement`] (`OnArtboard`, `ClippingRisk`, `Pasteboard`) for every text run,
    /// stroke item, and raster item against `self.artboards`.
    pub fn reclassify_placements(&mut self) {
        for text in &mut self.texts {
            text.placement = text.bounds.classify_placement(&self.artboards);
        }
        for stroke in &mut self.strokes {
            stroke.placement = stroke.bounds.classify_placement(&self.artboards);
        }
        for raster in &mut self.rasters {
            raster.placement = raster.bounds.classify_placement(&self.artboards);
        }
    }

    /// Iterates over non-pasteboard [`TextRun`]s (optionally scoped to one `artboard_index`).
    pub fn active_texts(&self, artboard_index: Option<usize>) -> impl Iterator<Item = &TextRun> {
        self.texts.iter().filter(move |t| {
            !t.placement.is_pasteboard()
                && artboard_index.is_none_or(|idx| t.placement.artboard_index() == Some(idx))
        })
    }

    /// Text as a reader sees it: non-pasteboard runs with the pieces of each split line joined
    /// back together (optionally scoped to one `artboard_index`).
    pub fn text_lines(&self, artboard_index: Option<usize>) -> Vec<TextLine> {
        let mut lines: Vec<TextLine> = Vec::new();
        let mut open: Option<(u32, Vec<usize>)> = None;
        let flush = |open: &mut Option<(u32, Vec<usize>)>, lines: &mut Vec<TextLine>| {
            if let Some((_, indices)) = open.take() {
                let pieces: Vec<&TextRun> = indices.iter().map(|&i| &self.texts[i]).collect();
                lines.push(TextLine {
                    run: merge_text_line_pieces(&pieces),
                    run_indices: indices,
                });
            }
        };
        for (idx, t) in self.texts.iter().enumerate() {
            let active = !t.placement.is_pasteboard()
                && artboard_index.is_none_or(|ab| t.placement.artboard_index() == Some(ab));
            if !active {
                continue;
            }
            match (t.line_id, open.as_mut()) {
                (Some(id), Some((open_id, indices))) if *open_id == id => indices.push(idx),
                (Some(id), _) => {
                    flush(&mut open, &mut lines);
                    open = Some((id, vec![idx]));
                }
                (None, _) => {
                    flush(&mut open, &mut lines);
                    lines.push(TextLine {
                        run: t.clone(),
                        run_indices: vec![idx],
                    });
                }
            }
        }
        flush(&mut open, &mut lines);
        lines
    }

    /// True when `run` is one piece of a line that the source stores in several pieces.
    pub fn is_piece_of_split_line(&self, run: &TextRun) -> bool {
        run.line_id.is_some_and(|id| {
            self.texts
                .iter()
                .filter(|t| t.line_id == Some(id))
                .nth(1)
                .is_some()
        })
    }

    /// Iterates over non-pasteboard [`StrokeItem`]s (optionally scoped to one `artboard_index`).
    pub fn active_strokes(
        &self,
        artboard_index: Option<usize>,
    ) -> impl Iterator<Item = &StrokeItem> {
        self.strokes.iter().filter(move |s| {
            !s.placement.is_pasteboard()
                && artboard_index.is_none_or(|idx| s.placement.artboard_index() == Some(idx))
        })
    }

    /// Iterates over non-pasteboard [`RasterItem`]s (optionally scoped to one `artboard_index`).
    pub fn active_rasters(
        &self,
        artboard_index: Option<usize>,
    ) -> impl Iterator<Item = &RasterItem> {
        self.rasters.iter().filter(move |r| {
            !r.placement.is_pasteboard()
                && artboard_index.is_none_or(|idx| r.placement.artboard_index() == Some(idx))
        })
    }
}
