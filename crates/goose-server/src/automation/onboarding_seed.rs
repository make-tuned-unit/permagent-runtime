//! First-run Brain seeding (#298).
//!
//! When onboarding completes, the daemon seeds a small set of welcome /
//! orientation memories into the Brain through the EXISTING `remember_with`
//! write path — no schema migration, and no new public brain-write route (the
//! write happens daemon-internally). Idempotent via a config marker
//! (`onboarding_memories_seeded`); the stable keys also make any re-run
//! harmless. Additive batches use their own marker so already-seeded installs
//! still receive later orientation (the original marker is never reset).
//!
//! Two call sites, both idempotent:
//! - the `/config` upsert handler, the moment `wizard_complete` flips true
//!   (immediate, same-session), and
//! - daemon startup, gated on `wizard_complete` (covers onboarding that
//!   completed before the Brain was ready, or before this feature shipped).

use permagent::agents::platform_extensions::get_global_brain;
use permagent::config::Config;
use spectral::{RememberOpts, Visibility};

/// Config marker set once the welcome memories have been seeded.
const SEED_MARKER_KEY: &str = "onboarding_memories_seeded";
/// Additive orientation (how to use the app). Separate marker so installs that
/// already ran the v1 welcome set still get the map of current surfaces.
const HOW_TO_USE_MARKER: &str = "onboarding_how_to_use_seeded";
/// Corrective batch (2026-11-23): installs that ran onboarding before the Settings
/// panes were renamed hold seed memories saying "Settings → Features", a pane that
/// no longer exists, and `search_memory` recalls them. The keys are stable, so
/// writing the current text under the same key replaces the old content. It only
/// ever REWRITES a memory that still exists and still names a retired pane: a
/// memory the owner forgot stays forgotten (a delete leaves no tombstone, so an
/// unconditional write would bring it back), and one without a retired name is
/// untouched.
const PANE_NAMES_MARKER: &str = "onboarding_pane_names_corrected_20261123";
/// `source` tag recorded on every seeded memory.
const SEED_SOURCE: &str = "permagent.onboarding";
/// Episode every seeded memory is filed under — the first-run seeding itself.
const SEED_EPISODE_ID: &str = "onboarding:first-run";
const HOW_TO_USE_EPISODE_ID: &str = "onboarding:how-to-use";

struct SeedMemory {
    key: &'static str,
    content: &'static str,
}

/// The welcome/orientation memories written on first run.
const SEED_MEMORIES: &[SeedMemory] = &[
    SeedMemory {
        key: "onboarding:welcome",
        content: "Welcome to Permagent. I remember the context of what we work on together — \
                  decisions, the projects that matter to you, and the details in between — so you \
                  don't have to repeat yourself across sessions.",
    },
    SeedMemory {
        key: "onboarding:how-memory-works",
        content: "Permagent's memory (the Brain) captures durable facts and context as you work. \
                  You can ask what I remember, and I draw on it automatically when it's relevant. \
                  It stays on your machine.",
    },
    SeedMemory {
        key: "onboarding:getting-started",
        content: "To get started, tell me what you're working on — or ask for a short tour. \
                  Dashboard is the customizable Home: Decision Inbox proposals wait there for \
                  approve or reject. Projects holds your codebases, Brain is what I remember, \
                  People is who we know, Automate is scheduled work. Optional workers (The Guard, \
                  The Council, Initiative) stay off until you flip them under \
                  Settings → Agents. Mail you want help with can be read in a browser tab you open; \
                  unattended mailbox access is not part of this workflow. I will offer to walk you \
                  through unused features over time.",
    },
];

/// Additive map of the app. Written even when the v1 welcome marker is already
/// set, so existing installs learn the current surfaces without rewriting the
/// original three memories.
const HOW_TO_USE_MEMORIES: &[SeedMemory] = &[SeedMemory {
    key: "onboarding:how-to-use",
    content: "How to use Permagent: talk in chat, or ask for a tour. Dashboard (Home) is a \
                  customizable card layout — Decision Inbox items wait for approve/reject, and \
                  The Council's weekly report lands there once that worker is on. Projects are \
                  your codebases; Brain is durable memory; People is the CRM; Build is the coding \
                  workspace; Automate is scheduled recipes; Grow and Finance are go-to-market and \
                  the Financier ledger. Settings → Agents is where optional workers live \
                  (Initiative, Playbook, Steward git-health, The Guard, The Council) — \
                  they spend API credits and stay off until you flip them. After the first tour I \
                  offer unused features one at a time; say yes and I open the real surface. For \
                  The Council, council_status is the cheap live query; council_convene spends \
                  every seated chat model.",
}];

/// The seed memories that name a Settings pane, re-written under the corrective
/// marker. Built from the live constants so the two cannot drift apart.
const PANE_NAME_CORRECTIONS: &[SeedMemory] = &[
    SeedMemory {
        key: SEED_MEMORIES[2].key,
        content: SEED_MEMORIES[2].content,
    },
    SeedMemory {
        key: HOW_TO_USE_MEMORIES[0].key,
        content: HOW_TO_USE_MEMORIES[0].content,
    },
];

/// Pane names that no longer exist; a seed memory containing one is stale.
const RETIRED_PANE_PHRASES: &[&str] = &[
    "Settings → Features",
    "Settings → Data sources",
    "Settings → Spend",
    "Concierge",
];

/// Whether the corrective batch should rewrite a memory: it exists AND still
/// names a retired pane. `None` (never written, or forgotten) is left alone.
fn needs_pane_correction(existing: Option<&str>) -> bool {
    existing.is_some_and(|content| RETIRED_PANE_PHRASES.iter().any(|p| content.contains(p)))
}

/// The corrective batch: for each memory, read it first and rewrite only when
/// [`needs_pane_correction`]. The marker is set either way once the Brain was
/// readable, so this runs once per install.
async fn correct_stale_pane_names() {
    if marker_set(PANE_NAMES_MARKER) {
        return;
    }
    let Some(brain) = get_global_brain() else {
        return;
    };
    for fix in PANE_NAME_CORRECTIONS {
        let existing = match brain.get_memory_by_key(fix.key).await {
            Ok(found) => found.map(|m| m.content),
            Err(e) => {
                tracing::warn!(
                    "onboarding seed: could not read '{}': {e}; will retry",
                    fix.key
                );
                return;
            }
        };
        if !needs_pane_correction(existing.as_deref()) {
            continue;
        }
        let opts = RememberOpts {
            source: Some(SEED_SOURCE.to_string()),
            visibility: Visibility::Private,
            episode_id: Some(HOW_TO_USE_EPISODE_ID.to_string()),
            ..Default::default()
        };
        if let Err(e) = brain.remember_with(fix.key, fix.content, opts).await {
            tracing::warn!(
                "onboarding seed: failed to correct '{}': {e}; will retry",
                fix.key
            );
            return;
        }
    }
    if let Err(e) = Config::global().set_param(PANE_NAMES_MARKER, true) {
        tracing::warn!(
            "onboarding seed: corrected memories but failed to set {PANE_NAMES_MARKER}: {e}"
        );
    }
}

fn marker_set(key: &str) -> bool {
    Config::global().get_param::<bool>(key).unwrap_or(false)
}

async fn seed_batch(marker_key: &str, episode_id: &str, memories: &[SeedMemory]) {
    if marker_set(marker_key) {
        return;
    }
    let Some(brain) = get_global_brain() else {
        tracing::debug!(
            "onboarding seed: Brain not ready yet ({marker_key}), will retry on next trigger"
        );
        return;
    };

    let mut wrote = 0usize;
    for mem in memories {
        let opts = RememberOpts {
            source: Some(SEED_SOURCE.to_string()),
            visibility: Visibility::Private,
            episode_id: Some(episode_id.to_string()),
            ..Default::default()
        };
        match brain.remember_with(mem.key, mem.content, opts).await {
            Ok(_) => wrote += 1,
            Err(e) => tracing::warn!("onboarding seed: failed to write '{}': {e}", mem.key),
        }
    }

    if wrote == memories.len() {
        if let Err(e) = Config::global().set_param(marker_key, true) {
            tracing::warn!("onboarding seed: wrote memories but failed to set {marker_key}: {e}");
        }
        tracing::info!("onboarding seed: seeded {wrote} memories into the Brain ({marker_key})");
    } else {
        tracing::warn!(
            "onboarding seed: wrote {}/{} memories for {marker_key}; leaving marker unset to retry",
            wrote,
            memories.len()
        );
    }
}

/// Seed welcome/orientation memories into the Brain, at most once per batch.
///
/// No-ops a batch if already seeded or if the Brain isn't ready yet — in the
/// latter case the marker is left unset so the next call (startup or a later
/// trigger) retries rather than silently skipping. Callers are responsible for
/// only invoking this once onboarding is complete.
pub async fn seed_onboarding_memories() {
    seed_batch(SEED_MARKER_KEY, SEED_EPISODE_ID, SEED_MEMORIES).await;
    seed_batch(
        HOW_TO_USE_MARKER,
        HOW_TO_USE_EPISODE_ID,
        HOW_TO_USE_MEMORIES,
    )
    .await;
    correct_stale_pane_names().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_batch(memories: &[SeedMemory]) {
        assert!(!memories.is_empty(), "must seed at least one memory");
        let keys: Vec<&str> = memories.iter().map(|m| m.key).collect();
        let mut deduped = keys.clone();
        deduped.sort_unstable();
        deduped.dedup();
        assert_eq!(deduped.len(), keys.len(), "seed keys must be unique");
        for m in memories {
            assert!(m.key.starts_with("onboarding:"), "seed keys are namespaced");
            assert!(!m.content.trim().is_empty(), "seed content is non-empty");
        }
    }

    #[test]
    fn seed_memories_present_unique_and_namespaced() {
        assert_batch(SEED_MEMORIES);
        assert_batch(HOW_TO_USE_MEMORIES);
        let mut all: Vec<&str> = SEED_MEMORIES
            .iter()
            .chain(HOW_TO_USE_MEMORIES.iter())
            .map(|m| m.key)
            .collect();
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n, "v1 and additive keys must not collide");
        let how = HOW_TO_USE_MEMORIES
            .iter()
            .find(|m| m.key == "onboarding:how-to-use")
            .unwrap();
        assert!(how.content.contains("Decision Inbox"));
        assert!(how.content.contains("The Council"));
        assert!(how.content.contains("council_status"));
        assert!(how.content.contains("Settings → Agents"));
    }

    /// Installs that already ran onboarding keep their old seed memories, because
    /// the original markers never reset. The corrective batch must therefore use
    /// its own marker, re-write the SAME keys (so the content is replaced, not
    /// duplicated), and carry no retired pane name.
    #[test]
    fn pane_name_corrections_replace_the_old_seed_under_a_new_marker() {
        assert_batch(PANE_NAME_CORRECTIONS);
        assert_ne!(PANE_NAMES_MARKER, SEED_MARKER_KEY);
        assert_ne!(PANE_NAMES_MARKER, HOW_TO_USE_MARKER);
        for fix in PANE_NAME_CORRECTIONS {
            assert!(
                SEED_MEMORIES
                    .iter()
                    .chain(HOW_TO_USE_MEMORIES.iter())
                    .any(|m| m.key == fix.key && m.content == fix.content),
                "{} is not the live seed text under its own key",
                fix.key
            );
        }
        for m in SEED_MEMORIES.iter().chain(HOW_TO_USE_MEMORIES.iter()) {
            for retired in RETIRED_PANE_PHRASES {
                assert!(!m.content.contains(retired), "{} names {retired}", m.key);
            }
        }
    }

    #[test]
    fn a_forgotten_seed_memory_stays_forgotten() {
        // The owner deleted it: nothing to read, so nothing is written back.
        assert!(!needs_pane_correction(None));
    }

    #[test]
    fn an_existing_memory_naming_a_retired_pane_is_corrected() {
        assert!(needs_pane_correction(Some(
            "Optional workers stay off until you flip them under Settings → Features."
        )));
        assert!(needs_pane_correction(Some("see Settings → Data sources")));
    }

    #[test]
    fn an_existing_memory_without_a_retired_pane_is_untouched() {
        assert!(!needs_pane_correction(Some(
            "Optional workers stay off until you flip them under Settings → Agents."
        )));
        // The owner's own edit of the content is never overwritten either.
        assert!(!needs_pane_correction(Some("my own note about onboarding")));
    }
}
