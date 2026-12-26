//! `codemode` — run a script that calls session tools as functions.
//!
//! The tool itself only forwards a run request to the session's Code Mode
//! service and waits for the rendered result. All catalog, runtime, and
//! nested permission/hook behaviour lives in the shell so it can reuse the
//! session's live toolset and gates.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;

use crate::normalization::ToolIdentity;
use crate::types::output::{TextOutput, ToolOutput as ToolsToolOutput};
use crate::types::requirements::{Expr, ToolRequirement};
use crate::types::tool::{ToolKind, ToolNamespace};
use crate::types::tool_io::ToolInput;

pub const CODEMODE_TOOL_NAME: &str = "codemode";

// Defaults mirror `xai_grok_codemode::types` without adding a crate dependency
// to the tools crate (which is checked in configurations without the runtime).
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_MAX_TIMEOUT_MS: u64 = 600_000;
const DEFAULT_MAX_TOOL_CALLS: u32 = 50;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 32 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES_CAP: usize = 256 * 1024;
const DEFAULT_MAX_CODE_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_PARALLEL: u32 = 4;
const DEFAULT_MAX_STORE_BYTES: usize = 1024 * 1024;
const DEFAULT_MAX_STORE_ENTRIES: usize = 200;
const DEFAULT_MAX_CELLS: usize = 16;
const DEFAULT_CELL_IDLE_TIMEOUT_MS: u64 = 30 * 60 * 1000;
const DEFAULT_PROMPT_MAX_BYTES: usize = 4096;

/// How a tool is exposed to the model's direct tool list and to scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodemodeExposure {
    /// Visible as a direct tool and callable from scripts (default).
    #[default]
    Direct,
    /// Hidden from the direct tool list, callable from scripts.
    Scriptable,
    /// Hidden from the direct tool list and callable only from scripts.
    CodeModeOnly,
    /// Hidden from both the direct tool list and the script catalog.
    Hidden,
}

/// One exposure override matched against a wire name, `namespace:<name>`, or
/// `kind:<tool_kind>`. Later matching rules win.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodemodeExposureRule {
    pub pattern: String,
    pub exposure: CodemodeExposure,
}

/// Session-scoped Code Mode configuration, installed as a toolset resource so
/// the service and the sampler-side tool filtering see the same policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodemodeRuntimeConfig {
    /// Exposure for tools matched by no rule.
    pub default_exposure: CodemodeExposure,
    /// Ordered glob rules; the last matching rule wins.
    pub rules: Vec<CodemodeExposureRule>,
    /// Tools to list first in the static catalog prompt.
    pub pinned: Vec<String>,
    /// Model allow-list globs; empty allows every model.
    pub models: Vec<String>,
    /// Model deny-list globs, applied after the allow-list.
    pub exclude_models: Vec<String>,
    /// Hide every scriptable tool's direct entry while keeping it callable
    /// from scripts.
    pub code_mode_only: bool,
    pub max_parallel: u32,
    pub max_tool_calls: u32,
    pub timeout_ms: u64,
    pub max_timeout_ms: u64,
    pub max_output_bytes: usize,
    pub max_output_bytes_cap: usize,
    pub max_code_bytes: usize,
    pub max_heap_bytes: Option<usize>,
    pub max_store_bytes: usize,
    pub max_store_entries: usize,
    pub max_cells: usize,
    pub cell_idle_timeout_ms: u64,
    /// Byte budget for the catalog snippet appended to the tool description.
    pub prompt_max_bytes: usize,
}

impl Default for CodemodeRuntimeConfig {
    fn default() -> Self {
        Self {
            default_exposure: CodemodeExposure::Direct,
            rules: Vec::new(),
            pinned: vec![
                "read_file".to_string(),
                "search_replace".to_string(),
                "run_terminal_cmd".to_string(),
                "grep".to_string(),
                "list_dir".to_string(),
            ],
            models: Vec::new(),
            exclude_models: Vec::new(),
            code_mode_only: false,
            max_parallel: DEFAULT_MAX_PARALLEL,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_timeout_ms: DEFAULT_MAX_TIMEOUT_MS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_output_bytes_cap: DEFAULT_MAX_OUTPUT_BYTES_CAP,
            max_code_bytes: DEFAULT_MAX_CODE_BYTES,
            max_heap_bytes: None,
            max_store_bytes: DEFAULT_MAX_STORE_BYTES,
            max_store_entries: DEFAULT_MAX_STORE_ENTRIES,
            max_cells: DEFAULT_MAX_CELLS,
            cell_idle_timeout_ms: DEFAULT_CELL_IDLE_TIMEOUT_MS,
            prompt_max_bytes: DEFAULT_PROMPT_MAX_BYTES,
        }
    }
}

impl CodemodeRuntimeConfig {
    /// Whether `model_id` may see/use `codemode`. Empty allow-list allows all;
    /// an explicit allow-list rejects an unknown model id.
    pub fn model_allowed(&self, model_id: &str) -> bool {
        let model = model_id.trim();
        if model.is_empty() {
            return self.models.is_empty();
        }
        if self
            .exclude_models
            .iter()
            .any(|pattern| glob_match(pattern, model))
        {
            return false;
        }
        if self.models.is_empty() {
            return true;
        }
        self.models.iter().any(|pattern| glob_match(pattern, model))
    }

    /// Resolve a tool's exposure. `scriptable` is the catalog eligibility from
    /// [`is_scriptable_tool`]; non-scriptable tools can only stay direct or be
    /// hidden (CodeModeOnly is their effective Hidden).
    pub fn effective_exposure(
        &self,
        wire_name: &str,
        identity: Option<&ToolIdentity>,
        is_mcp: bool,
        scriptable: bool,
    ) -> CodemodeExposure {
        let mut exposure = self.default_exposure;
        for rule in &self.rules {
            if rule_matches(&rule.pattern, wire_name, identity, is_mcp) {
                exposure = rule.exposure;
            }
        }
        if !scriptable && exposure == CodemodeExposure::CodeModeOnly {
            return CodemodeExposure::Hidden;
        }
        exposure
    }

    /// Effective exposure after applying `code_mode_only` (direct entries of
    /// scriptable tools are hidden).
    pub fn direct_exposure(
        &self,
        wire_name: &str,
        identity: Option<&ToolIdentity>,
        is_mcp: bool,
        scriptable: bool,
    ) -> CodemodeExposure {
        let exposure = self.effective_exposure(wire_name, identity, is_mcp, scriptable);
        if scriptable && self.code_mode_only && exposure == CodemodeExposure::Direct {
            return CodemodeExposure::Scriptable;
        }
        exposure
    }

    pub fn config_limits(&self) -> CodeModeConfigLimits {
        let max_timeout_ms = self.max_timeout_ms.max(1);
        let max_output_bytes_cap = self.max_output_bytes_cap.max(self.max_output_bytes).max(256);
        CodeModeConfigLimits {
            max_parallel: self.max_parallel.clamp(1, 16),
            max_tool_calls: self.max_tool_calls.max(1),
            timeout_ms: self.timeout_ms.max(1).min(max_timeout_ms),
            max_timeout_ms,
            max_output_bytes: self.max_output_bytes.max(256).min(max_output_bytes_cap),
            max_output_bytes_cap,
            max_code_bytes: self.max_code_bytes.max(256),
            max_heap_bytes: self.max_heap_bytes,
            max_store_bytes: self.max_store_bytes,
            max_store_entries: self.max_store_entries.max(1),
            max_cells: self.max_cells.max(1),
            cell_idle_timeout_ms: self.cell_idle_timeout_ms.max(max_timeout_ms).max(1_000),
        }
    }
}

/// Clamped runtime limits derived from [`CodemodeRuntimeConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeModeConfigLimits {
    pub max_parallel: u32,
    pub max_tool_calls: u32,
    pub timeout_ms: u64,
    pub max_timeout_ms: u64,
    pub max_output_bytes: usize,
    pub max_output_bytes_cap: usize,
    pub max_code_bytes: usize,
    pub max_heap_bytes: Option<usize>,
    pub max_store_bytes: usize,
    pub max_store_entries: usize,
    pub max_cells: usize,
    pub cell_idle_timeout_ms: u64,
}

/// Built-in kinds a script may call. Orchestration, planning, media, and
/// recursive tools stay direct-only.
const SCRIPTABLE_KINDS: &[ToolKind] = &[
    ToolKind::Read,
    ToolKind::Edit,
    ToolKind::Delete,
    ToolKind::Write,
    ToolKind::Move,
    ToolKind::Search,
    ToolKind::Lsp,
    ToolKind::Execute,
    ToolKind::ListDir,
    ToolKind::List,
    ToolKind::Skill,
    ToolKind::BackgroundTaskAction,
    ToolKind::WaitTasksAction,
    ToolKind::KillTaskAction,
    ToolKind::MemorySearch,
    ToolKind::MemoryGet,
    ToolKind::WebSearch,
    ToolKind::WebFetch,
];

/// Whether a wire name is exposed to scripts. MCP tools are admitted by their
/// qualified name; built-ins need a kind from [`SCRIPTABLE_KINDS`].
pub fn is_scriptable_tool(
    wire_name: &str,
    identity: Option<&ToolIdentity>,
    is_mcp: bool,
) -> bool {
    if wire_name == CODEMODE_TOOL_NAME {
        return false;
    }
    if is_mcp {
        return true;
    }
    identity.is_some_and(|identity| SCRIPTABLE_KINDS.contains(&identity.tool_kind))
}

fn namespace_key(identity: Option<&ToolIdentity>, is_mcp: bool) -> String {
    if is_mcp {
        return "mcp".to_string();
    }
    match identity.map(|identity| identity.namespace) {
        Some(ToolNamespace::GrokBuild) => "grok_build".to_string(),
        Some(ToolNamespace::GrokBuildConcise) => "grok_build_concise".to_string(),
        Some(ToolNamespace::GrokBuildHashline) => "grok_build_hashline".to_string(),
        Some(ToolNamespace::Codex) => "codex".to_string(),
        Some(ToolNamespace::OpenCode) => "opencode".to_string(),
        Some(ToolNamespace::MCP) => "mcp".to_string(),
        None => String::new(),
    }
}

fn rule_matches(
    pattern: &str,
    wire_name: &str,
    identity: Option<&ToolIdentity>,
    is_mcp: bool,
) -> bool {
    if let Some(rest) = pattern.strip_prefix("namespace:") {
        let key = namespace_key(identity, is_mcp);
        return !key.is_empty() && glob_match(rest, &key);
    }
    if let Some(rest) = pattern.strip_prefix("kind:") {
        return identity
            .map(|identity| glob_match(rest, identity.tool_kind.as_key()))
            .unwrap_or(false);
    }
    glob_match(pattern, wire_name)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let Ok(glob) = globset::GlobBuilder::new(&pattern.to_ascii_lowercase())
        .case_insensitive(true)
        .build()
    else {
        return false;
    };
    glob.compile_matcher().is_match(text)
}

/// Which operation a `codemode` call performs on the persistent cell state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeModeAction {
    /// Execute `code` (one-shot, or inside `cell` when given).
    Run,
    /// Resume a cell suspended by `yield_control()`.
    Wait,
    /// Terminate a cell and discard its state.
    Terminate,
}

impl CodeModeAction {
    pub fn parse(input: Option<&str>) -> Result<Self, String> {
        match input.map(|raw| raw.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("run") | Some("spawn") | Some("feed") => Ok(Self::Run),
            Some("wait") | Some("resume") => Ok(Self::Wait),
            Some("terminate") | Some("kill") => Ok(Self::Terminate),
            Some(other) => Err(format!(
                "unknown action `{other}`; expected `run`, `wait`, or `terminate`"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Wait => "wait",
            Self::Terminate => "terminate",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CodeModePragma {
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
}

const CODEMODE_PRAGMA_PREFIXES: [&str; 2] = ["# @codemode:", "# @options:"];

fn parse_code_pragma(code: &str) -> Result<CodeModePragma, String> {
    let Some(first_line) = code.lines().next() else {
        return Ok(CodeModePragma::default());
    };
    let trimmed = first_line.trim_start();
    let Some(rest) = CODEMODE_PRAGMA_PREFIXES
        .iter()
        .find_map(|prefix| trimmed.strip_prefix(*prefix))
    else {
        return Ok(CodeModePragma::default());
    };
    let body = rest.trim();
    if body.is_empty() {
        return Err(
            "codemode pragma needs a JSON object, for example `# @codemode: {\"timeout_ms\": 60000}`"
                .to_string(),
        );
    }
    let value: Value = serde_json::from_str(body)
        .map_err(|error| format!("invalid codemode pragma JSON: {error}"))?;
    let Some(map) = value.as_object() else {
        return Err("codemode pragma must be a JSON object".to_string());
    };
    let mut pragma = CodeModePragma::default();
    for (key, value) in map {
        match key.as_str() {
            "timeout_ms" => pragma.timeout_ms = Some(pragma_u64(value, key)?),
            "max_output_bytes" => {
                let raw = pragma_u64(value, key)?;
                pragma.max_output_bytes = Some(usize::try_from(raw).map_err(|_| {
                    format!("codemode pragma `{key}` is out of range")
                })?);
            }
            other => {
                return Err(format!(
                    "unknown codemode pragma field `{other}`; supported fields: `timeout_ms`, `max_output_bytes`"
                ));
            }
        }
    }
    Ok(pragma)
}

fn pragma_u64(value: &Value, key: &str) -> Result<u64, String> {
    match value.as_u64() {
        Some(number) if number > 0 => Ok(number),
        Some(_) => Err(format!(
            "codemode pragma `{key}` must be greater than zero"
        )),
        None => Err(format!("codemode pragma `{key}` must be a positive integer")),
    }
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, Default)]
pub struct CodeModeToolInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "Python (Monty subset) script. Call tools by their catalog names (the signatures are listed below), use `help(\"name\")` for full parameter docs, `help(topic)`/`search(query, limit=10)` for ranked discovery, and `ALL_TOOLS` for wire names plus signatures, then `return` a JSON-serializable value. `print()` output is captured. Nested tool calls pass through the same permission, plan-mode, and hook checks as direct calls. A bare script string is also accepted as the whole input. Optional first-line pragma `# @codemode: {\"timeout_ms\": 60000, \"max_output_bytes\": 65536}` (alias `# @options:`) sets per-call limits from inside the script; explicit input fields win."
    )]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "Optional persistent cell id. Omit for a one-shot script. With `cell`, variables and imports persist across calls; `yield_control(value)` suspends the cell until `action=\"wait\"`."
    )]
    pub cell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "Cell action: `run` (default: create/feed the cell and run `code`), `wait` (resume after `yield_control`), or `terminate` (delete the cell)."
    )]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "Optional wall-clock budget for this call in milliseconds, clamped to the session maximum (default 600000). Use for builds/tests that exceed the default 30 s. Can also be set from the script's first-line pragma `# @codemode: {\"timeout_ms\": ...}`; this field wins over the pragma."
    )]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(
        description = "Optional model-visible output byte cap for this call, clamped to the session maximum (default cap 262144). The default output budget is 32768 bytes. Can also be set from the script's first-line pragma `# @codemode: {\"max_output_bytes\": ...}`; this field wins over the pragma."
    )]
    pub max_output_bytes: Option<usize>,
}

impl CodeModeToolInput {
    /// Accepts `{"code": ...}`, a bare JSON string, and the `{"raw": "..."}`
    /// wrapper the host applies to non-JSON arguments.
    fn from_value(value: Value) -> Result<Self, String> {
        match value {
            Value::String(code) => Ok(Self {
                code: Some(code),
                cell: None,
                action: None,
                timeout_ms: None,
                max_output_bytes: None,
            }),
            Value::Object(mut map) => {
                let code = take_string(&mut map, "code")?;
                let cell = take_string(&mut map, "cell")?;
                let action = take_string(&mut map, "action")?;
                let timeout_ms = take_u64(&mut map, "timeout_ms")?;
                let max_output_bytes = take_usize(&mut map, "max_output_bytes")?;
                let raw = take_string(&mut map, "raw")?;
                let code = code.or(raw);
                Ok(Self {
                    code,
                    cell,
                    action,
                    timeout_ms,
                    max_output_bytes,
                })
            }
            other => Err(format!(
                "expected a JSON object or a script string, got {}",
                json_kind(&other)
            )),
        }
    }
}

fn take_u64(
    map: &mut serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, String> {
    match map.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a non-negative integer")),
        Some(other) => Err(format!(
            "`{key}` must be a non-negative integer, got {}",
            json_kind(&other)
        )),
    }
}

fn take_usize(
    map: &mut serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<usize>, String> {
    match take_u64(map, key)? {
        None => Ok(None),
        Some(value) => usize::try_from(value)
            .map(Some)
            .map_err(|_| format!("`{key}` is out of range")),
    }
}

fn take_string(
    map: &mut serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, String> {
    match map.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(other) => Err(format!(
            "`{key}` must be a string, got {}",
            json_kind(&other)
        )),
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

impl<'de> Deserialize<'de> for CodeModeToolInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        Self::from_value(value).map_err(serde::de::Error::custom)
    }
}

impl From<CodeModeToolInput> for ToolInput {
    fn from(input: CodeModeToolInput) -> Self {
        ToolInput::Dynamic(serde_json::to_value(input).unwrap_or(Value::Object(Default::default())))
    }
}

/// One Code Mode run request from the tool to the session service.
#[derive(Debug)]
pub struct CodeModeRunRequest {
    pub code: String,
    /// Persistent cell id; `None` runs a one-shot script.
    pub cell: Option<String>,
    pub action: CodeModeAction,
    /// Optional per-call wall-clock override; clamped to the configured cap.
    pub timeout_ms: Option<u64>,
    /// Optional per-call output byte cap; clamped to the configured cap.
    pub max_output_bytes: Option<usize>,
    /// Outer `codemode` tool call id; synthetic nested ids derive from it.
    pub parent_call_id: String,
    /// Set when the outer tool future is dropped (turn cancel / abort).
    pub cancelled: Arc<AtomicBool>,
    /// Wakes the service out of an in-flight nested dispatch on cancel.
    pub cancel_notify: Arc<Notify>,
}

#[derive(Debug)]
pub enum CodeModeRunAck {
    /// Model-facing text: status, error, value, prints, warnings, and a short
    /// trace when useful.
    Completed { text: String },
    Rejected { code: &'static str, detail: String },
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

fn validate_cell_name(cell: &str) -> Result<(), xai_tool_runtime::ToolError> {
    if cell.is_empty() || cell.len() > 64 {
        return Err(xai_tool_runtime::ToolError::custom(
            "codemode_invalid_input",
            "`cell` must be 1 to 64 characters",
        ));
    }
    if !cell
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(xai_tool_runtime::ToolError::custom(
            "codemode_invalid_input",
            "`cell` may contain only letters, digits, `_`, and `-`",
        ));
    }
    Ok(())
}

impl crate::types::tool_metadata::ToolMetadata for CodeModeTool {
    fn kind(&self) -> ToolKind {
        ToolKind::CodeMode
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        r#"Run a Python (Monty subset) script that calls this session's read/write/edit/search/terminal/MCP tools as functions. Use it when a task needs **2+ tool calls**, batch reads/searches, MCP pagination, or code-side filtering/aggregation before returning a small result to the conversation. For a single read, edit, or shell command, call the direct tool instead.

The tool signatures available in this session are listed below (pinned tools first; the full list can be fetched at runtime with `help("name")` for full parameter details or `search("query", limit=10)` for BM25-ranked matches, and `ALL_TOOLS` lists wire names plus signatures). Parameter names that are not valid Python identifiers are exposed as normalized aliases (for example `-i` becomes `_i`); pass aliases as normal keyword arguments or pass raw wire keys with `**{"-i": true}`. Call tools with the same names and parameters as the direct tools; each returns `{"text": "...", "output": ...}`. Nested calls pass through the same permission, plan-mode, and hook gates as direct calls. Write/edit/terminal/Skill/background-task tools are available inside scripts too; orchestration tools (task/workflow/plan/ask/monitor/scheduler) stay direct-only, and `search`/`help` report them with `callable: false` or a direct-tool hint.

Helpers (no tool-call cost):
- `help("name")` full parameter docs; `help(topic)` ranked matches; `search(query, limit=10)` ranked tools with `signature` and `callable`; `ALL_TOOLS`
- `text(value)` append to output and return the string
- `image(data_uri)` attach a base64 image (up to 5)
- `exit(value)` end the script early with a result
- `store(key, value, desc=None)` / `load(key)` persistent session store across scripts/cells; optional one-line `desc` labels the value in the post-compaction key summary
- `yield_control(value)` inside a `cell` suspends it; resume later with `action="wait"`

Cells: pass `cell="<id>"` to keep variables/imports across calls; `action="wait"` resumes after `yield_control`; `action="terminate"` deletes the cell. Omit `cell` for a one-shot script. Async scripts may use `asyncio.gather(...)` to run up to the configured concurrency limit.

Limits: 30 s wall clock, 50 tool calls, 32 KiB returned text (configurable). Optional per-call `timeout_ms` / `max_output_bytes` overrides are clamped to session maxima; a first-line pragma `# @codemode: {"timeout_ms": 60000, "max_output_bytes": 65536}` (alias `# @options:`) sets them from inside the script, with explicit input fields winning. Active cells and idle cells capped per session. Errors raised by denied/failing tools are Python exceptions you can catch and fall back on.

Example (batch read + filter):
```python
paths = ["Cargo.toml", "README.md"]
return {p: read_file(target_file=p, limit=60)["text"][:1200] for p in paths}
```
Example (persistent cell):
```python
files = [path for path in list_dir(target_directory="src")["text"].splitlines()]
text(f"remembered {len(files)} entries")
return len(files)
```
`"#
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
            tool_scope: Some(xai_tool_protocol::ToolScope::Write),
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

        let action = CodeModeAction::parse(input.action.as_deref()).map_err(|message| {
            xai_tool_runtime::ToolError::custom("codemode_invalid_input", message)
        })?;
        let cell = input
            .cell
            .map(|cell| cell.trim().to_string())
            .filter(|cell| !cell.is_empty());
        let mut timeout_ms = input.timeout_ms;
        let mut max_output_bytes = input.max_output_bytes;
        if timeout_ms == Some(0) {
            return Err(xai_tool_runtime::ToolError::custom(
                "codemode_invalid_input",
                "`timeout_ms` must be greater than zero",
            ));
        }
        if max_output_bytes == Some(0) {
            return Err(xai_tool_runtime::ToolError::custom(
                "codemode_invalid_input",
                "`max_output_bytes` must be greater than zero",
            ));
        }
        let code = input.code.unwrap_or_default();
        match action {
            CodeModeAction::Wait | CodeModeAction::Terminate => {
                let Some(cell) = cell.as_deref() else {
                    return Err(xai_tool_runtime::ToolError::custom(
                        "codemode_invalid_input",
                        "`cell` is required for action `wait` or `terminate`",
                    ));
                };
                validate_cell_name(cell)?;
            }
            CodeModeAction::Run => {
                if code.trim().is_empty() {
                    return Err(xai_tool_runtime::ToolError::custom(
                        "codemode_invalid_input",
                        "`code` must not be empty",
                    ));
                }
                if let Some(cell) = cell.as_deref() {
                    validate_cell_name(cell)?;
                }
                let pragma = parse_code_pragma(&code).map_err(|message| {
                    xai_tool_runtime::ToolError::custom("codemode_invalid_input", message)
                })?;
                timeout_ms = timeout_ms.or(pragma.timeout_ms);
                max_output_bytes = max_output_bytes.or(pragma.max_output_bytes);
            }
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
                    code,
                    cell,
                    action,
                    timeout_ms,
                    max_output_bytes,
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
    use serde_json::json;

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
            code: Some("return 1".to_string()),
            cell: None,
            action: None,
            timeout_ms: None,
            max_output_bytes: None,
        };
        let tool_input: ToolInput = input.clone().into();
        let ToolInput::Dynamic(value) = tool_input else {
            panic!("codemode input must stay a dynamic tool input");
        };
        assert_eq!(value.get("code").and_then(|v| v.as_str()), Some("return 1"));
    }

    #[test]
    fn input_accepts_freeform_strings_and_raw_wrappers() {
        let bare: CodeModeToolInput = serde_json::from_value(json!("return 42")).expect("bare");
        assert_eq!(bare.code.as_deref(), Some("return 42"));

        let wrapped: CodeModeToolInput =
            serde_json::from_value(json!({"raw": "return 7"})).expect("raw");
        assert_eq!(wrapped.code.as_deref(), Some("return 7"));

        let object: CodeModeToolInput = serde_json::from_value(json!({
            "code": "return 1",
            "cell": "c1",
            "action": "wait"
        }))
        .expect("object");
        assert_eq!(object.cell.as_deref(), Some("c1"));
        assert_eq!(object.action.as_deref(), Some("wait"));

        let limited: CodeModeToolInput = serde_json::from_value(json!({
            "code": "return 1",
            "timeout_ms": 120000,
            "max_output_bytes": 65536
        }))
        .expect("limits");
        assert_eq!(limited.timeout_ms, Some(120_000));
        assert_eq!(limited.max_output_bytes, Some(65_536));

        assert!(serde_json::from_value::<CodeModeToolInput>(json!({"cell": 3})).is_err());
        assert!(
            serde_json::from_value::<CodeModeToolInput>(json!({"timeout_ms": "slow"})).is_err()
        );
    }

    #[test]
    fn code_pragma_parses_limits_and_rejects_invalid_values() {
        let pragma = parse_code_pragma(
            "# @codemode: {\"timeout_ms\": 120000, \"max_output_bytes\": 65536}\nreturn 1",
        )
        .expect("valid pragma");
        assert_eq!(pragma.timeout_ms, Some(120_000));
        assert_eq!(pragma.max_output_bytes, Some(65_536));
        let alias = parse_code_pragma("# @options: {\"timeout_ms\": 5000}\nreturn 1")
            .expect("alias pragma");
        assert_eq!(alias.timeout_ms, Some(5_000));
        assert_eq!(parse_code_pragma("return 1").expect("no pragma"), CodeModePragma::default());
        let ignored_later = parse_code_pragma("x = 1\n# @codemode: {\"timeout_ms\": 5}\nreturn x")
            .expect("later pragma ignored");
        assert_eq!(ignored_later, CodeModePragma::default());
        assert!(parse_code_pragma("# @codemode: []\nreturn 1").is_err());
        assert!(parse_code_pragma("# @codemode: {\"timeout_ms\": 0}\nreturn 1").is_err());
        assert!(parse_code_pragma("# @codemode: {\"bogus\": 1}\nreturn 1").is_err());
        assert!(parse_code_pragma("# @codemode: {bad}\nreturn 1").is_err());
    }

    #[test]
    fn actions_parse_aliases_and_reject_unknown() {
        assert_eq!(CodeModeAction::parse(None), Ok(CodeModeAction::Run));
        assert_eq!(CodeModeAction::parse(Some("spawn")), Ok(CodeModeAction::Run));
        assert_eq!(CodeModeAction::parse(Some("wait")), Ok(CodeModeAction::Wait));
        assert_eq!(
            CodeModeAction::parse(Some("terminate")),
            Ok(CodeModeAction::Terminate)
        );
        assert!(CodeModeAction::parse(Some("bogus")).is_err());
    }

    #[test]
    fn config_rules_match_wire_namespace_and_kind() {
        let mut config = CodemodeRuntimeConfig::default();
        assert_eq!(
            config.effective_exposure("mcp__github__search", None, true, true),
            CodemodeExposure::Direct
        );
        config.rules.push(CodemodeExposureRule {
            pattern: "mcp__*".to_string(),
            exposure: CodemodeExposure::Hidden,
        });
        assert_eq!(
            config.effective_exposure("mcp__github__search", None, true, true),
            CodemodeExposure::Hidden
        );
        config.rules.push(CodemodeExposureRule {
            pattern: "namespace:mcp".to_string(),
            exposure: CodemodeExposure::CodeModeOnly,
        });
        assert_eq!(
            config.effective_exposure("mcp__github__search", None, true, true),
            CodemodeExposure::CodeModeOnly
        );
    }

    #[test]
    fn code_mode_only_hides_direct_entries_of_scriptable_tools() {
        let mut config = CodemodeRuntimeConfig::default();
        config.code_mode_only = true;
        assert_eq!(
            config.direct_exposure("read_file", None, false, true),
            CodemodeExposure::Scriptable
        );
        assert_eq!(
            config.direct_exposure("task", None, false, false),
            CodemodeExposure::Direct
        );
    }

    #[test]
    fn model_allow_and_exclude_globs_gate_models() {
        let mut config = CodemodeRuntimeConfig::default();
        assert!(config.model_allowed(""));
        config.models = vec!["grok-*".to_string()];
        assert!(config.model_allowed("grok-4"));
        assert!(!config.model_allowed("claude-4"));
        assert!(!config.model_allowed(""));
        config.exclude_models = vec!["*preview*".to_string()];
        assert!(!config.model_allowed("grok-preview"));
    }

    #[test]
    fn scriptable_tool_scope_covers_read_write_execute_but_not_orchestration() {
        for kind in [
            ToolKind::Read,
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Write,
            ToolKind::Move,
            ToolKind::Search,
            ToolKind::Lsp,
            ToolKind::Execute,
            ToolKind::ListDir,
            ToolKind::List,
            ToolKind::Skill,
            ToolKind::BackgroundTaskAction,
            ToolKind::WaitTasksAction,
            ToolKind::KillTaskAction,
            ToolKind::MemorySearch,
            ToolKind::MemoryGet,
            ToolKind::WebSearch,
            ToolKind::WebFetch,
        ] {
            let identity = ToolIdentity {
                tool_kind: kind,
                namespace: ToolNamespace::GrokBuild,
                presentation_name: kind.presentation_name(),
                read_only: false,
            };
            assert!(
                is_scriptable_tool("tool", Some(&identity), false),
                "{kind:?} should be scriptable"
            );
        }
        for kind in [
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
            let identity = ToolIdentity {
                tool_kind: kind,
                namespace: ToolNamespace::GrokBuild,
                presentation_name: kind.presentation_name(),
                read_only: false,
            };
            assert!(
                !is_scriptable_tool("tool", Some(&identity), false),
                "{kind:?} should stay direct-only"
            );
        }
        assert!(is_scriptable_tool("github__search", None, true));
        assert!(!is_scriptable_tool(CODEMODE_TOOL_NAME, None, false));
    }

    #[test]
    fn config_limits_clamp_defaults_and_overrides() {
        let defaults = CodemodeRuntimeConfig::default().config_limits();
        assert_eq!(defaults.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(defaults.max_timeout_ms, DEFAULT_MAX_TIMEOUT_MS);
        assert_eq!(defaults.max_output_bytes, DEFAULT_MAX_OUTPUT_BYTES);
        assert_eq!(defaults.max_output_bytes_cap, DEFAULT_MAX_OUTPUT_BYTES_CAP);
        assert_eq!(defaults.max_cells, DEFAULT_MAX_CELLS);
        assert_eq!(defaults.cell_idle_timeout_ms, DEFAULT_CELL_IDLE_TIMEOUT_MS);

        let mut config = CodemodeRuntimeConfig::default();
        config.timeout_ms = 500_000;
        config.max_timeout_ms = 120_000;
        config.max_output_bytes = 64_000;
        config.max_output_bytes_cap = 131_072;
        config.max_cells = 0;
        config.cell_idle_timeout_ms = 1;
        let limits = config.config_limits();
        assert_eq!(limits.timeout_ms, 120_000);
        assert_eq!(limits.max_timeout_ms, 120_000);
        assert_eq!(limits.max_output_bytes, 64_000);
        assert_eq!(limits.max_output_bytes_cap, 131_072);
        assert_eq!(limits.max_cells, 1);
        assert_eq!(limits.cell_idle_timeout_ms, 120_000);
    }
}
