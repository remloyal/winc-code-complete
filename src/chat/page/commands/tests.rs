use super::*;

fn session_with_custom(entries: &[(&str, &str)]) -> ChatSession {
    let mut session = ChatSession::load(std::env::temp_dir().join(format!(
        "winc_complete_page_commands_test_{}.json",
        std::process::id()
    )));
    session.current_mut().messages.clear();
    session.custom_command_entries = entries
        .iter()
        .map(|(name, description)| ((*name).to_owned(), (*description).to_owned()))
        .collect();
    session
}

fn find_button(node: &Value, id: &str) -> Option<Value> {
    let object = node.as_object()?;
    if object.get("type").and_then(Value::as_str) == Some("button")
        && object.get("id").and_then(Value::as_str) == Some(id)
    {
        return Some(node.clone());
    }
    object
        .get("children")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|child| find_button(child, id))
}

#[test]
fn local_palette_groups_colons_and_hyphen_families_with_keyboard_order() {
    set_acp_view(None);
    let mut s = session_with_custom(&[
        ("git:commit", "Commit changes"),
        ("git:push", "Push changes"),
        ("goal", "Start a goal"),
        ("goal-review", "Review goal"),
    ]);
    s.draft = "/".into();
    let root = slash_panel_node(&s, UiLocale::En);
    let root_text = root.to_string();
    assert!(root_text.contains("slash_group:git"), "{root_text}");
    assert!(root_text.contains("slash_group:goal"), "{root_text}");
    assert!(root_text.contains("insertcmd:explain"), "{root_text}");
    assert!(root_text.contains("insertcmd:fix"), "{root_text}");
    assert!(!root_text.contains("insertcmd:git:commit"), "{root_text}");
    assert!(!root_text.contains("insertcmd:goal-review"), "{root_text}");
    // Built-ins stay first so keyboard navigation starts on /explain then /fix.
    let ids = slash_button_ids(&s, UiLocale::En);
    assert_eq!(ids[0], "insertcmd:explain");
    assert_eq!(ids[1], "insertcmd:fix");
    assert!(ids.contains(&"slash_group:git".to_owned()));
    assert!(ids.contains(&"slash_group:goal".to_owned()));
    assert!(find_button(&root, "insertcmd:explain").unwrap()["primary"] == true);
    assert!(slash_keys_active(&s, UiLocale::En));

    // `/git` and `/git:` open the namespace children.
    for draft in ["/git", "/git:"] {
        s.draft = draft.into();
        let text = slash_panel_node(&s, UiLocale::En).to_string();
        assert!(text.contains("insertcmd:git:commit"), "{draft}: {text}");
        assert!(text.contains("insertcmd:git:push"), "{draft}: {text}");
        assert!(!text.contains("slash_group:git"), "{draft}: {text}");
        assert_eq!(
            slash_button_ids(&s, UiLocale::En),
            vec!["insertcmd:git:commit", "insertcmd:git:push"]
        );
    }
    // Partial query filters children inside the group.
    s.draft = "/git:co".into();
    let filtered = slash_panel_node(&s, UiLocale::En).to_string();
    assert!(filtered.contains("insertcmd:git:commit"), "{filtered}");
    assert!(!filtered.contains("insertcmd:git:push"), "{filtered}");
    assert_eq!(
        slash_button_ids(&s, UiLocale::En),
        vec!["insertcmd:git:commit"]
    );

    // Hyphen family with an existing parent command shows the main command + child.
    s.draft = "/goal".into();
    let goal = slash_panel_node(&s, UiLocale::En);
    let goal_text = goal.to_string();
    assert!(goal_text.contains("insertcmd:goal"), "{goal_text}");
    assert!(goal_text.contains("insertcmd:goal-review"), "{goal_text}");
    assert_eq!(
        slash_button_ids(&s, UiLocale::En),
        vec!["insertcmd:goal", "insertcmd:goal-review"]
    );
    s.slash_selected = 1;
    let selected = slash_panel_node(&s, UiLocale::En);
    assert!(find_button(&selected, "insertcmd:goal").unwrap()["primary"] == false);
    assert!(find_button(&selected, "insertcmd:goal-review").unwrap()["primary"] == true);

    s.draft = "/goal-r".into();
    let goal_filtered = slash_panel_node(&s, UiLocale::En).to_string();
    assert!(
        goal_filtered.contains("insertcmd:goal-review"),
        "{goal_filtered}"
    );
    assert!(
        !goal_filtered.contains("insertcmd:goal\""),
        "{goal_filtered}"
    );

    s.draft = "/zzz".into();
    let missing = slash_panel_node(&s, UiLocale::En).to_string();
    assert!(missing.contains("No matching commands"), "{missing}");
    assert!(slash_button_ids(&s, UiLocale::En).is_empty());
    assert!(!slash_keys_active(&s, UiLocale::En));
}

#[test]
fn local_argument_hint_bar_and_enum_choices() {
    set_acp_view(None);
    let mut s = session_with_custom(&[]);
    s.draft = "/export".into();
    let palette = slash_panel_node(&s, UiLocale::En).to_string();
    assert!(palette.contains("args: md|html"), "{palette}");

    s.draft = "/export ".into();
    assert!(!slash_keys_active(&s, UiLocale::En));
    let bar = slash_panel_node(&s, UiLocale::En);
    let text = bar.to_string();
    assert!(text.contains("Input: md|html"), "{text}");
    assert!(text.contains("slash_arg:export:0"), "{text}");
    assert!(text.contains("slash_arg:export:1"), "{text}");
    assert!(text.contains("slash_arg_dismiss"), "{text}");
    assert!(!text.contains("insertcmd:"), "{text}");
    assert!(find_button(&bar, "slash_arg:export:0").unwrap()["text"] == "md");
    assert!(find_button(&bar, "slash_arg:export:1").unwrap()["text"] == "html");
    assert!(find_button(&bar, "slash_arg:export:1").unwrap()["primary"] == false);

    s.draft = "/export html".into();
    let selected = slash_panel_node(&s, UiLocale::En);
    assert!(find_button(&selected, "slash_arg:export:1").unwrap()["primary"] == true);
    assert!(find_button(&selected, "slash_arg:export:0").unwrap()["primary"] == false);

    s.draft = "/explain ".into();
    let free = slash_panel_node(&s, UiLocale::En);
    let free_text = free.to_string();
    assert!(free_text.contains("Input: <text>"), "{free_text}");
    assert!(!free_text.contains("slash_arg:explain:"), "{free_text}");
    assert!(free_text.contains("slash_arg_dismiss"), "{free_text}");

    s.draft = "/help ".into();
    let none = slash_panel_node(&s, UiLocale::En);
    assert_eq!(none["children"], json!([]));

    s.draft = "/export ".into();
    s.slash_closed = true;
    let closed = slash_panel_node(&s, UiLocale::En);
    assert_eq!(closed["children"], json!([]));
    s.slash_closed = false;
    let zh = slash_panel_node(&s, UiLocale::Zh).to_string();
    assert!(zh.contains("选项："), "{zh}");
}

#[test]
fn custom_argument_hint_loaded_from_command_files() {
    set_acp_view(None);
    let root = std::env::temp_dir().join(format!(
        "winc_complete_page_commands_hints_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete/commands/git")).unwrap();
    std::fs::write(
        root.join(".winc-complete/commands/git/commit.md"),
        "---\ndescription: Commit changes\nargument-hint: \"all|staged\"\n---\nCommit $ARGUMENTS",
    )
    .unwrap();
    std::fs::write(
        root.join(".winc-complete/commands/goal.md"),
        "---\ndescription: Start goal\nargument-hint: <target>\n---\nGoal $ARGUMENTS",
    )
    .unwrap();
    std::fs::write(
        root.join(".winc-complete/commands/goal-review.md"),
        "Review the current goal.",
    )
    .unwrap();
    let loaded = crate::chat::commands::load_commands(Some(&root));
    let mut session = ChatSession::load(std::env::temp_dir().join(format!(
        "winc_complete_page_commands_hints_session_{}.json",
        std::process::id()
    )));
    session.current_mut().messages.clear();
    session.custom_command_entries = loaded
        .iter()
        .map(|c| (c.name.clone(), c.description.clone()))
        .collect();

    session.draft = "/git".into();
    let palette = slash_panel_node(&session, UiLocale::En).to_string();
    assert!(palette.contains("insertcmd:git:commit"), "{palette}");
    assert!(palette.contains("args: all|staged"), "{palette}");

    session.draft = "/git:commit ".into();
    let bar = slash_panel_node(&session, UiLocale::En);
    let text = bar.to_string();
    assert!(text.contains("slash_arg:git:commit:0"), "{text}");
    assert!(text.contains("slash_arg:git:commit:1"), "{text}");
    assert!(find_button(&bar, "slash_arg:git:commit:0").unwrap()["text"] == "all");

    session.draft = "/goal ".into();
    let goal_bar = slash_panel_node(&session, UiLocale::En).to_string();
    assert!(goal_bar.contains("Input: <target>"), "{goal_bar}");
    assert!(!goal_bar.contains("slash_arg:goal:"), "{goal_bar}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn custom_argument_schema_renders_path_candidates_then_options() {
    set_acp_view(None);
    let root = std::env::temp_dir().join(format!(
        "winc_complete_page_commands_schema_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete/commands")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join("docs/guide.md"), "guide").unwrap();
    std::fs::write(
        root.join(".winc-complete/commands/deploy.md"),
        "---\ndescription: Deploy target\narguments: path, mode=fast|slow\n---\nDeploy $ARGUMENTS",
    )
    .unwrap();
    let loaded = crate::chat::commands::load_commands(Some(&root));
    let mut session = ChatSession::load(std::env::temp_dir().join(format!(
        "winc_complete_page_commands_schema_session_{}.json",
        std::process::id()
    )));
    session.current_mut().messages.clear();
    session.custom_command_entries = loaded
        .iter()
        .map(|c| (c.name.clone(), c.description.clone()))
        .collect();

    session.draft = "/deploy ".into();
    let bar = slash_panel_node(&session, UiLocale::En);
    let text = bar.to_string();
    assert!(text.contains("slash_arg:deploy:0"), "{text}");
    assert!(text.contains("slash_arg:deploy:1"), "{text}");
    assert!(text.contains("args: path"), "{text}");
    assert!(text.contains("docs/guide.md"), "{text}");
    assert!(text.contains("src/main.rs"), "{text}");
    assert!(find_button(&bar, "slash_arg:deploy:0").unwrap()["text"] == "docs/guide.md");

    session.draft = "/deploy docs/guide.md ".into();
    let next = slash_panel_node(&session, UiLocale::En);
    let next_text = next.to_string();
    assert!(next_text.contains("args: mode"), "{next_text}");
    assert_eq!(
        find_button(&next, "slash_arg:deploy:0").unwrap()["text"],
        "fast"
    );
    assert_eq!(
        find_button(&next, "slash_arg:deploy:1").unwrap()["text"],
        "slow"
    );
    assert_eq!(
        find_button(&next, "slash_arg:deploy:0").unwrap()["primary"],
        false
    );

    session.draft = "/deploy docs/guide.md sl".into();
    let partial = slash_panel_node(&session, UiLocale::En);
    assert!(
        partial.to_string().contains("slash_arg:deploy:1"),
        "{partial}"
    );

    crate::chat::commands::load_commands(None);
    let _ = std::fs::remove_dir_all(&root);
}
