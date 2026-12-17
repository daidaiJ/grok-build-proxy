//! SQLite run ledger (`scheduler.db`, WAL): job_state, runs, gate_state.

use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::job::generate_token;
use super::{ensure_dirs, SchedulePaths, MAX_RUNS_PER_JOB, RUN_RETENTION_DAYS};

const RUN_COLUMNS: &str = "run_key, job_id, scheduled_at, trigger, status, attempt, coalesced_count, \
executor, pid, claim_token, claimed_at, heartbeat_at, retry_at, started_at, finished_at, \
session_id, exit_code, error_class, error, prompt_sha256";

const STATE_COLUMNS: &str = "job_id, lifecycle, next_run_at, last_run_at, target_session_id, \
consecutive_failures, pause_reason, updated_at";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobStateRow {
    pub job_id: String,
    pub lifecycle: String,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub target_session_id: Option<String>,
    pub consecutive_failures: i64,
    pub pause_reason: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunRow {
    pub run_key: String,
    pub job_id: String,
    pub scheduled_at: i64,
    pub trigger: String,
    pub status: String,
    pub attempt: i64,
    pub coalesced_count: i64,
    pub executor: Option<String>,
    pub pid: Option<i64>,
    pub claim_token: Option<String>,
    pub claimed_at: i64,
    pub heartbeat_at: Option<i64>,
    pub retry_at: Option<i64>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub session_id: Option<String>,
    pub exit_code: Option<i64>,
    pub error_class: Option<String>,
    pub error: Option<String>,
    pub prompt_sha256: String,
}

pub struct NewClaimedRun<'a> {
    pub run_key: &'a str,
    pub job_id: &'a str,
    pub scheduled_at: i64,
    pub trigger: &'a str,
    pub coalesced_count: i64,
    pub executor: &'a str,
    pub claim_token: &'a str,
    pub claimed_at: i64,
    pub prompt_sha256: &'a str,
}

pub struct NewTerminalRun<'a> {
    pub run_key: &'a str,
    pub job_id: &'a str,
    pub scheduled_at: i64,
    pub trigger: &'a str,
    pub status: &'a str,
    pub coalesced_count: i64,
    pub error_class: Option<&'a str>,
    pub error: Option<&'a str>,
    pub prompt_sha256: &'a str,
    pub now: i64,
}

pub fn open_db(paths: &SchedulePaths) -> Result<Connection> {
    ensure_dirs(paths)?;
    let conn = Connection::open(paths.db_path())
        .with_context(|| format!("open {}", paths.db_path().display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    init_schema(&conn)?;
    Ok(conn)
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS job_state (
  job_id TEXT PRIMARY KEY,
  lifecycle TEXT NOT NULL,
  next_run_at INTEGER,
  last_run_at INTEGER,
  target_session_id TEXT,
  consecutive_failures INTEGER NOT NULL DEFAULT 0,
  pause_reason TEXT,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS runs (
  run_key TEXT PRIMARY KEY,
  job_id TEXT NOT NULL,
  scheduled_at INTEGER NOT NULL,
  trigger TEXT NOT NULL,
  status TEXT NOT NULL,
  attempt INTEGER NOT NULL DEFAULT 1,
  coalesced_count INTEGER NOT NULL DEFAULT 1,
  executor TEXT,
  pid INTEGER,
  claim_token TEXT,
  claimed_at INTEGER NOT NULL,
  heartbeat_at INTEGER,
  retry_at INTEGER,
  started_at INTEGER,
  finished_at INTEGER,
  session_id TEXT,
  exit_code INTEGER,
  error_class TEXT,
  error TEXT,
  prompt_sha256 TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS runs_job_time ON runs(job_id, scheduled_at DESC);

CREATE TABLE IF NOT EXISTS gate_state (
  job_id TEXT PRIMARY KEY,
  status_json TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
"#,
    )?;
    Ok(())
}

fn row_to_state(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobStateRow> {
    Ok(JobStateRow {
        job_id: row.get(0)?,
        lifecycle: row.get(1)?,
        next_run_at: row.get(2)?,
        last_run_at: row.get(3)?,
        target_session_id: row.get(4)?,
        consecutive_failures: row.get(5)?,
        pause_reason: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        run_key: row.get(0)?,
        job_id: row.get(1)?,
        scheduled_at: row.get(2)?,
        trigger: row.get(3)?,
        status: row.get(4)?,
        attempt: row.get(5)?,
        coalesced_count: row.get(6)?,
        executor: row.get(7)?,
        pid: row.get(8)?,
        claim_token: row.get(9)?,
        claimed_at: row.get(10)?,
        heartbeat_at: row.get(11)?,
        retry_at: row.get(12)?,
        started_at: row.get(13)?,
        finished_at: row.get(14)?,
        session_id: row.get(15)?,
        exit_code: row.get(16)?,
        error_class: row.get(17)?,
        error: row.get(18)?,
        prompt_sha256: row.get(19)?,
    })
}

pub fn insert_job_state(
    conn: &Connection,
    job_id: &str,
    lifecycle: &str,
    next_run_at: Option<i64>,
    now: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "INSERT OR IGNORE INTO job_state (job_id, lifecycle, next_run_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
        params![job_id, lifecycle, next_run_at, now],
    )?;
    Ok(changed > 0)
}

pub fn get_job_state(conn: &Connection, job_id: &str) -> Result<Option<JobStateRow>> {
    let sql = format!("SELECT {STATE_COLUMNS} FROM job_state WHERE job_id = ?1");
    let row = conn
        .query_row(&sql, params![job_id], row_to_state)
        .optional()
        .with_context(|| format!("read job_state for {job_id}"))?;
    Ok(row)
}

pub fn set_job_lifecycle(
    conn: &Connection,
    job_id: &str,
    lifecycle: &str,
    pause_reason: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE job_state SET lifecycle = ?2, pause_reason = ?3, updated_at = ?4 WHERE job_id = ?1",
        params![job_id, lifecycle, pause_reason, now],
    )?;
    Ok(())
}

pub fn set_job_next_run(
    conn: &Connection,
    job_id: &str,
    next_run_at: Option<i64>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE job_state SET next_run_at = ?2, updated_at = ?3 WHERE job_id = ?1",
        params![job_id, next_run_at, now],
    )?;
    Ok(())
}

pub fn set_job_target_session(
    conn: &Connection,
    job_id: &str,
    session_id: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE job_state SET target_session_id = ?2, updated_at = ?3 WHERE job_id = ?1",
        params![job_id, session_id, now],
    )?;
    Ok(())
}

pub fn set_job_last_run(
    conn: &Connection,
    job_id: &str,
    last_run_at: Option<i64>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE job_state SET last_run_at = ?2, updated_at = ?3 WHERE job_id = ?1",
        params![job_id, last_run_at, now],
    )?;
    Ok(())
}

pub fn set_consecutive_failures(
    conn: &Connection,
    job_id: &str,
    failures: i64,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE job_state SET consecutive_failures = ?2, updated_at = ?3 WHERE job_id = ?1",
        params![job_id, failures, now],
    )?;
    Ok(())
}

pub fn reset_failures(conn: &Connection, job_id: &str, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE job_state SET consecutive_failures = 0, pause_reason = NULL, updated_at = ?2 WHERE job_id = ?1",
        params![job_id, now],
    )?;
    Ok(())
}

pub fn claim_new_run(conn: &Connection, run: &NewClaimedRun<'_>) -> Result<bool> {
    let changed = conn.execute(
        "INSERT OR IGNORE INTO runs \
         (run_key, job_id, scheduled_at, trigger, status, attempt, coalesced_count, executor, \
          claim_token, claimed_at, heartbeat_at, prompt_sha256) \
         VALUES (?1, ?2, ?3, ?4, 'claimed', 1, ?5, ?6, ?7, ?8, NULL, ?9)",
        params![
            run.run_key,
            run.job_id,
            run.scheduled_at,
            run.trigger,
            run.coalesced_count,
            run.executor,
            run.claim_token,
            run.claimed_at,
            run.prompt_sha256
        ],
    )?;
    Ok(changed > 0)
}

pub fn record_terminal_run(conn: &Connection, run: &NewTerminalRun<'_>) -> Result<bool> {
    let changed = conn.execute(
        "INSERT OR IGNORE INTO runs \
         (run_key, job_id, scheduled_at, trigger, status, attempt, coalesced_count, executor, \
          claim_token, claimed_at, finished_at, error_class, error, prompt_sha256) \
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, NULL, NULL, ?7, ?7, ?8, ?9, ?10)",
        params![
            run.run_key,
            run.job_id,
            run.scheduled_at,
            run.trigger,
            run.status,
            run.coalesced_count,
            run.now,
            run.error_class,
            run.error,
            run.prompt_sha256
        ],
    )?;
    Ok(changed > 0)
}

pub fn get_run(conn: &Connection, run_key: &str) -> Result<Option<RunRow>> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM runs WHERE run_key = ?1");
    let row = conn
        .query_row(&sql, params![run_key], row_to_run)
        .optional()
        .with_context(|| format!("read run {run_key}"))?;
    Ok(row)
}

pub fn mark_run_running(
    conn: &Connection,
    run_key: &str,
    token: &str,
    pid: i64,
    now: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET status = 'running', executor = 'runner', pid = ?3, started_at = ?4, \
         heartbeat_at = ?4 WHERE run_key = ?1 AND claim_token = ?2 AND status = 'claimed'",
        params![run_key, token, pid, now],
    )?;
    Ok(changed > 0)
}

pub fn heartbeat_run(conn: &Connection, run_key: &str, token: &str, now: i64) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET heartbeat_at = ?3 WHERE run_key = ?1 AND claim_token = ?2 AND status IN ('claimed', 'running')",
        params![run_key, token, now],
    )?;
    Ok(changed > 0)
}

pub fn set_run_session_id(
    conn: &Connection,
    run_key: &str,
    token: &str,
    session_id: &str,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET session_id = ?3 WHERE run_key = ?1 AND claim_token = ?2",
        params![run_key, token, session_id],
    )?;
    Ok(changed > 0)
}

pub fn set_run_queued_tui(
    conn: &Connection,
    run_key: &str,
    token: &str,
    _now: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET status = 'queued', executor = 'tui', heartbeat_at = NULL, pid = NULL \
         WHERE run_key = ?1 AND claim_token = ?2 AND status IN ('claimed', 'running')",
        params![run_key, token],
    )?;
    Ok(changed > 0)
}

/// Atomically claim a run queued for TUI execution. The claim token from the
/// original delivery is preserved so the existing terminal/heartbeat helpers
/// keep validating ownership.
pub fn claim_queued_tui_run(
    conn: &Connection,
    run_key: &str,
    pid: i64,
    now: i64,
) -> Result<Option<RunRow>> {
    let changed = conn.execute(
        "UPDATE runs SET status = 'claimed', executor = 'tui', pid = ?2, started_at = ?3, \
         heartbeat_at = ?3 WHERE run_key = ?1 AND status = 'queued'",
        params![run_key, pid, now],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    get_run(conn, run_key)
}

pub fn set_retry_wait(
    conn: &Connection,
    run_key: &str,
    token: &str,
    retry_at: i64,
    error_class: &str,
    error: &str,
    exit_code: Option<i64>,
    _now: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET status = 'retry_wait', retry_at = ?3, error_class = ?4, error = ?5, \
         exit_code = ?6, heartbeat_at = NULL, finished_at = NULL \
         WHERE run_key = ?1 AND claim_token = ?2 AND status IN ('claimed', 'running')",
        params![run_key, token, retry_at, error_class, error, exit_code],
    )?;
    Ok(changed > 0)
}

pub fn mark_run_terminal(
    conn: &Connection,
    run_key: &str,
    token: &str,
    status: &str,
    error_class: Option<&str>,
    error: Option<&str>,
    exit_code: Option<i64>,
    session_id: Option<&str>,
    now: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET status = ?3, error_class = ?4, error = ?5, exit_code = ?6, \
         session_id = COALESCE(?7, session_id), finished_at = ?8, retry_at = NULL \
         WHERE run_key = ?1 AND claim_token = ?2 AND status IN ('claimed', 'running')",
        params![
            run_key,
            token,
            status,
            error_class,
            error,
            exit_code,
            session_id,
            now
        ],
    )?;
    Ok(changed > 0)
}

pub fn mark_queued_missed(
    conn: &Connection,
    run_key: &str,
    reason: &str,
    now: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE runs SET status = 'missed', error_class = ?2, error = ?2, finished_at = ?3 \
         WHERE run_key = ?1 AND status = 'queued'",
        params![run_key, reason, now],
    )?;
    Ok(changed > 0)
}

pub fn promote_due_retries(conn: &Connection, now: i64) -> Result<Vec<RunRow>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE status = 'retry_wait' AND retry_at IS NOT NULL AND retry_at <= ?1 ORDER BY scheduled_at ASC"
    );
    let rows: Vec<RunRow> = {
        let mut stmt = conn.prepare(&sql)?;
        let iter = stmt.query_map(params![now], row_to_run)?;
        let mut out = Vec::new();
        for row in iter {
            out.push(row?);
        }
        out
    };
    let mut promoted = Vec::new();
    for mut row in rows {
        let token = generate_token();
        let changed = conn.execute(
            "UPDATE runs SET status = 'claimed', executor = 'runner', claim_token = ?2, \
             claimed_at = ?3, heartbeat_at = NULL, retry_at = NULL, pid = NULL, started_at = NULL, \
             finished_at = NULL, error_class = NULL, error = NULL, attempt = attempt + 1 \
             WHERE run_key = ?1 AND status = 'retry_wait'",
            params![row.run_key, token, now],
        )?;
        if changed > 0 {
            row.status = "claimed".into();
            row.executor = Some("runner".into());
            row.claim_token = Some(token);
            row.claimed_at = now;
            row.heartbeat_at = None;
            row.retry_at = None;
            row.pid = None;
            row.started_at = None;
            row.finished_at = None;
            row.error_class = None;
            row.error = None;
            row.attempt += 1;
            promoted.push(row);
        }
    }
    Ok(promoted)
}

pub fn list_inflight_runs(conn: &Connection) -> Result<Vec<RunRow>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE status IN ('claimed', 'running') ORDER BY scheduled_at ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let iter = stmt.query_map([], row_to_run)?;
    let mut out = Vec::new();
    for row in iter {
        out.push(row?);
    }
    Ok(out)
}

pub fn list_runs_for_job(conn: &Connection, job_id: &str, limit: usize) -> Result<Vec<RunRow>> {
    let capped = limit.clamp(1, 1000) as i64;
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE job_id = ?1 ORDER BY scheduled_at DESC, run_key DESC LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let iter = stmt.query_map(params![job_id, capped], row_to_run)?;
    let mut out = Vec::new();
    for row in iter {
        out.push(row?);
    }
    Ok(out)
}

pub fn list_queued_runs(conn: &Connection) -> Result<Vec<RunRow>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE status = 'queued' ORDER BY scheduled_at ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let iter = stmt.query_map([], row_to_run)?;
    let mut out = Vec::new();
    for row in iter {
        out.push(row?);
    }
    Ok(out)
}

pub fn job_has_active_run(conn: &Connection, job_id: &str) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE job_id = ?1 AND status IN ('claimed', 'running', 'retry_wait'))",
        params![job_id],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

pub fn another_running_run(conn: &Connection, job_id: &str, run_key: &str) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE job_id = ?1 AND run_key <> ?2 AND status = 'running')",
        params![job_id, run_key],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

pub fn active_runner_count(conn: &Connection) -> Result<i64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM runs WHERE status IN ('claimed', 'running') AND COALESCE(executor, 'runner') = 'runner'",
        [],
        |row| row.get(0),
    )?;
    Ok(count)
}

pub fn delete_job_data(conn: &Connection, job_id: &str) -> Result<()> {
    conn.execute("DELETE FROM runs WHERE job_id = ?1", params![job_id])?;
    conn.execute(
        "DELETE FROM job_state WHERE job_id = ?1",
        params![job_id],
    )?;
    conn.execute(
        "DELETE FROM gate_state WHERE job_id = ?1",
        params![job_id],
    )?;
    Ok(())
}

pub fn gate_state_get(conn: &Connection, job_id: &str) -> Result<Option<String>> {
    let row = conn
        .query_row(
            "SELECT status_json FROM gate_state WHERE job_id = ?1",
            params![job_id],
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("read gate_state for {job_id}"))?;
    Ok(row)
}

pub fn gate_state_put(conn: &Connection, job_id: &str, status_json: &str, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO gate_state (job_id, status_json, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(job_id) DO UPDATE SET status_json = excluded.status_json, updated_at = excluded.updated_at",
        params![job_id, status_json, now],
    )?;
    Ok(())
}

/// Delete runs older than 90 days and keep at most 1000 per job.
pub fn retention_cleanup(conn: &Connection, now: i64) -> Result<usize> {
    let cutoff = now.saturating_sub(RUN_RETENTION_DAYS * 86_400_000);
    let mut deleted = conn.execute(
        "DELETE FROM runs WHERE scheduled_at < ?1",
        params![cutoff],
    )?;
    let job_ids: Vec<String> = {
        let mut stmt = conn.prepare("SELECT DISTINCT job_id FROM runs")?;
        let iter = stmt.query_map([], |row| row.get(0))?;
        let mut out = Vec::new();
        for row in iter {
            out.push(row?);
        }
        out
    };
    for job_id in job_ids {
        deleted += conn.execute(
            "DELETE FROM runs WHERE job_id = ?1 AND run_key NOT IN \
             (SELECT run_key FROM runs WHERE job_id = ?1 ORDER BY scheduled_at DESC, run_key DESC LIMIT ?2)",
            params![job_id, MAX_RUNS_PER_JOB],
        )?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (tempfile::TempDir, SchedulePaths, Connection) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        let conn = open_db(&paths).unwrap();
        (tmp, paths, conn)
    }

    #[test]
    fn claim_is_idempotent_and_heartbeat_requires_token() {
        let (_tmp, _paths, conn) = temp_db();
        let run = NewClaimedRun {
            run_key: "job:1000",
            job_id: "job",
            scheduled_at: 1000,
            trigger: "schedule",
            coalesced_count: 1,
            executor: "runner",
            claim_token: "tok",
            claimed_at: 1000,
            prompt_sha256: "abc",
        };
        assert!(claim_new_run(&conn, &run).unwrap());
        assert!(!claim_new_run(&conn, &run).unwrap());
        assert!(!mark_run_running(&conn, "job:1000", "bad", 42, 1001).unwrap());
        assert!(mark_run_running(&conn, "job:1000", "tok", 42, 1001).unwrap());
        assert!(!mark_run_running(&conn, "job:1000", "tok", 42, 1001).unwrap());
        assert!(!heartbeat_run(&conn, "job:1000", "bad", 2000).unwrap());
        assert!(heartbeat_run(&conn, "job:1000", "tok", 2000).unwrap());
        let row = get_run(&conn, "job:1000").unwrap().unwrap();
        assert_eq!(row.status, "running");
        assert_eq!(row.heartbeat_at, Some(2000));
        assert_eq!(row.pid, Some(42));
    }

    #[test]
    fn retry_promotion_increments_attempt_and_rotates_token() {
        let (_tmp, _paths, conn) = temp_db();
        let run = NewClaimedRun {
            run_key: "job:1000",
            job_id: "job",
            scheduled_at: 1000,
            trigger: "schedule",
            coalesced_count: 1,
            executor: "runner",
            claim_token: "tok1",
            claimed_at: 1000,
            prompt_sha256: "abc",
        };
        claim_new_run(&conn, &run).unwrap();
        mark_run_running(&conn, "job:1000", "tok1", 42, 1001).unwrap();
        assert!(set_retry_wait(&conn, "job:1000", "tok1", 61_000, "agent_failed", "boom", Some(1), 1002).unwrap());
        let row = get_run(&conn, "job:1000").unwrap().unwrap();
        assert_eq!(row.status, "retry_wait");
        assert_eq!(row.attempt, 1);
        assert!(promote_due_retries(&conn, 60_000).unwrap().is_empty());
        let promoted = promote_due_retries(&conn, 61_000).unwrap();
        assert_eq!(promoted.len(), 1);
        let row = get_run(&conn, "job:1000").unwrap().unwrap();
        assert_eq!(row.status, "claimed");
        assert_eq!(row.attempt, 2);
        assert_ne!(row.claim_token.as_deref(), Some("tok1"));
        assert!(row.claim_token.is_some());
    }

    #[test]
    fn terminal_records_are_unique_and_job_state_defaults_draft() {
        let (_tmp, _paths, conn) = temp_db();
        assert!(insert_job_state(&conn, "job", "draft", None, 1000).unwrap());
        assert!(!insert_job_state(&conn, "job", "active", None, 1000).unwrap());
        let state = get_job_state(&conn, "job").unwrap().unwrap();
        assert_eq!(state.lifecycle, "draft");
        let term = NewTerminalRun {
            run_key: "job:1000",
            job_id: "job",
            scheduled_at: 1000,
            trigger: "schedule",
            status: "skipped",
            coalesced_count: 1,
            error_class: Some("missed_window"),
            error: Some("missed_window"),
            prompt_sha256: "abc",
            now: 1000,
        };
        assert!(record_terminal_run(&conn, &term).unwrap());
        assert!(!record_terminal_run(&conn, &term).unwrap());
        assert!(claim_new_run(
            &conn,
            &NewClaimedRun {
                run_key: "job:1000",
                job_id: "job",
                scheduled_at: 1000,
                trigger: "schedule",
                coalesced_count: 1,
                executor: "runner",
                claim_token: "tok",
                claimed_at: 1000,
                prompt_sha256: "abc",
            }
        )
        .unwrap() == false);
    }

    #[test]
    fn gate_state_upserts_and_retention_keeps_newest() {
        let (_tmp, _paths, conn) = temp_db();
        gate_state_put(&conn, "job", "{\"a\":1}", 10).unwrap();
        gate_state_put(&conn, "job", "{\"a\":2}", 20).unwrap();
        assert_eq!(gate_state_get(&conn, "job").unwrap().as_deref(), Some("{\"a\":2}"));

        for i in 0..5 {
            conn.execute(
                "INSERT INTO runs (run_key, job_id, scheduled_at, trigger, status, claimed_at, prompt_sha256) \
                 VALUES (?1, 'job', ?2, 'schedule', 'succeeded', ?2, 'x')",
                params![format!("job:{i}"), i as i64 * 1000],
            )
            .unwrap();
        }
        retention_cleanup(&conn, 5_000).unwrap();
        let runs = list_runs_for_job(&conn, "job", 10).unwrap();
        assert_eq!(runs.len(), 5);
    }
}
