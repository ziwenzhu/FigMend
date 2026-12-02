# Changelog

All notable changes to FigMend are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [1.0.0] - 2026-12-02

First public release.

### Added

- `figmend check` / `check_compliance`: checks `.pdf` and PDF-compatible `.ai`
  figures against a journal profile (text size at print size, hairline strokes,
  stretched plots, legacy `Symbol`-font units, Type 3 fonts, low-resolution
  images, colours that are hard to tell apart with a colour-vision deficiency).
  Folder checks run in parallel and flag figures that are inconsistent with the
  rest. `--ci` exits 1 on failures; JSON and SARIF 2.1.0 output.
- Three ways to fix a figure, always on a copy:
  - live Adobe Illustrator editing (`ai_attach`, `fix_compliance`, `apply_ops`,
    `apply_plan`, `normalize_panel`, `place_panel`, `replace_panel`,
    `ai_place_svg`, `export`) with a write-once `<stem>.figmend-orig.ai` backup;
  - VectorCraft, headless, with no Adobe licence
    (`figmend fix-submission --engine vectorcraft`, opt-in, CLI only);
  - FigMend's own PDF engine (`figmend fix-submission`), writing a fixed PDF,
    an LZW TIFF and a provenance file.
- `finish` and `verify` for submission files (PDF, TIFF, PNG, JPEG).
- `snapshot`, `info`, `render_preview` and `diff` to inspect and compare
  figures, including colour-vision-deficiency and greyscale previews.
- `cleanup-svg`: cleans AI-generated SVGs while keeping text as text, guarded by
  a render-similarity check (`--min-ssim`, default 0.98), with optional
  vector PDF output.
- Panel style templates for re-exporting plots at 100% scale (Matplotlib
  `.mplstyle`, `ggplot2` `theme_figmend()`, and an experimental GraphPad Prism
  spec that still needs testing by users).
- Journal profiles: `nature`, `science`, `cell_press`, `elsevier`, `jci`
  (checked against publisher guidelines, November 2026), `pnas` and
  `cancer_research` (from third-party summaries, flagged as such), and a
  `custom` template with `extends:` inheritance and a JSON schema.
- Provenance files with `blake3` pixel hashes of embedded images.
- MCP server (`figmend mcp`, 29 tools, 17 headless), agent skill files, and a
  GitHub Action (`ziwenzhu/FigMend@v1.0.0`).

### Known limits

- Developed and tested on Windows only; macOS and Linux are untested.
- CMYK and PDF/X output are not supported.
- VectorCraft is itself alpha software; compare its output with the original.

[1.0.0]: https://github.com/ziwenzhu/FigMend/releases/tag/v1.0.0
