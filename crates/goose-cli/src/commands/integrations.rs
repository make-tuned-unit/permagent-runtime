use anyhow::{Context, Result};
use comfy_table::{presets, ContentArrangement, Table};
use dialoguer::Password;
use std::path::PathBuf;

fn secrets_dir() -> PathBuf {
    permagent::config::paths::Paths::data_dir().join("secrets")
}

fn config_path() -> PathBuf {
    permagent::config::paths::Paths::in_config_dir("config.yaml")
}

fn ensure_secrets_dir() -> Result<()> {
    let dir = secrets_dir();
    // Created 0700 from the start and re-enforced on every call, so a
    // pre-existing loose directory gets tightened rather than trusted.
    permagent::config::secure_fs::ensure_private_dir(&dir)
        .context("Failed to create ~/.permagent/secrets/")?;
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, "*.json\n*.yaml\n")
            .context("Failed to write secrets .gitignore")?;
    }
    Ok(())
}

const SLACK_VALIDATION_NOTICE: &str = "Slack auth.test validates the token. Permagent stores it on this device. Message delivery is untested.";

fn slack_token_record(token: &str, team: &str, user: &str) -> serde_json::Value {
    serde_json::json!({
        "access_token": token,
        "team": team,
        "user": user,
    })
}

fn integration_status_label(provider: &str, enabled: bool, token_exists: bool) -> &'static str {
    if provider == "gmail" {
        return if token_exists {
            "legacy credential stored"
        } else {
            "disconnected"
        };
    }
    if provider == "slack" {
        return match (enabled, token_exists) {
            (true, true) => "token stored; delivery untested",
            (true, false) => "no token",
            (false, _) => "disconnected",
        };
    }
    match (enabled, token_exists) {
        (true, true) => "connected",
        (true, false) => "no token",
        (false, _) => "disconnected",
    }
}

/// Read the config.yaml integrations section
fn read_config_integrations() -> Result<serde_yaml::Value> {
    let path = config_path();
    if !path.exists() {
        return Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()));
    }
    let content = std::fs::read_to_string(&path).context("Failed to read config.yaml")?;
    let doc: serde_yaml::Value =
        serde_yaml::from_str(&content).context("Failed to parse config.yaml")?;
    Ok(doc
        .get("integrations")
        .cloned()
        .unwrap_or(serde_yaml::Value::Mapping(serde_yaml::Mapping::new())))
}

/// Remove the locally stored credential for an integration.
fn remove_integration_tokens(provider: &str) -> Result<bool> {
    if provider == "gmail" {
        // Keyring-first (also removes any legacy plaintext file).
        let existed = permagent::config::gmail_oauth::legacy_token_path().is_file()
            || permagent::config::gmail_oauth::token_present();
        permagent::config::gmail_oauth::delete_token()
            .context("Failed to remove Gmail token from secret storage")?;
        return Ok(existed);
    }

    let token_file = secrets_dir().join(format!("{}_token.json", provider));
    let existed = token_file.exists();
    if existed {
        std::fs::remove_file(&token_file)
            .with_context(|| format!("Failed to remove {}", token_file.display()))?;
    }
    Ok(existed)
}

// ---- Handlers ----

pub async fn handle_integrations_list() -> Result<()> {
    let integrations = read_config_integrations()?;

    let mapping = match integrations.as_mapping() {
        Some(m) if !m.is_empty() => m,
        _ => {
            println!("No integrations configured.");
            println!();
            println!("Connect one with:");
            println!("  permagent integrations connect slack");
            println!("Existing Gmail access can be removed with:");
            println!("  permagent integrations disconnect gmail");
            return Ok(());
        }
    };

    let mut table = Table::new();
    table
        .load_preset(presets::UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec!["Provider", "Status", "Type", "Token"]);

    for (key, value) in mapping.iter() {
        let provider = key.as_str().unwrap_or("?");
        let entry = value.as_mapping();

        let enabled = entry
            .and_then(|e| e.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let integration_type = entry
            .and_then(|e| e.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("stdio");

        let token_path = entry
            .and_then(|e| e.get("token_path"))
            .and_then(|v| v.as_str())
            .map(PathBuf::from);

        let token_exists = if provider == "gmail" {
            // Keyring-first (legacy file checked/migrated as a fallback).
            permagent::config::gmail_oauth::token_present()
        } else {
            token_path.as_ref().map(|p| p.exists()).unwrap_or(false)
        };

        let status = integration_status_label(provider, enabled, token_exists);

        table.add_row(vec![
            provider.to_string(),
            status.to_string(),
            integration_type.to_string(),
            if token_exists { "present" } else { "missing" }.to_string(),
        ]);
    }

    println!("{}", table);
    Ok(())
}

pub async fn handle_integrations_connect(provider: &str) -> Result<()> {
    match provider {
        "slack" => connect_slack().await,
        "gmail" => anyhow::bail!(
            "To read mail, open Gmail in the Command Center browser. Use `permagent integrations disconnect gmail` to remove a previously stored credential from this device."
        ),
        _ => {
            anyhow::bail!(
                "Unknown provider: '{}'. Supported providers for connect: slack",
                provider
            );
        }
    }
}

pub async fn handle_integrations_disconnect(provider: &str) -> Result<()> {
    match provider {
        "gmail" | "slack" => {}
        _ => {
            anyhow::bail!(
                "Unknown provider: '{}'. Supported providers for disconnect: gmail, slack",
                provider
            );
        }
    }

    permagent::config::Config::global().set_integration_credential(provider, None)?;
    let removed = remove_integration_tokens(provider)?;

    if removed {
        println!(
            "Disconnected {} — tokens removed and integration disabled.",
            provider
        );
    } else {
        println!(
            "Disconnected {} — integration disabled (no tokens were stored).",
            provider
        );
    }
    Ok(())
}

// ---- Slack Connect ----

async fn connect_slack() -> Result<()> {
    ensure_secrets_dir()?;

    println!("Slack token validation...");
    println!();
    println!("{SLACK_VALIDATION_NOTICE}");
    println!("You need a Slack Bot User OAuth Token (xoxb-...).");
    println!("Create a Slack app at: https://api.slack.com/apps");
    println!();

    let token = Password::new()
        .with_prompt("Slack Bot Token")
        .interact()
        .context("Failed to read Slack bot token")?
        .trim()
        .to_string();
    if token.is_empty() {
        anyhow::bail!("Slack token is required");
    }

    // Verify token with auth.test
    println!("Verifying token...");
    let client = reqwest::Client::new();
    let resp = client
        .post("https://slack.com/api/auth.test")
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .send()
        .await
        .context("Failed to call Slack auth.test")?;

    let body: serde_json::Value = resp
        .json()
        .await
        .context("Failed to parse Slack auth.test response")?;

    if body.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let error = body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");
        anyhow::bail!("Slack token verification failed: {}", error);
    }

    let team = body
        .get("team")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let user = body
        .get("user")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    // Save token — atomic write, 0600 from the first byte.
    let token_path = secrets_dir().join("slack_token.json");
    let token_json = slack_token_record(&token, team, user);
    permagent::config::secure_fs::write_private_file(
        &token_path,
        serde_json::to_string_pretty(&token_json)?.as_bytes(),
    )
    .context("Failed to write slack_token.json")?;

    // Update config.yaml
    permagent::config::Config::global().set_integration_credential("slack", Some(&token_path))?;

    println!("Slack token validated and stored on this device. Message delivery is untested.");
    println!("  Team: {}", team);
    println!("  User: {}", user);
    println!("Token stored at: {}", token_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        handle_integrations_connect, integration_status_label, slack_token_record,
        SLACK_VALIDATION_NOTICE,
    };

    #[test]
    fn slack_cli_copy_and_metadata_do_not_claim_delivery_or_unrequested_scopes() {
        assert!(SLACK_VALIDATION_NOTICE.contains("auth.test"));
        assert!(SLACK_VALIDATION_NOTICE.contains("Message delivery is untested"));

        let stored = slack_token_record("xoxb-fixture-secret", "Fixture Team", "fixture-user");
        assert_eq!(stored["access_token"], "xoxb-fixture-secret");
        assert_eq!(stored["team"], "Fixture Team");
        assert_eq!(stored["user"], "fixture-user");
        assert!(stored.get("scopes").is_none());

        assert_eq!(
            integration_status_label("slack", true, true),
            "token stored; delivery untested"
        );
        assert_eq!(
            integration_status_label("gmail", true, true),
            "legacy credential stored"
        );
    }

    #[tokio::test]
    async fn gmail_setup_is_refused_without_touching_legacy_credentials() {
        let error = handle_integrations_connect("gmail")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("Command Center browser"));
        assert!(error.contains("disconnect gmail"));
    }
}
