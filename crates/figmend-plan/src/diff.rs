use std::collections::HashSet;

use figmend_model::{
    ArtboardMm, ColorMode, EffectivePt, FigureModel, Ppi, RasterClass, StrokeItem, TextRole,
    TextRun,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Structural delta on an artboard between two figure versions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum ArtboardDelta {
    Added {
        index: usize,
        name: String,
        width: ArtboardMm,
        height: ArtboardMm,
    },
    Removed {
        index: usize,
        name: String,
    },
    Resized {
        index: usize,
        name: String,
        old_width: ArtboardMm,
        old_height: ArtboardMm,
        new_width: ArtboardMm,
        new_height: ArtboardMm,
    },
}

/// Structural delta on a text run between two figure versions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum TextDelta {
    Added {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        role: TextRole,
        content: String,
        font_family: String,
        size: EffectivePt,
    },
    Removed {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        role: TextRole,
        content: String,
    },
    Modified {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        role: TextRole,
        old_content: String,
        new_content: String,
        old_font: String,
        new_font: String,
        old_size: EffectivePt,
        new_size: EffectivePt,
    },
}

/// Structural delta on a vector stroke item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum StrokeDelta {
    AddedCount {
        count: usize,
    },
    RemovedCount {
        count: usize,
    },
    WidthChanged {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        old_width: EffectivePt,
        new_width: EffectivePt,
    },
}

/// Structural & research-integrity delta on a placed/embedded raster image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum RasterDelta {
    Added {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        class: RasterClass,
        effective_ppi: Ppi,
        blake3_hex: String,
    },
    Removed {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        class: RasterClass,
        blake3_hex: String,
    },
    Modified {
        artboard_index: Option<usize>,
        panel_id: Option<String>,
        class: RasterClass,
        old_ppi: Ppi,
        new_ppi: Ppi,
        old_blake3_hex: String,
        new_blake3_hex: String,
        /// `true` if raw source image pixels were modified between versions!
        raw_pixels_modified: bool,
    },
}

/// Complete semantic changelog produced by [`diff_figures`] (`figmend diff`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FigureDiffReport {
    pub identical: bool,
    pub old_raster_effects_dpi: Option<Ppi>,
    pub new_raster_effects_dpi: Option<Ppi>,
    pub old_color_mode: ColorMode,
    pub new_color_mode: ColorMode,
    pub any_data_image_pixels_modified: bool,
    pub artboards: Vec<ArtboardDelta>,
    pub texts: Vec<TextDelta>,
    pub strokes: Vec<StrokeDelta>,
    pub rasters: Vec<RasterDelta>,
    pub summary_lines: Vec<String>,
}

impl FigureDiffReport {
    /// Formats a concise GitHub-flavored Markdown changelog summary.
    pub fn to_markdown(&self) -> String {
        if self.identical {
            return "No structural differences detected between figure versions.\n".to_owned();
        }
        let mut md = String::from("### Figure Structural Diff\n\n");
        if self.any_data_image_pixels_modified {
            md.push_str(
                "> **WARNING:** One or more experimental raster `blake3` pixel digests changed!\n\n",
            );
        }
        for line in &self.summary_lines {
            md.push_str("- ");
            md.push_str(line);
            md.push('\n');
        }
        md
    }
}

/// Computes a structural semantic diff between `old` and `new` [`FigureModel`] snapshots
/// (ignoring `Placement::Pasteboard` scratch items).
pub fn diff_figures(old: &FigureModel, new: &FigureModel) -> FigureDiffReport {
    let mut artboards = Vec::new();
    let mut texts = Vec::new();
    let mut strokes = Vec::new();
    let mut rasters = Vec::new();
    let mut summary_lines = Vec::new();
    let mut any_data_image_pixels_modified = false;

    // 1. Document-level settings
    if old.raster_effects_dpi != new.raster_effects_dpi {
        summary_lines.push(format!(
            "Document raster effects DPI: {:?} -> {:?}",
            old.raster_effects_dpi.map(Ppi::value),
            new.raster_effects_dpi.map(Ppi::value)
        ));
    }
    if old.document_color_mode != new.document_color_mode {
        summary_lines.push(format!(
            "Document color mode: {:?} -> {:?}",
            old.document_color_mode, new.document_color_mode
        ));
    }

    // 2. Artboards
    let max_ab = old.artboards.len().max(new.artboards.len());
    for i in 0..max_ab {
        match (
            old.artboards.iter().find(|a| a.index == i),
            new.artboards.iter().find(|a| a.index == i),
        ) {
            (Some(oa), Some(na)) => {
                if (oa.width_mm().value() - na.width_mm().value()).abs() > 0.05
                    || (oa.height_mm().value() - na.height_mm().value()).abs() > 0.05
                {
                    summary_lines.push(format!(
                        "Artboard {} ('{}') resized {:.1}x{:.1} mm -> {:.1}x{:.1} mm",
                        i,
                        na.name,
                        oa.width_mm().value(),
                        oa.height_mm().value(),
                        na.width_mm().value(),
                        na.height_mm().value()
                    ));
                    artboards.push(ArtboardDelta::Resized {
                        index: i,
                        name: na.name.clone(),
                        old_width: oa.width_mm(),
                        old_height: oa.height_mm(),
                        new_width: na.width_mm(),
                        new_height: na.height_mm(),
                    });
                }
            }
            (None, Some(na)) => {
                summary_lines.push(format!(
                    "Added artboard {} ('{}', {:.1}x{:.1} mm)",
                    na.index,
                    na.name,
                    na.width_mm().value(),
                    na.height_mm().value()
                ));
                artboards.push(ArtboardDelta::Added {
                    index: na.index,
                    name: na.name.clone(),
                    width: na.width_mm(),
                    height: na.height_mm(),
                });
            }
            (Some(oa), None) => {
                summary_lines.push(format!("Removed artboard {} ('{}')", oa.index, oa.name));
                artboards.push(ArtboardDelta::Removed {
                    index: oa.index,
                    name: oa.name.clone(),
                });
            }
            (None, None) => {}
        }
    }

    // 3. Active Texts (match by ID first, then by same artboard/panel + close bounds or identical content)
    let old_texts: Vec<&TextRun> = old.active_texts(None).collect();
    let new_texts: Vec<&TextRun> = new.active_texts(None).collect();
    let mut matched_new_texts: HashSet<usize> = HashSet::new();

    for ot in &old_texts {
        let best_match = find_matching_text(ot, &new_texts, &matched_new_texts);
        if let Some(ni) = best_match {
            matched_new_texts.insert(ni);
            let nt = new_texts[ni];
            let content_changed = ot.canonical_text() != nt.canonical_text();
            let font_changed = !ot.font_family.eq_ignore_ascii_case(&nt.font_family);
            let size_changed = (ot.effective_size.value() - nt.effective_size.value()).abs() > 0.05;
            // Changes the structured delta has no field for are still reported, as summary
            // lines: a recoloured, re-weighted or moved label is not "identical".
            if ot.fill_color != nt.fill_color {
                summary_lines.push(format!(
                    "Text '{}' colour changed {:?} -> {:?}",
                    nt.content,
                    ot.fill_color.map(|c| c.to_approx_srgb8()),
                    nt.fill_color.map(|c| c.to_approx_srgb8())
                ));
            }
            if ot.weight.is_bold() != nt.weight.is_bold() || ot.italic != nt.italic {
                let style = |bold: bool, italic: bool| match (bold, italic) {
                    (true, true) => "bold italic",
                    (true, false) => "bold",
                    (false, true) => "italic",
                    (false, false) => "regular",
                };
                summary_lines.push(format!(
                    "Text '{}' style changed {} -> {}",
                    nt.content,
                    style(ot.weight.is_bold(), ot.italic),
                    style(nt.weight.is_bold(), nt.italic)
                ));
            }
            let (dx, dy) = (
                nt.bounds.left.value() - ot.bounds.left.value(),
                nt.bounds.top.value() - ot.bounds.top.value(),
            );
            if !content_changed && !size_changed && dx.hypot(dy) > 0.5 {
                summary_lines.push(format!(
                    "Text '{}' moved by ({dx:+.1}, {dy:+.1}) mm",
                    nt.content
                ));
            }
            if content_changed || font_changed || size_changed {
                let panel_prefix = nt
                    .panel_id
                    .as_deref()
                    .map_or_else(String::new, |p| format!("Panel {p} "));
                summary_lines.push(format!(
                    "{}{:?} '{}' -> '{}' ({} {:.1} pt -> {} {:.1} pt)",
                    panel_prefix,
                    nt.role,
                    ot.content,
                    nt.content,
                    ot.font_family,
                    ot.effective_size.value(),
                    nt.font_family,
                    nt.effective_size.value()
                ));
                texts.push(TextDelta::Modified {
                    artboard_index: nt.placement.artboard_index(),
                    panel_id: nt.panel_id.clone(),
                    role: nt.role,
                    old_content: ot.content.clone(),
                    new_content: nt.content.clone(),
                    old_font: ot.font_family.clone(),
                    new_font: nt.font_family.clone(),
                    old_size: ot.effective_size,
                    new_size: nt.effective_size,
                });
            }
        } else {
            summary_lines.push(format!("Removed text '{}'", ot.content));
            texts.push(TextDelta::Removed {
                artboard_index: ot.placement.artboard_index(),
                panel_id: ot.panel_id.clone(),
                role: ot.role,
                content: ot.content.clone(),
            });
        }
    }
    for (ni, nt) in new_texts.iter().enumerate() {
        if !matched_new_texts.contains(&ni) {
            summary_lines.push(format!(
                "Added text '{}' ({} {:.1} pt)",
                nt.content,
                nt.font_family,
                nt.effective_size.value()
            ));
            texts.push(TextDelta::Added {
                artboard_index: nt.placement.artboard_index(),
                panel_id: nt.panel_id.clone(),
                role: nt.role,
                content: nt.content.clone(),
                font_family: nt.font_family.clone(),
                size: nt.effective_size,
            });
        }
    }

    // 4. Active Strokes
    let old_strokes: Vec<&StrokeItem> = old.active_strokes(None).collect();
    let new_strokes: Vec<&StrokeItem> = new.active_strokes(None).collect();
    let mut matched_new_strokes: HashSet<usize> = HashSet::new();
    let mut removed_strokes = 0_usize;
    let mut recolored_strokes = 0_usize;

    for os in &old_strokes {
        let m = new_strokes
            .iter()
            .enumerate()
            .filter(|(idx, _)| !matched_new_strokes.contains(idx))
            .find(|(_, ns)| {
                (os.id.is_some() && os.id == ns.id)
                    || (os.placement == ns.placement
                        && os.bounds.max_corner_delta(&ns.bounds).value() < 0.25)
            })
            .map(|(idx, _)| idx);
        if let Some(ni) = m {
            matched_new_strokes.insert(ni);
            let ns = new_strokes[ni];
            if os.stroke_color != ns.stroke_color {
                recolored_strokes += 1;
            }
            if (os.effective_width.value() - ns.effective_width.value()).abs() > 0.01 {
                summary_lines.push(format!(
                    "Stroke width changed {:.2} pt -> {:.2} pt",
                    os.effective_width.value(),
                    ns.effective_width.value()
                ));
                strokes.push(StrokeDelta::WidthChanged {
                    artboard_index: ns.placement.artboard_index(),
                    panel_id: ns.panel_id.clone(),
                    old_width: os.effective_width,
                    new_width: ns.effective_width,
                });
            }
        } else {
            removed_strokes += 1;
        }
    }
    if recolored_strokes > 0 {
        summary_lines.push(format!(
            "{recolored_strokes} stroked path(s) changed colour"
        ));
    }
    // Fill colours of shapes are only known as a census, so compare the sets.
    let color_set = |m: &FigureModel| -> std::collections::BTreeSet<[u8; 3]> {
        m.colors.iter().map(|c| c.color.to_approx_srgb8()).collect()
    };
    let (old_colors, new_colors) = (color_set(old), color_set(new));
    let gone: Vec<_> = old_colors.difference(&new_colors).collect();
    let fresh: Vec<_> = new_colors.difference(&old_colors).collect();
    if !gone.is_empty() || !fresh.is_empty() {
        summary_lines.push(format!(
            "Colours in use changed: no longer used {gone:?}; newly used {fresh:?}"
        ));
    }
    let added_strokes = new_strokes.len().saturating_sub(matched_new_strokes.len());
    if added_strokes > 0 {
        summary_lines.push(format!("Added {added_strokes} stroked path(s)"));
        strokes.push(StrokeDelta::AddedCount {
            count: added_strokes,
        });
    }
    if removed_strokes > 0 {
        summary_lines.push(format!("Removed {removed_strokes} stroked path(s)"));
        strokes.push(StrokeDelta::RemovedCount {
            count: removed_strokes,
        });
    }

    // 5. Active Rasters (PPI changes + cryptographic blake3 pixel integrity check!)
    let old_rasters: Vec<_> = old.active_rasters(None).collect();
    let new_rasters: Vec<_> = new.active_rasters(None).collect();
    let mut matched_new_rasters: HashSet<usize> = HashSet::new();

    // Pair images in three passes over all of them: same id, then same pixels, then same
    // place. Taking the first candidate that satisfied any of the three could pair two
    // overlapping images crosswise and report unchanged pixels as modified.
    let mut raster_pairs: Vec<Option<usize>> = vec![None; old_rasters.len()];
    for pass in 0..3 {
        for (oi, or) in old_rasters.iter().enumerate() {
            if raster_pairs[oi].is_some() {
                continue;
            }
            let found = new_rasters
                .iter()
                .enumerate()
                .filter(|(idx, _)| !matched_new_rasters.contains(idx))
                .find(|(_, nr)| match pass {
                    0 => or.id.is_some() && or.id == nr.id,
                    1 => or.blake3_hex == nr.blake3_hex,
                    _ => or.placement == nr.placement && or.bounds.iou(&nr.bounds) > 0.5,
                })
                .map(|(idx, _)| idx);
            if let Some(ni) = found {
                matched_new_rasters.insert(ni);
                raster_pairs[oi] = Some(ni);
            }
        }
    }

    for (oi, or) in old_rasters.iter().enumerate() {
        if let Some(ni) = raster_pairs[oi] {
            let nr = new_rasters[ni];
            let ppi_changed = (or.effective_ppi.value() - nr.effective_ppi.value()).abs() > 0.5;
            let raw_pixels_modified = or.blake3_hex != nr.blake3_hex;
            if raw_pixels_modified
                && matches!(
                    nr.class,
                    RasterClass::DataImage | RasterClass::Photo | RasterClass::Unknown
                )
            {
                any_data_image_pixels_modified = true;
            }
            if ppi_changed || raw_pixels_modified {
                let panel_prefix = nr
                    .panel_id
                    .as_deref()
                    .map_or_else(String::new, |p| format!("Panel {p} "));
                summary_lines.push(format!(
                    "{}raster ({:?}) PPI {:.0} -> {:.0}{}",
                    panel_prefix,
                    nr.class,
                    or.effective_ppi.value(),
                    nr.effective_ppi.value(),
                    if raw_pixels_modified {
                        " [RAW PIXELS MODIFIED]"
                    } else {
                        ""
                    }
                ));
                rasters.push(RasterDelta::Modified {
                    artboard_index: nr.placement.artboard_index(),
                    panel_id: nr.panel_id.clone(),
                    class: nr.class,
                    old_ppi: or.effective_ppi,
                    new_ppi: nr.effective_ppi,
                    old_blake3_hex: or.blake3_hex.clone(),
                    new_blake3_hex: nr.blake3_hex.clone(),
                    raw_pixels_modified,
                });
            }
        } else {
            summary_lines.push(format!("Removed {:?} raster", or.class));
            rasters.push(RasterDelta::Removed {
                artboard_index: or.placement.artboard_index(),
                panel_id: or.panel_id.clone(),
                class: or.class,
                blake3_hex: or.blake3_hex.clone(),
            });
        }
    }
    for (ni, nr) in new_rasters.iter().enumerate() {
        if !matched_new_rasters.contains(&ni) {
            summary_lines.push(format!(
                "Added {:?} raster ({:.0} ppi)",
                nr.class,
                nr.effective_ppi.value()
            ));
            rasters.push(RasterDelta::Added {
                artboard_index: nr.placement.artboard_index(),
                panel_id: nr.panel_id.clone(),
                class: nr.class,
                effective_ppi: nr.effective_ppi,
                blake3_hex: nr.blake3_hex.clone(),
            });
        }
    }

    let identical = summary_lines.is_empty()
        && artboards.is_empty()
        && texts.is_empty()
        && strokes.is_empty()
        && rasters.is_empty();

    FigureDiffReport {
        identical,
        old_raster_effects_dpi: old.raster_effects_dpi,
        new_raster_effects_dpi: new.raster_effects_dpi,
        old_color_mode: old.document_color_mode,
        new_color_mode: new.document_color_mode,
        any_data_image_pixels_modified,
        artboards,
        texts,
        strokes,
        rasters,
        summary_lines,
    }
}

fn find_matching_text(
    old_run: &TextRun,
    new_runs: &[&TextRun],
    used: &HashSet<usize>,
) -> Option<usize> {
    // Pass 1: exact ID match
    if let Some(oid) = &old_run.id
        && let Some((idx, _)) = new_runs
            .iter()
            .enumerate()
            .find(|(idx, nr)| !used.contains(idx) && nr.id.as_ref() == Some(oid))
    {
        return Some(idx);
    }

    // Pass 2: spatial + artboard/panel proximity
    new_runs
        .iter()
        .enumerate()
        .filter(|(idx, nr)| {
            !used.contains(idx)
                && nr.placement.artboard_index() == old_run.placement.artboard_index()
                && nr.panel_id == old_run.panel_id
        })
        .filter_map(|(idx, nr)| {
            let dist = old_run
                .bounds
                .center()
                .distance_to(nr.bounds.center())
                .value();
            let same_text = old_run.canonical_text() == nr.canonical_text();
            if dist <= 3.0 || (same_text && dist <= 15.0) {
                Some((idx, if same_text { dist * 0.1 } else { dist }))
            } else {
                None
            }
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(idx, _)| idx)
}
