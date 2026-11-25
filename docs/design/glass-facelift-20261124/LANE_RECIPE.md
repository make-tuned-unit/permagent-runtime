# Glass lane recipe (facelift phase 2)

The look is shipped: a glass field and glass cards over the native material, with solid reading areas. Foundation is in
`feat/liquid-glass-facelift-20261124`. You convert ONE area (a feature directory) to it. Do not touch other areas.

**Where the look lives:** `src/styles/glassPlanes.ts` (every colour, alpha, rim, shadow, radius, ink, lift). Components
and `index.css` only read `var(--...)`. **Never hard-code a look value in a component**; if the look needs a new value, add a
token there. The look applies only under `html.native-vibrancy` (Tauri); phones and `/ui/` stay opaque automatically.

## Which primitive for what
| You have | Use |
|---|---|
| a view's root (the old `gradient.workspace` / `colors.bg` wrapper) | `<GlassView>`: no background, field shows through, text on glass |
| a tile, summary card, project/person card, stat | `<Card>`, or `{...cardAttrs}` next to `cardSurface(colors)` when it must stay its own element |
| a group of rows/controls (settings group, nav list, empty-state hero, side panel) | `<Slab>`, or `{...slabAttrs}` |
| a transcript, editor, table, long list, code, terminal, document | `<SolidPlane>` (`tone` bg / surface / deeper). It takes the glass ink off. |
| a view header | `<ViewHeader>`; transparent over the field. `hardEdge` ONLY if content scrolls under it |
| a floating menu, popover, tooltip, toast | existing `Popover` / `Tooltip` / `useGlass('panel')`: already the panel tier |
| a modal | `DetailModal` (panel glass over the veil under native); keep long forms inside it |
| inputs, chips, buttons, icon buttons on a card | plain fills (`Field`, `Chip`, `Button`, `IconButton`). No glass on glass |
| the chat composer | control tier (`.pa-chat-composer`); the transcript is a `SolidPlane` |
| an empty state | `<Slab>` hero: icon, one line, one action |

Text on glass: just call `useTheme()`; inside `GlassView`/`Card`/`Slab` `colors.textMuted/textDim/accentText` are already the
on-glass inks (4.5:1 over the field's worst case). Inside `SolidPlane` they are the tuned solid colours. `useTheme()` called by
the component that RENDERS the `GlassView` is above it: read inks from a child, or use `getOnGlassColors()`.

## Do / don't
- Do keep exactly **one accent primary** per view. Cyan is for that action, the active nav item and live/status dots. Links and
  labels on glass are neutral (`accentText` is neutral on glass); do not add decorative cyan (hairlines, tinted chips).
- Do put long text, tables, lists, editors on a `SolidPlane`. Glass is for navigation and containers.
- Don't add `backdrop-filter` to a row, card, chat bubble or table (the frozen `backdropFilter.test` and `bypassBudget.test` also
  forbid new ones). At most **4** filtered layers on a screen (bar, composer group, one overlay panel, one toast).
- Don't stack glass on glass: a chip, input or button inside a Card/Slab is a fill (`fillSubtle`/`fillHover`).
- Don't give a view its own opaque root, and don't paint a second field. Remove `gradient.workspace`, `gradient.shell`,
  `colors.bg`/`surface` roots in your directory; leave region fills that are real reading planes as `SolidPlane`.
- Don't set `opacity < 1`, `filter`, `mask`, `clip-path`, `mix-blend-mode` on a wrapper above glass (Backdrop Root).
- Don't loosen a frozen test. If a test pins an old opaque value, stop and ask. Snapshot files that only gained a class or an
  ink colour because of these primitives may be re-recorded (`vitest -u`) when you checked the diff is just that.
- Motion: springs from tokens, enter from 0.97, press 0.97, transform/opacity only (`docs/design/MOTION_RULES_2026-11-18.md`).
- Anti-slop checklist: `LIQUID_GLASS_FACELIFT_RESEARCH_2026-11-24.md` section H.

## Run the harness for YOUR surfaces only
Each lane uses its own port and its own build output so lanes never collide. Pick a port (3078-3099; never 3001; 3077 is the
foundation's):
```
cd ui/command-center
scripts/glass-shots/run.sh <out-dir> --port 3081 --out-dist /private/tmp/glass-dist-<lane> \
  --only <surface-ids or prefix*> --themes dark,aurora,silver --backdrops both
```
Surface ids are in `scripts/glass-shots/surfaces.mjs` (add yours there if missing; navigation is by role and name). It builds the
bundle, boots an isolated hub on fixture data (fake names), shoots in WebKit over a simulated native material, stops the hub.
Accessibility states: `--a11y reduce-transparency` or `--a11y increase-contrast` (dark only is fine). Sensitive panes (Devices,
API keys, Privacy) are skipped; never commit screenshots (`*.png` is git-ignored).

Before/after contact sheet: shoot once on the base commit (`before`) and again on your branch, then
```
node scripts/glass-shots/contact.mjs after before=<before-dir>
```
(`compare.html` in the first directory; extra `label=dir` arguments add columns.) `present.mjs <out> "<name>.png=<label>@<dir>/<backdrop>/<theme>/<id> ..."` (see its header)
builds side-by-side PNGs if you need images to show.

## Definition of done
1. Every surface in your area shot in **dark, aurora and silver, over both backdrops**, plus Reduce Transparency and Increase
   Contrast (dark): you LOOKED at each and fixed anything ugly (clipped shadow, unreadable text, glass on glass, a stray solid root).
2. `npx tsc --noEmit` clean; `npx vitest run <your directory>` green; then the full `npx vitest run` (only your intended
   snapshot re-records differ).
3. No hard-coded backgrounds left in your directory (`grep -rn "gradient.workspace\|gradient.shell\|background: colors\.\(bg\|surface\)"`
   shows only intentional `SolidPlane`/modal bodies), and no new literal colours: look values come from tokens.
4. One accent primary per view; reading areas on `SolidPlane`; commit with the trailer, never push.
