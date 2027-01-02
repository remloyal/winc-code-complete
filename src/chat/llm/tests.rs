use super::stream::{
    extract_chat_json, parse_chat_stream_line, parse_usage, ChatStreamEvent, StreamState,
};
use super::types::resolve_models_endpoint;
use super::*;

use crate::chat::panel_settings::ReasoningLevel;
use crate::config::{CODESTRAL_DEFAULT_BASE, PluginConfig, Provider};

use serde_json::{json, Value};

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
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

async fn spawn_models_server(
    status: &'static str,
    body: &'static str,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut socket).await;
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        use tokio::io::AsyncWriteExt;
        socket.write_all(response.as_bytes()).await.unwrap();
        let _ = socket.shutdown().await;
        request
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn resolves_model_listing_endpoints() {
    assert_eq!(
        resolve_models_endpoint(Provider::DeepSeek, DEEPSEEK_CHAT_BASE),
        "https://api.deepseek.com/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Codestral, CODESTRAL_DEFAULT_BASE),
        "https://api.mistral.ai/v1/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Custom, "http://localhost:8000/v1/"),
        "http://localhost:8000/v1/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Custom, "http://localhost:8000/v1/models"),
        "http://localhost:8000/v1/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Anthropic, "https://api.anthropic.com"),
        "https://api.anthropic.com/v1/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Anthropic, "https://api.anthropic.com/v1"),
        "https://api.anthropic.com/v1/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Anthropic, "http://host/gateway/v1/"),
        "http://host/gateway/v1/models"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Ollama, "http://localhost:11434"),
        "http://localhost:11434/api/tags"
    );
    assert_eq!(
        resolve_models_endpoint(Provider::Ollama, "http://localhost:11434/api/chat"),
        "http://localhost:11434/api/tags"
    );
}

fn model_ids(models: &[ModelInfo]) -> Vec<String> {
    models.iter().map(|model| model.id.clone()).collect()
}

#[tokio::test]
async fn lists_openai_compatible_models_with_bearer_key() {
    let (base, server) = spawn_models_server(
        "200 OK",
        r#"{"data":[{"id":"model-b"},{"id":"model-a"},{"id":"model-b"},{"id":""}]}"#,
    )
    .await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": format!("{base}/v1")
    }));
    let models = list_models(&cfg, Some("sk-secret")).await.unwrap();
    assert_eq!(
        model_ids(&models),
        vec!["model-b".to_owned(), "model-a".to_owned()]
    );
    let request = server.await.unwrap();
    assert!(
        request.starts_with("GET /v1/models "),
        "unexpected request: {request}"
    );
    let lower = request.to_ascii_lowercase();
    assert!(
        lower.contains("authorization: bearer") && lower.contains("sk-secret"),
        "missing bearer key: {request}"
    );

    // No key means no Authorization header.
    let (base, server) = spawn_models_server("200 OK", r#"{"data":[{"id":"m"}]}"#).await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": base
    }));
    assert_eq!(
        model_ids(&list_models(&cfg, None).await.unwrap()),
        vec!["m".to_owned()]
    );
    let request = server.await.unwrap();
    assert!(
        !request.to_ascii_lowercase().contains("authorization:"),
        "unexpected auth header: {request}"
    );
}

#[tokio::test]
async fn parses_model_metadata_from_models_response() {
    let body = r#"{"data":[
        {
            "id":"group/deepseek-flash",
            "display_name":"永不卡住",
            "name":"永不卡住",
            "context_length":1000000,
            "context_window":1000000,
            "max_input_tokens":1000000,
            "max_output_tokens":393216,
            "modalities":{"input":["text","image","pdf"],"output":["text"]},
            "reasoning":true,
            "reasoning_levels":["low","high","max"],
            "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"max"}],
            "supported_parameters":["tools","tool_choice","reasoning"],
            "tool_call":true
        },
        {
            "id":"group/translate",
            "display_name":"翻译",
            "context_window":1048576,
            "max_output_tokens":524288,
            "modalities":{"input":["image"]}
        },
        {
            "id":"plain"
        },
        {
            "id":"or/model",
            "name":"OR Model",
            "context_length":128000,
            "top_provider":{"max_completion_tokens":4096},
            "architecture":{"modality":"text+image->text"},
            "supported_reasoning_levels":[{"effort":"high"}],
            "vision":true
        }
    ]}"#;
    let (base, server) = spawn_models_server("200 OK", body).await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": format!("{base}/v1")
    }));
    let models = list_models(&cfg, None).await.unwrap();
    let _ = server.await;
    assert_eq!(
        models[0],
        ModelInfo {
            id: "group/deepseek-flash".into(),
            display_name: "永不卡住".into(),
            context_window: 1_000_000,
            max_output_tokens: 393_216,
            input_text: true,
            input_image: true,
            reasoning: true,
            reasoning_levels: vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("high"),
                ReasoningLevel::from_tier("max"),
            ],
            supported_parameters: vec![
                "tools".into(),
                "tool_choice".into(),
                "reasoning".into(),
            ],
        }
    );
    assert_eq!(
        models[1],
        ModelInfo {
            id: "group/translate".into(),
            display_name: "翻译".into(),
            context_window: 1_048_576,
            max_output_tokens: 524_288,
            input_text: false,
            input_image: true,
            reasoning: false,
            reasoning_levels: vec![],
            supported_parameters: vec![],
        }
    );
    assert_eq!(
        models[2],
        ModelInfo {
            id: "plain".into(),
            display_name: "plain".into(),
            context_window: 0,
            max_output_tokens: 0,
            input_text: true,
            input_image: false,
            reasoning: false,
            reasoning_levels: vec![],
            supported_parameters: vec![],
        }
    );
    assert_eq!(
        models[3],
        ModelInfo {
            id: "or/model".into(),
            display_name: "OR Model".into(),
            context_window: 128_000,
            max_output_tokens: 4096,
            input_text: true,
            input_image: true,
            reasoning: true,
            reasoning_levels: vec![ReasoningLevel::from_tier("high")],
            supported_parameters: vec![],
        }
    );
}

#[tokio::test]
async fn lists_anthropic_models_with_anthropic_headers() {
    let (base, server) = spawn_models_server(
        "200 OK",
        r#"{"data":[{"id":"claude-a","display_name":"Claude A"},{"id":"claude-b"}]}"#,
    )
    .await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "anthropic",
        "baseUrl": base
    }));
    let models = list_models(&cfg, Some("sk-ant")).await.unwrap();
    assert_eq!(
        model_ids(&models),
        vec!["claude-a".to_owned(), "claude-b".to_owned()]
    );
    assert_eq!(models[0].display_name, "Claude A");
    assert_eq!(models[1].display_name, "claude-b");
    let request = server.await.unwrap();
    assert!(
        request.starts_with("GET /v1/models "),
        "unexpected request: {request}"
    );
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("x-api-key: sk-ant"), "{request}");
    assert!(lower.contains("anthropic-version: 2023-06-01"), "{request}");
}

#[tokio::test]
async fn lists_ollama_models_without_auth() {
    let (base, server) = spawn_models_server(
        "200 OK",
        r#"{"models":[{"name":"qwen2.5-coder:7b"},{"name":"llama3"},{"name":"qwen2.5-coder:7b"}]}"#,
    )
    .await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "ollama",
        "baseUrl": base
    }));
    let models = list_models(&cfg, Some("ignored")).await.unwrap();
    assert_eq!(
        model_ids(&models),
        vec!["qwen2.5-coder:7b".to_owned(), "llama3".to_owned()]
    );
    let request = server.await.unwrap();
    assert!(
        request.starts_with("GET /api/tags "),
        "unexpected request: {request}"
    );
    assert!(
        !request.to_ascii_lowercase().contains("authorization:"),
        "unexpected auth header: {request}"
    );
}

#[tokio::test]
async fn list_models_reports_readable_errors_without_key() {
    let (base, server) = spawn_models_server(
        "401 Unauthorized",
        r#"{"error":{"message":"invalid api key"}}"#,
    )
    .await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": format!("{base}/v1")
    }));
    let err = list_models(&cfg, Some("sk-super-secret"))
        .await
        .unwrap_err();
    assert!(err.contains("HTTP 401"), "{err}");
    assert!(err.contains("invalid api key"), "{err}");
    assert!(!err.contains("sk-super-secret"), "{err}");
    let _ = server.await;

    let (base, server) = spawn_models_server("200 OK", r#"{"data":[]}"#).await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": base
    }));
    let err = list_models(&cfg, None).await.unwrap_err();
    assert!(err.contains("no models"), "{err}");
    let _ = server.await;

    let (base, server) = spawn_models_server("200 OK", "not json").await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": base
    }));
    let err = list_models(&cfg, None).await.unwrap_err();
    assert!(err.contains("invalid JSON"), "{err}");
    let _ = server.await;

    let (base, server) = spawn_models_server("200 OK", r#"{"foo":1}"#).await;
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": base
    }));
    let err = list_models(&cfg, None).await.unwrap_err();
    assert!(err.contains("model list"), "{err}");
    let _ = server.await;
}

#[test]
fn resolves_chat_endpoints() {
    assert_eq!(
        resolve_chat_endpoint(Provider::DeepSeek, DEEPSEEK_CHAT_BASE),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        resolve_chat_endpoint(Provider::Codestral, CODESTRAL_DEFAULT_BASE),
        "https://api.mistral.ai/v1/chat/completions"
    );
    assert_eq!(
        resolve_chat_endpoint(Provider::Ollama, "http://localhost:11434"),
        "http://localhost:11434/api/chat"
    );
    assert_eq!(
        resolve_chat_endpoint(Provider::Custom, "http://localhost:8000/v1/"),
        "http://localhost:8000/v1/chat/completions"
    );
    assert_eq!(
        resolve_chat_endpoint(Provider::Anthropic, "https://api.anthropic.com"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_chat_endpoint(Provider::Anthropic, "https://api.anthropic.com/v1"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_chat_endpoint(Provider::Anthropic, "http://localhost:9000/v1/messages"),
        "http://localhost:9000/v1/messages"
    );
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "anthropic",
        "chatModel": "claude-sonnet-4-5"
    }));
    let chat = ChatModelConfig::resolve(&cfg);
    assert_eq!(chat.provider, Provider::Anthropic);
    assert_eq!(chat.api_key_secret.as_deref(), Some("anthropicApiKey"));
    assert_eq!(chat.model, "claude-sonnet-4-5");
}

#[test]
fn resolves_chat_model_config_from_settings_and_roles() {
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "deepseek",
        "chatModel": "custom-chat"
    }));
    let chat = ChatModelConfig::resolve(&cfg);
    assert_eq!(chat.provider, Provider::DeepSeek);
    assert_eq!(chat.model, "custom-chat");
    assert_eq!(chat.api_key_secret.as_deref(), Some("deepseekApiKey"));
    assert!(!chat.fallback_models.contains(&"custom-chat".to_owned()));

    let path = std::env::temp_dir().join(format!(
        "winc_complete_chat_role_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        r#"{"models":[{"roles":["chat"],"provider":"ollama","model":"qwen3:8b","apiKey":"deepseekApiKey"}]}"#,
    )
    .unwrap();
    let cfg = PluginConfig::from_settings(&json!({
        "provider": "deepseek",
        "configFile": path.to_string_lossy()
    }));
    let chat = ChatModelConfig::resolve(&cfg);
    assert_eq!(chat.provider, Provider::Ollama);
    assert_eq!(chat.model, "qwen3:8b");
    assert_eq!(chat.api_key_secret.as_deref(), Some("deepseekApiKey"));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn anthropic_chat_stream_respects_prompt_caching_flag() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut socket).await;
        let body = json!({
            "content": [{ "type": "text", "text": "Hi" }],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 4,
                "cache_read_input_tokens": 6,
                "cache_creation_input_tokens": 2
            }
        })
        .to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        use tokio::io::AsyncWriteExt;
        socket.write_all(response.as_bytes()).await.unwrap();
        let _ = socket.shutdown().await;
        request
    });
    let base = PluginConfig::from_settings(&json!({
        "provider": "anthropic",
        "baseUrl": format!("http://{addr}"),
        "chatModel": "claude-sonnet-4",
        "promptCaching": true,
        "promptCacheKey": "ignored-for-anthropic",
        "promptCacheRetention": "24h"
    }));
    let cfg = ChatModelConfig::resolve(&base);
    assert!(cfg.prompt_caching);
    let client = ChatClient::new().unwrap();
    let messages = vec![
        crate::chat::session::ChatMessage::new("system", "sys"),
        crate::chat::session::ChatMessage::new("user", "hi"),
    ];
    let mut deltas = String::new();
    let turn = client
        .chat_stream(
            &cfg,
            "test-key",
            &messages,
            None,
            None,
            |delta| deltas.push_str(delta),
            |_| {},
        )
        .await
        .unwrap();
    let request = handle.await.unwrap();
    assert!(
        request.contains("\"cache_control\":{\"type\":\"ephemeral\"}"),
        "{request}"
    );
    assert!(request.contains("\"system\":[{"), "{request}");
    assert!(
        request.matches("\"cache_control\":{\"type\":\"ephemeral\"}").count() >= 2,
        "expected system + last-message cache breakpoints: {request}"
    );
    // OpenAI-only prompt cache hints never leak into Anthropic requests.
    assert!(!request.contains("prompt_cache_key"), "{request}");
    assert!(!request.contains("prompt_cache_retention"), "{request}");
    assert_eq!(turn.content, "Hi");
    assert_eq!(deltas, "");
    let usage = turn.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 18);
    assert_eq!(usage.completion_tokens, 4);
    assert_eq!(usage.cache_hit_tokens, 6);
    assert_eq!(usage.cache_miss_tokens, 12);
    assert_eq!(usage.cache_write_tokens, 2);
}

async fn spawn_chat_json_server() -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut socket).await;
        let body = json!({
            "choices": [{ "message": { "content": "Hi" } }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 2 }
        })
        .to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        use tokio::io::AsyncWriteExt;
        socket.write_all(response.as_bytes()).await.unwrap();
        let _ = socket.shutdown().await;
        request
    });
    (format!("http://{addr}"), handle)
}

async fn chat_request_body(provider: &str, extra: &Value) -> (Value, String) {
    let (base, handle) = spawn_chat_json_server().await;
    let mut settings = json!({
        "provider": provider,
        "chatModel": "mock-chat"
    });
    if let (Some(target), Some(extra)) = (settings.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    let mut cfg = ChatModelConfig::resolve(&PluginConfig::from_settings(&settings));
    // DeepSeek/Codestral ignore settings baseUrl, so point every provider at the mock server.
    cfg.base_url = format!("{base}/v1");
    let client = ChatClient::new().unwrap();
    let messages = vec![crate::chat::session::ChatMessage::new("user", "hi")];
    let turn = client
        .chat_stream(&cfg, "test-key", &messages, None, None, |_| {}, |_| {})
        .await
        .unwrap();
    assert_eq!(turn.content, "Hi");
    let request = handle.await.unwrap();
    let body = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    (body, request)
}

#[tokio::test]
async fn prompt_cache_fields_are_sent_for_custom_and_deepseek() {
    for provider in ["custom", "deepseek"] {
        let (body, request) = chat_request_body(
            provider,
            &json!({ "promptCacheKey": "session-abc", "promptCacheRetention": "24h" }),
        )
        .await;
        assert_eq!(
            body["prompt_cache_key"], "session-abc",
            "{provider}: {request}"
        );
        assert_eq!(
            body["prompt_cache_retention"], "24h",
            "{provider}: {request}"
        );
    }
}

#[tokio::test]
async fn prompt_cache_fields_are_omitted_by_default_and_outside_supported_providers() {
    // Default settings keep the request body unchanged.
    for provider in ["custom", "deepseek"] {
        let (body, request) = chat_request_body(provider, &json!({})).await;
        assert!(
            body.get("prompt_cache_key").is_none(),
            "{provider}: {request}"
        );
        assert!(
            body.get("prompt_cache_retention").is_none(),
            "{provider}: {request}"
        );
    }
    // Codestral (Mistral) and Ollama native requests never carry the fields.
    for provider in ["codestral", "ollama"] {
        let (body, request) = chat_request_body(
            provider,
            &json!({ "promptCacheKey": "session-abc", "promptCacheRetention": "in_memory" }),
        )
        .await;
        assert!(
            body.get("prompt_cache_key").is_none(),
            "{provider}: {request}"
        );
        assert!(
            body.get("prompt_cache_retention").is_none(),
            "{provider}: {request}"
        );
    }
}

#[test]
fn prompt_cache_fields_are_opt_in_and_validated() {
    let mut body = openai::chat_body(
        "m",
        vec![json!({ "role": "user", "content": "hi" })],
        None,
        None,
        0,
    );
    openai::apply_prompt_cache_fields(&mut body, "  ", "  ");
    assert!(body.get("prompt_cache_key").is_none());
    assert!(body.get("prompt_cache_retention").is_none());

    openai::apply_prompt_cache_fields(&mut body, " winc-chat ", "24h");
    assert_eq!(body["prompt_cache_key"], "winc-chat");
    assert_eq!(body["prompt_cache_retention"], "24h");

    let mut body = json!({});
    openai::apply_prompt_cache_fields(&mut body, "", "bogus");
    assert!(body.get("prompt_cache_key").is_none());
    assert!(body.get("prompt_cache_retention").is_none());

    let mut body = json!({});
    openai::apply_prompt_cache_fields(&mut body, "", "IN_MEMORY");
    assert_eq!(body["prompt_cache_retention"], "in_memory");
}

#[test]
fn accumulates_streamed_tool_call_deltas() {
    let mut state = StreamState::default();
    let mut deltas = String::new();
    let mut cb = |d: &str| deltas.push_str(d);
    let line1 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_9","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#;
    let line2 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"a.rs\"}"}}]}}]}"#;
    assert!(!state.push(parse_chat_stream_line(line1, false), &mut cb, &mut |_| {}));
    assert!(!state.push(parse_chat_stream_line(line2, false), &mut cb, &mut |_| {}));
    let turn = state.finish(None);
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].id, "call_9");
    assert_eq!(turn.tool_calls[0].name, "read_file");
    assert_eq!(turn.tool_calls[0].arguments, r#"{"path":"a.rs"}"#);
    assert!(deltas.is_empty());
}

#[test]
fn parses_openai_cache_usage_details() {
    let usage = parse_usage(Some(&json!({
        "prompt_tokens": 34,
        "completion_tokens": 9,
        "prompt_cache_hit_tokens": 16,
        "prompt_cache_miss_tokens": 18
    })))
    .unwrap();
    assert_eq!(usage.cache_hit_tokens, 16);
    assert_eq!(usage.cache_miss_tokens, 18);
    let usage = parse_usage(Some(&json!({
        "prompt_tokens": 20,
        "completion_tokens": 2,
        "prompt_tokens_details": { "cached_tokens": 5 }
    })))
    .unwrap();
    assert_eq!(usage.cache_hit_tokens, 5);
    assert_eq!(usage.cache_miss_tokens, 15);
    let usage = parse_usage(Some(&json!({
        "prompt_tokens": 10,
        "completion_tokens": 3
    })))
    .unwrap();
    assert_eq!(usage.cache_hit_tokens, 0);
    assert_eq!(usage.cache_miss_tokens, 10);
}

#[test]
fn parses_sse_and_ollama_chat_chunks() {
    match parse_chat_stream_line(
        r#"data: {"choices":[{"delta":{"content":"hello"}}]}"#,
        false,
    ) {
        ChatStreamEvent::Chunk { delta, .. } => assert_eq!(delta.as_deref(), Some("hello")),
        _ => panic!("expected chunk"),
    }
    assert!(matches!(
        parse_chat_stream_line("data: [DONE]", false),
        ChatStreamEvent::Done
    ));
    match parse_chat_stream_line(
        r#"{"message":{"content":"hi"},"done":true,"prompt_eval_count":3,"eval_count":1}"#,
        true,
    ) {
        ChatStreamEvent::Chunk { delta, done, .. } => {
            assert_eq!(delta.as_deref(), Some("hi"));
            assert!(done);
        }
        _ => panic!("expected ollama chunk"),
    }
}

#[test]
fn streams_openai_reasoning_content_and_content_separately() {
    let mut state = StreamState::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let lines = [
        r#"data: {"choices":[{"delta":{"reasoning_content":"think "}}]}"#,
        r#"data: {"choices":[{"delta":{"reasoning":"more"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"answer"}}]}"#,
    ];
    for line in lines {
        assert!(!state.push(
            parse_chat_stream_line(line, false),
            &mut |d: &str| content.push_str(d),
            &mut |r: &str| reasoning.push_str(r),
        ));
    }
    let turn = state.finish(None);
    assert_eq!(turn.content, "answer");
    assert_eq!(turn.reasoning, "think more");
    assert_eq!(content, "answer");
    assert_eq!(reasoning, "think more");
}

#[test]
fn parses_mixed_reasoning_and_content_in_one_chunk() {
    match parse_chat_stream_line(
        r#"data: {"choices":[{"delta":{"reasoning":"r","content":"c"}}]}"#,
        false,
    ) {
        ChatStreamEvent::Chunk {
            delta, reasoning, ..
        } => {
            assert_eq!(delta.as_deref(), Some("c"));
            assert_eq!(reasoning.as_deref(), Some("r"));
        }
        _ => panic!("expected chunk"),
    }
}

#[test]
fn parses_non_streaming_reasoning_fields() {
    let (content, reasoning, _, _) = extract_chat_json(
        &json!({ "choices": [{ "message": { "content": "hi", "reasoning_content": "deep" } }] }),
        false,
    );
    assert_eq!(content.as_deref(), Some("hi"));
    assert_eq!(reasoning.as_deref(), Some("deep"));

    let (_, reasoning, _, _) = extract_chat_json(
        &json!({ "choices": [{ "message": { "content": "hi", "reasoning": "gw" } }] }),
        false,
    );
    assert_eq!(reasoning.as_deref(), Some("gw"));
}

#[test]
fn parses_ollama_thinking_stream_and_json() {
    let mut state = StreamState::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    assert!(state.push(
        parse_chat_stream_line(
            r#"{"message":{"content":"done","thinking":"plan"},"done":true}"#,
            true,
        ),
        &mut |d: &str| content.push_str(d),
        &mut |r: &str| reasoning.push_str(r),
    ));
    let turn = state.finish(None);
    assert_eq!(turn.content, "done");
    assert_eq!(turn.reasoning, "plan");
    assert_eq!(content, "done");
    assert_eq!(reasoning, "plan");

    let (content, reasoning, _, _) = extract_chat_json(
        &json!({ "message": { "content": "answer", "thinking": "reason" } }),
        true,
    );
    assert_eq!(content.as_deref(), Some("answer"));
    assert_eq!(reasoning.as_deref(), Some("reason"));

    let (_, reasoning, _, _) = extract_chat_json(
        &json!({ "response": { "thinking": "gen-reason" } }),
        true,
    );
    assert_eq!(reasoning.as_deref(), Some("gen-reason"));

    let (_, reasoning, _, _) = extract_chat_json(
        &json!({ "message": { "content": "answer", "reasoning_content": "alt" } }),
        true,
    );
    assert_eq!(reasoning.as_deref(), Some("alt"));
}

async fn spawn_chat_sse_server(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut socket).await;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        use tokio::io::AsyncWriteExt;
        socket.write_all(response.as_bytes()).await.unwrap();
        let _ = socket.shutdown().await;
        request
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn chat_stream_keeps_reasoning_out_of_content_and_history() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"secret thought\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    let (base, handle) = spawn_chat_sse_server(sse).await;
    let base = format!("{base}/v1");
    let cfg = ChatModelConfig::resolve(&PluginConfig::from_settings(&json!({
        "provider": "custom",
        "baseUrl": base,
        "chatModel": "mock-chat"
    })));
    let client = ChatClient::new().unwrap();
    let messages = vec![crate::chat::session::ChatMessage::new("user", "hi")];
    let mut content = String::new();
    let mut reasoning = String::new();
    let turn = client
        .chat_stream(
            &cfg,
            "test-key",
            &messages,
            None,
            None,
            |d| content.push_str(d),
            |r| reasoning.push_str(r),
        )
        .await
        .unwrap();
    let request = handle.await.unwrap();
    assert_eq!(turn.content, "answer");
    assert_eq!(turn.reasoning, "secret thought");
    assert_eq!(content, "answer");
    assert_eq!(reasoning, "secret thought");
    assert!(!request.contains("secret thought"), "{request}");

    // Assistant history carries only the visible answer; reasoning is never sent back.
    let assistant = crate::chat::session::ChatMessage::new("assistant", turn.content);
    assert!(!assistant.to_wire().to_string().contains("secret thought"));
}
