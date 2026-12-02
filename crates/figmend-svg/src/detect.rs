use std::collections::{HashMap, HashSet};

use kurbo::{Affine, Point, Rect, Shape};
use serde::{Deserialize, Serialize};

use crate::ast::{SvgDocument, SvgElement, SvgNode, ViewBoxRect};
use crate::error::Result;
use crate::path_ops::{
    analyze_bezpath, bezpath_as_axis_aligned_rect, parse_svg_path_to_bezpath, parse_svg_points,
};
use crate::style::{
    affine_avg_scale, canonical_font_key, is_unit_zero, is_white_paint, is_zero_length,
    length_to_px, parse_f64, parse_inline_style, parse_transform_to_affine,
};

/// Severity level for a detected AI-SVG pathology.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    Info,
    Warning,
    Error,
}

/// Categories of AI-generated or broken-export SVG pathologies detected by [`detect_issues`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    /// `<image href="data:image/..."` or `xlink:href="data:image/..."` raster disguised inside SVG.
    EmbeddedBase64Raster,
    /// Full-bounds no-op `<clipPath>`, duplicate `<clipPath>` definitions, or nested clip-path abuse.
    RedundantClipPath,
    /// Unreferenced definitions or empty `<defs>` blocks.
    UnusedDefs,
    /// `<path>`/`<polyline>`/`<polygon>` made of dense micro-segments (`< 0.5 px`) or jitter chains.
    MicroSegmentedStroke,
    /// Invisible element (`opacity="0"`, `display="none"`, `fill="none" stroke="none"`, or zero size).
    InvisibleElement,
    /// Full-viewBox opaque background `<rect>` wrapper (`#fff` / `white` covering artboard).
    FullPageBackgroundRect,
    /// Per-glyph or per-word fragmented `<text>` / `<tspan>` runs on a shared baseline.
    SplitTextFragments,
    /// Garbled/mojibake characters or AI-hallucinated gibberish text sequences.
    SuspiciousGibberishText,
    /// ASCII hyphen-minus `U+002D` (`-`) used on negative numeric labels instead of `U+2212` (`−`).
    AsciiMinusInNumericLabel,
    /// Cluster of small glyph-like `<path>` outlines aligned along horizontal baselines with 0 live `<text>`.
    OutlinedTextCluster,
}

/// A single pathology finding inside an SVG document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SvgIssue {
    pub kind: IssueKind,
    pub severity: IssueSeverity,
    /// Element `id` or XPath-like location (`svg/g[1]/path[3]`) for diagnostics.
    pub target: String,
    pub message: String,
}

/// Structured report returned by [`detect_issues`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SvgIssueReport {
    pub issues: Vec<SvgIssue>,
    pub node_count: usize,
    pub element_count: usize,
    pub byte_size: usize,
    pub live_text_count: usize,
    pub path_count: usize,
}

impl SvgIssueReport {
    /// Returns `true` if at least one issue of `kind` was detected.
    pub fn has_issue(&self, kind: IssueKind) -> bool {
        self.issues.iter().any(|i| i.kind == kind)
    }

    /// Counts issues matching `kind`.
    pub fn count_by_kind(&self, kind: IssueKind) -> usize {
        self.issues.iter().filter(|i| i.kind == kind).count()
    }
}

#[derive(Clone)]
struct InheritedContext {
    ctm: Affine,
    fill: String,
    stroke: String,
    stroke_width: f64,
    font_family: String,
    font_size: f64,
    active_clips: Vec<String>,
    in_defs: bool,
}

impl Default for InheritedContext {
    fn default() -> Self {
        Self {
            ctm: Affine::IDENTITY,
            fill: "#000000".to_string(),
            stroke: "none".to_string(),
            stroke_width: 1.0,
            font_family: "sans-serif".to_string(),
            font_size: 12.0,
            active_clips: Vec::new(),
            in_defs: false,
        }
    }
}

#[derive(Clone, Debug)]
struct GlyphPathCandidate {
    bbox: Rect,
    subpaths: usize,
}

/// Inspects an SVG document string for common AI-SVG and plot-export pathologies without mutating it.
pub fn detect_issues(svg_data: &str) -> Result<SvgIssueReport> {
    let doc = SvgDocument::parse(svg_data)?;
    Ok(detect_issues_in_doc(&doc, svg_data.len()))
}

/// Runs pathology detection directly on a parsed [`SvgDocument`].
pub fn detect_issues_in_doc(doc: &SvgDocument, byte_size: usize) -> SvgIssueReport {
    let viewbox = doc.resolve_viewbox();
    let referenced_ids = doc.collect_referenced_ids();

    // Index all `<clipPath>` elements by ID -> canonical shape signature & full-bounds status.
    let mut clip_signatures: HashMap<String, String> = HashMap::new();
    let mut full_bounds_clips: HashSet<String> = HashSet::new();
    let mut issues = Vec::new();

    collect_clip_paths(
        &doc.root,
        viewbox,
        &mut clip_signatures,
        &mut full_bounds_clips,
        &mut issues,
    );

    // Flag duplicate `<clipPath>` definitions sharing identical geometry.
    let mut sig_to_ids: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, sig) in &clip_signatures {
        if !sig.is_empty() {
            sig_to_ids
                .entry(sig.as_str())
                .or_default()
                .push(id.as_str());
        }
    }
    for ids in sig_to_ids.values() {
        if ids.len() >= 2 {
            let mut sorted_ids = ids.clone();
            sorted_ids.sort_unstable();
            issues.push(SvgIssue {
                kind: IssueKind::RedundantClipPath,
                severity: IssueSeverity::Warning,
                target: format!("#{}", sorted_ids[0]),
                message: format!(
                    "{} duplicate <clipPath> definitions share identical geometry ({})",
                    sorted_ids.len(),
                    sorted_ids
                        .iter()
                        .take(4)
                        .map(|s| format!("#{s}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }
    }

    let mut glyph_candidates = Vec::new();
    let ctx = InheritedContext::default();
    walk_element(
        &doc.root,
        "svg",
        0,
        &ctx,
        viewbox,
        &referenced_ids,
        &full_bounds_clips,
        &mut glyph_candidates,
        &mut issues,
    );

    // Heuristic outlined-text cluster detection when zero live `<text>` elements exist.
    let live_text_count = doc.live_text_count();
    if live_text_count == 0 && glyph_candidates.len() >= 4 {
        detect_outlined_text_clusters(&glyph_candidates, viewbox, &mut issues);
    }

    SvgIssueReport {
        issues,
        node_count: doc.node_count(),
        element_count: doc.element_count(),
        byte_size,
        live_text_count,
        path_count: doc.path_count(),
    }
}

fn element_prop_map(el: &SvgElement) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for attr in &el.attrs {
        if attr.name != "style" {
            map.insert(attr.name.clone(), attr.value.trim().to_string());
        }
    }
    if let Some(style) = el.get_attr("style") {
        for (k, v) in parse_inline_style(style) {
            map.insert(k, v);
        }
    }
    map
}

fn target_label(el: &SvgElement, path: &str) -> String {
    if let Some(id) = el.get_attr("id").filter(|s| !s.is_empty()) {
        format!("{}#{id}", el.tag)
    } else {
        path.to_string()
    }
}

fn collect_clip_paths(
    el: &SvgElement,
    viewbox: Option<ViewBoxRect>,
    clip_signatures: &mut HashMap<String, String>,
    full_bounds_clips: &mut HashSet<String>,
    issues: &mut Vec<SvgIssue>,
) {
    if el.is_svg_tag("clipPath") {
        let id_opt = el.get_attr("id").map(str::to_string);
        // Nested `<clipPath>` inside `<clipPath>` or `clip-path` attr on `<clipPath>` itself
        let has_nested_clip = el.has_attr("clip-path")
            || el.children.iter().any(|c| {
                matches!(c, SvgNode::Element(ce) if ce.is_svg_tag("clipPath") || ce.has_attr("clip-path"))
            });
        if has_nested_clip {
            issues.push(SvgIssue {
                kind: IssueKind::RedundantClipPath,
                severity: IssueSeverity::Warning,
                target: target_label(el, "clipPath"),
                message: "nested <clipPath> clipping chain detected".to_string(),
            });
        }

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
                let sig = format!("{units}:{rx:.2},{ry:.2},{rw:.2},{rh:.2}");
                if let Some(ref id) = id_opt {
                    clip_signatures.insert(id.clone(), sig);
                }
                if units == "userSpaceOnUse" {
                    if let Some(vb) = viewbox
                        && vb.is_covered_by(rx, ry, rw, rh, 0.985)
                    {
                        if let Some(ref id) = id_opt {
                            full_bounds_clips.insert(id.clone());
                        }
                        issues.push(SvgIssue {
                            kind: IssueKind::RedundantClipPath,
                            severity: IssueSeverity::Warning,
                            target: target_label(el, "clipPath"),
                            message: format!(
                                "<clipPath> rectangle ({rw:.1}x{rh:.1}) covers the full viewBox ({:.1}x{:.1})",
                                vb.width, vb.height
                            ),
                        });
                    }
                } else if units == "objectBoundingBox"
                    && rx <= 0.01
                    && ry <= 0.01
                    && rw >= 0.99
                    && rh >= 0.99
                {
                    if let Some(ref id) = id_opt {
                        full_bounds_clips.insert(id.clone());
                    }
                    issues.push(SvgIssue {
                        kind: IssueKind::RedundantClipPath,
                        severity: IssueSeverity::Warning,
                        target: target_label(el, "clipPath"),
                        message: "<clipPath> covers 100% of objectBoundingBox".to_string(),
                    });
                }
            }
        }
    }

    for child in &el.children {
        if let SvgNode::Element(ce) = child {
            collect_clip_paths(ce, viewbox, clip_signatures, full_bounds_clips, issues);
        }
    }
}

pub(crate) fn extract_element_rect(
    el: &SvgElement,
    viewbox: Option<ViewBoxRect>,
) -> Option<(f64, f64, f64, f64)> {
    if let Some(tf) = el.get_attr("transform") {
        let aff = parse_transform_to_affine(tf)?;
        let c = aff.as_coeffs();
        if (c[0] - 1.0).abs() > 1e-4
            || c[1].abs() > 1e-4
            || c[2].abs() > 1e-4
            || (c[3] - 1.0).abs() > 1e-4
        {
            return None;
        }
        if c[4].abs() > 1e-4 || c[5].abs() > 1e-4 {
            return None;
        }
    }
    if el.is_svg_tag("rect") {
        let vb_w = viewbox.map(|v| v.width);
        let vb_h = viewbox.map(|v| v.height);
        let x = el
            .get_attr("x")
            .and_then(|s| length_to_px(s, vb_w))
            .unwrap_or(0.0);
        let y = el
            .get_attr("y")
            .and_then(|s| length_to_px(s, vb_h))
            .unwrap_or(0.0);
        let w = el.get_attr("width").and_then(|s| length_to_px(s, vb_w))?;
        let h = el.get_attr("height").and_then(|s| length_to_px(s, vb_h))?;
        return Some((x, y, w, h));
    }
    if el.is_svg_tag("path") {
        let d = el.get_attr("d")?;
        let bp = parse_svg_path_to_bezpath(d)?;
        return bezpath_as_axis_aligned_rect(&bp);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn walk_element(
    el: &SvgElement,
    dom_path: &str,
    depth: usize,
    parent_ctx: &InheritedContext,
    viewbox: Option<ViewBoxRect>,
    referenced_ids: &HashSet<String>,
    full_bounds_clips: &HashSet<String>,
    glyph_candidates: &mut Vec<GlyphPathCandidate>,
    issues: &mut Vec<SvgIssue>,
) {
    let props = element_prop_map(el);
    let mut ctx = parent_ctx.clone();

    if el.is_svg_tag("defs")
        || el.is_svg_tag("clipPath")
        || el.is_svg_tag("mask")
        || el.is_svg_tag("marker")
        || el.is_svg_tag("pattern")
        || el.is_svg_tag("symbol")
    {
        ctx.in_defs = true;
    }

    if let Some(tf) = props.get("transform")
        && let Some(aff) = parse_transform_to_affine(tf)
    {
        ctx.ctm *= aff;
    }
    if let Some(fill) = props.get("fill") {
        ctx.fill = fill.clone();
    }
    if let Some(stroke) = props.get("stroke") {
        ctx.stroke = stroke.clone();
    }
    if let Some(sw) = props
        .get("stroke-width")
        .and_then(|s| length_to_px(s, None))
    {
        ctx.stroke_width = sw;
    }
    if let Some(ff) = props.get("font-family") {
        ctx.font_family = canonical_font_key(ff);
    }
    if let Some(fs) = props.get("font-size").and_then(|s| length_to_px(s, None))
        && fs > 0.0
    {
        ctx.font_size = fs;
    }

    let loc = target_label(el, dom_path);

    // 1. Embedded base64 raster check (`<image href="data:image/..."` or inline style data URI).
    if el.is_svg_tag("image")
        && let Some(href) = el.get_href()
    {
        let trimmed = href.trim_start();
        if trimmed.len() >= 11 && trimmed[..11].eq_ignore_ascii_case("data:image/") {
            let approx_bytes = (trimmed.len().saturating_sub(22) * 3) / 4;
            issues.push(SvgIssue {
                kind: IssueKind::EmbeddedBase64Raster,
                severity: IssueSeverity::Error,
                target: loc.clone(),
                message: format!(
                    "embedded base64 raster <image> (~{approx_bytes} bytes); SVG is wrapping pixels instead of vector geometry"
                ),
            });
        }
    }
    for attr in &el.attrs {
        if attr.name != "href" && attr.name != "xlink:href" {
            let lower = attr.value.to_ascii_lowercase();
            if lower.contains("data:image/") {
                issues.push(SvgIssue {
                    kind: IssueKind::EmbeddedBase64Raster,
                    severity: IssueSeverity::Error,
                    target: loc.clone(),
                    message: format!(
                        "attribute '{}' embeds an inline data:image/* raster URI",
                        attr.name
                    ),
                });
            }
        }
    }

    // 2. Unused `<defs>` and nested `clip-path` abuse.
    if el.is_svg_tag("defs") {
        let elem_children: Vec<&SvgElement> = el
            .children
            .iter()
            .filter_map(|c| match c {
                SvgNode::Element(ce) => Some(ce),
                _ => None,
            })
            .collect();
        if elem_children.is_empty() {
            issues.push(SvgIssue {
                kind: IssueKind::UnusedDefs,
                severity: IssueSeverity::Info,
                target: loc.clone(),
                message: "empty <defs> element".to_string(),
            });
        } else {
            for def_child in elem_children {
                if def_child.is_svg_tag("style") {
                    continue;
                }
                match def_child.get_attr("id") {
                    Some(id) if !id.is_empty() => {
                        if !referenced_ids.contains(id) {
                            issues.push(SvgIssue {
                                kind: IssueKind::UnusedDefs,
                                severity: IssueSeverity::Warning,
                                target: format!("{}#{id}", def_child.tag),
                                message: format!(
                                    "definition <{} id=\"{id}\"> is never referenced",
                                    def_child.tag
                                ),
                            });
                        }
                    }
                    _ => {
                        issues.push(SvgIssue {
                            kind: IssueKind::UnusedDefs,
                            severity: IssueSeverity::Warning,
                            target: def_child.tag.clone(),
                            message: format!(
                                "definition <{}> inside <defs> has no id and cannot be referenced",
                                def_child.tag
                            ),
                        });
                    }
                }
            }
        }
    }

    if let Some(clip_val) = props.get("clip-path") {
        let mut clip_ids = HashSet::new();
        crate::style::extract_referenced_ids(clip_val, &mut clip_ids);
        for cid in clip_ids {
            if ctx.active_clips.contains(&cid)
                || (!ctx.active_clips.is_empty() && full_bounds_clips.contains(&cid))
            {
                issues.push(SvgIssue {
                    kind: IssueKind::RedundantClipPath,
                    severity: IssueSeverity::Warning,
                    target: loc.clone(),
                    message: format!(
                        "redundant nested clip-path url(#{cid}) inside active clip stack {:?}",
                        ctx.active_clips
                    ),
                });
            }
            ctx.active_clips.push(cid);
        }
    }

    // 3 & 4. Invisible shapes, full-artboard background rectangles, and micro-segmented strokes.
    if !ctx.in_defs {
        let is_invisible = check_invisible_element(el, &props, &ctx, viewbox);
        if let Some(ref reason) = is_invisible {
            issues.push(SvgIssue {
                kind: IssueKind::InvisibleElement,
                severity: IssueSeverity::Warning,
                target: loc.clone(),
                message: reason.clone(),
            });
        } else if depth <= 2 {
            // Check full-artboard opaque white background `<rect>` (or rectangular `<path>`).
            if let (Some(vb), Some((rx, ry, rw, rh))) = (viewbox, extract_element_rect(el, viewbox))
            {
                let stroke_none =
                    ctx.stroke.eq_ignore_ascii_case("none") || ctx.stroke_width <= 1e-6;
                let fill_op_opaque = props.get("fill-opacity").is_none_or(|v| !is_unit_zero(v));
                let op_opaque = props.get("opacity").is_none_or(|v| !is_unit_zero(v));
                if stroke_none
                    && fill_op_opaque
                    && op_opaque
                    && is_white_paint(&ctx.fill)
                    && vb.is_covered_by(rx, ry, rw, rh, 0.98)
                {
                    issues.push(SvgIssue {
                        kind: IssueKind::FullPageBackgroundRect,
                        severity: IssueSeverity::Warning,
                        target: loc.clone(),
                        message: format!(
                            "full-artboard opaque white background <{}> ({rw:.1}x{rh:.1}) covers viewBox",
                            el.tag
                        ),
                    });
                }
            }
        }

        let scale = affine_avg_scale(ctx.ctm);
        if el.is_svg_tag("path") {
            if let Some(d) = el.get_attr("d")
                && let Some(bp) = parse_svg_path_to_bezpath(d)
            {
                let metrics = analyze_bezpath(&bp, scale);
                if is_micro_segmented(&metrics) {
                    issues.push(SvgIssue {
                        kind: IssueKind::MicroSegmentedStroke,
                        severity: IssueSeverity::Warning,
                        target: loc.clone(),
                        message: format!(
                            "<path> has {} segments ({} micro-segments < 0.5 px, {:.0}% RDP-reducible)",
                            metrics.segment_count,
                            metrics.micro_segments_under_half_px,
                            metrics.rdp_reducible_ratio * 100.0
                        ),
                    });
                }

                // Record candidate glyph contours for heuristic outlined-text detection.
                if is_invisible.is_none()
                    && metrics.segment_count >= 3
                    && metrics.segment_count <= 180
                {
                    let transformed_bp = ctx.ctm * (&bp);
                    let bbox = transformed_bp.bounding_box();
                    let h = bbox.height();
                    let w = bbox.width();
                    let max_h = viewbox.map_or(100.0, |vb| (vb.height * 0.25).min(90.0));
                    if h >= 2.0
                        && h <= max_h
                        && w >= 0.35
                        && w <= h * 2.2
                        && (!ctx.fill.eq_ignore_ascii_case("none") || ctx.stroke_width <= 2.0)
                    {
                        glyph_candidates.push(GlyphPathCandidate {
                            bbox,
                            subpaths: metrics.subpath_count,
                        });
                    }
                }
            }
        } else if (el.is_svg_tag("polyline") || el.is_svg_tag("polygon"))
            && let Some(pts_str) = el.get_attr("points")
            && let Some(pts) = parse_svg_points(pts_str)
        {
            let mut bp = kurbo::BezPath::new();
            if let Some(&first) = pts.first() {
                bp.move_to(first);
                for &p in &pts[1..] {
                    bp.line_to(p);
                }
                if el.is_svg_tag("polygon") {
                    bp.close_path();
                }
            }
            let metrics = analyze_bezpath(&bp, scale);
            if is_micro_segmented(&metrics) {
                issues.push(SvgIssue {
                    kind: IssueKind::MicroSegmentedStroke,
                    severity: IssueSeverity::Warning,
                    target: loc.clone(),
                    message: format!(
                        "<{}> has {} segments ({} micro-segments < 0.5 px, {:.0}% RDP-reducible)",
                        el.tag,
                        metrics.segment_count,
                        metrics.micro_segments_under_half_px,
                        metrics.rdp_reducible_ratio * 100.0
                    ),
                });
            }
        }

        // 5. Text pathologies inside `<text>`: split `<tspan>`s, gibberish, and ASCII minus.
        if el.is_svg_tag("text") {
            inspect_text_element(el, &loc, &ctx, issues);
        }

        // Check sibling `<text>` runs that are fragmented across adjacent `<text>` elements.
        inspect_sibling_text_fragments(el, &ctx, issues);
    }

    let mut tag_counts: HashMap<&str, usize> = HashMap::new();
    for child in &el.children {
        if let SvgNode::Element(child_el) = child {
            let idx = tag_counts.entry(child_el.tag.as_str()).or_insert(0);
            *idx += 1;
            let child_path = format!("{dom_path}/{}[{idx}]", child_el.tag);
            walk_element(
                child_el,
                &child_path,
                depth + 1,
                &ctx,
                viewbox,
                referenced_ids,
                full_bounds_clips,
                glyph_candidates,
                issues,
            );
        }
    }
}

fn is_micro_segmented(m: &crate::path_ops::PathMetrics) -> bool {
    if m.micro_segments_under_half_px >= 20 {
        return true;
    }
    if m.segment_count >= 80
        && (m.micro_segments_under_half_px as f64 / m.segment_count as f64 >= 0.35
            || m.rdp_reducible_ratio >= 0.70)
    {
        return true;
    }
    false
}

fn check_invisible_element(
    el: &SvgElement,
    props: &HashMap<String, String>,
    ctx: &InheritedContext,
    viewbox: Option<ViewBoxRect>,
) -> Option<String> {
    if el.is_svg_tag("svg") || el.is_svg_tag("defs") || el.is_svg_tag("style") {
        return None;
    }
    if props
        .get("display")
        .is_some_and(|v| v.eq_ignore_ascii_case("none"))
    {
        return Some(format!("<{}> has display=\"none\"", el.tag));
    }
    if props
        .get("visibility")
        .is_some_and(|v| v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse"))
    {
        return Some(format!("<{}> has visibility=\"hidden\"", el.tag));
    }
    if props.get("opacity").is_some_and(|v| is_unit_zero(v)) {
        return Some(format!("<{}> has opacity=\"0\"", el.tag));
    }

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
            return Some("<rect> has zero width or height".to_string());
        }
    }

    let is_paintable_leaf = matches!(
        el.tag.as_str(),
        "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path"
    );
    if is_paintable_leaf {
        let has_markers = props.contains_key("marker-start")
            || props.contains_key("marker-mid")
            || props.contains_key("marker-end");
        let fill_invisible = ctx.fill.eq_ignore_ascii_case("none")
            || props.get("fill-opacity").is_some_and(|v| is_unit_zero(v))
            || el.is_svg_tag("line");
        let stroke_invisible = ctx.stroke.eq_ignore_ascii_case("none")
            || ctx.stroke_width <= 1e-6
            || props.get("stroke-opacity").is_some_and(|v| is_unit_zero(v));

        if fill_invisible && stroke_invisible && !has_markers {
            return Some(format!(
                "<{}> has neither visible fill nor visible stroke (fill=\"{}\", stroke=\"{}\")",
                el.tag, ctx.fill, ctx.stroke
            ));
        }
    }

    None
}

fn inspect_text_element(
    el: &SvgElement,
    loc: &str,
    ctx: &InheritedContext,
    issues: &mut Vec<SvgIssue>,
) {
    let tspans: Vec<&SvgElement> = el
        .children
        .iter()
        .filter_map(|c| match c {
            SvgNode::Element(ce) if ce.is_svg_tag("tspan") => Some(ce),
            _ => None,
        })
        .collect();

    // Per-character x-coordinate array on `<text x="10 18 26 ...">` or `<tspan x="10 18 26">`.
    let has_multi_x = el.get_attr("x").is_some_and(|x| {
        x.split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|t| !t.is_empty())
            .count()
            >= 3
    }) || tspans.iter().any(|ts| {
        ts.get_attr("x").is_some_and(|x| {
            x.split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|t| !t.is_empty())
                .count()
                >= 3
        })
    });

    if has_multi_x {
        issues.push(SvgIssue {
            kind: IssueKind::SplitTextFragments,
            severity: IssueSeverity::Warning,
            target: loc.to_string(),
            message: "<text>/<tspan> uses per-glyph x-coordinate array positioning".to_string(),
        });
    } else if tspans.len() >= 2 {
        let parent_y = el.get_attr("y").and_then(parse_f64);
        let mut same_baseline_pairs = 0usize;
        for pair in tspans.windows(2) {
            let y1 = pair[0].get_attr("y").and_then(parse_f64).or(parent_y);
            let y2 = pair[1].get_attr("y").and_then(parse_f64).or(parent_y);
            let dy2 = pair[1].get_attr("dy").and_then(parse_f64).unwrap_or(0.0);
            let same_y = match (y1, y2) {
                (Some(a), Some(b)) => (a - b).abs() <= 1.0 && dy2.abs() <= 0.5,
                (None, None) => dy2.abs() <= 0.5,
                _ => false,
            };
            if same_y {
                same_baseline_pairs += 1;
            }
        }
        if same_baseline_pairs > 0 {
            issues.push(SvgIssue {
                kind: IssueKind::SplitTextFragments,
                severity: IssueSeverity::Warning,
                target: loc.to_string(),
                message: format!(
                    "<text> is fragmented into {} <tspan> elements along a shared baseline",
                    tspans.len()
                ),
            });
        }
    }

    let full_text = el.text_content();
    let trimmed = full_text.trim();
    if trimmed.is_empty() {
        return;
    }

    if let Some(reason) = detect_gibberish_or_mojibake(trimmed) {
        issues.push(SvgIssue {
            kind: IssueKind::SuspiciousGibberishText,
            severity: IssueSeverity::Warning,
            target: loc.to_string(),
            message: format!("suspicious text \"{trimmed}\": {reason}"),
        });
    }

    if contains_ascii_minus_number(trimmed) {
        issues.push(SvgIssue {
            kind: IssueKind::AsciiMinusInNumericLabel,
            severity: IssueSeverity::Info,
            target: loc.to_string(),
            message: format!(
                "numeric label \"{trimmed}\" uses ASCII hyphen '-' (U+002D) instead of true minus '−' (U+2212) (font-size {:.1}px)",
                ctx.font_size
            ),
        });
    }
}

fn inspect_sibling_text_fragments(
    parent: &SvgElement,
    ctx: &InheritedContext,
    issues: &mut Vec<SvgIssue>,
) {
    let mut prev_info: Option<(f64, f64, f64, String, String, String)> = None;
    let mut reported_in_parent = false;

    for child in &parent.children {
        let SvgNode::Element(el) = child else {
            continue;
        };
        if !el.is_svg_tag("text") {
            prev_info = None;
            continue;
        }
        let props = element_prop_map(el);
        let Some(x) = props.get("x").and_then(|s| parse_f64(s)) else {
            prev_info = None;
            continue;
        };
        let Some(y) = props.get("y").and_then(|s| parse_f64(s)) else {
            prev_info = None;
            continue;
        };
        let fs = props
            .get("font-size")
            .and_then(|s| length_to_px(s, None))
            .unwrap_or(ctx.font_size);
        let ff = props
            .get("font-family")
            .map(|s| canonical_font_key(s))
            .unwrap_or_else(|| ctx.font_family.clone());
        let fill = props
            .get("fill")
            .cloned()
            .unwrap_or_else(|| ctx.fill.clone());
        let text = el.text_content();
        let adv = estimate_svg_text_advance(&text, fs);

        if let Some((px, py, p_end, ref p_ff, ref p_fill, ref p_txt)) = prev_info {
            let same_baseline = (y - py).abs() <= 1.0;
            let same_style = ff == *p_ff && fill.eq_ignore_ascii_case(p_fill);
            let gap = x - p_end;
            if !reported_in_parent
                && same_baseline
                && same_style
                && x >= px
                && gap >= -0.3 * fs
                && gap <= 0.75 * fs
            {
                issues.push(SvgIssue {
                    kind: IssueKind::SplitTextFragments,
                    severity: IssueSeverity::Warning,
                    target: target_label(el, "text"),
                    message: format!(
                        "adjacent sibling <text> elements (\"{p_txt}\" + \"{text}\") split a single baseline run"
                    ),
                });
                reported_in_parent = true;
            }
        }

        prev_info = Some((x, y, x + adv, ff, fill, text));
    }
}

/// Estimates horizontal advance width of `text` in pixels for SVG font-size `font_size_px`,
/// calibrated to exact `Arial` / `Liberation Sans` per-em character widths.
pub fn estimate_svg_text_advance(text: &str, font_size_px: f64) -> f64 {
    let mut em_sum = 0.0_f64;
    for ch in text.chars() {
        let w = match ch {
            'i' | 'l' | '\'' => 0.222,
            ' ' | '\t' | 'I' | 'j' | 'f' | 't' | '!' | '.' | ',' | ':' | ';' | '|' => 0.278,
            'r' | '(' | ')' | '[' | ']' | '-' => 0.333,
            's' | 'z' | 'c' | 'v' | 'x' | 'y' | 'k' | 'J' => 0.500,
            'a'
            | 'b'
            | 'd'
            | 'e'
            | 'g'
            | 'h'
            | 'n'
            | 'o'
            | 'p'
            | 'q'
            | 'u'
            | 'L'
            | 'F'
            | 'E'
            | '0'..='9' => 0.556,
            'T' | 'Z' => 0.611,
            'A' | 'B' | 'C' | 'K' | 'P' | 'S' | 'V' | 'X' | 'Y' => 0.667,
            'D' | 'H' | 'N' | 'R' | 'U' => 0.722,
            'G' | 'O' | 'Q' => 0.778,
            'm' | 'M' => 0.833,
            'w' => 0.722,
            'W' => 0.944,
            '+' | '=' | '−' | '±' | '<' | '>' | '~' => 0.584,
            '%' => 0.889,
            _ if ch.is_ascii() => 0.556,
            _ => 0.611,
        };
        em_sum += w;
    }
    em_sum * font_size_px
}

/// Detects corrupted UTF-8 mojibake, replacement characters, private-use tofu,
/// mixed-script homoglyph corruption, or AI-hallucinated gibberish character sequences.
pub fn detect_gibberish_or_mojibake(text: &str) -> Option<String> {
    if text.contains('\u{FFFD}') {
        return Some("contains Unicode replacement character U+FFFD".to_string());
    }
    if text.chars().any(|c| {
        ('\u{E000}'..='\u{F8FF}').contains(&c)
            || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    }) {
        return Some("contains private-use or non-printable control characters".to_string());
    }

    // Classic UTF-8-decoded-as-Latin-1 mojibake sequences in scientific SVGs.
    const MOJIBAKE_PATTERNS: &[&str] = &[
        "Ã±", "Ã¼", "Ã¶", "Ã¤", "Ã©", "â€”", "â€“", "âˆ’", "â€™", "â€œ", "Î¼", "Î”", "Â±", "Â°",
        "Âµ",
    ];
    for pat in MOJIBAKE_PATTERNS {
        if text.contains(pat) {
            return Some(format!(
                "contains UTF-8/Latin-1 mojibake sequence \"{pat}\""
            ));
        }
    }

    // Inspect individual word tokens for AI-hallucinated gibberish while whitelisting scientific terms.
    for raw_token in text.split_whitespace() {
        let token = raw_token.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | ',' | '.' | ':' | ';' | '"' | '\'' | '/'
            )
        });
        if token.len() < 4 || token.starts_with("http") || token.starts_with('#') {
            continue;
        }

        // Mixed Latin + Cyrillic homoglyphs inside a single word (classic AI font/OCR corruption).
        let has_latin = token.chars().any(|c| c.is_ascii_alphabetic());
        let has_cyrillic = token
            .chars()
            .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
        if has_latin && has_cyrillic {
            return Some(format!(
                "mixed Latin and Cyrillic homoglyphs in token \"{token}\""
            ));
        }

        // Triple identical letter runs inside non-Roman-numeral words (e.g. "Tttitle", "Axxisss").
        let alpha_only: Vec<char> = token.chars().collect();
        if alpha_only.len() >= 5 && !is_roman_numeral(token) {
            let mut run_len = 1usize;
            for i in 1..alpha_only.len() {
                if alpha_only[i].is_ascii_alphabetic()
                    && alpha_only[i].eq_ignore_ascii_case(&alpha_only[i - 1])
                {
                    run_len += 1;
                    if run_len >= 3 {
                        return Some(format!(
                            "repeated triple-character glitch in token \"{token}\""
                        ));
                    }
                } else {
                    run_len = 1;
                }
            }
        }

        // Impossible ASCII consonant smash (>= 6 consecutive consonants with no vowels,
        // excluding uppercase/scientific acronyms like CRISPR, ddPCR, scRNA).
        let has_lowercase = token.chars().any(|c| c.is_ascii_lowercase());
        if has_lowercase && !is_scientific_abbreviation(token) {
            let mut cons_run = 0usize;
            for ch in token.chars() {
                if ch.is_ascii_alphabetic() {
                    if matches!(ch.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y') {
                        cons_run = 0;
                    } else {
                        cons_run += 1;
                        if cons_run >= 6 {
                            return Some(format!(
                                "unpronounceable 6+ consonant cluster in token \"{token}\""
                            ));
                        }
                    }
                } else {
                    cons_run = 0;
                }
            }
        }
    }

    None
}

fn is_roman_numeral(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| matches!(c, 'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M' | 'i' | 'v' | 'x'))
}

fn is_scientific_abbreviation(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "mrna"
            | "sirna"
            | "shrna"
            | "scrna"
            | "lncrna"
            | "snrna"
            | "trna"
            | "rrna"
            | "crispr"
            | "dntp"
            | "dntps"
            | "ddpcr"
            | "qrt-pcr"
            | "rt-qpcr"
            | "sds-page"
            | "nadph"
            | "nadh"
    )
}

/// Returns `true` if `text` contains an ASCII hyphen-minus `'-'` (`U+002D`) acting as a unary
/// minus sign on a negative number or exponent (`-5`, `-0.25`, `10^-3`, `r = -0.82`).
pub fn contains_ascii_minus_number(text: &str) -> bool {
    replace_ascii_minus_in_numbers(text) != text
}

/// Converts ASCII hyphen-minus `'-'` (`U+002D`) before negative numeric values into
/// Unicode true minus `'−'` (`U+2212`), while leaving hyphenated words (`IL-6`, `COVID-19`,
/// `sans-serif`, `T-cell`) and numeric ranges (`10-20`) untouched.
pub fn replace_ascii_minus_in_numbers(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 4);

    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '-' {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = chars.get(i + 1).copied();
            let next2 = chars.get(i + 2).copied();

            let preceded_by_unary_boundary = match prev {
                None => true,
                Some(p) => {
                    p.is_whitespace()
                        || matches!(
                            p,
                            '(' | '['
                                | '{'
                                | '='
                                | ','
                                | ':'
                                | ';'
                                | '<'
                                | '>'
                                | '≈'
                                | '≤'
                                | '≥'
                                | '±'
                                | '^'
                                | '/'
                                | '*'
                                | '×'
                        )
                }
            };

            let followed_by_number = match (next, next2) {
                (Some(n), _) if n.is_ascii_digit() => true,
                (Some('.'), Some(n2)) if n2.is_ascii_digit() => true,
                _ => false,
            };

            if preceded_by_unary_boundary && followed_by_number {
                out.push('\u{2212}');
                continue;
            }
        }
        out.push(ch);
    }

    out
}

fn detect_outlined_text_clusters(
    candidates: &[GlyphPathCandidate],
    viewbox: Option<ViewBoxRect>,
    issues: &mut Vec<SvgIssue>,
) {
    let mut sorted = candidates.to_vec();
    sorted.sort_by(|a, b| a.bbox.y1.total_cmp(&b.bbox.y1));

    let mut used = vec![false; sorted.len()];
    let mut clusters_found = 0usize;

    for i in 0..sorted.len() {
        if used[i] {
            continue;
        }
        let ref_h = sorted[i].bbox.height();
        let base_y = sorted[i].bbox.y1;
        let y_tol = (ref_h * 0.28).max(2.5);

        // Gather all candidate contours sharing approximately this baseline and glyph scale.
        let mut line_indices: Vec<usize> = Vec::new();
        for (j, cand) in sorted.iter().enumerate() {
            if used[j] {
                continue;
            }
            let h = cand.bbox.height();
            if (cand.bbox.y1 - base_y).abs() <= y_tol && h >= ref_h * 0.35 && h <= ref_h * 2.4 {
                line_indices.push(j);
            }
        }

        if line_indices.len() < 4 {
            continue;
        }

        line_indices.sort_by(|&a, &b| sorted[a].bbox.x0.total_cmp(&sorted[b].bbox.x0));

        // Partition into horizontally contiguous glyph runs along the baseline.
        let mut run: Vec<usize> = vec![line_indices[0]];
        for &idx in &line_indices[1..] {
            let prev_bbox = sorted[*run.last().unwrap()].bbox;
            let cur_bbox = sorted[idx].bbox;
            let avg_h = 0.5 * (prev_bbox.height() + cur_bbox.height());
            let gap = cur_bbox.x0 - prev_bbox.x1;

            if gap >= -0.35 * avg_h && gap <= 1.85 * avg_h {
                run.push(idx);
            } else {
                if is_plausible_glyph_run(&run, &sorted, viewbox) {
                    emit_outlined_cluster_issue(&run, &sorted, &mut used, issues);
                    clusters_found += 1;
                }
                run.clear();
                run.push(idx);
            }
        }

        if is_plausible_glyph_run(&run, &sorted, viewbox) {
            emit_outlined_cluster_issue(&run, &sorted, &mut used, issues);
            clusters_found += 1;
        }

        if clusters_found >= 12 {
            break;
        }
    }
}

fn is_plausible_glyph_run(
    run: &[usize],
    sorted: &[GlyphPathCandidate],
    viewbox: Option<ViewBoxRect>,
) -> bool {
    if run.len() < 4 {
        return false;
    }
    let compound_count = run.iter().filter(|&&i| sorted[i].subpaths >= 2).count();
    // Avoid mistaking 4 identical dashed-line ticks for text: require either >= 5 glyph contours,
    // or at least one multi-subpath contour (like 'o', 'e', 'a', 'i', '0', '8', '='), or varying widths.
    if run.len() >= 5 || compound_count >= 1 {
        let first_x = sorted[run[0]].bbox.x0;
        let last_x = sorted[*run.last().unwrap()].bbox.x1;
        let span_w = last_x - first_x;
        let max_h = run
            .iter()
            .map(|&i| sorted[i].bbox.height())
            .fold(0.0_f64, f64::max);
        let fits_viewbox = viewbox.is_none_or(|vb| span_w <= vb.width * 1.05);
        return span_w > max_h * 1.2 && fits_viewbox;
    }

    let widths: Vec<f64> = run.iter().map(|&i| sorted[i].bbox.width()).collect();
    let min_w = widths.iter().copied().fold(f64::INFINITY, f64::min);
    let max_w = widths.iter().copied().fold(0.0_f64, f64::max);
    max_w - min_w > 0.5 && Point::new(min_w, max_w).x > 0.0
}

fn emit_outlined_cluster_issue(
    run: &[usize],
    sorted: &[GlyphPathCandidate],
    used: &mut [bool],
    issues: &mut Vec<SvgIssue>,
) {
    let mut union_bbox = sorted[run[0]].bbox;
    for &idx in run {
        used[idx] = true;
        union_bbox = union_bbox.union(sorted[idx].bbox);
    }
    issues.push(SvgIssue {
        kind: IssueKind::OutlinedTextCluster,
        severity: IssueSeverity::Error,
        target: format!(
            "baseline_y={:.1}[x={:.1}..{:.1}]",
            union_bbox.y1, union_bbox.x0, union_bbox.x1
        ),
        message: format!(
            "heuristic outlined-text cluster: {} glyph-like <path> contours aligned along baseline y={:.1} (height ~{:.1}px) with 0 live <text> in document",
            run.len(),
            union_bbox.y1,
            union_bbox.height()
        ),
    });
}
