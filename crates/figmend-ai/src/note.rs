use std::collections::BTreeMap;

use figmend_model::{PanelProvenance, RasterClass, TextRole};
use serde::{Deserialize, Serialize};

/// Versioned `item.note` marker suffix shared between Rust and `bridge.jsx`.
pub const NOTE_MARKER: &str = "__FIGMEND_V1__:";

/// Structured metadata stored inside Illustrator's `item.note` envelope
/// (`<existing user note>\n__FIGMEND_V1__:{...}`).
///
/// Accepts both the canonical nested `panel_source` / `recorded_fixes` schema of
/// [`figmend_model::NotePayload`] and flat `source_file` / `script` / `applied_fixes` keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePayload {
    /// Stable FigMend page-item identifier (e.g. `"fm_1"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Canonical nested panel provenance matching `figmend_model::NotePayload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_source: Option<PanelProvenance>,
    /// Flat fallback plot PDF/SVG/EPS path placed into this panel slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
    /// Flat fallback plotting script that generated the panel (e.g. `"scripts/plot_fig2b.py"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Whether this item is an Illustrator-added annotation (stars, brackets, arrows)
    /// that must be preserved and transferred on `replace_panel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_annotation: Option<bool>,
    /// User-confirmed raster classification (`"data_image"`, `"plot_as_image"`, `"line_art"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_raster_class: Option<String>,
    /// Explicit text role override (`"panel_label"`, `"axis_title"`, `"tick_label"`, `"legend"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_role_override: Option<String>,
    /// Canonical recorded Option B normalization operations matching `figmend_model::NotePayload`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded_fixes: Vec<String>,
    /// Legacy alias for recorded Option B normalization operations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_fixes: Vec<String>,
    /// Forward-compatible unknown keys preserved across round-trips.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl NotePayload {
    /// Converts this bridge note envelope into a [`figmend_model::NotePayload`], resolving
    /// either nested `panel_source` or flat `source_file`/`script` fields seamlessly.
    #[must_use]
    pub fn to_model_note_payload(
        &self,
        fallback_id: Option<&str>,
    ) -> Option<figmend_model::NotePayload> {
        let resolved_id = self
            .id
            .as_deref()
            .or(fallback_id)
            .filter(|s| !s.is_empty())?
            .to_owned();

        let panel_source = self.panel_source.clone().or_else(|| {
            if self.source_file.is_some() || self.script.is_some() {
                Some(PanelProvenance {
                    source_file: self.source_file.clone(),
                    script: self.script.clone(),
                    tool_hint: None,
                })
            } else {
                None
            }
        });

        let confirmed_raster_class = self
            .confirmed_raster_class
            .as_deref()
            .and_then(parse_raster_class);

        let text_role_override = self.text_role_override.as_deref().and_then(parse_text_role);

        let recorded_fixes = if !self.recorded_fixes.is_empty() {
            self.recorded_fixes.clone()
        } else {
            self.applied_fixes.clone()
        };

        Some(figmend_model::NotePayload {
            id: resolved_id,
            panel_source,
            is_annotation: self.is_annotation.unwrap_or(false),
            confirmed_raster_class,
            text_role_override,
            recorded_fixes,
        })
    }

    /// Converts a [`figmend_model::NotePayload`] into the wire `NotePayload`.
    #[must_use]
    pub fn from_model_note_payload(model: &figmend_model::NotePayload) -> Self {
        let confirmed_raster_class = model
            .confirmed_raster_class
            .and_then(|c| serde_json::to_value(c).ok())
            .and_then(|v| v.as_str().map(str::to_owned));
        let text_role_override = model
            .text_role_override
            .and_then(|r| serde_json::to_value(r).ok())
            .and_then(|v| v.as_str().map(str::to_owned));
        let source_file = model
            .panel_source
            .as_ref()
            .and_then(|p| p.source_file.clone());
        let script = model.panel_source.as_ref().and_then(|p| p.script.clone());

        Self {
            id: Some(model.id.clone()),
            panel_source: model.panel_source.clone(),
            source_file,
            script,
            is_annotation: if model.is_annotation {
                Some(true)
            } else {
                None
            },
            confirmed_raster_class,
            text_role_override,
            recorded_fixes: model.recorded_fixes.clone(),
            applied_fixes: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

fn parse_raster_class(raw: &str) -> Option<RasterClass> {
    if raw == "plot_image" {
        return Some(RasterClass::PlotAsImage);
    }
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok()
}

fn parse_text_role(raw: &str) -> Option<TextRole> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok()
}

/// Decoded `item.note` split into the preserved user note prefix and optional FigMend payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedNote {
    pub user_note: String,
    pub payload: Option<NotePayload>,
}

/// Parses an Illustrator `item.note` string, preserving any pre-existing user/plugin text
/// before the `\n__FIGMEND_V1__:` (or `\r` / `\r\n`) delimiter.
#[must_use]
pub fn decode_note(raw: &str) -> DecodedNote {
    if raw.is_empty() {
        return DecodedNote {
            user_note: String::new(),
            payload: None,
        };
    }

    let Some(idx) = raw.rfind(NOTE_MARKER) else {
        return DecodedNote {
            user_note: raw.to_owned(),
            payload: None,
        };
    };

    let raw_prefix = &raw[..idx];
    let prefix = if let Some(stripped) = raw_prefix.strip_suffix("\r\n") {
        stripped
    } else if let Some(stripped) = raw_prefix.strip_suffix('\n') {
        stripped
    } else if let Some(stripped) = raw_prefix.strip_suffix('\r') {
        stripped
    } else {
        raw_prefix
    };

    let json_slice = raw[idx + NOTE_MARKER.len()..].trim();
    match serde_json::from_str::<NotePayload>(json_slice) {
        Ok(payload) => DecodedNote {
            user_note: prefix.to_owned(),
            payload: Some(payload),
        },
        Err(_) => DecodedNote {
            user_note: raw.to_owned(),
            payload: None,
        },
    }
}

/// Encodes a user note prefix and `NotePayload` into the canonical `\n__FIGMEND_V1__:{...}` format.
pub fn encode_note(user_note: &str, payload: &NotePayload) -> Result<String, serde_json::Error> {
    let json = serde_json::to_string(payload)?;
    Ok(format!("{user_note}\n{NOTE_MARKER}{json}"))
}

/// Merges non-`None` fields from `updates` into an existing `item.note` without losing
/// pre-existing user note text or existing panel provenance.
pub fn merge_note_str(raw: &str, updates: NotePayload) -> Result<String, serde_json::Error> {
    let decoded = decode_note(raw);
    let mut base = decoded.payload.unwrap_or_default();

    if updates.id.is_some() {
        base.id = updates.id;
    }
    if updates.panel_source.is_some() {
        base.panel_source = updates.panel_source;
    }
    if updates.source_file.is_some() {
        base.source_file = updates.source_file;
    }
    if updates.script.is_some() {
        base.script = updates.script;
    }
    if updates.is_annotation.is_some() {
        base.is_annotation = updates.is_annotation;
    }
    if updates.confirmed_raster_class.is_some() {
        base.confirmed_raster_class = updates.confirmed_raster_class;
    }
    if updates.text_role_override.is_some() {
        base.text_role_override = updates.text_role_override;
    }
    if !updates.recorded_fixes.is_empty() {
        base.recorded_fixes = updates.recorded_fixes;
    }
    if !updates.applied_fixes.is_empty() {
        base.applied_fixes = updates.applied_fixes;
    }
    for (k, v) in updates.extra {
        base.extra.insert(k, v);
    }

    encode_note(&decoded.user_note, &base)
}
