# Henry handoff · 21 December 2026

This replaces the 20 December text. The file keeps its name because other notes point at it.

**Status when this was committed:** everything is committed locally, gated and reviewed. Nothing was pushed or merged. On the evening of 21 December the owner approved installing this build over `2c730463a` once it was packaged and Permagent was idle. That approval covers this build only. To see what is running now: `python3 -I $M/phase5-recovery.OnkASE/check-hub.py`.

**A phone code goal will probably still not reach approval.** The scope fix below removes one blocker. Two older ones remain, B1 and B2 under "Next work", and no such goal has ever been run end to end. Settle both before the device rehearsal.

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

**Evening.** A third commit locks the card keys that steer verification on owner code goals. `cards::update_card` and `merge_card_metadata` refuse to add, change, null or drop `completion_checks`, `completion_checks_source`, `verify_escalation`, `goal_type` and `independent_review` on a goal whose binding is an owner-approved project-code contract. The check runs inside the existing write transaction and uses the same lookup as the claim. Ordinary goals stay editable. Before this, a paired phone's token could switch off or replace the verification of a goal the owner had approved. The commit also closes three of the test gaps found in the second one.

**Night.** Two more commits.

- **Code goal scope.** Verification grades a goal against its `declared_paths`. Nothing in the app ever set that key, and without it the verdict stops at "uncertain" while Approve requires "pass". Creation now records the whole project (`["**"]`, `OWNER_CODE_DECLARED_PATHS` in `goal_attempts.rs`) in the contract and on the card. The claim and the landing require the two to match, and the freeze covers the key. Every place the owner approves such a goal states the scope: the iPhone sheet and Mac Decisions through `preview()`, and the Home card through a new `scope` field on the brief. `an_owner_approved_code_goal_reaches_the_pass_that_approve_requires` (`verification/mod.rs`) takes a goal from the real creation function through verification with a stubbed model and reviewer. Its control removes the scope, keeps the other three grades at pass, and ends at "uncertain". The test cannot see B1 or B2.
- **Grow lifecycle test.** `growth_actions_wiring` failed in the freeze gate. Alone on the same binary it failed 4 of 7 runs, at two assertions, while other work had the load average between 30 and 90. One was a 100-poll limit that ran out while the review was still running. Which step was slow is not proven; load fits. The other was a response that mixed the finished review with the counts from before it (deferred item 16). The test now waits up to 60 seconds and reads once more. No product code changed.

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
2. **Install.** Approved on 21 December for that night's build, ahead of the device rehearsal. Later builds need their own yes.
3. **How far to lock down a paired phone (open).** Ruled on 21 December: paired-device tokens must lose the ability to change verification settings, and "the iOS app needs to remain powerful but secure". Two questions from that evening are unanswered:
   - Build a Face ID gate for powerful phone actions plus a default-deny allowlist for device tokens, starting with the allowlist?
   - Is the paired-browser Command Center (`/ui/#claim=…`) in use? It holds the same full device token as the phone and calls far more routes, so an allowlist sized for the phone would break it.

   See "What a paired phone can do today" below. Nothing has been built for this yet.

4. **What may an owner code goal change? Ruled 21 December: any file in its project,** shown in the approval preview and locked on approval. The night commits implement it. The consequence: the path check can no longer flag a change outside the task, so that rests on the two independent reviews. Also tell the owner:
   - "Any file" includes the tests, build scripts and CI that check the goal.
   - Each approved goal can pay for two independent reviews, the hook's and then the native one.
   - The first review can park finished work. There is no "review again" or "accept this work", so a lasting cause (such as only one model family being configured) pays for a worker and parks again on every retry.

## Next work: B1 and B2, before the device rehearsal

Both predate this candidate. The review is `$S/review/opus-review-code-goal-scope.md`.

- **B1. A worker that commits its own work ends at "uncertain".** Confirmed by reading. The verifier needs `work_base_commit`, which a Git hook records at the worker's first commit. `resolve_internal_isolation` (`goal_engine.rs`) installs the hook files and drops their path, and the worker's shell builds its Git settings with `worker_git_env(None)` (`goal_worktree_git_env`, `developer/shell.rs`), so `core.hooksPath` is never set and the hook never fires. The brief tells the worker to commit. Only a goal whose first commit is the daemon's own checkpoint gets past this. Likely fix: `goal_worktree_git_env` passes the worktree's `permagent-base-hooks` directory when it exists. Write the failing test first, with a commit made through the worker's shell environment. It changes the Git environment of every internal worker, so it needs its own review.
- **B2. The local grader will probably fail the "evidence" question.** Inferred. Nothing writes `claimed_evidence`, so the prompt always says "(none provided)", and all three recorded real runs failed that question, on `qwen2.5-coder:7b` (the default is `qwen2.5:7b`). Settle it with one real goal on a sample project.


## What a paired phone can do today

Found on 21 December by reading the code, not by trying it. All of it predates the candidate and applies to the installed app.

- **Typed chat runs commands.** A chat turn from the phone runs the agent with the enabled extensions. The default one, `developer`, has shell and file editing. Tool approval is `GooseMode::Auto` by default and the live profile does not set it, so nothing asks for confirmation. The voice side-effect gate does not apply to typed chat. Someone holding the unlocked phone needs no token for this.
- **A device token opens almost every route.** That includes `POST /config/extensions` (stores an extension definition, which can name a program to run), `POST /config/upsert` (any setting), the project `build_command`, the verification allowlist (`PUT .../verification-approval`), verification commands on ordinary goals, and the stored verdict in `dispatch_evidence`.
- **The reply route cannot tell who is calling.** `require_daemon_token_header_or_query` (`middleware/auth.rs`) authenticates the token but does not insert `AuthPrincipal`, so any per-device rule on chat needs that fixed first.
- **Today's protection** is revoking the phone from the Mac (`/api/devices/{id}/revoke`).

`$S/review/device-allowlist-scout.md` lists every request the phone and Watch make, the fields that need their own rule, and where the check would go. `$S/review/device-token-verification-scout.md` lists the verification write paths.

## Deferred, most important first

Backend (details in `$S/review/opus-review-rust-round1.md`):

1. **Device tokens and verification settings.** Ruled, not built; waits for decision 3. The third commit closes the card keys on owner code goals only. Still open to a device token: the project `build_command`, `build_timeout_secs` and `independent_review`, the verification allowlist, the same card keys on ordinary goals, card `declared_paths` on ordinary goals, and `dispatch_evidence` with the stored verdict, which is the only verification evidence the owner-review landing check reads. The native review job and the owner's approval still apply to a forged verdict. Details: H2 and P1 in `$S/review/opus-review-freeze-verification-keys.md`, and the table of lower-severity keys in `-round2.md` beside it.
2. **Other unfrozen metadata** (`tags`, `depends_on`, `write_scope`, `dispatch_*`, worker tier). The reviewer walked each key and found stalls and cost effects only, because landing still needs the native owner review against the frozen contract.
3. **`band_for` fails open on a non-finite ceiling.** Unreachable today, since every production producer goes through `load_budget_config`. A future producer that bypasses the loader would read as under budget.
4. **The phone approval flow holds `AUDIT_GATE` across up to two 10-second Git calls** (`briefs.rs`: `prepare`, `request_audit`, `resolve_code_anchor`). Resolve the anchor before taking the gate.
5. **`insert_owner_project_code_goal` is `pub` and trusts its caller's actor and channel.** Its SQL does not bind the decision to this contract, so a decision id could be reused. The only caller requires the Master principal or a matched Tier-2 approval.
6. **Git checks run before `BEGIN IMMEDIATE`** in `goal_transition.rs`. The transaction re-checks only the path. Exploiting the window needs write access to the repository.
7. **`initial_git_head` is never updated in production code,** so the new landing head check always passes today. It is a cheap invariant, not yet a protection.
8. **A project root with a trailing slash** would be accepted at creation, where roots are compared as paths (`goal_transition.rs` near line 3917), and would then fail claim and landing, because the contract stores the raw string (near line 3949). Not reachable today: the only caller passes a canonicalized path (`briefs.rs` near line 868).
9. **Audit P2 items left open:** a lookup error swallowed by `unwrap_or_default` and an unchunked `IN` list in `routes/decisions.rs`; `idx_sessions_spend` is created on the second boot after an upgrade, not the first.
10. **Tests that would not fail if the fix were reverted:** the internal-engine restriction, the `card_type` join, the `forget_approval` timeout branch, the worker cache clear, and the loader wiring for non-finite ceilings (the `parse_ceiling` test passes even if the loader stops calling it). The landing head check is now covered by the second commit.
11. **Gaps in the new owner-code tests** (`$S/review/opus-review-owner-code-test.md`):
    - Closed by the third commit: the edited description, the edit made after a successful claim, and this fixture's inherited Git environment and hooks. Neighbouring fixtures still inherit both.
    - The freeze has no test through the HTTP route, none with a real dispatch or escalation write in place, and none for the `authority` or `task_id` clauses of the binding lookup.
    - `independent_review` is spelled separately in `goose` (the freeze) and `goose-server` (`REVIEW_GATE_KEY`, the reader). Renaming the reader's constant would silently miss the freeze.
    - Not covered at all: the dispatcher's pre-claim check, the worker and verifier, the checks in `native_owner_review::request` before the preflight, `land_native_review_binding` with `revalidate_review_binding`, and headless auto-land.
12. **One flaky test, not caused by the candidate.** `run_end_salvage_sweep_skips_a_goal_whose_completion_is_in_flight` (`orchestrator.rs` near line 95185) failed once in a full run while the load average was above 70 from unrelated work: the sweep attempted the goal and did not land it. It passed 5 of 5 times alone on the same binary and passed in the full re-run. `$S/review/flaky-salvage-sweep-scout.md` traces the path. The cause is not established. Two exposures are confirmed by reading: its verify step runs a real `cargo test` of a fixture crate against the real `~/.cargo` under a 90-second limit, and it reads the process-wide headless policy slot without the `headless_dispatch_policy` serial key that the tests which install a policy take. Its four sibling tests share both. The commit's changes to `orchestrator.rs` are all outside this path.

13. **A second flaky test, not caused by the candidate.** `reply_outcome_preserves_failure_at_cap_and_allows_real_recovery` failed once in `$S/gate-rust-5/` ("Tool read is not available on a voice turn") and passed 5 of 5 alone. Likely cause, read but not proven: test databases mint identical session ids, and the voice-origin registry (`voice_origin.rs`) is process-wide and keyed by that id.
14. **Protected-key checks treat an explicit null as missing.** `auto_land_headless_goal` gates on the mere presence of `unverified_reviewer_approval`, so a null passes the protected-key check there. Only a headless session with the auto-land policy is exposed. Item 6 of the same review suggests comparing presence, as the new freeze does.
15. **`goal_a2a::append_meta_array` can lose updates.** It rewrites the whole metadata row from an unlocked read. Move it to the compare-and-swap that `persist_card_meta` uses.
16. **The Grow board can mix two moments.** `get_actions` (`routes/growth_actions.rs`) loads the project's stored counts first and asks whether a review is running afterwards. If a review finishes in between, one response shows the new review with the old counts. The next read is correct. Fix: check whether a review is running before loading the project.

iPhone and Watch (details in `$S/review/opus-review-swift-ui-round1.md` and `-round2.md`):

1. **Stale Watch chat copies.** A durable chat failure, `chatReset` or `resolveProject` reply that arrives late can end an in-flight turn, wipe a fresh reply or overwrite a newer choice. `finishedChatIds` lives only in memory and is not set on failed turns. All of this predates the candidate.
2. **After a Watch app relaunch, a queued "couldn't save" reply is dropped silently.** The id lives only in memory. Showing the notice for any unmatched failure would also show stale failures after a successful retry, so it was left.
3. **One spurious reconnect** if the phone is suspended between ping and pong. Harmless.
4. **`var type`** (audit item 9) and the `hasContentPending` observation (audit item 7). Harmless: decoding goes through the wire enums, and a 10-second cap already bounds the background task.
5. **Tests:** move the Watch id de-duplication (transcript, chat delta, save note) into pure functions in `Shared/WatchBridge.swift` and unit-test fail, retry, duplicate.

Mac interface (audit items 10 and 11 in `$S/review/audit-frontend-swift.md`): a memo that is defeated (performance only), a ResizeObserver that detaches (cosmetic, older), and tests that `poll` and `activeIds` skip while the document is hidden.

Longer-running gaps from the 20 December handoff still stand: the local passive-report recheck has no independent verifier, `live_commit` is intentionally absent, and a pilot (phone-to-Mac latency, offline recovery, worker start, cost, regression rate) waits for the rollout.

## Test record

**Night commits.** Gated tree `560ad6f9a5ee3f7b05f3bc684741227ab9c28aca`: the freeze, the Grow test and the scope change together. The last committed tree differs from it only by this file. Logs are in `$S/gate-rust-9/` and `$S/gate-ui-3/`. No iOS file changed, so the Swift results carry over from the first commit.

- `cargo fmt --all -- --check`, `git diff --check` and workspace `cargo clippy --locked --all-targets -- -D warnings`: passed.
- `cargo test --locked -p permagent --lib`: 9,469 passed, 0 failed, 21 ignored, in two processes that together ran all 9,490 listed tests.
- `permagent-daemon --lib`: 1,750 passed, 0 failed, 8 ignored.
- Daemon integration suites: 35 of 35 passed.
- `growth_actions_wiring`, five more runs alone on the same binary: 5 of 5 passed, with the load average between 11 and 15. That is quieter than when it failed, so it does not show the test holds at a load of 90.
- Mac interface: `tsc --noEmit` passed. Full `vitest run`: 7,822 passed, 0 failed, 4 skipped. `npm run build:desktop` passed.
- `canon contract check`: all 38 behavioral contracts passed. `canon review --plan --json`: 0 removed routes, 0 skipped, 0 unread, 0 respelled.
- Not tested: a real owner code goal from request to landing, and physical devices.

**Third commit.** Gated tree `40cd17991bcf6858a2f70362525b7cd4291fca0e`, which is the second commit plus the three Rust files. The committed tree differs from it only by this file. No interface or iOS file changed, so those results carry over from the first commit. Logs are in `$S/gate-rust-7b/`, run with `gate-fast.py` in its low-memory layout.

- `cargo fmt --all -- --check`, `git diff --check` and workspace `cargo clippy --locked --all-targets -- -D warnings`: passed.
- `cargo test --locked -p permagent --lib`: 9,468 passed, 0 failed, 21 ignored, in two processes that together ran all 9,489 listed tests. Both flaky tests (deferred items 12 and 13) passed.
- `permagent-daemon --lib`: 1,749 passed, 0 failed, 8 ignored.
- Daemon integration suites: 34 of 35 passed. `growth_actions_wiring` failed, was reproduced alone, and is fixed by the next commit.
- `canon contract check`: all 38 behavioral contracts passed. `canon review --plan --json`: 0 removed routes, 0 skipped, 0 unread, 0 respelled.
- Failing-first evidence: `$S/w2b-freeze-red.log` (three keys), `$S/w2b-null-red.log` (explicit null) and `$S/w2b-goaltype-red.log` (`goal_type`). There was no separate failing run for `independent_review`. It goes through the same test loop, and the reviewer agreed the earlier runs carry over.
- `$S/gate-rust-5/` is the full gate on the earlier three-key version, with one flaky failure (deferred item 13).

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
- **Third commit:** three rounds by Opus, all read-only (`$S/review/opus-review-freeze-verification-keys.md`, `-round2.md`, `-round3.md`). Round 1 found that `goal_type` defeated the freeze, round 2 found the same of `independent_review`, and round 3 returned APPROVE on the final diff. Round 2 also found decision 4.
- **Night commits:** round 1 by Opus returned CHANGES_REQUIRED: the Home card did not show the scope, the new test had a check that could never count as proof, and this file claimed too much. It also found B1 and B2. Round 2 returned APPROVE on the final diff, with no new defect (`$S/review/opus-review-code-goal-scope.md` and `-round2.md`).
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
- `gate-fast.py <outdir> [steps]`: the same Rust tests as `gate-rust.sh`, split so independent parts run side by side: the core suite as 4 processes beside clippy, then the daemon suite, then the integration suites built 8 at a time and run 4 at a time. It uses no more test threads than a plain run and checks that the shards add up to the binary's own test list. Run format, `git diff --check` and Canon separately. Same lock and environment as above.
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
