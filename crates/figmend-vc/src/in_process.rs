use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use figmend_pdf::{
    AiCompatibility, ExtractedRasterImage, ExtractedStroke, ExtractedTextRun, PdfError,
    PdfInspectionReport, PdfRenderOptions, RasterExportReport, RectMm, RenderedPage,
    TiffExportOptions, detect_ai_compatibility, export_pdf_page_to_tiff, inspect_pdf_bytes,
    pt_to_mm, render_pdf_page,
};
use serde_json::{Value, json};

use crate::types::{
    VcArtboardSummary, VcBatchRequest, VcBatchResult, VcCommandStep, VcError, VcExecutionEngine,
    VcHeadlessDriver, VcInspectionResult,
};

/// Mutable in-memory document state managed by [`InProcessVcBackend`] for Option B headless
/// batch execution (`select.all`, `object.scale`, `artboard.fitToArt`, `artboard.setProps`,
/// `text.setStyle`, `stroke.set`, `document.rasterEffectsSettings`) with atomic rollback on step
/// failure. This is an in-memory stand-in, not VectorCraft.
#[derive(Clone, Debug, Default)]
pub struct InProcessDocState {
    pub file_blake3: Option<String>,
    pub artboards: Vec<VcArtboardSummary>,
    pub texts: Vec<ExtractedTextRun>,
    pub strokes: Vec<ExtractedStroke>,
    pub rasters: Vec<ExtractedRasterImage>,
    pub raster_effects_ppi: f64,
    pub journal: Vec<(String, Value)>,
}

impl InProcessDocState {
    pub fn from_pdf_report(report: &PdfInspectionReport) -> Self {
        let artboards = report
            .pages
            .iter()
            .map(|p| VcArtboardSummary {
                index: p.page_index,
                name: p.label.clone(),
                bounds_mm: p.effective_artboard_mm(),
            })
            .collect();
        Self {
            file_blake3: Some(report.file_blake3.clone()),
            artboards,
            texts: report.texts.clone(),
            strokes: report.strokes.clone(),
            rasters: report.rasters.clone(),
            raster_effects_ppi: 300.0,
            journal: Vec::new(),
        }
    }

    fn apply_step(&mut self, step: &VcCommandStep) -> Result<Value, String> {
        match step.id.as_str() {
            "artboard.setProps" => {
                let idx = step
                    .params
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let ab = self
                    .artboards
                    .get_mut(idx)
                    .ok_or_else(|| format!("no artboard at index {idx}"))?;
                if let Some(w_pt) = step.params.get("width").and_then(Value::as_f64) {
                    if !w_pt.is_finite() || w_pt <= 0.0 {
                        return Err("artboard `width` must be positive".to_string());
                    }
                    ab.bounds_mm.width_mm = pt_to_mm(w_pt);
                }
                if let Some(h_pt) = step.params.get("height").and_then(Value::as_f64) {
                    if !h_pt.is_finite() || h_pt <= 0.0 {
                        return Err("artboard `height` must be positive".to_string());
                    }
                    ab.bounds_mm.height_mm = pt_to_mm(h_pt);
                }
                self.journal.push((step.id.clone(), step.params.clone()));
                Ok(json!({
                    "index": idx,
                    "widthMm": ab.bounds_mm.width_mm,
                    "heightMm": ab.bounds_mm.height_mm,
                }))
            }
            // No selection or art bounds are modelled here: scaling scales everything,
            // artboards included, so the fit that follows has nothing left to do.
            "select.all" | "artboard.fitToArt" => {
                self.journal.push((step.id.clone(), step.params.clone()));
                Ok(json!({}))
            }
            "object.scale" => {
                let pct = step
                    .params
                    .get("sx")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| "missing numeric `sx` percentage".to_string())?;
                if !pct.is_finite() || pct <= 0.0 {
                    return Err("`sx` percentage must be > 0".to_string());
                }
                let factor = pct / 100.0;
                let scale_strokes = step
                    .params
                    .get("strokes")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);

                for ab in &mut self.artboards {
                    ab.bounds_mm.width_mm *= factor;
                    ab.bounds_mm.height_mm *= factor;
                }
                for t in &mut self.texts {
                    t.effective_size_pt *= factor;
                    t.max_scale_size_pt *= factor;
                    t.bounds_mm.x_mm *= factor;
                    t.bounds_mm.y_mm *= factor;
                    t.bounds_mm.width_mm *= factor;
                    t.bounds_mm.height_mm *= factor;
                }
                for s in &mut self.strokes {
                    if scale_strokes {
                        s.effective_width_pt *= factor;
                    }
                    s.bounds_mm.x_mm *= factor;
                    s.bounds_mm.y_mm *= factor;
                    s.bounds_mm.width_mm *= factor;
                    s.bounds_mm.height_mm *= factor;
                }
                for r in &mut self.rasters {
                    r.bounds_mm.x_mm *= factor;
                    r.bounds_mm.y_mm *= factor;
                    r.bounds_mm.width_mm *= factor;
                    r.bounds_mm.height_mm *= factor;
                    if factor > 0.0 {
                        r.effective_ppi_min /= factor;
                        r.effective_ppi_max /= factor;
                        r.effective_ppi_x /= factor;
                        r.effective_ppi_y /= factor;
                    }
                }
                self.journal.push((step.id.clone(), step.params.clone()));
                Ok(json!({ "scaleFactor": factor }))
            }
            "text.setStyle" => {
                let family = step
                    .params
                    .get("font")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let size_pt = step.params.get("size").and_then(Value::as_f64);
                if let Some(sz) = size_pt
                    && (!sz.is_finite() || sz <= 0.0)
                {
                    return Err("`size` must be positive".to_string());
                }
                let target_ids: Option<Vec<usize>> =
                    step.params.get("ids").and_then(Value::as_array).map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_u64().map(|n| n as usize))
                            .collect()
                    });

                let mut updated = 0usize;
                for (idx, run) in self.texts.iter_mut().enumerate() {
                    if target_ids.as_ref().is_none_or(|ids| ids.contains(&idx)) {
                        if let Some(fam) = &family {
                            run.font_postscript_name = Some(fam.clone());
                        }
                        if let Some(sz) = size_pt {
                            run.effective_size_pt = sz;
                            run.max_scale_size_pt = sz * run.anisotropy_ratio;
                        }
                        updated += 1;
                    }
                }
                self.journal.push((step.id.clone(), step.params.clone()));
                Ok(json!({ "updatedTexts": updated }))
            }
            "stroke.set" => {
                let width_pt = step
                    .params
                    .get("weight")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| "missing numeric `weight`".to_string())?;
                if !width_pt.is_finite() || width_pt < 0.0 {
                    return Err("`weight` must be non-negative".to_string());
                }
                let target_ids: Option<Vec<usize>> =
                    step.params.get("ids").and_then(Value::as_array).map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_u64().map(|n| n as usize))
                            .collect()
                    });

                let mut updated = 0usize;
                for (idx, stroke) in self.strokes.iter_mut().enumerate() {
                    if target_ids.as_ref().is_none_or(|ids| ids.contains(&idx)) {
                        stroke.effective_width_pt = width_pt;
                        stroke.local_width_pt = width_pt;
                        updated += 1;
                    }
                }
                self.journal.push((step.id.clone(), step.params.clone()));
                Ok(json!({ "updatedStrokes": updated }))
            }
            "document.rasterEffectsSettings" => {
                let res = step
                    .params
                    .get("resolution")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| "missing numeric `resolution`".to_string())?;
                if !res.is_finite() || res <= 0.0 {
                    return Err("`resolution` must be positive".to_string());
                }
                self.raster_effects_ppi = res;
                self.journal.push((step.id.clone(), step.params.clone()));
                Ok(json!({ "resolution": res }))
            }
            other => Err(format!("unknown headless engine command `{other}`")),
        }
    }
}

/// Thread-safe (`Send + Sync`) in-process headless backend (`InProcessVcBackend`).
///
/// Wraps all parsing, batch mutation, rendering, and export calls in `std::panic::catch_unwind`
/// so panics can never tear down the long-lived MCP server. Maintains an in-memory
/// [`InProcessDocState`] supporting atomic `command_batch` execution with rollback on error.
pub struct InProcessVcBackend {
    state: Mutex<InProcessDocState>,
}

impl Default for InProcessVcBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InProcessVcBackend {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InProcessDocState::default()),
        }
    }

    /// Returns `true` when compiled with `--features in-process-vc`.
    pub const fn is_native_vc_linked(&self) -> bool {
        cfg!(feature = "in-process-vc")
    }

    /// Return a snapshot of the active in-memory document state.
    pub fn snapshot_state(&self) -> InProcessDocState {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Load a PDF or PDF-compatible `.ai` byte buffer into the in-process session.
    pub fn load_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
    ) -> Result<VcInspectionResult, VcError> {
        let res = self.inspect_bytes(bytes, source_path)?;
        if let Some(pdf_rep) = &res.pdf_report {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = InProcessDocState::from_pdf_report(pdf_rep);
        }
        Ok(res)
    }

    /// Execute a [`VcBatchRequest`] in-process. When `batch.atomic` and `batch.stop_on_error`
    /// are enabled, any failing step rolls back all prior steps in the batch cleanly.
    pub fn execute_batch(&self, batch: &VcBatchRequest) -> Result<VcBatchResult, VcError> {
        catch_unwind(AssertUnwindSafe(|| {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let backup = guard.clone();

            let mut completed = 0usize;
            let mut failed = 0usize;
            let mut results = Vec::with_capacity(batch.steps.len());

            for step in &batch.steps {
                match guard.apply_step(step) {
                    Ok(val) => {
                        completed += 1;
                        results.push(json!({ "ok": true, "result": val }));
                    }
                    Err(err_msg) => {
                        failed += 1;
                        results.push(json!({ "ok": false, "error": err_msg }));
                        if batch.stop_on_error {
                            if batch.atomic {
                                *guard = backup;
                            }
                            return Err(VcError::ToolError {
                                tool: "command_batch".to_string(),
                                message: err_msg,
                            });
                        }
                    }
                }
            }

            let engine = if self.is_native_vc_linked() {
                VcExecutionEngine::VectorCraftInProcess
            } else {
                VcExecutionEngine::PureRustPdfFallback
            };

            Ok(VcBatchResult {
                completed,
                failed,
                results,
                engine,
            })
        }))
        .map_err(|p| VcError::InternalPanic(panic_payload_to_string(p)))?
    }
}

impl VcHeadlessDriver for InProcessVcBackend {
    fn backend_name(&self) -> &'static str {
        if self.is_native_vc_linked() {
            "vectorcraft-inproc"
        } else {
            "inproc-pdf-pure-rust"
        }
    }

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
    ) -> Result<VcInspectionResult, VcError> {
        catch_unwind(AssertUnwindSafe(|| {
            let ai_compat = detect_ai_compatibility(bytes);
            if let AiCompatibility::NeedsIllustratorOrVc { reason } = ai_compat {
                return Err(VcError::NeedsIllustrator {
                    path: source_path
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| PathBuf::from("<memory.ai>")),
                    reason,
                });
            }

            let pdf_report = inspect_pdf_bytes(bytes).map_err(|e| map_pdf_err(e, source_path))?;
            let artboards = pdf_report
                .pages
                .iter()
                .map(|p| VcArtboardSummary {
                    index: p.page_index,
                    name: p.label.clone(),
                    bounds_mm: p.effective_artboard_mm(),
                })
                .collect();

            Ok(VcInspectionResult {
                engine: VcExecutionEngine::PureRustPdfFallback,
                file_blake3: pdf_report.file_blake3.clone(),
                ai_compatibility: pdf_report.ai_compatibility.clone(),
                artboards,
                pdf_report: Some(pdf_report),
                vc_inspect_json: None,
                import_warnings: Vec::new(),
            })
        }))
        .map_err(|p| VcError::InternalPanic(panic_payload_to_string(p)))?
    }

    fn render_preview_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
        opts: &PdfRenderOptions,
    ) -> Result<(RenderedPage, VcExecutionEngine), VcError> {
        catch_unwind(AssertUnwindSafe(|| {
            let rendered = render_pdf_page(bytes, opts).map_err(|e| map_pdf_err(e, source_path))?;
            Ok((rendered, VcExecutionEngine::PureRustPdfFallback))
        }))
        .map_err(|p| VcError::InternalPanic(panic_payload_to_string(p)))?
    }

    fn export_tiff(
        &self,
        bytes: &[u8],
        page_index: usize,
        output_path: &Path,
        opts: &TiffExportOptions,
    ) -> Result<(RasterExportReport, VcExecutionEngine), VcError> {
        catch_unwind(AssertUnwindSafe(|| {
            let report = export_pdf_page_to_tiff(bytes, page_index, output_path, opts)
                .map_err(|e| map_pdf_err(e, Some(output_path)))?;
            Ok((report, VcExecutionEngine::PureRustPdfFallback))
        }))
        .map_err(|p| VcError::InternalPanic(panic_payload_to_string(p)))?
    }
}

pub(crate) fn map_pdf_err(err: PdfError, source_path: Option<&Path>) -> VcError {
    match err {
        PdfError::NeedsIllustratorOrVc { reason } => VcError::NeedsIllustrator {
            path: source_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("<memory.ai>")),
            reason,
        },
        other => VcError::Pdf(other),
    }
}

pub(crate) fn parse_vc_artboards(vc_json: &Value) -> Vec<VcArtboardSummary> {
    let Some(arr) = vc_json.get("artboards").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .map(|(idx, ab)| {
            let name = ab
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Artboard {}", idx + 1));
            let x_pt = ab.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y_pt = ab.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let w_pt = ab.get("width").and_then(Value::as_f64).unwrap_or(0.0);
            let h_pt = ab.get("height").and_then(Value::as_f64).unwrap_or(0.0);
            VcArtboardSummary {
                index: idx,
                name,
                bounds_mm: RectMm::new(
                    pt_to_mm(x_pt),
                    pt_to_mm(y_pt),
                    pt_to_mm(w_pt),
                    pt_to_mm(h_pt),
                ),
            }
        })
        .collect()
}

pub(crate) fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}
