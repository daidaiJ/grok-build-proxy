//! Nested tool execution for Code Mode scripts.
//!
//! Every script call goes through the same PreToolUse hook gate, plan-mode
//! check, permission request, dispatch path, and PostToolUse hooks as a direct
//! model call. It deliberately skips the ACP tool-call row, history writes, and
//! the direct path's follow-up plumbing: the script receives the result instead.

use std::sync::Arc;

use agent_client_protocol as acp;
use serde_json::Value;
use xai_grok_codemode::{Catalog, HostCallError};
use xai_grok_hooks::event::HookEventName;
use xai_grok_tools::types::ToolInput;
use xai_grok_workspace::permission::{Decision, PermissionRequest};

use super::super::mcp_file_input::McpFilePreparation;
use super::super::tool_calls::{
    PlanEditGate, access_kind_for_resolved_tool, is_tool_error_result, plan_mode_edit_gate,
    resolve_unattended_denial,
};
use super::super::tool_dispatch::dispatch_observed;
use super::super::*;

/// The script-visible result of one nested call.
#[derive(Debug)]
pub(super) struct NestedResult {
    /// Model-facing text (`prompt_text`, or a PostToolUse replacement).
    pub(super) text: String,
    /// Structured tool output, serialized for the script.
    pub(super) output: Value,
    /// Classified failure family for loop detection; `None` when the call succeeded.
    pub(super) error_family: Option<String>,
}

/// Executes one script tool call and records its outcome for same-error-family
/// loop detection. Refusals and tool errors become [`HostCallError::Rejected`] so
/// the script can catch them; cancellation propagates as [`HostCallError::Cancelled`].
pub(super) async fn execute(
    session: &SessionActor,
    catalog: &Catalog,
    parent_call_id: &str,
    seq: u32,
    wire_name: &str,
    args: Value,
) -> Result<NestedResult, HostCallError> {
    let action_key = super::super::loop_detect::action_key_from_args(&args);
    let outcome = execute_entry(session, catalog, parent_call_id, seq, wire_name, args).await;
    match &outcome {
        Ok(result) => {
            super::super::loop_detect::record_observation(
                session.session_info.id.0.as_ref(),
                super::super::loop_detect::StepObservation {
                    tool_name: wire_name.to_owned(),
                    action_key,
                    error_family: result.error_family.clone(),
                },
            );
        }
        Err(HostCallError::Cancelled) => {}
        Err(error) => {
            super::super::loop_detect::record_observation(
                session.session_info.id.0.as_ref(),
                super::super::loop_detect::failure_observation(
                    wire_name,
                    action_key,
                    &error.to_string(),
                ),
            );
        }
    }
    outcome
}

async fn execute_entry(
    session: &SessionActor,
    catalog: &Catalog,
    parent_call_id: &str,
    seq: u32,
    wire_name: &str,
    args: Value,
) -> Result<NestedResult, HostCallError> {
    if catalog.tool_by_wire(wire_name).is_none() {
        let known_tool = session
            .agent
            .borrow()
            .tool_bridge()
            .tool_kind(wire_name)
            .is_some();
        if known_tool {
            return Err(HostCallError::rejected(format!(
                "`{wire_name}` is a direct tool and is not callable from codemode; call it directly instead"
            )));
        }
        return Err(HostCallError::UnknownTool {
            name: wire_name.to_string(),
        });
    }

    let tool_call_id = acp::ToolCallId::new(Arc::from(
        format!("codemode:{parent_call_id}:{seq}").as_str(),
    ));
    let meta = serde_json::json!({
        "codemode": true,
        "parent_call_id": parent_call_id,
    });
    session
        .send_update(
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new(tool_call_id.clone(), format!("{wire_name} (Code Mode)"))
                    .kind(acp::ToolKind::Other)
                    .status(acp::ToolCallStatus::InProgress)
                    .raw_input(Some(args.clone()))
                    .meta(meta.as_object().cloned()),
            ),
            None,
        )
        .await;

    let outcome = execute_inner(session, parent_call_id, seq, wire_name, args).await;

    let (status, preview) = match &outcome {
        Ok(result) => (acp::ToolCallStatus::Completed, preview_text(&result.text)),
        Err(HostCallError::Cancelled) => (
            acp::ToolCallStatus::Failed,
            "cancelled".to_string(),
        ),
        Err(error) => (acp::ToolCallStatus::Failed, preview_text(&error.to_string())),
    };
    session
        .send_update(
            acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                tool_call_id,
                acp::ToolCallUpdateFields::new()
                    .status(Some(status))
                    .content(Some(vec![acp::ToolCallContent::from(
                        acp::ContentBlock::Text(acp::TextContent::new(preview)),
                    )])),
            )),
            None,
        )
        .await;

    outcome
}

fn preview_text(text: &str) -> String {
    let mut out: String = text.chars().take(500).collect();
    if text.chars().count() > 500 {
        out.push_str("...");
    }
    out
}

async fn execute_inner(
    session: &SessionActor,
    parent_call_id: &str,
    seq: u32,
    wire_name: &str,
    args: Value,
) -> Result<NestedResult, HostCallError> {
    let stall_summary = crate::session::subagent_activity::tool_arguments_summary(&args);
    let call_id = format!("{parent_call_id}:{seq}");
    let tool_call_id = acp::ToolCallId::new(Arc::from(
        format!("codemode:{parent_call_id}:{seq}").as_str(),
    ));
    let _stall_tool_guard = session.signals_handle().subagent_tool_activity_guard(
        call_id.clone(),
        wire_name.to_string(),
        stall_summary,
    );
    let call = crate::sampling::types::ToolCallResponse {
        id: call_id.clone(),
        kind: "function".to_string(),
        function: crate::sampling::types::ToolCallFunction::new(wire_name, args.to_string()),
    };

    let mut raw_input = args;
    let mut tool_input = session
        .tool_bridge_handle()
        .try_parse(wire_name, raw_input.clone())
        .await
        .map_err(|error| {
            HostCallError::rejected(format!("invalid arguments for `{wire_name}`: {error}"))
        })?;
    let dispatch_target_name = tool_input.dispatch_target_name();
    let resolved_tool_name = dispatch_target_name
        .clone()
        .unwrap_or_else(|| wire_name.to_string());
    let bash_sleep_input = match &tool_input {
        ToolInput::Bash(input) => Some(input.clone()),
        _ => None,
    };
    if let Some(input) = bash_sleep_input {
        let bridge = session.agent.borrow().tool_bridge().clone();
        let contract = bridge.toolset().get_contract_version(wire_name);
        if !xai_grok_tools::versions::is_legacy_contract(contract.as_deref()) {
            let params = bridge
                .read_resource::<xai_grok_tools::types::resources::Params<
                    xai_grok_tools::implementations::grok_build::bash::BashParams,
                >>()
                .await
                .map(|p| p.0)
                .unwrap_or_default();
            if let Some(message) =
                xai_grok_tools::implementations::grok_build::bash::foreground_sleep_block_message(
                    &input, &params,
                )
            {
                return Err(HostCallError::rejected(message));
            }
        }
    }
    let mcp_preparation = McpFilePreparation::Ordinary;

    let mut hook_ask = None;
    let mut hook_notes: Vec<xai_grok_hooks::dispatcher::AdditionalContext> = Vec::new();
    if session.may_have_hooks_for(HookEventName::PreToolUse) {
        let gate = match session
            .run_pre_tool_use_gate(
                &call,
                &resolved_tool_name,
                &dispatch_target_name,
                &raw_input,
                &mcp_preparation,
            )
            .await
            .map_err(|error| HostCallError::rejected(error.to_string()))?
        {
            Ok(gate) => gate,
            Err(deny) => {
                return Err(HostCallError::rejected(format!(
                    "blocked by hook `{}`: {}",
                    deny.hook_name, deny.reason
                )));
            }
        };
        hook_ask = gate.hook_ask;
        hook_notes = gate.additional_context;
        if let Some(rewrite) = gate.rewrite {
            tool_input = rewrite.tool_input;
            raw_input = rewrite.raw_input;
        }
    }

    let access_kind = access_kind_for_resolved_tool(&resolved_tool_name, &tool_input);
    if plan_mode_edit_gate(&session.plan_mode.lock(), &tool_input, &access_kind)
        != PlanEditGate::Allow
    {
        return Err(HostCallError::rejected(
            "plan mode is active; this tool call may only edit the plan file",
        ));
    }

    let title = format!("{resolved_tool_name} (Code Mode)");
    let tool_call_update = acp::ToolCallUpdate::new(
        tool_call_id.clone(),
        acp::ToolCallUpdateFields::new()
            .title(Some(title))
            .kind(Some(acp::ToolKind::Other))
            .raw_input(Some(raw_input.clone())),
    );
    let path_context = Some(xai_grok_workspace::permission::types::RequestPathContext {
        real_cwd: std::path::PathBuf::from(session.session_info.cwd.as_str()),
        display_cwd: session
            .display_cwd
            .get()
            .map(|cwd| std::path::PathBuf::from(cwd.as_str())),
    });
    let resolution = {
        let _pending_guard = crate::session::pending_interaction::PendingInteractionGuard::new(
            session.pending_interactions.clone(),
            session.notifications.gateway.clone(),
            session.session_info.id.clone(),
            tool_call_id.to_string(),
            crate::session::pending_interaction::PendingKind::Permission,
        );
        let _stall_permission_wait = session
            .signals_handle()
            .subagent_permission_wait(tool_call_id.to_string());
        session
            .permissions
            .request(PermissionRequest {
                path_context,
                session_id: Some(session.session_info.id.0.to_string()),
                hook_ask,
                ..PermissionRequest::new(access_kind, tool_call_update)
            })
            .await
    };
    let decision = resolve_unattended_denial(
        resolution.decision,
        session.startup_hints.continue_on_unattended_denial(),
    );
    match decision {
        Decision::Allow | Decision::Ask => {}
        Decision::Reject(reason) | Decision::PolicyDeny(reason) => {
            return Err(HostCallError::rejected(format!(
                "permission denied for `{resolved_tool_name}`: {reason}"
            )));
        }
        Decision::Cancelled => return Err(HostCallError::Cancelled),
        Decision::FollowupMessage(_) => {
            return Err(HostCallError::rejected(format!(
                "the user declined `{resolved_tool_name}`; ask the user for next steps"
            )));
        }
    }

    let is_read_only = session
        .agent
        .borrow()
        .tool_bridge()
        .toolset()
        .tool_identity(wire_name)
        .is_some_and(|identity| identity.read_only);
    let (tool_id, tool_version) = {
        let toolset = session.agent.borrow().tool_bridge().toolset();
        crate::session::telemetry::tool_identity(&toolset, wire_name)
    };
    let invocation_id = xai_grok_telemetry::events::InvocationId::generate();
    let prepared = PreparedToolCall {
        call_id,
        tool_call_id: tool_call_id.clone(),
        tool_name: wire_name.to_string(),
        raw_arguments: raw_input.to_string(),
        mcp_file: None,
        parsed_args: raw_input,
        model_id: None,
        invocation_id: invocation_id.as_str().to_owned(),
        tool_id,
        tool_version,
        concatenated_json_count: 0,
        coercion_note: None,
        dispatch_target_name,
        is_read_only,
        rewriting_hook: None,
        additional_context: Vec::new(),
    };

    let started = std::time::Instant::now();
    let origin = crate::session::telemetry::model_origin(
        &prepared.invocation_id,
        &session.session_id_string(),
        None,
        None,
        &prepared.tool_id,
        prepared.tool_version.as_deref(),
    );
    let result = dispatch_observed(
        &session.workspace_ops,
        &prepared,
        &session.session_id_string(),
        origin,
        xai_grok_tools::types::source_summary::SourceSummarySlot::new(),
    )
    .await;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    match result {
        Ok(tool_result) => {
            session.record_read_ledger(&tool_result.output, &prepared.parsed_args);
            let tool_failed = is_tool_error_result(&tool_result.output);
            let error_family = tool_failed.then(|| {
                super::super::loop_detect::classify_error_family(
                    wire_name,
                    &tool_result.output.to_prompt_format(),
                )
            });
            let (text, mut notes) = if tool_failed {
                let contexts = session
                    .dispatch_tool_failure(
                        &prepared,
                        tool_result.output.to_prompt_format(),
                        duration_ms,
                    )
                    .await;
                (None, contexts)
            } else {
                let (delivery, _scrollback) = session
                    .dispatch_post_tool_use_hook(&prepared, &tool_result.output, Some(duration_ms))
                    .await;
                let mut notes = delivery.additional_context;
                notes.extend(delivery.blocks.into_iter().map(|block| {
                    xai_grok_hooks::dispatcher::AdditionalContext {
                        hook_name: block.hook_name,
                        text: block.reason,
                    }
                }));
                (delivery.model_output, notes)
            };
            notes.splice(0..0, hook_notes);
            let output =
                serde_json::to_value(&tool_result.output).unwrap_or(serde_json::Value::Null);
            let mut text = text.unwrap_or(tool_result.prompt_text);
            for note in notes {
                text.push_str(&format!(
                    "\n\n[hook context: {}]\n{}",
                    note.hook_name, note.text
                ));
            }
            Ok(NestedResult {
                text,
                output,
                error_family,
            })
        }
        Err(error) => {
            let error = anyhow::Error::from(error);
            let mut message = format!("`{resolved_tool_name}` failed: {error:#}");
            for note in &hook_notes {
                message.push_str(&format!(
                    "\n\n[hook context: {}]\n{}",
                    note.hook_name, note.text
                ));
            }
            let _ = session
                .dispatch_tool_failure(&prepared, format!("{error:#}"), duration_ms)
                .await;
            Err(HostCallError::rejected(message))
        }
    }
}
