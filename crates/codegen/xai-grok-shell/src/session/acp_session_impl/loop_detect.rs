//! Client-side loop detectors that cover the cases `IdenticalToolCallRun` cannot.
//!
//! Consecutive identical tool steps already get a system-reminder nudge and a hard
//! stop in `turn.rs` (action stationarity). This module adds:
//! - **ABAB alternating tool steps** (A,B,A,B,…), which evade the consecutive-equal
//!   counter. Same reminder-then-stop contract.
//! - **Content / thinking streaks** across sampling steps in one turn. xAI's
//!   `doom_loop` SSE is not available on BYOK; without this, a model that chants
//!   the same paragraph or replays the same reasoning block runs until max tokens.
//!
//! Detection is turn-scoped. Cross-turn persistence (MiMo loop-streak recovery)
//! is left out: it rewrites history and would have to join the prefix-invariant
//! tests.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};

/// Complete AB cycles before the reminder. 3 cycles = 6 steps (A B A B A B).
pub(super) const NUDGE_AFTER_ALTERNATING_CYCLES: u32 = 3;
/// Complete AB cycles before the silent hard stop.
pub(super) const HARD_STOP_ALTERNATING_CYCLES: u32 = 4;
/// Consecutive identical assistant texts before the reminder.
pub(super) const NUDGE_AFTER_CONTENT_STREAK: u32 = 3;
/// Consecutive identical assistant texts before the silent hard stop.
pub(super) const HARD_STOP_CONTENT_STREAK: u32 = 5;
/// Ignore (and reset) streaks shorter than this. Short "ok"/"done" replies are
/// not a chant, and encrypted-only reasoning items yield an empty string.
pub(super) const MIN_STREAK_CHARS: usize = 50;
/// Consecutive same-family tool errors with changing arguments before the reminder.
pub(super) const NUDGE_AFTER_SAME_ERROR_FAMILY: u32 = 4;
/// Consecutive same-family tool errors with changing arguments before the silent hard stop.
pub(super) const HARD_STOP_SAME_ERROR_FAMILY: u32 = 8;
/// Ledger kind for the repeated same-family tool-error detector.
pub(super) const SAME_ERROR_FAMILY_KIND: &str = "same_error_family";
const MAX_TRACKED_SESSIONS: usize = 128;
const MAX_OBSERVATIONS_PER_SESSION: usize = 256;

const _: () = assert!(NUDGE_AFTER_ALTERNATING_CYCLES < HARD_STOP_ALTERNATING_CYCLES);
const _: () = assert!(NUDGE_AFTER_CONTENT_STREAK < HARD_STOP_CONTENT_STREAK);
const _: () = assert!(NUDGE_AFTER_SAME_ERROR_FAMILY < HARD_STOP_SAME_ERROR_FAMILY);

pub(super) const ALTERNATING_NUDGE: &str = "You have been alternating between the same two \
     tool calls without making progress. Stop this A/B pattern. Take a different action, \
     or tell the user what is blocking you. This turn will be halted automatically if the \
     alternation continues.";

pub(super) const CONTENT_NUDGE: &str = "Your last few replies repeated the same text. Stop \
     repeating that block. If you are stuck, ask the user for guidance instead of restating \
     the same answer. This turn will be halted automatically if the repetition continues.";

pub(super) const THINKING_NUDGE: &str = "Your reasoning has been repeating the same block. \
     Stop looping on that thought. Take a new action or summarize the blocker for the user. \
     This turn will be halted automatically if the repetition continues.";

pub(super) const SAME_ERROR_FAMILY_NUDGE: &str = "You have hit the same kind of tool error \
     several times with different arguments without making progress. Stop retrying the same \
     approach: read the error, change your plan, or tell the user what is blocking you. This \
     reminder applies only to the current turn; do not write it to Memory or Skills. This turn \
     will be halted automatically if the same error continues.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoopKind {
    Alternating,
    Content,
    Thinking,
}

impl LoopKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Alternating => "alternating_tool_calls",
            Self::Content => "content_streak",
            Self::Thinking => "thinking_streak",
        }
    }

    pub(super) fn reminder(self) -> &'static str {
        match self {
            Self::Alternating => ALTERNATING_NUDGE,
            Self::Content => CONTENT_NUDGE,
            Self::Thinking => THINKING_NUDGE,
        }
    }
}

/// Sliding-window ABAB detector over per-step tool signatures.
#[derive(Default)]
pub(super) struct AlternatingToolCallRun {
    recent: VecDeque<u64>,
    nudged: bool,
    stop_noted: bool,
}

impl AlternatingToolCallRun {
    pub(super) fn observe(&mut self, signature: &str) {
        let hash = hash_text(signature);
        self.recent.push_back(hash);
        let cap = (HARD_STOP_ALTERNATING_CYCLES as usize).saturating_mul(2);
        while self.recent.len() > cap {
            self.recent.pop_front();
        }
    }

    /// Longest complete AB cycle count on a suffix of the window, or 0 if none.
    /// The suffix is required because a leading unrelated step must not hide ABABAB.
    pub(super) fn cycle_count(&self) -> u32 {
        let min = (NUDGE_AFTER_ALTERNATING_CYCLES as usize).saturating_mul(2);
        let max = (HARD_STOP_ALTERNATING_CYCLES as usize).saturating_mul(2);
        let n = self.recent.len();
        if n < min {
            return 0;
        }
        for cycles in (NUDGE_AFTER_ALTERNATING_CYCLES..=HARD_STOP_ALTERNATING_CYCLES).rev() {
            let need = (cycles as usize).saturating_mul(2);
            if n < need || need > max {
                continue;
            }
            let start = n - need;
            if is_abab(self.recent.iter().skip(start).copied()) {
                return cycles;
            }
        }
        0
    }

    pub(super) fn take_nudge(&mut self) -> bool {
        let fire = self.cycle_count() >= NUDGE_AFTER_ALTERNATING_CYCLES && !self.nudged;
        self.nudged |= fire;
        fire
    }

    pub(super) fn should_hard_stop(&self) -> bool {
        self.cycle_count() >= HARD_STOP_ALTERNATING_CYCLES
    }

    /// First time the hard-stop threshold is held this run. Record-only mode
    /// uses this so `/stats` gets one stop row instead of one per later step.
    pub(super) fn take_stop(&mut self) -> bool {
        let fire = self.should_hard_stop() && !self.stop_noted;
        self.stop_noted |= fire;
        fire
    }
}

/// Consecutive identical text (assistant visible content, or reasoning) in one turn.
#[derive(Default)]
pub(super) struct TextStreak {
    last_hash: Option<u64>,
    run_len: u32,
    nudged: bool,
    stop_noted: bool,
}

impl TextStreak {
    pub(super) fn observe(&mut self, text: &str) -> u32 {
        let trimmed = text.trim();
        if trimmed.chars().count() < MIN_STREAK_CHARS {
            self.reset();
            return 0;
        }
        let hash = hash_text(trimmed);
        if self.last_hash == Some(hash) {
            self.run_len += 1;
        } else {
            self.run_len = 1;
            self.last_hash = Some(hash);
            self.nudged = false;
            self.stop_noted = false;
        }
        self.run_len
    }

    pub(super) fn run_len(&self) -> u32 {
        self.run_len
    }

    pub(super) fn take_nudge(&mut self) -> bool {
        let fire = self.run_len >= NUDGE_AFTER_CONTENT_STREAK && !self.nudged;
        self.nudged |= fire;
        fire
    }

    pub(super) fn should_hard_stop(&self) -> bool {
        self.run_len >= HARD_STOP_CONTENT_STREAK
    }

    pub(super) fn take_stop(&mut self) -> bool {
        let fire = self.should_hard_stop() && !self.stop_noted;
        self.stop_noted |= fire;
        fire
    }

    fn reset(&mut self) {
        self.last_hash = None;
        self.run_len = 0;
        self.nudged = false;
        self.stop_noted = false;
    }
}

/// One tool result observed for the same-error-family detector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StepObservation {
    pub(super) tool_name: String,
    /// Serialized authored arguments. `None` when a projected Code Mode child
    /// call carried no object arguments, so action identity cannot be compared.
    pub(super) action_key: Option<String>,
    /// Classified error family, or `None` when the call succeeded.
    pub(super) error_family: Option<String>,
}

/// Cross-call observation buffer. Tool execution (`tool_calls.rs` and Code Mode's
/// `nested.rs`) records here; the turn loop owns the detector and drains after each
/// `execute_tool_calls`. Cleared at the start of every turn.
static STEP_OBSERVATIONS: LazyLock<Mutex<HashMap<String, VecDeque<StepObservation>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_observations() -> std::sync::MutexGuard<'static, HashMap<String, VecDeque<StepObservation>>> {
    STEP_OBSERVATIONS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn clear_observations(session_id: &str) {
    lock_observations().remove(session_id);
}

pub(super) fn record_observation(session_id: &str, observation: StepObservation) {
    if session_id.is_empty() {
        return;
    }
    let mut map = lock_observations();
    if !map.contains_key(session_id) && map.len() >= MAX_TRACKED_SESSIONS {
        if let Some(evicted) = map.keys().next().cloned() {
            map.remove(&evicted);
        }
    }
    let queue = map.entry(session_id.to_owned()).or_default();
    if queue.len() >= MAX_OBSERVATIONS_PER_SESSION {
        queue.pop_front();
    }
    queue.push_back(observation);
}

pub(super) fn drain_observations(session_id: &str) -> Vec<StepObservation> {
    lock_observations()
        .remove(session_id)
        .map(|queue| queue.into_iter().collect())
        .unwrap_or_default()
}

/// Action identity for a tool call: compact JSON for a non-empty object argument map.
pub(super) fn action_key_from_args(args: &serde_json::Value) -> Option<String> {
    match args {
        serde_json::Value::Object(map) if !map.is_empty() => serde_json::to_string(args).ok(),
        _ => None,
    }
}

pub(super) fn failure_observation(
    tool_name: &str,
    action_key: Option<String>,
    error_text: &str,
) -> StepObservation {
    StepObservation {
        tool_name: tool_name.to_owned(),
        action_key,
        error_family: Some(classify_error_family(tool_name, error_text)),
    }
}

pub(super) fn success_observation(
    tool_name: &str,
    action_key: Option<String>,
) -> StepObservation {
    StepObservation {
        tool_name: tool_name.to_owned(),
        action_key,
        error_family: None,
    }
}

const ERROR_CATEGORIES: &[(&str, &[&str])] = &[
    (
        "permission_plan",
        &[
            "permission denied",
            "plan mode",
            "not allowed",
            "operation not permitted",
            "access denied",
            "user declined",
            "denied by",
            "requires approval",
        ],
    ),
    (
        "command_not_found",
        &[
            "command not found",
            "not recognized as an internal or external command",
            "no such command",
            "executable not found",
        ],
    ),
    ("not_git_repository", &["not a git repository"]),
    (
        "no_match",
        &[
            "no matches found",
            "no match found",
            "the string to replace was not found",
            "not found in the file",
            "no such string",
            "multiple matches",
            "found multiple",
            "more than one match",
            "ambiguous",
            "not unique",
            "string to replace was found multiple times",
        ],
    ),
    (
        "not_found",
        &[
            "no such file",
            "file not found",
            "does not exist",
            "cannot find",
            "path not found",
            "not found",
            "404",
        ],
    ),
    ("already_exists", &["already exists", "file exists"]),
    (
        "invalid_arguments",
        &[
            "invalid arguments",
            "invalid argument",
            "invalid json",
            "failed to parse",
            "parse error",
            "unexpected argument",
            "missing required",
            "required property",
            "schema validation",
            "validation error",
            "argument validation",
            "malformed",
        ],
    ),
    ("timeout", &["timed out", "timeout", "deadline exceeded"]),
    (
        "connection",
        &[
            "connection refused",
            "connection reset",
            "failed to connect",
            "connect error",
            "network error",
            "network is unreachable",
            "dns",
            "socket",
        ],
    ),
    (
        "unauthorized",
        &["unauthorized", "authentication", "invalid api key", "401"],
    ),
    ("forbidden", &["forbidden", "403"]),
    ("rate_limit", &["rate limit", "too many requests", "429"]),
];

fn normalize_error_text(text: &str) -> String {
    let lowered = text.to_lowercase().replace('_', " ");
    let mut out = String::with_capacity(lowered.len());
    let mut last_space = true;
    for ch in lowered.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Group tool failures into stable `tool:category` keys. Generic parser/execution
/// failures fall back to the normalized first line, truncated to keep keys bounded.
pub(super) fn classify_error_family(tool_name: &str, error_text: &str) -> String {
    let normalized = normalize_error_text(error_text);
    for &(category, needles) in ERROR_CATEGORIES {
        if needles.iter().any(|needle| normalized.contains(*needle)) {
            return format!("{tool_name}:{category}");
        }
    }
    let first_line = error_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(error_text);
    let normalized_first = normalize_error_text(first_line);
    let mut fallback: String = normalized_first.chars().take(120).collect();
    if normalized_first.chars().count() > 120 {
        fallback.push('…');
    }
    if fallback.is_empty() {
        fallback.push_str("unknown");
    }
    format!("{tool_name}:{fallback}")
}

/// Consecutive same-family tool failures with changing arguments.
///
/// Exact repetitions are already covered by the identical-tool-call detector;
/// this catches retries that vary arguments while hitting the same error class.
/// A success or a different family resets the run.
#[derive(Default)]
pub(super) struct SameErrorFamilyRun {
    family: Option<String>,
    tool_name: Option<String>,
    prev_action: Option<String>,
    has_variation: bool,
    run_len: u32,
    nudged: bool,
    stop_noted: bool,
}

impl SameErrorFamilyRun {
    pub(super) fn observe(&mut self, observation: &StepObservation) {
        let Some(family) = observation.error_family.as_deref() else {
            self.reset();
            return;
        };
        if self.family.as_deref() == Some(family) {
            self.run_len = self.run_len.saturating_add(1);
            let varied = match (
                self.prev_action.as_deref(),
                observation.action_key.as_deref(),
            ) {
                (Some(prev), Some(current)) => prev != current,
                // A projected child call without arguments has no action identity;
                // count it by error family rather than suppressing the detector.
                _ => true,
            };
            self.has_variation |= varied;
        } else {
            self.family = Some(family.to_owned());
            self.tool_name = Some(observation.tool_name.clone());
            self.run_len = 1;
            self.has_variation = false;
            self.nudged = false;
            self.stop_noted = false;
        }
        self.prev_action = observation.action_key.clone();
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn run_len(&self) -> u32 {
        self.run_len
    }

    pub(super) fn family(&self) -> Option<&str> {
        self.family.as_deref()
    }

    pub(super) fn tool_name(&self) -> Option<&str> {
        self.tool_name.as_deref()
    }

    pub(super) fn take_nudge(&mut self) -> bool {
        let fire = self.run_len >= NUDGE_AFTER_SAME_ERROR_FAMILY
            && self.has_variation
            && !self.nudged;
        self.nudged |= fire;
        fire
    }

    pub(super) fn should_hard_stop(&self) -> bool {
        self.run_len >= HARD_STOP_SAME_ERROR_FAMILY && self.has_variation
    }

    pub(super) fn take_stop(&mut self) -> bool {
        let fire = self.should_hard_stop() && !self.stop_noted;
        self.stop_noted |= fire;
        fire
    }
}

/// Ledger kind for the sampler-side in-stream guard. Record-only in this pass.
pub(super) fn stream_reply_loop_kind(
    channel: xai_grok_sampler::ReplyLoopChannel,
) -> &'static str {
    match channel {
        xai_grok_sampler::ReplyLoopChannel::Text => {
            xai_grok_tools::loop_detect_ledger::KIND_STREAM_REPLY_LOOP_TEXT
        }
        xai_grok_sampler::ReplyLoopChannel::Reasoning => {
            xai_grok_tools::loop_detect_ledger::KIND_STREAM_REPLY_LOOP_REASONING
        }
    }
}

/// Record a sampler-side in-stream reply loop crossing. Always record-only in this pass.
pub(super) fn record_stream_reply_loop(
    grok_home: &std::path::Path,
    session_id: &str,
    model_id: &str,
    channel: xai_grok_sampler::ReplyLoopChannel,
    window: usize,
) -> &'static str {
    let kind = stream_reply_loop_kind(channel);
    xai_grok_tools::loop_detect_ledger::record(
        grok_home,
        session_id,
        model_id,
        kind,
        xai_grok_tools::loop_detect_ledger::LoopDetectPhase::Stop,
        u32::try_from(window).unwrap_or(u32::MAX),
        false,
    );
    kind
}

/// Append a ledger row. Returns whether the turn should abort (config/env/slash).
pub(super) fn record_crossing(
    session_id: &str,
    model_id: &str,
    kind: &str,
    phase: xai_grok_tools::loop_detect_ledger::LoopDetectPhase,
    run_len: u32,
) -> bool {
    let abort = crate::util::config::resolve_loop_detect_abort();
    let aborted = abort
        && matches!(
            phase,
            xai_grok_tools::loop_detect_ledger::LoopDetectPhase::Stop
        );
    xai_grok_tools::loop_detect_ledger::record(
        &xai_grok_config::grok_home(),
        session_id,
        model_id,
        kind,
        phase,
        run_len,
        aborted,
    );
    abort
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn is_abab(hashes: impl IntoIterator<Item = u64>) -> bool {
    let v: Vec<u64> = hashes.into_iter().collect();
    if v.len() < 2 || v.len() % 2 != 0 {
        return false;
    }
    let a = v[0];
    let b = v[1];
    if a == b {
        return false;
    }
    v.iter()
        .enumerate()
        .all(|(i, h)| *h == if i % 2 == 0 { a } else { b })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_needs_three_cycles_to_nudge_and_four_to_stop() {
        let mut run = AlternatingToolCallRun::default();
        for i in 0..5 {
            run.observe(if i % 2 == 0 { "A" } else { "B" });
            assert!(!run.take_nudge(), "must not nudge before 3 cycles; i={i}");
            assert!(!run.should_hard_stop());
        }
        run.observe("B");
        assert_eq!(run.cycle_count(), 3);
        assert!(run.take_nudge());
        assert!(!run.take_nudge());
        assert!(!run.should_hard_stop());
        run.observe("A");
        run.observe("B");
        assert_eq!(run.cycle_count(), 4);
        assert!(run.should_hard_stop());
    }

    #[test]
    fn alternating_ignores_aaa_and_abc() {
        let mut aaa = AlternatingToolCallRun::default();
        for _ in 0..8 {
            aaa.observe("A");
        }
        assert_eq!(aaa.cycle_count(), 0);
        assert!(!aaa.take_nudge());

        let mut abc = AlternatingToolCallRun::default();
        for key in ["A", "B", "C", "A", "B", "C", "A", "B"] {
            abc.observe(key);
        }
        assert_eq!(abc.cycle_count(), 0);
        assert!(!abc.take_nudge());
    }

    #[test]
    fn alternating_still_fires_after_a_leading_unrelated_step() {
        let mut run = AlternatingToolCallRun::default();
        run.observe("X");
        for key in ["A", "B", "A", "B", "A", "B"] {
            run.observe(key);
        }
        assert_eq!(run.cycle_count(), 3);
        assert!(run.take_nudge());
    }

    #[test]
    fn alternating_breaks_when_the_pair_changes() {
        let mut run = AlternatingToolCallRun::default();
        for key in ["A", "B", "A", "B", "A", "B"] {
            run.observe(key);
        }
        assert!(run.take_nudge());
        run.observe("C");
        assert_eq!(run.cycle_count(), 0);
        assert!(!run.should_hard_stop());
    }

    #[test]
    fn content_streak_ignores_short_text_and_nudges_then_stops() {
        let mut streak = TextStreak::default();
        assert_eq!(streak.observe("ok"), 0);
        let block = "x".repeat(MIN_STREAK_CHARS);
        assert_eq!(streak.observe(&block), 1);
        assert_eq!(streak.observe(&block), 2);
        assert!(!streak.take_nudge());
        assert_eq!(streak.observe(&block), 3);
        assert!(streak.take_nudge());
        assert!(!streak.take_nudge());
        assert_eq!(streak.observe(&block), 4);
        assert!(!streak.should_hard_stop());
        assert_eq!(streak.observe(&block), 5);
        assert!(streak.should_hard_stop());
    }

    #[test]
    fn content_streak_resets_on_a_different_block() {
        let mut streak = TextStreak::default();
        let a = "a".repeat(MIN_STREAK_CHARS);
        let b = "b".repeat(MIN_STREAK_CHARS);
        streak.observe(&a);
        streak.observe(&a);
        streak.observe(&b);
        assert_eq!(streak.run_len(), 1);
        assert!(!streak.take_nudge());
    }

    #[test]
    fn content_streak_resets_on_short_interruption() {
        let mut streak = TextStreak::default();
        let a = "a".repeat(MIN_STREAK_CHARS);
        streak.observe(&a);
        streak.observe(&a);
        streak.observe("ok");
        assert_eq!(streak.run_len(), 0);
        streak.observe(&a);
        assert_eq!(streak.run_len(), 1);
    }

    #[test]
    fn take_stop_fires_once_while_the_threshold_holds() {
        let mut streak = TextStreak::default();
        let block = "x".repeat(MIN_STREAK_CHARS);
        for _ in 0..HARD_STOP_CONTENT_STREAK {
            streak.observe(&block);
        }
        assert!(streak.take_stop());
        assert!(!streak.take_stop());
        streak.observe(&"y".repeat(MIN_STREAK_CHARS));
        streak.observe(&block);
        for _ in 1..HARD_STOP_CONTENT_STREAK {
            streak.observe(&block);
        }
        assert!(streak.take_stop());
    }

    #[test]
    fn stream_reply_loop_record_is_record_only_with_channel_kind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let kind = record_stream_reply_loop(
            dir.path(),
            "sid",
            "model-a",
            xai_grok_sampler::ReplyLoopChannel::Reasoning,
            3 * 4096,
        );
        assert_eq!(kind, "stream_reply_loop_reasoning");
        let rows = xai_grok_tools::loop_detect_ledger::load(Some(dir.path()));
        assert_eq!(rows.len(), 1);
        let row = rows.first().expect("stream reply loop row");
        assert_eq!(row.kind, "stream_reply_loop_reasoning");
        assert_eq!(
            row.phase,
            xai_grok_tools::loop_detect_ledger::LoopDetectPhase::Stop
        );
        assert_eq!(row.run_len, 12288);
        assert!(!row.aborted);

        let text_kind = record_stream_reply_loop(
            dir.path(),
            "sid",
            "model-a",
            xai_grok_sampler::ReplyLoopChannel::Text,
            256,
        );
        assert_eq!(text_kind, "stream_reply_loop_text");
        let rows = xai_grok_tools::loop_detect_ledger::load(Some(dir.path()));
        assert_eq!(rows.len(), 2);
        let text_row = rows.get(1).expect("text stream reply loop row");
        assert_eq!(text_row.kind, "stream_reply_loop_text");
        assert!(!text_row.aborted);
    }

    fn err_obs(action: &str, text: &str) -> StepObservation {
        failure_observation("run_terminal_command", Some(action.to_owned()), text)
    }

    #[test]
    fn same_error_family_needs_action_variation_and_nudges_at_four_stops_at_eight() {
        let mut run = SameErrorFamilyRun::default();
        for action in ["a", "b", "c"] {
            run.observe(&err_obs(action, "command not found"));
            assert!(!run.take_nudge());
            assert!(!run.should_hard_stop());
        }
        run.observe(&err_obs("d", "command not found"));
        assert_eq!(run.run_len(), 4);
        assert_eq!(run.family(), Some("run_terminal_command:command_not_found"));
        assert_eq!(run.tool_name(), Some("run_terminal_command"));
        assert!(run.take_nudge());
        assert!(!run.take_nudge());
        assert!(!run.should_hard_stop());
        for i in 5..8 {
            run.observe(&err_obs(&format!("arg-{i}"), "command not found"));
            assert!(!run.should_hard_stop());
        }
        run.observe(&err_obs("arg-8", "command not found"));
        assert_eq!(run.run_len(), 8);
        assert!(run.should_hard_stop());
        assert!(run.take_stop());
        assert!(!run.take_stop());
    }

    #[test]
    fn same_error_family_requires_changing_arguments() {
        let mut run = SameErrorFamilyRun::default();
        for _ in 0..5 {
            run.observe(&err_obs("same", "command not found"));
        }
        assert_eq!(run.run_len(), 5);
        assert!(!run.take_nudge(), "identical args belong to the exact-repeat detector");
        assert!(!run.should_hard_stop());
        run.observe(&err_obs("different", "command not found"));
        assert_eq!(run.run_len(), 6);
        assert!(run.take_nudge());
        assert!(!run.should_hard_stop());
    }

    #[test]
    fn same_error_family_resets_on_success_or_family_change() {
        let mut run = SameErrorFamilyRun::default();
        for action in ["a", "b", "c", "d"] {
            run.observe(&err_obs(action, "command not found"));
        }
        assert!(run.take_nudge());
        run.observe(&success_observation(
            "run_terminal_command",
            Some("e".to_owned()),
        ));
        assert_eq!(run.run_len(), 0);
        assert!(run.family().is_none());
        assert!(!run.should_hard_stop());

        for action in ["a", "b", "c"] {
            run.observe(&err_obs(action, "command not found"));
        }
        run.observe(&err_obs("d", "permission denied"));
        assert_eq!(run.run_len(), 1);
        assert_eq!(run.family(), Some("run_terminal_command:permission_plan"));
        assert!(!run.take_nudge());
    }

    #[test]
    fn same_error_family_counts_projected_child_calls_without_arguments() {
        let mut run = SameErrorFamilyRun::default();
        let projected = StepObservation {
            tool_name: "read_file".to_owned(),
            action_key: None,
            error_family: Some(classify_error_family("read_file", "No such file")),
        };
        for _ in 0..4 {
            run.observe(&projected);
        }
        assert_eq!(run.run_len(), 4);
        assert!(run.take_nudge());
    }

    #[test]
    fn error_family_classifier_groups_by_tool_and_category() {
        assert_eq!(
            classify_error_family("run_terminal_command", "bash: nope: command not found"),
            "run_terminal_command:command_not_found"
        );
        assert_eq!(
            classify_error_family(
                "search_replace",
                "The string to replace was not found in the file, use read_file"
            ),
            "search_replace:no_match"
        );
        assert_eq!(
            classify_error_family("read_file", "No such file or directory (os error 2)"),
            "read_file:not_found"
        );
        assert_eq!(
            classify_error_family("read_file", "permission denied"),
            "read_file:permission_plan"
        );
        assert_eq!(
            classify_error_family("bash", "invalid_arguments: schema validation failed"),
            "bash:invalid_arguments"
        );
        assert_eq!(
            classify_error_family("bash", "Command timed out after 30s"),
            "bash:timeout"
        );
        assert_ne!(
            classify_error_family("read_file", "permission denied"),
            classify_error_family("bash", "permission denied"),
            "same category under different tools stays distinct"
        );
        assert_eq!(
            classify_error_family("bash", "Exit code: 1\nunique details"),
            "bash:exit code: 1"
        );
        let long = "X".repeat(200);
        let fallback = classify_error_family("bash", &long);
        assert!(fallback.starts_with("bash:xxx"), "{fallback}");
        assert!(fallback.ends_with('…'), "fallback is bounded: {fallback}");
    }

    #[test]
    fn observation_queue_drains_and_clears_per_session() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let next_id = || format!("loop-detect-test-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let sid = next_id();
        let other = next_id();
        clear_observations(&sid);
        clear_observations(&other);
        record_observation(&sid, success_observation("a", None));
        record_observation(&sid, err_obs("{}", "command not found"));
        record_observation(&other, success_observation("b", None));
        assert_eq!(drain_observations(&sid).len(), 2);
        assert!(drain_observations(&sid).is_empty());
        assert_eq!(drain_observations(&other).len(), 1);
        record_observation(&sid, success_observation("a", None));
        clear_observations(&sid);
        assert!(drain_observations(&sid).is_empty());
    }
}
