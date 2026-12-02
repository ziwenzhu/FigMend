use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use figmend_core::{
    BatchCheckReport, DoctorReport, PanelInspectOutcome, SavedPlanArtifact,
    SubmissionExportOutcome, SvgCleanupSummary,
};
use figmend_pdf::FinishPdfOutcome;
use figmend_rules::{ComplianceReport, Finding, ProfileSummary, ResolvedProfile, RuleId, Severity};
use serde_json::{Value, json};

/// Normalizes a filesystem path into a forward-slash relative URI suitable for SARIF 2.1.0
/// `artifactLocation.uri` and GitHub Actions `file=` annotations.
#[must_use]
pub fn normalize_artifact_uri(path: &Path) -> String {
    let rel = std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(&cwd).ok())
        .unwrap_or(path);
    let forward = rel.display().to_string().replace('\\', "/");
    forward.trim_start_matches("./").to_owned()
}

fn rule_id_slug(rule: RuleId) -> String {
    serde_json::to_value(rule)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{rule:?}").to_ascii_lowercase())
}

fn sarif_level(severity: Severity) -> &'static str {
    match severity {
        Severity::Fail => "error",
        Severity::Warn => "warning",
        Severity::Pass => "note",
    }
}

fn escape_github_message(raw: &str) -> String {
    raw.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn escape_github_property(raw: &str) -> String {
    escape_github_message(raw)
        .replace(':', "%3A")
        .replace(',', "%2C")
}

/// Splits a finding message into a template and the first quoted item in it:
/// `"Text '20' printed size is 7.50 pt"` -> (`"Text '…' printed size is 7.50 pt"`, `Some("20")`).
fn message_template(message: &str) -> (String, Option<&str>) {
    if let Some(open) = message.find('\'')
        && let Some(len) = message[open + 1..].find('\'')
    {
        let quoted = &message[open + 1..open + 1 + len];
        let template = format!("{}…{}", &message[..=open], &message[open + 1 + len..]);
        (template, Some(quoted))
    } else {
        (message.to_owned(), None)
    }
}

/// Findings that differ only in the quoted item they name, collapsed into one row.
struct FindingGroup<'a> {
    first: &'a Finding,
    template: String,
    count: usize,
    examples: Vec<&'a str>,
}

/// Groups findings by severity, rule and message template, failures first, otherwise in
/// order of first appearance.
fn group_findings(findings: &[Finding]) -> Vec<FindingGroup<'_>> {
    let mut groups: Vec<FindingGroup<'_>> = Vec::new();
    for f in findings {
        let (template, quoted) = message_template(&f.message);
        if let Some(g) = groups.iter_mut().find(|g| {
            g.first.severity == f.severity && g.first.rule_id == f.rule_id && g.template == template
        }) {
            g.count += 1;
            if let Some(q) = quoted
                && g.examples.len() < 4
                && !g.examples.contains(&q)
            {
                g.examples.push(q);
            }
        } else {
            groups.push(FindingGroup {
                first: f,
                template,
                count: 1,
                examples: quoted.into_iter().collect(),
            });
        }
    }
    groups.sort_by_key(|g| match g.first.severity {
        Severity::Fail => 0,
        Severity::Warn => 1,
        Severity::Pass => 2,
    });
    groups
}

/// Renders a single-file [`ComplianceReport`] as human-readable Markdown, with findings that
/// differ only in the item they name collapsed into one counted row.
#[must_use]
pub fn format_single_compliance_markdown(target: &Path, report: &ComplianceReport) -> String {
    format_single_compliance_markdown_with(target, report, false)
}

/// As [`format_single_compliance_markdown`]; `every_finding` lists each finding on its own row.
#[must_use]
pub fn format_single_compliance_markdown_with(
    target: &Path,
    report: &ComplianceReport,
    every_finding: bool,
) -> String {
    let mut md = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "## FigMend Compliance Report — `{}`\n",
        target.display()
    );
    let _ = writeln!(
        md,
        "- **Profile:** `{}` (`{}`)",
        report.profile_id, report.variant
    );
    let _ = writeln!(md, "- **Status:** **{status}**");
    let _ = writeln!(
        md,
        "- **Findings:** {} failure(s), {} warning(s) ({} pasteboard scratch item(s) ignored)\n",
        report.fail_count, report.warn_count, report.ignored_pasteboard_items
    );

    if report.findings.is_empty() {
        let _ = writeln!(md, "All checked rules passed with zero warnings.");
        return md;
    }

    if !every_finding {
        let groups = group_findings(&report.findings);
        let _ = writeln!(
            md,
            "| Severity | Rule | Count | Finding | Examples | Suggested fix |"
        );
        let _ = writeln!(md, "|---|---|---:|---|---|---|");
        for g in &groups {
            let sev = match g.first.severity {
                Severity::Fail => "FAIL",
                Severity::Warn => "WARN",
                Severity::Pass => "PASS",
            };
            let message = if g.count > 1 {
                g.template.as_str()
            } else {
                g.first.message.as_str()
            };
            let examples = if g.count > 1 && !g.examples.is_empty() {
                let mut list = g
                    .examples
                    .iter()
                    .map(|e| format!("`{}`", e.trim().replace('`', "'")))
                    .collect::<Vec<_>>()
                    .join(", ");
                if g.count > g.examples.len() {
                    list.push_str(", …");
                }
                list
            } else {
                "—".to_owned()
            };
            let fix = g.first.suggested_fix.as_deref().unwrap_or("—");
            let _ = writeln!(
                md,
                "| {} | `{}` | {} | {} | {} | {} |",
                sev,
                rule_id_slug(g.first.rule_id),
                g.count,
                message.replace('|', "\\|"),
                examples.replace('|', "\\|"),
                fix.replace('|', "\\|")
            );
        }
        let _ = writeln!(
            md,
            "\n{} finding(s) in {} group(s). Use `--every-finding` or `--format json` for the full list.",
            report.findings.len(),
            groups.len()
        );
        return md;
    }

    let _ = writeln!(md, "| # | Severity | Rule | Artboard | Panel | Message |");
    let _ = writeln!(md, "|---:|---|---|---|---|---|");
    for f in &report.findings {
        let sev = match f.severity {
            Severity::Fail => "FAIL",
            Severity::Warn => "WARN",
            Severity::Pass => "PASS",
        };
        let ab = f
            .artboard_index
            .map_or_else(|| "—".to_owned(), |i| i.to_string());
        let panel = f.panel_id.as_deref().unwrap_or("—");
        let rule = rule_id_slug(f.rule_id);
        let msg = f.message.replace('|', "\\|");
        let _ = writeln!(
            md,
            "| #{} | {} | `{}` | {} | {} | {} |",
            f.number, sev, rule, ab, panel, msg
        );
    }
    md
}

/// Renders a folder [`BatchCheckReport`] as Markdown.
#[must_use]
pub fn format_batch_compliance_markdown(batch: &BatchCheckReport) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "## FigMend Folder Check (`{}` / `{}`)\n",
        batch.profile_id, batch.variant
    );
    let _ = writeln!(
        md,
        "- **Total figures:** {} ({} passed, {} failed)\n",
        batch.total_files, batch.passed_files, batch.failed_files
    );
    md.push_str(&batch.markdown_table);
    md
}

/// Emits GitHub Actions workflow commands (`::error` / `::warning`) for a single figure.
#[must_use]
pub fn format_single_compliance_github(target: &Path, report: &ComplianceReport) -> String {
    let uri = escape_github_property(&normalize_artifact_uri(target));
    format_findings_github(&uri, &report.findings)
}

/// Emits GitHub Actions workflow commands (`::error` / `::warning`) for a directory scan.
#[must_use]
pub fn format_batch_compliance_github(batch: &BatchCheckReport) -> String {
    let mut out = String::new();
    for entry in &batch.entries {
        let uri = escape_github_property(&normalize_artifact_uri(Path::new(&entry.path)));
        if let Some(err) = &entry.error {
            let _ = writeln!(
                out,
                "::error file={uri},line=1,title=figmend(figure_open_error)::{}",
                escape_github_message(err)
            );
        }
        if let Some(rep) = &entry.report {
            out.push_str(&format_findings_github(&uri, &rep.findings));
        }
    }
    out
}

fn format_findings_github(escaped_uri: &str, findings: &[Finding]) -> String {
    let mut out = String::new();
    for f in findings {
        let cmd = match f.severity {
            Severity::Fail => "error",
            Severity::Warn => "warning",
            Severity::Pass => "notice",
        };
        let rule = rule_id_slug(f.rule_id);
        let full_msg = match &f.suggested_fix {
            Some(fix) => format!("{} (Suggested fix: {})", f.message, fix),
            None => f.message.clone(),
        };
        let _ = writeln!(
            out,
            "::{cmd} file={escaped_uri},line=1,title=figmend({rule})::{}",
            escape_github_message(&full_msg)
        );
    }
    out
}

/// Builds a valid SARIF 2.1.0 JSON document from one or more `(uri, Option<&ComplianceReport>, Option<&str>)` entries.
#[must_use]
pub fn build_sarif_report(entries: &[(&Path, Option<&ComplianceReport>, Option<&str>)]) -> Value {
    let mut rules_map: BTreeMap<String, Value> = BTreeMap::new();
    let mut results: Vec<Value> = Vec::new();

    for (path, report_opt, err_opt) in entries {
        let uri = normalize_artifact_uri(path);
        if let Some(err_msg) = err_opt {
            let rid = "figure_open_error".to_owned();
            rules_map.entry(rid.clone()).or_insert_with(|| {
                json!({
                    "id": rid,
                    "shortDescription": { "text": "Figure failed to open or parse headlessly" }
                })
            });
            results.push(json!({
                "ruleId": "figure_open_error",
                "level": "error",
                "message": { "text": *err_msg },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": uri },
                        "region": { "startLine": 1, "startColumn": 1 }
                    }
                }]
            }));
        }

        if let Some(rep) = report_opt {
            for f in &rep.findings {
                let rid = rule_id_slug(f.rule_id);
                rules_map.entry(rid.clone()).or_insert_with(|| {
                    json!({
                        "id": rid,
                        "shortDescription": {
                            "text": format!("FigMend journal compliance rule '{}'", rule_id_slug(f.rule_id))
                        }
                    })
                });
                let text = match &f.suggested_fix {
                    Some(fix) => format!("[#{}] {} Suggested fix: {}", f.number, f.message, fix),
                    None => format!("[#{}] {}", f.number, f.message),
                };
                results.push(json!({
                    "ruleId": rid,
                    "level": sarif_level(f.severity),
                    "message": { "text": text },
                    "locations": [{
                        "physicalLocation": {
                            "artifactLocation": { "uri": uri },
                            "region": { "startLine": 1, "startColumn": 1 }
                        }
                    }]
                }));
            }
        }
    }

    let rules: Vec<Value> = rules_map.into_values().collect();
    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "FigMend",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://github.com/ziwenzhu/FigMend",
                    "rules": rules
                }
            },
            "results": results
        }]
    })
}

/// Formats [`DoctorReport`] as human-readable Markdown.
#[must_use]
pub fn format_doctor_markdown(doc: &DoctorReport) -> String {
    let mut md = String::new();
    let overall = if doc.ok { "READY" } else { "DEGRADED" };
    let _ = writeln!(md, "## FigMend Environment Doctor — **{overall}**\n");
    let _ = writeln!(
        md,
        "- **Built-in PDF engine (`hayro` + `lopdf`):** {}",
        if doc.vectorcraft.pure_rust_pdf_fallback_ready {
            "ready"
        } else {
            "unavailable"
        }
    );
    let _ = writeln!(
        md,
        "- **VectorCraft headless adapter:** in-process={}, cli_available={} (pinned rev `{}`)",
        doc.vectorcraft.in_process_vc_compiled,
        doc.vectorcraft.cli_available,
        doc.vectorcraft.vectorcraft_pinned_rev
    );
    let _ = writeln!(
        md,
        "- **Ghostscript (optional, embeds fonts):** available={}",
        doc.vectorcraft.ghostscript.available
    );
    let _ = writeln!(
        md,
        "- **Adobe Illustrator (`{}`):** live={}, installed={}",
        doc.illustrator.platform_transport, doc.illustrator.available, doc.illustrator.installed
    );
    let _ = writeln!(
        md,
        "- **Built-in journal profiles:** {}\n",
        doc.builtin_profile_count
    );

    let _ = writeln!(md, "### Scientific Font Readiness\n");
    for (fam, present) in &doc.fonts.genuine_installed {
        let mark = if *present { "installed" } else { "missing" };
        let _ = writeln!(md, "- `{fam}` (genuine): **{mark}**");
    }
    for bundled in &doc.fonts.bundled_layout_metric_tables {
        let _ = writeln!(md, "- Bundled metric table: {bundled}");
    }
    if let Some(note) = &doc.fonts.linux_font_guidance {
        let _ = writeln!(md, "\n> **Note:** {note}");
    }
    md
}

/// Formats [`SvgCleanupSummary`] as human-readable Markdown.
#[must_use]
pub fn format_svg_cleanup_markdown(input: &Path, summary: &SvgCleanupSummary) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "## FigMend AI-SVG Cleanup — `{}`\n", input.display());
    let _ = writeln!(md, "- **Inspect only:** `{}`", summary.inspect_only);
    let _ = writeln!(
        md,
        "- **Detected pathologies before cleanup:** {}",
        summary.issues_before.issues.len()
    );
    if let Some(c) = &summary.cleanup {
        let _ = writeln!(
            md,
            "- **Nodes:** {} -> {} | **Bytes:** {} -> {}",
            c.node_count_before, c.node_count_after, c.byte_size_before, c.byte_size_after
        );
        let _ = writeln!(
            md,
            "- **Live `<text>` elements:** {} -> {} (merged runs: {})",
            c.live_text_count_before, c.live_text_count_after, c.merged_text_count
        );
        let _ = writeln!(
            md,
            "- **Simplified paths:** {} ({} -> {} segments)",
            c.simplified_path_count, c.segments_before, c.segments_after
        );
        let _ = writeln!(md, "- **Render SSIM (`resvg` oracle):** `{:.5}`", c.ssim);
    }
    if let Some(out) = &summary.output_path {
        let _ = writeln!(md, "- **Cleaned SVG written to:** `{}`", out.display());
    }
    if let Some(pdf_out) = &summary.pdf_output_path {
        let _ = writeln!(md, "- **Vector PDF written to:** `{}`", pdf_out.display());
    }
    md
}

/// Formats [`FinishPdfOutcome`] as human-readable Markdown.
#[must_use]
pub fn format_finish_markdown(outcome: &FinishPdfOutcome) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "## FigMend Submission Finishing Complete\n");
    if let Some(pdf) = &outcome.pdf_output_path {
        let _ = writeln!(md, "- **PDF output:** `{}`", pdf.display());
    }
    if let Some(tiff) = &outcome.tiff_output_path {
        let _ = writeln!(
            md,
            "- **TIFF output (LZW + Horizontal Predictor=2):** `{}`",
            tiff.display()
        );
    }
    if let Some(png) = &outcome.png_output_path {
        let _ = writeln!(md, "- **PNG output:** `{}`", png.display());
    }
    let _ = writeln!(
        md,
        "- **Cryptographic provenance manifest:** `{}`",
        outcome.provenance_path.display()
    );
    // Say only what was checked: an image counts as verified when it was read back from the
    // exported PDF with the same pixel hash. Raster-only exports cannot be checked that way.
    let summary = outcome.provenance.integrity_summary();
    let integrity = if outcome.provenance.verify_research_integrity().is_err() {
        "FAILED (an embedded image changed or is missing in the export)".to_owned()
    } else if summary.verified_unmodified + summary.not_verified + summary.verified_changed == 0 {
        "no embedded images to check".to_owned()
    } else if summary.not_verified == 0 && summary.verified_changed == 0 {
        format!(
            "VERIFIED ({} embedded image(s) read back from the exported PDF with identical pixels)",
            summary.verified_unmodified
        )
    } else if summary.not_verified > 0 && summary.verified_unmodified == 0 {
        format!(
            "NOT CHECKED ({} embedded image(s); only a vector PDF export can be read back)",
            summary.not_verified
        )
    } else {
        format!(
            "PARTLY CHECKED ({} identical, {} colour-converted, {} not checked)",
            summary.verified_unmodified, summary.verified_changed, summary.not_verified
        )
    };
    let _ = writeln!(md, "- **Research integrity check:** **{integrity}**");
    md
}

/// Formats the profile catalog list (`figmend profiles`) as a Markdown table.
#[must_use]
pub fn format_profile_summaries_markdown(summaries: &[ProfileSummary]) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "## FigMend Journal Profiles ({})\n", summaries.len());
    let _ = writeln!(
        md,
        "| ID | Journal / Publisher | Variants | Last Verified | Status |"
    );
    let _ = writeln!(md, "|---|---|---|---|---|");
    for s in summaries {
        let variants = if s.variants.is_empty() {
            "main".to_owned()
        } else {
            s.variants.join(", ")
        };
        let verified = s.last_verified.as_deref().unwrap_or("—");
        let status = if s
            .staleness_warning
            .as_deref()
            .is_some_and(|w| w.contains("has not been verified"))
        {
            "NOT VERIFIED"
        } else if s.staleness_warning.is_some() {
            "STALE (>12 mo)"
        } else {
            "current"
        };
        let _ = writeln!(
            md,
            "| `{}` | {} | `{}` | {} | {} |",
            s.id, s.name, variants, verified, status
        );
    }
    md
}

/// Formats a single [`ResolvedProfile`] (`figmend profiles <id>`) as Markdown.
#[must_use]
pub fn format_resolved_profile_markdown(p: &ResolvedProfile) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "## Profile `{}` — {} (variant: `{}`)\n",
        p.id, p.name, p.active_variant
    );
    let mid = p
        .widths_mm
        .one_and_half
        .map_or_else(|| "—".to_owned(), |w| format!("{:.2} mm", w.value()));
    let _ = writeln!(
        md,
        "- **Column widths:** single `{:.2} mm` | 1.5-col `{mid}` | double `{:.2} mm` (max height `{:.2} mm`)",
        p.widths_mm.single.value(),
        p.widths_mm.double.value(),
        p.max_height_mm.value()
    );
    let _ = writeln!(
        md,
        "- **Allowed fonts:** `{}` (`{:.1}`–`{:.1} pt`; panel label `{:.1} pt` `{}`)",
        p.fonts.allowed.join(", "),
        p.fonts.min_size_pt.value(),
        p.fonts.max_size_pt.value(),
        p.fonts.panel_label.size_pt.value(),
        p.fonts.panel_label.style
    );
    let _ = writeln!(
        md,
        "- **Minimum stroke width:** `{:.2} pt`",
        p.min_line_width_pt.value()
    );
    let _ = writeln!(
        md,
        "- **Minimum raster DPI:** photo `{:.0}` | combination `{:.0}` | line art `{:.0}` | effects `{:.0}`",
        p.raster.photo_min_dpi.value(),
        p.raster.combination_min_dpi.value(),
        p.raster.line_art_min_dpi.value(),
        p.raster.min_effects_dpi.value()
    );
    let _ = writeln!(
        md,
        "- **Color & formats:** `{:?}` (min CVD ΔE₀₀ `{:.1}`), max `{:.1} MB`, preferred `[{}]`",
        p.color.mode,
        p.color.min_cvd_delta_e,
        p.formats.max_file_size_mb,
        p.formats.preferred.join(", ")
    );
    let _ = writeln!(
        md,
        "- **Available variants:** `{}`",
        p.available_variants.join(", ")
    );
    let _ = writeln!(
        md,
        "- **Source guidelines:** {} (verified `{}`)",
        p.source_url, p.last_verified
    );
    md
}

/// Formats [`SubmissionExportOutcome`] (`figmend fix-submission`) as human-readable Markdown.
#[must_use]
pub fn format_fix_submission_markdown(input: &Path, outcome: &SubmissionExportOutcome) -> String {
    let mut md = String::new();
    let status = if outcome.post_fix_compliance.passed {
        "PASS"
    } else {
        "REQUIRES MANUAL ATTENTION"
    };
    let _ = writeln!(
        md,
        "## FigMend Headless Submission Export — `{}`\n",
        input.display()
    );
    let _ = writeln!(
        md,
        "- **Engine:** {}",
        match outcome.engine.as_str() {
            "vectorcraft" => "VectorCraft (headless, on a temporary copy)",
            _ => "FigMend's PDF engine",
        }
    );
    for note in &outcome.engine_notes {
        let _ = writeln!(md, "  - {note}");
    }
    let _ = writeln!(
        md,
        "- **Planned Option B operations applied on copy:** {}",
        outcome.planned_ops_count
    );
    let _ = writeln!(
        md,
        "- **Post-fix compliance:** **{status}** ({} failure(s), {} warning(s))",
        outcome.post_fix_compliance.fail_count, outcome.post_fix_compliance.warn_count
    );
    if let Some(pdf) = &outcome.finish_outcome.pdf_output_path {
        let _ = writeln!(md, "- **PDF output:** `{}`", pdf.display());
    }
    if let Some(tiff) = &outcome.finish_outcome.tiff_output_path {
        let _ = writeln!(
            md,
            "- **TIFF output (LZW + Horizontal Predictor=2):** `{}`",
            tiff.display()
        );
    }
    if let Some(png) = &outcome.finish_outcome.png_output_path {
        let _ = writeln!(md, "- **PNG output:** `{}`", png.display());
    }
    let _ = writeln!(
        md,
        "- **Compliance report:** `{}`",
        outcome.report_markdown_path.display()
    );
    let _ = writeln!(
        md,
        "- **Cryptographic provenance manifest:** `{}`",
        outcome.finish_outcome.provenance_path.display()
    );
    md
}

/// Formats [`SavedPlanArtifact`] (`figmend save-plan`) as human-readable Markdown.
#[must_use]
pub fn format_saved_plan_markdown(input: &Path, saved: &SavedPlanArtifact) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "## FigMend Portable Fix Plan — `{}`\n", input.display());
    let _ = writeln!(md, "- **Plan file:** `{}`", saved.plan_path.display());
    let _ = writeln!(md, "- **Planned operations:** {}", saved.ops_count);
    let _ = writeln!(
        md,
        "- **Manual findings requiring author review:** {}",
        saved.manual_findings_count
    );
    md
}

/// Formats [`PanelInspectOutcome`] (`figmend panel-style`) as human-readable Markdown.
#[must_use]
pub fn format_panel_style_markdown(input: &Path, outcome: &PanelInspectOutcome) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "## FigMend Panel Style & Inspection — `{}`\n",
        input.display()
    );
    let _ = writeln!(md, "- **Panels matched:** {}\n", outcome.panels.len());
    for p in &outcome.panels {
        let _ = writeln!(
            md,
            "### Panel `{}` (Artboard {}, `{:.1} x {:.1} mm`)\n",
            p.panel_id,
            p.artboard_index,
            p.bounds_mm.width().value(),
            p.bounds_mm.height().value()
        );
        let _ = writeln!(
            md,
            "- **Recommendation:** `{:?}` — {}",
            p.recommendation, p.reason
        );
        if let Some(stroke) = p.thinnest_stroke_pt {
            let _ = writeln!(md, "- **Thinnest stroke:** `{stroke:.2} pt`");
        }
        if let Some(ppi) = p.min_raster_ppi {
            let _ = writeln!(md, "- **Minimum raster PPI:** `{ppi:.0} ppi`");
        }
        if let Some(path) = &p.written_style_path {
            let _ = writeln!(md, "- **Style file written to:** `{}`", path.display());
        }
        if let Some(spec) = &p.reexport_spec {
            let _ = writeln!(md, "\n```text\n{}\n```\n", spec.style_content.trim_end());
        }
    }
    md
}
