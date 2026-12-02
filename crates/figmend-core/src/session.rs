use std::collections::BTreeMap;
use std::path::PathBuf;

use figmend_ai::UndoPlan;
use figmend_model::{FigureModel, RenderedPreview};
use figmend_plan::FixPlan;
use figmend_rules::ComplianceReport;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default maximum active figure handles retained in [`SessionStore`].
pub const DEFAULT_MAX_SESSIONS: usize = 32;

/// Default memory budget (`128 MiB`) for cached RGBA8 preview buffers across all handles.
/// Heavy preview buffers are evicted LRU-first before any lightweight handle metadata or undo history.
pub const DEFAULT_MAX_PREVIEW_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Opaque session handle returned by `open_figure` and `ai_attach`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct FigureHandle(pub String);

impl FigureHandle {
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for FigureHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Deterministic undo record avoiding Illustrator's native undo-stack overflow on 200+ item batches.
#[derive(Debug, Clone)]
pub enum UndoEntry {
    /// Property-level batch reversible via recorded inverse operations (`SetFonts`, `EnforceMinStroke`, `ResizeToWidth`, etc.).
    PropertyBatch {
        description: String,
        undo_plan: UndoPlan,
    },
    /// Structural operation (`replace_panel`, `consolidate_text`, `add_panel_labels`) backed by an atomic `.ai` file checkpoint.
    CheckpointRestore {
        description: String,
        checkpoint_path: PathBuf,
        pre_model: FigureModel,
    },
}

/// Key identifying a cached rendered preview (`(artboard_index, target_width_px, supersample_factor)`).
pub type PreviewCacheKey = (usize, u32, u8);

/// Cached state for an open or Illustrator-attached scientific figure.
#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub handle: FigureHandle,
    pub path: Option<PathBuf>,
    pub model: FigureModel,
    pub attached_live_illustrator: bool,
    pub backup_path: Option<PathBuf>,
    pub last_compliance: Option<ComplianceReport>,
    pub last_fix_plan: Option<FixPlan>,
    pub cached_previews: BTreeMap<PreviewCacheKey, RenderedPreview>,
    pub undo_stack: Vec<UndoEntry>,
    /// Persisted Option B normalization recipes keyed by `panel_id`, surviving `replace_panel` swaps
    /// so `normalize_panel(..., reapply = true)` can repeat prior fixes on replacement artwork.
    pub panel_recorded_fixes: BTreeMap<String, Vec<String>>,
    /// Unsupported `.ai` features (such as `"gradient_mesh"` or `"live_effect"`) blocking `.vc-draft.ai` saves.
    pub unsupported_draft_features: Vec<String>,
    pub last_access_tick: u64,
}

impl SessionEntry {
    pub fn preview_bytes(&self) -> usize {
        self.cached_previews.values().map(|p| p.rgba.len()).sum()
    }
}

/// Memory- and count-bounded LRU store for active [`FigureHandle`] sessions.
///
/// Implements two-tier eviction:
/// 1. When cached preview buffers exceed `max_preview_bytes`, evicts heavy `cached_previews` from
///    the least-recently-used handles first while preserving lightweight `FigureModel`, provenance, and `undo_stack`.
/// 2. Only evicts the oldest handle altogether when active session count exceeds `max_sessions`.
#[derive(Debug)]
pub struct SessionStore {
    max_sessions: usize,
    max_preview_bytes: usize,
    next_id: u64,
    clock: u64,
    entries: BTreeMap<FigureHandle, SessionEntry>,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_SESSIONS, DEFAULT_MAX_PREVIEW_CACHE_BYTES)
    }
}

impl SessionStore {
    pub fn new(max_sessions: usize, max_preview_bytes: usize) -> Self {
        Self {
            max_sessions: max_sessions.max(1),
            max_preview_bytes,
            next_id: 1,
            clock: 0,
            entries: BTreeMap::new(),
        }
    }

    pub fn insert_session(
        &mut self,
        path: Option<PathBuf>,
        model: FigureModel,
        attached_live_illustrator: bool,
        backup_path: Option<PathBuf>,
        unsupported_draft_features: Vec<String>,
    ) -> FigureHandle {
        self.evict_excess_sessions_if_needed();
        let id_num = self.next_id;
        self.next_id += 1;
        self.clock += 1;
        let handle = FigureHandle(format!("fig_{id_num:04}"));

        let entry = SessionEntry {
            handle: handle.clone(),
            path,
            model,
            attached_live_illustrator,
            backup_path,
            last_compliance: None,
            last_fix_plan: None,
            cached_previews: BTreeMap::new(),
            undo_stack: Vec::new(),
            panel_recorded_fixes: BTreeMap::new(),
            unsupported_draft_features,
            last_access_tick: self.clock,
        };
        self.entries.insert(handle.clone(), entry);
        handle
    }

    pub fn get(&mut self, handle: &FigureHandle) -> Option<&SessionEntry> {
        self.clock += 1;
        let tick = self.clock;
        let entry = self.entries.get_mut(handle)?;
        entry.last_access_tick = tick;
        Some(entry)
    }

    pub fn get_peek(&self, handle: &FigureHandle) -> Option<&SessionEntry> {
        self.entries.get(handle)
    }

    pub fn get_mut(&mut self, handle: &FigureHandle) -> Option<&mut SessionEntry> {
        self.clock += 1;
        let tick = self.clock;
        let entry = self.entries.get_mut(handle)?;
        entry.last_access_tick = tick;
        Some(entry)
    }

    pub fn put_preview(
        &mut self,
        handle: &FigureHandle,
        key: PreviewCacheKey,
        preview: RenderedPreview,
    ) {
        self.clock += 1;
        let tick = self.clock;
        if let Some(entry) = self.entries.get_mut(handle) {
            entry.last_access_tick = tick;
            entry.cached_previews.insert(key, preview);
        }
        self.evict_excess_previews(Some(handle));
    }

    pub fn invalidate_previews(&mut self, handle: &FigureHandle) {
        if let Some(entry) = self.entries.get_mut(handle) {
            entry.cached_previews.clear();
        }
    }

    pub fn close_figure(&mut self, handle: &FigureHandle) -> bool {
        self.entries.remove(handle).is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_preview_bytes(&self) -> usize {
        self.entries.values().map(SessionEntry::preview_bytes).sum()
    }

    fn evict_excess_previews(&mut self, protected: Option<&FigureHandle>) {
        while self.total_preview_bytes() > self.max_preview_bytes {
            let victim_handle = self
                .entries
                .values()
                .filter(|e| {
                    !e.cached_previews.is_empty() && protected.is_none_or(|p| p != &e.handle)
                })
                .min_by_key(|e| e.last_access_tick)
                .map(|e| e.handle.clone());

            if let Some(vh) = victim_handle {
                if let Some(entry) = self.entries.get_mut(&vh) {
                    entry.cached_previews.clear();
                }
            } else if let Some(p) = protected
                && let Some(entry) = self.entries.get_mut(p)
                && entry.preview_bytes() > self.max_preview_bytes
            {
                entry.cached_previews.clear();
                break;
            } else {
                break;
            }
        }
    }

    fn evict_excess_sessions_if_needed(&mut self) {
        while self.entries.len() >= self.max_sessions {
            // First drop all cached previews across existing entries; then drop oldest entry
            for entry in self.entries.values_mut() {
                entry.cached_previews.clear();
            }
            let Some(oldest) = self
                .entries
                .values()
                .min_by_key(|e| e.last_access_tick)
                .map(|e| e.handle.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}
