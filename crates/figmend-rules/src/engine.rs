use std::collections::{BTreeMap, HashMap};

use figmend_model::{
    ArtboardRect, ColorMode, ColorSpec, DEFAULT_ANISOTROPY_THRESHOLD, EffectivePt, FigureModel,
    FontEncodingClass, Placement, RasterClass, TextRole, estimate_text_width_mm,
    strip_pdf_subset_prefix, transcode_run,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cvd::{check_categorical_palette_cvd, hex_color, suggest_okabe_ito_remap};
use crate::microtypo::{
    panel_label_matches_spec, parse_panel_label_token, rewrite_scientific_minus_signs,
};
use crate::profile::{
    ColumnSpec, PanelLabelWeight, ProfileColorMode, ProfileValue, ResolvedProfile, RuleToggle,
    ValueSource,
};

/// Tolerance (`±0.5 mm`) on artboard column widths and maximum height.
pub const DIMENSION_TOLERANCE_MM: f64 = 0.5;

/// Severity of an individual compliance finding.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Pass,
    Warn,
    Fail,
}

/// How a compliance finding can be remediated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Fixability {
    /// Automatically fixable on the master `.ai` in Adobe Illustrator (`fix_compliance`).
    AutoIllustrator,
    /// Fixable headlessly on a submission export copy (`fix_for_submission` / `finish_output`)
    /// as well as in Illustrator.
    FixableHeadless,
    /// Requires author judgment or upstream plot re-export (e.g., `.notdef` tofu, `LatexMath`,
    /// `DataImage` micrographs).
    Manual,
}

/// Stable identifier for every compliance rule checked by `figmend-rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleId {
    ProfileStale,
    ArtboardClippingRisk,
    ArtboardWidth,
    ArtboardMaxHeight,
    DisallowedFont,
    LegacySymbolEncoding,
    LatexMathFontWarning,
    MissingGlyphNotdef,
    FontSizeOutOfRange,
    NoTextOutlines,
    FontsNotEmbedded,
    Type3FontDetected,
    AsciiMinusSign,
    PanelLabelSequence,
    PanelLabelStyle,
    PanelLabelAlignment,
    StrokeTooThin,
    AnisotropicPanelScale,
    RasterDpiTooLow,
    RasterEffectsDpiTooLow,
    DisallowedColorMode,
    ColorblindUnsafePalette,
    CrossPanelInconsistency,
    PredictedTextOverlap,
    StrokeTooThick,
    RasterDpiTooHigh,
    LinkedImageNotEmbedded,
    GrayFillOutOfRange,
    PlotAreasMisaligned,
}

/// The profile value a rule is judged against, if it has one.
pub fn profile_value_for_rule(rule: RuleId) -> Option<ProfileValue> {
    Some(match rule {
        RuleId::ArtboardWidth => ProfileValue::Widths,
        RuleId::ArtboardMaxHeight => ProfileValue::MaxHeight,
        RuleId::DisallowedFont => ProfileValue::FontsAllowed,
        RuleId::FontSizeOutOfRange => ProfileValue::FontSize,
        RuleId::PanelLabelStyle => ProfileValue::PanelLabel,
        RuleId::StrokeTooThin => ProfileValue::LineWidthMin,
        RuleId::StrokeTooThick => ProfileValue::LineWidthMax,
        RuleId::RasterDpiTooLow => ProfileValue::RasterDpi,
        RuleId::RasterEffectsDpiTooLow => ProfileValue::EffectsDpi,
        RuleId::RasterDpiTooHigh => ProfileValue::MaxDpi,
        RuleId::DisallowedColorMode => ProfileValue::ColorMode,
        RuleId::ColorblindUnsafePalette => ProfileValue::ColorVision,
        RuleId::GrayFillOutOfRange => ProfileValue::GrayFills,
        RuleId::NoTextOutlines => ProfileValue::TextOutlines,
        RuleId::FontsNotEmbedded => ProfileValue::FontsEmbedded,
        _ => return None,
    })
}

/// Typography of one figure, for comparing the figures of a manuscript with each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StyleSummary {
    /// Font family carrying the most text.
    pub main_font: String,
    /// Median printed size of the text that is not a panel label, in points.
    pub text_pt: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_label_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_label_bold: Option<bool>,
}

/// Scope of artboards inspected during `check_compliance`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtboardScope {
    #[default]
    All,
    Index(usize),
    Name(String),
}

impl ArtboardScope {
    pub fn matches(&self, index: usize, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Index(target) => *target == index,
            Self::Name(target) => name.eq_ignore_ascii_case(target),
        }
    }
}

/// Options passed to [`check_compliance`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckOptions {
    #[serde(default)]
    pub column: ColumnSpec,
    #[serde(default)]
    pub artboard_scope: ArtboardScope,
    /// ISO date (`"YYYY-MM-DD"`) used to evaluate >365-day profile staleness warnings.
    pub reference_date: String,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            column: ColumnSpec::Single,
            artboard_scope: ArtboardScope::All,
            reference_date: figmend_model::utc_today(),
        }
    }
}

/// Numbered compliance finding (`#1`, `#2`, ...) with spatial bounds for diagnostic preview badges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    /// 1-based sequential callout badge number (`1` -> `#1`).
    pub number: usize,
    pub rule_id: RuleId,
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artboard_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ArtboardRect>,
    pub fixability: Fixability,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<String>,
    /// Where the profile value behind this finding comes from, when the profile says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_source: Option<ValueSource>,
}

/// Complete compliance check output for a [`FigureModel`] against a [`ResolvedProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ComplianceReport {
    pub profile_id: String,
    pub variant: String,
    pub column: ColumnSpec,
    pub passed: bool,
    pub fail_count: usize,
    pub warn_count: usize,
    pub ignored_pasteboard_items: usize,
    pub checked_artboards: Vec<usize>,
    pub findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_summary: Option<StyleSummary>,
}

/// Evaluates all journal compliance rules on `model` against `profile`.
///
/// Automatically skips `Placement::Pasteboard` scratch items, flags `Placement::ClippingRisk`
/// boundary crossings, and numbers every finding sequentially (`#1..#N`).
pub fn check_compliance(
    model: &FigureModel,
    profile: &ResolvedProfile,
    opts: &CheckOptions,
) -> ComplianceReport {
    let mut findings: Vec<Finding> = Vec::new();

    if let Some(stale_msg) = profile.staleness_warning(&opts.reference_date) {
        push_finding(
            &mut findings,
            RuleId::ProfileStale,
            Severity::Warn,
            None,
            None,
            None,
            None,
            Fixability::Manual,
            stale_msg,
            Some(format!("Re-verify guidelines at {}", profile.source_url)),
        );
    }

    let ignored_pasteboard_items = model
        .texts
        .iter()
        .filter(|t| t.placement.is_pasteboard())
        .count()
        + model
            .strokes
            .iter()
            .filter(|s| s.placement.is_pasteboard())
            .count()
        + model
            .rasters
            .iter()
            .filter(|r| r.placement.is_pasteboard())
            .count();

    let checked_artboards: Vec<usize> = model
        .artboards
        .iter()
        .filter(|ab| opts.artboard_scope.matches(ab.index, &ab.name))
        .map(|ab| ab.index)
        .collect();

    // Document-level checks: raster effects DPI & document color mode
    if let Some(effects_dpi) = model.raster_effects_dpi
        && effects_dpi.value() + 0.1 < profile.raster.min_effects_dpi.value()
    {
        push_finding(
            &mut findings,
            RuleId::RasterEffectsDpiTooLow,
            Severity::Fail,
            None,
            None,
            None,
            None,
            Fixability::AutoIllustrator,
            format!(
                "Document Raster Effects resolution is {:.0} ppi (minimum required: {:.0} ppi)",
                effects_dpi.value(),
                profile.raster.min_effects_dpi.value()
            ),
            Some(format!(
                "Set rasterEffectSettings.resolution to {:.0} ppi",
                profile.raster.min_effects_dpi.value()
            )),
        );
    }

    check_document_color_mode(model, profile, &mut findings);

    let mut style = StyleAccumulator::default();
    for ab in model
        .artboards
        .iter()
        .filter(|ab| checked_artboards.contains(&ab.index))
    {
        check_artboard_dimensions(
            ab.index,
            &ab.name,
            ab.rect,
            standard_page_name(ab.rect).zip(artwork_bounds(model, ab.index)),
            profile,
            opts.column,
            &mut findings,
        );
        check_clipping_risks(model, ab.index, &mut findings);
        check_panels_anisotropy(model, ab.index, &mut findings);

        // Sizes are judged as printed. A figure wider than its column is reduced to fit, and
        // type, strokes and image resolution all change with it, so the size rules run on a
        // copy of the model at that print scale.
        let print_scale = print_scale_for_artboard(model, ab.index, ab.rect, profile, opts.column);
        let scaled_model;
        let sized: &FigureModel = if print_scale < 0.999 {
            scaled_model = model_at_print_scale(model, ab.index, print_scale);
            &scaled_model
        } else {
            model
        };
        let first_sized_finding = findings.len();
        check_texts_on_artboard(sized, ab.index, profile, &mut findings);
        check_strokes_on_artboard(sized, ab.index, profile, &mut findings);
        check_rasters_on_artboard(sized, ab.index, profile, &mut findings);
        check_panel_labels_and_consistency(sized, ab.index, profile, &mut findings);
        check_predicted_text_overlaps(sized, ab.index, profile, &mut findings);
        style.add_artboard(sized, ab.index);
        if print_scale < 0.999 {
            for finding in &mut findings[first_sized_finding..] {
                if matches!(
                    finding.rule_id,
                    RuleId::FontSizeOutOfRange
                        | RuleId::StrokeTooThin
                        | RuleId::StrokeTooThick
                        | RuleId::RasterDpiTooLow
                        | RuleId::RasterDpiTooHigh
                        | RuleId::PanelLabelStyle
                        | RuleId::CrossPanelInconsistency
                ) {
                    finding
                        .message
                        .push_str(&format!(" [at {:.0}% print scale]", print_scale * 100.0));
                }
            }
        }
        check_colorblind_accessibility(model, ab.index, profile, &mut findings);
        check_gray_fills(model, ab.index, profile, &mut findings);
        check_plot_areas_aligned(model, ab.index, &mut findings);
    }

    // Say where each value comes from, and turn failures on values the journal only
    // recommends into warnings.
    for f in &mut findings {
        let Some(note) =
            profile_value_for_rule(f.rule_id).and_then(|v| profile.value_notes.get(&v))
        else {
            continue;
        };
        f.value_source = note.source;
        if note.recommended && f.severity == Severity::Fail {
            f.severity = Severity::Warn;
            f.message
                .push_str(" (the journal recommends this; it is not a requirement)");
        }
        match note.source {
            Some(ValueSource::Tool) => f
                .message
                .push_str(" [FigMend default; the journal does not state this value]"),
            Some(ValueSource::Summary) => f
                .message
                .push_str(" [value from an unverified summary of the journal's rules]"),
            Some(ValueSource::Journal) | None => {}
        }
    }

    // Assign sequential 1-based callout numbers (#1, #2, ...)
    for (idx, f) in findings.iter_mut().enumerate() {
        f.number = idx + 1;
    }

    let fail_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Fail)
        .count();
    let warn_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Warn)
        .count();

    ComplianceReport {
        profile_id: profile.id.clone(),
        variant: profile.active_variant.clone(),
        column: opts.column,
        passed: fail_count == 0,
        fail_count,
        warn_count,
        ignored_pasteboard_items,
        checked_artboards,
        findings,
        style_summary: style.finish(),
    }
}

/// Compares the typography of several figures of one manuscript. Returns one sentence per
/// figure that differs from the others in main font, text size (more than 1 pt), panel-label
/// size (more than 0.6 pt) or panel-label weight.
pub fn style_inconsistencies(figures: &[(&str, &StyleSummary)]) -> Vec<String> {
    if figures.len() < 2 {
        return Vec::new();
    }
    fn most_common<T: PartialEq + Clone>(values: &[T]) -> Option<T> {
        values
            .iter()
            .max_by_key(|v| values.iter().filter(|o| o == v).count())
            .cloned()
    }
    fn median(mut v: Vec<f64>) -> Option<f64> {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v.get(v.len() / 2).copied()
    }
    let fonts: Vec<&str> = figures.iter().map(|(_, s)| s.main_font.as_str()).collect();
    let usual_font = most_common(&fonts).unwrap_or_default();
    let usual_text = median(figures.iter().map(|(_, s)| s.text_pt).collect()).unwrap_or(0.0);
    let usual_label = median(
        figures
            .iter()
            .filter_map(|(_, s)| s.panel_label_pt)
            .collect(),
    );
    let bolds: Vec<bool> = figures
        .iter()
        .filter_map(|(_, s)| s.panel_label_bold)
        .collect();
    let usual_bold = most_common(&bolds);

    let mut out = Vec::new();
    for (name, s) in figures {
        let mut diffs = Vec::new();
        if s.main_font != usual_font {
            diffs.push(format!(
                "main font is {} (others: {usual_font})",
                s.main_font
            ));
        }
        if (s.text_pt - usual_text).abs() > 1.0 {
            diffs.push(format!(
                "typical text is {:.1} pt (others: {usual_text:.1} pt)",
                s.text_pt
            ));
        }
        if let (Some(pt), Some(usual)) = (s.panel_label_pt, usual_label)
            && (pt - usual).abs() > 0.6
        {
            diffs.push(format!(
                "panel labels are {pt:.1} pt (others: {usual:.1} pt)"
            ));
        }
        if let (Some(bold), Some(usual)) = (s.panel_label_bold, usual_bold)
            && bold != usual
        {
            let w = |b: bool| if b { "bold" } else { "regular" };
            diffs.push(format!(
                "panel labels are {} (others: {})",
                w(bold),
                w(usual)
            ));
        }
        if !diffs.is_empty() {
            out.push(format!("{name}: {}", diffs.join("; ")));
        }
    }
    out
}

/// Collects the typography of the checked artboards for [`StyleSummary`].
#[derive(Default)]
struct StyleAccumulator {
    font_chars: BTreeMap<String, usize>,
    text_pt: Vec<f64>,
    label_pt: Vec<f64>,
    label_bold: usize,
}

impl StyleAccumulator {
    fn add_artboard(&mut self, model: &FigureModel, ab_idx: usize) {
        for line in model.text_lines(Some(ab_idx)) {
            let run = &line.run;
            let chars = run.content.trim().chars().count();
            if chars == 0 || run.is_outlined {
                continue;
            }
            let pt = effective_run_size(run).value();
            if run.role == TextRole::PanelLabel {
                self.label_pt.push(pt);
                self.label_bold += usize::from(run.weight.is_bold());
            } else {
                *self
                    .font_chars
                    .entry(canonical_font_family_name(&run.font_family))
                    .or_default() += chars;
                self.text_pt.push(pt);
            }
        }
    }

    fn finish(mut self) -> Option<StyleSummary> {
        let median = |v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            v.get(v.len() / 2).copied()
        };
        let main_font = self
            .font_chars
            .iter()
            .max_by_key(|(_, n)| **n)
            .map(|(f, _)| f.clone())?;
        Some(StyleSummary {
            main_font,
            text_pt: median(&mut self.text_pt)?,
            panel_label_bold: (!self.label_pt.is_empty())
                .then(|| self.label_bold * 2 > self.label_pt.len()),
            panel_label_pt: median(&mut self.label_pt),
        })
    }
}

/// How far `bounds` reaches past `artboard`, in mm (0 when it is inside).
fn overhang_mm(bounds: ArtboardRect, artboard: ArtboardRect) -> f64 {
    [
        artboard.left.value() - bounds.left.value(),
        artboard.top.value() - bounds.top.value(),
        bounds.right.value() - artboard.right.value(),
        bounds.bottom.value() - artboard.bottom.value(),
    ]
    .into_iter()
    .fold(0.0, f64::max)
}

/// Percent black of a neutral colour (0 = white, 100 = black); `None` for a chromatic one.
fn gray_percent(color: ColorSpec) -> Option<f64> {
    let rgb = color.to_approx_srgb8();
    if crate::cvd::is_chromatic_series_color(rgb) {
        return None;
    }
    let mean = (f64::from(rgb[0]) + f64::from(rgb[1]) + f64::from(rgb[2])) / 3.0;
    Some(100.0 * (1.0 - mean / 255.0))
}

fn check_gray_fills(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    let Some(limits) = profile.color.gray_fills else {
        return;
    };
    // Distinct grey tints used as fills. White and black are not tints; anything from 85%
    // up counts as black, because Illustrator's default black reaches RGB as about 87%.
    let mut grays: Vec<f64> = Vec::new();
    let fills = model
        .colors
        .iter()
        .filter(|u| u.used_in_fills && u.artboard_index.is_none_or(|i| i == ab_idx))
        .map(|u| u.color)
        .chain(
            model
                .active_strokes(Some(ab_idx))
                .filter_map(|s| s.fill_color),
        );
    for pct in fills.filter_map(gray_percent) {
        if (1.0..85.0).contains(&pct) && !grays.iter().any(|g| (g - pct).abs() < 1.0) {
            grays.push(pct);
        }
    }
    grays.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Four or more tints at most 5% apart are a shading ramp (a heat map, gradient steps),
    // not separate fills a reader has to tell apart.
    let mut flat = Vec::new();
    let mut start = 0;
    for i in 1..=grays.len() {
        if i == grays.len() || grays[i] - grays[i - 1] > 5.0 {
            if i - start < 4 {
                flat.extend_from_slice(&grays[start..i]);
            }
            start = i;
        }
    }
    let grays = flat;

    let mut problems: Vec<String> = grays
        .iter()
        .filter(|g| **g < limits.lightest_pct - 0.5 || **g > limits.darkest_pct + 0.5)
        .map(|g| {
            format!(
                "{g:.0}% grey is outside {:.0}-{:.0}%",
                limits.lightest_pct, limits.darkest_pct
            )
        })
        .collect();
    problems.extend(
        grays
            .windows(2)
            .filter(|w| w[1] - w[0] < limits.min_difference_pct - 0.5)
            .map(|w| {
                format!(
                    "{:.0}% and {:.0}% grey differ by less than {:.0}%",
                    w[0], w[1], limits.min_difference_pct
                )
            }),
    );
    if !problems.is_empty() {
        push_finding(
            findings,
            RuleId::GrayFillOutOfRange,
            Severity::Warn,
            Some(ab_idx),
            None,
            None,
            None,
            Fixability::Manual,
            format!(
                "Grey fills may not reproduce distinctly: {}",
                problems.join("; ")
            ),
            Some(format!(
                "Keep grey fills between {:.0}% and {:.0}% and at least {:.0}% apart",
                limits.lightest_pct, limits.darkest_pct, limits.min_difference_pct
            )),
        );
    }
}

/// Plots that sit side by side should have their axes frames on one line, and plots stacked
/// in a column should share a left edge. Offsets between 0.3 and 5 mm are reported; a larger
/// one means the plots are meant to differ in size.
fn check_plot_areas_aligned(model: &FigureModel, ab_idx: usize, findings: &mut Vec<Finding>) {
    const MIN_MM: f64 = 0.3;
    const MAX_MM: f64 = 5.0;
    let frames: Vec<(&figmend_model::Panel, ArtboardRect)> = model
        .panels
        .iter()
        .filter(|p| p.artboard_index == ab_idx)
        .filter_map(|p| p.inner_axes_bounds.map(|axes| (p, axes)))
        .filter(|(p, axes)| *axes != p.bounds)
        .collect();
    let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| {
        let shared = a1.min(b1) - a0.max(b0);
        shared > 0.5 * (a1 - a0).min(b1 - b0)
    };
    let off = |d: f64| (MIN_MM..=MAX_MM).contains(&d.abs());
    let mut reported = std::collections::HashSet::new();
    for (i, (pa, a)) in frames.iter().enumerate() {
        for (pb, b) in &frames[i + 1..] {
            if reported.contains(pb.id.as_str()) {
                continue;
            }
            let same_row = overlap(
                a.top.value(),
                a.bottom.value(),
                b.top.value(),
                b.bottom.value(),
            );
            let same_col = overlap(
                a.left.value(),
                a.right.value(),
                b.left.value(),
                b.right.value(),
            );
            let mut parts = Vec::new();
            if same_row && !same_col {
                let (dt, db) = (
                    b.top.value() - a.top.value(),
                    b.bottom.value() - a.bottom.value(),
                );
                if off(dt) {
                    parts.push(format!("tops differ by {:.1} mm", dt.abs()));
                }
                if off(db) {
                    parts.push(format!("bottoms differ by {:.1} mm", db.abs()));
                }
            } else if same_col && !same_row {
                let dl = b.left.value() - a.left.value();
                if off(dl) {
                    parts.push(format!("left edges differ by {:.1} mm", dl.abs()));
                }
            }
            if !parts.is_empty() {
                reported.insert(pb.id.as_str());
                push_finding(
                    findings,
                    RuleId::PlotAreasMisaligned,
                    Severity::Warn,
                    Some(ab_idx),
                    Some(pb.id.clone()),
                    Some(pb.id.clone()),
                    Some(*b),
                    Fixability::Manual,
                    format!(
                        "Plot areas of panels '{}' and '{}' do not line up: {}",
                        pa.label.as_deref().unwrap_or(&pa.id),
                        pb.label.as_deref().unwrap_or(&pb.id),
                        parts.join(", ")
                    ),
                    Some(
                        "Re-export the plots with equal margins, or move one panel so the axes frames line up"
                            .to_owned(),
                    ),
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_finding(
    findings: &mut Vec<Finding>,
    rule_id: RuleId,
    severity: Severity,
    artboard_index: Option<usize>,
    panel_id: Option<String>,
    target_id: Option<String>,
    bounds: Option<ArtboardRect>,
    fixability: Fixability,
    message: String,
    suggested_fix: Option<String>,
) {
    findings.push(Finding {
        number: 0,
        rule_id,
        severity,
        artboard_index,
        panel_id,
        target_id,
        bounds,
        fixability,
        message,
        suggested_fix,
        value_source: None,
    });
}

fn check_document_color_mode(
    model: &FigureModel,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    let has_cmyk = model.document_color_mode == ColorMode::Cmyk
        || model.colors.iter().any(|c| c.color_mode == ColorMode::Cmyk);
    if profile.color.mode == ProfileColorMode::RGB && !profile.color.allow_cmyk && has_cmyk {
        push_finding(
            findings,
            RuleId::DisallowedColorMode,
            Severity::Fail,
            None,
            None,
            None,
            None,
            Fixability::FixableHeadless,
            format!(
                "Figure uses CMYK color mode, but profile '{}' mandates RGB (allow_cmyk = false)",
                profile.id
            ),
            Some("Convert document or submission export to sRGB ICC profile".to_owned()),
        );
    } else if profile.color.mode == ProfileColorMode::CMYK
        && model.document_color_mode == ColorMode::Rgb
    {
        push_finding(
            findings,
            RuleId::DisallowedColorMode,
            Severity::Fail,
            None,
            None,
            None,
            None,
            Fixability::FixableHeadless,
            format!(
                "Figure is in RGB color mode, but profile '{}' requires CMYK",
                profile.id
            ),
            Some("Convert submission output to CMYK via ICC transform".to_owned()),
        );
    }
}

/// Factor by which artboard `ab_idx` is reduced to fit the journal column (`1.0` when it
/// already fits; figures are never assumed to be enlarged).
pub fn print_scale_for_artboard(
    model: &FigureModel,
    ab_idx: usize,
    rect: ArtboardRect,
    profile: &ResolvedProfile,
    column: ColumnSpec,
) -> f64 {
    let (measured_w, limit_w) = match standard_page_name(rect).zip(artwork_bounds(model, ab_idx)) {
        Some((_, art)) => {
            let limit = match column {
                ColumnSpec::Auto => Some(profile.widths_mm.double),
                _ => profile.widths_mm.target_for(column, art.width()),
            };
            (art.width().value(), limit)
        }
        None => (
            rect.width().value(),
            profile.widths_mm.target_for(column, rect.width()),
        ),
    };
    match limit_w {
        Some(limit) if measured_w > limit.value() + DIMENSION_TOLERANCE_MM && measured_w > 0.0 => {
            // The whole artboard is what gets reduced. On a full-page artboard that is the page,
            // which is slightly wider than the artwork, so the page itself lands on the column
            // width and the reduced file passes the width rule.
            limit.value() / measured_w.max(rect.width().value())
        }
        _ => 1.0,
    }
}

/// Copy of `model` with everything on artboard `ab_idx` sized as it prints at `scale`:
/// type and strokes shrink with the figure, image resolution rises.
pub fn model_at_print_scale(model: &FigureModel, ab_idx: usize, scale: f64) -> FigureModel {
    let mut scaled = model.clone();
    for t in &mut scaled.texts {
        if t.placement.artboard_index() == Some(ab_idx) {
            t.effective_size = EffectivePt::new(effective_run_size(t).value() * scale);
        }
    }
    for s in &mut scaled.strokes {
        if s.placement.artboard_index() == Some(ab_idx) {
            let eff = if s.effective_width.value() > 0.0 {
                s.effective_width
            } else {
                s.transform.effective_size(s.local_width)
            };
            s.effective_width = EffectivePt::new(eff.value() * scale);
        }
    }
    for r in &mut scaled.rasters {
        if r.placement.artboard_index() == Some(ab_idx) {
            r.effective_ppi = figmend_model::Ppi::new(r.effective_ppi.value() / scale);
        }
    }
    scaled
}

/// Name of the standard paper size `rect` matches (either orientation), if any.
fn standard_page_name(rect: ArtboardRect) -> Option<&'static str> {
    const PAGES: [(&str, f64, f64); 3] = [
        ("A4", 210.0, 297.0),
        ("US Letter", 215.9, 279.4),
        ("A3", 297.0, 420.0),
    ];
    let (w, h) = (rect.width().value(), rect.height().value());
    if !(w >= 100.0 && h >= 100.0) {
        return None;
    }
    // Matched by proportion, not absolute size, so a page that has been reduced to column
    // width (which is what the headless fix produces) is still recognised as a page.
    let ratio = w / h;
    PAGES.iter().find_map(|&(name, pw, ph)| {
        let portrait = (ratio / (pw / ph) - 1.0).abs() <= 0.004;
        let landscape = (ratio / (ph / pw) - 1.0).abs() <= 0.004;
        (portrait || landscape).then_some(name)
    })
}

/// Bounding box of everything drawn on artboard `ab_idx` (blank text and page-filling
/// background rectangles aside), or `None` for an empty artboard.
fn artwork_bounds(model: &FigureModel, ab_idx: usize) -> Option<ArtboardRect> {
    let texts = model
        .active_texts(Some(ab_idx))
        .filter(|t| !t.content.trim().is_empty())
        .map(|t| t.bounds);
    let strokes = model
        .active_strokes(Some(ab_idx))
        .filter(|s| !s.is_background_rect)
        .map(|s| s.bounds);
    let rasters = model.active_rasters(Some(ab_idx)).map(|r| r.bounds);
    texts.chain(strokes).chain(rasters).reduce(|a, b| {
        ArtboardRect::new(
            a.left.min(b.left),
            a.top.min(b.top),
            a.right.max(b.right),
            a.bottom.max(b.bottom),
        )
    })
}

fn check_artboard_dimensions(
    ab_idx: usize,
    ab_name: &str,
    rect: ArtboardRect,
    page_artwork: Option<(&'static str, ArtboardRect)>,
    profile: &ResolvedProfile,
    column: ColumnSpec,
    findings: &mut Vec<Finding>,
) {
    // A figure drawn on a full sheet of paper: the sheet is not the figure. Measure the
    // artwork against the column width instead, and say once that the artboard should be
    // cropped to the figure.
    if let Some((page, art)) = page_artwork {
        let (art_w, art_h) = (art.width().value(), art.height().value());
        let limit_w = match column {
            ColumnSpec::Auto => profile.widths_mm.double,
            _ => profile
                .widths_mm
                .target_for(column, art.width())
                .unwrap_or(profile.widths_mm.double),
        };
        push_finding(
            findings,
            RuleId::ArtboardWidth,
            Severity::Warn,
            Some(ab_idx),
            None,
            None,
            Some(rect),
            Fixability::AutoIllustrator,
            format!(
                "Artboard '{}' is a whole {} page ({:.0} × {:.0} mm), not a figure-sized artboard; the artwork on it spans {:.1} × {:.1} mm and was measured instead",
                ab_name,
                page,
                rect.width().value(),
                rect.height().value(),
                art_w,
                art_h
            ),
            Some(
                "Fit the artboard to the artwork at the journal's column width before export"
                    .to_owned(),
            ),
        );
        if art_w > limit_w.value() + DIMENSION_TOLERANCE_MM {
            push_finding(
                findings,
                RuleId::ArtboardWidth,
                Severity::Fail,
                Some(ab_idx),
                None,
                None,
                Some(art),
                Fixability::AutoIllustrator,
                format!(
                    "Artwork on '{}' is {:.1} mm wide (maximum {:.1} mm for {:?} column); at column width every size on it shrinks to {:.0}%",
                    ab_name,
                    art_w,
                    limit_w.value(),
                    column,
                    100.0 * limit_w.value() / art_w
                ),
                Some(format!(
                    "Scale the figure to {:.1} mm wide",
                    limit_w.value()
                )),
            );
        }
        if art_h > profile.max_height_mm.value() + DIMENSION_TOLERANCE_MM {
            push_finding(
                findings,
                RuleId::ArtboardMaxHeight,
                Severity::Fail,
                Some(ab_idx),
                None,
                None,
                Some(art),
                Fixability::Manual,
                format!(
                    "Artwork on '{}' is {:.1} mm tall, exceeding maximum allowed {:.2} mm",
                    ab_name,
                    art_h,
                    profile.max_height_mm.value()
                ),
                Some("Compact vertical layout or move panels to Extended Data".to_owned()),
            );
        }
        return;
    }

    let width = rect.width();
    let height = rect.height();

    match profile.widths_mm.target_for(column, width) {
        Some(target_w) => {
            let narrower_ok = profile.widths_mm.allow_narrower && width.value() < target_w.value();
            if (width.value() - target_w.value()).abs() > DIMENSION_TOLERANCE_MM && !narrower_ok {
                push_finding(
                    findings,
                    RuleId::ArtboardWidth,
                    Severity::Fail,
                    Some(ab_idx),
                    None,
                    None,
                    Some(rect),
                    Fixability::AutoIllustrator,
                    format!(
                        "Artboard '{}' width is {:.2} mm (expected {:.2} mm ± {:.1} mm for {:?} column)",
                        ab_name,
                        width.value(),
                        target_w.value(),
                        DIMENSION_TOLERANCE_MM,
                        column
                    ),
                    Some(format!(
                        "Resize artboard {} to {:.2} mm wide",
                        ab_idx,
                        target_w.value()
                    )),
                );
            }
        }
        None => {
            push_finding(
                findings,
                RuleId::ArtboardWidth,
                Severity::Fail,
                Some(ab_idx),
                None,
                None,
                Some(rect),
                Fixability::AutoIllustrator,
                format!(
                    "Profile '{}' does not define a 1.5-column width; choose single ({:.1} mm) or double ({:.1} mm)",
                    profile.id,
                    profile.widths_mm.single.value(),
                    profile.widths_mm.double.value()
                ),
                Some(format!(
                    "Resize artboard {} to {:.2} mm or {:.2} mm",
                    ab_idx,
                    profile.widths_mm.single.value(),
                    profile.widths_mm.double.value()
                )),
            );
        }
    }

    if height.value() > profile.max_height_mm.value() + DIMENSION_TOLERANCE_MM {
        push_finding(
            findings,
            RuleId::ArtboardMaxHeight,
            Severity::Fail,
            Some(ab_idx),
            None,
            None,
            Some(rect),
            Fixability::Manual,
            format!(
                "Artboard '{}' height is {:.2} mm, exceeding maximum allowed {:.2} mm",
                ab_name,
                height.value(),
                profile.max_height_mm.value()
            ),
            Some("Compact vertical layout or move panels to Extended Data".to_owned()),
        );
    }
}

fn check_clipping_risks(model: &FigureModel, ab_idx: usize, findings: &mut Vec<Finding>) {
    let Some(ab_rect) = model
        .artboards
        .iter()
        .find(|a| a.index == ab_idx)
        .map(|a| a.rect)
    else {
        return;
    };
    let lines = model.text_lines(None);
    for t in lines.iter().map(|l| &l.run) {
        if t.placement == Placement::ClippingRisk(ab_idx) && !t.content.trim().is_empty() {
            push_finding(
                findings,
                RuleId::ArtboardClippingRisk,
                Severity::Warn,
                Some(ab_idx),
                t.panel_id.clone(),
                t.id.clone(),
                Some(t.bounds),
                Fixability::Manual,
                format!(
                    "Text '{}' reaches {:.1} mm past the edge of artboard {} and risks clipping",
                    t.content,
                    overhang_mm(t.bounds, ab_rect),
                    ab_idx
                ),
                Some("Move text inside artboard bounds or expand artboard".to_owned()),
            );
        }
    }
    for s in &model.strokes {
        // A page-covering rectangle (the border ggplot2 and others draw around the whole plot)
        // always straddles the edge by half its stroke width; that is not artwork at risk.
        if s.placement == Placement::ClippingRisk(ab_idx) && !s.is_background_rect {
            push_finding(
                findings,
                RuleId::ArtboardClippingRisk,
                Severity::Warn,
                Some(ab_idx),
                s.panel_id.clone(),
                s.id.clone(),
                Some(s.bounds),
                Fixability::Manual,
                format!(
                    "Stroked path reaches {:.1} mm past the edge of artboard {ab_idx}",
                    overhang_mm(s.bounds, ab_rect)
                ),
                Some("Move or trim path inside artboard bounds".to_owned()),
            );
        }
    }
    for r in &model.rasters {
        if r.placement == Placement::ClippingRisk(ab_idx) {
            push_finding(
                findings,
                RuleId::ArtboardClippingRisk,
                Severity::Warn,
                Some(ab_idx),
                r.panel_id.clone(),
                r.id.clone(),
                Some(r.bounds),
                Fixability::Manual,
                format!(
                    "Raster image reaches {:.1} mm past the edge of artboard {ab_idx}",
                    overhang_mm(r.bounds, ab_rect)
                ),
                Some("Crop or reposition raster inside artboard bounds".to_owned()),
            );
        }
    }
}

fn check_panels_anisotropy(model: &FigureModel, ab_idx: usize, findings: &mut Vec<Finding>) {
    for panel in model.panels.iter().filter(|p| p.artboard_index == ab_idx) {
        if panel.transform.is_anisotropic(DEFAULT_ANISOTROPY_THRESHOLD) {
            let ratio = panel.transform.anisotropy_ratio();
            push_finding(
                findings,
                RuleId::AnisotropicPanelScale,
                Severity::Fail,
                Some(ab_idx),
                Some(panel.id.clone()),
                Some(panel.id.clone()),
                Some(panel.bounds),
                Fixability::Manual,
                format!(
                    "Panel '{}' is non-uniformly stretched (sigma_max/sigma_min = {:.3} > {:.2}), distorting glyphs and markers",
                    panel.id, ratio, DEFAULT_ANISOTROPY_THRESHOLD
                ),
                Some(
                    "Re-export plot at exact slot aspect ratio via Option A (.mplstyle / ggplot2)"
                        .to_owned(),
                ),
            );
        }
    }
}

fn check_texts_on_artboard(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    let target_font = profile
        .fonts
        .allowed
        .first()
        .map_or("Arial", String::as_str);

    // Rules read whole lines. A line the source stores as several separately positioned
    // pieces cannot be edited piecewise without breaking it, so its findings are downgraded
    // from headless-fixable to manual once the loop is done.
    let lines = model.text_lines(Some(ab_idx));
    let first_new_finding = findings.len();
    let split_line_ids: std::collections::HashSet<&str> = lines
        .iter()
        .filter(|l| l.is_split())
        .filter_map(|l| l.run.id.as_deref())
        .collect();

    for run in lines.iter().map(|l| &l.run) {
        if run.content.trim().is_empty() {
            continue;
        }
        if profile.has_rule(RuleToggle::NoTextOutlines) && run.is_outlined {
            push_finding(
                findings,
                RuleId::NoTextOutlines,
                Severity::Fail,
                Some(ab_idx),
                run.panel_id.clone(),
                run.id.clone(),
                Some(run.bounds),
                Fixability::Manual,
                "Outlined text paths detected; journal requires editable live text".to_owned(),
                Some(
                    "Re-export source plot with live text (pdf.fonttype = 42, svg.fonttype = none)"
                        .to_owned(),
                ),
            );
            continue;
        }

        if run.notdef_count > 0 {
            push_finding(
                findings,
                RuleId::MissingGlyphNotdef,
                Severity::Fail,
                Some(ab_idx),
                run.panel_id.clone(),
                run.id.clone(),
                Some(run.bounds),
                Fixability::Manual,
                format!(
                    "Text '{}' contains {} missing `.notdef` (tofu) glyph(s) in font '{}'",
                    run.content, run.notdef_count, run.font_family
                ),
                Some("Replace missing glyph with a supported Unicode symbol".to_owned()),
            );
        }

        if profile.has_rule(RuleToggle::NoType3Fonts) && run.is_type3_font {
            push_finding(
                findings,
                RuleId::Type3FontDetected,
                Severity::Fail,
                Some(ab_idx),
                run.panel_id.clone(),
                run.id.clone(),
                Some(run.bounds),
                Fixability::Manual,
                format!(
                    "Text '{}' uses a Type 3 bitmap/procedural font ('{}')",
                    run.content, run.font_family
                ),
                Some("Set `pdf.fonttype: 42` in Matplotlib `.mplstyle` and re-export".to_owned()),
            );
        }

        if profile.has_rule(RuleToggle::FontsEmbedded) && run.font_embedded == Some(false) {
            push_finding(
                findings,
                RuleId::FontsNotEmbedded,
                Severity::Fail,
                Some(ab_idx),
                run.panel_id.clone(),
                run.id.clone(),
                Some(run.bounds),
                // Nothing in the headless path embeds a font into text it does not otherwise
                // rewrite, so this is fixed where the figure is exported.
                Fixability::Manual,
                format!(
                    "Font '{}' is not embedded in document stream",
                    run.font_family
                ),
                Some(
                    "Re-export with fonts embedded (R: `cairo_pdf()`; Matplotlib: `pdf.fonttype: 42`; Illustrator: Save As PDF with fonts embedded)".to_owned(),
                ),
            );
        }

        // Check font family & Symbol / LaTeX math encoding safety
        let normalized_family = canonical_font_family_name(&run.font_family);
        let font_allowed = profile.fonts.allowed.iter().any(|allowed| {
            canonical_font_family_name(allowed).eq_ignore_ascii_case(&normalized_family)
        });

        if !font_allowed {
            match run.encoding_class {
                FontEncodingClass::AdobeSymbol | FontEncodingClass::ZapfDingbats => {
                    let report = transcode_run(&run.content, run.encoding_class);
                    if report.can_change_font_safely {
                        push_finding(
                            findings,
                            RuleId::LegacySymbolEncoding,
                            Severity::Fail,
                            Some(ab_idx),
                            run.panel_id.clone(),
                            run.id.clone(),
                            Some(run.bounds),
                            Fixability::FixableHeadless,
                            format!(
                                "Legacy {:?} font '{}' on '{}' must be transcoded to Unicode ('{}') before switching to {}",
                                run.encoding_class,
                                run.font_family,
                                run.content,
                                report.text,
                                target_font
                            ),
                            Some(format!(
                                "Transcode to '{}' and set font to {}",
                                report.text, target_font
                            )),
                        );
                    } else {
                        push_finding(
                            findings,
                            RuleId::LegacySymbolEncoding,
                            Severity::Fail,
                            Some(ab_idx),
                            run.panel_id.clone(),
                            run.id.clone(),
                            Some(run.bounds),
                            Fixability::Manual,
                            format!(
                                "Legacy {:?} font '{}' has unmappable byte(s) {:?}; cannot safely switch to {}",
                                run.encoding_class,
                                run.font_family,
                                report.unmapped_codepoints,
                                target_font
                            ),
                            Some(
                                "Inspect glyph manually in Illustrator before changing font"
                                    .to_owned(),
                            ),
                        );
                    }
                }
                FontEncodingClass::LatexMath => {
                    push_finding(
                        findings,
                        RuleId::LatexMathFontWarning,
                        Severity::Warn,
                        Some(ab_idx),
                        run.panel_id.clone(),
                        run.id.clone(),
                        Some(run.bounds),
                        Fixability::Manual,
                        format!(
                            "Specialized LaTeX math font '{}' left untouched to avoid glyph corruption",
                            run.font_family
                        ),
                        Some(
                            "Keep math span or replace with Unicode math in source script"
                                .to_owned(),
                        ),
                    );
                }
                FontEncodingClass::Unicode | FontEncodingClass::Unknown => {
                    let fixability = if run.encoding_class == FontEncodingClass::Unicode
                        && run.notdef_count == 0
                    {
                        Fixability::FixableHeadless
                    } else {
                        Fixability::Manual
                    };
                    push_finding(
                        findings,
                        RuleId::DisallowedFont,
                        Severity::Fail,
                        Some(ab_idx),
                        run.panel_id.clone(),
                        run.id.clone(),
                        Some(run.bounds),
                        fixability,
                        format!(
                            "Font '{}' is not in profile '{}' allowed list {:?}",
                            normalized_family, profile.id, profile.fonts.allowed
                        ),
                        Some(format!("Set font family to {target_font}")),
                    );
                }
            }
        }

        // Effective font size check (using rotation-invariant SVD sigma_min if transform scaled local_size)
        let eff_pt = effective_run_size(run);
        if run.role != TextRole::PanelLabel {
            let min_pt = profile.fonts.min_size_pt.value();
            let max_pt = profile.fonts.max_size_pt.value();
            if eff_pt.value() + 0.05 < min_pt || eff_pt.value() - 0.05 > max_pt {
                push_finding(
                    findings,
                    RuleId::FontSizeOutOfRange,
                    Severity::Fail,
                    Some(ab_idx),
                    run.panel_id.clone(),
                    run.id.clone(),
                    Some(run.bounds),
                    Fixability::FixableHeadless,
                    format!(
                        "Text '{}' printed size is {:.2} pt (allowed range: {:.1}–{:.1} pt)",
                        run.content,
                        eff_pt.value(),
                        min_pt,
                        max_pt
                    ),
                    Some(format!(
                        "Set effective font size into {:.1}–{:.1} pt (or re-export scaled panel)",
                        min_pt, max_pt
                    )),
                );
            }
        }

        // Anisotropic text check when not already covered by a parent panel transform
        if run.panel_id.is_none() && run.transform.is_anisotropic(DEFAULT_ANISOTROPY_THRESHOLD) {
            push_finding(
                findings,
                RuleId::AnisotropicPanelScale,
                Severity::Fail,
                Some(ab_idx),
                None,
                run.id.clone(),
                Some(run.bounds),
                Fixability::AutoIllustrator,
                format!(
                    "Text '{}' has non-uniform aspect ratio (sigma_max/sigma_min = {:.3})",
                    run.content,
                    run.transform.anisotropy_ratio()
                ),
                Some("Reset horizontal/vertical character scale to 100%".to_owned()),
            );
        }

        // True minus sign micro-typography check
        if profile.has_rule(RuleToggle::TrueMinusSign)
            && run.encoding_class == FontEncodingClass::Unicode
        {
            let (rewritten, count) = rewrite_scientific_minus_signs(&run.content);
            if count > 0 {
                push_finding(
                    findings,
                    RuleId::AsciiMinusSign,
                    Severity::Fail,
                    Some(ab_idx),
                    run.panel_id.clone(),
                    run.id.clone(),
                    Some(run.bounds),
                    Fixability::FixableHeadless,
                    format!(
                        "Text '{}' uses ASCII hyphen '-' instead of true minus sign '−' (U+2212)",
                        run.content
                    ),
                    Some(format!("Replace with '{rewritten}'")),
                );
            }
        }
    }

    for finding in &mut findings[first_new_finding..] {
        if finding.fixability == Fixability::FixableHeadless
            && finding
                .target_id
                .as_deref()
                .is_some_and(|id| split_line_ids.contains(id))
        {
            finding.fixability = Fixability::Manual;
            finding.suggested_fix = Some(match finding.suggested_fix.take() {
                Some(fix) => format!(
                    "{fix} (edit in the source application: this line is stored as separately positioned pieces)"
                ),
                None => "Edit in the source application: this line is stored as separately positioned pieces".to_owned(),
            });
        }
    }
}

fn check_strokes_on_artboard(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    let min_w = profile.min_line_width_pt.value();
    for stroke in model.active_strokes(Some(ab_idx)) {
        if stroke.is_clipping_mask || stroke.is_background_rect || stroke.local_width.value() <= 0.0
        {
            continue;
        }
        let eff_w = if stroke.effective_width.value() > 0.0 {
            stroke.effective_width
        } else {
            stroke.transform.effective_size(stroke.local_width)
        };
        if eff_w.value() + 0.01 < min_w {
            push_finding(
                findings,
                RuleId::StrokeTooThin,
                Severity::Fail,
                Some(ab_idx),
                stroke.panel_id.clone(),
                stroke.id.clone(),
                Some(stroke.bounds),
                Fixability::FixableHeadless,
                format!(
                    "Line stroke printed width is {:.3} pt (minimum required: {:.2} pt)",
                    eff_w.value(),
                    min_w
                ),
                Some(format!("Raise effective stroke width to {:.2} pt", min_w)),
            );
        }
        if let Some(max_w) = profile.max_line_width_pt
            && eff_w.value() - 0.01 > max_w.value()
        {
            push_finding(
                findings,
                RuleId::StrokeTooThick,
                Severity::Fail,
                Some(ab_idx),
                stroke.panel_id.clone(),
                stroke.id.clone(),
                Some(stroke.bounds),
                Fixability::Manual,
                format!(
                    "Line stroke printed width is {:.2} pt (maximum: {:.2} pt)",
                    eff_w.value(),
                    max_w.value()
                ),
                Some(format!(
                    "Reduce stroke width to {:.2} pt or less",
                    max_w.value()
                )),
            );
        }
    }
}

fn check_rasters_on_artboard(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    for raster in model.active_rasters(Some(ab_idx)) {
        let min_dpi = profile.raster.min_dpi_for(raster.class.dpi_category());
        if raster.effective_ppi.value() + 0.5 < min_dpi.value() {
            push_finding(
                findings,
                RuleId::RasterDpiTooLow,
                Severity::Fail,
                Some(ab_idx),
                raster.panel_id.clone(),
                raster.id.clone(),
                Some(raster.bounds),
                Fixability::Manual,
                format!(
                    "Raster ({:?}) effective resolution is {:.0} ppi (minimum required: {:.0} ppi)",
                    raster.class,
                    raster.effective_ppi.value(),
                    min_dpi.value()
                ),
                Some("Replace with higher-resolution original or vector plot export".to_owned()),
            );
        }
        if let Some(max_dpi) = profile.raster.max_dpi
            && raster.effective_ppi.value() - 0.5 > max_dpi.value()
        {
            push_finding(
                findings,
                RuleId::RasterDpiTooHigh,
                Severity::Warn,
                Some(ab_idx),
                raster.panel_id.clone(),
                raster.id.clone(),
                Some(raster.bounds),
                Fixability::Manual,
                format!(
                    "Raster ({:?}) effective resolution is {:.0} ppi (the journal resamples above {:.0} ppi)",
                    raster.class,
                    raster.effective_ppi.value(),
                    max_dpi.value()
                ),
                Some("Downsample at export, not in the master file".to_owned()),
            );
        }
        if !raster.is_embedded {
            push_finding(
                findings,
                RuleId::LinkedImageNotEmbedded,
                Severity::Warn,
                Some(ab_idx),
                raster.panel_id.clone(),
                raster.id.clone(),
                Some(raster.bounds),
                Fixability::AutoIllustrator,
                format!(
                    "Image is linked, not embedded{}; it can drop out when the file is opened elsewhere",
                    raster
                        .source_path
                        .as_deref()
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                ),
                Some("Embed the image (Illustrator: Links panel > Embed Image)".to_owned()),
            );
        }
    }
}

fn check_panel_labels_and_consistency(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    let spec = &profile.fonts.panel_label;

    // 1. Check panel label sequence, style, weight, size, and corner alignment
    let lines = model.text_lines(Some(ab_idx));
    let mut label_runs: Vec<&figmend_model::TextRun> = lines
        .iter()
        .map(|l| &l.run)
        .filter(|t| t.role == TextRole::PanelLabel)
        .collect();
    label_runs.sort_by(|a, b| {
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

    if profile.has_rule(RuleToggle::PanelLabelSequence) {
        let panels_on_ab: Vec<_> = model
            .panels
            .iter()
            .filter(|p| p.artboard_index == ab_idx)
            .collect();

        if panels_on_ab.len() >= 2 && label_runs.is_empty() {
            push_finding(
                findings,
                RuleId::PanelLabelSequence,
                Severity::Fail,
                Some(ab_idx),
                None,
                None,
                None,
                Fixability::AutoIllustrator,
                format!(
                    "Artboard {} has {} panels but no panel labels (expected '{}', '{}', ...)",
                    ab_idx,
                    panels_on_ab.len(),
                    spec.format_index(0),
                    spec.format_index(1)
                ),
                Some("Add sequential panel labels via `add_panel_labels`".to_owned()),
            );
        } else if !label_runs.is_empty() {
            let mut parsed_seq = Vec::new();
            for run in &label_runs {
                if let Some(parsed) = parse_panel_label_token(&run.content) {
                    if !panel_label_matches_spec(&parsed, spec) {
                        let expected_tok = spec.format_index(parsed.seq_index);
                        push_finding(
                            findings,
                            RuleId::PanelLabelStyle,
                            Severity::Fail,
                            Some(ab_idx),
                            run.panel_id.clone(),
                            run.id.clone(),
                            Some(run.bounds),
                            Fixability::FixableHeadless,
                            format!(
                                "Panel label '{}' does not match journal style '{}' ({:?})",
                                run.content, spec.style, spec.case
                            ),
                            Some(format!("Format panel label as '{expected_tok}'")),
                        );
                    }
                    parsed_seq.push((parsed.seq_index, *run));
                }

                let eff_pt = effective_run_size(run);
                let want_bold = spec.weight == PanelLabelWeight::Bold;
                if run.weight.is_bold() != want_bold
                    || (eff_pt.value() - spec.size_pt.value()).abs() > 0.6
                {
                    push_finding(
                        findings,
                        RuleId::PanelLabelStyle,
                        Severity::Fail,
                        Some(ab_idx),
                        run.panel_id.clone(),
                        run.id.clone(),
                        Some(run.bounds),
                        Fixability::FixableHeadless,
                        format!(
                            "Panel label '{}' is {:.1} pt {:?} (expected {:.1} pt {:?})",
                            run.content,
                            eff_pt.value(),
                            run.weight,
                            spec.size_pt.value(),
                            spec.weight
                        ),
                        Some(format!(
                            "Set panel label to {:.1} pt {:?}",
                            spec.size_pt.value(),
                            spec.weight
                        )),
                    );
                }
                if let Some(want_italic) = spec.italic
                    && run.italic != want_italic
                {
                    let slant = |italic: bool| if italic { "italic" } else { "upright" };
                    push_finding(
                        findings,
                        RuleId::PanelLabelStyle,
                        Severity::Fail,
                        Some(ab_idx),
                        run.panel_id.clone(),
                        run.id.clone(),
                        Some(run.bounds),
                        Fixability::AutoIllustrator,
                        format!(
                            "Panel label '{}' is {} (expected {})",
                            run.content,
                            slant(run.italic),
                            slant(want_italic)
                        ),
                        Some(format!("Set panel label to {}", slant(want_italic))),
                    );
                }
            }

            // Sort parsed labels by sequence index to check unbroken 0, 1, 2, ...
            let mut indices: Vec<usize> = parsed_seq.iter().map(|(i, _)| *i).collect();
            indices.sort_unstable();
            let expected_indices: Vec<usize> = (0..indices.len()).collect();
            if indices != expected_indices {
                let got_letters: Vec<String> =
                    indices.iter().map(|&i| spec.format_index(i)).collect();
                let exp_letters: Vec<String> = expected_indices
                    .iter()
                    .map(|&i| spec.format_index(i))
                    .collect();
                push_finding(
                    findings,
                    RuleId::PanelLabelSequence,
                    Severity::Fail,
                    Some(ab_idx),
                    None,
                    label_runs.first().and_then(|r| r.id.clone()),
                    label_runs.first().map(|r| r.bounds),
                    Fixability::AutoIllustrator,
                    format!(
                        "Panel labels {:?} do not form an unbroken sequence {:?}",
                        got_letters, exp_letters
                    ),
                    Some("Re-label panels sequentially starting from first panel".to_owned()),
                );
            }

            // Labels in one row should sit on one line, labels in one column on one left
            // edge. Both edges must move together, so letters of different height are not
            // mistaken for a shifted label.
            let mut reported = vec![false; label_runs.len()];
            for i in 0..label_runs.len() {
                for j in (i + 1)..label_runs.len() {
                    if reported[j] {
                        continue;
                    }
                    let (a, b) = (label_runs[i].bounds, label_runs[j].bounds);
                    let dt = b.top.value() - a.top.value();
                    let db = b.bottom.value() - a.bottom.value();
                    let dl = b.left.value() - a.left.value();
                    let near = |d: f64| d.abs() > 0.3 && d.abs() < 3.0;
                    let what = if near(dt) && near(db) && dt.signum() == db.signum() {
                        format!(
                            "{:.1} mm {} than",
                            dt.abs(),
                            if dt > 0.0 { "lower" } else { "higher" }
                        )
                    } else if dt.abs() >= 3.0 && near(dl) {
                        format!(
                            "{:.1} mm to the {} of",
                            dl.abs(),
                            if dl > 0.0 { "right" } else { "left" }
                        )
                    } else {
                        continue;
                    };
                    reported[j] = true;
                    push_finding(
                        findings,
                        RuleId::PanelLabelAlignment,
                        Severity::Warn,
                        Some(ab_idx),
                        label_runs[j].panel_id.clone(),
                        label_runs[j].id.clone(),
                        Some(b),
                        Fixability::AutoIllustrator,
                        format!(
                            "Panel label '{}' sits {} label '{}'",
                            label_runs[j].content, what, label_runs[i].content
                        ),
                        Some("Align the labels of a row to one line and of a column to one left edge".to_owned()),
                    );
                }
            }

            // Check corner offset consistency across panels when >= 3 labeled panels exist
            let panel_map: HashMap<&str, &figmend_model::Panel> =
                panels_on_ab.iter().map(|p| (p.id.as_str(), *p)).collect();
            let mut offsets: Vec<(&figmend_model::TextRun, f64, f64)> = Vec::new();
            for (_, run) in &parsed_seq {
                if let Some(pid) = run.panel_id.as_deref()
                    && let Some(panel) = panel_map.get(pid)
                {
                    let dx = run.bounds.left.value() - panel.bounds.left.value();
                    let dy = run.bounds.top.value() - panel.bounds.top.value();
                    offsets.push((*run, dx, dy));
                }
            }
            if offsets.len() >= 3 {
                let mut dxs: Vec<f64> = offsets.iter().map(|(_, dx, _)| *dx).collect();
                let mut dys: Vec<f64> = offsets.iter().map(|(_, _, dy)| *dy).collect();
                dxs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                dys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let med_dx = dxs[dxs.len() / 2];
                let med_dy = dys[dys.len() / 2];
                for (run, dx, dy) in offsets {
                    if (dx - med_dx).hypot(dy - med_dy) > 1.5 {
                        push_finding(
                            findings,
                            RuleId::PanelLabelAlignment,
                            Severity::Warn,
                            Some(ab_idx),
                            run.panel_id.clone(),
                            run.id.clone(),
                            Some(run.bounds),
                            Fixability::AutoIllustrator,
                            format!(
                                "Panel label '{}' corner offset ({:.1}, {:.1}) mm deviates from median ({:.1}, {:.1}) mm",
                                run.content, dx, dy, med_dx, med_dy
                            ),
                            Some(
                                "Align panel labels at consistent offsets from panel corners"
                                    .to_owned(),
                            ),
                        );
                    }
                }
            }
        }
    }

    // 2. Cross-panel typography spread check (TickLabel, AxisTitle, Legend)
    for role in [TextRole::TickLabel, TextRole::AxisTitle, TextRole::Legend] {
        let mut by_panel: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
        for run in lines.iter().map(|l| &l.run) {
            if run.role == role
                && let Some(pid) = run.panel_id.as_deref()
            {
                by_panel
                    .entry(pid)
                    .or_default()
                    .push(effective_run_size(run).value());
            }
        }
        if by_panel.len() >= 2 {
            let panel_means: Vec<f64> = by_panel
                .values()
                .map(|vals| vals.iter().sum::<f64>() / (vals.len() as f64))
                .collect();
            let min_pt = panel_means.iter().copied().fold(f64::INFINITY, f64::min);
            let max_pt = panel_means
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            if max_pt - min_pt > 1.0 {
                push_finding(
                    findings,
                    RuleId::CrossPanelInconsistency,
                    Severity::Warn,
                    Some(ab_idx),
                    None,
                    None,
                    None,
                    Fixability::AutoIllustrator,
                    format!(
                        "{:?} sizes range from {:.1} to {:.1} pt across {} panels on artboard {}",
                        role,
                        min_pt,
                        max_pt,
                        by_panel.len(),
                        ab_idx
                    ),
                    Some(
                        "Standardize equivalent text roles to a uniform size across all panels"
                            .to_owned(),
                    ),
                );
            }
        }
    }
}

fn check_colorblind_accessibility(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    if !profile.has_rule(RuleToggle::ColorblindSafe) {
        return;
    }

    // Group vector colors per panel (or artboard-wide `<artboard>` group)
    let mut groups: BTreeMap<Option<String>, Vec<ColorSpec>> = BTreeMap::new();
    for usage in &model.colors {
        if usage.artboard_index.is_none_or(|idx| idx == ab_idx) {
            groups
                .entry(usage.panel_id.clone())
                .or_default()
                .push(usage.color);
        }
    }
    for text in model.active_texts(Some(ab_idx)) {
        if let Some(c) = text.fill_color {
            groups.entry(text.panel_id.clone()).or_default().push(c);
        }
    }
    for stroke in model.active_strokes(Some(ab_idx)) {
        if let Some(c) = stroke.stroke_color {
            groups.entry(stroke.panel_id.clone()).or_default().push(c);
        }
        if let Some(c) = stroke.fill_color {
            groups.entry(stroke.panel_id.clone()).or_default().push(c);
        }
    }

    for (panel_id, colors) in groups {
        let violations = check_categorical_palette_cvd(&colors, profile.color.min_cvd_delta_e);
        if violations.is_empty() {
            continue;
        }
        let remap = suggest_okabe_ito_remap(&colors, profile.color.min_cvd_delta_e);
        let panel_bounds = panel_id.as_deref().and_then(|pid| {
            model
                .panels
                .iter()
                .find(|p| p.artboard_index == ab_idx && p.id == pid)
                .map(|p| p.bounds)
        });

        // Check if this panel contains an experimental RGB DataImage micrograph (must never auto-remap pixels!)
        let has_rgb_data_image = model.active_rasters(Some(ab_idx)).any(|r| {
            r.panel_id == panel_id
                && matches!(r.class, RasterClass::DataImage | RasterClass::Photo)
                && r.color_mode == ColorMode::Rgb
        });

        let worst = &violations[0];
        let fixability = if has_rgb_data_image || remap.is_empty() {
            Fixability::Manual
        } else {
            Fixability::AutoIllustrator
        };

        push_finding(
            findings,
            RuleId::ColorblindUnsafePalette,
            Severity::Fail,
            Some(ab_idx),
            panel_id,
            None,
            panel_bounds,
            fixability,
            format!(
                "{} colour pair(s) are hard to tell apart with a colour-vision deficiency; worst: {} and {} (CIEDE2000 {:.1} under {:?}, minimum {:.1})",
                violations.len(),
                hex_color(worst.color_a.to_approx_srgb8()),
                hex_color(worst.color_b.to_approx_srgb8()),
                worst.worst_delta_e(),
                worst.worst_kind,
                profile.color.min_cvd_delta_e
            ),
            if has_rgb_data_image {
                Some("Switch fluorescence pseudocolors to magenta/green or cyan/yellow in microscopy software".to_owned())
            } else {
                Some(format!(
                    "Remap {} vector series + legend swatches to the Okabe–Ito palette: {}",
                    remap.len(),
                    remap
                        .iter()
                        .take(6)
                        .map(|(from, to)| format!(
                            "{} -> {}",
                            hex_color(from.to_approx_srgb8()),
                            hex_color(to.to_approx_srgb8())
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            },
        );
    }
}

fn check_predicted_text_overlaps(
    model: &FigureModel,
    ab_idx: usize,
    profile: &ResolvedProfile,
    findings: &mut Vec<Finding>,
) {
    let target_font = profile
        .fonts
        .allowed
        .first()
        .map_or("Arial", String::as_str);

    // Predict bounding boxes after growing undersized horizontal labels up to profile.fonts.min_size_pt
    let lines = model.text_lines(Some(ab_idx));
    let candidates: Vec<_> = lines
        .iter()
        .map(|l| &l.run)
        .filter(|t| {
            !t.is_outlined
                && !t.content.trim().is_empty()
                // Near-horizontal lines only (slope relative to the run's own scale), so rotated
                // Y-axis titles don't false-collide whatever the panel scale.
                && t.transform.0[1].abs() < 0.2 * t.transform.0[0].abs().max(1e-9)
        })
        .map(|t| {
            let cur_pt = effective_run_size(t);
            let target_pt = if t.role == TextRole::PanelLabel {
                profile.fonts.panel_label.size_pt
            } else {
                cur_pt.max(profile.fonts.min_size_pt)
            };
            let est_w =
                estimate_text_width_mm(&t.content, target_font, t.weight.is_bold(), target_pt);
            let grown_right = t.bounds.right.max(t.bounds.left + est_w);
            let predicted_rect =
                ArtboardRect::new(t.bounds.left, t.bounds.top, grown_right, t.bounds.bottom);
            (t, cur_pt, target_pt, predicted_rect)
        })
        .collect();

    for i in 0..candidates.len() {
        for j in (i + 1)..candidates.len() {
            let (ta, cur_a, tgt_a, ra) = &candidates[i];
            let (tb, cur_b, tgt_b, rb) = &candidates[j];
            if ta.panel_id != tb.panel_id {
                continue;
            }
            // Only flag collisions caused or worsened when at least one label grows, or when clearly overlapping on the same line
            let grew = tgt_a.value() > cur_a.value() + 0.05 || tgt_b.value() > cur_b.value() + 0.05;
            if !grew {
                continue;
            }
            if let Some(inter) = ra.intersection(rb)
                && inter.width().value() > 0.4
                && inter.height().value() > 0.4
            {
                let union_bounds = ArtboardRect::new(
                    ra.left.min(rb.left),
                    ra.top.min(rb.top),
                    ra.right.max(rb.right),
                    ra.bottom.max(rb.bottom),
                );
                push_finding(
                    findings,
                    RuleId::PredictedTextOverlap,
                    Severity::Warn,
                    Some(ab_idx),
                    ta.panel_id.clone(),
                    ta.id.clone(),
                    Some(union_bounds),
                    Fixability::Manual,
                    format!(
                        "Growing '{}' and '{}' to {:.1} pt is predicted to overlap by {:.2} mm horizontally",
                        ta.content,
                        tb.content,
                        tgt_a.max(*tgt_b).value(),
                        inter.width().value()
                    ),
                    Some("Prefer Option A plot re-export (.mplstyle) so labels are laid out without collisions".to_owned()),
                );
            }
        }
    }
}

#[inline]
fn effective_run_size(run: &figmend_model::TextRun) -> EffectivePt {
    if run.effective_size.value() > 0.0 {
        run.effective_size
    } else {
        run.transform.effective_size(run.local_size)
    }
}

/// Normalizes PostScript font names (`"ABCDEF+Arial-BoldMT"` -> `"Arial"`, `"TimesNewRomanPSMT"` -> `"Times New Roman"`).
pub fn canonical_font_family_name(raw_name: &str) -> String {
    let stripped = strip_pdf_subset_prefix(raw_name).trim();
    let lower = stripped.to_ascii_lowercase();
    if lower.starts_with("arial") {
        "Arial".to_owned()
    } else if lower.starts_with("helvetica") {
        "Helvetica".to_owned()
    } else if lower.starts_with("timesnewroman") || lower == "times new roman" {
        "Times New Roman".to_owned()
    } else if lower.starts_with("times-") || lower == "times" || lower == "timesroman" {
        "Times".to_owned()
    } else if lower.starts_with("courier") {
        "Courier".to_owned()
    } else if lower == "symbol" || lower == "symbolmt" {
        "Symbol".to_owned()
    } else {
        stripped.to_owned()
    }
}
