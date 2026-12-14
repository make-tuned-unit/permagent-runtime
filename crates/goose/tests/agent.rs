use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use permagent::agents::{Agent, AgentEvent, GoosePlatform};
use permagent::config::extensions::{set_extension, ExtensionEntry};

/// Pin `Config::global()` to a per-run temp root BEFORE any test touches it.
///
/// This binary is an integration test, so the library's own `cfg(test)` pin
/// never runs for it. `setup_agent_with_extension_manager` rewrote
/// the `extensions` section of the developer's REAL `~/.permagent/config.yaml`
/// whenever `PERMAGENT_PATH_ROOT` was not exported by the runner — and did it
/// concurrently with the live daemon's own writes to that file.
#[ctor::ctor(unsafe)]
fn pin_config_for_this_binary() {
    permagent::config::base::pin_config_to_temp_root_for_tests();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(test)]
    mod schedule_tool_tests {
        use super::*;
        use async_trait::async_trait;
        use chrono::{DateTime, Utc};
        use permagent::agents::platform_tools::PLATFORM_MANAGE_SCHEDULE_TOOL_NAME;
        use permagent::agents::AgentRunnerConfig;
        use permagent::config::permission::PermissionManager;
        use permagent::config::GooseMode;
        use permagent::scheduler::{ScheduledJob, SchedulerError};
        use permagent::scheduler_trait::SchedulerTrait;
        use permagent::session::{Session, SessionManager};
        use std::path::PathBuf;
        use std::sync::Arc;
        use tempfile::TempDir;

        struct MockScheduler {
            jobs: tokio::sync::Mutex<Vec<ScheduledJob>>,
        }

        impl MockScheduler {
            fn new() -> Self {
                Self {
                    jobs: tokio::sync::Mutex::new(Vec::new()),
                }
            }
        }

        #[async_trait]
        impl SchedulerTrait for MockScheduler {
            async fn add_scheduled_job(
                &self,
                job: ScheduledJob,
                _copy: bool,
            ) -> Result<(), SchedulerError> {
                let mut jobs = self.jobs.lock().await;
                jobs.push(job);
                Ok(())
            }

            async fn schedule_recipe(
                &self,
                _recipe_path: PathBuf,
                _cron_schedule: Option<String>,
            ) -> Result<(), SchedulerError> {
                Ok(())
            }

            async fn list_scheduled_jobs(&self) -> Vec<ScheduledJob> {
                let jobs = self.jobs.lock().await;
                jobs.clone()
            }

            async fn remove_scheduled_job(
                &self,
                id: &str,
                _remove: bool,
            ) -> Result<(), SchedulerError> {
                let mut jobs = self.jobs.lock().await;
                if let Some(pos) = jobs.iter().position(|job| job.id == id) {
                    jobs.remove(pos);
                    Ok(())
                } else {
                    Err(SchedulerError::JobNotFound(id.to_string()))
                }
            }

            async fn pause_schedule(&self, _id: &str) -> Result<(), SchedulerError> {
                Ok(())
            }

            async fn unpause_schedule(&self, _id: &str) -> Result<(), SchedulerError> {
                Ok(())
            }

            async fn run_now(&self, _id: &str) -> Result<String, SchedulerError> {
                Ok("test_session_123".to_string())
            }

            async fn sessions(
                &self,
                _sched_id: &str,
                _limit: usize,
            ) -> Result<Vec<(String, Session)>, SchedulerError> {
                Ok(vec![])
            }

            async fn update_schedule(
                &self,
                _sched_id: &str,
                _new_cron: String,
            ) -> Result<(), SchedulerError> {
                Ok(())
            }

            async fn kill_running_job(&self, _sched_id: &str) -> Result<(), SchedulerError> {
                Ok(())
            }

            async fn get_running_job_info(
                &self,
                _sched_id: &str,
            ) -> Result<Option<(String, DateTime<Utc>)>, SchedulerError> {
                Ok(None)
            }
        }

        #[tokio::test]
        async fn test_schedule_management_tool_list() {
            let temp_dir = TempDir::new().unwrap();
            let data_dir = temp_dir.path().to_path_buf();
            let session_manager = Arc::new(SessionManager::new(data_dir.clone()));
            let permission_manager = Arc::new(PermissionManager::new(data_dir));
            let mock_scheduler = Arc::new(MockScheduler::new());
            let config = AgentRunnerConfig::new(
                session_manager,
                permission_manager,
                Some(mock_scheduler),
                GooseMode::Auto,
                false,
                GoosePlatform::GooseCli,
            );
            let agent = Agent::with_config(config);

            let tools = agent.list_tools("test-session-id", None).await;
            let schedule_tool = tools
                .iter()
                .find(|tool| tool.name == PLATFORM_MANAGE_SCHEDULE_TOOL_NAME);
            assert!(schedule_tool.is_some());

            let tool = schedule_tool.unwrap();
            assert!(tool
                .description
                .clone()
                .unwrap_or_default()
                .contains("scheduled recipe execution"));
        }

        #[tokio::test]
        async fn test_no_schedule_management_tool_without_scheduler() {
            let agent = Agent::new();

            let tools = agent.list_tools("test-session-id", None).await;
            let schedule_tool = tools
                .iter()
                .find(|tool| tool.name == PLATFORM_MANAGE_SCHEDULE_TOOL_NAME);
            assert!(schedule_tool.is_none());
        }

        #[tokio::test]
        async fn test_schedule_management_tool_in_platform_tools() {
            let temp_dir = TempDir::new().unwrap();
            let data_dir = temp_dir.path().to_path_buf();
            let session_manager = Arc::new(SessionManager::new(data_dir.clone()));
            let permission_manager = Arc::new(PermissionManager::new(data_dir));
            let mock_scheduler = Arc::new(MockScheduler::new());
            let config = AgentRunnerConfig::new(
                session_manager,
                permission_manager,
                Some(mock_scheduler),
                GooseMode::Auto,
                false,
                GoosePlatform::GooseCli,
            );
            let agent = Agent::with_config(config);

            let tools = agent
                .list_tools("test-session-id", Some("platform".to_string()))
                .await;

            // Check that the schedule management tool is included in platform tools
            let schedule_tool = tools
                .iter()
                .find(|tool| tool.name == PLATFORM_MANAGE_SCHEDULE_TOOL_NAME);
            assert!(schedule_tool.is_some());

            let tool = schedule_tool.unwrap();
            assert!(tool
                .description
                .clone()
                .unwrap_or_default()
                .contains("scheduled recipe execution"));

            // Verify the tool has the expected actions in its schema
            if let Some(properties) = tool.input_schema.get("properties") {
                if let Some(action_prop) = properties.get("action") {
                    if let Some(enum_values) = action_prop.get("enum") {
                        let actions: Vec<String> = enum_values
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap().to_string())
                            .collect();

                        // Check that our session_content action is included
                        assert!(actions.contains(&"session_content".to_string()));
                        assert!(actions.contains(&"list".to_string()));
                        assert!(actions.contains(&"create".to_string()));
                        assert!(actions.contains(&"sessions".to_string()));
                    }
                }
            }
        }

        #[tokio::test]
        async fn test_schedule_management_tool_schema_validation() {
            let temp_dir = TempDir::new().unwrap();
            let data_dir = temp_dir.path().to_path_buf();
            let session_manager = Arc::new(SessionManager::new(data_dir.clone()));
            let permission_manager = Arc::new(PermissionManager::new(data_dir));
            let mock_scheduler = Arc::new(MockScheduler::new());
            let config = AgentRunnerConfig::new(
                session_manager,
                permission_manager,
                Some(mock_scheduler),
                GooseMode::Auto,
                false,
                GoosePlatform::GooseCli,
            );
            let agent = Agent::with_config(config);

            let tools = agent.list_tools("test-session-id", None).await;
            let schedule_tool = tools
                .iter()
                .find(|tool| tool.name == PLATFORM_MANAGE_SCHEDULE_TOOL_NAME);
            assert!(schedule_tool.is_some());

            let tool = schedule_tool.unwrap();

            // Verify the tool schema has the session_id parameter for session_content action
            if let Some(properties) = tool.input_schema.get("properties") {
                assert!(properties.get("session_id").is_some());

                if let Some(session_id_prop) = properties.get("session_id") {
                    assert_eq!(
                        session_id_prop.get("type").unwrap().as_str().unwrap(),
                        "string"
                    );
                    assert!(session_id_prop
                        .get("description")
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .contains("Session identifier for session_content action"));
                }
            }
        }
    }

    #[cfg(test)]
    mod retry_tests {
        use super::*;
        use permagent::agents::types::{RetryConfig, SuccessCheck};

        #[tokio::test]
        async fn test_retry_success_check_execution() -> Result<()> {
            use permagent::agents::retry::execute_success_checks;

            let retry_config = RetryConfig {
                max_retries: 3,
                checks: vec![],
                on_failure: None,
                timeout_seconds: Some(30),
                on_failure_timeout_seconds: Some(60),
            };

            let success_checks = vec![SuccessCheck::Shell {
                command: "echo 'test'".to_string(),
            }];

            let result = execute_success_checks(&success_checks, &retry_config).await;
            assert!(result.is_ok(), "Success check should pass");
            assert!(result.unwrap(), "Command should succeed");

            let fail_checks = vec![SuccessCheck::Shell {
                command: "false".to_string(),
            }];

            let result = execute_success_checks(&fail_checks, &retry_config).await;
            assert!(result.is_ok(), "Success check execution should not error");
            assert!(!result.unwrap(), "Command should fail");

            Ok(())
        }

        #[tokio::test]
        async fn test_retry_logic_with_validation_errors() -> Result<()> {
            let invalid_retry_config = RetryConfig {
                max_retries: 0,
                checks: vec![],
                on_failure: None,
                timeout_seconds: Some(0),
                on_failure_timeout_seconds: None,
            };

            let validation_result = invalid_retry_config.validate();
            assert!(
                validation_result.is_err(),
                "Should validate max_retries > 0"
            );
            assert!(validation_result
                .unwrap_err()
                .contains("max_retries must be greater than 0"));

            Ok(())
        }

        #[tokio::test]
        async fn test_retry_attempts_counter_reset() -> Result<()> {
            let agent = Agent::new();

            agent.reset_retry_attempts().await;
            let initial_attempts = agent.get_retry_attempts().await;
            assert_eq!(initial_attempts, 0);

            let new_attempts = agent.increment_retry_attempts().await;
            assert_eq!(new_attempts, 1);

            agent.reset_retry_attempts().await;
            let reset_attempts = agent.get_retry_attempts().await;
            assert_eq!(reset_attempts, 0);

            Ok(())
        }
    }

    #[cfg(test)]
    mod max_turns_tests {
        use super::*;
        use async_trait::async_trait;
        use permagent::agents::SessionConfig;
        use permagent::config::GooseMode;
        use permagent::conversation::message::{Message, MessageContent};
        use permagent::model::ModelConfig;
        use permagent::providers::base::{
            stream_from_single_message, MessageStream, Provider, ProviderDef, ProviderMetadata,
            ProviderUsage, Usage,
        };
        use permagent::providers::errors::ProviderError;
        use permagent::session::session_manager::SessionType;
        use rmcp::model::{CallToolRequestParams, Tool};
        use rmcp::object;
        use std::path::PathBuf;

        struct MockToolProvider {}

        impl MockToolProvider {
            fn new() -> Self {
                Self {}
            }
        }

        impl ProviderDef for MockToolProvider {
            type Provider = Self;

            fn metadata() -> ProviderMetadata {
                ProviderMetadata {
                    name: "mock".to_string(),
                    display_name: "Mock Provider".to_string(),
                    description: "Mock provider for testing".to_string(),
                    default_model: "mock-model".to_string(),
                    known_models: vec![],
                    model_doc_link: "".to_string(),
                    config_keys: vec![],
                    setup_steps: vec![],
                    model_selection_hint: None,
                }
            }

            fn from_env(
                _model: ModelConfig,
                _extensions: Vec<permagent::config::ExtensionConfig>,
            ) -> futures::future::BoxFuture<'static, anyhow::Result<Self>> {
                Box::pin(async { Ok(Self::new()) })
            }
        }

        #[async_trait]
        impl Provider for MockToolProvider {
            fn cost_tier(&self) -> permagent::session::CostTier {
                permagent::session::CostTier::LocalFree
            }

            async fn stream(
                &self,
                _model_config: &ModelConfig,
                _session_id: &str,
                _system_prompt: &str,
                _messages: &[Message],
                _tools: &[Tool],
            ) -> Result<MessageStream, ProviderError> {
                let tool_call = CallToolRequestParams::new("test_tool")
                    .with_arguments(object!({"param": "value"}));
                let message = Message::assistant().with_tool_request("call_123", Ok(tool_call));

                let usage = ProviderUsage::new(
                    "mock-model".to_string(),
                    Usage::new(Some(10), Some(5), Some(15)),
                );

                Ok(stream_from_single_message(message, usage))
            }

            fn get_model_config(&self) -> ModelConfig {
                ModelConfig::new("mock-model").unwrap()
            }

            fn get_name(&self) -> &str {
                "mock-test"
            }
        }

        /// A provider whose reply depends on the CONVERSATION rather than a
        /// call index: the agent makes provider calls the test cannot see
        /// (summarisation, compaction), so a positional script silently
        /// desynchronises. `MockToolProvider` is stateless and cannot express
        /// "a malformed turn, then a good one" at all — which is the whole
        /// shape of parse recovery.
        /// What the provider answers with, given the conversation so far.
        type ReplyFn = Box<dyn Fn(&[Message]) -> Message + Send + Sync>;

        struct ReactiveProvider {
            reply: ReplyFn,
        }

        /// Recovery observations already in the conversation — how many times
        /// the agent has handed a parse failure back to be corrected.
        fn recoveries_so_far(messages: &[Message]) -> usize {
            messages
                .iter()
                .filter(|m| {
                    m.as_concat_text()
                        .contains("Your last tool call could not be parsed")
                })
                .count()
        }

        /// Turns that parsed — how many times the model has recovered.
        fn parsed_calls_so_far(messages: &[Message]) -> usize {
            messages
                .iter()
                .flat_map(|m| m.content.iter())
                .filter(|c| matches!(c, MessageContent::ToolRequest(r) if r.id == "call_ok"))
                .count()
        }

        /// One tool call the agent cannot parse — the weak-model failure this
        /// guard exists for.
        fn malformed_turn() -> Message {
            Message::assistant().with_tool_request(
                "call_malformed",
                Err(rmcp::model::ErrorData {
                    code: rmcp::model::ErrorCode::INVALID_PARAMS,
                    message: std::borrow::Cow::from(
                        "Could not interpret tool use parameters for id call_malformed: EOF \
                         while parsing a string. Raw arguments: '{\"param\": \"val",
                    ),
                    data: None,
                }),
            )
        }

        /// A turn that actually calls a tool — what "the model recovered"
        /// looks like, and the only shape that keeps the reply loop running
        /// (a text-only turn ends it).
        fn parsed_turn() -> Message {
            Message::assistant().with_tool_request(
                "call_ok",
                Ok(CallToolRequestParams::new("test_tool")
                    .with_arguments(object!({"param": "value"}))),
            )
        }

        #[async_trait]
        impl Provider for ReactiveProvider {
            fn cost_tier(&self) -> permagent::session::CostTier {
                permagent::session::CostTier::LocalFree
            }

            async fn stream(
                &self,
                _model_config: &ModelConfig,
                _session_id: &str,
                _system_prompt: &str,
                messages: &[Message],
                _tools: &[Tool],
            ) -> Result<MessageStream, ProviderError> {
                let usage = ProviderUsage::new(
                    "mock-model".to_string(),
                    Usage::new(Some(10), Some(5), Some(15)),
                );
                Ok(stream_from_single_message((self.reply)(messages), usage))
            }

            fn get_model_config(&self) -> ModelConfig {
                ModelConfig::new("mock-model").unwrap()
            }

            fn get_name(&self) -> &str {
                "reactive-test"
            }
        }

        /// Drive a reply to completion, auto-approving tool confirmations, and
        /// return every assistant text that came back.
        async fn run_reactive(
            reply: impl Fn(&[Message]) -> Message + Send + Sync + 'static,
        ) -> Result<String> {
            let agent = Agent::new();
            let provider = Arc::new(ReactiveProvider {
                reply: Box::new(reply),
            });
            let session = agent
                .config
                .session_manager
                .create_session(
                    PathBuf::default(),
                    "parse-recovery-test".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await?;
            agent.update_provider(provider, &session.id).await?;

            let session_config = SessionConfig {
                id: session.id,
                schedule_id: None,
                // Well above the parse bound, so anything that stops the run
                // stopped it for the reason under test.
                max_turns: Some(12),
                retry_config: None,
            };

            let reply_stream = agent
                .reply(Message::user().with_text("Hello"), session_config, None)
                .await?;
            tokio::pin!(reply_stream);

            let mut texts = Vec::new();
            while let Some(event) = reply_stream.next().await {
                if let Ok(AgentEvent::Message(response)) = event {
                    if let Some(MessageContent::ActionRequired(action)) = response.content.first() {
                        if let permagent::conversation::message::ActionRequiredData::ToolConfirmation { id, .. } = &action.data {
                            agent.handle_confirmation(
                                id.clone(),
                                permagent::permission::PermissionConfirmation {
                                    principal_type: permagent::permission::permission_confirmation::PrincipalType::Tool,
                                    permission: permagent::permission::Permission::AllowOnce,
                                }, permagent::permission::permission_confirmation::ConfirmationProvenance::Bearer
                            ).await;
                        }
                    }
                    texts.push(response.as_concat_text());
                }
            }
            Ok(texts.join("\n"))
        }

        const GAVE_UP: &str = "A tool call could not be parsed";

        /// The strike count is CONSECUTIVE. A malformed call the model then
        /// recovers from must not be held against it for the rest of the run:
        /// the counter had no reset at all, so two unrelated malformed calls
        /// — however far apart — ended the session.
        #[tokio::test]
        async fn parse_failures_do_not_accumulate_across_a_recovered_run() -> Result<()> {
            // A malformed call, a turn that parses (the model recovered),
            // then a second and unrelated malformed call, then done.
            let joined = run_reactive(|messages| {
                match (recoveries_so_far(messages), parsed_calls_so_far(messages)) {
                    (0, _) => malformed_turn(),
                    (1, 0) => parsed_turn(),
                    (1, _) => malformed_turn(),
                    _ => Message::assistant().with_text("recovered twice"),
                }
            })
            .await?;
            assert!(
                !joined.contains(GAVE_UP),
                "a recovered run was killed by an unrelated earlier failure:\n{joined}"
            );
            assert!(
                joined.contains("recovered twice"),
                "the run did not reach the end:\n{joined}"
            );
            Ok(())
        }

        /// ...and it still stops a model that cannot recover. Two malformed
        /// turns back to back is the bound.
        #[tokio::test]
        async fn two_consecutive_parse_failures_still_end_the_run() -> Result<()> {
            let joined = run_reactive(|_| malformed_turn()).await?;
            assert!(
                joined.contains(GAVE_UP),
                "the bound never tripped:\n{joined}"
            );
            assert_eq!(
                joined
                    .matches("Your last tool call could not be parsed")
                    .count(),
                1,
                "one strike is one recovery observation:\n{joined}"
            );
            Ok(())
        }

        #[tokio::test]
        async fn test_max_turns_limit() -> Result<()> {
            let agent = Agent::new();
            let provider = Arc::new(MockToolProvider::new());
            let user_message = Message::user().with_text("Hello");

            let session = agent
                .config
                .session_manager
                .create_session(
                    PathBuf::default(),
                    "max-turn-test".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await?;

            agent.update_provider(provider, &session.id).await?;

            let session_config = SessionConfig {
                id: session.id,
                schedule_id: None,
                max_turns: Some(1),
                retry_config: None,
            };

            let reply_stream = agent.reply(user_message, session_config, None).await?;
            tokio::pin!(reply_stream);

            let mut responses = Vec::new();
            while let Some(response_result) = reply_stream.next().await {
                match response_result {
                    Ok(AgentEvent::Message(response)) => {
                        if let Some(MessageContent::ActionRequired(action)) =
                            response.content.first()
                        {
                            if let permagent::conversation::message::ActionRequiredData::ToolConfirmation { id, .. } = &action.data {
                                agent.handle_confirmation(
                                    id.clone(),
                                    permagent::permission::PermissionConfirmation {
                                        principal_type: permagent::permission::permission_confirmation::PrincipalType::Tool,
                                        permission: permagent::permission::Permission::AllowOnce,
                                    }, permagent::permission::permission_confirmation::ConfirmationProvenance::Bearer
                                ).await;
                            }
                        }
                        responses.push(response);
                    }
                    Ok(AgentEvent::McpNotification(_)) => {}
                    Ok(AgentEvent::HistoryReplaced(_updated_conversation)) => {
                        // We should update the conversation here, but we're not reading it
                    }
                    Ok(AgentEvent::RuntimeOutcome(_)) => {}
                    Err(e) => {
                        return Err(e);
                    }
                }
            }

            assert!(
                !responses.is_empty(),
                "Expected at least 1 response, got {}",
                responses.len()
            );

            // Look for the max turns message as the last response
            let last_response = responses.last().unwrap();
            let last_content = last_response.content.first().unwrap();
            if let MessageContent::Text(text_content) = last_content {
                assert!(text_content.text.contains(
                    "I've reached the maximum number of actions I can do without user input"
                ));
            } else {
                panic!("Expected text content in last message");
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod auth_error_attribution_tests {
        use super::*;
        use async_trait::async_trait;
        use permagent::agents::SessionConfig;
        use permagent::config::GooseMode;
        use permagent::conversation::message::{Message, MessageContent};
        use permagent::model::ModelConfig;
        use permagent::providers::base::{MessageStream, Provider};
        use permagent::providers::errors::ProviderError;
        use permagent::session::session_manager::SessionType;
        use rmcp::model::Tool;
        use std::path::PathBuf;

        /// Provider whose LLM call fails with a 401/auth error — simulates a
        /// dead/invalid API key on the model provider's side (issue #224).
        struct MockAuthErrorProvider {}

        #[async_trait]
        impl Provider for MockAuthErrorProvider {
            fn cost_tier(&self) -> permagent::session::CostTier {
                permagent::session::CostTier::LocalFree
            }

            async fn stream(
                &self,
                _model_config: &ModelConfig,
                _session_id: &str,
                _system_prompt: &str,
                _messages: &[Message],
                _tools: &[Tool],
            ) -> Result<MessageStream, ProviderError> {
                Err(ProviderError::Authentication(
                    "Authentication failed. Please ensure your API keys are valid. Status: 401 Unauthorized".to_string(),
                ))
            }

            fn get_model_config(&self) -> ModelConfig {
                ModelConfig::new("mock-model").unwrap()
            }

            fn get_name(&self) -> &str {
                "mock-anthropic"
            }
        }

        /// A provider 401 must be attributed to the LLM provider's own credentials,
        /// never to a website/page/tool the agent was reading (issue #224: a dead
        /// Anthropic key was misreported by the agent as a "Gmail auth" failure).
        #[tokio::test]
        async fn test_provider_401_attributed_to_llm_provider_not_page() -> Result<()> {
            let agent = Agent::new();
            let provider = Arc::new(MockAuthErrorProvider {});
            let user_message = Message::user().with_text("Read my open browser tab");

            let session = agent
                .config
                .session_manager
                .create_session(
                    PathBuf::default(),
                    "auth-attribution-test".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await?;

            agent.update_provider(provider, &session.id).await?;

            let session_id = session.id.clone();
            let session_config = SessionConfig {
                id: session.id,
                schedule_id: None,
                max_turns: Some(1),
                retry_config: None,
            };

            let reply_stream = agent.reply(user_message, session_config, None).await?;
            tokio::pin!(reply_stream);

            let mut surfaced = String::new();
            while let Some(response_result) = reply_stream.next().await {
                if let Ok(AgentEvent::Message(response)) = response_result {
                    for content in &response.content {
                        if let MessageContent::Text(text) = content {
                            surfaced.push_str(&text.text);
                            surfaced.push('\n');
                        }
                    }
                }
            }

            // Attributes to the LLM provider (named) and its credentials.
            assert!(
                surfaced.contains("Authentication failed for your LLM provider (mock-anthropic)"),
                "expected provider-attributed auth message, got: {surfaced}"
            );
            // Explicitly disclaims the page/website/tool as the cause.
            assert!(
                surfaced.contains("not with any website, page, or service"),
                "expected page-not-the-cause disclaimer, got: {surfaced}"
            );
            // Must NOT fall through to the vague, retry-inviting catch-all wording.
            assert!(
                !surfaced
                    .contains("Please retry if you think this is a transient or recoverable error"),
                "auth 401 must not be rendered as a generic transient error: {surfaced}"
            );

            // And it must SURVIVE the turn. The provider-error arms yield a
            // message and then `break`, so they never reached the persistence
            // call at the end of the reply loop — the message streamed and was
            // never saved. The UI reloads the persisted transcript on `Finish`,
            // which then replaced the streamed text with a transcript that did
            // not contain it, so the error rendered for one frame and vanished:
            // the user sent a message and the chat showed nothing at all.
            //
            // Asserting only on `surfaced` cannot catch that — the stream was
            // always correct. This reads the transcript back instead.
            let persisted = agent
                .config
                .session_manager
                .get_session(&session_id, true)
                .await?;
            let transcript: String = persisted
                .conversation
                .unwrap_or_default()
                .messages()
                .iter()
                .flat_map(|m| m.content.iter())
                .filter_map(|c| match c {
                    MessageContent::Text(t) => Some(t.text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                transcript.contains("Authentication failed for your LLM provider"),
                "the provider error must be persisted, not only streamed — the UI \
                 reloads this transcript on Finish and would otherwise show an empty \
                 turn. Persisted transcript was: {transcript}"
            );
            Ok(())
        }
    }

    #[cfg(test)]
    mod tool_pair_summarization_tests {
        use super::*;
        use async_trait::async_trait;
        use permagent::agents::SessionConfig;
        use permagent::config::GooseMode;
        use permagent::conversation::message::Message;
        use permagent::model::ModelConfig;
        use permagent::providers::base::{
            stream_from_single_message, MessageStream, Provider, ProviderDef, ProviderMetadata,
            ProviderUsage, Usage,
        };
        use permagent::providers::errors::ProviderError;
        use permagent::session::session_manager::SessionType;
        use rmcp::model::{AnnotateAble, CallToolRequestParams, CallToolResult, RawContent, Tool};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        /// Mock provider that returns text for the main reply and summaries for
        /// summarization calls. Distinguishes by checking if tools are empty
        /// (summarization calls pass no tools).
        struct SummarizationTestProvider {
            summary_count: AtomicUsize,
        }

        impl SummarizationTestProvider {
            fn new() -> Self {
                Self {
                    summary_count: AtomicUsize::new(0),
                }
            }
        }

        impl ProviderDef for SummarizationTestProvider {
            type Provider = Self;

            fn metadata() -> ProviderMetadata {
                ProviderMetadata {
                    name: "mock-summarization".to_string(),
                    display_name: "Mock Summarization Provider".to_string(),
                    description: "Mock provider for summarization tests".to_string(),
                    default_model: "mock-model".to_string(),
                    known_models: vec![],
                    model_doc_link: "".to_string(),
                    config_keys: vec![],
                    setup_steps: vec![],
                    model_selection_hint: None,
                }
            }

            fn from_env(
                _model: ModelConfig,
                _extensions: Vec<permagent::config::ExtensionConfig>,
            ) -> futures::future::BoxFuture<'static, anyhow::Result<Self>> {
                Box::pin(async { Ok(Self::new()) })
            }
        }

        #[async_trait]
        impl Provider for SummarizationTestProvider {
            fn cost_tier(&self) -> permagent::session::CostTier {
                permagent::session::CostTier::LocalFree
            }

            async fn stream(
                &self,
                _model_config: &ModelConfig,
                _session_id: &str,
                _system_prompt: &str,
                _messages: &[Message],
                tools: &[Tool],
            ) -> Result<MessageStream, ProviderError> {
                let message = if tools.is_empty() {
                    // Summarization call — return a unique summary
                    let n = self.summary_count.fetch_add(1, Ordering::SeqCst);
                    Message::assistant().with_text(format!("Summary of tool call #{}", n))
                } else {
                    // Main agent reply — return plain text so the loop exits
                    Message::assistant().with_text("Done processing.")
                };

                let usage = ProviderUsage::new(
                    "mock-model".to_string(),
                    Usage::new(Some(10), Some(5), Some(15)),
                );
                Ok(stream_from_single_message(message, usage))
            }

            fn get_model_config(&self) -> ModelConfig {
                ModelConfig::new("mock-model").unwrap()
            }

            fn get_name(&self) -> &str {
                "mock-summarization"
            }
        }

        /// Test that batch tool pair summarization preserves all summaries.
        ///
        /// Pre-populates a session with enough tool call/response pairs to trigger
        /// batch summarization, runs agent.reply(), then verifies:
        /// - All 10 summaries are present in the final conversation
        /// - The original tool pairs are marked invisible
        #[tokio::test]
        async fn test_batch_summarization_preserves_all_summaries() -> Result<()> {
            let agent = Agent::new();
            let session_manager = agent.config.session_manager.clone();
            let provider = Arc::new(SummarizationTestProvider::new());

            let session = session_manager
                .create_session(
                    PathBuf::from("."),
                    "summarization-test".to_string(),
                    SessionType::Hidden,
                    GooseMode::Auto,
                )
                .await?;

            agent.update_provider(provider.clone(), &session.id).await?;

            // Enough visible pairs force a history rewrite on the next reply.
            let initial_msg = Message::user().with_text("help me read some files");
            session_manager
                .add_message(&session.id, &initial_msg)
                .await?;

            let cutoff = permagent::context_mgmt::compute_tool_call_cutoff(
                provider.get_model_config().context_limit(),
                permagent::context_mgmt::DEFAULT_COMPACTION_THRESHOLD,
            );
            for i in 0..=cutoff + permagent::agents::observation_mask::FALLBACK_EXTRA_TOOL_CALLS {
                let call_id = format!("precall_{}", i);
                let req_msg = Message::assistant()
                    .with_tool_request(&call_id, Ok(CallToolRequestParams::new("read_file")))
                    .with_generated_id();
                session_manager.add_message(&session.id, &req_msg).await?;

                let resp_msg = Message::user()
                    .with_tool_response(
                        &call_id,
                        Ok(CallToolResult::success(vec![RawContent::text(format!(
                            "content of file {}",
                            i
                        ))
                        .no_annotation()])),
                    )
                    .with_generated_id();
                session_manager.add_message(&session.id, &resp_msg).await?;
            }

            // Send a user message to trigger the reply loop
            let user_message = Message::user().with_text("summarize what you found");

            let session_config = SessionConfig {
                id: session.id.clone(),
                schedule_id: None,
                max_turns: Some(1),
                retry_config: None,
            };

            let reply_stream = agent.reply(user_message, session_config, None).await?;
            tokio::pin!(reply_stream);

            // Drain the stream
            while let Some(event) = reply_stream.next().await {
                match event {
                    Ok(AgentEvent::Message(_)) => {}
                    Ok(_) => {}
                    Err(e) => return Err(e),
                }
            }

            // Load the final session and inspect the conversation
            let final_session = session_manager.get_session(&session.id, true).await?;
            let conversation = final_session
                .conversation
                .expect("Session should have a conversation");
            let messages = conversation.messages();

            // Count summaries: messages that are agent-visible, not user-visible,
            // and contain our summary text pattern
            let summaries: Vec<&Message> = messages
                .iter()
                .filter(|m| {
                    m.metadata.agent_visible
                        && !m.metadata.user_visible
                        && m.as_concat_text().starts_with("Summary of tool call #")
                })
                .collect();

            assert_eq!(
                summaries.len(),
                10,
                "Expected 10 summaries (one full batch), got {}. Summary texts: {:?}",
                summaries.len(),
                summaries
                    .iter()
                    .map(|m| m.as_concat_text())
                    .collect::<Vec<_>>()
            );

            assert_eq!(
                provider.summary_count.load(Ordering::SeqCst),
                summaries.len()
            );

            // Verify each summary is unique
            let summary_texts: std::collections::HashSet<String> =
                summaries.iter().map(|m| m.as_concat_text()).collect();
            assert_eq!(summary_texts.len(), 10, "All 10 summaries should be unique");

            // Count invisible tool pairs: original pairs that were summarized
            // should have agent_visible=false
            let invisible_tool_msgs: Vec<&Message> = messages
                .iter()
                .filter(|m| !m.metadata.agent_visible && (m.is_tool_call() || m.is_tool_response()))
                .collect();

            // Each summarized pair = 2 invisible messages (request + response)
            assert_eq!(
                invisible_tool_msgs.len(),
                20, // 10 pairs × 2 messages
                "Expected 20 invisible tool messages (10 summarized pairs), got {}",
                invisible_tool_msgs.len()
            );

            Ok(())
        }
    }

    #[cfg(test)]
    mod extension_manager_tests {
        use super::*;
        use permagent::agents::extension::ExtensionConfig;
        use permagent::agents::platform_extensions::{
            MANAGE_EXTENSIONS_TOOL_NAME, SEARCH_AVAILABLE_EXTENSIONS_TOOL_NAME,
        };
        use permagent::agents::AgentRunnerConfig;
        use permagent::config::permission::PermissionManager;
        use permagent::config::GooseMode;
        use permagent::session::SessionManager;

        async fn setup_agent_with_extension_manager() -> (Agent, String) {
            use permagent::session::session_manager::SessionType;

            // Add the TODO extension to the config so it can be discovered by search_available_extensions
            // Set it as disabled initially so tests can enable it
            let todo_extension_entry = ExtensionEntry {
                enabled: false,
                config: ExtensionConfig::Platform {
                    name: "todo".to_string(),
                    description:
                        "Enable a todo list for the agent so it can keep track of what it is doing"
                            .to_string(),
                    display_name: Some("Todo".to_string()),
                    bundled: Some(true),
                    available_tools: vec![],
                },
            };
            set_extension(todo_extension_entry);

            // Create agent with session_id from the start
            let temp_dir = tempfile::tempdir().unwrap();
            let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
            let config = AgentRunnerConfig::new(
                session_manager.clone(),
                PermissionManager::instance(),
                None,
                GooseMode::default(),
                false,
                GoosePlatform::GooseCli,
            );

            let agent = Agent::with_config(config);

            let session = session_manager
                .create_session(
                    std::path::PathBuf::from("."),
                    "Test Session".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await
                .expect("Failed to create session");
            let session_id = session.id;

            // Now add the extension manager platform extension
            let ext_config = ExtensionConfig::Platform {
                name: "extensionmanager".to_string(),
                description: "Extension Manager".to_string(),
                display_name: Some("Extension Manager".to_string()),
                bundled: Some(true),
                available_tools: vec![],
            };

            agent
                .add_extension(ext_config, &session_id)
                .await
                .expect("Failed to add extension manager");
            (agent, session_id)
        }

        #[tokio::test]
        async fn test_extension_manager_tools_available() {
            let (agent, session_id) = setup_agent_with_extension_manager().await;
            let tools = agent.list_tools(&session_id, None).await;

            // Note: Tool names are prefixed with the normalized extension name "extensionmanager"
            // not the display name "Extension Manager"
            let search_tool = tools.iter().find(|tool| {
                tool.name == format!("extensionmanager__{SEARCH_AVAILABLE_EXTENSIONS_TOOL_NAME}")
            });
            assert!(
                search_tool.is_some(),
                "search_available_extensions tool should be available"
            );

            let manage_tool = tools.iter().find(|tool| {
                tool.name == format!("extensionmanager__{MANAGE_EXTENSIONS_TOOL_NAME}")
            });
            assert!(
                manage_tool.is_some(),
                "manage_extensions tool should be available"
            );
        }
    }

    #[cfg(test)]
    mod streaming_persistence_tests {
        use super::*;
        use async_trait::async_trait;
        use permagent::agents::{AgentRunnerConfig, SessionConfig};
        use permagent::config::permission::PermissionManager;
        use permagent::config::GooseMode;
        use permagent::conversation::message::Message;
        use permagent::model::ModelConfig;
        use permagent::providers::base::{
            MessageStream, Provider, ProviderDef, ProviderMetadata, ProviderUsage, Usage,
        };
        use permagent::providers::errors::ProviderError;
        use permagent::session::session_manager::SessionType;
        use permagent::session::SessionManager;
        use rmcp::model::{CallToolRequestParams, Role, Tool};
        use rmcp::object;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio_util::sync::CancellationToken;

        struct MultiStepProvider {
            call_count: AtomicUsize,
            cancel_token: CancellationToken,
        }

        impl MultiStepProvider {
            fn new(cancel_token: CancellationToken) -> Self {
                Self {
                    call_count: AtomicUsize::new(0),
                    cancel_token,
                }
            }
        }

        impl ProviderDef for MultiStepProvider {
            type Provider = Self;

            fn metadata() -> ProviderMetadata {
                ProviderMetadata {
                    name: "multi-step-mock".to_string(),
                    display_name: "Multi-Step Mock".to_string(),
                    description: "Mock provider for streaming persistence tests".to_string(),
                    default_model: "mock-model".to_string(),
                    known_models: vec![],
                    model_doc_link: "".to_string(),
                    config_keys: vec![],
                    setup_steps: vec![],
                    model_selection_hint: None,
                }
            }

            fn from_env(
                _model: ModelConfig,
                _extensions: Vec<permagent::config::ExtensionConfig>,
            ) -> futures::future::BoxFuture<'static, anyhow::Result<Self>> {
                unimplemented!()
            }
        }

        #[async_trait]
        impl Provider for MultiStepProvider {
            fn cost_tier(&self) -> permagent::session::CostTier {
                permagent::session::CostTier::LocalFree
            }

            async fn stream(
                &self,
                _model_config: &ModelConfig,
                _session_id: &str,
                _system_prompt: &str,
                _messages: &[Message],
                _tools: &[Tool],
            ) -> Result<MessageStream, ProviderError> {
                let call = self.call_count.fetch_add(1, Ordering::SeqCst);
                let usage = ProviderUsage::new(
                    "mock-model".to_string(),
                    Usage::new(Some(10), Some(5), Some(15)),
                );

                match call {
                    0 => {
                        let tool_call = CallToolRequestParams::new("test_tool")
                            .with_arguments(object!({"param": "value"}));
                        let message =
                            Message::assistant().with_tool_request("call_1", Ok(tool_call));
                        let stream =
                            futures::stream::once(async move { Ok((Some(message), Some(usage))) });
                        Ok(Box::pin(stream))
                    }
                    1 => {
                        let msg_id = format!("msg_{}", uuid::Uuid::new_v4());
                        let tokens = vec!["Hello", " world", ", how", " are", " you?"];
                        let stream = futures::stream::iter(tokens.into_iter().enumerate().map(
                            move |(i, token)| {
                                let msg = Message::assistant()
                                    .with_text(token)
                                    .with_id(msg_id.clone());
                                let u = if i == 4 { Some(usage.clone()) } else { None };
                                Ok((Some(msg), u))
                            },
                        ));
                        Ok(Box::pin(stream))
                    }
                    _ => {
                        let cancel = self.cancel_token.clone();
                        let msg_id = format!("msg_{}", uuid::Uuid::new_v4());
                        let tokens = vec!["This ", "should ", "be ", "cancelled ", "soon."];
                        let stream = futures::stream::iter(tokens.into_iter().enumerate().map(
                            move |(i, token)| {
                                if i == 1 {
                                    cancel.cancel();
                                }
                                let msg = Message::assistant()
                                    .with_text(token)
                                    .with_id(msg_id.clone());
                                let u = if i == 4 { Some(usage.clone()) } else { None };
                                Ok((Some(msg), u))
                            },
                        ));
                        Ok(Box::pin(stream))
                    }
                }
            }

            fn get_model_config(&self) -> ModelConfig {
                ModelConfig::new("mock-model").unwrap()
            }

            fn get_name(&self) -> &str {
                "multi-step-mock"
            }
        }

        #[tokio::test]
        async fn test_streaming_text_not_persisted_per_token() -> Result<()> {
            let cancel_token = CancellationToken::new();
            let temp_dir = tempfile::tempdir()?;
            let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
            let config = AgentRunnerConfig::new(
                session_manager.clone(),
                PermissionManager::instance(),
                None,
                GooseMode::Auto,
                true, // disable session naming so it doesn't consume a provider call
                GoosePlatform::GooseCli,
            );
            let agent = Agent::with_config(config);
            let provider = Arc::new(MultiStepProvider::new(cancel_token.clone()));

            let session = session_manager
                .create_session(
                    PathBuf::default(),
                    "streaming-test".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await?;

            let session_id = session.id.clone();
            agent.update_provider(provider, &session_id).await?;

            // ── Single reply: tool call (call 0) → text stream (call 1) → cancelled text (call 2)
            // max_turns=3 allows all three provider calls within one reply().
            //   call 0: tool call → agent executes tool, loops
            //   call 1: 5 text deltas → no tools called, agent exits loop
            //   call 2: 5 text deltas, cancel token fired after 1st → agent interrupted
            //
            // Because call 1 ends the agent loop (no_tools_called=true → exit),
            // call 2 is NOT reached in the same reply. We issue a second reply()
            // with the cancel token so the provider triggers cancellation.
            let session_config = SessionConfig {
                id: session_id.clone(),
                schedule_id: None,
                max_turns: Some(2),
                retry_config: None,
            };

            let reply_stream = agent
                .reply(
                    Message::user().with_text("Do something then say hello"),
                    session_config,
                    None,
                )
                .await?;
            tokio::pin!(reply_stream);

            while let Some(event) = reply_stream.next().await {
                match event {
                    Ok(AgentEvent::Message(_)) => {}
                    Ok(_) => {}
                    Err(e) => return Err(e),
                }
            }

            // ── Check persisted state after reply 1 ─────────────────
            let reloaded = session_manager.get_session(&session_id, true).await?;
            let messages = reloaded
                .conversation
                .expect("should have conversation")
                .messages()
                .to_vec();

            let user_count = messages.iter().filter(|m| m.role == Role::User).count();
            let asst_count = messages
                .iter()
                .filter(|m| m.role == Role::Assistant)
                .count();

            // Expected: user(prompt) + assistant(tool-req) + user(tool-resp) + assistant(text)
            assert_eq!(
                user_count, 2,
                "Expected 2 user messages (prompt + tool response), got {user_count}",
            );
            assert_eq!(
                asst_count, 2,
                "Expected 2 assistant messages (tool request + text reply), got {asst_count} \
                 — streaming text deltas are being persisted as separate messages",
            );

            // ── Reply 2: text stream with provider-triggered cancellation (call 2)
            let session_config2 = SessionConfig {
                id: session_id.clone(),
                schedule_id: None,
                max_turns: Some(2),
                retry_config: None,
            };

            let reply_stream2 = agent
                .reply(
                    Message::user().with_text("Tell me more"),
                    session_config2,
                    Some(cancel_token),
                )
                .await?;
            tokio::pin!(reply_stream2);

            while let Some(event) = reply_stream2.next().await {
                match event {
                    Ok(_) => {}
                    Err(e) => return Err(e),
                }
            }

            // ── Check persisted state after cancellation ────────────
            let reloaded2 = session_manager.get_session(&session_id, true).await?;
            let messages2 = reloaded2
                .conversation
                .expect("should have conversation")
                .messages()
                .to_vec();

            let user_count2 = messages2.iter().filter(|m| m.role == Role::User).count();
            let asst_count2 = messages2
                .iter()
                .filter(|m| m.role == Role::Assistant)
                .count();

            // Reply 2 added 1 user message. The cancelled stream should
            // have persisted at most 1 (partial) assistant message.
            assert_eq!(
                user_count2, 3,
                "Expected 3 user messages (2 from reply 1 + follow-up), got {user_count2}",
            );
            assert!(
                asst_count2 <= 3,
                "Expected at most 3 assistant messages (2 from reply 1 + at most 1 partial \
                 from cancelled reply 2), got {asst_count2} \
                 — streaming deltas are leaking into persistence",
            );

            Ok(())
        }
    }

    /// A reasoning model's tool-calling turn, through the real reply loop: an
    /// OpenAI-compatible stream sends each reasoning delta and then the whole
    /// reasoning again on the tool-call message. The reasoning must be kept
    /// once per call and the parallel calls sent back as ONE assistant
    /// message; text that came with the calls must not be dropped.
    #[cfg(test)]
    mod reasoning_tool_call_tests {
        use super::*;
        use async_trait::async_trait;
        use permagent::agents::{AgentRunnerConfig, SessionConfig};
        use permagent::config::permission::PermissionManager;
        use permagent::config::GooseMode;
        use permagent::conversation::message::{Message, MessageContent};
        use permagent::model::ModelConfig;
        use permagent::providers::base::{MessageStream, Provider, ProviderUsage, Usage};
        use permagent::providers::errors::ProviderError;
        use permagent::providers::formats::openai::{format_messages_with_echo, ReasoningEcho};
        use permagent::providers::utils::ImageFormat;
        use permagent::session::session_manager::SessionType;
        use permagent::session::SessionManager;
        use rmcp::model::{CallToolRequestParams, Tool};
        use rmcp::object;
        use serde_json::Value;
        use std::path::PathBuf;
        use std::sync::Mutex;

        const STREAM_ID: &str = "chatcmpl-reasoning-turn";
        const REASONING: &str = "Let me check.";
        const PREAMBLE: &str = "I'll read both files.";

        type Frame = Result<(Option<Message>, Option<ProviderUsage>), ProviderError>;

        /// Answers the first request with `first_reply`, one frame at a time,
        /// and every request after the tools ran with a short text, recording
        /// what each of those carried.
        struct ReasoningToolProvider {
            first_reply: Vec<Message>,
            later_requests: Mutex<Vec<Vec<Message>>>,
        }

        #[async_trait]
        impl Provider for ReasoningToolProvider {
            fn cost_tier(&self) -> permagent::session::CostTier {
                permagent::session::CostTier::LocalFree
            }

            async fn stream(
                &self,
                _model_config: &ModelConfig,
                _session_id: &str,
                _system_prompt: &str,
                messages: &[Message],
                _tools: &[Tool],
            ) -> Result<MessageStream, ProviderError> {
                let usage = ProviderUsage::new(
                    "mock-model".to_string(),
                    Usage::new(Some(10), Some(5), Some(15)),
                );
                let tools_ran = messages.iter().any(|message| {
                    message
                        .content
                        .iter()
                        .any(|content| matches!(content, MessageContent::ToolResponse(_)))
                });
                if !tools_ran {
                    let last = self.first_reply.len().saturating_sub(1);
                    let frames: Vec<Frame> = self
                        .first_reply
                        .iter()
                        .cloned()
                        .enumerate()
                        .map(|(index, message)| {
                            let usage = if index == last {
                                Some(usage.clone())
                            } else {
                                None
                            };
                            Ok((Some(message), usage))
                        })
                        .collect();
                    return Ok(Box::pin(futures::stream::iter(frames)));
                }
                self.later_requests.lock().unwrap().push(messages.to_vec());
                let reply = Message::assistant().with_text("Both files read.");
                Ok(Box::pin(futures::stream::once(async move {
                    Ok((Some(reply), Some(usage)))
                })))
            }

            fn get_model_config(&self) -> ModelConfig {
                ModelConfig::new("mock-model").unwrap()
            }

            fn get_name(&self) -> &str {
                "reasoning-tool-mock"
            }
        }

        fn frame(content: Vec<MessageContent>) -> Message {
            let mut message = Message::assistant().with_id(STREAM_ID);
            message.content = content;
            message
        }

        fn call(id: &str, param: &str) -> MessageContent {
            MessageContent::tool_request(
                id,
                Ok(CallToolRequestParams::new("test_tool")
                    .with_arguments(object!({ "param": param }))),
            )
        }

        /// One reply whose first model call answers with `first_reply`.
        /// Returns what the session persisted and what the model was sent
        /// once the tools had run.
        async fn run_turn(first_reply: Vec<Message>) -> Result<(Vec<Message>, Vec<Message>)> {
            let temp_dir = tempfile::tempdir()?;
            let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
            let config = AgentRunnerConfig::new(
                session_manager.clone(),
                PermissionManager::instance(),
                None,
                GooseMode::Auto,
                true, // no session naming, so no extra provider call
                GoosePlatform::GooseCli,
            );
            let agent = Agent::with_config(config);
            let provider = Arc::new(ReasoningToolProvider {
                first_reply,
                later_requests: Mutex::new(Vec::new()),
            });
            let session = session_manager
                .create_session(
                    PathBuf::default(),
                    "reasoning-tool-turn".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await?;
            agent.update_provider(provider.clone(), &session.id).await?;

            let session_config = SessionConfig {
                id: session.id.clone(),
                schedule_id: None,
                max_turns: Some(3),
                retry_config: None,
            };
            let reply_stream = agent
                .reply(
                    Message::user().with_text("Read a.rs and b.rs"),
                    session_config,
                    None,
                )
                .await?;
            tokio::pin!(reply_stream);
            while let Some(event) = reply_stream.next().await {
                event?;
            }

            let persisted = session_manager
                .get_session(&session.id, true)
                .await?
                .conversation
                .expect("the session should have a conversation")
                .messages()
                .to_vec();
            let sent_next = provider
                .later_requests
                .lock()
                .unwrap()
                .first()
                .cloned()
                .expect("the model should be called again once the tools ran");
            Ok((persisted, sent_next))
        }

        fn carrying<'a>(messages: &'a [Message], call_id: &str) -> &'a Message {
            messages
                .iter()
                .find(|message| {
                    message.content.iter().any(|content| {
                        matches!(content, MessageContent::ToolRequest(request) if request.id == call_id)
                    })
                })
                .unwrap_or_else(|| panic!("no message carries {call_id}: {messages:?}"))
        }

        fn thinking_of(message: &Message) -> Vec<String> {
            message
                .content
                .iter()
                .filter_map(MessageContent::as_thinking)
                .map(|thinking| thinking.thinking.clone())
                .collect()
        }

        /// The assistant messages with tool calls an OpenAI-compatible request
        /// carries, with DeepSeek's always-echo policy.
        fn tool_call_assistants(messages: &[Message]) -> Vec<Value> {
            format_messages_with_echo(messages, &ImageFormat::OpenAi, ReasoningEcho::Always)
                .into_iter()
                .filter(|message| {
                    message["role"] == "assistant" && message.get("tool_calls").is_some()
                })
                .collect()
        }

        #[tokio::test]
        async fn streamed_reasoning_is_kept_once_and_the_calls_go_back_together() -> Result<()> {
            let (persisted, sent_next) = run_turn(vec![
                frame(vec![MessageContent::thinking("Let me ", "")]),
                frame(vec![MessageContent::thinking("check.", "")]),
                frame(vec![
                    MessageContent::thinking(REASONING, ""),
                    call("call_1", "a"),
                    call("call_2", "b"),
                ]),
            ])
            .await?;

            for messages in [&persisted, &sent_next] {
                assert_eq!(
                    thinking_of(carrying(messages, "call_1")),
                    vec![REASONING],
                    "{messages:?}"
                );
                assert_eq!(
                    thinking_of(carrying(messages, "call_2")),
                    vec![REASONING],
                    "{messages:?}"
                );
            }
            let wire = tool_call_assistants(&sent_next);
            assert_eq!(
                wire.len(),
                1,
                "both calls in one assistant message: {wire:?}"
            );
            assert_eq!(wire[0]["tool_calls"].as_array().map(Vec::len), Some(2));
            assert_eq!(wire[0]["reasoning_content"], REASONING);
            Ok(())
        }

        #[tokio::test]
        async fn non_streamed_reasoning_is_kept_once_and_the_calls_go_back_together() -> Result<()>
        {
            let (persisted, sent_next) = run_turn(vec![frame(vec![
                MessageContent::thinking(REASONING, ""),
                call("call_1", "a"),
                call("call_2", "b"),
            ])])
            .await?;

            for messages in [&persisted, &sent_next] {
                assert_eq!(
                    thinking_of(carrying(messages, "call_1")),
                    vec![REASONING],
                    "{messages:?}"
                );
            }
            let wire = tool_call_assistants(&sent_next);
            assert_eq!(
                wire.len(),
                1,
                "both calls in one assistant message: {wire:?}"
            );
            assert_eq!(wire[0]["tool_calls"].as_array().map(Vec::len), Some(2));
            assert_eq!(wire[0]["reasoning_content"], REASONING);
            Ok(())
        }

        #[tokio::test]
        async fn text_that_came_with_the_tool_calls_is_kept() -> Result<()> {
            let (persisted, sent_next) = run_turn(vec![frame(vec![
                MessageContent::thinking(REASONING, ""),
                MessageContent::text(PREAMBLE),
                call("call_1", "a"),
                call("call_2", "b"),
            ])])
            .await?;

            assert_eq!(carrying(&persisted, "call_1").as_concat_text(), PREAMBLE);
            let wire = tool_call_assistants(&sent_next);
            assert_eq!(wire.len(), 1, "the text must not split the calls: {wire:?}");
            assert_eq!(wire[0]["content"], PREAMBLE);
            assert_eq!(wire[0]["tool_calls"].as_array().map(Vec::len), Some(2));
            Ok(())
        }
    }
}

/// Test binaries and examples never act on real machine state (launchd,
/// LaunchAgent plists, the user's trading bot): see
/// `permagent::config::base::real_side_effects_forbidden`.
#[ctor::ctor(unsafe)]
fn forbid_real_side_effects_in_this_binary() {
    permagent::config::base::forbid_real_side_effects();
}
