#![deny(clippy::print_stdout)]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use figmend_model::ProvenanceManifest;
use figmend_pdf::PT_PER_MM;
use figmend_pdf::lopdf::{
    Document as LopdfDoc, Object, Stream, content::Content, content::Operation, dictionary,
};
use serde_json::Value;
use tempfile::tempdir;
use tiff::decoder::Decoder as TiffDecoder;
use tiff::tags::Tag;

fn figmend_bin() -> &'static str {
    env!("CARGO_BIN_EXE_figmend")
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn build_test_pdf_bytes(width_mm: f64, height_mm: f64, stroke_pt: f64) -> Vec<u8> {
    let mut doc = LopdfDoc::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content = Content {
        operations: vec![
            Operation::new("w", vec![stroke_pt.into()]),
            Operation::new("RG", vec![0.0.into(), 0.45.into(), 0.70.into()]),
            Operation::new("m", vec![12.0.into(), 18.0.into()]),
            Operation::new("l", vec![160.0.into(), 110.0.into()]),
            Operation::new("S", vec![]),
        ],
    };
    let stream_id = doc.add_object(Stream::new(
        dictionary! {},
        content.encode().expect("encode pdf stream"),
    ));
    let w_pt = width_mm * PT_PER_MM;
    let h_pt = height_mm * PT_PER_MM;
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

fn run_figmend(args: &[&str]) -> std::process::Output {
    Command::new(figmend_bin())
        .args(args)
        .output()
        .expect("spawn figmend binary")
}

#[test]
fn cli_doctor_and_profiles_subcommands() {
    let doc_out = run_figmend(&["doctor", "--format", "json"]);
    assert!(
        doc_out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_json: Value = serde_json::from_slice(&doc_out.stdout).expect("valid doctor json");
    assert_eq!(doc_json["ok"], true);
    assert_eq!(doc_json["builtin_profile_count"], 8);
    assert_eq!(
        doc_json["vectorcraft"]["pure_rust_pdf_fallback_ready"],
        true
    );

    let list_out = run_figmend(&["profiles"]);
    assert!(list_out.status.success());
    let list_md = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_md.contains("nature"));
    assert!(list_md.contains("cell_press"));
    assert!(list_md.contains("science"));

    let nature_ed = run_figmend(&[
        "profiles",
        "nature",
        "--variant",
        "extended_data",
        "--format",
        "json",
    ]);
    assert!(nature_ed.status.success());
    let nature_json: Value =
        serde_json::from_slice(&nature_ed.stdout).expect("resolved profile json");
    assert_eq!(nature_json["id"], "nature");
    assert_eq!(nature_json["active_variant"], "extended_data");
    assert_eq!(nature_json["max_height_mm"], 170.0);
}

#[test]
fn cli_check_ci_exit_codes_sarif_and_github_formats() {
    let dir = tempdir().expect("tempdir");
    let failing_pdf = dir.path().join("Fig1_fail.pdf");
    let passing_pdf = dir.path().join("Fig2_pass.pdf");
    fs::write(&failing_pdf, build_test_pdf_bytes(95.0, 70.0, 0.12)).expect("write failing pdf");
    fs::write(&passing_pdf, build_test_pdf_bytes(89.0, 70.0, 0.50)).expect("write passing pdf");

    // 1. Failing figure with `--ci --format sarif` -> exit code 1 + valid SARIF 2.1.0 JSON
    let sarif_out = run_figmend(&[
        "check",
        failing_pdf.to_str().expect("utf8 path"),
        "--profile",
        "nature",
        "--column",
        "single",
        "--ci",
        "--format",
        "sarif",
    ]);
    assert_eq!(
        sarif_out.status.code(),
        Some(1),
        "expected exit code 1 under --ci for failing figure"
    );
    let sarif: Value = serde_json::from_slice(&sarif_out.stdout).expect("valid SARIF 2.1.0 JSON");
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(
        sarif["$schema"],
        "https://json.schemastore.org/sarif-2.1.0.json"
    );
    assert_eq!(sarif["runs"][0]["tool"]["driver"]["name"], "FigMend");
    let results = sarif["runs"][0]["results"]
        .as_array()
        .expect("sarif results array");
    assert!(!results.is_empty());
    assert!(results.iter().any(|r| r["level"] == "error"));
    assert!(
        results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
            .as_str()
            .is_some_and(|u| u.ends_with("Fig1_fail.pdf"))
    );

    // 2. GitHub Actions workflow annotations without `--ci` -> exit code 0 + `::error` lines
    let gh_out = run_figmend(&[
        "check",
        failing_pdf.to_str().expect("utf8 path"),
        "--profile",
        "nature",
        "--column",
        "single",
        "--format",
        "github",
    ]);
    assert_eq!(gh_out.status.code(), Some(0));
    let gh_str = String::from_utf8_lossy(&gh_out.stdout);
    assert!(gh_str.contains("::error file="));

    // 3. Passing figure with `--ci --format json` -> exit code 0 + passed == true
    let pass_out = run_figmend(&[
        "check",
        passing_pdf.to_str().expect("utf8 path"),
        "--profile",
        "nature",
        "--column",
        "single",
        "--ci",
        "--format",
        "json",
    ]);
    assert_eq!(
        pass_out.status.code(),
        Some(0),
        "passing figure failed: {}",
        String::from_utf8_lossy(&pass_out.stdout)
    );
    let pass_json: Value = serde_json::from_slice(&pass_out.stdout).expect("json");
    assert_eq!(pass_json["passed"], true);

    // 4. Directory batch check with `--ci --format sarif` -> exit code 1 (1 pass + 1 fail)
    let dir_out = run_figmend(&[
        "check",
        dir.path().to_str().expect("utf8 dir"),
        "--profile",
        "nature",
        "--column",
        "single",
        "--ci",
        "--format",
        "sarif",
    ]);
    assert_eq!(dir_out.status.code(), Some(1));
    let dir_sarif: Value = serde_json::from_slice(&dir_out.stdout).expect("batch sarif");
    assert_eq!(dir_sarif["version"], "2.1.0");
}

#[test]
fn cli_diff_visual_out_cleanup_svg_finish_corpus_and_bench() {
    let dir = tempdir().expect("tempdir");
    let old_pdf = dir.path().join("Fig3_v1.pdf");
    let new_pdf = dir.path().join("Fig3_v2.pdf");
    fs::write(&old_pdf, build_test_pdf_bytes(95.0, 70.0, 0.15)).expect("write old pdf");
    fs::write(&new_pdf, build_test_pdf_bytes(89.0, 70.0, 0.55)).expect("write new pdf");

    // 1. `figmend diff <old> <new> --visual-out <diff.png>`
    let diff_png = dir.path().join("Fig3_diff.png");
    let diff_out = run_figmend(&[
        "diff",
        old_pdf.to_str().expect("old"),
        new_pdf.to_str().expect("new"),
        "--visual-out",
        diff_png.to_str().expect("diff png"),
        "--format",
        "json",
    ]);
    assert!(
        diff_out.status.success(),
        "diff failed: {}",
        String::from_utf8_lossy(&diff_out.stderr)
    );
    assert!(diff_png.is_file(), "visual diff PNG must be written");
    let decoded_png = image::open(&diff_png).expect("decode visual diff PNG");
    assert!(decoded_png.width() > 0 && decoded_png.height() > 0);
    let diff_json: Value = serde_json::from_slice(&diff_out.stdout).expect("diff json");
    assert_eq!(diff_json["report"]["identical"], false);

    // 2. `figmend cleanup-svg` on workspace golden `tests/golden/messy_chatgpt_pathway.svg`
    let golden_svg = workspace_root()
        .join("tests")
        .join("golden")
        .join("messy_chatgpt_pathway.svg");
    let svg_source = if golden_svg.is_file() {
        golden_svg
    } else {
        let fallback = dir.path().join("messy.svg");
        fs::write(
            &fallback,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 60"><rect x="0" y="0" width="120" height="60" opacity="0"/><g><text x="10" y="30" font-family="Arial" font-size="10"><tspan x="10" y="30">Dose </tspan><tspan x="38" y="30">-5 μM</tspan></text></g></svg>"#,
        )
        .expect("write fallback svg");
        fallback
    };
    let cleaned_svg = dir.path().join("cleaned_pathway.svg");
    let svg_out = run_figmend(&[
        "cleanup-svg",
        svg_source.to_str().expect("svg src"),
        "-o",
        cleaned_svg.to_str().expect("svg out"),
        "--format",
        "json",
    ]);
    assert!(
        svg_out.status.success(),
        "cleanup-svg failed: {}",
        String::from_utf8_lossy(&svg_out.stderr)
    );
    let cleaned_xml = fs::read_to_string(&cleaned_svg).expect("read cleaned svg");
    assert!(
        cleaned_xml.contains("<text"),
        "cleaned SVG must preserve live <text>"
    );
    let svg_json: Value = serde_json::from_slice(&svg_out.stdout).expect("svg report json");
    assert!(
        svg_json["cleanup"]["ssim"]
            .as_f64()
            .is_some_and(|s| s >= 0.90)
    );

    // 3. `figmend finish` verifying LZW `Predictor = 2` TIFF + cryptographic `provenance.json`
    let finish_dir = dir.path().join("submission");
    let finish_out = run_figmend(&[
        "finish",
        new_pdf.to_str().expect("new pdf"),
        "--profile",
        "nature",
        "-o",
        finish_dir.to_str().expect("finish dir"),
        "--formats",
        "pdf,tiff",
        "--dpi",
        "300",
        "--format",
        "json",
    ]);
    assert!(
        finish_out.status.success(),
        "finish failed: {}",
        String::from_utf8_lossy(&finish_out.stderr)
    );
    let finish_json: Value = serde_json::from_slice(&finish_out.stdout).expect("finish json");
    let tiff_path = Path::new(
        finish_json["tiff_output_path"]
            .as_str()
            .expect("tiff_output_path"),
    );
    let prov_path = Path::new(
        finish_json["provenance_path"]
            .as_str()
            .expect("provenance_path"),
    );
    assert!(tiff_path.is_file());
    assert!(prov_path.is_file());

    // Inspect TIFF IFD tags directly: Compression = 5 (LZW) and Predictor = 2 (Horizontal differencing)
    let mut tiff_dec =
        TiffDecoder::new(File::open(tiff_path).expect("open tiff")).expect("decode tiff");
    let compression = tiff_dec
        .get_tag_u32(Tag::Compression)
        .expect("Compression tag");
    let predictor = tiff_dec.get_tag_u32(Tag::Predictor).expect("Predictor tag");
    assert_eq!(compression, 5, "TIFF must use LZW compression (tag 5)");
    assert_eq!(
        predictor, 2,
        "TIFF must use Horizontal Predictor = 2 for compact scientific rasters"
    );

    let prov: ProvenanceManifest =
        serde_json::from_slice(&fs::read(prov_path).expect("read provenance"))
            .expect("parse provenance.json");
    assert!(prov.verify_research_integrity().is_ok());

    // 4. `figmend corpus` with `--subset fast --json-out`
    let corpus_json_path = dir.path().join("corpus_out.json");
    let corpus_out = run_figmend(&[
        "corpus",
        "--dir",
        dir.path().to_str().expect("corpus dir"),
        "--subset",
        "fast",
        "--json-out",
        corpus_json_path.to_str().expect("corpus json out"),
        "--format",
        "json",
    ]);
    assert!(corpus_out.status.success());
    assert!(corpus_json_path.is_file());
    let corpus_val: Value =
        serde_json::from_slice(&fs::read(&corpus_json_path).expect("read corpus json"))
            .expect("parse corpus json");
    assert_eq!(corpus_val["total_figures"], 2);

    // 5. `figmend bench --iterations 2 --format json`
    let bench_out = run_figmend(&["bench", "--iterations", "2", "--format", "json"]);
    assert!(bench_out.status.success());
    let bench_json: Value = serde_json::from_slice(&bench_out.stdout).expect("bench json");
    assert_eq!(bench_json["iterations"], 2);
    assert!(bench_json["cases"].as_array().is_some_and(|c| c.len() >= 4));
}

#[test]
fn cli_mcp_stdio_child_process_framing_has_zero_stray_stdout_bytes() {
    let dir = tempdir().expect("tempdir");
    let fig_pdf = dir.path().join("McpTest.pdf");
    fs::write(&fig_pdf, build_test_pdf_bytes(89.0, 70.0, 0.50)).expect("write pdf");

    let mut child = Command::new(figmend_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn figmend mcp");

    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let mut reader = BufReader::new(stdout);

    let init_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "cli-e2e-test", "version": "0.1.0" }
        }
    });
    let mut init_line = serde_json::to_string(&init_req).expect("serialize init");
    init_line.push('\n');
    stdin
        .write_all(init_line.as_bytes())
        .expect("write initialize");
    stdin.flush().expect("flush initialize");

    // Read initialize response before sending `notifications/initialized` + subsequent requests
    let mut raw_line = String::new();
    let n_init = reader
        .read_line(&mut raw_line)
        .expect("read initialize response");
    assert!(n_init > 0, "expected initialize response on stdout");
    let init_resp: Value = serde_json::from_str(raw_line.trim()).unwrap_or_else(|e| {
        panic!("stray non-JSON-RPC output during initialize: {raw_line:?} ({e})")
    });
    assert_eq!(init_resp["jsonrpc"], "2.0");
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "figmend");

    let followup_requests = [
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/list",
            "params": {}
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": {}
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "open_figure",
                "arguments": { "path": fig_pdf.display().to_string() }
            }
        }),
    ];

    for req in &followup_requests {
        let mut line = serde_json::to_string(req).expect("serialize request");
        line.push('\n');
        stdin.write_all(line.as_bytes()).expect("write request");
        stdin.flush().expect("flush stdin");
    }

    // Close stdin so the MCP server finishes cleanly after processing all RPC requests.
    drop(stdin);

    let mut by_id = std::collections::BTreeMap::new();
    loop {
        raw_line.clear();
        let n = reader.read_line(&mut raw_line).expect("read stdout line");
        if n == 0 {
            break;
        }
        let trimmed = raw_line.trim();
        assert!(
            !trimmed.is_empty(),
            "unexpected blank line on MCP stdout pipe"
        );
        let msg: Value = serde_json::from_str(trimmed).unwrap_or_else(|e| {
            panic!("stray non-JSON-RPC output on `figmend mcp` stdout: {trimmed:?} ({e})")
        });
        assert_eq!(msg["jsonrpc"], "2.0");
        let id = msg["id"].as_i64().expect("numeric response id");
        by_id.insert(id, msg);
    }

    let status = child.wait().expect("wait figmend mcp");
    assert!(status.success(), "figmend mcp exited with {status}");
    assert_eq!(
        by_id.len(),
        3,
        "expected 3 followup JSON-RPC responses (notifications produce no response)"
    );
    assert!(
        by_id[&2]["result"]["resources"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
    );
    assert!(
        by_id[&3]["result"]["tools"]
            .as_array()
            .is_some_and(|t| t.len() == 17 || t.len() == 29)
    );
    // When Adobe Illustrator is absent on the host, default `--tools-mode auto` exposes exact 17 headless tools
    let doc_out = run_figmend(&["doctor", "--format", "json"]);
    let doc_val: Value = serde_json::from_slice(&doc_out.stdout).expect("doctor json");
    let expected_auto_tools = if doc_val["illustrator"]["available"].as_bool() == Some(true) {
        29
    } else {
        17
    };
    assert_eq!(
        by_id[&3]["result"]["tools"].as_array().map(Vec::len),
        Some(expected_auto_tools)
    );
    assert!(
        !by_id[&4]["result"]["isError"].as_bool().unwrap_or(false),
        "expected open_figure to succeed without domain error: {:?}",
        by_id[&4]
    );
    assert!(
        by_id[&4]["result"]["structuredContent"].is_object(),
        "MCP 2025-06-18 structuredContent must be populated on open_figure"
    );

    // Also verify `--tools-mode headless` (17 tools) and `--tools-mode all` (29 tools) + `2025-06-18` negotiation!
    for (mode_flag, expected_count) in [("headless", 17usize), ("all", 29usize)] {
        let mut mode_child = Command::new(figmend_bin())
            .args(["mcp", "--tools-mode", mode_flag])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn figmend mcp with --tools-mode");
        let mut m_in = mode_child.stdin.take().expect("stdin");
        let m_out = mode_child.stdout.take().expect("stdout");
        let mut m_reader = BufReader::new(m_out);

        let init_2025 = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "cli-mode-test", "version": "0.1.0" }
            }
        });
        writeln!(m_in, "{init_2025}").expect("write init");
        m_in.flush().expect("flush");
        let mut init_line = String::new();
        m_reader.read_line(&mut init_line).expect("read init");
        let init_v: Value = serde_json::from_str(init_line.trim()).expect("parse init");
        assert_eq!(init_v["result"]["protocolVersion"], "2025-06-18");

        writeln!(
            m_in,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .expect("notif");
        writeln!(
            m_in,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list", "params": {}})
        )
        .expect("tools/list");
        m_in.flush().expect("flush");
        drop(m_in);

        let mut list_line = String::new();
        m_reader.read_line(&mut list_line).expect("read tools/list");
        let list_v: Value = serde_json::from_str(list_line.trim()).expect("parse tools/list");
        assert_eq!(
            list_v["result"]["tools"].as_array().map(Vec::len),
            Some(expected_count),
            "unexpected tool count for `--tools-mode {mode_flag}`"
        );
        assert!(mode_child.wait().expect("wait").success());
    }
}

#[test]
fn cli_cleanup_svg_pdf_out_fix_submission_save_plan_and_panel_style() {
    let dir = tempdir().expect("tempdir");
    let root = workspace_root();

    // 1. `figmend cleanup-svg <in.svg> -o <out.svg> --pdf-out <out.pdf>`
    let golden_svg = root
        .join("tests")
        .join("golden")
        .join("messy_chatgpt_pathway.svg");
    let cleaned_svg = dir.path().join("pathway_clean.svg");
    let cleaned_pdf = dir.path().join("pathway_clean.pdf");
    let svg_res = run_figmend(&[
        "cleanup-svg",
        golden_svg.to_str().expect("svg"),
        "-o",
        cleaned_svg.to_str().expect("out svg"),
        "--pdf-out",
        cleaned_pdf.to_str().expect("out pdf"),
        "--format",
        "json",
    ]);
    assert!(
        svg_res.status.success(),
        "cleanup-svg --pdf-out failed: {}",
        String::from_utf8_lossy(&svg_res.stderr)
    );
    assert!(cleaned_svg.is_file());
    assert!(cleaned_pdf.is_file());
    let pdf_bytes = fs::read(&cleaned_pdf).expect("read cleaned vector PDF");
    let pdf_insp = figmend_pdf::inspect_pdf_bytes(&pdf_bytes).expect("inspect cleaned vector PDF");
    assert!(
        !pdf_insp.has_unembedded_fonts,
        "cleanup-svg --pdf-out must embed TrueType /Type0 fonts"
    );
    assert!(!pdf_insp.has_type3_fonts);
    assert!(
        !pdf_insp.texts.is_empty(),
        "cleanup-svg --pdf-out must preserve live editable text runs in the exported PDF"
    );

    // 2. `figmend save-plan` on `tests/golden/noncompliant_nature_2panel.pdf`
    let noncompliant_pdf = root
        .join("tests")
        .join("golden")
        .join("noncompliant_nature_2panel.pdf");
    let plan_path = dir.path().join("fig1.figmend-plan.json");
    let plan_out = run_figmend(&[
        "save-plan",
        noncompliant_pdf.to_str().expect("noncompliant pdf"),
        "--profile",
        "nature",
        "--column",
        "single",
        "-o",
        plan_path.to_str().expect("plan out"),
        "--format",
        "json",
    ]);
    assert!(
        plan_out.status.success(),
        "save-plan failed: {}",
        String::from_utf8_lossy(&plan_out.stderr)
    );
    assert!(plan_path.is_file());
    let plan_meta: Value = serde_json::from_slice(&plan_out.stdout).expect("save-plan json");
    assert!(plan_meta["ops_count"].as_u64().unwrap_or(0) >= 3);

    // 3. `figmend fix-submission` on `tests/golden/noncompliant_nature_2panel.pdf`
    let sub_dir = dir.path().join("fixed_submission");
    let sub_out = run_figmend(&[
        "fix-submission",
        noncompliant_pdf.to_str().expect("noncompliant pdf"),
        "--profile",
        "nature",
        "--column",
        "single",
        "-o",
        sub_dir.to_str().expect("sub dir"),
        "--formats",
        "pdf,tiff,png",
        "--format",
        "json",
    ]);
    // Outputs are written either way; exit 1 means compliance failures remain after fixing
    // (this fixture keeps findings that only a person can resolve), exit 2 would be an error.
    assert!(
        matches!(sub_out.status.code(), Some(0 | 1)),
        "fix-submission failed: {}",
        String::from_utf8_lossy(&sub_out.stderr)
    );
    let sub_json: Value = serde_json::from_slice(&sub_out.stdout).expect("fix-submission json");
    let fixed_pdf_path = Path::new(
        sub_json["finish_outcome"]["pdf_output_path"]
            .as_str()
            .expect("pdf_output_path"),
    );
    let fixed_tiff_path = Path::new(
        sub_json["finish_outcome"]["tiff_output_path"]
            .as_str()
            .expect("tiff_output_path"),
    );
    let fixed_png_path = Path::new(
        sub_json["finish_outcome"]["png_output_path"]
            .as_str()
            .expect("png_output_path"),
    );
    let fixed_prov_path = Path::new(
        sub_json["finish_outcome"]["provenance_path"]
            .as_str()
            .expect("provenance_path"),
    );
    assert!(fixed_pdf_path.is_file());
    assert!(fixed_tiff_path.is_file());
    assert!(fixed_png_path.is_file());
    assert!(fixed_prov_path.is_file());

    let fixed_pdf_raw = fs::read(fixed_pdf_path).expect("read fixed PDF");
    let fixed_insp = figmend_pdf::inspect_pdf_bytes(&fixed_pdf_raw).expect("inspect fixed PDF");
    assert!((fixed_insp.pages[0].media_box_mm.width_mm - 89.0).abs() < 0.05);
    assert!(!fixed_insp.has_unembedded_fonts);
    assert!(!fixed_insp.has_type3_fonts);
    assert!(
        fixed_insp
            .texts
            .iter()
            .any(|t| t.text.contains("10 \u{03BC}M")),
        "expected Symbol '10 mM' transcoded to '10 μM' in fixed PDF, got {:?}",
        fixed_insp.texts
    );
    assert!(
        fixed_insp
            .texts
            .iter()
            .any(|t| t.text.contains("\u{2212}2.5")),
        "expected '-2.5' rewritten to '−2.5' (U+2212) in fixed PDF, got {:?}",
        fixed_insp.texts
    );

    // 4. `figmend panel-style` on `tests/golden/compliant_nature_single.pdf`
    let compliant_pdf = root
        .join("tests")
        .join("golden")
        .join("compliant_nature_single.pdf");
    let mplstyle_path = dir.path().join("panel_a.mplstyle");
    let style_out = run_figmend(&[
        "panel-style",
        compliant_pdf.to_str().expect("compliant pdf"),
        "--panel",
        "a",
        "--tool",
        "matplotlib",
        "-o",
        mplstyle_path.to_str().expect("mplstyle out"),
        "--profile",
        "nature",
        "--format",
        "json",
    ]);
    assert!(
        style_out.status.success(),
        "panel-style failed: {}",
        String::from_utf8_lossy(&style_out.stderr)
    );
    assert!(mplstyle_path.is_file());
    let mpl_content = fs::read_to_string(&mplstyle_path).expect("read mplstyle");
    assert!(mpl_content.contains("figure.figsize"));
    assert!(mpl_content.contains("font.sans-serif"));
}
