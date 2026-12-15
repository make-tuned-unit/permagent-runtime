import { useEffect, useMemo } from 'react';
import { BackSide, DoubleSide } from 'three';
import { useFrame } from '@react-three/fiber';
import { getReduceMotion } from '../../../styles/tokens';
import { HABITAT_SUN_DIR } from './habitatVista';
import { marineField, weatherFragment, weatherVertex } from './marineField';
import { gullGeometry, gullVertex, gullFragment } from './skyFlock';
import { seaFragment, seaGeometry, seaVertex } from './gardenSea';
import { advanceWaterTime } from './habitatWaterFlow';

export function MarineWeather({ day }: { day: boolean }) {
  const flock = useMemo(gullGeometry, []);
  const surface = useMemo(seaGeometry, []);
  const field = useMemo(marineField, []);
  const seconds = useMemo(() => ({ value: 0 }), []);
  const uniforms = useMemo(() => ({
    wind: { value: field }, sun: { value: HABITAT_SUN_DIR },
    night: { value: Number(!day) }, seconds,
  }), [field, day, seconds]);
  useFrame((_, dt) => {
    seconds.value = advanceWaterTime(seconds.value, dt, getReduceMotion());
  });
  useEffect(() => () => { surface.dispose(); field.dispose(); flock.dispose(); }, [surface, field, flock]);
  return <>
    <mesh name="Gliding seabirds" geometry={flock} raycast={() => {}}>
      <shaderMaterial vertexColors side={DoubleSide} uniforms={uniforms} vertexShader={gullVertex} fragmentShader={gullFragment}/>
    </mesh>
    <mesh name="Wind over the archipelago" frustumCulled={false} renderOrder={-900} raycast={() => {}}>
      <sphereGeometry args={[670, 48, 32]}/>
      <shaderMaterial side={BackSide} fog={false} depthWrite={false} transparent toneMapped={false}
        uniforms={uniforms} vertexShader={weatherVertex} fragmentShader={weatherFragment}/>
    </mesh>
    <mesh name="Tidal shelf" geometry={surface} renderOrder={-930} raycast={() => {}}>
      <shaderMaterial transparent uniforms={uniforms} vertexShader={seaVertex} fragmentShader={seaFragment}/>
    </mesh>
  </>;
}
