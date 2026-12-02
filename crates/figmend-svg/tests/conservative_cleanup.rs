//! Documents the cleanup cannot reason about.
//!
//! The structural passes look at attributes only. When a document styles elements through CSS
//! rules, instances content with `<use>`, or embeds HTML in `<foreignObject>`, those passes
//! are not run at all; only the minus-sign fix and path simplification remain.

use figmend_svg::{CleanupOptions, cleanup_svg};

fn clean(svg: &str) -> figmend_svg::CleanupOutcome {
    cleanup_svg(svg, &CleanupOptions::default()).expect("cleanup")
}

#[test]
fn css_styled_documents_keep_their_structure() {
    // A path that is only visible because a class gives it a stroke, an inline style that a
    // type selector would otherwise override, and a group whose id a CSS rule targets.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
  <style>.a{stroke:#0072B2;stroke-width:4} rect{fill:red} #hl rect{fill:green}</style>
  <path class="a" fill="none" d="M10 10 L90 10"/>
  <rect style="fill:blue" x="10" y="20" width="30" height="30"/>
  <g id="hl"><rect x="50" y="20" width="30" height="30"/></g>
</svg>"##;
    let out = clean(svg);

    assert!(
        out.conservative_reason
            .as_deref()
            .is_some_and(|r| r.contains("<style>"))
    );
    assert!(
        out.cleaned_svg.contains("class=\"a\""),
        "class-stroked path was dropped"
    );
    assert!(
        out.cleaned_svg.contains("style=\"fill:blue\""),
        "inline style was demoted"
    );
    assert!(
        out.cleaned_svg.contains("id=\"hl\""),
        "CSS-targeted id was dropped"
    );
    assert!(out.ssim >= 0.999, "rendering changed: SSIM {}", out.ssim);
}

#[test]
fn use_instances_and_their_targets_survive() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
  <defs><g><linearGradient id="g1"><stop offset="0" stop-color="#0072B2"/><stop offset="1" stop-color="#D55E00"/></linearGradient></g>
    <rect id="r" width="30" height="30" stroke="none"/></defs>
  <g style="display:none"><circle id="dot" r="8"/></g>
  <use href="#r" x="10" y="10" stroke="red" fill="url(#g1)"/>
  <use href="#dot" x="70" y="70"/>
</svg>"##;
    let out = clean(svg);

    assert!(out.conservative_reason.is_some());
    for needed in ["id=\"g1\"", "id=\"r\"", "id=\"dot\"", "stroke=\"none\""] {
        assert!(out.cleaned_svg.contains(needed), "lost {needed}");
    }
    assert!(out.ssim >= 0.999, "rendering changed: SSIM {}", out.ssim);
}

#[test]
fn foreign_object_text_is_left_alone() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 60" width="200" height="60">
  <foreignObject x="0" y="0" width="200" height="60"><div xmlns="http://www.w3.org/1999/xhtml">Kinase cascade label</div></foreignObject>
</svg>"#;
    let out = clean(svg);
    assert!(out.conservative_reason.is_some());
    assert!(
        out.cleaned_svg.contains("Kinase cascade label"),
        "label inside <foreignObject> was deleted"
    );
}

#[test]
fn a_gene_name_split_across_tspans_keeps_its_hyphen() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 60" width="200" height="60">
  <text x="10" y="20" font-family="Arial" font-size="12"><tspan font-weight="bold">IL</tspan><tspan>-6</tspan></text>
  <text x="10" y="40" font-family="Arial" font-size="12"><tspan>CD8</tspan><tspan>-4 cells</tspan></text>
  <text x="110" y="20" font-family="Arial" font-size="12"><tspan>FC = </tspan><tspan>-2.5</tspan></text>
  <text x="110" y="40" font-family="Arial" font-size="12">-0.5</text>
</svg>"#;
    let out = clean(svg);
    let cleaned = &out.cleaned_svg;

    assert!(
        !cleaned.contains("IL\u{2212}6") && !cleaned.contains(">\u{2212}6<"),
        "IL-6 got a minus sign"
    );
    assert!(
        !cleaned.contains("\u{2212}4 cells"),
        "CD8-4 got a minus sign"
    );
    assert!(
        cleaned.contains("\u{2212}2.5"),
        "a real negative number after '= ' was missed"
    );
    assert!(
        cleaned.contains("\u{2212}0.5"),
        "a plain negative number was missed"
    );
}

#[test]
fn plain_attribute_only_documents_still_get_the_full_cleanup() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
  <g transform="translate(0,0)"><rect x="10" y="10" width="30" height="30" fill="#0072B2"/></g>
  <rect opacity="0" x="0" y="0" width="5" height="5"/>
</svg>"##;
    let out = clean(svg);
    assert!(out.conservative_reason.is_none());
    assert!(out.element_count_after < out.element_count_before);
}
