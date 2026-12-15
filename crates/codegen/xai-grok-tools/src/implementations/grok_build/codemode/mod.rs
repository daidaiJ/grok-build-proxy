//! `codemode` — run a script that calls session tools as functions.
//!
//! The tool itself only forwards a run request to the session's Code Mode
//! service and waits for the rendered result. All catalog, runtime, and
//! nested permission/hook behaviour lives in the shell so it can reuse the
//! session's live toolset and gates.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

use crate::types::output::{TextOutput, ToolOutput as ToolsToolOutput};
use crate::types::requirements::{Expr, ToolRequirement};
use crate::types::tool::{ToolKind, ToolNamespace};
use crate::types::tool_io::ToolInput;

pub const CODEMODE_TOOL_NAME: &str = "codemode";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct CodeModeToolInput {
    #[schemars(
        description = "Python (Monty subset) script. Call tools by their catalog names, use `help()` to list signatures and `ALL_TOOLS` for wire names, and `return` a JSON-serializable value. `print()` output is captured. Nested tool calls pass through the same permission, plan-mode, and hook checks as direct calls."
    )]
    pub code: String,
}

impl From<CodeModeToolInput> for ToolInput {
    fn from(input: CodeModeToolInput) -> Self {
        ToolInput::Dynamic(
            serde_json::to_value(input).unwrap_or(serde_json::Value::Object(Default::default())),
        )
    }
}

/// One Code Mode run request from the tool to the session service.
#[derive(Debug)]
pub struct CodeModeRunRequest {
    pub code: String,
    /// Outer `codemode` tool call id; synthetic nested ids derive from it.
    pub parent_call_id: String,
    /// Set when the outer tool future is dropped (turn cancel / abort).
    pub cancelled: Arc<AtomicBool>,
    /// Wakes the service out of an in-flight nested dispatch on cancel.
    pub cancel_notify: Arc<Notify>,
}

#[derive(Debug)]
pub enum CodeModeRunAck {
    /// Model-facing text: status, error, value, prints, and a short trace.
    Completed {
        text: String,
    },
    Rejected {
        code: &'static str,
        detail: String,
    },
}

pub type CodeModeEnvelope = (
    CodeModeRunRequest,
    tokio::sync::oneshot::Sender<CodeModeRunAck>,
);

/// Session-scoped sender installed as a tool resource by the shell.
#[derive(Clone)]
pub struct CodeModeHostHandle(pub tokio::sync::mpsc::UnboundedSender<CodeModeEnvelope>);

impl std::fmt::Debug for CodeModeHostHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeModeHostHandle").finish()
    }
}

/// Sets the request's cancel flag when the outer tool future is dropped.
struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

#[derive(Debug, Default)]
pub struct CodeModeTool;

impl crate::types::tool_metadata::ToolMetadata for CodeModeTool {
    fn kind(&self) -> ToolKind {
        ToolKind::CodeMode
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        r#"Run a Python (Monty subset) script that calls this session's read-only and MCP tools as functions. Use one script for multi-step reads, searches, and MCP calls; only the script's return value, print output, and a short call trace return to the conversation.

Call `help()` for a one-line signature per tool; `ALL_TOOLS` lists wire names and descriptions. A tool function returns a dict with "text" (the model-facing output) and "output" (the structured tool result). Nested calls go through the same permission, plan-mode, and hook gates as direct calls; a denied or failing call raises a Python exception you can catch.

Limits: 30 s wall clock, 50 tool calls, 32 KiB returned output. Scripts may `return` a JSON-serializable value and `print()` text. Example:

```python
print(help())
manifest = read_file(target_file="Cargo.toml")
hits = grep(pattern="codemode", path="crates")
return {"manifest": manifest["text"][:4000], "hits": hits["text"]}
```"#
    }

    fn requires_expr(&self) -> Expr<ToolRequirement> {
        Expr::True
    }
}

impl xai_tool_runtime::Tool for CodeModeTool {
    type Args = CodeModeToolInput;
    type Output = ToolsToolOutput;

    fn id(&self) -> xai_tool_protocol::ToolId {
        xai_tool_protocol::ToolId::new(CODEMODE_TOOL_NAME).expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(
            CODEMODE_TOOL_NAME,
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> xai_tool_protocol::ToolCapabilities {
        xai_tool_protocol::ToolCapabilities {
            is_read_only: false,
            tool_scope: Some(xai_tool_protocol::ToolScope::Read),
            ..Default::default()
        }
    }

    #[tracing::instrument(name = "new_tool.codemode", skip_all)]
    async fn run(
        &self,
        ctx: xai_tool_runtime::ToolCallContext,
        input: CodeModeToolInput,
    ) -> Result<ToolsToolOutput, xai_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;

        if input.code.trim().is_empty() {
            return Err(xai_tool_runtime::ToolError::custom(
                "codemode_invalid_input",
                "`code` must not be empty",
            ));
        }

        let resources = shared_resources(&ctx)?;
        let (depth, sender) = {
            let res = resources.lock().await;
            let depth = res
                .get::<crate::implementations::grok_build::task::types::SubagentDepthCounter>()
                .map(|d| d.0)
                .unwrap_or(0);
            let sender = res.get::<CodeModeHostHandle>().map(|h| h.0.clone());
            (depth, sender)
        };

        if depth > 0 {
            return Err(xai_tool_runtime::ToolError::custom(
                "codemode_depth_exceeded",
                "Code Mode runs only in the top-level session; subagents cannot start a script",
            ));
        }

        let sender = sender.ok_or_else(|| {
            xai_tool_runtime::ToolError::custom(
                "codemode_disabled",
                "Code Mode is not enabled in this session (set `[codemode] enabled = true` in \
                 config.toml or GROK_CODEMODE=1, and build with the `codemode-monty` feature)",
            )
        })?;

        let parent_call_id = ctx.call_id.as_str().to_owned();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        let _cancel_guard = CancelOnDrop {
            cancelled: cancelled.clone(),
            notify: cancel_notify.clone(),
        };

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<CodeModeRunAck>();
        sender
            .send((
                CodeModeRunRequest {
                    code: input.code,
                    parent_call_id,
                    cancelled,
                    cancel_notify,
                },
                ack_tx,
            ))
            .map_err(|_| {
                xai_tool_runtime::ToolError::custom(
                    "codemode_disabled",
                    "Code Mode service is not running — the session may be shutting down or the \
                     runtime feature is disabled",
                )
            })?;

        match ack_rx.await {
            Ok(CodeModeRunAck::Completed { text }) => {
                Ok(ToolsToolOutput::Text(TextOutput::from(text)))
            }
            Ok(CodeModeRunAck::Rejected { code, detail }) => {
                Err(xai_tool_runtime::ToolError::custom(code, detail))
            }
            Err(_) => Err(xai_tool_runtime::ToolError::custom(
                "codemode_no_ack",
                "The Code Mode service dropped its response channel before returning a result",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_the_wire_name() {
        assert_eq!(
            xai_tool_runtime::Tool::id(&CodeModeTool).as_str(),
            CODEMODE_TOOL_NAME
        );
    }

    #[test]
    fn input_round_trips_through_dynamic_tool_input() {
        let input = CodeModeToolInput {
            code: "return 1".to_string(),
        };
        let tool_input: ToolInput = input.clone().into();
        let ToolInput::Dynamic(value) = tool_input else {
            panic!("codemode input must stay a dynamic tool input");
        };
        assert_eq!(value.get("code").and_then(|v| v.as_str()), Some("return 1"));
    }
}
