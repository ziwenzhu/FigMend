<p align="center">
  <img src="docs/images/speed-concept-art.png" alt="Figures on a conveyor belt pass through a FigMend machine and come out fixed" width="820">
</p>

<img src="docs/images/logo-512.png" alt="FigMend icon: three glass bars joined by a stitched line" width="110" align="left" hspace="12">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/wordmark-dark.svg">
  <img src="docs/images/wordmark-light.svg" alt="FigMend" height="48">
</picture>

<p><strong>Check and fix scientific figures for journal submission, fast.</strong><br>
Adobe Illustrator (<code>.ai</code>), PDF and AI-generated SVG figures · one Rust binary · version 1.0.0</p>

<br clear="left">

## Get started

Open your AI assistant (Claude Code, Claude Desktop, Codex, Cursor or similar) and say:

> **Set up FigMend from https://github.com/ziwenzhu/FigMend**

Then ask it things like *"Check Fig1.ai for Nature"* or *"Fix my figure for Cell and save a copy for submission."* The assistant does the installing and the commands for you. Your original files are never changed.

<details>
<summary>Instructions for the AI assistant</summary>

1. Install FigMend: download the release for this system from https://github.com/ziwenzhu/FigMend/releases, or run `cargo install --git https://github.com/ziwenzhu/FigMend figmend-cli --locked` if Rust 1.95+ is available.
2. Run `figmend doctor` and tell the user what it found (fonts, Illustrator, VectorCraft, Ghostscript).
3. Register the MCP server (`figmend mcp`) with this agent. For Claude Code: `claude mcp add figmend -- figmend mcp`. Configs for other agents are in [agent-setup.md](.agents/skills/figmend/references/agent-setup.md).
4. Install the agent skill from [`.agents/skills/figmend/`](.agents/skills/figmend/) (see [Agent skill](#agent-skill-skillmd)) and follow [`SKILL.md`](SKILL.md) when working on figures.
5. Never overwrite the user's original figure; write fixed files to a separate folder.

</details>

> [!IMPORTANT]
> **FigMend 1.0.0 has only been tested on Windows** (with Illustrator 31 and VectorCraft 0.24.1, on eight real multi-panel figures). The macOS and Linux builds compile and pass the automated tests in CI, but they have not been tried on real figures, and the Illustrator connection on macOS has never been run. Please report problems on other systems as [issues](https://github.com/ziwenzhu/FigMend/issues).

FigMend checks Adobe Illustrator (`.ai`) and PDF figures against journal specifications: text that prints too small after a figure is reduced to column width, hairline strokes, stretched plots, legacy `Symbol`-font units (`10 mM` vs `10 μM`), Type 3 fonts, low-resolution images and colours that are hard to tell apart with a colour-vision deficiency. It fixes what it safely can on a copy, through **Adobe Illustrator**, through **VectorCraft** (no Adobe licence needed), or with its own PDF engine, and never writes over the original.

<p align="center">
  <img src="docs/images/before-after-hero.png" alt="A figure before FigMend (thick red and light-green lines) and after (thinner, colorblind-safe purple and teal lines, with DPI, fonts, colorblind-safe and line-width checks passed)" width="820">
</p>

## Contents

- [Get started](#get-started)
- [Manual setup](#manual-setup)
- [What works and known limits](#what-works-and-known-limits)
- [Journal profiles](#journal-profiles)
- [Using FigMend](#using-figmend): [command line](#command-line), [MCP server](#mcp-server-figmend-mcp), [agent skill](#agent-skill-skillmd), [GitHub Action](#github-action)
- [Workflows](#workflows)
- [How it is built](#how-it-is-built)
- [Documentation](#documentation), [Testing](#testing), [License](#license)

---

## Manual setup

If you prefer to install and run FigMend yourself:

### 1. Install

Download the build for your system from [Releases](https://github.com/ziwenzhu/FigMend/releases) (Windows is the tested one), or build from source with Rust 1.95+:

```bash
cargo install --git https://github.com/ziwenzhu/FigMend figmend-cli --locked
```

The result is one file (`figmend` / `figmend.exe`) that needs no other libraries and no Python. Then check local fonts and whether Illustrator, VectorCraft and the optional Ghostscript are found:

```bash
figmend doctor
```

Everything else is optional:

| Optional program | Used for | Where FigMend looks |
| --- | --- | --- |
| Adobe Illustrator | The live editing tools (`ai_attach`, `fix_compliance`, ...) | A running Illustrator (Windows COM) |
| [VectorCraft](https://github.com/storytold/vectorcraft) | `fix-submission --engine vectorcraft` | `vectorcraft-cli` on `PATH`, the path in `FIGMEND_VC_CLI`, or the Windows installer's folder |
| Ghostscript | Embedding fonts in finished PDFs | `gs` / `gswin64c.exe` on `PATH` |

### 2. Check a figure

```bash
figmend check figures/Fig1.ai --profile nature --column double
```

### 3. Fix it on a copy

```bash
figmend fix-submission figures/Fig1.ai --profile nature --column double -o submission/
```

The original is never changed. See [Using FigMend](#using-figmend) for the other commands and for connecting FigMend to an AI agent.

---

## What works and known limits

All results below come from testing on Windows (Illustrator 31, VectorCraft 0.24.1) with eight real multi-panel Illustrator figures. The automated tests pass in a fresh clone; see [Testing](#testing).

| Feature                                                                                                                                                                                        | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Known limits                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Check** (`figmend check`, `check_compliance`)                                                                                                                                      | Reads `.pdf` and PDF-compatible `.ai`. Text stored glyph by glyph is rebuilt into lines, sizes are judged at the size the figure prints at, and repeated findings are grouped. Each finding says whether its limit comes from the journal, an unverified summary or a FigMend default; a limit the journal only recommends gives a warning, not a failure. Checking a folder also lists figures whose font, text size or panel labels differ from the rest. 0.2–2.2 s per figure. | An `.ai` saved without PDF compatibility needs Illustrator. The warnings about label alignment, plot-area alignment and grey fills are heuristics and can raise false alarms.                                                                                                                                                                                                                                                                                                                                                  |
| **Fix with Adobe Illustrator** (`ai_attach`, `fix_compliance`, `apply_ops`, `apply_plan`, `normalize_panel`, `place_panel`, `replace_panel`, `ai_place_svg`, `export`) | Edits the open document in one batch and keeps a write-once `<stem>.figmend-orig.ai` backup. On a real figure `fix_compliance` reduced 42 failures to 3.                                                                                                                                                                                                                                                                                                                           | Tested with Illustrator 31 on Windows only. `undo` reverses stroke, colour and document-setting changes; for a batch that changed text or sizes use Edit > Undo. PDF, EPS, AI and SVG export need the document saved first. Fixes follow the journal profile across an artboard; there is no tool to recolour or re-stroke a single panel.                                                                                                                                                                                                                                                                                                    |
| **Fix with VectorCraft** (`figmend fix-submission --engine vectorcraft`)                                                                                                               | Runs the fixes in an installed [VectorCraft](https://github.com/storytold/vectorcraft), headless, on a temporary copy; no Adobe licence needed. It edits whole text objects, so it fixes far more than FigMend's own PDF engine: on seven of eight real figures it left 3 to 32 failures where the PDF engine left 8 to 219.                                                                                                                                                            | **VectorCraft is itself still in testing (alpha), so there can be errors: always compare its output with your original.** Each run saves VectorCraft's unmodified reading (`<stem>.vectorcraft-import.pdf`) and a marked-up picture of where it differs from the original, and is refused if the colour values of an embedded image change. Opt-in and CLI only. One of the eight figures came out worse than with the PDF engine. Not available: adding panel labels, colour remapping, figures with several artboards. |
| **Fix with FigMend's own PDF engine** (`figmend fix-submission`, `fix_for_submission`; the default without Illustrator)                                                              | Writes a fixed PDF, an LZW TIFF and a provenance file from a copy. Never writes over its input, refuses to rewrite a page it cannot fully parse, and exits 1 while failures remain.                                                                                                                                                                                                                                                                                                    | Cannot fix text the PDF stores in separate pieces, cannot embed missing fonts, and keeps the left edge of text it resizes (centred titles need re-centring). Only the input file itself is protected: give `-o` a separate output folder. Colour remapping is opt-in (`--remap-colors`).                                                                                                                                                                                                                                                                                                                    |
| **Finish and verify** (`finish`, `verify`)                                                                                                                                           | `finish` turns an exported PDF into TIFF or PNG with a provenance file. `verify` measures a finished PDF, TIFF, PNG or JPEG (stored resolution, printed size, colour, format, file size) and exits 1 on a failure.                                                                                                                                                                                                                                                                 | `verify` is CLI only. When Ghostscript is installed the PDF is passed through it to embed fonts; without it, missing fonts stay missing.                                                                                                                                                                                                                                                                                                                                                                                       |
| **Look at a figure** (`snapshot`, `info`, `render_preview`, `diff`)                                                                                                              | Renders a PNG, optionally with findings marked or as seen with a colour-vision deficiency or in greyscale; lists panels, labels, text and images; compares two versions.                                                                                                                                                                                                                                                                                                               | `snapshot` and `info` are CLI only. Previews are drawn by FigMend's own renderer, not Illustrator's: on one real figure it drew overlapping legend text that Illustrator shows cleanly. Use them to find your way around, not as proof of how the figure prints.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| **Clean an AI-generated SVG** (`cleanup-svg`)                                                                                                                                          | Repairs and simplifies the SVG while keeping text as text. Output is refused when the before/after render similarity falls below `--min-ssim` (default 0.98).                                                                                                                                                                                                                                                                                                                        | For an SVG that uses CSS in `<style>`, `<use>` or `<foreignObject>`, only the minus-sign fix and path simplification are applied. Keep the original.                                                                                                                                                                                                                                                                                                                                                                       |
| **Journal profiles** (7 journals and a `custom` template)                                                                                                                              | `nature`, `elsevier`, `jci`, `science` and `cell_press` were checked against the publishers' figure guidelines in November 2026. Each YAML file marks which values the publisher states and which are FigMend defaults.                                                                                                                                                                                                                                                      | `pnas` and `cancer_research` come from third-party summaries, not the publishers' pages; every check on them says so. Always confirm against the journal's current guidelines before submitting.                                                                                                                                                                                                                                                                                                                             |
| **Provenance** (`<stem>.provenance.json`)                                                                                                                                              | Records pixel hashes of embedded images and whether each was found unchanged in the exported PDF.                                                                                                                                                                                                                                                                                                                                                                                      | Raster-only and Illustrator exports cannot be read back and are recorded as not checked.                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| **Not supported**                                                                                                                                                                        | CMYK and PDF/X output.                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Every built-in journal asks for RGB. CMYK in a figure is reported, and a request for CMYK output is refused; export CMYK from Illustrator if a journal needs it.                                                                                                                                                                                                                                                                                                                                                                 |

---

## Journal profiles

> `nature`, `elsevier`, `jci`, `science` and `cell_press` were checked against the publishers' figure guidelines in November 2026; each YAML file marks which values the publisher states and which are FigMend defaults. `pnas` and `cancer_research` take their values from third-party summaries, not from the publishers' pages, so every check on them carries a warning.

| Profile ID          | Publisher / Journal Family                                           | Single / 1.5 / Double Width (mm)         | Built-In Variants                                   |
| ------------------- | -------------------------------------------------------------------- | ---------------------------------------- | --------------------------------------------------- |
| `nature`          | Springer Nature (*Nature*, *Nat. Biotechnol.*, *Nat. Methods*) | `89` / `120` / `183`               | `main`, `extended_data`                         |
| `science`         | AAAS (*Science*, *Sci. Transl. Med.*, *Sci. Adv.*)             | `57` / `121` / `184`               | `main`, `supplementary`                         |
| `cell_press`      | Cell Press (*Cell*, *Neuron*, *Immunity*, *Mol. Cell*)       | `85` / `114` / `174`               | `main`, `graphical_abstract`                    |
| `pnas`            | *PNAS*                                                             | `87` / `114` / `178`               | `main`, `supporting_information`                |
| `elsevier`        | Elsevier (*Cell* partner / standard 90–190 mm journals)           | `90` / `140` / `190`               | `main`, `graphical_abstract`                    |
| `jci`             | *Journal of Clinical Investigation*                                | any width `90`–`180`                | `main`                                            |
| `cancer_research` | AACR (*Cancer Research*)                                           | any width `80`–`180` (tool default) | `main`                                            |
| `custom`          | Custom lab template (`extends: nature`)                            | `89` / `120` / `183`               | `main`, `extended_data`, `graphical_abstract` |

Custom YAML profiles support `extends:` inheritance and are validated against [`schemas/profile.schema.json`](schemas/profile.schema.json).

---

## Using FigMend

### Command line

```bash
# Start the MCP stdio server (auto-filters to 17 headless tools when Illustrator is absent, or pass --tools-mode all)
figmend mcp --tools-mode auto

# Check a single figure or an entire folder (exit code 1 on Fail with --ci)
figmend check figures/Fig1.ai --profile nature --column double
figmend check figures/ --profile cell_press --variant graphical_abstract --ci --format sarif > results.sarif

# Semantic + visual diff between two figure revisions
figmend diff Fig2_v1.ai Fig2_v2.ai --visual-out Fig2_diff.png

# Fix what can be fixed on a copy and write PDF + LZW TIFF + provenance.json (master untouched; exit code 1 while failures remain)
figmend fix-submission tests/golden/noncompliant_nature_2panel.pdf --profile nature --column single -o submission/

# Write a portable .figmend-plan.json (discrete + spatial Locators) for an Illustrator co-author
figmend save-plan figures/Fig2.ai --profile nature --column double -o figures/Fig2.figmend-plan.json

# Inspect panel geometry headlessly and emit a calibrated 100%-scale .mplstyle / ggplot2 / Prism template
figmend panel-style figures/Fig2.ai --profile nature --tool matplotlib -o panels/fig2_panel_a.mplstyle

# Clean an AI-generated SVG while keeping 100% live <text>, optionally emitting a native vector PDF
figmend cleanup-svg tests/golden/messy_chatgpt_pathway.svg -o pathway_clean.svg --pdf-out pathway_clean.pdf

# Standalone finishing on an exported PDF: LZW Predictor=2 TIFF, PNG, and provenance.json
# (never replaces the input: finishing into the input's own folder writes Fig1_finished.pdf)
figmend finish Fig1.pdf --profile nature -o submission/ --formats pdf,tiff --dpi 600

# Useful flags
figmend check Fig1.ai --every-finding            # one row per finding instead of grouped rows
figmend fix-submission Fig1.ai -o out/ --remap-colors      # opt in to colour-blind-safe recolouring
figmend fix-submission Fig1.ai -o out/ --allow-remaining   # exit 0 even if failures remain
figmend fix-submission Fig1.ai -o out/ --engine vectorcraft  # fix with an installed VectorCraft (opt-in; compare the result)
figmend cleanup-svg in.svg -o out.svg --min-ssim 0.99 --keep-ascii-minus

# Inspect built-in journal profiles, variants, and local environment readiness
figmend profiles
figmend profiles nature --variant extended_data
figmend doctor

# Measure the file you are about to upload (exit code 1 on a failure)
figmend verify submission/Fig1.tiff --profile cell_press

# Render a PNG and print its path: with findings marked, or as other readers see it
figmend snapshot Fig1.ai --overlay --profile nature
figmend snapshot Fig1.ai --simulate deuteranopia -o Fig1_deut.png

# List artboards, panels, panel labels, text roles and images
figmend info Fig1.ai --format json

# Write AGENTS.md with FigMend's rules for coding agents (never overwrites an existing file)
figmend init .

# Run corpus regression harness or performance benchmarks
figmend corpus --dir "$FIGMEND_CORPUS_DIR" --subset fast --json-out corpus.json
figmend bench --iterations 10
```

### MCP server (`figmend mcp`)

`figmend mcp` speaks MCP (`2024-11-05` / `2025-03-26` / `2025-06-18`, including `structuredContent` on `CallToolResult`) over `stdio` with zero stray stdout logging (`#![deny(clippy::print_stdout)]`).

By default, `--tools-mode auto` (`FIGMEND_TOOLS_MODE=auto|headless|all`) probes Illustrator reachability once at startup: on a machine without Illustrator it advertises only the **17 headless-capable tools** (cutting `tools/list` schema token overhead by ~45%), while on workstations with Illustrator running (or `--tools-mode all`) it advertises **all 29 tools**.

#### Claude Code

```bash
claude mcp add figmend -- figmend mcp
```

Or add to `.mcp.json` at the root of your manuscript repository:

```json
{
  "mcpServers": {
    "figmend": {
      "command": "figmend",
      "args": ["mcp"]
    }
  }
}
```

#### Claude Desktop (`claude_desktop_config.json`)

```json
{
  "mcpServers": {
    "figmend": {
      "command": "figmend",
      "args": ["mcp"]
    }
  }
}
```

#### MCP resources and tools

- **Resources (zero token overhead until read)**:
  - `figmend://profiles` — Built-in and custom journal profiles, supported `variants`, and >365-day verification staleness flags.
  - `figmend://profiles/{id}` — Full resolved YAML/JSON ruleset (`nature`, `science`, `cell_press`, `pnas`, `elsevier`, `jci`, `cancer_research`, `custom`).
- **Headless-Capable Tools (17 tools — always available in `auto` / `headless` / `all`)**:
  `open_figure`, `close_figure`, `check_compliance`, `batch_check`, `diff_figures`, `render_preview` (`overlay = "none" | "findings" | "panels" | "diff"`), `get_profile`, `doctor`, `fix_for_submission`, `finish_output`, `save_fix_plan`, `save_draft`, `panel_inspect` (emits `.mplstyle` / `ggplot2` / `Prism` specs on both headless and Illustrator handles), `cleanup_svg` (including `pdf_out`), `classify_rasters`, `confirm_class`, `trace_image` (unconditionally refuses `DataImage` micrographs/blots).
- **Live-Illustrator-Only Tools (12 tools — exposed when Illustrator is reachable or `--tools-mode all`)**:
  `ai_attach`, `fix_compliance`, `apply_ops`, `apply_plan`, `ai_refresh`, `undo`, `export`, `create_layout`, `place_panel`, `replace_panel`, `normalize_panel`, `ai_place_svg`.

### Agent skill (`SKILL.md`)

FigMend ships a cross-agent [Agent Skills](https://agentskills.io) package so **Antigravity**, **Claude Code**, **Claude Desktop**, **OpenAI Codex**, **Cursor**, **Gemini CLI**, **Windsurf**, and **OpenCode** know exact minimal-turn MCP/CLI playbooks, Option A vs. Option B panel rules, and non-negotiable research-integrity guardrails:

- **[`SKILL.md`](SKILL.md)** — Universal root Agent Skill operational runbook (MCP + CLI mode detection, 6 core playbooks, safety guardrails).
- **[`.agents/skills/figmend/`](.agents/skills/figmend/)** — Workspace auto-discovery package for **Antigravity**, **OpenAI Codex**, **Gemini CLI**, and **OpenCode**, plus progressive-disclosure references:
  - [`references/mcp-tools-and-cli.md`](.agents/skills/figmend/references/mcp-tools-and-cli.md) — All 2 `figmend://profiles` Resources, 29 MCP tools, and 16 CLI subcommands.
  - [`references/journal-profiles.md`](.agents/skills/figmend/references/journal-profiles.md) — All 8 built-in profiles, their named variants, 29 `RuleId`s, and custom `extends:` YAML authoring.
  - [`references/agent-setup.md`](.agents/skills/figmend/references/agent-setup.md) — Copy-paste MCP + Skill configs for every major AI coding and desktop agent.
- **[`.claude/skills/figmend/`](.claude/skills/figmend/)** — Workspace auto-discovery skill for **Claude Code**.

Install the skill globally for all manuscript repositories in one line:

```bash
# macOS / Linux (Claude Code, Codex / Antigravity, Cursor)
mkdir -p ~/.claude/skills ~/.agents/skills ~/.gemini/config/skills && \
  cp -R .agents/skills/figmend ~/.claude/skills/figmend && \
  cp -R .agents/skills/figmend ~/.agents/skills/figmend && \
  cp -R .agents/skills/figmend ~/.gemini/config/skills/figmend
```

```powershell
# Windows PowerShell (Claude Code, Codex, Antigravity)
foreach ($d in @("$HOME\.claude\skills", "$HOME\.agents\skills", "$HOME\.gemini\config\skills")) { New-Item -ItemType Directory -Force $d | Out-Null; Copy-Item -Recurse -Force .agents\skills\figmend "$d\figmend" }
```

### GitHub Action

Fail a pull request when a figure breaks the journal's rules:

```yaml
- uses: ziwenzhu/FigMend@v1.0.0
  with:
    target: figures/
    profile: nature
```

See [`action.yml`](action.yml) for `column`, `variant`, `format: sarif`, and `upload-sarif: true` options. The action downloads a release binary when one exists for the requested version and otherwise builds FigMend from source, which takes several minutes.

---

## Workflows

### 1. Closed-Loop Panel Re-Export (Option A) with Coding Agents

When an embedded Matplotlib or R plot is scaled down to 25% inside Illustrator, `panel_inspect` generates a ready-to-import **`fig2_panel_b.mplstyle`** (exact 100%-scale `figure.figsize`, `pdf.fonttype: 42`, `svg.fonttype: none`, `axes.unicode_minus: True`, `Arial`, `0.5 pt` axes, Okabe–Ito palette) or **`theme_figmend()`**. A coding agent applies the style to the plotting script, re-exports at native 100% scale, and calls `replace_panel`—aligning inner plot axes and automatically carrying over Illustrator-added annotations (`***`, brackets, arrows).

### 2. Collaborator Handoff Without Adobe (`.figmend-plan.json`)

Co-authors without Illustrator can inspect `.ai` files, export submission PDFs / LZW `Predictor=2` TIFFs on an in-memory copy (leaving the master `.ai` untouched), or save a **`Fig2.figmend-plan.json`** containing backend-neutral operations and cross-engine discrete + spatial `Locator`s (`0.05 mm` match tolerance, zero-mutation abort on ambiguity) for an Illustrator co-author to apply with `apply_plan`.

On Linux (not yet tested), FigMend is designed to use bundled SIL OFL **`Liberation Sans`** (`= Arial`) and GUST **`TeX Gyre Heros`** (`= Helvetica`) metric tables strictly for exact overlap prediction and **never** silently embeds `Liberation Sans` as a spoofed `Arial` in submission exports.

### 3. Research Integrity & Scientific Micro-Typography

- **Raw Pixel Provenance (`<stem>.provenance.json`)**: Every export logs `source_blake3_hex`, `output_blake3_hex`, and per-raster `initial_blake3_hex` / `export_blake3_hex` / `export_verified`. When the export is a vector PDF it is read back and each embedded image is matched by the hash of its decoded pixels; a changed or missing image fails the export (`verify_research_integrity()`). TIFF/PNG-only and Illustrator exports cannot be read back that way and are recorded as not verified.
- **Adobe `Symbol` & LaTeX Math Guards**: Legacy single-byte `Symbol` runs (`0x6D 'm'` in `"10 mM"`) are transcoded to canonical UTF-8 (`"10 μM"`) before changing font family to `Arial`/`Helvetica`, while `CMMI10`/`CMSY10` math spans are preserved untouched.
- **True Minus Signs Without Breaking Gene Names**: Converts numeric minus signs (`-5`, `1.5e-6`, `10^-3`) to Unicode `−` (`U+2212`) while preserving hyphens in `IL-6`, `SARS-CoV-2`, `CRISPR-Cas9`, and `wild-type`.

---

## How it is built

- **Pure Rust, no C/C++ libraries (one 18 MiB binary on Windows)**: Built on `hayro` + `lopdf` + `ttf-parser` (PDF/`.ai` inspection, rendering & TrueType `/Type0` stamping), `tiff` (compact LZW `Predictor=2` RGB exports), `kurbo` + `roxmltree` + `resvg` (live-text SVG cleanup & native `--pdf-out` vector PDF synthesis), and `palette` (Machado 2009 colour-vision simulation + CIEDE2000).
- **Works With or Without Adobe Illustrator**:
  - **Without Illustrator (`figmend-pdf`, or VectorCraft through `figmend-vc`)**: Parallel folder checks (`rayon`; 0.2–2.2 s per real multi-panel figure), fixes through an installed VectorCraft (`--engine vectorcraft`, opt-in) or FigMend's own PDF engine, semantic + visual figure diffs, supersampled `800 px` previews with numbered `#1..#N` callout badges, `.figmend-plan.json` fix plans, and pure-Rust TrueType `/Type0` (`CIDFontType2` + `/FontFile2` + `/ToUnicode`) stamped PDF / LZW-TIFF submission exports (`AddPanelLabels`, `U+2212` minus signs, `Symbol` `'10 mM' → '10 μM'` transcoding) that never mutate master `.ai` files.
  - **Live Illustrator (`figmend-ai`)**: 3-call edit cycle (`ai_attach` → Rust plan → single `bridge.jsx` preflighted batch) over native in-process Windows STA COM (macOS AppleEvents is implemented but untested), backed by write-once `<stem>.figmend-orig.ai` backups and deterministic `undo`.
- **Closed-Loop Panel Replacement (Option A) & In-Place Normalization (Option B)**: Emits exact 100%-scale Matplotlib `.mplstyle` and R `ggplot2` `theme_figmend()` slot themes so coding agents re-export scaled plots cleanly and call `replace_panel` while preserving Illustrator-added significance stars and brackets.
- **Cryptographic Research Integrity (`provenance.json`)**: Tracks raw `blake3` pixel digests for every placed/embedded micrograph, gel, or blot across edits and exports; never traces or recolors `DataImage` rasters.

---

## Documentation

- **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)** — Crate dependency graph, `+Y`-down `ArtboardMm` & 2×2 SVD invariants, 3-call `bridge.jsx` protocol, Linux font-metrics design, and `provenance.json` verification.
- **[docs/PROFILES_AND_AGENTS.md](docs/PROFILES_AND_AGENTS.md)** — Authoring journal YAML profiles & variants, closed-loop `.mplstyle` / `ggplot2` agent recipes, `.figmend-plan.json` collaborator handoffs, and Ubuntu font setup.
- **[corpus_harness/](corpus_harness/)** — Strict-ES3 `illustrator_reference_export.jsx` reference exporter, deterministic `generate_golden_fixtures.py` generator, and privacy-preserving `analyze_corpus.py` evaluator.
- **[tests/golden/README.md](tests/golden/README.md)** — All 5 deterministic synthetic `.svg`, `.pdf`, and multi-artboard `.ai` golden fixtures for compliance, pasteboard, and live-text regression testing.

---

## Testing

```bash
cargo test --workspace                 # 118 tests on synthetic figures; no Illustrator, VectorCraft or network needed
cargo fmt --check
cargo clippy --workspace --all-targets

# Needs VectorCraft installed: drives the real program, headless, on a copy of a bundled test figure
cargo test -p figmend-vc --test vectorcraft_live -- --ignored
```

The bundled test figures in [`tests/golden/`](tests/golden/) are synthetic. Before the 1.0.0 release the tests were run in a fresh clone on Windows, every command was run once on real figures, and the MCP server was driven through its tool lists and a check, preview and fix.

---

## License

Licensed under the **Apache License, Version 2.0**; see [`LICENSE`](LICENSE). Dependencies are kept free of copyleft (`GPL`/`AGPL`) licences and of GUI windowing crates by [`deny.toml`](deny.toml).
