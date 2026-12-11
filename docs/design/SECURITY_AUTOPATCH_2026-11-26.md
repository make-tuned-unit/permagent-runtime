# Security auto-patch: finding, verified fix, one tap to ship (2026-11-26)

Owner ask: when the Guard finds a security flaw, an external coding agent patches it, the
patch is verified, and the owner ships it with one tap. Nothing merges or pushes without
that tap.

## Map of what already existed (and is reused)

- **Findings.** The Guard is `goose-server/src/strix.rs`. A sweep scans one project, folds the
  SARIF results into `projects.metadata_json.strix_findings` (`reconcile`), and returns
  `rec.fresh`: findings never seen before. Closed findings that reappear are not fresh, which
  is the natural first layer of dedupe. `guard_status` is a read-only bridge; there is no
  second findings store. A finding id is `rule:location`.
- **Goals and workers.** A goal is a `cards` row (`card_type = 'goal'`). `insert_roadmap_goal`
  creates it Ready; `dispatch_after_roadmap_insert` nudges the single arbiter
  (`eligible_ready_goals`: pause tag, spend governor, Ready column). `dispatch_goal_fn` picks a
  worker (`claude_code` and `codex` are roster keys backed by the external CLI engine, which
  runs in an isolated worktree on `goal/<run_id>`).
- **Verification and review.** After a goal reaches Review, the verifier hook
  (`verification/mod.rs`) runs, writes `dispatch_evidence.verdict`, and runs the independent
  different-family reviewer (`independent_review`). A failed verdict requeues the goal through
  `goal_refinement::apply` (bounded rework budget).
- **Decisions and landing.** Review mints an `approve_review` decision. Approve runs
  `land_approved_goal` (fast-forward only, local); reject sends the work back. A DB trigger
  blocks any goal entering Complete without an answered approve decision. An unseeded
  `action_class` resolves fail-closed to tier 2, the owner alone.
- **Agent health.** `agent_health::record` per agent id; the Guard's id is `strix`.

## What was added

One pure module, `goose/src/security_autopatch.rs` (settings, fingerprint, trigger, task
template, gate evaluation, ledger, copy), and one daemon module,
`goose-server/src/security_autopatch.rs` (pitch, gate runner, one-minute pipeline tick).

1. **Trigger.** After each sweep, `pitch` runs over `rec.fresh`. Severity at or above the
   project's `security_autopatch.min_severity` (default medium) earns ONE goal tagged
   `security_fix`. Dedupe is a ledger in project metadata keyed by an 8-hex fingerprint of
   CWE-or-rule plus the normalised path (line numbers ignored), so a rescan, a drifted line, or
   a rejection never makes a second goal. `security_autopatch.excluded = true` or
   `enabled = false` silences a project.
2. **Priority and worker.** `eligible_ready_goals` sorts security goals first (the existing
   arbiter, no second one). `dispatch_goal_fn` pins `claude_code`, else `codex`, by the probe
   cache; with neither available it refuses plainly and the goal waits. The pause tag and the
   spend governor still apply, and a wait is reported after 30 minutes.
   A cap applies in the same arbiter: one security worker per project and two overall
   (`max_in_flight`, `PERMAGENT_SECFIX_MAX_GLOBAL`); the rest queue by severity, then age.
3. **Assignment.** The goal description is the template: surgical, test first, full suite,
   verification report, commit trailer `Guard: fixes <id>`, no push. Scanner text is quoted in a
   length-capped `<<<UNTRUSTED ... >>>` block with fences neutralised.
4. **Gates (all must pass; a gate that never ran counts as failed).** Tests pass on the branch;
   the new test fails on the base (base worktree plus the branch's test files) and passes on the
   branch; a Guard re-scan of the branch worktree no longer reports the fingerprint; the diff is
   at most 5 files and 200 lines (configurable; larger needs the worker's "Why this is larger"
   explanation and is flagged not surgical); the independent reviewer approved and is
   cross-family. The result is stored in the protected `security_fix` card key, bound to the head
   commit. Failure retries once (rework budget set to 1), then stops, tells the owner, and the
   ledger records it.
5. **Ship card.** Minted only after the gates pass: an `approve_review` decision, headline
   "Ship security fix?", tier 2. Approve uses the existing landing; reject cancels the goal and
   writes the ledger so it is never offered again.
6. **Health.** Stage is on the card (`created, working, verifying, ready, retrying, failed`).
   Waiting, stuck and stopped states file an Attention briefing and a failed outcome on the
   Guard (`strix`) health row, so the roster shows it.
7. **Fail-closed backstops.** The standard review card is suppressed for security goals. The
   approve effect and `land_approved_goal` both refuse a security goal without a passing gate
   record for its current head. The completion path never pushes a security worktree (marker
   file in its git dir).

## Known limits

- The worker commits on `goal/<run_id>`; `security/<short-id>` is a local alias created when
  the gates pass. Renaming the real branch touches every goal-branch consumer.
- The base-versus-branch run needs the base to build; a project whose dependencies are not in a
  fresh worktree can report a false "fails on base". It then fails the gate (safe side).
- The roster row is the Guard's, not a new agent, to avoid growing the prompt feature table.
