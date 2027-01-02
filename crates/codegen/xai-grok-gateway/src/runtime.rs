use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::acp::{AcpClient, AcpError, AcpInbound};
use crate::core::{
    command_digest, now_ms, short_preview, truncate_chars, CoreState, DispatchTurn,
    InteractionDraft, LedgerLookup, PromptOutcome, RespondInput, RunAllPlan, RunNowPlan, SteerPrep,
    SubmitResult, ToolUpdateInput, TurnHint,
};
use crate::types::*;
use crate::GatewayConfig;

const WRITE_METHODS: &[&str] = &[
    "session.create",
    "session.rename",
    "turn.submit",
    "turn.steer",
    "turn.cancel",
    "queue.run_now",
    "queue.run_all",
    "approval.respond",
    "interaction.respond",
    "inbox.archive",
];

pub(crate) struct Gateway {
    pub(crate) config: GatewayConfig,
    pub(crate) core: Mutex<CoreState>,
    pub(crate) write_lock: tokio::sync::Mutex<()>,
    pub(crate) acp: Arc<AcpClient>,
    pub(crate) events_tx: broadcast::Sender<EventEnvelope>,
    dispatch_tx: mpsc::UnboundedSender<DispatchTurn>,
}

impl Gateway {
    pub(crate) async fn start(config: GatewayConfig) -> anyhow::Result<Arc<Gateway>> {
        let bin: PathBuf = config
            .agent_bin
            .clone()
            .unwrap_or_else(|| std::env::current_exe().unwrap_or_else(|_| PathBuf::from("grok2")));
        let mut args: Vec<String> = vec![
            "agent".to_string(),
            "--no-leader".to_string(),
            "stdio".to_string(),
        ];
        args.extend(config.agent_args.iter().cloned());
        let (acp, inbound_rx) = AcpClient::spawn(&bin, &args)?;
        let init_params = json!({
            "protocolVersion": 1,
            "clientCapabilities": { "fs": {}, "terminal": false },
            "clientInfo": { "name": "grok-gateway", "version": env!("CARGO_PKG_VERSION") },
        });
        let init_result = match acp
            .request("initialize", init_params, Some(Duration::from_secs(30)))
            .await
        {
            Ok(value) => value,
            Err(err) => {
                acp.kill();
                return Err(anyhow::anyhow!("ACP initialize failed: {err}"));
            }
        };
        let agent_info = init_result
            .get("agentInfo")
            .cloned()
            .or_else(|| init_result.get("agent_info").cloned());
        let epoch = format!("ep-{}", uuid::Uuid::new_v4().simple());
        let mut core_state = CoreState::new(epoch);
        core_state.agent_info = agent_info;
        let (events_tx, _) = broadcast::channel::<EventEnvelope>(2048);
        core_state.set_event_tx(events_tx.clone());
        let (dispatch_tx, mut dispatch_rx) = mpsc::unbounded_channel::<DispatchTurn>();
        let gateway = Arc::new(Gateway {
            config,
            core: Mutex::new(core_state),
            write_lock: tokio::sync::Mutex::new(()),
            acp,
            events_tx,
            dispatch_tx,
        });
        let gw = gateway.clone();
        tokio::spawn(async move {
            while let Some(dispatch) = dispatch_rx.recv().await {
                gw.dispatch_turn(dispatch).await;
            }
        });
        let gw = gateway.clone();
        tokio::spawn(async move {
            dispatch_loop(gw, inbound_rx).await;
        });
        let gw = gateway.clone();
        tokio::spawn(async move {
            expiry_loop(gw).await;
        });
        Ok(gateway)
    }

    pub(crate) fn lock_core(&self) -> std::sync::MutexGuard<'_, CoreState> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn subscribe_events(&self) -> broadcast::Receiver<EventEnvelope> {
        self.events_tx.subscribe()
    }

    pub(crate) fn shutdown(&self) {
        self.acp.kill();
    }

    pub(crate) async fn flush_replies(&self) {
        loop {
            let replies = {
                let mut core = self.lock_core();
                core.drain_replies()
            };
            if replies.is_empty() {
                break;
            }
            for reply in replies {
                if let Err(err) = self.acp.respond(reply.request_id, reply.result).await {
                    tracing::warn!(error = %err, "gateway: failed to send reverse reply to agent");
                }
            }
        }
    }

    // ── agent inbound ──────────────────────────────────────────────────────

    fn handle_notification(&self, method: &str, params: Value) {
        let (method, params) = unwrap_ext(method, params);
        match method.as_str() {
            "session/update" => self.handle_session_update(&params),
            "x.ai/session_notification" => self.handle_xai_notification(&params),
            other => tracing::trace!(method = other, "gateway: ignoring agent notification"),
        }
    }

    fn handle_session_update(&self, params: &Value) {
        let Some(session_id) = get_string(params, &["sessionId", "session_id"]) else {
            return;
        };
        let Some(update) = params.get("update").filter(|v| v.is_object()) else {
            return;
        };
        let Some(kind) = get_str(update, &["sessionUpdate", "session_update"]) else {
            return;
        };
        let now = now_ms();
        match kind {
            "agent_message_chunk" | "agent_thought_chunk" => {
                if let Some(text) = update.get("content").and_then(content_block_text) {
                    let thinking = kind == "agent_thought_chunk";
                    let mut core = self.lock_core();
                    core.note_agent_text(&session_id, &text, thinking, now);
                }
            }
            "tool_call" => {
                if let Some((tool_call_id, title, tool_kind, status, input, output_text, locations)) =
                    parse_tool_payload(update)
                {
                    let data = ToolUpdateInput {
                        session_id,
                        tool_call_id,
                        title,
                        kind: tool_kind,
                        status,
                        input,
                        output_text,
                        locations,
                    };
                    let mut core = self.lock_core();
                    core.note_tool_start(data, now);
                }
            }
            "tool_call_update" => {
                if let Some((tool_call_id, title, tool_kind, status, input, output_text, locations)) =
                    parse_tool_payload(update)
                {
                    let data = ToolUpdateInput {
                        session_id,
                        tool_call_id,
                        title,
                        kind: tool_kind,
                        status,
                        input,
                        output_text,
                        locations,
                    };
                    let mut core = self.lock_core();
                    core.note_tool_update(data, now);
                }
            }
            "session_info_update" => {
                if let Some(title) = get_str(update, &["title"]) {
                    let mut core = self.lock_core();
                    core.set_agent_title(&session_id, title, now);
                }
            }
            other => {
                tracing::trace!(kind = other, "gateway: ignoring session/update kind");
            }
        }
    }

    fn handle_xai_notification(&self, params: &Value) {
        let Some(session_id) = get_string(params, &["sessionId", "session_id"]) else {
            return;
        };
        let Some(update) = params.get("update") else {
            return;
        };
        let Some(kind) = get_str(update, &["sessionUpdate", "session_update"]) else {
            return;
        };
        let now = now_ms();
        match kind {
            "pending_interaction" => {}
            "interaction_resolved" => {
                if let Some(tool_call_id) = get_string(update, &["toolCallId", "tool_call_id"]) {
                    let mut core = self.lock_core();
                    core.handle_agent_interaction_resolved(&session_id, &tool_call_id, now);
                }
            }
            "turn_completed" => {
                let hint = TurnHint {
                    stop_reason: get_string(update, &["stop_reason", "stopReason"]),
                    agent_result: update
                        .get("agent_result")
                        .or_else(|| update.get("agentResult"))
                        .and_then(value_as_text_string),
                    error_kind: get_string(update, &["error_kind", "errorKind"]),
                    usage: update.get("usage").filter(|v| !v.is_null()).cloned(),
                    elapsed_ms: get_u64(update, &["elapsed_ms", "elapsedMs"]),
                };
                let prompt_id = get_string(update, &["prompt_id", "promptId"]);
                let mut core = self.lock_core();
                core.note_turn_completed_hint(&session_id, prompt_id.as_deref(), hint);
            }
            "session_summary_generated" => {
                if let Some(summary) =
                    get_string(update, &["session_summary", "sessionSummary"])
                {
                    let mut core = self.lock_core();
                    core.set_agent_title(&session_id, &summary, now);
                }
            }
            "last_turn_summary" => {
                if let Some(summary) = get_string(update, &["summary"]) {
                    let mut core = self.lock_core();
                    core.set_last_turn_summary(&session_id, &summary, now);
                }
            }
            "model_changed" => {
                if let Some(model) = get_string(update, &["model_id", "modelId"]) {
                    let mut core = self.lock_core();
                    core.set_model(&session_id, Some(model));
                    let _ = core.refresh_session(&session_id, now);
                }
            }
            _ => {}
        }
    }

    async fn handle_reverse_request(&self, id: Value, method: String, params: Value) {
        let (method, params) = unwrap_ext(&method, params);
        match method.as_str() {
            "session/request_permission" => {
                let draft = parse_permission_draft(&id, &params);
                self.register_or_cancel(id, draft, InteractionKind::Permission).await;
            }
            "x.ai/ask_user_question" => {
                let draft = parse_question_draft(&id, &params);
                self.register_or_cancel(id, draft, InteractionKind::Question).await;
            }
            "x.ai/exit_plan_mode" => {
                let draft = parse_plan_draft(&id, &params);
                self.register_or_cancel(id, draft, InteractionKind::PlanApproval).await;
            }
            "x.ai/mcp/elicit" => {
                let draft = parse_elicit_draft(&id, &params);
                self.register_or_cancel(id, draft, InteractionKind::Elicitation).await;
            }
            _ => {
                let _ = self
                    .acp
                    .respond_error(id, -32601, "method not found")
                    .await;
            }
        }
    }

    async fn register_or_cancel(
        &self,
        request_id: Value,
        draft: Option<InteractionDraft>,
        kind: InteractionKind,
    ) {
        let Some(draft) = draft else {
            let _ = self
                .acp
                .respond_error(request_id, -32602, "invalid params")
                .await;
            return;
        };
        if draft.session_id.trim().is_empty() {
            let _ = self
                .acp
                .respond_error(request_id, -32602, "sessionId is required")
                .await;
            return;
        }
        let now = now_ms();
        let outcome = {
            let mut core = self.lock_core();
            core.register_interaction(draft, now)
        };
        if let Err(err) = outcome {
            tracing::warn!(
                code = %err.code,
                message = %err.message,
                "gateway: reverse request not registered; replying cancelled"
            );
            let _ = self.acp.respond(request_id, cancel_reply_for(kind)).await;
        }
    }

    async fn handle_agent_exit(&self, reason: String) {
        let now = now_ms();
        {
            let mut core = self.lock_core();
            core.handle_agent_exit(&reason, now);
        }
        self.acp.fail_all_pending(AcpError::Closed(reason)).await;
        self.flush_replies().await;
    }

    // ── prompt dispatch ────────────────────────────────────────────────────

    fn enqueue_dispatch(&self, dispatch: DispatchTurn) {
        if self.dispatch_tx.send(dispatch).is_err() {
            tracing::warn!("gateway: dispatch channel closed; turn dispatch dropped");
        }
    }

    async fn dispatch_turn(self: &Arc<Self>, dispatch: DispatchTurn) {
        let mut current = Some(dispatch);
        while let Some(d) = current {
            let params = json!({
                "sessionId": d.session_id,
                "prompt": [{"type": "text", "text": d.text}],
                "_meta": {"promptId": d.turn_id, "screenMode": "webui"},
            });
            match self.acp.send_request("session/prompt", params).await {
                Ok((_id, rx)) => {
                    let gw = self.clone();
                    tokio::spawn(async move {
                        gw.prompt_task(d, rx).await;
                    });
                    return;
                }
                Err(err) => {
                    let now = now_ms();
                    let next = {
                        let mut core = self.lock_core();
                        core.finish_turn(
                            &d.session_id,
                            &d.turn_id,
                            PromptOutcome::Failed(err.to_string()),
                            now,
                        )
                        .and_then(|o| o.dispatch_next)
                    };
                    current = next;
                }
            }
        }
    }

    async fn prompt_task(
        self: Arc<Self>,
        dispatch: DispatchTurn,
        rx: oneshot::Receiver<Result<Value, AcpError>>,
    ) {
        let outcome = match rx.await {
            Ok(Ok(value)) => {
                let stop_reason = value
                    .get("stopReason")
                    .or_else(|| value.get("stop_reason"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let usage = value
                    .get("usage")
                    .cloned()
                    .or_else(|| value.get("_meta").and_then(|m| m.get("usage")).cloned())
                    .filter(|v| !v.is_null());
                PromptOutcome::Completed { stop_reason, usage }
            }
            Ok(Err(err)) => PromptOutcome::Failed(err.to_string()),
            Err(_) => PromptOutcome::Failed("agent connection closed".to_string()),
        };
        let guard = self.write_lock.lock().await;
        let now = now_ms();
        let next = {
            let mut core = self.lock_core();
            core.finish_turn(&dispatch.session_id, &dispatch.turn_id, outcome, now)
                .and_then(|o| o.dispatch_next)
        };
        drop(guard);
        if let Some(next) = next {
            self.enqueue_dispatch(next);
        }
        self.flush_replies().await;
    }

    async fn interject(
        &self,
        session_id: &str,
        text: &str,
        interjection_id: &str,
    ) -> Result<(), AcpError> {
        let params = json!({
            "sessionId": session_id,
            "text": text,
            "interjectionId": interjection_id,
            "content": [],
        });
        let result = self
            .acp
            .request("x.ai/interject", params, Some(Duration::from_secs(20)))
            .await?;
        if let Some(err) = result.get("error").filter(|v| !v.is_null()) {
            return Err(AcpError::Transport(format!(
                "agent rejected interject: {err}"
            )));
        }
        Ok(())
    }

    // ── RPC dispatch ───────────────────────────────────────────────────────

    pub(crate) async fn handle_rpc(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        header_client_id: Option<String>,
    ) -> Result<Value, ApiError> {
        let params = if params.is_null() { json!({}) } else { params };
        let obj = params
            .as_object()
            .ok_or_else(|| ApiError::invalid("params must be a JSON object"))?;
        let param_client_id = obj
            .get("client_id")
            .or_else(|| obj.get("clientId"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let client_id = param_client_id
            .or_else(|| {
                header_client_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "anonymous".to_string());
        if WRITE_METHODS.contains(&method) {
            let command_id = obj
                .get("command_id")
                .or_else(|| obj.get("commandId"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::invalid("command_id is required for write methods"))?;
            if command_id.len() > 200 {
                return Err(ApiError::invalid("command_id is too long"));
            }
            let digest = command_digest(method, &params);
            let _guard = self.write_lock.lock().await;
            if let Some(hit) = self.ledger_precheck(method, &command_id, &digest)? {
                return Ok(hit);
            }
            return match method {
                "session.create" => {
                    self.rpc_session_create(method, &params, &command_id, &digest)
                        .await
                }
                "session.rename" => {
                    self.rpc_session_rename(method, &params, &command_id, &digest)
                        .await
                }
                "turn.submit" => {
                    self.rpc_turn_submit(method, &params, &client_id, &command_id, &digest)
                        .await
                }
                "turn.steer" => {
                    self.rpc_turn_steer(method, &params, &client_id, &command_id, &digest)
                        .await
                }
                "turn.cancel" => {
                    self.rpc_turn_cancel(method, &params, &command_id, &digest)
                        .await
                }
                "queue.run_now" => {
                    self.rpc_queue_run_now(method, &params, &command_id, &digest)
                        .await
                }
                "queue.run_all" => {
                    self.rpc_queue_run_all(method, &params, &command_id, &digest)
                        .await
                }
                "approval.respond" => {
                    self.rpc_approval_respond(method, &params, &client_id, &command_id, &digest)
                        .await
                }
                "interaction.respond" => {
                    self.rpc_interaction_respond(
                        method, &params, &client_id, &command_id, &digest,
                    )
                    .await
                }
                "inbox.archive" => {
                    self.rpc_inbox_archive(method, &params, &client_id, &command_id, &digest)
                        .await
                }
                other => Err(ApiError::new(
                    "METHOD_NOT_FOUND",
                    format!("unknown method: {other}"),
                )),
            };
        }
        match method {
            "bootstrap" | "server.info" => {
                let now = now_ms();
                let core = self.lock_core();
                Ok(core.bootstrap_full(now))
            }
            "session.list" | "sessions.list" => {
                let parsed: SessionsQueryParams = parse_params(&params)?;
                let core = self.lock_core();
                if let Some(rev) = parsed.if_none_match_rev {
                    if rev == core.sessions_rev {
                        return Ok(json!({
                            "not_modified": true,
                            "rev": rev,
                            "log_epoch": core.log_epoch(),
                        }));
                    }
                }
                Ok(core.sessions_query_value())
            }
            "session.attach" | "sessions.attach" => {
                let parsed: SessionAttachParams = parse_params(&params)?;
                if parsed.session_id.trim().is_empty() {
                    return Err(ApiError::invalid("session_id is required"));
                }
                let now = now_ms();
                let mut core = self.lock_core();
                core.session_attach(
                    &parsed.session_id,
                    parsed.message_limit,
                    parsed.byte_budget,
                    now,
                )
            }
            "events.pull" => {
                let parsed: EventsPullParams = parse_params(&params)?;
                let core = self.lock_core();
                Ok(core.events_pull(
                    parsed.session_id.as_deref(),
                    parsed.from_seq.unwrap_or(0),
                    parsed.limit,
                    parsed.log_epoch.as_deref(),
                ))
            }
            "events.older" => {
                let parsed: EventsOlderParams = parse_params(&params)?;
                if parsed.session_id.trim().is_empty() {
                    return Err(ApiError::invalid("session_id is required"));
                }
                let now = now_ms();
                let mut core = self.lock_core();
                core.events_older(&parsed, now)
            }
            "refs.get" => {
                let parsed: RefsGetParams = parse_params(&params)?;
                if parsed.ref_id.trim().is_empty() {
                    return Err(ApiError::invalid("ref_id is required"));
                }
                let mut core = self.lock_core();
                core.refs_get(&parsed)
            }
            "inbox.query" => {
                let parsed: InboxQueryParams = parse_params(&params)?;
                let core = self.lock_core();
                Ok(core.inbox_query_value(parsed.include_archived, parsed.limit))
            }
            "outbox.query" => {
                let parsed: OutboxQueryParams = parse_params(&params)?;
                let core = self.lock_core();
                Ok(core.outbox_query_value(parsed.session_id.as_deref(), parsed.limit))
            }
            "commands.query" => {
                let parsed: CommandsQueryParams = parse_params(&params)?;
                let core = self.lock_core();
                Ok(core.commands_query_value(&parsed.command_ids))
            }
            other => Err(ApiError::new(
                "METHOD_NOT_FOUND",
                format!("unknown method: {other}"),
            )),
        }
    }

    fn ledger_precheck(
        &self,
        method: &str,
        command_id: &str,
        digest: &str,
    ) -> Result<Option<Value>, ApiError> {
        let core = self.lock_core();
        match core.ledger.lookup(command_id, digest) {
            LedgerLookup::Hit { result, .. } => {
                let mut value = result;
                if let Value::Object(map) = &mut value {
                    map.insert("command_id".to_string(), json!(command_id));
                    map.insert("replayed".to_string(), json!(true));
                    map.insert("ledger".to_string(), json!(core.ledger.info()));
                }
                Ok(Some(value))
            }
            LedgerLookup::Mismatch { existing_method, .. } => Err(ApiError::conflict(
                "DIGEST_MISMATCH",
                "command_id was already used with a different request",
            )
            .with_data(json!({
                "command_id": command_id,
                "existing_method": existing_method,
                "method": method,
            }))),
            LedgerLookup::Miss => Ok(None),
        }
    }

    fn record_write(
        core: &mut CoreState,
        method: &str,
        command_id: &str,
        digest: &str,
        result: Value,
        now: i64,
    ) -> Value {
        let ledger = core
            .ledger
            .record(command_id, method, digest, result.clone(), now);
        let mut value = result;
        if let Value::Object(map) = &mut value {
            map.insert("command_id".to_string(), json!(command_id));
            map.insert("ledger".to_string(), json!(ledger));
        } else {
            value = json!({
                "result": value,
                "command_id": command_id,
                "ledger": ledger,
            });
        }
        value
    }

    async fn rpc_session_create(
        &self,
        method: &str,
        params: &Value,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        {
            let core = self.lock_core();
            if !core.agent_alive {
                return Err(ApiError::conflict(
                    "AGENT_UNAVAILABLE",
                    "agent process is not running",
                ));
            }
        }
        let parsed: CreateSessionParams = parse_params(params)?;
        let cwd = match parsed
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let path = std::path::Path::new(raw);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    self.config.cwd.join(path)
                }
            }
            None => self.config.cwd.clone(),
        };
        let cwd_string = cwd.to_string_lossy().to_string();
        let result = self
            .acp
            .request(
                "session/new",
                json!({ "cwd": cwd_string, "mcpServers": [] }),
                Some(Duration::from_secs(30)),
            )
            .await
            .map_err(|err| ApiError::new("AGENT_ERROR", format!("session/new failed: {err}")))?;
        let session_id = result
            .get("sessionId")
            .or_else(|| result.get("session_id"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::internal("agent did not return a sessionId"))?
            .to_string();
        let title = parsed
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("新会话")
            .to_string();
        let now = now_ms();
        let mut core = self.lock_core();
        let summary = core.register_session(&session_id, &title, &cwd_string, now)?;
        let result = json!({ "session": summary });
        Ok(Self::record_write(
            &mut core,
            method,
            command_id,
            digest,
            result,
            now,
        ))
    }

    async fn rpc_session_rename(
        &self,
        method: &str,
        params: &Value,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: SessionRenameParams = parse_params(params)?;
        if parsed.session_id.trim().is_empty() {
            return Err(ApiError::invalid("session_id is required"));
        }
        let now = now_ms();
        let mut core = self.lock_core();
        let summary = core.rename_session(
            &parsed.session_id,
            &parsed.title,
            parsed.expected_version,
            now,
        )?;
        let result = json!({ "session": summary });
        Ok(Self::record_write(
            &mut core,
            method,
            command_id,
            digest,
            result,
            now,
        ))
    }

    async fn rpc_turn_submit(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        client_id: &str,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: TurnSubmitParams = parse_params(params)?;
        if parsed.session_id.trim().is_empty() {
            return Err(ApiError::invalid("session_id is required"));
        }
        let now = now_ms();
        let (value, dispatch) = {
            let mut core = self.lock_core();
            let submit = core.prepare_submit(
                &parsed.session_id,
                &parsed.text,
                client_id,
                command_id,
                now,
            )?;
            let result = submit.to_json();
            let dispatch = submit.dispatch.clone();
            let value = Self::record_write(&mut core, method, command_id, digest, result, now);
            (value, dispatch)
        };
        if let Some(dispatch) = dispatch {
            self.enqueue_dispatch(dispatch);
        }
        Ok(value)
    }

    async fn rpc_turn_steer(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        client_id: &str,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: TurnSteerParams = parse_params(params)?;
        if parsed.session_id.trim().is_empty() {
            return Err(ApiError::invalid("session_id is required"));
        }
        let now = now_ms();
        let prep = {
            let mut core = self.lock_core();
            core.prepare_steer(
                &parsed.session_id,
                &parsed.text,
                client_id,
                command_id,
                now,
            )?
        };
        match prep {
            SteerPrep::NewTurn { submit } => {
                let SubmitResult {
                    dispatch,
                    ..
                } = submit.clone();
                let mut result = submit.to_json();
                if let Value::Object(map) = &mut result {
                    map.insert("steered".to_string(), json!(false));
                }
                let value = {
                    let mut core = self.lock_core();
                    Self::record_write(&mut core, method, command_id, digest, result, now)
                };
                if let Some(dispatch) = dispatch {
                    self.enqueue_dispatch(dispatch);
                }
                Ok(value)
            }
            SteerPrep::Existing {
                session_id,
                active_turn_id,
                outbox_id,
            } => match self.interject(&session_id, &parsed.text, command_id).await {
                Ok(()) => {
                    let now2 = now_ms();
                    let value = {
                        let mut core = self.lock_core();
                        match core.complete_steer_existing(
                            &session_id,
                            &active_turn_id,
                            &outbox_id,
                            now2,
                        ) {
                            Ok(done) => {
                                let result = done.to_json();
                                Self::record_write(&mut core, method, command_id, digest, result, now2)
                            }
                            Err(err) => return Err(err),
                        }
                    };
                    self.flush_replies().await;
                    Ok(value)
                }
                Err(err) => {
                    let now2 = now_ms();
                    {
                        let mut core = self.lock_core();
                        core.fail_steer(&outbox_id, &err.to_string(), now2);
                    }
                    Err(ApiError::new(
                        "INTERJECT_FAILED",
                        format!("interject failed: {err}"),
                    ))
                }
            },
        }
    }

    async fn rpc_turn_cancel(
        &self,
        method: &str,
        params: &Value,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: TurnCancelParams = parse_params(params)?;
        if parsed.session_id.trim().is_empty() {
            return Err(ApiError::invalid("session_id is required"));
        }
        let now = now_ms();
        let value = {
            let mut core = self.lock_core();
            let result = core.cancel_turn(&parsed.session_id, now)?;
            Self::record_write(&mut core, method, command_id, digest, result, now)
        };
        if let Err(err) = self
            .acp
            .notify("session/cancel", json!({ "sessionId": parsed.session_id }))
            .await
        {
            tracing::warn!(error = %err, "gateway: failed to send session/cancel");
        }
        self.flush_replies().await;
        Ok(value)
    }

    async fn rpc_queue_run_now(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: QueueRunNowParams = parse_params(params)?;
        if parsed.outbox_id.trim().is_empty() {
            return Err(ApiError::invalid("outbox_id is required"));
        }
        let now = now_ms();
        let plan = {
            let mut core = self.lock_core();
            core.precheck_run_now(&parsed.outbox_id, now)?
        };
        match plan {
            RunNowPlan::Interject {
                session_id,
                active_turn_id,
                outbox_id,
                text,
            } => match self.interject(&session_id, &text, command_id).await {
                Ok(()) => {
                    let now2 = now_ms();
                    let value = {
                        let mut core = self.lock_core();
                        match core.complete_run_now_interject(
                            &session_id,
                            &active_turn_id,
                            &outbox_id,
                            now2,
                        ) {
                            Ok(done) => {
                                let mut result = done.to_json();
                                if let Value::Object(map) = &mut result {
                                    map.insert("session_id".to_string(), json!(session_id));
                                }
                                Self::record_write(&mut core, method, command_id, digest, result, now2)
                            }
                            Err(err) => return Err(err),
                        }
                    };
                    self.flush_replies().await;
                    Ok(value)
                }
                Err(err) => Err(ApiError::new(
                    "INTERJECT_FAILED",
                    format!("interject failed: {err}"),
                )),
            },
            RunNowPlan::Dispatched {
                outbox_id,
                turn_id,
                dispatch,
            } => {
                let now2 = now_ms();
                let value = {
                    let mut core = self.lock_core();
                    let (accepted_seq, session_id) = core
                        .outbox
                        .get(&outbox_id)
                        .map(|o| (o.accepted_seq, o.session_id.clone()))
                        .unwrap_or((0, String::new()));
                    let result = json!({
                        "outbox_id": outbox_id,
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "accepted_seq": accepted_seq,
                        "state": "sent",
                        "steered": false,
                    });
                    Self::record_write(&mut core, method, command_id, digest, result, now2)
                };
                if let Some(dispatch) = dispatch {
                    self.enqueue_dispatch(dispatch);
                }
                Ok(value)
            }
        }
    }

    async fn rpc_queue_run_all(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: QueueRunAllParams = parse_params(params)?;
        if parsed.session_id.trim().is_empty() {
            return Err(ApiError::invalid("session_id is required"));
        }
        let now = now_ms();
        let plan = {
            let mut core = self.lock_core();
            core.precheck_run_all(&parsed.session_id, now)?
        };
        match plan {
            RunAllPlan::Interject {
                session_id,
                active_turn_id,
                outbox_ids,
                text,
            } => match self.interject(&session_id, &text, command_id).await {
                Ok(()) => {
                    let now2 = now_ms();
                    let value = {
                        let mut core = self.lock_core();
                        match core.complete_run_all_interject(
                            &session_id,
                            &active_turn_id,
                            &outbox_ids,
                            now2,
                        ) {
                            Ok(result) => {
                                Self::record_write(&mut core, method, command_id, digest, result, now2)
                            }
                            Err(err) => return Err(err),
                        }
                    };
                    self.flush_replies().await;
                    Ok(value)
                }
                Err(err) => Err(ApiError::new(
                    "INTERJECT_FAILED",
                    format!("interject failed: {err}"),
                )),
            },
            RunAllPlan::Dispatched { dispatch } => {
                let now2 = now_ms();
                let value = {
                    let mut core = self.lock_core();
                    let result = json!({
                        "session_id": parsed.session_id,
                        "steered": false,
                        "count": 0,
                        "dispatched": dispatch.is_some(),
                    });
                    Self::record_write(&mut core, method, command_id, digest, result, now2)
                };
                if let Some(dispatch) = dispatch {
                    self.enqueue_dispatch(dispatch);
                }
                Ok(value)
            }
        }
    }

    async fn rpc_approval_respond(
        &self,
        method: &str,
        params: &Value,
        client_id: &str,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: ApprovalRespondParams = parse_params(params)?;
        let id = parsed.approval_id.trim().to_string();
        if id.is_empty() {
            return Err(ApiError::invalid("approval_id is required"));
        }
        let input = RespondInput {
            option_id: parsed.option_id,
            decision: parsed.decision,
            turn_epoch: parsed.turn_epoch,
            answers: None,
            annotations: None,
            feedback: parsed.feedback,
            content: None,
            client_id: client_id.to_string(),
            command_id: Some(command_id.to_string()),
        };
        let now = now_ms();
        let value = {
            let mut core = self.lock_core();
            let result = core.respond_interaction(&id, &input, now)?;
            let json = result.to_json();
            Self::record_write(&mut core, method, command_id, digest, json, now)
        };
        self.flush_replies().await;
        Ok(value)
    }

    async fn rpc_interaction_respond(
        &self,
        method: &str,
        params: &Value,
        client_id: &str,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: InteractionRespondParams = parse_params(params)?;
        let id = if !parsed.interaction_id.trim().is_empty() {
            parsed.interaction_id.trim().to_string()
        } else {
            String::new()
        };
        if id.is_empty() {
            return Err(ApiError::invalid("interaction_id is required"));
        }
        let input = RespondInput {
            option_id: parsed.option_id,
            decision: parsed.decision,
            turn_epoch: parsed.turn_epoch,
            answers: parsed.answers,
            annotations: parsed.annotations,
            feedback: parsed.feedback,
            content: parsed.content,
            client_id: client_id.to_string(),
            command_id: Some(command_id.to_string()),
        };
        let now = now_ms();
        let value = {
            let mut core = self.lock_core();
            let result = core.respond_interaction(&id, &input, now)?;
            let json = result.to_json();
            Self::record_write(&mut core, method, command_id, digest, json, now)
        };
        self.flush_replies().await;
        Ok(value)
    }

    async fn rpc_inbox_archive(
        &self,
        method: &str,
        params: &Value,
        client_id: &str,
        command_id: &str,
        digest: &str,
    ) -> Result<Value, ApiError> {
        let parsed: InboxArchiveParams = parse_params(params)?;
        if parsed.item_id.trim().is_empty() {
            return Err(ApiError::invalid("item_id is required"));
        }
        let now = now_ms();
        let value = {
            let mut core = self.lock_core();
            let result =
                core.archive_inbox_item(&parsed.item_id, client_id, Some(command_id), now)?;
            Self::record_write(&mut core, method, command_id, digest, result, now)
        };
        self.flush_replies().await;
        Ok(value)
    }
}

async fn dispatch_loop(gateway: Arc<Gateway>, mut rx: mpsc::UnboundedReceiver<AcpInbound>) {
    while let Some(msg) = rx.recv().await {
        match msg {
            AcpInbound::Notification { method, params } => {
                gateway.handle_notification(&method, params);
            }
            AcpInbound::Request { id, method, params } => {
                gateway.handle_reverse_request(id, method, params).await;
            }
            AcpInbound::Response { id, result } => {
                gateway.acp.resolve_response(id, result).await;
            }
            AcpInbound::Exited { reason } => {
                gateway.handle_agent_exit(reason).await;
                break;
            }
        }
        gateway.flush_replies().await;
    }
}

async fn expiry_loop(gateway: Arc<Gateway>) {
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let expired = {
            let mut core = gateway.lock_core();
            core.expire_due_interactions(now_ms())
        };
        if expired > 0 {
            gateway.flush_replies().await;
        }
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, ApiError> {
    serde_json::from_value(params.clone())
        .map_err(|err| ApiError::invalid(format!("invalid params: {err}")))
}

fn unwrap_ext(method: &str, params: Value) -> (String, Value) {
    if method.starts_with('_') {
        if let Value::Object(obj) = &params {
            if let Some(inner_method) = obj.get("method").and_then(|v| v.as_str()) {
                let inner_params = obj.get("params").cloned().unwrap_or(Value::Null);
                return (inner_method.to_string(), inner_params);
            }
        }
        return (method.trim_start_matches('_').to_string(), params);
    }
    (method.to_string(), params)
}

fn get_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let obj = value.as_object()?;
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn get_string(value: &Value, keys: &[&str]) -> Option<String> {
    let obj = value.as_object()?;
    for key in keys {
        if let Some(v) = obj.get(*key) {
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            } else if v.is_number() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn get_bool(value: &Value, keys: &[&str]) -> Option<bool> {
    let obj = value.as_object()?;
    for key in keys {
        if let Some(v) = obj.get(*key).and_then(|v| v.as_bool()) {
            return Some(v);
        }
    }
    None
}

fn get_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    let obj = value.as_object()?;
    for key in keys {
        if let Some(v) = obj.get(*key).and_then(|v| v.as_u64()) {
            return Some(v);
        }
    }
    None
}

fn value_as_text_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => serde_json::to_string(other).ok(),
    }
}

fn content_block_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Object(obj) => {
            let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match kind {
                "text" => obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                "resource_link" => {
                    let name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("resource");
                    let uri = obj.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                    Some(format!("[{name}]({uri})"))
                }
                "resource" => obj
                    .get("resource")
                    .and_then(|r| r.get("text"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                "image" | "audio" => Some(format!("[{kind}]")),
                _ => obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            }
        }
        _ => None,
    }
}

fn tool_content_text(content: Option<&Value>, raw_output: Option<&Value>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut saw_content = false;
    if let Some(content) = content {
        saw_content = true;
        match content {
            Value::Array(items) => {
                for item in items {
                    if let Some(obj) = item.as_object() {
                        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        match kind {
                            "content" => {
                                if let Some(text) =
                                    obj.get("content").and_then(content_block_text)
                                {
                                    parts.push(text);
                                }
                            }
                            "diff" => {
                                let path =
                                    obj.get("path").and_then(|v| v.as_str()).unwrap_or("");
                                let old = obj
                                    .get("oldText")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                let new = obj
                                    .get("newText")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                let mut s = String::new();
                                if !path.is_empty() {
                                    s.push_str(&format!("--- {path}\n+++ {path}\n"));
                                }
                                for line in old.lines() {
                                    s.push('-');
                                    s.push_str(line);
                                    s.push('\n');
                                }
                                for line in new.lines() {
                                    s.push('+');
                                    s.push_str(line);
                                    s.push('\n');
                                }
                                parts.push(s);
                            }
                            "terminal" => {
                                let id = obj
                                    .get("terminalId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                parts.push(format!("[terminal {id}]"));
                            }
                            _ => {
                                if let Some(text) = content_block_text(item) {
                                    parts.push(text);
                                } else if let Ok(encoded) = serde_json::to_string(item) {
                                    parts.push(encoded);
                                }
                            }
                        }
                    } else if let Some(text) = content_block_text(item) {
                        parts.push(text);
                    }
                }
            }
            other => {
                if let Some(text) = content_block_text(other) {
                    parts.push(text);
                }
            }
        }
    }
    let from_content = parts.join("\n");
    let from_raw = raw_output.and_then(|v| match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => serde_json::to_string(other).ok(),
    });
    if !from_content.is_empty() {
        Some(from_content)
    } else if saw_content {
        Some(from_raw.unwrap_or_default())
    } else {
        from_raw
    }
}

#[allow(clippy::type_complexity)]
fn parse_tool_payload(
    update: &Value,
) -> Option<(
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Value>,
    Option<String>,
    Option<Vec<Value>>,
)> {
    let tool_call_id = get_string(update, &["toolCallId", "tool_call_id"])?;
    let title = get_string(update, &["title"]);
    let kind = get_string(update, &["kind"]);
    let status = get_string(update, &["status"]);
    let input = update
        .get("rawInput")
        .or_else(|| update.get("raw_input"))
        .or_else(|| update.get("input"))
        .filter(|v| !v.is_null())
        .cloned();
    let content = update.get("content");
    let raw_output = update
        .get("rawOutput")
        .or_else(|| update.get("raw_output"))
        .or_else(|| update.get("output"));
    let output_text = tool_content_text(content, raw_output);
    let locations = update
        .get("locations")
        .and_then(|v| v.as_array())
        .map(|arr| arr.clone());
    Some((
        tool_call_id,
        title,
        kind,
        status,
        input,
        output_text,
        locations,
    ))
}

fn json_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn cancel_reply_for(kind: InteractionKind) -> Value {
    match kind {
        InteractionKind::Permission => json!({ "outcome": { "outcome": "cancelled" } }),
        InteractionKind::Question | InteractionKind::PlanApproval => {
            json!({ "outcome": "cancelled" })
        }
        InteractionKind::Elicitation => json!({ "outcome": "cancel" }),
    }
}

fn parse_permission_draft(request_id: &Value, params: &Value) -> Option<InteractionDraft> {
    let session_id = get_string(params, &["sessionId", "session_id"])?;
    let tool_call = params.get("toolCall").or_else(|| params.get("tool_call"));
    let tool_call_id = tool_call
        .and_then(|tc| get_string(tc, &["toolCallId", "tool_call_id"]))
        .or_else(|| get_string(params, &["toolCallId", "tool_call_id"]))
        .unwrap_or_else(|| format!("request-{}", json_id_key(request_id)));
    let title = tool_call
        .and_then(|tc| get_string(tc, &["title"]))
        .unwrap_or_else(|| "Tool permission".to_string());
    let raw_input = tool_call
        .and_then(|tc| tc.get("rawInput").or_else(|| tc.get("raw_input")))
        .filter(|v| !v.is_null())
        .cloned();
    let detail = raw_input.as_ref().map(|v| {
        let s = match v {
            Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        };
        truncate_chars(&s, INTERACTION_DETAIL_MAX_CHARS)
    });
    let mut options = Vec::new();
    if let Some(arr) = params.get("options").and_then(|v| v.as_array()) {
        for opt in arr {
            let Some(option_id) = get_string(opt, &["optionId", "option_id", "id"]) else {
                continue;
            };
            let name = get_string(opt, &["name", "label"]).unwrap_or_else(|| option_id.clone());
            let option_kind =
                get_string(opt, &["kind"]).unwrap_or_else(|| "allow_once".to_string());
            options.push(InteractionOption {
                option_id,
                name,
                kind: option_kind,
            });
        }
    }
    if options.is_empty() {
        options.push(InteractionOption {
            option_id: "allow_once".to_string(),
            name: "Allow".to_string(),
            kind: "allow_once".to_string(),
        });
        options.push(InteractionOption {
            option_id: "reject_once".to_string(),
            name: "Reject".to_string(),
            kind: "reject_once".to_string(),
        });
    }
    Some(InteractionDraft {
        session_id,
        tool_call_id,
        kind: InteractionKind::Permission,
        summary: short_preview(&title, 160),
        title,
        detail,
        options,
        questions: Vec::new(),
        mode: get_string(params, &["mode"]),
        plan_content: None,
        plan_truncated: false,
        elicitation: None,
        request_id: Some(request_id.clone()),
    })
}

fn parse_question_draft(request_id: &Value, params: &Value) -> Option<InteractionDraft> {
    let session_id = get_string(params, &["sessionId", "session_id"])?;
    let tool_call_id = get_string(params, &["toolCallId", "tool_call_id"])
        .unwrap_or_else(|| format!("request-{}", json_id_key(request_id)));
    let mut questions = Vec::new();
    if let Some(arr) = params.get("questions").and_then(|v| v.as_array()) {
        for q in arr {
            let Some(question) = get_string(q, &["question"]) else {
                continue;
            };
            let id = get_string(q, &["id"]);
            let multi_select = get_bool(q, &["multiSelect", "multi_select"]).unwrap_or(false);
            let mut options = Vec::new();
            if let Some(opts) = q.get("options").and_then(|v| v.as_array()) {
                for opt in opts {
                    let label = get_string(opt, &["label"]).unwrap_or_default();
                    if label.is_empty() {
                        continue;
                    }
                    let description = get_string(opt, &["description"]).unwrap_or_default();
                    let preview = get_string(opt, &["preview"]);
                    options.push(QuestionOptionView {
                        label,
                        description,
                        preview,
                    });
                }
            }
            questions.push(QuestionView {
                id,
                question,
                options,
                multi_select,
            });
        }
    }
    if questions.is_empty() {
        return None;
    }
    let summary = questions
        .first()
        .map(|q| short_preview(&q.question, 140))
        .unwrap_or_else(|| "Agent asked a question".to_string());
    Some(InteractionDraft {
        session_id,
        tool_call_id,
        kind: InteractionKind::Question,
        title: "Question".to_string(),
        summary,
        detail: None,
        options: Vec::new(),
        questions,
        mode: get_string(params, &["mode"]),
        plan_content: None,
        plan_truncated: false,
        elicitation: None,
        request_id: Some(request_id.clone()),
    })
}

fn parse_plan_draft(request_id: &Value, params: &Value) -> Option<InteractionDraft> {
    let session_id = get_string(params, &["sessionId", "session_id"])?;
    let tool_call_id = get_string(params, &["toolCallId", "tool_call_id"])
        .unwrap_or_else(|| format!("request-{}", json_id_key(request_id)));
    let raw_plan = get_string(params, &["planContent", "plan_content"]);
    let (plan_content, plan_truncated) = match raw_plan {
        Some(plan) => {
            if plan.chars().count() > INTERACTION_DETAIL_MAX_CHARS {
                (
                    Some(truncate_chars(&plan, INTERACTION_DETAIL_MAX_CHARS)),
                    true,
                )
            } else {
                (Some(plan), false)
            }
        }
        None => (None, false),
    };
    Some(InteractionDraft {
        session_id,
        tool_call_id,
        kind: InteractionKind::PlanApproval,
        title: "Plan approval".to_string(),
        summary: "Review the proposed plan".to_string(),
        detail: None,
        options: Vec::new(),
        questions: Vec::new(),
        mode: None,
        plan_content,
        plan_truncated,
        elicitation: None,
        request_id: Some(request_id.clone()),
    })
}

fn parse_elicit_draft(request_id: &Value, params: &Value) -> Option<InteractionDraft> {
    let session_id = get_string(params, &["sessionId", "session_id"])?;
    let tool_call_id = get_string(params, &["toolCallId", "tool_call_id"])
        .unwrap_or_else(|| format!("request-{}", json_id_key(request_id)));
    let server_name =
        get_string(params, &["serverName", "server_name"]).unwrap_or_else(|| "MCP server".to_string());
    let message = get_string(params, &["message"]).unwrap_or_default();
    let mode = get_string(params, &["mode"]).unwrap_or_else(|| "form".to_string());
    let url = get_string(params, &["url"]);
    let requested_schema = params
        .get("requestedSchema")
        .or_else(|| params.get("requested_schema"))
        .filter(|v| !v.is_null())
        .cloned();
    let title = format!("MCP elicitation: {server_name}");
    Some(InteractionDraft {
        session_id,
        tool_call_id,
        kind: InteractionKind::Elicitation,
        summary: short_preview(&message, 160),
        title,
        detail: None,
        options: Vec::new(),
        questions: Vec::new(),
        mode: Some(mode.clone()),
        plan_content: None,
        plan_truncated: false,
        elicitation: Some(ElicitationView {
            server_name,
            message,
            mode,
            url,
            requested_schema,
        }),
        request_id: Some(request_id.clone()),
    })
}
