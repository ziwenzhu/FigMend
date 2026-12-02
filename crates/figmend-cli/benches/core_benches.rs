#![deny(clippy::print_stdout)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use figmend_cli::bench::{
    build_synthetic_bench_model, build_synthetic_bench_pdf, build_synthetic_messy_svg,
};
use figmend_model::{
    FontEncodingClass, HeadlessBackend, Transform2D, estimate_text_width_pt, transcode_to_unicode,
};
use figmend_plan::{PanelFixPolicy, PlanOptions, build_fix_plan};
use figmend_rules::{ArtboardScope, CheckOptions, ColumnSpec, ProfileCatalog, check_compliance};
use figmend_svg::{CleanupOptions, cleanup_svg};
use figmend_vc::ResilientVcAdapter;

fn bench_geometry_and_fonts(c: &mut Criterion) {
    let xf = Transform2D::new(0.866_025_4, 0.5, -0.48, 0.84, 12.0, -8.0);
    c.bench_function("svd_width_symbol_transcode", |b| {
        b.iter(|| {
            let sv = black_box(xf).singular_values();
            let width =
                estimate_text_width_pt(black_box("10 μM ± 0.5 °C (p < 0.001)"), "Arial", 6.0);
            let transcoded =
                transcode_to_unicode(black_box("10 mM DF/F"), FontEncodingClass::AdobeSymbol);
            black_box((sv, width, transcoded))
        });
    });
}

fn bench_compliance_and_planner(c: &mut Criterion) {
    let catalog = ProfileCatalog::builtin().expect("builtin catalog");
    let nature = catalog.resolve("nature", Some("main")).expect("nature");
    let model = build_synthetic_bench_model(4, 12);
    let check_opts = CheckOptions {
        column: ColumnSpec::Single,
        artboard_scope: ArtboardScope::All,
        reference_date: "2026-11-22".to_owned(),
    };
    let plan_opts = PlanOptions {
        column: ColumnSpec::Single,
        artboard_scope: ArtboardScope::All,
        panel_policy: PanelFixPolicy::Normalize,
        remap_cvd_vectors: true,
        include_split_lines: false,
    };

    c.bench_function("check_compliance_and_build_fix_plan", |b| {
        b.iter(|| {
            let rep = check_compliance(black_box(&model), &nature, &check_opts);
            let plan = build_fix_plan(&model, &rep, &nature, &plan_opts);
            black_box(plan)
        });
    });

    let pdf_bytes = build_synthetic_bench_pdf(95.0, 80.0, 30);
    let adapter = ResilientVcAdapter::new();
    c.bench_function("headless_pdf_inspect_and_check", |b| {
        b.iter(|| {
            let parsed = adapter
                .inspect_bytes(black_box(&pdf_bytes), None)
                .expect("inspect pdf");
            let rep = check_compliance(&parsed, &nature, &check_opts);
            black_box(rep)
        });
    });
}

fn bench_svg_cleanup(c: &mut Criterion) {
    let svg = build_synthetic_messy_svg();
    let opts = CleanupOptions::default();
    c.bench_function("cleanup_svg_with_ssim_oracle", |b| {
        b.iter(|| {
            let out = cleanup_svg(black_box(&svg), &opts).expect("cleanup svg");
            black_box(out)
        });
    });
}

criterion_group!(
    benches,
    bench_geometry_and_fonts,
    bench_compliance_and_planner,
    bench_svg_cleanup
);
criterion_main!(benches);
