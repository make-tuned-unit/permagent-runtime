use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use super::base::{
    stream_from_single_message, MessageStream, Provider, ProviderDef, ProviderMetadata,
    ProviderUsage, Usage,
};
use super::cli_common::{error_from_event, extract_usage_tokens};
use super::errors::ProviderError;
use super::utils::filter_extensions_from_system_prompt;
use crate::config::base::GeminiCliCommand;
use crate::config::search_path::SearchPaths;
use crate::config::Config;
use crate::conversation::message::{Message, MessageContent};
use crate::model::ModelConfig;
use crate::providers::base::ConfigKey;
use crate::subprocess::configure_subprocess;
use async_stream::try_stream;
use futures::future::BoxFuture;
use rmcp::model::Role;
use rmcp::model::Tool;

const GEMINI_CLI_PROVIDER_NAME: &str = "gemini-cli";
pub const GEMINI_CLI_DEFAULT_MODEL: &str = "gemini-2.5-pro";
pub const GEMINI_CLI_KNOWN_MODELS: &[&str] = &[
    "gemini-2.5-pro",
    "gemini-2.5-flash",
    "gemini-2.5-flash-lite",
];

pub const GEMINI_CLI_DOC_URL: &str = "https://ai.google.dev/gemini-api/docs";

#[derive(Debug, serde::Serialize)]
pub struct GeminiCliProvider {
    command: PathBuf,
    model: ModelConfig,
    #[serde(skip)]
    name: String,
    #[serde(skip)]
    cli_session_id: Arc<OnceLock<String>>,
}

impl GeminiCliProvider {
    pub async fn from_env(model: ModelConfig) -> Result<Self> {
        let config = Config::global();
        let command: String = config.get_gemini_cli_command().unwrap_or_default().into();
        let resolved_command = SearchPaths::builder().with_npm().resolve(&command)?;

        Ok(Self {
            command: resolved_command,
            model,
            name: GEMINI_CLI_PROVIDER_NAME.to_string(),
            cli_session_id: Arc::new(OnceLock::new()),
        })
    }

    fn session_id(&self) -> Option<&str> {
        self.cli_session_id.get().map(|s| s.as_str())
    }

    fn last_user_message_text(messages: &[Message]) -> String {
        messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.as_concat_text())
            .unwrap_or_default()
    }

    /// Build the prompt for the CLI invocation. When resuming a session the CLI
    /// maintains conversation context internally, so only the latest user
    /// message is needed. On the first turn (no session yet) the system prompt
    /// is prepended — there is typically only one user message at that point.
    fn build_prompt(&self, system: &str, messages: &[Message]) -> String {
        let user_text = Self::last_user_message_text(messages);

        if self.session_id().is_some() {
            user_text
        } else {
            let filtered_system = filter_extensions_from_system_prompt(system);
            if filtered_system.is_empty() {
                user_text
            } else {
                format!("{filtered_system}\n\n{user_text}")
            }
        }
    }

    fn build_command(&self, prompt: &str, model_name: &str) -> Command {
        let mut cmd = Command::new(&self.command);
        configure_subprocess(&mut cmd);

        if let Ok(path) = SearchPaths::builder().with_npm().path() {
            cmd.env("PATH", path);
        }

        cmd.arg("-m").arg(model_name);

        if let Some(sid) = self.session_id() {
            cmd.arg("-r").arg(sid);
        }

        cmd.arg("-p")
            .arg(prompt)
            .arg("--output-format")
            .arg("stream-json")
            .arg("--yolo");

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        cmd
    }

    fn spawn_command(
        &self,
        system: &str,
        messages: &[Message],
        model_name: &str,
    ) -> Result<
        (
            tokio::process::Child,
            BufReader<tokio::process::ChildStdout>,
        ),
        ProviderError,
    > {
        // The owner's off switch reaches here too.
        crate::config::worker_probe::refuse_if_tool_turned_off(&self.command.to_string_lossy())
            .map_err(ProviderError::ExecutionError)?;
        let prompt = self.build_prompt(system, messages);

        tracing::debug!(command = ?self.command, "Executing Gemini CLI command");

        let mut cmd = self.build_command(&prompt, model_name);

        // permagent-dispatch: seam=gemini_provider_transport_v1 class=excluded reason=caller_provider_accounting authority=provider_dispatch
        let mut child = cmd.kill_on_drop(true).spawn().map_err(|e| {
            ProviderError::RequestFailed(format!(
                "Failed to spawn Gemini CLI command '{}': {e}. \
                Make sure the Gemini CLI is installed and available in the configured search paths.",
                self.command.display()
            ))
        })?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ProviderError::RequestFailed("Failed to capture stdout".to_string()))?;

        Ok((child, BufReader::new(stdout)))
    }
}

impl ProviderDef for GeminiCliProvider {
    type Provider = Self;

    /// Adapter contract: declared here, never inferred from the provider name.
    /// The CLI holds its own login, so authentication is a session the inventory
    /// cannot see, and billing depends on that login, so it is unknown.
    fn adapter_contract() -> crate::providers::base::AdapterContract {
        crate::providers::base::AdapterContract {
            billing: crate::providers::base::BillingClass::Unknown,
            locality: crate::providers::base::AdapterLocality::Remote,
            auth: crate::providers::base::AdapterAuth::Session,
            is_cli: true,
            endpoint: None,
        }
    }

    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            GEMINI_CLI_PROVIDER_NAME,
            "Gemini CLI",
            "[Deprecated: use gemini_oauth instead] Execute Gemini models via gemini CLI tool. Requires gemini CLI installed.",
            GEMINI_CLI_DEFAULT_MODEL,
            GEMINI_CLI_KNOWN_MODELS.to_vec(),
            GEMINI_CLI_DOC_URL,
            vec![ConfigKey::from_value_type::<GeminiCliCommand>(
                true, false, true,
            )],
        )
    }

    fn from_env(
        model: ModelConfig,
        _extensions: Vec<crate::config::ExtensionConfig>,
    ) -> BoxFuture<'static, Result<Self::Provider>> {
        Box::pin(Self::from_env(model))
    }

    /// Inventory presence = the configured CLI command resolves, the rule every
    /// CLI adapter uses. The command key's compiled default is not evidence that
    /// the CLI is installed. Presence is not login.
    /// Presence here is this adapter's own evidence check, never a default.
    fn configured_only_by_defaults() -> bool {
        false
    }

    fn inventory_configured() -> bool {
        let command: String = Config::global()
            .get_gemini_cli_command()
            .unwrap_or_default()
            .into();
        crate::providers::acp_tooling::acp_adapter_installed(&command)
    }
}

#[async_trait]
impl Provider for GeminiCliProvider {
    fn get_name(&self) -> &str {
        &self.name
    }

    fn manages_own_context(&self) -> bool {
        true
    }

    fn get_model_config(&self) -> ModelConfig {
        self.model.clone()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(GEMINI_CLI_KNOWN_MODELS
            .iter()
            .map(|s| s.to_string())
            .collect())
    }

    async fn fetch_account_models(&self) -> Result<Option<Vec<String>>, ProviderError> {
        Ok(None)
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        _session_id: &str, // CLI has no external session-id flag to propagate.
        system: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        // Calls that bypass the agent's check (compaction, naming) stop here.
        if crate::security::owner_gate::is_unproved() {
            return Err(crate::security::owner_gate::cannot_limit());
        }
        if super::cli_common::is_session_description_request(system) {
            let (message, provider_usage) = super::cli_common::generate_simple_session_description(
                &model_config.model_name,
                messages,
            )?;
            return Ok(stream_from_single_message(message, provider_usage));
        }

        let (mut child, mut reader) =
            self.spawn_command(system, messages, &model_config.model_name)?;
        let session_id_lock = Arc::clone(&self.cli_session_id);
        let model_name = model_config.model_name.clone();
        let message_id = uuid::Uuid::new_v4().to_string();

        let stderr = child.stderr.take();
        let stderr_drain = tokio::spawn(async move {
            let mut buf = String::new();
            if let Some(mut stderr) = stderr {
                let _ = AsyncReadExt::read_to_string(&mut stderr, &mut buf).await;
            }
            buf
        });

        Ok(Box::pin(try_stream! {
            let mut line = String::new();
            let mut accumulated_usage = Usage::default();
            let stream_timestamp = chrono::Utc::now().timestamp();

            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }

                        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                            match parsed.get("type").and_then(|t| t.as_str()) {
                                Some("init") => {
                                    if let Some(sid) =
                                        parsed.get("session_id").and_then(|s| s.as_str())
                                    {
                                        let _ = session_id_lock.set(sid.to_string());
                                    }
                                }
                                Some("message") => {
                                    let is_assistant = parsed.get("role").and_then(|r| r.as_str())
                                        == Some("assistant");
                                    let content = parsed
                                        .get("content")
                                        .and_then(|c| c.as_str())
                                        .unwrap_or("");
                                    if is_assistant && !content.is_empty() {
                                        let mut partial = Message::new(
                                            Role::Assistant,
                                            stream_timestamp,
                                            vec![MessageContent::text(content)],
                                        );
                                        partial.id = Some(message_id.clone());
                                        yield (Some(partial), None);
                                    }
                                }
                                Some("result") => {
                                    if let Some(stats) = parsed.get("stats") {
                                        accumulated_usage = extract_usage_tokens(stats);
                                    }
                                    break;
                                }
                                Some("error") => {
                                    let _ = child.wait().await;
                                    Err(error_from_event("Gemini CLI", &parsed))?;
                                }
                                _ => {}
                            }
                        } else {
                            tracing::warn!(line = trimmed, "Non-JSON line in stream-json output");
                        }
                    }
                    Err(e) => {
                        let _ = child.wait().await;
                        Err(ProviderError::RequestFailed(format!(
                            "Failed to read streaming output: {e}"
                        )))?;
                    }
                }
            }

            let stderr_text = stderr_drain.await.unwrap_or_default();
            let exit_status = child.wait().await.map_err(|e| {
                ProviderError::RequestFailed(format!("Failed to wait for command: {e}"))
            })?;

            if !exit_status.success() {
                let stderr_snippet = stderr_text.trim();
                let detail = if stderr_snippet.is_empty() {
                    format!("exit code {:?}", exit_status.code())
                } else {
                    format!("exit code {:?}: {stderr_snippet}", exit_status.code())
                };
                Err(ProviderError::RequestFailed(format!(
                    "Gemini CLI command failed ({detail})"
                )))?;
            }

            let provider_usage = ProviderUsage::new(model_name, accumulated_usage);
            yield (None, Some(provider_usage));
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_provider() -> GeminiCliProvider {
        GeminiCliProvider {
            command: PathBuf::from("gemini"),
            model: ModelConfig::new("gemini-2.5-pro").unwrap(),
            name: "gemini-cli".to_string(),
            cli_session_id: Arc::new(OnceLock::new()),
        }
    }

    #[test]
    fn test_build_prompt_first_and_resume() {
        let provider = make_provider();
        let messages = vec![Message::new(
            Role::User,
            0,
            vec![MessageContent::text("Hello")],
        )];

        let prompt = provider.build_prompt("You are helpful.", &messages);
        assert!(prompt.contains("You are helpful."));
        assert!(prompt.contains("Hello"));

        let _ = provider.cli_session_id.set("session-123".to_string());
        let messages = vec![
            Message::new(Role::User, 0, vec![MessageContent::text("Hello")]),
            Message::new(Role::Assistant, 0, vec![MessageContent::text("Hi!")]),
            Message::new(
                Role::User,
                0,
                vec![MessageContent::text("Follow up question")],
            ),
        ];
        let prompt = provider.build_prompt("You are helpful.", &messages);
        assert_eq!(prompt, "Follow up question");
    }

    #[test]
    fn a_turned_off_gemini_is_not_started() {
        let provider = make_provider();
        let refused = crate::config::worker_probe::with_disabled_workers(&["gemini"], || {
            provider.spawn_command("", &[], "gemini-2.5-pro")
        });
        match refused {
            Err(ProviderError::ExecutionError(msg)) => assert!(msg.contains("turned off"), "{msg}"),
            Err(other) => panic!("expected a refusal, got {other:?}"),
            Ok(_) => panic!("a turned-off tool must not start"),
        }
    }
}

/// `inventory_configured` through the real `Config::global()` path, in a
/// re-invoked child of this test binary (the `storage_health` lock-child
/// pattern, as in `codex.rs`). The child gets the command key, a temporary
/// config root and a disabled keyring from its own environment only.
#[cfg(test)]
mod inventory_presence_tests {
    use super::*;

    const CHILD_GATE: &str = "PERMAGENT_GEMINI_CLI_PRESENCE_CHILD";
    const VERDICT_PREFIX: &str = "PERMAGENT_GEMINI_CLI_PRESENCE_VERDICT=";

    #[test]
    #[ignore = "subprocess helper: run only by inventory_configured_in_child with --ignored"]
    fn presence_child() {
        if std::env::var_os(CHILD_GATE).is_none() {
            return;
        }
        println!(
            // Leading newline: libtest --nocapture prints `test <name> ... ` on
            // the same line first, so the verdict must start its own line.
            "\n{VERDICT_PREFIX}{}",
            <GeminiCliProvider as ProviderDef>::inventory_configured()
        );
    }

    fn inventory_configured_in_child(command: &std::path::Path) -> bool {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "providers::gemini_cli::inventory_presence_tests::presence_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_GATE, "1")
            .env("PERMAGENT_PATH_ROOT", root.path())
            .env("PERMAGENT_DISABLE_KEYRING", "1")
            .env("GEMINI_CLI_COMMAND", command)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "child failed: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let verdicts: Vec<&str> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix(VERDICT_PREFIX))
            .collect();
        match verdicts.as_slice() {
            ["true"] => true,
            ["false"] => false,
            other => panic!("expected exactly one verdict, got {other:?}: {stdout}"),
        }
    }

    #[test]
    fn gemini_cli_is_not_inventory_configured_when_its_command_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!inventory_configured_in_child(&dir.path().join("gemini")));
    }

    /// An installed absolute path stays allowed and is only resolved, never run.
    #[cfg(unix)]
    #[test]
    fn gemini_cli_is_inventory_configured_when_its_command_is_an_installed_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("gemini");
        let ran = dir.path().join("ran");
        std::fs::write(&exe, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(inventory_configured_in_child(&exe));
        assert!(
            !ran.exists(),
            "the presence check must not execute the command"
        );
    }
}

#[cfg(test)]
mod limited_turn_tests {
    use super::*;

    /// A limited turn must not reach a CLI that runs its own tools.
    #[tokio::test]
    async fn a_limited_turn_never_starts_this_cli() {
        let provider = GeminiCliProvider {
            command: "/usr/bin/false".into(),
            model: ModelConfig::new("gemini-2.5-pro").unwrap(),
            name: "gemini-cli".to_string(),
            cli_session_id: Default::default(),
        };
        let model = provider.model.clone();
        let messages = [crate::conversation::message::Message::user().with_text("hi")];
        let gate = crate::security::owner_gate::TurnGate::new("s", "d", Vec::new());
        let result = crate::security::owner_gate::scope(
            Some(gate),
            Provider::stream(&provider, &model, "s", "", &messages, &[]),
        )
        .await;
        assert!(result
            .err()
            .is_some_and(|e| e.to_string().contains("runs its own tools")));
    }
}
