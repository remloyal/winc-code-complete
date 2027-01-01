use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use futures_util::StreamExt;

use super::{CancelCallback, PrepareError, Progress, ProgressCallback};

pub trait HttpTransport: Send + Sync {
    fn download_to<'a>(
        &'a self,
        url: &'a str,
        destination: &'a Path,
        max_bytes: u64,
        progress: &'a ProgressCallback,
        cancelled: &'a CancelCallback,
    ) -> Pin<Box<dyn Future<Output = Result<u64, String>> + Send + 'a>>;
}

#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(30 * 60))
            .user_agent(concat!("winc-complete/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self { client }
    }
}

impl HttpTransport for ReqwestTransport {
    fn download_to<'a>(
        &'a self,
        url: &'a str,
        destination: &'a Path,
        max_bytes: u64,
        progress: &'a ProgressCallback,
        cancelled: &'a CancelCallback,
    ) -> Pin<Box<dyn Future<Output = Result<u64, String>> + Send + 'a>> {
        Box::pin(async move {
            if cancelled() {
                return Err(PrepareError::Cancelled.to_string());
            }
            let url = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
            if url.scheme() != "https" {
                return Err("only HTTPS downloads are supported".to_owned());
            }
            let response = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!("download returned HTTP {}", response.status()));
            }
            if let Some(length) = response.content_length() {
                if length > max_bytes {
                    return Err(format!("download exceeds the {max_bytes} byte limit"));
                }
            }
            let total = response.content_length();
            let mut stream = response.bytes_stream();
            let mut file = std::fs::File::create(destination).map_err(|error| error.to_string())?;
            let mut downloaded = 0u64;
            while let Some(chunk) = stream.next().await {
                if cancelled() {
                    drop(file);
                    let _ = std::fs::remove_file(destination);
                    return Err(PrepareError::Cancelled.to_string());
                }
                let chunk = chunk.map_err(|error| error.to_string())?;
                downloaded += chunk.len() as u64;
                if downloaded > max_bytes {
                    drop(file);
                    let _ = std::fs::remove_file(destination);
                    return Err(format!("download exceeds the {max_bytes} byte limit"));
                }
                file.write_all(&chunk).map_err(|error| error.to_string())?;
                progress(Progress::download(downloaded, total));
            }
            file.flush().map_err(|error| error.to_string())?;
            Ok(downloaded)
        })
    }
}
