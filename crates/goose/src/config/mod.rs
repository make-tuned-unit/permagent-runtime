pub mod agent_identity;
pub mod base;
mod candidate;
pub mod declarative_providers;
pub mod dev_roots;
mod experiments;
pub mod extensions;
pub mod gmail_oauth;
pub mod goose_mode;
pub mod home_server;
#[cfg(test)]
mod identity_name_guard;
pub mod local_model;
mod migrations;
pub mod model_roles;
pub mod paths;
pub mod permission;
pub mod search_path;
pub mod secret_source;
pub mod secure_fs;
pub mod signup_nanogpt;
pub mod signup_openrouter;
pub mod signup_tetrate;
pub mod voice_model;
pub mod worker_probe;
pub mod worker_quota;
use std::collections::HashMap;

pub use crate::agents::ExtensionConfig;
pub use base::{
    keyring_service, keyring_service_choice, keyring_service_choice_for, keyring_service_for_root,
    Config, ConfigError, KeyringServiceChoice, KEYRING_SERVICE_ENV,
};
pub use candidate::Candidates;
pub use declarative_providers::DeclarativeProviderConfig;
pub use declarative_providers::{DeclarativeCostTier, ProviderBillingOverride};
pub use experiments::ExperimentManager;
pub use extensions::{
    extension_is_grantable, get_all_extension_names, get_all_extensions, get_enabled_extensions,
    get_extension_by_name, get_warnings, is_extension_enabled, name_to_key,
    narrow_extensions_for_agent, remove_extension, resolve_extensions_for_agent,
    resolve_extensions_for_new_session, set_extension, set_extension_enabled, ExtensionEntry,
};
pub use goose_mode::GooseMode;
pub use local_model::{
    local_default_model, resolve_local_default_model, DEFAULT_LOCAL_MODEL, LOCAL_DEFAULT_MODEL_KEY,
};
pub use model_roles::{
    assess_harness_coordinator, assess_harness_coordinator_in, effective_harness_route,
    effective_harness_route_from_config, gate_harness_coordinator, gate_harness_coordinator_in,
    harness_provider_fallback_allowed, harness_provider_fallback_allowed_from_config,
    resolve_role_model, role_model_from_config, trusted_default_models, CoordinatorEligibility,
    EffectiveHarnessRoute, HarnessGateDecision, HarnessGateOutcome, ModelRole,
    ProviderAvailability, RoleContext, RoleModel, RoleModelSource, RoleResolution,
    DEFAULT_TRUSTED_DEFAULT_MODELS, HARNESS_COORDINATOR_MIN_ORCHESTRATION,
    HARNESS_PROVIDER_FALLBACK_KEY, TRUSTED_DEFAULT_MODELS_KEY,
};
pub use permission::PermissionManager;
pub use secret_source::{SecretSource, SecretSourceError};
pub use signup_nanogpt::configure_nanogpt;
pub use signup_openrouter::configure_openrouter;
pub use signup_tetrate::configure_tetrate;
pub use voice_model::{
    default_voice_model, default_voice_model_for, voice_model_from_config, voice_preferences,
    VoiceModel, VoiceModelSource, DEFAULT_VOICE_MODEL_ID, DEFAULT_VOICE_PROVIDER_ID,
    VOICE_MODEL_KEY, VOICE_PROVIDER_KEY,
};

pub use extensions::DEFAULT_DISPLAY_NAME;
pub use extensions::DEFAULT_EXTENSION;
pub use extensions::DEFAULT_EXTENSION_DESCRIPTION;
pub use extensions::DEFAULT_EXTENSION_TIMEOUT;

pub use crate::workspace_trust::{
    is_workspace_trusted, list_trusted_workspaces, trust_workspace, untrust_workspace,
    WorkspaceTrustError, WorkspaceTrustStore,
};

/// The Ollama endpoint the local **batch** workers (Librarian describe/annotate/
/// entity passes, Reader summarize) talk to. Defaults to a local Ollama; set
/// `PERMAGENT_OLLAMA_HOST` to offload this heavy, latency-tolerant LLM work to a
/// bigger or pooled machine — the first, verified increment of the batch tier of
/// the mesh-inference epic (#306). Fully reversible: unset ⇒ localhost, i.e.
/// today's behavior exactly. A trailing slash is trimmed so callers can append
/// `/api/generate` uniformly.
/// Resolution order is ENV first, then `~/.permagent/config.yaml` — which is
/// what `Config::get_param` does for the uppercased key. An existing
/// `PERMAGENT_OLLAMA_HOST` export therefore behaves exactly as before; the
/// config file is a new, additional place to set it.
///
/// That second route is the one that actually works on macOS. The daemon is
/// spawned by Permagent.app, which launchd starts without ever reading a shell
/// profile, so an `export` in `.zshrc` can never reach it. The only env route
/// was `launchctl setenv`, which does not survive a reboot — meaning the
/// Librarian would silently fall back to `http://localhost:11434` and retry a
/// port with nothing behind it. A config key is durable.
pub fn ollama_host() -> String {
    resolve_ollama_host(
        Config::global()
            .get_param::<String>("PERMAGENT_OLLAMA_HOST")
            .ok(),
    )
}

/// The ONE resolver for the local Ollama base URL (`http://host:port`, no
/// trailing slash). Honours `OLLAMA_HOST` (environment first, then
/// `config.yaml`, the same lookup the `ollama` provider uses); a bare host gets
/// `http://`, and `localhost` gets the default port. With nothing set it is
/// `http://localhost:11434`. Every caller that needs "where is Ollama" should
/// use this rather than spelling the address.
pub fn ollama_base_url() -> String {
    crate::cost_router::recommend::ollama_base_url(
        Config::global().get_param::<String>("OLLAMA_HOST").ok(),
    )
}

/// Optional Librarian-only inference endpoint (`PERMAGENT_LIBRARIAN_ENDPOINT`).
///
/// When set, the Librarian's describe passes go here instead of the mesh
/// pool / `PERMAGENT_OLLAMA_HOST`, so a larger model served by a different
/// engine (today: a two-machine `llama-server` split of Qwen3.8-27B, which
/// serves `http://127.0.0.1:8081` — it moved off :8080 on 2026-08-25 because
/// the Finance Picker's Flask scanner owns that port) can do the nightly
/// archiving without touching the app's other Ollama uses. Unset means today's
/// behaviour exactly. Trailing slashes are stripped.
pub fn librarian_endpoint() -> Option<String> {
    Config::global()
        .get_param::<String>("PERMAGENT_LIBRARIAN_ENDPOINT")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

/// Wire protocol spoken by [`librarian_endpoint`]: `"llamacpp"` (default —
/// llama-server's OpenAI-compatible `/v1/chat/completions`) or `"ollama"`
/// (an Ollama `/api/generate` host that is not the app-wide one).
pub fn librarian_backend() -> String {
    Config::global()
        .get_param::<String>("PERMAGENT_LIBRARIAN_BACKEND")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "llamacpp".to_string())
}

/// Optional decision-judge provider id (`PERMAGENT_DECISION_JUDGE_PROVIDER`).
///
/// This key space is the decision module's **own namespace**. It is
/// deliberately not a `WorkflowRole`, and the ids configured here are never
/// registered through `providers::create`.
pub fn decision_judge_provider() -> Option<String> {
    resolve_decision_judge_provider(
        Config::global()
            .get_param::<String>("PERMAGENT_DECISION_JUDGE_PROVIDER")
            .ok(),
    )
}

/// Optional decision-judge model id (`PERMAGENT_DECISION_JUDGE_MODEL`).
///
/// This key space is the decision module's **own namespace**. It is
/// deliberately not a `WorkflowRole`, and the ids configured here are never
/// registered through `providers::create`.
pub fn decision_judge_model() -> Option<String> {
    resolve_decision_judge_model(
        Config::global()
            .get_param::<String>("PERMAGENT_DECISION_JUDGE_MODEL")
            .ok(),
    )
}

/// Optional decision-judge endpoint (`PERMAGENT_DECISION_JUDGE_ENDPOINT`).
///
/// This key space is the decision module's **own namespace**. It is
/// deliberately not a `WorkflowRole`, and the ids configured here are never
/// registered through `providers::create`.
pub fn decision_judge_endpoint() -> Option<String> {
    resolve_decision_judge_endpoint(
        Config::global()
            .get_param::<String>("PERMAGENT_DECISION_JUDGE_ENDPOINT")
            .ok(),
    )
}

/// Optional billing declaration (`PERMAGENT_DECISION_JUDGE_BILLING`).
/// Only `systemone` honors `local_free`; otherwise paid accounting applies.
/// Declaring your server free grants no permission to send private data:
/// locality is checked separately and is unchanged by this setting.
pub fn decision_judge_billing() -> Option<String> {
    resolve_decision_judge_provider(
        Config::global()
            .get_param::<String>("PERMAGENT_DECISION_JUDGE_BILLING")
            .ok(),
    )
}

/// Optional per-provider billing overrides (`provider_billing_overrides`).
///
/// Each entry is keyed by declarative provider id and applies only when
/// `endpoint` exactly matches the resolved effective endpoint.
pub fn provider_billing_overrides() -> HashMap<String, ProviderBillingOverride> {
    Config::global()
        .get_param::<HashMap<String, ProviderBillingOverride>>("provider_billing_overrides")
        .unwrap_or_default()
}

/// Is the Apple on-device Foundation Models backend allowed to serve work
/// (`PERMAGENT_APPLE_FM_ENABLED`)?
///
/// Defaults to **on**: it costs nothing per call and keeps the prompt on the
/// machine, and every consumer of it falls back cleanly when it cannot serve.
/// The escape hatch exists for the case the default cannot cover — preferring
/// a larger local model's output quality over a free one's.
///
/// This is a permission, not a promise. It says the backend may be *tried*;
/// whether it can actually serve a given call is probed against the running
/// system at call time.
pub fn apple_fm_enabled() -> bool {
    Config::global()
        .get_param::<String>("PERMAGENT_APPLE_FM_ENABLED")
        .ok()
        .map(|s| {
            !matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
        .unwrap_or(true)
}

/// Explicit path to the `permagent-applefm` sidecar
/// (`PERMAGENT_APPLE_FM_SIDECAR`), for a layout the default search does not
/// cover. Unset means the ordinary search: next to the running executable,
/// then the source tree.
pub fn apple_fm_sidecar_override() -> Option<String> {
    Config::global()
        .get_param::<String>("PERMAGENT_APPLE_FM_SIDECAR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Pure core of [`ollama_host`], split out so it is unit-testable without
/// touching the process-global environment (env-mutating tests flake under
/// parallel `cargo test`).
fn resolve_ollama_host(raw: Option<String>) -> String {
    raw.map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://localhost:11434".to_string())
}

fn resolve_decision_judge_provider(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn resolve_decision_judge_model(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn resolve_decision_judge_endpoint(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod ollama_host_tests {
    use super::resolve_ollama_host;

    #[test]
    fn defaults_to_localhost_when_unset_or_blank() {
        assert_eq!(resolve_ollama_host(None), "http://localhost:11434");
        assert_eq!(
            resolve_ollama_host(Some("   ".to_string())),
            "http://localhost:11434"
        );
    }

    #[test]
    fn uses_configured_host_and_trims() {
        assert_eq!(
            resolve_ollama_host(Some("http://mini.local:11434/".to_string())),
            "http://mini.local:11434"
        );
        assert_eq!(
            resolve_ollama_host(Some("  http://box:11434 ".to_string())),
            "http://box:11434"
        );
    }
}

#[cfg(test)]
mod decision_judge_config_tests {
    use super::{
        resolve_decision_judge_endpoint, resolve_decision_judge_model,
        resolve_decision_judge_provider,
    };

    #[test]
    #[serial_test::serial]
    fn billing_reads_its_own_key_and_normalizes() {
        let key = "PERMAGENT_DECISION_JUDGE_BILLING";
        let previous = std::env::var_os(key);
        std::env::set_var(key, "  LOCAL_FREE  ");
        let free = super::decision_judge_billing();
        std::env::set_var(key, "   ");
        let blank = super::decision_judge_billing();
        match previous {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
        assert_eq!(free, Some("local_free".to_string()));
        assert_eq!(blank, None);
    }

    #[test]
    fn provider_is_lowercased_and_blank_is_unset() {
        assert_eq!(resolve_decision_judge_provider(None), None);
        assert_eq!(
            resolve_decision_judge_provider(Some("   ".to_string())),
            None
        );
        assert_eq!(
            resolve_decision_judge_provider(Some("  JeV  ".to_string())),
            Some("jev".to_string())
        );
    }

    #[test]
    fn model_is_trimmed_and_blank_is_unset() {
        assert_eq!(resolve_decision_judge_model(None), None);
        assert_eq!(resolve_decision_judge_model(Some("   ".to_string())), None);
        assert_eq!(
            resolve_decision_judge_model(Some("  jev-latest  ".to_string())),
            Some("jev-latest".to_string())
        );
    }

    #[test]
    fn endpoint_trims_trailing_slashes_and_blank_is_unset() {
        assert_eq!(resolve_decision_judge_endpoint(None), None);
        assert_eq!(
            resolve_decision_judge_endpoint(Some("   ".to_string())),
            None
        );
        assert_eq!(
            resolve_decision_judge_endpoint(Some("http://127.0.0.1:8000/".to_string())),
            Some("http://127.0.0.1:8000".to_string())
        );
    }
}
