//! Local-only HTTP adapter for the Laya typed-decision service.
//!
//! This client deliberately has no hosted fallback, environment-based endpoint, API key, or
//! redirect support. Laya's `confidence` is entropy-derived; this adapter uses only
//! `answer_confidence` (the probability of the returned choice) and requires the server's
//! observable abstention marker when a threshold is configured.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures::StreamExt;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::{Host, Url};

const ENDPOINT_PATH: &str = "v1/systemone";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_STATE_CHARS: usize = 50_000;
const MAX_TOKEN_LIMIT: usize = 8192;
const MAX_CHOICES: usize = 100;
const QUESTION_ID: &str = "candidate_model";

/// Explicit configuration for one local Laya checkpoint.
///
/// `shadow_min_answer_confidence` is a confidence gate for shadow proposals. It is not a
/// calibration claim: callers should keep Laya out of applied routing until this threshold has
/// been measured on held-out outcomes from their own DAG workload.
#[derive(Clone, Debug)]
pub struct LayaClientConfig {
    /// Literal loopback HTTP origin, for example `http://127.0.0.1:8000/`.
    pub base_url: String,
    /// Canonical built-in checkpoint alias. A published repository sentinel such as
    /// `convaiinnovations/laya` is intentionally not accepted here.
    pub checkpoint_alias: String,
    pub timeout: Duration,
    pub max_len: usize,
    pub head_max_len: usize,
    pub shadow_min_answer_confidence: f64,
}

/// Diagnostics and provenance reported by Laya for this decision.
#[derive(Clone, Debug, PartialEq)]
pub struct LayaUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub state_tokens: u64,
    pub state_tokens_dropped: u64,
    pub truncated: bool,
    pub truncated_questions: Vec<String>,
    /// Number of options the server says collapsed to indistinguishable token spans by its head
    /// budget. Laya reports aggregate counts, not which pairs collided.
    pub collapsed_options: BTreeMap<String, (u64, u64)>,
}

/// A validated Laya proposal and the server provenance that produced it.
#[derive(Clone, Debug, PartialEq)]
pub struct LayaDecision {
    pub choice: String,
    pub probabilities: BTreeMap<String, f64>,
    pub answer_confidence: f64,
    pub abstention_threshold: f64,
    pub abstention: String,
    /// Laya's inference implementation identifier (currently `laya-rl-agent`).
    pub inference_model: String,
    /// The actual checkpoint alias from `routing.model`, distinct from the inference implementation.
    pub checkpoint: String,
    /// Upstream `routing.repo` if present; for a local directory this may be a filesystem path.
    pub checkpoint_repo: Option<String>,
    /// `None` means the response did not cryptographically verify an artifact revision.
    pub checkpoint_revision: Option<String>,
    /// `None` means no calibration artifact identity was verified for this response.
    pub calibration_identity: Option<String>,
    pub routing_reason: String,
    pub usage: LayaUsage,
}

#[derive(Debug, Error)]
pub enum LayaError {
    #[error("invalid Laya client configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("Laya state or criteria are invalid: {0}")]
    InvalidInput(&'static str),
    #[error("Laya local service transport failed")]
    Transport(#[source] reqwest::Error),
    #[error("Laya returned HTTP status {0}")]
    HttpStatus(u16),
    #[error("Laya response exceeded the 1048576-byte limit")]
    ResponseTooLarge,
    #[error("Laya returned malformed JSON or an unexpected response schema")]
    Protocol,
    #[error("Laya reported that the decision was abstained or unevaluated")]
    Abstained,
    #[error(
        "Laya answer confidence {confidence:.4} is below the configured threshold {threshold:.4}"
    )]
    LowConfidence { confidence: f64, threshold: f64 },
    #[error("Laya selected a label outside the eligible candidate set")]
    IneligibleChoice,
    #[error("Laya truncated the decision input")]
    Truncated,
    #[error("Laya collapsed distinct candidate options under its token budget")]
    CollapsedOptions,
    #[error("Laya routed to checkpoint {actual:?}, expected checkpoint alias {expected:?}")]
    CheckpointMismatch { expected: String, actual: String },
}

#[derive(Debug)]
pub struct LayaClient {
    endpoint: Url,
    checkpoint_alias: String,
    max_len: usize,
    head_max_len: usize,
    min_answer_confidence: f64,
    http: reqwest::Client,
}

impl LayaClient {
    /// Construct a client that can connect only to a literal loopback HTTP address.
    pub fn new(config: LayaClientConfig) -> Result<Self, LayaError> {
        let base = Url::parse(config.base_url.trim()).map_err(|_| {
            LayaError::InvalidConfig("base_url must be a valid literal-loopback URL")
        })?;
        let literal_loopback = matches!(base.host(), Some(Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(base.host(), Some(Host::Ipv6(ip)) if ip.is_loopback());
        if base.scheme() != "http"
            || !literal_loopback
            || !base.username().is_empty()
            || base.password().is_some()
            || !matches!(base.path(), "" | "/")
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(LayaError::InvalidConfig(
                "base_url must be an origin-only HTTP URL on 127.0.0.0/8 or ::1",
            ));
        }
        if !matches!(
            config.checkpoint_alias.as_str(),
            "english" | "multilingual" | "typed-decisions"
        ) {
            return Err(LayaError::InvalidConfig(
                "checkpoint_alias must be english, multilingual, or typed-decisions",
            ));
        }
        if config.timeout.is_zero() || config.timeout > Duration::from_secs(600) {
            return Err(LayaError::InvalidConfig("timeout must be in 1ms..=600s"));
        }
        if config.max_len == 0
            || config.max_len > MAX_TOKEN_LIMIT
            || config.head_max_len == 0
            || config.head_max_len > config.max_len
        {
            return Err(LayaError::InvalidConfig(
                "token limits must satisfy 0 < head_max_len <= max_len <= 8192",
            ));
        }
        if !config.shadow_min_answer_confidence.is_finite()
            || !(0.0..=1.0).contains(&config.shadow_min_answer_confidence)
        {
            return Err(LayaError::InvalidConfig(
                "shadow_min_answer_confidence must be finite and in [0, 1]",
            ));
        }

        let mut endpoint = base;
        endpoint.set_path(ENDPOINT_PATH);
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .redirect(Policy::none())
            .no_proxy()
            .build()
            .map_err(LayaError::Transport)?;

        Ok(Self {
            endpoint,
            checkpoint_alias: config.checkpoint_alias,
            max_len: config.max_len,
            head_max_len: config.head_max_len,
            min_answer_confidence: config.shadow_min_answer_confidence,
            http,
        })
    }

    /// SHA-256 fingerprint of the exact canonical request body this client would send.
    /// The digest contains no recoverable state text and is suitable for proposal coalescing keys.
    pub fn request_fingerprint(
        &self,
        state: &str,
        criteria: &BTreeMap<String, String>,
    ) -> Result<String, LayaError> {
        let body = self.request_body(state, criteria)?;
        let encoded = serde_json::to_vec(&body).map_err(|_| LayaError::Protocol)?;
        Ok(hex::encode(Sha256::digest(encoded)))
    }

    fn request_body(
        &self,
        state: &str,
        criteria: &BTreeMap<String, String>,
    ) -> Result<Value, LayaError> {
        validate_input(state, criteria)?;
        Ok(json!({
            "state": state,
            "questions": {
                QUESTION_ID: {
                    "type": "choice",
                    "instructions": "Choose the lowest-cost model among the candidates that meet the stated requirements. The caller verifies the proposal.",
                    "criteria": criteria,
                }
            },
            "model": self.checkpoint_alias,
            "max_len": self.max_len,
            "head_max_len": self.head_max_len,
            "min_confidence": self.min_answer_confidence,
        }))
    }

    /// Ask one typed choice question over the caller's already-filtered eligible candidates.
    ///
    /// The client validates exact candidate membership, probability shape, confidence, explicit
    /// abstention state, the configured Laya checkpoint alias, and all truncation/collision diagnostics.
    /// It never turns a Laya proposal into an applied model route itself.
    pub async fn decide(
        &self,
        state: &str,
        criteria: &BTreeMap<String, String>,
    ) -> Result<LayaDecision, LayaError> {
        let request = self.request_body(state, criteria)?;

        let response = self
            .http
            .post(self.endpoint.clone())
            .json(&request)
            .send()
            .await
            .map_err(LayaError::Transport)?;
        if !response.status().is_success() {
            return Err(LayaError::HttpStatus(response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(LayaError::ResponseTooLarge);
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(LayaError::Transport)?;
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(LayaError::ResponseTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| LayaError::Protocol)?;
        validate_response(
            &value,
            criteria.keys().cloned().collect(),
            &self.checkpoint_alias,
            self.min_answer_confidence,
        )
    }
}

fn validate_input(state: &str, criteria: &BTreeMap<String, String>) -> Result<(), LayaError> {
    if state.trim().is_empty() || state.chars().count() > MAX_STATE_CHARS {
        return Err(LayaError::InvalidInput(
            "state must be non-empty and at most 50,000 characters",
        ));
    }
    if !(2..=MAX_CHOICES).contains(&criteria.len()) {
        return Err(LayaError::InvalidInput(
            "criteria must contain 2..=100 candidates",
        ));
    }
    if criteria.iter().any(|(label, description)| {
        label.trim().is_empty()
            || label.len() > 128
            || description.trim().is_empty()
            || description.chars().count() > 2000
    }) {
        return Err(LayaError::InvalidInput(
            "candidate labels must be short and descriptions non-empty and bounded",
        ));
    }
    Ok(())
}

fn validate_response(
    value: &Value,
    eligible: BTreeSet<String>,
    expected_checkpoint: &str,
    threshold: f64,
) -> Result<LayaDecision, LayaError> {
    let root = value.as_object().ok_or(LayaError::Protocol)?;
    let inference_model = required_string(root.get("model"))?;
    let routing = root
        .get("routing")
        .and_then(Value::as_object)
        .ok_or(LayaError::Protocol)?;
    let checkpoint = required_string(routing.get("model"))?;
    if checkpoint != expected_checkpoint {
        return Err(LayaError::CheckpointMismatch {
            expected: expected_checkpoint.to_owned(),
            actual: checkpoint,
        });
    }
    let checkpoint_repo = routing
        .get("repo")
        .map(|repo| repo.as_str().map(str::to_owned).ok_or(LayaError::Protocol))
        .transpose()?;
    let routing_reason = required_string(routing.get("reason"))?;

    let answers = root
        .get("answers")
        .and_then(Value::as_object)
        .filter(|answers| answers.len() == 1)
        .ok_or(LayaError::Protocol)?;
    let answer = answers
        .get(QUESTION_ID)
        .and_then(Value::as_object)
        .ok_or(LayaError::Protocol)?;
    if answer.get("type").and_then(Value::as_str) != Some("choice") {
        return Err(LayaError::Protocol);
    }
    let choice = required_string(answer.get("choice"))?;
    if !eligible.contains(&choice) {
        return Err(LayaError::IneligibleChoice);
    }
    let probabilities_obj = answer
        .get("probabilities")
        .and_then(Value::as_object)
        .ok_or(LayaError::Protocol)?;
    if probabilities_obj.keys().cloned().collect::<BTreeSet<_>>() != eligible {
        return Err(LayaError::Protocol);
    }
    let mut probabilities = BTreeMap::new();
    let mut sum = 0.0;
    for (label, probability) in probabilities_obj {
        let p = finite_probability(probability)?;
        sum += p;
        probabilities.insert(label.clone(), p);
    }
    if (sum - 1.0).abs() > 0.02 {
        return Err(LayaError::Protocol);
    }
    let answer_confidence =
        finite_probability(answer.get("answer_confidence").ok_or(LayaError::Protocol)?)?;
    let chosen_probability = *probabilities.get(&choice).ok_or(LayaError::Protocol)?;
    if let Some((_, top_probability)) = probabilities.iter().max_by(|a, b| a.1.total_cmp(b.1)) {
        if chosen_probability < *top_probability {
            return Err(LayaError::Protocol);
        }
    }

    let abstention = required_string(answer.get("abstention"))?;
    if abstention != "passed" {
        return Err(LayaError::Abstained);
    }
    let abstention_threshold = finite_probability(
        answer
            .get("abstention_threshold")
            .ok_or(LayaError::Protocol)?,
    )?;
    if (abstention_threshold - threshold).abs() > 0.0001 {
        return Err(LayaError::Protocol);
    }
    if answer.get("low_confidence").and_then(Value::as_bool) == Some(true) {
        return Err(LayaError::Abstained);
    }
    if answer_confidence < threshold {
        return Err(LayaError::LowConfidence {
            confidence: answer_confidence,
            threshold,
        });
    }

    let usage = root
        .get("usage")
        .and_then(Value::as_object)
        .ok_or(LayaError::Protocol)?;
    let input_tokens = required_u64(usage.get("input_tokens"))?;
    let output_tokens = required_u64(usage.get("output_tokens"))?;
    let state_tokens = required_u64(usage.get("state_tokens"))?;
    let state_tokens_dropped = required_u64(usage.get("state_tokens_dropped"))?;
    let truncated = usage
        .get("truncated")
        .and_then(Value::as_bool)
        .ok_or(LayaError::Protocol)?;
    let truncated_questions = usage
        .get("truncated_questions")
        .and_then(Value::as_array)
        .ok_or(LayaError::Protocol)?
        .iter()
        .map(|qid| qid.as_str().map(str::to_owned).ok_or(LayaError::Protocol))
        .collect::<Result<Vec<_>, _>>()?;
    if truncated != (state_tokens_dropped > 0)
        || truncated != !truncated_questions.is_empty()
        || truncated
    {
        return Err(LayaError::Truncated);
    }
    let mut collapsed_options = BTreeMap::new();
    if let Some(options) = usage.get("options") {
        let options = options.as_object().ok_or(LayaError::Protocol)?;
        for (qid, stats) in options {
            let stats = stats.as_object().ok_or(LayaError::Protocol)?;
            let total = required_u64(stats.get("total"))?;
            let distinct = required_u64(stats.get("distinct"))?;
            if total == 0 || distinct > total {
                return Err(LayaError::Protocol);
            }
            collapsed_options.insert(qid.clone(), (total, distinct));
        }
    }
    if !collapsed_options.is_empty() {
        return Err(LayaError::CollapsedOptions);
    }

    Ok(LayaDecision {
        choice,
        probabilities,
        answer_confidence,
        abstention_threshold,
        abstention,
        inference_model,
        checkpoint,
        checkpoint_repo,
        checkpoint_revision: None,
        calibration_identity: None,
        routing_reason,
        usage: LayaUsage {
            input_tokens,
            output_tokens,
            state_tokens,
            state_tokens_dropped,
            truncated,
            truncated_questions,
            collapsed_options,
        },
    })
}

fn required_string(value: Option<&Value>) -> Result<String, LayaError> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or(LayaError::Protocol)
}

fn finite_probability(value: &Value) -> Result<f64, LayaError> {
    let number = value.as_f64().ok_or(LayaError::Protocol)?;
    if number.is_finite() && (0.0..=1.0).contains(&number) {
        Ok(number)
    } else {
        Err(LayaError::Protocol)
    }
}

fn required_u64(value: Option<&Value>) -> Result<u64, LayaError> {
    value.and_then(Value::as_u64).ok_or(LayaError::Protocol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::json;

    fn criteria() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "cheap".to_owned(),
                "Eligible for simple verified tasks".to_owned(),
            ),
            (
                "strong".to_owned(),
                "Eligible for difficult or uncertain tasks".to_owned(),
            ),
        ])
    }

    fn response() -> Value {
        json!({
            "model": "laya-rl-agent",
            "routing": {"model": "english", "reason": "Explicit model pin"},
            "answers": {"candidate_model": {
                "type": "choice",
                "choice": "cheap",
                "probabilities": {"cheap": 0.94, "strong": 0.06},
                "confidence": 0.36,
                "answer_confidence": 0.94,
                "abstention": "passed",
                "abstention_threshold": 0.9
            }},
            "usage": {
                "input_tokens": 77,
                "output_tokens": 0,
                "state_tokens": 42,
                "state_tokens_dropped": 0,
                "truncated": false,
                "truncated_questions": []
            }
        })
    }

    fn validate(value: &Value) -> Result<LayaDecision, LayaError> {
        validate_response(value, criteria().into_keys().collect(), "english", 0.9)
    }

    #[test]
    fn validates_confidence_not_entropy_and_preserves_provenance() {
        let mut payload = response();
        payload["routing"]["repo"] = json!("/external/laya/checkpoints/english");
        let decision = validate(&payload).unwrap();
        assert_eq!(decision.choice, "cheap");
        assert_eq!(decision.answer_confidence, 0.94);
        assert_eq!(decision.checkpoint, "english");
        assert_eq!(
            decision.checkpoint_repo.as_deref(),
            Some("/external/laya/checkpoints/english")
        );
        assert_eq!(decision.checkpoint_revision, None);
        assert_eq!(decision.calibration_identity, None);
        assert_eq!(decision.inference_model, "laya-rl-agent");
        assert_eq!(decision.usage.input_tokens, 77);
    }

    #[test]
    fn rejects_non_loopback_or_non_http_origins_and_repository_sentinel() {
        for (base_url, alias) in [
            ("https://127.0.0.1:8000/", "english"),
            ("http://localhost:8000/", "english"),
            ("http://192.168.1.4:8000/", "english"),
            ("http://127.0.0.1:8000/", "convaiinnovations/laya"),
        ] {
            let result = LayaClient::new(LayaClientConfig {
                base_url: base_url.to_owned(),
                checkpoint_alias: alias.to_owned(),
                timeout: Duration::from_secs(2),
                max_len: 512,
                head_max_len: 192,
                shadow_min_answer_confidence: 0.9,
            });
            assert!(matches!(result, Err(LayaError::InvalidConfig(_))));
        }
    }

    #[test]
    fn request_fingerprint_is_deterministic_without_exposing_request_text() {
        let client = LayaClient::new(LayaClientConfig {
            base_url: "http://127.0.0.1:8000/".to_owned(),
            checkpoint_alias: "english".to_owned(),
            timeout: Duration::from_secs(2),
            max_len: 512,
            head_max_len: 192,
            shadow_min_answer_confidence: 0.9,
        })
        .unwrap();
        let state = "Private task summary";
        let first = client.request_fingerprint(state, &criteria()).unwrap();
        let second = client.request_fingerprint(state, &criteria()).unwrap();
        assert_eq!(first, second);
        assert!(!first.contains(state));

        let mut different_rubric = criteria();
        different_rubric.insert("cheap".to_owned(), "A changed rubric".to_owned());
        assert_ne!(
            first,
            client
                .request_fingerprint(state, &different_rubric)
                .unwrap()
        );

        let client_with_different_controls = LayaClient::new(LayaClientConfig {
            base_url: "http://127.0.0.1:8000/".to_owned(),
            checkpoint_alias: "english".to_owned(),
            timeout: Duration::from_secs(2),
            max_len: 512,
            head_max_len: 191,
            shadow_min_answer_confidence: 0.8,
        })
        .unwrap();
        assert_ne!(
            first,
            client_with_different_controls
                .request_fingerprint(state, &criteria())
                .unwrap()
        );
    }

    #[test]
    fn rejects_ineligible_choice_and_missing_diagnostics() {
        let mut bad_choice = response();
        bad_choice["answers"][QUESTION_ID]["choice"] = json!("hosted-provider");
        assert!(matches!(
            validate(&bad_choice),
            Err(LayaError::IneligibleChoice)
        ));

        let mut no_usage_diagnostics = response();
        no_usage_diagnostics["usage"]
            .as_object_mut()
            .unwrap()
            .remove("truncated");
        assert!(matches!(
            validate(&no_usage_diagnostics),
            Err(LayaError::Protocol)
        ));
    }

    #[test]
    fn accepts_calibrated_answer_confidence_that_differs_from_raw_max_probability() {
        let mut binned = response();
        binned["answers"][QUESTION_ID]["probabilities"]["cheap"] = json!(0.65);
        binned["answers"][QUESTION_ID]["probabilities"]["strong"] = json!(0.35);
        binned["answers"][QUESTION_ID]["answer_confidence"] = json!(0.92);
        let decision = validate(&binned).unwrap();
        assert_eq!(decision.probabilities["cheap"], 0.65);
        assert_eq!(decision.answer_confidence, 0.92);

        binned["answers"][QUESTION_ID]["probabilities"]["cheap"] = json!(0.95);
        binned["answers"][QUESTION_ID]["probabilities"]["strong"] = json!(0.05);
        binned["answers"][QUESTION_ID]["answer_confidence"] = json!(0.7);
        assert!(matches!(
            validate(&binned),
            Err(LayaError::LowConfidence {
                confidence: 0.7,
                threshold: 0.9
            })
        ));
    }

    #[test]
    fn rejects_a_choice_that_is_not_the_raw_probability_maximum() {
        let mut payload = response();
        payload["answers"][QUESTION_ID]["choice"] = json!("strong");
        payload["answers"][QUESTION_ID]["answer_confidence"] = json!(0.94);
        assert!(matches!(validate(&payload), Err(LayaError::Protocol)));
    }

    #[test]
    fn rejects_abstention_low_confidence_and_mismatched_checkpoint() {
        let mut abstained = response();
        abstained["answers"][QUESTION_ID]["abstention"] = json!("abstained");
        assert!(matches!(validate(&abstained), Err(LayaError::Abstained)));

        let mut low = response();
        low["answers"][QUESTION_ID]["answer_confidence"] = json!(0.89);
        low["answers"][QUESTION_ID]["probabilities"]["cheap"] = json!(0.89);
        low["answers"][QUESTION_ID]["probabilities"]["strong"] = json!(0.11);
        assert!(matches!(
            validate(&low),
            Err(LayaError::LowConfidence { .. })
        ));

        let mut wrong_checkpoint = response();
        wrong_checkpoint["routing"]["model"] = json!("multilingual");
        assert!(matches!(
            validate(&wrong_checkpoint),
            Err(LayaError::CheckpointMismatch { .. })
        ));
    }

    #[test]
    fn rejects_state_truncation_and_collapsed_options() {
        let mut truncated = response();
        truncated["usage"]["truncated"] = json!(true);
        truncated["usage"]["state_tokens_dropped"] = json!(4);
        truncated["usage"]["truncated_questions"] = json!([QUESTION_ID]);
        assert!(matches!(validate(&truncated), Err(LayaError::Truncated)));

        let mut collapsed = response();
        collapsed["usage"]["options"] = json!({
            QUESTION_ID: {"total": 2, "distinct": 1, "tokens_per_option": 1}
        });
        assert!(matches!(
            validate(&collapsed),
            Err(LayaError::CollapsedOptions)
        ));
    }

    async fn mock_response(
        Json(request): Json<Value>,
    ) -> Result<Json<Value>, axum::http::StatusCode> {
        if request.get("model").and_then(Value::as_str) != Some("english")
            || request.get("max_len").and_then(Value::as_u64) != Some(512)
            || request
                .get("min_confidence")
                .and_then(Value::as_f64)
                .is_none_or(|value| (value - 0.9).abs() > 0.0001)
            || request.get("state").and_then(Value::as_str) != Some("Short DAG task summary")
            || request
                .get("questions")
                .and_then(|questions| questions.get(QUESTION_ID))
                .and_then(|question| question.get("criteria"))
                .and_then(Value::as_object)
                .is_none_or(|candidate_map| candidate_map.len() != 2)
        {
            return Err(axum::http::StatusCode::BAD_REQUEST);
        }
        Ok(Json(response()))
    }

    #[tokio::test]
    async fn posts_to_pinned_loopback_endpoint_and_parses_response() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route("/v1/systemone", post(mock_response));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = LayaClient::new(LayaClientConfig {
            base_url: format!("http://{address}/"),
            checkpoint_alias: "english".to_owned(),
            timeout: Duration::from_secs(2),
            max_len: 512,
            head_max_len: 192,
            shadow_min_answer_confidence: 0.9,
        })
        .unwrap();
        let decision = client
            .decide("Short DAG task summary", &criteria())
            .await
            .unwrap();
        assert_eq!(decision.choice, "cheap");
        assert_eq!(decision.checkpoint, "english");
        server.abort();
    }
}
