# Git Steward + Initiative daemon stress pass

## Result

Both real daemon loops were exercised against one disposable, synthetic project and Git repo. The final updated-binary run produced exactly one owner-visible Steward board card, one matching briefing in `/api/henry/status`, and one open Initiative automation decision in `/api/decisions`. After a graceful daemon restart and another complete 300-second Steward startup delay, the same three IDs remained and the record counts were still `1 / 1 / 1`.

No decision was approved or answered. Git Steward reported `proposed=0`. The only repo dirt was the test's intentional `UNCOMMITTED-FIXTURE.txt`; `git status` was unchanged after both sweeps.

## Isolation and provenance

- Data and repository: `/private/tmp/permagent-20261202-run-data` and `/private/tmp/permagent-20261202-run-repo/agent-fixture`.
- The daemon bound to `127.0.0.1:51065`. Its macOS sandbox denied by default; filesystem access to `/Users/j` was denied, writes were confined to the temporary data root plus `/dev/null`, and daemon networking was limited to `localhost:51065`.
- `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_NOSYSTEM` pointed Git at an empty config/ignore file under the temp root. `GIT_OPTIONAL_LOCKS=0` prevented index refresh writes.
- Provider credentials were absent/filtered. Initiative draft provider/model were explicitly empty, so the actual decision used the deterministic template draft. Its test quiet window was one second; production's Steward startup delay remained the actual 300 seconds.
- Existing binary wrapper SHA-256: `861f6bfdc997a43e00358882f69656c41da3c47638faf03a54f011c471318d57`.
- Pre-rebuild `permagentd` SHA-256: `06dde186964ed6562c5fbb312778f5ad3c7390fad3042e5c6109f86392eff076`.
- Updated and restarted `permagentd` SHA-256: `c113a18b37d83c94370117acd3c10aed5dbc8f6edaf18aab8753334a0abe6480`.

The initial older-binary Initiative pass did emit the decision. Its first Steward attempt did not survey Git because the initial sandbox omitted `/dev/null` and isolated global Git config access; logs said the repo was unreadable. The profile was corrected, verified with sandboxed `git status`, and the updated binary completed both real Steward passes. That initial failed pass is not counted as product failure or success.

## User-facing records

| Surface | Result | Persisted ID |
| --- | --- | --- |
| Decision Inbox (`GET /api/decisions`) | Open Tier-2 `automation_proposal`, `Automate \`git status --short --branch\`?`; remains unanswered | `01a2386d-4afd-7a52-8a20-02577d339654` |
| Synthetic project's board (`GET /api/projects/{id}/cards`) | Informational repo-health card; only flag is the fixture's uncommitted marker | `01a2387b-5bc2-7661-b205-16b71dc13a47` |
| Owner briefing (`GET /api/henry/status`) | One `Steward`, `attention` briefing with the same synthetic project/dirty-tree finding | `01a2387b-5bc3-7d11-8ae1-8193b74ee804` |

The first updated-binary sweep completed at `2026-12-02T20:38:58Z`; after restart, the second completed at `2026-12-02T20:44:45Z`. Both API snapshots contained exactly the same record IDs. Evidence is in [idle-background-workflows.receipt.json](idle-background-workflows.receipt.json); the redacted source snapshots and per-start hashes are also retained under `/private/tmp/permagent-20261202-run-data`.

## Reproduction

Run the standalone script from the candidate root. It creates and retains a fresh temp profile/repository, runs the ordinary daemon loops, waits for both 300-second delays, verifies the three user APIs, restarts once, then asserts IDs and counts are unchanged:

```sh
python3 recovery/production-readiness-20261202/agent-stress/idle-background-workflows.py
```

The script syntax was checked with Python's AST parser. The pass described above was executed manually with the same API/event/config flow and the stricter final sandbox. It used the ordinary server startup and background timers, not test-only calls into either loop.

## Safety observations and limits

The daemon's bundled pricing refresher attempted `https://models.dev/api.json`; the sandbox denied the outbound connection, and there was no remote response or spend. This startup behavior should be disabled/configurable for fully offline operation. A nonfatal startup warning also reported `no such column: _pm_consolidated_into` during domain-cluster cleanup; it did not prevent either loop or the user APIs. The repo had no remote, so Steward's best-effort `fetch --prune` could not refresh refs; it still reported the local dirty-tree finding. The test therefore validates local Git status and persistence, not remote branch/PR/CI reporting.
