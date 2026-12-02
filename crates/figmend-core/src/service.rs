use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use figmend_ai::{
    ApplyBatchRequest, AttachOptions, BatchOp as AiBatchOp, DefaultPlatformTransport,
    ExportFormat as AiExportFormat, IllustratorBridge, IllustratorTransport, PT_PER_MM,
    PanelLabelSpec as AiPanelLabelSpec, ProbeStatus, TextConsolidationGroup, dump_to_figure_model,
    probe_illustrator,
};
use figmend_model::{
    ArtboardMm, ArtboardRect, BackendOp, ColorMode, EffectivePt, ExportFormat, ExportSpec,
    FigureModel, HeadlessBackend, MM_PER_PT, ModelSource, NotePayload, OpTarget, Panel,
    PanelProvenance, Ppi, ProvenanceManifest, RasterClass, RasterItem, RasterProvenanceEntry,
    RenderOpts, RenderedPreview, compute_blake3_hex,
};
use figmend_pdf::{FinishPdfOptions, FinishPdfOutcome, finish_pdf_and_rasterize};
use figmend_plan::{
    FigureDiffReport, FixPlanFile, PanelActionChoice, PanelFixPolicy, PlanOptions, ReexportSpec,
    ReexportTool, build_fix_plan, diff_figures, generate_ggplot2_spec, generate_mplstyle,
    generate_prism_spec, write_style_file_atomic,
};
use figmend_rules::{
    ArtboardScope, CheckOptions, ColumnSpec, ComplianceReport, ProfileCatalog, ProfileSummary,
    ResolvedProfile, RuleId, canonical_font_family_name, check_compliance,
};
use figmend_svg::{CleanupOptions, CleanupOutcome, SvgIssueReport, cleanup_svg, detect_issues};
use figmend_vc::{ResilientVcAdapter, VcDoctorReport, probe_vc_environment};
use rayon::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::corpus::{
    CorpusOptions, CorpusSummaryReport, DRAFT_SAVE_CORPUS_PASS_THRESHOLD, execute_corpus_parallel,
};
use crate::error::CoreError;
use crate::safety::{
    CpuWorkerPool, FontReadinessReport, IllustratorLock, SharedIllustratorTransport,
    create_structural_checkpoint, ensure_write_once_pristine_backup, inspect_scientific_fonts,
    write_bytes_atomic, write_json_atomic,
};
use crate::session::{
    DEFAULT_MAX_PREVIEW_CACHE_BYTES, DEFAULT_MAX_SESSIONS, FigureHandle, SessionStore, UndoEntry,
};
use crate::trace::{
    RasterClassificationEntry, TraceImageOptions, TraceImageOutcome, execute_gated_raster_trace,
    suggest_raster_class_from_rgba,
};

/// Optional callback resolving `(width_px, height_px, rgba8)` for a [`RasterItem`] during `classify_rasters`.
pub type RasterRgbaLookup<'a> = &'a dyn Fn(&RasterItem) -> Option<(u32, u32, Vec<u8>)>;

/// Configuration for [`FigmendService`].
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub max_sessions: usize,
    pub max_preview_cache_bytes: usize,
    /// Optional custom directory containing extra user `*.yaml` journal profiles.
    pub custom_profiles_dir: Option<PathBuf>,
    /// Measured corpus `.ai` round-trip pass rate (`None` or `< 0.98` keeps `.vc-draft.ai` gated off).
    pub corpus_draft_pass_rate: Option<f64>,
    /// Optional deterministic override of installed OS font family names (for headless Linux CI simulation tests).
    pub override_installed_fonts: Option<BTreeSet<String>>,
    /// Reference ISO date (`"YYYY-MM-DD"`) for profile staleness checks.
    pub reference_date: String,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_preview_cache_bytes: DEFAULT_MAX_PREVIEW_CACHE_BYTES,
            custom_profiles_dir: None,
            corpus_draft_pass_rate: None,
            override_installed_fonts: None,
            reference_date: figmend_model::utc_today(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ArtboardSummaryItem {
    pub index: usize,
    pub name: String,
    pub width_mm: ArtboardMm,
    pub height_mm: ArtboardMm,
    pub text_count: usize,
    pub stroke_count: usize,
    pub raster_count: usize,
    pub panel_count: usize,
}

/// Summary returned by `open_figure`, `ai_attach`, and `ai_refresh`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OpenFigureSummary {
    pub handle: FigureHandle,
    pub source: ModelSource,
    pub attached_live_illustrator: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub artboards: Vec<ArtboardSummaryItem>,
    pub raster_effects_dpi: Option<Ppi>,
    pub document_color_mode: ColorMode,
}

/// File entry in a parallel `batch_check` folder scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchCheckFileEntry {
    pub file_name: String,
    pub path: String,
    pub passed: bool,
    pub fail_count: usize,
    pub warn_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ComplianceReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Complete parallel folder check output (`batch_check` / `figmend check --ci`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchCheckReport {
    pub profile_id: String,
    pub variant: String,
    pub total_files: usize,
    pub passed_files: usize,
    pub failed_files: usize,
    pub entries: Vec<BatchCheckFileEntry>,
    pub markdown_table: String,
}

/// Reference to either an open [`FigureHandle`] or a file path on disk (for `diff_figures`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FigureSourceRef {
    Handle(FigureHandle),
    Path(PathBuf),
}

/// Structural + visual diff bundle returned by `diff_figures`.
#[derive(Debug, Clone, PartialEq)]
pub struct FullFigureDiffOutcome {
    pub report: FigureDiffReport,
    pub markdown: String,
    pub old_preview: Option<RenderedPreview>,
    pub new_preview: Option<RenderedPreview>,
}

/// Bundle returned by `render_figure_preview`, ready for `figmend-mcp::overlay`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewBundle {
    pub preview: RenderedPreview,
    pub compliance: Option<ComplianceReport>,
    pub panels: Vec<Panel>,
}

/// Deepest folder level `batch_check` descends to below its target.
const MAX_FIGURE_WALK_DEPTH: usize = 8;

/// Collects `.ai` / `.pdf` figures under `dir`, descending into subfolders.
///
/// Hidden folders, build output and dependency folders are skipped, as are FigMend's own
/// backups, drafts and submission outputs. Symlinked folders are not followed.
fn collect_figure_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<(), CoreError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let skip = name.starts_with('.')
                || matches!(name.as_str(), "target" | "node_modules" | "figmend-out");
            if !skip && depth < MAX_FIGURE_WALK_DEPTH {
                collect_figure_files(&path, depth + 1, out)?;
            }
        } else if file_type.is_file()
            && !name.contains(".figmend-orig.")
            && !name.contains(".vc-draft.")
            && !name.contains(".fixed_stage.")
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("ai") || ext.eq_ignore_ascii_case("pdf")
                })
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Which engine applies the fixes of `fix_for_submission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FixEngine {
    /// FigMend's own PDF engine. (The name is kept for the day VectorCraft is reliable
    /// enough to be chosen automatically; today `auto` never picks it.)
    #[default]
    Auto,
    /// FigMend's own PDF engine.
    Pdf,
    /// VectorCraft, headless, on a temporary copy. It edits whole text objects, so it fixes
    /// far more than the PDF engine, but it is alpha software and can lose details when it
    /// opens a file. Its unmodified reading is saved next to the output for comparison, and
    /// the run is refused if the pixel values of an embedded image change.
    VectorCraft,
}

/// Parameters for headless `fix_for_submission`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FixForSubmissionRequest {
    pub handle: FigureHandle,
    pub profile_id: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub column: ColumnSpec,
    #[serde(default)]
    pub artboard_scope: ArtboardScope,
    pub output_dir: PathBuf,
    pub file_stem: String,
    pub export_pdf: bool,
    pub export_tiff: bool,
    #[serde(default)]
    pub export_png: bool,
    /// Recolour vector fills and strokes to a colour-blind-safe palette. Off by default: the
    /// tool cannot tell a categorical series from a sequential ramp, so recolouring is only
    /// done when asked for.
    #[serde(default)]
    pub remap_colors: bool,
    #[serde(default)]
    pub engine: FixEngine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmissionExportOutcome {
    /// `"vectorcraft"` or `"pdf"`: the engine that applied the fixes.
    pub engine: String,
    /// Planned operations the engine left out, and what to check.
    pub engine_notes: Vec<String>,
    /// VectorCraft's reading of the figure before any fix (VectorCraft engine only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vectorcraft_import_pdf: Option<PathBuf>,
    pub planned_ops_count: usize,
    pub finish_outcome: FinishPdfOutcome,
    pub report_markdown_path: PathBuf,
    pub post_fix_compliance: ComplianceReport,
}

/// Parameters for standalone `finish_output`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FinishOutputRequest {
    pub output_dir: PathBuf,
    #[serde(default)]
    pub dpi: Option<f64>,
    #[serde(default)]
    pub target_color_mode: Option<ColorMode>,
    pub export_pdf: bool,
    pub export_tiff: bool,
    #[serde(default)]
    pub export_png: bool,
}

/// Result of `save_fix_plan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavedPlanArtifact {
    pub plan_path: PathBuf,
    pub ops_count: usize,
    pub manual_findings_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_png_path: Option<PathBuf>,
}

/// Combined pathology + cleanup summary for `cleanup_svg`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SvgCleanupSummary {
    pub inspect_only: bool,
    pub issues_before: SvgIssueReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_output_path: Option<PathBuf>,
}

/// Structured environment health report returned by `doctor()`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub vectorcraft: VcDoctorReport,
    pub illustrator: ProbeStatus,
    pub fonts: FontReadinessReport,
    pub builtin_profile_count: usize,
}

/// Parameters for Illustrator `fix_compliance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AiFixComplianceRequest {
    pub handle: FigureHandle,
    pub profile_id: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub column: ColumnSpec,
    #[serde(default)]
    pub artboard_scope: ArtboardScope,
    #[serde(default)]
    pub only_rules: Option<Vec<RuleId>>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Result of an Illustrator batch operation (`fix_compliance`, `apply_ops`, `apply_plan`, `normalize_panel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AiBatchOutcome {
    pub dry_run: bool,
    pub mutated: bool,
    pub applied_ops_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance_after: Option<ComplianceReport>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UndoOutcome {
    pub restored_via_checkpoint: bool,
    pub description: String,
    pub fingerprint_item_count: usize,
}

/// Parameters for Illustrator `export`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AiExportRequest {
    pub handle: FigureHandle,
    pub format: ExportFormat,
    pub output_path: PathBuf,
    #[serde(default)]
    pub artboard_index: Option<usize>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub allow_overwrite_master: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AiExportOutcome {
    pub output_path: PathBuf,
    pub provenance_path: PathBuf,
    pub provenance: ProvenanceManifest,
}

/// Parameters for `create_layout`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CreateLayoutRequest {
    pub profile_id: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub column: ColumnSpec,
    pub rows: usize,
    pub cols: usize,
    pub gutter_mm: f64,
    #[serde(default)]
    pub total_height_mm: Option<f64>,
    #[serde(default)]
    pub emit_styles_dir: Option<PathBuf>,
    #[serde(default)]
    pub style_tool: Option<ReexportTool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LayoutSlotInfo {
    pub panel_id: String,
    pub label: String,
    pub bounds_mm: ArtboardRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_file_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LayoutCreatedOutcome {
    pub figure_width_mm: ArtboardMm,
    pub figure_height_mm: ArtboardMm,
    pub slots: Vec<LayoutSlotInfo>,
}

/// Parameters for `place_panel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlacePanelRequest {
    pub handle: FigureHandle,
    pub file_path: PathBuf,
    pub panel_id: String,
    pub slot_bounds_mm: ArtboardRect,
    #[serde(default)]
    pub script_path: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlacePanelOutcome {
    pub panel_id: String,
    pub min_effective_font_pt: Option<EffectivePt>,
    pub min_effective_stroke_pt: Option<EffectivePt>,
    pub recommendation: PanelActionChoice,
    pub recommendation_reason: String,
}

/// Parameters for `panel_inspect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PanelInspectRequest {
    pub handle: FigureHandle,
    #[serde(default)]
    pub artboard_index: Option<usize>,
    #[serde(default)]
    pub panel_id: Option<String>,
    pub profile_id: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub set_source_file: Option<String>,
    #[serde(default)]
    pub set_script: Option<String>,
    #[serde(default)]
    pub reexport_tool: Option<ReexportTool>,
    #[serde(default)]
    pub write_style_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SinglePanelInspection {
    pub panel_id: String,
    pub artboard_index: usize,
    pub bounds_mm: ArtboardRect,
    pub font_range_by_role_pt: BTreeMap<String, (f64, f64)>,
    pub thinnest_stroke_pt: Option<f64>,
    pub min_raster_ppi: Option<f64>,
    pub annotation_count: usize,
    pub recommendation: PanelActionChoice,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<PanelProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reexport_spec: Option<ReexportSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_style_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PanelInspectOutcome {
    pub panels: Vec<SinglePanelInspection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplacePanelOutcome {
    pub panel_id: String,
    pub transferred_annotations: Vec<String>,
    pub alignment_shift_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift_warning: Option<String>,
}

/// Shared, thread-safe (`Send + Sync`) orchestration service backing both `figmend-mcp` and `figmend-cli`.
pub struct FigmendService {
    config: ServiceConfig,
    profiles: Mutex<ProfileCatalog>,
    sessions: Mutex<SessionStore>,
    headless_backend: Arc<dyn HeadlessBackend>,
    illustrator_bridge: IllustratorBridge<SharedIllustratorTransport>,
    custom_ai_transport: bool,
    cpu_pool: CpuWorkerPool,
    checkpoint_dir: TempDir,
}

impl std::fmt::Debug for FigmendService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FigmendService")
            .field("headless_backend", &self.headless_backend.name())
            .field("illustrator_bridge", &self.illustrator_bridge)
            .finish()
    }
}

impl FigmendService {
    /// Creates a production [`FigmendService`] using `ResilientVcAdapter` and native OS Illustrator transport.
    pub fn new(config: ServiceConfig) -> Result<Self, CoreError> {
        let transport: Arc<dyn IllustratorTransport> =
            Arc::new(DefaultPlatformTransport::default());
        Self::with_backends(
            config,
            Arc::new(ResilientVcAdapter::new()),
            transport,
            false,
        )
    }

    /// Creates a [`FigmendService`] with custom headless and Illustrator transports (e.g. `MockIllustratorTransport`).
    pub fn with_backends(
        config: ServiceConfig,
        headless_backend: Arc<dyn HeadlessBackend>,
        illustrator_transport: Arc<dyn IllustratorTransport>,
        custom_ai_transport: bool,
    ) -> Result<Self, CoreError> {
        let mut catalog = ProfileCatalog::builtin()?;
        if let Some(dir) = &config.custom_profiles_dir
            && dir.is_dir()
        {
            catalog.load_directory(dir)?;
        }
        let store = SessionStore::new(config.max_sessions, config.max_preview_cache_bytes);
        let bridge =
            IllustratorBridge::with_transport(SharedIllustratorTransport(illustrator_transport))?;
        let checkpoint_dir = tempfile::Builder::new()
            .prefix("figmend-checkpoints-")
            .tempdir()?;

        Ok(Self {
            config,
            profiles: Mutex::new(catalog),
            sessions: Mutex::new(store),
            headless_backend,
            illustrator_bridge: bridge,
            custom_ai_transport,
            cpu_pool: CpuWorkerPool::default(),
            checkpoint_dir,
        })
    }

    pub fn session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn preview_cache_bytes_used(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total_preview_bytes()
    }

    // =========================================================================
    // Profiles & MCP Resource Helpers
    // =========================================================================

    pub fn list_profiles(&self) -> Vec<ProfileSummary> {
        let guard = self
            .profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.summaries(&self.config.reference_date)
    }

    pub fn get_profile(
        &self,
        id: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedProfile, CoreError> {
        let guard = self
            .profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.resolve(id, variant)?)
    }

    // =========================================================================
    // Headless Reading, Checking, Diffing, Previews, & Doctor
    // =========================================================================

    /// Opens a `.ai` or `.pdf` figure headlessly into the bounded [`SessionStore`].
    pub fn open_figure(&self, path: &Path) -> Result<OpenFigureSummary, CoreError> {
        let path_buf = path.to_path_buf();
        let backend = Arc::clone(&self.headless_backend);
        let (model, unsupported) = self.cpu_pool.run_sync_isolated(move |_| {
            let bytes = fs::read(&path_buf)?;
            let unsupported = scan_raw_bytes_for_unsupported_draft_features(&bytes);
            let m = backend.inspect_bytes(&bytes, Some(&path_buf))?;
            Ok((m, unsupported))
        })?;

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = store.insert_session(
            Some(path.to_path_buf()),
            model.clone(),
            false,
            None,
            unsupported,
        );
        Ok(build_open_summary(&handle, &model, false, Some(path), None))
    }

    pub fn close_figure(&self, handle: &FigureHandle) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close_figure(handle)
    }

    pub fn check_compliance(
        &self,
        handle: &FigureHandle,
        profile_id: &str,
        column: ColumnSpec,
        artboard_scope: ArtboardScope,
        variant: Option<&str>,
    ) -> Result<ComplianceReport, CoreError> {
        let profile = self.get_profile(profile_id, variant)?;
        let model = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .get(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?
                .model
                .clone()
        };

        let opts = CheckOptions {
            column,
            artboard_scope,
            reference_date: self.config.reference_date.clone(),
        };
        let report = self
            .cpu_pool
            .run_sync_isolated(move |_| Ok(check_compliance(&model, &profile, &opts)))?;

        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(handle)
        {
            entry.last_compliance = Some(report.clone());
        }
        Ok(report)
    }

    /// Parallel lock-free `rayon` compliance scan across `.ai` and `.pdf` files in `folder`.
    pub fn batch_check(
        &self,
        folder: &Path,
        profile_id: &str,
        column: ColumnSpec,
        variant: Option<&str>,
    ) -> Result<BatchCheckReport, CoreError> {
        let profile = self.get_profile(profile_id, variant)?;
        let mut files = Vec::new();
        collect_figure_files(folder, 0, &mut files)?;
        files.sort();

        let backend = Arc::clone(&self.headless_backend);
        let ref_date = self.config.reference_date.clone();
        let prof_clone = profile.clone();

        let entries: Vec<BatchCheckFileEntry> = self.cpu_pool.run_sync_isolated(move |pool| {
            let results = pool.install(|| {
                files
                    .par_iter()
                    .map(|p| {
                        let file_name = p
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("figure")
                            .to_owned();
                        match backend.inspect_file(p) {
                            Ok(m) => {
                                let rep = check_compliance(
                                    &m,
                                    &prof_clone,
                                    &CheckOptions {
                                        column,
                                        artboard_scope: ArtboardScope::All,
                                        reference_date: ref_date.clone(),
                                    },
                                );
                                BatchCheckFileEntry {
                                    file_name,
                                    path: p.display().to_string(),
                                    passed: rep.passed,
                                    fail_count: rep.fail_count,
                                    warn_count: rep.warn_count,
                                    report: Some(rep),
                                    error: None,
                                }
                            }
                            Err(err) => BatchCheckFileEntry {
                                file_name,
                                path: p.display().to_string(),
                                passed: false,
                                fail_count: 1,
                                warn_count: 0,
                                report: None,
                                error: Some(err.to_string()),
                            },
                        }
                    })
                    .collect()
            });
            Ok(results)
        })?;

        let total_files = entries.len();
        let passed_files = entries.iter().filter(|e| e.passed).count();
        let failed_files = total_files.saturating_sub(passed_files);

        let mut md = String::from("| Figure | Status | Fails | Warnings |\n|---|---|---:|---:|\n");
        for e in &entries {
            let status = if e.passed { "PASS" } else { "FAIL" };
            md.push_str(&format!(
                "| `{}` | {} | {} | {} |\n",
                e.file_name, status, e.fail_count, e.warn_count
            ));
        }

        Ok(BatchCheckReport {
            profile_id: profile.id,
            variant: profile.active_variant,
            total_files,
            passed_files,
            failed_files,
            entries,
            markdown_table: md,
        })
    }

    /// Semantic + optional rendered preview diff between two handles or files on disk.
    pub fn diff_figures(
        &self,
        old_source: &FigureSourceRef,
        new_source: &FigureSourceRef,
        artboard_index: Option<usize>,
    ) -> Result<FullFigureDiffOutcome, CoreError> {
        let (old_model, old_path) = self.load_source_ref(old_source)?;
        let (new_model, new_path) = self.load_source_ref(new_source)?;

        let report = self
            .cpu_pool
            .run_sync_isolated(move |_| Ok(diff_figures(&old_model, &new_model)))?;
        let markdown = report.to_markdown();

        let r_opts = RenderOpts {
            artboard_index: artboard_index.unwrap_or(0),
            region_mm: None,
            target_width_px: 800,
            supersample_factor: 2,
        };
        let old_preview = old_path
            .as_deref()
            .and_then(|p| self.headless_backend.render_preview(p, &r_opts).ok());
        let new_preview = new_path
            .as_deref()
            .and_then(|p| self.headless_backend.render_preview(p, &r_opts).ok());

        Ok(FullFigureDiffOutcome {
            report,
            markdown,
            old_preview,
            new_preview,
        })
    }

    /// Renders (or serves from the bounded LRU preview cache) an artboard preview + metadata.
    pub fn render_figure_preview(
        &self,
        handle: &FigureHandle,
        opts: &RenderOpts,
    ) -> Result<PreviewBundle, CoreError> {
        let cache_key = (
            opts.artboard_index,
            opts.target_width_px,
            opts.supersample_factor,
        );

        let (path_opt, cached_hit, compliance, panels) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
            let hit = if opts.region_mm.is_none() {
                entry.cached_previews.get(&cache_key).cloned()
            } else {
                None
            };
            let panels: Vec<Panel> = entry
                .model
                .panels
                .iter()
                .filter(|p| p.artboard_index == opts.artboard_index)
                .cloned()
                .collect();
            (
                entry.path.clone(),
                hit,
                entry.last_compliance.clone(),
                panels,
            )
        };

        if let Some(preview) = cached_hit {
            return Ok(PreviewBundle {
                preview,
                compliance,
                panels,
            });
        }

        let path = path_opt.ok_or_else(|| {
            CoreError::Validation(format!(
                "session '{handle}' has no backing file path on disk for headless preview rendering"
            ))
        })?;
        let backend = Arc::clone(&self.headless_backend);
        let opts_clone = opts.clone();
        let rendered = self
            .cpu_pool
            .run_sync_isolated(move |_| Ok(backend.render_preview(&path, &opts_clone)?))?;

        if opts.region_mm.is_none() {
            self.sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .put_preview(handle, cache_key, rendered.clone());
        }

        Ok(PreviewBundle {
            preview: rendered,
            compliance,
            panels,
        })
    }

    /// Reports environment health: VectorCraft, Ghostscript, Illustrator reachability, and genuine vs metric fonts.
    pub async fn doctor(&self) -> DoctorReport {
        let vectorcraft = probe_vc_environment().await;
        let illustrator = if self.custom_ai_transport {
            let _guard = IllustratorLock::acquire().await;
            self.illustrator_bridge
                .probe(&["ArialMT", "Helvetica", "Symbol"])
        } else {
            probe_illustrator()
        };
        let fonts = inspect_scientific_fonts(self.config.override_installed_fonts.as_ref());
        let builtin_profile_count = self
            .profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids()
            .count();

        DoctorReport {
            ok: vectorcraft.pure_rust_pdf_fallback_ready && builtin_profile_count >= 8,
            vectorcraft,
            illustrator,
            fonts,
            builtin_profile_count,
        }
    }

    // =========================================================================
    // Headless Submission Exports, Plans, Gated Drafts, SVG Cleanup, & Corpus
    // =========================================================================

    /// Headlessly applies Option B fixes to an in-memory copy (enforcing genuine installed target fonts
    /// when required by `profile`), runs `finish_pdf_and_rasterize`, and writes `provenance.json` + report.
    pub async fn fix_for_submission(
        &self,
        req: FixForSubmissionRequest,
    ) -> Result<SubmissionExportOutcome, CoreError> {
        let profile = self.get_profile(&req.profile_id, req.variant.as_deref())?;

        // Enforce no silent font spoofing: at least one non-Symbol allowed font must be genuinely installed!
        let font_report = inspect_scientific_fonts(self.config.override_installed_fonts.as_ref());
        let any_genuine_allowed = profile.fonts.allowed.iter().any(|allowed| {
            let fam = canonical_font_family_name(allowed);
            !fam.eq_ignore_ascii_case("Symbol")
                && font_report
                    .genuine_installed
                    .get(&fam)
                    .copied()
                    .unwrap_or(false)
        });
        if !any_genuine_allowed {
            return Err(CoreError::MissingGenuineFonts {
                profile_id: profile.id.clone(),
                missing_fonts: profile.fonts.allowed.clone(),
                guidance: font_report.linux_font_guidance.unwrap_or_else(|| {
                    "Install genuine target fonts or run `save_fix_plan` for an Illustrator colleague.".to_owned()
                }),
            });
        }

        let (source_path, model) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(&req.handle)
                .ok_or_else(|| CoreError::UnknownHandle(req.handle.0.clone()))?;
            let p = entry.path.clone().ok_or_else(|| {
                CoreError::Validation(
                    "fix_for_submission requires a file-backed figure handle".to_owned(),
                )
            })?;
            (p, entry.model.clone())
        };

        let check_opts = CheckOptions {
            column: req.column,
            artboard_scope: req.artboard_scope.clone(),
            reference_date: self.config.reference_date.clone(),
        };
        let pre_report = check_compliance(&model, &profile, &check_opts);
        let plan_with = |include_split_lines: bool| {
            build_fix_plan(
                &model,
                &pre_report,
                &profile,
                &PlanOptions {
                    column: req.column,
                    artboard_scope: req.artboard_scope.clone(),
                    panel_policy: PanelFixPolicy::Normalize,
                    remap_cvd_vectors: req.remap_colors,
                    include_split_lines,
                },
            )
        };

        crate::safety::validate_file_stem(&req.file_stem)?;
        for ext in ["pdf", "tiff", "png"] {
            crate::safety::refuse_overwriting_input(
                &source_path,
                &req.output_dir.join(format!("{}.{ext}", req.file_stem)),
            )?;
        }
        fs::create_dir_all(&req.output_dir)?;
        let temp_fixed_pdf = req
            .output_dir
            .join(format!("{}.fixed_stage.pdf", req.file_stem));
        let export_spec = ExportSpec {
            output_path: temp_fixed_pdf.clone(),
            format: ExportFormat::Pdf,
            artboard_index: None,
            dpi: Some(profile.raster.combination_min_dpi),
            target_color_mode: Some(profile.color.mode.to_model_color_mode()),
            embed_fonts: true,
            require_genuine_fonts: true,
            tiff_compression: figmend_model::TiffCompression::LzwPredictor2,
            max_file_size_bytes: Some(profile.formats.max_file_size_bytes()),
        };

        // VectorCraft edits whole text objects, so it can also fix lines the PDF stores in
        // pieces. It is used on a temporary copy, headless.
        let vc_possible =
            model.artboards.len() == 1 && figmend_vc::discover_vectorcraft_cli().is_some();
        let want_vc = match req.engine {
            FixEngine::Pdf | FixEngine::Auto => false,
            FixEngine::VectorCraft if vc_possible => true,
            FixEngine::VectorCraft => {
                return Err(CoreError::Validation(
                    "the VectorCraft engine needs VectorCraft installed (vectorcraft-cli on PATH, in FIGMEND_VC_CLI, or its default folder) and a figure with a single artboard".to_owned(),
                ));
            }
        };
        let mut engine_notes: Vec<String> = Vec::new();
        let mut vc_result = None;
        let import_pdf = req
            .output_dir
            .join(format!("{}.vectorcraft-import.pdf", req.file_stem));
        if want_vc {
            crate::safety::refuse_overwriting_input(&source_path, &import_pdf)?;
            let vc_plan = plan_with(true);
            let attempt = figmend_vc::fix_with_vectorcraft(
                &source_path,
                &model,
                &vc_plan.ops,
                &temp_fixed_pdf,
                Some(&import_pdf),
            )
            .await
            .map_err(|e| e.to_string())
            .and_then(|translation| {
                let bytes = fs::read(&temp_fixed_pdf).map_err(|e| e.to_string())?;
                // Research integrity: every embedded image must come out with the colour
                // values it went in with. VectorCraft may store an image differently (greyscale
                // as RGB, a transparency mask apart from the image); that is accepted and
                // reported. Changed values (resampling, colour conversion) refuse the run.
                let before = figmend_pdf::inspect_pdf_bytes(
                    &fs::read(&source_path).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                let after = figmend_pdf::inspect_pdf_bytes(&bytes).map_err(|e| e.to_string())?;
                let (mut stored_as_rgb, mut changed) = (0usize, 0usize);
                for src in &before.rasters {
                    if after
                        .rasters
                        .iter()
                        .any(|r| r.blake3_pixel_hash == src.blake3_pixel_hash)
                    {
                        continue;
                    }
                    let same_values = after
                        .rasters
                        .iter()
                        .any(|r| r.blake3_rgb_hash == src.blake3_rgb_hash);
                    if same_values {
                        stored_as_rgb += 1;
                    } else {
                        changed += 1;
                    }
                }
                if changed > 0 {
                    return Err(format!(
                        "its export changed the pixel values of {changed} of {} embedded image(s)",
                        before.rasters.len()
                    ));
                }
                let mut translation = translation;
                if stored_as_rgb > 0 {
                    translation.unapplied.push(format!(
                        "{stored_as_rgb} image(s) are stored differently in the output (greyscale as RGB, or the transparency mask kept apart); their colour values are unchanged"
                    ));
                }
                Ok((translation, bytes))
            });
            let _ = fs::remove_file(&temp_fixed_pdf);
            match attempt {
                Ok((translation, bytes)) => {
                    engine_notes.extend(translation.unapplied);
                    engine_notes.push(
                        "VectorCraft is alpha software: compare the output with your original before using it".to_owned(),
                    );
                    vc_result = Some((vc_plan, bytes));
                }
                Err(reason) => {
                    let _ = fs::remove_file(&import_pdf);
                    return Err(CoreError::Validation(format!(
                        "the VectorCraft engine failed: {reason}. Use the default engine instead"
                    )));
                }
            }
        }
        let (plan, fixed_pdf_bytes, engine) = match vc_result {
            Some((plan, bytes)) => (plan, bytes, "vectorcraft"),
            None => {
                let plan = plan_with(false);
                let _ =
                    self.headless_backend
                        .export_figure(&source_path, &plan.ops, &export_spec)?;
                let bytes = fs::read(&temp_fixed_pdf)?;
                let _ = fs::remove_file(&temp_fixed_pdf);
                (plan, bytes, "pdf")
            }
        };

        let mut finish_opts = FinishPdfOptions::new(&req.output_dir, &req.file_stem);
        finish_opts.source_label = source_path.display().to_string();
        finish_opts.target_color_mode = profile.color.mode.to_model_color_mode();
        finish_opts.dpi = profile
            .raster
            .combination_min_dpi
            .max(profile.raster.photo_min_dpi)
            .value();
        finish_opts.export_pdf = req.export_pdf;
        finish_opts.export_tiff = req.export_tiff;
        finish_opts.export_png = req.export_png;
        finish_opts.max_file_size_mb = Some(profile.formats.max_file_size_mb);
        finish_opts.profile_id = Some(profile.id.clone());
        finish_opts.backend_source = ModelSource::PdfFallback;

        let finish_outcome = finish_pdf_and_rasterize(&fixed_pdf_bytes, &finish_opts).await?;
        let post_model = self
            .headless_backend
            .inspect_bytes(&fixed_pdf_bytes, Some(&source_path))?;
        let post_fix_compliance = check_compliance(&post_model, &profile, &check_opts);

        let report_md_path = req
            .output_dir
            .join(format!("{}.compliance.md", req.file_stem));
        let md = format!(
            "# FigMend Submission Report (`{}`)\n\n\
             - **Profile:** `{}` (`{}`)\n\
             - **Engine:** {}\n\
             - **Planned operations applied on copy:** {}\n\
             - **Master file untouched:** `{}`\n\
             - **Post-fix status:** {} ({} fails, {} warnings)\n\
             - **Provenance manifest:** `{}`\n",
            req.file_stem,
            profile.id,
            profile.active_variant,
            if engine_notes.is_empty() {
                engine.to_owned()
            } else {
                format!("{engine} ({})", engine_notes.join("; "))
            },
            plan.ops.len(),
            source_path.display(),
            if post_fix_compliance.passed {
                "PASS"
            } else {
                "REQUIRES MANUAL ATTENTION"
            },
            post_fix_compliance.fail_count,
            post_fix_compliance.warn_count,
            finish_outcome.provenance_path.display()
        );
        write_bytes_atomic(&report_md_path, md.as_bytes())?;

        Ok(SubmissionExportOutcome {
            engine: engine.to_owned(),
            engine_notes,
            vectorcraft_import_pdf: (engine == "vectorcraft").then_some(import_pdf),
            planned_ops_count: plan.ops.len(),
            finish_outcome,
            report_markdown_path: report_md_path,
            post_fix_compliance,
        })
    }

    /// Standalone headless PDF/TIFF/ICC finishing pipeline (`finish_output`).
    pub async fn finish_output(
        &self,
        path: &Path,
        profile_id: &str,
        variant: Option<&str>,
        req: FinishOutputRequest,
    ) -> Result<FinishPdfOutcome, CoreError> {
        let profile = self.get_profile(profile_id, variant)?;
        let pdf_bytes = fs::read(path)?;
        let base_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output");
        // Never write `<stem>.pdf` over the input: when the output folder is the input's own
        // folder, the finished files get a `_finished` suffix instead.
        let collides = ["pdf", "tiff", "png"].iter().any(|ext| {
            crate::safety::same_file(path, &req.output_dir.join(format!("{base_stem}.{ext}")))
        });
        let stem_owned = if collides {
            format!("{base_stem}_finished")
        } else {
            base_stem.to_owned()
        };
        let stem = stem_owned.as_str();

        let mut opts = FinishPdfOptions::new(&req.output_dir, stem);
        opts.source_label = path.display().to_string();
        opts.target_color_mode = req
            .target_color_mode
            .unwrap_or_else(|| profile.color.mode.to_model_color_mode());
        opts.dpi = req
            .dpi
            .unwrap_or_else(|| profile.raster.combination_min_dpi.value());
        opts.export_pdf = req.export_pdf;
        opts.export_tiff = req.export_tiff;
        opts.export_png = req.export_png;
        opts.max_file_size_mb = Some(profile.formats.max_file_size_mb);
        opts.profile_id = Some(profile.id);
        Ok(finish_pdf_and_rasterize(&pdf_bytes, &opts).await?)
    }

    /// Atomically writes a portable `.figmend-plan.json` (with discrete + fuzzy `Locator`s)
    /// for an Illustrator collaborator.
    pub fn save_fix_plan(
        &self,
        handle: &FigureHandle,
        profile_id: &str,
        column: ColumnSpec,
        artboard_scope: ArtboardScope,
        variant: Option<&str>,
        output_plan_path: Option<&Path>,
    ) -> Result<SavedPlanArtifact, CoreError> {
        let profile = self.get_profile(profile_id, variant)?;
        let (path_opt, model) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
            (entry.path.clone(), entry.model.clone())
        };

        let report = check_compliance(
            &model,
            &profile,
            &CheckOptions {
                column,
                artboard_scope: artboard_scope.clone(),
                reference_date: self.config.reference_date.clone(),
            },
        );
        let plan = build_fix_plan(
            &model,
            &report,
            &profile,
            &PlanOptions {
                column,
                artboard_scope,
                panel_policy: PanelFixPolicy::Ask,
                remap_cvd_vectors: false,
                include_split_lines: false,
            },
        );

        let plan_path = match output_plan_path {
            Some(p) => p.to_path_buf(),
            None => {
                let src = path_opt
                    .as_deref()
                    .unwrap_or_else(|| Path::new("figure.ai"));
                let parent = src.parent().unwrap_or_else(|| Path::new("."));
                let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("figure");
                parent.join(format!("{stem}.figmend-plan.json"))
            }
        };

        let source_label = path_opt
            .as_ref()
            .map_or_else(|| handle.0.clone(), |p| p.display().to_string());
        let source_hash = model
            .fingerprint
            .file_blake3_hex
            .clone()
            .unwrap_or_else(|| compute_blake3_hex(source_label.as_bytes()));

        let plan_file = FixPlanFile::from_fix_plan(source_label, source_hash, &plan);
        plan_file.save_atomic(&plan_path)?;

        Ok(SavedPlanArtifact {
            plan_path,
            ops_count: plan.ops.len(),
            manual_findings_count: plan.manual_findings.len(),
            preview_png_path: None,
        })
    }

    /// Experimental `.vc-draft.ai` writer enforcing both gates:
    /// 1. Corpus gate (`corpus_draft_pass_rate >= 0.98`).
    /// 2. Per-figure unsupported-feature gate (`unsupported_draft_features.is_empty()`).
    pub fn save_draft(
        &self,
        handle: &FigureHandle,
        output_draft_path: Option<&Path>,
    ) -> Result<PathBuf, CoreError> {
        let rate = self.config.corpus_draft_pass_rate.unwrap_or(0.0);
        if rate < DRAFT_SAVE_CORPUS_PASS_THRESHOLD {
            return Err(CoreError::DraftSaveGated {
                reason: format!(
                    "corpus round-trip pass rate ({:.1}%) is below the {:.0}% safety threshold; use `save_fix_plan` instead",
                    rate * 100.0,
                    DRAFT_SAVE_CORPUS_PASS_THRESHOLD * 100.0
                ),
            });
        }

        let (src_path, unsupported) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
            let src = entry
                .path
                .clone()
                .ok_or_else(|| CoreError::DraftSaveGated {
                    reason: "handle has no source `.ai` file on disk".to_owned(),
                })?;
            (src, entry.unsupported_draft_features.clone())
        };

        if !unsupported.is_empty() {
            return Err(CoreError::DraftSaveGated {
                reason: format!(
                    "figure uses features outside VectorCraft's safe `.ai` save subset: {unsupported:?}"
                ),
            });
        }

        let draft_path = match output_draft_path {
            Some(p) => {
                if crate::safety::same_file(p, &src_path) {
                    return Err(CoreError::DraftSaveGated {
                        reason: "draft save must never overwrite the master `.ai` file".to_owned(),
                    });
                }
                p.to_path_buf()
            }
            None => {
                let parent = src_path.parent().unwrap_or_else(|| Path::new("."));
                let stem = src_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("figure");
                parent.join(format!("{stem}.vc-draft.ai"))
            }
        };

        let spec = ExportSpec::new(&draft_path, ExportFormat::Pdf);
        let ops = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_peek(handle)
            .and_then(|e| e.last_fix_plan.as_ref().map(|p| p.ops.clone()))
            .unwrap_or_default();
        let _ = self
            .headless_backend
            .export_figure(&src_path, &ops, &spec)?;
        Ok(draft_path)
    }

    /// Headless live-text-preserving AI-SVG cleanup (`cleanup_svg`).
    pub fn cleanup_svg_file(
        &self,
        path: &Path,
        opts: &CleanupOptions,
        inspect_only: bool,
        output_path: Option<&Path>,
    ) -> Result<SvgCleanupSummary, CoreError> {
        self.cleanup_svg_file_with_pdf(path, opts, inspect_only, output_path, None)
    }

    /// Headless live-text-preserving AI-SVG cleanup with optional native vector-PDF output (`pdf_out`).
    pub fn cleanup_svg_file_with_pdf(
        &self,
        path: &Path,
        opts: &CleanupOptions,
        inspect_only: bool,
        output_path: Option<&Path>,
        pdf_out: Option<&Path>,
    ) -> Result<SvgCleanupSummary, CoreError> {
        if !inspect_only {
            if let Some(out) = output_path {
                crate::safety::require_output_extension(out, &["svg"])?;
                crate::safety::refuse_overwriting_input(path, out)?;
            }
            if let Some(pdf_dest) = pdf_out {
                crate::safety::require_output_extension(pdf_dest, &["pdf"])?;
                crate::safety::refuse_overwriting_input(path, pdf_dest)?;
            }
        }
        let raw = fs::read_to_string(path)?;
        let issues_before = detect_issues(&raw)?;
        if inspect_only {
            return Ok(SvgCleanupSummary {
                inspect_only: true,
                issues_before,
                cleanup: None,
                output_path: None,
                pdf_output_path: None,
            });
        }

        let opts_clone = opts.clone();
        let want_pdf = pdf_out.is_some();
        let (outcome, pdf_bytes_opt) = self.cpu_pool.run_sync_isolated(move |_| {
            let cleaned = cleanup_svg(&raw, &opts_clone)?;
            let pdf_bytes = if want_pdf {
                Some(crate::svg_pdf::render_svg_xml_to_pdf_bytes(
                    &cleaned.cleaned_svg,
                )?)
            } else {
                None
            };
            Ok((cleaned, pdf_bytes))
        })?;

        // The render comparison is a gate, not a statistic: a cleanup that changed how the
        // figure looks is not written anywhere.
        if outcome.ssim < opts.min_ssim {
            return Err(CoreError::Validation(format!(
                "cleanup changed the rendering (SSIM {:.4} is below the required {:.2}), so nothing was written; rerun with fewer `steps`, or lower `min_ssim` only after inspecting the result",
                outcome.ssim, opts.min_ssim
            )));
        }

        let written_to = if let Some(out) = output_path {
            write_bytes_atomic(out, outcome.cleaned_svg.as_bytes())?;
            Some(out.to_path_buf())
        } else {
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("cleaned");
            let dest = parent.join(format!("{stem}.figmend-clean.svg"));
            write_bytes_atomic(&dest, outcome.cleaned_svg.as_bytes())?;
            Some(dest)
        };

        let pdf_written_to = if let (Some(pdf_dest), Some(pdf_bytes)) = (pdf_out, pdf_bytes_opt) {
            write_bytes_atomic(pdf_dest, &pdf_bytes)?;
            Some(pdf_dest.to_path_buf())
        } else {
            None
        };

        Ok(SvgCleanupSummary {
            inspect_only: false,
            issues_before,
            cleanup: Some(outcome),
            output_path: written_to,
            pdf_output_path: pdf_written_to,
        })
    }

    /// Renders an SVG XML string into a live-text vector PDF and writes it atomically to `pdf_out`.
    pub fn render_cleaned_svg_to_pdf_file(
        &self,
        svg_xml: &str,
        pdf_out: &Path,
    ) -> Result<PathBuf, CoreError> {
        let xml_owned = svg_xml.to_owned();
        let pdf_bytes = self
            .cpu_pool
            .run_sync_isolated(move |_| crate::svg_pdf::render_svg_xml_to_pdf_bytes(&xml_owned))?;
        crate::safety::require_output_extension(pdf_out, &["pdf"])?;
        write_bytes_atomic(pdf_out, &pdf_bytes)?;
        Ok(pdf_out.to_path_buf())
    }

    /// Parallel lock-free `rayon` corpus runner (`figmend corpus`).
    pub fn run_corpus(
        &self,
        corpus_dir: &Path,
        opts: &CorpusOptions,
    ) -> Result<CorpusSummaryReport, CoreError> {
        let backend = Arc::clone(&self.headless_backend);
        let dir = corpus_dir.to_path_buf();
        let opts_clone = opts.clone();
        self.cpu_pool.run_sync_isolated(move |pool| {
            execute_corpus_parallel(pool, backend.as_ref(), &dir, &opts_clone)
        })
    }

    // =========================================================================
    // Illustrator Live Editing & Closed-Loop Panel Workflows
    // =========================================================================

    /// Attaches to an Illustrator document, creating a write-once `.figmend-orig.ai` backup and tagging items.
    pub async fn ai_attach(&self, path: Option<&Path>) -> Result<OpenFigureSummary, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        let mut explicit_backup = None;
        if let Some(p) = path
            && p.exists()
        {
            let (bpath, _) = ensure_write_once_pristine_backup(p)?;
            explicit_backup = Some(bpath);
        }

        let dump = self.illustrator_bridge.attach(AttachOptions {
            open_path: path.map(Path::to_path_buf),
            skip_pasteboard: true,
            tag_items: true,
            include_filled_paths: false,
            create_write_once_backup: true,
        })?;
        let backup_path = dump.backup_path.clone().or(explicit_backup);
        let doc_path = dump
            .document_path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| path.map(Path::to_path_buf));
        let model = dump_to_figure_model(&dump)?;

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = store.insert_session(
            doc_path.clone(),
            model.clone(),
            true,
            backup_path.clone(),
            Vec::new(),
        );
        Ok(build_open_summary(
            &handle,
            &model,
            true,
            doc_path.as_deref(),
            backup_path.as_deref(),
        ))
    }

    /// Re-dumps the active Illustrator document into the cached handle after manual user edits.
    pub async fn ai_refresh(&self, handle: &FigureHandle) -> Result<OpenFigureSummary, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;
        let dump = self.illustrator_bridge.dump(true)?;
        let model = dump_to_figure_model(&dump)?;

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = store
            .get_mut(handle)
            .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
        entry.model = model.clone();
        entry.cached_previews.clear();
        let path_clone = entry.path.clone();
        let backup_clone = entry.backup_path.clone();
        Ok(build_open_summary(
            handle,
            &model,
            true,
            path_clone.as_deref(),
            backup_clone.as_deref(),
        ))
    }

    /// Plans and applies all journal compliance fixes in one preflighted Illustrator batch.
    pub async fn fix_compliance(
        &self,
        req: AiFixComplianceRequest,
    ) -> Result<AiBatchOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(&req.handle)?;
        let profile = self.get_profile(&req.profile_id, req.variant.as_deref())?;

        let mut model = self.clone_session_model(&req.handle)?;
        let check_opts = CheckOptions {
            column: req.column,
            artboard_scope: req.artboard_scope.clone(),
            reference_date: self.config.reference_date.clone(),
        };
        let mut pre_report = check_compliance(&model, &profile, &check_opts);
        if let Some(only) = &req.only_rules {
            pre_report.findings.retain(|f| only.contains(&f.rule_id));
        }

        let plan = build_fix_plan(
            &model,
            &pre_report,
            &profile,
            &PlanOptions {
                column: req.column,
                artboard_scope: req.artboard_scope,
                panel_policy: PanelFixPolicy::Normalize,
                remap_cvd_vectors: false,
                include_split_lines: false,
            },
        );
        let filtered_ops = filter_ops_by_rule_subset(&plan.ops, req.only_rules.as_deref());

        if req.dry_run {
            let mut batch_req =
                figmend_ai::backend_ops_to_batch_request(&filtered_ops, &model, &model.fingerprint);
            batch_req.dry_run = true;
            let res = self.illustrator_bridge.apply_batch(batch_req)?;
            return Ok(AiBatchOutcome {
                dry_run: true,
                mutated: res.mutated,
                applied_ops_count: filtered_ops.len(),
                compliance_after: Some(pre_report),
                warnings: Vec::new(),
            });
        }

        let checkpoint_entry =
            self.maybe_checkpoint_before_structural(&req.handle, &filtered_ops, &model)?;
        let applied = self
            .illustrator_bridge
            .execute_backend_ops(&filtered_ops, &mut model)
            .map_err(Self::explain_partial_batch)?;
        self.resync_model_from_illustrator(&mut model);
        let post_report = check_compliance(&model, &profile, &check_opts);

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.get_mut(&req.handle) {
            entry.model = model;
            entry.cached_previews.clear();
            entry.last_compliance = Some(post_report.clone());
            entry.last_fix_plan = Some(plan);
            if let Some(cp) = checkpoint_entry {
                entry.undo_stack.push(cp);
            } else {
                entry.undo_stack.push(UndoEntry::PropertyBatch {
                    description: format!("fix_compliance({})", req.profile_id),
                    undo_plan: applied.undo_plan,
                });
            }
        }

        Ok(AiBatchOutcome {
            dry_run: false,
            mutated: applied.apply_result.mutated,
            applied_ops_count: applied.apply_result.applied_count,
            compliance_after: Some(post_report),
            warnings: applied.warnings,
        })
    }

    /// Executes an explicit list of backend-neutral operations (`apply_ops`).
    pub async fn apply_ops(
        &self,
        handle: &FigureHandle,
        ops: &[BackendOp],
        dry_run: bool,
    ) -> Result<AiBatchOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;
        let mut model = self.clone_session_model(handle)?;

        if dry_run {
            let mut batch_req =
                figmend_ai::backend_ops_to_batch_request(ops, &model, &model.fingerprint);
            batch_req.dry_run = true;
            let res = self.illustrator_bridge.apply_batch(batch_req)?;
            return Ok(AiBatchOutcome {
                dry_run: true,
                mutated: res.mutated,
                applied_ops_count: ops.len(),
                compliance_after: None,
                warnings: Vec::new(),
            });
        }

        let cp = self.maybe_checkpoint_before_structural(handle, ops, &model)?;
        let applied = self
            .illustrator_bridge
            .execute_backend_ops(ops, &mut model)?;

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.get_mut(handle) {
            entry.model = model;
            entry.cached_previews.clear();
            if let Some(cp_entry) = cp {
                entry.undo_stack.push(cp_entry);
            } else {
                entry.undo_stack.push(UndoEntry::PropertyBatch {
                    description: "apply_ops".to_owned(),
                    undo_plan: applied.undo_plan,
                });
            }
        }

        Ok(AiBatchOutcome {
            dry_run: false,
            mutated: applied.apply_result.mutated,
            applied_ops_count: applied.apply_result.applied_count,
            compliance_after: None,
            warnings: applied.warnings,
        })
    }

    /// Pulls a fresh Illustrator dump, resolves all cross-engine `Locator`s in Rust (aborting cleanly
    /// with zero mutations if any locator is missing or ambiguous), applies in one batch, and re-checks.
    pub async fn apply_plan(
        &self,
        handle: &FigureHandle,
        plan_file_path: &Path,
    ) -> Result<AiBatchOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;
        let plan_file = FixPlanFile::load_from_file(plan_file_path)?;
        let profile = self.get_profile(&plan_file.profile_id, Some(&plan_file.variant))?;

        // Refresh dump from Illustrator so Locator matching sees exact current live DOM
        let fresh_dump = self.illustrator_bridge.dump(true)?;
        let mut live_model = dump_to_figure_model(&fresh_dump)?;

        // Resolve all Locators in Rust BEFORE touching Illustrator!
        let concrete_ops = plan_file.resolve_against_live_model(&live_model)?;

        let cp = self.maybe_checkpoint_before_structural(handle, &concrete_ops, &live_model)?;
        let applied = self
            .illustrator_bridge
            .execute_backend_ops(&concrete_ops, &mut live_model)
            .map_err(Self::explain_partial_batch)?;
        self.resync_model_from_illustrator(&mut live_model);

        let post_report = check_compliance(
            &live_model,
            &profile,
            &CheckOptions {
                column: plan_file.column,
                artboard_scope: ArtboardScope::All,
                reference_date: self.config.reference_date.clone(),
            },
        );

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.get_mut(handle) {
            entry.model = live_model;
            entry.cached_previews.clear();
            entry.last_compliance = Some(post_report.clone());
            if let Some(cp_entry) = cp {
                entry.undo_stack.push(cp_entry);
            } else {
                entry.undo_stack.push(UndoEntry::PropertyBatch {
                    description: format!("apply_plan({})", plan_file_path.display()),
                    undo_plan: applied.undo_plan,
                });
            }
        }

        Ok(AiBatchOutcome {
            dry_run: false,
            mutated: applied.apply_result.mutated,
            applied_ops_count: applied.apply_result.applied_count,
            compliance_after: Some(post_report),
            warnings: applied.warnings,
        })
    }

    /// Deterministically reverts the most recent Illustrator batch without calling `app.undo()`.
    pub async fn undo(&self, handle: &FigureHandle) -> Result<UndoOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;

        let (popped, mut model, master_path) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get_mut(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
            let last = entry.undo_stack.pop().ok_or_else(|| {
                CoreError::Validation("undo stack is empty for this handle".to_owned())
            })?;
            (last, entry.model.clone(), entry.path.clone())
        };

        match popped {
            UndoEntry::PropertyBatch {
                description,
                undo_plan,
            } => {
                // Replaying inverse operations is only exact for strokes, colours and document
                // settings. The first live run showed that for text and resizing it is not:
                // a multi-style label was cut down to its first run, and restored sizes were
                // scaled again by the undone resize. Those batches are therefore not undone
                // from here; Illustrator's own undo history reverses them exactly.
                let touches_text_or_layout = undo_plan.inverse_backend_ops.iter().any(|op| {
                    matches!(
                        op,
                        BackendOp::SetFonts { .. }
                            | BackendOp::FixMicroTypography { .. }
                            | BackendOp::EditText { .. }
                            | BackendOp::ResizeToWidth { .. }
                            | BackendOp::AddPanelLabels { .. }
                    )
                });
                if touches_text_or_layout {
                    let mut store = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = store.get_mut(handle) {
                        entry.undo_stack.push(UndoEntry::PropertyBatch {
                            description: description.clone(),
                            undo_plan,
                        });
                    }
                    let backup = master_path
                        .as_deref()
                        .map(crate::safety::backup_path_for_master);
                    return Err(CoreError::Validation(format!(
                        "'{description}' changed text or resized the figure, which cannot be reversed exactly from here. \
                         Use Edit > Undo in Illustrator (repeat until the change is gone) or File > Revert{}. Nothing was changed.",
                        backup.map_or_else(String::new, |b| format!(
                            "; the file as it was before FigMend first touched it is at `{}`",
                            b.display()
                        ))
                    )));
                }
                // The entry was taken off the stack above; if the undo is refused (for example
                // because the document was saved in between and its fingerprint moved), put it
                // back so the user can retry instead of losing the only way to undo.
                if let Err(err) = self.illustrator_bridge.undo_batch(&undo_plan, &mut model) {
                    let mut store = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = store.get_mut(handle) {
                        entry.undo_stack.push(UndoEntry::PropertyBatch {
                            description,
                            undo_plan,
                        });
                    }
                    return Err(err.into());
                }
                let count = model.fingerprint.item_count;
                let mut store = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = store.get_mut(handle) {
                    entry.model = model;
                    entry.cached_previews.clear();
                }
                Ok(UndoOutcome {
                    restored_via_checkpoint: false,
                    description,
                    fingerprint_item_count: count,
                })
            }
            UndoEntry::CheckpointRestore {
                description,
                checkpoint_path,
                pre_model,
            } => {
                // A structural change (delete, merge, panel replacement) cannot be reversed
                // through the bridge, and the checkpoint is only a copy of the file as last
                // saved. Copying it over the master would discard everything saved since, while
                // the document open in Illustrator would stay as it is. So nothing is written:
                // the entry goes back on the stack and the user is told how to revert.
                let _ = pre_model;
                let mut store = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = store.get_mut(handle) {
                    entry.undo_stack.push(UndoEntry::CheckpointRestore {
                        description: description.clone(),
                        checkpoint_path: checkpoint_path.clone(),
                        pre_model: entry.model.clone(),
                    });
                }
                let revert_hint = if checkpoint_path.is_file() {
                    format!(
                        "a copy of the file as it was last saved before the change is at `{}`",
                        checkpoint_path.display()
                    )
                } else {
                    "no checkpoint file exists because the document had not been saved".to_owned()
                };
                let master_label = master_path.as_ref().map_or_else(
                    || "the document".to_owned(),
                    |p| format!("`{}`", p.display()),
                );
                Err(CoreError::Validation(format!(
                    "'{description}' changed the document's structure and cannot be undone from here. \
                     Use Edit > Undo in Illustrator (or File > Revert) on {master_label}; {revert_hint}. \
                     Nothing was written to disk."
                )))
            }
        }
    }

    /// Exports an Illustrator-attached figure (never overwriting master `.ai` unless explicitly allowed)
    /// and writes cryptographic `provenance.json`.
    pub async fn export(&self, req: AiExportRequest) -> Result<AiExportOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(&req.handle)?;
        let (master_path, model) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(&req.handle)
                .ok_or_else(|| CoreError::UnknownHandle(req.handle.0.clone()))?;
            (entry.path.clone(), entry.model.clone())
        };

        if !req.allow_overwrite_master
            && let Some(master) = &master_path
            && crate::safety::same_file(master, &req.output_path)
        {
            return Err(CoreError::Validation(
                "refusing to overwrite original master `.ai` file without `allow_overwrite_master = true`".to_owned(),
            ));
        }

        let ai_op = if req.format == ExportFormat::AiDraft {
            AiBatchOp::SaveCopy {
                output_path: req.output_path.display().to_string(),
                pdf_compatible: true,
                allow_overwrite_active: req.allow_overwrite_master,
            }
        } else {
            let ai_fmt = match req.format {
                ExportFormat::Pdf => AiExportFormat::Pdf,
                ExportFormat::Eps => AiExportFormat::Eps,
                ExportFormat::Png | ExportFormat::Jpeg => AiExportFormat::Png,
                ExportFormat::Tiff => AiExportFormat::Tiff,
                ExportFormat::Svg => AiExportFormat::Svg,
                ExportFormat::AiDraft => AiExportFormat::Ai,
            };
            AiExportOpHelper::make_export_op(ai_fmt, &req.output_path, req.artboard_index, 600.0)
        };

        let _ = self
            .illustrator_bridge
            .apply_batch(ApplyBatchRequest::new(vec![ai_op]))?;

        // Illustrator names the file itself for some formats (it writes `.tif` when asked for
        // `.tiff`). Report the file that actually exists instead of a path that does not.
        let mut req = req;
        if !req.output_path.is_file() {
            let written = ["tif", "tiff", "jpg", "jpeg"]
                .iter()
                .map(|ext| req.output_path.with_extension(ext))
                .find(|candidate| candidate.is_file());
            if let Some(actual) = written {
                req.output_path = actual;
            }
        }

        if let Some(pid) = &req.profile_id {
            let prof = self.get_profile(pid, req.variant.as_deref())?;
            if req.output_path.is_file() {
                let sz = fs::metadata(&req.output_path)?.len();
                let limit = prof.formats.max_file_size_bytes();
                if sz > limit {
                    return Err(CoreError::Backend(
                        figmend_model::BackendError::FileSizeExceeded {
                            actual_bytes: sz,
                            limit_bytes: limit,
                        },
                    ));
                }
            }
        }

        // The export is written by Illustrator and is not read back here, so every entry is
        // recorded as not verified.
        let rasters: Vec<RasterProvenanceEntry> = model
            .active_rasters(req.artboard_index)
            .map(RasterProvenanceEntry::from_source_raster)
            .collect();
        let provenance = ProvenanceManifest {
            schema_version: ProvenanceManifest::CURRENT_SCHEMA_VERSION,
            source_file: master_path
                .as_ref()
                .map_or_else(|| req.handle.0.clone(), |p| p.display().to_string()),
            source_blake3_hex: model
                .fingerprint
                .file_blake3_hex
                .unwrap_or_else(|| compute_blake3_hex(req.handle.0.as_bytes())),
            output_file: Some(req.output_path.display().to_string()),
            output_blake3_hex: req
                .output_path
                .is_file()
                .then(|| fs::read(&req.output_path).ok())
                .flatten()
                .map(|b| compute_blake3_hex(&b)),
            profile_id: req.profile_id,
            generated_at_utc: figmend_model::utc_now_rfc3339(),
            backend: ModelSource::IllustratorLive,
            rasters,
        };
        provenance
            .verify_research_integrity()
            .map_err(|errs| CoreError::IntegrityRefusal {
                reason: errs.join("; "),
            })?;

        let prov_path = provenance_sidecar_path(&req.output_path);
        write_json_atomic(&prov_path, &provenance)?;

        Ok(AiExportOutcome {
            output_path: req.output_path,
            provenance_path: prov_path,
            provenance,
        })
    }

    /// Computes a journal-compliant `rows x cols` grid layout and optionally emits per-slot `.mplstyle` / `ggplot2` files.
    pub fn create_layout(
        &self,
        req: CreateLayoutRequest,
    ) -> Result<LayoutCreatedOutcome, CoreError> {
        let profile = self.get_profile(&req.profile_id, req.variant.as_deref())?;
        let rows = req.rows.max(1);
        let cols = req.cols.max(1);
        let gutter = req.gutter_mm.max(0.0);

        let fig_w = profile
            .widths_mm
            .target_for(req.column, profile.widths_mm.single)
            .unwrap_or(profile.widths_mm.single);

        let margin = 3.0_f64;
        let usable_w = (fig_w.value() - 2.0 * margin - ((cols - 1) as f64) * gutter).max(10.0);
        let slot_w = usable_w / (cols as f64);

        let default_h =
            (rows as f64) * (slot_w * 0.75) + ((rows - 1) as f64) * gutter + 2.0 * margin;
        let fig_h_val = req
            .total_height_mm
            .unwrap_or(default_h)
            .min(profile.max_height_mm.value());
        let usable_h = (fig_h_val - 2.0 * margin - ((rows - 1) as f64) * gutter).max(10.0);
        let slot_h = usable_h / (rows as f64);

        let mut slots = Vec::with_capacity(rows * cols);
        let tool = req.style_tool.unwrap_or(ReexportTool::Matplotlib);

        for r in 0..rows {
            for c in 0..cols {
                let idx = r * cols + c;
                let label = profile.fonts.panel_label.format_index(idx);
                let pid = ((b'a' + (idx % 26) as u8) as char).to_string();
                let x = margin + (c as f64) * (slot_w + gutter);
                let y = margin + (r as f64) * (slot_h + gutter);
                let bounds_mm = ArtboardRect::from_xywh_mm(x, y, slot_w, slot_h);

                let style_file_path = if let Some(dir) = &req.emit_styles_dir {
                    let spec = match tool {
                        ReexportTool::Matplotlib => generate_mplstyle(&pid, bounds_mm, &profile),
                        ReexportTool::Ggplot2 => generate_ggplot2_spec(
                            &pid,
                            bounds_mm,
                            &profile,
                            &format!("panel_{pid}.pdf"),
                        ),
                        ReexportTool::Prism => generate_prism_spec(&pid, bounds_mm, &profile),
                    };
                    let out_p = dir.join(&spec.recommended_filename);
                    write_style_file_atomic(&out_p, &spec.style_content)?;
                    Some(out_p)
                } else {
                    None
                };

                slots.push(LayoutSlotInfo {
                    panel_id: pid,
                    label,
                    bounds_mm,
                    style_file_path,
                });
            }
        }

        Ok(LayoutCreatedOutcome {
            figure_width_mm: fig_w,
            figure_height_mm: ArtboardMm::new(fig_h_val),
            slots,
        })
    }

    /// Reads `req.file_path` headlessly first, places & embeds it in Illustrator with `__FIGMEND_V1__`
    /// provenance, and returns effective scaled font/stroke sizes + Option A/B recommendation in one call.
    pub async fn place_panel(
        &self,
        req: PlacePanelRequest,
    ) -> Result<PlacePanelOutcome, CoreError> {
        let pre_model = self.headless_backend.inspect_file(&req.file_path)?;
        let src_w = pre_model
            .artboards
            .first()
            .map_or(req.slot_bounds_mm.width().value(), |a| a.width_mm().value())
            .max(1e-3);
        let src_h = pre_model
            .artboards
            .first()
            .map_or(req.slot_bounds_mm.height().value(), |a| {
                a.height_mm().value()
            })
            .max(1e-3);
        let sx = req.slot_bounds_mm.width().value() / src_w;
        let sy = req.slot_bounds_mm.height().value() / src_h;
        let s_min = sx.min(sy);
        let s_max = sx.max(sy);

        let min_eff_font = pre_model
            .active_texts(None)
            .map(|t| EffectivePt::new(t.effective_size.value() * s_min))
            .reduce(EffectivePt::min);
        let min_eff_stroke = pre_model
            .active_strokes(None)
            .map(|s| EffectivePt::new(s.effective_width.value() * s_min))
            .reduce(EffectivePt::min);

        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(&req.handle)?;
        let slot_pt = rect_mm_to_illustrator_pt(req.slot_bounds_mm);
        let op = AiBatchOp::PlacePanel {
            file_path: req.file_path.display().to_string(),
            slot_rect_pt: slot_pt,
            layer_name: None,
            embed: true,
            assign_id: Some(req.panel_id.clone()),
            source_file: Some(req.file_path.display().to_string()),
            script: req.script_path.clone(),
        };
        let _ = self
            .illustrator_bridge
            .apply_batch(ApplyBatchRequest::new(vec![op]))?;

        let fresh = self.illustrator_bridge.dump(true)?;
        let updated_model = dump_to_figure_model(&fresh)?;
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&req.handle)
        {
            entry.model = updated_model;
            entry.cached_previews.clear();
        }

        let min_target_pt = req
            .profile_id
            .as_deref()
            .and_then(|pid| self.get_profile(pid, None).ok())
            .map_or(5.0, |p| p.fonts.min_size_pt.value());
        let aniso = if s_min > 0.0 { s_max / s_min } else { 1.0 };
        let growth = min_eff_font.map_or(1.0, |f| min_target_pt / f.value().max(0.1));

        let (recommendation, recommendation_reason) = if aniso > 1.02 {
            (
                PanelActionChoice::OptionAReexport,
                format!("Slot fit aspect ratio ({aniso:.3}) is non-uniform"),
            )
        } else if growth > 1.30 {
            (
                PanelActionChoice::OptionAReexport,
                format!(
                    "Placed text shrank to {:.2} pt (requires {:.0}% growth > 30%)",
                    min_eff_font.map_or(0.0, EffectivePt::value),
                    (growth - 1.0) * 100.0
                ),
            )
        } else {
            (
                PanelActionChoice::OptionBNormalize,
                "Placed panel scales cleanly within Option B normalization bounds".to_owned(),
            )
        };

        Ok(PlacePanelOutcome {
            panel_id: req.panel_id,
            min_effective_font_pt: min_eff_font,
            min_effective_stroke_pt: min_eff_stroke,
            recommendation,
            recommendation_reason,
        })
    }

    /// Inspects panel font ranges by role, strokes, PPI, and annotations, optionally updating
    /// provenance and atomically emitting a `.mplstyle`, `ggplot2`, or `Prism` style file.
    pub fn panel_inspect(
        &self,
        req: PanelInspectRequest,
    ) -> Result<PanelInspectOutcome, CoreError> {
        let profile = self.get_profile(&req.profile_id, req.variant.as_deref())?;
        let model = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get_mut(&req.handle)
                .ok_or_else(|| CoreError::UnknownHandle(req.handle.0.clone()))?;

            if req.set_source_file.is_some() || req.set_script.is_some() {
                for p in &mut entry.model.panels {
                    let matches_req = req.panel_id.as_deref().is_none_or(|id| {
                        id == p.id
                            || p.label
                                .as_deref()
                                .is_some_and(|lbl| lbl.eq_ignore_ascii_case(id))
                    });
                    if matches_req {
                        let prov = p.provenance.get_or_insert_with(PanelProvenance::default);
                        if let Some(sf) = &req.set_source_file {
                            prov.source_file = Some(sf.clone());
                        }
                        if let Some(sc) = &req.set_script {
                            prov.script = Some(sc.clone());
                        }
                    }
                }
            }
            entry.model.clone()
        };

        let report = check_compliance(
            &model,
            &profile,
            &CheckOptions {
                column: ColumnSpec::Auto,
                artboard_scope: req
                    .artboard_index
                    .map_or(ArtboardScope::All, ArtboardScope::Index),
                reference_date: self.config.reference_date.clone(),
            },
        );
        let plan = build_fix_plan(&model, &report, &profile, &PlanOptions::default());

        let mut out_panels = Vec::new();
        for panel in &model.panels {
            if req
                .artboard_index
                .is_some_and(|idx| idx != panel.artboard_index)
            {
                continue;
            }
            if let Some(pid) = req.panel_id.as_deref()
                && pid != panel.id
                && !panel
                    .label
                    .as_deref()
                    .is_some_and(|lbl| lbl.eq_ignore_ascii_case(pid))
            {
                continue;
            }

            let mut by_role: BTreeMap<String, (f64, f64)> = BTreeMap::new();
            for t in model.active_texts(Some(panel.artboard_index)) {
                if t.panel_id.as_deref() == Some(panel.id.as_str()) {
                    let key = format!("{:?}", t.role);
                    let v = t.effective_size.value();
                    by_role
                        .entry(key)
                        .and_modify(|(lo, hi)| {
                            *lo = lo.min(v);
                            *hi = hi.max(v);
                        })
                        .or_insert((v, v));
                }
            }

            let thinnest_stroke_pt = model
                .active_strokes(Some(panel.artboard_index))
                .filter(|s| s.panel_id.as_deref() == Some(panel.id.as_str()) && !s.is_clipping_mask)
                .map(|s| s.effective_width.value())
                .reduce(f64::min);

            let min_raster_ppi = model
                .active_rasters(Some(panel.artboard_index))
                .filter(|r| r.panel_id.as_deref() == Some(panel.id.as_str()))
                .map(|r| r.effective_ppi.value())
                .reduce(f64::min);

            let summary = plan
                .panel_summaries
                .iter()
                .find(|s| s.panel_id == panel.id && s.artboard_index == panel.artboard_index);
            let (recommendation, reason) = summary.map_or(
                (
                    PanelActionChoice::OptionBNormalize,
                    "Panel meets baseline thresholds".to_owned(),
                ),
                |s| (s.recommended, s.reason.clone()),
            );

            let tool = req.reexport_tool.unwrap_or(ReexportTool::Matplotlib);
            let spec = match tool {
                ReexportTool::Matplotlib => generate_mplstyle(&panel.id, panel.bounds, &profile),
                ReexportTool::Ggplot2 => generate_ggplot2_spec(
                    &panel.id,
                    panel.bounds,
                    &profile,
                    &format!("panel_{}.pdf", panel.id),
                ),
                ReexportTool::Prism => generate_prism_spec(&panel.id, panel.bounds, &profile),
            };

            let written_style_path = if let Some(dest) = &req.write_style_path {
                write_style_file_atomic(dest, &spec.style_content)?;
                Some(dest.clone())
            } else {
                None
            };

            out_panels.push(SinglePanelInspection {
                panel_id: panel.id.clone(),
                artboard_index: panel.artboard_index,
                bounds_mm: panel.bounds,
                font_range_by_role_pt: by_role,
                thinnest_stroke_pt,
                min_raster_ppi,
                annotation_count: panel.annotation_ids.len(),
                recommendation,
                reason,
                provenance: panel.provenance.clone(),
                reexport_spec: Some(spec),
                written_style_path,
            });
        }

        Ok(PanelInspectOutcome { panels: out_panels })
    }

    /// Closed-loop Option A (`replace_panel`): checkpoints state, aligns to old panel's inner axes
    /// box where available, transfers `is_annotation` items, and refreshes the model.
    pub async fn replace_panel(
        &self,
        handle: &FigureHandle,
        panel_id: &str,
        new_file: &Path,
    ) -> Result<ReplacePanelOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;
        let model = self.clone_session_model(handle)?;
        let panel = model
            .panels
            .iter()
            .find(|p| p.id == panel_id)
            .ok_or_else(|| {
                CoreError::Validation(format!("panel '{panel_id}' not found on handle '{handle}'"))
            })?
            .clone();

        let cp =
            self.force_structural_checkpoint(handle, &model, format!("replace_panel({panel_id})"))?;

        let align_mm = panel.inner_axes_bounds.unwrap_or(panel.bounds);
        let align_pt = rect_mm_to_illustrator_pt(align_mm);
        let script = panel.provenance.as_ref().and_then(|pr| pr.script.clone());

        let op = AiBatchOp::ReplacePanel {
            panel_id: panel_id.to_owned(),
            new_file_path: new_file.display().to_string(),
            align_rect_pt: Some(align_pt),
            annotation_ids: panel.annotation_ids.clone(),
            embed: true,
            script,
        };
        let _ = self
            .illustrator_bridge
            .apply_batch(ApplyBatchRequest::new(vec![op]))?;

        let fresh = self.illustrator_bridge.dump(true)?;
        let mut post_model = dump_to_figure_model(&fresh)?;
        let new_bounds = post_model
            .panels
            .iter()
            .find(|p| p.id == panel_id)
            .map_or(panel.bounds, |p| p.inner_axes_bounds.unwrap_or(p.bounds));
        let shift_mm = align_mm.max_corner_delta(&new_bounds).value();
        let shift_warning = (shift_mm > 0.5).then(|| {
            format!(
                "Replaced panel '{panel_id}' shifted by {shift_mm:.2} mm (> 0.5 mm); visually verify transferred annotations"
            )
        });

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.get_mut(handle) {
            // Preserve previously recorded Option B fixes onto the newly placed replacement panel
            if let Some(saved_fixes) = entry.panel_recorded_fixes.get(panel_id).cloned()
                && let Some(p) = post_model.panels.iter_mut().find(|p| p.id == panel_id)
                && p.recorded_fixes.is_empty()
            {
                p.recorded_fixes = saved_fixes;
            }
            entry.model = post_model;
            entry.cached_previews.clear();
            if let Some(cp_entry) = cp {
                entry.undo_stack.push(cp_entry);
            }
        }

        Ok(ReplacePanelOutcome {
            panel_id: panel_id.to_owned(),
            transferred_annotations: panel.annotation_ids,
            alignment_shift_mm: shift_mm,
            shift_warning,
        })
    }

    /// Option B in one batch (`normalize_panel`): strips redundant opaque white background rects,
    /// consolidates collinear split text runs, transcodes `Symbol` glyphs, sets fonts/sizes, and raises thin lines.
    ///
    /// When `reapply` is `true`, looks up the panel's previously recorded Option B fix stages
    /// (from `Panel::recorded_fixes`, `NotePayload::recorded_fixes`, or session history across `replace_panel`)
    /// and reapplies only those recorded stages onto the panel's current artwork.
    pub async fn normalize_panel(
        &self,
        handle: &FigureHandle,
        panel_id: &str,
        profile_id: &str,
        reapply: bool,
    ) -> Result<AiBatchOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;
        let (mut model, prior_fixes) = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
            let from_session = entry.panel_recorded_fixes.get(panel_id).cloned();
            (entry.model.clone(), from_session)
        };

        let panel_idx = model
            .panels
            .iter()
            .position(|p| p.id == panel_id)
            .ok_or_else(|| CoreError::Validation(format!("panel '{panel_id}' not found")))?;
        let panel_ab = model.panels[panel_idx].artboard_index;

        // Discover any prior recorded Option B fixes from the panel, its items' NotePayloads, or session map
        let existing_fixes: Vec<String> = if !model.panels[panel_idx].recorded_fixes.is_empty() {
            model.panels[panel_idx].recorded_fixes.clone()
        } else if let Some(saved) = prior_fixes {
            saved
        } else {
            model
                .texts
                .iter()
                .filter(|t| t.panel_id.as_deref() == Some(panel_id))
                .find_map(|t| {
                    t.note
                        .as_ref()
                        .filter(|n| !n.recorded_fixes.is_empty())
                        .map(|n| n.recorded_fixes.clone())
                })
                .unwrap_or_default()
        };

        if reapply && existing_fixes.is_empty() {
            return Err(CoreError::Validation(format!(
                "cannot reapply `normalize_panel` on panel '{panel_id}': no prior Option B fixes are recorded for this panel"
            )));
        }

        let effective_profile_id = if reapply {
            existing_fixes
                .iter()
                .find_map(|tag| tag.strip_prefix("profile:"))
                .unwrap_or(profile_id)
                .to_owned()
        } else {
            profile_id.to_owned()
        };
        let profile = self.get_profile(&effective_profile_id, None)?;

        let allow_stage =
            |stage: &str| -> bool { !reapply || existing_fixes.iter().any(|f| f == stage) };

        let mut ops: Vec<BackendOp> = Vec::new();
        let mut recorded_stages: BTreeSet<String> = BTreeSet::new();
        recorded_stages.insert(format!("profile:{effective_profile_id}"));

        // 1. Strip redundant background rectangles inside this panel
        if allow_stage("strip_bg_rects") {
            for s in model.active_strokes(Some(panel_ab)) {
                if s.panel_id.as_deref() == Some(panel_id)
                    && s.is_background_rect
                    && let Some(id) = &s.id
                {
                    ops.push(BackendOp::DeleteItem {
                        target: OpTarget::Id(id.clone()),
                    });
                    recorded_stages.insert("strip_bg_rects".to_owned());
                }
            }
        }

        // 2. Consolidate collinear same-baseline, same-font split text fragments inside this panel
        let mut absorbed_merge_ids: BTreeSet<String> = BTreeSet::new();
        if allow_stage("consolidate_text") {
            absorbed_merge_ids = find_panel_collinear_absorbed_ids(&model, panel_ab, panel_id);
            if !absorbed_merge_ids.is_empty() {
                ops.push(BackendOp::ConsolidateText {
                    artboard_index: panel_ab,
                });
                recorded_stages.insert("consolidate_text".to_owned());
            }
        }

        // 3. Plan typography + Symbol transcoding + micro-typography + stroke fixes scoped to this panel
        let check_opts = CheckOptions {
            column: ColumnSpec::Auto,
            artboard_scope: ArtboardScope::Index(panel_ab),
            reference_date: self.config.reference_date.clone(),
        };
        let pre_report = check_compliance(&model, &profile, &check_opts);
        let plan = build_fix_plan(
            &model,
            &pre_report,
            &profile,
            &PlanOptions {
                column: ColumnSpec::Auto,
                artboard_scope: ArtboardScope::Index(panel_ab),
                ..PlanOptions::default()
            },
        );
        // The plan's sizes are what should print once the whole figure has been reduced to
        // column width. This tool changes one panel and does not resize the figure, so each
        // size is divided by that reduction: text set to 7 pt here would print at 6 pt after an
        // 85% reduction, and (as the first live run showed) fail the minimum it was meant to meet.
        let print_scale = model
            .artboards
            .iter()
            .find(|a| a.index == panel_ab)
            .map_or(1.0, |ab| {
                figmend_rules::print_scale_for_artboard(
                    &model,
                    panel_ab,
                    ab.rect,
                    &profile,
                    ColumnSpec::Auto,
                )
            })
            .clamp(0.05, 1.0);
        for op in plan.ops {
            if !op_belongs_to_panel(&op, &model, panel_id) {
                continue;
            }
            if op_targets_absorbed_id(&op, &absorbed_merge_ids) {
                continue;
            }
            let op = match op {
                BackendOp::SetFonts {
                    target,
                    font_family,
                    size,
                    transcoded_text,
                } => BackendOp::SetFonts {
                    target,
                    font_family,
                    size: size.map(|s| EffectivePt::new(s.value() / print_scale)),
                    transcoded_text,
                },
                BackendOp::EnforceMinStroke { target, min_width } => BackendOp::EnforceMinStroke {
                    target,
                    min_width: EffectivePt::new(min_width.value() / print_scale),
                },
                other => other,
            };
            let stage_tag = match &op {
                BackendOp::SetFonts { .. } => "set_fonts",
                BackendOp::FixMicroTypography { .. } => "fix_micro_typography",
                BackendOp::EnforceMinStroke { .. } => "enforce_min_stroke",
                _ => "other_panel_fix",
            };
            if allow_stage(stage_tag) {
                recorded_stages.insert(stage_tag.to_owned());
                ops.push(op);
            }
        }

        let cp = self.maybe_checkpoint_before_structural(handle, &ops, &model)?;
        let applied = self
            .illustrator_bridge
            .execute_backend_ops(&ops, &mut model)
            .map_err(Self::explain_partial_batch)?;
        self.resync_model_from_illustrator(&mut model);

        // Persist recorded fixes onto panel's Illustrator `item.note` via `BatchOp::SetNote`,
        // in-memory `FigureModel`, and session history so `reapply = true` works across refreshes/reopens.
        let final_fixes: Vec<String> = if reapply {
            existing_fixes
        } else {
            recorded_stages.into_iter().collect()
        };
        let wire_note = figmend_ai::NotePayload {
            id: Some(panel_id.to_owned()),
            recorded_fixes: final_fixes.clone(),
            ..figmend_ai::NotePayload::default()
        };
        let _ = self
            .illustrator_bridge
            .apply_batch(ApplyBatchRequest::new(vec![AiBatchOp::SetNote {
                target_id: panel_id.to_owned(),
                note_payload: wire_note,
            }]))?;
        persist_panel_recorded_fixes_in_model(&mut model, panel_id, &final_fixes);

        let post_report = check_compliance(&model, &profile, &check_opts);

        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = store.get_mut(handle) {
            entry
                .panel_recorded_fixes
                .insert(panel_id.to_owned(), final_fixes);
            entry.model = model;
            entry.cached_previews.clear();
            entry.last_compliance = Some(post_report.clone());
            if let Some(cp_entry) = cp {
                entry.undo_stack.push(cp_entry);
            } else {
                entry.undo_stack.push(UndoEntry::PropertyBatch {
                    description: format!("normalize_panel({panel_id}, reapply={reapply})"),
                    undo_plan: applied.undo_plan,
                });
            }
        }

        Ok(AiBatchOutcome {
            dry_run: false,
            mutated: applied.apply_result.mutated,
            applied_ops_count: applied.apply_result.applied_count,
            compliance_after: Some(post_report),
            warnings: applied.warnings,
        })
    }

    /// Imports a cleaned SVG into Illustrator at `target_bounds_mm` (`ai_place_svg`).
    pub async fn ai_place_svg(
        &self,
        handle: &FigureHandle,
        svg_path: &Path,
        target_bounds_mm: ArtboardRect,
        assign_id: Option<String>,
    ) -> Result<AiBatchOutcome, CoreError> {
        let _lock = IllustratorLock::acquire().await;
        self.ensure_attached(handle)?;
        let rect_pt = rect_mm_to_illustrator_pt(target_bounds_mm);
        let op = AiBatchOp::PlaceSvg {
            svg_path: svg_path.display().to_string(),
            target_rect_pt: rect_pt,
            layer_name: None,
            assign_id,
        };
        let res = self
            .illustrator_bridge
            .apply_batch(ApplyBatchRequest::new(vec![op]))?;
        let fresh = self.illustrator_bridge.dump(true)?;
        let updated = dump_to_figure_model(&fresh)?;
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(handle)
        {
            entry.model = updated;
            entry.cached_previews.clear();
        }
        Ok(AiBatchOutcome {
            dry_run: false,
            mutated: res.mutated,
            applied_ops_count: res.applied_count,
            compliance_after: None,
            warnings: Vec::new(),
        })
    }

    // =========================================================================
    // Gated Raster-to-Vector Workflows
    // =========================================================================

    pub fn classify_rasters(
        &self,
        handle: &FigureHandle,
        artboard_index: Option<usize>,
        profile_id: Option<&str>,
        rgba_lookup: Option<RasterRgbaLookup<'_>>,
    ) -> Result<Vec<RasterClassificationEntry>, CoreError> {
        let profile_opt = match profile_id {
            Some(pid) => Some(self.get_profile(pid, None)?),
            None => None,
        };
        let model = self.clone_session_model(handle)?;
        let mut out = Vec::new();

        for r in model.active_rasters(artboard_index) {
            let (suggested_class, rationale) = if let Some(provider) = rgba_lookup
                && let Some((w, h, buf)) = provider(r)
            {
                suggest_raster_class_from_rgba(w, h, &buf)
            } else {
                (
                    r.class,
                    "Existing model classification (conservative DataImage default when uninspected)".to_owned(),
                )
            };

            let req_dpi = profile_opt
                .as_ref()
                .map(|p| p.raster.min_dpi_for(suggested_class.dpi_category()));
            let passes = req_dpi.map(|min_d| r.effective_ppi.value() + 0.5 >= min_d.value());

            out.push(RasterClassificationEntry {
                raster_id: r.id.clone(),
                artboard_index: r.placement.artboard_index(),
                panel_id: r.panel_id.clone(),
                current_class: r.class,
                suggested_class,
                class_confirmed: r.class_confirmed,
                may_trace_after_confirm: suggested_class.is_trace_candidate(),
                effective_ppi: r.effective_ppi,
                required_min_dpi: req_dpi,
                passes_dpi_rule: passes,
                rationale,
            });
        }
        Ok(out)
    }

    /// Records explicit user confirmation of a raster's class (`confirm_class`), required before `trace_image`.
    pub fn confirm_raster_class(
        &self,
        handle: &FigureHandle,
        raster_id: &str,
        class: RasterClass,
    ) -> Result<RasterItem, CoreError> {
        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = store
            .get_mut(handle)
            .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
        let raster = entry
            .model
            .rasters
            .iter_mut()
            .find(|r| r.id.as_deref() == Some(raster_id))
            .ok_or_else(|| CoreError::Validation(format!("raster '{raster_id}' not found")))?;
        raster.class = class;
        raster.class_confirmed = true;
        let note = raster
            .note
            .get_or_insert_with(|| NotePayload::new(raster_id));
        note.confirmed_raster_class = Some(class);
        Ok(raster.clone())
    }

    /// Traces one confirmed `LineArt` raster image after enforcing all research-integrity gates.
    pub fn trace_raster_image(
        &self,
        handle: &FigureHandle,
        raster_id: &str,
        rgba: &[u8],
        opts: &TraceImageOptions,
    ) -> Result<TraceImageOutcome, CoreError> {
        let item = {
            let mut store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = store
                .get(handle)
                .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
            entry
                .model
                .rasters
                .iter()
                .find(|r| r.id.as_deref() == Some(raster_id))
                .cloned()
                .ok_or_else(|| CoreError::Validation(format!("raster '{raster_id}' not found")))?
        };
        let opts_clone = opts.clone();
        let rgba_vec = rgba.to_vec();
        self.cpu_pool
            .run_sync_isolated(move |_| execute_gated_raster_trace(&item, &rgba_vec, &opts_clone))
    }

    // =========================================================================
    // Internal Helpers
    // =========================================================================

    /// Turns a failure that happened while a batch was being applied into an error that says
    /// what state the document is in.
    ///
    /// A preflight failure means nothing was changed and is passed through. Any other failure
    /// happened part-way through the batch: the bridge has no rollback, so the operations
    /// before the failing one stay applied. Saying so matters more than the raw script error.
    fn explain_partial_batch(err: figmend_ai::BridgeError) -> CoreError {
        match err {
            figmend_ai::BridgeError::PreflightFailed { .. }
            | figmend_ai::BridgeError::IllustratorUnavailable { .. } => CoreError::Bridge(err),
            other => CoreError::Validation(format!(
                "{other}. The batch stopped part-way: operations before the failing one were applied and are not rolled back. \
                 Use Edit > Undo in Illustrator to revert them, then call `ai_refresh` so the handle matches the document again."
            )),
        }
    }

    /// Replaces `model` with a fresh dump of the document after a batch has been applied.
    ///
    /// The in-place update predicts what the batch did, and the first live run showed it gets
    /// that wrong (it reported 40 remaining failures where Illustrator had 3, because resized
    /// type was not rescaled in the prediction). The document itself is the only reliable
    /// source, so it is read back; if the read fails the predicted model is kept.
    fn resync_model_from_illustrator(&self, model: &mut FigureModel) {
        if let Ok(dump) = self.illustrator_bridge.dump(true)
            && let Ok(fresh) = dump_to_figure_model(&dump)
        {
            *model = fresh;
        }
    }

    fn ensure_attached(&self, handle: &FigureHandle) -> Result<(), CoreError> {
        let store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = store
            .get_peek(handle)
            .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?;
        if !entry.attached_live_illustrator {
            return Err(CoreError::NotAttachedToIllustrator(handle.0.clone()));
        }
        // Every Illustrator tool comes through here while holding the Illustrator lock, so
        // this is where the following batches are tied to this handle's document.
        self.illustrator_bridge
            .pin_expected_document(entry.path.as_deref());
        Ok(())
    }

    /// A copy of the figure model behind `handle` (panels, text, images, strokes).
    pub fn figure_model(&self, handle: &FigureHandle) -> Result<FigureModel, CoreError> {
        self.clone_session_model(handle)
    }

    fn clone_session_model(&self, handle: &FigureHandle) -> Result<FigureModel, CoreError> {
        let mut store = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(store
            .get(handle)
            .ok_or_else(|| CoreError::UnknownHandle(handle.0.clone()))?
            .model
            .clone())
    }

    fn load_source_ref(
        &self,
        src: &FigureSourceRef,
    ) -> Result<(FigureModel, Option<PathBuf>), CoreError> {
        match src {
            FigureSourceRef::Handle(h) => {
                let mut store = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = store
                    .get(h)
                    .ok_or_else(|| CoreError::UnknownHandle(h.0.clone()))?;
                Ok((entry.model.clone(), entry.path.clone()))
            }
            FigureSourceRef::Path(p) => {
                let path_buf = p.clone();
                let backend = Arc::clone(&self.headless_backend);
                let model = self
                    .cpu_pool
                    .run_sync_isolated(move |_| Ok(backend.inspect_file(&path_buf)?))?;
                Ok((model, Some(p.clone())))
            }
        }
    }

    fn maybe_checkpoint_before_structural(
        &self,
        handle: &FigureHandle,
        ops: &[BackendOp],
        pre_model: &FigureModel,
    ) -> Result<Option<UndoEntry>, CoreError> {
        let is_structural = ops.iter().any(|op| {
            matches!(
                op,
                BackendOp::ConsolidateText { .. } | BackendOp::DeleteItem { .. }
            )
        });
        if !is_structural {
            return Ok(None);
        }
        self.force_structural_checkpoint(handle, pre_model, "structural_batch".to_owned())
    }

    fn force_structural_checkpoint(
        &self,
        handle: &FigureHandle,
        pre_model: &FigureModel,
        description: String,
    ) -> Result<Option<UndoEntry>, CoreError> {
        let (path_opt, seq) = {
            let store = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = store.get_peek(handle) else {
                return Ok(None);
            };
            (entry.path.clone(), entry.undo_stack.len() + 1)
        };
        let cp_path = if let Some(p) = &path_opt
            && p.is_file()
        {
            create_structural_checkpoint(p, self.checkpoint_dir.path(), seq)?
        } else {
            self.checkpoint_dir
                .path()
                .join(format!("mem_checkpoint_{seq:04}.ai"))
        };
        Ok(Some(UndoEntry::CheckpointRestore {
            description,
            checkpoint_path: cp_path,
            pre_model: pre_model.clone(),
        }))
    }
}

struct AiExportOpHelper;
impl AiExportOpHelper {
    fn make_export_op(
        format: AiExportFormat,
        output_path: &Path,
        artboard_index: Option<usize>,
        dpi: f64,
    ) -> AiBatchOp {
        let _ = TextConsolidationGroup {
            primary_id: String::new(),
            merge_ids: Vec::new(),
            merged_contents: String::new(),
            position_pt: None,
        };
        let _ = AiPanelLabelSpec {
            existing_id: None,
            id: None,
            text: String::new(),
            x_pt: 0.0,
            y_pt: 0.0,
            font_name: String::new(),
            size_pt: 8.0,
            color_rgb: None,
        };
        AiBatchOp::Export {
            format,
            output_path: output_path.display().to_string(),
            artboard_index,
            dpi: Some(dpi),
            transparent: false,
            preserve_editability: format == AiExportFormat::Pdf || format == AiExportFormat::Ai,
        }
    }
}

fn build_open_summary(
    handle: &FigureHandle,
    model: &FigureModel,
    attached_live: bool,
    path: Option<&Path>,
    backup: Option<&Path>,
) -> OpenFigureSummary {
    let artboards = model
        .artboards
        .iter()
        .map(|ab| ArtboardSummaryItem {
            index: ab.index,
            name: ab.name.clone(),
            width_mm: ab.width_mm(),
            height_mm: ab.height_mm(),
            text_count: model.active_texts(Some(ab.index)).count(),
            stroke_count: model.active_strokes(Some(ab.index)).count(),
            raster_count: model.active_rasters(Some(ab.index)).count(),
            panel_count: model
                .panels
                .iter()
                .filter(|p| p.artboard_index == ab.index)
                .count(),
        })
        .collect();

    OpenFigureSummary {
        handle: handle.clone(),
        source: model.source,
        attached_live_illustrator: attached_live,
        path: path.map(|p| p.display().to_string()),
        backup_path: backup.map(|p| p.display().to_string()),
        artboards,
        raster_effects_dpi: model.raster_effects_dpi,
        document_color_mode: model.document_color_mode,
    }
}

fn rect_mm_to_illustrator_pt(r: ArtboardRect) -> [f64; 4] {
    let _ = MM_PER_PT;
    [
        r.left.value() * PT_PER_MM,
        -r.top.value() * PT_PER_MM,
        r.right.value() * PT_PER_MM,
        -r.bottom.value() * PT_PER_MM,
    ]
}

fn provenance_sidecar_path(output_path: &Path) -> PathBuf {
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = output_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("export");
    parent.join(format!("{stem}.provenance.json"))
}

fn filter_ops_by_rule_subset(ops: &[BackendOp], only: Option<&[RuleId]>) -> Vec<BackendOp> {
    let Some(subset) = only else {
        return ops.to_vec();
    };
    ops.iter()
        .filter(|op| match op {
            BackendOp::ResizeToWidth { .. } => subset.contains(&RuleId::ArtboardWidth),
            BackendOp::SetRasterEffectsDpi { .. } => {
                subset.contains(&RuleId::RasterEffectsDpiTooLow)
            }
            BackendOp::SetFonts { .. } => {
                subset.contains(&RuleId::DisallowedFont)
                    || subset.contains(&RuleId::LegacySymbolEncoding)
                    || subset.contains(&RuleId::FontSizeOutOfRange)
            }
            BackendOp::FixMicroTypography { .. } => {
                subset.contains(&RuleId::AsciiMinusSign)
                    || subset.contains(&RuleId::PanelLabelStyle)
            }
            BackendOp::EnforceMinStroke { .. } => subset.contains(&RuleId::StrokeTooThin),
            BackendOp::AddPanelLabels { .. } => subset.contains(&RuleId::PanelLabelSequence),
            BackendOp::RemapColors { .. } => subset.contains(&RuleId::ColorblindUnsafePalette),
            _ => true,
        })
        .cloned()
        .collect()
}

fn op_belongs_to_panel(op: &BackendOp, model: &FigureModel, panel_id: &str) -> bool {
    let target_id = match op {
        BackendOp::SetFonts {
            target: OpTarget::Id(id),
            ..
        }
        | BackendOp::EnforceMinStroke {
            target: OpTarget::Id(id),
            ..
        }
        | BackendOp::FixMicroTypography {
            target: OpTarget::Id(id),
            ..
        }
        | BackendOp::EditText {
            target: OpTarget::Id(id),
            ..
        }
        | BackendOp::DeleteItem {
            target: OpTarget::Id(id),
        } => id.as_str(),
        _ => return false,
    };

    model
        .texts
        .iter()
        .any(|t| t.id.as_deref() == Some(target_id) && t.panel_id.as_deref() == Some(panel_id))
        || model
            .strokes
            .iter()
            .any(|s| s.id.as_deref() == Some(target_id) && s.panel_id.as_deref() == Some(panel_id))
}

fn op_targets_absorbed_id(op: &BackendOp, absorbed_ids: &BTreeSet<String>) -> bool {
    match op {
        BackendOp::SetFonts {
            target: OpTarget::Id(id),
            ..
        }
        | BackendOp::FixMicroTypography {
            target: OpTarget::Id(id),
            ..
        }
        | BackendOp::EditText {
            target: OpTarget::Id(id),
            ..
        } => absorbed_ids.contains(id),
        _ => false,
    }
}

/// Detects collinear split text runs inside `panel_id` matching `figmend-ai`'s consolidation criteria
/// and returns the set of secondary `merge_ids` that will be absorbed into their primary run.
fn find_panel_collinear_absorbed_ids(
    model: &FigureModel,
    artboard_index: usize,
    panel_id: &str,
) -> BTreeSet<String> {
    let mut candidates: Vec<&figmend_model::TextRun> = model
        .texts
        .iter()
        .filter(|t| {
            t.placement.artboard_index() == Some(artboard_index)
                && t.panel_id.as_deref() == Some(panel_id)
                && t.id.is_some()
                && !matches!(
                    t.role,
                    figmend_model::TextRole::TickLabel | figmend_model::TextRole::PanelLabel
                )
        })
        .collect();

    candidates.sort_by(|a, b| {
        a.bounds
            .top
            .value()
            .partial_cmp(&b.bounds.top.value())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.bounds
                    .left
                    .value()
                    .partial_cmp(&b.bounds.left.value())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut absorbed = BTreeSet::new();
    let mut used = vec![false; candidates.len()];
    for i in 0..candidates.len() {
        if used[i] {
            continue;
        }
        let first = candidates[i];
        let mut cur_right = first.bounds.right.value();
        for j in (i + 1)..candidates.len() {
            if used[j] {
                continue;
            }
            let next = candidates[j];
            if next.id == first.id {
                continue;
            }
            let same_baseline = (next.bounds.top.value() - first.bounds.top.value()).abs() <= 0.35;
            let same_font = next.font_family == first.font_family
                && (next.effective_size.value() - first.effective_size.value()).abs() <= 0.2;
            let gap_mm = next.bounds.left.value() - cur_right;
            if same_baseline
                && same_font
                && (-0.3..=1.5).contains(&gap_mm)
                && let Some(nid) = &next.id
            {
                used[j] = true;
                absorbed.insert(nid.clone());
                cur_right = next.bounds.right.value();
            }
        }
    }
    absorbed
}

fn persist_panel_recorded_fixes_in_model(
    model: &mut FigureModel,
    panel_id: &str,
    fixes: &[String],
) {
    if let Some(panel) = model.panels.iter_mut().find(|p| p.id == panel_id) {
        panel.recorded_fixes = fixes.to_vec();
    }
    for t in &mut model.texts {
        if t.panel_id.as_deref() == Some(panel_id)
            && let Some(id) = t.id.clone()
        {
            let note = t.note.get_or_insert_with(|| NotePayload::new(id));
            note.recorded_fixes = fixes.to_vec();
        }
    }
    for s in &mut model.strokes {
        if s.panel_id.as_deref() == Some(panel_id)
            && let Some(id) = s.id.clone()
        {
            let note = s.note.get_or_insert_with(|| NotePayload::new(id));
            note.recorded_fixes = fixes.to_vec();
        }
    }
}

fn scan_raw_bytes_for_unsupported_draft_features(bytes: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    if bytes
        .windows(b"/ShadingType 6".len())
        .any(|w| w == b"/ShadingType 6")
        || bytes
            .windows(b"/ShadingType 7".len())
            .any(|w| w == b"/ShadingType 7")
        || bytes
            .windows(b"AI10_GradientMesh".len())
            .any(|w| w == b"AI10_GradientMesh")
    {
        found.push("gradient_mesh".to_owned());
    }
    if bytes
        .windows(b"LiveEffect".len())
        .any(|w| w == b"LiveEffect")
    {
        found.push("live_effect".to_owned());
    }
    found
}
