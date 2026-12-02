use crate::state::AppState;
use axum::{
    http::StatusCode,
    routing::{delete, get},
    Json, Router,
};
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

fn secrets_dir() -> std::path::PathBuf {
    permagent::config::paths::Paths::data_dir().join("secrets")
}

fn config_path() -> std::path::PathBuf {
    permagent::config::paths::Paths::in_config_dir("config.yaml")
}

// ---- Response types ----

#[derive(Serialize, ToSchema)]
pub struct IntegrationStatus {
    pub provider: String,
    pub connected: bool,
    pub token_present: bool,
}

// ---- Routes ----

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/integrations/gmail", delete(gmail_disconnect))
        .route("/integrations", get(list_integrations))
        .with_state(state)
}

/// DELETE /integrations/gmail — revoke and remove tokens
async fn gmail_disconnect() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Keyring-first (migrates any legacy plaintext file on read).
    let stored = permagent::config::gmail_oauth::load_token();
    let existed = stored.is_some();

    if let Some(data) = stored {
        // Attempt to revoke the token with Google. Server-issued tokens use
        // the "token" field; CLI-issued ones historically used "access_token".
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&data) {
            let token = parsed["token"]
                .as_str()
                .or_else(|| parsed["access_token"].as_str());
            if let Some(token) = token {
                let client = reqwest::Client::new();
                let _ = client
                    .post("https://oauth2.googleapis.com/revoke")
                    .form(&[("token", token)])
                    .send()
                    .await;
            }
        }
    }

    permagent::config::gmail_oauth::delete_token().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to remove token: {e}"),
        )
    })?;

    // Disabling the extension is part of "disconnected" — a failed upsert
    // must not report success (the config would still list gmail as enabled).
    disable_gmail_config().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Token removed, but disabling the Gmail integration in config failed: {e}"),
        )
    })?;

    Ok(Json(serde_json::json!({
        "provider": "gmail",
        "disconnected": true,
        "token_removed": existed,
    })))
}

/// GET /integrations — list all integration statuses
async fn list_integrations() -> Json<Vec<IntegrationStatus>> {
    let gmail_token = permagent::config::gmail_oauth::token_present();
    let slack_token = secrets_dir().join("slack_token.json").exists();

    Json(vec![
        IntegrationStatus {
            provider: "gmail".into(),
            connected: gmail_token,
            token_present: gmail_token,
        },
        IntegrationStatus {
            provider: "slack".into(),
            connected: slack_token,
            token_present: slack_token,
        },
    ])
}

// ---- Config helpers ----

fn disable_gmail_config() -> Result<(), String> {
    disable_gmail_config_at(&config_path())
}

/// Path-parameterized core of the config upsert so the disconnect contract is
/// unit-testable without touching the real `~/.permagent/config.yaml`.
fn disable_gmail_config_at(path: &std::path::Path) -> Result<(), String> {
    use std::collections::HashMap;
    use permagent::agents::extension::Envs;
    use permagent::config::extensions::ExtensionEntry;
    use permagent::config::gmail_oauth;
    use permagent::config::{ExtensionConfig, DEFAULT_EXTENSION_TIMEOUT};

    let mut doc: serde_yaml::Value = if path.exists() {
        let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        serde_yaml::from_str(&content)
            .unwrap_or(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
    } else {
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
    };

    let root = doc.as_mapping_mut().ok_or("config root is not a mapping")?;

    // Ensure extensions section exists
    let ext_key = serde_yaml::Value::String("extensions".into());
    if !root.contains_key(&ext_key) {
        root.insert(
            ext_key.clone(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
    }

    let extensions = root
        .get_mut(&ext_key)
        .unwrap()
        .as_mapping_mut()
        .ok_or("extensions is not a mapping")?;

    // Build a schema-valid extension entry (the previous hand-rolled mapping
    // was missing `name`/`args` and was skipped as malformed at load time).
    // The OAuth token is injected at spawn time from the keyring via
    // `env_keys`; `GMAIL_TOKEN_PATH` remains only as a transitional fallback
    // for tokens that have not been migrated yet.
    let legacy_token_path = gmail_oauth::legacy_token_path().display().to_string();
    let entry = ExtensionEntry {
        enabled: false,
        config: ExtensionConfig::Stdio {
            name: "gmail".to_string(),
            description: "Read-only Gmail access (OAuth)".to_string(),
            cmd: "permagent-gmail-mcp".to_string(),
            args: vec![],
            envs: Envs::new(HashMap::from([(
                "GMAIL_TOKEN_PATH".to_string(),
                legacy_token_path,
            )])),
            env_keys: vec![gmail_oauth::GMAIL_OAUTH_TOKEN_KEY.to_string()],
            timeout: Some(DEFAULT_EXTENSION_TIMEOUT),
            bundled: None,
            available_tools: vec![],
        },
    };

    let gmail_key = serde_yaml::Value::String("gmail".into());
    let entry_value = serde_yaml::to_value(&entry).map_err(|e| e.to_string())?;
    extensions.insert(gmail_key, entry_value);

    let yaml = serde_yaml::to_string(&doc).map_err(|e| e.to_string())?;
    std::fs::write(path, yaml).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── disable_gmail_config_at: existing grants remain cleanly disconnectable ──

    #[test]
    fn cleanup_fails_when_config_root_is_not_a_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "- just\n- a\n- list\n").unwrap();

        let err = disable_gmail_config_at(&path).unwrap_err();
        assert!(err.contains("not a mapping"), "unexpected error: {err}");
        // The broken file is left untouched — no partial write on failure.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "- just\n- a\n- list\n"
        );
    }

    #[test]
    fn cleanup_fails_when_extensions_section_is_not_a_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "extensions: \"nope\"\n").unwrap();

        let err = disable_gmail_config_at(&path).unwrap_err();
        assert!(
            err.contains("extensions is not a mapping"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn cleanup_fails_when_config_dir_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("no-such-dir").join("config.yaml");

        assert!(disable_gmail_config_at(&path).is_err());
    }

    #[test]
    fn disconnect_cleanup_writes_a_disabled_gmail_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "extensions:\n  gmail:\n    enabled: true\n").unwrap();

        disable_gmail_config_at(&path).unwrap();
        let doc: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            doc["extensions"]["gmail"]["enabled"],
            serde_yaml::Value::Bool(false)
        );
    }

}
