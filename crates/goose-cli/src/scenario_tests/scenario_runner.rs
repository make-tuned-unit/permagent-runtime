use dotenvy::dotenv;
use permagent::conversation::Conversation;

use crate::scenario_tests::message_generator::MessageGenerator;
use crate::scenario_tests::mock_client::weather_client;
use crate::scenario_tests::provider_configs::{get_provider_configs, ProviderConfig};
use crate::session::CliSession;
use anyhow::Result;
use permagent::agents::{Agent, AgentRunnerConfig, GoosePlatform};
use permagent::config::permission::PermissionManager;
use permagent::config::GooseMode;
use permagent::cost_router::role_map::{
    compaction_pin, RoleModel, COMPACTION_MODEL_KEY, COMPACTION_PROVIDER_KEY,
};
use permagent::model::ModelConfig;
use permagent::providers::{base::Provider, create, testprovider::TestProvider};
use permagent::session::session_manager::SessionType;
use permagent::session::SessionManager;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub const SCENARIO_TESTS_DIR: &str = "src/scenario_tests";

/// Set to `1` or `true` to let a scenario that has no recording call the real
/// provider and save the answers as its recording.
const RECORD_ENV: &str = "PERMAGENT_SCENARIO_RECORD";

/// Recording can spend money and writes into the source tree, so nothing but an
/// explicit `1` or `true` turns it on.
fn recording_opted_in(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

/// Where a run finds its recordings, and what the environment decides about it.
///
/// The two lookups are asked again before every replay: recording a missing
/// provider loads `.env`, which can change the answer for the replays after it.
struct RunSettings {
    recordings_dir: PathBuf,
    only_provider: Option<String>,
    may_record: bool,
    compaction_pin: Box<dyn Fn() -> Result<Option<RoleModel>, String>>,
    interprets_tools: Box<dyn Fn(&TestProvider) -> bool>,
}

/// Whether the agent will run tool interpretation on this replay. It reads the
/// same field of the same provider's model config.
fn interprets_tools(replay: &TestProvider) -> bool {
    replay.get_model_config().toolshim
}

/// A replay never asks a live model anything. With tool interpretation on, the
/// agent sends each text answer that calls no tool to Ollama.
fn refuse_tool_interpretation(enabled: bool) -> Result<()> {
    if !enabled {
        return Ok(());
    }
    Err(anyhow::anyhow!(
        "The scenario was not run: tool interpretation is on, and a replay never sends its \
         recorded answers to Ollama. Unset GOOSE_TOOLSHIM."
    ))
}

/// A replay never builds a second provider. A compaction role pin names one, and
/// the agent would send it a real request if it compacted. An `Err` is a pin
/// that is half set or cannot be enforced, never an absent one, so it refuses
/// the replay too.
fn refuse_second_provider(compaction_pin: &Result<Option<RoleModel>, String>) -> Result<()> {
    let found = match compaction_pin {
        Ok(None) => return Ok(()),
        Ok(Some(pin)) => format!(
            "the compaction role is pinned to {}/{}",
            pin.provider, pin.model
        ),
        Err(reason) => format!("the compaction role pin is unusable ({reason})"),
    };
    Err(anyhow::anyhow!(
        "The scenario was not run: {found}, and a replay never builds a second provider. \
         Unset {COMPACTION_PROVIDER_KEY} and {COMPACTION_MODEL_KEY}."
    ))
}

/// Whether there is a recording at `file_path`. `Path::exists` also says no when
/// the lookup fails and for a dangling symlink, and a recording run would then
/// write over whatever is there.
fn recording_exists(file_path: &str) -> Result<bool> {
    let path = Path::new(file_path);
    let exists = path.try_exists().map_err(|e| {
        anyhow::anyhow!("Cannot tell whether the recording {file_path} exists: {e}")
    })?;
    if !exists && path.is_symlink() {
        return Err(anyhow::anyhow!(
            "The recording {file_path} is a symlink to a file that does not exist"
        ));
    }
    Ok(exists)
}

/// Saves what a recording run heard, unless a recording turned up meanwhile. The
/// check and the write are separate steps, so two runs that finish at the same
/// moment can still race; the gap is the time it takes to serialize the answers.
fn save_recording(provider: Arc<TestProvider>, file_path: &str) -> Result<()> {
    if recording_exists(file_path)? {
        return Err(anyhow::anyhow!(
            "A recording appeared at {file_path} while this run was recording. It was left in \
             place and the answers from this run were not saved."
        ));
    }
    Arc::try_unwrap(provider)
        .map_err(|_| anyhow::anyhow!("Failed to unwrap provider for recording"))?
        .finish_recording()
}

#[derive(Debug, Clone)]
pub struct ScenarioResult {
    pub messages: Conversation,
    pub error: Option<String>,
}

impl ScenarioResult {
    pub fn message_contents(&self) -> Vec<String> {
        self.messages
            .iter()
            .flat_map(|msg| &msg.content)
            .map(|content| content.as_text().unwrap_or("").to_string())
            .collect()
    }

    pub fn last_message(&self) -> Result<String, anyhow::Error> {
        let message_contents = self.message_contents();
        message_contents
            .last()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No messages found in scenario result"))
    }
}

/// Runs a scenario against the checked-in recordings. The variables that pick the
/// provider and allow recording are read here, once. The compaction role pin and
/// tool interpretation are passed down as lookups (see `RunSettings`).
///
/// This hands back the inner future instead of awaiting it: another `async`
/// layer would put one more large poll frame on libtest's 2 MiB stacks.
pub fn run_scenario<'a, F>(
    test_name: &'a str,
    message_generator: MessageGenerator<'a>,
    providers_to_skip: Option<&'a [&'a str]>,
    validator: F,
) -> impl Future<Output = Result<()>> + 'a
where
    F: Fn(&ScenarioResult) -> Result<()> + Send + Sync + 'static,
{
    let settings = RunSettings {
        recordings_dir: Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(SCENARIO_TESTS_DIR)
            .join("recordings"),
        only_provider: std::env::var("GOOSE_TEST_PROVIDER").ok(),
        may_record: recording_opted_in(std::env::var(RECORD_ENV).ok().as_deref()),
        compaction_pin: Box::new(compaction_pin),
        interprets_tools: Box::new(interprets_tools),
    };
    run_scenario_in(
        settings,
        test_name,
        message_generator,
        providers_to_skip,
        validator,
    )
}

async fn run_scenario_in<F>(
    settings: RunSettings,
    test_name: &str,
    message_generator: MessageGenerator<'_>,
    providers_to_skip: Option<&[&str]>,
    validator: F,
) -> Result<()>
where
    F: Fn(&ScenarioResult) -> Result<()> + Send + Sync + 'static,
{
    let excluded_providers: HashSet<_> = providers_to_skip
        .into_iter()
        .flatten()
        .map(|name| name.to_lowercase())
        .collect();

    if let Some(only_provider) = &settings.only_provider {
        let active_providers = get_provider_configs();
        let config = active_providers
            .iter()
            .find(|c| c.name.to_lowercase() == only_provider.to_lowercase())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Provider '{}' not found. Available: {}",
                    only_provider,
                    get_provider_configs()
                        .iter()
                        .map(|c| c.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;

        if excluded_providers.contains(&config.name.to_lowercase()) {
            println!(
                "Skipping test '{}' for provider: {} - it is on this scenario's skip list, \
                 which GOOSE_TEST_PROVIDER does not override",
                test_name, config.name
            );
            return Ok(());
        }

        println!("Running test '{}' for provider: {}", test_name, config.name);
        run_provider_scenario_with_validation(
            &settings,
            config,
            test_name,
            &message_generator,
            &validator,
        )
        .await?;
        return Ok(());
    }

    let all_configs = get_provider_configs();

    let all_config_len = all_configs.len();

    let configs_to_test: Vec<_> = all_configs
        .into_iter()
        .filter(|c| !excluded_providers.contains(&c.name.to_lowercase()))
        .collect();

    if let Some(to_skip) = providers_to_skip {
        if configs_to_test.len() != all_config_len - to_skip.len() {
            return Err(anyhow::anyhow!("Some providers in skip list don't exist"));
        }
    }

    let mut failures = Vec::new();

    for config in configs_to_test {
        match run_provider_scenario_with_validation(
            &settings,
            config,
            test_name,
            &message_generator,
            &validator,
        )
        .await
        {
            Ok(_) => println!("✅ {} - {}", test_name, config.name),
            Err(e) => {
                println!("❌ {} - {} FAILED: {}", test_name, config.name, e);
                failures.push((config.name, e));
            }
        }
    }

    if !failures.is_empty() {
        println!("\n=== Test Failures for {} ===", test_name);
        for (provider, error) in &failures {
            println!("❌ {}: {}", provider, error);
        }
        return Err(anyhow::anyhow!(
            "Test '{}' failed for {} provider(s)",
            test_name,
            failures.len()
        ));
    }

    Ok(())
}

async fn run_provider_scenario_with_validation<F>(
    settings: &RunSettings,
    config: &ProviderConfig,
    test_name: &str,
    message_generator: &MessageGenerator<'_>,
    validator: &F,
) -> Result<()>
where
    F: Fn(&ScenarioResult) -> Result<()>,
{
    use permagent::config::ExtensionConfig;

    permagent::agents::moim::SKIP.with(|f| f.set(true));

    let factory_name = config.name.to_lowercase();
    let file_path = format!(
        "{}/{}/{}.json",
        settings.recordings_dir.display(),
        factory_name,
        test_name
    );

    let replay_mode = recording_exists(&file_path)?;
    let (provider_arc, provider_for_saving, original_env) = if replay_mode {
        match TestProvider::new_replaying(&file_path) {
            Ok(test_provider) => {
                refuse_second_provider(&(settings.compaction_pin)())?;
                refuse_tool_interpretation((settings.interprets_tools)(&test_provider))?;
                (Arc::new(test_provider), None, None)
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "Test replay failed for '{}' ({}): cannot read the recording {}: {}. \
                     The file was left in place.",
                    test_name,
                    factory_name,
                    file_path,
                    e
                ));
            }
        }
    } else {
        if !settings.may_record {
            return Err(anyhow::anyhow!(
                "Recording missing for '{}' ({}): {} does not exist. Did you forget to add it to \
                 the repository? To record it from the real provider, set {}=1 and run the test \
                 again (not on CI).",
                test_name,
                factory_name,
                file_path,
                RECORD_ENV
            ));
        }

        if std::env::var("GITHUB_ACTIONS").is_ok() {
            panic!(
                "Test recording is not supported on CI. \
            Did you forget to add the file {} to the repository and were expecting that to replay?",
                file_path
            );
        }

        if let Ok(path) = dotenv() {
            println!("Loaded environment from {:?}", path);
        }

        let original_env = setup_environment(config)?;

        let inner_provider = create(
            &factory_name,
            ModelConfig::new(config.model_name)?.with_canonical_limits(&factory_name),
            Vec::new(),
        )
        .await?;

        std::fs::create_dir_all(settings.recordings_dir.join(&factory_name))?;
        let test_provider = Arc::new(TestProvider::new_recording(inner_provider, &file_path));
        (
            test_provider.clone(),
            Some(test_provider),
            Some(original_env),
        )
    };

    let messages = vec![message_generator(&*provider_arc)];

    let mock_client = weather_client();

    let temp_dir = TempDir::new()?;
    let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
    let permission_manager = Arc::new(PermissionManager::new(temp_dir.path().to_path_buf()));
    let agent_config = AgentRunnerConfig::new(
        session_manager,
        permission_manager,
        None,
        GooseMode::Auto,
        true,
        GoosePlatform::GooseCli,
    );
    let agent = Agent::with_config(agent_config);
    agent
        .extension_manager
        .add_client(
            "weather_extension".to_string(),
            ExtensionConfig::Builtin {
                name: "".to_string(),
                display_name: None,
                description: "".to_string(),
                timeout: None,
                bundled: None,
                available_tools: vec![],
            },
            Arc::new(mock_client),
            None,
            None,
        )
        .await;

    let session = agent
        .config
        .session_manager
        .create_session(
            PathBuf::default(),
            "scenario-runner".to_string(),
            SessionType::Hidden,
            GooseMode::default(),
        )
        .await?;
    // The progress monitor denies every tool call in a session whose spend it
    // cannot read, and spend is read per durable budget task. Agent::reply
    // mints that task only for interactive session types, and a child
    // inherits its parent's, so this top-level Hidden session would have
    // none. Without it every replayed tool call came back as "Budget state
    // unavailable; refusing tool execution", which no recording contains.
    agent
        .config
        .session_manager
        .begin_budget_task(&session.id)
        .await?;

    agent
        .update_provider(
            provider_arc as Arc<dyn permagent::providers::base::Provider>,
            &session.id,
        )
        .await?;

    let mut cli_session = CliSession::new(
        agent,
        session.id,
        false,
        None,
        None,
        None,
        None,
        "text".to_string(),
        false,
    )
    .await;

    let mut error = None;
    for message in &messages {
        if let Err(e) = cli_session
            .process_message(message.clone(), CancellationToken::default(), false)
            .await
        {
            error = Some(e.to_string());
            break;
        }
    }
    let updated_messages = cli_session.message_history();

    if let Some(ref err_msg) = error {
        if err_msg.contains("No recorded response found") {
            return Err(anyhow::anyhow!(
                "Test replay failed for '{}' ({}) - the recording {} lacks this interaction: {}. \
                 The file was left in place.",
                test_name,
                factory_name,
                file_path,
                err_msg
            ));
        }
    }

    let result = ScenarioResult {
        messages: updated_messages,
        error,
    };

    validator(&result)?;

    drop(cli_session);

    if let Some(provider) = provider_for_saving {
        if result.error.is_none() {
            save_recording(provider, &file_path)?;
        }
    }

    if let Some(env) = original_env {
        restore_environment(config, &env);
    }

    Ok(())
}

fn setup_environment(config: &ProviderConfig) -> Result<HashMap<&'static str, String>> {
    let mut original_env = HashMap::new();

    for &var in config.required_env_vars {
        if let Ok(val) = std::env::var(var) {
            original_env.insert(var, val);
        }
    }

    if let Some(mods) = &config.env_modifications {
        for &var in mods.keys() {
            if let Ok(val) = std::env::var(var) {
                original_env.insert(var, val);
            }
        }
    }

    if let Some(mods) = &config.env_modifications {
        for (&var, value) in mods.iter() {
            match value {
                Some(val) => std::env::set_var(var, val),
                None => std::env::remove_var(var),
            }
        }
    }

    let missing_vars = config
        .required_env_vars
        .iter()
        .any(|var| std::env::var(var).is_err());

    if missing_vars {
        println!(
            "Skipping {} scenario - credentials not configured",
            config.name
        );
        return Err(anyhow::anyhow!("Missing required environment variables"));
    }

    Ok(original_env)
}

fn restore_environment(config: &ProviderConfig, original_env: &HashMap<&'static str, String>) {
    for (&var, value) in original_env.iter() {
        std::env::set_var(var, value);
    }
    if let Some(mods) = &config.env_modifications {
        for &var in mods.keys() {
            if !original_env.contains_key(var) {
                std::env::remove_var(var);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario_tests::message_generator::text;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn accept_any(_: &ScenarioResult) -> Result<()> {
        Ok(())
    }

    /// One named provider, no permission to record, no role pin and no tool
    /// interpretation. These are passed in, never set in the environment, which
    /// the scenario tests read in parallel.
    fn replay_only(recordings: &TempDir, provider: &str) -> RunSettings {
        RunSettings {
            recordings_dir: recordings.path().to_path_buf(),
            only_provider: Some(provider.to_string()),
            may_record: false,
            compaction_pin: Box::new(|| Ok(None)),
            interprets_tools: Box::new(|_: &TestProvider| false),
        }
    }

    fn some_pin() -> RoleModel {
        RoleModel {
            provider: "some-provider".to_string(),
            model: "some-model".to_string(),
        }
    }

    fn replay<'a>(
        recordings: &TempDir,
        provider: &str,
        test_name: &'a str,
        providers_to_skip: Option<&'a [&'a str]>,
    ) -> impl Future<Output = Result<()>> + 'a {
        run_scenario_in(
            replay_only(recordings, provider),
            test_name,
            text("hello"),
            providers_to_skip,
            accept_any,
        )
    }

    #[test]
    fn only_an_explicit_one_or_true_opts_in_to_recording() {
        for raw in [None, Some(""), Some("0"), Some("false"), Some("yes")] {
            assert!(!recording_opted_in(raw), "{raw:?} must replay");
        }
        for raw in [Some(" 1 "), Some("TRUE")] {
            assert!(recording_opted_in(raw), "{raw:?} must record");
        }
    }

    #[test]
    fn a_compaction_pin_refuses_the_replay_and_no_pin_does_not() {
        assert!(refuse_second_provider(&Ok(None)).is_ok());

        for (pin, detail) in [
            (Ok(Some(some_pin())), "some-provider/some-model"),
            (Err("half set".to_string()), "half set"),
        ] {
            let error = refuse_second_provider(&pin).unwrap_err().to_string();
            for part in [
                "was not run",
                detail,
                "PERMAGENT_ROLE_COMPACTION_PROVIDER",
                "PERMAGENT_ROLE_COMPACTION_MODEL",
            ] {
                assert!(error.contains(part), "missing {part:?}: {error}");
            }
        }
    }

    /// The runner asks before it builds the agent. An empty recording parses,
    /// so nothing else here would stop the run.
    #[tokio::test]
    async fn a_pinned_compaction_role_stops_a_replay_before_the_agent_runs() {
        let recordings = TempDir::new().unwrap();
        std::fs::create_dir(recordings.path().join("openai")).unwrap();
        std::fs::write(recordings.path().join("openai").join("pinned.json"), "{}").unwrap();

        let error = run_scenario_in(
            RunSettings {
                compaction_pin: Box::new(|| Ok(Some(some_pin()))),
                ..replay_only(&recordings, "openai")
            },
            "pinned",
            text("hello"),
            None,
            accept_any,
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("a second provider"), "{error}");
    }

    #[test]
    fn tool_interpretation_refuses_the_replay_and_without_it_nothing_does() {
        assert!(refuse_tool_interpretation(false).is_ok());

        let error = refuse_tool_interpretation(true).unwrap_err().to_string();
        for part in ["was not run", "GOOSE_TOOLSHIM"] {
            assert!(error.contains(part), "missing {part:?}: {error}");
        }
    }

    #[tokio::test]
    async fn tool_interpretation_stops_a_replay_before_the_agent_runs() {
        let recordings = TempDir::new().unwrap();
        std::fs::create_dir(recordings.path().join("openai")).unwrap();
        std::fs::write(recordings.path().join("openai").join("shimmed.json"), "{}").unwrap();

        let error = run_scenario_in(
            RunSettings {
                interprets_tools: Box::new(|_: &TestProvider| true),
                ..replay_only(&recordings, "openai")
            },
            "shimmed",
            text("hello"),
            None,
            accept_any,
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("GOOSE_TOOLSHIM"), "{error}");
    }

    /// A pin that shows up after one replay must refuse the next. The first
    /// replay finds no pin and gets as far as the tool interpretation check,
    /// which stops it so that no agent runs here. The second must not get there.
    #[tokio::test]
    async fn the_pin_is_looked_up_again_for_every_replay() {
        let recordings = TempDir::new().unwrap();
        for provider in ["openai", "anthropic"] {
            std::fs::create_dir(recordings.path().join(provider)).unwrap();
            std::fs::write(recordings.path().join(provider).join("late.json"), "{}").unwrap();
        }
        let pin_lookups = Arc::new(AtomicUsize::new(0));
        let past_the_pin = Arc::new(AtomicUsize::new(0));
        let (count_lookup, count_past) = (pin_lookups.clone(), past_the_pin.clone());

        let error = run_scenario_in(
            RunSettings {
                only_provider: None,
                compaction_pin: Box::new(move || {
                    let earlier = count_lookup.fetch_add(1, Ordering::SeqCst);
                    Ok((earlier > 0).then(some_pin))
                }),
                interprets_tools: Box::new(move |_: &TestProvider| {
                    count_past.fetch_add(1, Ordering::SeqCst);
                    true
                }),
                ..replay_only(&recordings, "openai")
            },
            "late",
            text("hello"),
            Some(&["azure_openai", "google", "groq"]),
            accept_any,
        )
        .await
        .unwrap_err()
        .to_string();

        assert_eq!(pin_lookups.load(Ordering::SeqCst), 2, "one per replay");
        assert_eq!(
            past_the_pin.load(Ordering::SeqCst),
            1,
            "only the first replay may pass the pin check"
        );
        assert!(error.contains("failed for 2 provider(s)"), "{error}");
    }

    /// The recordings are git-tracked fixtures. One that no longer parses used
    /// to be deleted, so a single change to how a message is serialized would
    /// have removed all of them in one run.
    #[tokio::test]
    async fn a_corrupt_recording_is_reported_not_deleted() {
        let recordings = TempDir::new().unwrap();
        let file = recordings.path().join("openai").join("corrupt.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "not json").unwrap();

        let error = replay(&recordings, "openai", "corrupt", None)
            .await
            .unwrap_err()
            .to_string();

        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "not json",
            "the recording must be left as it was"
        );
        assert!(
            error.contains(&file.display().to_string()) && error.contains("left in place"),
            "the error must name the file and say it was kept: {error}"
        );
    }

    /// The refusal comes before the `.env`, the keys and the provider are
    /// touched, and before `GITHUB_ACTIONS` is read.
    #[tokio::test]
    async fn a_missing_recording_without_the_opt_in_builds_no_provider() {
        let recordings = TempDir::new().unwrap();

        let error = replay(&recordings, "openai", "never_recorded", None)
            .await
            .unwrap_err()
            .to_string();

        let file = recordings.path().join("openai").join("never_recorded.json");
        assert!(
            error.contains("Recording missing")
                && error.contains(&file.display().to_string())
                && error.contains(RECORD_ENV),
            "the error must name the missing file and the opt-in: {error}"
        );
        assert_eq!(
            std::fs::read_dir(recordings.path()).unwrap().count(),
            0,
            "replay must not write into the recordings folder"
        );
    }

    /// The provider's folder is a file here, so looking up a recording below it
    /// fails. Read as "missing", that would let a recording run go ahead.
    #[tokio::test]
    async fn a_failed_lookup_is_reported_not_taken_for_missing() {
        let recordings = TempDir::new().unwrap();
        std::fs::write(recordings.path().join("openai"), "not a folder").unwrap();

        let error = replay(&recordings, "openai", "unreachable", None)
            .await
            .unwrap_err()
            .to_string();

        let file = recordings.path().join("openai").join("unreachable.json");
        assert!(
            error.contains("Cannot tell whether") && error.contains(&file.display().to_string()),
            "the error must name the file it could not look up: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_not_a_missing_recording() {
        let recordings = TempDir::new().unwrap();
        let link = recordings.path().join("moved.json");
        std::os::unix::fs::symlink(recordings.path().join("gone.json"), &link).unwrap();

        let error = recording_exists(link.to_str().unwrap())
            .unwrap_err()
            .to_string();

        assert!(
            error.contains(link.to_str().unwrap()) && error.contains("symlink"),
            "the error must name the link: {error}"
        );
    }

    /// Two runs can both start with no recording. This provider is recording, so
    /// an unchecked save would write its (empty) answers over the other run's
    /// file. It wraps a replaying one, which needs no real provider.
    #[test]
    fn a_recording_that_appears_during_the_run_is_not_replaced() {
        let recordings = TempDir::new().unwrap();
        let file = recordings.path().join("raced.json");
        let file_path = file.to_str().unwrap();
        let inner = TestProvider::new_replaying(file_path).unwrap();
        let provider = TestProvider::new_recording(Arc::new(inner), file_path);
        std::fs::write(&file, "saved by the other run").unwrap();

        let saved = save_recording(Arc::new(provider), file_path);

        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "saved by the other run"
        );
        let error = saved.unwrap_err().to_string();
        assert!(
            error.contains(file_path) && error.contains("left in place"),
            "the error must name the file and say it was kept: {error}"
        );
    }

    /// The folder is empty, so running the provider would be an error and `Ok`
    /// means it was skipped.
    #[tokio::test]
    async fn a_named_provider_the_scenario_skips_stays_skipped() {
        let recordings = TempDir::new().unwrap();

        replay(&recordings, "google", "weather_tool", Some(&["Google"]))
            .await
            .expect("a provider on the skip list is skipped even when it is named");
    }
}
