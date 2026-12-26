//! Result truncation and the model-facing text form of a Code Mode run.

use serde_json::Value;

use crate::types::{CallStatus, CodeResult, ToolCallTrace};

const TRUNCATION_MARKER: &str = "\n[... truncated]";
const MAX_TRACE_LINES: usize = 20;
const TRACE_ERROR_BYTES: usize = 160;
/// Room kept after a shortened return value for its truncation notice.
const RETURN_NOTICE_RESERVE_BYTES: usize = 1024;
const MIN_STRING_BYTES: usize = 48;
const ATOMIC_STRING_MAX_BYTES: usize = 256;
const MAX_STRUCTURED_DEPTH: usize = 128;
const NOTICE_PATH_BYTES: usize = 240;
const NOTICE_ERROR_BYTES: usize = 160;

/// Where the full return value was saved after a truncated result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnSpill {
    Saved { path: String },
    Failed { error: String },
}

/// What shortening did to a return value that did not fit the output cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnTruncationReport {
    pub full_bytes: usize,
    pub shown_bytes: usize,
    /// The value kept only its beginning because structured shortening did not fit.
    pub head_only: bool,
    pub cut_strings: usize,
    pub cut_chars: usize,
    pub omitted_items: usize,
    pub omitted_keys: usize,
    pub collapsed_values: usize,
}

/// Truncate to at most `max_bytes` at a UTF-8 character boundary.
///
/// Returns the kept prefix and whether anything was removed.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    (prefix_by_bytes(text, max_bytes).to_string(), true)
}

/// Render the tool result the model sees: status, error, value, prints,
/// warnings, and — for multi-call or failed runs — a per-call trace. The text
/// is capped at `max_output_bytes`; images emitted by `image()` are appended
/// after the cap so the host can extract them as content blocks.
///
/// A return value that does not fit is shortened structurally (keys and
/// structure kept where they fit, long strings cut head and tail) and followed
/// by a note naming the full value's spill path when one is given.
pub fn render_result_text(result: &CodeResult, max_output_bytes: usize) -> String {
    render_result_text_with_spill(result, max_output_bytes, None).0
}

/// [`render_result_text`], plus where the full return value was spilled when
/// the rendered value was shortened. The report is `None` when nothing was cut.
pub fn render_result_text_with_spill(
    result: &CodeResult,
    max_output_bytes: usize,
    spill: Option<&ReturnSpill>,
) -> (String, Option<ReturnTruncationReport>) {
    let mut prefix = String::new();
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
    prefix.push_str(&format!(
        "code_mode: {status} in {} ms; {calls} {call_label}\n",
        result.duration_ms
    ));

    if let Some(error) = &result.error {
        let message = single_line(&error.message, 2_000);
        prefix.push_str(&format!("error: {}: {message}", error.kind.as_str()));
        if let Some(line) = error.line {
            prefix.push_str(&format!(" (line {line})"));
        }
        prefix.push('\n');
    }

    let mut suffix = String::new();
    if !result.output.is_empty() {
        suffix.push_str("output:\n");
        suffix.push_str(&result.output);
        if !result.output.ends_with('\n') {
            suffix.push('\n');
        }
    }
    if result.logs_truncated {
        if result.output.is_empty() {
            suffix.push_str("output:\n");
        }
        suffix.push_str("[output truncated]\n");
    }

    if !result.warnings.is_empty() {
        suffix.push_str("warnings:\n");
        for warning in &result.warnings {
            suffix.push_str(&format!("- {}\n", single_line(warning, 400)));
        }
    }

    let show_trace = result.error.is_some() || result.tool_calls.len() > 1;
    if show_trace && !result.tool_calls.is_empty() {
        suffix.push_str("tool calls:\n");
        for trace in result.tool_calls.iter().take(MAX_TRACE_LINES) {
            suffix.push_str(&render_trace_line(trace));
            suffix.push('\n');
        }
        if result.tool_calls.len() > MAX_TRACE_LINES {
            let more = result.tool_calls.len() - MAX_TRACE_LINES;
            suffix.push_str(&format!("- ... {more} more\n"));
        }
    }

    if result.code_truncated {
        suffix.push_str("note: code was truncated\n");
    }

    let mut body = String::new();
    let mut report = None;
    if let Some(value) = &result.value {
        let full = plain_value_text(value);
        let needed = prefix
            .len()
            .saturating_add("result: ".len())
            .saturating_add(full.len())
            .saturating_add(1)
            .saturating_add(suffix.len());
        if needed <= max_output_bytes {
            body.push_str("result: ");
            body.push_str(&full);
            body.push('\n');
        } else {
            let overhead = prefix
                .len()
                .saturating_add("result: ".len())
                .saturating_add(1)
                .saturating_add(suffix.len());
            let available = max_output_bytes.saturating_sub(overhead);
            let notice_reserve = RETURN_NOTICE_RESERVE_BYTES.min(available / 2);
            let value_budget = available.saturating_sub(notice_reserve);
            if value_budget >= 32 {
                let (shortened, truncation) = shorten_return_value(value, value_budget);
                let notice = truncation_notice(&truncation, spill);
                body.push_str("result: ");
                body.push_str(&shortened);
                body.push('\n');
                body.push_str(&notice);
                body.push('\n');
                report = Some(truncation);
            } else {
                body.push_str("result: ");
                body.push_str(&full);
                body.push('\n');
            }
        }
    }

    let mut out = String::with_capacity(prefix.len() + body.len() + suffix.len());
    out.push_str(&prefix);
    out.push_str(&body);
    out.push_str(&suffix);
    let mut text = cap_text(out, max_output_bytes);
    for image in &result.images {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(image);
        text.push('\n');
    }
    (text, report)
}

fn plain_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => {
            serde_json::to_string(other).unwrap_or_else(|_| "<unserializable>".to_string())
        }
    }
}

fn truncation_notice(report: &ReturnTruncationReport, spill: Option<&ReturnSpill>) -> String {
    let mut out = format!(
        "[codemode result truncated: showing {} of {} bytes.",
        report.shown_bytes, report.full_bytes
    );
    if report.head_only {
        out.push_str(" Only the beginning is kept.");
    } else {
        let mut parts: Vec<String> = Vec::new();
        if report.cut_strings > 0 {
            let strings = if report.cut_strings == 1 {
                "string"
            } else {
                "strings"
            };
            parts.push(format!(
                "{} long {strings} shortened ({} chars cut)",
                report.cut_strings, report.cut_chars
            ));
        }
        if report.omitted_items > 0 {
            parts.push(format!("{} array items omitted", report.omitted_items));
        }
        if report.omitted_keys > 0 {
            parts.push(format!("{} object keys omitted", report.omitted_keys));
        }
        if report.collapsed_values > 0 {
            parts.push(format!(
                "{} nested values collapsed",
                report.collapsed_values
            ));
        }
        if parts.is_empty() {
            out.push_str(" Structure and keys are kept.");
        } else {
            out.push(' ');
            out.push_str(&parts.join("; "));
            out.push('.');
        }
    }
    match spill {
        Some(ReturnSpill::Saved { path }) => {
            out.push_str(" The full return value is saved as indented JSON at ");
            out.push_str(&truncate_middle(path, NOTICE_PATH_BYTES));
            out.push_str(
                "; read it with read_file using offset to continue, or return a smaller value.",
            );
        }
        Some(ReturnSpill::Failed { error }) => {
            out.push_str(" The full return value could not be saved (");
            out.push_str(&clip_one_line(error, NOTICE_ERROR_BYTES));
            out.push_str(
                ") and is unavailable. Return a smaller value or aggregate inside the code.",
            );
        }
        None => {
            out.push_str(" Return a smaller value or aggregate inside the code.");
        }
    }
    out.push(']');
    out
}

#[derive(Debug, Clone, Copy)]
struct ShortenLimits {
    string_bytes: usize,
    max_children: usize,
    max_depth: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct ShortenCounts {
    cut_strings: usize,
    cut_chars: usize,
    omitted_items: usize,
    omitted_keys: usize,
    collapsed_values: usize,
}

fn shorten_return_value(value: &Value, budget: usize) -> (String, ReturnTruncationReport) {
    match value {
        Value::String(text) => {
            let (shortened, cut_chars) = cut_string_text(text, budget);
            let report = ReturnTruncationReport {
                full_bytes: text.len(),
                shown_bytes: shortened.len(),
                head_only: false,
                cut_strings: if cut_chars > 0 { 1 } else { 0 },
                cut_chars,
                omitted_items: 0,
                omitted_keys: 0,
                collapsed_values: 0,
            };
            (shortened, report)
        }
        other => shorten_json_value(other, budget),
    }
}

fn shorten_json_value(value: &Value, budget: usize) -> (String, ReturnTruncationReport) {
    let full = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    let full_bytes = full.len();
    if full_bytes <= budget {
        return (
            full,
            ReturnTruncationReport {
                full_bytes,
                shown_bytes: full_bytes,
                head_only: false,
                cut_strings: 0,
                cut_chars: 0,
                omitted_items: 0,
                omitted_keys: 0,
                collapsed_values: 0,
            },
        );
    }
    if exceeds_structured_depth(value, 0) {
        return head_truncate(&full, budget);
    }

    let max_string = max_string_bytes(value);
    if max_string >= MIN_STRING_BYTES {
        let make = |limit: usize| ShortenLimits {
            string_bytes: limit,
            max_children: usize::MAX,
            max_depth: usize::MAX,
        };
        if let Some((text, counts)) =
            best_limit(MIN_STRING_BYTES, max_string, |limit| {
                render_value(value, &make(limit), budget)
            })
        {
            let shown_bytes = text.len();
            return (text, report_from(full_bytes, shown_bytes, &counts));
        }
    }

    let max_kids = max_children_any(value);
    if max_kids >= 2 {
        let make = |limit: usize| ShortenLimits {
            string_bytes: MIN_STRING_BYTES,
            max_children: limit,
            max_depth: usize::MAX,
        };
        if let Some((text, counts)) = best_limit(2, max_kids, |limit| {
            render_value(value, &make(limit), budget)
        }) {
            let shown_bytes = text.len();
            return (text, report_from(full_bytes, shown_bytes, &counts));
        }
    }

    let max_depth = container_depth(value);
    if max_depth > 0 {
        let make = |limit: usize| ShortenLimits {
            string_bytes: MIN_STRING_BYTES,
            max_children: 2,
            max_depth: limit,
        };
        if let Some((text, counts)) = best_limit(1, max_depth, |limit| {
            render_value(value, &make(limit), budget)
        }) {
            let shown_bytes = text.len();
            return (text, report_from(full_bytes, shown_bytes, &counts));
        }
    }

    head_truncate(&full, budget)
}

fn head_truncate(full: &str, budget: usize) -> (String, ReturnTruncationReport) {
    let (cut, _) = truncate_utf8(full, budget);
    let report = ReturnTruncationReport {
        full_bytes: full.len(),
        shown_bytes: cut.len(),
        head_only: true,
        cut_strings: 0,
        cut_chars: 0,
        omitted_items: 0,
        omitted_keys: 0,
        collapsed_values: 0,
    };
    (cut, report)
}

fn report_from(
    full_bytes: usize,
    shown_bytes: usize,
    counts: &ShortenCounts,
) -> ReturnTruncationReport {
    ReturnTruncationReport {
        full_bytes,
        shown_bytes,
        head_only: false,
        cut_strings: counts.cut_strings,
        cut_chars: counts.cut_chars,
        omitted_items: counts.omitted_items,
        omitted_keys: counts.omitted_keys,
        collapsed_values: counts.collapsed_values,
    }
}

fn best_limit(
    low: usize,
    high: usize,
    mut attempt: impl FnMut(usize) -> Option<(String, ShortenCounts)>,
) -> Option<(String, ShortenCounts)> {
    let first = attempt(low)?;
    if high <= low {
        return Some(first);
    }
    let mut best = first;
    let mut lo = low.saturating_add(1);
    let mut hi = high;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        match attempt(mid) {
            Some(candidate) => {
                best = candidate;
                lo = mid.saturating_add(1);
            }
            None => {
                if mid == 0 {
                    break;
                }
                hi = mid - 1;
            }
        }
    }
    Some(best)
}

fn render_value(
    value: &Value,
    limits: &ShortenLimits,
    budget: usize,
) -> Option<(String, ShortenCounts)> {
    let mut out = String::new();
    let mut counts = ShortenCounts::default();
    write_json_value(value, 0, limits, budget, &mut out, &mut counts)?;
    Some((out, counts))
}

fn write_json_value(
    value: &Value,
    depth: usize,
    limits: &ShortenLimits,
    budget: usize,
    out: &mut String,
    counts: &mut ShortenCounts,
) -> Option<()> {
    if depth > MAX_STRUCTURED_DEPTH {
        return None;
    }
    match value {
        Value::Null => push_bounded(out, "null", budget),
        Value::Bool(true) => push_bounded(out, "true", budget),
        Value::Bool(false) => push_bounded(out, "false", budget),
        Value::Number(number) => push_bounded(out, &number.to_string(), budget),
        Value::String(text) => write_json_string(text, limits, budget, out, counts),
        Value::Array(items) => write_json_array(items, depth, limits, budget, out, counts),
        Value::Object(map) => write_json_object(map, depth, limits, budget, out, counts),
    }
}

fn write_json_string(
    text: &str,
    limits: &ShortenLimits,
    budget: usize,
    out: &mut String,
    counts: &mut ShortenCounts,
) -> Option<()> {
    let bytes = text.len();
    let atomic = bytes <= ATOMIC_STRING_MAX_BYTES && !text.chars().any(char::is_whitespace);
    if atomic || bytes <= limits.string_bytes {
        let encoded = serde_json::to_string(text).ok()?;
        return push_bounded(out, &encoded, budget);
    }
    let (shortened, cut_chars) = cut_string_text(text, limits.string_bytes);
    if cut_chars > 0 {
        counts.cut_strings = counts.cut_strings.saturating_add(1);
        counts.cut_chars = counts.cut_chars.saturating_add(cut_chars);
    }
    let encoded = serde_json::to_string(&shortened).ok()?;
    push_bounded(out, &encoded, budget)
}

fn write_json_array(
    items: &[Value],
    depth: usize,
    limits: &ShortenLimits,
    budget: usize,
    out: &mut String,
    counts: &mut ShortenCounts,
) -> Option<()> {
    let count = items.len();
    if count == 0 {
        return push_bounded(out, "[]", budget);
    }
    if depth >= limits.max_depth {
        counts.collapsed_values = counts.collapsed_values.saturating_add(1);
        let summary = serde_json::to_string(&format!("[array of {count} items]")).ok()?;
        return push_bounded(out, &summary, budget);
    }
    push_bounded(out, "[", budget)?;
    let keep_all = limits.max_children >= count;
    let max_children = limits.max_children.max(2);
    let head = if keep_all {
        count
    } else {
        (max_children / 2).max(1).min(count)
    };
    let tail = if keep_all {
        0
    } else {
        max_children
            .saturating_sub(head)
            .max(1)
            .min(count.saturating_sub(head))
    };
    let tail_start = count.saturating_sub(tail);
    let mut first = true;
    for (index, item) in items.iter().enumerate() {
        if keep_all || index < head {
            if !first {
                push_bounded(out, ",", budget)?;
            }
            first = false;
            write_json_value(item, depth + 1, limits, budget, out, counts)?;
        }
    }
    if !keep_all && head < tail_start {
        if !first {
            push_bounded(out, ",", budget)?;
        }
        first = false;
        let omitted = tail_start - head;
        counts.omitted_items = counts.omitted_items.saturating_add(omitted);
        let marker = format!("…[{omitted} items omitted]…");
        let encoded = serde_json::to_string(&marker).ok()?;
        push_bounded(out, &encoded, budget)?;
    }
    if !keep_all {
        for item in items.iter().skip(tail_start) {
            if !first {
                push_bounded(out, ",", budget)?;
            }
            first = false;
            write_json_value(item, depth + 1, limits, budget, out, counts)?;
        }
    }
    push_bounded(out, "]", budget)
}

fn write_json_object(
    map: &serde_json::Map<String, Value>,
    depth: usize,
    limits: &ShortenLimits,
    budget: usize,
    out: &mut String,
    counts: &mut ShortenCounts,
) -> Option<()> {
    let count = map.len();
    if count == 0 {
        return push_bounded(out, "{}", budget);
    }
    if depth >= limits.max_depth {
        counts.collapsed_values = counts.collapsed_values.saturating_add(1);
        let summary = serde_json::to_string(&format!("[object with {count} keys]")).ok()?;
        return push_bounded(out, &summary, budget);
    }
    push_bounded(out, "{", budget)?;
    let keep_all = limits.max_children >= count;
    let max_children = limits.max_children.max(2);
    let head = if keep_all {
        count
    } else {
        (max_children / 2).max(1).min(count)
    };
    let tail = if keep_all {
        0
    } else {
        max_children
            .saturating_sub(head)
            .max(1)
            .min(count.saturating_sub(head))
    };
    let tail_start = count.saturating_sub(tail);
    let mut first = true;
    for (index, (key, value)) in map.iter().enumerate() {
        if keep_all || index < head {
            write_object_entry(key, value, depth, limits, budget, out, counts, &mut first)?;
        }
    }
    if !keep_all && head < tail_start {
        let omitted = tail_start - head;
        counts.omitted_keys = counts.omitted_keys.saturating_add(omitted);
        if !first {
            push_bounded(out, ",", budget)?;
        }
        first = false;
        let mut marker_key = "…".to_string();
        while map.contains_key(&marker_key) {
            marker_key.push('…');
        }
        let key_json = serde_json::to_string(&marker_key).ok()?;
        push_bounded(out, &key_json, budget)?;
        push_bounded(out, ":", budget)?;
        let marker_value = serde_json::to_string(&format!("{omitted} keys omitted")).ok()?;
        push_bounded(out, &marker_value, budget)?;
    }
    if !keep_all {
        for (key, value) in map.iter().skip(tail_start) {
            write_object_entry(key, value, depth, limits, budget, out, counts, &mut first)?;
        }
    }
    push_bounded(out, "}", budget)
}

#[allow(clippy::too_many_arguments)]
fn write_object_entry(
    key: &str,
    value: &Value,
    depth: usize,
    limits: &ShortenLimits,
    budget: usize,
    out: &mut String,
    counts: &mut ShortenCounts,
    first: &mut bool,
) -> Option<()> {
    if !*first {
        push_bounded(out, ",", budget)?;
    }
    *first = false;
    let key_json = serde_json::to_string(key).ok()?;
    push_bounded(out, &key_json, budget)?;
    push_bounded(out, ":", budget)?;
    write_json_value(value, depth + 1, limits, budget, out, counts)
}

fn push_bounded(out: &mut String, text: &str, budget: usize) -> Option<()> {
    if out.len().saturating_add(text.len()) > budget {
        return None;
    }
    out.push_str(text);
    Some(())
}

fn cut_string_text(text: &str, max_bytes: usize) -> (String, usize) {
    if text.len() <= max_bytes {
        return (text.to_string(), 0);
    }
    let total_chars = text.chars().count();
    let upper_marker = format!("…[{total_chars} chars cut]…");
    let keep = max_bytes.saturating_sub(upper_marker.len());
    let head_budget = keep / 2;
    let tail_budget = keep - head_budget;
    let head = prefix_by_bytes(text, head_budget);
    let tail = suffix_by_bytes(text, tail_budget);
    let kept_chars = head.chars().count() + tail.chars().count();
    let cut_chars = total_chars.saturating_sub(kept_chars);
    let marker = format!("…[{cut_chars} chars cut]…");
    let mut out = String::with_capacity(head.len() + marker.len() + tail.len());
    out.push_str(head);
    out.push_str(&marker);
    out.push_str(tail);
    (out, cut_chars)
}

fn prefix_by_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

fn suffix_by_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text.get(start..).unwrap_or("")
}

fn exceeds_structured_depth(value: &Value, depth: usize) -> bool {
    if depth > MAX_STRUCTURED_DEPTH {
        return true;
    }
    match value {
        Value::Array(items) => items
            .iter()
            .any(|item| exceeds_structured_depth(item, depth + 1)),
        Value::Object(map) => map
            .values()
            .any(|item| exceeds_structured_depth(item, depth + 1)),
        _ => false,
    }
}

fn max_string_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(max_string_bytes).max().unwrap_or(0),
        Value::Object(map) => map.values().map(max_string_bytes).max().unwrap_or(0),
        _ => 0,
    }
}

fn max_children_any(value: &Value) -> usize {
    match value {
        Value::Array(items) => items
            .iter()
            .map(max_children_any)
            .max()
            .unwrap_or(0)
            .max(items.len()),
        Value::Object(map) => map
            .values()
            .map(max_children_any)
            .max()
            .unwrap_or(0)
            .max(map.len()),
        _ => 0,
    }
}

fn container_depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(container_depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(container_depth).max().unwrap_or(0),
        _ => 0,
    }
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

fn clip_one_line(text: &str, max_bytes: usize) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let flat = flat.trim();
    truncate_utf8(flat, max_bytes).0
}

fn truncate_middle(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let keep = max_bytes.saturating_sub(1);
    let head_budget = keep / 2;
    let tail_budget = keep - head_budget;
    format!(
        "{}…{}",
        prefix_by_bytes(text, head_budget),
        suffix_by_bytes(text, tail_budget)
    )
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

    #[test]
    fn fitted_return_value_reports_no_truncation() {
        let result = CodeResult {
            value: Some(json!({"ok": true})),
            ..CodeResult::default()
        };
        let (text, report) = render_result_text_with_spill(&result, 1024, None);
        assert!(report.is_none());
        assert!(text.contains("result: {\"ok\":true}"), "{text}");
    }

    #[test]
    fn oversized_return_value_is_shortened_structurally_and_mentions_spill() {
        let items: Vec<String> = (0..400)
            .map(|index| format!("item-{index} {}", "x".repeat(40)))
            .collect();
        let result = CodeResult {
            value: Some(json!({"items": items, "meta": {"ok": true}})),
            ..CodeResult::default()
        };
        let spill = ReturnSpill::Saved {
            path: "/tmp/tool-outputs/codemode-call.json".to_string(),
        };
        let (text, report) = render_result_text_with_spill(&result, 2048, Some(&spill));
        let report = report.expect("truncation report");
        assert!(text.len() <= 2048, "len={}\n{text}", text.len());
        assert!(text.contains("result: {"), "{text}");
        assert!(text.contains("\"meta\":{\"ok\":true}"), "{text}");
        assert!(text.contains("items omitted"), "{text}");
        assert!(text.contains("[codemode result truncated: showing"), "{text}");
        assert!(
            text.contains(
                "saved as indented JSON at /tmp/tool-outputs/codemode-call.json"
            ),
            "{text}"
        );
        assert!(text.contains("read it with read_file using offset"), "{text}");
        assert!(report.shown_bytes <= report.full_bytes);
        assert!(report.omitted_items > 0);
    }

    #[test]
    fn string_spill_failure_is_reported_in_the_notice() {
        let result = CodeResult {
            value: Some(json!(format!("{}{}", "a".repeat(4000), "z".repeat(1000)))),
            ..CodeResult::default()
        };
        let spill = ReturnSpill::Failed {
            error: "write failed: disk full".to_string(),
        };
        let (text, report) = render_result_text_with_spill(&result, 1024, Some(&spill));
        assert!(report.is_some());
        assert!(text.len() <= 1024, "len={}\n{text}", text.len());
        assert!(
            text.contains("could not be saved (write failed: disk full)"),
            "{text}"
        );
        assert!(text.contains("and is unavailable"), "{text}");
    }

    #[test]
    fn structured_limits_mark_omissions_and_keep_edges() {
        let value = json!(["a", "b", "c", "d", "e"]);
        let limits = ShortenLimits {
            string_bytes: 48,
            max_children: 2,
            max_depth: usize::MAX,
        };
        let (text, counts) = render_value(&value, &limits, 4096).expect("fits");
        assert!(text.contains("\"a\""), "{text}");
        assert!(text.contains("\"e\""), "{text}");
        assert!(text.contains("3 items omitted"), "{text}");
        assert_eq!(counts.omitted_items, 3);

        let value = json!({"a": 1, "b": 2, "c": 3, "d": 4});
        let (text, counts) = render_value(&value, &limits, 4096).expect("fits");
        assert!(text.contains("\"a\":1"), "{text}");
        assert!(text.contains("\"d\":4"), "{text}");
        assert!(text.contains("2 keys omitted"), "{text}");
        assert_eq!(counts.omitted_keys, 2);
    }

    #[test]
    fn depth_limit_collapses_nested_values() {
        let value = json!({"outer": {"inner": {"deep": 1}}});
        let limits = ShortenLimits {
            string_bytes: 48,
            max_children: 2,
            max_depth: 1,
        };
        let (text, counts) = render_value(&value, &limits, 4096).expect("fits");
        assert!(text.contains("[object with 1 keys]"), "{text}");
        assert_eq!(counts.collapsed_values, 1);
    }

    #[test]
    fn long_strings_keep_head_and_tail() {
        let value = json!({"note": format!("START-{}-END", "word ".repeat(80))});
        let limits = ShortenLimits {
            string_bytes: 64,
            max_children: usize::MAX,
            max_depth: usize::MAX,
        };
        let (text, counts) = render_value(&value, &limits, 4096).expect("fits");
        assert!(text.contains("START-"), "{text}");
        assert!(text.contains("-END"), "{text}");
        assert!(text.contains("chars cut"), "{text}");
        assert_eq!(counts.cut_strings, 1);
    }

    #[test]
    fn tiny_budget_falls_back_to_head_only() {
        let value = json!({"a": [1, 2, 3, 4, 5], "b": "x"});
        let (text, report) = shorten_return_value(&value, 8);
        assert!(text.len() <= 8);
        assert!(report.head_only);
    }
}
