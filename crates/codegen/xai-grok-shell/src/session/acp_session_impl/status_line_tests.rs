use super::{
    build_context_window, emit_loop, live_turn, scoped_usage, split_normalized_remote,
    strip_trailing_separator,
};
use crate::extensions::notification::PromptUsageModel;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedReceiver;
use xai_acp_lib::AcpClientMessage;
use xai_grok_workspace::session::git::normalize_repo_url;

/// Two completed calls on `m-a`, one on `m-b`, plus one terminal failure on `m-b`.
fn two_model_ledger() -> xai_chat_state::UsageLedger {
    let call = |prompt: u32, completion: u32| xai_grok_sampling_types::TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        reasoning_tokens: 0,
        cached_prompt_tokens: 0,
        cache_creation_prompt_tokens: 0,
    };
    let mut ledger = xai_chat_state::UsageLedger::default();
    ledger.record_main_loop_call("m-a", &call(1_000, 100), None, Some(70));
    ledger.record_main_loop_call("m-a", &call(2_000, 200), None, Some(50));
    ledger.record_main_loop_call("m-b", &call(4_000, 400), None, Some(30));
    ledger.record_main_loop_failure("m-b");
    ledger
}

#[test]
fn status_usage_scopes_to_the_current_model() {
    let usage = scoped_usage(two_model_ledger(), Some("m-b"));
    assert_eq!(usage.totals.model_calls, 1);
    assert_eq!(usage.totals.failed_model_calls, 1);
    assert_eq!(usage.totals.input_tokens, 4_000);
    assert_eq!(usage.totals.output_tokens, 400);
    assert_eq!(usage.totals.cost_usd_ticks, Some(30));
    // The other model's spend must not leak into the row
    assert_ne!(
        usage.totals.input_tokens,
        usage.model_usage["m-a"].input_tokens
    );
}

#[test]
fn status_usage_model_known_only_through_failures_reads_zeroed_calls() {
    // A session whose only model call failed: the scoped totals have
    // model_calls = 0, which the downstream session-usage filter hides — the
    // failure itself surfaces through `api_calls`. Nothing completed anywhere,
    // so the shadow-key guard has nothing else to fall back to and the scoped
    // (zeroed) entry still stands.
    let mut ledger = xai_chat_state::UsageLedger::default();
    ledger.record_main_loop_failure("m-b");
    let usage = scoped_usage(ledger, Some("m-b"));
    assert_eq!(usage.totals.model_calls, 0);
    assert_eq!(usage.totals.failed_model_calls, 1);
}

#[test]
fn status_usage_shadow_key_does_not_freeze_the_row() {
    // On-site ledger shape after a 429/400: successes carry the provider-echoed
    // id (`glm-5-3-flash`) while the terminal failure opened a second, call-less
    // key under the config-side spelling (`glm-5.3-flash`). Scoping to that
    // shadow froze the row on `✓ 0 ✗ 2` with every token segment hidden, so the
    // lookup must fall through to the session totals instead.
    let call = |prompt: u32, completion: u32| xai_grok_sampling_types::TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        reasoning_tokens: 0,
        cached_prompt_tokens: 0,
        cache_creation_prompt_tokens: 0,
    };
    let mut ledger = xai_chat_state::UsageLedger::default();
    ledger.record_main_loop_call("glm-5-3-flash", &call(1_000, 100), None, Some(70));
    ledger.record_main_loop_failure("glm-5.3-flash");
    ledger.record_main_loop_failure("glm-5.3-flash");

    let usage = scoped_usage(ledger, Some("glm-5.3-flash"));
    assert_eq!(usage.totals.model_calls, 1);
    assert_eq!(usage.totals.failed_model_calls, 2);
    assert_eq!(usage.totals.input_tokens, 1_000);
    assert_eq!(usage.totals.output_tokens, 100);
}

#[test]
fn status_usage_prefers_the_qualified_echo_over_a_shadow_config_key() {
    // Both spellings of one gateway-qualified echo present: the exact config key
    // is a call-less shadow, the qualified key holds the calls. The guard must
    // skip the shadow and still pick the qualified entry, not the session totals
    // (another model's spend is in the ledger to catch that shortcut), while the
    // shadow's ✗ rides along — it is this model's endpoint health.
    let call = |prompt: u32, completion: u32| xai_grok_sampling_types::TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        reasoning_tokens: 0,
        cached_prompt_tokens: 0,
        cache_creation_prompt_tokens: 0,
    };
    let mut ledger = xai_chat_state::UsageLedger::default();
    ledger.record_main_loop_call("m-other", &call(25_000, 2_500), None, None);
    ledger.record_main_loop_call("vendor/glm-5.3-flash", &call(4_000, 400), None, None);
    ledger.record_main_loop_failure("glm-5.3-flash");
    let usage = scoped_usage(ledger, Some("glm-5.3-flash"));
    assert_eq!(usage.totals.model_calls, 1);
    assert_eq!(usage.totals.input_tokens, 4_000);
    assert_eq!(usage.totals.failed_model_calls, 1);
}

#[test]
fn status_usage_without_a_model_keeps_cross_model_totals() {
    let ledger = two_model_ledger();
    let expected = ledger.totals.clone();
    let usage = scoped_usage(ledger, None);
    assert_eq!(usage.totals, PromptUsageModel::from(&expected));
    assert_eq!(usage.totals.cost_usd_ticks, Some(150));
}

#[test]
fn status_usage_unknown_current_model_keeps_cross_model_totals() {
    // The ledger keys are the provider-echoed model ids; a current model that
    // matches none of them (renamed catalog entry, first switch before any
    // call) must not zero the row — it falls back to the cross-model totals.
    let ledger = two_model_ledger();
    let expected = ledger.totals.clone();
    let usage = scoped_usage(ledger, Some("never-called-model"));
    assert_eq!(usage.totals, PromptUsageModel::from(&expected));
}

#[test]
fn status_usage_matches_gateway_qualified_echo_by_suffix() {
    // A gateway echoes `vendor/model` for a request sent as `model`; the
    // status line scopes by the wire name, so the lookup tries the qualified
    // key as a `/{wire-name}` suffix.
    let mut ledger = xai_chat_state::UsageLedger::default();
    ledger.record_main_loop_call(
        "deepseek/deepseek-v4.1-flash",
        &{
            let call = |prompt: u32, completion: u32| xai_grok_sampling_types::TokenUsage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                total_tokens: prompt + completion,
                reasoning_tokens: 0,
                cached_prompt_tokens: 0,
                cache_creation_prompt_tokens: 0,
            };
            call(4_000, 400)
        },
        None,
        Some(30),
    );
    let usage = scoped_usage(ledger, Some("deepseek-v4.1-flash"));
    assert_eq!(usage.totals.model_calls, 1);
    assert_eq!(usage.totals.input_tokens, 4_000);
}

#[test]
fn session_usage_splits_fresh_input_from_the_cache_buckets() {
    let totals = PromptUsageModel {
        input_tokens: 30_000,
        output_tokens: 900,
        cached_read_tokens: 8_000,
        cache_creation_tokens: 5_000,
        model_calls: 1,
        ..Default::default()
    };
    let window = build_context_window(100_000, Some(42_000), Some(&totals), 80);

    // The wire's 30k `input_tokens` already contains both cache buckets, so 17k is what was fresh and the three fields must not overlap
    let usage = window.session_usage.unwrap();
    assert_eq!(usage.input_tokens, 17_000);
    assert_eq!(usage.cache_creation_input_tokens, 5_000);
    assert_eq!(usage.cache_read_input_tokens, 8_000);
    // The billed total keeps the cache buckets the fresh count sheds.
    assert_eq!(window.session_input_tokens, Some(30_000));
}

#[test]
fn a_turn_is_on_the_wire_only_while_one_is_running() {
    let started = 1_730_000_000_000;

    assert_eq!(
        live_turn(Some(started), Some("prompt-1")),
        Some(xai_grok_status_line::StatusLineTurn {
            started_at_ms: started
        })
    );
    assert_eq!(
        live_turn(Some(started), None),
        None,
        "chat state keeps the stamp after the turn ends, and the prompt id does not"
    );
    assert_eq!(live_turn(None, Some("prompt-1")), None);
}

#[test]
fn percentages_are_whole_numbers_inside_zero_to_one_hundred() {
    let window = build_context_window(300_000, Some(100_000), None, 80);
    assert_eq!(window.used_percentage, Some(33));
    assert_eq!(window.remaining_percentage, Some(67));

    let over = build_context_window(1_000, Some(4_000), None, 80);
    assert_eq!(over.used_percentage, Some(100));
    assert_eq!(over.remaining_percentage, Some(0));
}

#[test]
fn session_usage_is_null_until_a_call_bills() {
    let window = build_context_window(100_000, Some(0), Some(&PromptUsageModel::default()), 80);
    assert!(window.session_usage.is_none());
}

#[test]
fn strips_the_trailing_separator_git_adds() {
    assert_eq!(
        strip_trailing_separator(Path::new("/repo/wt/")),
        PathBuf::from("/repo/wt")
    );
    assert_eq!(strip_trailing_separator(Path::new("/")), PathBuf::from("/"));
}

#[test]
fn only_origin_names_the_repo() {
    use super::remote_url;

    let dir = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    repo.remote("upstream", "https://example.com/parent/widget.git")
        .unwrap();
    assert_eq!(remote_url(&repo), None);

    repo.remote("origin", "https://example.com/fork/widget.git")
        .unwrap();
    assert_eq!(
        remote_url(&repo).as_deref(),
        Some("https://example.com/fork/widget.git")
    );
}

#[test]
fn splits_remote_into_host_owner_name() {
    let repo = split_normalized_remote("example.com/acme/widget").unwrap();
    assert_eq!(repo.host, "example.com");
    assert_eq!(repo.owner.as_deref(), Some("acme"));
    assert_eq!(repo.name, "widget");

    let nested = split_normalized_remote("example.com/group/sub/proj").unwrap();
    assert_eq!(nested.owner.as_deref(), Some("sub"));
    assert_eq!(nested.name, "proj");

    let ownerless = split_normalized_remote("example.com/widget").unwrap();
    assert_eq!(ownerless.name, "widget");
    assert_eq!(ownerless.owner, None);

    let tokenized = "https://user:token@example.com/acme/widget.git";
    let clean = split_normalized_remote(&normalize_repo_url(tokenized).unwrap()).unwrap();
    assert_eq!(clean.host, "example.com");
    assert_eq!(clean.name, "widget");
}

#[tokio::test(start_paused = true)]
async fn burst_during_a_build_is_answered_by_one_more_build() {
    let wake = Arc::new(Notify::new());
    let builds = Rc::new(Cell::new(0usize));

    let parked = tokio::time::timeout(
        Duration::from_secs(10),
        emit_loop(wake.clone(), || {
            let builds = builds.clone();
            let wake = wake.clone();
            Some(async move {
                builds.set(builds.get() + 1);
                if builds.get() == 1 {
                    for _ in 0..5 {
                        wake.notify_one();
                    }
                }
                tokio::task::yield_now().await;
            })
        }),
    )
    .await;

    assert!(parked.is_err(), "the loop ran out of wakes and parked");
    assert_eq!(builds.get(), 2, "one build answers the burst, not five");
}

#[tokio::test(start_paused = true)]
async fn nothing_left_to_build_ends_the_loop() {
    tokio::time::timeout(
        Duration::from_secs(10),
        emit_loop(Arc::new(Notify::new()), || None::<std::future::Ready<()>>),
    )
    .await
    .expect("a loop with nothing to build must return");
}

#[tokio::test]
async fn client_that_cannot_draw_the_row_never_builds_one() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (subagent, mut dropped) = emitter_fixture(Client::Subagent).await;
            let refusing = super::run_status_emitter(Arc::downgrade(&subagent));
            let refused = tokio::time::timeout(Duration::from_secs(10), refusing).await;
            assert!(refused.is_ok(), "a subagent's emitter parked on the wake");
            assert!(dropped.try_recv().is_err(), "a subagent built a row");

            let (session, mut painted) = emitter_fixture(Client::WithoutTheRow).await;
            let emitter =
                tokio::task::spawn_local(super::run_status_emitter(Arc::downgrade(&session)));
            session.emit_status_snapshot_detached();
            // Lets the emitter consume the wake while the row is still off.
            tokio::task::yield_now().await;

            session.status_line_enabled.store(true, Ordering::Relaxed);
            session.emit_status_snapshot_detached();
            let seeded = tokio::time::timeout(Duration::from_secs(10), painted.recv()).await;
            assert!(matches!(seeded, Ok(Some(_))), "a later attach must build");

            // Ends the loop, so a build started by the earlier wake has landed before the receiver below is drained
            drop(session);
            tokio::time::timeout(Duration::from_secs(10), emitter)
                .await
                .expect("the emitter returns once the session is gone")
                .expect("the emitter task panicked");
            assert!(
                painted.try_recv().is_err(),
                "the wake before x.ai/statusLine built a payload as well"
            );
        })
        .await;
}

#[tokio::test]
async fn the_notification_payload_serializes_without_a_trigger_key() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (session, _rx) = emitter_fixture(Client::WithoutTheRow).await;
            let ctx = session.build_status_context().await;
            let payload = serde_json::to_value(&ctx).expect("the payload serializes");
            assert!(
                payload.get("trigger").is_none(),
                "the notification describes the session, not a run: `trigger` \
                 belongs on a command row's stdin alone"
            );
        })
        .await;
}

#[tokio::test]
async fn a_dropped_session_ends_its_parked_emitter() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (session, _painted) = emitter_fixture(Client::WithoutTheRow).await;
            let emitter =
                tokio::task::spawn_local(super::run_status_emitter(Arc::downgrade(&session)));
            // Parks the emitter on the wake: without the yield it has not reached one, and the test would pass on the loop's first pass
            tokio::task::yield_now().await;
            assert!(
                !emitter.is_finished(),
                "the emitter left before the session"
            );

            drop(session);
            tokio::time::timeout(Duration::from_secs(10), emitter)
                .await
                .expect("a parked emitter outlived the session that owns it")
                .expect("the emitter task panicked");
        })
        .await;
}

enum Client {
    Subagent,
    WithoutTheRow,
}

async fn emitter_fixture(
    client: Client,
) -> (
    Arc<super::SessionActor>,
    UnboundedReceiver<AcpClientMessage>,
) {
    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut actor =
        super::super::support::create_test_actor(50_000, 100_000, 85, gateway_tx, persistence_tx)
            .await;
    // A subagent advertises the row and still must not build one.
    let (is_subagent, wants_a_row) = match client {
        Client::Subagent => (true, true),
        Client::WithoutTheRow => (false, false),
    };
    actor.startup_hints.is_subagent = is_subagent;
    actor
        .status_line_enabled
        .store(wants_a_row, Ordering::Relaxed);
    (Arc::new(actor), gateway_rx)
}
