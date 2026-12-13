/**
 * @vitest-environment jsdom
 *
 * The rail's facelift 2a parts: the sliding active pill's keyframes, the count
 * pill, and the status slot.
 */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { PILL_LEAD_MS, PILL_TRAIL_MS, pillKeyframes, type PillRect } from './RailActivePill';
import { RailStatus } from './RailStatus';
import { setTheme } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement; let root: Root;
beforeEach(() => { setTheme('dark'); container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });

const A: PillRect = { top: 100, left: 8, width: 192, height: 40 };
const B: PillRect = { top: 200, left: 8, width: 192, height: 40 };
const curves = { lead: 'snappy', trail: 'smooth' };
const clip = (k: Keyframe) => String(k.clipPath);

it('the pill stretches: leading edge first (0.35 s), trailing edge catches up (0.55 s)', () => {
  expect(PILL_LEAD_MS).toBe(350);
  expect(PILL_TRAIL_MS).toBe(550);
  const ks = pillKeyframes(A, B, 208, 800, 8, curves);
  expect(ks).toHaveLength(3);
  expect(ks.map(k => k.offset)).toEqual([0, 350 / 550, 1]);
  // Moving down: at the middle key the TOP edge has not left (100) but the BOTTOM edge is home (800 - 240 = 560).
  expect(clip(ks[0])).toBe('inset(100px 8px 660px 8px round 8px)');
  expect(clip(ks[1])).toBe('inset(100px 8px 560px 8px round 8px)');
  expect(clip(ks[2])).toBe('inset(200px 8px 560px 8px round 8px)');
  expect(ks[0].easing).toBe('snappy');
  expect(ks[1].easing).toBe('smooth');
});

it('moving up, the top edge leads and the bottom edge trails', () => {
  const ks = pillKeyframes(B, A, 208, 800, 8, curves);
  expect(clip(ks[1])).toBe('inset(100px 8px 560px 8px round 8px)'); // top home (100), bottom still at B's (560)
  expect(clip(ks[2])).toBe('inset(100px 8px 660px 8px round 8px)');
});

it('the pill animates only clip-path (never layout)', () => {
  for (const k of pillKeyframes(A, B, 208, 800, 8, curves)) {
    expect(Object.keys(k).filter(x => !['offset', 'easing', 'clipPath'].includes(x))).toEqual([]);
  }
});

it('RailStatus renders a label, a value and a clamped meter; collapsed or absent renders nothing', () => {
  act(() => root.render(<RailStatus open label="Spent today" value="$1.42 of $5" progress={2} />));
  const el = container.querySelector('[data-testid="rail-status"]')!;
  expect(el.textContent).toContain('Spent today');
  expect(el.textContent).toContain('$1.42 of $5');
  expect((container.querySelector('[data-testid="rail-status-meter"]') as HTMLElement).style.width).toBe('100%');
  act(() => root.render(<RailStatus open={false} label="x" value="y" />));
  expect(container.querySelector('[data-testid="rail-status"]')).toBeNull();
});

it('the shipped app invents no status: Sidebar is given none', async () => {
  const { readFileSync } = await import('node:fs');
  const { join } = await import('node:path');
  const dir = [join(process.cwd(), 'src'), process.cwd()].find(d => require('node:fs').existsSync(join(d, 'App.tsx')))!;
  expect(readFileSync(join(dir, 'App.tsx'), 'utf8')).toMatch(/<Sidebar \/>/);
});
