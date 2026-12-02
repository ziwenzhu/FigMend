use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::error::BridgeError;
use crate::note::{NotePayload, decode_note, encode_note};
use crate::protocol::{
    ArtboardDump, BatchOp, ChangedItemSummary, ColorDump, DocumentFingerprint, GroupDump,
    ImageDump, PT_PER_MM, PreflightIssue, StrokeDump, TextFrameDump, TextRunDump, WireRequest,
};
use crate::transport::IllustratorTransport;

/// Mock page-item state inside `MockIllustratorDocument` for deterministic headless unit tests.
#[derive(Debug, Clone)]
pub struct MockDocumentState {
    pub document_name: String,
    pub document_path: Option<String>,
    pub modified: bool,
    pub color_space: String,
    pub raster_effects_dpi: f64,
    pub installed_fonts: BTreeSet<String>,
    pub locked_layers: BTreeSet<String>,
    pub artboards: Vec<ArtboardDump>,
    pub text_frames: Vec<MockTextFrame>,
    pub strokes: Vec<MockStroke>,
    pub images: Vec<ImageDump>,
    pub groups: Vec<GroupDump>,
    pub exported_files: Vec<(String, String)>,
}

/// Simulated `TextFrame` with raw `note` string so `__FIGMEND_V1__` tagging and preservation are tested end-to-end.
#[derive(Debug, Clone)]
pub struct MockTextFrame {
    pub name: String,
    pub layer_path: Vec<String>,
    pub locked: bool,
    pub geometric_bounds_pt: [f64; 4],
    pub matrix: [f64; 6],
    pub contents: String,
    pub font_name: String,
    pub font_family: String,
    pub font_style: String,
    pub size_pt: f64,
    pub fill_color: ColorDump,
    pub raw_note: String,
}

/// Simulated `PathItem` with raw `note` string.
#[derive(Debug, Clone)]
pub struct MockStroke {
    pub name: String,
    pub layer_path: Vec<String>,
    pub locked: bool,
    pub geometric_bounds_pt: [f64; 4],
    pub stroke_width_pt: f64,
    pub stroke_color: ColorDump,
    pub filled: bool,
    pub fill_color: Option<ColorDump>,
    pub raw_note: String,
}

impl Default for MockDocumentState {
    fn default() -> Self {
        let mut fonts = BTreeSet::new();
        for f in [
            "ArialMT",
            "Arial-BoldMT",
            "Arial",
            "Helvetica",
            "Helvetica-Bold",
            "Symbol",
        ] {
            fonts.insert(f.to_owned());
        }
        Self {
            document_name: "Fig2.ai".to_owned(),
            document_path: None,
            modified: false,
            color_space: "RGB".to_owned(),
            raster_effects_dpi: 72.0,
            installed_fonts: fonts,
            locked_layers: BTreeSet::new(),
            artboards: vec![ArtboardDump {
                index: 0,
                name: "Main_Fig2".to_owned(),
                // 180 mm wide x 120 mm tall in +Y up pt: [0, 0, 510.236, -340.157]
                rect_pt: [0.0, 0.0, 180.0 * PT_PER_MM, -120.0 * PT_PER_MM],
            }],
            text_frames: Vec::new(),
            strokes: Vec::new(),
            images: Vec::new(),
            groups: Vec::new(),
            exported_files: Vec::new(),
        }
    }
}

impl MockDocumentState {
    #[must_use]
    pub fn fingerprint(&self) -> DocumentFingerprint {
        let page_item_count =
            self.text_frames.len() + self.strokes.len() + self.images.len() + self.groups.len();
        let placed_count = self
            .images
            .iter()
            .filter(|i| i.kind == crate::protocol::ImageKind::Placed)
            .count();
        let raster_count = self.images.len().saturating_sub(placed_count);
        DocumentFingerprint {
            doc_name: self.document_name.clone(),
            doc_path: self.document_path.clone(),
            modified: self.modified,
            artboard_count: self.artboards.len(),
            page_item_count,
            text_frame_count: self.text_frames.len(),
            path_item_count: self.strokes.len(),
            placed_item_count: placed_count,
            raster_item_count: raster_count,
            group_item_count: self.groups.len(),
            check_subcounts: true,
        }
    }
}

/// Loopback / in-memory mock `IllustratorTransport` exercising the exact UTF-8 temp-file JSON
/// request/response exchange, `__FIGMEND_V1__` note tagging, pasteboard filtering, and
/// two-phase Preflight -> Apply semantics without requiring Adobe Illustrator to be installed.
#[derive(Debug, Clone)]
pub struct MockIllustratorTransport {
    state: Arc<Mutex<Option<MockDocumentState>>>,
    simulate_unavailable: bool,
    recorded_raw_requests: Arc<Mutex<Vec<String>>>,
}

impl Default for MockIllustratorTransport {
    fn default() -> Self {
        Self::with_document(MockDocumentState::default())
    }
}

impl MockIllustratorTransport {
    /// Creates a mock transport seeded with an active `MockDocumentState`.
    #[must_use]
    pub fn with_document(doc: MockDocumentState) -> Self {
        Self {
            state: Arc::new(Mutex::new(Some(doc))),
            simulate_unavailable: false,
            recorded_raw_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Creates a mock transport simulating a machine where Illustrator is not installed.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
            simulate_unavailable: true,
            recorded_raw_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Snapshots the current in-memory document state for test assertions.
    #[must_use]
    pub fn snapshot_document(&self) -> Option<MockDocumentState> {
        self.state.lock().ok().and_then(|g| g.clone())
    }

    /// Returns the exact UTF-8 JSON payloads read from the request temp files.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<String> {
        self.recorded_raw_requests
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

fn rects_intersect_pt(a: [f64; 4], b: [f64; 4]) -> bool {
    let (a_min_x, a_max_x) = (a[0].min(a[2]), a[0].max(a[2]));
    let (a_min_y, a_max_y) = (a[1].min(a[3]), a[1].max(a[3]));
    let (b_min_x, b_max_x) = (b[0].min(b[2]), b[0].max(b[2]));
    let (b_min_y, b_max_y) = (b[1].min(b[3]), b[1].max(b[3]));
    a_min_x <= b_max_x && a_max_x >= b_min_x && a_min_y <= b_max_y && a_max_y >= b_min_y
}

fn find_artboard_for_bounds(bounds: [f64; 4], artboards: &[ArtboardDump]) -> Option<usize> {
    artboards
        .iter()
        .find(|ab| rects_intersect_pt(bounds, ab.rect_pt))
        .map(|ab| ab.index)
}

fn is_layer_locked(
    layer_path: &[String],
    item_locked: bool,
    locked_layers: &BTreeSet<String>,
) -> bool {
    item_locked || layer_path.iter().any(|l| locked_layers.contains(l))
}

fn ensure_note_id(
    raw_note: &mut String,
    locked: bool,
    tag_items: bool,
    next_id: &mut usize,
) -> (Option<String>, Option<NotePayload>) {
    let decoded = decode_note(raw_note);
    if let Some(payload) = decoded.payload {
        if let Some(existing) = payload.id.clone() {
            return (Some(existing), Some(payload));
        }
        if !tag_items || locked {
            return (None, Some(payload));
        }
        let assigned = format!("fm_{next_id}");
        *next_id += 1;
        let mut updated = payload;
        updated.id = Some(assigned.clone());
        if let Ok(encoded) = encode_note(&decoded.user_note, &updated) {
            *raw_note = encoded;
        }
        return (Some(assigned), Some(updated));
    }

    if !tag_items || locked {
        return (None, None);
    }
    let assigned = format!("fm_{next_id}");
    *next_id += 1;
    let payload = NotePayload {
        id: Some(assigned.clone()),
        ..NotePayload::default()
    };
    if let Ok(encoded) = encode_note(&decoded.user_note, &payload) {
        *raw_note = encoded;
    }
    (Some(assigned), Some(payload))
}

impl IllustratorTransport for MockIllustratorTransport {
    fn transport_name(&self) -> &'static str {
        "mock"
    }

    fn is_registered_on_system(&self) -> bool {
        !self.simulate_unavailable
    }

    fn execute_jsx_file(
        &self,
        jsx_path: &Path,
        request_path: &Path,
        response_path: &Path,
    ) -> Result<String, BridgeError> {
        if self.simulate_unavailable {
            return Err(BridgeError::IllustratorUnavailable {
                platform: std::env::consts::OS,
                detail: "MockIllustratorTransport configured as unavailable".to_owned(),
            });
        }

        if !jsx_path.exists() {
            return Err(BridgeError::Transport {
                detail: format!(
                    "Materialized bridge.jsx missing at '{}'",
                    jsx_path.display()
                ),
            });
        }

        let raw_req = std::fs::read_to_string(request_path)?;
        if let Ok(mut log) = self.recorded_raw_requests.lock() {
            log.push(raw_req.clone());
        }
        let req: WireRequest = serde_json::from_str(&raw_req)?;

        let mut guard = self.state.lock().map_err(|_| BridgeError::Transport {
            detail: "Mock state mutex poisoned".to_owned(),
        })?;

        let response_json = match req.command.as_str() {
            "probe" => {
                let mut font_map = BTreeMap::new();
                if let Some(doc) = guard.as_ref() {
                    for f in &req.check_fonts {
                        font_map.insert(f.clone(), doc.installed_fonts.contains(f));
                    }
                    json!({
                        "ok": true,
                        "stage": "probe",
                        "app_name": "Adobe Illustrator (Mock)",
                        "app_version": "29.1.0",
                        "open_documents": 1,
                        "fonts_available": font_map
                    })
                } else {
                    json!({
                        "ok": true,
                        "stage": "probe",
                        "app_name": "Adobe Illustrator (Mock)",
                        "app_version": "29.1.0",
                        "open_documents": 0,
                        "fonts_available": font_map
                    })
                }
            }
            "attach" | "dump" => {
                let Some(doc) = guard.as_mut() else {
                    let out = json!({
                        "ok": false,
                        "stage": "attach",
                        "error_code": "NO_ACTIVE_DOCUMENT",
                        "message": "No active document in mock Illustrator"
                    });
                    std::fs::write(response_path, serde_json::to_string(&out)?)?;
                    return Ok("OK".to_owned());
                };

                let skip_pasteboard = req.skip_pasteboard.unwrap_or(true);
                let tag_items = if req.command == "attach" {
                    req.tag_items.unwrap_or(true)
                } else {
                    req.tag_items.unwrap_or(false)
                };

                let mut next_id = 1usize;
                for tf in &doc.text_frames {
                    if let Some(p) = decode_note(&tf.raw_note).payload
                        && let Some(id_num) =
                            p.id.as_deref()
                                .and_then(|s| s.strip_prefix("fm_"))
                                .and_then(|n| n.parse::<usize>().ok())
                    {
                        next_id = next_id.max(id_num + 1);
                    }
                }
                for st in &doc.strokes {
                    if let Some(p) = decode_note(&st.raw_note).payload
                        && let Some(id_num) =
                            p.id.as_deref()
                                .and_then(|s| s.strip_prefix("fm_"))
                                .and_then(|n| n.parse::<usize>().ok())
                    {
                        next_id = next_id.max(id_num + 1);
                    }
                }

                let mut skipped_pasteboard_count = 0usize;
                let mut text_frames = Vec::new();
                for tf in &mut doc.text_frames {
                    let ab_idx = find_artboard_for_bounds(tf.geometric_bounds_pt, &doc.artboards);
                    if skip_pasteboard && ab_idx.is_none() {
                        skipped_pasteboard_count += 1;
                        continue;
                    }
                    let locked = is_layer_locked(&tf.layer_path, tf.locked, &doc.locked_layers);
                    let (id, payload) =
                        ensure_note_id(&mut tf.raw_note, locked, tag_items, &mut next_id);
                    text_frames.push(TextFrameDump {
                        id,
                        name: tf.name.clone(),
                        artboard_index: ab_idx,
                        layer_path: tf.layer_path.clone(),
                        locked,
                        geometric_bounds_pt: tf.geometric_bounds_pt,
                        matrix: tf.matrix,
                        contents: tf.contents.clone(),
                        kind: "point".to_owned(),
                        runs: vec![TextRunDump {
                            start: 0,
                            end: tf.contents.chars().count(),
                            contents: tf.contents.clone(),
                            font_name: Some(tf.font_name.clone()),
                            font_family: Some(tf.font_family.clone()),
                            font_style: Some(tf.font_style.clone()),
                            size_pt: tf.size_pt,
                            fill_color: Some(tf.fill_color.clone()),
                        }],
                        note_payload: payload,
                    });
                }

                let mut strokes = Vec::new();
                for st in &mut doc.strokes {
                    let ab_idx = find_artboard_for_bounds(st.geometric_bounds_pt, &doc.artboards);
                    if skip_pasteboard && ab_idx.is_none() {
                        skipped_pasteboard_count += 1;
                        continue;
                    }
                    let locked = is_layer_locked(&st.layer_path, st.locked, &doc.locked_layers);
                    let (id, payload) =
                        ensure_note_id(&mut st.raw_note, locked, tag_items, &mut next_id);
                    strokes.push(StrokeDump {
                        id,
                        name: st.name.clone(),
                        artboard_index: ab_idx,
                        layer_path: st.layer_path.clone(),
                        locked,
                        geometric_bounds_pt: st.geometric_bounds_pt,
                        stroked: true,
                        stroke_width_pt: st.stroke_width_pt,
                        stroke_color: Some(st.stroke_color.clone()),
                        filled: st.filled,
                        fill_color: st.fill_color.clone(),
                        closed: false,
                        clipping: false,
                        anchor_count: 2,
                        note_payload: payload,
                    });
                }

                let fp = doc.fingerprint();
                json!({
                    "ok": true,
                    "stage": "dump",
                    "document_name": doc.document_name,
                    "document_path": doc.document_path,
                    "color_space": doc.color_space,
                    "raster_effects_dpi": doc.raster_effects_dpi,
                    "skipped_pasteboard_count": skipped_pasteboard_count,
                    "fingerprint": fp,
                    "artboards": doc.artboards,
                    "text_frames": text_frames,
                    "strokes": strokes,
                    "images": doc.images,
                    "groups": doc.groups
                })
            }
            "apply_batch" => {
                let Some(doc) = guard.as_mut() else {
                    let out = json!({
                        "ok": false,
                        "stage": "preflight",
                        "mutated": false,
                        "preflight_errors": [{
                            "code": "NO_ACTIVE_DOCUMENT",
                            "message": "No active document in mock Illustrator",
                            "op_index": null
                        }],
                        "fingerprint": null
                    });
                    std::fs::write(response_path, serde_json::to_string(&out)?)?;
                    return Ok("OK".to_owned());
                };

                let actual_fp = doc.fingerprint();
                let mut preflight_errors: Vec<PreflightIssue> = Vec::new();

                // 1. Active document match
                if let Some(exp_doc) = &req.expected_document
                    && let Some(exp_name) = &exp_doc.doc_name
                    && exp_name != &doc.document_name
                {
                    preflight_errors.push(PreflightIssue {
                        code: "DOCUMENT_MISMATCH".to_owned(),
                        message: format!(
                            "Active document '{}' != expected '{}'",
                            doc.document_name, exp_name
                        ),
                        op_index: None,
                    });
                }

                // 2. Fingerprint match
                if let Some(exp_fp) = &req.expected_fingerprint {
                    let mismatch = exp_fp.artboard_count != actual_fp.artboard_count
                        || exp_fp.page_item_count != actual_fp.page_item_count
                        || exp_fp.modified != actual_fp.modified
                        || (exp_fp.check_subcounts
                            && (exp_fp.text_frame_count != actual_fp.text_frame_count
                                || exp_fp.path_item_count != actual_fp.path_item_count
                                || exp_fp.placed_item_count != actual_fp.placed_item_count
                                || exp_fp.raster_item_count != actual_fp.raster_item_count));
                    if mismatch {
                        preflight_errors.push(PreflightIssue {
                            code: "FINGERPRINT_MISMATCH".to_owned(),
                            message: "Document fingerprint changed since last dump".to_owned(),
                            op_index: None,
                        });
                    }
                }

                // Build single O(N) ID map -> (kind, index, locked)
                #[derive(Clone, Copy)]
                enum ItemRef {
                    Text(usize, bool),
                    Stroke(usize, bool),
                    Group(usize, bool),
                }
                let mut id_map: BTreeMap<String, ItemRef> = BTreeMap::new();
                for (idx, tf) in doc.text_frames.iter().enumerate() {
                    if let Some(id) = decode_note(&tf.raw_note).payload.and_then(|p| p.id) {
                        let locked = is_layer_locked(&tf.layer_path, tf.locked, &doc.locked_layers);
                        id_map.insert(id, ItemRef::Text(idx, locked));
                    }
                }
                for (idx, st) in doc.strokes.iter().enumerate() {
                    if let Some(id) = decode_note(&st.raw_note).payload.and_then(|p| p.id) {
                        let locked = is_layer_locked(&st.layer_path, st.locked, &doc.locked_layers);
                        id_map.insert(id, ItemRef::Stroke(idx, locked));
                    }
                }
                for (idx, grp) in doc.groups.iter().enumerate() {
                    if let Some(id) = &grp.id {
                        let locked =
                            is_layer_locked(&grp.layer_path, grp.locked, &doc.locked_layers);
                        id_map.insert(id.clone(), ItemRef::Group(idx, locked));
                    }
                }

                // 3. Preflight targets, locked layers, and font availability BEFORE any mutation
                let mut created_in_batch: BTreeSet<String> = BTreeSet::new();
                for (op_idx, op) in req.ops.iter().enumerate() {
                    let check_target =
                        |tid: &str, created: &BTreeSet<String>, errs: &mut Vec<PreflightIssue>| {
                            match id_map.get(tid) {
                                None => {
                                    if !created.contains(tid) {
                                        errs.push(PreflightIssue {
                                            code: "MISSING_TARGET".to_owned(),
                                            message: format!("Target item ID '{tid}' not found"),
                                            op_index: Some(op_idx),
                                        });
                                    }
                                }
                                Some(
                                    ItemRef::Text(_, true)
                                    | ItemRef::Stroke(_, true)
                                    | ItemRef::Group(_, true),
                                ) => {
                                    errs.push(PreflightIssue {
                                        code: "LOCKED_LAYER".to_owned(),
                                        message: format!(
                                            "Target item '{tid}' is on a locked layer"
                                        ),
                                        op_index: Some(op_idx),
                                    });
                                }
                                _ => {}
                            }
                        };

                    match op {
                        BatchOp::ResizeToWidth { artboard_index, .. } => {
                            if *artboard_index >= doc.artboards.len() {
                                preflight_errors.push(PreflightIssue {
                                    code: "INVALID_ARTBOARD".to_owned(),
                                    message: format!(
                                        "Artboard index {artboard_index} out of range"
                                    ),
                                    op_index: Some(op_idx),
                                });
                            }
                        }
                        BatchOp::SetFonts {
                            target_ids,
                            font_name,
                            span_updates,
                            ..
                        } => {
                            for tid in target_ids {
                                check_target(tid, &created_in_batch, &mut preflight_errors);
                            }
                            if let Some(fnm) = font_name
                                && !doc.installed_fonts.contains(fnm)
                            {
                                preflight_errors.push(PreflightIssue {
                                    code: "MISSING_FONT".to_owned(),
                                    message: format!(
                                        "Font '{fnm}' is not available in app.textFonts"
                                    ),
                                    op_index: Some(op_idx),
                                });
                            }
                            for sp in span_updates {
                                if let Some(fnm) = &sp.font_name
                                    && !doc.installed_fonts.contains(fnm)
                                {
                                    preflight_errors.push(PreflightIssue {
                                        code: "MISSING_FONT".to_owned(),
                                        message: format!(
                                            "Font '{fnm}' is not available in app.textFonts"
                                        ),
                                        op_index: Some(op_idx),
                                    });
                                }
                            }
                        }
                        BatchOp::EnforceMinStroke { target_ids, .. }
                        | BatchOp::FixMicroTypography { target_ids, .. }
                        | BatchOp::RemapColors { target_ids, .. }
                        | BatchOp::FindReplaceText { target_ids, .. }
                        | BatchOp::Move { target_ids, .. }
                        | BatchOp::Delete { target_ids }
                        | BatchOp::SetSpacing { target_ids, .. } => {
                            for tid in target_ids {
                                check_target(tid, &created_in_batch, &mut preflight_errors);
                            }
                        }
                        BatchOp::AlignPanels {
                            target_ids, moves, ..
                        } => {
                            for tid in target_ids {
                                check_target(tid, &created_in_batch, &mut preflight_errors);
                            }
                            for mv in moves {
                                check_target(
                                    &mv.target_id,
                                    &created_in_batch,
                                    &mut preflight_errors,
                                );
                            }
                        }
                        BatchOp::EditText { target_id, .. } => {
                            check_target(target_id, &created_in_batch, &mut preflight_errors);
                        }
                        BatchOp::AddPanelLabels { labels, .. } => {
                            for lbl in labels {
                                if let Some(eid) = &lbl.existing_id {
                                    check_target(eid, &created_in_batch, &mut preflight_errors);
                                }
                                if !doc.installed_fonts.contains(&lbl.font_name) {
                                    preflight_errors.push(PreflightIssue {
                                        code: "MISSING_FONT".to_owned(),
                                        message: format!(
                                            "Panel label font '{}' is not available",
                                            lbl.font_name
                                        ),
                                        op_index: Some(op_idx),
                                    });
                                }
                                if let Some(id) = &lbl.id {
                                    created_in_batch.insert(id.clone());
                                }
                            }
                        }
                        BatchOp::ConsolidateText { groups } => {
                            for g in groups {
                                check_target(
                                    &g.primary_id,
                                    &created_in_batch,
                                    &mut preflight_errors,
                                );
                                for mid in &g.merge_ids {
                                    check_target(mid, &created_in_batch, &mut preflight_errors);
                                }
                            }
                        }
                        BatchOp::PlacePanel {
                            file_path,
                            assign_id,
                            ..
                        } => {
                            if !Path::new(file_path).exists() {
                                preflight_errors.push(PreflightIssue {
                                    code: "MISSING_INPUT_FILE".to_owned(),
                                    message: format!("Input file does not exist: {file_path}"),
                                    op_index: Some(op_idx),
                                });
                            }
                            if let Some(id) = assign_id {
                                created_in_batch.insert(id.clone());
                            }
                        }
                        BatchOp::ReplacePanel {
                            panel_id,
                            new_file_path,
                            annotation_ids,
                            ..
                        } => {
                            check_target(panel_id, &created_in_batch, &mut preflight_errors);
                            for aid in annotation_ids {
                                check_target(aid, &created_in_batch, &mut preflight_errors);
                            }
                            if !Path::new(new_file_path).exists() {
                                preflight_errors.push(PreflightIssue {
                                    code: "MISSING_INPUT_FILE".to_owned(),
                                    message: format!("Input file does not exist: {new_file_path}"),
                                    op_index: Some(op_idx),
                                });
                            }
                        }
                        BatchOp::PlaceSvg {
                            svg_path,
                            assign_id,
                            ..
                        } => {
                            if !Path::new(svg_path).exists() {
                                preflight_errors.push(PreflightIssue {
                                    code: "MISSING_INPUT_FILE".to_owned(),
                                    message: format!("SVG file does not exist: {svg_path}"),
                                    op_index: Some(op_idx),
                                });
                            }
                            if let Some(id) = assign_id {
                                created_in_batch.insert(id.clone());
                            }
                        }
                        BatchOp::SaveCopy {
                            output_path,
                            allow_overwrite_active,
                            ..
                        } => {
                            if !allow_overwrite_active
                                && doc.document_path.as_deref() == Some(output_path.as_str())
                            {
                                preflight_errors.push(PreflightIssue {
                                    code: "OVERWRITE_FORBIDDEN".to_owned(),
                                    message: "Refusing to overwrite active master document"
                                        .to_owned(),
                                    op_index: Some(op_idx),
                                });
                            }
                        }
                        BatchOp::SetNote { target_id, .. } => {
                            check_target(target_id, &created_in_batch, &mut preflight_errors);
                        }
                        BatchOp::SetRasterEffectsDpi { .. } | BatchOp::Export { .. } => {}
                    }
                }

                if !preflight_errors.is_empty() {
                    let out = json!({
                        "ok": false,
                        "stage": "preflight",
                        "mutated": false,
                        "preflight_errors": preflight_errors,
                        "fingerprint": actual_fp
                    });
                    std::fs::write(response_path, serde_json::to_string(&out)?)?;
                    return Ok("OK".to_owned());
                }

                if req.dry_run == Some(true) {
                    let out = json!({
                        "ok": true,
                        "stage": "preflight",
                        "mutated": false,
                        "applied_count": 0,
                        "changed_items": [],
                        "fingerprint": actual_fp
                    });
                    std::fs::write(response_path, serde_json::to_string(&out)?)?;
                    return Ok("OK".to_owned());
                }

                // 4. Phase 2: Apply mutations cleanly
                let mut changed_items: Vec<ChangedItemSummary> = Vec::new();
                for op in &req.ops {
                    match op {
                        BatchOp::ResizeToWidth {
                            artboard_index,
                            target_width_mm,
                            target_height_mm,
                            ..
                        } => {
                            let ab = &mut doc.artboards[*artboard_index];
                            let old_w = (ab.rect_pt[2] - ab.rect_pt[0]).abs();
                            let old_h = (ab.rect_pt[1] - ab.rect_pt[3]).abs();
                            let new_w = target_width_mm * PT_PER_MM;
                            let ratio = if old_w > 1e-6 { new_w / old_w } else { 1.0 };
                            let new_h = target_height_mm.map_or(old_h * ratio, |h| h * PT_PER_MM);
                            ab.rect_pt = [
                                ab.rect_pt[0],
                                ab.rect_pt[1],
                                ab.rect_pt[0] + new_w,
                                ab.rect_pt[1] - new_h,
                            ];
                            doc.modified = true;
                        }
                        BatchOp::SetFonts {
                            target_ids,
                            font_name,
                            size_pt,
                            transcoded_contents,
                            ..
                        } => {
                            for tid in target_ids {
                                if let Some(ItemRef::Text(idx, _)) = id_map.get(tid).copied() {
                                    let tf = &mut doc.text_frames[idx];
                                    if let Some(new_text) = transcoded_contents {
                                        tf.contents =
                                            new_text.replace("\r\n", "\r").replace('\n', "\r");
                                    }
                                    if let Some(fnm) = font_name {
                                        tf.font_name.clone_from(fnm);
                                        tf.font_family.clone_from(fnm);
                                    }
                                    if let Some(sz) = size_pt {
                                        tf.size_pt = *sz;
                                    }
                                    changed_items.push(ChangedItemSummary {
                                        id: Some(tid.clone()),
                                        typename: "TextFrame".to_owned(),
                                        geometric_bounds_pt: tf.geometric_bounds_pt,
                                    });
                                    doc.modified = true;
                                }
                            }
                        }
                        BatchOp::EnforceMinStroke {
                            target_ids,
                            min_width_pt,
                            target_width_pt,
                            force_exact,
                        } => {
                            let desired = target_width_pt.unwrap_or(*min_width_pt);
                            if target_ids.is_empty() {
                                for st in &mut doc.strokes {
                                    if *force_exact || st.stroke_width_pt < *min_width_pt {
                                        st.stroke_width_pt = desired;
                                        let id =
                                            decode_note(&st.raw_note).payload.and_then(|p| p.id);
                                        changed_items.push(ChangedItemSummary {
                                            id,
                                            typename: "PathItem".to_owned(),
                                            geometric_bounds_pt: st.geometric_bounds_pt,
                                        });
                                        doc.modified = true;
                                    }
                                }
                            } else {
                                for tid in target_ids {
                                    if let Some(ItemRef::Stroke(idx, _)) = id_map.get(tid).copied()
                                    {
                                        let st = &mut doc.strokes[idx];
                                        if *force_exact || st.stroke_width_pt < desired {
                                            st.stroke_width_pt = desired;
                                            changed_items.push(ChangedItemSummary {
                                                id: Some(tid.clone()),
                                                typename: "PathItem".to_owned(),
                                                geometric_bounds_pt: st.geometric_bounds_pt,
                                            });
                                            doc.modified = true;
                                        }
                                    }
                                }
                            }
                        }
                        BatchOp::SetRasterEffectsDpi { dpi } => {
                            doc.raster_effects_dpi = *dpi;
                            doc.modified = true;
                        }
                        BatchOp::FixMicroTypography {
                            target_ids,
                            replacement_text,
                        } => {
                            for (idx, tf) in doc.text_frames.iter_mut().enumerate() {
                                let tf_id = decode_note(&tf.raw_note).payload.and_then(|p| p.id);
                                if !target_ids.is_empty()
                                    && !tf_id.as_ref().is_some_and(|id| target_ids.contains(id))
                                {
                                    continue;
                                }
                                let replaced = match replacement_text {
                                    Some(explicit) => {
                                        explicit.replace("\r\n", "\r").replace('\n', "\r")
                                    }
                                    None => replace_ascii_minus_before_digits(&tf.contents),
                                };
                                if replaced != tf.contents {
                                    tf.contents = replaced;
                                    changed_items.push(ChangedItemSummary {
                                        id: tf_id,
                                        typename: "TextFrame".to_owned(),
                                        geometric_bounds_pt: tf.geometric_bounds_pt,
                                    });
                                    doc.modified = true;
                                }
                                let _ = idx;
                            }
                        }
                        BatchOp::EditText {
                            target_id,
                            contents,
                            position_pt,
                        } => {
                            if let Some(ItemRef::Text(idx, _)) = id_map.get(target_id).copied() {
                                let tf = &mut doc.text_frames[idx];
                                tf.contents = contents.replace("\r\n", "\r").replace('\n', "\r");
                                if let Some(pos) = position_pt {
                                    let w = tf.geometric_bounds_pt[2] - tf.geometric_bounds_pt[0];
                                    let h = tf.geometric_bounds_pt[1] - tf.geometric_bounds_pt[3];
                                    tf.geometric_bounds_pt =
                                        [pos[0], pos[1], pos[0] + w, pos[1] - h];
                                }
                                changed_items.push(ChangedItemSummary {
                                    id: Some(target_id.clone()),
                                    typename: "TextFrame".to_owned(),
                                    geometric_bounds_pt: tf.geometric_bounds_pt,
                                });
                                doc.modified = true;
                            }
                        }
                        BatchOp::FindReplaceText {
                            find,
                            replace,
                            target_ids,
                        } => {
                            for tf in &mut doc.text_frames {
                                let tf_id = decode_note(&tf.raw_note).payload.and_then(|p| p.id);
                                if !target_ids.is_empty()
                                    && !tf_id.as_ref().is_some_and(|id| target_ids.contains(id))
                                {
                                    continue;
                                }
                                if tf.contents.contains(find) {
                                    tf.contents = tf.contents.replace(find, replace);
                                    changed_items.push(ChangedItemSummary {
                                        id: tf_id,
                                        typename: "TextFrame".to_owned(),
                                        geometric_bounds_pt: tf.geometric_bounds_pt,
                                    });
                                    doc.modified = true;
                                }
                            }
                        }
                        BatchOp::AddPanelLabels { labels, .. } => {
                            for lbl in labels {
                                let assigned_id = lbl.id.clone().unwrap_or_else(|| {
                                    format!("fm_lbl_{}", doc.text_frames.len() + 1)
                                });
                                let payload = NotePayload {
                                    id: Some(assigned_id.clone()),
                                    text_role_override: Some("panel_label".to_owned()),
                                    ..NotePayload::default()
                                };
                                let raw_note = encode_note("", &payload).unwrap_or_default();
                                let bounds = [
                                    lbl.x_pt,
                                    lbl.y_pt,
                                    lbl.x_pt + lbl.size_pt,
                                    lbl.y_pt - lbl.size_pt,
                                ];
                                doc.text_frames.push(MockTextFrame {
                                    name: format!("panel_label_{}", lbl.text),
                                    layer_path: vec!["Labels".to_owned()],
                                    locked: false,
                                    geometric_bounds_pt: bounds,
                                    matrix: [1.0, 0.0, 0.0, 1.0, lbl.x_pt, lbl.y_pt],
                                    contents: lbl.text.clone(),
                                    font_name: lbl.font_name.clone(),
                                    font_family: lbl.font_name.clone(),
                                    font_style: "Bold".to_owned(),
                                    size_pt: lbl.size_pt,
                                    fill_color: ColorDump::Rgb {
                                        r: 0.0,
                                        g: 0.0,
                                        b: 0.0,
                                    },
                                    raw_note,
                                });
                                changed_items.push(ChangedItemSummary {
                                    id: Some(assigned_id),
                                    typename: "TextFrame".to_owned(),
                                    geometric_bounds_pt: bounds,
                                });
                                doc.modified = true;
                            }
                        }
                        BatchOp::Move {
                            target_ids,
                            dx_mm,
                            dy_mm,
                            dx_pt,
                            dy_pt,
                        } => {
                            let dx = dx_pt.unwrap_or_else(|| dx_mm.unwrap_or(0.0) * PT_PER_MM);
                            let dy = dy_pt.unwrap_or_else(|| -dy_mm.unwrap_or(0.0) * PT_PER_MM);
                            for tid in target_ids {
                                match id_map.get(tid).copied() {
                                    Some(ItemRef::Text(idx, _)) => {
                                        let tf = &mut doc.text_frames[idx];
                                        tf.geometric_bounds_pt[0] += dx;
                                        tf.geometric_bounds_pt[2] += dx;
                                        tf.geometric_bounds_pt[1] += dy;
                                        tf.geometric_bounds_pt[3] += dy;
                                        changed_items.push(ChangedItemSummary {
                                            id: Some(tid.clone()),
                                            typename: "TextFrame".to_owned(),
                                            geometric_bounds_pt: tf.geometric_bounds_pt,
                                        });
                                        doc.modified = true;
                                    }
                                    Some(ItemRef::Group(idx, _)) => {
                                        let grp = &mut doc.groups[idx];
                                        grp.geometric_bounds_pt[0] += dx;
                                        grp.geometric_bounds_pt[2] += dx;
                                        grp.geometric_bounds_pt[1] += dy;
                                        grp.geometric_bounds_pt[3] += dy;
                                        changed_items.push(ChangedItemSummary {
                                            id: Some(tid.clone()),
                                            typename: "GroupItem".to_owned(),
                                            geometric_bounds_pt: grp.geometric_bounds_pt,
                                        });
                                        doc.modified = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        BatchOp::Export {
                            format,
                            output_path,
                            ..
                        } => {
                            doc.exported_files
                                .push((format!("{format:?}").to_lowercase(), output_path.clone()));
                        }
                        BatchOp::SaveCopy { output_path, .. } => {
                            doc.exported_files
                                .push(("ai_copy".to_owned(), output_path.clone()));
                        }
                        BatchOp::ConsolidateText { groups } => {
                            let mut remove_ids = BTreeSet::new();
                            for grp in groups {
                                for mid in &grp.merge_ids {
                                    remove_ids.insert(mid.clone());
                                }
                                if let Some(ItemRef::Text(idx, _)) =
                                    id_map.get(&grp.primary_id).copied()
                                {
                                    let tf = &mut doc.text_frames[idx];
                                    tf.contents = grp.merged_contents.clone();
                                    changed_items.push(ChangedItemSummary {
                                        id: Some(grp.primary_id.clone()),
                                        typename: "TextFrame".to_owned(),
                                        geometric_bounds_pt: tf.geometric_bounds_pt,
                                    });
                                }
                            }
                            doc.text_frames.retain(|tf| {
                                let tid = decode_note(&tf.raw_note).payload.and_then(|p| p.id);
                                !tid.is_some_and(|id| remove_ids.contains(&id))
                            });
                            doc.modified = true;
                        }
                        BatchOp::SetNote {
                            target_id,
                            note_payload,
                        } => match id_map.get(target_id).copied() {
                            Some(ItemRef::Group(idx, _)) => {
                                let grp = &mut doc.groups[idx];
                                let mut merged = grp.note_payload.clone().unwrap_or_default();
                                merged.id = Some(target_id.clone());
                                if note_payload.panel_source.is_some() {
                                    merged.panel_source.clone_from(&note_payload.panel_source);
                                }
                                if !note_payload.recorded_fixes.is_empty() {
                                    merged
                                        .recorded_fixes
                                        .clone_from(&note_payload.recorded_fixes);
                                }
                                if note_payload.confirmed_raster_class.is_some() {
                                    merged.confirmed_raster_class =
                                        note_payload.confirmed_raster_class.clone();
                                }
                                grp.note_payload = Some(merged);
                                changed_items.push(ChangedItemSummary {
                                    id: Some(target_id.clone()),
                                    typename: "GroupItem".to_owned(),
                                    geometric_bounds_pt: grp.geometric_bounds_pt,
                                });
                                doc.modified = true;
                            }
                            Some(ItemRef::Text(idx, _)) => {
                                let tf = &mut doc.text_frames[idx];
                                let decoded = decode_note(&tf.raw_note);
                                let mut merged = decoded.payload.unwrap_or_default();
                                merged.id = Some(target_id.clone());
                                if !note_payload.recorded_fixes.is_empty() {
                                    merged
                                        .recorded_fixes
                                        .clone_from(&note_payload.recorded_fixes);
                                }
                                if let Ok(enc) = encode_note(&decoded.user_note, &merged) {
                                    tf.raw_note = enc;
                                }
                                doc.modified = true;
                            }
                            _ => {}
                        },
                        _ => {
                            doc.modified = true;
                        }
                    }
                }

                let updated_fp = doc.fingerprint();
                json!({
                    "ok": true,
                    "stage": "apply",
                    "mutated": !req.ops.is_empty(),
                    "applied_count": req.ops.len(),
                    "changed_items": changed_items,
                    "fingerprint": updated_fp
                })
            }
            other => {
                json!({
                    "ok": false,
                    "stage": "dispatch",
                    "error_code": "UNKNOWN_COMMAND",
                    "message": format!("Unknown command: {other}")
                })
            }
        };

        std::fs::write(response_path, serde_json::to_string(&response_json)?)?;
        Ok("OK".to_owned())
    }
}

fn replace_ascii_minus_before_digits(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 4);
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '-' && idx + 1 < chars.len() && chars[idx + 1].is_ascii_digit() {
            let valid_prefix = idx == 0
                || chars[idx - 1].is_whitespace()
                || matches!(chars[idx - 1], '(' | '[' | '=' | ',' | ':' | '/' | '^');
            if valid_prefix {
                out.push('\u{2212}');
                continue;
            }
        }
        out.push(ch);
    }
    out
}
