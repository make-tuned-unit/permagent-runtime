import { describe, expect, it } from 'vitest';
import { Mesh, Vector3 } from 'three';
import { OBSERVATORY_BRIDGE, OBSERVATORY_PLINTH, OBSERVATORY_WING_HEIGHT } from './habitatObservatoryWing';
import { HABITAT_DECOR, HABITAT_START, HABITAT_STATIONS, decorSolidSize, habitatCollisionSource, habitatElevation, habitatWalkable, type Point3 } from './habitatLayout';
import { GARDEN_GATE, gardenGateApproach } from './meshPortal';
import { clearHabitatSegment, findHabitatPath } from './habitatMotion';
import { filletRoute } from './agentStride';
import { attemptWalk, registerForumCollision } from './walkCollision';

function disposeSource(source: ReturnType<typeof habitatCollisionSource>) {
  const materials = new Set<{ dispose: () => void }>();
  source.traverse(object => { if (object instanceof Mesh) { object.geometry.dispose(); (Array.isArray(object.material) ? object.material : [object.material]).forEach(material => materials.add(material)); } });
  materials.forEach(material => material.dispose());
}

function walkRoute(start: Point3, target: Point3) {
  const raw = findHabitatPath(start, target);
  expect(raw, `route to ${target}`).not.toBeNull();
  // The agents walk the FILLETED route (arcs, one-sided swings), so that is what must clear the colliders.
  const path = filletRoute(start, raw!, (a, b) => clearHabitatSegment(a, b), habitatElevation).path;
  const feet = new Vector3(...start);
  for (const point of path) {
    let steps = 0; const maxSteps = Math.ceil(Math.hypot(feet.x - point[0], feet.z - point[2]) / .1) + 10;
    while (Math.hypot(feet.x - point[0], feet.z - point[2]) > .025) {
      if (++steps > maxSteps) throw new Error(`No progress from ${start} toward ${point}`);
      const dx = point[0] - feet.x, dz = point[2] - feet.z, distance = Math.hypot(dx, dz), step = Math.min(.1, distance);
      if (!attemptWalk(feet, dx / distance * step, dz / distance * step)) {
        throw new Error(`Obstruction from ${start} to ${target} at ${feet.toArray()} toward ${point}`);
      }
    }
  }
  expect(Math.hypot(feet.x - target[0], feet.z - target[2])).toBeLessThan(.08);
}

function accessPoint(p: (typeof HABITAT_DECOR)[number]): Point3 | null {
  const size = decorSolidSize(p), clearance = Math.max(size[0], size[2]) / 2 + .9;
  const candidates: Point3[] = [];
  for (let ring = 0; ring < 6; ring++) for (let index = 0; index < 24; index++) { const angle = index * Math.PI / 12; const radius = clearance + ring * .6; const x = p.position[0] + Math.cos(angle) * radius, z = p.position[2] + Math.sin(angle) * radius; candidates.push([x, habitatElevation(x, z), z]); }
  return candidates.find(candidate => habitatWalkable(candidate[0], candidate[2]) && findHabitatPath(HABITAT_START, candidate) !== null && findHabitatPath(candidate, HABITAT_START) !== null) ?? null;
}

describe('complete compact habitat traversal', () => {
  it('walks every station, both bridge ends, the observatory court, and every bench/planter/tree access point in both directions', () => {
    const source = habitatCollisionSource(), release = registerForumCollision(source);
    try {
      const access = HABITAT_DECOR.filter(p => ['bench', 'planter', 'canopy'].includes(p.asset)).map(accessPoint);
      expect(access.every(Boolean), `every solid decor has a walkable approach; missing ${HABITAT_DECOR.filter(p => ['bench', 'planter', 'canopy'].includes(p.asset)).map((p, i) => access[i] ? null : `${p.asset}@${p.position.join(',')}`).filter(Boolean).join(' | ')}`).toBe(true);
      const destinations: Point3[] = [
        ...HABITAT_STATIONS.map(station => station.position),
        gardenGateApproach(), [GARDEN_GATE.x,0,GARDEN_GATE.z-.6],
        [4, OBSERVATORY_WING_HEIGHT, OBSERVATORY_BRIDGE.z1 - .7],
        [4, OBSERVATORY_WING_HEIGHT, OBSERVATORY_BRIDGE.z0 + .7],
        [OBSERVATORY_PLINTH.x + 3.4, OBSERVATORY_WING_HEIGHT, OBSERVATORY_PLINTH.z],
        ...access.filter((point): point is Point3 => point !== null),
      ];
      for (const destination of destinations) {
        walkRoute(HABITAT_START, destination);
        walkRoute(destination, HABITAT_START);
      }
    } finally { release(); disposeSource(source); }
  }, 120000);
});

it('walks from arrival through the Agora threshold on the real terrace colliders', () => {
  const source=habitatCollisionSource(),release=registerForumCollision(source);
  try {
    const approach=gardenGateApproach();
    walkRoute(HABITAT_START,approach);
    const feet=new Vector3(...approach);
    while(feet.z > GARDEN_GATE.z-.5) expect(attemptWalk(feet,0,-.1)).toBe(true);
    expect(feet.y).toBeCloseTo(0,1);
    const post=new Vector3(GARDEN_GATE.x+GARDEN_GATE.postX,0,GARDEN_GATE.z+1.6);
    for(let i=0;i<20;i++)attemptWalk(post,0,-.1);
    expect(post.z).toBeGreaterThan(GARDEN_GATE.z+GARDEN_GATE.postDepth/2);
  } finally {release();disposeSource(source);}
});
