//! Regression tests for the data-loss guards added after the 2026-11-23 review
//!: no tool may write over its own input, a cleanup that
//! changes the rendering is not written, and provenance only claims what was read back.

use std::fs;
use std::path::{Path, PathBuf};

use figmend_core::safety::{
    refuse_overwriting_input, require_output_extension, same_file, validate_file_stem,
};
use figmend_core::service::{FigmendService, FinishOutputRequest, ServiceConfig};
use figmend_svg::CleanupOptions;

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(name)
}

#[test]
fn same_file_sees_through_relative_parent_and_case_spellings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("Fig1.pdf");
    fs::write(&file, b"x").expect("write");

    assert!(same_file(&file, &dir.path().join("sub/../Fig1.pdf")));
    assert!(same_file(&file, &dir.path().join("./Fig1.pdf")));
    if cfg!(windows) {
        assert!(same_file(&file, &dir.path().join("fig1.PDF")));
    }
    // Paths that do not exist yet are still compared.
    assert!(same_file(
        &dir.path().join("new.pdf"),
        &dir.path().join("x/../new.pdf")
    ));
    assert!(!same_file(&file, &dir.path().join("Fig2.pdf")));

    assert!(refuse_overwriting_input(&file, &dir.path().join("./Fig1.pdf")).is_err());
    assert!(refuse_overwriting_input(&file, &dir.path().join("Fig1_out.pdf")).is_ok());
}

#[test]
fn file_stem_and_extension_validation_reject_escapes() {
    for bad in ["", "..", "../x", "a/b", "a\\b", "C:evil", "x..y"] {
        assert!(
            validate_file_stem(bad).is_err(),
            "stem {bad:?} must be rejected"
        );
    }
    assert!(validate_file_stem("Fig1_submission").is_ok());

    assert!(require_output_extension(Path::new("out.SVG"), &["svg"]).is_ok());
    assert!(require_output_extension(Path::new("notes.txt"), &["svg"]).is_err());
    assert!(require_output_extension(Path::new("noext"), &["pdf"]).is_err());
}

#[tokio::test]
async fn finish_into_the_input_folder_never_replaces_the_input() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("Fig1.pdf");
    fs::copy(golden("compliant_nature_single.pdf"), &input).expect("copy golden");
    let before = fs::read(&input).expect("read input");

    let svc = FigmendService::new(ServiceConfig::default()).expect("service");
    let outcome = svc
        .finish_output(
            &input,
            "nature",
            None,
            FinishOutputRequest {
                output_dir: dir.path().to_path_buf(),
                dpi: Some(150.0),
                target_color_mode: None,
                export_pdf: true,
                export_tiff: false,
                export_png: false,
            },
        )
        .await
        .expect("finish_output");

    assert_eq!(
        fs::read(&input).expect("reread"),
        before,
        "input was modified"
    );
    let out_pdf = outcome.pdf_output_path.expect("pdf output");
    assert!(!same_file(&input, &out_pdf));
    assert_eq!(
        out_pdf.file_name().and_then(|n| n.to_str()),
        Some("Fig1_finished.pdf")
    );

    // The exported PDF was read back, so each image is verified, with a real timestamp.
    let summary = outcome.provenance.integrity_summary();
    assert!(summary.verified_unmodified >= 1);
    assert_eq!(summary.not_verified, 0);
    assert_ne!(outcome.provenance.generated_at_utc, "2026-11-22T00:00:00Z");
    assert!(outcome.provenance.generated_at_utc.ends_with('Z'));
}

#[tokio::test]
async fn raster_only_export_does_not_claim_pixel_verification() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = FigmendService::new(ServiceConfig::default()).expect("service");
    let outcome = svc
        .finish_output(
            &golden("compliant_nature_single.pdf"),
            "nature",
            None,
            FinishOutputRequest {
                output_dir: dir.path().to_path_buf(),
                dpi: Some(150.0),
                target_color_mode: None,
                export_pdf: false,
                export_tiff: false,
                export_png: true,
            },
        )
        .await
        .expect("finish_output");

    let summary = outcome.provenance.integrity_summary();
    assert_eq!(summary.verified_unmodified, 0);
    assert!(summary.not_verified >= 1);
    assert!(
        outcome
            .provenance
            .rasters
            .iter()
            .all(|r| !r.raw_pixels_unmodified && !r.export_verified)
    );
}

#[test]
fn cleanup_refuses_to_write_over_its_input_or_a_foreign_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("in.svg");
    fs::copy(golden("messy_chatgpt_pathway.svg"), &input).expect("copy svg");
    let before = fs::read(&input).expect("read");
    let notes = dir.path().join("notes.txt");
    fs::write(&notes, b"precious").expect("write notes");

    let svc = FigmendService::new(ServiceConfig::default()).expect("service");
    let opts = CleanupOptions::default();

    assert!(
        svc.cleanup_svg_file_with_pdf(&input, &opts, false, Some(&input), None)
            .is_err()
    );
    assert!(
        svc.cleanup_svg_file_with_pdf(
            &input,
            &opts,
            false,
            Some(&dir.path().join("out.svg")),
            Some(&notes)
        )
        .is_err()
    );
    assert_eq!(fs::read(&input).expect("reread"), before);
    assert_eq!(fs::read(&notes).expect("reread notes"), b"precious");
    assert!(
        !dir.path().join("out.svg").exists(),
        "nothing may be written on refusal"
    );
}

#[test]
fn cleanup_that_changes_the_rendering_is_not_written() {
    // A visible child inside a hidden group: the cleanup removes the whole group, which
    // blanks the picture. The render gate must stop the write.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
  <g visibility="hidden"><rect visibility="visible" x="5" y="5" width="90" height="90" fill="#0072B2"/></g>
</svg>"##;
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("hidden_parent.svg");
    fs::write(&input, svg).expect("write svg");
    let out = dir.path().join("cleaned.svg");

    let svc = FigmendService::new(ServiceConfig::default()).expect("service");
    let res =
        svc.cleanup_svg_file_with_pdf(&input, &CleanupOptions::default(), false, Some(&out), None);

    match res {
        Err(e) => {
            assert!(e.to_string().contains("SSIM"), "unexpected error: {e}");
            assert!(!out.exists(), "damaged output must not be written");
        }
        Ok(summary) => {
            // If a later fix makes the cleanup preserve this figure, the gate must have passed.
            let ssim = summary.cleanup.expect("outcome").ssim;
            assert!(ssim >= 0.98, "wrote an output with SSIM {ssim}");
        }
    }
}
