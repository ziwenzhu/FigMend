use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use figmend_ai::IllustratorTransport;
use rayon::{ThreadPool, ThreadPoolBuilder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard, oneshot};

use crate::error::CoreError;

/// Process-wide async lock serializing all Illustrator ExtendScript invocations across concurrent
/// MCP tool requests so single-threaded Illustrator never interleaves two scripts.
pub struct IllustratorLock;

impl IllustratorLock {
    pub async fn acquire() -> AsyncMutexGuard<'static, ()> {
        static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| AsyncMutex::new(())).lock().await
    }
}

/// Type-erased `Arc<dyn IllustratorTransport>` adapter implementing [`IllustratorTransport`]
/// so `IllustratorBridge<SharedIllustratorTransport>` works identically with native STA COM,
/// macOS AppleEvents, or `MockIllustratorTransport`.
#[derive(Clone)]
pub struct SharedIllustratorTransport(pub Arc<dyn IllustratorTransport>);

impl std::fmt::Debug for SharedIllustratorTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SharedIllustratorTransport")
            .field(&self.0.transport_name())
            .finish()
    }
}

impl IllustratorTransport for SharedIllustratorTransport {
    fn transport_name(&self) -> &'static str {
        self.0.transport_name()
    }

    fn execute_jsx_file(
        &self,
        jsx_path: &Path,
        request_path: &Path,
        response_path: &Path,
    ) -> Result<String, figmend_ai::BridgeError> {
        self.0
            .execute_jsx_file(jsx_path, request_path, response_path)
    }

    fn is_registered_on_system(&self) -> bool {
        self.0.is_registered_on_system()
    }
}

/// Dedicated CPU worker pool executing `rayon` batches and potentially panicking parser/render
/// closures off the `tokio` reactor inside `std::panic::catch_unwind`.
pub struct CpuWorkerPool {
    pool: Arc<ThreadPool>,
}

impl std::fmt::Debug for CpuWorkerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpuWorkerPool")
            .field("num_threads", &self.pool.current_num_threads())
            .finish()
    }
}

impl Default for CpuWorkerPool {
    fn default() -> Self {
        Self::new(0)
    }
}

impl CpuWorkerPool {
    /// Creates a `rayon` pool (`num_threads = 0` uses available logical cores).
    pub fn new(num_threads: usize) -> Self {
        let mut builder = ThreadPoolBuilder::new().thread_name(|i| format!("figmend-cpu-{i}"));
        if num_threads > 0 {
            builder = builder.num_threads(num_threads);
        }
        let pool = builder.build().expect("build rayon worker pool");
        Self {
            pool: Arc::new(pool),
        }
    }

    pub fn pool(&self) -> &ThreadPool {
        &self.pool
    }

    /// Executes `work` synchronously inside `catch_unwind` on the `rayon` pool.
    pub fn run_sync_isolated<F, T>(&self, work: F) -> Result<T, CoreError>
    where
        F: FnOnce(&ThreadPool) -> Result<T, CoreError> + Send,
        T: Send,
    {
        let pool_ref = &self.pool;
        match catch_unwind(AssertUnwindSafe(|| pool_ref.install(|| work(pool_ref)))) {
            Ok(res) => res,
            Err(payload) => Err(CoreError::WorkerPanic(extract_panic_message(payload))),
        }
    }

    /// Offloads `work` from the `tokio` async reactor onto the `rayon` worker pool via `oneshot`,
    /// isolating panics via `catch_unwind` so the long-lived MCP server stays responsive.
    pub async fn run_async_isolated<F, T>(&self, work: F) -> Result<T, CoreError>
    where
        F: FnOnce(&ThreadPool) -> Result<T, CoreError> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let pool = Arc::clone(&self.pool);
        self.pool.spawn(move || {
            let outcome = match catch_unwind(AssertUnwindSafe(|| work(&pool))) {
                Ok(res) => res,
                Err(payload) => Err(CoreError::WorkerPanic(extract_panic_message(payload))),
            };
            let _ = tx.send(outcome);
        });
        rx.await.map_err(|_| {
            CoreError::WorkerPanic("CPU worker channel dropped unexpectedly".to_owned())
        })?
    }
}

fn extract_panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

/// Computes the canonical `<stem>.figmend-orig.<ext>` write-once backup path next to `master_path`.
pub fn backup_path_for_master(master_path: &Path) -> PathBuf {
    let parent = master_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = master_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("figure");
    let ext = master_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("ai");
    parent.join(format!("{stem}.figmend-orig.{ext}"))
}

/// Creates a write-once pristine backup (`<stem>.figmend-orig.ai`) using atomic `O_EXCL` (`create_new(true)`).
///
/// If the backup already exists (for instance after an MCP server restart on an already-edited figure),
/// returns `Ok((backup_path, false))` **without ever overwriting the pristine original**.
pub fn ensure_write_once_pristine_backup(master_path: &Path) -> Result<(PathBuf, bool), CoreError> {
    let backup = backup_path_for_master(master_path);
    // Same rule as the Illustrator bridge: keep a non-empty backup, discard an empty one (the
    // remains of an interrupted attempt), and never expose a partly written file under the
    // backup's name.
    if let Ok(meta) = fs::metadata(&backup) {
        if meta.len() > 0 {
            return Ok((backup, false));
        }
        fs::remove_file(&backup)?;
    }
    let source_bytes = fs::read(master_path)?;
    let partial = backup.with_extension("figmend-partial");
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&partial)?;
        file.write_all(&source_bytes)?;
        file.sync_all()?;
    }
    let linked = fs::hard_link(&partial, &backup).or_else(|err| {
        if backup.exists() || err.kind() == std::io::ErrorKind::AlreadyExists {
            Ok(())
        } else {
            fs::rename(&partial, &backup)
        }
    });
    let _ = fs::remove_file(&partial);
    linked?;
    Ok((backup, true))
}

/// Writes an atomic pre-batch `.ai` checkpoint file inside `checkpoint_dir` for structural `undo`.
pub fn create_structural_checkpoint(
    master_path: &Path,
    checkpoint_dir: &Path,
    seq: usize,
) -> Result<PathBuf, CoreError> {
    fs::create_dir_all(checkpoint_dir)?;
    let stem = master_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("figure");
    let target = checkpoint_dir.join(format!("{stem}.checkpoint_{seq:04}.ai"));
    let bytes = fs::read(master_path)?;
    write_bytes_atomic(&target, &bytes)?;
    Ok(target)
}

/// Atomically writes `bytes` to `path` via `tempfile::NamedTempFile::persist`.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.persist(path).map_err(|e| CoreError::Io(e.error))?;
    Ok(())
}

/// Atomically writes pretty-formatted UTF-8 JSON to `path`.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), CoreError> {
    let mut json = serde_json::to_string_pretty(value)?;
    json.push('\n');
    write_bytes_atomic(path, json.as_bytes())
}

/// Absolute, lexically normalized form of `path` (resolves `.` and `..` without touching disk).
fn normalized_absolute(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// True when `a` and `b` name the same file, whether or not either exists yet.
///
/// Existing paths are compared after `canonicalize` (so symlinks, `..`, relative forms and
/// Windows case differences all resolve); otherwise the normalized absolute paths are compared,
/// case-insensitively on Windows.
pub fn same_file(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    let (na, nb) = (normalized_absolute(a), normalized_absolute(b));
    if cfg!(windows) {
        na.to_string_lossy().to_lowercase() == nb.to_string_lossy().to_lowercase()
    } else {
        na == nb
    }
}

/// Refuses an output path that would replace the file being read.
pub fn refuse_overwriting_input(input: &Path, output: &Path) -> Result<(), CoreError> {
    if same_file(input, output) {
        return Err(CoreError::Validation(format!(
            "refusing to write output over its own input `{}`; choose a different output path",
            input.display()
        )));
    }
    Ok(())
}

/// Requires `path` to carry one of `allowed` extensions (case-insensitive), so a mistyped or
/// agent-supplied output path cannot replace an unrelated file.
pub fn require_output_extension(path: &Path, allowed: &[&str]) -> Result<(), CoreError> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if allowed.iter().any(|a| a.eq_ignore_ascii_case(ext)) {
        Ok(())
    } else {
        Err(CoreError::Validation(format!(
            "output path `{}` must end in one of {allowed:?}",
            path.display()
        )))
    }
}

/// Requires `stem` to be a plain file name stem with no directory parts.
pub fn validate_file_stem(stem: &str) -> Result<(), CoreError> {
    let bad =
        stem.is_empty() || stem.contains(['/', '\\', ':']) || stem.contains("..") || stem == ".";
    if bad {
        return Err(CoreError::Validation(format!(
            "file stem `{stem}` must be a plain name without path separators or `..`"
        )));
    }
    Ok(())
}

/// Status of genuine vs open metric-equivalent scientific fonts reported by `figmend doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FontReadinessReport {
    /// Genuine installed core families (`Arial`, `Helvetica`, `Times New Roman`, `Symbol`).
    pub genuine_installed: BTreeMap<String, bool>,
    /// Open metric-equivalent families installed on system (`Liberation Sans`, `TeX Gyre Heros`).
    pub metric_fallbacks_on_system: BTreeMap<String, bool>,
    /// Bundled metric tables compiled into the binary (`Liberation Sans`, `TeX Gyre Heros`).
    pub bundled_layout_metric_tables: Vec<String>,
    pub linux_font_guidance: Option<String>,
}

/// Scans installed OS fonts via `fontdb` (or uses `test_override` when supplied in unit tests)
/// without ever treating `Liberation Sans` as genuine `Arial` for submission font embedding.
pub fn inspect_scientific_fonts(test_override: Option<&BTreeSet<String>>) -> FontReadinessReport {
    let installed_lower: BTreeSet<String> = if let Some(ovr) = test_override {
        ovr.iter().map(|s| s.to_ascii_lowercase()).collect()
    } else {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db.faces()
            .flat_map(|face| {
                face.families
                    .iter()
                    .map(|(name, _)| name.to_ascii_lowercase())
            })
            .collect()
    };

    let mut genuine = BTreeMap::new();
    for fam in ["Arial", "Helvetica", "Times New Roman", "Symbol"] {
        genuine.insert(
            fam.to_owned(),
            installed_lower.contains(&fam.to_ascii_lowercase()),
        );
    }

    let mut fallbacks = BTreeMap::new();
    for fam in ["Liberation Sans", "TeX Gyre Heros"] {
        fallbacks.insert(
            fam.to_owned(),
            installed_lower.contains(&fam.to_ascii_lowercase()),
        );
    }

    let arial_missing = !genuine.get("Arial").copied().unwrap_or(false);
    let linux_font_guidance = arial_missing.then(|| {
        "Genuine 'Arial' is not installed: headless checks use bundled SIL OFL Liberation Sans advance widths for exact layout geometry, while `fix_for_submission` requires installing genuine core fonts (e.g. `ttf-mscorefonts-installer`) or exporting `save_fix_plan` for an Illustrator colleague.".to_owned()
    });

    FontReadinessReport {
        genuine_installed: genuine,
        metric_fallbacks_on_system: fallbacks,
        bundled_layout_metric_tables: vec![
            "Liberation Sans (= Arial metrics, SIL OFL 1.1)".to_owned(),
            "TeX Gyre Heros (= Helvetica metrics, GUST)".to_owned(),
        ],
        linux_font_guidance,
    }
}
