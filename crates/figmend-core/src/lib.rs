#![deny(clippy::print_stdout)]

//! Shared `figmend-core` orchestration crate backing both `figmend-mcp` and `figmend-cli`:
//!
//! - Bounded two-tier LRU [`SessionStore`] (evicting heavy RGBA preview buffers first while preserving
//!   lightweight [`FigureHandle`] metadata, provenance, and deterministic `undo` stacks).
//! - Process-wide async [`IllustratorLock`], `rayon` + `catch_unwind` [`CpuWorkerPool`], write-once
//!   `O_EXCL` `.figmend-orig.ai` backups, and pre-batch `.ai` structural checkpoints.
//! - Complete headless, submission-finishing, `.figmend-plan.json`, gated `.vc-draft.ai`, SVG-cleanup,
//!   `doctor`, `figmend corpus`, Illustrator live-editing, closed-loop Option A/B panel, and
//!   research-integrity-gated raster-to-vector workflows via [`FigmendService`].

pub mod corpus;
pub mod error;
pub mod safety;
pub mod service;
pub mod session;
pub mod svg_pdf;
pub mod trace;
pub mod verify;

pub use corpus::{
    CorpusFailureCause, CorpusOptions, CorpusSummaryReport, DRAFT_SAVE_CORPUS_PASS_THRESHOLD,
    FigureCorpusRecord, execute_corpus_parallel,
};
pub use error::CoreError;
pub use safety::{
    CpuWorkerPool, FontReadinessReport, IllustratorLock, SharedIllustratorTransport,
    backup_path_for_master, create_structural_checkpoint, ensure_write_once_pristine_backup,
    inspect_scientific_fonts, write_bytes_atomic, write_json_atomic,
};
pub use service::{
    AiBatchOutcome, AiExportOutcome, AiExportRequest, AiFixComplianceRequest, ArtboardSummaryItem,
    BatchCheckFileEntry, BatchCheckReport, CreateLayoutRequest, DoctorReport, FigmendService,
    FigureSourceRef, FinishOutputRequest, FixEngine, FixForSubmissionRequest,
    FullFigureDiffOutcome, LayoutCreatedOutcome, LayoutSlotInfo, OpenFigureSummary,
    PanelInspectOutcome, PanelInspectRequest, PlacePanelOutcome, PlacePanelRequest, PreviewBundle,
    ReplacePanelOutcome, SavedPlanArtifact, ServiceConfig, SinglePanelInspection,
    SubmissionExportOutcome, SvgCleanupSummary, UndoOutcome,
};
pub use session::{
    DEFAULT_MAX_PREVIEW_CACHE_BYTES, DEFAULT_MAX_SESSIONS, FigureHandle, PreviewCacheKey,
    SessionEntry, SessionStore, UndoEntry,
};
pub use svg_pdf::{
    render_svg_doc_to_pdf_bytes, render_svg_xml_to_pdf_bytes, svg_doc_to_vector_primitives,
};
pub use trace::{
    RasterClassificationEntry, TraceImageOptions, TraceImageOutcome, execute_gated_raster_trace,
    suggest_raster_class_from_rgba,
};
pub use verify::{
    RasterFileInfo, VerifyIssue, probe_raster_file, verify_file_against_profile,
    verify_raster_against_profile,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use figmend_ai::{
        ArtboardDump, ColorDump, GroupDump, ImageDump, ImageKind, MockDocumentState,
        MockIllustratorTransport, MockStroke, MockTextFrame, PT_PER_MM,
    };
    use figmend_model::{
        ArtboardRect, ExportFormat, Ppi, RasterClass, RenderedPreview, compute_blake3_hex,
    };
    use figmend_pdf::lopdf::{
        Document as LopdfDoc, Object, Stream, content::Content, content::Operation, dictionary,
    };
    use figmend_plan::ReexportTool;
    use figmend_rules::{ArtboardScope, ColumnSpec};
    use figmend_svg::CleanupOptions;
    use figmend_vc::ResilientVcAdapter;
    use tempfile::tempdir;

    use super::*;

    /// Generates a valid minimal 1-page vector PDF in memory (89 mm x 70 mm) using `lopdf`.
    fn build_minimal_pdf_bytes(width_mm: f64, stroke_pt: f64) -> Vec<u8> {
        let mut doc = LopdfDoc::with_version("1.5");
        let pages_id = doc.new_object_id();
        let content = Content {
            operations: vec![
                Operation::new("w", vec![stroke_pt.into()]),
                Operation::new("RG", vec![0.0.into(), 0.45.into(), 0.70.into()]),
                Operation::new("m", vec![15.0.into(), 20.0.into()]),
                Operation::new("l", vec![180.0.into(), 120.0.into()]),
                Operation::new("S", vec![]),
            ],
        };
        let stream_id = doc.add_object(Stream::new(
            dictionary! {},
            content.encode().expect("encode"),
        ));
        let w_pt = width_mm * PT_PER_MM;
        let h_pt = 70.0 * PT_PER_MM;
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

    #[test]
    fn two_tier_lru_session_store_evicts_previews_before_handles() {
        // Preview budget = 1,000 bytes; max handles = 4
        let mut store = SessionStore::new(4, 1_000);
        let h1 = store.insert_session(None, Default::default(), false, None, Vec::new());
        let h2 = store.insert_session(None, Default::default(), false, None, Vec::new());

        store.put_preview(
            &h1,
            (0, 10, 1),
            RenderedPreview {
                width_px: 10,
                height_px: 15,
                rgba: vec![255; 600],
                artboard_index: 0,
                bounds_mm: ArtboardRect::from_mm(0.0, 0.0, 89.0, 70.0),
            },
        );
        // Inserting 600-byte preview on h2 pushes total to 1,200 > 1,000 -> evicts h1's preview ONLY!
        store.put_preview(
            &h2,
            (0, 10, 1),
            RenderedPreview {
                width_px: 10,
                height_px: 15,
                rgba: vec![200; 600],
                artboard_index: 0,
                bounds_mm: ArtboardRect::from_mm(0.0, 0.0, 89.0, 70.0),
            },
        );

        // Lightweight h1 session metadata is STILL intact, while its heavy RGBA buffer was freed!
        assert_eq!(store.len(), 2);
        assert!(store.get_peek(&h1).is_some());
        assert!(store.get_peek(&h1).expect("h1").cached_previews.is_empty());
        assert_eq!(store.total_preview_bytes(), 600);
    }

    #[test]
    fn write_once_backup_never_overwrites_pristine_original() {
        let dir = tempdir().expect("tempdir");
        let master = dir.path().join("Fig2.ai");
        fs::write(&master, b"PRISTINE_V1_ORIGINAL").expect("write original");

        let (backup_path, created1) =
            ensure_write_once_pristine_backup(&master).expect("first backup");
        assert!(created1);
        assert_eq!(
            fs::read(&backup_path).expect("read"),
            b"PRISTINE_V1_ORIGINAL"
        );

        // Simulate mutating master file and restarting server -> re-attach must keep PRISTINE_V1_ORIGINAL!
        fs::write(&master, b"EDITED_V2_STATE").expect("edit master");
        let (backup_path2, created2) =
            ensure_write_once_pristine_backup(&master).expect("second backup");
        assert!(!created2);
        assert_eq!(backup_path, backup_path2);
        assert_eq!(
            fs::read(&backup_path2).expect("read"),
            b"PRISTINE_V1_ORIGINAL"
        );
    }

    #[tokio::test]
    async fn headless_check_batch_diff_submission_font_guard_draft_gate_and_corpus() {
        let dir = tempdir().expect("tempdir");
        let fig1_path = dir.path().join("Fig1.pdf");
        let fig2_path = dir.path().join("Fig2.pdf");
        fs::write(&fig1_path, build_minimal_pdf_bytes(95.0, 0.12)).expect("write fig1");
        fs::write(&fig2_path, build_minimal_pdf_bytes(89.0, 0.50)).expect("write fig2");

        // 1. Simulated Linux container WITHOUT genuine Arial installed -> `fix_for_submission` must refuse spoofing!
        let no_arial_cfg = ServiceConfig {
            override_installed_fonts: Some(["Liberation Sans".to_owned()].into_iter().collect()),
            ..Default::default()
        };
        let svc_linux = FigmendService::new(no_arial_cfg).expect("service");

        let doc = svc_linux.doctor().await;
        assert!(doc.ok);
        assert_eq!(doc.fonts.genuine_installed.get("Arial"), Some(&false));
        assert!(doc.fonts.linux_font_guidance.is_some());

        let opened1 = svc_linux.open_figure(&fig1_path).expect("open fig1");
        let rep1 = svc_linux
            .check_compliance(
                &opened1.handle,
                "nature",
                ColumnSpec::Single,
                ArtboardScope::All,
                None,
            )
            .expect("check fig1");
        assert!(!rep1.passed);

        let batch = svc_linux
            .batch_check(dir.path(), "nature", ColumnSpec::Single, None)
            .expect("batch_check");
        assert_eq!(batch.total_files, 2);
        assert_eq!(batch.passed_files, 1);
        assert_eq!(batch.failed_files, 1);

        let diff = svc_linux
            .diff_figures(
                &FigureSourceRef::Handle(opened1.handle.clone()),
                &FigureSourceRef::Path(fig2_path.clone()),
                Some(0),
            )
            .expect("diff_figures");
        assert!(!diff.report.identical);
        assert!(diff.old_preview.is_some() && diff.new_preview.is_some());

        // Refuses submission export when genuine Arial is absent
        let sub_err = svc_linux
            .fix_for_submission(FixForSubmissionRequest {
                handle: opened1.handle.clone(),
                profile_id: "nature".to_owned(),
                variant: None,
                column: ColumnSpec::Single,
                artboard_scope: ArtboardScope::All,
                output_dir: dir.path().join("out_fail"),
                file_stem: "Fig1_sub".to_owned(),
                export_pdf: true,
                export_tiff: true,
                export_png: false,
                remap_colors: false,
                engine: crate::FixEngine::Pdf,
            })
            .await
            .expect_err("must block missing genuine Arial");
        assert!(matches!(sub_err, CoreError::MissingGenuineFonts { .. }));

        // `save_fix_plan` succeeds for collaborator handoff
        let saved_plan = svc_linux
            .save_fix_plan(
                &opened1.handle,
                "nature",
                ColumnSpec::Single,
                ArtboardScope::All,
                None,
                None,
            )
            .expect("save_fix_plan");
        assert!(saved_plan.plan_path.is_file());

        // `save_draft` is gated off when corpus_draft_pass_rate < 0.98
        let draft_err = svc_linux
            .save_draft(&opened1.handle, None)
            .expect_err("draft must be gated");
        assert!(matches!(draft_err, CoreError::DraftSaveGated { .. }));

        // 2. With genuine Arial installed + corpus gate >= 98%, both `fix_for_submission` and `save_draft` succeed!
        let full_cfg = ServiceConfig {
            override_installed_fonts: Some(
                ["Arial".to_owned(), "Helvetica".to_owned()]
                    .into_iter()
                    .collect::<BTreeSet<_>>(),
            ),
            corpus_draft_pass_rate: Some(0.99),
            ..Default::default()
        };
        let svc_full = FigmendService::new(full_cfg).expect("svc_full");
        let h_full = svc_full.open_figure(&fig1_path).expect("open").handle;

        let sub_ok = svc_full
            .fix_for_submission(FixForSubmissionRequest {
                handle: h_full.clone(),
                profile_id: "nature".to_owned(),
                variant: None,
                column: ColumnSpec::Single,
                artboard_scope: ArtboardScope::All,
                output_dir: dir.path().join("out_ok"),
                file_stem: "Fig1_ready".to_owned(),
                export_pdf: true,
                export_tiff: true,
                export_png: false,
                remap_colors: false,
                engine: crate::FixEngine::Pdf,
            })
            .await
            .expect("fix_for_submission succeeds");
        assert!(sub_ok.finish_outcome.pdf_output_path.is_some());
        assert!(sub_ok.finish_outcome.tiff_output_path.is_some());
        assert!(
            sub_ok
                .finish_outcome
                .provenance
                .verify_research_integrity()
                .is_ok()
        );

        let draft_path = svc_full.save_draft(&h_full, None).expect("save_draft");
        assert!(draft_path.is_file());
        assert!(
            draft_path.display().to_string().ends_with(".vc-draft.pdf")
                || draft_path.display().to_string().ends_with(".vc-draft.ai")
        );

        // 3. Corpus runner verifies anonymized stem + 12-char blake3 privacy
        let corpus_summary = svc_full
            .run_corpus(dir.path(), &CorpusOptions::default())
            .expect("run_corpus");
        assert_eq!(corpus_summary.total_figures, 2);
        for rec in &corpus_summary.records {
            assert_eq!(rec.blake3_short.len(), 12);
            assert!(!rec.stem.contains('\\') && !rec.stem.contains('/'));
        }

        // 4. SVG cleanup integration
        let messy_svg = dir.path().join("chat.svg");
        fs::write(
            &messy_svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 60\"><rect x=\"0\" y=\"0\" width=\"100\" height=\"60\" opacity=\"0\"/><g><text x=\"10\" y=\"30\" font-family=\"Arial\" font-size=\"12\">Live Text</text></g></svg>",
        )
        .expect("write svg");
        let svg_res = svc_full
            .cleanup_svg_file(&messy_svg, &CleanupOptions::default(), false, None)
            .expect("cleanup_svg_file");
        assert!(
            svg_res
                .cleanup
                .expect("cleaned")
                .cleaned_svg
                .contains("<text")
        );
    }

    #[tokio::test]
    async fn illustrator_mock_attach_fix_apply_plan_panel_and_undo_workflows() {
        let dir = tempdir().expect("tempdir");
        let master_ai = dir.path().join("Fig2.ai");
        fs::write(&master_ai, build_minimal_pdf_bytes(180.0, 0.15)).expect("write master ai");

        let mock_doc = MockDocumentState {
            document_path: Some(master_ai.display().to_string()),
            raster_effects_dpi: 72.0,
            artboards: vec![ArtboardDump {
                index: 0,
                name: "Fig 2".to_owned(),
                rect_pt: [0.0, 0.0, 96.0 * PT_PER_MM, -90.0 * PT_PER_MM],
            }],
            groups: vec![GroupDump {
                id: None,
                name: "panel_a".to_owned(),
                artboard_index: Some(0),
                layer_path: vec!["Layer 1".to_owned()],
                locked: false,
                clipped: false,
                geometric_bounds_pt: [
                    5.0 * PT_PER_MM,
                    -5.0 * PT_PER_MM,
                    45.0 * PT_PER_MM,
                    -55.0 * PT_PER_MM,
                ],
                note_payload: None,
            }],
            text_frames: vec![MockTextFrame {
                name: "dose_label".to_owned(),
                layer_path: vec!["Layer 1".to_owned()],
                locked: false,
                geometric_bounds_pt: [
                    10.0 * PT_PER_MM,
                    -15.0 * PT_PER_MM,
                    25.0 * PT_PER_MM,
                    -19.0 * PT_PER_MM,
                ],
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                contents: "10 mM".to_owned(),
                font_name: "Symbol".to_owned(),
                font_family: "Symbol".to_owned(),
                font_style: "Regular".to_owned(),
                size_pt: 4.0,
                fill_color: ColorDump::Rgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                },
                raw_note: "User label note".to_owned(),
            }],
            strokes: vec![MockStroke {
                name: "thin_axis".to_owned(),
                layer_path: vec!["Layer 1".to_owned()],
                locked: false,
                geometric_bounds_pt: [
                    8.0 * PT_PER_MM,
                    -40.0 * PT_PER_MM,
                    40.0 * PT_PER_MM,
                    -40.0 * PT_PER_MM,
                ],
                stroke_width_pt: 0.12,
                stroke_color: ColorDump::Rgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                },
                filled: false,
                fill_color: None,
                raw_note: String::new(),
            }],
            ..Default::default()
        };

        let mock_transport = MockIllustratorTransport::with_document(mock_doc);
        let svc = FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(mock_transport),
            true,
        )
        .expect("service with mock AI");

        // 1. Attach creates write-once backup and tags items while preserving "User label note"
        let attached = svc.ai_attach(Some(&master_ai)).await.expect("ai_attach");
        assert!(attached.attached_live_illustrator);
        assert!(Path::new(attached.backup_path.as_deref().expect("backup")).is_file());

        // 2. Panel inspect writes `.mplstyle` calibrated to panel_a's 40x50 mm bounds
        let style_out = dir.path().join("fig2_a.mplstyle");
        let inspected = svc
            .panel_inspect(PanelInspectRequest {
                handle: attached.handle.clone(),
                artboard_index: Some(0),
                panel_id: None,
                profile_id: "nature".to_owned(),
                variant: None,
                set_source_file: Some("panels/fig2a.pdf".to_owned()),
                set_script: Some("scripts/plot_fig2a.py".to_owned()),
                reexport_tool: Some(ReexportTool::Matplotlib),
                write_style_path: Some(style_out.clone()),
            })
            .expect("panel_inspect");
        assert_eq!(inspected.panels.len(), 1);
        assert!(style_out.is_file());

        // 3. `fix_compliance` transcodes Symbol '10 mM' -> '10 μM' in Arial, raises 72->600 ppi, resizes to 89 mm, raises stroke >= 0.25 pt
        let fix_out = svc
            .fix_compliance(AiFixComplianceRequest {
                handle: attached.handle.clone(),
                profile_id: "nature".to_owned(),
                variant: None,
                column: ColumnSpec::Single,
                artboard_scope: ArtboardScope::All,
                only_rules: None,
                dry_run: false,
            })
            .await
            .expect("fix_compliance");
        assert!(fix_out.mutated);
        assert!(fix_out.compliance_after.as_ref().expect("report").passed);

        // 4. A batch that changed text or resized the figure is not undone by replaying inverse
        // operations: the first live Illustrator run showed that this truncates multi-style
        // labels and restores sizes wrongly. `undo` refuses, changes nothing, keeps the entry,
        // and points to Illustrator's own undo and to the backup.
        let refused = svc
            .undo(&attached.handle)
            .await
            .expect_err("text/resize batches must not be replay-undone");
        let msg = refused.to_string();
        assert!(
            msg.contains("Edit > Undo") && msg.contains(".figmend-orig."),
            "{msg}"
        );
        assert!(
            svc.undo(&attached.handle).await.is_err(),
            "the undo entry must still be there"
        );
        let refreshed = svc.ai_refresh(&attached.handle).await.expect("ai_refresh");
        assert_ne!(
            refreshed.raster_effects_dpi,
            Some(Ppi::new(72.0)),
            "nothing may have been reverted"
        );

        // 5. `create_layout` generates 2x2 Nature double-column grid + per-slot `.mplstyle` files
        let layout = svc
            .create_layout(CreateLayoutRequest {
                profile_id: "nature".to_owned(),
                variant: None,
                column: ColumnSpec::Double,
                rows: 2,
                cols: 2,
                gutter_mm: 4.0,
                total_height_mm: Some(120.0),
                emit_styles_dir: Some(dir.path().join("slot_styles")),
                style_tool: Some(ReexportTool::Matplotlib),
            })
            .expect("create_layout");
        assert_eq!(layout.slots.len(), 4);
        assert_eq!(layout.figure_width_mm.value(), 183.0);

        // 6. Export refuses overwriting master `.ai`, succeeds to `Fig2_final.pdf` + `provenance.json`
        let overwrite_err = svc
            .export(AiExportRequest {
                handle: attached.handle.clone(),
                format: ExportFormat::AiDraft,
                output_path: master_ai.clone(),
                artboard_index: None,
                profile_id: Some("nature".to_owned()),
                variant: None,
                allow_overwrite_master: false,
            })
            .await
            .expect_err("must block overwriting master");
        assert!(matches!(overwrite_err, CoreError::Validation(_)));

        let exported = svc
            .export(AiExportRequest {
                handle: attached.handle.clone(),
                format: ExportFormat::Pdf,
                output_path: dir.path().join("Fig2_sub.pdf"),
                artboard_index: Some(0),
                profile_id: Some("nature".to_owned()),
                variant: None,
                allow_overwrite_master: false,
            })
            .await
            .expect("export pdf");
        assert!(exported.provenance_path.is_file());
    }

    #[tokio::test]
    async fn section_14_raster_trace_enforces_research_integrity_gates() {
        // Seed a session with one DataImage blot and one LineArt schematic (both 48x48 px)
        let mock_doc = MockDocumentState {
            images: vec![
                ImageDump {
                    id: Some("blot_1".to_owned()),
                    kind: ImageKind::Raster,
                    name: "western_blot".to_owned(),
                    artboard_index: Some(0),
                    layer_path: vec!["Layer 1".to_owned()],
                    locked: false,
                    geometric_bounds_pt: [10.0, -10.0, 82.0, -82.0],
                    matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    width_pt: 72.0,
                    height_pt: 72.0,
                    file_path: None,
                    embedded: true,
                    pixel_width: Some(48),
                    pixel_height: Some(48),
                    blake3_file_hash: Some(compute_blake3_hex(b"blot_raw")),
                    note_payload: None,
                },
                ImageDump {
                    id: Some("icon_1".to_owned()),
                    kind: ImageKind::Raster,
                    name: "pathway_icon".to_owned(),
                    artboard_index: Some(0),
                    layer_path: vec!["Layer 1".to_owned()],
                    locked: false,
                    geometric_bounds_pt: [100.0, -10.0, 172.0, -82.0],
                    matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    width_pt: 72.0,
                    height_pt: 72.0,
                    file_path: None,
                    embedded: true,
                    pixel_width: Some(48),
                    pixel_height: Some(48),
                    blake3_file_hash: Some(compute_blake3_hex(b"icon_raw")),
                    note_payload: None,
                },
            ],
            ..Default::default()
        };

        let svc = FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(MockIllustratorTransport::with_document(mock_doc)),
            true,
        )
        .expect("svc");
        let attached = svc.ai_attach(None).await.expect("attach");

        // Synthetic continuous-tone gradient blot RGBA vs crisp black-on-white box icon RGBA (48x48)
        let mut blot_rgba = vec![0_u8; 48 * 48 * 4];
        let mut icon_rgba = vec![255_u8; 48 * 48 * 4];
        for y in 0..48_usize {
            for x in 0..48_usize {
                let idx = (y * 48 + x) * 4;
                let g = ((x * 5 + y * 3) % 256) as u8;
                blot_rgba[idx] = g;
                blot_rgba[idx + 1] = g.saturating_sub(17);
                blot_rgba[idx + 2] = g.saturating_add(11);
                blot_rgba[idx + 3] = 255;

                // Crisp filled dark rectangle [12..36, 12..36] on pure white background
                if (12..36).contains(&x) && (12..36).contains(&y) {
                    icon_rgba[idx] = 0;
                    icon_rgba[idx + 1] = 0;
                    icon_rgba[idx + 2] = 0;
                }
            }
        }

        let classified = svc
            .classify_rasters(
                &attached.handle,
                Some(0),
                Some("nature"),
                Some(&|r| {
                    if r.id.as_deref() == Some("blot_1") {
                        Some((48, 48, blot_rgba.clone()))
                    } else {
                        Some((48, 48, icon_rgba.clone()))
                    }
                }),
            )
            .expect("classify_rasters");
        assert_eq!(classified[0].suggested_class, RasterClass::DataImage);
        assert_eq!(classified[1].suggested_class, RasterClass::LineArt);

        // Gate 1: Even if user tries to confirm blot_1 as DataImage and trace it -> unconditionally refused!
        svc.confirm_raster_class(&attached.handle, "blot_1", RasterClass::DataImage)
            .expect("confirm blot_1");
        let blot_err = svc
            .trace_raster_image(
                &attached.handle,
                "blot_1",
                &blot_rgba,
                &TraceImageOptions::default(),
            )
            .expect_err("must never trace DataImage");
        assert!(matches!(blot_err, CoreError::IntegrityRefusal { .. }));

        // Gate 2: Unconfirmed icon_1 is refused before `confirm_raster_class`
        let unconfirmed_err = svc
            .trace_raster_image(
                &attached.handle,
                "icon_1",
                &icon_rgba,
                &TraceImageOptions::default(),
            )
            .expect_err("must require confirm_class first");
        assert!(matches!(
            unconfirmed_err,
            CoreError::IntegrityRefusal { .. }
        ));

        // Confirm icon_1 as LineArt -> trace succeeds with high SSIM and verified provenance!
        svc.confirm_raster_class(&attached.handle, "icon_1", RasterClass::LineArt)
            .expect("confirm icon_1");
        let traced = svc
            .trace_raster_image(
                &attached.handle,
                "icon_1",
                &icon_rgba,
                &TraceImageOptions::default(),
            )
            .expect("trace confirmed LineArt");
        assert!(traced.ssim >= 0.90);
        assert!(traced.traced_svg.contains("<path"));
        assert_eq!(
            traced.provenance_entry.initial_blake3_hex,
            compute_blake3_hex(b"icon_raw")
        );
    }

    #[tokio::test]
    async fn corpus_nested_reference_discovery_and_normalize_panel_reapply() {
        // 1. Verify `corpus.rs` discovers `_figmend_reference/<stem>__<12-hex-tag>/{dump.json, artboard_0_150ppi.png}`
        let dir = tempdir().expect("tempdir");
        let fig_bytes = build_minimal_pdf_bytes(89.0, 0.50);
        let fig_path = dir.path().join("MainFig1.ai");
        fs::write(&fig_path, &fig_bytes).expect("write fig");

        let hash12: String = compute_blake3_hex(&fig_bytes).chars().take(12).collect();
        let nested_ref_dir = dir
            .path()
            .join("_figmend_reference")
            .join(format!("MainFig1__{hash12}"));
        fs::create_dir_all(&nested_ref_dir).expect("create nested ref dir");

        // Write matching reference dump.json (1 artboard 89x70 mm, 0 texts, 0 rasters) and 64x50 white PNG
        let ref_dump = serde_json::json!({
            "document_name": "MainFig1.ai",
            "document_path": fig_path.display().to_string(),
            "color_space": "RGB",
            "raster_effects_dpi": 600.0,
            "skipped_pasteboard_count": 0,
            "fingerprint": {
                "doc_name": "MainFig1.ai",
                "doc_path": null,
                "modified": false,
                "artboard_count": 1,
                "page_item_count": 1,
                "text_frame_count": 0,
                "path_item_count": 1,
                "placed_item_count": 0,
                "raster_item_count": 0,
                "group_item_count": 0
            },
            "artboards": [
                {
                    "index": 0,
                    "name": "Artboard 1",
                    "rect_pt": [0.0, 0.0, 89.0 * PT_PER_MM, -70.0 * PT_PER_MM]
                }
            ],
            "text_frames": [],
            "strokes": [
                {
                    "id": "fm_1",
                    "name": "line",
                    "artboard_index": 0,
                    "layer_path": ["Layer 1"],
                    "locked": false,
                    "geometric_bounds_pt": [15.0, -20.0, 180.0, -120.0],
                    "stroked": true,
                    "stroke_width_pt": 0.50,
                    "stroke_color": { "kind": "rgb", "r": 0.0, "g": 115.0, "b": 178.0 },
                    "filled": false,
                    "fill_color": null,
                    "closed": false,
                    "clipping": false,
                    "anchor_count": 2,
                    "note_payload": null
                }
            ],
            "images": [],
            "groups": []
        });
        fs::write(
            nested_ref_dir.join("dump.json"),
            serde_json::to_string_pretty(&ref_dump).expect("json"),
        )
        .expect("write dump.json");

        // Render the actual PDF preview and save as `artboard_0_150ppi.png` to test SSIM discovery
        let adapter = ResilientVcAdapter::new();
        let preview = figmend_model::HeadlessBackend::render_preview(
            &adapter,
            &fig_path,
            &figmend_model::RenderOpts {
                artboard_index: 0,
                region_mm: None,
                target_width_px: 120,
                supersample_factor: 2,
            },
        )
        .expect("render");
        let img = image::RgbaImage::from_raw(preview.width_px, preview.height_px, preview.rgba)
            .expect("rgba");
        img.save(nested_ref_dir.join("artboard_0_150ppi.png"))
            .expect("save ref png");

        let svc = FigmendService::new(ServiceConfig::default()).expect("svc");
        // Both default (`reference_dir: None` -> `<corpus>/_figmend_reference/...`) and explicit `_figmend_reference`
        for explicit_ref in [None, Some(dir.path().join("_figmend_reference"))] {
            let summary = svc
                .run_corpus(
                    dir.path(),
                    &CorpusOptions {
                        reference_dir: explicit_ref,
                        ..CorpusOptions::default()
                    },
                )
                .expect("run_corpus");
            assert_eq!(summary.total_figures, 1);
            assert_eq!(summary.records[0].structure_match, Some(true));
            assert_eq!(summary.records[0].measurements_match, Some(true));
            assert!(summary.records[0].render_ssim.expect("ssim discovered") > 0.99);
            assert!(summary.records[0].passed);
        }

        // 2. Verify `normalize_panel`: collinear text consolidation + `SetNote` persistence + `reapply = true`
        let mock_doc = MockDocumentState {
            artboards: vec![ArtboardDump {
                index: 0,
                name: "Fig 4".to_owned(),
                rect_pt: [0.0, 0.0, 89.0 * PT_PER_MM, -90.0 * PT_PER_MM],
            }],
            groups: vec![GroupDump {
                id: Some("fm_grp_b".to_owned()),
                name: "panel_b".to_owned(),
                artboard_index: Some(0),
                layer_path: vec!["Layer 1".to_owned()],
                locked: false,
                clipped: false,
                geometric_bounds_pt: [
                    5.0 * PT_PER_MM,
                    -5.0 * PT_PER_MM,
                    80.0 * PT_PER_MM,
                    -60.0 * PT_PER_MM,
                ],
                note_payload: Some(figmend_ai::NotePayload {
                    id: Some("fm_grp_b".to_owned()),
                    ..figmend_ai::NotePayload::default()
                }),
            }],
            text_frames: vec![
                // Two collinear split text fragments ("Time " + "(ms)") on the exact same baseline (`top = -15 mm`)
                MockTextFrame {
                    name: "frag_1".to_owned(),
                    layer_path: vec!["Layer 1".to_owned()],
                    locked: false,
                    geometric_bounds_pt: [
                        10.0 * PT_PER_MM,
                        -15.0 * PT_PER_MM,
                        18.0 * PT_PER_MM,
                        -18.0 * PT_PER_MM,
                    ],
                    matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    contents: "Time ".to_owned(),
                    font_name: "Times-Roman".to_owned(),
                    font_family: "Times".to_owned(),
                    font_style: "Regular".to_owned(),
                    size_pt: 4.0,
                    fill_color: ColorDump::Rgb {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                    },
                    raw_note: String::new(),
                },
                MockTextFrame {
                    name: "frag_2".to_owned(),
                    layer_path: vec!["Layer 1".to_owned()],
                    locked: false,
                    geometric_bounds_pt: [
                        18.2 * PT_PER_MM,
                        -15.0 * PT_PER_MM,
                        26.0 * PT_PER_MM,
                        -18.0 * PT_PER_MM,
                    ],
                    matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    contents: "(ms)".to_owned(),
                    font_name: "Times-Roman".to_owned(),
                    font_family: "Times".to_owned(),
                    font_style: "Regular".to_owned(),
                    size_pt: 4.0,
                    fill_color: ColorDump::Rgb {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                    },
                    raw_note: String::new(),
                },
            ],
            ..Default::default()
        };

        let ai_svc = FigmendService::with_backends(
            ServiceConfig::default(),
            Arc::new(ResilientVcAdapter::new()),
            Arc::new(MockIllustratorTransport::with_document(mock_doc)),
            true,
        )
        .expect("ai_svc");
        let attached = ai_svc.ai_attach(None).await.expect("attach");
        assert_eq!(attached.artboards[0].text_count, 2);

        // `reapply = true` before any prior Option B run must fail cleanly
        let early_reapply = ai_svc
            .normalize_panel(&attached.handle, "fm_grp_b", "nature", true)
            .await;
        assert!(early_reapply.is_err());

        // First `normalize_panel(..., reapply = false)` consolidates split fragments (2 -> 1), fixes font/size, and persists `SetNote`
        let norm1 = ai_svc
            .normalize_panel(&attached.handle, "fm_grp_b", "nature", false)
            .await
            .expect("normalize_panel initial");
        assert!(norm1.mutated);

        // Refresh from Illustrator DOM to prove `SetNote` persisted `recorded_fixes` and `ConsolidateText` merged 2 -> 1
        let refreshed = ai_svc.ai_refresh(&attached.handle).await.expect("refresh");
        assert_eq!(refreshed.artboards[0].text_count, 1);

        // Subsequent `normalize_panel(..., reapply = true)` succeeds using the persisted `recorded_fixes`!
        let norm_reapply = ai_svc
            .normalize_panel(&attached.handle, "fm_grp_b", "nature", true)
            .await
            .expect("normalize_panel reapply");
        assert!(norm_reapply.compliance_after.is_some());
    }
}
