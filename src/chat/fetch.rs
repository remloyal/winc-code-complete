//! Minimal web fetch helper for the Agent `fetch_url` tool: HTTP(S) only, bounded size and
//! timeout, with simple HTML-to-text conversion.

use std::time::Duration;

const MAX_FETCH_BYTES: usize = 512 * 1024;
const MAX_OUTPUT_CHARS: usize = 20_000;
const TIMEOUT_SECS: u64 = 20;

pub fn validate_url(raw: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|e| format!("invalid URL: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "unsupported URL scheme: {other} (use http or https)"
            ))
        }
    }
    let host = url.host_str().ok_or_else(|| "URL has no host".to_owned())?;
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "169.254.169.254"
        || host_lower == "metadata.google.internal"
        || host_lower == "metadata"
    {
        return Err("blocked host (cloud metadata endpoint)".to_owned());
    }
    Ok(url)
}

pub async fn fetch_url(raw: &str) -> Result<String, String> {
    let url = validate_url(raw)?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(concat!("winc-complete/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(url)
        .header(
            reqwest::header::ACCEPT,
            "text/html, text/plain, application/json;q=0.9, */*;q=0.5",
        )
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "request timed out after 20s".to_owned()
            } else if e.is_connect() {
                format!("connection failed: {e}")
            } else {
                e.to_string()
            }
        })?;
    let status = response.status();
    let final_url = response.url().to_string();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Some(len) = response.content_length() {
        if len as usize > MAX_FETCH_BYTES {
            return Err(format!(
                "response too large ({len} bytes, limit {MAX_FETCH_BYTES})"
            ));
        }
    }
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        if e.is_timeout() {
            "request timed out after 20s".to_owned()
        } else {
            e.to_string()
        }
    })? {
        let remaining = MAX_FETCH_BYTES.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes).to_string();
    if !status.is_success() {
        let snippet: String = text.trim().chars().take(300).collect();
        return Err(if snippet.is_empty() {
            format!("HTTP {}", status.as_u16())
        } else {
            format!("HTTP {}: {snippet}", status.as_u16())
        });
    }
    let trimmed_start = text.trim_start();
    let looks_html = content_type.contains("text/html")
        || content_type.contains("application/xhtml")
        || (content_type.is_empty()
            && (trimmed_start.starts_with("<!DOCTYPE html")
                || trimmed_start.starts_with("<!doctype html")
                || trimmed_start.starts_with("<html")
                || trimmed_start.starts_with("<HTML")));
    let body = if looks_html {
        let (title, converted) = html_to_text(&text);
        match title {
            Some(title) if !title.is_empty() => format!("Title: {title}\n\n{converted}"),
            _ => converted,
        }
    } else {
        text
    };
    let body = clip_chars(body.trim(), MAX_OUTPUT_CHARS);
    Ok(format!(
        "URL: {final_url}\nStatus: {}\nContent-Type: {}\n\n{body}",
        status.as_u16(),
        if content_type.is_empty() {
            "unknown"
        } else {
            content_type.as_str()
        }
    ))
}

/// Converts HTML into readable text; returns `(title, text)`.
pub fn html_to_text(html: &str) -> (Option<String>, String) {
    let title = extract_title(html);
    let mut text = strip_block(html, "script");
    text = strip_block(&text, "style");
    text = strip_block(&text, "noscript");
    text = strip_block(&text, "svg");
    let mut without_tags = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => {
                in_tag = true;
                without_tags.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => without_tags.push(ch),
            _ => {}
        }
    }
    let decoded = decode_entities(&without_tags);
    let mut result = String::new();
    for line in decoded.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&collapsed);
    }
    (title, result)
}

fn strip_block(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&open) {
        let start = pos + rel;
        out.push_str(&input[pos..start]);
        let Some(rel_end) = lower[start..].find(&close) else {
            return out;
        };
        let after_close = start + rel_end + close.len();
        if let Some(gt) = lower[after_close..].find('>') {
            pos = after_close + gt + 1;
        } else {
            return out;
        }
    }
    out.push_str(&input[pos..]);
    out
}

fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = lower[start..].find('>')? + start + 1;
    let close = lower[open_end..].find("</title>")? + open_end;
    let raw = &html[open_end..close];
    let decoded = decode_entities(raw);
    let title = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

fn decode_entities(text: &str) -> String {
    let out = text
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");
    let mut result = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(idx) = rest.find("&#") {
        result.push_str(&rest[..idx]);
        let after = &rest[idx + 2..];
        if let Some(end) = after.find(';') {
            let num = &after[..end];
            let parsed = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else {
                num.parse::<u32>().ok().and_then(char::from_u32)
            };
            if let Some(ch) = parsed {
                result.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        result.push_str("&#");
        rest = after;
    }
    result.push_str(rest);
    result
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_schemes_and_blocks_metadata_hosts() {
        assert!(validate_url("https://example.com/docs").is_ok());
        assert!(validate_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_url("ftp://example.com/file").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("not a url").is_err());
        assert!(validate_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_url("http://metadata.google.internal/").is_err());
    }

    #[test]
    fn converts_html_to_readable_text() {
        let html = "<!doctype html><html><head><title>Doc &amp; Guide</title>\
            <style>body{color:red}</style></head><body>\
            <h1>Hello</h1><script>alert('bad')</script>\
            <p>World &amp; friends &lt;3</p><noscript>hidden</noscript></body></html>";
        let (title, text) = html_to_text(html);
        assert_eq!(title.as_deref(), Some("Doc & Guide"));
        assert!(text.contains("Hello"), "{text}");
        assert!(text.contains("World & friends <3"), "{text}");
        assert!(!text.contains("alert"), "{text}");
        assert!(!text.contains("color:red"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
        assert!(!text.contains("<h1>"), "{text}");
        assert!(!text.contains("<p>"), "{text}");
    }

    #[tokio::test]
    async fn fetches_local_html_and_reports_http_errors() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 2048];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = if request.starts_with("GET /docs ") {
                    (
                        "200 OK",
                        "<html><head><title>Local Doc</title></head><body><h1>Hello</h1><script>x()</script><p>World &amp; friends</p></body></html>",
                    )
                } else {
                    ("404 Not Found", "missing page")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        let ok = fetch_url(&format!("http://{addr}/docs")).await.unwrap();
        assert!(ok.contains("Status: 200"), "{ok}");
        assert!(ok.contains("Title: Local Doc"), "{ok}");
        assert!(ok.contains("Hello"), "{ok}");
        assert!(ok.contains("World & friends"), "{ok}");
        assert!(!ok.contains("x()"), "{ok}");

        let err = fetch_url(&format!("http://{addr}/missing"))
            .await
            .unwrap_err();
        assert!(err.contains("HTTP 404"), "{err}");
        assert!(err.contains("missing page"), "{err}");
        server.abort();
    }
}
