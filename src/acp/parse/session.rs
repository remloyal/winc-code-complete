use serde_json::Value;

use super::super::types::{
    AcpCommand, ConfigOption, ConfigOptionKind, ConfigValue, ListedSession, ModeOption,
    SessionModes, SessionOptions,
};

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

fn archived_value(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Object(_) => true,
        Value::String(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "archived"
        ),
        _ => false,
    }
}

fn session_archived(item: &Value) -> bool {
    archived_value(&item["archived"])
        || archived_value(&item["sessionInfo"]["archived"])
        || archived_value(&item["info"]["archived"])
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
                archived: session_archived(item),
            })
        })
        .collect();
    let next = result["nextCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    (sessions, next)
}

/// Reads a `session/options` result.
pub fn session_options(value: &Value) -> SessionOptions {
    let modes = session_modes(&value["modes"]).or_else(|| session_modes(value));
    let config_options = config_options(&value["configOptions"]);
    SessionOptions {
        modes,
        config_options,
    }
}
