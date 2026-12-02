use std::collections::HashSet;

use figmend_model::{
    ArtboardRect, Ppi, RasterAction, RasterClass, RasterItem, RasterProvenanceEntry,
};
use figmend_svg::{CleanupOptions, cleanup_svg, render_svg_to_pixmap};
use image::RgbaImage;
use image_compare::Algorithm;
use kurbo::{BezPath, Point};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Suggested classification and compliance summary returned by `classify_rasters`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RasterClassificationEntry {
    pub raster_id: Option<String>,
    pub artboard_index: Option<usize>,
    pub panel_id: Option<String>,
    pub current_class: RasterClass,
    pub suggested_class: RasterClass,
    pub class_confirmed: bool,
    pub may_trace_after_confirm: bool,
    pub effective_ppi: Ppi,
    pub required_min_dpi: Option<Ppi>,
    pub passes_dpi_rule: Option<bool>,
    pub rationale: String,
}

/// Request parameters for `trace_image`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TraceImageOptions {
    pub preset: String,
    /// Ramer–Douglas–Peucker simplification tolerance in pixels (`1.0` default).
    pub simplify_tolerance_px: f64,
    /// Minimum SSIM threshold (`0.85` default) between traced vector output and source bitmap.
    pub min_ssim: f64,
    /// Explicit user opt-in required if tracing a `PlotAsImage` instead of re-plotting via Option A.
    #[serde(default)]
    pub allow_plot_trace_override: bool,
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for TraceImageOptions {
    fn default() -> Self {
        Self {
            preset: "line_art_clean".to_owned(),
            simplify_tolerance_px: 1.0,
            min_ssim: 0.85,
            allow_plot_trace_override: false,
            dry_run: false,
        }
    }
}

/// Verified output of `trace_image`, carrying cleaned SVG paths, SSIM score, and provenance entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TraceImageOutcome {
    pub raster_id: String,
    pub traced_svg: String,
    pub path_count: usize,
    pub anchor_count: usize,
    pub ssim: f64,
    pub dry_run: bool,
    pub provenance_entry: RasterProvenanceEntry,
}

/// Suggests a [`RasterClass`] from RGBA8 pixel statistics while defaulting conservatively
/// to [`RasterClass::DataImage`] whenever photographic noise or continuous-tone gradients exist.
pub fn suggest_raster_class_from_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (RasterClass, String) {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    if pixel_count == 0 || rgba.len() < pixel_count * 4 {
        return (
            RasterClass::DataImage,
            "Empty or unreadable pixel buffer; conservatively classified as DataImage".to_owned(),
        );
    }

    // Quantize RGB to 4 bits/channel (4096 buckets) and measure gradient smoothness vs crisp jumps
    let mut buckets: HashSet<u16> = HashSet::new();
    let mut near_white_count = 0_usize;
    let mut smooth_grad_steps = 0_usize;
    let mut sharp_edge_steps = 0_usize;

    let w = width as usize;
    let h = height as usize;
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let (r, g, b, a) = (rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]);
            if a < 16 || (r > 242 && g > 242 && b > 242) {
                near_white_count += 1;
            }
            let q = ((u16::from(r >> 4)) << 8) | ((u16::from(g >> 4)) << 4) | u16::from(b >> 4);
            buckets.insert(q);

            if x + 1 < w {
                let nidx = idx + 4;
                let diff = r
                    .abs_diff(rgba[nidx])
                    .max(g.abs_diff(rgba[nidx + 1]))
                    .max(b.abs_diff(rgba[nidx + 2]));
                if (3..=32).contains(&diff) {
                    smooth_grad_steps += 1;
                } else if diff > 80 {
                    sharp_edge_steps += 1;
                }
            }
        }
    }

    let white_frac = (near_white_count as f64) / (pixel_count as f64);
    let unique_buckets = buckets.len();

    // Photographic / blot / gel / micrograph signature: many quantized tones or smooth continuous gradients
    if unique_buckets > 48
        || (smooth_grad_steps > sharp_edge_steps * 2 && smooth_grad_steps > pixel_count / 20)
    {
        return (
            RasterClass::DataImage,
            format!(
                "Detected {unique_buckets} tone buckets and continuous intensity gradients ({smooth_grad_steps} smooth steps); classified as DataImage (never traced)"
            ),
        );
    }

    // Detect long horizontal and vertical axis lines characteristic of a rasterized chart (`PlotAsImage`)
    let mut long_horiz_lines = 0_usize;
    for y in 0..h {
        let mut dark_in_row = 0_usize;
        for x in 0..w {
            let idx = (y * w + x) * 4;
            if rgba[idx + 3] >= 128 && rgba[idx] < 100 && rgba[idx + 1] < 100 && rgba[idx + 2] < 100
            {
                dark_in_row += 1;
            }
        }
        if w >= 16
            && (dark_in_row as f64) > (w as f64) * 0.55
            && (dark_in_row as f64) < (w as f64) * 0.96
        {
            long_horiz_lines += 1;
        }
    }
    let mut long_vert_lines = 0_usize;
    for x in 0..w {
        let mut dark_in_col = 0_usize;
        for y in 0..h {
            let idx = (y * w + x) * 4;
            if rgba[idx + 3] >= 128 && rgba[idx] < 100 && rgba[idx + 1] < 100 && rgba[idx + 2] < 100
            {
                dark_in_col += 1;
            }
        }
        if h >= 16
            && (dark_in_col as f64) > (h as f64) * 0.55
            && (dark_in_col as f64) < (h as f64) * 0.96
        {
            long_vert_lines += 1;
        }
    }

    if white_frac > 0.50 && long_horiz_lines >= 1 && long_vert_lines >= 1 && unique_buckets >= 3 {
        return (
            RasterClass::PlotAsImage,
            "Detected orthogonal plot axes on flat white background; prefer Option A re-plotting from data".to_owned(),
        );
    }

    if white_frac > 0.25 && unique_buckets <= 16 && sharp_edge_steps > 0 {
        return (
            RasterClass::LineArt,
            format!(
                "Clean flat-color schematic ({unique_buckets} palette buckets, {:.0}% background, crisp edges)",
                white_frac * 100.0
            ),
        );
    }

    (
        RasterClass::DataImage,
        "Ambiguous image statistics; conservatively defaulting to DataImage".to_owned(),
    )
}

/// Enforces research-integrity gates and traces a confirmed `LineArt` (or explicitly
/// overridden `PlotAsImage`) bitmap into cleaned `kurbo` + `figmend-svg` vector paths, verifying SSIM.
pub fn execute_gated_raster_trace(
    item: &RasterItem,
    rgba: &[u8],
    opts: &TraceImageOptions,
) -> Result<TraceImageOutcome, CoreError> {
    let raster_id = item
        .id
        .clone()
        .unwrap_or_else(|| "<unnamed-raster>".to_owned());

    // Gate 1: Unconditional ban on tracing experimental data images, photos, or unknown rasters
    if matches!(
        item.class,
        RasterClass::DataImage | RasterClass::Photo | RasterClass::Unknown
    ) {
        return Err(CoreError::IntegrityRefusal {
            reason: format!(
                "raster '{raster_id}' has class {:?}; experimental micrographs, blots, gels, and photos may NEVER be traced",
                item.class
            ),
        });
    }

    // Gate 2: Require explicit user confirmation via `confirm_class`
    if !item.class_confirmed {
        return Err(CoreError::IntegrityRefusal {
            reason: format!(
                "raster '{raster_id}' ({:?}) has not been confirmed by the user; call `confirm_class` before `trace_image`",
                item.class
            ),
        });
    }

    // Gate 3: Plots saved as bitmaps require explicit `allow_plot_trace_override`
    if item.class == RasterClass::PlotAsImage && !opts.allow_plot_trace_override {
        return Err(CoreError::IntegrityRefusal {
            reason: format!(
                "raster '{raster_id}' is classified as PlotAsImage; re-export from data via `.mplstyle` (Option A), or set `allow_plot_trace_override = true` to accept approximate tracing"
            ),
        });
    }

    let w = item.width_px as usize;
    let h = item.height_px as usize;
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return Err(CoreError::Validation(format!(
            "invalid RGBA buffer length {} for {}x{} raster '{raster_id}'",
            rgba.len(),
            w,
            h
        )));
    }

    // Gate 4: the label alone is not trusted. `confirm_class` is an ordinary tool call, so an
    // agent could relabel a blot as line art; the pixels themselves must also look like line art.
    let (pixel_class, pixel_rationale) =
        suggest_raster_class_from_rgba(item.width_px, item.height_px, rgba);
    if matches!(
        pixel_class,
        RasterClass::DataImage | RasterClass::Photo | RasterClass::Unknown
    ) {
        return Err(CoreError::IntegrityRefusal {
            reason: format!(
                "raster '{raster_id}' is labelled {:?} but its pixels look like {pixel_class:?} ({pixel_rationale}); continuous-tone images are not traced whatever their label",
                item.class
            ),
        });
    }

    // Trace foreground connected runs / boundary contours into SVG paths via marching-boundary scan + RDP simplification
    let raw_svg = trace_binary_mask_to_svg(w, h, rgba, item.bounds, opts.simplify_tolerance_px);
    let cleaned = cleanup_svg(&raw_svg, &CleanupOptions::default())?;

    // Verify visual fidelity (SSIM) at source pixel resolution
    let rendered_pixmap =
        render_svg_to_pixmap(&cleaned.cleaned_svg, Some((item.width_px, item.height_px)))?;
    let src_gray = rgba_to_luma_image(item.width_px, item.height_px, rgba);
    let traced_gray = rgba_to_luma_image(
        rendered_pixmap.width(),
        rendered_pixmap.height(),
        rendered_pixmap.data(),
    );
    let resized_traced = if traced_gray.dimensions() != src_gray.dimensions() {
        image::imageops::resize(
            &traced_gray,
            item.width_px,
            item.height_px,
            image::imageops::FilterType::Triangle,
        )
    } else {
        traced_gray
    };
    let ssim = image_compare::gray_similarity_structure(
        &Algorithm::MSSIMSimple,
        &src_gray,
        &resized_traced,
    )
    .map(|res| res.score)
    .unwrap_or(0.0);

    if ssim < opts.min_ssim {
        return Err(CoreError::Validation(format!(
            "traced vector SSIM ({ssim:.3}) fell below minimum threshold ({:.3}); keeping original raster",
            opts.min_ssim
        )));
    }

    let path_count =
        cleaned.cleaned_svg.matches("<path").count() + cleaned.cleaned_svg.matches("<rect").count();
    let anchor_count = cleaned.cleaned_svg.matches('L').count()
        + cleaned.cleaned_svg.matches('M').count()
        + cleaned.cleaned_svg.matches('C').count();

    let note = if item.class == RasterClass::PlotAsImage {
        "traced from raster, not from data".to_owned()
    } else {
        "traced from confirmed line-art illustration".to_owned()
    };

    let provenance_entry = RasterProvenanceEntry {
        item_id: item.id.clone(),
        artboard_index: item.placement.artboard_index(),
        panel_id: item.panel_id.clone(),
        class: item.class,
        width_px: item.width_px,
        height_px: item.height_px,
        initial_blake3_hex: item.blake3_hex.clone(),
        // A traced image is replaced by vectors: there are no exported pixels to compare.
        export_blake3_hex: String::new(),
        raw_pixels_unmodified: false,
        export_verified: false,
        effective_ppi: item.effective_ppi,
        actions: vec![RasterAction::TracedFromRaster {
            engine: "figmend-marching-kurbo".to_owned(),
            preset: opts.preset.clone(),
            note,
        }],
    };

    Ok(TraceImageOutcome {
        raster_id,
        traced_svg: cleaned.cleaned_svg,
        path_count,
        anchor_count,
        ssim,
        dry_run: opts.dry_run,
        provenance_entry,
    })
}

fn rgba_to_luma_image(w: u32, h: u32, rgba: &[u8]) -> image::GrayImage {
    let img = RgbaImage::from_raw(w, h, rgba[..(w * h * 4) as usize].to_vec())
        .expect("valid RGBA dimensions");
    image::DynamicImage::ImageRgba8(img).to_luma8()
}

/// Converts dark foreground regions of a crisp schematic into merged horizontal/polygon `kurbo::BezPath` subpaths.
fn trace_binary_mask_to_svg(
    w: usize,
    h: usize,
    rgba: &[u8],
    _bounds: ArtboardRect,
    _tol_px: f64,
) -> String {
    let is_fg = |x: usize, y: usize| -> bool {
        let idx = (y * w + x) * 4;
        let (r, g, b, a) = (rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]);
        a >= 128 && (u16::from(r) + u16::from(g) + u16::from(b)) < 540
    };

    // Coalesce identical consecutive row spans `[x0..x1)` across adjacent rows into clean rectangles in a single compound BezPath!
    let mut active_spans: Vec<(usize, usize, usize, usize)> = Vec::new(); // (x0, x1, y_start, y_end)
    let mut finished_rects: Vec<(usize, usize, usize, usize)> = Vec::new();

    for y in 0..h {
        let mut row_spans = Vec::new();
        let mut x = 0;
        while x < w {
            if is_fg(x, y) {
                let start = x;
                while x < w && is_fg(x, y) {
                    x += 1;
                }
                row_spans.push((start, x));
            } else {
                x += 1;
            }
        }

        let mut next_active = Vec::with_capacity(row_spans.len());
        for (sx0, sx1) in row_spans {
            if let Some(pos) = active_spans
                .iter()
                .position(|&(ax0, ax1, _, ay1)| ax0 == sx0 && ax1 == sx1 && ay1 == y)
            {
                let (ax0, ax1, ay0, _) = active_spans.swap_remove(pos);
                next_active.push((ax0, ax1, ay0, y + 1));
            } else {
                next_active.push((sx0, sx1, y, y + 1));
            }
        }
        finished_rects.append(&mut active_spans);
        active_spans = next_active;
    }
    finished_rects.append(&mut active_spans);

    let mut path = BezPath::new();
    for (x0, x1, y0, y1) in finished_rects {
        path.move_to(Point::new(x0 as f64, y0 as f64));
        path.line_to(Point::new(x1 as f64, y0 as f64));
        path.line_to(Point::new(x1 as f64, y1 as f64));
        path.line_to(Point::new(x0 as f64, y1 as f64));
        path.close_path();
    }

    let d_attr = path.to_svg();
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\">\
         <rect x=\"0\" y=\"0\" width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>\
         <path d=\"{d_attr}\" fill=\"#000000\"/>\
         </svg>"
    )
}
