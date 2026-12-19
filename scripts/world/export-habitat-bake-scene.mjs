#!/usr/bin/env node
/**
 * Export the Compact Habitat's exact layout, lighting, and occluder geometry spec
 * to a deterministic JSON file consumed by `scripts/blender/bake_aaa_world.py`
 * on Google Colab GPU (Cycles OptiX).
 *
 * Uses the exact same coordinates as `HabitatArchitecture.tsx`, `habitatLayout.ts`,
 * `habitatObservatoryWing.ts`, `HabitatScene.tsx`, and `habitatVista.ts` so the
 * baked GI and Contact AO maps align pixel-for-pixel with the live Three.js world.
 *
 * Usage: node scripts/world/export-habitat-bake-scene.mjs [output.json]
 */
import { writeFileSync, mkdirSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../..');
const outPath = resolve(
  process.argv[2] ?? resolve(ROOT, 'assets/world/forum/habitat-bake-scene.json'),
);

function habitatHeight(z) {
  return z >= -8 ? 0 : z <= -14 ? 3.4 : ((-8 - z) * 3.4) / 6;
}

const OBSERVATORY_WING_HEIGHT = 3.4;
const OBSERVATORY_BRIDGE = { x0: 1, x1: 7, z0: -35, z1: -26 };
const OBSERVATORY_PAD = { cx: 4, cz: -44, hx: 14.0, hz: 11.0, corner: 4.0 };
const OBSERVATORY_PLINTH = { x: 4, z: -43.2, radius: 2.15, height: 0.32 };

// Mirrors HABITAT_SUN_DIR = normalize(-0.977, 0.094, 0.191) from habitatVista.ts
const sunRaw = [-0.977, 0.094, 0.191];
const sunLen = Math.hypot(...sunRaw);
const sunDirThree = sunRaw.map((v) => +(v / sunLen).toFixed(6));

const beds = [
  { x: -9, z: 2, rx: 1.8, rz: 2.1 },
  { x: -5, z: -6, rx: 2.1, rz: 2.4 },
  { x: 10, z: 2, rx: 1.5, rz: 1.8 },
  { x: -1, z: -16, rx: 1.7, rz: 1.5 },
  { x: -12, z: -12, rx: 1.7, rz: 1.7 },
  { x: 12, z: -12, rx: 1.6, rz: 1.5 },
  { x: 5.5, z: 8, rx: 1.4, rz: 1.8 },
  { x: -10.5, z: -10.7, rx: 2.5, rz: 0.7, groundcover: true },
  { x: -1.5, z: -10.7, rx: 3.0, rz: 0.7, groundcover: true },
  { x: 10.6, z: -10.7, rx: 2.3, rz: 0.7, groundcover: true },
  { x: -2, z: -13.3, rx: 2.8, rz: 0.65, groundcover: true },
  { x: OBSERVATORY_PAD.cx - 10, z: OBSERVATORY_PAD.cz - 0.5, rx: 2.3, rz: 3.0, groundcover: true },
  { x: OBSERVATORY_PAD.cx + 10, z: OBSERVATORY_PAD.cz - 1, rx: 2.3, rz: 3.0, groundcover: true },
  { x: OBSERVATORY_PAD.cx, z: OBSERVATORY_PAD.cz - 8, rx: 5.5, rz: 1.4, groundcover: true },
].map((b) => ({ ...b, y: +habitatHeight(b.z).toFixed(4) }));

const stations = [
  { id: 'librarian', x: -10, z: -19 },
  { id: 'reader', x: -6, z: -17 },
  { id: 'watcher', x: 11, z: -23 },
  { id: 'steward', x: 10, z: -17 },
  { id: 'strix', x: 12, z: -3 },
  { id: 'financier', x: -11, z: -3 },
  { id: 'forecaster', x: 3, z: -24 },
  { id: 'council', x: -1, z: -19 },
  { id: 'polybot', x: 11, z: 7 },
  { id: 'picker', x: -10, z: 8 },
  { id: 'growth_measurement', x: 10, z: -8 },
].map((s) => ({ ...s, y: +habitatHeight(s.z).toFixed(4) }));

// Major canopy trees (matches habitatLayout.ts) for realistic dappled sky/sun occlusion.
const canopies = [
  [-7.8, 5.8, 1.6],
  [7.7, 10, 1.5],
  [-13, 11, 1.4],
  [-14, 2, 1.5],
  [-14, -10, 1.6],
  [-14, -24, 1.65],
  [-5, -25, 1.55],
  [8, -26, 1.45],
  [14, -12, 1.4],
  [14, 0, 1.3],
  [0, -12, 1.2],
  [OBSERVATORY_PAD.cx - 10, OBSERVATORY_PAD.cz - 0.7, 1.1],
  [OBSERVATORY_PAD.cx + 10, OBSERVATORY_PAD.cz - 0.7, 1.1],
].map(([x, z, scale]) => ({ x, y: +habitatHeight(z).toFixed(4), z, scale }));

// Night point lights mirrored from HabitatScene.tsx HabitatLighting + bollard path lights.
const nightLights = [
  { name: 'observatory_fill', position: [4, 7, -43], color: [0.765, 0.863, 0.914], energy: 90, radius: 1.2 },
  { name: 'commons_table_lantern', position: [-3, 2.7, 3], color: [1.0, 0.702, 0.361], energy: 185, radius: 0.45 },
  { name: 'agora_cyan_globe', position: [-0.9, 1.55, -5.15], color: [0.318, 0.937, 0.910], energy: 75, radius: 0.35 },
  { name: 'archive_lantern', position: [-10, 5.6, -19], color: [1.0, 0.812, 0.592], energy: 165, radius: 0.6 },
  { name: 'workshop_lantern', position: [10, 5.7, -19], color: [1.0, 0.831, 0.631], energy: 165, radius: 0.6 },
  // Low path bollards from HabitatArchitecture.tsx
  ...[-5.2, 8.1].flatMap((x) =>
    [-13, -7, 1, 9].map((z) => ({
      name: `bollard_${x}_${z}`,
      position: [x, +(habitatHeight(z) + 0.52).toFixed(3), z],
      color: [1.0, 0.77, 0.43],
      energy: 24,
      radius: 0.12,
    })),
  ),
];

const spec = {
  schema: 'permagent.forum.habitat-bake-scene.v1',
  coordinateConvention: 'three_y_up_meters',
  bounds: { minX: -20, maxX: 22, minZ: -58, maxZ: 20 },
  sunDirThree,
  mainTerrace: { minX: -16, maxX: 16, minZ: -28, maxZ: 16, corner: 4.0, rampStartZ: -8, rampEndZ: -14, upperY: 3.4 },
  observatoryWing: {
    height: OBSERVATORY_WING_HEIGHT,
    bridge: OBSERVATORY_BRIDGE,
    pad: OBSERVATORY_PAD,
    plinth: OBSERVATORY_PLINTH,
    benches: [
      { x: OBSERVATORY_PAD.cx - 6, z: OBSERVATORY_PAD.cz - 4.8 },
      { x: OBSERVATORY_PAD.cx + 6, z: OBSERVATORY_PAD.cz - 4.8 },
    ],
  },
  greatArch: { z: -12, radiusX: 12.5, radiusY: 11.0, baseY: 0.8, thickness: 1.65 },
  arrivalArbor: { xMin: -7.5, xMax: -0.7, zMin: 1.0, zMax: 6.6, height: 3.7 },
  archivePavilion: { center: [-10, 5.0, -19.4], size: [8.6, 3.8, 7.9], roofY: 7.1 },
  workshopPavilion: { center: [10.5, 5.1, -19.0], size: [7.7, 3.4, 6.8], roofY: 6.85 },
  observatoryDome: { center: [3, 5.6, -24], radius: 3.8 },
  commonsTable: { position: [-3, 0, 3], radius: 1.35, height: 0.99 },
  waterCourt: {
    lower: { center: [4, 0.05, -2], size: [4.2, 0.3, 6.25] },
    upper: { center: [4, 0.61, -8], size: [3.6, 1.22, 3.4] },
    bridge: { x0: 1.16, x1: 6.84, z: -2.2, width: 2.0, peakY: 0.45 },
  },
  beds,
  stations,
  canopies,
  nightLights,
};

mkdirSync(dirname(outPath), { recursive: true });
writeFileSync(outPath, JSON.stringify(spec, null, 2) + '\n');
console.log(`Exported Habitat bake scene spec -> ${outPath} (${beds.length} beds, ${stations.length} stations, ${canopies.length} canopies, ${nightLights.length} night lights)`);
