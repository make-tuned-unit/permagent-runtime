/** @vitest-environment jsdom */
import { describe, expect, it, vi } from 'vitest';
import { PerspectiveCamera, Scene } from 'three';
import { PROGRAM_GATE_MAX_MS, installProgramGate, programGateOf, programsReady, supportsParallelCompile } from './ForumProgramGate';
import { installShadowGovernor, invalidateShadows } from './ShadowGovernorEffect';

it('holds a frame while any program is still compiling and releases it when all are ready', () => {
  const programs = [{ isReady: () => true }, { isReady: () => false }];
  const gl = { info: { programs } } as never;
  expect(programsReady(gl)).toBe(false);
  programs[1] = { isReady: () => true };
  expect(programsReady(gl)).toBe(true);
});
it('never holds frames when the renderer cannot report program state', () => {
  expect(programsReady({ info: {} } as never)).toBe(true);
  expect(programsReady({ info: { programs: [{}] } } as never)).toBe(true);
  expect(supportsParallelCompile({ extensions: { has: () => false } } as never)).toBe(false);
  expect(supportsParallelCompile({ extensions: { has: (n: string) => n === 'KHR_parallel_shader_compile' } } as never)).toBe(true);
});

function fakeRenderer(programs: Array<{ isReady: () => boolean }>) {
  const drawn: Array<[unknown, unknown]> = [];
  const gl: any = {
    info: { programs },
    extensions: { has: (name: string) => name === 'KHR_parallel_shader_compile' },
    compile: vi.fn(),
    shadowMap: { autoUpdate: true, needsUpdate: false },
    domElement: document.createElement('canvas'),
    render(target: unknown, camera: unknown) { drawn.push([target, camera]); },
  };
  return { gl, drawn };
}
function setup() {
  const scene = new Scene(), camera = new PerspectiveCamera(), other = new PerspectiveCamera();
  const programs = [{ isReady: () => false }];
  const { gl, drawn } = fakeRenderer(programs);
  let clock = 0;
  const gate = installProgramGate(gl, () => clock);
  gate.scene = scene; gate.getCamera = () => camera;
  return { scene, camera, other, programs, gl, drawn, gate, tick: (ms: number) => { clock += ms; } };
}

describe('the program gate wrapper', () => {
  it('holds only main-scene draws from the main camera, only while active and compiling', () => {
    const { scene, camera, programs, gl, drawn, gate } = setup();
    gate.active = true; gate.activatedAt = 0;
    gl.render(scene, camera);
    expect(drawn).toHaveLength(0); expect(gate.skipped).toBe(1); expect(gate.mainDraws).toBe(0);
    expect(gl.compile).toHaveBeenCalledWith(scene, camera); // the links were queued
    programs[0] = { isReady: () => true };
    gl.render(scene, camera);
    expect(drawn).toHaveLength(1); expect(gate.mainDraws).toBe(1);
  });
  it('lets every other camera and every other scene straight through, so a bake never captures an empty scene', () => {
    const { scene, other, gl, drawn, gate } = setup();
    gate.active = true; gate.activatedAt = 0;
    gl.render(scene, other);
    gl.render(new Scene(), other);
    expect(drawn).toHaveLength(2);
    expect(gate.mainDraws).toBe(0); // and they are not counted as main draws
  });
  it('is a pure pass-through when inactive and stops holding after the cap', () => {
    const { scene, camera, gl, drawn, gate, tick } = setup();
    gl.render(scene, camera);
    expect(drawn).toHaveLength(1);
    gate.active = true; gate.activatedAt = 0;
    gl.render(scene, camera); expect(drawn).toHaveLength(1);
    tick(PROGRAM_GATE_MAX_MS + 1);
    gl.render(scene, camera); expect(drawn).toHaveLength(2);
  });
  it('is installed once per renderer', () => {
    const { gl, gate } = setup();
    expect(installProgramGate(gl)).toBe(gate);
    expect(programGateOf(gl)).toBe(gate);
  });
  it('coexists with the shadow governor whichever installs first and whichever is removed first', () => {
    for (const governorFirst of [true, false]) for (const removeGovernorFirst of [true, false]) {
      const scene = new Scene(), camera = new PerspectiveCamera();
      const { gl, drawn } = fakeRenderer([{ isReady: () => true }]);
      let remove = () => {};
      let gate!: ReturnType<typeof installProgramGate>;
      const installGate = () => { gate = installProgramGate(gl); gate.scene = scene; gate.getCamera = () => camera; };
      if (governorFirst) { remove = installShadowGovernor(gl, scene, camera); installGate(); } else { installGate(); remove = installShadowGovernor(gl, scene, camera); }
      expect(gl.shadowMap.autoUpdate).toBe(false);
      gate.active = true; gate.activatedAt = 0;
      gl.render(scene, camera);
      expect(drawn).toHaveLength(1);
      if (removeGovernorFirst) { remove(); gate.active = false; } else { gate.active = false; remove(); }
      // Removing either one never drops the other: the gate still counts, the governor has handed shadows back.
      expect(gl.shadowMap.autoUpdate).toBe(true);
      gl.render(scene, camera);
      expect(drawn).toHaveLength(2);
      expect(gate.mainDraws).toBe(2);
    }
  });
  it('keeps shadows updating after the reveal: the governor is not dropped when the gate lets go', () => {
    const scene = new Scene(), camera = new PerspectiveCamera();
    const { gl } = fakeRenderer([{ isReady: () => true }]);
    const remove = installShadowGovernor(gl, scene, camera);
    const gate = installProgramGate(gl); gate.scene = scene; gate.getCamera = () => camera;
    gate.active = true; gate.activatedAt = 0; gl.render(scene, camera);
    gate.active = false; // the reveal
    gl.shadowMap.needsUpdate = false;
    scene.updateMatrixWorld();
    gl.render(scene, camera);
    expect(gl.shadowMap.autoUpdate).toBe(false); // still governed (a frozen-shadow bug would have restored it, or never refreshed)
    remove();
  });

  it('the app order keeps shadows refreshing through reveal, day to night and entering and leaving the Agora', () => {
    // Stage 1 installs the gate, stage 2 the governor (outermost). A real invalidation must reach the shadow map every time.
    const scene = new Scene(), camera = new PerspectiveCamera();
    const { gl } = fakeRenderer([{ isReady: () => true }]);
    const gate = installProgramGate(gl, () => 0); gate.scene = scene; gate.getCamera = () => camera; gate.active = true; gate.activatedAt = 0;
    let remove = installShadowGovernor(gl, scene, camera);
    const refreshes = () => { gl.shadowMap.needsUpdate = false; invalidateShadows(); gl.render(scene, camera); return gl.shadowMap.needsUpdate; };
    gl.render(scene, camera);
    gate.active = false; // the reveal
    expect(refreshes()).toBe(true);
    expect(refreshes()).toBe(true); // and keeps refreshing (day to night does not reinstall anything)
    remove(); // the Agora is entered: the garden lighting unmounts
    expect(gl.shadowMap.autoUpdate).toBe(true);
    remove = installShadowGovernor(gl, scene, camera); // and left again
    expect(refreshes()).toBe(true);
    expect(gate.mainDraws).toBeGreaterThan(0);
    remove();
  });
});
