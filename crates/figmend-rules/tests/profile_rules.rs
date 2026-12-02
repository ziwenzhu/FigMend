//! Profile rule behaviour: journals that
//! accept a range of widths, and page-covering border rectangles.

use figmend_model::FigureModel;
use figmend_rules::{
    ArtboardScope, CheckOptions, ColumnSpec, ProfileCatalog, RuleId, check_compliance,
};
use serde_json::json;

fn model(width_mm: f64, height_mm: f64, strokes: serde_json::Value) -> FigureModel {
    serde_json::from_value(json!({
        "artboards": [{
            "index": 0,
            "name": "Fig 1",
            "rect": { "left": 0.0, "top": 0.0, "right": width_mm, "bottom": height_mm },
        }],
        "texts": [],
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

fn opts() -> CheckOptions {
    CheckOptions {
        column: ColumnSpec::Auto,
        artboard_scope: ArtboardScope::All,
        reference_date: "2026-11-23".to_owned(),
    }
}

fn width_failures(profile_id: &str, width_mm: f64) -> usize {
    let catalog = ProfileCatalog::builtin().expect("builtin");
    let profile = catalog.resolve(profile_id, None).expect("profile");
    check_compliance(&model(width_mm, 100.0, json!([])), &profile, &opts())
        .findings
        .iter()
        .filter(|f| f.rule_id == RuleId::ArtboardWidth)
        .count()
}

#[test]
fn jci_accepts_any_width_in_its_range_and_nothing_outside_it() {
    // JCI: "Width of complete figure: 9-18 cm".
    for ok in [90.0, 104.0, 130.0, 180.0] {
        assert_eq!(
            width_failures("jci", ok),
            0,
            "{ok} mm is inside JCI's range"
        );
    }
    for bad in [80.0, 195.0] {
        assert!(
            width_failures("jci", bad) > 0,
            "{bad} mm is outside JCI's range"
        );
    }
}

#[test]
fn fixed_column_journals_still_require_a_column_width() {
    assert_eq!(width_failures("nature", 89.0), 0);
    assert_eq!(width_failures("nature", 183.0), 0);
    assert!(
        width_failures("nature", 104.0) > 0,
        "104 mm is not a Nature column width"
    );
}

#[test]
fn a_page_covering_border_rectangle_is_not_a_clipping_risk() {
    // ggplot2 and others draw a rectangle around the whole plot; half its stroke width always
    // lies outside the page, which used to raise a warning on every such figure.
    let stroke = |background: bool| {
        json!([{
            "id": "s0",
            "local_width": 1.0,
            "effective_width": 1.0,
            "bounds": { "left": -0.2, "top": -0.2, "right": 89.2, "bottom": 60.2 },
            "placement": { "kind": "clipping_risk", "artboard_index": 0 },
            "is_background_rect": background,
        }])
    };
    let catalog = ProfileCatalog::builtin().expect("builtin");
    let profile = catalog.resolve("nature", None).expect("nature");
    let clipping = |strokes| {
        check_compliance(&model(89.0, 60.0, strokes), &profile, &opts())
            .findings
            .iter()
            .filter(|f| f.rule_id == RuleId::ArtboardClippingRisk)
            .count()
    };
    assert_eq!(clipping(stroke(true)), 0);
    assert_eq!(
        clipping(stroke(false)),
        1,
        "a real stroke crossing the edge is still reported"
    );
}
