//! Shared manual CRM profile policy for HTTP and agent tools.
//! Research proposals remain a separate, approval-gated path.
use crate::brain_handle::SafeBrain;
use crate::people::{self, Person};
use sqlx::{Pool, Sqlite};
use std::collections::HashMap;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileErrorKind {
    BadRequest,
    NotFound,
    Conflict,
    Unavailable,
    Internal,
}
pub type ProfileError = (ProfileErrorKind, String);
fn internal(message: impl ToString) -> ProfileError {
    (ProfileErrorKind::Internal, message.to_string())
}

/// Overlay person attributes from the graph (`entity_fields`) onto identity rows,
/// **replacing** any people-table column values — the graph is the single source
/// of truth for attributes (Decision A, #255). Read-through in one batched
/// `entity_fields_for` hop, keyed by each row's immutable `graph_entity_id`.
///
/// Attributes are blank where the graph holds nothing (unenriched until slice
/// 2b/4 write them). The columns remain in the DB as a safety net until the
/// Step-3 drop, but are never the response source. Logs the read-through latency
/// for the Decision E (measure-before-cache) ruling.
///
/// [`Person::set_attribute`] owns the name→slot mapping, including the
/// `job_title`→`role` synonym; this function only fixes the *order* fields are
/// applied in, which is what decides an alias collision.
pub async fn overlay_graph_attributes(
    brain: Option<&SafeBrain>,
    people: Vec<&mut Person>,
) -> Result<(), String> {
    // Decision A: the response reflects the graph only — clear column-sourced
    // values first so a stale/empty column can never leak through.
    let mut people = people;
    for p in people.iter_mut() {
        p.clear_attributes();
    }

    let Some(brain) = brain else {
        return Ok(());
    };

    // Batch the graph read: collect valid EntityIds, remembering which rows map
    // to each bare-hex id.
    let mut ids = Vec::new();
    let mut by_hex: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, p) in people.iter().enumerate() {
        if let Some(hex) = p.graph_entity_id.as_deref() {
            if let Ok(eid) = hex.parse::<spectral::core::entity_id::EntityId>() {
                by_hex.entry(hex.to_string()).or_default().push(i);
                ids.push(eid);
            }
        }
    }
    if ids.is_empty() {
        return Ok(());
    }

    let n = ids.len();
    let started = Instant::now();
    let fields_map = match brain.entity_fields_for(ids).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(
                target: "permagentd::people_attrs",
                error = %e,
                "Graph attribute read failed — attributes blank this request"
            );
            return Err(e.to_string());
        }
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    tracing::info!(
        target: "permagentd::people_attrs",
        people = n,
        with_fields = fields_map.len(),
        elapsed_ms,
        "Graph attribute read-through (Decision E latency)"
    );

    for (hex, mut fields) in fields_map {
        // Apply `Enriched` fields before `Manual` ones so a manual value always
        // wins. Spectral's store already refuses an `Enriched` write over a
        // `Manual` value of the *same name*, but an alias collides across names:
        // `job_title` (enrichable) and `role` (manually editable) are one
        // attribute, and nothing below the reader can see that. Stable sort, so
        // fields of equal provenance keep the store's order.
        fields.sort_by_key(|f| match f.source {
            spectral::ingest::FieldSource::Manual => 1u8,
            _ => 0u8,
        });
        if let Some(idxs) = by_hex.get(&hex) {
            for &i in idxs {
                for f in &fields {
                    people[i].set_attribute(&f.field_name, f.value.clone());
                }
            }
        }
    }
    Ok(())
}

pub const MAX_PERSON_FIELD_VALUE_LEN: usize = 2_000;

/// Person fields whose value is a URL the UI turns into a navigation target.
const PERSON_LINK_FIELDS: [&str; 5] = [
    "linkedin",
    "facebook",
    "instagram",
    "personal_site",
    "photo_url",
];

pub fn validate_person_field(name: &str, value: &str) -> Result<(), String> {
    if !people::PERSON_FIELD_NAMES.contains(&name) {
        return Err(format!("Unknown person field: {name}"));
    }
    if value.chars().count() > MAX_PERSON_FIELD_VALUE_LEN {
        return Err(format!(
            "Person field {name} exceeds {MAX_PERSON_FIELD_VALUE_LEN} characters"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("Person field {name} contains control characters"));
    }
    if name == "email" && !value.is_empty() {
        let (local, domain) = value
            .split_once('@')
            .ok_or_else(|| "Invalid email address".to_string())?;
        if local.is_empty()
            || domain.starts_with('.')
            || domain.ends_with('.')
            || !domain.contains('.')
            || value.chars().any(char::is_whitespace)
        {
            return Err("Invalid email address".to_string());
        }
    }
    if name == "birthday" && !value.is_empty() {
        let valid = value.len() == 10
            && value.as_bytes()[4] == b'-'
            && value.as_bytes()[7] == b'-'
            && value
                .bytes()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
        if !valid {
            return Err("Invalid birthday; expected YYYY-MM-DD".to_string());
        }
        let month: u8 = value.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(0);
        let day: u8 = value.get(8..10).and_then(|s| s.parse().ok()).unwrap_or(0);
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return Err("Invalid birthday; expected YYYY-MM-DD".to_string());
        }
    }
    // Profile links are rendered as a click target that navigates the in-app
    // browser, so the scheme is a security boundary, not cosmetics: reject
    // anything that is not http(s) rather than hand `javascript:` or `file:` to
    // the webview. Enriched values reaching the same button are checked again
    // client-side, since they never pass through this handler.
    if PERSON_LINK_FIELDS.contains(&name) && !value.is_empty() {
        let lower = value.to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://")) {
            return Err(format!("Person field {name} must be an http(s) URL"));
        }
    }
    Ok(())
}

pub async fn read_person(
    pool: &Pool<Sqlite>,
    brain: Option<&SafeBrain>,
    uuid: &str,
) -> Result<Person, ProfileError> {
    let mut person = people::get_by_uuid(pool, uuid)
        .await
        .map_err(internal)?
        .ok_or((ProfileErrorKind::NotFound, "Person not found".into()))?;
    let hex = person.graph_entity_id.as_deref().ok_or((
        ProfileErrorKind::Conflict,
        "Person has no graph bridge yet — cannot read authoritative profile fields".into(),
    ))?;
    let _: spectral::core::entity_id::EntityId = hex.parse().map_err(internal)?;
    let brain = brain.ok_or((
        ProfileErrorKind::Unavailable,
        "Brain unavailable — cannot read authoritative profile fields".into(),
    ))?;
    overlay_graph_attributes(Some(brain), vec![&mut person])
        .await
        .map_err(internal)?;
    Ok(person)
}

pub async fn set_manual_fields(
    pool: &Pool<Sqlite>,
    brain: Option<&SafeBrain>,
    uuid: &str,
    fields: HashMap<String, String>,
) -> Result<Person, ProfileError> {
    if fields.is_empty() {
        return Err((ProfileErrorKind::BadRequest, "No fields supplied".into()));
    }
    for (name, value) in &fields {
        validate_person_field(name, value).map_err(|e| (ProfileErrorKind::BadRequest, e))?;
    }
    let mut person = people::get_by_uuid(pool, uuid)
        .await
        .map_err(internal)?
        .ok_or((ProfileErrorKind::NotFound, "Person not found".into()))?;
    let brain = brain.ok_or((
        ProfileErrorKind::Unavailable,
        "Brain unavailable — cannot persist manual fields".into(),
    ))?;
    let hex = person.graph_entity_id.as_deref().ok_or((
        ProfileErrorKind::Conflict,
        "Person has no graph bridge yet — cannot write graph fields".into(),
    ))?;
    let id: spectral::core::entity_id::EntityId = hex.parse().map_err(internal)?;
    brain
        .set_manual_entity_fields(id, fields.into_iter().collect())
        .await
        .map_err(internal)?;
    overlay_graph_attributes(Some(brain), vec![&mut person])
        .await
        .map_err(internal)?;
    crate::events::emit(crate::events::person_changed("", uuid, "updated"));
    Ok(person)
}

/// Resolve BOTH identity keys before creation or field mutation. Existing
/// identities are returned explicitly; never silently create a duplicate.
pub async fn create_with_fields(
    pool: &Pool<Sqlite>,
    brain: Option<&SafeBrain>,
    name: &str,
    fields: HashMap<String, String>,
) -> Result<(Person, bool), ProfileError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_PERSON_FIELD_VALUE_LEN
        || name.chars().any(char::is_control)
    {
        return Err((
            ProfileErrorKind::BadRequest,
            "Name must be nonempty, within length limit, and contain no control characters".into(),
        ));
    }
    for (key, value) in &fields {
        validate_person_field(key, value).map_err(|e| (ProfileErrorKind::BadRequest, e))?;
    }
    let canonical = crate::identity::canonical::canonicalize_entity_id(
        crate::identity::canonical::EntityPrefix::Person,
        name,
    )
    .map_err(|e| {
        (
            ProfileErrorKind::BadRequest,
            format!("Unusable name: {e:?}"),
        )
    })?;
    let graph = crate::identity::canonical::graph_entity_id_hex("person", name);
    let by_canonical = people::get_by_canonical_id(pool, &canonical)
        .await
        .map_err(internal)?;
    let by_graph = people::get_by_graph_entity_id(pool, &graph)
        .await
        .map_err(internal)?;
    if let (Some(a), Some(b)) = (&by_canonical, &by_graph) {
        if a.entity_uuid != b.entity_uuid {
            return Err((ProfileErrorKind::Conflict, format!("Name matches two different existing people ({} and {}); open the intended UUID instead", a.display_name, b.display_name)));
        }
    }
    let existing = by_canonical.or(by_graph);
    let created = existing.is_none();
    let brain = brain.ok_or((
        ProfileErrorKind::Unavailable,
        "Brain unavailable — a person cannot be created without their graph node".into(),
    ))?;
    let mut person = match existing {
        Some(person) => person,
        None => crate::people_create::create_person(
            pool,
            brain,
            name,
            crate::people_provenance::Provenance::Runtime,
        )
        .await
        .map_err(internal)?,
    };
    if !fields.is_empty() {
        person = set_manual_fields(pool, Some(brain), &person.entity_uuid, fields).await?;
    } else {
        overlay_graph_attributes(Some(brain), vec![&mut person])
            .await
            .map_err(internal)?;
    }
    Ok((person, created))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn people_profile_manual_fields_roundtrip_without_duplicate_or_enrichment_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let ontology = root.path().join("ontology.toml");
        std::fs::write(
            &ontology,
            include_str!("../tests/fixtures/ontology.sample.toml"),
        )
        .unwrap();
        let data = root.path().join("brain");
        let brain = tokio::task::spawn_blocking(move || {
            SafeBrain::new(
                spectral::Brain::builder()
                    .data_dir(data)
                    .ontology_path(&ontology)
                    .device_id(spectral::DeviceId::from_descriptor(
                        "people-profile-fixture",
                    ))
                    .build()
                    .unwrap(),
            )
        })
        .await
        .unwrap();
        let manager = crate::session::SessionManager::new(root.path().join("sessions"));
        let pool = manager.pool_clone().await.unwrap();
        let fields = HashMap::from([(
            "notes".to_string(),
            "User supplied fixture note".to_string(),
        )]);
        let (created, was_created) =
            create_with_fields(&pool, Some(&brain), "Permagent QA Fixture 20261113", fields)
                .await
                .unwrap();
        assert!(was_created);
        assert_eq!(created.notes.as_deref(), Some("User supplied fixture note"));
        let (again, was_created) = create_with_fields(
            &pool,
            Some(&brain),
            "Permagent QA Fixture 20261113",
            HashMap::new(),
        )
        .await
        .unwrap();
        assert!(!was_created);
        assert_eq!(again.entity_uuid, created.entity_uuid);
        let id = created.graph_entity_id.as_ref().unwrap().parse().unwrap();
        let graph_fields = brain.get_entity_fields(id).await.unwrap();
        assert!(graph_fields
            .iter()
            .any(|f| f.field_name == "notes" && f.source == spectral::ingest::FieldSource::Manual));
        brain
            .set_entity_field(
                id,
                "notes",
                "Unapproved research",
                spectral::ingest::FieldSource::Enriched,
                Some("https://example.invalid/fixture"),
            )
            .await
            .unwrap();
        let read = read_person(&pool, Some(&brain), &created.entity_uuid)
            .await
            .unwrap();
        assert_eq!(read.notes.as_deref(), Some("User supplied fixture note"));
        let invalid = HashMap::from([
            ("notes".into(), "Must not be written".into()),
            ("not_a_field".into(), "bad".into()),
        ]);
        assert_eq!(
            set_manual_fields(&pool, Some(&brain), &created.entity_uuid, invalid)
                .await
                .unwrap_err()
                .0,
            ProfileErrorKind::BadRequest
        );
        assert_eq!(
            read_person(&pool, Some(&brain), &created.entity_uuid)
                .await
                .unwrap()
                .notes,
            read.notes
        );
        assert_eq!(
            read_person(&pool, None, &created.entity_uuid)
                .await
                .unwrap_err()
                .0,
            ProfileErrorKind::Unavailable
        );
        assert_eq!(
            people::list_people(&pool, &people::PeopleFilter::default())
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn people_profile_validation_preserves_manual_and_research_boundary() {
        assert!(validate_person_field("notes", "User supplied note").is_ok());
        assert!(!people::ENRICHABLE_FIELD_NAMES.contains(&"notes"));
        assert!(validate_person_field("personal_site", "javascript:alert(1)").is_err());
        assert!(validate_person_field("company", "Bad\nName").is_err());
        assert!(validate_person_field("email", "invalid").is_err());
        assert!(validate_person_field("unknown", "value").is_err());
    }
}
