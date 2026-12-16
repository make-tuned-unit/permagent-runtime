# QuixBugs Python · local repair

This is a test-visible program repair evaluation with no model inference. The repair engine was frozen in `02cd71ffd` before obtaining this dataset. Its operators were developed after inspecting earlier Aider Python failures. This evaluation does not measure autonomous coding, multi-file work or model routing.

Use all 40 Python subjects from [QuixBugs revision 4257f44](https://github.com/jkoppel/QuixBugs/tree/4257f44b0ff1181dedaedee6a447e133219fcebf). Verify input blobs against the pinned index. Adapt the upstream Python tests to the terminal tool's unittest loader. Preserve the Python assertions and order, expand JSON parameters into individual methods, inline the supplied Node helper, and express the square-root tolerance as an absolute difference. Exclude the two cases skipped in the upstream default configuration, one each in knapsack and levenshtein. This gives 276 cases. The upstream pytest runner itself is not used.

Use the default search budget of 12 one-edit candidates on every task. No patches by hand, test edits during search, new search operators, reference lookup during search or task exclusions. A candidate must fix a failing baseline and pass the complete adapted suite twice in fresh sandboxed processes. The macOS worker enforces a four-second wall limit, three CPU seconds and a 256 MiB resident memory limit per run. Incomplete baselines, failed controls and tasks already passing cannot earn solves. Keep all 40 programs in the denominator.

After completing all searches, run the reference solutions on the adapted tests as positive controls. Separately count proposed fixes whose parsed Python syntax trees match the supplied reference. A different syntax tree can also be correct. Passing the supplied tests alone cannot establish general correctness.

Repeat the workflow through the rebuilt CLI in isolated directories. Require the same output diff, exit status, edit count and state, unmodified files and no profile. Keep the original measurement if a cross-check fails and investigate the discrepancy.

## Reproduction

Run from the repository on macOS with Apple Command Line Tools. Read the scripts before running third-party code. Tests and submissions share a Python interpreter in a sandbox. The adapter is intended for trusted benchmark fixtures.

```sh
set -e
suite=$(mktemp -d)/quix
git clone https://github.com/jkoppel/QuixBugs.git "$suite"
git -C "$suite" checkout --detach 4257f44b0ff1181dedaedee6a447e133219fcebf
results=scripts/bench/results/quixbugs-python-20261215
/usr/bin/python3 -B scripts/bench/quixbugs.py --suite "$suite" --replay "$results"
/usr/bin/python3 -B scripts/bench/quixbugs.py --suite "$suite" --replay "$results" --binary target/debug/permagent
```
