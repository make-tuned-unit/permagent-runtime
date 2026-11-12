//! Shadow contract (types and a pure verifier only).
//!
//! A shadow decision is asked with `acted = false` and the existing acting
//! decision is retained regardless of what the shadow returns. A shadow
//! failure, drop, timeout or accounting error NEVER fails or reroutes a task.
//! The backend must be a verified local loopback process configured
//! `systemone` / `local_free`; an SSH tunnel is not proof of locality. The
//! general decision deadline (`DECISION_DEADLINE`, 30 s) is far longer than a
//! shadow may wait, so shadow calls use the tight per-call timeouts below and
//! must be dispatched off the task's critical path through a bounded queue.

use super::super::{endpoint_locality, HttpTimeouts, JudgeBilling};
use crate::sovereignty::DataLocality;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropPolicy {
    /// Refuse the new request when the queue is full.
    DropNewest,
    /// Evict the oldest queued request to admit the new one.
    DropOldest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShadowConfigError {
    #[error("shadow decisions must not act")]
    Acting,
    #[error("shadow queue bound must be at least 1")]
    EmptyQueue,
    #[error("shadow connect timeout exceeds 2 s")]
    ConnectTooLong,
    #[error("shadow total timeout exceeds 5 s")]
    TotalTooLong,
    #[error("shadow total timeout is shorter than connect timeout")]
    TotalBelowConnect,
}

#[derive(Clone, Copy, Debug)]
pub struct ShadowConfig {
    /// Always false for shadow decisions; `validate` rejects true.
    pub acted: bool,
    pub queue_bound: usize,
    /// At most 2 s connect and 5 s total, as `HttpTimeouts::default()`.
    pub per_call_timeout: HttpTimeouts,
    pub drop_policy: DropPolicy,
}

impl ShadowConfig {
    pub fn new(queue_bound: usize, drop_policy: DropPolicy) -> Self {
        Self {
            acted: false,
            queue_bound,
            per_call_timeout: HttpTimeouts::default(),
            drop_policy,
        }
    }

    pub fn validate(&self) -> Result<(), ShadowConfigError> {
        if self.acted {
            return Err(ShadowConfigError::Acting);
        }
        if self.queue_bound == 0 {
            return Err(ShadowConfigError::EmptyQueue);
        }
        if self.per_call_timeout.connect > Duration::from_secs(2) {
            return Err(ShadowConfigError::ConnectTooLong);
        }
        if self.per_call_timeout.total > Duration::from_secs(5) {
            return Err(ShadowConfigError::TotalTooLong);
        }
        if self.per_call_timeout.total < self.per_call_timeout.connect {
            return Err(ShadowConfigError::TotalBelowConnect);
        }
        Ok(())
    }
}

/// What happened to one shadow request. None of these variants may change the
/// acting decision; they exist only so drops and errors are recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "snake_case")]
pub enum ShadowOutcome {
    Recorded,
    Dropped(String),
    Errored(String),
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShadowBackendError {
    #[error("shadow endpoint is not a loopback address")]
    NotLoopback,
    #[error("shadow backend must be configured local_free")]
    NotLocalFree,
}

/// Pure check that an endpoint string and billing mode meet the shadow
/// contract. It proves only what the string says; the caller must still
/// verify the process behind the loopback address is the local backend.
pub fn verify_shadow_backend(
    endpoint: &str,
    billing: JudgeBilling,
) -> Result<(), ShadowBackendError> {
    if endpoint_locality(endpoint) != DataLocality::Local {
        return Err(ShadowBackendError::NotLoopback);
    }
    if billing != JudgeBilling::LocalFree {
        return Err(ShadowBackendError::NotLocalFree);
    }
    Ok(())
}
