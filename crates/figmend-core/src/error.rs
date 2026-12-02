use figmend_ai::BridgeError;
use figmend_model::BackendError;
use figmend_pdf::PdfError;
use figmend_plan::{PlanFileError, PlanResolveError};
use figmend_rules::ProfileError;
use figmend_svg::SvgError;
use figmend_vc::VcError;
use thiserror::Error;

/// Unified error type across all `figmend-core` headless, finishing, corpus, and Illustrator workflows.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("profile error: {0}")]
    Profile(#[from] ProfileError),

    #[error("headless backend error: {0}")]
    Backend(#[from] BackendError),

    #[error("PDF/finishing error: {0}")]
    Pdf(#[from] PdfError),

    #[error("VectorCraft adapter error: {0}")]
    Vc(#[from] VcError),

    #[error("Illustrator bridge error: {0}")]
    Bridge(#[from] BridgeError),

    #[error("SVG cleanup error: {0}")]
    Svg(#[from] SvgError),

    #[error("fix plan file error: {0}")]
    PlanFile(#[from] PlanFileError),

    #[error("locator resolution failed: {0}")]
    PlanResolve(#[from] PlanResolveError),

    #[error("unknown or closed figure handle '{0}'")]
    UnknownHandle(String),

    #[error(
        "handle '{0}' is a headless session; call `ai_attach` first to edit master `.ai` files in Illustrator"
    )]
    NotAttachedToIllustrator(String),

    #[error(
        "profile '{profile_id}' mandates genuine font(s) {missing_fonts:?}, which are not installed on this system (FigMend never silently spoofs them with metric-fallback fonts in submission exports). {guidance}"
    )]
    MissingGenuineFonts {
        profile_id: String,
        missing_fonts: Vec<String>,
        guidance: String,
    },

    #[error("VectorCraft `.ai` draft save refused by safety gate: {reason}")]
    DraftSaveGated { reason: String },

    #[error("research-integrity gate refused operation: {reason}")]
    IntegrityRefusal { reason: String },

    #[error("isolated worker caught internal panic: {0}")]
    WorkerPanic(String),

    #[error("{0}")]
    Validation(String),
}

impl CoreError {
    /// Recovery hint surfaced in MCP `CallToolResult { is_error: Some(true) }` responses
    /// so coding/vision agents self-correct cleanly without treating domain checks as RPC crashes.
    pub fn recovery_hint(&self) -> Option<String> {
        match self {
            Self::MissingGenuineFonts { guidance, .. } => Some(guidance.clone()),
            Self::NotAttachedToIllustrator(_) => Some(
                "Call `ai_attach` on an Illustrator machine, or use `save_fix_plan` / `fix_for_submission` headlessly.".to_owned(),
            ),
            Self::PlanResolve(_) => Some(
                "Call `ai_refresh` to sync manual Illustrator edits and re-generate or inspect the fix plan.".to_owned(),
            ),
            Self::DraftSaveGated { .. } => Some(
                "Use `save_fix_plan` to hand a deterministic `.figmend-plan.json` to an Illustrator collaborator instead.".to_owned(),
            ),
            Self::IntegrityRefusal { .. } => Some(
                "Experimental data images (micrographs, blots, gels) cannot be traced; for charts use Option A `.mplstyle` re-export, or call `confirm_class` first for genuine schematic line art.".to_owned(),
            ),
            Self::Bridge(BridgeError::IllustratorUnavailable { .. }) => Some(
                "Adobe Illustrator is not running or installed; use headless tools (`open_figure`, `check_compliance`, `fix_for_submission`, `save_fix_plan`).".to_owned(),
            ),
            Self::Bridge(BridgeError::PreflightFailed { .. }) => Some(
                "Unlock target layers, install missing fonts, or call `ai_refresh` if the active document was edited manually.".to_owned(),
            ),
            _ => None,
        }
    }
}
