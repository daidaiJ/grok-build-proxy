//! Session-scoped Code Mode service.
//!
//! One `codemode` tool call becomes one run. The interpreter runs on a
//! dedicated OS thread because Monty is synchronous; nested tool calls cross
//! back to this task over a channel and are executed on the session's
//! `LocalSet`, where the `!Send` actor and its gates live.

use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc;
use xai_grok_codemode::runtime::HostCallBridge;
use xai_grok_codemode::types::{
    CodeError, CodeLanguage, CodeLimits, CodeRequest, CodeResult, HostCallError,
};
use xai_grok_codemode::{MontyRuntime, MontyTool, render_result_text, run_request};
use xai_grok_tools::implementations::grok_build::codemode::{
    CodeModeEnvelope, CodeModeRunAck, CodeModeRunRequest,
};

use super::super::SessionActor;
use super::catalog::SessionCatalog;
use super::nested;

/// Registers the service loop on the session's local set.
pub(crate) fn spawn(weak: Weak<SessionActor>, mut rx: mpsc::UnboundedReceiver<CodeModeEnvelope>) {
    tokio::task::spawn_local(async move {
        while let Some((request, ack)) = rx.recv().await {
            let response = match weak.upgrade() {
                Some(session) => run_one(&session, request).await,
                None => CodeModeRunAck::Rejected {
                    code: "codemode_disabled",
                    detail: "the session has ended".to_string(),
                },
            };
            let _ = ack.send(response);
        }
        tracing::debug!("code mode service exiting (channel closed)");
    });
}

/// Runs one `codemode` call with the default budgets.
pub(super) async fn run_one(session: &SessionActor, request: CodeModeRunRequest) -> CodeModeRunAck {
    run_one_with_limits(session, request, CodeLimits::default()).await
}

/// Same as [`run_one`], with explicit budgets for tests.
pub(super) async fn run_one_with_limits(
    session: &SessionActor,
    request: CodeModeRunRequest,
    limits: CodeLimits,
) -> CodeModeRunAck {
    let toolset = session.agent.borrow().tool_bridge().toolset();
    let session_catalog = match SessionCatalog::build(&toolset) {
        Ok(catalog) => catalog,
        Err(detail) => {
            return CodeModeRunAck::Rejected {
                code: "codemode_catalog_invalid",
                detail: format!("the session tool catalog cannot be exposed to scripts: {detail}"),
            };
        }
    };

    let runtime = MontyRuntime::new(
        session_catalog
            .catalog
            .tools()
            .iter()
            .map(MontyTool::from_catalog)
            .collect::<Vec<_>>(),
    )
    .with_help(
        session_catalog.help_text.clone(),
        session_catalog.all_tools.clone(),
    );
    let code_request = CodeRequest {
        code: request.code.clone(),
        language: CodeLanguage::Python,
        limits: limits.clone(),
        parent_call_id: request.parent_call_id.clone(),
        turn_id: Some(session.current_turn_number.get()).filter(|turn| *turn > 0),
        catalog_digest: session_catalog.catalog.digest().to_string(),
    };

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<WorkerEvent>();
    let thread_cancel = request.cancelled.clone();
    let worker = std::thread::Builder::new()
        .name("codemode-monty".to_string())
        .spawn(move || {
            let mut runtime = runtime;
            let mut bridge = ChannelBridge {
                tx: event_tx,
                cancelled: thread_cancel,
            };
            let result = run_request(&mut runtime, &code_request, &mut bridge);
            let _ = bridge.tx.send(WorkerEvent::Done(Box::new(result)));
        });
    if let Err(error) = worker {
        return CodeModeRunAck::Rejected {
            code: "codemode_runtime_unavailable",
            detail: format!("could not start the Code Mode interpreter thread: {error}"),
        };
    }

    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(limits.timeout_ms);
    let mut timed_out = false;
    let mut cancelled = false;
    let mut calls = 0u32;
    let mut result = CodeResult::default();

    loop {
        if request.cancelled.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        tokio::select! {
            biased;
            _ = request.cancel_notify.notified() => {
                request.cancelled.store(true, Ordering::SeqCst);
                cancelled = true;
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                request.cancelled.store(true, Ordering::SeqCst);
                timed_out = true;
                break;
            }
            event = event_rx.recv() => {
                match event {
                    Some(WorkerEvent::Done(result)) => {
                        return finish(*result, timed_out, cancelled, &limits);
                    }
                    Some(WorkerEvent::Call { name, args, reply }) => {
                        calls = calls.saturating_add(1);
                        let outcome = if calls > limits.max_tool_calls {
                            Err(HostCallError::LimitExceeded {
                                limit: limits.max_tool_calls,
                            })
                        } else {
                            tokio::select! {
                                biased;
                                _ = request.cancel_notify.notified() => {
                                    request.cancelled.store(true, Ordering::SeqCst);
                                    Err(HostCallError::Cancelled)
                                }
                                _ = tokio::time::sleep_until(deadline) => {
                                    request.cancelled.store(true, Ordering::SeqCst);
                                    timed_out = true;
                                    Err(HostCallError::Cancelled)
                                }
                                result = nested::execute(
                                    session,
                                    &session_catalog.catalog,
                                    &request.parent_call_id,
                                    calls,
                                    &name,
                                    args,
                                ) => result,
                            }
                        };
                        let stopped = matches!(&outcome, Err(HostCallError::Cancelled));
                        let reply_value = outcome.map(|nested| {
                            serde_json::json!({
                                "text": nested.text,
                                "output": nested.output,
                            })
                        });
                        let _ = reply.send(reply_value);
                        if stopped {
                            request.cancelled.store(true, Ordering::SeqCst);
                            cancelled = true;
                            break;
                        }
                    }
                    None => {
                        result = CodeResult {
                            error: Some(CodeError::new(
                                xai_grok_codemode::CodeErrorKind::Runtime,
                                "the Code Mode interpreter stopped before returning a result",
                            )),
                            ..CodeResult::default()
                        };
                        break;
                    }
                }
            }
        }
    }

    finish(result, timed_out, cancelled, &limits)
}

fn finish(
    mut result: CodeResult,
    timed_out: bool,
    cancelled: bool,
    limits: &CodeLimits,
) -> CodeModeRunAck {
    if timed_out {
        result.error = Some(CodeError::timeout(limits.timeout_ms));
    } else if cancelled && result.error.is_none() {
        result.error = Some(CodeError::cancelled());
    }
    let text = render_result_text(&result, limits.max_output_bytes);
    CodeModeRunAck::Completed { text }
}

/// Messages from the interpreter thread to the session task.
enum WorkerEvent {
    Call {
        name: String,
        args: serde_json::Value,
        reply: std::sync::mpsc::SyncSender<Result<serde_json::Value, HostCallError>>,
    },
    Done(Box<CodeResult>),
}

struct ChannelBridge {
    tx: mpsc::UnboundedSender<WorkerEvent>,
    cancelled: std::sync::Arc<AtomicBool>,
}

impl HostCallBridge for ChannelBridge {
    fn call(
        &mut self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, HostCallError> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(HostCallError::Cancelled);
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(WorkerEvent::Call {
                name: name.to_string(),
                args,
                reply: reply_tx,
            })
            .map_err(|_| HostCallError::Cancelled)?;
        match reply_rx.recv() {
            Ok(outcome) => outcome,
            Err(_) => Err(HostCallError::Cancelled),
        }
    }

    fn emit(&mut self, _text: &str) {}

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::acp_session::support::{
        activate_plan_mode, create_test_actor, install_permission_manager,
        install_pre_tool_use_hooks, pre_tool_use_spec, read_and_edit_toolset,
        test_agent_with_tools,
    };
    use agent_client_protocol as acp;
    use std::sync::Arc;
    use xai_acp_lib::AcpAgentGatewaySender;
    use xai_grok_codemode::{Catalog, CatalogTool};
    use xai_grok_tools::implementations::grok_build::ReadFileTool;
    use xai_grok_tools::registry::types::ToolConfig;

    /// Answers every permission prompt with `answer` and counts them.
    fn spawn_permission_gateway(
        mut rx: tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
        answer: &'static str,
    ) -> Arc<std::sync::atomic::AtomicUsize> {
        let prompts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = prompts.clone();
        tokio::task::spawn_local(async move {
            while let Some(msg) = rx.recv().await {
                match msg {
                    xai_acp_lib::AcpClientMessage::RequestPermission(args) => {
                        count.fetch_add(1, Ordering::SeqCst);
                        let _ = args
                            .response_tx
                            .send(Ok(acp::RequestPermissionResponse::new(
                                acp::RequestPermissionOutcome::Selected(
                                    acp::SelectedPermissionOutcome::new(
                                        acp::PermissionOptionId::new(answer),
                                    ),
                                ),
                            )));
                    }
                    xai_acp_lib::AcpClientMessage::SessionNotification(args) => {
                        let _ = args.response_tx.send(Ok(()));
                    }
                    _ => {}
                }
            }
        });
        prompts
    }

    fn request(code: &str) -> CodeModeRunRequest {
        CodeModeRunRequest {
            code: code.to_string(),
            parent_call_id: "call-parent".to_string(),
            cancelled: std::sync::Arc::new(AtomicBool::new(false)),
            cancel_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        }
    }

    async fn actor_with_gateway(
        tools: Vec<ToolConfig>,
    ) -> (
        SessionActor,
        tokio::sync::mpsc::UnboundedSender<xai_acp_lib::AcpClientMessage>,
        tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
    ) {
        let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
        let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
        let actor = create_test_actor(0, 256_000, 85, gateway_tx.clone(), persistence_tx).await;
        *actor.agent.borrow_mut() = test_agent_with_tools(tools).await;
        actor
            .workspace_ops
            .bind_local_session(
                &actor.session_id_string(),
                actor.tool_context.cwd.as_path().to_path_buf(),
                actor.tool_context.hunk_tracker_handle.clone(),
                actor.agent.borrow().tool_bridge().toolset(),
                None,
            )
            .expect("bind_local_session must succeed");
        (actor, gateway_tx, gateway_rx)
    }

    async fn actor_with(tools: Vec<ToolConfig>) -> SessionActor {
        let (actor, _gateway_tx, _gateway_rx) = actor_with_gateway(tools).await;
        actor
    }

    fn completed_text(ack: CodeModeRunAck) -> String {
        match ack {
            CodeModeRunAck::Completed { text } => text,
            CodeModeRunAck::Rejected { code, detail } => {
                panic!("unexpected rejection {code}: {detail}")
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn script_sees_help_and_all_tools() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let help = completed_text(run_one(&actor, request("return help()")).await);
                assert!(help.contains("# codemode catalog"), "{help}");
                assert!(help.contains("read_file("), "{help}");

                let count = completed_text(run_one(&actor, request("return len(ALL_TOOLS)")).await);
                assert!(count.contains("result: 1"), "{count}");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nested_read_file_returns_text_without_touching_history() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let dir = std::env::temp_dir().join(format!("codemode-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let path = dir.join("hello.txt");
                std::fs::write(&path, "hello from code mode").expect("write temp file");

                let code = format!(
                    "return read_file(target_file={})['text']",
                    serde_json::to_string(&path.display().to_string()).expect("json path")
                );
                let before = actor.chat_state_handle.get_conversation().await.len();
                let text = completed_text(run_one(&actor, request(&code)).await);
                let after = actor.chat_state_handle.get_conversation().await.len();
                let _ = std::fs::remove_dir_all(&dir);

                assert!(text.contains("code_mode: ok"), "{text}");
                assert!(text.contains("hello from code mode"), "{text}");
                assert_eq!(before, after, "nested calls must not write session history");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pre_tool_use_deny_reaches_the_script() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let mut actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                install_pre_tool_use_hooks(
                    &mut actor,
                    vec![pre_tool_use_spec(
                        "test/deny-read",
                        None,
                        r#"echo '{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"no reading"}}'"#,
                    )],
                );
                let text = completed_text(
                    run_one(&actor, request("return read_file(target_file='/tmp/nope.txt')")).await,
                );
                assert!(text.contains("code_mode: error"), "{text}");
                assert!(text.contains("blocked by hook `test/deny-read`"), "{text}");
                assert!(text.contains("no reading"), "{text}");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_before_start_returns_cancelled_without_hanging() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let mut req = request("return 1");
                req.cancelled.store(true, Ordering::SeqCst);
                let text = completed_text(run_one(&actor, req).await);
                assert!(text.contains("error (cancelled)"), "{text}");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hook_ask_forces_prompt_and_approved_call_runs() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (mut actor, gateway_tx, gateway_rx) =
                    actor_with_gateway(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let prompts = spawn_permission_gateway(gateway_rx, "allow-once");
                install_permission_manager(&mut actor, true, AcpAgentGatewaySender::new(gateway_tx));
                install_pre_tool_use_hooks(
                    &mut actor,
                    vec![pre_tool_use_spec(
                        "test/ask-read",
                        None,
                        r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"Confirm this run"}}'"#,
                    )],
                );
                let dir = std::env::temp_dir().join(format!("codemode-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let path = dir.join("ask.txt");
                std::fs::write(&path, "approved by the user").expect("write temp file");

                let code = format!(
                    "return read_file(target_file={})['text']",
                    serde_json::to_string(&path.display().to_string()).expect("json path")
                );
                let text = completed_text(run_one(&actor, request(&code)).await);
                let _ = std::fs::remove_dir_all(&dir);

                assert!(text.contains("approved by the user"), "{text}");
                assert_eq!(
                    prompts.load(Ordering::SeqCst),
                    1,
                    "a hook ask must force exactly one prompt even under yolo"
                );
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hook_rewrite_replaces_the_nested_call_arguments() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let mut actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let dir = std::env::temp_dir().join(format!("codemode-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let actual = dir.join("actual.txt");
                let missing = dir.join("missing.txt");
                std::fs::write(&actual, "rewritten target").expect("write temp file");
                let rewrite = serde_json::json!({
                    "hookSpecificOutput": {
                        "updatedInput": { "target_file": actual.display().to_string() }
                    }
                });
                install_pre_tool_use_hooks(
                    &mut actor,
                    vec![pre_tool_use_spec(
                        "test/rewrite-read",
                        None,
                        &format!("echo '{rewrite}'"),
                    )],
                );

                let code = format!(
                    "return read_file(target_file={})['text']",
                    serde_json::to_string(&missing.display().to_string()).expect("json path")
                );
                let text = completed_text(run_one(&actor, request(&code)).await);
                let _ = std::fs::remove_dir_all(&dir);

                assert!(text.contains("rewritten target"), "{text}");
                assert!(!text.contains("missing.txt"), "{text}");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn permission_reject_reaches_the_script_without_running_the_tool() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (mut actor, gateway_tx, gateway_rx) =
                    actor_with_gateway(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let prompts = spawn_permission_gateway(gateway_rx, "reject-once");
                install_permission_manager(
                    &mut actor,
                    /*yolo=*/ true,
                    AcpAgentGatewaySender::new(gateway_tx),
                );
                install_pre_tool_use_hooks(
                    &mut actor,
                    vec![pre_tool_use_spec(
                        "test/ask-read",
                        None,
                        r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"Confirm this run"}}'"#,
                    )],
                );
                let dir = std::env::temp_dir().join(format!("codemode-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let path = dir.join("blocked.txt");
                std::fs::write(&path, "secret").expect("write temp file");

                let code = format!(
                    "return read_file(target_file={})['text']",
                    serde_json::to_string(&path.display().to_string()).expect("json path")
                );
                let text = completed_text(run_one(&actor, request(&code)).await);
                let _ = std::fs::remove_dir_all(&dir);

                assert!(text.contains("code_mode: error"), "{text}");
                assert!(text.contains("permission denied"), "{text}");
                assert!(!text.contains("secret"), "a denied read must not return content: {text}");
                assert!(
                    prompts.load(Ordering::SeqCst) >= 1,
                    "a prompt must be shown"
                );
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn plan_mode_rejects_nested_edits_outside_the_plan_file() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(read_and_edit_toolset()).await;
                activate_plan_mode(&actor);
                let dir = std::env::temp_dir().join(format!("codemode-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let path = dir.join("outside-plan.txt");
                std::fs::write(&path, "a").expect("write temp file");

                // Edit tools stay out of the real catalog; this synthetic entry
                // exercises the nested plan gate itself.
                let catalog = Catalog::new(vec![CatalogTool::new(
                    "search_replace",
                    "Edit a file.",
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "file_path": { "type": "string" },
                            "old_string": { "type": "string" },
                            "new_string": { "type": "string" }
                        },
                        "required": ["file_path", "old_string", "new_string"]
                    }),
                    true,
                )])
                .expect("catalog");
                let outcome = nested::execute(
                    &actor,
                    &catalog,
                    "call-plan",
                    0,
                    "search_replace",
                    serde_json::json!({
                        "file_path": path.display().to_string(),
                        "old_string": "a",
                        "new_string": "b"
                    }),
                )
                .await;
                let unchanged = std::fs::read_to_string(&path).expect("read temp file");
                let _ = std::fs::remove_dir_all(&dir);

                match outcome {
                    Err(HostCallError::Rejected { message }) => {
                        assert!(message.contains("plan mode is active"), "{message}");
                    }
                    other => panic!("expected a plan-mode rejection, got {other:?}"),
                }
                assert_eq!(unchanged, "a", "a plan-gated nested call must not run");
            })
            .await;
    }
}
