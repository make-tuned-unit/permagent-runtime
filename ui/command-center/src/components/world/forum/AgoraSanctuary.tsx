import { useEffect, useMemo } from 'react';
import { useFrame } from '@react-three/fiber';
import { AdditiveBlending, BackSide, DoubleSide } from 'three';
import { getReduceMotion } from '../../../styles/tokens';
import { advanceWaterTime } from './habitatWaterFlow';
import { buildAgoraGallery, buildAgoraLights, buildAgoraSanctuary } from './agoraSanctuaryGeometry';
import { sanctuaryLightFragment, sanctuaryLightVertex, sanctuarySky, sanctuaryStone, sanctuaryVertex } from './agoraSanctuaryShaders';

const ignorePointer = () => {};

/** Visual shell only. Collision stays on the original chamber, and all
 * network status and actual occupancy remain the responsibility of MeshAgora. */
export function AgoraSanctuary() {
  const court = useMemo(buildAgoraSanctuary, []);
  const gallery = useMemo(buildAgoraGallery, []);
  const lights = useMemo(() => buildAgoraLights(court), [court]);
  const uniforms = useMemo(() => ({ seconds: { value: 0 }, pixels: { value: 1 } }), []);
  useFrame(({size,viewport},dt) => {
    uniforms.pixels.value = size.height * viewport.dpr;
    uniforms.seconds.value = advanceWaterTime(uniforms.seconds.value,dt,getReduceMotion());
  });
  useEffect(() => () => { court.dispose(); gallery.dispose(); lights.dispose(); }, [court, gallery, lights]);
  return <>
    <mesh name="Twilight sea and stars" renderOrder={-950} raycast={ignorePointer}>
      <sphereGeometry args={[240,32,20]}/>
      <shaderMaterial side={BackSide} depthWrite={false} uniforms={uniforms}
        vertexShader={sanctuaryVertex} fragmentShader={sanctuarySky}/>
    </mesh>
    <points name="Lamplight and drifting dust" geometry={lights} raycast={ignorePointer}>
      <shaderMaterial transparent depthWrite={false} blending={AdditiveBlending}
        uniforms={uniforms} vertexShader={sanctuaryLightVertex} fragmentShader={sanctuaryLightFragment}/>
    </points>
    <mesh name="Gallery gardens, silk and distant headlands" geometry={gallery} raycast={ignorePointer}>
      <shaderMaterial side={DoubleSide} uniforms={uniforms}
        vertexShader={sanctuaryVertex} fragmentShader={sanctuaryStone}/>
    </mesh>
    <mesh name="Agora cloister and inlaid court" geometry={court} raycast={ignorePointer}>
      <shaderMaterial side={DoubleSide} uniforms={uniforms}
        vertexShader={sanctuaryVertex} fragmentShader={sanctuaryStone}/>
    </mesh>
  </>;
}
