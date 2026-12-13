//! Automatic full-history handoff records for compaction.
//!
//! The compacted context is deliberately small: a bounded handoff card with
//! the current state and the next action. The full pre-compaction history is
//! appended under the workspace's `.handoff/auto-compaction/` directory so a
//! successor can recover exact code, command output, or decisions without
//! keeping them in the context window.
//!
//! One append-only JSONL log is kept per session. Each compaction appends a
//! marker-delimited block containing only the conversation items added since
//! the previous compaction summary, so repeated compaction stays linear in
//! new work instead of duplicating the whole history. Concatenating the blocks
//! reconstructs the full history.
//!
//! Each block also gets one compact line in a sibling `.index.jsonl`: line and
//! byte range, generation, tool names, human user-message previews, and item
//! counts. An agent can filter that small index, then read only the matching
//! block instead of loading the full log.
//!
//! Writes never fail a compaction: a missing or unwritable workspace degrades
//! to the session transcript pointer built by `transcript_hint()`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use xai_grok_sampling_types::{ConversationItem, SyntheticReason};

/// Workspace-relative directory for automatic compaction handoffs.
pub const AUTO_HANDOFF_DIR: &str = ".handoff/auto-compaction";

/// Marker on each block header. Stable for external tooling.
pub const HANDOFF_MARKER: &str = "grok_compaction_handoff";

/// Marker on each compact metadata line in the sibling index log.
pub const INDEX_MARKER: &str = "grok_compaction_handoff_index";

const PREVIEW_CHARS: usize = 160;
const MAX_INDEXED_USER_MESSAGES: usize = 20;
const MAX_INDEXED_TOOLS: usize = 40;

/// `GROK_COMPACTION_HANDOFF=0` disables the automatic workspace record.
pub fn enabled() -> bool {
    !std::env::var("GROK_COMPACTION_HANDOFF")
        .ok()
        .is_some_and(|value| matches!(value.trim(), "0" | "false" | "off" | "no"))
}

/// First item index for this generation's block.
///
/// History before the latest compaction summary is already in a previous
/// block; the summary itself is carried as the card. The first generation
/// starts at zero and records the whole history.
pub fn block_start(items: &[ConversationItem]) -> usize {
    items
        .iter()
        .rposition(is_prior_compaction_summary)
        .map_or(0, |index| index + 1)
}

fn is_prior_compaction_summary(item: &ConversationItem) -> bool {
    matches!(
        item,
        ConversationItem::User(user)
            if user.synthetic_reason == SyntheticReason::CompactionMeta
                && item
                    .text_content()
                    .trim_start()
                    .starts_with("This session is being continued")
    )
}

/// Render one append-only block. The header records the absolute item range
/// and the block's 1-based line range in the per-session log, so a reader can
/// jump to the block without scanning the file.
#[allow(clippy::too_many_arguments)]
pub fn render_block(
    session_id: &str,
    generation: u64,
    trigger: &str,
    created_at: &str,
    from_item: usize,
    total_items: usize,
    line_start: usize,
    items: &[ConversationItem],
) -> String {
    let mut out = String::new();
    let header = serde_json::json!({
        "marker": HANDOFF_MARKER,
        "version": 1,
        "session_id": session_id,
        "generation": generation,
        "trigger": trigger,
        "created_at": created_at,
        "from_item": from_item,
        "to_item": total_items,
        "items": items.len(),
        "line_start": line_start,
        "line_end": line_start + items.len(),
    });
    out.push_str(&header.to_string());
    out.push('\n');
    for item in items {
        match serde_json::to_string(item) {
            Ok(line) => {
                out.push_str(&line);
                out.push('\n');
            }
            Err(error) => {
                let fallback = serde_json::json!({
                    "marker": "unserializable_conversation_item",
                    "error": error.to_string(),
                });
                out.push_str(&fallback.to_string());
                out.push('\n');
            }
        }
    }
    out
}

/// Append one generation's block and return the history log path.
///
/// A `.gitignore` containing `*` is maintained inside the auto-handoff
/// directory so compaction records never become repository content.
pub async fn write_record(
    cwd: &Path,
    session_id: &str,
    generation: u64,
    trigger: &str,
    items: &[ConversationItem],
) -> std::io::Result<PathBuf> {
    let dir = cwd.join(AUTO_HANDOFF_DIR);
    tokio::fs::create_dir_all(&dir).await?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let _ = tokio::fs::write(&ignore, "*\n").await;
    }
    let path = dir.join(format!("{session_id}.jsonl"));
    let history_bytes = tokio::fs::metadata(&path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    // A resumed session may already contain a prior summary but have no local
    // record (new machine, older version, or a cleaned workspace). In that
    // case the log must capture everything the current context still holds.
    let log_has_content = history_bytes > 0;
    let line_start = if log_has_content {
        next_line_start(&path, &index_path(&path), history_bytes).await?
    } else {
        1
    };
    let created_at = chrono::Utc::now().to_rfc3339();
    let start = if log_has_content {
        block_start(items)
    } else {
        0
    };
    let block = items.get(start..).unwrap_or_default();
    let body = render_block(
        session_id,
        generation,
        trigger,
        &created_at,
        start,
        items.len(),
        line_start,
        block,
    );
    append(&path, &body).await?;
    let index = render_index(
        session_id,
        generation,
        trigger,
        &created_at,
        start,
        items.len(),
        line_start,
        history_bytes,
        block,
        &body,
    );
    if let Err(error) = append(&index_path(&path), &index).await {
        // The block header still carries line_start/line_end, so recall works
        // without the index; never fail compaction over metadata.
        tracing::warn!(
            session_id,
            %error,
            "compaction: automatic .handoff index append failed; block headers remain authoritative"
        );
    }
    Ok(path)
}

/// Sibling index path for a per-session history log.
pub fn index_path(history: &Path) -> PathBuf {
    history.with_extension("index.jsonl")
}

async fn append(path: &Path, body: &str) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await?;
    file.write_all(body.as_bytes()).await?;
    file.flush().await?;
    Ok(())
}

async fn count_lines(path: &Path) -> std::io::Result<usize> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let file = tokio::fs::File::open(path).await?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut count = 0usize;
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).await?;
        if read == 0 {
            return Ok(count);
        }
        count += 1;
    }
}

/// Next block's 1-based header line.
///
/// The fast path trusts the index only when its last block ends exactly at the
/// history's current byte length. If the index is missing, stale, or was not
/// written after a crash, count the history lines so numbering stays correct.
async fn next_line_start(
    history: &Path,
    index: &Path,
    history_bytes: u64,
) -> std::io::Result<usize> {
    if let Ok(body) = tokio::fs::read_to_string(index).await
        && let Some(last) = body
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        && let (Some(line_end), Some(byte_start), Some(bytes)) = (
            last["line_end"].as_u64(),
            last["byte_start"].as_u64(),
            last["bytes"].as_u64(),
        )
        && byte_start.saturating_add(bytes) == history_bytes
    {
        return Ok(line_end as usize + 1);
    }
    Ok(count_lines(history).await? + 1)
}

#[allow(clippy::too_many_arguments)]
fn render_index(
    session_id: &str,
    generation: u64,
    trigger: &str,
    created_at: &str,
    from_item: usize,
    total_items: usize,
    line_start: usize,
    byte_start: u64,
    items: &[ConversationItem],
    body: &str,
) -> String {
    let (tools, tools_truncated) = collect_tool_names(items);
    let (user_messages, user_messages_truncated) = collect_user_messages(items, line_start + 1);
    let value = serde_json::json!({
        "marker": INDEX_MARKER,
        "version": 1,
        "session_id": session_id,
        "generation": generation,
        "trigger": trigger,
        "created_at": created_at,
        "from_item": from_item,
        "to_item": total_items,
        "items": items.len(),
        "line_start": line_start,
        "line_end": line_start + items.len(),
        "byte_start": byte_start,
        "bytes": body.len(),
        "chars": body.chars().count(),
        "history": format!("{session_id}.jsonl"),
        "tools": tools,
        "tools_truncated": tools_truncated,
        "user_messages": user_messages,
        "user_messages_truncated": user_messages_truncated,
        "counts": item_counts(items),
    });
    format!("{value}\n")
}

fn collect_tool_names(items: &[ConversationItem]) -> (Vec<String>, bool) {
    let mut names = BTreeSet::new();
    for item in items {
        if let ConversationItem::Assistant(assistant) = item {
            for call in &assistant.tool_calls {
                names.insert(call.name.clone());
            }
        }
    }
    let truncated = names.len() > MAX_INDEXED_TOOLS;
    let names = names.into_iter().take(MAX_INDEXED_TOOLS).collect();
    (names, truncated)
}

fn collect_user_messages(
    items: &[ConversationItem],
    first_item_line: usize,
) -> (Vec<serde_json::Value>, bool) {
    let all: Vec<(usize, String)> = items
        .iter()
        .enumerate()
        .filter_map(|(offset, item)| match item {
            ConversationItem::User(user) if user.synthetic_reason == SyntheticReason::Human => {
                Some((offset, preview(&item.text_content())))
            }
            _ => None,
        })
        .collect();
    let truncated = all.len() > MAX_INDEXED_USER_MESSAGES;
    let keep_first = 5;
    let keep_last = MAX_INDEXED_USER_MESSAGES - keep_first;
    let selected: Vec<&(usize, String)> = if truncated {
        all.iter()
            .take(keep_first)
            .chain(all.iter().skip(all.len() - keep_last))
            .collect()
    } else {
        all.iter().collect()
    };
    let entries = selected
        .into_iter()
        .map(|entry| {
            serde_json::json!({
                "line": first_item_line + entry.0,
                "preview": entry.1,
            })
        })
        .collect();
    (entries, truncated)
}

fn item_counts(items: &[ConversationItem]) -> serde_json::Value {
    let mut system = 0usize;
    let mut user = 0usize;
    let mut assistant = 0usize;
    let mut tool_result = 0usize;
    let mut reasoning = 0usize;
    let mut backend_tool_call = 0usize;
    for item in items {
        match item {
            ConversationItem::System(_) => system += 1,
            ConversationItem::User(_) => user += 1,
            ConversationItem::Assistant(_) => assistant += 1,
            ConversationItem::ToolResult(_) => tool_result += 1,
            ConversationItem::Reasoning(_) => reasoning += 1,
            ConversationItem::BackendToolCall(_) => backend_tool_call += 1,
        }
    }
    serde_json::json!({
        "system": system,
        "user": user,
        "assistant": assistant,
        "tool_result": tool_result,
        "reasoning": reasoning,
        "backend_tool_call": backend_tool_call,
    })
}

fn preview(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(PREVIEW_CHARS).collect();
    if collapsed.chars().count() > PREVIEW_CHARS {
        out.push_str("...");
    }
    out
}

/// One-line pointer for the compacted card. Relative when the record is under
/// the workspace, so the card stays portable across machines.
pub fn pointer_note(cwd: &Path, history: &Path) -> String {
    let shown_history = history.strip_prefix(cwd).unwrap_or(history);
    let index = index_path(history);
    let shown_index = index.strip_prefix(cwd).unwrap_or(&index);
    format!(
        "\n\nAutomatic full-history handoff for this compaction is saved at:\n{}\n\
         Metadata index (one line per block: generation, line range, tools, user-message previews):\n{}\n\
         Query it with scripts before opening the history:\n\
         - Find candidate blocks: grep -n '<keyword, tool name, or generation>' <index>; each \
         matching line is one block's metadata.\n\
         - Read only the chosen block's line_start through line_end from the history (for \
         example sed -n '<start>,<end>p', or a read tool with offset/limit).\n\
         - Extract a single record by its line and parse only the field you need.\n\
         Keep recall bounded: do not load the whole JSONL into context. Each block header also \
         carries line_start/line_end if the index is unavailable.",
        shown_history.display(),
        shown_index.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> ConversationItem {
        ConversationItem::user(text)
    }

    fn summary(text: &str) -> ConversationItem {
        let mut item = ConversationItem::user(text);
        if let ConversationItem::User(user) = &mut item {
            user.synthetic_reason = SyntheticReason::CompactionMeta;
        }
        item
    }

    fn assistant_with_tool(name: &str) -> ConversationItem {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "content": "working",
            "tool_calls": [{
                "id": "call-1",
                "name": name,
                "arguments": "{}"
            }]
        }))
        .expect("assistant item")
    }

    #[test]
    fn block_start_skips_history_already_in_prior_blocks() {
        let items = vec![
            item("first task"),
            summary("This session is being continued from a previous conversation"),
            item("second task"),
            item("third task"),
        ];
        assert_eq!(block_start(&items), 2);
    }

    #[test]
    fn block_start_is_zero_without_a_prior_summary() {
        let items = vec![item("first task"), item("second task")];
        assert_eq!(block_start(&items), 0);
    }

    #[test]
    fn render_marks_the_block_and_preserves_items() {
        let items = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("do the thing"),
            ConversationItem::assistant("done"),
        ];
        let rendered = render_block(
            "session-1",
            2,
            "auto",
            "2026-12-13T00:00:00Z",
            1,
            3,
            10,
            &items[1..],
        );
        let mut lines = rendered.lines();
        let header: serde_json::Value =
            serde_json::from_str(lines.next().expect("header")).expect("header json");
        assert_eq!(header["marker"], HANDOFF_MARKER);
        assert_eq!(header["generation"], 2);
        assert_eq!(header["from_item"], 1);
        assert_eq!(header["to_item"], 3);
        assert_eq!(header["items"], 2);
        assert_eq!(header["line_start"], 10);
        assert_eq!(header["line_end"], 12);
        assert_eq!(lines.count(), 2);
    }

    #[test]
    fn pointer_is_workspace_relative_when_possible() {
        let cwd = Path::new("D:/work/project");
        let path = Path::new("D:/work/project/.handoff/auto-compaction/s.jsonl");
        let note = pointer_note(cwd, path);
        assert!(note.contains(".handoff/auto-compaction/s.jsonl"));
        assert!(note.contains(".handoff/auto-compaction/s.index.jsonl"));
        assert!(note.contains("line_start through line_end"));
        assert!(!note.contains("D:/work/project"));
    }

    #[test]
    fn index_path_sits_beside_the_history_log() {
        assert_eq!(
            index_path(Path::new("x/s.jsonl")),
            PathBuf::from("x/s.index.jsonl")
        );
    }

    #[tokio::test]
    async fn write_record_appends_blocks_and_creates_an_ignored_log() {
        let root = std::env::temp_dir().join(format!(
            "grok-compaction-handoff-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let first = vec![item("first task")];
        let path = write_record(&root, "sid", 1, "manual", &first)
            .await
            .expect("record writes");
        let second = vec![
            item("first task"),
            summary("This session is being continued from a previous conversation"),
            item("next task"),
        ];
        write_record(&root, "sid", 2, "auto", &second)
            .await
            .expect("record appends");
        let body = std::fs::read_to_string(&path).expect("record readable");
        let headers: Vec<serde_json::Value> = body
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| value["marker"] == HANDOFF_MARKER)
            .collect();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[1]["generation"], 2);
        assert_eq!(headers[1]["from_item"], 2);
        assert_eq!(headers[1]["items"], 1);
        assert_eq!(headers[1]["line_start"], 3);
        assert_eq!(headers[1]["line_end"], 4);
        assert_eq!(
            body.matches("first task").count(),
            1,
            "the first block must not be duplicated by the second"
        );
        assert!(body.contains("next task"));
        let index = std::fs::read_to_string(index_path(&path)).expect("index readable");
        let entries: Vec<serde_json::Value> = index
            .lines()
            .map(|line| serde_json::from_str(line).expect("index json"))
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["line_start"], 1);
        assert_eq!(entries[0]["line_end"], 2);
        assert_eq!(entries[1]["line_start"], 3);
        assert_eq!(entries[1]["line_end"], 4);
        assert_eq!(entries[1]["from_item"], 2);
        assert_eq!(entries[1]["items"], 1);
        let second_block_offset: usize = body.lines().take(2).map(|line| line.len() + 1).sum();
        assert_eq!(entries[1]["byte_start"], second_block_offset as u64);
        let ignore = path.parent().expect("parent").join(".gitignore");
        assert_eq!(std::fs::read_to_string(ignore).expect("ignore"), "*\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn write_record_captures_full_context_when_the_log_is_new() {
        let root = std::env::temp_dir().join(format!(
            "grok-compaction-handoff-new-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let items = vec![
            item("first task"),
            summary("This session is being continued from a previous conversation"),
            item("next task"),
        ];
        let path = write_record(&root, "sid", 2, "auto", &items)
            .await
            .expect("record writes");
        let body = std::fs::read_to_string(&path).expect("record readable");
        let header: serde_json::Value = body
            .lines()
            .next()
            .and_then(|line| serde_json::from_str(line).ok())
            .expect("header json");
        assert_eq!(header["from_item"], 0);
        assert_eq!(header["items"], 3);
        assert_eq!(header["line_start"], 1);
        assert_eq!(header["line_end"], 4);
        assert!(body.contains("first task"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn index_records_tools_and_user_message_lines() {
        let root = std::env::temp_dir().join(format!(
            "grok-compaction-handoff-index-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let items = vec![
            item("please fix the parser"),
            assistant_with_tool("run_terminal_command"),
            item("still broken"),
        ];
        let path = write_record(&root, "sid", 1, "manual", &items)
            .await
            .expect("record writes");
        let index = std::fs::read_to_string(index_path(&path)).expect("index readable");
        let entry: serde_json::Value =
            serde_json::from_str(index.lines().next().expect("index line")).expect("index json");
        assert_eq!(entry["tools"], serde_json::json!(["run_terminal_command"]));
        assert_eq!(entry["user_messages"][0]["line"], 2);
        assert_eq!(entry["user_messages"][1]["line"], 4);
        assert!(
            entry["user_messages"][0]["preview"]
                .as_str()
                .expect("preview")
                .contains("please fix the parser")
        );
        assert_eq!(entry["counts"]["user"], 2);
        assert_eq!(entry["counts"]["assistant"], 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
