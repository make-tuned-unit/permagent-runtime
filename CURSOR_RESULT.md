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

---

## CURSOR_FIX2 (v4 mouth anchor) - 2026-12-02

### What I built

- Replaced the v4 hard-coded mouth transform in `assembleAgentV4` with faceplate-driven placement in head-local space:
  - finds the `Faceplate*` mesh under `Head`,
  - computes its bounds transformed into `Head` space,
  - positions mouth at `x=center`, `y=min+0.28*height`, `z=max+0.003`.
- Scaled v4 mouth rest size from faceplate width (`0.35 * width`) while keeping the previous thin profile ratios.
- Stored per-robot mouth base scale on `robot.object.userData.mouthBaseScale`.
- Updated `applyPoseToPivots` to scale viseme `mouth.w`/`mouth.h` by `baseWidth / 0.055` when present, keeping v3 behavior byte-identical when absent.
- Added v4 GLB-backed tests for all agent IDs to verify:
  - mouth head-local x/y are inside faceplate bounds;
  - mouth z is within 0.01 of faceplate front + 0.003;
  - mouth is a descendant of `Head`;
  - mouth world position is within 0.25m of faceplate world center.

### Test results

1. TypeScript
   - `cd ui/command-center && ./node_modules/.bin/tsc --noEmit -p .`
   - Result: pass.

2. Targeted tests (one-by-one, single worker)
   - `CI=1 ./node_modules/.bin/vitest run src/components/world/forum/agentV4.test.ts --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/components/world/forum/heroRig.test.ts --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/components/world/forum/useAgentMotion.test.ts --maxWorkers=1 --minWorkers=1` (pass)
   - `CI=1 ./node_modules/.bin/vitest run src/lib/floatHenry.test.ts --maxWorkers=1 --minWorkers=1` (pass)

3. Full suite under mutex lock
   - `CI=1 ./node_modules/.bin/vitest run --maxWorkers=2 --minWorkers=1` inside `/Users/j/.permagent-locks/m4-heavy.lock`
   - Result: pass (`717` files, `7061` tests).

### Visual verification

- Ran the required build + world-stations harness under the same lock, with stations:
  - `arrival,agent-henry,agent-reader,overview`
- Capture output:
  - `/Users/j/Developer/permagent-runtime/recovery/harness-resume-20261028/world-evidence-20261130/v4-agents-fix-20261202T000952`
- Checked PNGs:
  - `day-reduced-arrival.png`
  - `day-reduced-agent-henry.png`
  - `day-reduced-agent-reader.png`
  - `day-reduced-overview.png`
- Observed:
  - no "Detailed assets could not load" banner;
  - garden assets present;
  - v4 agents present;
  - face optics glowing;
  - mouths appear anchored to faces where visible (Henry rear angle validated by new all-agent geometry tests + overview context as requested).

### Deviations from brief

- None.

### Could not verify visually

- None.
