//! Code Mode session service (M3).
//!
//! Declared as a child of `acp_session` so the service and nested dispatch can
//! reuse the session's private gate and dispatch helpers. Everything here is
//! behind the `codemode-monty` feature (Rust 1.98).

pub(super) mod catalog;
pub(super) mod nested;
pub(super) mod service;

pub(crate) use service::CodeModeStoreIndex;
pub(super) use service::spawn;
