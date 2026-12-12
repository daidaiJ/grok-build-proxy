//! The model-visible tool catalog: validated names, stable ordering, digest.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::names::{is_reserved, python_identifier};

/// One tool exposed to scripts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogTool {
    /// Wire name used by [`crate::runtime::HostCallBridge::call`] and traces.
    pub wire_name: String,
    /// Python spelling used by stubs, `help()`, and scripts.
    pub python_name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
}

impl CatalogTool {
    pub fn new(
        wire_name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        read_only: bool,
    ) -> Self {
        let wire_name = wire_name.into();
        let python_name = python_identifier(&wire_name);
        Self {
            wire_name,
            python_name,
            description: description.into(),
            input_schema,
            read_only,
        }
    }

    /// Required property names, sorted. This is the order the Python stub
    /// declares them in; a runtime mapping positional arguments uses the same
    /// order.
    pub fn required_parameters(&self) -> Vec<&str> {
        let Some(properties) = self
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
        else {
            return Vec::new();
        };
        let required = self.input_schema.get("required").and_then(Value::as_array);
        let mut names: Vec<&str> = properties
            .keys()
            .filter(|name| {
                required
                    .map(|items| {
                        items
                            .iter()
                            .any(|item| item.as_str() == Some(name.as_str()))
                    })
                    .unwrap_or(false)
            })
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names
    }

    /// Optional property names, sorted.
    pub fn optional_parameters(&self) -> Vec<&str> {
        let Some(properties) = self
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
        else {
            return Vec::new();
        };
        let required = self.input_schema.get("required").and_then(Value::as_array);
        let mut names: Vec<&str> = properties
            .keys()
            .filter(|name| {
                !required
                    .map(|items| {
                        items
                            .iter()
                            .any(|item| item.as_str() == Some(name.as_str()))
                    })
                    .unwrap_or(false)
            })
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names
    }
}

/// A validated, deterministically ordered catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    tools: Vec<CatalogTool>,
    digest: String,
    index_by_python: BTreeMap<String, usize>,
}

impl Catalog {
    /// Validate names, reject collisions, sort by wire name, and compute the
    /// content digest. The digest is stable across insertion order and changes
    /// only when a tool's wire name, Python name, description, schema, or
    /// read-only flag changes.
    pub fn new(tools: impl IntoIterator<Item = CatalogTool>) -> Result<Self, CatalogError> {
        let mut tools: Vec<CatalogTool> = tools.into_iter().collect();

        let mut seen_wire = BTreeSet::new();
        let mut seen_python: BTreeMap<String, String> = BTreeMap::new();
        for tool in &tools {
            if tool.wire_name.trim().is_empty() {
                return Err(CatalogError::EmptyWireName);
            }
            let expected = python_identifier(&tool.wire_name);
            if tool.python_name != expected {
                return Err(CatalogError::PythonNameMismatch {
                    wire_name: tool.wire_name.clone(),
                    python_name: tool.python_name.clone(),
                    expected,
                });
            }
            if is_reserved(&tool.python_name) {
                return Err(CatalogError::ReservedPythonName {
                    wire_name: tool.wire_name.clone(),
                    python_name: tool.python_name.clone(),
                });
            }
            if !tool.input_schema.is_object() {
                return Err(CatalogError::SchemaNotObject {
                    wire_name: tool.wire_name.clone(),
                });
            }
            if !seen_wire.insert(tool.wire_name.clone()) {
                return Err(CatalogError::DuplicateWireName {
                    wire_name: tool.wire_name.clone(),
                });
            }
            if let Some(first) =
                seen_python.insert(tool.python_name.clone(), tool.wire_name.clone())
            {
                return Err(CatalogError::DuplicatePythonName {
                    python_name: tool.python_name.clone(),
                    first,
                    second: tool.wire_name.clone(),
                });
            }
        }

        tools.sort_by(|a, b| a.wire_name.cmp(&b.wire_name));
        let digest = digest_tools(&tools);
        let index_by_python = tools
            .iter()
            .enumerate()
            .map(|(index, tool)| (tool.python_name.clone(), index))
            .collect();

        Ok(Self {
            tools,
            digest,
            index_by_python,
        })
    }

    pub fn tools(&self) -> &[CatalogTool] {
        &self.tools
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn tool(&self, python_name: &str) -> Option<&CatalogTool> {
        self.index_by_python
            .get(python_name)
            .and_then(|index| self.tools.get(*index))
    }

    pub fn tool_by_wire(&self, wire_name: &str) -> Option<&CatalogTool> {
        self.tools.iter().find(|tool| tool.wire_name == wire_name)
    }

    pub fn python_name(&self, wire_name: &str) -> Option<&str> {
        self.tool_by_wire(wire_name)
            .map(|tool| tool.python_name.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    #[error("tool wire name must not be empty")]
    EmptyWireName,
    #[error("tool `{wire_name}` has Python name `{python_name}`; expected `{expected}`")]
    PythonNameMismatch {
        wire_name: String,
        python_name: String,
        expected: String,
    },
    #[error("tool `{wire_name}` maps to reserved name `{python_name}`")]
    ReservedPythonName {
        wire_name: String,
        python_name: String,
    },
    #[error("tool `{wire_name}` has a non-object input schema")]
    SchemaNotObject { wire_name: String },
    #[error("duplicate tool wire name `{wire_name}`")]
    DuplicateWireName { wire_name: String },
    #[error("tools `{first}` and `{second}` both normalize to Python name `{python_name}`")]
    DuplicatePythonName {
        python_name: String,
        first: String,
        second: String,
    },
}

fn digest_tools(tools: &[CatalogTool]) -> String {
    let mut bytes = Vec::new();
    let len = u64::try_from(tools.len()).unwrap_or(u64::MAX);
    bytes.extend_from_slice(&len.to_le_bytes());
    for tool in tools {
        write_len_prefixed(&mut bytes, tool.wire_name.as_bytes());
        write_len_prefixed(&mut bytes, tool.python_name.as_bytes());
        write_len_prefixed(&mut bytes, tool.description.as_bytes());
        bytes.push(u8::from(tool.read_only));
        canonical_json(&tool.input_schema, &mut bytes);
    }
    blake3::hash(&bytes).to_hex().to_string()
}

fn write_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Serialize a JSON value with sorted object keys and typed tags, independent
/// of `serde_json`'s map backend.
fn canonical_json(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.push(b'n'),
        Value::Bool(false) => out.push(b'f'),
        Value::Bool(true) => out.push(b't'),
        Value::Number(number) => {
            out.push(b'd');
            write_len_prefixed(out, number.to_string().as_bytes());
        }
        Value::String(text) => {
            out.push(b's');
            write_len_prefixed(out, text.as_bytes());
        }
        Value::Array(items) => {
            out.push(b'a');
            let len = u64::try_from(items.len()).unwrap_or(u64::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            for item in items {
                canonical_json(item, out);
            }
        }
        Value::Object(map) => {
            out.push(b'o');
            let len = u64::try_from(map.len()).unwrap_or(u64::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            for key in keys {
                write_len_prefixed(out, key.as_bytes());
                if let Some(item) = map.get(key) {
                    canonical_json(item, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(wire_name: &str, description: &str) -> CatalogTool {
        CatalogTool::new(
            wire_name,
            description,
            json!({"type": "object", "properties": {}}),
            true,
        )
    }

    #[test]
    fn tools_are_sorted_by_wire_name() {
        let catalog = Catalog::new(vec![tool("grep", "g"), tool("read_file", "r")]).unwrap();
        let names: Vec<&str> = catalog
            .tools()
            .iter()
            .map(|tool| tool.wire_name.as_str())
            .collect();
        assert_eq!(names, ["grep", "read_file"]);
    }

    #[test]
    fn digest_is_stable_across_insertion_order() {
        let a = Catalog::new(vec![tool("grep", "g"), tool("read_file", "r")]).unwrap();
        let b = Catalog::new(vec![tool("read_file", "r"), tool("grep", "g")]).unwrap();
        assert_eq!(a.digest(), b.digest());
    }

    #[test]
    fn digest_changes_with_tool_content() {
        let base = Catalog::new(vec![tool("read_file", "read")]).unwrap();

        let described = Catalog::new(vec![tool("read_file", "read a file")]).unwrap();
        assert_ne!(base.digest(), described.digest());

        let schema = CatalogTool::new(
            "read_file",
            "read",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            true,
        );
        let schemad = Catalog::new(vec![schema]).unwrap();
        assert_ne!(base.digest(), schemad.digest());

        let writable = CatalogTool::new(
            "read_file",
            "read",
            json!({"type": "object", "properties": {}}),
            false,
        );
        let writable = Catalog::new(vec![writable]).unwrap();
        assert_ne!(base.digest(), writable.digest());
    }

    #[test]
    fn duplicate_wire_names_are_rejected() {
        let error = Catalog::new(vec![tool("grep", "a"), tool("grep", "b")]).unwrap_err();
        assert_eq!(
            error,
            CatalogError::DuplicateWireName {
                wire_name: "grep".to_string()
            }
        );
    }

    #[test]
    fn normalized_name_collisions_are_rejected() {
        let error = Catalog::new(vec![tool("foo-bar", "a"), tool("foo_bar", "b")]).unwrap_err();
        assert_eq!(
            error,
            CatalogError::DuplicatePythonName {
                python_name: "foo_bar".to_string(),
                first: "foo-bar".to_string(),
                second: "foo_bar".to_string(),
            }
        );
    }

    #[test]
    fn reserved_help_is_rejected() {
        let error = Catalog::new(vec![tool("help", "shadow")]).unwrap_err();
        assert_eq!(
            error,
            CatalogError::ReservedPythonName {
                wire_name: "help".to_string(),
                python_name: "help".to_string(),
            }
        );
    }

    #[test]
    fn a_forged_python_name_is_rejected() {
        let mut tool = tool("read-file", "x");
        tool.python_name = "read_file_forged".to_string();
        let error = Catalog::new(vec![tool]).unwrap_err();
        assert_eq!(
            error,
            CatalogError::PythonNameMismatch {
                wire_name: "read-file".to_string(),
                python_name: "read_file_forged".to_string(),
                expected: "read_file".to_string(),
            }
        );
    }

    #[test]
    fn non_object_schemas_are_rejected() {
        let tool = CatalogTool::new("read_file", "x", json!([]), true);
        let error = Catalog::new(vec![tool]).unwrap_err();
        assert_eq!(
            error,
            CatalogError::SchemaNotObject {
                wire_name: "read_file".to_string()
            }
        );
    }

    #[test]
    fn parameter_order_is_required_then_optional_sorted() {
        let tool = CatalogTool::new(
            "read_file",
            "r",
            json!({
                "type": "object",
                "properties": {
                    "offset": {"type": "integer"},
                    "target_file": {"type": "string"},
                    "limit": {"type": "integer"}
                },
                "required": ["target_file"]
            }),
            true,
        );
        assert_eq!(tool.required_parameters(), ["target_file"]);
        assert_eq!(tool.optional_parameters(), ["limit", "offset"]);
    }

    #[test]
    fn lookups_use_both_names() {
        let catalog = Catalog::new(vec![tool("read-file", "r")]).unwrap();
        assert_eq!(catalog.tool("read_file").unwrap().wire_name, "read-file");
        assert_eq!(
            catalog.tool_by_wire("read-file").unwrap().python_name,
            "read_file"
        );
        assert_eq!(catalog.python_name("read-file"), Some("read_file"));
        assert!(catalog.tool("missing").is_none());
    }
}
