# Journal Profiles, Agent Workflows & Collaborator Guide

> **Note.** This page describes the design. For what has been tested and the known limits, see "What Works and Known Limits" at the top of the [README](../README.md); where the two disagree, the README wins.

This guide covers authoring and verifying journal YAML profiles, running closed-loop panel replacements with coding agents (such as Claude Code), exchanging `.figmend-plan.json` fix plans without Adobe Illustrator, setting up fonts on Linux, and auditing `<stem>.provenance.json` manifests.

---

## 1. Adding & Verifying Journal YAML Profiles

Built-in profiles live in [`profiles/`](../profiles/) (for example, [`profiles/nature.yaml`](../profiles/nature.yaml)) and are compiled into the binary while remaining overridable from a workspace or user profile directory.

### Profile Structure & Inheritance (`extends` + `variants`)

Profiles parse through a strict two-stage loader (`RawProfile` with `#[serde(deny_unknown_fields)]` -> cycle-checked `extends` + `variants` -> validated `ResolvedProfile`):

```yaml
id: my_journal
name: "Example Journal"
extends: nature                    # Optional base profile to inherit from
source_url: "https://example.org/author-guidelines/figures"
last_verified: "2026-11-22"        # Emits a staleness warning once > 365 days old

widths_mm:
  single: 85
  one_and_half: 114
  double: 174
max_height_mm: 230

fonts:
  allowed: ["Arial", "Helvetica"]
  size_pt:
    min: 6
    max: 8
  panel_label:
    size_pt: 8
    weight: bold
    case: upper                    # lower ("a") | upper ("A")
    style: "A"

lines:
  min_width_pt: 0.25

raster:
  min_dpi:
    photo: 300
    line_art: 1000
    combination: 600
  min_effects_dpi: 600             # Checks Illustrator's Document Raster Effects Settings

color:
  mode: RGB                        # RGB | CMYK
  allow_cmyk: false
  min_cvd_delta_e: 5.0             # Minimum CIEDE2000 under deuteranopia/protanopia

formats:
  preferred: ["pdf", "eps", "tiff"]
  raster: ["tiff"]
  max_file_size_mb: 20

rules:
  - no_text_outlines
  - fonts_embedded
  - no_type3_fonts
  - colorblind_safe
  - true_minus_sign
  - panel_label_sequence

variants:
  extended_data:
    max_height_mm: 180
    formats:
      max_file_size_mb: 10
  graphical_abstract:
    max_height_mm: 100
```

### Validating & Browsing Profiles

- **JSON Schema Validation**: [`schemas/profile.schema.json`](../schemas/profile.schema.json) is generated directly from `RawProfile` via `schemars` (giving full IDE YAML autocomplete and instant validation on typos or `min > max` ranges).
- **MCP Resources (Zero Schema-Token Overhead)**: Agents read `figmend://profiles` for the catalog (including `variants` and >365-day staleness flags) and `figmend://profiles/{id}` for the resolved specification.
- **Multi-Artboard Variant Hints**: Naming an artboard `"Extended Data Fig. 1"` or `"Graphical Abstract"` (or passing `variant="extended_data"` to `check_compliance`) automatically applies that variant's height, format, and size caps.

---

## 2. Closed-Loop Option A Panel Workflow (Coding Agents + `.mplstyle` / `ggplot2`)

Scaling a `6.4 × 4.8 in` Matplotlib/R plot down into a `42 mm` Illustrator panel slot shrinks `10 pt` labels to `~2.5 pt` and `0.6 pt` axes to `0.15 pt`. FigMend offers two explicit remedies and never chooses silently:

- **Option A (Re-export at 100% slot size — recommended when text must grow > 30%, $\sigma_{\max}/\sigma_{\min} > 1.02$, or overlaps are predicted)**
- **Option B (`normalize_panel` in Illustrator — fast in-place font/stroke/Symbol normalization when changes are small; supports `reapply=true`)**

### Autonomous Closed-Loop Option A Recipe (Claude Code / MCP Agents)

1. **Inspect the panel & emit exact slot style files**:
   Call `panel_inspect(handle, panel="b", profile="nature", set_source={ "source_file": "panels/fig2b.pdf", "script": "scripts/plot_fig2b.py" })`.
   - Stores provenance inside `item.note` (`__FIGMEND_V1__`) without altering visible layer names.
   - Writes a ready-to-import **`fig2_panel_b.mplstyle`** (setting exact 100%-scale `figure.figsize` in inches, `pdf.fonttype: 42` to prevent Type 3 fonts, `svg.fonttype: none` to keep live text, `axes.unicode_minus: True`, `Arial`, journal font sizes, `0.5 pt` axes/ticks, and the Okabe–Ito colorblind-safe cycle) or **R `ggplot2` `theme_figmend()` + `cairo_pdf` `ggsave()`** snippet.
2. **Re-run the plotting script**:
   Apply `plt.style.use("fig2_panel_b.mplstyle")` (or `theme_figmend()`) in `scripts/plot_fig2b.py` and regenerate `panels/fig2b.pdf` at native 100% scale.
3. **Replace the panel & preserve Illustrator annotations**:
   Call `replace_panel(handle, panel="b", new_file="panels/fig2b.pdf")`.
   - FigMend headlessly pre-checks `panels/fig2b.pdf` first, aligns the new plot's inner axes box to the previous panel's inner axes box, automatically transfers Illustrator-added annotations (`is_annotation: true` stars `***`, brackets, arrows), and flags transferred annotations for a quick visual check via `render_preview(handle, overlay="findings")`.

---

## 3. Collaborator Handoff Without Adobe (`.figmend-plan.json`)

Collaborators and CI runners without an Adobe license have full checking, previewing, diffing, and submission-export capabilities through `figmend-vc` and `figmend-pdf`:

1. **On the collaborator's machine (no Illustrator required)**:
   - Run `open_figure("Fig2.ai")` -> `check_compliance(handle, profile="nature", column="double")`.
   - Either export journal-ready submission files directly on an **in-memory copy** (`export` -> PDF or LZW `Predictor=2` TIFF, leaving `Fig2.ai` untouched on disk), OR generate a handoff plan via `fix_compliance` / `save_fix_plan` -> atomically writes **`Fig2.figmend-plan.json`** plus a before/after preview PNG.
2. **On the Illustrator user's machine**:
   - Open `Fig2.ai` in Illustrator and call `apply_plan("Fig2.figmend-plan.json")`.
   - FigMend pulls a fresh `ai_attach` dump (1 call), resolves every cross-engine `Locator` in Rust using discrete keys (`artboard`, `layer_path`, `ObjectKind`, anchor counts, canonical `\n` NFC text `blake3` hash) + `geometricBounds` within **`0.05 mm`** (aborting with **zero mutations** if any locator has `0` or `> 1` candidates within `0.20 mm`), and applies the entire batch in 1 Illustrator call.

---

## 4. Linux Font Setup (`Liberation Sans` Metrics vs. Genuine `Arial`)

- **Checking, Planning & CI Gates (`figmend check --ci`)**: Work **zero-config** on Linux. FigMend uses bundled SIL OFL `Liberation Sans` (`= Arial`) and GUST `TeX Gyre Heros` (`= Helvetica`) advance-width tables strictly for bounding-box and overlap prediction.
- **Headless Submission Exports Mandating `Arial`**: FigMend never silently substitutes `Liberation Sans` into an exported PDF when a profile mandates `Arial`.
  - Check font & Ghostscript availability anytime with:
    ```bash
    figmend doctor
    ```
  - To enable headless `Arial` PDF/TIFF submission exports on Ubuntu/Debian:
    ```bash
    sudo apt-get update && sudo apt-get install -y ttf-mscorefonts-installer fontconfig
    fc-cache -f -v
    ```
  - Alternatively, omit installing proprietary fonts on Linux and hand off `Fig2.figmend-plan.json` to a macOS/Windows co-author with Illustrator.

---

## 5. Verifying `provenance.json` Research Integrity

Every submission export (`export` / `finish_pdf_and_rasterize`) writes a sidecar `<stem>.provenance.json` alongside the output file:

```json
{
  "schema_version": 1,
  "source_file": "Fig1.ai",
  "source_blake3_hex": "8f3c...",
  "output_file": "Fig1_final.tiff",
  "output_blake3_hex": "2a91...",
  "backend": "pdf_fallback",
  "rasters": [
    {
      "item_id": "pdf_raster_0",
      "class": "data_image",
      "initial_blake3_hex": "c41e...",
      "export_blake3_hex": "c41e...",
      "raw_pixels_unmodified": true,
      "actions": [
        { "kind": "resampled_at_export", "target_dpi": 600.0 },
        { "kind": "color_converted_at_export", "target_mode": "cmyk" }
      ]
    }
  ]
}
```

### Audit Checklist

1. **`raw_pixels_unmodified: true` on `data_image` items**: Confirms micrographs, western blots, and gels had identical `initial_blake3_hex` and `export_blake3_hex` across all figure edits (only whole-page export resampling or ICC profile conversion is recorded in `actions`).
2. **No unauthorized tracing**: `DataImage` items can never carry a `traced_to_vector` action (`verify_research_integrity()` fails hard if violated). Any user-confirmed `LineArt` or opted-in `PlotAsImage` trace explicitly records `"traced from raster, not from data"` with engine and SSIM metadata.
