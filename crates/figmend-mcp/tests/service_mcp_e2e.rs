#![deny(clippy::print_stdout)]

use std::fs;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use figmend_ai::{
    ArtboardDump, ColorDump, GroupDump, ImageDump, ImageKind, MockDocumentState,
    MockIllustratorTransport, MockStroke, MockTextFrame, PT_PER_MM,
};
use figmend_core::{FigmendService, ServiceConfig};
use figmend_mcp::{JsonRpcResponse, MCP_PROTOCOL_2025_03_26, RequestId, build_service_mcp_server};
use figmend_model::compute_blake3_hex;
use figmend_pdf::lopdf::{
    Document as LopdfDoc, Object, Stream, content::Content, content::Operation, dictionary,
};
use figmend_vc::ResilientVcAdapter;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// Generates a valid 1-page vector PDF in memory using `lopdf`.
fn make_test_pdf_bytes(width_mm: f64, stroke_pt: f64) -> Vec<u8> {
    let mut doc = LopdfDoc::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content = Content {
        operations: vec![
            Operation::new("w", vec![stroke_pt.into()]),
            Operation::new("RG", vec![0.1.into(), 0.2.into(), 0.8.into()]),
            Operation::new("m", vec![18.0.into(), 24.0.into()]),
            Operation::new("l", vec![190.0.into(), 110.0.into()]),
            Operation::new("S", vec![]),
        ],
    };
    let stream_id = doc.add_object(Stream::new(
        dictionary! {},
        content.encode().expect("encode"),
    ));
    let w_pt = width_mm * PT_PER_MM;
    let h_pt = 70.0 * PT_PER_MM;
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.0.into(), 0.0.into(), w_pt.into(), h_pt.into()],
        "Contents" => stream_id,
        "Resources" => dictionary! {},
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save pdf");
    out
}

/// Builds a crisp 48x48 flat-color schematic RGBA8 image (black cross on white background)
/// suitable for `LineArt` tracing verification.
fn build_schematic_line_art_png_base64() -> String {
    let mut rgba = vec![255_u8; 48 * 48 * 4];
    for y in 8..40 {
        for x in 21..27 {
            let off = (y * 48 + x) * 4;
            rgba[off] = 0;
            rgba[off + 1] = 0;
            rgba[off + 2] = 0;
        }
    }
    for y in 21..27 {
        for x in 8..40 {
            let off = (y * 48 + x) * 4;
            rgba[off] = 0;
            rgba[off + 1] = 0;
            rgba[off + 2] = 0;
        }
    }
    let png_bytes = figmend_mcp::encode_rgba_to_png(&rgba, 48, 48).expect("encode png");
    BASE64_STANDARD.encode(png_bytes)
}

async fn rpc_call(
    w: &mut DuplexStream,
    r: &mut BufReader<DuplexStream>,
    id: i64,
    method: &str,
    params: Value,
) -> JsonRpcResponse {
    let mut line = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .unwrap();
    line.push('\n');
    w.write_all(line.as_bytes()).await.unwrap();
    w.flush().await.unwrap();

    let mut resp_line = String::new();
    let n = r.read_line(&mut resp_line).await.unwrap();
    assert!(n > 0, "unexpected EOF on RPC id={id} ({method})");
    let resp: JsonRpcResponse = serde_json::from_str(&resp_line).expect("valid JSON-RPC line");
    assert_eq!(resp.id, Some(RequestId::Number(id)));
    resp
}

#[tokio::test]
async fn full_service_mcp_resources_schemas_headless_illustrator_and_trace_workflows() {
    let dir = tempdir().expect("tempdir");
    let fig1_pdf = dir.path().join("Fig1_noncompliant.pdf");
    let fig2_pdf = dir.path().join("Fig2_compliant.pdf");
    let master_ai = dir.path().join("MasterFig.ai");

    // Fig1 has width 96 mm (fails Nature 89 mm single-column) and thin 0.12 pt stroke (< 0.25 pt).
    fs::write(&fig1_pdf, make_test_pdf_bytes(96.0, 0.12)).unwrap();
    fs::write(&fig2_pdf, make_test_pdf_bytes(89.0, 0.50)).unwrap();
    fs::write(&master_ai, make_test_pdf_bytes(96.0, 0.12)).unwrap();

    let mock_doc = MockDocumentState {
        document_path: Some(master_ai.display().to_string()),
        raster_effects_dpi: 72.0,
        artboards: vec![ArtboardDump {
            index: 0,
            name: "Main Fig 1".to_owned(),
            rect_pt: [0.0, 0.0, 96.0 * PT_PER_MM, -90.0 * PT_PER_MM],
        }],
        groups: vec![GroupDump {
            id: None,
            name: "panel_a".to_owned(),
            artboard_index: Some(0),
            layer_path: vec!["Layer 1".to_owned()],
            locked: false,
            clipped: false,
            geometric_bounds_pt: [
                5.0 * PT_PER_MM,
                -5.0 * PT_PER_MM,
                45.0 * PT_PER_MM,
                -55.0 * PT_PER_MM,
            ],
            note_payload: None,
        }],
        text_frames: vec![MockTextFrame {
            name: "symbol_unit".to_owned(),
            layer_path: vec!["Layer 1".to_owned()],
            locked: false,
            geometric_bounds_pt: [
                10.0 * PT_PER_MM,
                -15.0 * PT_PER_MM,
                28.0 * PT_PER_MM,
                -19.0 * PT_PER_MM,
            ],
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            contents: "10 mM".to_owned(),
            font_name: "Symbol".to_owned(),
            font_family: "Symbol".to_owned(),
            font_style: "Regular".to_owned(),
            size_pt: 4.0,
            fill_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            raw_note: "Author note".to_owned(),
        }],
        strokes: vec![MockStroke {
            name: "hairline_axis".to_owned(),
            layer_path: vec!["Layer 1".to_owned()],
            locked: false,
            geometric_bounds_pt: [
                8.0 * PT_PER_MM,
                -40.0 * PT_PER_MM,
                40.0 * PT_PER_MM,
                -40.0 * PT_PER_MM,
            ],
            stroke_width_pt: 0.12,
            stroke_color: ColorDump::Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            filled: false,
            fill_color: None,
            raw_note: String::new(),
        }],
        images: vec![
            ImageDump {
                id: Some("blot_1".to_owned()),
                kind: ImageKind::Raster,
                name: "western_blot".to_owned(),
                artboard_index: Some(0),
                layer_path: vec!["Layer 1".to_owned()],
                locked: false,
                geometric_bounds_pt: [50.0, -10.0, 58.0, -18.0],
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                width_pt: 8.0,
                height_pt: 8.0,
                file_path: None,
                embedded: true,
                pixel_width: Some(48),
                pixel_height: Some(48),
                blake3_file_hash: Some(compute_blake3_hex(b"blot_pixels")),
                note_payload: None,
            },
            ImageDump {
                id: Some("icon_1".to_owned()),
                kind: ImageKind::Raster,
                name: "schematic_icon".to_owned(),
                artboard_index: Some(0),
                layer_path: vec!["Layer 1".to_owned()],
                locked: false,
                geometric_bounds_pt: [70.0, -10.0, 78.0, -18.0],
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                width_pt: 8.0,
                height_pt: 8.0,
                file_path: None,
                embedded: true,
                pixel_width: Some(48),
                pixel_height: Some(48),
                blake3_file_hash: Some(compute_blake3_hex(b"icon_pixels")),
                note_payload: None,
            },
        ],
        ..Default::default()
    };

    let mock_transport = MockIllustratorTransport::with_document(mock_doc);
    let service = Arc::new(
        FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(mock_transport),
            true,
        )
        .expect("build FigmendService"),
    );

    let mcp_server = build_service_mcp_server(Arc::clone(&service));
    let (mut client_w, server_r) = tokio::io::duplex(256 * 1024);
    let (server_w, client_r) = tokio::io::duplex(256 * 1024);

    let srv_handle = tokio::spawn(async move { mcp_server.serve_io(server_r, server_w).await });
    let mut client_r = BufReader::new(client_r);

    // 1. Initialize & verify all 29 tool schemas in `tools/list`
    let init = rpc_call(
        &mut client_w,
        &mut client_r,
        1,
        "initialize",
        json!({
            "protocolVersion": MCP_PROTOCOL_2025_03_26,
            "capabilities": {},
            "clientInfo": { "name": "figmend-e2e-test", "version": "0.1.0" }
        }),
    )
    .await;
    assert_eq!(
        init.result.unwrap()["protocolVersion"],
        MCP_PROTOCOL_2025_03_26
    );

    let tools_resp = rpc_call(&mut client_w, &mut client_r, 2, "tools/list", json!({})).await;
    let tools = tools_resp.result.unwrap()["tools"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(tools.len(), 29, "expected all 29 v1 + tools");
    for tool in &tools {
        assert_eq!(
            tool["inputSchema"]["type"], "object",
            "tool {} missing object schema",
            tool["name"]
        );
        assert!(
            tool["inputSchema"]["properties"].is_object(),
            "tool {} missing properties map",
            tool["name"]
        );
    }

    // 2. Verify MCP Resources (`figmend://profiles` & `figmend://profiles/nature`)
    let prof_catalog = rpc_call(
        &mut client_w,
        &mut client_r,
        3,
        "resources/read",
        json!({ "uri": "figmend://profiles" }),
    )
    .await;
    let cat_json: Value = serde_json::from_str(
        prof_catalog.result.unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cat_json["count"], 8);

    let nature_res = rpc_call(
        &mut client_w,
        &mut client_r,
        4,
        "resources/read",
        json!({ "uri": "figmend://profiles/nature" }),
    )
    .await;
    let nature_json: Value = serde_json::from_str(
        nature_res.result.unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(nature_json["id"], "nature");
    assert!(nature_json["variants"]["extended_data"].is_object());

    // 3. Headless compliance -> `overlay="findings"` PNG preview -> `diff_figures` -> `save_draft` gate
    let open_res = rpc_call(
        &mut client_w,
        &mut client_r,
        5,
        "tools/call",
        json!({
            "name": "open_figure",
            "arguments": { "path": fig1_pdf }
        }),
    )
    .await;
    let opened: Value = serde_json::from_str(
        open_res.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let h_headless = opened["handle"].as_str().unwrap().to_string();

    let comp_res = rpc_call(
        &mut client_w,
        &mut client_r,
        6,
        "tools/call",
        json!({
            "name": "check_compliance",
            "arguments": {
                "handle": h_headless,
                "profile": "nature",
                "column": "single",
                "artboard": "all"
            }
        }),
    )
    .await;
    let comp_json: Value = serde_json::from_str(
        comp_res.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(comp_json["passed"], false);

    // `render_preview` with `overlay="findings"` returns metadata + base64 PNG `ToolContent::Image`!
    let prev_res = rpc_call(
        &mut client_w,
        &mut client_r,
        7,
        "tools/call",
        json!({
            "name": "render_preview",
            "arguments": {
                "handle": h_headless,
                "width": 600,
                "overlay": "findings",
                "profile": "nature"
            }
        }),
    )
    .await;
    let prev_content = prev_res.result.unwrap()["content"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(prev_content.len(), 2);
    let prev_meta: Value = serde_json::from_str(prev_content[0]["text"].as_str().unwrap()).unwrap();
    assert!(prev_meta["annotated_findings_count"].as_u64().unwrap() >= 1);
    assert_eq!(prev_content[1]["type"], "image");
    assert_eq!(prev_content[1]["mimeType"], "image/png");
    let png_bytes = BASE64_STANDARD
        .decode(prev_content[1]["data"].as_str().unwrap())
        .unwrap();
    let decoded_preview = image::load_from_memory(&png_bytes).unwrap();
    assert_eq!(decoded_preview.width(), 600);

    // `diff_figures` between handle and `fig2_pdf` path
    let diff_res = rpc_call(
        &mut client_w,
        &mut client_r,
        8,
        "tools/call",
        json!({
            "name": "diff_figures",
            "arguments": {
                "old_source": h_headless,
                "new_source": fig2_pdf.display().to_string(),
                "width": 480
            }
        }),
    )
    .await;
    let diff_content = diff_res.result.unwrap()["content"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        diff_content.iter().any(|c| c["type"] == "image"),
        "diff_figures must include visual diff PNG Content::image"
    );

    // `save_draft` returns structured `isError: true` with collaborator recovery guidance when gated!
    let draft_res = rpc_call(
        &mut client_w,
        &mut client_r,
        9,
        "tools/call",
        json!({
            "name": "save_draft",
            "arguments": { "handle": h_headless }
        }),
    )
    .await;
    let draft_val = draft_res.result.unwrap();
    assert_eq!(draft_val["isError"], true);
    assert!(
        draft_val["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Recovery:")
    );

    // 4. Illustrator `ai_attach` -> `.mplstyle` `panel_inspect` -> `fix_compliance` -> `undo`
    let attach_res = rpc_call(
        &mut client_w,
        &mut client_r,
        10,
        "tools/call",
        json!({
            "name": "ai_attach",
            "arguments": { "path": master_ai }
        }),
    )
    .await;
    let attached_json: Value = serde_json::from_str(
        attach_res.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let h_ai = attached_json["handle"].as_str().unwrap().to_string();
    assert_eq!(attached_json["attached_live_illustrator"], true);

    let mplstyle_path = dir.path().join("panel_a.mplstyle");
    let pinspect_res = rpc_call(
        &mut client_w,
        &mut client_r,
        11,
        "tools/call",
        json!({
            "name": "panel_inspect",
            "arguments": {
                "handle": h_ai,
                "profile": "nature",
                "set_source": "panels/fig1a.pdf",
                "set_script": "scripts/plot_fig1a.py",
                "reexport_tool": "matplotlib",
                "write_style_path": mplstyle_path
            }
        }),
    )
    .await;
    assert_eq!(pinspect_res.result.unwrap()["isError"], false);
    let mplstyle_text = fs::read_to_string(&mplstyle_path).expect(".mplstyle written");
    assert!(mplstyle_text.contains("pdf.fonttype: 42"));
    assert!(mplstyle_text.contains("axes.unicode_minus: True"));

    let fix_res = rpc_call(
        &mut client_w,
        &mut client_r,
        12,
        "tools/call",
        json!({
            "name": "fix_compliance",
            "arguments": {
                "handle": h_ai,
                "profile": "nature",
                "column": "single"
            }
        }),
    )
    .await;
    let fix_json: Value = serde_json::from_str(
        fix_res.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fix_json["mutated"], true);
    assert_eq!(fix_json["compliance_after"]["passed"], true);

    let undo_res = rpc_call(
        &mut client_w,
        &mut client_r,
        13,
        "tools/call",
        json!({
            "name": "undo",
            "arguments": { "handle": h_ai }
        }),
    )
    .await;
    // Text and resize batches are not replay-undone: the
    // tool answers with an error that tells the user to use Illustrator's own undo.
    assert_eq!(undo_res.result.unwrap()["isError"], true);

    let refresh_res = rpc_call(
        &mut client_w,
        &mut client_r,
        14,
        "tools/call",
        json!({
            "name": "ai_refresh",
            "arguments": { "handle": h_ai }
        }),
    )
    .await;
    let refreshed_json: Value = serde_json::from_str(
        refresh_res.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    // The refused undo reverted nothing: the fix's 600 ppi setting is still in place.
    assert_eq!(refreshed_json["raster_effects_dpi"], 600.0);

    // 5. Research-Integrity Gates (`DataImage` trace refusal vs confirmed `LineArt` trace)
    let _ = rpc_call(
        &mut client_w,
        &mut client_r,
        15,
        "tools/call",
        json!({
            "name": "confirm_class",
            "arguments": {
                "handle": h_ai,
                "image": "blot_1",
                "class": "data_image"
            }
        }),
    )
    .await;

    let blot_trace = rpc_call(
        &mut client_w,
        &mut client_r,
        16,
        "tools/call",
        json!({
            "name": "trace_image",
            "arguments": {
                "handle": h_ai,
                "image": "blot_1",
                "image_base64": build_schematic_line_art_png_base64()
            }
        }),
    )
    .await;
    let blot_res = blot_trace.result.unwrap();
    assert_eq!(
        blot_res["isError"], true,
        "DataImage western blot MUST be refused by trace_image"
    );
    assert!(
        blot_res["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Recovery:")
    );

    // Confirm `icon_1` as `line_art` -> `trace_image` succeeds and records provenance!
    let _ = rpc_call(
        &mut client_w,
        &mut client_r,
        17,
        "tools/call",
        json!({
            "name": "confirm_class",
            "arguments": {
                "handle": h_ai,
                "image": "icon_1",
                "class": "line_art"
            }
        }),
    )
    .await;

    let icon_trace = rpc_call(
        &mut client_w,
        &mut client_r,
        18,
        "tools/call",
        json!({
            "name": "trace_image",
            "arguments": {
                "handle": h_ai,
                "image": "icon_1",
                "image_base64": build_schematic_line_art_png_base64()
            }
        }),
    )
    .await;
    let icon_res = icon_trace.result.unwrap();
    assert_eq!(
        icon_res["isError"], false,
        "confirmed LineArt trace failed: {icon_res}"
    );
    let trace_json: Value =
        serde_json::from_str(icon_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(trace_json["ssim"].as_f64().unwrap() >= 0.85);
    assert!(trace_json["traced_svg"].as_str().unwrap().contains("<svg"));

    drop(client_w);
    srv_handle.await.unwrap().expect("clean EOF");
}
