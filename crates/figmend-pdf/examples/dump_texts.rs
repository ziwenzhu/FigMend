//! Developer aid: prints every text run the PDF inspector extracts, in content order, so the
//! shape of real-world text (fragmentation, fonts, sizes) can be studied.
//!
//! `cargo run -p figmend-pdf --example dump_texts -- <file.pdf|file.ai> [max_rows]`

use std::io::Write as _;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: dump_texts <file> [max_rows]");
    let max_rows: usize = args
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    let bytes = std::fs::read(&path).expect("read input");
    let report = figmend_pdf::inspect_pdf_bytes(&bytes).expect("inspect");

    let mut err = std::io::stderr().lock();
    let _ = writeln!(
        err,
        "pages={} texts={} strokes={} rasters={}",
        report.pages.len(),
        report.texts.len(),
        report.strokes.len(),
        report.rasters.len()
    );
    for page in &report.pages {
        let _ = writeln!(err, "{page:?}");
    }
    for (i, t) in report.texts.iter().enumerate().take(max_rows) {
        let m = t.ctm.0;
        let _ = writeln!(
            err,
            "{i:5} p{} {:6.2}pt x={:7.2} y={:7.2} w={:6.2} h={:5.2} rot=[{:.2},{:.2}] {:<24} {:?}",
            t.page_index,
            t.effective_size_pt,
            t.bounds_mm.x_mm,
            t.bounds_mm.y_mm,
            t.bounds_mm.width_mm,
            t.bounds_mm.height_mm,
            m[0],
            m[1],
            t.font_postscript_name.as_deref().unwrap_or("?"),
            t.text
        );
    }
}
