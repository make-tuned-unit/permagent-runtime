import { useEffect } from 'react';
import { useThree } from '@react-three/fiber';
import type { Camera, Scene, WebGLRenderer } from 'three';
import { ShadowDirtyTracker } from './shadowGovernor';

/** After this many consecutive renders of the scene from an unrecognised camera with no recognised
 * main render in between, the governor treats them as the main render (fail towards refreshing). */
export const UNRECOGNISED_RENDER_LIMIT = 30;

const active = new Set<ShadowDirtyTracker>();
/** Force the next main render to refresh the sun shadow map (for code that changes casters out of band). */
export function invalidateShadows() { active.forEach(tracker => tracker.mark()); }

/**
 * Turns the renderer's automatic shadow update off and re-enables it, per main
 * render, only when ShadowDirtyTracker says the map can have changed. The wrapper
 * only ever sets `needsUpdate`, never clears it. Renders that are not the main
 * scene/camera pair (reflections, probes) reuse the cached map. If the main
 * render is never recognised the map would stay FROZEN, so after
 * UNRECOGNISED_RENDER_LIMIT renders of the scene from other cameras they are
 * treated as the main render. `gl.shadowMap` is read at call time everywhere:
 * three builds a NEW WebGLShadowMap when the context is restored.
 */
export function installShadowGovernor(gl: WebGLRenderer, scene: Scene, camera: Camera, now: () => number = () => performance.now()): () => void {
  const tracker = new ShadowDirtyTracker(), render = gl.render, previousAuto = gl.shadowMap.autoUpdate;
  let governed = gl.shadowMap, stray = 0, released = false;
  const adopt = () => { if (gl.shadowMap !== governed) { governed = gl.shadowMap; tracker.mark(); } governed.autoUpdate = false; };
  adopt(); active.add(tracker);
  const wrapper = function (target: Parameters<typeof render>[0], viewpoint: Parameters<typeof render>[1]) {
    if (released) return render.call(gl, target, viewpoint);
    adopt();
    if (target === scene) {
      if (viewpoint === camera) stray = 0;
      else stray++;
      if (viewpoint === camera || stray >= UNRECOGNISED_RENDER_LIMIT) { if (tracker.update(scene, now())) gl.shadowMap.needsUpdate = true; }
    }
    return render.call(gl, target, viewpoint);
  } as typeof render;
  gl.render = wrapper;
  const canvas = gl.domElement, restored = () => { adopt(); };
  canvas.addEventListener('webglcontextrestored', restored);
  return () => {
    canvas.removeEventListener('webglcontextrestored', restored);
    active.delete(tracker);
    // Another wrapper (the program gate) may sit on top of this one: only unwrap when this is still the outermost,
    // otherwise leave it in the chain as a pass-through.
    released = true;
    if (gl.render === wrapper) gl.render = render;
    gl.shadowMap.autoUpdate = previousAuto; gl.shadowMap.needsUpdate = true;
  };
}

export function ShadowGovernor() {
  const gl = useThree(s => s.gl), scene = useThree(s => s.scene), camera = useThree(s => s.camera);
  useEffect(() => installShadowGovernor(gl, scene, camera), [gl, scene, camera]);
  return null;
}
