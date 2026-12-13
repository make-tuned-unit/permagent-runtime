//! How many physical provider attempts the *enclosing reservation* paid for.
//!
//! Y7 (harness loop, from Lane A12's Q6 measurement). A reservation is a
//! dollar hold taken before dispatch; the provider's retry loop
//! (`providers::retry::ProviderRetry::with_retry_config`) is the only place
//! that can spend more of it, because each physical retry is another billable
//! request. Before Y7 the two agreed by over-reserving: the hold covered the
//! provider's whole retry envelope (5 attempts), so the loop could never
//! exceed it — at the cost of holding ~70–330× the money any call actually
//! settled for (see `cost_router::reservation::RESERVE_ATTEMPTS_ENV`).
//!
//! Now the hold covers two attempts by default, so the retry loop has to be
//! told what it may spend. The count travels as a task-local rather than as a
//! new argument threaded through `Provider::stream`/`Provider::complete` and
//! every provider implementation: the reserved dispatch seams
//! (`agents::agent`'s primary stream and `agents::reply_parts`'
//! `AccountedFastCompletion::complete_one`) wrap their own provider call in
//! an async reservation authorizer. The retry loop reads the granted count
//! and requests a one-attempt extension only when that count is exhausted.
//!
//! `None` — no scope installed — means *no reservation governs this call*:
//! local/free work, a provider's own auxiliary requests (Databricks
//! embeddings, credential refreshes), and any future call site that dispatches
//! outside the reservation seam. Those keep the retry policy's own budget
//! unchanged; they hold no dollars to overspend. This is deliberately
//! fail-open on scope and fail-closed on money: a paid call that goes through
//! the reservation seam always installs a scope, and the seam is the same
//! function that took the hold.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use crate::providers::errors::ProviderError;
use crate::session::{CostReservationOutcome, SessionManager};
use futures::future::BoxFuture;

/// An authorization seam that runs immediately before each
/// physical provider operation (including retries). Native reviewers use it
/// to revalidate the candidate and contributor snapshot before transport.
pub(crate) type NativePretransportGate =
    Arc<dyn Fn() -> BoxFuture<'static, Result<(), ProviderError>> + Send + Sync>;

struct AttemptAuthorization {
    granted: AtomicU32,
    transport_attempts: AtomicU32,
    not_sent_attempts: AtomicU32,
    /// Attempts the provider accepted (HTTP answered, stream created). Kept
    /// apart from `ambiguous_transport_failure` so a first-frame in-band
    /// refusal can tell "one accepted attempt" from "one that failed unseen".
    accepted_attempts: AtomicU32,
    ambiguous_transport_failure: AtomicBool,
    /// Capability to purchase one more attempt; absent in fixed retry scopes.
    extension: Option<(Arc<SessionManager>, String)>,
    /// Durable identity used to journal physical calls, independent of whether
    /// this scope may extend the reservation.
    audit_context: Option<(Arc<SessionManager>, String)>,
    extension_lock: tokio::sync::Mutex<()>,
    #[cfg(test)]
    extension_calls: AtomicU32,
}

impl AttemptAuthorization {
    fn new(attempts: u32, extension: Option<(Arc<SessionManager>, String)>) -> Arc<Self> {
        Arc::new(Self {
            granted: AtomicU32::new(attempts),
            transport_attempts: AtomicU32::new(0),
            not_sent_attempts: AtomicU32::new(0),
            accepted_attempts: AtomicU32::new(0),
            ambiguous_transport_failure: AtomicBool::new(false),
            audit_context: extension.clone(),
            extension,
            extension_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            extension_calls: AtomicU32::new(0),
        })
    }

    /// An accepted attempt still counts against both transport proofs, as it
    /// did when acceptance set the ambiguous flag itself.
    fn evidence(&self) -> AttemptEvidence {
        let attempts_made = self.transport_attempts.load(Ordering::Acquire);
        let accepted = self.accepted_attempts.load(Ordering::Acquire);
        let ambiguous = self.ambiguous_transport_failure.load(Ordering::Acquire);
        let unaccepted_and_clear = accepted == 0 && !ambiguous;
        AttemptEvidence {
            safe_rate_rejection: attempts_made > 0 && unaccepted_and_clear,
            all_not_sent: attempts_made > 0
                && attempts_made == self.not_sent_attempts.load(Ordering::Acquire)
                && unaccepted_and_clear,
            sole_accepted_attempt: accepted == 1 && !ambiguous,
        }
    }
}

tokio::task_local! {
    static AUTHORIZED_ATTEMPTS: Arc<AttemptAuthorization>;
    static ACTIVE_PROVIDER_ATTEMPT: u32;
    static NATIVE_PRETRANSPORT_GATE: NativePretransportGate;
}

/// Run a provider operation under a mandatory pretransport policy. Provider
/// retry loops consult this scope before every physical attempt, and fail
/// closed if the callback rejects the current candidate.
pub(crate) async fn with_native_pretransport_gate<F: Future>(
    gate: NativePretransportGate,
    future: F,
) -> F::Output {
    NATIVE_PRETRANSPORT_GATE.scope(gate, future).await
}

/// Run the installed policy before one physical provider operation. Callers
/// that are not native-bound have no policy and retain existing behavior.
pub(crate) async fn check_native_pretransport_gate() -> Result<(), ProviderError> {
    let gate = NATIVE_PRETRANSPORT_GATE.try_with(Arc::clone).ok();
    if let Some(gate) = gate {
        gate().await?;
    }
    Ok(())
}

/// Run `future` with `attempts` physical provider attempts authorized by the
/// caller's reservation.
pub async fn with_authorized_attempts<F: Future>(attempts: u32, future: F) -> F::Output {
    AUTHORIZED_ATTEMPTS
        .scope(AttemptAuthorization::new(attempts, None), future)
        .await
}

/// [`with_authorized_attempts`] for a caller that may have no paid hold at
/// all: `None` runs `future` untouched, so an unreserved (local/subscription)
/// dispatch keeps the retry policy's own budget.
pub async fn with_authorized_attempts_opt<F: Future>(
    attempts: Option<u32>,
    future: F,
) -> F::Output {
    match attempts {
        Some(attempts) => with_authorized_attempts(attempts, future).await,
        None => future.await,
    }
}

/// How many physical attempts the enclosing reservation authorized, or `None`
/// when no reservation governs this call.
pub fn authorized_attempts() -> Option<u32> {
    AUTHORIZED_ATTEMPTS
        .try_with(|authorization| authorization.granted.load(Ordering::Acquire))
        .ok()
}

/// Would a physical attempt numbered `next_attempt` (1-based) be covered by
/// the enclosing reservation?
///
/// `None` (no reservation scope) authorizes everything — see the module doc.
pub fn attempt_is_authorized(next_attempt: u32) -> bool {
    authorized_attempts().is_none_or(|authorized| next_attempt <= authorized)
}

/// Install an extensible authorization at a hold-taking dispatch seam.
/// No paid hold leaves the enclosing task-local scope untouched.
#[cfg(test)]
pub(crate) async fn with_reservation_attempts<F: Future>(
    manager: Arc<SessionManager>,
    invocation_id: String,
    attempts: Option<u32>,
    future: F,
) -> F::Output {
    match attempts {
        Some(attempts) => {
            let authorization = AttemptAuthorization::new(attempts, Some((manager, invocation_id)));
            AUTHORIZED_ATTEMPTS.scope(authorization, future).await
        }
        None => future.await,
    }
}

/// Install a fixed-size reservation context for an already purchased retry.
/// It retains the durable invocation identity for attempt journaling but gives
/// the nested retry loop no capability to extend the hold again.
pub(crate) async fn with_non_extending_reservation_attempts<F: Future>(
    manager: Arc<SessionManager>,
    invocation_id: String,
    attempts: u32,
    future: F,
) -> F::Output {
    let mut authorization = AttemptAuthorization::new(attempts, None);
    Arc::get_mut(&mut authorization)
        .expect("fresh authorization is uniquely owned")
        .audit_context = Some((manager, invocation_id));
    AUTHORIZED_ATTEMPTS.scope(authorization, future).await
}

/// Preserve transport evidence after the authorization scope ends. A later
/// explicit pre-reply rejection can release the hold only if no earlier
/// physical attempt in that hold might have been billed.
pub(crate) struct AttemptEvidence {
    /// Every HTTP attempt was rejected at transport level before generation.
    pub safe_rate_rejection: bool,
    /// Every retry closure ended with a typed local pre-wire refusal. This is
    /// stronger than an absent usage row, and remains false after any earlier
    /// accepted or ambiguous attempt in the same financial reservation.
    pub all_not_sent: bool,
    /// Exactly one attempt reached the provider and was accepted, and no
    /// attempt ended in an ambiguous failure. Earlier transport-level
    /// rejections and local refusals do not count against it.
    pub sole_accepted_attempt: bool,
}

impl AttemptEvidence {
    /// A successful logical call is safe to settle to its final response usage
    /// only when exactly one physical attempt could have generated billable
    /// work. Earlier typed pre-generation refusals are safe; an ambiguous
    /// transport failure or multiple accepted attempts leave unresolved spend.
    pub fn may_have_unsettled_billable_attempts(&self) -> bool {
        !self.sole_accepted_attempt
    }
}

pub(crate) async fn with_reservation_attempts_evidence<F: Future>(
    manager: Arc<SessionManager>,
    invocation_id: String,
    attempts: Option<u32>,
    future: F,
) -> (F::Output, AttemptEvidence) {
    let Some(attempts) = attempts else {
        return (
            future.await,
            AttemptEvidence {
                safe_rate_rejection: false,
                all_not_sent: false,
                sole_accepted_attempt: false,
            },
        );
    };
    let authorization = AttemptAuthorization::new(attempts, Some((manager, invocation_id)));
    let output = AUTHORIZED_ATTEMPTS
        .scope(Arc::clone(&authorization), future)
        .await;
    (output, authorization.evidence())
}

/// A refusal the provider gives BEFORE it generates anything, whatever the
/// account state behind it: a throttle, no credit or quota, a rejected key.
/// Run `runs-b4` (2026-09-29): billing-refused calls kept their reservations
/// (holds of $2.81 against $0.43 settled) because only the throttle was
/// treated as provably unserved. Decided from the typed refusal class
/// ([`crate::providers::refusal::RefusalClass`]), so it names no provider.
fn is_pre_generation_refusal(error: &crate::providers::errors::ProviderError) -> bool {
    use crate::providers::refusal::RefusalClass;
    matches!(
        error.refusal_class(),
        RefusalClass::RateLimited | RefusalClass::Billing | RefusalClass::Auth
    )
}

/// Release only a rejected invocation with no output or ambiguous stream retry.
pub(crate) fn is_unbilled_rate_rejection(
    error: &crate::providers::errors::ProviderError,
    transport_rejection_safe: bool,
    stream_committed: bool,
    first_byte_stall_retried: bool,
) -> bool {
    is_pre_generation_refusal(error)
        && transport_rejection_safe
        && !stream_committed
        && !first_byte_stall_retried
}

/// A local refusal releases the hold only when the *whole* reserved call was
/// never handed to HTTP. A final NotSent after an earlier timeout or accepted
/// stream says nothing about what that earlier attempt cost.
pub(crate) fn is_proven_not_sent(
    error: &crate::providers::errors::ProviderError,
    evidence: &AttemptEvidence,
) -> bool {
    matches!(error, crate::providers::errors::ProviderError::NotSent(_)) && evidence.all_not_sent
}

/// An in-band rate limit that is the stream's first frame is an admission
/// refusal: the provider declined to start generation.
///
/// A streaming endpoint answers HTTP 200 before its admission check, so the
/// refusal a non-streaming endpoint delivers as HTTP 429 arrives as the first
/// stream event instead, and the provider's message states the requested
/// token count that did not fit its window. It is the same refusal on a
/// different carrier. It releases the hold only when nothing else under it
/// could have been billed: the typed rate limit carries the in-band marker,
/// no `Ok` frame of any kind (content, reasoning, usage-only) preceded it,
/// nothing was committed or stall-retried, and it answered the only accepted
/// attempt under the hold with no ambiguous failure beside it. Anything
/// weaker — a rate-limit event after output frames — stays `unknown`.
pub(crate) fn is_in_band_admission_refusal(
    error: &crate::providers::errors::ProviderError,
    evidence: &AttemptEvidence,
    stream_committed: bool,
    first_byte_stall_retried: bool,
    ok_frame_seen: bool,
) -> bool {
    is_pre_generation_refusal(error)
        && error.is_in_band_stream_event()
        && evidence.sole_accepted_attempt
        && !ok_frame_seen
        && !stream_committed
        && !first_byte_stall_retried
}

/// `stream_response_from_provider` represents a provider error during stream
/// creation as the first error *frame* of an otherwise successfully-created
/// stream. Preserve the pre-wire proof at that seam as well as for a direct
/// stream-creation error, but never release after content has been committed.
/// `ok_frame_seen` says whether any `Ok` frame arrived on this stream before
/// `error`; see [`is_in_band_admission_refusal`].
pub(crate) fn is_unbilled_stream_error(
    error: &crate::providers::errors::ProviderError,
    evidence: &AttemptEvidence,
    stream_committed: bool,
    first_byte_stall_retried: bool,
    ok_frame_seen: bool,
) -> bool {
    (!stream_committed && !first_byte_stall_retried && is_proven_not_sent(error, evidence))
        || is_unbilled_rate_rejection(
            error,
            evidence.safe_rate_rejection,
            stream_committed,
            first_byte_stall_retried,
        )
        || is_in_band_admission_refusal(
            error,
            evidence,
            stream_committed,
            first_byte_stall_retried,
            ok_frame_seen,
        )
}

/// Durably open the next physical-attempt row before ProviderRetry dispatches
/// its closure. Unreserved calls have no durable reservation to join and are
/// intentionally left out of this table.
pub(crate) async fn begin_provider_attempt(provider: &str) -> Result<u32, String> {
    let Ok(authorization) = AUTHORIZED_ATTEMPTS.try_with(Arc::clone) else {
        return Ok(0);
    };
    let Some((manager, invocation_id)) = &authorization.audit_context else {
        return Ok(0);
    };
    manager
        .begin_provider_attempt(invocation_id, provider)
        .await
        .map_err(|error| audit_stop_reason(format!("physical-attempt begin failed: {error:#}")))
}

/// Scope request-response metadata to the exact retry closure task. This
/// avoids shared ordinal races if nested/concurrent async work uses the same
/// invocation authorization.
pub(crate) async fn with_active_provider_attempt<F: Future>(ordinal: u32, future: F) -> F::Output {
    ACTIVE_PROVIDER_ATTEMPT.scope(ordinal, future).await
}

/// Whether the current task is inside the physical provider-attempt scope.
/// Metadata probes performed during adapter setup are outside this scope.
pub(crate) fn has_active_provider_attempt() -> bool {
    ACTIVE_PROVIDER_ATTEMPT.try_with(|_| ()).is_ok()
}

/// Record only bounded, non-secret metadata from the final HTTP response. The
/// response body remains with the provider parser and is never persisted here.
pub(crate) async fn record_provider_http_response(
    endpoint_host: Option<&str>,
    requested_model: Option<&str>,
    http_status: u16,
    request_id: Option<&str>,
) -> Result<(), String> {
    let Ok(authorization) = AUTHORIZED_ATTEMPTS.try_with(Arc::clone) else {
        return Ok(());
    };
    let Some((manager, invocation_id)) = &authorization.audit_context else {
        return Ok(());
    };
    // Auxiliary credential/configuration requests can share the reservation
    // authorization task-local but run outside its exact provider closure.
    let Ok(ordinal) = ACTIVE_PROVIDER_ATTEMPT.try_with(|ordinal| *ordinal) else {
        return Ok(());
    };
    manager
        .record_provider_attempt_response(
            invocation_id,
            ordinal,
            endpoint_host,
            requested_model,
            http_status,
            request_id,
        )
        .await
        .map_err(|error| {
            audit_stop_reason(format!(
                "physical-attempt response update failed: {error:#}"
            ))
        })
}

/// Finish transport metadata after the retry closure returns. Failure remains
/// fail-closed at this dispatch seam; callers retain the reservation as
/// unknown rather than treating missing attempt evidence as successful.
pub(crate) async fn finish_provider_attempt(
    ordinal: u32,
    returned_response: bool,
) -> Result<(), String> {
    let Ok(authorization) = AUTHORIZED_ATTEMPTS.try_with(Arc::clone) else {
        return Ok(());
    };
    let Some((manager, invocation_id)) = &authorization.audit_context else {
        return Ok(());
    };
    manager
        .finish_provider_attempt(invocation_id, ordinal, returned_response)
        .await
        .map_err(|error| audit_stop_reason(format!("physical-attempt finish failed: {error:#}")))?;
    Ok(())
}

fn audit_stop_reason(reason: String) -> String {
    let marker = format!("SPEND_GOVERNOR_STOP: physical-attempt audit failure: {reason}");
    match crate::cost_router::spend_governor::stop_run_from_env(&marker) {
        Ok(()) => marker,
        Err(error) => format!("{marker}; failed to persist run stop: {error}"),
    }
}

pub(crate) fn record_transport_success() {
    // An accepted HTTP request can have generated billable work even when a
    // later stream frame says rate-limited, so acceptance still defeats both
    // transport proofs. It is counted rather than flagged ambiguous so that a
    // first-frame in-band refusal can be told apart from an unseen failure.
    let _ = AUTHORIZED_ATTEMPTS.try_with(|a| a.accepted_attempts.fetch_add(1, Ordering::Relaxed));
}

pub(crate) async fn finalize_missing_usage(
    manager: &SessionManager,
    reservation_id: &str,
    rejected_without_usage: bool,
) -> anyhow::Result<()> {
    if rejected_without_usage {
        manager.release_provider_invocation(reservation_id).await?;
        crate::cost_router::spend_governor::finalize_from_env(
            reservation_id
                .strip_prefix("invocation:")
                .unwrap_or(reservation_id),
            crate::cost_router::spend_governor::GovernorState::Released,
            None,
        )
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    } else {
        manager
            .mark_provider_invocation_unknown(reservation_id)
            .await?;
        crate::cost_router::spend_governor::finalize_from_env(
            reservation_id
                .strip_prefix("invocation:")
                .unwrap_or(reservation_id),
            crate::cost_router::spend_governor::GovernorState::Unknown,
            None,
        )
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    }
    Ok(())
}

pub(crate) fn record_transport_attempt() {
    let _ = AUTHORIZED_ATTEMPTS.try_with(|a| a.transport_attempts.fetch_add(1, Ordering::Relaxed));
}

pub(crate) fn record_transport_failure(error: &crate::providers::errors::ProviderError) {
    use crate::providers::errors::ProviderError;
    if matches!(error, ProviderError::NotSent(_)) {
        let _ =
            AUTHORIZED_ATTEMPTS.try_with(|a| a.not_sent_attempts.fetch_add(1, Ordering::Relaxed));
        return;
    }
    // Do not infer non-billing from an absent usage row, a timeout, or a 5xx.
    let rejected = matches!(
        error,
        ProviderError::RateLimitExceeded { .. }
            | ProviderError::Authentication(_)
            | ProviderError::ContextLengthExceeded(_)
            | ProviderError::EndpointNotFound(_)
            | ProviderError::CreditsExhausted { .. }
    );
    if !rejected {
        let _ = AUTHORIZED_ATTEMPTS
            .try_with(|a| a.ambiguous_transport_failure.store(true, Ordering::Release));
    }
}

/// Extend by one only when needed. Serialize the database grant and count
/// update, rechecking after the lock so concurrent checks cannot double-extend.
pub(crate) async fn authorize_attempt(next_attempt: u32) -> Result<(), String> {
    if attempt_is_authorized(next_attempt) {
        return Ok(());
    }
    let authorization = AUTHORIZED_ATTEMPTS.with(Arc::clone);
    let _guard = authorization.extension_lock.lock().await;
    if next_attempt <= authorization.granted.load(Ordering::Acquire) {
        return Ok(());
    }
    let Some((manager, invocation_id)) = &authorization.extension else {
        return Err("no reservation extension authorizer installed".into());
    };
    #[cfg(test)]
    authorization
        .extension_calls
        .fetch_add(1, Ordering::Relaxed);
    match manager.extend_reservation(invocation_id, 1).await {
        Ok(CostReservationOutcome::Granted { .. }) => {
            let granted = authorization.granted.fetch_add(1, Ordering::Release) + 1;
            if next_attempt <= granted {
                Ok(())
            } else {
                Err("one-attempt extension does not cover the requested attempt".into())
            }
        }
        Ok(CostReservationOutcome::Unknown { reason }) => Err(reason),
        Ok(outcome) => Err(format!("{outcome:?}")),
        Err(error) => Err(format!("{error:#}")),
    }
}

#[cfg(test)]
pub(crate) fn extension_calls() -> u32 {
    AUTHORIZED_ATTEMPTS.with(|authorization| authorization.extension_calls.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TransportProvider;

    #[async_trait::async_trait]
    impl crate::providers::base::Provider for TransportProvider {
        fn get_name(&self) -> &str {
            "test"
        }
        fn get_model_config(&self) -> crate::model::ModelConfig {
            crate::model::ModelConfig::new("test").unwrap()
        }
        async fn stream(
            &self,
            _: &crate::model::ModelConfig,
            _: &str,
            _: &str,
            _: &[crate::conversation::message::Message],
            _: &[rmcp::model::Tool],
        ) -> Result<crate::providers::base::MessageStream, crate::providers::errors::ProviderError>
        {
            unreachable!("transport closure is injected into the real retry loop")
        }
    }

    #[tokio::test]
    async fn separate_authorized_scopes_allocate_one_invocation_ordinal_sequence() {
        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
        let session = manager
            .create_session(
                temp.path().to_path_buf(),
                "attempt ordinal scopes".into(),
                crate::session::SessionType::User,
                crate::config::GooseMode::Auto,
            )
            .await
            .unwrap();
        let task = manager.begin_budget_task(&session.id).await.unwrap();
        let reserve = manager
            .reserve_provider_invocation(
                "shared-attempt-invocation",
                &session.id,
                Some(&task),
                0.5,
                "2099-01-01T00:00:00Z",
                &crate::cost_router::budget::BudgetConfig::default(),
            )
            .await
            .unwrap();
        assert!(matches!(reserve, CostReservationOutcome::Granted { .. }));

        let first = with_reservation_attempts(
            Arc::clone(&manager),
            "shared-attempt-invocation".into(),
            Some(1),
            async {
                let ordinal = begin_provider_attempt("fixture").await.unwrap();
                finish_provider_attempt(ordinal, false).await.unwrap();
                ordinal
            },
        )
        .await;
        let second = with_non_extending_reservation_attempts(
            Arc::clone(&manager),
            "shared-attempt-invocation".into(),
            1,
            async {
                assert!(authorize_attempt(2).await.is_err());
                let ordinal = begin_provider_attempt("fixture").await.unwrap();
                finish_provider_attempt(ordinal, false).await.unwrap();
                ordinal
            },
        )
        .await;
        assert_eq!((first, second), (1, 2));

        let pool = manager.pool_clone().await.unwrap();
        let ordinals: Vec<i64> = sqlx::query_scalar(
            "SELECT ordinal FROM provider_attempts WHERE invocation_id = ? ORDER BY ordinal",
        )
        .bind("shared-attempt-invocation")
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(ordinals, vec![1, 2]);
    }

    #[test]
    fn physical_attempt_audit_failure_durably_stops_the_configured_run() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("governor.sqlite");
        let _env = env_lock::lock_env([
            (
                "PERMAGENT_SPEND_GOVERNOR_DB",
                Some(db_path.to_str().unwrap()),
            ),
            ("PERMAGENT_SPEND_SCOPE", Some("attempt-audit-test")),
            ("PERMAGENT_SPEND_RUN_ID", Some("run")),
            ("PERMAGENT_SPEND_RUN_CEILING_USD", Some("1")),
            ("PERMAGENT_SPEND_AGGREGATE_CEILING_USD", Some("1")),
            ("PERMAGENT_SPEND_PROVIDER_CEILINGS_JSON", None),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();
        let reason = audit_stop_reason("fixture response metadata write failed".into());
        assert!(reason.contains("SPEND_GOVERNOR_STOP:"));
        let config = crate::cost_router::spend_governor::SpendGovernorConfig::from_env()
            .unwrap()
            .unwrap();
        let governor = crate::cost_router::spend_governor::SpendGovernor::new(config).unwrap();
        assert!(governor.ensure_run_active().is_err());
    }

    #[tokio::test]
    async fn transport_rejections_release_durable_holds_but_timeouts_and_accepted_requests_do_not()
    {
        use crate::providers::errors::ProviderError;
        use crate::providers::{ProviderRetry, RetryConfig};
        for scenario in [
            "rejected",
            "timeout_then_rejected",
            "accepted_then_stream_rejected",
            "local_not_sent",
            "timeout_then_not_sent",
            "accepted_then_not_sent",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
            let session = manager
                .create_session(
                    temp.path().to_path_buf(),
                    "transport test".into(),
                    crate::session::SessionType::User,
                    crate::config::GooseMode::Auto,
                )
                .await
                .unwrap();
            let task = manager.begin_budget_task(&session.id).await.unwrap();
            let reserve = manager
                .reserve_provider_invocation(
                    "first",
                    &session.id,
                    Some(&task),
                    0.5,
                    "2099-01-01T00:00:00Z",
                    &crate::cost_router::budget::BudgetConfig::default(),
                )
                .await
                .unwrap();
            let CostReservationOutcome::Granted { reservation_id } = reserve else {
                panic!("{reserve:?}")
            };
            let calls = AtomicU32::new(0);
            let http_calls = AtomicU32::new(0);
            let provider_future = with_reservation_attempts_evidence(
                Arc::clone(&manager),
                "first".into(),
                Some(2),
                TransportProvider.with_retry_config(
                    || async {
                        let attempt = calls.fetch_add(1, Ordering::SeqCst);
                        if scenario == "accepted_then_stream_rejected" {
                            http_calls.fetch_add(1, Ordering::SeqCst);
                            return Ok(());
                        }
                        if scenario == "local_not_sent"
                            || (scenario == "timeout_then_not_sent" && attempt == 1)
                        {
                            return Err(ProviderError::NotSent(
                                "local admission rejected before HTTP".into(),
                            ));
                        }
                        http_calls.fetch_add(1, Ordering::SeqCst);
                        if scenario == "accepted_then_not_sent" && attempt == 0 {
                            record_transport_success();
                            return Err(ProviderError::NetworkError(
                                "accepted response stream failed".into(),
                            ));
                        }
                        if (scenario == "timeout_then_rejected"
                            || scenario == "timeout_then_not_sent")
                            && attempt == 0
                        {
                            return Err(ProviderError::NetworkError(
                                "timeout after dispatch".into(),
                            ));
                        }
                        Err(ProviderError::RateLimitExceeded {
                            details: "HTTP 429".into(),
                            retry_delay: None,
                        })
                    },
                    RetryConfig::new(1, 0, 1.0, 0).with_rate_limit_floor_ms(0),
                ),
            );
            let (result, evidence) = if scenario == "accepted_then_not_sent" {
                let gate_calls = Arc::new(AtomicU32::new(0));
                let gate_counter = Arc::clone(&gate_calls);
                let gate: NativePretransportGate = Arc::new(move || {
                    let attempt = gate_counter.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if attempt == 1 {
                            Err(ProviderError::NotSent(
                                "candidate changed after earlier possible dispatch".into(),
                            ))
                        } else {
                            Ok(())
                        }
                    })
                });
                with_native_pretransport_gate(gate, provider_future).await
            } else {
                provider_future.await
            };
            let error = result
                .err()
                .unwrap_or_else(|| ProviderError::RateLimitExceeded {
                    details: "in-band rejection after HTTP acceptance".into(),
                    retry_delay: None,
                });
            if scenario == "local_not_sent" {
                assert_eq!(
                    calls.load(Ordering::SeqCst),
                    1,
                    "local refusal is permanent"
                );
                assert!(evidence.all_not_sent);
            } else {
                assert!(!evidence.all_not_sent, "{scenario}");
            }
            // No marker on the fixture's in-band error: acceptance alone must
            // keep the hold `unknown`.
            let release = is_unbilled_stream_error(&error, &evidence, false, false, false);
            finalize_missing_usage(&manager, &reservation_id, release)
                .await
                .unwrap();
            let pool = manager.pool_clone().await.unwrap();
            let state: String = sqlx::query_scalar(
                "SELECT state FROM cost_reservations WHERE invocation_id = 'first'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                state,
                if scenario == "rejected" || scenario == "local_not_sent" {
                    "released"
                } else {
                    "unknown"
                },
                "{scenario}"
            );
            assert!(calls.load(Ordering::SeqCst) <= 2);
            assert_eq!(
                http_calls.load(Ordering::SeqCst),
                if scenario == "local_not_sent" {
                    0
                } else if scenario == "accepted_then_not_sent" {
                    1
                } else {
                    calls.load(Ordering::SeqCst) - u32::from(scenario.ends_with("then_not_sent"))
                },
                "{scenario}"
            );
            // A retry uses a fresh invocation; release must not consume the
            // budget or synthesize a ledger charge for the rejected request.
            if scenario == "rejected" || scenario == "local_not_sent" {
                let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cost_ledger")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(count, 0);
                let next = manager
                    .reserve_provider_invocation(
                        "next",
                        &session.id,
                        Some(&task),
                        0.5,
                        "2099-01-01T00:00:00Z",
                        &crate::cost_router::budget::BudgetConfig::default(),
                    )
                    .await
                    .unwrap();
                let CostReservationOutcome::Granted {
                    reservation_id: next_id,
                } = next
                else {
                    panic!("{next:?}")
                };
                let (success, _) = with_reservation_attempts_evidence(
                    Arc::clone(&manager),
                    "next".into(),
                    Some(1),
                    TransportProvider.with_retry_config(
                        || async { Ok::<_, ProviderError>(()) },
                        RetryConfig::new(0, 0, 1.0, 0),
                    ),
                )
                .await;
                success.unwrap();
                let row = crate::session::CostLedgerRow {
                    call_id: "next".into(),
                    ts: "2026-09-26T00:00:00Z".into(),
                    session_id: session.id.clone(),
                    parent_session_id: None,
                    task_id: Some(task.clone()),
                    goal_id: None,
                    goal_attempt_id: None,
                    subagent_id: None,
                    provider: Some("test".into()),
                    model: Some("test".into()),
                    cost_tier: crate::session::CostTier::PaidApi,
                    is_headless: true,
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    input_cost: 0.02,
                    output_cost: 0.0,
                    cache_read_cost: 0.0,
                    cache_write_cost: 0.0,
                    cost_usd: 0.02,
                    cache_savings_usd: 0.0,
                    is_estimated: false,
                    provenance: Default::default(),
                    outcome: Default::default(),
                };
                manager
                    .settle_provider_invocation(
                        &next_id,
                        &row,
                        None,
                        Some(15),
                        Some(10),
                        Some(5),
                        15,
                        10,
                        5,
                    )
                    .await
                    .unwrap();
                let (state, cost): (String, f64) = sqlx::query_as("SELECT state, settled_cost_usd FROM cost_reservations WHERE invocation_id = 'next'")
                    .fetch_one(&pool).await.unwrap();
                assert_eq!(state, "settled");
                assert_eq!(cost, 0.02);
                let charged: f64 = sqlx::query_scalar("SELECT SUM(cost_usd) FROM cost_ledger")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(charged, 0.02);
            }
        }
    }

    #[tokio::test]
    async fn cancellation_during_a_pre_wire_wait_does_not_claim_a_not_sent_proof() {
        use crate::providers::errors::ProviderError;
        use crate::providers::{ProviderRetry, RetryConfig};

        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
        let session = manager
            .create_session(
                temp.path().to_path_buf(),
                "cancelled wait".into(),
                crate::session::SessionType::User,
                crate::config::GooseMode::Auto,
            )
            .await
            .unwrap();
        let task = manager.begin_budget_task(&session.id).await.unwrap();
        let CostReservationOutcome::Granted { reservation_id } = manager
            .reserve_provider_invocation(
                "waiting",
                &session.id,
                Some(&task),
                0.5,
                "2099-01-01T00:00:00Z",
                &crate::cost_router::budget::BudgetConfig::default(),
            )
            .await
            .unwrap()
        else {
            panic!("test reservation was not granted")
        };
        // A local pacer can suspend here before response_post. Dropping that
        // future returns no typed error or scope evidence; the financial hold
        // must stay conservative even though this fixture performed no HTTP.
        let cancelled = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            with_reservation_attempts_evidence(
                Arc::clone(&manager),
                "waiting".into(),
                Some(1),
                TransportProvider.with_retry_config(
                    || async { std::future::pending::<Result<(), ProviderError>>().await },
                    RetryConfig::new(0, 0, 1.0, 0),
                ),
            ),
        )
        .await;
        assert!(cancelled.is_err());
        manager
            .mark_provider_invocation_unknown(&reservation_id)
            .await
            .unwrap();
        let pool = manager.pool_clone().await.unwrap();
        let state: String = sqlx::query_scalar(
            "SELECT state FROM cost_reservations WHERE invocation_id = 'waiting'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, "unknown");
    }

    async fn rejection_evidence(errors: Vec<crate::providers::errors::ProviderError>) -> bool {
        let authorization = AttemptAuthorization::new(2, None);
        AUTHORIZED_ATTEMPTS
            .scope(Arc::clone(&authorization), async {
                for error in errors {
                    record_transport_attempt();
                    record_transport_failure(&error);
                }
            })
            .await;
        authorization.transport_attempts.load(Ordering::Acquire) > 0
            && !authorization
                .ambiguous_transport_failure
                .load(Ordering::Acquire)
    }

    #[tokio::test]
    async fn explicit_rate_rejections_provide_unambiguous_evidence() {
        use crate::providers::errors::ProviderError;
        assert!(
            rejection_evidence(vec![
                ProviderError::RateLimitExceeded {
                    details: "TPM limit".into(),
                    retry_delay: None,
                },
                ProviderError::RateLimitExceeded {
                    details: "TPM limit".into(),
                    retry_delay: None,
                }
            ])
            .await
        );
    }

    #[tokio::test]
    async fn a_timeout_before_rate_rejection_keeps_the_hold_unknown() {
        use crate::providers::errors::ProviderError;
        assert!(
            !rejection_evidence(vec![
                ProviderError::NetworkError("timeout after dispatch".into()),
                ProviderError::RateLimitExceeded {
                    details: "TPM limit".into(),
                    retry_delay: None
                },
            ])
            .await
        );
        assert!(!rejection_evidence(vec![]).await);
    }

    #[test]
    fn output_or_stalled_stream_prevents_rejection_release() {
        use crate::providers::errors::ProviderError;
        let rate = ProviderError::RateLimitExceeded {
            details: "TPM".into(),
            retry_delay: None,
        };
        assert!(is_unbilled_rate_rejection(&rate, true, false, false));
        assert!(!is_unbilled_rate_rejection(&rate, false, false, false));
        assert!(!is_unbilled_rate_rejection(&rate, true, true, false));
        assert!(!is_unbilled_rate_rejection(&rate, true, false, true));
        assert!(!is_unbilled_rate_rejection(
            &ProviderError::NetworkError("timeout".into()),
            true,
            false,
            false
        ));
    }

    /// W8 (runs-b4, 2026-09-29): a call the provider refused for billing or
    /// authentication was provably not served, so its reservation is released
    /// exactly like a rate-refused one; a served call's hold is unchanged.
    #[tokio::test]
    async fn w8_billing_and_auth_refusals_release_the_hold_like_a_rate_refusal() {
        use crate::providers::errors::ProviderError;
        let billing = || ProviderError::CreditsExhausted {
            details: "credit balance too low".into(),
            top_up_url: None,
        };
        let auth = || ProviderError::Authentication("bad key".into());
        for error in [billing(), auth(), http_429()] {
            let refused = evidence_for(vec![Some(error.clone())]).await;
            assert!(refused.safe_rate_rejection, "{error}");
            assert!(is_unbilled_stream_error(
                &error, &refused, false, false, false
            ));
            // Output already streamed, or a stall retry: never released.
            assert!(!is_unbilled_stream_error(
                &error, &refused, true, false, false
            ));
            assert!(!is_unbilled_stream_error(
                &error, &refused, false, true, false
            ));
        }
        // An accepted attempt earlier under the hold defeats the transport
        // proof: the served call's hold stays as it was.
        let served = evidence_for(vec![None, Some(billing())]).await;
        assert!(!is_unbilled_stream_error(
            &billing(),
            &served,
            false,
            false,
            false
        ));
        // Errors that are not a refusal are untouched.
        let timeout = evidence_for(vec![Some(ProviderError::NetworkError("t".into()))]).await;
        assert!(!is_unbilled_stream_error(
            &ProviderError::ServerError("503".into()),
            &timeout,
            false,
            false,
            false
        ));
    }

    /// W8: through the durable ledger — a billing-refused invocation ends
    /// `released` (no held amount), a served one that then failed stays
    /// `unknown` as before.
    #[tokio::test]
    async fn w8_a_billing_refused_call_leaves_no_held_reservation() {
        use crate::providers::errors::ProviderError;
        use crate::providers::{ProviderRetry, RetryConfig};
        for served_first in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
            let session = manager
                .create_session(
                    temp.path().to_path_buf(),
                    "w8".into(),
                    crate::session::SessionType::User,
                    crate::config::GooseMode::Auto,
                )
                .await
                .unwrap();
            let task = manager.begin_budget_task(&session.id).await.unwrap();
            let reserve = manager
                .reserve_provider_invocation(
                    "w8-call",
                    &session.id,
                    Some(&task),
                    0.5,
                    "2099-01-01T00:00:00Z",
                    &crate::cost_router::budget::BudgetConfig::default(),
                )
                .await
                .unwrap();
            let CostReservationOutcome::Granted { reservation_id } = reserve else {
                panic!("{reserve:?}")
            };
            let (result, evidence) = with_reservation_attempts_evidence(
                Arc::clone(&manager),
                "w8-call".into(),
                Some(2),
                TransportProvider.with_retry_config(
                    || async move {
                        if served_first {
                            record_transport_success();
                        }
                        Err::<(), _>(ProviderError::CreditsExhausted {
                            details: "credit balance too low".into(),
                            top_up_url: None,
                        })
                    },
                    RetryConfig::new(0, 0, 1.0, 0),
                ),
            )
            .await;
            let error = result.unwrap_err();
            let release = is_unbilled_stream_error(&error, &evidence, false, false, false);
            assert_eq!(release, !served_first);
            finalize_missing_usage(&manager, &reservation_id, release)
                .await
                .unwrap();
            let pool = manager.pool_clone().await.unwrap();
            let state: String = sqlx::query_scalar(
                "SELECT state FROM cost_reservations WHERE invocation_id = 'w8-call'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(state, if served_first { "unknown" } else { "released" });
        }
    }

    /// Record each physical attempt through the real seam: `None` is an
    /// accepted attempt, `Some(error)` a transport failure.
    async fn evidence_for(
        attempts: Vec<Option<crate::providers::errors::ProviderError>>,
    ) -> AttemptEvidence {
        let authorization = AttemptAuthorization::new(2, None);
        AUTHORIZED_ATTEMPTS
            .scope(Arc::clone(&authorization), async {
                for attempt in attempts {
                    record_transport_attempt();
                    match attempt {
                        Some(error) => record_transport_failure(&error),
                        None => record_transport_success(),
                    }
                }
            })
            .await;
        authorization.evidence()
    }

    /// The 2026-09-28 coordinator's first stream event, in shape.
    fn in_band_tpm_rejection() -> crate::providers::errors::ProviderError {
        crate::providers::errors::ProviderError::from_stream_error_event(
            "Responses API error",
            &serde_json::json!({
                "type": "tokens",
                "code": "rate_limit_exceeded",
                "message": "Rate limit reached on tokens per min (TPM): Limit 200000, \
                            Used 150233, Requested 57013. Please try again in 2.173s.",
            }),
        )
    }

    fn http_429() -> crate::providers::errors::ProviderError {
        crate::providers::errors::ProviderError::RateLimitExceeded {
            details: "HTTP 429".into(),
            retry_delay: None,
        }
    }

    #[tokio::test]
    async fn a_first_frame_in_band_rate_rejection_releases_the_sole_accepted_hold() {
        use crate::providers::errors::ProviderError;
        let rejection = in_band_tpm_rejection();
        assert!(matches!(rejection, ProviderError::RateLimitExceeded { .. }));
        assert!(rejection.is_in_band_stream_event());

        let sole = evidence_for(vec![None]).await;
        // Acceptance still defeats both transport proofs, as before.
        assert!(!sole.safe_rate_rejection);
        assert!(!sole.all_not_sent);
        assert!(sole.sole_accepted_attempt);
        assert!(is_unbilled_stream_error(
            &rejection, &sole, false, false, false
        ));

        // An earlier HTTP 429 or local refusal under the same hold proves
        // nothing was generated either, so it does not block the release.
        for earlier in [http_429(), ProviderError::NotSent("local admission".into())] {
            let evidence = evidence_for(vec![Some(earlier), None]).await;
            assert!(!evidence.safe_rate_rejection);
            assert!(!evidence.all_not_sent);
            assert!(is_unbilled_stream_error(
                &rejection, &evidence, false, false, false
            ));
        }
    }

    #[tokio::test]
    async fn an_in_band_rate_rejection_after_output_commit_or_stall_stays_unknown() {
        let rejection = in_band_tpm_rejection();
        let sole = evidence_for(vec![None]).await;
        // Any `Ok` frame first (content, reasoning, or usage-only).
        assert!(!is_unbilled_stream_error(
            &rejection, &sole, false, false, true
        ));
        assert!(!is_unbilled_stream_error(
            &rejection, &sole, true, false, false
        ));
        assert!(!is_unbilled_stream_error(
            &rejection, &sole, false, true, false
        ));
    }

    #[tokio::test]
    async fn an_in_band_rate_rejection_beside_another_billable_attempt_stays_unknown() {
        use crate::providers::errors::ProviderError;
        let rejection = in_band_tpm_rejection();
        for attempts in [
            vec![None, None],
            vec![
                Some(ProviderError::NetworkError("timeout after dispatch".into())),
                None,
            ],
            vec![Some(ProviderError::ServerError("HTTP 503".into())), None],
            vec![],
        ] {
            let evidence = evidence_for(attempts).await;
            assert!(!evidence.sole_accepted_attempt);
            assert!(!is_unbilled_stream_error(
                &rejection, &evidence, false, false, false
            ));
        }
    }

    #[tokio::test]
    async fn successful_retry_retains_hold_after_ambiguous_but_not_typed_rejection() {
        use crate::providers::errors::ProviderError;
        let ambiguous = evidence_for(vec![
            Some(ProviderError::NetworkError("timeout after dispatch".into())),
            None,
        ])
        .await;
        assert!(ambiguous.may_have_unsettled_billable_attempts());

        let typed_rejection = evidence_for(vec![Some(http_429()), None]).await;
        assert!(!typed_rejection.may_have_unsettled_billable_attempts());
    }

    #[tokio::test]
    async fn only_a_typed_in_band_rate_limit_is_an_admission_refusal() {
        use crate::providers::errors::ProviderError;
        let sole = evidence_for(vec![None]).await;
        // An HTTP-carried rate limit after an accepted attempt: unchanged.
        assert!(!is_unbilled_stream_error(
            &http_429(),
            &sole,
            false,
            false,
            false
        ));
        let server = ProviderError::from_stream_error_event(
            "Responses API error",
            &serde_json::json!({"code": "server_error", "message": "The server had an error"}),
        );
        assert!(server.is_in_band_stream_event());
        assert!(!matches!(server, ProviderError::RateLimitExceeded { .. }));
        assert!(!is_unbilled_stream_error(
            &server, &sole, false, false, false
        ));
    }

    #[tokio::test]
    async fn no_scope_means_no_reservation_governs_the_call() {
        assert_eq!(authorized_attempts(), None);
        assert!(attempt_is_authorized(1));
        assert!(attempt_is_authorized(9));
    }

    #[tokio::test]
    async fn a_scope_authorizes_exactly_the_reserved_attempts() {
        with_authorized_attempts(1, async {
            assert_eq!(authorized_attempts(), Some(1));
            assert!(attempt_is_authorized(1));
            assert!(!attempt_is_authorized(2));
        })
        .await;
        with_authorized_attempts(3, async {
            assert!(attempt_is_authorized(3));
            assert!(!attempt_is_authorized(4));
        })
        .await;
        // The scope ends with the future it wrapped.
        assert_eq!(authorized_attempts(), None);
    }

    #[tokio::test]
    async fn an_absent_count_runs_the_future_unscoped() {
        let seen = with_authorized_attempts_opt(None, async { authorized_attempts() }).await;
        assert_eq!(seen, None);
        let seen = with_authorized_attempts_opt(Some(2), async { authorized_attempts() }).await;
        assert_eq!(seen, Some(2));
    }
}
