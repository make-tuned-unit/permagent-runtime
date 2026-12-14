import { describe, expect, it } from 'vitest';
import { BoxGeometry, DirectionalLight, Group, InstancedMesh, Matrix4, Mesh, MeshStandardMaterial, Scene } from 'three';
import { SHADOW_MOTION, ShadowDirtyTracker, shadowTexel } from './shadowGovernor';
import { resetShadowRefreshStats, shadowRefreshStats } from '../shared/shadowRefreshStats';

function world() {
  const scene = new Scene(), sun = new DirectionalLight(); sun.castShadow = true; sun.position.set(10, 20, 5);
  Object.assign(sun.shadow.camera, { left: -38, right: 38, top: 42, bottom: -42 }); sun.shadow.mapSize.set(2048, 2048); // production sun: texel = 3.7 cm
  scene.add(sun, sun.target);
  const agent = new Group(), body = new Mesh(new BoxGeometry(), new MeshStandardMaterial()); body.castShadow = true; agent.add(body); scene.add(agent);
  const t = new ShadowDirtyTracker();
  return { scene, sun, agent, body, t };
}

describe('shadow map dirty rules', () => {
  it('refreshes the first frame, then not at all while nothing moves', () => {
    const { scene, t } = world();
    expect(t.update(scene, 0)).toBe(true);
    for (let i = 1; i < 120; i++) expect(t.update(scene, i * 16)).toBe(false);
  });

  it('ignores sub-texel drift but cannot let it accumulate unnoticed', () => {
    const { scene, agent, t } = world(); t.update(scene, 0);
    agent.position.x = SHADOW_MOTION.ignore * .6; expect(t.update(scene, 100)).toBe(false);
    agent.position.x = SHADOW_MOTION.ignore * 1.5; expect(t.update(scene, 200)).toBe(true); // measured against the last rendered map
    expect(t.update(scene, 216)).toBe(false);
  });

  it('caps micro motion (idle sway, typing) at 15 Hz', () => {
    const { scene, agent, t } = world(); t.update(scene, 0);
    let refreshed = 0;
    for (let frame = 1; frame <= 60; frame++) { agent.position.x = frame % 2 ? .01 : 0; if (t.update(scene, frame * 16.7)) refreshed++; }
    expect(refreshed).toBeGreaterThanOrEqual(10); expect(refreshed).toBeLessThanOrEqual(17);
  });

  it('derives the texel from the shadow frustum and map size', () => {
    const { sun } = world();
    expect(shadowTexel([sun])).toBeCloseTo(76 / 2048, 5);
    sun.shadow.mapSize.set(1024, 1024); expect(shadowTexel([sun])).toBeCloseTo(76 / 1024, 5);
    expect(shadowTexel([])).toBe(SHADOW_MOTION.fallbackTexel);
  });

  it('a move of one texel or more since the last map refreshes the same frame (fast follow, teleport)', () => {
    const { scene, agent, t } = world(); t.update(scene, 0);
    agent.position.x = 76 / 2048 * 1.05; expect(t.update(scene, 1)).toBe(true); // 1 ms after the last map
    agent.position.x += 5; expect(t.update(scene, 2)).toBe(true);
    for (let frame = 1; frame <= 30; frame++) { agent.position.x += .05; expect(t.update(scene, 2 + frame * 16)).toBe(true); }
  });

  it('a larger texel (lower map resolution) tolerates larger moves before an immediate refresh', () => {
    const { scene, sun, agent, t } = world(); sun.shadow.mapSize.set(1024, 1024); t.update(scene, 0);
    agent.position.x = .05; expect(t.update(scene, 1)).toBe(false); // 5 cm < 7.4 cm texel, inside the 30 Hz window
    expect(t.update(scene, 40)).toBe(true);
  });

  it('stroll speed (2.3 cm per frame at 60 fps) refreshes at most 30 Hz', () => {
    const { scene, agent, t } = world(); t.update(scene, 0);
    let refreshed = 0;
    for (let frame = 1; frame <= 120; frame++) { agent.position.x += .023; if (t.update(scene, frame * 16.67)) refreshed++; }
    expect(refreshed).toBeLessThanOrEqual(62); expect(refreshed).toBeGreaterThanOrEqual(40);
  });

  it('marks dirty when a caster appears, disappears, hides, or changes geometry or instance count', () => {
    const { scene, body, t } = world(); t.update(scene, 0);
    const extra = new Mesh(new BoxGeometry(), new MeshStandardMaterial()); extra.castShadow = true; scene.add(extra);
    expect(t.update(scene, 16)).toBe(true); expect(t.update(scene, 32)).toBe(false);
    extra.visible = false; expect(t.update(scene, 48)).toBe(true); expect(t.update(scene, 64)).toBe(false);
    extra.visible = true; t.update(scene, 80); scene.remove(extra); expect(t.update(scene, 96)).toBe(true);
    expect(t.update(scene, 112)).toBe(false);
    body.geometry = new BoxGeometry(2, 2, 2); expect(t.update(scene, 128)).toBe(true);
    body.castShadow = false; expect(t.update(scene, 144)).toBe(true);
    const inst = new InstancedMesh(new BoxGeometry(), new MeshStandardMaterial(), 4); inst.castShadow = true; scene.add(inst);
    expect(t.update(scene, 160)).toBe(true); expect(t.update(scene, 176)).toBe(false);
    inst.count = 2; expect(t.update(scene, 192)).toBe(true); expect(t.update(scene, 208)).toBe(false);
    inst.setMatrixAt(0, new Matrix4().makeTranslation(3, 0, 0)); inst.instanceMatrix.needsUpdate = true; expect(t.update(scene, 224)).toBe(true);
  });

  it('marks dirty on a material change (e.g. a leaf texture arriving) and on non-casters not at all', () => {
    const { scene, body, t } = world(); t.update(scene, 0);
    const prop = new Mesh(new BoxGeometry(), new MeshStandardMaterial()); scene.add(prop); // does not cast
    prop.position.x = 50; expect(t.update(scene, 16)).toBe(false);
    body.material.needsUpdate = true; expect(t.update(scene, 32)).toBe(true);
  });

  it('marks dirty on any lighting change (day/night switch, shadow camera, map size)', () => {
    const { scene, sun, t } = world(); t.update(scene, 0);
    sun.position.set(-20, 32, -10); expect(t.update(scene, 16)).toBe(true); expect(t.update(scene, 32)).toBe(false);
    sun.target.position.set(1, 0, -20); expect(t.update(scene, 48)).toBe(true);
    sun.shadow.camera.left = -30; expect(t.update(scene, 64)).toBe(true);
    sun.shadow.mapSize.set(1024, 1024); expect(t.update(scene, 80)).toBe(true);
    expect(t.update(scene, 96)).toBe(false);
    sun.castShadow = false; expect(t.update(scene, 112)).toBe(true);
  });

  it('rotation-only motion counts: a head or limb turn refreshes, a negligible one does not', () => {
    const { scene, agent, t } = world(); t.update(scene, 0);
    agent.rotation.y = .002; expect(t.update(scene, 100)).toBe(false);
    agent.rotation.y = .2; expect(t.update(scene, 101)).toBe(true); // far past a texel at the part's own radius, no translation involved
  });

  it('mark() (context restore, explicit invalidation) forces exactly one refresh', () => {
    const { scene, t } = world(); t.update(scene, 0);
    t.mark(); expect(t.update(scene, 16)).toBe(true); expect(t.update(scene, 32)).toBe(false);
  });
});

describe('refresh counter (measurement only)', () => {
  it('counts every decision and every refresh, so duty is refreshes / decisions', () => {
    resetShadowRefreshStats();
    const { scene, agent, t } = world();
    expect(t.update(scene, 0)).toBe(true);
    for (let i = 1; i < 10; i++) t.update(scene, i * 16);
    expect(shadowRefreshStats).toEqual({ refreshes: 1, decisions: 10 });
    agent.position.x = 76 / 2048 * 1.05; t.update(scene, 200);
    expect(shadowRefreshStats).toEqual({ refreshes: 2, decisions: 11 });
    resetShadowRefreshStats();
    expect(shadowRefreshStats).toEqual({ refreshes: 0, decisions: 0 });
  });
});

describe('dynamic instances (the instanced hero rig)', () => {
  /** A rig-like caster: one InstancedMesh whose slots move while the mesh itself never does. */
  function rig(slots = 3) {
    const w = world(); w.agent.removeFromParent();
    const geometry = new BoxGeometry(.3, 1, .3); geometry.translate(0, -.5, 0); // hangs from its pivot: a 1 m lever
    const mesh = new InstancedMesh(geometry, new MeshStandardMaterial(), 4);
    mesh.castShadow = true; mesh.userData.dynamicInstances = true; mesh.userData.shadowCount = slots; mesh.count = slots; mesh.frustumCulled = false;
    for (let i = 0; i < slots; i++) mesh.setMatrixAt(i, new Matrix4().makeTranslation(i * 2, 0, 0));
    w.scene.add(mesh);
    const move = (slot: number, x: number, rotY = 0) => { mesh.setMatrixAt(slot, new Matrix4().makeRotationY(rotY).setPosition(slot * 2 + x, 0, 0)); mesh.instanceMatrix.needsUpdate = true; };
    return { ...w, mesh, move };
  }

  it('a per-frame buffer rewrite with identical matrices is not a refresh (settled means 0 refreshes)', () => {
    const { scene, mesh, t } = rig(); expect(t.update(scene, 0)).toBe(true);
    for (let f = 1; f <= 120; f++) { mesh.instanceMatrix.needsUpdate = true; expect(t.update(scene, f * 16)).toBe(false); }
    expect(t.reasons).toEqual({ forced: 1, structure: 0, motion: 0, interval: 0 });
  });

  it('an instance move under half a texel is throttled to 15 Hz, not refreshed every frame', () => {
    const { scene, mesh, move, t } = rig(); t.update(scene, 0);
    let refreshed = 0;
    for (let frame = 1; frame <= 60; frame++) { move(1, frame % 2 ? .01 : 0); if (t.update(scene, frame * 16.7)) refreshed++; }
    expect(refreshed).toBeGreaterThanOrEqual(10); expect(refreshed).toBeLessThanOrEqual(17);
    void mesh;
  });

  it('a move of a texel or more refreshes the same frame; stroll speed refreshes at most 30 Hz', () => {
    const { scene, move, t } = rig(); t.update(scene, 0);
    move(2, 76 / 2048 * 1.05); expect(t.update(scene, 1)).toBe(true); expect(t.reasons.motion).toBe(1);
    let refreshed = 0;
    for (let frame = 1; frame <= 120; frame++) { move(0, frame * .023); if (t.update(scene, 2 + frame * 16.67)) refreshed++; }
    expect(refreshed).toBeLessThanOrEqual(62); expect(refreshed).toBeGreaterThanOrEqual(40);
  });

  it('rotation of a slot counts through the part lever arm', () => {
    const { scene, move, t } = rig(); t.update(scene, 0);
    move(1, 0, .002); expect(t.update(scene, 100)).toBe(false);
    move(1, 0, .2); expect(t.update(scene, 101)).toBe(true);
  });

  it('the shadow count, not the main count, is structure: a robot entering the throw band refreshes', () => {
    const { scene, mesh, t } = rig(2); t.update(scene, 0);
    mesh.userData.shadowCount = 3; mesh.setMatrixAt(2, new Matrix4().makeTranslation(4, 0, 0)); // main count stays 2
    expect(t.update(scene, 16)).toBe(true); expect(t.reasons.structure).toBe(1);
    expect(t.update(scene, 32)).toBe(false);
  });

  it('plain instanced meshes keep the buffer version in their structure hash', () => {
    const { scene, mesh, t } = rig(); delete mesh.userData.dynamicInstances; t.update(scene, 0);
    mesh.instanceMatrix.needsUpdate = true; expect(t.update(scene, 16)).toBe(true);
  });
});
