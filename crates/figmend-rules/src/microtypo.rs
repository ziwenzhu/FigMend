use crate::profile::{PanelLabelCase, ResolvedPanelLabelSpec};

/// Rewrites ASCII hyphen-minus (`U+002D` `'-'`) to canonical Unicode minus sign (`U+2212` `'−'`)
/// exclusively in numeric/mathematical positions (leading negative numbers `"-5"`, `"(-0.2)"`,
/// `"= -3.1"`, caret exponents `"10^-3"`, and spaced numeric subtraction `"100 - 50"`),
/// while strictly preserving hyphenated biological/chemical identifiers (`"IL-6"`, `"SARS-CoV-2"`,
/// `"wild-type"`, `"Tris-HCl"`, `"2026-11-22"`).
///
/// Returns `(rewritten_string, replacement_count)`.
pub fn rewrite_scientific_minus_signs(text: &str) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut replacements = 0_usize;

    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '-' && should_replace_ascii_hyphen_with_minus(&chars, i) {
            // If immediately followed by Unicode superscript digits (e.g. "10-³"), emit superscript minus '⁻'
            if chars
                .get(i + 1)
                .copied()
                .is_some_and(is_unicode_superscript_digit)
            {
                out.push('\u{207B}');
            } else {
                out.push('\u{2212}');
            }
            replacements += 1;
        } else {
            out.push(ch);
        }
    }
    (out, replacements)
}

fn should_replace_ascii_hyphen_with_minus(chars: &[char], idx: usize) -> bool {
    let Some(&next) = chars.get(idx + 1) else {
        return false;
    };
    let prev = if idx > 0 { Some(chars[idx - 1]) } else { None };

    // Never touch double-hyphens ("--") or arrows ("->")
    if next == '-' || next == '>' || prev == Some('-') || prev == Some('<') {
        return false;
    }

    let next_is_numeric = next.is_ascii_digit()
        || is_unicode_superscript_digit(next)
        || (next == '.' && chars.get(idx + 2).is_some_and(char::is_ascii_digit));

    if !next_is_numeric {
        // Check spaced binary subtraction: "<digit> - <digit>"
        if next == ' '
            && idx >= 2
            && chars[idx - 1] == ' '
            && chars[idx - 2].is_ascii_digit()
            && chars.get(idx + 2).is_some_and(char::is_ascii_digit)
        {
            return true;
        }
        return false;
    }

    // Reject ISO dates like "2026-11-22" or unspaced numeric ranges like "5-10"
    if prev.is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }

    // Reject gene/protein/chemical hyphens like "IL-6", "CoV-2", "p53-1"
    // Exception: scientific E-notation "<digit>e-<digit>" or "<digit>E-<digit>"
    if let Some(p) = prev
        && p.is_alphabetic()
    {
        let is_sci_exponent = (p == 'e' || p == 'E')
            && idx >= 2
            && (chars[idx - 2].is_ascii_digit() || chars[idx - 2] == '.');
        return is_sci_exponent;
    }

    match prev {
        None => true,
        Some('^') => true,
        Some(p)
            if p.is_whitespace()
                || matches!(
                    p,
                    '(' | '['
                        | '{'
                        | '='
                        | '<'
                        | '>'
                        | '≤'
                        | '≥'
                        | '≈'
                        | '∼'
                        | '±'
                        | '×'
                        | ','
                        | ';'
                        | ':'
                        | '/'
                ) =>
        {
            true
        }
        _ => false,
    }
}

#[inline]
fn is_unicode_superscript_digit(ch: char) -> bool {
    matches!(
        ch,
        '\u{00B2}' | '\u{00B3}' | '\u{00B9}' | '\u{2070}' | '\u{2074}'..='\u{2079}'
    )
}

/// Parsed single-letter subfigure panel label (`"a"`, `"(a)"`, `"A)"`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPanelLabel {
    /// Zero-based alphabetical index (`'a'/'A' -> 0`, `'b'/'B' -> 1`, ...).
    pub seq_index: usize,
    pub letter: char,
    pub is_uppercase: bool,
    /// Detected wrapper pattern normalized to `'a'` or `'A'` (`"a"`, `"A"`, `"(a)"`, `"(A)"`, `"a)"`, `"A)"`).
    pub detected_style: String,
}

/// Attempts to parse a short panel-label string (`"a"`, `"B"`, `"(c)"`, `"d)"`).
pub fn parse_panel_label_token(raw: &str) -> Option<ParsedPanelLabel> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4 {
        return None;
    }

    let (letter, prefix, suffix) = if let Some(inner) =
        trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')'))
        && inner.len() == 1
    {
        (inner.chars().next()?, "(", ")")
    } else if let Some(inner) = trimmed.strip_suffix(')')
        && inner.len() == 1
    {
        (inner.chars().next()?, "", ")")
    } else if let Some(inner) = trimmed.strip_suffix('.')
        && inner.len() == 1
    {
        (inner.chars().next()?, "", ".")
    } else if trimmed.len() == 1 {
        (trimmed.chars().next()?, "", "")
    } else {
        return None;
    };

    if !letter.is_ascii_alphabetic() {
        return None;
    }
    let is_uppercase = letter.is_ascii_uppercase();
    let seq_index = (letter.to_ascii_lowercase() as u8 - b'a') as usize;
    let exemplar = if is_uppercase { 'A' } else { 'a' };
    let detected_style = format!("{prefix}{exemplar}{suffix}");

    Some(ParsedPanelLabel {
        seq_index,
        letter,
        is_uppercase,
        detected_style,
    })
}

/// Checks whether a parsed panel label matches the journal profile's case and wrapper style.
pub fn panel_label_matches_spec(parsed: &ParsedPanelLabel, spec: &ResolvedPanelLabelSpec) -> bool {
    let case_ok = match spec.case {
        PanelLabelCase::Lower => !parsed.is_uppercase,
        PanelLabelCase::Upper => parsed.is_uppercase,
    };
    case_ok && parsed.detected_style == spec.style
}
