//! Persistent Code Mode store index and its post-compaction reminder block.
//!
//! The store itself lives in the session service; this module owns the
//! description of its keys that survives compaction so a later script knows
//! what `load(key)` can still return.

use serde_json::Value;

/// Longest description persisted with a stored value, in characters.
pub const STORED_DESC_CHARS: usize = 1_024;
/// Longest description shown in the compaction reminder, in characters.
const REMINDER_DESC_CHARS: usize = 100;

/// JSON type of a stored value, spelled as the reminder shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreValueType {
    Array,
    Object,
    String,
    Number,
    Boolean,
    Null,
}

impl StoreValueType {
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Array(_) => Self::Array,
            Value::Object(_) => Self::Object,
            Value::String(_) => Self::String,
            Value::Number(_) => Self::Number,
            Value::Bool(_) => Self::Boolean,
            Value::Null => Self::Null,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Array => "Array",
            Self::Object => "Object",
            Self::String => "String",
            Self::Number => "Number",
            Self::Boolean => "Boolean",
            Self::Null => "null",
        }
    }
}

/// One stored key as the compaction reminder lists it; never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreIndexEntry {
    pub key: String,
    pub value_type: StoreValueType,
    pub bytes: usize,
    pub desc: Option<String>,
}

/// Cut a description to the size persisted with the store record.
pub fn normalize_stored_desc(desc: &str) -> String {
    desc.chars().take(STORED_DESC_CHARS).collect()
}

/// The `PTC stored values:` block carried by the compaction reminder: one line
/// per key with its JSON type, encoded size and optional description. Returns
/// `None` when nothing is stored so compaction leaves the reminder unchanged.
pub fn format_stored_values_block(entries: &[StoreIndexEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut out = String::from("## Code Mode Store\nPTC stored values:\n");
    for entry in entries {
        out.push_str("- ");
        out.push_str(&single_line(&entry.key));
        out.push_str(": ");
        out.push_str(entry.value_type.as_str());
        out.push_str(", ");
        out.push_str(&format_bytes(entry.bytes));
        if let Some(desc) = entry.desc.as_deref() {
            let desc = truncate_desc(desc);
            if !desc.is_empty() {
                out.push_str(", ");
                out.push_str(&desc);
            }
        }
        out.push('\n');
    }
    while out.ends_with('\n') {
        out.pop();
    }
    Some(out)
}

fn single_line(text: &str) -> String {
    text.replace(|ch| ch == '\n' || ch == '\r', " ")
        .trim()
        .to_string()
}

fn truncate_desc(desc: &str) -> String {
    let flat: String = desc
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let flat = flat.trim();
    let mut chars = flat.chars();
    let mut out: String = chars.by_ref().take(REMINDER_DESC_CHARS).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn format_bytes(bytes: usize) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1.0 {
        return format!("{} MiB", round_size(mib));
    }
    let kib = bytes as f64 / 1024.0;
    if kib >= 1.0 {
        return format!("{} KiB", round_size(kib));
    }
    format!("{bytes} B")
}

fn round_size(value: f64) -> String {
    let rounded = if value >= 10.0 {
        value.round()
    } else {
        (value * 10.0).round() / 10.0
    };
    format!("{rounded}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_store_has_no_block() {
        assert_eq!(format_stored_values_block(&[]), None);
    }

    #[test]
    fn block_lists_key_type_size_and_desc() {
        let entries = vec![
            StoreIndexEntry {
                key: "items".to_string(),
                value_type: StoreValueType::of(&json!([1, 2])),
                bytes: 1536,
                desc: Some("cached rows\nnext".to_string()),
            },
            StoreIndexEntry {
                key: "raw".to_string(),
                value_type: StoreValueType::of(&json!("x")),
                bytes: 300,
                desc: None,
            },
        ];
        let block = format_stored_values_block(&entries).expect("block");
        assert!(block.contains("PTC stored values:"), "{block}");
        assert!(block.contains("- items: Array, 1.5 KiB, cached rows next"), "{block}");
        assert!(block.contains("- raw: String, 300 B"), "{block}");
        assert!(!block.contains("- raw: String, 300 B,"), "{block}");
    }

    #[test]
    fn desc_is_flattened_and_capped_at_one_hundred_chars() {
        let long = format!("line1\n{}", "x".repeat(150));
        let entries = vec![StoreIndexEntry {
            key: "k".to_string(),
            value_type: StoreValueType::Object,
            bytes: 1,
            desc: Some(long),
        }];
        let block = format_stored_values_block(&entries).expect("block");
        let line = block
            .lines()
            .find(|line| line.starts_with("- k:"))
            .expect("entry line");
        assert!(line.contains("line1 x"), "{line}");
        let desc = line.rsplit(", ").next().expect("desc");
        assert_eq!(desc.chars().count(), 101, "{desc}");
        assert!(desc.ends_with('…'), "{desc}");
    }

    #[test]
    fn bytes_format_uses_b_kib_and_mib() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(10 * 1024), "10 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1 MiB");
        assert_eq!(format_bytes(1536 * 1024), "1.5 MiB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12 MiB");
    }

    #[test]
    fn stored_desc_is_cut_at_write_limit() {
        let desc = "d".repeat(STORED_DESC_CHARS + 5);
        let stored = normalize_stored_desc(&desc);
        assert_eq!(stored.chars().count(), STORED_DESC_CHARS);
    }
}
