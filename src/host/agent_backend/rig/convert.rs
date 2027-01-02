//! Conversions between Winc chat messages/tools and rig-core's portable types.
//!
//! Winc keeps its own provider transport (`ChatClient`), so rig requests are converted to the
//! existing `ChatMessage`/JSON tool schema form and the provider reply is converted back into a
//! rig `CompletionResponse`.

use std::collections::HashMap;
use std::sync::Arc;

use rig_core::completion::{
    AssistantContent, CompletionResponse, FinishReason, Message, ToolDefinition, Usage,
};
use rig_core::message::{
    AssistantMessage, CallId, DocumentSourceKind, Image, Origin, ToolCall as RigToolCall,
    ToolFunction, ToolName, ToolResultContent, UserContent,
};
use serde_json::{json, Value};

use crate::autocomplete::generate::TokenUsage;
use crate::chat::image::ImageAttachment;
use crate::chat::llm::{ChatModelConfig, ChatTurnResult};
use crate::chat::session::{ChatMessage, ToolCall};

const FALLBACK_TOOL_NAME: &str = "unknown";

fn tool_name(raw: &str) -> ToolName {
    ToolName::new(raw).unwrap_or_else(|_| ToolName::new(FALLBACK_TOOL_NAME).unwrap())
}

fn image_attachment_from_rig(image: &Image) -> Option<ImageAttachment> {
    match &image.data {
        DocumentSourceKind::Url(path) => {
            let name = std::path::Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("image")
                .to_owned();
            Some(ImageAttachment {
                path: path.clone(),
                name,
            })
        }
        _ => None,
    }
}

/// Converts Winc model messages into rig messages, preserving tool call ids/names and image
/// paths so requests round-trip through `prepare_request` unchanged.
pub(super) fn messages_to_rig(messages: &[ChatMessage]) -> Vec<Arc<Message>> {
    // Resolve tool names in conversation order so a later turn reusing a call id does not
    // rewrite the name of an earlier tool result.
    let mut current_tool_names: HashMap<&str, &str> = HashMap::new();
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        if message.role == "assistant" {
            for call in &message.tool_calls {
                current_tool_names.insert(call.id.as_str(), call.name.as_str());
            }
        }
        let resolved_name = if message.role == "tool" {
            message
                .tool_call_id
                .as_deref()
                .and_then(|id| current_tool_names.get(id).copied())
        } else {
            None
        };
        out.push(Arc::new(chat_message_to_rig(
            message,
            resolved_name,
        )));
    }
    out
}

fn chat_message_to_rig(message: &ChatMessage, resolved_tool_name: Option<&str>) -> Message {
    match message.role.as_str() {
        "system" => Message::system(message.content.clone()),
        "user" => {
            let mut content = Vec::new();
            if !message.content.is_empty() || message.images.is_empty() {
                content.push(UserContent::text(message.content.clone()));
            }
            for image in &message.images {
                if image.is_svg() {
                    content.push(UserContent::text(format!("[SVG image: {}]", image.name)));
                } else {
                    content.push(UserContent::image_url(image.path.clone(), None, None));
                }
            }
            Message::User { content }
        }
        "assistant" => {
            let mut content = Vec::new();
            if !message.content.is_empty() {
                content.push(AssistantContent::text(message.content.clone()));
            }
            for call in &message.tool_calls {
                let name = tool_name(&call.name);
                let function = ToolFunction::parse(name, &call.arguments);
                content.push(AssistantContent::ToolCall(RigToolCall::from_wire(
                    call.id.clone(),
                    function,
                )));
            }
            if content.is_empty() {
                content.push(AssistantContent::text(""));
            }
            Message::Assistant(AssistantMessage::new(content))
        }
        "tool" => {
            let id = message.tool_call_id.clone().unwrap_or_default();
            let name = resolved_tool_name.unwrap_or("tool");
            let result = UserContent::tool_result(
                CallId::from_wire(id),
                tool_name(name),
                vec![ToolResultContent::text(message.content.clone())],
            );
            Message::from(result)
        }
        other => Message::user(format!("[{other}] {}", message.content)),
    }
}

/// Converts rig messages into Winc chat messages (used for the final summary request after the
/// tool-call budget is exhausted).
pub(super) fn messages_from_rig<'a>(
    messages: impl IntoIterator<Item = &'a Message>,
) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    for message in messages {
        push_rig_message(message, &mut out);
    }
    out
}

/// Converts a rig prepared request into Winc's chat message list and OpenAI tool schema array.
pub(super) fn request_to_chat(request: &rig_core::completion::CompletionRequest) -> (Vec<ChatMessage>, Option<Value>) {
    let messages = messages_from_rig(request.chat_history.iter().map(|message| message.as_ref()));
    let tools = if request.tools.is_empty() {
        None
    } else {
        Some(Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name.as_str(),
                            "description": tool.description,
                            "parameters": tool.parameters,
                        }
                    })
                })
                .collect(),
        ))
    };
    (messages, tools)
}

fn push_rig_message(message: &Message, out: &mut Vec<ChatMessage>) {
    match message {
        Message::System { content } => out.push(ChatMessage::new("system", content.clone())),
        Message::User { content } => {
            let mut text = String::new();
            let mut saw_text = false;
            let mut images = Vec::new();
            let mut results = Vec::new();
            for item in content {
                match item {
                    UserContent::Text(part) => {
                        if saw_text && !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&part.text);
                        saw_text = true;
                    }
                    UserContent::Image(image) => {
                        if let Some(attachment) = image_attachment_from_rig(image) {
                            images.push(attachment);
                        }
                    }
                    UserContent::ToolResult(result) => {
                        let body = result
                            .content
                            .iter()
                            .map(|part| part.to_text("<image>"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        results.push((result.call.to_string(), body));
                    }
                    UserContent::Audio(_) | UserContent::Video(_) | UserContent::Document(_) => {}
                }
            }
            for (id, body) in results {
                out.push(ChatMessage::tool_result(&id, &body));
            }
            let empty_user = !saw_text && images.is_empty() && content.is_empty();
            if saw_text || !images.is_empty() || empty_user {
                let mut message = ChatMessage::new("user", text);
                message.images = images;
                out.push(message);
            }
        }
        Message::Assistant(turn) => {
            let mut text = String::new();
            let mut calls = Vec::new();
            for item in &turn.content {
                match item {
                    AssistantContent::Text(part) => text.push_str(&part.text),
                    AssistantContent::ToolCall(call) => calls.push(ToolCall {
                        id: call.id.to_string(),
                        name: call.function.name.as_str().to_owned(),
                        arguments: call.function.raw_arguments(),
                    }),
                    _ => {}
                }
            }
            if !text.is_empty() || !calls.is_empty() {
                out.push(ChatMessage::assistant_tool_calls(text, calls));
            }
        }
    }
}

/// Converts OpenAI-style tool schemas into rig tool definitions.
pub(in crate::host) fn tool_defs_from_schemas(
    schemas: &Value,
) -> Result<Vec<Arc<ToolDefinition>>, String> {
    let Some(items) = schemas.as_array() else {
        return Ok(Vec::new());
    };
    let mut defs = Vec::with_capacity(items.len());
    for item in items {
        let function = item.get("function").unwrap_or(item);
        let Some(name) = function.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = ToolName::new(name).map_err(|_| "tool name is empty".to_owned())?;
        let description = function
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let parameters = function.get("parameters").cloned().unwrap_or_else(
            || json!({ "type": "object", "properties": {} }),
        );
        defs.push(Arc::new(ToolDefinition::new(
            name,
            description,
            parameters,
        )));
    }
    Ok(defs)
}

fn usage_to_rig(usage: Option<&TokenUsage>) -> Usage {
    let mut out = Usage::new();
    if let Some(usage) = usage {
        out.input_tokens = Some(usage.prompt_tokens);
        out.output_tokens = Some(usage.completion_tokens);
        out.total_tokens = Some(usage.prompt_tokens.saturating_add(usage.completion_tokens));
        if usage.cache_hit_tokens > 0 {
            out.cached_input_tokens = Some(usage.cache_hit_tokens);
        }
    }
    out
}

/// Builds the rig response for one provider turn; tool calls become `ToolCall` blocks with the
/// provider's ids so `AgentRun` can validate and dispatch them.
pub(super) fn turn_to_response(turn: &ChatTurnResult, cfg: &ChatModelConfig) -> CompletionResponse {
    let mut choice = Vec::new();
    if !turn.content.is_empty() {
        choice.push(AssistantContent::text(turn.content.clone()));
    }
    for call in &turn.tool_calls {
        let name = tool_name(&call.name);
        let function = ToolFunction::parse(name, &call.arguments);
        choice.push(AssistantContent::ToolCall(RigToolCall::from_wire(
            call.id.clone(),
            function,
        )));
    }
    let origin = Origin::new("winc", cfg.provider.as_str(), cfg.model.clone());
    let finish = if turn.tool_calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    CompletionResponse::new(
        choice,
        usage_to_rig(turn.usage.as_ref()),
        origin,
        json!({ "model": cfg.model }),
    )
    .with_finish_reason(finish)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg() -> ChatModelConfig {
        ChatModelConfig {
            provider: crate::config::Provider::DeepSeek,
            base_url: "https://api.deepseek.com".to_owned(),
            model: "deepseek-chat".to_owned(),
            api_key_secret: None,
            fallback_models: Vec::new(),
            max_output_tokens: 0,
            supported_parameters: Vec::new(),
            prompt_caching: false,
            prompt_cache_key: String::new(),
            prompt_cache_retention: String::new(),
        }
    }

    #[test]
    fn repeated_call_ids_resolve_tool_names_by_conversation_order() {
        let messages = vec![
            ChatMessage::new("user", "first"),
            ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCall {
                    id: "call_1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{}".to_owned(),
                }],
            ),
            ChatMessage::tool_result("call_1", "A"),
            ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCall {
                    id: "call_1".to_owned(),
                    name: "write_file".to_owned(),
                    arguments: "{}".to_owned(),
                }],
            ),
            ChatMessage::tool_result("call_1", "B"),
        ];
        let rig_messages = messages_to_rig(&messages);
        let tool_names: Vec<&str> = rig_messages
            .iter()
            .filter_map(|m| match m.as_ref() {
                Message::User { content } => content.iter().find_map(|c| match c {
                    UserContent::ToolResult(result) => Some(result.name.as_str()),
                    _ => None,
                }),
                _ => None,
            })
            .collect();
        assert_eq!(tool_names, vec!["read_file", "write_file"]);
    }

    #[test]
    fn messages_round_trip_through_rig() {
        let mut messages = vec![
            ChatMessage::new("system", "be concise"),
            ChatMessage::new("user", "read main.rs"),
            ChatMessage::assistant_tool_calls(
                "checking",
                vec![ToolCall {
                    id: "call_1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{\"path\":\"main.rs\"}".to_owned(),
                }],
            ),
            ChatMessage::tool_result("call_1", "fn main() {}"),
        ];
        let mut image_msg = ChatMessage::new("user", "see image");
        image_msg.images.push(ImageAttachment {
            path: "/tmp/shot.png".to_owned(),
            name: "shot.png".to_owned(),
        });
        messages.push(image_msg);

        let mut rig_messages = messages_to_rig(&messages);
        let prompt = Arc::unwrap_or_clone(rig_messages.pop().expect("prompt"));
        let request = rig_core::completion::CompletionRequest::new(prompt).messages(rig_messages);
        let (round_tripped, tools) = request_to_chat(&request);
        assert!(tools.is_none());
        assert_eq!(round_tripped[0].role, "system");
        assert_eq!(round_tripped[0].content, "be concise");
        assert_eq!(round_tripped[1].role, "user");
        assert_eq!(round_tripped[2].role, "assistant");
        assert_eq!(round_tripped[2].tool_calls[0].id, "call_1");
        assert_eq!(round_tripped[2].tool_calls[0].name, "read_file");
        assert_eq!(round_tripped[2].tool_calls[0].arguments, "{\"path\":\"main.rs\"}");
        assert_eq!(round_tripped[3].role, "tool");
        assert_eq!(round_tripped[3].tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(round_tripped[3].content, "fn main() {}");
        assert_eq!(round_tripped[4].role, "user");
        assert_eq!(round_tripped[4].content, "see image");
        assert_eq!(round_tripped[4].images, messages[4].images);
    }

    #[test]
    fn tool_schemas_convert_to_rig_definitions() {
        let schemas = crate::chat::tools::tool_schemas();
        let defs = tool_defs_from_schemas(&schemas).expect("schemas convert");
        assert!(defs.iter().any(|tool| tool.name.as_str() == "read_file"));
        assert!(defs.iter().any(|tool| tool.name.as_str() == "edit_file"));
        let request = rig_core::completion::CompletionRequest::new(Message::user("hi"))
            .tools(defs.clone());
        let (messages, tools) = request_to_chat(&request);
        assert_eq!(messages.len(), 1);
        let back = tools.expect("tools present");
        assert!(back
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.pointer("/function/name").and_then(Value::as_str) == Some("read_file"))));
    }

    #[test]
    fn turn_with_tool_calls_becomes_rig_response() {
        let turn = ChatTurnResult {
            content: "checking".to_owned(),
            tool_calls: vec![ToolCall {
                id: "call_9".to_owned(),
                name: "read_file".to_owned(),
                arguments: "{\"path\":\"a.rs\"}".to_owned(),
            }],
            usage: Some(TokenUsage {
            cache_write_tokens: 0,
                prompt_tokens: 12,
                completion_tokens: 4,
                cache_hit_tokens: 2,
                cache_miss_tokens: 10,
            }),
            reasoning: String::new(),
        };
        let response = turn_to_response(&turn, &sample_cfg());
        assert_eq!(response.finish_reason(), Some(FinishReason::ToolCalls));
        assert_eq!(response.text(), "checking");
        let calls: Vec<_> = response.tool_calls().collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id.to_string(), "call_9");
        assert_eq!(calls[0].function.name.as_str(), "read_file");
        assert_eq!(calls[0].function.arguments_json(), "{\"path\":\"a.rs\"}");
        assert_eq!(response.usage.input_tokens, Some(12));
        assert_eq!(response.usage.output_tokens, Some(4));
        assert_eq!(response.usage.cached_input_tokens, Some(2));
    }
}
