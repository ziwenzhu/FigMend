#![deny(clippy::print_stdout)]

use std::path::Path;
use std::time::Duration;

use figmend_pdf::{
    AiCompatibility, GhostscriptJob, GsColorStrategy, Matrix2D, PdfColorSpace, PdfError,
    PdfFontSource, PdfFontSubtype, PdfRenderOptions, TiffExportOptions, VectorFillStyle,
    VectorLineCap, VectorLineJoin, VectorPathPrimitive, VectorPathSegment, VectorPdfBuilder,
    VectorStrokeStyle, VectorTextAnchor, VectorTextPrimitive, apply_pdf_backend_ops_with_fonts,
    build_ghostscript_args, build_minimal_truetype_font_for_chars, detect_ai_compatibility,
    encode_png_with_dpi, encode_tiff_with_options, export_tiff_file, inspect_pdf_bytes,
    inspection_to_figure_model, mm_to_pt, probe_ghostscript, probe_ghostscript_with_binary,
    render_pdf_page, split_subset_font_name, validate_console_ghostscript_binary,
};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tiff::decoder::Decoder as TiffDecoder;
use tiff::tags::Tag;

/// Synthesize a minimal valid OpenType/TrueType binary (`sfnt` `0x00010000`) with exact
/// big-endian tables (`head`, `hhea`, `maxp`, `OS/2`, `name`, `cmap`, `post`, `loca`, `glyf`, `hmtx`)
/// so both `ttf-parser` and `hayro-font` (`skrifa`) parse it cleanly with zero external fixture files.
fn build_minimal_valid_truetype_font(family: &str, postscript: &str, upem: u16) -> Vec<u8> {
    fn pad4(mut v: Vec<u8>) -> Vec<u8> {
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
        v
    }
    fn checksum(bytes: &[u8]) -> u32 {
        let mut sum = 0u32;
        for chunk in bytes.chunks(4) {
            let mut b = [0u8; 4];
            b[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(b));
        }
        sum
    }

    // 2 glyphs: 0 = .notdef (empty), 1 = 'A' (simple triangle contour so outline bbox is non-empty)
    // glyf glyph 0: empty (0 bytes in loca), glyph 1: simple contour
    let mut glyf = Vec::new();
    // Glyph 1 at offset 0: numberOfContours = 1, xMin = 50, yMin = 0, xMax = 550, yMax = 700
    glyf.extend_from_slice(&1i16.to_be_bytes());
    glyf.extend_from_slice(&50i16.to_be_bytes());
    glyf.extend_from_slice(&0i16.to_be_bytes());
    glyf.extend_from_slice(&550i16.to_be_bytes());
    glyf.extend_from_slice(&700i16.to_be_bytes());
    // endPtsOfContours[0] = 2 (3 points)
    glyf.extend_from_slice(&2u16.to_be_bytes());
    // instructionLength = 0
    glyf.extend_from_slice(&0u16.to_be_bytes());
    // flags: 3 on-curve points (0x01)
    glyf.extend_from_slice(&[0x01, 0x01, 0x01]);
    // xCoordinates (deltas, 16-bit): 50, +500 (=550), -250 (=300)
    glyf.extend_from_slice(&50i16.to_be_bytes());
    glyf.extend_from_slice(&500i16.to_be_bytes());
    glyf.extend_from_slice(&(-250i16).to_be_bytes());
    // yCoordinates (deltas, 16-bit): 0, +0 (=0), +700 (=700)
    glyf.extend_from_slice(&0i16.to_be_bytes());
    glyf.extend_from_slice(&0i16.to_be_bytes());
    glyf.extend_from_slice(&700i16.to_be_bytes());
    while !glyf.len().is_multiple_of(2) {
        glyf.push(0);
    }
    let g1_len = glyf.len() as u16;

    // short loca (indexToLocFormat = 0): offsets divided by 2 for 2 glyphs (3 entries)
    // glyph 0: 0..0 (empty), glyph 1: 0..g1_len
    let mut loca = Vec::new();
    loca.extend_from_slice(&0u16.to_be_bytes());
    loca.extend_from_slice(&0u16.to_be_bytes());
    loca.extend_from_slice(&(g1_len / 2).to_be_bytes());

    // head (54 bytes)
    let mut head = Vec::with_capacity(54);
    head.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
    head.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // fontRevision
    head.extend_from_slice(&0u32.to_be_bytes()); // checkSumAdjustment
    head.extend_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head.extend_from_slice(&0x000Bu16.to_be_bytes()); // flags
    head.extend_from_slice(&upem.to_be_bytes()); // unitsPerEm
    head.extend_from_slice(&0i64.to_be_bytes()); // created
    head.extend_from_slice(&0i64.to_be_bytes()); // modified
    head.extend_from_slice(&0i16.to_be_bytes()); // xMin
    head.extend_from_slice(&0i16.to_be_bytes()); // yMin
    head.extend_from_slice(&600i16.to_be_bytes()); // xMax
    head.extend_from_slice(&750i16.to_be_bytes()); // yMax
    head.extend_from_slice(&0u16.to_be_bytes()); // macStyle (regular)
    head.extend_from_slice(&8u16.to_be_bytes()); // lowestRecPPEM
    head.extend_from_slice(&2i16.to_be_bytes()); // fontDirectionHint
    head.extend_from_slice(&0i16.to_be_bytes()); // indexToLocFormat = 0 (short)
    head.extend_from_slice(&0i16.to_be_bytes()); // glyphDataFormat

    // hhea (36 bytes)
    let mut hhea = Vec::with_capacity(36);
    hhea.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea.extend_from_slice(&800i16.to_be_bytes()); // ascender
    hhea.extend_from_slice(&(-200i16).to_be_bytes()); // descender
    hhea.extend_from_slice(&0i16.to_be_bytes()); // lineGap
    hhea.extend_from_slice(&600u16.to_be_bytes()); // advanceWidthMax
    hhea.extend_from_slice(&0i16.to_be_bytes()); // minLeftSideBearing
    hhea.extend_from_slice(&0i16.to_be_bytes()); // minRightSideBearing
    hhea.extend_from_slice(&550i16.to_be_bytes()); // xMaxExtent
    hhea.extend_from_slice(&1i16.to_be_bytes()); // caretSlopeRise
    hhea.extend_from_slice(&0i16.to_be_bytes()); // caretSlopeRun
    hhea.extend_from_slice(&0i16.to_be_bytes()); // caretOffset
    hhea.extend_from_slice(&[0u8; 8]); // reserved
    hhea.extend_from_slice(&0i16.to_be_bytes()); // metricDataFormat
    hhea.extend_from_slice(&2u16.to_be_bytes()); // numberOfHMetrics = 2

    // maxp v1.0 (32 bytes)
    let mut maxp = Vec::with_capacity(32);
    maxp.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp.extend_from_slice(&2u16.to_be_bytes()); // numGlyphs = 2
    maxp.extend_from_slice(&3u16.to_be_bytes()); // maxPoints
    maxp.extend_from_slice(&1u16.to_be_bytes()); // maxContours
    maxp.extend_from_slice(&[0u8; 22]);

    // hmtx (2 hMetrics = 8 bytes)
    let mut hmtx = Vec::with_capacity(8);
    hmtx.extend_from_slice(&500u16.to_be_bytes()); // glyph 0 advance
    hmtx.extend_from_slice(&0i16.to_be_bytes());
    hmtx.extend_from_slice(&600u16.to_be_bytes()); // glyph 1 advance
    hmtx.extend_from_slice(&50i16.to_be_bytes());

    // OS/2 v0 (78 bytes)
    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&400u16.to_be_bytes()); // usWeightClass = 400 (Normal)
    os2[6..8].copy_from_slice(&5u16.to_be_bytes()); // usWidthClass = 5 (Medium)
    os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes()); // fsSelection = REGULAR

    // post v3.0 (32 bytes, no glyph names needed)
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());

    // cmap: format 4 mapping ASCII 32..=126 -> glyph 1
    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables = 1
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = 3 (Windows)
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = 1 (Unicode BMP)
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset = 12
    // Format 4 subtable (2 segments: 32..=126 and 0xFFFF..=0xFFFF)
    let sub_len: u16 = 32;
    cmap.extend_from_slice(&4u16.to_be_bytes()); // format 4
    cmap.extend_from_slice(&sub_len.to_be_bytes()); // length
    cmap.extend_from_slice(&0u16.to_be_bytes()); // language
    cmap.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 4 (2 segments)
    cmap.extend_from_slice(&4u16.to_be_bytes()); // searchRange
    cmap.extend_from_slice(&1u16.to_be_bytes()); // entrySelector
    cmap.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
    // endCount: [126, 0xFFFF]
    cmap.extend_from_slice(&126u16.to_be_bytes());
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    // startCount: [32, 0xFFFF]
    cmap.extend_from_slice(&32u16.to_be_bytes());
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
    // idDelta: [1 - 32 = -31? Wait: if idRangeOffset == 0, glyph = (c + delta) & 0xFFFF; to map all to non-zero, map 'A'(65) -> 1 via delta = -64, and let's map 65..=90 -> 1? Better: map 'A' (65..=65) -> 1 with delta = -64!]
    cmap.truncate(12); // rebuild clean 2-segment format 4 mapping 65..=90 -> 1? No, delta maps 65->1; let's map 32..=126 via glyphIdArray so EVERY printable ASCII char maps to glyph 1!
    let ascii_count = (126u16 - 32u16 + 1) as usize;
    let f4_len = (32 + ascii_count * 2) as u16;
    cmap.extend_from_slice(&4u16.to_be_bytes());
    cmap.extend_from_slice(&f4_len.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&4u16.to_be_bytes()); // segCountX2
    cmap.extend_from_slice(&4u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&126u16.to_be_bytes()); // endCount[0]
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes()); // endCount[1]
    cmap.extend_from_slice(&0u16.to_be_bytes()); // pad
    cmap.extend_from_slice(&32u16.to_be_bytes()); // startCount[0]
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes()); // startCount[1]
    cmap.extend_from_slice(&0i16.to_be_bytes()); // idDelta[0] = 0
    cmap.extend_from_slice(&1i16.to_be_bytes()); // idDelta[1] = 1
    cmap.extend_from_slice(&4u16.to_be_bytes()); // idRangeOffset[0] = 4 bytes ahead -> glyphIdArray[0]
    cmap.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset[1] = 0
    for _ in 0..ascii_count {
        cmap.extend_from_slice(&1u16.to_be_bytes()); // glyph 1
    }

    // name table (UTF-16BE Windows platformID=3, encodingID=1, languageID=0x0409)
    let fam_u16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let ps_u16: Vec<u8> = postscript
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    let mut name = Vec::new();
    name.extend_from_slice(&0u16.to_be_bytes()); // format 0
    name.extend_from_slice(&2u16.to_be_bytes()); // count = 2
    name.extend_from_slice(&(6u16 + 2 * 12).to_be_bytes()); // stringOffset = 30
    // Record 0: nameID = 1 (Family)
    name.extend_from_slice(&3u16.to_be_bytes());
    name.extend_from_slice(&1u16.to_be_bytes());
    name.extend_from_slice(&0x0409u16.to_be_bytes());
    name.extend_from_slice(&1u16.to_be_bytes());
    name.extend_from_slice(&(fam_u16.len() as u16).to_be_bytes());
    name.extend_from_slice(&0u16.to_be_bytes());
    // Record 1: nameID = 6 (PostScript)
    name.extend_from_slice(&3u16.to_be_bytes());
    name.extend_from_slice(&1u16.to_be_bytes());
    name.extend_from_slice(&0x0409u16.to_be_bytes());
    name.extend_from_slice(&6u16.to_be_bytes());
    name.extend_from_slice(&(ps_u16.len() as u16).to_be_bytes());
    name.extend_from_slice(&(fam_u16.len() as u16).to_be_bytes());
    name.extend_from_slice(&fam_u16);
    name.extend_from_slice(&ps_u16);

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"OS/2", os2),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&128u16.to_be_bytes()); // searchRange
    out.extend_from_slice(&3u16.to_be_bytes()); // entrySelector
    out.extend_from_slice(&32u16.to_be_bytes()); // rangeShift

    let mut offset = 12usize + (tables.len() * 16);
    let mut padded_blobs = Vec::new();
    for (tag, raw) in &tables {
        let len = raw.len() as u32;
        let padded = pad4(raw.clone());
        let csum = checksum(&padded);
        out.extend_from_slice(tag);
        out.extend_from_slice(&csum.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        offset += padded.len();
        padded_blobs.push(padded);
    }
    for blob in padded_blobs {
        out.extend_from_slice(&blob);
    }
    out
}

/// Build a comprehensive programmatic multi-element scientific figure PDF via `lopdf` containing:
/// - Nature single-column `89 mm x 120 mm` MediaBox + `TrimBox` + `ArtBox`
/// - Embedded subset TrueType font (`ABCDEF+ArialMT`), unembedded `/Helvetica`, `/Symbol`, AND a `/Type3` font!
/// - CTM-scaled panel (`0.25x` turning `10 pt` text -> `2.5 pt` and `0.6 pt` stroke -> `0.15 pt`)
/// - 90-degree rotated Y-axis label (`12 pt` at `0.5x` -> `6.0 pt` via 2x2 SVD)
/// - `DeviceRGB`, `DeviceCMYK`, and `ICCBased` (4-channel coated CMYK) color spaces
/// - Embedded `60 x 40` RGB8 XObject raster placed into `0.2 in x 0.13333 in` (`300 PPI` exact!)
/// - Optional Illustrator `PieceInfo` + `%AI9_PrivateDataBegin` stream (`include_ai_private`)
fn build_programmatic_scientific_pdf(include_ai_private: bool) -> (Vec<u8>, Vec<u8>, String) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    // 1. Embedded subset TrueType font (`ABCDEF+ArialMT`)
    let ttf_bytes = build_minimal_valid_truetype_font("Arial", "ArialMT", 1000);
    let mut ff2_stream = Stream::new(
        dictionary! { "Length1" => ttf_bytes.len() as i64 },
        ttf_bytes,
    );
    let _ = ff2_stream.compress();
    let ff2_id = doc.add_object(ff2_stream);

    let fd_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "ABCDEF+ArialMT",
        "Flags" => 32,
        "FontBBox" => vec![0.into(), (-200).into(), 600.into(), 800.into()],
        "ItalicAngle" => 0,
        "Ascent" => 800,
        "Descent" => -200,
        "CapHeight" => 700,
        "StemV" => 80,
        "FontFile2" => ff2_id,
    });

    let f_subset_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "ABCDEF+ArialMT",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => vec![Object::Integer(600); 95],
        "FontDescriptor" => fd_id,
        "Encoding" => "WinAnsiEncoding",
    });

    // 2. Unembedded Type1 Helvetica font
    let f_unembedded_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // 3. Legacy Symbol font
    let f_symbol_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Symbol",
    });

    // 4. Matplotlib-style Type 3 font (`/Subtype /Type3`)
    let charproc_a = Stream::new(
        Dictionary::new(),
        b"600 0 50 0 550 700 d1 50 0 m 550 0 l 300 700 l h f".to_vec(),
    );
    let charproc_a_id = doc.add_object(charproc_a);
    let charproc_b = Stream::new(
        Dictionary::new(),
        b"600 0 50 0 550 700 d1 50 0 500 700 re f".to_vec(),
    );
    let charproc_b_id = doc.add_object(charproc_b);

    let f_type3_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "Name" => "F3",
        "FontBBox" => vec![0.into(), 0.into(), 600.into(), 700.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => dictionary! {
            "A" => charproc_a_id,
            "B" => charproc_b_id,
        },
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![65.into(), Object::Name(b"A".to_vec()), Object::Name(b"B".to_vec())],
        },
        "FirstChar" => 65,
        "LastChar" => 66,
        "Widths" => vec![600.into(), 600.into()],
    });

    // 5. ICCBased CMYK color space
    let mut icc_stream = Stream::new(
        dictionary! {
            "N" => 4,
            "Alternate" => "DeviceCMYK",
        },
        vec![0u8; 256],
    );
    let _ = icc_stream.compress();
    let icc_stream_id = doc.add_object(icc_stream);
    let icc_cs_id = doc.add_object(Object::Array(vec![
        Object::Name(b"ICCBased".to_vec()),
        Object::Reference(icc_stream_id),
    ]));

    // 6. Programmatic 60x40 RGB8 raster image XObject
    let img_w = 60u32;
    let img_h = 40u32;
    let mut raw_rgb = Vec::with_capacity((img_w * img_h * 3) as usize);
    for y in 0..img_h {
        for x in 0..img_w {
            raw_rgb.push(((x * 4) & 0xFF) as u8);
            raw_rgb.push(((y * 6) & 0xFF) as u8);
            raw_rgb.push(180u8);
        }
    }
    let expected_blake3 = blake3::hash(&raw_rgb).to_hex().to_string();

    let mut img_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(img_w),
            "Height" => i64::from(img_h),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        raw_rgb.clone(),
    );
    let _ = img_stream.compress();
    let img_id = doc.add_object(img_stream);

    // 7. Page content stream:
    // - Draw filled blue header banner + 0.5 pt axis box
    // - Scaled panel (`0.25x`): 10 pt text -> 2.5 pt effective; 0.6 pt stroke -> 0.15 pt effective
    // - Rotated 90 deg (`0 0.5 -0.5 0`): 12 pt text -> 6.0 pt effective (rotation-invariant SVD!)
    // - Type 3 text `(AB)` at 9 pt
    // - Placed raster XObject `60x40` into `14.4 pt x 9.6 pt` (`0.2 in x 0.13333 in` => 300 PPI!)
    // - DeviceCMYK stroke operator `K`
    let content_ops = concat!(
        "0.1 0.3 0.8 rg 15 280 120 25 re f\n",
        "0 0 0 RG 0.5 w 15 200 180 70 re S\n",
        "0.8 0.1 0.1 0.0 K 1.0 w 15 190 m 195 190 l S\n",
        "q 0.25 0 0 0.25 20 100 cm\n",
        "  0 0 0 rg BT /F1 10 Tf 0 0 Td (ScaledPlot) Tj ET\n",
        "  0.2 0.6 0.2 RG 0.6 w 0 -10 m 160 -10 l S\n",
        "Q\n",
        "q 0 0.5 -0.5 0 210 100 cm\n",
        "  0 0 0 rg BT /F2 12 Tf 0 0 Td (RotatedAxis) Tj ET\n",
        "Q\n",
        "0 0 0 rg BT /F3 9 Tf 20 60 Td (AB) Tj ET\n",
        "q 14.4 0 0 9.6 30 20 cm /Im0 Do Q\n"
    );
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        content_ops.as_bytes().to_vec(),
    ));

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => f_subset_id,
            "F2" => f_unembedded_id,
            "F3" => f_type3_id,
            "F4" => f_symbol_id,
        },
        "ColorSpace" => dictionary! {
            "CS_CMYK" => icc_cs_id,
        },
        "XObject" => dictionary! {
            "Im0" => img_id,
        },
    });

    let w_pt = mm_to_pt(89.0) as f32;
    let h_pt = mm_to_pt(120.0) as f32;
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "CropBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "TrimBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "ArtBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "Contents" => content_id,
        "Resources" => resources_id,
    };

    if include_ai_private {
        let ai_priv_stream = Stream::new(
            Dictionary::new(),
            b"%AI9_PrivateDataBegin\n%%Creator: Adobe Illustrator(R) 28.0\n%AI5_BeginLayer\n"
                .to_vec(),
        );
        let ai_priv_id = doc.add_object(ai_priv_stream);
        page_dict.set(
            "PieceInfo",
            dictionary! {
                "Illustrator" => dictionary! {
                    "LastModified" => "D:20261122180000Z",
                    "Private" => dictionary! {
                        "CreatorVersion" => 28,
                        "AIPrivateData1" => ai_priv_id,
                    }
                }
            },
        );
    }

    let page_id = doc.add_object(page_dict);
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

    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).expect("save synthetic PDF");

    (pdf_bytes, raw_rgb, expected_blake3)
}

#[test]
fn inspect_multi_element_pdf_extracts_boxes_fonts_type3_ctm_strokes_and_blake3_raster() {
    let (pdf_bytes, _raw_rgb, expected_blake3) = build_programmatic_scientific_pdf(false);
    let report = inspect_pdf_bytes(&pdf_bytes).expect("inspect synthetic PDF");

    assert_eq!(report.ai_compatibility, AiCompatibility::PlainPdf);
    assert_eq!(report.pages.len(), 1);

    // Verify MediaBox, CropBox, TrimBox, ArtBox in mm (Nature single column 89 x 120 mm)
    let p0 = &report.pages[0];
    assert!((p0.media_box_mm.width_mm - 89.0).abs() < 0.02);
    assert!((p0.media_box_mm.height_mm - 120.0).abs() < 0.02);
    assert!(p0.trim_box_mm.is_some());
    assert!(p0.art_box_mm.is_some());

    // Verify font extraction: subset tag, ttf-parser metrics, unembedded font, Symbol, & Type 3!
    assert!(report.has_type3_fonts, "must detect /Subtype /Type3 font");
    assert!(
        report.has_unembedded_fonts,
        "must detect unembedded Helvetica"
    );

    let subset_font = report
        .fonts
        .iter()
        .find(|f| f.base_font == "ABCDEF+ArialMT")
        .expect("subset TrueType font");
    assert_eq!(subset_font.subset_tag.as_deref(), Some("ABCDEF"));
    assert_eq!(subset_font.stripped_name, "ArialMT");
    assert!(subset_font.embedded);
    assert_eq!(subset_font.subtype, PdfFontSubtype::TrueType);
    let metrics = subset_font
        .embedded_metrics
        .as_ref()
        .expect("ttf-parser embedded metrics");
    assert_eq!(metrics.units_per_em, 1000);
    assert_eq!(metrics.family_name.as_deref(), Some("Arial"));

    let type3_font = report
        .fonts
        .iter()
        .find(|f| f.is_type3)
        .expect("Type 3 font entry");
    assert_eq!(type3_font.subtype, PdfFontSubtype::Type3);

    let sym_font = report
        .fonts
        .iter()
        .find(|f| f.stripped_name == "Symbol")
        .expect("Symbol font entry");
    assert!(sym_font.is_symbol_or_dingbats);

    // Verify color spaces: DeviceRGB, DeviceCMYK, and 4-channel ICCBased
    assert!(report.color_spaces.contains(&PdfColorSpace::DeviceRGB));
    assert!(report.color_spaces.contains(&PdfColorSpace::DeviceCMYK));
    assert!(
        report
            .color_spaces
            .iter()
            .any(|cs| matches!(cs, PdfColorSpace::ICCBased { channels: 4, .. }))
    );

    // Verify CTM-scaled & rotated text runs!
    let scaled_run = report
        .texts
        .iter()
        .find(|t| t.text.contains("ScaledPlot"))
        .expect("25% scaled text run");
    assert!(
        (scaled_run.effective_size_pt - 2.5).abs() < 0.05,
        "10 pt text inside 0.25x CTM must have effective size 2.5 pt, got {}",
        scaled_run.effective_size_pt
    );

    let rotated_run = report
        .texts
        .iter()
        .find(|t| t.text.contains("RotatedAxis"))
        .expect("90-deg rotated text run");
    assert!(
        (rotated_run.effective_size_pt - 6.0).abs() < 0.05,
        "12 pt text rotated 90 deg at 0.5x must have rotation-invariant effective size 6.0 pt, got {}",
        rotated_run.effective_size_pt
    );
    assert!((rotated_run.anisotropy_ratio - 1.0).abs() < 1e-4);

    let t3_run = report
        .texts
        .iter()
        .find(|t| t.is_type3)
        .expect("Type 3 glyph run");
    assert_eq!(t3_run.text, "AB");
    assert!((t3_run.effective_size_pt - 9.0).abs() < 0.05);

    // Verify strokes: 0.5 pt, 1.0 pt, and 0.6 * 0.25 = 0.15 pt thin scaled stroke (and ZERO Type 3 charproc strokes!)
    assert_eq!(
        report.strokes.len(),
        3,
        "Type 3 glyph fills/strokes must not pollute page strokes"
    );
    let thin_stroke = report
        .strokes
        .iter()
        .find(|s| (s.effective_width_pt - 0.15).abs() < 0.01)
        .expect("0.15 pt CTM-scaled thin stroke");
    assert!((thin_stroke.local_width_pt - 0.6).abs() < 0.01);

    // Verify XObject raster dimensions, CTM effective PPI (300.0), and cryptographic blake3 hash!
    assert_eq!(report.rasters.len(), 1);
    let ras = &report.rasters[0];
    assert_eq!(ras.raw_width_px, 60);
    assert_eq!(ras.raw_height_px, 40);
    assert_eq!(ras.blake3_pixel_hash, expected_blake3);
    assert!(
        (ras.effective_ppi_min - 300.0).abs() < 0.5,
        "60x40 px in 14.4x9.6 pt (0.2x0.1333 in) must be 300 PPI, got {}",
        ras.effective_ppi_min
    );
}

#[test]
fn ai_private_stream_detection_distinguishes_pdf_compatible_from_private_only_ai() {
    let (ai_pdf_bytes, _, _) = build_programmatic_scientific_pdf(true);
    let compat = detect_ai_compatibility(&ai_pdf_bytes);
    assert!(
        matches!(
            compat,
            AiCompatibility::PdfCompatibleAi {
                has_piece_info: true,
                ..
            }
        ),
        "expected PdfCompatibleAi, got {compat:?}"
    );
    let inspected =
        inspect_pdf_bytes(&ai_pdf_bytes).expect("PDF-compatible .ai inspects headlessly");
    assert_eq!(inspected.pages.len(), 1);

    // Non-PDF-compatible `.ai` (saved with "Create PDF Compatible File" unchecked)
    let non_pdf_ai = b"%!PS-Adobe-3.0\n%%Creator: Adobe Illustrator(R) 28.0\n%AI9_PrivateDataBegin\n%AI12_CompressedData\n";
    assert!(matches!(
        detect_ai_compatibility(non_pdf_ai),
        AiCompatibility::NeedsIllustratorOrVc { .. }
    ));
    let err = inspect_pdf_bytes(non_pdf_ai).expect_err("non-PDF .ai must require Illustrator/VC");
    assert!(matches!(err, PdfError::NeedsIllustratorOrVc { .. }));
}

#[test]
fn hayro_renders_supersampled_preview_and_print_dpi_rgba() {
    let (pdf_bytes, _, _) = build_programmatic_scientific_pdf(false);

    let preview = render_pdf_page(
        &pdf_bytes,
        &PdfRenderOptions {
            page_index: 0,
            target_width_px: Some(400),
            dpi: 150.0,
            supersample: 2,
            opaque_white_bg: true,
        },
    )
    .expect("hayro supersampled preview render");

    assert_eq!(preview.width_px, 400);
    // Aspect ratio 120 / 89 * 400 ~= 539 px
    assert!((preview.height_px as i32 - 539).abs() <= 2);
    assert_eq!(
        preview.rgba8.len(),
        (preview.width_px * preview.height_px * 4) as usize
    );

    // Confirm non-white rendered ink pixels exist (blue banner, strokes, text, raster)
    let non_white = preview
        .rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 245 || px[1] < 245 || px[2] < 245)
        .count();
    assert!(
        non_white > 500,
        "rendered preview should contain visible figure content, got {non_white} non-white pixels"
    );

    let png = preview.to_png_bytes().expect("encode rendered preview PNG");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn tiff_lzw_predictor2_rgb_tags_and_size_cap() {
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let w = 240u32;
    let h = 180u32;

    // Smooth scientific gradient + crisp grid lines (highly compressible with Predictor = 2!)
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            if x % 40 == 0 || y % 40 == 0 {
                rgb.extend_from_slice(&[20, 20, 20]);
            } else {
                rgb.push(((x * 255) / w) as u8);
                rgb.push(((y * 255) / h) as u8);
                rgb.push(220);
            }
        }
    }
    let raw_uncompressed_bytes = rgb.len() as u64;

    // 1. RGB LZW Predictor=2 TIFF at 600 DPI
    let rgb_tiff_path = tmp_dir.path().join("fig1_rgb.tiff");
    let rgb_opts = TiffExportOptions {
        dpi: 600.0,
        max_file_size_mb: Some(10.0),
        enforce_size_cap: true,
        ..TiffExportOptions::default()
    };
    let rgb_rep =
        export_tiff_file(&rgb_tiff_path, w, h, &rgb, false, &rgb_opts).expect("export RGB TIFF");
    assert_eq!(rgb_rep.predictor, 2);
    assert_eq!(rgb_rep.compression, "LZW");
    assert!(rgb_rep.within_size_cap);
    assert!(
        rgb_rep.bytes_written < raw_uncompressed_bytes / 3,
        "LZW + Predictor=2 should compress smooth gradient strongly ({} vs {})",
        rgb_rep.bytes_written,
        raw_uncompressed_bytes
    );

    // Verify actual TIFF IFD tags via `tiff::decoder::Decoder`
    {
        let f = std::fs::File::open(&rgb_tiff_path).expect("open RGB TIFF");
        let mut dec = TiffDecoder::new(f).expect("TIFF decoder");
        assert_eq!(dec.dimensions().expect("dims"), (w, h));
        assert_eq!(
            dec.get_tag_u32(Tag::Compression).expect("Compression tag"),
            5,
            "Tag::Compression must be 5 (LZW)"
        );
        assert_eq!(
            dec.get_tag_u32(Tag::Predictor).expect("Predictor tag"),
            2,
            "Tag::Predictor must be 2 (Horizontal differencing)"
        );
        assert_eq!(
            dec.get_tag_u32(Tag::ResolutionUnit)
                .expect("ResolutionUnit tag"),
            2,
            "Tag::ResolutionUnit must be 2 (Inch)"
        );
        let xres = dec.get_tag_u32_vec(Tag::XResolution).expect("XResolution");
        let yres = dec.get_tag_u32_vec(Tag::YResolution).expect("YResolution");
        assert_eq!(xres[0] / xres[1], 600);
        assert_eq!(yres[0] / yres[1], 600);
    }

    // 3. Verify `max_file_size_mb` cap enforcement triggers `PdfError::FileSizeExceeded`
    let tiny_cap_opts = TiffExportOptions {
        dpi: 600.0,
        max_file_size_mb: Some(0.000_01),
        enforce_size_cap: true,
        ..TiffExportOptions::default()
    };
    let size_err = encode_tiff_with_options(w, h, &rgb, false, &tiny_cap_opts)
        .expect_err("must reject TIFF exceeding max_file_size_mb");
    assert!(matches!(size_err, PdfError::FileSizeExceeded { .. }));

    // 4. Verify PNG with pHYs DPI metadata
    let rgba = vec![200u8; 32 * 32 * 4];
    let (png_bytes, png_rep) =
        encode_png_with_dpi(32, 32, &rgba, 600.0, Some(5.0), true).expect("encode PNG with DPI");
    assert!(png_bytes.windows(4).any(|w| w == b"pHYs"));
    assert_eq!(png_rep.dpi, 600.0);
}

#[tokio::test]
async fn ghostscript_probe_and_hardened_cli_guards_behave_safely() {
    // Reject Windows GUI binaries (`gswin64.exe` / `gswin32.exe`)
    assert!(matches!(
        validate_console_ghostscript_binary(Path::new(r"C:\Program Files\gs\bin\gswin64.exe")),
        Err(PdfError::UnsafeGhostscriptGuiBinary(_))
    ));
    assert!(
        validate_console_ghostscript_binary(Path::new(r"C:\Program Files\gs\bin\gswin64c.exe"))
            .is_ok()
    );
    assert!(validate_console_ghostscript_binary(Path::new("/usr/bin/gs")).is_ok());

    // Missing Ghostscript returns `available: false` cleanly without error/panic
    let missing_probe = probe_ghostscript_with_binary(None, Duration::from_secs(2)).await;
    assert!(!missing_probe.available);
    assert!(missing_probe.is_console_safe);

    // Host `probe_ghostscript()` also succeeds whether or not GS is installed
    let host_probe = probe_ghostscript().await;
    assert!(host_probe.is_console_safe);

    // Verify `-dSAFER -dBATCH -dNOPAUSE` and the sRGB conversion flags
    let mut job = GhostscriptJob::new("in.pdf", "out.pdf");
    job.color_strategy = GsColorStrategy::Rgb;
    let args = build_ghostscript_args(&job, Path::new("tmp_out.pdf"));
    assert!(args.contains(&"-dSAFER".to_string()));
    assert!(args.contains(&"-dBATCH".to_string()));
    assert!(args.contains(&"-dNOPAUSE".to_string()));
    assert!(
        !args
            .iter()
            .any(|a| a.contains("PDFX") || a.contains("CMYK"))
    );
    assert!(args.contains(&"-sColorConversionStrategy=sRGB".to_string()));
    assert!(args.contains(&"-dEmbedAllFonts=true".to_string()));

    // Verify matrix SVD & subset font splitter edge cases
    assert_eq!(
        split_subset_font_name("XYZABC+HelveticaNeue-Bold"),
        (Some("XYZABC".to_string()), "HelveticaNeue-Bold".to_string())
    );
    assert_eq!(
        split_subset_font_name("ArialMT"),
        (None, "ArialMT".to_string())
    );
    let m = Matrix2D([0.0, 0.25, -0.5, 0.0, 10.0, 20.0]);
    let (s_min, s_max) = m.singular_values();
    assert!((s_min - 0.25).abs() < 1e-12);
    assert!((s_max - 0.5).abs() < 1e-12);
    assert!(m.is_anisotropic(1.02));
}

#[test]
fn truetype_type0_stamper_adds_panel_labels_transcodes_symbol_mu_and_rewrites_minus_u2212() {
    use figmend_model::{
        ArtboardMm, BackendOp, EffectivePt, FontWeight, OpTarget, Placement, PointMm, TextRole,
    };

    // Build a 1-page scientific PDF with:
    // - 2 panel plot frames (no panel labels yet)
    // - Unembedded `/Type1 /Symbol` text `(10 mM)` (`0x6D` = `'m'` -> `'μ'`)
    // - Unembedded `/Type1 /Helvetica` tick `(-2.5)` (ASCII hyphen `U+002D`)
    // - `/Subtype /Type3` label `(X)`
    // - Embedded 24x24 RGB8 raster XObject whose `blake3` hash must stay untouched
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    let f_helv = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let f_symbol = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Symbol",
    });
    let cp_x = doc.add_object(Stream::new(
        Dictionary::new(),
        b"500 0 40 0 460 700 d1 40 0 420 700 re f".to_vec(),
    ));
    let f_type3 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "Name" => "FT3",
        "FontBBox" => vec![0.into(), 0.into(), 500.into(), 700.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => dictionary! { "X" => cp_x },
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![88.into(), Object::Name(b"X".to_vec())],
        },
        "FirstChar" => 88,
        "LastChar" => 88,
        "Widths" => vec![500.into()],
    });

    let raw_rgb = vec![123u8; 24 * 24 * 3];
    let expected_blake3 = blake3::hash(&raw_rgb).to_hex().to_string();
    let mut img_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 24,
            "Height" => 24,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        raw_rgb,
    );
    let _ = img_stream.compress();
    let img_id = doc.add_object(img_stream);

    let w_pt = mm_to_pt(89.0) as f32;
    let h_pt = mm_to_pt(75.0) as f32;
    let stream_ops = concat!(
        "0 0 0 RG 0.5 w 18 80 95 100 re S\n",
        "0 0 0 RG 0.5 w 135 80 95 100 re S\n",
        "0 0 0 rg BT /FS 6.5 Tf 30 62 Td (10 mM) Tj ET\n",
        "0 0 0 rg BT /FH 6.0 Tf 18 68 Td (-2.5) Tj ET\n",
        "0 0 0 rg BT /FT 7.0 Tf 150 62 Td (X) Tj ET\n",
        "q 5.76 0 0 5.76 145 95 cm /Im0 Do Q\n"
    );
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        stream_ops.as_bytes().to_vec(),
    ));
    let res_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "FH" => f_helv,
            "FS" => f_symbol,
            "FT" => f_type3,
        },
        "XObject" => dictionary! { "Im0" => img_id },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "CropBox" => vec![0.into(), 0.into(), w_pt.into(), h_pt.into()],
        "Contents" => content_id,
        "Resources" => res_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat_id);

    let mut src_pdf = Vec::new();
    doc.save_to(&mut src_pdf).expect("save source PDF");

    let pre_insp = inspect_pdf_bytes(&src_pdf).expect("pre-inspect");
    assert!(pre_insp.has_unembedded_fonts);
    assert!(pre_insp.has_type3_fonts);

    let ops = vec![
        // 1. Transcode `AdobeSymbol` `(10 mM)` -> `"10 μM"` with embedded TrueType `/Type0`
        BackendOp::SetFonts {
            target: OpTarget::Id("pdf_text_0".to_string()),
            font_family: "Arial".to_string(),
            size: Some(EffectivePt::new(6.5)),
            transcoded_text: None,
        },
        // 2. Rewrite `(-2.5)` -> `"−2.5"` (`U+2212`) + embedded TrueType `/Type0`
        BackendOp::SetFonts {
            target: OpTarget::Id("pdf_text_1".to_string()),
            font_family: "Arial".to_string(),
            size: Some(EffectivePt::new(6.5)),
            transcoded_text: None,
        },
        BackendOp::FixMicroTypography {
            target: OpTarget::Id("pdf_text_1".to_string()),
            replacement_text: "\u{2212}2.5".to_string(),
        },
        // 3. Replace Type 3 run `(X)` -> embedded TrueType `/Type0`
        BackendOp::SetFonts {
            target: OpTarget::Id("pdf_text_2".to_string()),
            font_family: "Arial".to_string(),
            size: Some(EffectivePt::new(7.0)),
            transcoded_text: Some("WT".to_string()),
        },
        // 4. Stamp bold 8 pt panel labels `a` and `b` at `+Y`-down mm coordinates
        BackendOp::AddPanelLabels {
            artboard_index: 0,
            labels: vec![
                (
                    "a".to_string(),
                    PointMm::new(ArtboardMm::new(3.0), ArtboardMm::new(4.0)),
                ),
                (
                    "b".to_string(),
                    PointMm::new(ArtboardMm::new(45.0), ArtboardMm::new(4.0)),
                ),
            ],
            font_family: "Arial".to_string(),
            size: EffectivePt::new(8.0),
            bold: true,
        },
    ];

    // Verify with BOTH raw `.ttf` bytes (`CustomTtf`) AND system `fontdb` discovery (`SystemDiscovery`)!
    let custom_reg = build_minimal_truetype_font_for_chars("Arial", "ArialMT", 400, &[]);
    let custom_bold = build_minimal_truetype_font_for_chars("Arial", "Arial-BoldMT", 700, &[]);
    let sources = [
        PdfFontSource::CustomTtf {
            regular: custom_reg,
            bold: Some(custom_bold),
        },
        PdfFontSource::SystemDiscovery,
    ];

    for font_src in &sources {
        let fixed_pdf =
            apply_pdf_backend_ops_with_fonts(&src_pdf, &ops, font_src).expect("apply PDF ops");

        let post = inspect_pdf_bytes(&fixed_pdf).expect("inspect stamped PDF");
        assert!(
            !post.has_unembedded_fonts,
            "all fonts in stamped PDF must be embedded, got {:?}",
            post.fonts
        );
        assert!(
            !post.has_type3_fonts,
            "Type 3 fonts must be eliminated after SetFonts, got {:?}",
            post.fonts
        );
        assert!(!post.fonts.is_empty());
        for f in &post.fonts {
            assert!(
                f.embedded,
                "font {} must have embedded == true",
                f.base_font
            );
            assert!(!f.is_type3);
            assert_eq!(f.subtype, PdfFontSubtype::Type0);
            assert!(f.has_to_unicode, "Type0 font must attach /ToUnicode CMap");
        }

        let extracted_strings: Vec<&str> = post.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(
            extracted_strings.iter().any(|s| s.contains("10 \u{03BC}M")),
            "expected Unicode '10 μM' via /ToUnicode, got {extracted_strings:?}"
        );
        assert!(
            extracted_strings.iter().any(|s| s.contains("\u{2212}2.5")),
            "expected Unicode minus '−2.5' via /ToUnicode, got {extracted_strings:?}"
        );
        assert!(
            extracted_strings.contains(&"a") && extracted_strings.contains(&"b"),
            "expected stamped panel labels 'a' and 'b', got {extracted_strings:?}"
        );
        for tr in &post.texts {
            assert_eq!(
                tr.notdef_count, 0,
                "unexpected .notdef in run {:?}",
                tr.text
            );
        }

        // Verify `FigureModel` sees bold on-artboard `PanelLabel`s and intact XObject `blake3`
        let model = inspection_to_figure_model(&post, &fixed_pdf);
        assert_eq!(model.rasters[0].blake3_hex, expected_blake3);
        let lbl_a = model
            .texts
            .iter()
            .find(|t| t.content == "a")
            .expect("panel label 'a' in FigureModel");
        assert_eq!(lbl_a.role, TextRole::PanelLabel);
        assert_eq!(lbl_a.weight, FontWeight::Bold);
        assert_eq!(lbl_a.placement, Placement::OnArtboard(0));
        assert!((lbl_a.effective_size.value() - 8.0).abs() < 0.1);

        // Verify `hayro` renders the stamped `/Type0` PDF cleanly
        let rendered = render_pdf_page(
            &fixed_pdf,
            &PdfRenderOptions {
                page_index: 0,
                target_width_px: Some(480),
                dpi: 150.0,
                supersample: 2,
                opaque_white_bg: true,
            },
        )
        .expect("hayro renders stamped Type0 PDF");
        let ink_px = rendered
            .rgba8
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 240 || px[1] < 240 || px[2] < 240)
            .count();
        assert!(
            ink_px > 250,
            "expected visible rendered glyphs & strokes, got {ink_px}"
        );
    }
}

#[test]
fn vector_pdf_builder_produces_valid_vector_pdf_with_live_embedded_font_text() {
    let mut builder = VectorPdfBuilder::from_mm(89.0, 65.0);

    // 1. Filled + stroked plot frame with opacity
    builder.add_path(VectorPathPrimitive {
        segments: vec![
            VectorPathSegment::MoveTo([28.0, 18.0]),
            VectorPathSegment::LineTo([225.0, 18.0]),
            VectorPathSegment::LineTo([225.0, 145.0]),
            VectorPathSegment::LineTo([28.0, 145.0]),
            VectorPathSegment::ClosePath,
        ],
        fill: Some(VectorFillStyle {
            rgb: [245, 248, 252],
            opacity: 0.85,
            even_odd: false,
        }),
        stroke: Some(VectorStrokeStyle {
            rgb: [30, 30, 30],
            width_pt: 0.5,
            opacity: 1.0,
            line_cap: VectorLineCap::Square,
            line_join: VectorLineJoin::Miter,
            miter_limit: 4.0,
            dash_array_pt: Vec::new(),
            dash_offset_pt: 0.0,
        }),
        transform: Matrix2D::IDENTITY,
    });

    // 2. Smooth data curve exercising `QuadTo` + `CurveTo` + Okabe–Ito blue stroke
    builder.add_path(VectorPathPrimitive {
        segments: vec![
            VectorPathSegment::MoveTo([35.0, 132.0]),
            VectorPathSegment::QuadTo([90.0, 40.0], [135.0, 88.0]),
            VectorPathSegment::CurveTo([165.0, 118.0], [195.0, 28.0], [218.0, 35.0]),
        ],
        fill: None,
        stroke: Some(VectorStrokeStyle {
            rgb: [0, 114, 178],
            width_pt: 0.85,
            opacity: 0.9,
            line_cap: VectorLineCap::Round,
            line_join: VectorLineJoin::Round,
            miter_limit: 4.0,
            dash_array_pt: vec![3.0, 1.5],
            dash_offset_pt: 0.0,
        }),
        transform: Matrix2D::IDENTITY,
    });

    // 3. Live embedded-TrueType text runs (bold panel label, centered X-axis unit with `μM`,
    // right-aligned `−2.5` tick, and -90 deg rotated Y-axis title with `Δ`)
    let mut panel_a = VectorTextPrimitive::new("a", 8.0, 12.0, "Arial", 8.0);
    panel_a.bold = true;
    builder.add_text(panel_a);

    let mut x_axis =
        VectorTextPrimitive::new("Concentration (10 \u{03BC}M)", 126.5, 166.0, "Arial", 7.0);
    x_axis.anchor = VectorTextAnchor::Middle;
    builder.add_text(x_axis);

    let mut y_tick = VectorTextPrimitive::new("\u{2212}2.5", 24.0, 134.0, "Arial", 6.5);
    y_tick.anchor = VectorTextAnchor::End;
    builder.add_text(y_tick);

    let rot_minus_90 = hayro::kurbo::Affine::translate((12.0, 82.0))
        * hayro::kurbo::Affine::rotate(-std::f64::consts::FRAC_PI_2);
    let mut y_title = VectorTextPrimitive::new("Response (\u{0394}F/F)", 0.0, 0.0, "Arial", 7.0);
    y_title.anchor = VectorTextAnchor::Middle;
    y_title.transform = Matrix2D::from_kurbo(rot_minus_90);
    builder.add_text(y_title);

    let pdf_bytes = builder.build_bytes().expect("build vector PDF bytes");
    assert!(pdf_bytes.starts_with(b"%PDF-1.7"));

    let report = inspect_pdf_bytes(&pdf_bytes).expect("inspect built vector PDF");
    assert_eq!(report.pages.len(), 1);
    assert!((report.pages[0].media_box_mm.width_mm - 89.0).abs() < 0.02);
    assert!((report.pages[0].media_box_mm.height_mm - 65.0).abs() < 0.02);
    assert!(
        !report.has_unembedded_fonts,
        "VectorPdfBuilder fonts must be embedded"
    );
    assert!(
        !report.has_type3_fonts,
        "VectorPdfBuilder must not emit Type3 fonts"
    );
    assert_eq!(report.strokes.len(), 2);

    let texts: Vec<&str> = report.texts.iter().map(|t| t.text.as_str()).collect();
    assert!(texts.contains(&"a"), "missing panel label 'a' in {texts:?}");
    assert!(
        texts.iter().any(|s| s.contains("10 \u{03BC}M")),
        "missing live text '10 μM' in {texts:?}"
    );
    assert!(
        texts.contains(&"\u{2212}2.5"),
        "missing live text '−2.5' in {texts:?}"
    );
    assert!(
        texts.iter().any(|s| s.contains("Response (\u{0394}F/F)")),
        "missing rotated live Y-axis title in {texts:?}"
    );

    let rendered = render_pdf_page(&pdf_bytes, &PdfRenderOptions::default())
        .expect("hayro renders VectorPdfBuilder output");
    assert_eq!(rendered.width_px, 800);
    let non_white = rendered
        .rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        .count();
    assert!(
        non_white > 1000,
        "rendered vector PDF must have crisp visible ink"
    );
}
