import { useMemo } from 'react';
import { useFrame } from '@react-three/fiber';
import { DoubleSide } from 'three';
import { getReduceMotion } from '../../../styles/tokens';
import { useForumBuild } from './useForumBuild';
import { HABITAT_SUN_DIR } from './habitatVista';
import { advanceWaterTime } from './habitatWaterFlow';
import { buildSkyIslands } from './skyIslandGeometry';
import { islandVertex, islandFragment, fallsVertex, fallsFragment } from './skyIslandShaders';

const ignorePointer = () => {};

export function SkyIslands({ appearance }: { appearance: 'day' | 'night' }) {
  const islands = useForumBuild('Floating island landmarks', buildSkyIslands, [],
    value => Object.values(value).forEach(geometry => geometry.dispose()));
  const seconds = useMemo(() => ({value: 0}), []);
  const uniforms = useMemo(() => ({
    sun: { value: HABITAT_SUN_DIR }, seconds, night: { value: Number(appearance === 'night') },
  }), [seconds, appearance]);
  useFrame((_, dt) => { seconds.value = advanceWaterTime(seconds.value, dt, getReduceMotion()); });
  if (!islands) return null;
  return <>
    {(['armillary', 'observatory'] as const).map(name =>
      <mesh key={name} name={name} geometry={islands[name]} raycast={ignorePointer}>
        <shaderMaterial vertexColors side={DoubleSide} uniforms={uniforms}
          vertexShader={islandVertex} fragmentShader={islandFragment}/>
      </mesh>
    )}
    <mesh name="High falls and spray" geometry={islands.falls} raycast={ignorePointer}>
      <shaderMaterial side={DoubleSide} transparent forceSinglePass depthWrite={false}
        uniforms={uniforms} vertexShader={fallsVertex} fragmentShader={fallsFragment}/>
    </mesh>
  </>;
}
