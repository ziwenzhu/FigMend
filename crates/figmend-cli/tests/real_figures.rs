//! Local regression run over real Illustrator figures.
//!
//! The figures live in `tests/ai files/`, which is git-ignored because they are unpublished.
//! The test is `#[ignore]`d so a normal `cargo test` stays fast and passes on machines without
//! them; run it with:
//!
//! ```text
//! cargo test -p figmend-cli --test real_figures -- --ignored --nocapture
//! ```
//!
//! It never writes into that folder and fails if any input file changes.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn real_figures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/ai files")
}

fn count(findings: &[Value], rule: &str) -> usize {
    findings
        .iter()
        .filter(|f| f["rule_id"].as_str() == Some(rule))
        .count()
}

#[test]
#[ignore = "needs the local, git-ignored real figures in tests/ai files"]
fn check_is_usable_on_real_illustrator_figures_and_leaves_them_untouched() {
    let dir = real_figures_dir();
    let Ok(read) = fs::read_dir(&dir) else {
        eprintln!("skipped: {} does not exist", dir.display());
        return;
    };
    let mut figures: Vec<PathBuf> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ai"))
        })
        .collect();
    figures.sort();
    if figures.is_empty() {
        eprintln!("skipped: no .ai files in {}", dir.display());
        return;
    }

    let hashes_before: BTreeMap<PathBuf, blake3::Hash> = fs::read_dir(&dir)
        .expect("list")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .map(|p| {
            let h = blake3::hash(&fs::read(&p).expect("read input"));
            (p, h)
        })
        .collect();

    for fig in &figures {
        let out = Command::new(env!("CARGO_BIN_EXE_figmend"))
            .args(["check", fig.to_str().expect("utf-8 path")])
            .args([
                "--profile",
                "nature",
                "--column",
                "auto",
                "--format",
                "json",
            ])
            .output()
            .expect("run figmend");
        assert!(
            out.status.success(),
            "{}: check failed: {}",
            fig.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let report: Value = serde_json::from_slice(&out.stdout).expect("JSON report");
        let findings = report["findings"].as_array().expect("findings");
        let name = fig.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        eprintln!(
            "{name}: {} fail, {} warn, {} panel-label style, {} font size",
            report["fail_count"],
            report["warn_count"],
            count(findings, "panel_label_style"),
            count(findings, "font_size_out_of_range"),
        );

        // Before line reconstruction these figures produced 65-1,237 panel-label findings each
        // (every stray capital letter) and a "sequence" of dozens of letters.
        assert!(
            count(findings, "panel_label_style") <= 60,
            "{name}: stray letters are being read as panel labels again"
        );
        assert!(
            count(findings, "panel_label_sequence") <= 1,
            "{name}: panel label sequence is being reported more than once"
        );
        assert!(
            findings.len() < 600,
            "{name}: {} findings; text is probably fragmented again",
            findings.len()
        );
        // No finding may quote a single glyph of a longer word as if it were a label.
        assert!(
            !findings.iter().any(|f| {
                f["rule_id"].as_str() == Some("artboard_clipping_risk")
                    && f["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("Text ' '"))
            }),
            "{name}: blank text reported as clipping risk"
        );
    }

    for (path, before) in &hashes_before {
        let after = blake3::hash(&fs::read(path).expect("re-read input"));
        assert_eq!(*before, after, "{} was modified by the run", path.display());
    }
    let files_after = fs::read_dir(&dir).expect("list").count();
    assert_eq!(
        files_after,
        hashes_before.len(),
        "files were added to or removed from the folder"
    );
}
