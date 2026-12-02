use std::path::{Path, PathBuf};
use std::time::Duration;

use figmend_model::{
    ColorMode, ModelSource, Ppi, ProvenanceManifest, RasterAction, compute_blake3_hex,
};
use serde::{Deserialize, Serialize};

use crate::error::PdfError;
use crate::ghostscript::{
    GhostscriptJob, GsColorStrategy, discover_ghostscript_binary, run_ghostscript_finish,
};
use crate::inspector::{PdfColorSpace, inspect_pdf_bytes};
use crate::model_bridge::inspection_to_figure_model_with_source;
use crate::rasterizer::{PdfRenderOptions, render_pdf_page};
use crate::tiff_export::{
    RasterExportReport, TiffExportOptions, encode_png_with_dpi, export_tiff_file,
};

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

/// Verification summary from checking an exported PDF with `lopdf`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfLopdfVerification {
    pub all_fonts_embedded: bool,
    pub has_type3_fonts: bool,
    pub color_spaces: Vec<PdfColorSpace>,
    pub bytes_written: u64,
    pub within_size_cap: bool,
}

/// Configuration for `finish_pdf_and_rasterize` (`finish_output` / `fix_for_submission`).
#[derive(Clone, Debug)]
pub struct FinishPdfOptions {
    pub source_label: String,
    pub output_dir: PathBuf,
    pub file_stem: String,
    pub page_index: usize,
    /// `Rgb` or `Grayscale`. `Cmyk` is refused.
    pub target_color_mode: ColorMode,
    pub dpi: f64,
    pub export_pdf: bool,
    pub use_ghostscript_if_available: bool,
    pub export_tiff: bool,
    pub export_png: bool,
    pub max_file_size_mb: Option<f64>,
    pub enforce_size_cap: bool,
    pub profile_id: Option<String>,
    pub backend_source: ModelSource,
}

impl FinishPdfOptions {
    pub fn new(output_dir: impl Into<PathBuf>, file_stem: impl Into<String>) -> Self {
        Self {
            source_label: "<memory.pdf>".to_string(),
            output_dir: output_dir.into(),
            file_stem: file_stem.into(),
            page_index: 0,
            target_color_mode: ColorMode::Rgb,
            dpi: 600.0,
            export_pdf: true,
            use_ghostscript_if_available: true,
            export_tiff: true,
            export_png: false,
            max_file_size_mb: None,
            enforce_size_cap: true,
            profile_id: None,
            backend_source: ModelSource::PdfFallback,
        }
    }
}

/// Complete output bundle produced by [`finish_pdf_and_rasterize`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FinishPdfOutcome {
    pub pdf_output_path: Option<PathBuf>,
    pub pdf_verification: Option<PdfLopdfVerification>,
    pub tiff_output_path: Option<PathBuf>,
    pub tiff_report: Option<RasterExportReport>,
    pub png_output_path: Option<PathBuf>,
    pub png_report: Option<RasterExportReport>,
    pub provenance_path: PathBuf,
    pub provenance: ProvenanceManifest,
    pub used_ghostscript: bool,
}

/// Verify an exported PDF buffer via `lopdf` (checking font embedding, Type 3 absence, color spaces,
/// and `max_file_size_mb`).
pub fn verify_exported_pdf_lopdf(
    pdf_bytes: &[u8],
    max_file_size_mb: Option<f64>,
    enforce_size_cap: bool,
) -> Result<PdfLopdfVerification, PdfError> {
    let bytes_written = pdf_bytes.len() as u64;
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

    let report = inspect_pdf_bytes(pdf_bytes)?;
    Ok(PdfLopdfVerification {
        all_fonts_embedded: !report.has_unembedded_fonts,
        has_type3_fonts: report.has_type3_fonts,
        color_spaces: report.color_spaces,
        bytes_written,
        within_size_cap,
    })
}

/// End-to-end headless finishing pipeline (`finish_output`):
/// 1. Inspects source PDF & computes initial `blake3` cryptographic raster baselines.
/// 2. Passes the PDF through Ghostscript (`-dSAFER -dBATCH -dNOPAUSE`) when it is installed,
///    which embeds fonts and converts colour to the target mode; otherwise writes it as is.
///    Then verifies exported PDF fonts, color spaces, and `max_file_size_mb` with `lopdf`.
/// 3. Renders at `opts.dpi` via `hayro` and writes compact `LZW` (`Predictor = 2`) RGB TIFF
///    (and/or PNG with `pHYs` DPI) verified against `max_file_size_mb`.
/// 4. Generates and verifies `ProvenanceManifest` (`verify_research_integrity()`) and writes
///    `<file_stem>.provenance.json` atomically.
pub async fn finish_pdf_and_rasterize(
    pdf_bytes: &[u8],
    opts: &FinishPdfOptions,
) -> Result<FinishPdfOutcome, PdfError> {
    if opts.target_color_mode == ColorMode::Cmyk {
        return Err(PdfError::InvalidArgument("CMYK output is not supported: the built-in journal profiles ask for RGB, and FigMend cannot convert images to CMYK. Export CMYK from Illustrator if a journal needs it".to_owned()));
    }
    std::fs::create_dir_all(&opts.output_dir)?;

    let source_inspection = inspect_pdf_bytes(pdf_bytes)?;
    let source_model =
        inspection_to_figure_model_with_source(&source_inspection, pdf_bytes, opts.backend_source);

    let mut pdf_output_path = None;
    let mut pdf_verification = None;
    let mut used_ghostscript = false;
    let mut primary_output_file: Option<String> = None;
    let mut primary_output_blake3: Option<String> = None;

    // 1. Optional PDF finishing + `lopdf` verification
    if opts.export_pdf {
        let out_pdf = opts.output_dir.join(format!("{}.pdf", opts.file_stem));
        let finished_bytes =
            if opts.use_ghostscript_if_available && discover_ghostscript_binary().is_some() {
                let tmp_in = tempfile::Builder::new()
                    .prefix(".figmend-in-")
                    .suffix(".pdf")
                    .tempfile_in(&opts.output_dir)?;
                std::fs::write(tmp_in.path(), pdf_bytes)?;

                let mut gs_job = GhostscriptJob::new(tmp_in.path(), &out_pdf);
                gs_job.timeout = Duration::from_secs(30);
                gs_job.embed_all_fonts = true;
                gs_job.color_strategy = match opts.target_color_mode {
                    ColorMode::Rgb => GsColorStrategy::Rgb,
                    ColorMode::Grayscale => GsColorStrategy::Gray,
                    _ => GsColorStrategy::LeaveColorUnchanged,
                };

                run_ghostscript_finish(&gs_job).await?;
                used_ghostscript = true;
                std::fs::read(&out_pdf)?
            } else {
                let bytes = pdf_bytes.to_vec();
                write_atomic_bytes(&out_pdf, &bytes)?;
                bytes
            };

        let verification = verify_exported_pdf_lopdf(
            &finished_bytes,
            opts.max_file_size_mb,
            opts.enforce_size_cap,
        )?;
        primary_output_file = Some(out_pdf.display().to_string());
        primary_output_blake3 = Some(compute_blake3_hex(&finished_bytes));
        pdf_output_path = Some(out_pdf);
        pdf_verification = Some(verification);
    }

    // 2. Render once via `hayro` if TIFF or PNG rasterization was requested
    let rendered = if opts.export_tiff || opts.export_png {
        Some(render_pdf_page(
            pdf_bytes,
            &PdfRenderOptions {
                page_index: opts.page_index,
                target_width_px: None,
                dpi: opts.dpi,
                supersample: 1,
                opaque_white_bg: true,
            },
        )?)
    } else {
        None
    };

    let mut tiff_output_path = None;
    let mut tiff_report = None;
    if opts.export_tiff
        && let Some(ref page_bitmap) = rendered
    {
        let out_tiff = opts.output_dir.join(format!("{}.tiff", opts.file_stem));
        let tiff_opts = TiffExportOptions {
            dpi: opts.dpi,
            max_file_size_mb: opts.max_file_size_mb,
            enforce_size_cap: opts.enforce_size_cap,
        };
        let rep = export_tiff_file(
            &out_tiff,
            page_bitmap.width_px,
            page_bitmap.height_px,
            &page_bitmap.rgba8,
            true,
            &tiff_opts,
        )?;
        if primary_output_file.is_none() {
            let tiff_raw = std::fs::read(&out_tiff)?;
            primary_output_file = Some(out_tiff.display().to_string());
            primary_output_blake3 = Some(compute_blake3_hex(&tiff_raw));
        }
        tiff_output_path = Some(out_tiff);
        tiff_report = Some(rep);
    }

    let mut png_output_path = None;
    let mut png_report = None;
    if opts.export_png
        && let Some(ref page_bitmap) = rendered
    {
        let out_png = opts.output_dir.join(format!("{}.png", opts.file_stem));
        let (png_bytes, rep) = encode_png_with_dpi(
            page_bitmap.width_px,
            page_bitmap.height_px,
            &page_bitmap.rgba8,
            opts.dpi,
            opts.max_file_size_mb,
            opts.enforce_size_cap,
        )?;
        write_atomic_bytes(&out_png, &png_bytes)?;
        if primary_output_file.is_none() {
            primary_output_file = Some(out_png.display().to_string());
            primary_output_blake3 = Some(compute_blake3_hex(&png_bytes));
        }
        png_output_path = Some(out_png);
        png_report = Some(rep);
    }

    // 3. Build & cryptographically verify `ProvenanceManifest`
    // When exporting pure-Rust PDF without Ghostscript re-encoding, verify exported XObject hashes match 1:1.
    // Read the exported PDF back (whoever wrote it, Ghostscript included) and compare pixel
    // hashes image by image. Raster-only exports have nothing to read back and are recorded
    // as not verified.
    let exported_pixel_hashes: Option<Vec<String>> = pdf_output_path.as_ref().and_then(|p| {
        std::fs::read(p)
            .ok()
            .and_then(|b| inspect_pdf_bytes(&b).ok())
            .map(|r| r.rasters.into_iter().map(|x| x.blake3_pixel_hash).collect())
    });
    let mut extra_actions = Vec::new();
    if opts.export_tiff || opts.export_png {
        extra_actions.push(RasterAction::ResampledAtExport {
            target_dpi: Ppi::new(opts.dpi),
        });
    }
    let provenance_entries = figmend_model::build_raster_provenance(
        &source_model.rasters,
        exported_pixel_hashes.as_deref(),
        &extra_actions,
    );

    let provenance = ProvenanceManifest {
        schema_version: ProvenanceManifest::CURRENT_SCHEMA_VERSION,
        source_file: opts.source_label.clone(),
        source_blake3_hex: source_inspection.file_blake3.clone(),
        output_file: primary_output_file,
        output_blake3_hex: primary_output_blake3,
        profile_id: opts.profile_id.clone(),
        generated_at_utc: figmend_model::utc_now_rfc3339(),
        backend: opts.backend_source,
        rasters: provenance_entries,
    };

    if let Err(violations) = provenance.verify_research_integrity() {
        return Err(PdfError::InvalidArgument(format!(
            "research-integrity provenance verification failed: {}",
            violations.join("; ")
        )));
    }

    let provenance_path = opts
        .output_dir
        .join(format!("{}.provenance.json", opts.file_stem));
    let prov_json = serde_json::to_vec_pretty(&provenance)
        .map_err(|e| PdfError::InvalidArgument(format!("serialize provenance.json: {e}")))?;
    write_atomic_bytes(&provenance_path, &prov_json)?;

    Ok(FinishPdfOutcome {
        pdf_output_path,
        pdf_verification,
        tiff_output_path,
        tiff_report,
        png_output_path,
        png_report,
        provenance_path,
        provenance,
        used_ghostscript,
    })
}

fn write_atomic_bytes(path: &Path, data: &[u8]) -> Result<(), PdfError> {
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
