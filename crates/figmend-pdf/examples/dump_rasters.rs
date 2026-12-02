//! Lists the embedded images of a `.pdf` or PDF-compatible `.ai`: size, channels, placement,
//! pixel hash and colour-value hash. `cargo run -p figmend-pdf --example dump_rasters -- <file>`

#![allow(clippy::print_stdout)]

fn main() {
    let path = std::env::args().nth(1).expect("usage: dump_rasters <file>");
    let bytes = std::fs::read(&path).expect("read file");
    let report = figmend_pdf::inspect_pdf_bytes(&bytes).expect("inspect");
    for r in &report.rasters {
        println!(
            "{}x{} ch={} stencil={} at ({:.1},{:.1}) {:.1}x{:.1} mm rgb={} {}",
            r.raw_width_px,
            r.raw_height_px,
            r.channels,
            r.is_stencil_mask,
            r.bounds_mm.x_mm,
            r.bounds_mm.y_mm,
            r.bounds_mm.width_mm,
            r.bounds_mm.height_mm,
            &r.blake3_rgb_hash[..12],
            &r.blake3_pixel_hash[..16],
        );
    }
}
