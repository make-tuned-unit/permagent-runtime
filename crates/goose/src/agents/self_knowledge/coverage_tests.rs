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

/// The labels of the panes in `SettingsView.tsx`'s `CATEGORIES` block.
fn settings_view_pane_labels() -> Vec<String> {
    let view =
        manifest_dir().join("../../ui/command-center/src/components/settings/SettingsView.tsx");
    let source = std::fs::read_to_string(&view)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", view.display()));
    let (_, block) = source
        .split_once("const CATEGORIES = [")
        .expect("SettingsView.tsx no longer has a CATEGORIES block; update this test");
    let (block, _) = block
        .split_once("\n];")
        .expect("CATEGORIES block is not closed");
    block
        .split("label: '")
        .skip(1)
        .filter_map(|rest| rest.split('\'').next().map(String::from))
        .collect()
}

/// The pane list above is the UI's, not a second opinion: the two sets must be
/// equal, so a pane added to or removed from the UI fails here, and a stray
/// `label:` elsewhere in the file cannot keep a removed pane passing.
#[test]
fn settings_pane_list_matches_the_settings_view() {
    let mut ui = settings_view_pane_labels();
    ui.sort();
    let mut ours: Vec<String> = SETTINGS_PANES.iter().map(|p| p.to_string()).collect();
    ours.sort();
    assert_eq!(
        ours, ui,
        "SETTINGS_PANES differs from the panes in SettingsView.tsx CATEGORIES; a pane was \
         added, renamed or removed, so descriptors naming panes may be stale"
    );
}

/// Pane names that were retired, in any phrasing ("Features row", "the Spend
/// section"). None may appear in prose the agent reads.
const RETIRED_PANE_PHRASES: &[&str] = &[
    "Settings → Features",
    "Features row",
    "Features section",
    "Sovereignty section",
    "Spend section",
    "Autonomy section",
    "Models section",
    "Search & tools",
    "Settings → Data sources",
    "Settings → Watcher",
    "Settings → Librarian",
    "Settings → Dev roots",
    "Settings → Voice",
    "Settings → Chat",
    "Settings → Spend",
    "Settings → Sovereignty",
    "Settings → Sessions",
    "Settings → Activity",
    "Settings → Identity",
];

/// Files whose text reaches the agent as guidance: tool output, tool
/// descriptions, lessons, skills and the navigation catalog.
const AGENT_FACING_SOURCES: &[&str] = &[
    "src/agents/platform_extensions/configure_app.rs",
    "src/agents/platform_extensions/council.rs",
    "src/agents/platform_extensions/finance.rs",
    "src/agents/platform_extensions/public_apis.rs",
    "src/agents/platform_extensions/mod.rs",
    "src/council/mod.rs",
    "src/council/grow.rs",
    "src/public_apis.rs",
    "src/polybot.rs",
    "src/tool_monitor.rs",
    "src/concierge.rs",
    "src/agents/builtin_skills/skills/tour.md",
    "src/agents/builtin_skills/skills/web_search_setup.md",
    "../goose-server/src/app_catalog/catalog.yaml",
    "../goose-server/src/concierge.rs",
];

#[test]
fn no_retired_pane_name_reaches_the_agent_in_any_phrasing() {
    let mut hits = Vec::new();
    let mut check = |owner: &str, text: &str| {
        for phrase in RETIRED_PANE_PHRASES {
            if text.contains(phrase) {
                hits.push(format!("{owner}: {phrase:?}"));
            }
        }
    };
    for (owner, text) in all_self_knowledge_prose() {
        check(&owner, &text);
    }
    for key in crate::agents::platform_extensions::configure_app::WRITABLE_KEYS {
        check(key.key, key.surface);
    }
    for file in AGENT_FACING_SOURCES {
        let path = manifest_dir().join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        check(file, &text);
    }
    assert!(
        hits.is_empty(),
        "retired Settings pane names still reach the agent:\n{}",
        hits.join("\n")
    );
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
    ("device_turn", Err("what a paired phone's reply may carry")),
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
    // The phone's sync endpoints; the agent reads the same rows through the
    // read-only `captures` extension (list_captures, search_captures, get_capture).
    ("captures", Ok("captures")),
    ("integrations", Ok("concierge")),
    (
        "job_health",
        Err("GAP: feeds the daily digest; no descriptor says the digest exists"),
    ),
    ("librarian", Ok("librarian")),
    ("local_inference", Ok("model_manager")),
    (
        "media_events",
        Err("loopback callback for private media milestones"),
    ),
    (
        "media_push",
        Err("paired-device registration and delivery of conversation alerts"),
    ),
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
    (
        "private_media",
        Err("private chat execution is isolated from general agent tools"),
    ),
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

/// The undescribed routes are a visible backlog, not an exemption. The SET is
/// pinned, so describing one and adding another cannot cancel out. The test
/// compares the stems carrying a GAP reason with this list; it does NOT stop a
/// new route being given a "plumbing" reason, which review must catch.
const KNOWN_ROUTE_GAPS: &[&str] = &[
    "incidents",
    "job_health",
    "model_review",
    "owner",
    "tunnel",
    "workspaces",
];

#[test]
fn the_known_undescribed_route_gaps_are_exactly_the_pinned_set() {
    let mut gaps: Vec<&str> = ROUTE_COVERAGE
        .iter()
        .filter(|(_, t)| matches!(t, Err(reason) if reason.starts_with("GAP")))
        .map(|(stem, _)| *stem)
        .collect();
    gaps.sort_unstable();
    let mut pinned = KNOWN_ROUTE_GAPS.to_vec();
    pinned.sort_unstable();
    assert_eq!(
        gaps, pinned,
        "the GAP routes changed. Describing one: delete it from KNOWN_ROUTE_GAPS and map it to \
         a descriptor. A new route needs a descriptor or a plumbing reason, never a new GAP"
    );
}

/// Capabilities that are deliberately not described yet because the agent
/// cannot use them yet. Pending is a decision, not an omission: the entry says
/// what lands and where, and the test fails the moment a descriptor or tool
/// appears for it, so the entry gets removed rather than left to rot.
///
/// Empty now: `capture` was pending until its read-only tool landed
/// (`platform_extensions::captures_tools`, descriptor id `captures`).
const PENDING_CAPABILITIES: &[(&str, &str, &[&str])] = &[];

#[test]
fn pending_capabilities_have_neither_a_descriptor_nor_a_tool_yet() {
    // Real tool names, from the same constructors the naming guard uses; plus
    // the tools the Extension Manager and Summon expose.
    let tools: std::collections::HashSet<String> = super::tests::extension_tool_inventories()
        .into_iter()
        .flat_map(|(_, tools)| tools.into_iter().map(|t| t.name.to_string()))
        .collect();
    assert!(tools.len() > 100, "the tool inventory looks empty");
    for (name, why, markers) in PENDING_CAPABILITIES {
        assert!(!why.is_empty());
        // The planned tool name is not fixed yet, so any tool named for the
        // capability counts, not only the guesses in `markers`.
        assert!(
            !tools.iter().any(|t| t.starts_with(name)),
            "{name}: a tool named for it now exists; describe it and remove the pending entry"
        );
        for marker in *markers {
            assert!(
                find_descriptor(marker).is_none(),
                "{name}: descriptor {marker:?} now exists; remove the pending entry"
            );
            assert!(
                !tools.iter().any(|t| t == marker),
                "{name}: tool {marker:?} now exists; describe it and remove the pending entry"
            );
        }
    }
}

fn all_flags_builder() -> SelfKnowledgeBuilder {
    SelfKnowledgeBuilder {
        agent_display_name: "Aria".to_string(),
        scheduled_job_count: None,
        flags: FeatureFlags {
            playbook_enabled: true,
            concierge_enabled: true,
            strix_enabled: true,
            initiative_enabled: true,
            steward_scan_enabled: true,
            council_enabled: true,
        },
        dispatchable_workers: Vec::new(),
        agent_briefings: None,
        declared_extensions: None,
    }
}

/// The compact brief goes to every desktop chat turn. An earlier QA found
/// 28-42k-token prompts; a descriptor change that grows the always-on brief
/// past this budget has to be a deliberate edit of this number. Same flags as
/// the `brief_size_report` reference (every gated worker visible).
#[test]
fn the_compact_brief_stays_inside_its_budget() {
    let (stable, _) = all_flags_builder().build_parts_with(InventoryStyle::Compact);
    assert!(
        stable.len() <= COMPACT_STABLE_BRIEF_MAX_BYTES,
        "the compact brief is {} bytes, over its {COMPACT_STABLE_BRIEF_MAX_BYTES}-byte budget",
        stable.len()
    );
}

/// Measured 2026-11-24 with `brief_size_report` (all flags on): 25,329 bytes,
/// 5,370 o200k tokens, against 25,528 / 5,385 at `3812e78f0`. Set about 1% above.
const COMPACT_STABLE_BRIEF_MAX_BYTES: usize = 25_600;

/// The desktop chat reads only the first sentence (110 characters at most) of
/// each tool, worker and surface. The facts that must not depend on a
/// `describe_capability` call have to survive that cut, untruncated.
#[test]
fn the_compact_brief_carries_the_facts_that_must_always_be_present() {
    let (stable, _) = all_flags_builder().build_parts_with(InventoryStyle::Compact);
    for needed in [
        // Meetings: opening the control never starts a recording.
        "opening it never starts anything",
        // Devices: who may pair.
        "only the hub's own app can pair or manage them",
        // iOS: the Watch is part of the companion.
        "iPhone and Apple Watch pocket client of the hub",
        // Grow: the owner alone sends, verifies and marks done.
        "only the owner can Send, Verify or mark Done a copy-test suggestion",
        // Guard: the permission mode is rendered in full, not summarised.
        "Never allow holds even in Automatic",
    ] {
        assert!(
            stable.contains(needed),
            "the compact brief lost {needed:?}: it moved past the first sentence or was truncated"
        );
    }
}
