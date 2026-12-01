import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { Color, DirectionalLight, Frustum, Scene, Sphere, Group, Matrix3, Matrix4, Mesh, Object3D, PerspectiveCamera, Raycaster, ShaderLib, Vector3, type InstancedMesh, type MeshPhysicalMaterial } from 'three';
import { HABITAT_SUN_DIR } from './habitatVista';
import { syncAgentStates } from './HeroRigInstancedMount';
import { ShadowDirtyTracker } from './shadowGovernor';
import { buildHeroBlueprint, heroEyeColor, heroEyeIntensity, heroIdentity, heroProportionsOf, type HeroBlueprint } from './heroBlueprint';
import { applyPoseToPivots, assembleHeroRobot, disposeHeroRobot, setHeroEyeMaterial, sharedRobotMaterialCount } from './heroRobot';
import { createAgentMotion, createSignals, stepAgentMotion } from './agentMotionState';
import { gaitGeometryFor, gaitGeometryFromPivots } from './heroAgentController';
import { AGENT_LOOK } from '../shared/agentLook';
import { assembleHeroRig, getWorldRig, heroFrustum, patchInstancedEyes, type HeroRig } from './heroRigInstanced';
import { createAgentPose, type AgentPose } from './agentPose';
import { loadHeroKit } from './heroKitFixture';

const IDS = ['henry', 'strix', 'reader', 'librarian', 'picker', 'watcher'] as const;
let kit: Object3D, blueprint: HeroBlueprint;
beforeAll(async () => { kit = await loadHeroKit(); blueprint = buildHeroBlueprint(kit); });
afterAll(() => blueprint.dispose());

const everything = () => new Frustum().setFromProjectionMatrix(new Matrix4().makeOrthographic(-1e4, 1e4, -1e4, 1e4, -1e4, 1e4));
// Deterministic pseudo-random poses covering every field the rig reads.
function poseFor(seed: number): AgentPose {
  let s = seed * 9301 + 49297; const r = (lo: number, hi: number) => { s = (s * 9301 + 49297) % 233280; return lo + (hi - lo) * (s / 233280); };
  const p = createAgentPose();
  p.root.dip = r(0, .03); p.root.lean = r(-.1, .1); p.root.roll = r(-.05, .05);
  p.head.yaw = r(-.6, .6); p.head.pitch = r(-.28, .24); p.head.roll = r(-.1, .1);
  p.arms[0] = { x: r(-.6, .6), z: r(-.3, .3) }; p.arms[1] = { x: r(-.6, .6), z: r(-.3, .3) };
  p.legs[0] = { x: r(-.4, .4), lift: r(.9, 1) }; p.legs[1] = { x: r(-.4, .4), lift: r(.9, 1) };
  p.eyesY = r(.1, 1); p.eyesX = r(-.01, .01); p.mouth = { w: r(.04, .08), h: r(.004, .03) };
  return p;
}
const sims = IDS.map((_, i) => ({ x: i * 1.7 - 4, y: .2 * i, z: -3 + i * 1.1, heading: i * .9 - 1.2 }));

/** The pivot rig exactly as HeroRobot mounts it: host -> proportions group -> robot object. */
function pivotRig(id: string, sim: (typeof sims)[number], pose: AgentPose) {
  const robot = assembleHeroRobot(kit, id), host = new Group(), scaled = new Group();
  host.position.set(sim.x, sim.y, sim.z); host.rotation.y = sim.heading;
  scaled.scale.set(...heroIdentity(id).proportions); scaled.add(robot.object); host.add(scaled);
  applyPoseToPivots(robot, pose); host.updateMatrixWorld(true);
  return { robot, host };
}
const maxDiff = (a: Matrix4, b: Matrix4) => Math.max(...a.elements.map((v, i) => Math.abs(v - b.elements[i])));
const slotMatrix = (mesh: InstancedMesh, slot: number) => { const m = new Matrix4(); mesh.getMatrixAt(slot, m); return m; };

function rigWith(poses: AgentPose[], frustum = everything()) {
  const rig = assembleHeroRig(blueprint, IDS);
  const host = IDS.map(() => new Group()); host.forEach((h, i) => { h.add(rig.anchors[i].root, rig.anchors[i].head, rig.proxies[i]); });
  const world = new Group(); world.add(rig.group, ...host);
  IDS.forEach((_, i) => { rig.write(i, sims[i], poses[i]); host[i].position.set(sims[i].x, sims[i].y, sims[i].z); host[i].rotation.y = sims[i].heading; });
  rig.commit(frustum); world.updateMatrixWorld(true);
  return { rig, host, world };
}

describe('instanced rig: structure', () => {
  it('reads the same identity table and part census as the pivot rig', () => {
    expect(blueprint.parts.length).toBe(22);
    expect(blueprint.parts.filter(p => p.castShadow).length).toBe(6);
    expect(blueprint.parts.filter(p => p.headEyes).length).toBe(1);
    const { rig, world } = rigWith(IDS.map((_, i) => poseFor(i)));
    expect(rig.meshes.length).toBe(29); // 22 parts + the mouth + 6 shadow-only twins of the casters
    rig.meshes.filter(m => !m.name.includes('shadow')).forEach(m => expect(m.count).toBe(IDS.length));
    rig.meshes.filter(m => m.name.includes('shadow')).forEach(m => { expect(m.count).toBe(0); expect(m.castShadow).toBe(true); expect(m.userData.shadowCount).toBe(IDS.length); });
    rig.meshes.filter(m => !m.name.includes('shadow')).forEach(m => expect(m.castShadow).toBe(false));
    // ceramic tint and eye colour per slot equal the identity row (and the pivot rig's material colours)
    const c = new Color(), ceramic = rig.meshes.find(m => m.name === 'Hero rig Head_Ceramic • warm ivory')!;
    IDS.forEach((id, i) => {
      ceramic.getColorAt(i, c); expect(c.getHexString()).toBe(new Color(heroIdentity(id).ceramicTint).getHexString());
      const pv = assembleHeroRobot(kit, id); const pc = pv.materials.find(m => m.name.startsWith('Ceramic')) as MeshPhysicalMaterial;
      expect(pc.color.getHexString()).toBe(c.getHexString()); disposeHeroRobot(pv);
    });
    const eyes = rig.meshes.find(m => m.name === 'Hero rig Head_Eyes • jade phosphor')!;
    const emissive = eyes.geometry.getAttribute('aEmissive').array as Float32Array, ec = new Color();
    IDS.forEach((id, i) => {
      ec.set(heroEyeColor(id)); const k = heroEyeIntensity(id, false, 'idle');
      expect(emissive[i * 3]).toBeCloseTo(ec.r * k, 6); expect(emissive[i * 3 + 2]).toBeCloseTo(ec.b * k, 6);
    });
    rig.setEyeState(0, true, 'working'); expect(emissive[0]).toBeCloseTo(new Color(heroEyeColor('henry')).r * .8, 6);
    world.removeFromParent(); rig.dispose();
  });

  it('every part x agent instance matrix equals the pivot rig world matrix, at rest and under random poses', () => {
    const poses = IDS.map((_, i) => (i === 0 ? createAgentPose() : poseFor(i)));
    const { rig, host, world } = rigWith(poses);
    IDS.forEach((id, i) => {
      const { robot, host: pivotHost } = pivotRig(id, sims[i], poses[i]);
      const seenParts = new Set<string>();
      const skip = new Set<Object3D>([robot.wardrobe.body, robot.wardrobe.headwear, robot.seatedBody, robot.mouth]);
      robot.object.traverse(o => {
        if (!(o instanceof Mesh)) return;
        for (let n: Object3D | null = o; n; n = n.parent) if (skip.has(n)) return;
        const name = o.userData.name ?? o.name, mesh = rig.meshes.find(m => m.name === `Hero rig ${name}`)!;
        expect(mesh, name).toBeTruthy(); seenParts.add(name);
        expect(maxDiff(slotMatrix(mesh, i), o.matrixWorld), `${id} ${name}`).toBeLessThan(1e-5);
      });
      expect(seenParts.size).toBe(22);
      expect(maxDiff(slotMatrix(rig.meshes.find(m => m.name === 'Hero rig mouth')!, i), robot.mouth.matrixWorld), `${id} mouth`).toBeLessThan(1e-5);
      // wardrobe and headwear follow through the anchors
      expect(maxDiff(rig.anchors[i].root.children[0].matrixWorld, robot.wardrobe.body.matrixWorld)).toBeLessThan(1e-5);
      expect(maxDiff(rig.anchors[i].head.children[0].matrixWorld, robot.wardrobe.headwear.matrixWorld)).toBeLessThan(1e-5);
      void host; void pivotHost; disposeHeroRobot(robot);
    });
    world.removeFromParent(); rig.dispose();
  });

  it('seated Henry drops his limb slots and shows only his own seat; limbs of other agents are unaffected', () => {
    const poses = IDS.map((_, i) => poseFor(i)); poses[0].seated = true;
    const { rig, world } = rigWith(poses);
    const arm = rig.meshes.find(m => m.name === 'Hero rig Arm.L_Ceramic • warm ivory')!, body = rig.meshes.find(m => m.name === 'Hero rig robot_Ceramic • warm ivory')!;
    expect(arm.count).toBe(IDS.length - 1); expect(body.count).toBe(IDS.length);
    // slot k of the limb mesh is agent k+1, not agent k
    for (let k = 0; k < arm.count; k++) expect(slotMatrix(arm, k).elements[14]).toBeCloseTo(slotMatrix(body, k + 1).elements[14] + 0 * k, 0);
    expect(rig.anchors[0].root.children.some(c => c.name === 'Seated pose and chair' && c.visible)).toBe(true);
    expect(rig.anchors[1].root.children.some(c => c.name === 'Seated pose and chair')).toBe(false);
    world.removeFromParent(); rig.dispose();
  });

  it('a settled World uploads nothing: unchanged poses leave every instance buffer version alone', () => {
    const poses = IDS.map((_, i) => poseFor(i));
    const { rig, world } = rigWith(poses);
    const versions = rig.meshes.map(m => m.instanceMatrix.version);
    for (let f = 0; f < 5; f++) { IDS.forEach((_, i) => rig.write(i, sims[i], poses[i])); rig.commit(everything()); }
    expect(rig.meshes.map(m => m.instanceMatrix.version)).toEqual(versions);
    poses[2].head.yaw += .1; rig.write(2, sims[2], poses[2]); rig.commit(everything());
    expect(rig.meshes.find(m => m.name === 'Hero rig Head_Ceramic • warm ivory')!.instanceMatrix.version).toBeGreaterThan(versions[rig.meshes.findIndex(m => m.name === 'Hero rig Head_Ceramic • warm ivory')]);
    expect(rig.meshes.find(m => m.name === 'Hero rig Leg.L_Ceramic • warm ivory')!.instanceMatrix.version).toBe(versions[rig.meshes.findIndex(m => m.name === 'Hero rig Leg.L_Ceramic • warm ivory')]);
    world.removeFromParent(); rig.dispose();
  });

  it('strix normals through the instancing normal path stay within 3 degrees of the exact normal matrix', () => {
    const poses = IDS.map((_, i) => poseFor(i + 20));
    const { rig, world } = rigWith(poses);
    const i = IDS.indexOf('strix');
    let worst = 0;
    for (const mesh of rig.meshes) {
      const normals = mesh.geometry.getAttribute('normal'); if (!normals) continue;
      const m = slotMatrix(mesh, i), im = new Matrix3().setFromMatrix4(m), e = im.elements;
      const exact = new Matrix3().getNormalMatrix(m);
      const n = new Vector3(), a = new Vector3(), b = new Vector3();
      for (let v = 0; v < normals.count; v += Math.max(1, Math.floor(normals.count / 400))) {
        n.fromBufferAttribute(normals, v);
        a.copy(n).applyMatrix3(exact).normalize();
        // three's instancing path: divide by squared column lengths, then multiply by the 3x3
        b.set(n.x / (e[0] ** 2 + e[1] ** 2 + e[2] ** 2), n.y / (e[3] ** 2 + e[4] ** 2 + e[5] ** 2), n.z / (e[6] ** 2 + e[7] ** 2 + e[8] ** 2)).applyMatrix3(im).normalize();
        worst = Math.max(worst, Math.acos(Math.min(1, a.dot(b))) * 180 / Math.PI);
      }
    }
    expect(worst).toBeLessThan(3);
    world.removeFromParent(); rig.dispose();
  });

  it('patches the eyes material to take its emissive from the instance attribute', () => {
    const material = { onBeforeCompile: undefined, customProgramCacheKey: undefined } as unknown as MeshPhysicalMaterial;
    patchInstancedEyes(material);
    const shader = { vertexShader: ShaderLib.physical.vertexShader, fragmentShader: ShaderLib.physical.fragmentShader, uniforms: {} };
    (material.onBeforeCompile as (s: typeof shader) => void)(shader);
    expect(shader.fragmentShader).toContain('vec3 totalEmissiveRadiance = vEmissive;');
    expect(shader.fragmentShader).not.toContain('totalEmissiveRadiance = emissive;');
    expect(shader.vertexShader).toContain('attribute vec3 aEmissive;'); expect(shader.vertexShader).toContain('vEmissive = aEmissive;');
    expect(material.customProgramCacheKey()).toContain('instanced');
  });

  it('disposal empties the shared material registry', () => {
    const before = sharedRobotMaterialCount();
    const rig = assembleHeroRig(blueprint, IDS);
    expect(sharedRobotMaterialCount()).toBeGreaterThan(before);
    rig.dispose(); expect(sharedRobotMaterialCount()).toBe(before);
  });

  it('the flag defaults to pivot and reads the query, then storage', () => {
    const fake = (search: string, stored: string | null) => vi.stubGlobal('window', { location: { search }, localStorage: { getItem: () => stored } });
    try {
      fake('', null); expect(getWorldRig()).toBe('pivot');
      fake('?worldRig=instanced', null); expect(getWorldRig()).toBe('instanced');
      fake('', 'instanced'); expect(getWorldRig()).toBe('instanced');
      fake('?worldRig=pivot', 'instanced'); expect(getWorldRig()).toBe('pivot');
      fake('', 'bogus'); expect(getWorldRig()).toBe('pivot');
    } finally { vi.unstubAllGlobals(); }
  });
});

describe('instanced rig: S3 locomotion parity (walk, turn, seat, presented root)', () => {
  it('matches the pivot rig world matrices frame by frame through a walk, a stepped turn and a seat', () => {
    const ids = ['strix', 'reader', 'henry'] as const;
    const rig = assembleHeroRig(blueprint, ids), world = new Group(), hosts = ids.map(() => new Group());
    ids.forEach((_, i) => hosts[i].add(rig.anchors[i].root, rig.anchors[i].head)); world.add(rig.group, ...hosts);
    const pivots = ids.map(id => ({ id, ...(() => { const r = assembleHeroRobot(kit, id), h = new Group(), sc = new Group(); sc.scale.set(...heroIdentity(id).proportions); sc.add(r.object); h.add(sc); return { robot: r, host: h }; })() }));
    const motions = ids.map(() => createAgentMotion()), signals = ids.map(() => createSignals());
    const gaits = ids.map(id => gaitGeometryFromPivots(id, blueprint.pivots));
    gaits.forEach(g => expect(g).not.toBeNull());
    const dt = 1 / 60; let worst = 0, sawLift = false, sawTurnOffset = false, sawSeat = false;
    for (let f = 0; f < 420; f++) {
      const t = f * dt;
      ids.forEach((id, i) => {
        const s = signals[i], g = gaits[i]!;
        s.t = t; s.gait.geo = g; s.gait.stepM = .42; s.gait.nEnd = 40;
        const walking = f < 150, turning = f >= 150 && f < 300;
        s.moving = walking; s.seated = f >= 330 && id === 'henry';
        s.sim.x = walking ? f * .02 + i : 150 * .02 + i; s.sim.y = 0; s.sim.z = i * 2;
        s.sim.heading = turning ? .6 + (f - 150) * .01 : walking ? .6 : f >= 300 ? 2.1 : .6;
        s.gait.u = walking ? f * .02 / .42 : 0;
        s.turnGoal = turning ? 2.1 : null;
        const out = stepAgentMotion(motions[i], s, dt);
        if (out.legs[0].lift < .999) sawLift = true;
        if (Math.abs(out.root.yaw - s.sim.heading) > 1e-3 || Math.abs(out.root.x - s.sim.x) > 1e-3) sawTurnOffset = true;
        if (out.seated) sawSeat = true;
        // the pivot rig: host takes the presented root on the simulation's y, then the pose goes on the pivots
        const { robot, host } = pivots[i];
        host.position.set(out.root.x, s.sim.y, out.root.z); host.rotation.y = out.root.yaw;
        applyPoseToPivots(robot, out); host.updateMatrixWorld(true);
        rig.write(i, { x: out.root.x, y: s.sim.y, z: out.root.z, heading: out.root.yaw }, out);
        hosts[i].position.set(out.root.x, s.sim.y, out.root.z); hosts[i].rotation.y = out.root.yaw;
      });
      rig.commit(everything()); world.updateMatrixWorld(true);
      ids.forEach((id, i) => {
        const { robot } = pivots[i];
        robot.object.traverse(o => {
          if (!(o instanceof Mesh)) return;
          for (let n: Object3D | null = o; n; n = n.parent) if (n === robot.wardrobe.body || n === robot.wardrobe.headwear || n === robot.seatedBody || n === robot.mouth) return;
          const mesh = rig.meshes.find(m => m.name === `Hero rig ${o.userData.name ?? o.name}`)!;
          if (mesh.count < ids.length) return; // seated limbs dropped out of their meshes
          const d = maxDiff(slotMatrix(mesh, i), o.matrixWorld); worst = Math.max(worst, d); expect(d, `${id} f${f} ${o.name}`).toBeLessThan(1e-5);
        });
        const d = maxDiff(slotMatrix(rig.meshes.find(m => m.name === 'Hero rig mouth')!, i), robot.mouth.matrixWorld); expect(d).toBeLessThan(1e-5);
        expect(maxDiff(rig.anchors[i].root.children[0].matrixWorld, robot.wardrobe.body.matrixWorld)).toBeLessThan(1e-5);
        expect(maxDiff(rig.anchors[i].head.children[0].matrixWorld, robot.wardrobe.headwear.matrixWorld)).toBeLessThan(1e-5);
      });
    }
    // the sequence really exercised the S3 pose fields: swing-leg lift, a presented root off the simulation's, a seat
    expect(sawLift).toBe(true); expect(sawTurnOffset).toBe(true); expect(sawSeat).toBe(true);
    world.removeFromParent(); rig.dispose(); pivots.forEach(p => disposeHeroRobot(p.robot));
  });
});

describe('gait geometry on both rigs', () => {
  it('measured from the blueprint pivots equals the pivot rig\'s limb measurement, for every agent', () => {
    for (const id of ['henry', 'strix', 'librarian', 'picker']) {
      const robot = assembleHeroRobot(kit, id);
      expect(gaitGeometryFromPivots(id, blueprint.pivots)).toEqual(gaitGeometryFor(id, robot.limbs));
      disposeHeroRobot(robot);
    }
  });
});

describe('optic colour (C1): eyes take AGENT_LOOK optic hue on both rigs', () => {
  it("Strix's eye colour is its optic hue, not its trim; Henry's follows the table too", () => {
    expect(AGENT_LOOK.strix.optic.hue).not.toBe(AGENT_LOOK.strix.trim);
    for (const id of ['strix', 'henry', 'reader'] as const) {
      const hue = new Color(AGENT_LOOK[id].optic.hue), trim = new Color(AGENT_LOOK[id].trim);
      expect(heroEyeColor(id)).toBe(AGENT_LOOK[id].optic.hue);
      // pivot path
      const robot = assembleHeroRobot(kit, id); setHeroEyeMaterial(robot, id, true, 'working');
      const eyes = robot.materials.find(m => m.name.startsWith('Eyes')) as MeshPhysicalMaterial;
      expect(eyes.color.getHexString()).toBe(hue.getHexString()); expect(eyes.emissive.getHexString()).toBe(hue.getHexString());
      if (id === 'strix') expect(eyes.emissive.getHexString()).not.toBe(trim.getHexString());
      disposeHeroRobot(robot);
    }
    // instanced path: instance colour and per-instance emissive
    const rig = assembleHeroRig(blueprint, ['strix', 'henry']); rig.write(0, sims[0], createAgentPose()); rig.write(1, sims[1], createAgentPose()); rig.commit(everything());
    const eyes = rig.meshes.find(m => m.name === 'Hero rig Head_Eyes • jade phosphor')!, c = new Color(), a = eyes.geometry.getAttribute('aEmissive').array as Float32Array;
    eyes.getColorAt(0, c); expect(c.getHexString()).toBe(new Color(AGENT_LOOK.strix.optic.hue).getHexString());
    expect(a[0]).toBeCloseTo(new Color(AGENT_LOOK.strix.optic.hue).r * .6, 6);
    eyes.getColorAt(1, c); expect(c.getHexString()).toBe(new Color(AGENT_LOOK.henry.optic.hue).getHexString());
    rig.dispose();
  });
});

describe('instanced rig: culling and shadows', () => {
  const camera = () => { const c = new PerspectiveCamera(50, 1, .1, 200); c.position.set(0, 1.5, 10); c.lookAt(0, 1, 0); c.updateMatrixWorld(); return c; };
  const place = (rig: HeroRig, xs: number[]) => IDS.forEach((_, i) => rig.write(i, { x: xs[i], y: 0, z: 0, heading: 0 }, createAgentPose()));
  const named = (rig: HeroRig, n: string) => rig.meshes.find(m => m.name === n)!;
  // At z=0 the 50 degree view from 10 m away spans about +-4.66 m.
  const xs = [-1, -30, 1, -6.2, 2, 30];

  it('compacts the main pass to the agents in view, in roster order, with colours following the permutation', () => {
    const rig = assembleHeroRig(blueprint, IDS); place(rig, xs); rig.commit(heroFrustum(camera()));
    const body = named(rig, 'Hero rig robot_Ceramic • warm ivory'), brass = named(rig, 'Hero rig robot_Brass • brushed hardware');
    expect(body.count).toBe(3); expect(brass.count).toBe(3);
    const x = (m: InstancedMesh, k: number) => slotMatrix(m, k).elements[12];
    expect([0, 1, 2].map(k => Math.round(x(body, k)))).toEqual([-1, 1, 2]);
    const c = new Color(); body.getColorAt(1, c); expect(c.getHexString()).toBe(new Color(heroIdentity('librarian').ceramicTint).getHexString());
    const census = rig.census(); expect(census.mainCalls).toBe(23); expect(census.shadowCalls).toBe(6);
    const full = assembleHeroRig(blueprint, IDS); place(full, xs.map((_, i) => i * .5 - 1)); full.commit(heroFrustum(camera()));
    expect(census.mainTriangles).toBeCloseTo(full.census().mainTriangles / 2, 0);
    rig.dispose(); full.dispose();
  });

  it('main-pass triangles and calls equal the pivot rig\'s per-mesh culling, including robots only partly in view', () => {
    // a close camera: robots are cut by the frame, so some parts are in view and others are not
    const close = new PerspectiveCamera(60, 1.6, .1, 200); close.position.set(0, 1.4, 2.2); close.lookAt(0, 1.0, 0); close.updateMatrixWorld();
    const frustum = heroFrustum(close);
    const poses = IDS.map((_, i) => poseFor(i + 40)), rig = assembleHeroRig(blueprint, IDS);
    const at = IDS.map((_, i) => ({ x: (i - 2.5) * .75, y: 0, z: (i % 2) * -.6, heading: i * .4 }));
    IDS.forEach((_, i) => rig.write(i, at[i], poses[i])); rig.commit(frustum);
    let calls = 0, tris = 0;
    IDS.forEach((id, i) => {
      const { robot } = (() => { const r = assembleHeroRobot(kit, id), h = new Group(), sc = new Group(); sc.scale.set(...heroIdentity(id).proportions); sc.add(r.object); h.add(sc); h.position.set(at[i].x, at[i].y, at[i].z); h.rotation.y = at[i].heading; applyPoseToPivots(r, poses[i]); h.updateMatrixWorld(true); return { robot: r }; })();
      const skip = new Set<Object3D>([robot.wardrobe.body, robot.wardrobe.headwear, robot.seatedBody]);
      robot.object.traverse(o => {
        if (!(o instanceof Mesh)) return;
        for (let n: Object3D | null = o; n; n = n.parent) if (skip.has(n)) return;
        if (!o.visible || !frustum.intersectsObject(o)) return;
        calls++; const g = o.geometry; tris += (g.index?.count ?? g.getAttribute('position').count) / 3;
      });
      disposeHeroRobot(robot);
    });
    const c = rig.census();
    expect(rig.meshes.some(m => !m.name.includes('shadow') && m.count > 0 && m.count < IDS.length)).toBe(true); // really partial
    expect(c.mainTriangles).toBe(tris); // instance counts add up to the same drawn meshes
    expect(rig.meshes.filter(m => !m.name.includes('shadow')).reduce((t, m) => t + m.count, 0)).toBe(calls);
    rig.dispose();
  });

  it('the shadow set is every robot, whatever the view: casters draw all slots in the shadow pass and none in the main pass', () => {
    const rig = assembleHeroRig(blueprint, IDS); place(rig, xs); rig.commit(heroFrustum(camera()));
    const twin = named(rig, 'Hero rig shadow robot_Ceramic • warm ivory');
    expect(twin.count).toBe(0); expect(twin.userData.shadowCount).toBe(IDS.length);
    twin.onBeforeShadow(null as never, null as never, null as never, null as never, null as never, null as never, null as never); expect(twin.count).toBe(IDS.length);
    twin.onAfterShadow(null as never, null as never, null as never, null as never, null as never, null as never, null as never); expect(twin.count).toBe(0);
    expect([0, 1, 2, 3, 4, 5].map(k => Math.round(slotMatrix(twin, k).elements[12]))).toEqual(xs.map(Math.round));
    // none of the main meshes cast, so a robot cannot lose its body shadow while its cape (a plain mesh) keeps casting
    rig.meshes.filter(m => !m.name.includes('shadow')).forEach(m => expect(m.castShadow).toBe(false));
    const census = rig.census(); expect(census.shadowCalls).toBe(6);
    rig.dispose();
  });

  it('a robot whose shadow, from the real day sun, reaches into the view is in the shadow set while far off screen', () => {
    // The day sun is about 5.4 degrees high: a 1.8 m robot throws a shadow ~19 m long, along +x (away from the sun).
    const sun = HABITAT_SUN_DIR, elevation = Math.asin(sun.y), throwLength = 1.8 / Math.tan(elevation);
    expect(throwLength).toBeGreaterThan(15); // the old 3 m constant could not hold
    const dir = new Vector3(-sun.x, 0, -sun.z).normalize();
    const rig = assembleHeroRig(blueprint, IDS), cam = camera(), frustum = heroFrustum(cam);
    // Robot 5 stands off screen on the sun side, its shadow tip landing inside the view (x = 0 at z = 0).
    const away = throwLength * .8, start = new Vector3(0, 0, 0).addScaledVector(dir, -away);
    place(rig, [-30, -31, -32, -33, -34, 0]); rig.write(5, { x: start.x, y: 0, z: start.z, heading: 0 }, createAgentPose());
    rig.commit(frustum);
    const twin = named(rig, 'Hero rig shadow robot_Ceramic • warm ivory'), main = named(rig, 'Hero rig robot_Ceramic • warm ivory');
    expect(frustum.intersectsSphere(new Sphere(new Vector3(start.x, .92, start.z), 1.1))).toBe(false); // the robot itself is off screen
    expect(main.count).toBe(0); // so it draws nothing in the main pass
    expect(twin.userData.shadowCount).toBe(IDS.length);
    expect(Math.round(slotMatrix(twin, 5).elements[12])).toBe(Math.round(start.x));
    // the shadow tip lands inside the view
    const tip = start.clone().addScaledVector(dir, throwLength); expect(Math.abs(tip.x)).toBeLessThan(4.5);
    rig.dispose();
  });

  it('agents beyond the view add no main calls or triangles; their shadow calls stay', () => {
    const rig = assembleHeroRig(blueprint, IDS); place(rig, [-30, -31, -32, -33, 30, 31]); rig.commit(heroFrustum(camera()));
    const census = rig.census(); expect(census.mainCalls).toBe(0); expect(census.mainTriangles).toBe(0); expect(census.shadowCalls).toBe(6);
    rig.dispose();
  });

  it('a pan that reorders the in-view set with identical poses causes 0 shadow refreshes (rig and governor together)', () => {
    const rig = assembleHeroRig(blueprint, IDS), scene = new Scene(), sun = new DirectionalLight(); sun.castShadow = true; sun.position.set(10, 20, 5);
    Object.assign(sun.shadow.camera, { left: -38, right: 38, top: 42, bottom: -42 }); sun.shadow.mapSize.set(2048, 2048);
    scene.add(sun, sun.target, rig.group);
    place(rig, xs); rig.commit(heroFrustum(camera()));
    const t = new ShadowDirtyTracker(); expect(t.update(scene, 0)).toBe(true);
    const a = camera(), b = camera(); b.position.x = 5; b.lookAt(5, 1, 0); b.updateMatrixWorld();
    const inView = (c: PerspectiveCamera) => { rig.commit(heroFrustum(c)); return named(rig, 'Hero rig robot_Ceramic • warm ivory').count; };
    const before = inView(a); let refreshes = 0;
    for (let f = 1; f <= 30; f++) { const c = f % 2 ? b : a; inView(c); if (t.update(scene, f * 16)) refreshes++; }
    expect(refreshes).toBe(0); expect(t.reasons).toEqual({ forced: 1, structure: 0, motion: 0, interval: 0 });
    void before; rig.dispose();
  });

  it('a moving robot still refreshes the governor, through its shadow twin', () => {
    const rig = assembleHeroRig(blueprint, IDS), scene = new Scene(), sun = new DirectionalLight(); sun.castShadow = true; sun.position.set(10, 20, 5);
    Object.assign(sun.shadow.camera, { left: -38, right: 38, top: 42, bottom: -42 }); sun.shadow.mapSize.set(2048, 2048);
    scene.add(sun, sun.target, rig.group); place(rig, xs); rig.commit(heroFrustum(camera()));
    const t = new ShadowDirtyTracker(); t.update(scene, 0);
    rig.write(1, { x: -30 + .1, y: 0, z: 0, heading: 0 }, createAgentPose()); rig.commit(heroFrustum(camera())); // off screen, 10 cm
    expect(t.update(scene, 16)).toBe(true);
    rig.dispose();
  });
});

describe('instanced rig: picking', () => {
  // Rest extents of the v3b kit: arms reach +-0.448 m, the head top is 1.774 m; both scale with proportions.
  const ARM = .448, TOP = 1.774;
  const hits = (rig: HeroRig, origin: Vector3, dir: Vector3) => new Raycaster(origin, dir).intersectObjects(rig.proxies as Mesh[], false).map(h => h.object.userData.agentId);

  it('rays at each robot\'s arm tips and head top hit its proxy and only its proxy; just outside misses', () => {
    const { rig, world } = rigWith(IDS.map(() => createAgentPose()));
    IDS.forEach((id, i) => {
      const [px, py] = heroIdentity(id).proportions, s = sims[i];
      // the proxies sit in host groups at the sim position; sims are 1.7 m apart, so shoot along z at the arm's x offset
      for (const side of [-1, 1]) for (const y of [.7, 1.0]) {
        const x = s.x + side * (ARM * px - .01);
        expect(hits(rig, new Vector3(x, s.y + y * py, s.z - 4), new Vector3(0, 0, 1)), `${id} arm ${side} y=${y}`).toEqual([id]);
        const out = s.x + side * (ARM * px + .06); // 6 cm beyond the arm (capsule margin is 2 cm)
        expect(hits(rig, new Vector3(out, s.y + y * py, s.z - 4), new Vector3(0, 0, 1)), `${id} near-miss ${side}`).toEqual([]);
      }
      expect(hits(rig, new Vector3(s.x, s.y + TOP * py - .02, s.z - 4), new Vector3(0, 0, 1)), `${id} head top`).toEqual([id]);
      expect(hits(rig, new Vector3(s.x, s.y + TOP * py + .08, s.z - 4), new Vector3(0, 0, 1)), `${id} above head`).toEqual([]);
      expect(hits(rig, new Vector3(s.x, s.y + .05, s.z - 4), new Vector3(0, 0, 1)), `${id} foot`).toEqual([id]);
    });
    expect(new Raycaster(new Vector3(-9, 1, -3), new Vector3(1, 0, 0)).intersectObject(rig.group, true).length).toBe(0);
    rig.proxies.forEach(p => expect((p.material as { visible: boolean }).visible).toBe(false));
    world.removeFromParent(); rig.dispose();
  });
});

describe('instanced rig: per-agent state sync (M1)', () => {
  it('one agent changing state leaves the others alone: no re-route, no extra eye writes', () => {
    const ids = ['henry', 'reader', 'strix'], applied: string[] = [];
    const live = [{ state: 'working', live: true }, { state: 'working', live: true }, { state: 'working', live: true }];
    const route = vi.fn(), eye = vi.fn();
    const run = () => syncAgentStates({ ids, live, shared: 'a', applied, busy: () => false, setEye: eye, canReturn: () => true, returnToDesk: route });
    run(); expect(route).toHaveBeenCalledTimes(3); route.mockClear(); eye.mockClear();
    run(); expect(route).not.toHaveBeenCalled(); expect(eye).not.toHaveBeenCalled();
    live[1] = { state: 'idle', live: true }; run();
    expect(route).not.toHaveBeenCalled(); expect(eye).toHaveBeenCalledTimes(1); expect(eye).toHaveBeenCalledWith(1, true, 'idle');
    live[1] = { state: 'working', live: true }; route.mockClear(); run();
    expect(route.mock.calls).toEqual([['reader']]);
    // a shared input (conversation, following, directing) re-runs everyone, as on the pivot path
    route.mockClear(); const shared = 'b';
    syncAgentStates({ ids, live, shared, applied, busy: id => id === 'henry', setEye: eye, canReturn: () => true, returnToDesk: route });
    expect(route.mock.calls).toEqual([['reader'], ['strix']]);
  });
});

describe('instanced rig: invariants', () => {
  it('heroProportions hands out fresh arrays', () => {
    expect(heroProportionsOf('strix')).toEqual([1.1, 1.04, 1.05]); expect(heroProportionsOf('strix')).not.toBe(heroProportionsOf('strix'));
  });
  it('the eyes are a direct child of the Head pivot and the blueprint bounds match the kit extents', () => {
    expect(blueprint.parts.find(p => p.headEyes)).toBeTruthy();
    expect(blueprint.bounds.max.x).toBeCloseTo(.448, 2); expect(blueprint.bounds.max.y).toBeCloseTo(1.774, 2);
  });
});
