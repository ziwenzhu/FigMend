use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{ColorMode, ModelSource, RasterClass, RasterItem};
use crate::units::Ppi;

/// Export-time operation recorded for a raster image in `provenance.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RasterAction {
    PreservedRawPixels,
    ResampledAtExport {
        target_dpi: Ppi,
    },
    ColorConvertedAtExport {
        target_mode: ColorMode,
    },
    TracedFromRaster {
        engine: String,
        preset: String,
        note: String,
    },
}

/// Cryptographic integrity record for a single placed/embedded raster image in `provenance.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RasterProvenanceEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artboard_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    pub class: RasterClass,
    pub width_px: u32,
    pub height_px: u32,
    pub initial_blake3_hex: String,
    /// Pixel hash of this image as found in the exported file. Empty when the export was not
    /// inspected (raster outputs, Illustrator exports) or the image was not found in it.
    pub export_blake3_hex: String,
    /// True only when the exported file was inspected and the same pixel hash was found in it.
    pub raw_pixels_unmodified: bool,
    /// Whether the exported file was actually inspected for this image. When false,
    /// `raw_pixels_unmodified` is not a claim either way.
    #[serde(default)]
    pub export_verified: bool,
    pub effective_ppi: Ppi,
    #[serde(default)]
    pub actions: Vec<RasterAction>,
}

impl RasterProvenanceEntry {
    /// Records the source-side facts for a raster. Nothing about the export is claimed until
    /// [`Self::record_export_hash`] is called with a hash read back from the exported file.
    pub fn from_source_raster(item: &RasterItem) -> Self {
        Self {
            item_id: item.id.clone(),
            artboard_index: item.placement.artboard_index(),
            panel_id: item.panel_id.clone(),
            class: item.class,
            width_px: item.width_px,
            height_px: item.height_px,
            initial_blake3_hex: item.blake3_hex.clone(),
            export_blake3_hex: String::new(),
            raw_pixels_unmodified: false,
            export_verified: false,
            effective_ppi: item.effective_ppi,
            actions: Vec::new(),
        }
    }

    /// Records the pixel hash read back from the exported file (`None` when the image is no
    /// longer present in it).
    pub fn record_export_hash(&mut self, export_hash: Option<&str>) {
        self.export_verified = true;
        self.export_blake3_hex = export_hash.unwrap_or_default().to_owned();
        self.raw_pixels_unmodified = export_hash == Some(self.initial_blake3_hex.as_str());
        if self.raw_pixels_unmodified {
            self.actions.push(RasterAction::PreservedRawPixels);
        }
    }
}

/// Builds provenance entries for `source` rasters.
///
/// `exported_pixel_hashes` are the pixel hashes read back from the exported vector file, or
/// `None` when the export could not be inspected (page rasterized to TIFF/PNG/JPEG, or written
/// by Illustrator). Images are matched by hash, not by position, so reordering does not produce
/// a false mismatch and a missing image is reported as missing.
pub fn build_raster_provenance(
    source: &[RasterItem],
    exported_pixel_hashes: Option<&[String]>,
    extra_actions: &[RasterAction],
) -> Vec<RasterProvenanceEntry> {
    let mut remaining: Vec<&str> = exported_pixel_hashes
        .map(|hashes| hashes.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let mut entries: Vec<RasterProvenanceEntry> = source
        .iter()
        .map(RasterProvenanceEntry::from_source_raster)
        .collect();

    if exported_pixel_hashes.is_some() {
        // Pass 1: exact matches.
        for entry in &mut entries {
            if let Some(pos) = remaining
                .iter()
                .position(|h| *h == entry.initial_blake3_hex)
            {
                remaining.swap_remove(pos);
                let same = entry.initial_blake3_hex.clone();
                entry.record_export_hash(Some(&same));
            }
        }
        // Pass 2: whatever is left over was changed or dropped.
        for entry in &mut entries {
            if !entry.export_verified {
                let leftover = remaining.pop();
                entry.record_export_hash(leftover);
            }
        }
    }
    for entry in &mut entries {
        entry.actions.extend(extra_actions.iter().cloned());
    }
    entries
}

/// Counts of how many rasters in a manifest were checked against the exported file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct IntegritySummary {
    pub verified_unmodified: usize,
    pub verified_changed: usize,
    pub not_verified: usize,
}

/// Current UTC time as an RFC 3339 timestamp (`2026-11-23T14:05:09Z`).
pub fn utc_now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    rfc3339_from_unix_seconds(secs)
}

/// Current UTC date (`2026-11-23`).
pub fn utc_today() -> String {
    utc_now_rfc3339()[..10].to_owned()
}

/// Formats seconds since the Unix epoch as RFC 3339 UTC (proleptic Gregorian calendar).
pub fn rfc3339_from_unix_seconds(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant), valid for the whole u64 seconds range we can see.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// Cryptographic provenance report (`provenance.json`) proving research-integrity invariants
/// across compliance fixes and submission exports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProvenanceManifest {
    pub schema_version: u32,
    pub source_file: String,
    pub source_blake3_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_blake3_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub generated_at_utc: String,
    pub backend: ModelSource,
    pub rasters: Vec<RasterProvenanceEntry>,
}

impl ProvenanceManifest {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    /// How many rasters were actually checked against the exported file.
    pub fn integrity_summary(&self) -> IntegritySummary {
        let mut summary = IntegritySummary::default();
        for entry in &self.rasters {
            if !entry.export_verified {
                summary.not_verified += 1;
            } else if entry.raw_pixels_unmodified {
                summary.verified_unmodified += 1;
            } else {
                summary.verified_changed += 1;
            }
        }
        summary
    }

    /// Fails when a protected raster was traced, or when an image that was read back from the
    /// exported file has different pixels and no declared colour conversion explains it.
    ///
    /// Entries that were not read back (`export_verified == false`) are not violations and are
    /// not evidence of integrity either; see [`Self::integrity_summary`].
    pub fn verify_research_integrity(&self) -> Result<(), Vec<String>> {
        let mut violations = Vec::new();
        for (idx, entry) in self.rasters.iter().enumerate() {
            let label = entry.item_id.as_deref().unwrap_or("<unnamed-raster>");
            let is_traced = entry
                .actions
                .iter()
                .any(|a| matches!(a, RasterAction::TracedFromRaster { .. }));

            if matches!(
                entry.class,
                RasterClass::DataImage | RasterClass::Photo | RasterClass::Unknown
            ) && is_traced
            {
                violations.push(format!(
                    "raster #{idx} ({label}) of class {:?} must never be traced",
                    entry.class
                ));
            }

            let color_converted = entry
                .actions
                .iter()
                .any(|a| matches!(a, RasterAction::ColorConvertedAtExport { .. }));
            if !is_traced
                && !color_converted
                && entry.export_verified
                && entry.initial_blake3_hex != entry.export_blake3_hex
            {
                violations.push(if entry.export_blake3_hex.is_empty() {
                    format!("raster #{idx} ({label}) is missing from the exported file")
                } else {
                    format!(
                        "raster #{idx} ({label}) raw pixel blake3 mismatch: {} != {}",
                        entry.initial_blake3_hex, entry.export_blake3_hex
                    )
                });
            }
        }
        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}
