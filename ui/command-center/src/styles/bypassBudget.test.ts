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
/** `${colors.cyan}22` / `colors.danger + '14'` — two hex digits appended to a
 *  token, valid only while the token is #RRGGBB. `alpha()` replaces it. */
const HEX_ALPHA = /\$\{(?:colors|c|accent|tone|toneColor|color|FINANCIER_TRIM|AGENT_TRIM\.[a-zA-Z]+|COLORS\.[a-zA-Z]+|ENV\.[a-zA-Z]+|p\.trimColor|trimColor)(?:\.[a-zA-Z]+)?\}[0-9a-fA-F]{2}\b|\b(?:colors|c)\.[a-zA-Z]+ \+ '[0-9a-fA-F]{2}'/g;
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
  twTextPx: {
    'components/browser': 5,
    'components/chat': 5,
    'components/settings': 10,
    'components/skills': 22,
    'components/tool-results': 12,
    'components/trace': 2,
  } as Record<string, number>,
  twRoundedArb: {} as Record<string, number>,
  twBackdrop: {
    'components/chat/Lightbox.tsx': 1,
  } as Record<string, number>,
  twZ: {
    'App.tsx': 3,
    'components/browser': 1,
    'components/chat': 6,
    'components/settings': 2,
    'components/terminal': 2,
    'components/tool-results': 1,
    'components/world': 10,
  } as Record<string, number>,
  // Zero, and staying there: A2 moved 186 to alpha(); D5 the last 22, on the
  // World's identity-trim constants (FINANCIER_TRIM, AGENT_TRIM, COLORS, ENV).
  hexAlpha: {} as Record<string, number>,
  inlineOutlineNone: {
    'components/automate': 13,
    'components/brain': 11,
    'components/browser': 6,
    'components/build': 3,
    'components/chat': 4,
    'components/dashboard': 14,
    'components/finance': 8,
    'components/grow': 3,
    'components/history': 1,
    'components/people': 7,
    'components/projects': 18,
    'components/sessions': 1,
    'components/settings': 8,
    'components/trace': 2,
    'components/voice': 2,
    'components/wizard': 5,
    'components/workspaces': 1,
    'components/world': 1,
  } as Record<string, number>,
  twFocusOutlineNone: {
    'components/settings': 9,
    'components/skills': 3,
  } as Record<string, number>,
  btnPadLiteral: {
    'components/automate': 25,
    'components/awareness': 1,
    'components/brain': 7,
    'components/browser': 3,
    'components/build': 9,
    'components/chat': 4,
    'components/common': 5,
    'components/dashboard': 16,
    'components/finance': 1,
    'components/goals': 4,
    'components/grow': 2,
    'components/history': 1,
    'components/inspection': 5,
    'components/notifications': 1,
    'components/people': 7,
    'components/projects': 29,
    'components/sessions': 4,
    'components/settings': 40,
    'components/skills': 4,
    'components/terminal': 1,
    'components/tool-results': 1,
    'components/trace': 1,
    'components/voice': 3,
    'components/world': 7,
  } as Record<string, number>,
  jsHover: {
    'components/automate': 18,
    'components/awareness': 2,
    'components/brain': 3,
    'components/browser': 2,
    'components/build': 1,
    'components/chat': 9,
    'components/common': 3,
    'components/dashboard': 25,
    'components/grow': 1,
    'components/inbox': 12,
    'components/notifications': 1,
    'components/projects': 6,
    'components/sessions': 1,
    'components/settings': 20,
    'components/sidebar': 1,
    'components/skills': 7,
    'components/wizard': 4,
    'components/workspaces': 1,
    'components/world': 1,
  } as Record<string, number>,
  rawInput: {
    'components/automate': 13,
    'components/brain': 2,
    'components/browser': 3,
    'components/chat': 2,
    'components/dashboard': 5,
    'components/finance': 22,
    'components/goals': 2,
    'components/grow': 34,
    'components/history': 1,
    'components/inbox': 1,
    'components/people': 5,
    'components/projects': 42,
    'components/sessions': 2,
    'components/settings': 31,
    'components/skills': 3,
    'components/trace': 3,
    'components/voice': 6,
    'components/wizard': 6,
    'components/world': 14,
  } as Record<string, number>,
  unsizedButton: {
    'App.tsx': 2,
    'ChatApp.tsx': 3,
    'components/automate': 54,
    'components/brain': 15,
    'components/browser': 18,
    'components/build': 13,
    'components/chat': 27,
    'components/common': 5,
    'components/dashboard': 64,
    'components/finance': 42,
    'components/goals': 10,
    'components/grow': 63,
    'components/history': 2,
    'components/inbox': 2,
    'components/inspection': 4,
    'components/notifications': 4,
    'components/people': 15,
    'components/projects': 109,
    'components/sessions': 6,
    'components/settings': 81,
    'components/sidebar': 3,
    'components/skills': 9,
    'components/splash': 1,
    'components/terminal': 7,
    'components/tool-results': 2,
    'components/trace': 1,
    'components/version': 1,
    'components/voice': 39,
    'components/wizard': 6,
    'components/workspaces': 2,
    'components/world': 101,
  } as Record<string, number>,
  inlineZ: {
    'ChatApp.tsx': 1,
    'components/automate': 1,
    'components/awareness': 1,
    'components/brain': 9,
    'components/build': 1,
    'components/chat': 3,
    'components/common': 5,
    'components/dashboard': 7,
    'components/people': 3,
    'components/projects': 2,
    'components/settings': 1,
    'components/sidebar': 1,
    'components/voice': 4,
    'components/wizard': 2,
    'components/world': 5,
  } as Record<string, number>,
  cssRadiusPx: {
    'components/world/forum/forum.css': 9,
    'index.css': 1,
  } as Record<string, number>,
  cssFontPx: {
    'components/world/forum/forum.css': 37,
    'index.css': 3,
  } as Record<string, number>,
  cssBackdrop: {
    'components/world/forum/forum.css': 10,
  } as Record<string, number>,
  cssZ: {
    'components/people/peopleLayout.css': 1,
    'components/world/forum/forum.css': 8,
  } as Record<string, number>,
};

/** `<Button …>` opening tags with no \`size\` prop (R1-D3): new code passes
 *  size="medium" (the default voice: 24px, 13px label); the legacy unsized
 *  box only shrinks as surfaces are passed. Multi-line tags are parsed. */
function unsizedButtons(paths: string[]): Record<string, number> {
  const out: Record<string, number> = {};
  for (const f of paths) {
    if (f.endsWith('common/Button.tsx') || f.endsWith('common/IconButton.tsx')) continue;
    const s = readFileSync(f, 'utf8');
    let n = 0;
    for (const m of s.matchAll(/<Button\b/g)) {
      let j = m.index! + 7, depth = 0;
      for (; j < s.length; j++) {
        const ch = s[j];
        if (ch === '{') depth++;
        else if (ch === '}') depth--;
        else if (ch === '>' && depth === 0) break;
      }
      if (!/\bsize=/.test(s.slice(m.index!, j))) n++;
    }
    if (n > 0) out[bucket(f)] = (out[bucket(f)] ?? 0) + n;
  }
  return out;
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
  unsizedButton: unsizedButtons(TSX),
  cssRadiusPx: count(CSS, CSS_RADIUS_PX, rel, stripCss),
  cssFontPx: count(CSS, CSS_FONT_PX, rel, stripCss),
  cssBackdrop: count(CSS, CSS_BACKDROP, rel, stripCss),
  cssZ: count(CSS, CSS_Z, rel, stripCss),
};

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
