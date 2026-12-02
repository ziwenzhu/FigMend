//! Pure-Rust converter from a cleaned [`SvgDocument`] (paths, shapes, `<g>` transforms/styles,
//! and live `<text>`/`<tspan>` runs) into [`figmend_pdf::VectorPrimitive`]s and PDF 1.7 bytes.

use figmend_model::estimate_text_width_bold_pt;
use figmend_pdf::{
    Matrix2D, PdfFontSource, VectorFillStyle, VectorLineCap, VectorLineJoin, VectorPathPrimitive,
    VectorPathSegment, VectorPrimitive, VectorStrokeStyle, VectorTextAnchor, VectorTextPrimitive,
    render_vector_primitives_to_pdf_bytes,
};
use figmend_svg::{
    SvgDocument, SvgElement, SvgNode,
    path_ops::{parse_svg_number_list, parse_svg_path_to_bezpath, parse_svg_points},
    style::{
        canonical_font_key, length_to_px, parse_f64, parse_inline_style, parse_svg_paint_rgb,
        parse_transform_to_affine,
    },
};
use kurbo::{Affine, BezPath};

use crate::error::CoreError;

const PT_PER_CSS_PX: f64 = 72.0 / 96.0;
const KAPPA_ELLIPSE: f64 = 0.552_284_749_830_793_6;

#[derive(Clone, Copy, Debug)]
enum SvgPaint {
    None,
    Solid { rgb: [u8; 3], alpha: f64 },
}

#[derive(Clone, Debug)]
struct InheritedSvgStyle {
    fill: SvgPaint,
    fill_opacity: f64,
    fill_even_odd: bool,
    stroke: SvgPaint,
    stroke_width: f64,
    stroke_opacity: f64,
    line_cap: VectorLineCap,
    line_join: VectorLineJoin,
    miter_limit: f64,
    dash_array: Vec<f64>,
    dash_offset: f64,
    opacity: f64,
    font_family: String,
    font_size: f64,
    bold: bool,
    italic: bool,
    text_anchor: VectorTextAnchor,
    visible: bool,
    display_none: bool,
}

impl Default for InheritedSvgStyle {
    fn default() -> Self {
        Self {
            fill: SvgPaint::Solid {
                rgb: [0, 0, 0],
                alpha: 1.0,
            },
            fill_opacity: 1.0,
            fill_even_odd: false,
            stroke: SvgPaint::None,
            stroke_width: 1.0,
            stroke_opacity: 1.0,
            line_cap: VectorLineCap::Butt,
            line_join: VectorLineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            opacity: 1.0,
            font_family: "Arial".to_owned(),
            font_size: 12.0,
            bold: false,
            italic: false,
            text_anchor: VectorTextAnchor::Start,
            visible: true,
            display_none: false,
        }
    }
}

/// Parses `svg_xml` into an [`SvgDocument`] and renders its vector paths, shapes, and live `<text>`
/// elements into a self-contained PDF 1.7 byte vector with embedded `/Type0` TrueType fonts.
pub fn render_svg_xml_to_pdf_bytes(svg_xml: &str) -> Result<Vec<u8>, CoreError> {
    let doc = SvgDocument::parse(svg_xml)?;
    render_svg_doc_to_pdf_bytes(&doc)
}

/// Renders an [`SvgDocument`] into a self-contained PDF 1.7 byte vector using
/// [`figmend_pdf::render_vector_primitives_to_pdf_bytes`].
pub fn render_svg_doc_to_pdf_bytes(doc: &SvgDocument) -> Result<Vec<u8>, CoreError> {
    let (width_pt, height_pt, primitives) = svg_doc_to_vector_primitives(doc);
    Ok(render_vector_primitives_to_pdf_bytes(
        width_pt,
        height_pt,
        &primitives,
        &PdfFontSource::SystemDiscovery,
    )?)
}

/// Converts an [`SvgDocument`] into `(page_width_pt, page_height_pt, Vec<VectorPrimitive>)`.
pub fn svg_doc_to_vector_primitives(doc: &SvgDocument) -> (f64, f64, Vec<VectorPrimitive>) {
    let vb = doc.resolve_viewbox();
    let explicit_w_px = doc
        .root
        .get_attr("width")
        .and_then(|s| length_to_px(s, vb.map(|v| v.width)))
        .filter(|&w| w > 0.0);
    let explicit_h_px = doc
        .root
        .get_attr("height")
        .and_then(|s| length_to_px(s, vb.map(|v| v.height)))
        .filter(|&h| h > 0.0);

    let (page_w_pt, page_h_pt, base_ctm) = match (explicit_w_px, explicit_h_px, vb) {
        (Some(w_px), Some(h_px), Some(v)) if v.width > 1e-9 && v.height > 1e-9 => {
            let w_pt = w_px * PT_PER_CSS_PX;
            let h_pt = h_px * PT_PER_CSS_PX;
            let sx = w_pt / v.width;
            let sy = h_pt / v.height;
            (
                w_pt,
                h_pt,
                Affine::scale_non_uniform(sx, sy) * Affine::translate((-v.x, -v.y)),
            )
        }
        (_, _, Some(v)) if v.width > 1e-9 && v.height > 1e-9 => {
            let w_pt = v.width * PT_PER_CSS_PX;
            let h_pt = v.height * PT_PER_CSS_PX;
            (
                w_pt,
                h_pt,
                Affine::scale(PT_PER_CSS_PX) * Affine::translate((-v.x, -v.y)),
            )
        }
        (Some(w_px), Some(h_px), _) => (
            w_px * PT_PER_CSS_PX,
            h_px * PT_PER_CSS_PX,
            Affine::scale(PT_PER_CSS_PX),
        ),
        _ => (300.0, 200.0, Affine::scale(PT_PER_CSS_PX)),
    };

    let vp_w = vb.map(|v| v.width).or(explicit_w_px).unwrap_or(400.0);
    let vp_h = vb.map(|v| v.height).or(explicit_h_px).unwrap_or(300.0);

    let mut out = Vec::new();
    let root_style = apply_element_style(&doc.root, &InheritedSvgStyle::default(), vp_w);
    if !root_style.display_none {
        for child in &doc.root.children {
            if let SvgNode::Element(el) = child {
                walk_svg_element(el, base_ctm, &root_style, vp_w, vp_h, &mut out);
            }
        }
    }

    (page_w_pt.max(1.0), page_h_pt.max(1.0), out)
}

fn walk_svg_element(
    el: &SvgElement,
    parent_ctm: Affine,
    parent_style: &InheritedSvgStyle,
    vp_w: f64,
    vp_h: f64,
    out: &mut Vec<VectorPrimitive>,
) {
    if el.is_foreign_namespace() || is_non_rendered_container(el.local_name()) {
        return;
    }

    let style = apply_element_style(el, parent_style, vp_w);
    if style.display_none {
        return;
    }

    let local_tf = el
        .get_attr("transform")
        .and_then(parse_transform_to_affine)
        .unwrap_or(Affine::IDENTITY);
    let ctm = parent_ctm * local_tf;

    match el.local_name() {
        "g" | "svg" | "a" => {
            for child in &el.children {
                if let SvgNode::Element(child_el) = child {
                    walk_svg_element(child_el, ctm, &style, vp_w, vp_h, out);
                }
            }
        }
        "path" => {
            if !style.visible {
                return;
            }
            if let Some(d) = el.get_attr("d")
                && let Some(bez) = parse_svg_path_to_bezpath(d)
            {
                emit_segments_primitive(VectorPathSegment::from_bezpath(&bez), ctm, &style, out);
            }
        }
        "rect" => {
            if !style.visible {
                return;
            }
            let x = attr_len(el, "x", Some(vp_w)).unwrap_or(0.0);
            let y = attr_len(el, "y", Some(vp_h)).unwrap_or(0.0);
            let w = attr_len(el, "width", Some(vp_w)).unwrap_or(0.0);
            let h = attr_len(el, "height", Some(vp_h)).unwrap_or(0.0);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let raw_rx = attr_len(el, "rx", Some(vp_w));
            let raw_ry = attr_len(el, "ry", Some(vp_h));
            let rx = raw_rx.or(raw_ry).unwrap_or(0.0).clamp(0.0, 0.5 * w);
            let ry = raw_ry.or(raw_rx).unwrap_or(0.0).clamp(0.0, 0.5 * h);

            let segs = if rx > 1e-6 && ry > 1e-6 {
                build_rounded_rect_segments(x, y, w, h, rx, ry)
            } else {
                vec![
                    VectorPathSegment::MoveTo([x, y]),
                    VectorPathSegment::LineTo([x + w, y]),
                    VectorPathSegment::LineTo([x + w, y + h]),
                    VectorPathSegment::LineTo([x, y + h]),
                    VectorPathSegment::ClosePath,
                ]
            };
            emit_segments_primitive(segs, ctm, &style, out);
        }
        "circle" => {
            if !style.visible {
                return;
            }
            let cx = attr_len(el, "cx", Some(vp_w)).unwrap_or(0.0);
            let cy = attr_len(el, "cy", Some(vp_h)).unwrap_or(0.0);
            let r = attr_len(el, "r", Some(vp_w)).unwrap_or(0.0);
            if r > 0.0 {
                emit_segments_primitive(build_ellipse_segments(cx, cy, r, r), ctm, &style, out);
            }
        }
        "ellipse" => {
            if !style.visible {
                return;
            }
            let cx = attr_len(el, "cx", Some(vp_w)).unwrap_or(0.0);
            let cy = attr_len(el, "cy", Some(vp_h)).unwrap_or(0.0);
            let rx = attr_len(el, "rx", Some(vp_w)).unwrap_or(0.0);
            let ry = attr_len(el, "ry", Some(vp_h)).unwrap_or(0.0);
            if rx > 0.0 && ry > 0.0 {
                emit_segments_primitive(build_ellipse_segments(cx, cy, rx, ry), ctm, &style, out);
            }
        }
        "line" => {
            if !style.visible {
                return;
            }
            let x1 = attr_len(el, "x1", Some(vp_w)).unwrap_or(0.0);
            let y1 = attr_len(el, "y1", Some(vp_h)).unwrap_or(0.0);
            let x2 = attr_len(el, "x2", Some(vp_w)).unwrap_or(0.0);
            let y2 = attr_len(el, "y2", Some(vp_h)).unwrap_or(0.0);
            let segs = vec![
                VectorPathSegment::MoveTo([x1, y1]),
                VectorPathSegment::LineTo([x2, y2]),
            ];
            emit_segments_primitive(segs, ctm, &style, out);
        }
        "polyline" | "polygon" => {
            if !style.visible {
                return;
            }
            let Some(pts_raw) = el.get_attr("points") else {
                return;
            };
            let Some(pts) = parse_svg_points(pts_raw) else {
                return;
            };
            if pts.is_empty() {
                return;
            }
            let mut bez = BezPath::new();
            bez.move_to(pts[0]);
            for &pt in &pts[1..] {
                bez.line_to(pt);
            }
            if el.local_name() == "polygon" {
                bez.close_path();
            }
            emit_segments_primitive(VectorPathSegment::from_bezpath(&bez), ctm, &style, out);
        }
        "text" => {
            emit_text_element(el, ctm, &style, vp_w, vp_h, out);
        }
        _ => {}
    }
}

fn emit_segments_primitive(
    segments: Vec<VectorPathSegment>,
    ctm: Affine,
    style: &InheritedSvgStyle,
    out: &mut Vec<VectorPrimitive>,
) {
    if segments.is_empty() {
        return;
    }

    let fill = match style.fill {
        SvgPaint::None => None,
        SvgPaint::Solid { rgb, alpha } => {
            let eff_op = (alpha * style.fill_opacity * style.opacity).clamp(0.0, 1.0);
            (eff_op > 1e-6).then_some(VectorFillStyle {
                rgb,
                opacity: eff_op,
                even_odd: style.fill_even_odd,
            })
        }
    };

    let stroke = match style.stroke {
        SvgPaint::None => None,
        SvgPaint::Solid { rgb, alpha } => {
            let eff_op = (alpha * style.stroke_opacity * style.opacity).clamp(0.0, 1.0);
            (eff_op > 1e-6 && style.stroke_width > 0.0).then(|| VectorStrokeStyle {
                rgb,
                width_pt: style.stroke_width,
                opacity: eff_op,
                line_cap: style.line_cap,
                line_join: style.line_join,
                miter_limit: style.miter_limit,
                dash_array_pt: style.dash_array.clone(),
                dash_offset_pt: style.dash_offset,
            })
        }
    };

    if fill.is_none() && stroke.is_none() {
        return;
    }

    out.push(VectorPrimitive::Path(VectorPathPrimitive {
        segments,
        fill,
        stroke,
        transform: Matrix2D(ctm.as_coeffs()),
    }));
}

fn emit_text_element(
    el: &SvgElement,
    ctm: Affine,
    style: &InheritedSvgStyle,
    vp_w: f64,
    vp_h: f64,
    out: &mut Vec<VectorPrimitive>,
) {
    let mut cursor_x = first_coord_attr(el, "x", Some(vp_w)).unwrap_or(0.0)
        + first_coord_attr(el, "dx", Some(vp_w)).unwrap_or(0.0);
    let mut cursor_y = first_coord_attr(el, "y", Some(vp_h)).unwrap_or(0.0)
        + first_coord_attr(el, "dy", Some(vp_h)).unwrap_or(0.0);

    let has_tspan_child = el.children.iter().any(|c| matches!(c, SvgNode::Element(_)));
    if !has_tspan_child {
        if style.visible {
            let content = normalize_svg_text_ws(&el.text_content());
            push_text_run(&content, cursor_x, cursor_y, ctm, style, out);
        }
        return;
    }

    for child in &el.children {
        match child {
            SvgNode::Text(raw) => {
                if style.visible {
                    let s = normalize_svg_text_ws(raw);
                    if !s.is_empty() {
                        push_text_run(&s, cursor_x, cursor_y, ctm, style, out);
                        cursor_x += estimate_text_width_bold_pt(
                            &s,
                            &style.font_family,
                            style.bold,
                            style.font_size,
                        );
                    }
                }
            }
            SvgNode::Element(span_el) if span_el.local_name() == "tspan" => {
                let span_style = apply_element_style(span_el, style, vp_w);
                if span_style.display_none {
                    continue;
                }
                if let Some(sx) = first_coord_attr(span_el, "x", Some(vp_w)) {
                    cursor_x = sx;
                }
                if let Some(sy) = first_coord_attr(span_el, "y", Some(vp_h)) {
                    cursor_y = sy;
                }
                if let Some(dx) = first_coord_attr(span_el, "dx", Some(vp_w)) {
                    cursor_x += dx;
                }
                if let Some(dy) = first_coord_attr(span_el, "dy", Some(vp_h)) {
                    cursor_y += dy;
                }

                let span_tf = span_el
                    .get_attr("transform")
                    .and_then(parse_transform_to_affine)
                    .unwrap_or(Affine::IDENTITY);
                let span_ctm = ctm * span_tf;
                let s = normalize_svg_text_ws(&span_el.text_content());
                if span_style.visible && !s.is_empty() {
                    push_text_run(&s, cursor_x, cursor_y, span_ctm, &span_style, out);
                    cursor_x += estimate_text_width_bold_pt(
                        &s,
                        &span_style.font_family,
                        span_style.bold,
                        span_style.font_size,
                    );
                }
            }
            _ => {}
        }
    }
}

fn push_text_run(
    text: &str,
    x: f64,
    y: f64,
    ctm: Affine,
    style: &InheritedSvgStyle,
    out: &mut Vec<VectorPrimitive>,
) {
    if text.is_empty() || style.font_size <= 0.0 {
        return;
    }
    let (fill_rgb, fill_alpha) = match style.fill {
        SvgPaint::None => return,
        SvgPaint::Solid { rgb, alpha } => (rgb, alpha),
    };
    let eff_op = (fill_alpha * style.fill_opacity * style.opacity).clamp(0.0, 1.0);
    if eff_op <= 1e-6 {
        return;
    }

    out.push(VectorPrimitive::Text(VectorTextPrimitive {
        text: text.to_owned(),
        x_pt: x,
        y_pt: y,
        font_family: style.font_family.clone(),
        font_size_pt: style.font_size,
        bold: style.bold,
        italic: style.italic,
        fill_rgb,
        opacity: eff_op,
        anchor: style.text_anchor,
        transform: Matrix2D(ctm.as_coeffs()),
    }));
}

fn normalize_svg_text_ws(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect();
    replaced
        .trim_matches(|c: char| c == '\r' || c == '\n')
        .to_owned()
}

fn apply_element_style(
    el: &SvgElement,
    parent: &InheritedSvgStyle,
    vp_w: f64,
) -> InheritedSvgStyle {
    let mut s = parent.clone();
    // Note: `opacity` and `display` do NOT inherit directly onto children as per-child multipliers;
    // group `opacity` folds once into `s.opacity = parent.opacity * local_opacity`.
    for attr in &el.attrs {
        if attr.name != "style" {
            apply_prop(&mut s, &attr.name, &attr.value, parent.font_size, vp_w);
        }
    }
    if let Some(inline_css) = el.get_attr("style") {
        for (prop, val) in parse_inline_style(inline_css) {
            apply_prop(&mut s, &prop, &val, parent.font_size, vp_w);
        }
    }
    s
}

fn apply_prop(
    s: &mut InheritedSvgStyle,
    prop: &str,
    raw_val: &str,
    parent_font_size: f64,
    vp_w: f64,
) {
    let val = raw_val.trim();
    if val.eq_ignore_ascii_case("inherit") {
        return;
    }
    match prop {
        "display" => {
            if val.eq_ignore_ascii_case("none") {
                s.display_none = true;
            }
        }
        "visibility" => {
            s.visible =
                !val.eq_ignore_ascii_case("hidden") && !val.eq_ignore_ascii_case("collapse");
        }
        "opacity" => {
            if let Some(op) = parse_opacity(val) {
                s.opacity *= op;
            }
        }
        "fill" => {
            s.fill = match parse_svg_paint_rgb(val) {
                Some((rgb, alpha)) => SvgPaint::Solid { rgb, alpha },
                None => SvgPaint::None,
            };
        }
        "fill-opacity" => {
            if let Some(op) = parse_opacity(val) {
                s.fill_opacity = op;
            }
        }
        "fill-rule" => {
            s.fill_even_odd = val.eq_ignore_ascii_case("evenodd");
        }
        "stroke" => {
            s.stroke = match parse_svg_paint_rgb(val) {
                Some((rgb, alpha)) => SvgPaint::Solid { rgb, alpha },
                None => SvgPaint::None,
            };
        }
        "stroke-width" => {
            if let Some(w) = parse_user_len(val, Some(vp_w), parent_font_size) {
                s.stroke_width = w.max(0.0);
            }
        }
        "stroke-opacity" => {
            if let Some(op) = parse_opacity(val) {
                s.stroke_opacity = op;
            }
        }
        "stroke-linecap" => {
            s.line_cap = match val.to_ascii_lowercase().as_str() {
                "round" => VectorLineCap::Round,
                "square" => VectorLineCap::Square,
                _ => VectorLineCap::Butt,
            };
        }
        "stroke-linejoin" => {
            s.line_join = match val.to_ascii_lowercase().as_str() {
                "round" => VectorLineJoin::Round,
                "bevel" => VectorLineJoin::Bevel,
                _ => VectorLineJoin::Miter,
            };
        }
        "stroke-miterlimit" => {
            if let Some(m) = parse_f64(val) {
                s.miter_limit = m.max(1.0);
            }
        }
        "stroke-dasharray" => {
            if val.eq_ignore_ascii_case("none") {
                s.dash_array.clear();
            } else if let Some(nums) = parse_svg_number_list(val) {
                s.dash_array = nums.into_iter().filter(|&n| n >= 0.0).collect();
            }
        }
        "stroke-dashoffset" => {
            if let Some(off) = parse_user_len(val, Some(vp_w), parent_font_size) {
                s.dash_offset = off;
            }
        }
        "font-family" => {
            let key = canonical_font_key(val);
            if !key.is_empty() {
                s.font_family = if key == "sans-serif" || key == "system-ui" {
                    "Arial".to_owned()
                } else {
                    val.split(',')
                        .next()
                        .unwrap_or(val)
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .trim()
                        .to_owned()
                };
            }
        }
        "font-size" => {
            if let Some(sz) = parse_user_len(val, Some(vp_w), parent_font_size)
                && sz > 0.0
            {
                s.font_size = sz;
            }
        }
        "font-weight" => {
            let low = val.to_ascii_lowercase();
            s.bold = low == "bold" || low == "bolder" || low.parse::<u16>().is_ok_and(|w| w >= 600);
        }
        "font-style" => {
            let low = val.to_ascii_lowercase();
            s.italic = low == "italic" || low == "oblique";
        }
        "text-anchor" => {
            s.text_anchor = match val.to_ascii_lowercase().as_str() {
                "middle" => VectorTextAnchor::Middle,
                "end" => VectorTextAnchor::End,
                _ => VectorTextAnchor::Start,
            };
        }
        _ => {}
    }
}

fn parse_opacity(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if let Some(pct) = t.strip_suffix('%') {
        Some((parse_f64(pct)? / 100.0).clamp(0.0, 1.0))
    } else {
        Some(parse_f64(t)?.clamp(0.0, 1.0))
    }
}

fn parse_user_len(raw: &str, vp_span: Option<f64>, em_base: f64) -> Option<f64> {
    let t = raw.trim();
    if let Some(em_str) = t.strip_suffix("em").or_else(|| t.strip_suffix("EM")) {
        return Some(parse_f64(em_str)? * em_base);
    }
    if let Some(ex_str) = t.strip_suffix("ex").or_else(|| t.strip_suffix("EX")) {
        return Some(parse_f64(ex_str)? * em_base * 0.5);
    }
    length_to_px(t, vp_span)
}

fn attr_len(el: &SvgElement, name: &str, vp_span: Option<f64>) -> Option<f64> {
    el.get_attr(name).and_then(|v| length_to_px(v, vp_span))
}

fn first_coord_attr(el: &SvgElement, name: &str, vp_span: Option<f64>) -> Option<f64> {
    let raw = el.get_attr(name)?.trim();
    let first_tok = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .find(|s| !s.is_empty())?;
    length_to_px(first_tok, vp_span)
}

fn is_non_rendered_container(local_name: &str) -> bool {
    matches!(
        local_name,
        "defs"
            | "clipPath"
            | "mask"
            | "filter"
            | "linearGradient"
            | "radialGradient"
            | "pattern"
            | "symbol"
            | "marker"
            | "metadata"
            | "title"
            | "desc"
            | "style"
            | "script"
    )
}

fn build_ellipse_segments(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<VectorPathSegment> {
    let kx = rx * KAPPA_ELLIPSE;
    let ky = ry * KAPPA_ELLIPSE;
    vec![
        VectorPathSegment::MoveTo([cx + rx, cy]),
        VectorPathSegment::CurveTo([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry]),
        VectorPathSegment::CurveTo([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy]),
        VectorPathSegment::CurveTo([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry]),
        VectorPathSegment::CurveTo([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy]),
        VectorPathSegment::ClosePath,
    ]
}

fn build_rounded_rect_segments(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    rx: f64,
    ry: f64,
) -> Vec<VectorPathSegment> {
    let kx = rx * KAPPA_ELLIPSE;
    let ky = ry * KAPPA_ELLIPSE;
    let x1 = x + w;
    let y1 = y + h;
    vec![
        VectorPathSegment::MoveTo([x + rx, y]),
        VectorPathSegment::LineTo([x1 - rx, y]),
        VectorPathSegment::CurveTo([x1 - rx + kx, y], [x1, y + ry - ky], [x1, y + ry]),
        VectorPathSegment::LineTo([x1, y1 - ry]),
        VectorPathSegment::CurveTo([x1, y1 - ry + ky], [x1 - rx + kx, y1], [x1 - rx, y1]),
        VectorPathSegment::LineTo([x + rx, y1]),
        VectorPathSegment::CurveTo([x + rx - kx, y1], [x, y1 - ry + ky], [x, y1 - ry]),
        VectorPathSegment::LineTo([x, y + ry]),
        VectorPathSegment::CurveTo([x, y + ry - ky], [x + rx - kx, y], [x + rx, y]),
        VectorPathSegment::ClosePath,
    ]
}
