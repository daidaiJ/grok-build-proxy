//! The Code Mode request, limit, trace, and result ABI.

use serde::{Deserialize, Serialize};

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MAX_TOOL_CALLS: u32 = 50;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 32 * 1024;
pub const DEFAULT_MAX_CODE_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_RECURSION: u32 = 200;
pub const DEFAULT_MAX_PARALLEL: u32 = 4;
pub const MAX_RESULT_IMAGES: usize = 5;

fn default_max_parallel() -> u32 {
    DEFAULT_MAX_PARALLEL
}

/// Script language a runtime adapter accepts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeLanguage {
    #[default]
    Python,
    JavaScript,
}

impl CodeLanguage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::JavaScript => "javascript",
        }
    }
}

/// Per-run budgets. The runtime adapter and the host-call loop each enforce
/// their half; a limit that cannot be enforced by a given runtime stays
/// `None` or is enforced host-side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeLimits {
    pub timeout_ms: u64,
    pub max_tool_calls: u32,
    pub max_output_bytes: usize,
    pub max_code_bytes: usize,
    pub max_recursion: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_heap_bytes: Option<usize>,
    /// Maximum concurrent nested tool calls for async scripts.
    #[serde(default = "default_max_parallel")]
    pub max_parallel: u32,
}

impl Default for CodeLimits {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_code_bytes: DEFAULT_MAX_CODE_BYTES,
            max_recursion: DEFAULT_MAX_RECURSION,
            max_heap_bytes: None,
            max_parallel: DEFAULT_MAX_PARALLEL,
        }
    }
}

/// One Code Mode run request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeRequest {
    pub code: String,
    #[serde(default)]
    pub language: CodeLanguage,
    #[serde(default)]
    pub limits: CodeLimits,
    /// The outer `codemode` tool call this run belongs to.
    pub parent_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    pub catalog_digest: String,
}

impl CodeRequest {
    pub fn validate(&self) -> Result<(), CodeRequestError> {
        if self.code.trim().is_empty() {
            return Err(CodeRequestError::EmptyCode);
        }
        if self.code.len() > self.limits.max_code_bytes {
            return Err(CodeRequestError::CodeTooLarge {
                actual: self.code.len(),
                limit: self.limits.max_code_bytes,
            });
        }
        if self.limits.timeout_ms == 0 {
            return Err(CodeRequestError::ZeroTimeout);
        }
        if self.limits.max_tool_calls == 0 {
            return Err(CodeRequestError::ZeroToolCalls);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodeRequestError {
    #[error("code must not be empty")]
    EmptyCode,
    #[error("code is {actual} bytes; the limit is {limit}")]
    CodeTooLarge { actual: usize, limit: usize },
    #[error("timeout_ms must be greater than zero")]
    ZeroTimeout,
    #[error("max_tool_calls must be greater than zero")]
    ZeroToolCalls,
}

/// Outcome of one nested host call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    #[default]
    Ok,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallTrace {
    pub seq: u32,
    /// Wire name the script used (before identifier normalization).
    pub name: String,
    pub args_bytes: usize,
    pub result_bytes: usize,
    pub status: CallStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeErrorKind {
    /// The script itself failed (syntax error, exception, uncaught host error).
    Script,
    /// The wall-clock deadline fired.
    Timeout,
    /// The outer turn or tool call was cancelled.
    Cancelled,
    /// A resource limit fired (tool calls, memory, recursion, output).
    Limit,
    /// The interpreter or worker failed outside the script.
    Runtime,
    /// The host rejected a nested call before/without a tool result.
    Host,
}

impl CodeErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Limit => "limit",
            Self::Runtime => "runtime",
            Self::Host => "host",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeError {
    pub kind: CodeErrorKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl CodeError {
    pub fn new(kind: CodeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            line: None,
        }
    }

    pub fn at_line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }

    pub fn cancelled() -> Self {
        Self::new(CodeErrorKind::Cancelled, "code mode run cancelled")
    }

    pub fn timeout(timeout_ms: u64) -> Self {
        Self::new(
            CodeErrorKind::Timeout,
            format!("code mode run exceeded {timeout_ms} ms"),
        )
    }
}

/// The normalized result of one run. `output` and `tool_calls` are already
/// host-truncated; the model-facing text is produced by
/// [`crate::result::render_result_text`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallTrace>,
    #[serde(default)]
    pub logs_truncated: bool,
    #[serde(default)]
    pub code_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CodeError>,
    #[serde(default)]
    pub duration_ms: u64,
    /// Data-URI images emitted by the `image()` helper.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// Non-fatal diagnostics (truncation, cell suspension, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Failure surfaced by a [`crate::runtime::HostCallBridge`] to the script.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostCallError {
    #[error("tool call was cancelled")]
    Cancelled,
    #[error("tool call limit of {limit} was reached")]
    LimitExceeded { limit: u32 },
    #[error("unknown tool `{name}`")]
    UnknownTool { name: String },
    #[error("{message}")]
    Rejected { message: String },
}

impl HostCallError {
    pub fn rejected(message: impl Into<String>) -> Self {
        Self::Rejected {
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(code: &str) -> CodeRequest {
        CodeRequest {
            code: code.to_string(),
            language: CodeLanguage::Python,
            limits: CodeLimits::default(),
            parent_call_id: "call-1".to_string(),
            turn_id: Some(7),
            catalog_digest: "digest".to_string(),
        }
    }

    #[test]
    fn default_limits_match_the_agreed_budgets() {
        let limits = CodeLimits::default();
        assert_eq!(limits.timeout_ms, 30_000);
        assert_eq!(limits.max_tool_calls, 50);
        assert_eq!(limits.max_output_bytes, 32 * 1024);
        assert_eq!(limits.max_code_bytes, 64 * 1024);
        assert_eq!(limits.max_recursion, 200);
        assert_eq!(limits.max_heap_bytes, None);
        assert_eq!(limits.max_parallel, DEFAULT_MAX_PARALLEL);
    }

    #[test]
    fn validation_rejects_empty_oversized_and_zero_budgets() {
        assert_eq!(request(" \n").validate(), Err(CodeRequestError::EmptyCode));

        let mut oversized = request("x = 1");
        oversized.limits.max_code_bytes = 2;
        assert_eq!(
            oversized.validate(),
            Err(CodeRequestError::CodeTooLarge {
                actual: 5,
                limit: 2
            })
        );

        let mut zero_timeout = request("x = 1");
        zero_timeout.limits.timeout_ms = 0;
        assert_eq!(zero_timeout.validate(), Err(CodeRequestError::ZeroTimeout));

        let mut zero_calls = request("x = 1");
        zero_calls.limits.max_tool_calls = 0;
        assert_eq!(zero_calls.validate(), Err(CodeRequestError::ZeroToolCalls));
    }

    #[test]
    fn error_helpers_keep_kind_and_line() {
        let error = CodeError::new(CodeErrorKind::Script, "boom").at_line(4);
        assert_eq!(error.kind, CodeErrorKind::Script);
        assert_eq!(error.line, Some(4));
        assert_eq!(CodeError::cancelled().kind, CodeErrorKind::Cancelled);
        assert_eq!(CodeError::timeout(30).kind, CodeErrorKind::Timeout);
    }
}
