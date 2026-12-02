//! Runs a FigMend fix plan in VectorCraft.
//!
//! A fix plan names text and strokes as FigMend's PDF reader sees them. VectorCraft has its
//! own object ids, so each target is matched to a VectorCraft object by its text and its
//! position, and the matched ids go into one atomic `command_batch`.

use std::collections::BTreeMap;
use std::path::Path;

use figmend_model::{ArtboardRect, BackendOp, FigureModel, OpTarget};
use serde_json::{Value, json};

use crate::subprocess::SubprocessVcBackend;
use crate::types::{VcBatchRequest, VcCommandStep, VcError};

const MM_PER_PT: f64 = 25.4 / 72.0;

/// What became of a fix plan when it was translated for VectorCraft.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VcPlanTranslation {
    pub steps: Vec<VcCommandStep>,
    /// Plan operations that are part of `steps`.
    pub applied: usize,
    /// Why the remaining operations were left out, one sentence per reason.
    pub unapplied: Vec<String>,
}

/// One object of VectorCraft's `doc_inspect` tree, in millimetres from the first artboard's
/// top-left corner (VectorCraft's own origin, and FigMend's for a single-artboard figure).
#[derive(Debug, Clone)]
struct VcObject {
    id: u64,
    is_text: bool,
    text: String,
    has_stroke: bool,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl VcObject {
    fn centre(&self) -> (f64, f64) {
        (
            (self.left + self.right) / 2.0,
            (self.top + self.bottom) / 2.0,
        )
    }
}

fn collect_objects(node: &Value, out: &mut BTreeMap<u64, VcObject>) {
    match node {
        Value::Object(map) => {
            if let (Some(id), Some(kind), Some(b)) = (
                map.get("id").and_then(Value::as_u64),
                map.get("kind").and_then(Value::as_str),
                map.get("bounds"),
            ) {
                let f = |k: &str| b.get(k).and_then(Value::as_f64).unwrap_or(0.0) * MM_PER_PT;
                let (x, y) = (f("x"), f("y"));
                out.entry(id).or_insert_with(|| VcObject {
                    id,
                    is_text: kind == "Type",
                    text: map
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    has_stroke: map
                        .get("stroke")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.eq_ignore_ascii_case("none")),
                    left: x,
                    top: y,
                    right: x + f("width"),
                    bottom: y + f("height"),
                });
            }
            map.values().for_each(|v| collect_objects(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_objects(v, out)),
        _ => {}
    }
}

/// Text without whitespace: the PDF reader and VectorCraft differ in where they put spaces.
fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn rect_centre(r: ArtboardRect) -> (f64, f64) {
    (
        (r.left.value() + r.right.value()) / 2.0,
        (r.top.value() + r.bottom.value()) / 2.0,
    )
}

/// The VectorCraft text object holding `content` at `bounds`: one with exactly that text
/// nearby, else one whose text contains it and whose box covers it (a line of a paragraph, or
/// a piece of a line the PDF stores in parts). The flag says whether the match was exact.
fn match_text(objects: &[VcObject], content: &str, bounds: ArtboardRect) -> Option<(u64, bool)> {
    let want = squash(content);
    if want.is_empty() {
        return None;
    }
    let (cx, cy) = rect_centre(bounds);
    let dist = |o: &VcObject| {
        let (ox, oy) = o.centre();
        (ox - cx).hypot(oy - cy)
    };
    let exact = objects
        .iter()
        .filter(|o| o.is_text && squash(&o.text) == want && dist(o) < 10.0)
        .min_by(|a, b| dist(a).total_cmp(&dist(b)));
    if let Some(o) = exact {
        return Some((o.id, true));
    }
    const SLACK_MM: f64 = 3.0;
    objects
        .iter()
        .filter(|o| {
            o.is_text
                && squash(&o.text).contains(&want)
                && cx >= o.left - SLACK_MM
                && cx <= o.right + SLACK_MM
                && cy >= o.top - SLACK_MM
                && cy <= o.bottom + SLACK_MM
        })
        .min_by(|a, b| {
            let area = |o: &VcObject| (o.right - o.left) * (o.bottom - o.top);
            area(a).total_cmp(&area(b))
        })
        .map(|o| (o.id, false))
}

/// The stroked VectorCraft object whose box matches `bounds` within a millimetre.
fn match_stroke(objects: &[VcObject], bounds: ArtboardRect) -> Option<u64> {
    let diff = |o: &VcObject| {
        (o.left - bounds.left.value())
            .abs()
            .max((o.top - bounds.top.value()).abs())
            .max((o.right - bounds.right.value()).abs())
            .max((o.bottom - bounds.bottom.value()).abs())
    };
    objects
        .iter()
        .filter(|o| o.has_stroke && !o.is_text && diff(o) < 1.0)
        .min_by(|a, b| diff(a).total_cmp(&diff(b)))
        .map(|o| o.id)
}

#[derive(Default, Clone, PartialEq)]
struct TextEdit {
    font: Option<String>,
    style: Option<&'static str>,
    size: Option<f64>,
    text: Option<String>,
}

/// Translates `ops` (planned against `model`) into VectorCraft steps, using the `doc_inspect`
/// tree of the same file. `model` must have a single artboard.
pub fn translate_plan(
    model: &FigureModel,
    ops: &[BackendOp],
    vc_tree: &Value,
) -> VcPlanTranslation {
    let mut by_id = BTreeMap::new();
    collect_objects(vc_tree, &mut by_id);
    let objects: Vec<VcObject> = by_id.into_values().collect();

    let text_of = |target: &OpTarget| match target {
        OpTarget::Id(id) => model.texts.iter().find(|t| t.id.as_deref() == Some(id)),
        OpTarget::Locator(_) => None,
    };
    let stroke_of = |target: &OpTarget| match target {
        OpTarget::Id(id) => model.strokes.iter().find(|s| s.id.as_deref() == Some(id)),
        OpTarget::Locator(_) => None,
    };

    let mut out = VcPlanTranslation::default();
    let mut document_steps = Vec::new();
    let mut text_edits: BTreeMap<u64, TextEdit> = BTreeMap::new();
    let mut stroke_ids: BTreeMap<u64, f64> = BTreeMap::new();
    let (mut unmatched_text, mut unmatched_strokes, mut unsupported) = (0usize, 0usize, 0usize);

    for op in ops {
        match op {
            BackendOp::SetRasterEffectsDpi { dpi } => {
                document_steps.push(VcCommandStep::new(
                    "document.rasterEffectsSettings",
                    json!({ "resolution": dpi.value() }),
                ));
                out.applied += 1;
            }
            BackendOp::ResizeToWidth {
                artboard_index,
                target_width,
            } => {
                let Some(ab) = model.artboards.iter().find(|a| a.index == *artboard_index) else {
                    unsupported += 1;
                    continue;
                };
                let (w, h) = (ab.rect.width().value(), ab.rect.height().value());
                if w <= 0.0 {
                    unsupported += 1;
                    continue;
                }
                // The artboard and everything on it shrink together about the artboard's
                // corner, which is what FigMend's PDF engine does with the page.
                let factor = target_width.value() / w;
                document_steps.extend([
                    VcCommandStep::new("select.all", json!({})),
                    VcCommandStep::new(
                        "object.scale",
                        json!({ "sx": factor * 100.0, "strokes": true, "origin": [0.0, 0.0] }),
                    ),
                    VcCommandStep::new(
                        "artboard.setProps",
                        json!({
                            "index": artboard_index,
                            "width": w * factor / MM_PER_PT,
                            "height": h * factor / MM_PER_PT,
                        }),
                    ),
                    VcCommandStep::new("select.none", json!({})),
                ]);
                out.applied += 1;
            }
            BackendOp::SetFonts {
                target,
                font_family,
                size,
                transcoded_text,
            } => {
                let Some((id, exact)) =
                    text_of(target).and_then(|t| match_text(&objects, &t.content, t.bounds))
                else {
                    unmatched_text += 1;
                    continue;
                };
                // The plan carries a label's weight as a family suffix.
                let (family, style) = match font_family.strip_suffix(" Bold") {
                    Some(f) => (f, Some("Bold")),
                    None => match font_family.strip_suffix(" Regular") {
                        Some(f) => (f, Some("Regular")),
                        None => (font_family.as_str(), None),
                    },
                };
                let edit = text_edits.entry(id).or_default();
                edit.font.get_or_insert_with(|| family.to_owned());
                if edit.style.is_none() {
                    edit.style = style;
                }
                if edit.size.is_none() {
                    edit.size = size.map(|s| s.value());
                }
                // New text is only safe to write when the whole object is the target.
                if exact && edit.text.is_none() {
                    edit.text.clone_from(transcoded_text);
                }
                out.applied += 1;
            }
            BackendOp::FixMicroTypography {
                target,
                replacement_text: new_text,
            }
            | BackendOp::EditText { target, new_text } => {
                match text_of(target).and_then(|t| match_text(&objects, &t.content, t.bounds)) {
                    Some((id, true)) => {
                        text_edits
                            .entry(id)
                            .or_default()
                            .text
                            .get_or_insert_with(|| new_text.clone());
                        out.applied += 1;
                    }
                    _ => unmatched_text += 1,
                }
            }
            BackendOp::EnforceMinStroke { target, min_width } => {
                match stroke_of(target).and_then(|s| match_stroke(&objects, s.bounds)) {
                    Some(id) => {
                        stroke_ids.entry(id).or_insert(min_width.value());
                        out.applied += 1;
                    }
                    None => unmatched_strokes += 1,
                }
            }
            BackendOp::ConsolidateText { .. }
            | BackendOp::AddPanelLabels { .. }
            | BackendOp::RemapColors { .. }
            | BackendOp::MoveItem { .. }
            | BackendOp::DeleteItem { .. } => unsupported += 1,
        }
    }

    out.steps = document_steps;
    for (id, edit) in &text_edits {
        if let Some(text) = &edit.text {
            out.steps.push(VcCommandStep::new(
                "text.setText",
                json!({ "id": id, "text": text }),
            ));
        }
    }
    // One `text.setStyle` per distinct style, one `stroke.set` per distinct weight.
    let mut styles: Vec<(TextEdit, Vec<u64>)> = Vec::new();
    for (id, edit) in text_edits {
        let key = TextEdit { text: None, ..edit };
        if key == TextEdit::default() {
            continue;
        }
        match styles.iter_mut().find(|(k, _)| *k == key) {
            Some((_, ids)) => ids.push(id),
            None => styles.push((key, vec![id])),
        }
    }
    for (style, ids) in styles {
        let mut params = json!({ "ids": ids });
        if let Some(font) = style.font {
            params["font"] = json!(font);
        }
        if let Some(s) = style.style {
            params["style"] = json!(s);
        }
        if let Some(size) = style.size {
            params["size"] = json!(size);
        }
        out.steps.push(VcCommandStep::new("text.setStyle", params));
    }
    let mut weights: Vec<(f64, Vec<u64>)> = Vec::new();
    for (id, w) in stroke_ids {
        match weights.iter_mut().find(|(k, _)| (*k - w).abs() < 1e-9) {
            Some((_, ids)) => ids.push(id),
            None => weights.push((w, vec![id])),
        }
    }
    for (weight, ids) in weights {
        out.steps.push(VcCommandStep::new(
            "stroke.set",
            json!({ "ids": ids, "weight": weight }),
        ));
    }

    let mut note = |n: usize, what: &str| {
        if n > 0 {
            out.unapplied.push(format!("{n} {what}"));
        }
    };
    note(
        unmatched_text,
        "text change(s) had no matching VectorCraft text object",
    );
    note(
        unmatched_strokes,
        "stroke change(s) had no matching VectorCraft path",
    );
    note(
        unsupported,
        "operation(s) are not available through VectorCraft yet (panel labels, colour remapping, moving or deleting objects)",
    );
    out
}

/// Opens a temporary copy of `source` in a headless VectorCraft session, applies `ops`, and
/// exports the result as a PDF to `out_pdf`. `source` is never opened for writing, and a
/// VectorCraft window the user has open is not involved.
///
/// With `import_pdf`, VectorCraft's reading of the file is exported there first, before any
/// change, so it can be compared with the original.
pub async fn fix_with_vectorcraft(
    source: &Path,
    model: &FigureModel,
    ops: &[BackendOp],
    out_pdf: &Path,
    import_pdf: Option<&Path>,
) -> Result<VcPlanTranslation, VcError> {
    let mut backend = SubprocessVcBackend::new();
    if backend.cli_spec().is_none() {
        return Err(VcError::CliNotFound);
    }
    // VectorCraft's own view of the file is what the ids come from, and that view is taken
    // from the PDF page: the page defines how the figure looks, and it is what FigMend's
    // reader planned against.
    backend.prefer_pdf_for_compatible = false;
    backend.open_from_pdf_page = true;

    let dir = tempfile::tempdir()?;
    let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("ai");
    let copy = dir.path().join(format!("figure.{ext}"));
    std::fs::copy(source, &copy)?;
    let bytes = std::fs::read(&copy)?;

    let tree = backend
        .inspect_async(&bytes, Some(&copy))
        .await?
        .vc_inspect_json
        .ok_or_else(|| VcError::ToolError {
            tool: "doc_inspect".to_owned(),
            message: "VectorCraft returned no document tree".to_owned(),
        })?;
    if let Some(import_pdf) = import_pdf {
        backend
            .run_mcp_batch_session(
                Some(&copy),
                &VcBatchRequest::atomic(
                    "FigMend import check",
                    vec![VcCommandStep::new("select.none", json!({}))],
                ),
                false,
                Some(import_pdf),
            )
            .await?;
    }
    let translation = translate_plan(model, ops, &tree);
    let result = backend
        .run_mcp_batch_session(
            Some(&copy),
            &VcBatchRequest::atomic("FigMend fix", translation.steps.clone()),
            false,
            Some(out_pdf),
        )
        .await?;
    if result.failed > 0 {
        return Err(VcError::ToolError {
            tool: "command_batch".to_owned(),
            message: format!(
                "{} of {} VectorCraft step(s) failed: {}",
                result.failed,
                translation.steps.len(),
                serde_json::to_string(&result.results).unwrap_or_default()
            ),
        });
    }
    Ok(translation)
}

#[cfg(test)]
mod tests {
    use figmend_model::{ArtboardMm, EffectivePt, Ppi};

    use super::*;

    fn model() -> FigureModel {
        serde_json::from_value(json!({
            "artboards": [{ "index": 0, "name": "Fig 1",
                "rect": { "left": 0.0, "top": 0.0, "right": 200.0, "bottom": 100.0 } }],
            "texts": [
                { "id": "t_label", "content": "A", "font_family": "Arial", "local_size": 16.0,
                  "effective_size": 16.0, "role": "panel_label",
                  "bounds": { "left": 4.0, "top": 4.0, "right": 8.0, "bottom": 10.0 },
                  "placement": { "kind": "on_artboard", "artboard_index": 0 } },
                { "id": "t_piece", "content": "of Survival", "font_family": "Arial",
                  "local_size": 4.0, "effective_size": 4.0,
                  "bounds": { "left": 30.0, "top": 50.0, "right": 45.0, "bottom": 52.0 },
                  "placement": { "kind": "on_artboard", "artboard_index": 0 } },
                { "id": "t_gone", "content": "not in VectorCraft", "font_family": "Arial",
                  "local_size": 4.0, "effective_size": 4.0,
                  "bounds": { "left": 150.0, "top": 50.0, "right": 180.0, "bottom": 52.0 },
                  "placement": { "kind": "on_artboard", "artboard_index": 0 } }
            ],
            "strokes": [
                { "id": "s_axis", "local_width": 0.1, "effective_width": 0.1,
                  "bounds": { "left": 20.0, "top": 60.0, "right": 60.0, "bottom": 60.0 },
                  "placement": { "kind": "on_artboard", "artboard_index": 0 } }
            ],
            "rasters": [], "colors": [], "document_color_mode": "rgb", "panels": [],
            "fingerprint": { "artboard_count": 1, "item_count": 4 }, "source": "pdf_fallback",
        }))
        .expect("model")
    }

    /// A `doc_inspect` tree in points, with the same object listed twice as VectorCraft does.
    fn tree() -> Value {
        let pt = |mm: f64| mm / MM_PER_PT;
        let label = json!({ "id": 11, "kind": "Type", "text": "A",
            "bounds": { "x": pt(4.1), "y": pt(4.2), "width": pt(4.0), "height": pt(6.0) } });
        json!({
            "layers": [{ "id": 1, "kind": "Layer", "children": [
                label.clone(),
                { "id": 12, "kind": "Type", "text": "Proportion of Survival",
                  "bounds": { "x": pt(18.0), "y": pt(49.5), "width": pt(28.0), "height": pt(3.0) } },
                { "id": 13, "kind": "Path", "stroke": "#231f20", "strokeWidth": 0.1,
                  "bounds": { "x": pt(20.0), "y": pt(60.0), "width": pt(40.0), "height": 0.0 } },
                { "id": 14, "kind": "Path", "stroke": "None",
                  "bounds": { "x": pt(20.0), "y": pt(60.0), "width": pt(40.0), "height": 0.0 } }
            ]}],
            "objects": [label],
        })
    }

    fn id(s: &str) -> OpTarget {
        OpTarget::Id(s.to_owned())
    }

    #[test]
    fn plan_targets_are_matched_to_vectorcraft_objects() {
        let ops = vec![
            BackendOp::SetRasterEffectsDpi {
                dpi: Ppi::new(600.0),
            },
            BackendOp::ResizeToWidth {
                artboard_index: 0,
                target_width: ArtboardMm::new(100.0),
            },
            BackendOp::SetFonts {
                target: id("t_label"),
                font_family: "Arial Bold".to_owned(),
                size: Some(EffectivePt::new(8.0)),
                transcoded_text: Some("a".to_owned()),
            },
            // A piece of a line: the whole VectorCraft object takes the size, not new text.
            BackendOp::SetFonts {
                target: id("t_piece"),
                font_family: "Arial".to_owned(),
                size: Some(EffectivePt::new(6.0)),
                transcoded_text: Some("of Survival!".to_owned()),
            },
            BackendOp::SetFonts {
                target: id("t_gone"),
                font_family: "Arial".to_owned(),
                size: None,
                transcoded_text: None,
            },
            BackendOp::EnforceMinStroke {
                target: id("s_axis"),
                min_width: EffectivePt::new(0.5),
            },
            BackendOp::RemapColors { mappings: vec![] },
        ];
        let t = translate_plan(&model(), &ops, &tree());
        assert_eq!(t.applied, 5);
        assert_eq!(t.unapplied.len(), 2, "{:?}", t.unapplied);
        assert!(t.unapplied[0].starts_with("1 text change"));

        let find = |cmd: &str| -> Vec<&Value> {
            t.steps
                .iter()
                .filter(|s| s.id == cmd)
                .map(|s| &s.params)
                .collect()
        };
        assert_eq!(find("document.rasterEffectsSettings").len(), 1);
        let scale = find("object.scale")[0];
        assert!((scale["sx"].as_f64().expect("sx") - 50.0).abs() < 1e-9);
        assert_eq!(scale["strokes"], json!(true));
        let ab = find("artboard.setProps")[0];
        assert!((ab["width"].as_f64().expect("w") * MM_PER_PT - 100.0).abs() < 1e-6);
        assert!((ab["height"].as_f64().expect("h") * MM_PER_PT - 50.0).abs() < 1e-6);

        // Only the exactly matched label gets new text.
        assert_eq!(
            find("text.setText"),
            vec![&json!({ "id": 11, "text": "a" })]
        );
        let styles = find("text.setStyle");
        assert_eq!(styles.len(), 2);
        assert!(
            styles
                .contains(&&json!({ "ids": [11], "font": "Arial", "style": "Bold", "size": 8.0 }))
        );
        assert!(styles.contains(&&json!({ "ids": [12], "font": "Arial", "size": 6.0 })));
        // The stroked path, not the unstroked one in the same place.
        assert_eq!(
            find("stroke.set"),
            vec![&json!({ "ids": [13], "weight": 0.5 })]
        );

        // The resize comes before the size changes, which are final sizes.
        let pos = |cmd: &str| t.steps.iter().position(|s| s.id == cmd).expect(cmd);
        assert!(pos("object.scale") < pos("text.setStyle"));
    }
}
