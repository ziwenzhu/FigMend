#![deny(clippy::print_stdout)]

use std::sync::Arc;

use figmend_model::{
    ArtboardMm, ArtboardRect, BackendError, BackendOp, ColorMode, ColorSpec, EffectivePt,
    ExportFormat, ExportSpec, HeadlessBackend, OpTarget, PointMm, Ppi, RenderOpts, TiffCompression,
    compute_blake3_hex,
};
use figmend_pdf::{inspect_pdf_bytes, mm_to_pt};
use figmend_vc::{InProcessVcBackend, ResilientVcAdapter, SubprocessVcBackend};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tiff::decoder::Decoder as TiffDecoder;
use tiff::tags::Tag;

fn build_master_ai_fixture() -> (Vec<u8>, String) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    let f_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ArialMT",
        "Encoding" => "WinAnsiEncoding",
    });

    // Embedded 36x24 RGB8 blot image at 300 PPI (8.64 x 5.76 pt)
    let rw = 36u32;
    let rh = 24u32;
    let mut raw_rgb = Vec::with_capacity((rw * rh * 3) as usize);
    for i in 0..(rw * rh) {
        raw_rgb.push((i & 0xFF) as u8);
        raw_rgb.push(((i * 3) & 0xFF) as u8);
        raw_rgb.push(90);
    }
    let raster_hash = compute_blake3_hex(&raw_rgb);

    let mut img_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(rw),
            "Height" => i64::from(rh),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        raw_rgb,
    );
    let _ = img_stream.compress();
    let img_id = doc.add_object(img_stream);

    // Double-column 183 x 120 mm figure with thin 0.12 pt hairline & red/green series strokes
    let ops = concat!(
        "1.0 0.0 0.0 RG 0.12 w 20 40 200 150 re S\n",
        "0 0 0 rg BT /F1 7 Tf 25 210 Td (Panel A) Tj ET\n",
        "q 8.64 0 0 5.76 40 60 cm /Im0 Do Q\n"
    );
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.as_bytes().to_vec()));
    let res_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => f_id },
        "XObject" => dictionary! { "Im0" => img_id },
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
        "CropBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "Contents" => content_id,
        "Resources" => res_id,
        "PieceInfo" => dictionary! {
            "Illustrator" => dictionary! {
                "Private" => dictionary! { "AIPrivateData1" => ai_priv }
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
    let cat_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", cat_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save master .ai fixture");
    (out, raster_hash)
}

#[test]
fn arc_dyn_headless_backend_inspect_render_and_export_preserve_master_and_provenance() {
    let (master_bytes, expected_raster_hash) = build_master_ai_fixture();
    let master_file_hash = compute_blake3_hex(&master_bytes);

    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let master_path = tmp_dir.path().join("Master_Fig2.ai");
    std::fs::write(&master_path, &master_bytes).expect("write master .ai");

    let backends: Vec<Arc<dyn HeadlessBackend>> = vec![
        Arc::new(InProcessVcBackend::new()),
        Arc::new(SubprocessVcBackend::with_cli_spec(None, true)),
        Arc::new(ResilientVcAdapter::new()),
    ];

    for (b_idx, backend) in backends.iter().enumerate() {
        let caps = backend.capabilities();
        assert!(caps.reads_pdf_stream);
        assert!(caps.renders_preview);
        assert!(caps.exports_submission_files);

        // 1. `inspect_bytes` & `inspect_file`
        let model = backend
            .inspect_bytes(&master_bytes, Some(&master_path))
            .expect("inspect_bytes");
        assert_eq!(model.artboards.len(), 1);
        assert!((model.artboards[0].width_mm().value() - 183.0).abs() < 0.05);
        assert_eq!(model.rasters.len(), 1);
        assert_eq!(model.rasters[0].blake3_hex, expected_raster_hash);

        let model_from_file = backend.inspect_file(&master_path).expect("inspect_file");
        assert_eq!(model_from_file.fingerprint, model.fingerprint);

        // 2. `render_preview` (full artboard + cropped sub-region)
        let full_prev = backend
            .render_preview(
                &master_path,
                &RenderOpts {
                    artboard_index: 0,
                    region_mm: None,
                    target_width_px: 360,
                    supersample_factor: 2,
                },
            )
            .expect("full render_preview");
        assert_eq!(full_prev.width_px, 360);
        assert_eq!(
            full_prev.rgba.len(),
            (full_prev.width_px * full_prev.height_px * 4) as usize
        );

        let crop_prev = backend
            .render_preview(
                &master_path,
                &RenderOpts {
                    artboard_index: 0,
                    region_mm: Some(ArtboardRect::from_mm(5.0, 10.0, 65.0, 50.0)),
                    target_width_px: 200,
                    supersample_factor: 2,
                },
            )
            .expect("cropped render_preview");
        assert_eq!(crop_prev.width_px, 200);

        // 3. `export_figure` -> PDF with `BackendOp`s applied on in-memory copy!
        let ops = vec![
            BackendOp::EnforceMinStroke {
                target: OpTarget::Id("pdf_stroke_0".to_string()),
                min_width: EffectivePt::new(0.5),
            },
            BackendOp::ResizeToWidth {
                artboard_index: 0,
                target_width: ArtboardMm::new(89.0),
            },
            BackendOp::RemapColors {
                mappings: vec![(
                    ColorSpec::Rgb { r: 255, g: 0, b: 0 },
                    ColorSpec::Rgb {
                        r: 0,
                        g: 114,
                        b: 178,
                    },
                )],
            },
            BackendOp::SetFonts {
                target: OpTarget::Id("pdf_text_0".to_string()),
                font_family: "Arial".to_string(),
                size: Some(EffectivePt::new(7.0)),
                transcoded_text: Some("10 \u{03BC}M (\u{2212}2.5)".to_string()),
            },
            BackendOp::AddPanelLabels {
                artboard_index: 0,
                labels: vec![(
                    "a".to_string(),
                    PointMm::new(ArtboardMm::new(4.0), ArtboardMm::new(5.0)),
                )],
                font_family: "Arial".to_string(),
                size: EffectivePt::new(8.0),
                bold: true,
            },
        ];

        let out_pdf = tmp_dir.path().join(format!("sub_{b_idx}.pdf"));
        let mut pdf_spec = ExportSpec::new(&out_pdf, ExportFormat::Pdf);
        pdf_spec.max_file_size_bytes = Some(10 * 1024 * 1024);

        let pdf_art = backend
            .export_figure(&master_path, &ops, &pdf_spec)
            .expect("export_figure PDF");
        assert!(pdf_art.byte_size > 100);
        assert!(pdf_art.provenance.verify_research_integrity().is_ok());
        assert_eq!(
            pdf_art.provenance.rasters[0].initial_blake3_hex,
            expected_raster_hash
        );
        assert_eq!(
            pdf_art.provenance.rasters[0].export_blake3_hex,
            expected_raster_hash
        );

        // Verify exported PDF reflects 89 mm resize, embedded Type0 fonts, Unicode text, and panel label 'a'!
        let exported_raw = std::fs::read(&out_pdf).expect("read exported PDF");
        let exported_insp = inspect_pdf_bytes(&exported_raw).expect("inspect_pdf_bytes on export");
        assert!(
            !exported_insp.has_unembedded_fonts,
            "exported PDF must embed TrueType /Type0 fonts"
        );
        let exported_model = backend
            .inspect_file(&out_pdf)
            .expect("inspect exported PDF");
        assert!(
            (exported_model.artboards[0].width_mm().value() - 89.0).abs() < 0.05,
            "exported PDF artboard width should be resized to 89 mm, got {}",
            exported_model.artboards[0].width_mm().value()
        );
        assert!(
            exported_model
                .texts
                .iter()
                .any(|t| t.content.contains("10 \u{03BC}M") && t.content.contains("\u{2212}2.5")),
            "exported PDF must preserve Unicode '10 μM (−2.5)'"
        );
        assert!(
            exported_model.texts.iter().any(|t| t.content == "a"),
            "exported PDF must contain stamped bold panel label 'a'"
        );

        // 4. `export_figure` -> RGB LZW Predictor=2 TIFF; CMYK is refused
        let out_tiff = tmp_dir.path().join(format!("sub_{b_idx}.tiff"));
        let mut tiff_spec = ExportSpec::new(&out_tiff, ExportFormat::Tiff);
        tiff_spec.dpi = Some(Ppi::new(300.0));
        tiff_spec.target_color_mode = Some(ColorMode::Cmyk);
        let refused = backend.export_figure(&master_path, &ops, &tiff_spec);
        assert!(refused.is_err_and(|e| e.to_string().contains("CMYK output is not supported")));
        assert!(!out_tiff.exists());
        tiff_spec.target_color_mode = Some(ColorMode::Rgb);
        tiff_spec.tiff_compression = TiffCompression::LzwPredictor2;
        tiff_spec.max_file_size_bytes = Some(20 * 1024 * 1024);

        let tiff_art = backend
            .export_figure(&master_path, &ops, &tiff_spec)
            .expect("export_figure LZW Predictor=2 TIFF");
        assert!(tiff_art.provenance.verify_research_integrity().is_ok());
        let tf = std::fs::File::open(&out_tiff).expect("open exported TIFF");
        let mut dec = TiffDecoder::new(tf).expect("decode exported TIFF");
        assert_eq!(dec.get_tag_u32(Tag::Compression).expect("LZW"), 5);
        assert_eq!(dec.get_tag_u32(Tag::Predictor).expect("Predictor=2"), 2);
        assert_eq!(dec.get_tag_u32(Tag::SamplesPerPixel).expect("RGB 3ch"), 3);

        // 5. Verify `max_file_size_bytes` enforcement returns `BackendError::FileSizeExceeded`
        let mut tiny_spec =
            ExportSpec::new(tmp_dir.path().join("too_big.tiff"), ExportFormat::Tiff);
        tiny_spec.dpi = Some(Ppi::new(300.0));
        tiny_spec.max_file_size_bytes = Some(16);
        let size_err = backend
            .export_figure(&master_path, &[], &tiny_spec)
            .expect_err("exceeding max_file_size_bytes must error");
        assert!(matches!(size_err, BackendError::FileSizeExceeded { .. }));

        // 6. Master `.ai` file on disk MUST remain bit-for-bit untouched!
        let after_master = std::fs::read(&master_path).expect("re-read master .ai");
        assert_eq!(compute_blake3_hex(&after_master), master_file_hash);
    }
}
