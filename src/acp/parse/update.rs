use serde_json::Value;

use super::super::types::{AcpUsage, Content, ImageData, SubagentReport, ToolReport, Update};
use super::session::{available_commands, config_options};

fn usage_report(update: &Value) -> AcpUsage {
    let used = update.get("used").and_then(Value::as_u64).unwrap_or(0);
    let size = update.get("size").and_then(Value::as_u64).unwrap_or(0);
    let (cost, currency) = match update.get("cost") {
        Some(Value::Object(map)) => {
            let amount = map.get("amount").and_then(Value::as_f64);
            let currency = map
                .get("currency")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|currency| !currency.is_empty())
                .map(str::to_owned);
            (amount, currency)
        }
        Some(value) => (value.as_f64(), None),
        None => (None, None),
    };
    AcpUsage {
        used,
        size,
        cost,
        currency,
    }
}

fn content_value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(content_value_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(_) => match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => value.get("text").and_then(Value::as_str).map(str::to_owned),
            "image" => Some("[image]".to_owned()),
            "resource_link" => value
                .get("uri")
                .or_else(|| value.get("name"))
                .and_then(Value::as_str)
                .map(|uri| format!("[resource link: {uri}]")),
            "resource" => {
                if let Some(text) = value
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                {
                    Some(text.to_owned())
                } else if let Some(uri) = value.pointer("/resource/uri").and_then(Value::as_str) {
                    Some(format!("[resource: {uri}]"))
                } else {
                    value.get("text").and_then(Value::as_str).map(str::to_owned)
                }
            }
            _ => value.get("text").and_then(Value::as_str).map(str::to_owned),
        },
        _ => None,
    }
}

fn image_block(value: &Value) -> Option<ImageData> {
    if value.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let mime = value
        .get("mimeType")
        .or_else(|| value.get("mime"))
        .and_then(Value::as_str)
        .unwrap_or("image/png")
        .to_owned();
    let raw = value.get("data").and_then(Value::as_str)?.trim();
    let raw = if raw.starts_with("data:") {
        raw.split_once(',')
            .filter(|(header, _)| header.contains("base64"))
            .map(|(_, body)| body)
            .unwrap_or(raw)
    } else {
        raw
    };
    let data: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    (!data.is_empty()).then_some(ImageData { mime, data })
}

pub fn tool_report(update: &Value) -> Option<ToolReport> {
    let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
    let content = update
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item.get("type").and_then(Value::as_str)? {
                    "content" => {
                        let inner = item.get("content")?;
                        if image_block(inner).is_some() {
                            return None;
                        }
                        let text = content_value_text(inner)?;
                        Some(Content::Text(text))
                    }
                    "resource_link" | "resource" => content_value_text(item).map(Content::Text),
                    "image" => None,
                    "diff" => Some(Content::Diff {
                        path: item.get("path").and_then(Value::as_str)?.to_owned(),
                        old: item
                            .get("oldText")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        new: item.get("newText").and_then(Value::as_str)?.to_owned(),
                    }),
                    "terminal" => Some(Content::Terminal(
                        item.get("terminalId").and_then(Value::as_str)?.to_owned(),
                    )),
                    _ => None,
                })
                .collect()
        });
    let raw = update.get("rawInput").cloned().unwrap_or(Value::Null);
    let empty = match &raw {
        Value::Null => true,
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    };
    let location = update
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|list| list.first());
    let target = location
        .and_then(|loc| {
            let path = loc.get("path").and_then(Value::as_str)?;
            Some(
                match loc.get("line").and_then(Value::as_u64).filter(|n| *n > 0) {
                    Some(line) => format!("{path}:{line}"),
                    None => path.to_owned(),
                },
            )
        })
        .or_else(|| {
            [
                "path",
                "file_path",
                "filePath",
                "file",
                "target",
                "pattern",
                "query",
                "url",
            ]
            .iter()
            .find_map(|key| raw.get(*key).and_then(Value::as_str))
            .map(str::to_owned)
        });
    Some(ToolReport {
        id: text("toolCallId")?,
        title: text("title"),
        status: text("status"),
        kind: text("kind"),
        images: update
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| match item.get("type").and_then(Value::as_str) {
                        Some("content") => item.get("content").and_then(image_block),
                        Some("image") => image_block(item),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        content,
        input: (!empty).then(|| serde_json::to_string_pretty(&raw).unwrap_or_default()),
        target,
    })
}

/// Reads the content text of a message chunk (plain string, text block, resource, or image).
pub fn chunk_text(update: &Value) -> Option<String> {
    update.get("content").and_then(content_value_text)
}

fn optional_string_field(update: &Value, key: &str) -> Option<Option<String>> {
    update.get(key).map(|value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    })
}

fn subagent_report(update: &Value) -> Option<SubagentReport> {
    let work = update.get("state").map(|state| {
        let status = match (
            state.get("state").and_then(Value::as_str),
            state.get("stopReason").and_then(Value::as_str),
        ) {
            (Some("running"), _) => "in_progress",
            (Some("requires_action"), _) => "pending",
            (Some("idle"), Some("end_turn")) => "completed",
            (Some("idle"), Some("cancelled")) => "cancelled",
            (Some("idle"), Some("error" | "refusal" | "max_tokens" | "max_turn_requests")) => {
                "failed"
            }
            _ => "unknown",
        };
        let error = state
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .map(str::to_owned);
        (status.to_owned(), error)
    });
    Some(SubagentReport {
        session: update.get("sessionId").and_then(Value::as_str)?.to_owned(),
        title: optional_string_field(update, "title"),
        description: optional_string_field(update, "description"),
        cwd: optional_string_field(update, "cwd"),
        cancel: update
            .get("capabilities")
            .map(|capabilities| capabilities.get("cancel").is_some_and(Value::is_object)),
        work,
    })
}

fn directed(update: &Value, more: bool) -> Option<Update> {
    let content = update.get("content")?;
    let parts = content
        .as_array()
        .map_or(std::slice::from_ref(content), Vec::as_slice);
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect();
    Some(Update::Directed {
        id: update.get("messageId").and_then(Value::as_str)?.to_owned(),
        sender: update
            .get("senderSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        recipient: update
            .get("recipientSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        text: texts.join("\n"),
        more,
    })
}

/// Reads `entries` of a legacy `plan` update or `plan_update` items payload.
fn plan_entries(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some((
                        entry.get("content").and_then(Value::as_str)?.to_owned(),
                        entry
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("pending")
                            .to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Converts markdown plan content into entries, preferring `- [ ]` / `- [x]` checklist lines
/// and falling back to plain bullet/body lines when no checklist is present.
fn plan_markdown_entries(content: &str) -> Vec<(String, String)> {
    let mut checklist = Vec::new();
    let mut fallback = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- [ ]")
            .or_else(|| trimmed.strip_prefix("* [ ]"))
        {
            checklist.push((rest.trim().to_owned(), "pending".to_owned()));
        } else if let Some(rest) = trimmed
            .strip_prefix("- [x]")
            .or_else(|| trimmed.strip_prefix("- [X]"))
            .or_else(|| trimmed.strip_prefix("* [x]"))
            .or_else(|| trimmed.strip_prefix("* [X]"))
        {
            checklist.push((rest.trim().to_owned(), "completed".to_owned()));
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            fallback.push((rest.trim().to_owned(), "pending".to_owned()));
        } else if !trimmed.starts_with('#') && !trimmed.starts_with("```") {
            fallback.push((trimmed.to_owned(), "pending".to_owned()));
        }
    }
    if checklist.is_empty() {
        fallback
    } else {
        checklist
    }
}

/// Reads the `update` object of a `session/update` notification.
pub fn update(update: &Value) -> Update {
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            if let Some(image) = update.get("content").and_then(image_block) {
                Update::Image(image)
            } else {
                chunk_text(update).map_or(Update::Ignored, Update::Message)
            }
        }
        Some("user_message_chunk") => {
            if let Some(image) = update.get("content").and_then(image_block) {
                Update::UserImage(image)
            } else {
                chunk_text(update).map_or(Update::Ignored, Update::UserMessage)
            }
        }
        Some("agent_thought_chunk") => chunk_text(update).map_or(Update::Ignored, Update::Thought),
        Some("tool_call" | "tool_call_update") => {
            tool_report(update).map_or(Update::Ignored, Update::Tool)
        }
        Some("plan") => Update::Plan(plan_entries(&update["entries"])),
        Some("plan_update") => {
            let plan = &update["plan"];
            let plan_id = plan
                .get("planId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            match plan.get("type").and_then(Value::as_str) {
                Some("items") => Update::PlanEntries {
                    plan_id,
                    entries: plan_entries(&plan["entries"]),
                },
                Some("markdown") => Update::PlanEntries {
                    plan_id,
                    entries: plan_markdown_entries(
                        plan.get("content").and_then(Value::as_str).unwrap_or(""),
                    ),
                },
                Some("file") => {
                    let uri = plan
                        .get("uri")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|uri| !uri.is_empty());
                    Update::PlanEntries {
                        plan_id,
                        entries: uri
                            .map(|uri| vec![(format!("Plan file: {uri}"), "pending".to_owned())])
                            .unwrap_or_default(),
                    }
                }
                _ => Update::Ignored,
            }
        }
        Some("plan_removed") => update
            .get("planId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| Update::PlanRemoved(id.to_owned()))
            .unwrap_or(Update::Ignored),
        Some("config_option_update") => {
            Update::ConfigOptions(config_options(&update["configOptions"]))
        }
        Some("current_mode_update") => update["currentModeId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map_or(Update::Ignored, |id| Update::Mode(id.to_owned())),
        Some("usage_update") => Update::Usage(usage_report(update)),
        Some("available_commands_update") => {
            Update::Commands(available_commands(&update["availableCommands"]))
        }
        Some("compaction_update") => Update::Compaction {
            id: update
                .get("compactionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            status: update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("in_progress")
                .to_owned(),
            summary: update.as_object().and_then(|fields| {
                fields
                    .get("summary")
                    .map(|value| content_value_text(value).filter(|text| !text.trim().is_empty()))
            }),
            error: update.as_object().and_then(|fields| {
                fields.get("error").map(|value| {
                    value
                        .as_str()
                        .map(str::trim)
                        .filter(|error| !error.is_empty())
                        .map(str::to_owned)
                })
            }),
        },
        Some("compaction_summary_chunk") => {
            let id = update
                .get("compactionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            match update.get("content").and_then(content_value_text) {
                Some(text) if !text.is_empty() => Update::CompactionSummary { id, text },
                _ => Update::Ignored,
            }
        }
        Some("notice") => {
            let title = ["title", "message", "text"]
                .iter()
                .find_map(|key| update.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .filter(|title| !title.is_empty());
            match title {
                Some(title) => Update::Notice {
                    severity: update
                        .get("severity")
                        .and_then(Value::as_str)
                        .unwrap_or("info")
                        .to_owned(),
                    title: title.to_owned(),
                },
                None => Update::Ignored,
            }
        }
        Some("session_info_update") => Update::SessionInfo {
            title: update
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_owned),
            updated: update
                .get("updatedAt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|updated| !updated.is_empty())
                .map(str::to_owned),
        },
        Some("subagent_update") => {
            subagent_report(update).map_or(Update::Ignored, Update::Subagent)
        }
        Some("session_message") => directed(update, false).unwrap_or(Update::Ignored),
        Some("session_message_chunk") => directed(update, true).unwrap_or(Update::Ignored),
        _ => Update::Ignored,
    }
}
