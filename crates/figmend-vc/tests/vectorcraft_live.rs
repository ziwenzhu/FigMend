//! Runs FigMend's adapter against a real `vectorcraft-cli`.
//!
//! Ignored by default because it needs VectorCraft installed:
//! `cargo test -p figmend-vc --test vectorcraft_live -- --ignored`
//!
//! The session is headless (`--safe-mode mcp --headless`), so a VectorCraft window that is open
//! at the same time is not touched, and it works on a copy in a temporary folder.

use std::path::PathBuf;

use figmend_pdf::inspect_pdf_bytes;
use figmend_vc::{SubprocessVcBackend, VcBatchRequest, VcExecutionEngine, VcFixOp};
use serde_json::Value;

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(name)
}

/// Ids of every object of `kind` in a `doc_inspect` tree.
fn ids_of_kind(node: &Value, kind: &str, out: &mut Vec<u64>) {
    match node {
        Value::Object(map) => {
            if map.get("kind").and_then(Value::as_str) == Some(kind)
                && let Some(id) = map.get("id").and_then(Value::as_u64)
            {
                out.push(id);
            }
            map.values().for_each(|v| ids_of_kind(v, kind, out));
        }
        Value::Array(items) => items.iter().for_each(|v| ids_of_kind(v, kind, out)),
        _ => {}
    }
}

#[tokio::test]
#[ignore = "needs VectorCraft installed (vectorcraft-cli on PATH, in FIGMEND_VC_CLI, or the default Windows folder)"]
async fn real_vectorcraft_runs_the_fix_steps_and_exports_a_readable_pdf() {
    let mut backend = SubprocessVcBackend::new();
    assert!(
        backend.cli_spec().is_some(),
        "vectorcraft-cli was not found; set FIGMEND_VC_CLI to its path"
    );
    // Ask VectorCraft itself, not FigMend's PDF reader.
    backend.prefer_pdf_for_compatible = false;
    backend.open_from_pdf_page = true;

    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("in.pdf");
    let output = dir.path().join("out.pdf");
    std::fs::copy(golden("noncompliant_nature_2panel.pdf"), &input).expect("copy golden figure");
    let source_bytes = std::fs::read(&input).expect("read copy");
    let before = inspect_pdf_bytes(&source_bytes).expect("inspect source");
    let width_before = before.pages[0].effective_artboard_mm().width_mm;

    let inspected = backend
        .inspect_async(&source_bytes, Some(&input))
        .await
        .expect("VectorCraft opens the figure");
    assert_eq!(inspected.engine, VcExecutionEngine::VectorCraftSubprocess);
    let tree = inspected.vc_inspect_json.expect("doc_inspect tree");
    let (mut text_ids, mut path_ids) = (Vec::new(), Vec::new());
    ids_of_kind(&tree, "Type", &mut text_ids);
    ids_of_kind(&tree, "Path", &mut path_ids);
    assert!(!text_ids.is_empty(), "VectorCraft found no text objects");
    assert!(!path_ids.is_empty(), "VectorCraft found no paths");

    let steps: Vec<_> = [
        VcFixOp::SetTextFormat {
            node_ids: text_ids.clone(),
            font_family: "Arial".to_owned(),
            size_pt: Some(7.0),
        },
        VcFixOp::SetStrokeWidth {
            node_ids: vec![path_ids[0]],
            width_pt: 0.5,
        },
        VcFixOp::SetRasterEffectsPpi { ppi: 600.0 },
        VcFixOp::ResizeArtboardWidthMm {
            artboard_index: 0,
            scale_factor: 0.8,
            target_width_pt: 0.0,
            target_height_pt: 0.0,
        },
    ]
    .into_iter()
    .flat_map(VcFixOp::into_vc_steps)
    .collect();
    let step_count = steps.len();

    let result = backend
        .run_mcp_batch_session(
            Some(&input),
            &VcBatchRequest::atomic("FigMend live test", steps),
            false,
            Some(&output),
        )
        .await
        .expect("VectorCraft runs the batch and exports");
    assert_eq!(result.failed, 0, "{:?}", result.results);
    assert_eq!(result.completed, step_count);

    let exported = std::fs::read(&output).expect("exported PDF exists");
    let after = inspect_pdf_bytes(&exported).expect("FigMend reads VectorCraft's PDF");
    let width_after = after.pages[0].effective_artboard_mm().width_mm;
    assert!(
        width_after < width_before * 0.95,
        "artboard should be narrower after scaling to 80%: {width_before:.1} -> {width_after:.1} mm"
    );
    assert!(!after.texts.is_empty(), "text survived as text");
    // The source was not written to.
    assert_eq!(std::fs::read(&input).expect("reread"), source_bytes);
}
