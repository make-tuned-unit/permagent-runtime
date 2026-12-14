//! Narrow, fixed-fixture application seam for development routing trials.
//!
//! This does not promote a router. Production callers cannot mint a permit in
//! this increment; ordinary dispatch remains on its configured/derived route.
//! The preflight is read-only and reports why the current inventory is not ready.

use std::collections::BTreeSet;
#[cfg(test)]
use std::future::Future;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cost_router::inventory::{
    EligibilityConstraints, InventorySnapshot, LocalityRequirement, PaidAuthorization,
};
use crate::cost_router::laya_policy::{
    build_laya_decision_view, LocalPreference, QualityRequirement, MAX_LAYA_SHORTLIST,
};
use crate::cost_router::WorkflowRole;

const FIXTURE_ID: &str = "bounded-marker-v1";
pub(crate) const FIXTURE_MIN_CONTEXT_TOKENS: usize = 8_192;

#[derive(Debug, Clone)]
pub(crate) struct TrialPermit {
    fixture_id: &'static str,
    role: WorkflowRole,
    snapshot_id: String,
    node_id: String,
    title: String,
    description: String,
    fixture_root: PathBuf,
    eligible_candidate_ids: BTreeSet<String>,
}

impl TrialPermit {
    pub(crate) fn authorizes(
        &self,
        role: WorkflowRole,
        node_id: &str,
        title: &str,
        description: &str,
        fixture_root: &Path,
        snapshot: &InventorySnapshot,
    ) -> bool {
        self.fixture_id == FIXTURE_ID
            && self.role == role
            && self.node_id == node_id
            && self.title == title
            && self.description == description
            && fixture_root.canonicalize().ok().as_deref() == Some(self.fixture_root.as_path())
            && self.snapshot_id == snapshot.snapshot_id()
            && self.eligible_candidate_ids.len() >= 2
    }

    pub(crate) fn allows_candidate(&self, candidate_id: &str) -> bool {
        self.eligible_candidate_ids.contains(candidate_id)
    }

    /// Only deterministic local fixtures may mint permits in this increment.
    /// A production runner must first isolate config/provider state in a child
    /// process and validate a built-in fixture manifest before this constructor
    /// can be enabled outside tests.
    #[cfg(test)]
    pub(crate) fn for_fixture(
        snapshot: &InventorySnapshot,
        node_id: &str,
        title: &str,
        description: &str,
        fixture_root: &Path,
        role: WorkflowRole,
    ) -> Option<Self> {
        let view = qualified_local_view(snapshot, role);
        let eligible_candidate_ids = view
            .shortlist
            .candidates
            .iter()
            .map(|candidate| candidate.candidate_id.clone())
            .collect::<BTreeSet<_>>();
        if eligible_candidate_ids.len() < 2 {
            return None;
        }
        Some(Self {
            fixture_id: FIXTURE_ID,
            role,
            snapshot_id: snapshot.snapshot_id().to_string(),
            node_id: node_id.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            fixture_root: fixture_root.canonicalize().ok()?,
            eligible_candidate_ids,
        })
    }
}

tokio::task_local! {
    static ACTIVE_TRIAL_PERMIT: TrialPermit;
}

#[cfg(test)]
pub(crate) async fn with_trial_permit<T>(
    permit: TrialPermit,
    future: impl Future<Output = T>,
) -> T {
    ACTIVE_TRIAL_PERMIT.scope(permit, future).await
}

pub(crate) fn current_trial_permit() -> Option<TrialPermit> {
    ACTIVE_TRIAL_PERMIT.try_with(Clone::clone).ok()
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalTrialPreflight {
    pub status: String,
    pub snapshot_id: String,
    pub role: String,
    pub eligible_local_candidates: Vec<String>,
    pub min_context_tokens: usize,
    pub blockers: Vec<String>,
}

/// Read-only readiness report for the built-in local trial fixture. It never
/// modifies configuration or dispatches work. Two independently qualified
/// self-hosted local candidates are required before an isolated runner may run.
#[allow(dead_code)]
pub async fn builtin_local_trial_preflight() -> LocalTrialPreflight {
    let snapshot = crate::cost_router::inventory::decision_snapshot().await;
    let view = qualified_local_view(&snapshot, WorkflowRole::Edit);
    let candidates = view
        .shortlist
        .candidates
        .iter()
        .map(|candidate| format!("{}/{}", candidate.provider, candidate.model))
        .collect::<Vec<_>>();
    let mut blockers = Vec::new();
    if !view.roster_complete {
        blockers.push("configured model roster is incomplete".to_string());
    }
    if candidates.len() < 2 {
        blockers.push(format!(
            "requires at least two available, tool-capable, graduated local Edit candidates; found {}",
            candidates.len()
        ));
    }
    if blockers.is_empty() {
        blockers.push("isolated fixed-fixture runner is not implemented".to_string());
    }
    LocalTrialPreflight {
        status: if candidates.len() >= 2 && view.roster_complete {
            "runner_not_implemented"
        } else {
            "not_qualified"
        }
        .into(),
        snapshot_id: snapshot.snapshot_id().to_string(),
        role: WorkflowRole::Edit.as_str().to_string(),
        eligible_local_candidates: candidates,
        min_context_tokens: FIXTURE_MIN_CONTEXT_TOKENS,
        blockers,
    }
}

#[allow(dead_code)]
fn qualified_local_view(
    snapshot: &InventorySnapshot,
    role: WorkflowRole,
) -> crate::cost_router::laya_policy::LayaDecisionView {
    let constraints = EligibilityConstraints {
        automatic: true,
        role: Some(role),
        min_context: Some(FIXTURE_MIN_CONTEXT_TOKENS),
        locality: LocalityRequirement::LocalOnly,
        paid: PaidAuthorization::PinnedRolesOnly,
        max_blended_usd_per_mtok: None,
        require_confirmed_availability: true,
        allow_estimated_price: false,
    };
    build_laya_decision_view(
        snapshot,
        &constraints,
        role,
        QualityRequirement {
            require_graduation: true,
            min_context_tokens: Some(FIXTURE_MIN_CONTEXT_TOKENS),
            require_tools: true,
        },
        LocalPreference::LocalOnly,
        &Default::default(),
        MAX_LAYA_SHORTLIST,
        chrono::Utc::now(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permit_is_bound_to_exact_fixture_task_role_and_inventory_snapshot() {
        let snapshot = crate::cost_router::inventory::build_snapshot(
            crate::cost_router::inventory::InventoryInputs {
                now: Some(chrono::Utc::now()),
                ..Default::default()
            },
            &|_, _| None,
        );
        assert!(TrialPermit::for_fixture(
            &snapshot,
            "node",
            "title",
            "description",
            Path::new("/"),
            WorkflowRole::Edit
        )
        .is_none());
        let forged = TrialPermit {
            fixture_id: FIXTURE_ID,
            role: WorkflowRole::Edit,
            snapshot_id: "other snapshot".into(),
            node_id: "node".into(),
            title: "title".into(),
            description: "description".into(),
            fixture_root: PathBuf::from("/"),
            eligible_candidate_ids: ["a".to_string(), "b".to_string()].into_iter().collect(),
        };
        assert!(!forged.authorizes(
            WorkflowRole::Edit,
            "node",
            "title",
            "description",
            Path::new("/"),
            &snapshot
        ));
    }

    #[tokio::test]
    async fn trial_permit_is_task_scoped_and_does_not_leak_to_following_dispatches() {
        let permit = TrialPermit {
            fixture_id: FIXTURE_ID,
            role: WorkflowRole::Edit,
            snapshot_id: "snapshot".into(),
            node_id: "node".into(),
            title: "title".into(),
            description: "description".into(),
            fixture_root: PathBuf::from("/"),
            eligible_candidate_ids: ["a".to_string(), "b".to_string()].into_iter().collect(),
        };
        assert!(current_trial_permit().is_none());
        let seen = with_trial_permit(permit.clone(), async {
            current_trial_permit().is_some_and(|current| current.fixture_id == permit.fixture_id)
        })
        .await;
        assert!(seen);
        assert!(current_trial_permit().is_none());
    }
}
