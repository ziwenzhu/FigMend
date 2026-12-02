/// A single ECMAScript 3 compliance or bridge invariant violation detected by `validate_es3_source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Es3Violation {
    pub line: usize,
    pub column: usize,
    pub rule: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrevToken {
    NoneOrExprPrefix,
    ValueEnd,
    Dot,
    Comma,
    Identifier(&'static str),
}

const FORBIDDEN_ES6_KEYWORDS: &[&str] = &[
    "const", "let", "class", "import", "export", "extends", "super", "yield", "async", "await",
];

const ES3_RESERVED_AND_FUTURE_WORDS: &[&str] = &[
    // ES3 7.5.2 Keywords
    "break",
    "case",
    "catch",
    "continue",
    "default",
    "delete",
    "do",
    "else",
    "finally",
    "for",
    "function",
    "if",
    "in",
    "instanceof",
    "new",
    "return",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    // ES3 7.5.3 FutureReservedWords (rejected as Identifiers & dot-properties in 1999 ES3!)
    "abstract",
    "boolean",
    "byte",
    "char",
    "class",
    "const",
    "debugger",
    "double",
    "enum",
    "export",
    "extends",
    "final",
    "float",
    "goto",
    "implements",
    "import",
    "int",
    "interface",
    "long",
    "native",
    "package",
    "private",
    "protected",
    "public",
    "short",
    "static",
    "super",
    "synchronized",
    "throws",
    "transient",
    "volatile",
];

const FORBIDDEN_ES5_DOT_METHODS: &[&str] = &[
    "forEach",
    "map",
    "filter",
    "reduce",
    "reduceRight",
    "some",
    "every",
    "find",
    "findIndex",
    "includes",
    "trim",
    "trimStart",
    "trimEnd",
    "startsWith",
    "endsWith",
    "isArray",
    "keys",
    "values",
    "entries",
    "assign",
    "freeze",
    "defineProperty",
    "create",
];

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
}

/// Statically scans JavaScript source code to guarantee strict 1999 ECMAScript 3 (ExtendScript)
/// compatibility:
/// - Rejects `const`, `let`, `class`, `import`, `export`, `async`, `await`, `yield`
/// - Rejects arrow functions (`=>`), template literals (`` ` ``), and spread/rest (`...`)
/// - Rejects trailing commas before `}` or `]` (SyntaxError in ExtendScript)
/// - Rejects ES3 ReservedWord / FutureReservedWord usage after `.` (`obj.delete`, `obj.class`, etc.)
/// - Rejects assumed built-in `JSON` global and ES5+ `Array`/`Object`/`String` methods (`.map(`, `.forEach(`, `.trim(`, etc.)
pub fn validate_es3_source(src: &str) -> Result<(), Vec<Es3Violation>> {
    let mut violations = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut prev = PrevToken::NoneOrExprPrefix;

    while i < len {
        let ch = chars[i];

        // Whitespace
        if ch.is_whitespace() {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            i += 1;
            continue;
        }

        // Line comment //
        if ch == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            col += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
                col += 1;
            }
            continue;
        }

        // Block comment /* ... */
        if ch == '/' && i + 1 < len && chars[i + 1] == '*' {
            let start_line = line;
            let start_col = col;
            i += 2;
            col += 2;
            let mut closed = false;
            while i + 1 < len {
                if chars[i] == '*' && chars[i + 1] == '/' {
                    i += 2;
                    col += 2;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                violations.push(Es3Violation {
                    line: start_line,
                    column: start_col,
                    rule: "unterminated_comment",
                    message: "Unterminated block comment".to_owned(),
                });
                break;
            }
            continue;
        }

        // Reject ES6 template literal backtick outside strings/comments
        if ch == '`' {
            violations.push(Es3Violation {
                line,
                column: col,
                rule: "no_template_literals",
                message: "Template literal backtick ('`') is forbidden in ES3 ExtendScript"
                    .to_owned(),
            });
            i += 1;
            col += 1;
            continue;
        }

        // String literal ('...' or "...")
        if ch == '\'' || ch == '"' {
            let quote = ch;
            let start_line = line;
            let start_col = col;
            i += 1;
            col += 1;
            let mut closed = false;
            while i < len {
                let c = chars[i];
                if c == '\\' {
                    i += 2;
                    col += 2;
                    continue;
                }
                if c == quote {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                if c == '\n' {
                    violations.push(Es3Violation {
                        line: start_line,
                        column: start_col,
                        rule: "multiline_string",
                        message: "Unescaped newline inside string literal".to_owned(),
                    });
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                violations.push(Es3Violation {
                    line: start_line,
                    column: start_col,
                    rule: "unterminated_string",
                    message: "Unterminated string literal".to_owned(),
                });
                break;
            }
            prev = PrevToken::ValueEnd;
            continue;
        }

        // Regex literal vs division operator
        if ch == '/' && matches!(prev, PrevToken::NoneOrExprPrefix | PrevToken::Comma) {
            i += 1;
            col += 1;
            let mut in_class = false;
            while i < len {
                let c = chars[i];
                if c == '\\' {
                    i += 2;
                    col += 2;
                    continue;
                }
                if c == '[' {
                    in_class = true;
                } else if c == ']' {
                    in_class = false;
                } else if c == '/' && !in_class {
                    i += 1;
                    col += 1;
                    while i < len && chars[i].is_ascii_alphabetic() {
                        i += 1;
                        col += 1;
                    }
                    break;
                }
                i += 1;
                col += 1;
            }
            prev = PrevToken::ValueEnd;
            continue;
        }

        // Arrow function =>
        if ch == '=' && i + 1 < len && chars[i + 1] == '>' {
            violations.push(Es3Violation {
                line,
                column: col,
                rule: "no_arrow_functions",
                message: "Arrow function ('=>') is forbidden in ES3 ExtendScript".to_owned(),
            });
            i += 2;
            col += 2;
            prev = PrevToken::NoneOrExprPrefix;
            continue;
        }

        // Spread / rest ...
        if ch == '.' && i + 2 < len && chars[i + 1] == '.' && chars[i + 2] == '.' {
            violations.push(Es3Violation {
                line,
                column: col,
                rule: "no_spread_operator",
                message: "Spread/rest operator ('...') is forbidden in ES3 ExtendScript".to_owned(),
            });
            i += 3;
            col += 3;
            prev = PrevToken::NoneOrExprPrefix;
            continue;
        }

        // Trailing comma before } or ]
        if (ch == '}' || ch == ']') && prev == PrevToken::Comma {
            violations.push(Es3Violation {
                line,
                column: col,
                rule: "no_trailing_comma",
                message: format!("Trailing comma before '{ch}' is invalid in strict ES3"),
            });
        }

        // Identifier or keyword
        if is_ident_start(ch) {
            let start = i;
            let start_col = col;
            while i < len && is_ident_continue(chars[i]) {
                i += 1;
                col += 1;
            }
            let ident: String = chars[start..i].iter().collect();

            // Next non-whitespace character (for method call check `foo(`)
            let mut look = i;
            while look < len && chars[look].is_whitespace() {
                look += 1;
            }
            let followed_by_paren = look < len && chars[look] == '(';

            if prev == PrevToken::Dot {
                if ES3_RESERVED_AND_FUTURE_WORDS.contains(&ident.as_str()) {
                    violations.push(Es3Violation {
                        line,
                        column: start_col,
                        rule: "no_reserved_dot_property",
                        message: format!(
                            "Unquoted reserved word '.{ident}' after '.' is a SyntaxError in ES3"
                        ),
                    });
                }
                if followed_by_paren && FORBIDDEN_ES5_DOT_METHODS.contains(&ident.as_str()) {
                    violations.push(Es3Violation {
                        line,
                        column: start_col,
                        rule: "no_es5_builtin_method",
                        message: format!(
                            "ES5+ method '.{ident}(...)' does not exist in ES3 ExtendScript"
                        ),
                    });
                }
                prev = PrevToken::ValueEnd;
            } else {
                if FORBIDDEN_ES6_KEYWORDS.contains(&ident.as_str()) {
                    violations.push(Es3Violation {
                        line,
                        column: start_col,
                        rule: "no_es6_keyword",
                        message: format!("Keyword '{ident}' is forbidden in ES3 ExtendScript"),
                    });
                } else if ident == "JSON" {
                    violations.push(Es3Violation {
                        line,
                        column: start_col,
                        rule: "no_builtin_json",
                        message:
                            "Built-in 'JSON' object does not exist in Illustrator ExtendScript"
                                .to_owned(),
                    });
                }

                prev = match ident.as_str() {
                    "return" | "throw" | "case" | "delete" | "typeof" | "void" | "in"
                    | "instanceof" | "new" | "else" | "do" => {
                        PrevToken::Identifier("keyword_expr_prefix")
                    }
                    _ => PrevToken::ValueEnd,
                };
                if matches!(prev, PrevToken::Identifier(_)) {
                    prev = PrevToken::NoneOrExprPrefix;
                }
            }
            continue;
        }

        // Numeric literal
        if ch.is_ascii_digit() {
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '.') {
                i += 1;
                col += 1;
            }
            prev = PrevToken::ValueEnd;
            continue;
        }

        // Punctuation
        prev = match ch {
            '.' => PrevToken::Dot,
            ',' => PrevToken::Comma,
            ')' | ']' | '}' => PrevToken::ValueEnd,
            '+' | '-' if i + 1 < len && chars[i + 1] == ch => {
                i += 2;
                col += 2;
                continue;
            }
            _ => PrevToken::NoneOrExprPrefix,
        };
        i += 1;
        col += 1;
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Validates both strict ES3 syntax/API compliance and FigMend's mandatory bridge safety
/// invariants (`UTF-8` file encoding, `DONTDISPLAYALERTS` `try/finally`, single-redraw discipline).
pub fn validate_bridge_jsx_invariants(src: &str) -> Result<(), Vec<Es3Violation>> {
    let mut errs = match validate_es3_source(src) {
        Ok(()) => Vec::new(),
        Err(v) => v,
    };

    let utf8_count = src.matches(".encoding = \"UTF-8\"").count();
    if utf8_count < 2 {
        errs.push(Es3Violation {
            line: 1,
            column: 1,
            rule: "utf8_file_encoding",
            message: format!(
                "Expected explicit '.encoding = \"UTF-8\"' on both read and write File handles, found {utf8_count}"
            ),
        });
    }

    if !src.contains("UserInteractionLevel.DONTDISPLAYALERTS")
        || !src.contains("app.userInteractionLevel = savedLevel")
    {
        errs.push(Es3Violation {
            line: 1,
            column: 1,
            rule: "modal_dialog_suppression",
            message:
                "Missing DONTDISPLAYALERTS try/finally guard restoring app.userInteractionLevel"
                    .to_owned(),
        });
    }

    let redraw_calls = src.matches("app.redraw()").count();
    if redraw_calls > 1 {
        errs.push(Es3Violation {
            line: 1,
            column: 1,
            rule: "single_redraw_discipline",
            message: format!(
                "Expected at most 1 optional 'app.redraw()' call at batch end, found {redraw_calls}"
            ),
        });
    }

    if errs.is_empty() { Ok(()) } else { Err(errs) }
}
