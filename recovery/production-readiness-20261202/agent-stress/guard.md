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
webhook: a person must select/download an existing SARIF file and explicitly
POST it for an already registered project. The supported caller is the
ordinary protected HTTP API. The candidate's native desktop Project Overview
Guard panel now also has a local file picker for this route; the API still
rejects paired-device credentials, and the paired/browser panel explains that
this action is owner-desktop-only. The UI caps file size before sending and
shows imported/eligible/queued/skipped/failed counts, a retry path, and when
the scanner is unavailable. Its targeted component suite passed 22/22 tests;
the frontend bundle build is pending. The API can also be called directly, for
example:

```sh
curl --fail-with-body -X POST \
  -H "Authorization: Bearer $PERMAGENT_OWNER_TOKEN" \
  -H "Content-Type: application/json" \
  --data-binary @"$USER_SELECTED_SARIF_FILE" \
  "http://127.0.0.1:3001/api/projects/$PROJECT_ID/guard/import-sarif"
```

The user supplies the local SARIF file through the desktop picker (or local
shell), and the chosen project must already be registered. The daemon reads the
report body only; it never opens arbitrary report paths. A downloaded CI
artifact can be imported only after the user selects it, and only if the
referenced dependency manifest exists under the chosen local project's root.
The rebuilt candidate passed a sandboxed localhost HTTP fixture with Strix
disabled and external network denied. The fixture verified master-token
authentication; `Cargo.lock` confinement; discarded report instructions;
same-source repeat dedup; severity promotion recovering a previously
below-threshold advisory; no duplicate goal on repeat; separate source
identity; explicit project opt-out; and persisted findings/goals after daemon
restart. Recorded route results: first low-severity import
`imported=1, goals_created=0, skipped=1`; repeat `imported=0, eligible=1`;
promotion to high severity `goals_created=1`; repeated high severity
`goals_created=0`; second tool source `imported=1, goals_created=1`; opted-out
project `imported=1, goals_created=0`. The final profile retained 2 findings
and 2 goals across restart. No scanner ran, no external target was contacted,
and no user data was used. [Local HTTP fixture runner](guard-import-http-fixture.py)
· [Candidate HTTP receipt](guard-import-http-receipt.json)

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
