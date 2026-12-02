use std::path::PathBuf;

use figmend_pdf::{
    AiCompatibility, GhostscriptProbe, PdfError, PdfInspectionReport, PdfRenderOptions,
    RasterExportReport, RectMm, RenderedPage, TiffExportOptions,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

/// Errors returned by `figmend-vc` backends (`InProcessVcBackend`, `SubprocessVcBackend`, `ResilientVcAdapter`).
#[derive(Debug, Error)]
pub enum VcError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("PDF engine error: {0}")]
    Pdf(#[from] PdfError),

    #[error(
        "file `{path}` has no PDF-compatible stream and VectorCraft is unavailable; open in Adobe Illustrator: {reason}"
    )]
    NeedsIllustrator { path: PathBuf, reason: String },

    #[error("VectorCraft CLI (`vectorcraft-cli`) was not found in PATH or FIGMEND_VC_CLI")]
    CliNotFound,

    #[error("VectorCraft MCP JSON-RPC error (code {code}): {message}")]
    JsonRpc { code: i64, message: String },

    #[error("VectorCraft tool `{tool}` reported error: {message}")]
    ToolError { tool: String, message: String },

    #[error("VectorCraft subprocess timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u64 },

    #[error("VectorCraft backend caught internal panic: {0}")]
    InternalPanic(String),

    #[error("operation unsupported in pure-Rust PDF fallback without VectorCraft: {0}")]
    UnsupportedWithoutVc(String),
}

/// Which concrete execution path fulfilled a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VcExecutionEngine {
    /// Linked `storytold/vectorcraft` crates in-process (`--features in-process-vc`).
    VectorCraftInProcess,
    /// External `vectorcraft-cli mcp --headless` JSON-RPC 2.0 child process.
    VectorCraftSubprocess,
    /// Pure-Rust `figmend-pdf` (`lopdf` + `hayro` + `tiff`).
    PureRustPdfFallback,
}

/// One step inside a VectorCraft `command_batch` / `command.batch` call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VcCommandStep {
    /// VectorCraft command ID (e.g. `"stroke.set"`, `"text.setStyle"`, `"object.scale"`).
    pub id: String,
    #[serde(default)]
    pub params: Value,
}

impl VcCommandStep {
    pub fn new(id: impl Into<String>, params: Value) -> Self {
        Self {
            id: id.into(),
            params,
        }
    }
}

/// Atomic batch command request sent either to in-process `vectorcraft-engine` or
/// `vectorcraft-cli mcp --headless` (`tools/call` `command_batch` or `run_command` `command.batch`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VcBatchRequest {
    pub steps: Vec<VcCommandStep>,
    pub atomic: bool,
    pub stop_on_error: bool,
    pub label: Option<String>,
}

impl VcBatchRequest {
    pub fn atomic(label: impl Into<String>, steps: Vec<VcCommandStep>) -> Self {
        Self {
            steps,
            atomic: true,
            stop_on_error: true,
            label: Some(label.into()),
        }
    }

    /// Encode as arguments for VectorCraft MCP `tools/call` `command_batch`.
    pub fn to_mcp_command_batch_args(&self) -> Value {
        let steps_json: Vec<Value> = self
            .steps
            .iter()
            .map(|s| json!({ "id": s.id, "params": s.params }))
            .collect();
        let mut obj = json!({
            "steps": steps_json,
            "stop_on_error": self.stop_on_error,
            "atomic": self.atomic,
        });
        if self.atomic
            && let Some(lbl) = &self.label
        {
            obj["label"] = json!(lbl);
        }
        obj
    }

    /// Encode as parameters for VectorCraft engine command `command.batch` (via `run_command`).
    pub fn to_engine_command_batch_params(&self) -> Value {
        let commands: Vec<Value> = self
            .steps
            .iter()
            .map(|s| json!({ "command": s.id, "params": s.params }))
            .collect();
        let mut params = json!({ "commands": commands });
        if let Some(lbl) = &self.label {
            params["label"] = json!(lbl);
        }
        params
    }
}

/// High-level FigMend Option B compliance mutation translatable into VectorCraft command steps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VcFixOp {
    /// Scale all artwork and fit the artboard to it (`select.all`, `object.scale`,
    /// `artboard.fitToArt`).
    ResizeArtboardWidthMm {
        artboard_index: usize,
        scale_factor: f64,
        target_width_pt: f64,
        target_height_pt: f64,
    },
    /// Set font family and optional size in points on target node IDs (`text.setStyle`).
    SetTextFormat {
        node_ids: Vec<u64>,
        font_family: String,
        size_pt: Option<f64>,
    },
    /// Set the stroke weight in points on target node IDs (`stroke.set`).
    SetStrokeWidth { node_ids: Vec<u64>, width_pt: f64 },
    /// Set document raster effects resolution in PPI (`document.rasterEffectsSettings`).
    SetRasterEffectsPpi { ppi: f64 },
}

impl VcFixOp {
    /// Translate a high-level FigMend Option B operation into VectorCraft command step(s).
    ///
    /// Command ids and parameter names were checked against `vectorcraft-cli` 0.24.1 on a real
    /// figure; `tests/vectorcraft_live.rs` runs them for real.
    pub fn into_vc_steps(self) -> Vec<VcCommandStep> {
        match self {
            Self::ResizeArtboardWidthMm {
                artboard_index,
                scale_factor,
                ..
            } => vec![
                VcCommandStep::new("select.all", json!({})),
                VcCommandStep::new(
                    "object.scale",
                    json!({ "sx": scale_factor * 100.0, "strokes": true }),
                ),
                VcCommandStep::new("artboard.fitToArt", json!({ "index": artboard_index })),
            ],
            Self::SetTextFormat {
                node_ids,
                font_family,
                size_pt,
            } => {
                let mut params = json!({
                    "ids": node_ids,
                    "font": font_family,
                });
                if let Some(sz) = size_pt {
                    params["size"] = json!(sz);
                }
                vec![VcCommandStep::new("text.setStyle", params)]
            }
            Self::SetStrokeWidth { node_ids, width_pt } => vec![VcCommandStep::new(
                "stroke.set",
                json!({
                    "ids": node_ids,
                    "weight": width_pt,
                }),
            )],
            Self::SetRasterEffectsPpi { ppi } => vec![VcCommandStep::new(
                "document.rasterEffectsSettings",
                json!({ "resolution": ppi }),
            )],
        }
    }
}

/// Result of executing a [`VcBatchRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VcBatchResult {
    pub completed: usize,
    pub failed: usize,
    pub results: Vec<Value>,
    pub engine: VcExecutionEngine,
}

/// Normalized artboard summary returned by `figmend-vc`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VcArtboardSummary {
    pub index: usize,
    pub name: String,
    pub bounds_mm: RectMm,
}

/// Unified document inspection result produced by either VectorCraft (`InProcessVcBackend` /
/// `SubprocessVcBackend`) or `figmend-pdf` pure-Rust reader.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VcInspectionResult {
    pub engine: VcExecutionEngine,
    pub file_blake3: String,
    pub ai_compatibility: AiCompatibility,
    pub artboards: Vec<VcArtboardSummary>,
    /// Rich pure-Rust PDF inspection report when the file contains a readable PDF stream.
    pub pdf_report: Option<PdfInspectionReport>,
    /// Raw VectorCraft `doc_inspect` JSON tree when inspected via VectorCraft.
    pub vc_inspect_json: Option<Value>,
    pub import_warnings: Vec<String>,
}

/// Environment readiness report for `figmend doctor`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcDoctorReport {
    pub in_process_vc_compiled: bool,
    pub vectorcraft_pinned_rev: &'static str,
    pub cli_available: bool,
    pub cli_binary_path: Option<PathBuf>,
    pub cli_version: Option<String>,
    pub pure_rust_pdf_fallback_ready: bool,
    pub ghostscript: GhostscriptProbe,
}

/// Common synchronous/async-friendly headless adapter interface implemented by both
/// `InProcessVcBackend` and `SubprocessVcBackend`.
pub trait VcHeadlessDriver: Send + Sync {
    fn backend_name(&self) -> &'static str;

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&std::path::Path>,
    ) -> Result<VcInspectionResult, VcError>;

    fn render_preview_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&std::path::Path>,
        opts: &PdfRenderOptions,
    ) -> Result<(RenderedPage, VcExecutionEngine), VcError>;

    fn export_tiff(
        &self,
        bytes: &[u8],
        page_index: usize,
        output_path: &std::path::Path,
        opts: &TiffExportOptions,
    ) -> Result<(RasterExportReport, VcExecutionEngine), VcError>;
}
