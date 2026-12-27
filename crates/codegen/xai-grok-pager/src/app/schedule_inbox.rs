//! TUI inbox claiming: polling open sessions, starting prepared scheduled
//! runs as synthetic `scheduler-fired-*` turns, and finalizing their runs on
//! `PromptResponse`.

use crate::app::actions::Effect;
use crate::app::agent::AgentId;
use crate::app::app_view::AppView;
use crate::scrollback::block::RenderBlock;
use agent_client_protocol as acp;
use xai_grok_shell::schedule::{
    classify_error_text, RunOutcome, TuiInboxOutcome, TuiPreparedRun,
};

#[derive(Debug, Clone)]
pub(crate) struct ActiveScheduleRun {
    pub prepared: TuiPreparedRun,
    pub prompt_id: String,
}

/// Poll cycle entry point. Starts any already-prepared run whose agent is
/// idle, then asks idle agents without a pending/active run to scan their
/// schedule inbox.
pub(crate) fn dispatch_poll_schedule_inbox(app: &mut AppView) -> Vec<Effect> {
    let ids: Vec<AgentId> = app.agents.keys().copied().collect();
    let mut effects = Vec::new();
    for id in &ids {
        effects.extend(start_pending_schedule_run(app, *id));
    }
    if app.reconnect_pending {
        return effects;
    }
    for id in ids {
        let Some(agent) = app.agents.get_mut(&id) else {
            continue;
        };
        if agent.schedule_claim_pending
            || agent.pending_schedule_run.is_some()
            || agent.active_schedule_run.is_some()
        {
            continue;
        }
        if !agent.session.state.is_idle()
            || agent.running_wake_turn.is_some()
            || agent.session.model_switch_pending
            || agent.session.loading_replay
            || agent.session.hook_block_hold
            || !agent.session.pending_prompts.is_empty()
        {
            continue;
        }
        let Some(session_id) = agent
            .session
            .session_id
            .as_ref()
            .map(|session_id| session_id.0.to_string())
        else {
            continue;
        };
        agent.schedule_claim_pending = true;
        effects.push(Effect::PollScheduleInbox {
            agent_id: id,
            session_id,
        });
    }
    effects
}

/// Start a pending prepared scheduled run if its agent is idle. Returns
/// `SendPrompt` when the turn starts, or `FinalizeScheduleRun` if the claim
/// can no longer be delivered to the bound session.
pub(crate) fn start_pending_schedule_run(app: &mut AppView, agent_id: AgentId) -> Vec<Effect> {
    if app.reconnect_pending {
        return Vec::new();
    }
    let Some(agent) = app.agents.get_mut(&agent_id) else {
        return Vec::new();
    };
    if agent.active_schedule_run.is_some() || agent.pending_schedule_run.is_none() {
        return Vec::new();
    }
    if !agent.session.state.is_idle()
        || agent.running_wake_turn.is_some()
        || agent.session.model_switch_pending
        || agent.session.loading_replay
        || agent.session.hook_block_hold
        || !agent.session.pending_prompts.is_empty()
    {
        return Vec::new();
    }
    let Some(prepared) = agent.pending_schedule_run.take() else {
        return Vec::new();
    };
    let Some(session_id) = agent.session.session_id.clone() else {
        return vec![Effect::FinalizeScheduleRun {
            agent_id,
            prepared,
            outcome: RunOutcome::Failed {
                error_class: "session_missing".into(),
                error: "session closed before scheduled run start".into(),
                exit_code: None,
            },
        }];
    };
    if session_id.0.as_ref() != prepared.session_id.as_str() {
        return vec![Effect::FinalizeScheduleRun {
            agent_id,
            prepared,
            outcome: RunOutcome::Failed {
                error_class: "session_missing".into(),
                error: "session changed before scheduled run start".into(),
                exit_code: None,
            },
        }];
    }
    let prompt_id = format!("scheduler-fired-{}", uuid::Uuid::new_v4());
    agent.begin_local_turn(&prompt_id);
    let text = prepared.prompt.clone();
    let entry_id = agent
        .scrollback
        .push_block(RenderBlock::cron_prompt(text.clone()).with_prompt_id(prompt_id.as_str()));
    if let Some(index) = agent.scrollback.index_of_id(entry_id) {
        let page_flip = crate::appearance::cache::load_page_flip_on_send();
        agent.scrollback.follow_new_turn(Some(index), page_flip);
    }
    agent.active_schedule_run = Some(ActiveScheduleRun {
        prepared,
        prompt_id: prompt_id.clone(),
    });
    vec![Effect::SendPrompt {
        agent_id,
        session_id,
        text,
        prompt_id,
        skill_token_ranges: Vec::new(),
    }]
}

/// Handle the scan+prepare result for one agent. A `Ready` run is queued for
/// start while the agent is busy, or starts immediately when idle.
pub(crate) fn handle_schedule_inbox_prepared(
    app: &mut AppView,
    agent_id: AgentId,
    session_id: String,
    outcome: Result<TuiInboxOutcome, String>,
) -> Vec<Effect> {
    if !app.agents.contains_key(&agent_id) {
        if let Ok(TuiInboxOutcome::Ready(prepared)) = &outcome {
            return vec![Effect::FinalizeScheduleRun {
                agent_id,
                prepared: prepared.clone(),
                outcome: RunOutcome::Failed {
                    error_class: "session_missing".into(),
                    error: "agent closed before scheduled run start".into(),
                    exit_code: None,
                },
            }];
        }
        return Vec::new();
    }
    let Some(agent) = app.agents.get_mut(&agent_id) else {
        return Vec::new();
    };
    agent.schedule_claim_pending = false;
    let mut should_start = false;
    match outcome {
        Err(error) => {
            tracing::warn!(?agent_id, %error, "schedule inbox poll failed");
        }
        Ok(TuiInboxOutcome::Ignored) | Ok(TuiInboxOutcome::Finished) => {}
        Ok(TuiInboxOutcome::Ready(prepared)) => {
            let session_matches = agent
                .session
                .session_id
                .as_ref()
                .is_some_and(|sid| sid.0.as_ref() == session_id.as_str());
            if !session_matches {
                return vec![Effect::FinalizeScheduleRun {
                    agent_id,
                    prepared,
                    outcome: RunOutcome::Failed {
                        error_class: "session_missing".into(),
                        error: "session changed before scheduled run start".into(),
                        exit_code: None,
                    },
                }];
            }
            if agent.pending_schedule_run.is_some() || agent.active_schedule_run.is_some() {
                return vec![Effect::FinalizeScheduleRun {
                    agent_id,
                    prepared,
                    outcome: RunOutcome::Failed {
                        error_class: "session_busy".into(),
                        error: "another scheduled run is pending or active".into(),
                        exit_code: None,
                    },
                }];
            }
            agent.pending_schedule_run = Some(prepared);
            should_start = true;
        }
    }
    if should_start {
        start_pending_schedule_run(app, agent_id)
    } else {
        Vec::new()
    }
}

/// Take the active scheduled run when its prompt's `PromptResponse` arrives.
/// Returns the prepared run paired with the outcome to persist.
pub(crate) fn take_completed_schedule_run(
    app: &mut AppView,
    agent_id: AgentId,
    result: &Result<acp::PromptResponse, String>,
    prompt_id: Option<&str>,
) -> Option<(TuiPreparedRun, RunOutcome)> {
    let response_pid = match result {
        Ok(response) => response
            .meta
            .as_ref()
            .and_then(|meta| meta.get("promptId"))
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .or_else(|| prompt_id.map(str::to_string)),
        Err(_) => prompt_id.map(str::to_string),
    };
    let agent = app.agents.get_mut(&agent_id)?;
    let active = agent.active_schedule_run.as_ref()?;
    if response_pid.as_deref() != Some(active.prompt_id.as_str()) {
        return None;
    }
    let active = agent.active_schedule_run.take()?;
    let outcome = prompt_response_outcome(&active.prepared, result);
    Some((active.prepared, outcome))
}

fn prompt_response_outcome(
    prepared: &TuiPreparedRun,
    result: &Result<acp::PromptResponse, String>,
) -> RunOutcome {
    match result {
        Ok(response) if response.stop_reason == acp::StopReason::Cancelled => {
            RunOutcome::Failed {
                error_class: "agent_failed".into(),
                error: "turn cancelled".into(),
                exit_code: None,
            }
        }
        Ok(_) => RunOutcome::Succeeded {
            session_id: Some(prepared.session_id.clone()),
        },
        Err(error) => RunOutcome::Failed {
            error_class: classify_error_text(error, None),
            error: error.clone(),
            exit_code: None,
        },
    }
}

pub(crate) fn handle_schedule_run_finalized(
    agent_id: AgentId,
    run_key: String,
    error: Option<String>,
) -> Vec<Effect> {
    if let Some(error) = error {
        tracing::warn!(?agent_id, %run_key, %error, "scheduled run finalization failed");
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::{Action, TaskResult};
    use crate::app::agent::AgentState;
    use crate::app::dispatch::dispatch;
    use xai_grok_shell::schedule::{
        Delivery, Execution, Job, Misfire, MisfirePolicy, RunRow, ScheduleSpec,
    };

    fn prepared_run(session_id: &str, prompt: &str) -> TuiPreparedRun {
        let job = Job {
            version: 1,
            id: "job-1".into(),
            name: "tui job".into(),
            schedule: ScheduleSpec::Interval {
                every_seconds: 3600,
                anchor_at: "2026-01-01T00:00:00Z".into(),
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
                prompt: prompt.into(),
                skill: None,
                skill_sha256: None,
                cwd: "/tmp".into(),
                model: None,
                permission_profile: "workspace-write".into(),
                allow_rules: vec![],
                timeout_seconds: 1800,
                max_attempts: 3,
            },
            created_at: "2026-01-01T00:00:00Z".into(),
            created_by: "tester".into(),
            signature: None,
        };
        let run = RunRow {
            run_key: "job-1:1000".into(),
            job_id: "job-1".into(),
            scheduled_at: 1000,
            trigger: "schedule".into(),
            status: "claimed".into(),
            attempt: 1,
            coalesced_count: 1,
            executor: Some("tui".into()),
            pid: Some(1),
            claim_token: Some("tok".into()),
            claimed_at: 1000,
            heartbeat_at: Some(1000),
            retry_at: None,
            started_at: Some(1000),
            finished_at: None,
            session_id: None,
            exit_code: None,
            error_class: None,
            error: None,
            prompt_sha256: "sha".into(),
        };
        TuiPreparedRun {
            job,
            run,
            session_id: session_id.into(),
            prompt: prompt.into(),
        }
    }

    #[test]
    fn schedule_inbox_polls_idle_session_and_skips_busy_or_pending() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = AgentId(0);
        let effects = dispatch(Action::PollScheduleInbox, &mut app);
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::PollScheduleInbox { agent_id, session_id }
                if *agent_id == id && session_id == "test-session"
        )));
        assert!(app.agents.get(&id).unwrap().schedule_claim_pending);

        // In-flight scan blocks another poll for the same agent.
        let again = dispatch(Action::PollScheduleInbox, &mut app);
        assert!(
            !again
                .iter()
                .any(|effect| matches!(effect, Effect::PollScheduleInbox { .. }))
        );

        app.agents.get_mut(&id).unwrap().schedule_claim_pending = false;
        app.agents.get_mut(&id).unwrap().session.state = AgentState::TurnRunning;
        let busy = dispatch(Action::PollScheduleInbox, &mut app);
        assert!(
            !busy
                .iter()
                .any(|effect| matches!(effect, Effect::PollScheduleInbox { .. }))
        );

        app.agents.get_mut(&id).unwrap().session.state = AgentState::Idle;
        app.agents.get_mut(&id).unwrap().schedule_claim_pending = true;
        let cleared = dispatch(
            Action::TaskComplete(TaskResult::ScheduleInboxPrepared {
                agent_id: id,
                session_id: "test-session".into(),
                outcome: Ok(TuiInboxOutcome::Finished),
            }),
            &mut app,
        );
        assert!(cleared.is_empty());
        assert!(!app.agents.get(&id).unwrap().schedule_claim_pending);
    }

    #[test]
    fn schedule_inbox_ready_while_idle_starts_scheduled_turn() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = AgentId(0);
        app.agents.get_mut(&id).unwrap().schedule_claim_pending = true;
        let prepared = prepared_run("test-session", "daily report");

        let effects = dispatch(
            Action::TaskComplete(TaskResult::ScheduleInboxPrepared {
                agent_id: id,
                session_id: "test-session".into(),
                outcome: Ok(TuiInboxOutcome::Ready(prepared)),
            }),
            &mut app,
        );
        let prompt_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::SendPrompt {
                    agent_id,
                    session_id,
                    text,
                    prompt_id,
                    ..
                } if *agent_id == id
                    && session_id.0.as_ref() == "test-session"
                    && text == "daily report" =>
                {
                    Some(prompt_id.clone())
                }
                _ => None,
            })
            .expect("expected SendPrompt for scheduled run");
        assert!(prompt_id.starts_with("scheduler-fired-"));

        let agent = app.agents.get(&id).unwrap();
        assert!(!agent.schedule_claim_pending);
        assert!(agent.pending_schedule_run.is_none());
        assert_eq!(
            agent
                .active_schedule_run
                .as_ref()
                .map(|run| run.prompt_id.as_str()),
            Some(prompt_id.as_str())
        );
        assert!(agent.session.state.is_turn_running());
        assert_eq!(
            agent.session.current_prompt_id.as_deref(),
            Some(prompt_id.as_str())
        );
        assert!(agent.scrollback.entry(0).is_some_and(|entry| matches!(
            &entry.block,
            RenderBlock::UserPrompt(block) if block.is_cron && block.text == "daily report"
        )));
    }

    #[test]
    fn schedule_inbox_ready_while_busy_waits_until_idle() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = AgentId(0);
        {
            let agent = app.agents.get_mut(&id).unwrap();
            agent.schedule_claim_pending = true;
            agent.session.state = AgentState::TurnRunning;
        }
        let effects = dispatch(
            Action::TaskComplete(TaskResult::ScheduleInboxPrepared {
                agent_id: id,
                session_id: "test-session".into(),
                outcome: Ok(TuiInboxOutcome::Ready(prepared_run("test-session", "deferred"))),
            }),
            &mut app,
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::SendPrompt { .. }))
        );
        {
            let agent = app.agents.get(&id).unwrap();
            assert!(agent.pending_schedule_run.is_some());
            assert!(agent.active_schedule_run.is_none());
            assert!(!agent.schedule_claim_pending);
        }

        app.agents.get_mut(&id).unwrap().session.state = AgentState::Idle;
        let started = dispatch(Action::PollScheduleInbox, &mut app);
        assert!(started.iter().any(|effect| matches!(
            effect,
            Effect::SendPrompt { text, prompt_id, .. }
                if text == "deferred" && prompt_id.starts_with("scheduler-fired-")
        )));
        let agent = app.agents.get(&id).unwrap();
        assert!(agent.pending_schedule_run.is_none());
        assert!(agent.active_schedule_run.is_some());
    }

    #[test]
    fn schedule_inbox_prompt_response_finalizes_active_run_once() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = AgentId(0);
        app.agents.get_mut(&id).unwrap().schedule_claim_pending = true;
        let started = dispatch(
            Action::TaskComplete(TaskResult::ScheduleInboxPrepared {
                agent_id: id,
                session_id: "test-session".into(),
                outcome: Ok(TuiInboxOutcome::Ready(prepared_run(
                    "test-session",
                    "daily report",
                ))),
            }),
            &mut app,
        );
        let prompt_id = started
            .iter()
            .find_map(|effect| match effect {
                Effect::SendPrompt { prompt_id, .. } => Some(prompt_id.clone()),
                _ => None,
            })
            .expect("scheduled prompt should start");

        let response = dispatch(
            Action::TaskComplete(TaskResult::PromptResponse {
                agent_id: id,
                result: Ok(acp::PromptResponse::new(acp::StopReason::EndTurn)),
                http_status: None,
                prompt_id: Some(prompt_id.clone()),
            }),
            &mut app,
        );
        let finalized = response.iter().find_map(|effect| match effect {
            Effect::FinalizeScheduleRun {
                agent_id,
                prepared,
                outcome,
            } if *agent_id == id => Some((prepared.clone(), outcome.clone())),
            _ => None,
        });
        let (prepared, outcome) = finalized.expect("expected FinalizeScheduleRun");
        assert_eq!(prepared.prompt, "daily report");
        assert!(matches!(
            outcome,
            RunOutcome::Succeeded { session_id: Some(sid) } if sid == "test-session"
        ));
        assert!(app.agents.get(&id).unwrap().active_schedule_run.is_none());

        let duplicate = dispatch(
            Action::TaskComplete(TaskResult::PromptResponse {
                agent_id: id,
                result: Ok(acp::PromptResponse::new(acp::StopReason::EndTurn)),
                http_status: None,
                prompt_id: Some(prompt_id),
            }),
            &mut app,
        );
        assert!(
            !duplicate
                .iter()
                .any(|effect| matches!(effect, Effect::FinalizeScheduleRun { .. }))
        );

        let done = dispatch(
            Action::TaskComplete(TaskResult::ScheduleRunFinalized {
                agent_id: id,
                run_key: "job-1:1000".into(),
                error: None,
            }),
            &mut app,
        );
        assert!(done.is_empty());
    }

    #[test]
    fn schedule_inbox_mismatched_session_finalizes_ready_as_missing() {
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = AgentId(0);
        app.agents.get_mut(&id).unwrap().schedule_claim_pending = true;
        let effects = dispatch(
            Action::TaskComplete(TaskResult::ScheduleInboxPrepared {
                agent_id: id,
                session_id: "test-session".into(),
                outcome: Ok(TuiInboxOutcome::Ready(prepared_run("other-session", "wrong"))),
            }),
            &mut app,
        );
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::FinalizeScheduleRun {
                agent_id,
                outcome: RunOutcome::Failed { error_class, .. },
                ..
            } if *agent_id == id && error_class == "session_missing"
        )));
        let agent = app.agents.get(&id).unwrap();
        assert!(agent.pending_schedule_run.is_none());
        assert!(agent.active_schedule_run.is_none());
    }
}
