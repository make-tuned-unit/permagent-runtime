# Guard automatic local repair: evidence and limits

## Scope

This review covers the active source in the `dogfood-20261201` worktree. No
new signed, installed, or published build was made. Guard's trigger feeds only
fresh scan findings to `security_autopatch::pitch`
([`strix.rs`](../../../.codex-worktrees/dogfood-20261201/crates/goose-server/src/strix.rs:1120)). The repair
goal is dispatched through the existing project arbiter, then the gate runner
checks the worker's branch. Passing checks create a tier-2 owner decision;
the worker does not merge or push
([server pipeline](../../../.codex-worktrees/dogfood-20261201/crates/goose-server/src/security_autopatch.rs:342),
[gate policy](../../../.codex-worktrees/dogfood-20261201/crates/goose/src/security_autopatch.rs:470)).

Duplicate pitches are serialized per project and recover an inserted goal if
the state/ledger write was interrupted. A fresh metadata read authorizes each
finding; a missing project or read error now fails closed instead of falling
back to the stale scan object. The unit regression also checks that a stale
`Project` snapshot cannot override a live `security_autopatch.enabled=false`
setting ([recovery and settings tests](../../../.codex-worktrees/dogfood-20261201/crates/goose-server/src/security_autopatch.rs:1154)).

## Verification performed

All eleven tests in the final candidate daemon's security autopatch module passed. This includes opt-out with a stale project object, concurrent scan dispatch, restart recovery, exact revision review, failure escalation, the scrubbed test environment and the temporary Git fixture. [Final compiled test receipt](guard-final.json)

The temporary repository had a benign arithmetic mistake. The test supplied a synthetic finding, author result, scanner recheck and independent reviewer verdict. The production gate runner obtained the actual patch, ran the branch suite and verified the new regression failed against the base. The fixture asserted the local branch alias pointed to the tested revision, the original checkout retained its old behavior, the repository had no remote, and exactly one owner ship decision with the author context was stored. A separate manual run corroborated the base/branch difference under a network fence. [Manual fixture](guard-manual-fixture/fixture.json) · [Branch result](guard-manual-fixture/branch.log) · [Base result](guard-manual-fixture/base.log)

## Installed Guard status

The installed daily Guard is enabled. On December 2 its health record showed 61 consecutive failures, with its last successful artifact on November 14. That installation predates the candidate repair changes. An empty test profile starts with the Guard disabled; it does not represent the owner's installation. This review ran local defensive repair fixtures only. An overnight scan, an actual independent model review and a fresh live finding through to an owner decision are still open release checks. [Installed health receipt](installed-guard-setting.json)

## Live failure diagnosis and passive intake

Read-only inspection of the installed daemon's December 2 log confirmed the
current blocker. Preflight found Docker stopped on the configured remote
Colima host, so the sweep returned before invoking Strix. No scan or target contact was initiated for this diagnosis.

The persisted health row has 61 consecutive failures, no completed artifact,
and a generic `other` class. Project scan metadata shows the newest completed
scan was November 14 and the newest recorded project attempt was November 25.
Across 17 projects with prior failure metadata, the latest stored error
categories were 11 rsync mmap/resource-deadlock transfer failures, 2 rsync
timeouts, 3 scanner 20-minute timeouts and 1 run with no SARIF output. These
counts contain no project names or paths; the current December 2 blocker is the
earlier remote Docker preflight failure.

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

The native Project Overview Guard panel has both one-time local file import
and optional fixed-source controls. It caps file size before sending, shows
finding/eligible/queued/skipped/failed counts and retry state, reports scanner
availability separately, displays actionable watched-file errors, and warns
when the root no longer matches. Paired/browser panels explain the owner
desktop boundary. GuardPanel tests pass 26/26 and TypeScript typecheck passes;
the integrated UI bundle build is pending. The manual API can also be called
directly, for example:

```sh
curl --fail-with-body -X POST \
  -H "Authorization: Bearer $PERMAGENT_OWNER_TOKEN" \
  -H "Content-Type: application/json" \
  --data-binary @"$USER_SELECTED_SARIF_FILE" \
  "http://127.0.0.1:3001/api/projects/$PROJECT_ID/guard/import-sarif"
```

The user supplies a SARIF file through the desktop picker (or local shell); the
chosen project must already be registered. The daemon reads the request body
for one-time import and reads only the explicitly configured file for the
fixed source. A downloaded CI report must still be selected/saved locally, and
its referenced manifest must exist under the same project root.

The sandboxed localhost HTTP fixture ran against candidate daemon SHA-256
`10cf23476f9f85a08f83b5a448520d6c8fd262f0de285d96d051af2f819e10a9`, with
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
target was contacted, and no user data was used. This tested candidate
acknowledges fixed-source setup and imports asynchronously
(`route_reported_immediate_counts=false`). The current source tree additionally
returns one-time import counts in the owner configuration response; that
response change needs a rebuilt daemon for artifact parity.
[Local HTTP fixture runner](guard-import-http-fixture.py) · [Candidate HTTP
receipt](guard-import-http-receipt.json)

The source now adds a closed `docker_unavailable` health class. The existing
roster can display the failed dependency and direct the owner to the last Guard report. The compiled candidate passed all 38 agent-health checks, including the closed error classification, and all 13 core defensive-repair policy checks. The installed daemon predates this improvement. [Health classification tests](agent-health-final.json) · [Repair policy checks](guard-policy-final.json)

## Reviewer-selection regression audit

The pre-correction binary diagnosed the regression: pairwise review chose
attempt 0, the winner received `score_source=winner_review` and score 1, and
dispatch evidence was repointed to its exact tip. The fixture checkout stayed
at baseline because it had no native execution/review binding. The selector
was correct; the synthetic test incorrectly expected an unattended commit
without the live Approved binding required by policy. [Full sanitized pairwise
diagnostic](reviewer-isolated-current.txt) · [Initial pre-correction failure
receipt](reviewer-confirmation.json)

After updating the five N2 assertions to check selection metadata and preserve
the fixture baseline, the rebuilt binary passed the entire N2 selector block
(7/7) and the isolated Permagent/reviewer group (44/44). The N2 block includes
two cases that already expected no landing and five corrected selector or
agreement cases. No production authorization rule changed. [N2 selector
receipt](reviewer-n2-final.txt) · [44-case receipt](reviewer-confirmation-current.json)

The same already-built binary also passed two native-review controls in the
same isolated sandbox. A positive synthetic owner-review fixture minted the
durable native binding and successfully fast-forwarded the selected commit to
the local trunk. A second fixture moved the candidate during review; binding
revalidation refused it and left trunk unchanged. This confirms that a matching
live native approval can land reviewed work, while stale candidate evidence
cannot ([positive landing](../../../.codex-worktrees/dogfood-20261201/crates/goose/src/agents/platform_extensions/orchestrator.rs:60902),
[changed-candidate refusal](../../../.codex-worktrees/dogfood-20261201/crates/goose/src/agents/platform_extensions/orchestrator.rs:60416)).
[Native-binding receipts](reviewer-binding-checks.json)
