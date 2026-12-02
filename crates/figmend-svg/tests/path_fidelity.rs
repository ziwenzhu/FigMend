//! Path simplification must not change what is drawn:
//! zero-length subpaths that paint dots, segments that follow a close, and drawings whose
//! coordinates are tiny (unit viewBox) or magnified by a group transform.

use figmend_svg::{CleanupOptions, CleanupStep, cleanup_svg};

fn simplify_only(svg: &str) -> figmend_svg::CleanupOutcome {
    let opts = CleanupOptions {
        steps: vec![CleanupStep::SimplifyPaths],
        ..CleanupOptions::default()
    };
    cleanup_svg(svg, &opts).expect("cleanup")
}

#[test]
fn round_cap_dots_survive() {
    // A line and two dots made of zero-length subpaths with round caps.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40" width="120" height="40">
  <path d="M10 20 L40 20 M70 20 L70 20 M100 20 h0" stroke="#000" stroke-width="8" stroke-linecap="round" fill="none"/>
</svg>"##;
    let out = simplify_only(svg);
    assert!(out.ssim >= 0.999, "dots were lost: SSIM {}", out.ssim);
}

#[test]
fn segments_after_a_close_are_kept() {
    // After Z the pen is back at (10,10); "L30 90 L60 90" draws from there.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
  <path d="M10 10 H50 V50 Z L30 90 L60 90" stroke="#000" stroke-width="3" fill="none"/>
</svg>"##;
    let out = simplify_only(svg);
    assert!(
        out.ssim >= 0.999,
        "segments after Z were lost: SSIM {}",
        out.ssim
    );
}

#[test]
fn unit_viewbox_shapes_keep_their_shape() {
    // An octagon in a 1x1 viewBox: every vertex is within the old 0.35 user-unit tolerance of
    // its neighbours' chord, so the old pass flattened it to a square.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1" width="400" height="400">
  <path d="M0.3 0.1 L0.7 0.1 L0.9 0.3 L0.9 0.7 L0.7 0.9 L0.3 0.9 L0.1 0.7 L0.1 0.3 Z" fill="#0072B2"/>
</svg>"##;
    let out = simplify_only(svg);
    assert!(
        out.ssim >= 0.999,
        "unit-viewBox octagon changed: SSIM {}",
        out.ssim
    );
}

#[test]
fn shapes_inside_a_magnifying_group_keep_their_shape() {
    // The same kind of detail, drawn small and magnified 200x by its group.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 200" width="400" height="200">
  <g transform="scale(200)">
    <path d="M0.1 0.5 L0.3 0.2 L0.5 0.8 L0.7 0.2 L0.9 0.8 L1.1 0.2 L1.3 0.8 L1.5 0.2 L1.7 0.8 L1.9 0.5" stroke="#D55E00" stroke-width="0.02" fill="none"/>
  </g>
</svg>"##;
    let out = simplify_only(svg);
    assert!(
        out.ssim >= 0.999,
        "magnified zig-zag changed: SSIM {}",
        out.ssim
    );
}

#[test]
fn genuine_noise_is_still_simplified() {
    // 200 nearly collinear points with sub-pixel jitter on a 400-unit canvas.
    let mut d = String::from("M10 100");
    for i in 1..200 {
        let x = 10.0 + f64::from(i) * 1.9;
        let y = 100.0 + if i % 2 == 0 { 0.04 } else { -0.04 };
        d.push_str(&format!(" L{x:.2} {y:.2}"));
    }
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 200" width="400" height="200"><path d="{d}" stroke="#000" stroke-width="1" fill="none"/></svg>"##
    );
    let out = simplify_only(&svg);
    assert!(
        out.segments_after < out.segments_before / 10,
        "noise was not simplified"
    );
    assert!(out.ssim >= 0.99);
}
