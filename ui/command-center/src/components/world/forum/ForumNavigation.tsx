import { useEffect, useRef } from 'react';
import { useThree } from '@react-three/fiber';
import { OrbitControls } from '@react-three/drei';
import { getForumMotion } from './ForumInhabitants';
import { ForumDistrict } from './districts';
import { MESH_GATE, gateApproachPoint } from './meshPortal';
import { FORUM_VISTA, FORUM_BASE_FOV } from './vistaCamera';
import { agentFocusCamera } from './agentFocusCamera';
// The vertical field belongs to the pose, not to the canvas: the vista needs
// 72 degrees to hold the ridge and the NE spires at once (`vistaCamera.ts`),
// and every other district focus was framed for the 48 the canvas shipped
// with. Setting it per pose keeps both, instead of widening all of them.
function setField(camera: unknown, fov: number) {
  const lens = camera as { isPerspectiveCamera?: boolean; fov?: number; updateProjectionMatrix?: () => void };
  if (!lens?.isPerspectiveCamera || lens.fov === fov) return;
  lens.fov = fov;
  lens.updateProjectionMatrix?.();
}
export function ForumNavigation({ district, focusAgent }: { district: ForumDistrict; focusAgent: { id: string; revision: number } | null }) {
  const camera = useThree(s => s.camera);
  const controls = useRef<React.ComponentRef<typeof OrbitControls>>(null);
  useEffect(() => {
    // The Mesh gate is a threshold, not a place to look down on: stand back on
    // the spur at the approach point and look outward through the ring, which
    // is also where a walker is put down when they return from the Agora.
    if (district.id === 'mesh') {
      setField(camera, FORUM_BASE_FOV);
      const [ax,,az] = gateApproachPoint();
      camera.position.set(ax + 9.5, 9, az + 9.5);
      controls.current?.target.set(MESH_GATE.center[0], 2.4, MESH_GATE.center[2]);
      controls.current?.update();
      return;
    }
    // The commons is the world's front door, so its focus IS the default
    // vantage: the low, wide vista from the south overlook described in
    // `vistaCamera.ts`, not the steep orbit of the paving it used to be.
    if (district.id === 'commons') {
      setField(camera, FORUM_VISTA.fov);
      const [px,py,pz] = FORUM_VISTA.position;
      const [tx,ty,tz] = FORUM_VISTA.target;
      camera.position.set(px,py,pz);
      controls.current?.target.set(tx,ty,tz);
      controls.current?.update();
      return;
    }
    setField(camera, FORUM_BASE_FOV);
    const [x,y,z] = district.position;
    // Deliberate static camera transition: respects reduced motion and never
    // switches the user's input mode as a side effect of selecting a person.
    camera.position.set(x + 13, y + 12, z + 16);
    controls.current?.target.set(x,y+1,z);
    controls.current?.update();
  }, [camera,district]);
  useEffect(() => {
    if (!focusAgent) return;
    const person = getForumMotion(focusAgent.id);
    if (!person) return;
    // A person is a close portrait, not a vista: the wide vista field would
    // put them at the far end of a 55-degree horizontal frame.
    setField(camera, FORUM_BASE_FOV);
    const frame = agentFocusCamera([person.x, person.y, person.z], person.heading, 3.5, 1.2, Math.sqrt(74));
    camera.position.set(...frame.position);
    controls.current?.target.set(...frame.target);
    controls.current?.update();
  }, [camera, focusAgent]);
  return <OrbitControls ref={controls} makeDefault target={[0,1,0]} minDistance={5} maxDistance={420} maxPolarAngle={Math.PI/2.05} />;
}
