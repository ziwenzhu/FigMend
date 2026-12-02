#![deny(clippy::print_stdout)]
//! Adobe Illustrator ExtendScript & native OS transport bridge for FigMend.
//!
//! Embeds a single static, linted ECMAScript 3 script (`bridge.jsx`) via `include_str!("bridge.jsx")`
//! and exchanges UTF-8 JSON requests and responses through temporary files so scientific Unicode
//! symbols (`μ`, `±`, `°`, `Δ`, `−`) never corrupt across Windows-1252 or MacRoman codepages.

pub mod error;
pub mod es3_lint;
pub mod model_adapter;
pub mod note;
pub mod protocol;
pub mod transport;

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use figmend_model::{BackendOp, FigureModel};
use serde::Deserialize;
use tempfile::{Builder as TempBuilder, TempDir};

pub use error::BridgeError;
pub use es3_lint::{Es3Violation, validate_bridge_jsx_invariants, validate_es3_source};
pub use model_adapter::{
    AppliedModelBatch, UndoPlan, apply_batch_deltas_to_model, backend_ops_to_batch_request,
    compute_undo_plan, dump_to_figure_model, extract_locator_candidates, resolve_locator_to_id,
    validate_op_locators,
};
pub use note::{DecodedNote, NOTE_MARKER, NotePayload, decode_note, encode_note, merge_note_str};
pub use protocol::{
    ApplyBatchRequest, ApplyBatchResult, ArtboardDump, AttachOptions, AttachOrDumpResponse,
    BatchOp, BatchRequest, ChangedItemSummary, ColorDump, DocumentDump, DocumentFingerprint,
    ExpectedDocument, ExportFormat, GroupDump, ImageDump, ImageKind, ItemMoveSpec, MM_PER_PT,
    NormalizedRectMm, PT_PER_MM, PanelLabelSpec, PreflightIssue, ProbeStatus, RgbColorMapping,
    SpanFontUpdate, StrokeDump, TextConsolidationGroup, TextFrameDump, TextRunDump,
    matrix_singular_values, normalize_illustrator_rect_mm,
};
pub use transport::mock::{MockDocumentState, MockIllustratorTransport, MockStroke, MockTextFrame};
pub use transport::{DefaultPlatformTransport, IllustratorTransport, UnsupportedPlatformTransport};

/// Embedded static 1999 ECMAScript 3 Illustrator ExtendScript harness.
pub const BRIDGE_JSX: &str = include_str!("bridge.jsx");

/// Process-wide serialization lock preventing concurrent ExtendScript execution in single-threaded Illustrator.
static ILLUSTRATOR_CALL_LOCK: Mutex<()> = Mutex::new(());

/// Compares two document paths the way the bridge script does: case-insensitively and
/// without regard to slash direction.
fn same_document_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    norm(a) == norm(b)
}

/// High-level Illustrator bridge managing private UTF-8 exchange files, write-once original backups,
/// process-wide call serialization, and two-phase Preflight -> Apply execution.
pub struct IllustratorBridge<T: IllustratorTransport = DefaultPlatformTransport> {
    transport: T,
    work_dir: TempDir,
    jsx_path: PathBuf,
    /// Document every following batch and dump must be addressed to (see
    /// [`Self::pin_expected_document`]).
    expected_document: std::sync::Mutex<Option<protocol::ExpectedDocument>>,
}

impl<T: IllustratorTransport + std::fmt::Debug> std::fmt::Debug for IllustratorBridge<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IllustratorBridge")
            .field("transport", &self.transport)
            .field("jsx_path", &self.jsx_path)
            .finish_non_exhaustive()
    }
}

impl IllustratorBridge<DefaultPlatformTransport> {
    /// Creates an `IllustratorBridge` backed by the native OS transport
    /// (`WindowsComTransport` on Windows, `MacOsAppleEventsTransport` on macOS).
    pub fn new_native() -> Result<Self, BridgeError> {
        Self::with_transport(DefaultPlatformTransport::default())
    }
}

impl<T: IllustratorTransport> IllustratorBridge<T> {
    /// Creates an `IllustratorBridge` with an explicit transport (such as `MockIllustratorTransport`),
    /// materializing the UTF-8 `bridge.jsx` inside a private temp directory.
    pub fn with_transport(transport: T) -> Result<Self, BridgeError> {
        let work_dir = TempBuilder::new().prefix("figmend-ai-").tempdir()?;
        let jsx_path = work_dir.path().join("bridge.jsx");
        std::fs::write(&jsx_path, BRIDGE_JSX.as_bytes())?;
        Ok(Self {
            transport,
            work_dir,
            jsx_path,
            expected_document: std::sync::Mutex::new(None),
        })
    }

    /// Names the document the following calls are meant for, by its path on disk (`None` for
    /// an untitled document, which cannot be told apart and is therefore not checked).
    ///
    /// Batches run on whatever document is frontmost in Illustrator. With two similar files
    /// open, a batch planned for one would otherwise edit the other; once a document is pinned,
    /// the bridge's preflight refuses with `DOCUMENT_MISMATCH` before anything is changed.
    pub fn pin_expected_document(&self, doc_path: Option<&Path>) {
        let expected = doc_path.map(|p| protocol::ExpectedDocument {
            doc_name: None,
            doc_path: Some(p.to_string_lossy().into_owned()),
        });
        *self
            .expected_document
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = expected;
    }

    fn pinned_document(&self) -> Option<protocol::ExpectedDocument> {
        self.expected_document
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Reference to the underlying `IllustratorTransport`.
    #[must_use]
    pub const fn transport(&self) -> &T {
        &self.transport
    }

    /// Attaches to an Illustrator document (opening `opts.open_path` if supplied), creates a
    /// write-once `<stem>.figmend-orig.ai` backup if none exists, tags untagged on-artboard items,
    /// computes `blake3` digests for placed raster files, and returns the multi-artboard `DocumentDump`.
    pub fn attach(&self, opts: AttachOptions) -> Result<DocumentDump, BridgeError> {
        let mut backup_path = None;
        if opts.create_write_once_backup
            && let Some(open_path) = &opts.open_path
            && open_path.exists()
        {
            backup_path = Some(ensure_write_once_backup(open_path)?);
        }

        let wire = protocol::WireRequest {
            command: "attach".to_owned(),
            open_path: opts
                .open_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            skip_pasteboard: Some(opts.skip_pasteboard),
            tag_items: Some(opts.tag_items),
            include_filled_paths: Some(opts.include_filled_paths),
            check_fonts: Vec::new(),
            expected_document: None,
            expected_fingerprint: None,
            ops: Vec::new(),
            dry_run: None,
            redraw_at_end: None,
        };

        let raw_val = self.exchange_json(&wire)?;
        let mut dump = parse_dump_response(raw_val)?;

        if backup_path.is_none()
            && opts.create_write_once_backup
            && let Some(doc_path_str) = &dump.document_path
        {
            let doc_path = Path::new(doc_path_str);
            if doc_path.exists() {
                backup_path = Some(ensure_write_once_backup(doc_path)?);
            }
        }
        dump.backup_path = backup_path;
        populate_image_blake3_hashes(&mut dump.images);
        Ok(dump)
    }

    /// Re-dumps the active Illustrator document without creating backups or mutating item notes.
    pub fn dump(&self, skip_pasteboard: bool) -> Result<DocumentDump, BridgeError> {
        let wire = protocol::WireRequest {
            command: "dump".to_owned(),
            open_path: None,
            skip_pasteboard: Some(skip_pasteboard),
            tag_items: Some(false),
            include_filled_paths: Some(false),
            check_fonts: Vec::new(),
            expected_document: None,
            expected_fingerprint: None,
            ops: Vec::new(),
            dry_run: None,
            redraw_at_end: None,
        };
        let raw_val = self.exchange_json(&wire)?;
        let mut dump = parse_dump_response(raw_val)?;
        // A dump describes whichever document is frontmost. If that is not the pinned one, the
        // caller would store another file's contents under this handle.
        if let Some(expected_path) = self.pinned_document().and_then(|e| e.doc_path)
            && let Some(actual_path) = &dump.document_path
            && !same_document_path(&expected_path, actual_path)
        {
            return Err(BridgeError::ScriptRuntime {
                code: "DOCUMENT_MISMATCH".to_owned(),
                message: format!(
                    "the frontmost Illustrator document is '{actual_path}', not '{expected_path}'; bring the right document to the front and retry"
                ),
                line: None,
            });
        }
        populate_image_blake3_hashes(&mut dump.images);
        Ok(dump)
    }

    /// Executes a preflighted batch of operations in a single Illustrator call.
    ///
    /// If any preflight check fails (document mismatch, stale fingerprint, locked layer,
    /// missing font in `app.textFonts`, or missing input file), returns `Err(BridgeError::PreflightFailed)`
    /// with zero mutations applied.
    pub fn apply_batch(&self, batch: ApplyBatchRequest) -> Result<ApplyBatchResult, BridgeError> {
        let wire = protocol::WireRequest {
            command: "apply_batch".to_owned(),
            open_path: None,
            skip_pasteboard: None,
            tag_items: None,
            include_filled_paths: None,
            check_fonts: Vec::new(),
            expected_document: batch.expected_document.or_else(|| self.pinned_document()),
            expected_fingerprint: batch.expected_fingerprint,
            ops: batch.ops,
            dry_run: Some(batch.dry_run),
            redraw_at_end: Some(batch.redraw_at_end),
        };

        let raw_val = self.exchange_json(&wire)?;
        parse_apply_response(raw_val)
    }

    /// Validates cross-engine [`figmend_model::Locator`] targets in Rust, computes deterministic
    /// inverse operations (`UndoPlan`), translates `ops` (`Symbol` -> Unicode transcoding + SVD scaling),
    /// executes the preflighted batch in Illustrator, and updates `model` in-place without re-dumping.
    pub fn execute_backend_ops(
        &self,
        ops: &[BackendOp],
        model: &mut FigureModel,
    ) -> Result<AppliedModelBatch, BridgeError> {
        validate_op_locators(ops, model)?;
        let undo_plan = compute_undo_plan(ops, model);
        let req = backend_ops_to_batch_request(ops, model, &model.fingerprint);
        let apply_result = self.apply_batch(req)?;
        apply_batch_deltas_to_model(model, ops, &apply_result);
        Ok(AppliedModelBatch {
            apply_result,
            undo_plan,
            warnings: Vec::new(),
        })
    }

    /// Deterministically reverts a previous property batch in Illustrator using its recorded
    /// `UndoPlan` (never calling `app.undo()` blindly) and updates `model` in-place.
    pub fn undo_batch(
        &self,
        undo_plan: &UndoPlan,
        model: &mut FigureModel,
    ) -> Result<ApplyBatchResult, BridgeError> {
        let mut req = undo_plan.inverse_batch_request.clone();
        req.expected_fingerprint = Some(DocumentFingerprint::from_figure_fingerprint(
            &model.fingerprint,
        ));
        let res = self.apply_batch(req)?;
        apply_batch_deltas_to_model(model, &undo_plan.inverse_backend_ops, &res);
        // For strokes reverted via `force_exact`, also sync exact local/effective stroke widths from inverse ops.
        for inv_op in &undo_plan.inverse_backend_ops {
            if let BackendOp::EnforceMinStroke {
                target: figmend_model::OpTarget::Id(tid),
                min_width,
            } = inv_op
                && let Some(st) = model
                    .strokes
                    .iter_mut()
                    .find(|s| s.id.as_deref() == Some(tid.as_str()))
            {
                let sigma = st.transform.sigma_min().max(1e-6);
                st.effective_width = *min_width;
                st.local_width = min_width
                    .unscale_to_local(sigma)
                    .unwrap_or(figmend_model::LocalPt::new(min_width.value()));
            }
        }
        Ok(res)
    }

    /// Probes Illustrator reachability, version, open document count, and core scientific font availability.
    #[must_use]
    pub fn probe(&self, check_fonts: &[&str]) -> ProbeStatus {
        let wire = protocol::WireRequest {
            command: "probe".to_owned(),
            open_path: None,
            skip_pasteboard: None,
            tag_items: None,
            include_filled_paths: None,
            check_fonts: check_fonts.iter().map(|s| (*s).to_owned()).collect(),
            expected_document: None,
            expected_fingerprint: None,
            ops: Vec::new(),
            dry_run: None,
            redraw_at_end: None,
        };

        let platform_transport = self.transport.transport_name().to_owned();
        let installed = self.transport.is_registered_on_system();

        match self.exchange_json(&wire) {
            Ok(val) => {
                #[derive(Deserialize)]
                struct RawProbe {
                    ok: bool,
                    app_name: Option<String>,
                    app_version: Option<String>,
                    open_documents: Option<usize>,
                    #[serde(default)]
                    fonts_available: BTreeMap<String, bool>,
                    message: Option<String>,
                }
                match serde_json::from_value::<RawProbe>(val) {
                    Ok(p) if p.ok => ProbeStatus {
                        available: true,
                        installed: true,
                        platform_transport,
                        app_name: p.app_name,
                        app_version: p.app_version,
                        open_documents: p.open_documents,
                        fonts_available: p.fonts_available,
                        unavailable_reason: None,
                    },
                    Ok(p) => ProbeStatus {
                        available: false,
                        installed,
                        platform_transport,
                        app_name: None,
                        app_version: None,
                        open_documents: None,
                        fonts_available: BTreeMap::new(),
                        unavailable_reason: Some(
                            p.message
                                .unwrap_or_else(|| "Probe returned ok=false".to_owned()),
                        ),
                    },
                    Err(err) => ProbeStatus {
                        available: false,
                        installed,
                        platform_transport,
                        app_name: None,
                        app_version: None,
                        open_documents: None,
                        fonts_available: BTreeMap::new(),
                        unavailable_reason: Some(format!("Malformed probe JSON: {err}")),
                    },
                }
            }
            Err(err) => ProbeStatus {
                available: false,
                installed,
                platform_transport,
                app_name: None,
                app_version: None,
                open_documents: None,
                fonts_available: BTreeMap::new(),
                unavailable_reason: Some(err.to_string()),
            },
        }
    }

    fn exchange_json(
        &self,
        wire: &protocol::WireRequest,
    ) -> Result<serde_json::Value, BridgeError> {
        let mut req_temp = TempBuilder::new()
            .prefix("figmend-req-")
            .suffix(".json")
            .tempfile_in(self.work_dir.path())?;
        let resp_temp = TempBuilder::new()
            .prefix("figmend-resp-")
            .suffix(".json")
            .tempfile_in(self.work_dir.path())?;

        let serialized = serde_json::to_string(wire)?;
        req_temp.write_all(serialized.as_bytes())?;
        req_temp.flush()?;

        let status_str = {
            let _serial_guard = ILLUSTRATOR_CALL_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.transport
                .execute_jsx_file(&self.jsx_path, req_temp.path(), resp_temp.path())?
        };

        if let Some(err_detail) = status_str.strip_prefix("ERR:") {
            return Err(BridgeError::Transport {
                detail: format!("bridge.jsx returned early error: {err_detail}"),
            });
        }

        let raw_resp = std::fs::read_to_string(resp_temp.path())?;
        if raw_resp.trim().is_empty() {
            return Err(BridgeError::Transport {
                detail: format!(
                    "bridge.jsx wrote empty response file (return status: '{status_str}')"
                ),
            });
        }

        let val: serde_json::Value = serde_json::from_str(&raw_resp)?;
        Ok(val)
    }
}

/// Non-launching health probe for `figmend doctor` on the current operating system.
///
/// Never launches a closed Adobe Illustrator window; cleanly reports `available: false`
/// with a human-readable `unavailable_reason` when Illustrator is not installed or not running.
#[must_use]
pub fn probe_illustrator() -> ProbeStatus {
    const CORE_FONTS: &[&str] = &["ArialMT", "Helvetica", "Symbol"];

    #[cfg(target_os = "windows")]
    {
        let transport = transport::windows_com::WindowsComTransport::new(
            transport::windows_com::ComTransportOptions {
                launch_if_closed: false,
            },
        );
        match IllustratorBridge::with_transport(transport) {
            Ok(bridge) => bridge.probe(CORE_FONTS),
            Err(err) => ProbeStatus {
                available: false,
                installed: false,
                platform_transport: "windows-sta-com".to_owned(),
                app_name: None,
                app_version: None,
                open_documents: None,
                fonts_available: BTreeMap::new(),
                unavailable_reason: Some(err.to_string()),
            },
        }
    }

    #[cfg(target_os = "macos")]
    {
        let transport = transport::macos_osascript::MacOsAppleEventsTransport::new(
            transport::macos_osascript::MacTransportOptions {
                launch_if_closed: false,
                timeout: std::time::Duration::from_secs(10),
            },
        );
        match IllustratorBridge::with_transport(transport) {
            Ok(bridge) => bridge.probe(CORE_FONTS),
            Err(err) => ProbeStatus {
                available: false,
                installed: false,
                platform_transport: "macos-appleevents".to_owned(),
                app_name: None,
                app_version: None,
                open_documents: None,
                fonts_available: BTreeMap::new(),
                unavailable_reason: Some(err.to_string()),
            },
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        match IllustratorBridge::with_transport(UnsupportedPlatformTransport) {
            Ok(bridge) => bridge.probe(CORE_FONTS),
            Err(err) => ProbeStatus {
                available: false,
                installed: false,
                platform_transport: "unsupported".to_owned(),
                app_name: None,
                app_version: None,
                open_documents: None,
                fonts_available: BTreeMap::new(),
                unavailable_reason: Some(err.to_string()),
            },
        }
    }
}

/// Atomically creates a write-once `<stem>.figmend-orig.<ext>` backup using `O_EXCL` (`create_new(true)`).
/// If the backup already exists from an earlier session, it is preserved untouched.
pub fn ensure_write_once_backup(master_path: &Path) -> Result<PathBuf, BridgeError> {
    let backup_path = derive_backup_path(master_path);
    let failed = |source: std::io::Error| BridgeError::BackupFailed {
        path: backup_path.clone(),
        source,
    };
    // An existing backup is kept, unless it is empty: an empty file can only be the remains
    // of an interrupted earlier attempt, and trusting it would mean having no backup at all.
    if let Ok(meta) = std::fs::metadata(&backup_path) {
        if meta.len() > 0 {
            return Ok(backup_path);
        }
        std::fs::remove_file(&backup_path).map_err(failed)?;
    }
    // The copy is written under a temporary name and only given the backup's name once it is
    // complete and flushed, so the backup either exists in full or not at all. `hard_link`
    // fails if the name was taken meanwhile, which keeps the write-once guarantee.
    let bytes = std::fs::read(master_path).map_err(failed)?;
    let partial_path = backup_path.with_extension("figmend-partial");
    {
        let mut partial = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&partial_path)
            .map_err(failed)?;
        partial
            .write_all(&bytes)
            .and_then(|()| partial.sync_all())
            .map_err(failed)?;
    }
    let linked = std::fs::hard_link(&partial_path, &backup_path).or_else(|link_err| {
        if backup_path.exists() || link_err.kind() == std::io::ErrorKind::AlreadyExists {
            Ok(())
        } else {
            // File systems without hard links: fall back to a rename.
            std::fs::rename(&partial_path, &backup_path)
        }
    });
    let _ = std::fs::remove_file(&partial_path);
    linked.map_err(failed)?;
    Ok(backup_path)
}

fn derive_backup_path(master_path: &Path) -> PathBuf {
    let stem = master_path
        .file_stem()
        .map_or_else(|| "figure".to_owned(), |s| s.to_string_lossy().into_owned());
    let ext = master_path
        .extension()
        .map_or_else(|| "ai".to_owned(), |e| e.to_string_lossy().into_owned());
    let file_name = format!("{stem}.figmend-orig.{ext}");
    master_path.with_file_name(file_name)
}

fn populate_image_blake3_hashes(images: &mut [ImageDump]) {
    for img in images {
        if img.blake3_file_hash.is_none()
            && let Some(fp) = &img.file_path
            && let Ok(bytes) = std::fs::read(fp)
        {
            img.blake3_file_hash = Some(blake3::hash(&bytes).to_hex().to_string());
        }
    }
}

fn parse_dump_response(val: serde_json::Value) -> Result<DocumentDump, BridgeError> {
    if val.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let code = val
            .get("error_code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("DUMP_FAILED")
            .to_owned();
        let message = val
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Unknown Illustrator dump failure")
            .to_owned();
        let line = val
            .get("line")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        return Err(BridgeError::ScriptRuntime {
            code,
            message,
            line,
        });
    }
    let dump: DocumentDump = serde_json::from_value(val)?;
    Ok(dump)
}

fn parse_apply_response(val: serde_json::Value) -> Result<ApplyBatchResult, BridgeError> {
    if val.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let stage = val
            .get("stage")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("runtime");
        if stage == "preflight" {
            let errors: Vec<PreflightIssue> = val
                .get("preflight_errors")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            let fingerprint: Option<DocumentFingerprint> = val
                .get("fingerprint")
                .cloned()
                .filter(|v| !v.is_null())
                .map(serde_json::from_value)
                .transpose()?;
            return Err(BridgeError::PreflightFailed {
                errors,
                fingerprint: fingerprint.map(Box::new),
            });
        }
        let code = val
            .get("error_code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("APPLY_FAILED")
            .to_owned();
        let message = val
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Unknown ExtendScript batch error")
            .to_owned();
        let line = val
            .get("line")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        return Err(BridgeError::ScriptRuntime {
            code,
            message,
            line,
        });
    }
    let applied: ApplyBatchResult = serde_json::from_value(val)?;
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_bridge_jsx_passes_strict_es3_and_safety_invariants() {
        let res = validate_bridge_jsx_invariants(BRIDGE_JSX);
        assert!(
            res.is_ok(),
            "bridge.jsx failed strict ES3 or safety invariants: {:?}",
            res.err()
        );
    }

    #[test]
    fn es3_scanner_rejects_es6_tokens_outside_comments_and_strings() {
        // Allowed when inside comments or quoted strings:
        let clean_es3 = r#"
            // const x = () => `hello`;
            /* let y = [1, 2,]; */
            var msg = "const let => `template` JSON.parse";
            var count = 0;
            function addOne(n) {
                return n + 1;
            }
        "#;
        assert!(validate_es3_source(clean_es3).is_ok());

        // Rejected when appearing in executable code:
        for (snippet, expected_rule) in [
            ("const x = 1;", "no_es6_keyword"),
            ("let y = 2;", "no_es6_keyword"),
            ("var fn = (a) => a + 1;", "no_arrow_functions"),
            ("var s = `value`;", "no_template_literals"),
            ("var a = [1, 2, ];", "no_trailing_comma"),
            ("var o = { a: 1, };", "no_trailing_comma"),
            ("var p = JSON.parse('{}');", "no_builtin_json"),
            ("arr.forEach(function(x) {});", "no_es5_builtin_method"),
            (
                "arr.map(function(x) { return x; });",
                "no_es5_builtin_method",
            ),
            ("var c = obj.delete;", "no_reserved_dot_property"),
        ] {
            let err = validate_es3_source(snippet)
                .expect_err(&format!("Expected ES3 scanner to reject: {snippet}"));
            assert!(
                err.iter().any(|v| v.rule == expected_rule),
                "Snippet '{snippet}' produced {err:?}, expected rule '{expected_rule}'"
            );
        }
    }

    #[test]
    fn note_codec_preserves_existing_user_notes_and_provenance() {
        let user_note = "Author comment: Panel B western blot (do not crop)";
        let payload = NotePayload {
            id: Some("fm_42".to_owned()),
            source_file: Some("panels/fig2b.pdf".to_owned()),
            script: Some("scripts/plot_fig2b.py".to_owned()),
            is_annotation: Some(false),
            ..NotePayload::default()
        };

        let encoded = encode_note(user_note, &payload).expect("encode note");
        assert!(encoded.starts_with(user_note));
        assert!(encoded.contains("\n__FIGMEND_V1__:"));

        // Simulate ExtendScript converting \n -> \r in item.note on macOS/Illustrator DOM
        let cr_normalized = encoded.replace('\n', "\r");
        let decoded = decode_note(&cr_normalized);
        assert_eq!(decoded.user_note, user_note);
        assert_eq!(decoded.payload, Some(payload));

        // Merging a new field preserves user_note and existing provenance
        let merged = merge_note_str(
            &encoded,
            NotePayload {
                text_role_override: Some("axis_title".to_owned()),
                ..NotePayload::default()
            },
        )
        .expect("merge note");
        let redecoded = decode_note(&merged);
        assert_eq!(redecoded.user_note, user_note);
        let p = redecoded.payload.expect("payload present");
        assert_eq!(p.id.as_deref(), Some("fm_42"));
        assert_eq!(p.script.as_deref(), Some("scripts/plot_fig2b.py"));
        assert_eq!(p.text_role_override.as_deref(), Some("axis_title"));
    }

    #[test]
    fn utf8_scientific_symbols_roundtrip_over_temp_files_without_corruption() {
        let mut doc = MockDocumentState::default();
        doc.text_frames.push(MockTextFrame {
            name: "conc_label".to_owned(),
            layer_path: vec!["Plots".to_owned()],
            locked: false,
            geometric_bounds_pt: [20.0, -30.0, 95.0, -40.0],
            matrix: [1.0, 0.0, 0.0, 1.0, 20.0, -30.0],
            contents: "10 mM (-5 to +5)".to_owned(),
            font_name: "Symbol".to_owned(),
            font_family: "Symbol".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 4.5,
            fill_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            raw_note: "Pre-existing user note".to_owned(),
        });
        // Add a pasteboard scratch item outside the artboard [0, 0, 510.2, -340.1]
        doc.text_frames.push(MockTextFrame {
            name: "pasteboard_scratch".to_owned(),
            layer_path: vec!["Plots".to_owned()],
            locked: false,
            geometric_bounds_pt: [-300.0, 250.0, -200.0, 220.0],
            matrix: [1.0, 0.0, 0.0, 1.0, -300.0, 250.0],
            contents: "scratch".to_owned(),
            font_name: "ArialMT".to_owned(),
            font_family: "Arial".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 8.0,
            fill_color: ColorDump::None,
            raw_note: String::new(),
        });

        let mock = MockIllustratorTransport::with_document(doc);
        let bridge = IllustratorBridge::with_transport(mock.clone()).expect("init bridge");

        // 1. Attach: skips pasteboard item, tags on-artboard item preserving user note
        let dump = bridge.attach(AttachOptions::default()).expect("attach");
        assert_eq!(dump.skipped_pasteboard_count, 1);
        assert_eq!(dump.text_frames.len(), 1);
        let tf_id = dump.text_frames[0].id.clone().expect("tagged id");
        assert_eq!(tf_id, "fm_1");

        // 2. Apply UTF-8 scientific symbols (`μM`, `±`, `°`, `Δ`, `−`) via temp-file exchange
        let scientific_text = "10 μM ± 0.5 μM at 37 °C (ΔF/F = −2.4)";
        let mut batch = ApplyBatchRequest::new(vec![BatchOp::SetFonts {
            target_ids: vec![tf_id.clone()],
            font_name: Some("ArialMT".to_owned()),
            size_pt: Some(6.5),
            transcoded_contents: Some(scientific_text.to_owned()),
            span_updates: Vec::new(),
        }]);
        batch.expected_fingerprint = Some(dump.fingerprint);

        let res = bridge.apply_batch(batch).expect("apply utf8 batch");
        assert!(res.mutated);
        assert_eq!(res.applied_count, 1);

        // Verify raw UTF-8 request file written on disk preserved exact symbols
        let recorded = mock.recorded_requests();
        assert!(
            recorded
                .last()
                .expect("req")
                .contains("10 μM ± 0.5 μM at 37 °C (ΔF/F = −2.4)")
        );

        // Verify re-dump reads back exact UTF-8 string and preserved user note
        let redump = bridge.dump(true).expect("redump");
        assert_eq!(redump.text_frames[0].canonical_contents(), scientific_text);
        let snap = mock.snapshot_document().expect("doc");
        let dec = decode_note(&snap.text_frames[0].raw_note);
        assert_eq!(dec.user_note, "Pre-existing user note");
    }

    #[test]
    fn preflight_failure_aborts_with_zero_mutations_vs_batch_success() {
        let mut doc = MockDocumentState::default();
        doc.text_frames.push(MockTextFrame {
            name: "axis_x".to_owned(),
            layer_path: vec!["Data".to_owned()],
            locked: false,
            geometric_bounds_pt: [40.0, -100.0, 120.0, -110.0],
            matrix: [1.0, 0.0, 0.0, 1.0, 40.0, -100.0],
            contents: "-10".to_owned(),
            font_name: "Helvetica".to_owned(),
            font_family: "Helvetica".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 4.0,
            fill_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            raw_note: String::new(),
        });
        doc.strokes.push(MockStroke {
            name: "hairline_tick".to_owned(),
            layer_path: vec!["Data".to_owned()],
            locked: false,
            geometric_bounds_pt: [40.0, -95.0, 40.0, -100.0],
            stroke_width_pt: 0.1,
            stroke_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            filled: false,
            fill_color: None,
            raw_note: String::new(),
        });

        let mock = MockIllustratorTransport::with_document(doc);
        let bridge = IllustratorBridge::with_transport(mock.clone()).expect("bridge");
        let initial_dump = bridge.attach(AttachOptions::default()).expect("attach");
        let tf_id = initial_dump.text_frames[0].id.clone().expect("tf id");
        let st_id = initial_dump.strokes[0].id.clone().expect("st id");

        // Case A: Coupled batch where op #0 would resize artboard & op #1 requests a missing font.
        // Two-phase preflight MUST reject the entire batch BEFORE op #0 mutates the artboard!
        let mut failing_batch = ApplyBatchRequest::new(vec![
            BatchOp::ResizeToWidth {
                artboard_index: 0,
                target_width_mm: 89.0,
                target_height_mm: None,
                scale_artwork: true,
                scale_strokes: false,
            },
            BatchOp::SetFonts {
                target_ids: vec![tf_id.clone()],
                font_name: Some("NonExistentJournalFont-Regular".to_owned()),
                size_pt: Some(6.0),
                transcoded_contents: None,
                span_updates: Vec::new(),
            },
        ]);
        failing_batch.expected_fingerprint = Some(initial_dump.fingerprint.clone());

        let err = bridge
            .apply_batch(failing_batch)
            .expect_err("missing font must fail preflight");
        match err {
            BridgeError::PreflightFailed { errors, .. } => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].code, "MISSING_FONT");
                assert_eq!(errors[0].op_index, Some(1));
            }
            other => panic!("Expected PreflightFailed, got {other:?}"),
        }

        // Verify ZERO mutations occurred on artboard width, font, or modified flag!
        let after_fail = bridge.dump(true).expect("dump after preflight abort");
        let (ab_w_mm, _) = after_fail.artboards[0].dimensions_mm();
        assert!(
            (ab_w_mm - 180.0).abs() < 1e-3,
            "artboard width must remain untouched at 180 mm"
        );
        assert_eq!(after_fail.fingerprint, initial_dump.fingerprint);

        // Case B: Valid batch with installed font succeeds and applies all 4 coupled ops atomically!
        let mut valid_batch = ApplyBatchRequest::new(vec![
            BatchOp::ResizeToWidth {
                artboard_index: 0,
                target_width_mm: 89.0,
                target_height_mm: None,
                scale_artwork: true,
                scale_strokes: false,
            },
            BatchOp::SetFonts {
                target_ids: vec![tf_id],
                font_name: Some("ArialMT".to_owned()),
                size_pt: Some(6.0),
                transcoded_contents: None,
                span_updates: Vec::new(),
            },
            BatchOp::FixMicroTypography {
                target_ids: Vec::new(),
                replacement_text: None,
            },
            BatchOp::EnforceMinStroke {
                target_ids: vec![st_id],
                min_width_pt: 0.25,
                target_width_pt: Some(0.25),
                force_exact: false,
            },
            BatchOp::SetRasterEffectsDpi { dpi: 600.0 },
        ]);
        valid_batch.expected_fingerprint = Some(initial_dump.fingerprint);

        let ok_res = bridge
            .apply_batch(valid_batch)
            .expect("valid batch applies");
        assert!(ok_res.mutated);
        assert_eq!(ok_res.applied_count, 5);

        let after_ok = bridge.dump(true).expect("dump after apply");
        let (new_w_mm, _) = after_ok.artboards[0].dimensions_mm();
        assert!((new_w_mm - 89.0).abs() < 1e-3);
        assert_eq!(after_ok.raster_effects_dpi, Some(600.0));
        assert_eq!(after_ok.text_frames[0].canonical_contents(), "\u{2212}10");
        assert!((after_ok.strokes[0].stroke_width_pt - 0.25).abs() < 1e-6);
    }

    #[test]
    fn probe_illustrator_handles_missing_illustrator_cleanly_on_build_machine() {
        let status = probe_illustrator();
        #[cfg(target_os = "windows")]
        assert_eq!(status.platform_transport, "windows-sta-com");

        if !status.available {
            let reason = status
                .unavailable_reason
                .as_deref()
                .expect("unavailable_reason populated when Illustrator is absent");
            assert!(!reason.is_empty());
        }

        // Also explicitly verify native Windows COM transport returns BridgeError::IllustratorUnavailable
        // when Illustrator is not installed on this Windows machine.
        #[cfg(target_os = "windows")]
        if !status.installed {
            let bridge = IllustratorBridge::new_native().expect("create native bridge");
            let err = bridge
                .dump(true)
                .expect_err("dump must fail cleanly when Illustrator is not installed");
            assert!(
                err.is_unavailable(),
                "Expected BridgeError::IllustratorUnavailable, got: {err:?}"
            );
        }
    }

    #[test]
    fn write_once_pristine_backup_never_overwrites_original() {
        let dir = TempBuilder::new()
            .prefix("figmend-bk-")
            .tempdir()
            .expect("tempdir");
        let fig_path = dir.path().join("Fig2.ai");
        std::fs::write(&fig_path, b"PRISTINE_ORIGINAL_BYTES").expect("write original");

        let bk1 = ensure_write_once_backup(&fig_path).expect("first backup");
        assert_eq!(
            bk1.file_name().and_then(|s| s.to_str()),
            Some("Fig2.figmend-orig.ai")
        );
        assert_eq!(
            std::fs::read(&bk1).expect("read bk1"),
            b"PRISTINE_ORIGINAL_BYTES"
        );

        // Simulate subsequent edits to Fig2.ai followed by MCP server restart + re-attach
        std::fs::write(&fig_path, b"MODIFIED_SESSION_BYTES").expect("overwrite working file");
        let bk2 = ensure_write_once_backup(&fig_path).expect("second backup call");
        assert_eq!(bk1, bk2);
        assert_eq!(
            std::fs::read(&bk2).expect("read bk2"),
            b"PRISTINE_ORIGINAL_BYTES",
            "Write-once O_EXCL backup must never overwrite original bytes!"
        );
    }

    #[test]
    fn coordinate_normalization_and_svd_rotation_invariance() {
        // Artboard [left=10, top=200, right=262.283, bottom=0] in +Y up pt
        let ab = ArtboardDump {
            index: 0,
            name: "Fig1".to_owned(),
            rect_pt: [
                10.0,
                200.0,
                10.0 + 89.0 * PT_PER_MM,
                200.0 - 50.0 * PT_PER_MM,
            ],
        };
        let item_pt = [
            10.0 + 10.0 * PT_PER_MM,
            200.0 - 5.0 * PT_PER_MM,
            10.0 + 30.0 * PT_PER_MM,
            200.0 - 15.0 * PT_PER_MM,
        ];
        let norm = normalize_illustrator_rect_mm(item_pt, ab.top_left_origin_pt());
        assert!((norm.left_mm - 10.0).abs() < 1e-6);
        assert!((norm.top_mm - 5.0).abs() < 1e-6);
        assert!((norm.width_mm - 20.0).abs() < 1e-6);
        assert!((norm.height_mm - 10.0).abs() < 1e-6);

        // 90-degree rotated 0.5x uniform scale matrix: a=0, b=0.5, c=-0.5, d=0
        // Naive matrix.a check gives 0.0; 2x2 SVD gives exact (0.5, 0.5)!
        let (s_min, s_max) = matrix_singular_values([0.0, 0.5, -0.5, 0.0, 12.0, 34.0]);
        assert!((s_min - 0.5).abs() < 1e-9);
        assert!((s_max - 0.5).abs() < 1e-9);
    }

    #[test]
    fn dump_to_figure_model_locator_resolution_in_place_cache_and_inverse_undo() {
        use figmend_model::{
            ArtboardMm, ArtboardRect, ArtboardVariantHint, EffectivePt, FontEncodingClass, Locator,
            ObjectKind, OpTarget, Placement, PointMm, Ppi, RasterClass, TextRole,
            hash_canonical_text_blake3,
        };

        let mut doc = MockDocumentState::default();
        doc.artboards.push(ArtboardDump {
            index: 1,
            name: "Extended Data Fig 1".to_owned(),
            rect_pt: [600.0, 0.0, 600.0 + 183.0 * PT_PER_MM, -170.0 * PT_PER_MM],
        });
        doc.groups.push(GroupDump {
            id: Some("fm_panel_b".to_owned()),
            name: "panel_b".to_owned(),
            artboard_index: Some(0),
            layer_path: vec!["Panels".to_owned()],
            locked: false,
            clipped: true,
            geometric_bounds_pt: [10.0, -10.0, 200.0, -160.0],
            note_payload: Some(NotePayload {
                id: Some("fm_panel_b".to_owned()),
                script: Some("scripts/plot_fig2b.py".to_owned()),
                ..NotePayload::default()
            }),
        });
        // Symbol '10 mM' (0x6D 'm') inside 50%-scaled rotated group (a=0, b=0.5, c=-0.5, d=0 -> sigma_min=0.5)
        doc.text_frames.push(MockTextFrame {
            name: "symbol_unit".to_owned(),
            layer_path: vec!["Panels".to_owned()],
            locked: false,
            geometric_bounds_pt: [30.0, -40.0, 80.0, -50.0],
            matrix: [0.0, 0.5, -0.5, 0.0, 30.0, -40.0],
            contents: "10 mM".to_owned(),
            font_name: "Symbol".to_owned(),
            font_family: "Symbol".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 8.0, // local 8.0 pt * 0.5 = 4.0 EffectivePt
            fill_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            raw_note: String::new(),
        });
        // Negative tick label with ExtendScript \r line break for cross-engine Locator resolution
        doc.text_frames.push(MockTextFrame {
            name: "neg_tick".to_owned(),
            layer_path: vec!["Axes".to_owned()],
            locked: false,
            geometric_bounds_pt: [25.0, -140.0, 40.0, -146.0],
            matrix: [1.0, 0.0, 0.0, 1.0, 25.0, -140.0],
            contents: "-5".to_owned(),
            font_name: "Helvetica".to_owned(),
            font_family: "Helvetica".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 5.0,
            fill_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            raw_note: String::new(),
        });
        // Pasteboard scratch item when skip_pasteboard=false -> classified as Placement::Pasteboard in FigureModel
        doc.text_frames.push(MockTextFrame {
            name: "pasteboard_note".to_owned(),
            layer_path: vec!["Scratch".to_owned()],
            locked: false,
            geometric_bounds_pt: [-250.0, 120.0, -150.0, 100.0],
            matrix: [1.0, 0.0, 0.0, 1.0, -250.0, 120.0],
            contents: "TODO scratch".to_owned(),
            font_name: "ArialMT".to_owned(),
            font_family: "Arial".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 9.0,
            fill_color: ColorDump::None,
            raw_note: String::new(),
        });
        // Annotation star on top of panel_b
        doc.text_frames.push(MockTextFrame {
            name: "sig_stars".to_owned(),
            layer_path: vec!["Annotations".to_owned()],
            locked: false,
            geometric_bounds_pt: [90.0, -25.0, 105.0, -32.0],
            matrix: [1.0, 0.0, 0.0, 1.0, 90.0, -25.0],
            contents: "***".to_owned(),
            font_name: "ArialMT".to_owned(),
            font_family: "Arial".to_owned(),
            font_style: "Bold".to_owned(),
            size_pt: 7.0,
            fill_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            raw_note: "\n__FIGMEND_V1__:{\"id\":\"fm_star_1\",\"is_annotation\":true}".to_owned(),
        });
        doc.strokes.push(MockStroke {
            name: "thin_axis".to_owned(),
            layer_path: vec!["Axes".to_owned()],
            locked: false,
            geometric_bounds_pt: [20.0, -135.0, 180.0, -135.0],
            stroke_width_pt: 0.12,
            stroke_color: ColorDump::Rgb {
                r: 255.0,
                g: 0.0,
                b: 0.0,
            },
            filled: false,
            fill_color: None,
            raw_note: String::new(),
        });
        doc.images.push(ImageDump {
            id: Some("fm_blot".to_owned()),
            kind: ImageKind::Raster,
            name: "blot".to_owned(),
            artboard_index: Some(0),
            layer_path: vec!["Panels".to_owned()],
            locked: false,
            geometric_bounds_pt: [110.0, -50.0, 182.0, -122.0], // 1 in x 1 in
            matrix: [0.2, 0.0, 0.0, 0.2, 110.0, -50.0],
            width_pt: 72.0,
            height_pt: 72.0,
            file_path: None,
            embedded: true,
            pixel_width: Some(360),
            pixel_height: Some(360),
            blake3_file_hash: None,
            note_payload: Some(NotePayload {
                id: Some("fm_blot".to_owned()),
                confirmed_raster_class: Some("data_image".to_owned()),
                ..NotePayload::default()
            }),
        });

        let mock = MockIllustratorTransport::with_document(doc);
        let bridge = IllustratorBridge::with_transport(mock).expect("bridge");

        let dump = bridge
            .attach(AttachOptions {
                skip_pasteboard: false,
                ..AttachOptions::default()
            })
            .expect("attach");
        let mut model = dump_to_figure_model(&dump).expect("dump_to_figure_model");

        // 1. Verify +Y coordinate normalization, ExtendedData variant hint, pasteboard classification & 2x2 SVD
        assert_eq!(model.artboards.len(), 2);
        assert!((model.artboards[0].width_mm().value() - 180.0).abs() < 1e-6);
        assert_eq!(
            model.artboards[1].variant_hint,
            Some(ArtboardVariantHint::ExtendedData)
        );
        assert_eq!(model.texts.len(), 4);
        assert_eq!(
            model.active_texts(None).count(),
            3,
            "pasteboard text must be excluded from active_texts"
        );
        let scratch = model
            .texts
            .iter()
            .find(|t| t.content == "TODO scratch")
            .unwrap();
        assert_eq!(scratch.placement, Placement::Pasteboard);

        let sym_run = model.texts.iter().find(|t| t.content == "10 mM").unwrap();
        let sym_id = sym_run.id.clone().unwrap();
        assert_eq!(sym_run.encoding_class, FontEncodingClass::AdobeSymbol);
        assert!(
            (sym_run.effective_size.value() - 4.0).abs() < 1e-9,
            "8 pt local * 0.5 rotated SVD scale must yield 4.0 EffectivePt"
        );

        assert_eq!(model.panels.len(), 1);
        assert_eq!(
            model.panels[0]
                .provenance
                .as_ref()
                .and_then(|p| p.script.as_deref()),
            Some("scripts/plot_fig2b.py")
        );
        assert!(
            model.panels[0]
                .annotation_ids
                .contains(&"fm_star_1".to_owned())
        );

        assert_eq!(model.rasters[0].class, RasterClass::DataImage);
        assert!(model.rasters[0].class_confirmed);
        assert!((model.rasters[0].effective_ppi.value() - 360.0).abs() < 1e-6);

        // 2. Verify LocatorCandidate extraction & cross-engine Locator resolution (< 0.05 mm tolerance)
        let candidates = extract_locator_candidates(&model);
        assert!(!candidates.is_empty());
        let tick_run = model.texts.iter().find(|t| t.content == "-5").unwrap();
        assert_eq!(tick_run.role, TextRole::TickLabel);
        let tick_bounds = tick_run.bounds;
        let tick_locator = Locator {
            artboard_index: 0,
            artboard_name: Some("Main_Fig2".to_owned()),
            layer_path: vec!["Axes".to_owned()],
            kind: ObjectKind::Text,
            anchor_count: None,
            subpath_count: None,
            text_blake3_hex: Some(hash_canonical_text_blake3("-5")),
            geometric_bounds: ArtboardRect::from_mm(
                tick_bounds.left.value() + 0.015,
                tick_bounds.top.value() - 0.010,
                tick_bounds.right.value() + 0.012,
                tick_bounds.bottom.value() - 0.008,
            ),
            start_anchor: None,
            end_anchor: None,
        };
        let resolved_tick_id = resolve_locator_to_id(&tick_locator, &model).expect("locator match");
        assert_eq!(Some(resolved_tick_id.as_str()), tick_run.id.as_deref());

        let stroke_id = model.strokes[0].id.clone().unwrap();

        // 3. Execute BackendOps (including automatic Symbol '10 mM' -> '10 μM' transcoding & Locator target)
        let ops = vec![
            BackendOp::ResizeToWidth {
                artboard_index: 0,
                target_width: ArtboardMm::new(89.0),
            },
            BackendOp::SetFonts {
                target: OpTarget::Id(sym_id.clone()),
                font_family: "ArialMT".to_owned(),
                size: Some(EffectivePt::new(6.0)), // unscales to 12.0 LocalPt at sigma_min = 0.5!
                transcoded_text: None,
            },
            BackendOp::FixMicroTypography {
                target: OpTarget::Locator(Box::new(tick_locator)),
                replacement_text: "\u{2212}5".to_owned(),
            },
            BackendOp::EnforceMinStroke {
                target: OpTarget::Id(stroke_id.clone()),
                min_width: EffectivePt::new(0.25),
            },
            BackendOp::SetRasterEffectsDpi {
                dpi: Ppi::new(600.0),
            },
            BackendOp::AddPanelLabels {
                artboard_index: 0,
                labels: vec![("a".to_owned(), PointMm::from_mm(2.0, 3.0))],
                font_family: "Arial".to_owned(),
                size: EffectivePt::new(8.0),
                bold: true,
            },
        ];

        let outcome = bridge
            .execute_backend_ops(&ops, &mut model)
            .expect("execute_backend_ops");
        assert!(outcome.apply_result.mutated);
        assert!(!outcome.undo_plan.requires_checkpoint_restore);

        // Verify in-place FigureModel cache update (without calling bridge.dump!)
        assert!((model.artboards[0].width_mm().value() - 89.0).abs() < 1e-6);
        assert_eq!(model.raster_effects_dpi, Some(Ppi::new(600.0)));
        let updated_sym = model
            .texts
            .iter()
            .find(|t| t.id.as_deref() == Some(sym_id.as_str()))
            .unwrap();
        assert_eq!(updated_sym.content, "10 \u{03BC}M");
        assert_eq!(updated_sym.encoding_class, FontEncodingClass::Unicode);
        assert_eq!(updated_sym.font_family, "Arial");
        assert!((updated_sym.effective_size.value() - 6.0).abs() < 1e-9);
        assert!((updated_sym.local_size.value() - 12.0).abs() < 1e-9);

        let updated_tick = model
            .texts
            .iter()
            .find(|t| t.id.as_deref() == Some(resolved_tick_id.as_str()))
            .unwrap();
        assert_eq!(updated_tick.content, "\u{2212}5");
        assert!((model.strokes[0].effective_width.value() - 0.25).abs() < 1e-9);
        assert!(
            model
                .texts
                .iter()
                .any(|t| t.role == TextRole::PanelLabel && t.content == "a")
        );

        // 4. Deterministic Undo via inverse ops restores original artboard width, '10 mM' in Symbol, '-5', 0.12 pt stroke, 72 ppi, and removes added label!
        bridge
            .undo_batch(&outcome.undo_plan, &mut model)
            .expect("undo_batch");

        assert!((model.artboards[0].width_mm().value() - 180.0).abs() < 1e-6);
        assert_eq!(model.raster_effects_dpi, Some(Ppi::new(72.0)));
        let reverted_sym = model
            .texts
            .iter()
            .find(|t| t.id.as_deref() == Some(sym_id.as_str()))
            .unwrap();
        assert_eq!(reverted_sym.content, "10 mM");
        assert_eq!(reverted_sym.encoding_class, FontEncodingClass::AdobeSymbol);
        assert!((reverted_sym.effective_size.value() - 4.0).abs() < 1e-9);
        assert!(
            !model
                .texts
                .iter()
                .any(|t| t.role == TextRole::PanelLabel && t.content == "a")
        );
        assert!((model.strokes[0].effective_width.value() - 0.12).abs() < 1e-9);
    }
}
