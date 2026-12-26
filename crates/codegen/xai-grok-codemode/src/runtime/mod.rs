//! The synchronous interpreter/host boundary.

pub mod mock;

#[cfg(feature = "codemode-monty")]
pub mod monty;

#[cfg(feature = "codemode-monty")]
pub mod repl;

use std::time::Instant;

use crate::result::truncate_utf8;
use crate::types::{CodeError, CodeErrorKind, CodeRequest, CodeResult, HostCallError};

/// Host services the interpreter calls while a script runs.
///
/// `call` blocks the interpreter thread until the session service returns a
/// nested tool result. `emit` forwards script output for live logging; the
/// runtime still fills [`CodeResult::output`] with the final buffered text.
pub trait HostCallBridge {
    fn call(
        &mut self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, HostCallError>;

    fn emit(&mut self, text: &str);

    /// Execute several nested calls for an async script. The default keeps the
    /// synchronous semantics; the session service overrides this to run calls
    /// concurrently up to the request's `max_parallel`.
    fn call_batch(
        &mut self,
        calls: Vec<(String, serde_json::Value)>,
    ) -> Vec<Result<serde_json::Value, HostCallError>> {
        calls
            .into_iter()
            .map(|(name, args)| self.call(&name, args))
            .collect()
    }

    /// Persistent session store read (`load(key)`).
    fn store_get(&mut self, _key: &str) -> Option<serde_json::Value> {
        None
    }

    /// Persistent session store write (`store(key, value, desc)`).
    fn store_set(
        &mut self,
        _key: &str,
        _value: serde_json::Value,
        _desc: Option<&str>,
    ) -> Result<(), HostCallError> {
        Err(HostCallError::rejected(
            "the persistent Code Mode store is not available in this runtime",
        ))
    }

    /// Polled by the interpreter where it can yield. A cancelled run should
    /// stop calling tools and return a cancelled result.
    fn cancelled(&self) -> bool;
}

/// A synchronous script runtime. Implementations run on a dedicated OS
/// thread (or in a worker process), never on the session's `LocalSet`.
pub trait CodeRuntime: Send {
    fn execute(&mut self, request: &CodeRequest, host: &mut dyn HostCallBridge) -> CodeResult;
}

/// Validate, execute, then enforce the host-side output cap and the
/// cancellation invariant. Runtime adapters may do all three themselves; this
/// function is the shared safety net.
pub fn run_request(
    runtime: &mut dyn CodeRuntime,
    request: &CodeRequest,
    host: &mut dyn HostCallBridge,
) -> CodeResult {
    if let Err(error) = request.validate() {
        return CodeResult {
            error: Some(CodeError::new(CodeErrorKind::Host, error.to_string())),
            ..CodeResult::default()
        };
    }

    let started = Instant::now();
    let mut result = runtime.execute(request, host);

    if result.duration_ms == 0 {
        result.duration_ms = elapsed_ms(started);
    }
    if result.output.len() > request.limits.max_output_bytes {
        let (output, _) = truncate_utf8(&result.output, request.limits.max_output_bytes);
        result.output = output;
        result.logs_truncated = true;
    }
    if host.cancelled() && result.error.is_none() {
        result.error = Some(CodeError::cancelled());
    }
    result
}

pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
