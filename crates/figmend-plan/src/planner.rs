use std::collections::BTreeSet;

use figmend_model::{
    ArtboardMm, BackendOp, ColorMode, DEFAULT_ANISOTROPY_THRESHOLD, EffectivePt, FigureFingerprint,
    FigureModel, FontEncodingClass, Locator, ObjectKind, OpTarget, PanelProvenance, PointMm,
    RasterClass, StrokeItem, TextRole, TextRun, hash_canonical_text_blake3, transcode_run,
};
use figmend_rules::{
    ArtboardScope, ColumnSpec, ComplianceReport, Finding, Fixability, PanelLabelWeight,
    ResolvedProfile, RuleId, RuleToggle, canonical_font_family_name, check_categorical_palette_cvd,
    model_at_print_scale, parse_panel_label_token, print_scale_for_artboard,
    rewrite_scientific_minus_signs, suggest_okabe_ito_remap,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// User/project policy deciding how failing embedded plot panels are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanelFixPolicy {
    /// Report A/B recommendation and let user/agent decide (default).
    #[default]
    Ask,
    /// Prefer Option A (`.mplstyle` / `ggplot2` re-export and `replace_panel`).
    Reexport,
    /// Prefer Option B (`normalize_panel` in-place batch fixes).
    Normalize,
}

/// Recommended remediation strategy for an individual panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanelActionChoice {
    OptionAReexport,
    OptionBNormalize,
}

/// Per-panel evaluation recorded in [`FixPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PanelPlanSummary {
    pub panel_id: String,
    pub artboard_index: usize,
    pub recommended: PanelActionChoice,
    pub reason: String,
    pub max_font_growth_ratio: f64,
    pub anisotropy_ratio: f64,
    pub predicted_overlaps: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<PanelProvenance>,
}

/// Zero-mutation preflight requirements verified before applying a batch in Illustrator.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct PreflightRequirements {
    pub required_fonts: Vec<String>,
    pub target_artboards: Vec<usize>,
    pub expected_fingerprint: FigureFingerprint,
    pub requires_structural_checkpoint: bool,
}

/// Options controlling [`build_fix_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanOptions {
    #[serde(default)]
    pub column: ColumnSpec,
    #[serde(default)]
    pub artboard_scope: ArtboardScope,
    #[serde(default)]
    pub panel_policy: PanelFixPolicy,
    /// When `true` (default), includes synchronized vector + legend Okabe–Ito color remapping.
    pub remap_cvd_vectors: bool,
    /// Also plan changes for lines the PDF stores as separately positioned pieces. Only an
    /// engine that edits whole text objects (VectorCraft) can carry those out.
    #[serde(default)]
    pub include_split_lines: bool,
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            column: ColumnSpec::Single,
            artboard_scope: ArtboardScope::All,
            panel_policy: PanelFixPolicy::Ask,
            remap_cvd_vectors: false,
            include_split_lines: false,
        }
    }
}

/// Complete backend-neutral fix batch + deterministic inverse operations (`undo`) + preflight spec.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FixPlan {
    pub profile_id: String,
    pub variant: String,
    pub column: ColumnSpec,
    pub ops: Vec<BackendOp>,
    /// Deterministic inverse operations (in reverse execution order) for `undo(handle)`,
    /// avoiding Illustrator's native undo-stack overflow on large figures.
    pub inverse_ops: Vec<BackendOp>,
    pub panel_summaries: Vec<PanelPlanSummary>,
    pub manual_findings: Vec<Finding>,
    pub preflight: PreflightRequirements,
}

/// Plans backend-neutral [`BackendOp`]s and exact `inverse_ops` from `model`, `report`, and `profile`.
pub fn build_fix_plan(
    model: &FigureModel,
    report: &ComplianceReport,
    profile: &ResolvedProfile,
    opts: &PlanOptions,
) -> FixPlan {
    let mut forward_ops: Vec<BackendOp> = Vec::new();
    let mut reverse_ops_chronological: Vec<BackendOp> = Vec::new();
    let mut required_fonts: BTreeSet<String> = BTreeSet::new();
    let mut target_artboards: BTreeSet<usize> = BTreeSet::new();
    let mut requires_structural_checkpoint = false;

    let primary_font = profile
        .fonts
        .allowed
        .first()
        .cloned()
        .unwrap_or_else(|| "Arial".to_owned());

    // 1. Evaluate Option A vs Option B per panel (A when text grows > 30%, anisotropy > 1.02, or overlaps > 0)
    let mut panel_summaries = Vec::new();
    let mut reexport_only_panels: BTreeSet<(usize, String)> = BTreeSet::new();

    for panel in &model.panels {
        if !opts.artboard_scope.matches(
            panel.artboard_index,
            &artboard_name(model, panel.artboard_index),
        ) {
            continue;
        }
        let anisotropy_ratio = panel.transform.anisotropy_ratio();
        let mut max_growth = 1.0_f64;
        for run in model.active_texts(Some(panel.artboard_index)) {
            if run.panel_id.as_deref() == Some(panel.id.as_str())
                && run.role != TextRole::PanelLabel
            {
                let eff = if run.effective_size.value() > 0.0 {
                    run.effective_size.value()
                } else {
                    run.transform.effective_size(run.local_size).value()
                };
                if eff > 0.0 && eff < profile.fonts.min_size_pt.value() {
                    let ratio = profile.fonts.min_size_pt.value() / eff;
                    if ratio > max_growth {
                        max_growth = ratio;
                    }
                }
            }
        }
        let predicted_overlaps = report
            .findings
            .iter()
            .filter(|f| {
                f.rule_id == RuleId::PredictedTextOverlap
                    && f.artboard_index == Some(panel.artboard_index)
                    && f.panel_id.as_deref() == Some(panel.id.as_str())
            })
            .count();

        let (recommended, reason) = if anisotropy_ratio > DEFAULT_ANISOTROPY_THRESHOLD {
            (
                PanelActionChoice::OptionAReexport,
                format!(
                    "Panel has non-uniform stretch (sigma_max/sigma_min = {:.3} > {:.2})",
                    anisotropy_ratio, DEFAULT_ANISOTROPY_THRESHOLD
                ),
            )
        } else if max_growth > 1.30 {
            (
                PanelActionChoice::OptionAReexport,
                format!(
                    "Text must grow by {:.0}% (> 30% threshold), risking crowding unless re-exported",
                    (max_growth - 1.0) * 100.0
                ),
            )
        } else if predicted_overlaps > 0 {
            (
                PanelActionChoice::OptionAReexport,
                format!(
                    "{predicted_overlaps} predicted text bounding-box collision(s) on enlargement"
                ),
            )
        } else {
            (
                PanelActionChoice::OptionBNormalize,
                "Adjustments are <= 30% with uniform aspect ratio and zero predicted overlaps"
                    .to_owned(),
            )
        };

        if opts.panel_policy == PanelFixPolicy::Reexport {
            reexport_only_panels.insert((panel.artboard_index, panel.id.clone()));
        }

        panel_summaries.push(PanelPlanSummary {
            panel_id: panel.id.clone(),
            artboard_index: panel.artboard_index,
            recommended,
            reason,
            max_font_growth_ratio: max_growth,
            anisotropy_ratio,
            predicted_overlaps,
            provenance: panel.provenance.clone(),
        });
    }

    // 2. Document Raster Effects DPI fix
    if let Some(cur_dpi) = model.raster_effects_dpi
        && cur_dpi.value() + 0.1 < profile.raster.min_effects_dpi.value()
    {
        forward_ops.push(BackendOp::SetRasterEffectsDpi {
            dpi: profile.raster.min_effects_dpi,
        });
        reverse_ops_chronological.push(BackendOp::SetRasterEffectsDpi { dpi: cur_dpi });
    }

    // 3. Per-artboard operations
    for ab in &model.artboards {
        if !opts.artboard_scope.matches(ab.index, &ab.name) {
            continue;
        }
        target_artboards.insert(ab.index);

        // 3a. Reduce the figure to the column width when it is too wide. The factor is the
        // same one the checker judges sizes at, so the plan and the report agree. Figures are
        // never enlarged: a figure narrower than the column is reported, not stretched.
        let print_scale = print_scale_for_artboard(model, ab.index, ab.rect, profile, opts.column);
        if print_scale < 0.999 {
            forward_ops.push(BackendOp::ResizeToWidth {
                artboard_index: ab.index,
                target_width: ArtboardMm(ab.width_mm().value() * print_scale),
            });
            reverse_ops_chronological.push(BackendOp::ResizeToWidth {
                artboard_index: ab.index,
                target_width: ab.width_mm(),
            });
        }
        // Everything below is planned against the figure as it will be after that reduction;
        // planning sizes against the unreduced figure is what used to leave compliant 6 pt
        // text at 4.85 pt once the resize had been applied.
        let sized_model;
        let sized: &FigureModel = if print_scale < 0.999 {
            sized_model = model_at_print_scale(model, ab.index, print_scale);
            &sized_model
        } else {
            model
        };

        // 3b. Text fixes: safe Symbol/ZapfDingbats -> Unicode transcoding + font family + size clamp + micro-typography
        for run in sized.active_texts(Some(ab.index)) {
            // A line stored as separately positioned pieces cannot be retyped or resized one
            // piece at a time without breaking it; those are reported as manual findings.
            if !opts.include_split_lines && model.is_piece_of_split_line(run) {
                continue;
            }
            if run.is_outlined || run.notdef_count > 0 {
                continue;
            }
            if let Some(pid) = run.panel_id.as_deref()
                && reexport_only_panels.contains(&(ab.index, pid.to_owned()))
            {
                continue;
            }

            let target_ref = make_text_target(run, ab.index, &ab.name);
            let orig_eff_pt = if run.effective_size.value() > 0.0 {
                run.effective_size
            } else {
                run.transform.effective_size(run.local_size)
            };

            let norm_family = canonical_font_family_name(&run.font_family);
            let font_allowed = profile
                .fonts
                .allowed
                .iter()
                .any(|f| canonical_font_family_name(f).eq_ignore_ascii_case(&norm_family));

            let desired_size = compute_desired_text_size(run, orig_eff_pt, profile);
            let size_needs_change = (desired_size.value() - orig_eff_pt.value()).abs() > 0.05;

            // Leave specialized LaTeX math spans untouched!
            if run.encoding_class == FontEncodingClass::LatexMath {
                continue;
            }

            // Compute safe Unicode text (Symbol transcoding + true minus signs + panel label style)
            let mut working_text = run.content.clone();
            let mut can_switch_font = run.encoding_class != FontEncodingClass::Unknown;

            if !font_allowed
                && matches!(
                    run.encoding_class,
                    FontEncodingClass::AdobeSymbol | FontEncodingClass::ZapfDingbats
                )
            {
                let tr = transcode_run(&working_text, run.encoding_class);
                if !tr.can_change_font_safely {
                    can_switch_font = false;
                } else {
                    working_text = tr.text;
                }
            }

            if profile.has_rule(RuleToggle::TrueMinusSign) && can_switch_font {
                let (minus_fixed, _) = rewrite_scientific_minus_signs(&working_text);
                working_text = minus_fixed;
            }

            if run.role == TextRole::PanelLabel
                && profile.has_rule(RuleToggle::PanelLabelSequence)
                && let Some(parsed) = parse_panel_label_token(&working_text)
            {
                working_text = profile.fonts.panel_label.format_index(parsed.seq_index);
            }

            let text_changed = working_text != run.content;
            // A panel letter must also carry the weight the journal asks for (bold for Nature,
            // regular for JCI). The operation has no weight field, so the weight travels as a
            // family suffix ("Arial Bold" / "Arial Regular"), which both backends understand.
            let label_weight_suffix = if run.role == TextRole::PanelLabel && can_switch_font {
                let want_bold = profile.fonts.panel_label.weight == PanelLabelWeight::Bold;
                (run.weight.is_bold() != want_bold).then_some(if want_bold {
                    " Bold"
                } else {
                    " Regular"
                })
            } else {
                None
            };
            let need_set_fonts = (!font_allowed && can_switch_font)
                || size_needs_change
                || label_weight_suffix.is_some();

            if need_set_fonts {
                // A run judged unsafe to switch (unmapped Symbol code, unknown encoding) keeps
                // its font even when its size changes; switching it would turn "μ" into "m".
                let chosen_font = if font_allowed || !can_switch_font {
                    run.font_family.clone()
                } else {
                    primary_font.clone()
                };
                required_fonts.insert(chosen_font.clone());
                let chosen_font = match label_weight_suffix {
                    Some(suffix) => format!("{}{suffix}", canonical_font_family_name(&chosen_font)),
                    None => chosen_font,
                };

                forward_ops.push(BackendOp::SetFonts {
                    target: target_ref.clone(),
                    font_family: chosen_font,
                    size: if size_needs_change {
                        Some(desired_size)
                    } else {
                        None
                    },
                    transcoded_text: if text_changed {
                        Some(working_text)
                    } else {
                        None
                    },
                });
                reverse_ops_chronological.push(BackendOp::SetFonts {
                    target: target_ref,
                    font_family: run.font_family.clone(),
                    size: if size_needs_change {
                        Some(orig_eff_pt)
                    } else {
                        None
                    },
                    transcoded_text: if text_changed {
                        Some(run.content.clone())
                    } else {
                        None
                    },
                });
            } else if text_changed {
                forward_ops.push(BackendOp::FixMicroTypography {
                    target: target_ref.clone(),
                    replacement_text: working_text,
                });
                reverse_ops_chronological.push(BackendOp::FixMicroTypography {
                    target: target_ref,
                    replacement_text: run.content.clone(),
                });
            }
        }

        // 3c. Minimum stroke width enforcement
        for stroke in sized.active_strokes(Some(ab.index)) {
            if stroke.is_clipping_mask
                || stroke.is_background_rect
                || stroke.local_width.value() <= 0.0
            {
                continue;
            }
            if let Some(pid) = stroke.panel_id.as_deref()
                && reexport_only_panels.contains(&(ab.index, pid.to_owned()))
            {
                continue;
            }
            let orig_eff = if stroke.effective_width.value() > 0.0 {
                stroke.effective_width
            } else {
                stroke.transform.effective_size(stroke.local_width)
            };
            if orig_eff.value() + 0.01 < profile.min_line_width_pt.value() {
                let target_ref = make_stroke_target(stroke, ab.index, &ab.name);
                forward_ops.push(BackendOp::EnforceMinStroke {
                    target: target_ref.clone(),
                    min_width: profile.min_line_width_pt,
                });
                reverse_ops_chronological.push(BackendOp::EnforceMinStroke {
                    target: target_ref,
                    min_width: orig_eff,
                });
            }
        }

        // 3d. Missing sequential panel labels (`a, b, c` / `A, B, C`)
        if profile.has_rule(RuleToggle::PanelLabelSequence) {
            let mut panels_on_ab: Vec<_> = model
                .panels
                .iter()
                .filter(|p| p.artboard_index == ab.index)
                .collect();
            let has_labels = model
                .active_texts(Some(ab.index))
                .any(|t| t.role == TextRole::PanelLabel);
            if panels_on_ab.len() >= 2 && !has_labels {
                panels_on_ab.sort_by(|a, b| {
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
                let labels: Vec<(String, PointMm)> = panels_on_ab
                    .iter()
                    .enumerate()
                    .map(|(idx, p)| {
                        let text = profile.fonts.panel_label.format_index(idx);
                        let x = (p.bounds.left.value() - 2.0).max(ab.rect.left.value() + 0.5);
                        let y = (p.bounds.top.value() - 1.0).max(ab.rect.top.value() + 0.5);
                        (text, PointMm::new(ArtboardMm::new(x), ArtboardMm::new(y)))
                    })
                    .collect();
                required_fonts.insert(primary_font.clone());
                requires_structural_checkpoint = true;
                forward_ops.push(BackendOp::AddPanelLabels {
                    artboard_index: ab.index,
                    labels: labels.clone(),
                    font_family: primary_font.clone(),
                    size: profile.fonts.panel_label.size_pt,
                    bold: profile.fonts.panel_label.weight == PanelLabelWeight::Bold,
                });
                for (lbl, _) in &labels {
                    reverse_ops_chronological.push(BackendOp::DeleteItem {
                        target: OpTarget::Id(format!("fm_added_label_{}_{}", ab.index, lbl)),
                    });
                }
            }
        }

        // 3e. Synchronized vector + legend swatch CVD color remapping (strictly skipping RGB DataImage panels!)
        if opts.remap_cvd_vectors && profile.has_rule(RuleToggle::ColorblindSafe) {
            let has_rgb_data_image = model.active_rasters(Some(ab.index)).any(|r| {
                matches!(r.class, RasterClass::DataImage | RasterClass::Photo)
                    && r.color_mode == ColorMode::Rgb
            });
            if !has_rgb_data_image {
                let mut vec_colors = Vec::new();
                for c in &model.colors {
                    if c.artboard_index.is_none_or(|idx| idx == ab.index) {
                        vec_colors.push(c.color);
                    }
                }
                for s in model.active_strokes(Some(ab.index)) {
                    if let Some(sc) = s.stroke_color {
                        vec_colors.push(sc);
                    }
                    if let Some(fc) = s.fill_color {
                        vec_colors.push(fc);
                    }
                }
                for t in model.active_texts(Some(ab.index)) {
                    if let Some(fc) = t.fill_color {
                        vec_colors.push(fc);
                    }
                }
                if !check_categorical_palette_cvd(&vec_colors, profile.color.min_cvd_delta_e)
                    .is_empty()
                {
                    let mappings =
                        suggest_okabe_ito_remap(&vec_colors, profile.color.min_cvd_delta_e);
                    if !mappings.is_empty() {
                        let inv_mappings: Vec<_> =
                            mappings.iter().map(|&(from, to)| (to, from)).collect();
                        forward_ops.push(BackendOp::RemapColors { mappings });
                        reverse_ops_chronological.push(BackendOp::RemapColors {
                            mappings: inv_mappings,
                        });
                    }
                }
            }
        }
    }

    reverse_ops_chronological.reverse();
    let manual_findings = report
        .findings
        .iter()
        .filter(|f| f.fixability == Fixability::Manual)
        .cloned()
        .collect();

    FixPlan {
        profile_id: profile.id.clone(),
        variant: profile.active_variant.clone(),
        column: opts.column,
        ops: forward_ops,
        inverse_ops: reverse_ops_chronological,
        panel_summaries,
        manual_findings,
        preflight: PreflightRequirements {
            required_fonts: required_fonts.into_iter().collect(),
            target_artboards: target_artboards.into_iter().collect(),
            expected_fingerprint: model.fingerprint.clone(),
            requires_structural_checkpoint,
        },
    }
}

fn compute_desired_text_size(
    run: &TextRun,
    orig: EffectivePt,
    profile: &ResolvedProfile,
) -> EffectivePt {
    if run.role == TextRole::PanelLabel {
        profile.fonts.panel_label.size_pt
    } else {
        orig.max(profile.fonts.min_size_pt)
            .min(profile.fonts.max_size_pt)
    }
}

fn artboard_name(model: &FigureModel, idx: usize) -> String {
    model
        .artboards
        .iter()
        .find(|a| a.index == idx)
        .map_or_else(String::new, |a| a.name.clone())
}

fn make_text_target(run: &TextRun, ab_idx: usize, ab_name: &str) -> OpTarget {
    if let Some(id) = &run.id {
        OpTarget::Id(id.clone())
    } else {
        OpTarget::Locator(Box::new(Locator {
            artboard_index: ab_idx,
            artboard_name: if ab_name.is_empty() {
                None
            } else {
                Some(ab_name.to_owned())
            },
            layer_path: run.layer_path.clone(),
            kind: ObjectKind::Text,
            anchor_count: None,
            subpath_count: None,
            text_blake3_hex: Some(hash_canonical_text_blake3(&run.content)),
            geometric_bounds: run.bounds,
            start_anchor: None,
            end_anchor: None,
        }))
    }
}

fn make_stroke_target(stroke: &StrokeItem, ab_idx: usize, ab_name: &str) -> OpTarget {
    if let Some(id) = &stroke.id {
        OpTarget::Id(id.clone())
    } else {
        OpTarget::Locator(Box::new(Locator {
            artboard_index: ab_idx,
            artboard_name: if ab_name.is_empty() {
                None
            } else {
                Some(ab_name.to_owned())
            },
            layer_path: stroke.layer_path.clone(),
            kind: ObjectKind::Stroke,
            anchor_count: if stroke.anchor_count > 0 {
                Some(stroke.anchor_count)
            } else {
                None
            },
            subpath_count: if stroke.subpath_count > 0 {
                Some(stroke.subpath_count)
            } else {
                None
            },
            text_blake3_hex: None,
            geometric_bounds: stroke.bounds,
            start_anchor: None,
            end_anchor: None,
        }))
    }
}
