use std::collections::BTreeMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use figmend_ai::{AttachOrDumpResponse, dump_to_figure_model};
use figmend_model::{HeadlessBackend, RenderOpts, compute_blake3_hex};
use figmend_rules::{CheckOptions, ProfileCatalog, ResolvedProfile, check_compliance};
use image::{GrayImage, Rgba, RgbaImage};
use image_compare::Algorithm;
use rayon::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::safety::write_bytes_atomic;

/// Minimum corpus pass rate (`98.0%`) required by before unlocking `.vc-draft.ai` saves.
pub const DRAFT_SAVE_CORPUS_PASS_THRESHOLD: f64 = 0.98;

/// Options controlling `figmend corpus` (`run_corpus`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CorpusOptions {
    /// Optional directory containing reference Illustrator outputs (`<stem>.dump.json`, `<stem>_150ppi.png`).
    /// Defaults to `corpus_dir` itself when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_dir: Option<PathBuf>,
    /// Optional output directory where diff heatmaps (`<stem>_<hash12>_diff_heatmap.png`) are written on SSIM failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heatmap_output_dir: Option<PathBuf>,
    /// Journal profile checked for checker-agreement comparisons (`"nature"` by default).
    pub profile_id: String,
    /// Minimum SSIM threshold (`0.95` default) against reference Illustrator PNG renders.
    pub ssim_threshold: f64,
    /// Optional `--subset fast` cap (e.g. `Some(20)` for fast PR runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_figures: Option<usize>,
}

impl Default for CorpusOptions {
    fn default() -> Self {
        Self {
            reference_dir: None,
            heatmap_output_dir: None,
            profile_id: "nature".to_owned(),
            ssim_threshold: 0.95,
            max_figures: None,
        }
    }
}

/// Root-cause failure category for grouped triage summaries.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CorpusFailureCause {
    PanicCaught,
    AiPrivateStreamOnly,
    ParseFailure,
    StructureMismatch,
    MeasurementDrift,
    SsimBelowThreshold,
    CheckerDisagreement,
}

/// Privacy-safe per-figure corpus record: identifies figures strictly by filename `stem` and
/// 12-character truncated `blake3` hash (never storing full paths or unpublished text contents).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FigureCorpusRecord {
    pub stem: String,
    pub blake3_short: String,
    pub opened_ok: bool,
    pub elapsed_ms: f64,
    pub artboard_count: usize,
    pub structure_match: Option<bool>,
    pub measurements_match: Option<bool>,
    pub render_ssim: Option<f64>,
    pub checker_agreement: Option<bool>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_cause: Option<CorpusFailureCause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heatmap_filename: Option<String>,
}

/// Aggregated output of `run_corpus` (`figmend corpus`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CorpusSummaryReport {
    pub total_figures: usize,
    pub passed_figures: usize,
    pub failed_figures: usize,
    pub pass_rate: f64,
    /// `true` when `total_figures > 0` and `pass_rate >= 0.98` (corpus gate).
    pub draft_save_gate_passed: bool,
    pub median_check_ms: f64,
    pub failures_by_cause: BTreeMap<CorpusFailureCause, usize>,
    pub records: Vec<FigureCorpusRecord>,
}

impl CorpusSummaryReport {
    /// Privacy-safe Markdown summary grouped by root cause.
    pub fn to_markdown(&self) -> String {
        let mut md = format!(
            "## FigMend Corpus Report\n\n\
             - **Figures evaluated:** {}\n\
             - **Passed:** {} ({:.1}%)\n\
             - **Median headless check latency:** {:.2} ms\n\
             - **`.vc-draft.ai` corpus gate (>= 98%):** {}\n\n",
            self.total_figures,
            self.passed_figures,
            self.pass_rate * 100.0,
            self.median_check_ms,
            if self.draft_save_gate_passed {
                "PASSED"
            } else {
                "GATED"
            }
        );

        if !self.failures_by_cause.is_empty() {
            md.push_str("### Triage by Failure Cause\n\n");
            for (cause, count) in &self.failures_by_cause {
                md.push_str(&format!("- `{cause:?}`: {count} figure(s)\n"));
            }
            md.push('\n');
        }
        md
    }
}

/// Executes the parallel lock-free `rayon` corpus harness over `.ai` and `.pdf` files in `corpus_dir`.
pub fn execute_corpus_parallel(
    pool: &rayon::ThreadPool,
    backend: &dyn HeadlessBackend,
    corpus_dir: &Path,
    opts: &CorpusOptions,
) -> Result<CorpusSummaryReport, CoreError> {
    let catalog = ProfileCatalog::builtin()?;
    let profile = catalog.resolve(&opts.profile_id, Some("main"))?;

    let mut figure_paths = collect_figure_files(corpus_dir)?;
    if let Some(limit) = opts.max_figures {
        figure_paths.truncate(limit);
    }

    let ref_dir = opts.reference_dir.as_deref().unwrap_or(corpus_dir);
    let records: Vec<FigureCorpusRecord> = pool.install(|| {
        figure_paths
            .par_iter()
            .map(|fig_path| evaluate_one_figure(fig_path, backend, &profile, ref_dir, opts))
            .collect()
    });

    let total = records.len();
    let passed = records.iter().filter(|r| r.passed).count();
    let failed = total.saturating_sub(passed);
    let pass_rate = if total == 0 {
        0.0
    } else {
        (passed as f64) / (total as f64)
    };

    let mut timings: Vec<f64> = records.iter().map(|r| r.elapsed_ms).collect();
    timings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median_check_ms = if timings.is_empty() {
        0.0
    } else {
        timings[timings.len() / 2]
    };

    let mut failures_by_cause = BTreeMap::new();
    for rec in &records {
        if let Some(cause) = rec.failure_cause {
            *failures_by_cause.entry(cause).or_insert(0) += 1;
        }
    }

    Ok(CorpusSummaryReport {
        total_figures: total,
        passed_figures: passed,
        failed_figures: failed,
        pass_rate,
        draft_save_gate_passed: total > 0 && pass_rate >= DRAFT_SAVE_CORPUS_PASS_THRESHOLD,
        median_check_ms,
        failures_by_cause,
        records,
    })
}

fn collect_figure_files(dir: &Path) -> Result<Vec<PathBuf>, CoreError> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if name.contains(".figmend-orig.") || name.contains(".vc-draft.") {
            continue;
        }
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ai") || ext.eq_ignore_ascii_case("pdf"))
        {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

fn evaluate_one_figure(
    fig_path: &Path,
    backend: &dyn HeadlessBackend,
    profile: &ResolvedProfile,
    ref_dir: &Path,
    opts: &CorpusOptions,
) -> FigureCorpusRecord {
    let stem = fig_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let bytes = match fs::read(fig_path) {
        Ok(b) => b,
        Err(_) => {
            return FigureCorpusRecord {
                stem,
                blake3_short: "000000000000".to_owned(),
                opened_ok: false,
                elapsed_ms: 0.0,
                artboard_count: 0,
                structure_match: None,
                measurements_match: None,
                render_ssim: None,
                checker_agreement: None,
                passed: false,
                failure_cause: Some(CorpusFailureCause::ParseFailure),
                heatmap_filename: None,
            };
        }
    };
    let full_hash = compute_blake3_hex(&bytes);
    let blake3_short = full_hash.chars().take(12).collect::<String>();

    let t0 = Instant::now();
    let inspect_outcome = catch_unwind(AssertUnwindSafe(|| {
        backend.inspect_bytes(&bytes, Some(fig_path))
    }));
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let model = match inspect_outcome {
        Err(_) => {
            return FigureCorpusRecord {
                stem,
                blake3_short,
                opened_ok: false,
                elapsed_ms,
                artboard_count: 0,
                structure_match: None,
                measurements_match: None,
                render_ssim: None,
                checker_agreement: None,
                passed: false,
                failure_cause: Some(CorpusFailureCause::PanicCaught),
                heatmap_filename: None,
            };
        }
        Ok(Err(figmend_model::BackendError::NeedsIllustrator { .. })) => {
            return FigureCorpusRecord {
                stem,
                blake3_short,
                opened_ok: false,
                elapsed_ms,
                artboard_count: 0,
                structure_match: None,
                measurements_match: None,
                render_ssim: None,
                checker_agreement: None,
                passed: false,
                failure_cause: Some(CorpusFailureCause::AiPrivateStreamOnly),
                heatmap_filename: None,
            };
        }
        Ok(Err(_)) => {
            return FigureCorpusRecord {
                stem,
                blake3_short,
                opened_ok: false,
                elapsed_ms,
                artboard_count: 0,
                structure_match: None,
                measurements_match: None,
                render_ssim: None,
                checker_agreement: None,
                passed: false,
                failure_cause: Some(CorpusFailureCause::ParseFailure),
                heatmap_filename: None,
            };
        }
        Ok(Ok(m)) => m,
    };

    let headless_report = check_compliance(&model, profile, &CheckOptions::default());

    // Compare against optional reference Illustrator dump:
    // Supports both flat `<ref_dir>/<stem>.dump.json` AND `illustrator_reference_export.jsx` layout
    // `<ref_dir>/_figmend_reference/<stem>__<12-hex-tag>/dump.json` (or `<ref_dir>/<stem>__<tag>/dump.json`).
    let mut structure_match = None;
    let mut measurements_match = None;
    let mut checker_agreement = None;
    let mut failure_cause = None;

    if let Some(ref_dump_path) = find_reference_dump_path(ref_dir, &stem, &blake3_short)
        && let Ok(raw_dump) = fs::read_to_string(&ref_dump_path)
        && let Ok(parsed_dump) = serde_json::from_str::<AttachOrDumpResponse>(&raw_dump)
        && let Ok(ref_model) = dump_to_figure_model(&parsed_dump)
    {
        let same_structure = model.artboards.len() == ref_model.artboards.len()
            && model.active_texts(None).count() == ref_model.active_texts(None).count()
            && model.active_rasters(None).count() == ref_model.active_rasters(None).count();
        structure_match = Some(same_structure);

        let meas_ok = compare_measurements(&model, &ref_model);
        measurements_match = Some(meas_ok);

        let ref_report = check_compliance(&ref_model, profile, &CheckOptions::default());
        let same_rules: Vec<_> = headless_report.findings.iter().map(|f| f.rule_id).collect();
        let exp_rules: Vec<_> = ref_report.findings.iter().map(|f| f.rule_id).collect();
        let agree = same_rules == exp_rules;
        checker_agreement = Some(agree);

        if !same_structure {
            failure_cause = Some(CorpusFailureCause::StructureMismatch);
        } else if !meas_ok {
            failure_cause = Some(CorpusFailureCause::MeasurementDrift);
        } else if !agree {
            failure_cause = Some(CorpusFailureCause::CheckerDisagreement);
        }
    }

    // Compare against optional reference Illustrator PNG (`<stem>_150ppi.png` or `artboard_0_150ppi.png`)
    let mut render_ssim = None;
    let mut heatmap_filename = None;
    let ref_png_candidate = find_reference_png_path(ref_dir, &stem, &blake3_short);

    if let Some(ref_png_path) = ref_png_candidate
        && let Ok(ref_dyn) = image::open(&ref_png_path)
    {
        let ref_rgba = ref_dyn.to_rgba8();
        let render_opts = RenderOpts {
            artboard_index: 0,
            region_mm: None,
            target_width_px: ref_rgba.width().max(16),
            supersample_factor: 2,
        };
        if let Ok(Ok(rendered)) = catch_unwind(AssertUnwindSafe(|| {
            backend.render_preview(fig_path, &render_opts)
        })) {
            let (ssim, diff_img) = compute_ssim_and_heatmap(
                &ref_rgba,
                &rendered.rgba,
                rendered.width_px,
                rendered.height_px,
            );
            render_ssim = Some(ssim);
            if ssim < opts.ssim_threshold {
                if failure_cause.is_none() {
                    failure_cause = Some(CorpusFailureCause::SsimBelowThreshold);
                }
                if let Some(hm_dir) = &opts.heatmap_output_dir {
                    let fname = format!("{stem}_{blake3_short}_diff_heatmap.png");
                    let out_path = hm_dir.join(&fname);
                    let mut buf = Vec::new();
                    if diff_img
                        .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
                        .is_ok()
                        && write_bytes_atomic(&out_path, &buf).is_ok()
                    {
                        heatmap_filename = Some(fname);
                    }
                }
            }
        }
    }

    let passed = failure_cause.is_none();
    FigureCorpusRecord {
        stem,
        blake3_short,
        opened_ok: true,
        elapsed_ms,
        artboard_count: model.artboards.len(),
        structure_match,
        measurements_match,
        render_ssim,
        checker_agreement,
        passed,
        failure_cause,
        heatmap_filename,
    }
}

/// Discovers per-figure reference directories written by `corpus_harness/illustrator_reference_export.jsx`
/// (`<ref_dir>/_figmend_reference/<stem>__<12-hex-tag>/` or `<ref_dir>/<stem>__<12-hex-tag>/`).
fn find_exporter_subdirs(ref_dir: &Path, stem: &str, blake3_short: &str) -> Vec<PathBuf> {
    let prefix = format!("{stem}__");
    let exact_name = format!("{stem}__{blake3_short}");
    let mut matches = Vec::new();

    for root in [ref_dir.join("_figmend_reference"), ref_dir.to_path_buf()] {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut dir_candidates: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| name == stem || name.starts_with(&prefix))
            })
            .collect();
        dir_candidates.sort_by(|a, b| {
            let a_exact = a.file_name().and_then(|n| n.to_str()) == Some(exact_name.as_str());
            let b_exact = b.file_name().and_then(|n| n.to_str()) == Some(exact_name.as_str());
            b_exact.cmp(&a_exact).then_with(|| a.cmp(b))
        });
        matches.extend(dir_candidates);
    }
    matches
}

fn find_reference_dump_path(ref_dir: &Path, stem: &str, blake3_short: &str) -> Option<PathBuf> {
    let flat = ref_dir.join(format!("{stem}.dump.json"));
    if flat.is_file() {
        return Some(flat);
    }
    for subdir in find_exporter_subdirs(ref_dir, stem, blake3_short) {
        for cand in [
            subdir.join("dump.json"),
            subdir.join(format!("{stem}.dump.json")),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn find_reference_png_path(ref_dir: &Path, stem: &str, blake3_short: &str) -> Option<PathBuf> {
    for flat in [
        ref_dir.join(format!("{stem}_150ppi.png")),
        ref_dir.join(format!("{stem}_300ppi.png")),
        ref_dir.join(format!("{stem}.png")),
    ] {
        if flat.is_file() {
            return Some(flat);
        }
    }
    for subdir in find_exporter_subdirs(ref_dir, stem, blake3_short) {
        for cand in [
            subdir.join("artboard_0_150ppi.png"),
            subdir.join("artboard_0_300ppi.png"),
            subdir.join(format!("{stem}_150ppi.png")),
            subdir.join(format!("{stem}_300ppi.png")),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn compare_measurements(a: &figmend_model::FigureModel, b: &figmend_model::FigureModel) -> bool {
    let mut a_sizes: Vec<f64> = a
        .active_texts(None)
        .map(|t| t.effective_size.value())
        .collect();
    let mut b_sizes: Vec<f64> = b
        .active_texts(None)
        .map(|t| t.effective_size.value())
        .collect();
    a_sizes.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    b_sizes.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    if a_sizes.len() != b_sizes.len() {
        return false;
    }
    if a_sizes
        .iter()
        .zip(b_sizes.iter())
        .any(|(x, y)| (x - y).abs() > 0.05)
    {
        return false;
    }

    let mut a_strokes: Vec<f64> = a
        .active_strokes(None)
        .map(|s| s.effective_width.value())
        .collect();
    let mut b_strokes: Vec<f64> = b
        .active_strokes(None)
        .map(|s| s.effective_width.value())
        .collect();
    a_strokes.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    b_strokes.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    if a_strokes.len() == b_strokes.len()
        && a_strokes
            .iter()
            .zip(b_strokes.iter())
            .any(|(x, y)| (x - y).abs() > 0.01)
    {
        return false;
    }
    true
}

fn compute_ssim_and_heatmap(
    ref_rgba: &RgbaImage,
    cand_raw: &[u8],
    cand_w: u32,
    cand_h: u32,
) -> (f64, RgbaImage) {
    let cand_img = RgbaImage::from_raw(
        cand_w,
        cand_h,
        cand_raw[..(cand_w * cand_h * 4) as usize].to_vec(),
    )
    .unwrap_or_else(|| RgbaImage::new(ref_rgba.width(), ref_rgba.height()));
    let w = ref_rgba.width().max(8);
    let h = ref_rgba.height().max(8);

    let ref_resized = if ref_rgba.dimensions() != (w, h) {
        image::imageops::resize(ref_rgba, w, h, image::imageops::FilterType::Triangle)
    } else {
        ref_rgba.clone()
    };
    let cand_resized = if cand_img.dimensions() != (w, h) {
        image::imageops::resize(&cand_img, w, h, image::imageops::FilterType::Triangle)
    } else {
        cand_img
    };

    let ref_gray: GrayImage = image::DynamicImage::ImageRgba8(ref_resized.clone()).to_luma8();
    let cand_gray: GrayImage = image::DynamicImage::ImageRgba8(cand_resized.clone()).to_luma8();

    let ssim =
        image_compare::gray_similarity_structure(&Algorithm::MSSIMSimple, &ref_gray, &cand_gray)
            .map(|r| r.score)
            .unwrap_or(0.0);

    let mut heatmap = RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let p1 = ref_resized.get_pixel(x, y);
            let p2 = cand_resized.get_pixel(x, y);
            let delta = p1[0]
                .abs_diff(p2[0])
                .max(p1[1].abs_diff(p2[1]))
                .max(p1[2].abs_diff(p2[2]));
            if delta > 12 {
                let heat = delta.saturating_mul(2).max(140);
                heatmap.put_pixel(x, y, Rgba([heat, 20, 160, 255]));
            } else {
                let luma = ((u16::from(p1[0]) + u16::from(p1[1]) + u16::from(p1[2])) / 3) as u8;
                let faded = 180 + (luma / 4);
                heatmap.put_pixel(x, y, Rgba([faded, faded, faded, 255]));
            }
        }
    }
    (ssim, heatmap)
}
