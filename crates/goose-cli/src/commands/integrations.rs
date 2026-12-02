use anyhow::{Context, Result};
use comfy_table::{presets, ContentArrangement, Table};
use dialoguer::Password;
use std::path::PathBuf;

fn secrets_dir() -> PathBuf {
    permagent::config::paths::Paths::data_dir().join("secrets")
}

fn config_path() -> PathBuf {
    dirs::home_dir()
        .expect("home dir required")
        .join(".permagent")
        .join("config.yaml")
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

const SLACK_VALIDATION_NOTICE: &str = "This checks the token with Slack auth.test and stores it locally. No message is sent, so successful validation does not prove delivery.";

fn slack_token_record(token: &str, team: &str, user: &str) -> serde_json::Value {
    serde_json::json!({
        "access_token": token,
        "team": team,
        "user": user,
    })
}

fn integration_status_label(provider: &str, enabled: bool, token_exists: bool) -> &'static str {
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

/// Update or insert an integration entry in config.yaml
fn upsert_config_integration(provider: &str, enabled: bool) -> Result<()> {
    let path = config_path();
    let mut doc: serde_yaml::Value = if path.exists() {
        let content = std::fs::read_to_string(&path).context("Failed to read config.yaml")?;
        serde_yaml::from_str(&content)
            .unwrap_or(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
    } else {
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
    };

    let root = doc
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("config.yaml root is not a mapping"))?;

    let integrations_key = serde_yaml::Value::String("integrations".into());
    if !root.contains_key(&integrations_key) {
        root.insert(
            integrations_key.clone(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
    }

    let integrations = root
        .get_mut(&integrations_key)
        .unwrap()
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("integrations section is not a mapping"))?;

    let provider_key = serde_yaml::Value::String(provider.into());

    let token_path = secrets_dir()
        .join(format!("{}_token.json", provider))
        .display()
        .to_string();

    let mut entry = serde_yaml::Mapping::new();
    entry.insert(
        serde_yaml::Value::String("type".into()),
        serde_yaml::Value::String("stdio".into()),
    );
    entry.insert(
        serde_yaml::Value::String("cmd".into()),
        serde_yaml::Value::String(format!("permagent-{}-mcp", provider)),
    );
    entry.insert(
        serde_yaml::Value::String("enabled".into()),
        serde_yaml::Value::Bool(enabled),
    );
    entry.insert(
        serde_yaml::Value::String("token_path".into()),
        serde_yaml::Value::String(token_path),
    );

    integrations.insert(provider_key, serde_yaml::Value::Mapping(entry));

    let yaml = serde_yaml::to_string(&doc).context("Failed to serialize config.yaml")?;
    std::fs::write(&path, yaml).context("Failed to write config.yaml")?;
    Ok(())
}

/// Remove an integration's tokens and mark it disabled in config.yaml
fn remove_integration_tokens(provider: &str) -> Result<bool> {
    if provider == "gmail" {
        // Keyring-first (also removes any legacy plaintext file).
        let existed = permagent::config::gmail_oauth::load_token().is_some();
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
            "Native Gmail setup is not available. To read mail, open Gmail in the Command Center browser; this does not enable unattended mailbox access. Existing Gmail credentials are left untouched; use `permagent integrations disconnect gmail` to revoke and remove them."
        ),
        _ => {
            anyhow::bail!(
                "Unknown provider: '{}'. Supported providers for connect: slack",
                provider
            );
        }
    }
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
        assert!(SLACK_VALIDATION_NOTICE.contains("does not send messages"));
        assert!(SLACK_VALIDATION_NOTICE.contains("does not prove delivery"));

        let stored = slack_token_record("xoxb-fixture-secret", "Fixture Team", "fixture-user");
        assert_eq!(stored["access_token"], "xoxb-fixture-secret");
        assert_eq!(stored["team"], "Fixture Team");
        assert_eq!(stored["user"], "fixture-user");
        assert!(stored.get("scopes").is_none());

        assert_eq!(
            integration_status_label("slack", true, true),
            "token stored; delivery untested"
        );
        assert_eq!(integration_status_label("gmail", true, true), "connected");
    }

    #[tokio::test]
    async fn gmail_setup_is_refused_without_touching_legacy_credentials() {
        let error = handle_integrations_connect("gmail")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("Native Gmail setup is not available"));
        assert!(error.contains("Command Center browser"));
        assert!(error.contains("disconnect gmail"));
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

    let removed = remove_integration_tokens(provider)?;
    upsert_config_integration(provider, false)?;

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
    upsert_config_integration("slack", true)?;

    println!("Slack token validated and stored. No message was sent, so delivery was not tested.");
    println!("  Team: {}", team);
    println!("  User: {}", user);
    println!("Token stored at: {}", token_path.display());
    Ok(())
}
