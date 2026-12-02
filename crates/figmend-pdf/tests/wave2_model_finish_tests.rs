#![deny(clippy::print_stdout)]

use figmend_model::{
    ArtboardVariantHint, ColorMode, FontEncodingClass, ModelSource, Placement, RasterClass,
    TextRole, transcode_to_unicode,
};
use figmend_pdf::{
    FinishPdfOptions, finish_pdf_and_rasterize, inspect_pdf_bytes, inspection_to_figure_model,
    mm_to_pt,
};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tiff::decoder::Decoder as TiffDecoder;
use tiff::tags::Tag;

/// Build a programmatic 2-page PDF exercising:
/// - Page 1 (`89 x 120 mm` Nature single column):
///   * Pasteboard scratch text & stroke outside `MediaBox` (`x = -45 pt`) -> `Placement::Pasteboard`
///   * Boundary-crossing stroke (`x = 240..270 pt`) -> `Placement::ClippingRisk(0)`
///   * Panel label `"a"` (bold, 8.5 pt) + plot frame + numeric ticks `"0"`, `"-5"`, `"100"`
///   * 90-deg rotated Y-axis title `"Signal (a.u.)"` + significance annotation `"***"`
///   * 25%-scaled embedded panel (`10 pt` -> `2.5 pt`)
///   * Adobe `Symbol` font (`/Subtype /Type1 /BaseFont /Symbol`) run `(10 mM)` (`0x6D` = `'m'` -> `'μ'`)
///   * Matplotlib-style `/Subtype /Type3` font run `(T3)`
///   * Embedded `48 x 32` RGB8 raster XObject placed at `300 PPI` (`blake3` provenance)
/// - Page 2 (`183 x 140 mm` with `"Extended Data Fig. 1"` heading -> `ArtboardVariantHint::ExtendedData`)
fn build_two_page_wave2_pdf() -> (Vec<u8>, String) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    let f_helv = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let f_helv_bold = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });
    let f_symbol = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Symbol",
    });

    // Type 3 font (`/Subtype /Type3`)
    let cp_t = doc.add_object(Stream::new(
        Dictionary::new(),
        b"500 0 40 0 460 700 d1 40 600 420 100 re f 200 0 100 600 re f".to_vec(),
    ));
    let cp_3 = doc.add_object(Stream::new(
        Dictionary::new(),
        b"500 0 40 0 460 700 d1 40 0 420 700 re f".to_vec(),
    ));
    let f_type3 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "Name" => "FT3",
        "FontBBox" => vec![0.into(), 0.into(), 500.into(), 700.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => dictionary! { "T" => cp_t, "three" => cp_3 },
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![84.into(), Object::Name(b"T".to_vec()), 51.into(), Object::Name(b"three".to_vec())],
        },
        "FirstChar" => 51,
        "LastChar" => 84,
        "Widths" => vec![Object::Integer(500); 34],
    });

    // 48x32 RGB8 raster XObject placed into `0.16 in x 0.106667 in` = `11.52 pt x 7.68 pt` (300 PPI)
    let rw = 48u32;
    let rh = 32u32;
    let mut raw_pixels = Vec::with_capacity((rw * rh * 3) as usize);
    for y in 0..rh {
        for x in 0..rw {
            raw_pixels.push((x * 5) as u8);
            raw_pixels.push((y * 7) as u8);
            raw_pixels.push(140);
        }
    }
    let expected_raster_blake3 = blake3::hash(&raw_pixels).to_hex().to_string();

    let mut img_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(rw),
            "Height" => i64::from(rh),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        raw_pixels,
    );
    let _ = img_stream.compress();
    let img_id = doc.add_object(img_stream);

    let res_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => f_helv,
            "FB" => f_helv_bold,
            "FS" => f_symbol,
            "FT" => f_type3,
        },
        "XObject" => dictionary! {
            "Im0" => img_id,
        },
    });

    let p1_w = mm_to_pt(89.0) as f32;
    let p1_h = mm_to_pt(120.0) as f32;

    // Page 1 content stream
    let p1_ops = concat!(
        // Pasteboard scratch items at x = -60 pt (completely left of MediaBox 0..252.28 pt)
        "0.5 0.5 0.5 RG 0.5 w -60 150 m -20 150 l S\n",
        "0.5 0.5 0.5 rg BT /F1 7 Tf -60 160 Td (ScratchPasteboard) Tj ET\n",
        // Clipping-risk stroke crossing right edge (x = 240..270 pt across 252.28 pt)
        "0.8 0.2 0.2 RG 0.5 w 240 40 m 270 40 l S\n",
        // Panel a frame + bold panel label "a" + ticks + rotated axis title + significance stars
        "0 0 0 RG 0.5 w 35 160 160 120 re S\n",
        "0 0 0 rg BT /FB 8.5 Tf 10 305 Td (a) Tj ET\n",
        "0 0 0 rg BT /F1 6 Tf 35 148 Td (0) Tj ET\n",
        "0 0 0 rg BT /F1 6 Tf 110 148 Td (-5) Tj ET\n",
        "0 0 0 rg BT /F1 6 Tf 185 148 Td (100) Tj ET\n",
        "q 0 1 -1 0 20 190 cm BT /F1 6.5 Tf 0 0 Td (Signal) Tj ET Q\n",
        "0 0 0 rg BT /F1 7 Tf 105 265 Td (***) Tj ET\n",
        // Legacy Symbol font: 'm' (0x6D) represents Greek mu ('10 uM')
        "0 0 0 rg BT /FS 6.5 Tf 80 132 Td (10 mM) Tj ET\n",
        // 25%-scaled plot text (10 pt -> 2.5 pt effective)
        "q 0.25 0 0 0.25 40 95 cm BT /F1 10 Tf 0 0 Td (TinySubpanel) Tj ET Q\n",
        // Type 3 text
        "0 0 0 rg BT /FT 8 Tf 40 70 Td (T3) Tj ET\n",
        // Embedded 48x32 raster at 300 PPI (11.52 x 7.68 pt)
        "q 11.52 0 0 7.68 40 30 cm /Im0 Do Q\n"
    );
    let p1_content = doc.add_object(Stream::new(Dictionary::new(), p1_ops.as_bytes().to_vec()));
    let page1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), p1_w.into(), p1_h.into()],
        "Contents" => p1_content,
        "Resources" => res_id,
    });

    // Page 2: Extended Data figure (183 x 140 mm)
    let p2_w = mm_to_pt(183.0) as f32;
    let p2_h = mm_to_pt(140.0) as f32;
    let p2_ops = concat!(
        "0 0 0 rg BT /FB 9 Tf 15 365 Td (Extended Data Fig. 1) Tj ET\n",
        "0.1 0.4 0.7 RG 0.6 w 25 80 240 220 re S\n"
    );
    let p2_content = doc.add_object(Stream::new(Dictionary::new(), p2_ops.as_bytes().to_vec()));
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), p2_w.into(), p2_h.into()],
        "Contents" => p2_content,
        "Resources" => res_id,
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into(), page2_id.into()],
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save 2-page PDF");
    (out, expected_raster_blake3)
}

#[test]
fn inspection_to_figure_model_maps_artboards_pasteboard_symbol_type3_roles_and_provenance() {
    let (pdf_bytes, expected_blake3) = build_two_page_wave2_pdf();
    let inspection = inspect_pdf_bytes(&pdf_bytes).expect("inspect 2-page PDF");
    let model = inspection_to_figure_model(&inspection, &pdf_bytes);

    assert_eq!(model.source, ModelSource::PdfFallback);
    assert_eq!(model.artboards.len(), 2);
    assert!((model.artboards[0].width_mm().value() - 89.0).abs() < 0.05);
    assert!((model.artboards[1].width_mm().value() - 183.0).abs() < 0.05);
    assert_eq!(
        model.artboards[1].variant_hint,
        Some(ArtboardVariantHint::ExtendedData),
        "Page 2 heading 'Extended Data Fig. 1' should infer ExtendedData variant hint"
    );

    // 1. Pasteboard scratch text & stroke must be tagged `Placement::Pasteboard` and excluded by `active_*`
    let scratch_text = model
        .texts
        .iter()
        .find(|t| t.content.contains("ScratchPasteboard"))
        .expect("pasteboard text");
    assert_eq!(scratch_text.placement, Placement::Pasteboard);
    assert!(
        model
            .active_texts(None)
            .all(|t| !t.content.contains("ScratchPasteboard"))
    );
    assert!(
        model
            .strokes
            .iter()
            .any(|s| s.placement == Placement::Pasteboard)
    );
    assert!(
        model
            .strokes
            .iter()
            .any(|s| s.placement == Placement::ClippingRisk(0)),
        "boundary-crossing stroke must be tagged ClippingRisk(0)"
    );

    // 2. Symbol font detection & Unicode transcoding guard (`10 mM` -> `10 μM`)
    let sym_run = model
        .texts
        .iter()
        .find(|t| t.encoding_class == FontEncodingClass::AdobeSymbol)
        .expect("Adobe Symbol text run");
    assert_eq!(sym_run.font_family, "Symbol");
    let transcoded = transcode_to_unicode(&sym_run.content, sym_run.encoding_class);
    assert_eq!(transcoded, "10 \u{03BC}M");

    // 3. Type 3 font detection
    let t3_run = model
        .texts
        .iter()
        .find(|t| t.is_type3_font)
        .expect("Type 3 text run");
    assert_eq!(t3_run.content, "T3");

    // 4. CTM scaling (25% of 10 pt = 2.5 pt)
    let tiny_run = model
        .texts
        .iter()
        .find(|t| t.content.contains("TinySubpanel"))
        .expect("25% scaled subpanel text");
    assert!((tiny_run.effective_size.value() - 2.5).abs() < 0.05);

    // 5. Heuristic TextRole classification (PanelLabel, TickLabel, AxisTitle, Annotation)
    let panel_lbl = model
        .texts
        .iter()
        .find(|t| t.content.trim() == "a")
        .expect("panel label 'a'");
    assert_eq!(panel_lbl.role, TextRole::PanelLabel);

    let tick_neg = model
        .texts
        .iter()
        .find(|t| t.content.trim() == "-5")
        .expect("tick '-5'");
    assert_eq!(tick_neg.role, TextRole::TickLabel);

    let rotated_title = model
        .texts
        .iter()
        .find(|t| t.content.contains("Signal"))
        .expect("rotated Y-axis title");
    assert_eq!(rotated_title.role, TextRole::AxisTitle);
    assert!((rotated_title.effective_size.value() - 6.5).abs() < 0.05);

    let stars = model
        .texts
        .iter()
        .find(|t| t.content.trim() == "***")
        .expect("significance annotation");
    assert_eq!(stars.role, TextRole::Annotation);

    // 6. Raster blake3 provenance + conservative DataImage class
    assert_eq!(model.rasters.len(), 1);
    let ras = &model.rasters[0];
    assert_eq!(ras.blake3_hex, expected_blake3);
    assert!((ras.effective_ppi.value() - 300.0).abs() < 0.5);
    assert_eq!(ras.class, RasterClass::DataImage);
    assert!(!ras.class.is_trace_candidate());

    // 7. Detected Panels across both artboards
    assert!(
        model.panels.len() >= 2,
        "expected detected panels across both pages, got {}",
        model.panels.len()
    );
    assert_eq!(model.panels[0].label.as_deref(), Some("a"));
}

#[tokio::test]
async fn finish_pdf_and_rasterize_produces_verified_pdf_lzw_tiff_png_and_provenance() {
    let (pdf_bytes, expected_blake3) = build_two_page_wave2_pdf();
    let tmp_dir = tempfile::tempdir().expect("tempdir");

    let mut opts = FinishPdfOptions::new(tmp_dir.path(), "Fig1_final");
    opts.source_label = "Fig1.ai".to_string();
    // CMYK output was removed: asking for it is refused before anything is written.
    opts.target_color_mode = ColorMode::Cmyk;
    let refused = finish_pdf_and_rasterize(&pdf_bytes, &opts).await;
    assert!(refused.is_err_and(|e| e.to_string().contains("CMYK output is not supported")));
    assert_eq!(std::fs::read_dir(tmp_dir.path()).expect("dir").count(), 0);
    opts.target_color_mode = ColorMode::Rgb;
    opts.dpi = 300.0;
    opts.export_pdf = true;
    opts.export_tiff = true;
    opts.export_png = true;
    opts.max_file_size_mb = Some(25.0);
    opts.profile_id = Some("nature".to_string());

    let outcome = finish_pdf_and_rasterize(&pdf_bytes, &opts)
        .await
        .expect("finish_pdf_and_rasterize succeeds");

    // Verify exported PDF & lopdf verification
    let pdf_ver = outcome.pdf_verification.expect("PDF verification present");
    assert!(pdf_ver.within_size_cap);
    assert!(outcome.pdf_output_path.expect("PDF path").is_file());

    // Verify exported RGB LZW Predictor=2 TIFF
    let tiff_path = outcome.tiff_output_path.expect("TIFF path");
    let tiff_rep = outcome.tiff_report.expect("TIFF report");
    assert_eq!(tiff_rep.predictor, 2);
    assert_eq!(tiff_rep.compression, "LZW");
    let f = std::fs::File::open(&tiff_path).expect("open finished TIFF");
    let mut dec = TiffDecoder::new(f).expect("decode finished TIFF");
    assert_eq!(dec.get_tag_u32(Tag::Compression).expect("LZW"), 5);
    assert_eq!(dec.get_tag_u32(Tag::Predictor).expect("Predictor=2"), 2);
    assert_eq!(dec.get_tag_u32(Tag::SamplesPerPixel).expect("RGB 3ch"), 3);

    // Verify PNG output
    assert!(outcome.png_output_path.expect("PNG path").is_file());

    // Verify cryptographic ProvenanceManifest on disk & in memory
    assert!(outcome.provenance_path.is_file());
    assert!(outcome.provenance.verify_research_integrity().is_ok());
    assert_eq!(outcome.provenance.rasters.len(), 1);
    assert_eq!(
        outcome.provenance.rasters[0].initial_blake3_hex,
        expected_blake3
    );
    assert_eq!(
        outcome.provenance.rasters[0].export_blake3_hex,
        expected_blake3
    );
    assert!(outcome.provenance.rasters[0].raw_pixels_unmodified);
}
