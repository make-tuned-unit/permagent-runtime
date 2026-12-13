import { useRef, type ReactNode } from 'react';
import { useFrame } from '@react-three/fiber';
import type { Group, Material, Mesh } from 'three';
import { useCommandCenter } from '../../../lib/store';
import { departureFrame, returnFrame } from '../../../lib/henryDeparture';

/** Wraps Henry so he floats off (and back) with voice presence. Transform and
 *  opacity only; idle costs nothing because the frame loop returns early. */
export function HenryPresence({ children }: { children: ReactNode }) {
  const ref = useRef<Group>(null);
  const dirty = useRef(false);
  useFrame(() => {
    const g = ref.current; if (!g) return;
    const { phase, direction, since, fadeOnly } = useCommandCenter.getState().voicePresence;
    if (phase === 'world_seated' && !dirty.current) return;
    const elapsed = Date.now() - since;
    const f = phase === 'departing' ? departureFrame(elapsed, direction, fadeOnly)
      : phase === 'away' ? departureFrame(1e6, direction, fadeOnly)
      : phase === 'returning' ? returnFrame(elapsed, direction, fadeOnly)
      : { x: 0, y: 0, scale: 1, opacity: 1 };
    g.position.set(f.x, f.y, 0); g.scale.setScalar(f.scale);
    g.visible = f.opacity > 0.001;
    g.traverse(o => {
      const m = (o as Mesh).material as Material | Material[] | undefined;
      if (!m) return;
      for (const mat of Array.isArray(m) ? m : [m]) { mat.transparent = f.opacity < 1; mat.opacity = f.opacity; }
    });
    dirty.current = phase !== 'world_seated';
  });
  return <group ref={ref}>{children}</group>;
}
