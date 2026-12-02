use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

use figmend_model::{
    Artboard, ArtboardRect, ColorMode, ColorSpec, ColorUsage, EffectivePt, FigureFingerprint,
    FigureModel, FontEncodingClass, FontWeight, HeadlessBackend, LocalPt, ModelSource, Panel,
    Placement, Ppi, StrokeItem, TextRole, TextRun, Transform2D, estimate_text_width_pt,
    transcode_to_unicode,
};
use figmend_pdf::PT_PER_MM;
use figmend_pdf::lopdf::{
    Document as LopdfDoc, Object, Stream, content::Content, content::Operation, dictionary,
};
use figmend_plan::{PanelFixPolicy, PlanOptions, build_fix_plan, generate_mplstyle};
use figmend_rules::{ArtboardScope, CheckOptions, ColumnSpec, ProfileCatalog, check_compliance};
use figmend_svg::{CleanupOptions, cleanup_svg};
use figmend_vc::ResilientVcAdapter;
use serde::{Deserialize, Serialize};

/// Result for a single benchmark workload in `figmend bench`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchCaseResult {
    pub name: String,
    pub description: String,
    pub iterations: usize,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub mean_ms: f64,
    pub max_ms: f64,
    pub target_ms: f64,
    pub within_target: bool,
}

/// Aggregated report returned by `figmend bench`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchSuiteReport {
    pub iterations: usize,
    pub all_within_targets: bool,
    pub cases: Vec<BenchCaseResult>,
}

impl BenchSuiteReport {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        let _ = writeln!(
            md,
            "## FigMend Performance Benchmark Suite (`iterations = {}`)\n",
            self.iterations
        );
        let _ = writeln!(
            md,
            "| Benchmark | p50 (ms) | Mean (ms) | Min (ms) | Max (ms) | Target (ms) | Status |"
        );
        let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|---|");
        for c in &self.cases {
            let status = if c.within_target { "PASS" } else { "SLOW" };
            let _ = writeln!(
                md,
                "| `{}` | {:.3} | {:.3} | {:.3} | {:.3} | {:.1} | {} |",
                c.name, c.p50_ms, c.mean_ms, c.min_ms, c.max_ms, c.target_ms, status
            );
        }
        md
    }
}

/// Builds a deterministic multi-stroke vector PDF in memory for headless inspection & compliance timing.
#[must_use]
pub fn build_synthetic_bench_pdf(width_mm: f64, height_mm: f64, stroke_count: usize) -> Vec<u8> {
    let mut doc = LopdfDoc::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut operations = Vec::with_capacity(stroke_count * 4 + 2);
    operations.push(Operation::new("w", vec![0.18.into()]));
    operations.push(Operation::new(
        "RG",
        vec![0.85.into(), 0.12.into(), 0.12.into()],
    ));

    for i in 0..stroke_count {
        let y = 12.0 + (i as f64) * 2.5;
        operations.push(Operation::new("m", vec![10.0.into(), y.into()]));
        operations.push(Operation::new("l", vec![180.0.into(), (y + 1.0).into()]));
        operations.push(Operation::new("S", vec![]));
    }

    let stream_id = doc.add_object(Stream::new(
        dictionary! {},
        Content { operations }.encode().expect("encode pdf stream"),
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
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("serialize bench pdf");
    out
}

/// Builds a synthetic multi-panel `FigureModel` exercising SVD, Symbol transcoding, minus signs,
/// CVD CIEDE2000 checks, and `.mplstyle` fix planning.
#[must_use]
pub fn build_synthetic_bench_model(panel_count: usize, items_per_panel: usize) -> FigureModel {
    let mut panels = Vec::with_capacity(panel_count);
    let mut texts = Vec::with_capacity(panel_count * items_per_panel);
    let mut strokes = Vec::with_capacity(panel_count * items_per_panel);

    for p in 0..panel_count {
        let col = (p % 2) as f64;
        let row = (p / 2) as f64;
        let x0 = 6.0 + col * 44.0;
        let y0 = 6.0 + row * 42.0;
        let pid = format!("panel_{}", (b'a' + (p as u8)) as char);
        let label_ch = ((b'a' + (p as u8)) as char).to_string();

        panels.push(Panel {
            id: pid.clone(),
            label: Some(label_ch),
            artboard_index: 0,
            bounds: ArtboardRect::from_mm(x0, y0, x0 + 38.0, y0 + 36.0),
            inner_axes_bounds: Some(ArtboardRect::from_mm(
                x0 + 6.0,
                y0 + 4.0,
                x0 + 36.0,
                y0 + 30.0,
            )),
            transform: Transform2D::uniform_scale(0.35),
            provenance: None,
            annotation_ids: Vec::new(),
            recorded_fixes: Vec::new(),
        });

        for i in 0..items_per_panel {
            let ty = y0 + 5.0 + (i as f64) * 2.2;
            texts.push(TextRun {
                id: Some(format!("t_{p}_{i}")),
                content: if i % 2 == 0 {
                    "10 mM".to_owned()
                } else {
                    "-2.5".to_owned()
                },
                font_family: if i % 2 == 0 {
                    "Symbol".to_owned()
                } else {
                    "Arial".to_owned()
                },
                postscript_name: None,
                weight: FontWeight::Regular,
                italic: false,
                encoding_class: if i % 2 == 0 {
                    FontEncodingClass::AdobeSymbol
                } else {
                    FontEncodingClass::Unicode
                },
                notdef_count: 0,
                font_embedded: Some(true),
                is_type3_font: false,
                is_outlined: false,
                local_size: LocalPt::new(10.0),
                effective_size: EffectivePt::new(3.5),
                transform: Transform2D::uniform_scale(0.35),
                bounds: ArtboardRect::from_mm(x0 + 4.0, ty, x0 + 16.0, ty + 2.0),
                placement: Placement::OnArtboard(0),
                role: TextRole::TickLabel,
                line_id: None,
                fill_color: None,
                panel_id: Some(pid.clone()),
                layer_path: vec!["Layer 1".to_owned()],
                note: None,
            });

            strokes.push(StrokeItem {
                id: Some(format!("s_{p}_{i}")),
                local_width: LocalPt::new(0.5),
                effective_width: EffectivePt::new(0.175),
                transform: Transform2D::uniform_scale(0.35),
                bounds: ArtboardRect::from_mm(x0 + 6.0, ty, x0 + 34.0, ty + 0.5),
                placement: Placement::OnArtboard(0),
                stroke_color: Some(if i % 2 == 0 {
                    ColorSpec::Rgb {
                        r: 220,
                        g: 25,
                        b: 25,
                    }
                } else {
                    ColorSpec::Rgb { r: 0, g: 165, b: 0 }
                }),
                fill_color: None,
                panel_id: Some(pid.clone()),
                is_clipping_mask: false,
                is_background_rect: false,
                anchor_count: 2,
                subpath_count: 1,
                layer_path: vec!["Layer 1".to_owned()],
                note: None,
            });
        }
    }

    FigureModel {
        artboards: vec![Artboard::new(
            0,
            "Fig 1",
            ArtboardRect::from_mm(0.0, 0.0, 96.0, 120.0),
        )],
        raster_effects_dpi: Some(Ppi::new(72.0)),
        texts,
        strokes,
        rasters: Vec::new(),
        colors: vec![
            ColorUsage {
                color: ColorSpec::Rgb {
                    r: 220,
                    g: 25,
                    b: 25,
                },
                color_mode: ColorMode::Rgb,
                icc_profile: None,
                usage_count: 12,
                artboard_index: Some(0),
                panel_id: Some("panel_a".to_owned()),
                used_in_strokes: true,
                used_in_fills: false,
            },
            ColorUsage {
                color: ColorSpec::Rgb { r: 0, g: 165, b: 0 },
                color_mode: ColorMode::Rgb,
                icc_profile: None,
                usage_count: 12,
                artboard_index: Some(0),
                panel_id: Some("panel_a".to_owned()),
                used_in_strokes: true,
                used_in_fills: false,
            },
        ],
        document_color_mode: ColorMode::Rgb,
        icc_profile_name: None,
        panels,
        fingerprint: FigureFingerprint::default(),
        source: ModelSource::PdfFallback,
    }
}

/// Builds a messy AI-style SVG with split `<tspan>` runs, full-page white rect, and noisy polyline.
#[must_use]
pub fn build_synthetic_messy_svg() -> String {
    let mut points = String::new();
    for i in 0..120_u32 {
        let x = 15.0 + f64::from(i) * 0.35;
        let y = 45.0 + if i % 2 == 0 { 0.04 } else { -0.04 };
        let _ = write!(points, "{x:.3},{y:.3} ");
    }
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100" width="200" height="100">
  <rect x="0" y="0" width="200" height="100" fill="#ffffff"/>
  <rect x="10" y="10" width="50" height="20" opacity="0"/>
  <g id="wrap"><g id="inner">
    <text x="20" y="25" font-family="Arial" font-size="8"><tspan x="20" y="25">Signal </tspan><tspan x="45" y="25">-2.5 μM</tspan></text>
    <polyline fill="none" stroke="#0072B2" stroke-width="1.2" points="{points}"/>
  </g></g>
</svg>"##
    )
}

fn measure_case<F: FnMut()>(
    name: &str,
    description: &str,
    iterations: usize,
    target_ms: f64,
    mut f: F,
) -> BenchCaseResult {
    let runs = iterations.max(1);
    // Warm-up pass
    f();

    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t0 = Instant::now();
        f();
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let min_ms = samples[0];
    let max_ms = samples[samples.len() - 1];
    let p50_ms = samples[samples.len() / 2];
    let mean_ms = samples.iter().sum::<f64>() / (samples.len() as f64);

    BenchCaseResult {
        name: name.to_owned(),
        description: description.to_owned(),
        iterations: runs,
        min_ms,
        p50_ms,
        mean_ms,
        max_ms,
        target_ms,
        within_target: p50_ms <= target_ms,
    }
}

/// Executes the built-in performance suite against latency targets.
#[must_use]
pub fn run_builtin_benchmarks(iterations: usize) -> BenchSuiteReport {
    let runs = iterations.max(1);
    let catalog = ProfileCatalog::builtin().expect("builtin profiles");
    let nature = catalog.resolve("nature", Some("main")).expect("nature");

    let pdf_bytes = build_synthetic_bench_pdf(95.0, 80.0, 40);
    let adapter = ResilientVcAdapter::new();
    let check_opts = CheckOptions {
        column: ColumnSpec::Single,
        artboard_scope: ArtboardScope::All,
        reference_date: figmend_model::utc_today(),
    };

    let synth_model = build_synthetic_bench_model(4, 12);
    let synth_report = check_compliance(&synth_model, &nature, &check_opts);
    let plan_opts = PlanOptions {
        column: ColumnSpec::Single,
        artboard_scope: ArtboardScope::All,
        panel_policy: PanelFixPolicy::Normalize,
        remap_cvd_vectors: false,
        include_split_lines: false,
    };

    let messy_svg = build_synthetic_messy_svg();
    let svg_opts = CleanupOptions::default();

    let mut cases = Vec::with_capacity(4);

    cases.push(measure_case(
        "svd_and_font_metrics_1k",
        "1,000 closed-form 2x2 SVD + Liberation Sans width + Adobe Symbol transcode ops",
        runs,
        25.0,
        || {
            let m = Transform2D::new(0.866_025_4, 0.5, -0.48, 0.84, 12.0, -8.0);
            for _ in 0..1_000 {
                let sv = black_box(m).singular_values();
                let w =
                    estimate_text_width_pt(black_box("Concentration (10 μM ± 0.5)"), "Arial", 6.5);
                let sym =
                    transcode_to_unicode(black_box("10 mM DF/F"), FontEncodingClass::AdobeSymbol);
                black_box((sv, w, sym));
            }
        },
    ));

    cases.push(measure_case(
        "headless_check_typical_pdf",
        "Headless PDF parse + FigureModel normalization + Nature compliance check (budget < 200 ms)",
        runs,
        200.0,
        || {
            let model = adapter
                .inspect_bytes(black_box(&pdf_bytes), None)
                .expect("inspect synthetic pdf");
            let rep = check_compliance(&model, &nature, &check_opts);
            black_box(rep);
        },
    ));

    cases.push(measure_case(
        "fix_planning_typical",
        "Backend-neutral fix planning + inverse undo ops + .mplstyle emission (budget < 50 ms)",
        runs,
        50.0,
        || {
            let plan = build_fix_plan(
                black_box(&synth_model),
                black_box(&synth_report),
                &nature,
                &plan_opts,
            );
            let style = generate_mplstyle("panel_a", synth_model.panels[0].bounds, &nature);
            black_box((plan, style));
        },
    ));

    cases.push(measure_case(
        "svg_cleanup_live_text",
        "5-stage live-text SVG cleanup + resvg SSIM render verification",
        runs,
        500.0,
        || {
            let cleaned = cleanup_svg(black_box(&messy_svg), &svg_opts).expect("cleanup svg");
            black_box(cleaned);
        },
    ));

    let all_within_targets = cases.iter().all(|c| c.within_target);
    BenchSuiteReport {
        iterations: runs,
        all_within_targets,
        cases,
    }
}
