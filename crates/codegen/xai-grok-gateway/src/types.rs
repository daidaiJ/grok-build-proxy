use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: &str = "grok-gateway/1";
pub const DEFAULT_BYTE_BUDGET: usize = 200_000;
pub const MIN_BYTE_BUDGET: usize = 16_000;
pub const MAX_BYTE_BUDGET: usize = 900_000;
pub const DEFAULT_MESSAGE_LIMIT: usize = 10;
pub const MAX_MESSAGE_LIMIT: usize = 100;
pub const REPLAY_MAX_EVENTS: usize = 500;
pub const REPLAY_MAX_BYTES: usize = 1_000_000;
pub const MAX_FRAME_BYTES: usize = 1_000_000;
pub const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
pub const MAX_REF_BYTES: usize = 2 * 1024 * 1024;
pub const REF_CHUNK_BYTES: usize = 256 * 1024;
pub const MAX_REFS: usize = 64;
pub const MAX_REF_STORE_BYTES: usize = 8 * 1024 * 1024;
pub const LEDGER_CAPACITY: usize = 256;
pub const SETTLED_CAPACITY: usize = 256;
pub const MAX_INBOX_ITEMS: usize = 200;
pub const MAX_OUTBOX_ITEMS: usize = 500;
pub const PREVIEW_CHARS: usize = 280;
pub const REF_PREVIEW_CHARS: usize = 180;
pub const EVENT_TEXT_CHUNK_CHARS: usize = 8_000;
pub const TOOL_PREVIEW_CHARS: usize = 2_000;
pub const INTERACTION_DETAIL_MAX_CHARS: usize = 16_000;
pub const PROMPT_PREVIEW_CHARS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventCategory {
    Delta,
    Control,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventEnvelope {
    pub event_id: String,
    pub seq: u64,
    pub log_epoch: String,
    pub ts_ms: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub category: EventCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_client_id: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Queued,
    Running,
    WaitingApproval,
    WaitingInput,
    Error,
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardColumn {
    NeedsYou,
    Running,
    Queued,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    Queued,
    Sent,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxDelivery {
    Prompt,
    Steer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    Permission,
    Question,
    PlanApproval,
    Elicitation,
}

impl InteractionKind {
    pub fn inbox_kind(self) -> InboxKind {
        match self {
            Self::Permission => InboxKind::Approval,
            Self::Question => InboxKind::Question,
            Self::PlanApproval => InboxKind::PlanApproval,
            Self::Elicitation => InboxKind::Elicitation,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionStatus {
    Pending,
    Approved,
    Rejected,
    Answered,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxKind {
    Approval,
    Question,
    PlanApproval,
    Elicitation,
    Failure,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxStatus {
    Open,
    Archived,
}

// ── Public projections ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub workspace: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub rev: u64,
    pub status: SessionStatus,
    pub column: BoardColumn,
    pub attention_rank: u8,
    pub attention_reasons: Vec<String>,
    pub in_flight: bool,
    pub pending_count: usize,
    pub queue_len: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_outbox_id: Option<String>,
    pub cancelling: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub online: bool,
    pub archived: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceCounts {
    pub workspace: String,
    pub waiting: usize,
    pub in_flight: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RefMeta {
    pub ref_id: String,
    pub field: String,
    pub entry_id: String,
    pub hash: String,
    pub size_bytes: usize,
    pub preview_bytes: usize,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotTool {
    pub tool_call_id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_ref: Option<RefMeta>,
    pub input_bytes: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub input_truncated: bool,
    pub output_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<RefMeta>,
    pub output_bytes: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub output_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotEntry {
    pub id: String,
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub kind: String,
    pub created_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_ref: Option<RefMeta>,
    pub text_bytes: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub text_truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub live: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<SnapshotTool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub session_id: String,
    pub generated_at_ms: i64,
    pub latest_seq: u64,
    pub log_epoch: String,
    pub messages: Vec<SnapshotEntry>,
    pub refs: Vec<RefMeta>,
    pub has_older: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_seq: Option<u64>,
    pub truncated: bool,
    pub byte_budget: usize,
    pub message_limit: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct InteractionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuestionOptionView {
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuestionView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub question: String,
    pub options: Vec<QuestionOptionView>,
    pub multi_select: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ElicitationView {
    pub server_name: String,
    pub message: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InteractionResolution {
    pub status: InteractionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    pub resolved_at_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Interaction {
    pub id: String,
    pub session_id: String,
    pub tool_call_id: String,
    pub kind: InteractionKind,
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<InteractionOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<QuestionView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_content: Option<String>,
    pub plan_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<ElicitationView>,
    pub status: InteractionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub turn_epoch: u64,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<InteractionResolution>,
    #[serde(skip)]
    pub request_id: Option<Value>,
    #[serde(skip)]
    pub inbox_item_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InboxItem {
    pub id: String,
    pub kind: InboxKind,
    pub session_id: String,
    pub session_title: String,
    pub title: String,
    pub summary: String,
    pub status: InboxStatus,
    pub attention_rank: u8,
    pub action_required: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interaction_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbox_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interaction: Option<Interaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<InteractionResolution>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutboxItem {
    pub id: String,
    pub turn_id: String,
    pub session_id: String,
    pub session_title: String,
    pub command_id: String,
    pub client_id: String,
    pub text_preview: String,
    pub text_bytes: usize,
    pub state: OutboxState,
    pub delivery: OutboxDelivery,
    pub steered: bool,
    pub can_steer: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
    pub accepted_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueItem {
    pub id: String,
    pub state: OutboxState,
    pub can_steer: bool,
    pub text_preview: String,
    pub created_at_ms: i64,
    pub command_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandLedgerInfo {
    pub capacity: usize,
    pub size: usize,
    pub evicted_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eviction_horizon: Option<u64>,
    pub degraded: bool,
}

// ── Request params ──────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct SessionAttachParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    #[serde(default, alias = "messageLimit")]
    pub message_limit: Option<usize>,
    #[serde(default, alias = "byteBudget")]
    pub byte_budget: Option<usize>,
    #[serde(default, alias = "lastSeq")]
    pub last_seq: Option<u64>,
    #[serde(default, alias = "logEpoch")]
    pub log_epoch: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EventsOlderParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    #[serde(alias = "beforeSeq")]
    pub before_seq: u64,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default, alias = "byteBudget")]
    pub byte_budget: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct EventsPullParams {
    #[serde(default, alias = "sessionId")]
    pub session_id: Option<String>,
    #[serde(default, alias = "fromSeq")]
    pub from_seq: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default, alias = "logEpoch")]
    pub log_epoch: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RefsGetParams {
    #[serde(alias = "refId")]
    pub ref_id: String,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateSessionParams {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SessionRenameParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    pub title: String,
    #[serde(default, alias = "expectedVersion")]
    pub expected_version: Option<u64>,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TurnSubmitParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    pub text: String,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TurnSteerParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    pub text: String,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TurnCancelParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QueueRunNowParams {
    #[serde(alias = "outboxId")]
    pub outbox_id: String,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QueueRunAllParams {
    #[serde(alias = "sessionId")]
    pub session_id: String,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ApprovalRespondParams {
    #[serde(default, alias = "approvalId", alias = "interaction_id", alias = "interactionId")]
    pub approval_id: String,
    #[serde(default, alias = "optionId")]
    pub option_id: Option<String>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default, alias = "turnEpoch")]
    pub turn_epoch: Option<u64>,
    #[serde(default)]
    pub feedback: Option<String>,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct InteractionRespondParams {
    #[serde(default, alias = "interactionId", alias = "approval_id", alias = "approvalId")]
    pub interaction_id: String,
    #[serde(default, alias = "optionId")]
    pub option_id: Option<String>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default, alias = "turnEpoch")]
    pub turn_epoch: Option<u64>,
    #[serde(default)]
    pub answers: Option<Value>,
    #[serde(default)]
    pub annotations: Option<Value>,
    #[serde(default)]
    pub feedback: Option<String>,
    #[serde(default)]
    pub content: Option<Value>,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct InboxArchiveParams {
    #[serde(alias = "itemId")]
    pub item_id: String,
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CommandsQueryParams {
    #[serde(default, alias = "commandIds", alias = "command_ids")]
    pub command_ids: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SessionsQueryParams {
    #[serde(default, alias = "ifNoneMatchRev")]
    pub if_none_match_rev: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct InboxQueryParams {
    #[serde(default, alias = "includeArchived")]
    pub include_archived: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct OutboxQueryParams {
    #[serde(default, alias = "sessionId")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ApiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("INVALID_REQUEST", message)
    }

    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("INTERNAL", message)
    }
}

