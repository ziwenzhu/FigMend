use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use svgtypes::{Length, LengthUnit, ViewBox};

use crate::ast::{SVG_NS, SvgAttr, SvgDocument, SvgElement, SvgNode, ViewBoxRect, XLINK_NS};
use crate::detect::{
    SvgIssue, detect_issues_in_doc, estimate_svg_text_advance, extract_element_rect,
    replace_ascii_minus_in_numbers,
};
use crate::error::{Result, SvgError};
use crate::path_ops::{parse_svg_number_list, simplify_svg_path_data, simplify_svg_points_attr};
use crate::render::compare_svg_renders;
use crate::style::{
    canonical_font_key, clean_numeric_attr_value, format_float, is_browser_only_css_prop,
    is_default_non_inherited_attr, is_identity_transform, is_inherited_attr, is_presentation_attr,
    is_root_default_inherited_attr, is_unit_zero, is_white_paint, is_zero_length, length_to_px,
    normalize_style_value, parse_f64, parse_inline_style,
};

/// Individual pass in the live-text-preserving AI-SVG cleanup pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStep {
    /// Standardize `viewBox`/`width`/`height` units, strip XML bloat/metadata/comments/empty groups/invisible rects, and clean float precision.
    Normalize,
    /// Merge collinear/adjacent `<tspan>` and `<text>` runs while preserving live text, and optionally convert ASCII `-` before digits to `−` (`U+2212`).
    RepairText,
    /// Collapse identity/single-child `<g>` wrappers, deduplicate `<clipPath>`s, and strip redundant full-bounds `<clipPath>`s and unused `<defs>`.
    Restructure,
    /// Convert inline `style="..."` into normalized SVG presentation attributes, hoist shared `<g>` styles, and strip overridden/default clutter.
    DedupeStyles,
    /// Simplify dense micro-segmented polylines and noisy AI Bézier paths via `kurbo::BezPath` while preserving sharp corners and closed subpaths.
    SimplifyPaths,
}

impl CleanupStep {
    /// Canonical execution order of all 5 SVG cleanup stages.
    pub fn all() -> Vec<Self> {
        vec![
            Self::Normalize,
            Self::RepairText,
            Self::Restructure,
            Self::DedupeStyles,
            Self::SimplifyPaths,
        ]
    }
}

/// Configuration for [`cleanup_svg`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CleanupOptions {
    /// Ordered list of cleanup passes to execute.
    pub steps: Vec<CleanupStep>,
    /// When `true`, only runs pathology detection without mutating the SVG.
    pub inspect_only: bool,
    /// Maximum decimal places for rounded SVG coordinates and lengths (default: `3`).
    pub float_precision: u8,
    /// Geometric simplification tolerance in user units for `SimplifyPaths` (default: `0.35`).
    pub path_simplify_tolerance: f64,
    /// Corner turn angle threshold in degrees preserved during path simplification (default: `25.0`).
    pub corner_angle_threshold_deg: f64,
    /// Maximum baseline `|y1 - y2|` difference in user units when merging `<tspan>`/`<text>` runs (default: `0.75`).
    pub text_baseline_tolerance: f64,
    /// Convert ASCII hyphen-minus `'-'` before negative numbers to Unicode minus `'−'` (`U+2212`).
    pub convert_ascii_minus: bool,
    /// Also strip top-level full-viewBox opaque white background `<rect>` wrappers during `Normalize`.
    pub strip_white_background_rect: bool,
    /// Maximum pixel dimension for the `resvg` + `image-compare` SSIM render check (default: `800`).
    pub render_max_dim: u32,
    /// Minimum before/after render similarity required before a cleaned SVG is written or
    /// returned as usable (default: `0.98`). Callers enforce it; `0.0` disables the gate.
    #[serde(default = "default_min_ssim")]
    pub min_ssim: f64,
    /// Merge adjacent `<tspan>` / `<text>` runs during `RepairText` (default `true`). Switched
    /// off automatically for documents the pipeline cannot reason about (see
    /// [`CleanupOutcome::conservative_reason`]).
    #[serde(default = "default_true")]
    pub merge_text_runs: bool,
}

fn default_true() -> bool {
    true
}

/// Default for [`CleanupOptions::min_ssim`].
pub fn default_min_ssim() -> f64 {
    0.98
}

impl Default for CleanupOptions {
    fn default() -> Self {
        Self {
            steps: CleanupStep::all(),
            inspect_only: false,
            float_precision: 3,
            path_simplify_tolerance: 0.35,
            corner_angle_threshold_deg: 25.0,
            text_baseline_tolerance: 0.75,
            convert_ascii_minus: true,
            strip_white_background_rect: false,
            render_max_dim: 800,
            min_ssim: default_min_ssim(),
            merge_text_runs: true,
        }
    }
}

/// Outcome returned by [`cleanup_svg`], including cleaned live-text SVG XML, size/node reductions,
/// pathology reports, and in-memory `resvg` structural SSIM verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CleanupOutcome {
    /// Cleaned UTF-8 SVG XML string (retaining 100% live `<text>` and `<tspan>` elements).
    pub cleaned_svg: String,
    pub node_count_before: usize,
    pub node_count_after: usize,
    pub element_count_before: usize,
    pub element_count_after: usize,
    pub byte_size_before: usize,
    pub byte_size_after: usize,
    pub live_text_count_before: usize,
    pub live_text_count_after: usize,
    /// Count of `<tspan>` or sibling `<text>` runs merged/flattened during `RepairText`.
    pub merged_text_count: usize,
    /// Count of `<path>`, `<polyline>`, or `<polygon>` elements simplified during `SimplifyPaths`.
    pub simplified_path_count: usize,
    pub segments_before: usize,
    pub segments_after: usize,
    /// Set when the document uses a feature the cleanup does not model (CSS in `<style>`,
    /// `<use>` instancing, `<foreignObject>`). Only the minus-sign fix and path simplification
    /// were run, because the structural passes reason about attributes alone and would change
    /// how such a document renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conservative_reason: Option<String>,
    /// Pathologies detected on the original input SVG.
    pub issues_detected: Vec<SvgIssue>,
    /// Pathologies still remaining after the selected cleanup passes (e.g. embedded base64 rasters).
    pub issues_remaining: Vec<SvgIssue>,
    /// Number of detected pathologies eliminated by cleanup.
    pub issues_fixed_count: usize,
    /// Structural SSIM score in `[-1.0, 1.0]` comparing `resvg` renders of input vs cleaned SVG.
    pub ssim: f64,
    pub render_width: u32,
    pub render_height: u32,
}

#[derive(Default)]
struct PipelineCounters {
    merged_text_count: usize,
    simplified_path_count: usize,
    segments_before: usize,
    segments_after: usize,
}

/// Reads an SVG file from disk and runs [`cleanup_svg`].
pub fn cleanup_svg_file(path: &Path, opts: &CleanupOptions) -> Result<CleanupOutcome> {
    let svg_data = std::fs::read_to_string(path)?;
    cleanup_svg(&svg_data, opts)
}

/// Runs AI-SVG pathology detection, executes the configured live-text-preserving cleanup passes
/// on an owned SVG AST, and verifies visual fidelity via `usvg` + `resvg` + `image-compare` SSIM.
pub fn cleanup_svg(svg_data: &str, opts: &CleanupOptions) -> Result<CleanupOutcome> {
    if opts.float_precision > 12 {
        return Err(SvgError::InvalidOptions(
            "float_precision must be <= 12".to_string(),
        ));
    }
    if !opts.path_simplify_tolerance.is_finite() || opts.path_simplify_tolerance < 0.0 {
        return Err(SvgError::InvalidOptions(
            "path_simplify_tolerance must be finite and >= 0".to_string(),
        ));
    }

    let mut doc = SvgDocument::parse(svg_data)?;
    let byte_size_before = svg_data.len();
    let report_before = detect_issues_in_doc(&doc, byte_size_before);

    if opts.inspect_only || opts.steps.is_empty() {
        let render_cmp = compare_svg_renders(svg_data, svg_data, opts.render_max_dim)?;
        return Ok(CleanupOutcome {
            cleaned_svg: svg_data.to_string(),
            node_count_before: report_before.node_count,
            node_count_after: report_before.node_count,
            element_count_before: report_before.element_count,
            element_count_after: report_before.element_count,
            byte_size_before,
            byte_size_after: byte_size_before,
            live_text_count_before: report_before.live_text_count,
            live_text_count_after: report_before.live_text_count,
            merged_text_count: 0,
            simplified_path_count: 0,
            segments_before: 0,
            segments_after: 0,
            conservative_reason: None,
            issues_detected: report_before.issues.clone(),
            issues_remaining: report_before.issues,
            issues_fixed_count: 0,
            ssim: render_cmp.ssim,
            render_width: render_cmp.width,
            render_height: render_cmp.height,
        });
    }

    let mut counters = PipelineCounters::default();

    // The structural passes look at attributes only. CSS rules, `<use>` instances and embedded
    // HTML decide rendering in ways they cannot see, so on such documents they are not run.
    let conservative_reason = unmodelled_feature(&doc.root);
    let conservative_opts;
    let opts: &CleanupOptions = if conservative_reason.is_some() {
        let mut restricted = opts.clone();
        restricted
            .steps
            .retain(|s| matches!(s, CleanupStep::RepairText | CleanupStep::SimplifyPaths));
        restricted.merge_text_runs = false;
        conservative_opts = restricted;
        &conservative_opts
    } else {
        opts
    };

    // Tolerances are given in user units, which mean nothing without the drawing's size: 0.35
    // is a hairline on a 420-unit canvas and a third of the picture on a `viewBox="0 0 1 1"`.
    // They are therefore capped relative to the viewBox, and coordinates keep enough decimals
    // for that size.
    let sized_opts;
    let opts: &CleanupOptions = match doc
        .resolve_viewbox()
        .map(|vb| vb.width.max(vb.height))
        .filter(|m| m.is_finite() && *m > 0.0)
    {
        Some(max_dim) => {
            let mut sized = opts.clone();
            sized.path_simplify_tolerance = sized.path_simplify_tolerance.min(0.0015 * max_dim);
            sized.text_baseline_tolerance = sized.text_baseline_tolerance.min(0.003 * max_dim);
            let needed_decimals = (4.0 - max_dim.log10().floor()).clamp(0.0, 8.0) as u8;
            sized.float_precision = sized.float_precision.max(needed_decimals).min(8);
            sized_opts = sized;
            &sized_opts
        }
        None => opts,
    };

    // If `DedupeStyles` is included anywhere in `opts.steps`, promote inline `style="..."`
    // upfront as well so `Normalize`, `RepairText`, and `Restructure` see normalized attributes,
    // then run inheritance/hoisting again at the `DedupeStyles` step position.
    if opts.steps.contains(&CleanupStep::DedupeStyles) {
        promote_inline_styles_recursive(&mut doc.root);
    }

    for &step in &opts.steps {
        match step {
            CleanupStep::Normalize => run_normalize(&mut doc, opts),
            CleanupStep::RepairText => run_repair_text(&mut doc, opts, &mut counters),
            CleanupStep::Restructure => run_restructure(&mut doc),
            CleanupStep::DedupeStyles => run_dedupe_styles(&mut doc),
            CleanupStep::SimplifyPaths => run_simplify_paths(&mut doc, opts, &mut counters),
        }
    }

    // Final light cleanup of unused `xmlns:*` if `Normalize` ran after other passes.
    if opts.steps.contains(&CleanupStep::Normalize) {
        prune_root_namespaces(&mut doc.root);
    }

    let cleaned_svg = doc.to_xml_string()?;
    let byte_size_after = cleaned_svg.len();
    let reparsed_after = SvgDocument::parse(&cleaned_svg)?;
    let report_after = detect_issues_in_doc(&reparsed_after, byte_size_after);
    // The render check must measure unintended change only. Replacing `-` with a true minus
    // deliberately changes a glyph, which on a small figure is enough to pull SSIM under the
    // gate, so the comparison uses the same pipeline with that one substitution switched off.
    let render_cmp = if opts.convert_ascii_minus && opts.steps.contains(&CleanupStep::RepairText) {
        let mut structural_opts = opts.clone();
        structural_opts.convert_ascii_minus = false;
        let structural = cleanup_svg(svg_data, &structural_opts)?;
        compare_svg_renders(svg_data, &structural.cleaned_svg, opts.render_max_dim)?
    } else {
        compare_svg_renders(svg_data, &cleaned_svg, opts.render_max_dim)?
    };

    let issues_fixed_count = report_before
        .issues
        .len()
        .saturating_sub(report_after.issues.len());

    Ok(CleanupOutcome {
        cleaned_svg,
        node_count_before: report_before.node_count,
        node_count_after: report_after.node_count,
        element_count_before: report_before.element_count,
        element_count_after: report_after.element_count,
        byte_size_before,
        byte_size_after,
        live_text_count_before: report_before.live_text_count,
        live_text_count_after: report_after.live_text_count,
        merged_text_count: counters.merged_text_count,
        simplified_path_count: counters.simplified_path_count,
        segments_before: counters.segments_before,
        segments_after: counters.segments_after,
        conservative_reason,
        issues_detected: report_before.issues,
        issues_remaining: report_after.issues,
        issues_fixed_count,
        ssim: render_cmp.ssim,
        render_width: render_cmp.width,
        render_height: render_cmp.height,
    })
}

// ============================================================================
// Step 1: Normalize
// ============================================================================

fn run_normalize(doc: &mut SvgDocument, opts: &CleanupOptions) {
    doc.top_comments.clear();
    doc.processing_instructions_count = 0;
    doc.has_doctype = false;

    standardize_root_viewport(&mut doc.root, opts.float_precision);
    let viewbox = doc.resolve_viewbox();
    let referenced_ids = doc.collect_referenced_ids();

    normalize_element_recursive(
        &mut doc.root,
        0,
        "#000000",
        "none",
        1.0,
        viewbox,
        &referenced_ids,
        opts,
    );
    prune_root_namespaces(&mut doc.root);
}

fn standardize_root_viewport(root: &mut SvgElement, precision: u8) {
    let parsed_vb = root
        .get_attr("viewBox")
        .and_then(|s| ViewBox::from_str(s).ok());
    let w_px = root.get_attr("width").and_then(|s| length_to_px(s, None));
    let h_px = root.get_attr("height").and_then(|s| length_to_px(s, None));

    let vb = match (parsed_vb, w_px, h_px) {
        (Some(v), _, _) => Some(ViewBoxRect {
            x: v.x,
            y: v.y,
            width: v.w,
            height: v.h,
        }),
        (None, Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
            let vb_str = format!(
                "0 0 {} {}",
                format_float(w, precision),
                format_float(h, precision)
            );
            root.set_attr("viewBox", vb_str);
            Some(ViewBoxRect {
                x: 0.0,
                y: 0.0,
                width: w,
                height: h,
            })
        }
        _ => None,
    };

    if let Some(vb) = vb {
        let clean_vb = format!(
            "{} {} {} {}",
            format_float(vb.x, precision),
            format_float(vb.y, precision),
            format_float(vb.width, precision),
            format_float(vb.height, precision)
        );
        root.set_attr("viewBox", clean_vb);

        // Standardize root `width` and `height` units cleanly.
        standardize_root_dim(root, "width", vb.width, precision);
        standardize_root_dim(root, "height", vb.height, precision);
    }

    // Remove legacy SVG `version="1.1"` / `enable-background` / `xml:space="default"` root bloat.
    root.remove_attr("version");
    root.remove_attr("baseProfile");
    root.remove_attr("enable-background");
}

fn standardize_root_dim(root: &mut SvgElement, attr_name: &str, vb_span: f64, precision: u8) {
    let Some(raw) = root.get_attr(attr_name).map(str::to_string) else {
        root.set_attr(attr_name, format_float(vb_span, precision));
        return;
    };
    if let Ok(len) = Length::from_str(&raw.trim().to_ascii_lowercase()) {
        match len.unit {
            LengthUnit::None | LengthUnit::Px => {
                root.set_attr(attr_name, format_float(len.number, precision));
            }
            LengthUnit::Percent if (len.number - 100.0).abs() < 1e-6 => {
                root.set_attr(attr_name, format_float(vb_span, precision));
            }
            _ => {
                root.set_attr(attr_name, clean_numeric_attr_value(&raw, precision));
            }
        }
    }
}

fn prune_root_namespaces(root: &mut SvgElement) {
    let needs_xlink = root.uses_xlink_prefix();
    root.attrs.retain(|a| {
        if a.name == "xmlns" {
            return true;
        }
        if a.name == "xmlns:xlink" {
            return needs_xlink;
        }
        !a.name.starts_with("xmlns:")
    });
    if !root.has_attr("xmlns") {
        root.attrs.insert(
            0,
            SvgAttr {
                name: "xmlns".to_string(),
                value: SVG_NS.to_string(),
            },
        );
    }
    if needs_xlink && !root.has_attr("xmlns:xlink") {
        root.attrs.insert(
            1,
            SvgAttr {
                name: "xmlns:xlink".to_string(),
                value: XLINK_NS.to_string(),
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn normalize_element_recursive(
    el: &mut SvgElement,
    depth: usize,
    inherited_fill: &str,
    inherited_stroke: &str,
    inherited_stroke_width: f64,
    viewbox: Option<ViewBoxRect>,
    referenced_ids: &HashSet<String>,
    opts: &CleanupOptions,
) {
    let precision = opts.float_precision;

    // Strip foreign-namespace attributes (`inkscape:*`, `sodipodi:*`, `sketch:*`, `data-ai-*`, etc.).
    el.attrs.retain(|a| {
        if a.name == "xmlns" || a.name == "xmlns:xlink" {
            return true;
        }
        if let Some((prefix, _)) = a.name.split_once(':') {
            return matches!(prefix, "xml" | "xlink");
        }
        !a.name.starts_with("data-chatgpt") && !a.name.starts_with("data-llm")
    });

    // Clean float precision on standard numeric/coordinate attributes.
    for attr in &mut el.attrs {
        match attr.name.as_str() {
            "x" | "y" | "x1" | "y1" | "x2" | "y2" | "cx" | "cy" | "r" | "rx" | "ry" | "width"
            | "height" | "dx" | "dy" | "stroke-width" | "font-size" | "opacity"
            | "fill-opacity" | "stroke-opacity" | "stop-opacity" | "offset" => {
                // Keep multi-value `x`/`y`/`dx`/`dy` lists cleaned token-by-token too.
                if matches!(attr.name.as_str(), "x" | "y" | "dx" | "dy")
                    && attr.value.contains([' ', ','])
                {
                    if let Some(nums) = parse_svg_number_list(&attr.value) {
                        attr.value = nums
                            .into_iter()
                            .map(|n| format_float(n, precision))
                            .collect::<Vec<_>>()
                            .join(" ");
                    }
                } else {
                    attr.value = clean_numeric_attr_value(&attr.value, precision);
                }
            }
            "points" => {
                if let Some(nums) = parse_svg_number_list(&attr.value)
                    && nums.len() >= 2
                    && nums.len() % 2 == 0
                {
                    attr.value = nums
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|p| {
                            format!(
                                "{},{}",
                                format_float(p[0], precision),
                                format_float(p[1], precision)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                }
            }
            _ => {}
        }
    }

    let cur_fill =
        effective_attr_or_style(el, "fill").unwrap_or_else(|| inherited_fill.to_string());
    let cur_stroke =
        effective_attr_or_style(el, "stroke").unwrap_or_else(|| inherited_stroke.to_string());
    let cur_sw = effective_attr_or_style(el, "stroke-width")
        .and_then(|s| length_to_px(&s, None))
        .unwrap_or(inherited_stroke_width);

    let in_defs = el.is_svg_tag("defs")
        || el.is_svg_tag("clipPath")
        || el.is_svg_tag("mask")
        || el.is_svg_tag("marker")
        || el.is_svg_tag("pattern");

    // Strip XML comments, `<metadata>`, foreign-namespace elements, and invisible shapes.
    let mut kept_children = Vec::with_capacity(el.children.len());
    for child in el.children.drain(..) {
        match child {
            SvgNode::Comment(_) => {}
            SvgNode::Text(t) => kept_children.push(SvgNode::Text(t)),
            SvgNode::Element(mut child_el) => {
                if child_el.is_foreign_namespace() || child_el.is_svg_tag("metadata") {
                    continue;
                }
                let is_referenced = child_el
                    .get_attr("id")
                    .is_some_and(|id| referenced_ids.contains(id));

                if !in_defs
                    && !is_referenced
                    && should_strip_in_normalize(
                        &child_el,
                        depth + 1,
                        &cur_fill,
                        &cur_stroke,
                        cur_sw,
                        viewbox,
                        opts.strip_white_background_rect,
                    )
                {
                    continue;
                }

                normalize_element_recursive(
                    &mut child_el,
                    depth + 1,
                    &cur_fill,
                    &cur_stroke,
                    cur_sw,
                    viewbox,
                    referenced_ids,
                    opts,
                );

                // Drop empty unreferenced `<g>` and `<defs>` containers after child normalization.
                if !is_referenced
                    && (child_el.is_svg_tag("g") || child_el.is_svg_tag("defs"))
                    && child_el.children.is_empty()
                {
                    continue;
                }

                kept_children.push(SvgNode::Element(child_el));
            }
        }
    }
    el.children = kept_children;
}

fn effective_attr_or_style(el: &SvgElement, prop: &str) -> Option<String> {
    if let Some(style) = el.get_attr("style") {
        for (k, v) in parse_inline_style(style) {
            if k == prop {
                return Some(v);
            }
        }
    }
    el.get_attr(prop).map(|s| s.trim().to_string())
}

fn should_strip_in_normalize(
    el: &SvgElement,
    depth: usize,
    parent_fill: &str,
    parent_stroke: &str,
    parent_sw: f64,
    viewbox: Option<ViewBoxRect>,
    strip_white_bg: bool,
) -> bool {
    if effective_attr_or_style(el, "display").is_some_and(|v| v.eq_ignore_ascii_case("none")) {
        return true;
    }
    if effective_attr_or_style(el, "visibility")
        .is_some_and(|v| v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse"))
    {
        return true;
    }
    if effective_attr_or_style(el, "opacity").is_some_and(|v| is_unit_zero(&v)) {
        return true;
    }

    let fill = effective_attr_or_style(el, "fill").unwrap_or_else(|| parent_fill.to_string());
    let stroke = effective_attr_or_style(el, "stroke").unwrap_or_else(|| parent_stroke.to_string());
    let sw = effective_attr_or_style(el, "stroke-width")
        .and_then(|s| length_to_px(&s, None))
        .unwrap_or(parent_sw);

    if el.is_svg_tag("rect") {
        let vb_w = viewbox.map(|v| v.width);
        let vb_h = viewbox.map(|v| v.height);
        let w_zero = el
            .get_attr("width")
            .is_some_and(|w| is_zero_length(w) || length_to_px(w, vb_w).is_some_and(|n| n <= 0.0));
        let h_zero = el
            .get_attr("height")
            .is_some_and(|h| is_zero_length(h) || length_to_px(h, vb_h).is_some_and(|n| n <= 0.0));
        if w_zero || h_zero {
            return true;
        }
    }

    let is_shape = matches!(
        el.tag.as_str(),
        "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path"
    );
    if is_shape {
        let has_markers = effective_attr_or_style(el, "marker-start").is_some()
            || effective_attr_or_style(el, "marker-mid").is_some()
            || effective_attr_or_style(el, "marker-end").is_some();
        let fill_none = fill.eq_ignore_ascii_case("none")
            || effective_attr_or_style(el, "fill-opacity").is_some_and(|v| is_unit_zero(&v))
            || el.is_svg_tag("line");
        let stroke_none = stroke.eq_ignore_ascii_case("none")
            || sw <= 1e-6
            || effective_attr_or_style(el, "stroke-opacity").is_some_and(|v| is_unit_zero(&v));
        if fill_none && stroke_none && !has_markers {
            return true;
        }
    }

    if strip_white_bg
        && depth <= 2
        && let (Some(vb), Some((rx, ry, rw, rh))) = (viewbox, extract_element_rect(el, viewbox))
    {
        let stroke_none = stroke.eq_ignore_ascii_case("none") || sw <= 1e-6;
        if stroke_none && is_white_paint(&fill) && vb.is_covered_by(rx, ry, rw, rh, 0.98) {
            return true;
        }
    }

    false
}

// ============================================================================
// Step 2: RepairText (strictly live `<text>` / `<tspan>` preserving)
// ============================================================================

#[derive(Clone)]
struct TextStyleCtx {
    font_family: String,
    font_size: f64,
    font_weight: String,
    font_style: String,
    fill: String,
    text_anchor: String,
}

impl Default for TextStyleCtx {
    fn default() -> Self {
        Self {
            font_family: "sans-serif".to_string(),
            font_size: 12.0,
            font_weight: "normal".to_string(),
            font_style: "normal".to_string(),
            fill: "#000000".to_string(),
            text_anchor: "start".to_string(),
        }
    }
}

fn update_text_ctx(el: &SvgElement, parent: &TextStyleCtx) -> TextStyleCtx {
    let mut next = parent.clone();
    if let Some(ff) = effective_attr_or_style(el, "font-family") {
        next.font_family = canonical_font_key(&ff);
    }
    if let Some(fs) = effective_attr_or_style(el, "font-size").and_then(|s| length_to_px(&s, None))
        && fs > 0.0
    {
        next.font_size = fs;
    }
    if let Some(fw) = effective_attr_or_style(el, "font-weight") {
        next.font_weight = normalize_weight(&fw);
    }
    if let Some(fst) = effective_attr_or_style(el, "font-style") {
        next.font_style = fst.to_ascii_lowercase();
    }
    if let Some(fill) = effective_attr_or_style(el, "fill") {
        next.fill = normalize_style_value("fill", &fill);
    }
    if let Some(ta) = effective_attr_or_style(el, "text-anchor") {
        next.text_anchor = ta.to_ascii_lowercase();
    }
    next
}

fn normalize_weight(w: &str) -> String {
    match w.trim().to_ascii_lowercase().as_str() {
        "400" | "normal" => "normal".to_string(),
        "700" | "bold" => "bold".to_string(),
        other => other.to_string(),
    }
}

fn run_repair_text(doc: &mut SvgDocument, opts: &CleanupOptions, counters: &mut PipelineCounters) {
    let referenced_ids = doc.collect_referenced_ids();
    repair_text_recursive(
        &mut doc.root,
        &TextStyleCtx::default(),
        &referenced_ids,
        opts,
        counters,
    );
}

fn repair_text_recursive(
    el: &mut SvgElement,
    parent_ctx: &TextStyleCtx,
    referenced_ids: &HashSet<String>,
    opts: &CleanupOptions,
    counters: &mut PipelineCounters,
) {
    let ctx = update_text_ctx(el, parent_ctx);

    if el.is_svg_tag("text") {
        if opts.merge_text_runs {
            repair_inside_text_element(el, &ctx, referenced_ids, opts, counters);
        }
        if opts.convert_ascii_minus {
            convert_ascii_minus_in_subtree(el, &mut None);
        }
        return;
    }
    // Embedded HTML is not SVG text; leave it exactly as it is.
    if el.is_svg_tag("foreignObject") {
        return;
    }

    // Recurse into children first so every `<text>` element has its internal `<tspan>`s consolidated.
    for child in &mut el.children {
        if let SvgNode::Element(child_el) = child {
            repair_text_recursive(child_el, &ctx, referenced_ids, opts, counters);
        }
    }

    // Consolidate adjacent collinear sibling `<text>` runs within container `el`.
    if opts.merge_text_runs {
        merge_sibling_text_elements(el, &ctx, referenced_ids, opts, counters);
    }
}

/// First feature in the tree that the structural passes cannot model, if any.
fn unmodelled_feature(el: &SvgElement) -> Option<String> {
    if el.is_svg_tag("style")
        && el
            .children
            .iter()
            .any(|c| matches!(c, SvgNode::Text(t) if !t.trim().is_empty()))
    {
        return Some("the document styles elements with CSS rules in a <style> element".to_owned());
    }
    if el.is_svg_tag("use") {
        return Some("the document instances content with <use>".to_owned());
    }
    if el.is_svg_tag("foreignObject") {
        return Some("the document embeds HTML text in <foreignObject>".to_owned());
    }
    el.children.iter().find_map(|c| match c {
        SvgNode::Element(child) => unmodelled_feature(child),
        _ => None,
    })
}

/// Converts numeric ASCII minus signs within one `<text>` element.
///
/// `last_char` carries the last character seen so far in the element across `<tspan>`
/// boundaries: a gene name split as `IL` + `-6` must keep its hyphen even though `-6` on its
/// own looks like a negative number.
fn convert_ascii_minus_in_subtree(el: &mut SvgElement, last_char: &mut Option<char>) {
    for child in &mut el.children {
        match child {
            SvgNode::Text(t) => {
                let continues_a_word = last_char.is_some_and(char::is_alphanumeric);
                if continues_a_word && t.starts_with('-') {
                    let rest = replace_ascii_minus_in_numbers(&t[1..]);
                    *t = format!("-{rest}");
                } else {
                    *t = replace_ascii_minus_in_numbers(t);
                }
                if let Some(c) = t.chars().next_back() {
                    *last_char = Some(c);
                }
            }
            SvgNode::Element(ce) => convert_ascii_minus_in_subtree(ce, last_char),
            SvgNode::Comment(_) => {}
        }
    }
}

fn repair_inside_text_element(
    text_el: &mut SvgElement,
    text_ctx: &TextStyleCtx,
    referenced_ids: &HashSet<String>,
    opts: &CleanupOptions,
    counters: &mut PipelineCounters,
) {
    // Recurse into any nested `<tspan>` children first.
    for child in &mut text_el.children {
        if let SvgNode::Element(ce) = child
            && ce.is_svg_tag("tspan")
        {
            let ts_ctx = update_text_ctx(ce, text_ctx);
            repair_inside_text_element(ce, &ts_ctx, referenced_ids, opts, counters);
        }
    }

    // Coalesce adjacent `SvgNode::Text` nodes if any exist, and normalize XML indentation
    // around `<tspan>` children when `xml:space != "preserve"`.
    coalesce_raw_text_nodes(&mut text_el.children);
    let preserve_space = text_el
        .get_attr("xml:space")
        .is_some_and(|v| v == "preserve");
    if !preserve_space {
        normalize_inter_tspan_whitespace(&mut text_el.children);
    }

    let parent_x = text_el.get_attr("x").and_then(parse_f64);
    let parent_y = text_el.get_attr("y").and_then(parse_f64);

    // Step A: Merge adjacent compatible `<tspan>` siblings inside `text_el`.
    let mut merged_children: Vec<SvgNode> = Vec::with_capacity(text_el.children.len());
    for node in text_el.children.drain(..) {
        match node {
            SvgNode::Element(cur_ts) if cur_ts.is_svg_tag("tspan") => {
                if let Some(SvgNode::Element(prev_ts)) = merged_children.last_mut()
                    && prev_ts.is_svg_tag("tspan")
                    && can_merge_tspans(
                        prev_ts,
                        &cur_ts,
                        parent_x,
                        parent_y,
                        text_ctx,
                        referenced_ids,
                        opts.text_baseline_tolerance,
                    )
                {
                    let join_str = compute_tspan_join_separator(
                        prev_ts,
                        &cur_ts,
                        parent_x,
                        text_ctx.font_size,
                    );
                    let prev_txt = prev_ts.text_content();
                    let cur_txt = cur_ts.text_content();
                    let combined = format!("{prev_txt}{join_str}{cur_txt}");
                    prev_ts.children = vec![SvgNode::Text(combined)];
                    counters.merged_text_count += 1;
                    continue;
                }
                merged_children.push(SvgNode::Element(cur_ts));
            }
            other => merged_children.push(other),
        }
    }
    text_el.children = merged_children;

    // Step B: Unwrap `<tspan>`s that carry no distinct style or position offset relative to `<text>`,
    // OR hoist a sole `<tspan>`'s `x`/`y`/style attributes onto the parent `<text>`!
    if text_el.children.len() == 1 {
        if let SvgNode::Element(ref sole) = text_el.children[0]
            && sole.is_svg_tag("tspan")
            && sole.children.iter().all(|c| matches!(c, SvgNode::Text(_)))
            && sole
                .get_attr("id")
                .is_none_or(|id| !referenced_ids.contains(id))
            && !sole.has_attr("dx")
            && !sole.has_attr("dy")
            && !sole.has_attr("rotate")
            && sole.get_attr("x").is_none_or(|x| parse_f64(x).is_some())
            && sole.get_attr("y").is_none_or(|y| parse_f64(y).is_some())
        {
            let sole_owned = match text_el.children.pop().unwrap() {
                SvgNode::Element(e) => e,
                _ => unreachable!(),
            };
            for attr in sole_owned.attrs {
                if attr.name == "id" {
                    continue;
                }
                text_el.set_attr(attr.name, attr.value);
            }
            text_el.children = sole_owned.children;
            counters.merged_text_count += 1;
        }
    } else {
        // Unwrap inline unstyled/unpositioned `<tspan>` runs surrounded by plain text.
        let mut unwrapped = Vec::with_capacity(text_el.children.len());
        let mut did_unwrap = false;
        for child in text_el.children.drain(..) {
            if let SvgNode::Element(ts) = child {
                if ts.is_svg_tag("tspan")
                    && ts.attrs.is_empty()
                    && ts.children.iter().all(|c| matches!(c, SvgNode::Text(_)))
                {
                    unwrapped.extend(ts.children);
                    counters.merged_text_count += 1;
                    did_unwrap = true;
                    continue;
                }
                unwrapped.push(SvgNode::Element(ts));
            } else {
                unwrapped.push(child);
            }
        }
        text_el.children = unwrapped;
        if did_unwrap {
            coalesce_raw_text_nodes(&mut text_el.children);
        }
    }
}

fn coalesce_raw_text_nodes(children: &mut Vec<SvgNode>) {
    let mut out: Vec<SvgNode> = Vec::with_capacity(children.len());
    for node in children.drain(..) {
        match node {
            SvgNode::Text(t) => {
                if let Some(SvgNode::Text(prev)) = out.last_mut() {
                    prev.push_str(&t);
                } else {
                    out.push(SvgNode::Text(t));
                }
            }
            other => out.push(other),
        }
    }
    *children = out;
}

/// Strips structural XML indentation whitespace before/after/between `<tspan>` elements
/// according to SVG `xml:space="default"` rules, folding inter-tag whitespace into a single `' '`
/// when two unpositioned `<tspan>` runs rely on it for word separation.
fn normalize_inter_tspan_whitespace(children: &mut Vec<SvgNode>) {
    let has_tspan = children
        .iter()
        .any(|c| matches!(c, SvgNode::Element(e) if e.is_svg_tag("tspan")));
    if !has_tspan {
        // Trim pure newline indentation on plain `<text>\n  Label\n</text>`.
        if children.len() == 1
            && let SvgNode::Text(t) = &mut children[0]
            && t.contains(['\n', '\r'])
        {
            *t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        return;
    }

    let len = children.len();
    let mut cleaned: Vec<SvgNode> = Vec::with_capacity(len);

    for idx in 0..len {
        let is_pure_ws =
            matches!(&children[idx], SvgNode::Text(t) if t.chars().all(char::is_whitespace));
        if is_pure_ws {
            let is_first = cleaned.is_empty();
            let is_last = idx + 1 == len;
            if is_first || is_last {
                // Leading/trailing whitespace inside `<text>` around `<tspan>`s is collapsed away in SVG.
                continue;
            }
            // Between two elements: check if next `<tspan>` sets explicit `x`.
            let next_sets_x = matches!(
                children.get(idx + 1),
                Some(SvgNode::Element(ne)) if ne.is_svg_tag("tspan") && ne.has_attr("x")
            );
            if next_sets_x {
                continue;
            }
            // Otherwise, collapse inter-tspan whitespace to a single `' '` on the preceding `<tspan>` if needed.
            let next_starts_ws = match children.get(idx + 1) {
                Some(SvgNode::Element(ne)) => ne.text_content().starts_with(char::is_whitespace),
                Some(SvgNode::Text(nt)) => nt.starts_with(char::is_whitespace),
                _ => false,
            };
            if let Some(SvgNode::Element(prev_el)) = cleaned.last_mut()
                && prev_el.is_svg_tag("tspan")
                && !next_starts_ws
                && !prev_el.text_content().ends_with(char::is_whitespace)
                && let Some(SvgNode::Text(last_txt)) = prev_el.children.last_mut()
            {
                last_txt.push(' ');
            }
            continue;
        }
        cleaned.push(children[idx].clone());
    }

    *children = cleaned;
}

fn is_plain_single_run_element(el: &SvgElement, referenced_ids: &HashSet<String>) -> bool {
    if el
        .get_attr("id")
        .is_some_and(|id| referenced_ids.contains(id))
    {
        return false;
    }
    if el.has_attr("rotate") || el.has_attr("textLength") {
        return false;
    }
    if let Some(x) = el.get_attr("x")
        && parse_f64(x).is_none()
    {
        return false;
    }
    if let Some(y) = el.get_attr("y")
        && parse_f64(y).is_none()
    {
        return false;
    }
    el.children.iter().all(|c| matches!(c, SvgNode::Text(_)))
}

fn same_resolved_text_style(a: &TextStyleCtx, b: &TextStyleCtx) -> bool {
    a.font_family == b.font_family
        && (a.font_size - b.font_size).abs() <= 0.15
        && a.font_weight == b.font_weight
        && a.font_style == b.font_style
        && a.fill.eq_ignore_ascii_case(&b.fill)
        && a.text_anchor == b.text_anchor
}

fn can_merge_tspans(
    prev: &SvgElement,
    cur: &SvgElement,
    parent_x: Option<f64>,
    parent_y: Option<f64>,
    parent_ctx: &TextStyleCtx,
    referenced_ids: &HashSet<String>,
    baseline_tol: f64,
) -> bool {
    if !is_plain_single_run_element(prev, referenced_ids)
        || !is_plain_single_run_element(cur, referenced_ids)
    {
        return false;
    }
    if prev.has_attr("baseline-shift") || cur.has_attr("baseline-shift") {
        return false;
    }
    let dy_cur = cur.get_attr("dy").and_then(parse_f64).unwrap_or(0.0);
    let dx_cur = cur.get_attr("dx").and_then(parse_f64).unwrap_or(0.0);
    if dy_cur.abs() > 1e-4 || dx_cur.abs() > 0.35 * parent_ctx.font_size {
        return false;
    }

    let c1 = update_text_ctx(prev, parent_ctx);
    let c2 = update_text_ctx(cur, parent_ctx);
    if !same_resolved_text_style(&c1, &c2) {
        return false;
    }

    // Check baseline `y` agreement.
    let y1 = prev.get_attr("y").and_then(parse_f64).or(parent_y);
    let y2 = cur.get_attr("y").and_then(parse_f64).or(parent_y);
    let same_y = match (y1, y2) {
        (Some(a), Some(b)) => (a - b).abs() <= baseline_tol,
        (None, None) => true,
        (Some(_), None) => true, // `cur` naturally continues `prev`'s baseline
        (None, Some(_)) => false,
    };
    if !same_y {
        return false;
    }

    // Check horizontal `x` compatibility.
    match cur.get_attr("x").and_then(parse_f64) {
        None => true,
        Some(x2) => {
            if c1.text_anchor != "start" {
                return false;
            }
            let Some(x1) = prev.get_attr("x").and_then(parse_f64).or(parent_x) else {
                return false;
            };
            let adv = estimate_svg_text_advance(&prev.text_content(), c1.font_size);
            let gap = x2 - (x1 + adv);
            x2 >= x1 && gap >= -0.25 * c1.font_size && gap <= 0.65 * c1.font_size
        }
    }
}

fn compute_tspan_join_separator(
    prev: &SvgElement,
    cur: &SvgElement,
    parent_x: Option<f64>,
    font_size: f64,
) -> &'static str {
    let prev_txt = prev.text_content();
    let cur_txt = cur.text_content();
    if prev_txt.ends_with(char::is_whitespace) || cur_txt.starts_with(char::is_whitespace) {
        return "";
    }
    if let Some(dx) = cur.get_attr("dx").and_then(parse_f64)
        && dx >= 0.20 * font_size
    {
        return " ";
    }
    if let (Some(x1), Some(x2)) = (
        prev.get_attr("x").and_then(parse_f64).or(parent_x),
        cur.get_attr("x").and_then(parse_f64),
    ) {
        let adv = estimate_svg_text_advance(&prev_txt, font_size);
        let gap = x2 - (x1 + adv);
        if gap > 0.16 * font_size {
            return " ";
        }
    }
    ""
}

fn merge_sibling_text_elements(
    container: &mut SvgElement,
    parent_ctx: &TextStyleCtx,
    referenced_ids: &HashSet<String>,
    opts: &CleanupOptions,
    counters: &mut PipelineCounters,
) {
    let mut out: Vec<SvgNode> = Vec::with_capacity(container.children.len());

    for node in container.children.drain(..) {
        if let SvgNode::Element(cur_el) = node {
            if cur_el.is_svg_tag("text")
                && let Some(SvgNode::Element(prev_el)) = out.last_mut()
                && prev_el.is_svg_tag("text")
                && can_merge_sibling_texts(
                    prev_el,
                    &cur_el,
                    parent_ctx,
                    referenced_ids,
                    opts.text_baseline_tolerance,
                )
            {
                let c1 = update_text_ctx(prev_el, parent_ctx);
                let sep = compute_tspan_join_separator(prev_el, &cur_el, None, c1.font_size);
                let merged_str =
                    format!("{}{sep}{}", prev_el.text_content(), cur_el.text_content());
                prev_el.children = vec![SvgNode::Text(merged_str)];
                counters.merged_text_count += 1;
                continue;
            }
            out.push(SvgNode::Element(cur_el));
        } else {
            out.push(node);
        }
    }

    container.children = out;
}

fn can_merge_sibling_texts(
    prev: &SvgElement,
    cur: &SvgElement,
    parent_ctx: &TextStyleCtx,
    referenced_ids: &HashSet<String>,
    baseline_tol: f64,
) -> bool {
    if !is_plain_single_run_element(prev, referenced_ids)
        || !is_plain_single_run_element(cur, referenced_ids)
    {
        return false;
    }
    if prev.get_attr("transform") != cur.get_attr("transform") {
        return false;
    }
    if prev.get_attr("clip-path") != cur.get_attr("clip-path") {
        return false;
    }
    let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
        prev.get_attr("x").and_then(parse_f64),
        prev.get_attr("y").and_then(parse_f64),
        cur.get_attr("x").and_then(parse_f64),
        cur.get_attr("y").and_then(parse_f64),
    ) else {
        return false;
    };

    if (y1 - y2).abs() > baseline_tol {
        return false;
    }

    let c1 = update_text_ctx(prev, parent_ctx);
    let c2 = update_text_ctx(cur, parent_ctx);
    if !same_resolved_text_style(&c1, &c2) || c1.text_anchor != "start" {
        return false;
    }

    let adv = estimate_svg_text_advance(&prev.text_content(), c1.font_size);
    let gap = x2 - (x1 + adv);
    x2 >= x1 && gap >= -0.22 * c1.font_size && gap <= 0.60 * c1.font_size
}

// ============================================================================
// Step 3: Restructure (`<clipPath>` dedupe/full-bounds removal, `<defs>`, `<g>` collapse)
// ============================================================================

fn run_restructure(doc: &mut SvgDocument) {
    let viewbox = doc.resolve_viewbox();

    // 1. Identify duplicate `<clipPath>` definitions and full-viewBox `<clipPath>`s.
    let mut sig_to_canonical: HashMap<String, String> = HashMap::new();
    let mut clip_remap: HashMap<String, String> = HashMap::new();
    let mut full_bounds_clips: HashSet<String> = HashSet::new();

    index_clip_paths_for_restructure(
        &doc.root,
        viewbox,
        &mut sig_to_canonical,
        &mut clip_remap,
        &mut full_bounds_clips,
    );

    // 2. Rewrite duplicate `url(#clip_dup)` references and strip redundant full-bounds / nested clips.
    let mut active_clips = Vec::new();
    rewrite_and_strip_clips_recursive(
        &mut doc.root,
        &clip_remap,
        &full_bounds_clips,
        &mut active_clips,
        true,
    );

    // 3. Remove unreferenced `<defs>` children and empty `<defs>` elements.
    let referenced_ids = doc.collect_referenced_ids();
    prune_unused_defs_recursive(&mut doc.root, &referenced_ids);

    // 4. Collapse identity and single-child `<g>` wrappers.
    let referenced_ids = doc.collect_referenced_ids();
    collapse_groups_recursive(&mut doc.root, &referenced_ids);
}

fn index_clip_paths_for_restructure(
    el: &SvgElement,
    viewbox: Option<ViewBoxRect>,
    sig_to_canonical: &mut HashMap<String, String>,
    clip_remap: &mut HashMap<String, String>,
    full_bounds_clips: &mut HashSet<String>,
) {
    if el.is_svg_tag("clipPath")
        && let Some(id) = el.get_attr("id").filter(|s| !s.is_empty())
    {
        let elem_children: Vec<&SvgElement> = el
            .children
            .iter()
            .filter_map(|c| match c {
                SvgNode::Element(ce) => Some(ce),
                _ => None,
            })
            .collect();
        if elem_children.len() == 1 {
            let child = elem_children[0];
            if let Some((rx, ry, rw, rh)) = extract_element_rect(child, viewbox) {
                let units = el.get_attr("clipPathUnits").unwrap_or("userSpaceOnUse");
                let sig = format!("{units}:{rx:.3},{ry:.3},{rw:.3},{rh:.3}");
                if let Some(canon) = sig_to_canonical.get(&sig) {
                    if canon != id {
                        clip_remap.insert(id.to_string(), canon.clone());
                    }
                } else {
                    sig_to_canonical.insert(sig, id.to_string());
                }

                if units == "userSpaceOnUse" {
                    if let Some(vb) = viewbox
                        && vb.is_covered_by(rx, ry, rw, rh, 0.99)
                    {
                        full_bounds_clips.insert(id.to_string());
                    }
                } else if units == "objectBoundingBox"
                    && rx <= 0.005
                    && ry <= 0.005
                    && rw >= 0.995
                    && rh >= 0.995
                {
                    full_bounds_clips.insert(id.to_string());
                }
            }
        }
    }

    for child in &el.children {
        if let SvgNode::Element(ce) = child {
            index_clip_paths_for_restructure(
                ce,
                viewbox,
                sig_to_canonical,
                clip_remap,
                full_bounds_clips,
            );
        }
    }
}

fn rewrite_and_strip_clips_recursive(
    el: &mut SvgElement,
    clip_remap: &HashMap<String, String>,
    full_bounds_clips: &HashSet<String>,
    active_clips: &mut Vec<String>,
    ctm_is_identity: bool,
) {
    let local_tf_identity = el.get_attr("transform").is_none_or(is_identity_transform);
    let here_ctm_identity = ctm_is_identity && local_tf_identity;

    let mut pushed_clip = false;

    if let Some(clip_attr) = el.get_attr("clip-path").map(str::to_string)
        && let Some(cid) = extract_single_url_id(&clip_attr)
    {
        let target_id = clip_remap.get(&cid).cloned().unwrap_or_else(|| cid.clone());
        if target_id != cid {
            el.set_attr("clip-path", format!("url(#{target_id})"));
        }

        let is_redundant_full = here_ctm_identity && full_bounds_clips.contains(&target_id);
        let is_duplicate_nested = local_tf_identity && active_clips.contains(&target_id);

        if is_redundant_full || is_duplicate_nested {
            el.remove_attr("clip-path");
        } else {
            active_clips.push(target_id);
            pushed_clip = true;
        }
    }

    // If a non-identity transform occurs, previously active `userSpaceOnUse` clip IDs are in
    // an ancestor coordinate frame, so reset duplicate-matching across transformed children.
    let mut child_clips = if local_tf_identity {
        active_clips.clone()
    } else {
        Vec::new()
    };

    for child in &mut el.children {
        if let SvgNode::Element(ce) = child {
            rewrite_and_strip_clips_recursive(
                ce,
                clip_remap,
                full_bounds_clips,
                &mut child_clips,
                here_ctm_identity,
            );
        }
    }

    if pushed_clip {
        active_clips.pop();
    }
}

fn extract_single_url_id(val: &str) -> Option<String> {
    let mut set = HashSet::new();
    crate::style::extract_referenced_ids(val, &mut set);
    if set.len() == 1 {
        set.into_iter().next()
    } else {
        None
    }
}

fn prune_unused_defs_recursive(el: &mut SvgElement, referenced_ids: &HashSet<String>) {
    let mut kept = Vec::with_capacity(el.children.len());
    for child in el.children.drain(..) {
        match child {
            SvgNode::Element(mut ce) => {
                if ce.is_svg_tag("defs") {
                    ce.children.retain(|def_node| match def_node {
                        SvgNode::Element(def_el) => {
                            if def_el.is_svg_tag("style") {
                                return !def_el.text_content().trim().is_empty();
                            }
                            def_el
                                .get_attr("id")
                                .is_some_and(|id| referenced_ids.contains(id))
                        }
                        SvgNode::Comment(_) | SvgNode::Text(_) => false,
                    });
                    if ce.children.is_empty()
                        && ce
                            .get_attr("id")
                            .is_none_or(|id| !referenced_ids.contains(id))
                    {
                        continue;
                    }
                } else if ce.is_svg_tag("clipPath")
                    && ce
                        .get_attr("id")
                        .is_none_or(|id| !referenced_ids.contains(id))
                {
                    continue;
                } else {
                    prune_unused_defs_recursive(&mut ce, referenced_ids);
                }
                kept.push(SvgNode::Element(ce));
            }
            other => kept.push(other),
        }
    }
    el.children = kept;
}

fn collapse_groups_recursive(el: &mut SvgElement, referenced_ids: &HashSet<String>) {
    // Strip identity `transform` on any element.
    if el.get_attr("transform").is_some_and(is_identity_transform) {
        el.remove_attr("transform");
    }

    let mut new_children: Vec<SvgNode> = Vec::with_capacity(el.children.len());
    for child in el.children.drain(..) {
        let SvgNode::Element(mut child_el) = child else {
            new_children.push(child);
            continue;
        };

        collapse_groups_recursive(&mut child_el, referenced_ids);

        if child_el.is_svg_tag("g") {
            let group_referenced = child_el
                .get_attr("id")
                .is_some_and(|id| referenced_ids.contains(id));

            if !group_referenced {
                // Case 1: Empty `<g>` -> drop.
                if child_el.children.is_empty() {
                    continue;
                }

                // Case 2: Attribute-free `<g>` -> splice all children into parent!
                if child_el.attrs.is_empty() {
                    new_children.extend(child_el.children);
                    continue;
                }

                // Case 3: Single-child `<g>` with no `transform` / `filter` / `mask` / `clip-path`
                // (or propagating safe presentation attributes + opacity onto the sole child).
                if child_el.children.len() == 1
                    && matches!(child_el.children[0], SvgNode::Element(_))
                    && can_merge_group_into_single_child(&child_el)
                {
                    let mut sole_child = match child_el.children.pop().unwrap() {
                        SvgNode::Element(e) => e,
                        _ => unreachable!(),
                    };
                    propagate_group_attrs_to_child(&child_el, &mut sole_child);
                    new_children.push(SvgNode::Element(sole_child));
                    continue;
                }
            }
        }

        new_children.push(SvgNode::Element(child_el));
    }

    el.children = new_children;
}

fn can_merge_group_into_single_child(group: &SvgElement) -> bool {
    let Some(SvgNode::Element(child)) = group.children.first() else {
        return false;
    };
    for attr in &group.attrs {
        match attr.name.as_str() {
            "id" => {}
            "filter" | "mask" => return false,
            "clip-path" => {
                // Safe only if child has no `transform` and no `clip-path` of its own.
                if child.has_attr("clip-path") || child.has_attr("transform") {
                    return false;
                }
            }
            "transform" => {
                // Only merge non-identity group transform onto another `<g>` with no `clip-path`/`mask`/`filter`
                // so leaf shapes, text, and gradient coordinates are never altered.
                if !child.is_svg_tag("g")
                    || child.has_attr("clip-path")
                    || child.has_attr("mask")
                    || child.has_attr("filter")
                {
                    return false;
                }
            }
            "style" => return false,
            name if is_presentation_attr(name) => {}
            _ => return false,
        }
    }
    true
}

fn propagate_group_attrs_to_child(group: &SvgElement, child: &mut SvgElement) {
    for attr in &group.attrs {
        match attr.name.as_str() {
            "id" => {}
            "opacity" => {
                let g_op = parse_f64(&attr.value).unwrap_or(1.0);
                let c_op = child.get_attr("opacity").and_then(parse_f64).unwrap_or(1.0);
                let combined = (g_op * c_op).clamp(0.0, 1.0);
                if (combined - 1.0).abs() > 1e-6 {
                    child.set_attr("opacity", format_float(combined, 4));
                } else {
                    child.remove_attr("opacity");
                }
            }
            "transform" => match child.get_attr("transform").map(str::to_string) {
                Some(c_tf) => child.set_attr("transform", format!("{} {c_tf}", attr.value)),
                None => child.set_attr("transform", attr.value.clone()),
            },
            _ => {
                // Child's own presentation attribute overrides parent `<g>`.
                if !child.has_attr(&attr.name) {
                    child.set_attr(attr.name.clone(), attr.value.clone());
                }
            }
        }
    }
}

// ============================================================================
// Step 4: DedupeStyles (inline CSS -> attrs, inheritance pruning, group hoisting)
// ============================================================================

fn run_dedupe_styles(doc: &mut SvgDocument) {
    promote_inline_styles_recursive(&mut doc.root);

    // Hoist shared inheritable attributes onto `<g>` containers bottom-up first,
    // then prune redundant inherited & root-default clutter top-down!
    hoist_shared_group_attrs_recursive(&mut doc.root);

    let inherited = HashMap::new();
    prune_redundant_styles_top_down(&mut doc.root, &inherited);
}

fn promote_inline_styles_recursive(el: &mut SvgElement) {
    if let Some(style_str) = el.remove_attr("style") {
        let mut leftover_css: Vec<String> = Vec::new();
        for (prop, val) in parse_inline_style(&style_str) {
            if is_browser_only_css_prop(&prop) {
                continue;
            }
            if is_presentation_attr(&prop) {
                // Inline `style="..."` has higher CSS specificity than presentation attributes on the same element.
                el.set_attr(prop, val);
            } else {
                leftover_css.push(format!("{prop}:{val}"));
            }
        }
        if !leftover_css.is_empty() {
            el.set_attr("style", leftover_css.join(";"));
        }
    }

    // Normalize existing presentation attribute values (`#FFFFFF` -> `#ffffff`, etc.).
    for attr in &mut el.attrs {
        if is_presentation_attr(&attr.name) {
            attr.value = normalize_style_value(&attr.name, &attr.value);
        }
    }

    for child in &mut el.children {
        if let SvgNode::Element(ce) = child {
            promote_inline_styles_recursive(ce);
        }
    }
}

fn hoist_shared_group_attrs_recursive(el: &mut SvgElement) {
    for child in &mut el.children {
        if let SvgNode::Element(ce) = child {
            hoist_shared_group_attrs_recursive(ce);
        }
    }

    if !el.is_svg_tag("g") {
        return;
    }

    // Only hoist across `<g>` elements whose children are all `SvgNode::Element`s and `>= 2`.
    let elem_count = el
        .children
        .iter()
        .filter(|c| matches!(c, SvgNode::Element(_)))
        .count();
    if elem_count < 2 || elem_count != el.children.len() {
        return;
    }

    let candidate_attrs: Vec<(String, String)> = match &el.children[0] {
        SvgNode::Element(first) => first
            .attrs
            .iter()
            .filter(|a| is_inherited_attr(&a.name))
            .map(|a| (a.name.clone(), a.value.clone()))
            .collect(),
        _ => return,
    };

    for (attr_name, attr_val) in candidate_attrs {
        let shared_by_all = el.children.iter().all(|c| match c {
            SvgNode::Element(ce) => ce.get_attr(&attr_name) == Some(attr_val.as_str()),
            _ => false,
        });

        if shared_by_all {
            el.set_attr(attr_name.clone(), attr_val);
            for child in &mut el.children {
                if let SvgNode::Element(ce) = child {
                    ce.remove_attr(&attr_name);
                }
            }
        }
    }
}

fn prune_redundant_styles_top_down(el: &mut SvgElement, inherited_env: &HashMap<String, String>) {
    let mut next_env = inherited_env.clone();

    el.attrs.retain(|attr| {
        if !is_presentation_attr(&attr.name) {
            return true;
        }
        if is_default_non_inherited_attr(&attr.name, &attr.value) {
            return false;
        }
        if is_inherited_attr(&attr.name) {
            if let Some(parent_val) = inherited_env.get(&attr.name) {
                if parent_val == &attr.value {
                    return false;
                }
            } else if is_root_default_inherited_attr(&attr.name, &attr.value) {
                return false;
            }
        }
        true
    });

    for attr in &el.attrs {
        if is_inherited_attr(&attr.name) {
            next_env.insert(attr.name.clone(), attr.value.clone());
        }
    }

    for child in &mut el.children {
        if let SvgNode::Element(ce) = child {
            prune_redundant_styles_top_down(ce, &next_env);
        }
    }
}

// ============================================================================
// Step 5: SimplifyPaths (`kurbo::BezPath` + corner-preserving RDP)
// ============================================================================

fn run_simplify_paths(
    doc: &mut SvgDocument,
    opts: &CleanupOptions,
    counters: &mut PipelineCounters,
) {
    simplify_paths_recursive(&mut doc.root, opts, 1.0, counters);
}

/// `parent_scale` is the magnification applied by the `transform`s of the element's ancestors:
/// inside `scale(200)` one user unit is 200 units on the canvas, so the tolerance (and the
/// number of decimals kept) must shrink by the same factor.
fn simplify_paths_recursive(
    el: &mut SvgElement,
    opts: &CleanupOptions,
    parent_scale: f64,
    counters: &mut PipelineCounters,
) {
    let own_scale = el
        .get_attr("transform")
        .and_then(crate::style::parse_transform_to_affine)
        .map(|t| t.determinant().abs().sqrt())
        .filter(|s| s.is_finite() && *s > 1e-9)
        .unwrap_or(1.0);
    let scale = parent_scale * own_scale;
    let tolerance = opts.path_simplify_tolerance / scale;
    let extra_decimals = if scale > 1.0 {
        scale.log10().ceil() as u8
    } else {
        0
    };
    let precision = opts.float_precision.saturating_add(extra_decimals).min(8);

    if el.is_svg_tag("path") {
        if let Some(d) = el.get_attr("d").map(str::to_string)
            && let Some((new_d, stats)) =
                simplify_svg_path_data(&d, tolerance, opts.corner_angle_threshold_deg, precision)
        {
            counters.segments_before += stats.segments_before;
            counters.segments_after += stats.segments_after;
            if stats.changed {
                el.set_attr("d", new_d);
            }
            if stats.simplified {
                counters.simplified_path_count += 1;
            }
        }
    } else if el.is_svg_tag("polyline") || el.is_svg_tag("polygon") {
        let is_closed = el.is_svg_tag("polygon");
        if let Some(pts) = el.get_attr("points").map(str::to_string)
            && let Some((new_pts, stats)) =
                simplify_svg_points_attr(&pts, is_closed, tolerance, precision)
        {
            counters.segments_before += stats.segments_before;
            counters.segments_after += stats.segments_after;
            if stats.changed {
                el.set_attr("points", new_pts);
            }
            if stats.simplified {
                counters.simplified_path_count += 1;
            }
        }
    }

    for child in &mut el.children {
        if let SvgNode::Element(ce) = child {
            simplify_paths_recursive(ce, opts, scale, counters);
        }
    }
}
