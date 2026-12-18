//! The VOICE model — which model answers a spoken turn.
//!
//! A voice turn wants something a chat turn does not: the first spoken syllable,
//! fast. `docs/research/VOICE_LATENCY_AND_ORB_2026-08-25.md` measured the live
//! path at a 7.4 s median time-to-first-token — 73 % of a 10.6 s
//! speech-end→first-audio — because the session model is a reasoning model that
//! thinks before every spoken word, including one-line social replies.
//! `docs/research/VOICE_MODEL_BENCH_2026-08-25.md` then measured the
//! alternatives on the real prompt and the real 124 tool schemas. This module is
//! where its answer is configured.
//!
//! ## The rules, and why
//!
//! - **There IS a default here, and it is deliberate.** Unlike
//!   [`crate::cost_router::role_map`] — which routes delegated work and must never
//!   pick a vendor on the user's behalf — the voice path has measured winners and
//!   a user who is waiting out loud. [`default_voice_model`] is the most
//!   preferred of them; [`resolve_voice_model`] picks the first of
//!   [`voice_preferences`] whose provider the user has configured (a key
//!   present), and reports [`VoiceModelSource::Default`] when it applies so the
//!   log says plainly which model is speaking and why. When none of them is
//!   usable there is no voice default and the spoken turn runs on the session
//!   model (`None`), exactly as if `voice_model: session` were set. A default
//!   that needs a key the user lacks is never returned.
//! - **Setting both keys overrides it.** Provider and model together, or not at
//!   all: a half-configured pair falls back to the default and says so
//!   ([`VoiceModelSource::HalfConfigured`]), because routing a spoken turn to a
//!   provider with no model fails in the middle of someone talking.
//! - **`session` turns it off.** Either key set to `session` (or `off` / `none`)
//!   means "answer voice on the session model", which is the pre-bench behaviour.
//!   Without this there would be no way back to one model for everything.
//! - **Voice only.** These keys are read on the voice reply path and nowhere else.
//!   The chat path keeps `GOOSE_PROVIDER`/`GOOSE_MODEL`, untouched.
//!
//! Pure core plus a thin IO wrapper, so the precedence logic is unit-testable
//! without the process-global config.

use super::model_roles::ProviderAvailability;
use serde::{Deserialize, Serialize};

/// Config key holding the voice provider id (e.g. `custom_deepseek`).
pub const VOICE_PROVIDER_KEY: &str = "voice_provider";

/// Config key holding the voice model id (e.g. `deepseek-chat`).
pub const VOICE_MODEL_KEY: &str = "voice_model";

/// Values that mean "no separate voice model — use the session model".
const DISABLE_VALUES: &[&str] = &["session", "off", "none"];

/// A resolved voice route: the concrete provider+model a spoken turn goes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceModel {
    pub provider: String,
    pub model: String,
}

/// Provider id of the measured default. See [`default_voice_model`].
pub const DEFAULT_VOICE_PROVIDER_ID: &str = "custom_deepseek";
/// Model id of the measured default. See [`default_voice_model`].
pub const DEFAULT_VOICE_MODEL_ID: &str = "deepseek-chat";

/// The cost-honest voice default (2026-08-25, re-read independently of the
/// Anthropic-authored flip). Of seven candidates, only DeepSeek Chat and Claude
/// Haiku 4.5 skipped a reasoning block. Haiku is faster (warm p90 1070 ms vs
/// 1885 ms) and had zero silent turns in 40 against DeepSeek's one, but it costs
/// 4.1× per turn — past the ~2× gate the same bench originally held. The first
/// write-up therefore made Haiku an opt-in; a follow-up flipped the default to
/// Haiku. This constant restores the gate the measurement was held to.
///
/// Haiku remains one config edit away if the wait matters more than the bill:
///
/// ```yaml
/// voice_provider: anthropic
/// voice_model: claude-haiku-4-5-20251001
/// ```
///
/// See `docs/research/VOICE_MODEL_BENCH_2026-08-25.md`.
pub fn default_voice_model() -> VoiceModel {
    VoiceModel {
        provider: DEFAULT_VOICE_PROVIDER_ID.to_string(),
        model: DEFAULT_VOICE_MODEL_ID.to_string(),
    }
}

/// Where a resolved voice route came from — carried so the caller can log it
/// rather than leaving the operator to guess which model answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceModelSource {
    /// Both keys were set by the operator.
    Configured,
    /// Nothing was set; the measured default applies.
    Default,
    /// Exactly one key was set. The default applies and the caller should WARN —
    /// this is a typo or an unfinished edit, not an intention.
    HalfConfigured,
}

/// The measured voice preference order: the only two candidates that skipped
/// a reasoning block in the bench. Most-preferred first.
pub fn voice_preferences() -> Vec<VoiceModel> {
    vec![
        default_voice_model(),
        VoiceModel {
            provider: "anthropic".to_string(),
            model: "claude-haiku-4-5-20251001".to_string(),
        },
    ]
}

/// Pure: the first voice preference whose provider is usable.
pub fn default_voice_model_for(availability: &ProviderAvailability) -> Option<VoiceModel> {
    voice_preferences()
        .into_iter()
        .find(|p| availability.is_usable(&p.provider))
}

/// Pure: resolve the voice route from a key reader, with provider
/// availability detected live.
///
/// `None` means the spoken turn should run on the session model: the operator
/// turned the voice model off (`session` / `off` / `none`), or nothing
/// configured can serve the measured default.
pub fn resolve_voice_model(
    read: impl Fn(&str) -> Option<String>,
) -> Option<(VoiceModel, VoiceModelSource)> {
    resolve_voice_model_in(read, &ProviderAvailability::live())
}

/// [`resolve_voice_model`] over an explicit [`ProviderAvailability`].
pub fn resolve_voice_model_in(
    read: impl Fn(&str) -> Option<String>,
    availability: &ProviderAvailability,
) -> Option<(VoiceModel, VoiceModelSource)> {
    let value = |key: &str| {
        read(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let provider = value(VOICE_PROVIDER_KEY);
    let model = value(VOICE_MODEL_KEY);

    let disabled = |v: &Option<String>| {
        v.as_ref()
            .is_some_and(|v| DISABLE_VALUES.contains(&v.to_lowercase().as_str()))
    };
    if disabled(&provider) || disabled(&model) {
        return None;
    }

    match (provider, model) {
        (Some(provider), Some(model)) => {
            Some((VoiceModel { provider, model }, VoiceModelSource::Configured))
        }
        (None, None) => {
            default_voice_model_for(availability).map(|m| (m, VoiceModelSource::Default))
        }
        _ => default_voice_model_for(availability).map(|m| (m, VoiceModelSource::HalfConfigured)),
    }
}

/// The voice route, read from the process-global config
/// (`~/.permagent/config.yaml`, or the matching environment variables).
pub fn voice_model_from_config() -> Option<(VoiceModel, VoiceModelSource)> {
    let config = crate::config::Config::global();
    resolve_voice_model(|key| config.get_param::<String>(key).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    // Precedence tests run with every provider usable; availability tests
    // below pin it explicitly.
    fn resolve_voice_model(
        read: impl Fn(&str) -> Option<String>,
    ) -> Option<(VoiceModel, VoiceModelSource)> {
        resolve_voice_model_in(read, &ProviderAvailability::all())
    }

    fn reader(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    #[test]
    fn nothing_configured_uses_the_measured_default() {
        let (route, source) = resolve_voice_model(reader(&[])).expect("default applies");
        assert_eq!(route, default_voice_model());
        assert_eq!(source, VoiceModelSource::Default);
    }

    #[test]
    fn both_keys_set_overrides_the_default() {
        let (route, source) = resolve_voice_model(reader(&[
            (VOICE_PROVIDER_KEY, "minimax"),
            (VOICE_MODEL_KEY, "MiniMax-M2.7-highspeed"),
        ]))
        .expect("configured route");
        assert_eq!(
            route,
            VoiceModel {
                provider: "minimax".to_string(),
                model: "MiniMax-M2.7-highspeed".to_string(),
            }
        );
        assert_eq!(source, VoiceModelSource::Configured);
    }

    #[test]
    fn a_half_configured_pair_falls_back_to_the_default_and_says_so() {
        for pairs in [
            vec![(VOICE_PROVIDER_KEY, "custom_deepseek")],
            vec![(VOICE_MODEL_KEY, "deepseek-chat")],
        ] {
            let (route, source) = resolve_voice_model(reader(&pairs)).expect("default applies");
            assert_eq!(route, default_voice_model());
            assert_eq!(source, VoiceModelSource::HalfConfigured);
        }
    }

    #[test]
    fn session_off_and_none_turn_the_voice_model_off() {
        for value in ["session", "off", "none", "SESSION", " Off "] {
            assert_eq!(
                resolve_voice_model(reader(&[(VOICE_MODEL_KEY, value)])),
                None,
                "{value} should disable the voice model"
            );
            assert_eq!(
                resolve_voice_model(reader(&[(VOICE_PROVIDER_KEY, value)])),
                None,
                "{value} should disable the voice model"
            );
        }
    }

    #[test]
    fn empty_and_whitespace_values_are_unset_not_a_provider_named_space() {
        let (route, source) = resolve_voice_model(reader(&[
            (VOICE_PROVIDER_KEY, "   "),
            (VOICE_MODEL_KEY, ""),
        ]))
        .expect("default applies");
        assert_eq!(route, default_voice_model());
        assert_eq!(source, VoiceModelSource::Default);
    }

    #[test]
    fn values_are_trimmed_so_a_pasted_id_still_routes() {
        let (route, _) = resolve_voice_model(reader(&[
            (VOICE_PROVIDER_KEY, "  minimax \n"),
            (VOICE_MODEL_KEY, " MiniMax-M2.7-highspeed "),
        ]))
        .expect("configured route");
        assert_eq!(route.provider, "minimax");
        assert_eq!(route.model, "MiniMax-M2.7-highspeed");
    }

    /// Round-trip through the real config layer, not just the pure resolver: the
    /// keys the Settings UI writes are the keys the voice path reads. It uses its
    /// own `Config` over a temp file, not the process-global one, which other
    /// tests in this binary read and write concurrently.
    #[test]
    fn config_round_trip_writes_and_reads_the_same_two_keys() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
        let route_now = || {
            resolve_voice_model_in(
                |key| config.get_param::<String>(key).ok(),
                &ProviderAvailability::all(),
            )
        };

        config.set_param(VOICE_PROVIDER_KEY, "minimax").unwrap();
        config
            .set_param(VOICE_MODEL_KEY, "MiniMax-M2.7-highspeed")
            .unwrap();
        let (route, source) = route_now().expect("configured route");
        assert_eq!(route.provider, "minimax");
        assert_eq!(route.model, "MiniMax-M2.7-highspeed");
        assert_eq!(source, VoiceModelSource::Configured);

        config.set_param(VOICE_MODEL_KEY, "session").unwrap();
        assert_eq!(
            route_now(),
            None,
            "`session` written through the config layer must turn the voice model off"
        );

        config.delete(VOICE_PROVIDER_KEY).unwrap();
        config.delete(VOICE_MODEL_KEY).unwrap();
        let (route, source) = route_now().expect("default applies once cleared");
        assert_eq!(route, default_voice_model());
        assert_eq!(source, VoiceModelSource::Default);
    }

    #[test]
    fn the_default_follows_the_providers_the_user_has() {
        let none = ProviderAvailability::none();
        assert_eq!(resolve_voice_model_in(reader(&[]), &none), None);

        let anthropic = ProviderAvailability::only(&["anthropic"]);
        let (route, source) =
            resolve_voice_model_in(reader(&[]), &anthropic).expect("anthropic serves voice");
        assert_eq!(route.provider, "anthropic");
        assert_eq!(source, VoiceModelSource::Default);

        // Only a provider that cannot serve voice quickly: session model.
        let ollama_only = ProviderAvailability::only(&["ollama"]);
        assert_eq!(resolve_voice_model_in(reader(&[]), &ollama_only), None);

        // An explicit pair stays authoritative regardless of availability.
        let (route, source) = resolve_voice_model_in(
            reader(&[(VOICE_PROVIDER_KEY, "minimax"), (VOICE_MODEL_KEY, "m")]),
            &none,
        )
        .expect("configured");
        assert_eq!(route.provider, "minimax");
        assert_eq!(source, VoiceModelSource::Configured);
    }

    #[test]
    fn the_default_is_the_bench_winner() {
        // Guards the doc: if someone changes the default they must change the
        // research note that justifies it.
        assert_eq!(default_voice_model().provider, "custom_deepseek");
        assert_eq!(default_voice_model().model, "deepseek-chat");
    }
}
