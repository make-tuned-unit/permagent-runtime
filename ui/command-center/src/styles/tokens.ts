/** Permagent design tokens — ported from Claude Design handoff (tokens.js) */
import { switchThemeInstantly } from '../lib/themeFlip';
import {
  CANVAS, GLASS_INK, LIFT, PLANE_RADIUS, SIGNAL, canvasCss, cursorLightCss, signalEdgeCss, signalStripCss, canvasTintCss, controlRim, fieldFor, fieldOverNativeCss, modalVeil, planeFill, planeShadow,
  type PlaneState,
} from './glassPlanes';

/**
 * THE canonical Permagent neon accent (issue #193, ruled 2026-06-23:
 * global accent = #00D5FF). Every cyan/neon accent in the app derives from
 * this constant — never inline a second near-duplicate (a D9 variant was
 * the historical drift). Non-importable surfaces (index.css fallbacks,
 * iOS Theme.swift) mirror this value literally.
 */
export const NEON_ACCENT = '#00D5FF';

export const color = {
  bg: '#0B1220',
  bgDeeper: '#070B14',
  surface: '#1E2433',
  surfaceHi: '#262D3F',
  border: 'rgba(255,255,255,0.07)',
  borderHi: 'rgba(0,213,255,0.18)',
  cyan: NEON_ACCENT,
  /** The step BELOW cyanSoft: an accent presence you read as atmosphere
   *  rather than as a fill. For the backgrounds of empty, loading and error
   *  states — a panel that is waiting or has nothing to show, tinted enough to
   *  belong to the app and not enough to look like a control. Added
   *  2026-09-02 at the Brain lane's request, on the evidence that six sites
   *  had already written it by hand (Splash, WizardShell, ErrorBoundary,
   *  BrainView x3) at 0.04-0.06, because 0.14 reads as a filled surface. */
  cyanWash: 'rgba(0,213,255,0.04)',
  cyanSoft: 'rgba(0,213,255,0.14)',
  cyanGlow: 'rgba(0,213,255,0.45)',
  purple: '#8D44AE',
  purpleBright: '#A855CC',
  purpleSoft: 'rgba(141,68,174,0.18)',
  purpleGlow: 'rgba(141,68,174,0.45)',
  text: '#FFFFFF',
  // R1-H2/M7: was #8A94A6 — 4.49:1 on surfaceHi (modals, popovers).
  // C5 (2026-11-17): was #96A0B1, which held 4.5:1 on the opaque surfaces
  // but only 3.52:1 on the bar glass tier with white content beneath it —
  // passed by a 3:1 "secondary text on glass" floor that WCAG reserves for
  // LARGE text (>= 24px, or >= 18.5px bold; T7). textMuted is worn at 11-13px,
  // so it needs 4.5:1 there too. #B0B7C3 (the on-glass step it now equals):
  // 4.60 worst case on glass, 9.28 / 7.68 / 6.80 on bg / surface / surfaceHi.
  textMuted: '#B0B7C3',
  // A8 + R1-H2/M7: was #5A6478 (2.60:1 on `surface`, 471 text sites). Now
  // AA on bg / surface / surfaceHi (6.28 / 5.20 / 4.60), a step below textMuted.
  textDim: '#8C96A8',
  danger: '#FFB4A2',
  /** Strong red for ANSI output and high-emphasis destructive states. */
  dangerStrong: '#EF4444',
} as const;

/**
 * Font stacks — the macOS system faces (Liquid Glass spec §3.1, step A3).
 *
 * `system-ui` is SF Pro inside WKWebView; `-apple-system` is its legacy alias
 * and `BlinkMacSystemFont` the Chromium one, so the same stack reaches SF in
 * every engine the dev harnesses use. SF has no separate "display" family to
 * name: it merges Text and Display into one design with dynamic optical
 * sizes (`font-optical-sizing: auto`, the default), so `display` is the same
 * stack and headings get the Display cut by being large. The key stays so the
 * 88 `font.display` call sites keep saying what they mean.
 *
 * `mono` is SF Mono (`ui-monospace`, WebKit-only) with Menlo for Chromium.
 *
 * Replaces Inter / Manrope / JetBrains Mono, which were fetched from Google
 * Fonts at startup — a network dependency for a desktop app's own chrome,
 * and a face that never matched the native controls beside it.
 */
const SYSTEM_UI = 'system-ui, -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif';
export const font = {
  display: SYSTEM_UI,
  body: SYSTEM_UI,
  mono: 'ui-monospace, "SF Mono", Menlo, monospace',
} as const;

/**
 * Text size (C7; validation report T5). macOS gives apps no Dynamic Type, and
 * Tauri ships its zoom hotkeys off, yet the HIG asks for text enlargement to
 * at least 200% "through custom UI" (HIG Accessibility; WCAG 1.4.4). This is
 * that UI's state — capped at 150% for now (see TEXT_SCALES): one multiplier on the type ramp — and on the controls,
 * fields and rows that hold text, so a label never outgrows its box. Every
 * size below reads it through a getter, so it is EXACTLY the measured value
 * at 100%, and a change re-renders through `onThemeChange` and re-writes the
 * CSS bridge (`--pa-text-*`, `--pa-control-*`, `--pa-type-scale`).
 *
 * Deliberately not a page zoom: zoom would also scale the geometry the
 * renderer hands to native code (the browser pane's bounds, the window's
 * traffic-light inset), and those must stay in points.
 */
// M2 (review): capped at 150% until the layouts are verified at the larger
// sizes in a real window; the HIG's 200% target is the next step, not this one.
export const TEXT_SCALES = [1, 1.1, 1.25, 1.5] as const;
export const MAX_TEXT_SCALE = 1.5;
let _textScale = 1;
/** A text size (px) at the current text scale. */
function _txt(px: number): number { return _textScale === 1 ? px : Math.round(px * _textScale * 100) / 100; }
/** A box dimension (px) that holds text, at the current text scale. */
function _box(px: number): number { return _textScale === 1 ? px : Math.round(px * _textScale); }
/** A fixed box that holds text (a badge, a day cell), sized at render so it
 *  grows with the text-size setting instead of clipping it (M2). */
export function textBox(px: number): number { return _box(px); }

/**
 * Apple's macOS built-in text styles — the HIG Typography table, verbatim
 * (validation report T1, CONFIRMED; the same sizes, line heights and weights
 * come back from `NSFont.preferredFont(forTextStyle:)` on 26.2, and from
 * WebKit's `-apple-system-*` font keywords inside our WKWebView). Sizes and
 * line heights in px, which ARE points here (T5: 1 CSS px = 1 AppKit pt at
 * 100% zoom; CSS `pt` is not). `weight` is the style's own weight;
 * `emphasized` is the HIG's "emphasized weight" column (Heavy = 800).
 *
 * This is the source the roles below are built from, so a role can only be a
 * row of this table at one of its two weights (textScale.test.ts holds that).
 */
export const textStyle = {
  largeTitle:  { fontSize: 26, lineHeight: 32, weight: 400, emphasized: 700 },
  title1:      { fontSize: 22, lineHeight: 26, weight: 400, emphasized: 700 },
  title2:      { fontSize: 17, lineHeight: 22, weight: 400, emphasized: 700 },
  title3:      { fontSize: 15, lineHeight: 20, weight: 400, emphasized: 600 },
  headline:    { fontSize: 13, lineHeight: 16, weight: 700, emphasized: 800 },
  body:        { fontSize: 13, lineHeight: 16, weight: 400, emphasized: 600 },
  callout:     { fontSize: 12, lineHeight: 15, weight: 400, emphasized: 600 },
  subheadline: { fontSize: 11, lineHeight: 14, weight: 400, emphasized: 600 },
  footnote:    { fontSize: 10, lineHeight: 13, weight: 400, emphasized: 600 },
  caption1:    { fontSize: 10, lineHeight: 13, weight: 400, emphasized: 500 },
  caption2:    { fontSize: 10, lineHeight: 13, weight: 500, emphasized: 600 },
} as const;
export type TextStyleName = keyof typeof textStyle;

/** A role: one Apple style at one weight, as the CSS properties it sets —
 *  its size and leading at the current text scale (C7). */
function role<S extends TextStyleName, W extends number>(style: S, weight: W) {
  const t = textStyle[style];
  return {
    get fontSize(): number { return _txt(t.fontSize); },
    get lineHeight(): string { return `${_txt(t.lineHeight)}px`; },
    fontWeight: weight,
  };
}

/**
 * Fixed type ramp (design audit: "no arbitrary sizes"). Role-based — each style
 * bundles size + line-height + weight, so callers spread one token
 * (`style={{ ...type.body }}`) instead of setting them ad hoc.
 *
 * Every role is a row of `textStyle` (Apple's macOS table) at its own or its
 * emphasized weight (C2, 2026-11-17):
 *
 *   display  Large Title 26/32 emphasized 700   heading  Title 3   15/20 emphasized 600
 *   title    Title 1     22/26 emphasized 700   headline Headline  13/16 700
 *   title2   Title 2     17/22 regular    400   body     Body      13/16 400
 *   small    Body        13/16 400 (= body)     caption  Callout   12/15 400
 *   micro    Subheadline 11/14 500 (*)          label    Subheadline 11/14 emphasized 600
 *
 * What changed, and why:
 * - `body` is Apple's Body, 13/16 (was 14/21). macOS has no 14pt style; the
 *   default and body size is 13 (HIG "macOS | 13 pt | 10 pt"). The earlier
 *   note here kept 14 as "a product call"; the owner's C2 brief makes it:
 *   body 13. `small` was already Body and is now the same role — kept as a
 *   name so its 167 call sites need no churn.
 * - `display` and `title` take Apple's EMPHASIZED weight, Bold 700 (were 600,
 *   which is not in either column for those two styles). Headings are
 *   emphasized text; the regular 400 would read as body copy at 22px.
 * - (*) `micro` stays 500, the one deliberate deviation: Subheadline is
 *   Regular 400 / emphasized 600. The validation report (T3) records the
 *   "weight >= 500 below 13px for control labels" rule as a house rule (D)
 *   with no Apple source and says to keep it; micro is the control-label
 *   voice (`.pa-btn`'s 11px label), so it keeps it.
 * - `label` (section headers) is Subheadline emphasized, 11/14 Semibold; no
 *   uppercase and no tracking (T6, C4).
 *
 * SF tracks itself per size in `system-ui` (HIG: "the system font dynamically
 * adjusts tracking at every point size"), so no role carries letter-spacing.
 */
export const type = {
  display:  role('largeTitle', textStyle.largeTitle.emphasized),
  title:    role('title1', textStyle.title1.emphasized),
  title2:   role('title2', textStyle.title2.weight),
  heading:  role('title3', textStyle.title3.emphasized),
  headline: role('headline', textStyle.headline.weight),
  body:     role('body', textStyle.body.weight),
  small:    role('body', textStyle.body.weight),
  caption:  role('callout', textStyle.callout.weight),
  micro:    role('subheadline', 500),
  label:    role('subheadline', textStyle.subheadline.emphasized),
  // The three 10pt styles (C2.2). Glanceable METADATA only — a timestamp, a
  // count, a byline — never a control's label and never body content, and
  // only in a `CAPTION_INKS` colour (semanticContrast.test.ts checks both).
  footnote: role('footnote', textStyle.footnote.weight),
  caption1: role('caption1', textStyle.caption1.weight),
  caption2: role('caption2', textStyle.caption2.weight),
} as const;

/**
 * The leading for long-form prose people READ — a decision's explanation, a
 * report, a transcript (LOW, review). Apple's Body is 13/16 (1.23), a UI
 * leading for labels and rows; a paragraph needs more air. Unitless, so it
 * follows the text size.
 */
export const readingLeading = 1.45;

/**
 * The ramp's sizes on their own — the same roles, nothing added.
 *
 * `type` bundles size with line-height and weight, and spreading it is the
 * right call when the element is that whole role. But the app also writes a
 * thousand-odd sizes into style objects that already own their weight and
 * their leading (`{ fontSize: 11, color: …, lineHeight: 1.5 }`), and for
 * those, spreading `...type.micro` would change the rendering — it carries
 * `fontWeight: 500` and a 14px leading with it.
 *
 * `textSize` is the size half, so a caller who needs only the size can still
 * name the role. It is derived from `type` and cannot drift from it. There is
 * no `label` entry: `label` is a role you spread whole; its size is `micro`.
 *
 * 10px is here only as the three 10pt styles (footnote, caption1, caption2),
 * each a metadata role with its own colour rule. Off-ramp sizes (18, 28, 36
 * and the half-pixels) are NOT here; `textScale.test.ts` freezes them.
 */
export const textSize = {
  get display() { return type.display.fontSize; },
  get title() { return type.title.fontSize; },
  get title2() { return type.title2.fontSize; },
  get heading() { return type.heading.fontSize; },
  get headline() { return type.headline.fontSize; },
  get body() { return type.body.fontSize; },
  get small() { return type.small.fontSize; },
  get caption() { return type.caption.fontSize; },
  get micro() { return type.micro.fontSize; },
  get footnote() { return type.footnote.fontSize; },
  get caption1() { return type.caption1.fontSize; },
  get caption2() { return type.caption2.fontSize; },
};

/**
 * The hero numeral: the one size ABOVE the ramp, for a big number that is the
 * point of its card (the Home briefing stats, the Finance and Grow heroes).
 *
 * It is deliberately NOT a row of `type`, `textStyle` or `textSize`. Those are
 * Apple's macOS text-style table and `textScale.test.ts` pins them exactly (the
 * HIG table, the size list, "every role is a table row"); macOS has no 32pt
 * text style, so a role here would be a lie in that table. `hero` is a numeral
 * style that sits beside the ramp: it follows the Larger Text scale like every
 * role, is bold, tabular (digits never reflow as a figure ticks) and tight.
 * Use it for NUMBERS only, never for a heading; `styles/heroNumeral.test.ts`
 * holds that it stays outside the ramp and that its three users spread it.
 */
export const hero = {
  get fontSize(): number { return _txt(32); },
  get lineHeight(): string { return `${_txt(36)}px`; },
  fontWeight: 700,
  letterSpacing: '-0.02em',
  fontVariantNumeric: 'tabular-nums',
} as const;

/** Tabular figures — aligned numerals for metrics/counts/timers (never prose),
 *  so digits don't reflow as values change. Spread onto any numeric display. */
export const tabularNums = { fontVariantNumeric: 'tabular-nums' } as const;

/**
 * Spring easings, sampled as CSS `linear()` (Liquid Glass spec §4.2, step A6).
 *
 * Apple's motion primitive is a spring, not a bezier, and Apple publishes no
 * Liquid Glass spring constants. These three are SwiftUI's own presets,
 * sampled from `Spring.value(target:time:)` on macOS 26.2 (spec (M)):
 *
 *   smooth  `.smooth(duration: 0.30)`  bounce 0     settles 400ms
 *   snappy  `.snappy(duration: 0.30)`  bounce 0.15  settles 462ms (0.6% overshoot)
 *   bouncy  `.bouncy(duration: 0.45)`  bounce 0.3   settles 785ms (4.4% overshoot)
 *
 * They replace the earlier hand-solved curves (zeta = 1 − bounce, settled at
 * 320/240/440ms), which approximated the presets; these ARE the presets.
 *
 * The paired `duration.*` is each curve's SETTLING time (epsilon 0.005), not
 * its nominal duration: a spring feels finished at about its nominal 0.30s and
 * keeps moving imperceptibly after. Sampling a spring over a shorter CSS
 * duration clips that tail and makes it a different curve, so curve and
 * duration only ever travel together — `buttonMotion.test.ts` fails any
 * stylesheet that pairs `--pa-ease-snappy` with anything but `--pa-dur-snappy`.
 * (The old D9 "under 500ms" rule now applies to perceptual duration; bouncy's
 * 785ms settle is a 0.45s spring.)
 *
 * Referenced through `var()` rather than inlined because `linear()` needs
 * Safari 17.2+ and our floor is macOS 11. `index.css` defines the custom
 * properties as beziers and upgrades them to these springs behind `@supports`.
 */
export const SPRING_LINEAR = {
  /** bounce 0 — critically damped, no overshoot. The default. */
  smooth: 'linear(0, 0.097, 0.282, 0.466, 0.619, 0.736, 0.821, 0.881, 0.921, 0.949, 0.967, 0.979, 0.986, 0.991, 0.995, 0.997, 1)',
  /** bounce 0.15 — 0.6% overshoot. Control state changes, menus opening. */
  snappy: 'linear(0, 0.13, 0.37, 0.595, 0.766, 0.879, 0.946, 0.982, 0.999, 1.005, 1.006, 1.005, 1.004, 1.002, 1.001, 1.001, 1)',
  /** bounce 0.3 — 4.4% overshoot. Interactive-glass release; one or two moments only. */
  bouncy: 'linear(0, 0.168, 0.475, 0.745, 0.922, 1.013, 1.044, 1.043, 1.03, 1.016, 1.006, 1.001, 0.998, 0.998, 0.998, 0.999, 1)',
} as const;

export const ease = {
  out: 'cubic-bezier(0.22, 1, 0.36, 1)',
  inOut: 'cubic-bezier(0.65, 0, 0.35, 1)',
  spring: 'cubic-bezier(0.34, 1.56, 0.64, 1)',
  /** Exits (spec §4.2: menus close 150ms ease-in, sheets 200ms, toasts 180ms). */
  in: 'cubic-bezier(0.4, 0, 1, 1)',
  /** The press-in of a button (C6: ~100ms, NN/g's figure for small feedback). */
  press: 'cubic-bezier(0.3, 0, 0.5, 1)',
  /** Spring, no overshoot. Pair with `duration.smooth` (400ms). */
  smooth: 'var(--pa-ease-smooth, cubic-bezier(0.22, 1, 0.36, 1))',
  /** Spring, slight overshoot. Pair with `duration.snappy` (462ms). */
  snappy: 'var(--pa-ease-snappy, cubic-bezier(0.34, 1.4, 0.64, 1))',
  /** Spring, visible overshoot. Pair with `duration.bouncy` (785ms). */
  bouncy: 'var(--pa-ease-bouncy, cubic-bezier(0.34, 1.56, 0.64, 1))',
} as const;

/**
 * Motion duration scale (ms). One vocabulary for transitions so surfaces don't
 * hand-roll a grab-bag of timings (wizard audit #603).
 *
 *   fast    120  hover and focus feedback (spec §4.2: hover 120ms ease-out;
 *                was 160). Row and menu hover should be instant — no motion.
 *   base    200  element state changes.
 *   slow    320  view crossfades, the failure shake.
 *   press   100  the press-in (C6, validation report T9: NN/g puts small
 *                feedback at "roughly 100 ms"; was 60ms). The RELEASE stays
 *                the owner's snappy spring (R8; M3 restored it).
 *   enter   250  a menu, popover, sheet or toast arriving (T9: NN/g 200-300ms
 *                for these; was the 462ms snappy / 400ms smooth settle).
 *   exit    150  ... and leaving, faster than it arrived.
 *   fade    150  what Reduce Motion puts in place of movement: a short fade
 *                (HIG: "replacing transitions in x-, y-, and z-axes with fades").
 *   smooth / snappy / bouncy — the settle times of the springs above, and
 *   only correct with that spring.
 */
export const duration = {
  fast: 120, base: 200, slow: 320, press: 100, enter: 250, exit: 150, fade: 150,
  smooth: 400, snappy: 462, bouncy: 785,
} as const;

/**
 * The owner's motion playbook numbers (2026-11-18, docs/design/MOTION_RULES).
 * Where a duration or spring already existed above, that token is the value;
 * these are the ones the app had none for. Bridged to CSS by `cssScaleVars()`
 * as `--pa-enter-scale`, `--pa-exit-scale`, `--pa-press-scale`,
 * `--pa-shake-ms`, `--pa-shake-px`, `--pa-slide-distance` (the shake's 4 cycles
 * are the keyframe's 8 swings; `shake.cycles` is pinned against them in tests).
 *
 *   enterScale   an element appears from 0.97, never from 0 (rule 1)
 *   exitScale    ... and leaves to 0.98
 *   pressScale   a pressed control dips to 0.97 on the press itself (rule 2)
 *   shake        a failed submit: one horizontal shake, 350 ms, 6 px, 4 cycles
 *   tooltipDelay the FIRST tooltip waits 400 ms (rule 8)
 *   tooltipSkip  ... a neighbour reached within 300 ms of the last one shows at
 *                once with no animation
 *   releaseSpring the JS spring a flick carries its velocity into (rule 9)
 *   rubberBandC  resistance past the end of a range (rule 10)
 */
export const enterScale = 0.97;
export const exitScale = 0.98;
export const pressScale = 0.97;
export const shake = { ms: 350, px: 6, cycles: 4 } as const;
/** How far a newly mounted ordered view travels in from (rule 4), px. */
export const slideDistance = 16;
export const tooltipDelay = 400;
export const tooltipSkip = 300;
export const releaseSpring = { stiffness: 400, damping: 35 } as const;
export const rubberBandC = 0.55;

/**
 * Live containers (2026-11-24, docs/design/LIVE_CONTAINERS_SPEC): semantic
 * names over the durations above, plus the scheduler's constants. A signal is
 * decoration on a state the data already proved; none of these ever delays an
 * action or a data update. Bridged to CSS by `cssScaleVars()` as `--pa-sm-*`.
 *
 *   workStart       a confirmed session starts: the edge strip travels once
 *   progress        a real progress value or milestone moves the fill
 *   attentionEnter  a newly confirmed decision arrives (0.97 -> 1)
 *   attentionEdge   ... and its edge emphasis settles
 *   resultChange    a changed value crossfades
 *   receiptFade     the receipt replaces the held Undo row
 *   receiptExit     the settled tile leaves (opacity + 0.98)
 *   disclosure      a summary opens into its evidence
 *   stateFade       work stops or goes stale: the decoration fades, the reason shows
 *   pointerIn/Out   the cursor light enters / leaves
 *   enterStagger    the first-reveal stagger of Home's blocks (was a literal 60)
 *   signalCooldown  admission control per surface, never a delay to data
 *   maxActiveSurfaces / maxAnimatedElements   the concurrency budget
 */
export const surfaceMotion = {
  workStart: duration.smooth,
  progress: duration.smooth,
  attentionEnter: duration.enter,
  attentionEdge: duration.smooth,
  resultChange: duration.fade,
  receiptFade: duration.fade,
  receiptExit: duration.exit,
  disclosure: duration.snappy,
  stateFade: duration.fade,
  pointerIn: duration.fast,
  pointerOut: duration.exit,
  enterStagger: 60,
  signalCooldown: 2000,
  maxActiveSurfaces: 2,
  maxAnimatedElements: 6,
} as const;

/** What an interaction is, and therefore how it moves (spec §4.2). */
export type MotionKind = 'hover' | 'press' | 'release' | 'selection' | 'enter' | 'exit' | 'bounce';

const MOTION: Record<MotionKind, readonly [ms: number, curve: string]> = {
  hover: [duration.fast, ease.out],          // background / colour on hover
  press: [duration.press, ease.press],       // the press-in
  release: [duration.snappy, ease.snappy],   // the spring back after a press (owner R8; kept by M3)
  selection: [duration.smooth, ease.smooth], // a selection indicator moving
  enter: [duration.enter, ease.out],         // a menu/popover/sheet/toast arriving (C6: 250ms)
  exit: [duration.exit, ease.in],            // ... and leaving
  bounce: [duration.bouncy, ease.bouncy],    // interactive-glass release only
};

/**
 * A `transition` value for the named interaction, over the given properties:
 * `transition('hover', 'background-color', 'color')`. Keeps each spring with
 * its own settle time, so a call site cannot mis-pair them. Animate only
 * `transform`, `opacity`, colours and `box-shadow` (spec §4.3) — never layout.
 */
export function transition(kind: MotionKind, ...props: string[]): string {
  const [ms, curve] = MOTION[kind];
  return props.map(p => `${p} ${ms}ms ${curve}`).join(', ');
}

/**
 * Spacing scale, in px — the one the code already writes, written down.
 *
 * There was no scale, and 650 hand-written gaps and paddings in its absence.
 * Measuring them turned up a de-facto ramp the app converged on without ever
 * agreeing to it: 4 / 6 / 8 / 10 / 12 / 16, with 20 and 24 for panel-scale
 * padding. That is a 4pt subdivision of the 8pt grid Apple's own layouts use,
 * which is why it felt right to everyone writing it by hand.
 *
 * Codified here, and frozen by `glassTokens.test.ts`, so screen lanes have
 * something to migrate *to*. The 650 raw values are deliberately NOT migrated
 * in this change — a token nobody consumes yet is still the prerequisite for
 * migrating them, and doing both at once would bury the scale in a diff.
 *
 * `xxs: 2` was added 2026-09-02 on the same evidence and by the same rule, at
 * lane R14's request (browser chrome, chip padding). It is not a preference:
 * counting the tree first, `2` appears in 74 hand-written paddings and gaps
 * (49 single-property, 25 as the vertical half of a `'2px Npx'` shorthand)
 * against 40 for `4` by the same grep. Dense chrome — chips, badges, inline
 * pills — genuinely needs a step below 4, and a scale whose floor is above
 * what the code reaches for is a scale people step outside of. It keeps the
 * 2pt grid the bottom of the scale already runs on (4/6/8/10/12).
 */
export const space = {
  xxs: 2, xs: 4, sm: 6, md: 8, lg: 10, xl: 12, xxl: 16, xxxl: 20, huge: 24,
} as const;

/**
 * The page inset: the left/right edge of a top-level view. `ViewHeader` pads
 * its title by it and every view's body must pad its content by the same value,
 * so the content's left edge lines up under the title (glass polish, 2026-11-24:
 * Projects and People sat 12px left of the title, Automate 8px right). A view
 * never hand-picks its own horizontal padding; it reads `pageInset.x`.
 */
export const pageInset = { x: space.huge } as const;

/**
 * Corner radii, rebased to what this codebase actually reaches for.
 *
 * The old scale was 6/10/14/20, and the app's single most-used radius — 8px,
 * by a wide margin — was not in it. Two hundred and sixty-three hand-written
 * values were not written by people ignoring the scale; they were written by
 * people who needed a step it did not have. So the scale moved to meet them:
 * 4/6/8/12/16 is what Linear and Raycast ship, and it is what the developers
 * here converged on by hand.
 *
 * `sm` stays 6, so buttons are untouched. `md`, `lg` and `xl` each tighten by
 * a couple of pixels at their existing call sites — a uniform, deliberate
 * step toward the values the app already preferred, not a per-surface retune.
 *
 * `pill` is for chips. Not for buttons: a pill-shaped CTA is a different
 * product's voice.
 *
 * `glass` is the outermost floating surface, and it is derived rather than
 * chosen. macOS gives our window its corner for free (we keep
 * `decorations: true`), so the topmost glass plane should sit concentrically
 * inside that corner: `radius.glass = concentric(window corner, inset)`.
 *
 * MEASURED 2026-09-01 against the running app — `screencapture -o -l` of the
 * live Permagent window (1202x885 pt, captured at 2x), then a least-squares
 * fit of the alpha edge over the first 40 rows of the top-left corner:
 *
 *   superellipse  R = 18.07pt, n = 2.42   (rms 0.05pt)  ← the real shape
 *   best circle   R = 15.63pt             (rms 0.14pt)  ← what CSS can draw
 *
 * The superellipse fit is 3x tighter, which confirms Apple draws a continuous
 * -curvature corner and not an arc; n = 2.42 sits inside the 2.3-2.6 the A1a
 * spike measured on Tahoe titlebar-only windows, and R = 18.07 inside its
 * 17.4 +/- 2.5. We have no `corner-shape: squircle` in WebKit, so we draw the
 * arc and accept it — sub-perceptual at these radii (research doc, grade 22).
 *
 * That gives two defensible derivations at our 8px inset:
 *   concentric(18.07, 8) = 10   (Apple's arithmetic, on the nominal radius)
 *   concentric(15.63, 8) =  8   (the arithmetic on the arc we actually draw)
 *
 * 9 is between them and within the measurement error of both, so the spike's
 * provisional 9 stands unchanged. Recorded, not adjusted.
 */
export const radius = { xxs: 2, xs: 4, sm: 6, md: 8, lg: 12, xl: 16, xxl: 24, glass: 8, pill: 999 } as const;

/**
 * Liquid Glass phase 2 (step A4) — what changed in the scale above, and why:
 *
 * `glass` 9 -> 8. The spec measured the corner AppKit gives exactly our kind
 * of window — titled, no NSToolbar, which is what a Tauri `Overlay` window is
 * — on macOS 26.2 through the window's own `_cornerRadius`: 16pt (spec §2.1,
 * (M)). That agrees with the 15.63pt best-fit arc recorded above, and retires
 * the superellipse-vs-arc split that made 9 a compromise:
 * `concentric(WINDOW_RADIUS, GLASS_INSET) = concentric(16, 8) = 8`.
 *
 * `xxl: 24` is the sheet radius (spec §2.3, (D)): a sheet is the one surface
 * large enough to need a step above the window's own corner.
 *
 * `xxs: 2` is for glyph-scale MARKS only — the 9px stop square, a 3px-wide
 * active-rail bar, a keycap — never for a container (containers floor at 4,
 * the spec's r_min). Five sites were writing 2 by hand; a mark that size with
 * a 4px corner stops reading as a square, so the step is named rather than the
 * marks being rounded off.
 */
/** The corner macOS draws on our window (spec §2.1, measured on 26.2). macOS
 *  27 uses one radius for every window and has not published it; when it is
 *  measured, this — and the `--pa-shape-window` variable — is the one place. */
export const WINDOW_RADIUS = 16;
/** How far the outermost floating glass sits in from the window edge. */
export const GLASS_INSET = 8;

/**
 * Corner radii by ROLE (spec §2.3). Primitives pick a role, never a size name,
 * so a role can be retuned without hunting for every `radius.md` that happened
 * to mean "a button". Values are (D) in the spec except `window` (M).
 *
 *   control       regular push / segmented controls, 24px tall  8
 *   controlSmall  small controls, 20px tall                       6
 *   capsule       large / xl controls, switches, toolbar groups  height/2
 *   field         text and search fields                          6
 *   card          content-layer cards                            12
 *   menu          menus, listboxes                               12
 *   popover       popovers                                       16
 *   sheet         sheets / modals                                24
 *   selection     sidebar selection pill (rows aren't corners)    8
 *   glass         outermost floating glass in the window corner   8
 *   mark          glyph-scale marks only                           2
 */
export const shape = {
  window: WINDOW_RADIUS,
  glass: radius.glass,
  control: radius.md,
  controlSmall: radius.sm,
  capsule: radius.pill,
  field: radius.sm,
  card: radius.lg,
  menu: radius.lg,
  popover: radius.xl,
  sheet: radius.xxl,
  selection: radius.md,
  mark: radius.xxs,
} as const;

/**
 * Control sizes — AppKit's own scale, by AppKit's own names (C3; validation
 * report T3/T8, measured on macOS 26.2 from `intrinsicContentSize` of push /
 * segmented / pop-up controls and `NSFont.systemFontSize(for:)`):
 *
 *   mini        16 px tall   label 9pt in AppKit — so NO label here (null):
 *                            mini is for glyph-only controls, and 9px text
 *                            is below the 10px floor (textFloor.test.ts)
 *   small       20           label 11
 *   regular     24           label 13   <- the default size of every primitive
 *   large       28           label 13
 *   extraLarge  36           label 13   (macOS 26+)
 *
 * The earlier scale had these heights under shifted names (no mini; regular
 * was "medium", extraLarge "xl"); C3 relabels them to what the research
 * measured, so every call site kept its pixels. Each entry: height,
 * horizontal padding per side, corner role and label size. Mini through
 * regular are rounded rectangles "which preserves horizontal density"; large
 * and extraLarge are capsules (WWDC25/310).
 *
 * Under 24px a pointer target needs WCAG 2.5.8's spacing or a larger hit
 * area: `.pa-btn[data-size=small|mini]` extends its hit area to 24px
 * (index.css), so the box can stay the measured size.
 */
/** One control size; height, padding and label follow the text scale (C7). */
function controlSize(height: number, padX: number, radius: number, label: 'micro' | 'small' | null) {
  return {
    get height(): number { return _box(height); },
    get padX(): number { return _box(padX); },
    radius,
    get fontSize(): number | null { return label === null ? null : textSize[label]; },
  };
}
export const control = {
  mini:       controlSize(16, 6, shape.controlSmall, null),
  small:      controlSize(20, 10, shape.controlSmall, 'micro'),
  regular:    controlSize(24, 12, shape.control, 'small'),
  large:      controlSize(28, 14, shape.capsule, 'small'),
  extraLarge: controlSize(36, 18, shape.capsule, 'small'),
};
export type ControlSize = keyof typeof control;
/** The sizes that carry a text label (all but mini). */
export type LabelledControlSize = Exclude<ControlSize, 'mini'>;
/** The size every primitive uses when none is given (T8: regular, 24px). */
export const DEFAULT_CONTROL_SIZE = 'regular' satisfies ControlSize;
/** WCAG 2.5.8 (AA): the smallest pointer target without the spacing exception. */
export const MIN_TARGET = 24;

/** Field, row and hit-target metrics (spec §2.2; (M) except where noted). */
export const metrics = {
  /** Text field heights: small 22, regular 24. Search field: 24. They hold
   *  text, so they follow the text scale (C7). */
  field: { get small() { return _box(22); }, get regular() { return _box(24); } },
  /** Sidebar (source list) rows by the user's icon-size setting; inset table
   *  rows. Text rows, so they follow the text scale too. */
  row: {
    get sidebarSmall() { return _box(24); }, get sidebar() { return _box(32); },
    get sidebarLarge() { return _box(40); }, get table() { return _box(24); },
  },
  /** Minimum hit target 20x20, default 28x28 (HIG Accessibility). */
  hit: { min: 20, default: 28 },
  /** Toolbar button: 32 x 28 (spec §6.4). */
  toolbarButton: { width: 32, height: 28 },
} as const;

/** Icon (glyph) sizes (spec §2.7, (D)): 14 in small rows, 16 in toolbars and
 *  32px rows, 20 in large rows. */
export const icon = { sm: 14, md: 16, lg: 20 } as const;

/**
 * The keyboard focus ring (spec §6.2: "3px solid ring in the focus colour",
 * offset 1px). Colour is per theme (`colors.focusRing`); under Increase
 * Contrast it goes solid. Drawn with `outline`, and never suppressed by an
 * inline outline of none — an inline declaration beats every stylesheet
 * `:focus-visible` rule, which is how 111 sites lost their ring.
 */
export const focusRing = { width: 3, offset: 1 } as const;

/**
 * Concentric corner radius: `r_inner = max(0, r_outer - padding)`.
 *
 * Apple's rule, verbatim from the SwiftUI reference for
 * `Edge.Corner.Style.concentric`: "the system calculates the corner radius to
 * equal the container shape's corner radius minus the distance between
 * corners", and if the result would be negative "the corner is square".
 *
 * So a 16px-radius panel with 12px padding holds 4px-radius children, and the
 * same panel with 20px padding holds square-cornered ones. The square corner
 * is the correct answer, not a bug to clamp away from — a child rounded more
 * than its container's remaining curvature is the "pinched or flared" failure
 * WWDC25/356 names.
 *
 * Rounded to whole px: a fractional border-radius antialiases into a soft
 * corner, and the whole point of concentricity is that the curves line up.
 *
 * `min` is AppKit's `.containerConcentric(minimum)` (macOS 27, spec §2.3:
 * `r_inner = max(r_outer − inset, r_min)`). The spec floors nested shapes at
 * 4 rather than squaring them; the default stays 0 so the 47 existing
 * derivations keep their square corners, and the newer primitives (Card,
 * ListRow, Menu rows) pass `CONCENTRIC_MIN` where the spec's examples apply.
 */
export const CONCENTRIC_MIN = radius.xs;
export function concentric(outer: number, padding: number, min = 0): number {
  return Math.max(min, Math.round(outer - padding));
}

/**
 * Window-shell geometry — the numbers the CSS shares with AppKit.
 *
 * The macOS window runs `titleBarStyle: "Overlay"` + `hiddenTitle` with
 * `decorations: true`, so the system titlebar is transparent, our HTML runs
 * edge-to-edge underneath it, and macOS still draws the window's corner and
 * shadow for free. That makes the top-left corner of the page a shared space:
 * the traffic lights are native and always composite above everything the
 * webview draws, so the shell has to leave room for them rather than negotiate.
 *
 * These four numbers are that room, and they are load-bearing in both
 * directions — `ui/desktop/src-tauri/src/chrome.rs` holds the same values as
 * Rust constants, `tauri.conf.json` holds them again as the only path that
 * actually applies them (A1a's binding verdict), and `shell.test.ts` fails if
 * the three copies ever disagree.
 *
 * `trafficLights.y` is NOT the distance from the top of the window. AppKit
 * sizes the titlebar container `buttonSize + y` tall and pins it to the top
 * edge, while the button keeps its own 9pt origin inside it — so the visible
 * inset is `y - 9`. y = 22 puts a 14pt button 13pt down, centred in the 40pt
 * `titlebar` band.
 *
 * `rail.collapsed` is 84 (72pt button span plus an equal 12pt right margin) rather than the 64 it was before the rail went
 * full-height: the three window buttons span `x + 60 = 72pt` and now sit
 * INSIDE the rail, so anything narrower hangs the zoom button over the rail's
 * edge onto the content pane. That constraint is what fixed x at 12.
 */
export const shell = {
  /** Height of the titlebar band, in the sidebar and over the content alike. */
  titlebar: 40,
  /** Native window-control geometry. Mirrors `chrome.rs` / `tauri.conf.json`. */
  trafficLights: { x: 12, y: 22, buttonSize: 14, spacing: 23 },
  /** Sidebar rail width, open and collapsed. */
  rail: { open: 208, collapsed: 84 },
} as const;

/** Window-left edge to the right edge of the zoom button, in px. */
export function trafficLightSpan(x: number = shell.trafficLights.x): number {
  const { spacing, buttonSize } = shell.trafficLights;
  return x + 2 * spacing + buttonSize;
}

/**
 * The ink to print on a fixed IDENTITY-TRIM fill — `AGENT_TRIM` in
 * `components/world/shared/palette.ts`.
 *
 * A function, not a token, and that is the whole point. The trim palette is
 * frozen and theme-independent (an agent's colour is its identity, never
 * repainted by state or theme), and it is neither one hue nor one lightness:
 * `henry` is a near-white gold at 91% lightness, `strix` a dark oxblood at
 * 42%. So there is no single ink that is legible on all of them, and the
 * Finance lane was right to hand-pick `#3d2e0a` for the Financier's gold
 * rather than reach for `textOnCyan`'s blue-black — but hand-picking is a
 * per-agent decision that has to be made again for every future agent, and
 * `world/**` alone carries twelve.
 *
 * The RULE is what generalises: ink on identity trim is that trim, taken to
 * ink. Same hue, saturation pushed up, lightness driven away from the trim's
 * until the pair clears AA — dark first, and toward light for the trims no
 * dark ink can clear.
 *
 * The derivation is checked against the value Finance chose by eye:
 * `inkOnTrim(AGENT_TRIM.financier)` returns `#3d2e0a`, which is that value.
 * That agreement is the argument for the formula; `identityInk.test.ts`
 * pins it, along with >= 4.5:1 for every entry in the frozen palette.
 *
 * Added 2026-09-02 at lane R11's request (a generic "ink on a bright identity
 * -trim fill"), and it retires `FinanceView.tsx`'s local `FINANCIER_BADGE_INK`
 * and its `financeColors.test.ts` allowlist entry.
 */
export function inkOnTrim(trim: string): string {
  const { h, s: sat } = hexToHsl(trim);
  // Dark first, from the 14% the Financier's ink sits at and downward; then,
  // for the trims no dark ink can clear, the same construction upward. The
  // ladder matters: a MID-lightness trim (librarian, polybot) clears AA with
  // neither a 14% ink nor a 96% one, and simply picking a polarity would ship
  // a 3.6:1 label. Walking to the first rung that clears it keeps the ink as
  // close to the trim as legibility allows, instead of jumping to flat black.
  const candidates: string[] = [];
  for (let l = 0.14; l >= -0.001; l -= 0.02) {
    candidates.push(hslToHex(h, Math.min(0.75, sat * 1.5), Math.max(0, l)));
  }
  for (let l = 0.96; l <= 1.001; l += 0.02) {
    candidates.push(hslToHex(h, Math.min(0.35, sat), Math.min(1, l)));
  }
  const passing = candidates.find(c => contrastRatio(c, trim) >= 4.5);
  if (passing) return passing;
  // Unreachable for the current palette, and a sane floor if a future trim is
  // pathological: the most legible thing we can draw.
  return candidates.reduce((best, c) =>
    contrastRatio(c, trim) > contrastRatio(best, trim) ? c : best);
}

/** #rgb / #rrggbb -> {h in [0,360), s and l in [0,1]}. */
function hexToHsl(hex: string): { h: number; s: number; l: number } {
  const [r, g, b] = hexToRgb(hex).map(v => v / 255);
  const max = Math.max(r, g, b), min = Math.min(r, g, b);
  const l = (max + min) / 2;
  const d = max - min;
  if (d === 0) return { h: 0, s: 0, l };
  const s = d / (1 - Math.abs(2 * l - 1));
  let h: number;
  if (max === r) h = 60 * (((g - b) / d) % 6);
  else if (max === g) h = 60 * ((b - r) / d + 2);
  else h = 60 * ((r - g) / d + 4);
  return { h: (h + 360) % 360, s, l };
}

function hslToHex(h: number, s: number, l: number): string {
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = l - c / 2;
  const seg = Math.floor(h / 60) % 6;
  const rgb = [
    [c, x, 0], [x, c, 0], [0, c, x], [0, x, c], [x, 0, c], [c, 0, x],
  ][seg].map(v => Math.round((v + m) * 255));
  return `#${rgb.map(v => v.toString(16).padStart(2, '0')).join('')}`;
}

function hexToRgb(hex: string): [number, number, number] {
  const h = hex.replace('#', '');
  const full = h.length === 3 ? h.split('').map(c => c + c).join('') : h;
  return [0, 2, 4].map(i => parseInt(full.slice(i, i + 2), 16)) as [number, number, number];
}

/** WCAG 2.x contrast ratio. Exported so gates can assert legibility. */
export function contrastRatio(a: string, b: string): number {
  const lum = (hex: string) => {
    const [r, g, b2] = hexToRgb(hex).map(v => {
      const c = v / 255;
      return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b2;
  };
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/**
 * Stacking layers (step A7). There was no scale: 25 distinct values from 1 to
 * '99999', and the order was written down nowhere (UI audit §1.7). These are
 * the values the app ALREADY uses, named — not renumbered — so adopting a
 * token can never reorder anything. Bottom to top:
 *
 *   rail 2          the sidebar rail's own stacking context
 *   overlay 10      Settings / Skills / History panels over the workspace
 *   dock 80         the narrow chat dock and docked detail panes
 *   modal 120       DetailModal's scrim and panel (portalled to <body>)
 *   tray 124        the notification tray   } above the modal (R1-M2): a
 *   toast 125       toasts, save-error chip } failure raised by a button IN a
 *                   dialog must be visible and clickable over that dialog
 *   popover 130     body-portalled popovers and menus — ABOVE the modal, so
 *                   a menu opened inside a dialog is not hidden by it
 *   recorder 999    the floating meeting recorder; its picker at 1000
 *   voiceConfirm 9000, launcher 9999, tooltip 9999
 *   inspector 10000 the inspection panel
 *   highlight 99999 the agent's navigate-to highlight ring
 *
 * The launcher, voice card, recorder and inspector deliberately float above
 * modals (ChatLauncher dodges modal footers on purpose). Raw numbers only
 * compare within one stacking context; native child webviews (the in-app
 * browser) paint above all of it regardless.
 */
export const z = {
  base: 0, raised: 1, rail: 2, overlay: 10, dock: 80,
  modal: 120, tray: 124, toast: 125, popover: 130, recorder: 999, recorderPicker: 1000,
  voiceConfirm: 9000, launcher: 9999, tooltip: 9999, inspector: 10000, highlight: 99999,
} as const;

export const tokens = { color, font, type, textSize, tabularNums, ease, duration, space, radius, shape, shell, z } as const;
export type DesignTokens = typeof tokens;

// ── Theme gradients + colors ────────────────────────────────────────
export type ThemeId = 'graphite' | 'dark' | 'aurora' | 'silver';

/** Per-theme color overrides. Components use useTheme().colors for theme-aware colors. */
export interface ThemeColors {
  bg: string; bgDeeper: string; surface: string; surfaceHi: string;
  border: string; borderHi: string;
  cyan: string; cyanWash: string; cyanSoft: string; cyanGlow: string;
  purple: string; purpleBright: string; purpleSoft: string; purpleGlow: string;
  text: string; textMuted: string; textDim: string;
  danger: string; dangerStrong: string;
  /** Content-card contact shadow — faint, because content is flat (D13). */
  cardShadow: string;
  /** Discrete elevation ladder for floating layers — the spec's (§2.4)
   *  shadow-control / shadow-panel / shadow-sheet, theme-aware. Use the level
   *  that matches prominence: raised = floating controls, overlay = menus /
   *  popovers / panels, floating = sheets, modals, toasts. Static content stays
   *  border-first, flat. */
  elevationRaised: string;
  elevationOverlay: string;
  elevationFloating: string;
  /** Top-edge highlight for metallic cards (empty string on dark themes) */
  cardHighlight: string;
  /** Brand ribbon gradient for primary buttons / AI moments */
  ribbonGradient: string;
  /** User chat bubble surface */
  userBubble: string;
  /** User chat bubble text */
  userBubbleText: string;
  /** Inset surface for inputs */
  inputBg: string;
  /** On-accent text (white on the blue→violet gradient/ribbon buttons) */
  textOnAccent: string;
  /**
   * The accent AS TEXT (step A8). `cyan` is a fill colour first: on silver,
   * #00BFEF text is 2.17:1 on white — 240 sites wrote it as text anyway,
   * including every selected segmented tab and ghostOn button label. This is
   * the same hue taken dark enough to read (silver #007897, 4.86:1 on white,
   * 4.5:1 on the cyanSoft selection wash); on the dark themes cyan already
   * reads at 8.8:1 and this is cyan itself. Use it for accent-coloured TEXT and
   * glyphs; keep `cyan` for fills, rings and dots.
   */
  accentText: string;
  /**
   * Secondary text ON GLASS (C, from the phase-2 open list): the step that
   * holds 4.5:1 over pure black AND pure white on the bar, panel and
   * large-panel tiers (semanticContrast.test.ts). Since C5 every theme's
   * `textMuted` clears that itself, so this equals textMuted everywhere
   * except under Increase Contrast; it stays as the name glass surfaces use.
   */
  textMutedOnGlass: string;
  /**
   * The macOS selection model (R1-H2). A highlighted menu item and a selected
   * list row are a SOLID accent fill with white text — Apple's
   * selectedContentBackground — not accent-coloured text on a faint wash
   * (accentText on cyanSoft over bgDeeper was 4.19:1; a cyan menu highlight
   * on silver 2.17:1). #007897 carries white at 5.08:1 on every theme.
   */
  accentFill: string;
  /** Text and glyphs on `accentFill` / `dangerFill`. */
  onAccentFill: string;
  /** Destructive highlight (a destructive menu item under the pointer). */
  dangerFill: string;
  /** Success / warning as TEXT: AA on bg, surface, surfaceHi and bgDeeper
   *  (silver's success #059669 is 3.77:1 on white, warning #D97706 3.2:1). */
  successText: string;
  warningText: string;
  /** Danger as text on glass (spec §6.1 --red-on-glass): AA over black and
   *  white content on the text-bearing tiers. */
  dangerOnGlass: string;
  /** The raised segment in a segmented control (spec §6.6 thumb): the
   *  selected label sits on it in `text`, not in accent on a wash. */
  selectionThumb: string;
  /** Keyboard focus ring colour (A8; spec §2.6 keyboardFocusIndicator is the
   *  accent at 50%). Composited over bg/surface it clears 3:1 (WCAG 1.4.11). */
  focusRing: string;
  /** L8 (review R1): the second tone of the ring, a 1px hairline between the
   *  ring and the surface where the ring alone can vanish — on/next to the
   *  accent fills and on glass. The theme's opposite extreme (white on the
   *  dark themes, near-black on silver), so on every worst-case backdrop at
   *  least one of the two tones clears 3:1 (semanticContrast gates it). */
  focusHalo: string;
  /** X3: the selection fill while the window is NOT key (spec §1.1, §6.8
   *  `--selection-inactive`): a neutral grey that `text` sits on at AA. The
   *  accent selection, prominent buttons and the rail's selection fall back
   *  to it under `<html data-inactive="true">` (styles/windowFocus.ts). */
  selectionInactive: string;
  /** Text/iconography sitting on a FLAT cyan accent fill (solid `colors.cyan`
   *  buttons, active pills). Cyan is bright in every theme, so on-cyan text must
   *  be a fixed dark ink — white/`colors.bg` fails WCAG contrast (and inverts to
   *  near-white on the silver theme). Never use textOnAccent on a flat-cyan fill. */
  textOnCyan: string;
  /** Success semantic */
  success: string;
  /** Warning semantic */
  warning: string;
  /** Staleness semantic — a figure whose AGE is the thing worth noticing.
   *  Deliberately not `warning`: nothing is wrong with a three-month-old
   *  memory or a dashboard that lost its poll, they are just no longer current,
   *  and a console that shouts about age has nothing left for a real fault.
   *  Aged amber: clearly out of the quiet range, clearly not an alarm. */
  stale: string;
  /** Tint of `stale` for the surface behind it (a chip fill, a caption's dot). */
  staleSoft: string;
  /** Inline code background */
  codeBg: string;
  /** Inline code text */
  codeText: string;
  /**
   * Neutral interaction fills — the theme-safe replacement for the
   * `rgba(255,255,255,0.06)` idiom, which is written 202 times across the app
   * and is *invisible* on silver: white at 6% over a white surface is white.
   * These carry the theme's own ink, so the same token reads as a lift on the
   * void and as a shade on the pearl.
   *
   * `fillSubtle` = resting tint (a zebra row, an inactive chip).
   * `fillHover` / `fillActive` = the pointer ladder every interactive element
   * owes a Mac user (D10). Use them for the *fill*; brightness/scale carry the
   * rest of the press feedback.
   */
  fillSubtle: string;
  fillHover: string;
  fillActive: string;
  /**
   * Scrim behind a modal or a dismissable overlay — the layer that takes the
   * content behind it out of contention. Not a glass surface and never
   * blurred: it is the thing glass would sit *on*.
   */
  veil: string;
}

/**
 * One glass material, as the four properties a surface needs to wear it.
 *
 * `background` is translucent and `backdropFilter` is real only because these
 * two always travel together — the app's standing bug was a `backdropFilter`
 * paired with an OPAQUE `colors.surface`, which blurs nothing at a full
 * compositing pass's cost. Spread the whole token or none of it.
 *
 * `opaque` is the same surface with the translucency taken out, for Reduce
 * Transparency. It is the theme's flat surface colour, deliberately: under
 * that setting `glass` and `glassHi` collapse to the same fill, which is what
 * the setting means.
 */
export interface GlassSurface {
  background: string;
  backdropFilter: string;
  /** Specular top edge, shaded bottom edge, hairline, ambient depth. */
  boxShadow: string;
  /** Reduce-Transparency fallback fill (see `getReduceTransparency`). */
  opaque: string;
}

/**
 * The glass token set — the spec's three tiers, plus the two names the app
 * already speaks (Liquid Glass spec §2.5, step A5).
 *
 *   control  floating buttons and toolbar groups over content. Thinnest
 *            tint, smallest blur. Never carries body copy or secondary text.
 *   bar      the toolbar band once content scrolls beneath it (hard edge).
 *   panel    menus, popovers, sheets, tooltips, toasts, HUD panels — anything
 *            that carries text, so Apple's "regular" glass at a higher tint.
 *   glass    = panel. The default floating material the existing 28 call
 *            sites spread; they carry text, so they get the text tier.
 *   glassHi  LARGE floating surfaces (inspectors, the rail's opaque fallback)
 *            — panel at the spec's "tinted" column. MORE opaque, the rule
 *            people find backwards and Apple states: large glass "appears
 *            more opaque" (HIG Materials) and refuses the polarity flip.
 *
 * Tints are the spec's default "medium" column — it mirrors macOS 27's
 * default Liquid Glass slider notch — and are checked against THIS app's
 * text, not Apple's: `semanticContrast.test.ts` composites each tier over
 * pure black and pure white and requires `text` at 4.5:1 on every tier and
 * `textMuted` at 4.5:1 worst case on the text tiers (C5: the old 3:1 floor
 * for secondary text on glass is WCAG's LARGE-text ratio, and secondary
 * text here is 11-13px).
 *
 * There is still no `clear` tier: Apple's Clear is for controls over rich
 * media, and the one candidate (HUD over the 3D world) is a surface pass's
 * call, against a real backdrop.
 */
export interface ThemeGlass {
  glass: GlassSurface;
  glassHi: GlassSurface;
  control: GlassSurface;
  bar: GlassSurface;
  panel: GlassSurface;
}

/**
 * Per-tier material, light (silver) / dark polarity. Spec §2.5 values, all (D)
 * in the spec, with one deliberate deviation: the spec's panel blur is 28px;
 * it is 24px here because `glass` (= panel) is also worn by PERSISTENT
 * surfaces, and 24px is the performance ceiling `glassTokens.test.ts` holds.
 * At an 82–86% tint the difference does not read.
 */
export const GLASS_TIERS = {
  control: { light: 0.64, dark: 0.76, blur: 12, saturate: 180 },
  bar:     { light: 0.80, dark: 0.84, blur: 20, saturate: 160 },
  panel:   { light: 0.82, dark: 0.86, blur: 24, saturate: 150 },
  glassHi: { light: 0.92, dark: 0.94, blur: 24, saturate: 150 },
} as const;

const DARK_COLORS: ThemeColors = {
  bg: color.bg, bgDeeper: color.bgDeeper, surface: color.surface, surfaceHi: color.surfaceHi,
  border: color.border, borderHi: color.borderHi,
  cyan: color.cyan, cyanWash: color.cyanWash, cyanSoft: color.cyanSoft, cyanGlow: color.cyanGlow,
  purple: color.purple, purpleBright: color.purpleBright, purpleSoft: color.purpleSoft, purpleGlow: color.purpleGlow,
  text: color.text, textMuted: color.textMuted, textDim: color.textDim,
  danger: color.danger,
  dangerStrong: color.dangerStrong,
  // A7 (spec §2.4, §6.9): content cards are flat — they carry their own 1px
  // border, so the card shadow is only the faint contact shadow. The three
  // floating levels are the spec's shadow-control / -panel / -sheet, dark.
  cardShadow: '0 1px 2px rgba(0,0,0,0.24)',
  elevationRaised: '0 1px 2px rgba(0,0,0,0.20), 0 4px 12px rgba(0,0,0,0.28)',
  elevationOverlay: '0 0 0 0.5px rgba(0,0,0,0.40), 0 10px 30px rgba(0,0,0,0.40)',
  elevationFloating: '0 0 0 0.5px rgba(0,0,0,0.45), 0 24px 64px rgba(0,0,0,0.55)',
  cardHighlight: '',
  ribbonGradient: 'linear-gradient(135deg, #00D5FF 0%, #6366F1 50%, #8D44AE 100%)',
  userBubble: 'rgba(141,68,174,0.18)',
  userBubbleText: '#FFFFFF',
  inputBg: '#1E2433',
  textOnAccent: '#FFFFFF',
  textOnCyan: '#04141B',
  accentText: color.cyan,
  textMutedOnGlass: color.textMuted,
  accentFill: '#007897',
  onAccentFill: '#FFFFFF',
  dangerFill: '#C53030',
  successText: '#34D399',
  warningText: '#FBBF24',
  dangerOnGlass: color.danger,
  selectionThumb: '#2A3245',
  focusRing: 'rgba(0,213,255,0.5)',
  focusHalo: '#FFFFFF',
  selectionInactive: '#3A4150',
  success: '#34D399',
  warning: '#FBBF24',
  // 8.6:1 on the dark ground, and a hue nobody mistakes for the amber alarm.
  stale: '#D0A45C',
  staleSoft: 'rgba(208,164,92,0.16)',
  codeBg: 'rgba(0,0,0,0.30)',
  codeText: '#00D5FF',
  // White ink on the void. The ladder is 4/7/11 — 7 is `color.border`'s alpha
  // on purpose, so a hovered fill and a hairline are the same weight of light.
  fillSubtle: 'rgba(255,255,255,0.04)',
  fillHover: 'rgba(255,255,255,0.07)',
  fillActive: 'rgba(255,255,255,0.11)',
  // bgDeeper (#070B14) at 62% — deep enough that a card behind a modal stops
  // competing, short of the flat blackout that loses all sense of place.
  veil: 'rgba(7,11,20,0.62)',
};
const GRAPHITE_COLORS: ThemeColors = {
  ...DARK_COLORS,
  bg: '#16171A',
  bgDeeper: '#101113',
  surface: '#222327',
  surfaceHi: '#2B2C31',
  border: 'rgba(255,255,255,0.08)',
  inputBg: '#222327',
  textMuted: '#B6B9C0',
  textDim: '#92969E',
  textMutedOnGlass: '#B6B9C0',
  selectionThumb: '#34363D',
  selectionInactive: '#3D3F47',
  veil: 'rgba(16,17,19,0.64)',
};
const AURORA_COLORS: ThemeColors = {
  ...DARK_COLORS,
  bg: '#110924',
  bgDeeper: '#0A0516',
  surface: '#24183B',
  surfaceHi: '#2E204A',
  border: 'rgba(216,180,254,0.10)',
  borderHi: 'rgba(168,85,204,0.34)',
  inputBg: '#24183B',
  userBubble: 'rgba(168,85,204,0.24)',
  textMuted: '#BCB4CC',
  textDim: '#9A90B0',
  textMutedOnGlass: '#BCB4CC',
  selectionThumb: '#3A285C',
  selectionInactive: '#42335E',
  ribbonGradient: 'linear-gradient(135deg, #00D5FF 0%, #6366F1 50%, #A855CC 100%)',
  veil: 'rgba(10,5,22,0.64)',
};
const SILVER_COLORS: ThemeColors = {
  // Surfaces — Pearl White base, white glass cards
  bg: '#F8FAFC',             // Pearl White (page background)
  bgDeeper: '#EEF2F7',      // Chrome Mist (secondary/inset bg)
  surface: '#FFFFFF',        // Pure white glass cards
  surfaceHi: '#F8FAFC',     // Elevated (modals, popovers)
  // Borders — Titanium Gray hairline
  border: 'rgba(167,176,190,0.35)',
  borderHi: 'rgba(0,191,239,0.40)',  // Cyan focus
  // Accents — brand cyan/violet
  cyan: '#00BFEF',           // Cyan Intelligence
  // Same step below Soft as the dark theme takes (0.04 x 0.10/0.14), because
  // silver dials the whole cyan family down by that ratio already.
  cyanWash: 'rgba(0,191,239,0.03)',
  cyanSoft: 'rgba(0,191,239,0.10)',
  cyanGlow: 'rgba(0,191,239,0.25)',
  purple: '#8B5CFF',         // Violet Memory
  purpleBright: '#9B6FFF',
  purpleSoft: 'rgba(139,92,255,0.10)',
  purpleGlow: 'rgba(139,92,255,0.25)',
  // Text — Graphite
  text: '#1E2530',           // Graphite Text (primary) — 14.5:1 on white
  textMuted: '#4B5563',      // Cool grey — 7.0:1 on white (AA)
  // A8: was #6B7585 — 4.45:1 on the pearl bg. Now 4.86:1 on bg, 5.08 on white.
  textDim: '#656F7F',        // Titanium Gray
  // Semantic
  danger: '#DC2626',
  dangerStrong: '#DC2626',
  // Elevation — soft shadow + glass edge (cards MUST float via shadow, not color)
  // A7: spec §2.4 light values in graphite. Silver keeps a touch more contact
  // shadow than the spec's 0.04 because a white card sits on a near-white
  // page; the old 0 2px 12px lift was content-layer elevation (D13 forbids).
  cardShadow: '0 1px 2px rgba(30,37,48,0.06), 0 1px 4px rgba(30,37,48,0.04)',
  elevationRaised: '0 1px 2px rgba(30,37,48,0.08), 0 4px 12px rgba(30,37,48,0.10)',
  elevationOverlay: '0 0 0 0.5px rgba(30,37,48,0.12), 0 10px 30px rgba(30,37,48,0.18)',
  elevationFloating: '0 0 0 0.5px rgba(30,37,48,0.14), 0 24px 64px rgba(30,37,48,0.28)',
  cardHighlight: 'inset 0 1px 0 rgba(255,255,255,0.9)',
  // Brand ribbon — DECORATIVE ONLY (C5). No text may sit on it: white is
  // 2.17:1 on the #00BFEF stop, under even the large-text 3:1. Today it
  // paints only the streaming dots and the forum brand rule.
  ribbonGradient: 'linear-gradient(135deg, #00BFEF 0%, #3A7BFF 30%, #8B5CFF 100%)',
  userBubble: '#DCCBFF',     // Soft Lavender
  userBubbleText: '#1E2530', // Graphite (BLACK text)
  inputBg: '#EEF2F7',       // Chrome Mist (recessed)
  textOnAccent: '#FFFFFF',
  textOnCyan: '#04141B',    // Deep ink — ~12:1 on #00BFEF (white would be ~1.9:1)
  accentText: '#007897',    // A8: cyan as text, 4.86:1 on white (#00BFEF is 2.17)
  textMutedOnGlass: '#4B5563', // = textMuted: 4.7:1 on the bar tier over black
  accentFill: '#007897',
  onAccentFill: '#FFFFFF',
  dangerFill: '#DC2626',       // white 4.83:1
  successText: '#047857',      // 4.88:1 on bgDeeper (success #059669 is 3.77 on white)
  warningText: '#92400E',      // warning #D97706 is 3.2:1 on white
  dangerOnGlass: '#991B1B',    // 5.17:1 on the bar tier over black
  selectionThumb: '#FFFFFF',
  focusRing: 'rgba(0,120,151,0.8)', // accentText at 80%: 3.4:1 on bg (50% is 2.1)
  focusHalo: '#111827',
  selectionInactive: '#D9DDE3',
  success: '#059669',
  warning: '#D97706',
  // Amber-700 — 4.9:1 on white (AA), a step deeper than the warning amber so
  // age still reads as age on the light theme.
  stale: '#A16207',
  staleSoft: 'rgba(161,98,7,0.10)',
  codeBg: '#EEF2F7',          // Chrome Mist — 1.1:1 vs white (subtle tint)
  codeText: '#0369A1',        // Sky-700 — 5.5:1 on Chrome Mist (AA)
  // Graphite ink (30,37,48 = `text`) at the same 4/7/11 ladder. This is the
  // half that was missing: white-alpha fills are literally invisible here, so
  // every hover written that way simply did not exist on the light theme.
  fillSubtle: 'rgba(30,37,48,0.04)',
  fillHover: 'rgba(30,37,48,0.07)',
  fillActive: 'rgba(30,37,48,0.11)',
  // Lighter than the dark theme's veil, and correctly so — on a pearl ground a
  // 62% graphite scrim reads as a blackout, not as a recede.
  veil: 'rgba(30,37,48,0.40)',
};

// ── Colour at an opacity ─────────────────────────────────────────────

/**
 * Parse `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()` / `rgba()` (comma or space
 * syntax) into channels plus alpha. `null` for anything else — a `var()`, a
 * gradient, a named colour.
 */
function _channels(color: string): [number, number, number, number] | null {
  const c = color.trim();
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/i.exec(c);
  if (hex) {
    const h = hex[1].length === 3 ? hex[1].split('').map(x => x + x).join('') : hex[1];
    const a = h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1;
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), a];
  }
  const fn = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)\s*(?:[,/]\s*([\d.]+%?))?\s*\)$/i.exec(c);
  if (fn) {
    const raw = fn[4];
    const a = raw === undefined ? 1 : raw.endsWith('%') ? parseFloat(raw) / 100 : parseFloat(raw);
    return [Number(fn[1]), Number(fn[2]), Number(fn[3]), a];
  }
  return null;
}

/** Three decimals: enough for 8-bit alpha (1/255 = 0.0039), no float noise. */
const _a3 = (a: number) => Math.round(Math.min(1, Math.max(0, a)) * 1000) / 1000;

/**
 * A colour at an opacity, whatever format the colour is written in (step A2).
 *
 * Replaces the hex-suffix idiom — 186 sites (154 template strings, 32 string
 * concatenations) that appended two hex digits to a token, e.g. cyan + "22",
 * and so silently assumed every token is a bare `#RRGGBB`. The day one became `rgba()`, `rgb()` or a P3 value, each of
 * those produced an invalid colour and the declaration vanished without an
 * error. `alpha(colors.cyan, 0.133)` gives the same pixels for a hex token
 * and the right ones for any other format.
 *
 * `a` multiplies an alpha the colour already has, so a translucent token
 * gets fainter rather than snapping to `a`. An unparseable colour (a `var()`)
 * falls back to `color-mix()`, which WebKit has from 16.2; every token in
 * this file parses, so that branch is for callers passing their own.
 */
export function alpha(color: string, a: number): string {
  const ch = _channels(color);
  if (!ch) return `color-mix(in srgb, ${color} ${_a3(a) * 100}%, transparent)`;
  const [r, g, b, own] = ch;
  return `rgba(${r},${g},${b},${_a3(own * a)})`;
}

// ── Glass ────────────────────────────────────────────────────────────

/** `#RRGGBB` -> `rgba(r,g,b,a)` at exactly `alpha`, the format the glass and
 *  rail tokens (and their pinned tests) are written in. */
function _rgba(hex: string, alpha: number): string {
  const ch = _channels(hex);
  if (!ch) throw new Error(`_rgba: not a solid colour: ${hex}`);
  return `rgba(${ch[0]},${ch[1]},${ch[2]},${alpha})`;
}

/**
 * Build a theme's two glass surfaces from its own opaque surface colour.
 *
 * Derived, not hand-written, for one reason: glass must read as the same
 * material family as the flat surfaces beside it. If a theme ever retunes
 * `surface`, its glass follows in the same commit instead of drifting a shade
 * off and needing to be noticed. (Each theme has its own surface, so each
 * gets its own glass.)
 *
 * `light` inverts the rim polarity rather than the whole recipe: the specular
 * highlight stays on TOP in both — light comes from above in both themes —
 * but on a pearl ground the bottom edge softens instead of darkening, and the
 * ambient shadow is cool graphite, because black is invisible on white.
 */
/**
 * The rim, spec §2.4/§6.2: a bright specular top edge, a darker bottom edge
 * (the macOS 27 look) and a 0.5px hairline all round — one device pixel at
 * 2x. CSS cannot draw the spec's masked-gradient `::before` from an inline
 * style, so the two edges are inset shadows: the cheap stand-in for lensing.
 * Silver keeps graphite (30,37,48) where the spec writes black, as the light
 * theme's shadows always have.
 */
function _rim(light: boolean): [specular: string, shaded: string, hairline: string] {
  return light
    ? ['inset 0 0.5px 0 rgba(255,255,255,0.80)', 'inset 0 -0.5px 0 rgba(30,37,48,0.07)', 'inset 0 0 0 0.5px rgba(255,255,255,0.50)']
    : ['inset 0 0.5px 0 rgba(255,255,255,0.28)', 'inset 0 -0.5px 0 rgba(0,0,0,0.30)', 'inset 0 0 0 0.5px rgba(255,255,255,0.14)'];
}

/** Ambient depth per tier (spec §2.4): a control floats a little, a panel
 *  floats further; a bar is docked and casts nothing. */
function _ambient(light: boolean, tier: 'control' | 'bar' | 'panel'): string[] {
  const ink = light ? '30,37,48' : '0,0,0';
  if (tier === 'bar') return [];
  if (tier === 'control') {
    return light
      ? [`0 1px 2px rgba(${ink},0.08)`, `0 4px 12px rgba(${ink},0.10)`]
      : [`0 1px 2px rgba(${ink},0.20)`, `0 4px 12px rgba(${ink},0.28)`];
  }
  return light
    ? [`0 0 0 0.5px rgba(${ink},0.12)`, `0 10px 30px rgba(${ink},0.18)`]
    : [`0 0 0 0.5px rgba(${ink},0.40)`, `0 10px 30px rgba(${ink},0.40)`];
}

/**
 * Build a theme's glass tiers from its own opaque surface colour.
 *
 * Derived, not hand-written: glass must read as the same material family as
 * the flat surfaces beside it, so a theme that retunes `surface` takes its
 * glass with it. (Every theme has its own surface, hence its own glass.)
 * `opaque` — the Reduce Transparency fill — is the flat surface for every tier:
 * under that setting the distinction between tiers was a distinction in
 * translucency, and it goes.
 */
/**
 * Increase Contrast (spec §1.1: "makes elements predominantly black or white
 * and highlights them with a contrasting border"; §6.1 values, (D)): the tint
 * rises to near-opaque and the soft specular rim becomes a 1px solid border.
 */
const GLASS_TIERS_IC = { control: 0.92, bar: 0.95, panel: 0.96, glassHi: 0.97 } as const;
function _rimIC(light: boolean): string[] {
  return [light ? 'inset 0 0 0 1px rgba(30,37,48,0.55)' : 'inset 0 0 0 1px rgba(255,255,255,0.60)'];
}

function _glass(surface: string, light: boolean, ic = false): ThemeGlass {
  const tier = (key: keyof typeof GLASS_TIERS, depth: 'control' | 'bar' | 'panel'): GlassSurface => {
    const t = GLASS_TIERS[key];
    return {
      background: _rgba(surface, ic ? GLASS_TIERS_IC[key] : light ? t.light : t.dark),
      backdropFilter: `blur(${t.blur}px) saturate(${t.saturate}%)`,
      boxShadow: [...(ic ? _rimIC(light) : _rim(light)), ..._ambient(light, depth)].join(', '),
      opaque: surface,
    };
  };
  const panel = tier('panel', 'panel');
  return {
    glass: panel,
    glassHi: tier('glassHi', 'panel'),
    control: tier('control', 'control'),
    bar: tier('bar', 'bar'),
    panel,
  };
}

/**
 * `saturate()` is doing real work in every filter and is not decoration:
 * `blur()` alone averages the backdrop toward grey haze, and it is the
 * saturation boost that makes the result read as glass rather than as fog.
 */
export const THEME_GLASS: Record<ThemeId, ThemeGlass> = {
  graphite: _glass(GRAPHITE_COLORS.surface, false),
  dark: _glass(DARK_COLORS.surface, false),
  aurora: _glass(AURORA_COLORS.surface, false),
  silver: _glass(SILVER_COLORS.surface, true),
};

/** The glass tiers under Increase Contrast, derived the same way. */
export const THEME_GLASS_IC: Record<ThemeId, ThemeGlass> = {
  graphite: _glass(GRAPHITE_COLORS.surface, false, true),
  dark: _glass(DARK_COLORS.surface, false, true),
  aurora: _glass(AURORA_COLORS.surface, false, true),
  silver: _glass(SILVER_COLORS.surface, true, true),
};

export function getThemedGlass(): ThemeGlass {
  return (getIncreaseContrast() ? THEME_GLASS_IC : THEME_GLASS)[_activeTheme];
}

/** The one edge of a docked glass surface that meets another surface. */
export type GlassSeam = 'right' | 'bottom';

/**
 * The glass rim for a surface DOCKED to the window's structure — the rail,
 * the view header — rather than floating free like a popover or a toast.
 *
 * The token's rim draws its hairline as `inset 0 0 0 1px`: a ring on all four
 * sides, correct for a free-floating box. A docked bar has one real seam. On
 * the others the ring drew lines where nothing meets: along the macOS window
 * frame (the rail's left, top and bottom), under the titlebar band (the
 * header's top) — and, where the two glass surfaces touch, the header's left
 * ring sat against the rail's right ring, so the rail/content seam was 2px in
 * the header band and 1px everywhere below it. The live Home screenshot of the
 * first glass pass only checked the rail edge below the header, so it could
 * not catch that.
 *
 * So: the specular top edge (that is the light, not a border), the hairline on
 * the seam alone, and the variant's own ambient depth. The shaded bottom edge
 * stays only when the bottom IS the seam. Same colours as `THEME_GLASS`, so it
 * is still the same material, just cut to fit where it is mounted.
 */
export function glassSeamShadow(theme: ThemeId, _variant: 'glass' | 'glassHi' | 'bar', seam: GlassSeam): string {
  const { border } = THEME_COLORS[theme];
  const light = theme === 'silver';
  const [specular, shaded] = _rim(light);
  const hairline = seam === 'right' ? `inset -1px 0 0 0 ${border}` : `inset 0 -1px 0 0 ${border}`;
  const parts = seam === 'bottom' ? [specular, shaded, hairline] : [specular, hairline];
  // L5: a DOCKED surface (the rail, the view header) casts nothing — the
  // spec's toolbar band and edge-to-edge sidebar are hairlines, not lifts
  // (§2.1, §2.4, §6.4). The parameter stays so callers name their material.
  return parts.join(', ');
}

/**
 * The sidebar rail's tint now that the main window is TRANSPARENT and macOS's
 * own `sidebar` material (NSVisualEffectView, via Tauri `windowEffects`) is
 * what sits behind it (since 2026-09-19; `NATIVE_WINDOW_IS_OPAQUE` is false).
 *
 * Why a separate token and not `glassHi`: glassHi is 90% opaque because it has
 * to carry legibility on its own over web content. Over the native material
 * that 90% would bury the very vibrancy the transparent window pays for (a
 * review of "There is no liquid glass anywhere" caught exactly that — the old
 * `gradient.sidebar` was 60%). The native material already blurs and dims the
 * wallpaper, so the rail only needs enough of the theme's own surface to keep
 * the theme's identity — and to keep dark labels readable when the app theme
 * and the native appearance disagree. The material follows `NSApp.appearance`,
 * which App.tsx sets from the theme (`setTheme`; `null` under System), so they
 * agree in normal use; the pearl theme keeps more for the moments they do not
 * (an external appearance flip before the app re-applies its own).
 *
 * Provisional numbers, to be confirmed by eye on the real window alongside the
 * GPU re-measurement that gates the transparent window itself.
 */
export const RAIL_FILL_OVER_VIBRANCY: Record<ThemeId, string> = {
  // 0.5 -> 0.62+ (facelift phase 1): over a bright wallpaper the rail's labels
  // lost contrast. Each dark palette tints its own surface so System (neutral
  // graphite), Permagent dark (deep navy) and Aurora (deep plum) read clearly.
  graphite: _rgba(GRAPHITE_COLORS.surface, 0.64),
  dark: _rgba(DARK_COLORS.surface, 0.62),
  aurora: _rgba(AURORA_COLORS.surface, 0.66),
  silver: _rgba(SILVER_COLORS.surface, 0.62),
};

export interface ThemeGradients {
  workspace: string; card: string; label: string;
  shell: string; sidebar: string; navRail: string;
  dropdown: string; dropdownSolid: string;
}

export const THEME_GRADIENTS: Record<ThemeId, ThemeGradients> = {
  graphite: {
    workspace: 'radial-gradient(120% 80% at 50% 0%, #23252B 0%, #16171A 55%, #101113 100%)',
    card: 'linear-gradient(180deg, rgba(43,44,49,0.7), rgba(22,23,26,0.7))',
    shell: '#16171A',
    sidebar: 'rgba(16,17,19,0.68)',
    navRail: 'rgba(16,17,19,0.48)',
    dropdown: 'rgba(22,23,26,0.98)',
    dropdownSolid: '#16171A',
    label: 'System dark',
  },
  dark: {
    workspace: 'radial-gradient(120% 80% at 50% 0%, #102A45 0%, #081221 50%, #040912 100%)',
    card: 'linear-gradient(180deg, rgba(16,42,69,0.7), rgba(8,18,33,0.7))',
    shell: '#081221',
    sidebar: 'rgba(7,11,20,0.6)',
    navRail: 'rgba(7,11,20,0.4)',
    dropdown: 'rgba(8,18,33,0.98)',
    dropdownSolid: '#081221',
    label: 'Permagent dark',
  },
  aurora: {
    workspace: 'radial-gradient(120% 80% at 50% 0%, #26134D 0%, #110924 45%, #34135E 100%)',
    card: 'linear-gradient(180deg, rgba(52,19,94,0.55), rgba(17,9,36,0.75))',
    shell: '#110924',
    sidebar: 'rgba(17,9,36,0.72)',
    navRail: 'rgba(17,9,36,0.52)',
    dropdown: 'rgba(17,9,36,0.98)',
    dropdownSolid: '#110924',
    label: 'Aurora',
  },
  silver: {
    workspace: 'linear-gradient(180deg, #F8FAFC 0%, #F2F5F9 100%)',
    card: 'linear-gradient(180deg, #FFFFFF 0%, #FAFBFD 100%)',
    shell: '#FFFFFF',         // Pure white header (matches content, separated by border)
    sidebar: 'rgba(248,250,252,0.95)',
    navRail: 'rgba(248,250,252,0.85)',
    dropdown: 'rgba(255,255,255,0.98)',
    dropdownSolid: '#FFFFFF',
    label: 'Silver',
  },
};

const THEME_COLORS: Record<ThemeId, ThemeColors> = {
  graphite: GRAPHITE_COLORS,
  dark: DARK_COLORS,
  aurora: AURORA_COLORS,
  silver: SILVER_COLORS,
};

/**
 * Each theme under Increase Contrast (step A9; spec §1.1, §6.1). Secondary and
 * dim text move most of the way to primary, hairlines become real borders,
 * and the focus ring goes solid. Derived from the base theme so a retuned
 * theme carries its high-contrast twin with it.
 */
function _increaseContrast(c: ThemeColors, light: boolean): ThemeColors {
  return {
    ...c,
    textMuted: light ? '#374151' : '#B9BFCA',
    textDim: c.textMuted,
    textMutedOnGlass: light ? '#374151' : '#C8CDD6',
    border: light ? 'rgba(30,37,48,0.45)' : 'rgba(255,255,255,0.40)',
    borderHi: light ? 'rgba(0,100,128,0.75)' : 'rgba(0,213,255,0.60)',
    accentText: light ? '#006480' : c.accentText,
    accentFill: '#006480',
    focusRing: light ? '#006480' : c.cyan,
    focusHalo: light ? '#000000' : '#FFFFFF',
    selectionInactive: light ? '#C3C8D0' : '#4A5263',
  };
}
const THEME_COLORS_IC: Record<ThemeId, ThemeColors> = {
  graphite: _increaseContrast(GRAPHITE_COLORS, false),
  dark: _increaseContrast(DARK_COLORS, false),
  aurora: _increaseContrast(AURORA_COLORS, false),
  silver: _increaseContrast(SILVER_COLORS, true),
};

/**
 * The only inks 10px text may wear (C2.2, validation report T4).
 *
 * Apple defines three 10pt styles, but its own `secondaryLabelColor` reaches
 * only 3.95:1 on white — under WCAG 1.4.3's 4.5:1 at every size below "large"
 * — so a 10px caption needs a colour proven to clear 4.5:1 on every opaque
 * surface it can sit on (bg, bgDeeper, surface, surfaceHi, inputBg), in every
 * theme and under Increase Contrast — AND on every text-bearing glass tier
 * (bar, panel, glassHi) over pure black and pure white content (M4, review:
 * a 10px caption can sit on a popover or a HUD). Only these three hold that;
 * `semanticContrast.test.ts` proves it, and fails any 10px style in the
 * source that wears another colour, inherits one, or dims it with
 * `opacity`. Out, with their worst case on glass: textDim 3.12 (dark bar over
 * white), accentText 3.16, successText 3.41, codeText 3.69, warningText 4.41
 * (silver bar over black); and danger, stale and the fill colours, which
 * fail on opaque surfaces too.
 */
export const CAPTION_INKS = [
  'text', 'textMuted', 'textMutedOnGlass',
] as const satisfies readonly (keyof ThemeColors)[];

export function getThemedColors(): ThemeColors {
  return (getIncreaseContrast() ? THEME_COLORS_IC : THEME_COLORS)[_activeTheme];
}

/**
 * The theme's colours for text printed ON GLASS: the same palette with the
 * secondary inks swapped for `GLASS_INK` (styles/glassPlanes.ts), which hold
 * 4.5:1 over the glass cards at the field's worst case. `useTheme()` returns
 * these inside an `OnGlassContext`. Increase Contrast keeps its own inks (its
 * planes are 0.94 opaque, so its tuned colours already hold).
 */
const _glassInk: Record<string, ThemeColors> = {};
export function getOnGlassColors(): ThemeColors {
  const base = getThemedColors();
  if (getIncreaseContrast()) return base;
  const hit = _glassInk[_activeTheme];
  if (hit && hit.surface === base.surface && hit.text === base.text) return hit;
  const ink = GLASS_INK[_activeTheme];
  return (_glassInk[_activeTheme] = { ...base, textMuted: ink.muted, textDim: ink.dim, accentText: ink.accent });
}

// ── Reactive appearance prefs ────────────────────────────────────────
// Persisted to localStorage, reactive via listener set.

const _listeners: Set<() => void> = new Set();
function _notify() { _listeners.forEach(fn => fn()); }
function _get(key: string, fallback: string): string {
  try { return localStorage.getItem(key) ?? fallback; } catch { return fallback; }
}
function _set(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* */ }
  _notify();
}

// Theme. The stored PREFERENCE may be 'system' (follow the OS — neutral silver
// during light hours, neutral macOS graphite when the device is dark, distinct
// from Permagent dark's deep navy-cyan and Aurora's violet-indigo).
export type UserThemePref = 'dark' | 'aurora' | 'silver' | 'system';
export type ThemePref = ThemeId | 'system';

const THEME_PREFS: readonly UserThemePref[] = ['dark', 'aurora', 'silver', 'system'];

/** Keep old or manually-edited preferences from producing an undefined token set. */
export function normalizeThemePref(value: string | null): UserThemePref {
  if (value === 'slate') return 'silver';
  return THEME_PREFS.includes(value as UserThemePref) ? value as UserThemePref : 'dark';
}

function _prefersDark(): boolean {
  return typeof window !== 'undefined'
    && typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-color-scheme: dark)').matches;
}

function _resolve(pref: ThemePref): ThemeId {
  if (pref === 'system') return _prefersDark() ? 'graphite' : 'silver';
  return pref;
}

const _storedThemePref = _get('permagent-theme', 'dark');
let _themePref: ThemePref = normalizeThemePref(_storedThemePref);
// Migrate 'slate' -> 'silver' (one-time, idempotent)
if (_storedThemePref === 'slate') {
  _set('permagent-theme', 'silver');
}
let _activeTheme: ThemeId = _resolve(_themePref);
export function getTheme(): ThemeId { return _activeTheme; }
export function getThemePref(): ThemePref { return _themePref; }
export function getThemeGradient() { return THEME_GRADIENTS[_activeTheme]; }
export function setTheme(pref: ThemePref) {
  _themePref = pref;
  _activeTheme = _resolve(pref);
  // 'graphite' is a RESOLVED theme (system-dark), not a preference a person
  // can store: persisting it would reload as 'dark'. Apply it in memory only.
  if (pref === 'graphite') { _notify(); return; }
  _set('permagent-theme', pref);
  _announceAppearanceChange('theme');
}

// Live OS-theme switching: when the preference is 'system', re-resolve and
// notify on every prefers-color-scheme flip (the day/night shift).
if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if (_themePref === 'system') {
      // Motion rule 7: the OS day/night flip lands on one frame too.
      switchThemeInstantly(() => {
        _activeTheme = _resolve('system');
        _notify();
      });
    }
  });
}

// Extract RGB channel triplet from a hex color string for Tailwind alpha-modifier support.
// e.g. '#0B1220' → '11 18 32'. Only call on solid hex values, not rgba().
function _hex(h: string): string {
  const s = h.replace('#', '');
  return `${parseInt(s.substring(0, 2), 16)} ${parseInt(s.substring(2, 4), 16)} ${parseInt(s.substring(4, 6), 16)}`;
}

/** `controlSmall` -> `control-small`, for CSS custom-property names. */
function _kebab(k: string): string {
  return k.replace(/[A-Z]/g, m => `-${m.toLowerCase()}`);
}

/**
 * The CSS half of the token system (Liquid Glass phase 2, step A1).
 *
 * Until this existed only COLOURS reached CSS: radius, space, type, font and
 * motion were JS numbers, so `index.css`, the component stylesheets and every
 * Tailwind `rounded-*` / `text-*` / `font-*` class carried their own copies
 * and never moved when a token did. Every scale is now also written to
 * `<html>` as a custom property, named `--pa-<scale>-<key>`:
 *
 *   --pa-radius-md: 8px        --pa-space-xl: 12px
 *   --pa-text-body: 14px       --pa-leading-body: 21px   --pa-weight-body: 400
 *   --pa-font-mono: …          --pa-dur-fast: 160ms      --pa-ease-out: …
 *
 * Generated from the token objects, not listed, so a key added to a scale is
 * bridged by adding it. `tailwind.config.js` and `index.css` read these with
 * a literal fallback for the frame before this module runs;
 * `cssBridge.test.ts` fails if a fallback ever disagrees with the token.
 *
 * The spring easings are not here: `index.css` defines `--pa-ease-smooth`
 * and friends itself, with the bezier rung for WebKit before `linear()`.
 */
export function cssScaleVars(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, px] of Object.entries(radius)) out[`--pa-radius-${_kebab(k)}`] = `${px}px`;
  for (const [k, px] of Object.entries(shape)) out[`--pa-shape-${_kebab(k)}`] = `${px}px`;
  for (const [k, px] of Object.entries(space)) out[`--pa-space-${_kebab(k)}`] = `${px}px`;
  for (const [k, t] of Object.entries(type)) {
    out[`--pa-text-${_kebab(k)}`] = `${t.fontSize}px`;
    out[`--pa-leading-${_kebab(k)}`] = t.lineHeight;
    out[`--pa-weight-${_kebab(k)}`] = String(t.fontWeight);
  }
  for (const [k, stack] of Object.entries(font)) out[`--pa-font-${_kebab(k)}`] = stack;
  for (const [k, ms] of Object.entries(duration)) out[`--pa-dur-${_kebab(k)}`] = `${ms}ms`;
  for (const [k, n] of Object.entries(z)) out[`--pa-z-${_kebab(k)}`] = String(n);
  for (const [size, c] of Object.entries(control)) {
    const k = _kebab(size);
    out[`--pa-control-${k}-height`] = `${c.height}px`;
    out[`--pa-control-${k}-pad-x`] = `${c.padX}px`;
    out[`--pa-control-${k}-radius`] = `${c.radius}px`;
    // mini carries no label, so it has no label size to bridge.
    if (c.fontSize !== null) out[`--pa-control-${k}-font`] = `${c.fontSize}px`;
  }
  out['--pa-type-scale'] = String(_textScale);
  out['--pa-focus-width'] = `${focusRing.width}px`;
  out['--pa-focus-offset'] = `${focusRing.offset}px`;
  out['--pa-enter-scale'] = String(enterScale);
  out['--pa-exit-scale'] = String(exitScale);
  out['--pa-press-scale'] = String(pressScale);
  out['--pa-shake-ms'] = `${shake.ms}ms`;
  out['--pa-shake-px'] = `${shake.px}px`;
  out['--pa-slide-distance'] = `${slideDistance}px`;
  for (const [k, v] of Object.entries(surfaceMotion)) {
    if (k.startsWith('max') || k === 'signalCooldown') continue;
    out[`--pa-sm-${_kebab(k)}`] = `${v}ms`;
  }
  out['--pa-ease-out'] = ease.out;
  out['--pa-ease-in-out'] = ease.inOut;
  out['--pa-ease-in'] = ease.in;
  out['--pa-ease-press'] = ease.press;
  return out;
}

// Sync CSS custom properties for Tailwind theme-aware colors.
// Solid colors are stored as RGB channel triplets so Tailwind /NN alpha modifiers
// compose correctly: rgb(var(--tw-dark-muted) / 0.5). Colors with intrinsic alpha
// (border, glow) are stored as full rgba values and don't support further alpha.
function _syncCssVars() {
  if (typeof document === 'undefined') return;
  const c = getThemedColors();
  const root = document.documentElement.style;
  // Channel triplets (support Tailwind /NN alpha modifiers)
  root.setProperty('--tw-dark-bg', _hex(c.bg));
  root.setProperty('--tw-dark-surface', _hex(c.surface));
  root.setProperty('--tw-dark-surface-2', _hex(c.surfaceHi));
  root.setProperty('--tw-dark-text', _hex(c.text));
  root.setProperty('--tw-dark-muted', _hex(c.textMuted));
  root.setProperty('--tw-accent', _hex(c.cyan));
  root.setProperty('--tw-accent-dim', _hex(c.cyan));
  root.setProperty('--tw-input-bg', _hex(c.inputBg));
  root.setProperty('--tw-danger', _hex(c.danger));
  root.setProperty('--tw-success', _hex(c.success));
  root.setProperty('--tw-warning', _hex(c.warning));
  // Status palette → bridged to theme tokens (ok→success, warn→warning, error→danger, info→cyan)
  root.setProperty('--tw-status-ok', _hex(c.success));
  root.setProperty('--tw-status-warn', _hex(c.warning));
  root.setProperty('--tw-status-error', _hex(c.danger));
  root.setProperty('--tw-status-info', _hex(c.cyan));
  // Full rgba values (intrinsic alpha, no Tailwind alpha modifier support)
  root.setProperty('--tw-dark-border', c.border);
  root.setProperty('--tw-accent-glow', c.cyanSoft);
  // Full colours (not triplets), for stylesheets (A8).
  root.setProperty('--pa-focus-ring', c.focusRing);
  root.setProperty('--pa-focus-halo', c.focusHalo);
  root.setProperty('--pa-selection-inactive', c.selectionInactive);
  root.setProperty('--pa-selection-inactive-fg', c.text);
  // R2-M1: secondary ink on that grey (a selected row's muted/dim text in an
  // inactive window) — textMutedOnGlass holds AA on it in every theme and
  // under Increase Contrast (semanticContrast.test).
  root.setProperty('--pa-selection-inactive-muted', c.textMutedOnGlass);
  root.setProperty('--pa-accent-text', c.accentText);
  // Scrollbar colors per theme (dark themes follow their own surface tokens)
  const scrollThumb = _activeTheme === 'silver' ? '#C8CDD5' : c.surface;
  const scrollThumbHover = _activeTheme === 'silver' ? '#A0A8B4' : c.surfaceHi;
  root.setProperty('--scrollbar-thumb', scrollThumb);
  root.setProperty('--scrollbar-thumb-hover', scrollThumbHover);
  // Sync color-scheme + body background so macOS native title bar matches theme
  const scheme = _activeTheme === 'silver' ? 'light' : 'dark';
  root.setProperty('color-scheme', scheme);
  // The non-colour scales (A1). Theme-independent today, but written on every
  // sync so a scale that later varies with a preference needs no new wiring.
  for (const [name, value] of Object.entries(cssScaleVars())) root.setProperty(name, value);
  // The accessibility state, as attributes stylesheets can key on (A9). CSS
  // cannot see Reduce Transparency at all in WebKit, and Increase Contrast
  // may arrive natively, so both are mirrored here from the one place that
  // knows. CSS-only motion primitives also follow the in-app motion setting.
  const ds = document.documentElement.dataset;
  const motion = String(getReduceMotion());
  const flat = getReduceTransparency();
  const contrast = getIncreaseContrast();
  if (ds.reduceMotion !== motion) ds.reduceMotion = motion;
  ds.reduceTransparency = String(flat);
  ds.increaseContrast = String(contrast);
  // Native glass: the canvas is a tint over the window material (the wallpaper
  // reads through) in the normal state; Reduce Transparency and Increase
  // Contrast keep the opaque field. Only read under html.native-vibrancy.
  ds.nativeGlass = String(!flat && !contrast);
  // Glass tiers for stylesheets (A5): `--pa-glass-<tier>-{bg,filter,shadow}`,
  // already collapsed to the flat surface with no filter under Reduce
  // Transparency — a CSS file cannot call getReduceTransparency().
  // The glass look's tokens (styles/glassPlanes.ts), as CSS variables. Only
  // read by rules gated on `html.native-vibrancy`, so a browser never sees
  // them. Reduce Transparency wins over Increase Contrast: both turn the field
  // off, but only RT also drops the translucent fill.
  const planeState: PlaneState = flat ? 'opaque' : contrast ? 'contrast' : 'glass';
  root.setProperty('--pa-canvas-inset', `${GLASS_INSET}px`);
  root.setProperty('--pa-canvas-radius', `${concentric(WINDOW_RADIUS, GLASS_INSET)}px`);
  root.setProperty('--pa-titlebar-h', `${shell.titlebar}px`);
  root.setProperty('--pa-canvas-bg', canvasCss(_activeTheme));
  root.setProperty('--pa-canvas-shadow', planeState === 'glass' ? CANVAS[_activeTheme].edge : 'none');
  root.setProperty('--field', fieldFor(_activeTheme, planeState));
  for (const tier of ['card', 'slab'] as const) {
    root.setProperty(`--glass-${tier}`, planeFill(tier, _activeTheme, planeState));
    root.setProperty(`--glass-${tier}-shadow`, planeShadow(tier, _activeTheme, planeState));
  }
  root.setProperty('--glass-control-rim', controlRim(_activeTheme, planeState));
  root.setProperty('--glass-modal-veil', modalVeil(_activeTheme, planeState));
  root.setProperty('--pa-lift', `-${LIFT.rise}px`);
  root.setProperty('--pa-signal-strip', signalStripCss(_activeTheme, planeState));
  root.setProperty('--pa-signal-edge', signalEdgeCss(_activeTheme, planeState));
  root.setProperty('--pa-signal-strip-h', `${SIGNAL.stripHeight}px`);
  root.setProperty('--pa-cursor-light', cursorLightCss(_activeTheme, planeState));
  root.setProperty('--pa-cursor-light-size', `${SIGNAL.lightSize}px`);
  root.setProperty('--pa-glass-card-radius', `${PLANE_RADIUS.card}px`);
  root.setProperty('--pa-glass-slab-radius', `${PLANE_RADIUS.slab}px`);
  // Ready for a canvas that sits over native window glass (not used yet).
  root.setProperty('--pa-canvas-tint', canvasTintCss(_activeTheme));
  root.setProperty('--field-over-native', planeState === 'glass' ? fieldOverNativeCss(_activeTheme) : canvasTintCss(_activeTheme));
  const glass = getThemedGlass();
  for (const tier of ['control', 'bar', 'panel'] as const) {
    root.setProperty(`--pa-glass-${tier}-bg`, flat ? glass[tier].opaque : glass[tier].background);
    root.setProperty(`--pa-glass-${tier}-filter`, flat ? 'none' : glass[tier].backdropFilter);
    root.setProperty(`--pa-glass-${tier}-shadow`, glass[tier].boxShadow);
  }
}

// Cross-window appearance sync (e.g. the chat window picks up a theme change
// made in the main window's Settings). The `storage` event alone is not
// enough: macOS WKWebView does not reliably deliver it between Tauri webviews
// (see voiceHandoff.ts, chatWindow.ts). So a user-initiated change also emits
// a Tauri event, and every window re-reads localStorage on that event and,
// as a fallback, on focus / visibility. The float window never takes focus,
// so the Tauri event is the path that reaches it.
const APPEARANCE_EVENT = 'permagent-appearance-changed';

let _tauriEvents: Promise<typeof import('@tauri-apps/api/event')> | null = null;
function _loadTauriEvents() {
  return (_tauriEvents ??= import('@tauri-apps/api/event'));
}

// Tauri's emit reaches every window INCLUDING the sender, so each event names
// its source and a window ignores its own. An event carries only the key that
// changed: a window must never push a stale value for a key it did not touch.
const _appearanceSource = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
interface AppearancePayload { source: string; theme?: UserThemePref; textScale?: number }

/**
 * Tell the other windows a preference was written. The payload carries the
 * values themselves: the event can beat localStorage propagation between
 * WebContent processes, so receivers must not depend on re-reading storage.
 * Never called from a listener (no echo loop).
 */
function _announceAppearanceChange(changed: 'theme' | 'textScale') {
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
  const payload: AppearancePayload = changed === 'theme'
    ? { source: _appearanceSource, theme: _themePref as UserThemePref }
    : { source: _appearanceSource, textScale: _textScale };
  void _loadTauriEvents()
    .then(({ emit }) => emit(APPEARANCE_EVENT, payload))
    .catch(() => undefined);
}

/**
 * Apply received/read preferences; notify only if something changed. A theme
 * change lands on one frame (motion rule 7), exactly like the OS flip.
 */
function _applyAppearance(theme?: UserThemePref, scale?: number) {
  const themeChanged = theme !== undefined && theme !== _themePref;
  const scaleChanged = scale !== undefined && scale !== _textScale;
  if (!themeChanged && !scaleChanged) return;
  const apply = () => {
    if (themeChanged) { _themePref = theme!; _activeTheme = _resolve(_themePref); }
    if (scaleChanged) _textScale = scale!;
    _notify();
  };
  if (themeChanged) switchThemeInstantly(apply); else apply();
}

/** Re-read the persisted prefs (focus / visibility fallback). */
function _reloadAppearanceFromStorage() {
  _applyAppearance(
    normalizeThemePref(_get('permagent-theme', 'dark')),
    clampTextScale(parseFloat(_get('permagent-text-scale', '1'))),
  );
  _syncMotionPreference();
}

// A webview may miss storage events while hidden. Check the effective value
// on wake too, including an OS change when no app override is stored.
function _syncMotionPreference() {
  if (typeof document !== 'undefined' && document.documentElement.dataset.reduceMotion !== String(getReduceMotion())) {
    _notify();
  }
}

/** A Tauri event payload, validated: anything malformed is ignored. */
function _receiveAppearance(payload: unknown) {
  const p = (payload && typeof payload === 'object' ? payload : {}) as Record<string, unknown>;
  if (p.source === _appearanceSource) return; // our own echo
  const theme = typeof p.theme === 'string' && THEME_PREFS.includes(p.theme as UserThemePref)
    ? p.theme as UserThemePref : undefined;
  const scale = typeof p.textScale === 'number' && Number.isFinite(p.textScale) ? clampTextScale(p.textScale) : undefined;
  _applyAppearance(theme, scale);
}

if (typeof window !== 'undefined') {
  window.addEventListener('storage', (e) => {
    if (e.key === 'permagent-theme') _applyAppearance(normalizeThemePref(e.newValue));
    if (e.key === 'permagent-text-scale') _applyAppearance(undefined, clampTextScale(parseFloat(e.newValue ?? '1')));
    if (e.key === 'permagent-reduce-motion' || e.key === null) _syncMotionPreference();
  });
  window.matchMedia?.('(prefers-reduced-motion: reduce)')?.addEventListener?.('change', _syncMotionPreference);
  window.addEventListener('focus', _reloadAppearanceFromStorage);
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState !== 'hidden') _reloadAppearanceFromStorage();
    });
  }
  if ('__TAURI_INTERNALS__' in window) {
    void _loadTauriEvents()
      .then(({ listen }) => listen(APPEARANCE_EVENT, (event) => _receiveAppearance((event as { payload?: unknown }).payload)))
      .catch(() => undefined);
  }
}

// Möbius glow (0-100)
export function getMobiusGlow(): number { return parseInt(_get('permagent-mobius-glow', '70'), 10); }
export function setMobiusGlow(v: number) { _set('permagent-mobius-glow', String(v)); }

// Möbius idle animation: 'still' | 'breathing' | 'drifting'
export type IdleAnim = 'still' | 'breathing' | 'drifting';
export function getIdleAnim(): IdleAnim { return _get('permagent-idle-anim', 'still') as IdleAnim; }
export function setIdleAnim(v: IdleAnim) { _set('permagent-idle-anim', v); }

// UI density: 'comfortable' | 'default' | 'compact'
export type UIDensity = 'comfortable' | 'default' | 'compact';
export function getDensity(): UIDensity { return _get('permagent-density', 'default') as UIDensity; }
export function setDensity(v: UIDensity) { _set('permagent-density', v); }

// Text size (C7). Persisted like every other appearance preference, applied
// by the getters above, and followed across windows (the storage listener
// below). 100% is the measured macOS size; up to 200%.
export function clampTextScale(v: number): number {
  if (!Number.isFinite(v)) return 1;
  return Math.min(MAX_TEXT_SCALE, Math.max(1, Math.round(v * 100) / 100));
}
export function getTextScale(): number { return _textScale; }
export function setTextScale(v: number) {
  _textScale = clampTextScale(v);
  _set('permagent-text-scale', String(_textScale));
  _announceAppearanceChange('textScale');
}
/** One step along TEXT_SCALES (⌘+ / ⌘−), from wherever the scale is now. */
export function stepTextScale(direction: 1 | -1): number {
  const steps = TEXT_SCALES as readonly number[];
  const next = direction > 0
    ? steps.find(s => s > _textScale + 1e-9) ?? MAX_TEXT_SCALE
    : [...steps].reverse().find(s => s < _textScale - 1e-9) ?? 1;
  setTextScale(next);
  return _textScale;
}
_textScale = clampTextScale(parseFloat(_get('permagent-text-scale', '1')));

// Reduce motion
// Three states, not two. An explicit choice in settings always wins — that is
// the whole point of having the setting. But when nobody has chosen, the
// honest default is the one the person already gave their operating system:
// someone who turned on Reduce Motion in macOS has answered this question
// once and should not have to answer it again per app. The World reads this in
// eighteen places, so this is also what makes the 3D scene calm for them.
export function getReduceMotion(): boolean {
  const stored = _get('permagent-reduce-motion', '');
  if (stored === 'true') return true;
  if (stored === 'false') return false;
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}
export function setReduceMotion(v: boolean) { _set('permagent-reduce-motion', String(v)); }

// Reduce transparency
//
// The same three states as Reduce Motion — explicit choice wins, otherwise
// follow the OS — but the OS half cannot be read the same way. WebKit does not
// implement `prefers-reduced-transparency` (it was objected to on
// fingerprinting grounds), so inside our webview the setting is invisible to
// CSS and to matchMedia alike. There is no media query to fall through to.
//
// So the OS answer is pushed IN: `styles/reduceTransparency.ts` reads
// `NSWorkspace.accessibilityDisplayShouldReduceTransparency` over Tauri IPC and
// calls `setNativeReduceTransparency` here, once at startup and again on every
// accessibility-options change. Until that lands (a browser, a test, the split
// second before the first IPC returns) the answer is `false` — glass on. That
// is the right default to be wrong in: a user who has the setting ON gets one
// frame of glass, not a permanently flat app for everyone else.
let _nativeReduceTransparency = false;

/** Called by the native bridge. Notifies theme listeners so glass re-renders. */
export function setNativeReduceTransparency(v: boolean) {
  if (_nativeReduceTransparency === v) return;
  _nativeReduceTransparency = v;
  _notify();
}

export function getReduceTransparency(): boolean {
  const stored = _get('permagent-reduce-transparency', '');
  if (stored === 'true') return true;
  if (stored === 'false') return false;
  return _nativeReduceTransparency;
}
export function setReduceTransparency(v: boolean) { _set('permagent-reduce-transparency', String(v)); }

// Increase contrast (step A9)
//
// Either the browser media query or the native NSWorkspace preference enables
// the higher-contrast text, borders and focus rings.
let _nativeIncreaseContrast = false;

/** Called by the native bridge. Notifies theme listeners so colours re-derive. */
export function setNativeIncreaseContrast(v: boolean) {
  if (_nativeIncreaseContrast === v) return;
  _nativeIncreaseContrast = v;
  _notify();
}

let _contrastQuery: MediaQueryList | null | undefined;
function _prefersMoreContrast(): boolean {
  // One MediaQueryList, created on first use — this runs on every useTheme().
  if (_contrastQuery === undefined) {
    _contrastQuery = typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(prefers-contrast: more)')
      : null;
  }
  return Boolean(_contrastQuery?.matches);
}

export function getIncreaseContrast(): boolean {
  return _nativeIncreaseContrast || _prefersMoreContrast();
}

if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
  window.matchMedia('(prefers-contrast: more)').addEventListener?.('change', () => _notify());
}

export function onThemeChange(fn: () => void) { _listeners.add(fn); return () => { _listeners.delete(fn); }; }

// Initial CSS-variable sync, and re-sync on every theme/preference change.
// At the END of the module: the sync reads preference state declared above
// (Reduce Transparency, and later Increase Contrast), which is in its
// temporal dead zone until the module has finished evaluating its lets.
_syncCssVars();
_listeners.add(_syncCssVars);
