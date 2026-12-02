//! Apply-then-recheck: a fix must not create findings.
//!
//! Before the 2026-11-23 revision the plan shrank the page to column width and then applied
//! font sizes computed for the unshrunk page, which left text that had been compliant at 6 pt
//! printing at 4.85 pt. Nothing applied a plan and looked at the result, so it went unseen.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use figmend_core::CoreError;
use figmend_core::service::{FigmendService, FixForSubmissionRequest, ServiceConfig};
use figmend_rules::{ArtboardScope, ColumnSpec, ComplianceReport, RuleId};

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(name)
}

fn rules(report: &ComplianceReport) -> BTreeSet<String> {
    report
        .findings
        .iter()
        .map(|f| format!("{:?}", f.rule_id))
        .collect()
}

#[tokio::test]
async fn headless_fix_creates_no_new_findings_and_leaves_the_source_untouched() {
    let source = golden("noncompliant_nature_2panel.pdf");
    let source_bytes = fs::read(&source).expect("read golden");
    let dir = tempfile::tempdir().expect("tempdir");

    let svc = FigmendService::new(ServiceConfig::default()).expect("service");
    let opened = svc.open_figure(&source).expect("open");
    let before = svc
        .check_compliance(
            &opened.handle,
            "nature",
            ColumnSpec::Single,
            ArtboardScope::All,
            None,
        )
        .expect("check before");

    let outcome = match svc
        .fix_for_submission(FixForSubmissionRequest {
            handle: opened.handle.clone(),
            profile_id: "nature".to_owned(),
            variant: None,
            column: ColumnSpec::Single,
            artboard_scope: ArtboardScope::All,
            output_dir: dir.path().to_path_buf(),
            file_stem: "fixed".to_owned(),
            export_pdf: true,
            export_tiff: false,
            export_png: false,
            remap_colors: false,
            engine: figmend_core::FixEngine::Pdf,
        })
        .await
    {
        Ok(outcome) => outcome,
        // Machines without genuine Arial/Helvetica refuse to export; nothing to check there.
        Err(CoreError::MissingGenuineFonts { .. }) => {
            eprintln!("skipped: genuine Arial/Helvetica not installed");
            return;
        }
        Err(other) => panic!("fix_for_submission failed: {other}"),
    };
    let after = &outcome.post_fix_compliance;

    // 1. The fix introduced no rule that was not already failing.
    let (before_rules, after_rules) = (rules(&before), rules(after));
    let created: Vec<&String> = after_rules.difference(&before_rules).collect();
    assert!(created.is_empty(), "fix created findings for {created:?}");

    // 2. The sizes it set are the sizes that print: no text is out of range afterwards.
    assert!(
        !after
            .findings
            .iter()
            .any(|f| f.rule_id == RuleId::FontSizeOutOfRange),
        "text is out of range after the fix: {:?}",
        after
            .findings
            .iter()
            .filter(|f| f.rule_id == RuleId::FontSizeOutOfRange)
            .map(|f| f.message.as_str())
            .collect::<Vec<_>>()
    );
    assert!(after.fail_count < before.fail_count);

    // 3. Colours were not touched: recolouring is opt-in.
    assert!(
        after
            .findings
            .iter()
            .any(|f| f.rule_id == RuleId::ColorblindUnsafePalette),
        "the red/green pair must still be reported, not silently recoloured"
    );

    // 4. The source file is byte-for-byte what it was.
    assert_eq!(fs::read(&source).expect("re-read golden"), source_bytes);
}
