// C1 "one identity table" accept tests (AGENT_CHARACTERS_V2 §7 C1, §8.6).
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { HABITAT_STATIONS, stationFor } from '../forum/habitatLayout';
import { AGENT_LOOK, AGENT_LOOK_IDS, AGENT_LOOK_VERSION, AGENT_TRIM_KEY, OPTIC_FLAG } from './agentLook';
import { AGENT_TRIM, STATE } from './palette';

const ROSTER = ['henry', 'librarian', 'reader', 'watcher', 'steward', 'strix', 'financier', 'forecaster', 'council', 'polybot', 'picker', 'growth_measurement'];
const HEX = /^#[0-9A-Fa-f]{6}$/;
const rgb = (hex: string) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255) as [number, number, number];
const hue = (hex: string) => {
  const [r, g, b] = rgb(hex);
  const max = Math.max(r, g, b), d = max - Math.min(r, g, b);
  if (d === 0) return 0;
  const h = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
  return (h * 60 + 360) % 360;
};
const hueGap = (a: string, b: string) => { const d = Math.abs(hue(a) - hue(b)); return Math.min(d, 360 - d); };
const lum = (hex: string) => {
  const [r, g, b] = rgb(hex).map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const contrast = (a: string, b: string) => { const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x); return (hi + 0.05) / (lo + 0.05); };
const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
const stateHexes = Object.values(STATE);
// Chromatic state hues the light rule is measured against. Idle gray is achromatic (no meaningful hue), so
// it is covered by the exact-hex and "enamel/trim" checks instead.
const LIGHT_STATE_HUES = [STATE.working, STATE.available, STATE.error];
// Henry's warm white sits near amber's hue at very low chroma and never reads as "working" (spec App. B).
const HUE_EXCEPTIONS = new Set(['henry']);
const saturation = (hex: string) => { const c = rgb(hex); const max = Math.max(...c); return max === 0 ? 0 : (max - Math.min(...c)) / max; };

describe('AGENT_LOOK roster', () => {
  it('has exactly the twelve agents, no extras, in ROSTER order', () => {
    expect(Object.keys(AGENT_LOOK)).toEqual(ROSTER);
    expect([...AGENT_LOOK_IDS]).toEqual(ROSTER);
    for (const id of ROSTER) expect(AGENT_LOOK[id as keyof typeof AGENT_LOOK].paletteRow).toBe(ROSTER.indexOf(id));
  });
  it('rows are complete and every colour is a hex', () => {
    for (const id of ROSTER) {
      const l = AGENT_LOOK[id as keyof typeof AGENT_LOOK];
      for (const c of [l.trim, ...l.cloth, l.metal.color, l.ceramic, l.optic.hue]) expect(c, id).toMatch(HEX);
      expect(l.proportions).toHaveLength(3);
      expect(l.optic.w).toBeGreaterThan(0);
      expect(l.optic.h).toBeGreaterThan(0);
      expect(l.silhouette.signatureTopY).toBeGreaterThan(1.5);
      expect(l.pick.radius).toBeGreaterThan(0);
      expect(l.metal.metalness).toBeGreaterThan(0);
    }
    expect(AGENT_LOOK.picker.optic.lidRest).toEqual([0, 0.4]);
  });
  it('flags stay within the §5.4 bit set', () => {
    const all = Object.values(OPTIC_FLAG).reduce((a, b) => a | b, 0);
    for (const id of ROSTER) expect(AGENT_LOOK[id as keyof typeof AGENT_LOOK].optic.flags & ~all).toBe(0);
  });
});

describe('trim is AGENT_TRIM (A1, A9)', () => {
  it('trim equals AGENT_TRIM through the explicit key map', () => {
    expect(AGENT_TRIM_KEY.growth_measurement).toBe('growthMeasurement');
    for (const id of ROSTER) expect(AGENT_LOOK[id as keyof typeof AGENT_LOOK].trim).toBe(AGENT_TRIM[AGENT_TRIM_KEY[id as keyof typeof AGENT_TRIM_KEY]]);
  });
  it('station colours equal AGENT_TRIM and station cloth is the primary cloth', () => {
    expect(HABITAT_STATIONS.map((s) => s.id)).toEqual(ROSTER);
    for (const s of HABITAT_STATIONS) {
      const look = AGENT_LOOK[s.id as keyof typeof AGENT_LOOK];
      expect(s.color, s.id).toBe(AGENT_TRIM[look.trimKey]);
      expect(s.cloth, s.id).toBe(look.cloth[0]);
      expect(stationFor(s.id).color).toBe(look.trim);
    }
  });
});

describe('light rule and state colours', () => {
  it('every optic hue is >= 20 deg from amber, cyan and red (Henry documented exception)', () => {
    for (const id of ROSTER) {
      const optic = AGENT_LOOK[id as keyof typeof AGENT_LOOK].optic.hue;
      expect(saturation(optic), `${id} is not grey`).toBeGreaterThan(0.03);
      if (HUE_EXCEPTIONS.has(id)) { expect(saturation(optic), `${id} exception is low chroma`).toBeLessThan(0.2); continue; }
      for (const s of LIGHT_STATE_HUES) expect(hueGap(optic, s), `${id} vs ${s}`).toBeGreaterThanOrEqual(20);
    }
  });
  it('no optic hue equals any state hex, including idle gray', () => {
    for (const id of ROSTER) for (const s of stateHexes) expect(same(AGENT_LOOK[id as keyof typeof AGENT_LOOK].optic.hue, s), id).toBe(false);
  });
  it('enamel (trim), cloth, ceramic and metal never equal a state colour', () => {
    for (const id of ROSTER) {
      const l = AGENT_LOOK[id as keyof typeof AGENT_LOOK];
      for (const c of [l.trim, ...l.cloth, l.ceramic, l.metal.color]) for (const s of stateHexes) expect(same(c, s), `${id} ${c}`).toBe(false);
    }
  });
  it('the Steward and Polybot stop glowing amber', () => {
    for (const id of ['steward', 'polybot']) {
      const l = AGENT_LOOK[id as keyof typeof AGENT_LOOK];
      for (const c of [l.trim, l.optic.hue, stationFor(id).color]) expect(hueGap(c, STATE.working), `${id} ${c}`).toBeGreaterThanOrEqual(20);
    }
    expect(stationFor('steward').color).not.toBe('#daa15e');
    expect(stationFor('polybot').color).not.toBe('#d8ac74');
  });
  it('cloth/ceramic luminance contrast is >= 2.5:1 except Henry and the Council (documented)', () => {
    for (const id of ROSTER.filter((i) => !['henry', 'council'].includes(i))) {
      const l = AGENT_LOOK[id as keyof typeof AGENT_LOOK];
      expect(contrast(l.cloth[0], l.ceramic), id).toBeGreaterThanOrEqual(2.5);
    }
  });
});

describe('version snapshot and export', () => {
  // Changing any value must bump AGENT_LOOK_VERSION and this pair together.
  const fnv = (s: string) => { let h = 0x811c9dc5; for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 0x01000193) >>> 0; } return h.toString(16); };
  it('table content is pinned to AGENT_LOOK_VERSION', () => {
    expect([AGENT_LOOK_VERSION, fnv(JSON.stringify(AGENT_LOOK))]).toEqual(['v2.0-2026-12-01', 'bd612011']);
  });
  it('the JSON export round-trips', async () => {
    const modPath = '../../../../scripts/export-agent-look.mjs';
    const { exportAgentLook } = (await import(/* @vite-ignore */ modPath)) as { exportAgentLook: (p: string) => Promise<{ outPath: string }> };
    const dir = mkdtempSync(join(tmpdir(), 'agent-look-test-'));
    try {
      const { outPath } = await exportAgentLook(join(dir, 'nested', 'agent-look.json'));
      const parsed = JSON.parse(readFileSync(outPath, 'utf8'));
      expect(parsed.version).toBe(AGENT_LOOK_VERSION);
      expect(parsed.order).toEqual(ROSTER);
      expect(Object.keys(parsed.agents)).toEqual(ROSTER);
      expect(parsed.agents).toEqual(JSON.parse(JSON.stringify(AGENT_LOOK)));
    } finally { rmSync(dir, { recursive: true, force: true }); }
  });
});
