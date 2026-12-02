use std::fs;
use std::io::Write;
use std::path::Path;

use figmend_model::{
    ArtboardMm, BackendOp, DEFAULT_LOCATOR_AMBIGUITY_EPS_MM, DEFAULT_LOCATOR_MATCH_EPS_MM,
    FigureModel, Locator, LocatorCandidate, LocatorResolution, ObjectKind, OpTarget,
};
use figmend_rules::ColumnSpec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::planner::{FixPlan, PanelPlanSummary, PreflightRequirements};

#[derive(Debug, Error)]
pub enum PlanFileError {
    #[error("I/O error accessing fix plan '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON parse error in fix plan '{path}': {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlanResolveError {
    #[error(
        "locator #{op_index} ({kind:?} on artboard {artboard_index}) matched 0 items in live Illustrator dump; aborting with zero mutations"
    )]
    MissingTarget {
        op_index: usize,
        artboard_index: usize,
        kind: ObjectKind,
    },

    #[error(
        "locator #{op_index} ({kind:?} on artboard {artboard_index}) is ambiguous across {candidate_ids:?} within {ambiguity_eps_mm_str} mm; aborting with zero mutations"
    )]
    AmbiguousTarget {
        op_index: usize,
        artboard_index: usize,
        kind: ObjectKind,
        candidate_ids: Vec<String>,
        ambiguity_eps_mm_str: String,
    },

    #[error(
        "matched item in live Illustrator dump has no attached FigMend ID (`ai_attach` must run before `apply_plan`)"
    )]
    UntaggedCandidate { op_index: usize },
}

/// On-disk portable fix plan (`<stem>.figmend-plan.json`) written headlessly by collaborators
/// without Adobe Illustrator and applied atomically via `apply_plan` on an Illustrator machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FixPlanFile {
    pub schema_version: u32,
    pub source_file: String,
    pub source_blake3_hex: String,
    pub profile_id: String,
    pub variant: String,
    pub column: ColumnSpec,
    pub ops: Vec<BackendOp>,
    pub panel_summaries: Vec<PanelPlanSummary>,
    pub preflight: PreflightRequirements,
}

impl FixPlanFile {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    pub fn from_fix_plan(
        source_file: impl Into<String>,
        source_blake3_hex: impl Into<String>,
        plan: &FixPlan,
    ) -> Self {
        Self {
            schema_version: Self::CURRENT_SCHEMA_VERSION,
            source_file: source_file.into(),
            source_blake3_hex: source_blake3_hex.into(),
            profile_id: plan.profile_id.clone(),
            variant: plan.variant.clone(),
            column: plan.column,
            ops: plan.ops.clone(),
            panel_summaries: plan.panel_summaries.clone(),
            preflight: plan.preflight.clone(),
        }
    }

    /// Atomically writes this `.figmend-plan.json` file using temp-file-and-rename in the target directory.
    pub fn save_atomic(&self, path: &Path) -> Result<(), PlanFileError> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|source| PlanFileError::Io {
            path: parent.display().to_string(),
            source,
        })?;
        let mut payload =
            serde_json::to_string_pretty(self).map_err(|source| PlanFileError::Json {
                path: path.display().to_string(),
                source,
            })?;
        payload.push('\n');

        let mut tmp = NamedTempFile::new_in(parent).map_err(|source| PlanFileError::Io {
            path: path.display().to_string(),
            source,
        })?;
        tmp.write_all(payload.as_bytes())
            .map_err(|source| PlanFileError::Io {
                path: path.display().to_string(),
                source,
            })?;
        tmp.flush().map_err(|source| PlanFileError::Io {
            path: path.display().to_string(),
            source,
        })?;
        tmp.persist(path).map_err(|e| PlanFileError::Io {
            path: path.display().to_string(),
            source: e.error,
        })?;
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Self, PlanFileError> {
        let raw = fs::read_to_string(path).map_err(|source| PlanFileError::Io {
            path: path.display().to_string(),
            source,
        })?;
        serde_json::from_str(&raw).map_err(|source| PlanFileError::Json {
            path: path.display().to_string(),
            source,
        })
    }

    /// Resolves all [`OpTarget::Locator`] entries in `self.ops` against a freshly attached
    /// Illustrator [`FigureModel`], returning concrete `OpTarget::Id(...)` operations.
    ///
    /// Aborts without returning partial edits if ANY locator matches `0` or `> 1` candidates.
    pub fn resolve_against_live_model(
        &self,
        live_model: &FigureModel,
    ) -> Result<Vec<BackendOp>, PlanResolveError> {
        resolve_plan_ops_with_tolerances(
            &self.ops,
            live_model,
            ArtboardMm::new(DEFAULT_LOCATOR_MATCH_EPS_MM),
            ArtboardMm::new(DEFAULT_LOCATOR_AMBIGUITY_EPS_MM),
        )
    }
}

/// Extracts `(Option<figmend_id>, LocatorCandidate)` entries from a [`FigureModel`].
pub fn collect_model_locator_candidates(
    model: &FigureModel,
) -> Vec<(Option<String>, LocatorCandidate)> {
    let mut out = Vec::new();
    for run in &model.texts {
        let Some(ab_idx) = run.placement.artboard_index() else {
            continue;
        };
        let idx = out.len();
        out.push((
            run.id.clone(),
            LocatorCandidate {
                index: idx,
                artboard_index: ab_idx,
                layer_path: run.layer_path.clone(),
                kind: ObjectKind::Text,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: Some(run.canonical_text_blake3()),
                geometric_bounds: run.bounds,
            },
        ));
    }
    for stroke in &model.strokes {
        let Some(ab_idx) = stroke.placement.artboard_index() else {
            continue;
        };
        let idx = out.len();
        out.push((
            stroke.id.clone(),
            LocatorCandidate {
                index: idx,
                artboard_index: ab_idx,
                layer_path: stroke.layer_path.clone(),
                kind: ObjectKind::Stroke,
                anchor_count: if stroke.anchor_count > 0 {
                    Some(stroke.anchor_count)
                } else {
                    None
                },
                subpath_count: if stroke.subpath_count > 0 {
                    Some(stroke.subpath_count)
                } else {
                    None
                },
                text_blake3_hex: None,
                geometric_bounds: stroke.bounds,
            },
        ));
    }
    for raster in &model.rasters {
        let Some(ab_idx) = raster.placement.artboard_index() else {
            continue;
        };
        let idx = out.len();
        out.push((
            raster.id.clone(),
            LocatorCandidate {
                index: idx,
                artboard_index: ab_idx,
                layer_path: raster.layer_path.clone(),
                kind: ObjectKind::Raster,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: None,
                geometric_bounds: raster.bounds,
            },
        ));
    }
    for panel in &model.panels {
        let idx = out.len();
        out.push((
            Some(panel.id.clone()),
            LocatorCandidate {
                index: idx,
                artboard_index: panel.artboard_index,
                layer_path: Vec::new(),
                kind: ObjectKind::Panel,
                anchor_count: None,
                subpath_count: None,
                text_blake3_hex: None,
                geometric_bounds: panel.bounds,
            },
        ));
    }
    out
}

/// Resolves all [`OpTarget::Locator`] targets in `ops` to concrete `OpTarget::Id` targets.
pub fn resolve_plan_ops_with_tolerances(
    ops: &[BackendOp],
    live_model: &FigureModel,
    match_eps: ArtboardMm,
    ambiguity_eps: ArtboardMm,
) -> Result<Vec<BackendOp>, PlanResolveError> {
    let entries = collect_model_locator_candidates(live_model);
    let raw_candidates: Vec<LocatorCandidate> = entries.iter().map(|(_, c)| c.clone()).collect();

    let resolve_target = |op_idx: usize, target: &OpTarget| -> Result<OpTarget, PlanResolveError> {
        match target {
            OpTarget::Id(id) => Ok(OpTarget::Id(id.clone())),
            OpTarget::Locator(loc) => resolve_single_locator(
                op_idx,
                loc,
                &entries,
                &raw_candidates,
                match_eps,
                ambiguity_eps,
            ),
        }
    };

    let mut resolved = Vec::with_capacity(ops.len());
    for (op_idx, op) in ops.iter().enumerate() {
        let mapped = match op {
            BackendOp::SetFonts {
                target,
                font_family,
                size,
                transcoded_text,
            } => BackendOp::SetFonts {
                target: resolve_target(op_idx, target)?,
                font_family: font_family.clone(),
                size: *size,
                transcoded_text: transcoded_text.clone(),
            },
            BackendOp::EnforceMinStroke { target, min_width } => BackendOp::EnforceMinStroke {
                target: resolve_target(op_idx, target)?,
                min_width: *min_width,
            },
            BackendOp::FixMicroTypography {
                target,
                replacement_text,
            } => BackendOp::FixMicroTypography {
                target: resolve_target(op_idx, target)?,
                replacement_text: replacement_text.clone(),
            },
            BackendOp::EditText { target, new_text } => BackendOp::EditText {
                target: resolve_target(op_idx, target)?,
                new_text: new_text.clone(),
            },
            BackendOp::MoveItem { target, delta } => BackendOp::MoveItem {
                target: resolve_target(op_idx, target)?,
                delta: *delta,
            },
            BackendOp::DeleteItem { target } => BackendOp::DeleteItem {
                target: resolve_target(op_idx, target)?,
            },
            other => other.clone(),
        };
        resolved.push(mapped);
    }
    Ok(resolved)
}

fn resolve_single_locator(
    op_index: usize,
    locator: &Locator,
    entries: &[(Option<String>, LocatorCandidate)],
    raw_candidates: &[LocatorCandidate],
    match_eps: ArtboardMm,
    ambiguity_eps: ArtboardMm,
) -> Result<OpTarget, PlanResolveError> {
    match locator.resolve(raw_candidates, match_eps, ambiguity_eps) {
        LocatorResolution::Matched(cand_idx) => {
            let id = entries[cand_idx]
                .0
                .clone()
                .ok_or(PlanResolveError::UntaggedCandidate { op_index })?;
            Ok(OpTarget::Id(id))
        }
        LocatorResolution::NotFound => Err(PlanResolveError::MissingTarget {
            op_index,
            artboard_index: locator.artboard_index,
            kind: locator.kind,
        }),
        LocatorResolution::Ambiguous(indices) => {
            let candidate_ids = indices
                .into_iter()
                .map(|i| {
                    entries[i]
                        .0
                        .clone()
                        .unwrap_or_else(|| format!("<untagged#{i}>"))
                })
                .collect();
            Err(PlanResolveError::AmbiguousTarget {
                op_index,
                artboard_index: locator.artboard_index,
                kind: locator.kind,
                candidate_ids,
                ambiguity_eps_mm_str: format!("{:.2}", ambiguity_eps.value()),
            })
        }
    }
}
