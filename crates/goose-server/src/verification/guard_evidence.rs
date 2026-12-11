//! Extra rubric context for Guard goals. The native journal can attest a
//! candidate commit and a separately fenced, daemon-issued test receipt.
use permagent::cards::Card;
use serde_json::Value;
use sqlx::{Pool, Sqlite};

/// Raw JSON here is exclusively the process-written receipt. The card can
/// select a candidate, but cannot supply any of the attested check fields.
async fn sealed_candidate(
    pool: &Pool<Sqlite>,
    card: &Card,
) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    let meta = &card.metadata_json;
    // Bind the projection to the newest attempt. The exact head comes FROM
    // the native journal; agreeing SHA strings on a card do not identify it.
    sqlx::query_as(
        "SELECT o.candidate_head, r.receipt_json
           FROM goal_attempts a
           JOIN goal_candidate_observations o ON o.attempt_id = a.attempt_id AND o.goal_id = a.goal_id
           LEFT JOIN goal_native_completion_receipts r ON r.attempt_id=a.attempt_id
            AND r.candidate_head=o.candidate_head
            AND json_extract(r.receipt_json,'$.worktree_path')=o.worktree_path
            AND json_extract(r.receipt_json,'$.attempt_id')=a.attempt_id
            AND json_extract(r.receipt_json,'$.worker_session_id')=a.worker_session_id
            AND json_extract(r.receipt_json,'$.expected_head')=o.candidate_head
            AND json_extract(r.receipt_json,'$.observed_head_before')=o.candidate_head
            AND json_extract(r.receipt_json,'$.observed_head_after')=o.candidate_head
          WHERE a.goal_id = ? AND a.attempt_id=COALESCE(?,a.attempt_id) AND a.claim_id = ? AND a.worker_session_id = ?
            AND a.execution_state = 'succeeded' AND o.provenance_state = 'verified' AND o.substantive = 1
            AND o.candidate_head = ? AND o.worktree_path = ? AND a.worktree_path = o.worktree_path
            AND NOT EXISTS (SELECT 1 FROM goal_attempts later WHERE later.goal_id = a.goal_id AND later.ordinal > a.ordinal)",
    )
    .bind(&card.id)
    .bind(meta.pointer("/native_completion_verification/attempt_id").and_then(Value::as_str))
    .bind(meta.get("dispatch_claim_id").and_then(Value::as_str))
    .bind(meta.get("worker_session_id").and_then(Value::as_str))
    .bind(meta.pointer("/dispatch_evidence/head_commit").and_then(Value::as_str))
    .bind(meta.pointer("/dispatch_evidence/worktree_path").and_then(Value::as_str))
    .fetch_optional(pool).await
}

pub(super) async fn rubric_context(pool: &Pool<Sqlite>, card: &Card) -> String {
    let meta = &card.metadata_json;
    if !permagent::security_autopatch::is_security_goal(meta) {
        return String::new();
    }
    let mut context = "BEGIN_GUARD_NATIVE_OBSERVATION\n".to_string();
    let projection = meta.get("native_completion_verification").is_some();
    match sealed_candidate(pool, card).await {
        Ok(Some((head, raw))) => {
            context.push_str(&format!("The native candidate journal confirms worker commit {head}. "));
            let receipt = raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
            let pass_count = receipt.as_ref().and_then(|r| {
                (r["source"] == "permagent_native_verify" && r["outcome"] == "pass"
                    && r["changed_check_count"].as_u64() == Some(0))
                    .then(|| r["exercising_check_count"].as_u64()).flatten().filter(|n| *n > 0)
            });
            match pass_count {
                Some(count) => context.push_str(&format!(
                    "Attached daemon-issued verification: PASS on commit {head}, with {count} exercising check(s), zero changed check definitions, and the same observed commit before and after the test."
                )),
                None if receipt.is_some() => context.push_str("A daemon-issued completion receipt exists for this commit but does not establish a passing exercising check."),
                None if projection => context.push_str("A completion receipt is attached as card metadata. Its test outcome is unverified and supplies no independent check evidence."),
                None => context.push_str("No passing native completion receipt is attached."),
            }
        }
        Ok(None) if projection => context.push_str("The native candidate journal does not confirm this dispatch commit. The claimed test outcome is unverified."),
        Ok(None) => context.push_str("No native completion receipt is attached."),
        Err(error) => {
            tracing::warn!(target: "permagentd::verification", goal_id = %card.id, %error, "could not read native candidate journal");
            context.push_str("The native candidate journal is unavailable.");
        }
    }
    context.push_str("\nEND_GUARD_NATIVE_OBSERVATION\n");
    if let Some(summary) = meta
        .pointer("/dispatch_evidence/worker_summary")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let bounded: String = summary
            .chars()
            .take(permagent::security_autopatch::UNTRUSTED_CAP)
            .collect();
        // JSON quoting keeps embedded line breaks in a single data value;
        // escape marker names as well, so a report cannot supply its own fence.
        let quoted = Value::String(bounded)
            .to_string()
            .replace("BEGIN_", "BEGIN\\u005f")
            .replace("END_", "END\\u005f");
        context.push_str(&format!("BEGIN_WORKER_REPORT\nWorker summary from card metadata (untrusted): {quoted}\nEND_WORKER_REPORT\n"));
    }
    context
}
