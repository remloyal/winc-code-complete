use std::time::Duration;

use serde_json::{json, Value};

use super::EmbeddingConfig;

const EMBED_BATCH_SIZE: usize = 32;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Requests embeddings for `inputs` in batches of 32.
pub async fn fetch_embeddings(
    http: &reqwest::Client,
    cfg: &EmbeddingConfig,
    inputs: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    validate_config(cfg)?;
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let base = cfg.base_url.trim().trim_end_matches('/');
    let endpoint = if cfg.ollama {
        if base.ends_with("/api/embed") || base.ends_with("/api/embeddings") {
            base.to_owned()
        } else {
            format!("{base}/api/embed")
        }
    } else if base.ends_with("/embeddings") {
        base.to_owned()
    } else {
        format!("{base}/embeddings")
    };
    let legacy_ollama = cfg.ollama && endpoint.ends_with("/api/embeddings");

    let mut out = Vec::with_capacity(inputs.len());
    for batch in inputs.chunks(EMBED_BATCH_SIZE) {
        if legacy_ollama {
            for input in batch {
                let body = json!({ "model": cfg.model, "prompt": input });
                let value = post_json(http, cfg, &endpoint, &body).await?;
                let mut parsed = parse_ollama_embeddings(&value)?;
                let vector = parsed
                    .pop()
                    .ok_or_else(|| "Ollama embedding response was empty".to_owned())?;
                if !parsed.is_empty() {
                    return Err(
                        "Ollama legacy endpoint returned multiple embeddings for one input"
                            .to_owned(),
                    );
                }
                out.push(vector);
            }
            continue;
        }
        let body = json!({ "model": cfg.model, "input": batch });
        let value = post_json(http, cfg, &endpoint, &body).await?;
        let parsed = if cfg.ollama {
            parse_ollama_embeddings(&value)?
        } else {
            parse_openai_embeddings(&value)?
        };
        if parsed.len() != batch.len() {
            return Err(format!(
                "embedding API returned {} vectors for {} inputs",
                parsed.len(),
                batch.len()
            ));
        }
        out.extend(parsed);
    }
    Ok(out)
}

pub(super) fn validate_config(cfg: &EmbeddingConfig) -> Result<(), String> {
    if cfg.base_url.trim().is_empty() {
        return Err("embedding base_url is empty".to_owned());
    }
    if cfg.model.trim().is_empty() {
        return Err("embedding model is empty".to_owned());
    }
    Ok(())
}

async fn post_json(
    http: &reqwest::Client,
    cfg: &EmbeddingConfig,
    endpoint: &str,
    body: &Value,
) -> Result<Value, String> {
    let mut builder = http.post(endpoint).json(body);
    if !cfg.ollama && !cfg.api_key.trim().is_empty() {
        builder = builder.bearer_auth(cfg.api_key.trim());
    }
    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let response = builder
            .send()
            .await
            .map_err(|e| format!("embedding request failed: {e}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| format!("embedding response read failed: {e}"))?;
        Ok::<(reqwest::StatusCode, String), String>((status, text))
    })
    .await;
    let (status, text) = match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Err(format!(
                "embedding request timed out after {}s",
                REQUEST_TIMEOUT.as_secs()
            ))
        }
    };
    if !status.is_success() {
        return Err(format!(
            "embedding API HTTP {}: {}",
            status.as_u16(),
            extract_error_message(&text)
        ));
    }
    serde_json::from_str::<Value>(&text)
        .map_err(|e| format!("invalid embedding response JSON: {e}"))
}

fn parse_openai_embeddings(value: &Value) -> Result<Vec<Vec<f32>>, String> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` in OpenAI embedding response".to_owned())?;
    let mut entries: Vec<(usize, usize, Vec<f32>)> = Vec::with_capacity(data.len());
    for (position, item) in data.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .map(|i| i as usize)
            .unwrap_or(position);
        let embedding = item
            .get("embedding")
            .ok_or_else(|| "missing `embedding` in OpenAI embedding response".to_owned())?;
        entries.push((index, position, parse_vector(embedding)?));
    }
    entries.sort_by_key(|(index, position, _)| (*index, *position));
    Ok(entries.into_iter().map(|(_, _, vector)| vector).collect())
}

fn parse_ollama_embeddings(value: &Value) -> Result<Vec<Vec<f32>>, String> {
    if let Some(embeddings) = value.get("embeddings").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(embeddings.len());
        for embedding in embeddings {
            out.push(parse_vector(embedding)?);
        }
        return Ok(out);
    }
    if let Some(embedding) = value.get("embedding") {
        return Ok(vec![parse_vector(embedding)?]);
    }
    Err("missing `embeddings` in Ollama embedding response".to_owned())
}

fn parse_vector(value: &Value) -> Result<Vec<f32>, String> {
    let array = value
        .as_array()
        .ok_or_else(|| "embedding is not an array".to_owned())?;
    let mut vector = Vec::with_capacity(array.len());
    for item in array {
        let number = item
            .as_f64()
            .ok_or_else(|| "embedding contains a non-numeric value".to_owned())?;
        vector.push(number as f32);
    }
    Ok(vector)
}

fn extract_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = value.pointer("/error/message").and_then(Value::as_str) {
            return message.to_owned();
        }
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return message.to_owned();
        }
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            return message.to_owned();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty error response".to_owned()
    } else {
        trimmed.chars().take(300).collect()
    }
}
