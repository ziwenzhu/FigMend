use std::path::PathBuf;

use crate::es3_lint::Es3Violation;
use crate::protocol::{DocumentFingerprint, PreflightIssue};

/// Typed errors returned by the FigMend Adobe Illustrator bridge.
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    /// Adobe Illustrator is not installed, not registered in COM/LaunchServices,
    /// or not running when `launch_if_closed` is disabled.
    #[error("Adobe Illustrator is unavailable on {platform}: {detail}")]
    IllustratorUnavailable {
        platform: &'static str,
        detail: String,
    },

    /// Zero-mutation preflight failed before any property in Illustrator was modified.
    #[error("Illustrator batch preflight aborted with {} issue(s) (zero mutations applied): {}", errors.len(), summarize_preflight_issues(errors))]
    PreflightFailed {
        errors: Vec<PreflightIssue>,
        fingerprint: Option<Box<DocumentFingerprint>>,
    },

    /// ExtendScript reported a structured command or runtime error.
    #[error("Illustrator ExtendScript error [{code}]{}: {message}", format_line(*line))]
    ScriptRuntime {
        code: String,
        message: String,
        line: Option<u32>,
    },

    /// Underlying OS transport (COM `IDispatch` or macOS `osascript`) failed.
    #[error("Illustrator OS transport error: {detail}")]
    Transport { detail: String },

    /// Failed to create or verify the write-once `.figmend-orig.ai` pristine backup.
    #[error("Failed to create write-once backup at '{}': {source}", path.display())]
    BackupFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Embedded or supplied ExtendScript failed static ES3 compliance checks.
    #[error("ExtendScript failed ES3 static lint with {} violation(s)", violations.len())]
    Es3Compliance { violations: Vec<Es3Violation> },

    /// File I/O error while reading/writing UTF-8 exchange files.
    #[error("I/O error in Illustrator bridge: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization/deserialization failure on bridge payloads.
    #[error("JSON serialization error in Illustrator bridge: {0}")]
    Json(#[from] serde_json::Error),
}

impl BridgeError {
    /// Returns `true` when the error indicates Adobe Illustrator is missing or unreachable.
    #[must_use]
    pub const fn is_unavailable(&self) -> bool {
        matches!(self, Self::IllustratorUnavailable { .. })
    }
}

fn format_line(line: Option<u32>) -> String {
    match line {
        Some(n) => format!(" at line {n}"),
        None => String::new(),
    }
}

fn summarize_preflight_issues(issues: &[PreflightIssue]) -> String {
    issues
        .iter()
        .map(|i| format!("{}: {}", i.code, i.message))
        .collect::<Vec<_>>()
        .join("; ")
}
