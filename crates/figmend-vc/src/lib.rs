//! `figmend-vc`: Resilient dual-mode VectorCraft adapter + pure-Rust `figmend-pdf` fallback.
//!
//! Provides:
//! - [`InProcessVcBackend`]: Direct in-memory VectorCraft execution when compiled with
//!   `--features in-process-vc` (`storytold/vectorcraft` rev `409d821751b9504d780b849b79a31233a07a22ce`,
//!   `default-features = false`, zero `egui`/`winit` GUI dependencies), or zero-IPC in-process
//!   pure-Rust PDF/`.ai` inspection & `hayro` rendering in default builds.
//! - [`SubprocessVcBackend`]: Drives `vectorcraft-cli --safe-mode mcp --headless` over
//!   newline-delimited MCP JSON-RPC 2.0 (`command_batch` / `command.batch`), seamlessly delegating
//!   to `figmend-pdf` when `vectorcraft-cli` is not installed or when inspecting/rendering
//!   PDF-compatible `.ai` and `.pdf` files.
//! - [`ResilientVcAdapter`]: Automatic router trying `InProcessVcBackend` (when native VC is linked)
//!   -> `SubprocessVcBackend` (`vectorcraft-cli`) -> pure-Rust `figmend-pdf` fallback, plus
//!   [`probe_vc_environment`] for `figmend doctor`.
//! - [`spike_report`]: Exact Phase 0 empirical benchmark & dependency audit findings.

#![deny(clippy::print_stdout)]

pub mod headless_impl;
pub mod in_process;
pub mod spike_report;
pub mod subprocess;
pub mod types;
pub mod vc_plan;

use std::path::Path;

use figmend_pdf::{
    PdfRenderOptions, RasterExportReport, RenderedPage, TiffExportOptions, probe_ghostscript,
};

pub use in_process::InProcessVcBackend;
pub use spike_report::{
    CRAFT_LIBS_HEAD_REV, CRAFT_LIBS_PRIMARY_REV, Phase0SpikeReport, REQUIRED_WORKSPACE_PATCH_TOML,
    VECTORCRAFT_HEADLESS_CRATES, VECTORCRAFT_PINNED_REV, VECTORCRAFT_PINNED_VERSION,
    phase0_spike_report,
};
pub use subprocess::{
    MAX_RPC_LINE_BYTES, McpSubprocessSession, SubprocessVcBackend, VC_MCP_PROTOCOL_VERSION,
    VcCliCommandSpec, WarmVcDaemon, discover_vectorcraft_cli, run_batch_over_duplex,
};
pub use types::{
    VcArtboardSummary, VcBatchRequest, VcBatchResult, VcCommandStep, VcDoctorReport, VcError,
    VcExecutionEngine, VcFixOp, VcHeadlessDriver, VcInspectionResult,
};
pub use vc_plan::{VcPlanTranslation, fix_with_vectorcraft, translate_plan};

/// Resilient dual-mode adapter combining [`InProcessVcBackend`] and [`SubprocessVcBackend`]
/// with automatic pure-Rust `figmend-pdf` delegation.
pub struct ResilientVcAdapter {
    pub in_process: InProcessVcBackend,
    pub subprocess: SubprocessVcBackend,
}

impl Default for ResilientVcAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ResilientVcAdapter {
    pub fn new() -> Self {
        Self {
            in_process: InProcessVcBackend::new(),
            subprocess: SubprocessVcBackend::new(),
        }
    }

    pub fn inspect_file(&self, path: impl AsRef<Path>) -> Result<VcInspectionResult, VcError> {
        let p = path.as_ref();
        let bytes = std::fs::read(p)?;
        self.inspect_bytes(&bytes, Some(p))
    }

    /// Execute an atomic batch of VectorCraft commands on `figure_path`, preferring in-process
    /// execution when `--features in-process-vc` is active and falling back to `SubprocessVcBackend`.
    pub async fn execute_batch_on_file(
        &self,
        figure_path: Option<&Path>,
        batch: &VcBatchRequest,
        export_path: Option<&Path>,
    ) -> Result<VcBatchResult, VcError> {
        if self.in_process.is_native_vc_linked() && export_path.is_none() && figure_path.is_none() {
            return self.in_process.execute_batch(batch);
        }
        self.subprocess
            .run_mcp_batch_session(figure_path, batch, false, export_path)
            .await
    }
}

impl VcHeadlessDriver for ResilientVcAdapter {
    fn backend_name(&self) -> &'static str {
        if self.in_process.is_native_vc_linked() {
            self.in_process.backend_name()
        } else if self.subprocess.cli_spec().is_some() {
            self.subprocess.backend_name()
        } else {
            "resilient-pdf-pure-rust"
        }
    }

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
    ) -> Result<VcInspectionResult, VcError> {
        if self.in_process.is_native_vc_linked() {
            return self.in_process.inspect_bytes(bytes, source_path);
        }
        self.subprocess.inspect_bytes(bytes, source_path)
    }

    fn render_preview_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
        opts: &PdfRenderOptions,
    ) -> Result<(RenderedPage, VcExecutionEngine), VcError> {
        if self.in_process.is_native_vc_linked() {
            return self
                .in_process
                .render_preview_bytes(bytes, source_path, opts);
        }
        self.subprocess
            .render_preview_bytes(bytes, source_path, opts)
    }

    fn export_tiff(
        &self,
        bytes: &[u8],
        page_index: usize,
        output_path: &Path,
        opts: &TiffExportOptions,
    ) -> Result<(RasterExportReport, VcExecutionEngine), VcError> {
        self.in_process
            .export_tiff(bytes, page_index, output_path, opts)
    }
}

/// Probe VectorCraft (in-process + CLI), pure-Rust PDF fallback, and Ghostscript status for `figmend doctor`.
pub async fn probe_vc_environment() -> VcDoctorReport {
    let subprocess = SubprocessVcBackend::new();
    let cli_path = subprocess.cli_spec().map(|s| s.program.clone());
    let cli_version = subprocess.probe_cli_version().await;
    let ghostscript = probe_ghostscript().await;

    VcDoctorReport {
        in_process_vc_compiled: cfg!(feature = "in-process-vc"),
        vectorcraft_pinned_rev: VECTORCRAFT_PINNED_REV,
        cli_available: cli_version.is_some() || cli_path.is_some(),
        cli_binary_path: cli_path,
        cli_version,
        pure_rust_pdf_fallback_ready: true,
        ghostscript,
    }
}
