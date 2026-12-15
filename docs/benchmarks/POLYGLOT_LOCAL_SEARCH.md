# Local repair after a failed Python proposal

This follow-up uses all 34 frozen compact first answers in commit `a12272943`. We inspected prior failures, including a reversed argument pair in list-ops, before designing the general repair operators. The original 34 exercises, generated answers and tests are development data. This cannot establish performance on unseen problems or be compared directly with the Aider leaderboard.

Before measuring, freeze the implementation and these rules.

1. Reuse each exact first proposal. Include all 34 original calls and their input and output tokens. No model, API or external service participates in the repair step.
2. Load the original unittest modules into a sandbox with the proposal. Use passing and failing test line coverage to rank likely fault locations. An incomplete, timed out, unimportable or unsupported module earns no solve.
3. Try up to 12 single-expression edits per task. Operators cover argument order, numeric boundaries, arithmetic and logical operators, comparisons and iteration order. Generate edits only from the subject file. Never copy test constants, rewrite tests, look up reference answers or change the operator set based on outcomes.
4. Require the first candidate passing the entire suite twice in fresh processes. Regrade it using the original pinned grader and require all expected tests and changed code. Record all attempted hashes and failure counts. No manual selection or extra pass if the grader disagrees.
5. Report complete solves out of 34, candidate count and original tokens including failures. The search uses CPU and visible tests. Passing the supplied suite does not rule out overfitting. The test and proposal share an interpreter inside each sandbox.

To reproduce with Apple Command Line Tools on macOS, obtain the pinned Python fixture described in [public evidence](PUBLIC_EVIDENCE.md), then run from the repository root with `practice` set to the fixture's `python/exercises/practice` directory.

```sh
first=scripts/bench/results/polyglot-python-20261214
/usr/bin/python3 -B scripts/bench/polyglot_local_search.py --practice "$practice" \
  --first "$first" --replay "$first/local-search"
```
