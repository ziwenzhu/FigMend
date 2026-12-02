use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use figmend_pdf::{
    AiCompatibility, PdfRenderOptions, RasterExportReport, RenderedPage, TiffExportOptions,
    detect_ai_compatibility, export_pdf_page_to_tiff, inspect_pdf_bytes, render_pdf_page,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;

use crate::in_process::{map_pdf_err, panic_payload_to_string, parse_vc_artboards};
use crate::types::{
    VcArtboardSummary, VcBatchRequest, VcBatchResult, VcError, VcExecutionEngine, VcHeadlessDriver,
    VcInspectionResult,
};

/// MCP revision negotiated with `vectorcraft-cli mcp --headless`.
pub const VC_MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// Maximum newline-delimited JSON-RPC response line accepted from `vectorcraft-cli` (16 MiB,
/// matching `vectorcraft_mcp::server::MAX_LINE_BYTES`).
/// A `doc_inspect` reply for a figure with many embedded plots runs to tens of megabytes.
pub const MAX_RPC_LINE_BYTES: usize = 256 * 1024 * 1024;

/// Configuration for launching `vectorcraft-cli --safe-mode mcp --headless` (or a test mock).
#[derive(Clone, Debug)]
pub struct VcCliCommandSpec {
    pub program: PathBuf,
    /// Arguments passed to spawn the headless MCP stdio server
    /// (default: `["--safe-mode", "mcp", "--headless"]`).
    pub mcp_args: Vec<String>,
    /// Arguments passed when probing CLI version (default: `["--version"]`).
    pub version_args: Vec<String>,
    pub timeout: Duration,
}

impl VcCliCommandSpec {
    pub fn standard(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            mcp_args: vec![
                "--safe-mode".to_string(),
                "mcp".to_string(),
                "--headless".to_string(),
            ],
            version_args: vec!["--version".to_string()],
            timeout: Duration::from_secs(20),
        }
    }
}

/// Discover `vectorcraft-cli` (`vectorcraft-cli.exe` on Windows, `vectorcraft-cli` on Unix)
/// via `FIGMEND_VC_CLI`, `PATH`, or the folder the Windows installer uses.
pub fn discover_vectorcraft_cli() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os("FIGMEND_VC_CLI") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }

    let names: &[&str] = if cfg!(windows) {
        &["vectorcraft-cli.exe", "vectorcraft-cli"]
    } else {
        &["vectorcraft-cli"]
    };

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for &name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    // Where VectorCraft's Windows installer puts it (it does not add itself to PATH).
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        let installed = PathBuf::from(local)
            .join("Programs")
            .join("ArtCraft")
            .join("VectorCraft")
            .join("vectorcraft-cli.exe");
        if installed.is_file() {
            return Some(installed);
        }
    }

    None
}

/// Persistent warm `vectorcraft-cli --safe-mode mcp --headless` child process managed by
/// [`SubprocessVcBackend`].
///
/// Negotiates MCP `initialize` + `notifications/initialized` once when spawned and reuses the
/// same stdio session across sequential calls, with `kill_on_drop(true)` preventing orphan
/// processes.
#[derive(Debug)]
pub struct WarmVcDaemon {
    session: McpSubprocessSession,
    spawn_generation: u64,
}

impl WarmVcDaemon {
    pub async fn spawn(spec: &VcCliCommandSpec, spawn_generation: u64) -> Result<Self, VcError> {
        let session = McpSubprocessSession::spawn(spec).await?;
        Ok(Self {
            session,
            spawn_generation,
        })
    }

    /// Non-blocking health check returning `true` when the child process is still running.
    pub fn is_alive(&mut self) -> bool {
        self.session.is_alive()
    }

    /// OS process ID of the warm child process, if active.
    pub fn pid(&self) -> Option<u32> {
        self.session.pid()
    }

    /// Monotonic 1-based generation counter incremented on each spawn/respawn.
    pub fn spawn_generation(&self) -> u64 {
        self.spawn_generation
    }

    pub fn session_mut(&mut self) -> &mut McpSubprocessSession {
        &mut self.session
    }

    /// Terminate the warm daemon child process immediately.
    pub async fn kill(&mut self) -> std::io::Result<()> {
        self.session.kill().await
    }
}

/// Subprocess VectorCraft headless backend (`SubprocessVcBackend`).
///
/// Maintains a persistent `Arc<tokio::sync::Mutex<Option<WarmVcDaemon>>>` driving
/// `vectorcraft-cli --safe-mode mcp --headless` over newline-delimited JSON-RPC 2.0
/// (`initialize` + `notifications/initialized` negotiated once on spawn, reused across sequential
/// calls with automatic health check, transparent respawn if the child process exits/errors, and
/// `kill_on_drop(true)`).
///
/// When `vectorcraft-cli` is not installed (or when `prefer_pdf_for_compatible` is `true` and
/// a `.pdf`/`.ai` file has a valid PDF stream), `SubprocessVcBackend` seamlessly delegates
/// inspection, supersampled `hayro` rendering, `moxcms` ICC conversion, and `LZW` `Predictor = 2`
/// TIFF export to pure-Rust `figmend-pdf`.
#[derive(Clone, Debug)]
pub struct SubprocessVcBackend {
    cli_spec: Option<VcCliCommandSpec>,
    /// When `true`, PDF and PDF-compatible `.ai` inspection/rendering runs directly in pure-Rust
    /// `figmend-pdf` without spawning a child process unless private `.ai` parsing or `command.batch`
    /// mutation is needed.
    pub prefer_pdf_for_compatible: bool,
    /// Open files from their PDF page (`document.open` with `editingData: false`) and not
    /// from the editor's private copy, which is VectorCraft's default for a `.ai`.
    ///
    /// The page is what defines how a figure looks. Read from Illustrator's private data,
    /// eight real figures came out with a lost arrowhead, black text as #231F20 and 4 to 30
    /// times more differing pixels than when read from the page.
    pub open_from_pdf_page: bool,
    daemon: Arc<AsyncMutex<Option<WarmVcDaemon>>>,
    spawn_counter: Arc<AtomicU64>,
}

impl Default for SubprocessVcBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SubprocessVcBackend {
    pub fn new() -> Self {
        // A file with a PDF part is read by FigMend's own reader, as it is when VectorCraft is
        // not installed: finding VectorCraft must not change what `check` reports. VectorCraft
        // reads only files that have no PDF part, and runs fixes (`vc_plan`).
        Self::with_cli_spec(
            discover_vectorcraft_cli().map(VcCliCommandSpec::standard),
            true,
        )
    }

    /// Construct with an explicit CLI specification (useful for custom installs or mock JSON-RPC tests).
    pub fn with_cli_spec(spec: Option<VcCliCommandSpec>, prefer_pdf_for_compatible: bool) -> Self {
        Self {
            cli_spec: spec,
            prefer_pdf_for_compatible,
            open_from_pdf_page: false,
            daemon: Arc::new(AsyncMutex::new(None)),
            spawn_counter: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn cli_spec(&self) -> Option<&VcCliCommandSpec> {
        self.cli_spec.as_ref()
    }

    /// Access the shared persistent warm daemon mutex handle.
    pub fn daemon_handle(&self) -> &Arc<AsyncMutex<Option<WarmVcDaemon>>> {
        &self.daemon
    }

    /// Total number of warm daemon processes spawned by this backend instance.
    pub fn daemon_spawn_count(&self) -> u64 {
        self.spawn_counter.load(Ordering::SeqCst)
    }

    /// OS PID of the currently active warm daemon child process, if spawned and alive.
    pub async fn warm_daemon_pid(&self) -> Option<u32> {
        let mut guard = self.daemon.lock().await;
        let daemon = guard.as_mut()?;
        if daemon.is_alive() {
            daemon.pid()
        } else {
            *guard = None;
            None
        }
    }

    /// Explicitly terminate and drop the cached warm daemon process, if any.
    pub async fn shutdown_daemon(&self) {
        let mut guard = self.daemon.lock().await;
        if let Some(mut d) = guard.take() {
            let _ = d.kill().await;
        }
    }

    /// Probe `vectorcraft-cli --version` asynchronously without failing when absent.
    pub async fn probe_cli_version(&self) -> Option<String> {
        let spec = self.cli_spec.as_ref()?;
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.version_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let out = tokio::time::timeout(Duration::from_secs(5), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    /// Open `figure_path` in the persistent warm `vectorcraft-cli mcp --headless` daemon session,
    /// execute an atomic `command_batch` (or engine `command.batch`), and optionally export to
    /// `export_path`. Automatically health-checks and transparently respawns if the child exited
    /// or crashed mid-session.
    pub async fn run_mcp_batch_session(
        &self,
        figure_path: Option<&Path>,
        batch: &VcBatchRequest,
        use_engine_command_dot_batch: bool,
        export_path: Option<&Path>,
    ) -> Result<VcBatchResult, VcError> {
        let spec = self.cli_spec.as_ref().ok_or(VcError::CliNotFound)?;
        let mut guard = self.daemon.lock().await;
        let (daemon, was_reused) =
            ensure_live_daemon(&mut guard, spec, &self.spawn_counter).await?;

        match execute_batch_in_session(
            daemon.session_mut(),
            self.open_from_pdf_page,
            figure_path,
            batch,
            use_engine_command_dot_batch,
            export_path,
        )
        .await
        {
            Ok(res) => Ok(res),
            Err(err) => {
                let child_died =
                    !daemon.is_alive() || matches!(err, VcError::Io(_) | VcError::Timeout { .. });
                if child_died {
                    if let Some(mut dead) = guard.take() {
                        let _ = dead.kill().await;
                    }
                    if was_reused {
                        let next_gen = self.spawn_counter.fetch_add(1, Ordering::SeqCst) + 1;
                        let mut fresh = WarmVcDaemon::spawn(spec, next_gen).await?;
                        let retry_res = execute_batch_in_session(
                            fresh.session_mut(),
                            self.open_from_pdf_page,
                            figure_path,
                            batch,
                            use_engine_command_dot_batch,
                            export_path,
                        )
                        .await;
                        if retry_res.is_ok() || fresh.is_alive() {
                            *guard = Some(fresh);
                        }
                        return retry_res;
                    }
                }
                Err(err)
            }
        }
    }

    /// Inspect a file via the persistent warm `vectorcraft-cli mcp --headless` daemon (`open_file` +
    /// `doc_inspect`), falling back seamlessly to pure-Rust `figmend-pdf` when `vectorcraft-cli` is
    /// absent or when `prefer_pdf_for_compatible` is enabled on a PDF-compatible file.
    pub async fn inspect_async(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
    ) -> Result<VcInspectionResult, VcError> {
        let ai_compat = detect_ai_compatibility(bytes);
        let is_pdf_compatible = !matches!(ai_compat, AiCompatibility::NeedsIllustratorOrVc { .. });

        if (!self.prefer_pdf_for_compatible || !is_pdf_compatible)
            && let Some(spec) = &self.cli_spec
        {
            let temp_holder;
            let file_path = match source_path.filter(|p| p.is_file()) {
                Some(p) => p.to_path_buf(),
                None => {
                    let suffix = source_path
                        .and_then(|p| p.extension())
                        .and_then(|e| e.to_str())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_else(|| ".ai".to_string());
                    let mut tmp = tempfile::Builder::new().suffix(&suffix).tempfile()?;
                    std::io::Write::write_all(&mut tmp, bytes)?;
                    let p = tmp.path().to_path_buf();
                    temp_holder = tmp;
                    let _ = &temp_holder;
                    p
                }
            };

            let mut guard = self.daemon.lock().await;
            let (daemon, was_reused) =
                ensure_live_daemon(&mut guard, spec, &self.spawn_counter).await?;

            let inspect_pair = match execute_inspect_in_session(
                daemon.session_mut(),
                self.open_from_pdf_page,
                &file_path,
            )
            .await
            {
                Ok(pair) => pair,
                Err(err) => {
                    let child_died = !daemon.is_alive()
                        || matches!(err, VcError::Io(_) | VcError::Timeout { .. });
                    if child_died {
                        if let Some(mut dead) = guard.take() {
                            let _ = dead.kill().await;
                        }
                        if was_reused {
                            let next_gen = self.spawn_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            let mut fresh = WarmVcDaemon::spawn(spec, next_gen).await?;
                            let retry = execute_inspect_in_session(
                                fresh.session_mut(),
                                self.open_from_pdf_page,
                                &file_path,
                            )
                            .await;
                            if retry.is_ok() || fresh.is_alive() {
                                *guard = Some(fresh);
                            }
                            retry?
                        } else {
                            return Err(err);
                        }
                    } else {
                        return Err(err);
                    }
                }
            };
            drop(guard);

            let (warnings, vc_json) = inspect_pair;
            let artboards = parse_vc_artboards(&vc_json);
            let pdf_report = if is_pdf_compatible {
                inspect_pdf_bytes(bytes).ok()
            } else {
                None
            };

            return Ok(VcInspectionResult {
                engine: VcExecutionEngine::VectorCraftSubprocess,
                file_blake3: blake3::hash(bytes).to_hex().to_string(),
                ai_compatibility: ai_compat,
                artboards,
                pdf_report,
                vc_inspect_json: Some(vc_json),
                import_warnings: warnings,
            });
        }

        // Seamless pure-Rust `figmend-pdf` fallback when `vectorcraft-cli` is not installed
        // or `prefer_pdf_for_compatible` is active.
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
    }
}

async fn ensure_live_daemon<'a>(
    guard: &'a mut Option<WarmVcDaemon>,
    spec: &VcCliCommandSpec,
    spawn_counter: &AtomicU64,
) -> Result<(&'a mut WarmVcDaemon, bool), VcError> {
    let mut was_reused = false;
    if let Some(existing) = guard.as_mut() {
        if existing.is_alive() {
            was_reused = true;
        } else {
            *guard = None;
        }
    }
    if guard.is_none() {
        let next_gen = spawn_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let fresh = WarmVcDaemon::spawn(spec, next_gen).await?;
        *guard = Some(fresh);
    }
    Ok((guard.as_mut().expect("warm daemon populated"), was_reused))
}

/// Opens `path` as the active document, from its PDF page when `from_pdf_page` is set.
async fn open_document(
    session: &mut McpSubprocessSession,
    path: &Path,
    from_pdf_page: bool,
) -> Result<Value, VcError> {
    let path = path.display().to_string();
    if from_pdf_page {
        session
            .call_tool(
                "run_command",
                json!({
                    "command": "document.open",
                    "params": { "path": path, "editingData": false },
                }),
            )
            .await
    } else {
        session
            .call_tool("open_file", json!({ "path": path }))
            .await
    }
}

async fn execute_batch_in_session(
    session: &mut McpSubprocessSession,
    from_pdf_page: bool,
    figure_path: Option<&Path>,
    batch: &VcBatchRequest,
    use_engine_command_dot_batch: bool,
    export_path: Option<&Path>,
) -> Result<VcBatchResult, VcError> {
    if let Some(path) = figure_path {
        open_document(session, path, from_pdf_page).await?;
    }

    let batch_val = if use_engine_command_dot_batch {
        session
            .call_tool(
                "run_command",
                json!({
                    "command": "command.batch",
                    "params": batch.to_engine_command_batch_params(),
                }),
            )
            .await?
    } else {
        session
            .call_tool("command_batch", batch.to_mcp_command_batch_args())
            .await?
    };

    if let Some(out) = export_path {
        session
            .call_tool("export", json!({ "path": out.display().to_string() }))
            .await?;
    }

    let results = batch_val
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let completed = batch_val
        .get("completed")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(results.len());
    let failed = batch_val.get("failed").and_then(Value::as_u64).unwrap_or(0) as usize;

    Ok(VcBatchResult {
        completed,
        failed,
        results,
        engine: VcExecutionEngine::VectorCraftSubprocess,
    })
}

async fn execute_inspect_in_session(
    session: &mut McpSubprocessSession,
    from_pdf_page: bool,
    file_path: &Path,
) -> Result<(Vec<String>, Value), VcError> {
    let open_val = open_document(session, file_path, from_pdf_page).await?;
    let warnings = open_val
        .get("warnings")
        .or_else(|| open_val.get("importWarnings"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let vc_json = session.call_tool("doc_inspect", json!({})).await?;
    Ok((warnings, vc_json))
}

impl VcHeadlessDriver for SubprocessVcBackend {
    fn backend_name(&self) -> &'static str {
        if self.cli_spec.is_some() {
            "vectorcraft-subprocess"
        } else {
            "subprocess-pdf-fallback"
        }
    }

    fn inspect_bytes(
        &self,
        bytes: &[u8],
        source_path: Option<&Path>,
    ) -> Result<VcInspectionResult, VcError> {
        catch_unwind(AssertUnwindSafe(|| {
            run_sync_or_block_in_place(self.inspect_async(bytes, source_path))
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
            let ai_compat = detect_ai_compatibility(bytes);
            if let AiCompatibility::NeedsIllustratorOrVc { reason } = ai_compat
                && self.cli_spec.is_none()
            {
                return Err(VcError::NeedsIllustrator {
                    path: source_path
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| PathBuf::from("<memory.ai>")),
                    reason,
                });
            }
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

/// Active newline-delimited JSON-RPC 2.0 stdio client session driving `vectorcraft-cli mcp --headless`
/// (or any AsyncRead + AsyncWrite duplex transport in tests).
pub struct McpSubprocessSession {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: u64,
    timeout: Duration,
}

impl std::fmt::Debug for McpSubprocessSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpSubprocessSession")
            .field("pid", &self.child.id())
            .field("next_id", &self.next_id)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl McpSubprocessSession {
    pub async fn spawn(spec: &VcCliCommandSpec) -> Result<Self, VcError> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.mcp_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(VcError::Io)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| VcError::Io(std::io::Error::other("failed to capture child stdin")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| VcError::Io(std::io::Error::other("failed to capture child stdout")))?;

        let mut session = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            timeout: spec.timeout,
        };

        session.initialize().await?;
        Ok(session)
    }

    /// Non-blocking health check returning `true` if the child process has not exited.
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// OS process ID of the running child process, if still active.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Terminate the child process immediately.
    pub async fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill().await
    }

    async fn initialize(&mut self) -> Result<(), VcError> {
        let _init = self
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": VC_MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "figmend-vc",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;

        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        let mut line = serde_json::to_string(&notif)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value, VcError> {
        let result = self
            .send_request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let first_text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str);

        if is_error {
            return Err(VcError::ToolError {
                tool: name.to_string(),
                message: first_text.unwrap_or("unknown MCP tool error").to_string(),
            });
        }

        if let Some(txt) = first_text {
            if let Ok(parsed) = serde_json::from_str::<Value>(txt) {
                return Ok(parsed);
            }
            return Ok(Value::String(txt.to_string()));
        }

        Ok(result)
    }

    pub async fn send_request(&mut self, method: &str, params: Value) -> Result<Value, VcError> {
        let req_id = self.next_id;
        self.next_id += 1;

        let req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');

        let timeout_ms = self.timeout.as_millis() as u64;
        let timeout_dur = self.timeout;

        tokio::time::timeout(timeout_dur, async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await?;

            let mut resp_line = Vec::new();
            loop {
                resp_line.clear();
                let n = self.stdout.read_until(b'\n', &mut resp_line).await?;
                if n == 0 {
                    return Err(VcError::Io(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "vectorcraft-cli closed stdout before replying",
                    )));
                }
                if resp_line.len() > MAX_RPC_LINE_BYTES {
                    return Err(VcError::JsonRpc {
                        code: -32600,
                        message: "response line exceeded 16 MiB cap".to_string(),
                    });
                }
                let msg: Value = serde_json::from_slice(&resp_line)?;
                // Skip asynchronous notifications (`notifications/progress`, `notifications/message`)
                if msg.get("id").is_none() {
                    continue;
                }
                if msg.get("id").and_then(Value::as_u64) != Some(req_id) {
                    continue;
                }
                if let Some(err_obj) = msg.get("error") {
                    let code = err_obj
                        .get("code")
                        .and_then(Value::as_i64)
                        .unwrap_or(-32603);
                    let message = err_obj
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("JSON-RPC error")
                        .to_string();
                    return Err(VcError::JsonRpc { code, message });
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        })
        .await
        .map_err(|_| VcError::Timeout { timeout_ms })?
    }
}

/// Drive JSON-RPC 2.0 over any in-memory `AsyncRead + AsyncWrite` duplex stream (used by tests to
/// verify the exact `initialize` -> `notifications/initialized` -> `tools/call` `command_batch` &
/// `command.batch` wire protocol without requiring `vectorcraft-cli` installed on the host).
pub async fn run_batch_over_duplex<R, W>(
    reader: R,
    mut writer: W,
    figure_path: Option<&Path>,
    batch: &VcBatchRequest,
    use_engine_command_dot_batch: bool,
) -> Result<VcBatchResult, VcError>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf_reader = BufReader::new(reader);
    let mut next_id = 1u64;

    async fn rpc_call<R2, W2>(
        reader: &mut BufReader<R2>,
        writer: &mut W2,
        next_id: &mut u64,
        method: &str,
        params: Value,
    ) -> Result<Value, VcError>
    where
        R2: tokio::io::AsyncRead + Unpin,
        W2: tokio::io::AsyncWrite + Unpin,
    {
        let id = *next_id;
        *next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut s = serde_json::to_string(&req)?;
        s.push('\n');
        writer.write_all(s.as_bytes()).await?;
        writer.flush().await?;

        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                return Err(VcError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "EOF on duplex MCP stream",
                )));
            }
            let msg: Value = serde_json::from_str(&line)?;
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                return Err(VcError::JsonRpc {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(-32603),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .to_string(),
                });
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    rpc_call(
        &mut buf_reader,
        &mut writer,
        &mut next_id,
        "initialize",
        json!({
            "protocolVersion": VC_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "figmend-vc", "version": env!("CARGO_PKG_VERSION") }
        }),
    )
    .await?;

    let mut notif = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }))?;
    notif.push('\n');
    writer.write_all(notif.as_bytes()).await?;
    writer.flush().await?;

    if let Some(p) = figure_path {
        let res = rpc_call(
            &mut buf_reader,
            &mut writer,
            &mut next_id,
            "tools/call",
            json!({
                "name": "open_file",
                "arguments": { "path": p.display().to_string() }
            }),
        )
        .await?;
        check_tool_reply("open_file", &res)?;
    }

    let tool_args = if use_engine_command_dot_batch {
        json!({
            "name": "run_command",
            "arguments": {
                "command": "command.batch",
                "params": batch.to_engine_command_batch_params(),
            }
        })
    } else {
        json!({
            "name": "command_batch",
            "arguments": batch.to_mcp_command_batch_args(),
        })
    };
    let tool_name = if use_engine_command_dot_batch {
        "run_command"
    } else {
        "command_batch"
    };
    let raw_reply = rpc_call(
        &mut buf_reader,
        &mut writer,
        &mut next_id,
        "tools/call",
        tool_args,
    )
    .await?;
    let parsed = check_tool_reply(tool_name, &raw_reply)?;

    let results = parsed
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let completed = parsed
        .get("completed")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(results.len());
    let failed = parsed.get("failed").and_then(Value::as_u64).unwrap_or(0) as usize;

    Ok(VcBatchResult {
        completed,
        failed,
        results,
        engine: VcExecutionEngine::VectorCraftSubprocess,
    })
}

fn check_tool_reply(tool: &str, result: &Value) -> Result<Value, VcError> {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let txt = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str);
    if is_error {
        return Err(VcError::ToolError {
            tool: tool.to_string(),
            message: txt.unwrap_or("tool error").to_string(),
        });
    }
    if let Some(t) = txt
        && let Ok(v) = serde_json::from_str::<Value>(t)
    {
        return Ok(v);
    }
    Ok(result.clone())
}

fn run_sync_or_block_in_place<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // Spawn onto a dedicated OS thread if inside a single-threaded current_thread runtime
        // where `block_in_place` would panic.
        std::thread::scope(|s| {
            s.spawn(|| handle.block_on(fut))
                .join()
                .expect("worker thread")
        })
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio current_thread runtime");
        rt.block_on(fut)
    }
}
