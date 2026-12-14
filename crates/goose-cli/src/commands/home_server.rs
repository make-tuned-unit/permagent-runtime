use anyhow::{Context, Result};
use clap::Subcommand;
use permagent::config::home_server::{
    checked_endpoint, valid_scoped_token, Enrollment, MediaGateway,
};
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum HomeServerCommand {
    /// Add a general-purpose MCP tool service from your home server to the agent
    AddTools,
    /// Verify and save a home media API v1 connection. Prompts for its bearer token.
    Connect {
        /// HTTPS API base URL, including the gateway's version path
        url: String,
        /// PEM certificate for a household certificate authority
        #[arg(long)]
        ca_file: Option<PathBuf>,
        /// Directory provisioned by a local milestone relay, containing native-events-token
        #[arg(long)]
        events_vault: Option<PathBuf>,
    },
    /// Print a private iPhone pairing code for a library readiness marker
    LibraryCode {
        /// Full HTTPS URL of the readiness marker
        url: String,
        /// SHA-256 fingerprint of the marker server's leaf certificate
        #[arg(long)]
        fingerprint: String,
    },
    /// Verify the enrolled gateway and list supported media operations
    Status,
    /// Remove the private media credential and disable home media connections
    Disconnect,
}

async fn verify(gateway: &MediaGateway) -> Result<()> {
    if gateway.events_vault.is_some() {
        gateway.enrolled_relay_token()?;
    }
    let client = gateway.connect()?;
    let tools = client.schemas().await?;
    let names: Vec<_> = tools
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    println!("{} advertises {}", client.endpoint(), names.join(", "));
    Ok(())
}

pub async fn handle(command: HomeServerCommand) -> Result<()> {
    match command {
        HomeServerCommand::LibraryCode { url, fingerprint } => {
            let url = checked_endpoint(&url)?;
            let fingerprint = fingerprint.replace(':', "").to_ascii_lowercase();
            anyhow::ensure!(fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected a SHA-256 leaf certificate fingerprint");
            let token = dialoguer::Password::new().with_prompt("Library marker read token").interact()?;
            anyhow::ensure!(valid_scoped_token(&token), "invalid library marker token");
            println!("{}", serde_json::json!({"type":"permagent-library-v1", "url":url.as_str(),
                "certificateSHA256":fingerprint, "token":token}));
        }
        HomeServerCommand::AddTools => super::configure::configure_streamable_http_extension()?,
        HomeServerCommand::Connect { url, ca_file, events_vault } => {
            let ca = ca_file.map(std::fs::read_to_string).transpose().context("read home CA certificate")?;
            let token = dialoguer::Password::new().with_prompt("Home server bearer token").interact()?;
            let mut gateway = MediaGateway::new(url, token, ca);
            if let Some(dir) = events_vault {
                let dir = dir.canonicalize().context("locate the local milestone relay directory")?;
                gateway.events_vault = Some(dir);
            }
            verify(&gateway).await?;
            Enrollment::PrivateMedia(gateway).save()?;
            println!("Connected. Open Private media in a new conversation on your paired device.");
        }
        HomeServerCommand::Status => match Enrollment::load()? {
            Some(Enrollment::PrivateMedia(gateway)) => verify(&gateway).await?,
            Some(Enrollment::Disabled) => println!("Home server disconnected."),
            None => println!("No home server profile. Existing locally provisioned adapters use the hub's environment settings."),
        },
        HomeServerCommand::Disconnect => {
            Enrollment::Disabled.save()?;
            println!("Home server disconnected.");
        }
    }
    Ok(())
}
