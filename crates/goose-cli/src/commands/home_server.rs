use anyhow::{Context, Result};
use clap::Subcommand;
use permagent::config::home_server::{Enrollment, MediaGateway};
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
