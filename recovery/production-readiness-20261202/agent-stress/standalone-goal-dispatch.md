# Unattended goal dispatch on the Apple Silicon candidate

An owner added a goal to a fresh project through its board. The previous candidate selected the installed Claude Code worker, charged an attempt, and returned the goal to Ready before the CLI could start. Board and passive Guard goals can originate outside a chat. The CLI requires a durable budget task ID, and these standalone goals had none. [Original failure](standalone-goal-prefixed.json)

Each standalone goal now uses its own stored card ID as the accounting boundary. The dispatch claim saves that ID alongside the worker selection. Retries and worker sessions share it, including after a restart. Goals created inside a chat retain their existing budget identity. Errors looking up a specified parent session still prevent launch.

| Ordinary product entry point | Observed result |
|---|---|
| Add a goal to the roadmap | The installed Claude Code 2.1.334 process used its Write tool to create the requested checklist in an isolated Git worktree. Its closing sentence and a commit belonging to that worktree reached the goal card. The isolated project's main branch retained the original commit. [Board receipt](claude-board-candidate.json) |
| Enroll a local report in Guard | A synthetic local advisory started a worker automatically. Claude Code read the fixture's dependency manifest, edited a fictional package version, and added a regression test. The candidate recorded the resulting branch commit and the worker's summary. Running that test separately failed against the fixture's original pin and passed against the worker's pin. The same goal and budget survived restart. [Guard receipt](claude-guard-candidate.json) |

Both runs used candidate daemon SHA-256 `41de1a4c7f273d14032fd332e1cf5cc2b91acadca6c21659e1e08f7347053a15`. The worker, Git changes, app routes and persisted evidence were real. A loopback Messages API fixture scripted the tool choices and summaries. The Guard card returned to Ready to request verification. A model-authored repair with an independent in-product verdict and an actionable owner decision remains a release gate. These runs had no external network access or publication. [Reproduction harness](claude-roadmap-goal.py)

The first two CLI commits also contained three machine-generated settings or bridge files. The candidate moved that setup into the private Git administration directory. A fresh board run on daemon `5581a906…` changed exactly `release-check.txt` on the worker branch and kept the original project commit. The owner's goal remained Ready after restart. [Clean patch receipt](claude-board-clean-patch.json)

Candidate daemon `2c35645b…` then performed its own offline check. A watched synthetic advisory triggered the installed CLI, which changed exactly the dependency pin and its regression test. The daemon copied the worker’s exact commit into a disposable Git checkout, launched the fixed Python unittest command in the operating-system sandbox and recorded one exercising check. The comparison failed against the base and passed on the patch. After restart the goal was in Review with the same commit and receipt. A second worker committed an empty test module. The daemon refused verification and the card reopened in Ready with an explanation. Both runs used scripted model responses and kept the project’s original branch intact. [Passing check](guard-native-pass.json) · [Empty-suite refusal](guard-native-empty-suite.json)

Run on macOS with the installed `claude` CLI available to the harness. Provide the candidate launcher (including its local runtime libraries), the corresponding daemon executable for hashing, and a receipt destination. The harness creates a fresh project and profile and removes its scratch at exit.

```sh
python3 claude-roadmap-goal.py --flow guard --launcher "$CANDIDATE_LAUNCHER" \
  --daemon "$CANDIDATE_DAEMON" --receipt /tmp/guard-worker.json
```
