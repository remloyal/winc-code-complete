use super::*;
use ropey::Rope;
use serde_json::json;

fn doc_state(id: u64, path: &str, text: &str) -> DocumentState {
    DocumentState {
        id,
        revision: 1,
        path: Some(PathBuf::from(path)),
        name: Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned(),
        language: "python".into(),
        read_only: false,
        rope: Rope::from_str(text),
        desynced: false,
    }
}

#[test]
fn retrieves_open_tab_and_recent_edits() {
    let mut docs = DocumentStore::default();
    docs.open_from_params(&json!({
        "document": 1,
        "revision": 1,
        "name": "main.py",
        "path": "C:\\repo\\src\\main.py",
        "language": "python",
        "readOnly": false,
        "text": "def add(a, b):\n    return helper_value\n"
    }))
    .unwrap();
    docs.open_from_params(&json!({
        "document": 2,
        "revision": 1,
        "name": "helpers.py",
        "path": "C:\\repo\\src\\helpers.py",
        "language": "python",
        "readOnly": false,
        "text": "def helper_value():\n    return 42\n"
    }))
    .unwrap();

    let mut ctx = ContextEngine::new();
    ctx.set_workspace_root(Some(PathBuf::from("C:\\repo")));
    let sensitive = SensitiveMatcher::new();
    let current = docs.get(1).unwrap().clone();
    let pos = Position {
        line: 2,
        column: 24,
    }; // end of "    return helper_value"
    ctx.record_edit(
        1,
        Position {
            line: 2,
            column: 12,
        },
    );
    let header = ctx.build_header(&current, pos, &docs, &sensitive, 4096, true);
    assert!(header.contains("helper_value"), "header: {header}");
    assert!(header.contains("helpers.py"), "header: {header}");
    assert!(header.contains("recent edits"), "header: {header}");

    // Diagnostics near the cursor are included; far-away ones are omitted.
    ctx.record_diagnostics(
        1,
        vec![
            LspDiagnostic {
                line: 2,
                column: 5,
                severity: "error",
                message: "undefined name `helper_value`".into(),
            },
            LspDiagnostic {
                line: 200,
                column: 1,
                severity: "warning",
                message: "far away warning".into(),
            },
        ],
    );
    let header = ctx.build_header(&current, pos, &docs, &sensitive, 4096, true);
    assert!(header.contains("(diagnostics)"), "header: {header}");
    assert!(
        header.contains("[error] undefined name"),
        "header: {header}"
    );
    assert!(!header.contains("far away warning"), "header: {header}");
    assert!(ctx.has_recent_diagnostics(1));
}

#[test]
fn excludes_sensitive_open_tabs() {
    let mut docs = DocumentStore::default();
    docs.open_from_params(&json!({
        "document": 1, "revision": 1, "name": "main.py", "path": "C:\\repo\\main.py",
        "language": "python", "readOnly": false,
        "text": "x = helper_value\n"
    }))
    .unwrap();
    docs.open_from_params(&json!({
        "document": 2, "revision": 1, "name": ".env", "path": "C:\\repo\\.env",
        "language": "plaintext", "readOnly": false,
        "text": "API_KEY=helper_value\n"
    }))
    .unwrap();
    let mut ctx = ContextEngine::new();
    ctx.set_workspace_root(Some(PathBuf::from("C:\\repo")));
    let sensitive = SensitiveMatcher::new();
    let current = docs.get(1).unwrap().clone();
    let header = ctx.build_header(
        &current,
        Position {
            line: 1,
            column: 17,
        },
        &docs,
        &sensitive,
        4096,
        true,
    );
    assert!(!header.contains(".env"), "header: {header}");
    assert!(!header.contains("API_KEY"), "header: {header}");
}

#[test]
fn resolves_python_imports_from_workspace() {
    let root = std::env::temp_dir().join(format!("winc_complete_imports_{}", std::process::id()));
    let _ = fs::create_dir_all(root.join("utils"));
    fs::write(
        root.join("utils/calc.py"),
        "def compute_tax(amount):\n    return amount * 0.1\n",
    )
    .unwrap();
    fs::write(root.join(".winc-completeignore"), "ignored.py\n").unwrap();
    fs::write(
        root.join("utils/ignored.py"),
        "def compute_tax_secret():\n    pass\n",
    )
    .unwrap();
    let doc_path = root.join("app.py");
    fs::write(&doc_path, "").unwrap();
    let doc = doc_state(
        1,
        &doc_path.to_string_lossy(),
        "from utils.calc import compute_tax\n\ndef run():\n    compute_tax\n",
    );
    let mut docs = DocumentStore::default();
    docs.open_from_params(&json!({
        "document": 1, "revision": 1, "name": "app.py",
        "path": doc_path.to_string_lossy(), "language": "python",
        "readOnly": false, "text": "from utils.calc import compute_tax\n\ndef run():\n    compute_tax\n"
    }))
    .unwrap();
    let mut ctx = ContextEngine::new();
    ctx.set_workspace_root(Some(root.clone()));
    let mut sensitive = SensitiveMatcher::new();
    sensitive.set_workspace_root(Some(root.clone()));
    let header = ctx.build_header(
        &doc,
        Position {
            line: 4,
            column: 16,
        },
        &docs,
        &sensitive,
        4096,
        true,
    );
    assert!(header.contains("compute_tax(amount)"), "header: {header}");
    assert!(header.contains("utils/calc.py"), "header: {header}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pinned_header_stays_stable_within_bucket() {
    let mut docs = DocumentStore::default();
    docs.open_from_params(&json!({
        "document": 1, "revision": 1, "name": "main.py", "path": "C:\\repo\\main.py",
        "language": "python", "readOnly": false, "text": "def f():\n    pass\n"
    }))
    .unwrap();
    let current = docs.get(1).unwrap().clone();
    let mut ctx = ContextEngine::new();
    let sensitive = SensitiveMatcher::new();
    ctx.record_edit(1, Position { line: 2, column: 5 });
    let a = ctx.build_header(
        &current,
        Position { line: 2, column: 9 },
        &docs,
        &sensitive,
        4096,
        false,
    );
    // Second build within the same line bucket returns the pinned copy.
    let b = ctx.build_header(
        &current,
        Position { line: 2, column: 8 },
        &docs,
        &sensitive,
        4096,
        false,
    );
    assert_eq!(a, b);
    assert!(!a.is_empty());
}
