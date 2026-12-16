//! Persistent Monty REPL driver for Code Mode cells.
//!
//! A [`ReplSession`] owns one `MontyRepl` across many snippets. The session
//! service runs it on a dedicated OS thread per cell; this module only drives
//! one job at a time against a [`HostCallBridge`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use monty::{MontyRepl, ReplFunctionCall, ReplProgress, ReplStartError};
use monty_types::{
    CompileOptions, ExcType, ExtFunctionResult, MontyException, MontyObject, NameLookupResult,
    PrintWriter, ResourceTracker,
};
use serde_json::Value;

use crate::names::YIELD_FUNCTION;
use crate::runtime::HostCallBridge;
use crate::runtime::monty::{
    InternalCall, MontyRuntime, RunAccum, call_args_to_json, code_error_from_exception, helper_arg,
    json_to_monty, looks_async, monty_to_json, resource_limits_for, trace,
};
use crate::types::{
    CallStatus, CodeError, CodeErrorKind, CodeLimits, CodeResult, HostCallError,
};

/// Outcome of one cell feed or wait.
#[derive(Debug, Clone)]
pub struct ReplOutcome {
    pub result: CodeResult,
    /// True when `yield_control()` suspended the cell; resume with `wait`.
    pub suspended: bool,
}

/// A persistent REPL state that survives across codemode calls.
pub struct ReplSession {
    repl: Option<MontyRepl>,
    suspended: Option<ReplFunctionCall>,
}

struct PendingReplCall {
    seq: u32,
    wire_name: String,
    args: Value,
}

impl ReplSession {
    pub fn new(limits: &CodeLimits) -> Self {
        let repl = MontyRepl::new(
            "codemode.py",
            ResourceTracker::new(resource_limits_for(limits)),
            CompileOptions::default(),
        );
        Self {
            repl: Some(repl),
            suspended: None,
        }
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended.is_some()
    }

    /// Delete all cell state owned by this session.
    pub fn terminate(&mut self) {
        self.repl = None;
        self.suspended = None;
    }

    /// Feed a new snippet into the persistent REPL.
    pub fn feed(
        &mut self,
        code: &str,
        runtime: &MontyRuntime,
        limits: &CodeLimits,
        host: &mut dyn HostCallBridge,
    ) -> ReplOutcome {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(limits.timeout_ms);
        let mut accum = RunAccum::default();

        if self.suspended.is_some() {
            return ReplOutcome {
                result: accum.finish(
                    None,
                    Some(CodeError::new(
                        CodeErrorKind::Runtime,
                        "cell is suspended by yield_control(); call codemode again with action=\"wait\" to resume or action=\"terminate\" to stop it",
                    )),
                    started,
                ),
                suspended: true,
            };
        }
        let Some(repl) = self.repl.take() else {
            return ReplOutcome {
                result: accum.finish(
                    None,
                    Some(CodeError::new(
                        CodeErrorKind::Runtime,
                        "cell state is not available; terminate and recreate the cell",
                    )),
                    started,
                ),
                suspended: false,
            };
        };

        let progress = repl.feed_start(
            code,
            runtime.named_inputs(),
            PrintWriter::collect_string(&mut accum.output),
        );
        match progress {
            Ok(progress) => self.drive(
                progress,
                runtime,
                limits,
                host,
                accum,
                started,
                deadline,
                looks_async(code),
            ),
            Err(error) => {
                let ReplStartError { repl, error } = *error;
                self.repl = Some(repl);
                let code_error = code_error_from_exception(&error, CodeErrorKind::Script);
                ReplOutcome {
                    result: accum.finish(None, Some(code_error), started),
                    suspended: false,
                }
            }
        }
    }

    /// Resume a cell suspended by `yield_control()`.
    pub fn resume(
        &mut self,
        runtime: &MontyRuntime,
        limits: &CodeLimits,
        host: &mut dyn HostCallBridge,
    ) -> ReplOutcome {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(limits.timeout_ms);
        let mut accum = RunAccum::default();

        let Some(call) = self.suspended.take() else {
            return ReplOutcome {
                result: accum.finish(
                    None,
                    Some(CodeError::new(
                        CodeErrorKind::Runtime,
                        "cell is not suspended; call codemode with code to run a snippet",
                    )),
                    started,
                ),
                suspended: false,
            };
        };

        let progress = if call.allow_eager_await {
            call.resume_eager(
                Ok(MontyObject::none()),
                PrintWriter::collect_string(&mut accum.output),
            )
        } else {
            call.resume(
                ExtFunctionResult::Return(MontyObject::none()),
                PrintWriter::collect_string(&mut accum.output),
            )
        };
        match progress {
            Ok(progress) => self.drive(
                progress,
                runtime,
                limits,
                host,
                accum,
                started,
                deadline,
                false,
            ),
            Err(error) => {
                let ReplStartError { repl, error } = *error;
                self.repl = Some(repl);
                let code_error = code_error_from_exception(&error, CodeErrorKind::Script);
                ReplOutcome {
                    result: accum.finish(None, Some(code_error), started),
                    suspended: false,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn drive(
        &mut self,
        mut progress: ReplProgress,
        runtime: &MontyRuntime,
        limits: &CodeLimits,
        host: &mut dyn HostCallBridge,
        mut accum: RunAccum,
        started: Instant,
        deadline: Instant,
        async_mode: bool,
    ) -> ReplOutcome {
        let mut seq: u32 = 0;
        let mut pending: HashMap<u32, PendingReplCall> = HashMap::new();

        loop {
            if host.cancelled() {
                let repl = progress.into_repl();
                self.repl = Some(repl);
                self.suspended = None;
                return ReplOutcome {
                    result: accum.finish(None, Some(CodeError::cancelled()), started),
                    suspended: false,
                };
            }
            if Instant::now() >= deadline {
                let repl = progress.into_repl();
                self.repl = Some(repl);
                self.suspended = None;
                return ReplOutcome {
                    result: accum.finish(
                        None,
                        Some(CodeError::timeout(limits.timeout_ms)),
                        started,
                    ),
                    suspended: false,
                };
            }

            match progress {
                ReplProgress::Complete { repl, value } => {
                    self.repl = Some(repl);
                    self.suspended = None;
                    return ReplOutcome {
                        result: accum.finish(
                            Some(monty_to_json(value.as_ref())),
                            None,
                            started,
                        ),
                        suspended: false,
                    };
                }
                ReplProgress::FunctionCall(call) => {
                    let name = call.function_name.clone();
                    if name == YIELD_FUNCTION {
                        let value = helper_arg(&call.args, 0, "value")
                            .map(|value| monty_to_json(value))
                            .unwrap_or(Value::Null);
                        self.suspended = Some(call);
                        accum.warnings.push(
                            "cell suspended by yield_control(); call codemode with action=\"wait\" to resume"
                                .to_string(),
                        );
                        return ReplOutcome {
                            result: accum.finish(Some(value), None, started),
                            suspended: true,
                        };
                    }

                    match runtime.eval_internal(&name, &call.args, host, &mut accum) {
                        InternalCall::Exit(value) => {
                            let exit_value = monty_to_json(value.as_ref());
                            let error = MontyException::new(
                                ExcType::SystemExit,
                                Some("exit".to_string()),
                            );
                            if let Some(repl) = abort_repl(call, error) {
                                self.repl = Some(repl);
                            }
                            self.suspended = None;
                            return ReplOutcome {
                                result: accum.finish(Some(exit_value), None, started),
                                suspended: false,
                            };
                        }
                        InternalCall::Value(result) => {
                            let resumed = if call.allow_eager_await {
                                match result {
                                    Ok(value) => call.resume_eager(
                                        Ok(value),
                                        PrintWriter::collect_string(&mut accum.output),
                                    ),
                                    Err(error) => call.resume_eager(
                                        Err(error),
                                        PrintWriter::collect_string(&mut accum.output),
                                    ),
                                }
                            } else {
                                match result {
                                    Ok(value) => call.resume(
                                        value,
                                        PrintWriter::collect_string(&mut accum.output),
                                    ),
                                    Err(error) => call.resume(
                                        ExtFunctionResult::Error(error),
                                        PrintWriter::collect_string(&mut accum.output),
                                    ),
                                }
                            };
                            match resumed {
                                Ok(next) => progress = next,
                                Err(error) => return self.fail(error, accum, started),
                            }
                        }
                        InternalCall::NotHelper => {
                            let Some(tool) = runtime.tool_for_python_name(&name) else {
                                let message = runtime.unknown_name_message(&name);
                                let error = MontyException::new(
                                    ExcType::NameError,
                                    Some(message.clone()),
                                );
                                if let Some(repl) = abort_repl(call, error) {
                                    self.repl = Some(repl);
                                }
                                self.suspended = None;
                                return ReplOutcome {
                                    result: accum.finish(
                                        None,
                                        Some(CodeError::new(CodeErrorKind::Script, message)),
                                        started,
                                    ),
                                    suspended: false,
                                };
                            };
                            let wire_name = tool.wire_name.clone();
                            let parameters = tool.parameters.clone();
                            let keyword_aliases = tool.keyword_aliases.clone();

                            if seq == u32::MAX {
                                let error = MontyException::new(
                                    ExcType::RuntimeError,
                                    Some("tool call counter overflow".to_string()),
                                );
                                if let Some(repl) = abort_repl(call, error) {
                                    self.repl = Some(repl);
                                }
                                self.suspended = None;
                                return ReplOutcome {
                                    result: accum.finish(
                                        None,
                                        Some(CodeError::new(
                                            CodeErrorKind::Limit,
                                            "tool call counter overflow",
                                        )),
                                        started,
                                    ),
                                    suspended: false,
                                };
                            }
                            seq += 1;
                            if seq > limits.max_tool_calls {
                                let limit = limits.max_tool_calls;
                                let message = format!("tool call limit of {limit} reached");
                                let error = MontyException::new(
                                    ExcType::RuntimeError,
                                    Some(message.clone()),
                                );
                                if let Some(repl) = abort_repl(call, error) {
                                    self.repl = Some(repl);
                                }
                                self.suspended = None;
                                return ReplOutcome {
                                    result: accum.finish(
                                        None,
                                        Some(CodeError::new(CodeErrorKind::Limit, message)),
                                        started,
                                    ),
                                    suspended: false,
                                };
                            }

                            let args = call_args_to_json(&call.args, &parameters, &keyword_aliases);
                            if call.allow_eager_await {
                                let call_started = Instant::now();
                                let response = host.call(&wire_name, args.clone());
                                let duration_ms = crate::runtime::elapsed_ms(call_started);
                                match response {
                                    Ok(value) => {
                                        accum.tool_calls.push(trace(
                                            seq,
                                            &wire_name,
                                            &args,
                                            Some(&value),
                                            CallStatus::Ok,
                                            None,
                                            duration_ms,
                                        ));
                                        match call.resume_eager(
                                            Ok(json_to_monty(&value)),
                                            PrintWriter::collect_string(&mut accum.output),
                                        ) {
                                            Ok(next) => progress = next,
                                            Err(error) => {
                                                return self.fail(error, accum, started);
                                            }
                                        }
                                    }
                                    Err(HostCallError::Cancelled) => {
                                        let error = MontyException::new(
                                            ExcType::KeyboardInterrupt,
                                            Some("tool call cancelled".to_string()),
                                        );
                                        if let Some(repl) = abort_repl(call, error) {
                                            self.repl = Some(repl);
                                        }
                                        self.suspended = None;
                                        return ReplOutcome {
                                            result: accum.finish(
                                                None,
                                                Some(CodeError::cancelled()),
                                                started,
                                            ),
                                            suspended: false,
                                        };
                                    }
                                    Err(error) => {
                                        let message = runtime.error_message(&error);
                                        accum.tool_calls.push(trace(
                                            seq,
                                            &wire_name,
                                            &args,
                                            None,
                                            CallStatus::Error,
                                            Some(message),
                                            duration_ms,
                                        ));
                                        match call.resume_eager(
                                            Err(runtime.host_exception(&error)),
                                            PrintWriter::collect_string(&mut accum.output),
                                        ) {
                                            Ok(next) => progress = next,
                                            Err(error) => {
                                                return self.fail(error, accum, started);
                                            }
                                        }
                                    }
                                }
                            } else if async_mode {
                                pending.insert(
                                    call.call_id,
                                    PendingReplCall {
                                        seq,
                                        wire_name,
                                        args,
                                    },
                                );
                                match call.resume_pending(PrintWriter::collect_string(
                                    &mut accum.output,
                                )) {
                                    Ok(next) => progress = next,
                                    Err(error) => return self.fail(error, accum, started),
                                }
                            } else {
                                let call_started = Instant::now();
                                let response = host.call(&wire_name, args.clone());
                                let duration_ms = crate::runtime::elapsed_ms(call_started);
                                match response {
                                    Ok(value) => {
                                        accum.tool_calls.push(trace(
                                            seq,
                                            &wire_name,
                                            &args,
                                            Some(&value),
                                            CallStatus::Ok,
                                            None,
                                            duration_ms,
                                        ));
                                        match call.resume(
                                            json_to_monty(&value),
                                            PrintWriter::collect_string(&mut accum.output),
                                        ) {
                                            Ok(next) => progress = next,
                                            Err(error) => {
                                                return self.fail(error, accum, started);
                                            }
                                        }
                                    }
                                    Err(HostCallError::Cancelled) => {
                                        let error = MontyException::new(
                                            ExcType::KeyboardInterrupt,
                                            Some("tool call cancelled".to_string()),
                                        );
                                        if let Some(repl) = abort_repl(call, error) {
                                            self.repl = Some(repl);
                                        }
                                        self.suspended = None;
                                        return ReplOutcome {
                                            result: accum.finish(
                                                None,
                                                Some(CodeError::cancelled()),
                                                started,
                                            ),
                                            suspended: false,
                                        };
                                    }
                                    Err(error) => {
                                        let message = runtime.error_message(&error);
                                        accum.tool_calls.push(trace(
                                            seq,
                                            &wire_name,
                                            &args,
                                            None,
                                            CallStatus::Error,
                                            Some(message),
                                            duration_ms,
                                        ));
                                        match call.resume(
                                            ExtFunctionResult::Error(
                                                runtime.host_exception(&error),
                                            ),
                                            PrintWriter::collect_string(&mut accum.output),
                                        ) {
                                            Ok(next) => progress = next,
                                            Err(error) => {
                                                return self.fail(error, accum, started);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ReplProgress::OsCall(call) => {
                    let denied = MontyException::new(
                        ExcType::PermissionError,
                        Some("OS access is disabled in Code Mode".to_string()),
                    );
                    match call.resume(
                        ExtFunctionResult::Error(denied),
                        PrintWriter::collect_string(&mut accum.output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => return self.fail(error, accum, started),
                    }
                }
                ReplProgress::NameLookup(lookup) => {
                    let message = runtime.unknown_name_message(&lookup.name);
                    match lookup.resume(
                        NameLookupResult::Error(MontyException::new(
                            ExcType::NameError,
                            Some(message),
                        )),
                        PrintWriter::collect_string(&mut accum.output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => return self.fail(error, accum, started),
                    }
                }
                ReplProgress::ResolveFutures(futures) => {
                    let ids = futures.pending_call_ids().to_vec();
                    let mut entries: Vec<(u32, PendingReplCall)> = Vec::with_capacity(ids.len());
                    for id in &ids {
                        if let Some(pending_call) = pending.remove(id) {
                            entries.push((*id, pending_call));
                        }
                    }
                    // Preserve script evaluation order so traces and host batch
                    // calls stay deterministic instead of following Monty's
                    // internal future ids.
                    entries.sort_by_key(|(_, pending_call)| pending_call.seq);
                    if entries.is_empty() {
                        let message =
                            "async runtime requested an unknown pending call".to_string();
                        let error = MontyException::new(
                            ExcType::RuntimeError,
                            Some(message.clone()),
                        );
                        if let Some(repl) = recover_progress(futures.abort(
                            error,
                            PrintWriter::Disabled,
                        )) {
                            self.repl = Some(repl);
                        }
                        self.suspended = None;
                        return ReplOutcome {
                            result: accum.finish(
                                None,
                                Some(CodeError::new(CodeErrorKind::Runtime, message)),
                                started,
                            ),
                            suspended: false,
                        };
                    }
                    let calls: Vec<(String, Value)> = entries
                        .iter()
                        .map(|(_, pending)| (pending.wire_name.clone(), pending.args.clone()))
                        .collect();
                    let batch_started = Instant::now();
                    let responses = host.call_batch(calls);
                    let batch_duration_ms = crate::runtime::elapsed_ms(batch_started);
                    let mut results = Vec::with_capacity(entries.len());
                    let mut cancelled_mid = false;
                    for ((call_id, pending_call), response) in
                        entries.into_iter().zip(responses.into_iter())
                    {
                        match response {
                            Ok(value) => {
                                accum.tool_calls.push(trace(
                                    pending_call.seq,
                                    &pending_call.wire_name,
                                    &pending_call.args,
                                    Some(&value),
                                    CallStatus::Ok,
                                    None,
                                    batch_duration_ms,
                                ));
                                results.push((
                                    call_id,
                                    ExtFunctionResult::Return(json_to_monty(&value)),
                                ));
                            }
                            Err(HostCallError::Cancelled) => {
                                accum.tool_calls.push(trace(
                                    pending_call.seq,
                                    &pending_call.wire_name,
                                    &pending_call.args,
                                    None,
                                    CallStatus::Cancelled,
                                    Some("cancelled".to_string()),
                                    batch_duration_ms,
                                ));
                                results.push((
                                    call_id,
                                    ExtFunctionResult::Error(MontyException::new(
                                        ExcType::KeyboardInterrupt,
                                        Some("tool call cancelled".to_string()),
                                    )),
                                ));
                                cancelled_mid = true;
                            }
                            Err(error) => {
                                let message = runtime.error_message(&error);
                                accum.tool_calls.push(trace(
                                    pending_call.seq,
                                    &pending_call.wire_name,
                                    &pending_call.args,
                                    None,
                                    CallStatus::Error,
                                    Some(message),
                                    batch_duration_ms,
                                ));
                                results.push((
                                    call_id,
                                    ExtFunctionResult::Error(runtime.host_exception(&error)),
                                ));
                            }
                        }
                    }
                    if cancelled_mid {
                        let error = MontyException::new(
                            ExcType::KeyboardInterrupt,
                            Some("tool call cancelled".to_string()),
                        );
                        if let Some(repl) = recover_progress(futures.abort(
                            error,
                            PrintWriter::Disabled,
                        )) {
                            self.repl = Some(repl);
                        }
                        self.suspended = None;
                        return ReplOutcome {
                            result: accum.finish(None, Some(CodeError::cancelled()), started),
                            suspended: false,
                        };
                    }
                    match futures.resume(
                        results,
                        PrintWriter::collect_string(&mut accum.output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => return self.fail(error, accum, started),
                    }
                }
            }
        }
    }

    fn fail(
        &mut self,
        error: Box<ReplStartError>,
        accum: RunAccum,
        started: Instant,
    ) -> ReplOutcome {
        let ReplStartError { repl, error } = *error;
        self.repl = Some(repl);
        self.suspended = None;
        let code_error = code_error_from_exception(&error, CodeErrorKind::Script);
        ReplOutcome {
            result: accum.finish(None, Some(code_error), started),
            suspended: false,
        }
    }
}

fn abort_repl(call: ReplFunctionCall, error: MontyException) -> Option<MontyRepl> {
    match call.abort(error, PrintWriter::Disabled) {
        Ok(progress) => Some(progress.into_repl()),
        Err(error) => Some(error.repl),
    }
}

fn recover_progress(
    result: Result<ReplProgress, Box<ReplStartError>>,
) -> Option<MontyRepl> {
    match result {
        Ok(progress) => Some(progress.into_repl()),
        Err(error) => Some(error.repl),
    }
}
