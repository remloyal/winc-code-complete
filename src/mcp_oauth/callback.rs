use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::percent_decode;

pub(super) const CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);

pub(super) struct CallbackListener {
    listener: TcpListener,
    port: u16,
}

impl CallbackListener {
    pub(super) fn bind(port: Option<u16>) -> Result<Self, String> {
        let listener =
            TcpListener::bind(("127.0.0.1", port.unwrap_or(0))).map_err(|error| match port {
                Some(port) => format!("failed to bind OAuth callback port {port}: {error}"),
                None => format!("failed to bind OAuth callback listener: {error}"),
            })?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("OAuth callback listener address: {error}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("OAuth callback listener setup: {error}"))?;
        Ok(Self { listener, port })
    }

    pub(super) fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.port)
    }

    pub(super) fn start(self, expected_state: String) -> Result<CallbackWaiter, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        thread::Builder::new()
            .name("mcp-oauth-callback".to_owned())
            .spawn(move || {
                let result = run_callback_server(&self.listener, &expected_state, &thread_stop);
                let _ = tx.send(result);
            })
            .map_err(|error| format!("failed to start OAuth callback server: {error}"))?;
        Ok(CallbackWaiter { rx, stop })
    }
}

pub(super) struct CallbackWaiter {
    rx: tokio::sync::oneshot::Receiver<Result<String, String>>,
    stop: Arc<AtomicBool>,
}

impl CallbackWaiter {
    pub(super) async fn wait(mut self, timeout: Duration) -> Result<String, String> {
        match tokio::time::timeout(timeout, &mut self.rx).await {
            Ok(Ok(Ok(code))) => Ok(code),
            Ok(Ok(Err(error))) => Err(error),
            Ok(Err(_)) => Err("OAuth callback server stopped unexpectedly".to_owned()),
            Err(_) => Err(format!(
                "OAuth authorization timed out after {}s",
                timeout.as_secs()
            )),
        }
    }
}

impl Drop for CallbackWaiter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn run_callback_server(
    listener: &TcpListener,
    expected_state: &str,
    stop: &AtomicBool,
) -> Result<String, String> {
    let deadline = Instant::now() + CALLBACK_TIMEOUT + Duration::from_secs(5);
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("OAuth callback cancelled".to_owned());
        }
        if Instant::now() >= deadline {
            return Err("OAuth callback timed out".to_owned());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let Some(target) = read_callback_target(&mut stream) else {
                    let _ = write_callback_response(&mut stream, 400, "Bad Request", "Bad request");
                    continue;
                };
                let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
                if path != "/callback" {
                    let _ = write_callback_response(&mut stream, 404, "Not Found", "Not found");
                    continue;
                }
                let params = parse_query(query);
                if let Some(error) = params.get("error") {
                    let description = params
                        .get("error_description")
                        .map(String::as_str)
                        .unwrap_or("");
                    let message = if description.is_empty() {
                        format!("OAuth authorization error: {error}")
                    } else {
                        format!("OAuth authorization error: {error} ({description})")
                    };
                    let _ = write_callback_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &format!("Authorization failed: {message}"),
                    );
                    return Err(message);
                }
                let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
                    let _ = write_callback_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        "Authorization failed: missing code",
                    );
                    return Err("OAuth callback missing `code`".to_owned());
                };
                match params.get("state") {
                    Some(state) if state == expected_state => {}
                    _ => {
                        let _ = write_callback_response(
                            &mut stream,
                            400,
                            "Bad Request",
                            "Authorization failed: invalid state",
                        );
                        return Err("OAuth callback state mismatch".to_owned());
                    }
                }
                let _ = write_callback_response(
                    &mut stream,
                    200,
                    "OK",
                    "Authorization complete. You can close this window.",
                );
                return Ok(code.clone());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(format!("OAuth callback listener failed: {error}")),
        }
    }
}

fn read_callback_target(stream: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buffer.len() > 16 * 1024 {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
            Err(_) => return None,
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let first_line = text.lines().next()?.trim();
    let mut parts = first_line.split_whitespace();
    if !parts.next()?.eq_ignore_ascii_case("GET") {
        return None;
    }
    let target = parts.next()?;
    Some(target.to_owned())
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        params
            .entry(percent_decode(key))
            .or_insert_with(|| percent_decode(value));
    }
    params
}

fn write_callback_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    message: &str,
) -> std::io::Result<()> {
    let escaped = html_escape(message);
    let title = if status == 200 {
        "Authorization complete"
    } else {
        "Authorization failed"
    };
    let body = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title></head><body><p>{escaped}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

pub(super) fn open_browser(url: &str) -> Result<(), String> {
    if std::env::var("WINC_COMPLETE_MCP_OAUTH_NO_BROWSER")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", "", url]);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = {
        let mut command = Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("failed to launch browser for OAuth authorization: {error}"))
}

pub(super) fn write_auth_url_hook(url: &str) {
    if let Some(path) = std::env::var_os("WINC_COMPLETE_MCP_OAUTH_AUTH_URL_FILE") {
        if !path.is_empty() {
            let _ = fs::write(path, url);
        }
    }
}
