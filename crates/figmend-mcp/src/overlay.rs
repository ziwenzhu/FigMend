use std::collections::VecDeque;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use figmend_model::{ArtboardRect, Panel, RenderedPreview};
use image::RgbImage;
use image_compare::Algorithm;
use png::{BitDepth, ColorType, Encoder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tiny_skia::{
    Color, ColorU8, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PremultipliedColorU8,
    Stroke, StrokeDash, Transform,
};

use crate::error::{McpError, Result};
use crate::glyphs::{draw_badge_text, measure_badge_text_px};
use crate::protocol::ToolContent;

/// Overlay mode requested on `render_preview(handle, ..., overlay=...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverlayMode {
    /// Clean supersampled artboard/region preview with no annotations.
    #[default]
    None,
    /// Compliance finding bounding boxes (red = fail, amber = warn) + `#1..#N` callout badges.
    Findings,
    /// Dashed cyan panel bounds, inner plot axes boxes, and `[a]`, `[b]`, ... panel badges.
    Panels,
    /// Structural SSIM visual diff highlighting changed ink in magenta/cyan with numbered callouts.
    Diff,
}

/// Resampling kernel used when downscaling 2x–3x supersampled artboard renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DownscaleFilter {
    /// Exact fractional-pixel 2D area-box integration in premultiplied RGBA space.
    /// Preserves `0.25 pt` (~0.38 px at 800 px width) hairlines without negative ringing halos.
    #[default]
    Area,
    /// Separable 3-lobe Lanczos (`a = 3`) low-pass resampling filter.
    Lanczos3,
}

/// Severity styling for [`FindingOverlay`] boxes and callout pill badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverlaySeverity {
    /// Rule violation: high-contrast crimson (`#dc2626`).
    Fail,
    /// Advisory warning: high-contrast amber (`#d97706`).
    Warn,
    /// Informational note: cobalt blue (`#2563eb`).
    Info,
}

impl OverlaySeverity {
    pub const fn stroke_rgba(self) -> [u8; 4] {
        match self {
            Self::Fail => [220, 38, 38, 245],
            Self::Warn => [217, 119, 6, 245],
            Self::Info => [37, 99, 235, 240],
        }
    }

    pub const fn tint_rgba(self) -> [u8; 4] {
        match self {
            Self::Fail => [220, 38, 38, 30],
            Self::Warn => [217, 119, 6, 28],
            Self::Info => [37, 99, 235, 24],
        }
    }

    pub const fn badge_rgba(self) -> [u8; 4] {
        match self {
            Self::Fail => [200, 30, 30, 255],
            Self::Warn => [194, 100, 4, 255],
            Self::Info => [29, 78, 216, 255],
        }
    }
}

/// Finding annotation drawn when `overlay == OverlayMode::Findings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FindingOverlay {
    /// Sequential 1-based finding number rendered as `#1`, `#2`, ...
    pub number: u32,
    pub severity: OverlaySeverity,
    pub bounds_mm: ArtboardRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Panel annotation drawn when `overlay == OverlayMode::Panels`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PanelOverlay {
    pub id: String,
    /// Panel label (e.g. `"a"`, `"b"`), rendered inside brackets `[a]`, `[b]`.
    pub label: String,
    pub bounds_mm: ArtboardRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_axes_bounds_mm: Option<ArtboardRect>,
}

impl From<&Panel> for PanelOverlay {
    fn from(panel: &Panel) -> Self {
        Self {
            id: panel.id.clone(),
            label: panel.label.clone().unwrap_or_else(|| panel.id.clone()),
            bounds_mm: panel.bounds,
            inner_axes_bounds_mm: panel.inner_axes_bounds,
        }
    }
}

/// Bounding callout emitted for a changed spatial cluster in `OverlayMode::Diff`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiffRegionCallout {
    pub number: u32,
    pub bounds_px: [u32; 4],
    pub bounds_mm: ArtboardRect,
    pub changed_pixels: usize,
}

/// Final downscaled, optionally annotated PNG preview ready for MCP `Content::image` delivery.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedOverlayImage {
    pub width_px: u32,
    pub height_px: u32,
    pub visible_bounds_mm: ArtboardRect,
    /// Straight (unpremultiplied) RGBA8 pixel buffer (`width_px * height_px * 4`).
    pub rgba: Vec<u8>,
    /// Valid PNG-encoded image bytes.
    pub png_bytes: Vec<u8>,
    /// Standard RFC 4648 base64-encoded PNG payload for MCP `image/png` `ToolContent::Image`.
    pub base64_png: String,
    /// Populated in `Diff` mode: structural SSIM score in `[-1.0, 1.0]`.
    pub ssim: Option<f64>,
    /// Populated in `Diff` mode: count of pixels whose RGB delta exceeded threshold.
    pub changed_pixels: Option<usize>,
    /// Populated in `Diff` mode: clustered change bounding callouts (`#1..#K`).
    pub diff_regions: Vec<DiffRegionCallout>,
}

impl RenderedOverlayImage {
    /// Converts this rendered PNG preview into an MCP `image/png` [`ToolContent::Image`].
    pub fn to_mcp_image_content(&self) -> ToolContent {
        ToolContent::png_base64(self.base64_png.clone())
    }
}

/// Validates and crops `preview` to optional `region_mm` (mapping `ArtboardMm` -> source pixels),
/// then downscales to `target_width_px` using `filter`.
pub fn crop_and_downscale_preview(
    preview: &RenderedPreview,
    region_mm: Option<ArtboardRect>,
    target_width_px: u32,
    filter: DownscaleFilter,
) -> Result<(u32, u32, ArtboardRect, Vec<u8>)> {
    let src_w = preview.width_px;
    let src_h = preview.height_px;
    if src_w == 0 || src_h == 0 {
        return Err(McpError::InvalidDimensions {
            width: src_w,
            height: src_h,
        });
    }
    let expected_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(McpError::InvalidDimensions {
            width: src_w,
            height: src_h,
        })?;
    if preview.rgba.len() != expected_len {
        return Err(McpError::InvalidPreviewBuffer {
            expected: expected_len,
            actual: preview.rgba.len(),
            width: src_w,
            height: src_h,
        });
    }

    let ab = preview.bounds_mm;
    let ab_w = ab.width().value();
    let ab_h = ab.height().value();
    if ab_w <= 1e-9 || ab_h <= 1e-9 {
        return Err(McpError::InvalidRegion(
            "preview bounds_mm must have positive width and height".to_string(),
        ));
    }

    let (crop_w, crop_h, visible_mm, cropped_rgba) = if let Some(req_region) = region_mm {
        let inter = ab.intersection(&req_region).ok_or_else(|| {
            McpError::InvalidRegion("requested crop region does not intersect artboard".into())
        })?;
        if inter.width().value() <= 1e-6 || inter.height().value() <= 1e-6 {
            return Err(McpError::InvalidRegion(
                "requested crop region has zero area inside artboard".into(),
            ));
        }

        let rel_x0 = ((inter.left.value() - ab.left.value()) / ab_w).clamp(0.0, 1.0);
        let rel_x1 = ((inter.right.value() - ab.left.value()) / ab_w).clamp(0.0, 1.0);
        let rel_y0 = ((inter.top.value() - ab.top.value()) / ab_h).clamp(0.0, 1.0);
        let rel_y1 = ((inter.bottom.value() - ab.top.value()) / ab_h).clamp(0.0, 1.0);

        let x0 = ((rel_x0 * src_w as f64).floor() as u32).min(src_w - 1);
        let x1 = ((rel_x1 * src_w as f64).ceil() as u32).clamp(x0 + 1, src_w);
        let y0 = ((rel_y0 * src_h as f64).floor() as u32).min(src_h - 1);
        let y1 = ((rel_y1 * src_h as f64).ceil() as u32).clamp(y0 + 1, src_h);

        let cw = x1 - x0;
        let ch = y1 - y0;
        let mut sub = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
        let row_bytes = (cw as usize) * 4;
        for row in y0..y1 {
            let start = ((row as usize) * (src_w as usize) + (x0 as usize)) * 4;
            sub.extend_from_slice(&preview.rgba[start..start + row_bytes]);
        }

        // Refine `visible_mm` to match the exact quantized pixel slice `[x0..x1, y0..y1]`.
        let exact_mm = ArtboardRect::from_mm(
            ab.left.value() + (x0 as f64 / src_w as f64) * ab_w,
            ab.top.value() + (y0 as f64 / src_h as f64) * ab_h,
            ab.left.value() + (x1 as f64 / src_w as f64) * ab_w,
            ab.top.value() + (y1 as f64 / src_h as f64) * ab_h,
        );
        (cw, ch, exact_mm, sub)
    } else {
        (src_w, src_h, ab, preview.rgba.clone())
    };

    let dst_w = target_width_px.clamp(16, 4096);
    let aspect = (crop_h as f64) / (crop_w as f64);
    let dst_h = ((dst_w as f64 * aspect).round() as u32).clamp(16, 4096);

    if crop_w == dst_w && crop_h == dst_h {
        return Ok((dst_w, dst_h, visible_mm, cropped_rgba));
    }

    let downscaled = match filter {
        DownscaleFilter::Area => {
            resample_area_premultiplied(&cropped_rgba, crop_w, crop_h, dst_w, dst_h)
        }
        DownscaleFilter::Lanczos3 => {
            resample_lanczos3_premultiplied(&cropped_rgba, crop_w, crop_h, dst_w, dst_h)
        }
    };

    Ok((dst_w, dst_h, visible_mm, downscaled))
}

/// Renders a clean (`OverlayMode::None`), `Findings`-annotated, or `Panels`-annotated preview PNG.
pub fn render_preview_with_overlay(
    preview: &RenderedPreview,
    region_mm: Option<ArtboardRect>,
    target_width_px: u32,
    filter: DownscaleFilter,
    mode: OverlayMode,
    findings: &[FindingOverlay],
    panels: &[PanelOverlay],
) -> Result<RenderedOverlayImage> {
    if mode == OverlayMode::Diff {
        return Err(McpError::Protocol(
            "OverlayMode::Diff requires two previews; call render_diff_preview instead".into(),
        ));
    }

    let (w, h, visible_mm, mut rgba) =
        crop_and_downscale_preview(preview, region_mm, target_width_px, filter)?;

    if mode != OverlayMode::None {
        let mut pixmap = straight_rgba_to_pixmap(&rgba, w, h)?;
        match mode {
            OverlayMode::None | OverlayMode::Diff => {}
            OverlayMode::Findings => {
                draw_findings_overlay(&mut pixmap, visible_mm, findings);
            }
            OverlayMode::Panels => {
                draw_panels_overlay(&mut pixmap, visible_mm, panels);
            }
        }
        rgba = pixmap_to_straight_rgba(&pixmap);
    }

    let png_bytes = encode_rgba_to_png(&rgba, w, h)?;
    let base64_png = BASE64_STANDARD.encode(&png_bytes);

    Ok(RenderedOverlayImage {
        width_px: w,
        height_px: h,
        visible_bounds_mm: visible_mm,
        rgba,
        png_bytes,
        base64_png,
        ssim: None,
        changed_pixels: None,
        diff_regions: Vec::new(),
    })
}

/// Computes structural `image-compare` SSIM between `old_preview` and `new_preview` and renders
/// a crisp `OverlayMode::Diff` diagnostic PNG highlighting changed ink in magenta/cyan with
/// numbered `#1..#K` bounding callouts.
pub fn render_diff_preview(
    old_preview: &RenderedPreview,
    new_preview: &RenderedPreview,
    region_mm: Option<ArtboardRect>,
    target_width_px: u32,
    filter: DownscaleFilter,
) -> Result<RenderedOverlayImage> {
    let (w, h, visible_mm, old_rgba) =
        crop_and_downscale_preview(old_preview, region_mm, target_width_px, filter)?;
    let (nw, nh, _, new_rgba_raw) =
        crop_and_downscale_preview(new_preview, region_mm, target_width_px, filter)?;

    // Ensure identical raster dimensions even if artboard aspect ratio changed between revisions.
    let new_rgba = if nw == w && nh == h {
        new_rgba_raw
    } else {
        resample_area_premultiplied(&new_rgba_raw, nw, nh, w, h)
    };

    let old_rgb = composite_rgba_over_white(&old_rgba, w, h)?;
    let new_rgb = composite_rgba_over_white(&new_rgba, w, h)?;

    let similarity =
        image_compare::rgb_similarity_structure(&Algorithm::MSSIMSimple, &old_rgb, &new_rgb)
            .map_err(|e| McpError::ImageCompare(e.to_string()))?;

    let mut diff_rgba = vec![255_u8; (w as usize) * (h as usize) * 4];
    let mut changed_mask = vec![false; (w as usize) * (h as usize)];
    let mut changed_pixels = 0usize;
    const CHANNEL_DIFF_THRESHOLD: u8 = 14;

    let old_raw = old_rgb.as_raw();
    let new_raw = new_rgb.as_raw();
    for idx in 0..(w as usize * h as usize) {
        let r0 = old_raw[idx * 3];
        let g0 = old_raw[idx * 3 + 1];
        let b0 = old_raw[idx * 3 + 2];

        let r1 = new_raw[idx * 3];
        let g1 = new_raw[idx * 3 + 1];
        let b1 = new_raw[idx * 3 + 2];

        let delta = r0.abs_diff(r1).max(g0.abs_diff(g1)).max(b0.abs_diff(b1));
        let out_off = idx * 4;

        if delta > CHANNEL_DIFF_THRESHOLD {
            changed_mask[idx] = true;
            changed_pixels += 1;
            let old_luma = u16::from(r0) * 77 + u16::from(g0) * 150 + u16::from(b0) * 29;
            let new_luma = u16::from(r1) * 77 + u16::from(g1) * 150 + u16::from(b1) * 29;
            if new_luma <= old_luma {
                // Added / darkened ink in `new`: high-contrast magenta (`#ec4899`).
                diff_rgba[out_off] = 236;
                diff_rgba[out_off + 1] = 72;
                diff_rgba[out_off + 2] = 153;
                diff_rgba[out_off + 3] = 255;
            } else {
                // Removed / lightened ink from `old`: high-contrast cyan (`#06b6d4`).
                diff_rgba[out_off] = 6;
                diff_rgba[out_off + 1] = 182;
                diff_rgba[out_off + 2] = 212;
                diff_rgba[out_off + 3] = 255;
            }
        } else {
            // Gently fade unchanged context toward white (`62%` new + `38%` white) so callouts stand out.
            diff_rgba[out_off] = ((u16::from(r1) * 62 + 255 * 38) / 100) as u8;
            diff_rgba[out_off + 1] = ((u16::from(g1) * 62 + 255 * 38) / 100) as u8;
            diff_rgba[out_off + 2] = ((u16::from(b1) * 62 + 255 * 38) / 100) as u8;
            diff_rgba[out_off + 3] = 255;
        }
    }

    let diff_regions = cluster_diff_regions(&changed_mask, w, h, visible_mm);
    if !diff_regions.is_empty() {
        let mut pixmap = straight_rgba_to_pixmap(&diff_rgba, w, h)?;
        let mut placed_badges = Vec::new();
        for region in &diff_regions {
            let [x0, y0, x1, y1] = region.bounds_px;
            let bx0 = x0.saturating_sub(3).max(1) as f32;
            let by0 = y0.saturating_sub(3).max(1) as f32;
            let bx1 = (x1 + 3).min(w.saturating_sub(2)).max(x0 + 2) as f32;
            let by1 = (y1 + 3).min(h.saturating_sub(2)).max(y0 + 2) as f32;
            draw_stroked_box(
                &mut pixmap,
                bx0,
                by0,
                bx1,
                by1,
                [190, 24, 93, 245],
                None,
                1.75,
                None,
            );
            let badge_label = format!("#{}", region.number);
            draw_callout_pill(
                &mut pixmap,
                bx0 as i32,
                by0 as i32,
                &badge_label,
                [190, 24, 93, 255],
                &mut placed_badges,
            );
        }
        diff_rgba = pixmap_to_straight_rgba(&pixmap);
    }

    let png_bytes = encode_rgba_to_png(&diff_rgba, w, h)?;
    let base64_png = BASE64_STANDARD.encode(&png_bytes);

    Ok(RenderedOverlayImage {
        width_px: w,
        height_px: h,
        visible_bounds_mm: visible_mm,
        rgba: diff_rgba,
        png_bytes,
        base64_png,
        ssim: Some(similarity.score),
        changed_pixels: Some(changed_pixels),
        diff_regions,
    })
}

/// Encodes a straight RGBA8 pixel buffer into PNG bytes.
pub fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(McpError::InvalidPreviewBuffer {
            expected,
            actual: rgba.len(),
            width,
            height,
        });
    }
    let mut png_bytes = Vec::with_capacity(expected / 4 + 256);
    {
        let mut encoder = Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
    }
    Ok(png_bytes)
}

// ============================================================================
// Analytical Premultiplied Area & Separable Lanczos3 Resamplers
// ============================================================================

/// Exact 2D fractional-box area integration in premultiplied RGBA space.
/// Guarantees energy conservation on sub-pixel `0.25 pt` vector hairlines.
fn resample_area_premultiplied(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    // Precompute horizontal overlap spans `(ix_start, weights)` for every destination column.
    let x_taps: Vec<(usize, Vec<f64>)> = (0..dst_w)
        .map(|dx| compute_box_weights(dx, scale_x, src_w as usize))
        .collect();
    let y_taps: Vec<(usize, Vec<f64>)> = (0..dst_h)
        .map(|dy| compute_box_weights(dy, scale_y, src_h as usize))
        .collect();

    let mut out = vec![0_u8; (dst_w as usize) * (dst_h as usize) * 4];
    let src_stride = (src_w as usize) * 4;

    for (dy, (iy0, wy_list)) in y_taps.iter().enumerate() {
        for (dx, (ix0, wx_list)) in x_taps.iter().enumerate() {
            let mut pr = 0.0_f64;
            let mut pg = 0.0_f64;
            let mut pb = 0.0_f64;
            let mut pa = 0.0_f64;
            let mut w_sum = 0.0_f64;

            for (ky, &wy) in wy_list.iter().enumerate() {
                let row_base = (iy0 + ky) * src_stride;
                for (kx, &wx) in wx_list.iter().enumerate() {
                    let w = wx * wy;
                    let off = row_base + (ix0 + kx) * 4;
                    let a = f64::from(src[off + 3]) / 255.0;
                    pr += f64::from(src[off]) * a * w;
                    pg += f64::from(src[off + 1]) * a * w;
                    pb += f64::from(src[off + 2]) * a * w;
                    pa += a * w;
                    w_sum += w;
                }
            }

            let out_off = (dy * (dst_w as usize) + dx) * 4;
            if w_sum > 1e-12 && pa > 1e-9 {
                let norm_a = (pa / w_sum).clamp(0.0, 1.0);
                let r = ((pr / pa).round()).clamp(0.0, 255.0) as u8;
                let g = ((pg / pa).round()).clamp(0.0, 255.0) as u8;
                let b = ((pb / pa).round()).clamp(0.0, 255.0) as u8;
                let a_u8 = ((norm_a * 255.0).round()).clamp(0.0, 255.0) as u8;
                out[out_off] = r;
                out[out_off + 1] = g;
                out[out_off + 2] = b;
                out[out_off + 3] = a_u8;
            }
        }
    }

    out
}

fn compute_box_weights(dst_idx: u32, scale: f64, src_limit: usize) -> (usize, Vec<f64>) {
    let s0 = (dst_idx as f64) * scale;
    let s1 = ((dst_idx + 1) as f64) * scale;
    let start = (s0.floor() as usize).min(src_limit.saturating_sub(1));
    let end = (s1.ceil() as usize).clamp(start + 1, src_limit);
    let mut weights = Vec::with_capacity(end - start);
    for i in start..end {
        let left = s0.max(i as f64);
        let right = s1.min((i + 1) as f64);
        let w = (right - left).max(0.0);
        weights.push(w);
    }
    (start, weights)
}

/// Separable horizontal + vertical 3-lobe Lanczos resampling in premultiplied RGBA space.
fn resample_lanczos3_premultiplied(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let x_taps = build_lanczos3_taps(src_w as usize, dst_w as usize);
    let y_taps = build_lanczos3_taps(src_h as usize, dst_h as usize);

    // Horizontal pass into premultiplied `[pr, pg, pb, pa]` float buffer (`dst_w * src_h`).
    let mut horiz = vec![[0.0_f32; 4]; (dst_w as usize) * (src_h as usize)];
    for sy in 0..(src_h as usize) {
        let src_row = sy * (src_w as usize) * 4;
        let dst_row = sy * (dst_w as usize);
        for (dx, (ix0, weights)) in x_taps.iter().enumerate() {
            let mut acc = [0.0_f32; 4];
            for (k, &w) in weights.iter().enumerate() {
                let off = src_row + (ix0 + k) * 4;
                let a = f32::from(src[off + 3]) / 255.0;
                acc[0] += f32::from(src[off]) * a * w;
                acc[1] += f32::from(src[off + 1]) * a * w;
                acc[2] += f32::from(src[off + 2]) * a * w;
                acc[3] += a * w;
            }
            horiz[dst_row + dx] = acc;
        }
    }

    // Vertical pass into straight RGBA8 output (`dst_w * dst_h * 4`).
    let mut out = vec![0_u8; (dst_w as usize) * (dst_h as usize) * 4];
    for (dy, (iy0, weights)) in y_taps.iter().enumerate() {
        for dx in 0..(dst_w as usize) {
            let mut acc = [0.0_f32; 4];
            for (k, &w) in weights.iter().enumerate() {
                let p = horiz[(iy0 + k) * (dst_w as usize) + dx];
                acc[0] += p[0] * w;
                acc[1] += p[1] * w;
                acc[2] += p[2] * w;
                acc[3] += p[3] * w;
            }
            let out_off = (dy * (dst_w as usize) + dx) * 4;
            let pa = acc[3].clamp(0.0, 1.0);
            if pa > 1e-6 {
                out[out_off] = (acc[0] / pa).round().clamp(0.0, 255.0) as u8;
                out[out_off + 1] = (acc[1] / pa).round().clamp(0.0, 255.0) as u8;
                out[out_off + 2] = (acc[2] / pa).round().clamp(0.0, 255.0) as u8;
                out[out_off + 3] = (pa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    out
}

fn build_lanczos3_taps(src_len: usize, dst_len: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src_len as f64 / dst_len as f64;
    let filter_scale = ratio.max(1.0);
    let support = 3.0 * filter_scale;

    (0..dst_len)
        .map(|dst_i| {
            let center = (dst_i as f64 + 0.5) * ratio - 0.5;
            let left = ((center - support).floor() as isize).max(0) as usize;
            let right = ((center + support).ceil() as isize)
                .min(src_len as isize - 1)
                .max(0) as usize;

            let mut weights = Vec::with_capacity(right.saturating_sub(left) + 1);
            let mut sum = 0.0_f64;
            for src_i in left..=right {
                let x = (src_i as f64 - center) / filter_scale;
                let w = lanczos3_kernel(x);
                weights.push(w);
                sum += w;
            }
            let norm: Vec<f32> = if sum.abs() > 1e-12 {
                weights.into_iter().map(|w| (w / sum) as f32).collect()
            } else {
                vec![1.0]
            };
            (left, norm)
        })
        .collect()
}

fn lanczos3_kernel(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-9 {
        1.0
    } else if ax >= 3.0 {
        0.0
    } else {
        sinc_pi(x) * sinc_pi(x / 3.0)
    }
}

fn sinc_pi(x: f64) -> f64 {
    let px = std::f64::consts::PI * x;
    px.sin() / px
}

// ============================================================================
// `tiny-skia` Overlay Drawing Helpers
// ============================================================================

fn straight_rgba_to_pixmap(rgba: &[u8], w: u32, h: u32) -> Result<Pixmap> {
    let mut pixmap = Pixmap::new(w, h).ok_or(McpError::InvalidDimensions {
        width: w,
        height: h,
    })?;
    for (dst, src) in pixmap.pixels_mut().iter_mut().zip(rgba.as_chunks::<4>().0) {
        *dst = ColorU8::from_rgba(src[0], src[1], src[2], src[3]).premultiply();
    }
    Ok(pixmap)
}

fn pixmap_to_straight_rgba(pixmap: &Pixmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixmap.pixels().len() * 4);
    for &px in pixmap.pixels() {
        let c = PremultipliedColorU8::demultiply(&px);
        out.push(c.red());
        out.push(c.green());
        out.push(c.blue());
        out.push(c.alpha());
    }
    out
}

fn composite_rgba_over_white(rgba: &[u8], w: u32, h: u32) -> Result<RgbImage> {
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in rgba.as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        let inv = 255_u16.saturating_sub(a);
        let r = ((u16::from(px[0]) * a + 255 * inv + 127) / 255) as u8;
        let g = ((u16::from(px[1]) * a + 255 * inv + 127) / 255) as u8;
        let b = ((u16::from(px[2]) * a + 255 * inv + 127) / 255) as u8;
        rgb.push(r);
        rgb.push(g);
        rgb.push(b);
    }
    RgbImage::from_raw(w, h, rgb).ok_or(McpError::InvalidDimensions {
        width: w,
        height: h,
    })
}

fn mm_rect_to_px_rect(
    rect_mm: ArtboardRect,
    visible_mm: ArtboardRect,
    img_w: u32,
    img_h: u32,
    min_pad_px: f32,
) -> Option<[f32; 4]> {
    if !rect_mm.intersects(&visible_mm) {
        return None;
    }
    let vw = visible_mm.width().value();
    let vh = visible_mm.height().value();
    if vw <= 1e-9 || vh <= 1e-9 {
        return None;
    }

    let mut x0 = (((rect_mm.left.value() - visible_mm.left.value()) / vw) * img_w as f64) as f32;
    let mut x1 = (((rect_mm.right.value() - visible_mm.left.value()) / vw) * img_w as f64) as f32;
    let mut y0 = (((rect_mm.top.value() - visible_mm.top.value()) / vh) * img_h as f64) as f32;
    let mut y1 = (((rect_mm.bottom.value() - visible_mm.top.value()) / vh) * img_h as f64) as f32;

    // Expand zero-thickness axis/stroke lines so their diagnostic box is always visible.
    if (x1 - x0) < min_pad_px * 2.0 {
        let mid = 0.5 * (x0 + x1);
        x0 = mid - min_pad_px;
        x1 = mid + min_pad_px;
    }
    if (y1 - y0) < min_pad_px * 2.0 {
        let mid = 0.5 * (y0 + y1);
        y0 = mid - min_pad_px;
        y1 = mid + min_pad_px;
    }

    let max_x = (img_w as f32 - 1.5).max(1.5);
    let max_y = (img_h as f32 - 1.5).max(1.5);
    x0 = x0.clamp(1.0, max_x - 2.0);
    x1 = x1.clamp(x0 + 2.0, max_x);
    y0 = y0.clamp(1.0, max_y - 2.0);
    y1 = y1.clamp(y0 + 2.0, max_y);

    Some([x0, y0, x1, y1])
}

fn draw_findings_overlay(
    pixmap: &mut Pixmap,
    visible_mm: ArtboardRect,
    findings: &[FindingOverlay],
) {
    let img_w = pixmap.width();
    let img_h = pixmap.height();
    let mut placed_badges: Vec<[i32; 4]> = Vec::with_capacity(findings.len());

    for finding in findings {
        let Some([x0, y0, x1, y1]) =
            mm_rect_to_px_rect(finding.bounds_mm, visible_mm, img_w, img_h, 3.0)
        else {
            continue;
        };

        draw_stroked_box(
            pixmap,
            x0,
            y0,
            x1,
            y1,
            finding.severity.stroke_rgba(),
            Some(finding.severity.tint_rgba()),
            2.0,
            None,
        );

        let badge_text = format!("#{}", finding.number);
        draw_callout_pill(
            pixmap,
            x0.round() as i32,
            y0.round() as i32,
            &badge_text,
            finding.severity.badge_rgba(),
            &mut placed_badges,
        );
    }
}

fn draw_panels_overlay(pixmap: &mut Pixmap, visible_mm: ArtboardRect, panels: &[PanelOverlay]) {
    let img_w = pixmap.width();
    let img_h = pixmap.height();
    let mut placed_badges: Vec<[i32; 4]> = Vec::with_capacity(panels.len());

    for panel in panels {
        if let Some([x0, y0, x1, y1]) =
            mm_rect_to_px_rect(panel.bounds_mm, visible_mm, img_w, img_h, 2.0)
        {
            draw_stroked_box(
                pixmap,
                x0,
                y0,
                x1,
                y1,
                [8, 145, 178, 245], // crisp cyan-600
                Some([6, 182, 212, 18]),
                2.0,
                Some(&[6.0, 4.0]),
            );

            if let Some(axes_mm) = panel.inner_axes_bounds_mm
                && let Some([ax0, ay0, ax1, ay1]) =
                    mm_rect_to_px_rect(axes_mm, visible_mm, img_w, img_h, 2.0)
            {
                draw_stroked_box(
                    pixmap,
                    ax0,
                    ay0,
                    ax1,
                    ay1,
                    [79, 70, 229, 225], // indigo inner plot axes box
                    None,
                    1.5,
                    Some(&[3.0, 3.0]),
                );
            }

            let badge_text = format!("[{}]", panel.label);
            draw_callout_pill(
                pixmap,
                x0.round() as i32 + 2,
                (y0.round() as i32) + 22, // anchor inside top-left corner of panel
                &badge_text,
                [14, 116, 144, 255],
                &mut placed_badges,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_stroked_box(
    pixmap: &mut Pixmap,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke_rgba: [u8; 4],
    fill_rgba: Option<[u8; 4]>,
    stroke_width: f32,
    dash_pattern: Option<&[f32]>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1);
    pb.line_to(x0, y1);
    pb.close();
    let Some(path) = pb.finish() else {
        return;
    };

    if let Some([fr, fg, fb, fa]) = fill_rgba {
        let mut fill_paint = Paint::default();
        fill_paint.set_color(Color::from_rgba8(fr, fg, fb, fa));
        fill_paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &fill_paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let mut stroke_paint = Paint::default();
    stroke_paint.set_color(Color::from_rgba8(
        stroke_rgba[0],
        stroke_rgba[1],
        stroke_rgba[2],
        stroke_rgba[3],
    ));
    stroke_paint.anti_alias = true;

    let mut stroke = Stroke {
        width: stroke_width,
        line_cap: LineCap::Butt,
        line_join: LineJoin::Miter,
        ..Stroke::default()
    };
    if let Some(pattern) = dash_pattern {
        stroke.dash = StrokeDash::new(pattern.to_vec(), 0.0);
    }

    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
}

/// Draws a high-contrast rounded callout pill badge (`#1`, `[a]`, ...) clamped strictly inside
/// `[2..img_w-2, 2..img_h-2]` with automatic collision avoidance against previously placed pills.
fn draw_callout_pill(
    pixmap: &mut Pixmap,
    anchor_x: i32,
    anchor_top_y: i32,
    text: &str,
    bg_rgba: [u8; 4],
    placed_badges: &mut Vec<[i32; 4]>,
) {
    let img_w = pixmap.width() as i32;
    let img_h = pixmap.height() as i32;
    if img_w < 16 || img_h < 16 {
        return;
    }

    let glyph_scale = if img_w < 180 || img_h < 120 { 1 } else { 2 };
    let (tw, th) = measure_badge_text_px(text, glyph_scale);
    let pad_x = if glyph_scale == 2 { 5 } else { 3 };
    let pad_y = if glyph_scale == 2 { 4 } else { 2 };
    let pill_w = (tw as i32 + pad_x * 2).min(img_w - 4).max(8);
    let pill_h = (th as i32 + pad_y * 2).min(img_h - 4).max(8);

    // Prefer sitting right above `anchor_top_y`; flip below if near the top image border.
    let mut bx = anchor_x.clamp(2, (img_w - pill_w - 2).max(2));
    let mut by = if anchor_top_y - pill_h - 2 >= 2 {
        anchor_top_y - pill_h - 2
    } else {
        (anchor_top_y + 2).clamp(2, (img_h - pill_h - 2).max(2))
    };

    // Nudge non-destructively if overlapping an earlier callout badge.
    for _ in 0..20 {
        let candidate = [bx, by, bx + pill_w, by + pill_h];
        let overlaps = placed_badges.iter().any(|p| {
            candidate[0] < p[2] + 2
                && candidate[2] + 2 > p[0]
                && candidate[1] < p[3] + 2
                && candidate[3] + 2 > p[1]
        });
        if !overlaps {
            break;
        }
        if bx + pill_w + 4 + pill_w <= img_w - 2 {
            bx += pill_w + 3;
        } else {
            bx = 2;
            by = (by + pill_h + 3).min((img_h - pill_h - 2).max(2));
        }
    }

    placed_badges.push([bx, by, bx + pill_w, by + pill_h]);

    if let Some(pill_path) = build_rounded_rect_path(
        bx as f32,
        by as f32,
        pill_w as f32,
        pill_h as f32,
        4.0_f32.min(pill_h as f32 * 0.45),
    ) {
        let mut bg_paint = Paint::default();
        bg_paint.set_color(Color::from_rgba8(
            bg_rgba[0], bg_rgba[1], bg_rgba[2], bg_rgba[3],
        ));
        bg_paint.anti_alias = true;
        pixmap.fill_path(
            &pill_path,
            &bg_paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );

        let mut border_paint = Paint::default();
        border_paint.set_color(Color::from_rgba8(255, 255, 255, 245));
        border_paint.anti_alias = true;
        let border_stroke = Stroke {
            width: 1.5,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &pill_path,
            &border_paint,
            &border_stroke,
            Transform::identity(),
            None,
        );
    }

    draw_badge_text(
        pixmap,
        bx + pad_x,
        by + pad_y,
        text,
        glyph_scale,
        [255, 255, 255, 255],
    );
}

fn build_rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.clamp(0.0, 0.5 * w.min(h));
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

fn cluster_diff_regions(
    changed_mask: &[bool],
    w: u32,
    h: u32,
    visible_mm: ArtboardRect,
) -> Vec<DiffRegionCallout> {
    const TILE: u32 = 16;
    let gw = w.div_ceil(TILE);
    let gh = h.div_ceil(TILE);
    let mut tile_counts = vec![0usize; (gw * gh) as usize];

    for py in 0..h {
        let row_off = (py * w) as usize;
        let ty = py / TILE;
        for px in 0..w {
            if changed_mask[row_off + px as usize] {
                let tx = px / TILE;
                tile_counts[(ty * gw + tx) as usize] += 1;
            }
        }
    }

    let mut visited = vec![false; (gw * gh) as usize];
    let mut raw_clusters: Vec<([u32; 4], usize)> = Vec::new();
    let mut queue = VecDeque::new();

    for ty in 0..gh {
        for tx in 0..gw {
            let start_idx = (ty * gw + tx) as usize;
            if visited[start_idx] || tile_counts[start_idx] == 0 {
                continue;
            }
            visited[start_idx] = true;
            queue.push_back((tx, ty));

            let mut min_tx = tx;
            let mut max_tx = tx;
            let mut min_ty = ty;
            let mut max_ty = ty;
            let mut cluster_px_count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                min_tx = min_tx.min(cx);
                max_tx = max_tx.max(cx);
                min_ty = min_ty.min(cy);
                max_ty = max_ty.max(cy);
                cluster_px_count += tile_counts[(cy * gw + cx) as usize];

                for ny in cy.saturating_sub(1)..=(cy + 1).min(gh - 1) {
                    for nx in cx.saturating_sub(1)..=(cx + 1).min(gw - 1) {
                        let nidx = (ny * gw + nx) as usize;
                        if !visited[nidx] && tile_counts[nidx] > 0 {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            if cluster_px_count >= 2 {
                // Tighten pixel bounding box within `[min_tx..=max_tx, min_ty..=max_ty]`.
                let px0_scan = min_tx * TILE;
                let px1_scan = ((max_tx + 1) * TILE).min(w);
                let py0_scan = min_ty * TILE;
                let py1_scan = ((max_ty + 1) * TILE).min(h);

                let mut bx0 = px1_scan;
                let mut bx1 = px0_scan;
                let mut by0 = py1_scan;
                let mut by1 = py0_scan;
                for y in py0_scan..py1_scan {
                    let ro = (y * w) as usize;
                    for x in px0_scan..px1_scan {
                        if changed_mask[ro + x as usize] {
                            bx0 = bx0.min(x);
                            bx1 = bx1.max(x + 1);
                            by0 = by0.min(y);
                            by1 = by1.max(y + 1);
                        }
                    }
                }
                if bx1 > bx0 && by1 > by0 {
                    raw_clusters.push(([bx0, by0, bx1, by1], cluster_px_count));
                }
            }
        }
    }

    raw_clusters.sort_by_key(|(b, _)| (b[1], b[0]));
    raw_clusters.truncate(20);

    let vw = visible_mm.width().value();
    let vh = visible_mm.height().value();

    raw_clusters
        .into_iter()
        .enumerate()
        .map(|(idx, (b, count))| {
            let mm_rect = ArtboardRect::from_mm(
                visible_mm.left.value() + (b[0] as f64 / w as f64) * vw,
                visible_mm.top.value() + (b[1] as f64 / h as f64) * vh,
                visible_mm.left.value() + (b[2] as f64 / w as f64) * vw,
                visible_mm.top.value() + (b[3] as f64 / h as f64) * vh,
            );
            DiffRegionCallout {
                number: (idx + 1) as u32,
                bounds_px: b,
                bounds_mm: mm_rect,
                changed_pixels: count,
            }
        })
        .collect()
}
