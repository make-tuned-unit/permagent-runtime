//! Mechanical coverage guards for the self-knowledge registry (2026-11-23 audit).
//!
//! The descriptor contract already makes a platform extension without a
//! descriptor a compile error, and `tool_descriptions_name_every_callable_tool`
//! holds each extension blurb to its real tool list. What neither can see is
//! drift in the things the registry does NOT enumerate: an extension module
//! that was never registered, a route module for a feature nobody described, a
//! descriptor that sends the user to a Settings pane that was renamed, or a
//! capability that is deliberately not built yet. Each test below reads the
//! source tree (or a registry) and fails the moment a new thing appears
//! without a decision, so the answer is never "nobody noticed".

use super::*;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Every platform extension a module declares (`pub static EXTENSION_NAME`)
/// must be registered, or the agent has no descriptor for it and the module is
/// dead code. Reads the source, so a module added tomorrow is held to it too.
#[test]
fn every_extension_declared_in_source_is_registered() {
    let mut files = Vec::new();
    rust_files(
        &manifest_dir().join("src/agents/platform_extensions"),
        &mut files,
    );
    let registered: std::collections::HashSet<&str> =
        PLATFORM_EXTENSIONS.values().map(|d| d.name).collect();
    let mut declared = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for line in text.lines() {
            let line = line.trim_start();
            let is_decl = (line.starts_with("pub static EXTENSION_NAME")
                || line.starts_with("pub const EXTENSION_NAME"))
                && line.contains("&str = \"");
            if !is_decl {
                continue;
            }
            let name = line.split('"').nth(1).unwrap();
            declared.push((name.to_string(), file.clone()));
        }
    }
    assert!(
        declared.len() >= 30,
        "found only {} extension declarations; the scan is broken",
        declared.len()
    );
    for (name, file) in declared {
        // `code_execution` is registered only with the `code-mode` feature.
        if name == "code_execution" && !cfg!(feature = "code-mode") {
            continue;
        }
        assert!(
            registered.contains(name.as_str()),
            "{} declares extension {name:?} but PLATFORM_EXTENSIONS has no entry for it, so \
             the agent has no descriptor for it",
            file.display()
        );
    }
}

/// Extensions hidden from the Tools list are described somewhere else. Each one
/// must name the worker or surface descriptor that carries it, and that
/// descriptor must exist.
const HIDDEN_EXTENSION_DESCRIBED_BY: &[(&str, &str)] = &[("steward", "git_steward")];

#[test]
fn every_hidden_extension_is_described_by_another_descriptor() {
    for def in PLATFORM_EXTENSIONS.values().filter(|d| d.hidden) {
        let entry = HIDDEN_EXTENSION_DESCRIBED_BY
            .iter()
            .find(|(name, _)| *name == def.name);
        let (_, by) = entry.unwrap_or_else(|| {
            panic!(
                "extension {:?} is hidden from the Tools list but no other descriptor carries \
                 it; add it to HIDDEN_EXTENSION_DESCRIBED_BY with the descriptor that does",
                def.name
            )
        });
        let owner = find_descriptor(by).unwrap_or_else(|| {
            panic!(
                "{:?} is described by {by:?}, which does not exist",
                def.name
            )
        });
        assert_ne!(
            owner.category,
            FeatureCategory::Tool,
            "{by:?} must be a worker or surface, not another tool"
        );
    }
    for (name, _) in HIDDEN_EXTENSION_DESCRIBED_BY {
        assert!(
            PLATFORM_EXTENSIONS
                .values()
                .any(|d| d.name == *name && d.hidden),
            "{name:?} is listed as hidden but no longer is; remove it from the table"
        );
    }
}

/// The Settings panes the user can open (`SettingsView.tsx` PANES). A
/// descriptor that sends the user to `Settings → <something else>` sends them to
/// a pane that is not there: Features, Data sources, Search & tools, Sovereignty
/// and Spend all existed once.
const SETTINGS_PANES: &[&str] = &[
    "Persona",
    "Preferences",
    "Agents",
    "Memory",
    "Autonomy & guardrails",
    "Tools",
    "Models",
    "API keys",
    "Devices",
    "Services",
    "Appearance",
    "Shortcuts",
    "Privacy & data",
];

/// macOS's own Settings, which some prose names for permission steps.
const OS_SETTINGS_PANES: &[&str] = &["Privacy & Security"];

/// Every `Settings → X` in `text` whose `X` is not a real pane.
fn unknown_settings_panes(text: &str) -> Vec<String> {
    let mut bad = Vec::new();
    for part in text.split("Settings → ").skip(1) {
        let known = SETTINGS_PANES
            .iter()
            .chain(OS_SETTINGS_PANES)
            .any(|pane| part.starts_with(pane));
        if !known {
            bad.push(part.chars().take(24).collect::<String>());
        }
    }
    bad
}

/// All the prose the agent can read about itself: descriptors, lesson steps,
/// the app map and the live-status guide.
fn all_self_knowledge_prose() -> Vec<(String, String)> {
    let mut prose: Vec<(String, String)> = inventory_descriptors(FeatureFlags {
        playbook_enabled: true,
        concierge_enabled: true,
        strix_enabled: true,
        initiative_enabled: true,
        steward_scan_enabled: true,
        council_enabled: true,
    })
    .into_iter()
    .map(|d| {
        let steps: Vec<String> = d.teaching.iter().map(|s| s.body.to_string()).collect();
        (
            d.id.to_string(),
            format!(
                "{} {} {}",
                d.what_it_does,
                d.why_it_matters,
                steps.join(" ")
            ),
        )
    })
    .collect();
    prose.push((
        "app_navigation.md".to_string(),
        include_str!("app_navigation.md").to_string(),
    ));
    prose.push((
        "LIVE_STATUS_GUIDE".to_string(),
        LIVE_STATUS_GUIDE.to_string(),
    ));
    prose
}

#[test]
fn descriptor_prose_names_only_settings_panes_that_exist() {
    let mut gaps = Vec::new();
    for (owner, text) in all_self_knowledge_prose() {
        for bad in unknown_settings_panes(&text) {
            gaps.push(format!("{owner}: \"Settings → {bad}…\""));
        }
    }
    assert!(
        gaps.is_empty(),
        "descriptor prose names a Settings pane that is not in SETTINGS_PANES:\n{}",
        gaps.join("\n")
    );
}

/// The pane list above is the UI's, not a second opinion: every pane must be a
/// `label` in `SettingsView.tsx`. Skipped when the UI source is not checked out.
#[test]
fn settings_pane_list_matches_the_settings_view() {
    let view =
        manifest_dir().join("../../ui/command-center/src/components/settings/SettingsView.tsx");
    let Ok(source) = std::fs::read_to_string(&view) else {
        return;
    };
    for pane in SETTINGS_PANES {
        assert!(
            source.contains(&format!("label: '{pane}'")),
            "SETTINGS_PANES lists {pane:?} but SettingsView.tsx has no pane labelled that; \
             a pane was renamed or removed, so every descriptor naming it is stale"
        );
    }
}

#[test]
fn the_pane_checker_has_teeth() {
    assert!(unknown_settings_panes("flip it in Settings → Features").len() == 1);
    assert!(unknown_settings_panes("under Settings → Services, then Settings → Agents").is_empty());
    assert!(unknown_settings_panes("Settings → Privacy & Security → Accessibility").is_empty());
}

/// What each daemon route module is about: a descriptor id (a tool, worker,
/// surface or guard), or `None` with the reason it needs no descriptor. A new
/// file in `routes/` fails the test until someone decides which.
const ROUTE_COVERAGE: &[(&str, Result<&str, &str>)] = &[
    ("action_required", Ok("decision_inbox")),
    ("activity", Ok("timeline")),
    ("agent", Err("session and reply plumbing for chat")),
    ("agents", Ok("agents")),
    ("agents_surface", Ok("agents")),
    ("analytics_attribution", Ok("first_party_analytics")),
    ("analytics_behaviour", Ok("first_party_analytics")),
    ("analytics_classify", Ok("first_party_analytics")),
    ("analytics_funnel", Ok("first_party_analytics")),
    ("analytics_verify", Ok("first_party_analytics")),
    ("attachments", Err("file upload plumbing for chat")),
    ("backup", Ok("backups")),
    ("brain", Ok("brain")),
    ("browser_act", Ok("browser")),
    ("browser_content", Ok("browser")),
    ("browser_state", Ok("browser")),
    ("cards", Ok("projectmanager")),
    (
        "coding_session",
        Err("feeds the Brain; recalled with search_memory"),
    ),
    ("config_management", Err("config read/write plumbing")),
    ("council", Ok("council")),
    ("dashboard", Ok("dashboard")),
    ("dashboard_cards", Ok("dashboard")),
    ("decisions", Ok("decision_inbox")),
    ("desktop_control", Ok("desktop")),
    ("dev_roots", Ok("configure")),
    ("devices", Ok("devices")),
    ("dictation", Ok("voice")),
    ("dictation_status", Ok("meeting_dictation")),
    ("errors", Err("error type")),
    ("events", Ok("trace")),
    ("features", Ok("agents")),
    ("finance", Ok("finance_tab")),
    ("findings", Ok("strix")),
    ("first_party_analytics", Ok("first_party_analytics")),
    ("gateway", Ok("telegram_gateway")),
    ("governance", Ok("governance")),
    ("grow", Ok("grow")),
    ("grow_analytics", Ok("grow")),
    ("grow_media", Ok("grow")),
    ("growth_actions", Ok("grow")),
    ("growth_evidence", Ok("grow")),
    ("growth_source", Ok("grow")),
    ("growth_verify", Ok("grow")),
    ("guard", Ok("strix")),
    ("henry_status", Err("status line plumbing")),
    ("identity", Ok("persona")),
    ("inbox", Ok("downloads_inbox")),
    (
        "incidents",
        Err("GAP: incident triage has no descriptor; workers file them, the user resolves them"),
    ),
    ("integrations", Ok("concierge")),
    (
        "job_health",
        Err("GAP: feeds the daily digest; no descriptor says the digest exists"),
    ),
    ("librarian", Ok("librarian")),
    ("local_inference", Ok("model_manager")),
    ("meetings", Ok("meeting_dictation")),
    ("model_discovery", Ok("model_manager")),
    (
        "model_review",
        Err("GAP: the Model Review ledger is read-only and undescribed"),
    ),
    ("ollama", Ok("model_manager")),
    ("onboarding", Ok("onboarding_coach")),
    (
        "owner",
        Err("GAP: owner identity (who the user is) has no descriptor"),
    ),
    ("packs", Ok("cost_optimizer")),
    ("people", Ok("people")),
    ("program", Err("declarative program DAG hand-off, internal")),
    ("project_stack_detection", Ok("projects")),
    ("projects", Ok("projects")),
    ("prompts", Err("prompt template plumbing")),
    ("public_apis", Ok("public_apis")),
    ("reader", Ok("reader")),
    ("recipe", Ok("recipe_author")),
    ("recipe_utils", Err("recipe parsing helpers")),
    ("relationship_strength", Ok("people")),
    ("reply", Err("chat reply plumbing")),
    ("runs", Ok("run_roster")),
    ("sampling", Err("MCP sampling plumbing")),
    ("schedule", Ok("scheduler")),
    ("security", Ok("sovereignty_guard")),
    ("session", Ok("sessions")),
    ("session_events", Err("session event stream plumbing")),
    ("setup", Err("first-run setup wizard plumbing")),
    ("skills", Ok("skills_library")),
    ("sse_token", Err("auth plumbing")),
    ("status", Err("health endpoint")),
    ("storage", Ok("storage_health")),
    ("telemetry", Err("telemetry plumbing")),
    ("terminal_supervision", Ok("harness_watch")),
    (
        "tunnel",
        Err("GAP: remote tunnel routes; unreviewed whether the app still offers them"),
    ),
    ("utils", Err("helpers")),
    ("version", Err("version endpoint")),
    ("voice", Ok("voice")),
    ("voice_home", Ok("voice")),
    ("workers", Ok("agents")),
    (
        "workspaces",
        Err("GAP: Command Center workspace layouts have no descriptor"),
    ),
    ("world", Ok("world_view")),
];

#[test]
fn every_daemon_route_module_maps_to_a_descriptor_or_a_reason() {
    let dir = manifest_dir().join("../goose-server/src/routes");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        // The daemon crate is not checked out next to this one.
        return;
    };
    let mut stems: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            // A route module is a `name.rs` file or a `name/` directory with a `mod.rs`.
            if path.is_dir() {
                return path
                    .join("mod.rs")
                    .exists()
                    .then(|| path.file_name()?.to_str().map(String::from))?;
            }
            (path.extension()? == "rs").then(|| path.file_stem()?.to_str().map(String::from))?
        })
        .filter(|stem| stem != "mod")
        .collect();
    stems.sort();
    assert!(stems.len() > 60, "found only {} route modules", stems.len());
    for stem in &stems {
        assert!(
            ROUTE_COVERAGE.iter().any(|(s, _)| s == stem),
            "routes/{stem}.rs has no entry in ROUTE_COVERAGE: name the descriptor id that \
             describes it to the agent, or the reason it needs none"
        );
    }
    for (stem, _) in ROUTE_COVERAGE {
        assert!(
            stems.iter().any(|s| s == stem),
            "ROUTE_COVERAGE lists routes/{stem}.rs, which no longer exists"
        );
    }
    for (stem, target) in ROUTE_COVERAGE {
        if let Ok(id) = target {
            assert!(
                find_descriptor(id).is_some(),
                "routes/{stem}.rs maps to descriptor {id:?}, which is not registered"
            );
        }
    }
}

/// The undescribed routes are a visible backlog, not an exemption: the count
/// may only go down. Describe one, then lower the number.
#[test]
fn the_known_undescribed_route_backlog_only_shrinks() {
    let gaps = ROUTE_COVERAGE
        .iter()
        .filter(|(_, t)| matches!(t, Err(reason) if reason.starts_with("GAP")))
        .count();
    assert!(
        gaps <= 6,
        "{gaps} route modules are marked GAP; the audit left 6. Describe one rather than add one"
    );
}

/// Capabilities that are deliberately not described yet because the agent
/// cannot use them yet. Pending is a decision, not an omission: the entry says
/// what lands and where, and the test fails the moment a descriptor or tool
/// appears for it, so the entry gets removed rather than left to rot.
const PENDING_CAPABILITIES: &[(&str, &str, &[&str])] = &[(
    "capture",
    "iOS share extension (phone-only so far); its agent tool comes in a later gate",
    &["capture", "capture_item", "capture_to_project"],
)];

#[test]
fn pending_capabilities_have_neither_a_descriptor_nor_a_tool_yet() {
    // Every callable tool is named in its extension's description (the naming
    // guard enforces it), so the descriptions are the tool list.
    let named: std::collections::HashSet<String> = PLATFORM_EXTENSIONS
        .values()
        .flat_map(|d| {
            d.description
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|t| !t.is_empty())
                .map(str::to_ascii_lowercase)
                .collect::<Vec<_>>()
        })
        .collect();
    for (name, why, markers) in PENDING_CAPABILITIES {
        assert!(!why.is_empty());
        for marker in *markers {
            assert!(
                find_descriptor(marker).is_none(),
                "{name}: descriptor {marker:?} now exists; remove the pending entry"
            );
            assert!(
                !named.contains(*marker),
                "{name}: an extension now names tool {marker:?}; describe it and remove the \
                 pending entry"
            );
        }
    }
}

/// The compact brief goes to every desktop chat turn. An earlier QA found
/// 28-42k-token prompts; a descriptor change that grows the always-on brief
/// past this budget has to be a deliberate edit of this number.
#[test]
fn the_compact_brief_stays_inside_its_budget() {
    let (stable, _) = SelfKnowledgeBuilder {
        agent_display_name: "Aria".to_string(),
        scheduled_job_count: None,
        flags: FeatureFlags::default(),
        dispatchable_workers: Vec::new(),
        agent_briefings: None,
        declared_extensions: None,
    }
    .build_parts_with(InventoryStyle::Compact);
    assert!(
        stable.len() <= COMPACT_STABLE_BRIEF_MAX_BYTES,
        "the compact brief is {} bytes, over its {COMPACT_STABLE_BRIEF_MAX_BYTES}-byte budget",
        stable.len()
    );
}

/// Measured on 2026-11-23 after the audit, rounded up; see the audit document.
const COMPACT_STABLE_BRIEF_MAX_BYTES: usize = 27_000;
