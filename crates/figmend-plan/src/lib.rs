#![deny(clippy::print_stdout)]

//! Backend-neutral compliance fix planner (`build_fix_plan` + deterministic `inverse_ops` for `undo`),
//! portable `.figmend-plan.json` file I/O & Rust $\epsilon$-tolerant [`figmend_model::Locator`] resolver,
//! slot-calibrated Matplotlib (`.mplstyle`), `ggplot2`, and GraphPad Prism generators, and
//! semantic structural `.ai`/`.pdf` diffing (`diff_figures`).

pub mod diff;
pub mod plan_file;
pub mod planner;
pub mod styles;

pub use diff::{
    ArtboardDelta, FigureDiffReport, RasterDelta, StrokeDelta, TextDelta, diff_figures,
};
pub use plan_file::{
    FixPlanFile, PlanFileError, PlanResolveError, collect_model_locator_candidates,
    resolve_plan_ops_with_tolerances,
};
pub use planner::{
    FixPlan, PanelActionChoice, PanelFixPolicy, PanelPlanSummary, PlanOptions,
    PreflightRequirements, build_fix_plan,
};
pub use styles::{
    ReexportSpec, ReexportTool, generate_ggplot2_spec, generate_mplstyle, generate_prism_spec,
    write_style_file_atomic,
};

#[cfg(test)]
mod tests {
    use figmend_model::{
        Artboard, ArtboardRect, BackendOp, ColorMode, ColorSpec, ColorUsage, EffectivePt,
        FigureFingerprint, FigureModel, FontEncodingClass, FontWeight, LocalPt, ModelSource,
        OpTarget, Panel, Placement, Ppi, RasterClass, RasterItem, StrokeItem, TextRole, TextRun,
        Transform2D, compute_blake3_hex,
    };
    use figmend_rules::{CheckOptions, ProfileCatalog, check_compliance};
    use tempfile::tempdir;

    use super::*;

    fn sample_failing_model(with_ids: bool) -> FigureModel {
        FigureModel {
            artboards: vec![Artboard::new(
                0,
                "Fig 2",
                ArtboardRect::from_mm(0.0, 0.0, 96.0, 90.0),
            )],
            raster_effects_dpi: Some(Ppi::new(72.0)),
            texts: vec![
                TextRun {
                    id: with_ids.then(|| "fm_t1".to_owned()),
                    content: "10 mM".to_owned(),
                    font_family: "Symbol".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::AdobeSymbol,
                    notdef_count: 0,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(12.0),
                    effective_size: EffectivePt::new(3.0), // 2.3x growth -> Option A recommended!
                    transform: Transform2D::uniform_scale(0.25),
                    bounds: ArtboardRect::from_mm(12.0, 18.0, 26.0, 21.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::AxisTitle,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("a".to_owned()),
                    layer_path: vec!["Layer 1".to_owned()],
                    note: None,
                },
                TextRun {
                    id: with_ids.then(|| "fm_t2".to_owned()),
                    content: "-2.5".to_owned(),
                    font_family: "Arial".to_owned(),
                    postscript_name: None,
                    weight: FontWeight::Regular,
                    italic: false,
                    encoding_class: FontEncodingClass::Unicode,
                    notdef_count: 0,
                    font_embedded: Some(true),
                    is_type3_font: false,
                    is_outlined: false,
                    local_size: LocalPt::new(6.0),
                    effective_size: EffectivePt::new(6.0),
                    transform: Transform2D::IDENTITY,
                    bounds: ArtboardRect::from_mm(55.0, 30.0, 62.0, 33.0),
                    placement: Placement::OnArtboard(0),
                    role: TextRole::TickLabel,
                    line_id: None,
                    fill_color: None,
                    panel_id: Some("b".to_owned()),
                    layer_path: vec!["Layer 1".to_owned()],
                    note: None,
                },
            ],
            strokes: vec![StrokeItem {
                id: with_ids.then(|| "fm_s1".to_owned()),
                local_width: LocalPt::new(0.15),
                effective_width: EffectivePt::new(0.15),
                transform: Transform2D::IDENTITY,
                bounds: ArtboardRect::from_mm(52.0, 40.0, 82.0, 40.0),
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
                panel_id: Some("b".to_owned()),
                layer_path: vec!["Layer 1".to_owned()],
                note: None,
            }],
            rasters: Vec::new(),
            colors: vec![
                ColorUsage {
                    color: ColorSpec::Rgb {
                        r: 220,
                        g: 20,
                        b: 20,
                    },
                    color_mode: ColorMode::Rgb,
                    icc_profile: None,
                    usage_count: 2,
                    artboard_index: Some(0),
                    panel_id: Some("b".to_owned()),
                    used_in_strokes: true,
                    used_in_fills: false,
                },
                ColorUsage {
                    color: ColorSpec::Rgb { r: 0, g: 165, b: 0 },
                    color_mode: ColorMode::Rgb,
                    icc_profile: None,
                    usage_count: 2,
                    artboard_index: Some(0),
                    panel_id: Some("b".to_owned()),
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
                    bounds: ArtboardRect::from_mm(5.0, 5.0, 45.0, 55.0),
                    inner_axes_bounds: None,
                    transform: Transform2D::uniform_scale(0.25),
                    provenance: None,
                    annotation_ids: Vec::new(),
                    recorded_fixes: Vec::new(),
                },
                Panel {
                    id: "b".to_owned(),
                    label: None,
                    artboard_index: 0,
                    bounds: ArtboardRect::from_mm(50.0, 5.0, 90.0, 55.0),
                    inner_axes_bounds: None,
                    transform: Transform2D::IDENTITY,
                    provenance: None,
                    annotation_ids: Vec::new(),
                    recorded_fixes: Vec::new(),
                },
            ],
            fingerprint: FigureFingerprint::from_file_bytes(b"fig2_v1", 1, 3),
            source: ModelSource::VectorCraft,
        }
    }

    #[test]
    fn planner_builds_ops_inverse_undo_and_panel_recommendations() {
        let catalog = ProfileCatalog::builtin().expect("builtin");
        let mut nature = catalog.resolve("nature", None).expect("nature");
        // Nature's guide asks for Symbol for Greek, so the built-in profile allows it. This
        // test is about converting legacy Symbol text, so it uses a stricter font list.
        nature.fonts.allowed.retain(|f| f != "Symbol");
        let model = sample_failing_model(true);
        let report = check_compliance(&model, &nature, &CheckOptions::default());

        let plan = build_fix_plan(&model, &report, &nature, &PlanOptions::default());
        assert_eq!(plan.panel_summaries.len(), 2);
        assert_eq!(
            plan.panel_summaries[0].recommended,
            PanelActionChoice::OptionAReexport
        );
        assert_eq!(
            plan.panel_summaries[1].recommended,
            PanelActionChoice::OptionBNormalize
        );

        // Verify Symbol '10 mM' -> '10 μM' + Arial + clamped 5.0 pt size
        assert!(plan.ops.iter().any(|op| matches!(
            op,
            BackendOp::SetFonts {
                font_family,
                size: Some(sz),
                transcoded_text: Some(txt),
                ..
            } if font_family == "Arial" && (sz.value() - 5.0).abs() < 1e-9 && txt == "10 μM"
        )));

        // Verify minus sign '-2.5' -> '−2.5', 72->600 ppi, 96->89 mm resize, stroke >=0.25, panel labels, CVD remap
        assert!(plan.ops.iter().any(|op| matches!(
            op,
            BackendOp::FixMicroTypography { replacement_text, .. } if replacement_text == "−2.5"
        )));
        assert!(plan.ops.iter().any(|op| matches!(
            op,
            BackendOp::SetRasterEffectsDpi { dpi } if (dpi.value() - 600.0).abs() < 1e-9
        )));
        assert!(plan.ops.iter().any(|op| matches!(
            op,
            BackendOp::ResizeToWidth { target_width, .. } if (target_width.value() - 89.0).abs() < 1e-9
        )));
        assert!(
            plan.ops
                .iter()
                .any(|op| matches!(op, BackendOp::AddPanelLabels { .. }))
        );
        assert!(
            !plan
                .ops
                .iter()
                .any(|op| matches!(op, BackendOp::RemapColors { .. })),
            "colour remapping must be opt-in"
        );
        let remap_plan = build_fix_plan(
            &model,
            &report,
            &nature,
            &PlanOptions {
                remap_cvd_vectors: true,
                ..PlanOptions::default()
            },
        );
        assert!(
            remap_plan
                .ops
                .iter()
                .any(|op| matches!(op, BackendOp::RemapColors { .. }))
        );

        // Inverse undo ops restore 72 ppi, 96 mm width, and original '10 mM' Symbol text
        assert!(plan.inverse_ops.iter().any(|op| matches!(
            op,
            BackendOp::SetFonts {
                font_family,
                transcoded_text: Some(txt),
                ..
            } if font_family == "Symbol" && txt == "10 mM"
        )));
    }

    #[test]
    fn headless_fix_plan_file_resolves_locators_and_aborts_on_ambiguity() {
        let catalog = ProfileCatalog::builtin().expect("builtin");
        let nature = catalog.resolve("nature", None).expect("nature");
        let headless_model = sample_failing_model(false); // Untagged headless VectorCraft read
        let report = check_compliance(&headless_model, &nature, &CheckOptions::default());
        let plan = build_fix_plan(&headless_model, &report, &nature, &PlanOptions::default());

        let dir = tempdir().expect("tempdir");
        let plan_path = dir.path().join("Fig2.figmend-plan.json");
        let plan_file = FixPlanFile::from_fix_plan("Fig2.ai", "abc123", &plan);
        plan_file.save_atomic(&plan_path).expect("atomic save");

        let reloaded = FixPlanFile::load_from_file(&plan_path).expect("reload");
        assert_eq!(reloaded, plan_file);

        // Simulate Illustrator dump with slight ES3 float rounding (< 0.05 mm) and assigned IDs
        let mut live_ai_model = sample_failing_model(true);
        live_ai_model.texts[0].bounds.left.0 += 0.015;
        live_ai_model.texts[0].content = "10 mM".to_owned();

        let resolved_ops = reloaded
            .resolve_against_live_model(&live_ai_model)
            .expect("resolve locators cleanly");
        assert!(resolved_ops.iter().any(|op| matches!(
            op,
            BackendOp::SetFonts { target: OpTarget::Id(id), .. } if id == "fm_t1"
        )));

        // Duplicate twin item within 0.10 mm triggers AmbiguousTarget with zero mutations
        let mut ambiguous_model = live_ai_model.clone();
        let mut twin = ambiguous_model.texts[0].clone();
        twin.id = Some("fm_t1_twin".to_owned());
        twin.bounds.left.0 += 0.08;
        ambiguous_model.texts.push(twin);
        let err = reloaded
            .resolve_against_live_model(&ambiguous_model)
            .expect_err("must abort on ambiguous locator");
        assert!(matches!(err, PlanResolveError::AmbiguousTarget { .. }));
    }

    #[test]
    fn mplstyle_ggplot2_and_prism_generators_match_slot_and_profile() {
        let catalog = ProfileCatalog::builtin().expect("builtin");
        let nature = catalog.resolve("nature", None).expect("nature");
        let slot = ArtboardRect::from_xywh_mm(5.0, 10.0, 50.8, 38.1); // Exactly 2.0 in x 1.5 in

        let mpl = generate_mplstyle("b", slot, &nature);
        assert!(mpl.style_content.contains("figure.figsize: 2.0000, 1.5000"));
        assert!(mpl.style_content.contains("pdf.fonttype: 42"));
        assert!(mpl.style_content.contains("svg.fonttype: none"));
        assert!(mpl.style_content.contains("axes.unicode_minus: True"));
        assert!(mpl.style_content.contains("Arial"));

        let gg = generate_ggplot2_spec("b", slot, &nature, "panels/fig2b.pdf");
        assert!(gg.style_content.contains("theme_figmend <- function()"));
        assert!(gg.style_content.contains("width = 50.80, height = 38.10"));
        assert!(gg.style_content.contains("device = cairo_pdf"));

        let prism = generate_prism_spec("b", slot, &nature);
        assert!(
            prism
                .style_content
                .contains("50.80 mm wide x 38.10 mm high")
        );
    }

    #[test]
    fn semantic_figure_diff_detects_font_ppi_and_pixel_tampering() {
        let mut v2 = sample_failing_model(true);
        v2.rasters.push(RasterItem {
            id: Some("blot_d".to_owned()),
            width_px: 700,
            height_px: 500,
            blake3_hex: compute_blake3_hex(b"pristine_blot_pixels"),
            effective_ppi: Ppi::new(350.0),
            class: RasterClass::DataImage,
            class_confirmed: true,
            color_mode: ColorMode::Grayscale,
            icc_profile_name: None,
            is_embedded: true,
            source_path: None,
            transform: Transform2D::IDENTITY,
            bounds: ArtboardRect::from_mm(55.0, 10.0, 80.0, 30.0),
            placement: Placement::OnArtboard(0),
            panel_id: Some("b".to_owned()),
            layer_path: Vec::new(),
            note: None,
        });

        let mut v3 = v2.clone();
        v3.texts[1].effective_size = EffectivePt::new(5.0);
        v3.rasters[0].effective_ppi = Ppi::new(180.0);
        v3.rasters[0].blake3_hex = compute_blake3_hex(b"altered_contrast_pixels");

        let diff = diff_figures(&v2, &v3);
        assert!(!diff.identical);
        assert!(diff.any_data_image_pixels_modified);
        assert_eq!(diff.texts.len(), 1);
        assert_eq!(diff.rasters.len(), 1);
        let md = diff.to_markdown();
        assert!(md.contains("WARNING"));
        assert!(md.contains("350 -> 180"));
    }
}
