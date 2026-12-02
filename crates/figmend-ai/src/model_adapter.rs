use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use figmend_model::{
    Artboard, ArtboardMm, ArtboardRect, BackendOp, ColorMode, ColorSpec, ColorUsage,
    DEFAULT_LOCATOR_AMBIGUITY_EPS_MM, DEFAULT_LOCATOR_MATCH_EPS_MM, FigureFingerprint, FigureModel,
    FontEncodingClass, FontWeight, LocalPt, Locator, LocatorCandidate, LocatorResolution,
    ModelSource, ObjectKind, OpTarget, PT_PER_MM, Panel, PointMm, Ppi, RasterClass, RasterItem,
    StrokeItem, TextRole, TextRun, Transform2D, compute_blake3_hex, estimate_text_width_mm,
    strip_pdf_subset_prefix, transcode_run,
};

use crate::error::BridgeError;
use crate::protocol::{
    ApplyBatchResult, AttachOrDumpResponse, BatchOp, BatchRequest, ChangedItemSummary, ColorDump,
    DocumentFingerprint, PanelLabelSpec, PreflightIssue, RgbColorMapping, SpanFontUpdate,
    TextConsolidationGroup,
};

/// Deterministic undo specification produced before applying a `BackendOp` batch in Illustrator.
///
/// Avoids calling Illustrator's native `app.undo()` (which overflows Illustrator's undo stack on
/// 200+ mutation batches, leaving documents half-reverted).
#[derive(Debug, Clone, PartialEq)]
pub struct UndoPlan {
    /// Inverse `BackendOp` sequence in reverse execution order for backend-neutral state/plan tracking.
    pub inverse_backend_ops: Vec<BackendOp>,
    /// Exact `bridge.jsx` `BatchRequest` restoring pre-batch properties (including lowering raised
    /// stroke widths via `force_exact: true` and restoring pre-transcode `Symbol` bytes + font).
    pub inverse_batch_request: BatchRequest,
    /// `true` when the batch contained structural destructive ops (`ConsolidateText`, `DeleteItem`)
    /// where `figmend-core` should prefer restoring its pre-batch `.ai` checkpoint file.
    pub requires_checkpoint_restore: bool,
}

/// Combined outcome of translating, preflighting, applying, and caching a `BackendOp` batch on a live `FigureModel`.
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedModelBatch {
    pub apply_result: ApplyBatchResult,
    pub undo_plan: UndoPlan,
    pub warnings: Vec<String>,
}

/// Converts an Illustrator `attach` or `dump` response into a normalized multi-artboard [`FigureModel`].
///
/// - Normalizes Illustrator `[left, top, right, bottom]` (`+Y` up, `pt`) bounds into top-left `+Y`-down [`ArtboardMm`].
/// - Classifies every element into `Placement::OnArtboard`, `Placement::ClippingRisk`, or `Placement::Pasteboard`.
/// - Computes rotation-invariant `EffectivePt` sizes via closed-form 2x2 SVD (`Transform2D::effective_size`).
/// - Parses `__FIGMEND_V1__` `NotePayload` envelopes (panel provenance, `is_annotation`, `confirmed_raster_class`, `text_role_override`).
/// - Infers semantic `TextRole`s and links items and annotations to enclosing `Panel`s.
pub fn dump_to_figure_model(dump: &AttachOrDumpResponse) -> Result<FigureModel, BridgeError> {
    let artboards: Vec<Artboard> = dump
        .artboards
        .iter()
        .map(|ab| Artboard::from_illustrator_pt(ab.index, ab.name.clone(), ab.rect_pt))
        .collect();

    let document_color_mode = match dump.color_space.to_ascii_uppercase().as_str() {
        s if s.contains("CMYK") => ColorMode::Cmyk,
        s if s.contains("RGB") => ColorMode::Rgb,
        s if s.contains("GRAY") => ColorMode::Grayscale,
        _ => ColorMode::Unknown,
    };

    let raster_effects_dpi = dump
        .raster_effects_dpi
        .filter(|&dpi| dpi.is_finite() && dpi > 0.0)
        .map(Ppi::new);

    // 1. Build Panels from non-pasteboard GroupItems (excluding groups explicitly marked `is_annotation: true`).
    let mut panels: Vec<Panel> = Vec::new();
    let mut annotation_ids_with_bounds: Vec<(String, usize, ArtboardRect)> = Vec::new();

    for (grp_idx, grp) in dump.groups.iter().enumerate() {
        let bounds = ArtboardRect::from_illustrator_bounds_pt(grp.geometric_bounds_pt);
        let placement = bounds.classify_placement(&artboards);
        let Some(ab_idx) = grp.artboard_index.or_else(|| placement.artboard_index()) else {
            continue;
        };

        let fallback_id = grp
            .id
            .clone()
            .unwrap_or_else(|| format!("panel_grp_{grp_idx}"));
        let model_note = grp
            .note_payload
            .as_ref()
            .and_then(|np| np.to_model_note_payload(Some(&fallback_id)));

        if model_note.as_ref().is_some_and(|n| n.is_annotation) {
            if let Some(id) = &grp.id {
                annotation_ids_with_bounds.push((id.clone(), ab_idx, bounds));
            }
            continue;
        }

        panels.push(Panel {
            id: fallback_id,
            label: None,
            artboard_index: ab_idx,
            bounds,
            inner_axes_bounds: None,
            transform: Transform2D::IDENTITY,
            provenance: model_note.as_ref().and_then(|n| n.panel_source.clone()),
            annotation_ids: Vec::new(),
            recorded_fixes: model_note.map(|n| n.recorded_fixes).unwrap_or_default(),
        });
    }

    // 2. Convert Strokes (`PathItem`s) and detect inner plot axes frames & white background boxes.
    let mut strokes: Vec<StrokeItem> = Vec::with_capacity(dump.strokes.len());
    for st in &dump.strokes {
        let bounds = ArtboardRect::from_illustrator_bounds_pt(st.geometric_bounds_pt);
        let placement = bounds.classify_placement(&artboards);
        let stroke_color = st.stroke_color.as_ref().and_then(convert_color_dump);
        let fill_color = st.fill_color.as_ref().and_then(convert_color_dump);
        let is_background_rect = st.closed
            && st.filled
            && !st.stroked
            && st.anchor_count == 4
            && fill_color.is_some_and(is_near_white);

        let local_width = LocalPt::new(st.stroke_width_pt.max(0.0));
        let transform = Transform2D::IDENTITY;
        let effective_width = transform.effective_size(local_width);

        let panel_id = placement
            .artboard_index()
            .and_then(|ab_idx| find_enclosing_panel_id(ab_idx, &bounds, &panels));

        let note = st
            .note_payload
            .as_ref()
            .and_then(|np| np.to_model_note_payload(st.id.as_deref()));

        if note.as_ref().is_some_and(|n| n.is_annotation)
            && let (Some(id), Some(ab_idx)) = (&st.id, placement.artboard_index())
        {
            annotation_ids_with_bounds.push((id.clone(), ab_idx, bounds));
        }

        // Populate `inner_axes_bounds` on enclosing panel when a closed 4-corner stroked axes box sits inside it
        if st.closed
            && st.stroked
            && st.anchor_count == 4
            && let Some(pid) = &panel_id
            && let Some(panel) = panels.iter_mut().find(|p| &p.id == pid)
        {
            let p_area = panel.bounds.area_mm2();
            let s_area = bounds.area_mm2();
            if p_area > 0.0
                && (0.20..=0.96).contains(&(s_area / p_area))
                && panel.inner_axes_bounds.is_none()
            {
                panel.inner_axes_bounds = Some(bounds);
            }
        }

        strokes.push(StrokeItem {
            id: st.id.clone(),
            local_width,
            effective_width,
            transform,
            bounds,
            placement,
            stroke_color,
            fill_color,
            anchor_count: st.anchor_count,
            subpath_count: usize::from(st.anchor_count > 0),
            is_clipping_mask: st.clipping,
            is_background_rect,
            panel_id,
            layer_path: st.layer_path.clone(),
            note,
        });
    }

    // 3. Convert TextFrames -> TextRuns (preserving multi-run font encodings such as Symbol spans).
    let mut texts: Vec<TextRun> = Vec::with_capacity(dump.text_frames.len());
    for tf in &dump.text_frames {
        let bounds = ArtboardRect::from_illustrator_bounds_pt(tf.geometric_bounds_pt);
        let placement = bounds.classify_placement(&artboards);
        let transform = Transform2D(tf.matrix);
        let note = tf
            .note_payload
            .as_ref()
            .and_then(|np| np.to_model_note_payload(tf.id.as_deref()));

        if note.as_ref().is_some_and(|n| n.is_annotation)
            && let (Some(id), Some(ab_idx)) = (&tf.id, placement.artboard_index())
        {
            annotation_ids_with_bounds.push((id.clone(), ab_idx, bounds));
        }

        let panel_id = placement
            .artboard_index()
            .and_then(|ab_idx| find_enclosing_or_nearest_panel_id(ab_idx, &bounds, &panels));

        if tf.runs.len() <= 1 {
            let run_meta = tf.runs.first();
            let raw_ps = run_meta.and_then(|r| r.font_name.as_deref());
            let raw_fam = run_meta
                .and_then(|r| r.font_family.as_deref())
                .or(raw_ps)
                .unwrap_or("Unknown");
            let raw_style = run_meta.and_then(|r| r.font_style.as_deref()).unwrap_or("");
            let local_pt = run_meta.map_or(0.0, |r| r.size_pt.max(0.0));
            let fill_color = run_meta
                .and_then(|r| r.fill_color.as_ref())
                .and_then(convert_color_dump);

            let ps_clean = raw_ps.map(|s| strip_pdf_subset_prefix(s).to_owned());
            let fam_clean = normalize_font_family(raw_fam);
            let encoding_class =
                FontEncodingClass::from_font_name(ps_clean.as_deref().unwrap_or(&fam_clean));
            let (weight, italic) = infer_weight_and_italic(ps_clean.as_deref(), raw_style);
            let local_size = LocalPt::new(local_pt);
            let effective_size = transform.effective_size(local_size);

            let role = resolve_text_role(
                &tf.contents,
                weight,
                transform,
                &bounds,
                note.as_ref(),
                panel_id.as_deref(),
                &mut panels,
            );

            texts.push(TextRun {
                id: tf.id.clone(),
                content: tf.contents.clone(),
                font_family: fam_clean,
                postscript_name: ps_clean,
                weight,
                italic,
                encoding_class,
                notdef_count: count_notdef_glyphs(&tf.contents),
                font_embedded: Some(true),
                is_type3_font: false,
                is_outlined: false,
                local_size,
                effective_size,
                transform,
                bounds,
                placement,
                role,
                line_id: None,
                fill_color,
                panel_id,
                layer_path: tf.layer_path.clone(),
                note,
            });
        } else {
            for r in &tf.runs {
                let raw_ps = r.font_name.as_deref();
                let raw_fam = r.font_family.as_deref().or(raw_ps).unwrap_or("Unknown");
                let raw_style = r.font_style.as_deref().unwrap_or("");
                let ps_clean = raw_ps.map(|s| strip_pdf_subset_prefix(s).to_owned());
                let fam_clean = normalize_font_family(raw_fam);
                let encoding_class =
                    FontEncodingClass::from_font_name(ps_clean.as_deref().unwrap_or(&fam_clean));
                let (weight, italic) = infer_weight_and_italic(ps_clean.as_deref(), raw_style);
                let local_size = LocalPt::new(r.size_pt.max(0.0));
                let effective_size = transform.effective_size(local_size);
                let fill_color = r.fill_color.as_ref().and_then(convert_color_dump);

                let role = resolve_text_role(
                    &r.contents,
                    weight,
                    transform,
                    &bounds,
                    note.as_ref(),
                    panel_id.as_deref(),
                    &mut panels,
                );

                texts.push(TextRun {
                    id: tf.id.clone(),
                    content: r.contents.clone(),
                    font_family: fam_clean,
                    postscript_name: ps_clean,
                    weight,
                    italic,
                    encoding_class,
                    notdef_count: count_notdef_glyphs(&r.contents),
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size,
                    effective_size,
                    transform,
                    bounds,
                    placement,
                    role,
                    line_id: None,
                    fill_color,
                    panel_id: panel_id.clone(),
                    layer_path: tf.layer_path.clone(),
                    note: note.clone(),
                });
            }
        }
    }

    // 4. Attach discovered `is_annotation` item IDs onto their overlapping/nearest Panel on the same artboard.
    for (ann_id, ab_idx, ann_bounds) in annotation_ids_with_bounds {
        if let Some(pid) = find_enclosing_or_nearest_panel_id(ab_idx, &ann_bounds, &panels)
            && let Some(panel) = panels.iter_mut().find(|p| p.id == pid)
            && !panel.annotation_ids.contains(&ann_id)
        {
            panel.annotation_ids.push(ann_id);
        }
    }

    // 5. Convert PlacedItems & RasterItems -> RasterItems.
    let mut rasters: Vec<RasterItem> = Vec::with_capacity(dump.images.len());
    for img in &dump.images {
        let bounds = ArtboardRect::from_illustrator_bounds_pt(img.geometric_bounds_pt);
        let placement = bounds.classify_placement(&artboards);
        let transform = Transform2D(img.matrix);
        let note = img
            .note_payload
            .as_ref()
            .and_then(|np| np.to_model_note_payload(img.id.as_deref()));

        let (s_min, _) = transform.singular_values();
        let fallback_px_w = if s_min > 1e-6 {
            (img.width_pt.abs() / s_min).round() as u32
        } else {
            img.width_pt.abs().round() as u32
        };
        let fallback_px_h = if s_min > 1e-6 {
            (img.height_pt.abs() / s_min).round() as u32
        } else {
            img.height_pt.abs().round() as u32
        };
        let width_px = img.pixel_width.unwrap_or(fallback_px_w.max(1));
        let height_px = img.pixel_height.unwrap_or(fallback_px_h.max(1));

        let effective_ppi =
            Ppi::effective_2d_min(width_px, height_px, bounds.width(), bounds.height())
                .unwrap_or(Ppi::ZERO);

        let blake3_hex = img.blake3_file_hash.clone().unwrap_or_else(|| {
            compute_blake3_hex(
                format!(
                    "illustrator-raster:{}:{}:{}x{}",
                    dump.document_name,
                    img.id.as_deref().unwrap_or(&img.name),
                    width_px,
                    height_px
                )
                .as_bytes(),
            )
        });

        let (class, class_confirmed) = match note.as_ref().and_then(|n| n.confirmed_raster_class) {
            Some(c) => (c, true),
            None => (RasterClass::DataImage, false),
        };

        let panel_id = placement
            .artboard_index()
            .and_then(|ab_idx| find_enclosing_panel_id(ab_idx, &bounds, &panels));

        rasters.push(RasterItem {
            id: img.id.clone(),
            width_px,
            height_px,
            blake3_hex,
            effective_ppi,
            class,
            class_confirmed,
            color_mode: document_color_mode,
            icc_profile_name: None,
            is_embedded: img.embedded,
            source_path: img.file_path.clone(),
            transform,
            bounds,
            placement,
            panel_id,
            layer_path: img.layer_path.clone(),
            note,
        });
    }

    // 6. Aggregate active vector colors into `ColorUsage`.
    let colors = aggregate_color_usage(&texts, &strokes, document_color_mode);

    // 7. Compute FigureFingerprint.
    let file_blake3_hex = if !dump.fingerprint.modified
        && let Some(doc_path) = &dump.document_path
        && let Ok(bytes) = std::fs::read(Path::new(doc_path))
    {
        Some(compute_blake3_hex(&bytes))
    } else {
        None
    };

    let fingerprint = FigureFingerprint {
        file_blake3_hex,
        artboard_count: dump.fingerprint.artboard_count,
        item_count: dump.fingerprint.page_item_count,
        is_modified: dump.fingerprint.modified,
    };

    Ok(FigureModel {
        artboards,
        raster_effects_dpi,
        texts,
        strokes,
        rasters,
        colors,
        document_color_mode,
        icc_profile_name: None,
        panels,
        fingerprint,
        source: ModelSource::IllustratorLive,
    })
}

/// Extracts deterministic [`LocatorCandidate`] entries from all on-artboard / clipping-risk items
/// in `model` so collaborator `.figmend-plan.json` [`Locator`]s resolve accurately during `apply_plan`.
#[must_use]
pub fn extract_locator_candidates(model: &FigureModel) -> Vec<LocatorCandidate> {
    extract_locator_candidates_with_ids(model)
        .into_iter()
        .map(|(cand, _)| cand)
        .collect()
}

fn extract_locator_candidates_with_ids(
    model: &FigureModel,
) -> Vec<(LocatorCandidate, Option<String>)> {
    let mut out = Vec::new();
    let mut next_idx = 0usize;

    // Deduplicate multi-run TextFrames sharing one Illustrator ID so each TextFrame yields 1 candidate.
    let mut seen_text_ids: BTreeMap<String, usize> = BTreeMap::new();
    let mut combined_texts_by_id: HashMap<String, String> = HashMap::new();
    for t in &model.texts {
        if let Some(id) = &t.id {
            combined_texts_by_id
                .entry(id.clone())
                .and_modify(|acc| acc.push_str(&t.content))
                .or_insert_with(|| t.content.clone());
        }
    }

    for t in &model.texts {
        let Some(ab_idx) = t.placement.artboard_index() else {
            continue;
        };
        if let Some(id) = &t.id {
            if seen_text_ids.contains_key(id) {
                continue;
            }
            seen_text_ids.insert(id.clone(), next_idx);
        }
        let full_text =
            t.id.as_ref()
                .and_then(|id| combined_texts_by_id.get(id))
                .map_or(t.content.as_str(), String::as_str);

        out.push((
            LocatorCandidate {
                index: next_idx,
                artboard_index: ab_idx,
                layer_path: t.layer_path.clone(),
                kind: ObjectKind::Text,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: Some(figmend_model::hash_canonical_text_blake3(full_text)),
                geometric_bounds: t.bounds,
            },
            t.id.clone(),
        ));
        next_idx += 1;
    }

    for s in &model.strokes {
        let Some(ab_idx) = s.placement.artboard_index() else {
            continue;
        };
        out.push((
            LocatorCandidate {
                index: next_idx,
                artboard_index: ab_idx,
                layer_path: s.layer_path.clone(),
                kind: ObjectKind::Stroke,
                anchor_count: Some(s.anchor_count),
                subpath_count: Some(s.subpath_count),
                text_blake3_hex: None,
                geometric_bounds: s.bounds,
            },
            s.id.clone(),
        ));
        next_idx += 1;
    }

    for r in &model.rasters {
        let Some(ab_idx) = r.placement.artboard_index() else {
            continue;
        };
        out.push((
            LocatorCandidate {
                index: next_idx,
                artboard_index: ab_idx,
                layer_path: r.layer_path.clone(),
                kind: ObjectKind::Raster,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: None,
                geometric_bounds: r.bounds,
            },
            r.id.clone(),
        ));
        next_idx += 1;
    }

    for p in &model.panels {
        out.push((
            LocatorCandidate {
                index: next_idx,
                artboard_index: p.artboard_index,
                layer_path: Vec::new(),
                kind: ObjectKind::Panel,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: None,
                geometric_bounds: p.bounds,
            },
            Some(p.id.clone()),
        ));
        next_idx += 1;
    }

    out
}

/// Resolves a cross-engine [`Locator`] against `model` using `0.05 mm` corner tolerance and
/// `0.20 mm` ambiguity radius, returning its attached Illustrator FigMend item ID or a zero-mutation
/// `BridgeError::PreflightFailed` error when missing or ambiguous.
pub fn resolve_locator_to_id(
    locator: &Locator,
    model: &FigureModel,
) -> Result<String, BridgeError> {
    let pairs = extract_locator_candidates_with_ids(model);
    let candidates: Vec<LocatorCandidate> = pairs.iter().map(|(c, _)| c.clone()).collect();
    match locator.resolve(
        &candidates,
        ArtboardMm::new(DEFAULT_LOCATOR_MATCH_EPS_MM),
        ArtboardMm::new(DEFAULT_LOCATOR_AMBIGUITY_EPS_MM),
    ) {
        LocatorResolution::Matched(idx) => pairs
            .iter()
            .find(|(c, _)| c.index == idx)
            .and_then(|(_, id)| id.clone())
            .ok_or_else(|| BridgeError::PreflightFailed {
                errors: vec![PreflightIssue {
                    code: "UNTAGGED_LOCATOR_TARGET".to_owned(),
                    message: format!("Matched candidate #{idx} has no attached FigMend ID"),
                    op_index: None,
                }],
                fingerprint: None,
            }),
        LocatorResolution::NotFound => Err(BridgeError::PreflightFailed {
            errors: vec![PreflightIssue {
                code: "LOCATOR_NOT_FOUND".to_owned(),
                message: format!(
                    "No {:?} candidate on artboard {} matched locator within {:.2} mm",
                    locator.kind, locator.artboard_index, DEFAULT_LOCATOR_MATCH_EPS_MM
                ),
                op_index: None,
            }],
            fingerprint: None,
        }),
        LocatorResolution::Ambiguous(indices) => Err(BridgeError::PreflightFailed {
            errors: vec![PreflightIssue {
                code: "LOCATOR_AMBIGUOUS".to_owned(),
                message: format!(
                    "Locator matched {} ambiguous candidates within {:.2} mm: {:?}",
                    indices.len(),
                    DEFAULT_LOCATOR_AMBIGUITY_EPS_MM,
                    indices
                ),
                op_index: None,
            }],
            fingerprint: None,
        }),
    }
}

fn resolve_target_id_best_effort(
    target: &OpTarget,
    pairs: &[(LocatorCandidate, Option<String>)],
    candidates: &[LocatorCandidate],
    seq_idx: usize,
) -> String {
    match target {
        OpTarget::Id(id) => id.clone(),
        OpTarget::Locator(loc) => match loc.resolve(
            candidates,
            ArtboardMm::new(DEFAULT_LOCATOR_MATCH_EPS_MM),
            ArtboardMm::new(DEFAULT_LOCATOR_AMBIGUITY_EPS_MM),
        ) {
            LocatorResolution::Matched(idx) => pairs
                .iter()
                .find(|(c, _)| c.index == idx)
                .and_then(|(_, id)| id.clone())
                .unwrap_or_else(|| format!("__untagged_locator_{seq_idx}__")),
            LocatorResolution::NotFound => format!("__missing_locator_{seq_idx}__"),
            LocatorResolution::Ambiguous(_) => format!("__ambiguous_locator_{seq_idx}__"),
        },
    }
}

/// Validates all `OpTarget::Locator` references in `ops` upfront in Rust before dispatching to Illustrator,
/// failing closed with `BridgeError::PreflightFailed` if any locator has `0` or `> 1` matches.
pub fn validate_op_locators(ops: &[BackendOp], model: &FigureModel) -> Result<(), BridgeError> {
    let pairs = extract_locator_candidates_with_ids(model);
    let candidates: Vec<LocatorCandidate> = pairs.iter().map(|(c, _)| c.clone()).collect();
    let mut issues = Vec::new();

    for (op_idx, op) in ops.iter().enumerate() {
        let maybe_target = match op {
            BackendOp::SetFonts { target, .. }
            | BackendOp::EnforceMinStroke { target, .. }
            | BackendOp::FixMicroTypography { target, .. }
            | BackendOp::EditText { target, .. }
            | BackendOp::MoveItem { target, .. }
            | BackendOp::DeleteItem { target } => Some(target),
            BackendOp::ResizeToWidth { .. }
            | BackendOp::SetRasterEffectsDpi { .. }
            | BackendOp::ConsolidateText { .. }
            | BackendOp::AddPanelLabels { .. }
            | BackendOp::RemapColors { .. } => None,
        };

        if let Some(OpTarget::Locator(loc)) = maybe_target {
            match loc.resolve(
                &candidates,
                ArtboardMm::new(DEFAULT_LOCATOR_MATCH_EPS_MM),
                ArtboardMm::new(DEFAULT_LOCATOR_AMBIGUITY_EPS_MM),
            ) {
                LocatorResolution::Matched(idx) => {
                    let has_id = pairs
                        .iter()
                        .find(|(c, _)| c.index == idx)
                        .and_then(|(_, id)| id.as_ref())
                        .is_some();
                    if !has_id {
                        issues.push(PreflightIssue {
                            code: "UNTAGGED_LOCATOR_TARGET".to_owned(),
                            message: format!("Candidate #{idx} has no attached FigMend ID"),
                            op_index: Some(op_idx),
                        });
                    }
                }
                LocatorResolution::NotFound => issues.push(PreflightIssue {
                    code: "LOCATOR_NOT_FOUND".to_owned(),
                    message: format!(
                        "No {:?} candidate on artboard {} matched locator within {:.2} mm",
                        loc.kind, loc.artboard_index, DEFAULT_LOCATOR_MATCH_EPS_MM
                    ),
                    op_index: Some(op_idx),
                }),
                LocatorResolution::Ambiguous(indices) => issues.push(PreflightIssue {
                    code: "LOCATOR_AMBIGUOUS".to_owned(),
                    message: format!(
                        "Ambiguous locator matched {} candidates within {:.2} mm: {:?}",
                        indices.len(),
                        DEFAULT_LOCATOR_AMBIGUITY_EPS_MM,
                        indices
                    ),
                    op_index: Some(op_idx),
                }),
            }
        }
    }

    if issues.is_empty() {
        Ok(())
    } else {
        Err(BridgeError::PreflightFailed {
            errors: issues,
            fingerprint: Some(Box::new(DocumentFingerprint::from_figure_fingerprint(
                &model.fingerprint,
            ))),
        })
    }
}

/// Translates backend-neutral [`BackendOp`] items into an Illustrator [`BatchRequest`] (`bridge.jsx`).
///
/// - Automatically runs [`transcode_run`] on `AdobeSymbol` and `ZapfDingbats` text runs before
///   `set_fonts` so legacy `'10 mM'` (`0x6D` in `Symbol`) becomes canonical `'10 μM'` (`U+03BC`)
///   before switching to `Arial` or `Helvetica`, while guarding `LatexMath` spans (`CMMI10`) via
///   `span_updates` so unmappable math fonts are never corrupted.
/// - Converts printed `EffectivePt` targets to `LocalPt` via 2x2 SVD `sigma_min` on scaled panels.
/// - Converts normalized `+Y`-down `ArtboardMm` coordinates/deltas into Illustrator `+Y`-up `pt`.
#[must_use]
pub fn backend_ops_to_batch_request(
    ops: &[BackendOp],
    model: &FigureModel,
    expected_fingerprint: &FigureFingerprint,
) -> BatchRequest {
    let pairs = extract_locator_candidates_with_ids(model);
    let candidates: Vec<LocatorCandidate> = pairs.iter().map(|(c, _)| c.clone()).collect();
    let mut batch_ops = Vec::with_capacity(ops.len());

    for (op_idx, op) in ops.iter().enumerate() {
        match op {
            BackendOp::ResizeToWidth {
                artboard_index,
                target_width,
            } => {
                batch_ops.push(BatchOp::ResizeToWidth {
                    artboard_index: *artboard_index,
                    target_width_mm: target_width.value(),
                    target_height_mm: None,
                    scale_artwork: true,
                    scale_strokes: false,
                });
            }
            BackendOp::SetFonts {
                target,
                font_family,
                size,
                transcoded_text,
            } => {
                let target_id = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                let matching_runs: Vec<&TextRun> = model
                    .texts
                    .iter()
                    .filter(|t| t.id.as_deref() == Some(target_id.as_str()))
                    .collect();

                if matching_runs.len() <= 1 {
                    let run_opt = matching_runs.first().copied();
                    let sigma = run_opt
                        .map(|r| r.transform.sigma_min())
                        .filter(|&s| s > 1e-6)
                        .unwrap_or(1.0);
                    let local_size_pt = size.map(|eff| {
                        eff.unscale_to_local(sigma)
                            .unwrap_or(LocalPt::new(eff.value()))
                            .value()
                    });

                    // Guard LatexMath: if single run is LatexMath and no explicit transcoded_text was given,
                    // leave font family untouched (`font_name: None`) so math glyphs are not corrupted!
                    if let Some(r) = run_opt
                        && r.encoding_class == FontEncodingClass::LatexMath
                        && transcoded_text.is_none()
                    {
                        batch_ops.push(BatchOp::SetFonts {
                            target_ids: vec![target_id],
                            font_name: None,
                            size_pt: local_size_pt,
                            transcoded_contents: None,
                            span_updates: Vec::new(),
                        });
                        continue;
                    }

                    let resolved_transcode = match transcoded_text {
                        Some(explicit) => Some(explicit.clone()),
                        None => run_opt.and_then(|r| {
                            if matches!(
                                r.encoding_class,
                                FontEncodingClass::AdobeSymbol | FontEncodingClass::ZapfDingbats
                            ) {
                                let report = transcode_run(&r.content, r.encoding_class);
                                if report.can_change_font_safely && report.changed {
                                    Some(report.text)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }),
                    };

                    batch_ops.push(BatchOp::SetFonts {
                        target_ids: vec![target_id],
                        font_name: Some(illustrator_font_name_for_run(font_family, run_opt)),
                        size_pt: local_size_pt,
                        transcoded_contents: resolved_transcode,
                        span_updates: Vec::new(),
                    });
                } else {
                    // Multi-run TextFrame (e.g. mixed Unicode + Symbol + LatexMath spans):
                    let mut combined = String::new();
                    let mut any_transcoded = false;
                    let mut has_latex_math = false;
                    let mut spans = Vec::new();
                    let mut char_cursor = 0usize;

                    for r in &matching_runs {
                        let sigma = r.transform.sigma_min().max(1e-6);
                        let local_sz = size.map(|eff| {
                            eff.unscale_to_local(sigma)
                                .unwrap_or(LocalPt::new(eff.value()))
                                .value()
                        });
                        let rep = transcode_run(&r.content, r.encoding_class);
                        let next_chunk = if rep.can_change_font_safely {
                            if rep.changed {
                                any_transcoded = true;
                            }
                            rep.text
                        } else {
                            if r.encoding_class == FontEncodingClass::LatexMath {
                                has_latex_math = true;
                            }
                            r.content.clone()
                        };
                        let chunk_chars = next_chunk.chars().count();
                        spans.push(SpanFontUpdate {
                            start: char_cursor,
                            end: char_cursor + chunk_chars,
                            font_name: if rep.can_change_font_safely {
                                Some(illustrator_font_name_for_run(font_family, Some(r)))
                            } else {
                                None
                            },
                            size_pt: local_sz,
                        });
                        char_cursor += chunk_chars;
                        combined.push_str(&next_chunk);
                    }

                    // The op was planned for one run of this frame, so its `transcoded_text` is
                    // only that run's text. Writing it as the frame's contents would replace a
                    // label such as "10 mM" (only the "m" in Symbol) with just "μ". The frame's
                    // new contents are therefore always the concatenation of every run, and
                    // font and size are applied span by span so runs keep their own styling.
                    let _ = (transcoded_text, has_latex_math);
                    let final_contents = any_transcoded.then_some(combined);

                    batch_ops.push(BatchOp::SetFonts {
                        target_ids: vec![target_id],
                        font_name: None,
                        size_pt: None,
                        transcoded_contents: final_contents,
                        span_updates: spans,
                    });
                }
            }
            BackendOp::EnforceMinStroke { target, min_width } => {
                let target_id = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                let sigma = model
                    .strokes
                    .iter()
                    .find(|s| s.id.as_deref() == Some(target_id.as_str()))
                    .map(|s| s.transform.sigma_min())
                    .filter(|&s| s > 1e-6)
                    .unwrap_or(1.0);
                let min_local = min_width
                    .unscale_to_local(sigma)
                    .unwrap_or(LocalPt::new(min_width.value()))
                    .value();

                batch_ops.push(BatchOp::EnforceMinStroke {
                    target_ids: vec![target_id],
                    min_width_pt: min_local,
                    target_width_pt: Some(min_local),
                    force_exact: false,
                });
            }
            BackendOp::SetRasterEffectsDpi { dpi } => {
                batch_ops.push(BatchOp::SetRasterEffectsDpi { dpi: dpi.value() });
            }
            BackendOp::ConsolidateText { artboard_index } => {
                let groups = detect_collinear_text_consolidations(model, *artboard_index);
                if !groups.is_empty() {
                    batch_ops.push(BatchOp::ConsolidateText { groups });
                }
            }
            BackendOp::FixMicroTypography {
                target,
                replacement_text,
            } => {
                let target_id = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                // `replacement_text` is one run's text. On a frame with several runs it would
                // overwrite the whole frame with that fragment, so such frames are left alone.
                let run_count = model
                    .texts
                    .iter()
                    .filter(|t| t.id.as_deref() == Some(target_id.as_str()))
                    .count();
                if run_count > 1 {
                    continue;
                }
                batch_ops.push(BatchOp::FixMicroTypography {
                    target_ids: vec![target_id],
                    replacement_text: (!replacement_text.is_empty())
                        .then(|| replacement_text.clone()),
                });
            }
            BackendOp::AddPanelLabels {
                artboard_index,
                labels,
                font_family,
                size,
                bold,
            } => {
                let ps_font = resolve_illustrator_label_font(font_family, *bold);
                let specs = labels
                    .iter()
                    .enumerate()
                    .map(|(lbl_i, (text, pos_mm))| PanelLabelSpec {
                        existing_id: None,
                        id: Some(deterministic_panel_label_id(*artboard_index, lbl_i, text)),
                        text: text.clone(),
                        x_pt: pos_mm.x.value() * PT_PER_MM,
                        y_pt: -pos_mm.y.value() * PT_PER_MM,
                        font_name: ps_font.clone(),
                        size_pt: size.value(),
                        color_rgb: Some([0, 0, 0]),
                    })
                    .collect();

                batch_ops.push(BatchOp::AddPanelLabels {
                    layer_name: None,
                    labels: specs,
                });
            }
            BackendOp::RemapColors { mappings } => {
                let rgb_mappings = mappings
                    .iter()
                    .map(|(from_c, to_c)| RgbColorMapping {
                        from_rgb: from_c.to_approx_srgb8(),
                        to_rgb: to_c.to_approx_srgb8(),
                    })
                    .collect();
                batch_ops.push(BatchOp::RemapColors {
                    target_ids: Vec::new(),
                    mappings: rgb_mappings,
                    tolerance: Some(2.0),
                });
            }
            BackendOp::EditText { target, new_text } => {
                let target_id = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                batch_ops.push(BatchOp::EditText {
                    target_id,
                    contents: new_text.clone(),
                    position_pt: None,
                });
            }
            BackendOp::MoveItem { target, delta } => {
                let target_id = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                // When moving a Panel, also move its attached `annotation_ids` together!
                let mut ids = vec![target_id.clone()];
                if let Some(panel) = model.panels.iter().find(|p| p.id == target_id) {
                    for ann_id in &panel.annotation_ids {
                        if !ids.contains(ann_id) {
                            ids.push(ann_id.clone());
                        }
                    }
                }
                batch_ops.push(BatchOp::Move {
                    target_ids: ids,
                    dx_mm: Some(delta.x.value()),
                    dy_mm: Some(delta.y.value()),
                    dx_pt: None,
                    dy_pt: None,
                });
            }
            BackendOp::DeleteItem { target } => {
                let target_id = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                batch_ops.push(BatchOp::Delete {
                    target_ids: vec![target_id],
                });
            }
        }
    }

    let mut req = BatchRequest::new(batch_ops);
    req.expected_fingerprint = Some(DocumentFingerprint::from_figure_fingerprint(
        expected_fingerprint,
    ));
    req
}

/// Computes exact inverse [`BackendOp`]s and an Illustrator [`UndoPlan`] from the pre-batch
/// [`FigureModel`] snapshot (in reverse execution order) so `undo` deterministically reverts
/// batches without calling `app.undo()`.
#[must_use]
pub fn compute_undo_plan(ops: &[BackendOp], pre_batch_model: &FigureModel) -> UndoPlan {
    let pairs = extract_locator_candidates_with_ids(pre_batch_model);
    let candidates: Vec<LocatorCandidate> = pairs.iter().map(|(c, _)| c.clone()).collect();

    let mut inverse_backend_ops = Vec::new();
    let mut inverse_jsx_ops = Vec::new();
    let mut requires_checkpoint_restore = false;

    for (rev_idx, op) in ops.iter().enumerate().rev() {
        match op {
            BackendOp::ResizeToWidth { artboard_index, .. } => {
                if let Some(ab) = pre_batch_model
                    .artboards
                    .iter()
                    .find(|a| a.index == *artboard_index)
                {
                    let orig_w = ab.width_mm();
                    let orig_h = ab.height_mm();
                    inverse_backend_ops.push(BackendOp::ResizeToWidth {
                        artboard_index: *artboard_index,
                        target_width: orig_w,
                    });
                    inverse_jsx_ops.push(BatchOp::ResizeToWidth {
                        artboard_index: *artboard_index,
                        target_width_mm: orig_w.value(),
                        target_height_mm: Some(orig_h.value()),
                        scale_artwork: true,
                        scale_strokes: false,
                    });
                }
            }
            BackendOp::SetFonts { target, .. } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, rev_idx);
                if let Some(orig_run) = pre_batch_model
                    .texts
                    .iter()
                    .find(|t| t.id.as_deref() == Some(tid.as_str()))
                {
                    let orig_font = orig_run
                        .postscript_name
                        .clone()
                        .unwrap_or_else(|| orig_run.font_family.clone());
                    inverse_backend_ops.push(BackendOp::SetFonts {
                        target: OpTarget::Id(tid.clone()),
                        font_family: orig_font.clone(),
                        size: Some(orig_run.effective_size),
                        transcoded_text: Some(orig_run.content.clone()),
                    });
                    inverse_jsx_ops.push(BatchOp::SetFonts {
                        target_ids: vec![tid],
                        font_name: Some(orig_font),
                        size_pt: Some(orig_run.local_size.value()),
                        transcoded_contents: Some(orig_run.content.clone()),
                        span_updates: Vec::new(),
                    });
                }
            }
            BackendOp::EnforceMinStroke { target, .. } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, rev_idx);
                if let Some(orig_st) = pre_batch_model
                    .strokes
                    .iter()
                    .find(|s| s.id.as_deref() == Some(tid.as_str()))
                {
                    inverse_backend_ops.push(BackendOp::EnforceMinStroke {
                        target: OpTarget::Id(tid.clone()),
                        min_width: orig_st.effective_width,
                    });
                    inverse_jsx_ops.push(BatchOp::EnforceMinStroke {
                        target_ids: vec![tid],
                        min_width_pt: orig_st.local_width.value(),
                        target_width_pt: Some(orig_st.local_width.value()),
                        force_exact: true,
                    });
                }
            }
            BackendOp::SetRasterEffectsDpi { .. } => {
                if let Some(orig_dpi) = pre_batch_model.raster_effects_dpi {
                    inverse_backend_ops.push(BackendOp::SetRasterEffectsDpi { dpi: orig_dpi });
                    inverse_jsx_ops.push(BatchOp::SetRasterEffectsDpi {
                        dpi: orig_dpi.value(),
                    });
                }
            }
            BackendOp::FixMicroTypography { target, .. } | BackendOp::EditText { target, .. } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, rev_idx);
                if let Some(orig_run) = pre_batch_model
                    .texts
                    .iter()
                    .find(|t| t.id.as_deref() == Some(tid.as_str()))
                {
                    inverse_backend_ops.push(BackendOp::EditText {
                        target: OpTarget::Id(tid.clone()),
                        new_text: orig_run.content.clone(),
                    });
                    inverse_jsx_ops.push(BatchOp::EditText {
                        target_id: tid,
                        contents: orig_run.content.clone(),
                        position_pt: None,
                    });
                }
            }
            BackendOp::AddPanelLabels {
                artboard_index,
                labels,
                ..
            } => {
                let mut created_ids = Vec::with_capacity(labels.len());
                for (lbl_i, (text, _)) in labels.iter().enumerate().rev() {
                    let cid = deterministic_panel_label_id(*artboard_index, lbl_i, text);
                    inverse_backend_ops.push(BackendOp::DeleteItem {
                        target: OpTarget::Id(cid.clone()),
                    });
                    created_ids.push(cid);
                }
                if !created_ids.is_empty() {
                    inverse_jsx_ops.push(BatchOp::Delete {
                        target_ids: created_ids,
                    });
                }
            }
            BackendOp::RemapColors { mappings } => {
                let rev_mappings: Vec<(ColorSpec, ColorSpec)> = mappings
                    .iter()
                    .map(|(from_c, to_c)| (*to_c, *from_c))
                    .collect();
                let jsx_mappings = rev_mappings
                    .iter()
                    .map(|(from_c, to_c)| RgbColorMapping {
                        from_rgb: from_c.to_approx_srgb8(),
                        to_rgb: to_c.to_approx_srgb8(),
                    })
                    .collect();
                inverse_backend_ops.push(BackendOp::RemapColors {
                    mappings: rev_mappings,
                });
                inverse_jsx_ops.push(BatchOp::RemapColors {
                    target_ids: Vec::new(),
                    mappings: jsx_mappings,
                    tolerance: Some(2.0),
                });
            }
            BackendOp::MoveItem { target, delta } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, rev_idx);
                let inv_delta = PointMm::new(-delta.x, -delta.y);
                inverse_backend_ops.push(BackendOp::MoveItem {
                    target: OpTarget::Id(tid.clone()),
                    delta: inv_delta,
                });
                let mut ids = vec![tid.clone()];
                if let Some(panel) = pre_batch_model.panels.iter().find(|p| p.id == tid) {
                    for ann_id in &panel.annotation_ids {
                        if !ids.contains(ann_id) {
                            ids.push(ann_id.clone());
                        }
                    }
                }
                inverse_jsx_ops.push(BatchOp::Move {
                    target_ids: ids,
                    dx_mm: Some(inv_delta.x.value()),
                    dy_mm: Some(inv_delta.y.value()),
                    dx_pt: None,
                    dy_pt: None,
                });
            }
            BackendOp::ConsolidateText { .. } | BackendOp::DeleteItem { .. } => {
                requires_checkpoint_restore = true;
            }
        }
    }

    UndoPlan {
        inverse_backend_ops,
        inverse_batch_request: BatchRequest::new(inverse_jsx_ops),
        requires_checkpoint_restore,
    }
}

/// Applies returned Illustrator item deltas and executed [`BackendOp`] semantics to update
/// `model` in-place without incurring an extra `dump` round trip to Illustrator.
pub fn apply_batch_deltas_to_model(
    model: &mut FigureModel,
    ops: &[BackendOp],
    result: &ApplyBatchResult,
) {
    let pairs = extract_locator_candidates_with_ids(model);
    let candidates: Vec<LocatorCandidate> = pairs.iter().map(|(c, _)| c.clone()).collect();

    for (op_idx, op) in ops.iter().enumerate() {
        match op {
            BackendOp::ResizeToWidth {
                artboard_index,
                target_width,
            } => {
                if let Some(ab) = model
                    .artboards
                    .iter_mut()
                    .find(|a| a.index == *artboard_index)
                {
                    let old_rect = ab.rect;
                    let old_w = old_rect.width().value();
                    let ratio = if old_w > 1e-6 {
                        target_width.value() / old_w
                    } else {
                        1.0
                    };
                    let new_h = old_rect.height().value() * ratio;
                    ab.rect = ArtboardRect::from_xywh_mm(
                        old_rect.left.value(),
                        old_rect.top.value(),
                        target_width.value(),
                        new_h,
                    );

                    let scale_rect_in_ab = |r: &ArtboardRect| -> ArtboardRect {
                        let nl = old_rect.left.value()
                            + (r.left.value() - old_rect.left.value()) * ratio;
                        let nt =
                            old_rect.top.value() + (r.top.value() - old_rect.top.value()) * ratio;
                        ArtboardRect::from_xywh_mm(
                            nl,
                            nt,
                            r.width().value() * ratio,
                            r.height().value() * ratio,
                        )
                    };

                    for t in &mut model.texts {
                        if t.placement.artboard_index() == Some(*artboard_index) {
                            t.bounds = scale_rect_in_ab(&t.bounds);
                        }
                    }
                    for s in &mut model.strokes {
                        if s.placement.artboard_index() == Some(*artboard_index) {
                            s.bounds = scale_rect_in_ab(&s.bounds);
                        }
                    }
                    for r in &mut model.rasters {
                        if r.placement.artboard_index() == Some(*artboard_index) {
                            r.bounds = scale_rect_in_ab(&r.bounds);
                            if let Some(ppi) = Ppi::effective_2d_min(
                                r.width_px,
                                r.height_px,
                                r.bounds.width(),
                                r.bounds.height(),
                            ) {
                                r.effective_ppi = ppi;
                            }
                        }
                    }
                    for p in &mut model.panels {
                        if p.artboard_index == *artboard_index {
                            p.bounds = scale_rect_in_ab(&p.bounds);
                            p.inner_axes_bounds =
                                p.inner_axes_bounds.as_ref().map(scale_rect_in_ab);
                        }
                    }
                }
            }
            BackendOp::SetFonts {
                target,
                font_family,
                size,
                transcoded_text,
            } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                for run in model
                    .texts
                    .iter_mut()
                    .filter(|t| t.id.as_deref() == Some(tid.as_str()))
                {
                    if run.encoding_class == FontEncodingClass::LatexMath
                        && transcoded_text.is_none()
                    {
                        if let Some(eff) = size {
                            let sigma = run.transform.sigma_min().max(1e-6);
                            run.effective_size = *eff;
                            run.local_size = eff
                                .unscale_to_local(sigma)
                                .unwrap_or(LocalPt::new(eff.value()));
                        }
                        continue;
                    }

                    if let Some(explicit) = transcoded_text {
                        run.content.clone_from(explicit);
                        run.encoding_class = FontEncodingClass::from_font_name(font_family);
                    } else if matches!(
                        run.encoding_class,
                        FontEncodingClass::AdobeSymbol | FontEncodingClass::ZapfDingbats
                    ) {
                        let rep = transcode_run(&run.content, run.encoding_class);
                        if rep.can_change_font_safely {
                            run.content = rep.text;
                            run.encoding_class = FontEncodingClass::Unicode;
                        }
                    }

                    let (weight, italic) = infer_weight_and_italic(Some(font_family), "");
                    run.postscript_name = Some(font_family.clone());
                    run.font_family = normalize_font_family(font_family);
                    run.weight = weight;
                    run.italic = italic;
                    run.notdef_count = count_notdef_glyphs(&run.content);

                    if let Some(eff) = size {
                        let sigma = run.transform.sigma_min().max(1e-6);
                        run.effective_size = *eff;
                        run.local_size = eff
                            .unscale_to_local(sigma)
                            .unwrap_or(LocalPt::new(eff.value()));
                    }

                    let est_w = estimate_text_width_mm(
                        &run.content,
                        &run.font_family,
                        run.weight.is_bold(),
                        run.effective_size,
                    );
                    let est_h = run.effective_size.to_mm();
                    run.bounds = ArtboardRect::from_xywh_mm(
                        run.bounds.left.value(),
                        run.bounds.top.value(),
                        est_w.value().max(0.1),
                        est_h.value().max(0.1),
                    );
                }
            }
            BackendOp::EnforceMinStroke { target, min_width } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                if let Some(st) = model
                    .strokes
                    .iter_mut()
                    .find(|s| s.id.as_deref() == Some(tid.as_str()))
                    && st.effective_width < *min_width
                {
                    let sigma = st.transform.sigma_min().max(1e-6);
                    st.effective_width = *min_width;
                    st.local_width = min_width
                        .unscale_to_local(sigma)
                        .unwrap_or(LocalPt::new(min_width.value()));
                }
            }
            BackendOp::SetRasterEffectsDpi { dpi } => {
                model.raster_effects_dpi = Some(*dpi);
            }
            BackendOp::ConsolidateText { artboard_index } => {
                let groups = detect_collinear_text_consolidations(model, *artboard_index);
                for grp in groups {
                    if let Some(prim) = model
                        .texts
                        .iter_mut()
                        .find(|t| t.id.as_deref() == Some(grp.primary_id.as_str()))
                    {
                        prim.content = grp.merged_contents;
                    }
                    model
                        .texts
                        .retain(|t| !t.id.as_ref().is_some_and(|id| grp.merge_ids.contains(id)));
                }
            }
            BackendOp::FixMicroTypography {
                target,
                replacement_text,
            } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                for run in model
                    .texts
                    .iter_mut()
                    .filter(|t| t.id.as_deref() == Some(tid.as_str()))
                {
                    if !replacement_text.is_empty() {
                        run.content.clone_from(replacement_text);
                    }
                }
            }
            BackendOp::AddPanelLabels {
                artboard_index,
                labels,
                font_family,
                size,
                bold,
            } => {
                let ps_font = resolve_illustrator_label_font(font_family, *bold);
                let fam_clean = normalize_font_family(font_family);
                let weight = if *bold {
                    FontWeight::Bold
                } else {
                    FontWeight::Regular
                };
                for (lbl_i, (text, pos_mm)) in labels.iter().enumerate() {
                    let cid = deterministic_panel_label_id(*artboard_index, lbl_i, text);
                    let w_mm = estimate_text_width_mm(text, &fam_clean, *bold, *size);
                    let h_mm = size.to_mm();
                    let bounds = ArtboardRect::from_xywh_mm(
                        pos_mm.x.value(),
                        pos_mm.y.value(),
                        w_mm.value().max(0.5),
                        h_mm.value().max(0.5),
                    );
                    let placement = bounds.classify_placement(&model.artboards);
                    let mut note = figmend_model::NotePayload::new(cid.clone());
                    note.text_role_override = Some(TextRole::PanelLabel);

                    model.texts.push(TextRun {
                        id: Some(cid),
                        content: text.clone(),
                        font_family: fam_clean.clone(),
                        postscript_name: Some(ps_font.clone()),
                        weight,
                        italic: false,
                        encoding_class: FontEncodingClass::Unicode,
                        notdef_count: 0,
                        font_embedded: Some(true),
                        is_type3_font: false,
                        is_outlined: false,
                        local_size: LocalPt::new(size.value()),
                        effective_size: *size,
                        transform: Transform2D::IDENTITY,
                        bounds,
                        placement,
                        role: TextRole::PanelLabel,
                        line_id: None,
                        fill_color: Some(ColorSpec::Rgb { r: 0, g: 0, b: 0 }),
                        panel_id: None,
                        layer_path: Vec::new(),
                        note: Some(note),
                    });
                }
            }
            BackendOp::RemapColors { mappings } => {
                let remap_spec = |spec: &mut ColorSpec| {
                    let cur_rgb = spec.to_approx_srgb8();
                    for (from_c, to_c) in mappings {
                        let f = from_c.to_approx_srgb8();
                        if cur_rgb[0].abs_diff(f[0]) <= 2
                            && cur_rgb[1].abs_diff(f[1]) <= 2
                            && cur_rgb[2].abs_diff(f[2]) <= 2
                        {
                            *spec = *to_c;
                            break;
                        }
                    }
                };
                for t in &mut model.texts {
                    if let Some(fc) = &mut t.fill_color {
                        remap_spec(fc);
                    }
                }
                for s in &mut model.strokes {
                    if let Some(sc) = &mut s.stroke_color {
                        remap_spec(sc);
                    }
                    if let Some(fc) = &mut s.fill_color {
                        remap_spec(fc);
                    }
                }
            }
            BackendOp::EditText { target, new_text } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                for run in model
                    .texts
                    .iter_mut()
                    .filter(|t| t.id.as_deref() == Some(tid.as_str()))
                {
                    run.content.clone_from(new_text);
                }
            }
            BackendOp::MoveItem { target, delta } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                let shift = |b: &mut ArtboardRect| {
                    *b = ArtboardRect::from_mm(
                        b.left.value() + delta.x.value(),
                        b.top.value() + delta.y.value(),
                        b.right.value() + delta.x.value(),
                        b.bottom.value() + delta.y.value(),
                    );
                };
                let mut move_ids = vec![tid.clone()];
                if let Some(panel) = model.panels.iter_mut().find(|p| p.id == tid) {
                    shift(&mut panel.bounds);
                    if let Some(inner) = &mut panel.inner_axes_bounds {
                        shift(inner);
                    }
                    move_ids.extend(panel.annotation_ids.iter().cloned());
                }
                for t in &mut model.texts {
                    if t.id.as_ref().is_some_and(|id| move_ids.contains(id)) {
                        shift(&mut t.bounds);
                    }
                }
                for s in &mut model.strokes {
                    if s.id.as_ref().is_some_and(|id| move_ids.contains(id)) {
                        shift(&mut s.bounds);
                    }
                }
                for r in &mut model.rasters {
                    if r.id.as_ref().is_some_and(|id| move_ids.contains(id)) {
                        shift(&mut r.bounds);
                    }
                }
            }
            BackendOp::DeleteItem { target } => {
                let tid = resolve_target_id_best_effort(target, &pairs, &candidates, op_idx);
                model
                    .texts
                    .retain(|t| t.id.as_deref() != Some(tid.as_str()));
                model
                    .strokes
                    .retain(|s| s.id.as_deref() != Some(tid.as_str()));
                model
                    .rasters
                    .retain(|r| r.id.as_deref() != Some(tid.as_str()));
                model.panels.retain(|p| p.id != tid);
            }
        }
    }

    // Apply exact post-mutation geometric_bounds_pt returned from Illustrator for any changed items.
    apply_changed_item_summaries(model, &result.changed_items);

    model.colors = aggregate_color_usage(&model.texts, &model.strokes, model.document_color_mode);
    model.reclassify_placements();

    model.fingerprint.artboard_count = result.fingerprint.artboard_count;
    model.fingerprint.item_count = result.fingerprint.page_item_count;
    model.fingerprint.is_modified = result.fingerprint.modified;
    if result.mutated {
        model.fingerprint.file_blake3_hex = None;
    }
}

pub(crate) fn apply_changed_item_summaries(
    model: &mut FigureModel,
    changed: &[ChangedItemSummary],
) {
    for item in changed {
        let Some(id) = item.id.as_deref() else {
            continue;
        };
        if item.typename == "deleted" {
            model.texts.retain(|t| t.id.as_deref() != Some(id));
            model.strokes.retain(|s| s.id.as_deref() != Some(id));
            model.rasters.retain(|r| r.id.as_deref() != Some(id));
            model.panels.retain(|p| p.id != id);
            continue;
        }
        let new_bounds = ArtboardRect::from_illustrator_bounds_pt(item.geometric_bounds_pt);
        for t in &mut model.texts {
            if t.id.as_deref() == Some(id) {
                t.bounds = new_bounds;
            }
        }
        for s in &mut model.strokes {
            if s.id.as_deref() == Some(id) {
                s.bounds = new_bounds;
            }
        }
        for r in &mut model.rasters {
            if r.id.as_deref() == Some(id) {
                r.bounds = new_bounds;
                if let Some(ppi) = Ppi::effective_2d_min(
                    r.width_px,
                    r.height_px,
                    r.bounds.width(),
                    r.bounds.height(),
                ) {
                    r.effective_ppi = ppi;
                }
            }
        }
        for p in &mut model.panels {
            if p.id == id {
                p.bounds = new_bounds;
            }
        }
    }
}

fn convert_color_dump(c: &ColorDump) -> Option<ColorSpec> {
    match *c {
        ColorDump::None | ColorDump::Other { .. } => None,
        ColorDump::Rgb { r, g, b } => Some(ColorSpec::Rgb {
            r: r.clamp(0.0, 255.0).round() as u8,
            g: g.clamp(0.0, 255.0).round() as u8,
            b: b.clamp(0.0, 255.0).round() as u8,
        }),
        ColorDump::Cmyk { c, m, y, k } => Some(ColorSpec::Cmyk {
            c: (c / 100.0).clamp(0.0, 1.0),
            m: (m / 100.0).clamp(0.0, 1.0),
            y: (y / 100.0).clamp(0.0, 1.0),
            k: (k / 100.0).clamp(0.0, 1.0),
        }),
        ColorDump::Gray { gray } => Some(ColorSpec::Gray {
            v: (1.0 - (gray / 100.0).clamp(0.0, 1.0)).clamp(0.0, 1.0),
        }),
    }
}

fn is_near_white(spec: ColorSpec) -> bool {
    let [r, g, b] = spec.to_approx_srgb8();
    r >= 250 && g >= 250 && b >= 250
}

fn normalize_font_family(raw: &str) -> String {
    let clean = strip_pdf_subset_prefix(raw).trim();
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("arial") {
        "Arial".to_owned()
    } else if lower.starts_with("helvetica") {
        "Helvetica".to_owned()
    } else if lower.starts_with("symbol") {
        "Symbol".to_owned()
    } else if lower.contains("times") {
        "Times New Roman".to_owned()
    } else {
        clean.to_owned()
    }
}

/// PostScript name to hand to Illustrator's `app.textFonts.getByName` for `font_family`,
/// keeping the weight and slant of the run being restyled.
///
/// `getByName` takes PostScript names ("ArialMT"), not family names ("Arial"), so sending the
/// family failed preflight for Arial and silently reset bold or italic runs to regular for
/// Helvetica. When the family is not changing, the run's own PostScript name is kept as is.
fn illustrator_font_name_for_run(font_family: &str, run: Option<&TextRun>) -> String {
    let (mut bold, italic) = run.map_or((false, false), |r| (r.weight.is_bold(), r.italic));
    // The planner asks for a weight with a family suffix ("Arial Bold" / "Arial Regular").
    let trimmed = font_family.trim();
    let (font_family, weight_forced) = if let Some(base) = trimmed.strip_suffix(" Bold") {
        bold = true;
        (base, true)
    } else if let Some(base) = trimmed.strip_suffix(" Regular") {
        bold = false;
        (base, true)
    } else {
        (trimmed, false)
    };
    if let Some(r) = run
        && !weight_forced
        && r.font_family.eq_ignore_ascii_case(font_family.trim())
        && let Some(ps) = r.postscript_name.as_deref()
    {
        return figmend_model::strip_pdf_subset_prefix(ps).to_owned();
    }
    match (
        font_family.trim().to_ascii_lowercase().as_str(),
        bold,
        italic,
    ) {
        ("arial", false, false) => "ArialMT".to_owned(),
        ("arial", true, false) => "Arial-BoldMT".to_owned(),
        ("arial", false, true) => "Arial-ItalicMT".to_owned(),
        ("arial", true, true) => "Arial-BoldItalicMT".to_owned(),
        ("helvetica", false, false) => "Helvetica".to_owned(),
        ("helvetica", true, false) => "Helvetica-Bold".to_owned(),
        ("helvetica", false, true) => "Helvetica-Oblique".to_owned(),
        ("helvetica", true, true) => "Helvetica-BoldOblique".to_owned(),
        _ => font_family.to_owned(),
    }
}

fn resolve_illustrator_label_font(font_family: &str, bold: bool) -> String {
    let lower = font_family.trim().to_ascii_lowercase();
    if lower == "arial" {
        if bold {
            "Arial-BoldMT".to_owned()
        } else {
            "ArialMT".to_owned()
        }
    } else if lower == "helvetica" {
        if bold {
            "Helvetica-Bold".to_owned()
        } else {
            "Helvetica".to_owned()
        }
    } else {
        font_family.to_owned()
    }
}

fn infer_weight_and_italic(ps_name: Option<&str>, style: &str) -> (FontWeight, bool) {
    let combined = format!("{} {}", ps_name.unwrap_or(""), style).to_ascii_lowercase();
    let italic = combined.contains("italic") || combined.contains("oblique");
    let weight = if combined.contains("black") || combined.contains("heavy") {
        FontWeight::Black
    } else if combined.contains("semibold") || combined.contains("demi") {
        FontWeight::SemiBold
    } else if combined.contains("bold") || combined.ends_with("-bd") || combined.ends_with("bdmt") {
        FontWeight::Bold
    } else if combined.contains("medium") {
        FontWeight::Medium
    } else if combined.contains("light") || combined.contains("thin") {
        FontWeight::Light
    } else {
        FontWeight::Regular
    };
    (weight, italic)
}

fn count_notdef_glyphs(text: &str) -> usize {
    text.chars()
        .filter(|&c| c == '\u{FFFD}' || c == '\u{FFFF}' || c == '\u{0000}')
        .count()
}

fn find_enclosing_panel_id(
    artboard_index: usize,
    bounds: &ArtboardRect,
    panels: &[Panel],
) -> Option<String> {
    panels
        .iter()
        .filter(|p| {
            p.artboard_index == artboard_index && p.bounds.contains_rect_with_tolerance(bounds, 1.0)
        })
        .min_by(|a, b| {
            a.bounds
                .area_mm2()
                .partial_cmp(&b.bounds.area_mm2())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|p| p.id.clone())
}

fn find_enclosing_or_nearest_panel_id(
    artboard_index: usize,
    bounds: &ArtboardRect,
    panels: &[Panel],
) -> Option<String> {
    if let Some(enclosing) = find_enclosing_panel_id(artboard_index, bounds, panels) {
        return Some(enclosing);
    }
    let center = bounds.center();
    panels
        .iter()
        .filter(|p| p.artboard_index == artboard_index)
        .map(|p| (p, p.bounds.top_left().distance_to(center)))
        .filter(|(_, dist)| dist.value() <= 15.0)
        .min_by(|(_, d1), (_, d2)| {
            d1.value()
                .partial_cmp(&d2.value())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(p, _)| p.id.clone())
}

fn resolve_text_role(
    raw_text: &str,
    weight: FontWeight,
    transform: Transform2D,
    bounds: &ArtboardRect,
    note: Option<&figmend_model::NotePayload>,
    panel_id: Option<&str>,
    panels: &mut [Panel],
) -> TextRole {
    if let Some(n) = note {
        if n.is_annotation {
            return TextRole::Annotation;
        }
        if let Some(override_role) = n.text_role_override {
            return override_role;
        }
    }

    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return TextRole::Unknown;
    }

    // 1. Subfigure panel label (`a`..`z`, `A`..`Z`, `(a)`..`(z)`)
    let bare_label = trimmed
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(trimmed);
    if bare_label.len() == 1
        && bare_label.chars().all(|c| c.is_ascii_alphabetic())
        && (weight.is_bold()
            || panel_id.is_some_and(|pid| {
                panels.iter().any(|p| {
                    p.id == pid
                        && bounds.top_left().distance_to(p.bounds.top_left()).value() <= 18.0
                })
            }))
    {
        if let Some(pid) = panel_id
            && let Some(panel) = panels.iter_mut().find(|p| p.id == pid && p.label.is_none())
        {
            panel.label = Some(bare_label.to_owned());
        }
        return TextRole::PanelLabel;
    }

    // 2. Statistical annotations (`*`, `**`, `***`, `n.s.`, `p < 0.01`, `P = 0.03`)
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.chars().all(|c| c == '*')
        || lower == "ns"
        || lower == "n.s."
        || lower.starts_with("p <")
        || lower.starts_with("p =")
        || lower.starts_with("p<")
        || lower.starts_with("p=")
    {
        return TextRole::Annotation;
    }

    // 3. Numeric / scientific tick labels (`0`, `-5`, `−5`, `10⁻³`, `0.05`, `100%`)
    if looks_like_tick_label(trimmed) {
        return TextRole::TickLabel;
    }

    // 4. Rotated (~90 deg Y-axis title) or unit-bearing axis title (`Time (min)`)
    let (a, b, _, _, _, _) = transform.components();
    let is_vertical_rotated =
        b.abs() > 0.7 * (a.hypot(b)).max(1e-6) && a.abs() < 0.35 * (a.hypot(b)).max(1e-6);
    if is_vertical_rotated || (trimmed.contains('(') && trimmed.ends_with(')')) {
        return TextRole::AxisTitle;
    }

    TextRole::Body
}

fn looks_like_tick_label(s: &str) -> bool {
    let has_digit = s.chars().any(|c| {
        c.is_ascii_digit() || matches!(c, '⁰' | '¹' | '²' | '³' | '⁴' | '⁵' | '⁶' | '⁷' | '⁸' | '⁹')
    });
    has_digit
        && s.chars().all(|c| {
            c.is_ascii_digit()
                || matches!(
                    c,
                    '-' | '+'
                        | '\u{2212}'
                        | '.'
                        | ','
                        | '%'
                        | 'e'
                        | 'E'
                        | '^'
                        | '×'
                        | ' '
                        | '⁰'
                        | '¹'
                        | '²'
                        | '³'
                        | '⁴'
                        | '⁵'
                        | '⁶'
                        | '⁷'
                        | '⁸'
                        | '⁹'
                        | '⁻'
                )
        })
}

fn aggregate_color_usage(
    texts: &[TextRun],
    strokes: &[StrokeItem],
    doc_mode: ColorMode,
) -> Vec<ColorUsage> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct BucketKey {
        artboard: Option<usize>,
        panel: Option<String>,
        rgb: [u8; 3],
    }

    let mut map: BTreeMap<BucketKey, ColorUsage> = BTreeMap::new();
    let mut record = |spec: ColorSpec,
                      ab: Option<usize>,
                      panel: Option<String>,
                      in_stroke: bool,
                      in_fill: bool| {
        let mode = match spec {
            ColorSpec::Rgb { .. } => ColorMode::Rgb,
            ColorSpec::Cmyk { .. } => ColorMode::Cmyk,
            ColorSpec::Gray { .. } => ColorMode::Grayscale,
        };
        let key = BucketKey {
            artboard: ab,
            panel: panel.clone(),
            rgb: spec.to_approx_srgb8(),
        };
        let entry = map.entry(key).or_insert_with(|| ColorUsage {
            color: spec,
            color_mode: if mode == ColorMode::Unknown {
                doc_mode
            } else {
                mode
            },
            icc_profile: None,
            usage_count: 0,
            artboard_index: ab,
            panel_id: panel,
            used_in_strokes: false,
            used_in_fills: false,
        });
        entry.usage_count += 1;
        entry.used_in_strokes |= in_stroke;
        entry.used_in_fills |= in_fill;
    };

    for t in texts {
        if let Some(ab) = t.placement.artboard_index()
            && let Some(fc) = t.fill_color
        {
            record(fc, Some(ab), t.panel_id.clone(), false, true);
        }
    }
    for s in strokes {
        if let Some(ab) = s.placement.artboard_index() {
            if let Some(sc) = s.stroke_color {
                record(sc, Some(ab), s.panel_id.clone(), true, false);
            }
            if let Some(fc) = s.fill_color {
                record(fc, Some(ab), s.panel_id.clone(), false, true);
            }
        }
    }

    map.into_values().collect()
}

fn deterministic_panel_label_id(artboard_index: usize, idx: usize, text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(4)
        .collect();
    format!("fm_lbl_ab{artboard_index}_{idx}_{clean}")
}

fn detect_collinear_text_consolidations(
    model: &FigureModel,
    artboard_index: usize,
) -> Vec<TextConsolidationGroup> {
    let mut candidates: Vec<&TextRun> = model
        .texts
        .iter()
        .filter(|t| {
            t.placement.artboard_index() == Some(artboard_index)
                && t.id.is_some()
                && !matches!(t.role, TextRole::TickLabel | TextRole::PanelLabel)
        })
        .collect();

    candidates.sort_by(|a, b| {
        a.bounds
            .top
            .value()
            .partial_cmp(&b.bounds.top.value())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.bounds
                    .left
                    .value()
                    .partial_cmp(&b.bounds.left.value())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut groups = Vec::new();
    let mut used = vec![false; candidates.len()];

    for i in 0..candidates.len() {
        if used[i] {
            continue;
        }
        let first = candidates[i];
        let Some(primary_id) = first.id.clone() else {
            continue;
        };
        let mut merged_text = first.content.clone();
        let mut merge_ids = Vec::new();
        let mut cur_right = first.bounds.right.value();

        for j in (i + 1)..candidates.len() {
            if used[j] {
                continue;
            }
            let next = candidates[j];
            if next.id.as_deref() == Some(primary_id.as_str()) {
                continue;
            }
            let same_baseline = (next.bounds.top.value() - first.bounds.top.value()).abs() <= 0.35;
            let same_font = next.font_family == first.font_family
                && (next.effective_size.value() - first.effective_size.value()).abs() <= 0.2;
            let gap_mm = next.bounds.left.value() - cur_right;
            if same_baseline
                && same_font
                && (-0.3..=1.5).contains(&gap_mm)
                && let Some(nid) = &next.id
            {
                used[j] = true;
                merge_ids.push(nid.clone());
                merged_text.push_str(&next.content);
                cur_right = next.bounds.right.value();
            }
        }

        if !merge_ids.is_empty() {
            used[i] = true;
            groups.push(TextConsolidationGroup {
                primary_id,
                merge_ids,
                merged_contents: merged_text,
                position_pt: None,
            });
        }
    }

    groups
}
