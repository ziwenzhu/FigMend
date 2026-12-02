//! Developer aid: compares the stroking operators in a page's own content stream with the
//! strokes the inspector reports, to see why they may not match one to one.
//!
//! `cargo run -p figmend-pdf --example dump_paint_ops -- <file.pdf|file.ai>`

use std::collections::BTreeMap;
use std::io::Write as _;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: dump_paint_ops <file>");
    let bytes = std::fs::read(&path).expect("read input");
    let report = figmend_pdf::inspect_pdf_bytes(&bytes).expect("inspect");
    let doc = lopdf::Document::load_mem(&bytes).expect("lopdf load");
    let mut err = std::io::stderr().lock();

    for (page_idx, (_, page_id)) in doc.get_pages().into_iter().enumerate() {
        let raw = doc.get_page_content(page_id).expect("content");
        let content = lopdf::content::Content::decode(&raw).expect("decode");
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for op in &content.operations {
            if matches!(
                op.operator.as_str(),
                "S" | "s"
                    | "B"
                    | "B*"
                    | "b"
                    | "b*"
                    | "f"
                    | "F"
                    | "f*"
                    | "n"
                    | "Do"
                    | "sh"
                    | "gs"
                    | "BI"
            ) {
                *counts.entry(op.operator.as_str()).or_default() += 1;
            }
        }
        let inspected = report
            .strokes
            .iter()
            .filter(|s| s.page_index == page_idx)
            .count();
        let _ = writeln!(
            err,
            "page {page_idx}: {} ops; inspector strokes = {inspected}; operators: {counts:?}",
            content.operations.len()
        );
    }
}
