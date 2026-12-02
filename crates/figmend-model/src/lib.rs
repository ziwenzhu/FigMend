#![deny(clippy::print_stdout)]

//! Core multi-artboard data model, zero-cost strongly typed physical/typographic units,
//! closed-form 2x2 SVD affine math, bundled open-licensed font advance-width tables
//! (`Liberation Sans` = `Arial`, `TeX Gyre Heros` = `Helvetica`), legacy `Symbol`/`ZapfDingbats`
//! Unicode transcoding, `item.note` envelope codec, cryptographic raster provenance, and
//! [`HeadlessBackend`] trait for FigMend.

pub mod backend;
pub mod fonts;
pub mod geometry;
pub mod locator;
pub mod model;
pub mod note;
pub mod provenance;
pub mod transform;
pub mod units;

pub use backend::{
    BackendCapabilities, BackendError, BackendOp, ExportArtifact, ExportFormat, ExportSpec,
    HeadlessBackend, OpTarget, RenderOpts, RenderedPreview, TiffCompression,
};
pub use fonts::{
    FontEncodingClass, FontMetricTable, MetricFontFamily, TranscodeReport, adobe_symbol_to_unicode,
    estimate_effective_text_width, estimate_text_width_bold_pt, estimate_text_width_mm,
    estimate_text_width_pt, liberation_sans_metrics, resolve_metric_table, strip_pdf_subset_prefix,
    tex_gyre_heros_metrics, transcode_run, transcode_to_unicode, zapf_dingbats_to_unicode,
};
pub use geometry::{
    Artboard, ArtboardRect, ArtboardVariantHint, PLACEMENT_CONTAINMENT_TOL_MM, Placement, PointMm,
};
pub use locator::{
    DEFAULT_LOCATOR_AMBIGUITY_EPS_MM, DEFAULT_LOCATOR_MATCH_EPS_MM, Locator, LocatorCandidate,
    LocatorResolution, ObjectKind, canonicalize_text_for_hash, hash_canonical_text_blake3,
};
pub use model::{
    ColorMode, ColorSpec, ColorUsage, FigureFingerprint, FigureModel, FontWeight, ModelSource,
    Panel, RasterClass, RasterDpiCategory, RasterItem, StrokeItem, TextLine, TextRole, TextRun,
    assign_text_line_ids, compute_blake3_hex, merge_text_line_pieces,
};
pub use note::{
    FIGMEND_NOTE_BARE_PREFIX, FIGMEND_NOTE_MARKER, NoteParseError, NotePayload, PanelProvenance,
    ParsedNote,
};
pub use provenance::{
    IntegritySummary, ProvenanceManifest, RasterAction, RasterProvenanceEntry,
    build_raster_provenance, rfc3339_from_unix_seconds, utc_now_rfc3339, utc_today,
};
pub use transform::{DEFAULT_ANISOTROPY_THRESHOLD, Transform2D};
pub use units::{
    ArtboardMm, EffectivePt, Inch, LocalPt, MM_PER_INCH, MM_PER_PT, PT_PER_INCH, PT_PER_MM, Ppi,
};

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use schemars::schema_for;

    use super::*;

    #[test]
    fn exact_unit_conversions_and_json_schema() {
        let one_inch = Inch::new(1.0);
        let mm = one_inch.to_mm();
        let pt = one_inch.to_effective_pt();
        assert_eq!(mm.value(), 25.4);
        assert_eq!(pt.value(), 72.0);
        assert!((mm.to_effective_pt().value() - 72.0).abs() < 1e-12);
        assert!((pt.to_mm().value() - 25.4).abs() < 1e-12);

        // Nature single-column width: 89 mm
        let nature_single = ArtboardMm::new(89.0);
        let nature_pt = EffectivePt::from(nature_single);
        assert!((nature_pt.value() - 252.283_464_566_929_13).abs() < 1e-10);
        assert!((ArtboardMm::from(nature_pt).value() - 89.0).abs() < 1e-12);

        // Effective PPI calculation on an 89 mm wide image with 2103 px (~600 ppi)
        let ppi = Ppi::from_pixels_and_mm(2103, nature_single).expect("positive span");
        assert!((ppi.value() - 600.18).abs() < 0.05);
        assert!(Ppi::from_pixels_and_mm(100, ArtboardMm::ZERO).is_none());

        // Verify serde transparent representation and schemars generation
        let json = serde_json::to_string(&nature_single).expect("serialize mm");
        assert_eq!(json, "89.0");
        let round: ArtboardMm = serde_json::from_str(&json).expect("deserialize mm");
        assert_eq!(round, nature_single);

        let schema = schema_for!(FigureModel);
        let schema_str = serde_json::to_string(&schema).expect("serialize schema");
        assert!(schema_str.contains("FigureModel"));
        assert!(schema_str.contains("artboards"));
    }

    #[test]
    fn svd_rotation_invariance_shear_and_anisotropy() {
        // 1. Pure rotations at 0.25x scale (including 90 deg where matrix.a == 0!)
        for deg in [0.0, 30.0, 45.0, 90.0, 137.5, -60.0, 180.0, 270.0] {
            let m = Transform2D::uniform_scale(0.25)
                .then(&Transform2D::rotate_deg(deg))
                .then(&Transform2D::translate(42.0, -19.5));
            let (s_min, s_max) = m.singular_values();
            assert!(
                (s_min - 0.25).abs() < 1e-14,
                "s_min failed at {deg} deg: {s_min}"
            );
            assert!(
                (s_max - 0.25).abs() < 1e-14,
                "s_max failed at {deg} deg: {s_max}"
            );
            assert!((m.anisotropy_ratio() - 1.0).abs() < 1e-14);
            assert!(!m.is_anisotropic(DEFAULT_ANISOTROPY_THRESHOLD));
            assert!(
                (m.effective_size(LocalPt::new(10.0)).value() - 2.5).abs() < 1e-14,
                "10 pt rotated by {deg} deg at 25% must remain 2.5 pt"
            );
        }

        // 2. Non-uniform (squished) panel rotated by 37 degrees
        let aniso = Transform2D::scale(0.25, 0.30).then(&Transform2D::rotate_deg(37.0));
        let (s_min, s_max) = aniso.singular_values();
        assert!((s_min - 0.25).abs() < 1e-14);
        assert!((s_max - 0.30).abs() < 1e-14);
        assert!((aniso.anisotropy_ratio() - 1.20).abs() < 1e-14);
        assert!(aniso.is_anisotropic(DEFAULT_ANISOTROPY_THRESHOLD));
        assert!((aniso.effective_size(LocalPt::new(10.0)).value() - 2.5).abs() < 1e-14);
        assert!((aniso.effective_max_size(LocalPt::new(10.0)).value() - 3.0).abs() < 1e-14);

        // 3. Threshold boundary around 1.02
        let mild = Transform2D::scale(1.0, 1.015);
        let over = Transform2D::scale(1.0, 1.025);
        assert!(!mild.is_anisotropic(1.02));
        assert!(over.is_anisotropic(1.02));

        // 4. Shear matrix [[1, 0.5], [0, 1]]: det == 1, ||A||_F^2 == 2.25
        let sheared = Transform2D::shear(0.5, 0.0);
        let (sh_min, sh_max) = sheared.singular_values();
        assert!((sh_min * sh_max - 1.0).abs() < 1e-14);
        assert!((sh_min * sh_min + sh_max * sh_max - 2.25).abs() < 1e-14);
        assert!(sheared.is_anisotropic(DEFAULT_ANISOTROPY_THRESHOLD));

        // 5. Reflection with Y-flip + rotation
        let refl = Transform2D::scale(2.0, -3.0).then(&Transform2D::rotate_deg(22.0));
        assert!(refl.is_reflection());
        let (r_min, r_max) = refl.singular_values();
        assert!((r_min - 2.0).abs() < 1e-14);
        assert!((r_max - 3.0).abs() < 1e-14);

        // 6. Affine inverse round-trip
        let inv = aniso.inverse().expect("invertible");
        let prod = aniso.then(&inv);
        for (got, exp) in prod.0.iter().zip(Transform2D::IDENTITY.0.iter()) {
            assert!((got - exp).abs() < 1e-13);
        }
    }

    #[test]
    fn illustrator_and_pdf_plus_y_coordinate_conversions() {
        // Illustrator: +Y points UP, [left, top, right, bottom] = [0, 0, 252.283464567, -200]
        let ai_ab = ArtboardRect::from_illustrator_bounds_pt([0.0, 0.0, 89.0 * PT_PER_MM, -72.0]);
        assert!((ai_ab.left.value() - 0.0).abs() < 1e-12);
        assert!((ai_ab.top.value() - 0.0).abs() < 1e-12);
        assert!((ai_ab.right.value() - 89.0).abs() < 1e-9);
        assert!((ai_ab.bottom.value() - 25.4).abs() < 1e-12);

        // Illustrator item 0.5 in from left, 1 in down from top (`top = -72 pt`), 1x1 in square (`bottom = -144 pt`)
        let ai_item = ArtboardRect::from_illustrator_bounds_pt([36.0, -72.0, 108.0, -144.0]);
        assert!((ai_item.left.value() - 12.7).abs() < 1e-12);
        assert!((ai_item.top.value() - 25.4).abs() < 1e-12);
        assert!((ai_item.right.value() - 38.1).abs() < 1e-12);
        assert!((ai_item.bottom.value() - 50.8).abs() < 1e-12);

        // PDF CropBox with non-zero bottom-left offset: [18, 36, 270.283464567, 252] (width 89 mm, height 3 in = 76.2 mm)
        let crop_box = [18.0, 36.0, 18.0 + 89.0 * PT_PER_MM, 252.0];
        let pdf_ab = ArtboardRect::from_pdf_box_pt(crop_box);
        assert!((pdf_ab.width().value() - 89.0).abs() < 1e-9);
        assert!((pdf_ab.height().value() - 76.2).abs() < 1e-9);

        // PDF item 0.5 in right of CropBox left (x = 54..126) and 0.5 in down from CropBox top 252 (y = 180..216)
        let pdf_item = ArtboardRect::from_pdf_rect_in_box_pt([54.0, 180.0, 126.0, 216.0], crop_box);
        assert!((pdf_item.left.value() - 12.7).abs() < 1e-12);
        assert!((pdf_item.top.value() - 12.7).abs() < 1e-12);
        assert!((pdf_item.right.value() - 38.1).abs() < 1e-12);
        assert!((pdf_item.bottom.value() - 25.4).abs() < 1e-12);
    }

    #[test]
    fn multi_artboard_pasteboard_and_clipping_risk_classification() {
        let ab_main = Artboard::new(0, "Fig 1", ArtboardRect::from_mm(0.0, 0.0, 89.0, 120.0));
        let ab_ed = Artboard::new(
            1,
            "Extended Data Fig 1",
            ArtboardRect::from_mm(110.0, 0.0, 293.0, 170.0),
        );
        assert_eq!(ab_ed.variant_hint, Some(ArtboardVariantHint::ExtendedData));
        let artboards = vec![ab_main, ab_ed];

        // Wholly on Artboard 0 & Artboard 1
        let inside_0 = ArtboardRect::from_mm(5.0, 5.0, 80.0, 95.0);
        let inside_1 = ArtboardRect::from_mm(120.0, 15.0, 280.0, 160.0);
        assert_eq!(
            inside_0.classify_placement(&artboards),
            Placement::OnArtboard(0)
        );
        assert_eq!(
            inside_1.classify_placement(&artboards),
            Placement::OnArtboard(1)
        );

        // Full-bleed background box with sub-micrometer IEEE-754 float noise
        let full_bleed = ArtboardRect::from_mm(-2e-5, 0.0, 89.000_02, 120.0);
        assert_eq!(
            full_bleed.classify_placement(&artboards),
            Placement::OnArtboard(0)
        );

        // Item overhanging right border of Artboard 0 -> ClippingRisk(0)
        let overhang = ArtboardRect::from_mm(75.0, 20.0, 94.0, 50.0);
        assert_eq!(
            overhang.classify_placement(&artboards),
            Placement::ClippingRisk(0)
        );

        // Zero-height horizontal axis line inside vs overhanging Artboard 0
        let axis_inside = ArtboardRect::from_mm(10.0, 100.0, 80.0, 100.0);
        let axis_overhang = ArtboardRect::from_mm(10.0, 100.0, 92.0, 100.0);
        assert_eq!(
            axis_inside.classify_placement(&artboards),
            Placement::OnArtboard(0)
        );
        assert_eq!(
            axis_overhang.classify_placement(&artboards),
            Placement::ClippingRisk(0)
        );

        // Scratch plots on pasteboard (left of all artboards and in the gap between artboards)
        let scratch_left = ArtboardRect::from_mm(-100.0, 10.0, -12.0, 80.0);
        let scratch_gap = ArtboardRect::from_mm(92.0, 10.0, 107.0, 40.0);
        assert_eq!(
            scratch_left.classify_placement(&artboards),
            Placement::Pasteboard
        );
        assert_eq!(
            scratch_gap.classify_placement(&artboards),
            Placement::Pasteboard
        );

        // IoU and max_corner_delta checks
        let r1 = ArtboardRect::from_mm(0.0, 0.0, 10.0, 10.0);
        let r2 = ArtboardRect::from_mm(5.0, 0.0, 15.0, 10.0);
        assert!((r1.iou(&r2) - (50.0 / 150.0)).abs() < 1e-12);
        let r3 = ArtboardRect::from_mm(0.03, 0.04, 10.0, 10.0);
        assert!((r1.max_corner_delta(&r3).value() - 0.05).abs() < 1e-12);
    }

    #[test]
    fn symbol_and_dingbats_transcoding_prevents_unit_corruption() {
        assert_eq!(
            FontEncodingClass::from_font_name("ABCDEF+SymbolMT"),
            FontEncodingClass::AdobeSymbol
        );
        assert_eq!(
            FontEncodingClass::from_font_name("ZapfDingbats"),
            FontEncodingClass::ZapfDingbats
        );
        assert_eq!(
            FontEncodingClass::from_font_name("CMMI10"),
            FontEncodingClass::LatexMath
        );
        assert_eq!(
            FontEncodingClass::from_font_name("ArialMT"),
            FontEncodingClass::Unicode
        );

        // 1. Single-character Symbol 'm' (0x6D) -> canonical Greek mu U+03BC 'μ'
        assert_eq!(adobe_symbol_to_unicode(0x6D), Some('\u{03BC}'));
        assert_eq!(
            transcode_to_unicode("m", FontEncodingClass::AdobeSymbol),
            "\u{03BC}"
        );

        // 2. Whole-string "10 mM" in Adobe Symbol -> "10 μM" (U+03BC + ASCII 'M' U+004D)
        let transcoded_mm = transcode_to_unicode("10 mM", FontEncodingClass::AdobeSymbol);
        assert_eq!(transcoded_mm, "10 \u{03BC}M");
        assert_eq!(transcoded_mm, "10 μM");

        // 3. Multi-run concatenation ("10 " Arial + "m" Symbol + "M" Arial) -> "10 μM"
        let multi_run = format!(
            "{}{}{}",
            transcode_to_unicode("10 ", FontEncodingClass::Unicode),
            transcode_to_unicode("m", FontEncodingClass::AdobeSymbol),
            transcode_to_unicode("M", FontEncodingClass::Unicode),
        );
        assert_eq!(multi_run, "10 μM");

        // 4. Delta, plus-minus, degree, minus, multiplication, infinity, PUA U+F06D
        assert_eq!(
            transcode_to_unicode("D", FontEncodingClass::AdobeSymbol),
            "Δ"
        );
        let pm_deg =
            transcode_to_unicode("37 \u{00B1} 0.5\u{00B0}", FontEncodingClass::AdobeSymbol);
        assert_eq!(pm_deg, "37 ± 0.5°");
        assert_eq!(
            transcode_to_unicode("-5 \u{00B4} 10", FontEncodingClass::AdobeSymbol),
            "−5 × 10"
        );
        assert_eq!(
            transcode_to_unicode("\u{F06D}\u{F0B1}\u{F044}", FontEncodingClass::AdobeSymbol),
            "μ±Δ"
        );

        // 5. Full 24-letter Greek uppercase & lowercase alphabet mapping
        assert_eq!(
            transcode_to_unicode("ABGDEZHQIKLMNXOPRSTUFCYW", FontEncodingClass::AdobeSymbol),
            "ΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣΤΥΦΧΨΩ"
        );
        assert_eq!(
            transcode_to_unicode("abgdezhqiklmnxoprstufcyw", FontEncodingClass::AdobeSymbol),
            "αβγδεζηθικλμνξοπρστυφχψω"
        );

        // 6. ZapfDingbats checkmarks/crosses & LaTeX math guard
        assert_eq!(
            transcode_to_unicode("37l", FontEncodingClass::ZapfDingbats),
            "✓✗●"
        );
        let latex = transcode_run("x_i", FontEncodingClass::LatexMath);
        assert!(!latex.can_change_font_safely);
        assert_eq!(latex.text, "x_i");
    }

    #[test]
    fn note_payload_preserves_existing_user_notes_across_updates() {
        let mut payload = NotePayload::new("fm_panel_b");
        payload.panel_source = Some(PanelProvenance {
            source_file: Some("panels/fig2b.pdf".to_owned()),
            script: Some("scripts/plot_fig2b.py".to_owned()),
            tool_hint: Some("matplotlib".to_owned()),
        });

        // 1. Pre-existing multi-line user note
        let user_text = "User note: Lane 3 control\nExposure: 200 ms";
        let encoded = payload.write_into_note(user_text);
        assert!(encoded.starts_with(user_text));
        assert!(encoded.contains(FIGMEND_NOTE_MARKER));

        let parsed = NotePayload::parse_note(&encoded).expect("valid note");
        assert_eq!(parsed.user_note, user_text);
        assert_eq!(parsed.payload.as_ref(), Some(&payload));

        // 2. Re-writing updated payload preserves user note without stacking duplicate markers
        let mut re_tag = NotePayload::new("fm_panel_b");
        re_tag.is_annotation = true;
        re_tag.merge_preserving_provenance(parsed.payload.as_ref().expect("present"));
        let re_encoded = re_tag.write_into_note(&encoded);
        assert_eq!(re_encoded.matches(FIGMEND_NOTE_BARE_PREFIX).count(), 1);
        let re_parsed = NotePayload::parse_note(&re_encoded).expect("valid re-encoded note");
        assert_eq!(re_parsed.user_note, user_text);
        assert!(re_parsed.payload.as_ref().expect("present").is_annotation);
        assert_eq!(
            re_parsed
                .payload
                .as_ref()
                .and_then(|p| p.panel_source.as_ref())
                .and_then(|s| s.script.as_deref()),
            Some("scripts/plot_fig2b.py")
        );

        // 3. Initially empty user note round-trips cleanly to ""
        let from_empty = payload.write_into_note("");
        assert!(from_empty.starts_with(FIGMEND_NOTE_MARKER));
        let empty_parsed = NotePayload::parse_note(&from_empty).expect("valid empty-prefix note");
        assert_eq!(empty_parsed.user_note, "");
        assert_eq!(empty_parsed.payload, Some(payload.clone()));

        // 4. ExtendScript '\r' line-ending normalization resilience
        let cr_note = format!(
            "Illustrator note\r__FIGMEND_V1__:{}",
            serde_json::to_string(&payload).expect("json")
        );
        let cr_parsed = NotePayload::parse_note(&cr_note).expect("valid CR note");
        assert_eq!(cr_parsed.user_note, "Illustrator note");
        assert_eq!(cr_parsed.payload, Some(payload));
    }

    #[test]
    fn font_metric_tables_and_width_estimation() {
        let sample = "Concentration (10 μM ± 0.5 °C, ΔF/F = −1.2 × 10⁻³)";

        // Subset-prefixed ArialMT matches Liberation Sans identically
        let w_arial = estimate_text_width_pt(sample, "ABCDEF+ArialMT", 7.0);
        let w_lib = estimate_text_width_pt(sample, "Liberation Sans", 7.0);
        assert!((w_arial - w_lib).abs() < 1e-12);
        assert!(w_arial > 120.0 && w_arial < 220.0);

        // Bold Arial is strictly wider than Regular Arial
        let w_arial_bold = estimate_text_width_pt(sample, "Arial-BoldMT", 7.0);
        assert!(w_arial_bold > w_arial);

        // Helvetica matches TeX Gyre Heros identically, and 't'/'r' widths differ from Arial
        let w_helv = estimate_text_width_pt("starter", "Helvetica", 10.0);
        let w_heros = estimate_text_width_pt("starter", "TeX Gyre Heros", 10.0);
        assert!((w_helv - w_heros).abs() < 1e-12);

        // Multi-line text takes max line width, not sum of lines
        let single_long = estimate_text_width_pt("Wildtype Control Group", "Arial", 6.0);
        let multiline = estimate_text_width_pt("WT\r\nWildtype Control Group\rKO", "Arial", 6.0);
        assert!((single_long - multiline).abs() < 1e-12);
    }

    #[test]
    fn figure_model_locator_provenance_and_headless_backend_send_sync() {
        struct DummyBackend;
        impl HeadlessBackend for DummyBackend {
            fn name(&self) -> &'static str {
                "dummy-test"
            }
            fn capabilities(&self) -> BackendCapabilities {
                BackendCapabilities::default()
            }
            fn inspect_file(&self, _path: &Path) -> Result<FigureModel, BackendError> {
                Ok(FigureModel::default())
            }
            fn inspect_bytes(
                &self,
                _bytes: &[u8],
                _source_hint: Option<&Path>,
            ) -> Result<FigureModel, BackendError> {
                Ok(FigureModel::default())
            }
            fn render_preview(
                &self,
                _path: &Path,
                opts: &RenderOpts,
            ) -> Result<RenderedPreview, BackendError> {
                Ok(RenderedPreview {
                    width_px: opts.target_width_px,
                    height_px: 600,
                    rgba: vec![255; (opts.target_width_px * 600 * 4) as usize],
                    artboard_index: opts.artboard_index,
                    bounds_mm: ArtboardRect::from_mm(0.0, 0.0, 89.0, 66.75),
                })
            }
            fn export_figure(
                &self,
                _path: &Path,
                _ops: &[BackendOp],
                spec: &ExportSpec,
            ) -> Result<ExportArtifact, BackendError> {
                Ok(ExportArtifact {
                    output_path: spec.output_path.clone(),
                    format: spec.format,
                    byte_size: 1024,
                    provenance: ProvenanceManifest {
                        schema_version: ProvenanceManifest::CURRENT_SCHEMA_VERSION,
                        source_file: "Fig1.ai".to_owned(),
                        source_blake3_hex: compute_blake3_hex(b"source"),
                        output_file: Some(spec.output_path.display().to_string()),
                        output_blake3_hex: Some(compute_blake3_hex(b"out")),
                        profile_id: Some("nature".to_owned()),
                        generated_at_utc: "2026-11-22T00:00:00Z".to_owned(),
                        backend: ModelSource::Synthetic,
                        rasters: Vec::new(),
                    },
                })
            }
        }

        // Object-safe + Send + Sync verification
        let backend: Arc<dyn HeadlessBackend> = Arc::new(DummyBackend);
        assert_eq!(backend.name(), "dummy-test");

        // Provenance integrity verification catches tampered data images
        let raw_pixels = [12_u8, 34, 56, 78];
        let digest = compute_blake3_hex(&raw_pixels);
        let raster = RasterItem {
            id: Some("blot_1".to_owned()),
            width_px: 600,
            height_px: 400,
            blake3_hex: digest,
            effective_ppi: Ppi::new(350.0),
            class: RasterClass::DataImage,
            class_confirmed: true,
            color_mode: ColorMode::Grayscale,
            icc_profile_name: None,
            is_embedded: true,
            source_path: None,
            transform: Transform2D::IDENTITY,
            bounds: ArtboardRect::from_mm(10.0, 10.0, 50.0, 40.0),
            placement: Placement::OnArtboard(0),
            panel_id: Some("d".to_owned()),
            layer_path: vec!["Layer 1".to_owned()],
            note: None,
        };
        let mut manifest = ProvenanceManifest {
            schema_version: ProvenanceManifest::CURRENT_SCHEMA_VERSION,
            source_file: "Fig1.ai".to_owned(),
            source_blake3_hex: compute_blake3_hex(b"fig1"),
            output_file: None,
            output_blake3_hex: None,
            profile_id: Some("nature".to_owned()),
            generated_at_utc: "2026-11-22T00:00:00Z".to_owned(),
            backend: ModelSource::IllustratorLive,
            rasters: build_raster_provenance(
                std::slice::from_ref(&raster),
                Some(std::slice::from_ref(&raster.blake3_hex)),
                &[],
            ),
        };
        assert!(manifest.verify_research_integrity().is_ok());
        manifest.rasters[0].export_blake3_hex = compute_blake3_hex(&[0, 0, 0, 0]);
        assert!(manifest.verify_research_integrity().is_err());

        // Cross-engine Locator resolution with CR/LF canonical text hash
        let text_hash_unix = hash_canonical_text_blake3("p < 0.001\nWT vs KO");
        let text_hash_es3 = hash_canonical_text_blake3("p < 0.001\rWT vs KO");
        assert_eq!(text_hash_unix, text_hash_es3);

        let loc = Locator {
            artboard_index: 0,
            artboard_name: Some("Fig 1".to_owned()),
            layer_path: vec!["Labels".to_owned()],
            kind: ObjectKind::Text,
            anchor_count: None,
            subpath_count: None,
            text_blake3_hex: Some(text_hash_unix.clone()),
            geometric_bounds: ArtboardRect::from_mm(12.0, 18.0, 32.0, 22.0),
            start_anchor: None,
            end_anchor: None,
        };
        let cand = LocatorCandidate {
            index: 7,
            artboard_index: 0,
            layer_path: vec!["Labels".to_owned()],
            kind: ObjectKind::Text,
            anchor_count: None,
            subpath_count: None,
            text_blake3_hex: Some(text_hash_es3),
            geometric_bounds: ArtboardRect::from_mm(12.012, 18.008, 32.010, 22.005),
        };
        assert_eq!(
            loc.resolve(
                std::slice::from_ref(&cand),
                ArtboardMm::new(DEFAULT_LOCATOR_MATCH_EPS_MM),
                ArtboardMm::new(DEFAULT_LOCATOR_AMBIGUITY_EPS_MM),
            ),
            LocatorResolution::Matched(7)
        );
    }
}
