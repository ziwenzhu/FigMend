# Golden Regression Fixtures (`tests/golden/`)

Deterministic, synthetic, copyright-clean golden fixtures (`2` `.svg` + `2` `.pdf` + `1` `.ai`) exercising `figmend-svg`, `figmend-pdf`, `figmend-rules`, `figmend-vc`, `figmend-core`, and `figmend-cli` end-to-end. Real unpublished lab `.ai` figures never live in this repository; they are read locally from `FIGMEND_CORPUS_DIR` via `figmend corpus`.

---

> **Counts below predate the 2026-11-23 revision.** Since then sizes are judged at print scale, panel labels are chosen as a set, and unembedded-font findings are per line, so `noncompliant_nature_2panel.pdf` now gives 22 failures (not 18) under `--profile nature --column single`, with printed sizes quoted at 81% scale. The pass/fail outcomes and exit codes in this table still hold. `fix-submission` now exits 1 while failures remain.

## Summary Matrix

| # | Fixture | Format / Container | Dimensions | Expected CLI Command | Expected Exit Code |
|---:|---|---|---|---|---:|
| 1 | [`messy_chatgpt_pathway.svg`](messy_chatgpt_pathway.svg) | SVG 1.1 | `420 × 260 px` (`viewBox="0 0 420 260"`) | `figmend cleanup-svg tests/golden/messy_chatgpt_pathway.svg --inspect-only` | `0` (`11` auto-repairable issues) |
| 2 | [`outlined_text_warning.svg`](outlined_text_warning.svg) | SVG 1.1 | `240 × 120 px` (`viewBox="0 0 240 120"`) | `figmend cleanup-svg tests/golden/outlined_text_warning.svg --inspect-only` | `0` (`2` error-level issues retained) |
| 3 | [`noncompliant_nature_2panel.pdf`](noncompliant_nature_2panel.pdf) | `%PDF-1.7` (1 page, 2 panels) | `110.0 × 85.0 mm` (`311.8110 × 240.9449 pt`) | `figmend check tests/golden/noncompliant_nature_2panel.pdf --profile nature --column single --ci` | `1` (`FAIL`: `18` findings across `10` rule IDs) |
| 4 | [`compliant_nature_single.pdf`](compliant_nature_single.pdf) | `%PDF-1.7` (1 page, 2 panels) | `89.0 × 68.0 mm` (`252.2835 × 192.7559 pt`) | `figmend check tests/golden/compliant_nature_single.pdf --profile nature --column single --ci` | `0` (`PASS`: `0` fails, `0` warnings) |
| 5 | [`multi_artboard_main_and_ed.ai`](multi_artboard_main_and_ed.ai) | `%PDF-1.5` + Illustrator `PieceInfo` (`.ai`, 2 artboards + pasteboard) | Artboard 0: `89.0 × 70.0 mm`<br>Artboard 1: `183.0 × 150.0 mm` | `figmend check tests/golden/multi_artboard_main_and_ed.ai --profile nature --column auto --ci` | `0` (`PASS`: `0` fails, `2` pasteboard items ignored) |

### Deterministic Regeneration

All three binary `.pdf` / `.ai` fixtures are synthesized byte-for-byte deterministically using only the Python 3 standard library (including embedded subset TrueType `sfnt` binaries, `/ToUnicode` CMaps, `FlateDecode` streams, grayscale `/Image` XObjects, and `blake3` verification):

```bash
python -B corpus_harness/generate_golden_fixtures.py --verify-determinism
```

---

## SVG Golden Fixtures

### 1. [`messy_chatgpt_pathway.svg`](messy_chatgpt_pathway.svg)

- **Dimensions:** `420 × 260 px` (`viewBox="0 0 420 260"`, `10,106` bytes)
- **Purpose:** Simulates a messy LLM-generated / broken-export biological signaling schematic containing **all auto-repairable AI-SVG pathologies** while keeping live `<text>`:

| Seeded Pathology | Element / Location | Expected `figmend cleanup-svg` Result |
|---|---|---|
| `FullPageBackgroundRect` | `<rect id="canvas_bg" x="0" y="0" width="420" height="260" fill="#ffffff"/>` | Detected (`strip_white_background_rect` optional; preserved cleanly by default or stripped when requested) |
| `RedundantClipPath` | `#clip_full_noop` (`420×260` full-bounds clip) + duplicate `#clip_box_a` / `#clip_box_b` | Full-bounds no-op clip removed; duplicate `<clipPath>` definitions deduplicated |
| `UnusedDefs` | Unreferenced `<linearGradient id="unused_ai_grad">` in `<defs>` | Pruned cleanly |
| `InvisibleElement` | `<rect id="ghost_hit_box" opacity="0" .../>` and zero-size `<rect id="zero_box" width="0" height="0"/>` | Removed |
| `SplitTextFragments` | Per-word `<tspan>` runs (`"MAPK"`, `" "`, `"Signaling"`, `" "`, `"Cascade"`) + `"log2(FC) = "` / `"-2.5"` | Merged into clean contiguous live `<text>` (`merged_text_count >= 1`, `live_text_count_after > 0`) |
| `AsciiMinusInNumericLabel` | `<text>` labels `"-2.5"` and `"log2(FC) = -2.5"`, alongside `"IL-6 Receptor"` | Numeric ASCII `'-'` (`U+002D`) converted to Unicode minus `'−'` (`U+2212`: `"−2.5"`), while `"IL-6"` hyphen remains ASCII `'-'` |
| `MicroSegmentedStroke` | `<polyline id="noisy_signal_curve">` with **400 segments** (401 vertices spaced `0.35 px` apart with `±0.055 px` sub-pixel jitter) | Simplified via `kurbo::BezPath` (`segments_before >= 400` → `segments_after < 15`) while preserving `resvg` + `image-compare` structural **SSIM ≥ 0.99** |
| Inline CSS & wrapper bloat | Nested single-child identity `<g transform="translate(0,0)">` + `style="cursor: pointer; user-select: none; ..."` | Collapsed wrapper groups, browser-only CSS stripped, shared styles hoisted |

```bash
figmend cleanup-svg tests/golden/messy_chatgpt_pathway.svg -o /tmp/cleaned.svg --format markdown
# Exit code: 0
```

---

### 2. [`outlined_text_warning.svg`](outlined_text_warning.svg)

- **Dimensions:** `240 × 120 px` (`viewBox="0 0 240 120"`, `941` bytes)
- **Planted Findings (`2` non-auto-fixable error-level issues):**
  1. `OutlinedTextCluster` — 6 glyph-sized `<path>` contours aligned along baseline `y = 48.0 px` (`x = 20..67 px`, height `~10 px`) with `0` live `<text>` elements in the document.
  2. `EmbeddedBase64Raster` — `<image id="disguised_blot">` wrapping an inline base64 PNG data URI (`~72` bytes).
- **Expected Result:** `figmend cleanup-svg` exits `0` and retains both error-level issues in `issues_remaining` so `no_text_outlines` and vector-purity checks report them explicitly rather than silently hiding them.

```bash
figmend cleanup-svg tests/golden/outlined_text_warning.svg --inspect-only --format json
# Exit code: 0
```

---

## PDF & Adobe Illustrator (`.ai`) Golden Fixtures

### 3. [`noncompliant_nature_2panel.pdf`](noncompliant_nature_2panel.pdf)

- **Container & Dimensions:** `%PDF-1.7`, 1 page, `110.0 × 85.0 mm` `MediaBox` / `CropBox` (`311.8110 × 240.9449 pt`, `6,165` bytes)
- **File `blake3`:** `71350544f5cf286e2f4adf61c6206bd87efb2c70ee9024ef72420bbe49465609`
- **Planted Compliance Violations (`18` `Fail` findings across `10` distinct `RuleId`s under `--profile nature --column single --ci`):**

| Rule ID | Planted Pathology in PDF | Measured / Reported Detail |
|---|---|---|
| `artboard_width` | `110.0 × 85.0 mm` `MediaBox` | Width `110.00 mm` violates Nature single-column `89.00 ± 0.5 mm` |
| `panel_label_style` | Regular `8.0 pt` parenthesized uppercase `'(A)'` & `'(C)'` | Violates Nature `8.0 pt` **bold** lowercase `'a'` style |
| `panel_label_sequence` | Panel labels `'(A)'` and `'(C)'` | Broken sequence `["a", "c"]` instead of `["a", "b"]` |
| `font_size_out_of_range` | `8.0 pt` tick runs (`'-2.5'`, `'0.0'`, `'2.5'`) inside a `0.4×` CTM (`0.4 0 0 0.4 tx ty cm`) | Effective printed size `3.20 pt` (`< 5.0 pt` Nature minimum) |
| `ascii_minus_sign` | Tick label `'-2.5'` (`U+002D`) alongside `'IL-6 response'` and `'IL-6 blot'` | Flags `'-2.5'` → `'−2.5'` (`U+2212`) while preserving both `'IL-6'` gene hyphens (`0` false positives) |
| `fonts_not_embedded` | `/Type1` `/BaseFont /Symbol` dictionary without `/FontDescriptor` | Unembedded font stream detected (`all_fonts_embedded = false`) |
| `legacy_symbol_encoding` | Single-byte `/Symbol` run `(10 mM) Tj` (`0x6D` = `'m'` → Greek `'μ'`) | Requires transcoding `'10 mM'` → `'10 μM'` (`U+03BC` + ASCII `'M'`) before switching to `Arial` |
| `type3_font_detected` + `disallowed_font` | `/Subtype /Type3` procedural font `/T3Matplotlib` run `(pv) Tj` | Flags bitmap/procedural Type 3 font (`has_type3_fonts = true`) |
| `stroke_too_thin` | Horizontal gridline stroked at `0.12 w` | Effective stroke width `0.120 pt` (`< 0.25 pt` Nature minimum) |
| `colorblind_unsafe_palette` | Red (`1.0 0.0 0.0 RG` = `#FF0000`) + green (`0.0 0.65 0.0 RG` = `#00A600`) plot series | Collapses to Machado 2009 Deuteranopia `CIEDE2000 = 3.40` (`< 5.0` threshold) |
| `raster_dpi_too_low` | `60 × 40 px` 8-bit `/DeviceGray` `/Image` XObject placed at `25.0 × 16.7 mm` | Effective resolution `60.84 ppi` (`~61 ppi < 300 ppi` `photo` threshold) |

- **Embedded Grayscale `/Image` XObject Provenance:**
  - Dimensions: `60 × 40 px` (`2,400` raw 8-bit luma bytes), placed at `25.0 × 16.7 mm` (`60.84 ppi`)
  - Deterministic formula: two Gaussian spots plus `((x * 7 + y * 13) % 9) - 4` grain (`build_low_dpi_micrograph_gray8()` in `corpus_harness/generate_golden_fixtures.py`)
  - Raw decoded pixel `blake3`: `233e67ffcc9344dc5e934fae87672b9f654adeb275902d330b8312da6c061bcb`

```bash
figmend check tests/golden/noncompliant_nature_2panel.pdf --profile nature --column single --ci
# Expected exit code: 1 (FAIL — 18 fails, 0 warnings)
```

---

### 4. [`compliant_nature_single.pdf`](compliant_nature_single.pdf)

- **Container & Dimensions:** `%PDF-1.7`, 1 page, `89.0 × 68.0 mm` `MediaBox` / `CropBox` / `TrimBox` / `ArtBox` (`252.2835 × 192.7559 pt`, `19,379` bytes)
- **File `blake3`:** `41065df5fd2c71b0671686c15a1c455f7503b6ef15adbe50b6868bbfedfd8014`
- **Design & Verified Compliance Properties (`0` fails, `0` warnings):**
  - **Column dimensions:** Exact Nature single-column `89.0 × 68.0 mm` (`<= 247.0 mm` max height).
  - **Embedded TrueType fonts:** Subset `/Type0` (`CIDFontType2` + `/FontFile2` + `/ToUnicode`) `ABCDEF+ArialMT` (`weight = 400`) and `BCDEFG+Arial-BoldMT` (`weight = 700`), verified by `lopdf`, `ttf-parser`, and `hayro` (`all_fonts_embedded = true`, `has_type3_fonts = false`, `notdef_count = 0`).
  - **Typography & micro-typography:** Uniform `6.5 pt` axis/tick/lane labels (`5.0–7.0 pt` allowed), bold `8.0 pt` lowercase `'a'` & `'b'` panel labels at identical corner offsets, Unicode minus sign `U+2212` (`'−2.5'`), Unicode micro unit `'10 μM'`, rotated `90°` Y-axis title `'ΔF/F (%)'` (`6.5 pt` SVD-invariant), and preserved `'IL-6'` hyphen.
  - **Vector strokes & Okabe–Ito palette:** `0.50 pt` axes/series strokes (`>= 0.25 pt`) using colorblind-safe Okabe–Ito blue (`#0072B2`) and vermilion (`#D55E00`) in RGB mode (`DeviceRGB` + `DeviceGray`).
  - **High-resolution grayscale blot `/Image` XObject:** `355 × 236 px` (`83,780` raw 8-bit luma bytes) placed at `25.0 × 16.6 mm` → **`360.68 ppi`** (`>= 300 ppi`), raw pixel `blake3`: `4d0941d5444a5bc3a5f74a921023ad192db760f8d3b96e8a88621e2c173667c1`.

```bash
figmend check tests/golden/compliant_nature_single.pdf --profile nature --column single --ci
# Expected exit code: 0 (PASS — 0 fails, 0 warnings)
```

---

### 5. [`multi_artboard_main_and_ed.ai`](multi_artboard_main_and_ed.ai)

- **Container & Compatibility:** Multi-page PDF-compatible Adobe Illustrator `.ai` (`%PDF-1.5`, `6,943` bytes) containing `/PieceInfo << /Illustrator ... >>` and `%AI9_PrivateDataBegin` private stream markers (`AiCompatibility::PdfCompatibleAi { has_piece_info: true }`) plus `/PageLabels` (`"Fig 1"`, `"Extended Data Fig 1"`).
- **File `blake3`:** `5afa871f00802eea8383f89f889443ed045d8f4405af699fa82beb139baa7904`
- **Artboards & Pasteboard Scratch Items:**
  - **Page / Artboard 0 (`"Fig 1"`):** `89.0 × 70.0 mm` `CropBox` / `ArtBox` (Nature single-column `89 mm`), 2 panels (`'a'`, `'b'`), `6.5 pt` embedded `Arial` text, `0.50 pt` Okabe–Ito strokes. `MediaBox` extends `25.0 mm` below `CropBox` (`[0, -70.8661, 252.2835, 198.4252] pt`) hosting **2 pasteboard scratch items** outside `CropBox` (`0.10 pt` hairline stroke at `y = -12 mm` + `3.0 pt` `'SCRATCH -2.5'` note at `y = -18 mm`).
  - **Page / Artboard 1 (`"Extended Data Fig 1"`):** `183.0 × 150.0 mm` `CropBox` / `ArtBox` (Nature double-column `183 mm`, within `extended_data` `170 mm` max height), 2 panels (`'a'`, `'b'`), `6.5 pt` embedded `Arial` text (`ArtboardVariantHint::ExtendedData`), `0.50–0.60 pt` Okabe–Ito strokes.
- **Expected Result:** `figmend check` inspects both artboards (`checked_artboards: [0, 1]`), classifies both out-of-`CropBox` items as `Placement::Pasteboard` (`ignored_pasteboard_items: 2`), and exits `0` (`PASS`).

```bash
# Check all artboards automatically (89 mm single + 183 mm double, ignoring 2 pasteboard items):
figmend check tests/golden/multi_artboard_main_and_ed.ai --profile nature --column auto --ci
# Expected exit code: 0 (PASS — 0 fails, 0 warnings, ignored_pasteboard_items = 2)

# Check Extended Data artboard specifically against the `extended_data` variant:
figmend check tests/golden/multi_artboard_main_and_ed.ai --profile nature --variant extended_data --column double --artboard 1 --ci
# Expected exit code: 0 (PASS)

# Batch-check the entire `tests/golden` directory (2 PASS, 1 FAIL):
figmend check tests/golden --profile nature --column auto --ci
# Expected exit code: 1
```
