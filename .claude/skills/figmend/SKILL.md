---
name: figmend
description: >-
  Audits, fixes, and finishes .ai, .pdf, and AI-generated .svg scientific figures
  for journal compliance using FigMend MCP tools or the figmend CLI. Activate when
  checking or fixing figures against Nature, Science, Cell Press, PNAS,
  Elsevier, JCI, Cancer Research, or custom YAML profiles; resizing multi-panel plot
  figures to single, 1.5, or double-column widths; generating calibrated .mplstyle
  or ggplot2 slot styles for closed-loop panel re-export; cleaning messy
  AI-generated SVGs while keeping <text> live and exporting vector PDFs; running
  LZW Predictor=2 TIFF submission finishing; computing
  semantic and visual .ai/.pdf diffs; or verifying blake3 research-integrity
  provenance.json manifests. Don't use for fabricating or plotting raw scientific
  data from scratch, or for pixel-editing, recoloring, or vector-tracing
  micrographs, western blots, gels, or photographs.
license: Apache-2.0
metadata:
  version: "1.0.0"
---

# FigMend Agent Runbook

FigMend inspects, repairs, and finishes Adobe Illustrator (`.ai`), PDF (`.pdf`), and AI-generated SVG (`.svg`) scientific figures, with Adobe Illustrator, with VectorCraft, or with neither.

---

## Current state (version 1.0.0) — read before acting

- **Three ways to fix, all on a copy.** Live Illustrator (`fix_compliance` and the other `ai_*` tools), VectorCraft (`figmend fix-submission --engine vectorcraft`, CLI only), or FigMend's own PDF engine (`fix_for_submission`, the default). On eight real figures Illustrator and VectorCraft fixed far more than the PDF engine, because they edit whole text objects.
- **VectorCraft is itself in testing (alpha), so there can be errors.** It is opt-in. Every run writes `<stem>.vectorcraft-import.pdf` (VectorCraft's unmodified reading) and `<stem>.vectorcraft-import.diff.png` (where it differs from the original). Tell the user to compare the output with the original before using it. The run is refused if the colour values of an embedded image change.
- **Illustrator tools are tested with Illustrator 31 on Windows.** Use them on a copy, or after confirming the user has a backup. PDF, EPS, AI and SVG export need the document saved first. macOS has not been run.
- **`undo` reverses stroke, colour and document-setting changes only.** For a batch that changed text or size it returns an error telling the user to use Edit > Undo or File > Revert in Illustrator.
- **Batches are tied to the attached document.** If another document is frontmost the call fails with `DOCUMENT_MISMATCH`; ask the user to bring the right one forward.
- **The PDF engine's fixes are partial.** `fix_for_submission` exits 1 / reports remaining failures when it could not fix everything. It does not touch text the PDF stores in separate pieces (reported as manual), cannot embed missing fonts, keeps the left edge of text it resizes, and does not recolour unless `remap_colors: true`. Always read `post_fix_compliance`.
- **Sizes are judged at print scale.** A figure wider than its column is evaluated at the reduction needed to fit; messages carry `[at NN% print scale]`.
- **Outputs never replace inputs.** A path that resolves to the input is refused; `finish_output` into the input's folder writes `<stem>_finished.*`.
- **No CMYK or PDF/X output.** Every built-in journal asks for RGB. CMYK in a figure is reported; a request for CMYK output is refused. If a journal needs CMYK, export it from Illustrator.
- **`cleanup_svg` keeps the original safe.** It refuses to write when render similarity is below `min_ssim` (default 0.98). On documents with CSS in `<style>`, `<use>` or `<foreignObject>` it runs only the minus-sign fix and path simplification and says so in `conservative_reason`. Keep the original file.
- **Say where a limit comes from.** Each finding carries `value_source`: `journal` (the publisher's page), `summary` (an unchecked third-party summary) or `tool` (a FigMend default). `nature`, `elsevier`, `jci`, `science` and `cell_press` were checked against the publishers' pages; `pnas` and `cancer_research` were not, and every check on them warns about it. Never present a FigMend default as a journal requirement, and for an unverified profile point the user to the publisher's guidelines.
- **A recommended limit gives a warning, not a failure** (for example the Cell Press height of 200 mm).
- **Unknown tool arguments are rejected**, so a misspelt `inspect_only` or `output_path` is an error, not a silent default.

---

## Step 0 — Mode Detection (MCP vs. CLI & Host Capabilities)

Determine transport and host capabilities in **1 call** before planning figure operations:

1. **Detect MCP vs. CLI**:
   - **MCP Mounted (Preferred)**: Read resource `figmend://profiles` (zero tool-schema overhead) or call `doctor` (`{}`).
   - **CLI Fallback**: When FigMend MCP tools are not mounted in your toolset, run `figmend doctor --format json` (or `./target/release/figmend doctor --format json` inside a source checkout).
2. **Branch on Host Capabilities (`illustrator.available`)**:
   - **Live Illustrator Host (`illustrator.available == true`)**: All **29 MCP tools** are available, including live `.ai` attachment (`ai_attach`), 1-batch compliance repair (`fix_compliance`), panel replacement/normalization (`replace_panel`, `normalize_panel`), collaborator plan execution (`apply_plan`), and deterministic `undo`.
   - **Headless Host (`illustrator.available == false` — Linux, CI, or collaborator machine without Adobe)**: `figmend mcp --tools-mode auto` exposes the **17 headless-capable tools** (`open_figure`, `check_compliance`, `batch_check`, `render_preview`, `panel_inspect`, `fix_for_submission`, `finish_output`, `save_fix_plan`, `cleanup_svg`, `diff_figures`, etc.), and all **16 CLI subcommands** work headlessly (`doctor` also reports whether VectorCraft is installed).
3. **Column Naming Convention**:
   - **MCP JSON (`ColumnSpec`)**: `"single"` (default), `"one_and_half"`, `"double"`, `"auto"`.
   - **CLI (`--column` / `-c`)**: `auto` (default), `single`, `one-and-half` (aliases: `one_and_half`, `1.5`), `double`.

---

## Core Playbooks (Minimal-Turn Recipes)

### 1. Audit & Triage Single Figure or Folder

- **Single `.ai` or `.pdf` (MCP)**:
  1. `open_figure({ "path": "figures/Fig1.ai" })` -> returns `handle` and per-artboard dimensions/variant hints.
  2. `check_compliance({ "handle": handle, "profile": "nature", "column": "double", "artboard": "all", "variant": "main" })`
     - Scope multi-artboard files via `artboard: 0` (0-based index) or `artboard: "Extended Data Fig 1"` (exact name).
     - Override figure category via `variant`: `"extended_data"` (`nature`, `custom`), `"graphical_abstract"` (`cell_press`, `elsevier`, `custom`), `"supplementary"` (`science`), `"supporting_information"` (`pnas`).
  3. `render_preview({ "handle": handle, "artboard": 0, "overlay": "findings", "profile": "nature", "column": "double" })` -> returns an `800 px` supersampled PNG with `#1..#N` crimson (`fail`) and amber (`warn`) callout badges matching `findings[].number`.
- **Entire Folder (MCP)**:
  - `batch_check({ "folder": "figures", "profile": "nature", "column": "auto" })` (parallel `rayon` evaluation).
- **CLI / CI Gate**:
  ```bash
  figmend check figures/Fig1.ai --profile nature --column double --artboard all
  figmend check figures/ --profile cell_press --variant graphical_abstract --ci --format sarif > results.sarif
  ```
  *(Formats: `markdown` | `json` | `github` | `sarif`; `--ci` exits with code `1` on any `Fail` finding. A folder check also lists figures whose main font, text size or panel labels differ from the rest.)*
- **Look and list without MCP (CLI)**:
  ```bash
  figmend snapshot figures/Fig1.ai --overlay --profile nature     # PNG with findings marked; prints its path
  figmend snapshot figures/Fig1.ai --simulate deuteranopia        # also protanopia, tritanopia, greyscale
  figmend info figures/Fig1.ai --format json                      # artboards, panels, labels, text, images
  ```

### 2. Fix Master `.ai` in Illustrator (3-Call Cycle)

Requires `illustrator.available == true`. Never loop item-by-item; execute FigMend's 3-call preflighted batch cycle:

1. **Attach & Backup**: `ai_attach({ "path": "figures/Fig1.ai" })` (omit `path` to attach to the active open Illustrator document). Creates a write-once `figures/Fig1.figmend-orig.ai` backup, tags artboard items in `item.note` (`__FIGMEND_V1__`), and returns `handle`.
2. **Repair in One Batch**: `fix_compliance({ "handle": handle, "profile": "nature", "column": "double" })`
   - Pass `"dry_run": true` first to preview planned operations without mutating Illustrator, or `"only": ["stroke_too_thin", "ascii_minus_sign"]` to restrict rules.
3. **Export Submission Copy**: `export({ "handle": handle, "format": "pdf", "path": "submission/Fig1.pdf", "profile": "nature" })` -> writes compliant output + `submission/Fig1.provenance.json` while leaving the master `.ai` untouched.
- **Rollback**: `undo({ "handle": handle })` reverts a batch that changed only strokes, colours or document settings. For a batch that changed text, sizes or structure it returns an error; use Illustrator's own Undo or Revert.

### 3. Fix Scaled-Down Plot Panels — Option A vs. Option B Decision Rule

Run `panel_inspect({ "handle": handle, "profile": "nature" })` (MCP) or `figmend panel-style figures/Fig2.ai --profile nature` (CLI) first, then apply this decision rule (explain trade-offs to the user rather than choosing silently when ambiguous):

- **Use Closed-Loop Option A (Re-Export at 100% Slot Scale)** when **any** of the following hold:
  1. Effective text size must grow **> 30%** (e.g. `2.5 pt` shrunk tick labels -> `6 pt` target),
  2. Panel transform has **2×2 SVD anisotropy** $\sigma_{\max}/\sigma_{\min} > 1.02$ (non-uniformly stretched plot), or
  3. In-place font enlargement predicts text bounding-box collisions (`predicted_text_overlap`).
  - **Option A Steps**:
    1. Generate calibrated 100%-scale slot style:
       - *MCP*: `panel_inspect({ "handle": handle, "panel": "b", "profile": "nature", "set_source": "panels/fig2b.pdf", "set_script": "scripts/plot_fig2b.py", "reexport_tool": "matplotlib", "write_style_path": "panels/fig2_panel_b.mplstyle" })` (`"matplotlib"` | `"ggplot2"` | `"prism"`).
       - *CLI*: `figmend panel-style figures/Fig2.ai --panel b --profile nature --tool matplotlib -o panels/fig2_panel_b.mplstyle`.
    2. Apply `plt.style.use("panels/fig2_panel_b.mplstyle")` (enforces exact slot `figure.figsize`, `pdf.fonttype: 42`, `svg.fonttype: none`, `axes.unicode_minus: True`, `Arial`/`Helvetica`, and Okabe–Ito palette) or `theme_figmend()` + `cairo_pdf` in the user's Python/R plotting script, and re-run it to regenerate `panels/fig2b.pdf` at 100% scale.
    3. On a Live Illustrator host, call `replace_panel({ "handle": handle, "panel": "b", "new_file": "panels/fig2b.pdf" })` (aligns inner plot axes boxes and transfers Illustrator-added `is_annotation` stars `***`, brackets, and callout arrows), then verify with `render_preview({ "handle": handle, "overlay": "panels" })`.
- **Use Option B (`normalize_panel` In-Place)** when text scaling is **≤ 30%**, scaling is isotropic ($\le 1.02$), zero overlaps are predicted, or the plotting script is unavailable:
  - *MCP (Illustrator)*: `normalize_panel({ "handle": handle, "panel": "b", "profile": "nature", "reapply": false })` (strips opaque white background rects, consolidates split text, safely transcodes `Symbol` -> UTF-8, sets role-based font sizes, and raises thin strokes in one batch).

### 4. Submission Without Adobe

When `illustrator.available == false` (CI, or a co-author without Illustrator):

- **With VectorCraft installed (CLI only, opt-in; fixes the most without Adobe)**:
  ```bash
  figmend fix-submission figures/Fig1.ai --profile nature -o submission/ --engine vectorcraft
  ```
  VectorCraft is alpha software. Open `submission/Fig1_submission.vectorcraft-import.diff.png` and compare the output with the original before telling the user it is ready. Figures with several artboards, adding panel labels and colour remapping are not available through this engine.

- **With FigMend's own PDF engine (the default): PDF + LZW `Predictor=2` TIFF + `provenance.json`** *(operates on an in-memory copy; master `.ai` stays untouched on disk)*:
  - *MCP*: `open_figure({ "path": "figures/Fig1.ai" })` -> `fix_for_submission({ "handle": handle, "profile": "nature", "column": "single", "output_dir": "submission", "file_stem": "Fig1_submission", "formats": ["pdf", "tiff"] })`. (For an already-exported PDF that only needs a TIFF or PNG and a provenance file, call `finish_output`.)
  - *CLI*:
    ```bash
    figmend fix-submission figures/Fig1.ai --profile nature --column single -o submission/ --formats pdf,tiff
    figmend finish exported/Fig1.pdf --profile nature -o submission/ --formats pdf,tiff --dpi 600
    figmend verify submission/Fig1_submission.tiff --profile nature   # measure the written file; exit 1 on a failure
    ```
- **Emit a Portable `.figmend-plan.json` for an Illustrator Co-Author**:
  - *Headless machine*: `save_fix_plan({ "handle": handle, "profile": "nature", "column": "double", "output_path": "figures/Fig2.figmend-plan.json" })` or `figmend save-plan figures/Fig2.ai --profile nature --column double -o figures/Fig2.figmend-plan.json`.
  - *Illustrator machine*: `ai_attach({ "path": "figures/Fig2.ai" })` -> `apply_plan({ "handle": handle, "plan_file": "figures/Fig2.figmend-plan.json" })` (matches discrete + `0.05 mm` spatial `Locator`s; aborts with **zero mutations** if any locator has `0` or `> 1` candidates within `0.20 mm`).

### 5. Clean AI-Generated SVGs (ChatGPT / Claude / LLM Schematics)

Run the 5-stage cleanup pipeline (`normalize`, `repair_text`, `restructure`, `dedupe_styles`, `simplify_paths`) while keeping **100% live `<text>`**:

- **MCP**: `cleanup_svg({ "path": "diagrams/pathway.svg", "output_path": "diagrams/pathway_clean.svg", "pdf_out": "diagrams/pathway_clean.pdf", "strip_white_background_rect": true })` (also accepts inline `svg_data`).
- **CLI**:
  ```bash
  figmend cleanup-svg diagrams/pathway.svg -o diagrams/pathway_clean.svg --pdf-out diagrams/pathway_clean.pdf --strip-white-bg
  ```
- **Mandatory Quality Check**: Verify `live_text_count_after >= live_text_count_before` (or `> 0`, zero text converted to outlines) and `resvg` structural `ssim > 0.98` before importing into Illustrator via `ai_place_svg` or placing `pathway_clean.pdf` into a figure panel.

### 6. Compare Figure Revisions

- **MCP**: `diff_figures({ "old_source": "figures/Fig2_v1.ai", "new_source": "figures/Fig2_v2.ai", "artboard": 0 })` -> returns semantic deltas (fonts, sizes, strokes, panel PPI, `blake3` raster hashes) + magenta/cyan visual SSIM diff PNG with `#1..#K` region badges.
- **CLI**: `figmend diff figures/Fig2_v1.ai figures/Fig2_v2.ai --visual-out figures/Fig2_diff.png`.

---

## Hard Non-Negotiable Guardrails (Research Integrity & Safety)

1. **Never Overwrite Master `.ai` Files**: Always rely on `ai_attach`'s write-once `<stem>.figmend-orig.ai` backup and copy-on-save export paths (`export`, `fix_for_submission`, `finish_output`). Never set `allow_overwrite_master: true` unless the user explicitly instructs you to overwrite the original file.
2. **Never Pixel-Edit, Recolor, or Vector-Trace `DataImage` Rasters**:
   - Micrographs, western blots, gels, medical scans, and photographs (`data_image` / `photo`) are experimental evidence—never alter their pixels, contrast, colors, or resolution in-place, and never pass them to vectorization tools.
   - If `check_compliance` flags a red–green fluorescence micrograph under `colorblind_unsafe_palette`, report it for **manual channel re-pseudocoloring in Fiji / ImageJ** (e.g. magenta/green or cyan/yellow) rather than remapping bitmap pixels.
   - `trace_image` refuses `data_image`, and also refuses any raster whose pixels look continuous-tone whatever its label, and is strictly restricted to non-data `line_art` schematics after running `classify_rasters` and recording explicit user approval via `confirm_class({ "handle": handle, "image": image_id, "class": "line_art" })`.
   - When auditing `<stem>.provenance.json`, confirm every `data_image` entry has `"raw_pixels_unmodified": true` (`initial_blake3_hex == export_blake3_hex`).
3. **Never Spoof `Arial` with `Liberation Sans` on Linux Submission Exports**:
   - Bundled SIL OFL `Liberation Sans` (`= Arial`) and GUST `TeX Gyre Heros` (`= Helvetica`) advance-width tables are strictly for headless layout and overlap geometry.
   - If `doctor` reports genuine `Arial` is missing on Linux (`fonts.genuine_installed.Arial == false`) and a profile requires `Arial`, either install genuine Microsoft core fonts (`sudo apt-get update && sudo apt-get install -y ttf-mscorefonts-installer fontconfig && fc-cache -f -v`) or emit `.figmend-plan.json` via `save_fix_plan` / `figmend save-plan`.
4. **Preserve `Symbol` Units & True Minus Signs Without Corrupting Identifiers**:
   - Legacy single-byte `Symbol` text runs (`0x6D 'm'` in `"10 mM"`) must be transcoded to canonical UTF-8 (`"10 μM"`) *before* changing font family to `Arial`/`Helvetica` so micromolar never becomes millimolar; never touch `CMMI10`/`CMSY10` LaTeX math spans.
   - Rewrite ASCII hyphen-minus `'-'` to Unicode minus `'−'` (`U+2212`) only on numeric tokens (`-5`, `1.5e-6`, `10^-3`), never inside gene, virus, or reagent names (`IL-6`, `SARS-CoV-2`, `CRISPR-Cas9`, `wild-type`).

---

## Reference Documentation (Progressive Disclosure)

Load only the specific reference file needed for detailed schemas, profile thresholds, or client setup:

- **[MCP Resources, 29 Tools & 16 CLI Subcommands](../../../.agents/skills/figmend/references/mcp-tools-and-cli.md)** — Exact parameter schemas, types, defaults, `--tools-mode auto|headless|all`, CLI flags, and exit codes.
- **[Built-In Journal Profiles, Variants & Custom YAML Guide](../../../.agents/skills/figmend/references/journal-profiles.md)** — Exact dimensions, font/stroke/DPI/CVD rules, the 7 named variants across 8 profiles, all 29 `RuleId`s, and `extends:` YAML authoring.
- **[Cross-Agent MCP & Skill Setup Guide](../../../.agents/skills/figmend/references/agent-setup.md)** — Copy-paste installation configs for Antigravity, Claude Code, Claude Desktop, OpenAI Codex, Cursor, Gemini CLI, Windsurf, and OpenCode.
