//! Result truncation and the model-facing text form of a Code Mode run.

use crate::types::{CallStatus, CodeResult, ToolCallTrace};

const TRUNCATION_MARKER: &str = "\n[... truncated]";
const MAX_TRACE_LINES: usize = 20;
const TRACE_ERROR_BYTES: usize = 160;

/// Truncate to at most `max_bytes` at a UTF-8 character boundary.
///
/// Returns the kept prefix and whether anything was removed.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text.get(..end).unwrap_or_default().to_string(), true)
}

/// Render the tool result the model sees: status, error, value, prints,
/// warnings, and — for multi-call or failed runs — a per-call trace. The text
/// is capped at `max_output_bytes`; images emitted by `image()` are appended
/// after the cap so the host can extract them as content blocks.
pub fn render_result_text(result: &CodeResult, max_output_bytes: usize) -> String {
    let mut out = String::new();

    let status = match &result.error {
        Some(error) => format!("error ({})", error.kind.as_str()),
        None => "ok".to_string(),
    };
    let calls = result.tool_calls.len();
    let call_label = if calls == 1 {
        "tool call"
    } else {
        "tool calls"
    };
    out.push_str(&format!(
        "code_mode: {status} in {} ms; {calls} {call_label}\n",
        result.duration_ms
    ));

    if let Some(error) = &result.error {
        let message = single_line(&error.message, 2_000);
        out.push_str(&format!("error: {}: {message}", error.kind.as_str()));
        if let Some(line) = error.line {
            out.push_str(&format!(" (line {line})"));
        }
        out.push('\n');
    }

    if let Some(value) = &result.value {
        match value {
            serde_json::Value::String(text) => {
                out.push_str("result: ");
                out.push_str(text);
                out.push('\n');
            }
            other => {
                out.push_str("result: ");
                out.push_str(
                    &serde_json::to_string(other)
                        .unwrap_or_else(|_| "<unserializable>".to_string()),
                );
                out.push('\n');
            }
        }
    }

    if !result.output.is_empty() {
        out.push_str("output:\n");
        out.push_str(&result.output);
        if !result.output.ends_with('\n') {
            out.push('\n');
        }
    }
    if result.logs_truncated {
        if result.output.is_empty() {
            out.push_str("output:\n");
        }
        out.push_str("[output truncated]\n");
    }

    if !result.warnings.is_empty() {
        out.push_str("warnings:\n");
        for warning in &result.warnings {
            out.push_str(&format!("- {}\n", single_line(warning, 400)));
        }
    }

    let show_trace = result.error.is_some() || result.tool_calls.len() > 1;
    if show_trace && !result.tool_calls.is_empty() {
        out.push_str("tool calls:\n");
        for trace in result.tool_calls.iter().take(MAX_TRACE_LINES) {
            out.push_str(&render_trace_line(trace));
            out.push('\n');
        }
        if result.tool_calls.len() > MAX_TRACE_LINES {
            let more = result.tool_calls.len() - MAX_TRACE_LINES;
            out.push_str(&format!("- ... {more} more\n"));
        }
    }

    if result.code_truncated {
        out.push_str("note: code was truncated\n");
    }

    let mut text = cap_text(out, max_output_bytes);
    for image in &result.images {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(image);
        text.push('\n');
    }
    text
}

fn render_trace_line(trace: &ToolCallTrace) -> String {
    let status = match trace.status {
        CallStatus::Ok => "ok",
        CallStatus::Error => "error",
        CallStatus::Cancelled => "cancelled",
    };
    let mut line = format!(
        "- {}. {} {} {}B -> {}B {}ms",
        trace.seq, trace.name, status, trace.args_bytes, trace.result_bytes, trace.duration_ms
    );
    if let Some(error) = &trace.error {
        line.push_str(" (");
        line.push_str(&single_line(error, TRACE_ERROR_BYTES));
        line.push(')');
    }
    line
}

fn single_line(text: &str, max_bytes: usize) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    truncate_utf8(first, max_bytes).0
}

fn cap_text(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    if max_bytes <= TRUNCATION_MARKER.len() {
        return truncate_utf8(TRUNCATION_MARKER, max_bytes).0;
    }
    let budget = max_bytes - TRUNCATION_MARKER.len();
    let (mut cut, _) = truncate_utf8(&text, budget);
    cut.push_str(TRUNCATION_MARKER);
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CodeError, CodeErrorKind, ToolCallTrace};
    use serde_json::json;

    fn trace(seq: u32, status: CallStatus, error: Option<&str>) -> ToolCallTrace {
        ToolCallTrace {
            seq,
            name: "read_file".to_string(),
            args_bytes: 10,
            result_bytes: 20,
            status,
            error: error.map(str::to_string),
            duration_ms: 3,
        }
    }

    #[test]
    fn truncate_utf8_respects_char_boundaries() {
        assert_eq!(truncate_utf8("hello", 10), ("hello".to_string(), false));
        assert_eq!(truncate_utf8("hello", 5), ("hello".to_string(), false));
        assert_eq!(truncate_utf8("hello", 2), ("he".to_string(), true));
        assert_eq!(truncate_utf8("é", 1), (String::new(), true));
        assert_eq!(truncate_utf8("é", 2), ("é".to_string(), false));
        assert_eq!(truncate_utf8("aé", 2), ("a".to_string(), true));
        assert_eq!(truncate_utf8("", 0), (String::new(), false));
    }

    #[test]
    fn successful_result_renders_value_output_without_single_call_trace() {
        let result = CodeResult {
            value: Some(json!({"count": 2})),
            output: "hello\n".to_string(),
            tool_calls: vec![trace(1, CallStatus::Ok, None)],
            duration_ms: 12,
            ..CodeResult::default()
        };
        let text = render_result_text(&result, 32 * 1024);
        assert!(text.contains("code_mode: ok in 12 ms; 1 tool call"));
        assert!(text.contains("result: {\"count\":2}"));
        assert!(text.contains("output:\nhello\n"));
        assert!(!text.contains("tool calls:"), "{text}");
    }

    #[test]
    fn multiple_successful_calls_render_the_trace_and_warnings() {
        let result = CodeResult {
            value: Some(json!(true)),
            tool_calls: vec![trace(1, CallStatus::Ok, None), trace(2, CallStatus::Ok, None)],
            warnings: vec!["careful".to_string()],
            duration_ms: 4,
            ..CodeResult::default()
        };
        let text = render_result_text(&result, 32 * 1024);
        assert!(text.contains("code_mode: ok in 4 ms; 2 tool calls"));
        assert!(text.contains("warnings:\n- careful\n"));
        assert!(text.contains("tool calls:\n- 1. read_file ok"));
        assert!(text.contains("- 2. read_file ok"));
    }

    #[test]
    fn images_are_appended_after_the_output_cap() {
        let result = CodeResult {
            value: Some(json!("ok")),
            images: vec!["data:image/png;base64,AAAA".to_string()],
            ..CodeResult::default()
        };
        let text = render_result_text(&result, 16);
        assert!(text.contains("data:image/png;base64,AAAA"), "{text}");
    }

    #[test]
    fn error_result_renders_kind_line_and_trace_error() {
        let result = CodeResult {
            error: Some(CodeError::new(CodeErrorKind::Script, "boom\nstack").at_line(4)),
            tool_calls: vec![trace(1, CallStatus::Error, Some("permission denied\nmore"))],
            duration_ms: 1,
            ..CodeResult::default()
        };
        let text = render_result_text(&result, 32 * 1024);
        assert!(text.contains("code_mode: error (script) in 1 ms; 1 tool call"));
        assert!(text.contains("error: script: boom (line 4)"));
        assert!(text.contains("- 1. read_file error 10B -> 20B 3ms (permission denied)"));
    }

    #[test]
    fn string_values_are_rendered_raw() {
        let result = CodeResult {
            value: Some(json!("plain text")),
            ..CodeResult::default()
        };
        assert!(render_result_text(&result, 1024).contains("result: plain text"));
    }

    #[test]
    fn trace_summary_is_capped() {
        let traces = (1..=25)
            .map(|seq| trace(seq, CallStatus::Ok, None))
            .collect();
        let result = CodeResult {
            tool_calls: traces,
            ..CodeResult::default()
        };
        let text = render_result_text(&result, 32 * 1024);
        assert!(text.contains("- ... 5 more"));
    }

    #[test]
    fn rendered_text_is_capped_with_a_marker() {
        let result = CodeResult {
            value: Some(json!("x".repeat(10_000))),
            output: "y".repeat(10_000),
            ..CodeResult::default()
        };
        let text = render_result_text(&result, 200);
        assert!(text.len() <= 200);
        assert!(text.contains("[... truncated]"));
    }
}
