//! Measures a finished file as the journal will receive it, instead of trusting the settings
//! it was exported with.

use std::fs;
use std::io::BufReader;
use std::path::Path;

use figmend_rules::{DIMENSION_TOLERANCE_MM, ProfileValue, ResolvedProfile, Severity};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a raster file (TIFF, PNG, JPEG) actually contains.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RasterFileInfo {
    pub format: String,
    pub width_px: u32,
    pub height_px: u32,
    /// Resolution stored in the file, if any.
    pub dpi: Option<f64>,
    /// Printed size at the stored resolution.
    pub width_mm: Option<f64>,
    pub height_mm: Option<f64>,
    pub color: String,
    pub has_alpha: bool,
    pub compression: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyIssue {
    pub severity: Severity,
    pub message: String,
}

fn bad(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

fn finish(
    format: &str,
    (width_px, height_px): (u32, u32),
    dpi: Option<f64>,
    color: String,
    has_alpha: bool,
    compression: Option<String>,
) -> RasterFileInfo {
    let dpi = dpi.filter(|d| d.is_finite() && *d > 0.0);
    RasterFileInfo {
        format: format.to_owned(),
        width_px,
        height_px,
        dpi,
        width_mm: dpi.map(|d| f64::from(width_px) / d * 25.4),
        height_mm: dpi.map(|d| f64::from(height_px) / d * 25.4),
        color,
        has_alpha,
        compression,
    }
}

/// Reads size, stored resolution, colour and compression from a TIFF, PNG or JPEG file.
pub fn probe_raster_file(path: &Path) -> std::io::Result<RasterFileInfo> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => {
            let reader = png::Decoder::new(BufReader::new(fs::File::open(path)?))
                .read_info()
                .map_err(|e| bad(e.to_string()))?;
            let info = reader.info();
            let dpi = info.pixel_dims.and_then(|d| {
                matches!(d.unit, png::Unit::Meter).then(|| f64::from(d.xppu) * 0.0254)
            });
            let alpha = matches!(
                info.color_type,
                png::ColorType::Rgba | png::ColorType::GrayscaleAlpha
            ) || info.trns.is_some();
            Ok(finish(
                "png",
                (info.width, info.height),
                dpi,
                format!("{:?} {}-bit", info.color_type, info.bit_depth as u8),
                alpha,
                None,
            ))
        }
        "tif" | "tiff" => {
            use tiff::decoder::ifd::Value;
            use tiff::tags::Tag;
            let mut dec = tiff::decoder::Decoder::new(BufReader::new(fs::File::open(path)?))
                .map_err(|e| bad(e.to_string()))?;
            let dims = dec.dimensions().map_err(|e| bad(e.to_string()))?;
            let color = dec.colortype().map_err(|e| bad(e.to_string()))?;
            let x_res = match dec.find_tag(Tag::XResolution).ok().flatten() {
                Some(Value::Rational(n, d)) if d != 0 => Some(f64::from(n) / f64::from(d)),
                _ => None,
            };
            // ResolutionUnit: 2 = inch (the default), 3 = centimetre, 1 = no unit.
            let unit = dec
                .find_tag(Tag::ResolutionUnit)
                .ok()
                .flatten()
                .and_then(|v| v.into_u32().ok())
                .unwrap_or(2);
            let dpi = match unit {
                2 => x_res,
                3 => x_res.map(|r| r * 2.54),
                _ => None,
            };
            let compression = dec
                .find_tag(Tag::Compression)
                .ok()
                .flatten()
                .and_then(|v| v.into_u32().ok())
                .map(|c| {
                    match c {
                        1 => "none",
                        5 => "LZW",
                        7 => "JPEG",
                        8 | 32946 => "Deflate",
                        32773 => "PackBits",
                        _ => "other",
                    }
                    .to_owned()
                });
            let color_text = format!("{color:?}");
            let alpha = color_text.contains("RGBA") || color_text.contains("GrayA");
            Ok(finish("tiff", dims, dpi, color_text, alpha, compression))
        }
        "jpg" | "jpeg" => {
            let bytes = fs::read(path)?;
            if !bytes.starts_with(&[0xFF, 0xD8]) {
                return Err(bad("not a JPEG file"));
            }
            let (mut dpi, mut dims, mut comps) = (None, None, None);
            let mut i = 2;
            while i + 4 <= bytes.len() && bytes[i] == 0xFF {
                let marker = bytes[i + 1];
                let len = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
                let seg = &bytes[i + 4..(i + 2 + len).min(bytes.len())];
                let be = |o: usize| f64::from(u16::from_be_bytes([seg[o], seg[o + 1]]));
                if marker == 0xE0 && seg.starts_with(b"JFIF\0") && seg.len() >= 12 {
                    dpi = match seg[7] {
                        1 => Some(be(8)),
                        2 => Some(be(8) * 2.54),
                        _ => None,
                    };
                }
                let is_frame =
                    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_frame && seg.len() >= 6 {
                    dims = Some((be(3) as u32, be(1) as u32));
                    comps = Some(seg[5]);
                    break;
                }
                if marker == 0xDA {
                    break;
                }
                i += 2 + len;
            }
            let color = match comps {
                Some(1) => "Gray",
                Some(3) => "RGB",
                Some(4) => "CMYK",
                _ => "unknown",
            };
            Ok(finish(
                "jpeg",
                dims.ok_or_else(|| bad("JPEG has no frame header"))?,
                dpi,
                color.to_owned(),
                false,
                Some("JPEG".to_owned()),
            ))
        }
        other => Err(bad(format!(
            "'{other}' is not a raster format FigMend can measure"
        ))),
    }
}

/// Format and size checks that apply to any finished file.
pub fn verify_file_against_profile(path: &Path, profile: &ResolvedProfile) -> Vec<VerifyIssue> {
    let mut issues = Vec::new();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let same = |a: &str| {
        let norm = |s: &str| match s {
            "tif" => "tiff".to_owned(),
            "jpeg" => "jpg".to_owned(),
            s => s.to_owned(),
        };
        norm(&a.to_ascii_lowercase()) == norm(&ext)
    };
    let f = &profile.formats;
    if f.refused.iter().any(|x| same(x)) {
        issues.push(VerifyIssue {
            severity: Severity::Fail,
            message: format!("The journal does not accept .{ext} files"),
        });
    } else if !f.preferred.iter().chain(&f.raster).any(|x| same(x)) {
        issues.push(VerifyIssue {
            severity: Severity::Warn,
            message: format!(
                ".{ext} is not among the formats the profile lists ({})",
                f.preferred
                    .iter()
                    .chain(&f.raster)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    if let Ok(meta) = fs::metadata(path)
        && meta.len() > f.max_file_size_bytes()
    {
        issues.push(VerifyIssue {
            severity: Severity::Fail,
            message: format!(
                "File is {:.1} MB (maximum {:.0} MB)",
                meta.len() as f64 / 1_048_576.0,
                f.max_file_size_mb
            ),
        });
    }
    issues
}

/// Judges a measured raster file against the profile.
pub fn verify_raster_against_profile(
    info: &RasterFileInfo,
    profile: &ResolvedProfile,
) -> Vec<VerifyIssue> {
    let mut issues = Vec::new();
    let mut push = |severity, message: String| issues.push(VerifyIssue { severity, message });
    let recommended = |v: ProfileValue| profile.value_notes.get(&v).is_some_and(|n| n.recommended);

    let Some(dpi) = info.dpi else {
        push(
            Severity::Fail,
            format!(
                "The file stores no resolution, so its printed size is undefined ({} x {} px)",
                info.width_px, info.height_px
            ),
        );
        return issues;
    };
    let r = &profile.raster;
    if dpi + 0.5 < r.photo_min_dpi.value() {
        push(
            Severity::Fail,
            format!(
                "Resolution is {dpi:.0} dpi (minimum {:.0} dpi for photographs)",
                r.photo_min_dpi.value()
            ),
        );
    } else if dpi + 0.5 < r.combination_min_dpi.value() {
        push(
            Severity::Warn,
            format!(
                "Resolution is {dpi:.0} dpi: enough for a photograph ({:.0} dpi), not for an image that also holds text or lines ({:.0} dpi)",
                r.photo_min_dpi.value(),
                r.combination_min_dpi.value()
            ),
        );
    }
    if let Some(max) = r.max_dpi
        && dpi - 0.5 > max.value()
    {
        push(
            Severity::Warn,
            format!(
                "Resolution is {dpi:.0} dpi (the journal resamples above {:.0} dpi)",
                max.value()
            ),
        );
    }

    let (w, h) = (
        info.width_mm.unwrap_or_default(),
        info.height_mm.unwrap_or_default(),
    );
    let widths = &profile.widths_mm;
    let mut columns = vec![widths.single.value(), widths.double.value()];
    columns.extend(widths.one_and_half.map(|m| m.value()));
    if w > widths.double.value() + DIMENSION_TOLERANCE_MM {
        push(
            Severity::Fail,
            format!(
                "Printed width is {w:.1} mm at {dpi:.0} dpi (maximum {:.1} mm)",
                widths.double.value()
            ),
        );
    } else if !widths.any_width_in_range
        && !widths.allow_narrower
        && !columns
            .iter()
            .any(|c| (c - w).abs() <= DIMENSION_TOLERANCE_MM)
    {
        push(
            Severity::Warn,
            format!(
                "Printed width is {w:.1} mm at {dpi:.0} dpi, which is not one of the journal's column widths"
            ),
        );
    }
    if h > profile.max_height_mm.value() + DIMENSION_TOLERANCE_MM {
        push(
            if recommended(ProfileValue::MaxHeight) {
                Severity::Warn
            } else {
                Severity::Fail
            },
            format!(
                "Printed height is {h:.1} mm (maximum {:.1} mm)",
                profile.max_height_mm.value()
            ),
        );
    }
    if info.color.contains("CMYK") && !profile.color.allow_cmyk {
        push(
            if recommended(ProfileValue::ColorMode) {
                Severity::Warn
            } else {
                Severity::Fail
            },
            "The file is CMYK; the journal asks for RGB".to_owned(),
        );
    }
    if info.has_alpha {
        push(
            Severity::Warn,
            "The file has a transparency channel; flatten it onto white".to_owned(),
        );
    }
    if info.format == "tiff" && info.compression.as_deref() == Some("none") {
        push(
            Severity::Warn,
            "The TIFF is uncompressed; LZW compression makes it smaller without loss".to_owned(),
        );
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_png_without_resolution_fails_and_one_with_it_is_measured() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile = figmend_rules::ProfileCatalog::builtin()
            .expect("builtin")
            .resolve("nature", None)
            .expect("nature");

        // 1051 px at 300 dpi = 89.0 mm: Nature's single column.
        let rgba = vec![255u8; 1051 * 40 * 4];
        let (with_dpi, _) =
            figmend_pdf::encode_png_with_dpi(1051, 40, &rgba, 300.0, None, false).expect("png");
        let a = dir.path().join("a.png");
        fs::write(&a, with_dpi).expect("write");
        let info = probe_raster_file(&a).expect("probe");
        assert_eq!((info.width_px, info.height_px), (1051, 40));
        assert!((info.dpi.expect("dpi") - 300.0).abs() < 0.5);
        assert!((info.width_mm.expect("mm") - 89.0).abs() < 0.2);
        let issues = verify_raster_against_profile(&info, &profile);
        assert!(
            issues.iter().all(|i| i.severity != Severity::Fail),
            "{issues:?}"
        );

        let b = dir.path().join("b.png");
        image::RgbImage::new(20, 20).save(&b).expect("save");
        let info = probe_raster_file(&b).expect("probe");
        assert!(info.dpi.is_none());
        let issues = verify_raster_against_profile(&info, &profile);
        assert!(issues.iter().any(|i| i.severity == Severity::Fail));
    }

    #[test]
    fn a_refused_format_is_reported() {
        let profile = figmend_rules::ProfileCatalog::builtin()
            .expect("builtin")
            .resolve("jci", None)
            .expect("jci");
        let issues = verify_file_against_profile(Path::new("Figure 1.jpg"), &profile);
        assert!(
            issues
                .iter()
                .any(|i| i.severity == Severity::Fail && i.message.contains("does not accept"))
        );
    }
}
