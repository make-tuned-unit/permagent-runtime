// World agent identity table v2 — ONE source for every agent hex.
// Spec: docs/design/AGENT_CHARACTERS_V2_DESIGN_2026-12-01.md, Appendix B (and §3 sheets for optics).
// New shared module, blessed by the coordinator (bible §6, amendment A9). `palette.ts` stays frozen:
// AGENT_TRIM remains the trim/enamel source (hex unchanged); this table extends it to the full look.
// Consumers: stationFor() (habitatLayout.ts), HERO_IDENTITY, the portrait rig, the Blender export
// (scripts/export-agent-look.mjs) and the --agent-trim / --agent-cloth CSS variables.
// Identity is never a state: no value here may equal a STATE hex, and the optic hue keeps >= 20 deg
// from amber/cyan/red (Henry's low-chroma warm white is the one documented exception).

import { AGENT_TRIM } from './palette';

export const AGENT_LOOK_VERSION = 'v2.0-2026-12-01';

export type OpticShape = 'pill' | 'round' | 'slit' | 'square' | 'ring' | 'band' | 'triad' | 'grid' | 'ringFill' | 'orbit';

/** Bit flags for `AgentOptic.flags` (spec §5.4). */
export const OPTIC_FLAG = { beam: 1, indexDot: 2, magnifyRight: 4, fillRight: 8, blinkSweep: 16, blinkDim: 32 } as const;

export interface AgentOptic {
  hue: string; // emissive identity hue (>= 20 deg from state hues)
  shape: OpticShape;
  w: number;
  h: number; // half-extents (m); for round/ring/fill/orbit, w = h = r
  x: number; // eye-centre distance from the face centre line (m)
  slant: number; // rad, + raises the outer corners
  lidRest: number | [number, number]; // 0 open ... 1 closed, fraction of glyph height cut from the top
  ring?: number; // ring width (m): ring, ringFill, orbit
  pupil?: number; // pupil radius (m) or ratio for round
  flags: number; // bit sum, see OPTIC_FLAG
  extra?: {
    beamY?: number;
    beamHalf?: number;
    dot?: [number, number, number];
    orbit?: [number, number, number];
    band?: [number, number];
    grid?: { px: number; gap: number };
    // Additive to Appendix B (values stated in the §3 sheets that the table type has no slot for):
    corner?: number; // square: corner rounding ratio (Steward 0.35)
    browCut?: number; // ring: inner-corner brow cut, rad (Strix 0.10)
    pupilWorking?: number; // ring: pupil radius when live and working (Strix 0.024)
    magnify?: number; // round: right-eye scale with the loupe down (Reader 1.45)
    fill?: [rest: number, working: number]; // ringFill: right-eye fill level (Grower 0.5 -> 1.0)
    beamThickness?: number; // beam half-thickness (Financier 0.003)
  };
}

export interface AgentLook {
  trimKey: keyof typeof AGENT_TRIM; // 'growthMeasurement' for growth_measurement
  trim: string; // = AGENT_TRIM[trimKey]: UI identity and enamel
  cloth: [primary: string, secondary: string];
  metal: { color: string; roughness: number; metalness: number };
  ceramic: string; // -> HERO_IDENTITY.ceramicTint
  proportions: [number, number, number];
  accent?: string;
  leather?: string;
  vellum?: string;
  optic: AgentOptic;
  silhouette: { signatureTopY: number; halfWidth: number }; // world metres, after proportions
  pick: { radius: number; height: number }; // S4 capsule proxy
  paletteRow: number; // ROSTER order
}

/** Roster order (paletteRow 0..11). */
export const AGENT_LOOK_IDS = [
  'henry', 'librarian', 'reader', 'watcher', 'steward', 'strix',
  'financier', 'forecaster', 'council', 'polybot', 'picker', 'growth_measurement',
] as const;
export type AgentLookId = (typeof AGENT_LOOK_IDS)[number];

/** Agent id -> AGENT_TRIM key (only growth_measurement differs). */
export const AGENT_TRIM_KEY: Record<AgentLookId, keyof typeof AGENT_TRIM> = {
  henry: 'henry', librarian: 'librarian', reader: 'reader', watcher: 'watcher', steward: 'steward', strix: 'strix',
  financier: 'financier', forecaster: 'forecaster', council: 'council', polybot: 'polybot', picker: 'picker',
  growth_measurement: 'growthMeasurement',
};

/** Shared neutrals (spec Appendix B). */
export const SHARED_NEUTRALS = { leather: '#3E3027', vellum: '#DCCDAE', graphiteJoints: '#2A2F33', faceplateGlass: '#07141A' } as const;

const METAL = (color: string, roughness = 0.32, metalness = 0.85) => ({ color, roughness, metalness });
const BRASS = '#A08555';

const row = (id: AgentLookId, look: Omit<AgentLook, 'trimKey' | 'trim' | 'paletteRow'>): AgentLook => ({
  trimKey: AGENT_TRIM_KEY[id],
  trim: AGENT_TRIM[AGENT_TRIM_KEY[id]],
  paletteRow: AGENT_LOOK_IDS.indexOf(id),
  ...look,
});

export const AGENT_LOOK: Record<AgentLookId, AgentLook> = {
  henry: row('henry', {
    cloth: ['#ECE4D3', '#13262C'], metal: METAL('#E2CF9E', 0.25, 0.9), ceramic: '#F1E9D8', proportions: [1, 1, 1],
    optic: { hue: '#F6E9C9', shape: 'pill', w: 0.034, h: 0.06, x: 0.085, slant: 0, lidRest: 0.18, flags: 0 },
    silhouette: { signatureTopY: 1.8, halfWidth: 0.48 }, pick: { radius: 0.4, height: 1.8 },
  }),
  librarian: row('librarian', {
    cloth: ['#3B3027', '#5A4A3B'], metal: METAL('#8A7350'), ceramic: '#E9E0CC', proportions: [1, 1.07, 1], vellum: SHARED_NEUTRALS.vellum,
    optic: { hue: '#D8C8F4', shape: 'slit', w: 0.06, h: 0.022, x: 0.08, slant: -0.05, lidRest: 0, flags: OPTIC_FLAG.indexDot, extra: { dot: [-0.08, -0.03, 0.006] } },
    silhouette: { signatureTopY: 2.19, halfWidth: 0.3 }, pick: { radius: 0.32, height: 2.19 },
  }),
  reader: row('reader', {
    cloth: ['#1E4848', '#2E6462'], metal: METAL('#B58A4A'), ceramic: '#EEE7D6', proportions: [0.94, 1.02, 0.96], vellum: SHARED_NEUTRALS.vellum,
    optic: { hue: '#A6F0D6', shape: 'round', w: 0.04, h: 0.04, x: 0.09, slant: 0, lidRest: 0, pupil: 0.35, flags: OPTIC_FLAG.magnifyRight, extra: { magnify: 1.45 } },
    silhouette: { signatureTopY: 1.96, halfWidth: 0.31 }, pick: { radius: 0.31, height: 1.96 },
  }),
  watcher: row('watcher', {
    cloth: ['#2E435C', '#263849'], metal: METAL('#555B6E'), ceramic: '#E4E6E2', proportions: [1, 1, 1],
    optic: { hue: '#C6DBFA', shape: 'band', w: 0.15, h: 0.016, x: 0, slant: 0, lidRest: 0, flags: OPTIC_FLAG.blinkDim, extra: { band: [0.016, 0.024], dot: [0, 0, 0.014] } },
    silhouette: { signatureTopY: 2.3, halfWidth: 0.34 }, pick: { radius: 0.34, height: 1.8 },
  }),
  steward: row('steward', {
    cloth: ['#5A3D29', '#6D6450'], metal: METAL('#8C7A52'), ceramic: '#E8DCC4', proportions: [1.06, 1, 1.02],
    optic: { hue: '#B6ECCB', shape: 'square', w: 0.04, h: 0.036, x: 0.085, slant: 0, lidRest: 0.05, flags: 0, extra: { corner: 0.35 } },
    silhouette: { signatureTopY: 1.8, halfWidth: 0.36 }, pick: { radius: 0.36, height: 1.8 },
  }),
  strix: row('strix', {
    cloth: ['#2A3036', '#3A424A'], metal: METAL('#4A4E54'), ceramic: '#A6B0AC', proportions: [1.1, 1.04, 1.05],
    optic: { hue: '#F2C4D6', shape: 'ring', w: 0.05, h: 0.05, x: 0.095, slant: 0, lidRest: 0, ring: 0.012, pupil: 0.016, flags: 0, extra: { browCut: 0.1, pupilWorking: 0.024 } },
    silhouette: { signatureTopY: 2.0, halfWidth: 0.45 }, pick: { radius: 0.45, height: 2.0 },
  }),
  financier: row('financier', {
    cloth: ['#4A2230', '#2C1A20'], metal: METAL('#B8964E', 0.3, 0.9), ceramic: '#ECE3CF', proportions: [1, 1, 1], leather: '#3A2A20',
    optic: { hue: '#E9EDF5', shape: 'pill', w: 0.046, h: 0.024, x: 0.08, slant: 0, lidRest: 0, flags: OPTIC_FLAG.beam, extra: { beamY: 0.045, beamHalf: 0.15, beamThickness: 0.003 } },
    silhouette: { signatureTopY: 1.77, halfWidth: 0.34 }, pick: { radius: 0.34, height: 1.77 },
  }),
  forecaster: row('forecaster', {
    cloth: ['#34365F', '#4B4E86'], metal: METAL(BRASS), ceramic: '#D3DFE0', proportions: [1, 1, 1], vellum: '#D8D2F0',
    optic: { hue: '#CEC4F6', shape: 'orbit', w: 0.03, h: 0.03, x: 0.09, slant: 0, lidRest: 0, ring: 0.004, flags: 0, extra: { orbit: [0.048, 0.028, 0.3] } },
    silhouette: { signatureTopY: 1.91, halfWidth: 0.5 }, pick: { radius: 0.42, height: 1.91 },
  }),
  council: row('council', {
    cloth: ['#6E6863', '#57524E'], metal: METAL(BRASS), ceramic: '#E7E2D8', proportions: [1, 1, 1],
    optic: { hue: '#EEC8EC', shape: 'triad', w: 0.022, h: 0.022, x: 0.09, slant: 0, lidRest: 0, flags: 0 },
    silhouette: { signatureTopY: 1.95, halfWidth: 0.36 }, pick: { radius: 0.36, height: 1.95 },
  }),
  polybot: row('polybot', {
    cloth: ['#39424C', '#2A2F36'], metal: METAL('#555B6E'), ceramic: '#DADDDC', proportions: [1, 1, 1],
    optic: { hue: '#B6C4F4', shape: 'grid', w: 0.086, h: 0.04, x: 0, slant: 0, lidRest: 0, flags: OPTIC_FLAG.blinkSweep, extra: { grid: { px: 0.034, gap: 0.012 } } },
    silhouette: { signatureTopY: 1.8, halfWidth: 0.35 }, pick: { radius: 0.35, height: 1.8 },
  }),
  picker: row('picker', {
    cloth: ['#6A7150', '#8A7A55'], metal: METAL(BRASS), ceramic: '#E2D4B5', proportions: [1, 0.95, 1], leather: '#5E4630', vellum: SHARED_NEUTRALS.vellum,
    optic: { hue: '#D6EDB2', shape: 'pill', w: 0.036, h: 0.054, x: 0.085, slant: 0.06, lidRest: [0, 0.4], flags: 0 },
    silhouette: { signatureTopY: 1.77, halfWidth: 0.44 }, pick: { radius: 0.44, height: 1.77 },
  }),
  growth_measurement: row('growth_measurement', {
    cloth: ['#2F4A34', '#556048'], metal: METAL(BRASS), ceramic: '#E6E3CF', proportions: [1, 1, 1],
    optic: { hue: '#BDEFB8', shape: 'ringFill', w: 0.04, h: 0.04, x: 0.085, slant: 0, lidRest: 0, ring: 0.01, flags: OPTIC_FLAG.fillRight, extra: { fill: [0.5, 1] } },
    silhouette: { signatureTopY: 2.05, halfWidth: 0.38 }, pick: { radius: 0.38, height: 2.05 },
  }),
};

/** Look for an id, or undefined for ids outside the twelve (callers keep their own fallback). */
export const agentLookFor = (id: string): AgentLook | undefined => (AGENT_LOOK as Record<string, AgentLook | undefined>)[id];
