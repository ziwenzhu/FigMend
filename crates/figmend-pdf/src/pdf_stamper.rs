//! Pure-Rust TrueType `/Type0` (`CIDFontType2` `/Identity-H` + `/FontDescriptor` + embedded
//! `/FontFile2` + `/ToUnicode` CMap) PDF stamper, headless `BackendOp` executor, and
//! live-text vector-PDF builder (`VectorPdfBuilder` / `render_vector_primitives_to_pdf_bytes`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use figmend_model::{
    ArtboardMm, BackendOp, DEFAULT_LOCATOR_AMBIGUITY_EPS_MM, DEFAULT_LOCATOR_MATCH_EPS_MM,
    FigureModel, FontEncodingClass, LocatorCandidate, ModelSource, ObjectKind, OpTarget,
    hash_canonical_text_blake3, transcode_to_unicode,
};
use kurbo::{Affine, BezPath, PathEl, Point};
use lopdf::{
    Dictionary, Document as LopdfDoc, Object, ObjectId, Stream, StringFormat,
    content::{Content, Operation},
    dictionary,
};
use serde::{Deserialize, Serialize};

use crate::error::PdfError;
use crate::geometry::{Matrix2D, mm_to_pt};
use crate::inspector::{PdfInspectionReport, inspect_pdf_bytes, split_subset_font_name};
use crate::model_bridge::inspection_to_figure_model_with_source;

/// Source used to resolve TrueType `.ttf` font programs for PDF `/Type0` embedding.
#[derive(Clone, Debug, Default)]
pub enum PdfFontSource {
    /// Discover installed OS TrueType fonts via `fontdb` (`Arial` / `Arial Bold` ->
    /// `Helvetica` -> `Liberation Sans` -> `TeX Gyre Heros` -> system sans-serif ->
    /// deterministic pure-Rust fallback).
    #[default]
    SystemDiscovery,
    /// Explicit raw `.ttf` bytes (for deterministic cross-platform tests or custom font bundles).
    CustomTtf {
        regular: Vec<u8>,
        bold: Option<Vec<u8>>,
    },
}

/// Resolved standalone TrueType (`sfnt` `0x00010000` with `glyf` outlines) font program and metrics.
#[derive(Clone, Debug)]
pub struct ResolvedTrueTypeFont {
    pub ttf_bytes: Arc<Vec<u8>>,
    pub family_name: String,
    pub postscript_name: String,
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub cap_height: i16,
    pub bbox: [i16; 4],
    pub italic_angle: f32,
    pub weight: u16,
    pub is_italic: bool,
    pub default_advance_1000: i64,
}

impl ResolvedTrueTypeFont {
    /// Parse and validate standalone TrueType `.ttf` bytes via `ttf-parser`.
    pub fn from_ttf_bytes(
        ttf_bytes: Vec<u8>,
        fallback_family: &str,
        fallback_bold: bool,
        fallback_italic: bool,
    ) -> Result<Self, PdfError> {
        let face = ttf_parser::Face::parse(&ttf_bytes, 0).map_err(|e| {
            PdfError::InvalidArgument(format!("failed to parse TrueType font bytes: {e}"))
        })?;
        if face
            .raw_face()
            .table(ttf_parser::Tag::from_bytes(b"glyf"))
            .is_none()
        {
            return Err(PdfError::InvalidArgument(
                "font does not contain TrueType `glyf` outlines required for CIDFontType2".into(),
            ));
        }

        let family_name = face
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::FAMILY)
            .and_then(|n| n.to_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_family.to_string());

        let raw_ps = face
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
            .and_then(|n| n.to_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if fallback_bold {
                    format!("{}-Bold", sanitize_pdf_font_name(&family_name))
                } else {
                    sanitize_pdf_font_name(&family_name)
                }
            });
        let postscript_name = sanitize_pdf_font_name(&raw_ps);

        let upem = face.units_per_em().max(1);
        let ascender = face.ascender();
        let descender = face.descender();
        let cap_height = face
            .capital_height()
            .filter(|&c| c > 0)
            .unwrap_or(((i32::from(ascender) * 72) / 100) as i16);
        let gb = face.global_bounding_box();
        let bbox = [gb.x_min, gb.y_min, gb.x_max, gb.y_max];
        let italic_angle = face.italic_angle();
        let weight = face.weight().to_number();
        let is_italic = face.is_italic() || fallback_italic;

        let default_adv_raw = face
            .glyph_hor_advance(ttf_parser::GlyphId(0))
            .unwrap_or(upem / 2);
        let default_advance_1000 = scale_units_to_1000(i32::from(default_adv_raw), upem);

        Ok(Self {
            ttf_bytes: Arc::new(ttf_bytes),
            family_name,
            postscript_name,
            units_per_em: upem,
            ascender,
            descender,
            cap_height,
            bbox,
            italic_angle,
            weight: if fallback_bold && weight < 600 {
                700
            } else {
                weight
            },
            is_italic,
            default_advance_1000,
        })
    }

    /// Ratio `cap_height / units_per_em` clamped to a sensible typographic range (`0.55..=0.90`).
    pub fn cap_height_ratio(&self) -> f64 {
        (f64::from(self.cap_height.max(1)) / f64::from(self.units_per_em.max(1))).clamp(0.55, 0.90)
    }

    /// Returns `true` if the TrueType `cmap` maps `ch` to a non-`.notdef` glyph.
    pub fn has_glyph(&self, ch: char) -> bool {
        let Ok(face) = ttf_parser::Face::parse(&self.ttf_bytes, 0) else {
            return false;
        };
        face.glyph_index(ch).is_some_and(|g| g.0 != 0)
    }

    /// Resolve `ch` to `(gid, advance_units)` in `units_per_em` coordinates.
    pub fn glyph_id_and_advance(&self, ch: char) -> (u16, u16) {
        let Ok(face) = ttf_parser::Face::parse(&self.ttf_bytes, 0) else {
            return (0, self.units_per_em / 2);
        };
        let gid_opt = face.glyph_index(ch).or_else(|| {
            if ch == '\u{00A0}' {
                face.glyph_index(' ')
            } else {
                None
            }
        });
        let gid = gid_opt.unwrap_or(ttf_parser::GlyphId(0));
        let adv = face.glyph_hor_advance(gid).unwrap_or(self.units_per_em / 2);
        (gid.0, adv)
    }

    /// Measure horizontal advance width of `text` in points at `font_size_pt`.
    pub fn measure_text_pt(&self, text: &str, font_size_pt: f64) -> f64 {
        let Ok(face) = ttf_parser::Face::parse(&self.ttf_bytes, 0) else {
            return 0.0;
        };
        let mut total_units = 0u64;
        for ch in text.chars() {
            if matches!(ch, '\r' | '\n') {
                continue;
            }
            let lookup = if ch == '\t' { ' ' } else { ch };
            let gid = face.glyph_index(lookup).unwrap_or(ttf_parser::GlyphId(0));
            let adv = face.glyph_hor_advance(gid).unwrap_or(self.units_per_em / 2);
            total_units += u64::from(adv);
        }
        (total_units as f64 / f64::from(self.units_per_em)) * font_size_pt
    }

    /// Encode `text` as big-endian 2-byte `/Identity-H` glyph IDs, recording `(unicode_char, adv_1000)`
    /// for every referenced GID so `/W` and `/ToUnicode` stay 100% synchronized.
    ///
    /// Returns `(gid_be_bytes, advance_in_1pt_ems)`.
    pub fn encode_identity_h(
        &self,
        text: &str,
        used_gids: &mut BTreeMap<u16, (char, i64)>,
    ) -> (Vec<u8>, f64) {
        let Ok(face) = ttf_parser::Face::parse(&self.ttf_bytes, 0) else {
            return (Vec::new(), 0.0);
        };
        let mut out_bytes = Vec::with_capacity(text.len() * 2);
        let mut total_units = 0u64;

        for raw_ch in text.chars() {
            if matches!(raw_ch, '\r' | '\n') {
                continue;
            }
            let ch = if raw_ch == '\t' { ' ' } else { raw_ch };
            let gid = face
                .glyph_index(ch)
                .or_else(|| (ch == '\u{00A0}').then(|| face.glyph_index(' ')).flatten())
                .unwrap_or(ttf_parser::GlyphId(0));
            let adv_units = face.glyph_hor_advance(gid).unwrap_or(self.units_per_em / 2);
            let adv_1000 = scale_units_to_1000(i32::from(adv_units), self.units_per_em);
            used_gids.entry(gid.0).or_insert((ch, adv_1000));
            out_bytes.extend_from_slice(&gid.0.to_be_bytes());
            total_units += u64::from(adv_units);
        }

        let em_advance = (total_units as f64) / f64::from(self.units_per_em);
        (out_bytes, em_advance)
    }
}

fn system_font_db() -> &'static fontdb::Database {
    static DB: OnceLock<fontdb::Database> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db
    })
}

/// Resolve a TrueType font for `(requested_family, bold, italic)` using `source`.
///
/// Under [`PdfFontSource::SystemDiscovery`], searches `requested_family` -> `Arial` ->
/// `Helvetica` -> `Liberation Sans` -> `TeX Gyre Heros` -> `DejaVu Sans` -> `Segoe UI` ->
/// `Family::SansSerif`, falling back to a deterministic synthesized TrueType font only if
/// zero TrueType system fonts exist on the host.
pub fn resolve_truetype_font(
    requested_family: &str,
    bold: bool,
    italic: bool,
    source: &PdfFontSource,
) -> Result<ResolvedTrueTypeFont, PdfError> {
    let (_, stripped) = split_subset_font_name(requested_family.trim());
    let lower = stripped.to_ascii_lowercase();
    let want_bold = bold
        || lower.contains("bold")
        || lower.ends_with("-bd")
        || lower.ends_with("bdmt")
        || lower == "arialbd"
        || lower == "arialbi";
    let want_italic =
        italic || lower.contains("italic") || lower.contains("oblique") || lower.ends_with("-it");

    let clean_family = clean_requested_family_name(&stripped);

    match source {
        PdfFontSource::CustomTtf {
            regular,
            bold: bold_opt,
        } => {
            let bytes = if want_bold {
                bold_opt.as_ref().unwrap_or(regular).clone()
            } else {
                regular.clone()
            };
            ResolvedTrueTypeFont::from_ttf_bytes(bytes, &clean_family, want_bold, want_italic)
        }
        PdfFontSource::SystemDiscovery => {
            let db = system_font_db();
            let mut candidates: Vec<&str> = Vec::with_capacity(8);
            if !clean_family.is_empty()
                && !clean_family.eq_ignore_ascii_case("Symbol")
                && !clean_family.eq_ignore_ascii_case("ZapfDingbats")
                && !clean_family.eq_ignore_ascii_case("Unknown")
                && !clean_family.starts_with("Type3")
            {
                candidates.push(clean_family.as_str());
            }
            for fallback in [
                "Arial",
                "Helvetica",
                "Liberation Sans",
                "TeX Gyre Heros",
                "DejaVu Sans",
                "Segoe UI",
            ] {
                if !candidates.iter().any(|c| c.eq_ignore_ascii_case(fallback)) {
                    candidates.push(fallback);
                }
            }

            let target_weight = if want_bold {
                fontdb::Weight::BOLD
            } else {
                fontdb::Weight::NORMAL
            };
            let target_style = if want_italic {
                fontdb::Style::Italic
            } else {
                fontdb::Style::Normal
            };

            for fam_name in &candidates {
                let query = fontdb::Query {
                    families: &[fontdb::Family::Name(fam_name)],
                    weight: target_weight,
                    stretch: fontdb::Stretch::Normal,
                    style: target_style,
                };
                if let Some(id) = db.query(&query) {
                    // Verify `fontdb` matched the actual requested family before accepting,
                    // otherwise continue down our explicit scientific priority chain.
                    let family_matches = db.face(id).is_some_and(|info| {
                        info.families
                            .iter()
                            .any(|(f, _)| f.eq_ignore_ascii_case(fam_name))
                    });
                    if family_matches
                        && let Some(resolved) =
                            load_face_from_fontdb(db, id, fam_name, want_bold, want_italic)
                    {
                        return Ok(resolved);
                    }
                }
            }

            // Generic SansSerif query across whatever TrueType faces exist in `fontdb`
            let generic_query = fontdb::Query {
                families: &[fontdb::Family::SansSerif],
                weight: target_weight,
                stretch: fontdb::Stretch::Normal,
                style: target_style,
            };
            if let Some(id) = db.query(&generic_query)
                && let Some(resolved) =
                    load_face_from_fontdb(db, id, "SansSerif", want_bold, want_italic)
            {
                return Ok(resolved);
            }

            for info in db.faces() {
                if let Some(resolved) =
                    load_face_from_fontdb(db, info.id, "SansSerif", want_bold, want_italic)
                {
                    return Ok(resolved);
                }
            }

            // Ultimate zero-font-container pure-Rust fallback
            let weight_num = if want_bold { 700 } else { 400 };
            let ps_name = if want_bold { "Arial-BoldMT" } else { "ArialMT" };
            let synth = build_minimal_truetype_font_for_chars("Arial", ps_name, weight_num, &[]);
            ResolvedTrueTypeFont::from_ttf_bytes(synth, "Arial", want_bold, want_italic)
        }
    }
}

fn load_face_from_fontdb(
    db: &fontdb::Database,
    id: fontdb::ID,
    fallback_family: &str,
    want_bold: bool,
    want_italic: bool,
) -> Option<ResolvedTrueTypeFont> {
    let raw_ttf = db.with_face_data(id, |data, face_index| {
        extract_standalone_truetype_bytes(data, face_index)
    })??;
    ResolvedTrueTypeFont::from_ttf_bytes(raw_ttf, fallback_family, want_bold, want_italic).ok()
}

/// Extract standalone TrueType `sfnt` bytes from either a `.ttf` buffer (`face_index == 0`) or a
/// `.ttc` TrueType Collection (`b"ttcf"`).
fn extract_standalone_truetype_bytes(data: &[u8], face_index: u32) -> Option<Vec<u8>> {
    if data.len() < 12 {
        return None;
    }
    if &data[0..4] != b"ttcf" {
        if face_index != 0 {
            return None;
        }
        return Some(data.to_vec());
    }

    // Parse TTC Header: [b"ttcf", major(u16), minor(u16), numFonts(u32), offsets[numFonts](u32)]
    let num_fonts = u32::from_be_bytes(data.get(8..12)?.try_into().ok()?);
    if face_index >= num_fonts {
        return None;
    }
    let dir_ptr_pos = 12usize.checked_add((face_index as usize).checked_mul(4)?)?;
    let table_dir_offset =
        u32::from_be_bytes(data.get(dir_ptr_pos..dir_ptr_pos + 4)?.try_into().ok()?) as usize;

    let sfnt_header = data.get(table_dir_offset..table_dir_offset + 12)?;
    let num_tables = u16::from_be_bytes(sfnt_header[4..6].try_into().ok()?) as usize;
    let records_end = table_dir_offset.checked_add(12 + num_tables.checked_mul(16)?)?;
    let records_bytes = data.get(table_dir_offset + 12..records_end)?;

    let mut out = Vec::new();
    out.extend_from_slice(sfnt_header);

    let mut cur_offset = 12usize + num_tables * 16;
    let mut table_slices: Vec<&[u8]> = Vec::with_capacity(num_tables);

    for i in 0..num_tables {
        let rec = &records_bytes[i * 16..(i + 1) * 16];
        let tag = &rec[0..4];
        let checksum = &rec[4..8];
        let orig_off = u32::from_be_bytes(rec[8..12].try_into().ok()?) as usize;
        let orig_len = u32::from_be_bytes(rec[12..16].try_into().ok()?) as usize;
        let slice = data.get(orig_off..orig_off.checked_add(orig_len)?)?;

        out.extend_from_slice(tag);
        out.extend_from_slice(checksum);
        out.extend_from_slice(&(cur_offset as u32).to_be_bytes());
        out.extend_from_slice(&(orig_len as u32).to_be_bytes());

        let padded_len = (orig_len + 3) & !3;
        cur_offset = cur_offset.checked_add(padded_len)?;
        table_slices.push(slice);
    }

    for slice in table_slices {
        out.extend_from_slice(slice);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    Some(out)
}

fn clean_requested_family_name(stripped: &str) -> String {
    let mut s = stripped.trim().trim_matches('"').trim_matches('\'').trim();
    if let Some((first, _)) = s.split_once(',') {
        s = first.trim().trim_matches('"').trim_matches('\'').trim();
    }
    for suffix in [
        "-BoldItalicMT",
        "-BoldItalic",
        "-BoldOblique",
        "-BoldMT",
        "-Bold",
        " Bold Italic",
        " Bold",
        "-ItalicMT",
        "-Italic",
        "-Oblique",
        " Italic",
        "-Regular",
        " Regular",
        "PSMT",
        "MT",
    ] {
        if let Some(stem) = s.strip_suffix(suffix)
            && !stem.trim().is_empty()
        {
            return stem.trim().to_string();
        }
    }
    s.to_string()
}

fn sanitize_pdf_font_name(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|c| {
            c.is_ascii_graphic()
                && !matches!(c, '/' | '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}' | '%')
        })
        .collect();
    if filtered.is_empty() {
        "ArialMT".to_string()
    } else {
        filtered
    }
}

fn scale_units_to_1000(val: i32, upem: u16) -> i64 {
    ((f64::from(val) * 1000.0) / f64::from(upem.max(1))).round() as i64
}

/// Accumulates `/Type0` (`CIDFontType2` `/Identity-H` + `/FontDescriptor` + `/FontFile2` +
/// `/ToUnicode` CMap) TrueType font resources across pages of a `lopdf::Document`.
#[derive(Default)]
pub struct Type0FontEmbedder {
    entries: BTreeMap<String, EmbeddedFontEntry>,
}

struct EmbeddedFontEntry {
    resource_name: String,
    font: ResolvedTrueTypeFont,
    used_gids: BTreeMap<u16, (char, i64)>,
}

impl Type0FontEmbedder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve a font and encode `text` as 2-byte big-endian `<GID>` bytes for `/Identity-H`.
    ///
    /// Returns `(pdf_font_resource_name, gid_be_bytes, advance_in_1pt_ems, cap_height_ratio)`.
    pub fn encode_text(
        &mut self,
        requested_family: &str,
        bold: bool,
        italic: bool,
        text: &str,
        source: &PdfFontSource,
    ) -> Result<(String, Vec<u8>, f64, f64), PdfError> {
        let mut resolved = resolve_truetype_font(requested_family, bold, italic, source)?;
        // If any non-ASCII glyph (e.g. U+03BC `μ` or U+2212 `−`) is missing from a custom minimal
        // test TTF that wasn't built with that codepoint, keep using `resolved` if it has all glyphs,
        // or under `SystemDiscovery` try fallback system fonts that cover every codepoint in `text`.
        if matches!(source, PdfFontSource::SystemDiscovery)
            && text
                .chars()
                .filter(|c| !c.is_control())
                .any(|ch| !resolved.has_glyph(ch))
            && let Some(better) = find_system_font_covering_text(&resolved, bold, italic, text)
        {
            resolved = better;
        }

        let key = format!(
            "{}::w{}::i{}",
            resolved.postscript_name,
            resolved.weight,
            u8::from(resolved.is_italic)
        );
        let next_idx = self.entries.len();
        let entry = self
            .entries
            .entry(key)
            .or_insert_with(|| EmbeddedFontEntry {
                resource_name: format!("FMF{next_idx}"),
                font: resolved,
                used_gids: BTreeMap::new(),
            });

        let cap_ratio = entry.font.cap_height_ratio();
        let (gid_bytes, em_adv) = entry.font.encode_identity_h(text, &mut entry.used_gids);
        Ok((entry.resource_name.clone(), gid_bytes, em_adv, cap_ratio))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Write all accumulated `/Type0` + `/CIDFontType2` + `/FontDescriptor` + `/FontFile2` +
    /// `/ToUnicode` objects into `doc`, returning `resource_name -> type0_object_id`.
    pub fn finalize_into_doc(&self, doc: &mut LopdfDoc) -> BTreeMap<String, ObjectId> {
        let mut out = BTreeMap::new();
        for entry in self.entries.values() {
            let f = &entry.font;

            // 1. Embedded `/FontFile2` TrueType stream
            let mut ff2_stream = Stream::new(
                dictionary! {
                    "Length1" => f.ttf_bytes.len() as i64,
                },
                f.ttf_bytes.as_ref().clone(),
            );
            let _ = ff2_stream.compress();
            let ff2_id = doc.add_object(ff2_stream);

            // 2. `/FontDescriptor`
            let mut flags = 32i64; // Nonsymbolic
            if f.is_italic {
                flags |= 64;
            }
            let bbox_1000 = [
                scale_units_to_1000(i32::from(f.bbox[0]), f.units_per_em),
                scale_units_to_1000(i32::from(f.bbox[1]), f.units_per_em),
                scale_units_to_1000(i32::from(f.bbox[2]), f.units_per_em),
                scale_units_to_1000(i32::from(f.bbox[3]), f.units_per_em),
            ];
            let ascent_1000 = scale_units_to_1000(i32::from(f.ascender), f.units_per_em);
            let descent_1000 = scale_units_to_1000(i32::from(f.descender), f.units_per_em);
            let cap_1000 = scale_units_to_1000(i32::from(f.cap_height), f.units_per_em);
            let stem_v = if f.weight >= 650 { 120i64 } else { 80i64 };

            let fd_id = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => Object::Name(f.postscript_name.as_bytes().to_vec()),
                "Flags" => flags,
                "FontBBox" => vec![
                    bbox_1000[0].into(),
                    bbox_1000[1].into(),
                    bbox_1000[2].into(),
                    bbox_1000[3].into(),
                ],
                "ItalicAngle" => f.italic_angle,
                "Ascent" => ascent_1000,
                "Descent" => descent_1000,
                "CapHeight" => cap_1000,
                "StemV" => stem_v,
                "FontFile2" => ff2_id,
            });

            // 3. `/W` glyph width array for all referenced GIDs
            let mut w_arr: Vec<Object> = Vec::with_capacity(entry.used_gids.len() * 2 + 2);
            if !entry.used_gids.contains_key(&0) {
                w_arr.push(0i64.into());
                w_arr.push(Object::Array(vec![f.default_advance_1000.into()]));
            }
            for (&gid, &(_, adv_1000)) in &entry.used_gids {
                w_arr.push(i64::from(gid).into());
                w_arr.push(Object::Array(vec![adv_1000.into()]));
            }

            // 4. `/CIDFontType2` descendant font
            let cid_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "CIDFontType2",
                "BaseFont" => Object::Name(f.postscript_name.as_bytes().to_vec()),
                "CIDSystemInfo" => dictionary! {
                    "Registry" => Object::string_literal("Adobe"),
                    "Ordering" => Object::string_literal("Identity"),
                    "Supplement" => 0,
                },
                "FontDescriptor" => fd_id,
                "DW" => f.default_advance_1000,
                "W" => Object::Array(w_arr),
                "CIDToGIDMap" => "Identity",
            });

            // 5. `/ToUnicode` CMap stream mapping every used GID -> exact UTF-16BE codepoint
            let cmap_bytes = build_to_unicode_cmap(&entry.used_gids);
            let mut cmap_stream = Stream::new(Dictionary::new(), cmap_bytes);
            let _ = cmap_stream.compress();
            let to_unicode_id = doc.add_object(cmap_stream);

            // 6. Outer `/Type0` composite font
            let type0_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type0",
                "BaseFont" => Object::Name(f.postscript_name.as_bytes().to_vec()),
                "Encoding" => "Identity-H",
                "DescendantFonts" => vec![Object::Reference(cid_id)],
                "ToUnicode" => to_unicode_id,
            });

            out.insert(entry.resource_name.clone(), type0_id);
        }
        out
    }
}

fn find_system_font_covering_text(
    current: &ResolvedTrueTypeFont,
    bold: bool,
    italic: bool,
    text: &str,
) -> Option<ResolvedTrueTypeFont> {
    let db = system_font_db();
    let weight = if bold {
        fontdb::Weight::BOLD
    } else {
        fontdb::Weight::NORMAL
    };
    let style = if italic {
        fontdb::Style::Italic
    } else {
        fontdb::Style::Normal
    };
    for fam in [
        "Arial",
        "Segoe UI",
        "Calibri",
        "Tahoma",
        "DejaVu Sans",
        "Liberation Sans",
    ] {
        if fam.eq_ignore_ascii_case(&current.family_name) {
            continue;
        }
        let q = fontdb::Query {
            families: &[fontdb::Family::Name(fam)],
            weight,
            stretch: fontdb::Stretch::Normal,
            style,
        };
        if let Some(id) = db.query(&q)
            && let Some(cand) = load_face_from_fontdb(db, id, fam, bold, italic)
            && text
                .chars()
                .filter(|c| !c.is_control())
                .all(|ch| cand.has_glyph(ch))
        {
            return Some(cand);
        }
    }
    None
}

fn build_to_unicode_cmap(used_gids: &BTreeMap<u16, (char, i64)>) -> Vec<u8> {
    let mut s = String::with_capacity(512 + used_gids.len() * 24);
    s.push_str("/CIDInit /ProcSet findresource begin\n");
    s.push_str("12 dict begin\n");
    s.push_str("begincmap\n");
    s.push_str("/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n");
    s.push_str("/CMapName /Adobe-Identity-UCS def\n");
    s.push_str("/CMapType 2 def\n");
    s.push_str("1 begincodespacerange\n");
    s.push_str("<0000> <FFFF>\n");
    s.push_str("endcodespacerange\n");

    let pairs: Vec<(u16, char)> = used_gids
        .iter()
        .filter(|&(&gid, _)| gid != 0)
        .map(|(&gid, &(ch, _))| (gid, ch))
        .collect();

    for chunk in pairs.chunks(100) {
        let _ = writeln!(s, "{} beginbfchar", chunk.len());
        for &(gid, ch) in chunk {
            let mut u16_buf = [0u16; 2];
            let encoded = ch.encode_utf16(&mut u16_buf);
            if encoded.len() == 1 {
                let _ = writeln!(s, "<{:04X}> <{:04X}>", gid, encoded[0]);
            } else {
                let _ = writeln!(s, "<{:04X}> <{:04X}{:04X}>", gid, encoded[0], encoded[1]);
            }
        }
        s.push_str("endbfchar\n");
    }

    s.push_str("endcmap\n");
    s.push_str("CMapName currentdict /CMap defineresource pop\n");
    s.push_str("end\n");
    s.push_str("end\n");
    s.into_bytes()
}

// =============================================================================
// Headless PDF `BackendOp` Execution (`SetFonts`, `FixMicroTypography`, `AddPanelLabels`, ...)
// =============================================================================

#[derive(Clone, Debug, Default)]
struct PlannedTextEdit {
    font_family: Option<String>,
    target_effective_size_pt: Option<f64>,
    new_text: Option<String>,
}

/// Apply backend-neutral [`BackendOp`]s (`ResizeToWidth`, `EnforceMinStroke`, `RemapColors`,
/// `SetFonts` with `AdobeSymbol`/`ZapfDingbats` -> Unicode transcoding, `FixMicroTypography`
/// `U+2212` minus stamping, `EditText`, and `AddPanelLabels`) to an in-memory PDF copy using
/// system TrueType font discovery.
pub fn apply_pdf_backend_ops(pdf_bytes: &[u8], ops: &[BackendOp]) -> Result<Vec<u8>, PdfError> {
    apply_pdf_backend_ops_with_fonts(pdf_bytes, ops, &PdfFontSource::SystemDiscovery)
}

/// Apply [`BackendOp`]s to an in-memory PDF copy using an explicit [`PdfFontSource`]
/// (accepting either OS `fontdb` discovery or deterministic raw `.ttf` bytes).
pub fn apply_pdf_backend_ops_with_fonts(
    pdf_bytes: &[u8],
    ops: &[BackendOp],
    font_source: &PdfFontSource,
) -> Result<Vec<u8>, PdfError> {
    if ops.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }

    let source_inspection = inspect_pdf_bytes(pdf_bytes)?;
    let source_model = inspection_to_figure_model_with_source(
        &source_inspection,
        pdf_bytes,
        ModelSource::PdfFallback,
    );

    let mut doc = LopdfDoc::load_mem(pdf_bytes)?;
    let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let orig_page_boxes_pt: Vec<[f64; 4]> = page_ids
        .iter()
        .map(|&pid| effective_page_box_pt(&doc, pid))
        .collect();

    // 1. Resolve all text-targeting ops (`SetFonts`, `FixMicroTypography`, `EditText`) up front
    // against `source_model` (whose IDs & Locator coordinates are in the pre-mutation space).
    let text_candidates = build_text_locator_candidates(&source_model);
    let mut text_edits: BTreeMap<usize, PlannedTextEdit> = BTreeMap::new();

    for op in ops {
        match op {
            BackendOp::SetFonts {
                target,
                font_family,
                size,
                transcoded_text,
            } => {
                if let Some(t_idx) = resolve_text_op_target(target, &source_model, &text_candidates)
                    && let Some(orig_run) = source_model.texts.get(t_idx)
                {
                    let entry = text_edits.entry(t_idx).or_default();
                    entry.font_family = Some(font_family.clone());
                    if let Some(sz) = size {
                        entry.target_effective_size_pt = Some(sz.value());
                    }
                    if let Some(explicit_txt) = transcoded_text {
                        entry.new_text = Some(explicit_txt.clone());
                    } else if entry.new_text.is_none()
                        && matches!(
                            orig_run.encoding_class,
                            FontEncodingClass::AdobeSymbol | FontEncodingClass::ZapfDingbats
                        )
                    {
                        // Re-stamped text is always written with a Unicode TrueType font (a
                        // legacy Symbol font cannot be embedded that way, so the resolver falls
                        // back to Arial). The text must therefore always be converted, whatever
                        // family the op names: leaving the bytes alone turned a Symbol "10 mM"
                        // that only needed resizing into an Arial "10 mM".
                        entry.new_text = Some(transcode_to_unicode(
                            &orig_run.content,
                            orig_run.encoding_class,
                        ));
                    }
                }
            }
            BackendOp::FixMicroTypography {
                target,
                replacement_text,
            } => {
                if let Some(t_idx) = resolve_text_op_target(target, &source_model, &text_candidates)
                {
                    text_edits.entry(t_idx).or_default().new_text = Some(replacement_text.clone());
                }
            }
            BackendOp::EditText { target, new_text } => {
                if let Some(t_idx) = resolve_text_op_target(target, &source_model, &text_candidates)
                {
                    text_edits.entry(t_idx).or_default().new_text = Some(new_text.clone());
                }
            }
            _ => {}
        }
    }

    // 2. Apply geometry/stroke/color ops (`ResizeToWidth`, `EnforceMinStroke`, `RemapColors`)
    for op in ops {
        match op {
            BackendOp::ResizeToWidth {
                artboard_index,
                target_width,
            } => {
                if let Some(&page_id) = page_ids.get(*artboard_index) {
                    let target_w_pt = mm_to_pt(target_width.value());
                    let cur_box = effective_page_box_pt(&doc, page_id);
                    let cur_w_pt = (cur_box[2] - cur_box[0]).abs();
                    if cur_w_pt > 1e-6 {
                        let factor = (target_w_pt / cur_w_pt) as f32;
                        if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(page_id) {
                            for key in [
                                b"MediaBox".as_slice(),
                                b"CropBox".as_slice(),
                                b"TrimBox".as_slice(),
                                b"ArtBox".as_slice(),
                                b"BleedBox".as_slice(),
                            ] {
                                scale_box_in_dict(pdict, key, factor);
                            }
                        }
                        {
                            let mut content = decode_page_content_strict(&doc, page_id)?;
                            let mut wrapped = Vec::with_capacity(content.operations.len() + 3);
                            wrapped.push(Operation::new("q", vec![]));
                            wrapped.push(Operation::new(
                                "cm",
                                vec![
                                    factor.into(),
                                    0.into(),
                                    0.into(),
                                    factor.into(),
                                    0.into(),
                                    0.into(),
                                ],
                            ));
                            wrapped.extend(content.operations);
                            wrapped.push(Operation::new("Q", vec![]));
                            content.operations = wrapped;
                            write_page_content(&mut doc, page_id, &content)?;
                        }
                    }
                }
            }
            // Stroke widths are raised afterwards, in one pass per page, once every resize
            // has been applied (see `enforce_min_stroke_on_targets`).
            BackendOp::EnforceMinStroke { .. } => {}
            BackendOp::RemapColors { mappings } => {
                for &page_id in &page_ids {
                    {
                        let mut content = decode_page_content_strict(&doc, page_id)?;
                        let mut changed = false;
                        for cop in &mut content.operations {
                            if (cop.operator == "rg" || cop.operator == "RG")
                                && cop.operands.len() == 3
                                && let (Some(r), Some(g), Some(b)) = (
                                    obj_as_f64(&cop.operands[0]),
                                    obj_as_f64(&cop.operands[1]),
                                    obj_as_f64(&cop.operands[2]),
                                )
                            {
                                let cur_rgb = [
                                    (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                                    (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                                    (b.clamp(0.0, 1.0) * 255.0).round() as u8,
                                ];
                                for (from_c, to_c) in mappings {
                                    let f = from_c.to_approx_srgb8();
                                    if f[0].abs_diff(cur_rgb[0]) <= 2
                                        && f[1].abs_diff(cur_rgb[1]) <= 2
                                        && f[2].abs_diff(cur_rgb[2]) <= 2
                                    {
                                        let t = to_c.to_approx_srgb8();
                                        cop.operands = vec![
                                            (f32::from(t[0]) / 255.0).into(),
                                            (f32::from(t[1]) / 255.0).into(),
                                            (f32::from(t[2]) / 255.0).into(),
                                        ];
                                        changed = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if changed {
                            write_page_content(&mut doc, page_id, &content)?;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // 2b. Raise the width of exactly the strokes the plan names, measured where they are painted.
    let mut stroke_minimums: BTreeMap<usize, f64> = BTreeMap::new();
    for op in ops {
        if let BackendOp::EnforceMinStroke {
            target: OpTarget::Id(id),
            min_width,
        } = op
            && let Some(idx) = source_model
                .strokes
                .iter()
                .position(|st| st.id.as_deref() == Some(id.as_str()))
        {
            let entry = stroke_minimums.entry(idx).or_insert(0.0);
            *entry = entry.max(min_width.value());
        }
    }
    if !stroke_minimums.is_empty() {
        for (page_idx, &page_id) in page_ids.iter().enumerate() {
            let page_minimums: Vec<Option<f64>> = source_inspection
                .strokes
                .iter()
                .enumerate()
                .filter(|(_, st)| st.page_index == page_idx)
                .map(|(global_idx, _)| stroke_minimums.get(&global_idx).copied())
                .collect();
            if page_minimums.iter().any(Option::is_some) {
                enforce_min_stroke_on_targets(&mut doc, page_id, &page_minimums)?;
            }
        }
    }

    // 3. Rewrite targeted text operators per page with embedded TrueType `/Type0` fonts
    let mut font_embedder = Type0FontEmbedder::new();
    let mut touched_pages: BTreeSet<usize> = BTreeSet::new();

    if !text_edits.is_empty() {
        for (page_idx, &page_id) in page_ids.iter().enumerate() {
            let page_run_indices: Vec<usize> = source_inspection
                .texts
                .iter()
                .enumerate()
                .filter_map(|(global_idx, run)| (run.page_index == page_idx).then_some(global_idx))
                .collect();

            let mut local_edits: BTreeMap<usize, (&PlannedTextEdit, usize)> = BTreeMap::new();
            for (local_idx, &global_idx) in page_run_indices.iter().enumerate() {
                if let Some(ed) = text_edits.get(&global_idx) {
                    local_edits.insert(local_idx, (ed, global_idx));
                }
            }
            if local_edits.is_empty() {
                continue;
            }

            if rewrite_page_text_operations(
                &mut doc,
                page_id,
                &source_inspection,
                &source_model,
                &page_run_indices,
                &local_edits,
                &mut font_embedder,
                font_source,
            )? {
                touched_pages.insert(page_idx);
            }
        }
    }

    // 4. Stamp `BackendOp::AddPanelLabels` at exact `+Y`-converted PDF coordinates
    for op in ops {
        if let BackendOp::AddPanelLabels {
            artboard_index,
            labels,
            font_family,
            size,
            bold,
        } = op
        {
            let Some(&page_id) = page_ids.get(*artboard_index) else {
                continue;
            };
            if labels.is_empty() {
                continue;
            }

            let cur_box_pt = effective_page_box_pt(&doc, page_id);
            let orig_box_pt = orig_page_boxes_pt
                .get(*artboard_index)
                .copied()
                .unwrap_or(cur_box_pt);
            let cur_w_pt = (cur_box_pt[2] - cur_box_pt[0]).abs();
            let orig_w_pt = (orig_box_pt[2] - orig_box_pt[0]).abs();
            let pos_scale = if orig_w_pt > 1e-6 {
                cur_w_pt / orig_w_pt
            } else {
                1.0
            };

            let (ab_left_mm, ab_top_mm) = source_model
                .artboards
                .iter()
                .find(|a| a.index == *artboard_index)
                .map(|a| (a.rect.left.value(), a.rect.top.value()))
                .unwrap_or((0.0, 0.0));

            let box_left_pt = cur_box_pt[0].min(cur_box_pt[2]);
            let box_bottom_pt = cur_box_pt[1].min(cur_box_pt[3]);
            let box_top_pt = cur_box_pt[1].max(cur_box_pt[3]);
            let size_pt = size.value().max(1.0);

            let mut content = decode_page_content_strict(&doc, page_id)?;

            let mut new_ops = Vec::with_capacity(content.operations.len() + 2 + labels.len() * 8);
            if !content.operations.is_empty() {
                new_ops.push(Operation::new("q", vec![]));
                new_ops.extend(content.operations);
                new_ops.push(Operation::new("Q", vec![]));
            }

            for (label_text, pos_mm) in labels {
                if label_text.is_empty() {
                    continue;
                }
                let (res_name, gid_bytes, _, cap_ratio) = font_embedder.encode_text(
                    font_family,
                    *bold,
                    false,
                    label_text,
                    font_source,
                )?;

                let rel_x_mm = if *artboard_index > 0 && pos_mm.x.value() >= ab_left_mm {
                    pos_mm.x.value() - ab_left_mm
                } else {
                    pos_mm.x.value()
                };
                let rel_y_mm = pos_mm.y.value() - ab_top_mm;

                let eff_x_mm = rel_x_mm * pos_scale;
                let eff_y_mm = rel_y_mm * pos_scale;

                let cap_pt = cap_ratio * size_pt;
                let pdf_x_pt = box_left_pt + mm_to_pt(eff_x_mm);
                let baseline_y_pt =
                    (box_top_pt - mm_to_pt(eff_y_mm) - cap_pt).max(box_bottom_pt + 0.2 * size_pt);

                new_ops.push(Operation::new("q", vec![]));
                new_ops.push(Operation::new("rg", vec![0.into(), 0.into(), 0.into()]));
                new_ops.push(Operation::new("BT", vec![]));
                new_ops.push(Operation::new(
                    "Tf",
                    vec![Object::Name(res_name.into_bytes()), (size_pt as f32).into()],
                ));
                new_ops.push(Operation::new(
                    "Tm",
                    vec![
                        1.into(),
                        0.into(),
                        0.into(),
                        1.into(),
                        (pdf_x_pt as f32).into(),
                        (baseline_y_pt as f32).into(),
                    ],
                ));
                new_ops.push(Operation::new(
                    "Tj",
                    vec![Object::String(gid_bytes, StringFormat::Hexadecimal)],
                ));
                new_ops.push(Operation::new("ET", vec![]));
                new_ops.push(Operation::new("Q", vec![]));
            }

            content.operations = new_ops;
            let encoded = content
                .encode()
                .map_err(|e| PdfError::Syntax(format!("encode stamped PDF content: {e}")))?;
            doc.change_page_content(page_id, encoded)?;
            touched_pages.insert(*artboard_index);
        }
    }

    // 5. Materialize `/Type0` font objects and update `/Resources -> /Font` (pruning orphaned fonts)
    if !font_embedder.is_empty() {
        let embedded_ids = font_embedder.finalize_into_doc(&mut doc);
        for page_idx in touched_pages {
            if let Some(&page_id) = page_ids.get(page_idx) {
                attach_and_prune_page_fonts(&mut doc, page_id, &embedded_ids);
            }
        }
    }

    save_document_bytes(&mut doc)
}

/// Serializes `doc`, first replacing a header binary mark that lopdf would refuse to write.
///
/// lopdf keeps whatever follows `%` on the second line of the source file and then rejects it on
/// save unless every byte is >= 128. R's `pdf()` device writes ASCII text there, so
/// without this reset every edited R figure fails with "Invalid binary mark".
pub(crate) fn save_document_bytes(doc: &mut LopdfDoc) -> Result<Vec<u8>, PdfError> {
    if doc.binary_mark.is_empty() || doc.binary_mark.iter().any(|&b| b < 128) {
        doc.binary_mark = vec![0xBB, 0xAD, 0xC0, 0xDE];
    }
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

/// Raises the line width of the targeted strokes on one page.
///
/// `minimums[k]` is the minimum printed width for the page's k-th stroke in paint order, or
/// `None` to leave it alone. Strokes are matched to the stream's stroking operators by order;
/// when the two counts differ (strokes inside form XObjects, degenerate paths) nothing can be
/// matched safely and the page is left untouched, which the post-fix check then reports.
///
/// The width is judged with the transform in force where the path is painted, not where `w`
/// was set, and is restored after the path so neighbouring strokes keep their own width.
/// Returns whether the page was changed.
fn enforce_min_stroke_on_targets(
    doc: &mut LopdfDoc,
    page_id: ObjectId,
    minimums: &[Option<f64>],
) -> Result<bool, PdfError> {
    let content = decode_page_content_strict(doc, page_id)?;
    let is_stroking = |op: &str| matches!(op, "S" | "s" | "B" | "B*" | "b" | "b*");

    // Strokes drawn inside a form XObject are reported at the position of the `Do` that paints
    // the form. They cannot be edited from the page stream, but they must be counted so the
    // strokes that follow keep their place in the order.
    let page_resources: Vec<Dictionary> = {
        let (direct, referenced) = doc
            .get_page_resources(page_id)
            .map_err(|e| PdfError::Syntax(format!("page resources: {e}")))?;
        direct
            .cloned()
            .into_iter()
            .chain(
                referenced
                    .into_iter()
                    .filter_map(|id| doc.get_dictionary(id).ok().cloned()),
            )
            .collect()
    };
    let mut form_strokes_at: BTreeMap<usize, usize> = BTreeMap::new();
    let mut total_strokes = 0usize;
    for (i, cop) in content.operations.iter().enumerate() {
        if is_stroking(&cop.operator) {
            total_strokes += 1;
        } else if cop.operator == "Do"
            && let Some(Object::Name(name)) = cop.operands.first()
        {
            let Some(inside) = xobject_stroke_count(doc, &page_resources, name, 0) else {
                return Ok(false);
            };
            form_strokes_at.insert(i, inside);
            total_strokes += inside;
        }
    }
    if total_strokes != minimums.len() {
        return Ok(false);
    }

    #[derive(Clone, Copy)]
    struct Gs {
        ctm: Affine,
        line_width: f64,
    }
    let mut gs = Gs {
        ctm: Affine::IDENTITY,
        line_width: 1.0,
    };
    let mut stack: Vec<Gs> = Vec::new();
    let mut path_start: Option<usize> = None;
    let mut stroke_idx = 0usize;
    // (index to insert before, local width to set, local width to restore after the paint op)
    let mut edits: Vec<(usize, usize, f64, f64)> = Vec::new();

    for (i, cop) in content.operations.iter().enumerate() {
        match cop.operator.as_str() {
            "q" => stack.push(gs),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    gs = prev;
                }
            }
            "cm" => {
                if let Some(m) = parse_six_operands(&cop.operands) {
                    gs.ctm *= Affine::new(m);
                }
            }
            "w" => {
                if let Some(w) = cop.operands.first().and_then(obj_as_f64) {
                    gs.line_width = w;
                }
            }
            "m" | "re" => {
                path_start.get_or_insert(i);
            }
            "l" | "c" | "v" | "y" | "h" | "W" | "W*" => {}
            "Do" => {
                stroke_idx += form_strokes_at.get(&i).copied().unwrap_or(0);
                path_start = None;
            }
            op if is_stroking(op) => {
                if let Some(min_eff) = minimums[stroke_idx] {
                    let sigma_min = Matrix2D(gs.ctm.as_coeffs()).singular_values().0.max(1e-6);
                    if gs.line_width * sigma_min + 1e-4 < min_eff {
                        edits.push((
                            path_start.unwrap_or(i),
                            i,
                            min_eff / sigma_min,
                            gs.line_width,
                        ));
                    }
                }
                stroke_idx += 1;
                path_start = None;
            }
            _ => path_start = None,
        }
    }
    if edits.is_empty() {
        return Ok(false);
    }

    let mut new_ops = Vec::with_capacity(content.operations.len() + edits.len() * 2);
    let mut pending = edits.iter().peekable();
    let mut restore_after: Option<(usize, f64)> = None;
    for (i, cop) in content.operations.into_iter().enumerate() {
        if let Some(&&(start, paint, new_w, old_w)) = pending.peek()
            && start == i
        {
            new_ops.push(Operation::new("w", vec![(new_w as f32).into()]));
            restore_after = Some((paint, old_w));
            pending.next();
        }
        new_ops.push(cop);
        if let Some((paint, old_w)) = restore_after
            && paint == i
        {
            new_ops.push(Operation::new("w", vec![(old_w as f32).into()]));
            restore_after = None;
        }
    }
    write_page_content(
        doc,
        page_id,
        &Content {
            operations: new_ops,
        },
    )?;
    Ok(true)
}

/// Number of stroking operators an XObject paints (0 for an image), following nested forms.
/// `None` when the XObject cannot be found or read, in which case nothing can be matched.
fn xobject_stroke_count(
    doc: &LopdfDoc,
    resources: &[Dictionary],
    name: &[u8],
    depth: usize,
) -> Option<usize> {
    if depth > 8 {
        return None;
    }
    let stream = resources.iter().find_map(|res| {
        let xobjects = res.get(b"XObject").ok()?;
        let (_, xobjects) = doc.dereference(xobjects).ok()?;
        let entry = xobjects.as_dict().ok()?.get(name).ok()?;
        let (_, entry) = doc.dereference(entry).ok()?;
        entry.as_stream().ok()
    })?;
    let is_form = stream
        .dict
        .get(b"Subtype")
        .ok()
        .and_then(|s| s.as_name().ok())
        .is_some_and(|s| s == b"Form");
    if !is_form {
        return Some(0);
    }
    let raw = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());
    let content = Content::decode(&raw).ok()?;
    // A form uses its own resources; when it has none it inherits the caller's.
    let own: Vec<Dictionary> = stream
        .dict
        .get(b"Resources")
        .ok()
        .and_then(|r| doc.dereference(r).ok())
        .and_then(|(_, r)| r.as_dict().ok().cloned())
        .into_iter()
        .collect();
    let scope: &[Dictionary] = if own.is_empty() { resources } else { &own };

    let mut count = 0usize;
    for op in &content.operations {
        match op.operator.as_str() {
            "S" | "s" | "B" | "B*" | "b" | "b*" => count += 1,
            "Do" => {
                if let Some(Object::Name(inner)) = op.operands.first() {
                    count += xobject_stroke_count(doc, scope, inner, depth + 1)?;
                }
            }
            _ => {}
        }
    }
    Some(count)
}

/// Last whitespace- or delimiter-separated token of a content stream.
fn last_content_token(raw: &[u8]) -> &[u8] {
    let end = raw
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(0, |i| i + 1);
    let start = raw[..end]
        .iter()
        .rposition(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'/' | b'{' | b'}'
                )
        })
        .map_or(0, |i| i + 1);
    &raw[start..end]
}

/// Decodes a page's content stream and refuses anything short of a complete parse.
///
/// Every edit here re-encodes the whole stream, so a decode that fails, or one that silently
/// stops early (lopdf drops input its operator parser rejects), would delete page content.
/// A partial parse is detected by comparing the stream's final token with the final decoded
/// operator.
pub(crate) fn decode_page_content_strict(
    doc: &LopdfDoc,
    page_id: ObjectId,
) -> Result<Content, PdfError> {
    let raw = doc
        .get_page_content(page_id)
        .map_err(|e| PdfError::Syntax(format!("cannot read page content stream: {e}")))?;
    let content = Content::decode(&raw).map_err(|e| {
        PdfError::Syntax(format!(
            "page content stream could not be parsed, so it was left untouched: {e}"
        ))
    })?;
    let tail = last_content_token(&raw);
    let complete = match content.operations.last() {
        None => tail.is_empty(),
        Some(op) => {
            op.operator.as_bytes() == tail || (op.operator == "BI" && tail == b"EI".as_slice())
        }
    };
    if !complete {
        return Err(PdfError::Syntax(format!(
            "page content stream was only partly parsed (ends with `{}`), so it was left untouched",
            String::from_utf8_lossy(tail)
        )));
    }
    Ok(content)
}

/// Re-encodes `content` into the page, surfacing failures instead of dropping them.
pub(crate) fn write_page_content(
    doc: &mut LopdfDoc,
    page_id: ObjectId,
    content: &Content,
) -> Result<(), PdfError> {
    let encoded = content
        .encode()
        .map_err(|e| PdfError::Syntax(format!("encode PDF content stream: {e}")))?;
    doc.change_page_content(page_id, encoded)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn rewrite_page_text_operations(
    doc: &mut LopdfDoc,
    page_id: ObjectId,
    source_inspection: &PdfInspectionReport,
    source_model: &FigureModel,
    page_run_indices: &[usize],
    local_edits: &BTreeMap<usize, (&PlannedTextEdit, usize)>,
    font_embedder: &mut Type0FontEmbedder,
    font_source: &PdfFontSource,
) -> Result<bool, PdfError> {
    let content = decode_page_content_strict(doc, page_id)?;

    // Track graphics & text state across `content.operations` and map each text-showing operator
    // (`Tj`, `TJ`, `'`, `"`) to the `hayro` `ExtractedTextRun` index(es) it produced.
    #[derive(Clone)]
    struct GsState {
        ctm: Affine,
        font_res: Option<String>,
        font_size: f64,
    }

    let mut gs = GsState {
        ctm: Affine::IDENTITY,
        font_res: None,
        font_size: 12.0,
    };
    let mut gs_stack: Vec<GsState> = Vec::new();
    let mut text_matrix = Affine::IDENTITY;
    let mut line_matrix = Affine::IDENTITY;
    let mut text_leading = 0.0f64;

    let mut cur_local_run = 0usize;
    let mut out_ops: Vec<Operation> = Vec::with_capacity(content.operations.len() + 16);
    let mut any_changed = false;

    for op in &content.operations {
        match op.operator.as_str() {
            "q" => {
                gs_stack.push(gs.clone());
                out_ops.push(op.clone());
            }
            "Q" => {
                if let Some(prev) = gs_stack.pop() {
                    gs = prev;
                }
                out_ops.push(op.clone());
            }
            "cm" if op.operands.len() == 6 => {
                if let Some(m) = parse_six_operands(&op.operands) {
                    gs.ctm *= Affine::new(m);
                }
                out_ops.push(op.clone());
            }
            "BT" => {
                text_matrix = Affine::IDENTITY;
                line_matrix = Affine::IDENTITY;
                out_ops.push(op.clone());
            }
            "ET" => {
                out_ops.push(op.clone());
            }
            "TL" => {
                if let Some(tl) = op.operands.first().and_then(obj_as_f64) {
                    text_leading = tl;
                }
                out_ops.push(op.clone());
            }
            "Tm" if op.operands.len() == 6 => {
                if let Some(m) = parse_six_operands(&op.operands) {
                    let aff = Affine::new(m);
                    text_matrix = aff;
                    line_matrix = aff;
                }
                out_ops.push(op.clone());
            }
            "Td" if op.operands.len() == 2 => {
                if let (Some(tx), Some(ty)) =
                    (obj_as_f64(&op.operands[0]), obj_as_f64(&op.operands[1]))
                {
                    line_matrix *= Affine::translate((tx, ty));
                    text_matrix = line_matrix;
                }
                out_ops.push(op.clone());
            }
            "TD" if op.operands.len() == 2 => {
                if let (Some(tx), Some(ty)) =
                    (obj_as_f64(&op.operands[0]), obj_as_f64(&op.operands[1]))
                {
                    text_leading = -ty;
                    line_matrix *= Affine::translate((tx, ty));
                    text_matrix = line_matrix;
                }
                out_ops.push(op.clone());
            }
            "T*" => {
                line_matrix *= Affine::translate((0.0, -text_leading));
                text_matrix = line_matrix;
                out_ops.push(op.clone());
            }
            "Tf" if op.operands.len() >= 2 => {
                if let Some(name) = obj_as_name(&op.operands[0]) {
                    gs.font_res = Some(name);
                }
                if let Some(sz) = obj_as_f64(&op.operands[1]) {
                    gs.font_size = sz;
                }
                out_ops.push(op.clone());
            }
            "Tj" | "'" | "\"" | "TJ" => {
                let (seg_count, total_bytes) = count_text_op_segments_and_bytes(doc, op);
                if seg_count == 0 {
                    out_ops.push(op.clone());
                    continue;
                }

                // Advance `line_matrix` / `text_matrix` for `'` and `"` before showing text
                if op.operator == "'" || op.operator == "\"" {
                    line_matrix *= Affine::translate((0.0, -text_leading));
                    text_matrix = line_matrix;
                }

                // Determine how many `hayro` `ExtractedTextRun`s this single PDF text operator yielded
                let start_local_run = cur_local_run;
                let mut consumed_runs = 0usize;
                let mut consumed_glyphs = 0usize;
                while cur_local_run < page_run_indices.len() {
                    let g_idx = page_run_indices[cur_local_run];
                    let run_glyphs = source_inspection
                        .texts
                        .get(g_idx)
                        .map(|r| r.text.chars().count().max(1))
                        .unwrap_or(1);
                    consumed_glyphs += run_glyphs;
                    consumed_runs += 1;
                    cur_local_run += 1;

                    if seg_count <= 1
                        || consumed_glyphs >= total_bytes
                        || (consumed_glyphs * 2 >= total_bytes
                            && seg_count > 1
                            && consumed_glyphs > 1)
                        || consumed_runs >= seg_count
                    {
                        break;
                    }
                }

                // Check if any run produced by this operator has a planned edit
                let matched_edit = (start_local_run..start_local_run + consumed_runs.max(1))
                    .find_map(|r_idx| local_edits.get(&r_idx).copied());

                if let Some((edit, global_idx)) = matched_edit
                    && let Some(orig_run) = source_model.texts.get(global_idx)
                {
                    let target_family =
                        edit.font_family.as_deref().unwrap_or(&orig_run.font_family);
                    // The run keeps its weight unless the op asks for one with a family suffix
                    // ("Arial Bold" is resolved as bold by name; "Arial Regular" forces regular).
                    let want_bold =
                        orig_run.weight.is_bold() && !target_family.trim().ends_with(" Regular");
                    let want_italic = orig_run.italic;
                    let final_text = edit.new_text.as_deref().unwrap_or(&orig_run.content);

                    let (new_res_name, gid_bytes, _, _) = font_embedder.encode_text(
                        target_family,
                        want_bold,
                        want_italic,
                        final_text,
                        font_source,
                    )?;

                    let unit_em_affine = gs.ctm * linear_part_affine(text_matrix);
                    let unit_sigma_min = Matrix2D(unit_em_affine.as_coeffs())
                        .singular_values()
                        .0
                        .max(1e-6);

                    let new_tf_size = if let Some(target_eff) = edit.target_effective_size_pt {
                        target_eff / unit_sigma_min
                    } else if gs.font_size.abs() > 1e-6 {
                        gs.font_size.abs()
                    } else {
                        orig_run.effective_size.value().max(1.0) / unit_sigma_min
                    };

                    if op.operator == "\"" && op.operands.len() >= 3 {
                        out_ops.push(Operation::new("Tw", vec![op.operands[0].clone()]));
                        out_ops.push(Operation::new("Tc", vec![op.operands[1].clone()]));
                        out_ops.push(Operation::new("T*", vec![]));
                    } else if op.operator == "'" {
                        out_ops.push(Operation::new("T*", vec![]));
                    }

                    // If the immediately preceding emitted operation was `Tf`, replace it in place
                    // so no orphaned `/Symbol` or `/Type3` `Tf` remains in the stream!
                    let tf_op = Operation::new(
                        "Tf",
                        vec![
                            Object::Name(new_res_name.into_bytes()),
                            (new_tf_size as f32).into(),
                        ],
                    );
                    let prev_font_backup = (gs.font_res.clone(), gs.font_size);
                    let replaced_prev_tf =
                        if out_ops.last().is_some_and(|last| last.operator == "Tf") {
                            *out_ops.last_mut().expect("checked Some") = tf_op;
                            true
                        } else {
                            out_ops.push(tf_op);
                            false
                        };

                    out_ops.push(Operation::new(
                        "Tj",
                        vec![Object::String(gid_bytes, StringFormat::Hexadecimal)],
                    ));

                    // Restore prior `Tf` if another unedited text op in the same `BT..ET` block
                    // relied on an earlier shared `Tf`
                    if !replaced_prev_tf && let (Some(prev_name), prev_sz) = prev_font_backup {
                        out_ops.push(Operation::new(
                            "Tf",
                            vec![
                                Object::Name(prev_name.into_bytes()),
                                (prev_sz as f32).into(),
                            ],
                        ));
                    }

                    any_changed = true;
                } else {
                    out_ops.push(op.clone());
                }
            }
            _ => {
                out_ops.push(op.clone());
            }
        }
    }

    if any_changed {
        let cleaned_ops = prune_unused_tf_operations(out_ops);
        let new_content = Content {
            operations: cleaned_ops,
        };
        let encoded = new_content
            .encode()
            .map_err(|e| PdfError::Syntax(format!("encode rewritten PDF content: {e}")))?;
        doc.change_page_content(page_id, encoded)?;
    }

    Ok(any_changed)
}

/// Drop redundant `Tf` operations whose font resource is overwritten before any text-showing
/// operator (`Tj`, `TJ`, `'`, `"`) executes, keeping both the stream and `/Resources /Font` clean.
fn prune_unused_tf_operations(ops: Vec<Operation>) -> Vec<Operation> {
    let mut used_tf_indices: BTreeSet<usize> = BTreeSet::new();
    let mut active_tf_idx: Option<usize> = None;
    let mut stack: Vec<Option<usize>> = Vec::new();

    for (idx, op) in ops.iter().enumerate() {
        match op.operator.as_str() {
            "q" => stack.push(active_tf_idx),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    active_tf_idx = prev;
                }
            }
            "Tf" => {
                active_tf_idx = Some(idx);
            }
            "Tj" | "TJ" | "'" | "\"" => {
                if let Some(tf_i) = active_tf_idx {
                    used_tf_indices.insert(tf_i);
                }
            }
            _ => {}
        }
    }

    ops.into_iter()
        .enumerate()
        .filter_map(|(idx, op)| {
            if op.operator == "Tf" && !used_tf_indices.contains(&idx) {
                None
            } else {
                Some(op)
            }
        })
        .collect()
}

/// Give `page_id` an owned `/Resources` + `/Font` dictionary containing all newly embedded
/// `/Type0` fonts and pruning page-level font entries that are no longer referenced by any `Tf`
/// in `page_id`'s content stream (while preserving any font referenced inside Form XObjects).
fn attach_and_prune_page_fonts(
    doc: &mut LopdfDoc,
    page_id: ObjectId,
    embedded_ids: &BTreeMap<String, ObjectId>,
) {
    let mut used_font_keys: BTreeSet<String> = BTreeSet::new();
    if let Ok(raw) = doc.get_page_content(page_id)
        && let Ok(content) = Content::decode(&raw)
    {
        for op in &content.operations {
            if op.operator == "Tf"
                && let Some(name) = op.operands.first().and_then(obj_as_name)
            {
                used_font_keys.insert(name);
            }
        }
    }

    let mut owned_res = clone_page_resources_dict(doc, page_id);

    // Also preserve any font keys referenced inside Form XObjects that inherit page resources
    if let Ok(xobj_entry) = owned_res.get(b"XObject")
        && let Some(xobj_dict) = resolve_dict_cloned(doc, xobj_entry)
    {
        for (_, xval) in xobj_dict.iter() {
            if let Some(Object::Stream(st)) = resolve_obj(doc, xval)
                && let Ok(decoded) = st.decompressed_content()
                && let Ok(fc) = Content::decode(&decoded)
            {
                for op in &fc.operations {
                    if op.operator == "Tf"
                        && let Some(name) = op.operands.first().and_then(obj_as_name)
                    {
                        used_font_keys.insert(name);
                    }
                }
            }
        }
    }

    let mut owned_font_dict = owned_res
        .get(b"Font")
        .ok()
        .and_then(|fo| resolve_dict_cloned(doc, fo))
        .unwrap_or_default();

    // Remove unused legacy/unembedded/Type3 font entries from this page's owned `/Font` map
    let existing_keys: Vec<Vec<u8>> = owned_font_dict.iter().map(|(k, _)| k.clone()).collect();
    for k in existing_keys {
        let k_str = String::from_utf8_lossy(&k);
        if !used_font_keys.contains(k_str.as_ref()) {
            owned_font_dict.remove(&k);
        }
    }

    // Insert used newly embedded `/Type0` fonts
    for (res_name, &font_obj_id) in embedded_ids {
        if used_font_keys.contains(res_name) {
            owned_font_dict.set(res_name.as_bytes().to_vec(), Object::Reference(font_obj_id));
        }
    }

    owned_res.set("Font", Object::Dictionary(owned_font_dict));
    let new_res_id = doc.add_object(Object::Dictionary(owned_res));
    if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(page_id) {
        pdict.set("Resources", Object::Reference(new_res_id));
    }
}

fn clone_page_resources_dict(doc: &LopdfDoc, page_id: ObjectId) -> Dictionary {
    let mut cur = Some(page_id);
    let mut hops = 0usize;
    while let Some(id) = cur {
        if hops > 32 {
            break;
        }
        hops += 1;
        let Ok(obj) = doc.get_object(id) else { break };
        let Ok(dict) = obj.as_dict() else { break };
        if let Ok(res_obj) = dict.get(b"Resources")
            && let Some(d) = resolve_dict_cloned(doc, res_obj)
        {
            return d;
        }
        cur = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    Dictionary::new()
}

fn resolve_obj<'a>(doc: &'a LopdfDoc, obj: &'a Object) -> Option<&'a Object> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn resolve_dict_cloned(doc: &LopdfDoc, obj: &Object) -> Option<Dictionary> {
    match resolve_obj(doc, obj)? {
        Object::Dictionary(d) => Some(d.clone()),
        Object::Stream(s) => Some(s.dict.clone()),
        _ => None,
    }
}

fn count_text_op_segments_and_bytes(doc: &LopdfDoc, op: &Operation) -> (usize, usize) {
    match op.operator.as_str() {
        "Tj" | "'" => {
            if let Some(Object::String(b, _)) =
                op.operands.first().and_then(|o| resolve_obj(doc, o))
                && !b.is_empty()
            {
                return (1, b.len());
            }
            (0, 0)
        }
        "\"" => {
            if let Some(Object::String(b, _)) = op.operands.get(2).and_then(|o| resolve_obj(doc, o))
                && !b.is_empty()
            {
                return (1, b.len());
            }
            (0, 0)
        }
        "TJ" => {
            if let Some(Object::Array(arr)) = op.operands.first().and_then(|o| resolve_obj(doc, o))
            {
                let mut segs = 0usize;
                let mut bytes = 0usize;
                for item in arr {
                    if let Some(Object::String(b, _)) = resolve_obj(doc, item)
                        && !b.is_empty()
                    {
                        segs += 1;
                        bytes += b.len();
                    }
                }
                return (segs, bytes);
            }
            (0, 0)
        }
        _ => (0, 0),
    }
}

fn build_text_locator_candidates(model: &FigureModel) -> Vec<LocatorCandidate> {
    model
        .texts
        .iter()
        .enumerate()
        .filter_map(|(idx, t)| {
            let ab_idx = t.placement.artboard_index()?;
            Some(LocatorCandidate {
                index: idx,
                artboard_index: ab_idx,
                layer_path: t.layer_path.clone(),
                kind: ObjectKind::Text,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: Some(hash_canonical_text_blake3(&t.content)),
                geometric_bounds: t.bounds,
            })
        })
        .collect()
}

fn resolve_text_op_target(
    target: &OpTarget,
    model: &FigureModel,
    candidates: &[LocatorCandidate],
) -> Option<usize> {
    match target {
        OpTarget::Id(id) => model
            .texts
            .iter()
            .position(|t| t.id.as_deref() == Some(id.as_str())),
        OpTarget::Locator(loc) => match loc.resolve(
            candidates,
            ArtboardMm::new(DEFAULT_LOCATOR_MATCH_EPS_MM),
            ArtboardMm::new(DEFAULT_LOCATOR_AMBIGUITY_EPS_MM),
        ) {
            figmend_model::LocatorResolution::Matched(idx) => Some(idx),
            _ => None,
        },
    }
}

fn effective_page_box_pt(doc: &LopdfDoc, page_id: ObjectId) -> [f64; 4] {
    // Same order as `PdfPageInfo::effective_artboard_mm`: `ArtBox` is the artwork's bounding
    // box in Illustrator files, not the artboard.
    for key in [
        b"TrimBox".as_slice(),
        b"CropBox".as_slice(),
        b"MediaBox".as_slice(),
    ] {
        if let Some(b) = inherited_box_pt(doc, page_id, key) {
            return b;
        }
    }
    [0.0, 0.0, 595.28, 841.89]
}

fn inherited_box_pt(doc: &LopdfDoc, page_id: ObjectId, key: &[u8]) -> Option<[f64; 4]> {
    let mut cur = Some(page_id);
    let mut hops = 0usize;
    while let Some(id) = cur {
        if hops > 32 {
            break;
        }
        hops += 1;
        let Ok(obj) = doc.get_object(id) else { break };
        let Ok(dict) = obj.as_dict() else { break };
        if let Ok(box_obj) = dict.get(key)
            && let Some(Object::Array(arr)) = resolve_obj(doc, box_obj)
            && arr.len() >= 4
        {
            let x0 = resolve_obj(doc, &arr[0]).and_then(obj_as_f64)?;
            let y0 = resolve_obj(doc, &arr[1]).and_then(obj_as_f64)?;
            let x1 = resolve_obj(doc, &arr[2]).and_then(obj_as_f64)?;
            let y1 = resolve_obj(doc, &arr[3]).and_then(obj_as_f64)?;
            return Some([x0, y0, x1, y1]);
        }
        cur = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    None
}

fn scale_box_in_dict(dict: &mut Dictionary, key: &[u8], factor: f32) {
    if let Ok(Object::Array(arr)) = dict.get_mut(key) {
        for elem in arr.iter_mut().take(4) {
            if let Some(v) = obj_as_f64(elem) {
                *elem = ((v as f32) * factor).into();
            }
        }
    }
}

fn linear_part_affine(a: Affine) -> Affine {
    let [c0, c1, c2, c3, _, _] = a.as_coeffs();
    Affine::new([c0, c1, c2, c3, 0.0, 0.0])
}

fn parse_six_operands(operands: &[Object]) -> Option<[f64; 6]> {
    if operands.len() < 6 {
        return None;
    }
    Some([
        obj_as_f64(&operands[0])?,
        obj_as_f64(&operands[1])?,
        obj_as_f64(&operands[2])?,
        obj_as_f64(&operands[3])?,
        obj_as_f64(&operands[4])?,
        obj_as_f64(&operands[5])?,
    ])
}

fn obj_as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(r) => Some(f64::from(*r)),
        Object::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

fn obj_as_name(obj: &Object) -> Option<String> {
    match obj {
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

// =============================================================================
// Vector-PDF Builder Foundation (`VectorPdfBuilder` & `render_vector_primitives_to_pdf_bytes`)
// =============================================================================

/// 2D vector path segment in top-left `+Y`-down user-space points (`1 pt = 1/72 in`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum VectorPathSegment {
    MoveTo([f64; 2]),
    LineTo([f64; 2]),
    QuadTo([f64; 2], [f64; 2]),
    CurveTo([f64; 2], [f64; 2], [f64; 2]),
    ClosePath,
}

impl VectorPathSegment {
    /// Convert a [`kurbo::BezPath`] into [`VectorPathSegment`]s.
    pub fn from_bezpath(path: &BezPath) -> Vec<Self> {
        path.elements()
            .iter()
            .map(|el| match *el {
                PathEl::MoveTo(p) => Self::MoveTo([p.x, p.y]),
                PathEl::LineTo(p) => Self::LineTo([p.x, p.y]),
                PathEl::QuadTo(p1, p2) => Self::QuadTo([p1.x, p1.y], [p2.x, p2.y]),
                PathEl::CurveTo(p1, p2, p3) => {
                    Self::CurveTo([p1.x, p1.y], [p2.x, p2.y], [p3.x, p3.y])
                }
                PathEl::ClosePath => Self::ClosePath,
            })
            .collect()
    }
}

/// Line cap style for stroked vector paths (`0 J`, `1 J`, `2 J`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VectorLineCap {
    #[default]
    Butt,
    Round,
    Square,
}

impl VectorLineCap {
    fn pdf_code(self) -> i64 {
        match self {
            Self::Butt => 0,
            Self::Round => 1,
            Self::Square => 2,
        }
    }
}

/// Line join style for stroked vector paths (`0 j`, `1 j`, `2 j`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VectorLineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

impl VectorLineJoin {
    fn pdf_code(self) -> i64 {
        match self {
            Self::Miter => 0,
            Self::Round => 1,
            Self::Bevel => 2,
        }
    }
}

/// Horizontal text alignment anchor (`text-anchor` in SVG).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VectorTextAnchor {
    #[default]
    Start,
    Middle,
    End,
}

/// RGB fill paint specification for a [`VectorPathPrimitive`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorFillStyle {
    pub rgb: [u8; 3],
    pub opacity: f64,
    pub even_odd: bool,
}

impl VectorFillStyle {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            rgb: [r, g, b],
            opacity: 1.0,
            even_odd: false,
        }
    }
}

/// RGB stroke paint and geometry specification for a [`VectorPathPrimitive`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorStrokeStyle {
    pub rgb: [u8; 3],
    pub width_pt: f64,
    pub opacity: f64,
    pub line_cap: VectorLineCap,
    pub line_join: VectorLineJoin,
    pub miter_limit: f64,
    pub dash_array_pt: Vec<f64>,
    pub dash_offset_pt: f64,
}

impl VectorStrokeStyle {
    pub fn rgb(r: u8, g: u8, b: u8, width_pt: f64) -> Self {
        Self {
            rgb: [r, g, b],
            width_pt,
            opacity: 1.0,
            line_cap: VectorLineCap::Butt,
            line_join: VectorLineJoin::Miter,
            miter_limit: 4.0,
            dash_array_pt: Vec::new(),
            dash_offset_pt: 0.0,
        }
    }
}

/// Filled and/or stroked vector path primitive in top-left `+Y`-down page points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorPathPrimitive {
    pub segments: Vec<VectorPathSegment>,
    pub fill: Option<VectorFillStyle>,
    pub stroke: Option<VectorStrokeStyle>,
    pub transform: Matrix2D,
}

impl VectorPathPrimitive {
    pub fn new(
        segments: Vec<VectorPathSegment>,
        fill: Option<VectorFillStyle>,
        stroke: Option<VectorStrokeStyle>,
    ) -> Self {
        Self {
            segments,
            fill,
            stroke,
            transform: Matrix2D::IDENTITY,
        }
    }
}

/// Live editable TrueType `/Type0` text run primitive in top-left `+Y`-down page points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorTextPrimitive {
    pub text: String,
    /// Baseline anchor X in local top-left `+Y`-down points.
    pub x_pt: f64,
    /// Baseline anchor Y in local top-left `+Y`-down points.
    pub y_pt: f64,
    pub font_family: String,
    pub font_size_pt: f64,
    pub bold: bool,
    pub italic: bool,
    pub fill_rgb: [u8; 3],
    pub opacity: f64,
    pub anchor: VectorTextAnchor,
    pub transform: Matrix2D,
}

impl VectorTextPrimitive {
    pub fn new(
        text: impl Into<String>,
        x_pt: f64,
        y_pt: f64,
        font_family: impl Into<String>,
        font_size_pt: f64,
    ) -> Self {
        Self {
            text: text.into(),
            x_pt,
            y_pt,
            font_family: font_family.into(),
            font_size_pt,
            bold: false,
            italic: false,
            fill_rgb: [0, 0, 0],
            opacity: 1.0,
            anchor: VectorTextAnchor::Start,
            transform: Matrix2D::IDENTITY,
        }
    }
}

/// Vector drawing primitive consumed by [`render_vector_primitives_to_pdf_bytes`] and [`VectorPdfBuilder`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VectorPrimitive {
    Path(VectorPathPrimitive),
    Text(VectorTextPrimitive),
}

/// Fluent pure-Rust vector PDF builder emitting live `/Type0` TrueType text runs and vector paths.
#[derive(Clone, Debug)]
pub struct VectorPdfBuilder {
    width_pt: f64,
    height_pt: f64,
    primitives: Vec<VectorPrimitive>,
    font_source: PdfFontSource,
}

impl VectorPdfBuilder {
    /// Create a single-page vector PDF builder with page dimensions in points (`1 pt = 1/72 in`).
    pub fn new(width_pt: f64, height_pt: f64) -> Self {
        Self {
            width_pt,
            height_pt,
            primitives: Vec::new(),
            font_source: PdfFontSource::SystemDiscovery,
        }
    }

    /// Create a single-page vector PDF builder with page dimensions in millimeters.
    pub fn from_mm(width_mm: f64, height_mm: f64) -> Self {
        Self::new(mm_to_pt(width_mm), mm_to_pt(height_mm))
    }

    pub fn with_font_source(mut self, font_source: PdfFontSource) -> Self {
        self.font_source = font_source;
        self
    }

    pub fn add_primitive(&mut self, primitive: VectorPrimitive) -> &mut Self {
        self.primitives.push(primitive);
        self
    }

    pub fn add_path(&mut self, path: VectorPathPrimitive) -> &mut Self {
        self.primitives.push(VectorPrimitive::Path(path));
        self
    }

    pub fn add_kurbo_path(
        &mut self,
        path: &BezPath,
        fill: Option<VectorFillStyle>,
        stroke: Option<VectorStrokeStyle>,
        transform: Matrix2D,
    ) -> &mut Self {
        self.primitives
            .push(VectorPrimitive::Path(VectorPathPrimitive {
                segments: VectorPathSegment::from_bezpath(path),
                fill,
                stroke,
                transform,
            }));
        self
    }

    pub fn add_text(&mut self, text: VectorTextPrimitive) -> &mut Self {
        self.primitives.push(VectorPrimitive::Text(text));
        self
    }

    pub fn build_bytes(&self) -> Result<Vec<u8>, PdfError> {
        render_vector_primitives_to_pdf_bytes(
            self.width_pt,
            self.height_pt,
            &self.primitives,
            &self.font_source,
        )
    }
}

/// Render a slice of [`VectorPrimitive`]s (vector paths `MoveTo`/`LineTo`/`QuadTo`/`CurveTo`/`ClosePath`
/// with RGB fill/stroke/width/opacity/transforms + live embedded-TrueType `/Type0` text runs) into
/// a valid, self-contained PDF 1.7 byte buffer.
pub fn render_vector_primitives_to_pdf_bytes(
    width_pt: f64,
    height_pt: f64,
    primitives: &[VectorPrimitive],
    font_source: &PdfFontSource,
) -> Result<Vec<u8>, PdfError> {
    if !width_pt.is_finite() || !height_pt.is_finite() || width_pt <= 0.0 || height_pt <= 0.0 {
        return Err(PdfError::InvalidArgument(
            "PDF page width_pt and height_pt must be positive finite numbers".into(),
        ));
    }

    let mut doc = LopdfDoc::with_version("1.7");
    let pages_id = doc.new_object_id();

    let mut font_embedder = Type0FontEmbedder::new();
    let mut gs_alphas: BTreeMap<(u16, u16), String> = BTreeMap::new();
    let mut ops: Vec<Operation> = Vec::with_capacity(primitives.len() * 10);

    // Maps top-left `+Y`-down page points `(X, Y)` -> PDF bottom-left `+Y`-up `(X, height_pt - Y)`.
    let page_y_flip = Affine::new([1.0, 0.0, 0.0, -1.0, 0.0, height_pt]);

    for prim in primitives {
        match prim {
            VectorPrimitive::Path(path_prim) => {
                if path_prim.segments.is_empty()
                    || (path_prim.fill.is_none() && path_prim.stroke.is_none())
                {
                    continue;
                }
                let fill_alpha = path_prim
                    .fill
                    .map(|f| f.opacity.clamp(0.0, 1.0))
                    .unwrap_or(1.0);
                let stroke_alpha = path_prim
                    .stroke
                    .as_ref()
                    .map(|s| s.opacity.clamp(0.0, 1.0))
                    .unwrap_or(1.0);
                if fill_alpha <= 1e-6 && stroke_alpha <= 1e-6 {
                    continue;
                }

                ops.push(Operation::new("q", vec![]));

                if fill_alpha < 0.9999 || stroke_alpha < 0.9999 {
                    let gs_name = intern_alpha_gstate(&mut gs_alphas, fill_alpha, stroke_alpha);
                    ops.push(Operation::new(
                        "gs",
                        vec![Object::Name(gs_name.into_bytes())],
                    ));
                }

                // Compose element transform in top-left `+Y`-down space with `page_y_flip`.
                // Note: for paths, setting CTM = `page_y_flip * elem_affine` also scales stroke
                // widths uniformly/anisotropically exactly as SVG does!
                let path_ctm = page_y_flip * Affine::new(path_prim.transform.0);
                let [a, b, c, d, e, f] = path_ctm.as_coeffs();
                ops.push(Operation::new(
                    "cm",
                    vec![
                        (a as f32).into(),
                        (b as f32).into(),
                        (c as f32).into(),
                        (d as f32).into(),
                        (e as f32).into(),
                        (f as f32).into(),
                    ],
                ));

                if let Some(fill) = path_prim.fill {
                    ops.push(Operation::new(
                        "rg",
                        vec![
                            (f32::from(fill.rgb[0]) / 255.0).into(),
                            (f32::from(fill.rgb[1]) / 255.0).into(),
                            (f32::from(fill.rgb[2]) / 255.0).into(),
                        ],
                    ));
                }

                if let Some(ref st) = path_prim.stroke {
                    ops.push(Operation::new(
                        "RG",
                        vec![
                            (f32::from(st.rgb[0]) / 255.0).into(),
                            (f32::from(st.rgb[1]) / 255.0).into(),
                            (f32::from(st.rgb[2]) / 255.0).into(),
                        ],
                    ));
                    ops.push(Operation::new(
                        "w",
                        vec![(st.width_pt.max(0.0) as f32).into()],
                    ));
                    ops.push(Operation::new("J", vec![st.line_cap.pdf_code().into()]));
                    ops.push(Operation::new("j", vec![st.line_join.pdf_code().into()]));
                    ops.push(Operation::new(
                        "M",
                        vec![(st.miter_limit.max(1.0) as f32).into()],
                    ));
                    if !st.dash_array_pt.is_empty() {
                        let arr: Vec<Object> = st
                            .dash_array_pt
                            .iter()
                            .map(|&v| (v.max(0.0) as f32).into())
                            .collect();
                        ops.push(Operation::new(
                            "d",
                            vec![Object::Array(arr), (st.dash_offset_pt as f32).into()],
                        ));
                    }
                }

                let mut cur_pt = Point::ORIGIN;
                let mut subpath_start = Point::ORIGIN;
                let mut emitted_geom = false;

                for seg in &path_prim.segments {
                    match *seg {
                        VectorPathSegment::MoveTo([x, y]) => {
                            cur_pt = Point::new(x, y);
                            subpath_start = cur_pt;
                            ops.push(Operation::new(
                                "m",
                                vec![(x as f32).into(), (y as f32).into()],
                            ));
                            emitted_geom = true;
                        }
                        VectorPathSegment::LineTo([x, y]) => {
                            cur_pt = Point::new(x, y);
                            ops.push(Operation::new(
                                "l",
                                vec![(x as f32).into(), (y as f32).into()],
                            ));
                            emitted_geom = true;
                        }
                        VectorPathSegment::QuadTo([qx, qy], [x, y]) => {
                            // Exact quadratic -> cubic Bezier degree elevation for PDF `c`
                            let q = Point::new(qx, qy);
                            let end = Point::new(x, y);
                            let c1 = cur_pt + (2.0 / 3.0) * (q - cur_pt);
                            let c2 = end + (2.0 / 3.0) * (q - end);
                            cur_pt = end;
                            ops.push(Operation::new(
                                "c",
                                vec![
                                    (c1.x as f32).into(),
                                    (c1.y as f32).into(),
                                    (c2.x as f32).into(),
                                    (c2.y as f32).into(),
                                    (end.x as f32).into(),
                                    (end.y as f32).into(),
                                ],
                            ));
                            emitted_geom = true;
                        }
                        VectorPathSegment::CurveTo([c1x, c1y], [c2x, c2y], [x, y]) => {
                            cur_pt = Point::new(x, y);
                            ops.push(Operation::new(
                                "c",
                                vec![
                                    (c1x as f32).into(),
                                    (c1y as f32).into(),
                                    (c2x as f32).into(),
                                    (c2y as f32).into(),
                                    (x as f32).into(),
                                    (y as f32).into(),
                                ],
                            ));
                            emitted_geom = true;
                        }
                        VectorPathSegment::ClosePath => {
                            cur_pt = subpath_start;
                            ops.push(Operation::new("h", vec![]));
                        }
                    }
                }

                if emitted_geom {
                    let paint_op = match (
                        path_prim.fill,
                        path_prim
                            .stroke
                            .as_ref()
                            .filter(|s| s.width_pt > 0.0 && s.opacity > 1e-6),
                    ) {
                        (Some(f), Some(_)) => {
                            if f.even_odd {
                                "B*"
                            } else {
                                "B"
                            }
                        }
                        (Some(f), None) => {
                            if f.even_odd {
                                "f*"
                            } else {
                                "f"
                            }
                        }
                        (None, Some(_)) => "S",
                        (None, None) => "n",
                    };
                    ops.push(Operation::new(paint_op, vec![]));
                }
                ops.push(Operation::new("Q", vec![]));
            }
            VectorPrimitive::Text(txt) => {
                if txt.text.is_empty() || txt.font_size_pt <= 0.0 || txt.opacity <= 1e-6 {
                    continue;
                }
                let (res_name, gid_bytes, em_adv, _) = font_embedder.encode_text(
                    &txt.font_family,
                    txt.bold,
                    txt.italic,
                    &txt.text,
                    font_source,
                )?;
                if gid_bytes.is_empty() {
                    continue;
                }

                let adv_pt = em_adv * txt.font_size_pt;
                let x_aligned = match txt.anchor {
                    VectorTextAnchor::Start => txt.x_pt,
                    VectorTextAnchor::Middle => txt.x_pt - 0.5 * adv_pt,
                    VectorTextAnchor::End => txt.x_pt - adv_pt,
                };

                // Glyph em-space has +Y up; local SVG space has +Y down -> `Affine([1, 0, 0, -1, x_aligned, y_pt])`.
                // Composed with `page_y_flip * elem_transform`, upright text maps cleanly to
                // `[1, 0, 0, 1, x_aligned, height_pt - y_pt]` and rotated text preserves orientation!
                let text_pdf_affine = page_y_flip
                    * Affine::new(txt.transform.0)
                    * Affine::new([1.0, 0.0, 0.0, -1.0, x_aligned, txt.y_pt]);
                let [ta, tb, tc, td, te, tf] = text_pdf_affine.as_coeffs();

                ops.push(Operation::new("q", vec![]));
                let alpha = txt.opacity.clamp(0.0, 1.0);
                if alpha < 0.9999 {
                    let gs_name = intern_alpha_gstate(&mut gs_alphas, alpha, alpha);
                    ops.push(Operation::new(
                        "gs",
                        vec![Object::Name(gs_name.into_bytes())],
                    ));
                }
                ops.push(Operation::new(
                    "rg",
                    vec![
                        (f32::from(txt.fill_rgb[0]) / 255.0).into(),
                        (f32::from(txt.fill_rgb[1]) / 255.0).into(),
                        (f32::from(txt.fill_rgb[2]) / 255.0).into(),
                    ],
                ));
                ops.push(Operation::new("BT", vec![]));
                ops.push(Operation::new(
                    "Tf",
                    vec![
                        Object::Name(res_name.into_bytes()),
                        (txt.font_size_pt as f32).into(),
                    ],
                ));
                ops.push(Operation::new(
                    "Tm",
                    vec![
                        (ta as f32).into(),
                        (tb as f32).into(),
                        (tc as f32).into(),
                        (td as f32).into(),
                        (te as f32).into(),
                        (tf as f32).into(),
                    ],
                ));
                ops.push(Operation::new(
                    "Tj",
                    vec![Object::String(gid_bytes, StringFormat::Hexadecimal)],
                ));
                ops.push(Operation::new("ET", vec![]));
                ops.push(Operation::new("Q", vec![]));
            }
        }
    }

    let content_bytes = Content { operations: ops }
        .encode()
        .map_err(|e| PdfError::Syntax(format!("encode vector PDF content stream: {e}")))?;
    let mut content_stream = Stream::new(Dictionary::new(), content_bytes);
    let _ = content_stream.compress();
    let content_id = doc.add_object(content_stream);

    let embedded_fonts = font_embedder.finalize_into_doc(&mut doc);
    let mut font_res_dict = Dictionary::new();
    for (res_name, font_id) in embedded_fonts {
        font_res_dict.set(res_name.into_bytes(), Object::Reference(font_id));
    }

    let mut resources_dict = Dictionary::new();
    if !font_res_dict.is_empty() {
        resources_dict.set("Font", Object::Dictionary(font_res_dict));
    }
    if !gs_alphas.is_empty() {
        let mut ext_gs_dict = Dictionary::new();
        for (&(ca_fill_q, ca_stroke_q), gs_name) in &gs_alphas {
            let gs_id = doc.add_object(dictionary! {
                "Type" => "ExtGState",
                "ca" => f32::from(ca_fill_q) / 10000.0,
                "CA" => f32::from(ca_stroke_q) / 10000.0,
            });
            ext_gs_dict.set(gs_name.as_bytes().to_vec(), Object::Reference(gs_id));
        }
        resources_dict.set("ExtGState", Object::Dictionary(ext_gs_dict));
    }
    let resources_id = doc.add_object(Object::Dictionary(resources_dict));

    let w_f32 = width_pt as f32;
    let h_f32 = height_pt as f32;
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), w_f32.into(), h_f32.into()],
        "CropBox" => vec![0.into(), 0.into(), w_f32.into(), h_f32.into()],
        "Contents" => content_id,
        "Resources" => resources_id,
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

fn intern_alpha_gstate(
    gs_alphas: &mut BTreeMap<(u16, u16), String>,
    fill_alpha: f64,
    stroke_alpha: f64,
) -> String {
    let fq = (fill_alpha.clamp(0.0, 1.0) * 10000.0).round() as u16;
    let sq = (stroke_alpha.clamp(0.0, 1.0) * 10000.0).round() as u16;
    let next_idx = gs_alphas.len();
    gs_alphas
        .entry((fq, sq))
        .or_insert_with(|| format!("FMGS{next_idx}"))
        .clone()
}

// =============================================================================
// Deterministic Pure-Rust Multi-Glyph Unicode TrueType Synthesizer (for tests & zero-font hosts)
// =============================================================================

/// Build a valid standalone TrueType (`sfnt` `0x00010000`) binary assigning distinct 1-to-1 GIDs
/// to printable ASCII (`0x20..=0x7E`), scientific Unicode symbols (`μ` `U+03BC`, `−` `U+2212`,
/// `±` `U+00B1`, `°` `U+00B0`, `×` `U+00D7`, `Δ` `U+0394`), and any additional BMP characters
/// in `extra_chars`.
pub fn build_minimal_truetype_font_for_chars(
    family: &str,
    postscript: &str,
    weight: u16,
    extra_chars: &[char],
) -> Vec<u8> {
    fn pad4(mut v: Vec<u8>) -> Vec<u8> {
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
        v
    }
    fn checksum(bytes: &[u8]) -> u32 {
        let mut sum = 0u32;
        for chunk in bytes.chunks(4) {
            let mut b = [0u8; 4];
            b[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(b));
        }
        sum
    }

    let upem: u16 = 1000;
    let mut cps: BTreeSet<u16> = (0x0020u16..=0x007Eu16).collect();
    for &sci in &[0x00B0u16, 0x00B1, 0x00D7, 0x0394, 0x03BC, 0x2212] {
        cps.insert(sci);
    }
    for &ch in extra_chars {
        let u = ch as u32;
        if (0x0020..=0xFFFE).contains(&u) {
            cps.insert(u as u16);
        }
    }

    let sorted_cps: Vec<u16> = cps.into_iter().collect();
    let num_glyphs = (1 + sorted_cps.len()) as u16; // GID 0 = .notdef, GID 1..=N = sorted_cps

    // Build `glyf`, long `loca` (indexToLocFormat = 1), and `hmtx`
    let mut glyf: Vec<u8> = Vec::new();
    let mut loca: Vec<u8> = Vec::with_capacity((usize::from(num_glyphs) + 1) * 4);
    let mut hmtx: Vec<u8> = Vec::with_capacity(usize::from(num_glyphs) * 4);

    // GID 0: .notdef (empty outline, advance 500)
    loca.extend_from_slice(&0u32.to_be_bytes());
    hmtx.extend_from_slice(&500u16.to_be_bytes());
    hmtx.extend_from_slice(&0i16.to_be_bytes());

    let is_bold = weight >= 650;
    for &cp in &sorted_cps {
        let start_off = glyf.len() as u32;
        loca.extend_from_slice(&start_off.to_be_bytes());

        if cp == 0x0020 || cp == 0x00A0 {
            // Space: empty contour, advance 278
            hmtx.extend_from_slice(&278u16.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
            continue;
        }

        let ch = char::from_u32(u32::from(cp)).unwrap_or('?');
        let (x_min, y_min, x_max, y_max, adv): (i16, i16, i16, i16, u16) =
            if ch == '\u{2212}' || ch == '-' {
                (60, 260, 520, 340, 584)
            } else if ch.is_ascii_lowercase() || ch == '\u{03BC}' {
                let w = if is_bold { 560 } else { 520 };
                (45, 0, w - 45, 530, w as u16)
            } else {
                let w = if is_bold { 640 } else { 580 };
                (50, 0, w - 50, 715, w as u16)
            };

        // Simple 1-contour 4-point rectangle in `glyf`
        glyf.extend_from_slice(&1i16.to_be_bytes()); // numberOfContours = 1
        glyf.extend_from_slice(&x_min.to_be_bytes());
        glyf.extend_from_slice(&y_min.to_be_bytes());
        glyf.extend_from_slice(&x_max.to_be_bytes());
        glyf.extend_from_slice(&y_max.to_be_bytes());
        glyf.extend_from_slice(&3u16.to_be_bytes()); // endPtsOfContours[0] = 3 (4 points)
        glyf.extend_from_slice(&0u16.to_be_bytes()); // instructionLength = 0
        glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]); // 4 on-curve flags

        let dx = x_max - x_min;
        let dy = y_max - y_min;
        // X deltas: x_min, +dx, +0, -dx
        glyf.extend_from_slice(&x_min.to_be_bytes());
        glyf.extend_from_slice(&dx.to_be_bytes());
        glyf.extend_from_slice(&0i16.to_be_bytes());
        glyf.extend_from_slice(&(-dx).to_be_bytes());
        // Y deltas: y_min, +0, +dy, +0
        glyf.extend_from_slice(&y_min.to_be_bytes());
        glyf.extend_from_slice(&0i16.to_be_bytes());
        glyf.extend_from_slice(&dy.to_be_bytes());
        glyf.extend_from_slice(&0i16.to_be_bytes());

        while !glyf.len().is_multiple_of(4) {
            glyf.push(0);
        }

        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&x_min.to_be_bytes());
    }
    loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

    // Build contiguous segments `(start_cp, end_cp, first_gid)` for Format 4 `cmap`
    let mut segs: Vec<(u16, u16, u16)> = Vec::new();
    for (idx, &cp) in sorted_cps.iter().enumerate() {
        let gid = (idx + 1) as u16;
        if let Some(last) = segs.last_mut()
            && cp == last.1 + 1
        {
            last.1 = cp;
        } else {
            segs.push((cp, cp, gid));
        }
    }
    segs.push((0xFFFF, 0xFFFF, 0)); // Format 4 sentinel

    let seg_count = segs.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let highest_pow2 = 1u16 << (15 - seg_count.leading_zeros() as u16);
    let search_range = highest_pow2 * 2;
    let entry_selector = highest_pow2.trailing_zeros() as u16;
    let range_shift = seg_count_x2 - search_range;
    let f4_len = 16u16 + seg_count * 8;

    let mut cmap = Vec::with_capacity(12 + usize::from(f4_len));
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables = 1
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = 3 (Windows)
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = 1 (Unicode BMP)
    cmap.extend_from_slice(&12u32.to_be_bytes()); // subtable offset = 12
    cmap.extend_from_slice(&4u16.to_be_bytes()); // format 4
    cmap.extend_from_slice(&f4_len.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes()); // language
    cmap.extend_from_slice(&seg_count_x2.to_be_bytes());
    cmap.extend_from_slice(&search_range.to_be_bytes());
    cmap.extend_from_slice(&entry_selector.to_be_bytes());
    cmap.extend_from_slice(&range_shift.to_be_bytes());
    for &(_, end_cp, _) in &segs {
        cmap.extend_from_slice(&end_cp.to_be_bytes());
    }
    cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(start_cp, _, _) in &segs {
        cmap.extend_from_slice(&start_cp.to_be_bytes());
    }
    for &(start_cp, _, first_gid) in &segs {
        let delta = if start_cp == 0xFFFF {
            1i16
        } else {
            (i32::from(first_gid) - i32::from(start_cp)) as i16
        };
        cmap.extend_from_slice(&delta.to_be_bytes());
    }
    for _ in &segs {
        cmap.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset = 0
    }

    // `head` (54 bytes, indexToLocFormat = 1 for 32-bit `loca`)
    let mut head = Vec::with_capacity(54);
    head.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    head.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    head.extend_from_slice(&0u32.to_be_bytes());
    head.extend_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head.extend_from_slice(&0x000Bu16.to_be_bytes());
    head.extend_from_slice(&upem.to_be_bytes());
    head.extend_from_slice(&0i64.to_be_bytes());
    head.extend_from_slice(&0i64.to_be_bytes());
    head.extend_from_slice(&0i16.to_be_bytes());
    head.extend_from_slice(&(-200i16).to_be_bytes());
    head.extend_from_slice(&700i16.to_be_bytes());
    head.extend_from_slice(&800i16.to_be_bytes());
    head.extend_from_slice(&(if is_bold { 1u16 } else { 0u16 }).to_be_bytes());
    head.extend_from_slice(&8u16.to_be_bytes());
    head.extend_from_slice(&2i16.to_be_bytes());
    head.extend_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = 1 (long)
    head.extend_from_slice(&0i16.to_be_bytes());

    // `hhea` (36 bytes)
    let mut hhea = Vec::with_capacity(36);
    hhea.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea.extend_from_slice(&800i16.to_be_bytes());
    hhea.extend_from_slice(&(-200i16).to_be_bytes());
    hhea.extend_from_slice(&0i16.to_be_bytes());
    hhea.extend_from_slice(&640u16.to_be_bytes());
    hhea.extend_from_slice(&0i16.to_be_bytes());
    hhea.extend_from_slice(&0i16.to_be_bytes());
    hhea.extend_from_slice(&600i16.to_be_bytes());
    hhea.extend_from_slice(&1i16.to_be_bytes());
    hhea.extend_from_slice(&0i16.to_be_bytes());
    hhea.extend_from_slice(&0i16.to_be_bytes());
    hhea.extend_from_slice(&[0u8; 8]);
    hhea.extend_from_slice(&0i16.to_be_bytes());
    hhea.extend_from_slice(&num_glyphs.to_be_bytes());

    // `maxp` v1.0 (32 bytes)
    let mut maxp = Vec::with_capacity(32);
    maxp.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp.extend_from_slice(&num_glyphs.to_be_bytes());
    maxp.extend_from_slice(&4u16.to_be_bytes());
    maxp.extend_from_slice(&1u16.to_be_bytes());
    maxp.extend_from_slice(&[0u8; 22]);

    // `OS/2` v2 (96 bytes so `sCapHeight` at 88..90 is populated!)
    let mut os2 = vec![0u8; 96];
    os2[0..2].copy_from_slice(&2u16.to_be_bytes()); // version 2
    os2[4..6].copy_from_slice(&weight.to_be_bytes()); // usWeightClass
    os2[6..8].copy_from_slice(&5u16.to_be_bytes()); // usWidthClass = Normal
    os2[62..64].copy_from_slice(&(if is_bold { 0x0020u16 } else { 0x0040u16 }).to_be_bytes());
    os2[68..70].copy_from_slice(&800i16.to_be_bytes()); // sTypoAscender
    os2[70..72].copy_from_slice(&(-200i16).to_be_bytes()); // sTypoDescender
    os2[86..88].copy_from_slice(&530i16.to_be_bytes()); // sxHeight
    os2[88..90].copy_from_slice(&715i16.to_be_bytes()); // sCapHeight

    // `post` v3.0 (32 bytes)
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());

    // `name` table (UTF-16BE Windows platformID=3, encodingID=1)
    let fam_u16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let ps_u16: Vec<u8> = postscript
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    let mut name = Vec::new();
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&2u16.to_be_bytes());
    name.extend_from_slice(&(6u16 + 2 * 12).to_be_bytes());
    // Family (nameID = 1)
    name.extend_from_slice(&3u16.to_be_bytes());
    name.extend_from_slice(&1u16.to_be_bytes());
    name.extend_from_slice(&0x0409u16.to_be_bytes());
    name.extend_from_slice(&1u16.to_be_bytes());
    name.extend_from_slice(&(fam_u16.len() as u16).to_be_bytes());
    name.extend_from_slice(&0u16.to_be_bytes());
    // PostScript (nameID = 6)
    name.extend_from_slice(&3u16.to_be_bytes());
    name.extend_from_slice(&1u16.to_be_bytes());
    name.extend_from_slice(&0x0409u16.to_be_bytes());
    name.extend_from_slice(&6u16.to_be_bytes());
    name.extend_from_slice(&(ps_u16.len() as u16).to_be_bytes());
    name.extend_from_slice(&(fam_u16.len() as u16).to_be_bytes());
    name.extend_from_slice(&fam_u16);
    name.extend_from_slice(&ps_u16);

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"OS/2", os2),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&128u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&32u16.to_be_bytes());

    let mut offset = 12usize + tables.len() * 16;
    let mut blobs = Vec::with_capacity(tables.len());
    for (tag, raw) in &tables {
        let len = raw.len() as u32;
        let padded = pad4(raw.clone());
        let csum = checksum(&padded);
        out.extend_from_slice(tag);
        out.extend_from_slice(&csum.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        offset += padded.len();
        blobs.push(padded);
    }
    for blob in blobs {
        out.extend_from_slice(&blob);
    }
    out
}

#[cfg(test)]
mod revision_tests {
    //! Regression tests for the stamper's safety guards.
    use super::*;
    use lopdf::{Stream, dictionary};

    fn one_page_doc(content: &[u8]) -> (LopdfDoc, ObjectId) {
        let mut doc = LopdfDoc::with_version("1.4");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        (doc, page_id)
    }

    #[test]
    fn save_replaces_a_binary_mark_lopdf_would_reject() {
        // R's `pdf()` device leaves ASCII bytes in the header comment.
        let (mut doc, _) = one_page_doc(b"0 0 m 10 10 l S");
        doc.binary_mark = vec![0xE2, 0xE3, 0xCF, 0xD3, b'\\', b'r'];
        let bytes = save_document_bytes(&mut doc).expect("save must succeed");
        let reloaded = LopdfDoc::load_mem(&bytes).expect("reload");
        assert_eq!(reloaded.get_pages().len(), 1);
    }

    #[test]
    fn strict_decode_accepts_complete_streams_and_rejects_unparsed_tails() {
        let (doc, page_id) = one_page_doc(b"q 1 0 0 RG 0 0 m 10 10 l S Q");
        let content = decode_page_content_strict(&doc, page_id).expect("complete stream");
        assert_eq!(
            content.operations.last().map(|o| o.operator.as_str()),
            Some("Q")
        );

        // Whatever lopdf does with the tail (error or silent stop), the page must not be
        // treated as fully parsed, because re-encoding would drop what follows.
        let (doc, page_id) =
            one_page_doc(b"1 0 0 RG 0 0 m 10 10 l S \x00\x01 @@@ 5 5 m 9 9 l S ~~");
        assert!(decode_page_content_strict(&doc, page_id).is_err());

        let (doc, page_id) = one_page_doc(b"");
        assert!(
            decode_page_content_strict(&doc, page_id)
                .expect("empty page")
                .operations
                .is_empty()
        );
    }

    #[test]
    fn filled_shapes_contribute_their_colours_but_page_backgrounds_do_not() {
        // A white page-sized background, then a red and a green bar with no outlines: the
        // colour-blind check used to see no colours at all in a chart like this.
        let (mut doc, _) = one_page_doc(
            b"1 1 1 rg 0 0 200 100 re f 1 0 0 rg 20 10 30 60 re f 0 0.65 0 rg 70 10 30 40 re f",
        );
        let bytes = save_document_bytes(&mut doc).expect("save");
        let report = crate::inspector::inspect_pdf_bytes(&bytes).expect("inspect");
        let mut fills: Vec<[u8; 4]> = report.fill_colors.iter().map(|f| f.rgba).collect();
        fills.sort_unstable();
        assert_eq!(fills, vec![[0, 166, 0, 255], [255, 0, 0, 255]]);

        let model = crate::model_bridge::inspection_to_figure_model(&report, &bytes);
        assert_eq!(model.colors.iter().filter(|c| c.used_in_fills).count(), 2);
    }

    #[test]
    fn min_stroke_is_raised_only_on_targets_and_measured_where_painted() {
        // Stroke 0: 0.5 w set outside a 0.2 scale, painted inside it -> prints at 0.1 pt.
        // Stroke 1: a 0.1 pt hairline that is NOT targeted and must stay as it is.
        // Stroke 2: 1 pt, targeted but already wide enough.
        let (mut doc, page_id) = one_page_doc(
            b"0.5 w q 0.2 0 0 0.2 0 0 cm 10 10 m 400 10 l S Q 0.1 w 10 30 m 90 30 l S 1 w 10 50 m 90 50 l S",
        );
        let changed =
            enforce_min_stroke_on_targets(&mut doc, page_id, &[Some(0.25), None, Some(0.25)])
                .expect("enforce");
        assert!(changed);

        let bytes = save_document_bytes(&mut doc).expect("save");
        let report = crate::inspector::inspect_pdf_bytes(&bytes).expect("inspect");
        let widths: Vec<f64> = report
            .strokes
            .iter()
            .map(|s| s.effective_width_pt)
            .collect();
        assert_eq!(widths.len(), 3);
        assert!(
            (widths[0] - 0.25).abs() < 1e-3,
            "targeted thin stroke: {}",
            widths[0]
        );
        assert!(
            (widths[1] - 0.1).abs() < 1e-3,
            "untargeted hairline changed: {}",
            widths[1]
        );
        assert!(
            (widths[2] - 1.0).abs() < 1e-3,
            "wide stroke changed: {}",
            widths[2]
        );

        // A page whose stroking operators cannot be matched one to one is left untouched.
        let (mut doc, page_id) = one_page_doc(b"0.1 w 10 30 m 90 30 l S");
        assert!(
            !enforce_min_stroke_on_targets(&mut doc, page_id, &[Some(0.25), None]).expect("ok")
        );
    }

    #[test]
    fn strokes_inside_a_form_xobject_are_counted_so_later_strokes_keep_their_place() {
        // Page: thin stroke, then a form that draws one stroke of its own, then another thin
        // stroke. The inspector reports three strokes in that order. Real Illustrator files
        // look like this, and without counting the form's stroke nothing could be matched.
        let (mut doc, page_id) =
            one_page_doc(b"0.1 w 10 10 m 90 10 l S /Fm1 Do 0.1 w 10 50 m 90 50 l S");
        let form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            },
            b"0.1 w 10 30 m 90 30 l S".to_vec(),
        ));
        if let Ok(Object::Dictionary(page)) = doc.get_object_mut(page_id) {
            page.set(
                "Resources",
                dictionary! { "XObject" => dictionary! { "Fm1" => Object::Reference(form_id) } },
            );
        }

        // Target the first and the third stroke; the form's own stroke is out of reach.
        let changed =
            enforce_min_stroke_on_targets(&mut doc, page_id, &[Some(0.25), None, Some(0.25)])
                .expect("enforce");
        assert!(changed, "page strokes must be matched across the form");

        let bytes = save_document_bytes(&mut doc).expect("save");
        let report = crate::inspector::inspect_pdf_bytes(&bytes).expect("inspect");
        let widths: Vec<f64> = report
            .strokes
            .iter()
            .map(|s| s.effective_width_pt)
            .collect();
        assert_eq!(widths.len(), 3);
        assert!(
            (widths[0] - 0.25).abs() < 1e-3,
            "first page stroke: {}",
            widths[0]
        );
        assert!(
            (widths[1] - 0.1).abs() < 1e-3,
            "stroke inside the form changed: {}",
            widths[1]
        );
        assert!(
            (widths[2] - 0.25).abs() < 1e-3,
            "page stroke after the form: {}",
            widths[2]
        );
    }

    #[test]
    fn last_content_token_ignores_trailing_whitespace_and_delimiters() {
        assert_eq!(last_content_token(b"0 0 m\n10 10 l\nS\n\n"), b"S");
        assert_eq!(last_content_token(b"BT (abc)Tj"), b"Tj");
        assert_eq!(last_content_token(b"[(a) 10 (b)]TJ ET "), b"ET");
        assert_eq!(last_content_token(b"   "), b"");
    }
}
