//! Session-scoped read ledger and post-compaction file restore.
//!
//! Successful Read/Write/Edit results record their file in an in-memory ledger. After a
//! compaction summary replaces the conversation, the most recent files are re-read from disk
//! and re-injected into the compacted `<system-reminder>`. Because the restored text becomes
//! part of the compacted history, a cold replay never touches the disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use xai_grok_sampling_types::ConversationItem;
use xai_grok_tools::implementations::grok_build::read_file::extract_file_content_lines;
use xai_grok_tools::types::output::{ReadFileOutput, SearchReplaceOutput, ToolOutput};
use xai_grok_tools::types::resources::resolve_model_path;
use xai_grok_tools::types::template_renderer::TemplateRenderer;
use xai_grok_tools::types::tool::ToolKind;

use super::acp_session::SessionActor;

/// Most recent files considered for restoration after a compaction.
pub(crate) const MAX_RESTORE_FILES: usize = 5;
/// Per-file token cap for restored content; larger files only get a reference note.
pub(crate) const MAX_RESTORE_FILE_TOKENS: u64 = 5_000;
/// Total token cap across all restored files; a file that does not fit is dropped.
pub(crate) const MAX_RESTORE_TOTAL_TOKENS: u64 = 50_000;
/// Files larger than this become a reference note instead of restored content.
pub(crate) const MAX_RESTORE_BYTES: usize = 10 * 1024 * 1024;
/// Line cap for restore reads, matching the read tool's whole-file window bound.
pub(crate) const MAX_RESTORE_LINES: usize = 2_000;

/// The read tool's stub for a repeated read of an unchanged file. It points at an earlier
/// result that compaction may have summarized, so it does not count as preserving the file.
const UNCHANGED_READ_STUB: &str =
    "Wasted call — file unchanged since your last Read. Refer to that earlier tool_result instead.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadLedgerEntry {
    /// Normalized absolute path.
    pub path: PathBuf,
    /// Raw path text the model supplied, used for deny-rule matching as written.
    pub requested_path: Option<String>,
    pub read_at_ms: u64,
    pub content_hash: Option<String>,
    pub is_partial_view: bool,
    /// Monotonic write order; higher is newer.
    pub sequence: u64,
}

#[derive(Debug, Default)]
struct ReadLedgerInner {
    entries: HashMap<String, ReadLedgerEntry>,
    next_sequence: u64,
}

#[derive(Debug, Default)]
pub(crate) struct ReadLedger {
    inner: Mutex<ReadLedgerInner>,
}

impl ReadLedger {
    fn record(&self, mut entry: ReadLedgerEntry) {
        let mut inner = self.inner.lock();
        entry.sequence = inner.next_sequence;
        inner.next_sequence += 1;
        inner.entries.insert(path_key(&entry.path), entry);
    }

    /// Newest first. Path exclusions are applied by the caller before taking the newest five,
    /// so skipped or missing files still consume their slot.
    pub(crate) fn candidates_newest_first(&self) -> Vec<ReadLedgerEntry> {
        let inner = self.inner.lock();
        let mut entries: Vec<_> = inner.entries.values().cloned().collect();
        entries.sort_by(|a, b| b.sequence.cmp(&a.sequence));
        entries
    }

    /// Replace the ledger after a successful compaction with the entries that were actually
    /// restored (or referenced), dropping summarized entries.
    pub(crate) fn replace_with(&self, entries: Vec<ReadLedgerEntry>) {
        let mut inner = self.inner.lock();
        inner.entries.clear();
        for entry in entries {
            inner.entries.insert(path_key(&entry.path), entry);
        }
    }
}

/// Stable key for path comparisons (lexically normalized, forward slashes, case-folded on Windows).
pub(crate) fn path_key(path: &Path) -> String {
    let normalized = xai_grok_paths::normalize_lexically(path);
    let rendered = normalized.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        rendered.to_ascii_lowercase()
    } else {
        rendered
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{:x}", hasher.finalize())
}

fn raw_path_from_args(args: &serde_json::Value) -> Option<String> {
    let object = args.as_object()?;
    for key in ["target_file", "file_path", "filePath", "path"] {
        if let Some(serde_json::Value::String(path)) = object.get(key) {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn is_unchanged_read_stub(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed == UNCHANGED_READ_STUB || trimmed.contains("file unchanged since your last Read")
}

/// Paths that are never restored after compaction: VCS/memory internals, plan drafts,
/// instruction files, and the memory index.
pub(crate) fn should_skip_restore_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.contains("/.git/")
        || normalized.ends_with("/.git")
        || normalized.contains("/.codex/memories/")
        || normalized.contains("/docs/superpowers/plans/")
    {
        return true;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    xai_grok_config::compat::INSTRUCTION_FILENAMES.contains(&name) || name == "MEMORY.md"
}

pub(crate) fn select_restore_candidates(
    candidates: Vec<ReadLedgerEntry>,
    excluded: &HashSet<String>,
) -> Vec<ReadLedgerEntry> {
    candidates
        .into_iter()
        .filter(|entry| !should_skip_restore_path(&entry.path))
        .filter(|entry| !excluded.contains(&path_key(&entry.path)))
        .take(MAX_RESTORE_FILES)
        .collect()
}

/// Collect Read-tool paths already present in the retained conversation prefix so they are
/// not restored a second time. Failed reads and unchanged-stub results do not preserve content.
pub(crate) fn collect_preserved_read_paths(
    items: &[ConversationItem],
    cwd: &Path,
    display_cwd: Option<&Path>,
    is_read_tool: &impl Fn(&str) -> bool,
) -> HashSet<String> {
    let mut results: HashMap<&str, (&str, bool)> = HashMap::new();
    for item in items {
        if let ConversationItem::ToolResult(result) = item {
            results.insert(
                result.tool_call_id.as_str(),
                (result.content.as_ref(), result.is_error),
            );
        }
    }
    let mut paths = HashSet::new();
    for item in items {
        let ConversationItem::Assistant(assistant) = item else {
            continue;
        };
        for call in &assistant.tool_calls {
            if !is_read_tool(&call.name) {
                continue;
            }
            let call_id: &str = &call.id;
            let Some((content, is_error)) = results.get(call_id).copied() else {
                continue;
            };
            if is_error || is_unchanged_read_stub(content) {
                continue;
            }
            let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
                continue;
            };
            let Some(raw_path) = raw_path_from_args(&args) else {
                continue;
            };
            let resolved = resolve_model_path(cwd, display_cwd, &raw_path);
            paths.insert(path_key(&resolved));
        }
    }
    paths
}

/// Model-facing path for the restored Read call: workspace-relative when possible.
pub(crate) fn model_display_path(path: &Path, cwd: &Path) -> String {
    let relative = path
        .strip_prefix(cwd)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty());
    let target = relative.unwrap_or(path);
    target.to_string_lossy().replace('\\', "/")
}

#[derive(Debug)]
pub(crate) struct RenderedRestore {
    /// One section item: either the call+result pair or a reference note.
    pub text: String,
    pub tokens: u64,
    pub is_reference: bool,
    pub keep_in_ledger: bool,
}

fn reference_note(read_tool: &str, file_path: &Path) -> String {
    let display = file_path.to_string_lossy().replace('\\', "/");
    format!(
        "Note: {display} was read before the last conversation was summarized, \
         but the contents are too large to include. Use the {read_tool} tool if you need to access it."
    )
}

/// Render one file into the form re-injected after compaction.
///
/// The body uses the Read tool's own line-number formatting (`N→` on the first line and every
/// tenth). Files over the per-file token cap, over the line cap, or over the byte cap become a
/// reference note instead.
pub(crate) fn render_restored_file(
    read_tool: &str,
    path_param: &str,
    display_path: &str,
    file_path: &Path,
    bytes: &[u8],
) -> RenderedRestore {
    if bytes.len() > MAX_RESTORE_BYTES {
        let note = reference_note(read_tool, file_path);
        return RenderedRestore {
            tokens: xai_token_estimation::estimate_tokens(&note),
            text: note,
            is_reference: true,
            keep_in_ledger: false,
        };
    }
    let content = String::from_utf8_lossy(bytes);
    let (body, truncated) = if content.is_empty() {
        ("File is empty.".to_owned(), false)
    } else {
        let total_lines = content.matches('\n').count() + 1;
        if total_lines > MAX_RESTORE_LINES {
            (String::new(), true)
        } else {
            let extracted = extract_file_content_lines(
                content.as_ref(),
                None,
                Some(MAX_RESTORE_LINES),
                total_lines,
            );
            (extracted.content, false)
        }
    };
    let too_many_tokens = !content.is_empty()
        && xai_token_estimation::estimate_tokens(&body) > MAX_RESTORE_FILE_TOKENS;
    if truncated || too_many_tokens {
        let note = reference_note(read_tool, file_path);
        return RenderedRestore {
            tokens: xai_token_estimation::estimate_tokens(&note),
            text: note,
            is_reference: true,
            keep_in_ledger: true,
        };
    }
    let mut input = serde_json::Map::new();
    input.insert(
        path_param.to_owned(),
        serde_json::Value::String(display_path.to_owned()),
    );
    let call_line = format!(
        "Called the {read_tool} tool with the following input: {}",
        serde_json::Value::Object(input)
    );
    let result_text = format!("Result of calling the {read_tool} tool:\n{body}");
    let tokens = xai_token_estimation::estimate_tokens(&call_line)
        + xai_token_estimation::estimate_tokens(&result_text);
    RenderedRestore {
        text: format!("{call_line}\n{result_text}"),
        tokens,
        is_reference: false,
        keep_in_ledger: true,
    }
}

fn fits_total_budget(total_so_far: u64, file_tokens: u64, max_total: u64) -> bool {
    total_so_far.saturating_add(file_tokens) <= max_total
}

pub(crate) struct RestoredFiles {
    pub section: Option<String>,
    pub retained_entries: Vec<ReadLedgerEntry>,
}

impl Default for RestoredFiles {
    fn default() -> Self {
        Self {
            section: None,
            retained_entries: Vec::new(),
        }
    }
}

impl SessionActor {
    /// Record a successful Read/Write/Edit tool result in the session read ledger.
    pub(crate) fn record_read_ledger(&self, output: &ToolOutput, parsed_args: &serde_json::Value) {
        let requested_path = raw_path_from_args(parsed_args);
        let read_at_ms = now_ms();
        let (path, content_hash, is_partial_view) = match output {
            ToolOutput::ReadFile(ReadFileOutput::FileContent(content)) => {
                let partial = content.offset.is_some_and(|offset| offset > 1)
                    || content.limit.is_some()
                    || content.total_lines
                        > xai_grok_tools::implementations::grok_build::read_file::MAX_LINES_READ;
                (
                    xai_grok_paths::normalize_lexically(&content.absolute_path),
                    Some(sha256_hex(content.raw_output.as_bytes())),
                    partial,
                )
            }
            ToolOutput::SearchReplace(SearchReplaceOutput::EditsApplied(applied)) => {
                let hash = parsed_args
                    .get("content")
                    .and_then(|value| value.as_str())
                    .map(|content| sha256_hex(content.as_bytes()));
                (
                    xai_grok_paths::normalize_lexically(&applied.absolute_path),
                    hash,
                    false,
                )
            }
            _ => return,
        };
        self.compaction.read_ledger.record(ReadLedgerEntry {
            path,
            requested_path,
            read_at_ms,
            content_hash,
            is_partial_view,
            sequence: 0,
        });
    }

    /// Re-read the newest ledger files from disk and build the `## Restored Files` section.
    /// Call this only after the compaction summary succeeded; apply `retained_entries` to the
    /// ledger once the compacted history is committed.
    pub(crate) async fn build_restored_files_after_compaction(
        &self,
        conversation: &[ConversationItem],
        prefix_len: usize,
    ) -> RestoredFiles {
        let candidates = self.compaction.read_ledger.candidates_newest_first();
        if candidates.is_empty() {
            return RestoredFiles::default();
        }
        let cwd = PathBuf::from(self.session_info.cwd.as_str());
        let display_cwd = self
            .display_cwd
            .get()
            .map(|cwd| PathBuf::from(cwd.as_str()));
        let bridge = Arc::clone(self.agent.borrow().tool_bridge());
        let read_tool = bridge
            .tool_for_kind(ToolKind::Read)
            .await
            .unwrap_or_else(|| "read_file".to_owned());
        let path_param = {
            let toolset = bridge.toolset();
            let resources = toolset.resources.lock().await;
            let renderer = resources.get::<TemplateRenderer>();
            renderer
                .and_then(|renderer| renderer.param_for_kind(ToolKind::Read, "target_file"))
                .or_else(|| {
                    renderer
                        .and_then(|renderer| renderer.param_for_kind(ToolKind::Read, "file_path"))
                })
                .or_else(|| {
                    renderer
                        .and_then(|renderer| renderer.param_for_kind(ToolKind::Read, "filePath"))
                })
                .or_else(|| {
                    renderer.and_then(|renderer| renderer.param_for_kind(ToolKind::Read, "path"))
                })
                .unwrap_or("target_file")
                .to_owned()
        };
        let mut excluded: HashSet<String> = HashSet::new();
        let plan_path = {
            let guard = self.plan_mode.lock();
            guard.plan_file_path().to_path_buf()
        };
        excluded.insert(path_key(&plan_path));
        for path in bridge.agents_md_reminded_paths().await {
            excluded.insert(path_key(&path));
        }
        let prefix_len = prefix_len.min(conversation.len());
        if prefix_len > 0 {
            let bridge_for_kind = Arc::clone(&bridge);
            excluded.extend(collect_preserved_read_paths(
                &conversation[..prefix_len],
                &cwd,
                display_cwd.as_deref(),
                &|name| matches!(bridge_for_kind.tool_kind(name), Some(ToolKind::Read)),
            ));
        }
        let selected = select_restore_candidates(candidates, &excluded);
        let mut rendered_sections = Vec::new();
        let mut retained_entries = Vec::new();
        let mut total_tokens = 0u64;
        let restored_at_ms = now_ms();
        let mut skipped_denied = 0usize;
        let mut skipped_missing = 0usize;
        for mut entry in selected {
            let denied =
                self.permissions
                    .is_read_denied(entry.path.to_string_lossy().as_ref(), Some(cwd.as_path()))
                    || entry.requested_path.as_deref().is_some_and(|raw| {
                        self.permissions.is_read_denied(raw, Some(cwd.as_path()))
                    });
            if denied {
                skipped_denied += 1;
                tracing::debug!(
                    path = %entry.path.display(),
                    "compaction: skipping read-policy-denied file during restore"
                );
                continue;
            }
            let bytes = match self.tool_context.fs.try_read_file(&entry.path).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    skipped_missing += 1;
                    tracing::debug!(
                        path = %entry.path.display(),
                        "compaction: restored file is missing; skipping"
                    );
                    continue;
                }
                Err(error) => {
                    skipped_missing += 1;
                    tracing::debug!(
                        path = %entry.path.display(),
                        %error,
                        "compaction: failed to read restored file; skipping"
                    );
                    continue;
                }
            };
            let bytes_hash = (bytes.len() <= MAX_RESTORE_BYTES).then(|| sha256_hex(&bytes));
            tracing::debug!(
                path = %entry.path.display(),
                read_at_ms = entry.read_at_ms,
                was_partial_view = entry.is_partial_view,
                changed_since_read = entry
                    .content_hash
                    .as_deref()
                    .zip(bytes_hash.as_deref())
                    .is_some_and(|(recorded, current)| recorded != current),
                "compaction: read ledger file for restore"
            );
            let display_path = model_display_path(&entry.path, &cwd);
            let rendered =
                render_restored_file(&read_tool, &path_param, &display_path, &entry.path, &bytes);
            // A file that does not fit the total budget is dropped (no note); later smaller
            // files may still be restored.
            if !fits_total_budget(total_tokens, rendered.tokens, MAX_RESTORE_TOTAL_TOKENS) {
                continue;
            }
            total_tokens = total_tokens.saturating_add(rendered.tokens);
            rendered_sections.push(rendered.text);
            if rendered.keep_in_ledger {
                entry.content_hash = bytes_hash;
                entry.is_partial_view = rendered.is_reference;
                entry.read_at_ms = restored_at_ms;
                retained_entries.push(entry);
            }
        }
        tracing::info!(
            session_id = %self.session_info.id.0,
            considered = MAX_RESTORE_FILES,
            restored = retained_entries.len(),
            skipped_denied,
            skipped_missing,
            restored_tokens = total_tokens,
            "compaction: post-compaction file restore"
        );
        let section = (!rendered_sections.is_empty()).then(|| {
            format!(
                "## Restored Files\nThese files were read before the last conversation was summarized. Their current contents are restored below.\n{}",
                rendered_sections.join("\n\n")
            )
        });
        RestoredFiles {
            section,
            retained_entries,
        }
    }

    pub(crate) fn replace_read_ledger_after_compaction(&self, entries: Vec<ReadLedgerEntry>) {
        self.compaction.read_ledger.replace_with(entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, sequence: u64) -> ReadLedgerEntry {
        ReadLedgerEntry {
            path: PathBuf::from(path),
            requested_path: None,
            read_at_ms: sequence,
            content_hash: None,
            is_partial_view: false,
            sequence,
        }
    }

    #[test]
    fn candidates_are_newest_first_and_replace_clears_old_entries() {
        let ledger = ReadLedger::default();
        ledger.record(entry("/repo/a.rs", 0));
        ledger.record(entry("/repo/b.rs", 0));
        ledger.record(entry("/repo/c.rs", 0));
        let newest: Vec<_> = ledger
            .candidates_newest_first()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(
            newest,
            vec![
                PathBuf::from("/repo/c.rs"),
                PathBuf::from("/repo/b.rs"),
                PathBuf::from("/repo/a.rs"),
            ]
        );
        ledger.replace_with(vec![entry("/repo/b.rs", 1)]);
        assert_eq!(ledger.candidates_newest_first().len(), 1);
        ledger.record(entry("/repo/d.rs", 0));
        assert_eq!(
            ledger.candidates_newest_first()[0].path,
            PathBuf::from("/repo/d.rs")
        );
    }

    #[test]
    fn skips_vcs_memory_plan_and_instruction_paths() {
        assert!(should_skip_restore_path(Path::new("/repo/.git/config")));
        assert!(should_skip_restore_path(Path::new(
            "/home/u/.codex/memories/note.md"
        )));
        assert!(should_skip_restore_path(Path::new(
            "/repo/docs/superpowers/plans/plan.md"
        )));
        assert!(should_skip_restore_path(Path::new("/repo/AGENTS.md")));
        assert!(should_skip_restore_path(Path::new("/repo/sub/CLAUDE.md")));
        assert!(should_skip_restore_path(Path::new("/repo/MEMORY.md")));
        assert!(!should_skip_restore_path(Path::new("/repo/src/main.rs")));
        assert!(!should_skip_restore_path(Path::new("/repo/src/agents.md")));
    }

    #[test]
    fn excludes_preserved_reads_but_not_failed_or_unchanged_reads() {
        use xai_grok_sampling_types::ToolCall;

        let cwd = Path::new("/repo");
        let items = vec![
            ConversationItem::assistant_tool_calls(vec![
                ToolCall {
                    id: Arc::from("call-preserved"),
                    name: "read_file".into(),
                    arguments: Arc::from(r#"{"target_file":"src/kept.rs"}"#),
                },
                ToolCall {
                    id: Arc::from("call-failed"),
                    name: "read_file".into(),
                    arguments: Arc::from(r#"{"target_file":"src/failed.rs"}"#),
                },
                ToolCall {
                    id: Arc::from("call-unchanged"),
                    name: "read_file".into(),
                    arguments: Arc::from(r#"{"target_file":"src/unchanged.rs"}"#),
                },
                ToolCall {
                    id: Arc::from("call-edit"),
                    name: "search_replace".into(),
                    arguments: Arc::from(r#"{"file_path":"src/kept.rs"}"#),
                },
            ]),
            ConversationItem::tool_result_with_status("call-preserved", "1→content", false),
            ConversationItem::tool_result_with_status("call-failed", "not found", true),
            ConversationItem::tool_result_with_status("call-unchanged", UNCHANGED_READ_STUB, false),
        ];
        let paths = collect_preserved_read_paths(&items, cwd, None, &|name| name == "read_file");
        assert!(paths.contains(&path_key(Path::new("/repo/src/kept.rs"))));
        assert!(!paths.contains(&path_key(Path::new("/repo/src/failed.rs"))));
        assert!(!paths.contains(&path_key(Path::new("/repo/src/unchanged.rs"))));
    }

    #[test]
    fn selects_five_newest_after_path_exclusions() {
        let candidates = vec![
            entry("/repo/src/first.rs", 8),
            entry("/repo/AGENTS.md", 7),
            entry("/repo/.git/config", 6),
            entry("/repo/src/excluded.rs", 5),
            entry("/repo/src/second.rs", 4),
            entry("/repo/src/third.rs", 3),
            entry("/repo/src/fourth.rs", 2),
            entry("/repo/src/fifth.rs", 1),
            entry("/repo/src/sixth.rs", 0),
        ];
        let mut excluded = HashSet::new();
        excluded.insert(path_key(Path::new("/repo/src/excluded.rs")));
        let selected: Vec<_> = select_restore_candidates(candidates, &excluded)
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(
            selected,
            vec![
                PathBuf::from("/repo/src/first.rs"),
                PathBuf::from("/repo/src/second.rs"),
                PathBuf::from("/repo/src/third.rs"),
                PathBuf::from("/repo/src/fourth.rs"),
                PathBuf::from("/repo/src/fifth.rs"),
            ]
        );
    }

    #[test]
    fn renders_body_with_read_tool_format_and_relative_path() {
        let rendered = render_restored_file(
            "read_file",
            "target_file",
            "src/foo.rs",
            Path::new("/repo/src/foo.rs"),
            b"alpha\nbeta\n",
        );
        assert!(!rendered.is_reference);
        assert!(rendered.keep_in_ledger);
        assert!(rendered.text.contains(
            "Called the read_file tool with the following input: {\"target_file\":\"src/foo.rs\"}"
        ));
        assert!(
            rendered
                .text
                .contains("Result of calling the read_file tool:\n1→alpha")
        );
        assert!(rendered.tokens > 0);
    }

    #[test]
    fn renders_empty_file_as_empty_message() {
        let rendered = render_restored_file(
            "read_file",
            "target_file",
            "empty.txt",
            Path::new("/repo/empty.txt"),
            b"",
        );
        assert!(
            rendered
                .text
                .contains("Result of calling the read_file tool:\nFile is empty.")
        );
        assert!(rendered.keep_in_ledger);
    }

    #[test]
    fn references_files_over_line_and_token_caps() {
        let mut many_lines = String::new();
        for line in 0..(MAX_RESTORE_LINES + 1) {
            many_lines.push_str(&format!("line {line}\n"));
        }
        let by_lines = render_restored_file(
            "read_file",
            "target_file",
            "many.txt",
            Path::new("/repo/many.txt"),
            many_lines.as_bytes(),
        );
        assert!(by_lines.is_reference);
        assert!(by_lines.keep_in_ledger);
        assert!(
            by_lines
                .text
                .starts_with("Note: /repo/many.txt was read before")
        );
        assert!(by_lines.text.contains("Use the read_file tool"));

        let big = "x".repeat(usize::try_from(MAX_RESTORE_FILE_TOKENS).unwrap() * 4 + 64);
        let by_tokens = render_restored_file(
            "read_file",
            "target_file",
            "big.txt",
            Path::new("/repo/big.txt"),
            big.as_bytes(),
        );
        assert!(by_tokens.is_reference);
        assert!(by_tokens.keep_in_ledger);
        assert!(
            by_tokens
                .text
                .starts_with("Note: /repo/big.txt was read before")
        );
    }

    #[test]
    fn files_over_byte_cap_are_referenced_without_ledger_entry() {
        let oversized = vec![b'a'; MAX_RESTORE_BYTES + 1];
        let rendered = render_restored_file(
            "read_file",
            "target_file",
            "huge.bin",
            Path::new("/repo/huge.bin"),
            &oversized,
        );
        assert!(rendered.is_reference);
        assert!(!rendered.keep_in_ledger);
        assert!(
            rendered
                .text
                .starts_with("Note: /repo/huge.bin was read before")
        );
    }

    #[test]
    fn total_budget_drops_only_the_file_that_does_not_fit() {
        assert!(fits_total_budget(
            0,
            MAX_RESTORE_FILE_TOKENS,
            MAX_RESTORE_TOTAL_TOKENS
        ));
        assert!(!fits_total_budget(
            MAX_RESTORE_TOTAL_TOKENS - 1,
            MAX_RESTORE_FILE_TOKENS,
            MAX_RESTORE_TOTAL_TOKENS
        ));
        assert!(fits_total_budget(
            MAX_RESTORE_TOTAL_TOKENS - 1,
            1,
            MAX_RESTORE_TOTAL_TOKENS
        ));
    }

    #[test]
    fn display_path_prefers_relative_and_keeps_forward_slashes() {
        assert_eq!(
            model_display_path(Path::new("/repo/src/foo.rs"), Path::new("/repo")),
            "src/foo.rs"
        );
        let outside = model_display_path(Path::new("/other/foo.rs"), Path::new("/repo"));
        assert!(outside.ends_with("other/foo.rs"));
    }
}
