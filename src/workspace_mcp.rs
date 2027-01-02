//! Built-in read-only MCP server exposing the open workspace to external ACP agents.
//! Started as `<plugin> --mcp-workspace <root> [--allow-dir <dir>]...` over stdio JSON-RPC.

use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::privacy::SensitiveMatcher;

pub const SERVER_NAME: &str = "winc";
pub const ACP_SERVER_ID: &str = "winc-workspace";
pub const DISABLED_TOOL_MESSAGE: &str = "Tool disabled in Winc Complete settings";
const PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_RESULT: usize = 64 * 1024;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 500;
const MAX_SEARCH_MATCHES: usize = 100;
const MAX_SEARCH_FILES: usize = 5000;

const INSTRUCTIONS: &str = "\
This server connects you to the open Winc workspace. All tools are read-only. \
Paths are absolute or relative to the session working directory, and must stay inside the \
open workspace folders. Sensitive and ignored files are not returned.";

fn cut(text: &str) -> String {
    if text.len() <= MAX_RESULT {
        return text.to_owned();
    }
    let mut end = MAX_RESULT;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let shown = &text[..end];
    format!("{shown}\n[Cut after {} lines]", shown.lines().count())
}

fn parse_args(
    args: impl IntoIterator<Item = String>,
) -> Option<(PathBuf, Vec<PathBuf>, Vec<String>)> {
    let mut iter = args.into_iter();
    let mut root = None;
    let mut extra = Vec::new();
    let mut disabled = Vec::new();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--mcp-workspace" => root = iter.next().map(PathBuf::from),
            "--allow-dir" => {
                if let Some(dir) = iter.next() {
                    extra.push(PathBuf::from(dir));
                }
            }
            "--disabled-tool" => {
                if let Some(name) = iter.next() {
                    let name = name.trim();
                    if !name.is_empty() {
                        disabled.push(name.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    root.map(|root| (root, extra, disabled))
}

fn disabled_from_env() -> Vec<String> {
    let Some(raw) = std::env::var_os("WINC_MCP_DISABLED_TOOLS").filter(|value| !value.is_empty())
    else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw.to_string_lossy())
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

fn merge_disabled(args: Vec<String>, env: Vec<String>) -> Vec<String> {
    let mut out = args;
    for name in env {
        if !out.iter().any(|existing| existing == &name) {
            out.push(name);
        }
    }
    out
}

pub fn run_from_args(args: impl IntoIterator<Item = String>) {
    let Some((root, extra, disabled)) = parse_args(args) else {
        eprintln!(
            "usage: winc-complete --mcp-workspace <root> [--allow-dir <dir>]... [--disabled-tool <name>]..."
        );
        std::process::exit(2);
    };
    let disabled = merge_disabled(disabled, disabled_from_env());
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if disabled.is_empty() {
        let _ = serve(stdin.lock(), &mut out, &root, &extra);
    } else {
        let _ = serve_with_disabled(stdin.lock(), &mut out, &root, &extra, &disabled);
    }
}

fn roots(root: &Path, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in std::iter::once(root.to_path_buf()).chain(extra.iter().cloned()) {
        let canonical = path.canonicalize().unwrap_or(path);
        if canonical.is_dir() && !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

fn resolve_in_roots(roots: &[PathBuf], raw: &str) -> Result<PathBuf, String> {
    let Some(primary) = roots.first() else {
        return Err("no workspace folder is open".to_owned());
    };
    let requested = Path::new(raw);
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        primary.join(requested)
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|err| format!("{raw}: {err}"))?;
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(format!("{raw} is outside the open workspace folders"));
    }
    Ok(canonical)
}

fn is_blocked_path(path: &Path, matcher: &SensitiveMatcher) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    matcher.is_sensitive(Some(path), name)
}

fn read_text(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} is too large ({} KB, max {} KB)",
            path.display(),
            meta.len() / 1024,
            MAX_FILE_BYTES / 1024
        ));
    }
    let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return Err(format!("{} is not a text file", path.display()));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn display_path(roots: &[PathBuf], path: &Path) -> String {
    let primary = &roots[0];
    path.strip_prefix(primary)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_file(
    roots: &[PathBuf],
    matcher: &SensitiveMatcher,
    arguments: &Value,
) -> Result<String, String> {
    let raw = arguments["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| "The path is missing.".to_owned())?;
    let path = resolve_in_roots(roots, raw)?;
    if is_blocked_path(&path, matcher) {
        return Err(format!("{raw} is blocked by the privacy policy"));
    }
    let text = read_text(&path)?;
    let start = arguments["line"]
        .as_u64()
        .map(|line| line.max(1) as usize)
        .unwrap_or(1);
    let limit = arguments["limit"]
        .as_u64()
        .map(|limit| limit as usize)
        .unwrap_or(usize::MAX);
    let lines: Vec<&str> = text.lines().skip(start - 1).take(limit).collect();
    let body = lines.join("\n");
    if start > 1 || limit != usize::MAX {
        Ok(cut(&format!(
            "{}:{start}:\n{body}",
            display_path(roots, &path)
        )))
    } else {
        Ok(cut(&body))
    }
}

fn list_directory(
    roots: &[PathBuf],
    matcher: &SensitiveMatcher,
    arguments: &Value,
) -> Result<String, String> {
    let raw = arguments["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .unwrap_or(".");
    let dir = resolve_in_roots(roots, raw)?;
    if !dir.is_dir() {
        return Err(format!("{raw} is not a directory"));
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|err| format!("{raw}: {err}"))?.flatten() {
        let path = entry.path();
        if is_blocked_path(&path, matcher) {
            continue;
        }
        let mut name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            name.push('/');
        }
        entries.push(name);
    }
    entries.sort();
    let total = entries.len();
    entries.truncate(MAX_DIR_ENTRIES);
    let mut text = entries.join("\n");
    if total > MAX_DIR_ENTRIES {
        text.push_str(&format!(
            "\n[{} more entries]",
            total - MAX_DIR_ENTRIES
        ));
    }
    Ok(cut(&text))
}

fn search_files(
    roots: &[PathBuf],
    matcher: &SensitiveMatcher,
    arguments: &Value,
) -> Result<String, String> {
    let query = arguments["query"]
        .as_str()
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .ok_or_else(|| "The query is missing.".to_owned())?;
    let query_lower = query.to_ascii_lowercase();
    let raw = arguments["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .unwrap_or(".");
    let start = resolve_in_roots(roots, raw)?;
    let mut stack = vec![start];
    let mut files_seen = 0usize;
    let mut matches = Vec::new();
    while let Some(dir) = stack.pop() {
        if files_seen >= MAX_SEARCH_FILES || matches.len() >= MAX_SEARCH_MATCHES {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        children.sort();
        for path in children.into_iter().rev() {
            if files_seen >= MAX_SEARCH_FILES || matches.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            if is_blocked_path(&path, matcher) {
                continue;
            }
            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with('.') {
                    continue;
                }
                stack.push(path);
                continue;
            }
            files_seen += 1;
            let relative = display_path(roots, &path);
            if relative.to_ascii_lowercase().contains(&query_lower) {
                matches.push(relative.clone());
            }
            let Ok(text) = read_text(&path) else {
                continue;
            };
            for (line_no, line) in text.lines().enumerate() {
                if matches.len() >= MAX_SEARCH_MATCHES {
                    break;
                }
                if line.to_ascii_lowercase().contains(&query_lower) {
                    matches.push(format!("{relative}:{}: {}", line_no + 1, line.trim()));
                }
            }
        }
    }
    if matches.is_empty() {
        return Ok(format!("No matches for \"{query}\"."));
    }
    Ok(cut(&matches.join("\n")))
}

fn list_folders(roots: &[PathBuf]) -> Result<String, String> {
    let Some(primary) = roots.first() else {
        return Err("no workspace folder is open".to_owned());
    };
    let mut lines = vec![format!(
        "{} (session working directory)",
        primary.to_string_lossy()
    )];
    lines.extend(
        roots
            .iter()
            .skip(1)
            .map(|root| root.to_string_lossy().into_owned()),
    );
    Ok(lines.join("\n"))
}

fn tools() -> Value {
    let tool = |name: &str, description: &str, properties: Value, required: Value| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        })
    };
    json!([
        tool(
            "read_file",
            "Read a text file inside the open workspace folders. Sensitive and ignored files are blocked.",
            json!({
                "path": { "type": "string", "description": "Absolute, or relative to the session working directory" },
                "line": { "type": "integer", "minimum": 1, "description": "The first line" },
                "limit": { "type": "integer", "minimum": 1, "description": "The most lines" }
            }),
            json!(["path"]),
        ),
        tool(
            "list_directory",
            "List entries of a directory inside the open workspace folders.",
            json!({
                "path": { "type": "string", "description": "Directory path; defaults to the working directory" }
            }),
            json!([]),
        ),
        tool(
            "search_files",
            "Search file names and text contents for a case-insensitive substring inside the open workspace folders.",
            json!({
                "query": { "type": "string", "description": "Text or file name fragment to find" },
                "path": { "type": "string", "description": "Directory to search; defaults to the working directory" }
            }),
            json!(["query"]),
        ),
        tool(
            "list_workspace_folders",
            "List the open workspace folders as absolute paths, with the session working directory marked.",
            json!({}),
            json!([]),
        ),
    ])
}

fn tools_filtered(disabled: &[String]) -> Value {
    let mut tools = tools();
    if !disabled.is_empty() {
        if let Some(items) = tools.as_array_mut() {
            items.retain(|tool| {
                tool["name"]
                    .as_str()
                    .is_none_or(|name| !disabled.iter().any(|off| off == name))
            });
        }
    }
    tools
}

fn answer(
    roots: &[PathBuf],
    matcher: &SensitiveMatcher,
    method: Option<&str>,
    params: &Value,
    disabled: &[String],
) -> Value {
    let error = |code: i64, text: &str| json!({ "error": { "code": code, "message": text } });
    let result = match method {
        Some("initialize") => json!({
            "protocolVersion": params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION),
            "capabilities": { "tools": {} },
            "instructions": INSTRUCTIONS,
            "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") }
        }),
        Some("ping") => json!({}),
        Some("tools/list") => json!({ "tools": tools_filtered(disabled) }),
        Some("tools/call") => {
            let arguments = &params["arguments"];
            if let Some(name) = params["name"].as_str() {
                if disabled.iter().any(|off| off == name) {
                    return json!({
                        "result": {
                            "content": [{ "type": "text", "text": DISABLED_TOOL_MESSAGE }],
                            "isError": true
                        }
                    });
                }
            }
            let done = match params["name"].as_str() {
                Some("read_file") => read_file(roots, matcher, arguments),
                Some("list_directory") => list_directory(roots, matcher, arguments),
                Some("search_files") => search_files(roots, matcher, arguments),
                Some("list_workspace_folders") => list_folders(roots),
                _ => return error(-32602, "Unknown tool"),
            };
            let failed = done.is_err();
            let text = done.unwrap_or_else(|text| text);
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": failed
            })
        }
        _ => return error(-32601, "Method not found"),
    };
    json!({ "result": result })
}

/// Handles one MCP request in-process using the same workspace bounds, privacy filtering and
/// read-only tools as the stdio server, honoring stored per-tool disables for the `winc` server.
/// Returns `{ "result": ... }` or `{ "error": {...} }`.
pub fn handle_inner_request(
    root: &Path,
    extra: &[PathBuf],
    method: &str,
    params: &Value,
) -> Value {
    let disabled = crate::mcp::disabled_tool_names(SERVER_NAME, None);
    handle_inner_request_with_disabled(root, extra, method, params, &disabled)
}

/// Like [`handle_inner_request`] with an explicit disabled tool name list.
pub fn handle_inner_request_with_disabled(
    root: &Path,
    extra: &[PathBuf],
    method: &str,
    params: &Value,
    disabled: &[String],
) -> Value {
    let roots = roots(root, extra);
    let mut matcher = SensitiveMatcher::new();
    matcher.set_workspace_root(roots.first().cloned());
    answer(&roots, &matcher, Some(method), params, disabled)
}

pub fn serve<R: BufRead, W: Write>(
    reader: R,
    writer: W,
    root: &Path,
    extra: &[PathBuf],
) -> std::io::Result<()> {
    serve_with_disabled(reader, writer, root, extra, &[])
}

pub fn serve_with_disabled<R: BufRead, W: Write>(
    reader: R,
    mut writer: W,
    root: &Path,
    extra: &[PathBuf],
    disabled: &[String],
) -> std::io::Result<()> {
    let roots = roots(root, extra);
    let mut matcher = SensitiveMatcher::new();
    matcher.set_workspace_root(roots.first().cloned());
    matcher.refresh();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let mut reply = answer(
            &roots,
            &matcher,
            message["method"].as_str(),
            &message["params"],
            disabled,
        );
        reply["jsonrpc"] = json!("2.0");
        reply["id"] = id;
        writer.write_all(format!("{reply}\n").as_bytes())?;
        writer.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn call_tool(name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        })
    }

    #[test]
    fn serves_read_only_workspace_tools_with_bounds_and_privacy() {
        let dir = std::env::temp_dir().join(format!("winc_ws_mcp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {\n    println!(\"needle\");\n}\n").unwrap();
        fs::write(dir.join(".env"), "SECRET=1\n").unwrap();
        fs::write(dir.join("README.md"), "hello needle world\n").unwrap();

        let requests = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            call_tool("read_file", json!({"path": "src/main.rs", "line": 2, "limit": 1})),
            call_tool("read_file", json!({"path": "../outside.txt"})),
            call_tool("read_file", json!({"path": ".env"})),
            call_tool("list_directory", json!({})),
            call_tool("search_files", json!({"query": "needle"})),
            call_tool("list_workspace_folders", json!({})),
        ];
        let input: String = requests.iter().map(|request| format!("{request}\n")).collect();
        let mut output = Vec::new();
        serve(Cursor::new(input), &mut output, &dir, &[]).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 8, "{replies:?}");
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "winc");
        let tool_names: Vec<&str> = replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            tool_names,
            vec!["read_file", "list_directory", "search_files", "list_workspace_folders"]
        );
        assert_eq!(
            replies[2]["result"]["content"][0]["text"],
            "src/main.rs:2:\n    println!(\"needle\");"
        );
        assert_eq!(replies[3]["result"]["isError"], true, "{:?}", replies[3]);
        assert_eq!(replies[4]["result"]["isError"], true, "{:?}", replies[4]);
        let dir_list = replies[5]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(dir_list.contains("src/"), "{dir_list}");
        assert!(!dir_list.contains(".env"), "{dir_list}");
        let search = replies[6]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(search.contains("src/main.rs:2:"), "{search}");
        assert!(search.contains("README.md:1:"), "{search}");
        assert!(!search.contains(".env"), "{search}");
        let folders = replies[7]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(folders.contains("session working directory"), "{folders}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inner_request_reuses_stdio_tools_privacy_and_bounds() {
        let dir = std::env::temp_dir().join(format!(
            "winc_ws_mcp_inner_{}",
            std::process::id()
        ));
        let extra = std::env::temp_dir().join(format!(
            "winc_ws_mcp_inner_extra_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&extra);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(&extra).unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join(".env"), "SECRET=1\n").unwrap();
        fs::write(extra.join("notes.txt"), "extra note\n").unwrap();
        let extra_dirs = std::slice::from_ref(&extra);

        let init = handle_inner_request(&dir, extra_dirs, "initialize", &json!({}));
        assert_eq!(init["result"]["serverInfo"]["name"], "winc");
        assert!(init.get("error").is_none(), "{init}");

        let list = handle_inner_request(&dir, extra_dirs, "tools/list", &json!({}));
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 4);

        let read = handle_inner_request(
            &dir,
            extra_dirs,
            "tools/call",
            &json!({ "name": "read_file", "arguments": { "path": "src/main.rs" } }),
        );
        assert_eq!(read["result"]["isError"], false, "{read}");
        assert_eq!(read["result"]["content"][0]["text"], "fn main() {}");

        let extra_read = handle_inner_request(
            &dir,
            extra_dirs,
            "tools/call",
            &json!({ "name": "read_file", "arguments": { "path": extra.join("notes.txt").to_string_lossy() } }),
        );
        assert_eq!(extra_read["result"]["isError"], false, "{extra_read}");
        assert_eq!(extra_read["result"]["content"][0]["text"], "extra note");

        let outside = handle_inner_request(
            &dir,
            extra_dirs,
            "tools/call",
            &json!({ "name": "read_file", "arguments": { "path": "../outside.txt" } }),
        );
        assert_eq!(outside["result"]["isError"], true, "{outside}");

        let sensitive = handle_inner_request(
            &dir,
            extra_dirs,
            "tools/call",
            &json!({ "name": "read_file", "arguments": { "path": ".env" } }),
        );
        assert_eq!(sensitive["result"]["isError"], true, "{sensitive}");
        assert!(
            sensitive["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("privacy"),
            "{sensitive}"
        );

        let unknown_tool = handle_inner_request(
            &dir,
            extra_dirs,
            "tools/call",
            &json!({ "name": "missing", "arguments": {} }),
        );
        assert_eq!(unknown_tool["error"]["code"], -32602, "{unknown_tool}");

        let unknown_method = handle_inner_request(&dir, extra_dirs, "resources/list", &json!({}));
        assert_eq!(unknown_method["error"]["code"], -32601, "{unknown_method}");

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&extra);
    }

    #[test]
    fn disabled_tools_are_hidden_and_rejected_in_stdio_and_inner_paths() {
        let dir = std::env::temp_dir().join(format!(
            "winc_ws_mcp_disabled_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let disabled = vec!["read_file".to_owned()];
        let requests = [
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
            call_tool("read_file", json!({"path": "src/main.rs"})),
            call_tool("list_directory", json!({})),
        ];
        let input: String = requests.iter().map(|request| format!("{request}\n")).collect();
        let mut output = Vec::new();
        serve_with_disabled(Cursor::new(input), &mut output, &dir, &[], &disabled).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let names: Vec<&str> = replies[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(names, vec!["list_directory", "search_files", "list_workspace_folders"]);
        assert_eq!(replies[1]["result"]["isError"], true, "{:?}", replies[1]);
        assert_eq!(replies[1]["result"]["content"][0]["text"], DISABLED_TOOL_MESSAGE);
        assert_eq!(replies[2]["result"]["isError"], false, "{:?}", replies[2]);

        let list = handle_inner_request_with_disabled(
            &dir,
            &[],
            "tools/list",
            &json!({}),
            &disabled,
        );
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 3);
        assert!(!list.to_string().contains("\"name\":\"read_file\""));
        let rejected = handle_inner_request_with_disabled(
            &dir,
            &[],
            "tools/call",
            &json!({ "name": "read_file", "arguments": { "path": "src/main.rs" } }),
            &disabled,
        );
        assert_eq!(rejected["result"]["isError"], true, "{rejected}");
        assert_eq!(rejected["result"]["content"][0]["text"], DISABLED_TOOL_MESSAGE);
        let allowed = handle_inner_request_with_disabled(
            &dir,
            &[],
            "tools/call",
            &json!({ "name": "list_directory", "arguments": {} }),
            &disabled,
        );
        assert_eq!(allowed["result"]["isError"], false, "{allowed}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_disabled_tool_args_and_env_union() {
        let parsed = parse_args(
            [
                "--mcp-workspace",
                "/tmp/root",
                "--disabled-tool",
                "alpha",
                "--allow-dir",
                "/tmp/extra",
                "--disabled-tool",
                " beta ",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();
        assert_eq!(parsed.0, PathBuf::from("/tmp/root"));
        assert_eq!(parsed.1, vec![PathBuf::from("/tmp/extra")]);
        assert_eq!(parsed.2, vec!["alpha".to_owned(), "beta".to_owned()]);

        let old = std::env::var_os("WINC_MCP_DISABLED_TOOLS");
        std::env::set_var("WINC_MCP_DISABLED_TOOLS", r#"["beta"," gamma ",""]"#);
        let from_env = disabled_from_env();
        std::env::set_var("WINC_MCP_DISABLED_TOOLS", "not json");
        assert!(disabled_from_env().is_empty());
        match old {
            Some(value) => std::env::set_var("WINC_MCP_DISABLED_TOOLS", value),
            None => std::env::remove_var("WINC_MCP_DISABLED_TOOLS"),
        }
        let merged = merge_disabled(vec!["alpha".to_owned()], from_env);
        assert_eq!(merged, vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()]);
    }
}
