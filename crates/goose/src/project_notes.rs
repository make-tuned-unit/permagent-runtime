//! Project notes — per-project freeform notes the user (or agent) writes.
//!
//! A project owns a set of notes: a title (optional) plus a body, kept in a
//! [`project_notes`] row keyed by `project_id` (FK, cascades on project delete).
//! Unlike [`crate::project_documents`] (a file on disk), a note is text the user
//! types (or dictates) directly. Its text is also indexed into the Brain by the
//! route layer — `memory_key` records the Brain key it was written under — so a
//! note is recallable and Librarian-enriched just like a dropped document.
//!
//! This module owns the DB rows plus the ONE composed write path,
//! [`create_note_indexed`]: row insert + best-effort Brain index + project
//! association. Both note writers — the HTTP route
//! (`POST /api/projects/{id}/notes`) and the `file_to_project` decision effect —
//! go through it, so the note contract (durable non-activity source
//! [`NOTE_SOURCE`], description-less write, Librarian enrichment) is enforced in
//! exactly one place.

use sqlx::{Pool, Row, Sqlite, Transaction};
use std::path::{Path, PathBuf};

use crate::config::paths::Paths;
use crate::meeting_writeup::WriteupProvenance;

/// `source` tag on every memory a note writes. Deliberately NOT
/// `permagent.activity` (which pruning/consolidation reap) so notes are durable,
/// and description-less on write so the Librarian claims + enriches them exactly
/// as it does Reader-ingested documents.
pub const NOTE_SOURCE: &str = "permagent.note";

/// The episode a note's memories belong to (R45).
///
/// A note is written once on create and re-written under the SAME memory key by
/// the enhancement pass (`update_note_body` — a meeting's raw transcript, then
/// its structured rewrite). Both writes name this episode, so the note and its
/// enhanced form are one episode rather than two writes an hour apart that
/// Spectral's 30-minute-gap heuristic would file separately. Derived from the
/// note's durable row id, so it is stable for the life of the note and never a
/// fresh per-write id.
pub fn note_episode_id(project_id: &str, note_id: &str) -> String {
    format!("note:{project_id}:{note_id}")
}

/// The `RememberOpts` a note's Brain index is written with. Shared by the
/// create and update paths so both name the same episode.
///
/// `wing` is the project's slug, resolved by the async caller (this function
/// stays pure/DB-free so it is unit-testable without a pool). `None` means
/// "no resolvable wing" — either the lookup failed/found nothing, or the note
/// belongs to the implicit `personal` project — and is passed straight
/// through to Spectral as-is, which falls back to its classifier (landing the
/// note in `general`) rather than a guessed-wrong wing.
fn note_remember_opts(
    project_id: &str,
    note_id: &str,
    wing: Option<&str>,
) -> spectral::RememberOpts {
    spectral::RememberOpts {
        source: Some(NOTE_SOURCE.to_string()),
        visibility: spectral::Visibility::Private,
        episode_id: Some(note_episode_id(project_id, note_id)),
        wing: wing.map(str::to_string),
        ..Default::default()
    }
}

/// Resolve a note's wing: the owning project's slug, or `None` when it can't
/// be honestly determined.
///
/// A note's project is a property of the note itself: the app knows which
/// project it is being saved into, with no inference at all. That is why this
/// path may pass the wing outright, while a chat turn may not — there, the
/// project the UI has open is only a hypothesis about what the conversation is
/// about, and [`crate::session_wing`] makes each turn earn its wing. Here we
/// look the slug up and pass it as-is, bypassing Spectral's classifier
/// entirely (see `RememberOpts::wing`).
///
/// Two cases fall back to `None` (classify → `general`), deliberately never a
/// guess: the implicit `personal` project is skipped, mirroring
/// `crate::wing_rules::project_wing_rules`'s exclusion (a personal note
/// should stay unwinged rather than pinned to a literal "personal" wing that
/// would swallow anything mentioning the word); and a lookup that errors or
/// finds no row is logged and treated the same way. An honest `general` beats
/// a wrong wing — a wrong wing is invisible and poisons TACT routing, while
/// an unwinged memory is at least visibly unscoped.
async fn resolve_note_wing(pool: &Pool<Sqlite>, project_id: &str) -> Option<String> {
    match sqlx::query_scalar::<_, String>("SELECT slug FROM projects WHERE id = ?")
        .bind(project_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(slug)) if slug == crate::session_wing::PERSONAL_SLUG => None,
        Ok(Some(slug)) => Some(slug),
        Ok(None) => {
            tracing::warn!(
                project = %project_id,
                "note: no project row found for wing lookup; leaving unwinged"
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                project = %project_id, error = %e,
                "note: wing lookup failed; leaving unwinged"
            );
            None
        }
    }
}

/// The Brain content for a note: title + body when a title is present, else the
/// body alone. Mirrors how the Reader stores the full text of a document.
pub fn note_memory_content(title: Option<&str>, body: &str) -> String {
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("{t}\n\n{body}"),
        None => body.to_string(),
    }
}

/// Create a project note through the ONE composed path: insert the durable row,
/// best-effort index its text into the Brain (distinct durable source, Private,
/// NO description — the standing Librarian contract), and associate the
/// resulting memory with the project.
///
/// The row is the durable record; a Brain failure is logged and skipped — the
/// note still persists and is returned (`memory_key` stays `None`). Pass
/// `brain: None` when no Brain is mounted.
pub async fn create_note_indexed(
    pool: &Pool<Sqlite>,
    brain: Option<&crate::brain_handle::SafeBrain>,
    project_id: &str,
    title: Option<&str>,
    body: &str,
) -> Result<ProjectNote, String> {
    let body = body.trim();
    if body.is_empty() {
        return Err("note body is empty".to_string());
    }
    let title = title.map(str::trim).filter(|t| !t.is_empty());

    let note_id = uuid::Uuid::now_v7().to_string();
    create_note_indexed_with_id(pool, brain, &note_id, project_id, title, body).await
}

/// Create a note with a caller-supplied stable id.
///
/// Durable decision effects use a decision-derived id so replay cannot create
/// a duplicate note.
pub async fn create_note_indexed_with_id(
    pool: &Pool<Sqlite>,
    brain: Option<&crate::brain_handle::SafeBrain>,
    note_id: &str,
    project_id: &str,
    title: Option<&str>,
    body: &str,
) -> Result<ProjectNote, String> {
    let body = body.trim();
    if body.is_empty() {
        return Err("note body is empty".to_string());
    }
    let title = title.map(str::trim).filter(|t| !t.is_empty());

    let memory_key = format!("note:{}:{}", project_id, note_id);

    // Best-effort Brain index. On success we resolve the memory id and associate
    // it with the project; the memory_key is recorded on the row regardless (it
    // is stable/deterministic) so a later reconcile could re-associate.
    let mut stored_memory_key: Option<&str> = None;
    if let Some(brain) = brain {
        let content = note_memory_content(title, body);
        let wing = resolve_note_wing(pool, project_id).await;
        let opts = note_remember_opts(project_id, note_id, wing.as_deref());
        match brain.remember_with(&memory_key, &content, opts).await {
            Ok(_) => {
                stored_memory_key = Some(&memory_key);
                match brain.get_memory_by_key(&memory_key).await {
                    Ok(Some(mem)) => {
                        if let Err(e) =
                            crate::project_association::associate_memory(pool, project_id, &mem.id)
                                .await
                        {
                            tracing::warn!(project = %project_id, note = %note_id, error = %e, "project note brain association failed");
                        } else {
                            tracing::info!(project = %project_id, note = %note_id, memory = %mem.id, "project note indexed into brain");
                        }
                    }
                    Ok(None) => {
                        tracing::warn!(project = %project_id, note = %note_id, key = %memory_key, "project note written but its memory was not found for association")
                    }
                    Err(e) => {
                        tracing::warn!(project = %project_id, note = %note_id, error = %e, "project note memory lookup failed")
                    }
                }
            }
            Err(e) => {
                tracing::warn!(project = %project_id, note = %note_id, error = %e, "project note brain write failed (note still saved)")
            }
        }
    }

    insert_note(pool, note_id, project_id, title, body, stored_memory_key).await
}

/// Insert a note row inside a caller-owned transaction (no Brain side effects).
pub async fn insert_note_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    project_id: &str,
    title: Option<&str>,
    body: &str,
    memory_key: Option<&str>,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO project_notes (id, project_id, title, body, memory_key) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(project_id)
    .bind(title)
    .bind(body)
    .bind(memory_key)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Enqueue a note catalogue row inside a caller-owned transaction.
pub async fn enqueue_note_catalogue_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    project_id: &str,
    note_id: &str,
    title: Option<&str>,
    body: &str,
) -> Result<String, String> {
    let memory_key = format!("note:{}:{}", project_id, note_id);
    let content = note_memory_content(title, body);
    crate::brain_feed::feed_for_project_in_tx(
        tx,
        crate::brain_feed::FeedSource::Note,
        memory_key.clone(),
        project_id,
        content,
    )
    .await?;
    Ok(memory_key)
}

/// Enqueue a note for durable Brain catalogue delivery (standalone txn).
pub async fn enqueue_note_catalogue(
    pool: &Pool<Sqlite>,
    project_id: &str,
    note_id: &str,
    title: Option<&str>,
    body: &str,
) -> Result<String, String> {
    let memory_key = format!("note:{}:{}", project_id, note_id);
    let content = note_memory_content(title, body);
    crate::brain_feed::feed_for_project_strict(
        pool,
        crate::brain_feed::FeedSource::Note,
        memory_key.clone(),
        project_id,
        content,
    )
    .await?;
    Ok(memory_key)
}

/// Repair or initial enqueue; optionally nudge an immediate outbox drain.
pub async fn index_note_in_brain(
    pool: &Pool<Sqlite>,
    brain: Option<&crate::brain_handle::SafeBrain>,
    project_id: &str,
    note_id: &str,
    title: Option<&str>,
    body: &str,
) -> Result<String, String> {
    let memory_key = enqueue_note_catalogue(pool, project_id, note_id, title, body).await?;
    if let Some(brain) = brain {
        crate::brain_feed::spawn_drain(brain.clone(), pool.clone());
    }
    Ok(memory_key)
}

/// Update note body inside a caller-owned transaction (no Brain side effects).
pub async fn update_note_body_tx(
    tx: &mut Transaction<'_, Sqlite>,
    note_id: &str,
    project_id: &str,
    body: &str,
) -> Result<(), String> {
    let body = body.trim();
    if body.is_empty() {
        return Err("note body is empty".to_string());
    }
    sqlx::query(
        "UPDATE project_notes SET body = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE id = ? AND project_id = ?",
    )
    .bind(body)
    .bind(note_id)
    .bind(project_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Attach the permagent-owned markdown export path for API responses.
pub fn with_export_path(mut note: ProjectNote, project_slug: &str) -> ProjectNote {
    note.export_path = Some(
        note_export_path(project_slug, &note)
            .to_string_lossy()
            .into_owned(),
    );
    note
}

/// Slug for the markdown filename — title when present, else a short id prefix.
pub fn note_filename_slug(note: &ProjectNote) -> String {
    note.title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(crate::projects::slugify)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| note.id.chars().take(8).collect())
}

/// Permagent-owned export path: `notes/<project-slug>/<YYYY-MM-DD>-<note-slug>-<note-id>.md`.
pub fn note_export_path(project_slug: &str, note: &ProjectNote) -> PathBuf {
    existing_note_export_path_in(&Paths::in_state_dir("notes"), project_slug, note)
}

fn existing_note_export_path_in(
    notes_root: &Path,
    project_slug: &str,
    note: &ProjectNote,
) -> PathBuf {
    let unique = note_export_path_in(notes_root, project_slug, note);
    if !unique.exists() {
        let date = note.created_at.get(..10).unwrap_or("unknown-date");
        let legacy = notes_root
            .join(project_slug)
            .join(format!("{date}-{}.md", note_filename_slug(note)));
        // Old exports did not record the note ID. Retain their links only
        // when the full body matches; same-title neighbors must not share a
        // link to a different transcript. New writes always use the ID path.
        if let Ok(markdown) = std::fs::read_to_string(&legacy) {
            if markdown.starts_with("---\n")
                && markdown
                    .split_once("\n---\n\n")
                    .is_some_and(|(_, body)| body == note.body)
            {
                return legacy;
            }
        }
    }
    unique
}

pub(crate) fn note_export_path_in(
    notes_root: &Path,
    project_slug: &str,
    note: &ProjectNote,
) -> PathBuf {
    let date = note.created_at.get(..10).unwrap_or("unknown-date");
    let slug = note_filename_slug(note);
    notes_root
        .join(project_slug)
        .join(format!("{date}-{slug}-{}.md", note.id))
}

fn yaml_escape(value: &str) -> String {
    if value.contains([':', '#', '\n', '"', '\'']) {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

/// Render a note as markdown with YAML frontmatter (export-only; DB row is canonical).
pub fn render_note_markdown(
    project_name: &str,
    note: &ProjectNote,
    kind: Option<&str>,
    provenance: Option<&WriteupProvenance>,
) -> String {
    let title = note
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("Untitled note");
    let date = note.created_at.get(..10).unwrap_or("unknown-date");
    let kind = kind.unwrap_or("note");
    let mut frontmatter = format!(
        "---\ntitle: {}\nproject: {}\ndate: {}\nkind: {}\n",
        yaml_escape(title),
        yaml_escape(project_name),
        yaml_escape(date),
        yaml_escape(kind),
    );
    if let Some(p) = provenance {
        frontmatter.push_str(&format!(
            "writeup_provider: {}\nwriteup_model: {}\nwriteup_privacy: {}\n",
            yaml_escape(&p.provider),
            yaml_escape(&p.model),
            yaml_escape(crate::meeting_writeup::writeup_privacy_tag(p.privacy)),
        ));
    }
    frontmatter.push_str("---\n\n");
    format!("{frontmatter}{}", note.body)
}

// Both HTTP saves and the periodic triage worker publish through this gate.
// The initial meeting snapshot is create-only: a late raw export must never
// replace the enhanced export. Holding the gate across the existence check and
// write also prevents a raw write already in flight from finishing last.
static NOTE_EXPORT_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn write_note_export_inner(
    notes_root: &Path,
    pool: Option<&Pool<Sqlite>>,
    project_slug: &str,
    project_name: &str,
    note: &ProjectNote,
    kind: Option<&str>,
    provenance: Option<&WriteupProvenance>,
) -> Result<PathBuf, String> {
    let path = note_export_path_in(notes_root, project_slug, note);
    let _guard = NOTE_EXPORT_GATE.lock().await;
    // A save whose row change committed before the note was deleted must not
    // re-create the export the delete removed under this same gate.
    if let Some(pool) = pool {
        if let Ok(None) = get_note(pool, &note.project_id, &note.id).await {
            tracing::debug!(note = %note.id, "note no longer exists; export not written");
            return Ok(path);
        }
    }
    if kind == Some("meeting") && provenance.is_none() {
        match tokio::fs::metadata(&path).await {
            Ok(metadata) if metadata.is_file() => return Ok(path),
            Ok(_) => return Err("export path is not a regular file".to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("read export metadata: {error}")),
        }
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create export dir: {e}"))?;
    }
    let markdown = render_note_markdown(project_name, note, kind, provenance);
    tokio::fs::write(&path, markdown)
        .await
        .map_err(|e| format!("write export file: {e}"))?;
    Ok(path)
}

/// Best-effort markdown export on save / rewrite. Failures are logged only.
/// Nothing is written once the note's row is gone.
pub async fn write_note_export(
    pool: &Pool<Sqlite>,
    project_slug: &str,
    project_name: &str,
    note: &ProjectNote,
    kind: Option<&str>,
    provenance: Option<&WriteupProvenance>,
) {
    if let Err(error) = write_note_export_inner(
        &Paths::in_state_dir("notes"),
        Some(pool),
        project_slug,
        project_name,
        note,
        kind,
        provenance,
    )
    .await
    {
        tracing::warn!(
            project = %note.project_id,
            note = %note.id,
            %error,
            "project note markdown export failed (note still saved)"
        );
    }
}

/// Remove a deleted note's markdown exports: every `<slug>/*-<note id>.md`
/// (a title change writes the export under a new name), and a pre-ID export
/// only when its body is this note's. Best-effort; failures are logged.
pub async fn remove_note_export(project_slug: &str, note: &ProjectNote) {
    remove_note_export_in(&Paths::in_state_dir("notes"), project_slug, note).await
}

/// [`remove_note_export`] that says whether the export is gone: `false` when a file
/// or directory could not be read or removed (it may still hold the note's text).
/// The file is found by the `-<note id>.md` suffix, so only the id is needed.
pub async fn remove_note_export_checked(project_slug: &str, note: &ProjectNote) -> bool {
    remove_note_export_report_in(&Paths::in_state_dir("notes"), project_slug, note).await
}

/// [`remove_note_export`] under an explicit export root. The project
/// directory must resolve inside `notes_root`, so a slug cannot point the
/// delete anywhere else, and each entry itself is removed, never what a
/// symlink points at.
pub(crate) async fn remove_note_export_report_in(
    notes_root: &Path,
    project_slug: &str,
    note: &ProjectNote,
) -> bool {
    // Held so a save writing this note's export cannot finish after the
    // removal and leave the file behind.
    let _guard = NOTE_EXPORT_GATE.lock().await;
    let current = existing_note_export_path_in(notes_root, project_slug, note);
    let project_dir = notes_root.join(project_slug);
    let (root, project_dir) = match (
        tokio::fs::canonicalize(notes_root).await,
        tokio::fs::canonicalize(&project_dir).await,
    ) {
        (Ok(root), Ok(project_dir)) => (root, project_dir),
        (Err(error), _) | (_, Err(error)) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    note = %note.id,
                    %error,
                    "could not resolve the note export directory; exports left in place"
                );
            }
            // A missing directory holds no export.
            return error.kind() == std::io::ErrorKind::NotFound;
        }
    };
    if project_dir == root || !project_dir.starts_with(&root) {
        tracing::warn!(
            note = %note.id,
            path = %project_dir.display(),
            "note export directory is outside the notes export root; left in place"
        );
        return false;
    }
    let suffix = format!("-{}.md", note.id);
    let mut names = Vec::new();
    let mut clean = true;
    match tokio::fs::read_dir(&project_dir).await {
        Ok(mut entries) => loop {
            match entries.next_entry().await {
                Ok(Some(entry)) => {
                    let name = entry.file_name();
                    if name.to_str().is_some_and(|name| name.ends_with(&suffix)) {
                        names.push(name);
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(note = %note.id, %error, "could not list note exports");
                    clean = false;
                    break;
                }
            }
        },
        Err(error) => {
            tracing::warn!(note = %note.id, %error, "could not list note exports");
            return false;
        }
    }
    // A pre-ID export is named only when its body matched this note's.
    if let Some(name) = current.file_name() {
        if !names.iter().any(|known| known.as_os_str() == name) {
            names.push(name.to_os_string());
        }
    }
    for name in names {
        let entry = project_dir.join(&name);
        match tokio::fs::symlink_metadata(&entry).await {
            Ok(metadata) if !metadata.is_dir() => {}
            _ => continue,
        }
        if let Err(error) = tokio::fs::remove_file(&entry).await {
            tracing::warn!(
                note = %note.id,
                path = %entry.display(),
                %error,
                "could not remove a deleted note's markdown export"
            );
            clean = false;
        }
    }
    clean
}

pub(crate) async fn remove_note_export_in(
    notes_root: &Path,
    project_slug: &str,
    note: &ProjectNote,
) {
    remove_note_export_report_in(notes_root, project_slug, note).await;
}

#[cfg(test)]
pub(crate) async fn write_note_export_to_root(
    notes_root: &Path,
    project_slug: &str,
    project_name: &str,
    note: &ProjectNote,
    kind: Option<&str>,
    provenance: Option<&WriteupProvenance>,
) -> Result<PathBuf, String> {
    write_note_export_inner(
        notes_root,
        None,
        project_slug,
        project_name,
        note,
        kind,
        provenance,
    )
    .await
}

/// Replace a note's body in place and re-index it into the Brain under the
/// SAME memory key, so the enriched text supersedes the original rather than
/// accumulating a second memory for the same note.
///
/// Exists for the meeting-note enhancement pass: the raw transcript is saved
/// immediately (words are never dropped, even if the model call fails), then a
/// background pass rewrites the body into structured notes. Best-effort on the
/// Brain half, like the create path — the row is the durable record.
pub async fn update_note_body(
    pool: &Pool<Sqlite>,
    brain: Option<&crate::brain_handle::SafeBrain>,
    note_id: &str,
    project_id: &str,
    body: &str,
) -> Result<(), String> {
    let body = body.trim();
    if body.is_empty() {
        return Err("note body is empty".to_string());
    }
    let existing = get_note(pool, project_id, note_id).await?;
    let title = existing.as_ref().and_then(|n| n.title.clone());

    sqlx::query(
        "UPDATE project_notes SET body = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE id = ? AND project_id = ?",
    )
    .bind(body)
    .bind(note_id)
    .bind(project_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    if let Some(brain) = brain {
        let memory_key = format!("note:{}:{}", project_id, note_id);
        let content = note_memory_content(title.as_deref(), body);
        let wing = resolve_note_wing(pool, project_id).await;
        let opts = note_remember_opts(project_id, note_id, wing.as_deref());
        if let Err(e) = brain.remember_with(&memory_key, &content, opts).await {
            tracing::warn!(
                project = %project_id, note = %note_id, error = %e,
                "note body updated but its brain re-index failed"
            );
        }
    }
    Ok(())
}

/// One project note: the DB row. `memory_key` is the Brain key the note's text
/// was indexed under (`None` if the Brain write was skipped/failed — the row is
/// still the durable record of the note). `export_path` is the permagent-owned
/// markdown export path (computed, not stored in SQLite).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProjectNote {
    pub id: String,
    pub project_id: String,
    pub title: Option<String>,
    pub body: String,
    pub memory_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_path: Option<String>,
}

/// Insert a new project-note row. Returns the full [`ProjectNote`] (with the
/// DB-assigned timestamps) so the caller can return it directly.
pub async fn insert_note(
    pool: &Pool<Sqlite>,
    id: &str,
    project_id: &str,
    title: Option<&str>,
    body: &str,
    memory_key: Option<&str>,
) -> Result<ProjectNote, String> {
    sqlx::query(
        "INSERT INTO project_notes (id, project_id, title, body, memory_key) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(project_id)
    .bind(title)
    .bind(body)
    .bind(memory_key)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    get_note(pool, project_id, id)
        .await?
        .ok_or_else(|| "note vanished immediately after insert".to_string())
}

/// List a project's notes, newest first.
pub async fn list_notes(pool: &Pool<Sqlite>, project_id: &str) -> Result<Vec<ProjectNote>, String> {
    let rows = sqlx::query(
        "SELECT id, project_id, title, body, memory_key, created_at, updated_at \
         FROM project_notes WHERE project_id = ? \
         ORDER BY created_at DESC, id ASC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    Ok(rows.iter().map(row_to_note).collect())
}

/// Fetch one note scoped to its project.
pub async fn get_note(
    pool: &Pool<Sqlite>,
    project_id: &str,
    note_id: &str,
) -> Result<Option<ProjectNote>, String> {
    let row = sqlx::query(
        "SELECT id, project_id, title, body, memory_key, created_at, updated_at \
         FROM project_notes WHERE id = ? AND project_id = ?",
    )
    .bind(note_id)
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    Ok(row.as_ref().map(row_to_note))
}

/// Read the canonical note while the caller holds its write reservation.
pub(crate) async fn get_note_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    project_id: &str,
    note_id: &str,
) -> Result<Option<ProjectNote>, String> {
    let row = sqlx::query(
        "SELECT id, project_id, title, body, memory_key, created_at, updated_at
         FROM project_notes WHERE id = ? AND project_id = ?",
    )
    .bind(note_id)
    .bind(project_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.as_ref().map(row_to_note))
}

/// Delete a note (project-scoped). Returns the note's `memory_key` (if any) when
/// a row existed, so the caller can best-effort disassociate its Brain memory.
/// The outer `Option` distinguishes "no such note" (`None`) from "deleted, but
/// it had no memory_key" (`Some(None)`).
pub async fn delete_note(
    pool: &Pool<Sqlite>,
    project_id: &str,
    note_id: &str,
) -> Result<Option<Option<String>>, String> {
    let existing = get_note(pool, project_id, note_id).await?;
    let Some(note) = existing else {
        return Ok(None);
    };

    sqlx::query("DELETE FROM project_notes WHERE id = ? AND project_id = ?")
        .bind(note_id)
        .bind(project_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;

    Ok(Some(note.memory_key))
}

// ── Edit version ───────────────────────────────────────────────────────────

/// A change counter for notes. `updated_at` is a millisecond timestamp, so two
/// edits in the same millisecond would look alike. The counter is bumped by a
/// trigger on every change of title, body or `updated_at`, so the pair
/// `<updated_at>#<version>` (the note's version token) changes on EVERY write,
/// whichever code path made it. Additive and idempotent; creates the notes table
/// first when it is missing.
pub async fn apply_version_column(pool: &Pool<Sqlite>) -> anyhow::Result<()> {
    let columns: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('project_notes')")
            .fetch_one(pool)
            .await?;
    if columns == 0 {
        // A database without the notes table gets it (idempotent) so the column and
        // trigger below always exist.
        crate::session::spectral_schema::apply_project_notes_schema(pool).await?;
    }
    let has_version: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('project_notes') WHERE name = 'version'",
    )
    .fetch_one(pool)
    .await?;
    if has_version == 0 {
        sqlx::query("ALTER TABLE project_notes ADD COLUMN version INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS project_notes_version_bump \
         AFTER UPDATE OF title, body, updated_at ON project_notes \
         BEGIN UPDATE project_notes SET version = version + 1 WHERE id = NEW.id; END",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The version token of every note of a project (`note id -> token`).
pub async fn note_version_tokens(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> Result<std::collections::HashMap<String, String>, String> {
    let rows =
        sqlx::query("SELECT id, updated_at, version FROM project_notes WHERE project_id = ?")
            .bind(project_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("id"),
                crate::meetings::version_token(
                    &r.get::<String, _>("updated_at"),
                    r.get::<i64, _>("version"),
                ),
            )
        })
        .collect())
}

/// The version token of one note, or `None` when there is no such note.
pub async fn note_version_token(
    pool: &Pool<Sqlite>,
    project_id: &str,
    note_id: &str,
) -> Result<Option<String>, String> {
    let row = sqlx::query(
        "SELECT updated_at, version FROM project_notes WHERE id = ? AND project_id = ?",
    )
    .bind(note_id)
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.map(|r| {
        crate::meetings::version_token(
            &r.get::<String, _>("updated_at"),
            r.get::<i64, _>("version"),
        )
    }))
}

/// What [`update_note_body_if_version`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteEdit {
    Saved,
    /// The note changed since the client read it; carries the current token.
    Conflict {
        current: String,
    },
    NotFound,
}

/// Replace a note's body only while the note is still at `expected_token`.
/// One conditional UPDATE, so an edit that lands in between is never lost. The
/// caller re-indexes and re-exports the note afterwards.
pub async fn update_note_body_if_version(
    pool: &Pool<Sqlite>,
    project_id: &str,
    note_id: &str,
    body: &str,
    expected_token: &str,
) -> Result<NoteEdit, String> {
    let body = body.trim();
    if body.is_empty() {
        return Err("note body is empty".to_string());
    }
    let result = sqlx::query(
        "UPDATE project_notes SET body = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE id = ? AND project_id = ? AND updated_at || '#' || version = ?",
    )
    .bind(body)
    .bind(note_id)
    .bind(project_id)
    .bind(expected_token)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if result.rows_affected() > 0 {
        return Ok(NoteEdit::Saved);
    }
    Ok(match note_version_token(pool, project_id, note_id).await? {
        Some(current) => NoteEdit::Conflict { current },
        None => NoteEdit::NotFound,
    })
}

/// A note together with the project it belongs to, for reads that span projects.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NoteWithProject {
    #[serde(flatten)]
    pub note: ProjectNote,
    pub project_name: String,
    pub project_slug: String,
}

const NOTE_WITH_PROJECT_SELECT: &str = "SELECT n.id, n.project_id, n.title, n.body, n.memory_key, \
     n.created_at, n.updated_at, p.name AS project_name, p.slug AS project_slug \
     FROM project_notes n JOIN projects p ON p.id = n.project_id";

fn row_to_note_with_project(r: &sqlx::sqlite::SqliteRow) -> NoteWithProject {
    NoteWithProject {
        note: row_to_note(r),
        project_name: r.get("project_name"),
        project_slug: r.get("project_slug"),
    }
}

/// Newest notes first, optionally within one project and/or created at or after
/// `since` (an RFC 3339 instant). `limit` is clamped to 1..=200.
pub async fn list_recent_notes(
    pool: &Pool<Sqlite>,
    project_id: Option<&str>,
    since: Option<&str>,
    limit: i64,
) -> Result<Vec<NoteWithProject>, String> {
    let mut sql = format!("{NOTE_WITH_PROJECT_SELECT} WHERE 1=1");
    if project_id.is_some() {
        sql.push_str(" AND n.project_id = ?");
    }
    if since.is_some() {
        sql.push_str(" AND n.created_at >= ?");
    }
    sql.push_str(" ORDER BY n.created_at DESC, n.id ASC LIMIT ?");
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
    if let Some(p) = project_id {
        q = q.bind(p.to_string());
    }
    if let Some(s) = since {
        q = q.bind(s.to_string());
    }
    let rows = q
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(row_to_note_with_project).collect())
}

/// Search notes by meaning-free text match: any search term in the title or
/// body qualifies a note; the order is relevance blended with recency. Returns
/// at most `limit` notes, best first, each with its relevance (`0.0..=1.0`).
pub async fn search_notes(
    pool: &Pool<Sqlite>,
    project_id: Option<&str>,
    query: &str,
    limit: usize,
) -> Result<Vec<(NoteWithProject, f64)>, String> {
    let terms = crate::saved_search::search_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = format!("{NOTE_WITH_PROJECT_SELECT} WHERE (");
    for i in 0..terms.len() {
        if i > 0 {
            sql.push_str(" OR ");
        }
        sql.push_str("instr(lower(coalesce(n.title, '') || ' ' || n.body), ?) > 0");
    }
    sql.push(')');
    if project_id.is_some() {
        sql.push_str(" AND n.project_id = ?");
    }
    // A bounded candidate set keeps the scan cheap; ranking happens below.
    sql.push_str(" ORDER BY n.created_at DESC LIMIT 300");
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
    for t in &terms {
        q = q.bind(t.clone());
    }
    if let Some(p) = project_id {
        q = q.bind(p.to_string());
    }
    let rows = q.fetch_all(pool).await.map_err(|e| e.to_string())?;
    let now = chrono::Utc::now();
    let mut scored: Vec<(NoteWithProject, f64, f64)> = rows
        .iter()
        .map(row_to_note_with_project)
        .map(|n| {
            let rel = crate::saved_search::relevance(
                &terms,
                n.note.title.as_deref().unwrap_or(""),
                &n.note.body,
            );
            let rec = crate::saved_search::recency(&n.note.created_at, now);
            (n, rel, crate::saved_search::blended(rel, rec))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.note.created_at.cmp(&a.0.note.created_at))
    });
    scored.truncate(limit);
    Ok(scored.into_iter().map(|(n, rel, _)| (n, rel)).collect())
}

/// One note by exact id, or by a unique id prefix of at least 6 characters
/// (a spoken or truncated id). `Ok(None)` when nothing matches or the prefix
/// is ambiguous.
pub async fn get_note_by_id_or_prefix(
    pool: &Pool<Sqlite>,
    project_id: Option<&str>,
    id: &str,
) -> Result<Option<NoteWithProject>, String> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let mut sql = format!("{NOTE_WITH_PROJECT_SELECT} WHERE n.id = ?");
    if project_id.is_some() {
        sql.push_str(" AND n.project_id = ?");
    }
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id.to_string());
    if let Some(p) = project_id {
        q = q.bind(p.to_string());
    }
    if let Some(row) = q.fetch_optional(pool).await.map_err(|e| e.to_string())? {
        return Ok(Some(row_to_note_with_project(&row)));
    }
    if id.chars().count() < 6 {
        return Ok(None);
    }
    let mut sql = format!("{NOTE_WITH_PROJECT_SELECT} WHERE substr(n.id, 1, ?) = ?");
    if project_id.is_some() {
        sql.push_str(" AND n.project_id = ?");
    }
    sql.push_str(" LIMIT 2");
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.chars().count() as i64)
        .bind(id.to_string());
    if let Some(p) = project_id {
        q = q.bind(p.to_string());
    }
    let rows = q.fetch_all(pool).await.map_err(|e| e.to_string())?;
    Ok(match rows.as_slice() {
        [only] => Some(row_to_note_with_project(only)),
        _ => None,
    })
}

fn row_to_note(r: &sqlx::sqlite::SqliteRow) -> ProjectNote {
    ProjectNote {
        id: r.get("id"),
        project_id: r.get("project_id"),
        title: r.get("title"),
        body: r.get("body"),
        memory_key: r.get("memory_key"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        export_path: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::{create_project, CreateProject};
    use crate::session::spectral_schema::init_spectral_db;

    /// R45: both Brain writes for a note — the create and the enhancement
    /// rewrite that lands under the same key later — name one stable episode,
    /// so they link instead of being filed apart by the write-gap heuristic.
    #[test]
    fn note_writes_share_one_stable_episode() {
        let created = note_remember_opts("proj-1", "note-1", None);
        let enhanced = note_remember_opts("proj-1", "note-1", None);

        assert_eq!(created.episode_id.as_deref(), Some("note:proj-1:note-1"));
        assert_eq!(created.episode_id, enhanced.episode_id);
        // Distinct notes are distinct episodes.
        assert_ne!(
            created.episode_id,
            note_remember_opts("proj-1", "note-2", None).episode_id
        );
    }

    /// A note written from a project with a known slug is stored in that
    /// project's wing, bypassing Spectral's classifier — and the episode id
    /// (derived from project_id/note_id, unrelated to the wing) is unaffected.
    #[test]
    fn note_written_into_its_project_wing() {
        let opts = note_remember_opts("proj-1", "note-1", Some("permagent"));
        assert_eq!(opts.wing.as_deref(), Some("permagent"));
        assert_eq!(opts.episode_id.as_deref(), Some("note:proj-1:note-1"));
    }

    /// No resolvable wing (lookup failed, no row, or the implicit `personal`
    /// project) must pass `wing: None` through as-is — never a guess — so
    /// Spectral's classifier decides (landing it in `general`).
    #[test]
    fn note_without_a_resolvable_project_stays_unwinged() {
        let opts = note_remember_opts("proj-1", "note-1", None);
        assert_eq!(opts.wing, None);
    }

    async fn test_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        // The FK cascade on project delete relies on the pragma the app sets.
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        pool
    }

    async fn a_project(pool: &Pool<Sqlite>, name: &str) -> String {
        create_project(
            pool,
            CreateProject {
                name: name.to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
    }

    /// Acceptance: a note attaches to a project and lists back.
    #[tokio::test]
    async fn insert_and_list_back() {
        let pool = test_pool().await;
        let proj = a_project(&pool, "Acme").await;

        let note = insert_note(
            &pool,
            "note-1",
            &proj,
            Some("Kickoff"),
            "Ship the beta by Friday.",
            Some("note:acme:note-1"),
        )
        .await
        .unwrap();
        assert_eq!(note.title.as_deref(), Some("Kickoff"));
        assert_eq!(note.body, "Ship the beta by Friday.");
        assert_eq!(note.memory_key.as_deref(), Some("note:acme:note-1"));
        assert!(!note.created_at.is_empty());

        let notes = list_notes(&pool, &proj).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, "note-1");
        assert_eq!(notes[0].project_id, proj);
    }

    /// The wing lookup resolves a known project's slug, skips the implicit
    /// "personal" project (mirroring `crate::wing_rules::project_wing_rules`'s
    /// exclusion), and falls back to unwinged for a project id with no row —
    /// the three cases `resolve_note_wing`'s doc comment promises.
    #[tokio::test]
    async fn resolve_note_wing_looks_up_slug_skips_personal_and_falls_back() {
        let pool = test_pool().await;
        let acme = a_project(&pool, "Acme").await;
        assert_eq!(
            resolve_note_wing(&pool, &acme).await.as_deref(),
            Some("acme")
        );

        // The implicit personal project already exists — it is seeded by
        // `init_spectral_db`. Creating a second one called "Personal" gets the
        // uniquified slug `personal-2`, which is a DIFFERENT, ordinary project
        // and should keep its wing; asking for it here would assert the
        // opposite of the rule. Look up the real one.
        let personal: String =
            sqlx::query_scalar("SELECT id FROM projects WHERE slug = 'personal'")
                .fetch_one(&pool)
                .await
                .expect("the implicit personal project must be seeded");
        assert_eq!(
            resolve_note_wing(&pool, &personal).await,
            None,
            "the implicit personal project stays unwinged"
        );

        assert_eq!(
            resolve_note_wing(&pool, "does-not-exist").await,
            None,
            "no project row -> honest None, not a guess"
        );
    }

    /// A note can be titleless (body-only) and still round-trips.
    #[tokio::test]
    async fn titleless_note_roundtrips() {
        let pool = test_pool().await;
        let proj = a_project(&pool, "Acme").await;
        let note = insert_note(&pool, "note-1", &proj, None, "just a body", None)
            .await
            .unwrap();
        assert!(note.title.is_none());
        assert!(note.memory_key.is_none());
        assert_eq!(list_notes(&pool, &proj).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn get_and_delete_are_project_scoped() {
        let pool = test_pool().await;
        let proj = a_project(&pool, "Acme").await;
        let other = a_project(&pool, "Other").await;
        insert_note(&pool, "note-1", &proj, None, "hi", Some("note:acme:note-1"))
            .await
            .unwrap();

        // Wrong project can neither read nor delete it.
        assert!(get_note(&pool, &other, "note-1").await.unwrap().is_none());
        assert!(delete_note(&pool, &other, "note-1")
            .await
            .unwrap()
            .is_none());

        // Correct project reads it, then deletes once (returning its memory_key).
        assert!(get_note(&pool, &proj, "note-1").await.unwrap().is_some());
        assert_eq!(
            delete_note(&pool, &proj, "note-1").await.unwrap(),
            Some(Some("note:acme:note-1".to_string()))
        );
        // Second delete is a no-op.
        assert!(delete_note(&pool, &proj, "note-1").await.unwrap().is_none());
        assert!(list_notes(&pool, &proj).await.unwrap().is_empty());
    }

    /// The composed path without a Brain: the row persists (memory_key None),
    /// trimming applies, and an empty body is refused — the same contract the
    /// HTTP route enforces, now shared with the file_to_project effect.
    #[tokio::test]
    async fn create_note_indexed_brainless_persists_row() {
        let pool = test_pool().await;
        let proj = a_project(&pool, "Acme").await;

        let note = create_note_indexed(&pool, None, &proj, Some("  Kickoff  "), "  body text  ")
            .await
            .unwrap();
        assert_eq!(note.title.as_deref(), Some("Kickoff"));
        assert_eq!(note.body, "body text");
        assert!(note.memory_key.is_none(), "no Brain -> no memory_key");
        assert_eq!(list_notes(&pool, &proj).await.unwrap().len(), 1);

        // Empty (whitespace-only) body is refused, and a blank title is None.
        assert!(create_note_indexed(&pool, None, &proj, None, "   ")
            .await
            .is_err());
        let untitled = create_note_indexed(&pool, None, &proj, Some("   "), "more")
            .await
            .unwrap();
        assert!(untitled.title.is_none());
    }

    /// note_memory_content mirrors the Reader: title + body, or body alone.
    #[test]
    fn note_memory_content_shapes() {
        assert_eq!(note_memory_content(Some("T"), "b"), "T\n\nb");
        assert_eq!(note_memory_content(None, "b"), "b");
        assert_eq!(note_memory_content(Some("  "), "b"), "b");
    }

    #[tokio::test]
    async fn deleting_project_cascades_notes() {
        let pool = test_pool().await;
        let proj = a_project(&pool, "Acme").await;
        insert_note(&pool, "note-1", &proj, None, "hi", None)
            .await
            .unwrap();

        crate::projects::delete_project(&pool, &proj).await.unwrap();

        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM project_notes WHERE project_id = ?")
                .bind(&proj)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn migration_is_idempotent() {
        let pool = test_pool().await;
        // Re-running the apply step on an initialized DB must not error.
        crate::session::spectral_schema::apply_project_notes_schema(&pool)
            .await
            .unwrap();
        crate::session::spectral_schema::migrate_v24_to_v25(&pool)
            .await
            .unwrap();
    }

    fn export_fixture_note(id: &str) -> ProjectNote {
        ProjectNote {
            id: id.to_string(),
            project_id: "proj-1".to_string(),
            title: Some("Plan".to_string()),
            body: "body".to_string(),
            memory_key: None,
            created_at: "2026-11-17T00:00:00Z".to_string(),
            updated_at: "2026-11-17T00:00:00Z".to_string(),
            export_path: None,
        }
    }

    /// Live E2E 2026-11-17: deleting a note left its markdown export on disk.
    /// The delete removes that note's file only, and never a file the path
    /// resolves to outside the export root.
    #[tokio::test]
    async fn removing_a_note_export_deletes_only_that_notes_file() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("notes");
        let note = export_fixture_note("note-1");
        let neighbour = export_fixture_note("note-2");
        let path = write_note_export_to_root(&root, "proj", "Project", &note, None, None)
            .await
            .unwrap();
        let kept = write_note_export_to_root(&root, "proj", "Project", &neighbour, None, None)
            .await
            .unwrap();

        // A title change writes the export under a new name; both go.
        let mut renamed = note.clone();
        renamed.title = Some("Renamed plan".to_string());
        let moved = write_note_export_to_root(&root, "proj", "Project", &renamed, None, None)
            .await
            .unwrap();
        assert_ne!(moved, path);

        remove_note_export_in(&root, "proj", &note).await;
        assert!(!path.exists(), "the deleted note's export is removed");
        assert!(!moved.exists(), "so is its export under a later title");
        assert!(kept.exists(), "a neighbour with the same title stays");

        // A slug that climbs out of the root is refused.
        let out = base.path().join("outside");
        let outside = write_note_export_to_root(&out, "proj", "Project", &note, None, None)
            .await
            .unwrap();
        remove_note_export_in(&root, "../outside/proj", &note).await;
        assert!(
            outside.exists(),
            "a file outside the export root is never removed"
        );

        // Nothing to remove is not an error.
        remove_note_export_in(&root, "proj", &note).await;
    }

    /// A save whose row change committed before the delete must not re-create
    /// the export the delete removed: the writer re-checks the row under the
    /// export gate.
    #[tokio::test]
    async fn a_deleted_notes_export_is_never_rewritten() {
        let pool = test_pool().await;
        let project = a_project(&pool, "Export after delete").await;
        let note = insert_note(&pool, "note-gone", &project, Some("Plan"), "body", None)
            .await
            .unwrap();
        delete_note(&pool, &project, "note-gone").await.unwrap();
        let root = tempfile::tempdir().unwrap();

        let path = write_note_export_inner(
            root.path(),
            Some(&pool),
            "proj",
            "Project",
            &note,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(!path.exists(), "no export is written for a deleted note");
    }

    #[tokio::test]
    async fn exports_distinguish_same_day_titles_and_untitled_id_prefixes() {
        let pool = test_pool().await;
        let project = a_project(&pool, "Export identities").await;
        let root = tempfile::tempdir().unwrap();
        for title in [Some("Standup"), None] {
            // The old untitled fallback used only the first eight ID chars.
            let suffix = if title.is_some() { "1" } else { "2" };
            let mut first = insert_note(
                &pool,
                &format!("mn-aaaaaaaa0001{suffix}"),
                &project,
                title,
                "first transcript",
                None,
            )
            .await
            .unwrap();
            let mut second = insert_note(
                &pool,
                &format!("mn-aaaaaaaa0002{suffix}"),
                &project,
                title,
                "second transcript",
                None,
            )
            .await
            .unwrap();
            first.created_at = "2026-10-08T00:00:00Z".into();
            second.created_at = first.created_at.clone();
            let legacy = root
                .path()
                .join("identity")
                .join(format!("2026-10-08-{}.md", note_filename_slug(&first)));
            std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            std::fs::write(
                &legacy,
                render_note_markdown("Export identities", &first, Some("meeting"), None),
            )
            .unwrap();
            assert_eq!(
                existing_note_export_path_in(root.path(), "identity", &first),
                legacy
            );
            assert_ne!(
                existing_note_export_path_in(root.path(), "identity", &second),
                legacy
            );
            let first_path = write_note_export_to_root(
                root.path(),
                "identity",
                "Export identities",
                &first,
                Some("meeting"),
                None,
            )
            .await
            .unwrap();
            let second_path = write_note_export_to_root(
                root.path(),
                "identity",
                "Export identities",
                &second,
                Some("meeting"),
                None,
            )
            .await
            .unwrap();
            assert_ne!(first_path, second_path);
            assert!(tokio::fs::read_to_string(&first_path)
                .await
                .unwrap()
                .contains("first transcript"));
            assert!(tokio::fs::read_to_string(&second_path)
                .await
                .unwrap()
                .contains("second transcript"));
            first.body = "Enhanced first transcript".into();
            let provenance = crate::meeting_writeup::provenance_unknown();
            assert_eq!(
                write_note_export_to_root(
                    root.path(),
                    "identity",
                    "Export identities",
                    &first,
                    Some("meeting"),
                    Some(&provenance)
                )
                .await
                .unwrap(),
                first_path
            );
            assert!(tokio::fs::read_to_string(second_path)
                .await
                .unwrap()
                .contains("second transcript"));
        }
    }

    /// Guard 5: markdown export exists after save and is rewritten after write-up.
    #[tokio::test]
    async fn guard_markdown_export_written_on_save_and_rewrite() {
        let pool = test_pool().await;
        let proj_id = a_project(&pool, "Acme").await;
        let slug = "acme";
        let root = tempfile::tempdir().unwrap();
        let note = insert_note(
            &pool,
            "note-meeting",
            &proj_id,
            Some("Standup"),
            "raw transcript only",
            None,
        )
        .await
        .unwrap();
        let raw_path =
            write_note_export_to_root(root.path(), slug, "Acme", &note, Some("meeting"), None)
                .await
                .unwrap();
        let raw_bytes = std::fs::read(&raw_path).unwrap();
        assert!(!raw_bytes.is_empty(), "export must not be zero bytes");
        assert!(String::from_utf8_lossy(&raw_bytes).contains("raw transcript only"));

        let provenance = WriteupProvenance {
            provider: "ollama".to_string(),
            model: "qwen3".to_string(),
            privacy: crate::meeting_writeup::WriteupPrivacy::LocalOnly,
        };
        let structured = "## Summary\n\n- shipped\n\n## Transcript\n\nraw transcript only";
        update_note_body(&pool, None, &note.id, &proj_id, structured)
            .await
            .unwrap();
        let updated = get_note(&pool, &proj_id, &note.id).await.unwrap().unwrap();
        let structured_path = write_note_export_to_root(
            root.path(),
            slug,
            "Acme",
            &updated,
            Some("meeting"),
            Some(&provenance),
        )
        .await
        .unwrap();
        assert_eq!(raw_path, structured_path);
        let structured_bytes = std::fs::read(&structured_path).unwrap();
        let structured_text = String::from_utf8_lossy(&structured_bytes);
        assert!(structured_bytes.len() > raw_bytes.len());
        assert!(structured_text.contains("writeup_provider: ollama"));
        assert!(structured_text.contains("## Summary"));
        assert!(structured_text.contains("raw transcript only"));
    }

    /// The periodic worker may finish before the HTTP route exports its raw
    /// snapshot. Both that ordering and overlapping publication keep the summary.
    #[tokio::test]
    async fn meeting_export_never_regresses_to_late_raw_snapshot() {
        let pool = test_pool().await;
        let project_id = a_project(&pool, "Export race").await;
        let raw = insert_note(
            &pool,
            "note-export-race",
            &project_id,
            Some("Standup"),
            "original transcript",
            None,
        )
        .await
        .unwrap();
        let mut enhanced = raw.clone();
        enhanced.body = "## Summary\n\nShip Friday\n\n## Transcript\n\noriginal transcript".into();
        let provenance = WriteupProvenance {
            provider: "ollama".into(),
            model: "qwen3".into(),
            privacy: crate::meeting_writeup::WriteupPrivacy::LocalOnly,
        };
        let root = tempfile::tempdir().unwrap();
        let path = write_note_export_to_root(
            root.path(),
            "race",
            "Export race",
            &enhanced,
            Some("meeting"),
            Some(&provenance),
        )
        .await
        .unwrap();
        let expected = tokio::fs::read(&path).await.unwrap();
        write_note_export_to_root(
            root.path(),
            "race",
            "Export race",
            &raw,
            Some("meeting"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), expected);

        // Remove the file to exercise two publishers from the initial state.
        tokio::fs::remove_file(&path).await.unwrap();
        let (raw_result, enhanced_result) = tokio::join!(
            write_note_export_to_root(
                root.path(),
                "race",
                "Export race",
                &raw,
                Some("meeting"),
                None
            ),
            write_note_export_to_root(
                root.path(),
                "race",
                "Export race",
                &enhanced,
                Some("meeting"),
                Some(&provenance),
            ),
        );
        raw_result.unwrap();
        enhanced_result.unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), expected);
    }

    /// Guard 6: a failed file write leaves the note saved (export errors do not propagate).
    #[tokio::test]
    async fn guard_export_failure_does_not_block_note_save() {
        let pool = test_pool().await;
        let proj_id = a_project(&pool, "Acme").await;
        let note = insert_note(&pool, "note-1", &proj_id, None, "still here", None)
            .await
            .unwrap();
        let blocking_file = tempfile::NamedTempFile::new().unwrap();
        let err =
            write_note_export_to_root(blocking_file.path(), "acme", "Acme", &note, None, None)
                .await
                .unwrap_err();
        assert!(err.contains("export"), "expected export error, got: {err}");
        let fetched = get_note(&pool, &proj_id, "note-1").await.unwrap().unwrap();
        assert_eq!(fetched.body, "still here");
    }

    /// Guard 7: export file is non-empty and contains the transcript text.
    #[tokio::test]
    async fn guard_export_file_nonempty_and_contains_transcript() {
        let pool = test_pool().await;
        let proj_id = a_project(&pool, "Acme").await;
        let transcript = "Alice: we ship Friday\nBob: agreed";
        let note = insert_note(&pool, "note-2", &proj_id, Some("Sync"), transcript, None)
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let path =
            write_note_export_to_root(root.path(), "acme", "Acme", &note, Some("meeting"), None)
                .await
                .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.is_empty());
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(transcript));
    }
}
