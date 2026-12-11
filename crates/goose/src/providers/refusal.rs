//! What a provider's refusal means for the run, as data.
//!
//! Benchmark run `runs-b4` (2026-09-29): the provider account ran out of
//! credit two tasks into a 24-task run. In every later task each coordinator
//! call was refused ("the provider rejected the request for billing
//! reasons"), the loop treated the refusal as an empty model turn, answered
//! it with "Continue: take the next concrete step", then a roadmap nag, and
//! ended with `rule5_free_text_turn` — an outcome that blamed the
//! coordinator for the provider's refusal.
//!
//! The provider layer already types a refusal ([`ProviderError`]: 401/403 and
//! key-rejection bodies are `Authentication`, 402 and out-of-money bodies are
//! `CreditsExhausted`, a throttle is `RateLimitExceeded`, a missing model is
//! `EndpointNotFound`). This module reads that typing once into a
//! [`RefusalClass`], with no vendor names in the logic, and holds the one
//! terminal refusal a run ended on ([`record_terminal`]) so the CLI can exit
//! with a distinct status and the eval runner can report it truthfully.

use std::sync::Mutex;

use super::errors::{is_auth_message, is_billing_message, ProviderError};

/// Which kind of refusal a [`ProviderError`] is. Only [`Billing`] and
/// [`Auth`] are terminal: waiting or re-sending cannot change them.
///
/// [`Billing`]: RefusalClass::Billing
/// [`Auth`]: RefusalClass::Auth
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalClass {
    /// A throttle; clears by waiting.
    RateLimited,
    /// The account has no credit or quota left.
    Billing,
    /// The key is missing, wrong, or not permitted.
    Auth,
    /// The model or endpoint does not exist on this provider.
    ModelUnavailable,
    /// Anything else, including every error this table does not know.
    Other,
}

impl RefusalClass {
    /// Stable lowercase name used in log lines and the run outcome.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RateLimited => "rate_limited",
            Self::Billing => "billing",
            Self::Auth => "auth",
            Self::ModelUnavailable => "model_unavailable",
            Self::Other => "other",
        }
    }

    /// Whether the run must end instead of waiting or re-sending.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Billing | Self::Auth)
    }

    /// The run outcome a terminal refusal ends the run with; `None` for a
    /// class that is not terminal.
    pub fn outcome(self) -> Option<&'static str> {
        match self {
            Self::Billing => Some("provider_refused_billing"),
            Self::Auth => Some("provider_refused_auth"),
            _ => None,
        }
    }
}

/// Body phrases of a "no such model" refusal that arrives as a plain
/// `RequestFailed` (a 404 or an in-band `model_not_found`); the typed
/// `EndpointNotFound` needs no phrase. Provider-neutral, lowercase.
const MODEL_UNAVAILABLE_MARKERS: &[&str] = &["model_not_found", "resource not found (404)"];

impl ProviderError {
    /// The [`RefusalClass`] of this error. Reads the variant the provider
    /// layer already chose from the status code (401/403 `Authentication`,
    /// 402 and out-of-money 400/429 bodies `CreditsExhausted`, 429
    /// `RateLimitExceeded`, 404 `EndpointNotFound`); only a catch-all
    /// `RequestFailed` falls back to the message tests the retry layer uses
    /// ([`is_billing_message`], [`is_auth_message`]).
    pub fn refusal_class(&self) -> RefusalClass {
        match self {
            ProviderError::CreditsExhausted { .. } => RefusalClass::Billing,
            ProviderError::Authentication(_) => RefusalClass::Auth,
            ProviderError::RateLimitExceeded { .. } => RefusalClass::RateLimited,
            ProviderError::EndpointNotFound(_) => RefusalClass::ModelUnavailable,
            ProviderError::RequestFailed(msg) => {
                let lower = msg.to_ascii_lowercase();
                if is_billing_message(msg) {
                    RefusalClass::Billing
                } else if is_auth_message(msg) {
                    RefusalClass::Auth
                } else if MODEL_UNAVAILABLE_MARKERS.iter().any(|m| lower.contains(m)) {
                    RefusalClass::ModelUnavailable
                } else {
                    RefusalClass::Other
                }
            }
            _ => RefusalClass::Other,
        }
    }
}

/// The terminal refusal a run ended on: what was refused, by whom, for which
/// role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRefusal {
    pub class: RefusalClass,
    pub provider: String,
    pub model: String,
    /// `coordinator`, `worker`, or `session`.
    pub role: String,
}

impl ProviderRefusal {
    /// The run outcome name (`provider_refused_billing` /
    /// `provider_refused_auth`); `provider_refused` for any other class.
    pub fn outcome(&self) -> &'static str {
        self.class.outcome().unwrap_or("provider_refused")
    }

    /// The one machine-readable line for the end-of-run block and
    /// `harness.log`. `permagent-eval` parses this exact shape; the existing
    /// `receipt …` lines are untouched.
    pub fn line(&self) -> String {
        format!(
            "provider_refusal class={} provider={} role={} model={} outcome={}",
            self.class.as_str(),
            self.provider,
            self.role,
            self.model,
            self.outcome()
        )
    }

    /// What happened and what the user can do, in one sentence pair.
    pub fn message(&self) -> String {
        let what = match self.class {
            RefusalClass::Billing => "has no credit or quota left",
            RefusalClass::Auth => "rejected the API key",
            _ => "refused the request",
        };
        let fix = match self.class {
            RefusalClass::Billing => "Add credit to that account",
            _ => "Set a valid API key with access to that model",
        };
        format!(
            "{}: provider `{}` {} for the {} role (model `{}`), and no fallback model is \
             configured. {}, or configure a fallback model for the {} role, then run again.",
            self.outcome(),
            self.provider,
            what,
            self.role,
            self.model,
            fix,
            self.role
        )
    }
}

/// Prefix of the run outcome names ([`RefusalClass::outcome`]); a worker
/// attempt's failure text that carries one was ended by a provider refusal.
pub const REFUSAL_OUTCOME_PREFIX: &str = "provider_refused_";

/// Token in a refused worker attempt's failure text saying the provider
/// accepted no call at all in that attempt: the model never ran, so the
/// attempt tells nothing about the goal or the worker.
pub const NO_ACCEPTED_CALLS_MARKER: &str = "accepted_calls=0";

impl ProviderRefusal {
    /// The failure text of a worker (sub-agent) attempt this refusal ended:
    /// `subagent failed: provider_refused_billing accepted_calls=<n> (…)`.
    /// [`is_refusal_failure_text`] and [`never_served_failure_text`] read it
    /// back; [`ProviderError`]'s `classify_unavailable` reads it as `billing`
    /// or `auth`, so the attempt's end reason is `provider_error`.
    pub fn attempt_failure_text(&self, accepted_calls: u64) -> String {
        format!(
            "subagent failed: {} accepted_calls={accepted_calls} ({})",
            self.outcome(),
            self.message()
        )
    }
}

/// Whether a worker attempt's failure text was written by
/// [`ProviderRefusal::attempt_failure_text`].
pub fn is_refusal_failure_text(text: &str) -> bool {
    text.contains(REFUSAL_OUTCOME_PREFIX)
}

/// Whether the attempt ended on a provider refusal with no accepted call: it
/// must not spend one of the goal's attempts, nor be dispatched again into the
/// same refusing provider (the goal parks with an unblock decision instead).
pub fn never_served_failure_text(text: &str) -> bool {
    is_refusal_failure_text(text)
        && text
            .split_whitespace()
            .any(|t| t == NO_ACCEPTED_CALLS_MARKER)
}

/// The first terminal refusal of this process's run. Process-global by
/// design, matching `crate::receipts`: the CLI runs one headless session per
/// process.
static TERMINAL_REFUSAL: Mutex<Option<ProviderRefusal>> = Mutex::new(None);

/// Record the refusal the run is ending on. The first one wins: later
/// refusals of the same run are consequences, not causes.
pub fn record_terminal(refusal: ProviderRefusal) {
    let mut slot = TERMINAL_REFUSAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot.is_none() {
        *slot = Some(refusal);
    }
}

/// The recorded terminal refusal, if the run ended on one.
pub fn terminal_refusal() -> Option<ProviderRefusal> {
    TERMINAL_REFUSAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::openai_compatible::map_http_error_to_provider_error;
    use reqwest::StatusCode;
    use serde_json::json;

    fn class_of(status: StatusCode, message: &str) -> RefusalClass {
        map_http_error_to_provider_error(status, Some(json!({"error": {"message": message}})))
            .refusal_class()
    }

    #[test]
    fn w1_status_codes_map_to_their_class() {
        assert_eq!(
            class_of(StatusCode::UNAUTHORIZED, "bad key"),
            RefusalClass::Auth
        );
        assert_eq!(
            class_of(StatusCode::FORBIDDEN, "not permitted"),
            RefusalClass::Auth
        );
        assert_eq!(
            class_of(StatusCode::PAYMENT_REQUIRED, "pay up"),
            RefusalClass::Billing
        );
        assert_eq!(
            class_of(StatusCode::BAD_REQUEST, "Your credit balance is too low"),
            RefusalClass::Billing
        );
        assert_eq!(
            class_of(StatusCode::TOO_MANY_REQUESTS, "insufficient_quota"),
            RefusalClass::Billing
        );
        assert_eq!(
            class_of(
                StatusCode::TOO_MANY_REQUESTS,
                "Rate limit reached, try again in 2s"
            ),
            RefusalClass::RateLimited
        );
        assert_eq!(
            class_of(StatusCode::NOT_FOUND, "model_not_found"),
            RefusalClass::ModelUnavailable
        );
    }

    #[test]
    fn w1_error_kinds_map_to_their_class() {
        assert_eq!(
            ProviderError::EndpointNotFound("x".into()).refusal_class(),
            RefusalClass::ModelUnavailable
        );
        assert_eq!(
            ProviderError::Authentication("x".into()).refusal_class(),
            RefusalClass::Auth
        );
        assert_eq!(
            ProviderError::RequestFailed("invalid x-api-key".into()).refusal_class(),
            RefusalClass::Auth
        );
        assert_eq!(
            ProviderError::RequestFailed("insufficient funds".into()).refusal_class(),
            RefusalClass::Billing
        );
    }

    #[test]
    fn w1_unknown_errors_stay_other_and_are_not_terminal() {
        for error in [
            ProviderError::ServerError("boom".into()),
            ProviderError::NetworkError("down".into()),
            ProviderError::RequestFailed("Bad request (400): malformed".into()),
            ProviderError::ContextLengthExceeded("long".into()),
        ] {
            assert_eq!(error.refusal_class(), RefusalClass::Other, "{error}");
        }
        assert!(!RefusalClass::Other.is_terminal());
        assert!(!RefusalClass::RateLimited.is_terminal());
        assert!(!RefusalClass::ModelUnavailable.is_terminal());
        assert!(RefusalClass::Billing.is_terminal());
        assert!(RefusalClass::Auth.is_terminal());
        assert_eq!(
            RefusalClass::Billing.outcome(),
            Some("provider_refused_billing")
        );
        assert_eq!(RefusalClass::Auth.outcome(), Some("provider_refused_auth"));
        assert_eq!(RefusalClass::Other.outcome(), None);
    }

    #[test]
    fn w6_w7_attempt_failure_text_round_trips_and_classifies_as_provider_error() {
        let refusal = ProviderRefusal {
            class: RefusalClass::Billing,
            provider: "acme".into(),
            model: "m-1".into(),
            role: "worker".into(),
        };
        let never = refusal.attempt_failure_text(0);
        assert!(is_refusal_failure_text(&never), "{never}");
        assert!(never_served_failure_text(&never), "{never}");
        assert_eq!(
            crate::providers::errors::classify_unavailable(&never),
            Some("billing")
        );
        let served = refusal.attempt_failure_text(7);
        assert!(is_refusal_failure_text(&served));
        assert!(!never_served_failure_text(&served), "work was done");
        assert!(!never_served_failure_text("subagent failed: billing"));
        let auth = ProviderRefusal {
            class: RefusalClass::Auth,
            ..refusal
        };
        assert_eq!(
            crate::providers::errors::classify_unavailable(&auth.attempt_failure_text(0)),
            Some("auth")
        );
    }

    #[test]
    fn w3_refusal_line_and_message_name_class_provider_and_role() {
        let refusal = ProviderRefusal {
            class: RefusalClass::Billing,
            provider: "acme".into(),
            model: "m-1".into(),
            role: "coordinator".into(),
        };
        assert_eq!(
            refusal.line(),
            "provider_refusal class=billing provider=acme role=coordinator model=m-1 \
             outcome=provider_refused_billing"
        );
        let message = refusal.message();
        assert!(
            message.starts_with("provider_refused_billing:"),
            "{message}"
        );
        assert!(message.contains("`acme`") && message.contains("coordinator"));
        assert!(message.contains("Add credit"));
        assert!(!message.contains("Continue"));
    }
}
