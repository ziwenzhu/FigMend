//! `verify`, `snapshot`, `info` and `init`: commands that let a script or a coding agent look
//! at a figure and at its own output without the MCP server.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use figmend_core::{
    FigmendService, VerifyIssue, probe_raster_file, verify_file_against_profile,
    verify_raster_against_profile, write_bytes_atomic,
};
use figmend_mcp::{
    DownscaleFilter, FindingOverlay, OverlayMode, OverlaySeverity, render_preview_with_overlay,
};
use figmend_model::{RenderOpts, TextRole};
use figmend_rules::{ArtboardScope, ColumnSpec, Severity, VisionSimulation, simulate_srgb8};
use serde_json::json;

use crate::cli::{InfoArgs, InitArgs, SimulateArg, SnapshotArgs, TextOrJsonFormat, VerifyArgs};
use crate::{CliError, build_service_config, write_json_line};

/// Instructions `figmend init` writes for coding agents.
pub const AGENT_INSTRUCTIONS: &str = "\
# Working on figures with FigMend

- Never edit a master `.ai` file directly. Check it with `figmend check`, then either write a
  fixed copy with `figmend fix-submission -o <folder>` or apply changes through the Illustrator
  tools of the MCP server.
- Leave fonts, text sizes and line weights to the journal profile (`figmend profiles <id>`).
  Do not pick them yourself.
- Never trace, redraw or resample data images (micrographs, gels, blots).
- Look before reporting success: `figmend snapshot <file> --overlay` renders the figure with
  the findings marked and prints the PNG's path; `figmend info <file>` lists panels and labels.
- Measure what was written, not the settings: `figmend verify <exported file> --profile <id>`.
- A profile marked \"not verified\" was not checked against the publisher; say so when you
  report a result.
";

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn run_verify<W: Write>(args: VerifyArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.file.exists() {
        return Err(CliError::TargetNotFound(args.file.display().to_string()));
    }
    let svc = FigmendService::new(build_service_config(args.profiles_dir))?;
    let profile = svc.get_profile(&args.profile, args.variant.as_deref())?;
    let mut issues = verify_file_against_profile(&args.file, &profile);
    let mut raster = None;

    match extension(&args.file).as_str() {
        "pdf" | "ai" => {
            let opened = svc.open_figure(&args.file)?;
            let report = svc.check_compliance(
                &opened.handle,
                &args.profile,
                ColumnSpec::Auto,
                ArtboardScope::All,
                args.variant.as_deref(),
            );
            let _ = svc.close_figure(&opened.handle);
            issues.extend(
                report?
                    .findings
                    .into_iter()
                    .filter(|f| f.severity != Severity::Pass)
                    .map(|f| VerifyIssue {
                        severity: f.severity,
                        message: f.message,
                    }),
            );
        }
        "tif" | "tiff" | "png" | "jpg" | "jpeg" => {
            let info = probe_raster_file(&args.file)?;
            issues.extend(verify_raster_against_profile(&info, &profile));
            raster = Some(info);
        }
        other => {
            return Err(CliError::Usage(format!(
                "verify cannot measure .{other} files (supported: pdf, ai, tif, tiff, png, jpg, jpeg)"
            )));
        }
    }

    let fails = issues
        .iter()
        .filter(|i| i.severity == Severity::Fail)
        .count();
    let warns = issues.len() - fails;
    match args.format {
        TextOrJsonFormat::Json => write_json_line(
            out,
            &json!({
                "file": args.file,
                "profile_id": profile.id,
                "passed": fails == 0,
                "fail_count": fails,
                "warn_count": warns,
                "raster": raster,
                "issues": issues,
            }),
        )?,
        TextOrJsonFormat::Markdown => {
            writeln!(
                out,
                "# Verification of `{}` against `{}`: {}\n",
                args.file.display(),
                profile.id,
                if fails == 0 {
                    "passed"
                } else {
                    "FAILED VERIFICATION"
                }
            )?;
            if let Some(r) = &raster {
                writeln!(
                    out,
                    "- Measured: {} x {} px, {}, {}{}{}",
                    r.width_px,
                    r.height_px,
                    r.dpi
                        .map_or("no stored resolution".to_owned(), |d| format!("{d:.0} dpi")),
                    r.color,
                    r.width_mm
                        .zip(r.height_mm)
                        .map(|(w, h)| format!(", prints at {w:.1} x {h:.1} mm"))
                        .unwrap_or_default(),
                    r.compression
                        .as_deref()
                        .map(|c| format!(", compression: {c}"))
                        .unwrap_or_default(),
                )?;
            }
            writeln!(out, "- {fails} failure(s), {warns} warning(s)\n")?;
            // Repeated findings (one per text run) are counted, not listed.
            let mut grouped: BTreeMap<(bool, String), usize> = BTreeMap::new();
            for i in &issues {
                let key: String = i.message.chars().take(160).collect();
                *grouped
                    .entry((i.severity != Severity::Fail, key))
                    .or_default() += 1;
            }
            for ((is_warn, message), n) in grouped.iter().take(60) {
                writeln!(
                    out,
                    "- {} {message}{}",
                    if *is_warn { "warning:" } else { "FAIL:" },
                    if *n > 1 {
                        format!(" (x{n})")
                    } else {
                        String::new()
                    }
                )?;
            }
            if grouped.len() > 60 {
                writeln!(
                    out,
                    "- ... and {} more (use --format json for all)",
                    grouped.len() - 60
                )?;
            }
        }
    }
    Ok(if fails == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

pub fn run_snapshot<W: Write>(args: SnapshotArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let output = args.output.clone().unwrap_or_else(|| {
        let stem = args
            .input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("figure");
        std::env::temp_dir().join(format!("figmend_snapshot_{stem}_ab{}.png", args.artboard))
    });
    if extension(&output) != "png" {
        return Err(CliError::Usage(
            "the snapshot output must be a .png file".to_owned(),
        ));
    }

    let svc = FigmendService::new(build_service_config(args.profiles_dir.clone()))?;
    let opened = svc.open_figure(&args.input)?;
    let rendered = (|| -> Result<_, CliError> {
        if args.overlay {
            svc.check_compliance(
                &opened.handle,
                &args.profile,
                args.column.into(),
                ArtboardScope::Index(args.artboard),
                None,
            )?;
        }
        let mut bundle = svc.render_figure_preview(
            &opened.handle,
            &RenderOpts {
                artboard_index: args.artboard,
                region_mm: None,
                target_width_px: args.width,
                supersample_factor: 2,
            },
        )?;
        if let Some(sim) = args.simulate {
            let sim = match sim {
                SimulateArg::Deuteranopia => VisionSimulation::Deuteranopia,
                SimulateArg::Protanopia => VisionSimulation::Protanopia,
                SimulateArg::Tritanopia => VisionSimulation::Tritanopia,
                SimulateArg::Greyscale => VisionSimulation::Greyscale,
            };
            for px in bundle.preview.rgba.as_chunks_mut::<4>().0 {
                let c = simulate_srgb8([px[0], px[1], px[2]], sim);
                px[..3].copy_from_slice(&c);
            }
        }
        let findings: Vec<FindingOverlay> = bundle
            .compliance
            .iter()
            .filter(|_| args.overlay)
            .flat_map(|rep| &rep.findings)
            .filter(|f| f.artboard_index.is_none_or(|i| i == args.artboard))
            .filter_map(|f| {
                Some(FindingOverlay {
                    number: f.number as u32,
                    severity: match f.severity {
                        Severity::Fail => OverlaySeverity::Fail,
                        Severity::Warn => OverlaySeverity::Warn,
                        Severity::Pass => return None,
                    },
                    bounds_mm: f.bounds?,
                    summary: Some(f.message.clone()),
                })
            })
            .collect();
        Ok(render_preview_with_overlay(
            &bundle.preview,
            None,
            args.width,
            DownscaleFilter::Area,
            if args.overlay {
                OverlayMode::Findings
            } else {
                OverlayMode::None
            },
            &findings,
            &[],
        )?)
    })();
    let _ = svc.close_figure(&opened.handle);
    let img = rendered?;
    write_bytes_atomic(&output, &img.png_bytes)?;
    writeln!(out, "{}", output.display())?;
    Ok(ExitCode::SUCCESS)
}

pub fn run_info<W: Write>(args: InfoArgs, out: &mut W) -> Result<ExitCode, CliError> {
    if !args.input.exists() {
        return Err(CliError::TargetNotFound(args.input.display().to_string()));
    }
    let svc = FigmendService::new(build_service_config(None))?;
    let opened = svc.open_figure(&args.input)?;
    let model = svc.figure_model(&opened.handle);
    let _ = svc.close_figure(&opened.handle);
    let model = model?;

    let lines = model.text_lines(None);
    let mut roles: BTreeMap<String, usize> = BTreeMap::new();
    for l in &lines {
        *roles.entry(format!("{:?}", l.run.role)).or_default() += 1;
    }
    let labels: Vec<_> = lines
        .iter()
        .map(|l| &l.run)
        .filter(|r| r.role == TextRole::PanelLabel)
        .collect();

    if args.format == TextOrJsonFormat::Json {
        write_json_line(
            out,
            &json!({
                "file": args.input,
                "artboards": model.artboards.iter().map(|a| json!({
                    "index": a.index, "name": a.name,
                    "width_mm": a.rect.width().value(), "height_mm": a.rect.height().value(),
                })).collect::<Vec<_>>(),
                "panels": model.panels.iter().map(|p| json!({
                    "id": p.id, "label": p.label, "artboard_index": p.artboard_index,
                    "bounds_mm": p.bounds, "plot_area_mm": p.inner_axes_bounds,
                })).collect::<Vec<_>>(),
                "panel_labels": labels.iter().map(|r| json!({
                    "text": r.content, "size_pt": r.effective_size.value(),
                    "bold": r.weight.is_bold(), "italic": r.italic,
                    "font": r.font_family, "bounds_mm": r.bounds,
                })).collect::<Vec<_>>(),
                "text_lines": lines.len(),
                "text_roles": roles,
                "images": model.rasters.iter().map(|r| json!({
                    "width_px": r.width_px, "height_px": r.height_px,
                    "effective_ppi": r.effective_ppi.value(), "class": r.class,
                    "pixel_hash": r.blake3_hex,
                    "embedded": r.is_embedded, "bounds_mm": r.bounds,
                })).collect::<Vec<_>>(),
                "stroked_paths": model.strokes.len(),
            }),
        )?;
        return Ok(ExitCode::SUCCESS);
    }

    writeln!(out, "# `{}`\n", args.input.display())?;
    writeln!(out, "## Artboards\n")?;
    for a in &model.artboards {
        writeln!(
            out,
            "- {} '{}': {:.1} x {:.1} mm",
            a.index,
            a.name,
            a.rect.width().value(),
            a.rect.height().value()
        )?;
    }
    writeln!(out, "\n## Panels ({})\n", model.panels.len())?;
    if !model.panels.is_empty() {
        writeln!(
            out,
            "| Panel | Label | Left, top (mm) | Size (mm) | Plot area (mm) |\n|---|---|---|---|---|"
        )?;
    }
    for p in &model.panels {
        let b = p.bounds;
        writeln!(
            out,
            "| {} | {} | {:.1}, {:.1} | {:.1} x {:.1} | {} |",
            p.id,
            p.label.as_deref().unwrap_or("-"),
            b.left.value(),
            b.top.value(),
            b.width().value(),
            b.height().value(),
            p.inner_axes_bounds.map_or("-".to_owned(), |x| format!(
                "{:.1} x {:.1} at {:.1}, {:.1}",
                x.width().value(),
                x.height().value(),
                x.left.value(),
                x.top.value()
            ))
        )?;
    }
    writeln!(out, "\n## Panel labels ({})\n", labels.len())?;
    for r in &labels {
        writeln!(
            out,
            "- '{}': {:.1} pt {}{} {} at {:.1}, {:.1} mm",
            r.content,
            r.effective_size.value(),
            if r.weight.is_bold() {
                "bold"
            } else {
                "regular"
            },
            if r.italic { " italic" } else { "" },
            r.font_family,
            r.bounds.left.value(),
            r.bounds.top.value()
        )?;
    }
    writeln!(out, "\n## Text\n\n- {} lines", lines.len())?;
    for (role, n) in &roles {
        writeln!(out, "- {role}: {n}")?;
    }
    writeln!(out, "\n## Images ({})\n", model.rasters.len())?;
    for r in &model.rasters {
        writeln!(
            out,
            "- {} x {} px, {:.0} ppi as placed, {:?}, {}",
            r.width_px,
            r.height_px,
            r.effective_ppi.value(),
            r.class,
            if r.is_embedded { "embedded" } else { "linked" }
        )?;
    }
    writeln!(out, "\n- Stroked paths: {}", model.strokes.len())?;
    Ok(ExitCode::SUCCESS)
}

pub fn run_init<W: Write>(args: InitArgs, out: &mut W) -> Result<ExitCode, CliError> {
    let dir = args.dir.unwrap_or_else(|| ".".into());
    if !dir.is_dir() {
        return Err(CliError::TargetNotFound(dir.display().to_string()));
    }
    if let Some(existing) = ["AGENTS.md", "CLAUDE.md", "GEMINI.md"]
        .iter()
        .map(|f| dir.join(f))
        .find(|p| p.exists())
    {
        writeln!(
            out,
            "{} already exists; nothing was written. Add these instructions to it yourself:\n\n{AGENT_INSTRUCTIONS}",
            existing.display()
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let path = dir.join("AGENTS.md");
    // `create_new` cannot replace a file that appeared since the check above.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?
        .write_all(AGENT_INSTRUCTIONS.as_bytes())?;
    writeln!(out, "Wrote {}", path.display())?;
    Ok(ExitCode::SUCCESS)
}
