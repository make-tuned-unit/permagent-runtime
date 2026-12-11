//! First-inference generation guard for routes selected in Applied mode.
//!
//! The guard is scoped to one worker task and checked at the provider's HTTP
//! POST handoff, after adapter setup and async authentication have completed.
//! It does not hold a registry lock across transport. Once the first POST is
//! admitted, later turns use the same selected route even if inventory changes.

use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use crate::providers::errors::ProviderError;

const PENDING: u8 = 0;
const ADMITTED: u8 = 1;
const REFUSED: u8 = 2;

tokio::task_local! {
    static FIRST_REQUEST_GUARD: Arc<FirstRequestState>;
}

struct FirstRequestState {
    expected_generation: u64,
    state: AtomicU8,
}

/// Outcome handle retained by the worker launcher so it can distinguish a
/// pre-send refusal from failures after a request was admitted.
#[derive(Clone)]
pub(crate) struct FirstRequestGuard(Arc<FirstRequestState>);

impl FirstRequestGuard {
    pub(crate) fn was_refused_before_send(&self) -> bool {
        self.0.state.load(Ordering::Acquire) == REFUSED
    }

    pub(crate) fn refusal_reason(&self) -> String {
        format!(
            "inventory generation changed before first inference POST (expected {})",
            self.0.expected_generation
        )
    }
}

/// Scope a worker run to the inventory generation its Applied route used.
/// `None` leaves non-Applied dispatches untouched.
pub(crate) async fn with_first_request_guard<F: Future>(
    expected_generation: Option<u64>,
    future: F,
) -> (F::Output, Option<FirstRequestGuard>) {
    let Some(expected_generation) = expected_generation else {
        return (future.await, None);
    };
    let state = Arc::new(FirstRequestState {
        expected_generation,
        state: AtomicU8::new(PENDING),
    });
    let output = FIRST_REQUEST_GUARD.scope(Arc::clone(&state), future).await;
    (output, Some(FirstRequestGuard(state)))
}

/// Admit the first provider-attempt POST, or return a typed proof that it was
/// not sent. Called only at a transport boundary while an active provider
/// attempt is installed.
pub(crate) fn admit_first_request() -> Result<(), ProviderError> {
    let Ok(state) = FIRST_REQUEST_GUARD.try_with(Arc::clone) else {
        return Ok(());
    };
    loop {
        match state.state.load(Ordering::Acquire) {
            ADMITTED => return Ok(()),
            REFUSED => {
                return Err(ProviderError::NotSent(format!(
                    "Applied route refused: {}",
                    FirstRequestGuard(Arc::clone(&state)).refusal_reason()
                )));
            }
            PENDING => {
                let current = crate::cost_router::inventory::decision_generation();
                let next = if current == state.expected_generation {
                    ADMITTED
                } else {
                    REFUSED
                };
                if state
                    .state
                    .compare_exchange(PENDING, next, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    if next == REFUSED {
                        return Err(ProviderError::NotSent(format!(
                            "Applied route refused: {} (current generation {})",
                            FirstRequestGuard(Arc::clone(&state)).refusal_reason(),
                            current
                        )));
                    }
                    return Ok(());
                }
            }
            _ => unreachable!("invalid first-request guard state"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::api_client::{ApiClient, AuthMethod, AuthProvider};
    use anyhow::Result as AnyResult;
    use async_trait::async_trait;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::Router;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::time::Duration;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct AuthBarrier {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl AuthProvider for AuthBarrier {
        async fn get_auth_header(&self) -> AnyResult<(String, String)> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(("Authorization".into(), "Bearer test".into()))
        }
    }

    #[derive(Clone)]
    struct RequestCounts {
        inference: Arc<AtomicUsize>,
        metadata: Arc<AtomicUsize>,
    }

    async fn count_post(State(counts): State<RequestCounts>) -> StatusCode {
        counts.inference.fetch_add(1, AtomicOrdering::SeqCst);
        StatusCode::OK
    }

    async fn count_metadata_post(State(counts): State<RequestCounts>) -> StatusCode {
        counts.metadata.fetch_add(1, AtomicOrdering::SeqCst);
        StatusCode::OK
    }

    async fn fake_server() -> (
        String,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let posts = Arc::new(AtomicUsize::new(0));
        let metadata_posts = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/inference", post(count_post))
            .route("/api/show", post(count_metadata_post))
            .with_state(RequestCounts {
                inference: Arc::clone(&posts),
                metadata: Arc::clone(&metadata_posts),
            });
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}"), posts, metadata_posts, server)
    }

    #[tokio::test]
    #[serial_test::serial(routing_env, receipts_global_registry)]
    async fn stale_generation_during_async_auth_refuses_before_inference_post() {
        let _restore = crate::cost_router::derived::RoutingCacheTestGuard::new();
        let (host, posts, metadata_posts, server) = fake_server().await;
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let auth = AuthBarrier {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        };
        let client = ApiClient::with_timeout(
            host.clone(),
            AuthMethod::Custom(Box::new(auth)),
            Duration::from_secs(5),
        )
        .unwrap();
        // This scope is entered only after the worker's dispatch-start gate.
        let expected = crate::cost_router::inventory::decision_generation();
        let request = tokio::spawn(async move {
            with_first_request_guard(Some(expected), async {
                let metadata_client = ApiClient::with_timeout(
                    host.clone(),
                    AuthMethod::NoAuth,
                    Duration::from_secs(5),
                )
                .unwrap();
                metadata_client
                    .request(None, "api/show")
                    .response_post(&json!({"model": "fixture"}))
                    .await
                    .unwrap();
                let result = crate::cost_router::authorized_attempts::with_active_provider_attempt(
                    1,
                    async {
                        client
                            .request(None, "inference")
                            .response_post(&json!({"model": "fixture"}))
                            .await
                    },
                )
                .await;
                let retry_client =
                    ApiClient::with_timeout(host, AuthMethod::NoAuth, Duration::from_secs(5))
                        .unwrap();
                let retry = crate::cost_router::authorized_attempts::with_active_provider_attempt(
                    2,
                    async {
                        retry_client
                            .request(None, "inference")
                            .response_post(&json!({"model": "fixture"}))
                            .await
                    },
                )
                .await;
                (result, retry)
            })
            .await
        });

        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .expect("request must finish async auth setup before guard check");
        crate::cost_router::inventory::mark_stale();
        release.notify_one();

        let ((result, retry), guard) = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .expect("guarded request must settle promptly")
            .unwrap();
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("stale Applied generation must refuse the inference POST"),
        };
        assert!(matches!(
            error.downcast::<ProviderError>(),
            Ok(ProviderError::NotSent(_))
        ));
        let retry_error = match retry {
            Err(error) => error,
            Ok(_) => panic!("a refused first request permanently closes the Applied guard"),
        };
        assert!(matches!(
            retry_error.downcast::<ProviderError>(),
            Ok(ProviderError::NotSent(_))
        ));
        assert!(guard.unwrap().was_refused_before_send());
        assert_eq!(posts.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(metadata_posts.load(AtomicOrdering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    #[serial_test::serial(routing_env, receipts_global_registry)]
    async fn current_first_post_admits_later_turns_and_unscoped_calls() {
        let _restore = crate::cost_router::derived::RoutingCacheTestGuard::new();
        // The decision generation is process-wide, and any other test's config
        // write bumps it (`derived::invalidate_derived_role_map` ->
        // `inventory::mark_stale`) without sharing this test's serial keys. A
        // first POST refused because such a bump landed between reading
        // `expected` and sending is that race, not a guard bug: retry with a
        // fresh generation. A refusal while `expected` is still current fails
        // exactly as before.
        let mut attempt = 0;
        let (host, posts, server) = loop {
            attempt += 1;
            let (host, posts, _metadata_posts, server) = fake_server().await;
            let expected = crate::cost_router::inventory::decision_generation();
            let ((results, current_at_first), guard) =
                with_first_request_guard(Some(expected), async {
                    let first_client = ApiClient::with_timeout(
                        host.clone(),
                        AuthMethod::NoAuth,
                        Duration::from_secs(5),
                    )
                    .unwrap();
                    let first =
                        crate::cost_router::authorized_attempts::with_active_provider_attempt(
                            1,
                            async {
                                first_client
                                    .request(None, "inference")
                                    .response_post(&json!({"model": "fixture"}))
                                    .await
                            },
                        )
                        .await;
                    let current_at_first =
                        crate::cost_router::inventory::decision_generation() == expected;
                    crate::cost_router::inventory::mark_stale();
                    let later_client = ApiClient::with_timeout(
                        host.clone(),
                        AuthMethod::NoAuth,
                        Duration::from_secs(5),
                    )
                    .unwrap();
                    let later =
                        crate::cost_router::authorized_attempts::with_active_provider_attempt(
                            2,
                            async {
                                later_client
                                    .request(None, "inference")
                                    .response_post(&json!({"model": "fixture"}))
                                    .await
                            },
                        )
                        .await;
                    ((first, later), current_at_first)
                })
                .await;
            if results.0.is_err() && !current_at_first && attempt < 5 {
                server.abort();
                continue;
            }
            assert!(
                results.0.is_ok(),
                "a current generation admits the first POST (attempt {attempt})"
            );
            assert!(
                results.1.is_ok(),
                "later turns on an admitted route stay allowed"
            );
            assert!(!guard.unwrap().was_refused_before_send());
            assert_eq!(posts.load(AtomicOrdering::SeqCst), 2);
            break (host, posts, server);
        };

        let client =
            ApiClient::with_timeout(host, AuthMethod::NoAuth, Duration::from_secs(5)).unwrap();
        let (unscoped, no_guard) = with_first_request_guard(
            None,
            crate::cost_router::authorized_attempts::with_active_provider_attempt(3, async {
                client
                    .request(None, "inference")
                    .response_post(&json!({"model": "fixture"}))
                    .await
            }),
        )
        .await;
        assert!(unscoped.is_ok(), "non-Applied dispatches remain unchanged");
        assert!(no_guard.is_none());
        assert_eq!(posts.load(AtomicOrdering::SeqCst), 3);
        server.abort();
    }
}
