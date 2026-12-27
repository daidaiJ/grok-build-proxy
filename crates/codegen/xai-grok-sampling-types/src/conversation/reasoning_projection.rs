//! Request-local reasoning projection.
//!
//! Mirrors the Responses/Anthropic replay rules:
//! - model/provider-bound reasoning (encrypted content / thinking signature) is dropped
//!   when the assistant that produced it was recorded under a different model or backend;
//! - provider reasoning ids without encrypted content are dropped for histories whose
//!   source identity is known (synthesized plain-text reasoning keeps an empty id and stays);
//! - inline reasoning with no text or tool call following it is dropped;
//! - the last assistant marked `reasoning_reset` drops every encrypted/signed reasoning
//!   item before it except its own preceding reasoning run.

use super::ConversationItem;
use crate::rs;
use crate::types::ApiBackend;

fn has_encrypted_content(r: &rs::ReasoningItem) -> bool {
    r.encrypted_content
        .as_deref()
        .is_some_and(|s| !s.is_empty())
}

/// Remove every reasoning item carrying non-empty encrypted content from a request copy.
/// Returns the number of removed items.
pub fn strip_encrypted_reasoning(items: &mut Vec<ConversationItem>) -> usize {
    let before = items.len();
    items.retain(|item| match item {
        ConversationItem::Reasoning(r) => !has_encrypted_content(r),
        _ => true,
    });
    before - items.len()
}

/// Index of the assistant item owning the reasoning item at `reasoning_idx`:
/// the next assistant before a hard turn boundary (system/user/tool result).
fn owning_assistant(items: &[ConversationItem], reasoning_idx: usize) -> Option<usize> {
    for (j, item) in items.iter().enumerate().skip(reasoning_idx + 1) {
        match item {
            ConversationItem::Reasoning(_) | ConversationItem::BackendToolCall(_) => continue,
            ConversationItem::Assistant(_) => return Some(j),
            ConversationItem::System(_)
            | ConversationItem::User(_)
            | ConversationItem::ToolResult(_) => return None,
        }
    }
    None
}

/// Whether some text or tool call follows the reasoning item in request order
/// within the same assistant response.
fn reasoning_has_following_output(items: &[ConversationItem], reasoning_idx: usize) -> bool {
    for item in items.iter().skip(reasoning_idx + 1) {
        match item {
            ConversationItem::Reasoning(_) => continue,
            ConversationItem::BackendToolCall(_) => return true,
            ConversationItem::Assistant(a) => {
                return !a.content.is_empty() || !a.tool_calls.is_empty();
            }
            ConversationItem::System(_)
            | ConversationItem::User(_)
            | ConversationItem::ToolResult(_) => return false,
        }
    }
    false
}

/// Mask parallel to `items`; `true` marks an item to drop before serializing a request.
pub(crate) fn reasoning_projection_mask(
    items: &[ConversationItem],
    target_backend: ApiBackend,
    target_model: Option<&str>,
) -> Vec<bool> {
    let mut mask = vec![false; items.len()];

    let marker = items.iter().enumerate().rev().find_map(|(i, item)| match item {
        ConversationItem::Assistant(a) if a.reasoning_reset => Some(i),
        _ => None,
    });

    for (i, item) in items.iter().enumerate() {
        let ConversationItem::Reasoning(r) = item else {
            continue;
        };
        let encrypted = has_encrypted_content(r);
        let owner = owning_assistant(items, i);
        let marked_own = marker.is_some_and(|m| owner == Some(m));

        // Encrypted/signed reasoning before the reset marker stays out, except
        // the reasoning run produced by the repaired retry itself.
        if let Some(marker_idx) = marker
            && i < marker_idx
            && !marked_own
            && encrypted
        {
            mask[i] = true;
            continue;
        }

        if !reasoning_has_following_output(items, i) {
            mask[i] = true;
            continue;
        }

        let Some(owner_idx) = owner else {
            continue;
        };
        let ConversationItem::Assistant(a) = &items[owner_idx] else {
            continue;
        };
        let source_identity_known = a.model_id.is_some() || a.api_backend.is_some();

        // Provider reasoning id without encrypted content cannot replay statelessly.
        // Synthesized plain-text reasoning has an empty id; history without any
        // source identity keeps the legacy inline behavior.
        if source_identity_known && !r.id.is_empty() && !encrypted {
            mask[i] = true;
            continue;
        }

        if encrypted {
            if let (Some(src), Some(tgt)) = (a.model_id.as_deref(), target_model)
                && src != tgt
            {
                mask[i] = true;
                continue;
            }
            if let Some(src_backend) = &a.api_backend
                && src_backend != &target_backend
            {
                mask[i] = true;
            }
        }
    }

    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::AssistantItem;

    fn reasoning(id: &str, text: &str, encrypted: Option<&str>) -> ConversationItem {
        ConversationItem::Reasoning(rs::ReasoningItem {
            id: id.to_string(),
            summary: if text.is_empty() {
                vec![]
            } else {
                vec![rs::SummaryPart::SummaryText(rs::SummaryTextContent {
                    text: text.to_string(),
                })]
            },
            content: None,
            encrypted_content: encrypted.map(str::to_owned),
            status: None,
        })
    }

    fn assistant(
        content: &str,
        model: Option<&str>,
        backend: Option<ApiBackend>,
        reset: bool,
    ) -> ConversationItem {
        ConversationItem::Assistant(AssistantItem {
            content: content.into(),
            tool_calls: Vec::new(),
            model_id: model.map(str::to_owned),
            model_fingerprint: None,
            reasoning_effort: None,
            api_backend: backend,
            reasoning_reset: reset,
        })
    }

    fn kept(
        items: Vec<ConversationItem>,
        target: ApiBackend,
        model: Option<&str>,
    ) -> Vec<ConversationItem> {
        let mask = reasoning_projection_mask(&items, target, model);
        items
            .into_iter()
            .zip(mask)
            .filter_map(|(item, drop)| (!drop).then_some(item))
            .collect()
    }

    fn reasoning_count(items: &[ConversationItem]) -> usize {
        items
            .iter()
            .filter(|i| matches!(i, ConversationItem::Reasoning(_)))
            .count()
    }

    #[test]
    fn cross_model_drops_only_encrypted_reasoning() {
        let items = vec![
            ConversationItem::user("hi"),
            reasoning("rs_1", "thought", Some("enc")),
            reasoning("", "plain", None),
            assistant("answer", Some("model-a"), Some(ApiBackend::Responses), false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-b"));
        assert_eq!(reasoning_count(&kept), 1);
        let Some(ConversationItem::Reasoning(r)) = kept.get(1) else {
            panic!("plain-text reasoning must survive: {kept:?}");
        };
        assert_eq!(r.encrypted_content, None);
    }

    #[test]
    fn same_model_and_backend_is_unchanged() {
        let items = vec![
            ConversationItem::user("hi"),
            reasoning("rs_1", "thought", Some("enc")),
            assistant("answer", Some("model-a"), Some(ApiBackend::Responses), false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-a"));
        assert_eq!(reasoning_count(&kept), 1);
    }

    #[test]
    fn cross_backend_drops_encrypted_reasoning() {
        let items = vec![
            ConversationItem::user("hi"),
            reasoning("", "thought", Some("sig")),
            assistant("answer", Some("model-a"), Some(ApiBackend::Messages), false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-a"));
        assert_eq!(reasoning_count(&kept), 0);
    }

    #[test]
    fn missing_source_identity_keeps_reasoning() {
        let items = vec![
            ConversationItem::user("hi"),
            reasoning("rs_1", "thought", None),
            assistant("answer", None, None, false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-b"));
        assert_eq!(reasoning_count(&kept), 1);
    }

    #[test]
    fn id_without_encrypted_drops_when_source_identity_known() {
        let items = vec![
            ConversationItem::user("hi"),
            reasoning("rs_1", "thought", None),
            assistant("answer", Some("model-a"), Some(ApiBackend::Responses), false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-a"));
        assert_eq!(reasoning_count(&kept), 0);
    }

    #[test]
    fn trailing_reasoning_without_output_is_dropped() {
        let items = vec![
            ConversationItem::user("hi"),
            reasoning("", "thought", Some("enc")),
            assistant("", Some("model-a"), Some(ApiBackend::Responses), false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-a"));
        assert_eq!(reasoning_count(&kept), 0);
    }

    #[test]
    fn reset_marker_drops_earlier_encrypted_but_keeps_marked_turn() {
        let items = vec![
            ConversationItem::user("u1"),
            reasoning("r1", "old", Some("enc1")),
            assistant("a1", Some("model-a"), Some(ApiBackend::Responses), false),
            ConversationItem::user("u2"),
            reasoning("r2", "kept", Some("enc2")),
            assistant("a2", Some("model-a"), Some(ApiBackend::Responses), true),
            ConversationItem::user("u3"),
            reasoning("r3", "new", Some("enc3")),
            assistant("a3", Some("model-a"), Some(ApiBackend::Responses), false),
        ];
        let kept = kept(items, ApiBackend::Responses, Some("model-a"));
        let ids: Vec<&str> = kept
            .iter()
            .filter_map(|i| match i {
                ConversationItem::Reasoning(r) => Some(r.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["r2", "r3"]);
    }

    #[test]
    fn strip_encrypted_reasoning_removes_only_encrypted_items() {
        let mut items = vec![
            ConversationItem::user("hi"),
            reasoning("r1", "thought", Some("enc")),
            reasoning("", "plain", None),
            assistant("answer", Some("model-a"), Some(ApiBackend::Responses), false),
        ];
        let removed = strip_encrypted_reasoning(&mut items);
        assert_eq!(removed, 1);
        assert_eq!(reasoning_count(&items), 1);
        assert_eq!(
            strip_encrypted_reasoning(&mut items),
            0,
            "second call must be a no-op"
        );
    }
}
