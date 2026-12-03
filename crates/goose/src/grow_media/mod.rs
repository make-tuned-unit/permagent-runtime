//! Grow post media: brand-aware stills, optional Higgsfield video, send time.
//!
//! Everything here is parameterized by the *current* project and the current
//! user's secrets. No project names, palettes, credentials, or filesystem
//! layouts from any particular install belong in this module.

mod harvest;
mod higgsfield;
mod postiz;
mod publisher;
mod schedule;
mod still;

use std::time::Instant;

use sqlx::{Pool, Sqlite};

pub use harvest::content_brief;
pub use higgsfield::{
    credentials_configured, HiggsfieldClient, HiggsfieldCredentials, KEY_ID as HF_KEY_ID,
    KEY_SECRET as HF_KEY_SECRET,
};
pub use postiz::{
    api_key_configured as postiz_configured, base_url as postiz_base_url, channel_label,
    normalize_channel, PostizClient, API_KEY as POSTIZ_API_KEY,
    BASE_URL_KEY as POSTIZ_BASE_URL_KEY, DEFAULT_BASE as POSTIZ_DEFAULT_BASE,
};
pub use publisher::{
    disconnect_channel, publisher_snapshot, start_connect, ConnectStart, PublisherSnapshot,
};
pub use schedule::{
    format_send_time_in, recommend_scheduled_for, scheduled_for_local, scheduled_for_local_in,
    ScheduleInput,
};
pub use still::{compose_still, mflux_url, try_mflux_still, StillSpec};

use crate::cards::{self, Card};
use crate::config::paths::Paths;
use crate::events;
use crate::projects::{self, Project, ProjectBrand};

/// Filenames we will ever write or serve under a card's media dir.
pub fn is_safe_media_filename(name: &str) -> bool {
    matches!(name, "still.png" | "still.svg" | "video.mp4")
        || (name.starts_with("slide-")
            && name.ends_with(".png")
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'))
}

fn is_safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn media_dir(project_id: &str, card_id: &str) -> Result<std::path::PathBuf, String> {
    if !is_safe_id(project_id) || !is_safe_id(card_id) {
        return Err("invalid project or card id for media path".into());
    }
    Ok(Paths::grow_media_dir().join(project_id).join(card_id))
}

pub fn resolve_media_file(
    project_id: &str,
    card_id: &str,
    filename: &str,
) -> Result<std::path::PathBuf, String> {
    if !is_safe_media_filename(filename) {
        return Err("invalid media filename".into());
    }
    let dir = media_dir(project_id, card_id)?;
    Ok(dir.join(filename))
}

/// Fill format/channel/schedule/mediaStatus on a new social_post. Does not
/// invent another user's brand or a canned origin story — those come from
/// the project bag, which may be empty.
#[allow(clippy::too_many_arguments)]
pub async fn enrich_new_social_post(
    pool: &Pool<Sqlite>,
    project: &Project,
    title: &str,
    description: Option<&str>,
    mut meta: serde_json::Value,
    format: Option<&str>,
    channel: Option<&str>,
    harvest_kind: Option<&str>,
) -> Result<serde_json::Value, String> {
    if !meta.is_object() {
        meta = serde_json::json!({});
    }
    let map = meta.as_object_mut().expect("normalized");

    // A copied draft must never inherit another post's provider receipt.
    map.retain(|key, _| {
        !key.starts_with("publisher")
            && !matches!(
                key.as_str(),
                cards::POST_LAST_PUBLISH_ERROR_KEY
                    | cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY
                    | cards::POST_RETRY_SAFE_KEY
            )
    });
    // Create is always a draft. Approve is the only path to scheduled.
    map.insert(
        cards::POST_STATUS_KEY.to_string(),
        serde_json::json!("draft"),
    );

    let format_in = format.or_else(|| map.get(cards::POST_FORMAT_KEY).and_then(|v| v.as_str()));
    let format = match format_in.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => {
            cards::validate_social_format(f)?;
            f.to_string()
        }
        None => infer_format(title, description),
    };
    map.insert(
        cards::POST_FORMAT_KEY.to_string(),
        serde_json::json!(format),
    );

    let channel_in = channel.or_else(|| map.get(cards::POST_CHANNEL_KEY).and_then(|v| v.as_str()));
    let channel = match channel_in.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => c.to_lowercase(),
        None => infer_channel(project, &format),
    };
    map.insert(
        cards::POST_CHANNEL_KEY.to_string(),
        serde_json::json!(channel),
    );

    let harvest_in = harvest_kind.or_else(|| {
        map.get(cards::POST_HARVEST_KIND_KEY)
            .and_then(|v| v.as_str())
    });
    if let Some(kind) = harvest_in.map(str::trim).filter(|s| !s.is_empty()) {
        cards::validate_harvest_kind(kind)?;
        map.insert(
            cards::POST_HARVEST_KIND_KEY.to_string(),
            serde_json::json!(kind),
        );
    }

    if map
        .get(cards::POST_SCHEDULED_FOR_KEY)
        .and_then(|v| v.as_str())
        .is_none()
    {
        let occupied = occupied_times(pool, &project.id, &channel).await?;
        let not_before = previous_beat_time(map);
        let when = recommend_scheduled_for(ScheduleInput {
            channel: &channel,
            occupied: &occupied,
            not_before,
            now: chrono::Utc::now(),
        });
        map.insert(
            cards::POST_SCHEDULED_FOR_KEY.to_string(),
            serde_json::json!(when.to_rfc3339()),
        );
    } else {
        let when = map
            .get(cards::POST_SCHEDULED_FOR_KEY)
            .and_then(|v| v.as_str())
            .unwrap_or("");
        cards::validate_post_metadata(Some(when), None)?;
    }

    map.insert(
        cards::POST_MEDIA_STATUS_KEY.to_string(),
        serde_json::json!("queued"),
    );
    let brand = ProjectBrand::from_metadata(&project.metadata_json);
    if let Some(rev) = brand.updated_at {
        map.insert(
            cards::POST_BRAND_REV_KEY.to_string(),
            serde_json::json!(rev),
        );
    }

    Ok(serde_json::Value::Object(map.clone()))
}

fn infer_format(title: &str, body: Option<&str>) -> String {
    let blob = format!("{} {}", title, body.unwrap_or("")).to_lowercase();
    if blob.contains("reel") || blob.contains("9:16") {
        "reel".into()
    } else if blob.contains("carousel") || blob.contains("slides") {
        "carousel".into()
    } else if blob.contains("shipped") || blob.contains("screenshot") {
        "compose".into()
    } else {
        "text".into()
    }
}

/// Prefer a channel the project's own strategy named. Fall back to LinkedIn
/// for text/compose and Instagram for visual formats — generic, not a
/// particular user's mix.
fn infer_channel(project: &Project, format: &str) -> String {
    if let Some(channels) = project
        .metadata_json
        .get("strategy")
        .and_then(|s| s.get("channels"))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.as_str())
    {
        let lower = channels.to_lowercase();
        if lower.contains("instagram") || lower.contains(" ig") {
            return "ig".into();
        }
        if lower.contains("linkedin") {
            return "li".into();
        }
    }
    match format {
        "reel" | "carousel" => "ig".into(),
        _ => "li".into(),
    }
}

async fn occupied_times(
    pool: &Pool<Sqlite>,
    project_id: &str,
    channel: &str,
) -> Result<Vec<chrono::DateTime<chrono::Utc>>, String> {
    let cards = cards::list_cards(pool, project_id, Some("social_post"), None).await?;
    Ok(cards
        .into_iter()
        .filter(|c| {
            c.metadata_json
                .get(cards::POST_CHANNEL_KEY)
                .and_then(|v| v.as_str())
                == Some(channel)
        })
        .filter_map(|c| {
            c.metadata_json
                .get(cards::POST_SCHEDULED_FOR_KEY)
                .and_then(|v| v.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&chrono::Utc))
        })
        .collect())
}

fn previous_beat_time(
    meta: &serde_json::Map<String, serde_json::Value>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    // beatIndex alone is not enough — the caller must have stamped the
    // previous beat's scheduledFor if they want ordering. We only enforce
    // not_before when it is already on the card (Harvester will set it).
    meta.get("notBefore")
        .and_then(|v| v.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&chrono::Utc))
}

/// After a social_post row exists: generate a still (and a Reel video if
/// this user has Higgsfield credentials). Fire-and-forget on the current
/// runtime. Inbox-routed posts that already carry an attachment skip
/// generation — the user supplied the file.
pub fn enqueue_after_create(pool: Pool<Sqlite>, project_id: String, card_id: String) {
    tokio::spawn(async move {
        if let Err(e) = run_media_job(&pool, &project_id, &card_id).await {
            tracing::warn!(
                target: "permagent::grow_media",
                card = %card_id,
                "media job failed: {e}"
            );
            let _ = mark_failed(&pool, &card_id, &e).await;
        }
        events::emit(events::project_changed(&project_id, "grow_media"));
    });
}

pub async fn retry_media(
    pool: &Pool<Sqlite>,
    project_id: &str,
    card_id: &str,
    feedback: Option<&str>,
) -> Result<Card, String> {
    let card = cards::get_card(pool, card_id)
        .await?
        .ok_or_else(|| format!("Card '{card_id}' not found"))?;
    if card.project_id != project_id {
        return Err("Card does not belong to this project".into());
    }
    if card.card_type != "social_post" {
        return Err("media retry is only valid for social_post cards".into());
    }
    let status = card
        .metadata_json
        .get(cards::POST_STATUS_KEY)
        .and_then(|v| v.as_str())
        .unwrap_or("draft");
    if status != "draft" {
        return Err(format!(
            "only a draft still can be regenerated (status is '{status}')"
        ));
    }
    let media = card
        .metadata_json
        .get(cards::POST_MEDIA_STATUS_KEY)
        .and_then(|v| v.as_str())
        .unwrap_or("queued");
    if media == "generating" {
        return Err("a still is already generating for this post".into());
    }

    let notes = feedback
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            card.metadata_json
                .get(cards::POST_MEDIA_FEEDBACK_KEY)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    let mut patch = serde_json::json!({
        cards::POST_MEDIA_STATUS_KEY: "queued",
        cards::POST_MEDIA_ERROR_KEY: serde_json::Value::Null,
    });
    if let Some(notes) = notes {
        patch.as_object_mut().expect("literal").insert(
            cards::POST_MEDIA_FEEDBACK_KEY.to_string(),
            serde_json::json!(notes),
        );
    }
    cards::merge_card_metadata(pool, card_id, patch, true).await?;
    enqueue_after_create(pool.clone(), project_id.to_string(), card_id.to_string());
    cards::get_card(pool, card_id)
        .await?
        .ok_or_else(|| "card vanished after retry".into())
}

pub async fn approve_post(
    pool: &Pool<Sqlite>,
    project_id: &str,
    card_id: &str,
) -> Result<Card, String> {
    attempt_publish(pool, project_id, card_id, "draft").await
}

/// Retry only attempts known to have failed before sending a create request.
pub async fn retry_publish(
    pool: &Pool<Sqlite>,
    project_id: &str,
    card_id: &str,
) -> Result<Card, String> {
    attempt_publish(pool, project_id, card_id, "publish_failed").await
}

/// Refresh a card's durable Postiz receipt on explicit user request. This is
/// a bounded, read-only `GET /posts` lookup by the stored Postiz id; it never
/// creates or retries a post.
pub async fn refresh_publish_receipt(
    pool: &Pool<Sqlite>,
    project_id: &str,
    card_id: &str,
    match_post_id: Option<&str>,
) -> Result<Card, String> {
    let card = cards::get_card(pool, card_id)
        .await?
        .ok_or_else(|| format!("Card '{card_id}' not found"))?;
    if card.project_id != project_id {
        return Err("Card does not belong to this project".into());
    }
    if card.card_type != "social_post" {
        return Err("receipt refresh is only valid for social_post cards".into());
    }
    let stored_id = card.metadata_json[cards::POST_PUBLISHER_POST_ID_KEY].as_str();
    let submission = &card.metadata_json["publisherSubmission"];
    let linking = stored_id.is_none();
    let post_id = match (stored_id, match_post_id.map(str::trim)) {
        (Some(id), None) => id,
        (None, Some(id))
            if !id.is_empty()
                && id.len() <= 256
                && card.metadata_json[cards::POST_STATUS_KEY] == "publish_unconfirmed"
                && submission.is_object() =>
        {
            id
        }
        _ => return Err("Enter the Postiz post ID for this unconfirmed delivery.".into()),
    };
    let scheduled_for = submission["date"]
        .as_str()
        .or_else(|| card.metadata_json[cards::POST_SCHEDULED_FOR_KEY].as_str())
        .ok_or_else(|| "This post has no scheduled time for a receipt lookup.".to_string())?;
    let scheduled_for = chrono::DateTime::parse_from_rfc3339(scheduled_for)
        .map_err(|_| {
            "This card's scheduled time is invalid; edit it before refreshing".to_string()
        })?
        .with_timezone(&chrono::Utc);
    let checked_at = chrono::Utc::now().to_rfc3339();
    let result = async {
        let client = postiz::PostizClient::from_user_secrets().ok_or_else(|| {
            "Postiz is not connected. Save its API key and server URL in Grow first.".to_string()
        })?;
        // Postiz lists by publishDate. Keep the request bounded to the stored
        // schedule day plus one day on each side (timezone/provider rounding).
        if submission["baseUrl"]
            .as_str()
            .is_some_and(|url| url != client.base_url)
        {
            return Err("Reconnect the Postiz server that received this post.".to_string());
        }
        let start = (scheduled_for - chrono::Duration::days(1)).to_rfc3339();
        let end = (scheduled_for + chrono::Duration::days(2)).to_rfc3339();
        let posts = client.list_posts(&start, &end).await?;
        Ok::<_, String>(posts.into_iter().find(|p| p.id == post_id))
    }
    .await;

    let patch = match result {
        Ok(Some(remote)) => {
            if linking && !(remote.integration_id.is_some()
                && remote.integration_id.as_deref() == submission["account"].as_str()
                && remote.content.as_ref().is_some_and(|value| {
                    submission["contentHash"].as_str() == Some(&publisher::content_hash(value))
                }))
            {
                return Err("That receipt belongs to a different account or post. Check the ID in Postiz.".into());
            }
            let normalized = remote.state.to_ascii_uppercase();
            let mut patch = serde_json::json!({
                "publisherState": remote.state,
                "publisherError": remote.error,
                "publisherPublishDate": remote.publish_date,
                "publisherReleaseUrl": remote.release_url,
                "publisherLastCheckedAt": checked_at,
                "publisherRefreshError": serde_json::Value::Null,
            });
            if linking {
                patch[cards::POST_PUBLISHER_POST_ID_KEY] = serde_json::json!(remote.id);
                patch[cards::POST_PUBLISHER_INTEGRATION_KEY] = submission["account"].clone();
                patch[cards::POST_STATUS_KEY] = serde_json::json!("scheduled");
                patch[cards::POST_LAST_PUBLISH_ERROR_KEY] = serde_json::Value::Null;
            }
            // Keep the calendar's schedule state in sync only for definitive
            // provider outcomes. ERROR remains a receipt state: the retry
            // action would create a second Postiz post, so don't expose it as
            // the local publish_failed/retry state.
            if local_status_for_postiz_state(&normalized) == Some("posted") {
                patch.as_object_mut().expect("literal").insert(
                    cards::POST_STATUS_KEY.to_string(),
                    serde_json::json!("posted"),
                );
            } else if local_status_for_postiz_state(&normalized) == Some("scheduled") {
                patch.as_object_mut().expect("literal").insert(
                    cards::POST_STATUS_KEY.to_string(),
                    serde_json::json!("scheduled"),
                );
            }
            patch
        }
        Ok(None) if linking => return Err("Postiz did not list that ID around the send date. Check the ID and try the lookup again.".into()),
        Err(error) if linking => return Err(error),
        Ok(None) => serde_json::json!({
            "publisherState": "not_found",
            "publisherError": serde_json::Value::Null,
            "publisherLastCheckedAt": checked_at,
            "publisherRefreshError": "Postiz did not return this receipt in the scheduled date range. The calendar entry was left unchanged.",
        }),
        Err(error) => serde_json::json!({
            "publisherLastCheckedAt": checked_at,
            "publisherRefreshError": error,
        }),
    };
    let updated = if linking {
        cards::finish_social_publish(pool, card_id, patch).await?
    } else {
        cards::merge_card_metadata(pool, card_id, patch, true)
            .await?
            .ok_or_else(|| "Post no longer exists.".to_string())?
    };
    events::emit(events::project_changed(project_id, "grow_media"));
    Ok(updated)
}

/// Only states that unambiguously say whether a post remains queued or has
/// published update the local schedule status. Provider errors are retained
/// in the receipt and never mapped to `publish_failed`, whose retry action
/// creates a new provider post.
fn local_status_for_postiz_state(state: &str) -> Option<&'static str> {
    match state {
        "PUBLISHED" => Some("posted"),
        "QUEUE" => Some("scheduled"),
        _ => None,
    }
}

/// A crash or lost response leaves the reservation on disk. No subsequent
/// click or daemon restart can send this card to the provider again.
async fn attempt_publish(
    pool: &Pool<Sqlite>,
    project_id: &str,
    card_id: &str,
    expected: &str,
) -> Result<Card, String> {
    let project = projects::get_project(pool, project_id)
        .await?
        .ok_or_else(|| "project not found".to_string())?;
    let attempted_at = chrono::Utc::now().to_rfc3339();
    let card =
        cards::claim_social_publish(pool, project_id, card_id, expected, &attempted_at).await?;
    let result = publisher::submit_approved(pool, &project, &card).await;
    let patch = publish_attempt_patch(&result, &attempted_at);
    let updated = cards::finish_social_publish(pool, card_id, patch).await?;
    events::emit(events::project_changed(project_id, "grow_media"));
    Ok(updated)
}

/// The metadata patch for one publish attempt's result — pure, so the state
/// transition is unit-tested without a live Postiz account. Success clears
/// any earlier failure (never leaves a stale error sitting next to a
/// `scheduled` status); failure records the error and when it happened, and
/// leaves the publisher-id fields untouched (there is nothing new to record).
fn publish_attempt_patch(
    result: &Result<Option<publisher::PublishIds>, publisher::PublishError>,
    attempted_at: &str,
) -> serde_json::Value {
    match result {
        Ok(published) => {
            let mut patch = serde_json::json!({
                cards::POST_STATUS_KEY: "scheduled",
                cards::POST_LAST_PUBLISH_ERROR_KEY: serde_json::Value::Null,
                cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY: serde_json::Value::Null,
            });
            if let Some(ids) = published {
                let obj = patch.as_object_mut().expect("literal");
                obj.insert(
                    cards::POST_PUBLISHER_POST_ID_KEY.to_string(),
                    serde_json::json!(ids.post_id),
                );
                obj.insert(
                    cards::POST_PUBLISHER_INTEGRATION_KEY.to_string(),
                    serde_json::json!(ids.integration_id),
                );
            }
            patch
        }
        Err(publisher::PublishError::Unconfirmed(e)) => serde_json::json!({
            cards::POST_STATUS_KEY: "publish_unconfirmed",
            cards::POST_RETRY_SAFE_KEY: false,
            cards::POST_LAST_PUBLISH_ERROR_KEY: e,
            cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY: attempted_at,
        }),
        Err(publisher::PublishError::BeforeSubmission(e)) => serde_json::json!({
            cards::POST_STATUS_KEY: "publish_failed",
            cards::POST_RETRY_SAFE_KEY: true,
            cards::POST_LAST_PUBLISH_ERROR_KEY: e,
            cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY: attempted_at,
        }),
    }
}

async fn mark_failed(pool: &Pool<Sqlite>, card_id: &str, error: &str) -> Result<(), String> {
    cards::merge_card_metadata(
        pool,
        card_id,
        serde_json::json!({
            cards::POST_MEDIA_STATUS_KEY: "failed",
            cards::POST_MEDIA_ERROR_KEY: error,
        }),
        true,
    )
    .await?;
    Ok(())
}

async fn run_media_job(pool: &Pool<Sqlite>, project_id: &str, card_id: &str) -> Result<(), String> {
    let card = cards::get_card(pool, card_id)
        .await?
        .ok_or_else(|| format!("Card '{card_id}' not found"))?;
    if card.card_type != "social_post" {
        return Ok(());
    }
    // User-supplied file (inbox route): do not overwrite it with a generated still.
    if card.metadata_json.get("attachment").is_some()
        && card
            .metadata_json
            .get(cards::POST_MEDIA_KEY)
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    {
        cards::merge_card_metadata(
            pool,
            card_id,
            serde_json::json!({ cards::POST_MEDIA_STATUS_KEY: "ready" }),
            true,
        )
        .await?;
        return Ok(());
    }
    if card.metadata_json.get("attachment").is_some() {
        cards::merge_card_metadata(
            pool,
            card_id,
            serde_json::json!({ cards::POST_MEDIA_STATUS_KEY: "ready" }),
            true,
        )
        .await?;
        return Ok(());
    }

    let project = projects::get_project(pool, project_id)
        .await?
        .ok_or_else(|| "project not found".to_string())?;
    let brand = ProjectBrand::from_metadata(&project.metadata_json);
    let format = card
        .metadata_json
        .get(cards::POST_FORMAT_KEY)
        .and_then(|v| v.as_str())
        .unwrap_or("text");

    cards::merge_card_metadata(
        pool,
        card_id,
        serde_json::json!({ cards::POST_MEDIA_STATUS_KEY: "generating" }),
        true,
    )
    .await?;

    let dir = media_dir(project_id, card_id)?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let spec = StillSpec {
        title: card.title.clone(),
        body: card.description.clone(),
        project_name: project.name.clone(),
        brand: brand.clone(),
        format: still::layout_for_post(
            format,
            card.metadata_json
                .get(cards::POST_CHANNEL_KEY)
                .and_then(|value| value.as_str()),
        )
        .to_owned(),
        feedback: card
            .metadata_json
            .get(cards::POST_MEDIA_FEEDBACK_KEY)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    };

    let mflux_started = Instant::now();
    let (still_source, still_path) = match try_mflux_still(&spec, &dir).await {
        Ok(path) => ("mflux", path),
        Err(mflux_err) => {
            tracing::info!(
                target: "permagent::grow_media",
                card = %card_id,
                elapsed_ms = mflux_started.elapsed().as_millis() as u64,
                error = %mflux_err,
                "mflux unavailable; composing a branded still"
            );
            ("compose", compose_still(&spec, &dir)?)
        }
    };

    let mut media = vec![serde_json::json!({
        "kind": "still",
        "file": still_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("still.png"),
        "source": still_source,
        "prompt": still::prompt_for(&spec),
    })];

    let mut media_error: Option<String> = None;
    if format == "reel" {
        match HiggsfieldClient::from_user_secrets() {
            Some(client) => match client.animate_still(&still_path, &spec, &dir).await {
                Ok(video_path) => {
                    media.push(serde_json::json!({
                        "kind": "video",
                        "file": video_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("video.mp4"),
                        "source": "higgsfield",
                    }));
                }
                Err(e) => {
                    media_error = Some(format!("still ready; video failed: {e}"));
                }
            },
            None => {
                media_error = Some(
                    "still ready; Reel video skipped — this user has not connected Higgsfield"
                        .into(),
                );
            }
        }
    }

    let mut patch = serde_json::json!({
        cards::POST_MEDIA_STATUS_KEY: "ready",
        cards::POST_MEDIA_KEY: media,
        cards::POST_BRAND_REV_KEY: brand.updated_at,
    });
    if let Some(err) = media_error {
        patch.as_object_mut().expect("literal").insert(
            cards::POST_MEDIA_ERROR_KEY.to_string(),
            serde_json::json!(err),
        );
    } else {
        patch.as_object_mut().expect("literal").insert(
            cards::POST_MEDIA_ERROR_KEY.to_string(),
            serde_json::Value::Null,
        );
    }
    cards::merge_card_metadata(pool, card_id, patch, true).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::CreateProject;
    use crate::session::spectral_schema::init_spectral_db;

    async fn pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        pool
    }

    #[test]
    fn media_filenames_reject_traversal() {
        assert!(is_safe_media_filename("still.png"));
        assert!(is_safe_media_filename("video.mp4"));
        assert!(!is_safe_media_filename("../secrets.png"));
        assert!(!is_safe_media_filename("/etc/passwd"));
        assert!(!is_safe_media_filename("still.png.bak"));
    }

    #[test]
    fn media_dir_rejects_hostile_ids() {
        assert!(media_dir("..", "x").is_err());
        assert!(media_dir("abc", "foo/bar").is_err());
        assert!(media_dir("proj-1", "card-2").is_ok());
    }

    #[tokio::test]
    async fn enrich_forces_draft_and_picks_a_time() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Example App".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let meta = enrich_new_social_post(
            &pool,
            &project,
            "We shipped search",
            Some("Filter by date."),
            serde_json::json!({ cards::POST_STATUS_KEY: "scheduled" }),
            None,
            None,
            Some("feature"),
        )
        .await
        .unwrap();
        assert_eq!(meta[cards::POST_STATUS_KEY], "draft");
        assert_eq!(meta[cards::POST_HARVEST_KIND_KEY], "feature");
        assert_eq!(meta[cards::POST_MEDIA_STATUS_KEY], "queued");
        let when = meta[cards::POST_SCHEDULED_FOR_KEY].as_str().unwrap();
        chrono::DateTime::parse_from_rfc3339(when).unwrap();
    }

    #[test]
    fn preserve_media_keys_keeps_server_fields() {
        let existing = serde_json::json!({
            "postStatus": "draft",
            "mediaStatus": "ready",
            "media": [{"file": "still.png"}],
            "mediaFeedback": "darker",
        });
        let incoming = serde_json::json!({
            "postStatus": "draft",
            "scheduledFor": "2026-08-21T15:00:00Z",
            "mediaStatus": "queued",
        });
        let out = cards::preserve_media_keys(&existing, incoming);
        assert_eq!(out["mediaStatus"], "ready");
        assert_eq!(out["media"][0]["file"], "still.png");
        assert_eq!(out["mediaFeedback"], "darker");
        assert_eq!(out["scheduledFor"], "2026-08-21T15:00:00Z");
    }

    #[tokio::test]
    async fn retry_keeps_copy_and_stores_feedback() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Example App".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let card = cards::create_card(
            &pool,
            cards::CreateCard {
                project_id: project.id.clone(),
                title: "Keep this hook".into(),
                description: Some("Keep this body.".into()),
                card_type: Some("social_post".into()),
                column_id: None,
                created_by: Some("user".into()),
                metadata_json: Some(serde_json::json!({
                    "postStatus": "draft",
                    "mediaStatus": "ready",
                    "scheduledFor": "2026-08-21T15:00:00Z",
                })),
            },
        )
        .await
        .unwrap();
        let out = retry_media(&pool, &project.id, &card.id, Some("darker, less type"))
            .await
            .unwrap();
        assert_eq!(out.title, "Keep this hook");
        assert_eq!(out.description, "Keep this body.");
        assert_eq!(out.metadata_json["mediaFeedback"], "darker, less type");
        assert_eq!(out.metadata_json["mediaStatus"], "queued");
        assert_ne!(out.metadata_json["postStatus"], "scheduled");
    }

    #[test]
    fn schedule_gate_requires_ready_media_and_a_time() {
        assert!(cards::assert_ready_to_schedule(&serde_json::json!({})).is_err());
        assert!(cards::assert_ready_to_schedule(&serde_json::json!({
            "mediaStatus": "ready"
        }))
        .is_err());
        assert!(cards::assert_ready_to_schedule(&serde_json::json!({
            "mediaStatus": "generating",
            "scheduledFor": "2026-08-20T12:00:00Z"
        }))
        .is_err());
        assert!(cards::assert_ready_to_schedule(&serde_json::json!({
            "mediaStatus": "ready",
            "scheduledFor": "2026-08-20T12:00:00Z"
        }))
        .is_ok());
    }

    // ── Publish-failure state transition (dagK grow-deltas, 2026-09-26) ──────
    //
    // `publish_attempt_patch` is pure (no network, no DB), so the state
    // transition itself — the thing the "Needs attention" filter depends on —
    // is pinned directly rather than through a live Postiz round-trip.

    #[test]
    fn publish_attempt_patch_success_schedules_and_clears_any_prior_failure() {
        let patch = publish_attempt_patch(&Ok(None), "2026-09-26T00:00:00Z");
        assert_eq!(patch[cards::POST_STATUS_KEY], "scheduled");
        assert!(patch[cards::POST_LAST_PUBLISH_ERROR_KEY].is_null());
        assert!(patch[cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY].is_null());
    }

    #[test]
    fn publish_attempt_patch_success_with_ids_carries_them_onto_the_card() {
        let ids = publisher::PublishIds {
            post_id: "post-1".into(),
            integration_id: "int-1".into(),
        };
        let patch = publish_attempt_patch(&Ok(Some(ids)), "2026-09-26T00:00:00Z");
        assert_eq!(patch[cards::POST_STATUS_KEY], "scheduled");
        assert_eq!(patch[cards::POST_PUBLISHER_POST_ID_KEY], "post-1");
        assert_eq!(patch[cards::POST_PUBLISHER_INTEGRATION_KEY], "int-1");
    }

    #[test]
    fn postiz_receipt_state_maps_only_safe_calendar_statuses() {
        assert_eq!(local_status_for_postiz_state("PUBLISHED"), Some("posted"));
        assert_eq!(local_status_for_postiz_state("QUEUE"), Some("scheduled"));
        assert_eq!(local_status_for_postiz_state("ERROR"), None);
        assert_eq!(local_status_for_postiz_state("DRAFT"), None);
        assert_eq!(local_status_for_postiz_state("unknown"), None);
    }

    #[tokio::test]
    async fn still_generation_failure_is_saved_on_the_card_for_calendar_attention() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Example App".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let card = social_post_card(
            &pool,
            &project.id,
            serde_json::json!({ "postStatus": "draft", "mediaStatus": "generating" }),
        )
        .await;

        mark_failed(&pool, &card.id, "local still composer failed")
            .await
            .unwrap();
        let updated = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        assert_eq!(
            updated.metadata_json[cards::POST_MEDIA_STATUS_KEY],
            "failed"
        );
        assert_eq!(
            updated.metadata_json[cards::POST_MEDIA_ERROR_KEY],
            "local still composer failed"
        );
    }

    #[test]
    fn publish_attempt_patch_failure_records_the_error_and_when_it_happened() {
        let patch = publish_attempt_patch(
            &Err(publisher::PublishError::BeforeSubmission(
                "Upload failed".into(),
            )),
            "2026-09-26T00:00:00Z",
        );
        assert_eq!(patch[cards::POST_STATUS_KEY], "publish_failed");
        assert_eq!(patch[cards::POST_LAST_PUBLISH_ERROR_KEY], "Upload failed");
        assert_eq!(
            patch[cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY],
            "2026-09-26T00:00:00Z"
        );
    }

    async fn social_post_card(
        pool: &Pool<Sqlite>,
        project_id: &str,
        metadata: serde_json::Value,
    ) -> Card {
        cards::create_card(
            pool,
            cards::CreateCard {
                project_id: project_id.to_string(),
                title: "Ship day post".into(),
                description: Some("We shipped it.".into()),
                card_type: Some("social_post".into()),
                column_id: None,
                created_by: Some("user".into()),
                metadata_json: Some(metadata),
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn simultaneous_approval_and_stale_edits_cannot_reopen_a_submission() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Calendar".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let draft = serde_json::json!({"postStatus": "draft", "mediaStatus":"ready", "scheduledFor":"2026-12-02T15:00:00Z"});
        let card = social_post_card(&pool, &project.id, draft.clone()).await;
        let claim = || {
            cards::claim_social_publish(
                &pool,
                &project.id,
                &card.id,
                "draft",
                "2026-12-02T14:00:00Z",
            )
        };
        let (first, second) = tokio::join!(claim(), claim());
        assert_ne!(first.is_ok(), second.is_ok());
        let edited = cards::update_card(
            &pool,
            &card.id,
            cards::UpdateCard {
                metadata_json: Some(draft),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            edited.metadata_json[cards::POST_STATUS_KEY],
            "publish_unconfirmed"
        );
        assert!(claim().await.is_err());
        let receipt = serde_json::json!({"postStatus":"scheduled","publisherPostId":"existing-id"});
        cards::finish_social_publish(&pool, &card.id, receipt)
            .await
            .unwrap();
        let late_error =
            serde_json::json!({"postStatus":"publish_unconfirmed","lastPublishError":"timeout"});
        assert!(cards::finish_social_publish(&pool, &card.id, late_error)
            .await
            .is_err());
        let saved = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        assert_eq!(
            saved.metadata_json[cards::POST_PUBLISHER_POST_ID_KEY],
            "existing-id"
        );
    }

    #[tokio::test]
    async fn earlier_failures_without_a_known_outcome_require_review() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Legacy calendar".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let card = social_post_card(
            &pool,
            &project.id,
            serde_json::json!({
                "postStatus":"publish_failed", "mediaStatus":"ready", "lastPublishError":"timeout",
                "scheduledFor":"2026-12-02T15:00:00Z"
            }),
        )
        .await;
        assert!(retry_publish(&pool, &project.id, &card.id)
            .await
            .unwrap_err()
            .contains("Check the scheduled"));
    }

    #[tokio::test]
    async fn retry_publish_refuses_a_card_that_never_failed() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Example App".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let card = social_post_card(
            &pool,
            &project.id,
            serde_json::json!({
                "postStatus": "draft",
                "mediaStatus": "ready",
                "scheduledFor": "2026-08-21T15:00:00Z",
            }),
        )
        .await;
        let err = retry_publish(&pool, &project.id, &card.id)
            .await
            .unwrap_err();
        assert!(
            err.contains("publish_failed") && err.contains("draft"),
            "unexpected: {err}"
        );
    }

    #[tokio::test]
    async fn retry_publish_from_publish_failed_reattempts_and_can_clear_the_error() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Example App".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let card = social_post_card(
            &pool,
            &project.id,
            serde_json::json!({
                "postStatus": "publish_failed",
                "mediaStatus": "ready",
                "scheduledFor": "2026-08-21T15:00:00Z",
                "lastPublishError": "Upload failed",
                "publishRetrySafe": true,
                "lastPublishAttemptAt": "2026-08-21T14:00:00Z",
            }),
        )
        .await;
        // No Postiz key is configured in this test process, so
        // `submit_approved` takes its calendar-only path (`Ok(None)`) rather
        // than making a network call — the same path `approve_post` already
        // exercises for an unconfigured install, and deterministic here.
        let updated = retry_publish(&pool, &project.id, &card.id).await.unwrap();
        assert_eq!(updated.metadata_json[cards::POST_STATUS_KEY], "scheduled");
        assert!(updated.metadata_json[cards::POST_LAST_PUBLISH_ERROR_KEY].is_null());
        assert!(updated.metadata_json[cards::POST_LAST_PUBLISH_ATTEMPT_AT_KEY].is_null());
    }

    #[tokio::test]
    async fn approve_post_still_requires_draft() {
        let pool = pool().await;
        let project = projects::create_project(
            &pool,
            CreateProject {
                name: "Example App".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let card = social_post_card(
            &pool,
            &project.id,
            serde_json::json!({
                "postStatus": "publish_failed",
                "mediaStatus": "ready",
                "scheduledFor": "2026-08-21T15:00:00Z",
            }),
        )
        .await;
        let err = approve_post(&pool, &project.id, &card.id)
            .await
            .unwrap_err();
        assert!(err.contains("draft"), "unexpected: {err}");
    }
}
