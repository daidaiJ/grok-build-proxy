use agent_client_protocol as acp;
use xai_grok_tools::implementations::grok_build::scheduler::interval::{
    parse_schedule, schedule_to_human,
};
use xai_grok_tools::implementations::grok_build::{
    SCHEDULER_CREATE_TOOL_NAME, loop_schedule_instruction, loop_usage_message,
};

use crate::slash::command::{
    CommandExecCtx, CommandResult, ScheduledTaskPreview, SlashCommand, slash_meta,
};

/// `LoopCommand::required_tools()` returns this; a module-level constant lets the trait method return a `'static` slice.
/// The name comes from `xai-grok-tools`, so a tool rename shows up here as a compile error.
const LOOP_REQUIRED_TOOLS: &[&str] = &[SCHEDULER_CREATE_TOOL_NAME];

pub struct LoopCommand;

/// Split `/loop` args into an optional leading schedule (only for seeding the provisional preview)
/// and the prompt. Recognizes the tool's interval and wall-clock forms; without a recognizable
/// prefix the model derives the schedule and there is no host-side default.
fn parse_loop_args(args: &str) -> (Option<&str>, &str) {
    let trimmed = args.trim();
    match split_schedule_prefix(trimmed) {
        Some((schedule, prompt)) => (Some(schedule), prompt),
        None => (None, trimmed),
    }
}

/// Longest schedule prefix (up to five tokens) that parses and leaves prompt text.
fn split_schedule_prefix(input: &str) -> Option<(&str, &str)> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, ch) in input.char_indices() {
        if ch.is_whitespace() {
            if let Some(start) = start.take() {
                tokens.push((start, index));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(start) = start {
        tokens.push((start, input.len()));
    }
    for count in (1..=tokens.len().min(5)).rev() {
        let end = tokens[count - 1].1;
        let schedule = &input[..end];
        let prompt = input[end..].trim_start();
        if prompt.is_empty() {
            continue;
        }
        if parse_schedule(schedule).is_ok() {
            return Some((schedule, prompt));
        }
    }
    None
}

impl SlashCommand for LoopCommand {
    slash_meta! {
        name: "loop",
        description: "Run a prompt on a recurring schedule",
        usage: "/loop [schedule] <prompt>",
        takes_args: true,
        args_required: true,
        arg_placeholder: "[schedule] <prompt>",
        required_tools: LOOP_REQUIRED_TOOLS,
    }

    fn run(&self, _ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        if args.trim().is_empty() {
            return CommandResult::Message(loop_usage_message().to_string());
        }

        let (schedule_token, prompt) = parse_loop_args(args);

        // Show a concrete schedule only for an unambiguous leading token; otherwise show a neutral placeholder
        // The authoritative schedule arrives when the model calls scheduler_create, whose ScheduledTaskCreated replaces this provisional entry
        let human_schedule = schedule_token
            .and_then(|token| parse_schedule(token).ok())
            .map(schedule_to_human)
            .unwrap_or_else(|| "scheduling…".to_string());

        CommandResult::InjectSkill {
            display_text: format!("/loop {args}"),
            prompt_blocks: vec![acp::ContentBlock::Text(acp::TextContent::new(
                loop_schedule_instruction(args),
            ))],
            display_as_skill: false,
            scheduled_task_preview: Some(ScheduledTaskPreview {
                prompt: prompt.to_string(),
                human_schedule,
                next_fire_at: None,
                tag: "loop".into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::model_state::ModelState;
    use crate::app::bundle::BundleState;
    use crate::slash::command::CommandExecCtx;

    #[test]
    fn parse_with_explicit_interval() {
        let (interval, prompt) = parse_loop_args("5m check deploy status");
        assert_eq!(interval, Some("5m"));
        assert_eq!(prompt, "check deploy status");
    }

    #[test]
    fn parse_without_leading_interval_yields_none() {
        let (interval, prompt) = parse_loop_args("check deploy status");
        assert_eq!(interval, None);
        assert_eq!(prompt, "check deploy status");
    }

    #[test]
    fn parse_hours() {
        let (interval, prompt) = parse_loop_args("2h run tests");
        assert_eq!(interval, Some("2h"));
        assert_eq!(prompt, "run tests");
    }

    #[test]
    fn parse_days() {
        let (interval, prompt) = parse_loop_args("1d daily report");
        assert_eq!(interval, Some("1d"));
        assert_eq!(prompt, "daily report");
    }

    #[test]
    fn parse_seconds() {
        let (interval, prompt) = parse_loop_args("60s ping health");
        assert_eq!(interval, Some("60s"));
        assert_eq!(prompt, "ping health");
    }

    #[test]
    fn parse_interval_token_without_prompt_yields_none() {
        // A bare interval token with no prompt text is treated as the prompt; there is no interval to extract for the preview
        let (interval, prompt) = parse_loop_args("5m");
        assert_eq!(interval, None);
        assert_eq!(prompt, "5m");
    }

    #[test]
    fn parse_non_interval_first_token_yields_none() {
        let (interval, prompt) = parse_loop_args("check 5m deploy");
        assert_eq!(interval, None);
        assert_eq!(prompt, "check 5m deploy");
    }

    #[test]
    fn parse_empty_args_yields_none() {
        assert_eq!(parse_loop_args("   "), (None, ""));
        assert_eq!(parse_loop_args(""), (None, ""));
    }

    #[test]
    fn malformed_leading_tokens_yield_none() {
        // Exercises every rejecting branch of `is_interval_token` via `parse_loop_args`
        // Each malformed token must fall through to the model with no host-side cadence
        for input in [
            "5x do x",                    // bad suffix
            "5 do x",                     // no suffix
            "m do x",                     // too short / no digits
            "55mm do x",                  // multi-char suffix
            "0m do x",                    // zero value (tool would reject)
            "0s do x",                    // zero value
            "abc do x",                   // alphabetic
            "99999999999999999999m do x", // overflows u64, hits the parse Err branch
        ] {
            let (interval, prompt) = parse_loop_args(input);
            assert_eq!(interval, None, "input {input:?} must not yield a token");
            assert_eq!(prompt, input);
        }
    }

    #[test]
    fn natural_language_intervals_are_not_defaulted_host_side() {
        // The host does not parse natural-language intervals or substitute a default; these all fall through to the model with no interval token
        for input in [
            "every 30 minutes do x",
            "30 min check deploy",
            "1 hour run report",
            "run the report every 1h",
        ] {
            let (interval, prompt) = parse_loop_args(input);
            assert_eq!(interval, None, "input {input:?} must not yield a token");
            assert_eq!(prompt, input.trim());
        }
    }

    #[test]
    fn parse_weekday_wall_clock() {
        let (schedule, prompt) = parse_loop_args("weekdays 19:00 summarize the workday");
        assert_eq!(schedule, Some("weekdays 19:00"));
        assert_eq!(prompt, "summarize the workday");
    }

    #[test]
    fn parse_daily_wall_clock() {
        let (schedule, prompt) = parse_loop_args("19:00 write the daily report");
        assert_eq!(schedule, Some("19:00"));
        assert_eq!(prompt, "write the daily report");
    }

    #[test]
    fn shared_schedule_formats() {
        assert_eq!(
            schedule_to_human(parse_schedule("5m").unwrap()),
            "every 5 minutes"
        );
        assert_eq!(
            schedule_to_human(parse_schedule("2h").unwrap()),
            "every 2 hours"
        );
        assert_eq!(
            schedule_to_human(parse_schedule("weekdays 19:00").unwrap()),
            "every weekday at 19:00"
        );
    }

    fn run_loop(args: &str) -> CommandResult {
        let models = ModelState::default();
        let bundle = BundleState::default();
        let mut ctx = CommandExecCtx {
            models: &models,
            session_id: None,
            bundle_state: &bundle,
            screen_mode: crate::app::ScreenMode::Inline,
            billing_surface_visible: true,
            usage_command_visible: true,
            pager_state: crate::settings::PagerLocalSnapshot::default(),
        };
        LoopCommand.run(&mut ctx, args)
    }

    #[test]
    fn run_with_leading_token_shows_concrete_schedule() {
        match run_loop("30m check deploy status") {
            CommandResult::InjectSkill {
                scheduled_task_preview: Some(preview),
                ..
            } => {
                assert_eq!(preview.human_schedule, "every 30 minutes");
                assert_eq!(preview.prompt, "check deploy status");
            }
            other => panic!("expected InjectSkill with preview, got {other:?}"),
        }
    }

    #[test]
    fn run_with_weekday_schedule_shows_concrete_schedule() {
        match run_loop("weekdays 19:00 summarize the workday") {
            CommandResult::InjectSkill {
                scheduled_task_preview: Some(preview),
                ..
            } => {
                assert_eq!(preview.human_schedule, "every weekday at 19:00");
                assert_eq!(preview.prompt, "summarize the workday");
            }
            other => panic!("expected InjectSkill with preview, got {other:?}"),
        }
    }

    #[test]
    fn run_without_leading_token_shows_placeholder_not_default() {
        match run_loop("check deploy status every 30 minutes") {
            CommandResult::InjectSkill {
                scheduled_task_preview: Some(preview),
                ..
            } => {
                // No fabricated cadence; the model fills in the real schedule
                assert_eq!(preview.human_schedule, "scheduling…");
                assert_ne!(preview.human_schedule, "every 10 minutes");
                assert_eq!(preview.prompt, "check deploy status every 30 minutes");
            }
            other => panic!("expected InjectSkill with preview, got {other:?}"),
        }
    }

    #[test]
    fn run_bare_leading_token_shows_placeholder() {
        // "/loop 5m" with no prompt text: nothing to extract, so the preview shows the placeholder and the whole input becomes the prompt
        match run_loop("5m") {
            CommandResult::InjectSkill {
                scheduled_task_preview: Some(preview),
                ..
            } => {
                assert_eq!(preview.human_schedule, "scheduling…");
                assert_eq!(preview.prompt, "5m");
            }
            other => panic!("expected InjectSkill with preview, got {other:?}"),
        }
    }

    #[test]
    fn run_instruction_drops_host_default_and_explains_parsing() {
        match run_loop("every 30 minutes do x") {
            CommandResult::InjectSkill { prompt_blocks, .. } => {
                let Some(acp::ContentBlock::Text(text)) = prompt_blocks.first() else {
                    panic!("expected a text prompt block, got {prompt_blocks:?}");
                };
                let instruction = &text.text;
                assert!(
                    !instruction.contains("10m"),
                    "instruction must not advertise a 10m default: {instruction}"
                );
                // The asserted tokens are stable and carry behaviour, not incidental example text
                assert!(instruction.contains("30 minutes"));
                assert!(instruction.contains("<number><unit>"));
            }
            other => panic!("expected InjectSkill, got {other:?}"),
        }
    }

    #[test]
    fn run_empty_args_returns_usage_without_default_claim() {
        match run_loop("   ") {
            CommandResult::Message(msg) => {
                assert!(msg.contains("Usage: /loop"));
                assert!(
                    !msg.contains("10m"),
                    "usage must not claim a 10m default: {msg}"
                );
            }
            other => panic!("expected usage Message, got {other:?}"),
        }
    }

    // Drift guard (pager end): the pager text must equal the shared helper's
    // With the shell's `loop_prompt_matches_pager_wording`, this pins full parity between shell and pager
    #[test]
    fn run_instruction_matches_shared_helper() {
        let args = "2h run tests";
        match run_loop(args) {
            CommandResult::InjectSkill { prompt_blocks, .. } => {
                let Some(acp::ContentBlock::Text(text)) = prompt_blocks.first() else {
                    panic!("expected a text prompt block, got {prompt_blocks:?}");
                };
                assert_eq!(text.text, loop_schedule_instruction(args));
            }
            other => panic!("expected InjectSkill, got {other:?}"),
        }
    }

    #[test]
    fn run_usage_matches_shared_helper() {
        match run_loop("   ") {
            CommandResult::Message(msg) => assert_eq!(msg, loop_usage_message()),
            other => panic!("expected usage Message, got {other:?}"),
        }
    }
}
