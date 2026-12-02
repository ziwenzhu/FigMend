//! Rules and profile fields added in version 1.0.0.

use figmend_model::FigureModel;
use figmend_rules::{
    ArtboardScope, CheckOptions, ColumnSpec, ComplianceReport, ProfileCatalog, RuleId, Severity,
    StyleSummary, ValueSource, VisionSimulation, check_compliance, simulate_srgb8,
    style_inconsistencies,
};
use serde_json::{Value, json};

fn model(width_mm: f64, height_mm: f64, texts: Value, strokes: Value) -> FigureModel {
    serde_json::from_value(json!({
        "artboards": [{
            "index": 0,
            "name": "Fig 1",
            "rect": { "left": 0.0, "top": 0.0, "right": width_mm, "bottom": height_mm },
        }],
        "texts": texts,
        "strokes": strokes,
        "rasters": [],
        "colors": [],
        "document_color_mode": "rgb",
        "panels": [],
        "fingerprint": { "artboard_count": 1, "item_count": 0 },
        "source": "pdf_fallback",
    }))
    .expect("FigureModel from JSON")
}

fn check(profile_id: &str, model: &FigureModel) -> ComplianceReport {
    let profile = ProfileCatalog::builtin()
        .expect("builtin")
        .resolve(profile_id, None)
        .expect("profile");
    let opts = CheckOptions {
        column: ColumnSpec::Auto,
        artboard_scope: ArtboardScope::All,
        reference_date: "2026-11-24".to_owned(),
    };
    check_compliance(model, &profile, &opts)
}

fn of(report: &ComplianceReport, rule: RuleId) -> Vec<&figmend_rules::Finding> {
    report
        .findings
        .iter()
        .filter(|f| f.rule_id == rule)
        .collect()
}

fn stroke(width_pt: f64, gray: Option<f64>) -> Value {
    json!({
        "id": "s0",
        "local_width": width_pt,
        "effective_width": width_pt,
        "bounds": { "left": 10.0, "top": 10.0, "right": 40.0, "bottom": 30.0 },
        "placement": { "kind": "on_artboard", "artboard_index": 0 },
        "fill_color": gray.map(|v| json!({ "space": "gray", "v": v })),
    })
}

#[test]
fn a_recommended_limit_warns_and_a_required_one_fails() {
    // Cell Press recommends at most 200 mm; Nature requires at most 170 mm.
    let tall = model(85.0, 210.0, json!([]), json!([]));
    let cell = check("cell_press", &tall);
    let f = of(&cell, RuleId::ArtboardMaxHeight);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].severity, Severity::Warn);
    assert!(f[0].message.contains("recommends"), "{}", f[0].message);
    assert_eq!(f[0].value_source, Some(ValueSource::Journal));

    let nature = check("nature", &model(89.0, 210.0, json!([]), json!([])));
    assert_eq!(
        of(&nature, RuleId::ArtboardMaxHeight)[0].severity,
        Severity::Fail
    );
}

#[test]
fn a_finding_on_a_tool_default_says_so() {
    // Cancer Research's width range is a FigMend default, not the journal's.
    let report = check(
        "cancer_research",
        &model(200.0, 100.0, json!([]), json!([])),
    );
    let f = of(&report, RuleId::ArtboardWidth);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].value_source, Some(ValueSource::Tool));
    assert!(f[0].message.contains("FigMend default"), "{}", f[0].message);
}

#[test]
fn science_accepts_a_figure_narrower_than_a_column_but_not_a_wider_one() {
    let widths = |w: f64| {
        of(
            &check("science", &model(w, 100.0, json!([]), json!([]))),
            RuleId::ArtboardWidth,
        )
        .len()
    };
    assert_eq!(widths(40.0), 0, "narrower than one column");
    assert_eq!(widths(57.0), 0, "one column");
    assert!(widths(70.0) > 0, "wider than one column, not two columns");
    assert!(widths(190.0) > 0, "wider than the page");
}

#[test]
fn strokes_above_the_maximum_weight_are_reported_where_a_profile_sets_one() {
    let thick = model(85.0, 100.0, json!([]), json!([stroke(3.0, None)]));
    let cell = check("cell_press", &thick);
    let f = of(&cell, RuleId::StrokeTooThick);
    assert_eq!(f.len(), 1);
    // "Should be in the 0.5-1.5 pt range" is a recommendation.
    assert_eq!(f[0].severity, Severity::Warn);
    assert!(of(&check("nature", &thick), RuleId::StrokeTooThick).is_empty());
}

#[test]
fn grey_fills_outside_the_cell_press_limits_are_reported() {
    // 5% grey is lighter than 10%; 50% and 60% are less than 20% apart.
    let fills = json!([
        stroke(1.0, Some(0.95)),
        stroke(1.0, Some(0.5)),
        stroke(1.0, Some(0.4))
    ]);
    let report = check("cell_press", &model(85.0, 100.0, json!([]), fills));
    let f = of(&report, RuleId::GrayFillOutOfRange);
    assert_eq!(f.len(), 1);
    assert!(f[0].message.contains("5% grey"), "{}", f[0].message);
    assert!(f[0].message.contains("differ by less"), "{}", f[0].message);

    // Illustrator's black (about 87%) and a ramp of closely spaced tints are not grey fills.
    let ramp: Vec<Value> = [0.13, 0.98, 0.97, 0.96, 0.95, 0.93, 0.92]
        .iter()
        .map(|v| stroke(1.0, Some(*v)))
        .collect();
    let report = check("cell_press", &model(85.0, 100.0, json!([]), json!(ramp)));
    assert!(of(&report, RuleId::GrayFillOutOfRange).is_empty());

    let fine = json!([stroke(1.0, Some(0.7)), stroke(1.0, Some(0.4))]);
    let report = check("cell_press", &model(85.0, 100.0, json!([]), fine));
    assert!(of(&report, RuleId::GrayFillOutOfRange).is_empty());
}

#[test]
fn pnas_asks_for_italic_panel_labels_and_nature_for_upright_ones() {
    let label = |italic: bool| {
        json!([{
            "id": "t0",
            "content": "A",
            "font_family": "Arial",
            "weight": "bold",
            "italic": italic,
            "encoding_class": "unicode",
            "local_size": 9.0,
            "effective_size": 9.0,
            "bounds": { "left": 2.0, "top": 2.0, "right": 5.0, "bottom": 5.0 },
            "placement": { "kind": "on_artboard", "artboard_index": 0 },
            "role": "panel_label",
        }])
    };
    let slant_findings = |profile: &str, italic: bool| {
        of(
            &check(profile, &model(87.0, 100.0, label(italic), json!([]))),
            RuleId::PanelLabelStyle,
        )
        .iter()
        .filter(|f| f.message.contains("expected italic") || f.message.contains("expected upright"))
        .count()
    };
    assert_eq!(slant_findings("pnas", false), 1);
    assert_eq!(slant_findings("pnas", true), 0);
    assert_eq!(slant_findings("nature", true), 1);
    // Science does not state a slant, so it is not checked.
    assert_eq!(slant_findings("science", true), 0);
}

#[test]
fn figures_that_differ_from_the_rest_of_the_set_are_named() {
    let s = |font: &str, text: f64, label: f64, bold: bool| StyleSummary {
        main_font: font.to_owned(),
        text_pt: text,
        panel_label_pt: Some(label),
        panel_label_bold: Some(bold),
    };
    let (a, b, c) = (
        s("Arial", 6.0, 8.0, true),
        s("Arial", 6.2, 8.0, true),
        s("Helvetica", 6.0, 10.0, false),
    );
    let diffs = style_inconsistencies(&[("Fig 1", &a), ("Fig 2", &b), ("Fig 3", &c)]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert!(diffs[0].starts_with("Fig 3"));
    assert!(diffs[0].contains("Helvetica"));
    assert!(diffs[0].contains("10.0 pt"));
    assert!(diffs[0].contains("regular"));
    assert!(style_inconsistencies(&[("Fig 1", &a)]).is_empty());
}

#[test]
fn simulated_views_behave_as_expected() {
    // Greyscale output is neutral, and white and black are unchanged by every simulation.
    let g = simulate_srgb8([213, 94, 0], VisionSimulation::Greyscale);
    assert!(g[0] == g[1] && g[1] == g[2]);
    for sim in [
        VisionSimulation::Deuteranopia,
        VisionSimulation::Protanopia,
        VisionSimulation::Tritanopia,
        VisionSimulation::Greyscale,
    ] {
        assert_eq!(simulate_srgb8([0, 0, 0], sim), [0, 0, 0]);
        let w = simulate_srgb8([255, 255, 255], sim);
        assert!(w.iter().all(|c| *c >= 253), "{sim:?}: {w:?}");
    }
    // Red and green of equal lightness come out close together under deuteranopia.
    let (r, gr) = (
        simulate_srgb8([200, 60, 60], VisionSimulation::Deuteranopia),
        simulate_srgb8([60, 140, 60], VisionSimulation::Deuteranopia),
    );
    let gap = |a: [u8; 3], b: [u8; 3]| (i32::from(a[0]) - i32::from(b[0])).abs();
    assert!(gap(r, gr) < gap([200, 60, 60], [60, 140, 60]));
}
