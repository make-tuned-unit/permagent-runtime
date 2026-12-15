# Full and compact Python proposals · 2026-12-14

This protocol compares the system prompt in two modes of the Permagent single-file proposal helper. The setup check used only a synthetic square function. All outcomes from this run are development evidence. Ten of the 34 problems also appeared in an earlier pilot. No training-set exclusion is assumed.

Use every Python exercise in [Aider Polyglot revision 7e0611e](https://github.com/Aider-AI/polyglot-benchmark/tree/7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f/python/exercises/practice). Pin every source, test, config, example and documentation blob in the fixture index. Each input consists of the original solution stub and the introduction if present, instructions, and optional appendix, in that order. Exclude hints, example solutions, tests, results and feedback.

Use one fresh Permagent 1.31.0 CLI session per exercise and profile with Qwen2.5-Coder 7B on local Ollama, temperature zero, 180 seconds, one turn. The profile is the only deliberate change to inference. Full retains the normal system template. Compact uses a dedicated Python editing template. Both share the same user prompt and recipe instructions. The CLI adds ordinary per-session metadata. Reject changed templates and calls using unexpected models. Run full on even zero-based indices, compact on odd, compact on even, then full on odd, in alphabetical task order within each block. Time is descriptive because prefix warmth and system load vary.

Use the first Python or untagged fence, or raw text when unfenced, as a whole-file replacement. Run the unchanged upstream unit tests against that replacement in an isolated process. Never repair a proposed answer. Require a changed file, all expected tests, no skips and no failures. Missing, malformed, timed-out and interrupted attempts count against the original denominator. Validate reference solutions and unimplemented stubs before reporting. Report any fixture problems. Keep all 34 in scope.

Primary endpoints are first-pass solves out of 34 and total input plus output tokens across all attempts divided by solves. Report paired disagreements, exact two-sided McNemar probability and paired bootstrap intervals with seed 20261214 and 10,000 resamples. Report API charges separately from inference time and energy. No savings claim when accounting is incomplete.

Secondary simulation only. Given a trusted binary check, retain the first proposal on success and try the opposite profile on failure. Reuse the already generated independent answer and charge every attempted call. Show both orders. This is an offline estimate with a test oracle, not a deployed multi-model router.

This is a Permagent experiment on the Python track. Aider's leaderboard spans 225 tasks and six languages and permits a second turn with test feedback. Our unittest adapter and single-turn proposals do not replicate that protocol or test autonomous repository work.
