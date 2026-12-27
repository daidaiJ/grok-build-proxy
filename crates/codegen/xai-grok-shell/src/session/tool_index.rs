//! Builds a BM25 index over registered MCP tools and searches it.
//! The index is rebuilt on each search call (sub-millisecond for tens to low hundreds of tools).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;

use bm25::{Language, SearchEngineBuilder};
use xai_grok_tools::types::tool_index::{
    McpServerStatusFacts, SearchSnapshot, ServerSummary, TOOL_SEARCH_MAX_SELECT_NAMES,
    ToolSearchIndex, ToolSearchRequest, ToolSearchResult, parse_select_query,
};

use super::mcp_servers::MCP_TOOL_NAME_DELIMITER;

/// LOCAL(token-economy): built-in tools that stay out of the per-request declaration and are
/// declared on demand through `search_tool` / `use_tool`.
///
/// Zero calls in a 30-day window (112 sessions, ~9k tool calls). `scheduler_*` was deferred on
/// 2026-11-14 and restored on 2026-12-12: `/loop` is a first-class command whose instruction
/// calls `scheduler_create` directly, so deferring the tools made the command unusable.
/// The list is static so the declared tool surface stays byte-identical across turns; removing
/// a name restores that tool as a direct declaration.
pub(crate) const DEFERRED_BUILTIN_TOOLS: &[&str] = &[
    "workflow",
    "reference_to_video",
    "send_feedback",
    "lsp",
    "image_gen",
    "image_edit",
    "image_to_video",
];

/// Snapshot entries for deferred built-ins, using the same shape as MCP tools so the BM25 index
/// can search both with one corpus. `server_name` is the fixed search group shown to the model.
pub(crate) fn deferred_builtin_metadata(
    defs: &[xai_grok_sampling_types::ToolDefinition],
) -> Vec<ToolMetadata> {
    defs.iter()
        .filter(|def| DEFERRED_BUILTIN_TOOLS.contains(&def.function.name.as_str()))
        .map(|def| ToolMetadata {
            qualified_name: def.function.name.clone(),
            server_name: "built-in".to_string(),
            tool_name: def.function.name.clone(),
            description: def.function.description.clone().unwrap_or_default(),
            parameters: extract_parameter_names(&def.function.parameters),
            input_schema: def.function.parameters.clone(),
        })
        .collect()
}

/// Handles `__` (qualified-name delimiter), `_` (snake_case), `-` (kebab-case), and camelCase / PascalCase boundaries.
fn split_identifier(s: &str) -> Vec<&str> {
    let mut words: Vec<&str> = Vec::new();
    for part in s
        .split("__")
        .flat_map(|p| p.split('_'))
        .flat_map(|p| p.split('-'))
    {
        if part.is_empty() {
            continue;
        }
        // Split on camelCase boundaries: a lowercase to uppercase transition
        let bytes = part.as_bytes();
        let mut start = 0;
        for i in 1..bytes.len() {
            let Some(prev) = i.checked_sub(1).and_then(|j| bytes.get(j)) else {
                continue;
            };
            let Some(cur) = bytes.get(i) else {
                break;
            };
            if prev.is_ascii_lowercase() && cur.is_ascii_uppercase() {
                if let Some(word) = part.get(start..i) {
                    words.push(word);
                }
                start = i;
            }
        }
        if let Some(word) = part.get(start..) {
            words.push(word);
        }
    }
    words
}

/// If the query contains `__`, `_`, `-`, or camelCase, the split components are appended so BM25 can match on individual parts.
/// Plain natural-language queries pass through unchanged.
fn normalize_query(query: &str) -> String {
    let needs_split = query.contains("__")
        || query.contains('_')
        || query.contains('-')
        || query.as_bytes().windows(2).any(|w| {
            let [a, b] = w else {
                return false;
            };
            a.is_ascii_lowercase() && b.is_ascii_uppercase()
        });
    if !needs_split {
        return query.to_owned();
    }
    let extra: Vec<&str> = query
        .split_whitespace()
        .flat_map(split_identifier)
        .collect();
    if extra.is_empty() {
        return query.to_owned();
    }
    format!("{query} {}", extra.join(" "))
}

fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2EBEF
            | 0x2F800..=0x2FA1F
            | 0x30000..=0x323AF
    )
}

fn contains_han(text: &str) -> bool {
    text.chars().any(is_han)
}

/// Tokenizer used for Chinese/mixed-script queries: ASCII identifiers are split and lowercased,
/// while Han runs emit single characters and adjacent bigrams (no dictionary needed).
fn tokenize_bilingual(text: &str) -> Vec<String> {
    fn flush_word(word: &mut String, tokens: &mut Vec<String>) {
        if word.is_empty() {
            return;
        }
        for part in split_identifier(word.as_str()) {
            let lower = part.to_lowercase();
            if !lower.is_empty() {
                tokens.push(lower);
            }
        }
        word.clear();
    }

    fn flush_han(han: &mut Vec<char>, tokens: &mut Vec<String>) {
        if han.is_empty() {
            return;
        }
        for &ch in han.iter() {
            tokens.push(ch.to_string());
        }
        for pair in han.windows(2) {
            tokens.push(format!("{}{}", pair[0], pair[1]));
        }
        han.clear();
    }

    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut han = Vec::new();
    for ch in text.chars() {
        if is_han(ch) {
            flush_word(&mut word, &mut tokens);
            han.push(ch);
        } else if ch.is_alphanumeric() {
            flush_han(&mut han, &mut tokens);
            word.push(ch);
        } else {
            flush_word(&mut word, &mut tokens);
            flush_han(&mut han, &mut tokens);
        }
    }
    flush_word(&mut word, &mut tokens);
    flush_han(&mut han, &mut tokens);
    tokens
}

/// BM25 over [`tokenize_bilingual`], used when the query contains Han characters.
/// The English path keeps the `bm25` crate's tokenizer/stemmer behavior unchanged.
fn bilingual_bm25_scores(tools: &[ToolMetadata], pool: &[usize], query: &str) -> Vec<(usize, f32)> {
    let mut query_tokens = tokenize_bilingual(query);
    query_tokens.sort();
    query_tokens.dedup();
    if query_tokens.is_empty() || pool.is_empty() {
        return Vec::new();
    }

    let docs: Vec<(usize, Vec<String>)> = pool
        .iter()
        .map(|&index| (index, tokenize_bilingual(&tools[index].to_document())))
        .collect();
    let doc_count = docs.len() as f32;
    let total_len: usize = docs.iter().map(|(_, tokens)| tokens.len()).sum();
    let avg_len = (total_len as f32 / doc_count).max(1.0);

    let mut doc_freq: HashMap<&str, usize> = HashMap::new();
    for (_, tokens) in &docs {
        let unique: HashSet<&str> = tokens.iter().map(String::as_str).collect();
        for token in unique {
            *doc_freq.entry(token).or_insert(0) += 1;
        }
    }

    const K1: f32 = 1.5;
    const B: f32 = 0.75;
    let mut scored: Vec<(usize, f32)> = Vec::new();
    for (index, tokens) in &docs {
        let mut term_freq: HashMap<&str, usize> = HashMap::new();
        for token in tokens {
            *term_freq.entry(token.as_str()).or_insert(0) += 1;
        }
        let doc_len = tokens.len() as f32;
        let mut score = 0.0f32;
        for query_token in &query_tokens {
            let frequency = term_freq.get(query_token.as_str()).copied().unwrap_or(0) as f32;
            if frequency == 0.0 {
                continue;
            }
            let frequency_in_docs = doc_freq.get(query_token.as_str()).copied().unwrap_or(0) as f32;
            let idf =
                (1.0 + (doc_count - frequency_in_docs + 0.5) / (frequency_in_docs + 0.5)).ln();
            let denominator = frequency + K1 * (1.0 - B + B * doc_len / avg_len);
            score += idf * (frequency * (K1 + 1.0) / denominator);
        }
        if score > 0.0 {
            scored.push((*index, score));
        }
    }
    scored
}

fn tool_name_matches(tool: &ToolMetadata, wanted_lower: &str) -> bool {
    let qualified = tool.qualified_name.to_lowercase();
    let bare = tool.tool_name.to_lowercase();
    if qualified == wanted_lower || bare == wanted_lower {
        return true;
    }
    match wanted_lower.strip_prefix("mcp__") {
        Some(stripped) => qualified == stripped || bare == stripped,
        None => false,
    }
}

fn regex_matches_tool(regex: &regex::Regex, tool: &ToolMetadata) -> bool {
    if regex.is_match(&tool.server_name)
        || regex.is_match(&tool.qualified_name)
        || regex.is_match(&tool.tool_name)
        || regex.is_match(&tool.description)
        || tool.parameters.iter().any(|param| regex.is_match(param))
    {
        return true;
    }
    serde_json::to_string(&tool.input_schema)
        .map(|schema| regex.is_match(&schema))
        .unwrap_or(false)
}

fn namespace_matches(server_name: &str, namespace: &str) -> bool {
    let server = server_name.to_lowercase();
    let namespace = namespace.to_lowercase();
    server == namespace || server.starts_with(&namespace)
}

/// `mcp__<server>` lists one server's tools; returns the server segment.
fn mcp_server_query(query: &str) -> Option<&str> {
    let trimmed = query.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() <= 5 || !bytes[..5].eq_ignore_ascii_case(b"mcp__") {
        return None;
    }
    let rest = trimmed.get(5..)?;
    let server = rest.split("__").next().unwrap_or(rest).trim();
    (!server.is_empty()).then_some(server)
}

fn sort_ranked_by_score(tools: &[ToolMetadata], ranked: &mut [(usize, f32)]) {
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| tools[a.0].qualified_name.cmp(&tools[b.0].qualified_name))
            .then_with(|| tools[a.0].server_name.cmp(&tools[b.0].server_name))
    });
}

fn sort_ranked_by_name(tools: &[ToolMetadata], ranked: &mut [(usize, f32)]) {
    ranked.sort_by(|a, b| {
        tools[a.0]
            .qualified_name
            .cmp(&tools[b.0].qualified_name)
            .then_with(|| tools[a.0].server_name.cmp(&tools[b.0].server_name))
    });
}

/// Metadata for a single MCP tool, used to build BM25 documents.
#[derive(Debug, Clone)]
pub(crate) struct ToolMetadata {
    /// Canonical name (e.g., `"linear__save_issue"` or a managed gateway `{connector_id}__{tool_id}`).
    pub qualified_name: String,
    /// Server, source, or grouping name (e.g., `"linear"`).
    pub server_name: String,
    /// Search/display tool name.
    pub tool_name: String,
    pub description: String,
    /// Parameter names from input schema.
    pub parameters: Vec<String>,
    /// Full JSON Schema for the tool's input parameters.
    pub input_schema: serde_json::Value,
}

impl ToolMetadata {
    /// The document text is `{server_name} {tool_name} {description} {parameter_names}`.
    /// The server, tool, and parameter names are also split into component words (snake_case, camelCase, kebab-case) and appended.
    /// Exact canonical-name lookup is handled before BM25 ranking.
    fn to_document(&self) -> String {
        let params = self.parameters.join(" ");
        let doc = format!(
            "{} {} {} {}",
            self.server_name, self.tool_name, self.description, params
        );
        // Decompose identifiers into component words so BM25 can match individual parts
        // e.g. "SearchDashboards" becomes "Search Dashboards", "grafana-ai" becomes "grafana ai".
        let extra: String = [self.server_name.as_str(), self.tool_name.as_str()]
            .iter()
            .flat_map(|s| split_identifier(s))
            .chain(self.parameters.iter().flat_map(|p| split_identifier(p)))
            .collect::<Vec<_>>()
            .join(" ");
        format!("{doc} {extra}")
    }
}

/// Per-server metadata (name and optional description from the MCP initialize handshake's `instructions` field).
/// Tool count is derived from `ToolMetadataSnapshot::tools` at read time.
/// Disabled tools are unregistered from the bridge before the snapshot is rebuilt, so the count never includes them.
#[derive(Debug, Clone)]
pub(crate) struct ServerMetadata {
    pub name: String,
    pub description: Option<String>,
}

/// A snapshot of MCP tool metadata, shared between the session and the search index.
///
/// Updated when MCP tools are registered or re-initialized.
#[derive(Debug, Clone, Default)]
pub(crate) struct ToolMetadataSnapshot {
    pub tools: Vec<ToolMetadata>,
    pub servers: Vec<ServerMetadata>,
    pub mcp_initialized: bool,
    /// Built-ins that are only declared on demand. Kept outside `tools` so MCP refreshes, which
    /// replace the MCP tool list wholesale, never drop them.
    pub deferred_builtins: Vec<ToolMetadata>,
    /// Per-server MCP availability facts (pending / needs auth / failed) captured when the
    /// snapshot was refreshed.
    pub mcp_status: McpServerStatusFacts,
}

/// Holds a shared snapshot of MCP tool metadata behind a `std::sync::Mutex`.
/// The lock is held only to clone the snapshot (fast, no I/O).
/// `search_snapshot()` is a sync trait method called from async context.
pub(crate) struct Bm25ToolSearchIndex {
    snapshot: Arc<Mutex<ToolMetadataSnapshot>>,
}

impl Bm25ToolSearchIndex {
    pub(crate) fn new(snapshot: Arc<Mutex<ToolMetadataSnapshot>>) -> Self {
        Self { snapshot }
    }
}

impl ToolSearchIndex for Bm25ToolSearchIndex {
    fn search_snapshot(&self, query: &str, limit: usize) -> SearchSnapshot {
        self.search_request(&ToolSearchRequest {
            query: query.to_string(),
            regex: None,
            namespace: None,
            limit: limit.max(1),
            offset: 0,
        })
    }

    fn search_request(&self, request: &ToolSearchRequest) -> SearchSnapshot {
        let snapshot = self.snapshot.lock().unwrap().clone();

        let is_ready = snapshot.mcp_initialized;
        let mcp_status = snapshot.mcp_status;
        let mut tools = snapshot.tools;
        tools.extend(snapshot.deferred_builtins);
        let total_hidden_tools = tools.len();

        let empty = |total_matches: usize, next_offset: Option<usize>| SearchSnapshot {
            results: Vec::new(),
            total_hidden_tools,
            is_ready,
            mcp_status: mcp_status.clone(),
            total_matches,
            next_offset,
        };

        if tools.is_empty() {
            return empty(0, None);
        }

        let query = request.query.trim();
        let limit = request.limit.max(1);
        let offset = request.offset;
        let namespace = request
            .namespace
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let regex_pattern = request
            .regex
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let compiled_regex = match regex_pattern {
            Some(pattern) => match regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
            {
                Ok(regex) => Some(regex),
                Err(_) => return empty(0, None),
            },
            None => None,
        };

        // Hard filters: namespace (exact or prefix on the server name) and regex.
        let pool: Vec<usize> = (0..tools.len())
            .filter(|&index| {
                namespace
                    .is_none_or(|namespace| namespace_matches(&tools[index].server_name, namespace))
            })
            .filter(|&index| {
                compiled_regex
                    .as_ref()
                    .is_none_or(|regex| regex_matches_tool(regex, &tools[index]))
            })
            .collect();

        // Ranked indices -> paginated results + metadata. Callers order `ranked` as needed.
        let make_results = |ranked: Vec<(usize, f32)>| -> SearchSnapshot {
            let total_matches = ranked.len();
            let page: Vec<ToolSearchResult> = ranked
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(index, score)| ToolSearchResult {
                    tool_name: tools[index].qualified_name.clone(),
                    server_name: tools[index].server_name.clone(),
                    description: tools[index].description.clone(),
                    score,
                    parameters: tools[index].parameters.clone(),
                    input_schema: tools[index].input_schema.clone(),
                })
                .collect();
            let consumed = offset.saturating_add(page.len());
            SearchSnapshot {
                results: page,
                total_hidden_tools,
                is_ready,
                mcp_status: mcp_status.clone(),
                total_matches,
                next_offset: (consumed < total_matches).then_some(consumed),
            }
        };

        // `select:name[,name...]` — exact loads in requested order, deduplicated.
        if let Some(names) = parse_select_query(query) {
            let mut seen: HashSet<usize> = HashSet::new();
            let mut selected: Vec<(usize, f32)> = Vec::new();
            for name in names.into_iter().take(TOOL_SEARCH_MAX_SELECT_NAMES) {
                let wanted_lower = name.to_lowercase();
                let found = pool
                    .iter()
                    .copied()
                    .find(|&index| tool_name_matches(&tools[index], &wanted_lower));
                if let Some(index) = found {
                    if seen.insert(index) {
                        selected.push((index, 1.0));
                    }
                }
            }
            return make_results(selected);
        }

        // Fast path: exact match on qualified name or bare tool name.
        // When the model already knows the tool name (e.g. "grafana-ai__SearchDashboards" or "SearchDashboards"), skip BM25 entirely.
        if !query.is_empty() {
            let query_lower = query.to_lowercase();
            if let Some(index) = pool
                .iter()
                .copied()
                .find(|&index| tool_name_matches(&tools[index], &query_lower))
            {
                return make_results(vec![(index, 1.0)]);
            }
        }

        // `mcp__<server>` — list the tools exposed by one MCP server.
        if let Some(server) = mcp_server_query(query) {
            let server_lower = server.to_lowercase();
            let mcp_prefix = format!("mcp__{server_lower}__");
            let mut listed: Vec<(usize, f32)> = pool
                .iter()
                .copied()
                .filter(|&index| {
                    let tool = &tools[index];
                    tool.server_name.to_lowercase() == server_lower
                        || tool.qualified_name.to_lowercase().starts_with(&mcp_prefix)
                })
                .map(|index| (index, 1.0))
                .collect();
            if !listed.is_empty() {
                sort_ranked_by_name(&tools, &mut listed);
                return make_results(listed);
            }
        }

        // Empty query with only filters: list the filtered pool.
        if query.is_empty() {
            if regex_pattern.is_none() && namespace.is_none() {
                return empty(0, None);
            }
            let mut listed: Vec<(usize, f32)> = pool.iter().map(|&index| (index, 1.0)).collect();
            sort_ranked_by_name(&tools, &mut listed);
            return make_results(listed);
        }

        // BM25 keyword search. Chinese/mixed-script queries use the bilingual tokenizer;
        // English queries keep the default bm25 tokenizer.
        let mut ranked: Vec<(usize, f32)> = if contains_han(query) {
            bilingual_bm25_scores(&tools, &pool, query)
        } else {
            if pool.is_empty() {
                return empty(0, None);
            }
            let documents: Vec<String> = pool
                .iter()
                .map(|&index| tools[index].to_document())
                .collect();
            let search_engine =
                SearchEngineBuilder::<u32>::with_corpus(Language::English, documents).build();
            let normalized = normalize_query(query);
            search_engine
                .search(&normalized, None::<usize>)
                .into_iter()
                .filter_map(|result| {
                    let position = result.document.id as usize;
                    let index = *pool.get(position)?;
                    Some((index, result.score))
                })
                .collect()
        };

        if ranked.is_empty() && regex_pattern.is_some() {
            // `regex` is a hard filter; when it narrowed the pool but the query adds no BM25
            // signal, return the filtered pool at a flat score instead of silently dropping it.
            ranked = pool.iter().map(|&index| (index, 1.0)).collect();
            sort_ranked_by_name(&tools, &mut ranked);
        } else {
            sort_ranked_by_score(&tools, &mut ranked);
        }

        make_results(ranked)
    }

    fn is_deferred_builtin(&self, tool_name: &str) -> bool {
        self.snapshot
            .lock()
            .unwrap()
            .deferred_builtins
            .iter()
            .any(|tool| tool.qualified_name == tool_name)
    }

    fn list_server_summaries(&self) -> Vec<ServerSummary> {
        let (tools_snapshot, servers) = {
            let snapshot = self.snapshot.lock().unwrap();
            let tools: Vec<(String, String)> = snapshot
                .tools
                .iter()
                .map(|t| (t.server_name.clone(), t.tool_name.clone()))
                .collect();
            let srvs: Vec<ServerMetadata> = snapshot.servers.clone();
            (tools, srvs)
        };

        let mut map: std::collections::BTreeMap<String, (usize, Option<String>, Vec<String>)> =
            std::collections::BTreeMap::new();
        for (server, tool) in tools_snapshot {
            let (count, _desc, names) = map.entry(server).or_insert((0, None, Vec::new()));
            *count += 1;
            names.push(tool);
        }
        for s in servers {
            let (_count, desc, _names) = map.entry(s.name).or_insert((0, None, Vec::new()));
            *desc = s.description;
        }

        map.into_iter()
            .map(|(name, (tool_count, description, mut tool_names))| {
                tool_names.sort_unstable();
                ServerSummary {
                    name,
                    description,
                    tool_count,
                    tool_names,
                }
            })
            .collect()
    }
}

pub(crate) fn extract_parameter_names(schema: &serde_json::Value) -> Vec<String> {
    schema
        .get("properties")
        .and_then(|p| p.as_object())
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default()
}

/// Split a qualified MCP tool name (`"server__tool"`) into `(server, tool)`.
pub(crate) fn split_qualified_name(qualified: &str) -> (&str, &str) {
    qualified
        .split_once(MCP_TOOL_NAME_DELIMITER)
        .unwrap_or(("", qualified))
}

#[cfg(test)]
#[path = "tool_index_tests.rs"]
mod tests;
