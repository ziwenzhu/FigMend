use std::collections::BTreeMap;

use figmend_model::{
    Artboard, ArtboardMm, ArtboardRect, ArtboardVariantHint, ColorMode, ColorSpec, ColorUsage,
    EffectivePt, FigureFingerprint, FigureModel, FontEncodingClass, FontWeight, LocalPt,
    ModelSource, Panel, Placement, Ppi, RasterClass, RasterItem, StrokeItem, TextRole, TextRun,
    Transform2D, strip_pdf_subset_prefix,
};

use crate::geometry::RectMm;
use crate::inspector::{
    ExtractedRasterImage, ExtractedTextRun, PdfColorSpace, PdfFontInfo, PdfInspectionReport,
};

/// Horizontal spacing in millimeters placed between consecutive PDF pages when projecting a
/// multi-page PDF into [`FigureModel`]'s unified 2D multi-artboard coordinate space.
pub const MULTI_PAGE_GAP_MM: f64 = 50.0;

/// Convert a [`PdfInspectionReport`] (`&PdfInspection`) and its raw source bytes into a
/// normalized multi-artboard [`FigureModel`] (`ModelSource::PdfFallback`).
pub fn inspection_to_figure_model(
    inspection: &PdfInspectionReport,
    source_bytes: &[u8],
) -> FigureModel {
    inspection_to_figure_model_with_source(inspection, source_bytes, ModelSource::PdfFallback)
}

/// Convert a [`PdfInspectionReport`] into a [`FigureModel`] tagged with a specific [`ModelSource`].
pub fn inspection_to_figure_model_with_source(
    inspection: &PdfInspectionReport,
    source_bytes: &[u8],
    source: ModelSource,
) -> FigureModel {
    // 1. Map pages -> disjoint Artboards in global `+Y`-down `ArtboardMm` space
    let mut artboards = Vec::with_capacity(inspection.pages.len());
    let mut page_x_offsets_mm = Vec::with_capacity(inspection.pages.len());
    let mut cursor_x_mm = 0.0f64;

    for page in &inspection.pages {
        let eb = page.effective_artboard_mm();
        page_x_offsets_mm.push(cursor_x_mm);
        let rect = ArtboardRect::from_xywh_mm(cursor_x_mm, 0.0, eb.width_mm, eb.height_mm);
        let mut ab = Artboard::new(page.page_index, page.label.clone(), rect);
        if ab.variant_hint.is_none() {
            ab.variant_hint = infer_variant_from_page_texts(page.page_index, &inspection.texts);
        }
        cursor_x_mm += eb.width_mm + MULTI_PAGE_GAP_MM;
        artboards.push(ab);
    }

    // Build font lookup by stripped name and raw base_font
    let mut font_by_name: BTreeMap<String, &PdfFontInfo> = BTreeMap::new();
    for f in &inspection.fonts {
        font_by_name.insert(f.base_font.to_ascii_lowercase(), f);
        font_by_name.insert(f.stripped_name.to_ascii_lowercase(), f);
    }

    // 2. Map strokes -> `StrokeItem` (needed before text role classification so axis lines inform ticks/titles!)
    #[derive(Default)]
    struct ColorAccum {
        count: usize,
        in_strokes: bool,
        in_fills: bool,
    }
    let mut strokes = Vec::with_capacity(inspection.strokes.len());
    let mut color_counts: BTreeMap<(u8, u8, u8, Option<usize>), ColorAccum> = BTreeMap::new();

    for (idx, s) in inspection.strokes.iter().enumerate() {
        let x_off = page_x_offsets_mm.get(s.page_index).copied().unwrap_or(0.0);
        // Shift relative to the page's effective crop/trim/art box origin
        let page_eb = inspection
            .pages
            .get(s.page_index)
            .map(|p| p.effective_artboard_mm())
            .unwrap_or_default();
        let bounds = shift_rect_mm(s.bounds_mm, x_off - page_eb.x_mm, -page_eb.y_mm);
        let placement = bounds.classify_placement(&artboards);

        let stroke_color = s.stroke_rgba.map(|[r, g, b, _]| {
            let entry = color_counts
                .entry((r, g, b, placement.artboard_index()))
                .or_default();
            entry.count += 1;
            entry.in_strokes = true;
            ColorSpec::Rgb { r, g, b }
        });

        let is_background_rect = is_full_artboard_rect(&bounds, &artboards, placement);

        strokes.push(StrokeItem {
            id: Some(format!("pdf_stroke_{idx}")),
            local_width: LocalPt::new(s.local_width_pt),
            effective_width: EffectivePt::new(s.effective_width_pt),
            transform: Transform2D(s.ctm.0),
            bounds,
            placement,
            stroke_color,
            fill_color: None,
            anchor_count: s.anchor_count,
            subpath_count: usize::from(s.anchor_count > 0),
            is_clipping_mask: false,
            is_background_rect,
            panel_id: None,
            layer_path: Vec::new(),
            note: None,
        });
    }

    // 2b. Fill colours of filled shapes join the colour census (each page is one artboard).
    for fill in &inspection.fill_colors {
        let [r, g, b, _] = fill.rgba;
        let entry = color_counts
            .entry((r, g, b, Some(fill.page_index)))
            .or_default();
        entry.count += fill.path_count;
        entry.in_fills = true;
    }

    // 3. Map XObject rasters -> `RasterItem`
    let mut rasters = Vec::with_capacity(inspection.rasters.len());
    for (idx, r) in inspection.rasters.iter().enumerate() {
        let x_off = page_x_offsets_mm.get(r.page_index).copied().unwrap_or(0.0);
        let page_eb = inspection
            .pages
            .get(r.page_index)
            .map(|p| p.effective_artboard_mm())
            .unwrap_or_default();
        let bounds = shift_rect_mm(r.bounds_mm, x_off - page_eb.x_mm, -page_eb.y_mm);
        let placement = bounds.classify_placement(&artboards);

        let class = classify_raster_heuristically(r);
        let color_mode = match r.channels {
            1 | 2 => ColorMode::Grayscale,
            _ => ColorMode::Rgb,
        };

        rasters.push(RasterItem {
            id: Some(format!("pdf_raster_{idx}")),
            width_px: r.raw_width_px,
            height_px: r.raw_height_px,
            blake3_hex: r.blake3_pixel_hash.clone(),
            effective_ppi: Ppi::new(r.effective_ppi_min),
            class,
            class_confirmed: false,
            color_mode,
            icc_profile_name: None,
            is_embedded: true,
            source_path: None,
            transform: Transform2D(r.ctm.0),
            bounds,
            placement,
            panel_id: None,
            layer_path: Vec::new(),
            note: None,
        });
    }

    // 4. Map PDF text runs -> `TextRun`
    let mut texts = Vec::with_capacity(inspection.texts.len());
    for (idx, t) in inspection.texts.iter().enumerate() {
        let x_off = page_x_offsets_mm.get(t.page_index).copied().unwrap_or(0.0);
        let page_eb = inspection
            .pages
            .get(t.page_index)
            .map(|p| p.effective_artboard_mm())
            .unwrap_or_default();
        let bounds = shift_rect_mm(t.bounds_mm, x_off - page_eb.x_mm, -page_eb.y_mm);
        let placement = bounds.classify_placement(&artboards);

        let raw_font = t.font_postscript_name.as_deref().unwrap_or(if t.is_type3 {
            "Type3"
        } else {
            "Unknown"
        });
        let stripped = strip_pdf_subset_prefix(raw_font);
        let matched_font = font_by_name
            .get(&raw_font.to_ascii_lowercase())
            .or_else(|| font_by_name.get(&stripped.to_ascii_lowercase()))
            .copied();

        let family = matched_font
            .and_then(|f| f.embedded_metrics.as_ref())
            .and_then(|m| m.family_name.clone())
            // A subset font's own name table can carry the random six-letter subset tag
            // ("CEFZQO+Arial-BoldMT"); it differs on every export and is not part of the family.
            .map(|name| normalize_font_family_name(strip_pdf_subset_prefix(&name)))
            .unwrap_or_else(|| normalize_font_family_name(stripped));

        let encoding_class = if let Some(mf) = matched_font {
            if mf.is_latex_math {
                FontEncodingClass::LatexMath
            } else if mf.is_symbol_or_dingbats {
                let low = mf.stripped_name.to_ascii_lowercase();
                if low.contains("dingbat") {
                    FontEncodingClass::ZapfDingbats
                } else {
                    FontEncodingClass::AdobeSymbol
                }
            } else {
                FontEncodingClass::from_font_name(&mf.base_font)
            }
        } else {
            FontEncodingClass::from_font_name(raw_font)
        };

        let (weight, italic) = infer_weight_and_italic(raw_font, matched_font);
        let font_embedded = matched_font.map(|f| f.embedded);
        let is_type3_font = t.is_type3 || matched_font.is_some_and(|f| f.is_type3);

        let fill_color = t.fill_rgba.map(|[r, g, b, _]| {
            let entry = color_counts
                .entry((r, g, b, placement.artboard_index()))
                .or_default();
            entry.count += 1;
            entry.in_fills = true;
            ColorSpec::Rgb { r, g, b }
        });

        // Roles are decided per visual line once the pieces are joined (see below).
        let role = TextRole::Unknown;

        texts.push(TextRun {
            id: Some(format!("pdf_text_{idx}")),
            content: t.text.clone(),
            font_family: family,
            postscript_name: t.font_postscript_name.clone(),
            weight,
            italic,
            encoding_class,
            notdef_count: t.notdef_count,
            font_embedded,
            is_type3_font,
            is_outlined: false,
            local_size: LocalPt::new(t.effective_size_pt),
            effective_size: EffectivePt::new(t.effective_size_pt),
            transform: Transform2D(t.ctm.0),
            bounds,
            placement,
            role,
            line_id: None,
            fill_color,
            panel_id: None,
            layer_path: Vec::new(),
            note: None,
        });
    }

    // 4b. Illustrator and other writers emit a line of text as many short runs, often one per
    // glyph. Join them back into lines first; a role only means something for a whole line.
    figmend_model::assign_text_line_ids(&mut texts);
    assign_roles_per_line(&mut texts, &strokes);

    // 5. Detect plot groups / regions -> `Panel`s per artboard & link `panel_id`
    let panels = detect_panels_and_assign_items(&artboards, &mut texts, &mut strokes, &mut rasters);

    // 6. Build ColorUsage + document ColorMode
    let (document_color_mode, icc_profile_name) =
        summarize_document_color_mode(&inspection.color_spaces);
    let colors: Vec<ColorUsage> = color_counts
        .into_iter()
        .map(|((r, g, b, ab_idx), acc)| ColorUsage {
            color: ColorSpec::Rgb { r, g, b },
            color_mode: ColorMode::Rgb,
            icc_profile: icc_profile_name.clone(),
            usage_count: acc.count,
            artboard_index: ab_idx,
            panel_id: None,
            used_in_strokes: acc.in_strokes,
            used_in_fills: acc.in_fills,
        })
        .collect();

    let total_items = texts.len() + strokes.len() + rasters.len();
    let fingerprint =
        FigureFingerprint::from_file_bytes(source_bytes, artboards.len(), total_items);

    FigureModel {
        artboards,
        raster_effects_dpi: None,
        texts,
        strokes,
        rasters,
        colors,
        document_color_mode,
        icc_profile_name,
        panels,
        fingerprint,
        source,
    }
}

fn shift_rect_mm(r: RectMm, dx_mm: f64, dy_mm: f64) -> ArtboardRect {
    ArtboardRect::from_xywh_mm(r.x_mm + dx_mm, r.y_mm + dy_mm, r.width_mm, r.height_mm)
}

fn infer_variant_from_page_texts(
    page_index: usize,
    texts: &[ExtractedTextRun],
) -> Option<ArtboardVariantHint> {
    for t in texts.iter().filter(|t| t.page_index == page_index) {
        let low = t.text.to_ascii_lowercase();
        if low.contains("extended data") {
            return Some(ArtboardVariantHint::ExtendedData);
        }
        if low.contains("graphical abstract") {
            return Some(ArtboardVariantHint::GraphicalAbstract);
        }
        if low.contains("supplementary") || low.starts_with("fig. s") || low.starts_with("figure s")
        {
            return Some(ArtboardVariantHint::Supplementary);
        }
    }
    None
}

fn is_full_artboard_rect(
    bounds: &ArtboardRect,
    artboards: &[Artboard],
    placement: Placement,
) -> bool {
    let Some(ab_idx) = placement.artboard_index() else {
        return false;
    };
    let Some(ab) = artboards.iter().find(|a| a.index == ab_idx) else {
        return false;
    };
    let ab_area = ab.rect.area_mm2();
    ab_area > 0.0 && (bounds.area_mm2() / ab_area) >= 0.95
}

fn classify_raster_heuristically(r: &ExtractedRasterImage) -> RasterClass {
    if r.is_stencil_mask {
        RasterClass::LineArt
    } else {
        // Research-integrity default: treat continuous-tone grayscale/RGB rasters conservatively
        // as experimental `DataImage` (never traced without explicit user confirmation).
        RasterClass::DataImage
    }
}

fn normalize_font_family_name(stripped: &str) -> String {
    let base = stripped
        .split('-')
        .next()
        .unwrap_or(stripped)
        .trim_end_matches("MT")
        .trim_end_matches("PS");
    if base.is_empty() {
        stripped.to_string()
    } else {
        base.to_string()
    }
}

fn infer_weight_and_italic(raw_name: &str, font_info: Option<&PdfFontInfo>) -> (FontWeight, bool) {
    let lower = raw_name.to_ascii_lowercase();
    let mut italic = lower.contains("italic") || lower.contains("oblique") || lower.ends_with("it");
    let mut weight = if lower.contains("black") || lower.contains("heavy") {
        FontWeight::Black
    } else if lower.contains("semibold") || lower.contains("demibold") {
        FontWeight::SemiBold
    } else if lower.contains("bold") || lower.ends_with("-bd") {
        FontWeight::Bold
    } else if lower.contains("medium") {
        FontWeight::Medium
    } else if lower.contains("light") || lower.contains("thin") {
        FontWeight::Light
    } else {
        FontWeight::Regular
    };

    if let Some(metrics) = font_info.and_then(|f| f.embedded_metrics.as_ref()) {
        if metrics.is_italic {
            italic = true;
        }
        weight = match metrics.weight {
            0..=349 => FontWeight::Light,
            350..=449 => weight,
            450..=549 => FontWeight::Medium,
            550..=649 => FontWeight::SemiBold,
            650..=849 => FontWeight::Bold,
            _ => FontWeight::Black,
        };
    }

    (weight, italic)
}

/// Index ranges of `texts` that share a `line_id` (consecutive by construction).
fn line_ranges(texts: &[TextRun]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for i in 1..=texts.len() {
        if i == texts.len()
            || texts[i].line_id != texts[start].line_id
            || texts[i].line_id.is_none()
        {
            ranges.push(start..i);
            start = i;
        }
    }
    ranges
}

/// A single letter, optionally wrapped as `(a)`, `a)` or `a.`: the only shapes a panel label takes.
fn panel_label_letter(s: &str) -> Option<(char, &'static str)> {
    let s = s.trim();
    let (core, style) = if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        (inner, "(a)")
    } else if let Some(inner) = s.strip_suffix(')') {
        (inner, "a)")
    } else if let Some(inner) = s.strip_suffix('.') {
        (inner, "a.")
    } else {
        (s, "a")
    };
    let mut chars = core.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_alphabetic() => Some((ch, style)),
        _ => None,
    }
}

/// Decides each line's role, then picks the panel labels as a consistent set.
fn assign_roles_per_line(texts: &mut [TextRun], strokes: &[StrokeItem]) {
    struct LineInfo {
        range: std::ops::Range<usize>,
        merged: TextRun,
    }
    let lines: Vec<LineInfo> = line_ranges(texts)
        .into_iter()
        .map(|range| {
            let pieces: Vec<&TextRun> = texts[range.clone()].iter().collect();
            LineInfo {
                merged: figmend_model::merge_text_line_pieces(&pieces),
                range,
            }
        })
        .collect();

    let mut roles: Vec<TextRole> = lines
        .iter()
        .map(|line| classify_line_role(&line.merged, strokes))
        .collect();

    // Panel labels are chosen per artboard as the one group of same-styled single letters that
    // forms an alphabetical run from `a`. A lone capital in an axis label, a genotype or an
    // amino-acid code is therefore never mistaken for a label.
    let mut artboard_ids: Vec<usize> = lines
        .iter()
        .filter_map(|l| l.merged.placement.artboard_index())
        .collect();
    artboard_ids.sort_unstable();
    artboard_ids.dedup();

    for ab in artboard_ids {
        let on_ab: Vec<usize> = (0..lines.len())
            .filter(|&i| lines[i].merged.placement.artboard_index() == Some(ab))
            .collect();
        let mut sizes: Vec<f64> = on_ab
            .iter()
            .filter(|&&i| !lines[i].merged.content.trim().is_empty())
            .map(|&i| lines[i].merged.effective_size.value())
            .collect();
        if sizes.is_empty() {
            continue;
        }
        sizes.sort_by(f64::total_cmp);
        let median_size = sizes[sizes.len() / 2];

        // key: (size in quarter points, bold, uppercase, wrapper style)
        type GroupKey = (i64, bool, bool, &'static str);
        let mut groups: BTreeMap<GroupKey, Vec<(usize, char)>> = BTreeMap::new();
        for &i in &on_ab {
            let run = &lines[i].merged;
            let [a, b, ..] = run.transform.0;
            let upright = b.abs() <= 0.2 * a.abs().max(1e-9);
            if !upright {
                continue;
            }
            if let Some((letter, style)) = panel_label_letter(&run.content) {
                let key = (
                    (run.effective_size.value() * 4.0).round() as i64,
                    run.weight.is_bold(),
                    letter.is_ascii_uppercase(),
                    style,
                );
                groups
                    .entry(key)
                    .or_default()
                    .push((i, letter.to_ascii_lowercase()));
            }
        }

        // (letters in sequence from `a`, size key, members)
        type BestGroup<'a> = (usize, i64, &'a Vec<(usize, char)>);
        let mut best: Option<BestGroup<'_>> = None;
        for (key, members) in &groups {
            let size = key.0 as f64 / 4.0;
            let bold = key.1;
            let run_from_a = (b'a'..=b'z')
                .take_while(|&c| members.iter().any(|&(_, l)| l == c as char))
                .count();
            let prominent = bold || size >= median_size - 0.01;
            // Stands out from body text on its own: clearly larger, bold and larger, or
            // wrapped like `(a)`.
            let strong = size >= 1.25 * median_size || (bold && size > median_size) || key.3 != "a";
            let distinct = {
                let mut letters: Vec<char> = members.iter().map(|&(_, l)| l).collect();
                letters.sort_unstable();
                letters.dedup();
                letters.len()
            };
            let qualifies = match run_from_a {
                0 => false,
                // Only `a` is in sequence: accept a lone `a`, or a broken set such as
                // `(A)`, `(C)` (so the gap is reported), but only when the letters stand out.
                1 => strong && (members.len() == 1 || distinct >= 2),
                _ => prominent,
            };
            if qualifies && best.is_none_or(|(n, s, _)| (run_from_a, key.0) > (n, s)) {
                best = Some((run_from_a, key.0, members));
            }
        }
        if let Some((_, _, members)) = best {
            for &(i, _) in members {
                roles[i] = TextRole::PanelLabel;
            }
        }
    }

    for (line, role) in lines.iter().zip(roles) {
        for run in &mut texts[line.range.clone()] {
            run.role = role;
        }
    }
}

/// Role of one whole line of text, panel labels aside (those are chosen as a set).
fn classify_line_role(run: &TextRun, strokes: &[StrokeItem]) -> TextRole {
    let s = run.content.trim();
    if s.is_empty() {
        return TextRole::Unknown;
    }
    let bounds = &run.bounds;
    let placement = run.placement;
    let weight = run.weight;
    let size_pt = run.effective_size.value();

    // 2. Significance / statistical annotation (`*`, `**`, `***`, `n.s.`, `p < 0.05`)
    if s.chars().all(|c| c == '*')
        || s.eq_ignore_ascii_case("ns")
        || s.eq_ignore_ascii_case("n.s.")
        || s.starts_with("p <")
        || s.starts_with("p =")
        || s.starts_with("P <")
        || s.starts_with("P =")
    {
        return TextRole::Annotation;
    }

    // 3. Numeric tick label heuristic
    if is_numeric_tick_string(s) {
        return TextRole::TickLabel;
    }

    // 4. Rotated (~90 deg) multi-character run -> Y-axis title (`|b| > 2 * |a|` and `|c| > 2 * |d|`)
    let [a, b, c, d, _, _] = run.transform.0;
    let is_rotated_90 = b.abs() > a.abs() * 2.0 && c.abs() > d.abs() * 2.0;
    if is_rotated_90 && s.chars().count() >= 2 {
        return TextRole::AxisTitle;
    }

    // 5. Axis title with units `(ms)`, `(μM)`, `(%)` or adjacent to an axis line
    if (s.contains('(') && s.contains(')')) || near_axis_stroke(bounds, strokes, placement) {
        return TextRole::AxisTitle;
    }

    if size_pt >= 9.0 && weight.is_bold() {
        return TextRole::Title;
    }

    TextRole::Body
}

fn is_numeric_tick_string(s: &str) -> bool {
    let trimmed = s.trim_end_matches('%');
    if trimmed.is_empty() || trimmed.len() > 12 {
        return false;
    }
    let mut has_digit = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            has_digit = true;
        } else if !matches!(
            ch,
            '-' | '\u{2212}'
                | '+'
                | '.'
                | ','
                | 'e'
                | 'E'
                | '^'
                | '\u{2070}'
                | '\u{00B9}'
                | '\u{00B2}'
                | '\u{00B3}'
                | '\u{2074}'..='\u{2079}' | '\u{207B}'
        ) {
            return false;
        }
    }
    has_digit
}

fn near_axis_stroke(bounds: &ArtboardRect, strokes: &[StrokeItem], placement: Placement) -> bool {
    let Some(ab_idx) = placement.artboard_index() else {
        return false;
    };
    for st in strokes {
        if st.placement.artboard_index() != Some(ab_idx) || st.is_background_rect {
            continue;
        }
        let w = st.bounds.width().0;
        let h = st.bounds.height().0;
        if w >= 12.0 || h >= 12.0 {
            let expanded = ArtboardRect::from_mm(
                st.bounds.left.0 - 8.0,
                st.bounds.top.0 - 8.0,
                st.bounds.right.0 + 8.0,
                st.bounds.bottom.0 + 8.0,
            );
            if expanded.intersects(bounds) {
                return true;
            }
        }
    }
    false
}

fn detect_panels_and_assign_items(
    artboards: &[Artboard],
    texts: &mut [TextRun],
    strokes: &mut [StrokeItem],
    rasters: &mut [RasterItem],
) -> Vec<Panel> {
    let mut panels = Vec::new();

    for ab in artboards {
        // Seed candidate plot frames from medium/large non-background stroke boxes or rasters on this artboard
        let mut seed_boxes: Vec<(ArtboardRect, Option<ArtboardRect>)> = Vec::new();

        for st in strokes.iter() {
            if st.placement.artboard_index() != Some(ab.index) || st.is_background_rect {
                continue;
            }
            let w = st.bounds.width().0;
            let h = st.bounds.height().0;
            if w >= 15.0 && h >= 10.0 {
                let outer = ArtboardRect::from_mm(
                    (st.bounds.left.0 - 12.0).max(ab.rect.left.0),
                    (st.bounds.top.0 - 8.0).max(ab.rect.top.0),
                    (st.bounds.right.0 + 6.0).min(ab.rect.right.0),
                    (st.bounds.bottom.0 + 10.0).min(ab.rect.bottom.0),
                );
                if !seed_boxes
                    .iter()
                    .any(|(existing, _)| existing.iou(&outer) > 0.35)
                {
                    seed_boxes.push((outer, Some(st.bounds)));
                }
            }
        }

        for ras in rasters.iter() {
            if ras.placement.artboard_index() != Some(ab.index) {
                continue;
            }
            if ras.bounds.width().0 >= 3.0
                && ras.bounds.height().0 >= 3.0
                && !seed_boxes
                    .iter()
                    .any(|(existing, _)| existing.intersects(&ras.bounds))
            {
                seed_boxes.push((ras.bounds, Some(ras.bounds)));
            }
        }

        // If an artboard has active items but no large frame rect, group its on-artboard content into 1 panel
        if seed_boxes.is_empty() {
            let mut union_opt: Option<ArtboardRect> = None;
            for b in texts
                .iter()
                .filter(|t| t.placement.artboard_index() == Some(ab.index))
                .map(|t| t.bounds)
                .chain(
                    strokes
                        .iter()
                        .filter(|s| {
                            s.placement.artboard_index() == Some(ab.index) && !s.is_background_rect
                        })
                        .map(|s| s.bounds),
                )
                .chain(
                    rasters
                        .iter()
                        .filter(|r| r.placement.artboard_index() == Some(ab.index))
                        .map(|r| r.bounds),
                )
            {
                union_opt = Some(match union_opt {
                    Some(u) => ArtboardRect::new(
                        u.left.min(b.left),
                        u.top.min(b.top),
                        u.right.max(b.right),
                        u.bottom.max(b.bottom),
                    ),
                    None => b,
                });
            }
            if let Some(u) = union_opt {
                seed_boxes.push((u, None));
            }
        }

        // Sort panels top-to-bottom, left-to-right
        seed_boxes.sort_by(|(a, _), (b, _)| {
            let row_diff = (a.top.0 - b.top.0).abs();
            if row_diff > 10.0 {
                a.top.0.total_cmp(&b.top.0)
            } else {
                a.left.0.total_cmp(&b.left.0)
            }
        });

        for (local_idx, (panel_bounds, inner_axes)) in seed_boxes.into_iter().enumerate() {
            let panel_id = format!("ab{}_panel_{}", ab.index, local_idx + 1);

            // Find nearest PanelLabel near the top-left of this panel
            let mut best_label: Option<String> = None;
            let mut best_dist = ArtboardMm::new(25.0);
            for t in texts.iter_mut() {
                if t.placement.artboard_index() == Some(ab.index)
                    && t.role == TextRole::PanelLabel
                    && t.panel_id.is_none()
                {
                    let d = t.bounds.top_left().distance_to(panel_bounds.top_left());
                    if d <= best_dist {
                        best_dist = d;
                        best_label = Some(t.content.trim().to_string());
                        t.panel_id = Some(panel_id.clone());
                    }
                }
            }

            for t in texts.iter_mut() {
                if t.placement.artboard_index() == Some(ab.index)
                    && t.panel_id.is_none()
                    && panel_bounds.intersects(&t.bounds)
                {
                    t.panel_id = Some(panel_id.clone());
                }
            }
            for s in strokes.iter_mut() {
                if s.placement.artboard_index() == Some(ab.index)
                    && !s.is_background_rect
                    && s.panel_id.is_none()
                    && panel_bounds.intersects(&s.bounds)
                {
                    s.panel_id = Some(panel_id.clone());
                }
            }
            for r in rasters.iter_mut() {
                if r.placement.artboard_index() == Some(ab.index)
                    && r.panel_id.is_none()
                    && panel_bounds.intersects(&r.bounds)
                {
                    r.panel_id = Some(panel_id.clone());
                }
            }

            panels.push(Panel {
                id: panel_id,
                label: best_label,
                artboard_index: ab.index,
                bounds: panel_bounds,
                inner_axes_bounds: inner_axes,
                transform: Transform2D::IDENTITY,
                provenance: None,
                annotation_ids: Vec::new(),
                recorded_fixes: Vec::new(),
            });
        }
    }

    panels
}

fn summarize_document_color_mode(spaces: &[PdfColorSpace]) -> (ColorMode, Option<String>) {
    let mut has_rgb = false;
    let mut has_cmyk = false;
    let mut has_gray = false;
    let mut has_spot = false;
    let mut icc_desc = None;

    for cs in spaces {
        match cs {
            PdfColorSpace::DeviceRGB | PdfColorSpace::CalRGB => has_rgb = true,
            PdfColorSpace::DeviceCMYK => has_cmyk = true,
            PdfColorSpace::DeviceGray | PdfColorSpace::CalGray => has_gray = true,
            PdfColorSpace::ICCBased {
                channels,
                alternate,
            } => {
                match channels {
                    4 => has_cmyk = true,
                    3 => has_rgb = true,
                    1 => has_gray = true,
                    _ => {}
                }
                if icc_desc.is_none() {
                    icc_desc = Some(
                        alternate
                            .clone()
                            .unwrap_or_else(|| format!("ICCBased-{channels}ch")),
                    );
                }
            }
            PdfColorSpace::Separation(_) | PdfColorSpace::DeviceN => has_spot = true,
            PdfColorSpace::Lab => {}
            PdfColorSpace::Indexed | PdfColorSpace::Pattern | PdfColorSpace::Other(_) => {}
        }
    }

    let mode = if has_rgb && has_cmyk {
        ColorMode::Mixed
    } else if has_cmyk {
        ColorMode::Cmyk
    } else if has_rgb {
        ColorMode::Rgb
    } else if has_spot {
        ColorMode::Spot
    } else if has_gray {
        ColorMode::Grayscale
    } else {
        ColorMode::Rgb
    };

    (mode, icc_desc)
}
