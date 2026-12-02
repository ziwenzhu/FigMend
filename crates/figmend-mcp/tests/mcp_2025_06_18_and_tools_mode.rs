#![deny(clippy::print_stdout)]

use std::collections::BTreeSet;
use std::fs;
use std::str::FromStr;
use std::sync::Arc;

use figmend_ai::{ArtboardDump, MockDocumentState, MockIllustratorTransport, PT_PER_MM};
use figmend_core::{FigmendService, ServiceConfig};
use figmend_mcp::{
    CallToolResult, FigmendMcpServer, HEADLESS_TOOL_NAMES, ILLUSTRATOR_ONLY_TOOL_NAMES,
    JsonRpcResponse, MCP_PROTOCOL_2024_11_05, MCP_PROTOCOL_2025_03_26, MCP_PROTOCOL_2025_06_18,
    McpHandler, RequestId, ServiceMcpHandler, ToolsExposureMode,
    build_service_mcp_server_with_mode, spike_report,
};
use figmend_pdf::lopdf::{
    Document as LopdfDoc, Object, Stream, content::Content, content::Operation, dictionary,
};
use figmend_vc::ResilientVcAdapter;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const EXPECTED_17_HEADLESS_TOOLS: &[&str] = &[
    "open_figure",
    "close_figure",
    "check_compliance",
    "batch_check",
    "diff_figures",
    "render_preview",
    "get_profile",
    "doctor",
    "fix_for_submission",
    "finish_output",
    "save_fix_plan",
    "save_draft",
    "panel_inspect",
    "cleanup_svg",
    "classify_rasters",
    "confirm_class",
    "trace_image",
];

const EXPECTED_12_ILLUSTRATOR_ONLY_TOOLS: &[&str] = &[
    "ai_attach",
    "fix_compliance",
    "apply_ops",
    "apply_plan",
    "ai_refresh",
    "undo",
    "export",
    "create_layout",
    "place_panel",
    "replace_panel",
    "normalize_panel",
    "ai_place_svg",
];

fn make_minimal_pdf(width_mm: f64, stroke_pt: f64) -> Vec<u8> {
    let mut doc = LopdfDoc::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content = Content {
        operations: vec![
            Operation::new("w", vec![stroke_pt.into()]),
            Operation::new("RG", vec![0.0.into(), 0.45.into(), 0.70.into()]),
            Operation::new("m", vec![15.0.into(), 20.0.into()]),
            Operation::new("l", vec![180.0.into(), 120.0.into()]),
            Operation::new("S", vec![]),
        ],
    };
    let stream_id = doc.add_object(Stream::new(
        dictionary! {},
        content.encode().expect("encode content"),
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
    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("save pdf");
    buf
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
    .expect("serialize request");
    line.push('\n');
    w.write_all(line.as_bytes()).await.expect("write request");
    w.flush().await.expect("flush request");

    let mut resp_line = String::new();
    let n = r.read_line(&mut resp_line).await.expect("read response");
    assert!(n > 0, "unexpected EOF on RPC id={id} ({method})");
    let resp: JsonRpcResponse = serde_json::from_str(&resp_line).expect("valid JSON-RPC frame");
    assert_eq!(resp.id, Some(RequestId::Number(id)));
    resp
}

#[test]
fn tools_exposure_mode_parsing_defaults_and_partition_invariants() {
    assert_eq!(ToolsExposureMode::default(), ToolsExposureMode::Auto);
    assert_eq!(
        ToolsExposureMode::from_str("auto").unwrap(),
        ToolsExposureMode::Auto
    );
    assert_eq!(
        ToolsExposureMode::from_str("AUTO").unwrap(),
        ToolsExposureMode::Auto
    );
    assert_eq!(
        ToolsExposureMode::from_str("headless").unwrap(),
        ToolsExposureMode::Headless
    );
    assert_eq!(
        ToolsExposureMode::from_str("Headless").unwrap(),
        ToolsExposureMode::Headless
    );
    assert_eq!(
        ToolsExposureMode::from_str("all").unwrap(),
        ToolsExposureMode::All
    );
    assert_eq!(
        ToolsExposureMode::from_str(" ALL ").unwrap(),
        ToolsExposureMode::All
    );
    assert!(ToolsExposureMode::from_str("invalid_mode").is_err());

    assert_eq!(ToolsExposureMode::Auto.to_string(), "auto");
    assert_eq!(ToolsExposureMode::Headless.to_string(), "headless");
    assert_eq!(ToolsExposureMode::All.to_string(), "all");

    assert_eq!(
        spike_report::SUPPORTED_MCP_VERSIONS,
        &["2024-11-05", "2025-03-26", "2025-06-18"]
    );
    assert_eq!(HEADLESS_TOOL_NAMES, EXPECTED_17_HEADLESS_TOOLS);
    assert_eq!(
        ILLUSTRATOR_ONLY_TOOL_NAMES,
        EXPECTED_12_ILLUSTRATOR_ONLY_TOOLS
    );
    assert_eq!(HEADLESS_TOOL_NAMES.len(), 17);
    assert_eq!(ILLUSTRATOR_ONLY_TOOL_NAMES.len(), 12);

    let headless_set: BTreeSet<&str> = HEADLESS_TOOL_NAMES.iter().copied().collect();
    let ai_set: BTreeSet<&str> = ILLUSTRATOR_ONLY_TOOL_NAMES.iter().copied().collect();
    assert!(
        headless_set.is_disjoint(&ai_set),
        "headless and Illustrator-only tool partitions must be strictly disjoint"
    );
    assert_eq!(headless_set.len() + ai_set.len(), 29);

    // Domain errors must omit `structuredContent` on the wire while keeping `isError: true`.
    let err_wire = serde_json::to_value(CallToolResult::domain_error("unavailable")).unwrap();
    assert_eq!(err_wire["isError"], true);
    assert!(err_wire.get("structuredContent").is_none());
}

#[tokio::test]
async fn mcp_2025_06_18_protocol_negotiation_and_structured_content_across_tools() {
    let dir = tempdir().expect("tempdir");
    let fig1 = dir.path().join("Fig1.pdf");
    let fig2 = dir.path().join("Fig2.pdf");
    fs::write(&fig1, make_minimal_pdf(96.0, 0.12)).unwrap();
    fs::write(&fig2, make_minimal_pdf(89.0, 0.50)).unwrap();

    let svc = Arc::new(
        FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(MockIllustratorTransport::unavailable()),
            true,
        )
        .expect("service"),
    );

    // 1. Verify protocol negotiation across `2024-11-05`, `2025-03-26`, `2025-06-18`, and unknown future version.
    let server = build_service_mcp_server_with_mode(Arc::clone(&svc), ToolsExposureMode::Headless);
    let (mut client_w, server_r) = tokio::io::duplex(256 * 1024);
    let (server_w, client_r) = tokio::io::duplex(256 * 1024);
    let srv_task = tokio::spawn(async move { server.serve_io(server_r, server_w).await });
    let mut client_r = BufReader::new(client_r);

    for (req_id, requested, expected) in [
        (1_i64, MCP_PROTOCOL_2024_11_05, MCP_PROTOCOL_2024_11_05),
        (2_i64, MCP_PROTOCOL_2025_03_26, MCP_PROTOCOL_2025_03_26),
        (3_i64, MCP_PROTOCOL_2025_06_18, MCP_PROTOCOL_2025_06_18),
        (4_i64, "2099-01-01", MCP_PROTOCOL_2025_06_18),
    ] {
        let resp = rpc_call(
            &mut client_w,
            &mut client_r,
            req_id,
            "initialize",
            json!({
                "protocolVersion": requested,
                "capabilities": {},
                "clientInfo": { "name": "mcp-2025-06-18-client", "version": "1.0.0" }
            }),
        )
        .await;
        assert_eq!(
            resp.result.expect("init result")["protocolVersion"],
            expected,
            "unexpected negotiated version for client request '{requested}'"
        );
    }

    // 2. Verify `structuredContent` + backwards-compatible `content` on `open_figure`, `check_compliance`,
    //    `panel_inspect` (headless `.mplstyle` emission), `render_preview`, `diff_figures`, `batch_check`,
    //    `get_profile`, `doctor`, and `cleanup_svg`.
    let open_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        10,
        "tools/call",
        json!({
            "name": "open_figure",
            "arguments": { "path": fig1 }
        }),
    )
    .await;
    let open_res = open_resp.result.expect("open_figure result");
    assert_eq!(open_res["isError"], false);
    assert!(open_res["structuredContent"].is_object());
    let handle = open_res["structuredContent"]["handle"]
        .as_str()
        .expect("structuredContent.handle")
        .to_string();
    let legacy_open: Value =
        serde_json::from_str(open_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(legacy_open["handle"], handle);

    let check_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        11,
        "tools/call",
        json!({
            "name": "check_compliance",
            "arguments": {
                "handle": handle,
                "profile": "nature",
                "column": "single"
            }
        }),
    )
    .await;
    let check_res = check_resp.result.expect("check_compliance result");
    assert_eq!(check_res["structuredContent"]["passed"], false);
    assert!(
        check_res["structuredContent"]["fail_count"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert!(check_res["content"][0]["text"].as_str().is_some());

    // Headless `panel_inspect` works on headless handles and emits `.mplstyle`!
    let headless_style_path = dir.path().join("headless_panel.mplstyle");
    let pinspect_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        12,
        "tools/call",
        json!({
            "name": "panel_inspect",
            "arguments": {
                "handle": handle,
                "profile": "nature",
                "reexport_tool": "matplotlib",
                "write_style_path": headless_style_path
            }
        }),
    )
    .await;
    let pinspect_res = pinspect_resp.result.expect("panel_inspect result");
    assert_eq!(pinspect_res["isError"], false);
    assert!(pinspect_res["structuredContent"]["panels"].is_array());
    assert!(
        headless_style_path.is_file(),
        "panel_inspect must emit .mplstyle on headless handles"
    );

    // `render_preview` populates `structuredContent` metadata AND preserves `[Text, Image]` content items.
    let preview_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        13,
        "tools/call",
        json!({
            "name": "render_preview",
            "arguments": {
                "handle": handle,
                "width": 400,
                "overlay": "findings",
                "profile": "nature"
            }
        }),
    )
    .await;
    let preview_res = preview_resp.result.expect("render_preview result");
    assert_eq!(preview_res["structuredContent"]["width_px"], 400);
    assert_eq!(preview_res["content"][0]["type"], "text");
    assert_eq!(preview_res["content"][1]["type"], "image");
    assert_eq!(preview_res["content"][1]["mimeType"], "image/png");

    // `diff_figures` populates `structuredContent` AND preserves Markdown + JSON + diff PNG content items.
    let diff_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        14,
        "tools/call",
        json!({
            "name": "diff_figures",
            "arguments": {
                "old_source": handle,
                "new_source": fig2.display().to_string(),
                "width": 360
            }
        }),
    )
    .await;
    let diff_res = diff_resp.result.expect("diff_figures result");
    assert!(diff_res["structuredContent"]["report"].is_object());
    assert!(
        diff_res["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["type"] == "image")
    );

    // `batch_check`, `get_profile` (catalog & single), `doctor`, and `cleanup_svg`
    let batch_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        15,
        "tools/call",
        json!({
            "name": "batch_check",
            "arguments": { "folder": dir.path(), "profile": "nature", "column": "single" }
        }),
    )
    .await;
    let batch_res = batch_resp.result.expect("batch_check result");
    assert_eq!(batch_res["structuredContent"]["total_files"], 2);
    assert_eq!(batch_res["content"].as_array().unwrap().len(), 2);

    let prof_list_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        16,
        "tools/call",
        json!({ "name": "get_profile", "arguments": {} }),
    )
    .await;
    let prof_list_res = prof_list_resp.result.expect("get_profile catalog");
    assert_eq!(prof_list_res["structuredContent"]["count"], 8);
    assert!(prof_list_res["structuredContent"]["profiles"].is_array());

    let doc_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        17,
        "tools/call",
        json!({ "name": "doctor", "arguments": {} }),
    )
    .await;
    let doc_res = doc_resp.result.expect("doctor");
    assert_eq!(doc_res["structuredContent"]["ok"], true);
    assert_eq!(
        doc_res["structuredContent"]["illustrator"]["available"],
        false
    );

    let mcp_svg_pdf = dir.path().join("mcp_cleaned.pdf");
    let svg_resp = rpc_call(
        &mut client_w,
        &mut client_r,
        18,
        "tools/call",
        json!({
            "name": "cleanup_svg",
            "arguments": {
                "svg_data": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 120 40\"><rect x=\"2\" y=\"2\" width=\"116\" height=\"36\" fill=\"none\" stroke=\"#0072B2\" stroke-width=\"1\"/><text x=\"10\" y=\"24\" font-family=\"Arial\" font-size=\"12\">-3.5</text></svg>",
                "pdf_out": mcp_svg_pdf.display().to_string()
            }
        }),
    )
    .await;
    let svg_res = svg_resp.result.expect("cleanup_svg");
    assert!(
        svg_res["structuredContent"]["cleaned_svg"]
            .as_str()
            .unwrap()
            .contains("−3.5")
    );
    assert!(
        mcp_svg_pdf.is_file(),
        "cleanup_svg pdf_out must write vector PDF"
    );
    let mcp_pdf_insp =
        figmend_pdf::inspect_pdf_bytes(&fs::read(&mcp_svg_pdf).unwrap()).expect("inspect mcp pdf");
    assert!(!mcp_pdf_insp.has_unembedded_fonts);
    assert!(mcp_pdf_insp.texts.iter().any(|t| t.text.contains("−3.5")));

    drop(client_w);
    srv_task.await.unwrap().expect("clean shutdown");

    // Also verify `DefaultMcpRegistry` builtin `cleanup_svg` populates `structuredContent`.
    let builtin_srv = FigmendMcpServer::with_builtin_defaults();
    let (mut bw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, br) = tokio::io::duplex(64 * 1024);
    let btask = tokio::spawn(async move { builtin_srv.serve_io(sr, sw).await });
    let mut br = BufReader::new(br);
    let b_svg = rpc_call(
        &mut bw,
        &mut br,
        1,
        "tools/call",
        json!({
            "name": "cleanup_svg",
            "arguments": {
                "svg_data": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 80 30\"><text x=\"5\" y=\"20\" font-family=\"Arial\" font-size=\"10\">-1</text></svg>"
            }
        }),
    )
    .await;
    assert!(b_svg.result.unwrap()["structuredContent"]["cleaned_svg"].is_string());
    drop(bw);
    btask.await.unwrap().expect("builtin clean shutdown");
}

#[tokio::test]
async fn dynamic_tools_exposure_modes_schema_savings_and_graceful_illustrator_fallback() {
    let svc_unavailable = Arc::new(
        FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(MockIllustratorTransport::unavailable()),
            true,
        )
        .expect("unavailable service"),
    );

    let mock_doc = MockDocumentState {
        artboards: vec![ArtboardDump {
            index: 0,
            name: "Fig 1".to_owned(),
            rect_pt: [0.0, 0.0, 89.0 * PT_PER_MM, -70.0 * PT_PER_MM],
        }],
        ..Default::default()
    };
    let svc_available = Arc::new(
        FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(MockIllustratorTransport::with_document(mock_doc)),
            true,
        )
        .expect("available service"),
    );

    async fn fetch_tools_list_and_test_calls(
        server: FigmendMcpServer<ServiceMcpHandler>,
    ) -> (Vec<String>, usize, JsonRpcResponse, JsonRpcResponse) {
        let (mut cw, sr) = tokio::io::duplex(256 * 1024);
        let (sw, cr) = tokio::io::duplex(256 * 1024);
        let jh = tokio::spawn(async move { server.serve_io(sr, sw).await });
        let mut cr = BufReader::new(cr);

        let list_resp = rpc_call(&mut cw, &mut cr, 1, "tools/list", json!({})).await;
        let res_val = list_resp.result.expect("tools/list result");
        let serialized_bytes = serde_json::to_vec(&res_val)
            .expect("serialize tools/list")
            .len();
        let names: Vec<String> = res_val["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();

        let ai_attach_call = rpc_call(
            &mut cw,
            &mut cr,
            2,
            "tools/call",
            json!({ "name": "ai_attach", "arguments": {} }),
        )
        .await;
        let create_layout_call = rpc_call(
            &mut cw,
            &mut cr,
            3,
            "tools/call",
            json!({
                "name": "create_layout",
                "arguments": { "profile": "nature", "column": "double", "grid": [2, 2] }
            }),
        )
        .await;

        drop(cw);
        jh.await.unwrap().expect("clean EOF");
        (names, serialized_bytes, ai_attach_call, create_layout_call)
    }

    // 1. `ToolsExposureMode::Headless` (even when `svc_available` has an available MockIllustratorTransport!)
    let (headless_names, headless_bytes, headless_attach, headless_layout) =
        fetch_tools_list_and_test_calls(build_service_mcp_server_with_mode(
            Arc::clone(&svc_available),
            ToolsExposureMode::Headless,
        ))
        .await;
    assert_eq!(headless_names, EXPECTED_17_HEADLESS_TOOLS);

    for resp in [headless_attach, headless_layout] {
        let r = resp
            .result
            .expect("must return domain CallToolResult, not JSON-RPC transport error");
        assert_eq!(r["isError"], true);
        assert!(r.get("structuredContent").is_none());
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Adobe Illustrator is not reachable on this host"));
        assert!(text.contains("open_figure"));
        assert!(text.contains("fix_for_submission"));
        assert!(text.contains("save_fix_plan"));
        assert!(text.contains("--tools-mode all"));
    }

    // 2. `ToolsExposureMode::Auto` when Illustrator is absent -> advertises exact 17 headless tools
    let (auto_absent_names, auto_absent_bytes, auto_absent_attach, auto_absent_layout) =
        fetch_tools_list_and_test_calls(build_service_mcp_server_with_mode(
            Arc::clone(&svc_unavailable),
            ToolsExposureMode::Auto,
        ))
        .await;
    assert_eq!(auto_absent_names, EXPECTED_17_HEADLESS_TOOLS);
    assert_eq!(auto_absent_bytes, headless_bytes);
    for resp in [auto_absent_attach, auto_absent_layout] {
        let r = resp.result.expect("domain error result");
        assert_eq!(r["isError"], true);
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Adobe Illustrator is not reachable on this host"));
        assert!(text.contains("save_fix_plan"));
        assert!(text.contains("--tools-mode all"));
    }

    // 3. `ToolsExposureMode::All` when Illustrator is absent -> advertises all 29 tools!
    let (all_names, all_bytes, all_attach_absent, all_layout_ok) = fetch_tools_list_and_test_calls(
        build_service_mcp_server_with_mode(Arc::clone(&svc_unavailable), ToolsExposureMode::All),
    )
    .await;
    assert_eq!(all_names.len(), 29);
    for expected_ai in EXPECTED_12_ILLUSTRATOR_ONLY_TOOLS {
        assert!(
            all_names.iter().any(|n| n == expected_ai),
            "ToolsExposureMode::All missing Illustrator tool '{expected_ai}'"
        );
    }
    // `ai_attach` still fails gracefully via domain error when Illustrator is absent, while `create_layout` runs.
    assert_eq!(all_attach_absent.result.unwrap()["isError"], true);
    assert_eq!(all_layout_ok.result.unwrap()["isError"], false);

    // 4. `ToolsExposureMode::Auto` when MockIllustratorTransport IS available -> advertises all 29 tools!
    let (auto_avail_names, auto_avail_bytes, auto_avail_attach, auto_avail_layout) =
        fetch_tools_list_and_test_calls(build_service_mcp_server_with_mode(
            Arc::clone(&svc_available),
            ToolsExposureMode::Auto,
        ))
        .await;
    assert_eq!(auto_avail_names.len(), 29);
    assert_eq!(auto_avail_names, all_names);
    assert_eq!(auto_avail_bytes, all_bytes);
    assert_eq!(auto_avail_attach.result.unwrap()["isError"], false);
    assert_eq!(auto_avail_layout.result.unwrap()["isError"], false);

    // 5. Verify substantial `tools/list` JSON schema byte size savings in Headless / Auto-absent mode!
    assert!(
        headless_bytes * 100 <= all_bytes * 70,
        "expected >= 30% tools/list JSON schema byte reduction (headless={headless_bytes} B vs all={all_bytes} B)"
    );

    // 6. Verify synchronous `McpHandler::list_tools()` also honors `Auto` (absent vs available), `Headless`, and `All`.
    let sync_auto_absent = ServiceMcpHandler::with_mode(svc_unavailable, ToolsExposureMode::Auto);
    assert_eq!(sync_auto_absent.list_tools().len(), 17);
    let sync_auto_avail = ServiceMcpHandler::with_mode(svc_available, ToolsExposureMode::Auto);
    assert_eq!(sync_auto_avail.list_tools().len(), 29);
}
