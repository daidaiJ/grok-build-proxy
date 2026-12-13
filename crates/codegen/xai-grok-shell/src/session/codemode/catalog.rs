//! Builds the script-visible tool catalog from the session's live toolset.
//!
//! Included tools are read-only built-ins (read/search/list/LSP/memory/web) and
//! every MCP tool, mirroring the M3 scope. Mutating, orchestration, and
//! recursion tools (Code Mode itself, workflow, task, scheduler, plan, media,
//! feedback, goal, monitor) stay out of the catalog.

use serde_json::{Value, json};
use xai_grok_codemode::{Catalog, CatalogTool, render_help};
use xai_grok_tools::implementations::grok_build::codemode::CODEMODE_TOOL_NAME;
use xai_grok_tools::normalization::ToolIdentity;
use xai_grok_tools::registry::types::FinalizedToolset;
use xai_grok_tools::types::tool::ToolKind;

use crate::session::mcp_servers::parse_mcp_tool_name;

/// Built-in kinds a script may call. Kept narrow on purpose: every entry is a
/// read operation, so nested calls never need write approval for built-ins.
const SCRIPTABLE_KINDS: &[ToolKind] = &[
    ToolKind::Read,
    ToolKind::Search,
    ToolKind::ListDir,
    ToolKind::List,
    ToolKind::Lsp,
    ToolKind::MemorySearch,
    ToolKind::MemoryGet,
    ToolKind::WebSearch,
    ToolKind::WebFetch,
];

/// The catalog plus rendered helpers for one run.
#[derive(Debug, Clone)]
pub(super) struct SessionCatalog {
    pub(super) catalog: Catalog,
    pub(super) help_text: String,
    pub(super) all_tools: Value,
}

impl SessionCatalog {
    pub(super) fn build(toolset: &FinalizedToolset) -> Result<Self, String> {
        let mut tools = Vec::new();
        for definition in toolset.tool_definitions() {
            let wire_name = definition.function.name;
            let identity = toolset.tool_identity(&wire_name);
            if !is_scriptable(&wire_name, identity.as_ref()) {
                continue;
            }
            let input_schema = definition.function.parameters;
            if !input_schema.is_object() {
                continue;
            }
            tools.push(CatalogTool::new(
                wire_name,
                definition.function.description.unwrap_or_default(),
                input_schema,
                identity.is_some_and(|identity| identity.read_only),
            ));
        }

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
                        "description": short_description(&tool.description),
                    })
                })
                .collect(),
        );
        Ok(Self {
            catalog,
            help_text,
            all_tools,
        })
    }
}

/// Whether a wire name is exposed to scripts.
///
/// MCP tools are admitted by their qualified `server__tool` name; built-ins
/// need a read-only kind from [`SCRIPTABLE_KINDS`].
pub(super) fn is_scriptable(wire_name: &str, identity: Option<&ToolIdentity>) -> bool {
    if wire_name == CODEMODE_TOOL_NAME {
        return false;
    }
    if parse_mcp_tool_name(wire_name).is_some() {
        return true;
    }
    identity.is_some_and(|identity| {
        identity.read_only && SCRIPTABLE_KINDS.contains(&identity.tool_kind)
    })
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

    fn identity(kind: ToolKind, read_only: bool) -> ToolIdentity {
        ToolIdentity {
            tool_kind: kind,
            namespace: xai_grok_tools::types::tool::ToolNamespace::GrokBuild,
            presentation_name: kind.presentation_name(),
            read_only,
        }
    }

    #[test]
    fn read_only_builtins_are_scriptable() {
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
        ] {
            assert!(
                is_scriptable("tool", Some(&identity(kind, true))),
                "{kind:?} should be scriptable"
            );
        }
    }

    #[test]
    fn mutating_and_orchestration_tools_are_excluded() {
        for kind in [
            ToolKind::Edit,
            ToolKind::Write,
            ToolKind::Execute,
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
    fn read_only_flag_is_required_for_builtins() {
        assert!(!is_scriptable(
            "read_file",
            Some(&identity(ToolKind::Read, false))
        ));
    }

    #[test]
    fn mcp_tools_are_admitted_by_qualified_name() {
        assert!(is_scriptable("github__get_issue", None));
        assert!(is_scriptable(
            "github__create_issue",
            Some(&identity(ToolKind::Other, false))
        ));
    }

    #[test]
    fn codemode_never_admits_itself() {
        assert!(!is_scriptable(CODEMODE_TOOL_NAME, None));
        assert!(!is_scriptable(
            CODEMODE_TOOL_NAME,
            Some(&identity(ToolKind::Read, true))
        ));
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
