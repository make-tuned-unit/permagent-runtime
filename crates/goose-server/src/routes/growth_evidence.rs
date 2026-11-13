//! Fail-closed admission for model generated Grow evidence.
//!
//! Current behavior is containment until source-bound route and emitter facts
//! are available. Model prose is never admitted as an action. The model may
//! select a narrow,
//! typed measurement prerequisite and cite facts from this review; the user
//! facing action is assembled here from fixed text and those verified facts.

use super::growth_actions::{AnalyticsSummary, GrowthAction};
use serde_json::Value;
use std::collections::BTreeMap;

const MEASUREMENT_TITLE: &str = "Verify route and event semantics before proposing conversion work";
const MEASUREMENT_RECOMMENDATION: &str = "Verify current route and analytics event definitions, and document whether events can be linked to the same session, before making a conversion claim.";
pub const ADMISSION_RECEIPT: &str = "growth-evidence-v1:measurement-prerequisite";
pub const ACTION_MODE_REVIEW_ONLY: &str = "review_only";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FactKind {
    Aggregate,
    EventAggregate,
}

#[derive(Debug, Clone)]
struct Fact {
    kind: FactKind,
    rendered: String,
}

/// Immutable evidence available to one review. This includes aggregate
/// measurements only; it deliberately contains no inferred routes, event
/// semantics, linked cohorts, or checkout outcomes.
#[derive(Debug, Clone)]
pub struct EvidenceContext {
    facts: BTreeMap<String, Fact>,
}

impl EvidenceContext {
    pub fn from_summary(summary: &AnalyticsSummary) -> Self {
        let mut facts = BTreeMap::new();
        let mut add = |id: String, kind: FactKind, rendered: String| {
            facts.insert(id, Fact { kind, rendered });
        };
        add(
            "analytics.pageviews".into(),
            FactKind::Aggregate,
            format!("{} aggregate pageviews", summary.pageviews),
        );
        add(
            "analytics.sessions".into(),
            FactKind::Aggregate,
            format!("{} aggregate sessions", summary.sessions),
        );
        for (index, (name, count)) in summary.top_events.iter().enumerate() {
            add(
                format!("analytics.event.{index}"),
                FactKind::EventAggregate,
                format!("event `{name}` was recorded {count} times in aggregate"),
            );
        }
        if summary.top_events.is_empty() {
            add(
                "analytics.events.none".into(),
                FactKind::Aggregate,
                "no product events were recorded in this summary".into(),
            );
        }
        Self { facts }
    }

    /// Short server-authored block shown to the model, with citation IDs.
    pub fn render(&self) -> String {
        let facts = self
            .facts
            .iter()
            .map(|(id, fact)| format!("- `{id}`: {}", fact.rendered))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "Evidence IDs (aggregate only; these do not establish routes, event meaning, linked visitors, or conversion outcomes):\n{facts}"
        )
    }
}

/// Admit only a route-agnostic measurement prerequisite. All free-form model
/// copy is rejected, so prompt text cannot smuggle unsupported route, funnel,
/// event, or outcome assertions into a suggested card.
pub fn admit_reply(text: &str, context: &EvidenceContext) -> (Vec<GrowthAction>, usize) {
    let Some(start) = text.find('{') else {
        return (Vec::new(), 0);
    };
    let Some(end) = text.rfind('}') else {
        return (Vec::new(), 0);
    };
    let Ok(root) = serde_json::from_str::<Value>(&text[start..=end]) else {
        return (Vec::new(), 0);
    };
    let Some(items) = root.get("actions").and_then(Value::as_array) else {
        return (Vec::new(), 0);
    };

    let mut admitted = Vec::new();
    let mut rejected = 0;
    for item in items {
        if valid_measurement_proposal(item, context) {
            if admitted.is_empty() {
                admitted.push(measurement_proposal(context, item));
            } else {
                rejected += 1;
            }
        } else {
            rejected += 1;
        }
    }
    (admitted, rejected)
}

fn valid_measurement_proposal(item: &Value, context: &EvidenceContext) -> bool {
    let Some(object) = item.as_object() else {
        return false;
    };

    // The model supplies no executable prose or artifact. Unsupported claims
    // are rejected even if mislabeled as aggregate observations or proposals.
    const ALLOWED_KEYS: &[&str] = &[
        "claimKind",
        "factIds",
        "operation",
        "route",
        "event",
        "journey",
        "outcomeMetric",
        "targetMetric",
        "targetDir",
    ];
    if object
        .keys()
        .any(|key| !ALLOWED_KEYS.contains(&key.as_str()))
        || object.get("claimKind").and_then(Value::as_str) != Some("measurement_proposal")
        || object.get("operation").and_then(Value::as_str) != Some("verify_event_semantics")
        || !is_explicit_null(object.get("route"))
        || !is_explicit_null(object.get("event"))
        || !is_explicit_null(object.get("journey"))
        || !is_explicit_null(object.get("outcomeMetric"))
        || !is_explicit_null(object.get("targetMetric"))
        || !is_explicit_null(object.get("targetDir"))
    {
        return false;
    }

    let Some(ids) = object.get("factIds").and_then(Value::as_array) else {
        return false;
    };
    if ids.is_empty() || ids.len() > 4 {
        return false;
    }
    let mut has_supporting_fact = false;
    for id in ids {
        let Some(id) = id.as_str() else {
            return false;
        };
        let Some(fact) = context.facts.get(id) else {
            return false;
        };
        has_supporting_fact |=
            matches!(fact.kind, FactKind::EventAggregate) || id == "analytics.events.none";
    }
    has_supporting_fact
}

fn is_explicit_null(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_null)
}

fn measurement_proposal(context: &EvidenceContext, item: &Value) -> GrowthAction {
    let ids = item["factIds"].as_array().expect("validated factIds");
    let evidence = ids
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|id| context.facts.get(id).map(|fact| fact.rendered.as_str()))
        .collect::<Vec<_>>()
        .join("; ");
    GrowthAction {
        evidence_status: "verified".into(),
        action_mode: ACTION_MODE_REVIEW_ONLY.into(),
        title: MEASUREMENT_TITLE.into(),
        evidence,
        recommendation: MEASUREMENT_RECOMMENDATION.into(),
        steps: vec![
            "Inspect the current route declarations and analytics emitters in the owning repository.".into(),
            "Record what each event represents and whether events can be linked to one visitor session.".into(),
            "Only propose a funnel comparison after its route, event, and cohort contracts are verified.".into(),
        ],
        artifact_kind: "none".into(),
        artifact: None,
        category: "measurement".into(),
        impact: "low".into(),
        confidence: "low".into(),
        target_metric: None,
        target_dir: None,
        transfer: None,
        identity: None,
    }
}

/// Exact template check used by `split_targeted` for the one honest,
/// non-gradeable prerequisite this policy allows.
pub fn is_measurement_prerequisite(action: &GrowthAction) -> bool {
    action.evidence_status == "verified"
        && action.action_mode == ACTION_MODE_REVIEW_ONLY
        && action.title == MEASUREMENT_TITLE
        && action.recommendation == MEASUREMENT_RECOMMENDATION
        && action.category == "measurement"
        && action.target_metric.is_none()
        && action.target_dir.is_none()
        && action.artifact.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> EvidenceContext {
        EvidenceContext::from_summary(&AnalyticsSummary {
            pageviews: 244,
            sessions: 23,
            top_events: vec![("download".into(), 67), ("buy_click".into(), 12)],
            ..Default::default()
        })
    }

    fn proposal() -> Value {
        serde_json::json!({"actions":[{
            "claimKind":"measurement_proposal",
            "factIds":["analytics.event.0"],
            "operation":"verify_event_semantics",
            "route":null,
            "event":null,
            "journey":null,
            "outcomeMetric":null,
            "targetMetric":null,
            "targetDir":null
        }]})
    }

    #[test]
    fn aggregate_event_supports_a_server_authored_measurement_prerequisite() {
        let (actions, rejected) = admit_reply(&proposal().to_string(), &context());
        assert_eq!(rejected, 0);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].category, "measurement");
        assert!(actions[0].evidence.contains("download"));
        assert!(actions[0].artifact.is_none());
        assert!(is_measurement_prerequisite(&actions[0]));
        let (kept, dropped) = super::super::growth_actions::split_targeted(actions);
        assert_eq!(kept.len(), 1);
        assert!(dropped.is_empty());
    }

    #[test]
    fn historical_pageviews_cannot_be_relabelled_as_a_route_or_funnel_claim() {
        let malicious = r#"{"actions":[{"claimKind":"aggregate_observation","factIds":["analytics.pageviews"],"operation":"edit_route","route":"/to/candi/go","event":"download_click","journey":"checkout","outcomeMetric":"checkout_started","title":"Recover checkout drop-off","evidence":"244 historical pageviews, 23 checkout sessions, 67 server downloads, 2 browser clicks","recommendation":"Route visitors to /api/checkout"}]}"#;
        let (actions, rejected) = admit_reply(malicious, &context());
        assert!(actions.is_empty());
        assert_eq!(rejected, 1);
    }

    #[test]
    fn free_form_checkout_and_download_claims_are_not_admitted_even_when_relabelled() {
        let mut malicious = proposal();
        malicious["actions"][0]["title"] = Value::String("Reduce checkout abandonment".into());
        malicious["actions"][0]["recommendation"] =
            Value::String("Send download clicks to /api/checkout".into());
        malicious["actions"][0]["artifact"] = Value::String("Edit /to/candi".into());
        let (actions, rejected) = admit_reply(&malicious.to_string(), &context());
        assert!(actions.is_empty());
        assert_eq!(rejected, 1);
    }

    #[test]
    fn unknown_facts_and_session_outcome_mismatch_fail_closed() {
        let mut unknown = proposal();
        unknown["actions"][0]["factIds"] = serde_json::json!(["analytics.pageviews", "fake.route"]);
        let mut session_goal = proposal();
        session_goal["actions"][0]["targetMetric"] = Value::String("sessions".into());
        assert!(admit_reply(&unknown.to_string(), &context()).0.is_empty());
        assert!(admit_reply(&session_goal.to_string(), &context())
            .0
            .is_empty());
    }

    #[test]
    fn missing_event_data_can_support_only_the_instrumentation_prerequisite() {
        let empty = EvidenceContext::from_summary(&AnalyticsSummary {
            pageviews: 24,
            ..Default::default()
        });
        let mut reply = proposal().to_string();
        reply = reply.replace("analytics.event.0", "analytics.events.none");
        let (actions, rejected) = admit_reply(&reply, &empty);
        assert_eq!(rejected, 0);
        assert_eq!(actions.len(), 1);
        assert!(actions[0].evidence.contains("no product events"));
    }

    #[test]
    fn repeated_valid_proposals_are_capped_at_one() {
        let mut response = proposal();
        response["actions"] = serde_json::json!([
            response["actions"][0].clone(),
            response["actions"][0].clone()
        ]);
        let (actions, rejected) = admit_reply(&response.to_string(), &context());
        assert_eq!(actions.len(), 1);
        assert_eq!(rejected, 1);
    }
}
