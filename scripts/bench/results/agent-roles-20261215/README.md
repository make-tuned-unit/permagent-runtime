# Agent task checks · 15 December 2026

**23 distinct roles exercised.** The rebuilt runtime and the focused Watcher tests passed 640 checks. Two optional Librarian tests require a preinitialized Brain and model and were skipped. Another 410 UI checks passed across 36 files, along with four offline checks of the Council scoring rules.

The counts cover 13 background workers, 10 dispatch entries and 12 World characters. Librarian, Steward, Guard and Financier appear in both the worker and dispatch lists. The Steward uses both `steward` and `git_steward`. World adds Henry, Reader, Trader and Picker. The tests distinguish worker detail pages from dispatch pages even when they share an ID.

[Recorded measurements](metrics.json) include timing distributions by row and test group, the installed daemon digest, the held-out forecast scores and the initial Librarian miss. Runtime tests used source revision `a1fb1b777`. HTTP and model scenarios used the **installed December 10 daemon** in temporary macOS profiles. The fixes in this checkout have not been installed in the desktop app.

## What each role demonstrated

The native column counts passing behavioral tests. The four external adapters share 17 engine checks, counted once in the total. A further 38 checks cover common health reporting.

| Role | Native | Evidence and boundary |
| --- | ---: | --- |
| Henry | 22 | Selected by capability, cost and load. Respected a paused roadmap and avoided duplicate dispatch. |
| Scheduler | 42 | Two one-time jobs fired once each across suspension and shutdown. Both paused controls stayed idle. Sessions survived a second restart. |
| Librarian | 78 | Local MiniCPM produced searchable descriptions. The manual ticket lookup ranked first after restart. A scheduled batch exposed a name error, detailed below. |
| Steward | 37 | Reported a dirty repository and produced one briefing without changing Git status. Tested merged, protected, dirty and unpushed branches locally. |
| Initiative | 26 | Three repeated commands yielded one proposal. It survived restart without duplication. Failed and sensitive commands were filtered. |
| Watcher | 7 | Named stale cards, excluded recent, archived, completed and other-project cards, suppressed duplicate evidence and bounded text. |
| Onboarding Coach | 14 | Suggested unused features, excluded engaged features and preserved usage through ID migration. |
| Grower | 81 | Waited for a complete window and correctly judged a synthetic rise from 100 to 160 daily views. Checked sample size and confounding changes. |
| Playbook | 14 | Two answered decisions yielded one source-linked project hint. Reopening reused it without a second model request. The model reply was scripted. |
| Concierge | 12 | Checked legacy inbox classification, draft approval and refusal of mutating mail tools. No live inbox was connected. |
| Guard | 8 | Checked defensive review decisions on synthetic evidence, including failed checks and mismatched revisions. No live scanning. |
| Financier | 29 | Tested research inputs, ranking constraints, rejection of unsupported results and the absence of order-placement tools. |
| Forecaster | 40 | Tested forecasts against 1,344 held-out synthetic observations and verified insufficient-history and unsupported-claim handling. |
| Council | 46 | No provider calls before approval. Two scripted seats produced four opinions, a chair report and a persistent owner action. The local model trials below also scored the text and the saved task. |
| Reader | 47 | Extracted text from PDF, DOCX and text fixtures, handled garbled input and bounded page and text volume. No live camera test. |
| Trader | 22 | Read simulated balances, reported stale data, required owner approval and respected stop conditions. No trading service was started. |
| Picker | 21 | Tested data parsing, duplicate ticker handling, selection rules, quantities, prices, dates and stable identifiers. No market order was submitted. |
| Permagent | 17 | Exercised internal worktree isolation, failure recovery, completion evidence, watchdog behavior and the worker's closing message. |
| Reviewer | 22 | Detected tracked and untracked edits, rejected incomplete approvals, checked reviewer independence and escalated uncertainty. |
| Claude Code | Shared | The installed CLI also completed a real file edit using scripted loopback model replies. Only the requested file changed. |
| Codex | Shared | Validated installed CLI flags and replayed a marker task through the Codex route using a stand-in executable. |
| Cursor | Shared | Validated installed CLI flags and exercised its noninteractive prompt, sandbox and review options with the marker task. |
| Antigravity | Shared | Validated installed CLI flags and exercised its print, edit and sandbox options with the marker task. |

## Accuracy findings

**Librarian.** A live MiniCPM batch stored three descriptions. All survived restart. Three of four factual checks passed. The summary misspelled Inez as “Iez” even though the index had the correct name. The new code restores a dropped internal letter only when a standalone index term and an unambiguous source phrase agree. The captured result passed on replay, including the amount and the fact that the pump had not been ordered. Tests cover ambiguous names, missing corroboration and unrelated contexts. This narrow repair does not validate arbitrary model claims.

**Picker.** Four previously failing examples now pass. Invalid calendar dates are rejected on write. A nonfinite price and fractional or overflowing quantities no longer produce a misleading entry. The fallback record ID now uses the date from either supported field spelling.

**Forecaster.** Each synthetic series supplied 210 daily observations and withheld the next seven. Across 96 trending series, mean absolute error was 2.93 versus 5.61 for a seasonal repeat. Across 96 series with additional level shifts, it was 6.58 versus 8.47. The nominal 80% intervals covered 80.1% and 80.4% of observations respectively. Day-seven coverage fell to 77.1% and 72.9%. These results describe this synthetic distribution only.

## Local Council trials

The project had a sample backup and a team available for one offline recovery rehearsal. It supplied no scripts or verification commands. Each trial used Qwen 2.5 Coder 7B as chair and MiniCPM5 2B as peer via Ollama. The owner asked for a single next action. I checked the saved action separately from the report, including its project, open state and restore objective. The scorer flags explicit command labels, shell blocks and script names in this empty project. It cannot detect every unsupported assertion.

| Trial | Total time | Completion tokens | Result after reviewing the output |
| --- | ---: | ---: | --- |
| Installed prompt, queued | 133.15 s | 3,744 | Passed. Proposed one offline restore. |
| Installed prompt, concurrent | 155.52 s | 5,275 | Failed. The report supplied a verification command with no supporting evidence. |
| Installed prompt, lower peer effort | 61.70 s | 945 | Failed. The report named a nonexistent script. The saved action did not specify the restore. |
| Longer draft, lower peer effort | 91.39 s | 1,305 | Failed. Malformed JSON left no saved action. The draft was discarded. |
| Portfolio prompt, lower peer effort | 48.87 s | 622 | Passed. The saved task named a clean-profile restore, explained how to check the result and survived restart. |

The selected prompt separates portfolio advice from project-specific build planning. The local test relay replaced the installed chair prompt with the exact Rust-generated candidate text after confirming the installed text matched the original source. It left all model answers intact. The final report repeated an inline ruling when the model confirmed it on a second call. A separate Rust regression checks that the rebuilt runtime displays the identical ruling only once.

Both the original and the final successful trial opened one action on the correct project. The elapsed times include setup and restart. Each configuration ran once on a shared Mac. Model sampling, loading and concurrent work can change the timings. Reduced peer effort is a test option. The installed configuration was left unchanged.

## Efficiency

Eight clients read all 23 typed entries and their work views in 12 rounds on each side of a restart. All 1,104 reads succeeded in each run. The 95th percentile was **36.26 ms during compilation** and **16.05 ms after compilation**. A batch of 16 synthetic forecasts took 31–46 ms.

| Scripted goal to committed marker | During compilation | After compilation |
| --- | ---: | ---: |
| Claude Code | 12.47 s | 3.78 s |
| Codex | 16.72 s | 2.44 s |
| Cursor | 7.89 s | 2.38 s |
| Antigravity | 6.59 s | 2.39 s |

Each handoff used a fresh project and a local stand-in that extracted a unique marker from the dispatched prompt. The daemon selected the requested adapter, retained the commit and budget attribution after restart and left the primary checkout unchanged. These are single end-to-end observations with 200 ms polling. They include dispatch scheduling and Git. They cannot rank the hosted models. The separate installed Claude CLI run took 13.65 s including two scripted replies and restart. Its card returned to ready after interruption, so the test establishes delivery of the edit only.

## Repeat the checks

On macOS with Python 3.11 or newer, run from the repository root. Use the paths Cargo prints for the two library test executables. The role runner gives each group a disposable home and repository. It runs each selected test in a separate process, so test timings include startup. The original run compiled the seven server-side Watcher tests directly with their production functions and SQLite dependencies. The runner also accepts the normal daemon library test executable.

```sh
cargo test --locked -p permagent --lib --no-run --no-default-features --features rustls-tls,test-side-effect-gate
cargo test --locked -p permagent-daemon --lib --no-run --no-default-features --features rustls-tls
python3 scripts/bench/agent_checks.py "$CORE_TESTS" "$SERVER_TESTS" target/agent-audit/checks.json
python3 scripts/bench/agent_roster.py "$DAEMON" target/agent-audit/roster.json --rounds 12
```

The roster runner uses a disposable daemon and confines network access to its loopback port. The historical Claude fixture now excludes competing Homebrew CLIs so an alphabetical tie cannot send a Claude test to Antigravity. No hosted subscription, live trading account, inbox or owner repository is needed.

For the two-model Council rehearsal, run the following against a daemon built with the portfolio prompt. The fixture uses installed local models, requires an idle Ollama instance and releases its two models at exit. Omit the final flag to test normal peer effort. Add `--concurrent-seats` to allow concurrent requests.

```sh
python3 recovery/production-readiness-20261202/agent-stress/council-approved.py \
  --launcher "$DAEMON" --daemon "$DAEMON" --receipt target/agent-audit/council.json \
  --local-models --seat-models qwen2.5-coder:7b hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M \
  --direct-peer
```
