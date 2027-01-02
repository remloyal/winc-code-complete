use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Execution mode of a chat tab. Plan and Goal are currently part of the agent family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkMode {
    #[default]
    Chat,
    Agent,
    Plan,
    Goal,
}

impl WorkMode {
    /// Whether the mode is part of the agent family (Agent, Plan or Goal).
    pub fn is_agent(self) -> bool {
        !matches!(self, WorkMode::Chat)
    }

    pub fn is_plan(self) -> bool {
        matches!(self, WorkMode::Plan)
    }

    pub fn is_goal(self) -> bool {
        matches!(self, WorkMode::Goal)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WorkMode::Chat => "chat",
            WorkMode::Agent => "agent",
            WorkMode::Plan => "plan",
            WorkMode::Goal => "goal",
        }
    }

    /// Case/whitespace tolerant parse; unknown values fall back to Chat.
    pub fn parse(value: &str) -> WorkMode {
        match value.trim().to_ascii_lowercase().as_str() {
            "agent" => WorkMode::Agent,
            "plan" => WorkMode::Plan,
            "goal" => WorkMode::Goal,
            _ => WorkMode::Chat,
        }
    }

    /// Cycles Chat -> Agent -> Plan -> Goal -> Chat.
    pub fn next(self) -> WorkMode {
        match self {
            WorkMode::Chat => WorkMode::Agent,
            WorkMode::Agent => WorkMode::Plan,
            WorkMode::Plan => WorkMode::Goal,
            WorkMode::Goal => WorkMode::Chat,
        }
    }

    /// ACP backends only support Chat and Agent; any other mode returns to Chat.
    pub fn next_for_acp(self) -> WorkMode {
        match self {
            WorkMode::Chat => WorkMode::Agent,
            _ => WorkMode::Chat,
        }
    }
}

impl fmt::Display for WorkMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for WorkMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for WorkMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WorkModeVisitor;

        impl Visitor<'_> for WorkModeVisitor {
            type Value = WorkMode;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a work mode string or legacy boolean")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<WorkMode, E> {
                Ok(WorkMode::parse(value))
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<WorkMode, E> {
                Ok(if value {
                    WorkMode::Agent
                } else {
                    WorkMode::Chat
                })
            }
        }

        deserializer.deserialize_any(WorkModeVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_classifies_modes() {
        assert_eq!(WorkMode::default(), WorkMode::Chat);
        assert_eq!(WorkMode::parse(" Agent "), WorkMode::Agent);
        assert_eq!(WorkMode::parse("GOAL"), WorkMode::Goal);
        assert_eq!(WorkMode::parse("plan"), WorkMode::Plan);
        assert_eq!(WorkMode::parse("unknown"), WorkMode::Chat);
        assert_eq!(WorkMode::Goal.as_str(), "goal");
        assert!(!WorkMode::Chat.is_agent());
        assert!(WorkMode::Agent.is_agent());
        assert!(WorkMode::Plan.is_agent() && WorkMode::Plan.is_plan() && !WorkMode::Plan.is_goal());
        assert!(WorkMode::Goal.is_agent() && WorkMode::Goal.is_goal() && !WorkMode::Goal.is_plan());
    }

    #[test]
    fn cycles_modes_directly_and_for_acp() {
        assert_eq!(WorkMode::Chat.next(), WorkMode::Agent);
        assert_eq!(WorkMode::Agent.next(), WorkMode::Plan);
        assert_eq!(WorkMode::Plan.next(), WorkMode::Goal);
        assert_eq!(WorkMode::Goal.next(), WorkMode::Chat);
        assert_eq!(WorkMode::Chat.next_for_acp(), WorkMode::Agent);
        assert_eq!(WorkMode::Agent.next_for_acp(), WorkMode::Chat);
        assert_eq!(WorkMode::Plan.next_for_acp(), WorkMode::Chat);
        assert_eq!(WorkMode::Goal.next_for_acp(), WorkMode::Chat);
    }

    #[test]
    fn serializes_strings_and_reads_legacy_booleans() {
        assert_eq!(serde_json::to_string(&WorkMode::Plan).unwrap(), "\"plan\"");
        assert_eq!(
            serde_json::from_str::<WorkMode>("\"goal\"").unwrap(),
            WorkMode::Goal
        );
        assert_eq!(
            serde_json::from_str::<WorkMode>("\" AGENT \"").unwrap(),
            WorkMode::Agent
        );
        assert_eq!(
            serde_json::from_str::<WorkMode>("\"bogus\"").unwrap(),
            WorkMode::Chat
        );
        assert_eq!(
            serde_json::from_str::<WorkMode>("true").unwrap(),
            WorkMode::Agent
        );
        assert_eq!(
            serde_json::from_str::<WorkMode>("false").unwrap(),
            WorkMode::Chat
        );
    }
}
