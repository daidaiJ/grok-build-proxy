//! Deterministic Python stubs, `help()` text, and the `ALL_TOOLS` preamble.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::catalog::{Catalog, CatalogTool};
use crate::names::{is_python_identifier, is_python_keyword, python_identifier};
use crate::result::truncate_utf8;

/// Bump when the rendered bytes change, so cached prompts invalidate.
pub const RENDERER_VERSION: &str = "v4";

const MAX_STUB_BYTES: usize = 32 * 1024;
const MAX_TOOL_HELP_BYTES: usize = 8 * 1024;
const MAX_DECLARATION_BYTES: usize = 1024;
const MAX_DESCRIPTION_CHARS: usize = 160;
const MAX_TAG_CHARS: usize = 240;
const MAX_PARAM_DESCRIPTION_CHARS: usize = 400;
const TRUNCATION_MARKER: &str = "# ... catalog truncated";

/// One script-callable parameter after Python identifier normalization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamBinding {
    pub python_name: String,
    pub wire_name: String,
    pub required: bool,
    pub type_repr: String,
}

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
        return cap_to_budget(out);
    }
    for tool in catalog.tools() {
        let signature = format!("{}({})", tool.python_name, render_params(tool));
        let description = short_description(&tool.description);
        let note = param_note(tool, 120);
        match (description.is_empty(), note) {
            (true, None) => out.push_str(&format!("{signature}\n")),
            (true, Some(note)) => out.push_str(&format!("{signature} - [{note}]\n")),
            (false, None) => out.push_str(&format!("{signature} - {description}\n")),
            (false, Some(note)) => {
                out.push_str(&format!("{signature} - {description} [{note}]\n"))
            }
        }
    }
    out.push_str("# help(\"name\") shows parameters; search(\"query\", limit=10) ranks tools\n");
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

    let mut ordered: Vec<&CatalogTool> = Vec::with_capacity(catalog.len());
    for tool in catalog.tools() {
        if pinned.iter().any(|name| name == &tool.wire_name) {
            ordered.push(tool);
        }
    }
    for tool in catalog.tools() {
        if !pinned.iter().any(|name| name == &tool.wire_name) {
            ordered.push(tool);
        }
    }
    let lines: Vec<(String, String)> = ordered
        .iter()
        .map(|tool| (tool.wire_name.clone(), signature_line(tool)))
        .collect();

    // Leave room for the omission footer so a truncated catalog still tells
    // the model which tools remain and how to look them up.
    let reserve = 96usize.min(max_bytes / 4);
    let mut included = 0usize;
    for (_, line) in &lines {
        if out.len() + line.len() + 1 + reserve > max_bytes {
            break;
        }
        out.push_str(line);
        out.push('\n');
        included += 1;
    }
    if included < lines.len() {
        let names: Vec<&str> = lines
            .iter()
            .skip(included)
            .map(|(name, _)| name.as_str())
            .collect();
        append_omitted_footer(&mut out, &names, max_bytes);
    }
    if out.len() > max_bytes {
        return truncate_utf8(&out, max_bytes).0;
    }
    out
}

/// Render detailed help for one tool: signature, full description, parameter
/// types/aliases/constraints, and raw `**kwargs` instructions when needed.
pub fn render_tool_help(tool: &CatalogTool) -> String {
    let mut out = String::new();
    out.push_str(&tool_signature(tool));
    out.push('\n');
    let description = tool.description.trim();
    if !description.is_empty() {
        out.push('\n');
        out.push_str(description);
        out.push('\n');
    }

    let bindings = tool_param_bindings(tool);
    let raw = raw_kwarg_names(tool);
    if !bindings.is_empty() || !raw.is_empty() {
        out.push_str("\nParameters:\n");
        for binding in &bindings {
            let annotation = if binding.required {
                binding.type_repr.clone()
            } else {
                optional_type(&binding.type_repr)
            };
            let mut line = format!("- {}: {}", binding.python_name, annotation);
            if binding.required {
                line.push_str(" (required)");
            } else {
                line.push_str(" = None");
            }
            if binding.python_name != binding.wire_name {
                line.push_str(&format!(" [wire name: \"{}\"]", binding.wire_name));
            }
            if let Some(schema) = property_schema(tool, &binding.wire_name) {
                if let Some(summary) = constraint_summary(schema) {
                    line.push(' ');
                    line.push_str(&summary);
                }
            }
            out.push_str(&line);
            out.push('\n');
            if let Some(description) = property_description(tool, &binding.wire_name) {
                append_indented_description(&mut out, description, 4);
            }
        }
        let required_names = tool.required_parameters();
        for wire in &raw {
            let required = required_names.iter().any(|name| *name == wire.as_str());
            let mut line = format!("- raw kwarg \"{wire}\"");
            if required {
                line.push_str(" (required)");
            }
            if let Some(schema) = property_schema(tool, wire) {
                line.push_str(&format!(": {}", python_type(schema)));
                if let Some(summary) = constraint_summary(schema) {
                    line.push(' ');
                    line.push_str(&summary);
                }
            }
            out.push_str(&line);
            out.push('\n');
            if let Some(description) = property_description(tool, wire) {
                append_indented_description(&mut out, description, 4);
            }
        }
        if bindings
            .iter()
            .any(|binding| binding.python_name != binding.wire_name)
            || !raw.is_empty()
        {
            out.push_str(
                "\nPython aliases are translated to wire names automatically. Raw wire keys can be passed as `**{\"key\": value}`.\n",
            );
        }
    }

    if out.len() > MAX_TOOL_HELP_BYTES {
        let (mut cut, _) = truncate_utf8(&out, MAX_TOOL_HELP_BYTES.saturating_sub(24));
        if let Some(index) = cut.rfind('\n') {
            cut.truncate(index + 1);
        }
        cut.push_str("# ... help truncated\n");
        out = cut;
    }
    out
}

/// Render the `ALL_TOOLS` list literal. The mapping keeps the wire name, the
/// Python name, the callable signature, and a short description side by side.
pub fn render_python_all_tools(catalog: &Catalog) -> String {
    let mut out = String::from("ALL_TOOLS = [\n");
    for tool in catalog.tools() {
        out.push_str(&format!(
            "    {{\"name\": {}, \"py_name\": {}, \"signature\": {}, \"description\": {}}},\n",
            json_string(&tool.wire_name),
            json_string(&tool.python_name),
            json_string(&tool_signature(tool)),
            json_string(&short_description(&tool.description)),
        ));
    }
    out.push_str("]\n");
    cap_to_budget(out)
}

/// One-line Python callable signature, e.g. `grep(pattern: str, ...) -> Any`.
/// Oversized schemas are capped per declaration (Codex-style schema budget);
/// `help("name")` still returns the full parameter breakdown.
pub fn tool_signature(tool: &CatalogTool) -> String {
    let signature = format!("{}({}) -> Any", tool.python_name, render_params(tool));
    if signature.len() <= MAX_DECLARATION_BYTES {
        return signature;
    }
    let short_name: String = tool.python_name.chars().take(64).collect();
    let marker = format!("...  # truncated; help(\"{short_name}\")");
    let budget = MAX_DECLARATION_BYTES.saturating_sub(marker.len());
    let (mut cut, _) = truncate_utf8(&signature, budget);
    cut.push_str(&marker);
    cut
}

/// Translated parameter bindings in Python declaration order: required first,
/// then optional, each sorted by wire property name.
pub fn tool_param_bindings(tool: &CatalogTool) -> Vec<ParamBinding> {
    let (names, _) = param_name_map(tool);
    let mut bindings = Vec::new();
    for (wire_names, required) in [
        (tool.required_parameters(), true),
        (tool.optional_parameters(), false),
    ] {
        for wire_name in wire_names {
            let Some(python_name) = names.get(wire_name) else {
                continue;
            };
            let type_repr = property_schema(tool, wire_name)
                .map(python_type)
                .unwrap_or_else(|| "Any".to_string());
            bindings.push(ParamBinding {
                python_name: python_name.clone(),
                wire_name: wire_name.to_string(),
                required,
                type_repr,
            });
        }
    }
    bindings
}

/// Wire property names that could not be given a safe Python alias (for
/// example after an alias collision). They remain callable through `**kwargs`.
pub fn raw_kwarg_names(tool: &CatalogTool) -> Vec<String> {
    param_name_map(tool).1
}

/// Lowercased searchable text for a tool's parameters: Python/wire names,
/// types, descriptions, and raw kwargs.
pub fn tool_param_search_text(tool: &CatalogTool) -> String {
    let mut out = String::new();
    for binding in tool_param_bindings(tool) {
        out.push_str(&binding.python_name);
        out.push(' ');
        if binding.python_name != binding.wire_name {
            out.push_str(&binding.wire_name);
            out.push(' ');
        }
        out.push_str(&binding.type_repr);
        out.push(' ');
        if let Some(description) = property_description(tool, &binding.wire_name) {
            out.push_str(description);
            out.push(' ');
        }
    }
    for wire in raw_kwarg_names(tool) {
        out.push_str(&wire);
        out.push(' ');
        if let Some(description) = property_description(tool, &wire) {
            out.push_str(description);
            out.push(' ');
        }
    }
    out
}

/// Lightweight deterministic ranking for `search()` and `help(topic)`.
///
/// Exact names rank highest, then name prefixes, then token matches across the
/// tool name, parameters, and description. Returns `None` when any query token
/// fails to match so multi-word queries stay selective.
pub fn search_score(
    wire_name: &str,
    python_name: &str,
    description: &str,
    param_text: &str,
    query: &str,
) -> Option<i64> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return Some(0);
    }
    let wire_lower = wire_name.to_ascii_lowercase();
    let python_lower = python_name.to_ascii_lowercase();
    let description_lower = description.to_ascii_lowercase();
    let param_lower = param_text.to_ascii_lowercase();
    let name_tokens = split_terms(&format!("{wire_name} {python_name}"));
    let param_tokens = split_terms(param_text);
    let description_tokens = split_terms(description);
    let query_tokens = split_terms(&query);

    let mut score = 0i64;
    if query == wire_lower || query == python_lower {
        score += 1000;
    } else if wire_lower.starts_with(&query) || python_lower.starts_with(&query) {
        score += 300;
    }

    if query_tokens.is_empty() {
        if wire_lower.contains(&query) || python_lower.contains(&query) {
            return Some(score + 100);
        }
        if param_lower.contains(&query) {
            return Some(score + 40);
        }
        if description_lower.contains(&query) {
            return Some(score + 10);
        }
        return None;
    }

    for token in &query_tokens {
        let mut matched = false;
        if name_tokens.iter().any(|candidate| candidate == token) {
            score += 120;
            matched = true;
        }
        let name_partial = token.len() >= 2
            && (name_tokens
                .iter()
                .any(|candidate| candidate.contains(token.as_str()))
                || (token.len() >= 3
                    && name_tokens
                        .iter()
                        .any(|candidate| token.starts_with(candidate.as_str())))
                || wire_lower.contains(token.as_str())
                || python_lower.contains(token.as_str()));
        if name_partial {
            score += 60;
            matched = true;
        }
        if !matched {
            if param_tokens.iter().any(|candidate| candidate == token) {
                score += 40;
                matched = true;
            } else if token.len() >= 2
                && (param_tokens
                    .iter()
                    .any(|candidate| candidate.contains(token.as_str()))
                    || (token.len() >= 3
                        && param_tokens
                            .iter()
                            .any(|candidate| token.starts_with(candidate.as_str()))))
            {
                score += 20;
                matched = true;
            }
        }
        if !matched {
            if description_tokens.iter().any(|candidate| candidate == token) {
                score += 12;
                matched = true;
            } else if token.len() >= 2
                && (description_lower.contains(token.as_str())
                    || (token.len() >= 3
                        && description_tokens
                            .iter()
                            .any(|candidate| token.starts_with(candidate.as_str()))))
            {
                score += 6;
                matched = true;
            }
        }
        if !matched {
            return None;
        }
    }

    if description_lower.contains(&query)
        || param_lower.contains(&query)
        || wire_lower.contains(&query)
        || python_lower.contains(&query)
    {
        score += 8;
    }
    Some(score)
}

/// One searchable tool entry for [`bm25_search`].
#[derive(Debug, Clone, Copy)]
pub struct SearchDoc<'a> {
    pub wire_name: &'a str,
    pub python_name: &'a str,
    pub description: &'a str,
    pub param_text: &'a str,
}

/// BM25 ranking for `search()` and `help(topic)`.
pub fn bm25_search(docs: &[SearchDoc<'_>], query: &str) -> Vec<(usize, f64)> {
    let query = query.trim().to_ascii_lowercase();
    if docs.is_empty() {
        return Vec::new();
    }
    if query.is_empty() {
        return (0..docs.len()).map(|index| (index, 0.0)).collect();
    }
    let query_tokens = split_terms(&query);
    let mut names: Vec<Vec<String>> = Vec::with_capacity(docs.len());
    let mut others: Vec<Vec<String>> = Vec::with_capacity(docs.len());
    let mut total_len = 0usize;
    for doc in docs {
        let name = split_terms(&format!("{} {}", doc.wire_name, doc.python_name));
        let other = split_terms(&format!("{} {}", doc.param_text, doc.description));
        total_len += name.len() * 2 + other.len();
        names.push(name);
        others.push(other);
    }
    let avg_len = (total_len as f64 / docs.len() as f64).max(1.0);
    let mut df = vec![0usize; query_tokens.len()];
    let mut matched: Vec<(usize, Vec<f64>)> = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let other = match others.get(index) {
            Some(other) => other,
            None => continue,
        };
        let mut freqs = Vec::with_capacity(query_tokens.len());
        let mut all = true;
        for (qi, token) in query_tokens.iter().enumerate() {
            let name_hits = name
                .iter()
                .filter(|term| term_matches(term.as_str(), token.as_str()))
                .count();
            let other_hits = other
                .iter()
                .filter(|term| term_matches(term.as_str(), token.as_str()))
                .count();
            let tf = (name_hits as f64) * 2.0 + other_hits as f64;
            if tf > 0.0 {
                if let Some(slot) = df.get_mut(qi) {
                    *slot += 1;
                }
            } else {
                all = false;
            }
            freqs.push(tf);
        }
        if all {
            matched.push((index, freqs));
        }
    }
    let mut ranked: Vec<(usize, f64)> = Vec::new();
    for (index, freqs) in matched {
        let Some(doc) = docs.get(index) else {
            continue;
        };
        let doc_len = (names.get(index).map(Vec::len).unwrap_or(0) * 2
            + others.get(index).map(Vec::len).unwrap_or(0))
        .max(1) as f64;
        let wire_lower = doc.wire_name.to_ascii_lowercase();
        let python_lower = doc.python_name.to_ascii_lowercase();
        let mut score = 0.0;
        if query == wire_lower || query == python_lower {
            score += 1000.0;
        } else if wire_lower.starts_with(&query) || python_lower.starts_with(&query) {
            score += 300.0;
        }
        let n = docs.len() as f64;
        let norm = 0.25 + 0.75 * (doc_len / avg_len);
        for (qi, tf) in freqs.iter().enumerate() {
            if *tf == 0.0 {
                continue;
            }
            let dfi = df.get(qi).copied().unwrap_or(0) as f64;
            let idf = (1.0 + (n - dfi + 0.5) / (dfi + 0.5)).ln();
            score += idf * tf * 2.2 / (tf + 1.2 * norm);
        }
        ranked.push((index, score));
    }
    ranked.sort_by(|left, right| {
        right.1.total_cmp(&left.1).then_with(|| {
            let left_name = docs.get(left.0).map(|doc| doc.wire_name).unwrap_or("");
            let right_name = docs.get(right.0).map(|doc| doc.wire_name).unwrap_or("");
            left_name.cmp(right_name)
        })
    });
    ranked
}

fn term_matches(term: &str, query_token: &str) -> bool {
    if term == query_token {
        return true;
    }
    if query_token.len() >= 3 && term.starts_with(query_token) {
        return true;
    }
    if term.len() >= 2 && query_token.len() >= 3 && query_token.starts_with(term) {
        return true;
    }
    query_token.len() >= 2 && term.contains(query_token)
}

fn header(catalog: &Catalog) -> String {
    format!(
        "# codemode catalog {RENDERER_VERSION} (digest: {})\n",
        catalog.digest()
    )
}

/// Map each schema property to a unique Python parameter name. Valid
/// identifiers keep their names; non-identifiers and keywords get a normalized
/// alias (for example `-i` -> `_i`). Collisions fall back to raw `**kwargs`.
fn param_name_map(tool: &CatalogTool) -> (BTreeMap<String, String>, Vec<String>) {
    let Some(properties) = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
    else {
        return (BTreeMap::new(), Vec::new());
    };
    let mut keys: Vec<&String> = properties.keys().collect();
    keys.sort_unstable();
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut raw: Vec<String> = Vec::new();

    for key in &keys {
        let key = key.as_str();
        if is_python_identifier(key) && !is_python_keyword(key) {
            used.insert(key.to_string());
            names.insert(key.to_string(), key.to_string());
        }
    }
    for key in &keys {
        let key = key.as_str();
        if names.contains_key(key) {
            continue;
        }
        let alias = python_identifier(key);
        if used.insert(alias.clone()) {
            names.insert(key.to_string(), alias);
        } else {
            raw.push(key.to_string());
        }
    }
    (names, raw)
}

fn append_omitted_footer(out: &mut String, names: &[&str], max_bytes: usize) {
    let budget = max_bytes.saturating_sub(out.len());
    if budget == 0 || names.is_empty() {
        return;
    }
    let prefix = format!("# ... {} more: ", names.len());
    let suffix = "; help(\"name\") / search(\"query\")\n";
    let full = format!("{prefix}{}{suffix}", names.join(", "));
    if full.len() <= budget {
        out.push_str(&full);
        return;
    }
    let tail = format!("...{suffix}");
    if prefix.len() + tail.len() <= budget {
        let available = budget - prefix.len() - tail.len();
        let mut selected = String::new();
        for name in names {
            let separator = if selected.is_empty() { "" } else { ", " };
            if selected.len() + separator.len() + name.len() > available {
                break;
            }
            selected.push_str(separator);
            selected.push_str(name);
        }
        if !selected.is_empty() {
            out.push_str(&prefix);
            out.push_str(&selected);
            out.push_str(&tail);
            return;
        }
    }
    let minimal = format!("# ... {} more tools\n", names.len());
    if minimal.len() <= budget {
        out.push_str(&minimal);
    } else {
        let short = format!("# ... {} more\n", names.len());
        if short.len() <= budget {
            out.push_str(&short);
        }
    }
}

fn render_params(tool: &CatalogTool) -> String {
    let bindings = tool_param_bindings(tool);
    let raw = raw_kwarg_names(tool);
    let mut params = Vec::with_capacity(bindings.len() + 1);
    for binding in bindings.iter().filter(|binding| binding.required) {
        params.push(format!("{}: {}", binding.python_name, binding.type_repr));
    }
    for binding in bindings.iter().filter(|binding| !binding.required) {
        params.push(format!(
            "{}: {} = None",
            binding.python_name,
            optional_type(&binding.type_repr)
        ));
    }
    if !raw.is_empty() {
        params.push("**kwargs".to_string());
    }
    params.join(", ")
}

fn signature_line(tool: &CatalogTool) -> String {
    let signature = tool_signature(tool);
    let description = short_description(&tool.description);
    let note = param_note(tool, 120);
    match (description.is_empty(), note) {
        (true, None) => signature,
        (true, Some(note)) => format!("{signature}  # [{note}]"),
        (false, None) => format!("{signature}  # {description}"),
        (false, Some(note)) => format!("{signature}  # {description} [{note}]"),
    }
}

fn param_note(tool: &CatalogTool, max_chars: usize) -> Option<String> {
    let bindings = tool_param_bindings(tool);
    let aliases: Vec<String> = bindings
        .iter()
        .filter(|binding| binding.python_name != binding.wire_name)
        .map(|binding| format!("{}=\"{}\"", binding.python_name, binding.wire_name))
        .collect();
    let raw = raw_kwarg_names(tool);
    let mut parts = Vec::new();
    if !aliases.is_empty() {
        parts.push(format!("aliases: {}", aliases.join(", ")));
    }
    if !raw.is_empty() {
        let quoted: Vec<String> = raw.iter().map(|name| format!("\"{name}\"")).collect();
        parts.push(format!("raw kwargs: {}", quoted.join(", ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(truncate_chars(&parts.join("; "), max_chars))
    }
}

fn optional_type(ty: &str) -> String {
    if ty.split(" | ").any(|part| part == "None") {
        ty.to_string()
    } else {
        format!("{ty} | None")
    }
}

fn property_schema<'a>(tool: &'a CatalogTool, name: &str) -> Option<&'a Value> {
    tool.input_schema
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|properties| properties.get(name))
}

fn property_description<'a>(tool: &'a CatalogTool, name: &str) -> Option<&'a str> {
    property_schema(tool, name)
        .and_then(|schema| schema.get("description"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty())
}

fn append_indented_description(out: &mut String, description: &str, indent: usize) {
    let pad = " ".repeat(indent);
    for line in description.lines().take(12) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        out.push_str(&pad);
        out.push_str(&truncate_chars(line, MAX_PARAM_DESCRIPTION_CHARS));
        out.push('\n');
    }
}

fn constraint_summary(schema: &Value) -> Option<String> {
    let schema = schema.as_object()?;
    let mut parts = Vec::new();
    for key in [
        "enum",
        "default",
        "minimum",
        "maximum",
        "minLength",
        "maxLength",
        "pattern",
        "format",
    ] {
        if let Some(value) = schema.get(key) {
            parts.push(format!("@{key} {}", compact_json(value)));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("[{}]", parts.join(" ")))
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
    let bindings = tool_param_bindings(tool);
    let mut tags = Vec::new();
    for binding in &bindings {
        if binding.python_name != binding.wire_name {
            tags.push(format!(
                "# @alias {} -> \"{}\"",
                binding.python_name, binding.wire_name
            ));
        }
    }
    for wire in raw_kwarg_names(tool) {
        tags.push(format!("# @raw_kwarg \"{wire}\""));
    }
    for binding in &bindings {
        let Some(schema) = property_schema(tool, &binding.wire_name).and_then(Value::as_object)
        else {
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
        let mut parts = vec![format!("# @param {}", binding.python_name)];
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

fn split_terms(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase()
                && current
                    .chars()
                    .last()
                    .is_some_and(|previous| previous.is_ascii_lowercase())
            {
                terms.push(std::mem::take(&mut current));
            }
            current.push(ch.to_ascii_lowercase());
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    terms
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

    fn grep_with_flags() -> CatalogTool {
        CatalogTool::new(
            "grep",
            "Search file contents.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Regular expression pattern to search for."
                    },
                    "glob": {"type": "string"},
                    "-A": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Lines to show after each match."
                    },
                    "-i": {
                        "type": "boolean",
                        "description": "Case insensitive search."
                    }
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
    fn non_identifier_parameters_get_python_aliases() {
        let rendered = render_python_stubs(&catalog(vec![grep_with_flags()]));
        assert!(rendered.contains(
            "def grep(pattern: str, _A: int | None = None, _i: bool | None = None, glob: str | None = None) -> Any: ..."
        ));
        assert!(rendered.contains("# @alias _A -> \"-A\""));
        assert!(rendered.contains("# @alias _i -> \"-i\""));
        assert!(!rendered.contains("**kwargs"));
    }

    #[test]
    fn alias_collisions_fall_back_to_raw_kwargs() {
        let tool = CatalogTool::new(
            "foo",
            "Foo.",
            json!({
                "type": "object",
                "properties": {
                    "_i": {"type": "string"},
                    "-i": {"type": "boolean"}
                },
                "required": ["_i"]
            }),
            true,
        );
        let rendered = render_python_stubs(&catalog(vec![tool]));
        assert!(rendered.contains("def foo(_i: str, **kwargs) -> Any: ..."));
        assert!(rendered.contains("# @raw_kwarg \"-i\""));
    }

    #[test]
    fn help_is_one_line_per_tool() {
        let help = render_help(&catalog(vec![read_file(), grep()]));
        assert!(help.contains("# codemode catalog v4 (digest: "));
        assert!(help.contains(
            "grep(pattern: str, glob: str | None = None, path: str | None = None) - Search file contents."
        ));
        assert!(help.contains(
            "read_file(target_file: str, limit: int | None = None, offset: int | None = None) - Read a file from the workspace."
        ));
        assert!(help.contains("help(\"name\") shows parameters"));
    }

    #[test]
    fn tool_help_includes_parameter_details_and_alias_mapping() {
        let help = render_tool_help(&grep_with_flags());
        assert!(help.contains("grep(pattern: str, _A: int | None = None, _i: bool | None = None, glob: str | None = None) -> Any"));
        assert!(help.contains("Search file contents."));
        assert!(help.contains("- pattern: str (required)"));
        assert!(help.contains("Regular expression pattern to search for."));
        assert!(help.contains("- _i: bool | None = None [wire name: \"-i\"]"));
        assert!(help.contains("Case insensitive search."));
        assert!(help.contains("- _A: int | None = None [wire name: \"-A\"] [@minimum 0]"));
        assert!(help.contains("Python aliases are translated to wire names automatically"));
    }

    #[test]
    fn search_scores_names_parameters_and_descriptions() {
        let name_exact = search_score("read_file", "read_file", "Read a file.", "", "read_file")
            .expect("exact name");
        let description = search_score(
            "grep",
            "grep",
            "Search file contents.",
            "pattern str -i bool Case insensitive search.",
            "case insensitive",
        )
        .expect("parameter description");
        let parameter = search_score(
            "grep",
            "grep",
            "Search file contents.",
            "pattern str -i bool Case insensitive search.",
            "-i",
        )
        .expect("parameter name");
        assert!(name_exact > description);
        assert!(parameter > 0);
        assert!(description > 0);
        let plural = search_score("read_file", "read_file", "Read a file.", "", "read files")
            .expect("plural token");
        assert!(plural > 0);
        assert!(search_score("grep", "grep", "Search file contents.", "", "zzzz").is_none());
    }

    #[test]
    fn all_tools_lists_wire_python_and_signature_names() {
        let rendered = render_python_all_tools(&catalog(vec![read_file()]));
        assert!(rendered.starts_with("ALL_TOOLS = [\n"));
        assert!(rendered.contains(
            "{\"name\": \"read_file\", \"py_name\": \"read_file\", \"signature\": \"read_file(target_file: str, limit: int | None = None, offset: int | None = None) -> Any\", \"description\": \"Read a file from the workspace.\"}"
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
        assert!(prompt.starts_with("# codemode catalog v4 (digest: "));
        let read_at = prompt.find("read_file(").expect("read_file line");
        let grep_at = prompt.find("grep(").expect("grep line");
        assert!(read_at < grep_at, "{prompt}");
        assert!(prompt.contains("read_file(target_file: str"), "{prompt}");

        let tiny = render_catalog_prompt(&catalog, &["read_file".to_string()], 120);
        assert!(tiny.len() <= 120);
    }

    #[test]
    fn omitted_tools_footer_lists_remaining_names_within_budget() {
        let tools: Vec<CatalogTool> = (0..6)
            .map(|index| {
                CatalogTool::new(
                    format!("t{index}"),
                    format!("Tool {index}."),
                    json!({"type": "object", "properties": {}}),
                    true,
                )
            })
            .collect();
        let catalog = catalog(tools);
        let prompt = render_catalog_prompt(&catalog, &[], 260);
        assert!(prompt.len() <= 260, "{prompt}");
        assert!(prompt.contains("more:"), "{prompt}");
        assert!(prompt.contains("help(\"name\")"), "{prompt}");
        assert!(prompt.contains("t4") || prompt.contains("t5"), "{prompt}");
    }

    #[test]
    fn catalog_prompt_notes_aliases_for_flag_parameters() {
        let prompt = render_catalog_prompt(&catalog(vec![grep_with_flags()]), &[], 4096);
        assert!(prompt.contains("_i: bool | None = None"), "{prompt}");
        assert!(prompt.contains("aliases: _A=\"-A\", _i=\"-i\""), "{prompt}");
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

    #[test]
    fn bm25_search_prefers_exact_names_and_keeps_multi_token_queries_selective() {
        let docs = [
            SearchDoc {
                wire_name: "read_file",
                python_name: "read_file",
                description: "Read a file from the workspace.",
                param_text: "target file str limit int",
            },
            SearchDoc {
                wire_name: "grep",
                python_name: "grep",
                description: "Search file contents.",
                param_text: "pattern str -i bool Case insensitive search.",
            },
            SearchDoc {
                wire_name: "search_replace",
                python_name: "search_replace",
                description: "Edit a file.",
                param_text: "file path str old string str new string str",
            },
        ];
        let exact = bm25_search(&docs, "search_replace");
        assert_eq!(exact.first().map(|(index, _)| *index), Some(2));
        let selective = bm25_search(&docs, "case insensitive");
        assert_eq!(selective.len(), 1);
        assert_eq!(selective.first().map(|(index, _)| *index), Some(1));
        assert_eq!(bm25_search(&docs, "zzzz").len(), 0);
        assert!(!bm25_search(&docs, "files").is_empty());
        assert_eq!(bm25_search(&docs, "").len(), 3);
    }

    #[test]
    fn oversized_tool_signature_is_capped_and_points_to_help() {
        let mut properties = serde_json::Map::new();
        for index in 0..200 {
            properties.insert(
                format!("parameter_name_{index:03}"),
                json!({"type": "string"}),
            );
        }
        let tool = CatalogTool::new(
            "huge",
            "Huge tool.",
            json!({"type": "object", "properties": properties}),
            true,
        );
        let signature = tool_signature(&tool);
        assert!(signature.len() <= MAX_DECLARATION_BYTES);
        assert!(signature.contains("truncated"), "{signature}");
        assert!(signature.contains("help(\"huge\")"), "{signature}");
    }
}
