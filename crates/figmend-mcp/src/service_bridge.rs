use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use figmend_core::{
    AiExportRequest, AiFixComplianceRequest, CoreError, CreateLayoutRequest, FigmendService,
    FigureHandle, FigureSourceRef, FinishOutputRequest, FixForSubmissionRequest,
    PanelInspectRequest, PlacePanelRequest, TraceImageOptions,
};
use figmend_model::{ArtboardRect, BackendOp, ColorMode, ExportFormat, RasterClass, RenderOpts};
use figmend_plan::ReexportTool;
use figmend_rules::{ArtboardScope, ColumnSpec, RuleId, Severity};
use figmend_svg::{CleanupOptions, CleanupStep, cleanup_svg};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::error::{McpError, Result};
use crate::overlay::{
    DownscaleFilter, FindingOverlay, OverlayMode, OverlaySeverity, PanelOverlay,
    render_diff_preview, render_preview_with_overlay,
};
use crate::protocol::{
    CallToolResult, ResourceContents, ResourceDescriptor, ResourceTemplateDescriptor,
    ToolAnnotations, ToolContent, ToolDefinition, tool_input_schema_for,
};
use crate::server::{BoxFuture, FigmendMcpServer, McpHandler, spawn_cpu_isolated};

/// All 17 headless-capable tools exposed in `ToolsExposureMode::Headless` and in
/// `ToolsExposureMode::Auto` when Adobe Illustrator is not reachable on the host.
pub const HEADLESS_TOOL_NAMES: &[&str] = &[
    "open_figure",
    "close_figure",
    "check_compliance",
    "batch_check",
    "diff_figures",
    "render_preview",
    "get_profile",
    "doctor",
    "fix_for_submission",
    "finish_output",
    "save_fix_plan",
    "save_draft",
    "panel_inspect",
    "cleanup_svg",
    "classify_rasters",
    "confirm_class",
    "trace_image",
];

/// All 12 live-Illustrator-only tools omitted from `tools/list` when running headless.
pub const ILLUSTRATOR_ONLY_TOOL_NAMES: &[&str] = &[
    "ai_attach",
    "fix_compliance",
    "apply_ops",
    "apply_plan",
    "ai_refresh",
    "undo",
    "export",
    "create_layout",
    "place_panel",
    "replace_panel",
    "normalize_panel",
    "ai_place_svg",
];

/// Returns `true` if `tool_name` belongs to the 17 headless-capable tools.
#[must_use]
pub fn is_headless_capable_tool(tool_name: &str) -> bool {
    HEADLESS_TOOL_NAMES.contains(&tool_name)
}

/// Returns `true` if `tool_name` belongs to the 12 live-Illustrator-only tools.
#[must_use]
pub fn is_illustrator_only_tool(tool_name: &str) -> bool {
    ILLUSTRATOR_ONLY_TOOL_NAMES.contains(&tool_name)
}

/// Error returned when parsing [`ToolsExposureMode`] from CLI / environment strings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid tools exposure mode '{0}'; expected 'auto', 'headless', or 'all'")]
pub struct ParseToolsExposureModeError(pub String);

/// Controls which tools are advertised in `tools/list` (`--tools-mode auto|headless|all`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ToolsExposureMode {
    /// Probes Illustrator reachability via `FigmendService::doctor()`; exposes all 29 tools when
    /// Illustrator is available, or only the 17 headless-capable tools when unavailable.
    #[default]
    Auto,
    /// Exposes only the 17 headless-capable tools (~45% smaller `tools/list` JSON schema payload).
    Headless,
    /// Exposes all 29 tools regardless of host Illustrator availability.
    All,
}

impl fmt::Display for ToolsExposureMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Headless => f.write_str("headless"),
            Self::All => f.write_str("all"),
        }
    }
}

impl FromStr for ToolsExposureMode {
    type Err = ParseToolsExposureModeError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "headless" => Ok(Self::Headless),
            "all" => Ok(Self::All),
            other => Err(ParseToolsExposureModeError(other.to_string())),
        }
    }
}

/// Builds a production [`FigmendMcpServer`] wired to `FigmendService` with [`ToolsExposureMode::Auto`].
pub fn build_service_mcp_server(
    service: Arc<FigmendService>,
) -> FigmendMcpServer<ServiceMcpHandler> {
    build_service_mcp_server_with_mode(service, ToolsExposureMode::Auto)
}

/// Builds a production [`FigmendMcpServer`] wired to `FigmendService` using the specified [`ToolsExposureMode`].
pub fn build_service_mcp_server_with_mode(
    service: Arc<FigmendService>,
    mode: ToolsExposureMode,
) -> FigmendMcpServer<ServiceMcpHandler> {
    FigmendMcpServer::new(ServiceMcpHandler::with_mode(service, mode))
}

/// Runs the `FigmendService`-backed MCP server over `stdin`/`stdout` with [`ToolsExposureMode::Auto`].
pub async fn run_mcp_stdio(service: Arc<FigmendService>) -> Result<()> {
    run_mcp_stdio_with_mode(service, ToolsExposureMode::Auto).await
}

/// Runs the `FigmendService`-backed MCP server over `stdin`/`stdout` with an explicit [`ToolsExposureMode`].
pub async fn run_mcp_stdio_with_mode(
    service: Arc<FigmendService>,
    mode: ToolsExposureMode,
) -> Result<()> {
    let handler = ServiceMcpHandler::with_mode(service, mode);
    if mode == ToolsExposureMode::Auto {
        let _ = handler.are_illustrator_tools_exposed().await;
    }
    let server = FigmendMcpServer::new(handler);
    server.serve_stdio().await
}

/// Converts a domain [`CoreError`] into an MCP `CallToolResult` with `isError: true` and
/// actionable self-correction guidance instead of failing the JSON-RPC transport.
pub fn core_error_to_domain_result(err: &CoreError) -> CallToolResult {
    let fallback_hint = match err {
        CoreError::UnknownHandle(_) => Some(
            "Call `open_figure` (headless) or `ai_attach` (Illustrator) first to obtain an active figure handle.".to_string(),
        ),
        CoreError::Profile(_) => Some(
            "Read `figmend://profiles` or call `get_profile` with no `id` to list valid journal profile IDs and variants.".to_string(),
        ),
        _ => None,
    };

    match err.recovery_hint().or(fallback_hint) {
        Some(hint) => CallToolResult::domain_error(format!("{err}\nRecovery: {hint}")),
        None => CallToolResult::domain_error(err.to_string()),
    }
}

// ============================================================================
// Ergonomic Flexible Parameter Types (`schemars` + `serde`)
// ============================================================================

/// Accepts `"all"`, an artboard index (`0` or `"0"`), an artboard name (`"Extended Data Fig 1"`),
/// or a structured [`ArtboardScope`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ArtboardParam {
    Index(usize),
    Text(String),
    Structured(ArtboardScope),
}

impl Default for ArtboardParam {
    fn default() -> Self {
        Self::Text("all".to_string())
    }
}

impl ArtboardParam {
    pub fn into_scope(self) -> ArtboardScope {
        match self {
            Self::Index(idx) => ArtboardScope::Index(idx),
            Self::Structured(s) => s,
            Self::Text(raw) => {
                let t = raw.trim();
                if t.is_empty() || t.eq_ignore_ascii_case("all") {
                    ArtboardScope::All
                } else if let Ok(idx) = t.parse::<usize>() {
                    ArtboardScope::Index(idx)
                } else {
                    ArtboardScope::Name(t.to_string())
                }
            }
        }
    }
}

/// Accepts either a structured `{ "kind": "handle"|"path", "value": ... }` or a plain string
/// (`"fig_0001"` handle or `"path/to/Fig2.pdf"` file path).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum FlexibleSourceInput {
    Tagged(FigureSourceRef),
    Plain(String),
}

impl FlexibleSourceInput {
    pub fn into_source_ref(self) -> FigureSourceRef {
        match self {
            Self::Tagged(r) => r,
            Self::Plain(s) => {
                let p = Path::new(&s);
                if p.exists()
                    || (!s.starts_with("fig_")
                        && (s.contains('/')
                            || s.contains('\\')
                            || s.ends_with(".pdf")
                            || s.ends_with(".ai")))
                {
                    FigureSourceRef::Path(PathBuf::from(s))
                } else {
                    FigureSourceRef::Handle(FigureHandle(s))
                }
            }
        }
    }
}

/// Grid dimensions `[rows, cols]` or `"2x3"`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GridInput {
    Pair([usize; 2]),
    Text(String),
}

impl GridInput {
    pub fn to_rows_cols(&self) -> Option<(usize, usize)> {
        match self {
            Self::Pair([r, c]) => Some((*r, *c)),
            Self::Text(s) => {
                let (r_str, c_str) = s
                    .split_once('x')
                    .or_else(|| s.split_once('X'))
                    .or_else(|| s.split_once(','))?;
                let r = r_str.trim().parse::<usize>().ok()?;
                let c = c_str.trim().parse::<usize>().ok()?;
                Some((r, c))
            }
        }
    }
}

// ============================================================================
// Typed Tool Input Schemas (all 29 v1 + Tools)
// ============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenFigureArgs {
    path: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct HandleOnlyArgs {
    handle: FigureHandle,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckComplianceArgs {
    handle: FigureHandle,
    profile: String,
    #[serde(default)]
    column: ColumnSpec,
    #[serde(default)]
    artboard: ArtboardParam,
    #[serde(default)]
    variant: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BatchCheckArgs {
    folder: PathBuf,
    profile: String,
    #[serde(default)]
    column: ColumnSpec,
    #[serde(default)]
    variant: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DiffFiguresArgs {
    old_source: FlexibleSourceInput,
    new_source: FlexibleSourceInput,
    #[serde(default)]
    artboard: Option<usize>,
    #[serde(default)]
    width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderPreviewArgs {
    handle: FigureHandle,
    #[serde(default)]
    artboard: Option<usize>,
    #[serde(default)]
    region: Option<ArtboardRect>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    overlay: OverlayMode,
    #[serde(default)]
    filter: DownscaleFilter,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    column: Option<ColumnSpec>,
    #[serde(default)]
    diff_against: Option<FlexibleSourceInput>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetProfileArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    variant: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DoctorArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FixForSubmissionArgs {
    handle: FigureHandle,
    profile: String,
    #[serde(default)]
    column: ColumnSpec,
    #[serde(default)]
    artboard: ArtboardParam,
    #[serde(default)]
    variant: Option<String>,
    output_dir: PathBuf,
    #[serde(default)]
    file_stem: Option<String>,
    /// Formats to emit (defaults to `["pdf", "tiff"]`).
    #[serde(default)]
    formats: Option<Vec<ExportFormat>>,
    /// Recolour vector fills and strokes to a colour-blind-safe palette (default false).
    #[serde(default)]
    remap_colors: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FinishOutputArgs {
    path: PathBuf,
    profile: String,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    output_dir: Option<PathBuf>,
    /// Formats to emit (defaults to `["pdf", "tiff"]`).
    #[serde(default)]
    formats: Option<Vec<ExportFormat>>,
    #[serde(default)]
    dpi: Option<f64>,
    #[serde(default)]
    color: Option<ColorMode>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveFixPlanArgs {
    handle: FigureHandle,
    profile: String,
    #[serde(default)]
    column: ColumnSpec,
    #[serde(default)]
    artboard: ArtboardParam,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    output_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveDraftArgs {
    handle: FigureHandle,
    #[serde(default)]
    output_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateLayoutArgs {
    profile: String,
    #[serde(default)]
    column: ColumnSpec,
    #[serde(default)]
    grid: Option<GridInput>,
    #[serde(default)]
    rows: Option<usize>,
    #[serde(default)]
    cols: Option<usize>,
    #[serde(default = "default_gutter_mm")]
    gutter_mm: f64,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    total_height_mm: Option<f64>,
    #[serde(default)]
    emit_plot_styles: Option<PathBuf>,
    #[serde(default)]
    style_tool: Option<ReexportTool>,
}

fn default_gutter_mm() -> f64 {
    3.0
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlacePanelArgs {
    handle: FigureHandle,
    file: PathBuf,
    slot: String,
    slot_bounds_mm: ArtboardRect,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    profile: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PanelInspectArgs {
    handle: FigureHandle,
    profile: String,
    #[serde(default)]
    artboard: Option<usize>,
    #[serde(default)]
    panel: Option<String>,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    set_source: Option<String>,
    #[serde(default)]
    set_script: Option<String>,
    #[serde(default)]
    reexport_tool: Option<ReexportTool>,
    #[serde(default)]
    write_style_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReplacePanelArgs {
    handle: FigureHandle,
    panel: String,
    new_file: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NormalizePanelArgs {
    handle: FigureHandle,
    panel: String,
    profile: String,
    #[serde(default)]
    reapply: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AiAttachArgs {
    #[serde(default)]
    path: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AiFixComplianceArgs {
    handle: FigureHandle,
    profile: String,
    #[serde(default)]
    column: ColumnSpec,
    #[serde(default)]
    artboard: ArtboardParam,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    only: Option<Vec<RuleId>>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyOpsArgs {
    handle: FigureHandle,
    ops: Vec<BackendOp>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyPlanArgs {
    handle: FigureHandle,
    plan_file: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AiExportArgs {
    handle: FigureHandle,
    format: ExportFormat,
    path: PathBuf,
    #[serde(default)]
    artboard: Option<usize>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    allow_overwrite_master: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CleanupSvgServiceArgs {
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    svg_data: Option<String>,
    #[serde(default)]
    output_path: Option<PathBuf>,
    /// Optional path to write a native vector PDF with embedded TrueType `<text>` from the cleaned SVG.
    #[serde(default)]
    pdf_out: Option<String>,
    #[serde(default)]
    steps: Option<Vec<CleanupStep>>,
    #[serde(default)]
    inspect_only: bool,
    #[serde(default)]
    convert_ascii_minus: Option<bool>,
    #[serde(default)]
    strip_white_background_rect: bool,
    /// Minimum before/after render similarity (default 0.98). Below it nothing is written and
    /// the call returns an error; `0` disables the gate.
    #[serde(default)]
    min_ssim: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AiPlaceSvgArgs {
    handle: FigureHandle,
    svg_path: PathBuf,
    target_bounds_mm: ArtboardRect,
    #[serde(default)]
    assign_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClassifyRastersArgs {
    handle: FigureHandle,
    #[serde(default)]
    artboard: Option<usize>,
    #[serde(default)]
    profile: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfirmClassArgs {
    handle: FigureHandle,
    image: String,
    class: RasterClass,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TraceImageArgs {
    handle: FigureHandle,
    image: String,
    /// Optional PNG/JPEG/TIFF raster path on disk when tracing a confirmed `LineArt` image.
    #[serde(default)]
    image_path: Option<PathBuf>,
    /// Optional base64-encoded PNG or raw RGBA8 pixels for the raster image.
    #[serde(default)]
    image_base64: Option<String>,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    simplify_tolerance_px: Option<f64>,
    #[serde(default)]
    min_ssim: Option<f64>,
    #[serde(default)]
    allow_plot_trace_override: bool,
    #[serde(default)]
    dry_run: bool,
}

// ============================================================================
// `ServiceMcpHandler`: Full MCP Resource + Tool Adapter over `FigmendService`
// ============================================================================

const AI_PROBE_UNPROBED: u8 = 0;
const AI_PROBE_UNAVAILABLE: u8 = 1;
const AI_PROBE_AVAILABLE: u8 = 2;

/// Production [`McpHandler`] wiring all 29 FigMend tools and `figmend://profiles` Resources
/// onto [`FigmendService`], with dynamic [`ToolsExposureMode`] capability filtering.
pub struct ServiceMcpHandler {
    service: Arc<FigmendService>,
    mode: ToolsExposureMode,
    all_tool_defs: Vec<ToolDefinition>,
    headless_tool_defs: Vec<ToolDefinition>,
    probed_ai_state: AtomicU8,
    probe_lock: tokio::sync::Mutex<()>,
}

impl ServiceMcpHandler {
    pub fn new(service: Arc<FigmendService>) -> Self {
        Self::with_mode(service, ToolsExposureMode::Auto)
    }

    pub fn with_mode(service: Arc<FigmendService>, mode: ToolsExposureMode) -> Self {
        let all_tool_defs = build_all_tool_definitions();
        let headless_tool_defs = all_tool_defs
            .iter()
            .filter(|t| is_headless_capable_tool(&t.name))
            .cloned()
            .collect();
        Self {
            service,
            mode,
            all_tool_defs,
            headless_tool_defs,
            probed_ai_state: AtomicU8::new(AI_PROBE_UNPROBED),
            probe_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn service(&self) -> &Arc<FigmendService> {
        &self.service
    }

    pub fn tools_mode(&self) -> ToolsExposureMode {
        self.mode
    }

    /// Returns whether the 12 live-Illustrator-only tools should be advertised and enabled
    /// under the active [`ToolsExposureMode`].
    pub async fn are_illustrator_tools_exposed(&self) -> bool {
        match self.mode {
            ToolsExposureMode::All => true,
            ToolsExposureMode::Headless => false,
            ToolsExposureMode::Auto => {
                match self.probed_ai_state.load(Ordering::Acquire) {
                    AI_PROBE_AVAILABLE => return true,
                    AI_PROBE_UNAVAILABLE => return false,
                    _ => {}
                }
                let _guard = self.probe_lock.lock().await;
                match self.probed_ai_state.load(Ordering::Acquire) {
                    AI_PROBE_AVAILABLE => true,
                    AI_PROBE_UNAVAILABLE => false,
                    _ => {
                        let available = self.service.doctor().await.illustrator.available;
                        self.probed_ai_state.store(
                            if available {
                                AI_PROBE_AVAILABLE
                            } else {
                                AI_PROBE_UNAVAILABLE
                            },
                            Ordering::Release,
                        );
                        available
                    }
                }
            }
        }
    }

    fn are_illustrator_tools_exposed_sync(&self) -> bool {
        match self.mode {
            ToolsExposureMode::All => true,
            ToolsExposureMode::Headless => false,
            ToolsExposureMode::Auto => match self.probed_ai_state.load(Ordering::Acquire) {
                AI_PROBE_AVAILABLE => true,
                AI_PROBE_UNAVAILABLE => false,
                _ => {
                    let svc = Arc::clone(&self.service);
                    let available = std::thread::spawn(move || {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map(|rt| {
                                rt.block_on(async move { svc.doctor().await.illustrator.available })
                            })
                            .unwrap_or(false)
                    })
                    .join()
                    .unwrap_or(false);
                    self.probed_ai_state.store(
                        if available {
                            AI_PROBE_AVAILABLE
                        } else {
                            AI_PROBE_UNAVAILABLE
                        },
                        Ordering::Release,
                    );
                    available
                }
            },
        }
    }
}

fn illustrator_unavailable_domain_error(
    tool_name: &str,
    mode: ToolsExposureMode,
) -> CallToolResult {
    let reason = match mode {
        ToolsExposureMode::Headless => {
            "Adobe Illustrator is not reachable on this host (server is running in `--tools-mode headless`)."
        }
        ToolsExposureMode::Auto | ToolsExposureMode::All => {
            "Adobe Illustrator is not reachable on this host."
        }
    };
    CallToolResult::domain_error(format!(
        "Tool `{tool_name}` requires a live Adobe Illustrator session: {reason}\n\
         Recovery: Use headless FigMend workflows instead — call `open_figure` followed by `check_compliance`, \
         `fix_for_submission`, or `save_fix_plan` (to write a portable `.figmend-plan.json` for an Illustrator collaborator), \
         or restart `figmend mcp` with `--tools-mode all` when Adobe Illustrator is running."
    ))
}

fn parse_tool_args<T: serde::de::DeserializeOwned>(
    tool_name: &str,
    args: Map<String, Value>,
) -> std::result::Result<T, CallToolResult> {
    serde_json::from_value(Value::Object(args)).map_err(|e| {
        CallToolResult::domain_error(format!(
            "Invalid arguments for `{tool_name}`: {e}\nRecovery: Check `{tool_name}` inputSchema properties and types."
        ))
    })
}

fn json_ok<T: Serialize>(val: &T) -> Result<CallToolResult> {
    Ok(CallToolResult::json_structured(val)?)
}

impl McpHandler for ServiceMcpHandler {
    fn list_tools(&self) -> Vec<ToolDefinition> {
        if self.are_illustrator_tools_exposed_sync() {
            self.all_tool_defs.clone()
        } else {
            self.headless_tool_defs.clone()
        }
    }

    fn list_tools_async<'a>(&'a self) -> BoxFuture<'a, Vec<ToolDefinition>> {
        Box::pin(async move {
            if self.are_illustrator_tools_exposed().await {
                self.all_tool_defs.clone()
            } else {
                self.headless_tool_defs.clone()
            }
        })
    }

    fn list_resources(&self) -> Vec<ResourceDescriptor> {
        vec![ResourceDescriptor {
            uri: "figmend://profiles".to_string(),
            name: "Journal Compliance Profiles".to_string(),
            description: Some(
                "Summary list of built-in and custom journal profiles (id, name, variants, last_verified, staleness_warning)"
                    .to_string(),
            ),
            mime_type: Some("application/json".to_string()),
        }]
    }

    fn list_resource_templates(&self) -> Vec<ResourceTemplateDescriptor> {
        vec![ResourceTemplateDescriptor {
            uri_template: "figmend://profiles/{id}".to_string(),
            name: "Resolved Journal Profile Specification".to_string(),
            description: Some(
                "Resolved specification for profile `{id}` including `main` and all named variants (`extended_data`, `graphical_abstract`, etc.)"
                    .to_string(),
            ),
            mime_type: Some("application/json".to_string()),
        }]
    }

    fn read_resource<'a>(&'a self, uri: &'a str) -> BoxFuture<'a, Result<Vec<ResourceContents>>> {
        let svc = Arc::clone(&self.service);
        let uri_owned = uri.to_string();
        Box::pin(async move {
            if uri_owned == "figmend://profiles" {
                let summaries = svc.list_profiles();
                let payload = serde_json::to_string_pretty(&json!({
                    "count": summaries.len(),
                    "profiles": summaries,
                }))?;
                return Ok(vec![ResourceContents::text_utf8(
                    uri_owned,
                    "application/json",
                    payload,
                )]);
            }

            if let Some(rest) = uri_owned.strip_prefix("figmend://profiles/") {
                let (id_part, query_variant) = match rest.split_once('?') {
                    Some((id, q)) => {
                        let var = q
                            .split('&')
                            .find_map(|kv| kv.strip_prefix("variant="))
                            .filter(|s| !s.is_empty());
                        (id.trim_matches('/'), var)
                    }
                    None => (rest.trim_matches('/'), None),
                };

                if id_part.is_empty() {
                    return Err(McpError::ResourceNotFound(uri_owned));
                }

                if let Some(var_name) = query_variant {
                    let resolved = svc
                        .get_profile(id_part, Some(var_name))
                        .map_err(|_| McpError::ResourceNotFound(uri_owned.clone()))?;
                    let payload = serde_json::to_string_pretty(&resolved)?;
                    return Ok(vec![ResourceContents::text_utf8(
                        uri_owned,
                        "application/json",
                        payload,
                    )]);
                }

                let main_profile = svc
                    .get_profile(id_part, None)
                    .map_err(|_| McpError::ResourceNotFound(uri_owned.clone()))?;

                let mut resolved_variants = BTreeMap::new();
                for var_name in &main_profile.available_variants {
                    if var_name != "main"
                        && let Ok(vp) = svc.get_profile(id_part, Some(var_name))
                    {
                        resolved_variants.insert(var_name.clone(), vp);
                    }
                }

                let bundle = json!({
                    "id": main_profile.id,
                    "name": main_profile.name,
                    "source_url": main_profile.source_url,
                    "last_verified": main_profile.last_verified,
                    "available_variants": main_profile.available_variants,
                    "main": main_profile,
                    "variants": resolved_variants,
                });
                let payload = serde_json::to_string_pretty(&bundle)?;
                return Ok(vec![ResourceContents::text_utf8(
                    uri_owned,
                    "application/json",
                    payload,
                )]);
            }

            Err(McpError::ResourceNotFound(uri_owned))
        })
    }

    #[allow(clippy::too_many_lines)]
    fn call_tool<'a>(
        &'a self,
        name: &'a str,
        arguments: Map<String, Value>,
        cancel_rx: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        let svc = Arc::clone(&self.service);
        let tool_name = name.to_string();

        Box::pin(async move {
            if is_illustrator_only_tool(&tool_name) && !self.are_illustrator_tools_exposed().await {
                return Ok(illustrator_unavailable_domain_error(&tool_name, self.mode));
            }

            match tool_name.as_str() {
                // =============================================================
                // 1. Headless Reading, Checking, Diffing & Diagnostics
                // =============================================================
                "open_figure" => {
                    let args: OpenFigureArgs = match parse_tool_args("open_figure", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    spawn_cpu_isolated(cancel_rx, move || match svc.open_figure(&args.path) {
                        Ok(summary) => json_ok(&summary),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    })
                    .await
                }

                "close_figure" => {
                    let args: HandleOnlyArgs = match parse_tool_args("close_figure", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let closed = svc.close_figure(&args.handle);
                    json_ok(&json!({
                        "handle": args.handle,
                        "closed": closed,
                    }))
                }

                "check_compliance" => {
                    let args: CheckComplianceArgs =
                        match parse_tool_args("check_compliance", arguments) {
                            Ok(a) => a,
                            Err(res) => return Ok(res),
                        };
                    let scope = args.artboard.into_scope();
                    spawn_cpu_isolated(cancel_rx, move || {
                        match svc.check_compliance(
                            &args.handle,
                            &args.profile,
                            args.column,
                            scope,
                            args.variant.as_deref(),
                        ) {
                            Ok(report) => json_ok(&report),
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        }
                    })
                    .await
                }

                "batch_check" => {
                    let args: BatchCheckArgs = match parse_tool_args("batch_check", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    spawn_cpu_isolated(cancel_rx, move || {
                        match svc.batch_check(
                            &args.folder,
                            &args.profile,
                            args.column,
                            args.variant.as_deref(),
                        ) {
                            Ok(report) => {
                                let structured = serde_json::to_value(&report)?;
                                Ok(CallToolResult::success_structured(
                                    vec![
                                        ToolContent::text(report.markdown_table.clone()),
                                        ToolContent::json_pretty(&report)?,
                                    ],
                                    structured,
                                ))
                            }
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        }
                    })
                    .await
                }

                "diff_figures" => {
                    let args: DiffFiguresArgs = match parse_tool_args("diff_figures", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let old_ref = args.old_source.into_source_ref();
                    let new_ref = args.new_source.into_source_ref();
                    let target_w = args.width.unwrap_or(800);

                    spawn_cpu_isolated(cancel_rx, move || {
                        let outcome = match svc.diff_figures(&old_ref, &new_ref, args.artboard) {
                            Ok(o) => o,
                            Err(e) => return Ok(core_error_to_domain_result(&e)),
                        };

                        let mut contents = vec![ToolContent::text(outcome.markdown.clone())];
                        let mut visual_ssim = None;
                        let mut visual_regions = Vec::new();
                        let mut diff_image_content = None;

                        if let (Some(old_pm), Some(new_pm)) =
                            (&outcome.old_preview, &outcome.new_preview)
                            && let Ok(diff_img) = render_diff_preview(
                                old_pm,
                                new_pm,
                                None,
                                target_w,
                                DownscaleFilter::Area,
                            )
                        {
                            visual_ssim = diff_img.ssim;
                            visual_regions = diff_img.diff_regions.clone();
                            diff_image_content = Some(diff_img.to_mcp_image_content());
                        }

                        let structured = json!({
                            "report": outcome.report,
                            "visual_ssim": visual_ssim,
                            "diff_regions": visual_regions,
                        });
                        contents.push(ToolContent::json_pretty(&structured)?);
                        if let Some(img) = diff_image_content {
                            contents.push(img);
                        }
                        Ok(CallToolResult::success_structured(contents, structured))
                    })
                    .await
                }

                "render_preview" => {
                    let args: RenderPreviewArgs = match parse_tool_args("render_preview", arguments)
                    {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let ab_idx = args.artboard.unwrap_or(0);
                    let width_px = args.width.unwrap_or(800);

                    spawn_cpu_isolated(cancel_rx, move || {
                        // If `overlay == Findings` and a `profile` was supplied (or cached compliance is absent),
                        // ensure compliance findings are fresh on this handle!
                        if args.overlay == OverlayMode::Findings
                            && let Some(ref pid) = args.profile
                        {
                            let _ = svc.check_compliance(
                                &args.handle,
                                pid,
                                args.column.unwrap_or_default(),
                                ArtboardScope::Index(ab_idx),
                                None,
                            );
                        }

                        let render_opts = RenderOpts {
                            artboard_index: ab_idx,
                            region_mm: None, // cache full artboard; crop accurately in `overlay`
                            target_width_px: width_px,
                            supersample_factor: 2,
                        };
                        let bundle = match svc.render_figure_preview(&args.handle, &render_opts) {
                            Ok(b) => b,
                            Err(e) => return Ok(core_error_to_domain_result(&e)),
                        };

                        if args.overlay == OverlayMode::Diff {
                            let Some(other_src) = args.diff_against else {
                                return Ok(CallToolResult::domain_error(
                                    "`render_preview` with `overlay=\"diff\"` requires `diff_against` (handle or path), or call `diff_figures`.",
                                ));
                            };
                            let other_ref = other_src.into_source_ref();
                            let diff_outcome = match svc.diff_figures(
                                &other_ref,
                                &FigureSourceRef::Handle(args.handle.clone()),
                                Some(ab_idx),
                            ) {
                                Ok(d) => d,
                                Err(e) => return Ok(core_error_to_domain_result(&e)),
                            };
                            let Some(old_pm) = diff_outcome.old_preview else {
                                return Ok(CallToolResult::domain_error(
                                    "reference source has no renderable file backing for visual diff",
                                ));
                            };
                            let img = render_diff_preview(
                                &old_pm,
                                &bundle.preview,
                                args.region,
                                width_px,
                                args.filter,
                            )?;
                            let meta = json!({
                                "width_px": img.width_px,
                                "height_px": img.height_px,
                                "overlay": "diff",
                                "ssim": img.ssim,
                                "changed_pixels": img.changed_pixels,
                                "diff_regions": img.diff_regions,
                            });
                            return Ok(CallToolResult::success_structured(
                                vec![
                                    ToolContent::json_pretty(&meta)?,
                                    img.to_mcp_image_content(),
                                ],
                                meta,
                            ));
                        }

                        let finding_overlays: Vec<FindingOverlay> =
                            if args.overlay == OverlayMode::Findings {
                                bundle
                                    .compliance
                                    .as_ref()
                                    .map(|rep| {
                                        rep.findings
                                            .iter()
                                            .filter(|f| {
                                                f.severity != Severity::Pass
                                                    && f.artboard_index
                                                        .is_none_or(|idx| idx == ab_idx)
                                            })
                                            .filter_map(|f| {
                                                let rect = f.bounds?;
                                                let sev = match f.severity {
                                                    Severity::Fail => OverlaySeverity::Fail,
                                                    Severity::Warn => OverlaySeverity::Warn,
                                                    Severity::Pass => OverlaySeverity::Info,
                                                };
                                                Some(FindingOverlay {
                                                    number: f.number as u32,
                                                    severity: sev,
                                                    bounds_mm: rect,
                                                    summary: Some(f.message.clone()),
                                                })
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };

                        let panel_overlays: Vec<PanelOverlay> =
                            if args.overlay == OverlayMode::Panels {
                                bundle.panels.iter().map(PanelOverlay::from).collect()
                            } else {
                                Vec::new()
                            };

                        let img = render_preview_with_overlay(
                            &bundle.preview,
                            args.region,
                            width_px,
                            args.filter,
                            args.overlay,
                            &finding_overlays,
                            &panel_overlays,
                        )?;

                        let meta = json!({
                            "width_px": img.width_px,
                            "height_px": img.height_px,
                            "artboard_index": ab_idx,
                            "visible_bounds_mm": img.visible_bounds_mm,
                            "overlay": args.overlay,
                            "annotated_findings_count": finding_overlays.len(),
                            "annotated_panels_count": panel_overlays.len(),
                        });
                        Ok(CallToolResult::success_structured(
                            vec![
                                ToolContent::json_pretty(&meta)?,
                                img.to_mcp_image_content(),
                            ],
                            meta,
                        ))
                    })
                    .await
                }

                "get_profile" => {
                    let args: GetProfileArgs = match parse_tool_args("get_profile", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match args.id {
                        None => {
                            let profiles = svc.list_profiles();
                            Ok(CallToolResult::success_structured(
                                vec![ToolContent::json_pretty(&profiles)?],
                                json!({
                                    "count": profiles.len(),
                                    "profiles": profiles,
                                }),
                            ))
                        }
                        Some(id) => match svc.get_profile(&id, args.variant.as_deref()) {
                            Ok(resolved) => json_ok(&resolved),
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        },
                    }
                }

                "doctor" => {
                    let _: DoctorArgs = match parse_tool_args("doctor", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let report = svc.doctor().await;
                    json_ok(&report)
                }

                // =============================================================
                // 2. Headless Submission & Collaborator Plans
                // =============================================================
                "fix_for_submission" => {
                    let args: FixForSubmissionArgs =
                        match parse_tool_args("fix_for_submission", arguments) {
                            Ok(a) => a,
                            Err(res) => return Ok(res),
                        };
                    let fmts = args
                        .formats
                        .unwrap_or_else(|| vec![ExportFormat::Pdf, ExportFormat::Tiff]);
                    let export_pdf = fmts.iter().any(|f| matches!(f, ExportFormat::Pdf));
                    let export_tiff = fmts.contains(&ExportFormat::Tiff);
                    let export_png = fmts.contains(&ExportFormat::Png);

                    let req = FixForSubmissionRequest {
                        handle: args.handle.clone(),
                        profile_id: args.profile,
                        variant: args.variant,
                        column: args.column,
                        artboard_scope: args.artboard.into_scope(),
                        output_dir: args.output_dir,
                        file_stem: args
                            .file_stem
                            .unwrap_or_else(|| format!("{}_submission", args.handle.0)),
                        export_pdf,
                        export_tiff,
                        export_png,
                        remap_colors: args.remap_colors,
                        engine: figmend_core::FixEngine::Auto,
                    };
                    match svc.fix_for_submission(req).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "finish_output" => {
                    let args: FinishOutputArgs = match parse_tool_args("finish_output", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let fmts = args
                        .formats
                        .unwrap_or_else(|| vec![ExportFormat::Pdf, ExportFormat::Tiff]);
                    let out_dir = args.output_dir.unwrap_or_else(|| {
                        args.path
                            .parent()
                            .unwrap_or_else(|| Path::new("."))
                            .to_path_buf()
                    });
                    let req = FinishOutputRequest {
                        output_dir: out_dir,
                        dpi: args.dpi,
                        target_color_mode: args.color,
                        export_pdf: fmts.iter().any(|f| matches!(f, ExportFormat::Pdf)),
                        export_tiff: fmts.contains(&ExportFormat::Tiff),
                        export_png: fmts.contains(&ExportFormat::Png),
                    };
                    match svc
                        .finish_output(&args.path, &args.profile, args.variant.as_deref(), req)
                        .await
                    {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "save_fix_plan" => {
                    let args: SaveFixPlanArgs = match parse_tool_args("save_fix_plan", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let scope = args.artboard.into_scope();
                    spawn_cpu_isolated(cancel_rx, move || {
                        match svc.save_fix_plan(
                            &args.handle,
                            &args.profile,
                            args.column,
                            scope,
                            args.variant.as_deref(),
                            args.output_path.as_deref(),
                        ) {
                            Ok(saved) => json_ok(&saved),
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        }
                    })
                    .await
                }

                "save_draft" => {
                    let args: SaveDraftArgs = match parse_tool_args("save_draft", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    spawn_cpu_isolated(cancel_rx, move || {
                        match svc.save_draft(&args.handle, args.output_path.as_deref()) {
                            Ok(draft_path) => json_ok(&json!({
                                "handle": args.handle,
                                "draft_path": draft_path,
                            })),
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        }
                    })
                    .await
                }

                // =============================================================
                // 3. Panels & Closed-Loop Option A/B
                // =============================================================
                "create_layout" => {
                    let args: CreateLayoutArgs = match parse_tool_args("create_layout", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let (rows, cols) = if let Some(ref g) = args.grid
                        && let Some(rc) = g.to_rows_cols()
                    {
                        rc
                    } else {
                        (args.rows.unwrap_or(1), args.cols.unwrap_or(1))
                    };

                    let req = CreateLayoutRequest {
                        profile_id: args.profile,
                        variant: args.variant,
                        column: args.column,
                        rows,
                        cols,
                        gutter_mm: args.gutter_mm,
                        total_height_mm: args.total_height_mm,
                        emit_styles_dir: args.emit_plot_styles,
                        style_tool: args.style_tool,
                    };
                    match svc.create_layout(req) {
                        Ok(layout) => json_ok(&layout),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "place_panel" => {
                    let args: PlacePanelArgs = match parse_tool_args("place_panel", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let req = PlacePanelRequest {
                        handle: args.handle,
                        file_path: args.file,
                        panel_id: args.slot,
                        slot_bounds_mm: args.slot_bounds_mm,
                        script_path: args.script,
                        profile_id: args.profile,
                    };
                    match svc.place_panel(req).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "panel_inspect" => {
                    let args: PanelInspectArgs = match parse_tool_args("panel_inspect", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let req = PanelInspectRequest {
                        handle: args.handle,
                        artboard_index: args.artboard,
                        panel_id: args.panel,
                        profile_id: args.profile,
                        variant: args.variant,
                        set_source_file: args.set_source,
                        set_script: args.set_script,
                        reexport_tool: args.reexport_tool,
                        write_style_path: args.write_style_path,
                    };
                    spawn_cpu_isolated(cancel_rx, move || match svc.panel_inspect(req) {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    })
                    .await
                }

                "replace_panel" => {
                    let args: ReplacePanelArgs = match parse_tool_args("replace_panel", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc
                        .replace_panel(&args.handle, &args.panel, &args.new_file)
                        .await
                    {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "normalize_panel" => {
                    let args: NormalizePanelArgs =
                        match parse_tool_args("normalize_panel", arguments) {
                            Ok(a) => a,
                            Err(res) => return Ok(res),
                        };
                    match svc
                        .normalize_panel(&args.handle, &args.panel, &args.profile, args.reapply)
                        .await
                    {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                // =============================================================
                // 4. Illustrator Live Editing
                // =============================================================
                "ai_attach" => {
                    let args: AiAttachArgs = match parse_tool_args("ai_attach", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc.ai_attach(args.path.as_deref()).await {
                        Ok(summary) => json_ok(&summary),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "fix_compliance" => {
                    let args: AiFixComplianceArgs =
                        match parse_tool_args("fix_compliance", arguments) {
                            Ok(a) => a,
                            Err(res) => return Ok(res),
                        };
                    let req = AiFixComplianceRequest {
                        handle: args.handle,
                        profile_id: args.profile,
                        variant: args.variant,
                        column: args.column,
                        artboard_scope: args.artboard.into_scope(),
                        only_rules: args.only,
                        dry_run: args.dry_run,
                    };
                    match svc.fix_compliance(req).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "apply_ops" => {
                    let args: ApplyOpsArgs = match parse_tool_args("apply_ops", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc.apply_ops(&args.handle, &args.ops, args.dry_run).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "apply_plan" => {
                    let args: ApplyPlanArgs = match parse_tool_args("apply_plan", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc.apply_plan(&args.handle, &args.plan_file).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "ai_refresh" => {
                    let args: HandleOnlyArgs = match parse_tool_args("ai_refresh", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc.ai_refresh(&args.handle).await {
                        Ok(summary) => json_ok(&summary),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "undo" => {
                    let args: HandleOnlyArgs = match parse_tool_args("undo", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc.undo(&args.handle).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "export" => {
                    let args: AiExportArgs = match parse_tool_args("export", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    let req = AiExportRequest {
                        handle: args.handle,
                        format: args.format,
                        output_path: args.path,
                        artboard_index: args.artboard,
                        profile_id: args.profile,
                        variant: args.variant,
                        allow_overwrite_master: args.allow_overwrite_master,
                    };
                    match svc.export(req).await {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                // =============================================================
                // 5. AI-SVG Cleanup & Import
                // =============================================================
                "cleanup_svg" => {
                    let args: CleanupSvgServiceArgs =
                        match parse_tool_args("cleanup_svg", arguments) {
                            Ok(a) => a,
                            Err(res) => return Ok(res),
                        };
                    spawn_cpu_isolated(cancel_rx, move || {
                        let mut opts = CleanupOptions {
                            inspect_only: args.inspect_only,
                            strip_white_background_rect: args.strip_white_background_rect,
                            ..CleanupOptions::default()
                        };
                        if let Some(steps) = args.steps {
                            opts.steps = steps;
                        }
                        if let Some(conv) = args.convert_ascii_minus {
                            opts.convert_ascii_minus = conv;
                        }
                        if let Some(min) = args.min_ssim {
                            opts.min_ssim = min;
                        }

                        let pdf_out_path = args.pdf_out.as_deref().map(Path::new);
                        if let Some(ref p) = args.path {
                            match svc.cleanup_svg_file_with_pdf(
                                p,
                                &opts,
                                args.inspect_only,
                                args.output_path.as_deref(),
                                pdf_out_path,
                            ) {
                                Ok(summary) => json_ok(&summary),
                                Err(e) => Ok(core_error_to_domain_result(&e)),
                            }
                        } else if let Some(ref inline_svg) = args.svg_data {
                            match cleanup_svg(inline_svg, &opts) {
                                Ok(outcome)
                                    if !args.inspect_only && outcome.ssim < opts.min_ssim =>
                                {
                                    Ok(CallToolResult::domain_error(format!(
                                        "cleanup changed the rendering (SSIM {:.4} is below the required {:.2}), so the cleaned SVG is withheld; rerun with fewer `steps`, or lower `min_ssim` only after inspecting the result",
                                        outcome.ssim, opts.min_ssim
                                    )))
                                }
                                Ok(outcome) => {
                                    if let Some(pdf_dest) = pdf_out_path
                                        && !args.inspect_only
                                    {
                                        match svc.render_cleaned_svg_to_pdf_file(
                                            &outcome.cleaned_svg,
                                            pdf_dest,
                                        ) {
                                            Ok(written_pdf) => {
                                                let mut val = serde_json::to_value(&outcome)?;
                                                if let Value::Object(ref mut m) = val {
                                                    m.insert(
                                                        "pdf_output_path".to_string(),
                                                        json!(written_pdf),
                                                    );
                                                }
                                                json_ok(&val)
                                            }
                                            Err(e) => Ok(core_error_to_domain_result(&e)),
                                        }
                                    } else {
                                        json_ok(&outcome)
                                    }
                                }
                                Err(e) => Ok(CallToolResult::domain_error(format!(
                                    "SVG cleanup failed: {e}"
                                ))),
                            }
                        } else {
                            Ok(CallToolResult::domain_error(
                                "`cleanup_svg` requires either `path` (file on disk) or `svg_data` (inline XML).",
                            ))
                        }
                    })
                    .await
                }

                "ai_place_svg" => {
                    let args: AiPlaceSvgArgs = match parse_tool_args("ai_place_svg", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc
                        .ai_place_svg(
                            &args.handle,
                            &args.svg_path,
                            args.target_bounds_mm,
                            args.assign_id,
                        )
                        .await
                    {
                        Ok(outcome) => json_ok(&outcome),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                // =============================================================
                // 6. Research-Integrity-Gated Raster-to-Vector
                // =============================================================
                "classify_rasters" => {
                    let args: ClassifyRastersArgs =
                        match parse_tool_args("classify_rasters", arguments) {
                            Ok(a) => a,
                            Err(res) => return Ok(res),
                        };
                    spawn_cpu_isolated(cancel_rx, move || {
                        match svc.classify_rasters(
                            &args.handle,
                            args.artboard,
                            args.profile.as_deref(),
                            None,
                        ) {
                            Ok(entries) => Ok(CallToolResult::success_structured(
                                vec![ToolContent::json_pretty(&entries)?],
                                json!({
                                    "count": entries.len(),
                                    "rasters": entries,
                                }),
                            )),
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        }
                    })
                    .await
                }

                "confirm_class" => {
                    let args: ConfirmClassArgs = match parse_tool_args("confirm_class", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    match svc.confirm_raster_class(&args.handle, &args.image, args.class) {
                        Ok(raster) => json_ok(&raster),
                        Err(e) => Ok(core_error_to_domain_result(&e)),
                    }
                }

                "trace_image" => {
                    let args: TraceImageArgs = match parse_tool_args("trace_image", arguments) {
                        Ok(a) => a,
                        Err(res) => return Ok(res),
                    };
                    spawn_cpu_isolated(cancel_rx, move || {
                        let mut opts = TraceImageOptions {
                            allow_plot_trace_override: args.allow_plot_trace_override,
                            dry_run: args.dry_run,
                            ..TraceImageOptions::default()
                        };
                        if let Some(p) = args.preset {
                            opts.preset = p;
                        }
                        if let Some(tol) = args.simplify_tolerance_px {
                            opts.simplify_tolerance_px = tol;
                        }
                        if let Some(min_s) = args.min_ssim {
                            opts.min_ssim = min_s;
                        }

                        // Decode optional RGBA8 buffer if provided via `image_path` or `image_base64`.
                        let rgba_buf = if let Some(ref p) = args.image_path {
                            match image::open(p) {
                                Ok(img) => img.to_rgba8().into_raw(),
                                Err(e) => {
                                    return Ok(CallToolResult::domain_error(format!(
                                        "failed to load raster image '{}': {e}",
                                        p.display()
                                    )));
                                }
                            }
                        } else if let Some(ref b64) = args.image_base64 {
                            match BASE64_STANDARD.decode(b64.trim()) {
                                Ok(raw) => match image::load_from_memory(&raw) {
                                    Ok(img) => img.to_rgba8().into_raw(),
                                    Err(_) => raw,
                                },
                                Err(e) => {
                                    return Ok(CallToolResult::domain_error(format!(
                                        "invalid base64 in `image_base64`: {e}"
                                    )));
                                }
                            }
                        } else {
                            Vec::new()
                        };

                        match svc.trace_raster_image(&args.handle, &args.image, &rgba_buf, &opts) {
                            Ok(outcome) => json_ok(&outcome),
                            Err(e) => Ok(core_error_to_domain_result(&e)),
                        }
                    })
                    .await
                }

                unknown => Err(McpError::UnknownTool(unknown.to_string())),
            }
        })
    }
}

fn ro_tool<T: JsonSchema>(name: &str, description: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: tool_input_schema_for::<T>(),
        annotations: Some(ToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: Some(false),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
            ..Default::default()
        }),
    }
}

/// Tools that change or remove existing artwork in the user's open Illustrator document, or
/// replace what an earlier call produced. Clients use the hint to ask before running them.
const DESTRUCTIVE_TOOLS: &[&str] = &[
    "fix_compliance",
    "apply_ops",
    "apply_plan",
    "undo",
    "replace_panel",
    "normalize_panel",
    "place_panel",
    "ai_place_svg",
    "export",
];

fn mut_tool<T: JsonSchema>(name: &str, description: &str, idempotent: bool) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: tool_input_schema_for::<T>(),
        annotations: Some(ToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(DESTRUCTIVE_TOOLS.contains(&name)),
            idempotent_hint: Some(idempotent),
            open_world_hint: Some(false),
            ..Default::default()
        }),
    }
}

#[allow(clippy::too_many_lines)]
fn build_all_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        // Reading, checking, diffing & diagnostics
        mut_tool::<OpenFigureArgs>(
            "open_figure",
            "Opens a single- or multi-artboard .ai or .pdf figure headlessly into the bounded session cache and returns a handle + per-artboard summary.",
            true,
        ),
        mut_tool::<HandleOnlyArgs>(
            "close_figure",
            "Closes an open figure handle and frees cached DOM/preview memory immediately.",
            true,
        ),
        ro_tool::<CheckComplianceArgs>(
            "check_compliance",
            "Checks an open figure against a journal profile (dimensions, fonts, Symbol/tofu, minus signs, 2x2 SVD strokes/scaling, image & effects DPI, CVD CIEDE2000, panel labels), ignoring pasteboard scratch items.",
        ),
        ro_tool::<BatchCheckArgs>(
            "batch_check",
            "Runs parallel lock-free rayon compliance checks over all .ai/.pdf figures in a folder, returning a Markdown table and structured JSON.",
        ),
        ro_tool::<DiffFiguresArgs>(
            "diff_figures",
            "Computes semantic structural deltas (fonts, sizes, strokes, panel PPI, blake3 raster integrity) and a visual SSIM diff PNG between two .ai/.pdf files or handles.",
        ),
        ro_tool::<RenderPreviewArgs>(
            "render_preview",
            "Renders a supersampled PNG preview (Content::image), optionally cropped in ArtboardMm and annotated with numbered callout badges (`findings`, `panels`, or `diff`).",
        ),
        ro_tool::<GetProfileArgs>(
            "get_profile",
            "Lists journal profiles when `id` is omitted, or returns a resolved journal profile and variant specification.",
        ),
        ro_tool::<DoctorArgs>(
            "doctor",
            "Reports environment readiness: VectorCraft status, pure-Rust PDF fallback, Ghostscript, Illustrator reachability, and genuine vs metric-fallback scientific fonts.",
        ),
        // Headless submission & plans
        mut_tool::<FixForSubmissionArgs>(
            "fix_for_submission",
            "Applies Option B compliance fixes on an in-memory copy (enforcing genuine target fonts), runs ICC/PDF/LZW-Predictor-2 TIFF finishing, and writes provenance.json while leaving the master .ai untouched.",
            true,
        ),
        mut_tool::<FinishOutputArgs>(
            "finish_output",
            "Standalone headless finishing on an exported PDF: font embedding through Ghostscript when it is installed, lopdf verification, LZW Predictor=2 TIFF/PNG rasterization, and max_file_size_mb check.",
            true,
        ),
        mut_tool::<SaveFixPlanArgs>(
            "save_fix_plan",
            "Atomically writes a portable `.figmend-plan.json` (with discrete + fuzzy cross-engine Locators) for an Illustrator collaborator.",
            true,
        ),
        mut_tool::<SaveDraftArgs>(
            "save_draft",
            "Experimental safety-gated `.vc-draft.ai` writer (requires >= 98% corpus round-trip gate and zero unsupported live effects; never overwrites master).",
            true,
        ),
        // Panels & closed-loop Option A/B
        mut_tool::<CreateLayoutArgs>(
            "create_layout",
            "Computes a journal-compliant single/1.5/double-column panel grid layout with slot bounds, panel labels, and optional ready-to-import .mplstyle / ggplot2 templates.",
            true,
        ),
        mut_tool::<PlacePanelArgs>(
            "place_panel",
            "Inspects a plot PDF/SVG headlessly first, places and embeds it into an Illustrator panel slot with __FIGMEND_V1__ provenance, and reports scaled font/stroke sizes + Option A/B guidance.",
            false,
        ),
        mut_tool::<PanelInspectArgs>(
            "panel_inspect",
            "Reports per-panel font ranges by role, thinnest stroke, raster PPI, annotations, and Option A/B recommendations; optionally records source_file/script and writes .mplstyle / ggplot2 / Prism specs.",
            true,
        ),
        mut_tool::<ReplacePanelArgs>(
            "replace_panel",
            "Closed-loop Option A: checkpoints state, embeds a re-exported plot aligned to the old panel's inner axes box, transfers is_annotation items, and removes old artwork in one batch.",
            false,
        ),
        mut_tool::<NormalizePanelArgs>(
            "normalize_panel",
            "Option B in one batch: strips opaque white background boxes, consolidates collinear split text, transcodes Symbol glyphs safely, sets fonts/sizes by role, raises thin strokes, and records/reapplies fixes.",
            false,
        ),
        // Illustrator live editing
        mut_tool::<AiAttachArgs>(
            "ai_attach",
            "Attaches to an open or disk .ai document in Illustrator, creates a write-once .figmend-orig.ai backup, tags on-artboard items via item.note, and dumps the normalized FigureModel in 1 call.",
            true,
        ),
        mut_tool::<AiFixComplianceArgs>(
            "fix_compliance",
            "Plans and preflights all journal compliance fixes (column resize, Symbol->Unicode transcoding, minus signs, rasterEffectSettings DPI, min stroke, optional vector CVD remap) and applies them in one Illustrator batch.",
            false,
        ),
        mut_tool::<ApplyOpsArgs>(
            "apply_ops",
            "Preflights and executes an explicit batch of backend-neutral operations in Illustrator in one call.",
            false,
        ),
        mut_tool::<ApplyPlanArgs>(
            "apply_plan",
            "Pulls a fresh Illustrator dump, resolves all cross-engine Locators in Rust (aborting with zero mutations on missing/ambiguous targets), applies the collaborator plan in one batch, and re-checks.",
            false,
        ),
        mut_tool::<HandleOnlyArgs>(
            "ai_refresh",
            "Re-dumps the active Illustrator document into the cached handle after manual user edits.",
            true,
        ),
        mut_tool::<HandleOnlyArgs>(
            "undo",
            "Deterministically reverts the last Illustrator batch using recorded inverse operations or pre-batch structural .ai checkpoints (never overflowing app.undo()).",
            false,
        ),
        mut_tool::<AiExportArgs>(
            "export",
            "Exports an Illustrator-attached figure to PDF, EPS, LZW-Predictor-2 TIFF, PNG, SVG, or .ai copy (never overwriting original unless flagged), verifying max_file_size_mb and writing provenance.json.",
            true,
        ),
        // AI-SVG cleanup & import
        mut_tool::<CleanupSvgServiceArgs>(
            "cleanup_svg",
            "Detects AI-SVG pathologies and runs the live-text-preserving 5-stage cleanup pipeline (`normalize`, `repair_text`, `restructure`, `dedupe_styles`, `simplify_paths`) verified via resvg SSIM.",
            true,
        ),
        mut_tool::<AiPlaceSvgArgs>(
            "ai_place_svg",
            "Imports a cleaned live-text SVG into Illustrator at target artboard bounds as editable artwork.",
            false,
        ),
        // gated raster-to-vector
        ro_tool::<ClassifyRastersArgs>(
            "classify_rasters",
            "Lists every raster image on an artboard with its suggested class (`data_image`, `plot_as_image`, `line_art`), effective PPI, and profile DPI compliance.",
        ),
        mut_tool::<ConfirmClassArgs>(
            "confirm_class",
            "Records explicit user confirmation of a raster image's class in session state and NotePayload (required before `trace_image`).",
            true,
        ),
        mut_tool::<TraceImageArgs>(
            "trace_image",
            "Traces one user-confirmed `line_art` raster image into cleaned vector paths verified by SSIM and logged in provenance (strictly refuses `data_image` micrographs/blots/gels).",
            true,
        ),
    ]
}
