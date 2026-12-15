# Configured models for coding work

Open **Settings → Models → Worker routing** to see saved assignments, automatic choices and model coverage. Build shows the coordinator, its rates and saved worker overrides. The interactive conversation keeps its session model. Automatic choices apply to delegated work. Provider availability, budget checks, explicit tiers and escalation can change a later dispatch.

## Inspect and control routing

```sh
permagent packs show
permagent packs recommend --json
permagent packs apply --dry-run
```

Leave roles unassigned to keep automatic selection responsive to new prices and evidence. Use `permagent packs apply` to save eligible choices for missing roles, `permagent packs set --role edit --provider PROVIDER --model MODEL` to replace a specific assignment and `permagent packs clear --role edit` to lift it. A manually declared `--models` roster uses catalog rates and assumes the supplied deployments exist. Omit that flag to use live inventory.

Command Center reads `GET /api/packs` and only enables saving with `can_fill_unconfigured`. Its POST to `/api/packs/apply` includes the reviewed set in `expected`, an array of role, provider and model triples. The server recomputes the eligible set. HTTP 409 requires a fresh review. The batch checks for existing keys, including partial assignments, defaults and environment overrides, under the config file lock. A conflicting key prevents the entire write. Price changes alone do not trigger a conflict if every assignment stays identical.

## How the automatic map compares candidates

1. Use the exact provider and deployment ID. A family match can estimate capability for an installed variant. The variant keeps its own role evidence. A local route requires an observed installation or advertisement and a local self-hosted adapter. Known tool incompatibility and invalid or missing deployment prices exclude a candidate.
2. Exclude role evaluations below 80% before ranking. Keep the role's capability floor. A graduated worker can fill a gap when no worker clears the catalog floor. Evidence-only exceptions cannot be pinned by Apply.
3. Keep editors within one percentage point of the strongest eligible editor. Planning and review use three points. Review prefers a different family from the saved or automatic editor when within ten points of the strongest reviewer. Mechanical work can use any qualifying worker.
4. Prefer zero marginal token cost among finalists. If all finalists have matching measured evidence, compare total dollars spent across all attempts divided by solved tasks. Otherwise compare the price of 8,000 input and 1,000 output tokens for both workers and planners. Planner receipts express this as a weighted price per million tokens. These are ranking estimates. Budgets and settlement use the actual call path.
5. On the first automatically assessed goal dispatch, skip open provider circuits and use recent provider spend only to break ties in price and strength. If all choices are blocked, return an error. The route receipt reports the exact pick, selection basis, finalist count, evaluation exclusions, reference cost and any matching cohort and solve counts.

## What actually runs

A role recommendation is a proposal. Check the route receipt for the model that took the work.

- The coding session keeps its coordinator. Switching models on each turn discards the opportunity to reuse the conversation prefix.
- For a fresh goal, the daemon can rank unpinned workers. Provider failures recorded against the calling session exclude those providers during the automatic comparison. Standalone background goals can use the creating session's circuit state.
- An unattended terminal worker honors role and pack pins, then uses the session fallback when it has no authorized budget band for a model change. Clearing pins alone does not turn on automatic cross-provider routing there.
- A decomposition pin or orchestration pin takes precedence over automatic planning. Routine plans compare all qualified candidates. Complex plans retain the strongest three-point band unless the spend cap requires the routine path. The planner and its fallbacks use the same captured deployment rates and tool availability as worker selection. A matched cohort enables measured dollars per solve among the finalists. Incomplete comparisons fall back to rate estimates. A qualified zero-cost finalist takes priority. On a routine tie the session model can keep its warm context.
- Review has its own eligibility, independence and complexity checks. A saved review assignment and the automatic role recommendation are distinct from the final review dispatch.

### When the coding coordinator is unreachable at startup

The terminal probes built-in Ollama at a validated HTTP loopback address using the provider’s `OLLAMA_HOST` setting. It also checks self-hosted declarative endpoints. If the initial probe finds a dead endpoint, the terminal coding harness skips every deployment at that provider. An explicit `PERMAGENT_FALLBACK_PROVIDER` and `PERMAGENT_FALLBACK_MODEL` pair takes precedence over the ordered `PERMAGENT_FALLBACKS` list. Each list entry has the form `provider/model`, separated by commas. These settings authorize the exact targets and may allow a metered call.

To allow a role assignment at another provider to serve as a startup fallback, enable `harness_allow_provider_fallback` and leave the coordinator unpinned. That route must be available and eligible to coordinate. If no authorized target survives, startup stops before the first turn. This check applies to coding startup. Ordinary chat and mid-turn recovery have their own policies.

Worker assignments must be enforceable. The CLI rejects new pins that cannot run with worker permissions or select the requested model. Existing unsupported assignments produce a warning. Automatic role setup skips them.

### What happens when a worker fails

The optional escalation worker uses `PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER` and `PERMAGENT_ROLE_WORKER_ESCALATION_MODEL`. Configure both to select a deployment for eligible failures. A different name alone does not establish higher capability. Use verified results on representative tasks before enabling it.

Permagent compares the configured escalation deployment with the previous worker's recorded provider and model, even if the ordinary route has changed since then. An exact match makes that escalation unavailable. A single-owner execution failure cannot use the identical deployment as its escalation worker. A review repair with concrete feedback can still return to the original worker. An explicit `continue_same` checkpoint replay requires the original route, verified pins and remaining allowance. These retries retain their normal spending checks. Missing historical identities keep the previous policy, and aliases are compared literally.

The turn budget credits an unchanged native verification pass once per command, target and tree. A real edit resets native verification credit, including for untracked files. Older verification results without a command or tree hash still earn credit. Repeated checks remain available to the completion guard.

## Audit the running cost

Run `python3 -B scripts/terminal/usage.py --days 30`. It reads the local ledger and groups goal-linked calls separately from remaining coding recipe calls and unrelated sessions. Add `--by-model` to see which providers and models handled the calls. Add `--json` for machine-readable totals. The denominator for the read fraction is all input, including cache reads and writes. The write-cost share combines ordinary input charges on written tokens and any write premium. It is not the amount recoverable by disabling the cache.

Use the prefix breakdown to decide what to test next. For high first-call costs, compare smaller tool lists and focused maps with the same tests and goal budget. For frequent tool or system changes, stabilize those blocks before tuning history compaction. The Anthropic follow-up count uses the gap between consecutive ledger entries for a session and model within the window. A qualifying gap alone cannot prove that the prefix was reusable.

Interactive coding offers a ranked repository map with a default budget of 4,096 tokens. `PERMAGENT_CODING_REPO_MAP_TOKENS` sets the budget. A headless coordinator plans without the tree. Its workers get a worktree-specific map, with parsed content reused across worktrees. In a compact worker brief, task-named symbols take priority, long signatures can shrink to name and line, and seed files share the available space. Verify changes against the current file.

Repeated identical checks for the same goal and working directory can reuse their result within a process. A changed Git base, index, tracked worktree or non-ignored untracked file invalidates reuse. If the snapshots before and after execution differ or either is incomplete, the result stays out of the cache. Ignored files, environment changes and external services remain outside this fingerprint.

## Reproduce a cost comparison

Run the same fixture suite with each model separately. Keep the harness build, fixture revision, execution limits, smoke task and pack settings fixed. Use a clean checkout and an absolute harness executable path. Save three distinct qualifying JSON reports per model with their adjacent `.qual.json` files. For an editor, substitute the actual smoke fixture ID and evaluation date.

```sh
permagent-eval graduate --role edit --smoke-task-id "$SMOKE_TASK" \
  --snapshot-date "$EVALUATION_DATE" \
  --run a.json --run b.json --run c.json --dry-run
```

Remove `--dry-run` to write the evidence. Repeat for each model. The date is supplied by the operator. A fixture commit alone cannot detect uncommitted changes. The cohort includes the harness revision or executable digest, both when available. Old, partial, estimated and replayed records cannot contribute a measured ranking. A stored average alone is insufficient.

For example, $9 spent on 15 attempts with 12 solves costs $0.75 per solve, even if $6 went to the three failures. Check the receipt for `measured_cost_per_solved` before treating a choice as benchmark-driven. A missing or mismatched finalist sends the entire comparison back to rates.
