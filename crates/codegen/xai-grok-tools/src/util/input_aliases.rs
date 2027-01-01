//! Canonical-first alias normalization for built-in tool inputs.
//!
//! Cross-harness models often emit another harness's parameter names (`path`,
//! `oldString`, `timeoutSeconds`, ...). Each input type declares its accepted
//! aliases and normalizes them to canonical keys before deserializing a plain
//! struct; schemas keep advertising canonical names only.

use serde_json::Value;

/// Rewrite alias keys to their canonical names. A canonical key always wins
/// over any alias; when several aliases are present without the canonical key,
/// the first alias listed wins.
pub(crate) fn normalize_alias_keys(mut value: Value, aliases: &[(&str, &[&str])]) -> Value {
    let Some(map) = value.as_object_mut() else {
        return value;
    };
    for (canonical, alias_list) in aliases {
        if map.contains_key(*canonical) {
            for alias in *alias_list {
                map.remove(*alias);
            }
            continue;
        }
        let mut selected: Option<Value> = None;
        for alias in *alias_list {
            if let Some(v) = map.remove(*alias)
                && selected.is_none()
            {
                selected = Some(v);
            }
        }
        if let Some(v) = selected {
            map.insert((*canonical).to_owned(), v);
        }
    }
    value
}

/// Canonical property → accepted alias spellings. Used by argument-parse error
/// hints so alias keys are neither reported as unexpected nor treated as a
/// missing canonical field. Keep in sync with the per-input alias tables.
pub(crate) const KNOWN_ARGUMENT_ALIASES: &[(&str, &[&str])] = &[
    ("target_file", &["file_path", "filePath", "path"]),
    (
        "file_path",
        &["path", "filePath", "filename", "file", "absolute_path"],
    ),
    ("old_string", &["oldString", "oldText", "old_str", "old"]),
    ("new_string", &["newString", "newText", "new_str", "new"]),
    ("replace_all", &["replaceAll"]),
    ("content", &["contents", "text", "data"]),
    ("offset", &["start_line", "line"]),
    ("limit", &["lines", "max_lines"]),
    ("command", &["cmd", "script"]),
    (
        "timeout",
        &["timeout_seconds", "timeoutSeconds", "timeout_sec"],
    ),
];

pub(crate) fn aliases_for(canonical: &str) -> &'static [&'static str] {
    KNOWN_ARGUMENT_ALIASES
        .iter()
        .find(|(name, _)| *name == canonical)
        .map(|(_, aliases)| *aliases)
        .unwrap_or(&[])
}
