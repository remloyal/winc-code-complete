use super::*;
use crate::autocomplete::generate::FimError;
use crate::chat::session::{ChatMessage, ToolCall};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::stream::{parse_usage, StreamState};

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= pos + 4 + content_length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

async fn spawn_server(
    status: &'static str,
    content_type: &'static str,
    body_chunks: Vec<Vec<u8>>,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket).await;
        let total: usize = body_chunks.iter().map(Vec::len).sum();
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        for chunk in body_chunks {
            socket.write_all(&chunk).await.unwrap();
            tokio::task::yield_now().await;
        }
        let _ = socket.shutdown().await;
        request
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn resolves_messages_endpoint_variants() {
    assert_eq!(
        resolve_messages_endpoint(""),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("   "),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("https://api.anthropic.com"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("https://api.anthropic.com/"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("https://api.anthropic.com/v1"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("https://api.anthropic.com/v1/"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("https://api.anthropic.com/v1/messages"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("http://host/v1"),
        "http://host/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("http://host"),
        "http://host/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("http://host/gateway/v1/"),
        "http://host/gateway/v1/messages"
    );
    assert_eq!(
        resolve_messages_endpoint("http://host/messages"),
        "http://host/messages"
    );
}

#[test]
fn builds_messages_body_with_system_tools_and_tool_results() {
    let messages = vec![
        ChatMessage::new("system", "sys one"),
        ChatMessage::new("system", "  "),
        ChatMessage::new("system", "sys two"),
        ChatMessage::new("user", "hi"),
        ChatMessage::assistant_tool_calls(
            "checking",
            vec![
                ToolCall {
                    id: "toolu_1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"path":"a.rs"}"#.into(),
                },
                ToolCall {
                    id: "toolu_2".into(),
                    name: "bad_args".into(),
                    arguments: "not json".into(),
                },
            ],
        ),
        ChatMessage::tool_result("toolu_1", "file contents"),
        ChatMessage::tool_result("toolu_2", "error text"),
        ChatMessage::new("user", "continue"),
        ChatMessage::new("user", "more"),
    ];
    let tools = json!([
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a file",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } }
                }
            }
        }
    ]);
    let body = build_messages_body("claude-sonnet-4", &messages, Some(&tools), 0);
    assert_eq!(body["model"], "claude-sonnet-4");
    assert_eq!(body["max_tokens"], 1);
    assert_eq!(body["stream"], true);
    assert_eq!(body["system"], "sys one\n\nsys two");
    assert_eq!(body["tools"][0]["name"], "read_file");
    assert_eq!(body["tools"][0]["description"], "Read a file");
    assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    assert!(body["tools"][0].get("function").is_none());

    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0], json!({ "role": "user", "content": "hi" }));

    assert_eq!(msgs[1]["role"], "assistant");
    let assistant_blocks = msgs[1]["content"].as_array().unwrap();
    assert_eq!(assistant_blocks.len(), 3);
    assert_eq!(
        assistant_blocks[0],
        json!({ "type": "text", "text": "checking" })
    );
    assert_eq!(
        assistant_blocks[1],
        json!({
            "type": "tool_use",
            "id": "toolu_1",
            "name": "read_file",
            "input": { "path": "a.rs" }
        })
    );
    assert_eq!(
        assistant_blocks[2],
        json!({
            "type": "tool_use",
            "id": "toolu_2",
            "name": "bad_args",
            "input": {}
        })
    );

    assert_eq!(msgs[2]["role"], "user");
    let user_blocks = msgs[2]["content"].as_array().unwrap();
    assert_eq!(user_blocks.len(), 4);
    assert_eq!(
        user_blocks[0],
        json!({
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "content": "file contents"
        })
    );
    assert_eq!(
        user_blocks[1],
        json!({
            "type": "tool_result",
            "tool_use_id": "toolu_2",
            "content": "error text"
        })
    );
    assert_eq!(
        user_blocks[2],
        json!({ "type": "text", "text": "continue" })
    );
    assert_eq!(user_blocks[3], json!({ "type": "text", "text": "more" }));
}

#[test]
fn merges_consecutive_text_messages_and_ignores_invalid_tools() {
    let messages = vec![
        ChatMessage::new("user", "first"),
        ChatMessage::new("user", "second"),
        ChatMessage::new("assistant", "reply"),
        ChatMessage::new("assistant", "more"),
    ];
    let body = build_messages_body("m", &messages, Some(&json!("not-an-array")), 64);
    assert!(body.get("tools").is_none());
    assert!(body.get("system").is_none());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(
        msgs[0]["content"],
        json!([
            { "type": "text", "text": "first" },
            { "type": "text", "text": "second" }
        ])
    );
    assert_eq!(
        msgs[1]["content"],
        json!([
            { "type": "text", "text": "reply" },
            { "type": "text", "text": "more" }
        ])
    );
}

#[tokio::test]
async fn streams_text_tool_use_and_cache_usage() {
    let sse = concat!(
        "event: message_start\r\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":100,\"output_tokens\":1,\"cache_read_input_tokens\":40,\"cache_creation_input_tokens\":10}}}\r\n\r\n",
        "event: content_block_start\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n\r\n",
        "event: content_block_delta\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello \"}}\r\n\r\n",
        "event: content_block_delta\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"你好\"}}\r\n\r\n",
        "event: content_block_stop\r\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\r\n\r\n",
        "event: content_block_start\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\r\n\r\n",
        "event: content_block_delta\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\r\n\r\n",
        "event: content_block_delta\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"a.rs\\\"}\"}}\r\n\r\n",
        "event: content_block_stop\r\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\r\n\r\n",
        "event: message_delta\r\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":25}}\r\n\r\n",
        "event: message_stop\r\n",
        "data: {\"type\":\"message_stop\"}\r\n\r\n"
    );
    let bytes = sse.as_bytes().to_vec();
    // Split inside the multi-byte "你" to exercise byte-level line buffering.
    let split = sse.find('你').unwrap() + 1;
    let chunks = vec![bytes[..split].to_vec(), bytes[split..].to_vec()];
    let (base, handle) = spawn_server("200 OK", "text/event-stream", chunks).await;
    let http = reqwest::Client::new();
    let messages = vec![ChatMessage::new("user", "hi")];
    let mut deltas = String::new();
    let mut on_delta = |delta: &str| deltas.push_str(delta);
    let turn = stream_messages(
        &http,
        &base,
        "claude-sonnet-4",
        "test-key",
        &messages,
        None,
        None,
        None,
        &mut on_delta,
        &mut |_: &str| {},
    )
    .await
    .unwrap();
    let request = handle.await.unwrap();
    let request_lower = request.to_ascii_lowercase();
    assert!(request.starts_with("POST /v1/messages "), "{request}");
    assert!(request_lower.contains("x-api-key: test-key"), "{request}");
    assert!(
        request_lower.contains("anthropic-version: 2023-06-01"),
        "{request}"
    );
    assert!(
        request_lower.contains("content-type: application/json"),
        "{request}"
    );
    assert!(
        request_lower.contains("accept: text/event-stream"),
        "{request}"
    );
    assert!(request.contains("\"max_tokens\":4096"), "{request}");

    assert_eq!(turn.content, "Hello 你好");
    assert_eq!(deltas, "Hello 你好");
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].id, "toolu_1");
    assert_eq!(turn.tool_calls[0].name, "read_file");
    assert_eq!(turn.tool_calls[0].arguments, r#"{"path":"a.rs"}"#);
    let usage = turn.usage.unwrap();
    // Anthropic reports input_tokens (uncached), cache_creation and cache_read separately.
    assert_eq!(usage.prompt_tokens, 150);
    assert_eq!(usage.completion_tokens, 25);
    assert_eq!(usage.cache_hit_tokens, 40);
    assert_eq!(usage.cache_miss_tokens, 110);
    assert_eq!(usage.cache_write_tokens, 10);
    assert_eq!(
        usage.cache_hit_tokens + usage.cache_miss_tokens,
        usage.prompt_tokens
    );
}

#[tokio::test]
async fn parses_non_streaming_json_response() {
    let body = json!({
        "id": "msg_2",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4",
        "content": [
            { "type": "text", "text": "Hi there" },
            {
                "type": "tool_use",
                "id": "toolu_2",
                "name": "run_command",
                "input": { "cmd": "ls" }
            }
        ],
        "stop_reason": "tool_use",
        "usage": {
            "input_tokens": 50,
            "output_tokens": 7,
            "cache_read_input_tokens": 10,
            "cache_creation_input_tokens": 5
        }
    });
    let (base, handle) = spawn_server(
        "200 OK",
        "application/json",
        vec![body.to_string().into_bytes()],
    )
    .await;
    let http = reqwest::Client::new();
    let messages = vec![ChatMessage::new("user", "hi")];
    let mut on_delta = |_: &str| {};
    let turn = stream_messages(
        &http,
        &format!("{base}/v1"),
        "claude-sonnet-4",
        "k",
        &messages,
        None,
        None,
        None,
        &mut on_delta,
        &mut |_: &str| {},
    )
    .await
    .unwrap();
    let request = handle.await.unwrap();
    assert!(request.starts_with("POST /v1/messages "), "{request}");
    assert_eq!(turn.content, "Hi there");
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].id, "toolu_2");
    assert_eq!(turn.tool_calls[0].name, "run_command");
    assert_eq!(turn.tool_calls[0].arguments, r#"{"cmd":"ls"}"#);
    let usage = turn.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 65);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage.cache_hit_tokens, 10);
    assert_eq!(usage.cache_miss_tokens, 55);
    assert_eq!(usage.cache_write_tokens, 5);
}

#[tokio::test]
async fn maps_http_errors_to_fim_error() {
    let body =
        br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#
            .to_vec();
    let (base, handle) = spawn_server("401 Unauthorized", "application/json", vec![body]).await;
    let http = reqwest::Client::new();
    let messages = vec![ChatMessage::new("user", "hi")];
    let mut on_delta = |_: &str| {};
    let err = stream_messages(
        &http,
        &base,
        "claude",
        "bad-key",
        &messages,
        None,
        None,
        None,
        &mut on_delta,
        &mut |_: &str| {},
    )
    .await
    .unwrap_err();
    assert_eq!(err, FimError::Unauthorized("invalid x-api-key".to_owned()));
    let _ = handle.await.unwrap();
}

#[test]
fn prompt_caching_adds_cache_control_breakpoints_only_when_enabled() {
    let messages = vec![
        ChatMessage::new("system", "sys one"),
        ChatMessage::new("user", "hi"),
        ChatMessage::assistant_tool_calls(
            "checking",
            vec![ToolCall {
                id: "toolu_1".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"a.rs"}"#.into(),
            }],
        ),
        ChatMessage::tool_result("toolu_1", "file contents"),
        ChatMessage::new("user", "continue"),
    ];

    // Disabled: unchanged legacy body (string system, string message content, no cache_control).
    let plain = build_messages_body("claude-sonnet-4", &messages, None, 128);
    assert_eq!(plain["system"], "sys one");
    assert!(!plain.to_string().contains("cache_control"));
    assert_eq!(plain["messages"][0]["content"], "hi");

    let cached = build_messages_body_with_caching("claude-sonnet-4", &messages, None, 128, true);
    assert_eq!(
        cached["system"],
        json!([{
            "type": "text",
            "text": "sys one",
            "cache_control": { "type": "ephemeral" }
        }])
    );
    let cached_msgs = cached["messages"].as_array().unwrap();
    // Non-last message keeps its string content without cache_control.
    assert_eq!(cached_msgs[0], json!({ "role": "user", "content": "hi" }));
    // Last message merges tool_result + user text; breakpoint lands on the last text block.
    assert_eq!(cached_msgs[1]["role"], "assistant");
    let last = cached_msgs[2].as_object().unwrap();
    let blocks = last["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0].get("cache_control").is_none());
    assert_eq!(
        blocks[1],
        json!({
            "type": "text",
            "text": "continue",
            "cache_control": { "type": "ephemeral" }
        })
    );
    // Exactly two breakpoints: system + last message.
    let count = cached
        .to_string()
        .matches("\"cache_control\"")
        .count();
    assert_eq!(count, 2);

    // Last message with only tool_use blocks: breakpoint lands on tool_use.
    let tool_tail = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new("user", "run"),
        ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "toolu_9".into(),
                name: "run_command".into(),
                arguments: r#"{"cmd":"ls"}"#.into(),
            }],
        ),
    ];
    let body = build_messages_body_with_caching("claude", &tool_tail, None, 64, true);
    let last_blocks = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(
        last_blocks.last().unwrap()["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(last_blocks.last().unwrap()["type"], "tool_use");

    // Empty last message text is skipped (no empty text block with cache_control).
    let empty_tail = vec![
        ChatMessage::new("system", "sys"),
        ChatMessage::new("user", "hi"),
        ChatMessage::new("assistant", ""),
    ];
    let body = build_messages_body_with_caching("claude", &empty_tail, None, 64, true);
    // Trailing empty assistant message is left as an empty string without cache_control.
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["content"], "");
    assert!(!body.to_string().contains("cache_control\":{\"type\":\"ephemeral\"}},\"text\":\"\""));
    // System breakpoint still added; no breakpoint on the empty trailing message.
    assert_eq!(
        body.to_string().matches("\"cache_control\"").count(),
        1
    );
}

#[test]
fn prompt_caching_skips_image_only_last_block() {
    let dir = std::env::temp_dir().join(format!(
        "winc_anthropic_cache_img_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.png");
    std::fs::write(&path, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
    let image = crate::chat::image::ImageAttachment {
        path: path.to_string_lossy().replace('\\', "/"),
        name: "a.png".into(),
    };
    let mut msg = ChatMessage::new("user", "");
    msg.images.push(image);
    let messages = vec![ChatMessage::new("system", "sys"), msg];
    let body = build_messages_body_with_caching("claude", &messages, None, 64, true);
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "image");
    assert!(blocks[0].get("cache_control").is_none(), "image must not carry cache_control");
    // System breakpoint is still present.
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn usage_merges_cache_buckets_across_start_and_delta_without_double_counting() {
    let mut state = StreamState::default();
    state.apply_start_usage(&json!({
        "input_tokens": 20,
        "output_tokens": 1,
        "cache_read_input_tokens": 80,
        "cache_creation_input_tokens": 30
    }));
    assert_eq!(state.usage.prompt_tokens, 130);
    assert_eq!(state.usage.cache_hit_tokens, 80);
    assert_eq!(state.usage.cache_miss_tokens, 50);
    assert_eq!(state.usage.cache_write_tokens, 30);

    // message_delta typically only reports cumulative output_tokens.
    state.apply_delta_usage(&json!({ "output_tokens": 25 }));
    assert_eq!(state.usage.completion_tokens, 25);
    assert_eq!(state.usage.prompt_tokens, 130);
    assert_eq!(state.usage.cache_hit_tokens, 80);
    assert_eq!(state.usage.cache_miss_tokens, 50);
    assert_eq!(state.usage.cache_write_tokens, 30);

    // If message_delta repeats cache_read/input buckets, keep the totals consistent.
    state.apply_delta_usage(&json!({
        "input_tokens": 20,
        "cache_read_input_tokens": 100,
        "output_tokens": 30
    }));
    assert_eq!(state.usage.prompt_tokens, 150);
    assert_eq!(state.usage.cache_hit_tokens, 100);
    assert_eq!(state.usage.cache_miss_tokens, 50);
    assert_eq!(state.usage.cache_write_tokens, 30);
    assert_eq!(state.usage.completion_tokens, 30);

    // parse_usage (non-streaming JSON) maps the same buckets.
    let parsed = parse_usage(&json!({
        "input_tokens": 12,
        "output_tokens": 3,
        "cache_read_input_tokens": 64,
        "cache_creation_input_tokens": 24
    }))
    .unwrap();
    assert_eq!(parsed.prompt_tokens, 100);
    assert_eq!(parsed.cache_hit_tokens, 64);
    assert_eq!(parsed.cache_miss_tokens, 36);
    assert_eq!(parsed.cache_write_tokens, 24);
    assert_eq!(parsed.cache_hit_tokens + parsed.cache_miss_tokens, parsed.prompt_tokens);
    // Cache-only replies still produce usage.
    let cached_only = parse_usage(&json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "cache_read_input_tokens": 50
    }))
    .unwrap();
    assert_eq!(cached_only.prompt_tokens, 50);
    assert_eq!(cached_only.cache_hit_tokens, 50);
    assert_eq!(cached_only.cache_miss_tokens, 0);
    assert_eq!(cached_only.cache_write_tokens, 0);
}

#[test]
fn parses_streamed_thinking_blocks_separately_from_text() {
    let mut state = StreamState::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let lines = [
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"Start "}}"#,
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"more"}}"#,
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"opaque"}}"#,
        r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"text","text":""}}"#,
        r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Answer"}}"#,
        r#"data: {"type":"message_stop"}"#,
    ];
    for (i, line) in lines.iter().enumerate() {
        let done = state
            .push(
                line,
                &mut |d: &str| content.push_str(d),
                &mut |r: &str| reasoning.push_str(r),
            )
            .unwrap();
        assert_eq!(done, i == lines.len() - 1);
    }
    let turn = state.finish();
    assert_eq!(turn.content, "Answer");
    assert_eq!(turn.reasoning, "Start more");
    assert_eq!(content, "Answer");
    assert_eq!(reasoning, "Start more");
}

#[tokio::test]
async fn parses_non_streaming_thinking_blocks() {
    let body = json!({
        "id": "msg_3",
        "type": "message",
        "role": "assistant",
        "content": [
            { "type": "thinking", "thinking": "hidden reasoning", "signature": "sig" },
            { "type": "redacted_thinking", "data": "opaque" },
            { "type": "text", "text": "Visible" }
        ],
        "usage": { "input_tokens": 5, "output_tokens": 2 }
    });
    let (base, handle) = spawn_server(
        "200 OK",
        "application/json",
        vec![body.to_string().into_bytes()],
    )
    .await;
    let http = reqwest::Client::new();
    let messages = vec![ChatMessage::new("user", "hi")];
    let mut on_delta = |_: &str| {};
    let mut on_reasoning = |_: &str| {};
    let turn = stream_messages(
        &http,
        &base,
        "claude-sonnet-4",
        "k",
        &messages,
        None,
        None,
        None,
        &mut on_delta,
        &mut on_reasoning,
    )
    .await
    .unwrap();
    let _ = handle.await.unwrap();
    assert_eq!(turn.content, "Visible");
    assert_eq!(turn.reasoning, "hidden reasoning");
}

#[test]
fn thinking_is_not_sent_back_in_request_messages() {
    let mut assistant = ChatMessage::new("assistant", "reply");
    assistant.thought = "secret reasoning".to_owned();
    let messages = vec![ChatMessage::new("user", "hi"), assistant];
    let body = build_messages_body("claude-sonnet-4", &messages, None, 64);
    assert!(!body.to_string().contains("secret reasoning"));
}
