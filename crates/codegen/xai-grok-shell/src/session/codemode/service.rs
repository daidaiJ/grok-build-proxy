//! Session-scoped Code Mode service.
//!
//! One `codemode` tool call becomes one run or one cell job. The interpreter
//! runs on a dedicated OS thread because Monty is synchronous; nested tool
//! calls cross back to this task over a channel and are executed on the
//! session's `LocalSet`, where the `!Send` actor and its gates live. One-shot
//! runs get a fresh thread; cells keep a persistent [`ReplSession`] on a
//! per-cell thread until terminated.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use xai_grok_codemode::runtime::HostCallBridge;
use xai_grok_codemode::types::{
    CallStatus, CodeError, CodeErrorKind, CodeLanguage, CodeLimits, CodeRequest, CodeResult,
    HostCallError,
};
use xai_grok_codemode::{
    MontyRuntime, MontyTool, ReplSession, ReturnSpill, StoreIndexEntry, StoreValueType,
    normalize_stored_desc, render_result_text_with_spill, run_request,
};
use xai_grok_tools::codemode_usage_ledger::{self, CodemodeRunRecord};
use xai_grok_tools::implementations::grok_build::codemode::{
    CodeModeAction, CodeModeEnvelope, CodeModeRunAck, CodeModeRunRequest, CodemodeRuntimeConfig,
};

use super::super::SessionActor;
use super::catalog::SessionCatalog;
use super::nested;

/// Toolset resource shared with compaction: the keys currently in the
/// session store, without their values, refreshed on every successful write.
#[derive(Clone, Default)]
pub(crate) struct CodeModeStoreIndex {
    entries: Arc<Mutex<Vec<StoreIndexEntry>>>,
}

impl CodeModeStoreIndex {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn replace(&self, entries: Vec<StoreIndexEntry>) {
        *self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = entries;
    }

    pub(crate) fn snapshot(&self) -> Vec<StoreIndexEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Persistent per-session state owned by the service loop.
#[derive(Default)]
pub(super) struct CodeModeSessionState {
    store: BTreeMap<String, Value>,
    store_descs: BTreeMap<String, String>,
    store_bytes: usize,
    store_index: Option<CodeModeStoreIndex>,
    cells: HashMap<String, CellHandle>,
}

struct CellHandle {
    tx: std::sync::mpsc::Sender<CellJob>,
    last_used_ms: Arc<AtomicU64>,
}

impl CellHandle {
    fn touch(&self, now_ms: u64) {
        self.last_used_ms.store(now_ms, Ordering::Relaxed);
    }
}

impl Drop for CellHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(CellJob::Terminate);
    }
}

impl CodeModeSessionState {
    fn with_store_index(mut self, store_index: CodeModeStoreIndex) -> Self {
        self.store_index = Some(store_index);
        self
    }

    fn store_get(&self, key: &str) -> Option<Value> {
        self.store.get(key).cloned()
    }

    fn refresh_store_index(&self) {
        let Some(index) = &self.store_index else {
            return;
        };
        let entries = self
            .store
            .iter()
            .map(|(key, value)| StoreIndexEntry {
                key: key.clone(),
                value_type: StoreValueType::of(value),
                bytes: serde_json::to_vec(value).map(|bytes| bytes.len()).unwrap_or(0),
                desc: self.store_descs.get(key).cloned(),
            })
            .collect();
        index.replace(entries);
    }

    fn store_set(
        &mut self,
        key: String,
        value: Value,
        desc: Option<&str>,
        max_bytes: usize,
        max_entries: usize,
    ) -> Result<(), HostCallError> {
        if self.store.len() >= max_entries && !self.store.contains_key(&key) {
            return Err(HostCallError::rejected(format!(
                "persistent store is limited to {max_entries} keys"
            )));
        }
        let new_len = serde_json::to_vec(&value).map(|bytes| bytes.len()).unwrap_or(0);
        let old_len = self
            .store
            .get(&key)
            .and_then(|old| serde_json::to_vec(old).ok())
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        let projected = self
            .store_bytes
            .saturating_sub(old_len)
            .saturating_add(new_len);
        if projected > max_bytes {
            return Err(HostCallError::rejected(format!(
                "persistent store is limited to {max_bytes} bytes"
            )));
        }
        self.store_bytes = projected;
        self.store.insert(key.clone(), value);
        if let Some(desc) = desc {
            self.store_descs.insert(key, normalize_stored_desc(desc));
        }
        self.refresh_store_index();
        Ok(())
    }

    fn prune_idle_cells(&mut self, idle_ms: u64, now_ms: u64) {
        let stale: Vec<String> = self
            .cells
            .iter()
            .filter(|(_, handle)| {
                now_ms.saturating_sub(handle.last_used_ms.load(Ordering::Relaxed)) >= idle_ms
            })
            .map(|(cell, _)| cell.clone())
            .collect();
        for cell in stale {
            self.cells.remove(&cell);
        }
    }

    fn shutdown(&mut self) {
        for (_, cell) in self.cells.drain() {
            let _ = cell.tx.send(CellJob::Terminate);
        }
    }
}

enum CellJob {
    Feed {
        code: String,
        runtime: MontyRuntime,
        limits: CodeLimits,
        events: mpsc::UnboundedSender<WorkerEvent>,
        cancelled: Arc<AtomicBool>,
    },
    Wait {
        runtime: MontyRuntime,
        limits: CodeLimits,
        events: mpsc::UnboundedSender<WorkerEvent>,
        cancelled: Arc<AtomicBool>,
    },
    Terminate,
}

fn cell_worker_loop(jobs: std::sync::mpsc::Receiver<CellJob>) {
    let mut session: Option<ReplSession> = None;
    while let Ok(job) = jobs.recv() {
        match job {
            CellJob::Terminate => {
                if let Some(mut repl) = session.take() {
                    repl.terminate();
                }
                break;
            }
            CellJob::Feed {
                code,
                runtime,
                limits,
                events,
                cancelled,
            } => {
                let mut repl = session.take().unwrap_or_else(|| ReplSession::new(&limits));
                let mut bridge = ChannelBridge {
                    tx: events.clone(),
                    cancelled,
                };
                let outcome = repl.feed(&code, &runtime, &limits, &mut bridge);
                let _ = bridge.tx.send(WorkerEvent::Done(Box::new(outcome.result)));
                session = Some(repl);
            }
            CellJob::Wait {
                runtime,
                limits,
                events,
                cancelled,
            } => {
                let mut bridge = ChannelBridge {
                    tx: events.clone(),
                    cancelled,
                };
                let result = match session.as_mut() {
                    Some(repl) => repl.resume(&runtime, &limits, &mut bridge).result,
                    None => CodeResult {
                        error: Some(CodeError::new(
                            CodeErrorKind::Runtime,
                            "cell state is not available; terminate and recreate the cell",
                        )),
                        ..CodeResult::default()
                    },
                };
                let _ = bridge.tx.send(WorkerEvent::Done(Box::new(result)));
            }
        }
    }
}

/// Registers the service loop on the session's local set.
pub(crate) fn spawn(
    weak: Weak<SessionActor>,
    mut rx: mpsc::UnboundedReceiver<CodeModeEnvelope>,
    store_index: CodeModeStoreIndex,
) {
    tokio::task::spawn_local(async move {
        let mut state = CodeModeSessionState::default().with_store_index(store_index);
        while let Some((request, ack)) = rx.recv().await {
            let response = match weak.upgrade() {
                Some(session) => run_one_with_state(&session, &mut state, request).await,
                None => CodeModeRunAck::Rejected {
                    code: "codemode_disabled",
                    detail: "the session has ended".to_string(),
                },
            };
            let _ = ack.send(response);
        }
        state.shutdown();
        tracing::debug!("code mode service exiting (channel closed)");
    });
}

/// Runs one `codemode` call with the default state and configured budgets.
pub(super) async fn run_one(session: &SessionActor, request: CodeModeRunRequest) -> CodeModeRunAck {
    let mut state = CodeModeSessionState::default();
    run_one_with_state(session, &mut state, request).await
}

/// Same as [`run_one`], with explicit budgets for tests.
pub(super) async fn run_one_with_limits(
    session: &SessionActor,
    request: CodeModeRunRequest,
    limits: CodeLimits,
) -> CodeModeRunAck {
    let mut state = CodeModeSessionState::default();
    let config = session_config(session).await;
    run_one_inner(session, &mut state, request, &config, limits).await
}

/// Runs one call against a caller-held persistent state (used by the service
/// loop so cells and `store/load` survive across tool calls).
pub(super) async fn run_one_with_state(
    session: &SessionActor,
    state: &mut CodeModeSessionState,
    request: CodeModeRunRequest,
) -> CodeModeRunAck {
    let config = session_config(session).await;
    let limits = limits_from_config(&config);
    run_one_inner(session, state, request, &config, limits).await
}

async fn session_config(session: &SessionActor) -> CodemodeRuntimeConfig {
    let toolset = session.agent.borrow().tool_bridge().toolset();
    toolset
        .get_resource_cloned::<CodemodeRuntimeConfig>()
        .await
        .unwrap_or_default()
}

fn limits_from_config(config: &CodemodeRuntimeConfig) -> CodeLimits {
    let clamped = config.config_limits();
    CodeLimits {
        timeout_ms: clamped.timeout_ms,
        max_tool_calls: clamped.max_tool_calls,
        max_output_bytes: clamped.max_output_bytes,
        max_code_bytes: clamped.max_code_bytes,
        max_recursion: xai_grok_codemode::DEFAULT_MAX_RECURSION,
        max_heap_bytes: clamped.max_heap_bytes,
        max_parallel: clamped.max_parallel,
    }
}

fn apply_request_limits(
    config: &CodemodeRuntimeConfig,
    request: &CodeModeRunRequest,
    mut limits: CodeLimits,
) -> CodeLimits {
    let clamped = config.config_limits();
    limits.timeout_ms = request
        .timeout_ms
        .unwrap_or(limits.timeout_ms)
        .clamp(1, clamped.max_timeout_ms);
    limits.max_output_bytes = request
        .max_output_bytes
        .unwrap_or(limits.max_output_bytes)
        .clamp(256, clamped.max_output_bytes_cap);
    limits
}

struct CodemodeRunMeta<'a> {
    session_id: &'a str,
    parent_call_id: &'a str,
    action: CodeModeAction,
    cell: Option<&'a str>,
    code_bytes: usize,
    catalog_tools: usize,
    turn_id: Option<u64>,
}

async fn run_one_inner(
    session: &SessionActor,
    state: &mut CodeModeSessionState,
    request: CodeModeRunRequest,
    config: &CodemodeRuntimeConfig,
    limits: CodeLimits,
) -> CodeModeRunAck {
    let limits = apply_request_limits(config, &request, limits);
    let clamped_config = config.config_limits();
    let now_ms = codemode_usage_ledger::now_unix_ms();
    state.prune_idle_cells(clamped_config.cell_idle_timeout_ms, now_ms);
    let session_id = session.session_info.id.0.to_string();
    let toolset = session.agent.borrow().tool_bridge().toolset();
    let session_catalog = match SessionCatalog::build(&toolset, config) {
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
    )
    .with_direct_only(session_catalog.direct_only.clone());
    let run_meta = CodemodeRunMeta {
        session_id: session_id.as_str(),
        parent_call_id: request.parent_call_id.as_str(),
        action: request.action,
        cell: request.cell.as_deref(),
        code_bytes: request.code.len(),
        catalog_tools: session_catalog.catalog.len(),
        turn_id: Some(session.current_turn_number.get()).filter(|turn| *turn > 0),
    };

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(limits.timeout_ms);
    xai_grok_telemetry::unified_log::info(
        "shell.codemode.started",
        Some(session_id.as_str()),
        Some(json!({
            "parent_call_id": request.parent_call_id.as_str(),
            "cell": request.cell.as_deref(),
            "action": request.action.as_str(),
            "code_bytes": request.code.len(),
            "timeout_ms": limits.timeout_ms,
            "max_output_bytes": limits.max_output_bytes,
            "catalog_tools": session_catalog.catalog.len(),
            "catalog_digest": session_catalog.catalog.digest(),
        })),
    );

    let cell_id = request.cell.clone();
    match request.action {
        CodeModeAction::Terminate => {
            let Some(cell) = cell_id else {
                return rejected_cell_required();
            };
            let removed = state.cells.remove(&cell);
            if removed.is_none() {
                return cell_not_found(&cell);
            }
            if let Some(handle) = removed {
                let _ = handle.tx.send(CellJob::Terminate);
            }
            let result = CodeResult {
                value: Some(json!({ "cell": cell, "terminated": true })),
                duration_ms: elapsed_ms(started),
                ..CodeResult::default()
            };
            return finish_result(
                session,
                &run_meta,
                result,
                false,
                false,
                &limits,
                started,
                0,
            )
            .await;
        }
        CodeModeAction::Wait => {
            let Some(cell) = cell_id else {
                return rejected_cell_required();
            };
            let handle = match state.cells.get(&cell) {
                Some(handle) => {
                    handle.touch(now_ms);
                    handle.tx.clone()
                }
                None => return cell_not_found(&cell),
            };
            let (event_tx, event_rx) = mpsc::unbounded_channel();
            let job = CellJob::Wait {
                runtime,
                limits: limits.clone(),
                events: event_tx,
                cancelled: request.cancelled.clone(),
            };
            if handle.send(job).is_err() {
                state.cells.remove(&cell);
                return cell_not_found(&cell);
            }
            return pump_events(
                session,
                state,
                &session_catalog,
                &request,
                &limits,
                config,
                event_rx,
                started,
                deadline,
                &run_meta,
            )
            .await;
        }
        CodeModeAction::Run => {
            if request.code.trim().is_empty() {
                return CodeModeRunAck::Rejected {
                    code: "codemode_invalid_input",
                    detail: "`code` must not be empty".to_string(),
                };
            }
            if request.code.len() > limits.max_code_bytes {
                let result = CodeResult {
                    error: Some(CodeError::new(
                        CodeErrorKind::Host,
                        format!(
                            "code is {} bytes; the limit is {}",
                            request.code.len(),
                            limits.max_code_bytes
                        ),
                    )),
                    duration_ms: elapsed_ms(started),
                    ..CodeResult::default()
                };
                return finish_result(
                    session,
                    &run_meta,
                    result,
                    false,
                    false,
                    &limits,
                    started,
                    0,
                )
                .await;
            }
            let (event_tx, event_rx) = mpsc::unbounded_channel();
            if let Some(cell) = cell_id {
                let handle = if let Some(handle) = state.cells.get(&cell) {
                    handle.touch(now_ms);
                    handle.tx.clone()
                } else {
                    if state.cells.len() >= clamped_config.max_cells {
                        return CodeModeRunAck::Rejected {
                            code: "codemode_cell_limit",
                            detail: format!(
                                "at most {} Code Mode cells may be active in a session; terminate an unused cell with action=\"terminate\" before creating another",
                                clamped_config.max_cells
                            ),
                        };
                    }
                    let (job_tx, job_rx) = std::sync::mpsc::channel::<CellJob>();
                    let thread_name = format!("codemode-cell-{}", cell.chars().take(16).collect::<String>());
                    let spawned = std::thread::Builder::new()
                        .name(thread_name)
                        .spawn(move || cell_worker_loop(job_rx));
                    if let Err(error) = spawned {
                        return CodeModeRunAck::Rejected {
                            code: "codemode_runtime_unavailable",
                            detail: format!(
                                "could not start the Code Mode cell thread: {error}"
                            ),
                        };
                    }
                    state.cells.insert(
                        cell.clone(),
                        CellHandle {
                            tx: job_tx.clone(),
                            last_used_ms: Arc::new(AtomicU64::new(now_ms)),
                        },
                    );
                    job_tx
                };
                let job = CellJob::Feed {
                    code: request.code.clone(),
                    runtime,
                    limits: limits.clone(),
                    events: event_tx,
                    cancelled: request.cancelled.clone(),
                };
                if handle.send(job).is_err() {
                    state.cells.remove(&cell);
                    return cell_not_found(&cell);
                }
            } else {
                let code_request = CodeRequest {
                    code: request.code.clone(),
                    language: CodeLanguage::Python,
                    limits: limits.clone(),
                    parent_call_id: request.parent_call_id.clone(),
                    turn_id: Some(session.current_turn_number.get())
                        .filter(|turn| *turn > 0),
                    catalog_digest: session_catalog.catalog.digest().to_string(),
                };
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
                        detail: format!(
                            "could not start the Code Mode interpreter thread: {error}"
                        ),
                    };
                }
            }
            pump_events(
                session,
                state,
                &session_catalog,
                &request,
                &limits,
                config,
                event_rx,
                started,
                deadline,
                &run_meta,
            )
            .await
        }
    }
}

fn rejected_cell_required() -> CodeModeRunAck {
    CodeModeRunAck::Rejected {
        code: "codemode_invalid_input",
        detail: "`cell` is required for action `wait` or `terminate`".to_string(),
    }
}

fn cell_not_found(cell: &str) -> CodeModeRunAck {
    CodeModeRunAck::Rejected {
        code: "codemode_cell_not_found",
        detail: format!("no active Code Mode cell named `{cell}`"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn pump_events(
    session: &SessionActor,
    state: &mut CodeModeSessionState,
    session_catalog: &SessionCatalog,
    request: &CodeModeRunRequest,
    limits: &CodeLimits,
    config: &CodemodeRuntimeConfig,
    mut event_rx: mpsc::UnboundedReceiver<WorkerEvent>,
    started: Instant,
    deadline: tokio::time::Instant,
    meta: &CodemodeRunMeta<'_>,
) -> CodeModeRunAck {
    let session_id = meta.session_id;
    let mut calls = 0u32;
    let mut timed_out = false;
    let mut cancelled = false;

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
                        return finish_result(
                            session,
                            meta,
                            *result,
                            timed_out,
                            cancelled,
                            limits,
                            started,
                            calls,
                        )
                        .await;
                    }
                    Some(WorkerEvent::Call { name, args, reply }) => {
                        let outcome = if calls >= limits.max_tool_calls {
                            Err(HostCallError::LimitExceeded {
                                limit: limits.max_tool_calls,
                            })
                        } else {
                            calls = calls.saturating_add(1);
                            let seq = calls;
                            let nested_started = Instant::now();
                            let outcome = tokio::select! {
                                biased;
                                _ = request.cancel_notify.notified() => {
                                    request.cancelled.store(true, Ordering::SeqCst);
                                    cancelled = true;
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
                                    seq,
                                    &name,
                                    args.clone(),
                                ) => result,
                            };
                            log_nested_call(
                                session_id,
                                &request.parent_call_id,
                                seq,
                                &name,
                                &outcome,
                                nested_started.elapsed().as_millis() as u64,
                                args_bytes(&args),
                            );
                            outcome
                        };
                        let stopped = matches!(&outcome, Err(HostCallError::Cancelled));
                        let reply_value = outcome.map(|nested| {
                            json!({
                                "text": nested.text,
                                "output": nested.output,
                            })
                        });
                        let _ = reply.send(reply_value);
                        if stopped {
                            request.cancelled.store(true, Ordering::SeqCst);
                            if !timed_out {
                                cancelled = true;
                            }
                            break;
                        }
                    }
                    Some(WorkerEvent::BatchCall { calls: batch, reply }) => {
                        let batch_len = batch.len();
                        let (results, batch_cancelled, batch_timed_out): (
                            Vec<Result<nested::NestedResult, HostCallError>>,
                            bool,
                            bool,
                        ) = if calls.saturating_add(batch_len as u32) > limits.max_tool_calls {
                                let limit = limits.max_tool_calls;
                                (batch.iter().map(|_| Err(HostCallError::LimitExceeded { limit })).collect(), false, false)
                            } else {
                                let base = calls;
                                calls = calls.saturating_add(batch_len as u32);
                                let seqs: Vec<u32> = (0..batch_len)
                                    .map(|offset| base.saturating_add(offset as u32).saturating_add(1))
                                    .collect();
                                let batch_started = Instant::now();
                                let (outcomes, was_cancelled, was_timed_out) = run_batch_calls(
                                    session,
                                    session_catalog,
                                    request,
                                    deadline,
                                    &batch,
                                    &seqs,
                                    limits.max_parallel.clamp(1, 16) as usize,
                                )
                                .await;
                                let duration_ms = batch_started.elapsed().as_millis() as u64;
                                for (((name, args), seq), outcome) in batch.iter().zip(seqs.iter()).zip(outcomes.iter()) {
                                    log_nested_call(
                                        session_id,
                                        &request.parent_call_id,
                                        *seq,
                                        name,
                                        outcome,
                                        duration_ms,
                                        args_bytes(args),
                                    );
                                }
                                (outcomes, was_cancelled, was_timed_out)
                            };
                        if batch_cancelled || batch_timed_out {
                            request.cancelled.store(true, Ordering::SeqCst);
                            cancelled = cancelled || batch_cancelled;
                            timed_out = timed_out || batch_timed_out;
                        }
                        let stopped = results
                            .iter()
                            .any(|outcome| matches!(outcome, Err(HostCallError::Cancelled)));
                        let reply_value = results
                            .into_iter()
                            .map(|outcome| {
                                outcome.map(|nested| {
                                    json!({
                                        "text": nested.text,
                                        "output": nested.output,
                                    })
                                })
                            })
                            .collect();
                        let _ = reply.send(reply_value);
                        if stopped {
                            request.cancelled.store(true, Ordering::SeqCst);
                            if !timed_out {
                                cancelled = true;
                            }
                            break;
                        }
                    }
                    Some(WorkerEvent::StoreGet { key, reply }) => {
                        let _ = reply.send(state.store_get(&key));
                    }
                    Some(WorkerEvent::StoreSet {
                        key,
                        value,
                        desc,
                        reply,
                    }) => {
                        let outcome = state.store_set(
                            key,
                            value,
                            desc.as_deref(),
                            config.max_store_bytes,
                            config.max_store_entries,
                        );
                        let _ = reply.send(outcome);
                    }
                    None => {
                        let result = CodeResult {
                            error: Some(CodeError::new(
                                CodeErrorKind::Runtime,
                                "the Code Mode interpreter stopped before returning a result",
                            )),
                            duration_ms: elapsed_ms(started),
                            ..CodeResult::default()
                        };
                        return finish_result(
                            session,
                            meta,
                            result,
                            timed_out,
                            cancelled,
                            limits,
                            started,
                            calls,
                        )
                        .await;
                    }
                }
            }
        }
    }

    let result = CodeResult {
        duration_ms: elapsed_ms(started),
        ..CodeResult::default()
    };
    finish_result(
        session,
        meta,
        result,
        timed_out,
        cancelled,
        limits,
        started,
        calls,
    )
    .await
}

async fn run_batch_calls(
    session: &SessionActor,
    session_catalog: &SessionCatalog,
    request: &CodeModeRunRequest,
    deadline: tokio::time::Instant,
    batch: &[(String, Value)],
    seqs: &[u32],
    max_parallel: usize,
) -> (
    Vec<Result<nested::NestedResult, HostCallError>>,
    bool,
    bool,
) {
    let mut outcomes = Vec::with_capacity(batch.len());
    let mut cancelled = false;
    let mut timed_out = false;
    for (chunk, seq_chunk) in batch.chunks(max_parallel).zip(seqs.chunks(max_parallel)) {
        let futures = chunk
            .iter()
            .zip(seq_chunk.iter())
            .map(|((name, args), seq)| {
                let name = name.clone();
                let args = args.clone();
                let seq = *seq;
                async move {
                    nested::execute(
                        session,
                        &session_catalog.catalog,
                        &request.parent_call_id,
                        seq,
                        &name,
                        args,
                    )
                    .await
                }
            });
        let mut chunk_cancelled = false;
        let mut chunk_timed_out = false;
        let chunk_outcome = tokio::select! {
            biased;
            _ = request.cancel_notify.notified() => {
                chunk_cancelled = true;
                None
            }
            _ = tokio::time::sleep_until(deadline) => {
                chunk_timed_out = true;
                None
            }
            results = futures::future::join_all(futures) => Some(results),
        };
        match chunk_outcome {
            Some(results) => {
                outcomes.extend(results);
                if outcomes
                    .iter()
                    .any(|outcome| matches!(outcome, Err(HostCallError::Cancelled)))
                {
                    break;
                }
            }
            None => {
                let remaining = batch.len() - outcomes.len();
                outcomes.extend((0..remaining).map(|_| Err(HostCallError::Cancelled)));
                cancelled = chunk_cancelled;
                timed_out = chunk_timed_out;
                break;
            }
        }
    }
    (outcomes, cancelled, timed_out)
}

fn args_bytes(args: &Value) -> usize {
    serde_json::to_vec(args).map(|bytes| bytes.len()).unwrap_or(0)
}

fn log_nested_call(
    session_id: &str,
    parent_call_id: &str,
    seq: u32,
    name: &str,
    outcome: &Result<nested::NestedResult, HostCallError>,
    duration_ms: u64,
    input_bytes: usize,
) {
    let (status, result_bytes, error) = match outcome {
        Ok(result) => (
            "ok",
            serde_json::to_vec(&result.output)
                .map(|bytes| bytes.len())
                .unwrap_or(0),
            None,
        ),
        Err(HostCallError::Cancelled) => ("cancelled", 0, Some("cancelled".to_string())),
        Err(error) => ("error", 0, Some(error.to_string())),
    };
    xai_grok_telemetry::unified_log::info(
        "shell.codemode.nested_call",
        Some(session_id),
        Some(json!({
            "parent_call_id": parent_call_id,
            "seq": seq,
            "tool": name,
            "status": status,
            "input_bytes": input_bytes,
            "result_bytes": result_bytes,
            "duration_ms": duration_ms,
            "error": error,
        })),
    );
}

#[allow(clippy::too_many_arguments)]
async fn finish_result(
    session: &SessionActor,
    meta: &CodemodeRunMeta<'_>,
    mut result: CodeResult,
    timed_out: bool,
    cancelled: bool,
    limits: &CodeLimits,
    started: Instant,
    calls: u32,
) -> CodeModeRunAck {
    if timed_out {
        result.error = Some(CodeError::timeout(limits.timeout_ms));
    } else if cancelled && result.error.is_none() {
        result.error = Some(CodeError::cancelled());
    }
    if result.duration_ms == 0 {
        result.duration_ms = elapsed_ms(started);
    }
    let value_bytes = result
        .value
        .as_ref()
        .and_then(|value| serde_json::to_vec(value).ok())
        .map(|bytes| bytes.len())
        .unwrap_or(0);
    let (mut text, report) = render_result_text_with_spill(&result, limits.max_output_bytes, None);
    if report.is_some()
        && let Some(value) = result.value.as_ref()
    {
        let spill = spill_return_artifact(session, meta.parent_call_id, value).await;
        match &spill {
            ReturnSpill::Saved { path } => {
                xai_grok_telemetry::unified_log::info(
                    "shell.codemode.return_spill",
                    Some(meta.session_id),
                    Some(json!({
                        "parent_call_id": meta.parent_call_id,
                        "action": meta.action.as_str(),
                        "cell": meta.cell,
                        "status": "saved",
                        "path": path,
                        "value_bytes": value_bytes,
                    })),
                );
            }
            ReturnSpill::Failed { error } => {
                xai_grok_telemetry::unified_log::warn(
                    "shell.codemode.return_spill",
                    Some(meta.session_id),
                    Some(json!({
                        "parent_call_id": meta.parent_call_id,
                        "action": meta.action.as_str(),
                        "cell": meta.cell,
                        "status": "failed",
                        "error": error,
                        "value_bytes": value_bytes,
                    })),
                );
            }
        }
        let (rendered, _) =
            render_result_text_with_spill(&result, limits.max_output_bytes, Some(&spill));
        text = rendered;
    }
    let failed_nested_calls = result
        .tool_calls
        .iter()
        .filter(|trace| trace.status != CallStatus::Ok)
        .count() as u32;
    let mut tool_counts: BTreeMap<String, u32> = BTreeMap::new();
    for trace in &result.tool_calls {
        *tool_counts.entry(trace.name.clone()).or_insert(0) += 1;
    }
    let ctx = json!({
        "parent_call_id": meta.parent_call_id,
        "action": meta.action.as_str(),
        "cell": meta.cell,
        "turn_id": meta.turn_id,
        "code_bytes": meta.code_bytes,
        "catalog_tools": meta.catalog_tools,
        "duration_ms": result.duration_ms,
        "nested_calls": calls,
        "failed_nested_calls": failed_nested_calls,
        "tool_calls": result.tool_calls.len(),
        "output_bytes": result.output.len(),
        "value_bytes": value_bytes,
        "rendered_bytes": text.len(),
        "images": result.images.len(),
        "warnings": result.warnings.len(),
        "logs_truncated": result.logs_truncated,
        "code_truncated": result.code_truncated,
        "error_kind": result.error.as_ref().map(|error| error.kind.as_str()),
        "error": result.error.as_ref().map(|error| error.message.lines().next().unwrap_or("").to_string()),
    });
    codemode_usage_ledger::record(
        &xai_grok_config::grok_home(),
        CodemodeRunRecord {
            ts_unix_ms: 0,
            session_id: Some(meta.session_id.to_string()),
            turn_id: meta.turn_id,
            action: meta.action.as_str().to_string(),
            cell: meta.cell.map(str::to_string),
            nested_calls: calls,
            failed_nested_calls,
            tool_calls: result.tool_calls.len() as u32,
            duration_ms: result.duration_ms,
            code_bytes: meta.code_bytes,
            output_bytes: result.output.len(),
            value_bytes,
            rendered_bytes: text.len(),
            catalog_tools: meta.catalog_tools,
            images: result.images.len(),
            warnings: result.warnings.len(),
            logs_truncated: result.logs_truncated,
            code_truncated: result.code_truncated,
            ok: result.error.is_none(),
            error_kind: result
                .error
                .as_ref()
                .map(|error| error.kind.as_str().to_string()),
            error: result.error.as_ref().map(|error| {
                error
                    .message
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(240)
                    .collect()
            }),
            tools: tool_counts,
        },
    );
    if result.error.is_some() {
        xai_grok_telemetry::unified_log::warn(
            "shell.codemode.failed",
            Some(meta.session_id),
            Some(ctx),
        );
    } else {
        xai_grok_telemetry::unified_log::info(
            "shell.codemode.completed",
            Some(meta.session_id),
            Some(ctx),
        );
    }
    CodeModeRunAck::Completed { text }
}

async fn spill_return_artifact(
    session: &SessionActor,
    call_id: &str,
    value: &Value,
) -> ReturnSpill {
    let session_info = session.session_info.clone();
    let call_id = call_id.to_string();
    let value = value.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
        let session_dir = crate::session::persistence::ensure_owner_only_session_dir(&session_info)
            .map_err(|error| format!("session directory unavailable: {error}"))?;
        write_return_artifact(&session_dir, &call_id, &value)
    })
    .await;
    match outcome {
        Ok(Ok(path)) => ReturnSpill::Saved {
            path: path.to_string_lossy().into_owned(),
        },
        Ok(Err(error)) => ReturnSpill::Failed { error },
        Err(error) => ReturnSpill::Failed {
            error: format!("artifact write task failed: {error}"),
        },
    }
}

fn write_return_artifact(
    session_dir: &Path,
    call_id: &str,
    value: &Value,
) -> Result<PathBuf, String> {
    let dir = session_dir.join("tool-outputs");
    xai_grok_config::create_dir_all_owner_only(&dir)
        .map_err(|error| format!("create tool-outputs directory: {error}"))?;
    let path = dir.join(format!(
        "codemode-{}.json",
        sanitize_artifact_call_id(call_id)
    ));
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("encode return value: {error}"))?;
    xai_grok_config::fs_atomic::write_user_file_atomically(&path, &text, Some(0o600))
        .map_err(|error| format!("write artifact: {error}"))?;
    Ok(path)
}

fn sanitize_artifact_call_id(call_id: &str) -> String {
    const MAX_CHARS: usize = 96;
    let mut out = String::new();
    let mut changed = false;
    for (index, ch) in call_id.chars().enumerate() {
        if index >= MAX_CHARS {
            changed = true;
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            changed = true;
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("call");
    }
    if changed {
        let hash = call_id.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        out.push_str(&format!("-{hash:016x}"));
    }
    out
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Messages from the interpreter thread to the session task.
enum WorkerEvent {
    Call {
        name: String,
        args: Value,
        reply: std::sync::mpsc::SyncSender<Result<Value, HostCallError>>,
    },
    BatchCall {
        calls: Vec<(String, Value)>,
        reply: std::sync::mpsc::SyncSender<Vec<Result<Value, HostCallError>>>,
    },
    StoreGet {
        key: String,
        reply: std::sync::mpsc::SyncSender<Option<Value>>,
    },
    StoreSet {
        key: String,
        value: Value,
        desc: Option<String>,
        reply: std::sync::mpsc::SyncSender<Result<(), HostCallError>>,
    },
    Done(Box<CodeResult>),
}

struct ChannelBridge {
    tx: mpsc::UnboundedSender<WorkerEvent>,
    cancelled: Arc<AtomicBool>,
}

fn cancelled_batch(len: usize) -> Vec<Result<Value, HostCallError>> {
    (0..len).map(|_| Err(HostCallError::Cancelled)).collect()
}

impl HostCallBridge for ChannelBridge {
    fn call(
        &mut self,
        name: &str,
        args: Value,
    ) -> Result<Value, HostCallError> {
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

    fn call_batch(
        &mut self,
        calls: Vec<(String, Value)>,
    ) -> Vec<Result<Value, HostCallError>> {
        let len = calls.len();
        if self.cancelled.load(Ordering::SeqCst) {
            return cancelled_batch(len);
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if self
            .tx
            .send(WorkerEvent::BatchCall {
                calls,
                reply: reply_tx,
            })
            .is_err()
        {
            return cancelled_batch(len);
        }
        match reply_rx.recv() {
            Ok(mut results) => {
                results.truncate(len);
                while results.len() < len {
                    results.push(Err(HostCallError::Cancelled));
                }
                results
            }
            Err(_) => cancelled_batch(len),
        }
    }

    fn store_get(&mut self, key: &str) -> Option<Value> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(WorkerEvent::StoreGet {
                key: key.to_string(),
                reply: reply_tx,
            })
            .ok()?;
        reply_rx.recv().ok().flatten()
    }

    fn store_set(
        &mut self,
        key: &str,
        value: Value,
        desc: Option<&str>,
    ) -> Result<(), HostCallError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(WorkerEvent::StoreSet {
                key: key.to_string(),
                value,
                desc: desc.map(str::to_string),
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
            cell: None,
            action: CodeModeAction::Run,
            timeout_ms: None,
            max_output_bytes: None,
            parent_call_id: "call-parent".to_string(),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn cell_request(cell: &str, action: CodeModeAction, code: &str) -> CodeModeRunRequest {
        CodeModeRunRequest {
            code: code.to_string(),
            cell: Some(cell.to_string()),
            action,
            timeout_ms: None,
            max_output_bytes: None,
            parent_call_id: "call-cell".to_string(),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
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

    #[tokio::test(flavor = "current_thread")]
    async fn nested_edit_tool_is_available_to_scripts() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(read_and_edit_toolset()).await;
                let dir = std::env::temp_dir().join(format!("codemode-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let path = dir.join("edit.txt");
                std::fs::write(&path, "before").expect("write temp file");
                let path_json =
                    serde_json::to_string(&path.display().to_string()).expect("json path");
                let code = format!(
                    "return search_replace(file_path={path_json}, old_string='before', new_string='after')['text']"
                );
                let text = completed_text(run_one(&actor, request(&code)).await);
                let content = std::fs::read_to_string(&path).unwrap_or_default();
                let _ = std::fs::remove_dir_all(&dir);
                assert!(text.contains("code_mode: ok"), "{text}");
                assert!(content.contains("after"), "content: {content}");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn persistent_cell_and_store_survive_across_calls() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let mut state = CodeModeSessionState::default();

                let first = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        cell_request("c1", CodeModeAction::Run, "count = 2\nstore('k', 5)\nreturn count"),
                    )
                    .await,
                );
                assert!(first.contains("result: 2"), "{first}");

                let second = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        cell_request("c1", CodeModeAction::Run, "count += 3\nreturn count + load('k')"),
                    )
                    .await,
                );
                assert!(second.contains("result: 10"), "{second}");

                let suspended = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        cell_request("c1", CodeModeAction::Run, "yield_control('paused')"),
                    )
                    .await,
                );
                assert!(suspended.contains("paused"), "{suspended}");

                let resumed = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        cell_request("c1", CodeModeAction::Wait, ""),
                    )
                    .await,
                );
                assert!(resumed.contains("code_mode: ok"), "{resumed}");

                let terminated = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        cell_request("c1", CodeModeAction::Terminate, ""),
                    )
                    .await,
                );
                assert!(terminated.contains("terminated"), "{terminated}");

                match run_one_with_state(
                    &actor,
                    &mut state,
                    cell_request("c1", CodeModeAction::Wait, ""),
                )
                .await
                {
                    CodeModeRunAck::Rejected { code, .. } => {
                        assert_eq!(code, "codemode_cell_not_found")
                    }
                    other => panic!("expected cell-not-found, got {other:?}"),
                }
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn one_shot_store_persists_across_scripts() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let mut state = CodeModeSessionState::default();
                let first = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        request("store('persisted', {'n': 7})\nreturn load('persisted')"),
                    )
                    .await,
                );
                assert!(first.contains("result: {\"n\":7}"), "{first}");
                let second = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        request("return load('persisted')['n']"),
                    )
                    .await,
                );
                assert!(second.contains("result: 7"), "{second}");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn script_errors_suggest_close_tool_names() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let text = completed_text(run_one(&actor, request("return readfile(target_file='x')")).await);
                assert!(text.contains("read_file"), "{text}");
            })
            .await;
    }

    #[test]
    fn request_overrides_clamp_to_config_caps() {
        let config = CodemodeRuntimeConfig::default();
        let base = limits_from_config(&config);
        let mut req = request("return 1");
        req.timeout_ms = Some(u64::MAX);
        req.max_output_bytes = Some(usize::MAX);
        let limits = apply_request_limits(&config, &req, base.clone());
        assert_eq!(limits.timeout_ms, config.max_timeout_ms);
        assert_eq!(limits.max_output_bytes, config.max_output_bytes_cap);

        req.timeout_ms = Some(5_000);
        req.max_output_bytes = Some(1_000);
        let limits = apply_request_limits(&config, &req, base.clone());
        assert_eq!(limits.timeout_ms, 5_000);
        assert_eq!(limits.max_output_bytes, 1_000);

        req.timeout_ms = None;
        req.max_output_bytes = None;
        let limits = apply_request_limits(&config, &req, base.clone());
        assert_eq!(limits.timeout_ms, base.timeout_ms);
        assert_eq!(limits.max_output_bytes, base.max_output_bytes);
    }

    #[test]
    fn prune_idle_cells_removes_stale_cells() {
        let mut state = CodeModeSessionState::default();
        let (fresh_tx, _fresh_rx) = std::sync::mpsc::channel();
        let (stale_tx, _stale_rx) = std::sync::mpsc::channel();
        state.cells.insert(
            "fresh".to_string(),
            CellHandle {
                tx: fresh_tx,
                last_used_ms: Arc::new(AtomicU64::new(900)),
            },
        );
        state.cells.insert(
            "stale".to_string(),
            CellHandle {
                tx: stale_tx,
                last_used_ms: Arc::new(AtomicU64::new(100)),
            },
        );
        state.prune_idle_cells(500, 1_000);
        assert!(state.cells.contains_key("fresh"));
        assert!(!state.cells.contains_key("stale"));
    }

    #[test]
    fn store_index_snapshot_tracks_sorted_keys_types_sizes_and_descriptions() {
        let index = CodeModeStoreIndex::new();
        let mut state = CodeModeSessionState::default().with_store_index(index.clone());
        state
            .store_set("b".to_string(), json!({"n": 1}), Some("first"), 4096, 8)
            .expect("store b");
        state
            .store_set("a".to_string(), json!([1, 2, 3]), None, 4096, 8)
            .expect("store a");

        let snapshot = index.snapshot();
        let keys: Vec<&str> = snapshot.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, vec!["a", "b"]);
        let first = snapshot.first().expect("first entry");
        assert_eq!(first.value_type, StoreValueType::Array);
        assert_eq!(
            first.bytes,
            serde_json::to_vec(&json!([1, 2, 3]))
                .expect("serialize array")
                .len()
        );
        assert_eq!(first.desc, None);
        let second = snapshot.get(1).expect("second entry");
        assert_eq!(second.value_type, StoreValueType::Object);
        assert_eq!(second.desc.as_deref(), Some("first"));
        assert_eq!(
            second.bytes,
            serde_json::to_vec(&json!({"n": 1}))
                .expect("serialize object")
                .len()
        );

        state
            .store_set("b".to_string(), json!({"n": 2}), None, 4096, 8)
            .expect("rewrite b");
        let updated = index
            .snapshot()
            .into_iter()
            .find(|entry| entry.key == "b")
            .expect("updated b");
        assert_eq!(updated.desc.as_deref(), Some("first"));
        assert_eq!(
            updated.bytes,
            serde_json::to_vec(&json!({"n": 2}))
                .expect("serialize updated")
                .len()
        );

        let long_desc = "d".repeat(1_100);
        state
            .store_set(
                "b".to_string(),
                json!(true),
                Some(&long_desc),
                4096,
                8,
            )
            .expect("long description");
        let capped = index
            .snapshot()
            .into_iter()
            .find(|entry| entry.key == "b")
            .expect("capped b");
        assert_eq!(capped.value_type, StoreValueType::Boolean);
        assert_eq!(
            capped.desc.as_deref().map(|desc| desc.chars().count()),
            Some(1024)
        );

        let before = index.snapshot();
        let rejected = state.store_set(
            "c".to_string(),
            json!("x".repeat(5_000)),
            None,
            100,
            8,
        );
        assert!(rejected.is_err());
        assert_eq!(index.snapshot(), before);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn script_store_description_reaches_the_compaction_index() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let actor = actor_with(vec![ToolConfig::for_tool::<ReadFileTool>()]).await;
                let index = CodeModeStoreIndex::new();
                let mut state = CodeModeSessionState::default().with_store_index(index.clone());
                let text = completed_text(
                    run_one_with_state(
                        &actor,
                        &mut state,
                        request(
                            "store('persisted', {'n': 7}, 'row cache')\nstore('other', 2)\nstore('persisted', {'n': 8}, None)\nreturn load('persisted')['n']",
                        ),
                    )
                    .await,
                );
                assert!(text.contains("result: 8"), "{text}");
                let snapshot = index.snapshot();
                let keys: Vec<&str> = snapshot.iter().map(|entry| entry.key.as_str()).collect();
                assert_eq!(keys, vec!["other", "persisted"]);
                let persisted = snapshot
                    .iter()
                    .find(|entry| entry.key == "persisted")
                    .expect("persisted entry");
                assert_eq!(persisted.value_type, StoreValueType::Object);
                assert_eq!(persisted.desc.as_deref(), Some("row cache"));
            })
            .await;
    }

    #[test]
    fn write_return_artifact_writes_pretty_json_into_tool_outputs() {
        let dir = std::env::temp_dir().join(format!(
            "codemode-artifact-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let value = json!({"rows": [1, 2], "note": "ok"});
        let path = write_return_artifact(&dir, "call/../1", &value).expect("artifact");
        assert!(
            path.starts_with(dir.join("tool-outputs")),
            "{}",
            path.display()
        );
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("file name");
        assert!(name.starts_with("codemode-"), "{name}");
        assert!(name.ends_with(".json"), "{name}");
        assert!(!name.contains(".."), "{name}");
        let raw = std::fs::read_to_string(&path).expect("read artifact");
        let parsed: Value = serde_json::from_str(&raw).expect("parse artifact");
        assert_eq!(parsed, value);
        assert!(raw.contains("\n  \"rows\""), "pretty JSON expected: {raw}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_return_artifact_reports_directory_failures() {
        let dir = std::env::temp_dir().join(format!(
            "codemode-artifact-fail-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("tool-outputs"), "blocked").expect("write blocker");
        let error =
            write_return_artifact(&dir, "call-1", &json!({"a": 1})).expect_err("write must fail");
        assert!(error.contains("create tool-outputs directory"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_artifact_call_id_keeps_safe_ids_and_caps_long_ones() {
        assert_eq!(sanitize_artifact_call_id("call-1_ok"), "call-1_ok");
        let dirty = sanitize_artifact_call_id("call/../1");
        assert!(dirty.starts_with("call____1-"), "{dirty}");
        assert!(!dirty.contains(".."), "{dirty}");
        let capped = sanitize_artifact_call_id(&"a".repeat(200));
        assert!(
            (100..130).contains(&capped.len()),
            "unexpected length {}",
            capped.len()
        );
        assert!(capped.starts_with("aaa"));
    }
}
