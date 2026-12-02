use std::collections::HashMap;
use std::sync::OnceLock;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::units::{ArtboardMm, EffectivePt};

const LIBERATION_SANS_JSON: &str =
    include_str!("../../../assets/font-metrics/liberation_sans.json");
const TEX_GYRE_HEROS_JSON: &str = include_str!("../../../assets/font-metrics/tex_gyre_heros.json");
const ADOBE_SYMBOL_JSON: &str = include_str!("../../../assets/font-metrics/adobe_symbol.json");
const ZAPF_DINGBATS_JSON: &str = include_str!("../../../assets/font-metrics/zapf_dingbats.json");

/// Font character encoding class used to guard scientific symbols against corruption
/// (e.g., preventing `10 μM` encoded as `0x6D 'm'` in Adobe `Symbol` from turning into `10 mM` in `Arial`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FontEncodingClass {
    #[default]
    Unicode,
    AdobeSymbol,
    ZapfDingbats,
    LatexMath,
    Unknown,
}

impl FontEncodingClass {
    /// Classifies font encoding from a PostScript or family name (automatically stripping
    /// 6-uppercase-letter PDF subset prefixes such as `"ABCDEF+SymbolMT"`).
    pub fn from_font_name(font_name: &str) -> Self {
        let clean = strip_pdf_subset_prefix(font_name).trim();
        if clean.is_empty() {
            return Self::Unknown;
        }
        let lower = clean.to_ascii_lowercase();

        if lower == "symbol"
            || lower == "symbolmt"
            || lower.starts_with("symbol-")
            || lower == "standard symbols l"
            || lower == "standardsymbolsl"
        {
            return Self::AdobeSymbol;
        }

        if lower.contains("zapfdingbats")
            || lower.contains("zapf dingbats")
            || lower == "dingbats"
            || lower == "itczapfdingbats"
        {
            return Self::ZapfDingbats;
        }

        // Classic TeX / Computer Modern / AMS math fonts with non-Unicode 7/8-bit math encodings
        const LATEX_PREFIXES: &[&str] = &[
            "cmmi", "cmsy", "cmex", "cmr", "cmbx", "cmti", "cmss", "msam", "msbm", "eufm", "eusm",
            "eurm", "rsfs", "stmary", "wasy",
        ];
        if LATEX_PREFIXES.iter().any(|pfx| {
            lower
                .strip_prefix(pfx)
                .is_some_and(|rest| rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
        }) {
            return Self::LatexMath;
        }

        Self::Unicode
    }
}

/// Strips a standard 6-letter uppercase PDF font subset tag (`"ABCDEF+ArialMT"` -> `"ArialMT"`).
pub fn strip_pdf_subset_prefix(font_name: &str) -> &str {
    let bytes = font_name.as_bytes();
    if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(u8::is_ascii_uppercase) {
        &font_name[7..]
    } else {
        font_name
    }
}

/// Open-licensed metric-equivalent font family bundled for deterministic headless geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricFontFamily {
    /// SIL OFL `Liberation Sans` — exact advance-width equivalent of `Arial` / `ArialMT`.
    LiberationSans,
    /// GUST `TeX Gyre Heros` — exact advance-width equivalent of `Helvetica` / `Nimbus Sans`.
    TexGyreHeros,
}

#[derive(Deserialize)]
struct RawFontMetricJson {
    family: String,
    metric_equivalent_of: Vec<String>,
    license: String,
    units_per_em: u16,
    ascender: i16,
    descender: i16,
    cap_height: i16,
    x_height: i16,
    default_advance: f64,
    regular_advances: HashMap<String, f64>,
    bold_advances: HashMap<String, f64>,
}

/// Parsed per-1000-em advance-width table for headless text bounding-box & overlap prediction.
#[derive(Debug, Clone)]
pub struct FontMetricTable {
    pub family: String,
    pub metric_equivalent_of: Vec<String>,
    pub license: String,
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub cap_height: i16,
    pub x_height: i16,
    pub default_advance: f64,
    regular: HashMap<u32, f64>,
    bold: HashMap<u32, f64>,
}

impl FontMetricTable {
    fn from_json_str(raw_json: &str) -> Self {
        let parsed: RawFontMetricJson =
            serde_json::from_str(raw_json).expect("bundled font metric JSON must be valid");
        let parse_map = |m: HashMap<String, f64>| -> HashMap<u32, f64> {
            m.into_iter()
                .map(|(k, v)| {
                    let hex = k
                        .strip_prefix("U+")
                        .expect("codepoint keys must start with U+");
                    let cp = u32::from_str_radix(hex, 16).expect("valid hex codepoint");
                    (cp, v)
                })
                .collect()
        };
        Self {
            family: parsed.family,
            metric_equivalent_of: parsed.metric_equivalent_of,
            license: parsed.license,
            units_per_em: parsed.units_per_em,
            ascender: parsed.ascender,
            descender: parsed.descender,
            cap_height: parsed.cap_height,
            x_height: parsed.x_height,
            default_advance: parsed.default_advance,
            regular: parse_map(parsed.regular_advances),
            bold: parse_map(parsed.bold_advances),
        }
    }

    /// Returns the character advance width in per-1000-em units.
    #[inline]
    pub fn advance_width_per_1000(&self, ch: char, bold: bool) -> f64 {
        let cp = ch as u32;
        if is_zero_width_or_combining(cp) {
            return 0.0;
        }
        if ch == '\t' {
            return self.advance_width_per_1000(' ', bold) * 4.0;
        }
        let map = if bold { &self.bold } else { &self.regular };
        if let Some(&adv) = map.get(&cp) {
            return adv;
        }
        if is_cjk_or_fullwidth(cp) {
            return 1000.0;
        }
        self.default_advance
    }
}

#[inline]
fn is_zero_width_or_combining(cp: u32) -> bool {
    matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xFEFF
    )
}

#[inline]
fn is_cjk_or_fullwidth(cp: u32) -> bool {
    matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
    )
}

/// Returns the bundled SIL OFL `Liberation Sans` (`= Arial`) metric table.
pub fn liberation_sans_metrics() -> &'static FontMetricTable {
    static TABLE: OnceLock<FontMetricTable> = OnceLock::new();
    TABLE.get_or_init(|| FontMetricTable::from_json_str(LIBERATION_SANS_JSON))
}

/// Returns the bundled GUST `TeX Gyre Heros` (`= Helvetica`) metric table.
pub fn tex_gyre_heros_metrics() -> &'static FontMetricTable {
    static TABLE: OnceLock<FontMetricTable> = OnceLock::new();
    TABLE.get_or_init(|| FontMetricTable::from_json_str(TEX_GYRE_HEROS_JSON))
}

/// Resolves a font family or PostScript name to its bundled metric table, returning
/// `(table, metric_family, is_exact_known_family, inferred_bold)`.
pub fn resolve_metric_table(
    font_family: &str,
) -> (&'static FontMetricTable, MetricFontFamily, bool, bool) {
    let clean = strip_pdf_subset_prefix(font_family).trim();
    let lower = clean.to_ascii_lowercase();
    let inferred_bold = lower.contains("bold")
        || lower.ends_with("-bd")
        || lower.ends_with("bdmt")
        || lower == "arialbd"
        || lower == "arialbi";

    if lower.contains("helvetica")
        || lower.contains("tex gyre heros")
        || lower.contains("texgyreheros")
        || lower.contains("nimbus sans")
        || lower.contains("nimbussan")
    {
        (
            tex_gyre_heros_metrics(),
            MetricFontFamily::TexGyreHeros,
            true,
            inferred_bold,
        )
    } else if lower.contains("arial")
        || lower.contains("liberation sans")
        || lower.contains("liberationsans")
        || lower.contains("arimo")
    {
        (
            liberation_sans_metrics(),
            MetricFontFamily::LiberationSans,
            true,
            inferred_bold,
        )
    } else {
        (
            liberation_sans_metrics(),
            MetricFontFamily::LiberationSans,
            false,
            inferred_bold,
        )
    }
}

/// Estimates rendered text bounding-box width in points (`pt`) using bundled `Liberation Sans` (`Arial`)
/// or `TeX Gyre Heros` (`Helvetica`) per-1000-em advance widths.
///
/// Multi-line text (`\n`, `\r\n`, or ExtendScript `\r`) returns the maximum line width across lines.
/// Automatically detects bold PostScript/family names (e.g., `"Arial-BoldMT"`, `"Helvetica Bold"`).
pub fn estimate_text_width_pt(text: &str, font_family: &str, size_pt: f64) -> f64 {
    let (_, _, _, inferred_bold) = resolve_metric_table(font_family);
    estimate_text_width_bold_pt(text, font_family, inferred_bold, size_pt)
}

/// Estimates rendered text bounding-box width in points (`pt`) with explicit `bold` style control.
pub fn estimate_text_width_bold_pt(text: &str, font_family: &str, bold: bool, size_pt: f64) -> f64 {
    if text.is_empty() || size_pt <= 0.0 || !size_pt.is_finite() {
        return 0.0;
    }
    let (table, _, _, inferred_bold) = resolve_metric_table(font_family);
    let use_bold = bold || inferred_bold;

    let mut max_units = 0.0_f64;
    for line in split_pdf_or_ai_lines(text) {
        let line_units: f64 = line
            .chars()
            .map(|ch| table.advance_width_per_1000(ch, use_bold))
            .sum();
        if line_units > max_units {
            max_units = line_units;
        }
    }
    (max_units / f64::from(table.units_per_em)) * size_pt
}

/// Typed wrapper returning estimated printed width in [`EffectivePt`].
#[inline]
pub fn estimate_effective_text_width(
    text: &str,
    font_family: &str,
    bold: bool,
    size: EffectivePt,
) -> EffectivePt {
    EffectivePt(estimate_text_width_bold_pt(text, font_family, bold, size.0))
}

/// Typed wrapper returning estimated printed width in [`ArtboardMm`].
#[inline]
pub fn estimate_text_width_mm(
    text: &str,
    font_family: &str,
    bold: bool,
    size: EffectivePt,
) -> ArtboardMm {
    estimate_effective_text_width(text, font_family, bold, size).to_mm()
}

fn split_pdf_or_ai_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split("\r\n").flat_map(|part| part.split(['\n', '\r']))
}

#[derive(Deserialize)]
struct RawEncodingEntry {
    unicode: String,
}

#[derive(Deserialize)]
struct RawEncodingJson {
    mappings: HashMap<String, RawEncodingEntry>,
}

fn parse_single_byte_encoding_json(raw_json: &str) -> [Option<char>; 256] {
    let parsed: RawEncodingJson =
        serde_json::from_str(raw_json).expect("bundled encoding JSON must be valid");
    let mut table = [None; 256];
    for (byte_hex, entry) in parsed.mappings {
        let b_str = byte_hex
            .strip_prefix("0x")
            .expect("byte key must start with 0x");
        let byte_idx = usize::from_str_radix(b_str, 16).expect("valid byte hex");
        let u_str = entry
            .unicode
            .strip_prefix("U+")
            .expect("unicode value must start with U+");
        let u_cp = u32::from_str_radix(u_str, 16).expect("valid unicode hex");
        table[byte_idx] = Some(char::from_u32(u_cp).expect("valid unicode scalar"));
    }
    table
}

fn adobe_symbol_table() -> &'static [Option<char>; 256] {
    static TABLE: OnceLock<[Option<char>; 256]> = OnceLock::new();
    TABLE.get_or_init(|| parse_single_byte_encoding_json(ADOBE_SYMBOL_JSON))
}

fn zapf_dingbats_table() -> &'static [Option<char>; 256] {
    static TABLE: OnceLock<[Option<char>; 256]> = OnceLock::new();
    TABLE.get_or_init(|| parse_single_byte_encoding_json(ZAPF_DINGBATS_JSON))
}

/// Maps a single Adobe `Symbol` byte (`0x20..=0xFE`) or Microsoft/TrueType Symbol Private Use Area
/// codepoint (`0xF020..=0xF0FE`, plus Adobe PUA `0xF8E5`..`0xF8FE`) to its canonical Unicode `char`.
#[inline]
pub fn adobe_symbol_to_unicode(codepoint: u32) -> Option<char> {
    let byte = match codepoint {
        0x00..=0xFF => codepoint as usize,
        0xF000..=0xF0FF => (codepoint - 0xF000) as usize,
        // Legacy Adobe Corporate Use PUA glyphs occasionally emitted by older Mac/PostScript drivers
        0xF8E5 => return Some('\u{203E}'), // radicalex
        0xF8E6 => return Some('\u{23D0}'), // arrowvertex
        0xF8E7 => return Some('\u{23AF}'), // arrowhorizex
        _ => return None,
    };
    adobe_symbol_table()[byte]
}

/// Maps a single Adobe `ZapfDingbats` byte (`0x20..=0xFE`) or TrueType PUA codepoint (`0xF020..=0xF0FE`)
/// to its canonical Unicode `char`.
#[inline]
pub fn zapf_dingbats_to_unicode(codepoint: u32) -> Option<char> {
    let byte = match codepoint {
        0x00..=0xFF => codepoint as usize,
        0xF000..=0xF0FF => (codepoint - 0xF000) as usize,
        _ => return None,
    };
    zapf_dingbats_table()[byte]
}

/// Detailed result of transcoding a text run to canonical Unicode prior to changing its font family.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TranscodeReport {
    pub text: String,
    pub changed: bool,
    pub can_change_font_safely: bool,
    pub unmapped_codepoints: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Transcodes `text` from `encoding_class` into canonical UTF-8 Unicode so changing font family
/// to `Arial` or `Helvetica` preserves scientific units and symbols (`10 μM`, `ΔF/F`, `±`, `°`).
///
/// - `AdobeSymbol`: maps `0x20..=0xFE` and PUA `0xF020..=0xF0FE` via the official Adobe Symbol map
///   (`0x6D 'm' -> U+03BC 'μ'`, `'D' -> U+0394 'Δ'`, `0xB1 -> '±'`, `'−'`, full Greek & math),
///   and normalizes visual-homoglyph SI unit suffixes after `μ` (such as `"10 mM"` -> `"10 μM"` with
///   canonical ASCII `'M'` `U+004D` rather than Greek capital Mu `U+039C`) when authors styled an
///   entire unit label in `Symbol`.
/// - `ZapfDingbats`: maps `0x20..=0xFE` and PUA `0xF020..=0xF0FE` to canonical Unicode dingbats.
/// - `Unicode` / `LatexMath` / `Unknown`: leaves characters untouched (use [`transcode_run`] to
///   check `can_change_font_safely` before mutating `LatexMath` spans).
pub fn transcode_to_unicode(text: &str, encoding_class: FontEncodingClass) -> String {
    transcode_run(text, encoding_class).text
}

/// Transcodes a text run and reports whether switching its font to a standard Unicode sans-serif
/// family (`Arial` / `Helvetica`) is loss-free.
pub fn transcode_run(text: &str, encoding_class: FontEncodingClass) -> TranscodeReport {
    match encoding_class {
        FontEncodingClass::Unicode => TranscodeReport {
            text: text.to_owned(),
            changed: false,
            can_change_font_safely: true,
            unmapped_codepoints: Vec::new(),
            warning: None,
        },
        FontEncodingClass::AdobeSymbol => {
            let mut raw_mapped = String::with_capacity(text.len() * 2);
            let mut unmapped = Vec::new();
            for ch in text.chars() {
                if matches!(ch, '\n' | '\r' | '\t') {
                    raw_mapped.push(ch);
                    continue;
                }
                let cp = ch as u32;
                if let Some(mapped) = adobe_symbol_to_unicode(cp) {
                    raw_mapped.push(mapped);
                } else if (0x0100..0xE000).contains(&cp) || cp >= 0xF900 {
                    // Already canonical non-PUA Unicode above Latin-1
                    raw_mapped.push(ch);
                } else {
                    unmapped.push(cp);
                    raw_mapped.push(ch);
                }
            }
            let normalized = normalize_symbol_si_unit_homoglyphs(&raw_mapped);
            let changed = normalized != text;
            let ok = unmapped.is_empty();
            TranscodeReport {
                text: normalized,
                changed,
                can_change_font_safely: ok,
                warning: if ok {
                    None
                } else {
                    Some(format!(
                        "Symbol text run contains {} unmapped byte(s): {:?}",
                        unmapped.len(),
                        unmapped
                    ))
                },
                unmapped_codepoints: unmapped,
            }
        }
        FontEncodingClass::ZapfDingbats => {
            let mut out = String::with_capacity(text.len() * 3);
            let mut unmapped = Vec::new();
            for ch in text.chars() {
                if matches!(ch, '\n' | '\r' | '\t') {
                    out.push(ch);
                    continue;
                }
                let cp = ch as u32;
                if let Some(mapped) = zapf_dingbats_to_unicode(cp) {
                    out.push(mapped);
                } else if (0x0100..0xE000).contains(&cp) || cp >= 0xF900 {
                    out.push(ch);
                } else {
                    unmapped.push(cp);
                    out.push(ch);
                }
            }
            let changed = out != text;
            let ok = unmapped.is_empty();
            TranscodeReport {
                text: out,
                changed,
                can_change_font_safely: ok,
                warning: if ok {
                    None
                } else {
                    Some(format!(
                        "ZapfDingbats text run contains {} unmapped byte(s): {:?}",
                        unmapped.len(),
                        unmapped
                    ))
                },
                unmapped_codepoints: unmapped,
            }
        }
        FontEncodingClass::LatexMath => TranscodeReport {
            text: text.to_owned(),
            changed: false,
            can_change_font_safely: false,
            unmapped_codepoints: Vec::new(),
            warning: Some(
                "Specialized LaTeX math font encoding (e.g. CMMI10/CMSY10); leave font untouched"
                    .to_owned(),
            ),
        },
        FontEncodingClass::Unknown => TranscodeReport {
            text: text.to_owned(),
            changed: false,
            can_change_font_safely: false,
            unmapped_codepoints: Vec::new(),
            warning: Some(
                "Unknown font encoding class; inspect before changing font family".to_owned(),
            ),
        },
    }
}

/// When a user applies Adobe `Symbol` to a whole micro-unit token such as `"10 mM"`, `"5 mA"`, `"2 mT"`,
/// `'m'` (`0x6D`) maps to `'μ'` (`U+03BC`) and the trailing SI base unit `'M'`/`'A'`/`'T'`/`'N'`/`'H'`/`'K'`
/// maps to visually identical Greek capitals (`Μ`/`Α`/`Τ`/`Ν`/`Η`/`Κ`). Normalizing that trailing homoglyph
/// back to canonical ASCII Latin when `μ<Unit>` sits at a token boundary produces clean `"10 μM"` (`U+03BC` + `'M'`)
/// while keeping full Greek words/alphabets untouched.
fn normalize_symbol_si_unit_homoglyphs(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\u{03BC}' && i + 1 < chars.len() {
            let prev_ok = i == 0 || !is_greek_letter(chars[i - 1]);
            let next_ok = i + 2 == chars.len() || !chars[i + 2].is_alphabetic();
            if prev_ok && next_ok {
                let ascii_unit = match chars[i + 1] {
                    '\u{039C}' => Some('M'), // micromolar (μM)
                    '\u{0391}' => Some('A'), // microampere (μA)
                    '\u{03A4}' => Some('T'), // microtesla (μT)
                    '\u{039D}' => Some('N'), // micronewton (μN)
                    '\u{0397}' => Some('H'), // microhenry (μH)
                    '\u{039A}' => Some('K'), // microkelvin (μK)
                    '\u{0392}' => Some('B'), // microbel (μB)
                    _ => None,
                };
                if let Some(latin) = ascii_unit {
                    out.push('\u{03BC}');
                    out.push(latin);
                    i += 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[inline]
fn is_greek_letter(ch: char) -> bool {
    matches!(ch as u32, 0x0370..=0x03FF)
}
