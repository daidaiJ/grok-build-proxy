//! Monty (Python subset) adapter for the `codemode-monty` feature.
//!
//! Monty is synchronous and runs on the caller's thread. This adapter maps the
//! request budgets onto [`ResourceLimits`] and drives `RunProgress` by calling
//! the [`HostCallBridge`] at each suspension point. Async scripts either use
//! eager resolution for an immediate `await` or collect pending calls and
//! resolve them through [`HostCallBridge::call_batch`] at `ResolveFutures`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use monty::{MontyRun, RunProgress};
use monty_types::{
    CallArgs, CompileOptions, ExcType, ExtFunctionResult, MontyException, MontyObject,
    NameLookupResult, ObjectRef, PrintWriter, ResourceLimits, ResourceTracker,
};
use num_bigint::BigInt;
use serde_json::Value;

use crate::catalog::CatalogTool;
use crate::declarations::{
    SearchDoc, bm25_search, raw_kwarg_names, render_tool_help, search_score,
    tool_param_bindings, tool_param_search_text, tool_signature,
};
use crate::names::{
    ALL_TOOLS_CONSTANT, EXIT_FUNCTION, HELP_FUNCTION, HELPER_FUNCTIONS, IMAGE_FUNCTION,
    LOAD_FUNCTION, SEARCH_FUNCTION, STORE_FUNCTION, TEXT_FUNCTION, YIELD_FUNCTION,
    format_unknown_name_message, suggest_names,
};
use crate::runtime::{CodeRuntime, HostCallBridge, elapsed_ms};
use crate::types::{
    CallStatus, CodeError, CodeErrorKind, CodeLimits, CodeRequest, CodeResult, HostCallError,
    MAX_RESULT_IMAGES, ToolCallTrace,
};

/// One script-callable tool: the Python spelling scripts use, the wire name the
/// host bridge receives, and its positional parameter order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MontyTool {
    pub wire_name: String,
    pub python_name: String,
    /// Wire parameter names in Python positional order.
    pub parameters: Vec<String>,
    /// Python keyword alias -> wire property name for normalized parameters.
    pub keyword_aliases: Vec<(String, String)>,
    pub description: String,
    pub read_only: bool,
    /// One-line callable signature rendered from the catalog schema.
    pub signature: String,
    /// Detailed help body (signature, description, parameters).
    pub help_doc: String,
    /// Searchable parameter text (names, aliases, descriptions).
    pub param_text: String,
    /// Wire names that remain raw `**kwargs` because no safe alias exists.
    pub raw_kwargs: Vec<String>,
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
            keyword_aliases: Vec::new(),
            description: String::new(),
            read_only: false,
            signature: String::new(),
            help_doc: String::new(),
            param_text: String::new(),
            raw_kwargs: Vec::new(),
        }
    }

    /// Mirror the stub declaration order: required parameters, then optional.
    pub fn from_catalog(tool: &CatalogTool) -> Self {
        let bindings = tool_param_bindings(tool);
        let parameters = bindings
            .iter()
            .map(|binding| binding.wire_name.clone())
            .collect();
        let keyword_aliases = bindings
            .iter()
            .filter(|binding| binding.python_name != binding.wire_name)
            .map(|binding| (binding.python_name.clone(), binding.wire_name.clone()))
            .collect();
        Self {
            wire_name: tool.wire_name.clone(),
            python_name: tool.python_name.clone(),
            parameters,
            keyword_aliases,
            description: tool.description.clone(),
            read_only: tool.read_only,
            signature: tool_signature(tool),
            help_doc: render_tool_help(tool),
            param_text: tool_param_search_text(tool),
            raw_kwargs: raw_kwarg_names(tool),
        }
    }

    fn signature(&self) -> String {
        if !self.signature.is_empty() {
            return self.signature.clone();
        }
        if self.parameters.is_empty() {
            return format!("{}() -> Any", self.python_name);
        }
        let params = self
            .parameters
            .iter()
            .map(|name| format!("{name}: Any"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{}({params}) -> Any", self.python_name)
    }

    fn compact_note(&self) -> String {
        let mut parts = Vec::new();
        if !self.keyword_aliases.is_empty() {
            let aliases = self
                .keyword_aliases
                .iter()
                .map(|(python_name, wire_name)| format!("{python_name}=\"{wire_name}\""))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("aliases: {aliases}"));
        }
        if !self.raw_kwargs.is_empty() {
            let raw = self
                .raw_kwargs
                .iter()
                .map(|name| format!("\"{name}\""))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("raw kwargs: {raw}"));
        }
        if parts.is_empty() {
            return String::new();
        }
        let note = parts.join("; ");
        if note.len() <= 200 {
            note
        } else {
            let (mut cut, _) = crate::result::truncate_utf8(&note, 197);
            cut.push_str("...");
            cut
        }
    }

    fn compact_line(&self) -> String {
        let description = first_line(&self.description, 160);
        let mut line = if description.is_empty() {
            self.signature()
        } else {
            format!("{} - {description}", self.signature())
        };
        let note = self.compact_note();
        if !note.is_empty() {
            line.push_str(&format!(" [{note}]"));
        }
        line
    }
}

/// Mutable output accumulated while driving one script.
#[derive(Debug, Default)]
pub(super) struct RunAccum {
    pub output: String,
    pub tool_calls: Vec<ToolCallTrace>,
    pub images: Vec<String>,
    pub warnings: Vec<String>,
}

impl RunAccum {
    pub(super) fn finish(
        self,
        value: Option<Value>,
        error: Option<CodeError>,
        started: Instant,
    ) -> CodeResult {
        CodeResult {
            value,
            output: self.output,
            tool_calls: self.tool_calls,
            logs_truncated: false,
            code_truncated: false,
            error,
            duration_ms: elapsed_ms(started),
            images: self.images,
            warnings: self.warnings,
        }
    }
}

/// The result of handling a function call that is a runtime helper.
pub(super) enum InternalCall {
    NotHelper,
    Exit(MontyObject),
    Value(Result<MontyObject, MontyException>),
}

/// The Monty runtime. Construction takes the tools that should exist in the
/// script namespace; the session service builds this from its catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MontyRuntime {
    tools: Vec<MontyTool>,
    help_text: String,
    all_tools: Value,
    direct_only: Vec<String>,
}

impl MontyRuntime {
    pub fn new(tools: impl IntoIterator<Item = MontyTool>) -> Self {
        Self {
            tools: tools.into_iter().collect(),
            help_text: String::new(),
            all_tools: Value::Array(Vec::new()),
            direct_only: Vec::new(),
        }
    }

    /// Install the generated `help()` text and the `ALL_TOOLS` list. The
    /// session service renders both from the live catalog on every run.
    pub fn with_help(mut self, help_text: impl Into<String>, all_tools: Value) -> Self {
        self.help_text = help_text.into();
        self.all_tools = all_tools;
        self
    }

    /// Install names of tools that exist in the session but are only callable
    /// directly (used for unknown-name hints).
    pub fn with_direct_only(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.direct_only = names.into_iter().collect();
        self
    }

    pub(super) fn tool_for_python_name(&self, python_name: &str) -> Option<&MontyTool> {
        self.tools
            .iter()
            .find(|tool| tool.python_name == python_name)
    }

    pub(super) fn input_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .tools
            .iter()
            .map(|tool| tool.python_name.clone())
            .collect();
        for helper in HELPER_FUNCTIONS {
            names.push(helper.to_string());
        }
        names.push(ALL_TOOLS_CONSTANT.to_string());
        names
    }

    pub(super) fn input_values(&self) -> Vec<MontyObject> {
        let mut values: Vec<MontyObject> = self
            .tools
            .iter()
            .map(|tool| MontyObject::function(tool.python_name.clone(), None))
            .collect();
        for helper in HELPER_FUNCTIONS {
            values.push(MontyObject::function(helper.to_string(), None));
        }
        values.push(json_to_monty(&self.all_tools));
        values
    }

    pub(super) fn named_inputs(&self) -> Vec<(String, MontyObject)> {
        self.input_names()
            .into_iter()
            .zip(self.input_values())
            .collect()
    }

    /// Message for an unresolved name, including close tool names and
    /// direct-only tool guidance.
    pub(super) fn unknown_name_message(&self, name: &str) -> String {
        let mut candidates: Vec<&str> = Vec::new();
        for tool in &self.tools {
            candidates.push(tool.python_name.as_str());
            candidates.push(tool.wire_name.as_str());
        }
        let suggestions = suggest_names(name, candidates);
        let mut message = format_unknown_name_message(name, &suggestions);
        if self.direct_only.iter().any(|candidate| candidate == name) {
            message.push_str(&format!(
                " `{name}` is a direct tool and is not callable from codemode; call it directly instead."
            ));
        } else {
            let direct = suggest_names(name, self.direct_only.iter().map(String::as_str));
            if let Some(hit) = direct.first() {
                message.push_str(&format!(
                    " `{hit}` is a direct tool and is not callable from codemode; call it directly instead."
                ));
            }
        }
        message
    }

    pub(super) fn error_message(&self, error: &HostCallError) -> String {
        match error {
            HostCallError::UnknownTool { name } => self.unknown_name_message(name),
            other => other.to_string(),
        }
    }

    pub(super) fn host_exception(&self, error: &HostCallError) -> MontyException {
        match error {
            HostCallError::UnknownTool { name } => MontyException::new(
                ExcType::NameError,
                Some(self.unknown_name_message(name)),
            ),
            other => host_error_to_exception(other),
        }
    }

    fn help_header(&self) -> Option<&str> {
        self.help_text
            .lines()
            .next()
            .filter(|line| line.starts_with("# codemode catalog"))
    }

    fn filter_help_lines(&self, needle_lower: &str) -> String {
        let mut out = String::new();
        let mut matched = 0usize;
        for line in self.help_text.lines() {
            if line.starts_with("# codemode catalog") {
                out.push_str(line);
                out.push('\n');
            } else if line.to_ascii_lowercase().contains(needle_lower) {
                out.push_str(line);
                out.push('\n');
                matched += 1;
            }
        }
        if matched == 0 {
            return self.no_help_match(needle_lower);
        }
        out
    }

    fn no_help_match(&self, topic: &str) -> String {
        let mut candidates: Vec<&str> = Vec::new();
        for tool in &self.tools {
            candidates.push(tool.wire_name.as_str());
            candidates.push(tool.python_name.as_str());
        }
        for name in &self.direct_only {
            candidates.push(name.as_str());
        }
        let suggestions = suggest_names(topic, candidates);
        let mut message = format!(
            "# no tools matching `{topic}`; call search(\"{topic}\") or help() for the full list\n"
        );
        if !suggestions.is_empty() {
            message.push_str(&format!("# did you mean: {}?\n", suggestions.join(", ")));
        }
        message
    }

    fn filtered_help(&self, topic: Option<&str>) -> String {
        let Some(topic) = topic.map(str::trim).filter(|topic| !topic.is_empty()) else {
            return self.help_text.clone();
        };
        if let Some(tool) = self.tools.iter().find(|tool| {
            tool.wire_name.eq_ignore_ascii_case(topic)
                || tool.python_name.eq_ignore_ascii_case(topic)
        }) {
            if tool.help_doc.is_empty() {
                return self.filter_help_lines(&topic.to_ascii_lowercase());
            }
            let mut out = String::new();
            if let Some(header) = self.help_header() {
                out.push_str(header);
                out.push('\n');
            }
            out.push_str(&tool.help_doc);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            return out;
        }

        let docs: Vec<SearchDoc<'_>> = self
            .tools
            .iter()
            .map(|tool| SearchDoc {
                wire_name: &tool.wire_name,
                python_name: &tool.python_name,
                description: &tool.description,
                param_text: &tool.param_text,
            })
            .collect();
        let mut hits: Vec<(f64, &MontyTool)> = bm25_search(&docs, topic)
            .into_iter()
            .filter_map(|(index, score)| self.tools.get(index).map(|tool| (score, tool)))
            .collect();
        hits.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| left.1.wire_name.cmp(&right.1.wire_name))
        });
        let mut direct_hits: Vec<(i64, &str)> = self
            .direct_only
            .iter()
            .filter_map(|name| {
                search_score(name, name, "", "", topic).map(|score| (score, name.as_str()))
            })
            .collect();
        direct_hits.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(right.1))
        });
        if hits.is_empty() && direct_hits.is_empty() {
            return self.no_help_match(topic);
        }
        let mut out = String::new();
        if let Some(header) = self.help_header() {
            out.push_str(header);
            out.push('\n');
        }
        for (_, tool) in hits.into_iter().take(20) {
            out.push_str(&tool.compact_line());
            out.push('\n');
        }
        for (_, name) in direct_hits.into_iter().take(5) {
            out.push_str(&format!(
                "# {name}: direct tool — call it directly; not callable inside codemode\n"
            ));
        }
        out
    }

    /// Handle one helper call without consuming the Monty resume object.
    pub(super) fn eval_internal(
        &self,
        name: &str,
        args: &CallArgs,
        host: &mut dyn HostCallBridge,
        accum: &mut RunAccum,
    ) -> InternalCall {
        match name {
            HELP_FUNCTION => {
                let topic = match helper_arg(args, 0, "topic") {
                    Some(value) => match value.as_str() {
                        Some(topic) => Some(topic.to_string()),
                        None => {
                            return InternalCall::Value(Err(type_error(
                                "help(topic) expects a string topic",
                            )));
                        }
                    },
                    None => None,
                };
                InternalCall::Value(Ok(MontyObject::string(
                    self.filtered_help(topic.as_deref()),
                )))
            }
            SEARCH_FUNCTION => {
                let query = match helper_arg(args, 0, "query") {
                    Some(value) => match value.as_str() {
                        Some(query) => query.to_string(),
                        None => {
                            return InternalCall::Value(Err(type_error(
                                "search(query, limit=10) expects a string query",
                            )));
                        }
                    },
                    None => String::new(),
                };
                let limit = match helper_arg(args, 1, "limit") {
                    Some(value) => match value.as_int() {
                        Some(raw) => raw.clamp(1, 50) as usize,
                        None => {
                            return InternalCall::Value(Err(type_error(
                                "search(query, limit=10) expects an integer limit",
                            )));
                        }
                    },
                    None => 10,
                };
                let docs: Vec<SearchDoc<'_>> = self
                    .tools
                    .iter()
                    .map(|tool| SearchDoc {
                        wire_name: &tool.wire_name,
                        python_name: &tool.python_name,
                        description: &tool.description,
                        param_text: &tool.param_text,
                    })
                    .collect();
                let mut hits: Vec<(f64, String, Value)> = Vec::new();
                for (index, score) in bm25_search(&docs, &query) {
                    if let Some(tool) = self.tools.get(index) {
                        hits.push((
                            score,
                            tool.wire_name.clone(),
                            serde_json::json!({
                                "name": tool.wire_name,
                                "py_name": tool.python_name,
                                "signature": tool.signature(),
                                "description": first_line(&tool.description, 160),
                                "read_only": tool.read_only,
                                "callable": true,
                            }),
                        ));
                    }
                }
                if !query.trim().is_empty() {
                    for name in &self.direct_only {
                        if let Some(score) = search_score(name, name, "", "", &query) {
                            hits.push((
                                (score as f64) - 1.0,
                                name.clone(),
                                serde_json::json!({
                                    "name": name,
                                    "py_name": Value::Null,
                                    "signature": Value::Null,
                                    "description": "Direct tool: call it directly; not callable inside codemode.",
                                    "read_only": Value::Null,
                                    "callable": false,
                                }),
                            ));
                        }
                    }
                }
                hits.sort_by(|left, right| {
                    right
                        .0
                        .total_cmp(&left.0)
                        .then_with(|| left.1.cmp(&right.1))
                });
                let items: Vec<Value> = hits
                    .into_iter()
                    .take(limit)
                    .map(|(_, _, item)| item)
                    .collect();
                InternalCall::Value(Ok(json_to_monty(&Value::Array(items))))
            }
            TEXT_FUNCTION => {
                let Some(value) = helper_arg(args, 0, "value") else {
                    return InternalCall::Value(Err(type_error(
                        "text(value) requires one argument",
                    )));
                };
                let json = monty_to_json(value);
                let text = match &json {
                    Value::String(text) => text.clone(),
                    other => serde_json::to_string(other)
                        .unwrap_or_else(|_| "null".to_string()),
                };
                accum.output.push_str(&text);
                if !accum.output.ends_with('\n') {
                    accum.output.push('\n');
                }
                InternalCall::Value(Ok(MontyObject::string(text)))
            }
            IMAGE_FUNCTION => {
                let Some(value) = helper_arg(args, 0, "data_uri") else {
                    return InternalCall::Value(Err(type_error(
                        "image(data_uri) requires one argument",
                    )));
                };
                let Some(uri) = value.as_str().map(str::to_string) else {
                    return InternalCall::Value(Err(type_error(
                        "image(data_uri) expects a data URI string",
                    )));
                };
                if !uri.starts_with("data:image/") || !uri.contains(";base64,") {
                    return InternalCall::Value(Err(MontyException::new(
                        ExcType::ValueError,
                        Some(
                            "image(data_uri) expects a base64 image data URI like `data:image/png;base64,...`"
                                .to_string(),
                        ),
                    )));
                }
                if accum.images.len() >= MAX_RESULT_IMAGES {
                    return InternalCall::Value(Err(MontyException::new(
                        ExcType::ValueError,
                        Some(format!(
                            "image() is limited to {MAX_RESULT_IMAGES} images per run"
                        )),
                    )));
                }
                accum.images.push(uri.clone());
                InternalCall::Value(Ok(MontyObject::string(uri)))
            }
            EXIT_FUNCTION => {
                let value = helper_arg(args, 0, "value")
                    .map(|value| json_to_monty(&monty_to_json(value)))
                    .unwrap_or_else(MontyObject::none);
                InternalCall::Exit(value)
            }
            YIELD_FUNCTION => InternalCall::Value(Err(MontyException::new(
                ExcType::RuntimeError,
                Some(
                    "yield_control() is only available inside a persistent cell; pass cell=\"<id>\" and use action=\"wait\" to continue"
                        .to_string(),
                ),
            ))),
            STORE_FUNCTION => {
                let Some(key) = helper_arg(args, 0, "key").and_then(|value| value.as_str().map(str::to_string)) else {
                    return InternalCall::Value(Err(type_error(
                        "store(key, value, desc) expects a string key",
                    )));
                };
                let Some(value) = helper_arg(args, 1, "value") else {
                    return InternalCall::Value(Err(type_error(
                        "store(key, value, desc) requires two arguments",
                    )));
                };
                let desc = match helper_arg(args, 2, "desc") {
                    None => None,
                    Some(value) if value.type_name() == "NoneType" => None,
                    Some(value) => match value.as_str() {
                        Some(desc) => Some(desc.to_string()),
                        None => {
                            return InternalCall::Value(Err(type_error(
                                "store(key, value, desc) expects `desc` to be a string",
                            )));
                        }
                    },
                };
                let json = monty_to_json(value);
                match host.store_set(&key, json.clone(), desc.as_deref()) {
                    Ok(()) => InternalCall::Value(Ok(json_to_monty(&json))),
                    Err(error) => InternalCall::Value(Err(MontyException::new(
                        ExcType::RuntimeError,
                        Some(error.to_string()),
                    ))),
                }
            }
            LOAD_FUNCTION => {
                let Some(key) = helper_arg(args, 0, "key").and_then(|value| value.as_str().map(str::to_string)) else {
                    return InternalCall::Value(Err(type_error(
                        "load(key) expects a string key",
                    )));
                };
                let value = host
                    .store_get(&key)
                    .map(|value| json_to_monty(&value))
                    .unwrap_or_else(MontyObject::none);
                InternalCall::Value(Ok(value))
            }
            _ => InternalCall::NotHelper,
        }
    }
}

pub(super) fn helper_arg<'a>(
    args: &'a CallArgs,
    index: usize,
    name: &str,
) -> Option<ObjectRef<'a>> {
    args.kwarg(name).or_else(|| args.arg(index))
}

fn type_error(message: impl Into<String>) -> MontyException {
    MontyException::new(ExcType::TypeError, Some(message.into()))
}

fn first_line(description: &str, max_chars: usize) -> String {
    let line = description.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let mut out: String = line.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

/// Heuristic: scripts that use async constructs may issue concurrent nested
/// calls. String literals and comments are stripped first so a tool argument
/// such as `"await"` does not flip the script into async mode.
pub(super) fn looks_async(code: &str) -> bool {
    let stripped = strip_strings_and_comments(code);
    if stripped.contains("asyncio.") || stripped.contains("create_task") {
        return true;
    }
    stripped
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == "await")
}

fn strip_strings_and_comments(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '#' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            let triple = chars.get(index + 1) == Some(&ch) && chars.get(index + 2) == Some(&ch);
            let quote = ch;
            index += if triple { 3 } else { 1 };
            while index < chars.len() {
                let current = chars[index];
                if current == '\\' {
                    index += 2;
                    continue;
                }
                if current == quote
                    && (!triple
                        || (chars.get(index + 1) == Some(&quote)
                            && chars.get(index + 2) == Some(&quote)))
                {
                    index += if triple { 3 } else { 1 };
                    break;
                }
                index += 1;
            }
            out.push(' ');
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

pub(super) fn resource_limits_for(limits: &CodeLimits) -> ResourceLimits {
    ResourceLimits {
        max_feed_duration: Some(Duration::from_millis(limits.timeout_ms)),
        max_turn_duration: None,
        max_memory: limits.max_heap_bytes,
        gc_interval: None,
        max_recursion_depth: usize::try_from(limits.max_recursion)
            .unwrap_or(usize::MAX),
        max_suspensions: usize::try_from(limits.max_tool_calls)
            .unwrap_or(usize::MAX)
            .saturating_add(1),
        max_total_sleep: None,
    }
}

pub(super) fn resource_limits(request: &CodeRequest) -> ResourceLimits {
    resource_limits_for(&request.limits)
}

struct PendingCall {
    seq: u32,
    wire_name: String,
    args: Value,
}

impl CodeRuntime for MontyRuntime {
    fn execute(&mut self, request: &CodeRequest, host: &mut dyn HostCallBridge) -> CodeResult {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(request.limits.timeout_ms);
        let mut accum = RunAccum::default();

        let run = match MontyRun::new(
            request.code.clone(),
            "codemode.py",
            self.input_names(),
            CompileOptions::default(),
        ) {
            Ok(run) => run,
            Err(error) => {
                return failure_from_exception(error, accum, started, CodeErrorKind::Script);
            }
        };

        let mut progress = match run.start(
            self.input_values(),
            ResourceTracker::new(resource_limits(request)),
            PrintWriter::collect_string(&mut accum.output),
        ) {
            Ok(progress) => progress,
            Err(error) => {
                return failure_from_exception(error, accum, started, CodeErrorKind::Script);
            }
        };

        let async_mode = looks_async(&request.code);
        let mut seq: u32 = 0;
        let mut pending: HashMap<u32, PendingCall> = HashMap::new();

        loop {
            if host.cancelled() {
                return accum.finish(None, Some(CodeError::cancelled()), started);
            }
            if Instant::now() >= deadline {
                return accum.finish(
                    None,
                    Some(CodeError::timeout(request.limits.timeout_ms)),
                    started,
                );
            }

            match progress {
                RunProgress::Complete(value) => {
                    return accum.finish(Some(monty_to_json(value.as_ref())), None, started);
                }
                RunProgress::FunctionCall(call) => {
                    let name = call.function_name.clone();
                    match self.eval_internal(&name, &call.args, host, &mut accum) {
                        InternalCall::Exit(value) => {
                            let exit_value = monty_to_json(value.as_ref());
                            let _ = call.abort(
                                MontyException::new(
                                    ExcType::SystemExit,
                                    Some("exit".to_string()),
                                ),
                                PrintWriter::Disabled,
                            );
                            return accum.finish(Some(exit_value), None, started);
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
                                Err(error) => {
                                    return failure_from_exception(
                                        error,
                                        accum,
                                        started,
                                        CodeErrorKind::Script,
                                    );
                                }
                            }
                        }
                        InternalCall::NotHelper => {
                            let Some(tool) = self.tool_for_python_name(&name) else {
                                let error = MontyException::new(
                                    ExcType::NameError,
                                    Some(self.unknown_name_message(&name)),
                                );
                                let _ = call.abort(error, PrintWriter::Disabled);
                                return accum.finish(
                                    None,
                                    Some(CodeError::new(
                                        CodeErrorKind::Script,
                                        self.unknown_name_message(&name),
                                    )),
                                    started,
                                );
                            };
                            let wire_name = tool.wire_name.clone();
                            let parameters = tool.parameters.clone();
                            let keyword_aliases = tool.keyword_aliases.clone();

                            if seq == u32::MAX {
                                let _ = call.abort(
                                    MontyException::new(
                                        ExcType::RuntimeError,
                                        Some("tool call counter overflow".to_string()),
                                    ),
                                    PrintWriter::Disabled,
                                );
                                return accum.finish(
                                    None,
                                    Some(CodeError::new(
                                        CodeErrorKind::Limit,
                                        "tool call counter overflow",
                                    )),
                                    started,
                                );
                            }
                            seq += 1;
                            if seq > request.limits.max_tool_calls {
                                let limit = request.limits.max_tool_calls;
                                let message = format!("tool call limit of {limit} reached");
                                let _ = call.abort(
                                    MontyException::new(ExcType::RuntimeError, Some(message.clone())),
                                    PrintWriter::Disabled,
                                );
                                return accum.finish(
                                    None,
                                    Some(CodeError::new(CodeErrorKind::Limit, message)),
                                    started,
                                );
                            }

                            let args = call_args_to_json(&call.args, &parameters, &keyword_aliases);
                            if call.allow_eager_await {
                                let call_started = Instant::now();
                                let response = host.call(&wire_name, args.clone());
                                let duration_ms = elapsed_ms(call_started);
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
                                                return failure_from_exception(
                                                    error,
                                                    accum,
                                                    started,
                                                    CodeErrorKind::Script,
                                                );
                                            }
                                        }
                                    }
                                    Err(HostCallError::Cancelled) => {
                                        let _ = call.abort(
                                            MontyException::new(
                                                ExcType::KeyboardInterrupt,
                                                Some("tool call cancelled".to_string()),
                                            ),
                                            PrintWriter::Disabled,
                                        );
                                        return accum.finish(
                                            None,
                                            Some(CodeError::cancelled()),
                                            started,
                                        );
                                    }
                                    Err(error) => {
                                        let message = self.error_message(&error);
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
                                            Err(self.host_exception(&error)),
                                            PrintWriter::collect_string(&mut accum.output),
                                        ) {
                                            Ok(next) => progress = next,
                                            Err(error) => {
                                                return failure_from_exception(
                                                    error,
                                                    accum,
                                                    started,
                                                    CodeErrorKind::Script,
                                                );
                                            }
                                        }
                                    }
                                }
                            } else if async_mode {
                                pending.insert(
                                    call.call_id,
                                    PendingCall {
                                        seq,
                                        wire_name,
                                        args,
                                    },
                                );
                                match call.resume_pending(PrintWriter::collect_string(
                                    &mut accum.output,
                                )) {
                                    Ok(next) => progress = next,
                                    Err(error) => {
                                        return failure_from_exception(
                                            error,
                                            accum,
                                            started,
                                            CodeErrorKind::Script,
                                        );
                                    }
                                }
                            } else {
                                let call_started = Instant::now();
                                let response = host.call(&wire_name, args.clone());
                                let duration_ms = elapsed_ms(call_started);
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
                                                return failure_from_exception(
                                                    error,
                                                    accum,
                                                    started,
                                                    CodeErrorKind::Script,
                                                );
                                            }
                                        }
                                    }
                                    Err(HostCallError::Cancelled) => {
                                        let _ = call.abort(
                                            MontyException::new(
                                                ExcType::KeyboardInterrupt,
                                                Some("tool call cancelled".to_string()),
                                            ),
                                            PrintWriter::Disabled,
                                        );
                                        return accum.finish(
                                            None,
                                            Some(CodeError::cancelled()),
                                            started,
                                        );
                                    }
                                    Err(error) => {
                                        let message = self.error_message(&error);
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
                                            ExtFunctionResult::Error(self.host_exception(&error)),
                                            PrintWriter::collect_string(&mut accum.output),
                                        ) {
                                            Ok(next) => progress = next,
                                            Err(error) => {
                                                return failure_from_exception(
                                                    error,
                                                    accum,
                                                    started,
                                                    CodeErrorKind::Script,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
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
                        PrintWriter::collect_string(&mut accum.output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => {
                            return failure_from_exception(
                                error,
                                accum,
                                started,
                                CodeErrorKind::Script,
                            );
                        }
                    }
                }
                RunProgress::NameLookup(lookup) => {
                    let message = self.unknown_name_message(&lookup.name);
                    match lookup.resume(
                        NameLookupResult::Error(MontyException::new(
                            ExcType::NameError,
                            Some(message),
                        )),
                        PrintWriter::collect_string(&mut accum.output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => {
                            return failure_from_exception(
                                error,
                                accum,
                                started,
                                CodeErrorKind::Script,
                            );
                        }
                    }
                }
                RunProgress::ResolveFutures(futures) => {
                    let ids = futures.pending_call_ids().to_vec();
                    let mut entries: Vec<(u32, PendingCall)> = Vec::with_capacity(ids.len());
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
                        let message = "async runtime requested an unknown pending call".to_string();
                        let _ = futures.abort(
                            MontyException::new(ExcType::RuntimeError, Some(message.clone())),
                            PrintWriter::Disabled,
                        );
                        return accum.finish(
                            None,
                            Some(CodeError::new(CodeErrorKind::Runtime, message)),
                            started,
                        );
                    }
                    let calls: Vec<(String, Value)> = entries
                        .iter()
                        .map(|(_, pending)| (pending.wire_name.clone(), pending.args.clone()))
                        .collect();
                    let batch_started = Instant::now();
                    let responses = host.call_batch(calls);
                    let batch_duration_ms = elapsed_ms(batch_started);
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
                                let message = self.error_message(&error);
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
                                    ExtFunctionResult::Error(self.host_exception(&error)),
                                ));
                            }
                        }
                    }
                    if cancelled_mid {
                        let _ = futures.abort(
                            MontyException::new(
                                ExcType::KeyboardInterrupt,
                                Some("tool call cancelled".to_string()),
                            ),
                            PrintWriter::Disabled,
                        );
                        return accum.finish(None, Some(CodeError::cancelled()), started);
                    }
                    match futures.resume(
                        results,
                        PrintWriter::collect_string(&mut accum.output),
                    ) {
                        Ok(next) => progress = next,
                        Err(error) => {
                            return failure_from_exception(
                                error,
                                accum,
                                started,
                                CodeErrorKind::Script,
                            );
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn trace(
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

pub(super) fn json_bytes(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

pub(super) fn code_error_from_exception(
    error: &MontyException,
    fallback: CodeErrorKind,
) -> CodeError {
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
    code_error
}

pub(super) fn failure_from_exception(
    error: MontyException,
    accum: RunAccum,
    started: Instant,
    fallback: CodeErrorKind,
) -> CodeResult {
    let code_error = code_error_from_exception(&error, fallback);
    accum.finish(None, Some(code_error), started)
}

pub(super) fn host_error_to_exception(error: &HostCallError) -> MontyException {
    let message = error.to_string();
    let exc_type = match error {
        HostCallError::Cancelled => ExcType::KeyboardInterrupt,
        HostCallError::UnknownTool { .. } => ExcType::NameError,
        HostCallError::LimitExceeded { .. } => ExcType::RuntimeError,
        HostCallError::Rejected { .. } => ExcType::RuntimeError,
    };
    MontyException::new(exc_type, Some(message))
}

pub(super) fn call_args_to_json(
    args: &CallArgs,
    parameter_names: &[String],
    keyword_aliases: &[(String, String)],
) -> Value {
    let mut map = serde_json::Map::new();
    for (index, value) in args.args().enumerate() {
        let name = parameter_names
            .get(index)
            .map(String::as_str)
            .unwrap_or("__positional");
        map.insert(name.to_string(), monty_to_json(value));
    }
    for (key, value) in args.kwargs() {
        let raw_key = key
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| key.py_repr());
        let wire_key = keyword_aliases
            .iter()
            .find(|(python_name, _)| python_name == &raw_key)
            .map(|(_, wire_name)| wire_name.clone())
            .unwrap_or(raw_key);
        map.insert(wire_key, monty_to_json(value));
    }
    Value::Object(map)
}

pub(super) fn json_to_monty(value: &Value) -> MontyObject {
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

pub(super) fn monty_to_json(value: ObjectRef<'_>) -> Value {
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
        .with_help(
            "# codemode catalog v2 (digest: d)\nread_file(target_file: str) - Read a file.\n",
            json!([{"name": "read_file"}]),
        );
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("return [help(), ALL_TOOLS[0]['name']]"),
            &mut bridge,
        );

        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            result.value,
            Some(json!([
                "# codemode catalog v2 (digest: d)\nread_file(target_file: str) - Read a file.\n",
                "read_file"
            ]))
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
    fn text_image_and_exit_helpers_work() {
        let mut runtime = MontyRuntime::new(vec![]).with_help("help", json!([]));
        let mut bridge = RecordingBridge::default();
        let text_result = run_request(
            &mut runtime,
            &request("text('hello')\nreturn 7"),
            &mut bridge,
        );
        assert!(text_result.error.is_none(), "{text_result:?}");
        assert_eq!(text_result.value, Some(json!(7)));
        assert!(text_result.output.contains("hello"));

        let uri = "data:image/png;base64,AAAA";
        let image_result = run_request(
            &mut runtime,
            &request(&format!("image('{uri}')\nreturn 1")),
            &mut bridge,
        );
        assert!(image_result.error.is_none(), "{image_result:?}");
        assert_eq!(image_result.images, vec![uri.to_string()]);

        let exit_result = run_request(
            &mut runtime,
            &request("exit({'done': True})"),
            &mut bridge,
        );
        assert!(exit_result.error.is_none(), "{exit_result:?}");
        assert_eq!(exit_result.value, Some(json!({"done": true})));
    }

    #[test]
    fn search_and_help_topics_filter_tools() {
        let mut tool = MontyTool::new("read_file", "read_file", ["target_file".to_string()]);
        tool.description = "Read a file from the workspace.".to_string();
        tool.read_only = true;
        let mut runtime = MontyRuntime::new(vec![tool]).with_help(
            "# codemode catalog v2 (digest: d)\nread_file(target_file: str) - Read a file from the workspace.\n",
            json!([]),
        );
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("return [len(search('read')), len(search('nope')), help('read')]"),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            result.value,
            Some(json!([
                1,
                0,
                "# codemode catalog v2 (digest: d)\nread_file(target_file: Any) -> Any - Read a file from the workspace.\n"
            ]))
        );
    }

    #[test]
    fn search_prefers_exact_names_over_description_hits() {
        let mut read = MontyTool::new("read_file", "read_file", ["target_file".to_string()]);
        read.description = "Read a file from the workspace.".to_string();
        let mut grep = MontyTool::new("grep", "grep", ["pattern".to_string()]);
        grep.description = "Search file contents; read metadata for context.".to_string();
        let mut runtime = MontyRuntime::new(vec![grep, read]).with_help("help", json!([]));
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("return [search('read')[0]['name'], search('read_file')[0]['name'], search('zzzz')]"),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            result.value,
            Some(json!(["read_file", "read_file", []])),
        );
    }

    #[test]
    fn catalog_tools_expose_aliases_detailed_help_and_search_metadata() {
        let tool = CatalogTool::new(
            "grep",
            "Search file contents.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Regular expression pattern."
                    },
                    "-i": {
                        "type": "boolean",
                        "description": "Case insensitive search."
                    }
                },
                "required": ["pattern"]
            }),
            true,
        );
        let mut runtime =
            MontyRuntime::new(vec![MontyTool::from_catalog(&tool)]).with_help("help", json!([]));
        let mut bridge = RecordingBridge::new(vec![
            Ok(json!({"ok": 1})),
            Ok(json!({"ok": 2})),
        ]);
        let result = run_request(
            &mut runtime,
            &request(
                "a = grep(pattern='x', _i=True)\nb = grep(pattern='y', **{'-i': False})\nreturn [a, b]",
            ),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            bridge.calls().first().map(|call| &call.args),
            Some(&json!({"pattern": "x", "-i": true}))
        );
        assert_eq!(
            bridge.calls().get(1).map(|call| &call.args),
            Some(&json!({"pattern": "y", "-i": false}))
        );

        let mut bridge = RecordingBridge::default();
        let docs = run_request(
            &mut runtime,
            &request("return [help('grep'), search('case insensitive')]"),
            &mut bridge,
        );
        assert!(docs.error.is_none(), "{docs:?}");
        let value = docs.value.expect("value");
        let help = value
            .get(0)
            .and_then(Value::as_str)
            .expect("help string");
        assert!(help.contains("Parameters:"), "{help}");
        assert!(help.contains("[wire name: \"-i\"]"), "{help}");
        assert!(help.contains("Case insensitive search."), "{help}");
        let search = value.get(1).and_then(Value::as_array).expect("search list");
        assert_eq!(search.len(), 1);
        let first = search.first().expect("first hit");
        assert_eq!(first.get("callable"), Some(&json!(true)));
        assert!(first
            .get("signature")
            .and_then(Value::as_str)
            .is_some_and(|signature| signature.contains("_i: bool | None = None")));
    }

    #[test]
    fn search_and_help_surface_direct_only_tools_as_not_callable() {
        let mut runtime = MontyRuntime::new(vec![]).with_help(
            "# codemode catalog v3 (digest: d)\n",
            json!([]),
        );
        runtime = runtime.with_direct_only(["monitor".to_string()]);
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("return [search('monitor'), help('monitor')]"),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        let value = result.value.expect("value");
        let search = value.get(0).and_then(Value::as_array).expect("search list");
        assert_eq!(search.len(), 1);
        assert_eq!(
            search.first().and_then(|hit| hit.get("callable")),
            Some(&json!(false))
        );
        let help = value.get(1).and_then(Value::as_str).expect("help string");
        assert!(help.contains("direct tool"), "{help}");
    }

    #[test]
    fn store_and_load_use_the_host_store() {
        let mut runtime = MontyRuntime::new(vec![]).with_help("help", json!([]));
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("store('k', {'n': 2})\nreturn load('k')"),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.value, Some(json!({"n": 2})));
        assert_eq!(bridge.store_get("k"), Some(json!({"n": 2})));
    }

    #[test]
    fn store_accepts_an_optional_description_and_keeps_it_on_rewrite() {
        let mut runtime = MontyRuntime::new(vec![]).with_help("help", json!([]));
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request(
                "store('k', {'n': 2}, 'cached rows')\nstore('k', {'n': 3}, None)\nreturn load('k')",
            ),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.value, Some(json!({"n": 3})));
        assert_eq!(bridge.store_desc("k"), Some("cached rows"));
    }

    #[test]
    fn store_rejects_a_non_string_description() {
        let mut runtime = MontyRuntime::new(vec![]).with_help("help", json!([]));
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("store('k', 1, 2)"),
            &mut bridge,
        );
        let error = result.error.expect("error");
        assert!(
            error.message.contains("expects `desc` to be a string"),
            "{error:?}"
        );
    }

    #[test]
    fn unknown_name_suggests_tools_and_direct_only_hints() {
        let mut runtime = MontyRuntime::new(vec![MontyTool::new(
            "read_file",
            "read_file",
            ["target_file".to_string()],
        )])
        .with_help("help", json!([]))
        .with_direct_only(["run_terminal_cmd".to_string()]);
        let mut bridge = RecordingBridge::default();
        let result = run_request(
            &mut runtime,
            &request("return readfile(target_file='x')"),
            &mut bridge,
        );
        let error = result.error.expect("error");
        assert!(error.message.contains("read_file"), "{error:?}");

        let direct = run_request(
            &mut runtime,
            &request("return run_terminal_cmd(command='ls')"),
            &mut bridge,
        );
        let error = direct.error.expect("error");
        assert!(error.message.contains("direct tool"), "{error:?}");
    }

    #[test]
    fn async_scripts_batch_pending_calls() {
        let mut runtime = MontyRuntime::new(vec![MontyTool::new(
            "read_file",
            "read_file",
            ["target_file".to_string()],
        )])
        .with_help("help", json!([]));
        let mut bridge = RecordingBridge::new(vec![
            Ok(json!({"text": "a"})),
            Ok(json!({"text": "b"})),
        ]);
        let result = run_request(
            &mut runtime,
            &request(
                "import asyncio\nreturn await asyncio.gather(read_file(target_file='a'), read_file(target_file='b'))",
            ),
            &mut bridge,
        );
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(
            result.value,
            Some(json!([{"text": "a"}, {"text": "b"}]))
        );
        assert_eq!(result.tool_calls.len(), 2);
        assert_eq!(bridge.calls().len(), 2);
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
    fn async_detection_ignores_strings_and_comments() {
        assert!(!looks_async("return read_file(target_file='await')"));
        assert!(!looks_async("# await\nreturn read_file(target_file='x')"));
        assert!(looks_async("import asyncio\nreturn await asyncio.gather(read_file(target_file='a'))"));
        assert!(looks_async("value = await read_file(target_file='a')"));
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
