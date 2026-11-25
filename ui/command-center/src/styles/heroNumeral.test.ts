/**
 * The hero numeral (styles/tokens.ts `hero`): a size above the type ramp, for the
 * one big number of a card. It sits BESIDE the ramp, not in it: the ramp tests
 * (textScale.test.ts) pin Apple's macOS text-style table exactly and are not
 * touched. This file holds what `hero` promises.
 */
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import { hero, textSize, textStyle, type } from './tokens';

const SRC = [join(process.cwd(), 'src'), process.cwd()].find(d => existsSync(join(d, 'index.css')))!;
const read = (f: string) => readFileSync(join(SRC, f), 'utf8');

describe('hero numeral', () => {
  afterEach(() => { /* no state: hero is read-only */ });
  it('is 30-32px and larger than every ramp role', () => {
    expect(hero.fontSize).toBeGreaterThanOrEqual(30);
    expect(hero.fontSize).toBeLessThanOrEqual(32);
    for (const t of Object.values(type)) expect(hero.fontSize).toBeGreaterThan(t.fontSize);
  });
  it('is not a row of the ramp (the HIG table stays exact)', () => {
    expect(Object.values(textSize)).not.toContain(hero.fontSize);
    expect(Object.values(textStyle).map(s => s.fontSize)).not.toContain(hero.fontSize);
  });
  it('is bold, tabular and tight, so a ticking figure never reflows', () => {
    expect(hero.fontWeight).toBe(700);
    expect(hero.fontVariantNumeric).toBe('tabular-nums');
    expect(hero.letterSpacing).toBe('-0.02em');
  });
  it('is what the Home briefing stats, FinanceHero and GrowHero spread', () => {
    for (const f of ['components/dashboard/HomeAgentTop.tsx', 'components/finance/FinanceHero.tsx', 'components/grow/GrowHero.tsx']) {
      expect(read(f), f).toMatch(/\.\.\.hero\b/);
    }
  });
});
