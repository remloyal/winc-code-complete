use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::host::documents::DocumentStore;
use crate::privacy::SensitiveMatcher;

use super::*;

fn temp_ws(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("winc_complete_tools_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    fs::write(root.join("src/secret.txt"), "fn hidden_secret() {}\n").unwrap();
    fs::write(root.join(".winc-completeignore"), "src/secret.txt\n").unwrap();
    root
}

#[test]
fn schemas_and_approval_flags() {
    let schemas = tool_schemas();
    let names: Vec<&str> = schemas
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"edit_file"));
    assert!(names.contains(&"run_command"));
    assert!(names.contains(&"run_background_command"));
    assert!(names.contains(&"read_terminal_output"));
    assert!(names.contains(&"fetch_url"));
    assert!(names.contains(&"update_todo"));
    assert!(names.contains(&"delete_file"));
    assert!(names.contains(&"move_file"));
    assert!(names.contains(&"run_editor_command"));
    assert!(names.contains(&"send_editor_keys"));
    assert!(names.contains(&"search_codebase"));
    assert!(!needs_approval("search_codebase"));
    assert!(is_known_tool("search_codebase"));
    assert_eq!(
        summarize_args("search_codebase", &json!({ "query": "jwt validation" })),
        "codebase \"jwt validation\""
    );
    assert!(!needs_approval("read_file"));
    assert!(needs_approval("edit_file"));
    assert!(needs_approval("create_file"));
    assert!(needs_approval("run_command"));
    assert!(needs_approval("run_background_command"));
    assert!(!needs_approval("read_terminal_output"));
    assert!(is_known_tool("run_background_command"));
    assert!(is_known_tool("read_terminal_output"));
    assert_eq!(
        summarize_args(
            "run_background_command",
            &json!({ "command": "npm run dev" })
        ),
        "bg \"npm run dev\""
    );
    assert_eq!(
        summarize_args("read_terminal_output", &json!({ "id": 12 })),
        "terminal output 12"
    );
    assert_eq!(
        summarize_args("read_terminal_output", &json!({})),
        "terminal output latest"
    );
    let bg_detail = approval_details(
        "run_background_command",
        &json!({ "command": "npm run dev", "cwd": "web" }),
    );
    assert!(bg_detail.contains("$ npm run dev"), "{bg_detail}");
    assert!(bg_detail.contains("cwd: web"), "{bg_detail}");
    assert!(approval_details(
        "run_background_command",
        &json!({ "command": "npm run dev" })
    )
    .contains("cwd: (workspace root)"));
    assert!(needs_approval("fetch_url"));
    assert!(needs_approval("delete_file"));
    assert!(needs_approval("move_file"));
    assert!(always_requires_approval("delete_file"));
    assert!(always_requires_approval("move_file"));
    assert!(!always_requires_approval("edit_file"));
    assert!(needs_approval("run_editor_command"));
    assert!(needs_approval("send_editor_keys"));
    assert!(!needs_approval("update_todo"));
    assert!(is_known_tool("fetch_url"));
    assert!(is_known_tool("update_todo"));
    assert!(is_known_tool("delete_file"));
    assert!(is_known_tool("move_file"));
    assert!(is_known_tool("run_editor_command"));
    assert!(is_known_tool("send_editor_keys"));
    assert_eq!(
        summarize_args("move_file", &json!({ "path": "a.rs", "to": "b.rs" })),
        "move a.rs -> b.rs"
    );
    let delete_detail = approval_details("delete_file", &json!({ "path": "a.rs" }));
    assert!(delete_detail.contains("review card"), "{delete_detail}");
    assert!(delete_detail.contains("Undo"), "{delete_detail}");
    assert!(!delete_detail.contains("cannot be undone"), "{delete_detail}");
    let move_detail =
        approval_details("move_file", &json!({ "path": "a.rs", "to": "b.rs" }));
    assert!(move_detail.contains("review card"), "{move_detail}");
    assert!(!move_detail.contains("cannot be undone"), "{move_detail}");
    assert_eq!(
        summarize_args("fetch_url", &json!({ "url": "https://example.com/docs" })),
        "fetch https://example.com/docs"
    );
    assert!(
        approval_details("fetch_url", &json!({ "url": "https://example.com" }))
            .contains("GET https://example.com")
    );
}

#[test]
fn plan_mode_tools_are_read_only_plus_exit_plan_mode() {
    let plan_schemas = plan_tool_schemas();
    let names: Vec<&str> = plan_schemas
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"grep_search"));
    assert!(names.contains(&"search_codebase"));
    assert!(names.contains(&"update_todo"));
    assert!(names.contains(&"exit_plan_mode"));
    assert!(!names.contains(&"edit_file"));
    assert!(!names.contains(&"create_file"));
    assert!(!names.contains(&"run_command"));
    assert!(!names.contains(&"spawn_subagent"));
    assert!(!names.contains(&"delegate_to_acp"));
    assert_eq!(names.len(), 11, "{names:?}");
    assert!(is_known_tool("exit_plan_mode"));
    assert!(!needs_approval("exit_plan_mode"));
    assert!(plan_mode_allows_tool("exit_plan_mode"));
    assert!(plan_mode_allows_tool("fetch_url"));
    assert!(!plan_mode_allows_tool("edit_file"));
    assert!(!plan_mode_allows_tool("run_command"));
    assert_eq!(
        summarize_args("exit_plan_mode", &json!({ "plan": "# Plan\n1. Do it" })),
        "plan # Plan 1. Do it"
    );
    let regular_schemas = tool_schemas();
    let regular: Vec<&str> = regular_schemas
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert_eq!(regular.len(), 22, "{regular:?}");
    assert!(!regular.contains(&"exit_plan_mode"));
}

#[test]
fn goal_update_tool_schema_and_policy() {
    let goal_schema = goal_tool_schema();
    assert_eq!(
        goal_schema
            .pointer("/function/name")
            .and_then(Value::as_str),
        Some("update_goal")
    );
    let required = goal_schema
        .pointer("/function/parameters/required")
        .and_then(Value::as_array)
        .unwrap();
    assert!(required.contains(&json!("action")));
    let actions = goal_schema
        .pointer("/function/parameters/properties/action/enum")
        .and_then(Value::as_array)
        .unwrap();
    assert!(actions.contains(&json!("complete")));
    assert!(actions.contains(&json!("block")));

    // Default Agent mode keeps its regular tool set (delegate_to_acp filtered out); Goal adds
    // update_goal and Plan never exposes it.
    let regular = tool_schemas();
    let mut agent_names: Vec<&str> = regular
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .filter(|name| *name != "delegate_to_acp")
        .collect();
    assert_eq!(agent_names.len(), 21, "{agent_names:?}");
    assert!(!agent_names.contains(&"update_goal"));
    agent_names.push("update_goal");
    assert_eq!(agent_names.len(), 22);
    let plan_schemas = plan_tool_schemas();
    let plan_names: Vec<&str> = plan_schemas
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(!plan_names.contains(&"update_goal"));

    assert!(is_known_tool("update_goal"));
    assert!(!needs_approval("update_goal"));
    assert_eq!(
        summarize_args("update_goal", &json!({ "action": "complete" })),
        "goal complete"
    );
    assert_eq!(
        summarize_args(
            "update_goal",
            &json!({ "action": "block", "reason": "Need credentials" })
        ),
        "goal block Need credentials"
    );
    assert_eq!(
        summarize_args("update_goal", &json!({ "action": "block" })),
        "goal block"
    );
}

#[test]
fn parses_todo_items_and_statuses() {
    let items = parse_todo_items(&json!({
        "items": [
            { "text": "Read docs", "status": "completed" },
            { "text": "Implement feature", "status": "in_progress" },
            { "text": "Run tests", "status": "pending" }
        ]
    }))
    .unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].status, crate::chat::TodoStatus::Completed);
    assert_eq!(items[1].status, crate::chat::TodoStatus::InProgress);
    assert_eq!(items[2].status, crate::chat::TodoStatus::Pending);
    assert_eq!(todo_summary(&items), "Todo list updated: 1/3 completed.");
    assert!(parse_todo_items(&json!({ "items": [] }))
        .unwrap()
        .is_empty());
    assert_eq!(todo_summary(&[]), "Todo list cleared.");
    assert!(parse_todo_items(&json!({ "items": [{ "status": "pending" }] })).is_err());
    assert!(parse_todo_items(&json!({})).is_err());
}

#[test]
fn resolves_workspace_paths_and_rejects_escapes() {
    let root = temp_ws("paths");
    let ok = resolve_path(&root, "src/main.rs").unwrap();
    assert!(ok.ends_with("main.rs"));
    assert!(resolve_path(&root, "../outside.txt").is_err());
    assert!(resolve_path(&root, "").is_err());
    let created = resolve_path(&root, "newdir/new_file.txt").unwrap();
    assert!(created.starts_with(root.canonicalize().unwrap()));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn read_list_grep_glob_and_privacy() {
    let root = temp_ws("read");
    let docs = DocumentStore::default();
    let mut sensitive = SensitiveMatcher::new();
    sensitive.set_workspace_root(Some(root.clone()));
    sensitive.refresh();

    let read = execute_read_tool(
        "read_file",
        &json!({ "path": "src/main.rs", "start_line": 2, "end_line": 2 }),
        &root,
        &docs,
        &sensitive,
    )
    .unwrap();
    assert!(read.contains("2:     println!(\"hi\");"), "read: {read}");

    let list = execute_read_tool("list_dir", &json!({}), &root, &docs, &sensitive).unwrap();
    assert!(list.contains("src/"), "list: {list}");

    let grep = execute_read_tool(
        "grep_search",
        &json!({ "pattern": "println" }),
        &root,
        &docs,
        &sensitive,
    )
    .unwrap();
    assert!(grep.contains("src/main.rs:2"), "grep: {grep}");
    assert!(
        !grep.contains("secret"),
        "ignored file must be skipped: {grep}"
    );

    let glob = execute_read_tool(
        "file_glob",
        &json!({ "pattern": "*.rs" }),
        &root,
        &docs,
        &sensitive,
    )
    .unwrap();
    assert!(glob.contains("src/main.rs"), "glob: {glob}");

    let blocked = execute_read_tool(
        "read_file",
        &json!({ "path": "src/secret.txt" }),
        &root,
        &docs,
        &sensitive,
    );
    assert!(blocked.is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn edits_and_command_results() {
    let text = "a = 1\nb = 2\na = 1\n";
    let out = apply_edit_text(text, "a = 1", "a = 9", false);
    assert!(out.is_err());
    let out = apply_edit_text(text, "a = 1", "a = 9", true).unwrap();
    assert_eq!(out, "a = 9\nb = 2\na = 9\n");
    assert!(apply_edit_text(text, "missing", "x", false).is_err());

    let crlf = "one\r\ntwo\r\n";
    let edited = apply_edit_text(crlf, "one\ntwo", "one\nthree", false).unwrap();
    assert_eq!(edited, "one\r\nthree\r\n");

    let result = json!({ "code": 0, "stdout": "ok\n", "stderr": "", "timedOut": false });
    let formatted = format_run_result(&result);
    assert!(formatted.contains("exit code: 0"));
    assert!(formatted.contains("stdout:\nok"));
    assert!(shell_argv("echo hi").len() == 3);

    let edit = approval_details(
        "edit_file",
        &json!({
            "path": "src/main.rs",
            "old_string": "line1\nline2",
            "new_string": "line1\nchanged",
            "replace_all": true
        }),
    );
    assert!(
        edit.contains("--- old\nline1\nline2\n+++ new\nline1\nchanged"),
        "{edit}"
    );
    assert!(edit.contains("replace all occurrences"));
    let create = approval_details(
        "create_file",
        &json!({ "path": "new.txt", "content": "hello\nworld" }),
    );
    assert!(
        create.contains("new.txt\n--- content\nhello\nworld"),
        "{create}"
    );
    let run = approval_details(
        "run_command",
        &json!({ "command": "cargo test", "timeout": 60 }),
    );
    assert_eq!(run, "$ cargo test\ntimeout: 60s");
    let long = approval_details(
        "create_file",
        &json!({ "path": "big.txt", "content": "x".repeat(5000) }),
    );
    assert!(long.contains("(truncated)"), "long detail must be clipped");
}

#[test]
fn parses_and_applies_single_file_patches() {
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Update File: src/main.rs\n",
        "@@\n",
        " fn main() {\n",
        "-    println!(\"hi\");\n",
        "+    println!(\"hello\");\n",
        " }\n",
        "*** End Patch\n"
    );
    assert_eq!(parse_patch_path(patch).as_deref(), Some("src/main.rs"));
    let (path, action) = parse_apply_patch(patch).unwrap();
    assert_eq!(path, "src/main.rs");
    let PatchAction::Update { hunks, .. } = action else {
        panic!("expected update");
    };
    let current = "fn main() {\n    println!(\"hi\");\n}\n";
    assert_eq!(
        apply_patch_hunks(current, &hunks).unwrap(),
        "fn main() {\n    println!(\"hello\");\n}\n"
    );
    assert_eq!(
        apply_patch_hunks("fn other() {}\n", &hunks).unwrap_err(),
        "patch context matches 0 places; provide more context (expected 1)"
    );

    let add = concat!(
        "*** Begin Patch\n",
        "*** Add File: notes.txt\n",
        "+hello\n",
        "+world\n",
        "*** End Patch\n"
    );
    let (path, action) = parse_apply_patch(add).unwrap();
    assert_eq!(path, "notes.txt");
    assert_eq!(
        action,
        PatchAction::Add {
            path: "notes.txt".into(),
            content: "hello\nworld\n".into()
        }
    );
    assert!(parse_apply_patch("no markers").is_err());
}

#[test]
fn parses_multi_file_patches_in_order() {
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Add File: src/new.rs\n",
        "+pub fn added() {}\n",
        "*** Update File: src/main.rs\n",
        "@@\n",
        " fn main() {\n",
        "-    println!(\"hi\");\n",
        "+    println!(\"hello\");\n",
        " }\n",
        "*** Delete File: old.txt\n",
        "*** Update File: src/lib.rs\n",
        "*** Move to: src/core.rs\n",
        "@@\n",
        "-let x = 1;\n",
        "+let x = 2;\n",
        "*** End Patch\n"
    );
    assert_eq!(parse_patch_path(patch).as_deref(), Some("src/new.rs"));
    let files = parse_apply_patch_files(patch).unwrap();
    let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        ["src/new.rs", "src/main.rs", "old.txt", "src/lib.rs"]
    );
    assert_eq!(
        files[0].1,
        PatchAction::Add {
            path: "src/new.rs".into(),
            content: "pub fn added() {}\n".into()
        }
    );
    let PatchAction::Update { path, hunks } = &files[1].1 else {
        panic!("expected update");
    };
    assert_eq!(path, "src/main.rs");
    assert_eq!(
        apply_patch_hunks("fn main() {\n    println!(\"hi\");\n}\n", hunks).unwrap(),
        "fn main() {\n    println!(\"hello\");\n}\n"
    );
    assert_eq!(
        files[2].1,
        PatchAction::Delete {
            path: "old.txt".into()
        }
    );
    assert_eq!(
        files[3].1,
        PatchAction::Move {
            path: "src/lib.rs".into(),
            to: "src/core.rs".into(),
            hunks: vec![PatchHunk {
                old: vec!["let x = 1;".into()],
                new: vec!["let x = 2;".into()],
            }],
        }
    );
    assert_eq!(
        parse_apply_patch(patch).unwrap_err(),
        "only one file per patch is supported"
    );
}

#[test]
fn parses_renames_and_single_file_compatibility() {
    let rename = concat!(
        "*** Begin Patch\n",
        "*** Update File: src/old.rs\n",
        "*** Move to: src/new.rs\n",
        "*** End Patch\n"
    );
    assert_eq!(parse_patch_path(rename).as_deref(), Some("src/old.rs"));
    let (path, action) = parse_apply_patch(rename).unwrap();
    assert_eq!(path, "src/old.rs");
    assert_eq!(
        action,
        PatchAction::Move {
            path: "src/old.rs".into(),
            to: "src/new.rs".into(),
            hunks: vec![],
        }
    );
    let delete = concat!(
        "*** Begin Patch\n",
        "*** Delete File: obsolete.txt\n",
        "*** End Patch\n"
    );
    assert_eq!(parse_patch_path(delete).as_deref(), Some("obsolete.txt"));
    assert_eq!(
        parse_apply_patch(delete).unwrap(),
        (
            "obsolete.txt".into(),
            PatchAction::Delete {
                path: "obsolete.txt".into()
            }
        )
    );
}

#[test]
fn rejects_invalid_multi_file_patches() {
    let duplicate = concat!(
        "*** Begin Patch\n",
        "*** Update File: a.rs\n",
        "@@\n",
        "-a\n",
        "+b\n",
        "*** Update File: a.rs\n",
        "@@\n",
        "-c\n",
        "+d\n",
        "*** End Patch\n"
    );
    assert!(parse_apply_patch_files(duplicate)
        .unwrap_err()
        .contains("duplicate file path"));

    let empty_path = concat!(
        "*** Begin Patch\n",
        "*** Update File:\n",
        "@@\n",
        "-a\n",
        "+b\n",
        "*** End Patch\n"
    );
    assert_eq!(
        parse_apply_patch_files(empty_path).unwrap_err(),
        "patch file path is required"
    );

    let missing_end = concat!("*** Begin Patch\n", "*** Add File: a.txt\n", "+a\n");
    assert!(parse_apply_patch_files(missing_end)
        .unwrap_err()
        .contains("*** End Patch"));

    let delete_with_content = concat!(
        "*** Begin Patch\n",
        "*** Delete File: a.txt\n",
        "+sneaky\n",
        "*** End Patch\n"
    );
    assert!(parse_apply_patch_files(delete_with_content)
        .unwrap_err()
        .contains("does not accept content lines"));

    let empty = "*** Begin Patch\n*** End Patch\n";
    assert_eq!(parse_apply_patch_files(empty).unwrap_err(), "empty patch");

    let mut many = String::from("*** Begin Patch\n");
    for i in 0..=MAX_PATCH_FILES {
        many.push_str(&format!("*** Add File: f{i}.txt\n+x\n"));
    }
    many.push_str("*** End Patch\n");
    assert!(parse_apply_patch_files(&many)
        .unwrap_err()
        .contains("too many files"));

    let mut huge = String::from("*** Begin Patch\n*** Add File: a.txt\n+");
    huge.push_str(&"x".repeat(MAX_PATCH_BYTES));
    huge.push_str("\n*** End Patch\n");
    assert!(parse_apply_patch_files(&huge)
        .unwrap_err()
        .contains("too large"));

    let move_same = concat!(
        "*** Begin Patch\n",
        "*** Update File: a.rs\n",
        "*** Move to: a.rs\n",
        "*** End Patch\n"
    );
    assert!(parse_apply_patch_files(move_same)
        .unwrap_err()
        .contains("must differ"));

    let no_hunks = concat!(
        "*** Begin Patch\n",
        "*** Update File: a.rs\n",
        "*** End Patch\n"
    );
    assert_eq!(
        parse_apply_patch_files(no_hunks).unwrap_err(),
        "patch has no hunks"
    );

    let add_empty = concat!(
        "*** Begin Patch\n",
        "*** Add File: a.txt\n",
        "*** End Patch\n"
    );
    assert_eq!(
        parse_apply_patch_files(add_empty).unwrap_err(),
        "*** Add File: has no content"
    );
}

#[test]
fn summarizes_single_and_multi_file_patches() {
    let single = concat!(
        "*** Begin Patch\n",
        "*** Update File: src/main.rs\n",
        "@@\n",
        "-a\n",
        "+b\n",
        "*** End Patch\n"
    );
    assert_eq!(patch_summary(single), "patch src/main.rs");
    assert_eq!(
        summarize_args("apply_patch", &json!({ "patch": single })),
        "patch src/main.rs"
    );
    let multi = concat!(
        "*** Begin Patch\n",
        "*** Update File: a.rs\n",
        "@@\n",
        "-a\n",
        "+b\n",
        "*** Delete File: b.rs\n",
        "*** Add File: c.rs\n",
        "+c\n",
        "*** End Patch\n"
    );
    assert_eq!(patch_summary(multi), "3 files: a.rs, b.rs, ...");
    assert_eq!(
        summarize_args("apply_patch", &json!({ "patch": multi })),
        "3 files: a.rs, b.rs, ..."
    );
    let two = concat!(
        "*** Begin Patch\n",
        "*** Add File: a.rs\n",
        "+a\n",
        "*** Delete File: b.rs\n",
        "*** End Patch\n"
    );
    assert_eq!(patch_summary(two), "2 files: a.rs, b.rs");
    assert_eq!(patch_summary("not a patch"), "apply patch");
    assert_eq!(summarize_args("apply_patch", &json!({})), "apply patch");
}

#[test]
fn formats_background_terminal_output() {
    assert_eq!(clamp_terminal_limit(None), 8000);
    assert_eq!(clamp_terminal_limit(Some(1)), 100);
    assert_eq!(clamp_terminal_limit(Some(99_999)), 20_000);
    assert_eq!(
        format_terminal_output(
            12,
            &json!({ "output": "bg ready\n", "truncated": false, "exitStatus": 0 })
        ),
        "Terminal 12 output:\nbg ready\nExit status: 0"
    );
    assert_eq!(
        format_terminal_output(
            3,
            &json!({ "output": "partial", "truncated": true, "exitStatus": null })
        ),
        "Terminal 3 output (truncated):\npartial"
    );
    assert_eq!(
        format_terminal_output(
            4,
            &json!({ "output": "", "truncated": false, "exitStatus": { "code": 2 } })
        ),
        "Terminal 4 output:\n(no output yet)\nExit status: 2"
    );
    assert!(format_terminal_output(
        5,
        &json!({ "output": "done", "exitStatus": { "signal": "SIGTERM" } })
    )
    .contains("Exit status: signal SIGTERM"));
    assert_eq!(background_argv("echo hi").len(), 3);
    assert_eq!(
        background_argv("echo hi").last().map(String::as_str),
        Some("echo hi")
    );
    assert_eq!(background_terminal_title("echo hi"), "Agent: echo hi");
}

#[test]
fn formats_lsp_diagnostics_and_symbols() {
    let diagnostics = format_lsp_diagnostics(
        "src/main.rs",
        &json!({
            "items": [{
                "range": { "start": { "line": 4, "character": 9 } },
                "severity": 1,
                "message": "cannot find value `foo`",
                "source": "rustc"
            }]
        }),
    );
    assert_eq!(
        diagnostics,
        "src/main.rs:5:10: [error] cannot find value `foo` (rustc)"
    );
    assert_eq!(
        format_lsp_diagnostics("src/main.rs", &json!({ "items": [] })),
        "No diagnostics (0 errors/warnings)."
    );
    let symbols = format_lsp_symbols(&json!({
        "symbols": [{ "name": "main", "kind": "function", "line": 10, "column": 1 }]
    }));
    assert_eq!(symbols, "10:1 function main");
}
