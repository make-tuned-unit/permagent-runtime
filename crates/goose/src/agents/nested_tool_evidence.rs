//! Host-observed Code Mode child-call evidence.
//!
//! Receipts are written to a private SQLite table, separately from the
//! model-authored Code Mode return value and ordinary conversation. Only a
//! real guarded dispatch can create them.

use crate::conversation::message::{Message, MessageContent, ToolRequest};
use crate::session::SessionManager;
use anyhow::{anyhow, Context, Result};
use rmcp::model::{CallToolRequestParams, CallToolResult, ErrorCode, ErrorData};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Pool, Row, Sqlite};

const MAX_VERIFY_RESULT_BYTES: usize = 128 * 1024;
const MAX_VERIFY_RESULTS_PER_SESSION_BYTES: i64 = 8 * 1024 * 1024;
const MAX_EVENTS_PER_SESSION: i64 = 4096;
const UNCERTAIN_MUTATION_MARKER: &str = "permagent: nested mutation effects unknown";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct NestedToolEvent {
    pub execution_id: String,
    pub parent_request_id: String,
    pub nested_request_id: String,
    pub tool_name: String,
    pub shell_command: Option<String>,
    pub mutation: bool,
    pub status: String,
    pub is_error: bool,
    pub start_order: i64,
    /// SQLite autoincrement sequence of the finish row; completion order is
    /// used because overlapping callbacks must be ordered by observed finish.
    pub completion_order: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_result: Option<Value>,
}

async fn ensure_table(pool: &Pool<Sqlite>) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS nested_tool_events (
            sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            execution_id TEXT NOT NULL,
            parent_request_id TEXT NOT NULL,
            nested_request_id TEXT NOT NULL,
            phase TEXT NOT NULL CHECK (phase IN ('start', 'finish')),
            tool_name TEXT NOT NULL,
            mutation INTEGER NOT NULL,
            shell_command TEXT,
            status TEXT NOT NULL CHECK (status IN ('in_flight', 'completed', 'failed', 'cancelled_effect_unknown')),
            is_error INTEGER NOT NULL DEFAULT 0,
            verify_result_json TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            UNIQUE (session_id, execution_id, nested_request_id, phase),
            FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
        )",
    )
    .execute(pool)
    .await
    .context("could not create nested tool event table")?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS nested_tool_events_parent_idx
         ON nested_tool_events(session_id, parent_request_id, sequence)",
    )
    .execute(pool)
    .await
    .context("could not index nested tool events")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_started(
    manager: &SessionManager,
    session_id: &str,
    parent_request_id: &str,
    execution_id: &str,
    nested_request_id: &str,
    tool_name: &str,
    mutation: bool,
    shell_command: Option<&str>,
) -> Result<()> {
    if parent_request_id.len() > 512
        || execution_id.len() > 128
        || nested_request_id.len() > 512
        || tool_name.len() > 256
        || shell_command.is_some_and(|command| command.len() > 64 * 1024)
    {
        return Err(anyhow!(
            "nested tool receipt identifiers exceed their bounds"
        ));
    }
    let pool = manager.pool_clone().await?;
    ensure_table(&pool).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM nested_tool_events WHERE session_id = ? AND phase = 'start'",
    )
    .bind(session_id)
    .fetch_one(&mut *tx)
    .await?;
    if count >= MAX_EVENTS_PER_SESSION {
        return Err(anyhow!(
            "nested tool receipt capacity reached; dispatch refused"
        ));
    }
    sqlx::query(
        "INSERT INTO nested_tool_events
         (session_id, execution_id, parent_request_id, nested_request_id, phase, tool_name, mutation, shell_command, status)
         VALUES (?, ?, ?, ?, 'start', ?, ?, ?, 'in_flight')",
    )
    .bind(session_id)
    .bind(execution_id)
    .bind(parent_request_id)
    .bind(nested_request_id)
    .bind(tool_name)
    .bind(mutation)
    .bind(shell_command)
    .execute(&mut *tx)
    .await
    .context("could not persist nested tool start receipt")?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn record_finished(
    manager: &SessionManager,
    session_id: &str,
    execution_id: &str,
    nested_request_id: &str,
    status: &str,
    result: Option<&CallToolResult>,
) -> Result<()> {
    if !matches!(status, "completed" | "failed" | "cancelled_effect_unknown") {
        return Err(anyhow!("invalid nested tool receipt status"));
    }
    let pool = manager.pool_clone().await?;
    ensure_table(&pool).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let start = sqlx::query(
        "SELECT parent_request_id, tool_name, mutation, shell_command
         FROM nested_tool_events
         WHERE session_id = ? AND execution_id = ? AND nested_request_id = ? AND phase = 'start'",
    )
    .bind(session_id)
    .bind(execution_id)
    .bind(nested_request_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| anyhow!("nested tool start receipt is missing"))?;
    let parent_request_id: String = start.try_get("parent_request_id")?;
    let tool_name: String = start.try_get("tool_name")?;
    let mutation: bool = start.try_get("mutation")?;
    let shell_command: Option<String> = start.try_get("shell_command")?;
    let is_error = result.is_some_and(|result| result.is_error == Some(true));
    let stored_bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(LENGTH(CAST(verify_result_json AS BLOB))), 0)
         FROM nested_tool_events WHERE session_id = ? AND phase = 'finish'",
    )
    .bind(session_id)
    .fetch_one(&mut *tx)
    .await?;
    let remaining_bytes = MAX_VERIFY_RESULTS_PER_SESSION_BYTES.saturating_sub(stored_bytes);
    let verify_result_json =
        if crate::agents::platform_extensions::orchestrator::is_verify_tool_name(&tool_name) {
            match result {
                Some(result) => {
                    let value = serde_json::to_value(result)?;
                    let encoded = serde_json::to_vec(&value)?;
                    (encoded.len() <= MAX_VERIFY_RESULT_BYTES
                        && encoded.len() as i64 <= remaining_bytes)
                        .then(|| String::from_utf8(encoded).ok())
                        .flatten()
                }
                None => None,
            }
        } else {
            None
        };
    sqlx::query(
        "INSERT INTO nested_tool_events
         (session_id, execution_id, parent_request_id, nested_request_id, phase, tool_name, mutation, shell_command, status, is_error, verify_result_json)
         VALUES (?, ?, ?, ?, 'finish', ?, ?, ?, ?, ?, ?)",
    )
    .bind(session_id)
    .bind(execution_id)
    .bind(parent_request_id)
    .bind(nested_request_id)
    .bind(tool_name)
    .bind(mutation)
    .bind(shell_command)
    .bind(status)
    .bind(is_error)
    .bind(verify_result_json)
    .execute(&mut *tx)
    .await
    .context("could not persist nested tool completion receipt")?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn load_events(
    pool: &Pool<Sqlite>,
    session_id: &str,
) -> Result<Vec<NestedToolEvent>> {
    ensure_table(pool).await?;
    let rows = sqlx::query(
        "SELECT s.execution_id, s.parent_request_id, s.nested_request_id, s.tool_name, s.mutation, s.shell_command,
                s.sequence AS start_order,
                COALESCE(f.status, 'in_flight') AS status,
                COALESCE(f.is_error, 0) AS is_error,
                f.sequence AS completion_order,
                f.verify_result_json
         FROM nested_tool_events s
         LEFT JOIN nested_tool_events f
           ON f.session_id = s.session_id
          AND f.execution_id = s.execution_id
          AND f.nested_request_id = s.nested_request_id
          AND f.phase = 'finish'
         WHERE s.session_id = ? AND s.phase = 'start'
         ORDER BY COALESCE(f.sequence, 9223372036854775807), s.sequence",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await
    .context("could not load nested tool receipts")?;
    rows.into_iter()
        .map(|row| {
            let verify_json: Option<String> = row.try_get("verify_result_json")?;
            Ok(NestedToolEvent {
                execution_id: row.try_get("execution_id")?,
                parent_request_id: row.try_get("parent_request_id")?,
                nested_request_id: row.try_get("nested_request_id")?,
                tool_name: row.try_get("tool_name")?,
                shell_command: row.try_get("shell_command")?,
                mutation: row.try_get("mutation")?,
                status: row.try_get("status")?,
                is_error: row.try_get("is_error")?,
                start_order: row.try_get("start_order")?,
                completion_order: row.try_get("completion_order")?,
                verify_result: verify_json.and_then(|json| serde_json::from_str(&json).ok()),
            })
        })
        .collect()
}

/// History auditing reads host receipts directly: compaction must not hide
/// commands that already ran, and their time is dispatch time, not the later
/// outer Code Mode response time. An interrupted call remains conservative.
pub(crate) async fn load_shell_commands(
    pool: &Pool<Sqlite>,
    session_id: &str,
) -> Result<Vec<permagent_eval::acceptance::TimedCommand>> {
    ensure_table(pool).await?;
    let rows: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT shell_command, CAST(strftime('%s', created_at) AS INTEGER)
         FROM nested_tool_events
         WHERE session_id = ? AND phase = 'start' AND shell_command IS NOT NULL
         ORDER BY sequence",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(command, at)| permagent_eval::acceptance::TimedCommand { at, command })
        .collect())
}

pub(crate) async fn load_events_for_session(
    manager: &SessionManager,
    session_id: &str,
) -> Result<Vec<NestedToolEvent>> {
    let pool = manager.pool_clone().await?;
    load_events(&pool, session_id).await
}

fn execution_id_from_response(content: &MessageContent) -> Option<&str> {
    let MessageContent::ToolResponse(response) = content else {
        return None;
    };
    let result = response.tool_result.as_ref().ok()?;
    let marker = result.structured_content.as_ref()?;
    (marker.get("kind").and_then(Value::as_str) == Some("permagent.code_mode_execution.v1"))
        .then(|| marker.get("execution_id").and_then(Value::as_str))
        .flatten()
}

fn recognized_code_mode_request(content: &MessageContent) -> Option<&str> {
    let MessageContent::ToolRequest(request) = content else {
        return None;
    };
    let name = request.tool_call.as_ref().ok()?.name.as_ref();
    matches!(
        name,
        "execute_typescript" | "code_execution__execute_typescript"
    )
    .then_some(request.id.as_str())
}

fn unique_execution_scopes(
    contents: &[MessageContent],
) -> std::collections::HashSet<(String, String)> {
    use std::collections::{HashMap, HashSet};
    let mut request_counts: HashMap<&str, usize> = HashMap::new();
    let mut execution_counts: HashMap<&str, usize> = HashMap::new();
    let mut responses = Vec::new();
    for content in contents {
        if let Some(parent_id) = recognized_code_mode_request(content) {
            *request_counts.entry(parent_id).or_default() += 1;
        }
        if let MessageContent::ToolResponse(response) = content {
            if let Some(execution_id) = execution_id_from_response(content) {
                *execution_counts.entry(execution_id).or_default() += 1;
                responses.push((response.id.as_str(), execution_id));
            }
        }
    }
    responses
        .into_iter()
        .filter(|&(parent, execution)| {
            request_counts.get(parent) == Some(&1) && execution_counts.get(execution) == Some(&1)
        })
        .map(|(parent, execution)| (parent.to_owned(), execution.to_owned()))
        .collect::<HashSet<_>>()
}

fn ambiguous_batch_markers(messages: &[Vec<MessageContent>]) -> std::collections::HashSet<String> {
    use std::collections::HashSet;
    let mut markers = HashSet::<String>::new();
    for message in messages {
        let requests: Vec<_> = message
            .iter()
            .filter_map(|content| match content {
                MessageContent::ToolRequest(request) => request
                    .tool_call
                    .as_ref()
                    .ok()
                    .map(|call| (request.id.clone(), call.name.to_string())),
                _ => None,
            })
            .collect();
        let has_verify = requests.iter().any(|(_, name)| {
            crate::agents::platform_extensions::orchestrator::is_verify_tool_name(name)
        });
        let has_code_mode = requests.iter().any(|(_, name)| {
            matches!(
                name.as_str(),
                "execute_typescript" | "code_execution__execute_typescript"
            )
        });
        let has_mutator = requests.iter().any(|(_, name)| {
            crate::after_turn::is_mutating_tool_name(name)
                || matches!(
                    name.rsplit("__").next().unwrap_or(name),
                    "shell" | "bash" | "execute_command" | "run_command" | "terminal"
                )
        });
        if has_mutator && (has_verify || has_code_mode) || (has_verify && has_code_mode) {
            markers.extend(requests.into_iter().map(|(id, _)| id));
        }
    }
    markers
}

fn append_after_ambiguous_batches(
    expanded_rows: &mut [Vec<MessageContent>],
    original_rows: &[Vec<MessageContent>],
) {
    use std::collections::HashSet;
    let marked_ids = ambiguous_batch_markers(original_rows);
    if marked_ids.is_empty() {
        return;
    }
    let mut last_response_row = None;
    let mut seen = HashSet::<String>::new();
    for (row_index, row) in original_rows.iter().enumerate() {
        for content in row {
            if let MessageContent::ToolResponse(response) = content {
                if marked_ids.contains(&response.id) {
                    seen.insert(response.id.clone());
                    last_response_row = Some(row_index);
                }
            }
        }
    }
    let target = if seen.len() == marked_ids.len() {
        last_response_row.unwrap_or_else(|| expanded_rows.len().saturating_sub(1))
    } else {
        expanded_rows.len().saturating_sub(1)
    };
    if let Some(row) = expanded_rows.get_mut(target) {
        row.push(uncertain_marker_content());
    }
}

fn expand_contents_scoped(
    contents: &[MessageContent],
    events: &[NestedToolEvent],
    valid_scopes: &std::collections::HashSet<(String, String)>,
    append_global_uncertainty: bool,
) -> Vec<MessageContent> {
    use std::collections::{HashMap, HashSet};
    let mut by_execution: HashMap<&str, Vec<&NestedToolEvent>> = HashMap::new();
    for event in events {
        by_execution
            .entry(&event.execution_id)
            .or_default()
            .push(event);
    }
    for children in by_execution.values_mut() {
        children.sort_by_key(|event| event.completion_order.unwrap_or(i64::MAX));
    }
    let invalidated_verifiers = invalidated_verifier_ids(events);
    let mut expanded = Vec::with_capacity(contents.len() + events.len() * 2);
    let mut anchored: HashSet<(String, String)> = HashSet::new();
    for content in contents {
        expanded.push(content.clone());
        let Some(execution_id) = execution_id_from_response(content) else {
            continue;
        };
        let MessageContent::ToolResponse(outer_response) = content else {
            continue;
        };
        let scope = (outer_response.id.clone(), execution_id.to_owned());
        if !valid_scopes.contains(&scope) {
            continue;
        }
        let Some(children) = by_execution.get(execution_id) else {
            continue;
        };
        let children: Vec<_> = children
            .iter()
            .copied()
            .filter(|event| event.parent_request_id == outer_response.id)
            .collect();
        if children.is_empty() {
            continue;
        }
        anchored.insert(scope);
        for event in children {
            if event.status == "in_flight" {
                if event.mutation {
                    expanded.push(uncertain_marker_content());
                }
                continue;
            }
            let synthetic_id = format!(
                "permagent:nested:{}:{}",
                event.execution_id, event.nested_request_id
            );
            let mut request = CallToolRequestParams::new(event.tool_name.clone());
            if let Some(command) = &event.shell_command {
                request = request.with_arguments(
                    json!({"command": command})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                );
            }
            let mut child_request = MessageContent::tool_request(synthetic_id.clone(), Ok(request));
            if event.mutation {
                if let MessageContent::ToolRequest(request) = &mut child_request {
                    request.tool_meta = Some(json!({"permagent_nested_mutation_receipt": true}));
                }
            }
            expanded.push(child_request);
            let result = if crate::agents::platform_extensions::orchestrator::is_verify_tool_name(
                &event.tool_name,
            ) {
                (!invalidated_verifiers
                    .contains(&(event.execution_id.clone(), event.nested_request_id.clone())))
                .then_some(event)
                .and_then(|event| {
                    event.verify_result.as_ref().and_then(|value| {
                        serde_json::from_value::<CallToolResult>(value.clone()).ok()
                    })
                })
                .map(Ok)
                .unwrap_or_else(|| {
                    Err(ErrorData::new(
                        ErrorCode::INTERNAL_ERROR,
                        "nested verifier returned no bounded authoritative result".to_owned(),
                        None,
                    ))
                })
            } else if event.status == "completed" && !event.is_error {
                Ok(CallToolResult::success(Vec::new()))
            } else {
                Err(ErrorData::new(
                    ErrorCode::INTERNAL_ERROR,
                    "nested tool outcome failed or is unknown".to_owned(),
                    None,
                ))
            };
            expanded.push(MessageContent::tool_response(synthetic_id, result));
            if event.mutation && (event.status != "completed" || event.is_error) {
                expanded.push(uncertain_marker_content());
            }
        }
    }
    let orphaned_mutation = append_global_uncertainty
        && events.iter().any(|event| {
            event.mutation
                && !anchored
                    .contains(&(event.parent_request_id.clone(), event.execution_id.clone()))
        })
        && has_unreconciled_orphaned_mutation(events, valid_scopes);
    let unsettled_mutation = events.iter().any(|event| {
        event.mutation
            && matches!(
                event.status.as_str(),
                "in_flight" | "cancelled_effect_unknown"
            )
    });
    if append_global_uncertainty && (orphaned_mutation || unsettled_mutation) {
        expanded.push(uncertain_marker_content());
    }
    expanded
}

#[allow(dead_code)]
pub(crate) fn expand_flat_contents(
    contents: &[MessageContent],
    events: &[NestedToolEvent],
) -> Vec<MessageContent> {
    let scopes = unique_execution_scopes(contents);
    expand_contents_scoped(contents, events, &scopes, true)
}

pub(crate) fn is_host_nested_mutation(request: &ToolRequest) -> bool {
    request
        .tool_meta
        .as_ref()
        .and_then(|metadata| metadata.get("permagent_nested_mutation_receipt"))
        .and_then(Value::as_bool)
        == Some(true)
}

pub(crate) fn expand_messages(messages: &[Message], events: &[NestedToolEvent]) -> Vec<Message> {
    // Validate all request/response pairs across the complete transcript, then
    // expand each original message separately. This preserves user/assistant
    // roles, IDs, timestamps, metadata, and turn boundaries.
    let all_contents: Vec<_> = messages
        .iter()
        .flat_map(|message| message.content.iter().cloned())
        .collect();
    let valid_scopes = unique_execution_scopes(&all_contents);
    let invalid_scope_mutation = has_unreconciled_orphaned_mutation(events, &valid_scopes);
    let unsettled_mutation = events.iter().any(|event| {
        event.mutation
            && matches!(
                event.status.as_str(),
                "in_flight" | "cancelled_effect_unknown"
            )
    });
    let original_rows: Vec<_> = messages
        .iter()
        .map(|message| message.content.clone())
        .collect();
    let mut expanded_rows: Vec<_> = original_rows
        .iter()
        .map(|contents| expand_contents_scoped(contents, events, &valid_scopes, false))
        .collect();
    append_after_ambiguous_batches(&mut expanded_rows, &original_rows);
    let mut output = Vec::with_capacity(messages.len());
    for (message, expanded) in messages.iter().zip(expanded_rows) {
        let mut copy = message.clone();
        copy.content = expanded;
        output.push(copy);
    }
    if invalid_scope_mutation || unsettled_mutation {
        if let Some(message) = output.last_mut() {
            message.content.push(uncertain_marker_content());
        } else {
            output.push(Message::assistant().with_content(uncertain_marker_content()));
        }
    }
    output
}

#[allow(dead_code)]
pub(crate) fn expand_content_value(value: &Value, events: &[NestedToolEvent]) -> Value {
    let Ok(contents) = serde_json::from_value::<Vec<MessageContent>>(value.clone()) else {
        return value.clone();
    };
    serde_json::to_value(expand_flat_contents(&contents, events)).unwrap_or_else(|_| value.clone())
}

/// Expand persisted content rows as one transcript so a Code Mode response
/// can be matched to its request even when the database stored them in
/// separate messages. Row order and caller-owned role/timestamp fields remain
/// the caller's responsibility and are not rewritten here.
pub(crate) fn expand_content_rows(
    rows: &[(String, Value)],
    events: &[NestedToolEvent],
) -> Vec<Value> {
    let parsed: Vec<Option<Vec<MessageContent>>> = rows
        .iter()
        .map(|(_, value)| serde_json::from_value::<Vec<MessageContent>>(value.clone()).ok())
        .collect();
    let all_contents: Vec<_> = parsed
        .iter()
        .filter_map(Option::as_ref)
        .flat_map(|contents| contents.iter().cloned())
        .collect();
    let valid_scopes = unique_execution_scopes(&all_contents);
    let original_rows: Vec<Vec<MessageContent>> = parsed
        .iter()
        .map(|row| row.clone().unwrap_or_default())
        .collect();
    let mut expanded_rows: Vec<Vec<MessageContent>> = original_rows
        .iter()
        .map(|contents| expand_contents_scoped(contents, events, &valid_scopes, false))
        .collect();
    append_after_ambiguous_batches(&mut expanded_rows, &original_rows);
    let mut output: Vec<Value> = expanded_rows
        .into_iter()
        .zip(parsed.iter())
        .map(|(contents, original)| {
            if original.is_some() {
                serde_json::to_value(contents).unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        })
        .collect();
    let invalid_mutation = has_unreconciled_orphaned_mutation(events, &valid_scopes);
    let unsettled_mutation = events.iter().any(|event| {
        event.mutation
            && matches!(
                event.status.as_str(),
                "in_flight" | "cancelled_effect_unknown"
            )
    });
    if (invalid_mutation || unsettled_mutation) && !output.is_empty() {
        if let Some(last) = output.iter_mut().rev().find(|value| value.is_array()) {
            if let Ok(mut content) = serde_json::from_value::<Vec<MessageContent>>(last.clone()) {
                content.push(uncertain_marker_content());
                *last = serde_json::to_value(content).unwrap_or_else(|_| last.clone());
            }
        }
    }
    output
}

/// A completed mutation whose outer transcript was compacted away normally
/// forces uncertainty. Only a successful completed mutation can be reconciled,
/// and only by a later, uniquely scoped nested verifier receipt that passed.
/// SQLite's event sequence establishes ordering; `invalidated_verifier_ids`
/// rejects overlapping or subsequent mutations. Direct/model transcript
/// verifiers have no durable host event order and cannot reconcile an orphan.
/// In-flight, cancelled, failed, or error-bearing effects remain uncertain.
fn has_unreconciled_orphaned_mutation(
    events: &[NestedToolEvent],
    valid_scopes: &std::collections::HashSet<(String, String)>,
) -> bool {
    let invalidated = invalidated_verifier_ids(events);
    events
        .iter()
        .filter(|mutation| {
            mutation.mutation
                && !valid_scopes.contains(&(
                    mutation.parent_request_id.clone(),
                    mutation.execution_id.clone(),
                ))
        })
        .any(|mutation| {
            if mutation.status != "completed" || mutation.is_error {
                return true;
            }
            let Some(mutation_finished) = mutation.completion_order else {
                return true;
            };
            !events.iter().any(|verifier| {
                crate::agents::platform_extensions::orchestrator::is_verify_tool_name(
                    &verifier.tool_name,
                ) && verifier.status == "completed"
                    && !verifier.is_error
                    && valid_scopes.contains(&(
                        verifier.parent_request_id.clone(),
                        verifier.execution_id.clone(),
                    ))
                    && verifier
                        .completion_order
                        .is_some_and(|finished| finished > mutation_finished)
                    && !invalidated.contains(&(
                        verifier.execution_id.clone(),
                        verifier.nested_request_id.clone(),
                    ))
                    && verifier
                        .verify_result
                        .as_ref()
                        .and_then(|value| {
                            serde_json::from_value::<CallToolResult>(value.clone()).ok()
                        })
                        .is_some_and(|result| {
                            crate::agents::platform_extensions::developer::verify::is_genuine_pass(
                                &result,
                            )
                        })
            })
        })
}

fn invalidated_verifier_ids(
    events: &[NestedToolEvent],
) -> std::collections::HashSet<(String, String)> {
    let mut invalidated_verifiers = std::collections::HashSet::new();
    for verifier in events.iter().filter(|event| {
        crate::agents::platform_extensions::orchestrator::is_verify_tool_name(&event.tool_name)
            && event.completion_order.is_some()
    }) {
        let verifier_finish = verifier.completion_order.unwrap();
        if events.iter().any(|mutation| {
            mutation.mutation
                && (mutation.start_order > verifier_finish
                    || (mutation.start_order < verifier_finish
                        && mutation
                            .completion_order
                            .is_none_or(|finish| finish > verifier.start_order)))
        }) {
            invalidated_verifiers.insert((
                verifier.execution_id.clone(),
                verifier.nested_request_id.clone(),
            ));
        }
    }
    invalidated_verifiers
}

pub(crate) fn contains_uncertain_marker(contents: &[MessageContent]) -> bool {
    contents.iter().any(|content| match content {
        MessageContent::SystemNotification(notification) => {
            notification.msg == UNCERTAIN_MUTATION_MARKER
                && notification
                    .data
                    .as_ref()
                    .and_then(|v| v.get("source"))
                    .and_then(Value::as_str)
                    == Some("host_nested_tool_receipt")
        }
        _ => false,
    })
}

pub(crate) fn uncertain_marker_content() -> MessageContent {
    MessageContent::SystemNotification(crate::conversation::message::SystemNotificationContent {
        notification_type: crate::conversation::message::SystemNotificationType::InlineMessage,
        msg: UNCERTAIN_MUTATION_MARKER.to_owned(),
        data: Some(json!({"source":"host_nested_tool_receipt"})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GooseMode;
    use crate::session::session_manager::SessionType;
    use crate::session::SessionManager;
    use std::path::PathBuf;

    #[test]
    fn completed_nested_write_is_anchored_after_verification_and_unsettled_write_fails_closed() {
        let outer = MessageContent::tool_request(
            "outer-request",
            Ok(CallToolRequestParams::new("execute_typescript")),
        );
        let mut outer_result = CallToolResult::success(Vec::new());
        outer_result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1", "execution_id": "exec-1"
        }));
        let outer_response = MessageContent::tool_response("outer-request", Ok(outer_result));
        let verify = NestedToolEvent {
            execution_id: "exec-1".into(),
            parent_request_id: "outer-request".into(),
            nested_request_id: "nested-verify".into(),
            tool_name: "developer__verify".into(),
            shell_command: None,
            mutation: false,
            status: "completed".into(),
            is_error: false,
            start_order: 1,
            completion_order: Some(1),
            verify_result: None,
        };
        let write = NestedToolEvent {
            execution_id: "exec-1".into(),
            parent_request_id: "outer-request".into(),
            nested_request_id: "nested-write".into(),
            tool_name: "developer__write".into(),
            shell_command: None,
            mutation: true,
            status: "completed".into(),
            is_error: false,
            start_order: 2,
            completion_order: Some(2),
            verify_result: None,
        };
        let expanded = expand_flat_contents(
            &[outer.clone(), outer_response.clone()],
            &[verify.clone(), write.clone()],
        );
        let names: Vec<_> = expanded
            .iter()
            .filter_map(|content| match content {
                MessageContent::ToolRequest(request) => request
                    .tool_call
                    .as_ref()
                    .ok()
                    .map(|call| call.name.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            [
                "execute_typescript",
                "developer__verify",
                "developer__write"
            ]
        );

        let unsettled = NestedToolEvent {
            nested_request_id: "nested-write-pending".into(),
            tool_name: "developer__write".into(),
            mutation: true,
            status: "in_flight".into(),
            start_order: 2,
            completion_order: None,
            ..write
        };
        let uncertain = expand_flat_contents(&[outer, outer_response], &[unsettled]);
        assert!(contains_uncertain_marker(&uncertain));
    }

    #[test]
    fn overlapping_nested_write_and_verify_do_not_credit_the_verify() {
        let mut result = CallToolResult::success(Vec::new());
        result.structured_content = Some(json!({
            "kind": crate::agents::platform_extensions::developer::verify::VERIFICATION_OBSERVATION_KIND,
            "command": "test",
            "verdict": "pass",
            "evidence": "one test passed"
        }));
        assert!(crate::agents::platform_extensions::developer::verify::is_genuine_pass(&result));
        let events = vec![
            NestedToolEvent {
                execution_id: "exec-1".into(),
                parent_request_id: "outer".into(),
                nested_request_id: "verify".into(),
                tool_name: "developer__verify".into(),
                shell_command: None,
                mutation: false,
                status: "completed".into(),
                is_error: false,
                start_order: 1,
                completion_order: Some(4),
                verify_result: Some(serde_json::to_value(result).unwrap()),
            },
            NestedToolEvent {
                execution_id: "exec-1".into(),
                parent_request_id: "outer".into(),
                nested_request_id: "write".into(),
                tool_name: "developer__write".into(),
                shell_command: None,
                mutation: true,
                status: "completed".into(),
                is_error: false,
                start_order: 2,
                completion_order: Some(3),
                verify_result: None,
            },
        ];
        let mut outer_result = CallToolResult::success(Vec::new());
        outer_result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1", "execution_id": "exec-1"
        }));
        let expanded = expand_flat_contents(
            &[
                MessageContent::tool_request(
                    "outer",
                    Ok(CallToolRequestParams::new("execute_typescript")),
                ),
                MessageContent::tool_response("outer", Ok(outer_result)),
            ],
            &events,
        );
        let verify_response = expanded.iter().find_map(|content| match content {
            MessageContent::ToolResponse(response) if response.id == "verify" => {
                response.tool_result.as_ref().ok()
            }
            _ => None,
        });
        assert!(
            verify_response.is_none_or(|result| {
                !crate::agents::platform_extensions::developer::verify::is_genuine_pass(result)
            }),
            "an overlapping verifier cannot establish a pass after the write"
        );
    }

    #[test]
    fn nested_verify_before_later_cross_execution_mutation_is_not_credited() {
        let events = vec![
            NestedToolEvent {
                execution_id: "exec-a".into(),
                parent_request_id: "outer-a".into(),
                nested_request_id: "verify-a".into(),
                tool_name: "developer__verify".into(),
                shell_command: None,
                mutation: false,
                status: "completed".into(),
                is_error: false,
                start_order: 1,
                completion_order: Some(2),
                verify_result: None,
            },
            NestedToolEvent {
                execution_id: "exec-b".into(),
                parent_request_id: "outer-b".into(),
                nested_request_id: "write-b".into(),
                tool_name: "developer__write".into(),
                shell_command: None,
                mutation: true,
                status: "completed".into(),
                is_error: false,
                start_order: 3,
                completion_order: Some(4),
                verify_result: None,
            },
        ];
        assert!(invalidated_verifier_ids(&events)
            .contains(&("exec-a".to_owned(), "verify-a".to_owned())));
    }

    #[test]
    fn reused_parent_request_id_never_replays_old_nested_verifier_receipt() {
        let mut result = CallToolResult::success(Vec::new());
        result.structured_content = Some(json!({
            "kind": crate::agents::platform_extensions::developer::verify::VERIFICATION_OBSERVATION_KIND,
            "command": "test",
            "verdict": "pass",
            "evidence": "one test passed"
        }));
        assert!(crate::agents::platform_extensions::developer::verify::is_genuine_pass(&result));
        let outer = |text: &str| {
            let mut message = Message::assistant();
            message.content.push(MessageContent::tool_request(
                "reused-parent",
                Ok(CallToolRequestParams::new("execute_typescript")),
            ));
            let mut result = CallToolResult::success(Vec::new());
            result.structured_content = Some(json!({
                "kind": "permagent.code_mode_execution.v1",
                "execution_id": "new-exec"
            }));
            message
                .content
                .push(MessageContent::tool_response("reused-parent", Ok(result)));
            message.content.push(MessageContent::text(text));
            message
        };
        let verify = NestedToolEvent {
            execution_id: "old-exec".into(),
            parent_request_id: "reused-parent".into(),
            nested_request_id: "old-nested-verify".into(),
            tool_name: "developer__verify".into(),
            shell_command: None,
            mutation: false,
            status: "completed".into(),
            is_error: false,
            start_order: 1,
            completion_order: Some(2),
            verify_result: Some(serde_json::to_value(result).unwrap()),
        };

        let expanded = expand_messages(&[outer("first call"), outer("later call")], &[verify]);
        assert!(
            !expanded
                .iter()
                .flat_map(|message| &message.content)
                .any(|content| {
                    matches!(content, MessageContent::ToolResponse(response)
                    if response.id == "old-nested-verify"
                    && response.tool_result.as_ref().is_ok_and(
                        crate::agents::platform_extensions::developer::verify::is_genuine_pass
                    ))
                }),
            "a repeated request ID is ambiguous and cannot replay durable verification evidence"
        );
    }

    fn orphaned_completed_mutation() -> NestedToolEvent {
        NestedToolEvent {
            execution_id: "compacted-exec".into(),
            parent_request_id: "compacted-parent".into(),
            nested_request_id: "nested-write".into(),
            tool_name: "developer__write".into(),
            shell_command: None,
            mutation: true,
            status: "completed".into(),
            is_error: false,
            start_order: 1,
            completion_order: Some(2),
            verify_result: None,
        }
    }

    fn nested_verifier(start: i64, finish: Option<i64>, verdict: &str) -> NestedToolEvent {
        let mut result = CallToolResult::success(Vec::new());
        result.structured_content = Some(json!({
            "kind": crate::agents::platform_extensions::developer::verify::VERIFICATION_OBSERVATION_KIND,
            "command": "test",
            "verdict": verdict,
            "evidence": if verdict == "pass" { "one test passed" } else { "checks failed" }
        }));
        NestedToolEvent {
            execution_id: "current-exec".into(),
            parent_request_id: "current-parent".into(),
            nested_request_id: "current-verify".into(),
            tool_name: "developer__verify".into(),
            shell_command: None,
            mutation: false,
            status: "completed".into(),
            is_error: false,
            start_order: start,
            completion_order: finish,
            verify_result: Some(serde_json::to_value(result).unwrap()),
        }
    }

    fn current_code_mode_transcript() -> Vec<Message> {
        let mut message = Message::assistant().with_tool_request(
            "current-parent",
            Ok(CallToolRequestParams::new("execute_typescript")),
        );
        let mut outer_result = CallToolResult::success(Vec::new());
        outer_result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1",
            "execution_id": "current-exec"
        }));
        message.content.push(MessageContent::tool_response(
            "current-parent",
            Ok(outer_result),
        ));
        vec![message]
    }

    fn row_has_uncertainty(rows: &[Value]) -> bool {
        rows.iter()
            .filter_map(|value| serde_json::from_value::<Vec<MessageContent>>(value.clone()).ok())
            .flatten()
            .any(|content| contains_uncertain_marker(std::slice::from_ref(&content)))
    }

    fn assert_unreconciled_everywhere(messages: &[Message], events: &[NestedToolEvent]) {
        let expanded_messages = expand_messages(messages, events);
        assert!(expanded_messages
            .iter()
            .any(|message| contains_uncertain_marker(&message.content)));

        let all_contents: Vec<_> = messages
            .iter()
            .flat_map(|message| message.content.iter().cloned())
            .collect();
        assert!(contains_uncertain_marker(&expand_flat_contents(
            &all_contents,
            events
        )));

        let rows: Vec<_> = messages
            .iter()
            .map(|message| {
                (
                    "assistant".to_owned(),
                    serde_json::to_value(&message.content).unwrap(),
                )
            })
            .collect();
        assert!(row_has_uncertainty(&expand_content_rows(&rows, events)));
    }

    #[test]
    fn later_nested_verify_reconciles_completed_orphan_across_all_expansion_paths() {
        let messages = current_code_mode_transcript();
        let mutation = orphaned_completed_mutation();
        let verifier = nested_verifier(3, Some(4), "pass");
        let events = [mutation.clone(), verifier.clone()];

        let expanded_messages = expand_messages(&messages, &events);
        assert!(!expanded_messages
            .iter()
            .any(|message| contains_uncertain_marker(&message.content)));
        let positions = crate::after_turn::scan_verify_positions(&expanded_messages);
        assert!(
            positions.last_verify.is_some(),
            "the persisted verifier must survive expansion"
        );
        assert!(!positions.vacuous_pass);
        assert!(!positions.unverified_edits());

        let expanded_flat = expand_flat_contents(&messages[0].content, &events);
        assert!(!contains_uncertain_marker(&expanded_flat));
        let mut flat_message = Message::assistant();
        flat_message.content = expanded_flat;
        let positions = crate::after_turn::scan_verify_positions(&[flat_message]);
        assert!(
            positions.last_verify.is_some(),
            "the persisted verifier must survive expansion"
        );
        assert!(!positions.vacuous_pass);
        assert!(!positions.unverified_edits());

        let rows = [(
            "assistant".to_owned(),
            serde_json::to_value(&messages[0].content).unwrap(),
        )];
        let expanded_rows = expand_content_rows(&rows, &events);
        assert!(!row_has_uncertainty(&expanded_rows));
        let parsed: Vec<MessageContent> = serde_json::from_value(expanded_rows[0].clone()).unwrap();
        let mut row_message = Message::assistant();
        row_message.content = parsed;
        let positions = crate::after_turn::scan_verify_positions(&[row_message]);
        assert!(
            positions.last_verify.is_some(),
            "the persisted verifier must survive expansion"
        );
        assert!(!positions.vacuous_pass);
        assert!(!positions.unverified_edits());
    }

    #[test]
    fn orphan_reconciliation_rejects_bad_mutations_and_bad_or_ambiguous_verifiers() {
        let messages = current_code_mode_transcript();
        let mut mutation = orphaned_completed_mutation();
        let mut verifier = nested_verifier(3, Some(4), "pass");
        let valid_scopes = unique_execution_scopes(
            &messages
                .iter()
                .flat_map(|message| message.content.iter().cloned())
                .collect::<Vec<_>>(),
        );
        let orphan = mutation.clone();
        assert!(has_unreconciled_orphaned_mutation(
            std::slice::from_ref(&orphan),
            &valid_scopes
        ));
        assert!(!has_unreconciled_orphaned_mutation(
            &[orphan.clone(), verifier.clone()],
            &valid_scopes,
        ));
        assert_unreconciled_everywhere(&messages, std::slice::from_ref(&orphan));

        verifier.verify_result = None;
        assert!(has_unreconciled_orphaned_mutation(
            &[orphan.clone(), verifier.clone()],
            &valid_scopes
        ));
        assert_unreconciled_everywhere(&messages, &[orphan.clone(), verifier.clone()]);
        verifier = nested_verifier(3, Some(4), "fail");
        assert!(has_unreconciled_orphaned_mutation(
            &[orphan.clone(), verifier.clone()],
            &valid_scopes
        ));
        assert_unreconciled_everywhere(&messages, &[orphan.clone(), verifier.clone()]);
        verifier = nested_verifier(3, None, "pass");
        assert!(has_unreconciled_orphaned_mutation(
            &[orphan.clone(), verifier.clone()],
            &valid_scopes
        ));
        assert_unreconciled_everywhere(&messages, &[orphan.clone(), verifier.clone()]);
        verifier = nested_verifier(3, Some(4), "pass");

        for (status, is_error, finish) in [
            ("failed", false, Some(2)),
            ("completed", true, Some(2)),
            ("in_flight", false, None),
            ("cancelled_effect_unknown", false, Some(2)),
            ("completed", false, None),
        ] {
            mutation.status = status.to_owned();
            mutation.is_error = is_error;
            mutation.completion_order = finish;
            assert!(
                has_unreconciled_orphaned_mutation(
                    &[mutation.clone(), verifier.clone()],
                    &valid_scopes,
                ),
                "mutation outcome {status}/{is_error}/{finish:?} must remain uncertain"
            );
            assert_unreconciled_everywhere(&messages, &[mutation.clone(), verifier.clone()]);
        }

        mutation = orphaned_completed_mutation();
        let duplicate_transcript = [messages[0].clone(), messages[0].clone()];
        let duplicate_contents = duplicate_transcript
            .iter()
            .flat_map(|message| message.content.iter().cloned())
            .collect::<Vec<_>>();
        let ambiguous_scopes = unique_execution_scopes(&duplicate_contents);
        assert!(ambiguous_scopes.is_empty());
        assert!(has_unreconciled_orphaned_mutation(
            &[mutation.clone(), verifier.clone()],
            &ambiguous_scopes,
        ));
        assert_unreconciled_everywhere(
            &duplicate_transcript,
            &[mutation.clone(), verifier.clone()],
        );

        // The same timeline rule rejects a later or overlapping mutation.
        let mut later = mutation.clone();
        later.start_order = 5;
        later.completion_order = Some(6);
        assert!(has_unreconciled_orphaned_mutation(
            &[later.clone(), verifier.clone()],
            &valid_scopes,
        ));
        assert_unreconciled_everywhere(&messages, &[later, verifier.clone()]);
        let mut overlap = mutation;
        overlap.start_order = 3;
        overlap.completion_order = Some(5);
        assert!(has_unreconciled_orphaned_mutation(
            &[overlap.clone(), verifier.clone()],
            &valid_scopes,
        ));
        assert_unreconciled_everywhere(&messages, &[overlap, verifier]);
    }

    #[test]
    fn unsettled_nested_mutation_invalidates_later_direct_verification() {
        for status in ["in_flight", "cancelled_effect_unknown"] {
            let mut result = CallToolResult::success(Vec::new());
            result.structured_content = Some(json!({
                "kind": crate::agents::platform_extensions::developer::verify::VERIFICATION_OBSERVATION_KIND,
                "command": "test",
                "verdict": "pass",
                "evidence": "one test passed"
            }));
            let mut outer = Message::assistant();
            outer.content.push(MessageContent::tool_request(
                "outer-call",
                Ok(CallToolRequestParams::new("execute_typescript")),
            ));
            let mut direct_verify = Message::assistant();
            let mut outer_result = CallToolResult::success(Vec::new());
            outer_result.structured_content = Some(json!({
                "kind": "permagent.code_mode_execution.v1",
                "execution_id": "old-exec"
            }));
            outer.content.push(MessageContent::tool_response(
                "outer-call",
                Ok(outer_result),
            ));
            direct_verify.content.push(MessageContent::tool_request(
                "direct-verify",
                Ok(CallToolRequestParams::new("developer__verify")),
            ));
            direct_verify
                .content
                .push(MessageContent::tool_response("direct-verify", Ok(result)));
            let mutation = NestedToolEvent {
                execution_id: "old-exec".into(),
                parent_request_id: "outer-call".into(),
                nested_request_id: "pending-write".into(),
                tool_name: "developer__write".into(),
                shell_command: None,
                mutation: true,
                status: status.to_owned(),
                is_error: false,
                start_order: 1,
                completion_order: (status == "cancelled_effect_unknown").then_some(2),
                verify_result: None,
            };
            let expanded = expand_messages(&[outer, direct_verify], &[mutation]);
            assert!(
                crate::after_turn::scan_verify_positions(&expanded).unverified_edits(),
                "a later-looking direct pass cannot settle nested mutation status {status}"
            );
        }
    }

    #[test]
    fn nested_shell_command_is_preserved_for_acceptance_history_filters() {
        let command = "grep -R 'answer_key' src/tests";
        let mut outer_result = CallToolResult::success(Vec::new());
        outer_result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1", "execution_id": "shell-exec"
        }));
        let shell = NestedToolEvent {
            execution_id: "shell-exec".into(),
            parent_request_id: "outer".into(),
            nested_request_id: "nested-shell".into(),
            tool_name: "developer__shell".into(),
            shell_command: Some(command.into()),
            mutation: false,
            status: "completed".into(),
            is_error: false,
            start_order: 1,
            completion_order: Some(2),
            verify_result: None,
        };
        let expanded = expand_flat_contents(
            &[
                MessageContent::tool_request(
                    "outer",
                    Ok(CallToolRequestParams::new("execute_typescript")),
                ),
                MessageContent::tool_response("outer", Ok(outer_result)),
            ],
            &[shell],
        );
        let row = serde_json::to_value(expanded).unwrap();
        let commands =
            crate::agents::platform_extensions::acceptance_landing::shell_commands_from_rows(&[(
                "tool".into(),
                row,
            )]);
        assert_eq!(commands, Some(vec![command.to_string()]));
    }

    #[test]
    fn split_outer_request_response_expands_inside_original_message_with_scoped_ids() {
        let request = Message::assistant().with_tool_request(
            "outer-id",
            Ok(CallToolRequestParams::new("execute_typescript")),
        );
        let mut result = CallToolResult::success(Vec::new());
        result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1", "execution_id": "exec-split"
        }));
        let response = Message::new(
            rmcp::model::Role::User,
            42,
            vec![MessageContent::tool_response("outer-id", Ok(result))],
        );
        let event = NestedToolEvent {
            execution_id: "exec-split".into(),
            parent_request_id: "outer-id".into(),
            nested_request_id: "same-child-id".into(),
            tool_name: "developer__verify".into(),
            shell_command: None,
            mutation: false,
            status: "completed".into(),
            is_error: false,
            start_order: 1,
            completion_order: Some(2),
            verify_result: None,
        };
        let expanded = expand_messages(&[request, response], &[event]);
        assert_eq!(expanded.len(), 2);
        assert_eq!(expanded[1].role, rmcp::model::Role::User);
        assert_eq!(expanded[1].created, 42);
        assert!(expanded[1].content.iter().any(|content| matches!(content,
            MessageContent::ToolRequest(request) if request.id == "permagent:nested:exec-split:same-child-id")));
        assert!(expanded[1].content.iter().any(|content| matches!(content,
            MessageContent::ToolResponse(response) if response.id == "permagent:nested:exec-split:same-child-id")));
    }

    #[test]
    fn persisted_rows_match_outer_scope_across_message_boundaries() {
        let request = vec![MessageContent::tool_request(
            "outer-rows",
            Ok(CallToolRequestParams::new("execute_typescript")),
        )];
        let mut result = CallToolResult::success(Vec::new());
        result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1", "execution_id": "exec-rows"
        }));
        let response = vec![MessageContent::tool_response("outer-rows", Ok(result))];
        let command = "grep -R answer_key src/tests";
        let event = NestedToolEvent {
            execution_id: "exec-rows".into(),
            parent_request_id: "outer-rows".into(),
            nested_request_id: "child-shell".into(),
            tool_name: "developer__shell".into(),
            shell_command: Some(command.into()),
            mutation: false,
            status: "completed".into(),
            is_error: false,
            start_order: 1,
            completion_order: Some(2),
            verify_result: None,
        };
        let rows = vec![
            (
                "assistant".to_owned(),
                serde_json::to_value(request).unwrap(),
            ),
            ("tool".to_owned(), serde_json::to_value(response).unwrap()),
        ];
        let expanded = expand_content_rows(&rows, &[event]);
        let command_rows: Vec<_> = rows
            .iter()
            .zip(expanded)
            .map(|((role, _), content)| (role.clone(), content))
            .collect();
        let found =
            crate::agents::platform_extensions::acceptance_landing::shell_commands_from_rows(
                &command_rows,
            );
        assert_eq!(found, Some(vec![command.to_owned()]));
    }

    #[test]
    fn verifier_in_same_direct_mutation_batch_is_invalidated_after_batch() {
        let mut verify_result = CallToolResult::success(Vec::new());
        verify_result.structured_content = Some(json!({
            "kind": crate::agents::platform_extensions::developer::verify::VERIFICATION_OBSERVATION_KIND,
            "command": "test", "verdict": "pass", "evidence": "one test passed"
        }));
        let mut message = Message::assistant();
        message.content.extend([
            MessageContent::tool_request(
                "verify",
                Ok(CallToolRequestParams::new("developer__verify")),
            ),
            MessageContent::tool_response("verify", Ok(verify_result)),
            MessageContent::tool_request(
                "write",
                Ok(CallToolRequestParams::new("developer__write")),
            ),
            MessageContent::tool_response("write", Ok(CallToolResult::success(Vec::new()))),
        ]);
        let expanded = expand_messages(&[message], &[]);
        assert!(crate::after_turn::scan_verify_positions(&expanded).unverified_edits());
    }

    #[tokio::test]
    async fn receipts_survive_conversation_replacement_and_real_budget_task_creation() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = SessionManager::new(PathBuf::from(tmp.path()));
        let session = manager
            .create_session(
                tmp.path().to_path_buf(),
                "nested receipt durability test".into(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();

        // Use the production task boundary API instead of hand-writing its
        // extension marker, so this fixture exercises the real session setup.
        let task_id = manager.begin_budget_task(&session.id).await.unwrap();
        let started = manager.get_session(&session.id, false).await.unwrap();
        let task_state = started
            .extension_data
            .get_extension_state("budget_task", "v1")
            .and_then(Value::as_str);
        assert_eq!(task_state, Some(task_id.as_str()));

        let mut outer_message = Message::assistant().with_tool_request(
            "outer-request",
            Ok(CallToolRequestParams::new("execute_typescript")),
        );
        let mut outer_result = CallToolResult::success(Vec::new());
        outer_result.structured_content = Some(json!({
            "kind": "permagent.code_mode_execution.v1", "execution_id": "exec-1"
        }));
        outer_message.content.push(MessageContent::tool_response(
            "outer-request",
            Ok(outer_result),
        ));
        let conversation = crate::conversation::Conversation::new_unvalidated(vec![outer_message]);
        manager
            .replace_conversation(&session.id, &conversation)
            .await
            .unwrap();
        record_started(
            &manager,
            &session.id,
            "outer-request",
            "exec-1",
            "nested-write",
            "developer__write",
            true,
            None,
        )
        .await
        .unwrap();
        record_finished(
            &manager,
            &session.id,
            "exec-1",
            "nested-write",
            "cancelled_effect_unknown",
            None,
        )
        .await
        .unwrap();

        manager
            .replace_conversation(&session.id, &crate::conversation::Conversation::default())
            .await
            .unwrap();
        let command = "git show HEAD:answer.txt";
        record_started(
            &manager,
            &session.id,
            "compacted-parent",
            "shell-scope",
            "shell-call",
            "developer__shell",
            false,
            Some(command),
        )
        .await
        .unwrap();
        record_finished(
            &manager,
            &session.id,
            "shell-scope",
            "shell-call",
            "completed",
            Some(&CallToolResult::success(Vec::new())),
        )
        .await
        .unwrap();
        let pool = manager.pool_clone().await.unwrap();
        let commands = load_shell_commands(&pool, &session.id).await.unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, command);
        assert!(
            commands[0].at.is_some(),
            "host dispatch time survives compaction"
        );
        let events = load_events_for_session(&manager, &session.id)
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].status, "cancelled_effect_unknown");
        assert!(events[0].mutation);
        assert!(events
            .iter()
            .any(|event| { event.mutation && (event.status != "completed" || event.is_error) }));
        assert!(contains_uncertain_marker(&expand_flat_contents(
            &[],
            &events
        )));
    }
}
