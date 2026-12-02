# Font Metric & Encoding Tables Attribution

This directory contains pure numerical advance-width tables (per 1000 em units) and
canonical Unicode encoding tables used strictly for headless scientific figure layout
geometry, text overlap prediction, and legacy `Symbol`/`ZapfDingbats` corruption prevention:

- `liberation_sans.json`: Advance-width metrics for **Liberation Sans** (SIL Open Font License 1.1),
  metric-identical to `Arial` / `ArialMT` so Linux/CI checks match Illustrator geometry without
  spoofing proprietary fonts at submission export.
- `tex_gyre_heros.json`: Advance-width metrics for **TeX Gyre Heros** (GUST Font License),
  metric-identical to `Helvetica` / Adobe Standard Helvetica AFM.
- `adobe_symbol.json`: Adobe `Symbol` encoding (`0x20..0xFE` and PUA `0xF020..0xF0FE`) to canonical Unicode.
- `zapf_dingbats.json`: Adobe `ZapfDingbats` encoding (`0x20..0xFE` and PUA `0xF020..0xF0FE`) to canonical Unicode.
