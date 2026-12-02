//! Line reconstruction: Illustrator and other PDF writers
//! store a line of text as many short runs, often one per glyph. The pieces must be joined
//! back into the line a reader sees before any rule looks at them.

use figmend_model::{FigureModel, TextRun, assign_text_line_ids};
use serde_json::json;

const MM_PER_PT: f64 = 25.4 / 72.0;

/// A horizontal 7 pt run whose ink box starts at `x_mm` and is `w_mm` wide, baseline `y_pt`.
fn piece(text: &str, x_mm: f64, w_mm: f64, baseline_pt: f64) -> TextRun {
    run(text, x_mm, w_mm, baseline_pt, 7.0, [7.0, 0.0, 0.0, 7.0])
}

fn run(text: &str, x_mm: f64, w_mm: f64, baseline_pt: f64, size: f64, lin: [f64; 4]) -> TextRun {
    let top_mm = baseline_pt * MM_PER_PT - 1.8;
    serde_json::from_value(json!({
        "content": text,
        "font_family": "Arial",
        "postscript_name": "ABCDEF+ArialMT",
        "local_size": size,
        "effective_size": size,
        "transform": [lin[0], lin[1], lin[2], lin[3], x_mm / MM_PER_PT, baseline_pt],
        "bounds": { "left": x_mm, "top": top_mm, "right": x_mm + w_mm, "bottom": top_mm + 1.8 },
        "placement": { "kind": "on_artboard", "artboard_index": 0 },
    }))
    .expect("TextRun from JSON")
}

fn model_with(texts: Vec<TextRun>) -> FigureModel {
    let mut model: FigureModel = serde_json::from_value(json!({
        "artboards": [{
            "index": 0,
            "name": "Page 1",
            "rect": { "left": 0.0, "top": 0.0, "right": 210.0, "bottom": 297.0 },
        }],
        "texts": [],
        "strokes": [],
        "rasters": [],
        "colors": [],
        "document_color_mode": "rgb",
        "panels": [],
        "fingerprint": { "artboard_count": 1, "item_count": 0 },
        "source": "pdf_fallback",
    }))
    .expect("FigureModel from JSON");
    model.texts = texts;
    model
}

#[test]
fn glyph_by_glyph_pieces_are_rebuilt_into_one_line() {
    // "High MHC-I" exactly as Illustrator wrote it in a real figure: eight pieces, with the
    // word space inside one of them.
    let mut texts = vec![
        piece("H", 135.34, 1.39, 380.0),
        piece("i", 136.98, 0.22, 380.0),
        piece("gh ", 137.34, 2.40, 380.0),
        piece("M", 140.57, 1.69, 380.0),
        piece("H", 142.53, 1.39, 380.0),
        piece("C", 144.14, 1.56, 380.0),
        piece("-", 145.77, 0.67, 380.0),
        piece("I", 146.64, 0.23, 380.0),
        // the next label sits on the line below
        piece("21.0", 138.94, 4.61, 386.2),
    ];
    assign_text_line_ids(&mut texts);
    let model = model_with(texts);

    let lines = model.text_lines(Some(0));
    let contents: Vec<&str> = lines.iter().map(|l| l.run.content.as_str()).collect();
    assert_eq!(contents, ["High MHC-I", "21.0"]);
    assert!(lines[0].is_split());
    assert_eq!(lines[0].run_indices, (0..8).collect::<Vec<_>>());
    assert!(!lines[1].is_split());

    // The joined line spans all of its pieces.
    assert!((lines[0].run.bounds.left.value() - 135.34).abs() < 1e-9);
    assert!((lines[0].run.bounds.right.value() - 146.87).abs() < 1e-9);

    assert!(model.is_piece_of_split_line(&model.texts[3]));
    assert!(!model.is_piece_of_split_line(&model.texts[8]));
}

#[test]
fn a_word_gap_without_a_space_character_gets_a_space() {
    // "WT" then "KO" 0.35 em apart with no space glyph in either piece.
    let em_mm = 7.0 * MM_PER_PT;
    let mut texts = vec![
        piece("WT", 20.0, 3.7, 100.0),
        piece("KO", 20.0 + 3.7 + 0.35 * em_mm, 3.6, 100.0),
    ];
    assign_text_line_ids(&mut texts);
    let model = model_with(texts);
    let lines = model.text_lines(None);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].run.content, "WT KO");
}

#[test]
fn separate_labels_are_not_joined() {
    let mut texts = vec![
        // tick labels on one baseline, far apart
        piece("0", 20.0, 1.2, 100.0),
        piece("20", 40.0, 2.7, 100.0),
        // a big panel letter further along the same baseline
        run("A", 60.0, 5.0, 100.0, 24.0, [24.0, 0.0, 0.0, 24.0]),
        // the line below, starting right under the previous text
        piece("Time", 62.0, 6.0, 108.4),
        // adjacent, but a Symbol-encoded piece: kept apart so the Symbol rule still sees it
        {
            let mut t = piece("m", 68.3, 1.9, 108.4);
            t.postscript_name = Some("ABCDEF+SymbolMT".to_owned());
            t.encoding_class = figmend_model::FontEncodingClass::AdobeSymbol;
            t
        },
    ];
    assign_text_line_ids(&mut texts);
    let model = model_with(texts);
    assert_eq!(model.text_lines(None).len(), 5);
}

#[test]
fn superscripts_and_mixed_weights_stay_in_their_line() {
    // "TME antitumor-specific CD8" + raised, smaller "+" + " T cells" in a real figure: three
    // runs, one visual line. Resizing them one at a time pulls the line apart, so they must be
    // seen (and reported) as a single split line.
    let bold = [12.0, 0.0, 0.0, 12.0];
    let mut cd8 = run("TME antitumor-specific CD8", 11.3, 56.17, 400.0, 12.0, bold);
    cd8.postscript_name = Some("ABCDEF+Arial-BoldMT".to_owned());
    let mut plus = run("+", 67.6, 1.3, 395.5, 7.0, [7.0, 0.0, 0.0, 7.0]);
    plus.postscript_name = Some("ABCDEF+Arial-BoldMT".to_owned());
    let mut cells = run(" T cells", 69.1, 14.15, 400.0, 12.0, bold);
    cells.postscript_name = Some("ABCDEF+Arial-BoldMT".to_owned());
    // a regular-weight piece continuing a bold one on the same baseline
    let regular = run("/", 83.4, 1.2, 400.0, 12.0, bold);

    let mut texts = vec![cd8, plus, cells, regular];
    assign_text_line_ids(&mut texts);
    let model = model_with(texts);
    let lines = model.text_lines(None);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].run.content, "TME antitumor-specific CD8+ T cells/");
    assert!(lines[0].is_split());
    // The line is judged by its first piece, so the small superscript is not a size violation.
    assert!((lines[0].run.effective_size.value() - 12.0).abs() < 1e-9);
}

#[test]
fn rotated_axis_titles_are_rebuilt_along_their_own_direction() {
    // A y-axis title reading bottom to top: direction (0, -1) in y-down page space, so each
    // glyph sits above the previous one and all share one x origin.
    let size = 9.83;
    let lin = [0.0, -size, size, 0.0];
    let mut texts = Vec::new();
    let mut y_mm = 198.93;
    for (ch, h_mm) in [("F", 1.67), ("r", 0.98), ("e", 1.66), ("q", 1.56)] {
        let top = y_mm - h_mm;
        let t: TextRun = serde_json::from_value(json!({
            "content": ch,
            "font_family": "Arial",
            "postscript_name": "ABCDEF+ArialMT",
            "local_size": size,
            "effective_size": size,
            "transform": [lin[0], lin[1], lin[2], lin[3], 70.0, y_mm / MM_PER_PT],
            "bounds": { "left": 23.4, "top": top, "right": 25.9, "bottom": y_mm },
            "placement": { "kind": "on_artboard", "artboard_index": 0 },
        }))
        .expect("TextRun");
        texts.push(t);
        y_mm = top - 0.1;
    }
    assign_text_line_ids(&mut texts);
    let model = model_with(texts);
    let lines = model.text_lines(None);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].run.content, "Freq");
}

#[test]
fn runs_without_a_line_id_stay_whole() {
    // Sources that hand over whole text frames (the Illustrator bridge) never set `line_id`.
    let model = model_with(vec![
        piece("Time (s)", 20.0, 10.0, 100.0),
        piece("a", 31.0, 1.2, 100.0),
    ]);
    let lines = model.text_lines(None);
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|l| !l.is_split()));
}
