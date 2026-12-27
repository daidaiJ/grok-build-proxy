//! This module contains all compaction methods: manual `/compact`, auto-compact threshold checks, and inline auto-compact with auto-continue.
//! It also holds error-recovery compaction, preflight overflow detection, and checkpoint persistence.
//! These methods form a second `impl SessionActor` block that lives alongside the primary one in `acp_session.rs`.
use super::SessionActor;
use super::is_project_instructions;
use crate::session::compaction_config::{
    AsyncCompactionCache, SUPPRESS_AUTH, SUPPRESS_NONE, SUPPRESS_STICKY, SUPPRESS_TURN,
    SUPPRESS_UNTIL_SUCCESS,
};
use crate::session::helpers::CompactionStateContext;
use crate::session::helpers::compaction_context::CompactionInputs;
use crate::session::helpers::compaction_context::to_system_reminder;
use crate::session::helpers::session_compact::{
    COMPACT_FAILED_PREFIX, CompactOutput, CompactionOutcome, build_compaction_prompt,
    generate_session_compact, is_context_length_error, retain_session_asset_files,
};
use crate::session::persistence::PersistenceMsg;
use crate::session::two_pass::{
    TWO_PASS_DEFAULT_SPLIT_FRACTION, build_two_pass_pass1_history, build_two_pass_pass2_history,
    note_for_two_pass_pass2, split_conversation_for_two_pass,
};
use agent_client_protocol as acp;
use std::sync::Arc;
use xai_chat_state::compaction_image_context::CompactionImageContext;
use xai_chat_state::compaction_utils::{
    CompactedHistoryInput, CompactionAttempt, build_compacted_history, is_degenerate_summary,
    prepare_conversation_for_verbatim_summarization, sanitize_compacted_history,
    validate_compacted_history,
};
use xai_grok_sampling_types::{ApiBackend, ConversationItem};
/// Prefix on the early-guard failure payloads below; the user-facing normalizer strips it (the renderer prepends its own headline).
const COMPACTION_FAILED_GUARD_PREFIX: &str = "Compaction failed: ";
/// Human-readable "next fire" for a scheduled loop in the compaction reminder.
fn format_loop_next_fire(
    next: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let secs = next.signed_duration_since(now).num_seconds();
    if secs <= 0 {
        return "now".to_string();
    }
    if secs < 60 {
        return format!("in {secs}s");
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("in {mins}m");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("in {hours}h");
    }
    next.format("%d %b %H:%M UTC").to_string()
}
/// Reserve for the prompt and generated summary (plus reasoning on Responses/Messages); 32_768 covers p99 of prod output (~20k p95).
const SUMMARY_BUDGET_RESERVE_TOKENS: u64 = 32_768;
/// Default percentage points below the auto-compact threshold at which prefire (background pass-1) starts.
/// The lead gives pass-1 runway to finish before the limit.
/// Override with `GROK_PREFIRE_LEAD_PERCENT`.
const DEFAULT_PREFIRE_LEAD_PERCENT: u64 = 10;
fn prefire_lead_percent() -> u64 {
    std::env::var("GROK_PREFIRE_LEAD_PERCENT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_PREFIRE_LEAD_PERCENT)
}
/// Cheap fingerprint of a conversation prefix for prefire NOTE₁ validity.
/// A mismatch means the prefix changed (edit / rewind / branch) since pass-1.
/// The cached NOTE₁ then no longer summarizes the current prefix and must be dropped.
fn fingerprint_prefix(items: &[ConversationItem]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    items.len().hash(&mut h);
    for it in items {
        let tag: u8 = match it {
            ConversationItem::System(_) => 0,
            ConversationItem::User(_) => 1,
            ConversationItem::Assistant(_) => 2,
            ConversationItem::ToolResult(_) => 3,
            ConversationItem::BackendToolCall(_) => 4,
            ConversationItem::Reasoning(_) => 5,
        };
        tag.hash(&mut h);
        it.text_content().hash(&mut h);
    }
    h.finish()
}
/// Outcome of a background prefire pass-1 run, recorded on the `session.prefire_pass1` span as `compaction_prefire_outcome`.
/// [`PrefireOutcome::as_str`] values are stable telemetry keys (telemetry/dashboards key off them); don't rename the strings.
#[derive(Clone, Copy, PartialEq, Eq, Debug, strum::AsRefStr, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
enum PrefireOutcome {
    Cached,
    Disabled,
    DebugFailPass1,
    TooSmall,
    EmptySplit,
    SampleFailed,
    EmptyNote1,
}
/// Telemetry from one prefire pass-1 run; recorded onto the `session.prefire_pass1` span by [`SessionActor::run_prefire_pass1`].
/// A `None` field means the run exited before that stage.
struct PrefirePass1Run {
    outcome: PrefireOutcome,
    prefix_len: Option<usize>,
    prefix_est_tokens: Option<u64>,
    pass1_latency_ms: Option<u64>,
    note1_chars: Option<usize>,
}
impl From<PrefireOutcome> for PrefirePass1Run {
    fn from(outcome: PrefireOutcome) -> Self {
        Self {
            outcome,
            prefix_len: None,
            prefix_est_tokens: None,
            pass1_latency_ms: None,
            note1_chars: None,
        }
    }
}
#[cfg(test)]
#[path = "compaction_two_pass_prefire_helper_tests.rs"]
mod two_pass_prefire_helper_tests;
#[cfg(test)]
#[path = "compaction_verbatim_input_tests.rs"]
mod verbatim_input_tests;
impl SessionActor {
    /// Two-pass is active for this session when the flag resolved on at build and the agent is not one that keeps its single short self-summary.
    pub(crate) fn two_pass_active(&self) -> bool {
        let agent = self.agent.borrow();
        agent.compaction_policy().two_pass_enabled
    }
    /// The prompt is already embedded, so this bypasses the single-pass sampler and calls `generate_session_compact` directly.
    /// Agent `RefCell` borrows are only taken for synchronous snapshots (never held across `.await`).
    /// A long-lived borrow would race with turn/compact/cancel and panic on double-borrow.
    async fn two_pass_sample(&self, history: Vec<ConversationItem>) -> Option<CompactOutput> {
        let sampling_config = self.reconstruct_full_config().await;
        let client = match self.prepare_chat_completion(false).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "two_pass: failed to prepare sampling client");
                return None;
            }
        };
        let tool_defs = self.prepare_tool_definitions().await;
        let tools = self.turn_base_tool_specs(&tool_defs);
        let compaction_tool_tokens = xai_chat_state::estimate_tool_specs_tokens(&tools);
        let wall_clock_budget_secs = self
            .agent
            .borrow()
            .compaction_policy()
            .wall_clock_budget_secs;
        let hosted_tools = self.hosted_tools_for_turn();
        let (cancel, _cancel_scope) = self.compaction.cancel.enter();
        let estimated_prompt_tokens = xai_chat_state::estimate_conversation_tokens(&history);
        let started = std::time::Instant::now();
        match generate_session_compact(
            history,
            compaction_tool_tokens,
            tools,
            hosted_tools,
            client,
            self.session_info.id.clone(),
            &sampling_config,
            self.inference_idle_timeout,
            wall_clock_budget_secs,
            self.compaction.tool_choice,
            &cancel,
        )
        .await
        {
            Ok(out) => {
                self.record_compaction_usage(
                    &sampling_config.model,
                    out.usage.as_ref(),
                    estimated_prompt_tokens,
                    &out.content,
                    started.elapsed().as_millis() as u64,
                );
                Some(out)
            }
            Err(e) => {
                tracing::warn!(error = ?e, "two_pass: summarization sample failed");
                None
            }
        }
    }
    /// LOCAL(token-economy): compaction sampling used to be invisible in the usage
    /// ledger. Prefer provider-reported usage; fall back to the trigger-side input
    /// estimate plus a chars/4 output estimate when the backend strips usage.
    fn record_compaction_usage(
        &self,
        model_id: &str,
        usage: Option<&xai_grok_sampling_types::TokenUsage>,
        estimated_prompt_tokens: u64,
        summary: &str,
        duration_ms: u64,
    ) {
        let usage = match usage {
            Some(usage) => usage.clone(),
            None => {
                let completion = (summary.chars().count() as u64 / 4).max(1);
                let prompt = estimated_prompt_tokens.min(u32::MAX as u64) as u32;
                let completion = completion.min(u32::MAX as u64) as u32;
                xai_grok_sampling_types::TokenUsage {
                    prompt_tokens: prompt,
                    completion_tokens: completion,
                    total_tokens: prompt.saturating_add(completion),
                    reasoning_tokens: 0,
                    cached_prompt_tokens: 0,
                    cache_creation_prompt_tokens: 0,
                }
            }
        };
        self.record_usage_sample(
            xai_grok_tools::model_usage_ledger::CallPurpose::Compaction,
            model_id,
            &usage,
            duration_ms,
        );
    }
    /// Per-turn prefire decision: usage has reached `threshold - lead` (so there is still runway before the hard auto-compact line at `threshold`).
    pub(crate) async fn should_prefire_two_pass(&self) -> bool {
        if self.compaction.is_suppressed() {
            return false;
        }
        let sampling_cfg = self.chat_state_handle.get_sampling_config().await;
        let Some(cw) = sampling_cfg.as_ref().map(|c| c.context_window.get()) else {
            return false;
        };
        let estimated_total = self.chat_state_handle.get_estimated_total_tokens().await;
        if single_pass_full_history_fits(estimated_total, cw) {
            return false;
        }
        let threshold = self.compaction.threshold_percent.get() as u64;
        let start_pct = threshold.saturating_sub(prefire_lead_percent());
        xai_token_estimation::exceeds_threshold(estimated_total, cw, start_pct as u8)
    }
    /// Background pass-1: summarize the ~95% prefix into NOTE₁ and cache it for a later pass-2 apply.
    /// Always releases the in-flight guard.
    /// Spawned via `spawn_local` from the turn loop; reads a conversation snapshot and does not mutate session state.
    #[tracing::instrument(
        name = "session.prefire_pass1",
        skip_all,
        fields(
            session_id = %self.session_info.id.0,
            compaction_prefire_outcome = tracing::field::Empty,
            compaction_pass1_latency_ms = tracing::field::Empty,
            compaction_prefire_prefix_len = tracing::field::Empty,
            compaction_prefire_prefix_est_tokens = tracing::field::Empty,
            compaction_prefire_note1_chars = tracing::field::Empty,
        )
    )]
    pub(crate) async fn run_prefire_pass1(self: &Arc<Self>) {
        struct InFlightGuard<'a>(&'a crate::session::compaction_config::PrefireState);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.finish();
            }
        }
        let _guard = InFlightGuard(&self.compaction.prefire);
        let run = self.run_prefire_pass1_inner().await;
        let span = tracing::Span::current();
        span.record("compaction_prefire_outcome", run.outcome.as_ref());
        if let Some(v) = run.prefix_len {
            span.record("compaction_prefire_prefix_len", v as i64);
        }
        if let Some(v) = run.prefix_est_tokens {
            span.record("compaction_prefire_prefix_est_tokens", v as i64);
        }
        if let Some(v) = run.pass1_latency_ms {
            span.record("compaction_pass1_latency_ms", v as i64);
        }
        if let Some(v) = run.note1_chars {
            span.record("compaction_prefire_note1_chars", v as i64);
        }
    }
    async fn run_prefire_pass1_inner(self: &Arc<Self>) -> PrefirePass1Run {
        if !self.two_pass_active() {
            return PrefireOutcome::Disabled.into();
        }
        if std::env::var("GROK_DEBUG_TWO_PASS_FAIL_PASS1")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
        {
            tracing::info!(
                target: "two_pass",
                "two_pass: DEBUG GROK_DEBUG_TWO_PASS_FAIL_PASS1 — prefire pass1 produces no cache"
            );
            return PrefireOutcome::DebugFailPass1.into();
        }
        let conversation = self.chat_state_handle.get_conversation().await;
        if conversation.len() < 4 {
            return PrefireOutcome::TooSmall.into();
        }
        let split = split_conversation_for_two_pass(&conversation, TWO_PASS_DEFAULT_SPLIT_FRACTION);
        if split.prefix.is_empty() || split.tail.is_empty() {
            return PrefireOutcome::EmptySplit.into();
        }
        let sampling_cfg = self.chat_state_handle.get_sampling_config().await;
        let strips = sampling_cfg
            .as_ref()
            .map(|c| c.api_backend == ApiBackend::Messages)
            .unwrap_or(false);
        let model_slug = sampling_cfg
            .as_ref()
            .map(|c| c.model.to_string())
            .unwrap_or_default();
        let prefix_prepared = apply_turn_image_budget_and_prune(
            &self.chat_state_handle,
            prepare_conversation_for_verbatim_summarization(split.prefix.to_vec(), strips),
        )
        .await;
        let prefix_est_tokens = prefix_prepared
            .iter()
            .map(xai_chat_state::estimate_item_tokens)
            .sum::<u64>();
        let prompt = build_compaction_prompt(None, false);
        let pass1_history = build_two_pass_pass1_history(&prefix_prepared, &prompt);
        let started = std::time::Instant::now();
        let out = self.two_pass_sample(pass1_history).await;
        let pass1_latency_ms = started.elapsed().as_millis() as u64;
        let attempted = |outcome: PrefireOutcome, note1_chars: Option<usize>| PrefirePass1Run {
            outcome,
            prefix_len: Some(split.split_idx),
            prefix_est_tokens: Some(prefix_est_tokens),
            pass1_latency_ms: Some(pass1_latency_ms),
            note1_chars,
        };
        let Some(out) = out else {
            return attempted(PrefireOutcome::SampleFailed, None);
        };
        let note1 = note_for_two_pass_pass2(&out.content);
        if note1.trim().is_empty() {
            return attempted(PrefireOutcome::EmptyNote1, None);
        }
        let note1_chars = note1.chars().count();
        let Some(prefix) = conversation.get(..split.split_idx) else {
            return attempted(PrefireOutcome::SampleFailed, None);
        };
        let cache = AsyncCompactionCache {
            note1,
            prefix_len: split.split_idx,
            fingerprint: fingerprint_prefix(prefix),
            model_slug,
            pass1_latency_ms,
        };
        tracing::info!(
            target: "two_pass",
            prefix_len = cache.prefix_len,
            pass1_latency_ms = cache.pass1_latency_ms,
            "two_pass: prefire pass1 cached NOTE1"
        );
        self.compaction.prefire.store(cache);
        attempted(PrefireOutcome::Cached, Some(note1_chars))
    }
    /// Runs only when a valid cached NOTE₁ exists for the current conversation.
    /// if pass-1 is still in flight we do add that await into `ttft_ms` (first token of the final summary), because the user is blocked on it;.
    /// `stream_ms` / `delta_count` / `itl_max_ms` are always pass-2 only (the only sample that streams the successor-visible summary).
    async fn try_two_pass_pass2_apply(
        &self,
        user_context: Option<&str>,
        strips_reasoning: bool,
        prefer_single_pass: bool,
        estimated_total_tokens: u64,
        context_window: u64,
    ) -> Option<CompactOutput> {
        if !self.two_pass_active() {
            return None;
        }
        if prefer_single_pass {
            if let Some(handle) = self.compaction.prefire.take_handle() {
                handle.abort();
            }
            self.compaction.prefire.clear();
            tracing::info!(
                target: "two_pass",
                estimated_total_tokens,
                context_window,
                "two_pass: full history + output reserve fits window; preferring single-pass (cache aligned)"
            );
            return None;
        }
        let mut prefire_waited_ms = 0u64;
        if let Some(handle) = self.compaction.prefire.take_handle() {
            let was_in_flight = self.compaction.prefire.is_in_flight();
            let waited = std::time::Instant::now();
            let _ = handle.await;
            if was_in_flight {
                prefire_waited_ms = waited.elapsed().as_millis() as u64;
                tracing::Span::current()
                    .record("compaction_prefire_waited_ms", prefire_waited_ms as i64);
                tracing::info!(
                    target: "two_pass",
                    wait_ms = prefire_waited_ms,
                    "two_pass: waited for in-flight prefire pass1 before pass2"
                );
            }
        }
        let cache = self.compaction.prefire.take()?;
        let live = self.chat_state_handle.get_conversation().await;
        let model_slug = self
            .chat_state_handle
            .get_sampling_config()
            .await
            .map(|c| c.model.to_string())
            .unwrap_or_default();
        let Some((prefix, tail)) = live.split_at_checked(cache.prefix_len) else {
            tracing::Span::current().record("compaction_prefire_stale", true);
            tracing::info!(
                target: "two_pass",
                "two_pass: cached NOTE1 stale or model changed; falling back to single-pass"
            );
            return None;
        };
        if cache.prefix_len == 0
            || cache.model_slug != model_slug
            || fingerprint_prefix(prefix) != cache.fingerprint
        {
            tracing::Span::current().record("compaction_prefire_stale", true);
            tracing::info!(
                target: "two_pass",
                "two_pass: cached NOTE1 stale or model changed; falling back to single-pass"
            );
            return None;
        }
        let prepared_tail =
            prepare_conversation_for_verbatim_summarization(tail.to_vec(), strips_reasoning);
        let prompt = build_compaction_prompt(user_context, false);
        let pass2_history =
            build_two_pass_pass2_history(prefix, &prepared_tail, &cache.note1, &prompt);
        let started = std::time::Instant::now();
        let mut out = self.two_pass_sample(pass2_history).await?;
        if is_degenerate_summary(&out.content) {
            tracing::Span::current().record("compaction_prefire_stale", true);
            tracing::info!(
                target: "two_pass",
                "two_pass: pass2 summary empty/degenerate; falling back to single-pass"
            );
            return None;
        }
        let pass2_latency_ms = started.elapsed().as_millis() as u64;
        if prefire_waited_ms > 0 {
            out.ttft_ms = Some(out.ttft_ms.unwrap_or(0).saturating_add(prefire_waited_ms));
        }
        let span = tracing::Span::current();
        span.record("compaction_two_pass_used", true);
        span.record("compaction_prefire_hit", true);
        span.record("compaction_pass2_latency_ms", pass2_latency_ms as i64);
        tracing::info!(
            target: "two_pass",
            prefix_len = cache.prefix_len,
            tail_len = tail.len(),
            prefire_waited_ms,
            pass2_latency_ms,
            pass1_bg_latency_ms = cache.pass1_latency_ms,
            "two_pass: pass2 applied cached NOTE1 (prefire hit)"
        );
        Some(out)
    }
}
pub(crate) struct AutoCompactTriggerInfo {
    pub tokens_used: u64,
    pub context_window: u64,
    pub percentage: u8,
    pub reason_override: Option<&'static str>,
}
/// The "always fits" lossy summarization budget (~70% of window, minus tool definitions); shared by the ladder's Lossy step and the cold Lossy start.
fn lossy_input_budget(context_window: u64, tool_tokens: u64) -> u64 {
    let window = xai_chat_state::compaction_utils::effective_compaction_context_window(
        context_window,
    );
    (window.saturating_mul(7) / 10).saturating_sub(tool_tokens)
}
/// Verbatim-fitted budget: leave room for the summary prompt plus tool-definition prefix.
fn fitted_input_budget(context_window: u64, tool_tokens: u64) -> u64 {
    xai_chat_state::compaction_utils::effective_compaction_context_window(context_window)
        .saturating_sub(SUMMARY_BUDGET_RESERVE_TOKENS)
        .saturating_sub(tool_tokens)
}
/// Whether a full-history single-pass compaction fits with room for the summary
/// output. When it does, appending the instruction at the tail keeps the
/// main-request prefix cache alive, so two-pass (prefire pass-1 plus an uncached
/// pass-2) is skipped and reserved for window-tight fallback.
fn single_pass_full_history_fits(estimated_total_tokens: u64, context_window: u64) -> bool {
    let window = xai_chat_state::compaction_utils::effective_compaction_context_window(
        context_window,
    );
    estimated_total_tokens.saturating_add(SUMMARY_BUDGET_RESERVE_TOKENS) <= window
}
/// Whether an empty/thinking-only compaction response is plausibly caused by the
/// input pressing against the window (no room left for summary output).
fn window_squeeze_shrink_needed(
    estimated_input_tokens: u64,
    context_window: u64,
    tool_tokens: u64,
) -> bool {
    let window = xai_chat_state::compaction_utils::effective_compaction_context_window(
        context_window,
    );
    estimated_input_tokens
        .saturating_add(tool_tokens)
        .saturating_add(SUMMARY_BUDGET_RESERVE_TOKENS)
        > window
}
/// Input ladder: verbatim, then verbatim fitted, then lossy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::AsRefStr, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
enum CompactInputStage {
    Verbatim,
    VerbatimFitted,
    Lossy,
}
/// Same image budget then tool-result prune a live turn request uses.
async fn apply_turn_image_budget_and_prune(
    chat_state: &xai_chat_state::ChatStateHandle,
    items: Vec<ConversationItem>,
) -> Vec<ConversationItem> {
    let max_request_bytes = chat_state
        .get_sampling_config()
        .await
        .and_then(|config| config.max_request_bytes);
    let items = xai_chat_state::image_budget::apply_image_budget(items, max_request_bytes).items;
    chat_state.apply_turn_request_pruning(items).await
}
/// Start fitted when the (already image-budgeted and pruned) estimate cannot leave room for tools + summary.
/// When `measured_full_history_fits` is true, the provider-calibrated prefix already fits the window;
/// keep the full history verbatim so the compaction request stays a prefix of the main request and its
/// cache stays warm. The conservative estimator over-counts tool output (~1.5 chars/token) and would
/// otherwise drop the oldest turns, invalidating the prefix cache on every compaction.
fn start_verbatim_compact_turns(
    turns: Vec<ConversationItem>,
    tool_tokens: u64,
    context_window: u64,
    measured_full_history_fits: bool,
) -> (Vec<ConversationItem>, CompactInputStage) {
    let estimate =
        xai_chat_state::compaction_utils::estimate_compaction_conversation_tokens(&turns);
    let budget = fitted_input_budget(context_window, tool_tokens);
    if estimate > budget && !measured_full_history_fits {
        tracing::info!(
            estimate,
            budget,
            "verbatim compact estimate exceeds fitted budget; starting at verbatim_fitted"
        );
        (
            xai_chat_state::compaction_utils::fit_conversation_to_budget(turns, budget),
            CompactInputStage::VerbatimFitted,
        )
    } else {
        (turns, CompactInputStage::Verbatim)
    }
}
/// Why auto-compaction was suppressed after a deterministic failure.
/// [`SuppressReason::as_str`] is a stable telemetry value (BQ/OTLP/dashboards key off it); don't rename the strings.
#[derive(Clone, Copy, PartialEq, Eq, Debug, strum::AsRefStr, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum SuppressReason {
    CreditBlock,
    Size,
    Auth,
    Schema,
    Other,
}
impl SuppressReason {
    /// `size` and `schema` get [`SUPPRESS_STICKY`]: cleared only on a context-budget change.
    /// `credit_block` gets [`SUPPRESS_UNTIL_SUCCESS`]: wait for a model `200`.
    /// `auth` gets [`SUPPRESS_AUTH`]: cleared on login/token refresh, not on a `200` (an over-window session never gets one).
    fn suppress_state(self) -> u8 {
        match self {
            SuppressReason::Size | SuppressReason::Schema => SUPPRESS_STICKY,
            SuppressReason::CreditBlock => SUPPRESS_UNTIL_SUCCESS,
            SuppressReason::Auth => SUPPRESS_AUTH,
            SuppressReason::Other => SUPPRESS_TURN,
        }
    }
}
/// Splice the preserved prefix (`conversation[0..prefix_len]`) onto the compacted suffix, dropping the suffix's leading System.
/// If the prefix already has an AGENTS.md item, drop the suffix's re-injected AGENTS.md too (else the model sees it twice).
/// Returns `Err(compacted_history)` unchanged when `prefix_len` is 0 or out of range.
fn preserve_inherited_prefix(
    conversation: &[ConversationItem],
    compacted_history: Vec<ConversationItem>,
    prefix_len: usize,
) -> Result<Vec<ConversationItem>, Vec<ConversationItem>> {
    if prefix_len == 0 {
        return Err(compacted_history);
    }
    let Some(inherited) = conversation.get(..prefix_len) else {
        return Err(compacted_history);
    };
    let drop_reinjected_agents_md = inherited.iter().any(is_project_instructions);
    let mut preserved = inherited.to_vec();
    let child_items = compacted_history
        .into_iter()
        .skip_while(|i| matches!(i, ConversationItem::System(_)))
        .filter(|i| !(drop_reinjected_agents_md && is_project_instructions(i)));
    preserved.extend(child_items);
    Ok(preserved)
}
/// Project the token count a re-pinned (preserved) history would reseed to.
/// The release decision then compares against the same threshold the auto-compact trigger applies next turn.
/// The conversation only grows, so this under-estimates the reseed (a lower bound) and can lean toward preserve.
fn project_preserved_reseed_tokens(
    preserved_estimate: u64,
    tokens_before: u64,
    full_conv_estimate: u64,
) -> u64 {
    let ratio = tokens_before as f64 / full_conv_estimate.max(1) as f64;
    ((preserved_estimate as f64 * ratio).round() as u64).min(tokens_before)
}
impl SessionActor {
    /// Where the transcript would be, without asking the filesystem: callers on a hot path do the `exists()` themselves, off the actor's thread.
    pub(crate) fn transcript_path(&self) -> std::path::PathBuf {
        crate::session::persistence::session_dir(&self.session_info).join("updates.jsonl")
    }
    /// Path to the raw `updates.jsonl` transcript if it exists, else `None`.
    /// `pub(crate)` so the `Transcript`-mode dispatch in `compaction_segments` and transcript-location pointers can both reuse it.
    /// The `path.exists()` guard keeps the pointer safe when a session never wrote one.
    pub(crate) fn get_transcript_path(&self) -> Option<String> {
        let path = self.transcript_path();
        if path.exists() {
            Some(path.to_string_lossy().into_owned())
        } else {
            None
        }
    }
    /// Increment the compaction counter and launch a pre-compaction memory flush.
    ///
    /// The counter is incremented before the flush check so the once-per-cycle guard does not suppress the first eligible flush.
    async fn maybe_pre_compaction_flush(
        self: &Arc<Self>,
        total_tokens: u64,
        context_window: u64,
        trigger: &'static str,
    ) {
        let compaction_count = self
            .compaction
            .count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if !self.agent.borrow().compaction_policy().memory_flush_enabled {
            return;
        }
        let last_flush = self
            .memory
            .last_flush_compaction
            .load(std::sync::atomic::Ordering::Relaxed);
        if xai_grok_memory::flush::should_flush(
            total_tokens,
            context_window,
            self.compaction.threshold_percent.get(),
            &self.memory.flush_config,
            last_flush,
            compaction_count,
        ) {
            let snapshot = self.snapshot_memory_flush_state().await;
            tokio::task::spawn_local({
                let session = self.clone();
                async move {
                    if session.run_memory_flush(trigger, Some(snapshot)).await {
                        session
                            .memory
                            .last_flush_compaction
                            .store(compaction_count, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
    }
    /// Tag the current `session.compact` span with `mode` (and `detail`, for `segments`), the A/B variant key for grouping outcomes in telemetry.
    fn record_compaction_variant(&self) {
        let mode = self.compaction.compaction_mode;
        let span = tracing::Span::current();
        span.record("mode", tracing::field::display(mode));
        if let Some(detail) = mode.segment_detail() {
            span.record("detail", tracing::field::display(detail));
        }
    }
    /// Handle a manual `/compact [instructions]`: summarize the conversation so the context shrinks,
    /// honoring any text the user asked the summary to preserve.
    #[tracing::instrument(
        name = "session.compact",
        skip_all,
        fields(
            session_id = %self.session_info.id.0,
            trigger = "manual",
            mode = tracing::field::Empty,
            detail = tracing::field::Empty,
            pre_tokens = tracing::field::Empty,
            post_tokens = tracing::field::Empty,
            success = tracing::field::Empty,
            error = tracing::field::Empty,
        )
    )]
    pub(crate) async fn run_compact(
        self: &Arc<Self>,
        instructions: Option<String>,
    ) -> Result<(), acp::Error> {
        let instructions =
            crate::session::helpers::session_compact::normalize_compaction_instructions(
                instructions.as_deref(),
            );
        let (_cancel, _cancel_scope) = self.compaction.cancel.enter();
        self.record_compaction_variant();
        let token_state = self.chat_state_handle.get_compaction_token_state().await;
        let total_tokens = token_state.estimated_total();
        tracing::Span::current().record("pre_tokens", total_tokens as i64);
        let sampling_config = self.chat_state_handle.get_sampling_config().await;
        let context_window = sampling_config
            .as_ref()
            .map(|c| c.context_window.get())
            .unwrap_or(xai_chat_state::compaction_utils::UNKNOWN_CONTEXT_WINDOW_FALLBACK_TOKENS);
        self.maybe_pre_compaction_flush(total_tokens, context_window, "pre_compaction")
            .await;
        if let Err(e) = self
            .run_compact_inner(
                None,
                xai_grok_telemetry::events::CompactionTrigger::Manual,
                false,
                instructions.as_deref(),
            )
            .await
        {
            let span = tracing::Span::current();
            span.record("success", false);
            span.record("error", e.to_string().as_str());
            let kind = crate::session::helpers::session_compact::compact_error_kind(&e)
                .unwrap_or(crate::session::helpers::session_compact::CompactErrorKind::Failed);
            let detail =
                Self::user_facing_compact_error(&crate::sampling::error::acp_error_message(&e));
            return Err(e.data(
                crate::session::helpers::session_compact::compact_error_data(kind, &detail),
            ));
        }
        use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
        let tokens_after = self.chat_state_handle.get_estimated_total_tokens().await;
        let span = tracing::Span::current();
        span.record("post_tokens", tokens_after as i64);
        span.record("success", true);
        self.send_xai_notification(XaiSessionUpdate::AutoCompactCompleted {
            tokens_before: Some(total_tokens),
            tokens_after,
            elapsed_ms: None,
            summary_preview: None,
        })
        .await;
        self.emit_status_snapshot_detached();
        Ok(())
    }
    async fn emit_compact_cancelled(&self, auto_trigger: bool) -> Result<(), acp::Error> {
        if auto_trigger {
            use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
            self.send_xai_notification(XaiSessionUpdate::AutoCompactCancelled {
                reason: crate::extensions::notification::AutoCompactCancelReason::UserCancelled,
            })
            .await;
        }
        Err(crate::session::helpers::session_compact::CompactFailure::cancelled_error())
    }
    /// Suppress AUTO compaction after a deterministic failure.
    /// Emits telemetry and one notification per transition; manual `/compact` is exempt.
    /// Only `Other` shows `detail`; the canned reasons are already actionable.
    async fn suppress_auto_compaction(
        &self,
        reason: SuppressReason,
        detail: &str,
        estimated_tokens: u64,
        context_window: u64,
    ) {
        let new_state = reason.suppress_state();
        if self
            .compaction
            .auto_compact_suppressed
            .compare_exchange(
                SUPPRESS_NONE,
                new_state,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            )
            .is_ok()
        {
            tracing::warn!(
                suppress_reason = reason.as_ref(),
                estimated_tokens,
                context_window,
                "auto-compaction suppressed after deterministic compaction failure"
            );
            xai_grok_telemetry::session_ctx::log_event(
                xai_grok_telemetry::events::AutoCompactSuppressed {
                    reason: reason.into(),
                    estimated_tokens,
                    context_window,
                },
            );
            self.send_xai_notification(
                crate::extensions::notification::SessionUpdate::AutoCompactFailed {
                    error: Self::suppress_notification_message(reason, detail),
                },
            )
            .await;
        }
    }
    /// Text for the suppression notification, canned per reason; `Other` carries the real error.
    /// Starts lowercase; the renderer prepends its own headline.
    fn suppress_notification_message(reason: SuppressReason, detail: &str) -> String {
        match reason {
            SuppressReason::CreditBlock => {
                "out of credits or over your spending limit. Add credits and retry.".to_string()
            }
            SuppressReason::Auth => {
                "authentication problem — re-authenticate using /grok and retry.".to_string()
            }
            SuppressReason::Size => "this conversation is too large to compact.".to_string(),
            SuppressReason::Schema => "this conversation can't be summarized.".to_string(),
            SuppressReason::Other => Self::failure_with_retry_guidance(detail),
        }
    }
    /// Retry/new-session guidance headline, normalized detail on its own line.
    /// Shared by the `Other` suppress arm and the transient failure; both retry on the next turn.
    fn failure_with_retry_guidance(detail: &str) -> String {
        const RETRY_GUIDANCE: &str =
            "it'll retry on the next turn, or start a new session using /new.";
        let detail = Self::user_facing_compact_error(detail);
        if detail.is_empty() {
            RETRY_GUIDANCE.to_string()
        } else {
            format!("{RETRY_GUIDANCE}\n{detail}")
        }
    }
    /// Map a deterministic failure's error text to a fixed, content-free [`SuppressReason`] (drives telemetry and the sticky-vs-per-turn scope).
    fn classify_suppress_reason(error_msg: &str) -> SuppressReason {
        let m = error_msg.to_ascii_lowercase();
        if m.contains("spending-limit")
            || m.contains("spending limit")
            || m.contains("out of credits")
            || m.contains("usage balance exhausted")
            || m.contains("usage limit reached")
        {
            SuppressReason::CreditBlock
        } else if is_context_length_error(&m) {
            SuppressReason::Size
        } else if m.contains("status 401") || m.contains("unauthorized") {
            SuppressReason::Auth
        } else if m.contains("invalid_request_error") {
            SuppressReason::Schema
        } else {
            SuppressReason::Other
        }
    }
    /// Strip the known internal prefixes (wrappers nest), then apply the shared normalize sequence ([`normalize_compact_detail`]).
    fn user_facing_compact_error(raw: &str) -> String {
        use crate::session::helpers::session_compact::normalize_compact_detail;
        const INTERNAL_PREFIXES: &[&str] = &[
            COMPACT_FAILED_PREFIX,
            COMPACTION_FAILED_GUARD_PREFIX,
            xai_grok_compaction::sampler::SAMPLER_BUILD_FAILED_PREFIX,
            xai_grok_compaction::sampler::SAMPLER_START_FAILED_PREFIX,
        ];
        let mut rest = raw.trim();
        loop {
            let Some(prefix) = INTERNAL_PREFIXES.iter().find(|p| {
                rest.as_bytes()
                    .get(..p.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(p.as_bytes()))
            }) else {
                break;
            };
            let Some(stripped) = rest.get(prefix.len()..) else {
                break;
            };
            rest = stripped.trim_start();
        }
        normalize_compact_detail(rest)
    }
    /// True for an auth/401 compact failure; callers abort the turn for a reauth resubmit instead of sampling oversized.
    pub(crate) fn is_auth_compact_error(err: &acp::Error) -> bool {
        matches!(
            Self::classify_suppress_reason(&crate::sampling::error::acp_error_message(err)),
            SuppressReason::Auth
        )
    }
    /// Terminal auth compact failure: emit RetryState auth (reauth stash) and auth_required.
    /// Separate from `AutoCompactFailed` (user-facing); this aborts the turn.
    pub(crate) async fn surface_compact_auth_failure(&self, err: acp::Error) -> acp::Error {
        use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
        use crate::extensions::notification::UNAUTHORIZED_NEEDLE;
        let detailed = crate::sampling::error::acp_error_message(&err);
        let message = if detailed.to_ascii_lowercase().contains("unauthorized") {
            detailed
        } else {
            format!(
                "{UNAUTHORIZED_NEEDLE}: compaction failed — re-authenticate with /grok \
                 and retry. ({detailed})"
            )
        };
        tracing::warn!(
            session_id = %self.session_info.id.0,
            error = %message,
            "auto-compact auth failure: aborting turn for re-auth"
        );
        xai_grok_telemetry::unified_log::warn(
            "auto-compact auth failure: aborting turn for re-auth",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({
                "message": crate::util::truncate(&message, 300),
            })),
        );
        self.send_xai_notification(XaiSessionUpdate::RetryState(
            crate::extensions::notification::RetryState::Failed {
                error_type: "auth".to_string(),
                message: message.clone(),
            },
        ))
        .await;
        acp::Error::auth_required().data(crate::sampling::error::terminal_error_data(
            message,
            Some(401),
            xai_grok_sampler::SamplingErrorKind::Auth,
        ))
    }
    /// Clear [`SUPPRESS_AUTH`] on login/token refresh (credit suppress waits for a 200).
    pub(crate) fn clear_auth_compact_suppression(&self) {
        let _ = self.compaction.auto_compact_suppressed.compare_exchange(
            SUPPRESS_AUTH,
            SUPPRESS_NONE,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    /// Credit or auth suppress; a model switch cannot clear these.
    fn is_account_state_suppressed(&self) -> bool {
        matches!(
            self.compaction
                .auto_compact_suppressed
                .load(std::sync::atomic::Ordering::Relaxed),
            SUPPRESS_UNTIL_SUCCESS | SUPPRESS_AUTH
        )
    }
    /// Choose the post-compaction history for a forked session.
    /// Re-pin the inherited prefix, or release it when re-pinning would leave the fork at/over the auto-compact threshold.
    /// A release also sets the sticky flag and records the release span field (this runs within the `run_compact_inner` span).
    async fn resolve_forked_compacted_history(
        &self,
        compacted_history: Vec<ConversationItem>,
        prefix_len: usize,
        tokens_before: u64,
        context_window: u64,
    ) -> Vec<ConversationItem> {
        let full_conv = self.chat_state_handle.get_conversation().await;
        let compacted_len = compacted_history.len();
        let release_candidate = compacted_history.clone();
        match preserve_inherited_prefix(&full_conv, compacted_history, prefix_len) {
            Ok(preserved) => {
                let projected_preserved = project_preserved_reseed_tokens(
                    xai_chat_state::estimate_conversation_tokens(&preserved),
                    tokens_before,
                    xai_chat_state::estimate_conversation_tokens(&full_conv),
                );
                if xai_token_estimation::exceeds_threshold(
                    projected_preserved,
                    context_window,
                    self.compaction.threshold_percent.get(),
                ) {
                    self.compaction
                        .prefix_released
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    tracing::Span::current().record("compaction_prefix_released", true);
                    tracing::info!(
                        session_id = %self.session_info.id.0,
                        prefix_len,
                        projected_preserved,
                        "compaction: releasing inherited prefix under pressure"
                    );
                    release_candidate
                } else {
                    tracing::info!(
                        session_id = %self.session_info.id.0,
                        prefix_len,
                        compacted_len,
                        "Preserving inherited prefix across compaction"
                    );
                    preserved
                }
            }
            Err(original) => {
                tracing::warn!(
                    session_id = %self.session_info.id.0,
                    prefix_len,
                    conversation_len = full_conv.len(),
                    "Inherited prefix invalid, using compacted history as-is"
                );
                original
            }
        }
    }
    /// Inner implementation of compaction that supports an optional `auto_continue` payload for the checkpoint.
    #[tracing::instrument(
        name = "session.compact_inner",
        skip_all,
        fields(
            session_id = %self.session_info.id.0,
            compaction_tokens_before = tracing::field::Empty,
            compaction_tokens_after = tracing::field::Empty,
            compaction_summary_chars = tracing::field::Empty,
            compaction_summary_budget_tokens = tracing::field::Empty,
            compaction_summary_raw_chars = tracing::field::Empty,
            compaction_summary_capped = tracing::field::Empty,
            compaction_handoff_written = tracing::field::Empty,
            compaction_degenerate_rejections = tracing::field::Empty,
            compaction_input_overflow_rejections = tracing::field::Empty,
            compaction_deterministic_rejections = tracing::field::Empty,
            compaction_transient_rejections = tracing::field::Empty,
            compaction_attempts = tracing::field::Empty,
            compaction_trigger = tracing::field::Empty,
            compaction_trigger_pct = tracing::field::Empty,
            compaction_threshold_pct = tracing::field::Empty,
            compaction_outcome = tracing::field::Empty,
            compaction_failure_reason = tracing::field::Empty,
            compaction_stop_reason = tracing::field::Empty,
            compaction_ttft_ms = tracing::field::Empty,
            compaction_stream_ms = tracing::field::Empty,
            compaction_delta_count = tracing::field::Empty,
            compaction_itl_max_ms = tracing::field::Empty,
            compaction_two_pass_used = tracing::field::Empty,
            compaction_prefire_hit = tracing::field::Empty,
            compaction_pass2_latency_ms = tracing::field::Empty,
            compaction_prefire_waited_ms = tracing::field::Empty,
            compaction_prefire_stale = tracing::field::Empty,
            compaction_prefix_released = tracing::field::Empty,
        )
    )]
    async fn run_compact_inner(
        &self,
        auto_continue: Option<crate::extensions::notification::AutoContinueInfo>,
        trigger: xai_grok_telemetry::events::CompactionTrigger,
        lossy_input: bool,
        instructions: Option<&str>,
    ) -> Result<(), acp::Error> {
        let (cancel, _cancel_scope) = self.compaction.cancel.enter();
        let token_state = self.chat_state_handle.get_compaction_token_state().await;
        let tokens_before = token_state.estimated_total();
        tracing::Span::current().record("compaction_tokens_before", tokens_before as i64);
        self.signals_handle().record_compaction(tokens_before);
        let trigger_str = match trigger {
            xai_grok_telemetry::events::CompactionTrigger::Manual => "manual",
            xai_grok_telemetry::events::CompactionTrigger::Auto => "auto",
        };
        let sampling_config = self.chat_state_handle.get_sampling_config().await;
        let context_window = sampling_config
            .as_ref()
            .map(|c| c.context_window.get())
            .unwrap_or(xai_chat_state::compaction_utils::UNKNOWN_CONTEXT_WINDOW_FALLBACK_TOKENS);
        {
            let span = tracing::Span::current();
            let trigger_pct = if context_window == 0 {
                0
            } else {
                ((tokens_before as f64 / context_window as f64) * 100.0).round() as i64
            };
            span.record("compaction_trigger_pct", trigger_pct);
            span.record(
                "compaction_threshold_pct",
                self.compaction.threshold_percent.get() as i64,
            );
            span.record("compaction_trigger", trigger_str);
        }
        let summary_strips_reasoning = sampling_config
            .as_ref()
            .map(|c| c.api_backend == ApiBackend::Messages)
            .unwrap_or(false);
        let model_id = sampling_config.map(|c| c.model).unwrap_or_default();
        let compaction = xai_grok_telemetry::events::CompactionScope::begin(
            xai_grok_telemetry::events::CompactionBeginParams {
                trigger,
                tokens_used: tokens_before,
                context_window,
                model_id: model_id.clone(),
                compaction_mode: match self.compaction.compaction_mode {
                    xai_chat_state::CompactionMode::Summary => {
                        xai_grok_telemetry::events::CompactionModeLabel::Summary
                    }
                    xai_chat_state::CompactionMode::Transcript => {
                        xai_grok_telemetry::events::CompactionModeLabel::Transcript
                    }
                    xai_chat_state::CompactionMode::Segments(_) => {
                        xai_grok_telemetry::events::CompactionModeLabel::Segments
                    }
                },
                two_pass_enabled: self.two_pass_active(),
                is_subagent: self.startup_hints.is_subagent,
            },
        );
        // LOCAL(compact-instructions): manual `/compact <instructions>` lead the goal context.
        let user_context = crate::session::helpers::session_compact::merge_compaction_user_context(
            instructions,
            self.goal_compaction_user_context(),
        );
        let compact_source = trigger_str;
        self.dispatch_hook(
            xai_grok_hooks::event::HookEventName::PreCompact,
            xai_grok_hooks::event::HookPayload::PreCompact {
                source: compact_source.into(),
            },
            None,
        )
        .await;
        // Retry ladder for transient sampler failures. The first retry after a
        // transport failure rebuilds the client on HTTP/1.1 (see
        // `ShellCompactionSampler`), mirroring the turn path's rebuild; the
        // extra attempts cover a gateway that is briefly unreachable.
        let max_retries = 5u32;
        let retry_delay_secs = 3u64;
        let (conv_len, system_message, full_conversation) = tokio::join!(
            self.chat_state_handle.get_conversation_len(),
            self.chat_state_handle.get_system_message(),
            self.chat_state_handle.get_conversation(),
        );
        let full_conversation_estimate =
            xai_chat_state::compaction_utils::estimate_compaction_conversation_tokens(
                &full_conversation,
            );
        let assembly_start = std::time::Instant::now();
        let segment_messages = if self.compaction.compaction_mode.writes_segments() {
            xai_chat_state::compaction_utils::prepare_conversation_for_segment(
                full_conversation.clone(),
            )
        } else {
            Vec::new()
        };
        let verbatim_input_enabled = self.compaction.verbatim_input && !lossy_input;
        let mut simplified_messages = if verbatim_input_enabled {
            xai_chat_state::compaction_utils::prepare_conversation_for_verbatim_summarization(
                full_conversation,
                summary_strips_reasoning,
            )
        } else {
            xai_chat_state::compaction_utils::prepare_conversation_for_summarization(
                full_conversation,
            )
        };
        if verbatim_input_enabled {
            simplified_messages =
                apply_turn_image_budget_and_prune(&self.chat_state_handle, simplified_messages)
                    .await;
        }
        let pre_compaction_ms = assembly_start.elapsed().as_millis() as u64;
        if conv_len == 0 {
            tracing::error!(
                session_id = %self.session_info.id.0,
                "Compaction failed: conversation is empty (ChatStateActor may have died)"
            );
            return Err(acp::Error::internal_error().data(format!(
                "{COMPACTION_FAILED_GUARD_PREFIX}conversation is empty"
            )));
        }
        let system_message = match system_message {
            Some(msg) => msg,
            None => {
                tracing::error!(
                    session_id = %self.session_info.id.0,
                    conversation_len = conv_len,
                    "Compaction failed: no system message in conversation history"
                );
                return Err(acp::Error::internal_error().data(format!(
                    "{COMPACTION_FAILED_GUARD_PREFIX}no system message in conversation history"
                )));
            }
        };
        if simplified_messages.is_empty() {
            tracing::error!(
                session_id = %self.session_info.id.0,
                conversation_len = conv_len,
                "Compaction failed: simplified conversation is empty"
            );
            return Err(acp::Error::internal_error().data(format!(
                "{COMPACTION_FAILED_GUARD_PREFIX}simplified conversation is empty"
            )));
        }
        if !simplified_messages
            .iter()
            .any(|msg| matches!(msg, ConversationItem::System(_)))
        {
            tracing::error!(
                session_id = %self.session_info.id.0,
                conversation_len = conv_len,
                simplified_len = simplified_messages.len(),
                "Compaction failed: no system message in simplified conversation"
            );
            return Err(acp::Error::internal_error().data(format!(
                "{COMPACTION_FAILED_GUARD_PREFIX}no system message in simplified conversation"
            )));
        }
        let sampling_config = self.reconstruct_full_config().await;
        let sampling_client = self.prepare_chat_completion(false).await?;
        let backend_search_active = self.backend_search_active();
        let effective_tool_defs: Vec<xai_grok_sampling_types::ToolDefinition> = self
            .prepare_tool_definitions()
            .await
            .into_iter()
            .filter(|td| !backend_search_active || td.function.name != "web_search")
            .collect();
        let compaction_tool_tokens =
            xai_chat_state::estimate_tool_definitions_tokens(&effective_tool_defs);
        let compaction_tools: Vec<xai_grok_sampling_types::ToolSpec> = effective_tool_defs
            .into_iter()
            .map(xai_grok_sampling_types::ToolSpec::from)
            .collect();
        let compaction_hosted_tools: Vec<xai_grok_sampling_types::HostedTool> =
            self.hosted_tools_for_turn();
        if lossy_input {
            simplified_messages = xai_chat_state::compaction_utils::fit_conversation_to_budget(
                simplified_messages,
                lossy_input_budget(context_window, compaction_tool_tokens),
            );
        }
        tracing::info!(
            num_tools = compaction_tools.len(),
            tool_tokens = compaction_tool_tokens,
            "Running compact with model '{}' (user model: '{}')",
            &sampling_config.model,
            &sampling_config.model
        );
        let mut last_error: Option<acp::Error> = None;
        let mut last_failure_outcome = CompactionOutcome::Failed;
        let mut last_failure_reason: Option<SuppressReason> = None;
        let single_pass_fits_full_history =
            single_pass_full_history_fits(tokens_before, context_window);
        let mut input_stage = if verbatim_input_enabled {
            let (turns, stage) = start_verbatim_compact_turns(
                simplified_messages,
                compaction_tool_tokens,
                context_window,
                single_pass_fits_full_history,
            );
            simplified_messages = turns;
            stage
        } else {
            CompactInputStage::Lossy
        };
        let use_short_prompt = false;
        let started_at = chrono::Utc::now().to_rfc3339();
        let simplified_estimate =
            xai_chat_state::compaction_utils::estimate_compaction_conversation_tokens(
                &simplified_messages,
            );
        let estimated_input_tokens =
            xai_chat_state::compaction_utils::calibrated_compaction_input_tokens(
                simplified_estimate,
                full_conversation_estimate,
                token_state.total_tokens,
                token_state.estimate_at_last_response,
                token_state.estimated_tokens_since_model,
            );
        let auto_trigger = matches!(trigger, xai_grok_telemetry::events::CompactionTrigger::Auto);
        let wall_clock_budget_secs = self
            .agent
            .borrow()
            .compaction_policy()
            .wall_clock_budget_secs;
        let sampler = crate::session::helpers::full_replace_compaction::ShellCompactionSampler::new(
            use_short_prompt,
            user_context.clone(),
            compaction_tools.clone(),
            compaction_hosted_tools.clone(),
            compaction_tool_tokens,
            sampling_client,
            self.session_info.id.clone(),
            sampling_config.clone(),
            self.inference_idle_timeout,
            wall_clock_budget_secs,
            self.compaction.tool_choice,
            cancel.clone(),
        );
        let observer =
            crate::session::helpers::full_replace_compaction::ShellFullReplaceObserver::new(
                trigger,
                context_window,
                compaction.compaction_id.clone(),
                self.session_info.id.0.to_string(),
                estimated_input_tokens,
                retry_delay_secs,
            );
        let fr_config = xai_grok_compaction::FullReplaceConfig {
            max_attempts: max_retries,
            retry_delay_secs,
            sampling_timeout_secs: 0,
        };
        let mut request_turns = simplified_messages.clone();
        let mut input_overflow_rejections: u32 = 0;
        let mut window_squeeze_attempted = false;
        let prefer_single_pass =
            input_stage == CompactInputStage::Verbatim && single_pass_fits_full_history;
        let two_pass_output = self
            .try_two_pass_pass2_apply(
                user_context.as_deref(),
                summary_strips_reasoning,
                prefer_single_pass,
                tokens_before,
                context_window,
            )
            .await;
        let two_pass_used = two_pass_output.is_some();
        let mut compact_summary: Option<String> =
            two_pass_output.as_ref().map(|o| o.content.clone());
        let compaction_started = std::time::Instant::now();
        while compact_summary.is_none() {
            match xai_grok_compaction::sample_full_replace_summary(
                &sampler,
                &request_turns,
                user_context.as_deref(),
                &fr_config,
                &observer,
            )
            .await
            {
                Ok(summary) => {
                    compact_summary = Some(summary.summary);
                    break;
                }
                Err(xai_grok_compaction::FullReplaceError::NothingToCompact) => {
                    last_error = Some(
                        acp::Error::internal_error()
                            .data(format!("{COMPACT_FAILED_PREFIX}nothing to compact")),
                    );
                    break;
                }
                Err(xai_grok_compaction::FullReplaceError::EmptyResponse) => {
                    let current_estimate =
                        xai_chat_state::compaction_utils::estimate_compaction_conversation_tokens(
                            &request_turns,
                        );
                    if !window_squeeze_attempted
                        && window_squeeze_shrink_needed(
                            current_estimate,
                            context_window,
                            compaction_tool_tokens,
                        )
                    {
                        // Window-pressed thinking-only/length stops read as an
                        // empty summary; shrink the oldest real history (clamp to
                        // the last assistant with tool stubs) once instead of
                        // re-sending the same payload.
                        let clamped = xai_chat_state::compaction_utils::clamp_summary_input_to_last_assistant(
                            request_turns.clone(),
                        );
                        let stub_tokens: u64 = clamped
                            .iter()
                            .filter(|item| {
                                matches!(
                                    item,
                                    ConversationItem::ToolResult(tr)
                                        if tr.content.as_ref()
                                            == xai_chat_state::compaction_utils::COMPACTION_TOOL_RESULT_STUB
                                )
                            })
                            .map(xai_chat_state::compaction_utils::estimate_compaction_item_tokens)
                            .sum();
                        let instruction_tokens = xai_token_estimation::estimate_tokens(
                            &build_compaction_prompt(user_context.as_deref(), use_short_prompt),
                        );
                        let measured_budget =
                            xai_chat_state::compaction_utils::summary_input_budget_with_margin(
                                tokens_before,
                                stub_tokens,
                                instruction_tokens,
                            );
                        // The measured budget covers the whole request (instruction + tool specs
                        // included); fit_summary_input_to_budget only sees the conversation items.
                        let shrink_budget = measured_budget
                            .saturating_sub(instruction_tokens)
                            .saturating_sub(compaction_tool_tokens);
                        let target = (fitted_input_budget(
                            context_window,
                            compaction_tool_tokens,
                        )
                        .saturating_mul(3)
                            / 4)
                        .min(shrink_budget);
                        let shrunk = xai_chat_state::compaction_utils::fit_summary_input_to_budget(
                            clamped, target,
                        );
                        let shrunk_estimate =
                            xai_chat_state::compaction_utils::estimate_compaction_conversation_tokens(
                                &shrunk,
                            );
                        if shrunk_estimate < current_estimate && !shrunk.is_empty() {
                            window_squeeze_attempted = true;
                            tracing::warn!(
                                session_id = %self.session_info.id.0,
                                current_estimate,
                                shrunk_estimate,
                                target,
                                measured_budget,
                                stub_tokens,
                                instruction_tokens,
                                "compaction returned empty under window pressure; retrying once with a shrunk oldest-history input"
                            );
                            request_turns = shrunk;
                            continue;
                        }
                    }
                    last_failure_outcome = if observer.degenerate_seen() {
                        CompactionOutcome::Degenerate
                    } else {
                        CompactionOutcome::Transient
                    };
                    last_error = Some(acp::Error::internal_error().data(
                        observer.last_error_message().unwrap_or_else(|| {
                            format!("{COMPACT_FAILED_PREFIX}model returned empty response")
                        }),
                    ));
                    break;
                }
                Err(xai_grok_compaction::FullReplaceError::Sampler {
                    message,
                    deterministic,
                    context_overflow,
                }) => {
                    if cancel.is_cancelled()
                        || message.contains(
                            crate::session::helpers::session_compact::COMPACT_CANCELLED_MSG,
                        )
                    {
                        return self.emit_compact_cancelled(auto_trigger).await;
                    }
                    if context_overflow {
                        let next_stage = match input_stage {
                            CompactInputStage::Verbatim => Some(CompactInputStage::VerbatimFitted),
                            CompactInputStage::VerbatimFitted => Some(CompactInputStage::Lossy),
                            CompactInputStage::Lossy => None,
                        };
                        if let Some(stage) = next_stage {
                            input_overflow_rejections += 1;
                            xai_grok_telemetry::session_ctx::log_event(
                                xai_grok_telemetry::events::CompactionRetryDegraded {
                                    trigger,
                                    reason: "input_overflow",
                                    from_stage: Some(input_stage.into()),
                                    to_stage: Some(stage.into()),
                                    summary_chars: None,
                                    attempt: observer.attempt_count(),
                                    context_window,
                                    compaction_id: compaction.compaction_id.clone(),
                                },
                            );
                            tracing::warn!(
                                session_id = %self.session_info.id.0,
                                ?stage,
                                error = %message,
                                "Compaction input overflowed deterministically; stepping down the input ladder to avoid an incompactable state"
                            );
                            let conv = self.chat_state_handle.get_conversation().await;
                            request_turns = match stage {
                                CompactInputStage::VerbatimFitted => {
                                    let verbatim = xai_chat_state::compaction_utils::prepare_conversation_for_verbatim_summarization(
                                        conv,
                                        summary_strips_reasoning,
                                    );
                                    let pruned = apply_turn_image_budget_and_prune(
                                            &self.chat_state_handle,
                                            verbatim,
                                        )
                                        .await;
                                    let clamped = xai_chat_state::compaction_utils::clamp_summary_input_to_last_assistant(
                                        pruned,
                                    );
                                    xai_chat_state::compaction_utils::fit_summary_input_to_budget(
                                        clamped,
                                        fitted_input_budget(context_window, compaction_tool_tokens),
                                    )
                                }
                                CompactInputStage::Lossy => {
                                    let lossy = xai_chat_state::compaction_utils::prepare_conversation_for_summarization(
                                        conv,
                                    );
                                    let clamped = xai_chat_state::compaction_utils::clamp_summary_input_to_last_assistant(
                                        lossy,
                                    );
                                    xai_chat_state::compaction_utils::fit_summary_input_to_budget(
                                        clamped,
                                        lossy_input_budget(context_window, compaction_tool_tokens),
                                    )
                                }
                                CompactInputStage::Verbatim => {
                                    unreachable!("ladder only steps forward")
                                }
                            };
                            input_stage = stage;
                            continue;
                        }
                        last_failure_outcome = CompactionOutcome::Deterministic;
                        last_failure_reason = Some(SuppressReason::Size);
                        if auto_trigger {
                            self.suppress_auto_compaction(
                                SuppressReason::Size,
                                &message,
                                estimated_input_tokens,
                                context_window,
                            )
                            .await;
                        }
                        last_error = Some(acp::Error::internal_error().data(message));
                        break;
                    }
                    if deterministic {
                        last_failure_outcome = CompactionOutcome::Deterministic;
                        let reason = Self::classify_suppress_reason(&message);
                        last_failure_reason = Some(reason);
                        if auto_trigger {
                            self.suppress_auto_compaction(
                                reason,
                                &message,
                                estimated_input_tokens,
                                context_window,
                            )
                            .await;
                        }
                        last_error = Some(acp::Error::internal_error().data(message));
                        break;
                    }
                    last_failure_outcome = CompactionOutcome::Transient;
                    last_error = Some(acp::Error::internal_error().data(message));
                    break;
                }
            }
        }
        let telemetry = observer.into_telemetry();
        let sampled_usage = if two_pass_used {
            None
        } else {
            sampler.take_usage_total()
        };
        if two_pass_output.is_none()
            && let Some(request_chat_history) = sampler.take_last_attempted_items()
        {
            self.persist_compaction_request_artifact(
                request_chat_history,
                compaction_tools,
                use_short_prompt,
                &sampling_config.model,
                trigger,
                compact_summary
                    .as_deref()
                    .or(telemetry.last_rejected_summary.as_deref()),
                last_error.as_ref(),
                telemetry.attempts,
                telemetry.attempt_details,
                started_at,
            );
        }
        let compact_output = match compact_summary {
            Some(_) => match two_pass_output {
                Some(tp) => tp,
                None => sampler
                    .take_last_success()
                    .expect("a successful full-replace sample stashes its CompactOutput"),
            },
            None => {
                let span = tracing::Span::current();
                span.record("compaction_attempts", telemetry.attempts as i64);
                span.record(
                    "compaction_degenerate_rejections",
                    telemetry.degenerate_rejections as i64,
                );
                span.record(
                    "compaction_input_overflow_rejections",
                    input_overflow_rejections as i64,
                );
                span.record(
                    "compaction_deterministic_rejections",
                    telemetry.deterministic_rejections as i64,
                );
                span.record(
                    "compaction_transient_rejections",
                    telemetry.transient_rejections as i64,
                );
                span.record("compaction_outcome", last_failure_outcome.as_ref());
                if let Some(reason) = last_failure_reason {
                    span.record("compaction_failure_reason", reason.as_ref());
                }
                // Tokens spent on rejected samples are real spend; record what the
                // provider reported before surfacing the failure.
                if let Some(usage) = sampled_usage.as_ref() {
                    self.record_usage_sample(
                        xai_grok_tools::model_usage_ledger::CallPurpose::Compaction,
                        &sampling_config.model,
                        usage,
                        compaction_started.elapsed().as_millis() as u64,
                    );
                }
                return Err(last_error.unwrap_or_else(|| {
                    acp::Error::internal_error().data("compaction failed: unknown error")
                }));
            }
        };
        if let Some(usage) = compact_output.usage.as_ref() {
            tracing::info!(
                session_id = %self.session_info.id.0,
                prompt_tokens = usage.prompt_tokens,
                cached_prompt_tokens = usage.cached_prompt_tokens,
                cache_creation_prompt_tokens = usage.cache_creation_prompt_tokens,
                "compaction: prompt cache usage"
            );
        }
        if !two_pass_used {
            self.record_compaction_usage(
                &sampling_config.model,
                sampled_usage.as_ref(),
                estimated_input_tokens,
                &compact_output.content,
                compaction_started.elapsed().as_millis() as u64,
            );
        }
        // LOCAL(compaction-handoff): repeated full-replace passes used to grow
        // the replacement summary without bound (a prior summary was treated as
        // authoritative and carried forward). Bound the handoff here, after both
        // single-pass and two-pass sampling, while keeping the raw output for the
        // segment/artifact stores. The budget follows zcode's output reserve:
        // max(21k, 8% of the window), capped by the model's max output.
        let summary_budget_tokens =
            xai_chat_state::compaction_utils::compaction_summary_token_budget(
                context_window,
                sampling_config.max_completion_tokens.map(u64::from),
            );
        let (generate_session_compact, summary_capped) =
            xai_chat_state::compaction_utils::cap_compaction_summary(
                &compact_output.content,
                summary_budget_tokens,
            );
        let summary_raw_chars = compact_output.content.chars().count();
        let user_message_prefix = self.build_user_message_prefix().await;
        let conversation = self.chat_state_handle.get_conversation().await;
        let (discovered_agents_md, all_skills_for_compaction, _edited_paths, mut state_context) =
            if use_short_prompt {
                let empty_edited: std::collections::BTreeSet<String> = Default::default();
                let ctx = CompactionStateContext::build(
                    &conversation,
                    CompactionInputs {
                        goal_objective: self.goal_objective_for_compaction(),
                        ..Default::default()
                    },
                )
                .await;
                (Vec::<std::path::PathBuf>::new(), vec![], empty_edited, ctx)
            } else {
                let agents_md: Vec<std::path::PathBuf> = self
                    .agent
                    .borrow()
                    .tool_bridge()
                    .agents_md_reminded_paths()
                    .await
                    .into_iter()
                    .collect();
                let skills = self.slash_skills_for_resolve().await;
                let edited_paths = self.chat_state_handle.get_agent_edited_paths().await;
                let ctx = {
                    let bridge_tasks = self
                        .agent
                        .borrow()
                        .tool_bridge()
                        .list_background_tasks()
                        .await;
                    let pending_tasks: Vec<_> =
                        bridge_tasks.into_iter().filter(|t| !t.completed).collect();
                    let (execute_tool_name, monitor_tool_name) = if pending_tasks.is_empty() {
                        (None, None)
                    } else {
                        let agent_ref = self.agent.borrow();
                        let bridge = agent_ref.tool_bridge();
                        let empty = serde_json::json!({});
                        let execute = bridge
                            .render_prompt("${{ tools.by_kind.execute }}", &empty)
                            .await
                            .filter(|s| !s.is_empty() && !s.contains("by_kind"));
                        let monitor = bridge
                            .render_prompt("${{ tools.by_kind.monitor }}", &empty)
                            .await
                            .filter(|s| !s.is_empty() && !s.contains("by_kind"));
                        (execute, monitor)
                    };
                    let running_tasks: Vec<_> = pending_tasks
                        .into_iter()
                        .map(|t| {
                            let tool_name = match t.kind {
                                xai_grok_tools::computer::types::TaskKind::Monitor => {
                                    monitor_tool_name.clone()
                                }
                                xai_grok_tools::computer::types::TaskKind::Bash => {
                                    execute_tool_name.clone()
                                }
                            };
                            CompactionStateContext::task_summary(
                                t.task_id, t.command, "running", tool_name,
                            )
                        })
                        .collect();
                    let running_subagents = if let Some(ref event_tx) =
                        self.tool_context.subagent_event_tx
                    {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        use xai_grok_tools::implementations::grok_build::task::types::{
                            SubagentEvent, SubagentListActiveRequest,
                        };
                        let _ =
                            event_tx.send(SubagentEvent::ListActive(SubagentListActiveRequest {
                                parent_session_id: self.session_id_string(),
                                respond_to: tx,
                            }));
                        rx.await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|s| crate::session::helpers::compaction_context::RunningSubagentSummary {
                            subagent_id: s.subagent_id,
                            subagent_type: s.subagent_type,
                            description: s.description,
                            elapsed_ms: s.elapsed_ms,
                        })
                        .collect()
                    } else {
                        vec![]
                    };
                    let connected_mcp_servers = {
                        use crate::session::helpers::compaction_context::CompactionServerSummary;
                        use xai_grok_tools::implementations::search_tool::{
                            sanitize_description, truncate_description,
                        };
                        self.connected_server_summaries()
                            .into_iter()
                            .map(|s| {
                                let desc = s
                                    .description
                                    .map(|d| truncate_description(&sanitize_description(&d)))
                                    .filter(|d| !d.is_empty());
                                CompactionServerSummary {
                                    name: s.name,
                                    tool_count: s.tool_count,
                                    description: desc,
                                }
                            })
                            .collect()
                    };
                    let todos = {
                        use crate::session::helpers::compaction_context::{
                            TodoSummary, TodoSummaryStatus,
                        };
                        use crate::tools::todo::{TodoState, TodoStatus};
                        use xai_grok_tools::types::resources::State;
                        let bridge = self.agent.borrow().tool_bridge().clone();
                        bridge
                            .read_resource::<State<TodoState>>()
                            .await
                            .map(|s| {
                                s.0.todo_items_with_ids()
                                    .map(|(id, item)| TodoSummary {
                                        id: id.clone(),
                                        content: item.content.clone(),
                                        status: match item.status {
                                            TodoStatus::Pending => TodoSummaryStatus::Pending,
                                            TodoStatus::InProgress => TodoSummaryStatus::InProgress,
                                            TodoStatus::Completed => TodoSummaryStatus::Completed,
                                            TodoStatus::Cancelled => TodoSummaryStatus::Cancelled,
                                        },
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let scheduled_loops = {
                        use crate::session::helpers::compaction_context::ScheduledLoopSummary;
                        let now = chrono::Utc::now();
                        let bridge = self.agent.borrow().tool_bridge().clone();
                        bridge
                        .list_scheduled_tasks()
                        .await
                        .into_iter()
                        .filter(|t| t.pending_fire_at(now).is_some())
                        .map(|t| {
                            let next_fire_at = format_loop_next_fire(
                                t.next_fire_at(),
                                now,
                            );
                            let interval =
                                xai_grok_tools::implementations::grok_build::scheduler::interval::schedule_to_human(
                                    t.effective_schedule(),
                                );
                            ScheduledLoopSummary {
                                task_id: t.id,
                                interval,
                                next_fire_at,
                                prompt: t.prompt,
                                recurring: t.recurring,
                                durable: t.durable,
                            }
                        })
                        .collect()
                    };
                    let workflows = {
                        use crate::session::helpers::compaction_context::WorkflowRunSummary;
                        let tracker = self.workflow_tracker().await;
                        let guard = tracker.lock();
                        guard
                            .list()
                            .into_iter()
                            .filter(|r| !r.status.is_terminal())
                            .map(|r| WorkflowRunSummary {
                                elapsed_ms: guard.elapsed_ms(&r.run_id),
                                name: r.name,
                                run_id: r.run_id,
                                status: r.status.as_ref().to_string(),
                                objective: r.objective,
                                current_phase: r.current_phase,
                                agents_used: r.agents_used,
                                agent_budget: r.agent_budget,
                            })
                            .collect::<Vec<_>>()
                    };
                    let workflow_tool_name = if workflows.is_empty() {
                        None
                    } else {
                        use xai_grok_tools::types::tool::ToolKind;
                        self.agent
                            .borrow()
                            .tool_bridge()
                            .tool_for_kind(ToolKind::Workflow)
                            .await
                            .filter(|s| !s.is_empty())
                    };
                    CompactionStateContext::build(
                        &conversation,
                        CompactionInputs {
                            running_tasks,
                            running_subagents,
                            agent_edited_paths: edited_paths.clone(),
                            connected_mcp_servers,
                            todos,
                            scheduled_loops,
                            workflows,
                            workflow_tool_name,
                            goal_objective: self.goal_objective_for_compaction(),
                            ..Default::default()
                        },
                    )
                    .await
                };
                (agents_md, skills, edited_paths, ctx)
            };
        if self.is_cursor_harness() {
            state_context.images = CompactionImageContext::default();
        }
        let harvested_paths = std::mem::take(&mut state_context.images.attached_paths);
        let (kept, dropped_paths) = if harvested_paths.is_empty() {
            (Vec::new(), 0)
        } else {
            match crate::session::persistence::ensure_owner_only_session_dir(&self.session_info) {
                Ok(session_dir) => {
                    retain_session_asset_files(
                        harvested_paths,
                        &crate::session::image_describe::session_assets_dir(&session_dir),
                    )
                    .await
                }
                Err(error) => {
                    tracing::warn!(
                        ?error,
                        "compaction: session dir unavailable; attached image paths dropped"
                    );
                    (Vec::new(), harvested_paths.len())
                }
            }
        };
        state_context.images.attached_paths = kept;
        if dropped_paths > 0 {
            tracing::debug!(
                session_id = %self.session_info.id.0,
                dropped_paths,
                "compaction: dropped attached image paths that are not session asset files"
            );
        }
        use crate::session::helpers::compaction_context::SubagentToolNames;
        let subagent_tool_names: Option<SubagentToolNames> =
            if use_short_prompt || state_context.running_subagents.is_empty() {
                None
            } else {
                let agent_ref = self.agent.borrow();
                let bridge = agent_ref.tool_bridge();
                let empty = serde_json::json!({});
                let poll_name = bridge
                    .render_prompt("${{ tools.by_kind.background_task_action }}", &empty)
                    .await
                    .filter(|s| !s.is_empty() && !s.contains("by_kind"));
                let cancel_name = bridge
                    .render_prompt("${{ tools.by_kind.kill_task_action }}", &empty)
                    .await
                    .filter(|s| !s.is_empty() && !s.contains("by_kind"));
                match (poll_name, cancel_name) {
                    (Some(poll), Some(cancel)) => Some(SubagentToolNames { poll, cancel }),
                    (poll, cancel) => {
                        tracing::warn!(
                            session_id = %self.session_info.id.0,
                            poll_resolved = poll.is_some(),
                            cancel_resolved = cancel.is_some(),
                            "could not resolve subagent tool names, \
                             omitting subagent reminder from compacted conversation"
                        );
                        None
                    }
                }
            };
        use crate::session::helpers::compaction_context::McpToolNames;
        let mcp_tool_names: Option<McpToolNames> =
            if use_short_prompt || state_context.connected_mcp_servers.is_empty() {
                None
            } else {
                let agent_ref = self.agent.borrow();
                let bridge = agent_ref.tool_bridge();
                let empty = serde_json::json!({});
                let search_name = bridge
                    .render_prompt("${{ tools.by_kind.search_tool }}", &empty)
                    .await
                    .filter(|s| !s.is_empty() && !s.contains("by_kind"));
                let call_name = bridge
                    .render_prompt("${{ tools.by_kind.use_tool }}", &empty)
                    .await
                    .filter(|s| !s.is_empty() && !s.contains("by_kind"));
                match (search_name, call_name) {
                    (Some(search), Some(call)) => Some(McpToolNames { search, call }),
                    _ => None,
                }
            };
        let memory_backend_impl = {
            let g = self.memory.storage.borrow();
            g.as_ref()
                .zip(self.memory.backend_params.as_ref())
                .map(|(storage, params)| {
                    crate::session::memory::MemoryBackendImpl::from_session_params(
                        storage.clone(),
                        &crate::session::memory::MemoryBackendParams {
                            search_source:
                                crate::session::memory::MemorySearchSource::CompactionRecovery,
                            ..params.clone()
                        },
                    )
                })
        };
        let memory_opt_out = false;
        let memory_ref: Option<&dyn xai_grok_tools::types::memory_backend::MemoryBackend> =
            if memory_opt_out {
                None
            } else {
                memory_backend_impl
                    .as_ref()
                    .map(|b| b as &dyn xai_grok_tools::types::memory_backend::MemoryBackend)
            };
        let suppress_state_reminder = false;
        let workflow_listing = self.workflow_listing_for_prompt();
        let system_reminder = if suppress_state_reminder {
            workflow_listing.as_deref().map(|listing| {
                let tag = self.reminder_wrapper_tag();
                format!("<{tag}>\n## Available Workflows\n{listing}\n</{tag}>")
            })
        } else {
            to_system_reminder(
                &state_context,
                &discovered_agents_md,
                &all_skills_for_compaction,
                memory_ref,
                subagent_tool_names.as_ref(),
                mcp_tool_names.as_ref(),
                workflow_listing.as_deref(),
            )
            .await
        };
        let v2_memory_context = if self.memory.can_expose_v2() {
            if let Some(storage) = self.memory.storage() {
                let compact_index = self.memory.v2_config.compact_index_enabled;
                match tokio::task::spawn_blocking(move || {
                    crate::session::helpers::memory_context::format_v2_memory_context(
                        &storage,
                        compact_index,
                    )
                })
                .await
                {
                    Ok(Ok(context)) => {
                        let injected_bytes = context.content.len() as u64;
                        self.memory.record_injected_bytes(injected_bytes);
                        crate::session::memory_observation::log_memory_injection(
                            self.session_info.id.to_string(),
                            xai_grok_telemetry::memory_telemetry::MemoryInjectionOutcome::Results,
                            crate::session::memory_observation::MemoryInjectionMetrics {
                                result_count: context
                                    .global_entry_count
                                    .saturating_add(context.workspace_entry_count),
                                injected_bytes,
                                estimated_tokens: xai_token_estimation::estimate_tokens(
                                    &context.content,
                                ),
                                global_entry_count: context.global_entry_count,
                                workspace_entry_count: context.workspace_entry_count,
                                compact_index,
                                ..Default::default()
                            },
                        );
                        Some(context.content)
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(
                            target: xai_grok_telemetry::memory_log::TARGET,
                            %error,
                            "MEMORY_COMPACTION_RECOVERY: failed to refresh v2 manifests"
                        );
                        crate::session::memory_observation::log_memory_injection(
                            self.session_info.id.to_string(),
                            xai_grok_telemetry::memory_telemetry::MemoryInjectionOutcome::Error,
                            crate::session::memory_observation::MemoryInjectionMetrics {
                                compact_index,
                                ..Default::default()
                            },
                        );
                        None
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: xai_grok_telemetry::memory_log::TARGET,
                            %error,
                            "MEMORY_COMPACTION_RECOVERY: v2 manifest task failed"
                        );
                        crate::session::memory_observation::log_memory_injection(
                            self.session_info.id.to_string(),
                            xai_grok_telemetry::memory_telemetry::MemoryInjectionOutcome::Error,
                            crate::session::memory_observation::MemoryInjectionMetrics {
                                compact_index,
                                ..Default::default()
                            },
                        );
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let system_reminder = match (system_reminder, v2_memory_context) {
            (Some(mut reminder), Some(context)) => {
                reminder.push_str("\n\n");
                reminder.push_str(&context);
                Some(reminder)
            }
            (None, Some(context)) => Some(context),
            (reminder, None) => reminder,
        };
        let system_reminder = {
            let plan_path = {
                let guard = self.plan_mode.lock();
                guard
                    .is_active()
                    .then(|| guard.plan_file_path().to_path_buf())
            };
            if let Some(plan_path) = plan_path {
                let plan_has_content =
                    crate::session::plan_mode::plan_file_has_content(&plan_path).await;
                let template = crate::session::plan_mode::plan_mode_reminder_full_template();
                let wrapper = self.reminder_wrapper_tag();
                let rendered = self
                    .render_plan_template(template, &plan_path, plan_has_content)
                    .await;
                match (system_reminder, rendered) {
                    (Some(mut existing), Some(plan_section)) => {
                        if let Some(pos) = existing.rfind("</system-reminder>") {
                            existing.insert_str(pos, &format!("\n\n{}\n", plan_section));
                        } else {
                            existing.push_str("\n\n");
                            existing.push_str(&plan_section);
                        }
                        Some(existing)
                    }
                    (None, Some(plan_section)) => Some(format!(
                        "<{tag}>\n{body}\n</{tag}>",
                        tag = wrapper,
                        body = plan_section,
                    )),
                    (existing, None) => {
                        tracing::warn!(
                            session_id = %self.session_info.id.0,
                            "compaction: plan mode active but template render failed"
                        );
                        existing
                    }
                }
            } else {
                system_reminder
            }
        };
        let system_reminder = if let Some(goal_section) = self.compaction_goal_section().await {
            use crate::session::acp_session::splice_goal_section;
            match system_reminder {
                Some(existing) => Some(splice_goal_section(&existing, &goal_section)),
                None => {
                    let tag = self.reminder_wrapper_tag();
                    Some(format!("<{tag}>\n{goal_section}\n</{tag}>"))
                }
            }
        } else {
            system_reminder
        };
        #[cfg(feature = "codemode-monty")]
        let system_reminder = {
            let toolset = self.tool_bridge_handle().toolset();
            let store_block = match toolset
                .get_resource_cloned::<crate::session::acp_session::codemode::CodeModeStoreIndex>()
                .await
            {
                Some(index) => {
                    xai_grok_codemode::format_stored_values_block(&index.snapshot())
                }
                None => None,
            };
            match store_block {
                Some(section) => {
                    crate::session::helpers::compaction_context::splice_reminder_section(
                        system_reminder,
                        &section,
                        self.reminder_wrapper_tag(),
                    )
                }
                None => system_reminder,
            }
        };
        let prefix_len = if self
            .compaction
            .prefix_released
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0
        } else {
            self.startup_hints.inherited_prefix_len.unwrap_or(0)
        };
        // LOCAL(compaction-file-restore): re-read the most recent ledger files and splice their
        // current contents into the compacted reminder so they persist across a cold replay.
        let restored_files = self
            .build_restored_files_after_compaction(&conversation, prefix_len)
            .await;
        let crate::session::read_ledger::RestoredFiles {
            section: restored_section,
            retained_entries: restored_ledger_entries,
        } = restored_files;
        let system_reminder = crate::session::helpers::compaction_context::splice_reminder_section(
            system_reminder,
            restored_section.as_deref().unwrap_or(""),
            self.reminder_wrapper_tag(),
        );
        if let Some(ref recovery_backend) = memory_backend_impl {
            let n = recovery_backend
                .search_counter
                .load(std::sync::atomic::Ordering::Relaxed);
            if n > 0 {
                self.memory
                    .compaction_recovery_count
                    .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                tracing::debug!(
                    target: xai_grok_telemetry::memory_log::TARGET,
                    count = n,
                    "MEMORY_COMPACTION_RECOVERY: {} search(es) performed",
                    n,
                );
            }
        }
        let agents_md_reminder = self.agent.borrow().agents_md_user_reminder();
        let compaction_context = state_context.for_compaction();
        let compaction_state_context: &CompactionStateContext = &compaction_context;
        tracing::debug!(
            session_id = %self.session_info.id.0,
            has_last_user_query = compaction_state_context.last_user_query.is_some(),
            last_turn_image_parts = compaction_state_context.images.last_turn_image_parts.len(),
            has_last_turn_image_files = compaction_state_context
                .images
                .last_turn_image_files
                .is_some(),
            "compaction: last-turn image context"
        );
        let summary_count = self
            .compaction
            .count
            .load(std::sync::atomic::Ordering::Relaxed);
        // LOCAL(compaction-handoff): the compacted context keeps only the
        // bounded handoff card. Full pre-compaction history goes to the
        // workspace's .handoff/auto-compaction/<session>.jsonl log, which the
        // card points at; a write failure degrades to the session transcript.
        let handoff_path = if crate::session::helpers::compaction_handoff::enabled() {
            match crate::session::helpers::compaction_handoff::write_record(
                std::path::Path::new(&self.session_info.cwd),
                self.session_info.id.0.as_ref(),
                summary_count,
                trigger_str,
                &conversation,
            )
            .await
            {
                Ok(path) => Some(path),
                Err(error) => {
                    tracing::warn!(
                        session_id = %self.session_info.id.0,
                        %error,
                        "compaction: automatic .handoff record failed; falling back to the session transcript"
                    );
                    None
                }
            }
        } else {
            None
        };
        let transcript_hint = {
            let base = self.transcript_hint();
            let handoff = handoff_path.as_ref().map(|path| {
                crate::session::helpers::compaction_handoff::pointer_note(
                    std::path::Path::new(&self.session_info.cwd),
                    path,
                )
            });
            match (base, handoff) {
                (Some(base), Some(handoff)) => Some(format!("{base}{handoff}")),
                (None, Some(handoff)) => Some(handoff),
                (base, None) => base,
            }
        };
        // LOCAL(token-economy P1): carry the original goal and verbatim user
        // messages across compactions outside the LLM summary. Existing fields
        // are append-only; `original_goal` is captured once. `[compaction]
        // relay_anchor = false` restores the legacy summary-only history.
        let relay_anchor_enabled = self.agent.borrow().compaction_policy().relay_anchor_enabled;
        let relay_anchor = if relay_anchor_enabled {
            let previous_relay_anchor =
                xai_chat_state::compaction_relay::parse_relay_anchor(&conversation);
            let anchor = xai_chat_state::compaction_relay::extract_relay_anchor(
                &conversation,
                previous_relay_anchor.as_ref(),
                summary_count,
                self.goal_objective_for_compaction().as_deref(),
            );
            let relay_chars = xai_chat_state::compaction_relay::render_relay_anchor(&anchor).len();
            // Observed payoff: messages the summary did not carry verbatim.
            // A consistently zero count means the anchor is redundant on this
            // model; a non-zero count is the long-horizon case it protects.
            let (relay_summary_verbatim_hits, relay_summary_verbatim_missing) =
                xai_chat_state::compaction_relay::summary_verbatim_coverage(
                    &generate_session_compact,
                    &anchor.user_messages,
                );
            tracing::info!(
                relay_generation = anchor.generation,
                relay_user_messages = anchor.user_messages.len(),
                relay_new_user_messages = anchor.new_user_messages,
                relay_chars,
                relay_summary_verbatim_hits,
                relay_summary_verbatim_missing,
                summary_count,
                "compaction: relay anchor carried forward"
            );
            if previous_relay_anchor.is_some() && anchor.new_user_messages == 0 {
                tracing::warn!(
                    session_id = %self.session_info.id.0,
                    relay_generation = anchor.generation,
                    summary_count,
                    "compaction: no new real user messages since the previous relay anchor; verify the handoff still reflects progress"
                );
            }
            xai_grok_telemetry::unified_log::info(
                "shell.relay_compact",
                Some(self.session_info.id.0.as_ref()),
                Some(serde_json::json!({
                    "relay_generation": anchor.generation,
                    "relay_user_messages": anchor.user_messages.len(),
                    "relay_new_user_messages": anchor.new_user_messages,
                    "relay_chars": relay_chars,
                    "relay_summary_verbatim_hits": relay_summary_verbatim_hits,
                    "relay_summary_verbatim_missing": relay_summary_verbatim_missing,
                    "summary_count": summary_count,
                })),
            );
            Some(anchor)
        } else {
            None
        };
        let apply_start = std::time::Instant::now();
        let raw_compacted = build_compacted_history(CompactedHistoryInput {
            system_message: system_message.clone(),
            user_message_prefix: user_message_prefix.clone(),
            agents_md_reminder: agents_md_reminder.clone(),
            state_context: compaction_state_context,
            compaction_summary: generate_session_compact.clone(),
            system_reminder: system_reminder.clone(),
            summary_before_recent: use_short_prompt,
            transcript_hint: transcript_hint.clone(),
            summary_count,
        });
        let sanitize_result = sanitize_compacted_history(raw_compacted);
        let compacted_history = if sanitize_result.stripped_tool_call_ids.is_empty() {
            sanitize_result.items
        } else {
            tracing::warn!(
                session_id = %self.session_info.id,
                stripped_count = sanitize_result.stripped_tool_call_ids.len(),
                stripped_ids = ?sanitize_result.stripped_tool_call_ids,
                "compaction: stripped orphaned ToolResults from compacted history"
            );
            sanitize_result.items
        };
        let remaining_violations = validate_compacted_history(&compacted_history);
        let compacted_history = if remaining_violations.is_empty() {
            compacted_history
        } else {
            tracing::error!(
                session_id = %self.session_info.id,
                violation_count = remaining_violations.len(),
                violation_ids = ?remaining_violations,
                "compaction: sanitized history still has invalid ToolResults -- \
                 falling back to minimal compacted history (no recent_messages)"
            );
            build_compacted_history(CompactedHistoryInput {
                system_message,
                user_message_prefix,
                agents_md_reminder,
                state_context: &state_context.for_compaction(),
                compaction_summary: generate_session_compact.clone(),
                system_reminder,
                summary_before_recent: use_short_prompt,
                transcript_hint,
                summary_count,
            })
        };
        let post_compaction_ms = apply_start.elapsed().as_millis() as u64;
        let prompt_index_at_compaction = self.chat_state_handle.get_prompt_index().await;
        let original_user_info = self
            .chat_state_handle
            .get_conversation_item_at(1)
            .await
            .and_then(|item| match item {
                ConversationItem::User(parts) => {
                    parts.content.into_iter().next().and_then(|p| match p {
                        xai_grok_sampling_types::ContentPart::Text { text } => {
                            Some(text.as_ref().to_owned())
                        }
                        _ => None,
                    })
                }
                _ => None,
            });
        if cancel.is_cancelled() {
            return self.emit_compact_cancelled(auto_trigger).await;
        }
        let segments_queued =
            u32::from(self.persist_compaction_segment(&segment_messages, &compact_output.content));
        self.chat_state_handle
            .record_compaction_at(prompt_index_at_compaction);
        // LOCAL(token-economy P1): keep the anchor in the checkpoint so a
        // rewind to this checkpoint does not lose it.
        let checkpoint_history = relay_anchor.as_ref().map(|anchor| {
            let mut history = compacted_history.clone();
            xai_chat_state::compaction_relay::ensure_relay_anchor(&mut history, anchor);
            history
        });
        self.persist_compaction_checkpoint(
            checkpoint_history
                .as_deref()
                .unwrap_or(compacted_history.as_slice()),
            prompt_index_at_compaction,
            auto_continue,
            original_user_info,
        );
        let mut compacted_history = if prefix_len == 0 {
            compacted_history
        } else {
            self.resolve_forked_compacted_history(
                compacted_history,
                prefix_len,
                tokens_before,
                context_window,
            )
            .await
        };
        if let Some(anchor) = &relay_anchor {
            xai_chat_state::compaction_relay::ensure_relay_anchor(&mut compacted_history, anchor);
        }
        self.replace_read_ledger_after_compaction(restored_ledger_entries);
        self.chat_state_handle
            .replace_conversation_for_compaction(compacted_history);
        self.reseed_active_goal_after_compaction().await;
        let new_len = self.chat_state_handle.get_conversation_len().await;
        if self.startup_hints.inherited_prefix_len.is_some() {
            let post_replace_tokens = self.chat_state_handle.get_total_tokens().await;
            if xai_token_estimation::exceeds_threshold(
                post_replace_tokens,
                context_window,
                self.compaction.threshold_percent.get(),
            ) {
                self.compaction
                    .auto_compact_suppressed
                    .store(SUPPRESS_STICKY, std::sync::atomic::Ordering::Relaxed);
                tracing::warn!(
                    session_id = %self.session_info.id.0,
                    post_replace_tokens,
                    context_window,
                    "compaction: released history still over threshold; suppressing AUTO to avoid a re-loop"
                );
            } else {
                self.compaction
                    .auto_compact_suppressed
                    .store(SUPPRESS_NONE, std::sync::atomic::Ordering::Relaxed);
            }
        } else {
            self.compaction
                .auto_compact_suppressed
                .store(SUPPRESS_NONE, std::sync::atomic::Ordering::Relaxed);
        }
        self.last_idle_flush_conversation_len
            .store(new_len, std::sync::atomic::Ordering::Relaxed);
        self.memory
            .context_injected
            .store(false, std::sync::atomic::Ordering::Relaxed);
        if self.memory.is_enabled() {
            tracing::info!(target: xai_grok_telemetry::memory_log::TARGET, "MEMORY_COMPACT: post-compaction reset, next turn re-checks injection (search only if no block persisted)");
        }
        let _ = self
            .notifications
            .persistence_tx
            .send(PersistenceMsg::PlanState(
                crate::tools::todo::TodoState::default(),
            ));
        self.agent
            .borrow()
            .tool_bridge()
            .on_agents_md_compaction()
            .await;
        self.agent
            .borrow()
            .tool_bridge()
            .on_skill_discovery_compaction()
            .await;
        self.rearm_failed_server_announcements().await;
        if self
            .tool_bridge_handle()
            .toolset()
            .tool_name_for_kind(xai_grok_tools::types::tool::ToolKind::UseTool)
            .is_some()
            && let Some(hint) = self.rendered_mcp_hint().await
        {
            self.push_system_reminder_with_tag(&hint, self.reminder_wrapper_tag());
        }
        self.plan_mode.lock().reset_after_compaction();
        self.persist_plan_mode_state();
        // LOCAL: PostCompact hooks fire once here; they may answer with
        // hookSpecificOutput.additionalContext, collected and re-injected as one
        // system item right after the reset (rpiv-todo-style extension state
        // restore). Observe-style: broken hooks degrade to no-op, stop decisions
        // are ignored (PostCompact never blocks).
        let post_compact_context = self
            .dispatch_post_compact_collect_context(compact_source)
            .await;
        if !post_compact_context.is_empty() {
            let joined = post_compact_context.join("\n\n");
            let reminder = xai_grok_tools::reminders::wrap_reminder(&format!(
                "Post-compaction context restored by hooks:\n\n{joined}"
            ));
            self.chat_state_handle
                .push_user_message_and_ack(xai_grok_sampling_types::ConversationItem::system(
                    reminder,
                ))
                .await;
        }
        let tokens_after = self.chat_state_handle.get_estimated_total_tokens().await;
        self.compaction.last_compact_post_tokens.set(tokens_after);
        {
            let span = tracing::Span::current();
            span.record("compaction_tokens_after", tokens_after as i64);
            span.record(
                "compaction_summary_chars",
                generate_session_compact.chars().count() as i64,
            );
            span.record(
                "compaction_summary_budget_tokens",
                summary_budget_tokens as i64,
            );
            span.record("compaction_summary_raw_chars", summary_raw_chars as i64);
            span.record("compaction_summary_capped", summary_capped);
            span.record("compaction_handoff_written", handoff_path.is_some());
            span.record("compaction_attempts", telemetry.attempts as i64);
            span.record(
                "compaction_degenerate_rejections",
                telemetry.degenerate_rejections as i64,
            );
            span.record(
                "compaction_input_overflow_rejections",
                input_overflow_rejections as i64,
            );
            span.record(
                "compaction_deterministic_rejections",
                telemetry.deterministic_rejections as i64,
            );
            span.record(
                "compaction_transient_rejections",
                telemetry.transient_rejections as i64,
            );
            let stop_reason = compact_output.stop_reason.as_deref().unwrap_or("stop");
            span.record("compaction_stop_reason", stop_reason);
            let outcome = if compact_output.truncated {
                CompactionOutcome::Truncated
            } else {
                CompactionOutcome::Success
            };
            span.record("compaction_outcome", outcome.as_ref());
            span.record("compaction_delta_count", compact_output.delta_count as i64);
            if let Some(ms) = compact_output.ttft_ms {
                span.record("compaction_ttft_ms", ms as i64);
            }
            if let Some(ms) = compact_output.stream_ms {
                span.record("compaction_stream_ms", ms as i64);
            }
            if let Some(ms) = compact_output.itl_max_ms {
                span.record("compaction_itl_max_ms", ms as i64);
            }
        }
        xai_grok_telemetry::unified_log::info(
            "shell.compaction.completed",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({
                "turn_id": self.current_turn_number.get(),
                "trigger": trigger_str,
                "tokens_before": tokens_before,
                "tokens_after": tokens_after,
                "freed_tokens": tokens_before.saturating_sub(tokens_after),
                "model_id": &model_id,
                "summary_chars": generate_session_compact.chars().count(),
                "summary_budget_tokens": summary_budget_tokens,
                "summary_raw_chars": summary_raw_chars,
                "summary_capped": summary_capped,
                "prompt_tokens": compact_output.usage.as_ref().map(|u| u.prompt_tokens),
                "cached_prompt_tokens": compact_output.usage.as_ref().map(|u| u.cached_prompt_tokens),
                "cache_creation_prompt_tokens": compact_output
                    .usage
                    .as_ref()
                    .map(|u| u.cache_creation_prompt_tokens),
                "handoff_path": handoff_path.as_ref().map(|path| path.display().to_string()),
                "two_pass_used": two_pass_used,
                "segments_queued": segments_queued,
                "degenerate_retries": telemetry.degenerate_rejections,
                "input_overflow_retries": input_overflow_rejections,
                "truncated": compact_output.truncated,
            })),
        );
        compaction.complete(
            xai_grok_telemetry::events::CompactionCompleteStats {
                tokens_after,
                two_pass_used,
                segments_queued,
                degenerate_retries: telemetry.degenerate_rejections,
                input_overflow_retries: input_overflow_rejections,
            },
            xai_grok_telemetry::events::CompactionTiming {
                model_wait_ms: compact_output.model_wait_ms(),
                pre_compaction_ms: Some(pre_compaction_ms),
                post_compaction_ms: Some(post_compaction_ms),
            },
        );
        Ok(())
    }
    pub(crate) fn should_auto_compact(
        &self,
        total_tokens: u64,
        context_window: std::num::NonZeroU64,
    ) -> Option<AutoCompactTriggerInfo> {
        let cw = context_window.get();
        if xai_token_estimation::exceeds_threshold(
            total_tokens,
            cw,
            self.compaction.threshold_percent.get(),
        ) {
            let percentage = xai_token_estimation::usage_percentage_u8(total_tokens, cw);
            Some(AutoCompactTriggerInfo {
                tokens_used: total_tokens,
                context_window: cw,
                percentage,
                reason_override: None,
            })
        } else {
            None
        }
    }
    /// Returns true if the error response indicates tokens exceed the model's context window.
    /// Inspects only the model-metadata portion of the [`SamplingErrorInfo`] (the `context_window` field) against the tracked token estimate.
    /// Called from `handle_sampling_failure` with the `SamplingErrorInfo` the sampler hands back.
    pub(crate) async fn should_compact_on_error(
        &self,
        err: &xai_grok_sampler::SamplingErrorInfo,
    ) -> bool {
        if self.compaction.is_suppressed() {
            return false;
        }
        self.estimate_exceeds_error_context_window(err).await
    }
    /// The request's token estimate exceeds the failed response's reported context window.
    /// This probable-overflow signal is shared by compact-and-resubmit and the mid-salvage truncated-complete arm.
    /// The latter must see overflows even while compaction is suppressed.
    pub(crate) async fn estimate_exceeds_error_context_window(
        &self,
        err: &xai_grok_sampler::SamplingErrorInfo,
    ) -> bool {
        let Some(ref metadata) = err.model_metadata else {
            return false;
        };
        let Some(context_window) = metadata.context_window else {
            return false;
        };
        if context_window == 0 {
            return false;
        }
        let estimated_total = self.chat_state_handle.get_estimated_total_tokens().await;
        estimated_total > context_window
    }
    /// Pre-sampling compaction check.
    /// Uses `get_estimated_total_tokens()` (exact prior count plus a byte-estimate of items since last response) so tool results are accounted for.
    /// Returns `None` when `is_flushing`.
    pub(crate) async fn check_auto_compact_needed(&self) -> Option<AutoCompactTriggerInfo> {
        // LOCAL (idle auto-compact): an idle-triggered compact owns the job right
        // now; firing a second one inline would double-summarize the same context.
        // The idle task itself goes through [`Self::check_auto_compact_needed_inner`]
        // (it owns the flag, the guard must not reject its owner).
        if self
            .compaction
            .idle_compact_in_flight
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        self.check_auto_compact_needed_inner().await
    }

    /// Threshold/suppression check without the idle-compact ownership guard.
    pub(crate) async fn check_auto_compact_needed_inner(&self) -> Option<AutoCompactTriggerInfo> {
        if self
            .memory
            .is_flushing
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        let sampling_cfg = self.chat_state_handle.get_sampling_config().await;
        let context_window = sampling_cfg.as_ref().map(|c| c.context_window)?;
        let cw = context_window.get();
        let model = sampling_cfg
            .as_ref()
            .map(|c| c.model.clone())
            .unwrap_or_default();
        let estimated_total = self.chat_state_handle.get_estimated_total_tokens().await;
        self.signals_handle()
            .update_context_usage(estimated_total, cw);
        if self.compaction.is_suppressed() {
            return None;
        }
        if self
            .compaction
            .force_compact
            .compare_exchange(
                true,
                false,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            )
            .is_ok()
        {
            let percentage = xai_token_estimation::usage_percentage_u8(estimated_total, cw);
            tracing::info!(
                "Forced auto-compact trigger (debug): model={model}, \
                 {percentage}% full ({estimated_total}/{cw} tokens)",
            );
            return Some(AutoCompactTriggerInfo {
                tokens_used: estimated_total,
                context_window: cw,
                percentage,
                reason_override: None,
            });
        }
        if let Some(trigger_info) = self.should_auto_compact(estimated_total, context_window) {
            tracing::info!(
                "Pre-sampling auto-compact trigger: model={model}, \
                 {}% full ({}/{} tokens)",
                trigger_info.percentage,
                trigger_info.tokens_used,
                trigger_info.context_window,
            );
            return Some(trigger_info);
        }
        None
    }
    /// Returns `Some` when tool call outputs have pushed the estimated token count past the context window, so pre-emptive compaction is needed.
    pub(crate) async fn check_preflight_overflow(&self) -> Option<AutoCompactTriggerInfo> {
        // LOCAL (idle auto-compact): same double-compact guard as the pre-sampling check.
        if self
            .compaction
            .idle_compact_in_flight
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        if self.compaction.is_suppressed() {
            return None;
        }
        let estimated_total = self.chat_state_handle.get_estimated_total_tokens().await;
        let cfg = self.chat_state_handle.get_sampling_config().await?;
        let cw = cfg.context_window.get();
        if estimated_total <= cw {
            return None;
        }
        let overflow = estimated_total.saturating_sub(cw);
        let percentage = xai_token_estimation::usage_percentage_u8(estimated_total, cw);
        tracing::warn!(
            estimated_total,
            context_window = cw,
            overflow,
            model = %cfg.model,
            "CONTEXT_OVERFLOW_PREFLIGHT: estimated tokens exceed context window \
             after tool call outputs"
        );
        Some(AutoCompactTriggerInfo {
            tokens_used: estimated_total,
            context_window: cw,
            percentage,
            reason_override: None,
        })
    }
    /// On model change: clear sticky/other suppress and compact if the window shrank.
    /// Leaves credit/auth suppress (a switch can't fix those) and short-circuits.
    /// Auth compact failures abort the turn (same as pre-sampling/preflight).
    pub(crate) async fn maybe_compact_on_model_switch(self: &Arc<Self>) -> Result<(), acp::Error> {
        self.refresh_token_if_expired().await;
        let Some(prev) = self.compaction.previous_model.take() else {
            return Ok(());
        };
        let Some(cfg) = self.chat_state_handle.get_sampling_config().await else {
            return Ok(());
        };
        if cfg.model == prev.model_slug {
            return Ok(());
        }
        if self.is_account_state_suppressed() {
            return Ok(());
        }
        self.compaction
            .auto_compact_suppressed
            .store(SUPPRESS_NONE, std::sync::atomic::Ordering::Relaxed);
        if prev.context_window <= cfg.context_window.get() {
            return Ok(());
        }
        let total_tokens = self.chat_state_handle.get_estimated_total_tokens().await;
        let Some(trigger_info) = self.should_auto_compact(total_tokens, cfg.context_window) else {
            return Ok(());
        };
        tracing::info!(
            "Proactive model-switch compact: {} ({}) -> {} ({}), {}% full",
            prev.model_slug,
            prev.context_window,
            cfg.model,
            cfg.context_window.get(),
            trigger_info.percentage,
        );
        if let Err(e) = self.run_compact_only(trigger_info, false).await {
            tracing::error!(error = %e, "Model-switch compaction failed");
            if Self::is_auth_compact_error(&e) {
                return Err(self.surface_compact_auth_failure(e).await);
            }
        }
        Ok(())
    }
    /// Record the current model for model-switch detection on the next turn.
    pub(crate) async fn record_turn_model(&self) {
        if let Some(cfg) = self.chat_state_handle.get_sampling_config().await {
            self.compaction.previous_model.set(Some(
                crate::session::compaction_config::PreviousModelInfo {
                    model_slug: cfg.model.clone(),
                    context_window: cfg.context_window.get(),
                },
            ));
        }
    }
    /// Compact without auto-continue. The outer turn loop rebuilds and retries.
    /// Emits telemetry (`auto_compact_fired`) and UI notifications automatically.
    #[tracing::instrument(
        name = "session.compact",
        skip_all,
        fields(
            session_id = %self.session_info.id.0,
            trigger = "auto",
            mode = tracing::field::Empty,
            detail = tracing::field::Empty,
            pre_tokens = tracing::field::Empty,
            post_tokens = tracing::field::Empty,
            success = tracing::field::Empty,
            error = tracing::field::Empty,
        )
    )]
    pub(crate) async fn run_compact_only(
        self: &Arc<Self>,
        trigger_info: AutoCompactTriggerInfo,
        lossy_input: bool,
    ) -> Result<(), acp::Error> {
        use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
        let (_cancel, _cancel_scope) = self.compaction.cancel.enter();
        let _compaction_phase = self.turn_phases.begin_compaction();
        self.record_compaction_variant();
        let tokens_before = self.chat_state_handle.get_estimated_total_tokens().await;
        tracing::Span::current().record("pre_tokens", tokens_before as i64);
        xai_grok_telemetry::session_ctx::log_event(xai_grok_telemetry::events::AutoCompactFired {
            tokens_before: trigger_info.tokens_used,
            percentage: trigger_info.percentage,
        });
        self.signals_handle()
            .record_compaction(trigger_info.tokens_used);
        let reason = trigger_info
            .reason_override
            .map(|reason| reason.to_string())
            .unwrap_or_else(|| format!("Context window {}% full", trigger_info.percentage));
        self.send_xai_notification(XaiSessionUpdate::AutoCompactStarted {
            tokens_used: trigger_info.tokens_used,
            context_window: trigger_info.context_window,
            percentage: trigger_info.percentage,
            reason,
        })
        .await;
        self.maybe_pre_compaction_flush(
            trigger_info.tokens_used,
            trigger_info.context_window,
            "pre_compact_on_error",
        )
        .await;
        let compact_start = std::time::Instant::now();
        let result = self
            .run_compact_inner(
                None,
                xai_grok_telemetry::events::CompactionTrigger::Auto,
                lossy_input,
                None,
            )
            .await;
        let elapsed_ms = compact_start.elapsed().as_millis() as i64;
        match result {
            Ok(()) => {
                let tokens_after = self.chat_state_handle.get_estimated_total_tokens().await;
                let span = tracing::Span::current();
                span.record("post_tokens", tokens_after as i64);
                span.record("success", true);
                self.send_xai_notification(XaiSessionUpdate::AutoCompactCompleted {
                    tokens_before: Some(trigger_info.tokens_used),
                    tokens_after,
                    elapsed_ms: Some(elapsed_ms),
                    summary_preview: None,
                })
                .await;
                self.emit_status_snapshot_detached();
                Ok(())
            }
            Err(e) => {
                let span = tracing::Span::current();
                span.record("success", false);
                span.record("error", e.to_string().as_str());
                let cancelled = self.compaction.cancel.is_cancelled()
                    || matches!(
                        crate::session::helpers::session_compact::compact_error_kind(&e),
                        Some(crate::session::helpers::session_compact::CompactErrorKind::Cancelled)
                    )
                    || e.data.as_ref().and_then(|d| d.as_str()).is_some_and(|s| {
                        s.contains(crate::session::helpers::session_compact::COMPACT_CANCELLED_MSG)
                    });
                if !cancelled && !self.compaction.is_suppressed() {
                    self.send_xai_notification(XaiSessionUpdate::AutoCompactFailed {
                        error: Self::failure_with_retry_guidance(
                            &crate::sampling::error::acp_error_message(&e),
                        ),
                    })
                    .await;
                }
                Err(e)
            }
        }
    }
    /// `created_at` is taken from the caller-supplied `started_at` (captured before the retry loop) rather than `Utc::now()` here.
    /// Transient retries then don't skew the timestamp away from when the call actually started.
    /// Best-effort: send-failures are logged at `warn` and never shown to the user, because the artifact is purely for offline analysis.
    #[allow(clippy::too_many_arguments)]
    fn persist_compaction_request_artifact(
        &self,
        chat_history: Vec<ConversationItem>,
        tools: Vec<xai_grok_sampling_types::ToolSpec>,
        use_short_prompt: bool,
        model: &str,
        trigger: xai_grok_telemetry::events::CompactionTrigger,
        summary: Option<&str>,
        error: Option<&acp::Error>,
        attempts: u32,
        attempt_details: Vec<CompactionAttempt>,
        started_at: String,
    ) {
        use crate::extensions::notification::CompactionRequestFile;
        let request_id = uuid::Uuid::new_v4().to_string();
        let trigger_str = match trigger {
            xai_grok_telemetry::events::CompactionTrigger::Manual => "manual",
            xai_grok_telemetry::events::CompactionTrigger::Auto => "auto",
        };
        let prompt_variant = if use_short_prompt {
            "short"
        } else {
            "detailed"
        };
        let error_str = error.map(|e| {
            e.data
                .as_ref()
                .and_then(|d| d.as_str())
                .unwrap_or("<no error data>")
                .to_owned()
        });
        let artifact = CompactionRequestFile {
            schema_version: 2,
            request_id,
            created_at: started_at,
            trigger: trigger_str.to_owned(),
            prompt_variant: prompt_variant.to_owned(),
            model: model.to_owned(),
            chat_history,
            tools,
            summary: summary.map(str::to_owned),
            error: error_str,
            attempts,
            attempt_details,
        };
        if self
            .notifications
            .persistence_tx
            .send(PersistenceMsg::CompactionRequest(artifact))
            .is_err()
        {
            tracing::warn!(
                session_id = %self.session_info.id.0,
                "Failed to send compaction request artifact to persistence channel"
            );
        }
    }
    /// Persist a compaction checkpoint.
    /// Writes the compacted history to a separate file and records a `CompactionCheckpoint` marker in `updates.jsonl`.
    /// `auto_continue` should be `Some` when this compaction was triggered by auto-compact and an auto-continue prompt will follow.
    fn persist_compaction_checkpoint(
        &self,
        compacted_history: &[ConversationItem],
        prompt_index_at_compaction: usize,
        auto_continue: Option<crate::extensions::notification::AutoContinueInfo>,
        original_user_info: Option<String>,
    ) {
        use crate::extensions::notification::{
            CompactionCheckpointFile, CompactionCheckpointInfo, SessionUpdate as XaiSessionUpdate,
        };
        let checkpoint_id = uuid::Uuid::new_v4().to_string();
        let checkpoint_file = format!("compaction_checkpoints/{checkpoint_id}.json");
        let created_at = chrono::Utc::now().to_rfc3339();
        let file_data = CompactionCheckpointFile {
            checkpoint_id: checkpoint_id.clone(),
            prompt_index_at_compaction,
            compacted_history: compacted_history.to_vec(),
            schema_version: 1,
            created_at: created_at.clone(),
            original_user_info,
            reread_file_paths: vec![],
        };
        if self
            .notifications
            .persistence_tx
            .send(PersistenceMsg::CompactionCheckpoint(file_data))
            .is_err()
        {
            tracing::warn!("Failed to send compaction checkpoint file to persistence channel");
        }
        let info = CompactionCheckpointInfo {
            checkpoint_id,
            prompt_index_at_compaction,
            checkpoint_file,
            auto_continue,
            schema_version: 1,
            created_at,
        };
        self.persist_xai_update_only(XaiSessionUpdate::CompactionCheckpoint(Box::new(info)));
        tracing::info!(
            prompt_index_at_compaction,
            "Persisted compaction checkpoint"
        );
    }
}
#[cfg(test)]
#[path = "compaction_inline_auto_compact_flow_tests.rs"]
mod inline_auto_compact_flow_tests;
