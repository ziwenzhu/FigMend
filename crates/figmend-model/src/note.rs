use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{RasterClass, TextRole};

/// Canonical newline-prefixed marker appended to Illustrator `item.note` strings.
pub const FIGMEND_NOTE_MARKER: &str = "\n__FIGMEND_V1__:";

/// Marker token without leading newline (for matching `\r__FIGMEND_V1__:` or bare prefixes).
pub const FIGMEND_NOTE_BARE_PREFIX: &str = "__FIGMEND_V1__:";

/// Provenance linking an embedded plot panel back to its external plot export and script
/// so closed-loop Option A (`panel_inspect` -> `.mplstyle` -> re-run script -> `replace_panel`)
/// works even after Illustrator embeds the artwork.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct PanelProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_hint: Option<String>,
}

#[inline]
const fn is_false(b: &bool) -> bool {
    !*b
}

/// Structured metadata envelope stored inside `item.note` after `\n__FIGMEND_V1__:`.
///
/// Keeping ID, panel provenance, annotation flag, confirmed raster class, and role overrides
/// inside one versioned JSON payload ensures re-tagging items never overwrites provenance
/// or user-authored notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotePayload {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_source: Option<PanelProvenance>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_annotation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_raster_class: Option<RasterClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_role_override: Option<TextRole>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded_fixes: Vec<String>,
}

/// Result of splitting a raw `item.note` string into preserved user text and optional [`NotePayload`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNote {
    pub user_note: String,
    pub payload: Option<NotePayload>,
}

#[derive(Debug, Error)]
pub enum NoteParseError {
    #[error("malformed __FIGMEND_V1__ JSON payload in item.note: {0}")]
    InvalidJson(#[from] serde_json::Error),
}

impl NotePayload {
    /// Creates a minimal [`NotePayload`] carrying only a FigMend item `id`.
    #[inline]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            panel_source: None,
            is_annotation: false,
            confirmed_raster_class: None,
            text_role_override: None,
            recorded_fixes: Vec::new(),
        }
    }

    /// Merges non-empty metadata fields from an earlier [`NotePayload`] into `self` whenever
    /// `self`'s optional fields are unset, preventing ID refreshes from wiping panel provenance.
    pub fn merge_preserving_provenance(&mut self, previous: &Self) {
        if self.panel_source.is_none() {
            self.panel_source.clone_from(&previous.panel_source);
        }
        if !self.is_annotation && previous.is_annotation {
            self.is_annotation = true;
        }
        if self.confirmed_raster_class.is_none() {
            self.confirmed_raster_class = previous.confirmed_raster_class;
        }
        if self.text_role_override.is_none() {
            self.text_role_override = previous.text_role_override;
        }
        if self.recorded_fixes.is_empty() && !previous.recorded_fixes.is_empty() {
            self.recorded_fixes.clone_from(&previous.recorded_fixes);
        }
    }

    /// Parses `raw_note`, separating any pre-existing user note prefix from the trailing
    /// `\n__FIGMEND_V1__:{...}` (or ExtendScript `\r`/`\r\n`/bare `__FIGMEND_V1__:{...}`) suffix.
    pub fn parse_note(raw_note: &str) -> Result<ParsedNote, NoteParseError> {
        let Some((user_prefix, json_slice)) = split_note_envelope(raw_note) else {
            return Ok(ParsedNote {
                user_note: raw_note.to_owned(),
                payload: None,
            });
        };
        let payload: Self = serde_json::from_str(json_slice.trim())?;
        Ok(ParsedNote {
            user_note: user_prefix.to_owned(),
            payload: Some(payload),
        })
    }

    /// Best-effort extraction returning `(user_note, Option<NotePayload>)` without failing if a third-party
    /// edit corrupted the JSON suffix (preserving the prefix in `user_note`).
    pub fn extract_from_note(raw_note: &str) -> (String, Option<Self>) {
        match Self::parse_note(raw_note) {
            Ok(parsed) => (parsed.user_note, parsed.payload),
            Err(_) => {
                let prefix = split_note_envelope(raw_note)
                    .map_or(raw_note, |(u, _)| u)
                    .to_owned();
                (prefix, None)
            }
        }
    }

    /// Serializes `self` into `existing_raw_note` using `\n__FIGMEND_V1__:<json>`, preserving
    /// any pre-existing user note text verbatim and replacing any prior `__FIGMEND_V1__:` suffix.
    pub fn write_into_note(&self, existing_raw_note: &str) -> String {
        let user_prefix = Self::strip_from_note(existing_raw_note);
        let json = serde_json::to_string(self).expect("NotePayload serialization is infallible");
        let mut out =
            String::with_capacity(user_prefix.len() + FIGMEND_NOTE_MARKER.len() + json.len());
        out.push_str(&user_prefix);
        out.push_str(FIGMEND_NOTE_MARKER);
        out.push_str(&json);
        out
    }

    /// Removes any `__FIGMEND_V1__:` suffix from `raw_note`, returning the untouched user note text.
    pub fn strip_from_note(raw_note: &str) -> String {
        match split_note_envelope(raw_note) {
            Some((user_prefix, _)) => user_prefix.to_owned(),
            None => raw_note.to_owned(),
        }
    }
}

/// Finds the last valid `__FIGMEND_V1__:` boundary (either at byte 0 or immediately preceded by
/// `\r\n`, `\n`, or `\r`) and returns `(user_note_prefix, json_tail)`.
fn split_note_envelope(raw: &str) -> Option<(&str, &str)> {
    let idx = raw.rfind(FIGMEND_NOTE_BARE_PREFIX)?;
    let json_tail = &raw[idx + FIGMEND_NOTE_BARE_PREFIX.len()..];
    if idx == 0 {
        return Some(("", json_tail));
    }
    let before = &raw[..idx];
    if let Some(stripped) = before.strip_suffix("\r\n") {
        Some((stripped, json_tail))
    } else if let Some(stripped) = before.strip_suffix('\n') {
        Some((stripped, json_tail))
    } else if let Some(stripped) = before.strip_suffix('\r') {
        Some((stripped, json_tail))
    } else {
        None
    }
}
