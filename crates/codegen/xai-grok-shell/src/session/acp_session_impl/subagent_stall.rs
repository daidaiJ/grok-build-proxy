//! Session-side background-subagent stall poll and queued-reminder revalidation.

use super::*;

use crate::agent::subagent::stall::{
    SubagentStallMonitor, format_subagent_stall_notification, stall_reminder_is_current,
};
use xai_grok_tools::implementations::grok_build::task::backend::ChannelBackend;
use xai_grok_tools::implementations::grok_build::task::types::SubagentInspection;
use xai_grok_tools::types::tool::ToolKind;

/// Cap on one coordinator lookup from the run-loop poll or pre-drain prune.
const SUBAGENT_STALL_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

impl SessionActor {
    async fn drop_all_stall_notifications(&self, reason: &str) {
        let dropped = {
            let mut state = self.state.lock().await;
            let before = state.pending_notifications.len();
            state.pending_notifications.retain(|notification| {
                !matches!(
                    &notification.source,
                    NotificationSource::SubagentStall { .. }
                )
            });
            before - state.pending_notifications.len()
        };
        if dropped > 0 {
            xai_grok_telemetry::unified_log::info(
                "shell.subagent_stall.dropped",
                Some(self.session_info.id.0.as_ref()),
                Some(serde_json::json!({
                    "reason": reason,
                    "count": dropped,
                })),
            );
        }
    }

    /// Revalidate queued stall reports before drain. A report is stale when its child
    /// finished, changed attempt, made progress, or paused for approval; only the newest
    /// valid report for one child survives. Non-stall notifications stay untouched.
    pub(super) async fn prune_stale_stall_notifications(&self) {
        let snapshot: std::collections::HashMap<String, (String, Option<String>, u64)> = {
            let state = self.state.lock().await;
            state
                .pending_notifications
                .iter()
                .filter_map(|notification| match &notification.source {
                    NotificationSource::SubagentStall {
                        task_id,
                        attempt_id,
                        progress_seq,
                    } => Some((
                        notification.prompt_id.clone(),
                        (task_id.clone(), attempt_id.clone(), *progress_seq),
                    )),
                    _ => None,
                })
                .collect()
        };
        if snapshot.is_empty() {
            return;
        }
        let Some(event_tx) = self.tool_context.subagent_event_tx.clone() else {
            self.drop_all_stall_notifications("lookup_unavailable")
                .await;
            return;
        };
        let parent_session_id = self.session_id_string();
        let backend = ChannelBackend::for_session(event_tx, parent_session_id.clone());
        let looked_up = tokio::time::timeout(
            SUBAGENT_STALL_LOOKUP_TIMEOUT,
            backend.list_running(&parent_session_id),
        )
        .await;
        let Ok(listed) = looked_up else {
            self.drop_all_stall_notifications("lookup_unavailable")
                .await;
            return;
        };
        let inspections: HashMap<String, SubagentInspection> = listed
            .into_iter()
            .map(|inspection| (inspection.snapshot.subagent_id.clone(), inspection))
            .collect();

        let (stale, superseded) = {
            let mut state = self.state.lock().await;
            let notifications = std::mem::take(&mut state.pending_notifications);
            let mut stale = 0usize;
            let mut current = Vec::with_capacity(notifications.len());
            let mut last_valid: HashMap<String, usize> = HashMap::new();
            for notification in notifications {
                let keep = match &notification.source {
                    NotificationSource::SubagentStall {
                        task_id,
                        attempt_id,
                        progress_seq,
                    } => {
                        let is_new = !snapshot.contains_key(&notification.prompt_id);
                        let valid = is_new
                            || snapshot.get(&notification.prompt_id).is_some_and(
                                |(snap_task_id, snap_attempt_id, snap_seq)| {
                                    task_id == snap_task_id
                                        && attempt_id == snap_attempt_id
                                        && *progress_seq == *snap_seq
                                        && stall_reminder_is_current(
                                            inspections.get(task_id),
                                            &parent_session_id,
                                            attempt_id.as_deref(),
                                            *progress_seq,
                                        )
                                },
                            );
                        if valid {
                            last_valid.insert(task_id.clone(), current.len());
                        }
                        valid
                    }
                    _ => true,
                };
                if keep {
                    current.push(notification);
                } else {
                    stale += 1;
                }
            }
            let mut kept = Vec::with_capacity(current.len());
            let mut superseded = 0usize;
            for (idx, notification) in current.into_iter().enumerate() {
                let is_superseded = matches!(
                    &notification.source,
                    NotificationSource::SubagentStall { task_id, .. }
                        if last_valid.get(task_id) != Some(&idx)
                );
                if is_superseded {
                    superseded += 1;
                } else {
                    kept.push(notification);
                }
            }
            state.pending_notifications = kept;
            (stale, superseded)
        };
        if stale + superseded > 0 {
            xai_grok_telemetry::unified_log::info(
                "shell.subagent_stall.dropped",
                Some(self.session_info.id.0.as_ref()),
                Some(serde_json::json!({
                    "reason": "stale_or_superseded",
                    "stale": stale,
                    "superseded": superseded,
                })),
            );
        }
    }

    /// Poll background children through the coordinator, enqueue due stall reports, and
    /// kick the idle drain. A missing coordinator channel clears monitor state.
    pub(super) async fn run_subagent_stall_tick(
        self: &Arc<Self>,
        monitor: &mut SubagentStallMonitor,
        completion_tx: mpsc::UnboundedSender<super::turn_task::TurnCompletionMsg>,
    ) {
        let Some(event_tx) = self.tool_context.subagent_event_tx.clone() else {
            monitor.clear();
            return;
        };
        let parent_session_id = self.session_id_string();
        let backend = ChannelBackend::for_session(event_tx, parent_session_id.clone());
        let listed = tokio::time::timeout(
            SUBAGENT_STALL_LOOKUP_TIMEOUT,
            backend.list_running(&parent_session_id),
        )
        .await;
        let Ok(inspections) = listed else {
            tracing::warn!(
                session_id = %parent_session_id,
                "subagent stall poll timed out"
            );
            return;
        };
        let candidates: Vec<_> = inspections
            .iter()
            .filter_map(|inspection| {
                crate::agent::subagent::stall::SubagentStallCandidate::from_inspection(
                    inspection,
                    &parent_session_id,
                )
            })
            .collect();
        let now_ms = crate::session::subagent_activity::epoch_ms_now();
        let reminders = monitor.collect_due(&candidates, now_ms);
        if reminders.is_empty() {
            return;
        }
        let bridge = self.tool_bridge_handle();
        let task_output_tool = bridge.tool_for_kind(ToolKind::BackgroundTaskAction).await;
        let kill_task_tool = bridge.tool_for_kind(ToolKind::KillTaskAction).await;
        let mut enqueued = 0usize;
        {
            let mut state = self.state.lock().await;
            for reminder in reminders {
                let text = format_subagent_stall_notification(
                    &reminder,
                    task_output_tool.as_deref(),
                    kill_task_tool.as_deref(),
                );
                xai_grok_telemetry::unified_log::info(
                    "shell.subagent_stall.reminder_enqueued",
                    Some(self.session_info.id.0.as_ref()),
                    Some(serde_json::json!({
                        "task_id": reminder.subagent_id.as_str(),
                        "ordinal": reminder.ordinal,
                        "running_for_ms": reminder.running_for_ms,
                        "no_progress_for_ms": reminder.no_progress_for_ms,
                        "next_report_in_ms": reminder.next_report_in_ms,
                    })),
                );
                Self::push_pending_notification(
                    &mut state,
                    PendingNotification {
                        prompt_id: format!("subagent-stall-{}", uuid::Uuid::now_v7()),
                        prompt_blocks: vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
                        priority: NotificationPriority::Later,
                        source: NotificationSource::SubagentStall {
                            task_id: reminder.subagent_id,
                            attempt_id: reminder.attempt_id,
                            progress_seq: reminder.progress_seq,
                        },
                    },
                );
                enqueued += 1;
            }
        }
        if enqueued > 0 {
            SessionActor::maybe_drain_notifications(Arc::clone(self), completion_tx).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use xai_grok_tools::implementations::grok_build::task::types::{
        SubagentActivity, SubagentEvent, SubagentRunningTool, SubagentSnapshot,
        SubagentSnapshotStatus,
    };

    const MINUTE_MS: u64 = 60_000;

    fn running_inspection(
        parent_session_id: &str,
        id: &str,
        attempt_id: &str,
        progress_seq: u64,
        waiting_for_permission: bool,
        last_progress_at_epoch_ms: u64,
        started_at_epoch_ms: u64,
    ) -> SubagentInspection {
        SubagentInspection {
            snapshot: SubagentSnapshot {
                subagent_id: id.to_string(),
                description: "Run the long simulation".to_string(),
                subagent_type: "general".to_string(),
                status: SubagentSnapshotStatus::Running {
                    turn_count: 2,
                    tool_call_count: 1,
                    tokens_used: 0,
                    context_window_tokens: 0,
                    context_usage_pct: 0,
                    tools_used: vec!["Bash".to_string()],
                    error_count: 0,
                },
                started_at_epoch_ms,
                duration_ms: 0,
                persona: None,
            },
            parent_session_id: parent_session_id.to_string(),
            child_session_id: format!("child-{id}"),
            fork_parent_prompt_id: None,
            resumed_from: None,
            attempt_id: Some(attempt_id.to_string()),
            background: true,
            surface_completion: true,
            activity: Some(SubagentActivity {
                last_progress_at_epoch_ms,
                progress_seq,
                waiting_for_permission,
                running_tools: vec![SubagentRunningTool {
                    tool_call_id: "bash-1".to_string(),
                    tool_name: "Bash".to_string(),
                    summary: "sleep 600".to_string(),
                    started_at_epoch_ms: last_progress_at_epoch_ms,
                }],
            }),
        }
    }

    fn stall_notification(
        prompt_id: &str,
        task_id: &str,
        attempt_id: &str,
        progress_seq: u64,
    ) -> PendingNotification {
        PendingNotification {
            prompt_id: prompt_id.to_string(),
            prompt_blocks: vec![acp::ContentBlock::Text(acp::TextContent::new("stall"))],
            priority: NotificationPriority::Later,
            source: NotificationSource::SubagentStall {
                task_id: task_id.to_string(),
                attempt_id: Some(attempt_id.to_string()),
                progress_seq,
            },
        }
    }

    fn bash_completion(task_id: &str) -> PendingNotification {
        PendingNotification {
            prompt_id: format!("notifications-{task_id}"),
            prompt_blocks: vec![acp::ContentBlock::Text(acp::TextContent::new("done"))],
            priority: NotificationPriority::Later,
            source: NotificationSource::BashTaskCompleted {
                task_id: task_id.to_string(),
            },
        }
    }

    async fn actor_with_listing(listed: Rc<RefCell<Vec<SubagentInspection>>>) -> Arc<SessionActor> {
        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
        let actor = Arc::new(
            super::super::support::create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx)
                .await,
        );
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        actor.tool_context.subagent_event_tx = Some(event_tx);
        tokio::task::spawn_local(async move {
            while let Some(event) = event_rx.recv().await {
                match event {
                    SubagentEvent::ListRunning(request) => {
                        let list = listed.borrow().clone();
                        let _ = request.respond_to.send(list);
                    }
                    SubagentEvent::Inspect(request) => {
                        let found = listed
                            .borrow()
                            .iter()
                            .find(|inspection| {
                                inspection.snapshot.subagent_id == request.subagent_id
                            })
                            .cloned();
                        let _ = request.respond_to.send(found);
                    }
                    _ => {}
                }
            }
        });
        actor
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tick_enqueues_one_reminder_until_progress_or_interval() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let now = crate::session::subagent_activity::epoch_ms_now();
                let listed = Rc::new(RefCell::new(Vec::new()));
                let actor = actor_with_listing(Rc::clone(&listed)).await;
                let parent = actor.session_info.id.0.to_string();
                listed.borrow_mut().push(running_inspection(
                    &parent,
                    "agent-1",
                    "attempt-1",
                    7,
                    false,
                    now.saturating_sub(16 * MINUTE_MS),
                    now.saturating_sub(20 * MINUTE_MS),
                ));
                actor.state.lock().await.notifications_suppressed = true;
                actor
                    .last_live_orphan_reconcile
                    .set(Some(std::time::Instant::now()));

                let mut monitor = SubagentStallMonitor::default();
                let (completion_tx, _completion_rx) = mpsc::unbounded_channel();
                actor
                    .run_subagent_stall_tick(&mut monitor, completion_tx.clone())
                    .await;

                {
                    let state = actor.state.lock().await;
                    assert_eq!(state.pending_notifications.len(), 1);
                    let notification = &state.pending_notifications[0];
                    assert_eq!(notification.priority, NotificationPriority::Later);
                    match &notification.source {
                        NotificationSource::SubagentStall {
                            task_id,
                            attempt_id,
                            progress_seq,
                        } => {
                            assert_eq!(task_id, "agent-1");
                            assert_eq!(attempt_id.as_deref(), Some("attempt-1"));
                            assert_eq!(*progress_seq, 7);
                        }
                        other => panic!("unexpected source: {other:?}"),
                    }
                    let text = notification
                        .prompt_blocks
                        .iter()
                        .filter_map(|block| match block {
                            acp::ContentBlock::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<String>();
                    assert!(text.contains("<task-id>agent-1</task-id>"));
                    assert!(text.contains("This is a status report, not a failure."));
                    assert!(!text.contains("<task-notification>"));
                }

                // Same progress before the next interval must not enqueue another report.
                actor
                    .run_subagent_stall_tick(&mut monitor, completion_tx)
                    .await;
                assert_eq!(actor.state.lock().await.pending_notifications.len(), 1);
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn prune_drops_stale_and_superseded_but_keeps_others() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let now = crate::session::subagent_activity::epoch_ms_now();
                let listed = Rc::new(RefCell::new(Vec::new()));
                let actor = actor_with_listing(Rc::clone(&listed)).await;
                let parent = actor.session_info.id.0.to_string();
                listed.borrow_mut().push(running_inspection(
                    &parent,
                    "agent-live",
                    "attempt-1",
                    5,
                    false,
                    now.saturating_sub(16 * MINUTE_MS),
                    now.saturating_sub(20 * MINUTE_MS),
                ));
                listed.borrow_mut().push(running_inspection(
                    &parent,
                    "agent-waiting",
                    "attempt-1",
                    3,
                    true,
                    now.saturating_sub(16 * MINUTE_MS),
                    now.saturating_sub(20 * MINUTE_MS),
                ));

                {
                    let mut state = actor.state.lock().await;
                    state.pending_notifications.push(stall_notification(
                        "stale-seq",
                        "agent-live",
                        "attempt-1",
                        1,
                    ));
                    state.pending_notifications.push(bash_completion("bash-1"));
                    state.pending_notifications.push(stall_notification(
                        "live-first",
                        "agent-live",
                        "attempt-1",
                        5,
                    ));
                    state.pending_notifications.push(stall_notification(
                        "gone",
                        "agent-gone",
                        "attempt-1",
                        1,
                    ));
                    state.pending_notifications.push(stall_notification(
                        "waiting",
                        "agent-waiting",
                        "attempt-1",
                        3,
                    ));
                    state.pending_notifications.push(stall_notification(
                        "live-last",
                        "agent-live",
                        "attempt-1",
                        5,
                    ));
                }

                actor.prune_stale_stall_notifications().await;

                let state = actor.state.lock().await;
                let kinds = state
                    .pending_notifications
                    .iter()
                    .map(|notification| match &notification.source {
                        NotificationSource::BashTaskCompleted { task_id } => {
                            format!("bash:{task_id}")
                        }
                        NotificationSource::SubagentStall {
                            task_id,
                            progress_seq,
                            ..
                        } => format!("stall:{task_id}:{progress_seq}:{}", notification.prompt_id),
                        other => format!("other:{other:?}"),
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    kinds,
                    vec![
                        "bash:bash-1".to_string(),
                        "stall:agent-live:5:live-last".to_string(),
                    ]
                );
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn prune_drops_stall_notifications_when_lookup_unavailable() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
                let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
                let actor = Arc::new(
                    super::super::support::create_test_actor(
                        0,
                        256_000,
                        85,
                        gateway_tx,
                        persistence_tx,
                    )
                    .await,
                );
                {
                    let mut state = actor.state.lock().await;
                    state.pending_notifications.push(stall_notification(
                        "s1",
                        "agent-1",
                        "attempt-1",
                        1,
                    ));
                    state.pending_notifications.push(bash_completion("bash-1"));
                }

                actor.prune_stale_stall_notifications().await;

                let state = actor.state.lock().await;
                assert_eq!(state.pending_notifications.len(), 1);
                assert!(matches!(
                    &state.pending_notifications[0].source,
                    NotificationSource::BashTaskCompleted { .. }
                ));
            })
            .await;
    }
}
