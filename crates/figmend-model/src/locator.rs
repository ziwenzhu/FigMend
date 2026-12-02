use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::geometry::{ArtboardRect, PointMm};
use crate::units::ArtboardMm;

/// Default maximum corner delta (`0.05 mm`) for deterministic cross-engine [`Locator`] matching.
pub const DEFAULT_LOCATOR_MATCH_EPS_MM: f64 = 0.05;

/// Default ambiguity guard radius (`0.20 mm`): if multiple discrete-key candidates fall within
/// this radius, `apply_plan` aborts cleanly with zero mutations.
pub const DEFAULT_LOCATOR_AMBIGUITY_EPS_MM: f64 = 0.20;

/// Kind of figure element targeted by a cross-engine [`Locator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Text,
    Stroke,
    Raster,
    Group,
    Panel,
}

/// Backend-neutral target descriptor used in `.figmend-plan.json` files so fixes planned
/// headlessly in VectorCraft resolve deterministically in Illustrator without pre-existing IDs.
///
/// Never hashes raw floating-point geometry (which rounds differently between `f64` Rust and
/// ES3 ExtendScript): combines exact discrete keys with $\epsilon$-tolerant `geometricBounds`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Locator {
    pub artboard_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artboard_name: Option<String>,
    pub layer_path: Vec<String>,
    pub kind: ObjectKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath_count: Option<usize>,
    /// `blake3` hex digest of `\r\n`/`\r` -> `\n` canonicalized UTF-8 text content (for `ObjectKind::Text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_blake3_hex: Option<String>,
    /// Normalized `geometricBounds` (never `visibleBounds`) in top-left `+Y`-down [`ArtboardMm`].
    pub geometric_bounds: ArtboardRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_anchor: Option<PointMm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_anchor: Option<PointMm>,
}

/// Candidate item evaluated against a [`Locator`] during `apply_plan`.
#[derive(Debug, Clone)]
pub struct LocatorCandidate {
    pub index: usize,
    pub artboard_index: usize,
    pub layer_path: Vec<String>,
    pub kind: ObjectKind,
    pub anchor_count: Option<usize>,
    pub subpath_count: Option<usize>,
    pub text_blake3_hex: Option<String>,
    pub geometric_bounds: ArtboardRect,
}

/// Outcome of resolving a [`Locator`] against a live Illustrator dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocatorResolution {
    Matched(usize),
    NotFound,
    Ambiguous(Vec<usize>),
}

impl Locator {
    /// Resolves `self` against `candidates` using exact discrete keys plus `match_eps_mm`
    /// (`0.05 mm` default) and `ambiguity_eps_mm` (`0.20 mm` default).
    pub fn resolve(
        &self,
        candidates: &[LocatorCandidate],
        match_eps_mm: ArtboardMm,
        ambiguity_eps_mm: ArtboardMm,
    ) -> LocatorResolution {
        let mut within_match = Vec::new();
        let mut within_ambiguity = Vec::new();

        for cand in candidates {
            if !self.discrete_keys_match(cand) {
                continue;
            }
            let delta = self
                .geometric_bounds
                .max_corner_delta(&cand.geometric_bounds);
            if delta <= match_eps_mm {
                within_match.push((cand.index, delta));
            }
            if delta <= ambiguity_eps_mm {
                within_ambiguity.push(cand.index);
            }
        }

        if within_ambiguity.len() > 1 {
            return LocatorResolution::Ambiguous(within_ambiguity);
        }
        match within_match.as_slice() {
            [(idx, _)] => LocatorResolution::Matched(*idx),
            [] => LocatorResolution::NotFound,
            many => LocatorResolution::Ambiguous(many.iter().map(|(i, _)| *i).collect()),
        }
    }

    fn discrete_keys_match(&self, cand: &LocatorCandidate) -> bool {
        if self.artboard_index != cand.artboard_index || self.kind != cand.kind {
            return false;
        }
        if !self.layer_path.is_empty()
            && !cand.layer_path.is_empty()
            && self.layer_path != cand.layer_path
        {
            return false;
        }
        if let (Some(a), Some(b)) = (self.anchor_count, cand.anchor_count)
            && a != b
        {
            return false;
        }
        if let (Some(a), Some(b)) = (self.subpath_count, cand.subpath_count)
            && a != b
        {
            return false;
        }
        if let (Some(h1), Some(h2)) = (&self.text_blake3_hex, &cand.text_blake3_hex)
            && h1 != h2
        {
            return false;
        }
        true
    }
}

/// Normalizes line endings (`\r\n` and ExtendScript `\r` -> `\n`) and common decomposed Latin-1
/// combining accents into precomposed canonical form for cross-engine text hashing.
pub fn canonicalize_text_for_hash(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
            continue;
        }
        if let Some(&comb) = chars.peek()
            && let Some(composed) = compose_common_accent(ch, comb)
        {
            chars.next();
            out.push(composed);
            continue;
        }
        out.push(ch);
    }
    out
}

/// Computes the 64-character lowercase hex `blake3` digest of canonicalized text content.
pub fn hash_canonical_text_blake3(text: &str) -> String {
    let canonical = canonicalize_text_for_hash(text);
    blake3::hash(canonical.as_bytes()).to_hex().to_string()
}

fn compose_common_accent(base: char, combining: char) -> Option<char> {
    match (base, combining) {
        ('A', '\u{0300}') => Some('\u{00C0}'),
        ('A', '\u{0301}') => Some('\u{00C1}'),
        ('A', '\u{0302}') => Some('\u{00C2}'),
        ('A', '\u{0303}') => Some('\u{00C3}'),
        ('A', '\u{0308}') => Some('\u{00C4}'),
        ('A', '\u{030A}') => Some('\u{00C5}'),
        ('C', '\u{0327}') => Some('\u{00C7}'),
        ('E', '\u{0300}') => Some('\u{00C8}'),
        ('E', '\u{0301}') => Some('\u{00C9}'),
        ('E', '\u{0302}') => Some('\u{00CA}'),
        ('E', '\u{0308}') => Some('\u{00CB}'),
        ('I', '\u{0300}') => Some('\u{00CC}'),
        ('I', '\u{0301}') => Some('\u{00CD}'),
        ('I', '\u{0302}') => Some('\u{00CE}'),
        ('I', '\u{0308}') => Some('\u{00CF}'),
        ('N', '\u{0303}') => Some('\u{00D1}'),
        ('O', '\u{0300}') => Some('\u{00D2}'),
        ('O', '\u{0301}') => Some('\u{00D3}'),
        ('O', '\u{0302}') => Some('\u{00D4}'),
        ('O', '\u{0303}') => Some('\u{00D5}'),
        ('O', '\u{0308}') => Some('\u{00D6}'),
        ('U', '\u{0300}') => Some('\u{00D9}'),
        ('U', '\u{0301}') => Some('\u{00DA}'),
        ('U', '\u{0302}') => Some('\u{00DB}'),
        ('U', '\u{0308}') => Some('\u{00DC}'),
        ('a', '\u{0300}') => Some('\u{00E0}'),
        ('a', '\u{0301}') => Some('\u{00E1}'),
        ('a', '\u{0302}') => Some('\u{00E2}'),
        ('a', '\u{0303}') => Some('\u{00E3}'),
        ('a', '\u{0308}') => Some('\u{00E4}'),
        ('a', '\u{030A}') => Some('\u{00E5}'),
        ('c', '\u{0327}') => Some('\u{00E7}'),
        ('e', '\u{0300}') => Some('\u{00E8}'),
        ('e', '\u{0301}') => Some('\u{00E9}'),
        ('e', '\u{0302}') => Some('\u{00EA}'),
        ('e', '\u{0308}') => Some('\u{00EB}'),
        ('i', '\u{0300}') => Some('\u{00EC}'),
        ('i', '\u{0301}') => Some('\u{00ED}'),
        ('i', '\u{0302}') => Some('\u{00EE}'),
        ('i', '\u{0308}') => Some('\u{00EF}'),
        ('n', '\u{0303}') => Some('\u{00F1}'),
        ('o', '\u{0300}') => Some('\u{00F2}'),
        ('o', '\u{0301}') => Some('\u{00F3}'),
        ('o', '\u{0302}') => Some('\u{00F4}'),
        ('o', '\u{0303}') => Some('\u{00F5}'),
        ('o', '\u{0308}') => Some('\u{00F6}'),
        ('u', '\u{0300}') => Some('\u{00F9}'),
        ('u', '\u{0301}') => Some('\u{00FA}'),
        ('u', '\u{0302}') => Some('\u{00FB}'),
        ('u', '\u{0308}') => Some('\u{00FC}'),
        _ => None,
    }
}
