/**
 * The bypass channels the other style gates cannot see, frozen at their count.
 *
 * `radiusScale`, `textScale`, `spaceScale` and `backdropFilter` scan inline
 * `.ts`/`.tsx` property syntax only. Four channels walk straight past them
 * (UI audit 2026-11-17, §2.6):
 *
 *   1. Tailwind arbitrary text sizes — `text-[10px]` is a font size no ramp
 *      gate ever sees.
 *   2. Tailwind arbitrary radii, backdrop blurs and z-index classes.
 *   3. Every `.css` file — `border-radius: 7px`, `font: 11px …`, a raw
 *      `backdrop-filter`, a `z-index: 35`.
 *   4. Inline `zIndex:` literals, which have no scale at all yet.
 *
 * Named Tailwind classes (`rounded-lg`, `text-xs`, `font-mono`, `duration-*`)
 * are NOT counted here: the CSS-variable bridge (tailwind.config.js, fed by
 * `_syncCssVars` in tokens.ts) routes them through the tokens, so they move
 * when the tokens move. Only the arbitrary forms and the literal CSS bypass.
 *
 * Each budget IS the current count, not a ceiling with headroom. A commit that
 * removes a site lowers its number in the same diff; a commit that adds one
 * fails here and has to say why. A file or directory that reaches zero loses
 * its entry. The list only gets shorter.
 */

import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = fileURLToPath(new URL('..', import.meta.url));

function files(dir: string, ext: RegExp, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules') continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) { files(full, ext, out); continue; }
    if (!ext.test(entry)) continue;
    if (/\.(test|spec)\.tsx?$/.test(entry)) continue;
    out.push(full);
  }
  return out;
}

const rel = (f: string) => relative(SRC, f).split(sep).join('/');
/** Top two path segments: `components/chat`, `styles/tokens.ts`, `App.tsx`. */
const bucket = (f: string) => rel(f).split('/').slice(0, 2).join('/');
const stripCss = (t: string) => t.replace(/\/\*[\s\S]*?\*\//g, '');

function count(paths: string[], re: RegExp, key: (f: string) => string, prep = (t: string) => t) {
  const out: Record<string, number> = {};
  for (const f of paths) {
    const n = (prep(readFileSync(f, 'utf8')).match(re) ?? []).length;
    if (n > 0) out[key(f)] = (out[key(f)] ?? 0) + n;
  }
  return out;
}

const TSX = files(SRC, /\.tsx?$/);
const CSS = files(SRC, /\.css$/);

/** Tailwind `text-[10px]` — arbitrary sizes, by directory. */
const TW_TEXT_PX = /\btext-\[\d+(?:\.\d+)?px\]/g;
/** Tailwind `rounded-[7px]` / `rounded-t-[…]` — arbitrary radii. */
const TW_ROUNDED_ARB = /\brounded(?:-[a-z]{1,2})?-\[[^\]]+\]/g;
/** Tailwind `backdrop-blur`, `backdrop-blur-sm`, … — glass outside Glass.tsx. */
const TW_BACKDROP = /\bbackdrop-blur(?:-[a-z0-9]+)?\b/g;
/** Tailwind `z-10`, `z-[60]`. */
const TW_Z = /(?<![\w-])z-(?:\d+|\[[^\]]+\])/g;
/** `${anyColour}22` / `anyColour + '14'` — two hex digits appended to a
 *  colour, valid only while it is #RRGGBB. `alpha()` replaces it. R1-L1
 *  widened this from a list of names to ANY identifier. */
const HEX_ALPHA = /\$\{[A-Za-z_][\w.]*\}[0-9a-fA-F]{2}\b|\b[A-Za-z_][\w.]* \+ '[0-9a-fA-F]{2}'/g;
/** Inline `outline: 'none'` / `outline: 0` — inline style beats every
 *  stylesheet `:focus-visible` rule, so each one is an element with no
 *  keyboard focus ring unless it draws its own (A8). */
const INLINE_OUTLINE_NONE = /\boutline:\s*(?:'none'|"none"|0\b)/g;
/** Tailwind `focus:outline-none` — (0,2,0) specificity, which beats the
 *  `input:focus-visible` ring (0,1,1). Plain `outline-none` does not. */
const TW_FOCUS_OUTLINE_NONE = /\bfocus:outline-none\b/g;
/** A literal Button padding string (`'--pa-btn-pad': '6px 14px'`) — a box
 *  size chosen by hand instead of Button's `size` (B1). `'0'` (icon buttons,
 *  IconButton territory) is not counted. */
const BTN_PAD_LITERAL = /'--pa-btn-pad':\s*'(?!0')[^'$]+'/g;
/** JS-driven hover: `onMouseEnter` handlers and `currentTarget.style` writes,
 *  which have no keyboard parity and no Reduce Motion path (audit §1.9). */
const JS_HOVER = /\bonMouseEnter\b|currentTarget\.style\./g;
/** Raw form controls not going through common/Field (B4). */
const RAW_INPUT = /<(?:input|textarea|select)\b/g;
/** Inline `zIndex: 120` / `zIndex: '99999'` — a literal, not a `z.*` token. */
const INLINE_Z = /zIndex:\s*['"]?\d+/g;

/** CSS literal radii (a `var(` with a px fallback is still a token read). */
const CSS_RADIUS_PX = /border-radius:\s*(?![^;]*var\()[^;]*\d+(?:px|%)/g;
/** CSS literal font sizes, in `font-size:` or the `font:` shorthand. */
const CSS_FONT_PX = /font(?:-size)?:\s*(?![^;]*var\(--pa-text)[^;]*?\b\d+(?:\.\d+)?px/g;
const CSS_BACKDROP = /(?:-webkit-)?backdrop-filter\s*:/g;
const CSS_Z = /z-index:\s*\d+/g;

const BUDGET = {
  // Zero: C2.2 moved the last 50 (all text-[10px]) onto text-pa-caption1 /
  // text-pa-micro, the bridged role classes.
  twTextPx: {} as Record<string, number>,
  twRoundedArb: {} as Record<string, number>,
  // Zero: C3 retired Lightbox's, the last (its scrim is a token colour now).
  twBackdrop: {} as Record<string, number>,
  twZ: {
    'App.tsx': 3,
    'components/browser': 1,
    'components/chat': 2,
    'components/terminal': 2,
    'components/tool-results': 1,
    'components/world': 10,
  } as Record<string, number>,
  // Zero, and staying there: A2 moved 186 to alpha(); D5 the last 22, on the
  // World's identity-trim constants (FINANCIER_TRIM, AGENT_TRIM, COLORS, ENV).
  hexAlpha: {} as Record<string, number>,
  inlineOutlineNone: {
    'components/browser': 1,
    'components/chat': 1,
    'components/dashboard': 3,
    'components/settings': 1,
    'components/wizard': 2,
  } as Record<string, number>,
  twFocusOutlineNone: {} as Record<string, number>,
  btnPadLiteral: {
    'components/automate': 6,
    'components/brain': 1,
    'components/browser': 3,
    'components/build': 1,
    'components/chat': 1,
    'components/common': 5,
    'components/dashboard': 1,
    'components/finance': 1,
    'components/grow': 1,
    'components/notifications': 1,
    'components/projects': 2,
    'components/settings': 4,
    'components/terminal': 1,
    'components/world': 5,
  } as Record<string, number>,
  jsHover: {
    'components/brain': 1,
    'components/browser': 2,
    'components/chat': 1,
    'components/common': 3,
    'components/notifications': 1,
    'components/projects': 1,
    'components/sessions': 1,
    'components/sidebar': 1,
    'components/wizard': 1,
    'components/world': 1,
  } as Record<string, number>,
  rawInput: {
    'components/automate': 4,
    'components/brain': 2,
    'components/browser': 3,
    'components/chat': 1,
    'components/dashboard': 2,
    'components/finance': 2,
    'components/goals': 2,
    'components/projects': 2,
    'components/settings': 5,
    'components/wizard': 4,
    // +1: the Reader desk's file picker (ReaderDeskPanel) — Field has no file-input primitive.
    'components/world': 15,
  } as Record<string, number>,
  legacyButton: {
    'ChatApp.tsx': 3,
    'components/automate': 8,
    'components/brain': 6,
    'components/browser': 18,
    'components/build': 6,
    'components/chat': 14,
    'components/common': 5,
    'components/dashboard': 27,
    'components/finance': 5,
    'components/grow': 11,
    'components/history': 1,
    'components/notifications': 3,
    'components/people': 3,
    'components/projects': 37,
    'components/sessions': 2,
    'components/settings': 16,
    'components/sidebar': 3,
    'components/terminal': 7,
    'components/tool-results': 1,
    'components/version': 1,
    'components/voice': 3,
    'components/wizard': 2,
    'components/workspaces': 2,
    'components/world': 97,
  } as Record<string, number>,
  inlineZ: {
    'ChatApp.tsx': 1,
    'components/automate': 1,
    'components/brain': 9,
    'components/build': 1,
    'components/chat': 2,
    'components/common': 5,
    'components/dashboard': 7,
    'components/people': 3,
    'components/settings': 1,
    'components/sidebar': 1,
    'components/voice': 4,
    'components/wizard': 2,
    'components/world': 5,
  } as Record<string, number>,
  cssRadiusPx: {
    'index.css': 1,
  } as Record<string, number>,
  cssFontPx: {
    'components/world/forum/forum.css': 3,
    'index.css': 3,
  } as Record<string, number>,
  cssBackdrop: {
    'components/world/forum/forum.css': 6,
  } as Record<string, number>,
  cssZ: {
    'components/people/peopleLayout.css': 1,
    'components/world/forum/forum.css': 1,
  } as Record<string, number>,
};

/** `<Button …>` opening tags marked `size="legacy"` — the pre-C3 unsized box.
 *
 * PREMISE CHANGED 2026-11-17 (C3): this channel used to count Buttons with NO
 * `size` prop, because an unsized Button WAS the legacy 28px / 11px box and
 * new code was told to pass size="medium". C3 made regular (24px, 13px — the
 * old "medium") the default when no size is given (validation report T8), so
 * "unsized" stopped meaning "legacy". To change no pixel, the same commit
 * marked every one of the 287 unsized Buttons `size="legacy"`; this counts
 * that marker instead, with the same per-directory numbers. A new unsized
 * Button is now simply regular and is not counted. Comments are skipped. */
function legacyButtons(paths: string[]): Record<string, number> {
  const out: Record<string, number> = {};
  for (const f of paths) {
    if (f.endsWith('common/Button.tsx')) continue;
    const s = readFileSync(f, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    // M1 (review): the WHOLE opening tag is parsed, braces respected (as the
    // old unsizedButton gate did), so size="legacy" counts wherever it sits
    // among the props — not only as the first one.
    const n = legacyInSource(s);
    if (n > 0) out[bucket(f)] = (out[bucket(f)] ?? 0) + n;
  }
  return out;
}

/** size="legacy" Buttons in one source, the whole opening tag parsed. */
function legacyInSource(s: string): number {
    let n = 0;
    for (const m of s.matchAll(/<Button\b/g)) {
      let j = m.index! + 7, depth = 0;
      for (; j < s.length; j++) {
        const ch = s[j];
        if (ch === '{') depth++;
        else if (ch === '}') depth--;
        else if (ch === '>' && depth === 0 && s[j - 1] !== '=') break;
      }
      if (/\bsize=(?:"legacy"|\{\s*['"]legacy['"]\s*\})/.test(s.slice(m.index!, j))) n++;
    }
    return n;
}

const LIVE = {
  twTextPx: count(TSX, TW_TEXT_PX, bucket),
  twRoundedArb: count(TSX, TW_ROUNDED_ARB, rel),
  twBackdrop: count(TSX, TW_BACKDROP, rel),
  twZ: count(TSX, TW_Z, bucket),
  inlineZ: count(TSX, INLINE_Z, bucket),
  hexAlpha: count(TSX, HEX_ALPHA, bucket),
  inlineOutlineNone: count(TSX, INLINE_OUTLINE_NONE, bucket),
  twFocusOutlineNone: count(TSX, TW_FOCUS_OUTLINE_NONE, bucket),
  btnPadLiteral: count(TSX, BTN_PAD_LITERAL, bucket),
  jsHover: count(TSX, JS_HOVER, bucket),
  rawInput: count(TSX.filter(f => !f.endsWith('common/Field.tsx')), RAW_INPUT, bucket),
  legacyButton: legacyButtons(TSX),
  cssRadiusPx: count(CSS, CSS_RADIUS_PX, rel, stripCss),
  cssFontPx: count(CSS, CSS_FONT_PX, rel, stripCss),
  cssBackdrop: count(CSS, CSS_BACKDROP, rel, stripCss),
  cssZ: count(CSS, CSS_Z, rel, stripCss),
};

describe('the legacy-Button count reads the whole tag (M1)', () => {
  it('counts size="legacy" in any position, across lines and arrow props', () => {
    expect(legacyInSource('<Button size="legacy" colors={c}>a</Button>')).toBe(1);
    expect(legacyInSource('<Button\n  colors={c}\n  onClick={() => go()}\n  size="legacy"\n>a</Button>')).toBe(1);
    expect(legacyInSource("<Button colors={c} size={'legacy'} />")).toBe(1);
    expect(legacyInSource('<Button colors={c} size="small">a</Button>')).toBe(0);
  });
});

describe('style bypass channels (frozen at their count)', () => {
  for (const channel of Object.keys(BUDGET) as (keyof typeof BUDGET)[]) {
    it(`${channel}: matches its budget exactly`, () => {
      expect(
        LIVE[channel],
        `${channel}: the budget is the live count. Lower it in the commit that `
          + 'removes a site; a new site needs a token (tokens.ts) or a reason.',
      ).toEqual(BUDGET[channel]);
    });
  }
});
