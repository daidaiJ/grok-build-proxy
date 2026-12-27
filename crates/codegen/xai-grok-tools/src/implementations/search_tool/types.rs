//! Types for the `search_tool`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Input for the `search_tool` tool.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SearchToolInput {
    /// Query for tools. Supports keyword search (BM25, including Chinese), exact tool names,
    /// `select:<name>[,<name>...]` to load exact tool definitions (up to 64 names), or
    /// `mcp__<server>` to list one MCP server's tools.
    #[serde(default)]
    pub query: String,
    /// Maximum number of results to return (default 5, max 20). `top_k` takes precedence when set.
    #[serde(default = "default_limit")]
    pub limit: Option<u8>,
    /// Case-insensitive regular expression matched against tool names, descriptions, and input
    /// schemas (max 256 characters).
    #[serde(default)]
    pub regex: Option<String>,
    /// Restrict results to MCP servers whose name equals or starts with this value
    /// (max 128 characters).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Maximum number of results to return (default 5, max 20). Overrides `limit` when provided.
    #[serde(default)]
    pub top_k: Option<u32>,
    /// Number of ranked matches to skip when paginating (default 0). Pass the previous
    /// response's `next_offset` to continue.
    #[serde(default)]
    pub offset: Option<u32>,
}

fn default_limit() -> Option<u8> {
    Some(5)
}

impl Default for SearchToolInput {
    fn default() -> Self {
        Self {
            query: String::new(),
            limit: default_limit(),
            regex: None,
            namespace: None,
            top_k: None,
            offset: None,
        }
    }
}
