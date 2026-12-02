//! CLI regressions: a CI gate that checked
//! nothing must not pass, figures in subfolders must be found, and hostile nesting must be
//! refused instead of crashing the process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(name)
}

fn figmend(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_figmend"))
        .args(args)
        .output()
        .expect("spawn figmend")
}

#[test]
fn ci_gate_fails_on_a_folder_with_nothing_to_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("notes.txt"), b"no figures here").expect("write");
    let target = dir.path().to_str().expect("utf-8");

    let gated = figmend(&["check", target, "--profile", "nature", "--ci"]);
    assert_eq!(
        gated.status.code(),
        Some(2),
        "an empty gate must be an error"
    );
    assert!(String::from_utf8_lossy(&gated.stderr).contains("no .ai or .pdf figures"));

    // Without `--ci` an empty folder is only a report.
    assert!(
        figmend(&["check", target, "--profile", "nature"])
            .status
            .success()
    );
}

#[test]
fn folder_check_finds_figures_in_subfolders_and_skips_hidden_ones() {
    let dir = tempfile::tempdir().expect("tempdir");
    let nested = dir.path().join("figures").join("main");
    let hidden = dir.path().join(".cache");
    fs::create_dir_all(&nested).expect("mkdir");
    fs::create_dir_all(&hidden).expect("mkdir");
    fs::copy(
        golden("compliant_nature_single.pdf"),
        nested.join("Fig1.pdf"),
    )
    .expect("copy");
    fs::copy(
        golden("noncompliant_nature_2panel.pdf"),
        hidden.join("Old.pdf"),
    )
    .expect("copy");

    let out = figmend(&[
        "check",
        dir.path().to_str().expect("utf-8"),
        "--profile",
        "nature",
        "--column",
        "single",
        "--ci",
        "--format",
        "json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(
        report["total_files"], 1,
        "only the figure in figures/main counts"
    );
    assert_eq!(report["failed_files"], 0);
}

#[test]
fn deeply_nested_svg_is_refused_not_crashed_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    let nest = |depth: usize| {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\">{}<rect width=\"5\" height=\"5\"/>{}</svg>",
            "<g>".repeat(depth),
            "</g>".repeat(depth)
        )
    };

    let deep = dir.path().join("deep.svg");
    fs::write(&deep, nest(5000)).expect("write");
    let out = figmend(&[
        "cleanup-svg",
        deep.to_str().expect("utf-8"),
        "--inspect-only",
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "must fail cleanly, not overflow the stack"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("levels deep"));

    let fine = dir.path().join("fine.svg");
    fs::write(&fine, nest(40)).expect("write");
    assert!(
        figmend(&[
            "cleanup-svg",
            fine.to_str().expect("utf-8"),
            "--inspect-only"
        ])
        .status
        .success()
    );
}
