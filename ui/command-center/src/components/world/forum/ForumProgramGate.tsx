import { useEffect } from 'react';
import { useThree } from '@react-three/fiber';
import type { Camera, Object3D, WebGLRenderer } from 'three';

/** Stop holding frames after this long, so a program that never reports ready cannot freeze the first view. */
export const PROGRAM_GATE_MAX_MS = 15_000;

type ProgramLike = { isReady?: () => boolean };
/** True when no program the renderer has created is still compiling. Reading it never blocks. */
export function programsReady(gl: Pick<WebGLRenderer, 'info'>): boolean {
  const programs = (gl.info as unknown as { programs?: ProgramLike[] | null }).programs;
  return !programs || programs.every(program => program.isReady?.() !== false);
}
export function supportsParallelCompile(gl: Pick<WebGLRenderer, 'extensions'>): boolean {
  try { return !!gl.extensions?.has?.('KHR_parallel_shader_compile'); } catch { return false; }
}

export type ProgramGate = {
  /** Hold main-scene frames until the shader programs are compiled. Off = pure pass-through. */
  active: boolean;
  scene: Object3D | null;
  getCamera: () => Camera | null;
  /** Draws of the main scene from the main camera that really reached the renderer. */
  mainDraws: number;
  skipped: number;
  activatedAt: number;
  now: () => number;
};
const gates = new WeakMap<object, ProgramGate>();
export const programGateOf = (gl: object): ProgramGate | undefined => gates.get(gl);

/**
 * Wraps `gl.render` ONCE per renderer and never unwraps it: other code (the shadow governor) also wraps
 * `render`, and a stack of wrappers can only be taken apart safely by leaving them in place. When
 * inactive the wrapper is a pass-through that just counts main-scene draws.
 *
 * While active, a draw of the MAIN scene from the MAIN camera is held back until every program for what
 * is in the scene has finished compiling (queue the links with `compile`, then read the non-blocking
 * completion status). Every other render (probes, the environment bake, any other camera, post passes)
 * goes straight through, so nothing that captures the scene can bake an empty one.
 */
export function installProgramGate(gl: WebGLRenderer, now: () => number = () => performance.now()): ProgramGate {
  const existing = gates.get(gl);
  if (existing) return existing;
  const gate: ProgramGate = { active: false, scene: null, getCamera: () => null, mainDraws: 0, skipped: 0, activatedAt: 0, now };
  gates.set(gl, gate);
  const original = gl.render;
  gl.render = function gated(target, camera) {
    const main = target === gate.scene && camera === gate.getCamera();
    if (main && gate.active && gate.now() - gate.activatedAt <= PROGRAM_GATE_MAX_MS && supportsParallelCompile(gl)) {
      try { gl.compile(target as never, camera); } catch { /* draw normally; the stall is the old behaviour */ }
      if (!programsReady(gl)) { gate.skipped++; return; }
    }
    original.call(gl, target, camera);
    if (main) gate.mainDraws++;
  };
  return gate;
}

/** Mount inside the Canvas. `active` switches holding on; the wrapper itself stays installed. */
export function ForumProgramGate({ active }: { active: boolean }) {
  const gl = useThree(state => state.gl);
  const scene = useThree(state => state.scene);
  const get = useThree(state => state.get);
  useEffect(() => {
    const gate = installProgramGate(gl);
    gate.scene = scene; gate.getCamera = () => get().camera;
    return () => { if (gate.scene === scene) { gate.active = false; gate.scene = null; } };
  }, [gl, scene, get]);
  useEffect(() => {
    const gate = programGateOf(gl);
    if (!gate) return;
    if (active && !gate.active) gate.activatedAt = gate.now();
    gate.active = active;
  }, [gl, active, scene]);
  return null;
}
