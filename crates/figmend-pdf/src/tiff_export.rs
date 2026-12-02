use std::io::Cursor;
use std::path::Path;

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder as _};
use serde::{Deserialize, Serialize};
use tiff::encoder::{Compression, Predictor, Rational, TiffEncoder, colortype};
use tiff::tags::{ResolutionUnit, Tag};

use crate::error::PdfError;
use crate::rasterizer::{PdfRenderOptions, render_pdf_page};

/// Options for compact scientific TIFF export (`LZW` + horizontal differencing `Predictor = 2`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TiffExportOptions {
    pub dpi: f64,
    /// Optional journal file-size cap in megabytes (`1 MB = 1_000_000` decimal or MiB — we use standard `1024 * 1024` bytes per MiB).
    pub max_file_size_mb: Option<f64>,
    /// When `true` and `max_file_size_mb` is exceeded, return `Err(PdfError::FileSizeExceeded)`.
    pub enforce_size_cap: bool,
}

impl Default for TiffExportOptions {
    fn default() -> Self {
        Self {
            dpi: 600.0,
            max_file_size_mb: None,
            enforce_size_cap: true,
        }
    }
}

/// Metadata report produced after encoding a TIFF or PNG file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RasterExportReport {
    pub width_px: u32,
    pub height_px: u32,
    pub dpi: f64,
    pub compression: String,
    pub predictor: u16,
    pub bytes_written: u64,
    pub size_mb: f64,
    pub within_size_cap: bool,
}

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;
const TIFF_TAG_ICC_PROFILE: u16 = 34675;

/// Encode packed 8-bit RGB (`3 * width * height` bytes) as an LZW + `Predictor = 2` TIFF in memory.
pub fn encode_rgb_tiff_lzw_bytes(
    width: u32,
    height: u32,
    rgb8: &[u8],
    dpi: f64,
    icc_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, PdfError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| PdfError::InvalidArgument("RGB image dimensions overflow".to_string()))?;
    if rgb8.len() != expected {
        return Err(PdfError::InvalidArgument(format!(
            "RGB8 buffer length {} does not match {}x{}x3 ({expected})",
            rgb8.len(),
            width,
            height
        )));
    }
    let dpi_rat = dpi_to_rational(dpi)?;

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut tiff = TiffEncoder::new(&mut cursor)?
            .with_compression(Compression::Lzw)
            .with_predictor(Predictor::Horizontal);
        let mut img = tiff.new_image::<colortype::RGB8>(width, height)?;
        img.resolution(ResolutionUnit::Inch, dpi_rat);
        img.encoder().write_tag(Tag::Software, "FigMend")?;
        if let Some(icc) = icc_bytes
            && !icc.is_empty()
        {
            img.encoder()
                .write_tag(Tag::Unknown(TIFF_TAG_ICC_PROFILE), icc)?;
        }
        img.write_data(rgb8)?;
    }
    Ok(cursor.into_inner())
}

/// Export an RGB8 or RGBA8 buffer to a compact scientific TIFF file (`LZW`, `Predictor = 2`),
/// checking `max_file_size_mb`.
pub fn export_tiff_file(
    path: impl AsRef<Path>,
    width: u32,
    height: u32,
    src_pixels: &[u8],
    has_alpha: bool,
    opts: &TiffExportOptions,
) -> Result<RasterExportReport, PdfError> {
    let (tiff_bytes, report) =
        encode_tiff_with_options(width, height, src_pixels, has_alpha, opts)?;
    write_atomic(path.as_ref(), &tiff_bytes)?;
    Ok(report)
}

/// In-memory counterpart to [`export_tiff_file`] returning `(tiff_bytes, report)`.
pub fn encode_tiff_with_options(
    width: u32,
    height: u32,
    src_pixels: &[u8],
    has_alpha: bool,
    opts: &TiffExportOptions,
) -> Result<(Vec<u8>, RasterExportReport), PdfError> {
    let stride = if has_alpha { 4 } else { 3 };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(stride))
        .ok_or_else(|| PdfError::InvalidArgument("image dimensions overflow".to_string()))?;
    if src_pixels.len() != expected {
        return Err(PdfError::InvalidArgument(format!(
            "pixel buffer length {} does not match {}x{}x{}",
            src_pixels.len(),
            width,
            height,
            stride
        )));
    }

    let tiff_bytes = {
        let rgb8: std::borrow::Cow<'_, [u8]> = if has_alpha {
            let mut flat = Vec::with_capacity((width as usize) * (height as usize) * 3);
            for px in src_pixels.as_chunks::<4>().0 {
                let a = u16::from(px[3]);
                let inv = 255 - a;
                flat.push(((u16::from(px[0]) * a + 255 * inv + 127) / 255) as u8);
                flat.push(((u16::from(px[1]) * a + 255 * inv + 127) / 255) as u8);
                flat.push(((u16::from(px[2]) * a + 255 * inv + 127) / 255) as u8);
            }
            std::borrow::Cow::Owned(flat)
        } else {
            std::borrow::Cow::Borrowed(src_pixels)
        };
        encode_rgb_tiff_lzw_bytes(width, height, &rgb8, opts.dpi, None)?
    };

    let bytes_written = tiff_bytes.len() as u64;
    let size_mb = (bytes_written as f64) / BYTES_PER_MB;
    let within_size_cap = opts.max_file_size_mb.is_none_or(|cap| size_mb <= cap);

    if !within_size_cap
        && opts.enforce_size_cap
        && let Some(max_mb) = opts.max_file_size_mb
    {
        return Err(PdfError::FileSizeExceeded {
            actual_bytes: bytes_written,
            actual_mb: size_mb,
            max_mb,
        });
    }

    let report = RasterExportReport {
        width_px: width,
        height_px: height,
        dpi: opts.dpi,
        compression: "LZW".to_string(),
        predictor: 2,
        bytes_written,
        size_mb,
        within_size_cap,
    };

    Ok((tiff_bytes, report))
}

/// Encode an RGBA8 buffer as a PNG with physical `pHYs` DPI metadata and optional file-size cap check.
pub fn encode_png_with_dpi(
    width: u32,
    height: u32,
    rgba8: &[u8],
    dpi: f64,
    max_file_size_mb: Option<f64>,
    enforce_size_cap: bool,
) -> Result<(Vec<u8>, RasterExportReport), PdfError> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(PdfError::InvalidArgument(
            "dpi must be a positive finite number".to_string(),
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| PdfError::InvalidArgument("PNG image dimensions overflow".to_string()))?;
    if rgba8.len() != expected {
        return Err(PdfError::InvalidArgument(format!(
            "RGBA8 buffer length {} does not match {}x{}x4",
            rgba8.len(),
            width,
            height
        )));
    }

    let mut raw_png = Vec::new();
    {
        let encoder = PngEncoder::new(&mut raw_png);
        encoder.write_image(rgba8, width, height, ExtendedColorType::Rgba8)?;
    }
    let png_bytes = inject_png_phys_dpi(&raw_png, dpi);

    let bytes_written = png_bytes.len() as u64;
    let size_mb = (bytes_written as f64) / BYTES_PER_MB;
    let within_size_cap = max_file_size_mb.is_none_or(|cap| size_mb <= cap);

    if !within_size_cap
        && enforce_size_cap
        && let Some(max_mb) = max_file_size_mb
    {
        return Err(PdfError::FileSizeExceeded {
            actual_bytes: bytes_written,
            actual_mb: size_mb,
            max_mb,
        });
    }

    let report = RasterExportReport {
        width_px: width,
        height_px: height,
        dpi,
        compression: "Deflate".to_string(),
        predictor: 0,
        bytes_written,
        size_mb,
        within_size_cap,
    };

    Ok((png_bytes, report))
}

/// Render a PDF page at `opts.dpi` via `hayro` and export directly to a compact `LZW + Predictor = 2` TIFF.
pub fn export_pdf_page_to_tiff(
    pdf_bytes: &[u8],
    page_index: usize,
    output_path: impl AsRef<Path>,
    opts: &TiffExportOptions,
) -> Result<RasterExportReport, PdfError> {
    let rendered = render_pdf_page(
        pdf_bytes,
        &PdfRenderOptions {
            page_index,
            target_width_px: None,
            dpi: opts.dpi,
            supersample: 1,
            opaque_white_bg: true,
        },
    )?;
    export_tiff_file(
        output_path,
        rendered.width_px,
        rendered.height_px,
        &rendered.rgba8,
        true,
        opts,
    )
}

fn dpi_to_rational(dpi: f64) -> Result<Rational, PdfError> {
    if !dpi.is_finite() || dpi <= 0.0 || dpi > 1_000_000.0 {
        return Err(PdfError::InvalidArgument(format!(
            "invalid DPI value: {dpi}"
        )));
    }
    let rounded = dpi.round();
    if (dpi - rounded).abs() < 1e-4 {
        Ok(Rational {
            n: rounded as u32,
            d: 1,
        })
    } else {
        Ok(Rational {
            n: (dpi * 1000.0).round() as u32,
            d: 1000,
        })
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), PdfError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut tmp, data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| PdfError::Io(e.error))?;
    Ok(())
}

/// Insert a standard PNG `pHYs` chunk right after `IHDR` specifying `pixels_per_meter = round(dpi / 0.0254)`.
fn inject_png_phys_dpi(png: &[u8], dpi: f64) -> Vec<u8> {
    // PNG signature (8 bytes) + IHDR length(4) + "IHDR"(4) + data(13) + CRC(4) = 33 bytes
    if png.len() < 33 || &png[0..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return png.to_vec();
    }
    let ppm = ((dpi / 0.0254).round().clamp(1.0, f64::from(u32::MAX))) as u32;
    let mut payload = [0u8; 13];
    payload[0..4].copy_from_slice(b"pHYs");
    payload[4..8].copy_from_slice(&ppm.to_be_bytes());
    payload[8..12].copy_from_slice(&ppm.to_be_bytes());
    payload[12] = 1; // unit = meter

    let crc = png_crc32(&payload);
    let mut out = Vec::with_capacity(png.len() + 21);
    out.extend_from_slice(&png[..33]);
    out.extend_from_slice(&9u32.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png[33..]);
    out
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}
