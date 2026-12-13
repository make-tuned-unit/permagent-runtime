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

    permagent::config::Config::global()
        .set_integration_credential("gmail", None)
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Token removed. Could not disable the saved Gmail configuration: {error}"),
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
            connected: false,
            token_present: gmail_token,
        },
        IntegrationStatus {
            provider: "slack".into(),
            connected: slack_token,
            token_present: slack_token,
        },
    ])
}

#[cfg(test)]
mod tests {
    use permagent::config::Config;
    use tempfile::TempDir;

    fn config_at(dir: &TempDir) -> Config {
        Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap()
    }

    #[test]
    fn cleanup_preserves_malformed_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let config = config_at(&dir);
        for original in [
            "- just\n- a\n- list\n",
            "extensions: \"nope\"\n",
            "settings: [broken",
        ] {
            std::fs::write(&path, original).unwrap();
            assert!(config.set_integration_credential("gmail", None).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn cleanup_only_disables_existing_gmail_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let config = config_at(&dir);
        config.set_integration_credential("gmail", None).unwrap();
        assert!(!path.exists());
        std::fs::write(&path, "extensions:\n  gmail:\n    enabled: true\n    args: [custom]\nintegrations:\n  gmail: {enabled: true}\n  other: {enabled: true}\n").unwrap();
        config.set_integration_credential("gmail", None).unwrap();
        config.set_integration_credential("gmail", None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&raw).unwrap();
        assert_eq!(doc["extensions"]["gmail"]["enabled"].as_bool(), Some(false));
        assert_eq!(
            doc["integrations"]["gmail"]["enabled"].as_bool(),
            Some(false)
        );
        assert_eq!(doc["extensions"]["gmail"]["args"][0], "custom");
        assert_eq!(
            doc["integrations"]["other"]["enabled"].as_bool(),
            Some(true)
        );
    }
}
