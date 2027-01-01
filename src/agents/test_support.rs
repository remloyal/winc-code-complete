use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{CancelCallback, HttpTransport, PrepareError, ProgressCallback};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "winc-agents-test-{label}-{}-{nanos}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create test directory");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) struct MockTransport {
    response: Mutex<Result<Vec<u8>, String>>,
    calls: AtomicUsize,
}

impl MockTransport {
    pub(crate) fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            response: Mutex::new(Ok(bytes.into())),
            calls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn error(message: impl Into<String>) -> Self {
        Self {
            response: Mutex::new(Err(message.into())),
            calls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set_bytes(&self, bytes: impl Into<Vec<u8>>) {
        *self.response.lock().unwrap() = Ok(bytes.into());
    }

    pub(crate) fn set_error(&self, message: impl Into<String>) {
        *self.response.lock().unwrap() = Err(message.into());
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl HttpTransport for MockTransport {
    fn download_to<'a>(
        &'a self,
        _url: &'a str,
        destination: &'a Path,
        max_bytes: u64,
        _progress: &'a ProgressCallback,
        cancelled: &'a CancelCallback,
    ) -> Pin<Box<dyn Future<Output = Result<u64, String>> + Send + 'a>> {
        Box::pin(async move {
            if cancelled() {
                return Err(PrepareError::Cancelled.to_string());
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            let response = self.response.lock().unwrap().clone()?;
            if response.len() as u64 > max_bytes {
                return Err(format!("download exceeds the {max_bytes} byte limit"));
            }
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::write(destination, &response).map_err(|error| error.to_string())?;
            Ok(response.len() as u64)
        })
    }
}
