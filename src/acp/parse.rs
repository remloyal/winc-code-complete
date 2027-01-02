use serde_json::Value;

use super::types::{
    AcpCommand, AcpUsage, AuthMethod, Capabilities, ConfigOption, ConfigOptionKind, ConfigValue,
    Content, ImageData, ListedSession, ModeOption, SessionModes, SubagentReport, ToolReport,
    Update,
};

/// Reads the capabilities of an `initialize` result.
pub fn capabilities(init: &Value) -> Capabilities {
    let caps = &init["agentCapabilities"];
    let session = &caps["sessionCapabilities"];
    let present = |value: &Value| value.is_object() || value == true;
    Capabilities {
        load: caps["loadSession"] == true,
        list: present(&session["list"]),
        resume: present(&session["resume"]),
        close: present(&session["close"]),
        delete: present(&session["delete"]),
        fork: present(&session["fork"]),
        additional_directories: present(&session["additionalDirectories"]),
        image: caps["promptCapabilities"]["image"] == true,
        embedded_context: caps["promptCapabilities"]["embeddedContext"] == true,
        mcp_http: caps["mcpCapabilities"]["http"] == true,
        mcp_sse: caps["mcpCapabilities"]["sse"] == true,
        mcp_acp: caps["mcpCapabilities"]["acp"] == true,
        status: present(&session["status"]),
        title: present(&session["title"]),
        system_prompt: present(&session["systemPrompt"]),
        system_prompt_override: present(&session["systemPrompt"]["mode"]["override"]),
    }
}

/// Validates the `protocolVersion` of an `initialize` result (ACP v1 only).
#[allow(dead_code)]
pub fn validate_protocol_version(init: &Value) -> Result<(), String> {
    match init.get("protocolVersion").and_then(Value::as_u64) {
        Some(1) => Ok(()),
        Some(version) => Err(format!(
            "Unsupported ACP protocolVersion {version} (expected 1)"
        )),
        None => Err("Missing ACP protocolVersion (expected 1)".to_owned()),
    }
}

/// Parses auth-method `env` as either an object map or a `[{name, value}]` array.
fn auth_method_env(value: &Value) -> Vec<(String, String)> {
    let entry = |key: &str, value: &Value| {
        let key = key.trim();
        if key.is_empty() || key.contains(['=', '\0']) {
            return None;
        }
        let value = value.as_str()?;
        Some((key.to_owned(), value.to_owned()))
    };
    match value {
        Value::Object(map) => map
            .iter()
            .filter_map(|(key, value)| entry(key, value))
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let key = item.get("name")?.as_str()?;
                entry(key, item.get("value")?)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads the sign-in methods of an `initialize` result.
pub fn auth_methods(value: &Value) -> Vec<AuthMethod> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = item["name"].as_str().unwrap_or_default();
            let args = item["args"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|arg| arg.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let env = auth_method_env(&item["env"]);
            Some(AuthMethod {
                id: id.to_owned(),
                name: if name.trim().is_empty() {
                    id.to_owned()
                } else {
                    name.to_owned()
                },
                description: item["description"].as_str().unwrap_or_default().to_owned(),
                kind: item["type"].as_str().unwrap_or("agent").to_owned(),
                args,
                env,
            })
        })
        .collect()
}

/// Reads the `modes` object of a `session/new` result.
pub fn session_modes(value: &Value) -> Option<SessionModes> {
    let modes: Vec<ModeOption> = value["availableModes"]
        .as_array()?
        .iter()
        .filter_map(|mode| {
            let id = mode["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = mode["name"].as_str().unwrap_or_default();
            Some(ModeOption {
                id: id.to_owned(),
                name: if name.trim().is_empty() {
                    id.to_owned()
                } else {
                    name.to_owned()
                },
                description: mode["description"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect();
    if modes.is_empty() {
        return None;
    }
    let current = value["currentModeId"].as_str().unwrap_or_default();
    let current_mode_id = if modes.iter().any(|mode| mode.id == current) {
        current.to_owned()
    } else {
        modes[0].id.clone()
    };
    Some(SessionModes {
        current_mode_id,
        available_modes: modes,
    })
}

/// Reads the `availableCommands` array of an `available_commands_update`.
pub fn available_commands(value: &Value) -> Vec<AcpCommand> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let name = item
                .get("name")
                .and_then(Value::as_str)?
                .trim()
                .trim_start_matches('/');
            if name.is_empty() {
                return None;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let input_hint = item.get("input").and_then(|input| {
                if input.is_null() {
                    return None;
                }
                if let Some(hint) = input.get("hint").and_then(Value::as_str) {
                    return Some(hint.trim().to_owned());
                }
                input
                    .as_str()
                    .map(|hint| hint.trim().to_owned())
                    .or(Some(String::new()))
            });
            Some(AcpCommand {
                name: name.to_owned(),
                description,
                input_hint,
            })
        })
        .collect()
}

/// Selectable argument values parsed from an enumerated `input.hint` such as
/// `"on|off|toggle"` or `"(no args to show) all | one-at-a-time"`. Free-form hints return empty.
pub fn command_argument_choices(command: &AcpCommand) -> Vec<String> {
    let Some(hint) = command
        .input_hint
        .as_deref()
        .map(str::trim)
        .filter(|hint| !hint.is_empty())
    else {
        return Vec::new();
    };
    if !hint.contains('|') {
        return Vec::new();
    }
    let mut choices = Vec::new();
    for part in hint.split('|') {
        let mut text = part.trim();
        while let Some(rest) = text.strip_prefix('(') {
            let Some(close) = rest.find(')') else { break };
            text = rest[close + 1..].trim();
        }
        let text = text.trim_matches(|c: char| matches!(c, '`' | '"' | '\''));
        if text.is_empty() || text.chars().count() > 40 {
            return Vec::new();
        }
        choices.push(text.to_owned());
    }
    if (2..=8).contains(&choices.len()) {
        choices
    } else {
        Vec::new()
    }
}

/// Reads the select and boolean entries of a `configOptions` array.
pub fn config_options(value: &Value) -> Vec<ConfigOption> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = item["name"].as_str().unwrap_or_default();
            let name = if name.trim().is_empty() {
                id.to_owned()
            } else {
                name.to_owned()
            };
            let description = item["description"].as_str().unwrap_or_default().to_owned();
            let category = item["category"].as_str().map(str::to_owned);
            match item["type"].as_str() {
                Some("boolean") => {
                    let boolean_value = item["currentValue"].as_bool().unwrap_or(false);
                    Some(ConfigOption {
                        id: id.to_owned(),
                        name,
                        description,
                        category,
                        kind: ConfigOptionKind::Boolean,
                        current_value: boolean_value.to_string(),
                        boolean_value,
                        options: Vec::new(),
                    })
                }
                Some("select") => {
                    let mut options = Vec::new();
                    for entry in item["options"].as_array()?.iter() {
                        let group = entry["options"].as_array();
                        for option in group.map_or(std::slice::from_ref(entry), Vec::as_slice) {
                            let Some(value) = option["value"].as_str() else {
                                continue;
                            };
                            let option_name = option["name"].as_str().unwrap_or_default();
                            options.push(ConfigValue {
                                value: value.to_owned(),
                                name: if option_name.trim().is_empty() {
                                    value.to_owned()
                                } else {
                                    option_name.to_owned()
                                },
                                description: option["description"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                            });
                        }
                    }
                    if options.is_empty() {
                        return None;
                    }
                    let current = item["currentValue"].as_str().unwrap_or_default();
                    let current_value = if options.iter().any(|option| option.value == current) {
                        current.to_owned()
                    } else {
                        options[0].value.clone()
                    };
                    Some(ConfigOption {
                        id: id.to_owned(),
                        name,
                        description,
                        category,
                        kind: ConfigOptionKind::Select,
                        current_value,
                        boolean_value: false,
                        options,
                    })
                }
                _ => None,
            }
        })
        .collect()
}

/// Reads a `session/list` result into sessions and the next cursor.
pub fn listed_sessions(result: &Value) -> (Vec<ListedSession>, Option<String>) {
    let sessions = result["sessions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["sessionId"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let title = item["title"]
                .as_str()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_owned);
            Some(ListedSession {
                id: id.to_owned(),
                cwd: item["cwd"].as_str().unwrap_or_default().to_owned(),
                title,
                updated: item["updatedAt"].as_str().map(str::to_owned),
            })
        })
        .collect();
    let next = result["nextCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    (sessions, next)
}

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

pub(super) fn tool_report(update: &Value) -> Option<ToolReport> {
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
