//! Tick scheduling, run finalization, detached supervisor/exec plumbing,
//! gate evaluation, session inbox/lease and error classification.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command as TokioCommand;
use xai_grok_tools::implementations::grok_build::scheduler::gate::{
    GateAction, GateResult, apply_gate_result, gated_fire_prompt, run_gate,
};
use xai_grok_tools::implementations::grok_build::scheduler::types::GateStatus;

use super::cron::{
    active_hours_contains, count_due_occurrences, next_after_with_active, parse_rfc3339_ms,
};
use super::db::{
    active_runner_count, another_running_run, claim_new_run, gate_state_get, gate_state_put,
    get_job_state, get_run, heartbeat_run, insert_job_state, list_inflight_runs, list_runs_for_job,
    mark_queued_missed, mark_run_running, mark_run_terminal, promote_due_retries,
    record_terminal_run, retention_cleanup, set_consecutive_failures, set_job_last_run,
    set_job_lifecycle, set_job_next_run, set_job_target_session, set_retry_wait,
    set_run_queued_tui, set_run_session_id, NewClaimedRun, NewTerminalRun, RunRow,
};
use super::job::{
    append_audit, current_owner_id, generate_token, load_job, load_or_create_key, now_ms,
    now_rfc3339, prompt_sha256, write_last_tick, ActiveHours, Delivery, Job, LastTick,
    MisfirePolicy, ScheduleSpec,
};
use super::{ensure_dirs, max_concurrent_runs, SchedulePaths};

pub fn current_exe_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    Ok(dunce::canonicalize(&exe).unwrap_or(exe))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InboxMessage {
    pub job_id: String,
    pub run_key: String,
    pub scheduled_at_ms: i64,
    pub created_at_ms: i64,
    pub prompt_sha256: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TickSummary {
    pub skipped_lock: bool,
    pub due_count: usize,
    pub claimed_count: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ExecContext {
    pub job: Job,
    pub run: RunRow,
}

#[derive(Debug, Clone)]
pub enum GateExecDecision {
    Prompt(String),
    Skip { reason: String },
    Failed { error_class: String, error: String },
}

#[derive(Debug, Clone)]
pub enum RunOutcome {
    Succeeded { session_id: Option<String> },
    Skipped { reason: String },
    Missed { reason: String },
    Failed {
        error_class: String,
        error: String,
        exit_code: Option<i64>,
    },
}

pub struct SessionLease {
    _file: fs::File,
}

fn format_ms(ms: i64) -> String {
    super::cron::format_ms_rfc3339(ms)
}

pub fn sanitize_component(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "_".to_string()
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------------------
// Session registry, lease, inbox
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if raw <= 0 {
        return false;
    }
    let ret = unsafe { libc::kill(raw, 0) };
    ret == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => {
            let _ = unsafe { CloseHandle(handle) };
            true
        }
        Err(_) => false,
    }
}

#[cfg(not(any(unix, windows)))]
fn pid_alive(_pid: u32) -> bool {
    true
}

/// Whether a session is registered as open by a live TUI process.
pub fn session_is_active(paths: &SchedulePaths, session_id: &str) -> bool {
    let Ok(bytes) = fs::read(paths.active_sessions_path()) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let Some(entries) = value.as_array() else {
        return false;
    };
    for entry in entries {
        let sid = entry.get("session_id").and_then(|v| v.as_str());
        let pid = entry.get("pid").and_then(|v| v.as_u64());
        if sid == Some(session_id) {
            if let Some(pid) = pid {
                if pid <= u32::MAX as u64 && pid_alive(pid as u32) {
                    return true;
                }
            }
        }
    }
    false
}

fn session_dir_exists(dir: &Path, session_id: &str, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        if entry.file_name().to_str() == Some(session_id) {
            return true;
        }
        if session_dir_exists(&entry.path(), session_id, depth + 1) {
            return true;
        }
    }
    false
}

/// Whether the session directory exists under `~/.grok/sessions`.
pub fn session_exists(paths: &SchedulePaths, session_id: &str) -> bool {
    if session_id.is_empty() || session_id.contains(['/', '\\']) {
        return false;
    }
    session_dir_exists(&paths.sessions_dir(), session_id, 0)
}

/// Try to acquire the exclusive session writer lease (non-blocking).
pub fn acquire_session_lease(
    paths: &SchedulePaths,
    session_id: &str,
) -> Result<Option<SessionLease>> {
    ensure_dirs(paths)?;
    let name = format!("{}.lock", sanitize_component(session_id));
    let path = paths.leases_dir().join(name);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open lease {}", path.display()))?;
    let _ = crate::util::secure_file::ensure_owner_only_permissions(&path);
    match file.try_lock() {
        Ok(()) => Ok(Some(SessionLease { _file: file })),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("lock lease {}", path.display()))
        }
    }
}

fn inbox_path(paths: &SchedulePaths, session_id: &str, job_id: &str, scheduled_at_ms: i64) -> PathBuf {
    paths
        .inbox_dir()
        .join(sanitize_component(session_id))
        .join(format!(
            "{}__{}.json",
            sanitize_component(job_id),
            scheduled_at_ms
        ))
}

pub fn write_inbox_message(
    paths: &SchedulePaths,
    session_id: &str,
    message: &InboxMessage,
) -> Result<PathBuf> {
    let session_dir = paths
        .inbox_dir()
        .join(sanitize_component(session_id));
    xai_grok_config::create_dir_all_owner_only(&session_dir)?;
    let path = inbox_path(paths, session_id, &message.job_id, message.scheduled_at_ms);
    let bytes = serde_json::to_vec_pretty(message)?;
    crate::util::secure_file::write_secure_file(&path, &bytes)?;
    Ok(path)
}

pub fn inbox_files(paths: &SchedulePaths) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(paths.inbox_dir()) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(inner) = fs::read_dir(&path) else {
            continue;
        };
        for file in inner.flatten() {
            let file_path = file.path();
            if file_path.extension().and_then(|e| e.to_str()) == Some("json") {
                out.push(file_path);
            }
        }
    }
    out.sort();
    out
}

pub fn list_inbox(paths: &SchedulePaths) -> Vec<(PathBuf, Option<InboxMessage>)> {
    let mut out = Vec::new();
    for path in inbox_files(paths) {
        let msg = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<InboxMessage>(&bytes).ok());
        out.push((path, msg));
    }
    out
}

pub fn remove_inbox_for_job(paths: &SchedulePaths, job_id: &str) -> Result<()> {
    let prefix = format!("{}__", sanitize_component(job_id));
    for path in inbox_files(paths) {
        let matches = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with(&prefix));
        if matches {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

pub fn scan_expired_inbox(
    paths: &SchedulePaths,
    conn: &rusqlite::Connection,
    jobs: &HashMap<String, Job>,
    now: i64,
) -> Result<usize> {
    let mut expired = 0usize;
    for (path, maybe_msg) in list_inbox(paths) {
        let Some(msg) = maybe_msg else {
            continue;
        };
        let Some(job) = jobs.get(&msg.job_id) else {
            continue;
        };
        let max_lateness_ms = job.misfire.max_lateness_seconds.saturating_mul(1000) as i64;
        if now.saturating_sub(msg.scheduled_at_ms) <= max_lateness_ms {
            continue;
        }
        if mark_queued_missed(conn, &msg.run_key, "inbox_expired", now)? {
            let _ = append_audit(
                paths,
                "schedule.run.missed",
                json!({
                    "job_id": msg.job_id,
                    "run_key": msg.run_key,
                    "reason": "inbox_expired",
                }),
            );
            let _ = fs::remove_file(&path);
            expired += 1;
        }
    }
    Ok(expired)
}

pub fn mark_queued_expired(
    paths: &SchedulePaths,
    run_key: &str,
    reason: &str,
    now: i64,
) -> Result<bool> {
    let conn = super::db::open_db(paths)?;
    mark_queued_missed(&conn, run_key, reason, now)
}

fn remove_expired_inbox_file(paths: &SchedulePaths, run_key: &str) {
    for (path, maybe_msg) in list_inbox(paths) {
        if maybe_msg.is_some_and(|msg| msg.run_key == run_key) {
            let _ = fs::remove_file(&path);
        }
    }
}

// ---------------------------------------------------------------------------
// Error classification & retry budget
// ---------------------------------------------------------------------------

/// Classify a process exit code (Windows NTSTATUS values included).
pub fn classify_exit_code(code: Option<i32>) -> &'static str {
    let Some(code) = code else {
        return "agent_failed";
    };
    let unsigned = code as u32;
    match unsigned {
        0 => "runner_lost",
        2 | 3 => "binary_missing",
        5 => "access_denied",
        225 => "security_blocked",
        0xC0000135 | 0xC0000142 => "loader_blocked",
        _ => "agent_failed",
    }
}

/// Classify an error message (best-effort) into the run error taxonomy.
pub fn classify_error_text(text: &str, exit_code: Option<i32>) -> String {
    if let Some(code) = exit_code {
        let class = classify_exit_code(Some(code));
        if class != "agent_failed" && class != "runner_lost" {
            return class.to_string();
        }
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("signature") && (lower.contains("invalid") || lower.contains("verification")) {
        return "signature_invalid".to_string();
    }
    if lower.contains("skill_changed")
        || (lower.contains("skill") && lower.contains("sha256"))
    {
        return "skill_changed".to_string();
    }
    if lower.contains("session_missing")
        || lower.contains("session does not exist")
        || lower.contains("session not found")
        || lower.contains("session is archived")
        || lower.contains("session_id not found")
    {
        return "session_missing".to_string();
    }
    if lower.contains("model_unavailable")
        || (lower.contains("model")
            && (lower.contains("not found")
                || lower.contains("unavailable")
                || lower.contains("unknown model")
                || lower.contains("not available")))
    {
        return "model_unavailable".to_string();
    }
    if lower.contains("permission denied")
        || lower.contains("permissiondenied")
        || lower.contains("permission_denied")
        || lower.contains("access is denied")
        || lower.contains("access denied")
        || lower.contains("access_denied")
    {
        return "access_denied".to_string();
    }
    if lower.contains("virus") || lower.contains("security_blocked") {
        return "security_blocked".to_string();
    }
    if lower.contains("0xc0000135")
        || lower.contains("0xc0000142")
        || lower.contains("loader_blocked")
    {
        return "loader_blocked".to_string();
    }
    if lower.contains("binary_missing")
        || lower.contains("no such file or directory")
        || lower.contains("cannot find the file")
    {
        return "binary_missing".to_string();
    }
    "agent_failed".to_string()
}

fn classify_spawn_error(error: &anyhow::Error) -> String {
    if let Some(io) = error.downcast_ref::<std::io::Error>() {
        if io.kind() == std::io::ErrorKind::PermissionDenied {
            return "access_denied".to_string();
        }
        if io.kind() == std::io::ErrorKind::NotFound {
            return "binary_missing".to_string();
        }
    }
    let text = error.to_string().to_ascii_lowercase();
    if text.contains("permission") || text.contains("access") {
        "access_denied".to_string()
    } else if text.contains("not found") || text.contains("no such file") {
        "binary_missing".to_string()
    } else {
        "runner_lost".to_string()
    }
}

/// Delay before the next attempt, or `None` when the class must not retry.
pub fn budget_retry(error_class: &str, attempt: i64, max_attempts: u32) -> Option<i64> {
    let max = i64::from(max_attempts);
    match error_class {
        "agent_failed" | "runner_lost" => {
            if attempt < max {
                Some(if attempt <= 1 { 60_000 } else { 300_000 })
            } else {
                None
            }
        }
        "access_denied" | "security_blocked" | "loader_blocked" => {
            if attempt == 1 && max_attempts > 1 {
                Some(60_000)
            } else {
                None
            }
        }
        "session_busy" => {
            if attempt < 3 && attempt < max {
                Some(60_000)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn is_immediate_pause_class(error_class: &str) -> bool {
    matches!(
        error_class,
        "skill_changed"
            | "binary_missing"
            | "session_missing"
            | "model_unavailable"
            | "security_blocked"
            | "loader_blocked"
            | "access_denied"
            | "signature_invalid"
    )
}

// ---------------------------------------------------------------------------
// Run finalization
// ---------------------------------------------------------------------------

/// Record a terminal/retry outcome for a run and update job_state accordingly.
pub fn finalize_run(
    paths: &SchedulePaths,
    job: &Job,
    run: &RunRow,
    outcome: RunOutcome,
    now: i64,
) -> Result<()> {
    let conn = super::db::open_db(paths)?;
    let token = match run.claim_token.as_deref() {
        Some(token) if !token.is_empty() => token.to_string(),
        _ => bail!("run {} has no claim token", run.run_key),
    };
    let duration_ms = now
        .saturating_sub(run.started_at.unwrap_or(run.claimed_at))
        .max(0) as u64;

    match outcome {
        RunOutcome::Succeeded { session_id } => {
            let changed = mark_run_terminal(
                &conn,
                &run.run_key,
                &token,
                "succeeded",
                None,
                None,
                Some(0),
                session_id.as_deref(),
                now,
            )?;
            if !changed {
                return Ok(());
            }
            if let Some(state) = get_job_state(&conn, &job.id)? {
                let _ = set_consecutive_failures(&conn, &job.id, 0, now);
                let _ = set_job_last_run(&conn, &job.id, Some(now), now);
                if let (Some(created), true) = (
                    session_id.as_deref(),
                    matches!(&job.delivery, Delivery::NewOnce | Delivery::NewEach { .. }),
                ) {
                    let _ = set_job_target_session(&conn, &job.id, Some(created), now);
                }
                if job.schedule.is_once() && state.lifecycle != "completed" {
                    let _ = set_job_lifecycle(&conn, &job.id, "completed", None, now);
                }
            }
            let _ = append_audit(
                paths,
                "schedule.run.succeeded",
                json!({
                    "job_id": job.id,
                    "run_key": run.run_key,
                    "duration_ms": duration_ms,
                    "session_id": session_id,
                }),
            );
            Ok(())
        }
        RunOutcome::Skipped { reason } => {
            let changed = mark_run_terminal(
                &conn,
                &run.run_key,
                &token,
                "skipped",
                Some(&reason),
                Some(&reason),
                None,
                None,
                now,
            )?;
            if !changed {
                return Ok(());
            }
            if let Some(state) = get_job_state(&conn, &job.id)? {
                let _ = set_job_last_run(&conn, &job.id, Some(now), now);
                if job.schedule.is_once() && state.lifecycle != "completed" {
                    let _ = set_job_lifecycle(&conn, &job.id, "completed", None, now);
                }
            }
            let _ = append_audit(
                paths,
                "schedule.run.skipped",
                json!({
                    "job_id": job.id,
                    "run_key": run.run_key,
                    "reason": reason,
                }),
            );
            Ok(())
        }
        RunOutcome::Missed { reason } => {
            let changed = mark_run_terminal(
                &conn,
                &run.run_key,
                &token,
                "missed",
                Some(&reason),
                Some(&reason),
                None,
                None,
                now,
            )?;
            if !changed {
                return Ok(());
            }
            if let Some(state) = get_job_state(&conn, &job.id)? {
                let _ = set_job_last_run(&conn, &job.id, Some(now), now);
                if job.schedule.is_once() && state.lifecycle != "completed" {
                    let _ = set_job_lifecycle(&conn, &job.id, "completed", None, now);
                }
            }
            let _ = append_audit(
                paths,
                "schedule.run.missed",
                json!({
                    "job_id": job.id,
                    "run_key": run.run_key,
                    "coalesced_count": run.coalesced_count,
                    "reason": reason,
                }),
            );
            Ok(())
        }
        RunOutcome::Failed {
            error_class,
            error,
            exit_code,
        } => {
            let gate_failure = matches!(
                error_class.as_str(),
                "gate_failed" | "gate_timeout" | "gate_blocked"
            );
            if gate_failure {
                let changed = mark_run_terminal(
                    &conn,
                    &run.run_key,
                    &token,
                    "failed",
                    Some(&error_class),
                    Some(&error),
                    exit_code,
                    None,
                    now,
                )?;
                if changed {
                    if get_job_state(&conn, &job.id)?.is_some() {
                        let _ = set_job_last_run(&conn, &job.id, Some(now), now);
                    }
                    let _ = append_audit(
                        paths,
                        "schedule.run.failed",
                        json!({
                            "job_id": job.id,
                            "run_key": run.run_key,
                            "duration_ms": duration_ms,
                            "error_class": error_class,
                            "exit_code": exit_code,
                        }),
                    );
                }
                return Ok(());
            }

            if error_class == "session_busy" {
                if let Some(delay) = budget_retry(&error_class, run.attempt, job.execution.max_attempts)
                {
                    let retry_at = now + delay;
                    let changed = set_retry_wait(
                        &conn,
                        &run.run_key,
                        &token,
                        retry_at,
                        &error_class,
                        &error,
                        exit_code,
                        now,
                    )?;
                    if changed {
                        let _ = append_audit(
                            paths,
                            "schedule.run.failed",
                            json!({
                                "job_id": job.id,
                                "run_key": run.run_key,
                                "duration_ms": duration_ms,
                                "error_class": error_class,
                                "exit_code": exit_code,
                                "retry_at": retry_at,
                                "attempt": run.attempt,
                            }),
                        );
                    }
                    return Ok(());
                }
                let changed = mark_run_terminal(
                    &conn,
                    &run.run_key,
                    &token,
                    "skipped",
                    Some("session_busy"),
                    Some(&error),
                    exit_code,
                    None,
                    now,
                )?;
                if changed {
                    if get_job_state(&conn, &job.id)?.is_some() {
                        let _ = set_job_last_run(&conn, &job.id, Some(now), now);
                    }
                    let _ = append_audit(
                        paths,
                        "schedule.run.skipped",
                        json!({
                            "job_id": job.id,
                            "run_key": run.run_key,
                            "reason": "session_busy",
                        }),
                    );
                }
                return Ok(());
            }

            if let Some(delay) = budget_retry(&error_class, run.attempt, job.execution.max_attempts)
            {
                let retry_at = now + delay;
                let changed = set_retry_wait(
                    &conn,
                    &run.run_key,
                    &token,
                    retry_at,
                    &error_class,
                    &error,
                    exit_code,
                    now,
                )?;
                if changed {
                    let _ = append_audit(
                        paths,
                        "schedule.run.failed",
                        json!({
                            "job_id": job.id,
                            "run_key": run.run_key,
                            "duration_ms": duration_ms,
                            "error_class": error_class,
                            "exit_code": exit_code,
                            "retry_at": retry_at,
                            "attempt": run.attempt,
                        }),
                    );
                }
                return Ok(());
            }

            let changed = mark_run_terminal(
                &conn,
                &run.run_key,
                &token,
                "failed",
                Some(&error_class),
                Some(&error),
                exit_code,
                None,
                now,
            )?;
            if !changed {
                return Ok(());
            }
            if let Some(state) = get_job_state(&conn, &job.id)? {
                let failures = state.consecutive_failures + 1;
                let _ = set_consecutive_failures(&conn, &job.id, failures, now);
                let _ = set_job_last_run(&conn, &job.id, Some(now), now);
                if job.schedule.is_once() {
                    let _ = set_job_lifecycle(&conn, &job.id, "failed", Some(&error_class), now);
                } else if is_immediate_pause_class(&error_class) {
                    let _ = set_job_lifecycle(&conn, &job.id, "failed", Some(&error_class), now);
                } else if failures >= 3 && state.lifecycle == "active" {
                    let _ = set_job_lifecycle(
                        &conn,
                        &job.id,
                        "failed",
                        Some("consecutive_failures"),
                        now,
                    );
                }
            }
            let _ = append_audit(
                paths,
                "schedule.run.failed",
                json!({
                    "job_id": job.id,
                    "run_key": run.run_key,
                    "duration_ms": duration_ms,
                    "error_class": error_class,
                    "exit_code": exit_code,
                }),
            );
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Gate evaluation
// ---------------------------------------------------------------------------

/// Run the job's gate command (outside the model), update gate_state, and
/// decide whether to skip, deliver an attached prompt, or fail the run.
pub async fn evaluate_exec_gate(
    paths: &SchedulePaths,
    job: &Job,
) -> Result<GateExecDecision> {
    let Some(gate) = job.execution.gate.as_ref() else {
        return Ok(GateExecDecision::Prompt(job.execution.prompt.clone()));
    };
    let cwd = PathBuf::from(&job.execution.cwd);
    let result = run_gate(gate, Some(cwd.as_path()), None).await;

    let conn = super::db::open_db(paths)?;
    let existing = gate_state_get(&conn, &job.id)?;
    let mut status: Option<GateStatus> = existing
        .as_deref()
        .and_then(|text| serde_json::from_str::<GateStatus>(text).ok());
    let now_utc = Utc::now();
    let action = apply_gate_result(&mut status, &result, now_utc);
    if let Some(current) = &status {
        if let Ok(text) = serde_json::to_string(current) {
            let _ = gate_state_put(&conn, &job.id, &text, now_ms());
        }
    }

    match action {
        GateAction::Quiet => Ok(GateExecDecision::Skip {
            reason: "gate_quiet".to_string(),
        }),
        GateAction::Deliver => Ok(GateExecDecision::Prompt(gated_fire_prompt(
            &job.execution.prompt,
            gate,
            &result,
            now_utc,
        ))),
        GateAction::ReportFailure | GateAction::CountFailure => {
            let (class, detail) = match &result {
                GateResult::Failed { detail, .. } => (
                    if detail.starts_with("timed out") {
                        "gate_timeout"
                    } else {
                        "gate_failed"
                    },
                    detail.clone(),
                ),
                _ => ("gate_failed", "gate failed".to_string()),
            };
            let streak = status
                .as_ref()
                .map(|s| s.consecutive_failures)
                .unwrap_or(1);
            let error = match action {
                GateAction::ReportFailure => format!("gate failure (first report): {detail}"),
                _ => format!("gate failure (silent count {streak}): {detail}"),
            };
            Ok(GateExecDecision::Failed {
                error_class: class.to_string(),
                error,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Exec begin / session resolution / heartbeat
// ---------------------------------------------------------------------------

/// Validate a claimed run and move it to `running`. Returns the verified job
/// and the updated run row.
pub fn begin_exec(
    paths: &SchedulePaths,
    job_id: &str,
    run_key: &str,
    token: &str,
) -> Result<ExecContext> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, job_id)?;
    let conn = super::db::open_db(paths)?;
    let state = get_job_state(&conn, &job.id)?
        .ok_or_else(|| anyhow!("job_state missing for {}", job.id))?;
    if state.lifecycle != "active" {
        bail!("job is not active (lifecycle={})", state.lifecycle);
    }
    let run = get_run(&conn, run_key)?
        .ok_or_else(|| anyhow!("run {run_key} not found"))?;
    if run.claim_token.as_deref() != Some(token) {
        bail!("claim token mismatch");
    }
    if run.status != "claimed" {
        bail!("run {run_key} is not claimed (status={})", run.status);
    }
    if another_running_run(&conn, &job.id, run_key)? {
        bail!("another run is already running for job {}", job.id);
    }
    let now = now_ms();
    let pid = i64::from(std::process::id());
    if !mark_run_running(&conn, run_key, token, pid, now)? {
        bail!("run {run_key} could not be marked running");
    }
    let _ = append_audit(
        paths,
        "schedule.run.started",
        json!({
            "job_id": job.id,
            "run_key": run_key,
            "executor": "runner",
            "pid": pid,
        }),
    );
    let mut running = run;
    running.status = "running".into();
    running.executor = Some("runner".into());
    running.pid = Some(pid);
    running.started_at = Some(now);
    running.heartbeat_at = Some(now);
    Ok(ExecContext { job, run: running })
}

/// Best-effort terminal refusal for exec paths that fail before a verified
/// job is available (e.g. tampered signature). Only touches the run when the
/// caller proves ownership with the matching claim token.
pub fn finish_run_without_job(
    paths: &SchedulePaths,
    run_key: &str,
    token: &str,
    status: &str,
    error_class: &str,
    error: &str,
) -> Result<()> {
    let conn = super::db::open_db(paths)?;
    let Some(run) = get_run(&conn, run_key)? else {
        return Ok(());
    };
    if run.claim_token.as_deref() != Some(token) {
        return Ok(());
    }
    if run.status != "claimed" && run.status != "running" {
        return Ok(());
    }
    let now = now_ms();
    let _ = mark_run_terminal(
        &conn,
        run_key,
        token,
        status,
        Some(error_class),
        Some(error),
        None,
        None,
        now,
    )?;
    let _ = append_audit(
        paths,
        "schedule.run.failed",
        json!({
            "job_id": run.job_id,
            "run_key": run_key,
            "duration_ms": now.saturating_sub(run.claimed_at).max(0),
            "error_class": error_class,
        }),
    );
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ExecSessionChoice {
    /// New session id to pass to headless as `--session-id` (new sessions only).
    pub session_id: Option<String>,
    /// Existing session id to resume.
    pub resume: Option<String>,
    /// Session id of the conversation this run targets.
    pub target_session_id: String,
}

pub fn new_session_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Choose the headless session target for a delivery mode, reserving
/// `target_session_id` for `new_once`/`new_each` before the turn starts.
pub fn resolve_exec_session(
    paths: &SchedulePaths,
    job: &Job,
) -> Result<ExecSessionChoice> {
    let now = now_ms();
    match &job.delivery {
        Delivery::Existing { session_id } => {
            if !session_exists(paths, session_id) && !session_is_active(paths, session_id) {
                bail!("session_missing: session '{session_id}' does not exist");
            }
            Ok(ExecSessionChoice {
                session_id: None,
                resume: Some(session_id.clone()),
                target_session_id: session_id.clone(),
            })
        }
        Delivery::NewOnce => {
            let conn = super::db::open_db(paths)?;
            let state = get_job_state(&conn, &job.id)?;
            if let Some(target) = state.and_then(|s| s.target_session_id) {
                if session_exists(paths, &target) {
                    Ok(ExecSessionChoice {
                        session_id: None,
                        resume: Some(target.clone()),
                        target_session_id: target,
                    })
                } else {
                    Ok(ExecSessionChoice {
                        session_id: Some(target.clone()),
                        resume: None,
                        target_session_id: target,
                    })
                }
            } else {
                let id = new_session_id();
                let _ = set_job_target_session(&conn, &job.id, Some(&id), now);
                Ok(ExecSessionChoice {
                    session_id: Some(id.clone()),
                    resume: None,
                    target_session_id: id,
                })
            }
        }
        Delivery::NewEach { .. } => {
            let conn = super::db::open_db(paths)?;
            let id = new_session_id();
            let _ = set_job_target_session(&conn, &job.id, Some(&id), now);
            Ok(ExecSessionChoice {
                session_id: Some(id.clone()),
                resume: None,
                target_session_id: id,
            })
        }
    }
}

pub fn heartbeat_once(paths: &SchedulePaths, run_key: &str, token: &str) -> Result<bool> {
    let conn = super::db::open_db(paths)?;
    heartbeat_run(&conn, run_key, token, now_ms())
}

pub fn record_run_session(
    paths: &SchedulePaths,
    run_key: &str,
    token: &str,
    session_id: &str,
) -> Result<bool> {
    let conn = super::db::open_db(paths)?;
    set_run_session_id(&conn, run_key, token, session_id)
}

// ---------------------------------------------------------------------------
// Spawning supervisor / run-due tick
// ---------------------------------------------------------------------------

/// Spawn `schedule supervise` detached from the timer's process tree.
pub fn spawn_supervisor(
    exe: &Path,
    job_id: &str,
    run_key: &str,
    token: &str,
) -> Result<()> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "schedule",
        "supervise",
        "--job",
        job_id,
        "--run-key",
        run_key,
        "--token",
        token,
    ]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    xai_tty_utils::detach_std_command(&mut cmd);
    let child = cmd
        .spawn()
        .with_context(|| format!("spawn supervisor {}", exe.display()))?;
    drop(child);
    Ok(())
}

fn deliver_claimed_run(
    paths: &SchedulePaths,
    conn: &rusqlite::Connection,
    exe: Option<&Path>,
    job: &Job,
    run_key: &str,
    token: &str,
    scheduled_at: i64,
    prompt_sha: &str,
    now: i64,
) -> Result<()> {
    if let Delivery::Existing { session_id } = &job.delivery {
        if session_is_active(paths, session_id) {
            if set_run_queued_tui(conn, run_key, token, now)? {
                let msg = InboxMessage {
                    job_id: job.id.clone(),
                    run_key: run_key.to_string(),
                    scheduled_at_ms: scheduled_at,
                    created_at_ms: now,
                    prompt_sha256: prompt_sha.to_string(),
                    prompt: job.execution.prompt.clone(),
                };
                if let Err(e) = write_inbox_message(paths, session_id, &msg) {
                    let _ = append_audit(
                        paths,
                        "schedule.inbox.failed",
                        json!({
                            "job_id": job.id,
                            "run_key": run_key,
                            "error": format!("{e:#}"),
                        }),
                    );
                }
            }
            return Ok(());
        }
    }
    let Some(exe) = exe else {
        // In tests / dry ticks the run stays claimed; a later tick/reaper handles it.
        return Ok(());
    };
    if let Err(e) = spawn_supervisor(exe, &job.id, run_key, token) {
        let class = classify_spawn_error(&e);
        let current = get_run(conn, run_key)?;
        if let Some(run) = current {
            let _ = finalize_run(
                paths,
                job,
                &run,
                RunOutcome::Failed {
                    error_class: class,
                    error: format!("{e:#}"),
                    exit_code: None,
                },
                now,
            );
        }
    }
    Ok(())
}

fn reap_stale_runs(
    paths: &SchedulePaths,
    conn: &rusqlite::Connection,
    key: &[u8],
    now: i64,
) -> Result<usize> {
    let inflight = list_inflight_runs(conn)?;
    let mut reaped = 0usize;
    for row in inflight {
        let Some(token) = row.claim_token.as_deref() else {
            continue;
        };
        match load_job(paths, key, &row.job_id) {
            Ok(job) => {
                let timeout_ms = job.execution.timeout_seconds.saturating_mul(1000) as i64;
                let last = row.heartbeat_at.unwrap_or(row.claimed_at);
                if now.saturating_sub(last) <= timeout_ms.saturating_add(120_000) {
                    continue;
                }
                let outcome = RunOutcome::Failed {
                    error_class: "runner_lost".into(),
                    error: format!(
                        "heartbeat stale since {} (last seen {})",
                        format_ms(last),
                        format_ms(now)
                    ),
                    exit_code: None,
                };
                finalize_run(paths, &job, &row, outcome, now)?;
                reaped += 1;
            }
            Err(_) => {
                let _ = mark_run_terminal(
                    conn,
                    &row.run_key,
                    token,
                    "failed",
                    Some("signature_invalid"),
                    Some("job could not be verified during stale-run reaping"),
                    None,
                    None,
                    now,
                );
                reaped += 1;
            }
        }
    }
    Ok(reaped)
}

fn promote_retries(
    paths: &SchedulePaths,
    conn: &rusqlite::Connection,
    key: &[u8],
    exe: Option<&Path>,
    now: i64,
    claimed_count: &mut usize,
) -> Result<()> {
    let promoted = promote_due_retries(conn, now)?;
    for row in promoted {
        let Some(token) = row.claim_token.as_deref() else {
            continue;
        };
        let _ = append_audit(
            paths,
            "schedule.run.claimed",
            json!({
                "job_id": row.job_id,
                "run_key": row.run_key,
                "scheduled_at": row.scheduled_at,
                "trigger": row.trigger,
                "attempt": row.attempt,
            }),
        );
        match load_job(paths, key, &row.job_id) {
            Ok(job) => {
                let _ = deliver_claimed_run(
                    paths,
                    conn,
                    exe,
                    &job,
                    &row.run_key,
                    token,
                    row.scheduled_at,
                    &row.prompt_sha256,
                    now,
                );
                *claimed_count += 1;
            }
            Err(e) => {
                let _ = mark_run_terminal(
                    conn,
                    &row.run_key,
                    token,
                    "failed",
                    Some("signature_invalid"),
                    Some(&format!("{e:#}")),
                    None,
                    None,
                    now,
                );
            }
        }
    }
    Ok(())
}

/// Run one scheduler tick (`schedule run-due`). `exe` is the current binary
/// passed to detached supervisors; `None` (tests) leaves claimed runs without
/// spawning a process.
pub fn run_due_with(paths: &SchedulePaths, exe: Option<&Path>) -> Result<TickSummary> {
    ensure_dirs(paths)?;
    let started = std::time::Instant::now();
    let lock_path = paths.lock_path();
    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open tick lock {}", lock_path.display()))?;
    let _ = crate::util::secure_file::ensure_owner_only_permissions(&lock_path);
    let _guard = match lock_file.try_lock() {
        Ok(()) => lock_file,
        Err(fs::TryLockError::WouldBlock) => {
            return Ok(TickSummary {
                skipped_lock: true,
                due_count: 0,
                claimed_count: 0,
                duration_ms: started.elapsed().as_millis() as u64,
            });
        }
        Err(fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("lock {}", lock_path.display()));
        }
    };

    let conn = super::db::open_db(paths)?;
    let key = load_or_create_key(paths)?;
    let now = now_ms();

    let _ = reap_stale_runs(paths, &conn, &key, now)?;
    let mut claimed_count = 0usize;
    promote_retries(paths, &conn, &key, exe, now, &mut claimed_count)?;

    let entries = super::job::list_job_entries(paths, &key)?;
    let mut jobs_map: HashMap<String, Job> = HashMap::new();
    for entry in &entries {
        match &entry.job {
            Ok(job) => {
                jobs_map.insert(job.id.clone(), job.clone());
            }
            Err(error) => {
                let _ = append_audit(
                    paths,
                    "schedule.job.invalid",
                    json!({
                        "job_id": entry.id,
                        "error": error,
                    }),
                );
            }
        }
    }

    let mut due_count = 0usize;
    let max_concurrent = max_concurrent_runs() as i64;

    for entry in &entries {
        let Ok(job) = &entry.job else {
            continue;
        };
        let _ = insert_job_state(&conn, &job.id, "draft", None, now);
        let state = match get_job_state(&conn, &job.id)? {
            Some(state) => state,
            None => continue,
        };
        if state.lifecycle != "active" {
            continue;
        }

        let scheduled_at = match state.next_run_at {
            Some(next) => next,
            None => {
                if let ScheduleSpec::Once { at } = &job.schedule {
                    let at_ms = parse_rfc3339_ms(at)?;
                    if at_ms > now {
                        let _ = set_job_next_run(&conn, &job.id, Some(at_ms), now);
                        continue;
                    }
                    at_ms
                } else {
                    let next = next_after_with_active(&job.schedule, job.active_hours.as_ref(), now)?;
                    let _ = set_job_next_run(&conn, &job.id, next, now);
                    continue;
                }
            }
        };
        if scheduled_at > now {
            continue;
        }
        due_count += 1;

        let lateness = now.saturating_sub(scheduled_at);
        let grace_ms = job.misfire.grace_seconds.saturating_mul(1000) as i64;
        let max_ms = job.misfire.max_lateness_seconds.saturating_mul(1000) as i64;
        let too_late = lateness > max_ms;
        let on_time = lateness <= grace_ms;
        let late = !on_time && !too_late;
        let recurring = !job.schedule.is_once();
        let coalesced = if recurring {
            count_due_occurrences(&job.schedule, scheduled_at, now)?.max(1)
        } else {
            1
        };
        let next_advance = if job.schedule.is_once() {
            None
        } else {
            next_after_with_active(&job.schedule, job.active_hours.as_ref(), now)?
        };
        let prompt_sha = prompt_sha256(&job.execution.prompt);
        let run_key = format!("{}:{scheduled_at}", job.id);
        let is_interval = matches!(job.schedule, ScheduleSpec::Interval { .. });
        let is_calendar = matches!(job.schedule, ScheduleSpec::Calendar { .. });

        let outside_due = match &job.active_hours {
            Some(ah) => !active_hours_contains(ah, scheduled_at)?,
            None => false,
        };
        let outside_now = match &job.active_hours {
            Some(ah) => !active_hours_contains(ah, now)?,
            None => false,
        };

        // Helper closures are not used here to keep borrows simple.
        if job.schedule.is_once()
            && outside_due
            && !too_late
        {
            let _ = record_terminal_run(
                &conn,
                &NewTerminalRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    status: "missed",
                    coalesced_count: 1,
                    error_class: Some("outside_active_hours"),
                    error: Some("outside_active_hours"),
                    prompt_sha256: &prompt_sha,
                    now,
                },
            );
            let _ = set_job_last_run(&conn, &job.id, Some(now), now);
            let _ = set_job_next_run(&conn, &job.id, None, now);
            let _ = set_job_lifecycle(&conn, &job.id, "completed", None, now);
            let _ = append_audit(
                paths,
                "schedule.run.missed",
                json!({
                    "job_id": job.id,
                    "run_key": run_key,
                    "coalesced_count": 1,
                    "reason": "outside_active_hours",
                }),
            );
            continue;
        }

        if recurring && is_interval && outside_due {
            let _ = record_terminal_run(
                &conn,
                &NewTerminalRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    status: "skipped",
                    coalesced_count: coalesced,
                    error_class: Some("outside_active_hours"),
                    error: Some("outside_active_hours"),
                    prompt_sha256: &prompt_sha,
                    now,
                },
            );
            let _ = set_job_last_run(&conn, &job.id, Some(now), now);
            let _ = set_job_next_run(&conn, &job.id, next_advance, now);
            let _ = append_audit(
                paths,
                "schedule.run.skipped",
                json!({
                    "job_id": job.id,
                    "run_key": run_key,
                    "reason": "outside_active_hours",
                }),
            );
            continue;
        }

        if recurring && is_calendar && late && outside_now {
            let _ = record_terminal_run(
                &conn,
                &NewTerminalRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    status: "skipped",
                    coalesced_count: coalesced,
                    error_class: Some("outside_active_hours"),
                    error: Some("outside_active_hours"),
                    prompt_sha256: &prompt_sha,
                    now,
                },
            );
            let _ = set_job_last_run(&conn, &job.id, Some(now), now);
            let _ = set_job_next_run(&conn, &job.id, next_advance, now);
            let _ = append_audit(
                paths,
                "schedule.run.skipped",
                json!({
                    "job_id": job.id,
                    "run_key": run_key,
                    "reason": "outside_active_hours",
                }),
            );
            continue;
        }

        if too_late {
            let _ = record_terminal_run(
                &conn,
                &NewTerminalRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    status: "missed",
                    coalesced_count: coalesced,
                    error_class: Some("misfire_window"),
                    error: Some("misfire_window"),
                    prompt_sha256: &prompt_sha,
                    now,
                },
            );
            let _ = set_job_last_run(&conn, &job.id, Some(now), now);
            if job.schedule.is_once() {
                let _ = set_job_next_run(&conn, &job.id, None, now);
                let _ = set_job_lifecycle(&conn, &job.id, "completed", None, now);
            } else {
                let _ = set_job_next_run(&conn, &job.id, next_advance, now);
            }
            let _ = append_audit(
                paths,
                "schedule.run.missed",
                json!({
                    "job_id": job.id,
                    "run_key": run_key,
                    "coalesced_count": coalesced,
                    "reason": "misfire_window",
                }),
            );
            continue;
        }

        // Single-flight per job.
        let active_for_job: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE job_id = ?1 AND status IN ('claimed', 'running', 'retry_wait'))",
            rusqlite::params![job.id],
            |row| row.get(0),
        )?;
        if active_for_job != 0 {
            if job.schedule.is_once() {
                // Leave next_run_at due; next tick retries until max_lateness marks it missed.
                continue;
            }
            let _ = record_terminal_run(
                &conn,
                &NewTerminalRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    status: "skipped",
                    coalesced_count: coalesced,
                    error_class: Some("previous_run_active"),
                    error: Some("previous_run_active"),
                    prompt_sha256: &prompt_sha,
                    now,
                },
            );
            let _ = set_job_last_run(&conn, &job.id, Some(now), now);
            let _ = set_job_next_run(&conn, &job.id, next_advance, now);
            let _ = append_audit(
                paths,
                "schedule.run.skipped",
                json!({
                    "job_id": job.id,
                    "run_key": run_key,
                    "reason": "previous_run_active",
                }),
            );
            continue;
        }

        if recurring && late && job.misfire.policy == MisfirePolicy::Skip {
            let _ = record_terminal_run(
                &conn,
                &NewTerminalRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    status: "skipped",
                    coalesced_count: coalesced,
                    error_class: Some("missed_window"),
                    error: Some("missed_window"),
                    prompt_sha256: &prompt_sha,
                    now,
                },
            );
            let _ = set_job_last_run(&conn, &job.id, Some(now), now);
            let _ = set_job_next_run(&conn, &job.id, next_advance, now);
            let _ = append_audit(
                paths,
                "schedule.run.skipped",
                json!({
                    "job_id": job.id,
                    "run_key": run_key,
                    "reason": "missed_window",
                }),
            );
            continue;
        }

        if active_runner_count(&conn)? >= max_concurrent {
            // Concurrency cap: leave the due job for the next tick.
            continue;
        }

        let token = generate_token();
        let inserted = claim_new_run(
            &conn,
            &NewClaimedRun {
                run_key: &run_key,
                job_id: &job.id,
                scheduled_at,
                trigger: "schedule",
                coalesced_count: coalesced,
                executor: "runner",
                claim_token: &token,
                claimed_at: now,
                prompt_sha256: &prompt_sha,
            },
        )?;
        if !inserted {
            let _ = set_job_next_run(&conn, &job.id, next_advance, now);
            continue;
        }
        let _ = set_job_last_run(&conn, &job.id, Some(now), now);
        if job.schedule.is_once() {
            let _ = set_job_next_run(&conn, &job.id, None, now);
        } else {
            let _ = set_job_next_run(&conn, &job.id, next_advance, now);
        }
        let _ = append_audit(
            paths,
            "schedule.run.claimed",
            json!({
                "job_id": job.id,
                "run_key": run_key,
                "scheduled_at": scheduled_at,
                "trigger": "schedule",
                "attempt": 1,
            }),
        );
        let _ = deliver_claimed_run(
            paths,
            &conn,
            exe,
            job,
            &run_key,
            &token,
            scheduled_at,
            &prompt_sha,
            now,
        );
        claimed_count += 1;
    }

    let _ = scan_expired_inbox(paths, &conn, &jobs_map, now)?;
    let _ = retention_cleanup(&conn, now);

    let duration_ms = started.elapsed().as_millis() as u64;
    let tick = LastTick {
        at_ms: now_ms(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        duration_ms,
        due_count,
        claimed_count,
    };
    let _ = write_last_tick(paths, &tick);
    let _ = append_audit(
        paths,
        "schedule.timer.tick",
        json!({
            "duration_ms": duration_ms,
            "due_count": due_count,
            "claimed_count": claimed_count,
        }),
    );
    Ok(TickSummary {
        skipped_lock: false,
        due_count,
        claimed_count,
        duration_ms,
    })
}

/// Production tick entry point: spawns detached supervisors for claimed runs.
pub fn run_due(paths: &SchedulePaths, exe: &Path) -> Result<TickSummary> {
    run_due_with(paths, Some(exe))
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

/// `schedule supervise`: hold the session lease (existing delivery), spawn
/// `schedule exec` in a new process group / Job Object, enforce the timeout,
/// and kill the whole tree on expiry.
pub async fn run_supervisor(
    paths: &SchedulePaths,
    exe: &Path,
    job_id: &str,
    run_key: &str,
    token: &str,
) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, job_id)?;
    let conn = super::db::open_db(paths)?;
    let run = get_run(&conn, run_key)?
        .ok_or_else(|| anyhow!("run {run_key} not found"))?;
    if run.status != "claimed" && run.status != "running" {
        bail!(
            "run {run_key} is not claimable (status={})",
            run.status
        );
    }
    if run.claim_token.as_deref() != Some(token) {
        bail!("claim token mismatch for run {run_key}");
    }
    drop(conn);

    let _lease = match &job.delivery {
        Delivery::Existing { session_id } => match acquire_session_lease(paths, session_id)? {
            Some(lease) => Some(lease),
            None => {
                let conn = super::db::open_db(paths)?;
                if set_run_queued_tui(&conn, run_key, token, now_ms())? {
                    let msg = InboxMessage {
                        job_id: job.id.clone(),
                        run_key: run_key.to_string(),
                        scheduled_at_ms: run.scheduled_at,
                        created_at_ms: now_ms(),
                        prompt_sha256: run.prompt_sha256.clone(),
                        prompt: job.execution.prompt.clone(),
                    };
                    let _ = write_inbox_message(paths, session_id, &msg);
                }
                return Ok(());
            }
        },
        Delivery::NewOnce | Delivery::NewEach { .. } => None,
    };

    xai_grok_config::create_dir_all_owner_only(&paths.logs_dir())?;
    let log_path = paths.exec_log_path();
    let log_out = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("open {}", log_path.display()))?;
    let _ = crate::util::secure_file::ensure_owner_only_permissions(&log_path);
    let log_err = log_out.try_clone()?;

    let mut cmd = TokioCommand::new(exe);
    cmd.args([
        "schedule",
        "exec",
        "--job",
        job_id,
        "--run-key",
        run_key,
        "--token",
        token,
    ]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::from(log_out));
    cmd.stderr(std::process::Stdio::from(log_err));
    xai_tty_utils::new_process_group(&mut cmd);

    let mut group = xai_tty_utils::ProcessGroup::new()
        .map_err(|e| anyhow!("create process group: {e}"))?;
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn schedule exec {}", exe.display()))?;
    if let Err(e) = group.attach(&child) {
        let _ = child.start_kill();
        let _ = child.wait().await;
        drop(group);
        let current = get_run(&super::db::open_db(paths)?, run_key)?;
        if let Some(cur) = current {
            let _ = finalize_run(
                paths,
                &job,
                &cur,
                RunOutcome::Failed {
                    error_class: "runner_lost".into(),
                    error: format!("attach to process group: {e}"),
                    exit_code: None,
                },
                now_ms(),
            );
        }
        return Ok(());
    }

    let timeout_secs = job.execution.timeout_seconds.max(1);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    let mut timed_out = false;
    let mut wait_error: Option<anyhow::Error> = None;
    let mut exit_status: Option<std::process::ExitStatus> = None;

    loop {
        let now_instant = tokio::time::Instant::now();
        if now_instant >= deadline {
            timed_out = true;
            break;
        }
        let remaining = deadline.saturating_duration_since(now_instant);
        let step = remaining.min(Duration::from_secs(5));
        match tokio::time::timeout(step, child.wait()).await {
            Ok(Ok(status)) => {
                exit_status = Some(status);
                break;
            }
            Ok(Err(e)) => {
                wait_error = Some(anyhow!("wait schedule exec: {e}"));
                break;
            }
            Err(_) => {
                let now = now_ms();
                let mut stale = false;
                if let Ok(conn) = super::db::open_db(paths) {
                    if let Ok(Some(current)) = get_run(&conn, run_key) {
                        let last = current.heartbeat_at.unwrap_or(current.claimed_at);
                        if now.saturating_sub(last)
                            > (timeout_secs as i64).saturating_mul(1000).saturating_add(30_000)
                        {
                            stale = true;
                        }
                    }
                }
                if stale || tokio::time::Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
            }
        }
    }

    if timed_out {
        let _ = group.terminate();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = group.kill();
        let _ = child.kill().await;
        let killed = child.wait().await.ok();
        drop(group);
        let conn = super::db::open_db(paths)?;
        if let Some(cur) = get_run(&conn, run_key)? {
            if (cur.status == "claimed" || cur.status == "running")
                && cur.claim_token.as_deref() == Some(token)
            {
                let exit_code = killed.and_then(|s| s.code()).map(i64::from);
                drop(conn);
                let _ = finalize_run(
                    paths,
                    &job,
                    &cur,
                    RunOutcome::Failed {
                        error_class: "timeout".into(),
                        error: format!("run exceeded {timeout_secs} s timeout"),
                        exit_code,
                    },
                    now_ms(),
                );
            }
        }
        return Ok(());
    }

    if let Some(err) = wait_error {
        drop(group);
        let conn = super::db::open_db(paths)?;
        if let Some(cur) = get_run(&conn, run_key)? {
            if cur.status == "claimed" || cur.status == "running" {
                drop(conn);
                let _ = finalize_run(
                    paths,
                    &job,
                    &cur,
                    RunOutcome::Failed {
                        error_class: "runner_lost".into(),
                        error: format!("{err:#}"),
                        exit_code: None,
                    },
                    now_ms(),
                );
            }
        }
        return Ok(());
    }

    if let Some(status) = exit_status {
        let code = status.code();
        if status.success() {
            drop(group);
            return Ok(());
        }
        let conn = super::db::open_db(paths)?;
        let current = get_run(&conn, run_key)?;
        drop(conn);
        if let Some(cur) = current {
            if cur.status == "claimed" || cur.status == "running" {
                let class = classify_exit_code(code).to_string();
                let _ = finalize_run(
                    paths,
                    &job,
                    &cur,
                    RunOutcome::Failed {
                        error_class: class,
                        error: format!(
                            "exec exited with {}",
                            code.map(|c| c.to_string())
                                .unwrap_or_else(|| "signal".to_string())
                        ),
                        exit_code: code.map(i64::from),
                    },
                    now_ms(),
                );
            }
        }
        drop(group);
    }
    Ok(())
}

// Some helpers kept for status/CLI reporting and future inbox claiming.
#[allow(dead_code)]
fn _remove_expired_inbox_file(paths: &SchedulePaths, run_key: &str) {
    remove_expired_inbox_file(paths, run_key);
}

#[allow(dead_code)]
fn _current_owner() -> String {
    current_owner_id()
}

#[allow(dead_code)]
fn _now_rfc3339() -> String {
    now_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::cron::format_ms_rfc3339;
    use crate::schedule::db::{claim_new_run, get_run, list_runs_for_job, open_db};
    use crate::schedule::job::{
        sign_job, write_job_file, Execution, Job, Misfire, ScheduleSpec,
    };
    use crate::schedule::{ensure_dirs, SchedulePaths};

    fn base_job(cwd: &Path, schedule: ScheduleSpec, misfire: Misfire) -> Job {
        Job {
            version: 1,
            id: crate::schedule::job::new_job_id(),
            name: "test job".into(),
            schedule,
            misfire,
            active_hours: None,
            delivery: Delivery::NewEach {
                keep_sessions: Some(3),
            },
            execution: Execution {
                kind: "agent".into(),
                gate: None,
                prompt: "do the thing".into(),
                skill: None,
                skill_sha256: None,
                cwd: cwd.to_string_lossy().to_string(),
                model: None,
                permission_profile: "workspace-write".into(),
                allow_rules: vec![],
                timeout_seconds: 1800,
                max_attempts: 3,
            },
            created_at: now_rfc3339(),
            created_by: current_owner_id(),
            signature: None,
        }
    }

    fn save_job(paths: &SchedulePaths, job: &Job) {
        let key = load_or_create_key(paths).unwrap();
        let mut signed = job.clone();
        sign_job(&mut signed, &key).unwrap();
        write_job_file(paths, &signed).unwrap();
    }

    #[test]
    fn interval_late_coalesces_and_second_tick_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let now = now_ms();
        let anchor = now - 3 * 3_600_000 + 60_000;
        let job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: format_ms_rfc3339(anchor),
            },
            Misfire {
                policy: MisfirePolicy::Latest,
                grace_seconds: 300,
                max_lateness_seconds: 86400,
            },
        );
        save_job(&paths, &job);
        let conn = open_db(&paths).unwrap();
        insert_job_state(&conn, &job.id, "active", Some(anchor), now).unwrap();
        drop(conn);

        let summary = run_due_with(&paths, None).unwrap();
        assert!(!summary.skipped_lock);
        assert_eq!(summary.claimed_count, 1);
        let conn = open_db(&paths).unwrap();
        let runs = list_runs_for_job(&conn, &job.id, 10).unwrap();
        assert_eq!(runs.len(), 1);
        let run = runs.first().unwrap();
        assert_eq!(run.run_key, format!("{}:{anchor}", job.id));
        assert_eq!(run.status, "claimed");
        assert_eq!(run.coalesced_count, 3);
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert!(state.next_run_at.unwrap() > now);
        drop(conn);

        let second = run_due_with(&paths, None).unwrap();
        assert_eq!(second.claimed_count, 0);
        let conn = open_db(&paths).unwrap();
        assert_eq!(list_runs_for_job(&conn, &job.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn once_too_late_is_missed_and_completed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let now = now_ms();
        let at = now - 2 * 3_600_000;
        let job = base_job(
            &cwd,
            ScheduleSpec::Once {
                at: format_ms_rfc3339(at),
            },
            Misfire {
                policy: MisfirePolicy::Latest,
                grace_seconds: 300,
                max_lateness_seconds: 3600,
            },
        );
        save_job(&paths, &job);
        let conn = open_db(&paths).unwrap();
        insert_job_state(&conn, &job.id, "active", Some(at), now).unwrap();
        drop(conn);

        let summary = run_due_with(&paths, None).unwrap();
        assert_eq!(summary.claimed_count, 0);
        let conn = open_db(&paths).unwrap();
        let runs = list_runs_for_job(&conn, &job.id, 10).unwrap();
        assert_eq!(runs.len(), 1);
        let run = runs.first().unwrap();
        assert_eq!(run.status, "missed");
        assert_eq!(run.error_class.as_deref(), Some("misfire_window"));
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert_eq!(state.lifecycle, "completed");
        assert_eq!(state.next_run_at, None);
        drop(conn);

        let second = run_due_with(&paths, None).unwrap();
        assert_eq!(second.due_count, 0);
        let conn = open_db(&paths).unwrap();
        assert_eq!(list_runs_for_job(&conn, &job.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn skip_policy_records_missed_window_and_advances() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let now = now_ms();
        let anchor = now - 3_600_000;
        let job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: format_ms_rfc3339(anchor),
            },
            Misfire {
                policy: MisfirePolicy::Skip,
                grace_seconds: 300,
                max_lateness_seconds: 86400,
            },
        );
        save_job(&paths, &job);
        let conn = open_db(&paths).unwrap();
        insert_job_state(&conn, &job.id, "active", Some(anchor), now).unwrap();
        drop(conn);

        run_due_with(&paths, None).unwrap();
        let conn = open_db(&paths).unwrap();
        let runs = list_runs_for_job(&conn, &job.id, 10).unwrap();
        assert_eq!(runs.first().unwrap().status, "skipped");
        assert_eq!(
            runs.first().unwrap().error_class.as_deref(),
            Some("missed_window")
        );
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert!(state.next_run_at.unwrap() > now);
    }

    #[test]
    fn retry_backoff_for_agent_failed_and_timeout_not_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: now_rfc3339(),
            },
            Misfire::default(),
        );
        save_job(&paths, &job);
        let conn = open_db(&paths).unwrap();
        insert_job_state(&conn, &job.id, "active", Some(now_ms() + 60_000), now_ms()).unwrap();
        let now = now_ms();
        let prompt_sha = crate::schedule::job::prompt_sha256(&job.execution.prompt);
        let run_key = format!("{}:1", job.id);
        let token = generate_token();
        assert!(claim_new_run(
            &conn,
            &NewClaimedRun {
                run_key: &run_key,
                job_id: &job.id,
                scheduled_at: 1,
                trigger: "manual",
                coalesced_count: 1,
                executor: "runner",
                claim_token: &token,
                claimed_at: now,
                prompt_sha256: &prompt_sha,
            }
        )
        .unwrap());
        drop(conn);
        let run = get_run(&open_db(&paths).unwrap(), &run_key).unwrap().unwrap();
        finalize_run(
            &paths,
            &job,
            &run,
            RunOutcome::Failed {
                error_class: "agent_failed".into(),
                error: "boom".into(),
                exit_code: Some(1),
            },
            now,
        )
        .unwrap();
        let conn = open_db(&paths).unwrap();
        let row = get_run(&conn, &run_key).unwrap().unwrap();
        assert_eq!(row.status, "retry_wait");
        assert_eq!(row.attempt, 1);
        assert_eq!(row.retry_at, Some(now + 60_000));
        // Timeout is not retried.
        let timeout_key = format!("{}:timeout", job.id);
        let timeout_token = generate_token();
        assert!(claim_new_run(
            &conn,
            &NewClaimedRun {
                run_key: &timeout_key,
                job_id: &job.id,
                scheduled_at: 2,
                trigger: "manual",
                coalesced_count: 1,
                executor: "runner",
                claim_token: &timeout_token,
                claimed_at: now,
                prompt_sha256: &prompt_sha,
            }
        )
        .unwrap());
        drop(conn);
        let timeout_run = get_run(&open_db(&paths).unwrap(), &timeout_key).unwrap().unwrap();
        finalize_run(
            &paths,
            &job,
            &timeout_run,
            RunOutcome::Failed {
                error_class: "timeout".into(),
                error: "too slow".into(),
                exit_code: None,
            },
            now,
        )
        .unwrap();
        let conn = open_db(&paths).unwrap();
        assert_eq!(
            get_run(&conn, &timeout_key).unwrap().unwrap().status,
            "failed"
        );
        let _ = conn;
    }
}

#[cfg(test)]
mod more_tests {
    use super::*;
    use crate::schedule::db::{claim_new_run, get_run, open_db};
    use crate::schedule::job::{
        sign_job, write_job_file, Execution, Job, Misfire, MisfirePolicy, ScheduleSpec,
    };
    use crate::schedule::{ensure_dirs, SchedulePaths};

    fn base_job(cwd: &Path, schedule: ScheduleSpec, misfire: Misfire) -> Job {
        Job {
            version: 1,
            id: crate::schedule::job::new_job_id(),
            name: "test job".into(),
            schedule,
            misfire,
            active_hours: None,
            delivery: Delivery::NewEach {
                keep_sessions: Some(3),
            },
            execution: Execution {
                kind: "agent".into(),
                gate: None,
                prompt: "do the thing".into(),
                skill: None,
                skill_sha256: None,
                cwd: cwd.to_string_lossy().to_string(),
                model: None,
                permission_profile: "workspace-write".into(),
                allow_rules: vec![],
                timeout_seconds: 1800,
                max_attempts: 3,
            },
            created_at: now_rfc3339(),
            created_by: current_owner_id(),
            signature: None,
        }
    }

    fn save_job(paths: &SchedulePaths, job: &Job) {
        let key = load_or_create_key(paths).unwrap();
        let mut signed = job.clone();
        sign_job(&mut signed, &key).unwrap();
        write_job_file(paths, &signed).unwrap();
    }

    #[test]
    fn consecutive_failures_pause_after_three_occurrences() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let mut job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: now_rfc3339(),
            },
            Misfire::default(),
        );
        job.execution.max_attempts = 1;
        save_job(&paths, &job);
        let conn = open_db(&paths).unwrap();
        insert_job_state(&conn, &job.id, "active", Some(now_ms() + 60_000), now_ms()).unwrap();
        drop(conn);
        let now = now_ms();
        let prompt_sha = crate::schedule::job::prompt_sha256(&job.execution.prompt);
        for i in 1..=3 {
            let key = format!("{}:occ{i}", job.id);
            let token = generate_token();
            {
                let conn = open_db(&paths).unwrap();
                assert!(claim_new_run(
                    &conn,
                    &NewClaimedRun {
                        run_key: &key,
                        job_id: &job.id,
                        scheduled_at: i,
                        trigger: "schedule",
                        coalesced_count: 1,
                        executor: "runner",
                        claim_token: &token,
                        claimed_at: now,
                        prompt_sha256: &prompt_sha,
                    }
                )
                .unwrap());
            }
            let run = get_run(&open_db(&paths).unwrap(), &key).unwrap().unwrap();
            let outcome = if i == 1 {
                RunOutcome::Failed {
                    error_class: "timeout".into(),
                    error: "too slow".into(),
                    exit_code: None,
                }
            } else {
                RunOutcome::Failed {
                    error_class: "agent_failed".into(),
                    error: "boom".into(),
                    exit_code: Some(1),
                }
            };
            finalize_run(&paths, &job, &run, outcome, now + i).unwrap();
        }
        let conn = open_db(&paths).unwrap();
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert_eq!(state.consecutive_failures, 3);
        assert_eq!(state.lifecycle, "failed");
        assert_eq!(state.pause_reason.as_deref(), Some("consecutive_failures"));
    }

    #[test]
    fn security_block_retries_once_then_pauses() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: now_rfc3339(),
            },
            Misfire::default(),
        );
        save_job(&paths, &job);
        let conn = open_db(&paths).unwrap();
        insert_job_state(&conn, &job.id, "active", Some(now_ms() + 60_000), now_ms()).unwrap();
        let now = now_ms();
        let prompt_sha = crate::schedule::job::prompt_sha256(&job.execution.prompt);
        let key = format!("{}:sec", job.id);
        let token = generate_token();
        claim_new_run(
            &conn,
            &NewClaimedRun {
                run_key: &key,
                job_id: &job.id,
                scheduled_at: 1,
                trigger: "manual",
                coalesced_count: 1,
                executor: "runner",
                claim_token: &token,
                claimed_at: now,
                prompt_sha256: &prompt_sha,
            },
        )
        .unwrap();
        drop(conn);
        let run = get_run(&open_db(&paths).unwrap(), &key).unwrap().unwrap();
        finalize_run(
            &paths,
            &job,
            &run,
            RunOutcome::Failed {
                error_class: "security_blocked".into(),
                error: "blocked".into(),
                exit_code: Some(225),
            },
            now,
        )
        .unwrap();
        let conn = open_db(&paths).unwrap();
        assert_eq!(get_run(&conn, &key).unwrap().unwrap().status, "retry_wait");
        let promoted = promote_due_retries(&conn, now + 61_000).unwrap();
        assert_eq!(promoted.len(), 1);
        drop(conn);
        let run2 = get_run(&open_db(&paths).unwrap(), &key).unwrap().unwrap();
        assert_eq!(run2.attempt, 2);
        finalize_run(
            &paths,
            &job,
            &run2,
            RunOutcome::Failed {
                error_class: "security_blocked".into(),
                error: "blocked".into(),
                exit_code: Some(225),
            },
            now + 62_000,
        )
        .unwrap();
        let conn = open_db(&paths).unwrap();
        assert_eq!(get_run(&conn, &key).unwrap().unwrap().status, "failed");
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert_eq!(state.lifecycle, "failed");
        assert_eq!(state.pause_reason.as_deref(), Some("security_blocked"));
    }

    #[test]
    fn inbox_lease_and_active_session_helpers() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        // active_sessions.json with current pid
        let active = serde_json::json!([
            {"session_id": "s1", "pid": std::process::id(), "cwd": "/tmp", "opened_at": "2026-12-14T00:00:00Z"},
            {"session_id": "s2", "pid": 4294967290u32, "cwd": "/tmp", "opened_at": "2026-12-14T00:00:00Z"}
        ]);
        fs::write(
            paths.active_sessions_path(),
            serde_json::to_vec(&active).unwrap(),
        )
        .unwrap();
        assert!(session_is_active(&paths, "s1"));
        assert!(!session_is_active(&paths, "s2"));
        assert!(!session_is_active(&paths, "missing"));

        let lease1 = acquire_session_lease(&paths, "s1").unwrap();
        assert!(lease1.is_some());
        assert!(acquire_session_lease(&paths, "s1").unwrap().is_none());
        drop(lease1);
        assert!(acquire_session_lease(&paths, "s1").unwrap().is_some());

        let msg = InboxMessage {
            job_id: "JOB/1".into(),
            run_key: "JOB/1:100".into(),
            scheduled_at_ms: 100,
            created_at_ms: 200,
            prompt_sha256: "abc".into(),
            prompt: "secret body".into(),
        };
        let path = write_inbox_message(&paths, "sess/1", &msg).unwrap();
        assert!(path.exists());
        assert!(path.to_string_lossy().contains("sess_1"));
        assert_eq!(list_inbox(&paths).len(), 1);
        remove_inbox_for_job(&paths, "JOB/1").unwrap();
        assert_eq!(list_inbox(&paths).len(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gate_quiet_skips_and_output_attaches_escaped_data() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let mut job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: now_rfc3339(),
            },
            Misfire::default(),
        );
        job.execution.gate = Some("true".into());
        match evaluate_exec_gate(&paths, &job).await.unwrap() {
            GateExecDecision::Skip { reason } => assert_eq!(reason, "gate_quiet"),
            other => panic!("unexpected gate decision: {other:?}"),
        }
        job.execution.gate = Some("echo 'a<b'".into());
        match evaluate_exec_gate(&paths, &job).await.unwrap() {
            GateExecDecision::Prompt(prompt) => {
                assert!(prompt.contains("<gate-output>"));
                assert!(prompt.contains("&lt;"));
                let (_, block) = prompt.split_once("<gate-output>").unwrap();
                assert!(block.contains("a &lt;b"));
                assert!(!block.contains("a<b"));
            }
            other => panic!("unexpected gate decision: {other:?}"),
        }
        let conn = open_db(&paths).unwrap();
        assert!(gate_state_get(&conn, &job.id).unwrap().is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gate_failure_is_reported_then_silent() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let mut job = base_job(
            &cwd,
            ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: now_rfc3339(),
            },
            Misfire::default(),
        );
        job.execution.gate = Some("exit 3".into());
        match evaluate_exec_gate(&paths, &job).await.unwrap() {
            GateExecDecision::Failed {
                error_class,
                error,
            } => {
                assert_eq!(error_class, "gate_failed");
                assert!(error.contains("first report"));
            }
            other => panic!("unexpected gate decision: {other:?}"),
        }
        match evaluate_exec_gate(&paths, &job).await.unwrap() {
            GateExecDecision::Failed { error, .. } => {
                assert!(error.contains("silent count"));
            }
            other => panic!("unexpected gate decision: {other:?}"),
        }
    }

    #[test]
    fn audit_log_has_no_prompt_plaintext_and_classifies_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        append_audit(
            &paths,
            "schedule.job.created",
            json!({"job_id": "j", "prompt_sha256": prompt_sha256("top secret prompt")}),
        )
        .unwrap();
        let audit = fs::read_to_string(paths.audit_path()).unwrap();
        assert!(audit.contains("prompt_sha256"));
        assert!(!audit.contains("top secret prompt"));
        assert_eq!(
            classify_exit_code(Some(225)),
            "security_blocked"
        );
        let loader = 0xC0000135u32 as i32;
        assert_eq!(classify_exit_code(Some(loader)), "loader_blocked");
        assert_eq!(
            classify_error_text("PermissionDenied: nope", None),
            "access_denied"
        );
        assert_eq!(
            classify_error_text("session_missing: gone", None),
            "session_missing"
        );
    }
}
