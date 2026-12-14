/**
 * @vitest-environment jsdom
 *
 * The glass primitives (facelift 2a): GlassView, SolidPlane, Card, Slab, and
 * the on-glass ink they provide through OnGlassContext.
 */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { Card, cardAttrs } from './Card';
import { GlassView } from './GlassView';
import { Slab, slabAttrs } from './Slab';
import { SolidPlane } from './SolidPlane';
import { GLASS_INK } from '../../styles/glassPlanes';
import { getThemedColors, setTheme } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { setTheme('dark'); container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const q = (sel: string) => container.querySelector<HTMLElement>(sel)!;

/** Prints the muted ink the surrounding context gives `useTheme()`. */
function Probe({ id }: { id: string }) {
  const { colors } = useTheme();
  return <span data-testid={id} style={{ color: colors.textMuted }}>x</span>;
}
const muted = (id: string) => q(`[data-testid="${id}"]`).style.color;
const rgb = (hex: string) => { const n = parseInt(hex.slice(1), 16); return `rgb(${n >> 16}, ${(n >> 8) & 255}, ${n & 255})`; };

it('GlassView is transparent, never takes a background, and prints on glass', () => {
  act(() => root.render(
    <GlassView data-testid="v" style={{ width: '100%', background: 'red' } as never}>
      <Probe id="in" />
    </GlassView>,
  ));
  const v = q('[data-testid="v"]');
  expect(v.className).toContain('pa-glass-view');
  expect(v.style.background).toBe('');
  expect(v.style.backgroundColor).toBe('');
  expect(muted('in')).toBe(rgb(GLASS_INK.dark.muted));
});

it('outside any glass, useTheme keeps the tuned solid colours', () => {
  act(() => root.render(<Probe id="solid" />));
  expect(muted('solid')).toBe(rgb(getThemedColors().textMuted));
  expect(muted('solid')).not.toBe(rgb(GLASS_INK.dark.muted));
});

it('SolidPlane takes the glass ink off, is opaque, and carries no filter', () => {
  act(() => root.render(
    <GlassView>
      <SolidPlane data-testid="p" tone="deeper" radius={10}>
        <Probe id="reading" />
      </SolidPlane>
    </GlassView>,
  ));
  const p = q('[data-testid="p"]');
  expect(p.hasAttribute('data-pa-solid')).toBe(true);
  expect(p.style.background).toBe(rgb(getThemedColors().bgDeeper));
  expect(p.style.borderRadius).toBe('10px');
  expect(p.style.backdropFilter || '').toBe('');
  expect(p.style.overflow).toBe('hidden');
  expect(muted('reading')).toBe(rgb(getThemedColors().textMuted));
});

it('Card is a glass card carrier: marker, opaque fallback fill, on-glass ink', () => {
  act(() => root.render(<Card data-testid="c"><Probe id="in-card" /></Card>));
  const c = q('[data-testid="c"]');
  expect(c.hasAttribute('data-pa-card')).toBe(true);
  expect(c.style.background).toBe(rgb(getThemedColors().surface)); // the opaque fallback for a browser
  expect(muted('in-card')).toBe(rgb(GLASS_INK.dark.muted));
  expect(cardAttrs).toEqual({ 'data-pa-card': '' });
});

it('Slab is a grouped glass plane: marker, xl corner, on-glass ink', () => {
  act(() => root.render(<Slab data-testid="s"><Probe id="in-slab" /></Slab>));
  const s = q('[data-testid="s"]');
  expect(s.hasAttribute('data-pa-slab')).toBe(true);
  expect(s.style.borderRadius).toBe('16px');
  expect(s.style.background).toBe(rgb(getThemedColors().surface));
  expect(muted('in-slab')).toBe(rgb(GLASS_INK.dark.muted));
  expect(slabAttrs).toEqual({ 'data-pa-slab': '' });
});
