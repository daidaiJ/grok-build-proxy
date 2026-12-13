//! Monty (Python subset) adapter for the `codemode-monty` spike feature.
//!
//! Monty is synchronous and runs on the caller's thread. This adapter maps the
//! request budgets onto [`ResourceLimits`] and drives `RunProgress` by calling
//! the [`HostCallBridge`] at each suspension point. It is not enabled by
//! default and stays behind `codemode-monty`.

use std::time::{Duration, Instant};

use monty::{FunctionCall, MontyRun, RunProgress};
use monty_types::{
    CallArgs, CompileOptions, ExcType, ExtFunctionResult, MontyException, MontyObject,
    NameLookupResult, ObjectRef, PrintWriter, ResourceLimits, ResourceTracker,
};
use num_bigint::BigInt;
use serde_json::Value;

use crate::catalog::CatalogTool;
use crate::names::{ALL_TOOLS_CONSTANT, HELP_FUNCTION};
use crate::runtime::{CodeRuntime, HostCallBridge, elapsed_ms};
use crate::types::{
    CallStatus, CodeError, CodeErrorKind, CodeRequest, CodeResult, HostCallError, ToolCallTrace,
};

/// One script-callable tool: the Python spelling scripts use, the wire name the
/// host bridge receives, and its positional parameter order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MontyTool {
    pub wire_name: String,
    pub python_name: String,
    pub parameters: Vec<String>,
}

impl MontyTool {
    pub fn new(
        wire_name: impl Into<String>,
        python_name: impl Into<String>,
        parameters: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            wire_name: wire_name.into(),
            python_name: python_name.into(),
            parameters: parameters.into_iter().collect(),
        }
    }

    /// Mirror the stub declaration order: required parameters, then optional.
    pub fn from_catalog(tool: &CatalogTool) -> Self {
        let mut parameters: Vec<String> = tool
            .required_parameters()
            .into_iter()
            .map(str::to_string)
            .collect();
        parameters.extend(tool.optional_parameters().into_iter().map(str::to_string));
        Self {
            wire_name: tool.wire_name.clone(),
            python_name: tool.python_name.clone(),
            parameters,
        }
    }
}

/// The Monty runtime. Construction takes the tools that should exist in the
/// script namespace; the session service builds this from its catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MontyRuntime {
    tools: Vec<MontyTool>,
    help_text: String,
    all_tools: Value,
}

impl MontyRuntime {
    pub fn new(tools: impl IntoIterator<Item = MontyTool>) -> Self {
        Self {
            tools: tools.into_iter().collect(),
            help_text: String::new(),
            all_tools: Value::Array(Vec::new()),
        }
    }

    /// Install the generated `help()` text and the `ALL_TOOLS` list. The
    /// session service renders both from the live catalog on every run.
    pub fn with_help(mut self, help_text: impl Into<String>, all_tools: Value) -> Self {
        self.help_text = help_text.into();
        self.all_tools = all_tools;
        self
    }

    fn tool_for_python_name(&self, python_name: &str) -> Option<&MontyTool> {
        self.tools
            .iter()
            .find(|tool| tool.python_name == python_name)
    }
}

impl CodeRuntime for MontyRuntime {
    fn execute(&mut self, request: &CodeRequest, host: &mut dyn HostCallBridge) -> CodeResult {
        let started = Instant::now();
        let timeout = Duration::from_millis(request.limits.timeout_ms);
        let deadline = started + timeout;
        let limits = ResourceLimits {
            max_feed_duration: Some(timeout),
            max_turn_duration: None,
            max_memory: request.limits.max_heap_bytes,
            gc_interval: None,
            max_recursion_depth: usize::try_from(request.limits.max_recursion)
                .unwrap_or(usize::MAX),
            max_suspensions: usize::try_from(request.limits.max_tool_calls)
                .unwrap_or(usize::MAX)
                .saturating_add(1),
            max_total_sleep: None,
        };

        let mut output = String::new();
        let mut tool_calls: Vec<ToolCallTrace> = Vec::new();

        // Monty fills namespace slots positionally, so input_names must be the
        // same list, in the same order, as the inputs passed to start. The
        // generated helpers follow the tools so tool positions stay stable.
        let mut input_names: Vec<String> = self
            .tools
            .iter()
            .map(|tool| tool.python_name.clone())
            .collect();
        input_names.push(HELP_FUNCTION.to_string());
        input_names.push(ALL_TOOLS_CONSTANT.to_string());

        let run = match MontyRun::new(
            request.code.clone(),
            "codemode.py",
            input_names,
            CompileOptions::default(),
        ) {
            Ok(run) => run,
            Err(error) => {
                return failure(error, output, tool_calls, started, CodeErrorKind::Script);
            }
        };

        let mut inputs: Vec<MontyObject> = self
            .tools
            .iter()
            .map(|tool| MontyObject::function(tool.python_name.clone(), None))
            .collect();
        inputs.push(MontyObject::function(HELP_FUNCTION.to_string(), None));
        inputs.push(json_to_monty(&self.all_tools));

        let mut progress = match run.start(
            inputs,
            ResourceTracker::new(limits),
            PrintWriter::collect_string(&mut output),
        ) {
            Ok(progress) => progress,
            Err(error) => {
                return failure(error, output, tool_calls, started, CodeErrorKind::Script);
            }
        };

        let mut seq: u32 = 0;
        loop {
            if host.cancelled() {
                return CodeResult {
                    output,
                    tool_calls,
                    error: Some(CodeError::cancelled()),
                    duration_ms: elapsed_ms(started),
                    ..CodeResult::default()
                };
            }
            if Instant::now() >= deadline {
                return CodeResult {
                    output,
                    tool_calls,
                    error: Some(CodeError::timeout(request.limits.timeout_ms)),
                    duration_ms: elapsed_ms(started),
                    ..CodeResult::default()
                };
            }

            match progress {
                RunProgress::Complete(value) => {
                    return CodeResult {
                        value: Some(monty_to_json(value.as_ref())),
                        output,
                        tool_calls,
                        duration_ms: elapsed_ms(started),
                        ..CodeResult::default()
                    };
                }
                RunProgress::FunctionCall(call) => {
                    if call.function_name == HELP_FUNCTION {
                        let value = Value::String(self.help_text.clone());
                        match call.resume(
                            json_to_monty(&value),
                            PrintWriter::collect_string(&mut output),
                        ) {
                            Ok(next) => {
                                progress = next;
                                continue;
                            }
                            Err(error) => {
                                return failure(
                                    error,
                                    output,
                                    tool_calls,
                                    started,
                                    CodeErrorKind::Script,
                                );
                            }
                        }
                    }
                    seq = seq.saturating_add(1);
                    if seq > request.limits.max_tool_calls {
                        let limit = request.limits.max_tool_calls;
                        let _ = call.abort(
                            MontyException::new(
                                ExcType::RuntimeError,
                                Some(format!("tool call limit of {limit} reached")),
                            ),
                            PrintWriter::Disabled,
                        );
                        return CodeResult {
                            output,
                            tool_calls,
                            error: Some(CodeError::new(
                                CodeErrorKind::Limit,
                                format!("tool call limit of {limit} reached"),
                            )),
                            duration_ms: elapsed_ms(started),
                            ..CodeResult::default()
                        };
                    }
                    match self.run_function_call(call, host, seq, &mut output, &mut tool_calls) {
                        Ok(next) => progress = next,
                        Err(CallAbort::Cancelled) => {
                            return CodeResult {
                                output,
                                tool_calls,
                                error: Some(CodeError::cancelled()),
                                duration_ms: elapsed_ms(started),
                                ..CodeResult::default()
                            };
                        }
                        Err(CallAbort::Exception(error)) => {
                            return failure(
                                error,
                                output,
                                tool_calls,
                                started,
                                CodeErrorKind::Script,
                            );
                        }
                    }
                }
                RunProgress::OsCall(call) => {
                    let denied = MontyException::new(
                        ExcType::PermissionError,
                        Some("OS access is disabled in Code Mode".to_string()),
                    );
                    match call.resume(
                        ExtFunctionResult::Error(denied),
                        PrintWriter::collect_string(&mut output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => {
                            return failure(
                                error,
                                output,
                                tool_calls,
                                started,
                                CodeErrorKind::Script,
                            );
                        }
                    }
                }
                RunProgress::NameLookup(lookup) => {
                    match lookup.resume(
                        NameLookupResult::Undefined,
                        PrintWriter::collect_string(&mut output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => {
                            return failure(
                                error,
                                output,
                                tool_calls,
                                started,
                                CodeErrorKind::Script,
                            );
                        }
                    }
                }
                RunProgress::ResolveFutures(_) => {
                    return CodeResult {
                        output,
                        tool_calls,
                        error: Some(CodeError::new(
                            CodeErrorKind::Runtime,
                            "async host functions are not supported by the spike adapter",
                        )),
                        duration_ms: elapsed_ms(started),
                        ..CodeResult::default()
                    };
                }
            }
        }
    }
}

impl MontyRuntime {
    fn run_function_call(
        &self,
        call: FunctionCall,
        host: &mut dyn HostCallBridge,
        seq: u32,
        output: &mut String,
        tool_calls: &mut Vec<ToolCallTrace>,
    ) -> Result<RunProgress, CallAbort> {
        let function_name = call.function_name.clone();
        let tool = self.tool_for_python_name(&function_name);
        let parameter_names: &[String] = tool
            .map(|tool| tool.parameters.as_slice())
            .unwrap_or_default();
        let args = call_args_to_json(&call.args, parameter_names);
        let wire_name = tool
            .map(|tool| tool.wire_name.clone())
            .unwrap_or_else(|| function_name.clone());

        let call_started = Instant::now();
        let response = host.call(&wire_name, args.clone());
        let duration_ms = elapsed_ms(call_started);

        match response {
            Ok(value) => {
                tool_calls.push(trace(
                    seq,
                    &wire_name,
                    &args,
                    Some(&value),
                    CallStatus::Ok,
                    None,
                    duration_ms,
                ));
                call.resume(json_to_monty(&value), PrintWriter::collect_string(output))
                    .map_err(CallAbort::Exception)
            }
            Err(HostCallError::Cancelled) => {
                let _ = call.abort(
                    MontyException::new(
                        ExcType::KeyboardInterrupt,
                        Some("tool call cancelled".to_string()),
                    ),
                    PrintWriter::Disabled,
                );
                Err(CallAbort::Cancelled)
            }
            Err(error) => {
                tool_calls.push(trace(
                    seq,
                    &wire_name,
                    &args,
                    None,
                    CallStatus::Error,
                    Some(error.to_string()),
                    duration_ms,
                ));
                call.resume(
                    ExtFunctionResult::Error(host_error_to_exception(&error)),
                    PrintWriter::collect_string(output),
                )
                .map_err(CallAbort::Exception)
            }
        }
    }
}

enum CallAbort {
    Cancelled,
    Exception(MontyException),
}

fn trace(
    seq: u32,
    name: &str,
    args: &Value,
    result: Option<&Value>,
    status: CallStatus,
    error: Option<String>,
    duration_ms: u64,
) -> ToolCallTrace {
    ToolCallTrace {
        seq,
        name: name.to_string(),
        args_bytes: json_bytes(args),
        result_bytes: result.map(json_bytes).unwrap_or(0),
        status,
        error,
        duration_ms,
    }
}

fn json_bytes(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

fn failure(
    error: MontyException,
    output: String,
    tool_calls: Vec<ToolCallTrace>,
    started: Instant,
    fallback: CodeErrorKind,
) -> CodeResult {
    let kind = match error.exc_type() {
        ExcType::TimeoutError => CodeErrorKind::Timeout,
        ExcType::MemoryError | ExcType::RecursionError => CodeErrorKind::Limit,
        ExcType::KeyboardInterrupt => CodeErrorKind::Cancelled,
        _ => fallback,
    };
    let mut code_error = CodeError::new(kind, error.summary());
    if let Some(frame) = error.traceback().first() {
        code_error = code_error.at_line(frame.start.line);
    }
    CodeResult {
        output,
        tool_calls,
        error: Some(code_error),
        duration_ms: elapsed_ms(started),
        ..CodeResult::default()
    }
}

fn host_error_to_exception(error: &HostCallError) -> MontyException {
    let message = error.to_string();
    let exc_type = match error {
        HostCallError::Cancelled => ExcType::KeyboardInterrupt,
        HostCallError::UnknownTool { .. } => ExcType::NameError,
        HostCallError::LimitExceeded { .. } => ExcType::RuntimeError,
        HostCallError::Rejected { .. } => ExcType::RuntimeError,
    };
    MontyException::new(exc_type, Some(message))
}

fn call_args_to_json(args: &CallArgs, parameter_names: &[String]) -> Value {
    let mut map = serde_json::Map::new();
    for (index, value) in args.args().enumerate() {
        let name = parameter_names
            .get(index)
            .map(String::as_str)
            .unwrap_or("__positional");
        map.insert(name.to_string(), monty_to_json(value));
    }
    for (key, value) in args.kwargs() {
        let key = key
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| key.py_repr());
        map.insert(key, monty_to_json(value));
    }
    Value::Object(map)
}

fn json_to_monty(value: &Value) -> MontyObject {
    match value {
        Value::Null => MontyObject::none(),
        Value::Bool(value) => MontyObject::bool(*value),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                MontyObject::int(value)
            } else if let Some(value) = number.as_u64() {
                MontyObject::bigint(BigInt::from(value))
            } else {
                MontyObject::float(number.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(value) => MontyObject::string(value.as_str()),
        Value::Array(items) => MontyObject::list(items.iter().map(json_to_monty)),
        Value::Object(map) => MontyObject::dict(
            map.iter()
                .map(|(key, value)| (MontyObject::string(key.as_str()), json_to_monty(value))),
        ),
    }
}

fn monty_to_json(value: ObjectRef<'_>) -> Value {
    if value.type_name() == "NoneType" {
        return Value::Null;
    }
    if let Some(value) = value.as_bool() {
        return Value::Bool(value);
    }
    if let Some(value) = value.as_int() {
        return Value::from(value);
    }
    if let Some(value) = value.as_float() {
        return serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null);
    }
    if let Some(value) = value.as_str() {
        return Value::String(value.to_string());
    }
    if let Some(items) = value.items() {
        return Value::Array(items.iter().map(|item| monty_to_json(*item)).collect());
    }
    if let Some(pairs) = value.pairs() {
        let mut map = serde_json::Map::new();
        for (key, item) in pairs {
            let key = key
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| key.py_repr());
            map.insert(key, monty_to_json(item));
        }
        return Value::Object(map);
    }
    Value::String(value.py_repr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::mock::RecordingBridge;
    use crate::runtime::run_request;
    use crate::types::{CodeLanguage, CodeLimits};
    use serde_json::json;

    fn request(code: &str) -> CodeRequest {
        CodeRequest {
            code: code.to_string(),
            language: CodeLanguage::Python,
            limits: CodeLimits::default(),
            parent_call_id: "call-1".to_string(),
            turn_id: Some(1),
            catalog_digest: "digest".to_string(),
        }
    }

    #[test]
    fn help_and_all_tools_are_available_alongside_tools() {
        let mut runtime = MontyRuntime::new(vec![MontyTool::new(
            "read_file",
            "read_file",
            ["target_file".to_string()],
        )])
        .with_help("HELP: read_file(target_file)", json!([{"name": "read_file"}]));
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("return [help(), ALL_TOOLS[0]['name']]"),
            &mut bridge,
        );

        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            result.value,
            Some(json!(["HELP: read_file(target_file)", "read_file"]))
        );
        assert!(result.tool_calls.is_empty(), "help is not a tool call");
    }

    #[test]
    fn tool_positions_stay_aligned_when_helpers_are_appended() {
        let mut runtime = MontyRuntime::new(vec![
            MontyTool::new("read_file", "read_file", ["target_file".to_string()]),
            MontyTool::new("grep", "grep", ["pattern".to_string()]),
        ])
        .with_help("help", json!([]));
        let mut bridge = RecordingBridge::new(vec![Ok(json!({"ok": 42}))]);
        let result = run_request(
            &mut runtime,
            &request("return read_file(target_file='x')['ok']"),
            &mut bridge,
        );

        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.value, Some(json!(42)));
        assert_eq!(
            bridge.calls().first().map(|call| call.name.as_str()),
            Some("read_file")
        );
    }

    #[test]
    fn json_bridge_preserves_container_types() {
        assert_eq!(
            json_to_monty(&json!({"a": 1, "b": [true, null]})).type_name(),
            "dict"
        );
        assert_eq!(json_to_monty(&json!([1, "two"])).type_name(), "list");
        assert_eq!(json_to_monty(&json!(null)).type_name(), "NoneType");
        assert_eq!(json_to_monty(&json!(1.5)).type_name(), "float");
        assert_eq!(json_to_monty(&json!("x")).type_name(), "str");
    }

    #[test]
    fn monty_values_round_trip_through_json() {
        let value = json!({
            "path": "src/main.rs",
            "bytes": 42,
            "tags": ["a", null, true]
        });
        assert_eq!(monty_to_json(json_to_monty(&value).as_ref()), value);
    }
}
