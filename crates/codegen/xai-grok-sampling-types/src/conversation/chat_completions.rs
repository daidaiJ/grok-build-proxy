use super::*;

impl From<ChatRequestMessage> for ConversationItem {
    fn from(msg: ChatRequestMessage) -> Self {
        match msg.role {
            Role::System => ConversationItem::System(SystemItem {
                content: Arc::<str>::from(msg.text_content()),
                synthetic_reason: SyntheticReason::Primary,
            }),
            Role::User => {
                let parts = msg
                    .content
                    .blocks()
                    .into_iter()
                    .map(|block| match block {
                        ChatContentBlock::Text { text } => ContentPart::Text {
                            text: Arc::<str>::from(text),
                        },
                        ChatContentBlock::ImageUrl { image_url } => ContentPart::Image {
                            url: Arc::<str>::from(image_url.url),
                        },
                    })
                    .collect();
                ConversationItem::User(UserItem {
                    content: parts,
                    synthetic_reason: SyntheticReason::Human,
                    cwd_generation: None,
                    prior_turn_interrupt: None,
                    prompt_index: None,
                })
            }
            Role::Assistant => {
                // Reasoning is a sibling item, which a single-item conversion cannot emit, so it is dropped here
                let content = msg.text_content();
                let model_id = msg.model_id;

                let tool_calls: Vec<ToolCall> = msg
                    .tool_calls
                    .into_iter()
                    .map(|tc| ToolCall {
                        id: Arc::<str>::from(tc.id.unwrap_or_default()),
                        name: tc.function.name,
                        arguments: Arc::<str>::from(tc.function.arguments),
                    })
                    .collect();

                ConversationItem::Assistant(AssistantItem {
                    content: Arc::<str>::from(content),
                    tool_calls,
                    model_id,
                    model_fingerprint: None,
                    reasoning_effort: None,
                    api_backend: None,
                    reasoning_reset: false,
                })
            }
            Role::Tool => {
                let content = msg.text_content();
                ConversationItem::ToolResult(ToolResultItem {
                    tool_call_id: msg.tool_call_id.unwrap_or_default(),
                    content: Arc::<str>::from(content),
                    images: Vec::new(),
                    is_error: false,
                })
            }
        }
    }
}

/// Convert a single non-`Reasoning` [`ConversationItem`].
/// The wire format carries `reasoning_content` on the *following* assistant message, which a single item cannot see.
/// Use [`conversation_to_chat_messages`] instead when reasoning must survive.
pub fn conversation_item_to_chat_message(item: ConversationItem) -> ChatRequestMessage {
    match item {
        ConversationItem::System(s) => ChatRequestMessage::system(s.content.as_ref()),
        ConversationItem::User(u) => {
            let has_images = u
                .content
                .iter()
                .any(|p| matches!(p, ContentPart::Image { .. }));
            // Collapse to a single text block when there are no images, matching the behavior from before content blocks existed
            let content = if !has_images {
                let text = u
                    .content
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text { text } => Some(text.as_ref()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                MessageContent::Text(text)
            } else {
                let blocks: Vec<ChatContentBlock> = u
                    .content
                    .into_iter()
                    .map(|part| match part {
                        ContentPart::Text { text } => ChatContentBlock::Text {
                            text: text.as_ref().to_owned(),
                        },
                        ContentPart::Image { url } => ChatContentBlock::ImageUrl {
                            image_url: ImageUrl {
                                url: url.as_ref().to_owned(),
                            },
                        },
                    })
                    .collect();
                MessageContent::Blocks(blocks)
            };
            ChatRequestMessage {
                role: Role::User,
                content,
                name: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                model_id: None,
                reasoning_content: None,
                reasoning: None,
                reasoning_details: None,
            }
        }
        ConversationItem::Assistant(a) => {
            let tool_calls: Vec<ToolCallRequest> = a
                .tool_calls
                .into_iter()
                .map(|tc| {
                    let arguments = sanitize_tool_arguments(&tc.id, &tc.name, tc.arguments.clone());
                    ToolCallRequest::function(tc.name, arguments.as_ref().to_owned())
                        .with_id(tc.id.as_ref().to_owned())
                })
                .collect();

            ChatRequestMessage {
                role: Role::Assistant,
                content: MessageContent::Text(a.content.as_ref().to_owned()),
                name: None,
                tool_calls,
                tool_call_id: None,
                model_id: a.model_id,
                reasoning_content: None,
                reasoning: None,
                reasoning_details: None,
            }
        }
        ConversationItem::ToolResult(t) => {
            if t.images.is_empty() {
                ChatRequestMessage::tool(t.tool_call_id, t.content.as_ref().to_owned())
            } else {
                let mut blocks = vec![ChatContentBlock::Text {
                    text: t.content.as_ref().to_owned(),
                }];
                for img in t.images {
                    if let ContentPart::Image { url } = img {
                        blocks.push(ChatContentBlock::ImageUrl {
                            image_url: ImageUrl {
                                url: url.as_ref().to_owned(),
                            },
                        });
                    }
                }
                ChatRequestMessage {
                    role: Role::Tool,
                    content: MessageContent::Blocks(blocks),
                    name: None,
                    tool_calls: Vec::new(),
                    tool_call_id: Some(t.tool_call_id),
                    model_id: None,
                    reasoning_content: None,
                    reasoning: None,
                    reasoning_details: None,
                }
            }
        }
        // Backend tool calls have no Chat Completions equivalent.
        // Emit a synthetic assistant message so the model sees context about what was searched, without breaking the message sequence
        ConversationItem::BackendToolCall(b) => ChatRequestMessage {
            role: Role::Assistant,
            content: MessageContent::Text(b.text_summary()),
            name: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            model_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
        },
        // The only caller folds `Reasoning` into the following assistant.
        ConversationItem::Reasoning(_) => unreachable!(
            "conversation_to_chat_messages folds Reasoning siblings; \
                 conversation_item_to_chat_message is never called with one"
        ),
    }
}

/// The canonical conversion: each run of `Reasoning` siblings folds into the `reasoning_content` of the following `Assistant`.
/// A `BackendToolCall` in between does not break the fold, any other item clears it, and reasoning with no following assistant is dropped.
/// Consecutive `User` messages are merged at this protocol boundary (see [`merge_consecutive_user_messages`]).
pub fn conversation_to_chat_messages(items: Vec<ConversationItem>) -> Vec<ChatRequestMessage> {
    let mut out: Vec<ChatRequestMessage> = Vec::with_capacity(items.len());
    let mut pending_reasoning: Vec<String> = Vec::new();

    for item in items {
        match item {
            ConversationItem::Reasoning(r) => {
                let text = reasoning_item_text(&r);
                if !text.is_empty() {
                    pending_reasoning.push(text);
                }
            }
            ConversationItem::Assistant(_) => {
                let mut msg = conversation_item_to_chat_message(item);
                if !pending_reasoning.is_empty() {
                    msg.reasoning_content = Some(pending_reasoning.join("\n"));
                    pending_reasoning.clear();
                }
                out.push(msg);
            }
            ConversationItem::BackendToolCall(_) => {
                // Keep `pending_reasoning` so it still folds onto the following assistant, as the Responses path does
                out.push(conversation_item_to_chat_message(item));
            }
            other => {
                pending_reasoning.clear();
                out.push(conversation_item_to_chat_message(other));
            }
        }
    }

    merge_consecutive_user_messages(out)
}

/// Merge consecutive user-role wire messages into one turn.
///
/// Strict OpenAI-compatible deployments (alternation-enforcing chat templates,
/// hardened gateways) reject consecutive user turns with HTTP 400. They arise
/// naturally after compaction, whose replaced history is
/// `[summary carrier, injected reminders, auto-continue]` — all user-role — and
/// when an injected reminder follows a real prompt. Tool results are separate
/// `Tool`-role messages on this wire, so the asymmetry the Anthropic Messages
/// conversion needs (tool-result turns must absorb what follows, text turns
/// must not absorb a leading tool-result turn) does not apply here: every
/// consecutive user pair is text-shaped and merges. Lenient endpoints see one
/// message with the same content instead of several — semantically equivalent,
/// and the merge is deterministic so the serialized prefix stays stable across
/// turns.
pub fn merge_consecutive_user_messages(
    messages: Vec<ChatRequestMessage>,
) -> Vec<ChatRequestMessage> {
    let mut out: Vec<ChatRequestMessage> = Vec::with_capacity(messages.len());
    for msg in messages {
        let merged_last = match out.last_mut() {
            Some(last) if last.role == Role::User && msg.role == Role::User => last,
            _ => {
                out.push(msg);
                continue;
            }
        };
        merge_user_message_content(merged_last, msg);
    }
    out
}

/// Append `next`'s content onto `last` (both user-role). Plain text stays plain
/// (joined with a blank line so distinct turns stay readable); anything with
/// content blocks concatenates the block lists, collapsing back to plain text
/// when the result is a single text block.
fn merge_user_message_content(last: &mut ChatRequestMessage, next: ChatRequestMessage) {
    match (&mut last.content, &next.content) {
        (MessageContent::Text(a), MessageContent::Text(b)) => {
            let joined = match (a.is_empty(), b.is_empty()) {
                (true, _) => b.clone(),
                (_, true) => a.clone(),
                (false, false) => format!("{a}\n\n{b}"),
            };
            *a = joined;
        }
        (last_content, next_content) => {
            let mut blocks = last_content.blocks();
            blocks.extend(next_content.blocks());
            last.content = match blocks.as_slice() {
                [ChatContentBlock::Text { text }] => MessageContent::Text(text.clone()),
                _ => MessageContent::Blocks(blocks),
            };
        }
    }
}

impl From<ChatResponseMessage> for ConversationItem {
    fn from(msg: ChatResponseMessage) -> Self {
        // Reasoning is dropped: the streaming consumer synthesizes the sibling item instead
        let content = msg.content.unwrap_or_default();

        let tool_calls: Vec<ToolCall> = msg
            .tool_calls
            .into_iter()
            .map(|tc| ToolCall {
                id: Arc::<str>::from(tc.id),
                name: tc.function.name,
                arguments: Arc::<str>::from(tc.function.arguments),
            })
            .collect();

        ConversationItem::Assistant(AssistantItem {
            content: Arc::<str>::from(content),
            tool_calls,
            model_id: None,
            model_fingerprint: None,
            reasoning_effort: None,
            api_backend: None,
            reasoning_reset: false,
        })
    }
}

impl From<ConversationRequest> for ChatCompletionRequest {
    fn from(req: ConversationRequest) -> Self {
        let messages: Vec<ChatRequestMessage> = conversation_to_chat_messages(req.items);

        let tools_is_empty = req.tools.is_empty();
        let tools: Option<Vec<ToolDefinition>> = if tools_is_empty {
            None
        } else {
            Some(
                req.tools
                    .into_iter()
                    .map(|t| ToolDefinition::function(t.name, t.description, t.parameters))
                    .collect(),
            )
        };

        // only set `tool_choice` when there are `tools` to avoid OpenAI client errors
        let tool_choice = req
            .tool_choice
            .filter(|_| !tools_is_empty)
            .map(|tc| match tc {
                ConversationToolChoice::Auto => ToolChoice::auto(),
                ConversationToolChoice::None => ToolChoice::none(),
                ConversationToolChoice::Required => ToolChoice::required(),
                ConversationToolChoice::Function(name) => ToolChoice::function(name),
            });

        let response_format = req
            .json_schema
            .map(|schema| rs::ResponseFormat::JsonSchema {
                json_schema: rs::ResponseFormatJsonSchema {
                    description: None,
                    name: STRUCTURED_OUTPUT_SCHEMA_NAME.to_string(),
                    schema: Some(schema),
                    strict: Some(true),
                },
            });

        ChatCompletionRequest {
            model: req.model,
            messages,
            temperature: req.temperature,
            max_tokens: req.max_output_tokens,
            top_p: req.top_p,
            frequency_penalty: None,
            presence_penalty: None,
            user: None,
            tools,
            tool_choice,
            search_parameters: None,
            response_format,
            reasoning_effort: req.reasoning_effort,
            x_grok_conv_id: req.x_grok_conv_id,
            x_grok_req_id: req.x_grok_req_id,
            x_grok_session_id: req.x_grok_session_id,
            x_grok_turn_idx: req.x_grok_turn_idx,
            x_grok_transient_retry: req.x_grok_transient_retry,
            x_grok_agent_id: req.x_grok_agent_id,
            x_grok_deployment_id: req.x_grok_deployment_id,
            x_grok_user_id: req.x_grok_user_id,
            trace: None,
            traceparent: req.traceparent,
        }
    }
}
