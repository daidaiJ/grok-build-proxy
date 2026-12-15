use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SchedulerVersion {
    generation: uuid::Uuid,
    revision: u64,
}

impl SchedulerVersion {
    pub(super) fn generation(self) -> String {
        self.generation.to_string()
    }

    pub(super) fn revision(self) -> u64 {
        self.revision
    }

    pub(super) fn generation_id(self) -> uuid::Uuid {
        self.generation
    }

    #[cfg(test)]
    pub(super) fn from_parts(generation: uuid::Uuid, revision: u64) -> Self {
        Self {
            generation,
            revision,
        }
    }
}

#[derive(Debug)]
pub(crate) struct SchedulerClock {
    version: SchedulerVersion,
}

#[derive(Debug)]
pub(crate) struct SchedulerReservation {
    source: SchedulerVersion,
    generation: uuid::Uuid,
    next_revision: u64,
    remaining: u64,
    rollover: Option<GenerationRollover>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GenerationRollover {
    pub(crate) old_generation: uuid::Uuid,
    pub(crate) new_generation: uuid::Uuid,
}

pub(crate) struct SchedulerCommit {
    pub(crate) version: SchedulerVersion,
    pub(crate) rollover: Option<GenerationRollover>,
}

impl SchedulerReservation {
    pub(crate) fn version_at(&self, offset: u64) -> SchedulerVersion {
        assert!(
            offset < self.remaining,
            "scheduler reservation offset is exhausted"
        );
        SchedulerVersion {
            generation: self.generation,
            revision: self.next_revision + offset,
        }
    }

    pub(crate) fn commit_next(&mut self, clock: &mut SchedulerClock) -> SchedulerCommit {
        assert!(self.remaining > 0, "scheduler reservation is exhausted");
        let rollover = self.rollover;
        let expected_source = rollover.map_or(
            SchedulerVersion {
                generation: self.generation,
                revision: self.next_revision - 1,
            },
            |_| self.source,
        );
        assert_eq!(
            clock.version, expected_source,
            "stale scheduler reservation"
        );

        let version = self.version_at(0);
        clock.version = version;
        self.rollover = None;
        self.remaining -= 1;
        if self.remaining > 0 {
            self.next_revision = self
                .next_revision
                .checked_add(1)
                .expect("preflighted revision");
        }
        SchedulerCommit { version, rollover }
    }
}

impl SchedulerClock {
    pub(crate) fn new() -> Self {
        Self {
            version: SchedulerVersion {
                generation: uuid::Uuid::now_v7(),
                revision: 0,
            },
        }
    }

    pub(crate) fn snapshot(&self) -> SchedulerVersion {
        self.version
    }

    pub(crate) fn prepare_transition(&self, count: usize) -> SchedulerReservation {
        assert!(
            count > 0 && count <= MAX_SCHEDULER_TRANSITIONS,
            "invalid scheduler reservation size"
        );
        let count = count as u64;
        let rollover =
            self.version
                .revision
                .checked_add(count)
                .is_none()
                .then(|| GenerationRollover {
                    old_generation: self.version.generation,
                    new_generation: uuid::Uuid::now_v7(),
                });
        SchedulerReservation {
            source: self.version,
            generation: rollover
                .map(|rollover| rollover.new_generation)
                .unwrap_or(self.version.generation),
            next_revision: if rollover.is_some() {
                1
            } else {
                self.version.revision + 1
            },
            remaining: count,
            rollover,
        }
    }

    #[cfg(test)]
    pub(super) fn at_revision_for_test(revision: u64) -> Self {
        let mut clock = Self::new();
        clock.version.revision = revision;
        clock
    }
}

impl Default for SchedulerClock {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(thiserror::Error, Debug)]
pub enum SchedulerError {
    #[error("invalid interval: {0}")]
    InvalidInterval(String),

    #[error("maximum of {0} scheduled tasks reached")]
    TaskLimitReached(usize),

    #[error("no scheduled task with id {0}; call scheduler_list to see active task ids")]
    TaskNotFound(String),

    #[error("failed to persist scheduler resources: {0}")]
    Persistence(#[source] std::io::Error),

    #[error("failed to publish scheduler tombstone: {0}")]
    Notification(#[source] crate::notification::NotificationAcknowledgementError),

    #[error("durable scheduler removal requires an acknowledging notification consumer")]
    NoDurableNotificationConsumer,

    #[error("scheduler removal for {0} is pending")]
    RemovalPending(String),

    #[error("scheduler removal cancelled")]
    Cancelled,

    #[error("scheduler removal timed out")]
    Timeout,
}

pub fn scheduler_tool_error(error: SchedulerError) -> xai_tool_runtime::ToolError {
    let code = match &error {
        SchedulerError::InvalidInterval(_)
        | SchedulerError::TaskLimitReached(_)
        | SchedulerError::TaskNotFound(_) => "scheduler_invalid_request",
        SchedulerError::Persistence(_) => "scheduler_persistence",
        SchedulerError::Notification(_) => "scheduler_notification",
        SchedulerError::NoDurableNotificationConsumer => "scheduler_durability_unavailable",
        SchedulerError::RemovalPending(_) => "scheduler_removal_pending",
        SchedulerError::Cancelled => "scheduler_cancelled",
        SchedulerError::Timeout => "scheduler_timeout",
    };
    xai_tool_runtime::ToolError::custom(code, error.to_string())
}

/// How a recurring task decides when to fire next.
///
/// Outcome of one gate run. Only `delivered` reaches the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GateOutcome {
    Quiet,
    Delivered,
    Failed,
}

/// Running summary of a task's gate, persisted with the task so
/// `scheduler_list` can report "quiet xN, last delivered ..." without a run log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateStatus {
    /// When the most recent gate finished.
    pub last_at: DateTime<Utc>,
    pub last_outcome: GateOutcome,
    /// Quiet fires since the last delivery; reset when the gate delivers.
    #[serde(default)]
    pub quiet_since_delivery: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_delivered_at: Option<DateTime<Utc>>,
    /// Failed fires since the last quiet or delivered one. A notice is delivered
    /// when the streak starts; the rest are counted here silently.
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// How a recurring task decides when to fire next.
///
/// `Interval` keeps the original "every N seconds" behavior. `Daily` and `Weekdays` are
/// wall-clock schedules in the host's local time; they survive DST changes because the next
/// occurrence is recomputed from the local calendar rather than by adding fixed seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TaskSchedule {
    /// Fixed spacing between fires.
    Interval { seconds: u64 },
    /// Every day at `hour:minute` local time.
    Daily { hour: u8, minute: u8 },
    /// Monday through Friday at `hour:minute` local time.
    Weekdays { hour: u8, minute: u8 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    pub id: String,
    /// Interval seconds. Kept for state written before [`TaskSchedule`] existed and as a
    /// rollback-friendly fallback; wall-clock tasks store 86400 here.
    pub interval_secs: u64,
    /// Wall-clock schedule. `None` means the legacy interval-only shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<TaskSchedule>,
    pub prompt: String,
    #[serde(default = "default_recurring")]
    pub recurring: bool,
    #[serde(default)]
    pub durable: bool,
    pub created_at: DateTime<Utc>,
    pub last_fired_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_subagent_id: Option<String>,
    #[serde(default)]
    pub iterations_since_fresh: u32,
    /// Set when the prompt is patched: the next fire starts a fresh transcript instead of resuming
    /// the old task's. The anchor itself is kept until then so the in-flight guard can still see a
    /// running iteration.
    #[serde(default)]
    pub chain_reset_pending: bool,
    /// A create with `fire_immediately` wants the first tick to run now, on top of whatever the
    /// regular schedule says. Cleared when the fire is recorded.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fire_immediately_pending: bool,
    /// Shell command run before each fire. Quiet stdout skips the fire; output is attached to the
    /// prompt as data. See `scheduler::gate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_status: Option<GateStatus>,
}

pub const LOOP_FRESH_CHAIN_EVERY: u32 = 10;

pub const LOOP_COMPLETION_OUTPUT_CAP: usize = 4_000;

/// Prompt cap shared by `scheduler_create` creates and in-place updates.
pub const MAX_TASK_PROMPT_BYTES: usize = 8 * 1024;

/// How long an interval-based recurring task lives before auto-expiry. Single source of truth
/// for the TTL: task construction stamps `expires_at = now + days(this)`, and user-facing copy
/// (pager notice, tool descriptions) must read the same constant so the number cannot drift.
/// Wall-clock schedules do not expire; a daily report is meant to keep running until deleted.
pub const RECURRING_TASK_TTL_DAYS: i64 = 7;

const MAX_SCHEDULER_TRANSITIONS: usize = 50;

fn default_recurring() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Next local `hour:minute` strictly after `anchor`, in UTC. Weekday schedules skip Sat/Sun.
fn next_wall_clock_after(
    anchor: DateTime<Utc>,
    hour: u8,
    minute: u8,
    weekdays_only: bool,
) -> DateTime<Utc> {
    use chrono::{Datelike, Local, TimeZone, Weekday};

    let anchor_local = anchor.with_timezone(&Local);
    let mut date = anchor_local.date_naive();
    // A week covers the longest skip (Friday evening -> Monday), plus room for DST retries.
    for _ in 0..8 {
        if weekdays_only && matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
            let Some(next) = date.succ_opt() else { break };
            date = next;
            continue;
        }
        let Some(naive) = date.and_hms_opt(u32::from(hour), u32::from(minute), 0) else {
            break;
        };
        let candidate = match Local.from_local_datetime(&naive) {
            chrono::LocalResult::Single(dt) => dt,
            chrono::LocalResult::Ambiguous(earliest, _) => earliest,
            // The local time was skipped by a DST jump; try the next day.
            chrono::LocalResult::None => {
                let Some(next) = date.succ_opt() else { break };
                date = next;
                continue;
            }
        };
        let candidate_utc = candidate.with_timezone(&Utc);
        if candidate_utc > anchor {
            return candidate_utc;
        }
        let Some(next) = date.succ_opt() else {
            return candidate_utc;
        };
        date = next;
    }
    // Only reachable at the calendar edge or in a pathological timezone.
    anchor + chrono::Duration::days(1)
}

impl ScheduledTask {
    pub fn new(interval_secs: u64, prompt: String, recurring: bool, durable: bool) -> Self {
        Self::with_fire_immediately(interval_secs, prompt, recurring, durable, false)
    }

    pub fn with_fire_immediately(
        interval_secs: u64,
        prompt: String,
        recurring: bool,
        durable: bool,
        fire_immediately: bool,
    ) -> Self {
        Self::with_schedule(
            TaskSchedule::Interval {
                seconds: interval_secs,
            },
            prompt,
            recurring,
            durable,
            fire_immediately,
        )
    }

    pub fn with_schedule(
        schedule: TaskSchedule,
        prompt: String,
        recurring: bool,
        durable: bool,
        fire_immediately: bool,
    ) -> Self {
        let now = Utc::now();
        let interval_secs = match schedule {
            TaskSchedule::Interval { seconds } => seconds,
            // Legacy readers only understand `intervalSecs`; a day is the closest fallback.
            TaskSchedule::Daily { .. } | TaskSchedule::Weekdays { .. } => 86_400,
        };
        Self {
            id: uuid::Uuid::now_v7().to_string(),
            interval_secs,
            schedule: Some(schedule),
            prompt,
            recurring,
            durable,
            created_at: now,
            last_fired_at: None,
            expires_at: match schedule {
                TaskSchedule::Interval { .. } if recurring => {
                    Some(now + chrono::Duration::days(RECURRING_TASK_TTL_DAYS))
                }
                // Wall-clock schedules are calendar jobs; they run until deleted.
                TaskSchedule::Daily { .. } | TaskSchedule::Weekdays { .. } => None,
                TaskSchedule::Interval { .. } => None,
            },
            last_subagent_id: None,
            iterations_since_fresh: 0,
            chain_reset_pending: false,
            fire_immediately_pending: fire_immediately,
            gate: None,
            gate_status: None,
        }
    }

    /// The schedule this task follows, synthesizing the legacy interval when state predates it.
    pub fn effective_schedule(&self) -> TaskSchedule {
        self.schedule.unwrap_or(TaskSchedule::Interval {
            seconds: self.interval_secs,
        })
    }

    /// Next fire time, computed from `last_fired_at` (or `created_at` if never fired).
    pub fn next_fire_at(&self) -> DateTime<Utc> {
        self.next_fire_at_at(Utc::now())
    }

    /// Next fire time evaluated against a single captured clock reading. Due checks must use this
    /// instead of calling `next_fire_at()` after capturing `now`: an immediate fire is "due now",
    /// so recomputing it later would always land just after `now` and never compare as due.
    pub fn next_fire_at_at(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        if self.fire_immediately_pending {
            return now;
        }
        let anchor = self.last_fired_at.unwrap_or(self.created_at);
        match self.effective_schedule() {
            TaskSchedule::Interval { seconds } => {
                anchor + chrono::Duration::seconds(seconds as i64)
            }
            TaskSchedule::Daily { hour, minute } => {
                next_wall_clock_after(anchor, hour, minute, false)
            }
            TaskSchedule::Weekdays { hour, minute } => {
                next_wall_clock_after(anchor, hour, minute, true)
            }
        }
    }

    /// Next moment the actor must wake for this task: the sooner of the next fire and the auto-expiry deadline. Sleeping
    /// purely on `next_fire_at` would let a task whose interval stretches past `expires_at` outlive the TTL (an 8-day
    /// interval must still expire at day 7, not when its first fire comes due).
    pub fn next_wake_at(&self) -> DateTime<Utc> {
        self.next_wake_at_at(Utc::now())
    }

    /// Clock-consistent variant of `next_wake_at` for scheduling and due checks.
    pub fn next_wake_at_at(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self.expires_at {
            Some(expires_at) => self.next_fire_at_at(now).min(expires_at),
            None => self.next_fire_at_at(now),
        }
    }

    /// Whether this task has expired (recurring tasks only).
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|exp| now >= exp)
    }

    /// The next run still to come; `None` for an expired task or a one-shot that already ran.
    pub fn pending_fire_at(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if self.is_expired(now) || (!self.recurring && self.last_fired_at.is_some()) {
            return None;
        }
        Some(self.next_fire_at_at(now))
    }
}

/// Persisted state for the scheduler, stored via Resources + ResourcesPersistence.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SchedulerState {
    #[serde(default)]
    pub tasks: Vec<ScheduledTask>,
    #[serde(
        default,
        rename = "occurrenceJournal",
        skip_serializing_if = "super::occurrence_journal::OccurrenceJournal::is_empty"
    )]
    pub(crate) occurrence_journal: super::occurrence_journal::OccurrenceJournal,
}

crate::register_resource!("grok_build", "Scheduler", SchedulerState);

#[derive(Debug, Clone)]
pub struct SchedulerSnapshot {
    // Consumed by the authoritative scheduler snapshot layer in the next migration PR.
    #[allow(dead_code)]
    pub(crate) version: SchedulerVersion,
    pub tasks: Vec<ScheduledTask>,
}

/// Handle for tools to communicate with the SchedulerActor.
/// Ephemeral -- not serialized, not persisted. Inserted via `resources.insert()`.
#[derive(Clone)]
pub struct SchedulerHandle(pub mpsc::UnboundedSender<SchedulerCommand>);

pub enum SchedulerCommand {
    Create {
        task: ScheduledTask,
        reply: oneshot::Sender<Result<ScheduledTask, SchedulerError>>,
    },
    Update {
        id: String,
        prompt: Option<String>,
        interval_secs: Option<u64>,
        /// `Some("")` clears the gate; `None` leaves it unchanged.
        gate: Option<String>,
        reply: oneshot::Sender<Result<ScheduledTask, SchedulerError>>,
    },
    /// Replace the schedule and/or prompt in one transition. The tool uses this for
    /// wall-clock schedules and for explicit interval changes.
    Patch {
        id: String,
        prompt: Option<String>,
        schedule: TaskSchedule,
        /// `Some("")` clears the gate; `None` leaves it unchanged.
        gate: Option<String>,
        reply: oneshot::Sender<Result<ScheduledTask, SchedulerError>>,
    },
    Delete {
        id: String,
        reply: oneshot::Sender<Result<bool, SchedulerError>>,
    },
    List {
        reply: oneshot::Sender<SchedulerSnapshot>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Local, TimeZone, Timelike, Weekday};

    #[test]
    fn new_recurring_task_has_ttl_expiry() {
        let task = ScheduledTask::new(300, "check deploy".into(), true, false);
        assert!(task.expires_at.is_some());
        let expiry = task.expires_at.unwrap();
        let diff = expiry - task.created_at;
        assert_eq!(diff.num_days(), RECURRING_TASK_TTL_DAYS);
    }

    #[test]
    fn new_one_shot_task_has_no_expiry() {
        let task = ScheduledTask::new(300, "check deploy".into(), false, false);
        assert!(task.expires_at.is_none());
    }

    #[test]
    fn next_fire_at_uses_created_at_when_never_fired() {
        let task = ScheduledTask::new(300, "test".into(), true, false);
        let expected = task.created_at + chrono::Duration::seconds(300);
        assert_eq!(task.next_fire_at(), expected);
    }

    #[test]
    fn next_fire_at_uses_last_fired_at_when_present() {
        let mut task = ScheduledTask::new(300, "test".into(), true, false);
        let fired = Utc::now();
        task.last_fired_at = Some(fired);
        let expected = fired + chrono::Duration::seconds(300);
        assert_eq!(task.next_fire_at(), expected);
    }

    #[test]
    fn is_expired_returns_true_when_past_expiry() {
        let mut task = ScheduledTask::new(300, "test".into(), true, false);
        task.expires_at = Some(Utc::now() - chrono::Duration::hours(1));
        assert!(task.is_expired(Utc::now()));
    }

    #[test]
    fn is_expired_returns_false_when_before_expiry() {
        let task = ScheduledTask::new(300, "test".into(), true, false);
        assert!(!task.is_expired(Utc::now()));
    }

    #[test]
    fn is_expired_returns_false_for_one_shot() {
        let task = ScheduledTask::new(300, "test".into(), false, false);
        assert!(!task.is_expired(Utc::now()));
    }

    #[test]
    fn wall_clock_daily_fires_at_the_requested_local_time() {
        let mut task = ScheduledTask::with_schedule(
            TaskSchedule::Daily {
                hour: 19,
                minute: 0,
            },
            "report".into(),
            true,
            false,
            false,
        );
        let anchor = Local
            .with_ymd_and_hms(2026, 12, 12, 20, 30, 0)
            .single()
            .expect("valid local anchor")
            .with_timezone(&Utc);
        task.created_at = anchor;

        let next = task.next_fire_at().with_timezone(&Local);
        assert_eq!(next.date_naive(), chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap());
        assert_eq!((next.hour(), next.minute()), (19, 0));
    }

    #[test]
    fn weekday_schedule_skips_the_weekend() {
        let mut task = ScheduledTask::with_schedule(
            TaskSchedule::Weekdays {
                hour: 19,
                minute: 0,
            },
            "report".into(),
            true,
            false,
            false,
        );
        // 2026-12-12 is a Saturday.
        let anchor = Local
            .with_ymd_and_hms(2026, 12, 12, 12, 0, 0)
            .single()
            .expect("valid local anchor")
            .with_timezone(&Utc);
        task.created_at = anchor;

        let next = task.next_fire_at().with_timezone(&Local);
        assert_eq!(next.weekday(), Weekday::Mon);
        assert_eq!(next.date_naive(), chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
        assert_eq!((next.hour(), next.minute()), (19, 0));
    }

    #[test]
    fn wall_clock_tasks_do_not_expire() {
        let task = ScheduledTask::with_schedule(
            TaskSchedule::Daily {
                hour: 19,
                minute: 0,
            },
            "report".into(),
            true,
            false,
            false,
        );
        assert!(task.expires_at.is_none());
    }

    #[test]
    fn fire_immediately_pending_is_due_now() {
        let mut task = ScheduledTask::with_schedule(
            TaskSchedule::Weekdays {
                hour: 19,
                minute: 0,
            },
            "report".into(),
            true,
            false,
            true,
        );
        let before = Utc::now();
        assert!(task.next_fire_at() >= before);
        assert!(task.pending_fire_at(Utc::now()).is_some());
        assert_eq!(task.next_fire_at_at(before), before);
        assert_eq!(task.next_wake_at_at(before), before);
        assert_eq!(task.pending_fire_at(before), Some(before));

        task.fire_immediately_pending = false;
        task.last_fired_at = Some(Utc::now());
        assert!(task.next_fire_at() > Utc::now());
    }

    #[test]
    fn legacy_state_defaults_recurring_and_durable_fields() {
        let json = r#"{"id":"abc123","intervalSecs":300,"prompt":"check",
                       "createdAt":"2026-01-01T00:00:00Z",
                       "lastFiredAt":null,"expiresAt":null}"#;
        let task: ScheduledTask = serde_json::from_str(json).unwrap();
        assert!(task.recurring && !task.durable);
    }

    #[test]
    fn task_ids_are_full_unique_uuid_v7_values() {
        let first = ScheduledTask::new(300, "first".into(), true, false);
        let second = ScheduledTask::new(300, "second".into(), true, false);

        assert_ne!(first.id, second.id);
        for id in [&first.id, &second.id] {
            let parsed = uuid::Uuid::parse_str(id).unwrap();
            assert_eq!(parsed.get_version_num(), 7);
            assert_eq!(parsed.to_string(), *id);
        }
    }

    #[test]
    fn clocks_start_with_fresh_uuid_v7_generations() {
        let first = SchedulerClock::new().snapshot();
        let second = SchedulerClock::new().snapshot();

        assert_ne!(first.generation, second.generation);
        assert_eq!(first.generation.get_version_num(), 7);
        assert_eq!(first.revision(), 0);
    }

    #[test]
    fn reservation_preflights_and_commits_in_order() {
        let mut clock = SchedulerClock::new();
        let mut reservation = clock.prepare_transition(2);

        assert_eq!(clock.snapshot().revision(), 0);
        let first = reservation.commit_next(&mut clock);
        assert_eq!(first.version.revision(), 1);
        assert!(first.rollover.is_none());
        assert_eq!(reservation.commit_next(&mut clock).version.revision(), 2);
        assert_eq!(clock.snapshot().revision(), 2);

        let mut boundary = SchedulerClock::at_revision_for_test(u64::MAX - 1);
        let mut final_step = boundary.prepare_transition(1);
        assert_eq!(
            final_step.commit_next(&mut boundary).version.revision(),
            u64::MAX
        );
        let exhausted = SchedulerClock::at_revision_for_test(u64::MAX - 1);
        let old_generation = exhausted.snapshot().generation;
        let reservation = exhausted.prepare_transition(2);
        let rollover = reservation.rollover.unwrap();
        assert_eq!(rollover.old_generation, old_generation);
        assert_ne!(rollover.new_generation, old_generation);
        assert_eq!(exhausted.snapshot().revision(), u64::MAX - 1);
    }

    #[test]
    fn stale_rollover_commit_does_not_mutate_clock() {
        let mut clock = SchedulerClock::at_revision_for_test(u64::MAX);
        let mut stale = clock.prepare_transition(1);
        clock = SchedulerClock::new();
        let before = clock.snapshot();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = stale.commit_next(&mut clock);
        }));

        assert!(result.is_err());
        assert_eq!(clock.snapshot(), before);
    }
}
