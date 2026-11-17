//! Test-only utilities for the scheduler
#![cfg(test)]

use once_cell::sync::Lazy;
use std::sync::Arc;
use tokio::sync::Mutex;

use permagent::providers::base::Provider as GooseProvider;

static TEST_PROVIDER: Lazy<Mutex<Option<Arc<dyn GooseProvider>>>> = Lazy::new(|| Mutex::new(None));

/// Register a default provider for scheduler job executions when running under tests.
/// The provider will be used by [`Scheduler`] when no provider_override is supplied.
pub async fn set_test_provider(p: Arc<dyn GooseProvider>) {
    let mut guard = TEST_PROVIDER.lock().await;
    *guard = Some(p);
}

pub async fn get_test_provider() -> Option<Arc<dyn GooseProvider>> {
    TEST_PROVIDER.lock().await.clone()
}

/// Test binaries and examples never act on real machine state (launchd,
/// LaunchAgent plists, the user's trading bot): see
/// `permagent::config::base::real_side_effects_forbidden`.
#[ctor::ctor(unsafe)]
fn forbid_real_side_effects_in_this_binary() {
    permagent::config::base::forbid_real_side_effects();
}
