# Built-In Journal Profiles, Named Variants & Custom YAML Guide

> `nature`, `elsevier`, `jci`, `science` and `cell_press` were checked against the publishers' pages in November 2026. `pnas` and `cancer_research` come from third-party summaries and are unverified; every check on them says so. Each YAML file marks where every value comes from; the YAML is the authority if a table here disagrees.

Exact ruleset thresholds compiled into FigMend from `profiles/*.yaml` (`crates/figmend-rules/src/profile.rs`), verified against [`schemas/profile.schema.json`](../../../../schemas/profile.schema.json).

---

## 1. All 8 Built-In Journal Profiles (`main` Variant)

Dimension tolerance is `±0.5 mm` (`DIMENSION_TOLERANCE_MM = 0.5`). Profiles trigger a `profile_stale` advisory warning once `last_verified` is older than `365` days.

| Profile ID | Name / Publisher | Widths: Single / 1.5 / Double (mm) | Max H (mm) | Allowed Fonts | Body Font (pt) | Panel Label (`size` / `weight` / `case` / `style`) | Min Stroke (pt) | Min DPI: Photo / Comb. / Line / Effects | Color Mode (`allow_cmyk`, Min CVD $\Delta E_{00}$) | Formats: Preferred / Raster (`max_file_size_mb`) |
|---|---|---|---|---|---|---|---|---|---|---|
| `nature` | Nature (Springer Nature) | `89` / `120` / `183` | `170` | `Arial`, `Helvetica`, `Symbol`, `Courier` | `5–7` | `8 pt` / `bold` / `lower` / `"a"` | `0.25` | `300` / `600` / `1000` / `600` | `RGB` (`false`, `5.0`) | `pdf, eps, ai` / `tiff` (`30 MB`) |
| `science` | Science (AAAS) | `57` / `121` / `184` | `230` | `Helvetica`, `Arial` | `5–8` | `10 pt` / `bold` / `upper` / `"A"` | `0.50` | `300` / `300` / `300` / `300` | `RGB` (`true`, `5.0`) | `pdf, eps, ai` / `tiff` (`30 MB`) |
| `cell_press` | Cell Press | `85` / `114` / `174` | `200` | `Arial` | `6–8` | `8 pt` / `bold` / `upper` / `"A"` | `0.50` | `300` / `500` / `1000` / `500` | `RGB` (`false`, `5.0`) | `pdf, tiff, eps` / `tiff, jpg, png` (`20 MB`) |
| `pnas` | PNAS | `87` / `114` / `178` | `225` | `Arial`, `Helvetica`, `Times`, `Times New Roman`, `Symbol`, `Mathematical Pi`, `European Pi` | `6–8` | `9 pt` / `bold` / `upper` / `"A"` | `0.50` | `300` / `600` / `1000` / `600` | `RGB` (`false`, `5.0`) | `pdf, eps, tiff` / `tiff` (`25 MB`) |
| `elsevier` | Elsevier (Generic) | `90` / `140` / `190` | `240` | `Arial`, `Helvetica`, `Times New Roman`, `Times`, `Courier`, `Symbol` | `6–8` | `8 pt` / `bold` / `lower` / `"a"` | `0.25` | `300` / `500` / `1000` / `500` | `RGB` (`true`, `5.0`) | `pdf, eps, ai` / `tiff, jpg` (`30 MB`) |
| `jci` | JCI | any `90`–`180` | `172.5` | `Helvetica`, `Arial` | `6–8` | `8 pt` / `normal` / `upper` / `"A"` | `0.25` | `600` / `600` / `600` / `600` | `RGB` (`false`, `5.0`) | `tiff, pdf, eps, ai` / `tiff` (`30 MB`) |
| `cancer_research` | Cancer Research (AACR) | any `80`–`180` | `240` | `Arial`, `Helvetica`, `Times New Roman`, `Times` | `8–12` | `12 pt` / `bold` / `upper` / `"A"` | `0.50` | `300` / `600` / `1200` / `600` | `RGB` (`true`, `5.0`) | `eps, ai, tiff` / `tiff, png` (`30 MB`) |
| `custom` | Custom Journal Template (`extends: nature`) | `89` / `120` / `183` | `235` | `Arial`, `Helvetica` | `5–7` | `8 pt` / `bold` / `lower` / `"a"` | `0.25` | `300` / `600` / `1000` / `600` | `RGB` (`false`, `6.0`) | `pdf, eps, ai` / `tiff, png` (`25 MB`) |

All `main` profiles except `jci` and `cancer_research` (which omit `no_text_outlines` and `fonts_embedded`) enable all 6 `RuleToggle` flags:
`no_text_outlines`, `fonts_embedded`, `no_type3_fonts`, `colorblind_safe`, `true_minus_sign`, `panel_label_sequence`.

---

## 2. Named Variants Across the 8 Built-In Profiles

Pass `variant` on MCP tools (`check_compliance`, `batch_check`, `fix_compliance`, `fix_for_submission`, `finish_output`, `save_fix_plan`, `panel_inspect`, `create_layout`, `export`, `get_profile`) or `--variant <NAME>` on CLI commands. Artboards named e.g. `"Extended Data Fig. 1"` or `"Graphical Abstract"` also trigger automatic variant hints (`ArtboardVariantHint`).

| # | Profile ID | Variant Name | Width Overrides (mm) | Max H (mm) | Font / Rule Overrides | Preferred / Raster Formats (`max_file_size_mb`) |
|---|---|---|---|---|---|---|
| 1 | `nature` | `extended_data` | *(inherits `89 / 120 / 183`)* | `170` | *(inherits `main`)* | `jpg, tiff, pdf` / `jpg, tiff` (`10 MB`) |
| 2 | `science` | `supplementary` | *(inherits `57 / 121 / 184`)* | `230` | *(inherits `main`)* | `pdf` / `tiff` (`50 MB`) |
| 3 | `cell_press` | `graphical_abstract` | `132` / `132` / `132` *(1:1 square)* | `132` | Body `8–12 pt`, panel `10 pt bold upper "A"`; omits `panel_label_sequence` | `pdf, tiff, eps` / `tiff` (`10 MB`) |
| 6 | `pnas` | `supporting_information` | *(inherits `87 / 114 / 178`)* | `225` | *(inherits `main`)* | `pdf, tiff, png, jpg` / `tiff, png, jpg` (`20 MB`) |
| 8 | `elsevier` | `graphical_abstract` | `133` / `140` / `190` | `120` | Omits `panel_label_sequence` | `pdf, eps, tiff` / `tiff, png` (`10 MB`) |
| 10 | `custom` | `extended_data` | *(inherits `89 / 120 / 183`)* | `180` | *(inherits `main`)* | `pdf, tiff, png` / `tiff, png, jpg` (`15 MB`) |
| 11 | `custom` | `graphical_abstract` | `89` / `120` / `183` | `110` | Omits `panel_label_sequence` | `pdf, tiff, png` / `tiff, png` (`10 MB`) |

---

## 3. All 29 Compliance `RuleId` Values & Fixability

Use these exact `snake_case` `RuleId` tokens when filtering `fix_compliance({ "handle": ..., "profile": ..., "only": [...] })` or inspecting `ComplianceReport.findings`:

- **Dimensions & Placement**: `profile_stale`, `artboard_clipping_risk`, `artboard_width`, `artboard_max_height`
- **Typography & Encoding**: `disallowed_font`, `legacy_symbol_encoding`, `latex_math_font_warning`, `missing_glyph_notdef`, `font_size_out_of_range`, `no_text_outlines`, `fonts_not_embedded`, `type3_font_detected`, `ascii_minus_sign`, `cross_panel_inconsistency`, `predicted_text_overlap`
- **Subfigure Panel Labels**: `panel_label_sequence`, `panel_label_style`, `panel_label_alignment`
- **Geometry & Strokes**: `stroke_too_thin`, `anisotropic_panel_scale`
- **Rasters & Effects**: `raster_dpi_too_low`, `raster_effects_dpi_too_low`
- **Color & Accessibility**: `disallowed_color_mode`, `colorblind_unsafe_palette`

Each `Finding` reports `fixability`:
- `"fixable_headless"` — remediable both headlessly (`fix_for_submission` / `figmend fix-submission`) and in Illustrator (`fix_compliance`).
- `"auto_illustrator"` — remediable automatically in Adobe Illustrator (`fix_compliance`).
- `"manual"` — requires author judgment or upstream re-export (e.g. `.notdef` tofu boxes, `CMMI10`/`CMSY10` LaTeX math fonts, low-PPI `data_image` micrographs, or red–green fluorescence channels).

---

## 4. Authoring Custom `extends:` YAML Profiles

Create `<your_id>.yaml` in a custom directory and pass `--profiles-dir <DIR>` (or set `FIGMEND_PROFILES_DIR=<DIR>`). Profiles use `#[serde(deny_unknown_fields)]`, cycle-checked `extends:` inheritance, and partial `variants:` overrides:

```yaml
id: nat_biomed_eng
name: "Nature Biomedical Engineering (Lab Standard)"
extends: nature                      # Inherit all unspecified fields from `nature`
source_url: "https://www.nature.com/natbiomedeng/for-authors"
last_verified: "2026-11-22"          # YYYY-MM-DD (> 365 days emits `profile_stale`)

# Override only the fields that differ from `nature`:
max_height_mm: 230

color:
  mode: RGB
  allow_cmyk: false
  min_cvd_delta_e: 6.0               # Stricter Machado 2009 + CIEDE2000 threshold

formats:
  preferred: ["pdf", "eps", "ai"]
  raster: ["tiff"]
  max_file_size_mb: 25

rules:
  - no_text_outlines
  - fonts_embedded
  - no_type3_fonts
  - colorblind_safe
  - true_minus_sign
  - panel_label_sequence

variants:
  extended_data:
    max_height_mm: 170
    formats:
      preferred: ["pdf", "tiff", "jpg"]
      raster: ["tiff", "jpg"]
      max_file_size_mb: 10
```

Verify your custom profile immediately from the CLI:

```bash
figmend profiles nat_biomed_eng --profiles-dir ./my-profiles
figmend profiles nat_biomed_eng --variant extended_data --profiles-dir ./my-profiles --format json
```

---

## Newer rules and profile fields

Five rules were added after the table above was written (29 in all): `stroke_too_thick` (profile sets `lines.max_width_pt`), `raster_dpi_too_high` (profile sets `raster.max_dpi`), `linked_image_not_embedded`, `gray_fill_out_of_range` (profile sets `color.gray_fills`) and `plot_areas_misaligned`; `panel_label_alignment` now also reports labels out of line with their row or column, and `panel_label_style` checks the slant when the profile sets `fonts.panel_label.italic`. All are manual or Illustrator fixes.

New optional profile fields:

| Field | Meaning |
|---|---|
| `widths_mm.allow_narrower` | A width below the target column passes (Science). |
| `fonts.panel_label.italic` | Required slant of panel labels (`true` PNAS, `false` Nature and JCI). |
| `lines.max_width_pt` | Maximum line weight (Cell Press 1.5 pt). |
| `raster.max_dpi` | Resolution above which the journal resamples. |
| `color.gray_fills` | `lightest_pct`, `darkest_pct`, `min_difference_pct` for grey fills (Cell Press 10 / 80 / 20). |
| `formats.refused` | Formats the journal refuses (JCI: `jpg`); used by `figmend verify`. |
| `value_notes` | Per value: `source` (`journal`, `summary`, `tool`) and `recommended`. A finding repeats the source, and a failure on a recommended value becomes a warning. Keys: `widths`, `max_height`, `fonts_allowed`, `font_size`, `panel_label`, `line_width_min`, `line_width_max`, `raster_dpi`, `effects_dpi`, `max_dpi`, `color_mode`, `color_vision`, `gray_fills`, `text_outlines`, `fonts_embedded`. |
