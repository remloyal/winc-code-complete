use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::*;

fn temp_session(name: &str) -> (PathBuf, ChatSession) {
    let path = std::env::temp_dir().join(format!(
        "winc_complete_chat_{name}_{}.json",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    (path.clone(), ChatSession::load(path))
}

#[test]
fn slash_commands_and_context_injection() {
    let text = expand_slash_command("/fix extra detail");
    assert!(text.contains("fix bugs"));
    assert!(text.contains("extra detail"));
    assert_eq!(expand_slash_command("hello"), "hello");

    let (path, mut session) = temp_session("slash");
    session.attach_context(ContextItem {
        label: "main.rs:1-3".into(),
        code: "fn f() {}".into(),
        target: None,
    });
    let (expanded, context) = session.prepare_user_turn("return a").unwrap();
    assert_eq!(expanded, "return a");
    // UI history has clean user text, model payload carries the code block.
    assert_eq!(
        session.current().messages.last().unwrap().content,
        "return a"
    );
    let model_msgs = session.build_model_messages(CHAT_SYSTEM_PROMPT, 20, &context, &expanded);
    let last = model_msgs.last().unwrap();
    assert!(last.content.contains("fn f() {}"));
    assert!(last.content.contains("return a"));
    assert_eq!(model_msgs[0].role, "system");
    assert!(session.attached.is_empty());
    let _ = fs::remove_file(path);
}

#[test]
fn streaming_and_persistence_roundtrip() {
    let (path, mut session) = temp_session("persist");
    session.prepare_user_turn("hello").unwrap();
    session.begin_stream();
    session.append_delta("partial ");
    session.append_delta("reply");
    session.finish_stream(Ok(String::new()));
    assert!(!session.streaming);
    assert_eq!(
        session.current().messages.last().unwrap().content,
        "partial reply"
    );

    let reloaded = ChatSession::load(path.clone());
    assert_eq!(reloaded.conversations.len(), 1);
    assert_eq!(reloaded.current().messages.len(), 2);
    assert_eq!(reloaded.current().title, "hello");
    let _ = fs::remove_file(path);
}

#[test]
fn stores_per_message_usage_without_sending_it_to_model() {
    let (path, mut session) = temp_session("usage");
    session.prepare_user_turn("hello").unwrap();
    session.begin_stream();
    session.append_delta("reply");
    session.finish_stream(Ok(String::new()));
    let usage = TokenUsage {
            cache_write_tokens: 0,
        prompt_tokens: 34,
        completion_tokens: 9,
        cache_hit_tokens: 16,
        cache_miss_tokens: 18,
    };
    session.set_last_usage(usage.clone());
    let msg = session.current().messages.last().unwrap();
    assert_eq!(msg.usage.as_ref(), Some(&usage));
    assert!(msg.to_wire().get("usage").is_none());

    let reloaded = ChatSession::load(path.clone());
    assert_eq!(
        reloaded.current().messages.last().unwrap().usage.as_ref(),
        Some(&usage)
    );
    let _ = fs::remove_file(path);
}

#[test]
fn persists_thought_and_duration_without_sending_them_to_wire() {
    let (path, mut session) = temp_session("thought_meta");
    session.prepare_user_turn("why").unwrap();
    session.begin_stream();
    session.append_delta("answer");
    session.finish_stream(Ok(String::new()));
    session.set_last_assistant_meta("  reasoning steps  ", Some(1234));
    let msg = session.current().messages.last().unwrap().clone();
    assert_eq!(msg.thought, "reasoning steps");
    assert_eq!(msg.duration_ms, Some(1234));
    // Blank thoughts never overwrite stored metadata.
    session.set_last_assistant_meta("   ", None);
    assert_eq!(
        session.current().messages.last().unwrap().thought,
        "reasoning steps"
    );

    // Tool batch duration attaches to the tool-call message without touching its thought.
    session.push_assistant_tool_calls(
        String::new(),
        vec![ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }],
    );
    session.set_last_assistant_meta("tool thought", None);
    session.push_tool_result("c1", "ok");
    session.set_last_tool_calls_duration(500);
    let tool_msg = session
        .current()
        .messages
        .iter()
        .rev()
        .find(|m| !m.tool_calls.is_empty())
        .unwrap();
    assert_eq!(tool_msg.thought, "tool thought");
    assert_eq!(tool_msg.duration_ms, Some(500));

    let wire = msg.to_wire();
    assert!(wire.get("thought").is_none());
    assert!(wire.get("duration_ms").is_none());
    let model_msgs = session.build_model_messages("sys", 20, &[], "");
    let wire_json =
        serde_json::to_string(&model_msgs.iter().map(|m| m.to_wire()).collect::<Vec<_>>()).unwrap();
    assert!(!wire_json.contains("reasoning steps"), "{wire_json}");
    assert!(!wire_json.contains("tool thought"), "{wire_json}");
    assert!(!wire_json.contains("duration_ms"), "{wire_json}");

    let reloaded = ChatSession::load(path.clone());
    let reloaded_msgs = &reloaded.current().messages;
    let assistant = reloaded_msgs
        .iter()
        .find(|m| m.role == "assistant" && m.tool_calls.is_empty())
        .unwrap();
    assert_eq!(assistant.thought, "reasoning steps");
    assert_eq!(assistant.duration_ms, Some(1234));
    let reloaded_tool = reloaded_msgs
        .iter()
        .find(|m| !m.tool_calls.is_empty())
        .unwrap();
    assert_eq!(reloaded_tool.thought, "tool thought");
    assert_eq!(reloaded_tool.duration_ms, Some(500));
    let _ = fs::remove_file(path);
}

#[test]
fn preserves_long_reasoning_in_full_without_fixed_cap() {
    let (path, mut session) = temp_session("long_thought");
    session.prepare_user_turn("why").unwrap();
    session.begin_stream();
    session.append_delta("answer");
    session.finish_stream(Ok(String::new()));
    let long = format!("{}TAIL_MARKER", "r".repeat(70_000));
    session.set_last_assistant_meta(&long, None);
    assert_eq!(session.current().messages.last().unwrap().thought, long);

    // DSH/ZCode alignment: no fixed char/byte cap on persisted reasoning.
    let very_long = format!("{}END", "x".repeat(1_100_000));
    session.set_last_assistant_meta(&very_long, None);
    assert_eq!(session.current().messages.last().unwrap().thought, very_long);
    let reloaded = ChatSession::load(path.clone());
    assert_eq!(reloaded.current().messages.last().unwrap().thought, very_long);
    let _ = fs::remove_file(path);
}

#[test]
fn loads_legacy_messages_without_thought_or_duration_fields() {
    let (path, _session) = temp_session("legacy_meta");
    let legacy = json!({
        "conversations": [{
            "id": 1,
            "title": "Legacy",
            "messages": [
                { "role": "user", "content": "hi" },
                { "role": "assistant", "content": "hello" }
            ],
            "updated_at": 1
        }],
        "active": 0,
        "next_id": 2
    })
    .to_string();
    fs::write(&path, legacy).unwrap();
    let session = ChatSession::load(path.clone());
    let assistant = &session.current().messages[1];
    assert_eq!(assistant.thought, "");
    assert_eq!(assistant.duration_ms, None);
    assert_eq!(assistant.to_wire()["content"], "hello");
    let _ = fs::remove_file(path);
}

#[test]
fn serializes_tool_messages_for_wire() {
    let msg = ChatMessage::assistant_tool_calls(
        "",
        vec![ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }],
    );
    let wire = msg.to_wire();
    assert_eq!(wire["role"], "assistant");
    assert!(wire["content"].is_null());
    assert_eq!(wire["tool_calls"][0]["function"]["name"], "read_file");
    let tool = ChatMessage::tool_result("c1", "ok");
    let wire = tool.to_wire();
    assert_eq!(wire["role"], "tool");
    assert_eq!(wire["tool_call_id"], "c1");
}

#[test]
fn repairs_incomplete_tool_call_history() {
    let (path, mut session) = temp_session("repair");
    session.prepare_user_turn("do it").unwrap();
    session.push_assistant_tool_calls(
        "working".to_owned(),
        vec![
            ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            },
            ToolCall {
                id: "c2".into(),
                name: "edit_file".into(),
                arguments: "{}".into(),
            },
        ],
    );
    // Only the first call got a result before the turn was interrupted.
    session.push_tool_result("c1", "content");
    let msgs = session.build_model_messages("sys", 20, &[], "do it");
    let assistant = msgs
        .iter()
        .find(|m| m.role == "assistant" && !m.tool_calls.is_empty())
        .expect("assistant tool message kept");
    assert_eq!(assistant.tool_calls.len(), 1);
    assert_eq!(assistant.tool_calls[0].id, "c1");
    let wire =
        serde_json::to_string(&msgs.iter().map(|m| m.to_wire()).collect::<Vec<_>>()).unwrap();
    assert!(!wire.contains("c2"), "unresolved call leaked: {wire}");

    // An assistant message whose calls are all unresolved is dropped entirely.
    let (path2, mut session2) = temp_session("repair2");
    session2.prepare_user_turn("hi").unwrap();
    session2.push_assistant_tool_calls(
        String::new(),
        vec![ToolCall {
            id: "c9".into(),
            name: "run_command".into(),
            arguments: "{}".into(),
        }],
    );
    let msgs = session2.build_model_messages("sys", 20, &[], "hi");
    assert!(!msgs.iter().any(|m| !m.tool_calls.is_empty()));
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path2);
}

#[test]
fn pops_last_assistant_for_retry() {
    let (path, mut session) = temp_session("retry");
    session.prepare_user_turn("hello").unwrap();
    session.finish_stream(Ok("first reply".into()));
    assert_eq!(session.current().messages.len(), 2);
    let plan = session.plan_retry_turn(Some(1)).unwrap();
    assert_eq!(plan.user_text, "hello");
    session.apply_retry_turn_plan(&plan);
    assert_eq!(session.current().messages.len(), 1);
    assert_eq!(session.current().messages[0].role, "user");
    // Explicit retry on the user message itself is not offered.
    assert!(session.plan_retry_turn(Some(0)).is_none());

    // Tool-call messages are not treated as a plain reply.
    session.push_assistant_tool_calls(
        String::new(),
        vec![ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }],
    );
    assert!(session.plan_retry_turn(Some(1)).is_none());
    // Retrying the last turn after tool activity removes tool calls + results too.
    let last = session.plan_retry_turn(None).unwrap();
    assert_eq!(last.user_text, "hello");
    session.apply_retry_turn_plan(&last);
    assert_eq!(session.current().messages.len(), 1);
    assert_eq!(session.current().messages[0].role, "user");
    let _ = fs::remove_file(path);
}

#[test]
fn retry_after_tool_use_and_error_keeps_user_prompt_last() {
    let (path, mut session) = temp_session("retry_tools");
    session.prepare_user_turn("inspect").unwrap();
    session.push_assistant_tool_calls(
        "checking".into(),
        vec![ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }],
    );
    session.push_tool_result("c1", "file body");
    session.finish_stream(Ok("done".into()));

    let plan = session.plan_retry_turn(None).unwrap();
    assert_eq!(plan.user_text, "inspect");
    session.apply_retry_turn_plan(&plan);
    let msgs = &session.current().messages;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].role, "user");
    assert_eq!(msgs[0].content, "inspect");

    // Error turn with no assistant reply: retry_last_turn still finds the last user turn.
    session.last_error = Some("HTTP 500".to_owned());
    session.push_assistant_tool_calls(
        String::new(),
        vec![ToolCall {
            id: "c2".into(),
            name: "grep_search".into(),
            arguments: "{}".into(),
        }],
    );
    session.push_tool_result("c2", "err");
    let failed = session.plan_retry_turn(None).unwrap();
    session.apply_retry_turn_plan(&failed);
    assert_eq!(session.current().messages.len(), 1);
    assert_eq!(session.current().messages.last().unwrap().role, "user");
    assert!(session.last_error.is_none());
    let _ = fs::remove_file(path);
}

#[test]
fn stored_trim_never_splits_tool_batches_or_drops_latest_user() {
    let (path, mut session) = temp_session("trim_groups");
    let msgs = session.current_mut();
    msgs.messages.push(ChatMessage::new("user", "initial turn"));
    msgs.messages.push(ChatMessage::new("assistant", "old answer"));
    msgs.messages.push(ChatMessage::new("user", "big tool turn"));
    // 20 tool rounds -> 1 user + 1 assistant/tool pair each.
    for i in 0..20 {
        let id = format!("c{i}");
        msgs.messages.push(ChatMessage::assistant_tool_calls(
            String::new(),
            vec![ToolCall {
                id: id.clone(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        ));
        msgs.messages.push(ChatMessage::tool_result(&id, "x".repeat(50)));
    }
    // Also a pending assistant tool batch not yet answered (must not be dropped by trim).
    msgs.messages.push(ChatMessage::assistant_tool_calls(
        String::new(),
        vec![
            ToolCall {
                id: "p1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            },
            ToolCall {
                id: "p2".into(),
                name: "list_dir".into(),
                arguments: "{}".into(),
            },
        ],
    ));
    session.push_tool_result("p1", "partial batch result");
    // 3 + 40 + 2 + 1 = 46 messages; force trim at 20 to exercise in-turn batch dropping.
    let raw = &mut session.current_mut().messages;
    super::turn::trim_stored_messages(raw, 20);
    assert!(raw.len() <= 20, "trimmed len = {}", raw.len());
    assert!(!raw.is_empty());
    assert_ne!(raw[0].role, "tool", "trim left orphan tool result first: {raw:?}");
    // Latest user message must survive trimming.
    assert!(raw.iter().any(|m| m.role == "user" && m.content == "big tool turn"));
    // Every tool message must have a preceding assistant tool_call with matching id.
    for (idx, m) in raw.iter().enumerate() {
        if m.role == "tool" {
            let tid = m.tool_call_id.as_deref().unwrap();
            assert!(raw[..idx].iter().any(|prev| prev.role == "assistant"
                && prev.tool_calls.iter().any(|c| c.id == tid)));
        }
    }
    let _ = fs::remove_file(path);
}

#[test]
fn manages_conversations_and_message_editing() {
    let (path, mut session) = temp_session("manage");
    session.prepare_user_turn("first").unwrap();
    session.finish_stream(Ok("reply 1".into()));
    session.prepare_user_turn("second").unwrap();
    session.finish_stream(Ok("reply 2".into()));
    let second_id = session.current().id;
    session.new_conversation();
    session.prepare_user_turn("third").unwrap();
    let third_id = session.current().id;
    assert_eq!(session.conversations.len(), 2);

    session.rename_conversation(second_id, "Renamed chat");
    assert_eq!(
        session
            .conversations
            .iter()
            .find(|c| c.id == second_id)
            .unwrap()
            .title,
        "Renamed chat"
    );
    session.delete_conversation(third_id);
    assert_eq!(session.conversations.len(), 1);
    assert_eq!(session.current().id, second_id);

    // Editing a user message truncates everything from that turn onward.
    assert_eq!(session.edit_from_user(0), Some("first".to_owned()));
    assert_eq!(session.current().messages.len(), 0);
    assert!(session.edit_from_user(0).is_none());

    session.prepare_user_turn("fresh").unwrap();
    session.finish_stream(Ok("fresh reply".into()));
    let plan = session.plan_retry_turn(Some(1)).unwrap();
    session.apply_retry_turn_plan(&plan);
    assert_eq!(session.current().messages[0].content, "fresh");
    assert_eq!(session.current().messages.len(), 1);

    // Deleting the last remaining conversation clears its messages.
    session.delete_conversation(second_id);
    assert_eq!(session.conversations.len(), 1);
    assert!(session.current().messages.is_empty());
    let _ = fs::remove_file(path);
}

#[test]
fn extracts_code_blocks() {
    let md = "Here:\n```python\ndef f():\n    return 1\n```\nDone.";
    assert_eq!(
        extract_first_code_block(md).as_deref(),
        Some("def f():\n    return 1")
    );
    assert_eq!(extract_first_code_block("no code"), None);
    assert_eq!(extract_first_code_block("```\n\n```"), None);
}

#[test]
fn session_title_update_respects_manual_rename() {
    let (path, mut session) = temp_session("session_title");
    let id = session.current().id;
    assert!(session.set_session_title(id, "Agent named session"));
    assert_eq!(session.current().title, "Agent named session");
    session.rename_conversation(id, "My manual title");
    assert!(!session.set_session_title(id, "Agent renamed again"));
    assert!(!session.set_generated_title(id, "My manual title", "Generated title"));
    assert_eq!(session.current().title, "My manual title");
    let _ = fs::remove_file(path);
}

#[test]
fn conversation_search_matches_title_and_messages() {
    let (path, mut session) = temp_session("search");
    session.prepare_user_turn("Deploy pipeline").unwrap();
    session.finish_stream(Ok("Use the cargo cache".into()));
    let conv = session.current().clone();
    assert!(conversation_matches_query(&conv, ""));
    assert!(conversation_matches_query(&conv, "deploy"));
    assert!(conversation_matches_query(&conv, "CARGO"));
    assert!(!conversation_matches_query(&conv, "missing"));
    let _ = fs::remove_file(path);
}

#[test]
fn compacts_older_turns_into_summary_and_injects_it() {
    let (path, mut session) = temp_session("compact");
    for index in 1..=3 {
        session
            .prepare_user_turn(&format!("question {index}"))
            .unwrap();
        session.finish_stream(Ok(format!("answer {index}")));
    }
    assert_eq!(session.current().messages.len(), 6);
    // Keeping the last 2 user turns summarizes the first turn.
    let (summarized, kept) = session.compact_current(2).unwrap();
    assert_eq!((summarized, kept), (2, 4));
    let conv = session.current();
    assert!(conv.messages.iter().all(|m| m.content != "question 1"));
    let summary = conv.summary.as_deref().unwrap();
    assert!(summary.contains("question 1"), "{summary}");
    assert!(!summary.contains("question 2"), "{summary}");

    let (expanded, context) = session.prepare_user_turn("question 4").unwrap();
    let model = session.build_model_messages("system", 20, &context, &expanded);
    assert_eq!(model[0].role, "system");
    assert_eq!(model[1].role, "system");
    assert!(
        model[1]
            .content
            .contains("Summary of earlier conversation (compacted):"),
        "{}",
        model[1].content
    );
    assert!(model[1].content.contains("question 1"));
    // A third user turn (question 4 above) makes the oldest remaining turn summarizable.
    let (summarized_again, kept_again) = session.compact_current(2).unwrap();
    assert_eq!((summarized_again, kept_again), (2, 3));
    let summary = session.current().summary.as_deref().unwrap();
    assert!(
        summary.contains("question 1") && summary.contains("question 2"),
        "{summary}"
    );

    // Persisted summary survives reload.
    session.save();
    let reloaded = ChatSession::load(path.clone());
    assert!(reloaded.current().summary.is_some());
    let _ = fs::remove_file(path);
}

#[test]
fn auto_compaction_triggers_on_message_threshold() {
    let (path, mut session) = temp_session("autocompact");
    for index in 1..=22 {
        session.prepare_user_turn(&format!("turn {index}")).unwrap();
        session.finish_stream(Ok("ok".into()));
    }
    assert_eq!(session.current().messages.len(), 44);
    let (summarized, kept) = session.auto_compact_if_needed().unwrap();
    assert!(summarized >= 2, "summarized={summarized}");
    assert!(kept <= 8, "kept={kept}");
    assert!(session.current().summary.is_some());
    let _ = fs::remove_file(path);
}

#[test]
fn pins_branch_import_and_locked_saves() {
    let (path, mut session) = temp_session("pins");
    session.prepare_user_turn("first question").unwrap();
    session.finish_stream(Ok("first answer".into()));
    assert_eq!(session.toggle_pin_message(1), Some(true));
    assert_eq!(session.toggle_pin_message(1), Some(false));
    assert_eq!(session.toggle_pin_message(0), Some(true));
    let first_id = session.current().id;
    assert_eq!(session.toggle_pin_conversation(first_id), Some(true));
    let reloaded = ChatSession::load(path.clone());
    assert!(reloaded.current().messages[0].pinned);
    assert!(reloaded.current().pinned);

    let branch_id = session.branch_from_message(1).unwrap();
    assert_eq!(session.current().id, branch_id);
    assert_eq!(session.current().messages.len(), 2);
    assert!(session.current().title.starts_with("Branch"));
    assert_eq!(session.conversations.len(), 2);

    let imported = json!({
        "conversations": [{
            "id": 77,
            "title": "Imported history",
            "messages": [
                { "role": "user", "content": "from file" },
                { "role": "assistant", "content": "imported answer" }
            ],
            "updated_at": 123
        }]
    })
    .to_string();
    let count = session.import_history_json(&imported).unwrap();
    assert_eq!(count, 1);
    assert!(session
        .conversations
        .iter()
        .any(|conv| conv.title == "Imported history"));
    assert_eq!(session.current().id, branch_id);
    assert!(session.import_history_json("not json").is_err());

    // Concurrent saves through the lock keep the history JSON valid and remove the lock.
    let save_path = path.clone();
    let handle = std::thread::spawn(move || {
        for index in 0..5 {
            let mut other = ChatSession::load(save_path.clone());
            other
                .prepare_user_turn(&format!("thread question {index}"))
                .unwrap();
            other.save();
        }
    });
    session.save();
    handle.join().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert!(parsed.get("conversations").is_some());
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    assert!(!PathBuf::from(lock_name).exists());
    let _ = fs::remove_file(path);
}

#[test]
fn estimates_tokens_by_chars() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("a"), 1);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens(&"a".repeat(1000)), 250);
    assert_eq!(estimate_tokens("你好世界"), 1);
    assert_eq!(estimate_tokens("你好世界啊"), 2);
    assert_eq!(estimate_tokens("   "), 1);
}

#[test]
fn trims_old_messages_but_keeps_system_and_last_turn() {
    let mut messages = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new("user", "u1"),
        ChatMessage::new("assistant", "a1"),
        ChatMessage::new("user", "u2"),
        ChatMessage::new("assistant", "a2"),
    ];
    // Under budget: untouched.
    let original = messages.clone();
    trim_messages_to_budget(&mut messages, 10);
    assert_eq!(messages, original);

    // Drops the oldest single message first.
    trim_messages_to_budget(&mut messages, 4);
    let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["sys", "a1", "u2", "a2"]);

    // Tiny budget still keeps system messages and the last user/assistant exchange.
    trim_messages_to_budget(&mut messages, 0);
    let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["sys", "u2", "a2"]);

    // Multiple system messages (including compaction summaries) are always kept.
    let mut with_summary = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new(
            "system",
            "Summary of earlier conversation (compacted):\nold",
        ),
        ChatMessage::new("user", "x".repeat(400)),
        ChatMessage::new("user", "last"),
    ];
    trim_messages_to_budget(&mut with_summary, 1);
    let roles: Vec<&str> = with_summary.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, vec!["system", "system", "user"]);
    assert_eq!(with_summary.last().unwrap().content, "last");
    assert_eq!(
        with_summary[1].content,
        "Summary of earlier conversation (compacted):\nold"
    );
}

#[test]
fn trim_keeps_tool_call_groups_together_and_skips_orphans() {
    let call = ToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        arguments: "{}".into(),
    };
    let mut messages = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new("user", "u1"),
        ChatMessage::assistant_tool_calls(String::new(), vec![call]),
        ChatMessage::tool_result("c1", "result"),
        ChatMessage::new("user", "u2"),
        ChatMessage::new("assistant", "a2"),
    ];
    // Budget 5 drops u1 but keeps the whole tool-call group.
    trim_messages_to_budget(&mut messages, 5);
    let roles: Vec<&str> = messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(
        roles,
        vec!["system", "assistant", "tool", "user", "assistant"]
    );
    // Budget 3 drops u1 then the whole assistant+tool group, never one half.
    let mut messages = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new("user", "u1"),
        ChatMessage::assistant_tool_calls(
            String::new(),
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        ),
        ChatMessage::tool_result("c1", "result"),
        ChatMessage::new("user", "u2"),
        ChatMessage::new("assistant", "a2"),
    ];
    trim_messages_to_budget(&mut messages, 3);
    let roles: Vec<&str> = messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, vec!["system", "user", "assistant"]);
    assert_eq!(messages[1].content, "u2");
    assert_eq!(messages[2].content, "a2");

    // Orphan tool results before the last user message are dropped.
    let mut messages = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::tool_result("missing", "orphan"),
        ChatMessage::new("user", "u1"),
        ChatMessage::new("assistant", "a1"),
        ChatMessage::new("user", "u2"),
        ChatMessage::new("assistant", "a2"),
    ];
    trim_messages_to_budget(&mut messages, 4);
    let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["sys", "a1", "u2", "a2"]);
    assert!(messages.iter().all(|m| m.role != "tool"));
}

#[test]
fn trim_protects_last_assistant_when_no_user_message() {
    let mut messages = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new("user-role-less", "a0"),
        ChatMessage::new("assistant", "last"),
    ];
    trim_messages_to_budget(&mut messages, 0);
    let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["sys", "last"]);
}

#[test]
fn title_from_user_text_cleans_slash_mentions_and_punctuation() {
    assert_eq!(title_from_user_text("/explain  this   code"), "this code");
    assert_eq!(
        title_from_user_text("@src/main.rs fix the bug"),
        "fix the bug"
    );
    assert_eq!(
        title_from_user_text("check @src/main.rs:12 please"),
        "check please"
    );
    assert_eq!(
        title_from_user_text("/fix @file.rs:12  修复登录页面！"),
        "修复登录页面"
    );
    assert_eq!(
        title_from_user_text("  --- hello world ...  "),
        "hello world"
    );
    assert_eq!(title_from_user_text("plain   text"), "plain text");
    assert_eq!(title_from_user_text("/explain"), "New chat");
    assert_eq!(title_from_user_text("   "), "New chat");

    let long = "中".repeat(60);
    let title = title_from_user_text(&long);
    assert_eq!(title.chars().count(), 48);
    assert!(title.ends_with('…'));
}

#[test]
fn first_user_message_uses_clean_title() {
    let (path, mut session) = temp_session("title-helper");
    session
        .prepare_user_turn("@src/main.rs 解释这个函数")
        .unwrap();
    assert_eq!(session.current().title, "解释这个函数");
    let _ = fs::remove_file(path);
}

#[test]
fn conversation_persists_per_agent_choice_overrides() {
    let (path, mut session) = temp_session("agent-choice");
    session.set_current_agent_choice(Some("acp".into()), Some("pi".into()));
    let reloaded = ChatSession::load(path.clone());
    assert_eq!(reloaded.current().agent_backend.as_deref(), Some("acp"));
    assert_eq!(reloaded.current().acp_agent.as_deref(), Some("pi"));
    let _ = fs::remove_file(path);
}

#[test]
fn goal_state_persists_and_legacy_history_loads_without_goal() {
    let (path, _) = temp_session("goal");
    let legacy = json!({
        "conversations": [{
            "id": 1,
            "title": "Legacy",
            "messages": [],
            "updated_at": 5
        }],
        "active": 0,
        "next_id": 2
    });
    fs::write(&path, serde_json::to_string(&legacy).unwrap()).unwrap();
    let mut loaded = ChatSession::load(path.clone());
    assert!(loaded.current().goal.is_none());
    assert_eq!(loaded.current().title, "Legacy");

    let goal = GoalState::new("Ship the feature");
    assert_eq!(goal.phase, GoalPhase::Active);
    assert_eq!(goal.rounds, 1);
    assert_eq!(goal.max_rounds, None);
    assert!(goal.is_active());
    let mut expected = goal.clone();
    loaded.set_goal(Some(goal));
    let saved = loaded.current().goal.clone().unwrap();
    assert!(saved.updated_at > 0);
    assert_eq!(saved.objective, "Ship the feature");
    expected.updated_at = saved.updated_at;
    assert_eq!(saved, expected);

    let reloaded = ChatSession::load(path.clone());
    assert_eq!(reloaded.current().goal, Some(saved));

    let minimal: GoalState = serde_json::from_value(json!({ "objective": "Minimal" })).unwrap();
    assert_eq!(minimal.phase, GoalPhase::Active);
    assert_eq!(minimal.max_rounds, None);
    let capped: GoalState =
        serde_json::from_value(json!({ "objective": "Capped", "max_rounds": 1024 })).unwrap();
    assert_eq!(capped.max_rounds, Some(1024));
    assert_eq!(
        serde_json::to_value(GoalPhase::Blocked).unwrap(),
        json!("blocked")
    );

    loaded.set_goal(None);
    assert!(loaded.current().goal.is_none());
    assert!(ChatSession::load(path.clone()).current().goal.is_none());
    let _ = fs::remove_file(path);
}

#[test]
fn pending_plan_review_persists_and_goal_round_marker_round_trips() {
    let (path, mut session) = temp_session("plan-review");
    session
        .prepare_user_turn_raw("Goal round 2 — continue")
        .expect("user turn");
    session.mark_last_user_goal_round(2);
    let review = PendingPlanReview {
        call_id: "call_plan".into(),
        plan: "# Plan\n\n1. Ship it".into(),
    };
    session.set_pending_plan_review(Some(review.clone()));

    let reloaded = ChatSession::load(path.clone());
    assert_eq!(
        reloaded.current().pending_plan_review.as_ref(),
        Some(&review)
    );
    assert_eq!(reloaded.current().messages[0].goal_round, Some(2));

    let mut resumed = reloaded;
    let taken = resumed.take_pending_plan_review().expect("review");
    assert_eq!(taken, review);
    assert!(ChatSession::load(path.clone())
        .current()
        .pending_plan_review
        .is_none());

    // Legacy history without the new fields still loads cleanly.
    let legacy = json!({
        "conversations": [{
            "id": 1,
            "title": "Legacy",
            "messages": [{ "role": "user", "content": "hi" }]
        }],
        "active": 0,
        "next_id": 2
    });
    fs::write(&path, serde_json::to_string(&legacy).unwrap()).unwrap();
    let legacy = ChatSession::load(path.clone());
    assert!(legacy.current().pending_plan_review.is_none());
    assert!(legacy.current().messages[0].goal_round.is_none());
    let _ = fs::remove_file(path);
}
