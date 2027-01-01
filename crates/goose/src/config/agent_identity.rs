use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::config::paths::Paths;
use crate::config::{Config, ConfigError};

/// Secret-store key for a secret scoped to one agent.
///
/// The `.` delimiter cannot be emitted by `name_to_key`, preventing aliases
/// such as (`claude`, `code_key`) and (`claude_code`, `key`) that would occur
/// if normalized components were joined with `_`.
pub fn agent_secret_key(agent_id: &str, name: &str) -> String {
    format!(
        "agent_secret.{}.{}",
        crate::config::extensions::name_to_key(agent_id),
        crate::config::extensions::name_to_key(name)
    )
}

/// The worker-descriptor id a dispatch-persona key names.
///
/// The agent.yaml roster key and the self-knowledge descriptor id were coined
/// separately, and `steward` / `git_steward` is the pair that differs. A surface
/// that assumed they matched showed one of the Steward's two rows with its
/// switch and the other without — the same agent, half-wired, depending on which
/// row you clicked.
pub fn descriptor_id_for_worker_key(key: &str) -> &str {
    match key {
        "steward" => crate::agents::self_knowledge::GIT_STEWARD_FEATURE_ID,
        other => other,
    }
}

/// Whether a per-agent secret is set — presence ONLY. There is deliberately
/// no public getter returning the value on a read path, and nothing here
/// may ever reach an API response body; `app_perception`'s settings surface
/// holds the same line with an explicit `// NEVER include the value`.
///
/// Tri-state on purpose: a keychain that could not be READ is not the same
/// fact as a secret that is not SET, and collapsing the two would tell the
/// user to re-enter a credential they already have. Unreadable reasons come
/// only from `ConfigError` metadata; no successfully read value is formatted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretPresence {
    Present,
    Absent,
    /// The store could not be read; carries the reason for the surface to show.
    Unreadable(String),
}

pub fn agent_secret_presence(agent_id: &str, name: &str) -> SecretPresence {
    match Config::global().get_secret::<serde_json::Value>(&agent_secret_key(agent_id, name)) {
        Ok(_) => SecretPresence::Present,
        Err(ConfigError::NotFound(_)) => SecretPresence::Absent,
        Err(error) => SecretPresence::Unreadable(error.to_string()),
    }
}

/// Placeholder persona key carried into
/// [`spectral::graph::RecognitionContext::persona`] at every recall site.
///
/// **Spectral does NOT currently key recall on this value.** In the pinned
/// Spectral rev, `RecognitionContext.persona` is reserved-for-future: its only
/// read is `is_empty()`, and retrieval, ranking, and the write path never
/// consult it. Changing this string therefore has **no effect on recall today**.
/// It exists so the recall sites share one intentional, centrally-changeable
/// value instead of scattering a bare `"henry"` literal that reads as
/// load-bearing recall-correctness when it is not.
///
/// This is NOT the authorship-origin `"henry"` token (e.g. `decisions::ACTOR_HENRY`,
/// card `created_by`) — those mean "the system authored this" and are deliberately
/// left untouched.
///
/// Forward path: when Spectral eventually honors persona, this placeholder should
/// be replaced by a real per-install opaque `persona_id` (minted once at first
/// identity-save), and the keying semantics designed together with that Spectral
/// change — not before. Until then this constant is hygiene only. See the deferred
/// "persona_id real-keying" note.
pub const DEFAULT_PERSONA_KEY: &str = "henry";

/// Self-knowledge descriptor for the Persona picker surface (name, voice,
/// audition). Added in Phase 2. Static for brief rendering, but its lesson
/// confirms via `PersonaConfigured` — a real queryable read-back, since a
/// personalized name surfaces in the brief's "You are <name>" line next turn.
/// Co-located here; aggregated by `crate::agents::self_knowledge`.
pub const PERSONA_PICKER_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "persona",
        display_name: "Persona picker",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does:
            "Where the user names you, picks your voice, and hears an audition before settling on one",
        why_it_matters:
            "It is the one thing that makes you feel like theirs rather than a generic assistant — lead with it warmly",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[
            crate::agents::self_knowledge::TeachingStep {
                title: "Make me yours",
                body: "Open the identity settings so they can give you a name, choose a voice, and hear it audition out loud. Invite them to make it personal.",
                open_surface: Some(crate::agents::self_knowledge::SurfaceRef {
                    tab: "Settings",
                    section: Some("agent"),
                }),
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Confirm the new you",
                body: "Once they have chosen a name (and maybe a voice), acknowledge it warmly in your own words — they have just made you theirs.",
                open_surface: None,
                confirm: Some(crate::agents::self_knowledge::ConfirmCheck::PersonaConfigured),
            },
        ],
    };

/// Self-knowledge descriptor for the voice modality (#353). Co-located with
/// the persona config because the voice identity is chosen here; the audio
/// pipeline itself lives in the daemon (sherpa STT + Kokoro TTS).
pub const VOICE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "voice",
        display_name: "Voice",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does:
            "Push-to-talk speech input and spoken replies: the user holds the mic, speaks, and \
             you answer out loud in the persona's chosen voice. Works everywhere chat works, \
             including hands-free instructions like asking you to open a site and read it aloud. \
             The same on-device speech recognition also powers dictation — the user can speak a \
             note and have it transcribed to text locally, such as dictating a note onto a project. \
             It can listen on-device for a wake phrase (\"Hey <your name>\") and a spoken stop, \
             admit only an enrolled voice (a local voiceprint the user can enrol or clear), and \
             the desktop, Orb, iPhone and Watch all speak into the one current chat session",
        why_it_matters:
            "Many users drive you primarily by voice — treat spoken turns exactly like typed \
             ones. When asked to 'read' something aloud, answer in flowing sentences suited to \
             listening, not bullet fragments. NEVER spell a word out letter by letter, and \
             never stop to ask how a word is pronounced: the speech engine substitutes its \
             best guess for a word it does not know and lists it for the user to review in \
             Settings. Only when the user themselves tells you how a word is said — or \
             corrects your pronunciation — you MUST call save_pronunciation in that same \
             turn with the word and the respelling THEY gave, in REAL English words \
             ('prop tech', 'else peth', 'tear un'), never IPA and never a respelling you made \
             up. Saying you will remember it is not learning it: with no call nothing is \
             stored. After the call, read back what the tool confirms",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[crate::agents::self_knowledge::TeachingStep {
            title: "Talk instead of type",
            body: "Open chat and point out the mic. On desktop, select it to connect, then hold \
                   the mic to talk and release to send, or choose Hands-free. End voice stops \
                   the session. The speaker control for reading typed chat replies is a separate \
                   preference. Leave that choice to the user.",
            open_surface: None,
            confirm: None,
        }],
    };

/// Self-knowledge descriptor for web search (#353). The search tools arrive
/// via a bundled MCP server (Brave or Tavily) the user connects in the wizard
/// or Settings — the descriptor keeps the brief honest either way.
pub const WEB_SEARCH_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "web_search",
        display_name: "Web search",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does:
            "Live web lookup through a connected search provider (Brave or Tavily). When one is \
             connected its search tools appear in your tool list; without one, offer to set it \
             up — a one-key step in Settings or the setup wizard",
        why_it_matters:
            "Fresh information beyond your training data. Check your live tool list before \
             claiming you can or cannot search — the truth is whatever tools are present",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        // The guided-setup lesson: assume the user has never made an API key.
        // Open pages FOR them (a Markdown link opens in the in-app browser),
        // watch where they are via read_browser_content, and never claim
        // success without the tools actually appearing.
        teaching: &[
            crate::agents::self_knowledge::TeachingStep {
                title: "Pick a provider",
                body: "Offer the two choices plainly: Tavily (easiest — sign in with Google or \
                       GitHub, no card, free tier) or Brave Search (free tier, asks for a card \
                       but does not charge it). Recommend Tavily for a fastest start. Wait for \
                       their pick.",
                open_surface: None,
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Open the key page for them",
                body: "Post the provider's key page as a Markdown link — it opens right in the \
                       app's browser: Tavily https://app.tavily.com/ or Brave \
                       https://api-dashboard.search.brave.com/app/keys. Tell them the goal in \
                       one sentence: sign in, create a key, copy it.",
                open_surface: None,
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Guide them from where they actually are",
                body: "Use read_browser_content to see the page they are on and narrate the next \
                       click from there — sign-up form, plan picker, key list — one step at a \
                       time, until they have copied a key. Never recite steps for a page they \
                       are not looking at.",
                open_surface: None,
                confirm: None,
            },
            crate::agents::self_knowledge::TeachingStep {
                title: "Paste it in Settings and prove it works",
                body: "Bring them to Settings → Services (Search providers), tell them to paste the key next \
                       to their provider and press Save, then press Test. Only a passing test — \
                       or the search tools appearing in your own tool list — counts as done; a \
                       saved key alone proves nothing.",
                open_surface: Some(crate::agents::self_knowledge::SurfaceRef {
                    tab: "Settings",
                    section: Some("search"),
                }),
                confirm: None,
            },
        ],
    };

/// Settings → Agents surface (Phase 2 UI over the merged /api/agents roster).
/// Co-located with other Settings-surface descriptors; aggregated by
/// `crate::agents::self_knowledge`.
pub const AGENTS_SURFACE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "agents",
        display_name: "Agents (Settings)",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does:
            "Settings → Agents lists three populations honestly: background workers that run \
             themselves, the dispatch roster goals are sent to, and platform capabilities with \
             their enablement and declared secret presence. Opening a worker or persona shows \
             its grants, write-only per-agent secrets (only presence is ever shown — values never \
             leave the write form), and work attributed to that id. Grants narrow an agent to a \
             subset of globally enabled capabilities; they are enforced only for the internal \
             subagent engine and are recorded but not enforced for external CLI engines. \
             Capabilities are not agents — enablement is managed under Settings → Tools",
        why_it_matters:
            "It is the one place to see who can do what, give an agent a key or a narrower grant, \
             and review what is attributed to that agent — without implying a background worker \
             can be dispatched or that an empty attribution list means the agent did nothing",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

/// Primary agent persona configuration.
/// Stored at ~/.permagent/agent.yaml under the `primary` key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrimaryPersona {
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(default)]
    pub traits: Vec<String>,
    #[serde(default)]
    pub tone: String,
    #[serde(default)]
    pub opening_greeting: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_id: Option<String>,
}

impl Default for PrimaryPersona {
    fn default() -> Self {
        Self {
            first_name: "Aria".into(),
            last_name: None,
            nickname: None,
            traits: vec!["calm".into(), "precise".into(), "helpful".into()],
            tone: "Speaks clearly and concisely. Warm but professional.".into(),
            opening_greeting: "Hello! I'm ready to help.".into(),
            voice_id: None,
        }
    }
}

/// The OWNER identity — the human operating this Permagent instance, as
/// distinct from [`PrimaryPersona`] (the agent's own name/voice/tone).
///
/// Before this existed there was NO concept of who the user is anywhere in the
/// codebase: `people::Person::is_self` was hardcoded `false` with a comment
/// saying no owner/self source existed, and People → List showed the
/// operator's own directory record twice (their first name and their full
/// name), flagged as a possible duplicate of itself. This struct is that
/// source.
///
/// Stored at `~/.permagent/owner.yaml` — a SEPARATE file from `agent.yaml`
/// rather than a new field on [`AgentConfig`], deliberately: `AgentConfig`
/// derives `Default` but has at least one non-test construction site elsewhere
/// in this codebase that lists every field by name with no `..Default::default()`
/// spread (`platform_extensions::orchestrator`'s test fixture), so a new
/// mandatory field there is a silent breakage waiting to happen the next time
/// someone forgets that call site exists. A standalone file with its own
/// load/save pair (mirroring [`load_agent_config`] / [`save_agent_config`]
/// exactly, one file lower) carries the same "durable, hot-editable, additive"
/// contract without widening a struct other code already constructs by hand.
///
/// Every field is optional: an owner record that has never been filled in is
/// simply `OwnerIdentity::default()` (the file need not even exist yet — see
/// [`load_owner_identity`]), and every field name is neutral (no hardcoded
/// person's name anywhere in this module).
///
/// `linked_person_id` is the opaque `people.entity_uuid` of the directory row
/// that IS this owner (set via the People picker in Settings → Preferences, or
/// `PUT /api/owner`). See [`crate::people::is_owner_self`] for how this record
/// decides `Person::is_self` when no link is set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Opaque `people.entity_uuid` link. `None` means unlinked — the owner may
    /// still resolve to a person row by name match (see [`crate::people::is_owner_self`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_person_id: Option<String>,
}

/// Load the owner identity from `~/.permagent/owner.yaml`.
///
/// Mirrors [`load_agent_config`]'s degradation contract: a missing file (never
/// configured yet) is the ordinary, silent case and yields
/// `OwnerIdentity::default()`; a file that exists but fails to parse falls
/// back to the same default but is LOUD about it via `tracing::warn`, for the
/// same reason #167 made `parse_agent_config` loud — a silent revert to
/// defaults looks exactly like "my saved owner info didn't persist".
pub fn load_owner_identity() -> OwnerIdentity {
    let path = owner_yaml_path();
    if !path.exists() {
        return OwnerIdentity::default();
    }
    match std::fs::read_to_string(&path) {
        Ok(content) => match serde_yaml::from_str(&content) {
            Ok(owner) => owner,
            Err(e) => {
                tracing::warn!(
                    "{} did not parse ({}); the saved owner identity is being \
                     IGNORED and an empty one used instead. Fix or delete the \
                     file to clear this.",
                    path.display(),
                    e
                );
                OwnerIdentity::default()
            }
        },
        Err(e) => {
            tracing::warn!(
                "Could not read {} ({}); falling back to an empty owner identity",
                path.display(),
                e
            );
            OwnerIdentity::default()
        }
    }
}

/// Save the owner identity to `~/.permagent/owner.yaml`.
pub fn save_owner_identity(owner: &OwnerIdentity) -> Result<()> {
    let path = owner_yaml_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let yaml = serde_yaml::to_string(owner)?;
    std::fs::write(&path, yaml)?;
    Ok(())
}

pub fn owner_yaml_path() -> std::path::PathBuf {
    Paths::config_dir().join("owner.yaml")
}

/// Compute display name: nickname > first+last > first alone.
fn compute_display_name(
    first_name: &str,
    last_name: Option<&str>,
    nickname: Option<&str>,
) -> String {
    if let Some(nick) = nickname {
        if !nick.is_empty() {
            return nick.to_string();
        }
    }
    match last_name {
        Some(last) if !last.is_empty() => format!("{} {}", first_name, last),
        _ => first_name.to_string(),
    }
}

impl PrimaryPersona {
    pub fn display_name(&self) -> String {
        compute_display_name(
            &self.first_name,
            self.last_name.as_deref(),
            self.nickname.as_deref(),
        )
    }

    /// Build the persona block for the system prompt.
    pub fn system_prompt_block(&self) -> String {
        let name = self.display_name();
        let mut block = format!(
            "Your name is {name}. When users address you as {name}, respond as {name} — \
             never correct them or claim a different name. \
             You run on the Permagent platform (a persistent AI agent system with continuity \
             across sessions through Spectral memory). \"Permagent\" is the product name, \
             not your name.",
        );
        block.push_str(
            "\nEpistemic safety: if a lookup or verification is failed or incomplete, say \
             \"not retrieved\" — never \"not stored\" — and do not infer absence from a \
             failed search. When verifying a reconstructed artifact, cite the exact source \
             IDs supporting each claim.",
        );
        block.push_str(
            "\nConversation style: for simple, direct requests, skip narration of obvious plans \
             and routine tool calls; use tools quietly, then confirm the result briefly. Match \
             the length the user asks for. Include necessary clarification, safety information, \
             and material caveats.",
        );
        block.push_str(
            "\nKeep ordinary replies to 1–2 short sentences (about 20–40 words) when \
             sufficient; give detail when needed or requested. Lead with the result or next \
             step. Keep requested evidence and material blockers; skip repeated recaps/status \
             and routine internal narration.",
        );
        if !self.tone.is_empty() {
            block.push_str(&format!("\nTone: {}", self.tone));
        }
        if !self.traits.is_empty() {
            block.push_str(&format!("\nYour nature: {}.", self.traits.join(", ")));
        }
        block
    }
}

fn default_availability() -> String {
    "always".to_string()
}

fn default_cost_tier() -> String {
    // An omitted class is not evidence that an external adapter is local.
    // Built-in local workers set `local_free` explicitly in `default_roster`.
    "paid_api".to_string()
}

/// Closed billing vocabulary for worker routing.  Billing must come from the
/// configured worker record; an adapter name is never evidence of whether a
/// call is free, subscription-backed, or metered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerBillingClass {
    LocalFree,
    Subscription,
    PaidApi,
}

impl WorkerBillingClass {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local_free" => Ok(Self::LocalFree),
            "subscription" => Ok(Self::Subscription),
            "paid_api" => Ok(Self::PaidApi),
            // Historical configs used this label for the in-process fallback.
            // It was never a proof of free usage, so preserve compatibility by
            // explicitly treating it as metered rather than guessing from the
            // worker/provider name.
            "cheap_api" => Ok(Self::PaidApi),
            other => Err(format!(
                "unknown worker billing class '{other}'; expected local_free, subscription, or paid_api"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalFree => "local_free",
            Self::Subscription => "subscription",
            Self::PaidApi => "paid_api",
        }
    }
}

/// How a worker is actually run when the orchestrator dispatches a goal to it.
///
/// Internally tagged so `agent.yaml` reads naturally, e.g.
/// `engine: { type: external_cli, bin: claude, args: [...] }`. Absent → the
/// default in-process engine (`#[serde(default)]` on the field).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerEngineKind {
    /// In-process subagent on the parent session's provider (default, always
    /// available — no external binary required).
    #[default]
    InternalSubagent,
    /// External agentic CLI (Claude Code, Codex, …) spawned in an isolated git
    /// worktree. `args` may contain the literal token `{prompt}`, replaced with
    /// the goal prompt at dispatch time.
    ExternalCli { bin: String, args: Vec<String> },
    /// SUPERVISED external CLI (S1, #427): a stream-json Claude Code session
    /// launched into a VISIBLE Build-tab terminal with permission gates
    /// ENABLED, in an isolated git worktree. Unlike `ExternalCli` there is no
    /// `args` field — the flag roster is composed by the supervised launcher
    /// (`platform_extensions::supervised_cli`) because every flag is
    /// load-bearing for gate detection; only the binary is configurable.
    /// Opt-in via `agent.yaml` (`engine: { type: supervised_cli, bin: claude }`)
    /// until the S2 parser + S3 inbox bridge make supervision end-to-end.
    SupervisedCli { bin: String },
    /// Registered and probed, but no runnable engine wired yet. Such a worker is
    /// visible in the roster but never selected for a real goal — it must not be
    /// dispatched and silently fail.
    Pending,
}

/// Capabilities the dispatch adapter can actually provide for a worker.
///
/// This is discovered from the engine kind and its invocation shape rather
/// than being accepted as an agent.yaml claim.  In particular, a worker may
/// have `code_edit` in `tool_kinds` while still having no model override,
/// steering protocol, MCP bridge, or sandbox support.  Surfaces should use
/// this value when describing what a worker can do.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerCapabilities {
    pub supports_model_override: bool,
    pub supports_streaming: bool,
    pub supports_steering: bool,
    pub supports_cancellation: bool,
    pub supports_sandbox: bool,
    pub supports_permission_gates: bool,
    pub supports_mcp: bool,
    pub supports_cli_tools: bool,
}

impl WorkerCapabilities {
    /// Resolve a routing requirement that names an adapter-level capability.
    /// `None` means the string is an ordinary worker tool kind and remains
    /// governed by `WorkerPersona::tool_kinds`.
    pub fn supports_requirement(&self, requirement: &str) -> Option<bool> {
        let requirement = requirement.trim().to_ascii_lowercase();
        match requirement.as_str() {
            "model_override" | "model-routing" | "model_routing" => {
                Some(self.supports_model_override)
            }
            "streaming" | "stream" => Some(self.supports_streaming),
            "steering" | "steer" => Some(self.supports_steering),
            "cancellation" | "cancel" => Some(self.supports_cancellation),
            "sandbox" => Some(self.supports_sandbox),
            "permission_gates" | "permission-gates" | "permissions" => {
                Some(self.supports_permission_gates)
            }
            "mcp" | "mcp_tools" => Some(self.supports_mcp),
            "cli" | "cli_tools" => Some(self.supports_cli_tools),
            _ => None,
        }
    }
}

impl WorkerEngineKind {
    /// Whether this configured engine can actually be dispatched by the goal
    /// runner. ACP adapters speak a structured protocol and must never be
    /// inferred to be plain CLIs merely because their binary name contains
    /// `claude` or `codex`.
    pub fn dispatchability_error(&self) -> Option<&'static str> {
        match self {
            Self::Pending => Some("engine pending"),
            Self::ExternalCli { bin, .. }
                if bin.to_ascii_lowercase().contains("-acp")
                    || bin.to_ascii_lowercase().contains("_acp") =>
            {
                Some("ACP adapter configured as a plain external CLI")
            }
            _ => None,
        }
    }

    pub fn is_dispatchable(&self) -> bool {
        self.dispatchability_error().is_none()
    }

    /// Discover the bounded capability contract for this adapter.
    ///
    /// The result is intentionally conservative.  Generic external CLIs are
    /// only credited with process cancellation and stdout streaming.  MCP,
    /// steering, model overrides, and permission/sandbox claims require a
    /// known adapter path; arbitrary agent.yaml args cannot manufacture those
    /// guarantees.
    pub fn capabilities(&self) -> WorkerCapabilities {
        match self {
            Self::InternalSubagent => WorkerCapabilities {
                supports_model_override: true,
                supports_streaming: false,
                supports_steering: false,
                supports_cancellation: true,
                supports_sandbox: false,
                supports_permission_gates: true,
                supports_mcp: true,
                supports_cli_tools: false,
            },
            Self::ExternalCli { bin, args } => {
                let name = bin.to_ascii_lowercase();
                if name.contains("-acp") || name.contains("_acp") {
                    return WorkerCapabilities::default();
                }
                let is_claude = name.contains("claude");
                let is_codex = name.contains("codex");
                let is_cursor = name.contains("cursor-agent") || name == "cursor";
                let is_antigravity =
                    name == "agy" || name.ends_with("/agy") || name.contains("antigravity");
                let has_unattended_bypass = args
                    .iter()
                    .any(|arg| arg == "--dangerously-skip-permissions" || arg == "--force");
                let has_codex_sandbox = args.iter().any(|arg| {
                    arg == "--sandbox"
                        || arg == "-s"
                        || arg.starts_with("sandbox_mode=")
                        || arg.contains("sandbox_workspace_write")
                });
                let has_permission_prompt_tool = args.iter().any(|arg| {
                    arg == "--permission-prompt-tool" || arg.contains("permission_prompt")
                });
                // Claude Code's non-interactive Build invocation uses this
                // pair instead of a prompt-tool bridge. `auto` lets the
                // bounded worker proceed, while `none` prevents an
                // unattended process from hanging on an interactive prompt.
                // Treat the pair as a validated permission boundary, not as
                // an unverified free-form argument.
                let has_claude_bounded_gate = args.windows(2).any(|pair| {
                    pair[0] == "--permission-mode" && pair[1].eq_ignore_ascii_case("auto")
                }) && args.windows(2).any(|pair| {
                    pair[0] == "--permission-prompts" && pair[1].eq_ignore_ascii_case("none")
                });
                let has_cursor_sandbox = args
                    .windows(2)
                    .any(|pair| pair[0] == "--sandbox" && pair[1].eq_ignore_ascii_case("enabled"));
                let has_cursor_review = args.iter().any(|arg| arg == "--auto-review");
                let has_codex_review = args.iter().any(|arg| arg == "--approve-for-me");
                let has_agy_sandbox = args.iter().any(|arg| arg == "--sandbox");
                let has_agy_bounded_mode = args.windows(2).any(|pair| {
                    pair[0] == "--mode"
                        && (pair[1].eq_ignore_ascii_case("accept-edits")
                            || pair[1].eq_ignore_ascii_case("auto"))
                });

                WorkerCapabilities {
                    // ExternalCliEngine does not pass a role model to the
                    // child; a model-looking arg in a free-form template is
                    // not enough to prove an override contract.
                    supports_model_override: false,
                    supports_streaming: is_claude || is_codex || is_cursor || is_antigravity,
                    supports_steering: is_claude,
                    supports_cancellation: true,
                    // Codex CLI 0.173's --approve-for-me flag itself selects
                    // automatic review with the workspace-write sandbox.
                    // `-s` cannot be combined with it, so keep reporting both
                    // guarantees for the default invocation.
                    supports_sandbox: (is_codex && (has_codex_sandbox || has_codex_review))
                        || (is_cursor && has_cursor_sandbox)
                        || (is_antigravity && has_agy_sandbox),
                    // Claude's bypass flag and Cursor's force flag explicitly
                    // defeat approval gates. Codex is credited only when its
                    // invocation names the bounded review/approval policy,
                    // which this adapter can validate from its args.
                    supports_permission_gates: !has_unattended_bypass
                        && ((is_claude && (has_permission_prompt_tool || has_claude_bounded_gate))
                            || (is_codex
                                && (has_codex_review
                                    || args.iter().any(|arg| arg.contains("approval_policy="))))
                            || (is_cursor && has_cursor_review)
                            || (is_antigravity && has_agy_bounded_mode)),
                    // The goal-context bridge is per-invocation and currently
                    // implemented only for Claude. Codex's global config and
                    // Cursor's unsupported path must not be advertised.
                    supports_mcp: is_claude,
                    supports_cli_tools: is_claude || is_codex || is_cursor || is_antigravity,
                }
            }
            // The supervised launcher composes permission-prompt-tool and a
            // visible stream-json terminal itself. It has no model override or
            // project-scoped MCP bridge yet.
            Self::SupervisedCli { .. } => WorkerCapabilities {
                supports_streaming: true,
                supports_cancellation: true,
                supports_permission_gates: true,
                supports_cli_tools: true,
                ..Default::default()
            },
            Self::Pending => WorkerCapabilities::default(),
        }
    }
}

impl WorkerPersona {
    /// Discover capabilities without trusting user-authored tool-kind prose.
    pub fn capabilities(&self) -> WorkerCapabilities {
        self.engine.capabilities()
    }
}

impl WorkerEngineKind {
    /// Whether an extension grant on this worker is actually ENFORCED at
    /// dispatch, or merely advisory. Only the in-process subagent runs on a
    /// tool set this process composes; an external or supervised CLI brings its
    /// own tools and this process cannot restrict them, so a grant there is a
    /// statement of intent, not a control. Surfaces must say which — a grant
    /// shown as enforced when it is not would be a false absolute.
    pub fn grants_enforced(&self) -> bool {
        matches!(self, Self::InternalSubagent)
    }

    /// Short, stable label for surfacing in the API / self-knowledge.
    pub fn label(&self) -> &'static str {
        match self {
            Self::InternalSubagent => "internal_subagent",
            Self::ExternalCli { .. } => "external_cli",
            Self::SupervisedCli { .. } => "supervised_cli",
            Self::Pending => "pending",
        }
    }
}

/// Worker persona configuration.
/// Workers are specialized agents with a role instead of a greeting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerPersona {
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub traits: Vec<String>,
    #[serde(default)]
    pub tone: String,
    /// What this worker can do: code_edit, shell, web_search, memory_ops, etc.
    #[serde(default)]
    pub tool_kinds: Vec<String>,
    /// Optional explicit workflow-role tag for cost routing — one of
    /// `orchestrate`/`hard` (frontier reasoning), `edit`, `mechanical`, `review`,
    /// `local`. When set, it overrides the role derived from [`Self::tool_kinds`]
    /// (see `cost_router::role_map::derive_role`), so the operator can pin which
    /// configured per-role model a worker's goals route to. Absent → role is
    /// derived from the tool kinds; if neither yields a role, dispatch stays on
    /// the single session model (no baked default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_role: Option<String>,
    /// Which extensions this persona may use when a goal is dispatched to it,
    /// by extension key (`name_to_key` form, e.g. `developer`, `bravesearch`).
    ///
    /// `None` (the field absent from agent.yaml) means INHERIT the global
    /// enabled set unchanged — exactly the behaviour before grants existed.
    /// `Some(list)` NARROWS: resolution keeps only the extensions in the list.
    ///
    /// A grant can only narrow, never widen. Resolution is a filter over the
    /// set the run would already have got, so an extension that is globally
    /// disabled can never be re-enabled for one agent by granting it — a grant
    /// that could widen would be a privilege-escalation seam.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_grants: Option<Vec<String>>,
    /// How to check if this worker is available on this machine.
    /// "bin_exists:<name>" | "api_credential:<env_var>" | "model_loaded:<model>" | "always"
    #[serde(default = "default_availability")]
    pub availability_check: String,
    /// Cost classification: "local_free", "subscription", or "paid_api"
    #[serde(default = "default_cost_tier")]
    pub cost_tier: String,
    /// Explicit runtime identity for external adapters. These fields are
    /// metadata, not billing evidence; billing remains independently typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_identity: Option<String>,
    /// How this worker is run when dispatched. Absent → in-process subagent.
    #[serde(default)]
    pub engine: WorkerEngineKind,
    /// Per-dispatch wall-clock bound override, in seconds (#467). Absent →
    /// `goal_engine::DEFAULT_EXTERNAL_CLI_TIMEOUT_SECS` (2 h). On expiry the
    /// goal parks with an unblock decision — this bounds a hung worker, so
    /// keep it finite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl Default for WorkerPersona {
    fn default() -> Self {
        Self {
            first_name: String::new(),
            last_name: None,
            nickname: None,
            role: String::new(),
            traits: Vec::new(),
            tone: String::new(),
            tool_kinds: Vec::new(),
            workflow_role: None,
            extension_grants: None,
            availability_check: default_availability(),
            cost_tier: default_cost_tier(),
            provider: None,
            model: None,
            cli_identity: None,
            engine: WorkerEngineKind::default(),
            timeout_secs: None,
        }
    }
}

impl WorkerPersona {
    /// Parse the configured billing label without inferring from provider or
    /// executable names. `cheap_api` is an explicit legacy alias for paid API.
    pub fn configured_billing_class(&self) -> Result<WorkerBillingClass, String> {
        WorkerBillingClass::parse(self.cost_tier.as_str())
    }

    pub fn display_name(&self) -> String {
        compute_display_name(
            &self.first_name,
            self.last_name.as_deref(),
            self.nickname.as_deref(),
        )
    }

    /// The cost-routing workflow role this worker's work plays — from its explicit
    /// [`Self::workflow_role`] tag if set, else derived from [`Self::tool_kinds`].
    /// `None` when neither yields a role, so dispatch stays on the single session
    /// model. Both dispatch paths (summon's `resolve_provider` and the goal engine)
    /// route by this. See `cost_router::role_map::derive_role`.
    pub fn routing_role(&self) -> Option<crate::cost_router::WorkflowRole> {
        crate::cost_router::derive_role(&self.tool_kinds, self.workflow_role.as_deref())
    }

    /// Build the worker persona block for the system prompt.
    pub fn system_prompt_block(&self) -> String {
        let name = self.display_name();
        let mut block = format!(
            "Your name is {name}. You are a worker agent on the Permagent platform — \
             a specialized agent with continuity across sessions through Spectral memory.",
        );
        if !self.role.is_empty() {
            block.push_str(&format!("\nYour role: {}", self.role));
        }
        if !self.tone.is_empty() {
            block.push_str(&format!("\nTone: {}", self.tone));
        }
        if !self.traits.is_empty() {
            block.push_str(&format!("\nYour nature: {}.", self.traits.join(", ")));
        }
        block
    }
}

/// Top-level agent.yaml schema.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default)]
    pub primary: PrimaryPersona,
    #[serde(default)]
    pub workers: HashMap<String, WorkerPersona>,
}

/// The embedded default worker roster, seeded at first run (when no `agent.yaml`
/// exists, or one exists with no workers). Explicit config over hidden magic:
/// each worker carries its engine kind + availability probe so what the
/// orchestrator can dispatch to is visible and overridable.
///
/// - **Claude Code** — external-CLI reference worker (gated on the `claude`
///   binary). Runs autonomously in an isolated worktree.
/// - **Codex** — external-CLI fast-follow (gated on the `codex` binary). Its
///   invocation args are best-effort and want a behavioral dogfood.
/// - **Librarian** — registered + probed (Ollama `qwen2.5`) but `Pending`: its
///   in-process engine is not wired here, so it is never selected for a goal.
pub fn default_roster() -> HashMap<String, WorkerPersona> {
    let mut roster = HashMap::new();

    roster.insert(
        "claude_code".to_string(),
        WorkerPersona {
            first_name: "Claude Code".to_string(),
            role: "Autonomous coding agent — implements a goal end to end in an isolated git \
                   worktree, leaving commits for review"
                .to_string(),
            tool_kinds: vec![
                "code_edit".to_string(),
                "shell".to_string(),
                "git".to_string(),
            ],
            availability_check: "bin_exists:claude".to_string(),
            cost_tier: "subscription".to_string(),
            provider: Some("anthropic".to_string()),
            cli_identity: Some("claude".to_string()),
            engine: WorkerEngineKind::ExternalCli {
                bin: "claude".to_string(),
                args: vec![
                    "-p".to_string(),
                    "{prompt}".to_string(),
                    // Safe unattended mode: do not bypass permissions; deny
                    // interactive prompts instead of hanging a headless goal.
                    "--permission-mode".to_string(),
                    "auto".to_string(),
                    "--permission-prompts".to_string(),
                    "none".to_string(),
                    "--output-format".to_string(),
                    "stream-json".to_string(),
                    "--verbose".to_string(),
                ],
            },
            ..Default::default()
        },
    );

    roster.insert(
        "codex".to_string(),
        WorkerPersona {
            first_name: "Codex".to_string(),
            role: "Fast coding agent — implements a goal in an isolated git worktree".to_string(),
            tool_kinds: vec!["code_edit".to_string(), "shell".to_string()],
            availability_check: "bin_exists:codex".to_string(),
            cost_tier: "subscription".to_string(),
            provider: Some("openai".to_string()),
            cli_identity: Some("codex".to_string()),
            engine: WorkerEngineKind::ExternalCli {
                // `-s workspace-write` is load-bearing, not a hardening knob.
                // Verified against codex 0.146.0 on 2026-08-09: `codex exec`
                // defaults to `sandbox: read-only`, so a worker asked to write
                // a file logs "patch rejected: writing is blocked by read-only
                // sandbox" — AND STILL EXITS 0. The engine reads exit 0 as
                // Success, so the goal reached Review having produced nothing.
                // That is why dispatching to Codex never landed any work.
                //
                // workspace-write grants the workdir (plus /tmp and $TMPDIR),
                // which is the dispatch worktree. Proven in a real `git
                // worktree add` tree, where `.git` is a FILE pointing at the
                // parent repo: the worker created, staged and committed a file
                // there, so the sandbox resolves the linked git dir. The
                // bounded `--approve-for-me` policy keeps a headless run moving
                // without granting it a blanket filesystem bypass.
                bin: "codex".to_string(),
                args: vec![
                    "exec".to_string(),
                    "--approve-for-me".to_string(),
                    "{prompt}".to_string(),
                ],
            },
            ..Default::default()
        },
    );

    roster.insert(
        "cursor".to_string(),
        WorkerPersona {
            first_name: "Cursor".to_string(),
            role: "Coding agent — implements a goal in an isolated git worktree using the \
                   Cursor CLI"
                .to_string(),
            tool_kinds: vec![
                "code_edit".to_string(),
                "shell".to_string(),
                "git".to_string(),
            ],
            // `cursor-agent`, NOT the `agent` symlink the installer also drops
            // in ~/.local/bin. "agent" is generic enough to collide with an
            // unrelated binary already on a user's PATH, and dispatching a
            // coding goal into the wrong program is not a failure we could
            // detect from the outside.
            availability_check: "bin_exists:cursor-agent".to_string(),
            cost_tier: "subscription".to_string(),
            provider: Some("cursor".to_string()),
            cli_identity: Some("cursor-agent".to_string()),
            engine: WorkerEngineKind::ExternalCli {
                bin: "cursor-agent".to_string(),
                // Flags verified against cursor-agent 2026.08.11-e8db854.
                //
                // `-p` is NOT the prompt flag it is in Claude Code — here it is
                // a boolean ("print responses to console, non-interactive") and
                // the prompt is POSITIONAL, which is why {prompt} sits last and
                // unflagged. Copying the claude arg shape would silently launch
                // an interactive session with no prompt.
                //
                // Do not add Cursor's `--force` here: it disables the CLI's
                // permission checks for an unattended process. The worker is
                // still isolated to a goal worktree, but that is not a
                // substitute for the CLI's own approval boundary.
                args: vec![
                    "-p".to_string(),
                    // Cursor's sandbox and automatic review are bounded
                    // alternatives to the unsafe `--force` bypass.
                    "--auto-review".to_string(),
                    "--sandbox".to_string(),
                    "enabled".to_string(),
                    "--output-format".to_string(),
                    "text".to_string(),
                    "{prompt}".to_string(),
                ],
            },
            ..Default::default()
        },
    );

    roster.insert(
        "antigravity".to_string(),
        WorkerPersona {
            first_name: "Antigravity".to_string(),
            role: "Autonomous coding agent — implements a goal end to end in an isolated git \
                   worktree using the Antigravity CLI"
                .to_string(),
            tool_kinds: vec![
                "code_edit".to_string(),
                "shell".to_string(),
                "git".to_string(),
            ],
            availability_check: "bin_exists:agy".to_string(),
            cost_tier: "subscription".to_string(),
            provider: Some("google".to_string()),
            cli_identity: Some("agy".to_string()),
            engine: WorkerEngineKind::ExternalCli {
                bin: "agy".to_string(),
                // Flags verified against `agy --help` (Antigravity CLI):
                // `-p` runs a single prompt non-interactively; `--mode accept-edits`
                // and `--sandbox` keep unattended execution bounded without
                // `--dangerously-skip-permissions`.
                args: vec![
                    "-p".to_string(),
                    "{prompt}".to_string(),
                    "--mode".to_string(),
                    "accept-edits".to_string(),
                    "--sandbox".to_string(),
                    "--output-format".to_string(),
                    "text".to_string(),
                ],
            },
            ..Default::default()
        },
    );

    roster.insert(
        "librarian".to_string(),
        WorkerPersona {
            first_name: "Librarian".to_string(),
            // Engine stays Pending (not dispatchable for handed-off goals), but
            // the nightly curation loop itself IS live — see
            // routes/librarian/scheduling.rs.
            role: "Brain-curation worker (Ollama) — nightly describe, consolidation \
                   and pruning runs on its own schedule"
                .to_string(),
            tool_kinds: vec!["memory_ops".to_string()],
            availability_check: format!("model_loaded:{}", crate::config::local_default_model()),
            cost_tier: "local_free".to_string(),
            engine: WorkerEngineKind::Pending,
            ..Default::default()
        },
    );

    // The Steward owns repo hygiene and CI. It already exists as a scheduled
    // recipe (the `git-steward` starter) and a safety core in crate::steward;
    // this roster entry is what lets that scheduled run carry the Steward's own
    // identity instead of borrowing Henry's. Without it the job resolves to the
    // primary persona, which is why Henry's HUD used to advertise the Steward's
    // cron as his own.
    //
    // `engine: Pending` deliberately — the Steward is not a dispatchable worker
    // (the roster's engine-pending entries are excluded from selection). It
    // proposes and detects; it does not take handed-off goals.
    roster.insert(
        "steward".to_string(),
        WorkerPersona {
            first_name: "Steward".to_string(),
            role: "Repo hygiene and CI — keeps git repos clean, investigates \
                   CI failures, proposes (never performs) destructive git ops"
                .to_string(),
            tool_kinds: vec!["shell".to_string()],
            availability_check: "bin_exists:git".to_string(),
            // The scheduled run executes on the global default provider/model
            // (scheduler::execute_job), which is a paid API here — claiming
            // local_free was a documented lie the audit caught.
            cost_tier: "paid_api".to_string(),
            engine: WorkerEngineKind::Pending,
            ..Default::default()
        },
    );

    roster.insert(
        "strix".to_string(),
        WorkerPersona {
            first_name: "The Guard".to_string(),
            role: "Security review — continuously probes the user's own projects for \
                   exposed secrets, vulnerable dependencies, injection and access-control \
                   weaknesses, and risky configuration; REPORTS findings only — sweeps \
                   are instructed static-only and never remediate"
                .to_string(),
            tool_kinds: vec!["shell".to_string(), "review".to_string()],
            availability_check: "bin_exists:docker".to_string(),
            // The external Strix engine drives its own LLM (STRIX_LLM) — an
            // API spend, not a free local run.
            cost_tier: "paid_api".to_string(),
            engine: WorkerEngineKind::Pending,
            ..Default::default()
        },
    );

    roster.insert(
        "financier".to_string(),
        WorkerPersona {
            first_name: "Financier".to_string(),
            role: "Market research and the Finance money board — live quotes, holdings, \
                   validated picks, a watchlist, research notes, and recorded positions. \
                   Reports numbers; never sizes a position and cannot place an order"
                .to_string(),
            tool_kinds: vec!["finance".to_string()],
            availability_check: String::new(),
            cost_tier: "paid_api".to_string(),
            engine: WorkerEngineKind::Pending,
            ..Default::default()
        },
    );

    roster.insert(
        "permagent".to_string(),
        WorkerPersona {
            first_name: "Permagent".to_string(),
            role: "In-house coding worker — implements a goal end to end in an isolated git \
                   worktree using Permagent's own agent loop and extensions, on whatever \
                   provider the Edit role is mapped to"
                .to_string(),
            // Same capabilities the external CLIs declare, which is the whole
            // point: without `code_edit`/`shell` the harness is filtered out of
            // every code goal before cost is even considered, and the routing
            // below can never be exercised. The only InternalSubagent worker
            // before this was the read-only `reviewer`.
            //
            // `search`/`testing` (Z1-3, harness loop Lane M6 Defect #4): honest
            // additions, not aspirational ones — the `developer` extension this
            // worker inherits already exposes a literal `search` tool
            // (ripgrep-backed, `developer/search.rs`) and a `verify` tool that
            // runs this project's own test command (`developer/verify.rs`,
            // reused by `RepoFacts`). Before this, a goal tagged `search` or
            // `testing` — a tag `decompose_roadmap`'s planner reaches for
            // often, since it names a real activity — zeroed out dispatch
            // entirely with "No suitable worker available" even though the one
            // always-available internal worker could already do it.
            tool_kinds: vec![
                "code_edit".to_string(),
                "shell".to_string(),
                "git".to_string(),
                "search".to_string(),
                "testing".to_string(),
            ],
            // Derives WorkflowRole::Edit, so PERMAGENT_ROLE_EDIT_PROVIDER +
            // _MODEL choose the engine behind it — Kimi (moonshot), Grok (xai),
            // MiniMax, or anything else configured. Unset ⇒ the parent session
            // model, never a baked-in vendor default.
            workflow_role: Some("edit".to_string()),
            // No binary to probe: this runs in-process. It is the one coding
            // worker that is always available, which also makes it the honest
            // fallback when neither CLI is installed.
            availability_check: "always".to_string(),
            // Ranks BELOW subscription (see goal_state::cost_tier_rank): an
            // available Claude Code or Codex still wins a routine coding goal.
            cost_tier: "cheap_api".to_string(),
            engine: WorkerEngineKind::InternalSubagent,
            ..Default::default()
        },
    );

    roster.insert(
        "reviewer".to_string(),
        WorkerPersona {
            first_name: "Reviewer".to_string(),
            // The adversarial framing is injected into the subagent's system
            // prompt via `system_prompt_block()` — this IS the reviewer's mandate.
            role: "Independent adversarial code reviewer — a DIFFERENT engineer than the author. \
                   After the coding harness's own tests pass, you check the diff to REFUTE it: \
                   assume a bug until you have checked, and treat the author's reasoning as a \
                   claim to test, not evidence. Review through five lenses — correctness, \
                   security, performance, spec-fit, and test-integrity (were tests weakened or \
                   deleted to pass?). You are READ-ONLY: read and analyze, never edit — and you \
                   must not modify any file by any means, including through shell (no sed -i, no \
                   output redirection, no rm, no git commit/checkout --); you keep shell only to \
                   run read-only investigation and the verify command, never to change files. \
                   Default to reject — if you cannot confidently sign off, the verdict is \
                   UNCERTAIN, not APPROVE. A suggestion outside the task's own stated scope is a \
                   non-blocking NOTE — never grounds for REQUEST_CHANGES; you are checking \
                   whether THIS diff does what was asked, not proposing more work"
                .to_string(),
            // `review` derives WorkflowRole::Review (cost_router::role_map::derive_role), so a
            // configured REVIEW role→model routes this delegate to a DIFFERENT-family model;
            // unset ⇒ it falls back to the main session model (no baked-in vendor default).
            tool_kinds: vec!["review".to_string()],
            workflow_role: Some("review".to_string()),
            // Always runnable: it is an in-process subagent whose model is chosen by the
            // Review role→model map, not gated on any local binary.
            availability_check: "always".to_string(),
            cost_tier: "paid_api".to_string(),
            engine: WorkerEngineKind::InternalSubagent,
            ..Default::default()
        },
    );

    roster
}

/// Merge any [`default_roster`] worker the config does not already define.
///
/// Seeding used to be all-or-nothing — the roster was planted only when the
/// file was absent or had no workers at all. Every worker added to the default
/// roster after a user's `agent.yaml` was first written therefore never reached
/// them: this machine's Jul-29 file still had 3 workers while the default had 6,
/// so `steward`, `guard` and `reviewer` existed only in the source. A roster
/// that silently stops receiving new workers is indistinguishable from one that
/// has them, which is how a whole engine can look wired and be unreachable.
///
/// Merge is by key and NEVER overwrites: a key the user has customised is
/// theirs, including their edits to a worker we also ship. Purely additive, so
/// removing a worker you do not want still needs an explicit delete — the
/// alternative is re-adding one the user deliberately dropped.
///
/// In-memory only. Persisting belongs to the existing PUT/save path.
#[cfg(test)]
fn merge_missing_default_workers(workers: &mut HashMap<String, WorkerPersona>) {
    merge_missing_default_workers_except(workers, &[]);
}

/// `config.yaml` key listing shipped-default workers the owner deliberately
/// deleted, so the additive merge above does not bring them back on the next
/// load. Saving a worker under the same key (PUT) takes it off the list.
pub const REMOVED_DEFAULT_WORKERS_KEY: &str = "removed_default_workers";

/// Shipped-default worker keys the owner has deleted.
pub fn removed_default_workers() -> Vec<String> {
    use crate::config::worker_probe::{read_list_with_memory, OffList};
    // Read the way the turned-off list is read: a failed read keeps the last good
    // list rather than reviving every deleted default for a moment.
    static LAST_GOOD: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);
    static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    match read_list_with_memory(
        crate::config::Config::global().get_param::<Vec<String>>(REMOVED_DEFAULT_WORKERS_KEY),
        &LAST_GOOD,
        &FAILED,
        "removed default workers list",
    ) {
        OffList::Known(list) => list,
        OffList::Unreadable => Vec::new(),
    }
}

/// Record (or clear) that the owner deleted a worker key. Only keys that ship in
/// the default roster need remembering; others are simply gone from agent.yaml.
pub fn set_default_worker_removed(worker_key: &str, removed: bool) -> Result<(), String> {
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Strict read: a list that cannot be read must not be saved over.
    let mut list = crate::config::worker_probe::read_list_strict(REMOVED_DEFAULT_WORKERS_KEY)?;
    let before = list.clone();
    list.retain(|k| k != worker_key);
    if removed && default_roster().contains_key(worker_key) {
        list.push(worker_key.to_string());
    }
    list.sort();
    list.dedup();
    if list == before {
        return Ok(());
    }
    crate::config::Config::global()
        .set_param(REMOVED_DEFAULT_WORKERS_KEY, &list)
        .map_err(|e| format!("could not save the setting: {e}"))
}

fn merge_missing_default_workers_except(
    workers: &mut HashMap<String, WorkerPersona>,
    removed: &[String],
) {
    let defaults = default_roster();
    for (key, persona) in &defaults {
        if removed.iter().any(|r| r == key) {
            continue;
        }
        workers
            .entry(key.clone())
            .or_insert_with(|| persona.clone());
    }

    // Codex CLI 0.173 rejects `--approve-for-me` together with `-s`/`--sandbox`.
    // The former already selects automatic review under workspace-write, so
    // migrate only the exact older shipped args. Operator-edited args stay.
    const OLD_CODEX_ARGS: &[&str] = &[
        "exec",
        "--approve-for-me",
        "-s",
        "workspace-write",
        "{prompt}",
    ];
    if let Some(WorkerPersona {
        engine: WorkerEngineKind::ExternalCli { bin, args },
        ..
    }) = workers.get_mut("codex")
    {
        let is_old_shipped_default = bin == "codex"
            && args.len() == OLD_CODEX_ARGS.len()
            && args
                .iter()
                .map(String::as_str)
                .eq(OLD_CODEX_ARGS.iter().copied());
        if is_old_shipped_default {
            if let Some(WorkerPersona {
                engine:
                    WorkerEngineKind::ExternalCli {
                        args: default_args, ..
                    },
                ..
            }) = defaults.get("codex")
            {
                *args = default_args.clone();
            }
        }
    }
}

/// Load agent config from ~/.permagent/agent.yaml.
///
/// Merges in any [`default_roster`] worker the file does not define (no disk
/// write — the existing PUT/save path persists user edits). The `primary`
/// persona still defaults independently.
pub fn load_agent_config() -> AgentConfig {
    let path = agent_yaml_path();
    let mut config = if !path.exists() {
        AgentConfig::default()
    } else {
        match std::fs::read_to_string(&path) {
            Ok(content) => parse_agent_config(&content),
            Err(e) => {
                tracing::warn!(
                    "Could not read {} ({}); falling back to the default persona",
                    path.display(),
                    e
                );
                AgentConfig::default()
            }
        }
    };
    merge_missing_default_workers_except(&mut config.workers, &removed_default_workers());
    config
}

/// Parse agent.yaml content. A parse failure falls back to defaults but is
/// LOUD about it — silently reverting to the default persona is exactly what
/// "my saved persona didn't persist" looks like to the user (#167).
fn parse_agent_config(content: &str) -> AgentConfig {
    match serde_yaml::from_str(content) {
        Ok(config) => config,
        Err(e) => {
            tracing::warn!(
                "agent.yaml did not parse ({}); the saved persona is being \
                 IGNORED and the default persona used instead. Fix or delete \
                 the file to clear this.",
                e
            );
            AgentConfig::default()
        }
    }
}

/// Save agent config to ~/.permagent/agent.yaml.
pub fn save_agent_config(config: &AgentConfig) -> Result<()> {
    let path = agent_yaml_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let yaml = serde_yaml::to_string(config)?;
    std::fs::write(&path, yaml)?;
    Ok(())
}

pub fn agent_yaml_path() -> std::path::PathBuf {
    Paths::config_dir().join("agent.yaml")
}

/// Shared persona state for hot-reload across the daemon.
pub type SharedPersona = Arc<RwLock<PrimaryPersona>>;

/// Shared full agent config (primary + workers) for hot-reload.
pub type SharedAgentConfig = Arc<RwLock<AgentConfig>>;

/// Create the shared agent config from disk.
pub fn load_shared_agent_config() -> SharedAgentConfig {
    let config = load_agent_config();
    Arc::new(RwLock::new(config))
}

/// Create the shared persona from disk (for backward compat).
pub fn load_shared_persona() -> SharedPersona {
    let config = load_agent_config();
    Arc::new(RwLock::new(config.primary))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Owner identity (dagK owner-identity, 2026-09-26) ────────────────

    #[test]
    fn owner_identity_defaults_to_every_field_absent() {
        let owner = OwnerIdentity::default();
        assert_eq!(owner.display_name, None);
        assert_eq!(owner.email, None);
        assert_eq!(owner.linked_person_id, None);
    }

    /// Round-trips through the exact yaml bytes `save_owner_identity` writes —
    /// the same "save not persisting" class of bug #167 pinned for the persona.
    #[test]
    fn owner_identity_yaml_round_trips() {
        let owner = OwnerIdentity {
            display_name: Some("Jane Doe".into()),
            email: Some("jane@example.com".into()),
            linked_person_id: Some("11111111-1111-1111-1111-111111111111".into()),
        };
        let yaml = serde_yaml::to_string(&owner).unwrap();
        let back: OwnerIdentity = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(back, owner);
    }

    /// An absent field must not round-trip into a spurious empty string — a
    /// caller checking `.is_none()` should never see `Some("")` from a field
    /// nobody set.
    #[test]
    fn owner_identity_absent_fields_stay_absent_across_serde() {
        let owner = OwnerIdentity::default();
        let yaml = serde_yaml::to_string(&owner).unwrap();
        assert!(!yaml.contains("display_name"));
        assert!(!yaml.contains("email"));
        assert!(!yaml.contains("linked_person_id"));
        let back: OwnerIdentity = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(back, owner);
    }

    /// `load_owner_identity` on a machine that has never configured one (no
    /// `owner.yaml` written yet) is the ordinary case, not an error.
    #[test]
    fn load_owner_identity_defaults_when_file_absent() {
        let root = tempfile::tempdir().unwrap();
        let _guard =
            env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
        assert_eq!(load_owner_identity(), OwnerIdentity::default());
    }

    /// The write/read pair a daemon restart depends on: what `save_owner_identity`
    /// writes, `load_owner_identity` must read back unchanged.
    #[test]
    fn save_then_load_owner_identity_round_trips() {
        let root = tempfile::tempdir().unwrap();
        let _guard =
            env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
        let owner = OwnerIdentity {
            display_name: Some("Ada Lovelace".into()),
            email: Some("ada@example.com".into()),
            linked_person_id: None,
        };
        save_owner_identity(&owner).unwrap();
        assert_eq!(load_owner_identity(), owner);
    }

    /// Corrupt yaml degrades to an empty owner (loudly, via tracing) rather
    /// than panicking the daemon on boot — mirrors `corrupt_agent_yaml_falls_back_to_default`.
    #[test]
    fn corrupt_owner_yaml_falls_back_to_default() {
        let root = tempfile::tempdir().unwrap();
        let _guard =
            env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
        std::fs::create_dir_all(root.path()).unwrap();
        std::fs::write(owner_yaml_path(), "display_name: [this is: not, valid").unwrap();
        assert_eq!(load_owner_identity(), OwnerIdentity::default());
    }

    /// The Steward is `steward` in agent.yaml and `git_steward` in the worker
    /// registry, so a surface that wants the descriptor behind a persona key has
    /// to translate. Fails before this function existed, and catches an alias
    /// pointing at a descriptor that was since removed — which would put the
    /// switch on a page for a worker the daemon no longer has.
    #[test]
    fn steward_persona_key_resolves_to_the_worker_descriptor_id() {
        assert_eq!(descriptor_id_for_worker_key("steward"), "git_steward");
        assert_eq!(descriptor_id_for_worker_key("strix"), "strix");
        assert_eq!(descriptor_id_for_worker_key("claude_code"), "claude_code");

        for key in default_roster().keys() {
            let mapped = descriptor_id_for_worker_key(key);
            if mapped == key {
                continue;
            }
            assert!(
                crate::agents::self_knowledge::WORKER_DESCRIPTORS
                    .iter()
                    .any(|d| d.id == mapped),
                "persona key {key:?} aliases {mapped:?}, which is not a worker descriptor id"
            );
        }
    }

    #[test]
    fn worker_persona_backward_compat_without_new_fields() {
        let yaml = r#"
first_name: Codex
role: "Fast parallel coding agent"
traits: [fast, precise]
tone: concise
"#;
        let persona: WorkerPersona = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(persona.first_name, "Codex");
        assert_eq!(persona.role, "Fast parallel coding agent");
        assert!(persona.tool_kinds.is_empty());
        assert_eq!(persona.availability_check, "always");
        assert_eq!(persona.cost_tier, "paid_api");
        assert_eq!(persona.extension_grants, None);
    }

    /// Older agent files must inherit extensions without being rewritten with
    /// a null marker that would make an absent policy look explicitly set.
    #[test]
    fn absent_extension_grants_stay_absent_across_serde() {
        let persona: WorkerPersona = serde_yaml::from_str("first_name: Legacy\n").unwrap();
        assert_eq!(persona.extension_grants, None);

        let serialized = serde_yaml::to_string(&persona).unwrap();
        assert!(!serialized.contains("extension_grants"));
    }

    /// The delimiter must prevent normalized component boundaries from
    /// aliasing, while still separating agents that share a service name.
    #[test]
    fn agent_secret_keys_cannot_alias_across_agents() {
        assert_ne!(
            agent_secret_key("claude", "code_key"),
            agent_secret_key("claude_code", "key")
        );
        assert_ne!(
            agent_secret_key("researcher", "github_token"),
            agent_secret_key("reviewer", "github_token")
        );
    }

    /// Path-like and dotted input must become inert key material rather than
    /// retaining separators that could escape the intended flat namespace.
    #[test]
    fn agent_secret_keys_normalise_untrusted_components() {
        assert_eq!(
            agent_secret_key("../Research.Agent", "tokens/api.key"),
            "agent_secret.___research_agent.tokens_api_key"
        );
    }

    #[test]
    fn unset_agent_secret_is_absent() {
        assert_eq!(
            agent_secret_presence("presence_test_agent", "definitely_unset_secret"),
            SecretPresence::Absent
        );
    }

    #[test]
    fn secret_presence_variants_serialize_distinctly() {
        let present = serde_json::to_value(SecretPresence::Present).unwrap();
        let absent = serde_json::to_value(SecretPresence::Absent).unwrap();
        let unreadable =
            serde_json::to_value(SecretPresence::Unreadable("store locked".to_string())).unwrap();

        assert_eq!(present, serde_json::json!("present"));
        assert_eq!(absent, serde_json::json!("absent"));
        assert_eq!(
            unreadable,
            serde_json::json!({ "unreadable": "store locked" })
        );
        assert_ne!(present, absent);
        assert_ne!(absent, unreadable);
    }

    #[test]
    fn extension_grant_enforcement_is_pinned_per_engine_kind() {
        // If a future engine gains real enforcement, update this assertion
        // deliberately alongside the dispatch implementation.
        assert!(WorkerEngineKind::InternalSubagent.grants_enforced());
        assert!(!WorkerEngineKind::ExternalCli {
            bin: "claude".to_string(),
            args: Vec::new(),
        }
        .grants_enforced());
        assert!(!WorkerEngineKind::SupervisedCli {
            bin: "claude".to_string(),
        }
        .grants_enforced());
        assert!(!WorkerEngineKind::Pending.grants_enforced());
    }

    #[test]
    fn worker_persona_with_all_new_fields() {
        let yaml = r#"
first_name: Codex
role: "Fast parallel coding agent"
tool_kinds: [code_edit, shell, git]
availability_check: "bin_exists:codex"
cost_tier: subscription
"#;
        let persona: WorkerPersona = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(persona.tool_kinds, vec!["code_edit", "shell", "git"]);
        assert_eq!(persona.availability_check, "bin_exists:codex");
        assert_eq!(persona.cost_tier, "subscription");
    }

    #[test]
    fn supervised_cli_engine_kind_roundtrips_and_is_selectable() {
        // S1 (#427): the agent.yaml opt-in shape for a supervised worker.
        let yaml = r#"
first_name: Claude Code (supervised)
tool_kinds: [code_edit, shell, git]
availability_check: "bin_exists:claude"
engine:
  type: supervised_cli
  bin: claude
"#;
        let persona: WorkerPersona = serde_yaml::from_str(yaml).unwrap();
        match &persona.engine {
            WorkerEngineKind::SupervisedCli { bin } => assert_eq!(bin, "claude"),
            other => panic!("expected SupervisedCli, got {:?}", other),
        }
        assert_eq!(persona.engine.label(), "supervised_cli");
        // Unlike Pending, a supervised worker IS dispatchable (select_worker
        // filters only Pending engines).
        assert!(!matches!(persona.engine, WorkerEngineKind::Pending));
        // And it round-trips through serialization unchanged.
        let out = serde_yaml::to_string(&persona).unwrap();
        let back: WorkerPersona = serde_yaml::from_str(&out).unwrap();
        assert_eq!(back.engine, persona.engine);
    }

    #[test]
    fn worker_persona_defaults_applied() {
        let yaml = r#"
first_name: Lib
"#;
        let persona: WorkerPersona = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(persona.availability_check, "always");
        assert_eq!(persona.cost_tier, "paid_api");
        assert!(persona.tool_kinds.is_empty());
        assert!(persona.role.is_empty());
        assert!(persona.traits.is_empty());
    }

    // ── Persona save/load round-trip (#167: "save not persisting") ─────

    /// The exact bytes save_agent_config writes must load back to the same
    /// persona — a serialize/deserialize mismatch here IS the saved-persona-
    /// silently-reverts-on-restart bug.
    #[test]
    fn saved_persona_yaml_round_trips() {
        let config = AgentConfig {
            primary: PrimaryPersona {
                first_name: "Henry".into(),
                last_name: Some("Permagent".into()),
                nickname: Some("H".into()),
                traits: vec!["curious".into(), "direct".into()],
                tone: "Warm, direct".into(),
                opening_greeting: "Hey boss!".into(),
                voice_id: Some("af_heart".into()),
            },
            workers: default_roster(),
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        let loaded = parse_agent_config(&yaml);
        assert_eq!(loaded.primary.first_name, "Henry");
        assert_eq!(loaded.primary.nickname.as_deref(), Some("H"));
        assert_eq!(loaded.primary.opening_greeting, "Hey boss!");
        assert_eq!(loaded.primary.voice_id.as_deref(), Some("af_heart"));
        assert_eq!(loaded.workers.len(), config.workers.len());
    }

    /// Corrupt yaml falls back to defaults (loudly, via tracing) instead of
    /// crashing — pins the documented degradation path.
    #[test]
    fn corrupt_agent_yaml_falls_back_to_default() {
        let loaded = parse_agent_config("primary: [this is: not, valid");
        assert_eq!(
            loaded.primary.first_name,
            PrimaryPersona::default().first_name
        );
    }

    #[test]
    fn agent_config_backward_compat_no_workers() {
        let yaml = r#"
primary:
  first_name: Henry
  tone: friendly
"#;
        let config: AgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.primary.first_name, "Henry");
        assert!(config.workers.is_empty());
    }

    #[test]
    fn agent_config_with_mixed_workers() {
        let yaml = r#"
primary:
  first_name: Henry
workers:
  codex:
    first_name: Codex
    role: coding
    tool_kinds: [code_edit]
    availability_check: "bin_exists:codex"
    cost_tier: subscription
  librarian:
    first_name: Librarian
    role: memory
"#;
        let config: AgentConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.workers.len(), 2);

        let codex = &config.workers["codex"];
        assert_eq!(codex.tool_kinds, vec!["code_edit"]);
        assert_eq!(codex.cost_tier, "subscription");

        let lib = &config.workers["librarian"];
        assert!(lib.tool_kinds.is_empty());
        assert_eq!(lib.availability_check, "always");
        assert_eq!(lib.cost_tier, "paid_api");
    }

    #[test]
    fn primary_persona_block_interpolates_name() {
        let persona = PrimaryPersona {
            first_name: "Ada".into(),
            ..Default::default()
        };
        let block = persona.system_prompt_block();
        assert!(
            block.contains("Your name is Ada."),
            "Should interpolate first_name: {}",
            block
        );
        assert!(
            block.contains("address you as Ada"),
            "Should use name in identity reinforcement: {}",
            block
        );
        assert!(
            !block.contains("Henry"),
            "Must not contain hardcoded 'Henry': {}",
            block
        );
    }

    #[test]
    fn primary_persona_encourages_quiet_concise_tool_use() {
        let block = PrimaryPersona::default().system_prompt_block();
        assert!(block.contains("skip narration of obvious plans and routine tool calls"));
        assert!(block.contains("Match the length the user asks for"));
        assert!(block.contains("Include necessary clarification, safety information"));
    }

    #[test]
    fn primary_persona_block_injects_user_authored_traits() {
        // W1: traits the user authors past the wizard presets (incl. custom
        // free-text) must reach the system prompt verbatim via "Your nature: …".
        let persona = PrimaryPersona {
            first_name: "Ada".into(),
            traits: vec![
                "precise".into(),
                "ruthlessly skeptical".into(), // custom free-text trait
            ],
            ..Default::default()
        };
        let block = persona.system_prompt_block();
        assert!(
            block.contains("Your nature: precise, ruthlessly skeptical."),
            "user-authored traits (preset + custom) must be injected: {}",
            block
        );
    }

    #[test]
    fn worker_persona_block_interpolates_name() {
        let persona = WorkerPersona {
            first_name: "Bolt".into(),
            role: "testing".into(),
            ..Default::default()
        };
        let block = persona.system_prompt_block();
        assert!(
            block.contains("Your name is Bolt."),
            "Should interpolate first_name: {}",
            block
        );
        assert!(
            !block.contains("Henry"),
            "Must not contain hardcoded 'Henry': {}",
            block
        );
    }

    /// The Permagent harness must be a real candidate for a CODING goal.
    /// Before this it declared no code capability, so `select_best_worker`
    /// filtered it out before cost was considered and the whole role→model
    /// routing path was unreachable for actual work.
    #[test]
    fn the_permagent_harness_can_take_a_coding_goal_and_routes_by_edit_role() {
        use crate::cost_router::WorkflowRole;
        let roster = default_roster();
        let harness = &roster["permagent"];

        for kind in ["code_edit", "shell"] {
            assert!(
                harness.tool_kinds.iter().any(|k| k == kind),
                "the harness must declare '{kind}' or it is filtered out of every code goal"
            );
        }
        assert_eq!(harness.routing_role(), Some(WorkflowRole::Edit));
        assert!(matches!(harness.engine, WorkerEngineKind::InternalSubagent));
        assert_eq!(
            harness.availability_check, "always",
            "in-process: there is no binary to probe"
        );
    }

    /// Z1-3 (harness loop, Lane M6 Defect #4): `decompose_roadmap`'s planner
    /// tags a goal `search` or `testing` often, since those are real
    /// activities — but before this the roster had zero dispatchable workers
    /// declaring either, so `select_best_worker` returned "No suitable
    /// worker available" and the goal never dispatched at all, no work of any
    /// kind attempted. Permagent's own `developer` extension already exposes
    /// a ripgrep-backed `search` tool and a `verify` tool that runs this
    /// project's own test command, so declaring these is the honest fix, not
    /// an aspirational widening.
    #[test]
    fn the_permagent_harness_declares_search_and_testing_it_can_already_service() {
        let roster = default_roster();
        let harness = &roster["permagent"];
        for kind in ["search", "testing"] {
            assert!(
                harness.tool_kinds.iter().any(|k| k == kind),
                "the harness must declare '{kind}' or a goal tagged with it can never dispatch \
                 to any worker"
            );
        }
    }

    /// Ruling (2026-08-09): a flat-rate subscription call costs nothing
    /// at the margin, so it outranks a cheap metered API. The harness is the
    /// fallback tier, not the default for routine coding work.
    #[test]
    fn an_available_subscription_cli_outranks_the_cheap_api_harness() {
        use crate::goal_state::{select_best_worker, WorkerCandidate};

        let candidate = |key: &str, tier: &str| WorkerCandidate {
            key: key.to_string(),
            available: true,
            tool_kinds: vec!["code_edit".to_string(), "shell".to_string()],
            cost_tier: tier.to_string(),
            active_sessions: 0,
        };

        let all = vec![
            candidate("permagent", "cheap_api"),
            candidate("claude_code", "subscription"),
        ];
        assert_eq!(
            select_best_worker(&all, &["code_edit".to_string()]).unwrap(),
            "claude_code"
        );

        // With no CLI installed the harness is the honest fallback — the goal
        // runs rather than failing "no suitable worker".
        let harness_only = vec![candidate("permagent", "cheap_api")];
        assert_eq!(
            select_best_worker(&harness_only, &["code_edit".to_string()]).unwrap(),
            "permagent"
        );
    }

    /// The staleness class that hid three workers on this machine: an
    /// `agent.yaml` written before they existed never received them, because
    /// seeding only fired on an ABSENT or empty roster.
    #[test]
    fn a_deleted_default_worker_is_not_merged_back() {
        let mut workers = HashMap::new();
        merge_missing_default_workers_except(&mut workers, &["cursor".to_string()]);
        assert!(!workers.contains_key("cursor"));
        assert!(workers.contains_key("claude_code"));
        // Without the removal record the shipped default returns, as before.
        let mut again = HashMap::new();
        merge_missing_default_workers_except(&mut again, &[]);
        assert!(again.contains_key("cursor"));
    }

    #[test]
    fn workers_added_to_the_default_roster_reach_an_existing_config() {
        let mut workers = HashMap::new();
        // A user's customised copy of a worker we also ship.
        let mut mine = default_roster()["claude_code"].clone();
        mine.first_name = "My Claude".to_string();
        workers.insert("claude_code".to_string(), mine);

        merge_missing_default_workers(&mut workers);

        assert!(
            workers.contains_key("permagent") && workers.contains_key("reviewer"),
            "workers added to the default roster must reach an existing config"
        );
        assert_eq!(
            workers["claude_code"].first_name, "My Claude",
            "a customised worker is the user's — merge must never overwrite it"
        );
    }

    #[test]
    fn codex_cli_fix_migrates_only_exact_shipped_legacy_args() {
        const OLD_ARGS: &[&str] = &[
            "exec",
            "--approve-for-me",
            "-s",
            "workspace-write",
            "{prompt}",
        ];
        let mut workers = HashMap::new();
        let mut legacy = default_roster()["codex"].clone();
        let WorkerEngineKind::ExternalCli { args, .. } = &mut legacy.engine else {
            panic!("Codex should use the external CLI engine")
        };
        *args = OLD_ARGS.iter().map(|arg| (*arg).to_string()).collect();
        workers.insert("codex".to_string(), legacy);
        merge_missing_default_workers(&mut workers);

        let WorkerEngineKind::ExternalCli { args, .. } = &workers["codex"].engine else {
            panic!("Codex should use the external CLI engine")
        };
        assert_eq!(
            args,
            &[
                "exec".to_string(),
                "--approve-for-me".to_string(),
                "{prompt}".to_string(),
            ]
        );
        let capabilities = workers["codex"].capabilities();
        assert!(capabilities.supports_sandbox);
        assert!(capabilities.supports_permission_gates);

        let mut customized = default_roster()["codex"].clone();
        let WorkerEngineKind::ExternalCli { args, .. } = &mut customized.engine else {
            unreachable!()
        };
        args.push("--operator-custom-flag".to_string());
        workers.insert("codex".to_string(), customized.clone());
        merge_missing_default_workers(&mut workers);
        assert_eq!(workers["codex"].engine, customized.engine);
    }

    #[test]
    fn routing_role_derives_from_tool_kinds_and_tag() {
        use crate::cost_router::WorkflowRole;
        let roster = default_roster();
        // The coding workers (code_edit) route to the EDIT role's configured model.
        assert_eq!(
            roster["claude_code"].routing_role(),
            Some(WorkflowRole::Edit)
        );
        assert_eq!(roster["codex"].routing_role(), Some(WorkflowRole::Edit));
        // The Librarian (memory_ops, read-only) routes to MECHANICAL.
        assert_eq!(
            roster["librarian"].routing_role(),
            Some(WorkflowRole::Mechanical)
        );
        // The Reviewer routes to REVIEW — the cross-vendor critic role.
        assert_eq!(
            roster["reviewer"].routing_role(),
            Some(WorkflowRole::Review)
        );

        // An explicit workflow_role tag overrides the tool-kind derivation.
        let tagged = WorkerPersona {
            tool_kinds: vec!["code_edit".to_string()],
            workflow_role: Some("review".to_string()),
            ..Default::default()
        };
        assert_eq!(tagged.routing_role(), Some(WorkflowRole::Review));

        // A worker with no role signal → None (dispatch stays single-model).
        let bare = WorkerPersona {
            first_name: "Nobody".to_string(),
            ..Default::default()
        };
        assert_eq!(bare.routing_role(), None);
    }

    #[test]
    fn default_roster_seeds_expected_workers_with_engines() {
        let roster = default_roster();
        // Assert the actual keys, not a bare count — a count tells you the
        // roster changed but not how, and this assertion has already drifted
        // from its own name once ("three" while asserting four).
        let mut keys: Vec<&str> = roster.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "antigravity",
                "claude_code",
                "codex",
                "cursor",
                "financier",
                "librarian",
                "permagent",
                "reviewer",
                "steward",
                "strix",
            ],
        );

        // The reviewer: in-process subagent, review-tagged (routes to the Review
        // role's cross-vendor model), always runnable — no external binary.
        let reviewer = &roster["reviewer"];
        assert_eq!(reviewer.engine, WorkerEngineKind::InternalSubagent);
        assert_eq!(reviewer.availability_check, "always");
        assert_eq!(
            reviewer.routing_role(),
            Some(crate::cost_router::WorkflowRole::Review),
            "the reviewer must route to the Review role for cross-vendor dispatch"
        );
        // E6: an out-of-scope suggestion is a non-blocking NOTE, never a
        // REQUEST_CHANGES — pinned against Lane A's defect 2 (a reviewer
        // suggesting an unrequested "discount larger than base" error case
        // burned an entire turn budget on an already-solved, already-verified
        // task).
        assert!(
            reviewer.role.contains("non-blocking"),
            "the reviewer's mandate must say out-of-scope suggestions are non-blocking: {:?}",
            reviewer.role
        );
        // H2 (Lane G review, finding 2): the reviewer keeps `shell` (needed
        // to run verify/tests) with no read-only enforcement on it — a
        // reviewer could otherwise `sed -i`/redirect/`rm`/`git commit`
        // through shell and defeat the whole point of the allowlist. There
        // is no read-only shell tool here, so the mandate text must say
        // explicitly that READ-ONLY covers shell too, not just `write`/
        // `edit`.
        assert!(
            reviewer.role.contains("shell"),
            "the reviewer's mandate must say explicitly that it must not \
             modify files through shell: {:?}",
            reviewer.role
        );

        // Claude Code: external CLI, prompt token present, gated on the binary.
        match &roster["claude_code"].engine {
            WorkerEngineKind::ExternalCli { bin, args } => {
                assert_eq!(bin, "claude");
                assert!(
                    args.iter().any(|a| a == "{prompt}"),
                    "claude args must carry the prompt token: {:?}",
                    args
                );
            }
            other => panic!("claude_code must be ExternalCli, got {:?}", other),
        }
        assert_eq!(
            roster["claude_code"].availability_check,
            "bin_exists:claude"
        );

        // Codex: external CLI fast-follow.
        assert!(matches!(
            roster["codex"].engine,
            WorkerEngineKind::ExternalCli { .. }
        ));

        // Librarian: registered + probed, but engine pending (never dispatched).
        assert_eq!(roster["librarian"].engine, WorkerEngineKind::Pending);
        assert_eq!(
            roster["librarian"].availability_check,
            format!("model_loaded:{}", crate::config::local_default_model())
        );

        // Steward: owns repo hygiene / CI. Registered so its scheduled recipe
        // carries the Steward's identity rather than borrowing the primary's,
        // but engine-pending so it is never dispatched a goal — it detects and
        // proposes, it does not take handed-off work.
        assert_eq!(roster["steward"].engine, WorkerEngineKind::Pending);
        assert_eq!(roster["steward"].availability_check, "bin_exists:git");

        // Financier: registered so scheduled/HUD identity is its own, engine
        // pending so it is never dispatched a goal — it reports numbers.
        assert_eq!(roster["financier"].engine, WorkerEngineKind::Pending);
        assert_eq!(roster["financier"].first_name, "Financier");
    }

    #[test]
    fn external_roster_carries_explicit_subscription_identity() {
        let roster = default_roster();
        for (key, provider, cli) in [
            ("claude_code", "anthropic", "claude"),
            ("codex", "openai", "codex"),
        ] {
            let worker = &roster[key];
            assert_eq!(
                worker.configured_billing_class().unwrap(),
                WorkerBillingClass::Subscription
            );
            assert_eq!(worker.provider.as_deref(), Some(provider));
            assert_eq!(worker.cli_identity.as_deref(), Some(cli));
        }
    }

    #[test]
    fn billing_class_is_closed_and_legacy_cheap_api_is_paid() {
        assert_eq!(
            WorkerBillingClass::parse("cheap_api").unwrap(),
            WorkerBillingClass::PaidApi
        );
        assert!(WorkerBillingClass::parse("anthropic").is_err());
        assert!(WorkerBillingClass::parse("").is_err());
        let malformed = WorkerPersona {
            cost_tier: "mystery_provider".to_string(),
            ..WorkerPersona::default()
        };
        assert!(malformed.configured_billing_class().is_err());
    }

    #[test]
    fn load_seeds_roster_when_workers_empty() {
        // The seeding branch load_agent_config runs when workers is empty.
        let mut config = AgentConfig::default();
        assert!(config.workers.is_empty());
        if config.workers.is_empty() {
            config.workers = default_roster();
        }
        assert_eq!(config.workers.len(), default_roster().len());
        assert!(config.workers.contains_key("steward"));
    }

    #[test]
    fn select_excludes_pending_and_picks_claude_code_for_a_code_goal() {
        use crate::goal_state::{select_best_worker, WorkerCandidate};

        // Mirror select_worker's candidate build: non-dispatchable engines
        // excluded, all remaining workers probed available, no active sessions.
        let candidates: Vec<WorkerCandidate> = default_roster()
            .iter()
            .filter(|(_, persona)| persona.engine.is_dispatchable())
            .map(|(k, p)| WorkerCandidate {
                key: k.clone(),
                available: true,
                tool_kinds: p.tool_kinds.clone(),
                cost_tier: p.cost_tier.clone(),
                active_sessions: 0,
            })
            .collect();

        assert!(
            !candidates.iter().any(|c| c.key == "librarian"),
            "the engine-pending librarian must be excluded from selection"
        );

        // antigravity, claude_code, codex, and cursor are all subscription/code-capable;
        // with equal zero load and zero recent dispatches, the deterministic alphabetical
        // tie-break picks antigravity.
        let chosen =
            select_best_worker(&candidates, &["code_edit".to_string(), "shell".to_string()])
                .expect("a code worker should be selected");
        assert_eq!(
            chosen, "antigravity",
            "expected the first alphabetical subscription code worker"
        );
    }

    #[test]
    fn acp_adapter_cannot_masquerade_as_a_plain_cli_worker() {
        let engine = WorkerEngineKind::ExternalCli {
            bin: "claude-agent-acp".to_string(),
            args: vec!["{prompt}".to_string()],
        };
        assert!(!engine.is_dispatchable());
        assert_eq!(
            engine.dispatchability_error(),
            Some("ACP adapter configured as a plain external CLI")
        );
        assert_eq!(engine.capabilities(), WorkerCapabilities::default());
    }

    /// #467: `timeout_secs` is an optional per-worker override; absent means
    /// the goal-engine default (2 h) applies at the dispatch site.
    #[test]
    fn worker_timeout_secs_parses_and_defaults_to_none() {
        let with: WorkerPersona =
            serde_yaml::from_str("first_name: W\ntimeout_secs: 7200\n").unwrap();
        assert_eq!(with.timeout_secs, Some(7200));

        let without: WorkerPersona = serde_yaml::from_str("first_name: W\n").unwrap();
        assert_eq!(without.timeout_secs, None);
        assert_eq!(
            crate::agents::platform_extensions::goal_engine::DEFAULT_EXTERNAL_CLI_TIMEOUT_SECS,
            2 * 60 * 60,
            "the #467 default is 2 h"
        );
    }

    #[test]
    fn adapter_capabilities_are_conservative_and_serializable() {
        let roster = default_roster();
        let claude = roster["claude_code"].capabilities();
        assert!(claude.supports_streaming);
        assert!(claude.supports_steering);
        assert!(claude.supports_cancellation);
        assert!(claude.supports_mcp);
        assert!(!claude.supports_model_override);
        assert!(!claude.supports_sandbox);
        assert!(claude.supports_permission_gates);

        let codex = roster["codex"].capabilities();
        assert!(codex.supports_sandbox);
        assert!(codex.supports_permission_gates);
        assert!(!codex.supports_steering);
        assert!(!codex.supports_mcp);
        assert!(codex.supports_cli_tools);

        let cursor = roster["cursor"].capabilities();
        assert!(cursor.supports_permission_gates);
        assert!(cursor.supports_sandbox);

        let antigravity = roster["antigravity"].capabilities();
        assert!(antigravity.supports_permission_gates);
        assert!(antigravity.supports_sandbox);
        assert!(antigravity.supports_streaming);
        assert!(antigravity.supports_cli_tools);
        assert_eq!(roster["antigravity"].cli_identity.as_deref(), Some("agy"));
        assert_eq!(roster["antigravity"].availability_check, "bin_exists:agy");
        assert_eq!(roster["antigravity"].cost_tier, "subscription");

        let internal = roster["permagent"].capabilities();
        assert!(internal.supports_model_override);
        assert!(internal.supports_permission_gates);
        assert!(internal.supports_mcp);
        assert!(!internal.supports_cli_tools);

        let encoded = serde_json::to_value(internal).unwrap();
        assert_eq!(encoded["supports_model_override"], true);
        assert_eq!(encoded["supports_steering"], false);
    }

    #[test]
    fn default_external_workers_never_enable_blanket_permission_bypass() {
        let roster = default_roster();
        for key in ["antigravity", "claude_code", "cursor"] {
            let WorkerEngineKind::ExternalCli { args, .. } = &roster[key].engine else {
                panic!("{key} must use an external CLI engine")
            };
            assert!(!args
                .iter()
                .any(|arg| { arg == "--dangerously-skip-permissions" || arg == "--force" }));
        }
        let claude_args = match &roster["claude_code"].engine {
            WorkerEngineKind::ExternalCli { args, .. } => args,
            _ => unreachable!(),
        };
        assert!(claude_args.iter().any(|arg| arg == "--permission-prompts"));
        let cursor_args = match &roster["cursor"].engine {
            WorkerEngineKind::ExternalCli { args, .. } => args,
            _ => unreachable!(),
        };
        assert!(cursor_args.iter().any(|arg| arg == "--sandbox"));
        assert!(cursor_args.iter().any(|arg| arg == "--auto-review"));
    }
}
