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
 *   2. A SIZE THE RAMP DOES NOT OWN is FROZEN, not banned. The budget
 *      below says how many exist today and refuses to let the number grow.
 *
 * PREMISE CHANGED 2026-11-17 (C2.2, validation report T1/T4). This gate used
 * to hold 10px off the ramp — 249 sites "frozen pending a product ruling"
 * (U2 §2.2 / J1), with a `nano: 10` token "explicitly ruled out" as solving
 * density by shrinking (R7). The ruling has now been made, by the owner's C2
 * brief and on the research's evidence:
 *
 *   - Apple defines THREE 10pt text styles — Footnote, Caption 1, Caption 2
 *     (HIG Typography; `labelFontSize` = 10 on 26.2). 10px is macOS's own
 *     minimum, not a size below it. So 10 joins the ramp as those three
 *     roles (`textSize.footnote / caption1 / caption2`), not as a `nano`.
 *   - It is NOT a density tool: 10px is for glanceable metadata only, never a
 *     control's label and never body content, and only in an ink proven at
 *     4.5:1 on every surface (`CAPTION_INKS`; semanticContrast.test.ts holds
 *     both). R7's worry — shrinking to fit — is what that rule forbids.
 *   - Below 10 there is nothing at all (textFloor.test.ts).
 *
 * The 192 hand-written 10px sites were swept in the same commit: 62 that are
 * metadata in an AA ink became `caption1` (still 10px); 130 that are control
 * labels, body text, section labels, status lines, inherited or non-AA inks,
 * or dimmed with opacity became `micro` (11px). So did forum.css's 14 (HUD
 * glass, where no secondary ink clears 4.5:1 worst case) and BrainView's 5
 * chip labels passed as a number. The budget lines dropped with them.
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
  // C2.2 (2026-11-17): 10px joined the ramp as the three 10pt roles and its
  // 192 literals were swept, so every entry fell to the live count of what
  // is left (18, 10.5, 12.5, 28, 36 …), and the ten directories with none
  // left (awareness, browser, build, inspection, notifications, people,
  // skills, tool-results, voice, world) lost their lines.
  'components/automate': 5,
  'components/brain': 3,
  'components/chat': 1,
  'components/dashboard': 11,
  'components/finance': 1,
  'components/projects': 1,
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
      // C2.2: the three 10pt metadata styles (premise change above).
      footnote: 10, caption1: 10, caption2: 10,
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
        + 'budget must rise.',
    ).toEqual([]);
  });

  it('declares no budget for a directory that has none left', () => {
    const live = offRampByDir();
    const stale = Object.keys(OFF_RAMP_BUDGET).filter(d => !live.has(d));
    expect(stale, 'this directory is clean — delete its budget line').toEqual([]);
  });
});
