//! Deterministic Python stubs, `help()` text, and the `ALL_TOOLS` preamble.

use serde_json::Value;

use crate::catalog::{Catalog, CatalogTool};
use crate::names::{is_python_identifier, is_python_keyword};
use crate::result::truncate_utf8;

/// Bump when the rendered bytes change, so cached prompts invalidate.
pub const RENDERER_VERSION: &str = "v2";

const MAX_STUB_BYTES: usize = 32 * 1024;
const MAX_DESCRIPTION_CHARS: usize = 160;
const MAX_TAG_CHARS: usize = 240;
const TRUNCATION_MARKER: &str = "# ... catalog truncated";

/// Render one-line Python stubs in wire-name order.
///
/// The output parses as Python: functions use `...` as their body and annotate
/// `Any` as a display-only type. Stubs are rendered for the model, not executed
/// as part of a run; descriptions and schema constraints are comments.
pub fn render_python_stubs(catalog: &Catalog) -> String {
    let mut out = header(catalog);
    if catalog.is_empty() {
        out.push_str("# no tools available\n");
        return out;
    }
    for tool in catalog.tools() {
        out.push_str(&format!(
            "def {}({}) -> Any: ...\n",
            tool.python_name,
            render_params(tool)
        ));
        let description = short_description(&tool.description);
        if !description.is_empty() {
            out.push_str(&format!("# {description}\n"));
        }
        for tag in param_tags(tool) {
            out.push_str(&tag);
            out.push('\n');
        }
        out.push('\n');
    }
    cap_to_budget(out)
}

/// Render the runtime `help()` text: one signature plus a short description
/// per tool. This is generated from the live catalog on every call.
pub fn render_help(catalog: &Catalog) -> String {
    let mut out = header(catalog);
    if catalog.is_empty() {
        out.push_str("(no tools available)\n");
        return out;
    }
    for tool in catalog.tools() {
        let signature = format!("{}({})", tool.python_name, render_params(tool));
        let description = short_description(&tool.description);
        if description.is_empty() {
            out.push_str(&signature);
            out.push('\n');
        } else {
            out.push_str(&format!("{signature} - {description}\n"));
        }
    }
    cap_to_budget(out)
}

/// Render the stable, budgeted catalog snippet appended to the `codemode`
/// tool description. Pinned tools come first, then the remaining catalog in
/// wire-name order. The output depends only on the catalog, pinned list, and
/// budget, so it stays byte-identical across turns for prefix caching.
pub fn render_catalog_prompt(
    catalog: &Catalog,
    pinned: &[String],
    max_bytes: usize,
) -> String {
    let mut out = header(catalog);
    if catalog.is_empty() {
        out.push_str("# no tools available\n");
        return truncate_utf8(&out, max_bytes).0;
    }

    let mut lines: Vec<String> = Vec::with_capacity(catalog.len() + 1);
    for tool in catalog.tools() {
        if pinned.iter().any(|name| name == &tool.wire_name) {
            lines.push(signature_line(tool));
        }
    }
    for tool in catalog.tools() {
        if !pinned.iter().any(|name| name == &tool.wire_name) {
            lines.push(signature_line(tool));
        }
    }

    // Leave room for the omission footer so a truncated catalog still tells
    // the model how to discover the rest.
    let reserve = 96usize.min(max_bytes / 4);
    let mut included = 0usize;
    for line in &lines {
        if out.len() + line.len() + 1 + reserve > max_bytes {
            break;
        }
        out.push_str(line);
        out.push('\n');
        included += 1;
    }
    let omitted = lines.len() - included;
    if omitted > 0 {
        let footer = format!(
            "# ... {omitted} more tools; call search(\"keyword\") or help(topic) for details\n"
        );
        if out.len() + footer.len() <= max_bytes {
            out.push_str(&footer);
        } else {
            return truncate_utf8(&out, max_bytes).0;
        }
    }
    out
}

fn signature_line(tool: &CatalogTool) -> String {
    let signature = format!("{}({}) -> Any", tool.python_name, render_params(tool));
    let description = short_description(&tool.description);
    if description.is_empty() {
        signature
    } else {
        format!("{signature}  # {description}")
    }
}

/// Render the `ALL_TOOLS` list literal. The mapping keeps the wire name and
/// the Python name side by side for scripts that dispatch dynamically.
pub fn render_python_all_tools(catalog: &Catalog) -> String {
    let mut out = String::from("ALL_TOOLS = [\n");
    for tool in catalog.tools() {
        out.push_str(&format!(
            "    {{\"name\": {}, \"py_name\": {}, \"description\": {}}},\n",
            json_string(&tool.wire_name),
            json_string(&tool.python_name),
            json_string(&short_description(&tool.description)),
        ));
    }
    out.push_str("]\n");
    cap_to_budget(out)
}

fn header(catalog: &Catalog) -> String {
    format!(
        "# codemode catalog {RENDERER_VERSION} (digest: {})\n",
        catalog.digest()
    )
}

fn render_params(tool: &CatalogTool) -> String {
    let Some(properties) = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
    else {
        return String::new();
    };
    if properties.is_empty() {
        return String::new();
    }
    if properties
        .keys()
        .any(|name| !is_python_identifier(name.as_str()) || is_python_keyword(name.as_str()))
    {
        return "**kwargs".to_string();
    }

    let required_names = tool.required_parameters();
    let optional_names = tool.optional_parameters();

    let mut params = Vec::with_capacity(properties.len());
    for name in required_names {
        let ty = properties
            .get(name)
            .map(python_type)
            .unwrap_or_else(|| "Any".to_string());
        params.push(format!("{name}: {ty}"));
    }
    for name in optional_names {
        let ty = properties
            .get(name)
            .map(python_type)
            .unwrap_or_else(|| "Any".to_string());
        params.push(format!("{name}: {} = None", optional_type(ty)));
    }
    params.join(", ")
}

fn optional_type(ty: String) -> String {
    if ty.split(" | ").any(|part| part == "None") {
        ty
    } else {
        format!("{ty} | None")
    }
}

fn python_type(schema: &Value) -> String {
    let Some(schema) = schema.as_object() else {
        return "Any".to_string();
    };
    let Some(types) = schema.get("type") else {
        return "Any".to_string();
    };
    if let Some(name) = types.as_str() {
        return json_type(name).to_string();
    }
    let Some(items) = types.as_array() else {
        return "Any".to_string();
    };
    let mut mapped: Vec<&str> = items
        .iter()
        .filter_map(Value::as_str)
        .map(json_type)
        .collect();
    mapped.sort_unstable();
    mapped.dedup();
    if let Some(index) = mapped.iter().position(|ty| *ty == "None") {
        let none = mapped.remove(index);
        mapped.push(none);
    }
    if mapped.is_empty() {
        "Any".to_string()
    } else {
        mapped.join(" | ")
    }
}

fn json_type(name: &str) -> &'static str {
    match name {
        "string" => "str",
        "integer" => "int",
        "number" => "float",
        "boolean" => "bool",
        "array" => "list[Any]",
        "object" => "dict[str, Any]",
        "null" => "None",
        _ => "Any",
    }
}

fn param_tags(tool: &CatalogTool) -> Vec<String> {
    let Some(properties) = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut names: Vec<&String> = properties.keys().collect();
    names.sort_unstable();

    let mut tags = Vec::new();
    for name in names {
        let Some(schema) = properties.get(name).and_then(Value::as_object) else {
            continue;
        };
        let constraints = [
            "format",
            "minimum",
            "maximum",
            "minLength",
            "maxLength",
            "pattern",
            "enum",
            "default",
        ];
        if !constraints.iter().any(|key| schema.get(*key).is_some()) {
            continue;
        }
        let mut parts = vec![format!("# @param {name}")];
        if let Some(ty) = schema.get("type") {
            if let Some(ty) = ty.as_str() {
                parts.push(format!("@{ty}"));
            } else {
                parts.push(format!("@type {}", compact_json(ty)));
            }
        }
        for key in constraints {
            if let Some(value) = schema.get(key) {
                parts.push(format!("@{key} {}", compact_json(value)));
            }
        }
        tags.push(truncate_chars(&parts.join(" "), MAX_TAG_CHARS));
    }
    tags
}

fn short_description(description: &str) -> String {
    let first_line = description.lines().next().unwrap_or("").trim();
    truncate_chars(first_line, MAX_DESCRIPTION_CHARS)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("...");
    out
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string())
}

fn cap_to_budget(text: String) -> String {
    if text.len() <= MAX_STUB_BYTES {
        return text;
    }
    let budget = MAX_STUB_BYTES.saturating_sub(TRUNCATION_MARKER.len() + 2);
    let (mut cut, _) = truncate_utf8(&text, budget);
    if let Some(index) = cut.rfind('\n') {
        cut.truncate(index + 1);
    }
    if !cut.ends_with('\n') {
        cut.push('\n');
    }
    cut.push_str(TRUNCATION_MARKER);
    cut.push('\n');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_file() -> CatalogTool {
        CatalogTool::new(
            "read_file",
            "Read a file from the workspace.\n\nLonger details follow.",
            json!({
                "type": "object",
                "properties": {
                    "target_file": {"type": "string"},
                    "offset": {"type": "integer", "minimum": 1},
                    "limit": {"type": ["integer", "null"]}
                },
                "required": ["target_file"]
            }),
            true,
        )
    }

    fn grep() -> CatalogTool {
        CatalogTool::new(
            "grep",
            "Search file contents.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": ["string", "null"]},
                    "glob": {"type": "string", "format": "glob"}
                },
                "required": ["pattern"]
            }),
            true,
        )
    }

    fn catalog(tools: Vec<CatalogTool>) -> Catalog {
        Catalog::new(tools).unwrap()
    }

    #[test]
    fn stubs_are_byte_stable_across_insertion_order() {
        let a = catalog(vec![read_file(), grep()]);
        let b = catalog(vec![grep(), read_file()]);
        assert_eq!(render_python_stubs(&a), render_python_stubs(&b));
    }

    #[test]
    fn required_parameters_precede_optional_ones() {
        let rendered = render_python_stubs(&catalog(vec![read_file()]));
        assert!(rendered.contains(
            "def read_file(target_file: str, limit: int | None = None, offset: int | None = None) -> Any: ..."
        ));
    }

    #[test]
    fn nullable_optional_parameters_are_not_double_wrapped() {
        let rendered = render_python_stubs(&catalog(vec![read_file()]));
        assert!(rendered.contains("limit: int | None = None"));
        assert!(!rendered.contains("None | None"));
    }

    #[test]
    fn constraints_are_rendered_as_comment_tags() {
        let rendered = render_python_stubs(&catalog(vec![read_file()]));
        assert!(rendered.contains("# @param offset @integer @minimum 1"));
    }

    #[test]
    fn non_identifier_parameters_fall_back_to_kwargs() {
        let tool = CatalogTool::new(
            "mcp__server__tool",
            "MCP tool.",
            json!({
                "type": "object",
                "properties": {"x-trace": {"type": "string"}},
                "required": ["x-trace"]
            }),
            false,
        );
        let rendered = render_python_stubs(&catalog(vec![tool]));
        assert!(rendered.contains("def mcp__server__tool(**kwargs) -> Any: ..."));
    }

    #[test]
    fn help_is_one_line_per_tool() {
        let help = render_help(&catalog(vec![read_file(), grep()]));
        assert!(help.contains("# codemode catalog v2 (digest: "));
        assert!(help.contains("grep(pattern: str, glob: str | None = None, path: str | None = None) - Search file contents."));
        assert!(help.contains("read_file(target_file: str, limit: int | None = None, offset: int | None = None) - Read a file from the workspace."));
    }

    #[test]
    fn all_tools_lists_wire_and_python_names() {
        let rendered = render_python_all_tools(&catalog(vec![read_file()]));
        assert!(rendered.starts_with("ALL_TOOLS = [\n"));
        assert!(rendered.contains(
            "{\"name\": \"read_file\", \"py_name\": \"read_file\", \"description\": \"Read a file from the workspace.\"}"
        ));
    }

    #[test]
    fn empty_catalog_is_explicit() {
        let catalog = catalog(Vec::new());
        assert!(render_python_stubs(&catalog).contains("# no tools available"));
        assert!(render_help(&catalog).contains("(no tools available)"));
        assert_eq!(render_python_all_tools(&catalog), "ALL_TOOLS = [\n]\n");
    }

    #[test]
    fn catalog_prompt_puts_pinned_tools_first_and_stays_budgeted() {
        let catalog = catalog(vec![read_file(), grep()]);
        let prompt = render_catalog_prompt(&catalog, &["read_file".to_string()], 4096);
        assert!(prompt.starts_with("# codemode catalog v2 (digest: "));
        let read_at = prompt.find("read_file(").expect("read_file line");
        let grep_at = prompt.find("grep(").expect("grep line");
        assert!(read_at < grep_at, "{prompt}");
        assert!(prompt.contains("read_file(target_file: str"), "{prompt}");

        let tiny = render_catalog_prompt(&catalog, &["read_file".to_string()], 120);
        assert!(tiny.len() <= 120);
    }

    #[test]
    fn oversized_catalog_is_truncated_on_a_line_boundary() {
        let tools: Vec<CatalogTool> = (0..400)
            .map(|index| {
                CatalogTool::new(
                    format!("tool_{index:03}"),
                    "A description long enough to fill the stub budget. ".repeat(10),
                    json!({"type": "object", "properties": {}}),
                    true,
                )
            })
            .collect();
        let rendered = render_python_stubs(&catalog(tools));
        assert!(rendered.len() <= MAX_STUB_BYTES);
        assert!(rendered.contains(TRUNCATION_MARKER));
        assert!(rendered.ends_with('\n'));
    }
}
