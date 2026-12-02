# CURSOR_RESULT

## What changed

- Added named ambient presets in `habitatSocial`:
  - `AMBIENT_LIVELY` (default): `gapSec` 30-60, `firstSec` 8-20, `maxWalkers` 3, `maxMeetWalkers` 2, `agentCooldownSec` 240, `henryCooldownSec` 420, `meetEverySec` 180, `dwellSec` 6-14, `quietAfterInputSec` 2, `unattendedSec` 1800, with existing `maxLegM`/`minLegM` preserved.
  - `AMBIENT_CALM`: old values retained.
- Added runtime level switching (`lively`/`calm`) in `habitatSocial` with `off` cancel behavior preserved.
- Expanded `STROLLERS` to all roster agents (all 12), including Henry with longer cooldown.
- Added local candidate spots so all agents (including `financier`) can participate in stroll planning.
- Reworked meet planning to rotate across a pair list:
  - `reader+council`
  - `librarian+reader`
  - `steward+polybot`
  - `forecaster+financier`
  - `strix+watcher`
  - `picker+growth_measurement`
  - Henry paired with multiple agents
- Added back-to-back meet-pair suppression at start time so the same pair does not repeat consecutively.
- Enabled concurrent ambient motion up to 3 walkers, while preserving:
  - destination conflict avoidance (no shared target spot),
  - route reservation behavior,
  - in-view gating,
  - brief post-input quiet window,
  - follow/direct/conversation pauses,
  - `worldAmbient=off` cancellation,
  - Reduce Motion no-walk behavior.
- Added `permagent.world.ambientLevel` handling in `agentAmbient` (`lively` default, `calm` override), cached with the same invalidation approach as `getWorldAmbientCached`.
- Updated ambient-enabled checks so non-`off` levels (`lively` and `calm`) keep lightweight ambient generators on.
- Updated and extended habitat social tests for:
  - up-to-3 concurrent walkers (never 4),
  - all 12 agents receiving stroll starts over long windows,
  - rotating meet pairs with no immediate repeats,
  - input quiet window retention,
  - `off` and Reduce Motion retention,
  - calm preset compatibility checks.
- Minor TypeScript compatibility fix in `WorldPostProcessing` ref typing so `tsc` gate passes in this environment.

## Gates run

1. `cd ui/command-center && pnpm tsc` ✅
2. Targeted tests one at a time with `--maxWorkers=1 --minWorkers=1` ✅
   - `src/components/world/forum/habitatSocial.test.ts`
   - `src/components/world/forum/habitatSocial.slicing.test.ts`
   - `src/components/world/forum/habitatSocial.dom.test.ts`
   - `src/components/world/forum/worldSocialTick.test.ts`
   - `src/components/world/forum/agentAmbient.test.ts`
   - `src/components/world/forum/useAgentMotion.test.ts`
   - `src/components/world/forum/habitatLocomotion.test.ts`
3. Full suite once under `/Users/j/.permagent-locks/m4-heavy.lock` ✅
   - `pnpm vitest run`
   - Result: `717 passed`, `7065 passed`.
   - Lock acquired by waiting and released via trap.

## Expected walks per minute (lively)

- Event start cadence from `gapSec 30-60`: about **1.0 to 2.0 events/minute**, with midpoint around **1.33 events/minute**.
- Meets are allowed every 180 seconds and add two walkers; with normal cooldown/availability, practical observed behavior is a lively mix with frequent strolls and periodic meets.
- Practical expectation:
  - **~1.3 to 1.8 walker-starts per minute** in steady state.
  - **Up to 3 concurrent ambient walkers** at peaks.
# CURSOR_RESULT

## What I built

- Kept the World garden and decor on `hero-kit-v3b` by switching `HeroGardenDecor` back to `HERO_KIT_URL`.
- Kept robots/portraits/settings thumbnails/float avatar on the agent switch path via `agentKitUrl()` (`worldAgents` default `v4`, `v3` fallback preserved).
- Split manifest validation for the World gate:
  - hero kit manifest must be valid always;
  - when `worldAgents=v4`, both hero kit and agents v4 manifests must be valid before `kitReady`.
- Fixed v4 wardrobe pivot attachment parsing for dotted pivot names (`Arm.L`, `Arm.R`, and extra pivots like `reader.Loupe`, `council.Diptych`) so wardrobe meshes attach to the correct robot pivots.
- Updated tests for the dual-manifest gate and corrected wardrobe pivot parsing expectations.

## Test results

1. TypeScript:
   - `cd ui/command-center && ./node_modules/.bin/tsc --noEmit -p .`
   - Result: pass.

2. Targeted tests (one file per run):
   - `CI=1 ./node_modules/.bin/vitest run src/components/world/forum/agentV4.test.ts --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/components/settings/agents/thumbnailCache.test.ts --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/components/world/forum/ForumView.loading.test.tsx --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/components/world/forum/agentFocus.test.tsx --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/lib/floatHenry.test.ts --maxWorkers=1 --minWorkers=1` (pass)

3. Full suite under lock:
   - `CI=1 ./node_modules/.bin/vitest run --maxWorkers=2 --minWorkers=1` (inside the required `m4-heavy` mutex wrapper)
   - Result: pass (`717` files, `7060` tests).

## Visual verification

Ran exactly the requested build + harness capture commands under the `m4-heavy` lock, output to:

- `/Users/j/Developer/permagent-runtime/recovery/harness-resume-20261028/world-evidence-20261130/v4-agents-fix-20261201T194908`

Captured PNGs:

- `day-reduced-arrival.png`
- `day-reduced-agent-henry.png`
- `day-reduced-overview.png`

Observed:

- No "Detailed assets could not load" banner.
- Garden trees/foliage/props are present.
- Henry renders in the new v4 look (cream mantle with blue accents and crown details), not legacy fallback geometry.
- Face optics are visibly emissive/glowing.

## Deviations from brief

- None.

## Could not verify visually

- None.
