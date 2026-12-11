//! `permagent models refresh` — run one model-discovery pass on the daemon now.
//!
//! The daemon owns discovery (`goose-server/src/model_discovery.rs`): it
//! refreshes the price table when it is a week old, then lists every configured
//! provider's models and stores them. The CLI is only the trigger: it calls
//! `POST /config/models/refresh` on the local daemon with the daemon token (the
//! same bridge `permagent doctor` uses) and prints the per-provider summary.
//! If the daemon is not running there is nothing to refresh: the model lists
//! live in its inventory.

use anyhow::{Context, Result};
use std::time::Duration;

#[derive(clap::Subcommand, Debug)]
pub enum ModelsCommand {
    /// Discover new models from every configured provider now (also refreshes prices if stale)
    Refresh {
        /// Print the daemon's JSON response unchanged
        #[arg(long)]
        json: bool,
    },
}

pub async fn handle_models_command(command: ModelsCommand) -> Result<()> {
    match command {
        ModelsCommand::Refresh { json } => refresh_cmd(json).await,
    }
}

async fn refresh_cmd(json: bool) -> Result<()> {
    let port = crate::commands::daemon::read_daemon_port();
    let token = crate::commands::daemon::load_daemon_token()?;
    let url = format!("http://127.0.0.1:{port}/config/models/refresh");

    // Providers are listed one after another (20 s each at most), so the call
    // can legitimately take minutes on a machine with many keys.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .context("could not build the HTTP client")?;
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .with_context(|| {
            format!("could not reach the daemon at {url}; is it running? (`permagent restart`)")
        })?;

    let status = response.status();
    let body: serde_json::Value = response
        .json()
        .await
        .context("the daemon's answer was not JSON")?;
    if !status.is_success() {
        let message = body
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("no message");
        anyhow::bail!("model refresh failed ({status}): {message}");
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(());
    }
    print_summary(&body);
    Ok(())
}

fn print_summary(body: &serde_json::Value) {
    let pricing = body.get("pricing").and_then(|p| p.as_str()).unwrap_or("?");
    match body.get("pricingError").and_then(|e| e.as_str()) {
        Some(error) => println!("prices: {pricing} ({error})"),
        None => println!("prices: {pricing}"),
    }
    let providers = body
        .get("providers")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    for provider in &providers {
        let name = provider
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let status = provider
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        if status == "skipped" {
            continue;
        }
        let count = |key: &str| provider.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        let unpriced = provider
            .get("unpriced")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        let mut line = format!(
            "{name}: {status} discovered={} new={} unpriced={unpriced}",
            count("discovered"),
            count("new"),
        );
        if let Some(reason) = provider.get("reason").and_then(|v| v.as_str()) {
            line.push_str(&format!(" ({reason})"));
        }
        println!("{line}");
    }
    let skipped = providers
        .iter()
        .filter(|p| p.get("status").and_then(|v| v.as_str()) == Some("skipped"))
        .count();
    if skipped > 0 {
        println!("{skipped} provider(s) skipped (not configured, opted out, or egress refused); use --json for reasons");
    }
}
