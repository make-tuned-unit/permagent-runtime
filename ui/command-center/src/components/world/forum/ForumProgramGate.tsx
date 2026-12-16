import { useEffect } from 'react';
import { useThree } from '@react-three/fiber';
import type { WebGLRenderer } from 'three';

/** Stop holding frames after this long, so a program that never reports ready cannot freeze the first view. */
export const PROGRAM_GATE_MAX_MS = 15_000;
export const programGateStats = { skipped: 0, rendered: 0 };

type ProgramLike = { isReady?: () => boolean };
/** True when no program the renderer has created is still compiling. Reading it never blocks. */
export function programsReady(gl: Pick<WebGLRenderer, 'info'>): boolean {
  const programs = (gl.info as unknown as { programs?: ProgramLike[] | null }).programs;
  return !programs || programs.every(program => program.isReady?.() !== false);
}
export function supportsParallelCompile(gl: Pick<WebGLRenderer, 'extensions'>): boolean {
  try { return !!gl.extensions?.has?.('KHR_parallel_shader_compile'); } catch { return false; }
}

/**
 * While the loading cover is up, hold back each frame of the main scene until every shader program
 * for what is in it has finished compiling. three links a program the moment a material is first
 * seen and then blocks the page on its first draw; with a busy GPU that was one 1-4 s freeze per
 * batch of new materials. Queuing the links first (`compile`), then waiting on the non-blocking
 * completion status, lets the browser compile them in parallel with the page staying responsive.
 * Nothing is visible meanwhile (the cover is opaque), so nothing about the picture changes.
 */
export function ForumProgramGate({ active }: { active: boolean }) {
  const gl = useThree(state => state.gl);
  const scene = useThree(state => state.scene);
  useEffect(() => {
    if (!active || !supportsParallelCompile(gl)) return;
    const original = gl.render;
    const started = performance.now();
    gl.render = function gated(target, camera) {
      if (target !== scene || performance.now() - started > PROGRAM_GATE_MAX_MS) { original.call(gl, target, camera); return; }
      try { gl.compile(scene, camera); } catch { original.call(gl, target, camera); return; }
      if (!programsReady(gl)) { programGateStats.skipped++; return; }
      programGateStats.rendered++;
      original.call(gl, target, camera);
    };
    return () => { gl.render = original; };
  }, [active, gl, scene]);
  return null;
}
