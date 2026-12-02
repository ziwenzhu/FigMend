use std::str::FromStr;

use kurbo::Affine;
use svgtypes::{Color, Length, LengthUnit, TransformListParser, TransformListToken};

/// Standard SVG presentation attributes eligible for inline `style="..."` extraction.
pub const SVG_PRESENTATION_ATTRS: &[&str] = &[
    "alignment-baseline",
    "baseline-shift",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "direction",
    "display",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "image-rendering",
    "letter-spacing",
    "lighting-color",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "opacity",
    "overflow",
    "paint-order",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "text-rendering",
    "transform-origin",
    "unicode-bidi",
    "vector-effect",
    "visibility",
    "word-spacing",
    "writing-mode",
];

/// Inheritable SVG presentation attributes that can be hoisted onto parent `<g>` groups
/// or deduplicated against inherited ancestor values.
pub const INHERITED_PRESENTATION_ATTRS: &[&str] = &[
    "clip-rule",
    "color",
    "color-interpolation",
    "direction",
    "fill",
    "fill-opacity",
    "fill-rule",
    "font-family",
    "font-size",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "image-rendering",
    "letter-spacing",
    "paint-order",
    "shape-rendering",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-rendering",
    "visibility",
    "word-spacing",
    "writing-mode",
];

/// Non-SVG browser/HTML inline CSS properties frequently emitted by LLM/HTML exporters
/// that have no visual effect in static print/Illustrator SVG figures.
const BROWSER_ONLY_CSS_PROPS: &[&str] = &[
    "box-sizing",
    "cursor",
    "margin",
    "outline",
    "padding",
    "pointer-events",
    "touch-action",
    "transition",
    "user-select",
];

/// Returns `true` if `name` is a known SVG presentation attribute.
pub fn is_presentation_attr(name: &str) -> bool {
    SVG_PRESENTATION_ATTRS.binary_search(&name).is_ok()
}

/// Returns `true` if `name` is an inherited SVG presentation attribute.
pub fn is_inherited_attr(name: &str) -> bool {
    INHERITED_PRESENTATION_ATTRS.binary_search(&name).is_ok()
}

/// Returns `true` if `prop` is browser/HTML-only CSS noise safe to drop in static SVGs.
pub fn is_browser_only_css_prop(prop: &str) -> bool {
    let lower = prop.to_ascii_lowercase();
    lower.starts_with("-webkit-")
        || lower.starts_with("-moz-")
        || lower.starts_with("-ms-")
        || BROWSER_ONLY_CSS_PROPS
            .binary_search(&lower.as_str())
            .is_ok()
}

/// Returns `true` if a non-inherited attribute has its exact SVG initial/no-op value.
pub fn is_default_non_inherited_attr(name: &str, value: &str) -> bool {
    let v = value.trim();
    match name {
        "opacity" | "stop-opacity" | "flood-opacity" => is_unit_one(v),
        "clip-path" | "mask" | "filter" | "marker-start" | "marker-mid" | "marker-end" => {
            v.eq_ignore_ascii_case("none")
        }
        "display" => v.eq_ignore_ascii_case("inline"),
        _ => false,
    }
}

/// Returns `true` if an inherited attribute equals the SVG root initial default
/// (only safe to strip when no ancestor overrides the property).
pub fn is_root_default_inherited_attr(name: &str, value: &str) -> bool {
    let v = value.trim();
    match name {
        "fill-opacity" | "stroke-opacity" => is_unit_one(v),
        "stroke" | "stroke-dasharray" => v.eq_ignore_ascii_case("none"),
        "stroke-dashoffset" => is_zero_length(v),
        "stroke-linecap" => v.eq_ignore_ascii_case("butt"),
        "stroke-linejoin" => v.eq_ignore_ascii_case("miter"),
        "stroke-miterlimit" => parse_f64(v).is_some_and(|n| (n - 4.0).abs() < 1e-6),
        "fill-rule" | "clip-rule" => v.eq_ignore_ascii_case("nonzero"),
        "font-style" => v.eq_ignore_ascii_case("normal"),
        "font-weight" => v.eq_ignore_ascii_case("normal") || v == "400",
        "text-anchor" => v.eq_ignore_ascii_case("start"),
        "visibility" => v.eq_ignore_ascii_case("visible"),
        _ => false,
    }
}

fn is_unit_one(v: &str) -> bool {
    if let Some(pct) = v.strip_suffix('%') {
        parse_f64(pct).is_some_and(|n| (n - 100.0).abs() < 1e-6)
    } else {
        parse_f64(v).is_some_and(|n| (n - 1.0).abs() < 1e-6)
    }
}

pub fn is_unit_zero(v: &str) -> bool {
    let v = v.trim();
    if let Some(pct) = v.strip_suffix('%') {
        parse_f64(pct).is_some_and(|n| n.abs() <= 1e-6)
    } else {
        parse_f64(v).is_some_and(|n| n.abs() <= 1e-6)
    }
}

pub fn is_zero_length(v: &str) -> bool {
    if let Ok(len) = Length::from_str(v.trim()) {
        len.number.abs() <= 1e-6
    } else {
        parse_f64(v.trim()).is_some_and(|n| n.abs() <= 1e-6)
    }
}

pub fn parse_f64(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

/// Converts an SVG `<length>` to CSS pixels (`96 dpi`: `1in = 96px`, `1pt = 96/72 px`, `1mm = 96/25.4 px`).
/// Relative units (`%`, `em`, `ex`) return `None` unless `viewport_span` resolves `%`.
pub fn length_to_px(raw: &str, viewport_span: Option<f64>) -> Option<f64> {
    let trimmed = raw.trim();
    // Handle uppercase unit suffixes gently by lowercasing ASCII unit letters.
    let lower = trimmed.to_ascii_lowercase();
    let len = Length::from_str(&lower).ok()?;
    if !len.number.is_finite() {
        return None;
    }
    match len.unit {
        LengthUnit::None | LengthUnit::Px => Some(len.number),
        LengthUnit::Pt => Some(len.number * (96.0 / 72.0)),
        LengthUnit::Pc => Some(len.number * 16.0),
        LengthUnit::In => Some(len.number * 96.0),
        LengthUnit::Cm => Some(len.number * (96.0 / 2.54)),
        LengthUnit::Mm => Some(len.number * (96.0 / 25.4)),
        LengthUnit::Percent => viewport_span.map(|span| (len.number / 100.0) * span),
        LengthUnit::Em | LengthUnit::Ex => None,
    }
}

/// Formats a floating-point number with at most `precision` fractional digits,
/// stripping trailing zeroes and `-0`.
pub fn format_float(val: f64, precision: u8) -> String {
    if !val.is_finite() {
        return "0".to_string();
    }
    let factor = 10_f64.powi(i32::from(precision));
    let rounded = (val * factor).round() / factor;
    if rounded.abs() < 1e-12 {
        return "0".to_string();
    }
    let prec = usize::from(precision);
    let mut s = format!("{rounded:.prec$}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" || s.is_empty() {
        "0".to_string()
    } else {
        s
    }
}

/// Formats a whitespace/comma-separated list of numbers (e.g. `viewBox` or `stroke-dasharray`)
/// using `precision` decimal places while preserving unit suffixes on individual tokens if present.
pub fn clean_numeric_attr_value(raw: &str, precision: u8) -> String {
    let trimmed = raw.trim();
    if let Ok(len) = Length::from_str(&trimmed.to_ascii_lowercase())
        && len.number.is_finite()
    {
        let num_str = format_float(len.number, precision);
        let suffix = match len.unit {
            LengthUnit::None => "",
            LengthUnit::Em => "em",
            LengthUnit::Ex => "ex",
            LengthUnit::Px => "px",
            LengthUnit::In => "in",
            LengthUnit::Cm => "cm",
            LengthUnit::Mm => "mm",
            LengthUnit::Pt => "pt",
            LengthUnit::Pc => "pc",
            LengthUnit::Percent => "%",
        };
        return format!("{num_str}{suffix}");
    }
    trimmed.to_string()
}

/// Parses an inline `style="prop: value; ..."` string into deduplicated `(property, value)` pairs.
/// Handles quotes and parentheses (`url(#id)`, `rgb(1, 2, 3)`, `'Arial'`) and CSS `!important` precedence.
pub fn parse_inline_style(style_str: &str) -> Vec<(String, String)> {
    #[derive(Clone)]
    struct Decl {
        prop: String,
        val: String,
        important: bool,
    }

    let mut decls: Vec<Decl> = Vec::new();
    for chunk in split_style_declarations(style_str) {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let Some((raw_prop, raw_val)) = chunk.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim().to_ascii_lowercase();
        if prop.is_empty() {
            continue;
        }
        let mut val = raw_val.trim();
        let mut important = false;
        if let Some(stripped) = strip_important_suffix(val) {
            val = stripped.trim();
            important = true;
        }
        if val.is_empty() {
            continue;
        }
        let normalized_val = normalize_style_value(&prop, val);
        if let Some(existing) = decls.iter_mut().find(|d| d.prop == prop) {
            if important || !existing.important {
                existing.val = normalized_val;
                existing.important = important;
            }
        } else {
            decls.push(Decl {
                prop,
                val: normalized_val,
                important,
            });
        }
    }

    decls.into_iter().map(|d| (d.prop, d.val)).collect()
}

fn strip_important_suffix(val: &str) -> Option<&str> {
    let lower = val.to_ascii_lowercase();
    if let Some(idx) = lower.rfind("!important")
        && lower[idx + "!important".len()..].trim().is_empty()
    {
        return Some(&val[..idx]);
    }
    let trimmed = val.trim_end();
    if let Some(before_imp) = trimmed
        .strip_suffix("important")
        .or_else(|| trimmed.strip_suffix("IMPORTANT"))
    {
        let before_imp = before_imp.trim_end();
        if let Some(before_bang) = before_imp.strip_suffix('!') {
            return Some(before_bang);
        }
    }
    None
}

fn split_style_declarations(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut paren_depth: u32 = 0;

    for (idx, ch) in s.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '(' if !in_single && !in_double => paren_depth = paren_depth.saturating_add(1),
            ')' if !in_single && !in_double => paren_depth = paren_depth.saturating_sub(1),
            ';' if !in_single && !in_double && paren_depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= s.len() {
        parts.push(&s[start..]);
    }
    parts
}

/// Normalizes common CSS/SVG property values (color hex casing, font-family quotes, px font-size).
pub fn normalize_style_value(prop: &str, raw_val: &str) -> String {
    let val = raw_val.trim();
    match prop {
        "fill" | "stroke" | "stop-color" | "flood-color" | "lighting-color" | "color" => {
            normalize_paint_value(val)
        }
        "font-family" => normalize_font_family(val),
        _ => val.to_string(),
    }
}

pub fn normalize_paint_value(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return "none".to_string();
    }
    if trimmed.starts_with("url(") || trimmed.eq_ignore_ascii_case("currentColor") {
        return trimmed.to_string();
    }
    if let Ok(c) = Color::from_str(trimmed)
        && c.alpha == 255
    {
        return format!("#{:02x}{:02x}{:02x}", c.red, c.green, c.blue);
    }
    trimmed.to_string()
}

pub fn normalize_font_family(val: &str) -> String {
    let parts: Vec<String> = val
        .split(',')
        .map(|p| {
            let t = p.trim().trim_matches('"').trim_matches('\'').trim();
            if t.contains(' ') {
                format!("'{t}'")
            } else {
                t.to_string()
            }
        })
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        val.trim().to_string()
    } else {
        parts.join(", ")
    }
}

/// Canonical primary font family token for text comparison (e.g. `'Arial', sans-serif` -> `arial`).
pub fn canonical_font_key(val: &str) -> String {
    val.split(',')
        .next()
        .unwrap_or(val)
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_ascii_lowercase()
}

/// Parses an SVG paint color string (`#rgb`, `#rrggbb`, `rgb(...)`, named CSS color) into
/// `([r, g, b], alpha_0_to_1)`. Returns `None` for `"none"`, `"transparent"`, or `url(#...)`.
pub fn parse_svg_paint_rgb(paint: &str) -> Option<([u8; 3], f64)> {
    let trimmed = paint.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("transparent")
        || trimmed.starts_with("url(")
    {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("currentColor") {
        return Some(([0, 0, 0], 1.0));
    }
    let c = Color::from_str(trimmed).ok()?;
    if c.alpha == 0 {
        return None;
    }
    Some(([c.red, c.green, c.blue], f64::from(c.alpha) / 255.0))
}

/// Returns `true` if `paint` represents an opaque white or near-white (`>= 252`) color.
pub fn is_white_paint(paint: &str) -> bool {
    let trimmed = paint.trim();
    if let Ok(c) = Color::from_str(trimmed) {
        c.alpha >= 250 && c.red >= 252 && c.green >= 252 && c.blue >= 252
    } else {
        false
    }
}

/// Parses an SVG `transform="..."` attribute into a composed `kurbo::Affine` matrix.
pub fn parse_transform_to_affine(raw: &str) -> Option<Affine> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Some(Affine::IDENTITY);
    }
    let mut ctm = Affine::IDENTITY;
    for token_res in TransformListParser::from(trimmed) {
        let token = token_res.ok()?;
        let step = match token {
            TransformListToken::Matrix { a, b, c, d, e, f } => Affine::new([a, b, c, d, e, f]),
            TransformListToken::Translate { tx, ty } => Affine::translate((tx, ty)),
            TransformListToken::Scale { sx, sy } => Affine::scale_non_uniform(sx, sy),
            TransformListToken::Rotate { angle } => Affine::rotate(angle.to_radians()),
            TransformListToken::SkewX { angle } => Affine::skew(angle.to_radians().tan(), 0.0),
            TransformListToken::SkewY { angle } => Affine::skew(0.0, angle.to_radians().tan()),
        };
        ctm *= step;
    }
    Some(ctm)
}

/// Returns `true` if `raw` parses as an identity transform within `1e-6`.
pub fn is_identity_transform(raw: &str) -> bool {
    let Some(aff) = parse_transform_to_affine(raw) else {
        return false;
    };
    let c = aff.as_coeffs();
    (c[0] - 1.0).abs() < 1e-6
        && c[1].abs() < 1e-6
        && c[2].abs() < 1e-6
        && (c[3] - 1.0).abs() < 1e-6
        && c[4].abs() < 1e-6
        && c[5].abs() < 1e-6
}

/// Extracts all fragment IDs referenced inside an attribute value (e.g. `url(#clip1)`, `#grad2`).
pub fn extract_referenced_ids(value: &str, out: &mut std::collections::HashSet<String>) {
    let trimmed = value.trim();
    if let Some(rest) = trimmed.strip_prefix('#') {
        let id = rest.trim();
        if !id.is_empty() {
            out.insert(id.to_string());
        }
    }
    let mut search = trimmed;
    while let Some(pos) = search.find("url(") {
        let after = &search[pos + 4..];
        let Some(close) = after.find(')') else {
            break;
        };
        let inside = after[..close]
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim();
        if let Some(id) = inside.strip_prefix('#')
            && !id.is_empty()
        {
            out.insert(id.to_string());
        }
        search = &after[close + 1..];
    }
}

/// Computes uniform average scale factor from a 2D affine matrix (`sqrt((a^2+b^2 + c^2+d^2)/2)`).
pub fn affine_avg_scale(aff: Affine) -> f64 {
    let c = aff.as_coeffs();
    let sx = (c[0] * c[0] + c[1] * c[1]).sqrt();
    let sy = (c[2] * c[2] + c[3] * c[3]).sqrt();
    0.5 * (sx + sy)
}
