use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use figmend_mcp::ToolsExposureMode;
use figmend_plan::ReexportTool;
use figmend_rules::{ArtboardScope, ColumnSpec};

/// FigMend: pure-Rust MCP server and CLI for journal-compliant `.ai`/`.pdf` scientific figures
/// and live-text AI-SVG cleanup.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "figmend",
    version,
    about = "MCP server and CLI for journal-compliant scientific figures (.ai, .pdf) and AI-SVG cleanup",
    propagate_version = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Run the FigMend MCP JSON-RPC 2.0 server over stdio (`2024-11-05` / `2025-03-26` / `2025-06-18`).
    Mcp(McpArgs),
    /// Check a single `.ai`/`.pdf` figure or directory of figures against a journal profile.
    Check(CheckArgs),
    /// Compute semantic structural deltas and an optional visual SSIM diff PNG between two figures.
    Diff(DiffArgs),
    /// Execute the parallel privacy-safe `.ai`/`.pdf` corpus harness.
    Corpus(CorpusArgs),
    /// Run built-in latency benchmarks against their performance budgets.
    Bench(BenchArgs),
    /// Report environment readiness (VectorCraft, PDF engine, Ghostscript, Illustrator, fonts).
    Doctor(DoctorArgs),
    /// Detect AI-SVG pathologies and run the live-text-preserving SVG cleanup pipeline (with optional vector PDF output).
    CleanupSvg(CleanupSvgArgs),
    /// Produce journal-ready PDF, compact LZW Predictor=2 TIFF, PNG, and cryptographic provenance.json.
    Finish(FinishArgs),
    /// Plan and apply headless Option B compliance fixes on a copy and export submission-ready PDF/TIFF/PNG + provenance.json.
    FixSubmission(FixSubmissionArgs),
    /// Save a portable cross-engine `.figmend-plan.json` fix plan for an Illustrator collaborator.
    SavePlan(SavePlanArgs),
    /// Inspect embedded plot panels and emit calibrated `.mplstyle`, `ggplot2`, or `Prism` style specs.
    PanelStyle(PanelStyleArgs),
    /// List built-in/custom journal profiles or inspect a resolved profile and variant.
    Profiles(ProfilesArgs),
    /// Measure a finished file (PDF, TIFF, PNG, JPEG) as the journal will receive it.
    Verify(VerifyArgs),
    /// Render a figure to a PNG and print the PNG's path.
    Snapshot(SnapshotArgs),
    /// List a figure's artboards, panels, panel labels, text and images.
    Info(InfoArgs),
    /// Write FigMend's instructions for coding agents into a folder that has none.
    Init(InitArgs),
}

#[derive(Debug, Clone, Args)]
pub struct VerifyArgs {
    /// The finished file: `.pdf`, `.ai`, `.tif`, `.tiff`, `.png`, `.jpg` or `.jpeg`.
    pub file: PathBuf,
    /// Journal profile ID.
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Optional journal profile variant.
    #[arg(long)]
    pub variant: Option<String>,
    /// Output format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SimulateArg {
    Deuteranopia,
    Protanopia,
    Tritanopia,
    #[value(alias = "grayscale")]
    Greyscale,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotArgs {
    /// Input `.ai` or `.pdf` figure path.
    pub input: PathBuf,
    /// 0-based artboard index.
    #[arg(long, default_value_t = 0)]
    pub artboard: usize,
    /// Width of the PNG in pixels.
    #[arg(long, default_value_t = 800)]
    pub width: u32,
    /// Mark the findings of a compliance check on the image.
    #[arg(long)]
    pub overlay: bool,
    /// Show the figure as readers with this colour vision, or a greyscale print, see it.
    #[arg(long, value_enum)]
    pub simulate: Option<SimulateArg>,
    /// Journal profile ID used for `--overlay`.
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Target column width used for `--overlay`.
    #[arg(short, long, value_enum, default_value_t = ColumnArg::Auto)]
    pub column: ColumnArg,
    /// Where to write the PNG (default: a file in the system temporary folder).
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct InfoArgs {
    /// Input `.ai` or `.pdf` figure path.
    pub input: PathBuf,
    /// Output format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
}

#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    /// Project folder (default: the current folder).
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ToolsModeArg {
    /// Probe Adobe Illustrator reachability; expose all 29 tools if available, else 17 headless tools.
    #[default]
    Auto,
    /// Expose only the 17 headless-capable tools (~45% smaller `tools/list` payload).
    Headless,
    /// Expose all 29 tools regardless of Illustrator availability.
    All,
}

impl From<ToolsModeArg> for ToolsExposureMode {
    fn from(value: ToolsModeArg) -> Self {
        match value {
            ToolsModeArg::Auto => Self::Auto,
            ToolsModeArg::Headless => Self::Headless,
            ToolsModeArg::All => Self::All,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
    /// Dynamic MCP `tools/list` exposure mode (`auto`, `headless`, or `all`).
    #[arg(long, env = "FIGMEND_TOOLS_MODE", value_enum, default_value_t = ToolsModeArg::Auto)]
    pub tools_mode: ToolsModeArg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ColumnArg {
    /// Automatically match the closest single / 1.5 / double column width on the profile.
    #[default]
    Auto,
    /// Single-column width (e.g. 89 mm for Nature).
    Single,
    /// 1.5-column width (e.g. 120 mm for Nature).
    #[value(name = "one-and-half", alias = "one_and_half", alias = "1.5")]
    OneAndHalf,
    /// Double-column full page width (e.g. 183 mm for Nature).
    Double,
}

impl From<ColumnArg> for ColumnSpec {
    fn from(value: ColumnArg) -> Self {
        match value {
            ColumnArg::Auto => Self::Auto,
            ColumnArg::Single => Self::Single,
            ColumnArg::OneAndHalf => Self::OneAndHalf,
            ColumnArg::Double => Self::Double,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum CheckOutputFormat {
    /// Human-readable Markdown compliance table and findings.
    #[default]
    Markdown,
    /// Structured JSON report.
    Json,
    /// GitHub Actions workflow commands (`::error` / `::warning`).
    Github,
    /// Static Analysis Results Interchange Format (SARIF 2.1.0) JSON.
    Sarif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum TextOrJsonFormat {
    /// Human-readable Markdown report.
    #[default]
    Markdown,
    /// Structured JSON output.
    Json,
}

#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// Path to a single figure (`.ai`, `.pdf`) or a directory of figures.
    pub target: PathBuf,
    /// Journal profile ID (e.g. `nature`, `science`, `cell_press`, `pnas`, `elsevier`, `jci`, `cancer_research`, `custom`).
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Target column width (`auto`, `single`, `one-and-half`, `double`).
    #[arg(short, long, value_enum, default_value_t = ColumnArg::Auto)]
    pub column: ColumnArg,
    /// Journal profile variant (`main`, `extended_data`, `graphical_abstract`, ...).
    #[arg(long, default_value = "main")]
    pub variant: String,
    /// Artboard scope (`all`, 0-based artboard index like `0`, or artboard name).
    #[arg(long, default_value = "all")]
    pub artboard: String,
    /// Exit with non-zero status code (`1`) when any `Fail` finding or file read error occurs.
    #[arg(long)]
    pub ci: bool,
    /// List every finding on its own row instead of grouping repeated ones (Markdown only).
    #[arg(long)]
    pub every_finding: bool,
    /// Output format (`markdown`, `json`, `github`, `sarif`).
    #[arg(short, long, value_enum, default_value_t = CheckOutputFormat::Markdown)]
    pub format: CheckOutputFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

impl CheckArgs {
    /// Parses `--artboard` into [`ArtboardScope`]: `"all"` -> `All`, integer -> `Index(n)`, otherwise `Name(s)`.
    #[must_use]
    pub fn parsed_artboard_scope(&self) -> ArtboardScope {
        parse_artboard_scope_str(&self.artboard)
    }
}

/// Parses a CLI `--artboard` token (`"all"`, `"0"`, or `"Extended Data Fig 1"`) into [`ArtboardScope`].
#[must_use]
pub fn parse_artboard_scope_str(raw: &str) -> ArtboardScope {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        ArtboardScope::All
    } else if let Ok(idx) = trimmed.parse::<usize>() {
        ArtboardScope::Index(idx)
    } else {
        ArtboardScope::Name(trimmed.to_owned())
    }
}

#[derive(Debug, Clone, Args)]
pub struct DiffArgs {
    /// Path to baseline/older `.ai` or `.pdf` figure.
    pub old: PathBuf,
    /// Path to updated/newer `.ai` or `.pdf` figure.
    pub new: PathBuf,
    /// Optional 0-based artboard index to render for visual diffing (`0` by default).
    #[arg(long)]
    pub artboard: Option<usize>,
    /// Output format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional path to write an annotated visual SSIM diff PNG (`#1..#K` changed-ink callouts).
    #[arg(long)]
    pub visual_out: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum CorpusSubset {
    /// Evaluate every `.ai` and `.pdf` figure in the corpus directory.
    #[default]
    All,
    /// Evaluate a deterministic fast 20-figure subset for pull-request gates.
    Fast,
}

#[derive(Debug, Clone, Args)]
pub struct CorpusArgs {
    /// Corpus directory containing `.ai`/`.pdf` figures (defaults to `FIGMEND_CORPUS_DIR`).
    #[arg(long, env = "FIGMEND_CORPUS_DIR")]
    pub dir: Option<PathBuf>,
    /// Optional directory containing reference Illustrator dumps and PNG renders.
    #[arg(long)]
    pub reference_dir: Option<PathBuf>,
    /// Optional directory where SSIM failure diff heatmaps are written.
    #[arg(long)]
    pub heatmap_dir: Option<PathBuf>,
    /// Journal profile ID used for checker-agreement comparisons.
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Minimum SSIM threshold (`0.95` default) against reference Illustrator PNG renders.
    #[arg(long, default_value_t = 0.95)]
    pub ssim_threshold: f64,
    /// Subset of corpus figures to evaluate (`all` or `fast` = 20 figures).
    #[arg(long, value_enum, default_value_t = CorpusSubset::All)]
    pub subset: CorpusSubset,
    /// Optional path to write the privacy-safe JSON corpus summary atomically.
    #[arg(long)]
    pub json_out: Option<PathBuf>,
    /// Optional path to write the privacy-safe Markdown triage report atomically.
    #[arg(long)]
    pub markdown_out: Option<PathBuf>,
    /// Stdout report format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
}

#[derive(Debug, Clone, Args)]
pub struct BenchArgs {
    /// Number of measured iterations per benchmark case.
    #[arg(short = 'n', long, default_value_t = 5)]
    pub iterations: usize,
    /// Output format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
}

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Output format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct CleanupSvgArgs {
    /// Input `.svg` file path.
    pub input: PathBuf,
    /// Optional output path for the cleaned live-text `.svg` file.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Optional output path to also render a native vector PDF with embedded TrueType `<text>`.
    #[arg(long)]
    pub pdf_out: Option<PathBuf>,
    /// Detect AI-SVG pathologies only without mutating or writing cleaned SVG output.
    #[arg(long)]
    pub inspect_only: bool,
    /// Also strip top-level full-viewBox opaque white background `<rect>` wrappers.
    #[arg(long)]
    pub strip_white_bg: bool,
    /// Minimum before/after render similarity; below it nothing is written (`0` disables the gate).
    #[arg(long, default_value_t = 0.98)]
    pub min_ssim: f64,
    /// Leave ASCII hyphens alone instead of converting numeric ones to a true minus sign.
    #[arg(long)]
    pub keep_ascii_minus: bool,
    /// Output report format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormatItem {
    Pdf,
    #[value(alias = "tif")]
    Tiff,
    Png,
}

#[derive(Debug, Clone, Args)]
pub struct FinishArgs {
    /// Input exported `.pdf` file path.
    pub input: PathBuf,
    /// Journal profile ID (e.g. `nature`, `science`, `cell_press`).
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Optional journal profile variant (`main`, `extended_data`, `graphical_abstract`, ...).
    #[arg(long)]
    pub variant: Option<String>,
    /// Output directory for finished PDF, LZW Predictor=2 TIFF, PNG, and `<stem>.provenance.json`.
    #[arg(short, long)]
    pub output_dir: Option<PathBuf>,
    /// Comma-separated list of output formats to generate (`pdf,tiff,png`).
    #[arg(long, value_enum, value_delimiter = ',', default_values_t = vec![ExportFormatItem::Pdf, ExportFormatItem::Tiff])]
    pub formats: Vec<ExportFormatItem>,
    /// Override rasterization DPI (defaults to the profile's combination/photo minimum DPI).
    #[arg(long)]
    pub dpi: Option<f64>,
    /// Output report format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum EngineArg {
    #[default]
    Auto,
    Pdf,
    #[value(name = "vectorcraft")]
    VectorCraft,
}

impl From<EngineArg> for figmend_core::FixEngine {
    fn from(value: EngineArg) -> Self {
        match value {
            EngineArg::Auto => Self::Auto,
            EngineArg::Pdf => Self::Pdf,
            EngineArg::VectorCraft => Self::VectorCraft,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct FixSubmissionArgs {
    /// Input `.ai` or `.pdf` figure path (left 100% untouched on disk).
    pub input: PathBuf,
    /// Journal profile ID (e.g. `nature`, `science`, `cell_press`).
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Output directory for fixed submission PDF, LZW Predictor=2 TIFF, PNG, compliance report, and provenance.json.
    #[arg(short = 'o', long = "output-dir", visible_alias = "out-dir")]
    pub output_dir: Option<PathBuf>,
    /// Optional output file stem (defaults to `<input_stem>_submission`).
    #[arg(long)]
    pub file_stem: Option<String>,
    /// Target column width (`auto`, `single`, `one-and-half`, `double`).
    #[arg(short, long, value_enum, default_value_t = ColumnArg::Auto)]
    pub column: ColumnArg,
    /// Optional journal profile variant (`main`, `extended_data`, `graphical_abstract`, ...).
    #[arg(long)]
    pub variant: Option<String>,
    /// Artboard scope (`all`, 0-based artboard index like `0`, or artboard name).
    #[arg(long, default_value = "all")]
    pub artboard: String,
    /// Comma-separated list of output formats to generate (`pdf,tiff,png`).
    #[arg(long, value_enum, value_delimiter = ',', default_values_t = vec![ExportFormatItem::Pdf, ExportFormatItem::Tiff])]
    pub formats: Vec<ExportFormatItem>,
    /// Recolour vector fills and strokes to a colour-blind-safe palette (off by default).
    #[arg(long)]
    pub remap_colors: bool,
    /// Exit 0 even when compliance failures remain after fixing.
    #[arg(long)]
    pub allow_remaining: bool,
    /// Engine that applies the fixes: `auto` and `pdf` are FigMend's own PDF engine;
    /// `vectorcraft` uses an installed VectorCraft, which fixes far more but is alpha software
    /// (compare its output with your original).
    #[arg(long, value_enum, default_value_t = EngineArg::Auto)]
    pub engine: EngineArg,
    /// Output report format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct SavePlanArgs {
    /// Input `.ai` or `.pdf` figure path.
    pub input: PathBuf,
    /// Journal profile ID (e.g. `nature`, `science`, `cell_press`).
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Optional output path for the `.figmend-plan.json` file (defaults to `<stem>.figmend-plan.json`).
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Target column width (`auto`, `single`, `one-and-half`, `double`).
    #[arg(short, long, value_enum, default_value_t = ColumnArg::Auto)]
    pub column: ColumnArg,
    /// Optional journal profile variant (`main`, `extended_data`, `graphical_abstract`, ...).
    #[arg(long)]
    pub variant: Option<String>,
    /// Artboard scope (`all`, 0-based artboard index like `0`, or artboard name).
    #[arg(long, default_value = "all")]
    pub artboard: String,
    /// Output report format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum StyleToolArg {
    #[default]
    Matplotlib,
    Ggplot2,
    Prism,
}

impl From<StyleToolArg> for ReexportTool {
    fn from(value: StyleToolArg) -> Self {
        match value {
            StyleToolArg::Matplotlib => Self::Matplotlib,
            StyleToolArg::Ggplot2 => Self::Ggplot2,
            StyleToolArg::Prism => Self::Prism,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct PanelStyleArgs {
    /// Input `.ai` or `.pdf` figure path.
    pub input: PathBuf,
    /// Optional panel ID or panel label (e.g. `a` or `ab0_panel_1`; inspects all panels when omitted).
    #[arg(long)]
    pub panel: Option<String>,
    /// Plotting tool specification to emit (`matplotlib`, `ggplot2`, or `prism`).
    #[arg(long, value_enum, default_value_t = StyleToolArg::Matplotlib)]
    pub tool: StyleToolArg,
    /// Optional path to write the generated `.mplstyle` / `.R` / Prism JSON style file.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Journal profile ID (e.g. `nature`, `science`, `cell_press`).
    #[arg(short, long, default_value = "nature")]
    pub profile: String,
    /// Target column width (`auto`, `single`, `one-and-half`, `double`).
    #[arg(short, long, value_enum, default_value_t = ColumnArg::Auto)]
    pub column: ColumnArg,
    /// Optional journal profile variant (`main`, `extended_data`, `graphical_abstract`, ...).
    #[arg(long)]
    pub variant: Option<String>,
    /// Optional 0-based artboard index filter.
    #[arg(long)]
    pub artboard: Option<usize>,
    /// Output report format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct ProfilesArgs {
    /// Optional profile ID to resolve and inspect (omit to list all available profiles).
    pub id: Option<String>,
    /// Optional profile variant (`main`, `extended_data`, `graphical_abstract`, ...).
    #[arg(long)]
    pub variant: Option<String>,
    /// Output format (`markdown` or `json`).
    #[arg(short, long, value_enum, default_value_t = TextOrJsonFormat::Markdown)]
    pub format: TextOrJsonFormat,
    /// Optional directory containing custom user `*.yaml` journal profiles.
    #[arg(long, env = "FIGMEND_PROFILES_DIR")]
    pub profiles_dir: Option<PathBuf>,
}
