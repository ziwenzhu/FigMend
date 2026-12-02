# FigMend Architecture

> **Note.** This page describes the design. For what has been tested and the known limits, see "What Works and Known Limits" at the top of the [README](../README.md); where the two disagree, the README wins.

FigMend is a 100% pure-Rust journal figure compliance, panel layout, and submission-finishing engine for scientific figures authored in **Adobe Illustrator (`.ai`)**, **PDF**, and **SVG**, exposed as both an **MCP server (`stdio`)** and a **CLI (`figmend`)**.

---

## 1. Hybrid Execution Model

Scientific `.ai` files carry private Illustrator editing streams alongside an optional PDF compatibility stream. FigMend splits work between a fast **headless pure-Rust engine** and **live Adobe Illustrator** so figures are checked in milliseconds without risking fidelity loss on master `.ai` files:

| Responsibility | Engine | Guarantee |
|---|---|---|
| Single-file & folder-wide compliance checks (`check_compliance`, `batch_check`), semantic diffs (`diff_figures`), supersampled previews (`render_preview`), CI gates | `figmend-vc` (`HeadlessBackend`) + `figmend-pdf` (`hayro` + `lopdf` + `ttf-parser`) | Lock-free `rayon` parallelism, zero C/C++ FFI, runs on Windows, macOS, and headless Linux CI |
| Master `.ai` mutations (`fix_compliance`, `apply_ops`, `apply_plan`, `place_panel`, `replace_panel`, `normalize_panel`, `undo`) | `figmend-ai` (`bridge.jsx` over Windows STA COM / macOS AppleEvents) | Lossless Illustrator DOM edits with write-once `<stem>.figmend-orig.ai` backup and two-phase zero-mutation preflight |
| Headless submission exports (`export`, `finish_pdf_and_rasterize`) | `figmend-vc` + `figmend-pdf` (`moxcms` ICC v2/v4, LZW `Predictor=2` TIFF, optional `-dSAFER` Ghostscript) | Applies `BackendOp`s strictly on an in-memory copy; master `.ai` on disk and raw raster pixels remain bit-for-bit untouched |
| AI-generated SVG cleanup (`cleanup_svg`, `ai_place_svg`) | `figmend-svg` (`roxmltree`/`quick-xml` + `kurbo` + `resvg` SSIM oracle) | Preserves live editable `<text>` (never converts text to `<path>` outlines) |

---

## 2. Workspace Crate Graph

```mermaid
flowchart TD
    CLI["figmend-cli (CLI + subcommands)"] --> CORE["figmend-core (SessionStore, LRU handles, IllustratorLock, workflows)"]
    MCP["figmend-mcp (MCP stdio JSON-RPC + tiny-skia badge overlays)"] --> CORE
    MCP --> SVG["figmend-svg (Live-text SVG cleanup + resvg SSIM oracle)"]

    CORE --> RULES["figmend-rules (YAML profiles, CVD DeltaE00, micro-typography)"]
    CORE --> PLAN["figmend-plan (BackendOp planner, .mplstyle/ggplot2, Locators, diff)"]
    CORE --> VC["figmend-vc (HeadlessBackend: VectorCraft + pure-Rust fallback)"]
    CORE --> AI["figmend-ai (ES3 bridge.jsx, STA COM / AppleEvents, __FIGMEND_V1__ notes)"]
    CORE --> PDF["figmend-pdf (hayro reader/renderer, moxcms ICC, LZW Predictor=2 TIFF, gs)"]
    CORE --> SVG

    VC --> PDF
    RULES --> MODEL["figmend-model (FigureModel, typed units, 2x2 SVD, Symbol maps, ProvenanceManifest)"]
    PLAN --> MODEL
    VC --> MODEL
    AI --> MODEL
    PDF --> MODEL
    SVG --> MODEL
```

Every crate enforces `#![deny(clippy::print_stdout)]` so `stdout` stays strictly reserved for MCP `stdio` JSON-RPC frames.

---

## 3. Core Data & Geometry Invariants (`figmend-model`)

1. **Top-Left `+Y`-Down `ArtboardMm` Normalization**:
   - Illustrator ExtendScript uses `+Y` **up** in points (`top = 0, bottom = -200`) and PDF uses bottom-left `+Y` **up**, whereas SVG and raster buffers use top-left `+Y` **down**.
   - `figmend-ai`, `figmend-vc`, and `figmend-pdf` convert all boxes at ingestion into `ArtboardRect` (`+Y` down, millimeters).
2. **Multi-Artboard Scoping & Pasteboard Filtering**:
   - Every item is classified via `Placement::{OnArtboard(idx), ClippingRisk(idx), Pasteboard}`.
   - Scratch plots parked outside all artboards (`Placement::Pasteboard`) are excluded from compliance failures, while boundary-crossing items emit `artboard_clipping_risk`.
3. **Compile-Time Typed Units & Closed-Form 2×2 SVD**:
   - `LocalPt` (authored size before transforms) and `EffectivePt` (printed size on the artboard) are distinct newtypes.
   - Effective sizes use the closed-form 2×2 singular values $(\sigma_{\min}, \sigma_{\max})$ of each item's affine linear block $\begin{bmatrix} a & b \\ c & d \end{bmatrix}$:
     - $\sigma_{\min}$ gives rotation-invariant minimum printed font size and stroke width (90°-rotated Y-axis labels are never misread as `0 pt`).
     - $\sigma_{\max} / \sigma_{\min} > 1.02$ detects non-uniformly squished/stretched panels (`anisotropic_panel_scale`).
4. **Font-Encoding & Scientific Symbol Guards**:
   - `FontEncodingClass` distinguishes `Unicode`, `AdobeSymbol`, `ZapfDingbats`, and `LatexMath` (`CMMI10`/`CMSY10`) after stripping 6-letter PDF subset prefixes (`ABCDEF+ArialMT` -> `ArialMT`).
   - Legacy `AdobeSymbol` runs (`0x6D 'm'` = `μ` in `"10 mM"`) are transcoded to canonical UTF-8 (`"10 μM"`) *before* switching font family to `Arial` or `Helvetica`. `LatexMath` spans are flagged for manual review rather than corrupted.

---

## 4. Three-Call Illustrator Edit Cycle (`figmend-ai`)

1. **`ai_attach` (1 Illustrator call)**:
   - Creates a write-once `<stem>.figmend-orig.ai` backup if absent, indexes/assigns stable IDs inside `item.note` (`\n__FIGMEND_V1__:{...}`) without touching visible layer names or user notes, and writes a UTF-8 `DocumentDump` (`File.encoding = "UTF-8"`).
2. **Compliance Check & Fix Planning (0 Illustrator calls)**:
   - Runs in pure Rust (`figmend-rules` + `figmend-plan`) in milliseconds.
3. **Two-Phase Preflight + Batch Apply (1 Illustrator call)**:
   - Static ES3 `bridge.jsx` builds a single $O(N)$ `{ [id]: pageItem }` map, verifies `DocumentFingerprint`, unlocked target layers, and installed fonts with **zero mutations** on preflight failure, applies all ops with intermediate redraws suppressed, and returns `ChangedItemSummary` deltas to update the Rust `FigureModel` in place.
   - Transport on Windows uses a dedicated in-process STA COM thread (`COINIT_APARTMENTTHREADED` -> `IDispatch::Invoke("DoJavaScriptFile")`, < 5 ms overhead); macOS uses AppleEvents / `osascript`.

---

## 5. Linux Headless Font Metrics vs. Genuine Font Installation

Linux CI runners and collaborator laptops rarely ship proprietary `Arial` or `Helvetica`. Falling back to wider fonts such as `DejaVu Sans` shifts text widths and triggers false-positive overlap warnings.

- **Layout & Overlap Prediction**: `figmend-model` bundles SIL OFL **`Liberation Sans`** (exact `Arial` glyph advance widths) and GUST **`TeX Gyre Heros`** (exact `Helvetica` advance widths) metric tables in `assets/font-metrics/` so headless compliance and overlap checks match macOS/Windows geometry deterministically.
- **No Silent Font Spoofing**: FigMend **never** embeds `Liberation Sans` claiming it is `Arial`. When exporting submission PDFs/TIFFs on Linux for a journal requiring `Arial`, `figmend doctor` and `export` verify that genuine `Arial` is installed (e.g., via `ttf-mscorefonts-installer`) or guide the user to emit a `.figmend-plan.json` for an Illustrator co-author.

---

## 6. Research Integrity & `provenance.json`

Every export writes a `<stem>.provenance.json` manifest verified by `ProvenanceManifest::verify_research_integrity()`:

- **Cryptographic Pixel Integrity**: Every placed/embedded raster records `initial_blake3_hex` and `export_blake3_hex` over decoded raw pixel samples. Vector-only fixes (`ResizeToWidth`, `SetFonts`, `EnforceMinStroke`, `RemapColors`) must preserve `initial_blake3_hex == export_blake3_hex` (`raw_pixels_unmodified: true`).
- **Vector-Only CVD Remapping**: Colorblind-safe palette remapping (`Okabe–Ito` / `Paul Tol`) applies strictly to vector fills and strokes; RGB `DataImage` micrographs/blots are flagged `Fixability::Manual` and never recolored automatically.
- **Raster-to-Vector Gates**: Unsure rasters default to `RasterClass::DataImage`. `trace_image` unconditionally refuses `DataImage`, requires explicit user `confirm_class` for `LineArt` (or explicit opt-in for `PlotAsImage`), and records `"traced from raster, not from data"` in `provenance.json`.
