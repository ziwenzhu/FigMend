use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::{TRANSPARENT, WHITE};
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use image::RgbaImage;
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};

use crate::error::PdfError;
use crate::geometry::PT_PER_INCH;
use crate::inspector::{AiCompatibility, detect_ai_compatibility};

/// Options for pure-Rust `hayro` PDF page rasterization.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfRenderOptions {
    /// 0-based page / artboard index.
    pub page_index: usize,
    /// Target output width in pixels. When `None`, `dpi` sets the output resolution.
    pub target_width_px: Option<u32>,
    /// Target output resolution in DPI when `target_width_px` is `None` (default `300.0`).
    pub dpi: f64,
    /// Supersampling factor (`1..=4`). Rendering at `2x` or `3x` and downsampling preserves
    /// `0.25 pt` scientific hairlines in 800 px previews (`render_preview`).
    pub supersample: u8,
    /// Composite over opaque white paper (`true`) or transparent backdrop (`false`).
    pub opaque_white_bg: bool,
}

impl Default for PdfRenderOptions {
    fn default() -> Self {
        Self {
            page_index: 0,
            target_width_px: Some(800),
            dpi: 300.0,
            supersample: 2,
            opaque_white_bg: true,
        }
    }
}

/// Rendered RGBA8 bitmap of a PDF page produced by `hayro`.
#[derive(Clone, Debug)]
pub struct RenderedPage {
    pub page_index: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub effective_dpi: f64,
    /// Unpremultiplied RGBA8 row-major pixel buffer (`width_px * height_px * 4` bytes).
    pub rgba8: Vec<u8>,
}

impl RenderedPage {
    /// Convert RGBA8 buffer to tightly packed 3-channel RGB8 bytes, compositing over white if needed.
    pub fn to_rgb8(&self) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((self.width_px as usize) * (self.height_px as usize) * 3);
        for px in self.rgba8.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            if a == 255 {
                rgb.extend_from_slice(&px[..3]);
            } else {
                let inv = 255 - a;
                let r = ((u16::from(px[0]) * a + 255 * inv + 127) / 255) as u8;
                let g = ((u16::from(px[1]) * a + 255 * inv + 127) / 255) as u8;
                let b = ((u16::from(px[2]) * a + 255 * inv + 127) / 255) as u8;
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        rgb
    }

    /// Encode this rendered page as a PNG byte vector in memory.
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, PdfError> {
        let img = RgbaImage::from_raw(self.width_px, self.height_px, self.rgba8.clone())
            .ok_or_else(|| PdfError::InvalidArgument("invalid RGBA buffer length".to_string()))?;
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png)?;
        Ok(buf.into_inner())
    }
}

/// Render a page of a PDF or PDF-compatible `.ai` byte slice in pure Rust using `hayro`.
pub fn render_pdf_page(bytes: &[u8], opts: &PdfRenderOptions) -> Result<RenderedPage, PdfError> {
    if let AiCompatibility::NeedsIllustratorOrVc { reason } = detect_ai_compatibility(bytes) {
        return Err(PdfError::NeedsIllustratorOrVc { reason });
    }

    let supersample = opts.supersample.clamp(1, 4);
    let pdf_data: Arc<Vec<u8>> = Arc::new(bytes.to_vec());
    let pdf = Pdf::new(pdf_data)
        .map_err(|e| PdfError::Syntax(format!("hayro failed to parse PDF for rendering: {e:?}")))?;

    let pages = pdf.pages();
    let page = pages.get(opts.page_index).ok_or_else(|| {
        PdfError::InvalidArgument(format!(
            "page index {} out of bounds (document has {} pages)",
            opts.page_index,
            pages.len()
        ))
    })?;

    let (page_w_pt, page_h_pt) = page.render_dimensions();
    if page_w_pt <= 0.0 || page_h_pt <= 0.0 {
        return Err(PdfError::InvalidArgument(
            "PDF page has non-positive render dimensions".to_string(),
        ));
    }

    let (final_w, final_h, base_scale, effective_dpi) = if let Some(target_w) = opts.target_width_px
    {
        if target_w == 0 {
            return Err(PdfError::InvalidArgument(
                "target_width_px must be >= 1".to_string(),
            ));
        }
        let scale = f64::from(target_w) / f64::from(page_w_pt);
        let target_h = ((f64::from(page_h_pt) * scale).round() as u32).max(1);
        (target_w, target_h, scale, scale * PT_PER_INCH)
    } else {
        if !opts.dpi.is_finite() || opts.dpi <= 0.0 {
            return Err(PdfError::InvalidArgument(
                "dpi must be a positive finite number".to_string(),
            ));
        }
        let scale = opts.dpi / PT_PER_INCH;
        let target_w = ((f64::from(page_w_pt) * scale).round() as u32).max(1);
        let target_h = ((f64::from(page_h_pt) * scale).round() as u32).max(1);
        (target_w, target_h, scale, opts.dpi)
    };

    // Cap internal vello_cpu u16 render target safely within u16::MAX (<= 16384 px per side).
    let max_ss_scale = (16384.0 / f64::from(page_w_pt.max(page_h_pt))).max(0.01);
    let hi_scale = (base_scale * f64::from(supersample)).min(max_ss_scale) as f32;

    let cache = RenderCache::new();
    let interpreter_settings = InterpreterSettings::default();
    let render_settings = RenderSettings {
        force_image_interpolation: true,
        ..RenderSettings::default()
    };
    let pixmap_settings = PixmapSettings {
        x_scale: hi_scale,
        y_scale: hi_scale,
        bg_color: if opts.opaque_white_bg {
            WHITE
        } else {
            TRANSPARENT
        },
    };

    let pixmap = render(
        page,
        &cache,
        &interpreter_settings,
        &render_settings,
        &pixmap_settings,
    );
    let raw_w = u32::from(pixmap.width());
    let raw_h = u32::from(pixmap.height());
    let raw_rgba = pixmap.take_rgba8(ImageAlphaType::Alpha);

    if raw_w == final_w && raw_h == final_h {
        return Ok(RenderedPage {
            page_index: opts.page_index,
            width_px: final_w,
            height_px: final_h,
            effective_dpi,
            rgba8: raw_rgba,
        });
    }

    let hi_img = RgbaImage::from_raw(raw_w, raw_h, raw_rgba).ok_or_else(|| {
        PdfError::InvalidArgument(
            "rendered pixmap dimensions did not match byte buffer".to_string(),
        )
    })?;
    let resized = image::imageops::resize(&hi_img, final_w, final_h, FilterType::Lanczos3);

    Ok(RenderedPage {
        page_index: opts.page_index,
        width_px: final_w,
        height_px: final_h,
        effective_dpi,
        rgba8: resized.into_raw(),
    })
}
