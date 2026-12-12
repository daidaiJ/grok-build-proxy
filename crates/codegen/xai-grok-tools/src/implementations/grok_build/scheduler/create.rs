use crate::types::requirements::{Expr, ToolRequirement};

use crate::types::tool::{ToolKind, ToolNamespace};

use super::interval::{parse_schedule, schedule_to_human};
use super::types::{ScheduledTask, SchedulerCommand, SchedulerHandle, scheduler_tool_error};

// Canonical /loop wording lives in the light API crate so other consumers can
// link it without the tools implementation crate; re-exported to keep paths stable.
pub use xai_grok_tools_api::slash_commands::{
    SCHEDULER_CREATE_TOOL_NAME, loop_schedule_instruction, loop_usage_message,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SchedulerCreateInput {
    #[serde(default)]
    #[schemars(
        description = "Id of an existing task to update in place: provided fields replace old \
                       values, omitted ones are unchanged, the schedule keeps its phase, and an \
                       unknown id errors. Omit to create a task."
    )]
    pub task_id: Option<String>,

    #[serde(default, alias = "interval")]
    #[schemars(
        description = "When to run: an interval like \"5m\", \"2h\", \"1d\", or a local \
                       wall-clock time like \"19:00\" (every day) or \"weekdays 19:00\" \
                       (Monday-Friday). Required to create; optional with task_id"
    )]
    pub schedule: Option<String>,

    #[serde(default)]
    #[schemars(description = "The prompt text to execute on each scheduled fire. \
                       Required to create; optional with task_id")]
    pub prompt: Option<String>,

    #[serde(
        default = "default_true",
        deserialize_with = "crate::types::schema::deserialize_lenient_bool"
    )]
    #[schemars(skip)]
    pub recurring: bool,

    /// Whether the task persists across sessions. Default false (session-only).
    #[serde(
        default,
        deserialize_with = "crate::types::schema::deserialize_lenient_option_bool"
    )]
    #[schemars(
        description = "Whether the task persists across sessions. Default: false. \
                       Create-only: ignored with task_id"
    )]
    pub durable: Option<bool>,

    /// Whether to fire immediately on creation. Default false (wait for the
    /// first scheduled time — a "scheduled" task should not run on creation
    /// unless explicitly asked to).
    #[serde(
        default,
        deserialize_with = "crate::types::schema::deserialize_lenient_bool"
    )]
    #[schemars(
        description = "Whether to fire immediately on creation (true) or wait for the first \
                       scheduled time (false). Default: false. Create-only: ignored with task_id"
    )]
    pub fire_immediately: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SchedulerCreateOutput {
    pub id: String,
    pub human_schedule: String,
    #[serde(default)]
    pub updated: bool,
}

impl xai_tool_runtime::ToolOutput for SchedulerCreateOutput {}

#[derive(Debug, Default)]
pub struct SchedulerCreateTool;

impl crate::types::tool_metadata::ToolMetadata for SchedulerCreateTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Other
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::GrokBuild
    }

    fn description_template(&self) -> &str {
        // Formatted once so the TTL copy is derived from RECURRING_TASK_TTL_DAYS instead of
        // being pinned by a duplicate literal.
        static DESCRIPTION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            format!(
                r#"Create a scheduled task that runs a prompt on a recurring schedule, or update an existing one in place.

Use this tool when a user asks you to loop, repeat, or schedule a prompt or a task -- including calendar-like requests such as "every weekday at 19:00".

Set fire_immediately: true to also fire once on creation; by default the first run waits for the next scheduled time.

To change an existing task, pass its task_id: provided fields replace old values, omitted ones are unchanged. An unknown id errors.

Usage notes:
- Interval format: "5m" (minutes), "2h" (hours), "1d" (days), "60s" (seconds, min 60)
- Wall-clock format, in the host's local time: "19:00" (every day) or "weekdays 19:00" (Monday-Friday)
- Maximum 50 scheduled tasks at once
- Interval tasks auto-expire after {} days; wall-clock schedules run until deleted
- For one-time delayed work, run a background terminal command (e.g. `sleep 1800 && <command>`) instead; its completion notifies you"#,
                super::types::RECURRING_TASK_TTL_DAYS
            )
        });
        &DESCRIPTION
        // TODO: scheduler tools share ToolKind::Other so they can't be template-ized
        // via ${{ tools.by_kind.* }}. If tool name randomization is needed, add
        // dedicated ToolKind variants (SchedulerCreate, SchedulerDelete, SchedulerList).
    }

    fn emitted_notifications(&self) -> &'static [&'static str] {
        &["ScheduledTaskCreated"]
    }

    fn requires_expr(&self) -> Expr<ToolRequirement> {
        super::scheduler_bundle_requires_expr()
    }
}

impl xai_tool_runtime::Tool for SchedulerCreateTool {
    type Args = SchedulerCreateInput;
    type Output = SchedulerCreateOutput;

    fn id(&self) -> xai_tool_protocol::ToolId {
        xai_tool_protocol::ToolId::new(SCHEDULER_CREATE_TOOL_NAME).expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::xai_tool_runtime::ListToolsContext,
    ) -> xai_tool_types::ToolDescription {
        xai_tool_types::ToolDescription::new(
            "scheduler_create",
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> xai_tool_protocol::ToolCapabilities {
        xai_tool_protocol::ToolCapabilities {
            is_read_only: false,
            tool_scope: Some(xai_tool_protocol::ToolScope::Write),
            ..Default::default()
        }
    }

    #[tracing::instrument(
        name = "tool.scheduler_create",
        skip_all,
        fields(schedule = input.schedule.as_deref().unwrap_or(""), task_id = input.task_id.as_deref().unwrap_or(""))
    )]
    async fn run(
        &self,
        ctx: xai_tool_runtime::ToolCallContext,
        input: SchedulerCreateInput,
    ) -> Result<SchedulerCreateOutput, xai_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;
        let resources = shared_resources(&ctx)?;

        let schedule = input
            .schedule
            .as_deref()
            .map(parse_schedule)
            .transpose()
            .map_err(|e| xai_tool_runtime::ToolError::invalid_arguments(e.to_string()))?;

        let sender = {
            let res = resources.lock().await;
            res.get::<SchedulerHandle>()
                .ok_or_else(|| {
                    xai_tool_runtime::ToolError::custom("missing_resource", "SchedulerHandle")
                })?
                .0
                .clone()
        };

        let send_and_wait = |cmd: SchedulerCommand,
                             reply_rx: tokio::sync::oneshot::Receiver<
            Result<ScheduledTask, super::types::SchedulerError>,
        >| async move {
            sender.send(cmd).map_err(|_| {
                xai_tool_runtime::ToolError::custom("process_manager", "Scheduler actor stopped")
            })?;
            reply_rx
                .await
                .map_err(|_| {
                    xai_tool_runtime::ToolError::custom(
                        "process_manager",
                        "Scheduler actor dropped reply",
                    )
                })?
                .map_err(scheduler_tool_error)
        };

        if let Some(task_id) = input.task_id {
            if input.prompt.is_none() && schedule.is_none() {
                return Err(xai_tool_runtime::ToolError::invalid_arguments(
                    "nothing to update: provide schedule and/or prompt alongside task_id",
                ));
            }
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            let updated = match schedule {
                Some(schedule) => {
                    send_and_wait(
                        SchedulerCommand::Patch {
                            id: task_id,
                            prompt: input.prompt,
                            schedule,
                            reply: reply_tx,
                        },
                        reply_rx,
                    )
                    .await?
                }
                None => {
                    send_and_wait(
                        SchedulerCommand::Update {
                            id: task_id,
                            prompt: input.prompt,
                            interval_secs: None,
                            reply: reply_tx,
                        },
                        reply_rx,
                    )
                    .await?
                }
            };

            let human_schedule = schedule_to_human(updated.effective_schedule());
            return Ok(SchedulerCreateOutput {
                id: updated.id,
                human_schedule,
                updated: true,
            });
        }

        if !input.recurring {
            return Err(xai_tool_runtime::ToolError::invalid_arguments(
                "one-shot tasks are not supported; run a background terminal command instead \
                 (`sleep <secs> && <command>`, background: true) or do the work now",
            ));
        }

        let schedule = schedule.ok_or_else(|| {
            xai_tool_runtime::ToolError::invalid_arguments(
                "schedule is required when creating a task",
            )
        })?;
        let prompt = input.prompt.ok_or_else(|| {
            xai_tool_runtime::ToolError::invalid_arguments(
                "prompt is required when creating a task",
            )
        })?;

        let durable = input.durable.unwrap_or(false);
        let task = ScheduledTask::with_schedule(
            schedule,
            prompt,
            true,
            durable,
            input.fire_immediately,
        );

        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let created = send_and_wait(
            SchedulerCommand::Create {
                task,
                reply: reply_tx,
            },
            reply_rx,
        )
        .await?;

        Ok(SchedulerCreateOutput {
            id: created.id,
            human_schedule: schedule_to_human(schedule),
            updated: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::TaskSchedule;
    use super::*;
    use crate::implementations::grok_build::scheduler::actor::SchedulerActor;
    use chrono::{Datelike, Local, Timelike};
    use crate::notification::types::ToolNotificationHandle;
    use crate::types::resources::{Resources, SharedResources, State};
    use crate::types::tool_metadata::test_ctx;
    use xai_tool_runtime::Tool;

    fn scheduler_resources() -> (SharedResources, tokio_util::sync::CancellationToken) {
        let mut resources = Resources::new();
        resources.register_state::<super::super::types::SchedulerState>();
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        resources.insert(SchedulerHandle(cmd_tx));
        let shared = resources.into_shared();

        let (notif_handle, _notif_rx) = ToolNotificationHandle::channel();
        let cancel_token = tokio_util::sync::CancellationToken::new();
        let actor = SchedulerActor {
            resources: shared.clone(),
            resources_persistence: std::sync::Arc::new(
                crate::persistence::ResourcesPersistence::noop(),
            ),
            notification_handle: notif_handle,
            cmd_rx,
            cancel_token: cancel_token.clone(),
            clock: Default::default(),
            pending_removal: None,
            blocked_expiries: Default::default(),
        };
        tokio::spawn(actor.run());
        (shared, cancel_token)
    }

    fn input(json: serde_json::Value) -> SchedulerCreateInput {
        serde_json::from_value(json).expect("valid input json")
    }

    async fn task_count(resources: &SharedResources) -> usize {
        let res = resources.lock().await;
        res.get::<State<super::super::types::SchedulerState>>()
            .map(|s| s.tasks.len())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn create_requires_interval_and_prompt() {
        let (resources, cancel) = scheduler_resources();

        let err = SchedulerCreateTool
            .run(test_ctx(resources.clone()), input(serde_json::json!({})))
            .await
            .expect_err("create without interval must fail");
        assert!(err.to_string().contains("schedule is required"));

        let err = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({"interval": "5m"})),
            )
            .await
            .expect_err("create without prompt must fail");
        assert!(err.to_string().contains("prompt is required"));

        assert_eq!(task_count(&resources).await, 0);
        cancel.cancel();
    }

    #[tokio::test]
    async fn recurring_false_errors_with_sleep_guidance() {
        let (resources, cancel) = scheduler_resources();

        let err = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({
                    "interval": "5m", "prompt": "check", "recurring": false
                })),
            )
            .await
            .expect_err("one-shot must be rejected");
        assert!(err.to_string().contains("sleep"), "steers to sleep: {err}");
        assert_eq!(task_count(&resources).await, 0);
        cancel.cancel();
    }

    #[tokio::test]
    async fn update_unknown_task_id_errors_and_never_creates() {
        let (resources, cancel) = scheduler_resources();

        let err = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({
                    "task_id": "nonexistent", "prompt": "new prompt"
                })),
            )
            .await
            .expect_err("unknown id must error");
        assert!(err.to_string().contains("no scheduled task with id"));
        assert_eq!(
            task_count(&resources).await,
            0,
            "strict update must not fall back to create"
        );
        cancel.cancel();
    }

    #[tokio::test]
    async fn update_ignores_legacy_recurring_flag() {
        let (resources, cancel) = scheduler_resources();

        let created = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({"interval": "5m", "prompt": "check deploy"})),
            )
            .await
            .expect("create succeeds");

        let updated = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({
                    "task_id": created.id, "interval": "10m", "recurring": false
                })),
            )
            .await
            .expect("update succeeds despite legacy flag");
        assert!(updated.updated);
        assert_eq!(updated.human_schedule, "every 10 minutes");
        cancel.cancel();
    }

    #[tokio::test]
    async fn update_with_no_patch_fields_errors() {
        let (resources, cancel) = scheduler_resources();

        let err = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({"task_id": "abc123"})),
            )
            .await
            .expect_err("empty patch must error");
        assert!(err.to_string().contains("nothing to update"));
        cancel.cancel();
    }

    #[tokio::test]
    async fn create_then_update_patches_in_place() {
        let (resources, cancel) = scheduler_resources();

        let created = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({"interval": "5m", "prompt": "check deploy"})),
            )
            .await
            .expect("create succeeds");
        assert!(!created.updated);
        assert_eq!(created.human_schedule, "every 5 minutes");

        let updated = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({"task_id": created.id, "interval": "10m"})),
            )
            .await
            .expect("update succeeds");
        assert!(updated.updated);
        assert_eq!(updated.id, created.id, "identity preserved");
        assert_eq!(updated.human_schedule, "every 10 minutes");
        assert_eq!(task_count(&resources).await, 1, "no second task");
        cancel.cancel();
    }

    #[tokio::test]
    async fn create_accepts_a_weekday_wall_clock_schedule() {
        let (resources, cancel) = scheduler_resources();

        let created = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({
                    "schedule": "weekdays 19:00", "prompt": "summarize the workday"
                })),
            )
            .await
            .expect("wall-clock create succeeds");
        assert_eq!(created.human_schedule, "every weekday at 19:00");
        assert!(!created.updated);
        cancel.cancel();
    }

    /// Mock of the `/loop` skill path: the instruction the model sees, the tool call it
    /// makes for "workday evenings at 7pm", and the task that lands in the scheduler.
    #[tokio::test]
    async fn skill_mock_schedules_a_weekday_work_report() {
        let (resources, cancel) = scheduler_resources();

        let instruction = super::loop_schedule_instruction(
            "workday evenings at 7pm summarize today's work and write the report",
        );
        assert!(instruction.contains("weekdays HH:MM"));
        assert!(instruction.contains("scheduler_create"));

        let created = SchedulerCreateTool
            .run(
                test_ctx(resources.clone()),
                input(serde_json::json!({
                    "schedule": "weekdays 19:00",
                    "prompt": "Use the daily-report skill: index new logs, aggregate them, and write today's report.",
                    "fire_immediately": false
                })),
            )
            .await
            .expect("weekday schedule is accepted");
        assert_eq!(created.human_schedule, "every weekday at 19:00");

        let res = resources.lock().await;
        let state = res
            .get::<State<super::super::types::SchedulerState>>()
            .expect("scheduler state");
        let task = state.tasks.first().expect("one task");
        assert_eq!(
            task.effective_schedule(),
            TaskSchedule::Weekdays {
                hour: 19,
                minute: 0
            }
        );
        let next = task.next_fire_at().with_timezone(&Local);
        assert_eq!((next.hour(), next.minute()), (19, 0));
        assert!(
            matches!(
                next.weekday(),
                chrono::Weekday::Mon
                    | chrono::Weekday::Tue
                    | chrono::Weekday::Wed
                    | chrono::Weekday::Thu
                    | chrono::Weekday::Fri
            ),
            "next fire must land on a workday: {next}"
        );
        cancel.cancel();
    }

    #[test]
    fn schema_hides_recurring_and_advertises_the_schedule() {
        let schema = schemars::schema_for!(SchedulerCreateInput);
        let json = serde_json::to_string(&schema).unwrap();
        assert!(
            !json.contains("recurring"),
            "recurring must not be advertised: {json}"
        );
        assert!(json.contains("\"schedule\""));
        assert!(json.contains("task_id"));
    }

    #[test]
    fn loop_usage_message_has_no_host_default() {
        let usage = loop_usage_message();
        assert!(usage.contains("Usage: /loop"));
        assert!(
            !usage.contains("10m"),
            "usage must not claim a default: {usage}"
        );
    }

    #[test]
    fn loop_schedule_instruction_holds_invariants() {
        let args = "every 30 minutes do x";
        let instr = loop_schedule_instruction(args);
        assert!(
            !instr.contains("10m"),
            "instruction must not default: {instr}"
        );
        assert!(instr.contains("Deriving the schedule"));
        assert!(instr.contains("<number><unit>"));
        assert!(instr.contains("ask the user for it"));
        assert!(instr.contains("Do NOT execute the prompt inline"));
        // Raw request forwarded verbatim for the model to parse.
        assert!(instr.contains(args));
    }
}
