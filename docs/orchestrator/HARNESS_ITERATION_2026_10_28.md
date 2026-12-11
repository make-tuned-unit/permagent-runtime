# Evidence integrity iteration — October 28, 2026

## Product contract recovered before implementation

The authoritative outcome in `CODING_HARNESS_EXCELLENCE_DAG.md` is a high-trust,
provider-neutral orchestrator: bounded task DAGs, cheapest capable workers,
proportionate verification, measured learning, and durable goals and budgets.
Council, Spectral, the Decision Inbox, the existing goal engine and the run
ledger remain the product's mechanisms. This iteration introduces no parallel
scheduler or memory store.

The 30-task cost lane has a narrower target (at least 60% solved and at most
$0.03/solve). Its October 28 result, 19/30 at $0.515100006, meets that diagnostic
target. It does not satisfy the nine-area excellence contract or establish
held-out performance. The historical master DAG's statuses are not new
qualification evidence and are not being advanced by this repair.

The retained 0284a30 evaluator's read-only `program validate` passes on this
manifest and reports `p4_task_budget_boundary` active, `complete: false`.
Receipt: `permagent-runtime/recovery/harness-resume-20261028/master-program-validation.json`.
This validates topology/frontier only; it does not re-establish the historical
nodes' runtime evidence or graduate any area.

Important behavioral distinction: unattended best-effort landing is an explicit
headless benchmark policy. `orchestrator/acceptance_wiring.rs::landing_policy`
requires both headless auto-land and the environment switch. Interactive/app
sessions keep the default verification policy. Preserve this boundary; neither
benchmark score nor low price authorizes weakening production trust.

Read for this iteration:

- `CODING_HARNESS_EXCELLENCE_DAG.md`: outcome, nine-area gates, E0–E8.
- `CODING_HARNESS_MASTER_PROGRAM_DAG.yaml`: existing program frontier.
- `CODING_HARNESS_EVAL_LOOP.md`: M0–M7 defect cycle and replay before spend.
- `CODING_HARNESS_VERIFICATION_RESOURCE_POLICY.md`: focused gates and resource bounds.
- `CODING_HARNESS_QUALIFICATION_SCOPE.md`: earlier curated-suite ratings cannot
  be generalized to real Grow actions; missing/unequal evidence stays unrated.
- `CODING_HARNESS_CONTEXT_PACKET.md`: observable context projection, Spectral
  remains the durable memory source.
- October 27 cost-lane handoff and October 28 failure review: widening budgets
  and blanket withholding failed earlier experiments; preserve their evidence.

## Bounded repair sequence

This is an engineering/evidence record under the existing E1/E4/E6 program,
not an independent runtime DAG engine.

| Node | Dependency | Artifact and falsifying gate | State |
|---|---|---|---|
| V0 contract and failure classification | retained October 28 run | product contract above; 11-case review and raw traces in the runtime checkout's recovery directory | complete |
| V1 sequential verification statuses | V0 | regression tests demonstrate that a test failure followed by successful diagnostics cannot produce genuine verification evidence; safe chains/setup remain usable | focused and adjacent gates passed |
| V2 final-candidate reproduction identity | V1 focused validation | exact-tip execution, frozen script identity and retained output; test stale evidence, missing final verify and script replacement | script integrity tests passed; finalization queued |
| V3 truthful landing receipt | V1 focused validation | automatic authorization cannot assert a verifier pass it did not itself establish | scoped approval tests passed |
| V4 integrated/replay gate | V1–V3 | existing trust, landing, reproduction and replay fixtures; no paid provider calls | current patch adjacent/replay passed; finalization integration remains open |
| V5 bounded paired diagnostic | V4 | frozen control/treatment, actual requested/served model, full ledgers and task-level deltas; no hidden-test inputs | queued |
| V6 qualification | demonstrated candidate improvement | preselected held-out tasks, all nine areas over three qualifying runs, rollback evidence | not qualified |

## Current iteration evidence

V1's new tests ran against the old implementation: two regressions failed,
three matching controls/adjacent tests passed. The real subprocess test ran a
failing Python assertion followed by successful `pwd`; the old verifier treated
that as genuine evidence. Log:
`permagent-runtime/recovery/harness-resume-20261028/sequential-verification-before.log`.
The test build used `--lib --no-default-features --features rustls-tls -j1`;
this is not a default-feature product-build result.

The candidate change reuses command classification to refuse unguarded
sequential commands after recognized executable checks. It is bounded command
analysis, not a complete shell-language proof; complicated aggregators should
submit separate checks. No shell execution semantics or landing policy changed.

V2 has a first, separately testable candidate: verify the stored reproducer's
bytes before and after execution, refuse changed/redirected checks without
overwriting them, and clear earlier output when a later run is unavailable.
Tests cover weakened assertions, restored checks, self-modification, discarded
stale output, cross-candidate execution, and dangling-link restoration. Exact
final-candidate binding and the finalization barrier remain queued; this partial
repair does not establish them.

Finalization follow-up must reuse content-sensitive identity. The existing
`baseline_tests.rs::tree_hash` fingerprints HEAD plus porcelain status, so two
different edits to an already-dirty file can have the same fingerprint.
`after_turn::tree_content_hash`, already used by native verification receipts,
is the existing content-sensitive seam to investigate. Do not equate a status
fingerprint or goal-level latest result with evidence for an exact candidate.

Code-path review confirms two finalization seams to repair after the frozen
candidate's gates finish. `plan_landing` supplies the primary live worktree to
`evaluate_candidate`, whose current-candidate branch reads the goal-level latest
reproducer record. `judge_partner_tip` reruns the check, but also uses its live
checkout. The selector's existing `dir_bound_to_tip` already materializes an
isolated exact commit and rejects an unusable checkout; reuse that mechanism
rather than adding another runner. Preserve the distinction between a generated
expectation failing and a conclusive product regression.

Required falsifying cases for that follow-up: an earlier passing check followed
by a bad final commit; dirty files with a matching HEAD; a worker ending without
a final verify call; unavailable exact-tip setup; and script execution that
mutates its candidate checkout. A goal-level cached pass must not certify any
of those candidates. Native tracked-content hashing is useful for its existing
receipt scope, but excludes untracked files and is not by itself an isolated
execution boundary. Separately, `classify_run` currently lets `Exited(None)`
reach the failing-assertion classification; a signal termination needs an
inconclusive-result regression test before it can seed-validate a reproducer.

The finalization scope includes issue-provided snippets as well as generated
checks. `issue_observable::issue_reproducer_for` preferentially returns a
snippet whose status is not `NotRun`; neither source currently stores candidate
identity. Refreshing only the generated record therefore cannot close the
stale-evidence defect. Test stale snippet precedence explicitly, and require
fresh candidate-bound proof or unverified status for either source. Deferred
generation/seed work currently drains only in `reproduce_step::on_verify`;
workers that never call verify need a bounded finalization path too. Keep the
existing run limit and record an unavailable final check honestly when that
limit is exhausted. Use the existing candidate log and step journal for scoped
results instead of adding a parallel evidence store.

V3's receipt now says it was auto-approved by the unattended landing policy.
It no longer claims a durable verifier pass. Its authorization logic is unchanged.

Post-fix Rust execution passed: 13 focused tests, 262 adjacent verifier,
reproducer and approval tests, and the ignored `replay_slice_smoke` fixture.
The counts overlap and must not be summed as unique coverage. All gates used
the explicit library target with `--no-default-features --features rustls-tls`
and one Cargo job. This is not default-feature release-build qualification.
Exact commands, frozen source hashes, exit codes and logs are in
`permagent-runtime/recovery/harness-resume-20261028/evidence-integrity-verification.json`.
The focused gate took 2,597.66 seconds including a cold build and slow library
loads; its assertions ran in 0.34 seconds. Adjacent assertions took 9.67 seconds,
and replay assertions took 2.71 seconds. No paid provider calls were made.

Do not call an implementation-only repair a closed product defect. Per M0–M7,
retain the focused result separately from integrated and held-out evidence.
No threshold changes or release promotion are part of these local edits.

## V1 causal hypothesis

The verifier enables pipefail and detects certain unconditional-success tails,
but a command such as `pytest; git status` receives the status of `git status`.
The existing success-word list cannot establish the earlier test's result.
The October 28 SymPy 18211 trace exhibits this failure shape.

Pin the actual shell behavior and the verifier's evidence classification. Extend
the existing command-analysis seam rather than adding another test runner or
changing the worker's arbitrary shell execution semantics. Keep ordinary `&&`
chains, explicit immediate status propagation, and setup followed by a test
usable. Inconclusive aggregate commands must name the corrective action.

## Resource note

Initial free space was below the documented 8 GiB link-heavy build floor.
Removed only duplicate cached downloadable spaCy wheel bodies in pip's HTTP
cache after SHA-256 equality checks, retaining an identical copy of each wheel.
No installed environment, benchmark evidence or source was removed. The exact
13-file/6,235,596,293-byte cleanup receipt is retained at
`permagent-runtime/recovery/harness-resume-20261028/pip-cache-dedup.json`.
The focused Rust gate uses one Cargo job and an explicit library target, with
debug information and incremental compilation disabled to bound resources.

The first test compile passed compilation but increased swap enough to breach
the floor for the next compile. The existing external build sparsebundle was
mounted at `/Volumes/PermagentBuilds`. Two specifically identified generated
dependency directories are being copied there with per-file SHA-256 verification
before releasing their internal copies and linking the original paths. Receipt:
`permagent-runtime/recovery/harness-resume-20261028/build-dependency-relocation.json`.
The iCloud recovery session knows to preserve these links and leave the image
mounted. Source, installed environments, benchmark runs and recovery archives
remain untouched by relocation.

## Candidate binding follow-up (local gates passed October 29)

This candidate adds an optional content identity to both
reproducer sources, captures it before/after execution, and refuses acceptance
when the identity is missing, stale, or the live checkout is not the clean
committed tip. It reuses native tracked-content hashing and conservatively
refuses untracked inputs that are outside that identity. Historical records
remain readable but cannot silently become current proof. The partner path now
uses the existing isolated exact-tip checkout; cross-runs reject a changed
candidate after execution.

The primary worker-ended boundary now invokes the existing bounded snippet
and generated-reproducer runners before acceptance. Snippet claiming can use a
remaining run on a new identity after an earlier success, but does not repeat
an already attempted identity or reset the two-run/four-attempt limits. The
generated path reuses on_verify, including deferred work and its existing
eight-tip-run cap. Fresh generated evidence can supersede a stale snippet;
a current snippet retains precedence. Results are retained on candidate-log
entries, through the existing persistence path.

New tests cover stale/legacy evidence from both sources, byte changes under
identical porcelain status, untracked inputs, mutation during a cross-run,
run-limit preservation, stale-snippet precedence, finalization without a
worker verify call, and the full landing path after either a later commit or
an uncommitted edit invalidates an earlier pass. Existing landing fixtures now create real goal checkouts
instead of nonexistent paths. The frozen source passed all 10 focused
regressions, 373 adjacent tests, and one explicitly selected ignored replay
smoke test. Counts overlap and must not be summed as unique coverage.
Commands, exit codes, source hashes and logs are retained in
`candidate-binding-verification.json`. All gates selected the library target,
`--no-default-features --features rustls-tls`, and one Cargo job.
These are local implementation and integration results, not default-feature
release or held-out benchmark qualification. Recovery of in-memory reproducer state after daemon
restart and full release qualification remain separate open requirements.

The identity in this candidate covers the commit and tracked file bytes, with
untracked inputs refused and the stored reproducer script checked separately.
It also refuses index entries masked by assume-unchanged or skip-worktree.
A local Git/Python probe demonstrated both flags hiding changed executable
behavior while HEAD, porcelain status and the tracked-diff hash stayed equal.
The retained probe is `candidate-index-mask-before.json`; the new Rust
regression passed with the other candidate-binding tests. Inspection does
not clear or otherwise modify the worker's index flags.
It does not identify ignored dependency environments or interpreter versions.
In particular, repairing only an ignored environment does not change the
candidate identity, so duplicate-attempt suppression can prevent finalization
from retrying an earlier unavailable check. Do not describe this as complete
environment-bound verification. A follow-up needs an explicit environment
identity or evidence of a changed failure condition before retrying; blindly
retrying an unchanged failure would violate the existing resource policy.

Source review of deferred finalization follows `on_verify` through the existing
step journal, goal-parent accounting session and `AccountedFastCompletion`
provider reservation path. It does not introduce a fresh budget envelope.
The passing adjacent reproducer-module tests include existing parent/child
accounting fixtures. These results do not close the task-budget DAG's
outstanding integration and recovery qualification.

The focused gate took 1,648.31 seconds including compilation and macOS loader
startup; assertions ran in 2.55 seconds. Adjacent and replay commands completed
in 23.74 and 3.48 seconds respectively. A diagnostic exact local copy listed
7,541 tests successfully; that listing is not assertion evidence and does not
establish the cause of the original loader delay. The original process was
left intact and all three gates exited successfully. No new paid benchmark
calls were launched for these gates.
