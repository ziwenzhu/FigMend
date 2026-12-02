use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use hayro::hayro_interpret::font::{Glyph, GlyphId, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::hayro_syntax::Pdf;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageData, ImageDrawProps,
    InterpreterCache, InterpreterSettings, Paint, SoftMask, interpret_page,
};
use hayro::kurbo::{Affine, BezPath, Rect, Shape};
use lopdf::{Dictionary, Document as LopdfDoc, Object, ObjectId};
use serde::{Deserialize, Serialize};

use crate::error::PdfError;
use crate::geometry::{Matrix2D, PT_PER_INCH, RectMm};

/// Classification of PDF vs Adobe Illustrator (`.ai`) container compatibility.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiCompatibility {
    /// Standard PDF file with no Illustrator private editing streams.
    PlainPdf,
    /// PDF-compatible `.ai` (or Illustrator-saved PDF with `Preserve Illustrator Editing Capabilities`).
    PdfCompatibleAi {
        has_piece_info: bool,
        private_stream_count: usize,
        creator_version: Option<String>,
    },
    /// `.ai` file saved WITHOUT `"Create PDF Compatible File"` (PostScript/PGF private container
    /// such as `%AI9_PrivateDataBegin` or `%!PS-Adobe` without a `%PDF-` header).
    /// Cannot be read by a PDF parser; requires Adobe Illustrator or VectorCraft's `.ai` reader.
    NeedsIllustratorOrVc { reason: String },
}

/// Page / artboard boxes normalized to millimeters (`RectMm`, top-left origin, `+Y` down).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfPageInfo {
    pub page_index: usize,
    pub label: String,
    pub media_box_mm: RectMm,
    pub crop_box_mm: RectMm,
    pub trim_box_mm: Option<RectMm>,
    pub art_box_mm: Option<RectMm>,
    pub bleed_box_mm: Option<RectMm>,
    pub rotation_deg: i32,
    pub user_unit: f64,
}

impl PdfPageInfo {
    /// Effective artboard bounds in mm: `TrimBox`, else `CropBox` (which defaults to `MediaBox`).
    ///
    /// `ArtBox` is deliberately not used. Illustrator writes the artboard as `TrimBox` /
    /// `CropBox` and sets `ArtBox` to the bounding box of the artwork, so preferring it would
    /// report the artwork's extent as the artboard size.
    pub fn effective_artboard_mm(&self) -> RectMm {
        self.trim_box_mm.unwrap_or(self.crop_box_mm)
    }
}

/// PDF font `/Subtype` classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfFontSubtype {
    Type0,
    Type1,
    MMType1,
    TrueType,
    Type3,
    CidFontType0,
    CidFontType2,
    Unknown,
}

/// Metrics parsed directly from an embedded TrueType/OpenType font program via `ttf-parser`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedFontMetrics {
    pub family_name: Option<String>,
    pub postscript_name: Option<String>,
    pub units_per_em: u16,
    pub number_of_glyphs: u16,
    pub weight: u16,
    pub is_italic: bool,
}

/// Extracted font dictionary record from a PDF page or Form XObject.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfFontInfo {
    pub resource_name: String,
    pub base_font: String,
    /// 6-uppercase-letter PDF subset tag (e.g. `Some("ABCDEF")` from `"ABCDEF+ArialMT"`).
    pub subset_tag: Option<String>,
    /// Font name with any `ABCDEF+` subset prefix stripped.
    pub stripped_name: String,
    pub subtype: PdfFontSubtype,
    pub is_type3: bool,
    pub embedded: bool,
    pub encoding: Option<String>,
    pub has_to_unicode: bool,
    pub is_symbol_or_dingbats: bool,
    pub is_latex_math: bool,
    pub embedded_metrics: Option<EmbeddedFontMetrics>,
}

/// PDF color space kinds observed in page resources, XObjects, or content streams.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PdfColorSpace {
    DeviceRGB,
    DeviceCMYK,
    DeviceGray,
    ICCBased {
        channels: u8,
        alternate: Option<String>,
    },
    CalRGB,
    CalGray,
    Lab,
    Separation(String),
    DeviceN,
    Indexed,
    Pattern,
    Other(String),
}

/// Extracted text run with accumulated 2D CTM effective point sizes and Unicode text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedTextRun {
    pub page_index: usize,
    pub text: String,
    pub font_postscript_name: Option<String>,
    /// Rotation-invariant effective minimum font size in points (`sigma_min` of CTM * text matrix).
    pub effective_size_pt: f64,
    /// Effective maximum font size in points (`sigma_max` of CTM * text matrix).
    pub max_scale_size_pt: f64,
    /// `sigma_max / sigma_min` (`> 1.02` indicates non-uniform squishing/stretching).
    pub anisotropy_ratio: f64,
    pub ctm: Matrix2D,
    pub bounds_mm: RectMm,
    pub is_type3: bool,
    pub notdef_count: usize,
    pub fill_rgba: Option<[u8; 4]>,
}

/// Extracted stroked vector path with accumulated 2D CTM effective stroke width.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedStroke {
    pub page_index: usize,
    pub local_width_pt: f64,
    /// Rotation-invariant effective stroke width in points (`local_width_pt * sigma_min`).
    pub effective_width_pt: f64,
    pub anisotropy_ratio: f64,
    pub ctm: Matrix2D,
    pub bounds_mm: RectMm,
    pub anchor_count: usize,
    pub is_closed: bool,
    pub dash_array_pt: Vec<f64>,
    pub stroke_rgba: Option<[u8; 4]>,
}

/// Extracted XObject raster image with raw pixel dimensions, CTM effective PPI, and `blake3` pixel hash.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedRasterImage {
    pub page_index: usize,
    pub raw_width_px: u32,
    pub raw_height_px: u32,
    pub channels: u8,
    pub is_stencil_mask: bool,
    /// Lowercase 64-hex-char `blake3` digest of the decoded raw image pixel samples.
    pub blake3_pixel_hash: String,
    /// Digest of the colour values written out as RGB, without any alpha channel. A greyscale
    /// image and the same image stored as RGB (R = G = B) share this digest, which is how a
    /// change of storage is told apart from a change of pixel values.
    #[serde(default)]
    pub blake3_rgb_hash: String,
    /// Minimum effective PPI at placed page size (`72.0 / sigma_max` where `sigma` is pt/px).
    pub effective_ppi_min: f64,
    /// Maximum effective PPI at placed page size (`72.0 / sigma_min`).
    pub effective_ppi_max: f64,
    pub effective_ppi_x: f64,
    pub effective_ppi_y: f64,
    pub ctm: Matrix2D,
    pub bounds_mm: RectMm,
}

/// A solid fill colour used by filled shapes on a page (bars, areas, markers, swatches),
/// with how many filled paths use it. Page-covering background fills are not recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedFillColor {
    pub page_index: usize,
    pub rgba: [u8; 4],
    pub path_count: usize,
}

/// Complete inspection report for a PDF or PDF-compatible `.ai` document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfInspectionReport {
    pub file_blake3: String,
    pub pdf_version: String,
    pub ai_compatibility: AiCompatibility,
    pub pages: Vec<PdfPageInfo>,
    pub fonts: Vec<PdfFontInfo>,
    pub has_type3_fonts: bool,
    pub has_unembedded_fonts: bool,
    pub color_spaces: Vec<PdfColorSpace>,
    pub texts: Vec<ExtractedTextRun>,
    pub strokes: Vec<ExtractedStroke>,
    pub rasters: Vec<ExtractedRasterImage>,
    /// Fill colours of filled shapes, one entry per page and colour.
    #[serde(default)]
    pub fill_colors: Vec<ExtractedFillColor>,
}

/// Detect whether raw bytes represent a plain PDF, a PDF-compatible `.ai` file, or a
/// private-only `.ai` file that lacks a PDF stream (`NeedsIllustratorOrVc`).
pub fn detect_ai_compatibility(bytes: &[u8]) -> AiCompatibility {
    let header_window = &bytes[..bytes.len().min(4096)];
    let has_pdf_magic = find_subslice(header_window, b"%PDF-").is_some();

    let has_ai_ps_markers = find_subslice(bytes, b"%AI9_PrivateDataBegin").is_some()
        || find_subslice(bytes, b"%AI11_PrivateDataBegin").is_some()
        || find_subslice(bytes, b"%AI12_CompressedData").is_some()
        || find_subslice(bytes, b"%AI5_FileFormat").is_some()
        || find_subslice(bytes, b"%AI8_CreatorVersion").is_some()
        || find_subslice(bytes, b"%%Creator: Adobe Illustrator").is_some()
        || find_subslice(bytes, b"AIPrivateData").is_some();

    if !has_pdf_magic {
        if has_ai_ps_markers || header_window.starts_with(b"%!PS-Adobe") {
            return AiCompatibility::NeedsIllustratorOrVc {
                reason: "Adobe Illustrator file was saved with 'Create PDF Compatible File' turned off (contains private Illustrator/PostScript data without a %PDF stream)".to_string(),
            };
        }
        return AiCompatibility::PlainPdf;
    }

    // If it has a `%PDF-` header, inspect `lopdf` structures for Illustrator `PieceInfo` / `AIPrivateData`.
    if let Ok(doc) = LopdfDoc::load_mem(bytes) {
        let (has_piece_info, private_stream_count, creator_version) = scan_lopdf_ai_private(&doc);
        if has_piece_info || private_stream_count > 0 || has_ai_ps_markers {
            return AiCompatibility::PdfCompatibleAi {
                has_piece_info,
                private_stream_count,
                creator_version,
            };
        }
    } else if has_ai_ps_markers {
        return AiCompatibility::NeedsIllustratorOrVc {
            reason:
                "Illustrator markers detected but PDF cross-reference/stream could not be parsed"
                    .to_string(),
        };
    }

    AiCompatibility::PlainPdf
}

/// Inspect a PDF or `.ai` file from disk.
pub fn inspect_pdf_file(path: impl AsRef<Path>) -> Result<PdfInspectionReport, PdfError> {
    let path_ref = path.as_ref();
    let bytes = std::fs::read(path_ref)?;
    let ext_is_ai = path_ref
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ai") || e.eq_ignore_ascii_case("ait"));

    if ext_is_ai && find_subslice(&bytes[..bytes.len().min(4096)], b"%PDF-").is_none() {
        return Err(PdfError::NeedsIllustratorOrVc {
            reason: format!(
                "`{}` is an `.ai` file without a PDF-compatible stream; open in Illustrator or VectorCraft",
                path_ref.display()
            ),
        });
    }
    inspect_pdf_bytes(&bytes)
}

/// Inspect raw PDF or `.ai` bytes in pure Rust (`lopdf` + `hayro-interpret` + `ttf-parser`).
pub fn inspect_pdf_bytes(bytes: &[u8]) -> Result<PdfInspectionReport, PdfError> {
    let ai_compatibility = detect_ai_compatibility(bytes);
    if let AiCompatibility::NeedsIllustratorOrVc { reason } = ai_compatibility {
        return Err(PdfError::NeedsIllustratorOrVc { reason });
    }

    if find_subslice(&bytes[..bytes.len().min(4096)], b"%PDF-").is_none() {
        return Err(PdfError::Syntax(
            "input does not start with a valid `%PDF-` header".to_string(),
        ));
    }

    let file_blake3 = blake3::hash(bytes).to_hex().to_string();
    let lopdf_doc = LopdfDoc::load_mem(bytes)?;
    let pdf_version = lopdf_doc.version.clone();

    let mut pages = Vec::new();
    let mut fonts_by_key: BTreeMap<String, PdfFontInfo> = BTreeMap::new();
    let mut color_spaces_set: BTreeSet<PdfColorSpace> = BTreeSet::new();

    let page_map = lopdf_doc.get_pages();
    let mut page_ids = Vec::with_capacity(page_map.len());
    for (idx, (&page_num, &page_id)) in page_map.iter().enumerate() {
        page_ids.push(page_id);
        let page_info = extract_page_info(&lopdf_doc, page_id, idx, page_num);
        pages.push(page_info);

        let mut visited_forms = BTreeSet::new();
        extract_page_resources_lopdf(
            &lopdf_doc,
            page_id,
            &mut fonts_by_key,
            &mut color_spaces_set,
            &mut visited_forms,
        );
        extract_content_stream_colorspaces(&lopdf_doc, page_id, &mut color_spaces_set);
    }

    // Also run hayro-interpret on every page to compute exact CTM-transformed text runs,
    // stroke widths, and placed XObject raster PPI + blake3 pixel hashes.
    let hayro_data: Arc<Vec<u8>> = Arc::new(bytes.to_vec());
    let hayro_pdf = Pdf::new(hayro_data)
        .map_err(|e| PdfError::Syntax(format!("hayro failed to parse PDF: {e:?}")))?;

    let mut texts = Vec::new();
    let mut strokes = Vec::new();
    let mut rasters = Vec::new();
    let mut fill_colors = Vec::new();

    let interpreter_settings = InterpreterSettings::default();
    let cache = InterpreterCache::new();

    for (page_idx, page) in hayro_pdf.pages().iter().enumerate() {
        let init_transform = page.initial_transform(true).to_kurbo();
        let (render_w, render_h) = page.render_dimensions();
        let viewport = Rect::new(0.0, 0.0, f64::from(render_w), f64::from(render_h));

        let mut ctx = Context::new(
            init_transform,
            viewport,
            &cache,
            page.xref(),
            interpreter_settings.clone(),
        );

        let mut device = InspectorDevice::new(page_idx, &fonts_by_key);
        device.page_area_pt2 = viewport.area();
        interpret_page(page, &mut ctx, &mut device);

        if let Some(&page_id) = page_ids.get(page_idx) {
            let text_ops = extract_page_text_ops(&lopdf_doc, page_id);
            backfill_text_run_fonts(
                &mut device.texts,
                &device.run_glyph_counts,
                &device.run_raw_char_codes,
                &text_ops,
                &fonts_by_key,
            );
        }

        texts.extend(device.texts);
        strokes.extend(device.strokes);
        rasters.extend(device.rasters);
        fill_colors.extend(device.fill_counts.into_iter().map(|(rgba, path_count)| {
            ExtractedFillColor {
                page_index: page_idx,
                rgba,
                path_count,
            }
        }));
    }

    let fonts: Vec<PdfFontInfo> = fonts_by_key.into_values().collect();
    let has_type3_fonts = fonts.iter().any(|f| f.is_type3) || texts.iter().any(|t| t.is_type3);
    let has_unembedded_fonts = fonts.iter().any(|f| !f.embedded);
    let color_spaces: Vec<PdfColorSpace> = color_spaces_set.into_iter().collect();

    Ok(PdfInspectionReport {
        file_blake3,
        pdf_version,
        ai_compatibility,
        pages,
        fonts,
        has_type3_fonts,
        has_unembedded_fonts,
        color_spaces,
        texts,
        strokes,
        rasters,
        fill_colors,
    })
}

/// Strip a 6-character uppercase ASCII subset tag (`ABCDEF+ArialMT` -> `(Some("ABCDEF"), "ArialMT")`).
pub fn split_subset_font_name(raw_name: &str) -> (Option<String>, String) {
    let trimmed = raw_name.strip_prefix('/').unwrap_or(raw_name);
    if let Some((prefix, rest)) = trimmed.split_once('+')
        && prefix.len() == 6
        && prefix.bytes().all(|b| b.is_ascii_uppercase())
        && !rest.is_empty()
    {
        return (Some(prefix.to_string()), rest.to_string());
    }
    (None, trimmed.to_string())
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn scan_lopdf_ai_private(doc: &LopdfDoc) -> (bool, usize, Option<String>) {
    let mut has_piece_info = false;
    let mut private_stream_count = 0usize;
    let mut creator_version = None;

    for object in doc.objects.values() {
        match object {
            Object::Dictionary(dict) => {
                check_dict_for_ai(
                    dict,
                    doc,
                    &mut has_piece_info,
                    &mut private_stream_count,
                    &mut creator_version,
                );
            }
            Object::Stream(stream) => {
                check_dict_for_ai(
                    &stream.dict,
                    doc,
                    &mut has_piece_info,
                    &mut private_stream_count,
                    &mut creator_version,
                );
                if let Ok(decoded) = stream.decompressed_content() {
                    if find_subslice(&decoded, b"%AI9_PrivateDataBegin").is_some()
                        || find_subslice(&decoded, b"%AI11_PrivateDataBegin").is_some()
                        || find_subslice(&decoded, b"%AI5_BeginLayer").is_some()
                    {
                        private_stream_count += 1;
                    }
                } else if find_subslice(&stream.content, b"AIPrivateData").is_some()
                    || find_subslice(&stream.content, b"%AI9_PrivateDataBegin").is_some()
                {
                    private_stream_count += 1;
                }
            }
            _ => {}
        }
    }

    (has_piece_info, private_stream_count, creator_version)
}

fn check_dict_for_ai(
    dict: &Dictionary,
    doc: &LopdfDoc,
    has_piece_info: &mut bool,
    private_stream_count: &mut usize,
    creator_version: &mut Option<String>,
) {
    if let Ok(piece_obj) = dict.get(b"PieceInfo")
        && let Some(piece_dict) = resolve_dict(doc, piece_obj)
        && piece_dict.has(b"Illustrator")
    {
        *has_piece_info = true;
        if let Ok(ill_obj) = piece_dict.get(b"Illustrator")
            && let Some(ill_dict) = resolve_dict(doc, ill_obj)
            && let Ok(priv_obj) = ill_dict.get(b"Private")
            && let Some(priv_dict) = resolve_dict(doc, priv_obj)
        {
            for (k, _) in priv_dict.iter() {
                if k.starts_with(b"AIPrivateData") || k.starts_with(b"AIPDFPrivateData") {
                    *private_stream_count += 1;
                }
            }
            if creator_version.is_none()
                && let Ok(ver_obj) = priv_dict.get(b"CreatorVersion")
            {
                *creator_version = object_as_f64(doc, ver_obj).map(|v| format!("{v}"));
            }
        }
    }

    for (k, _) in dict.iter() {
        if k.starts_with(b"AIPrivateData") || k.starts_with(b"AIPDFPrivateData") {
            *private_stream_count += 1;
        }
    }
}

fn resolve_object<'a>(doc: &'a LopdfDoc, obj: &'a Object) -> Option<&'a Object> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn resolve_dict<'a>(doc: &'a LopdfDoc, obj: &'a Object) -> Option<&'a Dictionary> {
    match resolve_object(doc, obj)? {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn object_as_f64(doc: &LopdfDoc, obj: &Object) -> Option<f64> {
    match resolve_object(doc, obj)? {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(f64::from(*r)),
        _ => None,
    }
}

fn object_as_name_str(doc: &LopdfDoc, obj: &Object) -> Option<String> {
    match resolve_object(doc, obj)? {
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        Object::String(s, _) => Some(String::from_utf8_lossy(s).into_owned()),
        _ => None,
    }
}

fn dict_box_or_inherited(doc: &LopdfDoc, page_id: ObjectId, key: &[u8]) -> Option<[f64; 4]> {
    let mut current = Some(page_id);
    let mut hops = 0usize;
    while let Some(id) = current {
        if hops > 32 {
            break;
        }
        hops += 1;
        let Ok(obj) = doc.get_object(id) else { break };
        let Some(dict) = obj.as_dict().ok() else {
            break;
        };
        if let Ok(box_obj) = dict.get(key)
            && let Some(Object::Array(arr)) = resolve_object(doc, box_obj)
            && arr.len() >= 4
        {
            let v0 = object_as_f64(doc, &arr[0])?;
            let v1 = object_as_f64(doc, &arr[1])?;
            let v2 = object_as_f64(doc, &arr[2])?;
            let v3 = object_as_f64(doc, &arr[3])?;
            return Some([v0, v1, v2, v3]);
        }
        current = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    None
}

fn dict_int_or_inherited(doc: &LopdfDoc, page_id: ObjectId, key: &[u8]) -> Option<i32> {
    let mut current = Some(page_id);
    let mut hops = 0usize;
    while let Some(id) = current {
        if hops > 32 {
            break;
        }
        hops += 1;
        let Ok(obj) = doc.get_object(id) else { break };
        let Some(dict) = obj.as_dict().ok() else {
            break;
        };
        if let Ok(val) = dict.get(key)
            && let Some(n) = object_as_f64(doc, val)
        {
            return Some(n as i32);
        }
        current = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    None
}

fn extract_page_info(
    doc: &LopdfDoc,
    page_id: ObjectId,
    page_index: usize,
    page_num: u32,
) -> PdfPageInfo {
    let media_pt =
        dict_box_or_inherited(doc, page_id, b"MediaBox").unwrap_or([0.0, 0.0, 595.28, 841.89]);
    let crop_pt = dict_box_or_inherited(doc, page_id, b"CropBox").unwrap_or(media_pt);
    let trim_pt = dict_box_or_inherited(doc, page_id, b"TrimBox");
    let art_pt = dict_box_or_inherited(doc, page_id, b"ArtBox");
    let bleed_pt = dict_box_or_inherited(doc, page_id, b"BleedBox");
    let rotation_deg = dict_int_or_inherited(doc, page_id, b"Rotate")
        .unwrap_or(0)
        .rem_euclid(360);

    let user_unit = doc
        .get_object(page_id)
        .ok()
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"UserUnit").ok())
        .and_then(|u| object_as_f64(doc, u))
        .filter(|&u| u.is_finite() && u > 0.0)
        .unwrap_or(1.0);

    let media_box_mm = RectMm::from_pdf_box(media_pt, media_pt, user_unit);
    let crop_box_mm = RectMm::from_pdf_box(crop_pt, media_pt, user_unit);
    let trim_box_mm = trim_pt.map(|b| RectMm::from_pdf_box(b, media_pt, user_unit));
    let art_box_mm = art_pt.map(|b| RectMm::from_pdf_box(b, media_pt, user_unit));
    let bleed_box_mm = bleed_pt.map(|b| RectMm::from_pdf_box(b, media_pt, user_unit));

    PdfPageInfo {
        page_index,
        label: format!("Page {page_num}"),
        media_box_mm,
        crop_box_mm,
        trim_box_mm,
        art_box_mm,
        bleed_box_mm,
        rotation_deg,
        user_unit,
    }
}

fn find_page_resources_dict(doc: &LopdfDoc, page_id: ObjectId) -> Option<&Dictionary> {
    let mut current = Some(page_id);
    let mut hops = 0usize;
    while let Some(id) = current {
        if hops > 32 {
            break;
        }
        hops += 1;
        let Ok(obj) = doc.get_object(id) else { break };
        let Some(dict) = obj.as_dict().ok() else {
            break;
        };
        if let Ok(res_obj) = dict.get(b"Resources")
            && let Some(res_dict) = resolve_dict(doc, res_obj)
        {
            return Some(res_dict);
        }
        current = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    None
}

fn extract_page_resources_lopdf(
    doc: &LopdfDoc,
    page_id: ObjectId,
    fonts: &mut BTreeMap<String, PdfFontInfo>,
    color_spaces: &mut BTreeSet<PdfColorSpace>,
    visited_forms: &mut BTreeSet<ObjectId>,
) {
    if let Some(res_dict) = find_page_resources_dict(doc, page_id) {
        extract_resources_dict(doc, res_dict, fonts, color_spaces, visited_forms);
    }
}

fn extract_resources_dict(
    doc: &LopdfDoc,
    res_dict: &Dictionary,
    fonts: &mut BTreeMap<String, PdfFontInfo>,
    color_spaces: &mut BTreeSet<PdfColorSpace>,
    visited_forms: &mut BTreeSet<ObjectId>,
) {
    // 1. Fonts
    if let Ok(font_obj) = res_dict.get(b"Font")
        && let Some(font_map) = resolve_dict(doc, font_obj)
    {
        for (res_key, font_val) in font_map.iter() {
            let res_name = String::from_utf8_lossy(res_key).into_owned();
            if let Some(font_dict) = resolve_dict(doc, font_val) {
                let info = parse_font_dict(doc, &res_name, font_dict);
                let dedup_key = format!("{}::{}", info.base_font, info.subtype as u8);
                fonts.entry(dedup_key).or_insert(info);

                // Type 3 fonts can carry their own `/Resources` inside charprocs
                if let Ok(t3_res) = font_dict.get(b"Resources")
                    && let Some(t3_res_dict) = resolve_dict(doc, t3_res)
                {
                    extract_resources_dict(doc, t3_res_dict, fonts, color_spaces, visited_forms);
                }
            }
        }
    }

    // 2. Explicit `/ColorSpace` entries
    if let Ok(cs_obj) = res_dict.get(b"ColorSpace")
        && let Some(cs_map) = resolve_dict(doc, cs_obj)
    {
        for (_, cs_val) in cs_map.iter() {
            if let Some(cs) = parse_color_space_obj(doc, cs_val) {
                color_spaces.insert(cs);
            }
        }
    }

    // 3. `/XObject` (Image color spaces + nested Form XObject resources)
    if let Ok(xobj_entry) = res_dict.get(b"XObject")
        && let Some(xobj_map) = resolve_dict(doc, xobj_entry)
    {
        for (_, xval) in xobj_map.iter() {
            let ref_id = xval.as_reference().ok();
            let Some(xdict) = resolve_dict(doc, xval) else {
                continue;
            };
            let subtype = xdict
                .get(b"Subtype")
                .ok()
                .and_then(|s| object_as_name_str(doc, s));
            match subtype.as_deref() {
                Some("Image") => {
                    if let Ok(cs_val) = xdict.get(b"ColorSpace")
                        && let Some(cs) = parse_color_space_obj(doc, cs_val)
                    {
                        color_spaces.insert(cs);
                    }
                }
                Some("Form") => {
                    if let Some(id) = ref_id
                        && !visited_forms.insert(id)
                    {
                        continue;
                    }
                    if let Ok(form_res) = xdict.get(b"Resources")
                        && let Some(form_res_dict) = resolve_dict(doc, form_res)
                    {
                        extract_resources_dict(
                            doc,
                            form_res_dict,
                            fonts,
                            color_spaces,
                            visited_forms,
                        );
                    }
                    if let Ok(group_obj) = xdict.get(b"Group")
                        && let Some(group_dict) = resolve_dict(doc, group_obj)
                        && let Ok(cs_val) = group_dict.get(b"CS")
                        && let Some(cs) = parse_color_space_obj(doc, cs_val)
                    {
                        color_spaces.insert(cs);
                    }
                }
                _ => {}
            }
        }
    }
}

fn extract_content_stream_colorspaces(
    doc: &LopdfDoc,
    page_id: ObjectId,
    color_spaces: &mut BTreeSet<PdfColorSpace>,
) {
    if let Ok(bytes) = doc.get_page_content(page_id)
        && let Ok(content) = lopdf::content::Content::decode(&bytes)
    {
        for op in &content.operations {
            match op.operator.as_str() {
                "rg" | "RG" => {
                    color_spaces.insert(PdfColorSpace::DeviceRGB);
                }
                "k" | "K" => {
                    color_spaces.insert(PdfColorSpace::DeviceCMYK);
                }
                "g" | "G" => {
                    color_spaces.insert(PdfColorSpace::DeviceGray);
                }
                "cs" | "CS" => {
                    if let Some(first) = op.operands.first()
                        && let Some(cs) = parse_color_space_obj(doc, first)
                    {
                        color_spaces.insert(cs);
                    }
                }
                _ => {}
            }
        }
    }
}

fn parse_color_space_obj(doc: &LopdfDoc, obj: &Object) -> Option<PdfColorSpace> {
    let resolved = resolve_object(doc, obj)?;
    match resolved {
        Object::Name(n) => Some(classify_color_space_name(&String::from_utf8_lossy(n))),
        Object::Array(arr) => {
            let head = arr.first()?;
            let name = object_as_name_str(doc, head)?;
            match name.as_str() {
                "ICCBased" => {
                    let stream_dict = arr.get(1).and_then(|o| resolve_dict(doc, o));
                    let channels = stream_dict
                        .and_then(|d| d.get(b"N").ok())
                        .and_then(|n| object_as_f64(doc, n))
                        .map(|n| n as u8)
                        .unwrap_or(0);
                    let alternate = stream_dict
                        .and_then(|d| d.get(b"Alternate").ok())
                        .and_then(|a| object_as_name_str(doc, a));
                    Some(PdfColorSpace::ICCBased {
                        channels,
                        alternate,
                    })
                }
                "Separation" => {
                    let spot = arr
                        .get(1)
                        .and_then(|o| object_as_name_str(doc, o))
                        .unwrap_or_else(|| "Unknown".to_string());
                    Some(PdfColorSpace::Separation(spot))
                }
                "DeviceN" => Some(PdfColorSpace::DeviceN),
                "Indexed" => Some(PdfColorSpace::Indexed),
                "Pattern" => Some(PdfColorSpace::Pattern),
                "CalRGB" => Some(PdfColorSpace::CalRGB),
                "CalGray" => Some(PdfColorSpace::CalGray),
                "Lab" => Some(PdfColorSpace::Lab),
                other => Some(classify_color_space_name(other)),
            }
        }
        _ => None,
    }
}

fn classify_color_space_name(name: &str) -> PdfColorSpace {
    match name {
        "DeviceRGB" | "RGB" => PdfColorSpace::DeviceRGB,
        "DeviceCMYK" | "CMYK" => PdfColorSpace::DeviceCMYK,
        "DeviceGray" | "G" => PdfColorSpace::DeviceGray,
        "CalRGB" => PdfColorSpace::CalRGB,
        "CalGray" => PdfColorSpace::CalGray,
        "Lab" => PdfColorSpace::Lab,
        "Pattern" => PdfColorSpace::Pattern,
        other => PdfColorSpace::Other(other.to_string()),
    }
}

fn parse_font_dict(doc: &LopdfDoc, res_name: &str, font_dict: &Dictionary) -> PdfFontInfo {
    let subtype_str = font_dict
        .get(b"Subtype")
        .ok()
        .and_then(|s| object_as_name_str(doc, s))
        .unwrap_or_default();
    let subtype = match subtype_str.as_str() {
        "Type0" => PdfFontSubtype::Type0,
        "Type1" => PdfFontSubtype::Type1,
        "MMType1" => PdfFontSubtype::MMType1,
        "TrueType" => PdfFontSubtype::TrueType,
        "Type3" => PdfFontSubtype::Type3,
        "CIDFontType0" => PdfFontSubtype::CidFontType0,
        "CIDFontType2" => PdfFontSubtype::CidFontType2,
        _ => PdfFontSubtype::Unknown,
    };
    let is_type3 = subtype == PdfFontSubtype::Type3;

    let raw_base_font = font_dict
        .get(b"BaseFont")
        .ok()
        .and_then(|b| object_as_name_str(doc, b))
        .or_else(|| {
            font_dict
                .get(b"Name")
                .ok()
                .and_then(|b| object_as_name_str(doc, b))
        })
        .unwrap_or_else(|| {
            if is_type3 {
                format!("Type3-{res_name}")
            } else {
                res_name.to_string()
            }
        });

    let (subset_tag, stripped_name) = split_subset_font_name(&raw_base_font);

    let encoding =
        font_dict
            .get(b"Encoding")
            .ok()
            .and_then(|enc| match resolve_object(doc, enc)? {
                Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
                Object::Dictionary(d) => d
                    .get(b"BaseEncoding")
                    .ok()
                    .and_then(|b| object_as_name_str(doc, b))
                    .or_else(|| Some("CustomEncodingDict".to_string())),
                _ => None,
            });

    let has_to_unicode = font_dict.has(b"ToUnicode");

    let (mut embedded, mut embedded_metrics) = inspect_font_descriptor(doc, font_dict);

    // For Type0 composite fonts, inspect `/DescendantFonts` array for embedded CIDFont program.
    if subtype == PdfFontSubtype::Type0
        && let Ok(desc_obj) = font_dict.get(b"DescendantFonts")
        && let Some(Object::Array(arr)) = resolve_object(doc, desc_obj)
    {
        for item in arr {
            if let Some(cid_dict) = resolve_dict(doc, item) {
                let (cid_emb, cid_metrics) = inspect_font_descriptor(doc, cid_dict);
                if cid_emb {
                    embedded = true;
                }
                if embedded_metrics.is_none() {
                    embedded_metrics = cid_metrics;
                }
            }
        }
    }

    // Type 3 fonts define glyph procedures inline in `/CharProcs`, so they don't lack an external font file,
    // though journals explicitly disallow them (`no_type3_fonts`).
    if is_type3 && font_dict.has(b"CharProcs") {
        embedded = true;
    }

    let lower = stripped_name.to_ascii_lowercase();
    let is_symbol_or_dingbats = lower == "symbol"
        || lower == "zapfdingbats"
        || lower.contains("symbolmt")
        || lower.contains("dingbats");
    let is_latex_math = lower.starts_with("cmmi")
        || lower.starts_with("cmsy")
        || lower.starts_with("cmex")
        || lower.starts_with("cmr")
        || lower.starts_with("msam")
        || lower.starts_with("msbm");

    PdfFontInfo {
        resource_name: res_name.to_string(),
        base_font: raw_base_font,
        subset_tag,
        stripped_name,
        subtype,
        is_type3,
        embedded,
        encoding,
        has_to_unicode,
        is_symbol_or_dingbats,
        is_latex_math,
        embedded_metrics,
    }
}

fn inspect_font_descriptor(
    doc: &LopdfDoc,
    font_dict: &Dictionary,
) -> (bool, Option<EmbeddedFontMetrics>) {
    let Ok(fd_obj) = font_dict.get(b"FontDescriptor") else {
        return (false, None);
    };
    let Some(fd_dict) = resolve_dict(doc, fd_obj) else {
        return (false, None);
    };

    for key in [
        b"FontFile2".as_slice(),
        b"FontFile3".as_slice(),
        b"FontFile".as_slice(),
    ] {
        if let Ok(ff_obj) = fd_dict.get(key)
            && let Some(Object::Stream(stream)) = resolve_object(doc, ff_obj)
        {
            let raw_bytes = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            let metrics = parse_ttf_face_metrics(&raw_bytes);
            return (true, metrics);
        }
    }

    (false, None)
}

fn parse_ttf_face_metrics(font_bytes: &[u8]) -> Option<EmbeddedFontMetrics> {
    let face = ttf_parser::Face::parse(font_bytes, 0).ok()?;
    let family_name = face
        .names()
        .into_iter()
        .find(|n| n.name_id == ttf_parser::name_id::FAMILY)
        .and_then(|n| n.to_string());
    let postscript_name = face
        .names()
        .into_iter()
        .find(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
        .and_then(|n| n.to_string());

    Some(EmbeddedFontMetrics {
        family_name,
        postscript_name,
        units_per_em: face.units_per_em(),
        number_of_glyphs: face.number_of_glyphs(),
        weight: face.weight().to_number(),
        is_italic: face.is_italic(),
    })
}

struct ContentStreamTextOp {
    base_font: Option<String>,
    segment_count: usize,
    total_bytes: usize,
}

fn populate_font_res_map(
    doc: &LopdfDoc,
    res_dict: &Dictionary,
    out: &mut BTreeMap<String, String>,
) {
    if let Ok(font_obj) = res_dict.get(b"Font")
        && let Some(font_map) = resolve_dict(doc, font_obj)
    {
        for (res_key, font_val) in font_map.iter() {
            let res_name = String::from_utf8_lossy(res_key).into_owned();
            if let Some(font_dict) = resolve_dict(doc, font_val) {
                let info = parse_font_dict(doc, &res_name, font_dict);
                out.insert(res_name, info.base_font);
            }
        }
    }
}

fn extract_page_text_ops(doc: &LopdfDoc, page_id: ObjectId) -> Vec<ContentStreamTextOp> {
    let res_dict = find_page_resources_dict(doc, page_id);
    let mut font_res_map = BTreeMap::new();
    if let Some(rd) = res_dict {
        populate_font_res_map(doc, rd, &mut font_res_map);
    }

    let mut ops = Vec::new();
    let Ok(bytes) = doc.get_page_content(page_id) else {
        return ops;
    };
    let Ok(content) = lopdf::content::Content::decode(&bytes) else {
        return ops;
    };

    let mut active_font: Option<String> = None;
    let mut font_stack: Vec<Option<String>> = Vec::new();
    let mut active_forms: BTreeSet<ObjectId> = BTreeSet::new();

    collect_stream_text_ops(
        doc,
        &content.operations,
        res_dict,
        &font_res_map,
        &mut active_font,
        &mut font_stack,
        &mut active_forms,
        &mut ops,
    );
    ops
}

#[allow(clippy::too_many_arguments)]
fn collect_stream_text_ops(
    doc: &LopdfDoc,
    operations: &[lopdf::content::Operation],
    res_dict: Option<&Dictionary>,
    font_res_map: &BTreeMap<String, String>,
    active_font: &mut Option<String>,
    font_stack: &mut Vec<Option<String>>,
    active_forms: &mut BTreeSet<ObjectId>,
    ops: &mut Vec<ContentStreamTextOp>,
) {
    for op in operations {
        match op.operator.as_str() {
            "q" => {
                font_stack.push(active_font.clone());
            }
            "Q" => {
                if let Some(prev) = font_stack.pop() {
                    *active_font = prev;
                }
            }
            "Tf" => {
                if let Some(first) = op.operands.first()
                    && let Some(res_key) = object_as_name_str(doc, first)
                {
                    let resolved = font_res_map.get(&res_key).cloned().unwrap_or(res_key);
                    *active_font = Some(resolved);
                }
            }
            "Tj" | "'" => {
                if let Some(Object::String(bytes, _)) =
                    op.operands.first().and_then(|o| resolve_object(doc, o))
                    && !bytes.is_empty()
                {
                    ops.push(ContentStreamTextOp {
                        base_font: active_font.clone(),
                        segment_count: 1,
                        total_bytes: bytes.len(),
                    });
                }
            }
            "\"" => {
                if let Some(Object::String(bytes, _)) =
                    op.operands.get(2).and_then(|o| resolve_object(doc, o))
                    && !bytes.is_empty()
                {
                    ops.push(ContentStreamTextOp {
                        base_font: active_font.clone(),
                        segment_count: 1,
                        total_bytes: bytes.len(),
                    });
                }
            }
            "TJ" => {
                if let Some(Object::Array(arr)) =
                    op.operands.first().and_then(|o| resolve_object(doc, o))
                {
                    let mut segs = 0usize;
                    let mut total_bytes = 0usize;
                    for item in arr {
                        if let Some(Object::String(bytes, _)) = resolve_object(doc, item)
                            && !bytes.is_empty()
                        {
                            segs += 1;
                            total_bytes += bytes.len();
                        }
                    }
                    if segs > 0 {
                        ops.push(ContentStreamTextOp {
                            base_font: active_font.clone(),
                            segment_count: segs,
                            total_bytes,
                        });
                    }
                }
            }
            "Do" => {
                if let Some(first) = op.operands.first()
                    && let Some(xname) = object_as_name_str(doc, first)
                    && let Some(rd) = res_dict
                    && let Ok(xobj_entry) = rd.get(b"XObject")
                    && let Some(xobj_map) = resolve_dict(doc, xobj_entry)
                    && let Ok(xval) = xobj_map.get(xname.as_bytes())
                {
                    let ref_id = xval.as_reference().ok();
                    if let Some(Object::Stream(stream)) = resolve_object(doc, xval) {
                        let is_form = stream
                            .dict
                            .get(b"Subtype")
                            .ok()
                            .and_then(|s| object_as_name_str(doc, s))
                            .as_deref()
                            == Some("Form");
                        let can_enter = ref_id.is_none_or(|id| active_forms.insert(id));
                        if is_form && can_enter {
                            let form_res = stream
                                .dict
                                .get(b"Resources")
                                .ok()
                                .and_then(|r| resolve_dict(doc, r))
                                .or(res_dict);
                            let mut child_fonts = font_res_map.clone();
                            if let Some(fr) = form_res {
                                populate_font_res_map(doc, fr, &mut child_fonts);
                            }
                            let raw_form_bytes = stream
                                .decompressed_content()
                                .unwrap_or_else(|_| stream.content.clone());
                            if let Ok(form_content) =
                                lopdf::content::Content::decode(&raw_form_bytes)
                            {
                                let saved_font = active_font.clone();
                                let saved_depth = font_stack.len();
                                collect_stream_text_ops(
                                    doc,
                                    &form_content.operations,
                                    form_res,
                                    &child_fonts,
                                    active_font,
                                    font_stack,
                                    active_forms,
                                    ops,
                                );
                                font_stack.truncate(saved_depth);
                                *active_font = saved_font;
                            }
                            if let Some(id) = ref_id {
                                active_forms.remove(&id);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn backfill_text_run_fonts(
    runs: &mut [ExtractedTextRun],
    run_glyph_counts: &[usize],
    run_raw_char_codes: &[Vec<u32>],
    ops: &[ContentStreamTextOp],
    fonts_by_key: &BTreeMap<String, PdfFontInfo>,
) {
    let mut op_idx = 0usize;
    let mut rem_segs = 0usize;
    for ((run, &glyph_count), raw_codes) in runs
        .iter_mut()
        .zip(run_glyph_counts.iter())
        .zip(run_raw_char_codes.iter())
    {
        let Some(op) = ops.get(op_idx) else {
            break;
        };
        if let Some(ref bf) = op.base_font {
            match run.font_postscript_name.as_deref() {
                None => {
                    run.font_postscript_name = Some(bf.clone());
                }
                Some(existing)
                    if !existing.contains('+') && bf.contains('+') && bf.ends_with(existing) =>
                {
                    run.font_postscript_name = Some(bf.clone());
                }
                _ => {}
            }
        }
        // For single-byte Adobe `Symbol` / `ZapfDingbats` fonts without an explicit `/ToUnicode`
        // CMap, `hayro-font`'s built-in Standard-14 Adobe Glyph List maps `0x6D` (`mu`) to
        // `U+00B5` (Latin-1 MICRO SIGN `<= 0xFF`) and `0xB4` (`multiply`) to `U+00D7`, which
        // collides with single-byte `AdobeSymbol` indices when `figmend_model::transcode_to_unicode`
        // converts `AdobeSymbol` runs (`0xB5` in Symbol is `∝`!). Preserve the exact raw character
        // codes (`"10 mM"`) so `FontEncodingClass::AdobeSymbol` / `ZapfDingbats` transcodes losslessly.
        if let Some(ps_name) = run.font_postscript_name.as_deref() {
            let matched = fonts_by_key.values().find(|f| {
                f.base_font.eq_ignore_ascii_case(ps_name)
                    || f.stripped_name.eq_ignore_ascii_case(ps_name)
            });
            let is_raw_symbol_encoding =
                matched.is_some_and(|f| f.is_symbol_or_dingbats && !f.has_to_unicode);
            if is_raw_symbol_encoding && !raw_codes.is_empty() {
                let raw_text: String = raw_codes
                    .iter()
                    .filter_map(|&c| {
                        char::from_u32(c)
                            .filter(|ch| !ch.is_control() || matches!(ch, '\t' | '\n' | '\r'))
                    })
                    .collect();
                if !raw_text.is_empty() {
                    run.text = raw_text;
                }
            }
        }
        if rem_segs == 0 {
            if op.segment_count <= 1
                || glyph_count >= op.total_bytes
                || (glyph_count * 2 == op.total_bytes && op.segment_count > 1 && glyph_count > 1)
            {
                op_idx += 1;
            } else {
                rem_segs = op.segment_count - 1;
            }
        } else {
            rem_segs -= 1;
            if rem_segs == 0 {
                op_idx += 1;
            }
        }
    }
}

/// Custom `hayro_interpret::Device` that captures accumulated 2D CTM text runs, stroked paths,
/// and XObject raster images with exact geometry and `blake3` raw pixel hashes.
struct InspectorDevice<'f> {
    page_index: usize,
    _fonts: &'f BTreeMap<String, PdfFontInfo>,
    in_type3_depth: u32,
    texts: Vec<ExtractedTextRun>,
    run_glyph_counts: Vec<usize>,
    run_raw_char_codes: Vec<Vec<u32>>,
    strokes: Vec<ExtractedStroke>,
    rasters: Vec<ExtractedRasterImage>,
    /// Solid fill colours of filled paths on this page, with use counts.
    fill_counts: BTreeMap<[u8; 4], usize>,
    /// Page area in pt², used to leave out page-covering background fills.
    page_area_pt2: f64,
}

impl<'f> InspectorDevice<'f> {
    fn new(page_index: usize, fonts: &'f BTreeMap<String, PdfFontInfo>) -> Self {
        Self {
            page_index,
            _fonts: fonts,
            in_type3_depth: 0,
            texts: Vec::new(),
            run_glyph_counts: Vec::new(),
            run_raw_char_codes: Vec::new(),
            strokes: Vec::new(),
            rasters: Vec::new(),
            fill_counts: BTreeMap::new(),
            page_area_pt2: 0.0,
        }
    }

    fn paint_rgba(paint: &Paint<'_>) -> Option<[u8; 4]> {
        match paint {
            Paint::Color(c) => Some(c.to_rgba().to_rgba8()),
            Paint::Pattern(_) => None,
        }
    }
}

impl<'a> Device<'a> for InspectorDevice<'_> {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if self.in_type3_depth > 0 {
            return;
        }
        // Filled shapes carry data colours too (bars, areas, markers). Record the colour; a
        // fill covering the page is a background, not data.
        if matches!(draw_mode, DrawMode::Fill(_))
            && let Some(rgba) = Self::paint_rgba(&props.paint)
            && rgba[3] > 0
        {
            let area = (props.transform * path.clone()).bounding_box().area();
            let is_background = self.page_area_pt2 > 0.0 && area >= 0.9 * self.page_area_pt2;
            if area > 0.0 && !is_background {
                *self.fill_counts.entry(rgba).or_insert(0) += 1;
            }
        }
        let stroke_props = match draw_mode {
            DrawMode::Stroke(sp) | DrawMode::FillAndStroke(_, sp) => sp,
            DrawMode::Fill(_) | DrawMode::Invisible => return,
        };

        let ctm = Matrix2D::from_kurbo(props.transform);
        let (sigma_min, _) = ctm.singular_values();
        let local_width_pt = f64::from(stroke_props.line_width);
        let effective_width_pt = local_width_pt * sigma_min;

        let mut anchor_count = 0usize;
        let mut is_closed = false;
        for el in path.elements() {
            match el {
                hayro::kurbo::PathEl::MoveTo(_)
                | hayro::kurbo::PathEl::LineTo(_)
                | hayro::kurbo::PathEl::QuadTo(_, _)
                | hayro::kurbo::PathEl::CurveTo(_, _, _) => {
                    anchor_count += 1;
                }
                hayro::kurbo::PathEl::ClosePath => {
                    is_closed = true;
                }
            }
        }
        if anchor_count == 0 {
            return;
        }

        let transformed = props.transform * path.clone();
        let bbox = transformed.bounding_box();
        let bounds_mm = RectMm::from_top_left_pt_rect(bbox);

        let dash_array_pt = stroke_props
            .dash_array
            .iter()
            .map(|&d| f64::from(d) * sigma_min)
            .collect();

        self.strokes.push(ExtractedStroke {
            page_index: self.page_index,
            local_width_pt,
            effective_width_pt,
            anisotropy_ratio: ctm.anisotropy_ratio(),
            ctm,
            bounds_mm,
            anchor_count,
            is_closed,
            dash_array_pt,
            stroke_rgba: Self::paint_rgba(&props.paint),
        });
    }

    fn push_clip_path(&mut self, _clip_path: &ClipPath) {}

    fn push_transparency_group(
        &mut self,
        _opacity: f32,
        _mask: Option<SoftMask<'a>>,
        _blend_mode: BlendMode,
    ) {
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        _draw_mode: &DrawMode,
    ) {
        if self.in_type3_depth > 0 {
            return;
        }
        let glyphs = glyph_run.glyphs();
        if glyphs.is_empty() {
            return;
        }

        let mut text = String::new();
        let mut raw_codes = Vec::with_capacity(glyphs.len());
        let mut is_type3 = false;
        let mut notdef_count = 0usize;
        let mut font_ps_name: Option<String> = None;
        let mut union_bbox: Option<Rect> = None;

        // First glyph gives the text+CTM transform in page points (glyph.transform() includes 1/1000 upem).
        let first_em_affine = props.transform * glyphs[0].transform() * Affine::scale(1000.0);
        let run_ctm = Matrix2D::from_kurbo(first_em_affine);
        let (effective_size_pt, max_scale_size_pt) = run_ctm.singular_values();
        let anisotropy_ratio = run_ctm.anisotropy_ratio();

        for g in glyphs {
            match &**g {
                Glyph::Outline(og) => {
                    raw_codes.push(og.char_code());
                    if og.glyph_id() == GlyphId::NOTDEF {
                        notdef_count += 1;
                    }
                    if font_ps_name.is_none()
                        && let Some(fd) = og.font_data()
                    {
                        font_ps_name = fd.postscript_name;
                    }
                    if let Some(bf) = og.as_unicode() {
                        match bf {
                            BfString::Char(ch) => text.push(ch),
                            BfString::String(s) => text.push_str(&s),
                        }
                    } else if let Some(ch) = char::from_u32(og.char_code())
                        && !ch.is_control()
                    {
                        text.push(ch);
                    }
                    let g_path = (props.transform * g.transform()) * og.outline();
                    let g_box = g_path.bounding_box();
                    if g_box.width() > 0.0 || g_box.height() > 0.0 {
                        union_bbox = Some(match union_bbox {
                            Some(acc) => acc.union(g_box),
                            None => g_box,
                        });
                    }
                }
                Glyph::Type3(t3) => {
                    raw_codes.push(t3.char_code());
                    is_type3 = true;
                    if let Some(bf) = t3.as_unicode() {
                        match bf {
                            BfString::Char(ch) => text.push(ch),
                            BfString::String(s) => text.push_str(&s),
                        }
                    } else if let Some(ch) = char::from_u32(t3.char_code())
                        && ch.is_ascii_graphic()
                    {
                        text.push(ch);
                    }
                    // Interpret Type3 glyph solely to get any nested rasters if needed, suppressing stroke pollution.
                    self.in_type3_depth += 1;
                    t3.interpret(self, props.transform, g.transform(), &props.paint);
                    self.in_type3_depth -= 1;
                }
            }

            if union_bbox.is_none() {
                // Fallback synthetic glyph box in em space (`[0, -200, 600, 800]` in 1000-upem units)
                let fallback_rect = Rect::new(0.0, -200.0, 600.0, 800.0);
                let g_box = (props.transform * g.transform()).transform_rect_bbox(fallback_rect);
                union_bbox = Some(g_box);
            }
        }

        let bounds_mm = union_bbox
            .map(RectMm::from_top_left_pt_rect)
            .unwrap_or_default();

        self.run_glyph_counts.push(glyphs.len());
        self.run_raw_char_codes.push(raw_codes);
        self.texts.push(ExtractedTextRun {
            page_index: self.page_index,
            text,
            font_postscript_name: font_ps_name,
            effective_size_pt,
            max_scale_size_pt,
            anisotropy_ratio,
            ctm: run_ctm,
            bounds_mm,
            is_type3,
            notdef_count,
            fill_rgba: Self::paint_rgba(&props.paint),
        });
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        // Bitmap glyphs of a Type 3 font are text, not placed images: counting them would
        // report every character as a low-resolution raster.
        if self.in_type3_depth > 0 {
            return;
        }
        // Note: `hayro-interpret` pre-concatenates `Affine([1/width, 0, 0, -1/height, 0, 1])`
        // onto `props.transform` before invoking `draw_image`. Thus `props.transform` maps
        // pixel space `[0, width] x [0, height]` directly into page points (`72 pt = 1 in`).
        let ctm = Matrix2D::from_kurbo(props.transform);
        let (sigma_min, sigma_max) = ctm.singular_values();
        let [a, b, c, d, _, _] = ctm.0;
        let pt_per_px_x = a.hypot(b);
        let pt_per_px_y = c.hypot(d);

        let effective_ppi_min = if sigma_max > 1e-12 {
            PT_PER_INCH / sigma_max
        } else {
            0.0
        };
        let effective_ppi_max = if sigma_min > 1e-12 {
            PT_PER_INCH / sigma_min
        } else {
            0.0
        };
        let effective_ppi_x = if pt_per_px_x > 1e-12 {
            PT_PER_INCH / pt_per_px_x
        } else {
            0.0
        };
        let effective_ppi_y = if pt_per_px_y > 1e-12 {
            PT_PER_INCH / pt_per_px_y
        } else {
            0.0
        };

        match image {
            Image::Raster(raster) => {
                let mut raw_width_px = 0u32;
                let mut raw_height_px = 0u32;
                let mut channels = 3u8;
                let mut hasher = blake3::Hasher::new();
                let mut rgb_hasher = blake3::Hasher::new();

                raster.with_rgba(
                    |img_data, alpha_opt| {
                        match img_data {
                            ImageData::Rgb(rgb) => {
                                raw_width_px = rgb.width;
                                raw_height_px = rgb.height;
                                channels = if alpha_opt.is_some() { 4 } else { 3 };
                                hasher.update(&rgb.data);
                                rgb_hasher.update(&rgb.data);
                            }
                            ImageData::Luma(luma) => {
                                raw_width_px = luma.width;
                                raw_height_px = luma.height;
                                channels = if alpha_opt.is_some() { 2 } else { 1 };
                                hasher.update(&luma.data);
                                let as_rgb: Vec<u8> =
                                    luma.data.iter().flat_map(|v| [*v, *v, *v]).collect();
                                rgb_hasher.update(&as_rgb);
                            }
                        }
                        if let Some(alpha) = alpha_opt {
                            hasher.update(&alpha.data);
                        }
                    },
                    None,
                );

                if raw_width_px == 0 || raw_height_px == 0 {
                    // Fallback to encoded stream bytes if decode yielded nothing
                    let raw_stream = raster.stream().decoded_data();
                    if let Ok(buf) = raw_stream {
                        hasher.update(&buf);
                        rgb_hasher.update(&buf);
                    }
                }

                let px_rect =
                    Rect::new(0.0, 0.0, f64::from(raw_width_px), f64::from(raw_height_px));
                let dev_rect = props.transform.transform_rect_bbox(px_rect);
                let bounds_mm = RectMm::from_top_left_pt_rect(dev_rect);

                self.rasters.push(ExtractedRasterImage {
                    page_index: self.page_index,
                    raw_width_px,
                    raw_height_px,
                    channels,
                    is_stencil_mask: false,
                    blake3_pixel_hash: hasher.finalize().to_hex().to_string(),
                    blake3_rgb_hash: rgb_hasher.finalize().to_hex().to_string(),
                    effective_ppi_min,
                    effective_ppi_max,
                    effective_ppi_x,
                    effective_ppi_y,
                    ctm,
                    bounds_mm,
                });
            }
            Image::Stencil(stencil) => {
                let mut raw_width_px = 0u32;
                let mut raw_height_px = 0u32;
                let mut hasher = blake3::Hasher::new();

                stencil.with_stencil(
                    |luma, _paint| {
                        raw_width_px = luma.width;
                        raw_height_px = luma.height;
                        hasher.update(&luma.data);
                    },
                    None,
                );

                let px_rect =
                    Rect::new(0.0, 0.0, f64::from(raw_width_px), f64::from(raw_height_px));
                let dev_rect = props.transform.transform_rect_bbox(px_rect);
                let bounds_mm = RectMm::from_top_left_pt_rect(dev_rect);

                self.rasters.push(ExtractedRasterImage {
                    page_index: self.page_index,
                    raw_width_px,
                    raw_height_px,
                    channels: 1,
                    is_stencil_mask: true,
                    blake3_rgb_hash: hasher.finalize().to_hex().to_string(),
                    blake3_pixel_hash: hasher.finalize().to_hex().to_string(),
                    effective_ppi_min,
                    effective_ppi_max,
                    effective_ppi_x,
                    effective_ppi_y,
                    ctm,
                    bounds_mm,
                });
            }
        }
    }

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}
