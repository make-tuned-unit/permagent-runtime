import { useEffect, useMemo } from 'react';
import { useFrame } from '@react-three/fiber';
import { BufferGeometry, Color, Float32BufferAttribute, InstancedMesh, Object3D } from 'three';
import { PLANT_BASE_Y, type GardenDecorPlacement } from './gardenLayout';
import { botanicalMaterial, gardenWeather } from './habitatBotany';
import { useForumActivity } from './ForumActivity';
import { useForumReducedMotion } from './useForumReducedMotion';

/** A tapered, arching rachis with five paired leaflets and a terminal blade.
 * 12 stem triangles + 30 lateral + 6 terminal, matching the old masked mesh. */
export function fernFrond() {
  const positions: number[] = [], uvs: number[] = [], indices: number[] = [], colours: number[] = [];
  const vertex = (x: number, t: number, lift: number, brightness: number) => {
    positions.push(x, .88 * t - .39 * t * t * t + lift, .57 * t * t);
    // The shared wind shader reads distance along the frond from uv.y.
    uvs.push(.5 + x * 2.4, t);
    colours.push(brightness * (.79 + t * .45), brightness, brightness * (1 - .28 * t));
    return positions.length / 3 - 1;
  };
  const step = .125;
  for (let row = 0; row <= 6; row++) {
    const t = row * step, width = .0085 - .005 * t;
    const k = vertex(-width, t, 0, .72 + .47 * t);
    vertex(width, t, 0, .72 + .47 * t);
    if (row) indices.push(k - 2, k - 1, k, k, k - 1, k + 1);
  }
  const reach = [.153, .189, .175, .148, .108];
  reach.forEach((length, i) => {
    const row = i + 1, t = row * step;
    for (const side of [-1, 1]) {
      const root = row * 2 + (side > 0 ? 1 : 0);
      const span = side * length * (1 + .042 * Math.sin(i * 2 + side));
      const heel = vertex(span * .49, t + .021, -.027, .55 + .055 * i);
      const tip = vertex(span, t + .14 + .015 * i, -.057 + .011 * side, .95 + .056 * i);
      const lip = vertex(span * .51, t + .145, .012, .83 + .048 * i);
      const fan = [root, heel, tip, root, tip, lip, root, lip, root + 2];
      indices.push(...(side > 0 ? fan : fan.reverse()));
    }
  });
  const middle = vertex(0, .875, .024, 1.26);
  const crown = [
    12, 13,
    vertex(.049, .874, -.013, 1.02), vertex(.018, .962, -.009, 1.24),
    vertex(.008, 1, -.018, 1.34), vertex(-.058, .863, -.022, .88),
  ];
  crown.forEach((v, i) => indices.push(middle, v, crown[(i + 1) % crown.length]));

  const geometry = new BufferGeometry();
  geometry.name = 'Fern • pinnate frond';
  geometry.setAttribute('position', new Float32BufferAttribute(positions, 3));
  geometry.setAttribute('uv', new Float32BufferAttribute(uvs, 2));
  geometry.setAttribute('color', new Float32BufferAttribute(colours, 3));
  geometry.setIndex(indices);
  geometry.computeVertexNormals();
  return geometry;
}

export function buildGardenFerns(placements: readonly GardenDecorPlacement[]) {
  const geometry = fernFrond(), weather = gardenWeather();
  const material = botanicalMaterial('leaf', weather);
  const mesh = new InstancedMesh(geometry, material, placements.length * 15);
  const pose = new Object3D(), tint = new Color();
  mesh.name = 'Layered fern fronds';
  mesh.receiveShadow = true;
  mesh.castShadow = false;
  placements.forEach((p, i) => {
    const base = p.supportY ?? p.position[1] + PLANT_BASE_Y.fern * p.scale;
    for (let j = 0; j < 15; j++) {
      const inner = j >= 10, heading = p.heading + j * 2.399963;
      const variation = .88 + ((i * 17 + j * 7) % 13) / 50;
      pose.position.set(p.position[0] + Math.sin(heading) * .025, base - .006, p.position[2] + Math.cos(heading) * .025);
      pose.rotation.set(inner ? -.35 : .06 * Math.cos(j), heading, .11 * Math.sin(j * 3.6), 'YXZ');
      pose.scale.setScalar(p.scale * variation * (inner ? .65 : 1.05));
      pose.updateMatrix();
      mesh.setMatrixAt(i * 15 + j, pose.matrix);
      tint.setHSL(inner ? .227 : .292 + .03 * Math.sin(i), .49, (inner ? .38 : .245) + .017 * ((i + j) % 5));
      mesh.setColorAt(i * 15 + j, tint);
    }
  });
  mesh.computeBoundingSphere();
  mesh.computeBoundingBox();
  if (mesh.boundingSphere) mesh.boundingSphere.radius += .15;
  return { mesh, geometry, material, weather };
}

export function GardenFerns({ placements, night = false }: { placements: readonly GardenDecorPlacement[]; night?: boolean }) {
  const owned = useMemo(() => buildGardenFerns(placements), [placements]);
  const active = useForumActivity(), reduced = useForumReducedMotion();
  useFrame((_, delta) => { if (active) owned.weather.advance(delta, reduced, night); });
  useEffect(() => () => {
    // r3f overwrites `dispose` on a primitive with null, so release through the prototype.
    InstancedMesh.prototype.dispose.call(owned.mesh);
    owned.geometry.dispose();
    owned.material.dispose();
  }, [owned]);
  return <primitive object={owned.mesh} dispose={null}/>;
}
