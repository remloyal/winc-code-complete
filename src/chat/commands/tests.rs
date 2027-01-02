use std::fs;
use std::path::PathBuf;

use super::load::valid_command_name;
use super::*;

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_commands_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".winc-complete/commands")).unwrap();
    root
}

#[test]
fn loads_custom_commands_with_frontmatter_and_arguments() {
    let root = temp_root("load");
    fs::write(
        root.join(".winc-complete/commands/review.md"),
        "---\ndescription: Review a change\nargument-hint: strict|quick\nalways: false\n---\nReview this code for $ARGUMENTS and list risks.",
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/commands/explain.md"),
        "Shadow builtin",
    )
    .unwrap();
    fs::write(root.join(".winc-complete/commands/empty.md"), "   ").unwrap();
    fs::write(root.join(".winc-complete/commands/notes.txt"), "ignored").unwrap();

    let commands = load_commands(Some(&root));
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].name, "review");
    assert_eq!(commands[0].description, "Review a change");
    assert_eq!(commands[0].argument_hint.as_deref(), Some("strict|quick"));
    assert_eq!(
        custom_command_argument_hint("review").as_deref(),
        Some("strict|quick")
    );
    assert_eq!(
        argument_hint_choices("strict|quick"),
        vec!["strict".to_owned(), "quick".to_owned()]
    );
    assert_eq!(
        argument_hint_choices("(choose) md | html"),
        vec!["md".to_owned(), "html".to_owned()]
    );
    assert!(argument_hint_choices("<path to file>").is_empty());
    assert!(argument_hint_choices("one|two|three|four|five|six|seven|eight|nine").is_empty());
    assert_eq!(
        expand_slash_command("/review api errors", &commands),
        "Review this code for api errors and list risks."
    );
    assert_eq!(
        expand_slash_command("/REVIEW", &commands),
        "Review this code for  and list risks."
    );
    // Builtins still win even if a file shadows them.
    assert!(expand_slash_command("/explain", &commands).starts_with("Explain this code"));
    // Unknown commands stay unchanged.
    assert_eq!(
        expand_slash_command("/missing hi", &commands),
        "/missing hi"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn appends_arguments_when_template_has_no_placeholder() {
    let root = temp_root("append");
    fs::write(
        root.join(".winc-complete/commands/check.md"),
        "Check compile errors and report findings.",
    )
    .unwrap();
    let commands = load_commands(Some(&root));
    assert_eq!(
        expand_slash_command("/check", &commands),
        "Check compile errors and report findings."
    );
    assert_eq!(
        expand_slash_command("/check only lib", &commands),
        "Check compile errors and report findings.\n\nonly lib"
    );
    assert!(load_commands(None).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn loads_namespaced_commands_from_subdirs_and_camel_case_hint() {
    let root = temp_root("namespaced");
    fs::create_dir_all(root.join(".winc-complete/commands/git")).unwrap();
    fs::write(
        root.join(".winc-complete/commands/git/commit.md"),
        "---\ndescription: Commit changes\nargumentHint: \"all|staged\"\n---\nCommit $ARGUMENTS",
    )
    .unwrap();
    let commands = load_commands(Some(&root));
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["git:commit"]);
    assert!(valid_command_name("git:push"));
    assert!(!valid_command_name("git::push"));
    assert_eq!(commands[0].argument_hint.as_deref(), Some("all|staged"));
    assert!(load_commands(None).is_empty());
    assert_eq!(custom_command_argument_hint("git:commit"), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn loads_prompt_files_by_name_and_path() {
    let root = temp_root("prompts");
    fs::create_dir_all(root.join(".winc-complete/prompts")).unwrap();
    fs::write(
        root.join(".winc-complete/prompts/review.md"),
        "Review this change carefully.",
    )
    .unwrap();
    fs::write(root.join("docs-style.md"), "Use short sentences.").unwrap();
    assert_eq!(
        load_prompt_file(Some(&root), "review").unwrap(),
        "Review this change carefully."
    );
    assert_eq!(
        load_prompt_file(Some(&root), "review.md").unwrap(),
        "Review this change carefully."
    );
    assert_eq!(
        load_prompt_file(Some(&root), "docs-style.md").unwrap(),
        "Use short sentences."
    );
    assert!(load_prompt_file(Some(&root), "missing").is_err());
    assert!(load_prompt_file(Some(&root), "../outside.md").is_err());
    assert!(load_prompt_file(None, "review").is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn parses_argument_schemas_from_frontmatter_and_hints() {
    let root = temp_root("arguments");
    fs::write(
        root.join(".winc-complete/commands/deploy.md"),
        "---\ndescription: Deploy target\narguments: path, mode=fast|slow\n---\nDeploy $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/commands/list.md"),
        "---\ndescription: List things\narguments:\n  - name\n  - target=<path>\n  - level=one|two|three\n---\nList $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/commands/schema.md"),
        "---\ndescription: Schema form\nargumentSchema: [src=<file>, flag=on|off]\n---\nSchema $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/commands/hint.md"),
        "---\ndescription: Hint\nargument-hint: \"a|b|c\"\n---\nHint $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/commands/pather.md"),
        "---\ndescription: Path hint\nargument-hint: <file>\n---\nPath $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/commands/txt.md"),
        "---\ndescription: Text hint\nargument-hint: <text>\n---\nText $ARGUMENTS",
    )
    .unwrap();
    fs::write(root.join("deploy.txt"), "x").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();

    let commands = load_commands(Some(&root));
    let deploy = commands.iter().find(|c| c.name == "deploy").unwrap();
    assert_eq!(
        deploy.arguments,
        vec![
            CommandArgument::path("path"),
            CommandArgument::options("mode", vec!["fast".into(), "slow".into()]),
        ]
    );
    let list = commands.iter().find(|c| c.name == "list").unwrap();
    assert_eq!(
        list.arguments,
        vec![
            CommandArgument::text("name"),
            CommandArgument::path("target"),
            CommandArgument::options("level", vec!["one".into(), "two".into(), "three".into()]),
        ]
    );
    let schema = commands.iter().find(|c| c.name == "schema").unwrap();
    assert_eq!(
        schema.arguments,
        vec![
            CommandArgument::path("src"),
            CommandArgument::options("flag", vec!["on".into(), "off".into()]),
        ]
    );
    let hint = commands.iter().find(|c| c.name == "hint").unwrap();
    assert_eq!(
        hint.arguments,
        vec![CommandArgument::options(
            "choice",
            vec!["a".into(), "b".into(), "c".into()]
        )]
    );
    let pather = commands.iter().find(|c| c.name == "pather").unwrap();
    assert_eq!(pather.arguments, vec![CommandArgument::path("path")]);
    let txt = commands.iter().find(|c| c.name == "txt").unwrap();
    assert_eq!(txt.arguments, vec![CommandArgument::text("text")]);

    // Helpers: builtins, custom cache, and candidate kinds.
    assert_eq!(
        local_command_arguments("export", Some(&root)),
        vec![CommandArgument::options(
            "choice",
            vec!["md".into(), "html".into()]
        )]
    );
    assert_eq!(
        local_command_arguments("explain", Some(&root)),
        vec![CommandArgument::text("text")]
    );
    assert_eq!(
        local_command_arguments("deploy", Some(&root)),
        deploy.arguments
    );
    assert_eq!(
        local_argument_candidates("export", 0, "", Some(&root)),
        vec!["md".to_owned(), "html".to_owned()]
    );
    assert_eq!(
        local_argument_candidates("deploy", 1, "", Some(&root)),
        vec!["fast".to_owned(), "slow".to_owned()]
    );
    let path_candidates = local_argument_candidates("deploy", 0, "src/", Some(&root));
    assert_eq!(path_candidates, vec!["src/main.rs".to_owned()]);
    assert!(local_argument_candidates("list", 0, "", Some(&root)).is_empty());
    assert_eq!(
        arguments_hint_text(deploy.arguments.as_slice()),
        "path mode=fast|slow"
    );
    assert!(local_command_arguments("missing", Some(&root)).is_empty());
    load_commands(None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn workspace_argument_candidates_filters_ignored_sensitive_and_sorted() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_arg_candidates_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::create_dir_all(root.join("node_modules")).unwrap();
    fs::create_dir_all(root.join(".venv")).unwrap();
    fs::create_dir_all(root.join("dist")).unwrap();
    fs::create_dir_all(root.join("build")).unwrap();
    fs::create_dir_all(root.join(".winc-complete/commands")).unwrap();
    fs::write(root.join("src/main.rs"), "main").unwrap();
    fs::write(root.join("src/lib.rs"), "lib").unwrap();
    fs::write(root.join("docs/guide.md"), "guide").unwrap();
    fs::write(root.join("ignored.txt"), "ignored").unwrap();
    fs::write(root.join("secret.pem"), "pem").unwrap();
    fs::write(root.join(".env"), "KEY=1").unwrap();
    fs::write(root.join(".hidden.txt"), "hidden").unwrap();
    fs::write(root.join(".git/config"), "git").unwrap();
    fs::write(root.join("target/out.rs"), "target").unwrap();
    fs::write(root.join("node_modules/pkg.js"), "pkg").unwrap();
    fs::write(root.join(".venv/py.py"), "py").unwrap();
    fs::write(root.join("dist/a.js"), "dist").unwrap();
    fs::write(root.join("build/b.js"), "build").unwrap();
    fs::write(root.join(".winc-complete/commands/x.md"), "cmd").unwrap();
    fs::write(root.join(".winc-completeignore"), "ignored.txt\n").unwrap();

    let all = workspace_argument_candidates(&root, "", 20);
    assert_eq!(
        all,
        vec![
            "docs/guide.md".to_owned(),
            "src/lib.rs".to_owned(),
            "src/main.rs".to_owned(),
        ]
    );
    assert_eq!(
        workspace_argument_candidates(&root, "SRC", 20),
        vec!["src/lib.rs".to_owned(), "src/main.rs".to_owned()]
    );
    assert_eq!(
        workspace_argument_candidates(&root, "MAIN", 20),
        vec!["src/main.rs".to_owned()]
    );
    assert_eq!(
        workspace_argument_candidates(&root, "", 1),
        vec!["docs/guide.md".to_owned()]
    );
    assert!(workspace_argument_candidates(&root, "", 0).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_argument_state_tracks_and_replaces_current_token() {
    let state = current_local_argument_state("/deploy ", "deploy").unwrap();
    assert_eq!(state.index, 0);
    assert_eq!(state.token, "");
    assert_eq!(state.start, "/deploy ".len());
    assert_eq!(state.end, "/deploy ".len());
    assert!(state.last_token.is_none());

    let state = current_local_argument_state("/deploy docs/gu", "deploy").unwrap();
    assert_eq!(state.index, 0);
    assert_eq!(state.token, "docs/gu");
    let replaced = replace_local_argument_choice("/deploy docs/gu", &state, "docs/guide.md");
    assert_eq!(replaced, "/deploy docs/guide.md ");

    let state = current_local_argument_state("/deploy docs/guide.md ", "deploy").unwrap();
    assert_eq!(state.index, 1);
    assert_eq!(state.token, "");
    assert_eq!(state.start, "/deploy docs/guide.md ".len());
    assert_eq!(state.last_token.as_ref().unwrap().text, "docs/guide.md");

    // Past the last argument, clamp to the last argument and replace its token.
    let state = clamped_local_argument_state("/export html ", "export", 1).unwrap();
    assert_eq!(state.index, 0);
    assert_eq!(state.token, "html");
    assert_eq!(
        replace_local_argument_choice("/export html ", &state, "md"),
        "/export md "
    );

    let state = clamped_local_argument_state("/deploy file fast ", "deploy", 2).unwrap();
    assert_eq!(state.index, 1);
    assert_eq!(state.token, "fast");

    // Leading whitespace offsets stay valid for the full draft.
    let draft = "  /deploy docs/gu";
    let state = current_local_argument_state(draft, "deploy").unwrap();
    assert_eq!(state.index, 0);
    assert_eq!(
        replace_local_argument_choice(draft, &state, "docs/guide.md"),
        "  /deploy docs/guide.md "
    );
    assert!(current_local_argument_state("/other ", "deploy").is_none());
    assert!(current_local_argument_state("/deploy", "deploy").is_none());
    assert!(clamped_local_argument_state("/deploy ", "deploy", 0).is_none());
}
