# Guard automatic local repair: evidence and limits

## Scope

This review covers the active source in the `dogfood-20261201` worktree. No
new signed, installed, or published build was made. Guard's trigger feeds only
fresh scan findings to `security_autopatch::pitch`
([`strix.rs`](../../../crates/goose-server/src/strix.rs:1120)). The repair
goal is dispatched through the existing project arbiter, then the gate runner
checks the worker's branch. Passing checks create a tier-2 owner decision;
the worker does not merge or push
([server pipeline](../../../crates/goose-server/src/security_autopatch.rs:342),
[gate policy](../../../crates/goose/src/security_autopatch.rs:470)).

Duplicate pitches are serialized per project and recover an inserted goal if
the state/ledger write was interrupted. A fresh metadata read authorizes each
finding; a missing project or read error now fails closed instead of falling
back to the stale scan object. The unit regression also checks that a stale
`Project` snapshot cannot override a live `security_autopatch.enabled=false`
setting ([recovery and settings tests](../../../crates/goose-server/src/security_autopatch.rs:1154)).

## Passive intake boundary

The candidate now has a passive import route:
`POST /api/projects/{project_id}/guard/import-sarif`. Normal bearer middleware
admits the request, then the handler requires the master owner principal (a
paired-device token gets 403). It accepts at most 512 KiB of SARIF 2.1.0 and 50
results. Only short source names, recognized advisory identifiers, severity,
and an existing local dependency/configuration manifest path survive parsing;
message/help/remediation strings are discarded. Paths must be relative,
whitelisted manifest names, present locally, and canonicalize under the
selected project's root. It starts no scanner, fetches no content, and does not
interpret report text as instructions.

Imported findings carry `local-sarif:<tool>` provenance. Finding/ledger identity
includes that source, so repeat imports from the same tool deduplicate while a
different tool remains a separate source. Persistence is additive: omissions
from a partial report cannot mark older findings fixed or not-seen. Fresh
active matches are re-pitched on repeat imports, recovering an interruption
after persistence but before goal creation and re-evaluating severity changes.
Dismissed/closed rows remain stored and are excluded from re-pitch. Eligible
findings feed the existing `pitch` policy, which rereads current project
settings and enforces `enabled`, `excluded`, severity, ledger, project lock,
and normal dispatch limits. Disabled-project opt-out remains covered.

The imported task uses a fixed defensive dependency/configuration template with
only validated IDs, severity, and local manifest path. The ordinary local test
and independent-review checks still apply. Imported advisories skip Strix's
active recheck; its gate stays visibly `Missing` with an unconfirmed warning.
Only a namespaced static import may reach the owner decision with that one gate
pending, and the decision explicitly says the advisory remains unconfirmed.
The ship action still uses the normal tier-2 owner decision and independent
native review before any landing. This is a local import/repair seam, not an
automated advisory verifier. There is no scheduled CI watcher or remote CI
webhook. Owners can import a selected report once, or opt into watching one
fixed local report per project. The fixed source defaults off and is
configured from the native owner desktop panel with a project-relative
`.sarif`/`.json` path. Owner-only source GET/POST routes require the master
credential; paired devices cannot read, set, or clear the path. The source is
stored in a dedicated SQLite table, separate from project metadata paired
clients may edit, and bound to the canonical project root selected at setup.
Generic project metadata edits cannot redirect it. If a device changes the
project root, the source pauses until the owner reconfigures it.

The daemon checks configured sources at startup and every five minutes. Source
setup imports the current file immediately in the current source tree; repeat
polls skip unchanged report/policy digests and do not rewrite finding activity.
A changed report or repair policy, previous error, or daemon restart retries
through the additive import/repair path. Missing and unreadable reports surface
an actionable owner status, and restoring/reconfiguring clears it. The path is
limited to one existing local report under the project root, at most 512 KiB,
with at most 50 SARIF results. The routine never launches a scanner, fetches a
report reference, or runs report text as instructions.

The sandboxed localhost HTTP fixture ran against candidate daemon SHA-256
`8c8b4adea52ef10e347b1d7e4e32b5c3306ec9a58e7bb83714c89e9cfcce04ad`, with
Strix disabled and external network denied. It verified master-only import and
source management; paired-device read/set/clear all returned 403; paired-device
generic metadata/root PATCH remained available but could not redirect or
clear the source; the changed root paused polling and remained mismatched
across restart. The fixture also checked report confinement, discarded report
instructions, same-source repeat dedup, severity promotion, different-tool
source isolation, project opt-out, actionable `report-unavailable` status and
recovery, startup ingestion of a changed watched file, and restart idempotence
(unchanged file left `last_seen_at` unchanged). The final disposable profile
retained 4 findings and 4 goals across restart. No scanner ran, no external
target was contacted, and no user data was used. The owner configuration response reported the actual
import and queued-goal counts immediately. The separate startup poll also
found a changed report and queued its goal.
[Local HTTP fixture runner](guard-import-http-fixture.py) · [Candidate HTTP
receipt](guard-import-http-receipt.json)

## Overnight worker leg audit

The earlier passive-watch fixture proved local report polling, finding persistence, severity promotion, deduplication, and goal creation. Its project had `roadmap_paused`, so it did **not** prove unattended worker dispatch. This is a deliberate pause in that fixture, not evidence that the normal unpaused route is broken.

The source path is wired for automatic dispatch. Passive import calls `security_autopatch::pitch`; after writing the goal it nudges the shared project arbiter. The serving daemon installs the dispatcher hook. The arbiter still refuses a paused roadmap, a terminal spend stop, non-Ready goals, or work beyond the security-fix limits (one per project and two globally by default). If any such condition keeps the goal Ready, the security-fix tick nudges again once a minute. After 30 minutes it files an owner briefing describing either the pause or the unavailable coding agent. A worker taking longer than four hours gets a stuck briefing.

I found no reusable deterministic coding-agent child fixture in the available local artifacts. The test `temporary_git_fixture_runs_real_tests_and_records_durable_ship_review` creates a synthetic arithmetic repository, then writes synthetic author/reviewer dispatch evidence directly onto the goal before invoking the real gate runner. Its test command, base-versus-branch regression, diff accounting, branch alias, and owner decision checks are real; the coding-agent dispatch and author/reviewer runs are not. The manual fixture logs likewise record the test outputs, not an actual dispatched child. I did not invoke a configured external coding agent or spend provider budget. Therefore no receipt from this audit claims a true overnight worker run.

For an owner to use the passive route overnight, the owner desktop must configure one existing project-relative SARIF/JSON report and leave that source enabled; the report must reference a supported local manifest. The project must retain a usable root and be unpaused, security-fix automation must remain enabled and the finding meet its configured severity threshold, the daemon must be running, and a coding agent must be able to start within the normal budget and concurrency limits. This route only watches a file; it does not run a scanner or fetch CI output. A completed static-advisory repair still cannot be auto-shipped: local tests, a regression that fails on the base, a surgical diff, and independent review must pass before a tier-2 `Ship security fix?` decision appears. Its decision explicitly states that no scanner rechecked the imported advisory and that it remains unconfirmed; owner approval is followed by the usual independent landing review.

In the morning, the Guard Overview remains the place to inspect the imported finding and watched-file errors. The repair goal and its progress live on the project Roadmap; any ship decision appears in the Decision Inbox. A goal that has waited 30 minutes or run for four hours produces a Guard briefing, and a failed gate/retry produces a stopped briefing while leaving the finding open. A correctly configured passive local file watch does not run the scanner; this branch's synthetic fixtures do not establish a current-owner watcher configuration or a successful overnight worker run.

### Isolated unpaused / unavailable-worker check

The disposable fixed-source exercise used a fresh profile and unpaused local Git project, a synthetic local SARIF result, `strix_enabled=false`, global sovereign mode, a loopback-only sandbox, no inherited provider environment, and a PATH containing no Claude Code or Codex executable. On candidate SHA-256 `8c8b4adea52ef10e347b1d7e4e32b5c3306ec9a58e7bb83714c89e9cfcce04ad`, the source produced exactly one Ready goal. Missing workers left it Ready without consuming an attempt or creating a goal-attempt row, worker session/run id, or Git worktree. This confirms the normal unpaused path does not silently mark work as running when no eligible coding CLI can start.

After advancing only the synthetic goal's `security_fix.stage_at` to exercise its overdue wait handling, the normal Guard tick set `security_fix.notified=true`. The expected owner briefing could not be written: the fresh database lacked `agent_briefings`, and the candidate log recorded `Failed to file briefing from strix: ... no such table: agent_briefings`. `GET /api/henry/status` still returned 200 but an empty briefing list, because its read helper degrades the schema error to no rows. The read-only local evidence is [pre-fix receipt](guard-unpaused-unavailable-worker-prefixed-failure.json); the reproducible runner is [unavailable-worker fixture](guard-unpaused-unavailable-worker-fixture.py).

The fresh profile omitted `agent_briefings` from `spectral_schema::init_spectral_db`. The fix applies the idempotent briefing schema there so direct fresh-init callers and the daemon cold-start path agree. A cold-profile regression initializes through `SessionStorage::new`, writes with `briefings::file_briefing`, and reads through `briefings::try_unacknowledged`. Guard now marks waiting/stuck/stopped notices delivered only after a durable briefing exists. Stable per-goal/event IDs make retries idempotent without suppressing same-title findings on other cards. If state persistence fails after filing, a later tick recognizes the same event and retries the state write. The red-to-green local HTTP check passed against shipping daemon SHA-256 `f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a`: the repaired profile had its briefing table, notification state became durable, and `/api/henry/status` returned the actionable wait briefing. The same no-worker goal stayed Ready without attempts, sessions, runs, or a branch worktree. [pre-fix failure receipt](guard-unpaused-unavailable-worker-prefixed-failure.json) · [post-fix success receipt](guard-unpaused-unavailable-worker-postfix.json) · [local fixture](guard-unpaused-unavailable-worker-fixture.py)

### Bounded local Qwen coding-agent attempt

The real installed Claude Code worker was pointed at the local Ollama model `qwen2.5-coder:7b` through a loopback-only native `/api/chat` adapter. The adapter preserved the worker’s system/task content and Read/Write tool schemas, used a per-request 16,384-token context, and restricted all model file operations to the disposable synthetic project. The fixture used a committed local wheelhouse with benign versions 1.0 and 1.1, and asked for a functional dependency-pin change and regression test; package resolution was offline. No scanner, external provider, user repository, credential, or publication was involved.

The adapter initially rejected Claude Code’s system-role message blocks before reaching Ollama. That translation defect was corrected and covered by the four passing no-model adapter tests. The bounded rerun reached the installed model twice with 7,227 system characters and roughly 26.8/28.8 KB native requests. The adapter recorded zero accepted Read/Write calls and the fixture found no matching committed worktree result or native verification. The goal was In Progress at its final API read with an error present; the exact card error was not retained. The run also deleted its Claude session log and did not save native response chunks, tool-call counts, or `done_reason`, so available evidence cannot distinguish a model that omitted tool calls from a response the adapter failed to accept. The base HEAD and tracked tree stayed unchanged, with no approval or publication. The harness unloaded its selected model; `ollama ps` was empty afterward. This is an unresolved provider-reaching failure, not proof of model decline or successful unattended repair. Receipts: [adapter failure diagnosis](guard-local-qwen-e2e-v5.json) · [bounded Qwen attempt](guard-local-qwen-e2e-v6.json) · [adapter regressions](test_local_ollama_chat_translation.py).

## December 3 local model repair

Gemma 4 E4B QAT ran through the installed Claude Code CLI and wrote the dependency pin and its unittest in a disposable Git worktree. The product checkpointed the candidate at `04bd8233`. The daemon ran `python3 -m unittest discover -v`, observed the same commit before and after, and recorded one exercising check. On restart the card reopened in Review with the identical receipt and its original budget. The base branch stayed on its starting commit. [Model calls, patch and receipts](guard-gemma-model-authored-20261203.json)

A separate diagnostic ran the committed regression in a read-only, network-denied subprocess. The test passed with the original 1.1 wheel. It failed by assertion with the original manifest pin. It also failed with the 1.1 pin and package metadata intact when the wheel contained the old whitespace behavior. The fixture loads the wheel directly from the version in the manifest. The initial diagnostic used Apple's Python 3.9 and failed to import the fixture. The corrected diagnostic used the harness interpreter and the same commit.

This acceptance used a QA adapter with a small worker prompt, real Read and Write tools, a local maintainer README and a test helper. After the worker reread an unchanged file three times, the adapter closed its tool budget for the next turn. Gemma generated the final completion text. Earlier attempts included a mock fallback, incorrect helper arguments, a printed tool example and repeated reads. The receipt retains their results.

The default post-review hook refused this particular run because it lacked a recorded immutable work base. The native test pass and the behavioral checks survived independently of that gate.

A fresh repair on the candidate with the host-checkpoint fix captured immutable work base `90ffaa87` for worker commit `aeabe516`. This run repeated the passing native test, both failing wheel counterfactuals, and the authenticated restart check. The automatic post-review hook graded that exact commit using installed Qwen2.5-Coder 7B. Its commit-bound rubric failed and survived restart. Its independent reviewer field was empty. [Fresh repair and post-review rubric](guard-gemma-review-20261203.json)

The passive-source API accepts the path to the SARIF report. The generated goal had four acceptance criteria and no declared paths, completion checks or claimed evidence. The post-review user prompt takes those fields and a diffstat. The durable verdict recorded zero checks, although the preceding native receipt had one exercising check on the exact commit. Qwen graded evidence and checks as failed. The path evaluator also recorded `no declared_paths on goal`. No out-of-band metadata was added to get past that gate.

### Owner-declared scope and test

On the same daemon, a fresh project remained paused during passive intake. Before the first worker request, its owner declared the two permitted paths and a single offline regression command using the authenticated goal PATCH. A second GET verified that only those fields changed. After the owner resumed the project, the security-fix tick dispatched Gemma. Its exact commit `91c1fa30` passed native verification and the separate three-way wheel differential.

The ordinary post-review runner executed the declared `make -f FixtureTests.mk regression` in the candidate worktree. The target ran the model-authored unittest in a read-only, network-denied subprocess. The test count matched, exit was zero, and the product recorded its ordinary allowlisted-runner approval. Qwen passed intent, checks and path discipline. It failed evidence attachment because the prompt omitted the worker and native reports. The refusal survived restart and the independent reviewer did not run. The two owner declarations, controlled test target and explicit local review role are fixture configuration. [Pre-dispatch readback, test output and model verdict](guard-gemma-owner-scope-control-20261203.json)

On daemon `50de62a8`, two fresh runs with the same adapter configuration wrote both intended files and then issued an inadmissible Write. The adapter rejected each request, Claude Code exited with status 1, and Guard returned both cards to Ready. Their terminal checkpoints passed the separate three-input differential in postmortem checks. Neither reached the product's native or model review. [Both traces and read-only differential results](guard-gemma-review-worker-refusals-20261203.json)

The final case limited the QA worker to one Write per permitted path, declared before dispatch. Gemma issued three Reads, wrote both files and supplied its own 621-byte final response. Its SHA-256 matched the persisted worker summary. Native verification observed commit `b8193853` before and after the test. The three-input differential passed and the ordinary reviewer-run command recorded one passing test. The candidate journal classified the observation as unverifiable and stored no candidate SHA. The updated reviewer prompt identifies the worker report as a claim and the native completion card as unverified. Qwen acknowledged the report and changes, passed intent, checks and path discipline, and failed evidence attachment. Its verdict survived restart. The cross-family reviewer did not run, the goal remained in Review and the acceptance command exited 1. [Final model calls, check output, rubric and journal readback](guard-gemma-reviewed-candidate-20261203.json)
