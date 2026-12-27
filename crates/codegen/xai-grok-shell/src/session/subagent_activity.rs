//! Live subagent activity tracking shared through `SessionSignalsHandle`.
//!
//! The parent polls a running child's activity to detect background subagents that have stopped
//! making progress (new model request/response, tool start/finish, permission resolve). Waiting
//! for approval is recorded so stall reminders pause instead of firing while a human is deciding.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use xai_grok_tools::implementations::grok_build::task::types::{
    SubagentActivity, SubagentRunningTool,
};

/// Longest argument summary recorded for a running tool.
pub(crate) const TOOL_SUMMARY_MAX_CHARS: usize = 200;

/// Cap on retained running tools per child; bound memory if a child leaks guards.
const RUNNING_TOOLS_CAP: usize = 64;

/// Argument keys quoted in a running-tool summary, in priority order.
const SUMMARY_KEYS: [&str; 7] = [
    "command",
    "description",
    "file_path",
    "path",
    "pattern",
    "url",
    "prompt",
];

pub(crate) fn epoch_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// Collapse whitespace to single spaces, then cap the result to `max_chars` characters
/// (with a trailing `…` when truncated).
pub(crate) fn single_line(value: &str, max_chars: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let prefix: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{prefix}…")
    }
}

/// Single-line summary of a tool call's model-authored arguments for stall reports.
/// Empty when no preferred string argument is present.
pub(crate) fn tool_arguments_summary(args: &serde_json::Value) -> String {
    let Some(object) = args.as_object() else {
        return String::new();
    };
    for key in SUMMARY_KEYS {
        let Some(value) = object.get(key).and_then(serde_json::Value::as_str) else {
            continue;
        };
        if value.trim().is_empty() {
            continue;
        }
        return single_line(value, TOOL_SUMMARY_MAX_CHARS);
    }
    String::new()
}

#[derive(Debug, Clone)]
struct RunningToolState {
    tool_call_id: String,
    tool_name: String,
    summary: String,
    started_at_epoch_ms: u64,
}

#[derive(Debug, Default)]
struct ActivityState {
    last_progress_at_epoch_ms: u64,
    progress_seq: u64,
    pending_permissions: HashMap<String, u32>,
    running_tools: Vec<RunningToolState>,
}

#[derive(Debug)]
pub(crate) struct SubagentActivityTracker {
    state: Mutex<ActivityState>,
}

impl Default for SubagentActivityTracker {
    fn default() -> Self {
        Self {
            state: Mutex::new(ActivityState::default()),
        }
    }
}

impl SubagentActivityTracker {
    fn mark_progress(state: &mut ActivityState) {
        let now = epoch_ms_now();
        state.last_progress_at_epoch_ms = now.max(state.last_progress_at_epoch_ms);
        state.progress_seq = state.progress_seq.wrapping_add(1);
    }

    /// Record a new model request; tools from the previous step are no longer running.
    pub(crate) fn model_request(&self) {
        let mut state = self.state.lock();
        state.running_tools.clear();
        Self::mark_progress(&mut state);
    }

    /// Record a completed model response.
    pub(crate) fn model_response(&self) {
        let mut state = self.state.lock();
        Self::mark_progress(&mut state);
    }

    /// Record a tool starting; `None` progress implies the tool is still running.
    pub(crate) fn start_tool(&self, tool_call_id: String, tool_name: String, summary: String) {
        let mut state = self.state.lock();
        state
            .running_tools
            .retain(|tool| tool.tool_call_id != tool_call_id);
        if state.running_tools.len() < RUNNING_TOOLS_CAP {
            state.running_tools.push(RunningToolState {
                tool_call_id,
                tool_name,
                summary,
                started_at_epoch_ms: epoch_ms_now(),
            });
        }
        Self::mark_progress(&mut state);
    }

    /// Record a tool finishing (or its guard being dropped).
    pub(crate) fn finish_tool(&self, tool_call_id: &str) {
        let mut state = self.state.lock();
        state
            .running_tools
            .retain(|tool| tool.tool_call_id != tool_call_id);
        Self::mark_progress(&mut state);
    }

    /// Record that a tool call started waiting for approval; not progress.
    pub(crate) fn begin_permission_wait(&self, tool_call_id: String) {
        let mut state = self.state.lock();
        *state.pending_permissions.entry(tool_call_id).or_insert(0) += 1;
    }

    /// Record that an approval wait ended; resolving restarts the no-progress clock.
    pub(crate) fn end_permission_wait(&self, tool_call_id: &str) {
        let mut state = self.state.lock();
        if let Some(count) = state.pending_permissions.get_mut(tool_call_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.pending_permissions.remove(tool_call_id);
            }
        }
        Self::mark_progress(&mut state);
    }

    pub(crate) fn snapshot(&self) -> SubagentActivity {
        let state = self.state.lock();
        SubagentActivity {
            last_progress_at_epoch_ms: state.last_progress_at_epoch_ms,
            progress_seq: state.progress_seq,
            waiting_for_permission: !state.pending_permissions.is_empty(),
            running_tools: state
                .running_tools
                .iter()
                .map(|tool| SubagentRunningTool {
                    tool_call_id: tool.tool_call_id.clone(),
                    tool_name: tool.tool_name.clone(),
                    summary: tool.summary.clone(),
                    started_at_epoch_ms: tool.started_at_epoch_ms,
                })
                .collect(),
        }
    }

    pub(crate) fn tool_guard(
        self: &Arc<Self>,
        tool_call_id: String,
        tool_name: String,
        summary: String,
    ) -> SubagentToolActivityGuard {
        self.start_tool(tool_call_id.clone(), tool_name, summary);
        SubagentToolActivityGuard {
            tracker: Arc::clone(self),
            tool_call_id,
        }
    }

    pub(crate) fn permission_wait_guard(
        self: &Arc<Self>,
        tool_call_id: String,
    ) -> SubagentPermissionWaitGuard {
        self.begin_permission_wait(tool_call_id.clone());
        SubagentPermissionWaitGuard {
            tracker: Arc::clone(self),
            tool_call_id,
        }
    }
}

/// Drop guard for one executing tool: dropping records the tool finish as progress.
pub(crate) struct SubagentToolActivityGuard {
    tracker: Arc<SubagentActivityTracker>,
    tool_call_id: String,
}

impl Drop for SubagentToolActivityGuard {
    fn drop(&mut self) {
        self.tracker.finish_tool(&self.tool_call_id);
    }
}

/// Drop guard for one pending approval wait: dropping clears the wait and marks progress.
pub(crate) struct SubagentPermissionWaitGuard {
    tracker: Arc<SubagentActivityTracker>,
    tool_call_id: String,
}

impl Drop for SubagentPermissionWaitGuard {
    fn drop(&mut self) {
        self.tracker.end_permission_wait(&self.tool_call_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_guard_tracks_running_tool_and_marks_start_and_finish() {
        let tracker = Arc::new(SubagentActivityTracker::default());
        let initial = tracker.snapshot();
        assert_eq!(initial.progress_seq, 0);
        assert!(initial.running_tools.is_empty());
        assert!(initial.last_progress_at_epoch_ms == 0);

        {
            let _guard = tracker.tool_guard(
                "call-1".to_string(),
                "Bash".to_string(),
                "sleep 60".to_string(),
            );
            let running = tracker.snapshot();
            assert_eq!(running.progress_seq, 1);
            assert!(!running.waiting_for_permission);
            assert_eq!(running.running_tools.len(), 1);
            assert_eq!(running.running_tools[0].tool_call_id, "call-1");
            assert_eq!(running.running_tools[0].tool_name, "Bash");
            assert_eq!(running.running_tools[0].summary, "sleep 60");
            assert!(running.running_tools[0].started_at_epoch_ms > 0);
            assert!(running.last_progress_at_epoch_ms > 0);
        }

        let finished = tracker.snapshot();
        assert_eq!(finished.progress_seq, 2);
        assert!(finished.running_tools.is_empty());
    }

    #[test]
    fn permission_wait_is_not_progress_and_resolution_restarts_clock() {
        let tracker = Arc::new(SubagentActivityTracker::default());
        tracker.start_tool("call-1".to_string(), "Bash".to_string(), "ls".to_string());
        let before = tracker.snapshot();

        {
            let _wait = tracker.permission_wait_guard("call-1".to_string());
            let waiting = tracker.snapshot();
            assert!(waiting.waiting_for_permission);
            assert_eq!(waiting.progress_seq, before.progress_seq);
            assert_eq!(
                waiting.last_progress_at_epoch_ms,
                before.last_progress_at_epoch_ms
            );
        }

        let resolved = tracker.snapshot();
        assert!(!resolved.waiting_for_permission);
        assert_eq!(resolved.progress_seq, before.progress_seq + 1);
    }

    #[test]
    fn parallel_approvals_stay_waiting_until_every_guard_drops() {
        let tracker = Arc::new(SubagentActivityTracker::default());
        let first = tracker.permission_wait_guard("tool-a".to_string());
        let second = tracker.permission_wait_guard("tool-b".to_string());
        assert!(tracker.snapshot().waiting_for_permission);

        drop(first);
        assert!(
            tracker.snapshot().waiting_for_permission,
            "another approval is still pending"
        );

        drop(second);
        assert!(!tracker.snapshot().waiting_for_permission);
    }

    #[test]
    fn model_request_clears_running_tools_and_marks_progress() {
        let tracker = Arc::new(SubagentActivityTracker::default());
        let _guard =
            tracker.tool_guard("call-1".to_string(), "Bash".to_string(), "make".to_string());
        let before = tracker.snapshot();
        tracker.model_request();
        let after = tracker.snapshot();
        assert!(after.running_tools.is_empty());
        assert_eq!(after.progress_seq, before.progress_seq + 1);
        tracker.model_response();
        assert_eq!(tracker.snapshot().progress_seq, after.progress_seq + 1);
    }

    #[test]
    fn tool_arguments_summary_prefers_keys_in_order_and_single_lines() {
        assert_eq!(
            tool_arguments_summary(
                &json!({"command": "  echo   hi \n there ", "description": "d"})
            ),
            "echo hi there"
        );
        assert_eq!(
            tool_arguments_summary(&json!({"command": "   ", "description": "desc", "path": "/x"})),
            "desc"
        );
        assert_eq!(
            tool_arguments_summary(&json!({"file_path": "/tmp/a", "path": "/other"})),
            "/tmp/a"
        );
        assert_eq!(
            tool_arguments_summary(&json!({"pattern": "needle", "url": "https://e"})),
            "needle"
        );
        assert_eq!(
            tool_arguments_summary(&json!({"url": "https://example.com"})),
            "https://example.com"
        );
        assert_eq!(tool_arguments_summary(&json!({"prompt": "do it"})), "do it");
        assert_eq!(
            tool_arguments_summary(&json!({"target_file": "/ignored"})),
            ""
        );
        assert_eq!(tool_arguments_summary(&json!("plain string")), "");
        assert_eq!(tool_arguments_summary(&json!({})), "");
    }

    #[test]
    fn tool_arguments_summary_truncates_to_200_chars() {
        let long = "x".repeat(500);
        let summary = tool_arguments_summary(&json!({"command": long}));
        assert_eq!(summary.chars().count(), TOOL_SUMMARY_MAX_CHARS);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn single_line_collapses_whitespace_and_bounds_length() {
        assert_eq!(single_line("  a \n\t b  ", 10), "a b");
        assert_eq!(single_line("", 10), "");
        let truncated = single_line(&"y".repeat(10), 5);
        assert_eq!(truncated, "yyyy…");
    }
}
