import { ForumBuildScope } from './ForumBuildScope';
import { useForumBuild } from './useForumBuild';
import { useEffect } from 'react';
import { useFrame } from '@react-three/fiber';
import { CatmullRomCurve3, Color, Group, Mesh, TubeGeometry, Vector3 } from 'three';
import { HABITAT_BEDS, HABITAT_DECOR, habitatHeight } from './habitatLayout';
import { WATER_COURT } from './habitatWaterFlow';
import { useForumReducedMotion } from './useForumReducedMotion';
import { useForumActivity } from './ForumActivity';
import { BotanicalBatches, botanicalMaterial, foldedLeaf, gardenWeather, hibiscus } from './habitatBotany';
import { DetailBuilder, finishDetails, material as makeMaterial } from './habitatGeometry';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { worldMark } from './worldMarks';

/** Readable forms kept explicit so a future placement edit cannot silently
 * collapse the garden into one repeated crown silhouette. */
export const HABITAT_PLANT_FORMS = ['canopy tree', 'broadleaf shrub', 'fern groundcover', 'climbing vine', 'flowering accent'] as const;

export const CLUMP_STEM_SEGMENTS = 5;
/** XZ batch edge (m): keeps each merged planting batch's bounds local enough to be culled. */
export const PLANTING_CELL=12;
/** Merge stems and planter details into larger cells than the dense leaves. */
export const PLANTING_DETAIL_CELL=24;
export const leafCell=(x:number,z:number)=>`${Math.floor(x/PLANTING_CELL)},${Math.floor(z/PLANTING_CELL)}`;

type PlantingProps = { night?: boolean; onReady?: () => void };
export function HabitatPlanting(props: PlantingProps) {
  return <GardenAssetBoundary onFailure={() => props.onReady?.()}>
    <GardenPlanting {...props}/>
  </GardenAssetBoundary>;
}

function GardenPlanting({ night = false, onReady }: PlantingProps) {
  const built = useForumBuild('buildHabitatPlanting', buildHabitatPlanting, [], disposeBuilt);
  const reduced = useForumReducedMotion();
  const active = useForumActivity();
  useFrame((_, delta) => {
    if (active) built?.weather.advance(delta, reduced, night);
  });
  useEffect(() => { if (built) { worldMark('planting'); onReady?.(); } }, [built, onReady]);
  return built ? <primitive object={built.group} dispose={null}/> : null;
}

function disposeBuilt(built: ReturnType<typeof buildHabitatPlanting> extends Generator<void, infer T> ? T : never) {
  finishDetails(built.group);
  built.materials.forEach(m => m.dispose());
}

export function* buildHabitatPlanting() {
  const scope = new ForumBuildScope();
  let completed = false;
  const material = (...args: Parameters<typeof makeMaterial>) => scope.own(makeMaterial(...args));
  try {
    let seed = 84319;
    const random = () => { seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0; return seed / 4294967296; };
    const weather = gardenWeather();
    const geometry = scope.own(foldedLeaf()), flower = scope.own(hibiscus());
    const leaf = scope.own(botanicalMaterial('leaf', weather));
    const petal = scope.own(botanicalMaterial('flower', weather));
    const leaves = new BotanicalBatches(), flowers = new BotanicalBatches();
    const details = scope.own(new DetailBuilder(PLANTING_DETAIL_CELL)), stem = material('#526837');
    const palette = [0x2b674c, 0x458258, 0x61904a, 0x829e43, 0x3a8068].map(rgb => new Color(rgb));
    const tint = new Color(), attachment = new Vector3();
    const addLeaf = (x: number, y: number, z: number, length: number, heading: number, tilt: number) => {
      const bank = (random() - .5) * .74;
      const width = length * (.64 + random() * .81);
      const hue = random(), shade = random(), light = random();
      const local = Math.sin(x * .78 + z * .46) * .5 + .5;
      tint.copy(palette[Math.floor(hue * palette.length)]).lerp(palette[local < .5 ? 0 : 2], .34);
      tint.multiplyScalar(.63 + shade * .39 + light * .27);
      leaves.add(leafCell(x, z), x, y, z, length, width, tilt, heading, bank, tint);
    };
    const addFlower = (x: number, y: number, z: number, radius: number, yaw: number, tilt: number) => {
      // Warm islands of colour: peach by the water and carmine among the vines.
      const warmth = .5 + .5 * Math.sin(x * .64 + z * 1.17 + y * 1.4);
      tint.setRGB(1.15, .36 + warmth * 1.28, .66 + warmth * .14);
      flowers.add(leafCell(x, z), x, y, z, radius, radius, tilt, yaw, .19 * Math.cos(yaw), tint);
    };
    const clump = (x: number, y: number, z: number, scale: number, blooms: boolean) => {
      for (let branch = 0; branch < 7; branch++) {
        const a = branch * 2.4 + random(), r = .18 + random() * .24, top = .5 + random() * .7;
        const tx = x + Math.cos(a) * r * scale, tz = z + Math.sin(a) * r * scale;
        const fy = y + top * scale;
        const curve = new CatmullRomCurve3([
          new Vector3(x, y, z), new Vector3(tx, y + top * .5 * scale, tz), new Vector3(tx, fy, tz),
        ]);
        details.add(new TubeGeometry(curve, CLUMP_STEM_SEGMENTS, .008 * scale, 6), [0, 0, 0], [1, 1, 1], stem);
        for (let j = 0; j < 6; j++) {
          curve.getPointAt(.15 + j * .15, attachment);
          for (const side of [-1, 1]) {
            const length = (.25 + random() * .19) * scale * (1.14 - .066 * j);
            addLeaf(attachment.x, attachment.y, attachment.z, length, a + side * 1.4 + j * .4, -1.15 - random() * .6 + .085 * j);
          }
        }
        if (blooms && branch % 2 === 0) {
          addFlower(tx, fy, tz, .105 + .033 * scale, a, .53 + .42 * Math.sin(3 * a));
        }
      }
    };
    for (const bed of HABITAT_BEDS) {
      const count = bed.groundcover ? 24 : 14;
      for (let i = 0; i < count; i++) {
        yield;
        const a = i * 2.39996, r = Math.sqrt((i + .3) / count) * .83;
        const soil = habitatHeight(bed.z) + .22 + .24 * Math.sqrt(1 - r * r);
        clump(bed.x + Math.cos(a) * bed.rx * r, soil - .032, bed.z + Math.sin(a) * bed.rz * r,
          (bed.groundcover ? .8 : .70) + random() * .45, i % 3 === 0);
      }
    }

    // Suspend four tapered copper baskets from the arbor's longitudinal slats.
    const copper = material('#be7945', .35, .68);
    const moss = material('#4a5f3a');
    const slatHeight = (x: number) => 3.6 + (1 - Math.abs(x + 4) / 4) * .25;
    for (const [x, z] of [[-5.8, 4.9], [-1, 4.9], [-5.8, 2], [-1, 2]]) {
      yield;
      const rim = 2.72;
      details.cylinder([x, rim - .09, z], .12, .18, copper, .224);
      details.ring([x, rim, z], .221, .012, copper);
      details.ring([x, rim - .15, z], .139, .008, copper);
      details.sphere([x, rim, z], [.211, .035, .211], moss);
      for (let leg = 0; leg < 3; leg++) {
        const a = leg * 2 * Math.PI / 3;
        details.tube([[x + Math.cos(a) * .22, rim, z + Math.sin(a) * .22], [x, slatHeight(x), z]], .006, copper, 3);
      }
      clump(x, rim, z, .82, true);
    }
    for (const side of [-1, 1]) {
      for (let i = 0; i < 24; i++) {
        yield;
        const z = 12 - i * 1.55;
        clump(side * (14.4 + random() * .5), habitatHeight(z), z, .8 + random() * .45, i % 4 === 0);
      }
    }

    // Each runner winds around an actual slat. Leaves radiate from the vine,
    // including along the underside seen when sitting at the commons table.
    for (let i = 0; i < 11; i++) {
      yield;
      const x = -7 + .6 * i;
      const points: [number, number, number][] = [];
      for (let j = 0; j < 48; j++) {
        const angle = j * .64 + i, z = 1.05 + j * .116;
        const px = x + .072 * Math.cos(angle), y = slatHeight(x) + .072 * Math.sin(angle);
        points.push([px, y, z]);
        addLeaf(px, y, z, .35 + random() * .2, angle + random(), -Math.PI / 2 + random() - .5);
      }
      details.tube(points, .012, stem, 48);
    }
    for (let i = 0; i < 18; i++) {
      yield;
      const x = i < 9 ? -7 : -1, z = 1.2 + (i % 9) * .60, drop = .7 + random() * .89;
      const points: [number, number, number][] = [];
      for (let j = 0; j <= 12; j++) {
        const t = j / 12, px = x + Math.sin(t * 4 + i) * .14 * t;
        const pz = z + Math.sin(t * 3 + i) * .09 * t, y = slatHeight(x) - drop * t;
        points.push([px, y, pz]);
        if (j > 1) for (const side of [-1, 1]) {
          addLeaf(px, y, pz, (.19 + random() * .1) * (1 - t * .35), i + side * 1.3, 1.36 + random() * .68);
        }
      }
      details.tube(points, .007, stem);
      for (const j of i % 3 === 1 ? [6, 10, 12] : [8]) {
        const [px, py, pz] = points[j];
        addFlower(px, py, pz, .085 + j * .003, i * 2.4 + j * .2, 1.88 + .15 * Math.sin(i));
      }
    }

    // Low flowering banks and trailing foliage on the bronze terrace rails.
    for (const [x, z, scale] of [[-14.2, 6, .9], [-14.4, 0, .85], [-14.1, -8, .95], [14.2, 4, .88],
      [14.3, -2, .92], [14.1, -10, .86], [-6, -26, .78], [6, -26, .82]]) {
      for (let i = 0; i < 14; i++) {
        yield;
        const a = i * 2.4 + random(), r = .22 + random() * .28;
        const px = x + Math.cos(a) * r, pz = z + Math.sin(a) * r * scale;
        clump(px, habitatHeight(pz), pz, .55 + random() * .25, i % 2 === 0);
      }
      details.sphere([x, habitatHeight(z) + .04, z], [.55 * scale, .08, .48 * scale], moss);
    }
    for (let i = 0; i < 12; i++) {
      yield;
      const side = i % 2 === 0 ? -1 : 1, x = side * 15.7, z = -4 - i * 1.72;
      const top = habitatHeight(z) + .96, drop = .55 + random() * .32;
      const points: [number, number, number][] = [[x, top, z]];
      for (let j = 1; j <= 8; j++) {
        const t = j / 8, px = x + Math.sin(t * 5 + i) * .09, pz = z + Math.sin(t * 2.5) * .06;
        const y = top - drop * t;
        points.push([px, y, pz]);
        if (j > 2) addLeaf(px, y, pz, .14 + random() * .07, i + t, 1.55 + random() * .5);
      }
      details.tube(points, .006, stem);
    }
    // The station planters already have solid footprints. Keep these new
    // shoots rooted inside their rims, clear of desk surfaces and routes.
    for (const pot of HABITAT_DECOR) {
      if (pot.asset !== 'planter') continue;
      yield;
      const [x, y, z] = pot.position;
      clump(x, y + .55 * pot.scale, z, .66 * pot.scale, true);
    }
    // Small flowering rosettes in the far corners of the lower court.
    // The central reflecting surface and the impact zone stay open.
    const [cx, waterY] = WATER_COURT.lower.center;
    for (const [x, z] of [[cx - 1.39, .42], [cx + 1.39, -.07]]) {
      yield;
      for (let i = 0; i < 3; i++) {
        const a = i * 2.4;
        const px = x + Math.cos(a) * .19, pz = z + Math.sin(a) * .22;
        for (let j = 0; j < 8; j++) addLeaf(px, waterY + .015, pz, .21 + random() * .067, j * .785 + a, -1.34);
        const fy = waterY + .12 + .036 * i;
        details.tube([[px, WATER_COURT.beds.lower.topY, pz], [px, fy, pz]], .008, stem, 3);
        addFlower(px, fy, pz, .125, a, .09);
        addFlower(px, fy + .013, pz, .078, a + .63, .17);
      }
    }
    const group = new Group();
    group.name = 'Five-form planted habitat';
    group.userData.readableForms = [...HABITAT_PLANT_FORMS];
    for (const batch of [leaves.meshes(geometry, leaf), flowers.meshes(flower, petal)]) {
      for (const mesh of batch) {
        group.add(scope.own(mesh));
        yield;
      }
    }
    const stems = yield* details.finishSteps('Garden stems, vines and flowering accents');
    scope.defer(() => finishDetails(stems));
    stems.traverse(o => { if (o instanceof Mesh) o.castShadow = false; });
    group.add(stems);
    completed = true;
    return { group, geometry, flower, weather, materials: [leaf, stem, petal, moss, copper] };
  } finally {
    if (!completed) scope.dispose();
  }
}
