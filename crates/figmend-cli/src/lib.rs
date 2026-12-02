#![deny(clippy::print_stdout)]

//! `figmend-cli`: Command-line interface and MCP `stdio` launcher for FigMend.
//!
//! Enforces `#![deny(clippy::print_stdout)]` across all library, binary, benchmark, and test targets:
//! - `figmend mcp` delegates `stdin`/`stdout` exclusively to [`figmend_mcp::run_mcp_stdio`] so
//!   JSON-RPC 2.0 framing is never polluted by stray banners or logs.
//! - Non-`mcp` CLI subcommands write formatted Markdown, JSON, GitHub Actions workflow commands,
//!   or SARIF 2.1.0 reports through an explicit [`std::io::Write`] sink.

pub mod bench;
pub mod cli;
pub mod formatters;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub use cli::{
    BenchArgs, CheckArgs, CheckOutputFormat, CleanupSvgArgs, Cli, Command, CorpusArgs,
    CorpusSubset, DiffArgs, DoctorArgs, ExportFormatItem, FinishArgs, FixSubmissionArgs, InfoArgs,
    InitArgs, McpArgs, PanelStyleArgs, ProfilesArgs, SavePlanArgs, SimulateArg, SnapshotArgs,
    StyleToolArg, TextOrJsonFormat, ToolsModeArg, VerifyArgs, parse_artboard_scope_str,
};
use figmend_core::{
    CoreError, CorpusOptions, FigmendService, FigureSourceRef, FinishOutputRequest,
    FixForSubmissionRequest, PanelInspectRequest, ServiceConfig, write_bytes_atomic,
    write_json_atomic,
};
use figmend_mcp::{DownscaleFilter, McpError, render_diff_preview};
use figmend_svg::CleanupOptions;
use serde_json::json;
use thiserror::Error;

use crate::bench::run_builtin_benchmarks;
use crate::formatters::{
    build_sarif_report, format_batch_compliance_github, format_batch_compliance_markdown,
    format_doctor_markdown, format_finish_markdown, format_fix_submission_markdown,
    format_panel_style_markdown, format_profile_summaries_markdown,
    format_resolved_profile_markdown, format_saved_plan_markdown, format_single_compliance_github,
    format_single_compliance_markdown_with, format_svg_cleanup_markdown,
};

#[derive(Debug, Error)]
pub enum CliError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Mcp(#[from] McpError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(
        "corpus directory is required: pass `--dir <PATH>` or set the `FIGMEND_CORPUS_DIR` environment variable"
    )]
    MissingCorpusDir,
    #[error("target path does not exist: '{0}'")]
    TargetNotFound(String),
    #[error("{0}")]
    Usage(String),
}

mod agent_commands;

/// Builds a [`ServiceConfig`] optionally loading extra user `*.yaml` profiles from `custom_profiles_dir`.
#[must_use]
pub fn build_service_config(custom_profiles_dir: Option<PathBuf>) -> ServiceConfig {
    ServiceConfig {
        custom_profiles_dir,
        ..ServiceConfig::default()
    }
}

fn write_json_line<W: Write, T: serde::Serialize>(out: &mut W, value: &T) -> Result<(), CliError> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    out.write_all(b"\n")?;
    Ok(())
}

/// Executes any non-`mcp` [`Command`], writing formatted report output to `out` and returning
/// the appropriate process [`ExitCode`] (`0` on success, `1` when `--ci` detects compliance failures).
pub async fn execute_non_mcp_command<W: Write>(
    command: Command,
    out: &mut W,
) -> Result<ExitCode, CliError> {
    match command {
        Command::Mcp(_) => Ok(ExitCode::SUCCESS),
        Command::Check(args) => run_check(args, out),
        Command::Diff(args) => run_diff(args, out),
        Command::Corpus(args) => run_corpus(args, out),
        Command::Bench(args) => run_bench(args, out),
        Command::Doctor(args) => run_doctor(args, out).await,
        Command::CleanupSvg(args) => run_cleanup_svg(args, out),
        Command::Finish(args) => run_finish(args, out).await,
        Command::FixSubmission(args) => run_fix_submission(args, out).await,
        Command::SavePlan(args) => run_save_plan(args, out),
        Command::PanelStyle(args) => run_panel_style(args, out),
        Command::Profiles(args) => run_profiles(args, out),
        Command::Verify(args) => agent_commands::run_verify(args, out),
        Command::Snapshot(args) => agent_commands::run_snapshot(args, out),
        Command::Info(args) => agent_commands::run_info(args, out),
        Command::Init(args) => agent_commands::run_init(args, out),
    }
}

fn run_check<W: Write>(args: CheckArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.target.exists() {
        return Err(CliError::TargetNotFound(args.target.display().to_string()));
    }

    let svc = FigmendService::new(build_service_config(args.profiles_dir.clone()))?;
    let column = args.column.into();
    let variant_opt = Some(args.variant.as_str());

    if args.target.is_dir() {
        let batch = svc.batch_check(&args.target, &args.profile, column, variant_opt)?;
        match args.format {
            CheckOutputFormat::Markdown => {
                out.write_all(format_batch_compliance_markdown(&batch).as_bytes())?;
                // The figures of one manuscript should look alike.
                let styles: Vec<(&str, &figmend_rules::StyleSummary)> = batch
                    .entries
                    .iter()
                    .filter_map(|e| {
                        let style = e.report.as_ref()?.style_summary.as_ref()?;
                        Some((e.file_name.as_str(), style))
                    })
                    .collect();
                let diffs = figmend_rules::style_inconsistencies(&styles);
                if !diffs.is_empty() {
                    writeln!(out, "\n### Differences between figures\n")?;
                    for d in diffs {
                        writeln!(out, "- {d}")?;
                    }
                }
            }
            CheckOutputFormat::Json => {
                write_json_line(out, &batch)?;
            }
            CheckOutputFormat::Github => {
                out.write_all(format_batch_compliance_github(&batch).as_bytes())?;
            }
            CheckOutputFormat::Sarif => {
                let refs: Vec<(
                    &Path,
                    Option<&figmend_rules::ComplianceReport>,
                    Option<&str>,
                )> = batch
                    .entries
                    .iter()
                    .map(|e| (Path::new(&e.path), e.report.as_ref(), e.error.as_deref()))
                    .collect();
                let sarif = build_sarif_report(&refs);
                write_json_line(out, &sarif)?;
            }
        }
        // A gate that checked nothing has not passed: with `--ci`, an empty folder (or one
        // holding only unsupported formats) is a failure, not a silent success.
        if args.ci && batch.total_files == 0 {
            return Err(CliError::TargetNotFound(format!(
                "{} contains no .ai or .pdf figures to check",
                args.target.display()
            )));
        }
        let exit = if args.ci && batch.failed_files > 0 {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        };
        Ok(exit)
    } else {
        let scope = args.parsed_artboard_scope();
        let opened = svc.open_figure(&args.target)?;
        let report =
            svc.check_compliance(&opened.handle, &args.profile, column, scope, variant_opt)?;
        let _ = svc.close_figure(&opened.handle);

        match args.format {
            CheckOutputFormat::Markdown => {
                out.write_all(
                    format_single_compliance_markdown_with(
                        &args.target,
                        &report,
                        args.every_finding,
                    )
                    .as_bytes(),
                )?;
            }
            CheckOutputFormat::Json => {
                write_json_line(out, &report)?;
            }
            CheckOutputFormat::Github => {
                out.write_all(format_single_compliance_github(&args.target, &report).as_bytes())?;
            }
            CheckOutputFormat::Sarif => {
                let sarif = build_sarif_report(&[(&args.target, Some(&report), None)]);
                write_json_line(out, &sarif)?;
            }
        }
        let exit = if args.ci && !report.passed {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        };
        Ok(exit)
    }
}

fn run_diff<W: Write>(args: DiffArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.old.exists() {
        return Err(CliError::TargetNotFound(args.old.display().to_string()));
    }
    if !args.new.exists() {
        return Err(CliError::TargetNotFound(args.new.display().to_string()));
    }

    let svc = FigmendService::new(ServiceConfig::default())?;
    let outcome = svc.diff_figures(
        &FigureSourceRef::Path(args.old.clone()),
        &FigureSourceRef::Path(args.new.clone()),
        args.artboard,
    )?;

    let mut visual_ssim: Option<f64> = None;
    let mut written_visual_path: Option<PathBuf> = None;

    if let Some(vis_path) = &args.visual_out
        && let (Some(old_prev), Some(new_prev)) = (&outcome.old_preview, &outcome.new_preview)
    {
        let diff_overlay =
            render_diff_preview(old_prev, new_prev, None, 800, DownscaleFilter::Area)?;
        visual_ssim = diff_overlay.ssim;
        write_bytes_atomic(vis_path, &diff_overlay.png_bytes)?;
        written_visual_path = Some(vis_path.clone());
    }

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(outcome.markdown.as_bytes())?;
            if let Some(vp) = &written_visual_path {
                writeln!(
                    out,
                    "\n- **Visual diff PNG:** `{}` (SSIM: `{:.5}`)",
                    vp.display(),
                    visual_ssim.unwrap_or(1.0)
                )?;
            }
        }
        TextOrJsonFormat::Json => {
            let payload = json!({
                "report": outcome.report,
                "markdown": outcome.markdown,
                "visual_out": written_visual_path,
                "visual_ssim": visual_ssim,
            });
            write_json_line(out, &payload)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_corpus<W: Write>(args: CorpusArgs, out: &mut W) -> Result<ExitCode, CliError> {
    let corpus_dir = args.dir.ok_or(CliError::MissingCorpusDir)?;
    if !corpus_dir.exists() {
        return Err(CliError::TargetNotFound(corpus_dir.display().to_string()));
    }

    let svc = FigmendService::new(ServiceConfig::default())?;
    let opts = CorpusOptions {
        reference_dir: args.reference_dir,
        heatmap_output_dir: args.heatmap_dir,
        profile_id: args.profile,
        ssim_threshold: args.ssim_threshold,
        max_figures: match args.subset {
            CorpusSubset::All => None,
            CorpusSubset::Fast => Some(20),
        },
    };

    let summary = svc.run_corpus(&corpus_dir, &opts)?;
    if let Some(json_path) = &args.json_out {
        write_json_atomic(json_path, &summary)?;
    }
    if let Some(md_path) = &args.markdown_out {
        write_bytes_atomic(md_path, summary.to_markdown().as_bytes())?;
    }

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(summary.to_markdown().as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &summary)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_bench<W: Write>(args: BenchArgs, out: &mut W) -> Result<ExitCode, CliError> {
    let suite = run_builtin_benchmarks(args.iterations);
    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(suite.to_markdown().as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &suite)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn run_doctor<W: Write>(args: DoctorArgs, out: &mut W) -> Result<ExitCode, CliError> {
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    let report = svc.doctor().await;
    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(format_doctor_markdown(&report).as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &report)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_cleanup_svg<W: Write>(args: CleanupSvgArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let svc = FigmendService::new(ServiceConfig::default())?;
    let opts = CleanupOptions {
        inspect_only: args.inspect_only,
        strip_white_background_rect: args.strip_white_bg,
        min_ssim: args.min_ssim,
        convert_ascii_minus: !args.keep_ascii_minus,
        ..CleanupOptions::default()
    };
    let summary = svc.cleanup_svg_file_with_pdf(
        &args.input,
        &opts,
        args.inspect_only,
        args.output.as_deref(),
        args.pdf_out.as_deref(),
    )?;

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(format_svg_cleanup_markdown(&args.input, &summary).as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &summary)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn run_finish<W: Write>(args: FinishArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    let output_dir = args.output_dir.unwrap_or_else(|| {
        args.input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    });

    let export_pdf = args.formats.contains(&ExportFormatItem::Pdf);
    let export_tiff = args.formats.contains(&ExportFormatItem::Tiff);
    let export_png = args.formats.contains(&ExportFormatItem::Png);

    let req = FinishOutputRequest {
        output_dir,
        dpi: args.dpi,
        target_color_mode: None,
        export_pdf,
        export_tiff,
        export_png,
    };

    let outcome = svc
        .finish_output(&args.input, &args.profile, args.variant.as_deref(), req)
        .await?;

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(format_finish_markdown(&outcome).as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &outcome)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn run_fix_submission<W: Write>(
    args: FixSubmissionArgs,
    out: &mut W,
) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    let opened = svc.open_figure(&args.input)?;

    let output_dir = args.output_dir.unwrap_or_else(|| {
        args.input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    });
    let file_stem = args.file_stem.unwrap_or_else(|| {
        let base = args
            .input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("figure");
        format!("{base}_submission")
    });

    let req = FixForSubmissionRequest {
        handle: opened.handle.clone(),
        profile_id: args.profile,
        variant: args.variant,
        column: args.column.into(),
        artboard_scope: parse_artboard_scope_str(&args.artboard),
        output_dir,
        file_stem,
        export_pdf: args.formats.contains(&ExportFormatItem::Pdf),
        export_tiff: args.formats.contains(&ExportFormatItem::Tiff),
        export_png: args.formats.contains(&ExportFormatItem::Png),
        remap_colors: args.remap_colors,
        engine: args.engine.into(),
    };
    let allow_remaining = args.allow_remaining;

    let outcome_res = svc.fix_for_submission(req).await;
    let _ = svc.close_figure(&opened.handle);
    let outcome = outcome_res?;

    // What VectorCraft changed just by opening the file, as a marked-up picture.
    let mut import_diff: Option<(PathBuf, f64)> = None;
    if let Some(import_pdf) = &outcome.vectorcraft_import_pdf
        && let Ok(diff) = svc.diff_figures(
            &FigureSourceRef::Path(args.input.clone()),
            &FigureSourceRef::Path(import_pdf.clone()),
            None,
        )
        && let (Some(before), Some(after)) = (&diff.old_preview, &diff.new_preview)
        && let Ok(picture) = render_diff_preview(before, after, None, 1200, DownscaleFilter::Area)
    {
        let png = import_pdf.with_extension("diff.png");
        write_bytes_atomic(&png, &picture.png_bytes)?;
        import_diff = Some((png, picture.ssim.unwrap_or(1.0)));
    }

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(format_fix_submission_markdown(&args.input, &outcome).as_bytes())?;
            if let Some((png, ssim)) = &import_diff {
                writeln!(
                    out,
                    "- **What VectorCraft changed on opening the file (before any fix):** `{}` (similarity {ssim:.4}; the marked regions are where its reading differs from your original)",
                    png.display()
                )?;
            }
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &outcome)?;
        }
    }
    // The files are written either way; the exit code says whether they are submission-ready.
    if outcome.post_fix_compliance.passed || allow_remaining {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(1))
    }
}

fn run_save_plan<W: Write>(args: SavePlanArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    let opened = svc.open_figure(&args.input)?;
    let scope = parse_artboard_scope_str(&args.artboard);

    let saved_res = svc.save_fix_plan(
        &opened.handle,
        &args.profile,
        args.column.into(),
        scope,
        args.variant.as_deref(),
        args.output.as_deref(),
    );
    let _ = svc.close_figure(&opened.handle);
    let saved = saved_res?;

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(format_saved_plan_markdown(&args.input, &saved).as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &saved)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_panel_style<W: Write>(args: PanelStyleArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    let opened = svc.open_figure(&args.input)?;

    let inspected_res = svc.panel_inspect(PanelInspectRequest {
        handle: opened.handle.clone(),
        artboard_index: args.artboard,
        panel_id: args.panel,
        profile_id: args.profile,
        variant: args.variant,
        set_source_file: None,
        set_script: None,
        reexport_tool: Some(args.tool.into()),
        write_style_path: args.output,
    });
    let _ = svc.close_figure(&opened.handle);
    let outcome = inspected_res?;

    match args.format {
        TextOrJsonFormat::Markdown => {
            out.write_all(format_panel_style_markdown(&args.input, &outcome).as_bytes())?;
        }
        TextOrJsonFormat::Json => {
            write_json_line(out, &outcome)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_profiles<W: Write>(args: ProfilesArgs, out: &mut W) -> Result<ExitCode, CliError> {
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    if let Some(id) = &args.id {
        let resolved = svc.get_profile(id, args.variant.as_deref())?;
        match args.format {
            TextOrJsonFormat::Markdown => {
                out.write_all(format_resolved_profile_markdown(&resolved).as_bytes())?;
            }
            TextOrJsonFormat::Json => {
                write_json_line(out, &resolved)?;
            }
        }
    } else {
        let summaries = svc.list_profiles();
        match args.format {
            TextOrJsonFormat::Markdown => {
                out.write_all(format_profile_summaries_markdown(&summaries).as_bytes())?;
            }
            TextOrJsonFormat::Json => {
                write_json_line(out, &summaries)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use figmend_rules::ArtboardScope;

    use super::*;

    #[test]
    fn clap_parses_all_column_aliases_and_artboard_scopes() {
        let c1 = Cli::try_parse_from([
            "figmend",
            "check",
            "figures/",
            "--profile",
            "nature",
            "--column",
            "one_and_half",
            "--artboard",
            "2",
            "--ci",
            "--format",
            "sarif",
        ])
        .expect("parse one_and_half");
        if let Command::Check(args) = c1.command {
            assert_eq!(args.parsed_artboard_scope(), ArtboardScope::Index(2));
            assert!(args.ci);
            assert_eq!(args.format, CheckOutputFormat::Sarif);
        } else {
            panic!("expected Check command");
        }

        let c2 = Cli::try_parse_from([
            "figmend",
            "check",
            "All_Figures.ai",
            "--column",
            "one-and-half",
            "--artboard",
            "Extended Data Fig 1",
        ])
        .expect("parse named artboard");
        if let Command::Check(args) = c2.command {
            assert_eq!(
                args.parsed_artboard_scope(),
                ArtboardScope::Name("Extended Data Fig 1".to_owned())
            );
        } else {
            panic!("expected Check command");
        }
    }
}
