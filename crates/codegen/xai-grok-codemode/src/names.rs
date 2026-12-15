//! Wire-name to Python-identifier normalization.
//!
//! The wire name stays the source of truth for `HostCallBridge::call` and
//! traces. The Python name is only the spelling scripts and `help()` use.

/// The generated helper function. A tool with this wire name is rejected so
/// scripts cannot shadow the helper.
pub const HELP_FUNCTION: &str = "help";

/// The generated catalog constant.
pub const ALL_TOOLS_CONSTANT: &str = "ALL_TOOLS";

pub const TEXT_FUNCTION: &str = "text";
pub const IMAGE_FUNCTION: &str = "image";
pub const EXIT_FUNCTION: &str = "exit";
pub const YIELD_FUNCTION: &str = "yield_control";
pub const STORE_FUNCTION: &str = "store";
pub const LOAD_FUNCTION: &str = "load";
pub const SEARCH_FUNCTION: &str = "search";

/// Names owned by the generated module preamble, plus the builtin scripts use
/// for output. A tool with one of these names would shadow it.
pub const RESERVED_NAMES: [&str; 10] = [
    HELP_FUNCTION,
    ALL_TOOLS_CONSTANT,
    "print",
    TEXT_FUNCTION,
    IMAGE_FUNCTION,
    EXIT_FUNCTION,
    YIELD_FUNCTION,
    STORE_FUNCTION,
    LOAD_FUNCTION,
    SEARCH_FUNCTION,
];

/// Helper names exposed to every script (implemented by the runtime, not tools).
pub const HELPER_FUNCTIONS: [&str; 8] = [
    HELP_FUNCTION,
    TEXT_FUNCTION,
    IMAGE_FUNCTION,
    EXIT_FUNCTION,
    YIELD_FUNCTION,
    STORE_FUNCTION,
    LOAD_FUNCTION,
    SEARCH_FUNCTION,
];

pub fn is_helper(name: &str) -> bool {
    HELPER_FUNCTIONS.contains(&name)
}

/// Rank candidate names by edit distance for an unknown-name error.
pub fn suggest_names<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let lowered = query.to_ascii_lowercase();
    let mut scored: Vec<(usize, String)> = Vec::new();
    for candidate in candidates {
        if candidate.is_empty() || candidate == query {
            continue;
        }
        let lower = candidate.to_ascii_lowercase();
        let distance = edit_distance(&lowered, &lower);
        let threshold = (lowered.chars().count().max(lower.chars().count()) / 2 + 1).max(2);
        let starts = lower.starts_with(&lowered) || lowered.starts_with(&lower);
        if distance <= threshold || starts {
            scored.push((distance, candidate.to_string()));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.dedup_by(|a, b| a.1 == b.1);
    scored.truncate(3);
    scored.into_iter().map(|(_, name)| name).collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Model-facing unknown-name message with suggestions and helper guidance.
pub fn format_unknown_name_message(name: &str, suggestions: &[String]) -> String {
    if suggestions.is_empty() {
        format!(
            "name '{name}' is not defined. Call help() or search(\"...\") to see the tools available inside codemode."
        )
    } else {
        format!(
            "name '{name}' is not defined. Did you mean: {}? Call help() or search(\"...\") to see the tools available inside codemode.",
            suggestions.join(", ")
        )
    }
}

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
        assert!(is_reserved("text"));
        assert!(is_reserved("image"));
        assert!(is_reserved("exit"));
        assert!(is_reserved("yield_control"));
        assert!(is_reserved("store"));
        assert!(is_reserved("load"));
        assert!(is_reserved("search"));
        assert!(!is_reserved("read_file"));
    }

    #[test]
    fn suggestions_rank_close_names() {
        let suggestions = suggest_names("readfile", ["read_file", "grep", "bash"]);
        assert_eq!(suggestions.first().map(String::as_str), Some("read_file"));
        let message = format_unknown_name_message("readfile", &suggestions);
        assert!(message.contains("read_file"));
        assert!(message.contains("help()"));
        let empty = format_unknown_name_message("zzzz", &[]);
        assert!(empty.contains("not defined"));
    }
}
