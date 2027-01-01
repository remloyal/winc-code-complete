use super::{
    chunk_text, fetch_embeddings, format_results, index_workspace, load_index, save_index, search,
    EmbeddingConfig, EmbeddingIndex, FileStamp, IndexedChunk,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

type MockHandler = Arc<dyn Fn(&str, &str) -> (u16, String) + Send + Sync>;
type RequestLog = Arc<Mutex<Vec<(String, Value)>>>;

fn temp_path(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "winc_complete_embeddings_{name}_{}_{id}",
        std::process::id()
    ))
}

async fn spawn_mock_server(handler: MockHandler) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_length = 0usize;
                loop {
                    let Ok(n) = socket.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            for line in head.lines() {
                                if let Some((name, value)) = line.split_once(':') {
                                    if name.eq_ignore_ascii_case("content-length") {
                                        content_length = value.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_length {
                            break;
                        }
                    }
                }
                let Some(end) = header_end else {
                    return;
                };
                let head = String::from_utf8_lossy(&buf[..end - 4]).to_string();
                let body_end = buf.len().min(end + content_length);
                let body = String::from_utf8_lossy(&buf[end..body_end]).to_string();
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let (status, response_body) = handler(&path, &body);
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
fn chunks_lines_with_overlap_and_skips_blank() {
    let text = (1..=50)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let chunks = chunk_text(&text, 40);
    assert_eq!(chunks.len(), 2);
    assert_eq!((chunks[0].0, chunks[0].1), (1, 40));
    assert_eq!((chunks[1].0, chunks[1].1), (33, 50));
    let first_lines: Vec<&str> = chunks[0].2.lines().collect();
    let second_lines: Vec<&str> = chunks[1].2.lines().collect();
    assert_eq!(first_lines.len(), 40);
    assert_eq!(second_lines.len(), 18);
    assert_eq!(&first_lines[32..40], &second_lines[0..8]);
    assert!(chunks[0].2.starts_with("line 1\n"));
    assert!(chunks[1].2.ends_with("line 50"));
    assert!(chunk_text("", 40).is_empty());
    assert!(chunk_text("   \n\t\n", 40).is_empty());
    assert!(chunk_text("line 1\nline 2", 0).is_empty());

    let mut lines = vec![""; 44];
    lines.push("code();");
    let blank_then_code = lines.join("\n");
    let chunks = chunk_text(&blank_then_code, 40);
    assert_eq!(chunks.len(), 1);
    assert_eq!((chunks[0].0, chunks[0].1), (33, 45));
    assert!(chunks[0].2.ends_with("code();"));
}

#[test]
fn searches_cosine_and_skips_invalid_vectors() {
    let make = |path: &str, vector: Vec<f32>| IndexedChunk {
        path: path.to_owned(),
        start_line: 1,
        end_line: 2,
        text: "text".to_owned(),
        vector,
    };
    let index = EmbeddingIndex {
        model: "m".to_owned(),
        files: BTreeMap::new(),
        chunks: vec![
            make("src/c.rs", vec![0.0, 1.0]),
            make("src/a.rs", vec![1.0, 0.0]),
            make("src/b.rs", vec![0.8, 0.6]),
            make("src/zero.rs", vec![0.0, 0.0]),
            make("src/mismatch.rs", vec![1.0, 0.0, 0.0]),
        ],
    };
    let results = search(&index, &[1.0, 0.0], 10);
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].1.path, "src/a.rs");
    assert!((results[0].0 - 1.0).abs() < 1e-5);
    assert_eq!(results[1].1.path, "src/b.rs");
    assert!((results[1].0 - 0.8).abs() < 1e-5);
    assert_eq!(results[2].1.path, "src/c.rs");
    assert!(results[2].0.abs() < 1e-5);
    let top1 = search(&index, &[1.0, 0.0], 1);
    assert_eq!(top1.len(), 1);
    assert_eq!(top1[0].1.path, "src/a.rs");
    assert!(search(&index, &[0.0, 0.0], 5).is_empty());
    assert!(search(&index, &[], 5).is_empty());
    assert!(search(&index, &[1.0, 0.0], 0).is_empty());
}

#[test]
fn saves_and_loads_index() {
    let dir = temp_path("cache_dir");
    let path = dir.join("nested/index.json");
    let mut files = BTreeMap::new();
    files.insert(
        "src/main.rs".to_owned(),
        FileStamp {
            mtime_ms: 123,
            size: 45,
            hash: 0xdead_beef,
        },
    );
    let index = EmbeddingIndex {
        model: "model-x".to_owned(),
        files,
        chunks: vec![IndexedChunk {
            path: "src/main.rs".to_owned(),
            start_line: 1,
            end_line: 3,
            text: "fn main() {}".to_owned(),
            vector: vec![0.5, -0.25],
        }],
    };
    save_index(&path, &index).unwrap();
    let loaded = load_index(&path).unwrap();
    assert_eq!(loaded.model, index.model);
    assert_eq!(loaded.files, index.files);
    assert_eq!(loaded.chunks, index.chunks);
    assert!(load_index(&temp_path("missing_index.json")).is_none());
    fs::write(&path, b"not json").unwrap();
    assert!(load_index(&path).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn formats_results_with_header_and_truncates() {
    let chunks = [
        IndexedChunk {
            path: "src/a.rs".to_owned(),
            start_line: 1,
            end_line: 2,
            text: "fn a() {\n}\n".to_owned(),
            vector: vec![1.0],
        },
        IndexedChunk {
            path: "src/b.rs".to_owned(),
            start_line: 10,
            end_line: 11,
            text: "fn b() {}".to_owned(),
            vector: vec![0.5],
        },
    ];
    let results = [(0.87f32, &chunks[0]), (0.5f32, &chunks[1])];
    let out = format_results(&results, 1000);
    assert!(out.contains("// src/a.rs:1-2 (score 0.87)"), "out: {out}");
    assert!(out.contains("fn a() {"), "out: {out}");
    assert!(out.contains("// src/b.rs:10-11 (score 0.50)"), "out: {out}");
    let truncated = format_results(&results, 24);
    assert_eq!(truncated.chars().count(), 24);
    assert!(
        truncated.starts_with("// src/a.rs:1-2 (score "),
        "out: {truncated}"
    );
    assert!(format_results(&results, 0).is_empty());
    assert!(format_results(&results[..0], 100).is_empty());
    let second_start = out.find("// src/b.rs").unwrap();
    let only_first = format_results(&results, second_start);
    assert!(only_first.contains("src/a.rs"));
    assert!(!only_first.contains("src/b.rs"));
}

#[tokio::test]
async fn fetch_embeddings_openai_batches_and_parses_response() {
    let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let handler: MockHandler = Arc::new(move |path: &str, body: &str| {
        let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        log.lock().unwrap().push((path.to_owned(), value.clone()));
        let inputs = value
            .get("input")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| {
                let len = input.as_str().map(str::len).unwrap_or(0) as f32;
                json!({"index": i, "embedding": [len, i as f32]})
            })
            .collect();
        data.reverse();
        (200, json!({"data": data}).to_string())
    });
    let (base, server) = spawn_mock_server(handler).await;
    let cfg = EmbeddingConfig {
        model: "embed-model".to_owned(),
        base_url: format!("{base}/v1/"),
        api_key: "test-key".to_owned(),
        ollama: false,
        cache_path: temp_path("openai_cache.json"),
    };
    let inputs: Vec<String> = (0..33).map(|i| format!("text-{i}")).collect();
    let vectors = fetch_embeddings(&reqwest::Client::new(), &cfg, &inputs)
        .await
        .unwrap();
    assert_eq!(vectors.len(), 33);
    for (i, vector) in vectors.iter().enumerate() {
        assert_eq!(vector.len(), 2);
        assert_eq!(vector[0], inputs[i].len() as f32);
        assert_eq!(vector[1], (i % 32) as f32);
    }
    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    assert!(recorded.iter().all(|(path, _)| path == "/v1/embeddings"));
    assert_eq!(recorded[0].1["model"], json!("embed-model"));
    assert_eq!(recorded[0].1["input"].as_array().unwrap().len(), 32);
    assert_eq!(recorded[1].1["input"].as_array().unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
async fn fetch_embeddings_ollama_embed_response() {
    let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let handler: MockHandler = Arc::new(move |path: &str, body: &str| {
        let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        log.lock().unwrap().push((path.to_owned(), value.clone()));
        let inputs = value
            .get("input")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let embeddings: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| {
                let len = input.as_str().map(str::len).unwrap_or(0) as f32;
                json!([len, 2.0 + i as f32])
            })
            .collect();
        (200, json!({"embeddings": embeddings}).to_string())
    });
    let (base, server) = spawn_mock_server(handler).await;
    let cfg = EmbeddingConfig {
        model: "nomic-embed-text".to_owned(),
        base_url: format!("{base}/"),
        api_key: String::new(),
        ollama: true,
        cache_path: temp_path("ollama_cache.json"),
    };
    let inputs = vec!["alpha".to_owned(), "beta".to_owned()];
    let vectors = fetch_embeddings(&reqwest::Client::new(), &cfg, &inputs)
        .await
        .unwrap();
    assert_eq!(vectors, vec![vec![5.0, 2.0], vec![4.0, 3.0]]);
    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, "/api/embed");
    assert_eq!(recorded[0].1["model"], json!("nomic-embed-text"));
    server.abort();
}

#[tokio::test]
async fn fetch_embeddings_ollama_legacy_response() {
    let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let handler: MockHandler = Arc::new(move |path: &str, body: &str| {
        let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        log.lock().unwrap().push((path.to_owned(), value.clone()));
        let prompt = value.get("prompt").and_then(Value::as_str).unwrap_or("");
        (
            200,
            json!({"embedding": [prompt.len() as f32, 7.0]}).to_string(),
        )
    });
    let (base, server) = spawn_mock_server(handler).await;
    let cfg = EmbeddingConfig {
        model: "legacy-model".to_owned(),
        base_url: format!("{base}/api/embeddings"),
        api_key: String::new(),
        ollama: true,
        cache_path: temp_path("ollama_legacy_cache.json"),
    };
    let inputs = vec!["one".to_owned(), "three".to_owned()];
    let vectors = fetch_embeddings(&reqwest::Client::new(), &cfg, &inputs)
        .await
        .unwrap();
    assert_eq!(vectors, vec![vec![3.0, 7.0], vec![5.0, 7.0]]);
    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    assert!(recorded.iter().all(|(path, _)| path == "/api/embeddings"));
    assert_eq!(recorded[0].1["prompt"], json!("one"));
    assert_eq!(recorded[1].1["prompt"], json!("three"));
    server.abort();
}

#[tokio::test]
async fn fetch_embeddings_reports_http_errors_and_invalid_config() {
    let handler: MockHandler =
        Arc::new(|_path, _body| (500, json!({"error": {"message": "boom"}}).to_string()));
    let (base, server) = spawn_mock_server(handler).await;
    let cfg = EmbeddingConfig {
        model: "m".to_owned(),
        base_url: format!("{base}/v1"),
        api_key: String::new(),
        ollama: false,
        cache_path: temp_path("error_cache.json"),
    };
    let err = fetch_embeddings(&reqwest::Client::new(), &cfg, &["x".to_owned()])
        .await
        .unwrap_err();
    assert!(err.contains("500"), "err: {err}");
    assert!(err.contains("boom"), "err: {err}");
    server.abort();

    let no_base = EmbeddingConfig {
        base_url: "  ".to_owned(),
        ..cfg.clone()
    };
    assert!(
        fetch_embeddings(&reqwest::Client::new(), &no_base, &["x".to_owned()])
            .await
            .is_err()
    );
    let no_model = EmbeddingConfig {
        model: " ".to_owned(),
        ..cfg
    };
    assert!(
        fetch_embeddings(&reqwest::Client::new(), &no_model, &["x".to_owned()])
            .await
            .is_err()
    );
    assert!(fetch_embeddings(&reqwest::Client::new(), &no_model, &[])
        .await
        .is_err());
}

#[tokio::test]
async fn indexes_workspace_and_reuses_cache_incrementally() {
    let root = temp_path("workspace");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("node_modules")).unwrap();
    fs::create_dir_all(root.join("dist")).unwrap();
    fs::write(
        root.join("src/a.rs"),
        "fn a() {\n    let marker_a = 1;\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/b.rs"),
        "fn b() {\n    let marker_b = 2;\n}\n",
    )
    .unwrap();
    fs::write(root.join("src/big.txt"), vec![b'a'; 300 * 1024]).unwrap();
    fs::write(root.join("src/blob.bin"), [0u8, 1, 2, 255]).unwrap();
    fs::write(root.join(".env"), "SECRET=1\n").unwrap();
    fs::write(root.join("node_modules/pkg.js"), "module.exports = 1;\n").unwrap();
    fs::write(root.join("dist/out.js"), "console.log(1);\n").unwrap();
    fs::write(root.join(".winc-completeignore"), "ignored.rs\n").unwrap();
    fs::write(root.join("ignored.rs"), "fn ignored() {}\n").unwrap();
    fs::write(root.join(".gitignore"), "gitignored.rs\n").unwrap();
    fs::write(root.join("gitignored.rs"), "fn gitignored() {}\n").unwrap();

    let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
    let phase = Arc::new(AtomicBool::new(false));
    let handler: MockHandler = {
        let requests = requests.clone();
        let phase = phase.clone();
        Arc::new(move |path: &str, body: &str| {
            let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            requests
                .lock()
                .unwrap()
                .push((path.to_owned(), value.clone()));
            let inputs = value
                .get("input")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let data: Vec<Value> = inputs
                .iter()
                .enumerate()
                .map(|(i, input)| {
                    let text = input.as_str().unwrap_or("");
                    let embedding = if phase.load(Ordering::SeqCst) {
                        json!([999.0, 2.0])
                    } else {
                        json!([text.len() as f32, 1.0])
                    };
                    json!({"index": i, "embedding": embedding})
                })
                .collect();
            (200, json!({"data": data}).to_string())
        })
    };
    let (base, server) = spawn_mock_server(handler).await;
    let cache_path = temp_path("workspace_cache.json");
    let cfg = EmbeddingConfig {
        model: "workspace-model".to_owned(),
        base_url: format!("{base}/v1"),
        api_key: String::new(),
        ollama: false,
        cache_path: cache_path.clone(),
    };

    let first = index_workspace(&reqwest::Client::new(), &cfg, &root)
        .await
        .unwrap();
    assert_eq!(first.model, "workspace-model");
    let paths: Vec<&str> = first.files.keys().map(String::as_str).collect();
    assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);
    assert_eq!(first.chunks.len(), 2);
    assert!(first.chunks.iter().any(|chunk| chunk.path == "src/a.rs"));
    assert!(first.chunks.iter().any(|chunk| chunk.path == "src/b.rs"));
    assert!(cache_path.is_file());
    let loaded = load_index(&cache_path).unwrap();
    assert_eq!(loaded.model, first.model);
    assert_eq!(loaded.files, first.files);
    assert_eq!(loaded.chunks.len(), first.chunks.len());

    let top = search(&first, &first.chunks[0].vector, 1);
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].1.path, first.chunks[0].path);
    assert!((top[0].0 - 1.0).abs() < 1e-5);

    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].1["input"].as_array().unwrap().len(), 2);
    let saved_b_vector = first
        .chunks
        .iter()
        .find(|chunk| chunk.path == "src/b.rs")
        .unwrap()
        .vector
        .clone();

    requests.lock().unwrap().clear();
    phase.store(true, Ordering::SeqCst);
    fs::write(
        root.join("src/a.rs"),
        "fn a() {\n    let marker_a = 99;\n    let extra = true;\n}\n",
    )
    .unwrap();
    let second = index_workspace(&reqwest::Client::new(), &cfg, &root)
        .await
        .unwrap();
    assert_eq!(second.files.len(), 2);
    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1);
    let inputs: Vec<String> = recorded[0].1["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect();
    assert!(inputs.iter().any(|text| text.contains("marker_a")));
    assert!(!inputs.iter().any(|text| text.contains("marker_b")));
    let a_chunk = second
        .chunks
        .iter()
        .find(|chunk| chunk.path == "src/a.rs")
        .unwrap();
    assert_eq!(a_chunk.vector, vec![999.0, 2.0]);
    let b_chunk = second
        .chunks
        .iter()
        .find(|chunk| chunk.path == "src/b.rs")
        .unwrap();
    assert_eq!(b_chunk.vector, saved_b_vector);

    server.abort();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_file(&cache_path);
}
