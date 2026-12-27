use super::{
    CompactInputStage, SUMMARY_BUDGET_RESERVE_TOKENS, fitted_input_budget, lossy_input_budget,
    single_pass_full_history_fits, start_verbatim_compact_turns, window_squeeze_shrink_needed,
};
use xai_chat_state::estimate_conversation_tokens;
use xai_grok_sampling_types::ConversationItem;

#[test]
fn fitted_input_budget_subtracts_reserve_and_tools() {
    assert_eq!(
        fitted_input_budget(100_000, 10_000),
        100_000 - SUMMARY_BUDGET_RESERVE_TOKENS - 10_000
    );
}

#[test]
fn unknown_context_window_falls_back_to_262144() {
    assert_eq!(
        lossy_input_budget(0, 0),
        262_144_u64.saturating_mul(7) / 10
    );
    assert_eq!(
        fitted_input_budget(0, 10_000),
        262_144 - SUMMARY_BUDGET_RESERVE_TOKENS - 10_000
    );
}

#[test]
fn window_squeeze_shrink_only_applies_under_window_pressure() {
    assert!(!window_squeeze_shrink_needed(50_000, 128_000, 5_000));
    assert!(window_squeeze_shrink_needed(100_000, 128_000, 5_000));
    assert!(window_squeeze_shrink_needed(240_000, 0, 5_000));
}

#[test]
fn single_pass_preferred_when_full_history_plus_reserve_fits() {
    // 400k window with a ~290k measured context leaves enough room for the
    // prompt/output reserve, so the cached full-history single pass wins.
    assert!(single_pass_full_history_fits(290_000, 400_000));
    assert!(single_pass_full_history_fits(
        400_000 - SUMMARY_BUDGET_RESERVE_TOKENS,
        400_000
    ));
    // One token over the reserve boundary falls back to two-pass.
    assert!(!single_pass_full_history_fits(
        400_000 - SUMMARY_BUDGET_RESERVE_TOKENS + 1,
        400_000
    ));
    // Unknown windows resolve to the 262k conservative fallback.
    assert!(single_pass_full_history_fits(200_000, 0));
    assert!(!single_pass_full_history_fits(240_000, 0));
}

#[test]
fn start_verbatim_stays_verbatim_when_estimate_fits() {
    let turns = vec![
        ConversationItem::system("sys"),
        ConversationItem::user("hello"),
        ConversationItem::assistant("hi"),
    ];
    let (out, stage) = start_verbatim_compact_turns(turns.clone(), 0, 500_000);
    assert_eq!(stage, CompactInputStage::Verbatim);
    assert_eq!(out.len(), turns.len());
    assert_eq!(
        estimate_conversation_tokens(&out),
        estimate_conversation_tokens(&turns)
    );
}

#[test]
fn start_verbatim_fits_when_estimate_exceeds_budget() {
    let turns = vec![
        ConversationItem::system("sys"),
        ConversationItem::user("x".repeat(200_000)),
    ];
    let window = 50_000;
    let budget = fitted_input_budget(window, 0);
    let (out, stage) = start_verbatim_compact_turns(turns, 0, window);
    assert_eq!(stage, CompactInputStage::VerbatimFitted);
    assert!(estimate_conversation_tokens(&out) <= budget);
}
