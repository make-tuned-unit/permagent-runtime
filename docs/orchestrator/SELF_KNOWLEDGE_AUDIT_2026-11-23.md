# Self-knowledge audit, 2026-11-23

Scope: the descriptors the Permagent agent reads to know what it can do, compared with what the app line `3812e78f0` (`app/dogfood-next-20261119`) actually does. Branch `fix/self-knowledge-audit-20261123`.

## 1. How self-knowledge reaches the agent

Nothing is persisted. There is no table, no file and no cache: the inventory is compiled into the binary and rendered fresh for every model turn.

- **Type.** `FeatureDescriptor { id, display_name, category, what_it_does, why_it_matters, state_source, teaching }` in `crates/goose/src/agents/self_knowledge/mod.rs`. Categories: `Tool`, `Worker`, `Surface`, `Guard`.
- **Four registries.**
  - Tools: derived from `PlatformExtensionDef` (`PlatformExtensionDef::descriptor`, `platform_extensions/mod.rs`). `description` becomes `what_it_does`; `why_it_matters` and `teaching` are non-`Option` fields, so a registry entry without a descriptor does not compile.
  - Workers: `WORKER_DESCRIPTORS`, each a `const` beside its module. Six are gated by a flag (`worker_gate`) and hidden from the brief while off.
  - Surfaces: `SURFACE_DESCRIPTORS`.
  - Guards: `GUARD_DESCRIPTORS`.
- **Into the prompt.** `SelfKnowledgeBuilder::build_parts_with` renders `# Who You Are` into the system prompt (`prompt_manager`, `reply_parts`). The daemon's resident chat gets the **compact** style (default, key `capability_inventory`): one line per tool, worker and surface, made of the name, the state and the *first sentence only* (at most 110 characters). Everything past that sentence reaches the model only through the `describe_capability` tool. A CLI session, a session with declared extensions and the coding coordinator get the **full** style. Guards always render in full. A scoped session (declared extensions) drops workers and surfaces.
- **Fixed prose in the stable half.** `app_navigation.md` (the app map) and `LIVE_STATUS_GUIDE`. Live worker state, briefings and dispatch probes ride in the volatile half after the cache breakpoint.
- **On demand.** `describe_capability` (full prose), `load_feature_lesson` (the `teaching` steps), `usage.rs` (which features the user has engaged; feeds the "learn next" list), `onboarding.rs` and `agents_surface.rs` in `goose-server` (Settings → Agents reads the same registries).
- **What guarded it before this audit.**
  - A new extension without a descriptor: compile error.
  - `tool_descriptions_name_every_callable_tool`: each extension blurb must name every tool it can expose.
  - `descriptor_prose_names_only_real_tools`: no phantom tool names.
  - Hand lists `KNOWN_WORKER_IDS`, `KNOWN_SURFACE_IDS`, `KNOWN_GUARD_IDS`.
  - Worker gate and live-state tests; `every_teaching_step_opens_a_real_catalog_tab`.
- **What nothing guarded.** Prose accuracy; features that are not platform extensions (route modules, app surfaces, phone and Watch); renamed Settings panes; a module that declares an extension and is never registered.

## 2. Findings

Legend for "registered": R = in a registry the brief renders, N = no descriptor. "Accurate": ok, under (claims less than the code does), over (claims what the code no longer does), stale (names something renamed or moved).

| Capability | Descriptor | Reg | Accurate | Problem | Fix |
|---|---|---|---|---|---|
| Meetings: recorder, notes | `dictation/mod.rs:23` | R | stale | Called the control "the Record button"; it is the Meetings control (Start, live panel, All meetings library) | Rewritten; teaching step and `app_navigation.md` updated |
| Meetings: call detection | none | N | under | The agent was never told that calls in in-app browser tabs and the calendar produce an offer, that nothing records until Start, the Never list, the Preferences switch, or that other apps are not detected | Added to the meetings descriptor; `meetings.rs` test pins it |
| Meetings: lossless audio | none | N | under | Kept audio is Apple Lossless at the source rate; not mentioned | Added |
| Meetings: phone as recorder | none | N | under | iPhone Notes tab records a meeting for the hub; not mentioned | Added to meetings and iOS companion |
| Meetings tools | `platform_extensions/mod.rs` (Meetings) | R | ok | Tool list matches (naming guard) | none |
| Grow: suggestions lifecycle | `project_manager.rs:462` | R | under | Described posts and analytics only. Nothing on suggested, started, done, verified, measuring, judged; that any suggestion can be Started (stored `in_progress`) or dismissed but only copy-test suggestions can be Sent, marked Done or Verified, by the owner alone; that analyst cards read "Not yet checked against the source" (`growth_actions.rs:1762`, after merging the app line through `714f5a5eb`) and cannot be sent or verified; that Send is owner-only and the agent cannot Send, Verify or mark Done | Added |
| Grow measurement | `growth/mod.rs:79` | R | ok | Matches the routes | none |
| Devices and pairing | `project_manager.rs:571` | R | under | No statement that only the master token pairs or manages devices (F2), that a device can only rename or revoke itself | Added |
| Watch credential | none | N | under | A phone may mint a voice-only credential for its own Watch (30 days, revocable, accepted only by `/voice`) | Added to devices |
| iOS companion | `project_manager.rs:623` | R | under | "Dictates a note" only; phone also records meetings, talks by voice, has Control (agents, automations, model, features), and carries a Watch app | Rewritten |
| Voice | `config/agent_identity.rs:122` | R | under | No wake phrase, spoken stop, enrolled voiceprint, or the shared current chat session across desktop, Orb, phone and Watch | Added |
| Desktop and computer use | `platform_extensions/mod.rs` (Desktop Control) | R | over | "Clicking and typing are approval-gated like shell": in Auto mode they run unless the user set a per-tool rule | Corrected |
| Permission modes (Auto NeverAllow) | none | N | under | Nothing told the agent about the modes, that a per-tool Never allow holds even in Auto (flow-batch2), or that it cannot loosen its own mode | New guard `permission_modes` (`permission_inspector.rs:17`), using the UI's labels (Automatic, Chat only, Ask every time, Smart approve) and saying the last two are locked in Settings today |
| Browser | `platform_extensions/mod.rs` (Browser) | R | ok | Tools and wake flow match | none |
| Code harness | `project_manager.rs:400` | R | ok | | none |
| Finance, Financier | `finance.rs:1141`, `:1176` | R | ok | Tool lists match the naming guard | Settings pane names fixed |
| People and CRM | `platform_extensions/mod.rs` (People) | R | ok | | none |
| Forecaster | `forecaster.rs:583` | R | ok | | none |
| Librarian | `librarian.rs:28` | R | ok | | none |
| Council | `council/mod.rs:41` | R | stale | Told the user to flip "Settings → Features" (now Agents) | Fixed |
| Decision inbox, inbox tools | `decision_inbox/mod.rs:21`, Decision Inbox extension | R | over | "Nothing destructive or irreversible proceeds without passing through it": in Automatic mode desktop clicks and in-workdir destructive commands run with no Inbox step (found by the Opus review) | Scoped to what actually lands there |
| Schedules and automations | `scheduler.rs:20`, Recipe Author | R | ok | The 15-minute floor and paused-on-create claims match the code | none |
| First-party analytics | `project_manager.rs:537` | R | ok | | none |
| Backups | none (route `/api/backups`, Settings → Privacy & data) | N | under | Snapshots, retention and Back up now were invisible to the agent | New surface `backups` (`backup.rs:36`) |
| World View | `events/mod.rs:27` | R | stale | Described only the old rotunda; the app opens on a compact habitat with places and an agent desk | Rewritten; matches `app_navigation.md` |
| Sessions, Trace, Downloads inbox | `session/mod.rs:64`, `events/mod.rs:44`, `inbox.rs:24`, `catalog.yaml` | R | stale | "A Settings page"; they are the History tab's Sessions, Activity and Downloads segments | Fixed |
| Sovereign controls, Sovereignty guard | `sovereignty/mod.rs:73`, `:105` | R | stale | "Spend section", "Sovereignty section" in Settings; Spend is under History, Sovereignty is Privacy & data | Fixed |
| Settings pane names, everywhere | about 60 references in 26 files | R | stale | Features, Data sources, Search & tools, Sovereignty, Spend, Watcher, Librarian, Dev roots, Voice, Chat panes do not exist | Mapped to Agents, Services, Privacy & data, History → Spend, Preferences, Persona, Autonomy & guardrails |
| Capture (iOS share extension) | none | N | pending | Phone-only; the agent tool arrives in a later gate | Recorded as pending in `PENDING_CAPABILITIES`; the test fails when a descriptor or tool appears |
| Route modules with no descriptor | none | N | gap | `incidents`, `job_health`, `model_review`, `owner`, `tunnel`, `workspaces` | Listed as a capped backlog (`ROUTE_COVERAGE`, at most 6) |

**Rows marked ok** were checked for tool-name completeness by the existing guard and, where the owner named the area, read against the code; Browser, Librarian, Forecaster and People were not compared line by line against behaviour.

**Counts.**
- Missing descriptors added: 2 new (Backups, Permission modes), plus 5 missing facts folded into existing ones (call detection, lossless audio, phone capture, Watch credential, Grow lifecycle).
- Pending, not missing: 1 (Capture).
- Backlog left deliberately undescribed: 6 route modules.
- Inaccurate: 1 over-claim (Desktop approval gating); 13 under-claims or stale descriptors.
- Dead descriptors: none found. Each worker, surface and guard id maps to a module that still exists and the route test checks the mapped ids resolve; whether every described feature still *works* was not exercised here.

## 3. Mechanical guards added

`crates/goose/src/agents/self_knowledge/coverage_tests.rs`:

- `every_extension_declared_in_source_is_registered` scans `platform_extensions/` for `EXTENSION_NAME` constants and requires a registry entry for each.
- `every_hidden_extension_is_described_by_another_descriptor`.
- `descriptor_prose_names_only_settings_panes_that_exist` over every descriptor, lesson step, `app_navigation.md` and the live-status guide, with `settings_pane_list_matches_the_settings_view` tying the pane list to `SettingsView.tsx`.
- `every_daemon_route_module_maps_to_a_descriptor_or_a_reason` reads `goose-server/src/routes/`; a new route file fails until it is mapped. `the_known_undescribed_route_backlog_only_shrinks` caps the backlog.
- `pending_capabilities_have_neither_a_descriptor_nor_a_tool_yet`.
- `the_compact_brief_stays_inside_its_budget`.

## 4. Prompt size

Not measured after the change; the gate run must do it. What is known:

| Measure | Before (`3812e78f0`) | After |
|---|---|---|
| Compact stable brief, unscoped, all flags on | 25,528 bytes, 5,385 o200k tokens (measured) | pending: run `brief_size_report` |
| Full stable brief, unscoped, all flags on | 87,781 bytes, 18,233 tokens (measured) | pending |
| Whole system prefix, unscoped | 92,470 bytes (about 23,118 tokens) | was +3,058 bytes before the review trims (+764 tokens, worst family 23,999 against a 23,400 ceiling); the trims below should recover part of it |
| Scoped (CLI) prefix | about 3,731 tokens; ceiling 3,900 | the guard section is rendered in scoped sessions: the first commit added 619 bytes (about 4,003 tokens worst family, over the ceiling); the guard was then roughly halved. Expect the gate to show whether 3,900 still holds |

Review trims: the permission guard cut to about half; World View, Sovereign controls and Meeting notes deduplicated against the app map and the Sovereignty guard. Ceilings are back to their base values; the hand-computed `family_prompt_size_table` snapshot was dropped. If the gate shows an overrun, raise a ceiling only from the measured number and write the reason beside it.

The compact budget in `coverage_tests.rs` (26,000 bytes, all flags on) is an estimate (25,528 plus about 130), not a measurement; replace it with measured size plus slack.

## 5. Snapshot changes

None are hand-edited now. The gate run (`INSTA_UPDATE=always`) will regenerate and the diff must be reviewed line by line. These will change: `basic`, `one_extension`, `typical_setup`, `all_platform_extensions` (descriptor text for Deliberate, Desktop Control, Data sources, World View, Voice, Devices, iOS companion, Grow, Session history, Execution trace, Meeting notes, Sovereign controls and Decision Inbox; a Backups line; the app-map Projects and Record bullets; the live-status guide; the Sovereignty guard and the new Permission mode guard; `all_platform_extensions` also three Finance tool lines), and `family_prompt_size_table` (unscoped rows, and the scoped rows because guards render in scoped sessions). The four brief snapshots committed on this branch predate the review edits and are stale.

## 6. Gates (all still to run)

Nothing from this branch has passed a gate. Earlier partial run: 220 passed, 1 failed (`family_prompt_size_table`), before the review edits. Still required: the full `cargo test -p permagent --lib` against the 21 known failures; clippy `--no-deps -p permagent --lib` against 176 (the unreviewed run showed 177 with no baseline taken on `3812e78f0`); `brief_size_report`; the `permagent-daemon` tests for `app_catalog` and `onboarding_seed` (including the new corrective-seed test); a YAML parse of `catalog.yaml`.

## 7. Not fixed here

- Six undescribed route modules, now pinned as a set in `KNOWN_ROUTE_GAPS`.
- Capture: describe it in the gate that adds its tool and delete its `PENDING_CAPABILITIES` entry. The pending test matches any tool starting with `capture`, plus guessed names.
- UI copy that over-promises call detection for "apps" (Settings text and the Never list's `app` kind).
- Comment-only leftovers outside the scanned files (`extension_manager.rs:135`, `events/activity.rs:79`, daemon comments).
