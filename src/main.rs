mod acp;
mod autocomplete;
mod chat;
mod config;
mod host;
mod i18n;
mod logging;
mod mcp;
mod mcp_oauth;
mod privacy;
mod rpc;
mod workspace_mcp;

use serde_json::Value;
use tokio::io::BufReader;
use tokio::sync::mpsc;

use autocomplete::generate::FimClient;
use autocomplete::WorkerEvent;
use host::Engine;
use rpc::{read_message, write_message, RpcSender};

#[tokio::main]
async fn main() {
    if std::env::args().any(|arg| arg == "--acp-mock") {
        if std::env::args().any(|arg| arg == "--terminal-login") {
            let marker = std::env::var_os("WINC_ACP_MOCK_AUTH_FILE")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    std::env::temp_dir().join("winc-complete-acp-mock-auth")
                });
            if let Some(parent) = marker.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&marker, "ok");
            println!("Mock ACP terminal sign-in complete.");
            return;
        }
        acp::run_mock_agent();
        return;
    }
    if std::env::args().any(|arg| arg == "--mcp-mock") {
        mcp::run_mock_server();
        return;
    }
    if std::env::args().any(|arg| arg == "--mcp-proxy") {
        mcp::run_mcp_proxy();
        return;
    }
    if std::env::args().any(|arg| arg == "--mcp-workspace") {
        workspace_mcp::run_from_args(std::env::args().skip(1));
        return;
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        crate::log_error!("panic: {info}");
        default_hook(info);
    }));
    crate::log_debug!(
        "winc-complete {} starting (log file: {})",
        env!("CARGO_PKG_VERSION"),
        logging::log_file_path().display()
    );

    let fim = match FimClient::new() {
        Ok(client) => client,
        Err(error) => {
            crate::log_error!("failed to initialize HTTP client: {error}");
            std::process::exit(1);
        }
    };

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            if write_message(&mut stdout, &msg).await.is_err() {
                break;
            }
        }
    });

    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<Value>();
    let _reader_task = tokio::spawn(async move {
        let mut stdin = BufReader::new(tokio::io::stdin());
        while let Ok(Some(msg)) = read_message(&mut stdin).await {
            if in_tx.send(msg).is_err() {
                break;
            }
        }
    });

    let (worker_tx, mut worker_rx) = mpsc::unbounded_channel::<WorkerEvent>();
    let mut engine = Engine::new(RpcSender::new(out_tx), fim, worker_tx);

    loop {
        let sleep_until = engine.next_wake_deadline();

        tokio::select! {
            maybe_msg = in_rx.recv() => {
                match maybe_msg {
                    Some(msg) => {
                        engine.handle_message(msg);
                        if engine.should_exit() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            maybe_worker = worker_rx.recv() => {
                if let Some(event) = maybe_worker {
                    engine.handle_worker_event(event);
                }
            }
            _ = async {
                match sleep_until {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                engine.on_timer_tick();
            }
        }
    }

    engine.cancel_in_flight();
    drop(engine);
    let _ = writer_task.await;

    // `tokio::io::stdin()` uses a blocking pool thread that won't unwind until EOF;
    // exit explicitly once all outbound frames have been flushed.
    std::process::exit(0);
}
