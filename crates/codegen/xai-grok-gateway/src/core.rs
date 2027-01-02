use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::types::*;

// ── small helpers ───────────────────────────────────────────────────────────

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s.to_string(),
    }
}

pub(crate) fn preview_chars(s: &str, max_chars: usize) -> String {
    truncate_chars(s, max_chars)
}

pub(crate) fn short_preview(s: &str, max_chars: usize) -> String {
    let mut out = truncate_chars(s.trim(), max_chars);
    if s.trim().chars().count() > max_chars {
        out.push('…');
    }
    out
}

pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

fn split_text_chunks(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        current.push(ch);
        count += 1;
        if count >= max_chars {
            out.push(std::mem::take(&mut current));
            count = 0;
        }
    }
    if !current.is_empty() || out.is_empty() {
        out.push(current);
    }
    out
}

fn canonical_write(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            if let Ok(encoded) = serde_json::to_string(s) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_write(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Ok(encoded) = serde_json::to_string(key) {
                    out.push_str(&encoded);
                }
                out.push(':');
                canonical_write(&map[key], out);
            }
            out.push('}');
        }
    }
}

pub(crate) fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    canonical_write(value, &mut out);
    out
}

/// Stable digest for command idempotency. The key itself and the caller identity are
/// excluded so retries from another connection still coalesce.
pub(crate) fn command_digest(method: &str, params: &Value) -> String {
    let mut cleaned = params.clone();
    if let Value::Object(map) = &mut cleaned {
        for key in ["command_id", "commandId", "client_id", "clientId"] {
            map.remove(key);
        }
    }
    let canonical = canonical_json(&cleaned);
    sha256_hex(format!("{method}\n{canonical}").as_bytes())
}

// ── event log ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct StoredEvent {
    envelope: EventEnvelope,
    bytes: usize,
}

#[derive(Debug)]
pub(crate) struct EventLog {
    epoch: String,
    next_seq: u64,
    events: VecDeque<StoredEvent>,
    bytes: usize,
}

impl EventLog {
    fn new(epoch: String) -> Self {
        Self {
            epoch,
            next_seq: 1,
            events: VecDeque::new(),
            bytes: 0,
        }
    }

    pub(crate) fn epoch(&self) -> &str {
        &self.epoch
    }

    pub(crate) fn latest_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    pub(crate) fn oldest_seq(&self) -> u64 {
        self.events
            .front()
            .map(|e| e.envelope.seq)
            .unwrap_or(self.next_seq)
    }

    fn push(
        &mut self,
        ts_ms: i64,
        kind: &str,
        category: EventCategory,
        session_id: Option<String>,
        owner_client_id: Option<String>,
        payload: Value,
    ) -> EventEnvelope {
        let seq = self.next_seq;
        self.next_seq += 1;
        let envelope = EventEnvelope {
            event_id: format!("{}-{}", self.epoch, seq),
            seq,
            log_epoch: self.epoch.clone(),
            ts_ms,
            kind: kind.to_string(),
            category,
            session_id,
            owner_client_id,
            payload,
        };
        let bytes = serde_json::to_vec(&envelope)
            .map(|v| v.len())
            .unwrap_or(0)
            + 32;
        self.events.push_back(StoredEvent {
            envelope: envelope.clone(),
            bytes,
        });
        self.bytes = self.bytes.saturating_add(bytes);
        while self.events.len() > REPLAY_MAX_EVENTS || self.bytes > REPLAY_MAX_BYTES {
            if self.events.len() <= 1 {
                break;
            }
            if let Some(old) = self.events.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.bytes);
            }
        }
        envelope
    }

    /// Returns events strictly after `cursor`. An error string is a resync reason.
    fn fetch_after(&self, cursor: u64) -> Result<Vec<EventEnvelope>, &'static str> {
        let latest = self.latest_seq();
        if cursor > latest {
            return Err("cursor_ahead");
        }
        if cursor == latest {
            return Ok(Vec::new());
        }
        let first_needed = cursor.saturating_add(1);
        match self.events.front() {
            Some(front) if front.envelope.seq <= first_needed => {}
            _ => return Err("buffer_overflow"),
        }
        Ok(self
            .events
            .iter()
            .filter(|e| e.envelope.seq > cursor)
            .map(|e| e.envelope.clone())
            .collect())
    }
}

// ── refs ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct RefRecord {
    meta: RefMeta,
    content: String,
    last_access: u64,
}

#[derive(Debug)]
pub(crate) struct RefStore {
    records: HashMap<String, RefRecord>,
    clock: u64,
    total_bytes: usize,
}

impl RefStore {
    fn new() -> Self {
        Self {
            records: HashMap::new(),
            clock: 0,
            total_bytes: 0,
        }
    }

    fn get_or_create(
        &mut self,
        session_id: &str,
        entry_id: &str,
        field: &str,
        content: &str,
    ) -> Option<RefMeta> {
        if content.len() > MAX_REF_BYTES {
            return None;
        }
        let content_hash = sha256_hex(content.as_bytes());
        let key = format!("{session_id}\0{entry_id}\0{field}\0{content_hash}");
        let ref_id = format!("r-{}", &sha256_hex(key.as_bytes())[..16]);
        self.clock = self.clock.saturating_add(1);
        if let Some(record) = self.records.get_mut(&ref_id) {
            record.last_access = self.clock;
            return Some(record.meta.clone());
        }
        let preview = truncate_chars(content, REF_PREVIEW_CHARS);
        let meta = RefMeta {
            ref_id: ref_id.clone(),
            field: field.to_string(),
            entry_id: entry_id.to_string(),
            hash: content_hash,
            size_bytes: content.len(),
            preview_bytes: preview.len(),
            preview,
        };
        let len = content.len();
        self.records.insert(
            ref_id,
            RefRecord {
                meta: meta.clone(),
                content: content.to_string(),
                last_access: self.clock,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.evict_if_needed();
        Some(meta)
    }

    fn evict_if_needed(&mut self) {
        while self.records.len() > MAX_REFS || self.total_bytes > MAX_REF_STORE_BYTES {
            let oldest = self
                .records
                .iter()
                .min_by_key(|(_, r)| r.last_access)
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else { break };
            if let Some(record) = self.records.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(record.content.len());
            }
        }
    }

    fn read_chunk(
        &mut self,
        ref_id: &str,
        expected_hash: Option<&str>,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Value, ApiError> {
        let (meta, content) = {
            let Some(record) = self.records.get_mut(ref_id) else {
                return Err(ApiError::not_found("REF_GONE", "ref is no longer available"));
            };
            self.clock = self.clock.saturating_add(1);
            record.last_access = self.clock;
            (record.meta.clone(), record.content.clone())
        };
        if let Some(expected) = expected_hash {
            if expected != meta.hash {
                return Err(ApiError::new("REF_HASH_MISMATCH", "ref hash does not match")
                    .with_data(json!({ "ref_id": ref_id, "expected": expected, "actual": meta.hash })));
            }
        }
        let total = content.len();
        let start = offset.unwrap_or(0);
        if start > total || !content.is_char_boundary(start) {
            return Err(ApiError::invalid("offset is not a valid character boundary"));
        }
        let max_bytes = limit
            .unwrap_or(REF_CHUNK_BYTES)
            .clamp(1, REF_CHUNK_BYTES);
        let mut end = (start + max_bytes).min(total);
        while end > start && !content.is_char_boundary(end) {
            end -= 1;
        }
        if end == start && start < total {
            // A single codepoint cannot exceed the chunk cap; advance to the next boundary.
            end = content[start..]
                .char_indices()
                .nth(1)
                .map(|(idx, _)| start + idx)
                .unwrap_or(total);
        }
        let chunk = content[start..end].to_string();
        let complete = end >= total;
        Ok(json!({
            "ref_id": meta.ref_id,
            "field": meta.field,
            "entry_id": meta.entry_id,
            "hash": meta.hash,
            "size_bytes": meta.size_bytes,
            "offset": start,
            "next_offset": if complete { Value::Null } else { json!(end) },
            "complete": complete,
            "content": chunk,
        }))
    }
}

// ── command ledger ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct LedgerEntry {
    method: String,
    digest: String,
    result: Value,
    created_at_ms: i64,
    record_seq: u64,
}

#[derive(Debug)]
pub(crate) enum LedgerLookup {
    Miss,
    Hit { method: String, result: Value },
    Mismatch { existing_method: String, existing_digest: String },
}

#[derive(Debug)]
pub(crate) struct CommandLedger {
    entries: HashMap<String, LedgerEntry>,
    order: VecDeque<String>,
    record_seq: u64,
    evicted_count: u64,
    eviction_horizon: Option<u64>,
}

impl CommandLedger {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            record_seq: 0,
            evicted_count: 0,
            eviction_horizon: None,
        }
    }

    pub(crate) fn lookup(&self, command_id: &str, digest: &str) -> LedgerLookup {
        match self.entries.get(command_id) {
            None => LedgerLookup::Miss,
            Some(entry) if entry.digest == digest => LedgerLookup::Hit {
                method: entry.method.clone(),
                result: entry.result.clone(),
            },
            Some(entry) => LedgerLookup::Mismatch {
                existing_method: entry.method.clone(),
                existing_digest: entry.digest.clone(),
            },
        }
    }

    pub(crate) fn record(
        &mut self,
        command_id: &str,
        method: &str,
        digest: &str,
        result: Value,
        now: i64,
    ) -> CommandLedgerInfo {
        self.record_seq = self.record_seq.saturating_add(1);
        let record_seq = self.record_seq;
        self.entries.insert(
            command_id.to_string(),
            LedgerEntry {
                method: method.to_string(),
                digest: digest.to_string(),
                result,
                created_at_ms: now,
                record_seq,
            },
        );
        self.order.push_back(command_id.to_string());
        while self.order.len() > LEDGER_CAPACITY {
            if let Some(old_id) = self.order.pop_front() {
                if let Some(old) = self.entries.remove(&old_id) {
                    self.evicted_count = self.evicted_count.saturating_add(1);
                    self.eviction_horizon = Some(old.record_seq);
                }
            }
        }
        self.info()
    }

    pub(crate) fn info(&self) -> CommandLedgerInfo {
        CommandLedgerInfo {
            capacity: LEDGER_CAPACITY,
            size: self.entries.len(),
            evicted_count: self.evicted_count,
            eviction_horizon: self.eviction_horizon,
            degraded: self.evicted_count > 0,
        }
    }

    fn query(&self, ids: &[String]) -> Value {
        let entries: Vec<Value> = ids
            .iter()
            .map(|id| match self.entries.get(id) {
                Some(entry) => json!({
                    "command_id": id,
                    "found": true,
                    "method": entry.method,
                    "digest": entry.digest,
                    "result": entry.result,
                    "created_at_ms": entry.created_at_ms,
                }),
                None => json!({
                    "command_id": id,
                    "found": false,
                }),
            })
            .collect();
        json!({ "ledger": self.info(), "entries": entries })
    }
}

// ── core state ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    User,
    Assistant,
    Thinking,
    Tool,
}

impl EntryKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Thinking => "thinking",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ToolState {
    pub tool_call_id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub input: Option<Value>,
    pub output: String,
    pub output_capture_truncated: bool,
    pub locations: Vec<Value>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct StoredEntry {
    pub id: String,
    pub seq: u64,
    pub turn_id: Option<String>,
    pub kind: EntryKind,
    pub text: String,
    pub tool: Option<ToolState>,
    pub created_at_ms: i64,
    pub settled: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TurnHint {
    pub stop_reason: Option<String>,
    pub agent_result: Option<String>,
    pub error_kind: Option<String>,
    pub usage: Option<Value>,
    pub elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct ActiveTurn {
    pub turn_id: String,
    pub outbox_id: String,
    pub started_at_ms: i64,
    pub cancel_requested: bool,
    pub hint: TurnHint,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionState {
    pub id: String,
    pub title: String,
    pub title_is_manual: bool,
    pub cwd: String,
    pub workspace: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub online: bool,
    pub archived: bool,
    pub pinned: bool,
    pub status: SessionStatus,
    pub column: BoardColumn,
    pub attention_rank: u8,
    pub attention_reasons: Vec<String>,
    pub in_flight: bool,
    pub pending_count: usize,
    pub queue_len: usize,
    pub active_turn: Option<ActiveTurn>,
    pub last_turn_summary: Option<String>,
    pub last_turn_outcome: Option<String>,
    pub last_error: Option<String>,
    pub model: Option<String>,
    pub turn_epoch: u64,
    pub entries: Vec<StoredEntry>,
    pub tool_entry_by_call: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub(crate) struct OutboxRecord {
    pub id: String,
    pub turn_id: String,
    pub session_id: String,
    pub command_id: String,
    pub client_id: String,
    pub text: String,
    pub text_preview: String,
    pub text_bytes: usize,
    pub state: OutboxState,
    pub delivery: OutboxDelivery,
    pub steered: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub sent_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub accepted_seq: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct DispatchTurn {
    pub session_id: String,
    pub turn_id: String,
    pub outbox_id: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SubmitResult {
    pub turn_id: String,
    pub outbox_id: String,
    pub accepted_seq: u64,
    pub state: OutboxState,
    pub turn_epoch: u64,
    pub dispatch: Option<DispatchTurn>,
}

impl SubmitResult {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "turn_id": self.turn_id,
            "outbox_id": self.outbox_id,
            "accepted_seq": self.accepted_seq,
            "state": self.state,
            "turn_epoch": self.turn_epoch,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FinishTurnOutcome {
    pub status: String,
    pub event_seq: u64,
    pub dispatch_next: Option<DispatchTurn>,
}

#[derive(Debug, Clone)]
pub(crate) enum SteerPrep {
    Existing {
        session_id: String,
        active_turn_id: String,
        outbox_id: String,
    },
    NewTurn {
        submit: SubmitResult,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum RunNowPlan {
    Interject {
        session_id: String,
        active_turn_id: String,
        outbox_id: String,
        text: String,
    },
    Dispatched {
        outbox_id: String,
        turn_id: String,
        dispatch: Option<DispatchTurn>,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum RunAllPlan {
    Interject {
        session_id: String,
        active_turn_id: String,
        outbox_ids: Vec<String>,
        text: String,
    },
    Dispatched {
        dispatch: Option<DispatchTurn>,
    },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ToolUpdateInput {
    pub session_id: String,
    pub tool_call_id: String,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub input: Option<Value>,
    pub output_text: Option<String>,
    pub locations: Option<Vec<Value>>,
}

#[derive(Debug, Clone)]
pub(crate) struct SteerDone {
    pub outbox_id: String,
    pub turn_id: String,
    pub accepted_seq: u64,
    pub state: OutboxState,
    pub steered: bool,
}

impl SteerDone {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "outbox_id": self.outbox_id,
            "turn_id": self.turn_id,
            "accepted_seq": self.accepted_seq,
            "state": self.state,
            "steered": self.steered,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ReverseReply {
    pub request_id: Value,
    pub result: Value,
}

#[derive(Debug, Clone)]
pub(crate) struct InteractionDraft {
    pub session_id: String,
    pub tool_call_id: String,
    pub kind: InteractionKind,
    pub title: String,
    pub summary: String,
    pub detail: Option<String>,
    pub options: Vec<InteractionOption>,
    pub questions: Vec<QuestionView>,
    pub mode: Option<String>,
    pub plan_content: Option<String>,
    pub plan_truncated: bool,
    pub elicitation: Option<ElicitationView>,
    pub request_id: Option<Value>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct RespondInput {
    pub option_id: Option<String>,
    pub decision: Option<String>,
    pub turn_epoch: Option<u64>,
    pub answers: Option<Value>,
    pub annotations: Option<Value>,
    pub feedback: Option<String>,
    pub content: Option<Value>,
    pub client_id: String,
    pub command_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct RespondResult {
    pub interaction_id: String,
    pub approval_id: String,
    pub session_id: String,
    pub kind: InteractionKind,
    pub status: InteractionStatus,
    pub option_id: Option<String>,
    pub resolved_by: Option<String>,
    pub resolved_at_ms: i64,
    pub accepted_seq: u64,
}

impl RespondResult {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "interaction_id": self.interaction_id,
            "approval_id": self.approval_id,
            "session_id": self.session_id,
            "kind": self.kind,
            "status": self.status,
            "option_id": self.option_id,
            "resolved_by": self.resolved_by,
            "resolved_at_ms": self.resolved_at_ms,
            "accepted_seq": self.accepted_seq,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PromptOutcome {
    Completed { stop_reason: String, usage: Option<Value> },
    Failed(String),
}

pub(crate) struct CoreState {
    pub log: EventLog,
    pub sessions: BTreeMap<String, SessionState>,
    pub outbox: HashMap<String, OutboxRecord>,
    pub outbox_order: Vec<String>,
    pub inbox: HashMap<String, InboxItem>,
    pub interactions: HashMap<String, Interaction>,
    settled_order: VecDeque<String>,
    pub refs: RefStore,
    pub ledger: CommandLedger,
    pub outgoing_replies: Vec<ReverseReply>,
    pub sessions_rev: u64,
    pub inbox_rev: u64,
    pub outbox_rev: u64,
    local_counter: u64,
    pub agent_alive: bool,
    pub agent_info: Option<Value>,
    pub events_tx: Option<tokio::sync::broadcast::Sender<EventEnvelope>>,
}

impl CoreState {
    pub(crate) fn new(log_epoch: String) -> Self {
        Self {
            log: EventLog::new(log_epoch),
            sessions: BTreeMap::new(),
            outbox: HashMap::new(),
            outbox_order: Vec::new(),
            inbox: HashMap::new(),
            interactions: HashMap::new(),
            settled_order: VecDeque::new(),
            refs: RefStore::new(),
            ledger: CommandLedger::new(),
            outgoing_replies: Vec::new(),
            sessions_rev: 0,
            inbox_rev: 0,
            outbox_rev: 0,
            local_counter: 0,
            agent_alive: true,
            agent_info: None,
            events_tx: None,
        }
    }

    pub(crate) fn set_event_tx(&mut self, tx: tokio::sync::broadcast::Sender<EventEnvelope>) {
        self.events_tx = Some(tx);
    }

    pub(crate) fn log_epoch(&self) -> &str {
        self.log.epoch()
    }

    pub(crate) fn latest_seq(&self) -> u64 {
        self.log.latest_seq()
    }

    pub(crate) fn drain_replies(&mut self) -> Vec<ReverseReply> {
        std::mem::take(&mut self.outgoing_replies)
    }

    fn next_local_id(&mut self, prefix: &str) -> String {
        self.local_counter = self.local_counter.saturating_add(1);
        format!("{prefix}-{}", self.local_counter)
    }

    fn emit(
        &mut self,
        kind: &str,
        category: EventCategory,
        session_id: Option<&str>,
        payload: Value,
    ) -> u64 {
        self.emit_with_owner(kind, category, session_id, None, payload)
            .seq
    }

    fn emit_with_owner(
        &mut self,
        kind: &str,
        category: EventCategory,
        session_id: Option<&str>,
        owner_client_id: Option<String>,
        payload: Value,
    ) -> EventEnvelope {
        let envelope = self.log.push(
            now_ms(),
            kind,
            category,
            session_id.map(|s| s.to_string()),
            owner_client_id,
            payload,
        );
        if let Some(tx) = &self.events_tx {
            let _ = tx.send(envelope.clone());
        }
        envelope
    }

    // ── sessions ────────────────────────────────────────────────────────────

    fn compute_session_projection(&self, session: &SessionState) -> (SessionStatus, BoardColumn, u8, Vec<String>, bool) {
        let pending: Vec<&Interaction> = self
            .interactions
            .values()
            .filter(|i| i.session_id == session.id && i.status == InteractionStatus::Pending)
            .collect();
        let has_approval = pending.iter().any(|i| {
            matches!(
                i.kind,
                InteractionKind::Permission | InteractionKind::PlanApproval
            )
        });
        let has_question = pending
            .iter()
            .any(|i| matches!(i.kind, InteractionKind::Question | InteractionKind::Elicitation));
        let active = session.active_turn.is_some();
        let queued = self
            .outbox
            .values()
            .filter(|o| o.session_id == session.id && o.state == OutboxState::Queued)
            .count();
        let failed = session.last_turn_outcome.as_deref() == Some("failed");

        let (status, column, rank, reasons) = if !session.online {
            (
                SessionStatus::Offline,
                BoardColumn::Failed,
                2,
                vec!["offline".to_string()],
            )
        } else if has_approval {
            (
                SessionStatus::WaitingApproval,
                BoardColumn::NeedsYou,
                0,
                vec!["approval".to_string()],
            )
        } else if has_question {
            (
                SessionStatus::WaitingInput,
                BoardColumn::NeedsYou,
                1,
                vec!["input".to_string()],
            )
        } else if active {
            (
                SessionStatus::Running,
                BoardColumn::Running,
                3,
                vec!["running".to_string()],
            )
        } else if queued > 0 {
            (
                SessionStatus::Queued,
                BoardColumn::Queued,
                4,
                vec!["queued".to_string()],
            )
        } else if failed {
            (
                SessionStatus::Error,
                BoardColumn::Failed,
                2,
                vec!["failed".to_string()],
            )
        } else if session.last_turn_outcome.as_deref() == Some("done") {
            (
                SessionStatus::Idle,
                BoardColumn::Done,
                5,
                vec!["completed".to_string()],
            )
        } else {
            (
                SessionStatus::Idle,
                BoardColumn::Done,
                6,
                vec!["idle".to_string()],
            )
        };
        (status, column, rank, reasons, active)
    }

    fn make_summary(&self, session: &SessionState) -> SessionSummary {
        SessionSummary {
            session_id: session.id.clone(),
            title: session.title.clone(),
            cwd: session.cwd.clone(),
            workspace: session.workspace.clone(),
            created_at_ms: session.created_at_ms,
            updated_at_ms: session.updated_at_ms,
            rev: self.sessions_rev,
            status: session.status,
            column: session.column,
            attention_rank: session.attention_rank,
            attention_reasons: session.attention_reasons.clone(),
            in_flight: session.in_flight,
            pending_count: session.pending_count,
            queue_len: session.queue_len,
            active_turn_id: session.active_turn.as_ref().map(|t| t.turn_id.clone()),
            active_outbox_id: session.active_turn.as_ref().map(|t| t.outbox_id.clone()),
            cancelling: session
                .active_turn
                .as_ref()
                .map(|t| t.cancel_requested)
                .unwrap_or(false),
            last_turn_summary: session.last_turn_summary.clone(),
            last_turn_outcome: session.last_turn_outcome.clone(),
            last_error: session.last_error.clone(),
            model: session.model.clone(),
            online: session.online,
            archived: session.archived,
            pinned: session.pinned,
        }
    }

    pub(crate) fn refresh_session(&mut self, session_id: &str, now: i64) -> Option<SessionSummary> {
        let session = self.sessions.get(session_id)?;
        let pending_count = self
            .interactions
            .values()
            .filter(|i| i.session_id == session_id && i.status == InteractionStatus::Pending)
            .count();
        let queue_len = self
            .outbox
            .values()
            .filter(|o| o.session_id == session_id && o.state == OutboxState::Queued)
            .count();
        let (status, column, rank, reasons, in_flight) =
            self.compute_session_projection(session);
        {
            let session = self.sessions.get_mut(session_id)?;
            session.pending_count = pending_count;
            session.queue_len = queue_len;
            session.status = status;
            session.column = column;
            session.attention_rank = rank;
            session.attention_reasons = reasons;
            session.in_flight = in_flight;
            session.updated_at_ms = now;
        }
        self.sessions_rev = self.sessions_rev.saturating_add(1);
        let session = self.sessions.get(session_id)?;
        let summary = self.make_summary(session);
        let payload = json!({
            "rev": self.sessions_rev,
            "upserted": [summary.clone()],
            "removed": [],
        });
        self.emit(
            "sessions.updated",
            EventCategory::Control,
            None,
            payload,
        );
        Some(summary)
    }

    pub(crate) fn register_session(
        &mut self,
        id: &str,
        title: &str,
        cwd: &str,
        now: i64,
    ) -> Result<SessionSummary, ApiError> {
        if self.sessions.contains_key(id) {
            return Err(ApiError::conflict(
                "SESSION_EXISTS",
                "a session with this id already exists",
            ));
        }
        let session = SessionState {
            id: id.to_string(),
            title: title.to_string(),
            title_is_manual: !title.trim().is_empty() && title != "新会话",
            cwd: cwd.to_string(),
            workspace: cwd.to_string(),
            created_at_ms: now,
            updated_at_ms: now,
            online: self.agent_alive,
            archived: false,
            pinned: false,
            status: SessionStatus::Idle,
            column: BoardColumn::Done,
            attention_rank: 6,
            attention_reasons: vec!["idle".to_string()],
            in_flight: false,
            pending_count: 0,
            queue_len: 0,
            active_turn: None,
            last_turn_summary: None,
            last_turn_outcome: None,
            last_error: None,
            model: None,
            turn_epoch: 0,
            entries: Vec::new(),
            tool_entry_by_call: HashMap::new(),
        };
        self.sessions.insert(id.to_string(), session);
        self.refresh_session(id, now)
            .ok_or_else(|| ApiError::internal("session registration failed"))
    }

    pub(crate) fn session_summary(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.get(id).map(|s| self.make_summary(s))
    }

    pub(crate) fn rename_session(
        &mut self,
        session_id: &str,
        title: &str,
        expected_version: Option<u64>,
        now: i64,
    ) -> Result<SessionSummary, ApiError> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 120 {
            return Err(ApiError::invalid("title must be 1..=120 characters"));
        }
        if let Some(expected) = expected_version {
            let current = self
                .sessions
                .get(session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            let _ = current;
            if expected != self.sessions_rev {
                return Err(ApiError::conflict(
                    "STALE_REVISION",
                    "session index revision is stale",
                )
                .with_data(json!({ "current_rev": self.sessions_rev })));
            }
        }
        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
        session.title = title.to_string();
        session.title_is_manual = true;
        self.refresh_session(session_id, now)
            .ok_or_else(|| ApiError::internal("session update failed"))
    }

    pub(crate) fn set_agent_title(&mut self, session_id: &str, title: &str, now: i64) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        let changed = match self.sessions.get_mut(session_id) {
            Some(session) if !session.title_is_manual && session.title != title => {
                session.title = short_preview(title, 120);
                true
            }
            _ => false,
        };
        if changed {
            let _ = self.refresh_session(session_id, now);
        }
        changed
    }

    pub(crate) fn set_last_turn_summary(&mut self, session_id: &str, summary: &str, now: i64) {
        let changed = match self.sessions.get_mut(session_id) {
            Some(session) => {
                let next = short_preview(summary, 200);
                if session.last_turn_summary.as_deref() != Some(next.as_str()) {
                    session.last_turn_summary = Some(next);
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        if changed {
            let _ = self.refresh_session(session_id, now);
        }
    }

    pub(crate) fn set_model(&mut self, session_id: &str, model: Option<String>) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.model = model;
        }
    }

    pub(crate) fn list_summaries(&self) -> Vec<SessionSummary> {
        let mut rows: Vec<SessionSummary> = self
            .sessions
            .values()
            .map(|s| {
                let mut summary = self.make_summary(s);
                summary.rev = self.sessions_rev;
                summary
            })
            .collect();
        rows.sort_by(|a, b| {
            a.attention_rank
                .cmp(&b.attention_rank)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        rows
    }

    pub(crate) fn workspace_counts(&self) -> Vec<WorkspaceCounts> {
        let mut map: BTreeMap<String, WorkspaceCounts> = BTreeMap::new();
        for session in self.sessions.values() {
            if session.archived {
                continue;
            }
            let entry = map
                .entry(session.workspace.clone())
                .or_insert_with(|| WorkspaceCounts {
                    workspace: session.workspace.clone(),
                    waiting: 0,
                    in_flight: 0,
                    total: 0,
                });
            entry.total += 1;
            if matches!(
                session.status,
                SessionStatus::WaitingApproval | SessionStatus::WaitingInput
            ) {
                entry.waiting += 1;
            }
            if session.in_flight {
                entry.in_flight += 1;
            }
        }
        map.into_values().collect()
    }

    pub(crate) fn sessions_query_value(&self) -> Value {
        json!({
            "rev": self.sessions_rev,
            "log_epoch": self.log_epoch(),
            "sessions": self.list_summaries(),
            "workspaces": self.workspace_counts(),
        })
    }

    // ── outbox helpers ──────────────────────────────────────────────────────

    pub(crate) fn make_outbox_item(&self, record: &OutboxRecord) -> OutboxItem {
        let active = self
            .sessions
            .get(&record.session_id)
            .map(|s| s.active_turn.is_some())
            .unwrap_or(false);
        let session_title = self
            .sessions
            .get(&record.session_id)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "(deleted session)".to_string());
        OutboxItem {
            id: record.id.clone(),
            turn_id: record.turn_id.clone(),
            session_id: record.session_id.clone(),
            session_title,
            command_id: record.command_id.clone(),
            client_id: record.client_id.clone(),
            text_preview: record.text_preview.clone(),
            text_bytes: record.text_bytes,
            state: record.state,
            delivery: record.delivery,
            steered: record.steered,
            can_steer: record.state == OutboxState::Queued && active,
            created_at_ms: record.created_at_ms,
            updated_at_ms: record.updated_at_ms,
            sent_at_ms: record.sent_at_ms,
            completed_at_ms: record.completed_at_ms,
            accepted_seq: record.accepted_seq,
            error: record.error.clone(),
        }
    }

    fn emit_outbox_updated(&mut self, outbox_id: &str) -> Option<u64> {
        let record = self.outbox.get(outbox_id)?;
        let item = self.make_outbox_item(record);
        self.outbox_rev = self.outbox_rev.saturating_add(1);
        let rev = self.outbox_rev;
        let seq = self.emit(
            "outbox.updated",
            EventCategory::Control,
            Some(&item.session_id),
            json!({ "rev": rev, "item": item }),
        );
        Some(seq)
    }

    fn emit_queue_updated(&mut self, session_id: &str) -> u64 {
        let active_turn_id = self
            .sessions
            .get(session_id)
            .and_then(|s| s.active_turn.as_ref())
            .map(|t| t.turn_id.clone());
        let active = active_turn_id.is_some();
        let mut items: Vec<&OutboxRecord> = self
            .outbox
            .values()
            .filter(|o| o.session_id == session_id && o.state == OutboxState::Queued)
            .collect();
        items.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        let queue: Vec<QueueItem> = items
            .into_iter()
            .map(|o| QueueItem {
                id: o.id.clone(),
                state: o.state,
                can_steer: active,
                text_preview: o.text_preview.clone(),
                created_at_ms: o.created_at_ms,
                command_id: o.command_id.clone(),
            })
            .collect();
        self.emit(
            "queue.updated",
            EventCategory::Control,
            Some(session_id),
            json!({
                "session_id": session_id,
                "active_turn_id": active_turn_id,
                "items": queue,
            }),
        )
    }

    pub(crate) fn outbox_query_value(&self, session_id: Option<&str>, limit: Option<usize>) -> Value {
        let limit = limit.unwrap_or(100).clamp(1, 200);
        let mut rows: Vec<&OutboxRecord> = self
            .outbox
            .values()
            .filter(|o| session_id.map(|s| o.session_id == s).unwrap_or(true))
            .collect();
        rows.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        rows.truncate(limit);
        let items: Vec<OutboxItem> = rows
            .into_iter()
            .map(|r| self.make_outbox_item(r))
            .collect();
        json!({
            "rev": self.outbox_rev,
            "log_epoch": self.log_epoch(),
            "items": items,
        })
    }

    fn prune_outbox(&mut self) {
        if self.outbox.len() <= MAX_OUTBOX_ITEMS {
            return;
        }
        let mut removable: Vec<(i64, String)> = self
            .outbox
            .values()
            .filter(|o| {
                matches!(
                    o.state,
                    OutboxState::Done | OutboxState::Failed | OutboxState::Cancelled
                )
            })
            .map(|o| (o.updated_at_ms, o.id.clone()))
            .collect();
        removable.sort();
        let need = self.outbox.len().saturating_sub(MAX_OUTBOX_ITEMS);
        for (_, id) in removable.into_iter().take(need) {
            self.outbox.remove(&id);
            self.outbox_order.retain(|x| x != &id);
        }
    }

    fn push_outbox(&mut self, record: OutboxRecord) {
        let id = record.id.clone();
        self.outbox.insert(id.clone(), record);
        self.outbox_order.push(id);
        self.prune_outbox();
    }

    // ── inbox helpers ───────────────────────────────────────────────────────

    fn inbox_session_title(&self, session_id: &str) -> String {
        self.sessions
            .get(session_id)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "(deleted session)".to_string())
    }

    fn emit_inbox_updated(&mut self, upserted: Vec<InboxItem>, removed: Vec<String>) -> u64 {
        self.inbox_rev = self.inbox_rev.saturating_add(1);
        let rev = self.inbox_rev;
        self.emit(
            "inbox.updated",
            EventCategory::Control,
            None,
            json!({ "rev": rev, "upserted": upserted, "removed": removed }),
        )
    }

    fn prune_inbox(&mut self) {
        if self.inbox.len() <= MAX_INBOX_ITEMS {
            return;
        }
        let mut archived: Vec<(i64, String)> = self
            .inbox
            .values()
            .filter(|i| i.status == InboxStatus::Archived)
            .map(|i| (i.updated_at_ms, i.id.clone()))
            .collect();
        archived.sort();
        let need = self.inbox.len().saturating_sub(MAX_INBOX_ITEMS);
        for (_, id) in archived.into_iter().take(need) {
            self.inbox.remove(&id);
        }
    }

    fn upsert_inbox_open(&mut self, mut item: InboxItem) -> u64 {
        item.status = InboxStatus::Open;
        item.updated_at_ms = now_ms();
        self.inbox.insert(item.id.clone(), item.clone());
        self.prune_inbox();
        self.emit_inbox_updated(vec![item], Vec::new())
    }

    fn archive_inbox_item_internal(
        &mut self,
        item_id: &str,
        resolution: Option<InteractionResolution>,
        now: i64,
    ) -> Option<String> {
        let item = self.inbox.get_mut(item_id)?;
        if item.status == InboxStatus::Archived {
            return None;
        }
        item.status = InboxStatus::Archived;
        item.updated_at_ms = now;
        item.interaction = None;
        if let Some(res) = resolution {
            item.resolution = Some(res);
        }
        Some(item_id.to_string())
    }

    fn archive_informational_for_session(&mut self, session_id: &str, now: i64) {
        let ids: Vec<String> = self
            .inbox
            .values()
            .filter(|i| {
                i.session_id == session_id
                    && i.status == InboxStatus::Open
                    && matches!(i.kind, InboxKind::Completed | InboxKind::Failure)
            })
            .map(|i| i.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let mut removed = Vec::new();
        for id in ids {
            if self.archive_inbox_item_internal(&id, None, now).is_some() {
                removed.push(id);
            }
        }
        if !removed.is_empty() {
            self.emit_inbox_updated(Vec::new(), removed);
        }
    }

    pub(crate) fn inbox_query_value(&self, include_archived: bool, limit: Option<usize>) -> Value {
        let limit = limit.unwrap_or(100).clamp(1, 200);
        let mut rows: Vec<InboxItem> = self
            .inbox
            .values()
            .filter(|i| include_archived || i.status == InboxStatus::Open)
            .cloned()
            .collect();
        // Refresh session titles from the live index.
        for item in &mut rows {
            item.session_title = self.inbox_session_title(&item.session_id);
        }
        rows.sort_by(|a, b| {
            a.attention_rank
                .cmp(&b.attention_rank)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        rows.truncate(limit);
        json!({
            "rev": self.inbox_rev,
            "log_epoch": self.log_epoch(),
            "items": rows,
        })
    }

    pub(crate) fn commands_query_value(&self, ids: &[String]) -> Value {
        self.ledger.query(ids)
    }

    // ── snapshot / budget / refs ───────────────────────────────────────────

    pub(crate) fn bootstrap_full(&self, now: i64) -> Value {
        let mut value = self.build_bootstrap(now);
        if let Value::Object(map) = &mut value {
            map.insert("sessions".to_string(), self.sessions_query_value());
            map.insert(
                "inbox".to_string(),
                self.inbox_query_value(false, Some(MAX_INBOX_ITEMS)),
            );
            map.insert(
                "outbox".to_string(),
                self.outbox_query_value(None, Some(200)),
            );
            map.insert("ledger".to_string(), json!(self.ledger.info()));
        }
        value
    }

    pub(crate) fn build_bootstrap(&self, now: i64) -> Value {
        json!({
            "log_epoch": self.log_epoch(),
            "latest_seq": self.latest_seq(),
            "server_time_ms": now,
            "protocol_version": PROTOCOL_VERSION,
            "version": env!("CARGO_PKG_VERSION"),
            "agent_alive": self.agent_alive,
            "agent_info": self.agent_info,
            "capabilities": {
                "rpc": "http_post",
                "events": "sse",
                "snapshot": true,
                "refs": true,
                "resume": true,
                "queue": true,
                "mailbox": true,
                "bridge": "reserved",
                "roles": ["controller"],
                "views": ["board", "inbox", "outbox"],
                "event_categories": ["delta", "control"],
            },
            "limits": {
                "default_message_limit": DEFAULT_MESSAGE_LIMIT,
                "default_byte_budget": DEFAULT_BYTE_BUDGET,
                "min_byte_budget": MIN_BYTE_BUDGET,
                "max_byte_budget": MAX_BYTE_BUDGET,
                "max_frame_bytes": MAX_FRAME_BYTES,
                "replay_max_events": REPLAY_MAX_EVENTS,
                "replay_max_bytes": REPLAY_MAX_BYTES,
                "ledger_capacity": LEDGER_CAPACITY,
                "ref_chunk_bytes": REF_CHUNK_BYTES,
            },
        })
    }

    pub(crate) fn clamp_budget(byte_budget: Option<usize>) -> usize {
        byte_budget
            .unwrap_or(DEFAULT_BYTE_BUDGET)
            .clamp(MIN_BYTE_BUDGET, MAX_BYTE_BUDGET)
    }

    pub(crate) fn clamp_limit(limit: Option<usize>, default: usize) -> usize {
        limit
            .unwrap_or(default)
            .clamp(1, MAX_MESSAGE_LIMIT)
    }

    fn tool_input_string(tool: &ToolState) -> String {
        match &tool.input {
            Some(value) => serde_json::to_string(value).unwrap_or_else(|_| value.to_string()),
            None => String::new(),
        }
    }

    fn collect_refs(views: &[SnapshotEntry]) -> Vec<RefMeta> {
        let mut seen = HashSet::new();
        let mut refs = Vec::new();
        for view in views {
            if let Some(meta) = &view.text_ref {
                if seen.insert(meta.ref_id.clone()) {
                    refs.push(meta.clone());
                }
            }
            if let Some(tool) = &view.tool {
                if let Some(meta) = &tool.input_ref {
                    if seen.insert(meta.ref_id.clone()) {
                        refs.push(meta.clone());
                    }
                }
                if let Some(meta) = &tool.output_ref {
                    if seen.insert(meta.ref_id.clone()) {
                        refs.push(meta.clone());
                    }
                }
            }
        }
        refs
    }

    fn measure_page(views: &[SnapshotEntry], refs: &[RefMeta]) -> usize {
        serde_json::to_vec(&json!({ "messages": views, "refs": refs }))
            .map(|v| v.len())
            .unwrap_or(usize::MAX)
    }

    /// Builds a budgeted page from entries ordered oldest → newest. Fields that are
    /// trimmed get a ref only when the source entry is settled (`settled == true`);
    /// live, unpersisted content stays preview-only.
    fn build_entries_page(
        &mut self,
        session_id: &str,
        selected: Vec<StoredEntry>,
        byte_budget: usize,
    ) -> (Vec<SnapshotEntry>, Vec<RefMeta>, usize, bool) {
        let effective_budget = byte_budget.saturating_sub(768).max(2048);
        let mut stored = selected;
        let mut states: Vec<PageEntryState> = Vec::with_capacity(stored.len());
        let mut slots: Vec<Option<SnapshotEntry>> = Vec::with_capacity(stored.len());
        let mut any_truncated = false;

        for entry in &stored {
            let mut state = PageEntryState {
                included: true,
                text_trimmed: false,
                output_trimmed: false,
            };
            match entry.kind {
                EntryKind::User | EntryKind::Assistant | EntryKind::Thinking => {
                    let settled = entry.settled || entry.kind == EntryKind::User;
                    let text_bytes = entry.text.len();
                    let initial_trim = text_bytes > 16_384;
                    let mut text = entry.text.clone();
                    let mut text_ref = None;
                    let mut text_truncated = false;
                    if initial_trim {
                        text = preview_chars(&entry.text, PREVIEW_CHARS);
                        text_truncated = true;
                        state.text_trimmed = true;
                        any_truncated = true;
                        if settled {
                            text_ref = self.refs.get_or_create(
                                session_id,
                                &entry.id,
                                "text",
                                &entry.text,
                            );
                        }
                    }
                    let view = SnapshotEntry {
                        id: entry.id.clone(),
                        seq: entry.seq,
                        turn_id: entry.turn_id.clone(),
                        kind: entry.kind.as_str().to_string(),
                        created_at_ms: entry.created_at_ms,
                        text: Some(text),
                        text_ref,
                        text_bytes,
                        text_truncated,
                        live: !settled && entry.kind != EntryKind::User,
                        tool: None,
                    };
                    slots.push(Some(view));
                }
                EntryKind::Tool => {
                    let Some(tool) = &entry.tool else {
                        slots.push(None);
                        states.push(PageEntryState {
                            included: false,
                            text_trimmed: false,
                            output_trimmed: false,
                        });
                        continue;
                    };
                    let settled = entry.settled;
                    let input_string = Self::tool_input_string(tool);
                    let input_bytes = input_string.len();
                    let input_preview = if input_bytes > 600 {
                        Some(preview_chars(&input_string, 600))
                    } else if input_bytes > 0 {
                        Some(input_string.clone())
                    } else {
                        None
                    };
                    let input_truncated = input_bytes > 600;
                    let input_ref = if input_truncated && settled {
                        self.refs
                            .get_or_create(session_id, &entry.id, "tool.input", &input_string)
                    } else {
                        None
                    };
                    let output_bytes = tool.output.len();
                    let initial_output_trim = output_bytes > 16_384;
                    let (output_preview, output_truncated, output_trimmed_now) = if initial_output_trim
                    {
                        (
                            preview_chars(&tool.output, TOOL_PREVIEW_CHARS),
                            true,
                            true,
                        )
                    } else {
                        (tool.output.clone(), false, false)
                    };
                    let output_ref = if output_trimmed_now && settled {
                        self.refs.get_or_create(
                            session_id,
                            &entry.id,
                            "tool.output",
                            &tool.output,
                        )
                    } else {
                        None
                    };
                    if input_truncated || output_trimmed_now || tool.output_capture_truncated {
                        any_truncated = true;
                    }
                    state.output_trimmed = output_trimmed_now;
                    let view = SnapshotEntry {
                        id: entry.id.clone(),
                        seq: entry.seq,
                        turn_id: entry.turn_id.clone(),
                        kind: entry.kind.as_str().to_string(),
                        created_at_ms: entry.created_at_ms,
                        text: None,
                        text_ref: None,
                        text_bytes: 0,
                        text_truncated: false,
                        live: false,
                        tool: Some(SnapshotTool {
                            tool_call_id: tool.tool_call_id.clone(),
                            title: tool.title.clone(),
                            kind: tool.kind.clone(),
                            status: tool.status.clone(),
                            input_preview,
                            input_ref,
                            input_bytes,
                            input_truncated,
                            output_preview,
                            output_ref,
                            output_bytes,
                            output_truncated: output_truncated || tool.output_capture_truncated,
                        }),
                    };
                    slots.push(Some(view));
                }
            }
            states.push(state);
        }

        let mut dropped_from_front = 0usize;
        loop {
            let active_views: Vec<SnapshotEntry> = slots
                .iter()
                .enumerate()
                .filter(|(idx, _)| states[*idx].included)
                .filter_map(|(_, view)| view.clone())
                .collect();
            let refs = Self::collect_refs(&active_views);
            let size = Self::measure_page(&active_views, &refs);
            if size <= effective_budget {
                break;
            }

            // First trim fields, oldest entry first, to keep the latest content richest.
            let mut did_trim = false;
            for idx in 0..slots.len() {
                if !states[idx].included {
                    continue;
                }
                let Some(entry) = stored.get(idx) else { continue };
                let Some(Some(view)) = slots.get_mut(idx) else {
                    continue;
                };
                match entry.kind {
                    EntryKind::User | EntryKind::Assistant | EntryKind::Thinking => {
                        if !states[idx].text_trimmed
                            && entry.text.len() > PREVIEW_CHARS
                        {
                            let settled = entry.settled || entry.kind == EntryKind::User;
                            view.text = Some(preview_chars(&entry.text, PREVIEW_CHARS));
                            view.text_truncated = true;
                            if settled {
                                view.text_ref = self.refs.get_or_create(
                                    session_id,
                                    &entry.id,
                                    "text",
                                    &entry.text,
                                );
                            }
                            states[idx].text_trimmed = true;
                            any_truncated = true;
                            did_trim = true;
                            break;
                        }
                    }
                    EntryKind::Tool => {
                        if let Some(tool) = &entry.tool {
                            if let Some(view_tool) = view.tool.as_mut() {
                                if !states[idx].output_trimmed
                                    && tool.output.len() > TOOL_PREVIEW_CHARS
                                {
                                    view_tool.output_preview =
                                        preview_chars(&tool.output, TOOL_PREVIEW_CHARS);
                                    view_tool.output_truncated = true;
                                    view_tool.output_ref = if entry.settled {
                                        self.refs.get_or_create(
                                            session_id,
                                            &entry.id,
                                            "tool.output",
                                            &tool.output,
                                        )
                                    } else {
                                        None
                                    };
                                    states[idx].output_trimmed = true;
                                    any_truncated = true;
                                    did_trim = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if did_trim {
                continue;
            }

            // No trimmable field left: drop the oldest included entry.
            if let Some(pos) = states.iter().position(|s| s.included) {
                let remaining = states.iter().filter(|s| s.included).count();
                if remaining <= 1 {
                    // Keep one fully-previewed message even if framing overhead exceeds a tiny budget.
                    break;
                }
                states[pos].included = false;
                slots[pos] = None;
                dropped_from_front += 1;
                any_truncated = true;
                continue;
            }
            break;
        }

        let views: Vec<SnapshotEntry> = slots
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| states[*idx].included)
            .filter_map(|(_, view)| view)
            .collect();
        let refs = Self::collect_refs(&views);
        (views, refs, dropped_from_front, any_truncated)
    }

    fn queue_items_for_session(&self, session_id: &str) -> Vec<QueueItem> {
        let active = self
            .sessions
            .get(session_id)
            .map(|s| s.active_turn.is_some())
            .unwrap_or(false);
        let mut items: Vec<&OutboxRecord> = self
            .outbox
            .values()
            .filter(|o| o.session_id == session_id && o.state == OutboxState::Queued)
            .collect();
        items.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        items
            .into_iter()
            .map(|o| QueueItem {
                id: o.id.clone(),
                state: o.state,
                can_steer: active,
                text_preview: o.text_preview.clone(),
                created_at_ms: o.created_at_ms,
                command_id: o.command_id.clone(),
            })
            .collect()
    }

    fn pending_interactions_for_session(&self, session_id: &str) -> Vec<Interaction> {
        let mut rows: Vec<Interaction> = self
            .interactions
            .values()
            .filter(|i| i.session_id == session_id && i.status == InteractionStatus::Pending)
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        rows
    }

    pub(crate) fn session_attach(
        &mut self,
        session_id: &str,
        message_limit: Option<usize>,
        byte_budget: Option<usize>,
        now: i64,
    ) -> Result<Value, ApiError> {
        let (entries, summary) = {
            let session = self
                .sessions
                .get(session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            (session.entries.clone(), self.make_summary(session))
        };
        let limit = Self::clamp_limit(message_limit, DEFAULT_MESSAGE_LIMIT);
        let budget = Self::clamp_budget(byte_budget);
        let total = entries.len();
        let start = total.saturating_sub(limit);
        let selected = entries[start..].to_vec();
        let (views, refs, dropped_from_front, field_truncated) =
            self.build_entries_page(session_id, selected, budget);

        let kept_start = start.saturating_add(dropped_from_front);
        let has_older = kept_start > 0 && !views.is_empty();
        let next_before_seq = if has_older {
            entries.get(kept_start).map(|e| e.seq)
        } else {
            None
        };
        let oldest_seq = views.first().map(|v| v.seq);

        let truncated = field_truncated || dropped_from_front > 0;
        let snapshot = Snapshot {
            session_id: session_id.to_string(),
            generated_at_ms: now,
            latest_seq: self.latest_seq(),
            log_epoch: self.log_epoch().to_string(),
            messages: views,
            refs,
            has_older,
            next_before_seq,
            oldest_seq,
            truncated,
            byte_budget: budget,
            message_limit: limit,
        };
        let interactions = self.pending_interactions_for_session(session_id);
        let queue = self.queue_items_for_session(session_id);
        Ok(json!({
            "session": summary,
            "snapshot": snapshot,
            "interactions": interactions,
            "queue": queue,
            "latest_seq": self.latest_seq(),
            "log_epoch": self.log_epoch(),
        }))
    }

    pub(crate) fn events_older(
        &mut self,
        params: &EventsOlderParams,
        _now: i64,
    ) -> Result<Value, ApiError> {
        let entries = {
            let session = self
                .sessions
                .get(&params.session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            session.entries.clone()
        };
        let limit = Self::clamp_limit(params.limit, 20);
        let budget = Self::clamp_budget(params.byte_budget);
        let eligible: Vec<StoredEntry> = entries
            .into_iter()
            .filter(|e| e.seq < params.before_seq)
            .collect();
        if eligible.is_empty() {
            return Ok(json!({
                "session_id": params.session_id,
                "entries": [],
                "refs": [],
                "has_more": false,
                "next_before_seq": Value::Null,
                "oldest_seq": Value::Null,
                "truncated": false,
                "byte_budget": budget,
            }));
        }
        let total_eligible = eligible.len();
        let start = total_eligible.saturating_sub(limit);
        let selected = eligible[start..].to_vec();
        let (views, refs, dropped_from_front, field_truncated) =
            self.build_entries_page(&params.session_id, selected, budget);
        let kept_start = start.saturating_add(dropped_from_front);
        let has_more = !views.is_empty() && kept_start > 0;
        let next_before_seq = if has_more {
            eligible
                .get(kept_start)
                .map(|e| json!(e.seq))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let oldest_seq = views.first().map(|v| json!(v.seq)).unwrap_or(Value::Null);
        Ok(json!({
            "session_id": params.session_id,
            "entries": views,
            "refs": refs,
            "has_more": has_more,
            "next_before_seq": next_before_seq,
            "oldest_seq": oldest_seq,
            "truncated": field_truncated || dropped_from_front > 0,
            "byte_budget": budget,
        }))
    }

    pub(crate) fn refs_get(&mut self, params: &RefsGetParams) -> Result<Value, ApiError> {
        self.refs.read_chunk(
            &params.ref_id,
            params.hash.as_deref(),
            params.offset,
            params.limit,
        )
    }

    pub(crate) fn stream_events_after(
        &self,
        cursor: u64,
        epoch: Option<&str>,
    ) -> Result<Vec<EventEnvelope>, &'static str> {
        if let Some(expected) = epoch {
            if expected != self.log_epoch() {
                return Err("epoch_mismatch");
            }
        }
        self.log.fetch_after(cursor)
    }

    pub(crate) fn events_pull(
        &self,
        session_id: Option<&str>,
        from_seq: u64,
        limit: Option<usize>,
        epoch: Option<&str>,
    ) -> Value {
        let limit = limit.unwrap_or(200).clamp(1, REPLAY_MAX_EVENTS);
        if let Some(expected) = epoch {
            if expected != self.log_epoch() {
                return json!({
                    "events": [],
                    "latest_seq": self.latest_seq(),
                    "log_epoch": self.log_epoch(),
                    "resync_required": true,
                    "reason": "epoch_mismatch",
                });
            }
        }
        match self.log.fetch_after(from_seq) {
            Ok(events) => {
                let mut out = Vec::new();
                for event in events {
                    if let Some(sid) = session_id {
                        if event.session_id.as_deref() != Some(sid) {
                            continue;
                        }
                    }
                    out.push(event);
                    if out.len() >= limit {
                        break;
                    }
                }
                let next_seq = out
                    .last()
                    .map(|e| e.seq)
                    .unwrap_or(self.latest_seq())
                    .max(from_seq);
                json!({
                    "events": out,
                    "next_seq": next_seq,
                    "latest_seq": self.latest_seq(),
                    "log_epoch": self.log_epoch(),
                    "resync_required": false,
                })
            }
            Err(reason) => json!({
                "events": [],
                "next_seq": from_seq,
                "latest_seq": self.latest_seq(),
                "log_epoch": self.log_epoch(),
                "resync_required": true,
                "reason": reason,
            }),
        }
    }

    // ── interactions ────────────────────────────────────────────────────────

    fn required_event(kind: InteractionKind) -> &'static str {
        match kind {
            InteractionKind::Permission | InteractionKind::PlanApproval => "approval.required",
            InteractionKind::Question => "question.required",
            InteractionKind::Elicitation => "elicitation.required",
        }
    }

    fn resolved_event(kind: InteractionKind) -> &'static str {
        match kind {
            InteractionKind::Permission | InteractionKind::PlanApproval => "approval.resolved",
            InteractionKind::Question => "question.resolved",
            InteractionKind::Elicitation => "elicitation.resolved",
        }
    }

    fn canonical_cancel_reply(kind: InteractionKind) -> Value {
        match kind {
            InteractionKind::Permission => json!({ "outcome": { "outcome": "cancelled" } }),
            InteractionKind::Question | InteractionKind::PlanApproval => {
                json!({ "outcome": "cancelled" })
            }
            InteractionKind::Elicitation => json!({ "outcome": "cancel" }),
        }
    }

    fn interaction_ttl_ms(kind: InteractionKind) -> i64 {
        match kind {
            InteractionKind::Permission => 5 * 60 * 1000,
            InteractionKind::PlanApproval | InteractionKind::Elicitation => 10 * 60 * 1000,
            InteractionKind::Question => 30 * 60 * 1000,
        }
    }

    fn inbox_item_for_interaction(&self, interaction: &Interaction) -> InboxItem {
        let rank = match interaction.kind {
            InteractionKind::Permission | InteractionKind::PlanApproval => 0,
            InteractionKind::Question | InteractionKind::Elicitation => 1,
        };
        InboxItem {
            id: interaction.inbox_item_id.clone(),
            kind: interaction.kind.inbox_kind(),
            session_id: interaction.session_id.clone(),
            session_title: self.inbox_session_title(&interaction.session_id),
            title: interaction.title.clone(),
            summary: interaction.summary.clone(),
            status: InboxStatus::Open,
            attention_rank: rank,
            action_required: true,
            created_at_ms: interaction.created_at_ms,
            updated_at_ms: interaction.created_at_ms,
            interaction_id: Some(interaction.id.clone()),
            outbox_id: None,
            turn_id: interaction.turn_id.clone(),
            expires_at_ms: Some(interaction.expires_at_ms),
            interaction: Some(interaction.clone()),
            resolution: None,
        }
    }

    pub(crate) fn register_interaction(
        &mut self,
        draft: InteractionDraft,
        now: i64,
    ) -> Result<Interaction, ApiError> {
        if !self.sessions.contains_key(&draft.session_id) {
            return Err(ApiError::not_found("SESSION_NOT_FOUND", "session not found"));
        }
        let id = format!("{}:{}", draft.session_id, draft.tool_call_id);
        if let Some(existing) = self.interactions.get_mut(&id) {
            if existing.status == InteractionStatus::Pending {
                existing.request_id = draft.request_id;
                return Ok(existing.clone());
            }
            return Err(ApiError::new(
                "APPROVAL_ALREADY_RESOLVED",
                "this interaction has already been resolved",
            )
            .with_data(json!({
                "interaction_id": existing.id,
                "status": existing.status,
                "resolved_by": existing.resolved_by,
                "resolved_at_ms": existing.resolved_at_ms,
            })));
        }
        let (turn_id, turn_epoch) = {
            let session = self
                .sessions
                .get(&draft.session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            (
                session.active_turn.as_ref().map(|t| t.turn_id.clone()),
                session.turn_epoch,
            )
        };
        let inbox_item_id = format!("inbox-interaction-{id}");
        let interaction = Interaction {
            id: id.clone(),
            session_id: draft.session_id.clone(),
            tool_call_id: draft.tool_call_id,
            kind: draft.kind,
            title: draft.title,
            summary: draft.summary,
            detail: draft.detail,
            options: draft.options,
            questions: draft.questions,
            mode: draft.mode,
            plan_content: draft.plan_content,
            plan_truncated: draft.plan_truncated,
            elicitation: draft.elicitation,
            status: InteractionStatus::Pending,
            turn_id,
            turn_epoch,
            created_at_ms: now,
            expires_at_ms: now.saturating_add(Self::interaction_ttl_ms(draft.kind)),
            resolved_at_ms: None,
            resolved_by: None,
            resolution: None,
            request_id: draft.request_id,
            inbox_item_id: inbox_item_id.clone(),
        };
        self.interactions.insert(id.clone(), interaction.clone());
        let inbox_item = self.inbox_item_for_interaction(&interaction);
        self.emit(
            Self::required_event(interaction.kind),
            EventCategory::Control,
            Some(&interaction.session_id),
            json!({ "interaction": interaction }),
        );
        self.upsert_inbox_open(inbox_item);
        let _ = self.refresh_session(&draft.session_id, now);
        Ok(interaction)
    }

    fn settle_interaction_internal(
        &mut self,
        interaction_id: &str,
        status: InteractionStatus,
        option_id: Option<String>,
        resolved_by: Option<String>,
        reply: Option<Value>,
        now: i64,
        refresh: bool,
    ) -> Result<(Interaction, u64), ApiError> {
        let (interaction, request_id, session_id) = {
            let Some(interaction) = self.interactions.get_mut(interaction_id) else {
                return Err(ApiError::not_found(
                    "APPROVAL_GONE",
                    "interaction is gone (settled record evicted or unknown)",
                ));
            };
            if interaction.status != InteractionStatus::Pending {
                return Err(ApiError::new(
                    "APPROVAL_ALREADY_RESOLVED",
                    "interaction is no longer pending",
                )
                .with_data(json!({
                    "interaction_id": interaction.id,
                    "approval_id": interaction.id,
                    "status": interaction.status,
                    "option_id": interaction.resolution.as_ref().and_then(|r| r.option_id.clone()),
                    "resolved_by": interaction.resolved_by,
                    "resolved_at_ms": interaction.resolved_at_ms,
                })));
            }
            interaction.status = status;
            interaction.resolved_at_ms = Some(now);
            interaction.resolved_by = resolved_by.clone();
            interaction.resolution = Some(InteractionResolution {
                status,
                option_id: option_id.clone(),
                resolved_by: resolved_by.clone(),
                resolved_at_ms: now,
            });
            let request_id = interaction.request_id.take();
            (
                interaction.clone(),
                request_id,
                interaction.session_id.clone(),
            )
        };
        if let (Some(request_id), Some(result)) = (request_id, reply) {
            self.outgoing_replies
                .push(ReverseReply { request_id, result });
        }
        let inbox_item_id = interaction.inbox_item_id.clone();
        let inbox_removed = self
            .archive_inbox_item_internal(
                &inbox_item_id,
                interaction.resolution.clone(),
                now,
            )
            .into_iter()
            .collect::<Vec<_>>();
        if !inbox_removed.is_empty() {
            self.emit_inbox_updated(Vec::new(), inbox_removed);
        }
        self.settled_order.push_back(interaction_id.to_string());
        while self.settled_order.len() > SETTLED_CAPACITY {
            if let Some(old_id) = self.settled_order.pop_front() {
                if let Some(old) = self.interactions.get(&old_id) {
                    if old.status != InteractionStatus::Pending {
                        self.interactions.remove(&old_id);
                    }
                }
            }
        }
        let seq = self.emit(
            Self::resolved_event(interaction.kind),
            EventCategory::Control,
            Some(&interaction.session_id),
            json!({
                "interaction_id": interaction.id,
                "approval_id": interaction.id,
                "session_id": interaction.session_id,
                "tool_call_id": interaction.tool_call_id,
                "kind": interaction.kind,
                "status": interaction.status,
                "option_id": option_id,
                "resolved_by": interaction.resolved_by,
                "resolved_at_ms": now,
            }),
        );
        if refresh {
            let _ = self.refresh_session(&session_id, now);
        }
        Ok((interaction, seq))
    }

    fn expire_interaction_internal(
        &mut self,
        interaction_id: &str,
        status: InteractionStatus,
        reason: &str,
        allow_reply: bool,
        now: i64,
        refresh: bool,
    ) -> Option<Interaction> {
        let kind = self.interactions.get(interaction_id)?.kind;
        if self
            .interactions
            .get(interaction_id)
            .map(|i| i.status != InteractionStatus::Pending)
            .unwrap_or(true)
        {
            return None;
        }
        let reply = if allow_reply {
            Some(Self::canonical_cancel_reply(kind))
        } else {
            None
        };
        self.settle_interaction_internal(
            interaction_id,
            status,
            None,
            Some(reason.to_string()),
            reply,
            now,
            refresh,
        )
        .ok()
        .map(|(i, _)| i)
    }

    fn expire_pending_for_session(
        &mut self,
        session_id: &str,
        status: InteractionStatus,
        reason: &str,
        allow_reply: bool,
        now: i64,
    ) -> usize {
        let ids: Vec<String> = self
            .interactions
            .values()
            .filter(|i| i.session_id == session_id && i.status == InteractionStatus::Pending)
            .map(|i| i.id.clone())
            .collect();
        let mut count = 0;
        for id in ids {
            if self
                .expire_interaction_internal(&id, status, reason, allow_reply, now, false)
                .is_some()
            {
                count += 1;
            }
        }
        count
    }

    pub(crate) fn expire_due_interactions(&mut self, now: i64) -> usize {
        let mut by_session: HashMap<String, Vec<String>> = HashMap::new();
        for interaction in self.interactions.values() {
            if interaction.status == InteractionStatus::Pending
                && interaction.expires_at_ms <= now
            {
                by_session
                    .entry(interaction.session_id.clone())
                    .or_default()
                    .push(interaction.id.clone());
            }
        }
        let mut count = 0;
        for (session_id, ids) in by_session {
            for id in ids {
                if self
                    .expire_interaction_internal(
                        &id,
                        InteractionStatus::Expired,
                        "ttl_expired",
                        true,
                        now,
                        false,
                    )
                    .is_some()
                {
                    count += 1;
                }
            }
            let _ = self.refresh_session(&session_id, now);
        }
        count
    }

    pub(crate) fn handle_agent_interaction_resolved(
        &mut self,
        session_id: &str,
        tool_call_id: &str,
        now: i64,
    ) -> bool {
        let Some(id) = self
            .interactions
            .values()
            .find(|i| {
                i.session_id == session_id
                    && i.tool_call_id == tool_call_id
                    && i.status == InteractionStatus::Pending
            })
            .map(|i| i.id.clone())
        else {
            return false;
        };
        self.expire_interaction_internal(
            &id,
            InteractionStatus::Cancelled,
            "agent_resolved",
            false,
            now,
            true,
        )
        .is_some()
    }

    fn normalize_answers(value: &Value) -> Result<Value, ApiError> {
        let Some(map) = value.as_object() else {
            return Err(ApiError::invalid("answers must be an object"));
        };
        if map.is_empty() {
            return Err(ApiError::invalid("answers must not be empty"));
        }
        let mut out = serde_json::Map::new();
        for (question, answer) in map {
            let entries: Vec<String> = match answer {
                Value::String(s) => vec![s.clone()],
                Value::Array(items) => {
                    let mut list = Vec::new();
                    for item in items {
                        let Some(s) = item.as_str() else {
                            return Err(ApiError::invalid(
                                "answer values must be strings or arrays of strings",
                            ));
                        };
                        list.push(s.to_string());
                    }
                    list
                }
                _ => {
                    return Err(ApiError::invalid(
                        "answer values must be strings or arrays of strings",
                    ))
                }
            };
            if entries.is_empty() || entries.iter().all(|s| s.trim().is_empty()) {
                return Err(ApiError::invalid("answer values must not be empty"));
            }
            out.insert(
                question.clone(),
                Value::Array(entries.into_iter().map(Value::String).collect()),
            );
        }
        Ok(Value::Object(out))
    }

    fn select_permission_option<'a>(
        interaction: &'a Interaction,
        option_id: Option<&str>,
        decision: Option<&str>,
        archive: bool,
    ) -> Result<Option<&'a InteractionOption>, ApiError> {
        if let Some(id) = option_id {
            let found = interaction.options.iter().find(|o| o.option_id == id);
            return match found {
                Some(opt) => Ok(Some(opt)),
                None => Err(ApiError::invalid("option_id is not one of the offered options")),
            };
        }
        let normalized = decision.map(|d| d.trim().to_ascii_lowercase()).unwrap_or_default();
        let want_allow = matches!(
            normalized.as_str(),
            "allow" | "approve" | "approved" | "allow_once" | "allow_always" | "accept"
        );
        let want_reject = matches!(
            normalized.as_str(),
            "deny" | "reject" | "rejected" | "deny_once" | "deny_always"
        );
        if want_allow {
            return Ok(interaction
                .options
                .iter()
                .find(|o| o.kind == "allow_once")
                .or_else(|| interaction.options.iter().find(|o| o.kind == "allow_always"))
                .or_else(|| interaction.options.iter().find(|o| o.kind.starts_with("allow"))));
        }
        if want_reject {
            let found = interaction
                .options
                .iter()
                .find(|o| o.kind == "reject_once")
                .or_else(|| interaction.options.iter().find(|o| o.kind == "reject_always"))
                .or_else(|| interaction.options.iter().find(|o| o.kind.starts_with("reject")));
            if found.is_none() && archive {
                return Ok(None);
            }
            return match found {
                Some(opt) => Ok(Some(opt)),
                None => Err(ApiError::invalid("no reject option is available")),
            };
        }
        if archive || normalized == "archive" {
            return Ok(interaction
                .options
                .iter()
                .find(|o| o.kind == "reject_once")
                .or_else(|| interaction.options.iter().find(|o| o.kind.starts_with("reject"))));
        }
        Err(ApiError::invalid("option_id or decision is required"))
    }

    pub(crate) fn respond_interaction(
        &mut self,
        interaction_id: &str,
        input: &RespondInput,
        now: i64,
    ) -> Result<RespondResult, ApiError> {
        let interaction = match self.interactions.get(interaction_id) {
            Some(i) => i.clone(),
            None => {
                return Err(ApiError::not_found(
                    "APPROVAL_GONE",
                    "interaction is gone (settled record evicted or unknown)",
                ))
            }
        };
        if interaction.status != InteractionStatus::Pending {
            return Err(ApiError::new(
                "APPROVAL_ALREADY_RESOLVED",
                "interaction has already been resolved",
            )
            .with_data(json!({
                "interaction_id": interaction.id,
                "approval_id": interaction.id,
                "status": interaction.status,
                "option_id": interaction.resolution.as_ref().and_then(|r| r.option_id.clone()),
                "resolved_by": interaction.resolved_by,
                "resolved_at_ms": interaction.resolved_at_ms,
            })));
        }
        let session_epoch = self
            .sessions
            .get(&interaction.session_id)
            .map(|s| s.turn_epoch)
            .unwrap_or(interaction.turn_epoch);
        let epoch_mismatch = input
            .turn_epoch
            .map(|e| e != interaction.turn_epoch)
            .unwrap_or(false)
            || session_epoch != interaction.turn_epoch;
        if epoch_mismatch {
            let _ = self.expire_interaction_internal(
                interaction_id,
                InteractionStatus::Expired,
                "turn_epoch_changed",
                true,
                now,
                true,
            );
            return Err(ApiError::new(
                "APPROVAL_EXPIRED",
                "interaction expired because a newer user message changed the turn epoch",
            )
            .with_data(json!({
                "interaction_id": interaction_id,
                "reason": "turn_epoch_changed",
                "current_turn_epoch": session_epoch,
            })));
        }
        if now >= interaction.expires_at_ms {
            let _ = self.expire_interaction_internal(
                interaction_id,
                InteractionStatus::Expired,
                "ttl_expired",
                true,
                now,
                true,
            );
            return Err(ApiError::new("APPROVAL_EXPIRED", "interaction TTL expired")
                .with_data(json!({
                    "interaction_id": interaction_id,
                    "reason": "ttl_expired",
                })));
        }

        let decision = input
            .decision
            .as_deref()
            .map(|d| d.trim().to_ascii_lowercase());
        let archive = decision.as_deref() == Some("archive");
        let (status, option_id, reply) = match interaction.kind {
            InteractionKind::Permission => {
                let selected = Self::select_permission_option(
                    &interaction,
                    input.option_id.as_deref(),
                    input.decision.as_deref(),
                    archive,
                )?;
                match selected {
                    Some(opt) => {
                        let status = if opt.kind.starts_with("allow") {
                            InteractionStatus::Approved
                        } else if opt.kind.starts_with("reject") {
                            InteractionStatus::Rejected
                        } else if matches!(
                            decision.as_deref(),
                            Some("deny" | "reject" | "rejected" | "archive")
                        ) {
                            InteractionStatus::Rejected
                        } else {
                            InteractionStatus::Approved
                        };
                        (
                            status,
                            Some(opt.option_id.clone()),
                            json!({ "outcome": { "outcome": "selected", "optionId": opt.option_id } }),
                        )
                    }
                    None => (
                        InteractionStatus::Cancelled,
                        None,
                        json!({ "outcome": { "outcome": "cancelled" } }),
                    ),
                }
            }
            InteractionKind::Question => match decision.as_deref() {
                Some("cancel" | "archive" | "reject" | "deny") => (
                    InteractionStatus::Cancelled,
                    None,
                    json!({ "outcome": "cancelled" }),
                ),
                Some("accept" | "answer" | "submit" | "approve") | None => {
                    let answers_value = input
                        .answers
                        .as_ref()
                        .ok_or_else(|| ApiError::invalid("answers are required"))?;
                    let answers = Self::normalize_answers(answers_value)?;
                    let mut reply = serde_json::Map::new();
                    reply.insert("outcome".into(), Value::String("accepted".into()));
                    reply.insert("answers".into(), answers);
                    if let Some(annotations) = &input.annotations {
                        if annotations.is_object() {
                            reply.insert("annotations".into(), annotations.clone());
                        }
                    }
                    (
                        InteractionStatus::Answered,
                        None,
                        Value::Object(reply),
                    )
                }
                _ => {
                    return Err(ApiError::invalid(
                        "decision must be accept, cancel, reject, or archive",
                    ))
                }
            },
            InteractionKind::PlanApproval => match decision.as_deref() {
                Some("approve" | "approved" | "allow" | "accept") => (
                    InteractionStatus::Approved,
                    None,
                    json!({ "outcome": "approved" }),
                ),
                Some("reject" | "rejected" | "deny") => {
                    let mut reply = serde_json::Map::new();
                    reply.insert("outcome".into(), Value::String("cancelled".into()));
                    if let Some(feedback) = input.feedback.as_ref().filter(|f| !f.trim().is_empty()) {
                        reply.insert("feedback".into(), Value::String(feedback.clone()));
                    }
                    (InteractionStatus::Rejected, None, Value::Object(reply))
                }
                Some("cancel" | "archive") => {
                    let mut reply = serde_json::Map::new();
                    reply.insert("outcome".into(), Value::String("cancelled".into()));
                    if let Some(feedback) = input.feedback.as_ref().filter(|f| !f.trim().is_empty()) {
                        reply.insert("feedback".into(), Value::String(feedback.clone()));
                    }
                    (InteractionStatus::Cancelled, None, Value::Object(reply))
                }
                _ => {
                    return Err(ApiError::invalid(
                        "decision must be approve, reject, cancel, or archive",
                    ))
                }
            },
            InteractionKind::Elicitation => match decision.as_deref() {
                Some("accept" | "approve" | "approved" | "allow") => {
                    let content = match &input.content {
                        Some(Value::Object(_)) => input.content.clone().unwrap_or_else(|| json!({})),
                        Some(_) => return Err(ApiError::invalid("content must be an object")),
                        None => json!({}),
                    };
                    (
                        InteractionStatus::Approved,
                        None,
                        json!({ "outcome": "accept", "content": content }),
                    )
                }
                Some("decline" | "reject" | "rejected" | "deny") => (
                    InteractionStatus::Rejected,
                    None,
                    json!({ "outcome": "decline" }),
                ),
                Some("cancel" | "archive") => (
                    InteractionStatus::Cancelled,
                    None,
                    json!({ "outcome": "cancel" }),
                ),
                _ => {
                    return Err(ApiError::invalid(
                        "decision must be accept, decline, cancel, or archive",
                    ))
                }
            },
        };

        let resolved_by = if input.client_id.trim().is_empty() {
            "anonymous".to_string()
        } else {
            input.client_id.clone()
        };
        let (settled, seq) = self.settle_interaction_internal(
            interaction_id,
            status,
            option_id.clone(),
            Some(resolved_by.clone()),
            Some(reply),
            now,
            true,
        )?;
        Ok(RespondResult {
            interaction_id: settled.id.clone(),
            approval_id: settled.id,
            session_id: settled.session_id,
            kind: settled.kind,
            status,
            option_id,
            resolved_by: Some(resolved_by),
            resolved_at_ms: now,
            accepted_seq: seq,
        })
    }

    pub(crate) fn archive_inbox_item(
        &mut self,
        item_id: &str,
        client_id: &str,
        command_id: Option<&str>,
        now: i64,
    ) -> Result<Value, ApiError> {
        let item = self
            .inbox
            .get(item_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("INBOX_ITEM_NOT_FOUND", "inbox item not found"))?;
        if item.status == InboxStatus::Archived {
            return Ok(json!({ "item_id": item_id, "archived": true, "already": true }));
        }
        if let Some(interaction_id) = &item.interaction_id {
            if let Some(interaction) = self.interactions.get(interaction_id) {
                if interaction.status == InteractionStatus::Pending {
                    let result = self.respond_interaction(
                        interaction_id,
                        &RespondInput {
                            decision: Some("archive".to_string()),
                            client_id: client_id.to_string(),
                            command_id: command_id.map(|s| s.to_string()),
                            ..Default::default()
                        },
                        now,
                    )?;
                    return Ok(json!({
                        "item_id": item_id,
                        "archived": true,
                        "interaction": result.to_json(),
                    }));
                }
            }
        }
        let removed = self.archive_inbox_item_internal(item_id, None, now);
        if let Some(id) = removed {
            self.emit_inbox_updated(Vec::new(), vec![id]);
        }
        Ok(json!({ "item_id": item_id, "archived": true }))
    }

    // ── turn lifecycle & outbox ────────────────────────────────────────────

    fn ensure_outbox_running(&mut self, session_id: &str, now: i64) {
        let outbox_id = {
            let Some(session) = self.sessions.get(session_id) else {
                return;
            };
            let Some(active) = &session.active_turn else {
                return;
            };
            active.outbox_id.clone()
        };
        let changed = match self.outbox.get_mut(&outbox_id) {
            Some(record) if record.state == OutboxState::Sent => {
                record.state = OutboxState::Running;
                record.updated_at_ms = now;
                true
            }
            _ => false,
        };
        if changed {
            let _ = self.emit_outbox_updated(&outbox_id);
        }
    }

    fn activate_outbox_locked(&mut self, outbox_id: &str, now: i64) -> Option<DispatchTurn> {
        let (session_id, turn_id, text, delivery) = {
            let record = self.outbox.get(outbox_id)?;
            (
                record.session_id.clone(),
                record.turn_id.clone(),
                record.text.clone(),
                record.delivery,
            )
        };
        if delivery != OutboxDelivery::Prompt {
            return None;
        }
        let turn_epoch = {
            let session = self.sessions.get(&session_id)?;
            if !session.online || session.active_turn.is_some() {
                return None;
            }
            session.turn_epoch
        };
        {
            let record = self.outbox.get_mut(outbox_id)?;
            if record.state != OutboxState::Queued {
                return None;
            }
            record.state = OutboxState::Sent;
            record.sent_at_ms = Some(now);
            record.updated_at_ms = now;
        }
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.active_turn = Some(ActiveTurn {
                turn_id: turn_id.clone(),
                outbox_id: outbox_id.to_string(),
                started_at_ms: now,
                cancel_requested: false,
                hint: TurnHint::default(),
            });
            session.last_error = None;
            session.updated_at_ms = now;
        }
        self.emit(
            "turn.started",
            EventCategory::Control,
            Some(&session_id),
            json!({
                "session_id": session_id,
                "turn_id": turn_id,
                "outbox_id": outbox_id,
                "turn_epoch": turn_epoch,
                "started_at_ms": now,
            }),
        );
        let _ = self.emit_outbox_updated(outbox_id);
        let _ = self.emit_queue_updated(&session_id);
        let _ = self.refresh_session(&session_id, now);
        Some(DispatchTurn {
            session_id,
            turn_id,
            outbox_id: outbox_id.to_string(),
            text,
        })
    }

    fn dispatch_next_locked(&mut self, session_id: &str, now: i64) -> Option<DispatchTurn> {
        let has_active = self
            .sessions
            .get(session_id)
            .map(|s| s.active_turn.is_some())
            .unwrap_or(true);
        if has_active {
            return None;
        }
        let next_id = {
            let mut queued: Vec<&OutboxRecord> = self
                .outbox
                .values()
                .filter(|o| {
                    o.session_id == session_id
                        && o.state == OutboxState::Queued
                        && o.delivery == OutboxDelivery::Prompt
                })
                .collect();
            queued.sort_by(|a, b| {
                a.created_at_ms
                    .cmp(&b.created_at_ms)
                    .then_with(|| a.id.cmp(&b.id))
            });
            queued.first().map(|o| o.id.clone())
        }?;
        self.activate_outbox_locked(&next_id, now)
    }

    pub(crate) fn prepare_submit(
        &mut self,
        session_id: &str,
        text: &str,
        client_id: &str,
        command_id: &str,
        now: i64,
    ) -> Result<SubmitResult, ApiError> {
        if !self.agent_alive {
            return Err(ApiError::conflict(
                "AGENT_UNAVAILABLE",
                "agent process is not running",
            ));
        }
        {
            let session = self
                .sessions
                .get(session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            if !session.online {
                return Err(ApiError::conflict("SESSION_OFFLINE", "session is offline"));
            }
        }
        if text.trim().is_empty() {
            return Err(ApiError::invalid("text must not be empty"));
        }
        if text.len() > MAX_PROMPT_BYTES {
            return Err(ApiError::invalid(format!(
                "text exceeds {MAX_PROMPT_BYTES} bytes"
            )));
        }
        self.expire_pending_for_session(
            session_id,
            InteractionStatus::Expired,
            "turn_epoch_changed",
            true,
            now,
        );
        self.archive_informational_for_session(session_id, now);
        let turn_epoch = {
            let Some(session) = self.sessions.get_mut(session_id) else {
                return Err(ApiError::not_found("SESSION_NOT_FOUND", "session not found"));
            };
            session.turn_epoch = session.turn_epoch.saturating_add(1);
            session.turn_epoch
        };
        let turn_id = self.next_local_id("turn");
        let outbox_id = self.next_local_id("outbox");
        let entry_id = self.next_local_id("entry");
        let msg_seq = self.emit(
            "message.user",
            EventCategory::Control,
            Some(session_id),
            json!({
                "session_id": session_id,
                "turn_id": turn_id,
                "outbox_id": outbox_id,
                "entry_id": entry_id,
                "text": text,
                "steered": false,
                "created_at_ms": now,
            }),
        );
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.entries.push(StoredEntry {
                id: entry_id,
                seq: msg_seq,
                turn_id: Some(turn_id.clone()),
                kind: EntryKind::User,
                text: text.to_string(),
                tool: None,
                created_at_ms: now,
                settled: true,
            });
            session.updated_at_ms = now;
        }
        let accepted_seq = self.emit(
            "turn.accepted",
            EventCategory::Control,
            Some(session_id),
            json!({
                "session_id": session_id,
                "turn_id": turn_id,
                "outbox_id": outbox_id,
                "turn_epoch": turn_epoch,
                "delivery": OutboxDelivery::Prompt,
            }),
        );
        let record = OutboxRecord {
            id: outbox_id.clone(),
            turn_id: turn_id.clone(),
            session_id: session_id.to_string(),
            command_id: command_id.to_string(),
            client_id: client_id.to_string(),
            text: text.to_string(),
            text_preview: short_preview(text, PROMPT_PREVIEW_CHARS),
            text_bytes: text.len(),
            state: OutboxState::Queued,
            delivery: OutboxDelivery::Prompt,
            steered: false,
            created_at_ms: now,
            updated_at_ms: now,
            sent_at_ms: None,
            completed_at_ms: None,
            accepted_seq,
            error: None,
        };
        self.push_outbox(record);
        let _ = self.emit_outbox_updated(&outbox_id);
        let idle = self
            .sessions
            .get(session_id)
            .map(|s| s.active_turn.is_none())
            .unwrap_or(false);
        let mut dispatch = None;
        if idle {
            dispatch = self.activate_outbox_locked(&outbox_id, now);
        } else {
            let _ = self.emit_queue_updated(session_id);
            let _ = self.refresh_session(session_id, now);
        }
        let state = self
            .outbox
            .get(&outbox_id)
            .map(|o| o.state)
            .unwrap_or(OutboxState::Queued);
        Ok(SubmitResult {
            turn_id,
            outbox_id,
            accepted_seq,
            state,
            turn_epoch,
            dispatch,
        })
    }

    pub(crate) fn note_agent_text(
        &mut self,
        session_id: &str,
        text: &str,
        thinking: bool,
        now: i64,
    ) {
        if text.is_empty() {
            return;
        }
        let turn_id = match self.sessions.get(session_id).and_then(|s| {
            s.active_turn
                .as_ref()
                .map(|t| t.turn_id.clone())
        }) {
            Some(id) => id,
            None => return,
        };
        self.ensure_outbox_running(session_id, now);
        let kind = if thinking {
            EntryKind::Thinking
        } else {
            EntryKind::Assistant
        };
        let existing_id = self.sessions.get(session_id).and_then(|s| {
            s.entries.last().and_then(|e| {
                if e.kind == kind
                    && !e.settled
                    && e.turn_id.as_deref() == Some(turn_id.as_str())
                {
                    Some(e.id.clone())
                } else {
                    None
                }
            })
        });
        let entry_id = match existing_id {
            Some(id) => id,
            None => {
                if let Some(session) = self.sessions.get_mut(session_id) {
                    for entry in session.entries.iter_mut() {
                        if !entry.settled
                            && matches!(entry.kind, EntryKind::Assistant | EntryKind::Thinking)
                        {
                            entry.settled = true;
                        }
                    }
                }
                self.next_local_id("entry")
            }
        };
        let event_kind = if thinking {
            "thinking.delta"
        } else {
            "text.delta"
        };
        let mut first_seq = 0u64;
        for chunk in split_text_chunks(text, EVENT_TEXT_CHUNK_CHARS) {
            let seq = self.emit(
                event_kind,
                EventCategory::Delta,
                Some(session_id),
                json!({
                    "session_id": session_id,
                    "entry_id": entry_id,
                    "turn_id": turn_id,
                    "text": chunk,
                }),
            );
            if first_seq == 0 {
                first_seq = seq;
            }
        }
        let Some(session) = self.sessions.get_mut(session_id) else {
            return;
        };
        if let Some(entry) = session.entries.iter_mut().rev().find(|e| e.id == entry_id) {
            entry.text.push_str(text);
        } else {
            session.entries.push(StoredEntry {
                id: entry_id,
                seq: first_seq,
                turn_id: Some(turn_id),
                kind,
                text: text.to_string(),
                tool: None,
                created_at_ms: now,
                settled: false,
            });
        }
        session.updated_at_ms = now;
    }

    fn tool_event_view(&mut self, session_id: &str, entry: &StoredEntry) -> Option<SnapshotTool> {
        let tool = entry.tool.as_ref()?;
        let input_string = Self::tool_input_string(tool);
        let input_bytes = input_string.len();
        let input_truncated = input_bytes > 600;
        let input_preview = if input_truncated {
            Some(preview_chars(&input_string, 600))
        } else if input_bytes > 0 {
            Some(input_string.clone())
        } else {
            None
        };
        let input_ref = if input_truncated && entry.settled {
            self.refs
                .get_or_create(session_id, &entry.id, "tool.input", &input_string)
        } else {
            None
        };
        let output_bytes = tool.output.len();
        let output_preview_truncated = output_bytes > TOOL_PREVIEW_CHARS;
        let output_preview = if output_preview_truncated {
            preview_chars(&tool.output, TOOL_PREVIEW_CHARS)
        } else {
            tool.output.clone()
        };
        let output_ref = if output_preview_truncated && entry.settled {
            self.refs
                .get_or_create(session_id, &entry.id, "tool.output", &tool.output)
        } else {
            None
        };
        Some(SnapshotTool {
            tool_call_id: tool.tool_call_id.clone(),
            title: tool.title.clone(),
            kind: tool.kind.clone(),
            status: tool.status.clone(),
            input_preview,
            input_ref,
            input_bytes,
            input_truncated,
            output_preview,
            output_ref,
            output_bytes,
            output_truncated: output_preview_truncated || tool.output_capture_truncated,
        })
    }

    pub(crate) fn note_tool_start(&mut self, input: ToolUpdateInput, now: i64) {
        let ToolUpdateInput {
            session_id,
            tool_call_id,
            title,
            kind,
            status,
            input: raw_input,
            output_text,
            locations,
        } = input;
        if tool_call_id.is_empty() {
            return;
        }
        let turn_id = match self.sessions.get(&session_id).and_then(|s| {
            s.active_turn
                .as_ref()
                .map(|t| t.turn_id.clone())
        }) {
            Some(id) => id,
            None => return,
        };
        self.ensure_outbox_running(&session_id, now);
        if let Some(session) = self.sessions.get_mut(&session_id) {
            for entry in session.entries.iter_mut() {
                if !entry.settled
                    && matches!(entry.kind, EntryKind::Assistant | EntryKind::Thinking)
                {
                    entry.settled = true;
                }
            }
        }
        let entry_id = self.next_local_id("entry");
        let status = status.unwrap_or_else(|| "pending".to_string());
        let mut output = output_text.unwrap_or_default();
        let mut capture_truncated = false;
        if output.len() > MAX_REF_BYTES {
            let (cut, did) = truncate_utf8_bytes(&output, MAX_REF_BYTES);
            output = cut;
            capture_truncated = did;
        }
        let settled = matches!(status.as_str(), "completed" | "failed");
        let tool = ToolState {
            tool_call_id: tool_call_id.clone(),
            title: title.unwrap_or_else(|| tool_call_id.clone()),
            kind: kind.unwrap_or_else(|| "other".to_string()),
            status: status.clone(),
            input: raw_input,
            output,
            output_capture_truncated: capture_truncated,
            locations: locations.unwrap_or_default(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let entry = StoredEntry {
            id: entry_id.clone(),
            seq: 0,
            turn_id: Some(turn_id.clone()),
            kind: EntryKind::Tool,
            text: String::new(),
            tool: Some(tool),
            created_at_ms: now,
            settled,
        };
        let view = self.tool_event_view(&session_id, &entry);
        let seq = self.emit(
            "tool.call.start",
            EventCategory::Delta,
            Some(&session_id),
            json!({
                "session_id": session_id,
                "entry_id": entry_id,
                "turn_id": turn_id,
                "tool": view,
            }),
        );
        if let Some(session) = self.sessions.get_mut(&session_id) {
            let mut entry = entry;
            entry.seq = seq;
            session.entries.push(entry);
            session.tool_entry_by_call.insert(tool_call_id, entry_id);
            session.updated_at_ms = now;
        }
    }

    pub(crate) fn note_tool_update(&mut self, input: ToolUpdateInput, now: i64) {
        let ToolUpdateInput {
            session_id,
            tool_call_id,
            title,
            kind,
            status,
            input: raw_input,
            output_text,
            locations,
        } = input;
        let entry_id = match self
            .sessions
            .get(&session_id)
            .and_then(|s| s.tool_entry_by_call.get(&tool_call_id).cloned())
        {
            Some(id) => id,
            None => {
                self.note_tool_start(
                    ToolUpdateInput {
                        session_id,
                        tool_call_id,
                        title,
                        kind,
                        status,
                        input: raw_input,
                        output_text,
                        locations,
                    },
                    now,
                );
                return;
            }
        };
        if self
            .sessions
            .get(&session_id)
            .map(|s| s.active_turn.is_some())
            .unwrap_or(false)
        {
            self.ensure_outbox_running(&session_id, now);
        }
        let turn_id = self
            .sessions
            .get(&session_id)
            .and_then(|s| s.active_turn.as_ref().map(|t| t.turn_id.clone()))
            .unwrap_or_default();
        {
            let Some(session) = self.sessions.get_mut(&session_id) else {
                return;
            };
            let Some(entry) = session.entries.iter_mut().find(|e| e.id == entry_id) else {
                return;
            };
            if let Some(tool) = entry.tool.as_mut() {
                if let Some(t) = title {
                    if !t.trim().is_empty() {
                        tool.title = t;
                    }
                }
                if let Some(k) = kind {
                    if !k.is_empty() {
                        tool.kind = k;
                    }
                }
                if let Some(s) = status {
                    if !s.is_empty() {
                        tool.status = s;
                    }
                }
                if let Some(inp) = raw_input {
                    tool.input = Some(inp);
                }
                if let Some(out) = output_text {
                    if out.len() > MAX_REF_BYTES {
                        let (cut, did) = truncate_utf8_bytes(&out, MAX_REF_BYTES);
                        tool.output = cut;
                        tool.output_capture_truncated = did;
                    } else {
                        tool.output = out;
                        tool.output_capture_truncated = false;
                    }
                }
                if let Some(locs) = locations {
                    tool.locations = locs;
                }
                tool.updated_at_ms = now;
                if matches!(tool.status.as_str(), "completed" | "failed") {
                    entry.settled = true;
                }
            }
            if !turn_id.is_empty() {
                entry.turn_id = Some(turn_id.clone());
            }
        }
        let entry = match self
            .sessions
            .get(&session_id)
            .and_then(|s| s.entries.iter().find(|e| e.id == entry_id).cloned())
        {
            Some(e) => e,
            None => return,
        };
        let view = self.tool_event_view(&session_id, &entry);
        let _ = self.emit(
            "tool.call.update",
            EventCategory::Delta,
            Some(&session_id),
            json!({
                "session_id": session_id,
                "entry_id": entry_id,
                "turn_id": turn_id,
                "tool": view,
            }),
        );
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.updated_at_ms = now;
        }
    }

    pub(crate) fn note_turn_completed_hint(
        &mut self,
        session_id: &str,
        prompt_id: Option<&str>,
        hint: TurnHint,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(session_id) else {
            return false;
        };
        let Some(active) = session.active_turn.as_mut() else {
            return false;
        };
        if let Some(pid) = prompt_id {
            if !pid.is_empty() && pid != active.turn_id {
                return false;
            }
        }
        if hint.stop_reason.is_some() {
            active.hint.stop_reason = hint.stop_reason;
        }
        if hint.agent_result.is_some() {
            active.hint.agent_result = hint.agent_result;
        }
        if hint.error_kind.is_some() {
            active.hint.error_kind = hint.error_kind;
        }
        if hint.usage.is_some() {
            active.hint.usage = hint.usage;
        }
        if hint.elapsed_ms.is_some() {
            active.hint.elapsed_ms = hint.elapsed_ms;
        }
        true
    }

    pub(crate) fn finish_turn(
        &mut self,
        session_id: &str,
        turn_id: &str,
        outcome: PromptOutcome,
        now: i64,
    ) -> Option<FinishTurnOutcome> {
        let (active, session_turn_epoch) = {
            let session = self.sessions.get(session_id)?;
            let active = session.active_turn.clone()?;
            if active.turn_id != turn_id {
                return None;
            }
            (active, session.turn_epoch)
        };
        let hint = active.hint.clone();
        let (response_stop, response_usage, prompt_err) = match outcome {
            PromptOutcome::Completed { stop_reason, usage } => (Some(stop_reason), usage, None),
            PromptOutcome::Failed(err) => (None, None, Some(err)),
        };
        let stop_reason = response_stop
            .filter(|s| !s.is_empty() && s != "unknown")
            .or_else(|| hint.stop_reason.clone())
            .unwrap_or_else(|| {
                if prompt_err.is_some() {
                    "error".to_string()
                } else {
                    "end_turn".to_string()
                }
            });
        let usage = response_usage.or(hint.usage.clone());
        let cancelled = active.cancel_requested || stop_reason == "cancelled";
        let failed = !cancelled
            && (prompt_err.is_some() || matches!(stop_reason.as_str(), "error" | "rate_limit"));
        let status = if cancelled {
            "cancelled"
        } else if failed {
            "failed"
        } else {
            "done"
        };
        let error: Option<String> = if failed {
            prompt_err
                .or_else(|| hint.agent_result.clone())
                .or_else(|| Some(format!("turn ended with stop_reason={stop_reason}")))
        } else {
            None
        };
        let elapsed_ms = hint.elapsed_ms.unwrap_or_else(|| {
            if now >= active.started_at_ms {
                (now - active.started_at_ms) as u64
            } else {
                0
            }
        });
        let terminal_state = match status {
            "cancelled" => OutboxState::Cancelled,
            "failed" => OutboxState::Failed,
            _ => OutboxState::Done,
        };
        if let Some(session) = self.sessions.get_mut(session_id) {
            for entry in session.entries.iter_mut() {
                if !entry.settled {
                    entry.settled = true;
                }
            }
        }
        self.expire_pending_for_session(
            session_id,
            InteractionStatus::Cancelled,
            "turn_finished",
            false,
            now,
        );
        let mut settle_ids: Vec<String> = vec![active.outbox_id.clone()];
        for record in self.outbox.values() {
            if record.session_id == session_id
                && record.id != active.outbox_id
                && record.delivery == OutboxDelivery::Steer
                && record.steered
                && matches!(record.state, OutboxState::Sent | OutboxState::Running)
            {
                settle_ids.push(record.id.clone());
            }
        }
        settle_ids.sort();
        settle_ids.dedup();
        for id in &settle_ids {
            if let Some(record) = self.outbox.get_mut(id) {
                if !matches!(
                    record.state,
                    OutboxState::Done | OutboxState::Failed | OutboxState::Cancelled
                ) {
                    record.state = terminal_state;
                    record.updated_at_ms = now;
                    record.completed_at_ms = Some(now);
                    record.error = error.clone();
                }
            }
            let _ = self.emit_outbox_updated(id);
        }
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.active_turn = None;
            session.last_turn_outcome = Some(status.to_string());
            session.last_error = error.clone();
            session.updated_at_ms = now;
        }
        let event_kind = match status {
            "cancelled" => "turn.cancelled",
            "failed" => "turn.failed",
            _ => "turn.completed",
        };
        let terminal_seq = self.emit(
            event_kind,
            EventCategory::Control,
            Some(session_id),
            json!({
                "session_id": session_id,
                "turn_id": turn_id,
                "outbox_id": active.outbox_id.clone(),
                "status": status,
                "stop_reason": stop_reason,
                "error": error,
                "agent_result": hint.agent_result,
                "error_kind": hint.error_kind,
                "usage": usage,
                "turn_epoch": session_turn_epoch,
                "started_at_ms": active.started_at_ms,
                "completed_at_ms": now,
                "elapsed_ms": elapsed_ms,
            }),
        );
        if status != "cancelled" {
            let (kind, rank, title, summary) = if status == "failed" {
                (
                    InboxKind::Failure,
                    2u8,
                    "Turn failed".to_string(),
                    short_preview(error.as_deref().unwrap_or("The turn failed"), 200),
                )
            } else {
                let summary_text = self
                    .sessions
                    .get(session_id)
                    .and_then(|s| s.last_turn_summary.clone())
                    .or_else(|| {
                        self.sessions.get(session_id).and_then(|s| {
                            s.entries
                                .iter()
                                .rev()
                                .find(|e| {
                                    e.kind == EntryKind::Assistant && !e.text.trim().is_empty()
                                })
                                .map(|e| short_preview(&e.text, 200))
                        })
                    })
                    .unwrap_or_else(|| "Turn completed".to_string());
                (
                    InboxKind::Completed,
                    3u8,
                    "Turn completed".to_string(),
                    summary_text,
                )
            };
            let session_title = self.inbox_session_title(session_id);
            let item = InboxItem {
                id: format!("inbox-turn-{turn_id}"),
                kind,
                session_id: session_id.to_string(),
                session_title,
                title,
                summary,
                status: InboxStatus::Open,
                attention_rank: rank,
                action_required: false,
                created_at_ms: now,
                updated_at_ms: now,
                interaction_id: None,
                outbox_id: Some(active.outbox_id.clone()),
                turn_id: Some(turn_id.to_string()),
                expires_at_ms: None,
                interaction: None,
                resolution: None,
            };
            self.upsert_inbox_open(item);
        }
        let _ = self.refresh_session(session_id, now);
        let dispatch_next = self.dispatch_next_locked(session_id, now);
        Some(FinishTurnOutcome {
            status: status.to_string(),
            event_seq: terminal_seq,
            dispatch_next,
        })
    }

    pub(crate) fn prepare_steer(
        &mut self,
        session_id: &str,
        text: &str,
        client_id: &str,
        command_id: &str,
        now: i64,
    ) -> Result<SteerPrep, ApiError> {
        if !self.agent_alive {
            return Err(ApiError::conflict(
                "AGENT_UNAVAILABLE",
                "agent process is not running",
            ));
        }
        let active_turn_id = {
            let session = self
                .sessions
                .get(session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            if !session.online {
                return Err(ApiError::conflict("SESSION_OFFLINE", "session is offline"));
            }
            session.active_turn.as_ref().map(|t| t.turn_id.clone())
        };
        if text.trim().is_empty() {
            return Err(ApiError::invalid("text must not be empty"));
        }
        if text.len() > MAX_PROMPT_BYTES {
            return Err(ApiError::invalid(format!(
                "text exceeds {MAX_PROMPT_BYTES} bytes"
            )));
        }
        let Some(active_turn_id) = active_turn_id else {
            let submit = self.prepare_submit(session_id, text, client_id, command_id, now)?;
            return Ok(SteerPrep::NewTurn { submit });
        };
        self.expire_pending_for_session(
            session_id,
            InteractionStatus::Expired,
            "turn_epoch_changed",
            true,
            now,
        );
        self.archive_informational_for_session(session_id, now);
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.turn_epoch = session.turn_epoch.saturating_add(1);
        }
        let outbox_id = self.next_local_id("outbox");
        let record = OutboxRecord {
            id: outbox_id.clone(),
            turn_id: active_turn_id.clone(),
            session_id: session_id.to_string(),
            command_id: command_id.to_string(),
            client_id: client_id.to_string(),
            text: text.to_string(),
            text_preview: short_preview(text, PROMPT_PREVIEW_CHARS),
            text_bytes: text.len(),
            state: OutboxState::Sent,
            delivery: OutboxDelivery::Steer,
            steered: false,
            created_at_ms: now,
            updated_at_ms: now,
            sent_at_ms: Some(now),
            completed_at_ms: None,
            accepted_seq: 0,
            error: None,
        };
        self.push_outbox(record);
        let _ = self.emit_outbox_updated(&outbox_id);
        Ok(SteerPrep::Existing {
            session_id: session_id.to_string(),
            active_turn_id,
            outbox_id,
        })
    }

    pub(crate) fn complete_steer_existing(
        &mut self,
        session_id: &str,
        active_turn_id: &str,
        outbox_id: &str,
        now: i64,
    ) -> Result<SteerDone, ApiError> {
        let active_matches = self
            .sessions
            .get(session_id)
            .and_then(|s| s.active_turn.as_ref())
            .map(|t| t.turn_id == active_turn_id)
            .unwrap_or(false);
        if !active_matches {
            self.fail_steer(
                outbox_id,
                "active turn ended before interject completed",
                now,
            );
            return Err(ApiError::conflict(
                "TURN_NOT_ACTIVE",
                "active turn ended before interject completed",
            ));
        }
        let seq = self.complete_interject_locked(
            session_id,
            active_turn_id,
            &[outbox_id.to_string()],
            now,
        )?;
        let (turn_id, state) = self
            .outbox
            .get(outbox_id)
            .map(|r| (r.turn_id.clone(), r.state))
            .unwrap_or((active_turn_id.to_string(), OutboxState::Sent));
        Ok(SteerDone {
            outbox_id: outbox_id.to_string(),
            turn_id,
            accepted_seq: seq,
            state,
            steered: true,
        })
    }

    pub(crate) fn fail_steer(&mut self, outbox_id: &str, error: &str, now: i64) {
        let changed = match self.outbox.get_mut(outbox_id) {
            Some(record) => {
                if matches!(
                    record.state,
                    OutboxState::Done | OutboxState::Failed | OutboxState::Cancelled
                ) {
                    false
                } else {
                    record.state = OutboxState::Failed;
                    record.error = Some(error.to_string());
                    record.updated_at_ms = now;
                    record.completed_at_ms = Some(now);
                    true
                }
            }
            None => false,
        };
        if changed {
            let session_id = self.outbox.get(outbox_id).map(|r| r.session_id.clone());
            let _ = self.emit_outbox_updated(outbox_id);
            if let Some(sid) = session_id {
                let _ = self.refresh_session(&sid, now);
            }
        }
    }

    fn complete_interject_locked(
        &mut self,
        session_id: &str,
        active_turn_id: &str,
        outbox_ids: &[String],
        now: i64,
    ) -> Result<u64, ApiError> {
        let active_matches = self
            .sessions
            .get(session_id)
            .and_then(|s| s.active_turn.as_ref())
            .map(|t| t.turn_id == active_turn_id)
            .unwrap_or(false);
        if !active_matches {
            return Err(ApiError::conflict(
                "TURN_NOT_ACTIVE",
                "active turn is no longer running",
            ));
        }
        if outbox_ids.is_empty() {
            return Err(ApiError::invalid("no outbox items to deliver"));
        }
        let mut combined_parts: Vec<String> = Vec::with_capacity(outbox_ids.len());
        for id in outbox_ids {
            let record = self
                .outbox
                .get(id)
                .ok_or_else(|| ApiError::not_found("OUTBOX_NOT_FOUND", "outbox item not found"))?;
            if record.session_id != session_id {
                return Err(ApiError::invalid(
                    "outbox item does not belong to this session",
                ));
            }
            combined_parts.push(record.text.clone());
        }
        let text = combined_parts.join("\n\n");
        let entry_id = self.next_local_id("entry");
        let seq = self.emit(
            "message.user",
            EventCategory::Control,
            Some(session_id),
            json!({
                "session_id": session_id,
                "turn_id": active_turn_id,
                "outbox_id": outbox_ids.first().cloned(),
                "outbox_ids": outbox_ids,
                "entry_id": entry_id,
                "text": &text,
                "steered": true,
                "created_at_ms": now,
            }),
        );
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.entries.push(StoredEntry {
                id: entry_id,
                seq,
                turn_id: Some(active_turn_id.to_string()),
                kind: EntryKind::User,
                text,
                tool: None,
                created_at_ms: now,
                settled: true,
            });
            session.updated_at_ms = now;
        }
        for id in outbox_ids {
            if let Some(record) = self.outbox.get_mut(id) {
                record.turn_id = active_turn_id.to_string();
                record.delivery = OutboxDelivery::Steer;
                record.steered = true;
                record.state = OutboxState::Sent;
                record.sent_at_ms = record.sent_at_ms.or(Some(now));
                record.updated_at_ms = now;
                record.accepted_seq = seq;
            }
            let _ = self.emit_outbox_updated(id);
        }
        let _ = self.emit_queue_updated(session_id);
        let _ = self.refresh_session(session_id, now);
        Ok(seq)
    }

    pub(crate) fn precheck_run_now(
        &mut self,
        outbox_id: &str,
        now: i64,
    ) -> Result<RunNowPlan, ApiError> {
        if !self.agent_alive {
            return Err(ApiError::conflict(
                "AGENT_UNAVAILABLE",
                "agent process is not running",
            ));
        }
        let (session_id, state, delivery, text) = {
            let record = self
                .outbox
                .get(outbox_id)
                .ok_or_else(|| ApiError::not_found("OUTBOX_NOT_FOUND", "outbox item not found"))?;
            (
                record.session_id.clone(),
                record.state,
                record.delivery,
                record.text.clone(),
            )
        };
        if state != OutboxState::Queued || delivery != OutboxDelivery::Prompt {
            return Err(ApiError::conflict(
                "OUTBOX_NOT_QUEUED",
                "outbox item is not queued",
            )
            .with_data(json!({ "outbox_id": outbox_id, "state": state })));
        }
        let (online, active_turn_id) = {
            let session = self
                .sessions
                .get(&session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            (session.online, session.active_turn.as_ref().map(|t| t.turn_id.clone()))
        };
        if !online {
            return Err(ApiError::conflict("SESSION_OFFLINE", "session is offline"));
        }
        self.expire_pending_for_session(
            &session_id,
            InteractionStatus::Expired,
            "turn_epoch_changed",
            true,
            now,
        );
        self.archive_informational_for_session(&session_id, now);
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.turn_epoch = session.turn_epoch.saturating_add(1);
        }
        match active_turn_id {
            Some(active_turn_id) => Ok(RunNowPlan::Interject {
                session_id,
                active_turn_id,
                outbox_id: outbox_id.to_string(),
                text,
            }),
            None => {
                let dispatch = self.activate_outbox_locked(outbox_id, now);
                let turn_id = self
                    .outbox
                    .get(outbox_id)
                    .map(|r| r.turn_id.clone())
                    .unwrap_or_default();
                Ok(RunNowPlan::Dispatched {
                    outbox_id: outbox_id.to_string(),
                    turn_id,
                    dispatch,
                })
            }
        }
    }

    pub(crate) fn complete_run_now_interject(
        &mut self,
        session_id: &str,
        active_turn_id: &str,
        outbox_id: &str,
        now: i64,
    ) -> Result<SteerDone, ApiError> {
        let active_matches = self
            .sessions
            .get(session_id)
            .and_then(|s| s.active_turn.as_ref())
            .map(|t| t.turn_id == active_turn_id)
            .unwrap_or(false);
        if !active_matches {
            return Err(ApiError::conflict(
                "TURN_NOT_ACTIVE",
                "active turn is no longer running",
            ));
        }
        let state = self
            .outbox
            .get(outbox_id)
            .map(|r| r.state)
            .ok_or_else(|| ApiError::not_found("OUTBOX_NOT_FOUND", "outbox item not found"))?;
        if state != OutboxState::Queued {
            return Err(ApiError::conflict(
                "OUTBOX_NOT_QUEUED",
                "outbox item is no longer queued",
            )
            .with_data(json!({ "outbox_id": outbox_id, "state": state })));
        }
        let seq = self.complete_interject_locked(
            session_id,
            active_turn_id,
            &[outbox_id.to_string()],
            now,
        )?;
        Ok(SteerDone {
            outbox_id: outbox_id.to_string(),
            turn_id: active_turn_id.to_string(),
            accepted_seq: seq,
            state: OutboxState::Sent,
            steered: true,
        })
    }

    pub(crate) fn precheck_run_all(
        &mut self,
        session_id: &str,
        now: i64,
    ) -> Result<RunAllPlan, ApiError> {
        if !self.agent_alive {
            return Err(ApiError::conflict(
                "AGENT_UNAVAILABLE",
                "agent process is not running",
            ));
        }
        let (online, active_turn_id) = {
            let session = self
                .sessions
                .get(session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            (session.online, session.active_turn.as_ref().map(|t| t.turn_id.clone()))
        };
        if !online {
            return Err(ApiError::conflict("SESSION_OFFLINE", "session is offline"));
        }
        let mut queued: Vec<(i64, String, String)> = self
            .outbox
            .values()
            .filter(|o| {
                o.session_id == session_id
                    && o.state == OutboxState::Queued
                    && o.delivery == OutboxDelivery::Prompt
            })
            .map(|o| (o.created_at_ms, o.id.clone(), o.text.clone()))
            .collect();
        queued.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        if queued.is_empty() {
            return Err(ApiError::conflict(
                "QUEUE_EMPTY",
                "the session queue is empty",
            ));
        }
        let outbox_ids: Vec<String> = queued.iter().map(|(_, id, _)| id.clone()).collect();
        let combined_text = queued
            .iter()
            .map(|(_, _, t)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        if active_turn_id.is_some() && combined_text.len() > MAX_PROMPT_BYTES {
            return Err(ApiError::invalid(
                "queued messages are too large to interject together",
            ));
        }
        self.expire_pending_for_session(
            session_id,
            InteractionStatus::Expired,
            "turn_epoch_changed",
            true,
            now,
        );
        self.archive_informational_for_session(session_id, now);
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.turn_epoch = session.turn_epoch.saturating_add(1);
        }
        match active_turn_id {
            Some(active_turn_id) => Ok(RunAllPlan::Interject {
                session_id: session_id.to_string(),
                active_turn_id,
                outbox_ids,
                text: combined_text,
            }),
            None => {
                let dispatch = self.dispatch_next_locked(session_id, now);
                Ok(RunAllPlan::Dispatched { dispatch })
            }
        }
    }

    pub(crate) fn complete_run_all_interject(
        &mut self,
        session_id: &str,
        active_turn_id: &str,
        outbox_ids: &[String],
        now: i64,
    ) -> Result<Value, ApiError> {
        let active_matches = self
            .sessions
            .get(session_id)
            .and_then(|s| s.active_turn.as_ref())
            .map(|t| t.turn_id == active_turn_id)
            .unwrap_or(false);
        if !active_matches {
            return Err(ApiError::conflict(
                "TURN_NOT_ACTIVE",
                "active turn is no longer running",
            ));
        }
        if outbox_ids.is_empty() {
            return Err(ApiError::invalid("no outbox items to deliver"));
        }
        for id in outbox_ids {
            let record = self
                .outbox
                .get(id)
                .ok_or_else(|| ApiError::not_found("OUTBOX_NOT_FOUND", "outbox item not found"))?;
            if record.state != OutboxState::Queued {
                return Err(ApiError::conflict(
                    "OUTBOX_NOT_QUEUED",
                    "outbox item is no longer queued",
                )
                .with_data(json!({ "outbox_id": id, "state": record.state })));
            }
        }
        let seq =
            self.complete_interject_locked(session_id, active_turn_id, outbox_ids, now)?;
        Ok(json!({
            "session_id": session_id,
            "turn_id": active_turn_id,
            "outbox_id": outbox_ids.first().cloned(),
            "outbox_ids": outbox_ids,
            "accepted_seq": seq,
            "state": "sent",
            "steered": true,
            "count": outbox_ids.len(),
        }))
    }

    pub(crate) fn cancel_turn(
        &mut self,
        session_id: &str,
        now: i64,
    ) -> Result<Value, ApiError> {
        let (turn_id, turn_epoch, already) = {
            let session = self
                .sessions
                .get(session_id)
                .ok_or_else(|| ApiError::not_found("SESSION_NOT_FOUND", "session not found"))?;
            let active = session
                .active_turn
                .as_ref()
                .ok_or_else(|| ApiError::conflict("NO_ACTIVE_TURN", "session has no active turn"))?;
            (
                active.turn_id.clone(),
                session.turn_epoch,
                active.cancel_requested,
            )
        };
        if !already {
            if let Some(session) = self.sessions.get_mut(session_id) {
                if let Some(active) = session.active_turn.as_mut() {
                    active.cancel_requested = true;
                }
                session.updated_at_ms = now;
            }
            self.expire_pending_for_session(
                session_id,
                InteractionStatus::Cancelled,
                "turn_cancelled",
                true,
                now,
            );
            let _ = self.refresh_session(session_id, now);
        }
        Ok(json!({
            "session_id": session_id,
            "turn_id": turn_id,
            "turn_epoch": turn_epoch,
            "cancel_requested": true,
        }))
    }

    pub(crate) fn handle_agent_exit(&mut self, reason: &str, now: i64) {
        if !self.agent_alive {
            return;
        }
        self.agent_alive = false;
        let session_ids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in &session_ids {
            self.expire_pending_for_session(
                sid,
                InteractionStatus::Cancelled,
                "agent_exited",
                false,
                now,
            );
        }
        let active_turns: Vec<(String, ActiveTurn)> = self
            .sessions
            .iter()
            .filter_map(|(sid, s)| s.active_turn.as_ref().map(|t| (sid.clone(), t.clone())))
            .collect();
        let mut nonterminal: Vec<String> = self
            .outbox
            .values()
            .filter(|o| {
                matches!(
                    o.state,
                    OutboxState::Queued | OutboxState::Sent | OutboxState::Running
                )
            })
            .map(|o| o.id.clone())
            .collect();
        nonterminal.sort();
        for id in &nonterminal {
            if let Some(record) = self.outbox.get_mut(id) {
                record.state = OutboxState::Failed;
                record.error = Some(reason.to_string());
                record.updated_at_ms = now;
                record.completed_at_ms = Some(now);
            }
            let _ = self.emit_outbox_updated(id);
        }
        for (session_id, active) in &active_turns {
            let turn_epoch = self
                .sessions
                .get(session_id)
                .map(|s| s.turn_epoch)
                .unwrap_or(0);
            if let Some(session) = self.sessions.get_mut(session_id) {
                for entry in session.entries.iter_mut() {
                    if !entry.settled {
                        entry.settled = true;
                    }
                }
                session.active_turn = None;
                session.last_turn_outcome = Some("failed".to_string());
                session.last_error = Some(reason.to_string());
                session.updated_at_ms = now;
            }
            let _ = self.emit(
                "turn.failed",
                EventCategory::Control,
                Some(session_id),
                json!({
                    "session_id": session_id,
                    "turn_id": active.turn_id,
                    "outbox_id": active.outbox_id,
                    "status": "failed",
                    "stop_reason": "agent_exit",
                    "error": reason,
                    "turn_epoch": turn_epoch,
                    "started_at_ms": active.started_at_ms,
                    "completed_at_ms": now,
                    "elapsed_ms": if now >= active.started_at_ms { (now - active.started_at_ms) as u64 } else { 0 },
                    "usage": Value::Null,
                }),
            );
            let session_title = self.inbox_session_title(session_id);
            let item = InboxItem {
                id: format!("inbox-turn-{}", active.turn_id),
                kind: InboxKind::Failure,
                session_id: session_id.clone(),
                session_title,
                title: "Turn failed".to_string(),
                summary: short_preview(reason, 200),
                status: InboxStatus::Open,
                attention_rank: 2,
                action_required: false,
                created_at_ms: now,
                updated_at_ms: now,
                interaction_id: None,
                outbox_id: Some(active.outbox_id.clone()),
                turn_id: Some(active.turn_id.clone()),
                expires_at_ms: None,
                interaction: None,
                resolution: None,
            };
            self.upsert_inbox_open(item);
        }
        self.outgoing_replies.clear();
        for sid in &session_ids {
            if let Some(session) = self.sessions.get_mut(sid) {
                session.online = false;
            }
            let _ = self.refresh_session(sid, now);
        }
        let _ = self.emit(
            "agent.exited",
            EventCategory::Control,
            None,
            json!({ "agent_alive": false, "reason": reason, "at_ms": now }),
        );
    }
}

#[derive(Debug, Clone)]
struct PageEntryState {
    included: bool,
    text_trimmed: bool,
    output_trimmed: bool,
}
