//! Backend-agnostic trait for tool search/discovery.
//!
//! `ToolSearchIndex` is defined in `xai-grok-tools` to keep the tool crate
//! backend-agnostic. The concrete implementation lives in `xai-grok-shell`
//! (which has access to `McpState` and `FinalizedToolset`).
//!
//! Same pattern as `MemoryBackend` for `memory_search`.

use std::sync::Arc;

/// Maximum number of tool names accepted by the `select:` query form.
pub const TOOL_SEARCH_MAX_SELECT_NAMES: usize = 64;
/// Maximum number of results returned by one `search_tool` call.
pub const TOOL_SEARCH_MAX_RESULTS: usize = 20;
/// Maximum serialized byte size of one `search_tool` JSON response.
pub const TOOL_SEARCH_MAX_RESPONSE_BYTES: usize = 32 * 1024;
/// Maximum accepted `regex` pattern length, in characters.
pub const TOOL_SEARCH_MAX_REGEX_CHARS: usize = 256;
/// Maximum accepted `namespace` value length, in characters.
pub const TOOL_SEARCH_MAX_NAMESPACE_CHARS: usize = 128;

/// A single tool search result.
#[derive(Debug, Clone)]
pub struct ToolSearchResult {
    /// Canonical tool name (e.g., `"linear__save_issue"` or a managed gateway `{connector_id}__{tool_id}`).
    pub tool_name: String,
    /// MCP server name, managed gateway connector name, or source/group name.
    pub server_name: String,
    /// Tool description.
    pub description: String,
    /// BM25 relevance score.
    pub score: f32,
    /// Parameter names from the tool's input schema.
    pub parameters: Vec<String>,
    /// Full JSON Schema for the tool's input — included so the model can
    /// construct `use_tool` calls with the correct argument structure.
    pub input_schema: serde_json::Value,
}

/// A failed MCP server and its last recorded diagnostic detail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServerFailure {
    pub name: String,
    /// Diagnostic detail reported by the failed handshake or connection, when available.
    pub error: Option<String>,
}

/// Per-server MCP availability facts captured alongside a search snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServerStatusFacts {
    /// Servers whose handshake is still in flight, sorted by name.
    pub pending: Vec<String>,
    /// Servers that require authentication before their tools can be used, sorted by name.
    pub needs_auth: Vec<String>,
    /// Servers whose initialization failed, sorted by name.
    pub failed: Vec<McpServerFailure>,
}

/// Request for a tool search.
///
/// `query` supports keywords (BM25, including Chinese), exact tool names,
/// `select:<name>[,<name>...]`, and `mcp__<server>`. `regex` and `namespace`
/// are hard filters applied before ranking/list slicing.
#[derive(Debug, Clone, Default)]
pub struct ToolSearchRequest {
    pub query: String,
    /// Case-insensitive regular expression over tool names, descriptions, and input schemas.
    pub regex: Option<String>,
    /// Restrict results to servers whose name equals or starts with this value.
    pub namespace: Option<String>,
    /// Maximum number of results to return.
    pub limit: usize,
    /// Number of ranked matches to skip for pagination.
    pub offset: usize,
}

/// Split a `select:name[,name...]` query into its trimmed names.
///
/// Returns `None` when `query` does not use the `select:` form; an empty list
/// means `select:` was given without any names.
pub fn parse_select_query(query: &str) -> Option<Vec<&str>> {
    let trimmed = query.trim();
    let prefix = b"select:";
    let bytes = trimmed.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    Some(
        trimmed[prefix.len()..]
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect(),
    )
}

/// Result of a composite search — results + index metadata from a single
/// consistent snapshot.
#[derive(Debug, Clone)]
pub struct SearchSnapshot {
    pub results: Vec<ToolSearchResult>,
    pub total_hidden_tools: usize,
    /// `true` when the index reflects all available tools. `false` when the
    /// index source is still warming up (results may be incomplete).
    pub is_ready: bool,
    /// Per-server MCP availability facts captured with this snapshot.
    pub mcp_status: McpServerStatusFacts,
    /// Number of tools matching the request before `offset`/`limit` slicing.
    pub total_matches: usize,
    /// Offset for the next page when more matches exist after `results`.
    pub next_offset: Option<usize>,
}

/// A summary of an MCP server available for tool search.
#[derive(Debug, Clone)]
pub struct ServerSummary {
    /// Server name (e.g., `"linear"`, `"slack"`).
    pub name: String,
    /// Optional one-line description of the server's capabilities.
    pub description: Option<String>,
    /// Number of tools this server provides.
    pub tool_count: usize,
    /// Unqualified tool names, sorted alphabetically.
    pub tool_names: Vec<String>,
}

/// Backend-agnostic interface for searching tools by keyword. Implementations must be `Send + Sync`
/// to be stored as `Arc<dyn ToolSearchIndex>` in `Resources`. No MCP-specific concepts — the
/// concrete implementation in `xai-grok-shell` maps `mcp_initialized` to `is_ready`.
pub trait ToolSearchIndex: Send + Sync {
    /// Search and return results + metadata from a single consistent snapshot.
    fn search_snapshot(&self, query: &str, limit: usize) -> SearchSnapshot;

    /// Search with the full query surface (`regex`, `namespace`, and `offset` pagination).
    ///
    /// Simple or static implementations can implement only [`Self::search_snapshot`]; this
    /// default forwards the query and limit and ignores the extra filters.
    fn search_request(&self, request: &ToolSearchRequest) -> SearchSnapshot {
        self.search_snapshot(&request.query, request.limit)
    }

    /// Whether `tool_name` is a built-in tool that is declared only on demand through
    /// `search_tool` / `use_tool` rather than in the per-request tool declaration.
    fn is_deferred_builtin(&self, _tool_name: &str) -> bool {
        false
    }

    /// List the unique MCP servers in the index with their tool counts. Used to build the
    /// system-reminder listing connected servers, so the model knows which integrations are
    /// available.
    fn list_server_summaries(&self) -> Vec<ServerSummary>;
}

/// Resource wrapper for injecting a `ToolSearchIndex` into `Resources`. Same pattern as
/// `MemoryBackend` — stored as an ephemeral resource (not serialized), injected by `xai-grok-shell`
/// after MCP initialization.
#[derive(Clone)]
pub struct ToolIndex(pub Arc<dyn ToolSearchIndex>);

impl std::fmt::Debug for ToolIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolIndex").finish()
    }
}
