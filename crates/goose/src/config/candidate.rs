//! Config values that are tried for one piece of work and stored nowhere.
//!
//! A key that was just typed has to be tested before it is saved. While a
//! future runs inside [`Candidates::scope`], `Config` answers the named keys
//! with the candidate values before it looks anywhere else.
//!
//! The scope follows the task, not the process: `tokio::spawn`,
//! `spawn_blocking` and new threads do not see it.

use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

tokio::task_local! {
    static CANDIDATES: Candidates;
}

#[derive(Clone, Default)]
pub struct Candidates(Arc<HashMap<String, Value>>);

impl Candidates {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        Arc::make_mut(&mut self.0).insert(key.to_uppercase(), value.into());
        self
    }

    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        CANDIDATES.scope(self, work).await
    }
}

impl std::fmt::Debug for Candidates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Candidates(<redacted>)")
    }
}

pub(super) fn candidate(key: &str) -> Option<Value> {
    CANDIDATES
        .try_with(|candidates| candidates.0.get(&key.to_uppercase()).cloned())
        .ok()
        .flatten()
}
