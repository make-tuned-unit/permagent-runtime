import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { cssScaleVars, duration, surfaceMotion } from './tokens';
import { CANVAS, GLASS_INK, SIGNAL_OPTICS, cursorLightCss, signalEdgeCss, signalStripCss } from './glassPlanes';

const css = readFileSync(join(__dirname, 'surfaceMotion.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
const glassCss = readFileSync(join(__dirname, '../index.css'), 'utf8');

describe('surfaceMotion.css: transform and opacity only, finite, at rest nothing moves', () => {
  it('has no infinite or looping animation', () => {
    expect(css).not.toMatch(/infinite/);
    expect(css).not.toMatch(/animation-iteration-count/);
  });
  it('every keyframe animates only transform and opacity', () => {
    const blocks = [...css.matchAll(/@keyframes\s+([\w-]+)\s*\{((?:[^{}]|\{[^{}]*\})*)\}/g)];
    expect(blocks.length).toBeGreaterThanOrEqual(7);
    for (const [, name, body] of blocks) {
      const props = [...body.matchAll(/([a-z-]+)\s*:/g)].map(m => m[1]);
      for (const p of props) expect(['opacity', 'transform'], `${name} animates ${p}`).toContain(p);
    }
  });
  it('never touches filters, backdrop-filter or a permanent will-change', () => {
    expect(css).not.toMatch(/backdrop-filter|[^-]filter\s*:/);
    const willChange = css.match(/will-change[^;]*;/g) ?? [];
    expect(willChange).toEqual(['will-change: transform;']);
    expect(css).toMatch(/\.pa-light\.is-on\s*\{[^}]*will-change: transform/); // only while the light is lit
  });
  it('no transition at rest animates a layout property', () => {
    for (const m of css.matchAll(/transition\s*:\s*([^;]+);/g)) expect(m[1]).toMatch(/^(transform|opacity)\b/);
  });
  it('every signal recipe has an explicit Reduce Motion form, a fade of at most 150 ms', () => {
    expect(css).toMatch(/\[data-signal\]\[data-signal-mode='reduced'\] \.pa-signal__strip \{ display: none; \}/);
    expect(css).toMatch(/\[data-signal='arrive'\]\[data-signal-mode='reduced'\] \{[^}]*pa-sig-fade[^}]*transform: none !important/);
    expect(css).toMatch(/\[data-signal\]\[data-signal-mode='reduced'\] \[data-live-dot\],[\s\S]*?pa-sig-fade/);
    expect(surfaceMotion.stateFade).toBeLessThanOrEqual(150);
    expect(surfaceMotion.receiptFade).toBeLessThanOrEqual(150);
    expect(css).toMatch(/:root\[data-reduce-motion='true'\] \.pa-receipt-out/);
  });
  it('Reduce Transparency removes the strip and the hairline', () => {
    expect(css).toMatch(/\[data-signal-optical='false'\] \.pa-signal__strip,\s*\[data-signal-optical='false'\] \.pa-signal__edge \{ display: none; \}/);
  });
  it('the hold bar is finite and is replaced by words under Reduce Motion', () => {
    expect(css).toMatch(/\.pa-hold-bar \{[^}]*animation: pa-hold-drain[^;]*linear both/);
    expect(css).toMatch(/:root\[data-reduce-motion='true'\] \.pa-hold-bar \{ animation: none !important/);
  });
});

describe('the material boundary', () => {
  it('index.css carries no live-container animation: motion lives in surfaceMotion.css', () => {
    expect(glassCss).not.toMatch(/pa-sig-|data-signal|\.pa-light\b/);
  });
  it('Home cells no longer lift on hover: only a card that is itself a control does', () => {
    expect(glassCss).not.toMatch(/\.pa-home-cell:hover/);
    expect(glassCss).toMatch(/\[data-pa-card\]\[role='button'\]:hover \{\s*transform: translateY\(var\(--pa-lift\)\)/);
  });
});

describe('tokens', () => {
  it('semantic aliases reuse the existing durations and are bridged to CSS', () => {
    expect(surfaceMotion.workStart).toBe(duration.smooth);
    expect(surfaceMotion.attentionEnter).toBe(duration.enter);
    expect(surfaceMotion.receiptExit).toBe(duration.exit);
    expect(surfaceMotion.disclosure).toBe(duration.snappy);
    expect(surfaceMotion.maxActiveSurfaces).toBe(2);
    expect(surfaceMotion.maxAnimatedElements).toBe(6);
    expect(surfaceMotion.signalCooldown).toBe(2000);
    const vars = cssScaleVars();
    expect(vars['--pa-sm-work-start']).toBe(`${duration.smooth}ms`);
    expect(vars['--pa-sm-attention-enter']).toBe('250ms');
    expect(vars['--pa-sm-state-fade']).toBe('150ms');
  });
});

describe('optics', () => {
  it('Reduce Transparency has no strip, edge or light; Increase Contrast has a stronger strip and no light', () => {
    for (const t of ['graphite', 'dark', 'aurora', 'silver'] as const) {
      expect(signalStripCss(t, 'opaque')).toBe('none');
      expect(signalEdgeCss(t, 'opaque')).toBe('none');
      expect(cursorLightCss(t, 'opaque')).toBe('none');
      expect(cursorLightCss(t, 'contrast')).toBe('none');
      expect(cursorLightCss(t, 'glass')).toMatch(/^radial-gradient/);
      expect(SIGNAL_OPTICS[t].stripAlphaContrast).toBeGreaterThan(SIGNAL_OPTICS[t].stripAlpha - 0.0001);
    }
  });
  it('worst case: the cursor light at full strength over the lightest field keeps secondary ink readable (4.5:1)', () => {
    const lum = (rgb: number[]) => {
      const [r, g, b] = rgb.map(v => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const hex = (h: string) => [1, 3, 5].map(i => parseInt(h.slice(i, i + 2), 16));
    const ratio = (a: number[], b: number[]) => { const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };
    for (const t of ['graphite', 'dark', 'aurora', 'silver'] as const) {
      const bg = hex(CANVAS[t].top);
      const o = SIGNAL_OPTICS[t];
      const lit = bg.map((v, i) => v * (1 - o.lightAlpha) + o.light[i] * o.lightAlpha);
      for (const ink of [GLASS_INK[t].muted, GLASS_INK[t].dim]) {
        expect(ratio(hex(ink), lit), `${t} ${ink}`).toBeGreaterThanOrEqual(4.5);
      }
    }
  });
});
