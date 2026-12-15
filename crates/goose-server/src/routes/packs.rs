//! Role-routing packs — the HTTP seam for `permagent packs recommend` / `apply`.
//!
//! Review exact routes before saving. Apply rechecks the reviewed batch and
//! fills only missing keys under the same file lock as the CLI.

use crate::routes::errors::ErrorResponse;
use axum::{
    routing::{get, post},
    Json, Router,
};
use permagent::cost_router::{
    configured_role_models, mappings_to_persist, recommend_configured_async,
    role_map::fill_role_models, should_prompt_role_routing, Recommendation,
};
use serde::{Deserialize, Serialize};

#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, utoipa::ToSchema,
)]
pub struct ConfiguredRole {
    pub role: String,
    pub provider: String,
    pub model: String,
}

#[derive(Serialize)]
pub struct PacksResponse {
    pub can_fill_unconfigured: bool,
    pub prompt: bool,
    pub configured: Vec<ConfiguredRole>,
    pub recommendation: Recommendation,
}

#[derive(Serialize)]
pub struct ApplyPacksResponse {
    pub applied: Vec<ConfiguredRole>,
}

#[utoipa::path(
    get,
    path = "/api/packs",
    responses((status = 200, description = "Recommendation plus configured role map")),
)]
pub async fn get_packs() -> Result<Json<PacksResponse>, ErrorResponse> {
    let recommendation = recommend_configured_async().await;
    let configured = configured_role_models()
        .into_iter()
        .map(|(role, rm)| ConfiguredRole {
            role: role.as_str().to_string(),
            provider: rm.provider,
            model: rm.model,
        })
        .collect::<Vec<_>>();
    let prompt = should_prompt_role_routing(configured.is_empty(), &recommendation.recommendations);
    Ok(Json(PacksResponse {
        can_fill_unconfigured: true,
        prompt,
        configured,
        recommendation,
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ApplyPacksRequest {
    pub expected: Vec<ConfiguredRole>,
}

fn matches_review(mut expected: Vec<ConfiguredRole>, current: &[ConfiguredRole]) -> bool {
    let mut actual = current.to_vec();
    actual.sort();
    expected.sort();
    expected == actual
}

#[utoipa::path(
    post,
    path = "/api/packs/apply",
    request_body = ApplyPacksRequest,
    responses((status = 200, description = "Persisted role mappings"),
              (status = 409, description = "Routes changed after review")),
)]
pub async fn apply_packs(
    Json(request): Json<ApplyPacksRequest>,
) -> Result<Json<ApplyPacksResponse>, ErrorResponse> {
    let recommendation = recommend_configured_async().await;
    let configured = configured_role_models();
    let mut to_persist = mappings_to_persist(&recommendation.recommendations);
    to_persist.retain(|(role, _, _)| !configured.iter().any(|(pin, _)| role == pin));
    let applied = to_persist
        .iter()
        .map(|(role, provider, model)| ConfiguredRole {
            role: role.as_str().into(),
            provider: provider.clone(),
            model: model.clone(),
        })
        .collect::<Vec<_>>();
    if !matches_review(request.expected, &applied) || !fill_role_models(&to_persist)? {
        return Err(ErrorResponse::conflict(
            "Routes changed or a role has a partial configuration. Review worker routing again.",
        ));
    }
    if applied.is_empty() {
        return Ok(Json(ApplyPacksResponse { applied }));
    }
    permagent::agents::self_knowledge::usage::record_usage("cost_optimizer");
    Ok(Json(ApplyPacksResponse { applied }))
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/packs", get(get_packs))
        .route("/api/packs/apply", post(apply_packs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::cost_router::{RoleRecommendation, WorkflowRole};

    fn rec(role: WorkflowRole, provider: &str, model: &str) -> RoleRecommendation {
        RoleRecommendation {
            role,
            provider: provider.to_string(),
            model: model.to_string(),
            display_name: model.to_string(),
            family: provider.to_string(),
            blended_cost_per_mtok: 0.0,
            reason: String::new(),
            warnings: Vec::new(),
            floor_met: true,
        }
    }

    #[test]
    fn apply_requires_the_exact_reviewed_deployments_in_any_order() {
        let first = ConfiguredRole {
            role: "edit".into(),
            provider: "ollama".into(),
            model: "qwen3-coder:30b".into(),
        };
        let second = ConfiguredRole {
            role: "review".into(),
            provider: "cloud".into(),
            model: "model".into(),
        };
        let current = [first.clone(), second.clone()];
        assert!(matches_review(
            vec![second.clone(), first.clone()],
            &current
        ));
        assert!(!matches_review(vec![second.clone()], &current));
        assert!(!matches_review(
            vec![first.clone(), first.clone()],
            &current
        ));
        let changed = ConfiguredRole {
            model: "qwen3-coder".into(),
            ..first
        };
        assert!(!matches_review(vec![second, changed], &current));
        assert!(serde_json::from_str::<ApplyPacksRequest>("{}").is_err());
    }

    #[test]
    fn prompt_is_true_when_single_model_and_two_distinct_recs() {
        let recs = vec![
            rec(WorkflowRole::Orchestrate, "anthropic", "claude-opus-4-6"),
            rec(WorkflowRole::Mechanical, "ollama", "qwen3"),
        ];
        assert!(
            should_prompt_role_routing(true, &recs),
            "unconfigured + two distinct recommended models must prompt Apply"
        );
        assert!(
            !should_prompt_role_routing(false, &recs),
            "already-configured maps must not nag"
        );
    }

    #[test]
    fn prompt_is_false_when_considered_is_empty() {
        assert!(!should_prompt_role_routing(true, &[]));
    }
}
