//! JSON-RPC 2.0 over stdio with `Content-Length` framing, plus the small set of
//! Winc code-plugin methods this plugin uses.

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// 1-based line and column (column counted in characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

impl Position {
    pub fn from_json(v: &Value) -> Option<Self> {
        let line = v.get("line")?.as_u64()? as usize;
        let column = v.get("column")?.as_u64()? as usize;
        if line == 0 || column == 0 {
            return None;
        }
        Some(Self { line, column })
    }

    pub fn to_json(self) -> Value {
        json!({ "line": self.line, "column": self.column })
    }
}

/// Reads a single Content-Length framed JSON-RPC message. Returns `Ok(None)` on EOF.
pub async fn read_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut header_line = String::new();
    let mut started = false;

    loop {
        header_line.clear();
        let n = reader.read_line(&mut header_line).await?;
        if n == 0 {
            if !started {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF while reading JSON-RPC headers",
            ));
        }
        let trimmed = header_line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if started {
                break;
            }
            continue;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            started = true;
            if name.trim().eq_ignore_ascii_case("content-length") {
                let parsed = value.trim().parse::<usize>().map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "invalid Content-Length header",
                    )
                })?;
                content_length = Some(parsed);
            }
        }
    }

    let length = content_length.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing Content-Length header",
        )
    })?;
    if length > MAX_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("message exceeds max limit ({length} bytes)"),
        ));
    }

    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    let value = serde_json::from_slice(&body)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some(value))
}

/// Writes a single Content-Length framed JSON-RPC message.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(message)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await
}

#[derive(Clone)]
pub struct RpcSender {
    tx: mpsc::UnboundedSender<Value>,
}

impl RpcSender {
    pub fn new(tx: mpsc::UnboundedSender<Value>) -> Self {
        Self { tx }
    }

    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    pub fn request(&self, id: u64, method: &str, params: Value) {
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
    }

    /// Replies to a host-initiated request (e.g. `winc/completion`).
    pub fn respond(&self, id: Value, result: Value) {
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
    }

    /// Replies with a JSON-RPC error to a host-initiated request (e.g. `winc/format`).
    pub fn respond_error(&self, id: Value, code: i64, message: &str) {
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }));
    }

    pub fn watch_selection(&self, enabled: bool) {
        self.notify("winc/watchSelection", json!({ "enabled": enabled }));
    }

    pub fn set_ghost_text(&self, document: u64, revision: u64, position: Position, text: &str) {
        self.notify(
            "winc/setGhostText",
            json!({
                "document": document,
                "revision": revision,
                "position": position.to_json(),
                "text": text,
            }),
        );
    }

    pub fn set_status(&self, id: &str, text: Option<&str>, tooltip: Option<&str>) {
        let mut params = json!({
            "id": id,
            "text": text,
            "align": "right",
        });
        if let Some(tip) = tooltip {
            params["tooltip"] = json!(tip);
        }
        self.notify("winc/setStatus", params);
    }

    pub fn get_secret(&self, id: u64, key: &str) {
        self.request(id, "winc/getSecret", json!({ "key": key }));
    }

    pub fn get_editor(&self, id: u64, with_text: bool) {
        self.request(id, "winc/getEditor", json!({ "text": with_text }));
    }

    pub fn lsp_servers(&self, id: u64, document: u64) {
        self.request(id, "winc/lspServers", json!({ "document": document }));
    }

    pub fn lsp_request(&self, id: u64, document: u64, revision: u64, method: &str, params: Value) {
        self.request(
            id,
            "winc/lspRequest",
            json!({
                "document": document,
                "revision": revision,
                "method": method,
                "params": params,
            }),
        );
    }

    pub fn watch_files(&self, id: u64, patterns: &[String]) {
        self.request(id, "winc/watchFiles", json!({ "patterns": patterns }));
    }

    pub fn show_notice(&self, message: &str) {
        self.notify("winc/notify", json!({ "message": message }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn roundtrips_framed_messages() {
        let mut buf = Vec::new();
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "winc/setGhostText",
            "params": {
                "document": 1,
                "revision": 2,
                "position": { "line": 1, "column": 5 },
                "text": "hello 世界"
            }
        });
        write_message(&mut buf, &msg).await.unwrap();

        let mut reader = BufReader::new(buf.as_slice());
        let decoded = read_message(&mut reader).await.unwrap().unwrap();
        assert_eq!(decoded, msg);
        assert!(read_message(&mut reader).await.unwrap().is_none());
    }
}
