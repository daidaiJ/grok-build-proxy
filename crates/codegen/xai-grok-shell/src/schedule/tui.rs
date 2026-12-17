//! TUI inbox claiming for `delivery.existing` runs.
//!
//! The run-due tick (or supervisor) queues a run and writes an inbox message
//! when the target session is active. The TUI polls that inbox while the
//! anchor session is idle, atomically claims the queued run, runs the same
//! job verification / skill digest / gate steps as headless `schedule exec`,
//! and returns a prepared prompt for the pager to send as a synthetic
//! `scheduler-fired-*` turn.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use serde_json::json;

use super::db::{
    another_running_run, claim_queued_tui_run, get_job_state, get_run, mark_queued_missed, open_db,
    RunRow,
};
use super::engine::{
    classify_error_text, evaluate_exec_gate, finalize_run, finish_run_without_job, heartbeat_once,
    record_run_session, sanitize_component, GateExecDecision, InboxMessage, RunOutcome,
};
use super::job::{
    append_audit, load_job, load_or_create_key, prompt_sha256, resolve_skill_sha256, Delivery, Job,
};
use super::{SchedulePaths, HEARTBEAT_INTERVAL_SECS};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiInboxCandidate {
    pub path: PathBuf,
    pub session_id: String,
    pub message: InboxMessage,
}

#[derive(Debug, Clone)]
pub struct TuiPreparedRun {
    pub job: Job,
    pub run: RunRow,
    pub session_id: String,
    pub prompt: String,
}

impl TuiPreparedRun {
    pub fn job_id(&self) -> &str {
        &self.job.id
    }

    pub fn run_key(&self) -> &str {
        &self.run.run_key
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }
}

#[derive(Debug, Clone)]
pub enum TuiInboxOutcome {
    Ready(TuiPreparedRun),
    Finished,
    Ignored,
}

/// Scan the inbox directories for the given open sessions. Files that cannot
/// be parsed are skipped; candidates are ordered oldest-scheduled first.
pub fn scan_inbox_for_sessions(
    paths: &SchedulePaths,
    session_ids: &[String],
) -> Vec<TuiInboxCandidate> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for session_id in session_ids {
        if !seen.insert(session_id.as_str()) {
            continue;
        }
        let dir = paths.inbox_dir().join(sanitize_component(session_id));
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        files.sort();
        for path in files {
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(message) = serde_json::from_slice::<InboxMessage>(&bytes) else {
                continue;
            };
            out.push(TuiInboxCandidate {
                path,
                session_id: session_id.clone(),
                message,
            });
        }
    }
    out.sort_by(|a, b| {
        a.message
            .scheduled_at_ms
            .cmp(&b.message.scheduled_at_ms)
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// Poll one session's inbox and prepare at most one run for execution.
pub async fn poll_tui_inbox(
    paths: &SchedulePaths,
    session_id: &str,
    now: i64,
) -> Result<TuiInboxOutcome> {
    let candidates = scan_inbox_for_sessions(paths, &[session_id.to_string()]);
    let mut last = TuiInboxOutcome::Ignored;
    for candidate in &candidates {
        match prepare_tui_inbox_claim(paths, candidate, now).await? {
            TuiInboxOutcome::Ready(prepared) => return Ok(TuiInboxOutcome::Ready(prepared)),
            other => last = other,
        }
    }
    Ok(last)
}

/// Validate and claim one inbox candidate.
///
/// A successful claim removes the inbox file, starts the 30s heartbeat loop,
/// and runs job verification, skill digest verification, and the exec gate.
/// Gate skip/failure paths finalize the run and return `Finished`; only a
/// deliverable prompt returns `Ready`.
pub async fn prepare_tui_inbox_claim(
    paths: &SchedulePaths,
    candidate: &TuiInboxCandidate,
    now: i64,
) -> Result<TuiInboxOutcome> {
    let msg = &candidate.message;
    let session_id = candidate.session_id.as_str();
    let pid = i64::from(std::process::id());

    let existing = {
        let conn = open_db(paths)?;
        get_run(&conn, &msg.run_key)?
    };
    let Some(existing) = existing else {
        let _ = fs::remove_file(&candidate.path);
        return Ok(TuiInboxOutcome::Ignored);
    };
    if existing.status != "queued" {
        let _ = fs::remove_file(&candidate.path);
        return Ok(TuiInboxOutcome::Ignored);
    }
    if existing.job_id != msg.job_id
        || existing.scheduled_at != msg.scheduled_at_ms
        || existing.prompt_sha256 != msg.prompt_sha256
        || prompt_sha256(&msg.prompt) != msg.prompt_sha256
    {
        return Ok(TuiInboxOutcome::Ignored);
    }

    let key = load_or_create_key(paths)?;
    let job = match load_job(paths, &key, &msg.job_id) {
        Ok(job) => job,
        Err(err) => {
            let text = format!("{err:#}");
            let error_class = classify_error_text(&text, None);
            let conn = open_db(paths)?;
            let Some(run) = claim_queued_tui_run(&conn, &msg.run_key, pid, now)? else {
                return Ok(TuiInboxOutcome::Ignored);
            };
            drop(conn);
            let _ = fs::remove_file(&candidate.path);
            begin_claimed_tui(paths, &run, session_id);
            let token = run.claim_token.as_deref().unwrap_or("");
            let _ = finish_run_without_job(
                paths,
                &msg.run_key,
                token,
                "failed",
                &error_class,
                &text,
            );
            return Ok(TuiInboxOutcome::Finished);
        }
    };

    let delivery_session = match &job.delivery {
        Delivery::Existing { session_id } => session_id.as_str(),
        _ => "",
    };
    if delivery_session != session_id
        || prompt_sha256(&job.execution.prompt) != existing.prompt_sha256
        || msg.prompt != job.execution.prompt
    {
        return Ok(TuiInboxOutcome::Ignored);
    }

    let max_lateness_ms = job.misfire.max_lateness_seconds.saturating_mul(1000) as i64;
    if now.saturating_sub(msg.scheduled_at_ms) > max_lateness_ms {
        let conn = open_db(paths)?;
        let missed = mark_queued_missed(&conn, &msg.run_key, "inbox_expired", now)?;
        drop(conn);
        if missed {
            let _ = append_audit(
                paths,
                "schedule.run.missed",
                json!({
                    "job_id": job.id,
                    "run_key": msg.run_key,
                    "reason": "inbox_expired",
                }),
            );
            let _ = fs::remove_file(&candidate.path);
            return Ok(TuiInboxOutcome::Finished);
        }
        return Ok(TuiInboxOutcome::Ignored);
    }

    let lifecycle = {
        let conn = open_db(paths)?;
        get_job_state(&conn, &job.id)?.map(|state| state.lifecycle)
    };
    if lifecycle.as_deref() != Some("active") {
        let text = format!(
            "job is not active (lifecycle={})",
            lifecycle.as_deref().unwrap_or("missing")
        );
        let error_class = classify_error_text(&text, None);
        let conn = open_db(paths)?;
        let Some(run) = claim_queued_tui_run(&conn, &msg.run_key, pid, now)? else {
            return Ok(TuiInboxOutcome::Ignored);
        };
        drop(conn);
        let _ = fs::remove_file(&candidate.path);
        begin_claimed_tui(paths, &run, session_id);
        let token = run.claim_token.as_deref().unwrap_or("");
        let _ = finish_run_without_job(
            paths,
            &msg.run_key,
            token,
            "failed",
            &error_class,
            &text,
        );
        return Ok(TuiInboxOutcome::Finished);
    }

    let run = {
        let conn = open_db(paths)?;
        claim_queued_tui_run(&conn, &msg.run_key, pid, now)?
    };
    let Some(run) = run else {
        return Ok(TuiInboxOutcome::Ignored);
    };
    let _ = fs::remove_file(&candidate.path);
    begin_claimed_tui(paths, &run, session_id);

    let busy = {
        let conn = open_db(paths)?;
        another_running_run(&conn, &job.id, &run.run_key)?
    };
    if busy {
        let _ = finalize_run(
            paths,
            &job,
            &run,
            RunOutcome::Failed {
                error_class: "session_busy".into(),
                error: format!("another run is already running for job {}", job.id),
                exit_code: None,
            },
            now,
        );
        return Ok(TuiInboxOutcome::Finished);
    }

    if let Some(skill) = job.execution.skill.as_deref() {
        let cwd = PathBuf::from(&job.execution.cwd);
        let sha_result = resolve_skill_sha256(paths, &cwd, skill);
        let expected = job.execution.skill_sha256.as_deref().unwrap_or("");
        let sha_ok = match &sha_result {
            Ok(sha) => sha.eq_ignore_ascii_case(expected),
            Err(_) => false,
        };
        if !sha_ok {
            let error = match sha_result {
                Ok(sha) => {
                    format!("skill_changed: skill '{skill}' sha256 is {sha}, expected {expected}")
                }
                Err(err) => format!("skill_changed: resolve skill '{skill}': {err:#}"),
            };
            let _ = finalize_run(
                paths,
                &job,
                &run,
                RunOutcome::Failed {
                    error_class: "skill_changed".into(),
                    error,
                    exit_code: None,
                },
                now,
            );
            return Ok(TuiInboxOutcome::Finished);
        }
    }

    let prompt = match evaluate_exec_gate(paths, &job).await {
        Ok(GateExecDecision::Prompt(prompt)) => prompt,
        Ok(GateExecDecision::Skip { reason }) => {
            let _ = finalize_run(
                paths,
                &job,
                &run,
                RunOutcome::Skipped { reason },
                now,
            );
            return Ok(TuiInboxOutcome::Finished);
        }
        Ok(GateExecDecision::Failed { error_class, error }) => {
            let _ = finalize_run(
                paths,
                &job,
                &run,
                RunOutcome::Failed {
                    error_class,
                    error,
                    exit_code: None,
                },
                now,
            );
            return Ok(TuiInboxOutcome::Finished);
        }
        Err(err) => {
            let text = format!("{err:#}");
            let error_class = classify_error_text(&text, None);
            let _ = finalize_run(
                paths,
                &job,
                &run,
                RunOutcome::Failed {
                    error_class,
                    error: text,
                    exit_code: None,
                },
                now,
            );
            return Ok(TuiInboxOutcome::Finished);
        }
    };

    Ok(TuiInboxOutcome::Ready(TuiPreparedRun {
        job,
        run,
        session_id: session_id.to_string(),
        prompt,
    }))
}

/// Record the terminal outcome of a TUI-run scheduled prompt.
pub fn finalize_tui_run(
    paths: &SchedulePaths,
    prepared: &TuiPreparedRun,
    outcome: RunOutcome,
    now: i64,
) -> Result<()> {
    let outcome = match outcome {
        RunOutcome::Succeeded { session_id: None } => RunOutcome::Succeeded {
            session_id: Some(prepared.session_id.clone()),
        },
        other => other,
    };
    finalize_run(paths, &prepared.job, &prepared.run, outcome, now)
}

fn begin_claimed_tui(paths: &SchedulePaths, run: &RunRow, session_id: &str) {
    let token = run.claim_token.clone().unwrap_or_default();
    if !token.is_empty() {
        let _ = record_run_session(paths, &run.run_key, &token, session_id);
        start_tui_heartbeat(paths, &run.run_key, token);
    }
    let _ = append_audit(
        paths,
        "schedule.run.started",
        json!({
            "job_id": run.job_id,
            "run_key": run.run_key,
            "executor": "tui",
            "pid": i64::from(std::process::id()),
        }),
    );
}

fn start_tui_heartbeat(paths: &SchedulePaths, run_key: &str, token: String) {
    let hb_paths = paths.clone();
    let hb_run_key = run_key.to_string();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
        interval.tick().await;
        loop {
            interval.tick().await;
            match heartbeat_once(&hb_paths, &hb_run_key, &token) {
                Ok(true) => {}
                _ => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::db::{
        claim_new_run, get_run, insert_job_state, open_db, set_job_lifecycle, set_run_queued_tui,
        NewClaimedRun,
    };
    use crate::schedule::job::{
        current_owner_id, new_job_id, now_rfc3339, sign_job, write_job_file, Execution, Misfire,
        MisfirePolicy, ScheduleSpec,
    };
    use crate::schedule::{ensure_dirs, write_inbox_message};

    fn base_job(cwd: &std::path::Path, session_id: &str) -> Job {
        Job {
            version: 1,
            id: new_job_id(),
            name: "tui job".into(),
            schedule: ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: now_rfc3339(),
            },
            misfire: Misfire {
                policy: MisfirePolicy::Latest,
                grace_seconds: 300,
                max_lateness_seconds: 86400,
            },
            active_hours: None,
            delivery: Delivery::Existing {
                session_id: session_id.into(),
            },
            execution: Execution {
                kind: "agent".into(),
                gate: None,
                prompt: "do the scheduled thing".into(),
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

    fn save_job(paths: &SchedulePaths, job: &Job) -> Job {
        let key = load_or_create_key(paths).unwrap();
        let mut signed = job.clone();
        sign_job(&mut signed, &key).unwrap();
        write_job_file(paths, &signed).unwrap();
        signed
    }

    fn queue_run(
        paths: &SchedulePaths,
        job: &Job,
        session_id: &str,
        scheduled_at: i64,
        now: i64,
    ) -> TuiInboxCandidate {
        let conn = open_db(paths).unwrap();
        insert_job_state(&conn, &job.id, "active", None, now).unwrap();
        let sha = prompt_sha256(&job.execution.prompt);
        let run_key = format!("{}:{scheduled_at}", job.id);
        let token = "tui-test-token";
        assert!(
            claim_new_run(
                &conn,
                &NewClaimedRun {
                    run_key: &run_key,
                    job_id: &job.id,
                    scheduled_at,
                    trigger: "schedule",
                    coalesced_count: 1,
                    executor: "runner",
                    claim_token: token,
                    claimed_at: now,
                    prompt_sha256: &sha,
                },
            )
            .unwrap()
        );
        assert!(set_run_queued_tui(&conn, &run_key, token, now).unwrap());
        drop(conn);
        let message = InboxMessage {
            job_id: job.id.clone(),
            run_key: run_key.clone(),
            scheduled_at_ms: scheduled_at,
            created_at_ms: now,
            prompt_sha256: sha,
            prompt: job.execution.prompt.clone(),
        };
        let path = write_inbox_message(paths, session_id, &message).unwrap();
        TuiInboxCandidate {
            path,
            session_id: session_id.to_string(),
            message,
        }
    }

    fn fixture() -> (tempfile::TempDir, SchedulePaths, std::path::PathBuf, Job) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let job = base_job(&cwd, "sess-a");
        let job = save_job(&paths, &job);
        (tmp, paths, cwd, job)
    }

    #[test]
    fn scan_inbox_sorts_and_skips_invalid_json() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths::from_home(tmp.path());
        ensure_dirs(&paths).unwrap();
        let msg = |scheduled_at_ms: i64| InboxMessage {
            job_id: "job".into(),
            run_key: format!("job:{scheduled_at_ms}"),
            scheduled_at_ms,
            created_at_ms: 1,
            prompt_sha256: "sha".into(),
            prompt: "body".into(),
        };
        write_inbox_message(&paths, "sess-a", &msg(2000)).unwrap();
        write_inbox_message(&paths, "sess-a", &msg(1000)).unwrap();
        write_inbox_message(&paths, "sess-b", &msg(1500)).unwrap();
        let dir = paths.inbox_dir().join("sess-a");
        fs::write(dir.join("bad.json"), b"not json").unwrap();

        let only_a = scan_inbox_for_sessions(&paths, &["sess-a".into()]);
        assert_eq!(only_a.len(), 2);
        assert_eq!(only_a[0].message.scheduled_at_ms, 1000);
        assert_eq!(only_a[1].message.scheduled_at_ms, 2000);
        assert!(only_a.iter().all(|c| c.session_id == "sess-a"));

        let both = scan_inbox_for_sessions(&paths, &["sess-a".into(), "sess-b".into()]);
        assert_eq!(both.len(), 3);
        assert_eq!(both[0].message.scheduled_at_ms, 1000);
        assert_eq!(both[1].message.scheduled_at_ms, 1500);
        assert_eq!(both[2].message.scheduled_at_ms, 2000);
    }

    #[tokio::test]
    async fn prepared_claim_is_atomic_and_finalize_records_success() {
        let (_tmp, paths, _cwd, job) = fixture();
        let now = crate::schedule::now_ms();
        let scheduled_at = now - 1_000;
        let candidate = queue_run(&paths, &job, "sess-a", scheduled_at, now);
        assert!(candidate.path.exists());

        let prepared = match prepare_tui_inbox_claim(&paths, &candidate, now)
            .await
            .unwrap()
        {
            TuiInboxOutcome::Ready(prepared) => prepared,
            other => panic!("expected Ready, got {other:?}"),
        };
        assert!(!candidate.path.exists());
        assert_eq!(prepared.session_id, "sess-a");
        assert_eq!(prepared.prompt, job.execution.prompt);

        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "claimed");
        assert_eq!(run.executor.as_deref(), Some("tui"));
        assert_eq!(run.pid, Some(i64::from(std::process::id())));
        assert_eq!(run.started_at, Some(now));
        assert_eq!(run.heartbeat_at, Some(now));
        assert_eq!(run.claim_token.as_deref(), Some("tui-test-token"));
        assert_eq!(run.session_id.as_deref(), Some("sess-a"));
        drop(conn);

        let audit = fs::read_to_string(paths.audit_path()).unwrap();
        assert!(audit.contains("schedule.run.started"));
        assert!(audit.contains("\"executor\":\"tui\""));
        assert!(!audit.contains("do the scheduled thing"));

        finalize_tui_run(
            &paths,
            &prepared,
            RunOutcome::Succeeded { session_id: None },
            now + 5,
        )
        .unwrap();
        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "succeeded");
        assert_eq!(run.exit_code, Some(0));
        assert_eq!(run.session_id.as_deref(), Some("sess-a"));
        assert_eq!(run.finished_at, Some(now + 5));
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert_eq!(state.lifecycle, "active");
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(state.last_run_at, Some(now + 5));
        drop(conn);

        // A repeated candidate cannot claim again.
        let again = prepare_tui_inbox_claim(&paths, &candidate, now + 6)
            .await
            .unwrap();
        assert!(matches!(again, TuiInboxOutcome::Ignored));
    }

    #[tokio::test]
    async fn expired_inbox_marks_run_missed_and_removes_file() {
        let (_tmp, paths, _cwd, mut job) = fixture();
        job.misfire.max_lateness_seconds = 10;
        let job = save_job(&paths, &job);
        let now = crate::schedule::now_ms();
        let candidate = queue_run(&paths, &job, "sess-a", now - 20_000, now);
        assert!(candidate.path.exists());

        let outcome = prepare_tui_inbox_claim(&paths, &candidate, now)
            .await
            .unwrap();
        assert!(matches!(outcome, TuiInboxOutcome::Finished));
        assert!(!candidate.path.exists());
        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "missed");
        assert_eq!(run.error_class.as_deref(), Some("inbox_expired"));
    }

    #[tokio::test]
    async fn skill_mismatch_fails_run_and_pauses_job() {
        let (_tmp, paths, cwd, mut job) = fixture();
        job.execution.skill = Some("daily".into());
        job.execution.skill_sha256 = Some("0".repeat(64));
        let skill_dir = cwd.join(".grok").join("skills").join("daily");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), b"actual skill body").unwrap();
        let job = save_job(&paths, &job);
        let now = crate::schedule::now_ms();
        let candidate = queue_run(&paths, &job, "sess-a", now - 1_000, now);

        let outcome = prepare_tui_inbox_claim(&paths, &candidate, now)
            .await
            .unwrap();
        assert!(matches!(outcome, TuiInboxOutcome::Finished));
        assert!(!candidate.path.exists());
        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "failed");
        assert_eq!(run.error_class.as_deref(), Some("skill_changed"));
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert_eq!(state.lifecycle, "failed");
        assert_eq!(state.pause_reason.as_deref(), Some("skill_changed"));
    }

    #[tokio::test]
    async fn inactive_job_claims_then_fails_without_ready() {
        let (_tmp, paths, _cwd, job) = fixture();
        let now = crate::schedule::now_ms();
        let candidate = queue_run(&paths, &job, "sess-a", now - 1_000, now);
        let conn = open_db(&paths).unwrap();
        set_job_lifecycle(&conn, &job.id, "paused", Some("manual"), now).unwrap();
        drop(conn);

        let outcome = prepare_tui_inbox_claim(&paths, &candidate, now)
            .await
            .unwrap();
        assert!(matches!(outcome, TuiInboxOutcome::Finished));
        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "failed");
        assert_eq!(run.executor.as_deref(), Some("tui"));
    }

    #[tokio::test]
    async fn tampered_job_is_claimed_and_failed_signature_invalid() {
        let (_tmp, paths, _cwd, job) = fixture();
        let now = crate::schedule::now_ms();
        let candidate = queue_run(&paths, &job, "sess-a", now - 1_000, now);
        let mut mutated = job.clone();
        mutated.execution.prompt = "tampered prompt".into();
        write_job_file(&paths, &mutated).unwrap();

        let outcome = prepare_tui_inbox_claim(&paths, &candidate, now)
            .await
            .unwrap();
        assert!(matches!(outcome, TuiInboxOutcome::Finished));
        assert!(!candidate.path.exists());
        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "failed");
        assert_eq!(run.error_class.as_deref(), Some("signature_invalid"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn quiet_gate_skip_finalizes_run_without_ready() {
        let (_tmp, paths, _cwd, mut job) = fixture();
        job.execution.gate = Some("true".into());
        let job = save_job(&paths, &job);
        let now = crate::schedule::now_ms();
        let candidate = queue_run(&paths, &job, "sess-a", now - 1_000, now);

        let outcome = poll_tui_inbox(&paths, "sess-a", now).await.unwrap();
        assert!(matches!(outcome, TuiInboxOutcome::Finished));
        assert!(!candidate.path.exists());
        let conn = open_db(&paths).unwrap();
        let run = get_run(&conn, &candidate.message.run_key).unwrap().unwrap();
        assert_eq!(run.status, "skipped");
        assert_eq!(run.error_class.as_deref(), Some("gate_quiet"));
        let state = get_job_state(&conn, &job.id).unwrap().unwrap();
        assert_eq!(state.consecutive_failures, 0);
    }
}
