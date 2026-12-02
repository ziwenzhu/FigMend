#![deny(clippy::print_stdout)]

use std::path::Path;

use figmend_pdf::{AiCompatibility, PdfRenderOptions, TiffExportOptions, mm_to_pt};
use figmend_vc::{
    InProcessVcBackend, REQUIRED_WORKSPACE_PATCH_TOML, ResilientVcAdapter, SubprocessVcBackend,
    VC_MCP_PROTOCOL_VERSION, VECTORCRAFT_HEADLESS_CRATES, VECTORCRAFT_PINNED_REV, VcBatchRequest,
    VcCliCommandSpec, VcCommandStep, VcError, VcExecutionEngine, VcFixOp, VcHeadlessDriver,
    phase0_spike_report, probe_vc_environment, run_batch_over_duplex,
};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn build_sample_ai_compatible_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let content_ops = concat!(
        "0 0 0 RG 0.15 w 10 20 120 80 re S\n",
        "0 0 0 rg BT /F1 4.5 Tf 15 50 Td (TinyLabel) Tj ET\n"
    );
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        content_ops.as_bytes().to_vec(),
    ));
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });

    let ai_priv = doc.add_object(Stream::new(
        Dictionary::new(),
        b"%AI9_PrivateDataBegin\n%%Creator: Adobe Illustrator(R) 28.0\n".to_vec(),
    ));

    let w_pt = mm_to_pt(183.0) as f32;
    let h_pt = mm_to_pt(120.0) as f32;
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "Contents" => content_id,
        "Resources" => resources_id,
        "PieceInfo" => dictionary! {
            "Illustrator" => dictionary! {
                "Private" => dictionary! {
                    "CreatorVersion" => 28,
                    "AIPrivateData1" => ai_priv,
                }
            }
        }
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
    doc.save_to(&mut out).expect("save sample .ai PDF");
    out
}

#[test]
fn phase0_spike_report_records_exact_vectorcraft_pin_and_zero_gui_audit() {
    let report = phase0_spike_report();
    assert!(report.repo_reachable);
    assert_eq!(
        report.vectorcraft_rev,
        "409d821751b9504d780b849b79a31233a07a22ce"
    );
    assert_eq!(report.vectorcraft_rev, VECTORCRAFT_PINNED_REV);
    assert!(report.zero_gui_deps_confirmed);
    assert!(report.zero_c_ffi_confirmed);
    assert!(report.requires_root_patch_crates_io);
    assert!(REQUIRED_WORKSPACE_PATCH_TOML.contains("hayro-interpret"));
    assert!(VECTORCRAFT_HEADLESS_CRATES.contains(&"vectorcraft-doc"));
    assert!(VECTORCRAFT_HEADLESS_CRATES.contains(&"vectorcraft-engine"));
    assert!(!VECTORCRAFT_HEADLESS_CRATES.contains(&"vectorcraft-ui-egui"));
}

#[test]
fn in_process_vc_backend_loads_pdf_ai_applies_atomic_batch_and_rolls_back_on_error() {
    let backend = InProcessVcBackend::new();
    let ai_bytes = build_sample_ai_compatible_pdf();

    let inspected = backend
        .load_bytes(&ai_bytes, Some(Path::new("Fig2.ai")))
        .expect("load PDF-compatible .ai in-process");
    assert_eq!(inspected.artboards.len(), 1);
    assert!((inspected.artboards[0].bounds_mm.width_mm - 183.0).abs() < 0.05);
    assert!(matches!(
        inspected.ai_compatibility,
        AiCompatibility::PdfCompatibleAi { .. }
    ));

    // Build Option B compliance batch: resize 183 mm -> 89 mm, set Arial 6 pt, enforce 0.25 pt stroke, 600 ppi effects
    let scale = 89.0 / 183.0;
    let mut steps = Vec::new();
    for op in [
        VcFixOp::ResizeArtboardWidthMm {
            artboard_index: 0,
            scale_factor: scale,
            target_width_pt: mm_to_pt(89.0),
            target_height_pt: mm_to_pt(120.0 * scale),
        },
        VcFixOp::SetTextFormat {
            node_ids: vec![0],
            font_family: "Arial".to_string(),
            size_pt: Some(6.0),
        },
        VcFixOp::SetStrokeWidth {
            node_ids: vec![0],
            width_pt: 0.25,
        },
        VcFixOp::SetRasterEffectsPpi { ppi: 600.0 },
    ] {
        steps.extend(op.into_vc_steps());
    }

    let batch = VcBatchRequest::atomic("Nature Single-Column Option B", steps);
    let batch_res = backend
        .execute_batch(&batch)
        .expect("atomic batch succeeds");
    assert_eq!(batch_res.failed, 0);
    assert_eq!(batch_res.completed, 6);

    let snap = backend.snapshot_state();
    assert!((snap.artboards[0].bounds_mm.width_mm - 89.0).abs() < 0.02);
    assert!((snap.texts[0].effective_size_pt - 6.0).abs() < 1e-6);
    assert_eq!(snap.texts[0].font_postscript_name.as_deref(), Some("Arial"));
    assert!((snap.strokes[0].effective_width_pt - 0.25).abs() < 1e-6);
    assert!((snap.raster_effects_ppi - 600.0).abs() < 1e-6);

    // Verify atomic rollback when step 2 fails!
    let failing_batch = VcBatchRequest::atomic(
        "Failing Batch",
        vec![
            VcCommandStep::new(
                "document.rasterEffectsSettings",
                json!({ "resolution": 1200.0 }),
            ),
            VcCommandStep::new("nonexistent.command", json!({})),
        ],
    );
    assert!(backend.execute_batch(&failing_batch).is_err());
    let after_rollback = backend.snapshot_state();
    assert!(
        (after_rollback.raster_effects_ppi - 600.0).abs() < 1e-6,
        "atomic batch failure must roll back earlier mutations"
    );
}

#[tokio::test]
async fn subprocess_mcp_jsonrpc_protocol_supports_command_batch_and_command_dot_batch() {
    for use_engine_dot_batch in [false, true] {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_r, client_w) = tokio::io::split(client_io);
        let (server_r, mut server_w) = tokio::io::split(server_io);

        // Simulated `vectorcraft-cli --safe-mode mcp --headless` JSON-RPC server
        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_r);
            let mut line = String::new();
            let mut seen_methods = Vec::new();
            let mut seen_tools = Vec::new();

            while reader.read_line(&mut line).await.expect("read line") > 0 {
                let msg: Value = serde_json::from_str(&line).expect("valid JSON-RPC");
                let method = msg
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                seen_methods.push(method.clone());

                if let Some(id) = msg.get("id").cloned() {
                    let reply = match method.as_str() {
                        "initialize" => {
                            let ver = msg["params"]["protocolVersion"].as_str().unwrap_or("");
                            assert_eq!(ver, VC_MCP_PROTOCOL_VERSION);
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": VC_MCP_PROTOCOL_VERSION,
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "vectorcraft", "version": "0.24.1" }
                                }
                            })
                        }
                        "tools/call" => {
                            let tool_name = msg["params"]["name"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string();
                            seen_tools.push(tool_name.clone());
                            let payload = match tool_name.as_str() {
                                "open_file" => json!({ "ok": true, "warnings": [] }),
                                "command_batch" => {
                                    let steps = msg["params"]["arguments"]["steps"]
                                        .as_array()
                                        .expect("steps array");
                                    assert_eq!(msg["params"]["arguments"]["atomic"], json!(true));
                                    json!({
                                        "completed": steps.len(),
                                        "failed": 0,
                                        "results": [{ "ok": true, "result": { "updated": 1 } }],
                                        "created": []
                                    })
                                }
                                "run_command" => {
                                    assert_eq!(
                                        msg["params"]["arguments"]["command"],
                                        json!("command.batch")
                                    );
                                    let cmds = msg["params"]["arguments"]["params"]["commands"]
                                        .as_array()
                                        .expect("commands array");
                                    json!({
                                        "results": vec![json!({"ok": true}); cmds.len()]
                                    })
                                }
                                other => panic!("unexpected tool call: {other}"),
                            };
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": payload.to_string() }],
                                    "isError": false
                                }
                            })
                        }
                        other => panic!("unexpected RPC method: {other}"),
                    };
                    let mut out = serde_json::to_string(&reply).expect("serialize");
                    out.push('\n');
                    server_w.write_all(out.as_bytes()).await.expect("write");
                    server_w.flush().await.expect("flush");
                }
                line.clear();
            }
            (seen_methods, seen_tools)
        });

        let batch = VcBatchRequest::atomic(
            "Option B Fix",
            vec![
                VcCommandStep::new("stroke.set", json!({ "weight": 0.25 })),
                VcCommandStep::new("text.setStyle", json!({ "font": "Arial", "size": 6.0 })),
            ],
        );

        let batch_res = run_batch_over_duplex(
            client_r,
            client_w,
            Some(Path::new("Fig3.ai")),
            &batch,
            use_engine_dot_batch,
        )
        .await
        .expect("duplex MCP batch succeeds");

        assert_eq!(batch_res.engine, VcExecutionEngine::VectorCraftSubprocess);
        assert_eq!(batch_res.completed, 2);
        assert_eq!(batch_res.failed, 0);

        let (seen_methods, seen_tools) = server_task.await.expect("join mock server");
        assert_eq!(
            seen_methods,
            vec![
                "initialize",
                "notifications/initialized",
                "tools/call",
                "tools/call"
            ]
        );
        if use_engine_dot_batch {
            assert_eq!(seen_tools, vec!["open_file", "run_command"]);
        } else {
            assert_eq!(seen_tools, vec!["open_file", "command_batch"]);
        }
    }
}

#[tokio::test]
async fn subprocess_and_resilient_adapter_delegate_seamlessly_when_cli_missing() {
    let subprocess = SubprocessVcBackend::with_cli_spec(None, true);
    let ai_bytes = build_sample_ai_compatible_pdf();

    // 1. PDF-compatible `.ai` inspects, renders, and exports TIFF seamlessly without `vectorcraft-cli`
    let res = subprocess
        .inspect_bytes(&ai_bytes, Some(Path::new("Fig4.ai")))
        .expect("fallback to figmend-pdf when CLI missing");
    assert_eq!(res.engine, VcExecutionEngine::PureRustPdfFallback);
    assert_eq!(res.artboards.len(), 1);
    assert!(res.pdf_report.is_some());

    let (preview, engine) = subprocess
        .render_preview_bytes(
            &ai_bytes,
            Some(Path::new("Fig4.ai")),
            &PdfRenderOptions {
                page_index: 0,
                target_width_px: Some(320),
                dpi: 150.0,
                supersample: 2,
                opaque_white_bg: true,
            },
        )
        .expect("fallback render preview");
    assert_eq!(engine, VcExecutionEngine::PureRustPdfFallback);
    assert_eq!(preview.width_px, 320);

    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let tiff_path = tmp_dir.path().join("Fig4_out.tiff");
    let (tiff_rep, tiff_engine) = subprocess
        .export_tiff(
            &ai_bytes,
            0,
            &tiff_path,
            &TiffExportOptions {
                dpi: 300.0,
                max_file_size_mb: Some(20.0),
                ..TiffExportOptions::default()
            },
        )
        .expect("fallback LZW Predictor=2 TIFF export");
    assert_eq!(tiff_engine, VcExecutionEngine::PureRustPdfFallback);
    assert_eq!(tiff_rep.predictor, 2);

    // 2. Private-only non-PDF `.ai` returns `VcError::NeedsIllustrator` cleanly
    let private_only_ai =
        b"%!PS-Adobe-3.0\n%%Creator: Adobe Illustrator(R) 28.0\n%AI9_PrivateDataBegin\n";
    let err = subprocess
        .inspect_bytes(private_only_ai, Some(Path::new("PrivateOnly.ai")))
        .expect_err("must report NeedsIllustrator when CLI absent and PDF compatibility off");
    assert!(matches!(err, VcError::NeedsIllustrator { .. }));

    // 3. `ResilientVcAdapter` + `probe_vc_environment` (`figmend doctor`)
    let adapter = ResilientVcAdapter::new();
    let inspected_via_adapter = adapter
        .inspect_bytes(&ai_bytes, Some(Path::new("Fig4.ai")))
        .expect("resilient adapter inspect");
    assert_eq!(inspected_via_adapter.artboards.len(), 1);

    let doctor = probe_vc_environment().await;
    assert!(doctor.pure_rust_pdf_fallback_ready);
    assert_eq!(doctor.vectorcraft_pinned_rev, VECTORCRAFT_PINNED_REV);
}

#[tokio::test]
async fn warm_daemon_reuses_session_across_three_batches_and_respawns_on_kill_or_crash() {
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let script_path = tmp_dir.path().join("mock_vc_daemon.py");

    let py_script = r#"import json, os, sys

state_file = sys.argv[1]
crash_flag = sys.argv[2]

def bump(key):
    if os.path.exists(state_file):
        with open(state_file, "r", encoding="utf-8") as f:
            data = json.load(f)
    else:
        data = {"initialize_count": 0, "batch_count": 0}
    data[key] = data.get(key, 0) + 1
    tmp = state_file + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(data, f)
    os.replace(tmp, state_file)

for raw_line in sys.stdin:
    raw_line = raw_line.strip()
    if not raw_line:
        continue
    msg = json.loads(raw_line)
    method = msg.get("method", "")
    req_id = msg.get("id")
    if method == "initialize":
        bump("initialize_count")
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-vc-daemon", "version": "0.24.1"}
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        tool = msg["params"]["name"]
        args = msg["params"].get("arguments", {})
        if tool == "open_file":
            if "CRASH_ONCE" in args.get("path", "") and not os.path.exists(crash_flag):
                with open(crash_flag, "w", encoding="utf-8") as cf:
                    cf.write("1")
                os._exit(1)
            payload = {"ok": True, "warnings": []}
        elif tool == "command_batch":
            bump("batch_count")
            steps = args.get("steps", [])
            payload = {
                "completed": len(steps),
                "failed": 0,
                "results": [{"ok": True} for _ in steps]
            }
        else:
            payload = {"ok": True}
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "content": [{"type": "text", "text": json.dumps(payload)}],
                "isError": False
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;
    std::fs::write(&script_path, py_script).expect("write mock daemon script");

    let batch = VcBatchRequest::atomic(
        "Warm Daemon Batch",
        vec![
            VcCommandStep::new("stroke.set", json!({ "weight": 0.5 })),
            VcCommandStep::new("text.setStyle", json!({ "font": "Arial", "size": 7.0 })),
        ],
    );

    let read_counts = |p: &Path| -> (u64, u64) {
        let raw = std::fs::read_to_string(p).expect("read state json");
        let v: Value = serde_json::from_str(&raw).expect("parse state json");
        (
            v["initialize_count"].as_u64().unwrap_or(0),
            v["batch_count"].as_u64().unwrap_or(0),
        )
    };

    // Case 1: 3 sequential batch calls reuse the SAME warm daemon (`initialize_count == 1`),
    // and killing the child process triggers a clean respawn (`initialize_count == 2`)!
    let state_a = tmp_dir.path().join("state_a.json");
    let crash_a = tmp_dir.path().join("crash_a.flag");
    let spec_a = VcCliCommandSpec {
        program: "python".into(),
        mcp_args: vec![
            "-B".to_string(),
            "-u".to_string(),
            script_path.display().to_string(),
            state_a.display().to_string(),
            crash_a.display().to_string(),
        ],
        version_args: vec!["--version".to_string()],
        timeout: std::time::Duration::from_secs(10),
    };
    let backend_a = SubprocessVcBackend::with_cli_spec(Some(spec_a), false);

    let mut first_pid = None;
    for call_idx in 0..3 {
        let fig_name = format!("Fig_{call_idx}.ai");
        let res = backend_a
            .run_mcp_batch_session(Some(Path::new(&fig_name)), &batch, false, None)
            .await
            .expect("warm daemon batch call");
        assert_eq!(res.completed, 2);
        assert_eq!(res.failed, 0);
        let cur_pid = backend_a
            .warm_daemon_pid()
            .await
            .expect("warm daemon alive");
        if let Some(p0) = first_pid {
            assert_eq!(
                cur_pid, p0,
                "all 3 sequential calls must reuse the same child PID"
            );
        } else {
            first_pid = Some(cur_pid);
        }
    }
    assert_eq!(backend_a.daemon_spawn_count(), 1);
    assert_eq!(
        read_counts(&state_a),
        (1, 3),
        "3 sequential batches must negotiate initialize ONCE (initialize_count == 1)"
    );

    // Kill the underlying child while keeping `Some(WarmVcDaemon)` in the mutex to test health check + respawn
    {
        let mut guard = backend_a.daemon_handle().lock().await;
        guard
            .as_mut()
            .expect("daemon cached")
            .kill()
            .await
            .expect("kill child");
    }

    let res_after_kill = backend_a
        .run_mcp_batch_session(Some(Path::new("Fig_after_kill.ai")), &batch, false, None)
        .await
        .expect("respawn after child kill");
    assert_eq!(res_after_kill.completed, 2);
    assert_eq!(backend_a.daemon_spawn_count(), 2);
    assert_eq!(
        read_counts(&state_a),
        (2, 4),
        "killing the child must trigger clean respawn (initialize_count == 2)"
    );
    backend_a.shutdown_daemon().await;

    // Case 2: 3 sequential batch calls (`initialize_count == 1`), followed by a mid-session
    // child crash during Call 4 (`os._exit(1)` mid-RPC) -> transparent respawn & replay (`initialize_count == 2`)!
    let state_b = tmp_dir.path().join("state_b.json");
    let crash_b = tmp_dir.path().join("crash_b.flag");
    let spec_b = VcCliCommandSpec {
        program: "python".into(),
        mcp_args: vec![
            "-B".to_string(),
            "-u".to_string(),
            script_path.display().to_string(),
            state_b.display().to_string(),
            crash_b.display().to_string(),
        ],
        version_args: vec!["--version".to_string()],
        timeout: std::time::Duration::from_secs(10),
    };
    let backend_b = SubprocessVcBackend::with_cli_spec(Some(spec_b), false);

    for _ in 0..3 {
        backend_b
            .run_mcp_batch_session(Some(Path::new("WarmFig.ai")), &batch, false, None)
            .await
            .expect("warm call");
    }
    assert_eq!(read_counts(&state_b), (1, 3));

    let res_after_crash = backend_b
        .run_mcp_batch_session(Some(Path::new("CRASH_ONCE.ai")), &batch, false, None)
        .await
        .expect("transparent respawn and replay on mid-session child crash");
    assert_eq!(res_after_crash.completed, 2);
    assert_eq!(backend_b.daemon_spawn_count(), 2);
    assert_eq!(
        read_counts(&state_b),
        (2, 4),
        "mid-session child crash must respawn cleanly (initialize_count == 2)"
    );
    backend_b.shutdown_daemon().await;
}
