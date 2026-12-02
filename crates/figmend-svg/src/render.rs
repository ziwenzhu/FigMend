use std::sync::{Arc, OnceLock};

use image::RgbImage;
use image_compare::Algorithm;
use serde::{Deserialize, Serialize};

use crate::error::{Result, SvgError};

/// Result of comparing before/after in-memory `resvg` renders via structural SSIM.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RenderComparison {
    /// Structural similarity score in `[-1.0, 1.0]` (`1.0` = identical).
    pub ssim: f64,
    /// Rendered raster width in pixels.
    pub width: u32,
    /// Rendered raster height in pixels.
    pub height: u32,
}

static SHARED_FONTDB: OnceLock<(Arc<usvg::fontdb::Database>, String)> = OnceLock::new();

/// Loads and caches the system font database once per process so `<text>` elements
/// render accurately in `usvg` + `resvg` without repeatedly scanning font directories.
fn shared_fontdb() -> &'static (Arc<usvg::fontdb::Database>, String) {
    SHARED_FONTDB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();

        let preferred_families = [
            "Arial",
            "Liberation Sans",
            "Segoe UI",
            "Helvetica",
            "DejaVu Sans",
            "Calibri",
            "Verdana",
            "Tahoma",
        ];

        let mut chosen_sans = None;
        for candidate in preferred_families {
            let exists = db.faces().any(|face| {
                face.families
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
            });
            if exists {
                chosen_sans = Some(candidate.to_string());
                break;
            }
        }

        let default_family = chosen_sans
            .or_else(|| {
                db.faces()
                    .find_map(|f| f.families.first().map(|(n, _)| n.clone()))
            })
            .unwrap_or_else(|| "Arial".to_string());

        db.set_sans_serif_family(&default_family);
        (Arc::new(db), default_family)
    })
}

fn make_usvg_options() -> usvg::Options<'static> {
    let (fontdb, default_family) = shared_fontdb();
    usvg::Options {
        fontdb: Arc::clone(fontdb),
        font_family: default_family.clone(),
        ..usvg::Options::default()
    }
}

/// Computes target `(width, height)` pixel dimensions for rendering an SVG of `(svg_w, svg_h)`,
/// clamping so `image-compare`'s 8x8 SSIM window always has sufficient resolution while staying fast.
fn compute_render_dimensions(svg_w: f32, svg_h: f32, max_dim: u32) -> Result<(u32, u32)> {
    if !svg_w.is_finite() || !svg_h.is_finite() || svg_w <= 0.0 || svg_h <= 0.0 {
        return Err(SvgError::Render(format!(
            "invalid SVG viewport dimensions: {svg_w}x{svg_h}"
        )));
    }
    let max_dim = max_dim.clamp(64, 2048) as f32;
    let min_target_long_side = 256.0_f32.min(max_dim);
    let long_side = svg_w.max(svg_h);

    let scale = if long_side > max_dim {
        max_dim / long_side
    } else if long_side < min_target_long_side {
        min_target_long_side / long_side
    } else {
        1.0
    };

    let w = ((svg_w * scale).round() as u32).clamp(16, 2048);
    let h = ((svg_h * scale).round() as u32).clamp(16, 2048);
    Ok((w, h))
}

/// Renders an SVG string in memory to an opaque white-backed `tiny_skia::Pixmap` via `usvg` + `resvg`,
/// with system fonts loaded so live `<text>` and `<tspan>` elements render faithfully.
///
/// NOTE: `usvg::Tree` is strictly used here as a read-only rasterization oracle and is NEVER used
/// to modify or serialize SVG output.
pub fn render_svg_to_pixmap(
    svg_data: &str,
    target_size: Option<(u32, u32)>,
) -> Result<tiny_skia::Pixmap> {
    let opt = make_usvg_options();
    let tree = usvg::Tree::from_str(svg_data, &opt).map_err(|e| SvgError::Render(e.to_string()))?;
    let size = tree.size();

    let (w, h) = match target_size {
        Some((tw, th)) => (tw.clamp(16, 4096), th.clamp(16, 4096)),
        None => compute_render_dimensions(size.width(), size.height(), 800)?,
    };

    let mut pixmap = tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| SvgError::Render(format!("failed to allocate {w}x{h} pixmap")))?;
    pixmap.fill(tiny_skia::Color::WHITE);

    let sx = w as f32 / size.width();
    let sy = h as f32 / size.height();
    let transform = tiny_skia::Transform::from_scale(sx, sy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Ok(pixmap)
}

fn pixmap_to_rgb_image(pixmap: &tiny_skia::Pixmap) -> Result<RgbImage> {
    let w = pixmap.width();
    let h = pixmap.height();
    let data = pixmap.data();
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in data.as_chunks::<4>().0 {
        // `pixmap` is pre-filled with opaque white (alpha = 255), so premultiplied RGBA
        // channels match unpremultiplied RGB directly. Handle any residual alpha < 255 safely.
        let a = px[3];
        if a == 255 {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        } else if a == 0 {
            rgb.push(255);
            rgb.push(255);
            rgb.push(255);
        } else {
            let af = u16::from(a);
            let inv = 255_u16.saturating_sub(af);
            let r = (u16::from(px[0]) + inv).min(255) as u8;
            let g = (u16::from(px[1]) + inv).min(255) as u8;
            let b = (u16::from(px[2]) + inv).min(255) as u8;
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    RgbImage::from_raw(w, h, rgb)
        .ok_or_else(|| SvgError::ImageCompare("failed to construct RgbImage from Pixmap".into()))
}

/// Renders both `before_svg` and `after_svg` to identically sized `tiny_skia::Pixmap` buffers
/// (loading system fonts) and computes structural SSIM via `image-compare`.
pub fn compare_svg_renders(
    before_svg: &str,
    after_svg: &str,
    max_dim: u32,
) -> Result<RenderComparison> {
    let opt = make_usvg_options();
    let before_tree =
        usvg::Tree::from_str(before_svg, &opt).map_err(|e| SvgError::Render(e.to_string()))?;
    let after_tree =
        usvg::Tree::from_str(after_svg, &opt).map_err(|e| SvgError::Render(e.to_string()))?;

    let (w, h) = compute_render_dimensions(
        before_tree.size().width(),
        before_tree.size().height(),
        max_dim,
    )?;

    let mut before_pm = tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| SvgError::Render(format!("failed to allocate {w}x{h} pixmap")))?;
    before_pm.fill(tiny_skia::Color::WHITE);
    resvg::render(
        &before_tree,
        tiny_skia::Transform::from_scale(
            w as f32 / before_tree.size().width(),
            h as f32 / before_tree.size().height(),
        ),
        &mut before_pm.as_mut(),
    );

    let mut after_pm = tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| SvgError::Render(format!("failed to allocate {w}x{h} pixmap")))?;
    after_pm.fill(tiny_skia::Color::WHITE);
    resvg::render(
        &after_tree,
        tiny_skia::Transform::from_scale(
            w as f32 / after_tree.size().width(),
            h as f32 / after_tree.size().height(),
        ),
        &mut after_pm.as_mut(),
    );

    let before_rgb = pixmap_to_rgb_image(&before_pm)?;
    let after_rgb = pixmap_to_rgb_image(&after_pm)?;

    let similarity =
        image_compare::rgb_similarity_structure(&Algorithm::MSSIMSimple, &before_rgb, &after_rgb)
            .map_err(|e| SvgError::ImageCompare(e.to_string()))?;

    Ok(RenderComparison {
        ssim: similarity.score,
        width: w,
        height: h,
    })
}
