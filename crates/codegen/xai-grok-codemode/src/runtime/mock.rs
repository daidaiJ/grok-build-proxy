//! Scripted runtime and host bridge used by unit and integration tests.

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use serde_json::Value;

use crate::runtime::{CodeRuntime, HostCallBridge, elapsed_ms};
use crate::types::{
    CallStatus, CodeError, CodeErrorKind, CodeRequest, CodeResult, HostCallError, ToolCallTrace,
};

/// One scripted host call and its response.
#[derive(Debug, Clone, PartialEq)]
pub struct MockCall {
    pub name: String,
    pub args: Value,
    pub response: Result<Value, HostCallError>,
}

impl MockCall {
    pub fn ok(name: impl Into<String>, args: Value, response: Value) -> Self {
        Self {
            name: name.into(),
            args,
            response: Ok(response),
        }
    }

    pub fn error(name: impl Into<String>, args: Value, error: HostCallError) -> Self {
        Self {
            name: name.into(),
            args,
            response: Err(error),
        }
    }
}

/// Deterministic runtime outcomes.
#[derive(Debug, Clone, PartialEq)]
pub enum MockScenario {
    Calls {
        calls: Vec<MockCall>,
        value: Value,
        output: String,
    },
    ScriptError {
        message: String,
        line: Option<u32>,
        output: String,
    },
    Timeout {
        output: String,
    },
    Cancelled,
    Limit,
    RuntimeFailure {
        message: String,
    },
    /// One host call that never completes; a bridge that cancels while the
    /// call is in flight exercises the cancellation path.
    Unfinished {
        name: String,
        args: Value,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MockRuntime {
    scenario: MockScenario,
}

impl MockRuntime {
    pub fn new(scenario: MockScenario) -> Self {
        Self { scenario }
    }

    pub fn calls(calls: Vec<MockCall>, value: Value) -> Self {
        Self::new(MockScenario::Calls {
            calls,
            value,
            output: String::new(),
        })
    }

    pub fn calls_with_output(
        calls: Vec<MockCall>,
        value: Value,
        output: impl Into<String>,
    ) -> Self {
        Self::new(MockScenario::Calls {
            calls,
            value,
            output: output.into(),
        })
    }

    pub fn script_error(message: impl Into<String>, line: Option<u32>) -> Self {
        Self::new(MockScenario::ScriptError {
            message: message.into(),
            line,
            output: String::new(),
        })
    }

    pub fn timeout() -> Self {
        Self::new(MockScenario::Timeout {
            output: String::new(),
        })
    }

    pub fn cancelled() -> Self {
        Self::new(MockScenario::Cancelled)
    }

    pub fn limit() -> Self {
        Self::new(MockScenario::Limit)
    }

    pub fn runtime_failure(message: impl Into<String>) -> Self {
        Self::new(MockScenario::RuntimeFailure {
            message: message.into(),
        })
    }

    pub fn unfinished(name: impl Into<String>, args: Value) -> Self {
        Self::new(MockScenario::Unfinished {
            name: name.into(),
            args,
        })
    }

    pub fn scenario(&self) -> &MockScenario {
        &self.scenario
    }
}

impl CodeRuntime for MockRuntime {
    fn execute(&mut self, request: &CodeRequest, host: &mut dyn HostCallBridge) -> CodeResult {
        match &self.scenario {
            MockScenario::Calls {
                calls,
                value,
                output,
            } => {
                let mut result = CodeResult::default();
                emit_output(&mut result, host, output);
                for (index, call) in calls.iter().enumerate() {
                    if host.cancelled() {
                        result.error = Some(CodeError::cancelled());
                        break;
                    }
                    let seq = u32::try_from(index + 1).unwrap_or(u32::MAX);
                    let started = Instant::now();
                    let response = host.call(&call.name, call.args.clone());
                    let duration_ms = elapsed_ms(started);
                    match response {
                        Ok(value) => {
                            push_trace(
                                &mut result,
                                seq,
                                call,
                                value_bytes(&value),
                                CallStatus::Ok,
                                None,
                                duration_ms,
                            );
                        }
                        Err(HostCallError::Cancelled) => {
                            push_trace(
                                &mut result,
                                seq,
                                call,
                                0,
                                CallStatus::Cancelled,
                                Some("cancelled".to_string()),
                                duration_ms,
                            );
                            result.error = Some(CodeError::cancelled());
                            break;
                        }
                        Err(HostCallError::LimitExceeded { limit }) => {
                            let message = format!("tool call limit of {limit} was reached");
                            push_trace(
                                &mut result,
                                seq,
                                call,
                                0,
                                CallStatus::Error,
                                Some(message.clone()),
                                duration_ms,
                            );
                            result.error = Some(CodeError::new(CodeErrorKind::Limit, message));
                            break;
                        }
                        Err(error) => {
                            let message = error.to_string();
                            push_trace(
                                &mut result,
                                seq,
                                call,
                                0,
                                CallStatus::Error,
                                Some(message.clone()),
                                duration_ms,
                            );
                            result.error = Some(CodeError::new(CodeErrorKind::Script, message));
                            break;
                        }
                    }
                }
                if result.error.is_none() {
                    result.value = Some(value.clone());
                }
                result
            }
            MockScenario::ScriptError {
                message,
                line,
                output,
            } => {
                let mut result = CodeResult::default();
                emit_output(&mut result, host, output);
                let error = CodeError::new(CodeErrorKind::Script, message.clone());
                result.error = Some(match line {
                    Some(line) => error.at_line(*line),
                    None => error,
                });
                result
            }
            MockScenario::Timeout { output } => {
                let mut result = CodeResult::default();
                emit_output(&mut result, host, output);
                result.error = Some(CodeError::timeout(request.limits.timeout_ms));
                result
            }
            MockScenario::Cancelled => CodeResult {
                error: Some(CodeError::cancelled()),
                ..CodeResult::default()
            },
            MockScenario::Limit => CodeResult {
                error: Some(CodeError::new(
                    CodeErrorKind::Limit,
                    "mock tool call limit reached",
                )),
                ..CodeResult::default()
            },
            MockScenario::RuntimeFailure { message } => CodeResult {
                error: Some(CodeError::new(CodeErrorKind::Runtime, message.clone())),
                ..CodeResult::default()
            },
            MockScenario::Unfinished { name, args } => {
                let mut result = CodeResult::default();
                let started = Instant::now();
                let response = host.call(name, args.clone());
                let duration_ms = elapsed_ms(started);
                let args_bytes = value_bytes(args);
                match response {
                    Err(HostCallError::Cancelled) => {
                        result.tool_calls.push(ToolCallTrace {
                            seq: 1,
                            name: name.clone(),
                            args_bytes,
                            result_bytes: 0,
                            status: CallStatus::Cancelled,
                            error: Some("cancelled".to_string()),
                            duration_ms,
                        });
                        result.error = Some(CodeError::cancelled());
                    }
                    Ok(value) => {
                        result.tool_calls.push(ToolCallTrace {
                            seq: 1,
                            name: name.clone(),
                            args_bytes,
                            result_bytes: value_bytes(&value),
                            status: CallStatus::Ok,
                            error: None,
                            duration_ms,
                        });
                        result.error = Some(CodeError::new(
                            CodeErrorKind::Runtime,
                            "mock expected the host call to remain unfinished",
                        ));
                    }
                    Err(error) => {
                        let kind = if matches!(&error, HostCallError::LimitExceeded { .. }) {
                            CodeErrorKind::Limit
                        } else {
                            CodeErrorKind::Runtime
                        };
                        let message = error.to_string();
                        result.tool_calls.push(ToolCallTrace {
                            seq: 1,
                            name: name.clone(),
                            args_bytes,
                            result_bytes: 0,
                            status: CallStatus::Error,
                            error: Some(message.clone()),
                            duration_ms,
                        });
                        result.error = Some(CodeError::new(kind, message));
                    }
                }
                result
            }
        }
    }
}

fn emit_output(result: &mut CodeResult, host: &mut dyn HostCallBridge, text: &str) {
    if text.is_empty() {
        return;
    }
    host.emit(text);
    result.output.push_str(text);
}

fn push_trace(
    result: &mut CodeResult,
    seq: u32,
    call: &MockCall,
    result_bytes: usize,
    status: CallStatus,
    error: Option<String>,
    duration_ms: u64,
) {
    result.tool_calls.push(ToolCallTrace {
        seq,
        name: call.name.clone(),
        args_bytes: value_bytes(&call.args),
        result_bytes,
        status,
        error,
        duration_ms,
    });
}

fn value_bytes(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

/// A host bridge that records calls and returns scripted responses in order.
#[derive(Debug, Default)]
pub struct RecordingBridge {
    responses: VecDeque<Result<Value, HostCallError>>,
    calls: Vec<RecordedCall>,
    emitted: Vec<String>,
    cancelled: bool,
    store: BTreeMap<String, Value>,
    store_descs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecordedCall {
    pub name: String,
    pub args: Value,
}

impl RecordingBridge {
    pub fn new(responses: impl IntoIterator<Item = Result<Value, HostCallError>>) -> Self {
        Self {
            responses: responses.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn push_response(&mut self, response: Result<Value, HostCallError>) {
        self.responses.push_back(response);
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn calls(&self) -> &[RecordedCall] {
        &self.calls
    }

    pub fn emitted(&self) -> &[String] {
        &self.emitted
    }

    pub fn store_get(&self, key: &str) -> Option<Value> {
        self.store.get(key).cloned()
    }

    pub fn store_desc(&self, key: &str) -> Option<&str> {
        self.store_descs.get(key).map(String::as_str)
    }
}

impl HostCallBridge for RecordingBridge {
    fn call(&mut self, name: &str, args: Value) -> Result<Value, HostCallError> {
        self.calls.push(RecordedCall {
            name: name.to_string(),
            args,
        });
        if self.cancelled {
            return Err(HostCallError::Cancelled);
        }
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err(HostCallError::rejected("no scripted response")))
    }

    fn emit(&mut self, text: &str) {
        self.emitted.push(text.to_string());
    }

    fn store_get(&mut self, key: &str) -> Option<Value> {
        self.store.get(key).cloned()
    }

    fn store_set(
        &mut self,
        key: &str,
        value: Value,
        desc: Option<&str>,
    ) -> Result<(), HostCallError> {
        self.store.insert(key.to_string(), value);
        if let Some(desc) = desc {
            self.store_descs.insert(key.to_string(), desc.to_string());
        }
        Ok(())
    }

    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn successful_calls_return_value_and_trace() {
        let mut runtime = MockRuntime::calls(
            vec![
                MockCall::ok("read_file", json!({"path": "a"}), json!({"text": "hi"})),
                MockCall::ok("grep", json!({"pattern": "x"}), json!([1, 2])),
            ],
            json!({"done": true}),
        );
        let mut bridge = RecordingBridge::new(vec![Ok(json!({"text": "hi"})), Ok(json!([1, 2]))]);
        let result = run_request(&mut runtime, &request("x = 1"), &mut bridge);

        assert!(result.error.is_none());
        assert_eq!(result.tool_calls.len(), 2);
        let first = result.tool_calls.first().expect("first trace");
        assert_eq!(first.seq, 1);
        assert_eq!(first.name, "read_file");
        assert_eq!(first.status, CallStatus::Ok);
        let second = result.tool_calls.get(1).expect("second trace");
        assert_eq!(second.seq, 2);
        assert_eq!(result.value, Some(json!({"done": true})));
        assert_eq!(bridge.calls().len(), 2);
    }

    #[test]
    fn rejected_host_call_is_a_script_error() {
        let mut runtime = MockRuntime::calls(
            vec![MockCall::error(
                "read_file",
                json!({}),
                HostCallError::rejected("permission denied"),
            )],
            Value::Null,
        );
        let mut bridge =
            RecordingBridge::new(vec![Err(HostCallError::rejected("permission denied"))]);
        let result = run_request(&mut runtime, &request("x = 1"), &mut bridge);

        let error = result.error.expect("error");
        assert_eq!(error.kind, CodeErrorKind::Script);
        assert!(error.message.contains("permission denied"));
        let trace = result.tool_calls.first().expect("trace");
        assert_eq!(trace.status, CallStatus::Error);
        assert_eq!(trace.error.as_deref(), Some("permission denied"));
    }

    #[test]
    fn cancellation_scenario_is_reported() {
        let mut runtime = MockRuntime::cancelled();
        let mut bridge = RecordingBridge::default();
        let result = run_request(&mut runtime, &request("x = 1"), &mut bridge);
        assert_eq!(result.error.expect("error").kind, CodeErrorKind::Cancelled);
    }

    #[test]
    fn timeout_scenario_is_reported() {
        let mut runtime = MockRuntime::timeout();
        let mut bridge = RecordingBridge::default();
        let result = run_request(&mut runtime, &request("x = 1"), &mut bridge);
        assert_eq!(result.error.expect("error").kind, CodeErrorKind::Timeout);
    }

    #[test]
    fn unfinished_call_is_a_runtime_error() {
        let mut runtime = MockRuntime::unfinished("read_file", json!({}));
        let mut bridge = RecordingBridge::new(vec![Ok(json!({"ok": true}))]);
        let result = run_request(&mut runtime, &request("x = 1"), &mut bridge);

        assert_eq!(result.error.expect("error").kind, CodeErrorKind::Runtime);
        assert_eq!(bridge.calls().len(), 1);
    }

    #[test]
    fn host_call_cancellation_is_reported() {
        let mut runtime = MockRuntime::calls(
            vec![MockCall::ok("read_file", json!({}), json!({"ok": true}))],
            Value::Null,
        );
        let mut bridge = RecordingBridge::new(vec![Err(HostCallError::Cancelled)]);
        let result = run_request(&mut runtime, &request("x = 1"), &mut bridge);

        assert_eq!(result.error.expect("error").kind, CodeErrorKind::Cancelled);
        let trace = result.tool_calls.first().expect("trace");
        assert_eq!(trace.status, CallStatus::Cancelled);
    }

    #[test]
    fn run_request_truncates_output() {
        let mut runtime = MockRuntime::calls_with_output(Vec::new(), Value::Null, "x".repeat(100));
        let mut request = request("x = 1");
        request.limits.max_output_bytes = 10;
        let mut bridge = RecordingBridge::default();
        let result = run_request(&mut runtime, &request, &mut bridge);

        assert_eq!(result.output.len(), 10);
        assert!(result.logs_truncated);
    }

    #[test]
    fn invalid_request_skips_the_runtime() {
        let mut runtime = MockRuntime::calls(
            vec![MockCall::ok("read_file", json!({}), json!({}))],
            Value::Null,
        );
        let mut bridge = RecordingBridge::default();
        let result = run_request(&mut runtime, &request("   "), &mut bridge);

        assert_eq!(result.error.expect("error").kind, CodeErrorKind::Host);
        assert!(bridge.calls().is_empty());
    }

    #[test]
    fn recording_bridge_records_calls_and_emits() {
        let mut bridge = RecordingBridge::new(vec![Ok(json!({"a": 1}))]);
        assert_eq!(
            bridge.call("read_file", json!({"path": "a"})),
            Ok(json!({"a": 1}))
        );
        bridge.emit("hello");
        assert_eq!(bridge.calls().len(), 1);
        assert_eq!(
            bridge.calls().first().map(|call| call.name.as_str()),
            Some("read_file")
        );
        assert_eq!(bridge.emitted().first().map(String::as_str), Some("hello"));
        assert!(matches!(
            bridge.call("grep", json!({})),
            Err(HostCallError::Rejected { .. })
        ));
    }
}
