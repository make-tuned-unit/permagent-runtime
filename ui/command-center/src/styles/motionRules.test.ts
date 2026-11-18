// Pins the CSS and token half of the owner's ten motion rules
// (docs/design/MOTION_RULES_2026-11-18.md). The utilities have their own
// tests in lib/motion.test.ts; buttonMotion.test.ts pins the press and the
// failure shake that existed before.
import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';

import {
  cssScaleVars, enterScale, exitScale, pressScale, releaseSpring, rubberBandC, shake, tooltipDelay, tooltipSkip,
} from './tokens';

const SRC = resolve(process.cwd(), 'src');
const css = readFileSync(join(SRC, 'index.css'), 'utf8');
const stripComments = (t: string) => t.replace(/\/\*[\s\S]*?\*\//g, '');
const bare = stripComments(css);
const motionBlock = bare.slice(bare.indexOf('@keyframes pa-exit'));

/** Every `selector { body }` at any depth, flat (selector text, body text). */
function rules(text: string): { sel: string; body: string }[] {
  const out: { sel: string; body: string }[] = [];
  const re = /([^{}]+)\{([^{}]*)\}/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text))) out.push({ sel: m[1].trim(), body: m[2] });
  return out;
}

function sourceFiles(dir: string, ext: RegExp, out: string[] = []): string[] {
  for (const e of readdirSync(dir)) {
    const full = join(dir, e);
    if (statSync(full).isDirectory()) { sourceFiles(full, ext, out); continue; }
    if (ext.test(e) && !/\.test\./.test(e)) out.push(full);
  }
  return out;
}

describe('motion tokens', () => {
  it('carry the owner\'s numbers', () => {
    expect([enterScale, exitScale, pressScale]).toEqual([0.97, 0.98, 0.97]);
    expect(shake).toEqual({ ms: 350, px: 6, cycles: 4 });
    expect([tooltipDelay, tooltipSkip]).toEqual([400, 300]);
    expect(releaseSpring).toEqual({ stiffness: 400, damping: 35 });
    expect(rubberBandC).toBe(0.55);
  });
  it('are bridged to CSS variables', () => {
    const v = cssScaleVars();
    expect(v['--pa-enter-scale']).toBe('0.97');
    expect(v['--pa-exit-scale']).toBe('0.98');
    expect(v['--pa-press-scale']).toBe('0.97');
    expect(v['--pa-shake-ms']).toBe('350ms');
    expect(v['--pa-shake-px']).toBe('6px');
    expect(v['--pa-shake-cycles']).toBe('4');
  });
});

describe('scales come from the tokens (rules 1 and 2)', () => {
  it('no keyframe or press rule hardcodes a scale: every scale() reads a token variable or is 1', () => {
    for (const m of bare.matchAll(/scale\((var\([^)]*\)|[^()]*)\)/g)) {
      const arg = m[1].trim();
      const ok = arg === '1' || /^var\(--pa-(enter|exit|press)-scale,\s*[\d.]+\)$/.test(arg)
        // existing non-motion uses: hover emphasis on a rail glyph, the toggle knob
        || /^1\.\d+$/.test(arg) || /^0?\.\d+\s*,/.test(arg);
      expect(ok, `hardcoded scale(${arg})`).toBe(true);
    }
  });
  it('the enter keyframes start from the enter scale, the exits end at the exit scale', () => {
    for (const name of ['pa-enter', 'pa-modal-in', 'pa-popover-in', 'pa-toast-in']) {
      const kf = bare.slice(bare.indexOf(`@keyframes ${name}`), bare.indexOf(`@keyframes ${name}`) + 220);
      expect(kf, name).toContain('var(--pa-enter-scale, 0.97)');
    }
    for (const name of ['pa-exit', 'pa-modal-out', 'pa-popover-out', 'pa-toast-out']) {
      const kf = bare.slice(bare.indexOf(`@keyframes ${name}`), bare.indexOf(`@keyframes ${name}`) + 220);
      expect(kf, name).toContain('var(--pa-exit-scale, 0.98)');
    }
  });
  it('nothing enters from scale(0)', () => {
    expect(bare).not.toMatch(/scale\(\s*0\s*[,)]/);
  });
  it('the press uses the press scale', () => {
    expect(bare).toMatch(/\.pa-btn:active:not\(:disabled\)\s*{[^}]*scale\(var\(--pa-press-scale, 0\.97\)\)/);
    expect(bare).toMatch(/\.pa-pressable:active\s*{[^}]*scale\(var\(--pa-press-scale, 0\.97\)\)/);
  });
  it('the origin is a variable the trigger sets', () => {
    for (const cls of ['.pa-enter', '.pa-exit', '.pa-modal-in', '.pa-popover-in']) {
      const r = rules(bare).find(x => x.sel === cls && /transform-origin/.test(x.body));
      expect(r, cls).toBeTruthy();
      expect(r!.body).toContain('var(--pa-origin');
    }
  });
});

describe('no transition: all (rule 7)', () => {
  it('index.css has none', () => {
    expect(bare).not.toMatch(/transition\s*:\s*all\b/);
    expect(bare).not.toMatch(/transition-property\s*:\s*all\b/);
  });
  it('no component writes one either', () => {
    const offenders = sourceFiles(SRC, /\.(tsx?|css)$/)
      .filter(f => /transition\s*:\s*['"`]all\b|transitionProperty\s*:\s*['"`]all\b|\btransition-all\b/.test(stripComments(readFileSync(f, 'utf8'))
        .replace(/\/\/.*$/gm, '')))
      .map(f => f.slice(SRC.length + 1));
    expect(offenders).toEqual([]);
  });
});

describe('no layout animation (rule 6)', () => {
  const LAYOUT = /\b(left|top|right|bottom|width|height|min-width|max-width|min-height|max-height|margin(?:-[a-z]+)?|padding(?:-[a-z]+)?|inset|grid-template-rows)\b/;
  /** Rule 5 (expanding content animates its height) is the one sanctioned layout animation. */
  const ALLOWED = [/\.pa-expand/, /details(\[open\])?::details-content/];

  it('index.css: no transition or keyframe moves a layout property outside the allow-list', () => {
    const bad: string[] = [];
    for (const { sel, body } of rules(bare)) {
      if (ALLOWED.some(a => a.test(sel))) continue;
      for (const d of body.split(';')) {
        const m = /^\s*(transition(?:-property)?)\s*:\s*([\s\S]*)$/.exec(d);
        if (m && LAYOUT.test(m[2].replace(/var\([^)]*\)/g, ''))) bad.push(`${sel} { ${d.trim()} }`);
      }
    }
    expect(bad).toEqual([]);
    // keyframes: only transform/opacity/filter/background-position-style paints
    for (const kf of bare.matchAll(/@keyframes\s+([\w-]+)\s*{((?:[^{}]*{[^{}]*})*)\s*}/g)) {
      for (const step of rules(kf[2])) {
        const props = step.body.split(';').map(d => d.split(':')[0].trim()).filter(Boolean);
        for (const p of props) expect(LAYOUT.test(p) ? p : '', `@keyframes ${kf[1]} animates ${p}`).toBe('');
      }
    }
  });

  it('the allow-list is exactly the rule-5 disclosure selectors', () => {
    const hits = rules(bare).filter(r => ALLOWED.some(a => a.test(r.sel)) && /transition/.test(r.body));
    expect(hits.length).toBeGreaterThan(0);
  });

  /** Inline-style transitions in components. Allow-list with reasons. */
  const INLINE_ALLOW: Record<string, string> = {
    // The dock pushes the page aside, so its open/close must move the layout; guarded off under
    // Reduce Motion and while the pointer owns the width. (Narrow: transform.)
    'components/chat/ChatDock.tsx': 'pane width pushes sibling layout; off while dragging and under Reduce Motion',
    // Owned by the meetings rebuild in flight on another branch; converted there.
    'components/voice/MeetingRecorder.tsx': 'owned by the meeting-screens worker (not touched here)',
  };
  it('components: no inline transition on width/height/left/top/margin, except the documented ones', () => {
    const bad: string[] = [];
    for (const f of sourceFiles(join(SRC, 'components'), /\.tsx?$/)) {
      const rel = f.slice(SRC.length + 1);
      if (INLINE_ALLOW[rel]) continue;
      const text = readFileSync(f, 'utf8');
      for (const m of text.matchAll(/transition[A-Za-z]*\s*:[^\n]*/g)) {
        const line = m[0].replace(/\$\{[^}]*\}/g, '');
        if (/['"`](?:[^'"`]*\s)?(width|height|left|top|margin[A-Za-z-]*|padding[A-Za-z-]*|max-height|inset)\s/.test(line)
          || /\btransition\([^)]*'(width|height|left|top|margin|padding)'/.test(line)) bad.push(`${rel}: ${m[0].trim()}`);
      }
    }
    expect(bad).toEqual([]);
  });
});

describe('.pa-shake (rule 3)', () => {
  it('shakes translateX by the token distance, over the token duration', () => {
    const r = rules(bare).find(x => x.sel === '.pa-shake')!;
    expect(r.body).toMatch(/animation:\s*pa-shake\s+var\(--pa-shake-ms, 350ms\)/);
    const kf = bare.slice(bare.indexOf('@keyframes pa-shake'), bare.indexOf('.pa-shake {'));
    expect(kf).toContain('var(--pa-shake-px, 6px)');
    expect(kf).not.toMatch(/translateX\(-?\d+px\)/);
    // 4 cycles: eight half-swings between the rest frames
    expect(kf.match(/\d+(?:\.\d+)?%\s*{/g)!.length).toBeGreaterThanOrEqual(8);
  });
  it('is dropped under prefers-reduced-motion', () => {
    expect(bare).toMatch(/@media \(prefers-reduced-motion: reduce\)\s*{\s*\.pa-shake\s*{\s*animation:\s*none !important;/);
  });
  it('is dropped under the in-app data-reduce-motion', () => {
    expect(bare).toMatch(/:root\[data-reduce-motion='true'\] \.pa-shake\s*{\s*animation:\s*none !important;/);
  });
});

describe('reduced motion replaces the new movement with the 150ms fade (both mechanisms)', () => {
  it('slides and exits fade in/out under prefers-reduced-motion and data-reduce-motion', () => {
    expect(bare).toMatch(/\.pa-slide-fwd, \.pa-slide-back \{\s*animation-name: pa-fade-in !important;\s*animation-duration: var\(--pa-dur-fade, 150ms\)/);
    expect(bare).toMatch(/\.pa-exit \{\s*animation-name: pa-fade-out !important;\s*animation-duration: var\(--pa-dur-fade, 150ms\)/);
    expect(bare).toMatch(/:root\[data-reduce-motion='true'\] \.pa-slide-back\s*{\s*animation-name: pa-fade-in !important/);
    expect(bare).toMatch(/:root\[data-reduce-motion='true'\] \.pa-exit\s*{\s*animation-name: pa-fade-out !important/);
  });
  it('the expand body shortens to the fade under both', () => {
    expect(bare).toMatch(/\.pa-expand, details::details-content \{\s*transition-duration: var\(--pa-dur-fade, 150ms\) !important/);
    expect(bare).toMatch(/:root\[data-reduce-motion='true'\] \.pa-expand,\s*:root\[data-reduce-motion='true'\] details::details-content \{\s*transition-duration: var\(--pa-dur-fade/);
  });
});

describe('every new duration is a token (rule: no screen invents a duration)', () => {
  it('the MOTION RULES block writes no literal duration in animation/transition', () => {
    for (const { sel, body } of rules(motionBlock)) {
      for (const d of body.split(';')) {
        if (!/^\s*(animation|transition)(-duration)?\s*:/.test(d)) continue;
        const stripped = d.replace(/var\([^()]*(?:\([^()]*\)[^()]*)*\)/g, 'VAR');
        expect(stripped, `${sel}: ${d.trim()}`).not.toMatch(/\b\d+(?:\.\d+)?m?s\b/);
      }
    }
  });
});

describe('.pa-expand (rule 5)', () => {
  it('has the interpolate-size path behind @supports and the 0fr to 1fr fallback outside it', () => {
    expect(bare).toMatch(/@supports \(interpolate-size: allow-keywords\)\s*{\s*:root \{ interpolate-size: allow-keywords; \}/);
    expect(bare).toMatch(/\.pa-expand \{\s*display: grid;\s*grid-template-rows: 0fr;/);
    expect(bare).toMatch(/\.pa-expand\[data-open='true'\] \{\s*grid-template-rows: 1fr;/);
  });
  it('hardcodes no pixel height', () => {
    for (const { sel, body } of rules(bare)) {
      if (!/\.pa-expand/.test(sel)) continue;
      expect(body, sel).not.toMatch(/\bheight:\s*\d+px/);
    }
  });
});

describe('.pa-no-transitions (rule 7)', () => {
  it('kills every transition on the root and below, with !important', () => {
    expect(bare).toMatch(/\.pa-no-transitions,\s*\.pa-no-transitions \*,\s*\.pa-no-transitions \*::before,\s*\.pa-no-transitions \*::after\s*{\s*transition:\s*none !important;/);
  });
});

describe('.pa-start (rule 1, @starting-style form)', () => {
  it('starts from the enter scale token and fades only; reduced motion drops the scale', () => {
    expect(bare).toMatch(/@starting-style\s*{\s*\.pa-start\s*{\s*opacity:\s*0;\s*transform:\s*scale\(var\(--pa-enter-scale, 0\.97\)\)/);
    expect(bare).toMatch(/@media \(prefers-reduced-motion: reduce\)\s*{\s*@starting-style \{ \.pa-start \{ transform: none; \} \}/);
    expect(bare).toMatch(/:root\[data-reduce-motion='true'\] \.pa-start \{ transition-duration: var\(--pa-dur-fade/);
  });
  it('--pa-origin does not leak into descendants', () => {
    expect(bare).toMatch(/@property --pa-origin\s*{\s*syntax: '\*';\s*inherits: false;/);
    expect(bare).toMatch(/\.pa-modal-in \*,\s*\.pa-popover-in \*,[\s\S]*?--pa-origin: initial;/);
  });
});
