//! `grok schedule`: host scheduled jobs (Tier B).

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::headless::{HeadlessOptions, HeadlessPrompt, OutputFormat};
use xai_grok_shell::schedule::{
    append_audit, begin_exec, claim_new_run, classify_error_text, count_job_files,
    current_exe_path, current_owner_id, default_max_attempts, default_timeout_seconds,
    delete_job_data, describe_schedule, evaluate_exec_gate, finalize_run,
    finish_run_without_job, forecast_occurrences, format_duration_seconds, format_ms_rfc3339,
    generate_token, get_job_state, get_run, heartbeat_once, insert_job_state, install_timer,
    job_has_active_run, list_inbox, list_job_entries, list_queued_runs, list_runs_for_job,
    load_job, load_or_create_key, new_job_id, next_after_with_active, now_ms, now_rfc3339,
    open_db, parse_active_hours_arg, parse_duration_seconds, parse_hhmm, preflight_job,
    prompt_sha256, read_last_tick, record_run_session, rekey_all, remove_inbox_for_job,
    reset_failures, resolve_at_rfc3339, resolve_exec_session, resolve_skill_sha256,
    resolve_timezone_for_calendar, run_due, run_supervisor, set_job_lifecycle, set_job_next_run,
    sign_job, spawn_supervisor, timer_spec, uninstall_timer, validate_job_for_create,
    validate_schedule_for_create, validate_job_schema, write_job_file, Delivery, Execution,
    GateExecDecision, Job,
    JobStateRow, Misfire, MisfirePolicy, NewClaimedRun, RunOutcome, RunRow, SchedulePaths,
    ScheduleSpec, DEFAULT_ONCE_MAX_LATENESS_SECONDS, DEFAULT_RECURRING_MAX_LATENESS_SECONDS,
    HEARTBEAT_INTERVAL_SECS, MAX_HOST_JOBS, TIMER_STALE_MS,
};

#[derive(Debug, Clone, Args)]
pub struct ScheduleArgs {
    #[command(subcommand)]
    command: ScheduleCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum ScheduleCommand {
    /// Create a scheduled job (requires an interactive terminal)
    Add(AddArgs),
    /// List scheduled jobs
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show one scheduled job
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Edit a scheduled job (requires an interactive terminal)
    Edit(EditArgs),
    /// Pause future triggers for a job
    Pause { id: String },
    /// Resume a job
    Resume { id: String },
    /// Run a job immediately
    RunNow {
        id: String,
        #[arg(long)]
        foreground: bool,
    },
    /// Show run records for a job
    Records(RecordsArgs),
    /// Remove a job and its run history
    Remove { id: String },
    /// Install the per-user timer (requires an interactive terminal)
    InstallTimer,
    /// Uninstall the per-user timer (jobs are kept)
    UninstallTimer,
    /// Show timer health and job status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Rotate the signing key and re-sign every job
    Rekey,
    /// Internal: run one scheduler tick
    #[command(hide = true)]
    RunDue,
    /// Internal: supervise one claimed run
    #[command(hide = true)]
    Supervise(SuperviseArgs),
    /// Internal: execute one claimed run in headless mode
    #[command(hide = true)]
    Exec(SuperviseArgs),
}

#[derive(Debug, Clone, Args)]
struct RecordsArgs {
    id: String,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long, default_value_t = 0)]
    offset: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Args)]
struct SuperviseArgs {
    #[arg(long)]
    job: String,
    #[arg(long = "run-key")]
    run_key: String,
    #[arg(long)]
    token: String,
}

#[derive(Debug, Clone, Args)]
struct AddArgs {
    #[arg(long, value_name = "NAME")]
    name: String,
    #[arg(long)]
    every: Option<String>,
    #[arg(long)]
    daily: Option<String>,
    #[arg(long)]
    weekdays: Option<String>,
    #[arg(long)]
    at: Option<String>,
    #[arg(long)]
    cron: Option<String>,
    #[arg(long)]
    timezone: Option<String>,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long)]
    prompt_file: Option<PathBuf>,
    #[arg(long)]
    gate: Option<String>,
    #[arg(long)]
    gate_file: Option<PathBuf>,
    #[arg(long)]
    skill: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long, default_value = "workspace-write")]
    permission_profile: String,
    #[arg(long)]
    allow: Vec<String>,
    #[arg(long)]
    deliver: Option<String>,
    #[arg(long = "catch-up")]
    catch_up: Option<String>,
    #[arg(long)]
    max_lateness: Option<String>,
    #[arg(long)]
    grace: Option<String>,
    #[arg(long)]
    active_hours: Option<String>,
    #[arg(long)]
    timeout: Option<String>,
    #[arg(long)]
    attempts: Option<u32>,
    #[arg(long)]
    yes: bool,
}

#[derive(Debug, Clone, Args)]
struct EditArgs {
    id: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    every: Option<String>,
    #[arg(long)]
    daily: Option<String>,
    #[arg(long)]
    weekdays: Option<String>,
    #[arg(long)]
    at: Option<String>,
    #[arg(long)]
    cron: Option<String>,
    #[arg(long)]
    timezone: Option<String>,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long)]
    prompt_file: Option<PathBuf>,
    #[arg(long)]
    gate: Option<String>,
    #[arg(long)]
    gate_file: Option<PathBuf>,
    #[arg(long)]
    clear_gate: bool,
    #[arg(long)]
    skill: Option<String>,
    #[arg(long)]
    clear_skill: bool,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    permission_profile: Option<String>,
    #[arg(long)]
    allow: Vec<String>,
    #[arg(long)]
    clear_allow: bool,
    #[arg(long)]
    deliver: Option<String>,
    #[arg(long = "catch-up")]
    catch_up: Option<String>,
    #[arg(long)]
    max_lateness: Option<String>,
    #[arg(long)]
    grace: Option<String>,
    #[arg(long)]
    active_hours: Option<String>,
    #[arg(long)]
    clear_active_hours: bool,
    #[arg(long)]
    timeout: Option<String>,
    #[arg(long)]
    attempts: Option<u32>,
}

pub async fn run(args: ScheduleArgs) -> Result<()> {
    let paths = SchedulePaths::current();
    match args.command {
        ScheduleCommand::Add(add_args) => cmd_add(&paths, add_args),
        ScheduleCommand::List { json } => cmd_list(&paths, json),
        ScheduleCommand::Show { id, json } => cmd_show(&paths, &id, json),
        ScheduleCommand::Edit(edit_args) => cmd_edit(&paths, edit_args),
        ScheduleCommand::Pause { id } => cmd_pause(&paths, &id),
        ScheduleCommand::Resume { id } => cmd_resume(&paths, &id),
        ScheduleCommand::RunNow { id, foreground } => {
            cmd_run_now(&paths, &id, foreground).await
        }
        ScheduleCommand::Records(records_args) => cmd_records(&paths, records_args),
        ScheduleCommand::Remove { id } => cmd_remove(&paths, &id),
        ScheduleCommand::InstallTimer => cmd_install_timer(&paths),
        ScheduleCommand::UninstallTimer => cmd_uninstall_timer(&paths),
        ScheduleCommand::Status { json } => cmd_status(&paths, json),
        ScheduleCommand::Rekey => cmd_rekey(&paths),
        ScheduleCommand::RunDue => cmd_run_due(&paths),
        ScheduleCommand::Supervise(args) => cmd_supervise(&paths, args).await,
        ScheduleCommand::Exec(args) => cmd_exec(&paths, args).await,
    }
}

fn require_tty(is_tty: bool, operation: &str) -> Result<()> {
    if !is_tty {
        bail!("`schedule {operation}` requires an interactive terminal (stdin is not a TTY)");
    }
    Ok(())
}

fn confirm(prompt: &str) -> Result<bool> {
    print!("{prompt} [y/N] ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let read = io::stdin().lock().read_line(&mut line)?;
    if read == 0 {
        return Ok(false);
    }
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

fn resolve_prompt(prompt: &Option<String>, prompt_file: &Option<PathBuf>) -> Result<Option<String>> {
    match (prompt, prompt_file) {
        (Some(_), Some(_)) => bail!("--prompt and --prompt-file are mutually exclusive"),
        (Some(text), None) => Ok(Some(text.clone())),
        (None, Some(path)) => Ok(Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("read prompt file {}", path.display()))?,
        )),
        (None, None) => Ok(None),
    }
}

fn resolve_gate(gate: &Option<String>, gate_file: &Option<PathBuf>) -> Result<Option<String>> {
    match (gate, gate_file) {
        (Some(_), Some(_)) => bail!("--gate and --gate-file are mutually exclusive"),
        (Some(command), None) => Ok(Some(command.clone())),
        (None, Some(path)) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("read gate file {}", path.display()))?;
            Ok(Some(text.trim_end_matches(['\r', '\n']).to_string()))
        }
        (None, None) => Ok(None),
    }
}

fn resolve_cwd(cwd: Option<&Path>) -> Result<String> {
    let raw = match cwd {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().context("resolve current directory")?,
    };
    let canonical = dunce::canonicalize(&raw)
        .with_context(|| format!("cwd does not exist: {}", raw.display()))?;
    if !canonical.is_dir() {
        bail!("cwd is not a directory: {}", canonical.display());
    }
    Ok(canonical.to_string_lossy().to_string())
}

fn parse_catch_up(value: Option<&str>) -> Result<Option<MisfirePolicy>> {
    let Some(raw) = value else {
        return Ok(None);
    };
    match raw.trim() {
        "latest" => Ok(Some(MisfirePolicy::Latest)),
        "skip" => Ok(Some(MisfirePolicy::Skip)),
        other => bail!("--catch-up must be 'latest' or 'skip' (got '{other}')"),
    }
}

fn parse_delivery(spec: &str) -> Result<Delivery> {
    let raw = spec.trim();
    if raw.is_empty() {
        bail!("--deliver must not be empty");
    }
    if let Some(rest) = raw.strip_prefix("existing:") {
        let sid = rest.trim();
        if sid.is_empty() {
            bail!("--deliver existing:<session-id> requires a session id");
        }
        return Ok(Delivery::Existing {
            session_id: sid.to_string(),
        });
    }
    let lower = raw.to_ascii_lowercase();
    if lower == "new_once" || lower == "new-once" {
        return Ok(Delivery::NewOnce);
    }
    let rest = lower
        .strip_prefix("new_each")
        .or_else(|| lower.strip_prefix("new-each"));
    if let Some(rest) = rest {
        if rest.is_empty() {
            return Ok(Delivery::NewEach {
            keep_sessions: Some(3),
            });
        }
        let Some(rest) = rest.strip_prefix(':') else {
            bail!("invalid --deliver '{spec}'");
        };
        let rest = rest.trim();
        if rest.is_empty() {
            return Ok(Delivery::NewEach {
            keep_sessions: Some(3),
            });
        }
        if rest == "null" || rest == "keep=null" {
            return Ok(Delivery::NewEach { keep_sessions: None });
        }
        let Some(value) = rest.strip_prefix("keep=") else {
            bail!("invalid --deliver '{spec}'");
        };
        let keep: u32 = value
            .parse()
            .with_context(|| format!("invalid keep value in --deliver '{spec}'"))?;
        return Ok(Delivery::NewEach {
            keep_sessions: Some(keep),
        });
    }
    bail!("invalid --deliver '{spec}' (use existing:<session-id>, new_once, or new-each:keep=N)")
}

fn schedule_from_flags(
    every: &Option<String>,
    daily: &Option<String>,
    weekdays: &Option<String>,
    at: &Option<String>,
    cron: &Option<String>,
    timezone: Option<&str>,
    fallback_timezone: Option<&str>,
    now: i64,
) -> Result<Option<ScheduleSpec>> {
    let mut selected = 0usize;
    if every.is_some() {
        selected += 1;
    }
    if daily.is_some() {
        selected += 1;
    }
    if weekdays.is_some() {
        selected += 1;
    }
    if at.is_some() {
        selected += 1;
    }
    if cron.is_some() {
        selected += 1;
    }
    if selected > 1 {
        bail!("specify only one of --every, --daily, --weekdays, --at, --cron");
    }
    let tz_for_calendar = |explicit: Option<&str>| -> Result<String> {
        if let Some(name) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            resolve_timezone_for_calendar(Some(name))?;
            return Ok(name.to_string());
        }
        if let Some(name) = fallback_timezone.map(str::trim).filter(|s| !s.is_empty()) {
            resolve_timezone_for_calendar(Some(name))?;
            return Ok(name.to_string());
        }
        resolve_timezone_for_calendar(None)
    };
    if let Some(raw) = every {
        let seconds = parse_duration_seconds(raw)?;
        let every_seconds = i64::try_from(seconds)
            .map_err(|_| anyhow!("duration '{raw}' is too large"))?;
        return Ok(Some(ScheduleSpec::Interval {
            every_seconds,
            anchor_at: format_ms_rfc3339(now),
        }));
    }
    if let Some(raw) = daily {
        let minutes = parse_hhmm(raw)?;
        let tz = tz_for_calendar(timezone)?;
        return Ok(Some(ScheduleSpec::Calendar {
            cron: format!("{} {} * * *", minutes % 60, minutes / 60),
            timezone: tz,
        }));
    }
    if let Some(raw) = weekdays {
        let minutes = parse_hhmm(raw)?;
        let tz = tz_for_calendar(timezone)?;
        return Ok(Some(ScheduleSpec::Calendar {
            cron: format!("{} {} * * 1-5", minutes % 60, minutes / 60),
            timezone: tz,
        }));
    }
    if let Some(raw) = at {
        let at_value = resolve_at_rfc3339(raw, timezone.or(fallback_timezone))?;
        return Ok(Some(ScheduleSpec::Once { at: at_value }));
    }
    if let Some(raw) = cron {
        let tz = tz_for_calendar(timezone)?;
        return Ok(Some(ScheduleSpec::Calendar {
            cron: raw.trim().to_string(),
            timezone: tz,
        }));
    }
    Ok(None)
}

fn delivery_description(delivery: &Delivery) -> String {
    match delivery {
        Delivery::Existing { session_id } => format!("existing session {session_id}"),
        Delivery::NewOnce => "new_once".to_string(),
        Delivery::NewEach { keep_sessions } => match keep_sessions {
            Some(keep) => format!("new_each (keep={keep})"),
            None => "new_each (keep=null)".to_string(),
        },
    }
}

fn print_job_details(job: &Job, state: Option<&JobStateRow>, now: i64) -> Result<()> {
    println!("Job: {} ({})", job.name, job.id);
    println!("  schedule: {}", describe_schedule(&job.schedule));
    if let Ok(nexts) = forecast_occurrences(&job.schedule, job.active_hours.as_ref(), now, 3) {
        let list: Vec<String> = nexts.iter().map(|ms| format_ms_rfc3339(*ms)).collect();
        println!("  next 3: {}", list.join(", "));
    }
    println!("  delivery: {}", delivery_description(&job.delivery));
    println!("  cwd: {}", job.execution.cwd);
    println!(
        "  prompt ({} bytes): {}",
        job.execution.prompt.len(),
        job.execution.prompt
    );
    println!(
        "  model: {}",
        job.execution.model.as_deref().unwrap_or("(default)")
    );
    println!(
        "  permission_profile: {}",
        job.execution.permission_profile
    );
    if job.execution.allow_rules.is_empty() {
        println!("  allow rules: (none)");
    } else {
        println!("  allow rules:");
        for rule in &job.execution.allow_rules {
            println!("    - {rule}");
        }
    }
    println!(
        "  timeout: {}s  max_attempts: {}",
        job.execution.timeout_seconds, job.execution.max_attempts
    );
    println!(
        "  misfire: policy={:?} grace={}s max_lateness={}s",
        job.misfire.policy,
        job.misfire.grace_seconds,
        job.misfire.max_lateness_seconds
    );
    if let Some(hours) = &job.active_hours {
        println!(
            "  active_hours: {}-{} ({})",
            hours.start, hours.end, hours.timezone
        );
    }
    if let Some(skill) = &job.execution.skill {
        println!(
            "  skill: {} (sha256 {})",
            skill,
            job.execution.skill_sha256.as_deref().unwrap_or("(missing)")
        );
    }
    if let Some(gate) = &job.execution.gate {
        println!("  gate: {gate}");
    }
    if let Some(state) = state {
        println!(
            "  state: lifecycle={} next={} last={} consecutive_failures={}{}",
            state.lifecycle,
            state
                .next_run_at
                .map(format_ms_rfc3339)
                .unwrap_or_else(|| "(none)".to_string()),
            state
                .last_run_at
                .map(format_ms_rfc3339)
                .unwrap_or_else(|| "(none)".to_string()),
            state.consecutive_failures,
            state
                .pause_reason
                .as_deref()
                .map(|reason| format!(" pause_reason={reason}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn resolved_skill(
    paths: &SchedulePaths,
    cwd: &str,
    skill: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    match skill {
        Some(name) => {
            let sha = resolve_skill_sha256(paths, Path::new(cwd), name)
                .with_context(|| format!("resolve skill '{name}'"))?;
            Ok((Some(name.to_string()), Some(sha)))
        }
        None => Ok((None, None)),
    }
}

fn cmd_add(paths: &SchedulePaths, args: AddArgs) -> Result<()> {
    require_tty(io::stdin().is_terminal(), "add")?;
    let now = now_ms();
    let schedule = schedule_from_flags(
        &args.every,
        &args.daily,
        &args.weekdays,
        &args.at,
        &args.cron,
        args.timezone.as_deref(),
        None,
        now,
    )?
    .ok_or_else(|| anyhow!("one of --every --daily --weekdays --at --cron is required"))?;
    let prompt = resolve_prompt(&args.prompt, &args.prompt_file)?
        .ok_or_else(|| anyhow!("--prompt or --prompt-file is required"))?;
    let gate = resolve_gate(&args.gate, &args.gate_file)?;
    if let Some(gate_command) = &gate {
        if let Some(err) = xai_grok_tools::implementations::grok_build::scheduler::gate::gate_command_error(gate_command) {
            bail!("gate is invalid: {err}");
        }
    }
    let cwd = resolve_cwd(args.cwd.as_deref())?;
    let (skill, skill_sha256) = resolved_skill(paths, &cwd, args.skill.as_deref())?;
    let delivery = match args.deliver.as_deref() {
        Some(spec) => parse_delivery(spec)?,
        None => Delivery::NewEach {
            keep_sessions: Some(3),
        },
    };
    let mut misfire = if schedule.is_once() {
        Misfire::once_default()
    } else {
        Misfire::default()
    };
    if let Some(policy) = parse_catch_up(args.catch_up.as_deref())? {
        misfire.policy = policy;
    }
    if let Some(raw) = args.max_lateness.as_deref() {
        misfire.max_lateness_seconds = parse_duration_seconds(raw)?;
    }
    if let Some(raw) = args.grace.as_deref() {
        misfire.grace_seconds = parse_duration_seconds(raw)?;
    }
    let active_hours = match args.active_hours.as_deref() {
        Some(raw) => Some(parse_active_hours_arg(raw, args.timezone.as_deref())?),
        None => None,
    };
    let timeout_seconds = match args.timeout.as_deref() {
        Some(raw) => parse_duration_seconds(raw)?,
        None => default_timeout_seconds(),
    };
    let max_attempts = args.attempts.unwrap_or_else(default_max_attempts);
    let job = Job {
        version: 1,
        id: new_job_id(),
        name: args.name.trim().to_string(),
        schedule,
        misfire,
        active_hours,
        delivery,
        execution: Execution {
            kind: "agent".to_string(),
            gate,
            prompt,
            skill,
            skill_sha256,
            cwd,
            model: args.model,
            permission_profile: args.permission_profile.trim().to_string(),
            allow_rules: args.allow,
            timeout_seconds,
            max_attempts,
        },
        created_at: now_rfc3339(),
        created_by: current_owner_id(),
        signature: None,
    };
    validate_job_for_create(&job, now)?;
    if count_job_files(paths)? >= MAX_HOST_JOBS {
        bail!("host job limit reached ({MAX_HOST_JOBS}); remove a job before adding another");
    }

    let exe = current_exe_path()?;
    let report = preflight_job(paths, &job, &exe, now);
    if !report.ok() {
        let key = load_or_create_key(paths)?;
        let mut signed = job.clone();
        sign_job(&mut signed, &key)?;
        write_job_file(paths, &signed)?;
        let conn = open_db(paths)?;
        let _ = insert_job_state(&conn, &job.id, "draft", None, now);
        let _ = set_job_lifecycle(&conn, &job.id, "draft", Some("preflight_failed"), now);
        let _ = append_audit(
            paths,
            "schedule.job.created",
            json!({
                "job_id": job.id,
                "name": job.name,
                "schedule_kind": job.schedule.kind(),
                "delivery_target": job.delivery.target_kind(),
                "actor": "cli",
                "prompt_sha256": prompt_sha256(&job.execution.prompt),
                "draft": true,
                "preflight_failed": true,
            }),
        );
        eprintln!("Preflight failed for {} ({}):", job.name, job.id);
        for error in &report.errors {
            eprintln!("  - {error}");
        }
        for warning in &report.warnings {
            eprintln!("  ! {warning}");
        }
        bail!("preflight failed; job kept as draft with pause_reason=preflight_failed");
    }
    print_job_details(&job, None, now)?;
    if let Some(gate_command) = &job.execution.gate {
        println!();
        println!("Gate command:");
        println!("  {gate_command}");
        if !confirm("Confirm this gate command?")? {
            println!("Aborted; no job was written.");
            return Ok(());
        }
    }
    let install = if args.yes {
        true
    } else {
        confirm("Install timer now?")?
    };
    let key = load_or_create_key(paths)?;
    let mut signed = job.clone();
    sign_job(&mut signed, &key)?;
    write_job_file(paths, &signed)?;
    {
        let conn = open_db(paths)?;
        insert_job_state(&conn, &job.id, "draft", None, now)?;
    }
    append_audit(
        paths,
        "schedule.job.created",
        json!({
            "job_id": job.id,
            "name": job.name,
            "schedule_kind": job.schedule.kind(),
            "delivery_target": job.delivery.target_kind(),
            "actor": "cli",
            "prompt_sha256": prompt_sha256(&job.execution.prompt),
        }),
    )?;
    if install {
        match install_timer(paths, &exe) {
            Ok(spec) => {
                let next = next_after_with_active(&job.schedule, job.active_hours.as_ref(), now)?;
                let conn = open_db(paths)?;
                set_job_lifecycle(&conn, &job.id, "active", None, now)?;
                set_job_next_run(&conn, &job.id, next, now)?;
                append_audit(
                    paths,
                    "schedule.timer.installed",
                    json!({
                        "platform": spec.platform,
                        "task_name": spec.task_name,
                    }),
                )?;
                println!("Timer installed ({}): {}", spec.platform, spec.task_name);
                println!(
                    "Job {} is active; next run: {}",
                    job.id,
                    next.map(format_ms_rfc3339)
                        .unwrap_or_else(|| "none".to_string())
                );
            }
            Err(e) => {
                let conn = open_db(paths)?;
                let _ = set_job_lifecycle(&conn, &job.id, "draft", Some("timer_install_failed"), now);
                return Err(e).context("install timer failed; job saved as draft");
            }
        }
    } else {
        println!("Saved as draft: {}", job.id);
    }
    println!("Job id: {}", job.id);
    Ok(())
}

fn cmd_edit(paths: &SchedulePaths, args: EditArgs) -> Result<()> {
    require_tty(io::stdin().is_terminal(), "edit")?;
    let now = now_ms();
    let key = load_or_create_key(paths)?;
    let mut job = load_job(paths, &key, &args.id)?;
    let conn = open_db(paths)?;
    let state = get_job_state(&conn, &job.id)?;
    let mut changed: Vec<String> = Vec::new();
    let mut schedule_changed = false;
    let mut active_hours_changed = false;
    let mut prompt_changed = false;
    let mut gate_changed = false;
    if let Some(name) = args.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            bail!("--name must not be empty");
        }
        if job.name != trimmed {
            job.name = trimmed.to_string();
            changed.push("name".to_string());
        }
    }
    let fallback_tz = match &job.schedule {
        ScheduleSpec::Calendar { timezone, .. } => Some(timezone.clone()),
        _ => None,
    };
    if let Some(spec) = schedule_from_flags(
        &args.every,
        &args.daily,
        &args.weekdays,
        &args.at,
        &args.cron,
        args.timezone.as_deref(),
        fallback_tz.as_deref(),
        now,
    )? {
        if job.schedule != spec {
            job.schedule = spec;
            changed.push("schedule".to_string());
            schedule_changed = true;
        }
    }
    if let Some(catch_up) = parse_catch_up(args.catch_up.as_deref())? {
        if job.misfire.policy != catch_up {
            job.misfire.policy = catch_up;
            changed.push("misfire_policy".to_string());
        }
    }
    if let Some(raw) = args.max_lateness.as_deref() {
        let value = parse_duration_seconds(raw)?;
        if job.misfire.max_lateness_seconds != value {
            job.misfire.max_lateness_seconds = value;
            changed.push("max_lateness_seconds".to_string());
        }
    }
    if let Some(raw) = args.grace.as_deref() {
        let value = parse_duration_seconds(raw)?;
        if job.misfire.grace_seconds != value {
            job.misfire.grace_seconds = value;
            changed.push("grace_seconds".to_string());
        }
    }
    if args.clear_active_hours && args.active_hours.is_some() {
        bail!("--clear-active-hours and --active-hours are mutually exclusive");
    }
    if args.clear_active_hours {
        if job.active_hours.is_some() {
            job.active_hours = None;
            changed.push("active_hours".to_string());
            active_hours_changed = true;
        }
    } else if let Some(raw) = args.active_hours.as_deref() {
        let tz_fallback = args
            .timezone
            .clone()
            .or_else(|| job.active_hours.as_ref().map(|hours| hours.timezone.clone()))
            .or(fallback_tz.clone());
        let hours = parse_active_hours_arg(raw, tz_fallback.as_deref())?;
        if job.active_hours.as_ref() != Some(&hours) {
            job.active_hours = Some(hours);
            changed.push("active_hours".to_string());
            active_hours_changed = true;
        }
    }
    if let Some(prompt) = resolve_prompt(&args.prompt, &args.prompt_file)? {
        if job.execution.prompt != prompt {
            job.execution.prompt = prompt;
            prompt_changed = true;
            changed.push("prompt".to_string());
        }
    }
    if args.clear_gate && (args.gate.is_some() || args.gate_file.is_some()) {
        bail!("--clear-gate and --gate/--gate-file are mutually exclusive");
    }
    if args.clear_gate {
        if job.execution.gate.take().is_some() {
            gate_changed = true;
            changed.push("gate".to_string());
        }
    } else if let Some(gate_command) = resolve_gate(&args.gate, &args.gate_file)? {
        if let Some(err) =
            xai_grok_tools::implementations::grok_build::scheduler::gate::gate_command_error(&gate_command)
        {
            bail!("gate is invalid: {err}");
        }
        if job.execution.gate.as_deref() != Some(gate_command.as_str()) {
            job.execution.gate = Some(gate_command);
            gate_changed = true;
            changed.push("gate".to_string());
        }
    }
    let mut cwd_changed = false;
    if let Some(cwd_arg) = args.cwd.as_deref() {
        let cwd = resolve_cwd(Some(cwd_arg))?;
        if job.execution.cwd != cwd {
            job.execution.cwd = cwd;
            cwd_changed = true;
            changed.push("cwd".to_string());
        }
    }
    if args.clear_skill && args.skill.is_some() {
        bail!("--clear-skill and --skill are mutually exclusive");
    }
    if args.clear_skill {
        if job.execution.skill.is_some() || job.execution.skill_sha256.is_some() {
            job.execution.skill = None;
            job.execution.skill_sha256 = None;
            changed.push("skill".to_string());
        }
    } else if let Some(name) = args.skill.as_deref() {
        let sha = resolve_skill_sha256(paths, Path::new(&job.execution.cwd), name)
            .with_context(|| format!("resolve skill '{name}'"))?;
        if job.execution.skill.as_deref() != Some(name)
            || job.execution.skill_sha256.as_deref() != Some(sha.as_str())
        {
            job.execution.skill = Some(name.to_string());
            job.execution.skill_sha256 = Some(sha);
            changed.push("skill".to_string());
        }
    } else if cwd_changed {
        if let Some(name) = job.execution.skill.clone() {
            let sha = resolve_skill_sha256(paths, Path::new(&job.execution.cwd), &name)
                .with_context(|| format!("resolve skill '{name}'"))?;
            if job.execution.skill_sha256.as_deref() != Some(sha.as_str()) {
                job.execution.skill_sha256 = Some(sha);
                changed.push("skill_sha256".to_string());
            }
        }
    }
    if let Some(model) = args.model {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            bail!("--model must not be empty");
        }
        if job.execution.model.as_deref() != Some(trimmed) {
            job.execution.model = Some(trimmed.to_string());
            changed.push("model".to_string());
        }
    }
    if let Some(profile) = args.permission_profile {
        let profile = profile.trim();
        if job.execution.permission_profile != profile {
            job.execution.permission_profile = profile.to_string();
            changed.push("permission_profile".to_string());
        }
    }
    if args.clear_allow && !args.allow.is_empty() {
        bail!("--clear-allow and --allow are mutually exclusive");
    }
    if args.clear_allow {
        if !job.execution.allow_rules.is_empty() {
            job.execution.allow_rules.clear();
            changed.push("allow_rules".to_string());
        }
    } else if !args.allow.is_empty() && job.execution.allow_rules != args.allow {
        job.execution.allow_rules = args.allow;
        changed.push("allow_rules".to_string());
    }
    if let Some(spec) = args.deliver.as_deref() {
        let delivery = parse_delivery(spec)?;
        if job.delivery != delivery {
            job.delivery = delivery;
            changed.push("delivery".to_string());
        }
    }
    if let Some(raw) = args.timeout.as_deref() {
        let timeout_seconds = parse_duration_seconds(raw)?;
        if job.execution.timeout_seconds != timeout_seconds {
            job.execution.timeout_seconds = timeout_seconds;
            changed.push("timeout_seconds".to_string());
        }
    }
    if let Some(attempts) = args.attempts {
        if job.execution.max_attempts != attempts {
            job.execution.max_attempts = attempts;
            changed.push("max_attempts".to_string());
        }
    }
    validate_job_schema(&job)?;
    if schedule_changed {
        validate_schedule_for_create(&job.schedule, job.active_hours.as_ref(), now)
            .with_context(|| format!("invalid schedule for job {}", job.id))?;
    }
    if gate_changed {
        println!("Gate command change:");
        match &job.execution.gate {
            Some(command) => println!("  {command}"),
            None => println!("  (cleared)"),
        }
        if !confirm("Confirm this gate change?")? {
            println!("Aborted; no changes written.");
            return Ok(());
        }
    }
    let mut signed = job.clone();
    sign_job(&mut signed, &key)?;
    write_job_file(paths, &signed)?;
    if let Some(current_state) = &state {
        if prompt_changed {
            reset_failures(&conn, &job.id, now)?;
        }
        if current_state.lifecycle == "active" && (schedule_changed || active_hours_changed) {
            let next = next_after_with_active(&job.schedule, job.active_hours.as_ref(), now)?;
            set_job_next_run(&conn, &job.id, next, now)?;
        }
    } else {
        insert_job_state(&conn, &job.id, "draft", None, now)?;
    }
    append_audit(
        paths,
        "schedule.job.edited",
        json!({
            "job_id": job.id,
            "changed_fields": changed,
            "actor": "cli",
        }),
    )?;
    if changed.is_empty() {
        println!("No changes for job {} ({})", job.id, job.name);
    } else {
        println!("Updated job {} ({}): {}", job.id, job.name, changed.join(", "));
    }
    Ok(())
}
fn ensure_state(paths: &SchedulePaths, job_id: &str, now: i64) -> Result<JobStateRow> {
    let conn = open_db(paths)?;
    if let Some(state) = get_job_state(&conn, job_id)? {
        return Ok(state);
    }
    insert_job_state(&conn, job_id, "draft", None, now)?;
    get_job_state(&conn, job_id)?.ok_or_else(|| anyhow!("job_state missing for {job_id}"))
}
fn cmd_pause(paths: &SchedulePaths, id: &str) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, id)?;
    let conn = open_db(paths)?;
    let now = now_ms();
    let _ = ensure_state(paths, &job.id, now)?;
    set_job_lifecycle(&conn, &job.id, "paused", Some("manual"), now)?;
    append_audit(
        paths,
        "schedule.job.paused",
        json!({"job_id": job.id, "reason": "manual", "actor": "cli"}),
    )?;
    println!("Paused job {} ({})", job.id, job.name);
    Ok(())
}
fn cmd_resume(paths: &SchedulePaths, id: &str) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, id)?;
    let conn = open_db(paths)?;
    let now = now_ms();
    let next = next_after_with_active(&job.schedule, job.active_hours.as_ref(), now)?
        .ok_or_else(|| anyhow!("job {} has no future occurrence; cannot resume", job.id))?;
    insert_job_state(&conn, &job.id, "paused", None, now)?;
    reset_failures(&conn, &job.id, now)?;
    set_job_lifecycle(&conn, &job.id, "active", None, now)?;
    set_job_next_run(&conn, &job.id, Some(next), now)?;
    append_audit(
        paths,
        "schedule.job.resumed",
        json!({"job_id": job.id, "actor": "cli"}),
    )?;
    println!(
        "Resumed job {} ({}); next run: {}",
        job.id,
        job.name,
        format_ms_rfc3339(next)
    );
    Ok(())
}

async fn cmd_run_now(paths: &SchedulePaths, id: &str, foreground: bool) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, id)?;
    let now = now_ms();
    let conn = open_db(paths)?;
    let state = ensure_state(paths, &job.id, now)?;
    if state.lifecycle != "active" {
        bail!(
            "job {} is not active (lifecycle={})",
            job.id,
            state.lifecycle
        );
    }
    if job_has_active_run(&conn, &job.id)? {
        bail!("job {} already has an active run", job.id);
    }
    let run_key = format!("{}:manual:{}", job.id, uuid::Uuid::new_v4());
    let token = generate_token();
    let prompt_sha = prompt_sha256(&job.execution.prompt);
    let inserted = {
        let claimed = NewClaimedRun {
            run_key: &run_key,
            job_id: &job.id,
            scheduled_at: now,
            trigger: "manual",
            coalesced_count: 1,
            executor: "runner",
            claim_token: &token,
            claimed_at: now,
            prompt_sha256: &prompt_sha,
        };
        claim_new_run(&conn, &claimed)?
    };
    drop(conn);
    if !inserted {
        bail!("run {run_key} already exists");
    }
    let exe = current_exe_path()?;
    if foreground {
        if let Err(err) =
            run_supervisor(paths, &exe, &job.id, &run_key, &token).await
        {
            let _ = finish_run_without_job(
                paths,
                &run_key,
                &token,
                "failed",
                "runner_lost",
                &format!("{err:#}"),
            );
            return Err(err);
        }
        let conn = open_db(paths)?;
        let run = get_run(&conn, &run_key)?
            .ok_or_else(|| anyhow!("run {run_key} missing after supervise"))?;
        if run.status == "succeeded" {
            println!(
                "Run {} succeeded{}",
                run.run_key,
                run.session_id
                    .as_deref()
                    .map(|sid| format!(" (session {sid})"))
                    .unwrap_or_default()
            );
            return Ok(());
        }
        if run.status == "queued" {
            println!(
                "Run {} queued for the TUI session inbox",
                run.run_key
            );
            return Ok(());
        }
        bail!(
            "run {} finished with status {}{}{}",
            run.run_key,
            run.status,
            run.error_class
                .as_deref()
                .map(|c| format!(" ({c})"))
                .unwrap_or_default(),
            run.error
                .as_deref()
                .map(|e| format!(": {e}"))
                .unwrap_or_default()
        );
    }
    spawn_supervisor(&exe, &job.id, &run_key, &token)?;
    println!("{run_key}");
    Ok(())
}
fn run_record_json(run: &RunRow) -> Value {
    json!({
        "run_key": run.run_key,
        "job_id": run.job_id,
        "scheduled_at": run.scheduled_at,
        "trigger": run.trigger,
        "status": run.status,
        "attempt": run.attempt,
        "coalesced_count": run.coalesced_count,
        "executor": run.executor,
        "pid": run.pid,
        "claimed_at": run.claimed_at,
        "heartbeat_at": run.heartbeat_at,
        "retry_at": run.retry_at,
        "started_at": run.started_at,
        "finished_at": run.finished_at,
        "session_id": run.session_id,
        "exit_code": run.exit_code,
        "error_class": run.error_class,
        "error": run.error,
        "prompt_sha256": run.prompt_sha256,
    })
}

fn cmd_records(paths: &SchedulePaths, args: RecordsArgs) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, &args.id)?;
    let conn = open_db(paths)?;
    let fetch_limit = args.offset.saturating_add(args.limit).min(1000);
    let rows = list_runs_for_job(&conn, &job.id, fetch_limit)?;
    let page: Vec<RunRow> = rows
        .into_iter()
        .skip(args.offset)
        .take(args.limit)
        .collect();
    if args.json {
        let values: Vec<Value> = page.iter().map(run_record_json).collect();
        println!("{}", serde_json::to_string_pretty(&Value::Array(values))?);
        return Ok(());
    }
    if page.is_empty() {
        println!("No runs for job {} ({})", job.id, job.name);
        return Ok(());
    }
    for run in &page {
        let duration = match (run.started_at, run.finished_at) {
            (Some(start), Some(end)) => format!("{}ms", end.saturating_sub(start)),
            _ => "-".to_string(),
        };
        let mut line = format!(
            "{}  {}  trigger={} attempt={} executor={} duration={}",
            format_ms_rfc3339(run.scheduled_at),
            run.status,
            run.trigger,
            run.attempt,
            run.executor.as_deref().unwrap_or("-"),
            duration
        );
        if let Some(class) = run.error_class.as_deref() {
            line.push_str(&format!(" class={class}"));
        }
        if let Some(session) = run.session_id.as_deref() {
            line.push_str(&format!(" session={session}"));
        }
        if let Some(error) = run.error.as_deref() {
            line.push_str(&format!(" error={error}"));
        }
        line.push_str(&format!(" run_key={}", run.run_key));
        println!("{line}");
    }
    println!(
        "Showing {} run(s) (offset {}, job {})",
        page.len(),
        args.offset,
        job.id
    );
    Ok(())
}

fn cmd_remove(paths: &SchedulePaths, id: &str) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, id)?;
    let path = paths.job_path(&job.id);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
    }
    let conn = open_db(paths)?;
    delete_job_data(&conn, &job.id)?;
    drop(conn);
    remove_inbox_for_job(paths, &job.id)?;
    append_audit(
        paths,
        "schedule.job.removed",
        json!({"job_id": job.id, "actor": "cli"}),
    )?;
    println!("Removed job {} ({})", job.id, job.name);
    Ok(())
}
fn cmd_list(paths: &SchedulePaths, json: bool) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let entries = list_job_entries(paths, &key)?;
    let conn = open_db(paths)?;
    if json {
        let mut items: Vec<Value> = Vec::new();
        for entry in &entries {
            match &entry.job {
                Ok(job) => {
                    let state = get_job_state(&conn, &job.id).ok().flatten();
                    items.push(json!({"id": entry.id, "job": job, "state": state}));
                }
                Err(err) => {
                    items.push(json!({"id": entry.id, "error": err}));
                }
            }
        }
        println!("{}", serde_json::to_string_pretty(&Value::Array(items))?);
        return Ok(());
    }
    if entries.is_empty() {
        println!("No scheduled jobs.");
        return Ok(());
    }
    for entry in &entries {
        match &entry.job {
            Ok(job) => {
                let state = get_job_state(&conn, &job.id)?;
                let lifecycle = state
                    .as_ref()
                    .map(|s| s.lifecycle.as_str())
                    .unwrap_or("unknown");
                let next = state
                    .as_ref()
                    .and_then(|s| s.next_run_at)
                    .map(format_ms_rfc3339)
                    .unwrap_or_else(|| "(none)".to_string());
                let last = state
                    .as_ref()
                    .and_then(|s| s.last_run_at)
                    .map(format_ms_rfc3339)
                    .unwrap_or_else(|| "(none)".to_string());
                println!(
                    "{}  {}  [{}]  next={}  last={}  {}",
                    entry.id,
                    job.name,
                    lifecycle,
                    next,
                    last,
                    describe_schedule(&job.schedule)
                );
            }
            Err(err) => println!("{}  [invalid] {}", entry.id, err),
        }
    }
    Ok(())
}
fn cmd_show(paths: &SchedulePaths, id: &str, json: bool) -> Result<()> {
    let key = load_or_create_key(paths)?;
    let job = load_job(paths, &key, id)?;
    let conn = open_db(paths)?;
    let state = get_job_state(&conn, &job.id)?;
    if json {
        let value = json!({"job": job, "state": state});
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    print_job_details(&job, state.as_ref(), now_ms())?;
    Ok(())
}
fn cmd_install_timer(paths: &SchedulePaths) -> Result<()> {
    require_tty(io::stdin().is_terminal(), "install-timer")?;
    let exe = current_exe_path()?;
    let spec = timer_spec(paths, &exe)?;
    println!("Timer install command ({}):", spec.platform);
    println!("  {}", spec.install_command);
    println!("Task name: {}", spec.task_name);
    if !confirm("Install the per-user timer now?")? {
        println!("Aborted; timer was not installed.");
        return Ok(());
    }
    let installed = install_timer(paths, &exe)?;
    append_audit(
        paths,
        "schedule.timer.installed",
        json!({
            "platform": installed.platform,
            "task_name": installed.task_name,
            "actor": "cli",
        }),
    )?;
    let now = now_ms();
    let key = load_or_create_key(paths)?;
    let entries = list_job_entries(paths, &key)?;
    let conn = open_db(paths)?;
    let mut activated = 0usize;
    for entry in &entries {
        let Ok(job) = &entry.job else {
            continue;
        };
        let Some(state) = get_job_state(&conn, &job.id)? else {
            continue;
        };
        if state.lifecycle == "draft"
            && state.pause_reason.as_deref() != Some("preflight_failed")
        {
            let next = next_after_with_active(&job.schedule, job.active_hours.as_ref(), now)?;
            set_job_lifecycle(&conn, &job.id, "active", None, now)?;
            set_job_next_run(&conn, &job.id, next, now)?;
            activated += 1;
        }
    }
    println!(
        "Timer installed ({}): {}",
        installed.platform, installed.task_name
    );
    if activated > 0 {
        println!("Activated {activated} draft job(s).");
    }
    Ok(())
}

fn cmd_uninstall_timer(paths: &SchedulePaths) -> Result<()> {
    require_tty(io::stdin().is_terminal(), "uninstall-timer")?;
    let exe = current_exe_path()?;
    let spec = timer_spec(paths, &exe)?;
    println!("Timer uninstall command ({}):", spec.platform);
    println!("  {}", spec.uninstall_command);
    println!("Task name: {}", spec.task_name);
    if !confirm("Uninstall the per-user timer now?")? {
        println!("Aborted; timer was not uninstalled.");
        return Ok(());
    }
    let removed = uninstall_timer(paths, &exe)?;
    append_audit(
        paths,
        "schedule.timer.uninstalled",
        json!({
            "platform": removed.platform,
            "task_name": removed.task_name,
            "actor": "cli",
        }),
    )?;
    println!(
        "Timer uninstalled ({}): {}",
        removed.platform, removed.task_name
    );
    println!("Jobs and run history were kept.");
    Ok(())
}

fn cmd_status(paths: &SchedulePaths, json: bool) -> Result<()> {
    let now = now_ms();
    let tick = read_last_tick(paths).ok().flatten();
    let age_ms = tick.as_ref().map(|t| now.saturating_sub(t.at_ms).max(0));
    let stale = match &tick {
        Some(t) => now.saturating_sub(t.at_ms) > TIMER_STALE_MS,
        None => true,
    };
    let key = load_or_create_key(paths)?;
    let entries = list_job_entries(paths, &key)?;
    let conn = open_db(paths)?;
    let inbox = list_inbox(paths);
    let queued = list_queued_runs(&conn)?;
    let mut job_items: Vec<Value> = Vec::new();
    for entry in &entries {
        match &entry.job {
            Ok(job) => {
                let state = get_job_state(&conn, &job.id).ok().flatten();
                job_items.push(json!({
                    "id": job.id,
                    "name": job.name,
                    "schedule": describe_schedule(&job.schedule),
                    "state": state,
                }));
            }
            Err(err) => {
                job_items.push(json!({"id": entry.id, "error": err}));
            }
        }
    }
    let inbox_items: Vec<Value> = inbox
        .iter()
        .map(|(path, msg)| {
            json!({
                "file": path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                "job_id": msg.as_ref().map(|m| m.job_id.clone()),
            })
        })
        .collect();
    if json {
        let value = json!({
            "timer": {
                "last_tick": tick,
                "age_ms": age_ms,
                "stale": stale,
            },
            "jobs": job_items,
            "inbox": inbox_items,
            "queued_runs": queued.len(),
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    println!(
        "Timer: last_tick={} age={} due={} claimed={} stale={}",
        tick.as_ref()
            .map(|t| format_ms_rfc3339(t.at_ms))
            .unwrap_or_else(|| "(never)".to_string()),
        age_ms
            .map(|ms| format_duration_seconds((ms / 1000) as u64))
            .unwrap_or_else(|| "-".to_string()),
        tick.as_ref().map(|t| t.due_count).unwrap_or(0),
        tick.as_ref().map(|t| t.claimed_count).unwrap_or(0),
        if stale { "yes" } else { "no" }
    );
    if stale {
        match &tick {
            Some(t) => println!(
                "WARNING: timer tick is stale; last tick {} is older than {} s",
                format_ms_rfc3339(t.at_ms),
                TIMER_STALE_MS / 1000
            ),
            None => println!("WARNING: timer has never ticked"),
        }
    }
    if entries.is_empty() {
        println!("No scheduled jobs.");
    }
    for entry in &entries {
        match &entry.job {
            Ok(job) => {
                let state = get_job_state(&conn, &job.id).ok().flatten();
                let lifecycle = state
                    .as_ref()
                    .map(|s| s.lifecycle.as_str())
                    .unwrap_or("unknown");
                let next = state
                    .as_ref()
                    .and_then(|s| s.next_run_at)
                    .map(format_ms_rfc3339)
                    .unwrap_or_else(|| "(none)".to_string());
                let last = state
                    .as_ref()
                    .and_then(|s| s.last_run_at)
                    .map(format_ms_rfc3339)
                    .unwrap_or_else(|| "(none)".to_string());
                let failures = state
                    .as_ref()
                    .map(|s| s.consecutive_failures)
                    .unwrap_or(0);
                let pause = state
                    .as_ref()
                    .and_then(|s| s.pause_reason.as_deref())
                    .map(|r| format!(" pause_reason={r}"))
                    .unwrap_or_default();
                println!(
                    "  {}  {}  [{}]  next={}  last={}  failures={}{}",
                    job.id, job.name, lifecycle, next, last, failures, pause
                );
            }
            Err(err) => println!("  {}  [invalid] {}", entry.id, err),
        }
    }
    println!("Queued runs: {}", queued.len());
    for run in &queued {
        println!(
            "  queued {}  job={}  scheduled={}",
            run.run_key,
            run.job_id,
            format_ms_rfc3339(run.scheduled_at)
        );
    }
    println!("Inbox entries: {}", inbox.len());
    for (path, msg) in &inbox {
        let detail = msg
            .as_ref()
            .map(|m| format!("job={} run={}", m.job_id, m.run_key))
            .unwrap_or_else(|| "unreadable".to_string());
        println!("  {}  {}", path.display(), detail);
    }
    Ok(())
}

fn cmd_rekey(paths: &SchedulePaths) -> Result<()> {
    require_tty(io::stdin().is_terminal(), "rekey")?;
    println!("This rotates the scheduler signing key and re-signs every job.");
    if !confirm("Rotate the scheduler signing key now?")? {
        println!("Aborted; key was not rotated.");
        return Ok(());
    }
    let count = rekey_all(paths)?;
    append_audit(
        paths,
        "schedule.key.rekeyed",
        json!({"jobs_resigned": count, "actor": "cli"}),
    )?;
    println!("Rekeyed {count} job(s).");
    Ok(())
}

fn cmd_run_due(paths: &SchedulePaths) -> Result<()> {
    let exe = current_exe_path()?;
    let tick = run_due(paths, &exe)?;
    if tick.skipped_lock {
        println!("run-due skipped: tick lock is held by another process");
    } else {
        println!(
            "run-due: due={} claimed={} duration={}ms",
            tick.due_count, tick.claimed_count, tick.duration_ms
        );
    }
    Ok(())
}

async fn cmd_supervise(paths: &SchedulePaths, args: SuperviseArgs) -> Result<()> {
    let exe = current_exe_path()?;
    run_supervisor(paths, &exe, &args.job, &args.run_key, &args.token).await
}

async fn cmd_exec(paths: &SchedulePaths, args: SuperviseArgs) -> Result<()> {
    let ctx = match begin_exec(paths, &args.job, &args.run_key, &args.token) {
        Ok(ctx) => ctx,
        Err(err) => {
            let text = format!("{err:#}");
            let error_class = classify_error_text(&text, None);
            let _ = finish_run_without_job(
                paths,
                &args.run_key,
                &args.token,
                "failed",
                &error_class,
                &text,
            );
            return Err(err);
        }
    };
    let job = ctx.job;
    let run = ctx.run;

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
                Ok(sha) => format!(
                    "skill_changed: skill '{skill}' sha256 is {sha}, expected {expected}"
                ),
                Err(err) => format!("skill_changed: resolve skill '{skill}': {err:#}"),
            };
            let _ = finalize_run(
                paths,
                &job,
                &run,
                RunOutcome::Failed {
                    error_class: "skill_changed".to_string(),
                    error,
                    exit_code: None,
                },
                now_ms(),
            );
            return Ok(());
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
                now_ms(),
            );
            return Ok(());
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
                now_ms(),
            );
            return Ok(());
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
                now_ms(),
            );
            return Ok(());
        }
    };

    let choice = match resolve_exec_session(paths, &job) {
        Ok(choice) => choice,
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
                now_ms(),
            );
            return Ok(());
        }
    };
    if let Some(session_id) = choice.resume.as_deref().or(choice.session_id.as_deref()) {
        let _ = record_run_session(paths, &args.run_key, &args.token, session_id);
    }

    let hb_paths = paths.clone();
    let hb_run_key = args.run_key.clone();
    let hb_token = args.token.clone();
    let watchdog = tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
        interval.tick().await;
        loop {
            interval.tick().await;
            match heartbeat_once(&hb_paths, &hb_run_key, &hb_token) {
                Ok(true) => {}
                _ => break,
            }
        }
    });

    let options = HeadlessOptions {
        session_id: choice.session_id.clone(),
        resume: choice.resume.clone(),
        resume_title_pinned: false,
        cwd: Some(PathBuf::from(&job.execution.cwd)),
        yolo: false,
        trust: false,
        output_format: OutputFormat::Plain,
        include_partial_messages: false,
        json_schema: None,
        model: job.execution.model.clone(),
        rules: None,
        system_prompt_override: None,
        continue_last_session: false,
        fork_session: false,
        worktree: None,
        worktree_ref: None,
        restore_code: false,
        agent: None,
        agents_json: None,
        cli_tools: None,
        cli_disallowed_tools: None,
        disable_web_search: false,
        allow_rules: job.execution.allow_rules.clone(),
        deny_rules: Vec::new(),
        max_turns: None,
        permission_mode_flag: Some(if job.execution.permission_profile == "read-only" {
            "default".to_string()
        } else {
            "acceptEdits".to_string()
        }),
        non_interactive_denial: Some("continue".to_string()),
        reasoning_effort: None,
        wait_for_background: true,
        background_wait_timeout: Duration::from_secs(600),
        memory_flush: false,
        memory_enabled_override: None,
    };

    let result = crate::headless::run_single_turn(
        Some(HeadlessPrompt::Text(prompt)),
        true,
        options,
    )
    .await;
    watchdog.abort();
    let now = now_ms();
    match result {
        Ok(()) => {
            let _ = finalize_run(
                paths,
                &job,
                &run,
                RunOutcome::Succeeded {
                    session_id: Some(choice.target_session_id.clone()),
                },
                now,
            );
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
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_tty_rejects_non_tty() {
        let err = require_tty(false, "add").unwrap_err().to_string();
        assert!(err.contains("requires an interactive terminal"));
        assert!(require_tty(true, "add").is_ok());
    }

    #[test]
    fn parse_delivery_accepts_cli_forms() {
        assert_eq!(
            parse_delivery("existing:01ABC").unwrap(),
            Delivery::Existing {
                session_id: "01ABC".to_string()
            }
        );
        assert_eq!(parse_delivery("new_once").unwrap(), Delivery::NewOnce);
        assert_eq!(
            parse_delivery("new-each:keep=3").unwrap(),
            Delivery::NewEach {
                keep_sessions: Some(3)
            }
        );
        assert_eq!(
            parse_delivery("new_each:keep=null").unwrap(),
            Delivery::NewEach { keep_sessions: None }
        );
        assert!(parse_delivery("bogus").is_err());
    }

    #[test]
    fn parse_catch_up_accepts_latest_and_skip() {
        assert_eq!(parse_catch_up(None).unwrap(), None);
        assert_eq!(
            parse_catch_up(Some("latest")).unwrap(),
            Some(MisfirePolicy::Latest)
        );
        assert_eq!(
            parse_catch_up(Some("skip")).unwrap(),
            Some(MisfirePolicy::Skip)
        );
        assert!(parse_catch_up(Some("later")).is_err());
    }

}
