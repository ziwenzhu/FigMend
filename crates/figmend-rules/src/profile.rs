use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use figmend_model::{ArtboardMm, ColorMode, EffectivePt, Ppi, RasterDpiCategory};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const BUILTIN_PROFILES: &[(&str, &str)] = &[
    ("nature", include_str!("../../../profiles/nature.yaml")),
    ("science", include_str!("../../../profiles/science.yaml")),
    (
        "cell_press",
        include_str!("../../../profiles/cell_press.yaml"),
    ),
    ("pnas", include_str!("../../../profiles/pnas.yaml")),
    ("elsevier", include_str!("../../../profiles/elsevier.yaml")),
    ("jci", include_str!("../../../profiles/jci.yaml")),
    (
        "cancer_research",
        include_str!("../../../profiles/cancer_research.yaml"),
    ),
    ("custom", include_str!("../../../profiles/custom.yaml")),
];

/// Staleness threshold in days (12 months) before warning that author guidelines should be re-verified.
pub const PROFILE_STALENESS_DAYS: i64 = 365;

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("I/O error reading profile '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("YAML syntax/schema error in profile '{source_name}': {message}")]
    YamlParse {
        source_name: String,
        message: String,
    },

    #[error("unknown journal profile '{id}' (available: {available:?})")]
    UnknownProfile { id: String, available: Vec<String> },

    #[error("unknown variant '{variant}' on profile '{profile_id}' (available: {available:?})")]
    UnknownVariant {
        profile_id: String,
        variant: String,
        available: Vec<String>,
    },

    #[error("inheritance cycle detected in `extends` chain: {0}")]
    InheritanceCycle(String),

    #[error("incomplete resolved profile '{profile_id}': missing required field `{field}`")]
    MissingRequiredField {
        profile_id: String,
        field: &'static str,
    },

    #[error("invalid domain invariant in profile '{profile_id}': {reason}")]
    InvalidInvariant { profile_id: String, reason: String },
}

/// Panel label font weight in journal guidelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PanelLabelWeight {
    Bold,
    Normal,
}

/// Panel label letter case in journal guidelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PanelLabelCase {
    Lower,
    Upper,
}

/// Primary color space required by a journal profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ProfileColorMode {
    RGB,
    CMYK,
}

impl ProfileColorMode {
    #[inline]
    pub const fn to_model_color_mode(self) -> ColorMode {
        match self {
            Self::RGB => ColorMode::Rgb,
            Self::CMYK => ColorMode::Cmyk,
        }
    }
}

/// Named boolean compliance rules toggled in a journal profile's `rules:` list.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RuleToggle {
    NoTextOutlines,
    FontsEmbedded,
    NoType3Fonts,
    ColorblindSafe,
    TrueMinusSign,
    PanelLabelSequence,
}

/// Partial column-width overrides in millimeters.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawWidthsMm {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_and_half: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub double: Option<f64>,
    /// Set when the journal gives a range of acceptable widths rather than fixed column
    /// widths: any width from `single` to `double` is then acceptable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any_width_in_range: Option<bool>,
    /// Set when the journal lets simple figures be narrower than a column: a width below the
    /// target column is then acceptable, a width above it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_narrower: Option<bool>,
}

/// Partial body/axis/tick font size range in points.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawFontSizeRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

/// Partial subfigure panel-label specification (`a`, `A`, `(a)`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawPanelLabelSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<PanelLabelWeight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<PanelLabelCase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// `true` when the journal asks for italic labels, `false` for upright ones. Leave out
    /// when the journal does not say; the slant is then not checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
}

/// Partial typography specification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawFontsSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_pt: Option<RawFontSizeRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_label: Option<RawPanelLabelSpec>,
}

/// Partial stroke/line specification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawLinesSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width_pt: Option<f64>,
}

/// Partial minimum raster resolution thresholds by image category.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawMinDpiSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_art: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combination: Option<f64>,
}

/// Partial raster & live-effects resolution specification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawRasterSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_dpi: Option<RawMinDpiSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_effects_dpi: Option<f64>,
    /// Resolution above which the journal resamples or refuses images (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_dpi: Option<f64>,
}

/// Limits on grey fills, in percent black (0 = white, 100 = black).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrayFillLimits {
    pub lightest_pct: f64,
    pub darkest_pct: f64,
    /// Smallest difference two distinct grey fills may have.
    pub min_difference_pct: f64,
}

/// Where a profile value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueSource {
    /// Read from the publisher's own guidelines.
    Journal,
    /// Taken from a third-party summary of the guidelines; not checked against the publisher.
    Summary,
    /// A FigMend default; the journal does not state it.
    Tool,
}

/// The profile values a finding can be traced back to.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProfileValue {
    Widths,
    MaxHeight,
    FontsAllowed,
    FontSize,
    PanelLabel,
    LineWidthMin,
    LineWidthMax,
    RasterDpi,
    EffectsDpi,
    MaxDpi,
    ColorMode,
    ColorVision,
    GrayFills,
    TextOutlines,
    FontsEmbedded,
}

/// What is known about one profile value: its source, and whether the journal only
/// recommends it (a recommended value gives a warning, never a failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValueNote {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ValueSource>,
    #[serde(default)]
    pub recommended: bool,
}

/// Partial color-space and color-vision-deficiency contrast specification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawColorSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProfileColorMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_cmyk: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cvd_delta_e: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gray_fills: Option<GrayFillLimits>,
}

/// Partial submission file-format and upload size specification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawFormatsSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_size_mb: Option<f64>,
    /// File formats the journal refuses (for example `jpg`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Vec<String>>,
}

/// Partial overrides inside a profile's `variants:` map (e.g., `extended_data`, `graphical_abstract`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawProfileOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widths_mm: Option<RawWidthsMm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fonts: Option<RawFontsSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<RawLinesSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster: Option<RawRasterSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<RawColorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<RawFormatsSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<RuleToggle>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub value_notes: BTreeMap<ProfileValue, ValueNote>,
}

/// Stage-1 deserializable YAML profile (`profiles/*.yaml`) supporting `extends:` inheritance
/// and partial `variants:` overrides. `schemas/profile.schema.json` is derived directly from this type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawProfile {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// ISO-8601 date (`"YYYY-MM-DD"`) when guidelines were last verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widths_mm: Option<RawWidthsMm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fonts: Option<RawFontsSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<RawLinesSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster: Option<RawRasterSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<RawColorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<RawFormatsSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<RuleToggle>>,
    /// Source of each value (journal, summary or tool default) and whether it is only a
    /// recommendation. Shown in findings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub value_notes: BTreeMap<ProfileValue, ValueNote>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variants: BTreeMap<String, RawProfileOverrides>,
}

impl RawProfile {
    /// Parses a single YAML document into a [`RawProfile`] using pure-Rust `serde-saphyr`.
    pub fn from_yaml_str(yaml: &str, source_name: &str) -> Result<Self, ProfileError> {
        serde_saphyr::from_str(yaml).map_err(|err| ProfileError::YamlParse {
            source_name: source_name.to_owned(),
            message: err.to_string(),
        })
    }

    fn as_overrides(&self) -> RawProfileOverrides {
        RawProfileOverrides {
            widths_mm: self.widths_mm.clone(),
            max_height_mm: self.max_height_mm,
            fonts: self.fonts.clone(),
            lines: self.lines.clone(),
            raster: self.raster.clone(),
            color: self.color.clone(),
            formats: self.formats.clone(),
            rules: self.rules.clone(),
            value_notes: self.value_notes.clone(),
        }
    }
}

/// Requested figure column layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColumnSpec {
    #[default]
    Single,
    OneAndHalf,
    Double,
    Auto,
}

/// Validated, fully resolved column widths in [`ArtboardMm`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedWidths {
    pub single: ArtboardMm,
    pub one_and_half: Option<ArtboardMm>,
    pub double: ArtboardMm,
    /// Any width from `single` to `double` is acceptable (see [`RawWidthsMm`]).
    #[serde(default)]
    pub any_width_in_range: bool,
    /// A width below the target column is acceptable (see [`RawWidthsMm`]).
    #[serde(default)]
    pub allow_narrower: bool,
}

impl ResolvedWidths {
    /// Returns target width for `column` (for `Auto`, picks the closest defined column width to `actual_mm`).
    pub fn target_for(&self, column: ColumnSpec, actual_mm: ArtboardMm) -> Option<ArtboardMm> {
        match column {
            ColumnSpec::Single => Some(self.single),
            ColumnSpec::OneAndHalf => self.one_and_half,
            ColumnSpec::Double => Some(self.double),
            // A journal that accepts a range has no column to snap to: a width inside the
            // range is its own target, one outside it is pulled to the nearer end.
            ColumnSpec::Auto if self.any_width_in_range => Some(ArtboardMm::new(
                actual_mm
                    .value()
                    .clamp(self.single.value(), self.double.value()),
            )),
            ColumnSpec::Auto => {
                let mut candidates = vec![self.single, self.double];
                if let Some(mid) = self.one_and_half {
                    candidates.push(mid);
                }
                candidates.into_iter().min_by(|a, b| {
                    (*a - actual_mm)
                        .abs()
                        .partial_cmp(&(*b - actual_mm).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedPanelLabelSpec {
    pub size_pt: EffectivePt,
    pub weight: PanelLabelWeight,
    pub case: PanelLabelCase,
    /// Example pattern `"a"`, `"A"`, `"(a)"`, `"a)"`.
    pub style: String,
    /// Required slant, when the journal states one.
    #[serde(default)]
    pub italic: Option<bool>,
}

impl ResolvedPanelLabelSpec {
    /// Formats 0-based panel index `idx` (`0 -> "a"` / `"A"` / `"(a)"`).
    pub fn format_index(&self, idx: usize) -> String {
        let offset = (idx % 26) as u8;
        let ch = match self.case {
            PanelLabelCase::Lower => (b'a' + offset) as char,
            PanelLabelCase::Upper => (b'A' + offset) as char,
        };
        if self.style.starts_with('(') && self.style.ends_with(')') {
            format!("({ch})")
        } else if self.style.ends_with(')') {
            format!("{ch})")
        } else if self.style.ends_with('.') {
            format!("{ch}.")
        } else {
            ch.to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedFontsSpec {
    pub allowed: Vec<String>,
    pub min_size_pt: EffectivePt,
    pub max_size_pt: EffectivePt,
    pub panel_label: ResolvedPanelLabelSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedRasterSpec {
    pub photo_min_dpi: Ppi,
    pub line_art_min_dpi: Ppi,
    pub combination_min_dpi: Ppi,
    pub min_effects_dpi: Ppi,
    #[serde(default)]
    pub max_dpi: Option<Ppi>,
}

impl ResolvedRasterSpec {
    #[inline]
    pub const fn min_dpi_for(&self, category: RasterDpiCategory) -> Ppi {
        match category {
            RasterDpiCategory::Photo => self.photo_min_dpi,
            RasterDpiCategory::Combination => self.combination_min_dpi,
            RasterDpiCategory::LineArt => self.line_art_min_dpi,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedColorSpec {
    pub mode: ProfileColorMode,
    pub allow_cmyk: bool,
    pub min_cvd_delta_e: f64,
    #[serde(default)]
    pub gray_fills: Option<GrayFillLimits>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedFormatsSpec {
    pub preferred: Vec<String>,
    pub raster: Vec<String>,
    pub max_file_size_mb: f64,
    #[serde(default)]
    pub refused: Vec<String>,
}

impl ResolvedFormatsSpec {
    #[inline]
    pub fn max_file_size_bytes(&self) -> u64 {
        (self.max_file_size_mb * 1_048_576.0).round() as u64
    }
}

/// Immutable, domain-validated stage-2 journal specification produced after resolving
/// `extends` inheritance and active `variant` overrides (`main`, `extended_data`, `graphical_abstract`, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedProfile {
    pub id: String,
    pub name: String,
    pub active_variant: String,
    pub available_variants: Vec<String>,
    pub source_url: String,
    pub last_verified: String,
    pub widths_mm: ResolvedWidths,
    pub max_height_mm: ArtboardMm,
    pub fonts: ResolvedFontsSpec,
    pub min_line_width_pt: EffectivePt,
    #[serde(default)]
    pub max_line_width_pt: Option<EffectivePt>,
    pub raster: ResolvedRasterSpec,
    pub color: ResolvedColorSpec,
    pub formats: ResolvedFormatsSpec,
    pub rules: HashSet<RuleToggle>,
    #[serde(default)]
    pub value_notes: BTreeMap<ProfileValue, ValueNote>,
}

impl ResolvedProfile {
    #[inline]
    pub fn has_rule(&self, rule: RuleToggle) -> bool {
        self.rules.contains(&rule)
    }

    /// Computes elapsed days between `self.last_verified` (`"YYYY-MM-DD"`) and `reference_iso_date` (`"YYYY-MM-DD"`).
    pub fn age_in_days(&self, reference_iso_date: &str) -> Option<i64> {
        let verified = parse_iso_ymd(&self.last_verified)?;
        let today = parse_iso_ymd(reference_iso_date)?;
        Some(civil_days_from_epoch(today) - civil_days_from_epoch(verified))
    }

    /// Returns a staleness warning message if `last_verified` is older than 365 days relative to `reference_iso_date`.
    pub fn staleness_warning(&self, reference_iso_date: &str) -> Option<String> {
        // A profile nobody has checked against the publisher is worse than a stale one: say so
        // on every run, so a "pass" is not read as the journal's verdict.
        if parse_iso_ymd(&self.last_verified).is_none() {
            return Some(format!(
                "Profile '{}' has not been verified against the publisher's current author guidelines; treat this result as provisional and check the values at {}",
                self.id, self.source_url
            ));
        }
        let days = self.age_in_days(reference_iso_date)?;
        if days > PROFILE_STALENESS_DAYS {
            Some(format!(
                "Profile '{}' was last verified {} days ago ({}); re-check current author guidelines at {}",
                self.id, days, self.last_verified, self.source_url
            ))
        } else {
            None
        }
    }
}

/// Summary metadata exposed by `figmend://profiles` MCP resource and `get_profile()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub extends: Option<String>,
    pub source_url: Option<String>,
    pub last_verified: Option<String>,
    pub variants: Vec<String>,
    pub staleness_warning: Option<String>,
}

/// Registry holding built-in and custom user journal profiles.
#[derive(Debug, Clone, Default)]
pub struct ProfileCatalog {
    raw_profiles: BTreeMap<String, RawProfile>,
}

impl ProfileCatalog {
    /// Creates a catalog pre-populated with all 8 built-in journal profiles.
    pub fn builtin() -> Result<Self, ProfileError> {
        let mut catalog = Self::default();
        for (name, yaml) in BUILTIN_PROFILES {
            let raw = RawProfile::from_yaml_str(yaml, name)?;
            catalog.insert_raw(raw);
        }
        Ok(catalog)
    }

    /// Loads all `*.yaml` / `*.yml` files from `dir` on top of an empty or existing catalog.
    pub fn from_directory(dir: &Path) -> Result<Self, ProfileError> {
        let mut catalog = Self::default();
        catalog.load_directory(dir)?;
        Ok(catalog)
    }

    pub fn load_directory(&mut self, dir: &Path) -> Result<usize, ProfileError> {
        let entries = fs::read_dir(dir).map_err(|source| ProfileError::Io {
            path: dir.display().to_string(),
            source,
        })?;
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| ProfileError::Io {
                path: dir.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
                })
            {
                paths.push(path);
            }
        }
        paths.sort();
        for path in &paths {
            self.load_file(path)?;
        }
        Ok(paths.len())
    }

    pub fn load_file(&mut self, path: &Path) -> Result<String, ProfileError> {
        let content = fs::read_to_string(path).map_err(|source| ProfileError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let raw = RawProfile::from_yaml_str(&content, &path.display().to_string())?;
        let id = raw.id.clone();
        self.insert_raw(raw);
        Ok(id)
    }

    pub fn insert_raw(&mut self, raw: RawProfile) {
        self.raw_profiles.insert(raw.id.clone(), raw);
    }

    pub fn get_raw(&self, id: &str) -> Option<&RawProfile> {
        self.raw_profiles.get(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.raw_profiles.keys().map(String::as_str)
    }

    pub fn summaries(&self, reference_iso_date: &str) -> Vec<ProfileSummary> {
        self.raw_profiles
            .values()
            .map(|raw| {
                let mut variants = vec!["main".to_owned()];
                variants.extend(raw.variants.keys().cloned());
                let staleness_warning = self
                    .resolve(&raw.id, None)
                    .ok()
                    .and_then(|r| r.staleness_warning(reference_iso_date));
                ProfileSummary {
                    id: raw.id.clone(),
                    name: raw.name.clone(),
                    extends: raw.extends.clone(),
                    source_url: raw.source_url.clone(),
                    last_verified: raw.last_verified.clone(),
                    variants,
                    staleness_warning,
                }
            })
            .collect()
    }

    /// Resolves `id` (following `extends` with cycle detection) and merges `variant`
    /// (`None` or `Some("main")` resolves the base profile; e.g. `Some("extended_data")` applies overrides).
    pub fn resolve(
        &self,
        id: &str,
        variant: Option<&str>,
    ) -> Result<ResolvedProfile, ProfileError> {
        if !self.raw_profiles.contains_key(id) {
            return Err(ProfileError::UnknownProfile {
                id: id.to_owned(),
                available: self.raw_profiles.keys().cloned().collect(),
            });
        }

        // Collect ancestor chain [root_ancestor, ..., target_child] while detecting cycles
        let mut chain_ids = Vec::new();
        let mut visited = HashMap::<String, usize>::new();
        let mut cursor = Some(id.to_owned());
        while let Some(curr) = cursor.take() {
            if visited.contains_key(&curr) {
                chain_ids.push(curr);
                return Err(ProfileError::InheritanceCycle(chain_ids.join(" -> ")));
            }
            let raw = self
                .raw_profiles
                .get(&curr)
                .ok_or_else(|| ProfileError::UnknownProfile {
                    id: curr.clone(),
                    available: self.raw_profiles.keys().cloned().collect(),
                })?;
            visited.insert(curr.clone(), chain_ids.len());
            chain_ids.push(curr);
            cursor = raw.extends.clone();
        }
        chain_ids.reverse();

        let mut acc = RawProfileOverrides::default();
        let mut merged_variants: BTreeMap<String, RawProfileOverrides> = BTreeMap::new();
        let mut source_url = None;
        let mut last_verified = None;

        for anc_id in &chain_ids {
            let raw = &self.raw_profiles[anc_id];
            merge_overrides(&mut acc, &raw.as_overrides());
            if raw.source_url.is_some() {
                source_url.clone_from(&raw.source_url);
            }
            if raw.last_verified.is_some() {
                last_verified.clone_from(&raw.last_verified);
            }
            for (v_name, v_override) in &raw.variants {
                merged_variants
                    .entry(v_name.clone())
                    .and_modify(|existing| merge_overrides(existing, v_override))
                    .or_insert_with(|| v_override.clone());
            }
        }

        let active_variant = variant.unwrap_or("main").trim();
        if !active_variant.is_empty() && active_variant != "main" {
            let v_override = merged_variants.get(active_variant).ok_or_else(|| {
                ProfileError::UnknownVariant {
                    profile_id: id.to_owned(),
                    variant: active_variant.to_owned(),
                    available: std::iter::once("main".to_owned())
                        .chain(merged_variants.keys().cloned())
                        .collect(),
                }
            })?;
            merge_overrides(&mut acc, v_override);
        }

        let leaf = &self.raw_profiles[id];
        let mut available_variants = vec!["main".to_owned()];
        available_variants.extend(merged_variants.keys().cloned());

        finalize_resolved_profile(
            leaf,
            if active_variant.is_empty() {
                "main"
            } else {
                active_variant
            },
            available_variants,
            source_url,
            last_verified,
            acc,
        )
    }
}

/// Generates the canonical formatted JSON Schema string for [`RawProfile`] (`schemas/profile.schema.json`).
pub fn generate_profile_json_schema() -> String {
    let root = schema_for!(RawProfile);
    let mut json =
        serde_json::to_string_pretty(&root).expect("RawProfile JSON Schema serialization succeeds");
    json.push('\n');
    json
}

fn merge_overrides(dst: &mut RawProfileOverrides, src: &RawProfileOverrides) {
    if let Some(sw) = &src.widths_mm {
        let dw = dst.widths_mm.get_or_insert_with(RawWidthsMm::default);
        if sw.single.is_some() {
            dw.single = sw.single;
        }
        if sw.any_width_in_range.is_some() {
            dw.any_width_in_range = sw.any_width_in_range;
        }
        if sw.allow_narrower.is_some() {
            dw.allow_narrower = sw.allow_narrower;
        }
        if sw.one_and_half.is_some() {
            dw.one_and_half = sw.one_and_half;
        }
        if sw.double.is_some() {
            dw.double = sw.double;
        }
    }
    if src.max_height_mm.is_some() {
        dst.max_height_mm = src.max_height_mm;
    }
    if let Some(sf) = &src.fonts {
        let df = dst.fonts.get_or_insert_with(RawFontsSpec::default);
        if sf.allowed.is_some() {
            df.allowed.clone_from(&sf.allowed);
        }
        if let Some(ss) = &sf.size_pt {
            let ds = df.size_pt.get_or_insert_with(RawFontSizeRange::default);
            if ss.min.is_some() {
                ds.min = ss.min;
            }
            if ss.max.is_some() {
                ds.max = ss.max;
            }
        }
        if let Some(sp) = &sf.panel_label {
            let dp = df
                .panel_label
                .get_or_insert_with(RawPanelLabelSpec::default);
            if sp.size_pt.is_some() {
                dp.size_pt = sp.size_pt;
            }
            if sp.weight.is_some() {
                dp.weight = sp.weight;
            }
            if sp.case.is_some() {
                dp.case = sp.case;
            }
            if sp.style.is_some() {
                dp.style.clone_from(&sp.style);
            }
            if sp.italic.is_some() {
                dp.italic = sp.italic;
            }
        }
    }
    if let Some(sl) = &src.lines {
        let dl = dst.lines.get_or_insert_with(RawLinesSpec::default);
        if sl.min_width_pt.is_some() {
            dl.min_width_pt = sl.min_width_pt;
        }
        if sl.max_width_pt.is_some() {
            dl.max_width_pt = sl.max_width_pt;
        }
    }
    if let Some(sr) = &src.raster {
        let dr = dst.raster.get_or_insert_with(RawRasterSpec::default);
        if let Some(smd) = &sr.min_dpi {
            let dmd = dr.min_dpi.get_or_insert_with(RawMinDpiSpec::default);
            if smd.photo.is_some() {
                dmd.photo = smd.photo;
            }
            if smd.line_art.is_some() {
                dmd.line_art = smd.line_art;
            }
            if smd.combination.is_some() {
                dmd.combination = smd.combination;
            }
        }
        if sr.min_effects_dpi.is_some() {
            dr.min_effects_dpi = sr.min_effects_dpi;
        }
        if sr.max_dpi.is_some() {
            dr.max_dpi = sr.max_dpi;
        }
    }
    if let Some(sc) = &src.color {
        let dc = dst.color.get_or_insert_with(RawColorSpec::default);
        if sc.mode.is_some() {
            dc.mode = sc.mode;
        }
        if sc.allow_cmyk.is_some() {
            dc.allow_cmyk = sc.allow_cmyk;
        }
        if sc.min_cvd_delta_e.is_some() {
            dc.min_cvd_delta_e = sc.min_cvd_delta_e;
        }
        if sc.gray_fills.is_some() {
            dc.gray_fills = sc.gray_fills;
        }
    }
    if let Some(sfm) = &src.formats {
        let dfm = dst.formats.get_or_insert_with(RawFormatsSpec::default);
        if sfm.preferred.is_some() {
            dfm.preferred.clone_from(&sfm.preferred);
        }
        if sfm.raster.is_some() {
            dfm.raster.clone_from(&sfm.raster);
        }
        if sfm.max_file_size_mb.is_some() {
            dfm.max_file_size_mb = sfm.max_file_size_mb;
        }
        if sfm.refused.is_some() {
            dfm.refused.clone_from(&sfm.refused);
        }
    }
    if src.rules.is_some() {
        dst.rules.clone_from(&src.rules);
    }
    dst.value_notes
        .extend(src.value_notes.iter().map(|(k, v)| (*k, *v)));
}

fn finalize_resolved_profile(
    leaf: &RawProfile,
    active_variant: &str,
    available_variants: Vec<String>,
    source_url: Option<String>,
    last_verified: Option<String>,
    acc: RawProfileOverrides,
) -> Result<ResolvedProfile, ProfileError> {
    let pid = &leaf.id;
    let req = |field: &'static str| ProfileError::MissingRequiredField {
        profile_id: pid.clone(),
        field,
    };

    let widths = acc.widths_mm.ok_or_else(|| req("widths_mm"))?;
    let single_mm = widths.single.ok_or_else(|| req("widths_mm.single"))?;
    let double_mm = widths.double.ok_or_else(|| req("widths_mm.double"))?;
    let max_height_mm = acc.max_height_mm.ok_or_else(|| req("max_height_mm"))?;

    if single_mm <= 0.0 || double_mm <= 0.0 || max_height_mm <= 0.0 {
        return Err(ProfileError::InvalidInvariant {
            profile_id: pid.clone(),
            reason: "widths_mm and max_height_mm must be strictly positive".to_owned(),
        });
    }
    if single_mm > double_mm {
        return Err(ProfileError::InvalidInvariant {
            profile_id: pid.clone(),
            reason: format!("widths_mm.single ({single_mm}) > widths_mm.double ({double_mm})"),
        });
    }

    let fonts = acc.fonts.ok_or_else(|| req("fonts"))?;
    let allowed = fonts.allowed.ok_or_else(|| req("fonts.allowed"))?;
    if allowed.is_empty() {
        return Err(ProfileError::InvalidInvariant {
            profile_id: pid.clone(),
            reason: "fonts.allowed must list at least one font family".to_owned(),
        });
    }
    let size_pt = fonts.size_pt.ok_or_else(|| req("fonts.size_pt"))?;
    let min_pt = size_pt.min.ok_or_else(|| req("fonts.size_pt.min"))?;
    let max_pt = size_pt.max.ok_or_else(|| req("fonts.size_pt.max"))?;
    if min_pt <= 0.0 || min_pt > max_pt {
        return Err(ProfileError::InvalidInvariant {
            profile_id: pid.clone(),
            reason: format!("fonts.size_pt invariant violated: min ({min_pt}) > max ({max_pt})"),
        });
    }

    let pl = fonts.panel_label.ok_or_else(|| req("fonts.panel_label"))?;
    let pl_size = pl.size_pt.ok_or_else(|| req("fonts.panel_label.size_pt"))?;
    let pl_weight = pl.weight.ok_or_else(|| req("fonts.panel_label.weight"))?;
    let pl_case = pl.case.ok_or_else(|| req("fonts.panel_label.case"))?;
    let pl_style = pl.style.ok_or_else(|| req("fonts.panel_label.style"))?;

    let lines = acc.lines.ok_or_else(|| req("lines"))?;
    let min_line_width = lines
        .min_width_pt
        .ok_or_else(|| req("lines.min_width_pt"))?;
    if min_line_width <= 0.0 {
        return Err(ProfileError::InvalidInvariant {
            profile_id: pid.clone(),
            reason: "lines.min_width_pt must be strictly positive".to_owned(),
        });
    }
    if lines.max_width_pt.is_some_and(|max| max < min_line_width) {
        return Err(ProfileError::InvalidInvariant {
            profile_id: pid.clone(),
            reason: "lines.max_width_pt is below lines.min_width_pt".to_owned(),
        });
    }

    let raster = acc.raster.ok_or_else(|| req("raster"))?;
    let min_dpi = raster.min_dpi.ok_or_else(|| req("raster.min_dpi"))?;
    let photo_dpi = min_dpi.photo.ok_or_else(|| req("raster.min_dpi.photo"))?;
    let line_art_dpi = min_dpi
        .line_art
        .ok_or_else(|| req("raster.min_dpi.line_art"))?;
    let combo_dpi = min_dpi
        .combination
        .ok_or_else(|| req("raster.min_dpi.combination"))?;
    let min_effects_dpi = raster
        .min_effects_dpi
        .ok_or_else(|| req("raster.min_effects_dpi"))?;

    let color = acc.color.ok_or_else(|| req("color"))?;
    let color_mode = color.mode.ok_or_else(|| req("color.mode"))?;
    let allow_cmyk = color
        .allow_cmyk
        .unwrap_or(color_mode == ProfileColorMode::CMYK);
    let min_cvd_delta_e = color
        .min_cvd_delta_e
        .ok_or_else(|| req("color.min_cvd_delta_e"))?;

    let formats = acc.formats.ok_or_else(|| req("formats"))?;
    let preferred = formats.preferred.ok_or_else(|| req("formats.preferred"))?;
    let raster_fmts = formats.raster.unwrap_or_default();
    let max_file_size_mb = formats
        .max_file_size_mb
        .ok_or_else(|| req("formats.max_file_size_mb"))?;

    let rules_set: HashSet<RuleToggle> = acc.rules.unwrap_or_default().into_iter().collect();

    Ok(ResolvedProfile {
        id: leaf.id.clone(),
        name: leaf.name.clone(),
        active_variant: active_variant.to_owned(),
        available_variants,
        source_url: source_url.ok_or_else(|| req("source_url"))?,
        last_verified: last_verified.ok_or_else(|| req("last_verified"))?,
        widths_mm: ResolvedWidths {
            single: ArtboardMm::new(single_mm),
            one_and_half: widths.one_and_half.map(ArtboardMm::new),
            any_width_in_range: widths.any_width_in_range.unwrap_or(false),
            allow_narrower: widths.allow_narrower.unwrap_or(false),
            double: ArtboardMm::new(double_mm),
        },
        max_height_mm: ArtboardMm::new(max_height_mm),
        fonts: ResolvedFontsSpec {
            allowed,
            min_size_pt: EffectivePt::new(min_pt),
            max_size_pt: EffectivePt::new(max_pt),
            panel_label: ResolvedPanelLabelSpec {
                size_pt: EffectivePt::new(pl_size),
                weight: pl_weight,
                case: pl_case,
                style: pl_style,
                italic: pl.italic,
            },
        },
        min_line_width_pt: EffectivePt::new(min_line_width),
        max_line_width_pt: lines.max_width_pt.map(EffectivePt::new),
        raster: ResolvedRasterSpec {
            photo_min_dpi: Ppi::new(photo_dpi),
            line_art_min_dpi: Ppi::new(line_art_dpi),
            combination_min_dpi: Ppi::new(combo_dpi),
            min_effects_dpi: Ppi::new(min_effects_dpi),
            max_dpi: raster.max_dpi.map(Ppi::new),
        },
        color: ResolvedColorSpec {
            mode: color_mode,
            allow_cmyk,
            min_cvd_delta_e,
            gray_fills: color.gray_fills,
        },
        formats: ResolvedFormatsSpec {
            preferred,
            raster: raster_fmts,
            max_file_size_mb,
            refused: formats.refused.unwrap_or_default(),
        },
        rules: rules_set,
        value_notes: acc.value_notes,
    })
}

fn parse_iso_ymd(s: &str) -> Option<(i32, u32, u32)> {
    let mut parts = s.trim().split('-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

/// Howard Hinnant's exact civil-from-days inverse (days since 1970-01-01).
fn civil_days_from_epoch((y, m, d): (i32, u32, u32)) -> i64 {
    let yr = i64::from(y) - if m <= 2 { 1 } else { 0 };
    let era = if yr >= 0 { yr } else { yr - 399 } / 400;
    let yoe = (yr - era * 400) as u64;
    let mp = u64::from(m);
    let doy = (153 * (if mp > 2 { mp - 3 } else { mp + 9 }) + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}
