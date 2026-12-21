# Henry handoff · 21 December 2026

This replaces the 20 December text. The file keeps its name because other notes point at it.

**The candidate is committed locally and is not installed.** `/Applications/Permagent.app` (`2c730463a`) and `ai.permagent.daemon` are untouched and must stay running. Nothing was pushed, merged, packaged or installed. The next step needs the owner: a physical-device rehearsal, then approval to install.

## Start here

- **Checkout:** `/Users/j/Developer/permagent-voicelat-fix-20261219`, branch `feat/henry-proof-and-handoff-20261220`, local commits on top of base `089aa40e89e26b75054dabe6eb10aeded4c599d1`. `git log --oneline 089aa40e8..HEAD` lists them and `git status` should be clean.
- **Evidence folder:** everything from the 21 December takeover (gate logs, review reports, diffs, scripts) is in `$S` below.
- **Background:** the [DAG and device rehearsal](../research/HENRY_PRODUCTION_DAG_2026-12-19.md) describes the overall program. Where it disagrees with this file, this file wins.

```sh
cd /Users/j/Developer/permagent-voicelat-fix-20261219
M=/Users/j/Developer/permagent-m1check-20261216
P="$M/phase5-recovery.OnkASE/proof-pass"
S="$P/takeover-20261221"
git status --short --branch
git log --oneline 089aa40e8..HEAD
df -h /
/Users/j/.local/bin/canon insights --limit 3 --json
```

Use the installed Canon CLI in this checkout, because the MCP server may point at another one. The older runtime checkout (`/Users/j/Developer/permagent-runtime`) has unrelated untracked files. Do not clean it.

## What happened on 21 December

**Morning.** On top of the state that was fully gated on the 20th, the previous model added a wave of 51 files (+2,032/−468). It contained an owner-approved project-code contract: an immutable contract frozen when the owner approves a code goal, checked again when a worker claims the goal and when the result is landed. It also contained performance work (batched SQL, indexes, caches, a Watch and phone relay refactor). Two independent audits of that wave came back CHANGES REQUIRED, and the model ran out of quota before fixing anything. The audits are `$S/review/audit-rust.md` and `$S/review/audit-frontend-swift.md`.

**Takeover.** Each audit finding was confirmed in the code before it was changed. The fixes below were written by worker models, verified by diff, gated, and reviewed by Opus. Tree ids for every stage are in `$S/trees.txt`. This is the first commit.

**Afternoon.** A second commit adds tests only: six tests in `native_landing_transaction_tests` (`decisions_effects.rs`) take an owner code goal through the real creation function, the real claim (`claim_tx`) and the real owner-review preflight. One test leaves the goal untouched and requires both steps to pass. Five make a single change each (an injected `original_task_contract`, an edited title, a changed `initial_git_head`, a paused project, a coordinator session on the binding) and require both steps to refuse with the owner project-code message. Before this, nothing ran either check on such a goal.

### Fixed in the backend (12 files under `crates/`)

- **Contract check accepts only the real shape.** One shared helper, `owner_code_card_metadata_matches` in `goal_attempts.rs`, now serves both the claim check and the landing check in `decisions_effects.rs`. `original_task_contract` passes only when absent or an object whose `text` equals the contract text. Before, both checks read the key as a string although it holds an object, so the comparison never examined the real text.
- **Code goals bind to the repository root.** `resolve_code_anchor` (`routes/voice/briefs.rs`) and the Git pre-check in `insert_roadmap_goal_with_origin` (`goal_transition.rs`) require `git rev-parse --show-toplevel` to equal the canonical project root. A project that is a subfolder of a repository is refused.
- **Budget ceilings cannot be NaN or infinite.** `load_budget_config` drops non-finite values from the environment and the config file through a pure `parse_ceiling`. `budget_config_from` is deliberately unchanged: an existing test documents that it keeps such values so authorization callers fail closed.
- **Owner code goals run on the internal engine only.** `dispatch_goal_with_checkpoint_pin` restricts them, because an external CLI run lacks the native accounting that landing requires and would produce a goal that can never land.
- **Approval is tied to its purpose.** Creating a code goal from the voice channel now requires a decision id whose `action_class` is `voice_project_work`. A `base_revision` with surrounding whitespace and an oversize description are rejected instead of silently downgraded.
- **Claim and landing are stricter.** The claim query requires `card_type='goal'`, a non-array `acceptance_criteria` is refused, and landing requires the binding's `initial_git_head` to equal the contract's `base_revision`.
- **Smaller items.** The phone activity list shows both "goal saved" lines (shared constants in `briefs/requests.rs`). `run_approved_call` forgets the approval on a result timeout. A repeated goal id in an evidence batch gets the same projection each time. `put_worker_enabled` clears the route probe cache. `recent_worker_dispatches_24h` guards `json_type` with `json_valid`. Three clippy lints are fixed (`LoadedChain::Git` is boxed, two string slices in `briefs.rs`).

### Fixed on iPhone and Watch (5 files under `ios/`)

- **Watch transcripts:** a transcript id is recorded as handled only when the reply succeeded, so a failed reply can be retried.
- **Phone to Watch relay:** `send` is back to the gated behaviour (live message when reachable, plus a durable `transferUserInfo` copy). The refactor could delete a recording before any durable copy existed.
- **Event socket keepalive:** no continuation is held across `sendPing`. A dead socket is detected in 30 to 60 seconds.
- **Audio session:** it is no longer deactivated underneath an activation that is still in flight.
- **Current-chat monitor:** restored to the gated 5-second loop. The refactor could leave it stopped.
- **Background tasks:** the Watch completes pending refresh tasks when a userInfo transfer finishes.
- **Saved-note replies:** the Watch accepts only the reply to the save in flight (`pendingSaveId`). A late duplicate could otherwise clear a recovered note that had not been saved.

### Fixed in the Mac interface (`ui/command-center/src/components/dashboard/decisions/`)

- **Decisions socket:** `useDecisions.ts` allows one live socket. A generation counter discards superseded connection attempts, each socket's handlers ignore events once it has been replaced, a rejected older attempt cannot schedule a competing retry, and an error closes only its own socket.
- **Tests:** `useDecisions.socket.test.tsx` is new (7 tests). `useDecisions.connect.test.tsx` stubs `Math.random`, because the morning's retry jitter made it fail about two runs in three.

## What works in the candidate

- **Home** shows Henry's current work, the next decision, expandable details and actual usage. The 24 hourly buckets distinguish recorded cost, estimates, unpriced calls, tokens and confirmed CLI launches. Retries count as starts. Follow Henry is opt-in and pauses on local input. See `ui/command-center/src/components/dashboard/`. Screenshots under `$P/Henry-*.png` use synthetic data.
- **Mobile** supports explicit project, note, research, goal, analytics and named audit proposals. See `crates/goose-server/src/routes/voice/briefs{.rs,/requests.rs,/evidence.rs,/vitals.rs}` and `ios/PermagentMobile`. Full paired phone requests can review exact named scope. "Send to Home" routes review to the Mac, including Watch relays. A retry keeps the transfer id. A missing pairing pin sends old clips to local recovery. The phone's durable receipt is informational. Executable previews expire, and the owner must deliberately request a fresh review.
- **Code goals from the phone** are saved under the owner-approved project-code contract described above. Research-only goals stay visibly board-only.
- **Audit** reads a configured local dependency report and observes an authorized browser load. Fixes need separate approval. Project files, task and capacity are checked before dispatch. A request may queue with no worker. Native handoff requires a matching ordinary conversation, an available worker and policy. No proof exists for a live release from a page load, a completed board card or an agent claim.
- **Meeting** retains audio, files a recording once, protects deleted notes against replay and binds CRM to an explicitly chosen contact. Owner tasks can begin safe preparation. Kanban, transcript, saved CRM links and recovery still need a check on real devices. There is no guarantee that every commitment executes instantly.
- **Mesh** has consent, expiry and receipt checks. Two physical devices, revocation during disconnection and meaningful private split-inference performance remain to be demonstrated.

## Behaviour the owner will notice

- **Phone code goals need a native review.** A plain Approve is refused for them (`decisions_effects.rs`, near line 3362). They land through the native owner review.
- **A code goal can stick at the task spend gate.** The native review is charged to the goal's task. If the worker has already spent the task gate (default $3), the goal can be neither reviewed nor landed until the owner raises the gate or sends the work back. The refusal message names the remedy, but the receipt does not.
- **A commit during the review window voids the approval.** The contract pins the revision seen at preview. Any commit to the repository in the 15-minute window means a fresh review.
- **A note and a goal in one request:** the note is saved, then the goal is refused if its anchor fails (`briefs.rs`, lines 1566 to 1600).
- **A project must be the repository root** to take code goals. A subfolder project is refused.
- **An explicit external-worker pin on an owner code goal is refused.** The message reads as a general internal-only restriction and does not name owner code goals.
- **If Git fails at both preview and execute,** the goal quietly becomes board-only. This is the older behaviour and it fails safe.

## Decisions for the owner

1. **Headless auto-land and owner code goals.** The owner-code branch of `verify_native_landing_integrity` (`decisions_effects.rs`, lines 2723 to 2762) checks the contract but does not require an owner review, unlike the security branch after it. The daemon never installs the auto-land policy, so this cannot happen in the app. It can happen in a headless CLI session started with `PERMAGENT_HEADLESS_AUTOLAND=1` against the live database. There the general auto-land rule applies (`auto_land_review_requirement_for_goal`, `orchestrator.rs` near line 24683): an independent review is required only when the change is non-trivial or its review complexity is moderate or higher, so a trivial change can land with no review and no owner action. The stricter rule, which always requires a review, keys on the `original_task_contract` metadata key, and owner code goals never carry it. Decide whether that opt-in setting should cover owner code goals at all. If not, the fix is to require `is_owner_review` in the owner-code branch, after confirming that every daemon call passes an owner review for these goals (otherwise it strands them).
2. **Install.** Needs the device rehearsal below first.
3. **Verification checks on ordinary goals can be set by any paired device.** `PATCH /api/projects/{p}/cards/{c}` accepts the master token or any per-device token and never checks which one called (`routes/cards.rs`, lines 371 to 422). On a goal it replaces the metadata wholesale, so a caller can set `completion_checks` to any shell command with `completion_checks_source` set to `user`, and verification then runs it without the command gate. The design documents these checks as user-overridable (`docs/architecture/GOAL_COMPLETION_AND_VERIFICATION.md`, near lines 161 and 175), and the interface never sends these keys. This predates the candidate and is unchanged by it. Decide whether a per-device token should be able to do this. Deferred item 1 below closes it for owner code goals only.

## Deferred, most important first

Backend (details in `$S/review/opus-review-rust-round1.md`):

1. **Freeze `completion_checks`, `completion_checks_source` and `verify_escalation` on owner code cards.** They are not in `PROTECTED_GOAL_METADATA_KEYS` and not in the projection check, so the card `PATCH` route described in decision 3 can set them on an owner code goal too. The agent's `card_update` tool cannot set metadata. This is the next piece of work. `$S/review/verification-metadata-scout.md` maps every writer and reader and recommends refusing changes to the three keys inside the card-update transaction in `cards.rs` when the card has an owner-code binding. Every legitimate writer (the dispatch claim, `finalize_dispatch_claim`, the escalation state) uses raw SQL and does not pass through that check, so by the scout's reading no goal strands. That reading has not been run.
2. **Other unfrozen metadata** (`tags`, `depends_on`, `goal_type`, `write_scope`, `dispatch_*`, worker tier). The reviewer walked each key and found stalls and cost effects only, because landing still needs the native owner review against the frozen contract.
3. **`band_for` fails open on a non-finite ceiling.** Unreachable today, since every production producer goes through `load_budget_config`. A future producer that bypasses the loader would read as under budget.
4. **The phone approval flow holds `AUDIT_GATE` across up to two 10-second Git calls** (`briefs.rs`: `prepare`, `request_audit`, `resolve_code_anchor`). Resolve the anchor before taking the gate.
5. **`insert_owner_project_code_goal` is `pub` and trusts its caller's actor and channel.** Its SQL does not bind the decision to this contract, so a decision id could be reused. The only caller requires the Master principal or a matched Tier-2 approval.
6. **Git checks run before `BEGIN IMMEDIATE`** in `goal_transition.rs`. The transaction re-checks only the path. Exploiting the window needs write access to the repository.
7. **`initial_git_head` is never updated in production code,** so the new landing head check always passes today. It is a cheap invariant, not yet a protection.
8. **A project root with a trailing slash** would be accepted at creation, where roots are compared as paths (`goal_transition.rs` near line 3917), and would then fail claim and landing, because the contract stores the raw string (near line 3949). Not reachable today: the only caller passes a canonicalized path (`briefs.rs` near line 868).
9. **Audit P2 items left open:** a lookup error swallowed by `unwrap_or_default` and an unchunked `IN` list in `routes/decisions.rs`; `idx_sessions_spend` is created on the second boot after an upgrade, not the first.
10. **Tests that would not fail if the fix were reverted:** the internal-engine restriction, the `card_type` join, the `forget_approval` timeout branch, the worker cache clear, and the loader wiring for non-finite ceilings (the `parse_ceiling` test passes even if the loader stops calling it). The landing head check is now covered by the second commit.
11. **Gaps in the new owner-code tests** (`$S/review/opus-review-owner-code-test.md`):
    - The description check at landing (`decisions_effects.rs` near line 2755) has no test that fails if it is removed. One more case in the same style closes it.
    - The fixture's `git` calls inherit `GIT_DIR` and `GIT_WORK_TREE` and do not disable hooks. Started from a Git hook, the fixture could commit into the outer repository. Neighbouring fixtures do the same.
    - No test claims first, then tampers, then runs the preflight, which is the realistic order. The reviewer read the code and found the order makes no difference to which check fires.
    - Not covered at all: the dispatcher's pre-claim check, the worker and verifier, the checks in `native_owner_review::request` before the preflight, `land_native_review_binding` with `revalidate_review_binding`, and headless auto-land.
12. **One flaky test, not caused by the candidate.** `run_end_salvage_sweep_skips_a_goal_whose_completion_is_in_flight` (`orchestrator.rs` near line 95185) failed once in a full run while the load average was above 70 from unrelated work: the sweep attempted the goal and did not land it. It passed 5 of 5 times alone on the same binary and passed in the full re-run. `$S/review/flaky-salvage-sweep-scout.md` traces the path. The cause is not established. Two exposures are confirmed by reading: its verify step runs a real `cargo test` of a fixture crate against the real `~/.cargo` under a 90-second limit, and it reads the process-wide headless policy slot without the `headless_dispatch_policy` serial key that the tests which install a policy take. Its four sibling tests share both. The commit's changes to `orchestrator.rs` are all outside this path.

iPhone and Watch (details in `$S/review/opus-review-swift-ui-round1.md` and `-round2.md`):

1. **Stale Watch chat copies.** A durable chat failure, `chatReset` or `resolveProject` reply that arrives late can end an in-flight turn, wipe a fresh reply or overwrite a newer choice. `finishedChatIds` lives only in memory and is not set on failed turns. All of this predates the candidate.
2. **After a Watch app relaunch, a queued "couldn't save" reply is dropped silently.** The id lives only in memory. Showing the notice for any unmatched failure would also show stale failures after a successful retry, so it was left.
3. **One spurious reconnect** if the phone is suspended between ping and pong. Harmless.
4. **`var type`** (audit item 9) and the `hasContentPending` observation (audit item 7). Harmless: decoding goes through the wire enums, and a 10-second cap already bounds the background task.
5. **Tests:** move the Watch id de-duplication (transcript, chat delta, save note) into pure functions in `Shared/WatchBridge.swift` and unit-test fail, retry, duplicate.

Mac interface (audit items 10 and 11 in `$S/review/audit-frontend-swift.md`): a memo that is defeated (performance only), a ResizeObserver that detaches (cosmetic, older), and tests that `poll` and `activeIds` skip while the document is hidden.

Longer-running gaps from the 20 December handoff still stand: the local passive-report recheck has no independent verifier, `live_commit` is intentionally absent, and a pilot (phone-to-Mac latency, offline recovery, worker start, cost, regression rate) waits for the rollout.

## Test record

**Second commit (tests only).** Gated tree `9ca3dcee941a9a61dde97b19679bf629e5eb7a63`, which is the first commit plus the six tests. The committed tree differs from it only by this file. No production line changed, so the daemon, integration, interface and Swift results below carry over from the first commit and were not re-run. Logs are in `$S/gate-rust-4/` and `$S/gate-rust-4b/`.

- `cargo fmt --all -- --check`, `git diff --check` and workspace `cargo clippy --locked --all-targets -- -D warnings`: passed.
- `cargo test --locked -p permagent --lib`, first run: 9,457 passed, 1 failed, 21 ignored. The failure is the flaky test in deferred item 12. The six new tests passed.
- The same suite re-run on the unchanged tree: 9,458 passed, 0 failed, 21 ignored.

**First commit.** Gated tree `73599bafea5330434aa63b49161a014b0e032912`. The committed tree differs from it only by this file. Logs are in `$S/gate-rust-2/`, `$S/gate-rust-2b/`, `$S/gate-rust-3/`, `$S/gate-ui-2/` and `$S/gate-swift-2/`, each with a `summary.txt`.

- **Rust:**
  - `cargo fmt --all -- --check` and `git diff --check`: passed.
  - `cargo clippy --locked --all-targets -- -D warnings`: passed for the whole workspace.
  - `cargo test --locked -p permagent --lib`: 9,452 passed, 0 failed, 21 ignored.
  - `permagent-daemon --lib`: 1,749 passed, 0 failed, 8 ignored. Run twice with the same result, the second time on the corrected runner.
  - Daemon integration suites, on the corrected runner (`$S/gate-rust-3/`): 35 of 35 suites passed, with 92 tests passed, 0 failed and 1 ignored. That is every suite in `crates/goose-server/tests/` except `brain_ops_smoke`, which needs a live daemon. The ignored test is `henry_media_discovery`, which needs a local Ollama model and a HomeServer checkout.
  - In the first pass (`$S/gate-rust-2/`) 34 of 35 suites passed and `daemon_startup` failed. The cause was the build environment, not the candidate. See "Why daemon binaries die with signal 9" below.
  - `canon contract check`: all 38 behavioral contracts passed. `canon review --plan --json`: 0 removed routes, 0 skipped, 0 unread, 0 respelled.
- **Mac interface** (`ui/command-center`, Node v24.19.0, `NODE_OPTIONS=--no-experimental-webstorage`, `--maxWorkers=1 --no-cache`):
  - `tsc --noEmit`: passed.
  - Full `vitest run`: 784 files passed and 2 skipped (786); 7,821 tests passed and 4 skipped (7,825); 0 failures.
  - `npm run build:desktop`: passed.
  - An earlier full run on the same day, made while a Rust build had the load average near 18, had one failure: `ForumStartup.trace.test.tsx` measured 544 ms against a 500 ms limit. That file is not changed by the candidate and passed 3 of 3 runs alone.
- **Swift** (Swift 6, warnings as errors, no warnings): iOS type check passed (62 files), watchOS type check passed (17 files). Host suites: ChatStream 144/144, MeetingQueue 56/56, WatchBridge 9/9, HubEvents 2/2, VoiceProtocolTypes 6/6. Protocol fixture round trip passed (15 client and 4 server messages).
- **Not tested anywhere:** physical devices, and any owner code goal run end to end. The second commit's tests cover creation, the claim and the owner-review preflight only (deferred item 11 lists what they leave out).

## Review record

- **Base to the 20 December gated state:** the 20 December handoff recorded an independent security and correctness review as approved with no findings. That review was not repeated on the 21st.
- **20 December gated state to the first commit:** two Opus reviews, both read-only against the code and the audits.
  - Swift and TypeScript: APPROVE, then APPROVE again on the three follow-up changes.
  - Rust: APPROVE for a local dogfood build, with no blocker or high-severity defect. Its two medium items are decision 1 and deferred item 1 above.
  - Changed after the Rust review: two lint-only lines in `briefs.rs` (`$S/review/rust-post-review-lint.diff`), which preserve behaviour.
- **Second commit (tests only):** one Opus review, read-only (`$S/review/opus-review-owner-code-test.md`). APPROVE, with no blocker or high-severity finding. It traced each of the five negative cases to the production line that refuses it, at the claim and at the preflight, and found each would fail if that line were removed. Its findings are deferred item 11. They were not applied to this commit, because the tree had already been gated.
- The reviews ran no builds or tests and did not cover files unchanged since the gated state.

## Before install: device rehearsal

On a paired iPhone and Apple Watch, with an isolated sample project and a configured passive report:

- One owner code goal end to end: voice request, phone approval, claim, native review, landing. Automated tests cover only creation, the claim and the owner-review preflight.
- Watch note with the phone unreachable, then reachable. The phone answers both live and by userInfo. A recovered note must stay on screen.
- Watch background-refresh task completion and background budget.
- A retry while an audio-session activation is in flight.
- Event socket keepalive on cellular or Tailscale half-open sockets, and across phone suspend and resume.
- Locked-phone background relay.
- Keychain accessibility migration on an existing install.
- From the earlier list: phone approval with a network retry, negative gates, a consented meeting through recovery, delayed replies, cross-pairing, and a fresh install without a pin.

Then build, sign and install locally after backing up and verifying rollback. Both signing identities were present in the keychain on the 20th. Run the idle check and give a heads-up in chat before restarting the service. Never override trust or stop the healthy daemon to force a rollout. Do not claim fixes, deployment or measured lift until independently evidenced.

## Tooling in `$S`

- `gate-rust.sh <outdir> [steps]`: format, workspace clippy, both lib suites, 35 daemon integration suites and the Canon contract check under one hold of the build lock. Run it as `PMG_LOCKED=1 PMG_TARGET="$M/shared-debug-target" /usr/bin/lockf -k "$M/local-build.lock" bash "$S/gate-rust.sh" <outdir>`. Clippy stops at the first crate that fails, so get it clean first. The whole gate takes about 45 minutes on a quiet machine. The step `suite:<name>` runs one integration suite.
- `gate-ui.sh <outdir>` and `gate-swift.sh <outdir>`: the interface and Swift gates.
- `run-test-bin.py <test binary> [args]`: runs a cargo-built test binary with an isolated data root, the keyring off, and the installed app's signed speech libraries first on the loader path. See "Why daemon binaries die with signal 9" below.
- `detach.py <log> <command…>`: starts a long run detached from the session.
- `$P/serial-build.sh <worktree> <log> <cargo args>`: the only way to call cargo here, apart from `cargo fmt`. It serializes on the lock and turns iCloud materialization off.
- `pre-fix-*`: the working tree as it was at takeover, before any fix. `$P/henry-recovery.patch.gz` is the committed tree as a patch against the base.

### Why daemon binaries die with signal 9 on this Mac

Earlier handoffs treated this as a stale-inode quirk. It is not. `$M/shared-debug-target/debug/libonnxruntime.1.27.0.dylib` and `libonnxruntime.dylib` have an invalid signature on disk (`codesign --verify` reports "code or signature have been modified"), and macOS kills any process that maps them, sometimes several seconds into startup and always with an empty stderr.

- cargo puts that folder on the fallback library path, so a daemon test binary launched by cargo is killed.
- The daemon's run path is `@executable_path`, so `permagentd` started from that folder is killed. That made `tests/daemon_startup.rs` fail in the first gate run, although the daemon itself behaves correctly.
- Proof, all on 21 December: the same binary works from any other folder (even a hard link to the same file), works beside re-signed scratch copies of the two libraries, and works from the build folder once the loader prefers `/Applications/Permagent.app/Contents/Frameworks`.
- The runner uses the last of those, which changes no shared artifact. The repository's own `scripts/test-daemon.sh` takes the other route: it re-signs the libraries ad hoc after `cargo test --no-run`. The proof-pass wrapper `serial-build.sh` does not. Adding that step, under the build lock, would let cargo run daemon tests directly.

## Rules in force

- Never push: the repository is public. Never merge into release lines without asking.
- No owner data in commits, tests or outside requests.
- No side-effect probes on the host (screen, clipboard, input, launchd, prefs). Lookups only.
- Never print the daemon token. Never click keychain prompts.
- Workers never use `git stash`. Stop only processes you started, by PID.
- Never delete dogfood backups without asking.
