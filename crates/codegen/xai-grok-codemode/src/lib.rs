//! Runtime-agnostic building blocks for Code Mode.
//!
//! This crate owns the request/result ABI, the tool catalog and its
//! deterministic Python declaration rendering, and the synchronous host-call
//! bridge a runtime adapter drives. It deliberately depends on no interpreter:
//! Monty, psychoscript, or a test double can implement [`runtime::CodeRuntime`].

#![deny(clippy::indexing_slicing)]

pub mod catalog;
pub mod declarations;
pub mod names;
pub mod result;
pub mod runtime;
pub mod store;
pub mod types;

pub use catalog::{Catalog, CatalogError, CatalogTool};
pub use declarations::{
    ParamBinding, RENDERER_VERSION, SearchDoc, bm25_search, raw_kwarg_names,
    render_catalog_prompt, render_help, render_python_all_tools, render_python_stubs,
    render_tool_help, search_score, tool_param_bindings, tool_param_search_text, tool_signature,
};
pub use names::{
    ALL_TOOLS_CONSTANT, HELP_FUNCTION, RESERVED_NAMES, format_unknown_name_message, is_helper,
    python_identifier, suggest_names,
};
pub use result::{
    ReturnSpill, ReturnTruncationReport, render_result_text, render_result_text_with_spill,
    truncate_utf8,
};
pub use runtime::mock::{MockCall, MockRuntime, MockScenario, RecordedCall, RecordingBridge};
pub use store::{
    STORED_DESC_CHARS, StoreIndexEntry, StoreValueType, format_stored_values_block,
    normalize_stored_desc,
};
#[cfg(feature = "codemode-monty")]
pub use runtime::monty::{MontyRuntime, MontyTool};
#[cfg(feature = "codemode-monty")]
pub use runtime::repl::{ReplOutcome, ReplSession};
pub use runtime::{CodeRuntime, HostCallBridge, run_request};
pub use types::{
    CallStatus, CodeError, CodeErrorKind, CodeLanguage, CodeLimits, CodeRequest, CodeRequestError,
    CodeResult, DEFAULT_MAX_CODE_BYTES, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_PARALLEL,
    DEFAULT_MAX_RECURSION, DEFAULT_MAX_TOOL_CALLS, DEFAULT_TIMEOUT_MS, HostCallError,
    MAX_RESULT_IMAGES, ToolCallTrace,
};
