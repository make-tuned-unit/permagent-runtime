import { describe, expect, it, vi } from 'vitest';
import { BoxGeometry, DirectionalLight, Group, Mesh, MeshStandardMaterial, PerspectiveCamera, Scene, type WebGLRenderer } from 'three';
import { installShadowGovernor, invalidateShadows, UNRECOGNISED_RENDER_LIMIT } from './ShadowGovernorEffect';

function rig() {
  const scene = new Scene(), sun = new DirectionalLight(); sun.castShadow = true;
  Object.assign(sun.shadow.camera, { left: -38, right: 38, top: 42, bottom: -42 }); sun.shadow.mapSize.set(2048, 2048);
  scene.add(sun, sun.target);
  const agent = new Group(), body = new Mesh(new BoxGeometry(), new MeshStandardMaterial()); body.castShadow = true; agent.add(body); scene.add(agent);
  const camera = new PerspectiveCamera(), canvas = new EventTarget();
  const calls: Array<{ auto: boolean; needs: boolean }> = [];
  const gl = { shadowMap: { autoUpdate: true, needsUpdate: false }, domElement: canvas,
    render: vi.fn(function (this: { shadowMap: { autoUpdate: boolean; needsUpdate: boolean } }) { calls.push({ auto: this.shadowMap.autoUpdate, needs: this.shadowMap.needsUpdate }); this.shadowMap.needsUpdate = false; }) };
  const originalRender = gl.render;
  return { scene, camera, canvas, agent, gl: gl as unknown as WebGLRenderer & typeof gl, calls, originalRender };
}

describe('installShadowGovernor', () => {
  it('turns autoUpdate off, refreshes the first main render only, and stays cached while nothing moves', () => {
    const { scene, camera, gl, calls } = rig(); const uninstall = installShadowGovernor(gl, scene, camera, () => 0);
    expect(gl.shadowMap.autoUpdate).toBe(false);
    for (let i = 0; i < 5; i++) gl.render(scene, camera);
    expect(calls.map(c => c.needs)).toEqual([true, false, false, false, false]);
    uninstall();
  });

  it('refreshes when a caster moves a texel, and not for renders from other cameras', () => {
    const { scene, camera, gl, calls, agent } = rig(); const uninstall = installShadowGovernor(gl, scene, camera, () => 0);
    gl.render(scene, camera); calls.length = 0;
    agent.position.x = 1; gl.render(scene, new PerspectiveCamera()); // a probe camera: reuses the cache
    expect(calls[0].needs).toBe(false);
    gl.render(scene, camera); expect(calls[1].needs).toBe(true);
    uninstall();
  });

  it('cleanup restores gl.render and autoUpdate on the CURRENT shadow map and leaves a refresh pending', () => {
    const { scene, camera, gl, originalRender } = rig(); const uninstall = installShadowGovernor(gl, scene, camera, () => 0);
    const restoredMap = { autoUpdate: true, needsUpdate: false }; // three builds a new WebGLShadowMap on context restore
    (gl as unknown as { shadowMap: object }).shadowMap = restoredMap;
    uninstall();
    expect(gl.render).toBe(originalRender); expect(restoredMap.autoUpdate).toBe(true); expect(restoredMap.needsUpdate).toBe(true);
  });

  it('context restore: the new shadow map is governed and gets a refresh, the dead one is ignored', () => {
    const { scene, camera, gl, calls, canvas } = rig(); const uninstall = installShadowGovernor(gl, scene, camera, () => 0);
    gl.render(scene, camera); gl.render(scene, camera); calls.length = 0;
    const dead = gl.shadowMap, fresh = { autoUpdate: true, needsUpdate: false };
    (gl as unknown as { shadowMap: object }).shadowMap = fresh;
    canvas.dispatchEvent(new Event('webglcontextrestored'));
    expect(fresh.autoUpdate).toBe(false);
    gl.render(scene, camera);
    expect(calls[0].needs).toBe(true); expect(dead.needsUpdate).toBe(false);
    uninstall();
  });

  it('invalidateShadows() forces exactly one refresh', () => {
    const { scene, camera, gl, calls } = rig(); const uninstall = installShadowGovernor(gl, scene, camera, () => 0);
    gl.render(scene, camera); gl.render(scene, camera); calls.length = 0;
    invalidateShadows(); gl.render(scene, camera); gl.render(scene, camera);
    expect(calls.map(c => c.needs)).toEqual([true, false]);
    uninstall();
  });

  it('never leaves the map frozen: scene renders from an unrecognised camera eventually count as the main render', () => {
    const { scene, camera, gl, calls, agent } = rig(); const uninstall = installShadowGovernor(gl, scene, camera, () => 0);
    const other = new PerspectiveCamera(); gl.render(scene, camera); calls.length = 0;
    agent.position.x = 5;
    for (let i = 0; i < UNRECOGNISED_RENDER_LIMIT; i++) gl.render(scene, other);
    expect(calls.slice(0, UNRECOGNISED_RENDER_LIMIT - 1).every(c => !c.needs)).toBe(true);
    expect(calls[UNRECOGNISED_RENDER_LIMIT - 1].needs).toBe(true);
    uninstall();
  });
});
