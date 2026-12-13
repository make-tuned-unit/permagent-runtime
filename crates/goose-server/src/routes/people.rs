//! People (CRM) read + manual-write routes.
//!
//! Endpoints:
//!   GET   /api/people              — list / surface people, optionally filtered
//!   PATCH /api/people/{id}/fields  — set a person's typed fields (manual edit)
//!   GET/POST/DELETE /api/people/{id}/relationships — typed Brain graph edges
//!   GET   /api/people/{id}/activity — memories/notes/cards referencing a person
//!   GET/POST /api/people/{id}/meetings — first-class meetings on the profile
//!   PATCH    /api/people/{id}/meetings/{mid} — mark a follow-up done
//!   POST     /api/people/calendar/import — pull Calendar.app events onto profiles
//!
//! Identity comes from the typed `people` table in permagent.db; person
//! *attributes* (role/company/email/…) are read through the people↔graph bridge
//! from Spectral `entity_fields` — the graph is authoritative (Decision A, #255).
//! See [`overlay_graph_attributes`] and [`permagent::people`].
//!
//! The write path (slice 2b, #495) records fields with **`FieldSource::Manual`**
//! provenance. That's what makes the "enrichment never clobbers a manual value"
//! guarantee non-vacuous: before this, nothing ever wrote Manual, so Spectral's
//! store rule had nothing to protect. A manual write persists in the graph and a
//! later `Enriched` write for the same field is suppressed by the store.

use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, patch, post},
    Json, Router,
};
use permagent::brain_handle::SafeBrain;
use permagent::people::{self, PeopleFilter, Person};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) async fn overlay_graph_attributes(brain: Option<&SafeBrain>, people: Vec<&mut Person>) {
    let _ = permagent::people_profiles::overlay_graph_attributes(brain, people).await;
}

pub(crate) async fn overlay_meeting_contact(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    people: &mut [Person],
) {
    if let Ok(latest) = permagent::person_meetings::latest_starts_by_person(pool).await {
        permagent::person_meetings::merge_last_contact(people, &latest);
    }
}

/// Overlay `is_self` using the configured owner record (dagK owner-identity,
/// 2026-09-26). Call in every people-list read path, after the graph/meeting
/// overlays above, so the owner's own record — however it is identified —
/// renders as "You" (`peopleKind.isSelf`) and is excluded from
/// duplicate-flagging (`peopleKind.isContact`) instead of appearing twice, as
/// itself and flagged a possible duplicate of itself.
///
/// A small sync file read (`owner.yaml`, typically a few dozen bytes) rather
/// than an `await` — same tradeoff `put_identity`/`save_agent_config` already
/// make for `agent.yaml` on this server.
pub(crate) fn overlay_owner_self(people: &mut [Person]) {
    let owner = permagent::config::agent_identity::load_owner_identity();
    permagent::people::overlay_owner_self(people, &owner);
}

#[derive(Debug, Deserialize)]
pub struct PeopleQuery {
    /// Exact company match.
    #[serde(default)]
    pub company: Option<String>,
    /// Exact role match.
    #[serde(default)]
    pub role: Option<String>,
    /// Free-text substring over display_name / email / company.
    #[serde(default)]
    pub q: Option<String>,
}

async fn list_people_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<PeopleQuery>,
) -> Result<Json<Vec<Person>>, StatusCode> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let filter = PeopleFilter {
        company: params.company,
        role: params.role,
        query: params.q,
    };

    let mut people = people::list_people(&pool, &filter)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    overlay_graph_attributes(state.brain.as_ref(), people.iter_mut().collect()).await;
    overlay_meeting_contact(&pool, &mut people).await;
    overlay_owner_self(&mut people);

    Ok(Json(people))
}

/// Body for `PATCH /api/people/{id}/fields`: a partial map of
/// `entity_fields` name → value. Only names in [`people::PERSON_FIELD_NAMES`]
/// are accepted; any other name rejects the whole request (400) so a typo can
/// never silently write an off-vocabulary field.
#[derive(Debug, Deserialize)]
pub struct SetFieldsRequest {
    pub fields: HashMap<String, String>,
}

#[cfg(test)]
use permagent::people_profiles::{validate_person_field, MAX_PERSON_FIELD_VALUE_LEN};

fn profile_http_error(
    (kind, message): permagent::people_profiles::ProfileError,
) -> (StatusCode, String) {
    use permagent::people_profiles::ProfileErrorKind;
    let status = match kind {
        ProfileErrorKind::BadRequest => StatusCode::BAD_REQUEST,
        ProfileErrorKind::NotFound => StatusCode::NOT_FOUND,
        ProfileErrorKind::Conflict => StatusCode::CONFLICT,
        ProfileErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ProfileErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, message)
}

/// Set one or more typed person fields with **manual** provenance (slice 2b).
///
/// Writes to the authoritative graph in one transaction with manual provenance
/// — never to the legacy people-table columns, which are not the response
/// source (Decision A). The response is the re-overlaid
/// [`Person`], reflecting exactly what the graph now holds, so the client sees
/// the persisted truth (and can confirm a manual value stuck).
async fn set_person_fields_handler(
    State(state): State<Arc<AppState>>,
    Path(entity_uuid): Path<String>,
    Json(req): Json<SetFieldsRequest>,
) -> Result<Json<Person>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut person = permagent::people_profiles::set_manual_fields(
        &pool,
        state.brain.as_ref(),
        &entity_uuid,
        req.fields,
    )
    .await
    .map_err(profile_http_error)?;
    overlay_meeting_contact(&pool, std::slice::from_mut(&mut person)).await;
    Ok(Json(person))
}

#[derive(Debug, Serialize)]
pub struct PersonRelationship {
    from_entity_uuid: String,
    to_entity_uuid: String,
    predicate: String,
    other_person: Person,
}

#[derive(Debug, Deserialize)]
pub struct AddRelationshipRequest {
    target_entity_uuid: String,
    predicate: String,
}

async fn person_and_brain(
    state: &AppState,
    uuid: &str,
) -> Result<(Person, SafeBrain, String), (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let person = people::get_by_uuid(&pool, uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or((StatusCode::NOT_FOUND, "Person not found".into()))?;
    let graph_id = person
        .graph_entity_id
        .clone()
        .ok_or((StatusCode::CONFLICT, "Person has no graph identity".into()))?;
    let brain = state
        .brain
        .clone()
        .ok_or((StatusCode::SERVICE_UNAVAILABLE, "Brain unavailable".into()))?;
    Ok((person, brain, graph_id))
}

async fn list_relationships_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
) -> Result<Json<Vec<PersonRelationship>>, (StatusCode, String)> {
    let (_, brain, graph_id) = person_and_brain(&state, &uuid).await?;
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let people_rows = people::list_people(&pool, &PeopleFilter::default())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let by_graph: HashMap<String, Person> = people_rows
        .into_iter()
        .filter_map(|p| p.graph_entity_id.clone().map(|id| (id, p)))
        .collect();
    let rows = brain
        .person_edges(&graph_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(
        rows.into_iter()
            .filter_map(|edge| {
                let other_id = if edge.from_id == graph_id {
                    &edge.to_id
                } else {
                    &edge.from_id
                };
                let other = by_graph.get(other_id)?.clone();
                let from_uuid = if edge.from_id == graph_id {
                    uuid.clone()
                } else {
                    other.entity_uuid.clone()
                };
                let to_uuid = if edge.to_id == graph_id {
                    uuid.clone()
                } else {
                    other.entity_uuid.clone()
                };
                Some(PersonRelationship {
                    from_entity_uuid: from_uuid,
                    to_entity_uuid: to_uuid,
                    predicate: edge.predicate,
                    other_person: other,
                })
            })
            .collect(),
    ))
}

async fn add_relationship_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
    Json(req): Json<AddRelationshipRequest>,
) -> Result<(StatusCode, Json<PersonRelationship>), (StatusCode, String)> {
    let (source, brain, source_id) = person_and_brain(&state, &uuid).await?;
    let (target, _, target_id) = person_and_brain(&state, &req.target_entity_uuid).await?;
    if source.entity_uuid == target.entity_uuid {
        return Err((
            StatusCode::BAD_REQUEST,
            "A person cannot relate to themselves".into(),
        ));
    }
    let inserted = brain
        .upsert_person_edge(&source_id, &target_id, &req.predicate)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let status = if inserted {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(PersonRelationship {
            from_entity_uuid: source.entity_uuid,
            to_entity_uuid: target.entity_uuid.clone(),
            predicate: req.predicate.trim().to_string(),
            other_person: target,
        }),
    ))
}

async fn delete_relationship_handler(
    State(state): State<Arc<AppState>>,
    Path((uuid, target_uuid, predicate)): Path<(String, String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    let (_, _, from_id) = person_and_brain(&state, &uuid).await?;
    let (_, _, to_id) = person_and_brain(&state, &target_uuid).await?;
    let db = permagent::config::paths::Paths::brain_dir().join("graph.sqlite");
    let deleted = tokio::task::spawn_blocking(move || {
        permagent::project_graph::delete_graph_triple(&db, &from_id, &to_id, &predicate)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if deleted == 0 {
        Ok(StatusCode::NOT_FOUND)
    } else {
        Ok(StatusCode::NO_CONTENT)
    }
}

#[derive(Debug, Serialize)]
pub struct PersonActivity {
    id: String,
    kind: String,
    title: String,
    detail: String,
    timestamp: String,
}

/// Escape SQL LIKE wildcards so a literal string matches literally.
/// Pair with `ESCAPE '\'` in the query.
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// True if `needle` occurs in `haystack` as a whole word (case-insensitive),
/// where word chars are alphanumeric; punctuation/space/start/end are boundaries.
fn contains_whole_word_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }

    let haystack = haystack.to_lowercase();
    let needle = needle.to_lowercase();
    haystack.match_indices(&needle).any(|(start, matched)| {
        let end = start + matched.len();
        let before_is_boundary = haystack
            .get(..start)
            .and_then(|prefix| prefix.chars().next_back())
            .is_none_or(|c| !c.is_alphanumeric());
        let after_is_boundary = haystack
            .get(end..)
            .and_then(|suffix| suffix.chars().next())
            .is_none_or(|c| !c.is_alphanumeric());
        before_is_boundary && after_is_boundary
    })
}

async fn person_activity_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
) -> Result<Json<Vec<PersonActivity>>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // A person merged away leaves their id behind in bookmarks and open tabs.
    // Follow the alias to the survivor rather than 404-ing what is now their
    // profile.
    let uuid = match people::get_by_uuid(&pool, &uuid).await {
        Ok(Some(_)) => uuid,
        _ => permagent::people_merge::resolve_alias(&pool, &uuid)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
            .unwrap_or(uuid),
    };
    let person = people::get_by_uuid(&pool, &uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or((StatusCode::NOT_FOUND, "Person not found".into()))?;
    // Every name this person answers to, including any a merge absorbed. This
    // is what carries a merged-away duplicate's memories onto the survivor's
    // timeline — Spectral has no memory re-key, so the name IS the join.
    let names = permagent::people_merge::names_for(&pool, &person).await;
    let (note_rows, card_rows) = if person.display_name.trim().is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let mut note_rows = Vec::new();
        let mut card_rows = Vec::new();
        for name in &names {
            let needle = format!("%{}%", escape_like(name));
            note_rows.extend(sqlx::query(
                "SELECT id, title, body, created_at FROM project_notes WHERE title LIKE ? ESCAPE '\\' OR body LIKE ? ESCAPE '\\'",
            )
            .bind(&needle)
            .bind(&needle)
            .fetch_all(&pool)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?);
            card_rows.extend(sqlx::query("SELECT id, title, description, updated_at FROM cards WHERE title LIKE ? ESCAPE '\\' OR description LIKE ? ESCAPE '\\'")
                .bind(&needle).bind(&needle).fetch_all(&pool).await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?);
        }
        (note_rows, card_rows)
    };
    let mut items: Vec<PersonActivity> = note_rows
        .into_iter()
        .filter(|r| {
            let title = r.get::<Option<String>, _>("title").unwrap_or_default();
            let body = r.get::<String, _>("body");
            names
                .iter()
                .any(|n| contains_whole_word_ci(&title, n) || contains_whole_word_ci(&body, n))
        })
        .map(|r| {
            let title = r
                .get::<Option<String>, _>("title")
                .unwrap_or_else(|| "Note added".into());
            let kind = if title.to_lowercase().starts_with("meeting") {
                "meeting"
            } else {
                "note"
            };
            PersonActivity {
                id: format!("note-{}", r.get::<String, _>("id")),
                kind: kind.into(),
                title,
                detail: r.get("body"),
                timestamp: r.get("created_at"),
            }
        })
        .chain(
            card_rows
                .into_iter()
                .filter(|r| {
                    let title = r.get::<String, _>("title");
                    let description = r.get::<String, _>("description");
                    names.iter().any(|n| {
                        contains_whole_word_ci(&title, n) || contains_whole_word_ci(&description, n)
                    })
                })
                .map(|r| PersonActivity {
                    id: format!("card-{}", r.get::<String, _>("id")),
                    kind: "task".into(),
                    title: r.get("title"),
                    detail: r.get("description"),
                    timestamp: r.get("updated_at"),
                }),
        )
        .collect();

    let display_names = names.clone();
    let memories = tokio::task::spawn_blocking(move || -> Result<Vec<PersonActivity>, String> {
        let conn = crate::brain_ops::read_only_brain_conn().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare("SELECT m.id, m.content, m.description, m.created_at, a.who FROM memories m JOIN memory_annotations a ON a.memory_id=m.id WHERE a.who IS NOT NULL").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,Option<String>>(2)?, r.get::<_,Option<String>>(3)?, r.get::<_,String>(4)?))).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in rows.flatten() {
            let refs: Vec<serde_json::Value> = serde_json::from_str(&row.4).unwrap_or_default();
            let mentioned = refs.iter().any(|v| {
                v.get("display_name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|n| display_names.iter().any(|d| d.eq_ignore_ascii_case(n)))
            });
            if mentioned && seen.insert(row.0.clone()) { out.push(PersonActivity { id: format!("memory-{}", row.0), kind: "memory".into(), title: row.2.unwrap_or_else(|| "Memory linked".into()), detail: row.1, timestamp: row.3.unwrap_or_default() }); }
        }
        Ok(out)
    }).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    items.extend(memories);
    if let Ok(meetings) = permagent::person_meetings::list_for_person(&pool, &uuid).await {
        items.extend(meetings.into_iter().map(|m| PersonActivity {
            id: format!("meeting-{}", m.id),
            kind: "meeting".into(),
            title: m.title,
            detail: m.notes,
            timestamp: m.starts_at,
        }));
    }
    items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    // One note can match several absorbed names; the per-name queries above
    // would then list it twice.
    let mut seen_ids = std::collections::HashSet::new();
    items.retain(|i| seen_ids.insert(i.id.clone()));
    items.truncate(20);
    Ok(Json(items))
}

/// A directory row: the person plus the projects they're associated with.
///
/// `projects` is empty for the cohort this whole surface exists to reach —
/// people with no project association, who are invisible to `PeoplePanel`
/// because it only ever lists `project_people` rows.
#[derive(Debug, Serialize)]
pub struct DirectoryPerson {
    #[serde(flatten)]
    person: Person,
    projects: Vec<permagent::project_association::ProjectRef>,
    next_follow_up_at: Option<String>,
    /// Computed, signal-derived relationship strength (never the manual
    /// `relationship_strength` field `Person` already flattens onto this same
    /// object — see `crate::routes::relationship_strength` module docs for why
    /// this lives under a different wire key).
    relationship_signal: Option<crate::routes::relationship_strength::RelationshipStrength>,
}

/// The whole directory in two queries — `list_people` plus one grouped pass over
/// `project_people`. Never per-row: this endpoint is typed against on every
/// (debounced) keystroke and additionally runs the graph overlay.
async fn people_directory_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<PeopleQuery>,
) -> Result<Json<Vec<DirectoryPerson>>, StatusCode> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let filter = PeopleFilter {
        company: params.company,
        role: params.role,
        query: params.q,
    };

    let mut people = people::list_people(&pool, &filter)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Decision A: attributes come from the graph, never the columns. Without
    // this the directory renders stale/blank column values as if they were truth.
    overlay_graph_attributes(state.brain.as_ref(), people.iter_mut().collect()).await;
    overlay_meeting_contact(&pool, &mut people).await;
    overlay_owner_self(&mut people);

    let mut refs = permagent::project_association::project_refs_by_person(&pool)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let follow_ups = permagent::person_meetings::next_follow_up_by_person(&pool)
        .await
        .unwrap_or_default();
    // One shared bulk pass backs both this list and the Home `people_attention`
    // card (`dashboard_cards::get_people_attention`) — one source of truth for
    // the score. This is the one call site that also records a Brain memory
    // when a person's bucket newly crosses into fading/dormant (see
    // `relationship_strength_by_person`'s `feed_transitions` doc).
    let mut relationship_signals =
        crate::routes::relationship_strength::relationship_strength_by_person(&pool, &people, true)
            .await;

    Ok(Json(
        people
            .into_iter()
            .map(|person| {
                let next_follow_up_at = follow_ups.get(&person.entity_uuid).cloned();
                let projects = refs.remove(&person.entity_uuid).unwrap_or_default();
                let relationship_signal = relationship_signals.remove(&person.entity_uuid);
                DirectoryPerson {
                    person,
                    projects,
                    next_follow_up_at,
                    relationship_signal,
                }
            })
            .collect(),
    ))
}

/// The projects one person belongs to. Pure permagent.db — no Brain required,
/// so this stays available when the graph is down (unlike the relationship
/// routes, which 503).
async fn person_projects_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
) -> Result<Json<Vec<permagent::project_association::PersonProject>>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    people::get_by_uuid(&pool, &uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or((StatusCode::NOT_FOUND, "Person not found".to_string()))?;

    let projects = permagent::project_association::list_person_projects(&pool, &uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(projects))
}

/// Body for `POST /api/people`. **snake_case, no `rename_all`** — matching every
/// other body in this module (`SetFieldsRequest`, `AddRelationshipRequest`). The
/// sibling *project* route genuinely is camelCase, so this module carries both
/// conventions; do not "harmonize" one without the other.
#[derive(Debug, Deserialize)]
pub struct CreatePersonRequest {
    pub display_name: String,
    #[serde(default)]
    pub fields: Option<HashMap<String, String>>,
}

/// The created (or pre-existing) person. `created` is load-bearing: it is the
/// only place a caller learns their "new" person resolved to someone already in
/// the directory.
#[derive(Debug, Serialize)]
pub struct CreatePersonResponse {
    pub person: Person,
    pub created: bool,
}

/// Create a person from the directory (no project association).
///
/// Pre-existence is checked on **both** identity keys, because they disagree:
/// `canonical_id` strips punctuation, `graph_entity_id` preserves it, so
/// "Jean-Luc Picard" and "Jean Luc Picard" collide on the former and diverge on
/// the latter. When the two keys resolve to *different* people we refuse (409)
/// rather than reporting `created: false` — silently returning the wrong human
/// and then writing this request's fields onto them is the worse failure, and
/// there is no merge or split primitive to undo it with.
async fn create_person_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreatePersonRequest>,
) -> Result<(StatusCode, Json<CreatePersonResponse>), (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (person, created) = permagent::people_profiles::create_with_fields(
        &pool,
        state.brain.as_ref(),
        &req.display_name,
        req.fields.unwrap_or_default(),
    )
    .await
    .map_err(profile_http_error)?;
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(CreatePersonResponse { person, created }),
    ))
}

#[derive(Debug, Deserialize)]
struct CreateMeetingRequest {
    title: Option<String>,
    starts_at: String,
    ends_at: Option<String>,
    notes: Option<String>,
    project_id: Option<String>,
    follow_up_at: Option<String>,
    follow_up_note: Option<String>,
    /// Write through to Apple Calendar only when the user explicitly opts in.
    #[serde(default)]
    sync_calendar: bool,
}

#[derive(Debug, Deserialize)]
struct PatchMeetingRequest {
    follow_up_done: Option<bool>,
}

#[derive(Debug, Serialize)]
struct CalendarImportResponse {
    imported: usize,
}

/// A person's meeting row, with the recorded meeting and note it came from (both
/// `null` for a meeting logged by hand or imported from the calendar).
#[derive(Debug, Serialize)]
struct PersonMeetingRow {
    #[serde(flatten)]
    row: permagent::person_meetings::PersonMeeting,
    meeting_id: Option<String>,
    note_id: Option<String>,
}

async fn list_meetings_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
) -> Result<Json<Vec<PersonMeetingRow>>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    people::get_by_uuid(&pool, &uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or((StatusCode::NOT_FOUND, "Person not found".into()))?;
    let rows = permagent::person_meetings::list_for_person(&pool, &uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // The links only add fields: a failed lookup leaves them null.
    let mut links = permagent::person_meetings::meeting_ids_for_person(&pool, &uuid)
        .await
        .unwrap_or_default();
    let rows = rows
        .into_iter()
        .map(|row| {
            let (meeting_id, note_id) = links.remove(&row.id).unwrap_or_default();
            PersonMeetingRow {
                row,
                meeting_id,
                note_id,
            }
        })
        .collect();
    Ok(Json(rows))
}

async fn create_meeting_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
    Json(req): Json<CreateMeetingRequest>,
) -> Result<(StatusCode, Json<permagent::person_meetings::PersonMeeting>), (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let person = people::get_by_uuid(&pool, &uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or((StatusCode::NOT_FOUND, "Person not found".into()))?;
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("Meeting with {}", person.display_name));
    let meeting = permagent::person_meetings::create_meeting(
        &pool,
        permagent::person_meetings::NewMeeting {
            entity_uuid: person.entity_uuid.clone(),
            title,
            starts_at: req.starts_at,
            ends_at: req.ends_at,
            notes: req.notes.unwrap_or_default(),
            project_id: req.project_id,
            follow_up_at: req.follow_up_at,
            follow_up_note: req.follow_up_note,
            calendar_uid: None,
            sync_calendar: req.sync_calendar,
        },
    )
    .await
    .map_err(|e| {
        let status = if e.contains("Person not found") {
            StatusCode::NOT_FOUND
        } else if e.contains("must") {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        (status, e)
    })?;
    permagent::events::emit(permagent::events::person_changed(
        "",
        &person.entity_uuid,
        "meeting",
    ));
    Ok((StatusCode::CREATED, Json(meeting)))
}

async fn patch_meeting_handler(
    State(state): State<Arc<AppState>>,
    Path((uuid, meeting_id)): Path<(String, String)>,
    Json(req): Json<PatchMeetingRequest>,
) -> Result<Json<permagent::person_meetings::PersonMeeting>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let Some(done) = req.follow_up_done else {
        return Err((StatusCode::BAD_REQUEST, "follow_up_done is required".into()));
    };
    let meeting = permagent::person_meetings::set_follow_up_done(&pool, &meeting_id, &uuid, done)
        .await
        .map_err(|e| {
            let status = if e.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, e)
        })?;
    permagent::events::emit(permagent::events::person_changed("", &uuid, "meeting"));
    Ok(Json(meeting))
}

async fn import_calendar_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<CalendarImportResponse>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (start, end) = permagent::person_meetings::local_import_window();
    let imported = permagent::person_meetings::import_matching_events(&pool, start, end)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if imported > 0 {
        permagent::events::emit(permagent::events::person_changed("", "", "meeting"));
    }
    Ok(Json(CalendarImportResponse { imported }))
}

// ── Merge / delete (#1073 follow-up) ───────────────────────────────────────
//
// Every mutating route here demands an explicit `confirm: true` in the body.
// That is deliberate belt-and-braces: the UI asks first, and the agent path
// goes through a Decision Inbox card a person has to approve, but a
// destructive endpoint should never be one stray fetch away from firing.

#[derive(Debug, Deserialize)]
pub struct DuplicatesQuery {
    /// Cap on suggestions returned. Defaults to 20, hard-capped at 100.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/people/duplicates` — likely duplicate pairs, best score first.
/// Read-only; suggests, never acts.
async fn duplicate_suggestions_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<DuplicatesQuery>,
) -> Result<Json<Vec<permagent::people_merge::DuplicateSuggestion>>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut rows = people::list_people(&pool, &PeopleFilter::default())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // Suggestions score on identity + contact details, and under Decision A the
    // graph is authoritative for those. Overlay before scoring or an email that
    // only exists in `entity_fields` is invisible to the matcher.
    overlay_graph_attributes(state.brain.as_ref(), rows.iter_mut().collect()).await;
    overlay_owner_self(&mut rows);
    // The owner is never a "duplicate contact" of themself — same rule the
    // People → List UI applies client-side (`peopleKind.isContact`,
    // PeopleDirectory.tsx's `duplicateIds`): flagging it here would repeat what
    // rendering it as "You" already says, against whichever other record
    // happens to share a similar name.
    rows.retain(|p| !p.is_self);
    let limit = q.limit.unwrap_or(20).min(100);
    Ok(Json(permagent::people_merge::suggest_duplicates(
        &rows, limit,
    )))
}

#[derive(Debug, Deserialize)]
pub struct MergePreviewQuery {
    /// The person who will be absorbed. The path id is the survivor.
    pub duplicate_id: String,
}

/// `GET /api/people/{id}/merge-preview?duplicate_id=…` — what a merge would do.
/// Writes nothing.
async fn merge_preview_handler(
    State(state): State<Arc<AppState>>,
    Path(survivor_uuid): Path<String>,
    Query(q): Query<MergePreviewQuery>,
) -> Result<Json<permagent::people_merge::MergePreview>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    permagent::people_merge::preview_merge(
        &pool,
        state.brain.as_ref(),
        &survivor_uuid,
        &q.duplicate_id,
    )
    .await
    .map(Json)
    .map_err(merge_error)
}

/// A "not found" from the merge layer is a 404; everything else is the caller's
/// fault (same person twice, already undone) and reads as a 400.
fn merge_error(e: String) -> (StatusCode, String) {
    let code = if e.contains("not found") || e.starts_with("No such merge") {
        StatusCode::NOT_FOUND
    } else if e.starts_with("Cannot undo") {
        // 2026-11-06 (QA Area 7, Pe2): an out-of-order or blocked undo is a
        // state conflict, not a malformed request.
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    (code, e)
}

#[derive(Debug, Deserialize)]
pub struct MergeRequest {
    pub duplicate_id: String,
    /// Must be `true`. The field exists so a merge can never be the accidental
    /// result of a mistyped URL — the caller has to say it meant this.
    #[serde(default)]
    pub confirm: bool,
}

/// `POST /api/people/{id}/merge` — absorb `duplicate_id` into the path person.
async fn merge_people_handler(
    State(state): State<Arc<AppState>>,
    Path(survivor_uuid): Path<String>,
    Json(req): Json<MergeRequest>,
) -> Result<Json<permagent::people_merge::MergeReport>, (StatusCode, String)> {
    if !req.confirm {
        return Err((
            StatusCode::PRECONDITION_REQUIRED,
            "Merging people is destructive — resend with \"confirm\": true once the user has \
             approved the preview."
                .to_string(),
        ));
    }
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    permagent::people_merge::merge_people(
        &pool,
        state.brain.as_ref(),
        &survivor_uuid,
        &req.duplicate_id,
    )
    .await
    .map(Json)
    .map_err(merge_error)
}

#[derive(Debug, Deserialize)]
pub struct ConfirmRequest {
    #[serde(default)]
    pub confirm: bool,
}

/// `DELETE /api/people/{id}` — remove a person and everything keyed on them.
/// Body must carry `{"confirm": true}`.
async fn delete_person_handler(
    State(state): State<Arc<AppState>>,
    Path(uuid): Path<String>,
    Json(req): Json<ConfirmRequest>,
) -> Result<Json<permagent::people_merge::DeleteReport>, (StatusCode, String)> {
    if !req.confirm {
        return Err((
            StatusCode::PRECONDITION_REQUIRED,
            "Deleting a person is destructive — resend with \"confirm\": true once the user \
             has approved it."
                .to_string(),
        ));
    }
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    permagent::people_merge::delete_person(&pool, state.brain.as_ref(), &uuid)
        .await
        .map(Json)
        .map_err(merge_error)
}

/// `POST /api/people/merges/{merge_id}/undo` — put a merged-away person back.
async fn undo_merge_handler(
    State(state): State<Arc<AppState>>,
    Path(merge_id): Path<String>,
) -> Result<Json<permagent::people_merge::UndoReport>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    permagent::people_merge::undo_merge(&pool, state.brain.as_ref(), &merge_id)
        .await
        .map(Json)
        .map_err(merge_error)
}

/// `GET /api/people/merges` — the merge/delete audit trail, newest first.
async fn merge_log_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<DuplicatesQuery>,
) -> Result<Json<Vec<permagent::people_merge::MergeLogEntry>>, (StatusCode, String)> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    permagent::people_merge::list_merge_log(&pool, q.limit.unwrap_or(20).min(100) as i64)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/api/people",
            get(list_people_handler).post(create_person_handler),
        )
        .route("/api/people/directory", get(people_directory_handler))
        .route("/api/people/duplicates", get(duplicate_suggestions_handler))
        .route("/api/people/merges", get(merge_log_handler))
        .route(
            "/api/people/merges/{merge_id}/undo",
            post(undo_merge_handler),
        )
        .route("/api/people/calendar/import", post(import_calendar_handler))
        .route("/api/people/{id}", delete(delete_person_handler))
        .route("/api/people/{id}/merge", post(merge_people_handler))
        .route("/api/people/{id}/merge-preview", get(merge_preview_handler))
        .route("/api/people/{id}/projects", get(person_projects_handler))
        .route("/api/people/{id}/fields", patch(set_person_fields_handler))
        .route(
            "/api/people/{id}/relationships",
            get(list_relationships_handler).post(add_relationship_handler),
        )
        .route(
            "/api/people/{id}/relationships/{target_id}/{predicate}",
            delete(delete_relationship_handler),
        )
        .route("/api/people/{id}/activity", get(person_activity_handler))
        .route(
            "/api/people/{id}/meetings",
            get(list_meetings_handler).post(create_meeting_handler),
        )
        .route(
            "/api/people/{id}/meetings/{meeting_id}",
            patch(patch_meeting_handler),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serial_test::serial;
    use tower::ServiceExt;

    #[test]
    fn escapes_like_metacharacters() {
        assert_eq!(escape_like(r"100%_safe\name"), r"100\%\_safe\\name");
        assert_eq!(escape_like("ordinary chars"), "ordinary chars");
    }

    #[test]
    fn meeting_calendar_write_requires_explicit_api_opt_in() {
        let request: CreateMeetingRequest = serde_json::from_value(serde_json::json!({
            "starts_at": "2026-11-15T12:00:00Z"
        }))
        .unwrap();
        assert!(!request.sync_calendar);

        let opted_in: CreateMeetingRequest = serde_json::from_value(serde_json::json!({
            "starts_at": "2026-11-15T12:00:00Z",
            "sync_calendar": true
        }))
        .unwrap();
        assert!(opted_in.sync_calendar);
    }

    #[test]
    fn matches_names_as_case_insensitive_whole_words() {
        assert!(contains_whole_word_ci("Meeting with Jon today", "jon"));
        assert!(!contains_whole_word_ci("Call Jonathan re: budget", "Jon"));
        assert!(!contains_whole_word_ci("SAMSUNG order", "Sam"));
        assert!(contains_whole_word_ci("Note about Jo_", "jo_"));
        assert!(!contains_whole_word_ci("Note about Jo_x", "Jo_"));
        assert!(contains_whole_word_ci("Jon starts the note", "jon"));
        assert!(contains_whole_word_ci("The note ends with JON", "jon"));
        assert!(!contains_whole_word_ci("Anything", ""));
    }

    /// Drive `PATCH /api/people/{id}/fields` against a real router. Builds the
    /// process-global AppState (→ #[serial], test_root pinned first per the #843
    /// standing rule). In the test env no brain ontology is written, so
    /// `state.brain` is `None`; these cases are chosen to resolve BEFORE the
    /// brain check (field validation, then person lookup) so they're
    /// deterministic without a brain. The manual-write persistence + provenance
    /// guarantees live in `permagent`'s `people_manual_field_edit` integration
    /// test, which owns a real Brain.
    async fn patch_fields(uuid: &str, body: serde_json::Value) -> StatusCode {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let app = routes(state);
        let req = Request::builder()
            .uri(format!("/api/people/{uuid}/fields"))
            .method("PATCH")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_string(&body).unwrap()))
            .unwrap();
        app.oneshot(req).await.unwrap().status()
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn rejects_off_vocabulary_field_name() {
        // Validation runs before any lookup — a bogus field never touches the DB.
        let status = patch_fields(
            "any-uuid",
            serde_json::json!({ "fields": { "ssn": "123" } }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn rejects_empty_field_map() {
        let status = patch_fields("any-uuid", serde_json::json!({ "fields": {} })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn rejects_invalid_person_field_values() {
        assert!(validate_person_field("email", "not-an-email").is_err());
        assert!(validate_person_field("birthday", "January sometime").is_err());
        assert!(validate_person_field("birthday", "1990-13-01").is_err());
        assert!(
            validate_person_field("notes", &"x".repeat(MAX_PERSON_FIELD_VALUE_LEN + 1)).is_err()
        );
        assert!(validate_person_field("company", "Acme\nInjected").is_err());
        assert!(validate_person_field("email", "jane@example.com").is_ok());
        assert!(validate_person_field("birthday", "1990-01-31").is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn unknown_person_is_not_found() {
        // Valid field name (incl. a #495 addition), but the person doesn't exist:
        // the route is mounted and reachable, and person lookup precedes the
        // brain check, so this is a clean 404 (never a 405/404-route).
        let status = patch_fields(
            "00000000-0000-0000-0000-000000000000",
            serde_json::json!({ "fields": { "birthday": "1990-01-01" } }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    async fn get_status(uri: &str) -> StatusCode {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        routes(state)
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn relationship_and_activity_routes_are_mounted() {
        let missing = "00000000-0000-0000-0000-000000000000";
        assert_eq!(
            get_status(&format!("/api/people/{missing}/relationships")).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get_status(&format!("/api/people/{missing}/activity")).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get_status(&format!("/api/people/{missing}/meetings")).await,
            StatusCode::NOT_FOUND
        );
    }

    /// 404 (person absent) rather than 405 (route absent) is the whole assertion
    /// — it proves the path is mounted under the `{id}` prefix and not shadowed
    /// by the sibling static `/api/people/directory` route.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn person_projects_route_is_mounted() {
        let missing = "00000000-0000-0000-0000-000000000000";
        assert_eq!(
            get_status(&format!("/api/people/{missing}/projects")).await,
            StatusCode::NOT_FOUND
        );
    }

    /// `/api/people/directory` must resolve to the directory handler, never be
    /// swallowed by a `{id}` pattern. A 200 here is the proof; the *content*
    /// guarantee (that the graph overlay ran) needs a real Brain and lives in
    /// `tests/crm_graph_wiring.rs` — in this harness `state.brain` is `None`, so
    /// asserting on attributes here would pass for the wrong reason.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn directory_route_is_mounted_and_not_shadowed() {
        assert_eq!(get_status("/api/people/directory").await, StatusCode::OK);
    }

    async fn post_people(body: serde_json::Value) -> StatusCode {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let app = routes(state);
        let req = Request::builder()
            .uri("/api/people")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_string(&body).unwrap()))
            .unwrap();
        app.oneshot(req).await.unwrap().status()
    }

    /// Validation and the empty-name reject must both resolve BEFORE the brain
    /// check, so they are deterministic in a harness with no Brain.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn create_person_rejects_empty_name() {
        assert_eq!(
            post_people(serde_json::json!({ "display_name": "   " })).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn create_person_rejects_off_vocabulary_field() {
        assert_eq!(
            post_people(serde_json::json!({
                "display_name": "Jane Doe",
                "fields": { "ssn": "123" }
            }))
            .await,
            StatusCode::BAD_REQUEST
        );
    }

    /// The body is snake_case with no `rename_all` (matching every other body in
    /// this module). A camelCase key must therefore fail to deserialize rather
    /// than silently binding an empty name — this is the serde-field-never-bound
    /// trap, pinned.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn create_person_body_is_snake_case() {
        let status = post_people(serde_json::json!({ "displayName": "Jane Doe" })).await;
        assert_ne!(status, StatusCode::CREATED);
        assert_ne!(status, StatusCode::OK);
    }
}
