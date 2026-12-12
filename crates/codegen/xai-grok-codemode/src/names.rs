//! Wire-name to Python-identifier normalization.
//!
//! The wire name stays the source of truth for `HostCallBridge::call` and
//! traces. The Python name is only the spelling scripts and `help()` use.

/// The generated helper function. A tool with this wire name is rejected so
/// scripts cannot shadow the helper.
pub const HELP_FUNCTION: &str = "help";

/// The generated catalog constant.
pub const ALL_TOOLS_CONSTANT: &str = "ALL_TOOLS";

/// Names owned by the generated module preamble, plus the builtin scripts use
/// for output. A tool with one of these names would shadow it.
pub const RESERVED_NAMES: [&str; 3] = [HELP_FUNCTION, ALL_TOOLS_CONSTANT, "print"];

/// Python 3 hard keywords. Soft keywords (`match`, `case`, `_`) remain valid
/// function names and are deliberately absent.
const PYTHON_KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Convert a wire tool name into a valid ASCII Python identifier.
///
/// Non-identifier characters become `_`, a leading digit gets a `_` prefix, and
/// hard keywords get a trailing `_`. Consecutive underscores are preserved so
/// MCP names such as `server__tool` keep their shape. An empty result becomes
/// `_`; catalogs reject empty wire names before rendering.
pub fn python_identifier(wire_name: &str) -> String {
    let mut out = String::with_capacity(wire_name.len().max(1));
    for (index, ch) in wire_name.chars().enumerate() {
        let ch = if ch == '_' || ch.is_ascii_alphanumeric() {
            ch
        } else {
            '_'
        };
        if index == 0 && ch.is_ascii_digit() {
            out.push('_');
        }
        out.push(ch);
    }
    if out.is_empty() {
        out.push('_');
    }
    if is_python_keyword(&out) {
        out.push('_');
    }
    out
}

/// Whether `name` is already a valid Python identifier this renderer emits.
pub(crate) fn is_python_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first != '_' && !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

pub(crate) fn is_python_keyword(name: &str) -> bool {
    PYTHON_KEYWORDS.contains(&name)
}

pub(crate) fn is_reserved(name: &str) -> bool {
    RESERVED_NAMES.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_are_unchanged() {
        assert_eq!(python_identifier("read_file"), "read_file");
        assert_eq!(
            python_identifier("mcp__linear__save_issue"),
            "mcp__linear__save_issue"
        );
    }

    #[test]
    fn invalid_characters_become_underscores() {
        assert_eq!(python_identifier("save-issue"), "save_issue");
        assert_eq!(python_identifier("a b.c"), "a_b_c");
        assert_eq!(python_identifier("工具"), "__");
    }

    #[test]
    fn leading_digits_and_keywords_are_escaped() {
        assert_eq!(python_identifier("2fa"), "_2fa");
        assert_eq!(python_identifier("class"), "class_");
        assert_eq!(python_identifier("None"), "None_");
        assert_eq!(python_identifier("match"), "match");
    }

    #[test]
    fn empty_names_fall_back_to_underscore() {
        assert_eq!(python_identifier(""), "_");
    }

    #[test]
    fn identifier_validation_matches_the_renderer() {
        assert!(is_python_identifier("read_file"));
        assert!(is_python_identifier("_private"));
        assert!(!is_python_identifier("2fa"));
        assert!(!is_python_identifier("read-file"));
        assert!(!is_python_identifier(""));
    }

    #[test]
    fn reserved_names_are_reserved() {
        assert!(is_reserved(HELP_FUNCTION));
        assert!(is_reserved(ALL_TOOLS_CONSTANT));
        assert!(is_reserved("print"));
        assert!(!is_reserved("read_file"));
    }
}
