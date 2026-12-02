use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use figmend_model::{
    ArtboardRect, BackendCapabilities, BackendError, BackendOp, ColorMode, ExportArtifact,
    ExportFormat, ExportSpec, FigureModel, HeadlessBackend, ModelSource, Ppi, ProvenanceManifest,
    RasterAction, RenderOpts, RenderedPreview, TiffCompression, compute_blake3_hex,
};
use figmend_pdf::{
    AiCompatibility, PdfError, PdfRenderOptions, TiffExportOptions, apply_pdf_backend_ops,
    detect_ai_compatibility, encode_png_with_dpi, encode_tiff_with_options, inspect_pdf_bytes,
    inspection_to_figure_model_with_source, render_pdf_page,
};
use image::imageops::FilterType;
use image::{DynamicImage, RgbaImage};
use tiff::encoder::{
    Compression as RawTiffComp, DeflateLevel, Predictor, Rational, TiffEncoder, colortype,
};
use tiff::tags::ResolutionUnit;

use crate::in_process::{InProcessVcBackend, panic_payload_to_string};
use crate::subprocess::SubprocessVcBackend;
use crate::types::VcError;
use crate::{ResilientVcAdapter, VcHeadlessDriver};

impl HeadlessBackend for InProcessVcBackend {
    fn name(&self) -> &'static str {
        self.backend_name()
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            reads_ai_private_stream: self.is_native_vc_linked(),
            reads_pdf_stream: true,
            renders_preview: true,
            applies_batch_ops: true,
            exports_submission_files: true,
            saves_ai_draft: self.is_native_vc_linked(),
        }
    }

    fn inspect_file(&self, path: &Path) -> Result<FigureModel, BackendError> {
        let bytes = std::fs::read(path)?;
        HeadlessBackend::inspect_bytes(self, &bytes, Some(path))
    }

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_hint: Option<&Path>,
    ) -> Result<FigureModel, BackendError> {
        catch_unwind(AssertUnwindSafe(|| {
            let source = if self.is_native_vc_linked() {
                ModelSource::VectorCraft
            } else {
                ModelSource::PdfFallback
            };
            inspect_bytes_to_model(bytes, source_hint, source)
        }))
        .map_err(|p| BackendError::InternalPanic(panic_payload_to_string(p)))?
    }

    fn render_preview(
        &self,
        path: &Path,
        opts: &RenderOpts,
    ) -> Result<RenderedPreview, BackendError> {
        catch_unwind(AssertUnwindSafe(|| render_preview_from_path(path, opts)))
            .map_err(|p| BackendError::InternalPanic(panic_payload_to_string(p)))?
    }

    fn export_figure(
        &self,
        path: &Path,
        ops: &[BackendOp],
        spec: &ExportSpec,
    ) -> Result<ExportArtifact, BackendError> {
        let source = if self.is_native_vc_linked() {
            ModelSource::VectorCraft
        } else {
            ModelSource::PdfFallback
        };
        catch_unwind(AssertUnwindSafe(|| {
            export_figure_headless(path, ops, spec, source)
        }))
        .map_err(|p| BackendError::InternalPanic(panic_payload_to_string(p)))?
    }
}

impl HeadlessBackend for SubprocessVcBackend {
    fn name(&self) -> &'static str {
        self.backend_name()
    }

    fn capabilities(&self) -> BackendCapabilities {
        let has_cli = self.cli_spec().is_some();
        BackendCapabilities {
            reads_ai_private_stream: has_cli,
            reads_pdf_stream: true,
            renders_preview: true,
            applies_batch_ops: true,
            exports_submission_files: true,
            saves_ai_draft: has_cli,
        }
    }

    fn inspect_file(&self, path: &Path) -> Result<FigureModel, BackendError> {
        let bytes = std::fs::read(path)?;
        HeadlessBackend::inspect_bytes(self, &bytes, Some(path))
    }

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_hint: Option<&Path>,
    ) -> Result<FigureModel, BackendError> {
        catch_unwind(AssertUnwindSafe(|| {
            let res = VcHeadlessDriver::inspect_bytes(self, bytes, source_hint)
                .map_err(|e| map_vc_to_backend_error(e, source_hint))?;
            let model_source = match res.engine {
                crate::types::VcExecutionEngine::PureRustPdfFallback => ModelSource::PdfFallback,
                _ => ModelSource::VectorCraft,
            };
            if let Some(ref pdf_rep) = res.pdf_report {
                return Ok(inspection_to_figure_model_with_source(
                    pdf_rep,
                    bytes,
                    model_source,
                ));
            }
            // Build minimal artboard-aware FigureModel from VectorCraft JSON when private-only `.ai`
            let artboards: Vec<figmend_model::Artboard> = res
                .artboards
                .iter()
                .map(|ab| {
                    figmend_model::Artboard::new(
                        ab.index,
                        ab.name.clone(),
                        ArtboardRect::from_xywh_mm(
                            ab.bounds_mm.x_mm,
                            ab.bounds_mm.y_mm,
                            ab.bounds_mm.width_mm,
                            ab.bounds_mm.height_mm,
                        ),
                    )
                })
                .collect();
            let fp = figmend_model::FigureFingerprint::from_file_bytes(bytes, artboards.len(), 0);
            Ok(FigureModel {
                artboards,
                fingerprint: fp,
                source: model_source,
                ..FigureModel::default()
            })
        }))
        .map_err(|p| BackendError::InternalPanic(panic_payload_to_string(p)))?
    }

    fn render_preview(
        &self,
        path: &Path,
        opts: &RenderOpts,
    ) -> Result<RenderedPreview, BackendError> {
        catch_unwind(AssertUnwindSafe(|| render_preview_from_path(path, opts)))
            .map_err(|p| BackendError::InternalPanic(panic_payload_to_string(p)))?
    }

    fn export_figure(
        &self,
        path: &Path,
        ops: &[BackendOp],
        spec: &ExportSpec,
    ) -> Result<ExportArtifact, BackendError> {
        // The export below is written by FigMend's own PDF engine whether or not
        // `vectorcraft-cli` is installed, and is labelled as such.
        let source = ModelSource::PdfFallback;
        catch_unwind(AssertUnwindSafe(|| {
            export_figure_headless(path, ops, spec, source)
        }))
        .map_err(|p| BackendError::InternalPanic(panic_payload_to_string(p)))?
    }
}

impl HeadlessBackend for ResilientVcAdapter {
    fn name(&self) -> &'static str {
        self.backend_name()
    }

    fn capabilities(&self) -> BackendCapabilities {
        let inproc = self.in_process.capabilities();
        let subproc = self.subprocess.capabilities();
        BackendCapabilities {
            reads_ai_private_stream: inproc.reads_ai_private_stream
                || subproc.reads_ai_private_stream,
            reads_pdf_stream: true,
            renders_preview: true,
            applies_batch_ops: true,
            exports_submission_files: true,
            saves_ai_draft: inproc.saves_ai_draft || subproc.saves_ai_draft,
        }
    }

    fn inspect_file(&self, path: &Path) -> Result<FigureModel, BackendError> {
        let bytes = std::fs::read(path)?;
        HeadlessBackend::inspect_bytes(self, &bytes, Some(path))
    }

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_hint: Option<&Path>,
    ) -> Result<FigureModel, BackendError> {
        if self.in_process.is_native_vc_linked() {
            return HeadlessBackend::inspect_bytes(&self.in_process, bytes, source_hint);
        }
        HeadlessBackend::inspect_bytes(&self.subprocess, bytes, source_hint)
    }

    fn render_preview(
        &self,
        path: &Path,
        opts: &RenderOpts,
    ) -> Result<RenderedPreview, BackendError> {
        HeadlessBackend::render_preview(&self.in_process, path, opts)
    }

    fn export_figure(
        &self,
        path: &Path,
        ops: &[BackendOp],
        spec: &ExportSpec,
    ) -> Result<ExportArtifact, BackendError> {
        if self.in_process.is_native_vc_linked() {
            return HeadlessBackend::export_figure(&self.in_process, path, ops, spec);
        }
        HeadlessBackend::export_figure(&self.subprocess, path, ops, spec)
    }
}

fn inspect_bytes_to_model(
    bytes: &[u8],
    source_hint: Option<&Path>,
    source: ModelSource,
) -> Result<FigureModel, BackendError> {
    if let AiCompatibility::NeedsIllustratorOrVc { reason } = detect_ai_compatibility(bytes) {
        return Err(BackendError::NeedsIllustrator {
            path: source_hint
                .map(Path::to_path_buf)
                .unwrap_or_else(|| std::path::PathBuf::from("<memory.ai>")),
            reason,
        });
    }
    let report = inspect_pdf_bytes(bytes).map_err(|e| map_pdf_to_backend_error(e, source_hint))?;
    Ok(inspection_to_figure_model_with_source(
        &report, bytes, source,
    ))
}

fn render_preview_from_path(
    path: &Path,
    opts: &RenderOpts,
) -> Result<RenderedPreview, BackendError> {
    let bytes = std::fs::read(path)?;
    if let AiCompatibility::NeedsIllustratorOrVc { reason } = detect_ai_compatibility(&bytes) {
        return Err(BackendError::NeedsIllustrator {
            path: path.to_path_buf(),
            reason,
        });
    }
    let report = inspect_pdf_bytes(&bytes).map_err(|e| map_pdf_to_backend_error(e, Some(path)))?;
    let model = inspection_to_figure_model_with_source(&report, &bytes, ModelSource::PdfFallback);
    let ab = model.artboards.get(opts.artboard_index).ok_or_else(|| {
        BackendError::Render(format!(
            "artboard index {} out of range (document has {} artboards)",
            opts.artboard_index,
            model.artboards.len()
        ))
    })?;

    let target_w = opts.target_width_px.max(1);
    let ss = opts.supersample_factor.clamp(1, 4);

    if let Some(region) = opts.region_mm {
        // Render full artboard at high resolution proportional to region, crop in pixel space,
        // and resize cleanly to `target_w`
        let ab_w = ab.rect.width().value().max(1e-6);
        let ab_h = ab.rect.height().value().max(1e-6);
        let clipped = region
            .intersection(&ab.rect)
            .ok_or_else(|| BackendError::Render("region_mm does not intersect artboard".into()))?;
        let reg_w = clipped.width().value().max(1e-3);
        let full_render_w =
            (((target_w as f64) * (ab_w / reg_w)).round() as u32).clamp(target_w, 8192);

        let full = render_pdf_page(
            &bytes,
            &PdfRenderOptions {
                page_index: opts.artboard_index,
                target_width_px: Some(full_render_w),
                dpi: 300.0,
                supersample: ss,
                opaque_white_bg: true,
            },
        )
        .map_err(|e| BackendError::Render(e.to_string()))?;

        let px_per_mm_x = (full.width_px as f64) / ab_w;
        let px_per_mm_y = (full.height_px as f64) / ab_h;
        let cx = (((clipped.left.value() - ab.rect.left.value()) * px_per_mm_x).floor() as u32)
            .min(full.width_px.saturating_sub(1));
        let cy = (((clipped.top.value() - ab.rect.top.value()) * px_per_mm_y).floor() as u32)
            .min(full.height_px.saturating_sub(1));
        let cw = (((clipped.width().value() * px_per_mm_x).ceil() as u32).max(1))
            .min(full.width_px - cx);
        let ch = (((clipped.height().value() * px_per_mm_y).ceil() as u32).max(1))
            .min(full.height_px - cy);

        let full_img = RgbaImage::from_raw(full.width_px, full.height_px, full.rgba8)
            .ok_or_else(|| BackendError::Render("invalid RGBA buffer".into()))?;
        let cropped = image::imageops::crop_imm(&full_img, cx, cy, cw, ch).to_image();
        let out_h = (((target_w as f64) * (ch as f64 / cw as f64)).round() as u32).max(1);
        let resized = if cw == target_w && ch == out_h {
            cropped
        } else {
            image::imageops::resize(&cropped, target_w, out_h, FilterType::Lanczos3)
        };

        return Ok(RenderedPreview {
            width_px: target_w,
            height_px: out_h,
            rgba: resized.into_raw(),
            artboard_index: opts.artboard_index,
            bounds_mm: clipped,
        });
    }

    let page = render_pdf_page(
        &bytes,
        &PdfRenderOptions {
            page_index: opts.artboard_index,
            target_width_px: Some(target_w),
            dpi: 300.0,
            supersample: ss,
            opaque_white_bg: true,
        },
    )
    .map_err(|e| BackendError::Render(e.to_string()))?;

    Ok(RenderedPreview {
        width_px: page.width_px,
        height_px: page.height_px,
        rgba: page.rgba8,
        artboard_index: opts.artboard_index,
        bounds_mm: ab.rect,
    })
}

/// Apply backend-neutral `ops` strictly to an in-memory PDF copy (leaving `path` on disk 100%
/// untouched) and write the requested submission artifact + verified `ProvenanceManifest`.
fn export_figure_headless(
    path: &Path,
    ops: &[BackendOp],
    spec: &ExportSpec,
    backend_source: ModelSource,
) -> Result<ExportArtifact, BackendError> {
    let source_bytes = std::fs::read(path)?;
    if let AiCompatibility::NeedsIllustratorOrVc { reason } = detect_ai_compatibility(&source_bytes)
    {
        return Err(BackendError::NeedsIllustrator {
            path: path.to_path_buf(),
            reason,
        });
    }

    let source_inspection =
        inspect_pdf_bytes(&source_bytes).map_err(|e| map_pdf_to_backend_error(e, Some(path)))?;
    let source_model =
        inspection_to_figure_model_with_source(&source_inspection, &source_bytes, backend_source);

    // Apply `BackendOp`s on an in-memory `lopdf` copy (never mutating `path` or raw XObject pixel streams)
    let working_pdf = apply_backend_ops_on_pdf_copy(&source_bytes, ops)?;

    let page_idx = spec.artboard_index.unwrap_or(0);
    let dpi = spec.dpi.map(Ppi::value).unwrap_or(600.0);
    if spec.target_color_mode == Some(ColorMode::Cmyk) {
        return Err(BackendError::UnsupportedFormat("CMYK output is not supported: the built-in journal profiles ask for RGB, and FigMend cannot convert images to CMYK. Export CMYK from Illustrator if a journal needs it".to_owned()));
    }

    let output_bytes: Vec<u8> = match spec.format {
        ExportFormat::Pdf | ExportFormat::AiDraft => working_pdf.clone(),
        ExportFormat::Tiff => {
            let rendered = render_pdf_page(
                &working_pdf,
                &PdfRenderOptions {
                    page_index: page_idx,
                    target_width_px: None,
                    dpi,
                    supersample: 1,
                    opaque_white_bg: true,
                },
            )
            .map_err(|e| BackendError::Render(e.to_string()))?;

            if spec.tiff_compression == TiffCompression::LzwPredictor2 {
                let (tiff_bytes, _) = encode_tiff_with_options(
                    rendered.width_px,
                    rendered.height_px,
                    &rendered.rgba8,
                    true,
                    &TiffExportOptions {
                        dpi,
                        max_file_size_mb: None,
                        enforce_size_cap: false,
                    },
                )
                .map_err(|e| BackendError::Export(e.to_string()))?;
                tiff_bytes
            } else {
                encode_custom_tiff_variant(
                    rendered.width_px,
                    rendered.height_px,
                    &rendered.to_rgb8(),
                    dpi,
                    spec.tiff_compression,
                )?
            }
        }
        ExportFormat::Png => {
            let rendered = render_pdf_page(
                &working_pdf,
                &PdfRenderOptions {
                    page_index: page_idx,
                    target_width_px: None,
                    dpi,
                    supersample: 1,
                    opaque_white_bg: true,
                },
            )
            .map_err(|e| BackendError::Render(e.to_string()))?;
            let (png_bytes, _) = encode_png_with_dpi(
                rendered.width_px,
                rendered.height_px,
                &rendered.rgba8,
                dpi,
                None,
                false,
            )
            .map_err(|e| BackendError::Export(e.to_string()))?;
            png_bytes
        }
        ExportFormat::Jpeg => {
            let rendered = render_pdf_page(
                &working_pdf,
                &PdfRenderOptions {
                    page_index: page_idx,
                    target_width_px: None,
                    dpi,
                    supersample: 1,
                    opaque_white_bg: true,
                },
            )
            .map_err(|e| BackendError::Render(e.to_string()))?;
            let rgb_img = image::RgbImage::from_raw(
                rendered.width_px,
                rendered.height_px,
                rendered.to_rgb8(),
            )
            .ok_or_else(|| BackendError::Export("invalid RGB buffer".into()))?;
            let mut cursor = Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(rgb_img)
                .write_to(&mut cursor, image::ImageFormat::Jpeg)
                .map_err(|e| BackendError::Export(e.to_string()))?;
            cursor.into_inner()
        }
        ExportFormat::Eps | ExportFormat::Svg => {
            return Err(BackendError::UnsupportedFormat(format!(
                "{:?} submission export requires VectorCraft CLI or Adobe Illustrator",
                spec.format
            )));
        }
    };

    let actual_bytes = output_bytes.len() as u64;
    if let Some(limit_bytes) = spec.max_file_size_bytes
        && actual_bytes > limit_bytes
    {
        return Err(BackendError::FileSizeExceeded {
            actual_bytes,
            limit_bytes,
        });
    }

    if let (Ok(src), Ok(dst)) = (
        std::fs::canonicalize(path),
        std::fs::canonicalize(&spec.output_path),
    ) && src == dst
    {
        return Err(BackendError::Export(format!(
            "refusing to export over the source file `{}`",
            path.display()
        )));
    }
    write_atomic(&spec.output_path, &output_bytes)?;

    // Build and verify cryptographic `ProvenanceManifest`
    let exported_pdf_rasters = matches!(spec.format, ExportFormat::Pdf | ExportFormat::AiDraft)
        .then(|| inspect_pdf_bytes(&output_bytes).ok().map(|r| r.rasters))
        .flatten();

    let exported_pixel_hashes: Option<Vec<String>> =
        exported_pdf_rasters.map(|list| list.into_iter().map(|x| x.blake3_pixel_hash).collect());
    let mut extra_actions = Vec::new();
    if matches!(
        spec.format,
        ExportFormat::Tiff | ExportFormat::Png | ExportFormat::Jpeg
    ) {
        extra_actions.push(RasterAction::ResampledAtExport {
            target_dpi: Ppi::new(dpi),
        });
    }
    let rasters = figmend_model::build_raster_provenance(
        &source_model.rasters,
        exported_pixel_hashes.as_deref(),
        &extra_actions,
    );

    let provenance = ProvenanceManifest {
        schema_version: ProvenanceManifest::CURRENT_SCHEMA_VERSION,
        source_file: path.display().to_string(),
        source_blake3_hex: source_inspection.file_blake3,
        output_file: Some(spec.output_path.display().to_string()),
        output_blake3_hex: Some(compute_blake3_hex(&output_bytes)),
        profile_id: None,
        generated_at_utc: figmend_model::utc_now_rfc3339(),
        backend: backend_source,
        rasters,
    };

    if let Err(violations) = provenance.verify_research_integrity() {
        return Err(BackendError::Export(format!(
            "provenance research-integrity check failed: {}",
            violations.join("; ")
        )));
    }

    Ok(ExportArtifact {
        output_path: spec.output_path.clone(),
        format: spec.format,
        byte_size: actual_bytes,
        provenance,
    })
}

/// Apply safe headless `BackendOp`s (`ResizeToWidth`, `EnforceMinStroke`, `RemapColors`,
/// `SetFonts` with `AdobeSymbol`/`ZapfDingbats` -> Unicode transcoding + embedded TrueType `/Type0`,
/// `FixMicroTypography` `U+2212` minus stamping, `EditText`, and `AddPanelLabels`) to an
/// in-memory `lopdf` copy without ever modifying the source file or raw XObject image streams.
fn apply_backend_ops_on_pdf_copy(
    pdf_bytes: &[u8],
    ops: &[BackendOp],
) -> Result<Vec<u8>, BackendError> {
    apply_pdf_backend_ops(pdf_bytes, ops).map_err(|e| map_pdf_to_backend_error(e, None))
}

fn encode_custom_tiff_variant(
    width: u32,
    height: u32,
    rgb8: &[u8],
    dpi: f64,
    comp: TiffCompression,
) -> Result<Vec<u8>, BackendError> {
    let (raw_compression, raw_predictor) = match comp {
        TiffCompression::LzwPredictor2 => (RawTiffComp::Lzw, Predictor::Horizontal),
        TiffCompression::Lzw => (RawTiffComp::Lzw, Predictor::None),
        TiffCompression::Deflate => (
            RawTiffComp::Deflate(DeflateLevel::Balanced),
            Predictor::Horizontal,
        ),
        TiffCompression::Uncompressed => (RawTiffComp::Uncompressed, Predictor::None),
    };
    let dpi_rat = Rational {
        n: (dpi.round() as u32).max(1),
        d: 1,
    };

    let mut cursor = Cursor::new(Vec::new());
    let mut tiff = TiffEncoder::new(&mut cursor)
        .map_err(|e| BackendError::Export(e.to_string()))?
        .with_compression(raw_compression)
        .with_predictor(raw_predictor);

    let mut img = tiff
        .new_image::<colortype::RGB8>(width, height)
        .map_err(|e| BackendError::Export(e.to_string()))?;
    img.resolution(ResolutionUnit::Inch, dpi_rat);
    img.write_data(rgb8)
        .map_err(|e| BackendError::Export(e.to_string()))?;

    Ok(cursor.into_inner())
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), BackendError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut tmp, data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| BackendError::Io(e.error))?;
    Ok(())
}

fn map_pdf_to_backend_error(err: PdfError, source_hint: Option<&Path>) -> BackendError {
    match err {
        PdfError::Io(io) => BackendError::Io(io),
        PdfError::NeedsIllustratorOrVc { reason } => BackendError::NeedsIllustrator {
            path: source_hint
                .map(Path::to_path_buf)
                .unwrap_or_else(|| std::path::PathBuf::from("<memory.ai>")),
            reason,
        },
        PdfError::FileSizeExceeded {
            actual_bytes,
            max_mb,
            ..
        } => BackendError::FileSizeExceeded {
            actual_bytes,
            limit_bytes: (max_mb * 1024.0 * 1024.0) as u64,
        },
        other => BackendError::Parse(other.to_string()),
    }
}

fn map_vc_to_backend_error(err: VcError, source_hint: Option<&Path>) -> BackendError {
    match err {
        VcError::Io(io) => BackendError::Io(io),
        VcError::NeedsIllustrator { path, reason } => {
            BackendError::NeedsIllustrator { path, reason }
        }
        VcError::Pdf(pe) => map_pdf_to_backend_error(pe, source_hint),
        VcError::InternalPanic(msg) => BackendError::InternalPanic(msg),
        VcError::CliNotFound | VcError::UnsupportedWithoutVc(_) => {
            BackendError::Unavailable(err.to_string())
        }
        other => BackendError::Parse(other.to_string()),
    }
}
