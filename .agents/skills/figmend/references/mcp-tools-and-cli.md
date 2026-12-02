# FigMend MCP Resources, Tools & CLI Reference

> **Note.** Not shown in the tables below: `cleanup_svg` takes `min_ssim` (default 0.98) and returns `conservative_reason`; `fix_for_submission` takes `remap_colors` (default false); every tool rejects unknown arguments; `undo` reverses property batches only; the nine Illustrator-mutating tools set `destructiveHint`; `figmend check` has `--every-finding`; `fix-submission` has `--remap-colors` and `--allow-remaining` and exits 1 while failures remain; `cleanup-svg` has `--min-ssim` and `--keep-ascii-minus`. The Illustrator tools have not been validated against Illustrator.

Complete schema reference for `figmend mcp` (`crates/figmend-mcp/src/service_bridge.rs`) and the `figmend` CLI (`crates/figmend-cli/src/cli.rs`).

---

## 1. MCP Server Protocol & Dynamic Tool Exposure

`figmend mcp` speaks JSON-RPC 2.0 over `stdio` supporting MCP protocol versions **`2024-11-05`**, **`2025-03-26`**, and **`2025-06-18`** (including `ToolAnnotations` and `structuredContent` on `CallToolResult`). All binary and library targets enforce `#![deny(clippy::print_stdout)]` so stdout carries strictly valid JSON-RPC frames.

### `--tools-mode` (`FIGMEND_TOOLS_MODE`)

| Mode | Behavior | Advertised Tools |
|---|---|---|
| `auto` *(default)* | Probes `doctor().illustrator.available` once at startup; advertises all 29 tools when Adobe Illustrator is reachable, or only the 17 headless tools when absent (~45% smaller `tools/list` schema payload). | `17` or `29` |
| `headless` | Never exposes Illustrator-only tools, even on macOS/Windows hosts with Illustrator installed. | `17` |
| `all` | Always advertises all 29 tools. Calling an Illustrator-only tool when Illustrator is unreachable returns a domain `CallToolResult` (`isError: true`) with recovery instructions. | `29` |

Custom profile directory override: pass `--profiles-dir <DIR>` or set `FIGMEND_PROFILES_DIR=<DIR>`.

---

## 2. MCP Resources (2 URIs — Zero Schema Token Overhead)

| URI / Template | Kind | MIME Type | Returned Payload |
|---|---|---|---|
| `figmend://profiles` | Direct Resource (`resources/list`) | `application/json` | `{ "count": 8, "profiles": [{ "id", "name", "extends", "source_url", "last_verified", "variants", "staleness_warning" }] }` |
| `figmend://profiles/{id}` | Resource Template (`resources/templates/list`) | `application/json` | Full resolved specification bundle `{ "id", "name", "source_url", "last_verified", "available_variants", "main", "variants" }` for `{id}` (`nature`, `science`, `cell_press`, `pnas`, `elsevier`, `jci`, `cancer_research`, `custom`, or user YAML ID). Supports optional `?variant=<variant>` query (e.g. `figmend://profiles/nature?variant=extended_data`) to return a single `ResolvedProfile`. |

---

## 3. Shared MCP Parameter Types

- **`ColumnSpec`** (`string`, default `"single"`): `"single"` | `"one_and_half"` | `"double"` | `"auto"`. *(Note: CLI `--column` uses `one-and-half` as primary spelling and also accepts `one_and_half` or `1.5`, defaulting to `auto`.)*
- **`ArtboardParam`** (default `"all"`):
  - `"all"` — every artboard in the document
  - `0` or `"0"` — 0-based artboard index
  - `"Extended Data Fig 1"` — case-insensitive artboard name
  - `{ "index": 0 }` / `{ "name": "..." }` — structured `ArtboardScope`
- **`FlexibleSourceInput`**: Plain string (`"fig_0001"` handle or `"figures/Fig2.ai"` file path) or tagged `{ "kind": "handle" | "path", "value": "..." }`.
- **`ArtboardRect`** (`+X` right, `+Y` down in `ArtboardMm`, `left <= right`, `top <= bottom`): `{ "left": number, "top": number, "right": number, "bottom": number }`.
- **`ExportFormat`** (`string`): `"pdf"` | `"eps"` | `"svg"` | `"tiff"` | `"png"` | `"jpeg"` | `"ai_draft"`.
- **`ColorMode`** (`string`): `"rgb"` | `"cmyk"` | `"grayscale"` | `"spot"` | `"lab"` | `"indexed"` | `"mixed"` | `"unknown"`.
- **`RasterClass`** (`string`): `"data_image"` | `"photo"` | `"combination"` | `"line_art"` | `"plot_as_image"` | `"unknown"`.
- **`OverlayMode`** (`string`, default `"none"`): `"none"` | `"findings"` | `"panels"` | `"diff"`.
- **`DownscaleFilter`** (`string`, default `"area"`): `"area"` (exact 2D premultiplied box integration preserving `0.25 pt` hairlines) | `"lanczos3"`.
- **`ReexportTool`** (`string`, default `"matplotlib"`): `"matplotlib"` | `"ggplot2"` | `"prism"`.
- **`CleanupStep`** (`string`): `"normalize"` | `"repair_text"` | `"restructure"` | `"dedupe_styles"` | `"simplify_paths"`.

---

## 4. All 29 MCP Tools

### Part A — Headless-Capable Tools (17 Tools: Available in `auto`, `headless`, and `all`)

| # | Tool Name | Read-Only | Required Parameters | Optional Parameters & Defaults | Purpose |
|---|---|---|---|---|---|
| 1 | `open_figure` | No *(idempotent)* | `path: string` | — | Opens a single- or multi-artboard `.ai` or `.pdf` headlessly into the session cache and returns `handle` + per-artboard summary. |
| 2 | `close_figure` | No *(idempotent)* | `handle: string` | — | Closes an open figure handle and frees cached DOM/preview memory. |
| 3 | `check_compliance` | Yes | `handle: string`, `profile: string` | `column: ColumnSpec = "single"`, `artboard: ArtboardParam = "all"`, `variant?: string` | Runs all profile compliance rules (ignoring pasteboard scratch items) and returns numbered `#1..#N` findings. |
| 4 | `batch_check` | Yes | `folder: string`, `profile: string` | `column: ColumnSpec = "single"`, `variant?: string` | Parallel `rayon` compliance check across all `.ai`/`.pdf` files in `folder`; returns Markdown table + JSON. |
| 5 | `diff_figures` | Yes | `old_source: FlexibleSourceInput`, `new_source: FlexibleSourceInput` | `artboard?: usize` (`0`), `width?: u32` (`800`) | Computes semantic deltas (fonts, sizes, strokes, panel PPI, `blake3` raster hashes) + magenta/cyan visual SSIM diff PNG (`#1..#K` callouts). |
| 6 | `render_preview` | Yes | `handle: string` | `artboard?: usize` (`0`), `region?: ArtboardRect`, `width?: u32` (`800`), `overlay: OverlayMode = "none"`, `filter: DownscaleFilter = "area"`, `profile?: string`, `column?: ColumnSpec`, `diff_against?: FlexibleSourceInput` | Renders a 2× supersampled PNG (`image/png`), optionally cropped in `ArtboardMm` and annotated with `findings`, `panels`, or `diff` badges. |
| 7 | `get_profile` | Yes | — | `id?: string`, `variant?: string` | Lists all profiles when `id` is omitted, or returns the resolved profile + variant specification. |
| 8 | `doctor` | Yes | — | — | Reports VectorCraft status, pure-Rust PDF/ICC readiness, Ghostscript, Illustrator reachability, and genuine vs. metric-fallback fonts. |
| 9 | `fix_for_submission` | No *(idempotent)* | `handle: string`, `profile: string`, `output_dir: string` | `column: ColumnSpec = "single"`, `artboard: ArtboardParam = "all"`, `variant?: string`, `file_stem?: string` (`"<handle>_submission"`), `formats?: ExportFormat[]` (`["pdf", "tiff"]`) | Applies headless Option B fixes on an in-memory copy (enforcing genuine fonts), runs ICC/PDF/LZW `Predictor=2` TIFF finishing, and writes `<stem>.provenance.json` (master untouched). |
| 10 | `finish_output` | No *(idempotent)* | `path: string`, `profile: string` | `variant?: string`, `output_dir?: string` (parent of `path`), `formats?: ExportFormat[]` (`["pdf", "tiff"]`), `dpi?: f64`, `color?: ColorMode` | Standalone finishing on an exported PDF: optional Ghostscript `-dSAFER` font embedding (CMYK output is refused), LZW `Predictor=2` TIFF/PNG rasterization, `max_file_size_mb` check, and `<stem>.provenance.json`. |
| 11 | `save_fix_plan` | No *(idempotent)* | `handle: string`, `profile: string` | `column: ColumnSpec = "single"`, `artboard: ArtboardParam = "all"`, `variant?: string`, `output_path?: string` (`"<stem>.figmend-plan.json"`) | Atomically writes a portable `.figmend-plan.json` containing backend-neutral ops and discrete + `0.05 mm` spatial `Locator`s for an Illustrator collaborator. |
| 12 | `save_draft` | No *(idempotent)* | `handle: string` | `output_path?: string` | Experimental safety-gated `.vc-draft.ai` writer (requires >= 98% corpus gate and zero unsupported live effects; never overwrites master). |
| 13 | `panel_inspect` | No *(idempotent)* | `handle: string`, `profile: string` | `artboard?: usize`, `panel?: string`, `variant?: string`, `set_source?: string`, `set_script?: string`, `reexport_tool?: ReexportTool`, `write_style_path?: string` | Works on both headless and Illustrator handles: reports per-panel font ranges by role, thinnest stroke, 2×2 SVD anisotropy, raster PPI, Option A/B guidance, and optionally writes calibrated `.mplstyle` / `ggplot2` / `Prism` style files. |
| 14 | `cleanup_svg` | No *(idempotent)* | *(one of `path` or `svg_data`)* | `path?: string`, `svg_data?: string`, `output_path?: string`, `pdf_out?: string`, `steps?: CleanupStep[]` (all 5), `inspect_only: bool = false`, `convert_ascii_minus?: bool` (`true`), `strip_white_background_rect: bool = false` | Detects AI-SVG pathologies, runs the 5-stage live-text cleanup pipeline verified by `resvg` SSIM, and optionally renders a native TrueType vector PDF (`pdf_out`). |
| 15 | `classify_rasters` | Yes | `handle: string` | `artboard?: usize`, `profile?: string` | Lists every placed/embedded raster image on an artboard with suggested `RasterClass`, effective PPI, `blake3_hex`, and profile DPI compliance. |
| 16 | `confirm_class` | No *(idempotent)* | `handle: string`, `image: string`, `class: RasterClass` | — | Records explicit user confirmation of a raster image's `RasterClass` in session state and `NotePayload` (required before `trace_image`). |
| 17 | `trace_image` | No *(idempotent)* | `handle: string`, `image: string` | `image_path?: string`, `image_base64?: string`, `preset?: string`, `simplify_tolerance_px?: f64`, `min_ssim?: f64`, `allow_plot_trace_override: bool = false`, `dry_run: bool = false` | Traces one user-confirmed `line_art` raster into cleaned vector paths verified by SSIM and logged in provenance (**unconditionally refuses `data_image` micrographs/blots/gels**). |

### Part B — Live-Illustrator-Only Tools (12 Tools: Exposed When Illustrator Is Reachable or `--tools-mode all`)

| # | Tool Name | Read-Only | Required Parameters | Optional Parameters & Defaults | Purpose |
|---|---|---|---|---|---|
| 18 | `ai_attach` | No *(idempotent)* | — | `path?: string` (attaches to active open Illustrator doc when omitted) | Attaches to an `.ai` document in Illustrator, creates a write-once `<stem>.figmend-orig.ai` backup, tags artboard items via `item.note`, and dumps the normalized `FigureModel` in 1 call. |
| 19 | `fix_compliance` | No | `handle: string`, `profile: string` | `column: ColumnSpec = "single"`, `artboard: ArtboardParam = "all"`, `variant?: string`, `only?: RuleId[]`, `dry_run: bool = false` | Plans, preflights, and executes all journal compliance repairs (column resize, `Symbol` -> UTF-8 transcoding, `U+2212` minus signs, `rasterEffectSettings` DPI, min stroke, vector CVD remap) in 1 Illustrator batch. |
| 20 | `apply_ops` | No | `handle: string`, `ops: BackendOp[]` | `dry_run: bool = false` | Preflights and executes an explicit array of `BackendOp` mutations in Illustrator in 1 call (`resize_to_width`, `set_fonts`, `enforce_min_stroke`, `set_raster_effects_dpi`, `consolidate_text`, `fix_micro_typography`, `add_panel_labels`, `remap_colors`, `edit_text`, `move_item`, `delete_item`). |
| 21 | `apply_plan` | No | `handle: string`, `plan_file: string` | — | Pulls a fresh Illustrator dump, resolves all cross-engine `Locator`s in Rust (`0.05 mm` match tolerance; zero-mutation abort if `0` or `> 1` candidates within `0.20 mm`), applies the `.figmend-plan.json` in 1 batch, and re-checks. |
| 22 | `ai_refresh` | No *(idempotent)* | `handle: string` | — | Re-dumps the active Illustrator document into `handle` after manual user edits in Illustrator. |
| 23 | `undo` | No | `handle: string` | — | Deterministically reverts the last Illustrator batch via recorded inverse operations or pre-batch structural `.ai` checkpoints. |
| 24 | `export` | No *(idempotent)* | `handle: string`, `format: ExportFormat`, `path: string` | `artboard?: usize`, `profile?: string`, `variant?: string`, `allow_overwrite_master: bool = false` | Exports an Illustrator-attached figure to PDF, EPS, LZW `Predictor=2` TIFF, PNG, SVG, or `.ai` draft copy (refusing to overwrite master unless `allow_overwrite_master: true`), checks `max_file_size_mb`, and writes `<stem>.provenance.json`. |
| 25 | `create_layout` | No *(idempotent)* | `profile: string` | `column: ColumnSpec = "single"`, `grid?: [usize, usize] \| string` (e.g. `[2, 3]` or `"2x3"`), `rows?: usize` (`1`), `cols?: usize` (`1`), `gutter_mm: f64 = 3.0`, `variant?: string`, `total_height_mm?: f64`, `emit_plot_styles?: string`, `style_tool?: ReexportTool` | Computes a journal-compliant single/1.5/double-column panel grid layout with slot bounds, panel labels, and optional `.mplstyle` / `ggplot2` / `Prism` slot templates. |
| 26 | `place_panel` | No | `handle: string`, `file: string`, `slot: string`, `slot_bounds_mm: ArtboardRect` | `script?: string`, `profile?: string` | Pre-inspects a plot PDF/SVG headlessly, places and embeds it into an Illustrator slot with `__FIGMEND_V1__` provenance, and reports scaled font/stroke sizes + Option A/B guidance. |
| 27 | `replace_panel` | No | `handle: string`, `panel: string`, `new_file: string` | — | Closed-loop Option A: checkpoints state, embeds a 100%-scale re-exported plot aligned to the previous panel's inner axes box, transfers `is_annotation` items (`***`, brackets, arrows), and removes old panel artwork in 1 batch. |
| 28 | `normalize_panel` | No | `handle: string`, `panel: string`, `profile: string` | `reapply: bool = false` | Option B in 1 batch: strips opaque white background boxes, consolidates collinear split text, transcodes `Symbol` safely, sets fonts/sizes by `TextRole`, and raises thin strokes. |
| 29 | `ai_place_svg` | No | `handle: string`, `svg_path: string`, `target_bounds_mm: ArtboardRect` | `assign_id?: string` | Imports a cleaned live-text `.svg` into Illustrator at `target_bounds_mm` as editable vector artwork. |

---

## 5. All 16 CLI Subcommands & Flags

Global options: `-h, --help`, `-V, --version`.

| # | Subcommand | Positional Args | Options, Defaults & Environment Variables |
|---|---|---|---|
| 1 | `figmend mcp` | — | `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`), `--tools-mode <auto\|headless\|all>` (`FIGMEND_TOOLS_MODE`, default `auto`) |
| 2 | `figmend check` | `<TARGET>` *(file or dir)* | `-p, --profile <ID>` (`nature`), `-c, --column <auto\|single\|one-and-half\|double>` (aliases: `one_and_half`, `1.5`; default `auto`), `--variant <V>` (`main`), `--artboard <SCOPE>` (`all`, 0-based index, or name), `--ci`, `-f, --format <markdown\|json\|github\|sarif>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |
| 3 | `figmend diff` | `<OLD> <NEW>` | `--artboard <IDX>`, `-f, --format <markdown\|json>` (`markdown`), `--visual-out <PATH.png>` |
| 4 | `figmend corpus` | — | `--dir <DIR>` (`FIGMEND_CORPUS_DIR`, required), `--reference-dir <DIR>`, `--heatmap-dir <DIR>`, `-p, --profile <ID>` (`nature`), `--ssim-threshold <FLOAT>` (`0.95`), `--subset <all\|fast>` (`all`; `fast` = 20 figures), `--json-out <PATH>`, `--markdown-out <PATH>`, `-f, --format <markdown\|json>` (`markdown`) |
| 5 | `figmend bench` | — | `-n, --iterations <N>` (`5`), `-f, --format <markdown\|json>` (`markdown`) |
| 6 | `figmend doctor` | — | `-f, --format <markdown\|json>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |
| 7 | `figmend cleanup-svg` | `<INPUT>` *(file.svg)* | `-o, --output <OUT.svg>`, `--pdf-out <OUT.pdf>`, `--inspect-only`, `--strip-white-bg`, `-f, --format <markdown\|json>` (`markdown`) |
| 8 | `figmend finish` | `<INPUT>` *(file.pdf)* | `-p, --profile <ID>` (`nature`), `--variant <V>`, `-o, --output-dir <DIR>` (parent of `<INPUT>`), `--formats <pdf,tiff,png>` (alias: `tif`; default `pdf,tiff`), `--dpi <FLOAT>`, `-f, --format <markdown\|json>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |
| 9 | `figmend fix-submission` | `<INPUT>` *(file.ai/.pdf)* | `-p, --profile <ID>` (`nature`), `-o, --output-dir <DIR>` (alias: `--out-dir`; default parent of `<INPUT>`), `--file-stem <STEM>` (`<input_stem>_submission`), `-c, --column <auto\|single\|one-and-half\|double>` (`auto`), `--variant <V>`, `--artboard <SCOPE>` (`all`), `--formats <pdf,tiff,png>` (`pdf,tiff`), `-f, --format <markdown\|json>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |
| 10 | `figmend save-plan` | `<INPUT>` *(file.ai/.pdf)* | `-p, --profile <ID>` (`nature`), `-o, --output <PLAN.json>` (`<stem>.figmend-plan.json`), `-c, --column <auto\|single\|one-and-half\|double>` (`auto`), `--variant <V>`, `--artboard <SCOPE>` (`all`), `-f, --format <markdown\|json>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |
| 11 | `figmend panel-style` | `<INPUT>` *(file.ai/.pdf)* | `--panel <ID_OR_LABEL>` (all panels when omitted), `--tool <matplotlib\|ggplot2\|prism>` (`matplotlib`), `-o, --output <STYLE_FILE>`, `-p, --profile <ID>` (`nature`), `-c, --column <auto\|single\|one-and-half\|double>` (`auto`), `--variant <V>`, `--artboard <IDX>`, `-f, --format <markdown\|json>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |
| 12 | `figmend profiles` | `[ID]` *(optional)* | `--variant <V>`, `-f, --format <markdown\|json>` (`markdown`), `--profiles-dir <DIR>` (`FIGMEND_PROFILES_DIR`) |

### Process Exit Codes

| Exit Code | Meaning |
|---|---|
| `0` | Command succeeded (`figmend check` without `--ci` also exits `0` after printing its report, even when findings exist). |
| `1` | Compliance gate failed: `figmend check --ci` found one or more `Fail`-severity violations (or unreadable files in a batch folder). |
| `2` | CLI argument validation error (`clap`), missing input path, unknown profile/variant ID, missing genuine export font, exceeded `max_file_size_mb`, or MCP transport/startup failure. |

---

## Additions in version 1.0.0

Four subcommands and one option are not in the table above. They exist in the CLI only; the MCP server does not expose them.

| Subcommand | Positional | Options | Does |
|---|---|---|---|
| `figmend verify` | `<FILE>` (`.pdf`, `.ai`, `.tif`, `.tiff`, `.png`, `.jpg`, `.jpeg`) | `-p, --profile <ID>` (`nature`), `--variant <V>`, `-f, --format <markdown\|json>`, `--profiles-dir <DIR>` | Measures a finished file: stored resolution, printed size, colour, format, file size (raster); a full check (PDF, AI). Exit code `1` on a failure. |
| `figmend snapshot` | `<INPUT>` | `--artboard <N>` (`0`), `--width <PX>` (`800`), `--overlay`, `--simulate <deuteranopia\|protanopia\|tritanopia\|greyscale>`, `-p, --profile <ID>`, `-c, --column <C>`, `-o, --output <FILE.png>` (default: a file in the system temporary folder) | Renders a PNG and prints its path. `--overlay` marks the findings of a check. |
| `figmend info` | `<INPUT>` | `-f, --format <markdown\|json>` | Lists artboards, panels and their plot areas, panel labels, text roles and images (with pixel hashes in JSON). |
| `figmend init` | `[DIR]` (`.`) | none | Writes `AGENTS.md` with FigMend's rules for coding agents, only when the folder has no `AGENTS.md`, `CLAUDE.md` or `GEMINI.md`. |

`figmend fix-submission` also takes `--engine <auto\|pdf\|vectorcraft>` (`auto` and `pdf` are FigMend's own PDF engine; `vectorcraft` needs VectorCraft installed and a single-artboard figure), `--remap-colors` and `--allow-remaining`. With `--engine vectorcraft` it also writes `<stem>.vectorcraft-import.pdf` and `<stem>.vectorcraft-import.diff.png`.

Removed in 1.0.0: `figmend finish --color`, and the `pdf_x1a` and `pdf_x4` export formats.
