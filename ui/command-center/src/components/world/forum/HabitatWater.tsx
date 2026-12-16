import { useEffect, useMemo, useRef } from 'react';
import { useFrame } from '@react-three/fiber';
import { BufferGeometry, Float32BufferAttribute, type Group } from 'three';
import { getReduceMotion } from '../../../styles/tokens';
import {
  WATER_COURT,
  advanceWaterTime,
  cascadeVertex,
} from './habitatWaterFlow';
import { CascadeSpray } from './CascadeSpray';
import { cascadeMaterial } from './cascadeMaterial';
import { useForumActivity } from './ForumActivity';
import { createGardenReflections } from './habitatReflections';
import { createHabitatWaterMaterial } from './habitatWaterMaterial';

function cascadeGeometry() {
  const { rows, cols } = WATER_COURT.cascade;
  const positions: number[] = [];
  const uvs: number[] = [];
  const indices: number[] = [];
  for (let row = 0; row <= rows; row++) {
    for (let col = 0; col <= cols; col++) {
      const u = col / cols;
      const v = row / rows;
      const p = cascadeVertex(u, v);
      positions.push(p.x, p.y, p.z);
      uvs.push(u, 1 - v);
      if (row < rows && col < cols) {
        const i = row * (cols + 1) + col;
        indices.push(i, i + cols + 1, i + 1, i + 1, i + cols + 1, i + cols + 2);
      }
    }
  }
  const geometry = new BufferGeometry();
  geometry.setAttribute('position', new Float32BufferAttribute(positions, 3));
  geometry.setAttribute('uv', new Float32BufferAttribute(uvs, 2));
  geometry.setIndex(indices);
  geometry.computeVertexNormals();
  return geometry;
}

export function HabitatWater({ night = false }: { night?: boolean }) {
  const time = useRef({ value: 0 });
  const active = useForumActivity(), surfaces = useRef<Group>(null);
  const reflections = useMemo(createGardenReflections, []);
  const built = useMemo(() => ({
    water: createHabitatWaterMaterial(time.current, night, reflections.lower),
    basin: createHabitatWaterMaterial(time.current, night, reflections.upper),
    cascade: cascadeGeometry(),
    flow: cascadeMaterial(time.current, night),
  }), [night, reflections]);
  useFrame(({ gl, scene, camera }, dt) => {
    if (!active) return;
    time.current.value = advanceWaterTime(time.current.value, dt, getReduceMotion());
    if (surfaces.current) reflections.update(gl, scene, camera, surfaces.current, dt);
  });
  useEffect(() => () => reflections.dispose(), [reflections]);
  useEffect(() => () => {
    built.water.dispose();
    built.basin.dispose();
    built.flow.dispose();
    built.cascade.dispose();
  }, [built]);
  const { upper, lower, rill } = WATER_COURT;
  return (
    <group name="Continuous garden cascade">
      <group ref={surfaces}>
        <mesh position={[...lower.center]} rotation-x={-Math.PI / 2} material={built.water}>
          <planeGeometry args={[...lower.sizeXZ]} />
        </mesh>
        <mesh position={[...upper.center]} rotation-x={-Math.PI / 2} material={built.basin}>
          <planeGeometry args={[...upper.sizeXZ]} />
        </mesh>
        <mesh position={[...rill.center]} rotation-x={-Math.PI / 2} material={built.water}>
          <planeGeometry args={[...rill.sizeXZ]} />
        </mesh>
      </group>
      <mesh geometry={built.cascade} material={built.flow} renderOrder={2} />
      <CascadeSpray time={time.current} night={night}/>
    </group>
  );
}
