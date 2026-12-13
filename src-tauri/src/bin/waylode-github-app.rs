//! Headless GitHub App webhook service binary (`waylode-github-app`).
//!
//! Runs the real-time PR collision webhook server backed by installation-
//! isolated shallow bare mirrors, GitHub Check Runs publishing, and optional
//! zero-knowledge relay presence matching.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use url::Url;
use waylode_lib::github::check_runs::GitHubCheckRunsClient;
use waylode_lib::github::presence_join::{
    HttpRelayPresenceProvider, RelayPresenceProvider, RepoSpaceBinding,
};
use waylode_lib::github::webhook_service::{
    BareMirrorManager, StaticTokenProvider, WebhookService, WebhookServiceConfig,
};
use zeroize::Zeroizing;

fn decode_hex_key(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn main() {
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    // The switch above opens `main` before the runtime below starts a thread
    // or anything spawns, so every child this process starts spends the
    // per-user spawn budget.
    if let Err(error) = run() {
        eprintln!("Error: {error:?}");
        std::process::exit(1);
    }
}

#[tokio::main]
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // A webhook service runs unattended: without a durable log and a panic
    // hook, a crash leaves nothing behind to diagnose.
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    let bind_addr =
        std::env::var("WAYLODE_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".to_string());
    let webhook_secret = std::env::var("WAYLODE_WEBHOOK_SECRET")
        .map_err(|_| "WAYLODE_WEBHOOK_SECRET environment variable is required")?;
    let github_token = std::env::var("WAYLODE_GITHUB_TOKEN")
        .map_err(|_| "WAYLODE_GITHUB_TOKEN environment variable is required")?;
    let api_base = std::env::var("WAYLODE_GITHUB_API_BASE")
        .unwrap_or_else(|_| "https://api.github.com".to_string());
    let mirrors_dir = std::env::var("WAYLODE_MIRRORS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("waylode-github-app-mirrors"));
    let job_timeout_s = std::env::var("WAYLODE_JOB_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(60);

    let publisher = Arc::new(
        GitHubCheckRunsClient::new(Url::parse(&api_base)?, false).map_err(|e| e.into_message())?,
    );
    let tokens = Arc::new(StaticTokenProvider::new(github_token));
    let mirrors = Arc::new(BareMirrorManager::new(mirrors_dir));

    let relay: Option<Arc<dyn RelayPresenceProvider>> = match std::env::var("WAYLODE_RELAY_URL") {
        Ok(raw) if !raw.trim().is_empty() => {
            let token = std::env::var("WAYLODE_RELAY_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
                .map(Zeroizing::new);
            let provider = HttpRelayPresenceProvider::new(Url::parse(raw.trim())?, token, false)
                .map_err(|e| e.into_message())?;
            Some(Arc::new(provider) as Arc<dyn RelayPresenceProvider>)
        }
        _ => None,
    };

    let mut config = WebhookServiceConfig::new(webhook_secret);
    config.job_timeout = Duration::from_secs(job_timeout_s.max(5));

    let service = Arc::new(WebhookService::new(
        config, mirrors, publisher, tokens, relay,
    ));

    if let (Ok(repo), Ok(space_id), Ok(key_hex)) = (
        std::env::var("WAYLODE_SPACE_REPO"),
        std::env::var("WAYLODE_SPACE_ID"),
        std::env::var("WAYLODE_SPACE_KEY_HEX"),
    ) {
        if let Some(key) = decode_hex_key(&key_hex) {
            service.bind_repo_space(
                &repo,
                RepoSpaceBinding {
                    space_id,
                    space_key: Zeroizing::new(key),
                },
            );
        }
    }

    let listener = TcpListener::bind(&bind_addr).await?;
    eprintln!("waylode-github-app listening on http://{bind_addr}");

    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = tx.send(true);
    });

    service
        .serve(listener, rx)
        .await
        .map_err(|e| e.into_message())?;
    Ok(())
}
