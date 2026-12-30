use crate::agents::{Agent, AgentRunnerConfig, GoosePlatform};
use crate::config::paths::Paths;
use crate::config::permission::PermissionManager;
use crate::config::{Config, GooseMode};
use crate::scheduler::Scheduler;
use crate::scheduler_trait::SchedulerTrait;
use crate::session::SessionManager;
use anyhow::Result;
use lru::LruCache;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;
use tokio::sync::{OnceCell, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

const DEFAULT_MAX_SESSION: usize = 100;

static AGENT_MANAGER: OnceCell<Arc<AgentManager>> = OnceCell::const_new();

pub struct AgentManager {
    sessions: Arc<RwLock<LruCache<String, Arc<Agent>>>>,
    scheduler: Arc<dyn SchedulerTrait>,
    session_manager: Arc<SessionManager>,
    default_provider: Arc<RwLock<Option<Arc<dyn crate::providers::base::Provider>>>>,
    default_mode: GooseMode,
    cancel_tokens: Arc<RwLock<HashMap<String, CancellationToken>>>,
    persona: tokio::sync::RwLock<Option<crate::config::agent_identity::SharedPersona>>,
    /// Configured session cap. The LruCache capacity normally equals this, but
    /// is temporarily grown when every cached agent has a live turn (see
    /// [`Self::evict_for_capacity`]) — so keep the configured value separately.
    max_sessions: usize,
}

impl AgentManager {
    pub async fn new(
        session_manager: Arc<SessionManager>,
        schedule_file_path: std::path::PathBuf,
        max_sessions: Option<usize>,
        default_mode: GooseMode,
    ) -> Result<Self> {
        let scheduler = Scheduler::new(schedule_file_path, session_manager.clone()).await?;

        let capacity = NonZeroUsize::new(max_sessions.unwrap_or(DEFAULT_MAX_SESSION))
            .unwrap_or_else(|| NonZeroUsize::new(100).unwrap());

        let manager = Self {
            sessions: Arc::new(RwLock::new(LruCache::new(capacity))),
            scheduler,
            session_manager,
            default_provider: Arc::new(RwLock::new(None)),
            default_mode,
            cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
            persona: tokio::sync::RwLock::new(None),
            max_sessions: capacity.get(),
        };

        Ok(manager)
    }

    pub async fn instance() -> Result<Arc<Self>> {
        AGENT_MANAGER
            .get_or_try_init(|| async {
                let config = Config::global();
                let max_sessions = config
                    .get_goose_max_active_agents()
                    .unwrap_or(DEFAULT_MAX_SESSION);
                let default_mode = config.get_goose_mode().unwrap_or_default();
                let schedule_file_path = Paths::data_dir().join("schedule.json");
                let session_manager = Arc::new(SessionManager::instance());
                let manager = Self::new(
                    session_manager,
                    schedule_file_path,
                    Some(max_sessions),
                    default_mode,
                )
                .await?;
                Ok(Arc::new(manager))
            })
            .await
            .cloned()
    }

    pub fn scheduler(&self) -> Arc<dyn SchedulerTrait> {
        Arc::clone(&self.scheduler)
    }

    /// Get the shared SessionManager for session-only operations
    pub fn session_manager(&self) -> &SessionManager {
        &self.session_manager
    }

    /// The same SessionManager as an owned handle, for boot tasks that outlive
    /// the borrow (the goal reconciliation spawned at daemon startup).
    pub fn session_manager_arc(&self) -> Arc<SessionManager> {
        Arc::clone(&self.session_manager)
    }

    pub async fn set_persona(&self, persona: crate::config::agent_identity::SharedPersona) {
        *self.persona.write().await = Some(persona);
    }

    pub async fn set_default_provider(&self, provider: Arc<dyn crate::providers::base::Provider>) {
        debug!("Setting default provider on AgentManager");
        *self.default_provider.write().await = Some(provider);
    }

    fn is_current(slot: &Option<Arc<dyn crate::providers::base::Provider>>) -> bool {
        slot.as_ref().is_some_and(|p| !p.credentials_stale())
    }

    /// Build the default provider from the persisted `GOOSE_PROVIDER` /
    /// `GOOSE_MODEL`. The provider id is used verbatim (built-in `deepseek` and
    /// a user-made `custom_deepseek` are both valid registry ids; there is no
    /// mapping). Bounded and off the async worker: key resolution can hit a
    /// synchronous keychain call. Logs only the non-secret ids.
    async fn build_default_from_config() -> Option<Arc<dyn crate::providers::base::Provider>> {
        let config = Config::global();
        let (name, model) = default_route_from(
            config.get_goose_provider().ok(),
            config.get_goose_model().ok(),
        )?;
        let model_config = match model.as_deref() {
            Some(m) => crate::model::ModelConfig::new(m).ok().unwrap_or_default(),
            None => Default::default(),
        };
        let create_name = name.clone();
        let handle = tokio::spawn(async move {
            crate::providers::create(&create_name, model_config, vec![]).await
        });
        match tokio::time::timeout(std::time::Duration::from_secs(30), handle).await {
            Ok(Ok(Ok(provider))) => {
                info!(provider = %name, model = ?model, "Default provider built lazily from persisted config");
                Some(provider)
            }
            Ok(Ok(Err(e))) => {
                tracing::warn!("Lazy default provider '{}' failed: {}", name, e);
                None
            }
            _ => {
                tracing::warn!("Lazy default provider '{}' did not initialize", name);
                None
            }
        }
    }

    pub async fn get_or_create_agent(&self, session_id: String) -> Result<Arc<Agent>> {
        {
            let existing = {
                let mut sessions = self.sessions.write().await;
                sessions.get(&session_id).map(Arc::clone)
            };
            if let Some(existing) = existing {
                // A resident agent keeps the extension set it was built with.
                // Enabling one in Settings would otherwise never reach an open
                // chat — see Agent::sync_extensions_with_config for the tide
                // failure that exposed this. Cloned out of the map FIRST so the
                // sessions lock is not held across the extension work.
                existing.sync_extensions_with_config(&session_id).await;
                return Ok(existing);
            }
        }

        let mut mode = self.default_mode;
        let permission_manager = PermissionManager::instance();

        if let Ok(session) = self.session_manager.get_session(&session_id, false).await {
            mode = session.goose_mode;
            info!(goose_mode = %mode, session_id = %session_id, "Session loaded");
        }

        let config = AgentRunnerConfig::new(
            Arc::clone(&self.session_manager),
            permission_manager,
            Some(Arc::clone(&self.scheduler)),
            mode,
            Config::global()
                .get_goose_disable_session_naming()
                .unwrap_or(false),
            GoosePlatform::GooseDesktop,
        );
        let agent = Arc::new(Agent::with_config(config));

        // Wire persona into agent's prompt manager.
        if let Some(ref p) = *self.persona.read().await {
            agent.set_persona(p.clone()).await;
        }

        if let Ok(session) = self.session_manager.get_session(&session_id, false).await {
            if session.provider_name.is_some() {
                info!(
                    "Restoring evicted session {} (provider: {:?})",
                    session_id, session.provider_name
                );
                // An earlier build saved the voice model into the chat while
                // borrowing it for a spoken turn. Such a chat goes back to the
                // default chat model instead of being stuck on the voice one.
                if stuck_on_voice_model(&session) {
                    tracing::warn!(
                        session_id = %session_id,
                        "chat was saved on the voice model; using the default chat model"
                    );
                } else if let Err(e) = agent.restore_provider_from_session(&session).await {
                    tracing::warn!(
                        "Failed to restore provider for session {}: {}",
                        session_id,
                        e
                    );
                }
            }
            agent.load_extensions_from_session(&session).await;
        }

        if agent.provider().await.is_err() {
            // No boot-time default (config had no GOOSE_PROVIDER at startup, or
            // the boot build failed), or its key was changed since: build one
            // now from the persisted config so a fresh session never depends on
            // a client calling /agent/update_provider first.
            let current = Self::is_current(&*self.default_provider.read().await);
            if !current {
                let built = Self::build_default_from_config().await;
                // Somebody may have set a newer one meanwhile.
                let mut slot = self.default_provider.write().await;
                if !Self::is_current(&slot) {
                    *slot = built;
                }
            }
            if let Some(provider) = &*self.default_provider.read().await {
                agent
                    .update_provider(Arc::clone(provider), &session_id)
                    .await?;
                provider
                    .update_mode(&session_id, mode)
                    .await
                    .map_err(|e| anyhow::anyhow!("Failed to propagate mode to provider: {}", e))?;
            }
        }

        // Snapshot busy session ids BEFORE taking the sessions write lock so we
        // never hold `sessions` and `cancel_tokens` at once (lock-order
        // safety). The tiny TOCTOU window (a turn registering between snapshot
        // and eviction) is benign next to the pre-existing behavior this
        // replaces: unconditional silent eviction of the LRU tail.
        let busy_ids: std::collections::HashSet<String> =
            self.cancel_tokens.read().await.keys().cloned().collect();
        let mut sessions = self.sessions.write().await;
        if let Some(existing) = sessions.get(&session_id) {
            Ok(Arc::clone(existing))
        } else {
            Self::evict_for_capacity(&mut sessions, self.max_sessions, &busy_ids).await;
            sessions.put(session_id, agent.clone());
            Ok(agent)
        }
    }

    /// Make room for one more session without silently killing a live turn.
    ///
    /// A plain `LruCache::put` at capacity evicts the LRU tail regardless of
    /// whether that agent has a running or parked turn — orphaning the turn on
    /// its unreachable `Arc`, so a later Decision-Inbox answer would reach a
    /// freshly recreated agent with no waiter. Instead: evict the
    /// least-recently-used entries that are NOT busy (no registered cancel
    /// token, no live confirmation waiter) until the configured cap is
    /// respected. If every entry is busy, grow the cache past the cap with a
    /// warning — never kill a live turn silently. The capacity shrinks back to
    /// the configured cap once occupancy allows.
    ///
    /// Known gap: an interactive turn that is mid-stream but not parked on a
    /// confirmation registers neither signal (the server-side event bus is not
    /// visible from this crate), so it is only protected by its own recency in
    /// the LRU order until it parks.
    async fn evict_for_capacity(
        sessions: &mut LruCache<String, Arc<Agent>>,
        max_sessions: usize,
        busy_ids: &std::collections::HashSet<String>,
    ) {
        let occupancy_after_insert = sessions.len() + 1;
        if occupancy_after_insert > max_sessions {
            // How many entries must go to respect the configured cap.
            let mut excess = occupancy_after_insert - max_sessions;
            let mut victims: Vec<String> = Vec::new();
            // `iter()` walks MRU→LRU; `.rev()` walks LRU-first so the stalest
            // idle sessions go first.
            for (id, agent) in sessions.iter().rev() {
                if excess == 0 {
                    break;
                }
                let busy =
                    busy_ids.contains(id) || agent.tool_confirmation_router.has_live_waiter().await;
                if !busy {
                    victims.push(id.clone());
                    excess -= 1;
                }
            }
            for id in &victims {
                sessions.pop(id);
                info!(
                    session_id = %id,
                    "Evicted idle LRU agent to stay within the session cap"
                );
            }
            if excess > 0 {
                // Every remaining entry has a live turn: grow past the cap
                // rather than orphan one. Growth is minimal (just enough for
                // this insert) and undone by the shrink branch below once
                // occupancy drops back under the cap.
                let new_cap = sessions.len() + 1;
                if new_cap > sessions.cap().get() {
                    if let Some(cap) = NonZeroUsize::new(new_cap) {
                        sessions.resize(cap);
                    }
                }
                tracing::warn!(
                    busy_sessions = sessions.len(),
                    max_sessions,
                    "All cached agents have live turns; growing past the session cap instead of evicting a busy agent"
                );
            }
        } else if sessions.cap().get() > max_sessions {
            // Occupancy fits the configured cap again — shrink a previously
            // grown cache back down. Never evicts: len + 1 <= max_sessions.
            if let Some(cap) = NonZeroUsize::new(max_sessions) {
                sessions.resize(cap);
            }
        }
    }

    /// True when the cached agent for this session is parked on a live
    /// tool-confirmation waiter (a turn is waiting for a Decision-Inbox
    /// answer). Peeks the cache without promoting the entry in LRU order and
    /// without creating an agent.
    pub async fn session_has_pending_confirmation(&self, session_id: &str) -> bool {
        let agent = self.sessions.read().await.peek(session_id).cloned();
        match agent {
            Some(agent) => agent.tool_confirmation_router.has_live_waiter().await,
            None => false,
        }
    }

    /// Peek the live [`GooseMode`] of the cached agent for `session_id`
    /// without creating one or promoting it in LRU order. `None` when the
    /// session has no cached agent. Used by orchestrator sub-session creation
    /// to inherit the parent's effective mode.
    pub async fn cached_agent_mode(&self, session_id: &str) -> Option<GooseMode> {
        let agent = self.sessions.read().await.peek(session_id).cloned()?;
        Some(agent.goose_mode().await)
    }

    pub async fn remove_session(&self, session_id: &str) -> Result<()> {
        if let Some(token) = self.cancel_tokens.write().await.remove(session_id) {
            token.cancel();
        }
        let mut sessions = self.sessions.write().await;
        sessions
            .pop(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session {} not found", session_id))?;
        info!("Removed session {}", session_id);
        Ok(())
    }

    pub async fn has_session(&self, session_id: &str) -> bool {
        self.sessions.read().await.contains(session_id)
    }

    pub async fn session_count(&self) -> usize {
        self.sessions.read().await.len()
    }

    /// Atomically check if busy and register a cancel token. Returns Err if already busy.
    pub async fn try_register_cancel_token(
        &self,
        session_id: &str,
        token: CancellationToken,
    ) -> Result<()> {
        let mut tokens = self.cancel_tokens.write().await;
        if tokens.contains_key(session_id) {
            anyhow::bail!("Session '{}' is currently busy", session_id);
        }
        tokens.insert(session_id.to_string(), token);
        Ok(())
    }

    /// Remove the cancellation token for a session (called when reply finishes)
    pub async fn unregister_cancel_token(&self, session_id: &str) {
        self.cancel_tokens.write().await.remove(session_id);
    }

    /// Cancel a running agent by triggering its cancellation token
    pub async fn cancel_session(&self, session_id: &str) -> Result<()> {
        let tokens = self.cancel_tokens.read().await;
        let token = tokens
            .get(session_id)
            .ok_or_else(|| anyhow::anyhow!("No active operation for session {}", session_id))?;
        token.cancel();
        Ok(())
    }

    /// Check if a session has an active reply in progress
    pub async fn is_session_busy(&self, session_id: &str) -> bool {
        let tokens = self.cancel_tokens.read().await;
        tokens.contains_key(session_id)
    }

    /// List session IDs that currently have active agents loaded
    pub async fn list_active_session_ids(&self) -> Vec<String> {
        self.sessions
            .read()
            .await
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// Pure: normalise the persisted provider/model pair. Blank provider means
/// "not configured"; a blank model falls back to the provider's default.
fn default_route_from(
    provider: Option<String>,
    model: Option<String>,
) -> Option<(String, Option<String>)> {
    let provider = provider
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())?;
    let model = model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    Some((provider, model))
}

/// Config key holding when this build first started (unix seconds). Only chats
/// last changed BEFORE it can have been left on the voice model by an older
/// build, so the heal never fires for a choice made afterwards.
const VOICE_HEAL_STAMP_KEY: &str = "voice_heal_stamp";

/// True when the saved provider and model are exactly the voice route, the
/// chat route is "the session's model" (not set), and the chat was last changed
/// before this build's first start. Kept this narrow.
pub fn saved_on_voice_model(
    saved_provider: Option<&str>,
    saved_model: Option<&str>,
    voice: Option<(&str, &str)>,
    chat_route_configured: bool,
    updated_at_secs: i64,
    stamp_secs: i64,
) -> bool {
    let Some((voice_provider, voice_model)) = voice else {
        return false;
    };
    !chat_route_configured
        && updated_at_secs < stamp_secs
        && saved_provider == Some(voice_provider)
        && saved_model == Some(voice_model)
}

/// Write the stamp now if it does not exist yet (called at daemon startup).
pub fn record_voice_heal_stamp() {
    voice_heal_stamp();
}

/// This build's first-start stamp: read, or written now the first time.
fn voice_heal_stamp() -> i64 {
    let config = crate::config::Config::global();
    if let Ok(stamp) = config.get_param::<i64>(VOICE_HEAL_STAMP_KEY) {
        return stamp;
    }
    let now = chrono::Utc::now().timestamp();
    if config.set_param(VOICE_HEAL_STAMP_KEY, now).is_err() {
        // Could not record it: heal nothing rather than heal every start.
        return i64::MIN;
    }
    now
}

pub(crate) fn stuck_on_voice_model(session: &crate::session::Session) -> bool {
    let voice = crate::config::voice_model_from_config();
    let chat = crate::config::role_model_from_config(crate::config::ModelRole::Chat);
    saved_on_voice_model(
        session.provider_name.as_deref(),
        session.model_config.as_ref().map(|m| m.model_name.as_str()),
        voice
            .as_ref()
            .map(|(route, _)| (route.provider.as_str(), route.model.as_str())),
        chat.route.is_some(),
        session.updated_at.timestamp(),
        voice_heal_stamp(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use tempfile::TempDir;

    use test_case::test_case;

    use crate::config::GooseMode;
    use crate::execution::SessionExecutionMode;
    use crate::session::SessionManager;

    use super::AgentManager;

    async fn create_test_manager(temp_dir: &TempDir) -> AgentManager {
        create_test_manager_with_cap(temp_dir, 100).await
    }

    async fn create_test_manager_with_cap(temp_dir: &TempDir, cap: usize) -> AgentManager {
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let schedule_path = temp_dir.path().join("schedule.json");
        AgentManager::new(
            session_manager,
            schedule_path,
            Some(cap),
            GooseMode::default(),
        )
        .await
        .unwrap()
    }

    #[test]
    fn test_execution_mode_constructors() {
        assert_eq!(
            SessionExecutionMode::chat(),
            SessionExecutionMode::Interactive
        );
        assert_eq!(
            SessionExecutionMode::scheduled(),
            SessionExecutionMode::Background
        );

        let parent = "parent-123".to_string();
        assert_eq!(
            SessionExecutionMode::task(parent.clone()),
            SessionExecutionMode::SubTask {
                parent_session: parent
            }
        );
    }

    #[tokio::test]
    async fn test_session_isolation() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        let session1 = uuid::Uuid::new_v4().to_string();
        let session2 = uuid::Uuid::new_v4().to_string();

        let agent1 = manager.get_or_create_agent(session1.clone()).await.unwrap();

        let agent2 = manager.get_or_create_agent(session2.clone()).await.unwrap();

        // Different sessions should have different agents
        assert!(!Arc::ptr_eq(&agent1, &agent2));

        // Getting the same session should return the same agent
        let agent1_again = manager.get_or_create_agent(session1).await.unwrap();

        assert!(Arc::ptr_eq(&agent1, &agent1_again));
    }

    #[tokio::test]
    async fn test_session_limit() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        let sessions: Vec<_> = (0..100).map(|i| format!("session-{}", i)).collect();

        for session in &sessions {
            manager.get_or_create_agent(session.clone()).await.unwrap();
        }

        // Create a new session after cleanup
        let new_session = "new-session".to_string();
        let _new_agent = manager.get_or_create_agent(new_session).await.unwrap();

        assert_eq!(manager.session_count().await, 100);
    }

    #[tokio::test]
    async fn test_remove_session() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;
        let session = String::from("remove-test");

        manager.get_or_create_agent(session.clone()).await.unwrap();
        assert!(manager.has_session(&session).await);

        manager.remove_session(&session).await.unwrap();
        assert!(!manager.has_session(&session).await);

        assert!(manager.remove_session(&session).await.is_err());
    }

    #[tokio::test]
    async fn test_concurrent_access() {
        let temp_dir = TempDir::new().unwrap();
        let manager = Arc::new(create_test_manager(&temp_dir).await);
        let session = String::from("concurrent-test");

        let mut handles = vec![];
        for _ in 0..10 {
            let mgr = Arc::clone(&manager);
            let sess = session.clone();
            handles.push(tokio::spawn(async move {
                mgr.get_or_create_agent(sess).await.unwrap()
            }));
        }

        let agents: Vec<_> = futures::future::join_all(handles)
            .await
            .into_iter()
            .map(|r| r.unwrap())
            .collect();

        for agent in &agents[1..] {
            assert!(Arc::ptr_eq(&agents[0], agent));
        }

        assert_eq!(manager.session_count().await, 1);
    }

    #[tokio::test]
    async fn test_concurrent_session_creation_race_condition() {
        // Test that concurrent attempts to create the same new session ID
        // result in only one agent being created (tests double-check pattern)
        let temp_dir = TempDir::new().unwrap();
        let manager = Arc::new(create_test_manager(&temp_dir).await);
        let session_id = String::from("race-condition-test");

        // Spawn multiple tasks trying to create the same NEW session simultaneously
        let mut handles = vec![];
        for _ in 0..20 {
            let sess = session_id.clone();
            let mgr_clone = Arc::clone(&manager);
            handles.push(tokio::spawn(async move {
                mgr_clone.get_or_create_agent(sess).await.unwrap()
            }));
        }

        // Collect all agents
        let agents: Vec<_> = futures::future::join_all(handles)
            .await
            .into_iter()
            .map(|r| r.unwrap())
            .collect();

        for agent in &agents[1..] {
            assert!(
                Arc::ptr_eq(&agents[0], agent),
                "All concurrent requests should get the same agent"
            );
        }
        assert_eq!(manager.session_count().await, 1);
    }

    #[tokio::test]
    async fn test_set_default_provider() {
        use crate::providers::testprovider::TestProvider;

        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        // Create a test provider for replaying (doesn't need inner provider)
        let temp_file = temp_dir.path().join("test_provider.json");

        // Create an empty test provider (will fail on actual use but that's ok for this test)
        std::fs::write(&temp_file, "{}").unwrap();
        let test_provider = TestProvider::new_replaying(temp_file.to_str().unwrap()).unwrap();

        manager.set_default_provider(Arc::new(test_provider)).await;

        let session = String::from("provider-test");
        let _agent = manager.get_or_create_agent(session.clone()).await.unwrap();

        assert!(manager.has_session(&session).await);
    }

    #[tokio::test]
    async fn test_eviction_updates_last_used() {
        // Test that accessing a session updates its last_used timestamp
        // and affects eviction order
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        let sessions: Vec<_> = (0..100).map(|i| format!("session-{}", i)).collect();

        for session in &sessions {
            manager.get_or_create_agent(session.clone()).await.unwrap();
            // Small delay to ensure different timestamps
            tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        }

        // Access the first session again to update its last_used
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        manager
            .get_or_create_agent(sessions[0].clone())
            .await
            .unwrap();

        // Now create a 101st session - should evict session2 (least recently used)
        let session101 = String::from("session-101");
        manager
            .get_or_create_agent(session101.clone())
            .await
            .unwrap();

        assert!(manager.has_session(&sessions[0]).await);
        assert!(!manager.has_session(&sessions[1]).await);
        assert!(manager.has_session(&session101).await);
    }

    #[tokio::test]
    async fn test_remove_nonexistent_session_error() {
        // Test that removing a nonexistent session returns an error
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;
        let session = String::from("never-created");

        let result = manager.remove_session(&session).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("not found"));
    }

    // ── LRU busy-guard (re-enable-gate epic part B, finding 1b) ──
    //
    // The plain LruCache::put evicted the LRU tail even when that agent had a
    // live turn (registered cancel token or parked confirmation waiter),
    // orphaning the turn. These pin the guarded behavior: busy sessions are
    // skipped, the next idle LRU entry goes instead, and when ALL are busy the
    // cache grows past the cap rather than killing a live turn.

    #[tokio::test]
    async fn test_lru_eviction_skips_session_with_registered_request() {
        use tokio_util::sync::CancellationToken;

        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager_with_cap(&temp_dir, 3).await;

        for id in ["s0", "s1", "s2"] {
            manager.get_or_create_agent(id.to_string()).await.unwrap();
        }
        // s0 is the LRU tail AND has a live registered request (an
        // orchestrator-driven turn). Eviction must skip it.
        manager
            .try_register_cancel_token("s0", CancellationToken::new())
            .await
            .unwrap();

        manager.get_or_create_agent("s3".to_string()).await.unwrap();

        assert!(
            manager.has_session("s0").await,
            "busy LRU-tail session must survive eviction"
        );
        assert!(
            !manager.has_session("s1").await,
            "the next idle LRU entry is evicted instead"
        );
        assert!(manager.has_session("s2").await);
        assert!(manager.has_session("s3").await);
        assert_eq!(manager.session_count().await, 3);

        manager.unregister_cancel_token("s0").await;
    }

    #[tokio::test]
    async fn test_lru_eviction_skips_session_parked_on_confirmation() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager_with_cap(&temp_dir, 2).await;

        let parked = manager.get_or_create_agent("s0".to_string()).await.unwrap();
        manager.get_or_create_agent("s1".to_string()).await.unwrap();

        // Park a turn on s0: a live confirmation waiter (the Decision-Inbox
        // answer will be delivered to THIS agent's router).
        let _rx = parked
            .tool_confirmation_router
            .register("req-parked".to_string())
            .await
            .unwrap();

        manager.get_or_create_agent("s2".to_string()).await.unwrap();

        assert!(
            manager.has_session("s0").await,
            "session parked on a confirmation waiter must survive eviction"
        );
        assert!(
            !manager.has_session("s1").await,
            "the idle entry is evicted instead"
        );
        assert!(manager.has_session("s2").await);
        assert_eq!(manager.session_count().await, 2);
    }

    #[tokio::test]
    async fn test_lru_grows_past_cap_when_all_busy_then_recovers() {
        use tokio_util::sync::CancellationToken;

        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager_with_cap(&temp_dir, 2).await;

        manager.get_or_create_agent("s0".to_string()).await.unwrap();
        manager.get_or_create_agent("s1".to_string()).await.unwrap();
        for id in ["s0", "s1"] {
            manager
                .try_register_cancel_token(id, CancellationToken::new())
                .await
                .unwrap();
        }

        // Every cached agent is busy: the cache must grow, not kill a turn.
        manager.get_or_create_agent("s2".to_string()).await.unwrap();
        assert!(manager.has_session("s0").await);
        assert!(manager.has_session("s1").await);
        assert!(manager.has_session("s2").await);
        assert_eq!(
            manager.session_count().await,
            3,
            "cache grows past the cap instead of evicting a busy agent"
        );

        // Turns finish: the next insert evicts idle entries back down to cap.
        manager.unregister_cancel_token("s0").await;
        manager.unregister_cancel_token("s1").await;
        manager.get_or_create_agent("s3".to_string()).await.unwrap();
        assert_eq!(
            manager.session_count().await,
            2,
            "occupancy returns to the configured cap once turns are idle"
        );
        assert!(manager.has_session("s3").await);
    }

    #[tokio::test]
    async fn test_session_has_pending_confirmation_probe() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        let agent = manager.get_or_create_agent("s0".to_string()).await.unwrap();
        assert!(!manager.session_has_pending_confirmation("s0").await);
        assert!(
            !manager.session_has_pending_confirmation("uncached").await,
            "uncached session is not busy (and must not be created by the probe)"
        );
        assert!(!manager.has_session("uncached").await);

        let rx = agent
            .tool_confirmation_router
            .register("req-1".to_string())
            .await
            .unwrap();
        assert!(manager.session_has_pending_confirmation("s0").await);

        drop(rx); // turn aborted — waiter is dead, probe must not pin the session
        assert!(!manager.session_has_pending_confirmation("s0").await);
    }

    #[tokio::test]
    async fn test_cached_agent_mode_peeks_without_creating() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        let session = manager
            .session_manager()
            .create_session(
                temp_dir.path().to_path_buf(),
                "parent".into(),
                crate::session::SessionType::User,
                GooseMode::Approve,
            )
            .await
            .unwrap();

        assert_eq!(
            manager.cached_agent_mode(&session.id).await,
            None,
            "no agent cached yet — peek must not create one"
        );
        assert!(!manager.has_session(&session.id).await);

        manager
            .get_or_create_agent(session.id.clone())
            .await
            .unwrap();
        assert_eq!(
            manager.cached_agent_mode(&session.id).await,
            Some(GooseMode::Approve),
            "peek reports the live agent's mode"
        );
    }

    #[test_case(GooseMode::Approve ; "approve")]
    #[test_case(GooseMode::Chat ; "chat")]
    #[test_case(GooseMode::SmartApprove ; "smart_approve")]
    #[tokio::test]
    async fn test_agent_inherits_session_mode(mode: GooseMode) {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;

        let session = manager
            .session_manager()
            .create_session(
                temp_dir.path().to_path_buf(),
                "test".into(),
                crate::session::SessionType::User,
                mode,
            )
            .await
            .unwrap();

        let agent = manager.get_or_create_agent(session.id).await.unwrap();
        assert_eq!(agent.goose_mode().await, mode);
    }

    #[tokio::test]
    async fn test_session_mode_isolation() {
        let temp_dir = TempDir::new().unwrap();
        let manager = create_test_manager(&temp_dir).await;
        let sm = manager.session_manager();

        let s1 = sm
            .create_session(
                temp_dir.path().to_path_buf(),
                "s1".into(),
                crate::session::SessionType::User,
                GooseMode::Approve,
            )
            .await
            .unwrap();
        let s2 = sm
            .create_session(
                temp_dir.path().to_path_buf(),
                "s2".into(),
                crate::session::SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();

        let a1 = manager.get_or_create_agent(s1.id).await.unwrap();
        let a2 = manager.get_or_create_agent(s2.id).await.unwrap();

        assert_eq!(a1.goose_mode().await, GooseMode::Approve);
        assert_eq!(a2.goose_mode().await, GooseMode::Auto);
    }

    #[test]
    fn default_route_from_persisted_config() {
        use super::default_route_from;
        assert_eq!(default_route_from(None, Some("m".into())), None);
        assert_eq!(default_route_from(Some("  ".into()), None), None);
        assert_eq!(
            default_route_from(Some("deepseek".into()), Some(" deepseek-chat ".into())),
            Some(("deepseek".to_string(), Some("deepseek-chat".to_string())))
        );
        assert_eq!(
            default_route_from(Some("custom_deepseek".into()), Some("".into())),
            Some(("custom_deepseek".to_string(), None))
        );
    }
}

#[allow(clippy::string_slice)] // indices come from str::find on ASCII needles
#[cfg(test)]
mod voice_heal_tests {
    use super::saved_on_voice_model;

    #[test]
    fn only_a_chat_saved_on_exactly_the_voice_route_with_no_chat_route_is_healed() {
        let voice = Some(("custom_anthropic_x", "claude-sonnet-5-5"));
        assert!(saved_on_voice_model(
            Some("custom_anthropic_x"),
            Some("claude-sonnet-5-5"),
            voice,
            false,
            0,
            10
        ));
        // The owner set a chat route: leave the chat alone.
        assert!(!saved_on_voice_model(
            Some("custom_anthropic_x"),
            Some("claude-sonnet-5-5"),
            voice,
            true,
            0,
            10
        ));
        // A different model, a different provider, or no voice route.
        assert!(!saved_on_voice_model(
            Some("custom_anthropic_x"),
            Some("claude-opus-5-5"),
            voice,
            false,
            0,
            10
        ));
        assert!(!saved_on_voice_model(
            Some("anthropic"),
            Some("claude-sonnet-5-5"),
            voice,
            false,
            0,
            10
        ));
        assert!(!saved_on_voice_model(None, None, voice, false, 0, 10));
        // Changed after this build first started: the owner's own choice.
        assert!(!saved_on_voice_model(
            Some("custom_anthropic_x"),
            Some("claude-sonnet-5-5"),
            voice,
            false,
            10,
            10
        ));
        assert!(!saved_on_voice_model(
            Some("custom_anthropic_x"),
            Some("claude-sonnet-5-5"),
            None,
            false,
            0,
            10
        ));
    }

    /// The stamp is written once, then read back unchanged.
    #[test]
    fn the_heal_stamp_is_written_once_and_then_stable() {
        let first = super::voice_heal_stamp();
        assert_ne!(first, i64::MIN, "the stamp must be recorded");
        assert_eq!(super::voice_heal_stamp(), first);
    }

    /// The daemon records the stamp at startup, before any restore.
    #[test]
    fn the_daemon_records_the_stamp_at_startup_before_any_restore() {
        super::record_voice_heal_stamp();
        let config = crate::config::Config::global();
        assert!(config.get_param::<i64>(super::VOICE_HEAL_STAMP_KEY).is_ok());
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let startup = squash(include_str!("../../../goose-server/src/commands/agent.rs"));
        let stamp = startup
            .find("permagent::execution::manager::record_voice_heal_stamp();")
            .unwrap();
        let state = startup.find("state::AppState::new(settings.tls)").unwrap();
        assert!(stamp < state);
    }

    /// The heal reports a change, and /agent/resume re-reads the session when
    /// the restore reports one, so its response carries the healed model.
    #[test]
    fn a_healed_resume_reports_a_change_and_the_route_refetches() {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let agent = squash(include_str!("../agents/agent.rs"));
        let from = agent
            .find("pubasyncfnrestore_provider_from_session(")
            .unwrap();
        let body = &agent[from..from + 2500];
        assert!(body.contains("self.update_provider(live,&session.id).await?;returnOk(true);"));
        let route = squash(include_str!("../../../goose-server/src/routes/agent.rs"));
        assert!(route.contains(
            "letsession=ifprovider_changed{state.session_manager().get_session(&payload.session_id,true)"
        ));
    }

    /// Every caller (agent build, /agent/resume, restart) heals through
    /// `restore_provider_from_session`, ahead of anything built from the stale
    /// pair.
    #[test]
    fn the_heal_runs_inside_restore_provider_from_session() {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let source = squash(include_str!("../agents/agent.rs"));
        let from = source
            .find("pubasyncfnrestore_provider_from_session(")
            .unwrap();
        let body = &source[from..from + 2500];
        let heal = body
            .find("crate::execution::manager::stuck_on_voice_model(session)")
            .unwrap();
        let build = body.find("providers::create(").unwrap_or(usize::MAX);
        assert!(heal < build);
        assert!(body.contains("self.update_provider(live,&session.id).await?;"));
    }

    /// The heal is wired into the agent build, through the stamped check.
    #[test]
    fn the_agent_build_heals_through_the_stamped_check() {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let source = squash(include_str!("manager.rs"));
        let cut = source.find("modvoice_heal_tests").unwrap();
        let production = &source[..cut];
        assert!(production.contains("ifstuck_on_voice_model(&session){"));
        assert!(production.contains("session.updated_at.timestamp(),voice_heal_stamp(),"));
        // Healing skips the restore from the session, never writes to it.
        assert_eq!(production.matches("fnvoice_heal_stamp()").count(), 1);
    }
}
