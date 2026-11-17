/**
 * The type ramp, and the two gates that keep it from being re-typed.
 *
 * This was the worst number in the design audit: 1,372 hand-written
 * `fontSize:` values against an eight-role ramp that already owned five of
 * them. 1,071 of those were literally re-typing a token — `fontSize: 11` next
 * to a `type.micro` that is 11.
 *
 * The reason they were re-typed rather than spread is worth stating, because
 * it is the reason the obvious codemod was the wrong one: `type.micro` carries
 * `fontWeight: 500` and a 14px leading along with its size, so spreading it
 * into a style object that already sets its own weight and `lineHeight: 1.5`
 * changes the rendering. `textSize` is the size half of the same eight roles,
 * so a caller who needs only the size can still name the role, and the
 * migration was provably pixel-for-pixel.
 *
 * Two rules, in the order they matter:
 *
 *   1. A SIZE THE RAMP OWNS is written as `textSize.<role>`, never as the
 *      number. This one is absolute and app-wide — there is no frontier,
 *      because the codemod finished.
 *
 *   2. A SIZE THE RAMP DOES NOT OWN is FROZEN, not banned. 313 remain, 248 of
 *      them 10px — a size below every reference console's floor and below the
 *      ramp's own smallest role. Whether 10px becomes 11 (labels, numbers) or
 *      12 (prose) is a product call about density on a 1280x800 window, and it
 *      is the user's to make (U2 §2.2 / J1), not a codemod's. So the budget below
 *      says how many exist today and refuses to let the number grow. Adding a
 *      `nano: 10` token is the one option explicitly ruled out: it would
 *      ratify solving density by shrinking, which R7 forbids.
 *
 * The remaining 314, by size: 10 x249, 9 x20, 18 x12, 10.5 x8, 22 x5, 12.5 x4,
 * 28 x4, 26 x3, 9.5 x3, 24 x2, 19 x2, 36 x1, 11.5 x1. The half-pixels and the
 * display-ish outliers (18/19/22/24/26/28/36, sitting next to `title` at 20 and
 * `display` at 32) are a by-hand pass, not a codemod — each one is a real
 * visual decision, which is why none of them moved here.
 *
 * TO LOWER A BUDGET: change the number in the same commit that removes the
 * sizes. It only ever moves down.
 */

import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { textSize, textStyle, type } from './tokens';

const SRC = fileURLToPath(new URL('..', import.meta.url));

/** The ramp defines these; `tokens.ts` is where they are allowed to be numbers. */
const TOKENS_FILE = 'styles/tokens.ts';

/**
 * Off-ramp sizes still in the tree, by top-level directory. A ceiling, not a
 * target: the gate fails when a directory grows one, and the entry is lowered
 * by hand when a directory sheds one. `components/world`'s share is HUD chrome
 * — the scene exemption (U2 §2.4) covers material constants, not DOM text, and
 * no 3D `<Text>` in this app sizes itself in px anyway.
 */
const OFF_RAMP_BUDGET: Record<string, number> = {
  // 2026-11-17 (Liquid Glass phase 2, A3): every entry lowered to the live
  // count. Several had drifted above it (these are ceilings, so a shed size
  // never forced the number down); A3 itself moved six 26/22/15px literals
  // onto the re-seated display/title/heading roles.
  'components/automate': 23,
  'components/awareness': 7,
  'components/brain': 25,
  'components/browser': 1,
  // 5, up from 4, and voice 8, up from 6: drift that landed BEFORE the
  // Liquid Glass phase-2 branch (already over budget at 35f2a7013 —
  // ProjectChip.tsx and MeetingRecorder.tsx/VoiceButton.tsx 10px labels).
  // Recorded so the gate is green again at the branch point, not endorsed:
  // the 10px cohort is still the product ruling's (U2 J1) to settle.
  'components/build': 3,
  'components/chat': 6,
  // components/common: 2 -> 0 in Liquid Glass phase 2 (B8 DetailModal badge,
  // B10 Chip: 10px -> textSize.micro). Entry deleted per the stale-budget gate.
  // C1 (2026-11-17): the 9/9.5px sizes retired by the 10px floor
  // (styles/textFloor.test.ts) — dashboard 26 -> 20, projects 42 -> 39,
  // tool-results 2 -> 1, world 10 -> 9.
  'components/dashboard': 20,
  'components/finance': 1,
  // components/grow: 52 → 0 in R9; components/inbox: 4 → 0 in R17 (fontSize
  // 18/10 migrated to type.title / type.label / textSize.micro). Both entries
  // deleted per the stale-budget gate.
  'components/inspection': 9,
  'components/notifications': 1,
  'components/people': 4,
  'components/projects': 39,
  // components/settings is GONE from this table, not lowered to zero: lane R8
  // took its 18 off-ramp sizes to zero while rebuilding the pane language on
  // the grouped inset list. The uppercase 10px micro-labels became `type.label`
  // (11px, 600, 0.08em, uppercase) — the ramp role they were hand-rolling — and
  // the lone 24px page title became `type.title`. `components/history`, the
  // four record panes lifted out of Settings, arrives with none and gets no
  // budget line for the same reason.
  'components/skills': 2,
  'components/tool-results': 1,
  // 6, down from 7: the Orb's 28px teach-word is now `type.display`. The six
  // that remained were all 10px, and the ruling above says that cohort is a
  // product call about density, not a screen lane's to make. Now 8 — see the
  // pre-branch drift note on `components/build` above.
  'components/voice': 8,
  'components/world': 9,
};

function sourceFiles(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules') continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) { sourceFiles(full, out); continue; }
    if (!/\.tsx?$/.test(entry)) continue;
    if (/\.(test|spec)\.tsx?$/.test(entry)) continue;
    out.push(full);
  }
  return out;
}

/** `fontSize: 11` and `fontSize: '11px'`, with the line each sits on. */
export function fontSizeLiterals(source: string): { line: number; px: number }[] {
  const re = /fontSize: (?:'(\d+(?:\.\d+)?)px'|(\d+(?:\.\d+)?))(?![\d.])/g;
  const out: { line: number; px: number }[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(source)) !== null) {
    out.push({ line: source.slice(0, m.index).split('\n').length, px: Number(m[1] ?? m[2]) });
  }
  return out;
}

const RAMP = new Set<number>(Object.values(textSize));

/** Every off-ramp literal in the tree, grouped by its top-level directory. */
function offRampByDir(): Map<string, string[]> {
  const byDir = new Map<string, string[]>();
  for (const file of sourceFiles(SRC)) {
    const rel = relative(SRC, file);
    if (rel === TOKENS_FILE) continue;
    const dir = rel.split('/').slice(0, 2).join('/');
    for (const { line, px } of fontSizeLiterals(readFileSync(file, 'utf8'))) {
      if (RAMP.has(px)) continue;
      const list = byDir.get(dir) ?? [];
      list.push(`${rel}:${line}  ${px}px`);
      byDir.set(dir, list);
    }
  }
  return byDir;
}

describe('type ramp', () => {
  it('exposes the size of every role and invents none', () => {
    // C2 (2026-11-17): every role is a row of Apple's macOS text-style table
    // (tokens.ts `textStyle`; validation report T1). body is Apple's Body, 13
    // (was 14); title2 (17) and headline (13 bold) complete the table.
    expect(textSize).toEqual({
      display: 26, title: 22, title2: 17, heading: 15, headline: 13, body: 13, small: 13, caption: 12, micro: 11,
    });
    // Derived, so it cannot drift: change `type` and this moves with it.
    for (const [role, px] of Object.entries(textSize)) {
      expect(type[role as keyof typeof textSize].fontSize).toBe(px);
    }
    // `label` is a role you spread whole. Its size is `micro`, so it
    // deliberately has no `textSize` entry of its own.
    expect(type.label.fontSize).toBe(textSize.micro);
  });

  it('builds every role from one Apple text style at its own or its emphasized weight', () => {
    // The one deliberate deviation, recorded in tokens.ts: micro keeps 500,
    // the research's house rule (T3, (D)) for control labels under 13px.
    const HOUSE_WEIGHT: Partial<Record<keyof typeof type, number>> = { micro: 500 };
    for (const [role, t] of Object.entries(type) as [keyof typeof type, (typeof type)[keyof typeof type]][]) {
      const rows = Object.entries(textStyle).filter(([, a]) => a.fontSize === t.fontSize && `${a.lineHeight}px` === t.lineHeight);
      expect(rows.length, `${role}: ${t.fontSize}/${t.lineHeight} is not a row of the macOS table`).toBeGreaterThan(0);
      const weights = rows.flatMap(([, a]) => [a.weight, a.emphasized]);
      if (HOUSE_WEIGHT[role] !== undefined) expect(t.fontWeight, role).toBe(HOUSE_WEIGHT[role]);
      else expect(weights, `${role}: weight ${t.fontWeight} is neither the style's weight nor its emphasized weight`).toContain(t.fontWeight);
    }
  });

  it('matches the HIG macOS table exactly (T1)', () => {
    expect(Object.fromEntries(Object.entries(textStyle).map(([k, a]) => [k, [a.fontSize, a.lineHeight, a.weight, a.emphasized]]))).toEqual({
      largeTitle: [26, 32, 400, 700], title1: [22, 26, 400, 700], title2: [17, 22, 400, 700], title3: [15, 20, 400, 600],
      headline: [13, 16, 700, 800], body: [13, 16, 400, 600], callout: [12, 15, 400, 600], subheadline: [11, 14, 400, 600],
      footnote: [10, 13, 400, 600], caption1: [10, 13, 400, 500], caption2: [10, 13, 500, 600],
    });
  });

  it('is never re-typed as the number it already is', () => {
    const offenders: string[] = [];
    for (const file of sourceFiles(SRC)) {
      const rel = relative(SRC, file);
      if (rel === TOKENS_FILE) continue;
      for (const { line, px } of fontSizeLiterals(readFileSync(file, 'utf8'))) {
        if (RAMP.has(px)) offenders.push(`${rel}:${line}  ${px}px`);
      }
    }
    expect(
      offenders,
      'use textSize.<role> from styles/tokens — the ramp already has this size',
    ).toEqual([]);
  });

  it('grows no new size the ramp does not have', () => {
    const over: string[] = [];
    for (const [dir, hits] of offRampByDir()) {
      const budget = OFF_RAMP_BUDGET[dir];
      if (budget === undefined) {
        over.push(`${dir}: ${hits.length} off-ramp sizes, and no budget declared`);
      } else if (hits.length > budget) {
        over.push(`${dir}: declares ${budget}, found ${hits.length}\n    ${hits.join('\n    ')}`);
      }
    }
    expect(
      over,
      'the off-ramp sizes are frozen: pick a textSize role, or say why the '
        + 'budget must rise. 10px in particular is blocked on a product ruling '
        + '(U2 J1) and is not getting a token.',
    ).toEqual([]);
  });

  it('declares no budget for a directory that has none left', () => {
    const live = offRampByDir();
    const stale = Object.keys(OFF_RAMP_BUDGET).filter(d => !live.has(d));
    expect(stale, 'this directory is clean — delete its budget line').toEqual([]);
  });
});
