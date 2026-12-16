import { expect, it, vi } from 'vitest';
import { Group, PerspectiveCamera, Scene, UnsignedByteType, Vector3, WebGLRenderTarget, type WebGLRenderer } from 'three';
import { aimPoolCamera, createGardenReflections } from './habitatReflections';
import { WATER_COURT } from './habitatWaterFlow';
import { createHabitatWaterMaterial } from './habitatWaterMaterial';

it.each(['lower', 'upper', 'rill'] as const)('clips below %s and maps reflected rays to the surface in world XZ', name => {
  const rig = createGardenReflections(), camera = new PerspectiveCamera();
  const [x, level, z] = WATER_COURT[name].center;
  const uv = (name === 'upper' ? rig.upper : rig.lower).uMirrorUV.value;
  for (const eye of [new Vector3(0, 1.6, 6), new Vector3(11, 3.42, -12), new Vector3(x, 7, z)]) {
    expect(aimPoolCamera(camera, eye, level, uv)).toBe(true);
    const hit = new Vector3(x, level, z);
    const surface = hit.clone().project(camera);
    const scene = hit.clone().sub(camera.position).multiplyScalar(2).add(camera.position).project(camera);
    expect(surface.z).toBeCloseTo(-1);
    expect(surface.x * .5 + .5).toBeCloseTo((x - uv.x) * uv.z);
    expect(surface.y * .5 + .5).toBeCloseTo((z - uv.y) * uv.w);
    expect(scene.x).toBeCloseTo(surface.x);
    expect(scene.y).toBeCloseTo(surface.y);
    expect(scene.z).toBeGreaterThan(-1);
    expect(hit.setY(level - .01).project(camera).z).toBeLessThan(-1);
  }
  expect(aimPoolCamera(camera, new Vector3(x, level, z), level, uv)).toBe(false);
  rig.dispose();
});

function fixture() {
  const rig = createGardenReflections();
  const scene = new Scene(), surfaces = new Group(), main = new PerspectiveCamera(72, 1.6, .25, 6000);
  main.position.set(0, 1.6, 6);
  main.lookAt(-1.1, 1.3, -1.5);
  scene.add(surfaces);
  const composer = new WebGLRenderTarget(32, 32);
  let bound = composer;
  const render = vi.fn(() => {
    expect(surfaces.visible).toBe(false);
    expect(bound).not.toBe(composer);
    expect(bound.samples).toBe(0);
    expect(gl.shadowMap).toEqual({ autoUpdate: false, needsUpdate: false });
    expect(gl.xr.enabled).toBe(false);
  });
  const gl = {
    shadowMap: { autoUpdate: true, needsUpdate: true },
    extensions: { has: () => false },
    xr: { enabled: true, isPresenting: false },
    state: { buffers: { depth: { setMask: vi.fn() } } },
    autoClear: false, render, getRenderTarget: () => bound, getActiveCubeFace: () => 0,
    getActiveMipmapLevel: () => 0, setRenderTarget: (target: WebGLRenderTarget) => { bound = target; },
  };
  function update(dt: number) {
    rig.update(gl as unknown as WebGLRenderer, scene, main, surfaces, dt);
  }
  return { rig, main, gl, update, composer, surfaces };
}

it('shares a capture between the bridge and rill, alternates levels and caps the total budget', () => {
  const { rig, gl, main, update, composer } = fixture();
  update(.25);
  expect(gl.render).toHaveBeenCalledTimes(1);
  expect(rig.lower.uMirror.value?.type).toBe(UnsignedByteType);
  expect(rig.upper.uMirror.value).toBeNull();
  update(.01);
  expect(gl.render).toHaveBeenCalledTimes(1);
  update(.24);
  expect(rig.upper.uMirror.value).not.toBeNull();
  expect(rig.upper.uMirror.value).not.toEqual(rig.lower.uMirror.value);
  expect(gl.getRenderTarget()).toBe(composer);
  for (let i = 0; i < 60; i++) update(1 / 60);
  expect(gl.render.mock.calls.length).toBeLessThanOrEqual(14);
  const before = gl.render.mock.calls.length;
  main.position.z += 2;
  update(.01);
  expect(rig.lower.uMirrorWeight.value).toBe(0);
  expect(rig.upper.uMirrorWeight.value).toBe(0);
  main.lookAt(0, 1.6, 10);
  update(.25);
  main.position.set(0, 55, 0);
  main.lookAt(4, 0, -4);
  update(.25);
  expect(gl.render.mock.calls.length).toBe(before);
  expect(rig.lower.uMirrorWeight.value).toBe(0);
  expect(rig.upper.uMirrorWeight.value).toBe(0);
  rig.dispose();
  composer.dispose();
});

it('restores the composer, shadow state, XR and water visibility even when a scene draw throws', () => {
  const { rig, gl, update, surfaces, composer } = fixture();
  gl.render.mockImplementationOnce(() => { throw new Error('draw failed'); });
  expect(() => update(.25)).toThrow('draw failed');
  expect(gl.getRenderTarget()).toBe(composer);
  expect(gl.autoClear).toBe(false);
  expect(gl.shadowMap).toEqual({ autoUpdate: true, needsUpdate: true });
  expect(gl.xr.enabled).toBe(true);
  expect(surfaces.visible).toBe(true);
  expect(rig.lower.uMirrorWeight.value).toBe(0);
  rig.dispose();
  composer.dispose();
});

it('updates live reflection uniforms after compiling both physical materials', () => {
  const { rig, update, composer } = fixture();
  for (const view of [rig.lower, rig.upper]) {
    const material = createHabitatWaterMaterial({ value: 0 }, false, view);
    const shader = {
      uniforms: {} as Record<string, { value: unknown }>, vertexShader: '#include <worldpos_vertex>',
      fragmentShader: '#include <color_fragment>\n#include <opaque_fragment>',
    };
    material.onBeforeCompile(shader as Parameters<typeof material.onBeforeCompile>[0], undefined as never);
    expect(shader.uniforms.uMirror.value).toBeNull();
    update(.25);
    expect(shader.uniforms.uMirror.value).toBe(view.uMirror.value);
    expect(shader.uniforms.uMirrorWeight.value).toBe(1);
    expect(shader.fragmentShader).toContain('refract(incidentWater');
    expect(shader.fragmentShader).toContain('texture2D(uMirror, mirrorUV)');
    material.dispose();
  }
  rig.dispose();
  composer.dispose();
});
