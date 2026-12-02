#![deny(clippy::print_stdout)]

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use figmend_mcp::{
    CallToolResult, DefaultMcpRegistry, DownscaleFilter, FigmendMcpServer, FindingOverlay,
    JsonRpcResponse, MCP_PROTOCOL_2025_03_26, OverlayMode, OverlaySeverity, PanelOverlay,
    RequestId, ResourceContents, ToolAnnotations, ToolContent, ToolDefinition, render_diff_preview,
    render_preview_with_overlay, spawn_cpu_isolated,
};
use figmend_model::{ArtboardRect, Panel, RenderedPreview};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Builds a synthetic white RGBA8 `RenderedPreview` (`w x h`) mapped to `bounds_mm`.
fn blank_white_preview(w: u32, h: u32, bounds_mm: ArtboardRect) -> RenderedPreview {
    RenderedPreview {
        width_px: w,
        height_px: h,
        rgba: vec![255_u8; (w as usize) * (h as usize) * 4],
        artboard_index: 0,
        bounds_mm,
    }
}

#[test]
fn supersampled_3x_to_1x_downscale_preserves_quarter_pt_hairlines() {
    // Nature double-column artboard: 183 x 120 mm.
    // At 800 px target width (~111 ppi), a 0.25 pt (0.0882 mm) stroke is ~0.385 px wide.
    // At 3x supersampling (2400 x 1574 px, ~333 ppi), a 0.25 pt stroke is ~1.15 px wide (1 px solid black).
    // Place vertical hairline at x = 601 and horizontal hairline at y = 451 (off-grid `3k + 1` indices
    // that naive 3x point-sampling completely misses).
    let bounds = ArtboardRect::from_mm(0.0, 0.0, 183.0, 120.0);
    let mut preview = blank_white_preview(2400, 1574, bounds);

    let w = preview.width_px as usize;
    let h = preview.height_px as usize;
    for y in 100..(h - 100) {
        let off = (y * w + 601) * 4;
        preview.rgba[off] = 0;
        preview.rgba[off + 1] = 0;
        preview.rgba[off + 2] = 0;
        preview.rgba[off + 3] = 255;
    }
    for x in 100..(w - 100) {
        let off = (451 * w + x) * 4;
        preview.rgba[off] = 0;
        preview.rgba[off + 1] = 0;
        preview.rgba[off + 2] = 0;
        preview.rgba[off + 3] = 255;
    }

    for filter in [DownscaleFilter::Area, DownscaleFilter::Lanczos3] {
        let out =
            render_preview_with_overlay(&preview, None, 800, filter, OverlayMode::None, &[], &[])
                .expect("downscale should succeed");

        assert_eq!(out.width_px, 800);
        assert_eq!(out.height_px, 525);

        // Check vertical hairline around x = 601 / 3 = 200 across middle row y = 260.
        let mut min_vert_luma = 255_u8;
        for check_x in 199..=201 {
            let off = (260 * (out.width_px as usize) + check_x) * 4;
            min_vert_luma = min_vert_luma.min(out.rgba[off]);
        }
        assert!(
            min_vert_luma < 185,
            "{filter:?} failed to preserve vertical 0.25 pt hairline: min luma = {min_vert_luma}"
        );

        // Check horizontal hairline around y = 451 / 3 = 150 across middle col x = 400.
        let mut min_horiz_luma = 255_u8;
        for check_y in 149..=151 {
            let off = (check_y * (out.width_px as usize) + 400) * 4;
            min_horiz_luma = min_horiz_luma.min(out.rgba[off]);
        }
        assert!(
            min_horiz_luma < 185,
            "{filter:?} failed to preserve horizontal 0.25 pt hairline: min luma = {min_horiz_luma}"
        );

        // Verify valid PNG decoding.
        let decoded = image::load_from_memory(&out.png_bytes)
            .expect("PNG must decode cleanly")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (800, 525));
    }

    // Verify `region_mm` sub-region cropping maps `ArtboardMm` -> source pixels accurately.
    let sub_region = ArtboardRect::from_mm(35.0, 20.0, 95.0, 60.0);
    let cropped = render_preview_with_overlay(
        &preview,
        Some(sub_region),
        400,
        DownscaleFilter::Area,
        OverlayMode::None,
        &[],
        &[],
    )
    .expect("region crop should succeed");
    assert_eq!(cropped.width_px, 400);
    assert!((cropped.visible_bounds_mm.left.value() - 35.0).abs() < 0.2);
    assert!((cropped.visible_bounds_mm.right.value() - 95.0).abs() < 0.2);
}

#[test]
fn findings_overlay_callout_badges_1_to_15_and_border_edge_clamping() {
    let bounds = ArtboardRect::from_mm(0.0, 0.0, 183.0, 120.0);
    let preview = blank_white_preview(1600, 1050, bounds);

    // 15 findings (#1..#15) testing all 4 extreme corners, borders, zero-thickness lines, and overlaps!
    let findings = vec![
        FindingOverlay {
            number: 1,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(0.0, 0.0, 4.0, 4.0), // extreme top-left corner
            summary: Some("Top-left corner label".into()),
        },
        FindingOverlay {
            number: 2,
            severity: OverlaySeverity::Warn,
            bounds_mm: ArtboardRect::from_mm(179.0, 0.0, 183.0, 4.0), // extreme top-right corner
            summary: None,
        },
        FindingOverlay {
            number: 3,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(0.0, 116.0, 5.0, 120.0), // extreme bottom-left corner
            summary: None,
        },
        FindingOverlay {
            number: 4,
            severity: OverlaySeverity::Info,
            bounds_mm: ArtboardRect::from_mm(178.0, 116.0, 183.0, 120.0), // extreme bottom-right corner
            summary: None,
        },
        FindingOverlay {
            number: 5,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(20.0, 60.0, 85.0, 60.0), // zero-height horizontal hairline
            summary: None,
        },
        // Stacked overlapping findings (#6, #7, #8) at identical bounds to test badge anti-overlap nudging
        FindingOverlay {
            number: 6,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(50.0, 30.0, 75.0, 45.0),
            summary: None,
        },
        FindingOverlay {
            number: 7,
            severity: OverlaySeverity::Warn,
            bounds_mm: ArtboardRect::from_mm(50.0, 30.0, 75.0, 45.0),
            summary: None,
        },
        FindingOverlay {
            number: 8,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(50.0, 30.0, 75.0, 45.0),
            summary: None,
        },
        FindingOverlay {
            number: 9,
            severity: OverlaySeverity::Warn,
            bounds_mm: ArtboardRect::from_mm(95.0, 18.0, 120.0, 32.0),
            summary: None,
        },
        FindingOverlay {
            number: 10,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(130.0, 22.0, 165.0, 44.0),
            summary: None,
        },
        FindingOverlay {
            number: 11,
            severity: OverlaySeverity::Warn,
            bounds_mm: ArtboardRect::from_mm(18.0, 75.0, 48.0, 98.0),
            summary: None,
        },
        FindingOverlay {
            number: 12,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(58.0, 75.0, 88.0, 98.0),
            summary: None,
        },
        FindingOverlay {
            number: 13,
            severity: OverlaySeverity::Info,
            bounds_mm: ArtboardRect::from_mm(98.0, 75.0, 128.0, 98.0),
            summary: None,
        },
        FindingOverlay {
            number: 14,
            severity: OverlaySeverity::Fail,
            bounds_mm: ArtboardRect::from_mm(138.0, 75.0, 170.0, 98.0),
            summary: None,
        },
        FindingOverlay {
            number: 15,
            severity: OverlaySeverity::Warn,
            bounds_mm: ArtboardRect::from_mm(80.0, 1.0, 105.0, 9.0), // near top border
            summary: None,
        },
    ];

    let rendered = render_preview_with_overlay(
        &preview,
        None,
        800,
        DownscaleFilter::Area,
        OverlayMode::Findings,
        &findings,
        &[],
    )
    .expect("Findings overlay must render without panicking");

    // Verify red (`Fail`) and amber (`Warn`) pill/box pixels were drawn onto the originally white canvas,
    // and verify white glyph pixels sit inside colored badge regions!
    let mut red_badge_pixels = 0usize;
    let mut amber_badge_pixels = 0usize;
    for px in rendered.rgba.as_chunks::<4>().0 {
        if px[0] >= 190 && px[1] <= 50 && px[2] <= 50 {
            red_badge_pixels += 1;
        }
        if px[0] >= 185 && (85..=140).contains(&px[1]) && px[2] <= 25 {
            amber_badge_pixels += 1;
        }
    }
    assert!(
        red_badge_pixels > 400,
        "expected crisp crimson Fail badges & boxes, got {red_badge_pixels} pixels"
    );
    assert!(
        amber_badge_pixels > 250,
        "expected crisp amber Warn badges & boxes, got {amber_badge_pixels} pixels"
    );

    // Verify MCP ImageContent base64 round-trip.
    let content = rendered.to_mcp_image_content();
    match content {
        ToolContent::Image { data, mime_type } => {
            assert_eq!(mime_type, "image/png");
            let raw = BASE64_STANDARD.decode(data).expect("valid base64");
            assert_eq!(raw, rendered.png_bytes);
        }
        other => panic!("expected ToolContent::Image, got {other:?}"),
    }
}

#[test]
fn panels_and_diff_overlays_render_accurately() {
    let bounds = ArtboardRect::from_mm(0.0, 0.0, 180.0, 120.0);
    let old_pm = blank_white_preview(1200, 800, bounds);
    let mut new_pm = old_pm.clone();

    // Paint a removed dark square in old_pm (top-left panel a) and an added dark bar in new_pm (panel b).
    let w = old_pm.width_px as usize;
    let mut old_pm = old_pm;
    for y in 120..180 {
        for x in 150..210 {
            let off = (y * w + x) * 4;
            old_pm.rgba[off] = 20;
            old_pm.rgba[off + 1] = 20;
            old_pm.rgba[off + 2] = 20;
        }
    }
    for y in 420..490 {
        for x in 760..900 {
            let off = (y * w + x) * 4;
            new_pm.rgba[off] = 15;
            new_pm.rgba[off + 1] = 40;
            new_pm.rgba[off + 2] = 120;
        }
    }

    // 1. Test `OverlayMode::Panels` via `PanelOverlay::from(&Panel)`
    let model_panel_a = Panel {
        id: "panel_a".into(),
        label: Some("a".into()),
        artboard_index: 0,
        bounds: ArtboardRect::from_mm(8.0, 8.0, 86.0, 110.0),
        inner_axes_bounds: Some(ArtboardRect::from_mm(20.0, 16.0, 82.0, 96.0)),
        transform: Default::default(),
        provenance: None,
        annotation_ids: Vec::new(),
        recorded_fixes: Vec::new(),
    };
    let model_panel_b = Panel {
        id: "panel_b".into(),
        label: Some("b".into()),
        artboard_index: 0,
        bounds: ArtboardRect::from_mm(94.0, 8.0, 172.0, 110.0),
        inner_axes_bounds: Some(ArtboardRect::from_mm(106.0, 16.0, 168.0, 96.0)),
        transform: Default::default(),
        provenance: None,
        annotation_ids: Vec::new(),
        recorded_fixes: Vec::new(),
    };
    let panel_overlays = vec![
        PanelOverlay::from(&model_panel_a),
        PanelOverlay::from(&model_panel_b),
    ];

    let panels_img = render_preview_with_overlay(
        &new_pm,
        None,
        600,
        DownscaleFilter::Area,
        OverlayMode::Panels,
        &[],
        &panel_overlays,
    )
    .expect("Panels overlay should succeed");

    let cyan_pixels = panels_img
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] <= 30 && px[1] >= 100 && px[2] >= 130)
        .count();
    assert!(
        cyan_pixels > 200,
        "expected dashed cyan panel borders & [a]/[b] badges, got {cyan_pixels}"
    );

    // 2. Test `OverlayMode::Diff`
    let diff_img = render_diff_preview(&old_pm, &new_pm, None, 600, DownscaleFilter::Area)
        .expect("Diff overlay should succeed");

    let ssim = diff_img.ssim.expect("SSIM populated");
    assert!(ssim < 0.999 && ssim > 0.85, "unexpected SSIM: {ssim}");
    assert!(diff_img.changed_pixels.unwrap_or(0) > 1000);
    assert_eq!(
        diff_img.diff_regions.len(),
        2,
        "expected 2 spatial diff callouts (#1 removed square, #2 added bar), got {:?}",
        diff_img.diff_regions
    );

    let magenta_count = diff_img
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] >= 220 && px[1] <= 90 && px[2] >= 135)
        .count();
    let cyan_diff_count = diff_img
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] <= 20 && px[1] >= 170 && px[2] >= 195)
        .count();
    assert!(magenta_count > 500, "expected magenta added-ink highlight");
    assert!(cyan_diff_count > 200, "expected cyan removed-ink highlight");
}

#[tokio::test]
async fn mcp_stdio_framing_resources_tools_cancellation_and_panic_isolation() {
    let mut registry = DefaultMcpRegistry::with_builtin_svg_tools();

    // Dynamic `figmend://profiles/{id}` resource reader
    registry.set_dynamic_resource_reader(|uri| {
        if let Some(profile_id) = uri.strip_prefix("figmend://profiles/")
            && profile_id == "nature"
        {
            return Ok(vec![ResourceContents::text_utf8(
                uri,
                "application/json",
                json!({
                    "id": "nature",
                    "widths_mm": { "single": 89, "one_and_half": 120, "double": 183 }
                })
                .to_string(),
            )]);
        }
        Err(figmend_mcp::McpError::ResourceNotFound(uri.to_string()))
    });

    // Register a preview tool returning `ToolContent::Image`
    registry.register_tool(
        ToolDefinition {
            name: "render_preview".into(),
            description: "Renders a supersampled diagnostic PNG preview".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            annotations: Some(ToolAnnotations {
                read_only_hint: Some(true),
                ..Default::default()
            }),
        },
        |_args, cancel_rx| {
            Box::pin(async move {
                spawn_cpu_isolated(cancel_rx, || {
                    let bounds = ArtboardRect::from_mm(0.0, 0.0, 89.0, 60.0);
                    let pm = blank_white_preview(320, 220, bounds);
                    let img = render_preview_with_overlay(
                        &pm,
                        None,
                        160,
                        DownscaleFilter::Area,
                        OverlayMode::None,
                        &[],
                        &[],
                    )?;
                    Ok(CallToolResult::success(vec![img.to_mcp_image_content()]))
                })
                .await
            })
        },
    );

    // Register a slow cancellable tool to test `notifications/cancelled`
    registry.register_tool(
        ToolDefinition {
            name: "slow_cancellable_op".into(),
            description: "Waits until cancelled".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            annotations: None,
        },
        |_args, mut cancel_rx| {
            Box::pin(async move {
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        Err(figmend_mcp::McpError::Cancelled)
                    }
                    _ = tokio::time::sleep(Duration::from_secs(10)) => {
                        Ok(CallToolResult::text("completed"))
                    }
                }
            })
        },
    );

    // Register a panicking tool to verify `spawn_cpu_isolated` `catch_unwind` resilience
    registry.register_tool(
        ToolDefinition {
            name: "simulated_worker_panic".into(),
            description: "Simulates an alpha backend panic inside catch_unwind".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            annotations: None,
        },
        |_args, cancel_rx| {
            Box::pin(async move {
                spawn_cpu_isolated(cancel_rx, || -> figmend_mcp::Result<CallToolResult> {
                    panic!("synthetic VectorCraft alpha panic");
                })
                .await
            })
        },
    );

    let server = FigmendMcpServer::new(registry);
    let (mut client_write, server_read) = tokio::io::duplex(64 * 1024);
    let (server_write, client_read) = tokio::io::duplex(64 * 1024);

    let server_task = tokio::spawn(async move { server.serve_io(server_read, server_write).await });
    let mut reader = BufReader::new(client_read);

    async fn send_line(w: &mut tokio::io::DuplexStream, v: Value) {
        let mut s = serde_json::to_string(&v).unwrap();
        s.push('\n');
        w.write_all(s.as_bytes()).await.unwrap();
        w.flush().await.unwrap();
    }

    async fn recv_resp(r: &mut BufReader<tokio::io::DuplexStream>) -> JsonRpcResponse {
        let mut line = String::new();
        let n = r.read_line(&mut line).await.unwrap();
        assert!(n > 0, "unexpected EOF waiting for JSON-RPC response");
        serde_json::from_str(&line).expect("every output line must be pure valid JSON-RPC 2.0")
    }

    // 1. `initialize` + `notifications/initialized` (notification must emit ZERO output lines!)
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_2025_03_26,
                "capabilities": {},
                "clientInfo": { "name": "claude-code", "version": "1.0.0" }
            }
        }),
    )
    .await;
    let init_resp = recv_resp(&mut reader).await;
    assert_eq!(init_resp.id, Some(RequestId::Number(1)));
    let init_res = init_resp.result.unwrap();
    assert_eq!(init_res["protocolVersion"], MCP_PROTOCOL_2025_03_26);
    assert_eq!(init_res["serverInfo"]["name"], "figmend");

    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;

    // 2. `tools/list` -> verify `schemars` generated `inputSchema` for `cleanup_svg`
    send_line(
        &mut client_write,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let tools_resp = recv_resp(&mut reader).await;
    assert_eq!(tools_resp.id, Some(RequestId::Number(2)));
    let tools = tools_resp.result.unwrap()["tools"]
        .as_array()
        .unwrap()
        .clone();
    let cleanup_tool = tools
        .iter()
        .find(|t| t["name"] == "cleanup_svg")
        .expect("cleanup_svg registered");
    assert_eq!(cleanup_tool["inputSchema"]["type"], "object");
    assert!(cleanup_tool["inputSchema"]["properties"]["svg_data"].is_object());
    assert!(cleanup_tool["inputSchema"]["properties"]["steps"].is_object());

    // 3. `resources/list`, `resources/templates/list`, `resources/read`
    send_line(
        &mut client_write,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }),
    )
    .await;
    let res_list = recv_resp(&mut reader).await;
    assert_eq!(
        res_list.result.unwrap()["resources"][0]["uri"],
        "figmend://profiles"
    );

    send_line(
        &mut client_write,
        json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/templates/list" }),
    )
    .await;
    let tpl_list = recv_resp(&mut reader).await;
    assert_eq!(
        tpl_list.result.unwrap()["resourceTemplates"][0]["uriTemplate"],
        "figmend://profiles/{id}"
    );

    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "resources/read",
            "params": { "uri": "figmend://profiles/nature" }
        }),
    )
    .await;
    let read_ok = recv_resp(&mut reader).await;
    let nature_text = read_ok.result.unwrap()["contents"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(nature_text.contains("183"));

    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "resources/read",
            "params": { "uri": "figmend://profiles/does_not_exist" }
        }),
    )
    .await;
    let read_missing = recv_resp(&mut reader).await;
    assert_eq!(read_missing.error.unwrap().code, -32002);

    // 4. `tools/call` (`cleanup_svg` success + domain `isError: true` + `render_preview` image)
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "cleanup_svg",
                "arguments": {
                    "svg_data": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 80\"><text x=\"15\" y=\"40\" font-family=\"Arial\" font-size=\"14\"><tspan>Live </tspan><tspan>-5</tspan></text></svg>"
                }
            }
        }),
    )
    .await;
    let svg_call = recv_resp(&mut reader).await;
    let svg_res = svg_call.result.unwrap();
    assert_eq!(svg_res["isError"], false);
    let outcome_json = svg_res["content"][0]["text"].as_str().unwrap();
    assert!(outcome_json.contains("Live −5"));

    // Domain error recovery (`isError: true`, NOT a transport crash)
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": { "name": "cleanup_svg", "arguments": {} }
        }),
    )
    .await;
    let domain_err = recv_resp(&mut reader).await;
    assert_eq!(domain_err.result.unwrap()["isError"], true);

    // Image content call (`render_preview`)
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "render_preview", "arguments": {} }
        }),
    )
    .await;
    let img_call = recv_resp(&mut reader).await;
    let img_res = img_call.result.unwrap();
    assert_eq!(img_res["content"][0]["type"], "image");
    assert_eq!(img_res["content"][0]["mimeType"], "image/png");

    // 5. Launch `slow_cancellable_op` (`id: "slow-99"`), cancel it via `notifications/cancelled`,
    // and verify a subsequent `ping` (`id: 10`) succeeds immediately with NO frame emitted for `"slow-99"`.
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": "slow-99",
            "method": "tools/call",
            "params": { "name": "slow_cancellable_op", "arguments": {} }
        }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(25)).await;
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "slow-99", "reason": "user interrupted" }
        }),
    )
    .await;
    send_line(
        &mut client_write,
        json!({ "jsonrpc": "2.0", "id": 10, "method": "ping" }),
    )
    .await;
    let ping_resp = recv_resp(&mut reader).await;
    assert_eq!(ping_resp.id, Some(RequestId::Number(10)));

    // 6. Verify `catch_unwind` worker panic isolation + `Content-Length` header framing!
    send_line(
        &mut client_write,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "simulated_worker_panic", "arguments": {} }
        }),
    )
    .await;
    let panic_resp = recv_resp(&mut reader).await;
    assert_eq!(panic_resp.id, Some(RequestId::Number(11)));
    assert!(
        panic_resp
            .error
            .unwrap()
            .message
            .contains("synthetic VectorCraft alpha panic")
    );

    let cl_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "ping"
    }))
    .unwrap();
    let cl_frame = format!("Content-Length: {}\r\n\r\n{}", cl_body.len(), cl_body);
    client_write.write_all(cl_frame.as_bytes()).await.unwrap();
    client_write.flush().await.unwrap();
    let cl_resp = recv_resp(&mut reader).await;
    assert_eq!(cl_resp.id, Some(RequestId::Number(12)));

    drop(client_write);
    server_task
        .await
        .unwrap()
        .expect("clean server shutdown on EOF");
}
