#![deny(clippy::print_stdout)]

//! Declarative journal profile parser (`serde-saphyr` + `schemars`) and scientific figure
//! compliance engine (`check_compliance`, Machado 2009 + `palette` CIEDE2000 CVD analysis,
//! scientific micro-typography, `Symbol` corruption guards, and metric-based overlap prediction).

pub mod cvd;
pub mod engine;
pub mod microtypo;
pub mod profile;

pub use cvd::{
    CvdKind, CvdPairViolation, OKABE_ITO_SRGB8, PAUL_TOL_BRIGHT_SRGB8, VisionSimulation,
    check_categorical_palette_cvd, hex_color, is_chromatic_series_color, pairwise_cvd_ciede2000,
    simulate_cvd_lab, simulate_srgb8, srgb8_to_lab, suggest_okabe_ito_remap,
};
pub use engine::{
    ArtboardScope, CheckOptions, ComplianceReport, DIMENSION_TOLERANCE_MM, Finding, Fixability,
    RuleId, Severity, StyleSummary, canonical_font_family_name, check_compliance,
    model_at_print_scale, print_scale_for_artboard, profile_value_for_rule, style_inconsistencies,
};
pub use microtypo::{
    ParsedPanelLabel, panel_label_matches_spec, parse_panel_label_token,
    rewrite_scientific_minus_signs,
};
pub use profile::{
    ColumnSpec, GrayFillLimits, PROFILE_STALENESS_DAYS, PanelLabelCase, PanelLabelWeight,
    ProfileCatalog, ProfileColorMode, ProfileError, ProfileSummary, ProfileValue, RawColorSpec,
    RawFontSizeRange, RawFontsSpec, RawFormatsSpec, RawLinesSpec, RawMinDpiSpec, RawPanelLabelSpec,
    RawProfile, RawProfileOverrides, RawRasterSpec, RawWidthsMm, ResolvedColorSpec,
    ResolvedFontsSpec, ResolvedFormatsSpec, ResolvedPanelLabelSpec, ResolvedProfile,
    ResolvedRasterSpec, ResolvedWidths, RuleToggle, ValueNote, ValueSource,
    generate_profile_json_schema,
};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use figmend_model::{
        Artboard, ArtboardMm, ArtboardRect, ColorMode, ColorSpec, ColorUsage, EffectivePt,
        FigureFingerprint, FigureModel, FontEncodingClass, FontWeight, LocalPt, ModelSource, Panel,
        Placement, Ppi, RasterClass, RasterItem, StrokeItem, TextRole, TextRun, Transform2D,
        compute_blake3_hex,
    };

    use super::*;

    fn workspace_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/")
            .parent()
            .expect("workspace root")
            .to_path_buf()
    }

    #[test]
    fn all_ten_profiles_and_all_variants_resolve_and_match_schema() {
        let root = workspace_root();
        let disk_catalog =
            ProfileCatalog::from_directory(&root.join("profiles")).expect("load profiles/*.yaml");
        let builtin_catalog = ProfileCatalog::builtin().expect("load builtin profiles");

        let ids: Vec<_> = disk_catalog.ids().collect();
        assert_eq!(ids.len(), 8);
        assert_eq!(builtin_catalog.ids().count(), 8);

        let mut total_variants_checked = 0_usize;
        for id in ids {
            let base = disk_catalog
                .resolve(id, Some("main"))
                .expect("resolve main variant");
            assert!(base.fonts.min_size_pt <= base.fonts.max_size_pt);
            // A profile either carries the date it was checked against its publisher, or says
            // it has not been checked.
            if matches!(id, "nature" | "elsevier" | "jci") {
                assert_eq!(base.last_verified, "2026-11-23");
                assert!(base.staleness_warning("2026-11-23").is_none());
            } else if matches!(id, "science" | "cell_press") {
                assert_eq!(base.last_verified, "2026-11-24");
                assert!(base.staleness_warning("2026-11-24").is_none());
            } else {
                assert_eq!(base.last_verified, "unverified");
                assert!(
                    base.staleness_warning("2026-11-23")
                        .is_some_and(|w| w.contains("has not been verified"))
                );
            }
            // A dated profile is quiet within a year and warns after it.
            let mut dated = base.clone();
            dated.last_verified = "2026-11-22".to_owned();
            assert!(dated.staleness_warning("2026-11-22").is_none());
            assert!(dated.staleness_warning("2028-01-15").is_some());

            for v in &base.available_variants {
                if v != "main" {
                    let resolved_v = disk_catalog
                        .resolve(id, Some(v))
                        .expect("resolve named variant");
                    assert_eq!(resolved_v.active_variant, *v);
                    total_variants_checked += 1;
                }
            }
        }
        // One real extra variant per journal (none for JCI and Cancer Research, two for the
        // `custom` template); the
        // `extended_data` variants that only Nature has were removed from the others.
        assert_eq!(total_variants_checked, 7);

        // Verify `custom` inherits `widths_mm` (89 / 120 / 183) from `nature` while overriding `max_height_mm` (235)
        let custom = disk_catalog.resolve("custom", None).expect("custom");
        assert_eq!(custom.widths_mm.single, ArtboardMm::new(89.0));
        assert_eq!(custom.max_height_mm, ArtboardMm::new(235.0));
        assert_eq!(custom.color.min_cvd_delta_e, 6.0);

        // Snapshot test verifying `schemas/profile.schema.json` never drifts from `RawProfile`
        let schema_path = root.join("schemas").join("profile.schema.json");
        let on_disk =
            std::fs::read_to_string(&schema_path).expect("read schemas/profile.schema.json");
        // Line endings are not part of the schema: a Windows checkout may hold the file with
        // CRLF, which made this fail in a fresh clone.
        assert_eq!(
            on_disk.replace("\r\n", "\n"),
            generate_profile_json_schema()
        );
    }

    #[test]
    fn detects_inheritance_cycles() {
        let mut catalog = ProfileCatalog::default();
        catalog.insert_raw(
            RawProfile::from_yaml_str("id: a\nname: A\nextends: b\n", "a").expect("parse a"),
        );
        catalog.insert_raw(
            RawProfile::from_yaml_str("id: b\nname: B\nextends: a\n", "b").expect("parse b"),
        );
        let err = catalog.resolve("a", None).expect_err("must reject cycle");
        assert!(matches!(err, ProfileError::InheritanceCycle(_)));
    }

    #[test]
    fn micro_typography_rewrites_numeric_minus_but_keeps_gene_hyphens() {
        let (s1, n1) = rewrite_scientific_minus_signs("IL-6 and SARS-CoV-2 wild-type (2026-11-22)");
        assert_eq!(n1, 0);
        assert_eq!(s1, "IL-6 and SARS-CoV-2 wild-type (2026-11-22)");

        let (s2, n2) =
            rewrite_scientific_minus_signs("ΔG = -4.2 kcal/mol, p = 1.5e-6, 10^-3, range (-5, 5)");
        assert_eq!(n2, 4);
        assert_eq!(s2, "ΔG = −4.2 kcal/mol, p = 1.5e−6, 10^−3, range (−5, 5)");
    }

    #[test]
    fn machado_cvd_ciede2000_flags_red_green_and_passes_okabe_ito() {
        let red_green = [
            ColorSpec::Rgb {
                r: 220,
                g: 20,
                b: 20,
            },
            ColorSpec::Rgb { r: 0, g: 165, b: 0 },
        ];
        let violations = check_categorical_palette_cvd(&red_green, 5.0);
        assert_eq!(violations.len(), 1);
        assert!(violations[0].worst_delta_e() < 5.0);

        let remap = suggest_okabe_ito_remap(&red_green, 5.0);
        assert!(!remap.is_empty());
        let remapped_colors: Vec<ColorSpec> = remap.iter().map(|(_, to)| *to).collect();
        assert!(check_categorical_palette_cvd(&remapped_colors, 5.0).is_empty());
    }

    #[test]
    fn compliance_engine_catches_comprehensive_scientific_figure_issues() {
        let catalog = ProfileCatalog::builtin().expect("builtin");
        let mut nature = catalog.resolve("nature", Some("main")).expect("nature");
        // Nature's guide asks for Symbol for Greek, so the built-in profile allows it. The
        // legacy-Symbol rule is exercised here with a stricter font list.
        nature.fonts.allowed.retain(|f| f != "Symbol");

        let model = FigureModel {
            artboards: vec![Artboard::new(
                0,
                "Fig 2",
                ArtboardRect::from_mm(0.0, 0.0, 95.0, 100.0), // Wrong width (95 != 89 mm)
            )],
            raster_effects_dpi: Some(Ppi::new(72.0)), // 72 ppi trap!
            texts: vec![
                // 1. Legacy Symbol '10 mM' scaled down to 3.5 pt
                TextRun {
                    id: Some("txt_sym".to_owned()),
                    content: "10 mM".to_owned(),
                    font_family: "Symbol".to_owned(),
                    postscript_name: Some("SymbolMT".to_owned()),
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::AdobeSymbol,
                    notdef_count: 0,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(14.0),
                    effective_size: EffectivePt::new(3.5),
                    transform: Transform2D::uniform_scale(0.25),
                    bounds: ArtboardRect::from_mm(10.0, 20.0, 22.0, 23.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::AxisTitle,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("a".to_owned()),
                    layer_path: Vec::new(),
                    note: None,
                },
                // 2. ASCII minus sign on tick label + Type 3 font
                TextRun {
                    id: Some("txt_tick".to_owned()),
                    content: "-5".to_owned(),
                    font_family: "Arial".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::Unicode,
                    notdef_count: 0,
                    font_embedded: Some(false),
                    is_type3_font: true,
                    is_outlined: false,
                    local_size: LocalPt::new(6.0),
                    effective_size: EffectivePt::new(6.0),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(8.0, 40.0, 12.0, 43.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::TickLabel,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("a".to_owned()),
                    layer_path: Vec::new(),
                    note: None,
                },
                // 3. Scratch text on pasteboard (must be ignored!)
                TextRun {
                    id: Some("txt_scratch".to_owned()),
                    content: "Scratch".to_owned(),
                    font_family: "Comic Sans MS".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::Unicode,
                    notdef_count: 2,
                    font_embedded: Some(false),
                    is_type3_font: true,
                    is_outlined: true,
                    local_size: LocalPt::new(2.0),
                    effective_size: EffectivePt::new(2.0),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(-80.0, 10.0, -20.0, 20.0),
                    placement: Placement::Pasteboard,
                    role: TextRole::Body,
                    line_id: None,
                    fill_color: None,
                    panel_id: None,
                    layer_path: Vec::new(),
                    note: None,
                },
            ],
            strokes: vec![StrokeItem {
                id: Some("str_thin".to_owned()),
                local_width: LocalPt::new(0.5),
                effective_width: EffectivePt::new(0.12), // < 0.25 pt
                transform: Transform2D::uniform_scale(0.24),
                bounds: ArtboardRect::from_mm(10.0, 50.0, 40.0, 50.0),
                placement: Placement::OnArtboard(0),
                stroke_color: Some(ColorSpec::Rgb {
                    r: 220,
                    g: 20,
                    b: 20,
                }),
                fill_color: None,
                anchor_count: 2,
                subpath_count: 1,
                is_clipping_mask: false,
                is_background_rect: false,
                panel_id: Some("a".to_owned()),
                layer_path: Vec::new(),
                note: None,
            }],
            rasters: vec![RasterItem {
                id: Some("ras_blot".to_owned()),
                width_px: 150,
                height_px: 150,
                blake3_hex: compute_blake3_hex(&[1, 2, 3, 4]),
                effective_ppi: Ppi::new(150.0), // < 300 ppi for DataImage
                class: RasterClass::DataImage,
                class_confirmed: true,
                color_mode: ColorMode::Grayscale,
                icc_profile_name: None,
                is_embedded: true,
                source_path: None,
                transform: Transform2D::IDENTITY,
                bounds: ArtboardRect::from_mm(50.0, 10.0, 75.4, 35.4),
                placement: Placement::OnArtboard(0),
                panel_id: Some("b".to_owned()),
                layer_path: Vec::new(),
                note: None,
            }],
            colors: vec![
                ColorUsage {
                    color: ColorSpec::Rgb {
                        r: 220,
                        g: 20,
                        b: 20,
                    },
                    color_mode: ColorMode::Rgb,
                    icc_profile: None,
                    usage_count: 3,
                    artboard_index: Some(0),
                    panel_id: Some("a".to_owned()),
                    used_in_strokes: true,
                    used_in_fills: false,
                },
                ColorUsage {
                    color: ColorSpec::Rgb { r: 0, g: 165, b: 0 },
                    color_mode: ColorMode::Rgb,
                    icc_profile: None,
                    usage_count: 3,
                    artboard_index: Some(0),
                    panel_id: Some("a".to_owned()),
                    used_in_strokes: true,
                    used_in_fills: false,
                },
            ],
            document_color_mode: ColorMode::Rgb,
            icc_profile_name: None,
            panels: vec![
                Panel {
                    id: "a".to_owned(),
                    label: None,
                    artboard_index: 0,
                    bounds: ArtboardRect::from_mm(5.0, 5.0, 45.0, 60.0),
                    inner_axes_bounds: None,
                    transform: Transform2D::scale(0.25, 0.30), // Anisotropic!
                    provenance: None,
                    annotation_ids: Vec::new(),
                    recorded_fixes: Vec::new(),
                },
                Panel {
                    id: "b".to_owned(),
                    label: None,
                    artboard_index: 0,
                    bounds: ArtboardRect::from_mm(48.0, 5.0, 88.0, 60.0),
                    inner_axes_bounds: None,
                    transform: Transform2D::IDENTITY,
                    provenance: None,
                    annotation_ids: Vec::new(),
                    recorded_fixes: Vec::new(),
                },
            ],
            fingerprint: FigureFingerprint::default(),
            source: ModelSource::Synthetic,
        };

        let report = check_compliance(&model, &nature, &CheckOptions::default());
        assert!(!report.passed);
        assert_eq!(report.ignored_pasteboard_items, 1);

        // Verify sequential 1..=N badge numbering and zero pasteboard leakage
        for (i, f) in report.findings.iter().enumerate() {
            assert_eq!(f.number, i + 1);
            assert_ne!(f.target_id.as_deref(), Some("txt_scratch"));
        }

        let rules_hit: Vec<RuleId> = report.findings.iter().map(|f| f.rule_id).collect();
        assert!(rules_hit.contains(&RuleId::RasterEffectsDpiTooLow));
        assert!(rules_hit.contains(&RuleId::ArtboardWidth));
        assert!(rules_hit.contains(&RuleId::LegacySymbolEncoding));
        assert!(rules_hit.contains(&RuleId::FontSizeOutOfRange));
        assert!(rules_hit.contains(&RuleId::Type3FontDetected));
        assert!(rules_hit.contains(&RuleId::FontsNotEmbedded));
        assert!(rules_hit.contains(&RuleId::AsciiMinusSign));
        assert!(rules_hit.contains(&RuleId::StrokeTooThin));
        assert!(rules_hit.contains(&RuleId::RasterDpiTooLow));
        assert!(rules_hit.contains(&RuleId::AnisotropicPanelScale));
        assert!(rules_hit.contains(&RuleId::PanelLabelSequence));
        assert!(rules_hit.contains(&RuleId::ColorblindUnsafePalette));
    }

    #[test]
    fn catches_overlap_cross_panel_spread_latex_notdef_and_clipping_risk() {
        let catalog = ProfileCatalog::builtin().expect("builtin");
        let nature = catalog.resolve("nature", Some("main")).expect("nature");

        let model = FigureModel {
            artboards: vec![Artboard::new(
                0,
                "Fig 3",
                ArtboardRect::from_mm(0.0, 0.0, 89.0, 100.0),
            )],
            raster_effects_dpi: Some(Ppi::new(600.0)),
            texts: vec![
                // Two tightly packed 2.5 pt labels in panel a that collide when grown to 5.0 pt
                TextRun {
                    id: Some("ov_1".to_owned()),
                    content: "Control Group".to_owned(),
                    font_family: "Arial".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::Unicode,
                    notdef_count: 0,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(2.5),
                    effective_size: EffectivePt::new(2.5),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(10.0, 20.0, 14.0, 22.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::TickLabel,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("a".to_owned()),
                    layer_path: Vec::new(),
                    note: None,
                },
                TextRun {
                    id: Some("ov_2".to_owned()),
                    content: "Treatment".to_owned(),
                    font_family: "Arial".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::Unicode,
                    notdef_count: 0,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(2.5),
                    effective_size: EffectivePt::new(2.5),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(15.0, 20.0, 19.0, 22.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::TickLabel,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("a".to_owned()),
                    layer_path: Vec::new(),
                    note: None,
                },
                // Panel b tick at 7.0 pt (spread = 7.0 - 2.5 = 4.5 pt > 1.0 pt!) + .notdef tofu
                TextRun {
                    id: Some("tick_b".to_owned()),
                    content: "100".to_owned(),
                    font_family: "Arial".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::Unicode,
                    notdef_count: 1,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(7.0),
                    effective_size: EffectivePt::new(7.0),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(55.0, 20.0, 62.0, 23.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::TickLabel,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("b".to_owned()),
                    layer_path: Vec::new(),
                    note: None,
                },
                // LaTeX math span + clipping risk
                TextRun {
                    id: Some("latex_1".to_owned()),
                    content: "x".to_owned(),
                    font_family: "CMMI10".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: true,
                    encoding_class: FontEncodingClass::LatexMath,
                    notdef_count: 0,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(6.0),
                    effective_size: EffectivePt::new(6.0),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(86.0, 40.0, 91.0, 43.0),
                    placement: Placement::ClippingRisk(0),
                    role: TextRole::Annotation,
                    line_id: None,
                    fill_color: None,
                    panel_id: None,
                    layer_path: Vec::new(),
                    note: None,
                },
            ],
            strokes: Vec::new(),
            rasters: Vec::new(),
            colors: Vec::new(),
            document_color_mode: ColorMode::Rgb,
            icc_profile_name: None,
            panels: Vec::new(),
            fingerprint: FigureFingerprint::default(),
            source: ModelSource::Synthetic,
        };

        let report = check_compliance(&model, &nature, &CheckOptions::default());
        let rules_hit: Vec<RuleId> = report.findings.iter().map(|f| f.rule_id).collect();
        assert!(rules_hit.contains(&RuleId::PredictedTextOverlap));
        assert!(rules_hit.contains(&RuleId::CrossPanelInconsistency));
        assert!(rules_hit.contains(&RuleId::MissingGlyphNotdef));
        assert!(rules_hit.contains(&RuleId::LatexMathFontWarning));
        assert!(rules_hit.contains(&RuleId::ArtboardClippingRisk));
    }
}
