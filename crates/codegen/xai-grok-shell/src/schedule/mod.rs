//! Host scheduled jobs (Tier B): signed job files, SQLite run ledger, run-due
//! scheduling, detached supervisor/exec, session inbox/lease, and OS timers.
//!
//! Layout under `$GROK_HOME` (`~/.grok` by default):
//! - `schedules/jobs/<job-id>.json` — signed job definition
//! - `schedules/scheduler.db` — SQLite run ledger and job state
//! - `schedules/keys/master.key` — per-user HMAC key (owner-only)
//! - `schedules/inbox/<session-id>/<job-id>__<scheduled-at-ms>.json`
//! - `schedules/leases/<session-id>.lock` — session writer lease
//! - `schedules/last_tick.json` — timer heartbeat for `schedule status`
//! - `logs/schedule-audit.jsonl` — JSONL audit (never prompt plaintext)

pub mod cron;
pub mod db;
pub mod engine;
pub mod job;
pub mod timer;
pub mod tui;

pub use cron::{
    active_hours_contains, count_due_occurrences, describe_schedule, forecast_occurrences,
    format_duration_seconds, format_ms_rfc3339, local_timezone_name, next_after_with_active,
    next_occurrence_ms, parse_active_hours_arg, parse_duration_seconds, parse_hhmm,
    parse_rfc3339_ms, resolve_at_rfc3339, resolve_timezone_for_calendar, shift_into_active_hours,
    validate_active_hours_schema, validate_schedule_for_create, validate_schedule_schema,
};
pub use db::{
    active_runner_count, another_running_run, claim_new_run, claim_queued_tui_run,
    delete_job_data, gate_state_get, gate_state_put, get_job_state, get_run, heartbeat_run,
    insert_job_state, job_has_active_run, list_inflight_runs, list_queued_runs, list_runs_for_job,
    mark_queued_missed, mark_run_running, mark_run_terminal, open_db, promote_due_retries,
    record_terminal_run, reset_failures, retention_cleanup, set_consecutive_failures,
    set_job_last_run, set_job_lifecycle, set_job_next_run, set_job_target_session,
    set_retry_wait, set_run_queued_tui, set_run_session_id, JobStateRow, NewClaimedRun,
    NewTerminalRun, RunRow,
};
pub use engine::{
    acquire_session_lease, begin_exec, budget_retry, classify_error_text, classify_exit_code,
    current_exe_path, evaluate_exec_gate, finalize_run, finish_run_without_job, heartbeat_once,
    inbox_files, list_inbox, mark_queued_expired, new_session_id, record_run_session,
    remove_inbox_for_job, resolve_exec_session, run_due, run_due_with, run_supervisor,
    sanitize_component, scan_expired_inbox, session_exists, session_is_active,
    spawn_supervisor, write_inbox_message, ExecContext, ExecSessionChoice, GateExecDecision,
    InboxMessage, RunOutcome, SessionLease, TickSummary,
};
pub use job::{
    append_audit, canonical_json, count_job_files, current_owner_id, default_max_attempts,
    default_permission_profile, default_timeout_seconds, generate_token, is_job_id_shape,
    list_job_entries, load_job, load_job_with_key, load_key, load_or_create_key, new_job_id,
    now_ms, now_rfc3339, preflight_job, prompt_sha256, read_last_tick, rekey_all,
    resolve_skill_file, resolve_skill_sha256, sha256_hex, sign_job, validate_job_for_create,
    validate_job_schema, verify_job_signature, write_job_file, write_last_tick, ActiveHours,
    Delivery, Execution, Job, JobEntry, LastTick, Misfire, MisfirePolicy, PreflightReport,
    ScheduleSpec,
};
pub use timer::{install_timer, timer_spec, timer_task_name, uninstall_timer, TimerSpec};
pub use tui::{
    finalize_tui_run, poll_tui_inbox, prepare_tui_inbox_claim, scan_inbox_for_sessions,
    TuiInboxCandidate, TuiInboxOutcome, TuiPreparedRun,
};

use std::io;
use std::path::{Path, PathBuf};

/// Maximum number of host jobs across all lifecycles.
pub const MAX_HOST_JOBS: usize = 50;
/// Maximum prompt size in bytes (UTF-8).
pub const MAX_PROMPT_BYTES: usize = 8192;
/// Shortest allowed interval.
pub const MIN_INTERVAL_SECONDS: i64 = 60;
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 1800;
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
pub const DEFAULT_GRACE_SECONDS: u64 = 300;
pub const DEFAULT_RECURRING_MAX_LATENESS_SECONDS: u64 = 86400;
pub const DEFAULT_ONCE_MAX_LATENESS_SECONDS: u64 = 3600;
pub const RUN_RETENTION_DAYS: i64 = 90;
pub const MAX_RUNS_PER_JOB: i64 = 1000;
pub const MAX_CONCURRENT_RUNS_DEFAULT: usize = 1;
pub const MAX_CONCURRENT_RUNS_CAP: usize = 4;
/// A tick older than this makes `schedule status` warn.
pub const TIMER_STALE_MS: i64 = 3 * 60 * 1000;
pub const INBOX_TTL_MS: i64 = 30 * 60 * 1000;
pub const AUDIT_MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const HEARTBEAT_INTERVAL_SECS: u64 = 30;

/// Injectable root paths for the scheduler. `home` is the grok home (`~/.grok`).
#[derive(Debug, Clone)]
pub struct SchedulePaths {
    home: PathBuf,
}

impl SchedulePaths {
    pub fn from_home(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn current() -> Self {
        Self::from_home(xai_grok_config::grok_home())
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn schedules_dir(&self) -> PathBuf {
        self.home.join("schedules")
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.schedules_dir().join("jobs")
    }

    pub fn job_path(&self, id: &str) -> PathBuf {
        self.jobs_dir().join(format!("{id}.json"))
    }

    pub fn keys_dir(&self) -> PathBuf {
        self.schedules_dir().join("keys")
    }

    pub fn key_archive_dir(&self) -> PathBuf {
        self.keys_dir().join("archive")
    }

    pub fn master_key_path(&self) -> PathBuf {
        self.keys_dir().join("master.key")
    }

    pub fn db_path(&self) -> PathBuf {
        self.schedules_dir().join("scheduler.db")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.schedules_dir().join("scheduler.lock")
    }

    pub fn inbox_dir(&self) -> PathBuf {
        self.schedules_dir().join("inbox")
    }

    pub fn leases_dir(&self) -> PathBuf {
        self.schedules_dir().join("leases")
    }

    pub fn last_tick_path(&self) -> PathBuf {
        self.schedules_dir().join("last_tick.json")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.home.join("logs")
    }

    pub fn audit_path(&self) -> PathBuf {
        self.logs_dir().join("schedule-audit.jsonl")
    }

    pub fn exec_log_path(&self) -> PathBuf {
        self.logs_dir().join("schedule-exec.log")
    }

    pub fn active_sessions_path(&self) -> PathBuf {
        self.home.join("active_sessions.json")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.home.join("sessions")
    }
}

/// Create the scheduler directories with owner-only permissions where supported.
pub fn ensure_dirs(paths: &SchedulePaths) -> anyhow::Result<()> {
    let dirs = [
        paths.schedules_dir(),
        paths.jobs_dir(),
        paths.keys_dir(),
        paths.key_archive_dir(),
        paths.inbox_dir(),
        paths.leases_dir(),
        paths.logs_dir(),
    ];
    for dir in &dirs {
        xai_grok_config::create_dir_all_owner_only(dir)?;
    }
    Ok(())
}

/// Number of concurrent headless runs allowed (1..=4, env-configurable).
pub fn max_concurrent_runs() -> usize {
    std::env::var("GROK_SCHEDULE_MAX_CONCURRENT_RUNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, MAX_CONCURRENT_RUNS_CAP))
        .unwrap_or(MAX_CONCURRENT_RUNS_DEFAULT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_under_schedules_and_owner_dirs_are_created() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        assert!(paths.jobs_dir().is_dir());
        assert!(paths.keys_dir().is_dir());
        assert!(paths.inbox_dir().is_dir());
        assert!(paths.leases_dir().is_dir());
        assert!(paths.db_path().ends_with("scheduler.db"));
        assert!(paths.audit_path().ends_with("schedule-audit.jsonl"));
    }
}
