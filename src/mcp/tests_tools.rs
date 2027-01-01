use serde_json::json;

use super::*;

#[test]
fn sanitizes_tool_names_and_formats_results() {
    assert_eq!(
        exposed_tool_name("fs server", "read.file"),
        "mcp__fs_server__read_file"
    );
    let long = exposed_tool_name("a-very-long-server-name", &"x".repeat(80));
    assert_eq!(long.len(), 64);
    assert!(long.starts_with("mcp__a-very-long-server-name__"));

    let schema = tool_schema(&McpTool {
        exposed_name: "mcp__s__t".into(),
        server: "s".into(),
        original_name: "t".into(),
        description: "do things".into(),
        schema: json!({"type": "object", "properties": {"x": {"type": "string"}}}),
    });
    assert_eq!(schema["function"]["name"], "mcp__s__t");
    assert!(schema["function"]["description"]
        .as_str()
        .unwrap()
        .contains("do things"));

    assert_eq!(
        format_tool_result(&json!({"content": [{"type": "text", "text": "hello"}]})).unwrap(),
        "hello"
    );
    let err = format_tool_result(
        &json!({"content": [{"type": "text", "text": "boom"}], "isError": true}),
    )
    .unwrap_err();
    assert_eq!(err, "boom");
    assert_eq!(
        format_tool_result(&json!({"structuredContent": {"ok": true}})).unwrap(),
        "{\n  \"ok\": true\n}"
    );
}

