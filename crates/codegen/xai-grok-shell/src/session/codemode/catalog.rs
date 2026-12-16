//! Builds the script-visible tool catalog from the session's live toolset.
//!
//! Scriptable tools are read/write/edit/search/terminal/LSP/MCP tools; the
//! exposure policy from `[codemode]` decides which stay direct, which are
//! catalog-only, and which are hidden. Orchestration, planning, media, and
//! recursive tools stay out of the catalog.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use xai_grok_codemode::{
    Catalog, CatalogTool, render_catalog_prompt, render_help, tool_signature,
};
use xai_grok_tools::implementations::grok_build::codemode::{
    CODEMODE_TOOL_NAME, CodemodeExposure, CodemodeRuntimeConfig, is_scriptable_tool,
};
use xai_grok_tools::normalization::ToolIdentity;
use xai_grok_tools::registry::types::FinalizedToolset;
use xai_grok_tools::types::tool::ToolNamespace;

use crate::session::mcp_servers::parse_mcp_tool_name;

/// The catalog plus rendered helpers for one run.
#[derive(Debug, Clone)]
pub(crate) struct SessionCatalog {
    pub(crate) catalog: Catalog,
    pub(crate) help_text: String,
    pub(crate) all_tools: Value,
    /// Stable signature snippet appended to the `codemode` tool description.
    pub(crate) prompt: String,
    /// Tools that exist as direct tools but are not scriptable.
    pub(crate) direct_only: Vec<String>,
}

impl SessionCatalog {
    pub(crate) fn build(
        toolset: &FinalizedToolset,
        config: &CodemodeRuntimeConfig,
    ) -> Result<Self, String> {
        let mut tools = Vec::new();
        let mut direct_only: Vec<String> = Vec::new();
        for definition in toolset.tool_definitions() {
            let wire_name = definition.function.name;
            let identity = toolset.tool_identity(&wire_name);
            let is_mcp = is_mcp_tool(&wire_name, identity.as_ref());
            let scriptable = is_scriptable_tool(&wire_name, identity.as_ref(), is_mcp);
            let exposure =
                config.effective_exposure(&wire_name, identity.as_ref(), is_mcp, scriptable);
            let in_catalog = scriptable && exposure != CodemodeExposure::Hidden;
            if in_catalog {
                let input_schema = definition.function.parameters;
                if !input_schema.is_object() {
                    continue;
                }
                tools.push(CatalogTool::new(
                    wire_name,
                    definition.function.description.unwrap_or_default(),
                    input_schema,
                    identity
                        .as_ref()
                        .is_some_and(|identity| identity.read_only),
                ));
            } else if config.direct_exposure(&wire_name, identity.as_ref(), is_mcp, scriptable)
                == CodemodeExposure::Direct
            {
                direct_only.push(wire_name);
            }
        }
        direct_only.sort();

        let catalog = Catalog::new(tools).map_err(|error| error.to_string())?;
        let help_text = render_help(&catalog);
        let all_tools = Value::Array(
            catalog
                .tools()
                .iter()
                .map(|tool| {
                    json!({
                        "name": tool.wire_name,
                        "py_name": tool.python_name,
                        "signature": tool_signature(tool),
                        "description": short_description(&tool.description),
                    })
                })
                .collect(),
        );
        let prompt = render_catalog_prompt(&catalog, &config.pinned, config.prompt_max_bytes);
        Ok(Self {
            catalog,
            help_text,
            all_tools,
            prompt,
            direct_only,
        })
    }

    /// Names in the catalog as a set, for direct-only filtering helpers.
    pub(super) fn catalog_wire_names(&self) -> BTreeSet<String> {
        self.catalog
            .tools()
            .iter()
            .map(|tool| tool.wire_name.clone())
            .collect()
    }
}

/// Whether a wire name is an MCP tool, via its qualified name or metadata.
pub(crate) fn is_mcp_tool(wire_name: &str, identity: Option<&ToolIdentity>) -> bool {
    parse_mcp_tool_name(wire_name).is_some()
        || identity.is_some_and(|identity| identity.namespace == ToolNamespace::MCP)
}

/// Whether a wire name is exposed to scripts (MCP or scriptable built-in).
pub(super) fn is_scriptable(wire_name: &str, identity: Option<&ToolIdentity>) -> bool {
    let is_mcp = is_mcp_tool(wire_name, identity);
    is_scriptable_tool(wire_name, identity, is_mcp)
}

fn short_description(description: &str) -> String {
    let first_line = description.lines().next().unwrap_or("").trim();
    let mut out: String = first_line.chars().take(160).collect();
    if first_line.chars().count() > 160 {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(kind: xai_grok_tools::types::tool::ToolKind, read_only: bool) -> ToolIdentity {
        ToolIdentity {
            tool_kind: kind,
            namespace: ToolNamespace::GrokBuild,
            presentation_name: kind.presentation_name(),
            read_only,
        }
    }

    #[test]
    fn scriptable_builtins_cover_read_write_edit_execute_and_mcp() {
        use xai_grok_tools::types::tool::ToolKind;
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::ListDir,
            ToolKind::List,
            ToolKind::Lsp,
            ToolKind::MemoryGet,
            ToolKind::MemorySearch,
            ToolKind::WebFetch,
            ToolKind::WebSearch,
            ToolKind::Edit,
            ToolKind::Write,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Execute,
            ToolKind::Skill,
            ToolKind::BackgroundTaskAction,
            ToolKind::WaitTasksAction,
            ToolKind::KillTaskAction,
        ] {
            assert!(
                is_scriptable("tool", Some(&identity(kind, false))),
                "{kind:?} should be scriptable"
            );
        }
        assert!(is_scriptable("github__get_issue", None));
        assert!(!is_scriptable(CODEMODE_TOOL_NAME, None));
    }

    #[test]
    fn orchestration_and_media_tools_stay_direct_only() {
        use xai_grok_tools::types::tool::ToolKind;
        for kind in [
            ToolKind::Task,
            ToolKind::Workflow,
            ToolKind::UseTool,
            ToolKind::SearchTool,
            ToolKind::EnterPlan,
            ToolKind::ExitPlan,
            ToolKind::AskUser,
            ToolKind::Monitor,
            ToolKind::GoalUpdate,
            ToolKind::Feedback,
            ToolKind::ImageGen,
            ToolKind::CodeMode,
            ToolKind::Other,
        ] {
            assert!(
                !is_scriptable("tool", Some(&identity(kind, false))),
                "{kind:?} should be excluded"
            );
        }
    }

    #[test]
    fn short_description_keeps_one_line() {
        assert_eq!(
            short_description("Read a file.\n\nLong details."),
            "Read a file."
        );
        let long = "x".repeat(200);
        assert_eq!(short_description(&long).chars().count(), 163);
    }
}
