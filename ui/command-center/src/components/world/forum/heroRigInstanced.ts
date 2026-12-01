import {
  BufferGeometry, Box3, CapsuleGeometry, Color, DynamicDrawUsage, Euler, Frustum, Group, InstancedBufferAttribute, InstancedMesh, Matrix4, Mesh, MeshBasicMaterial, MeshPhysicalMaterial,
  Object3D, Quaternion, SphereGeometry, Sphere, Vector3, type Camera, type MeshStandardMaterial,
} from 'three';
import { createAgentWardrobe } from './agentWardrobe';
import type { AgentPose } from './agentPose';
import {
  acquireSharedMaterial, heroEyeColor, heroEyeIntensity, heroIdentity, makeRobotMaterial, releaseSharedMaterials, type BlueprintPart, type HeroBlueprint, type HeroPivot,
} from './heroBlueprint';
import { buildSeatedBody } from './heroRobot';
import { finishDetails } from './habitatGeometry';

/**
 * The instanced hero rig (design 3). One InstancedMesh per kit part (plus the voice-synchronised mouth) draws all
 * agents. It consumes exactly the AgentPose the pivot rig consumes and reproduces the pivot tree's transform chain:
 *
 *   host(T(sim) Ry(heading)) . S(proportions) . object(T(0,-dip,0) Euler(lean,0,roll)) . pivot rest . Euler(pose) . S(1,lift,1) . partLocal
 *
 * Wardrobe (outfits, props, headwear) and Henry's seat stay per-agent meshes under per-agent anchors that the
 * caller parents in the agent's host group; they are never instanced or shared.
 */

export type WorldRig = 'pivot' | 'instanced';
const RIG_KEY = 'permagent.world.rig';
/** The rig switch: `?worldRig=pivot|instanced`, then localStorage, default pivot. */
export function getWorldRig(): WorldRig {
  try {
    const q = new URLSearchParams(window.location.search).get('worldRig');
    if (q === 'pivot' || q === 'instanced') return q;
    const s = window.localStorage.getItem(RIG_KEY);
    if (s === 'pivot' || s === 'instanced') return s;
  } catch { /* storage unavailable */ }
  return 'pivot';
}

let latched: WorldRig | null = null;
/** The flag read once per page load (a storage change must not swap rigs and re-initialise the agents mid-session). */
export function latchedWorldRig(): WorldRig { return latched ??= getWorldRig(); }

/** Margin (m) the pick capsule keeps beyond the robot's rest bounds. */
const PICK_MARGIN = .02;

export interface RigSim { x: number; y: number; z: number; heading: number }

/** Patch a MeshPhysicalMaterial so its emissive comes from the per-instance `aEmissive` attribute. */
export function patchInstancedEyes(material: MeshPhysicalMaterial) {
  material.onBeforeCompile = shader => {
    shader.vertexShader = shader.vertexShader
      .replace('#include <common>', '#include <common>\nattribute vec3 aEmissive;\nvarying vec3 vEmissive;')
      .replace('#include <begin_vertex>', '#include <begin_vertex>\nvEmissive = aEmissive;');
    shader.fragmentShader = shader.fragmentShader
      .replace('#include <common>', '#include <common>\nvarying vec3 vEmissive;')
      .replace('vec3 totalEmissiveRadiance = emissive;', 'vec3 totalEmissiveRadiance = vEmissive;');
  };
  material.customProgramCacheKey = () => 'hero-eyes-instanced-v1';
}

interface RigMesh {
  mesh: InstancedMesh;
  /** Index into the blueprint parts, or -1 for the mouth. */
  partIndex: number;
  part: BlueprintPart | null;
  limb: boolean;
  caster: boolean;
  tint: boolean;
  emissive: InstancedBufferAttribute | null;
  /** The shadow-pass twin of a caster part: castShadow, roster-ordered slots for EVERY agent, never drawn in the main pass. */
  shadowOnly: boolean;
  /** Agent index per slot: in-view agents (main meshes) or every agent in roster order (shadow meshes). */
  slots: number[];
  scratch: number[];
  main: number;
  total: number;
  /** Per-agent world matrices, 16 floats each. */
  store: Float32Array;
  triangles: number;
  /** The geometry's bounding sphere: the main pass culls per part and agent exactly as three culls the pivot rig's meshes. */
  bound: Sphere;
}

export interface HeroRigCensus {
  meshes: number;
  /** Rig meshes drawing in the main pass / the shadow pass right now. */
  mainCalls: number; shadowCalls: number;
  mainTriangles: number; shadowTriangles: number;
}
export interface HeroRig {
  group: Group;
  ids: readonly string[];
  meshes: readonly InstancedMesh[];
  /** Per agent: parent `root` and `head` in the agent's host group, so wardrobe follows without being instanced. */
  anchors: readonly { root: Object3D; head: Object3D }[];
  proxies: readonly Mesh[];
  write(index: number, sim: RigSim, pose: AgentPose): void;
  setEyeState(index: number, live: boolean, state: string): void;
  /** Compact the main-pass slots to the agents in view and upload what changed. The shadow pass never depends on the view. */
  commit(frustum: Frustum): void;
  census(out?: HeroRigCensus): HeroRigCensus;
  wardrobe: { meshes: number; casters: number; triangles: number };
  dispose(): void;
}

const _pv = new Matrix4();
export function heroFrustum(camera: Camera, out = new Frustum(), scratch = _pv) {
  return out.setFromProjectionMatrix(scratch.multiplyMatrices(camera.projectionMatrix, camera.matrixWorldInverse));
}

const _host = new Matrix4(), _scale = new Matrix4(), _obj = new Matrix4(), _base = new Matrix4(), _piv = new Matrix4(), _tmp = new Matrix4();
const _q = new Quaternion(), _e = new Euler(), _p = new Vector3(), _s = new Vector3(), _one = new Vector3(1, 1, 1), _zero = new Quaternion();
const _sphere = new Sphere(), _color = new Color();

const tris = (g: BufferGeometry) => (g.index?.count ?? g.getAttribute('position').count) / 3;

/** A capsule sized from the blueprint's rest bounds times the agent's proportions (arms reach about 0.45 m, the head
 * about 1.77 m, both scaled per agent). Draws nothing (material.visible = false) but is hit by rays. */
export function createPickProxy(id: string, bounds: Box3, proportions: readonly [number, number, number], material = Object.assign(new MeshBasicMaterial(), { visible: false })) {
  const [px, py, pz] = proportions;
  const radius = Math.max(Math.max(-bounds.min.x, bounds.max.x) * px, Math.max(-bounds.min.z, bounds.max.z) * pz) + PICK_MARGIN;
  const bottom = bounds.min.y * py - PICK_MARGIN, top = bounds.max.y * py + PICK_MARGIN, height = Math.max(top - bottom, 2 * radius);
  const proxy = new Mesh(new CapsuleGeometry(radius, height - 2 * radius, 4, 12), material);
  proxy.name = `${id} pick proxy`;
  proxy.userData.agentId = id;
  proxy.position.y = bottom + height / 2;
  proxy.castShadow = false; proxy.receiveShadow = false;
  return proxy;
}

export function assembleHeroRig(blueprint: HeroBlueprint, ids: readonly string[]): HeroRig {
  const n = ids.length, group = new Group();
  group.name = 'Hero instanced rig';
  const identities = ids.map(heroIdentity);
  const sharedKeys: string[] = [], ownedMaterials: MeshPhysicalMaterial[] = [], ownedGeometries: BufferGeometry[] = [];
  const white = '#ffffff';
  let eyeMaterial: MeshPhysicalMaterial | null = null;
  const eyesFor = (source: MeshStandardMaterial) => {
    if (!eyeMaterial) { eyeMaterial = makeRobotMaterial(source, white); eyeMaterial.color.set(white); patchInstancedEyes(eyeMaterial); ownedMaterials.push(eyeMaterial); }
    return eyeMaterial;
  };
  const rigMeshes: RigMesh[] = [];
  const stores = new Map<number, Float32Array>(), materials = new Map<number, MeshPhysicalMaterial>();
  const eyeColors = ids.map(id => new Color(heroEyeColor(id)));
  const eyeLevel = ids.map(id => heroEyeIntensity(id, false, 'idle'));
  const fillIdentity = (rm: RigMesh) => {
    if (rm.tint) {
      rm.mesh.instanceColor!.needsUpdate = true;
      rm.slots.forEach((agent, slot) => {
        if (rm.part!.kind === 'ceramic') _color.set(identities[agent].ceramicTint); else _color.copy(eyeColors[agent]);
        rm.mesh.setColorAt(slot, _color);
      });
    }
    if (rm.emissive) {
      const a = rm.emissive.array as Float32Array;
      rm.slots.forEach((agent, slot) => { const c = eyeColors[agent], k = eyeLevel[agent]; a[slot * 3] = c.r * k; a[slot * 3 + 1] = c.g * k; a[slot * 3 + 2] = c.b * k; });
      rm.emissive.needsUpdate = true;
    }
  };
  const addMesh = (part: BlueprintPart | null, partIndex: number, shadowOnly = false) => {
    let geometry: BufferGeometry, material: MeshPhysicalMaterial | MeshBasicMaterial, emissive: InstancedBufferAttribute | null = null;
    if (!part) {
      geometry = new SphereGeometry(1, 24, 12); ownedGeometries.push(geometry);
      material = new MeshBasicMaterial({ color: '#b3e4d5' });
    } else if (part.kind === 'eyes') {
      // The eyes geometry gets a per-instance emissive attribute, so it must be rig-owned, never the loader's.
      geometry = part.geometry.clone(); ownedGeometries.push(geometry);
      emissive = new InstancedBufferAttribute(new Float32Array(n * 3), 3); geometry.setAttribute('aEmissive', emissive);
      material = eyesFor(part.source);
    } else {
      geometry = part.geometry;
      material = materials.get(partIndex) ?? acquireSharedMaterial(part.source, white, sharedKeys);
      materials.set(partIndex, material as MeshPhysicalMaterial);
    }
    const mesh = new InstancedMesh(geometry, material, n);
    mesh.name = `Hero rig ${shadowOnly ? 'shadow ' : ''}${part ? part.name : 'mouth'}`;
    mesh.count = 0; mesh.frustumCulled = false; mesh.matrixAutoUpdate = false;
    mesh.instanceMatrix.setUsage(DynamicDrawUsage);
    // The rig meshes' bounds go stale as agents move, and picking goes through the per-agent proxies instead.
    mesh.raycast = () => {};
    // Casting is done by the shadow twin, whose slots do not depend on the view.
    mesh.castShadow = shadowOnly; mesh.receiveShadow = !!part && !shadowOnly;
    const tint = !!part && part.kind !== 'shared' && !shadowOnly;
    if (tint) mesh.setColorAt(0, _color.set(white));
    const store = (!shadowOnly ? undefined : stores.get(partIndex)) ?? new Float32Array(n * 16);
    stores.set(partIndex, store);
    const rm: RigMesh = {
      mesh, partIndex, part, limb: !!part && /^(Arm|Leg)/.test(part.pivot), caster: shadowOnly, shadowOnly, tint, emissive, slots: [], scratch: [], main: 0, total: 0,
      store, triangles: tris(geometry), bound: (geometry.boundingSphere ?? geometry.computeBoundingSphere() ?? geometry.boundingSphere)!,
    };
    if (shadowOnly) {
      mesh.userData.dynamicInstances = true; mesh.userData.shadowCount = 0;
      // Drawn in the shadow pass only, for every robot (a low sun throws a long shadow from far outside the view).
      mesh.onBeforeShadow = () => { mesh.count = rm.total; };
      mesh.onAfterShadow = () => { mesh.count = 0; };
    }
    rigMeshes.push(rm); group.add(mesh);
  };
  blueprint.parts.forEach((part, i) => addMesh(part, i));
  addMesh(null, -1);
  blueprint.parts.forEach((part, i) => { if (part.castShadow) addMesh(part, i, true); });

  // Per-agent wardrobe, seat and pick proxies stay separate meshes under anchors.
  const wardrobes = ids.map(createAgentWardrobe);
  const anchors = ids.map((id, i) => {
    const root = new Object3D(), head = new Object3D();
    root.name = `${id} rig root`; head.name = `${id} rig head`;
    root.matrixAutoUpdate = false; head.matrixAutoUpdate = false;
    root.add(wardrobes[i].body); head.add(wardrobes[i].headwear);
    return { root, head };
  });
  const seats = new Map<number, ReturnType<typeof buildSeatedBody>>();
  ids.forEach((id, i) => { if (id === 'henry') { const seat = buildSeatedBody(); seats.set(i, seat); anchors[i].root.add(seat.body); } });
  const proxyMaterial = Object.assign(new MeshBasicMaterial(), { visible: false });
  const proxies = ids.map((id, i) => createPickProxy(id, blueprint.bounds, identities[i].proportions, proxyMaterial));
  const wardrobe = { meshes: 0, casters: 0, triangles: 0 };
  for (const w of wardrobes) for (const part of [w.body, w.headwear]) part.traverse(o => {
    if (!(o instanceof Mesh)) return;
    wardrobe.meshes++; wardrobe.triangles += tris(o.geometry); if (o.castShadow) wardrobe.casters++;
  });

  const seated = new Array<boolean>(n).fill(false);
  const pivotMatrix = {} as Record<HeroPivot, Matrix4>;
  for (const p of Object.keys(blueprint.pivots) as HeroPivot[]) pivotMatrix[p] = new Matrix4();
  const pivotNames = Object.keys(pivotMatrix) as HeroPivot[];
  const pivotOf = (pose: AgentPose, name: HeroPivot, out: Matrix4) => {
    const rest = blueprint.pivots[name];
    _e.set(rest.rotation.x, rest.rotation.y, rest.rotation.z, rest.rotation.order); _s.copy(rest.scale);
    switch (name) {
      case 'Arm.L': case 'Arm.R': { const a = pose.arms[name === 'Arm.L' ? 0 : 1]; _e.x = a.x; _e.z = a.z; break; }
      case 'Leg.L': case 'Leg.R': { const l = pose.legs[name === 'Leg.L' ? 0 : 1]; _e.x = l.x; _e.z = 0; _s.y = l.lift; break; }
      case 'Head': _e.x = pose.head.pitch; _e.y = pose.head.yaw; _e.z = pose.head.roll; break;
    }
    return out.compose(_p.copy(rest.position), _q.setFromEuler(_e), _s);
  };

  const write: HeroRig['write'] = (index, sim, pose) => {
    const [px, py, pz] = identities[index].proportions;
    _host.compose(_p.set(sim.x, sim.y, sim.z), _q.setFromAxisAngle(_s.set(0, 1, 0), sim.heading), _one);
    _scale.makeScale(px, py, pz);
    _obj.compose(_p.set(0, -pose.root.dip, 0), _q.setFromEuler(_e.set(pose.root.lean, 0, pose.root.roll, 'XYZ')), _one);
    _base.multiplyMatrices(_host, _scale).multiply(_obj);
    for (const name of pivotNames) {
      if (name === 'root') pivotMatrix[name].copy(_base);
      else pivotMatrix[name].multiplyMatrices(_base, pivotOf(pose, name, _piv));
    }
    seated[index] = pose.seated;
    for (const rm of rigMeshes) {
      if (rm.shadowOnly) continue; // shares its twin's store
      if (!rm.part) {
        _tmp.compose(_p.set(0, -.085, .307), _zero, _s.set(pose.mouth.w, pose.mouth.h, .013));
        _piv.multiplyMatrices(pivotMatrix.Head, _tmp);
      } else if (rm.part.headEyes) {
        _tmp.compose(_p.copy(rm.part.localPosition).setX(pose.eyesX), rm.part.localQuaternion, _s.copy(rm.part.localScale).setY(pose.eyesY));
        _piv.multiplyMatrices(pivotMatrix.Head, _tmp);
      } else _piv.multiplyMatrices(pivotMatrix[rm.part.pivot], rm.part.local);
      _piv.toArray(rm.store, index * 16);
    }
    // Wardrobe, headwear and the seat follow through the host group (their matrices are host-relative).
    _tmp.multiplyMatrices(_scale, _obj);
    anchors[index].root.matrix.copy(_tmp); anchors[index].root.matrixWorldNeedsUpdate = true;
    anchors[index].head.matrix.multiplyMatrices(_tmp, pivotOf(pose, 'Head', _piv));
    anchors[index].head.matrixWorldNeedsUpdate = true;
    const seat = seats.get(index); if (seat) seat.body.visible = pose.seated;
  };

  const setEyeState: HeroRig['setEyeState'] = (index, live, state) => {
    const level = heroEyeIntensity(ids[index], live, state);
    if (level === eyeLevel[index]) return;
    eyeLevel[index] = level;
    for (const rm of rigMeshes) if (rm.emissive) fillIdentity(rm);
  };

  /** three's own per-mesh test: the geometry's bounding sphere under the instance matrix (radius by the largest axis scale). */
  const partInView = (frustum: Frustum, rm: RigMesh, agent: number) => {
    const e = rm.store, o = agent * 16, c = rm.bound.center;
    const sx = e[o] * e[o] + e[o + 1] * e[o + 1] + e[o + 2] * e[o + 2], sy = e[o + 4] * e[o + 4] + e[o + 5] * e[o + 5] + e[o + 6] * e[o + 6], sz = e[o + 8] * e[o + 8] + e[o + 9] * e[o + 9] + e[o + 10] * e[o + 10];
    _sphere.center.set(e[o] * c.x + e[o + 4] * c.y + e[o + 8] * c.z + e[o + 12], e[o + 1] * c.x + e[o + 5] * c.y + e[o + 9] * c.z + e[o + 13], e[o + 2] * c.x + e[o + 6] * c.y + e[o + 10] * c.z + e[o + 14]);
    _sphere.radius = rm.bound.radius * Math.sqrt(Math.max(sx, sy, sz));
    return frustum.intersectsSphere(_sphere);
  };
  const commit: HeroRig['commit'] = frustum => {
    for (const rm of rigMeshes) {
      // Main meshes: the agents whose part is in view (per part, as the pivot rig is culled). Shadow twins: every agent, in
      // roster order, so panning never reorders slots.
      const next = rm.scratch; next.length = 0;
      if (rm.shadowOnly) { for (let i = 0; i < n; i++) if (!(rm.limb && seated[i])) next.push(i); }
      else for (let i = 0; i < n; i++) if (!(rm.limb && seated[i]) && partInView(frustum, rm, i)) next.push(i);
      let reordered = next.length !== rm.slots.length;
      for (let k = 0; !reordered && k < next.length; k++) if (next[k] !== rm.slots[k]) reordered = true;
      if (reordered) { rm.scratch = rm.slots; rm.slots = next; }
      const slots = rm.slots;
      rm.main = rm.shadowOnly ? 0 : slots.length; rm.total = slots.length;
      rm.mesh.count = rm.main;
      if (rm.shadowOnly) rm.mesh.userData.shadowCount = slots.length; else rm.mesh.visible = rm.main > 0;
      const array = rm.mesh.instanceMatrix.array as Float32Array;
      let changed = reordered;
      for (let k = 0; k < slots.length && !changed; k++) {
        const from = slots[k] * 16, to = k * 16;
        for (let e = 0; e < 16; e++) if (Math.abs(array[to + e] - rm.store[from + e]) > 1e-5) { changed = true; break; }
      }
      if (changed) {
        for (let k = 0; k < slots.length; k++) array.set(rm.store.subarray(slots[k] * 16, slots[k] * 16 + 16), k * 16);
        rm.mesh.instanceMatrix.needsUpdate = true;
      }
      if (reordered) fillIdentity(rm);
    }
  };

  const census: HeroRig['census'] = (c = { meshes: 0, mainCalls: 0, shadowCalls: 0, mainTriangles: 0, shadowTriangles: 0 }) => {
    c.meshes = rigMeshes.length; c.mainCalls = 0; c.shadowCalls = 0; c.mainTriangles = 0; c.shadowTriangles = 0;
    for (const rm of rigMeshes) {
      if (rm.main > 0) { c.mainCalls++; c.mainTriangles += rm.main * rm.triangles; }
      if (rm.shadowOnly && rm.total > 0) { c.shadowCalls++; c.shadowTriangles += rm.total * rm.triangles; }
    }
    return c;
  };

  const dispose = () => {
    for (const rm of rigMeshes) rm.mesh.dispose();
    ownedGeometries.forEach(g => g.dispose());
    ownedMaterials.forEach(m => m.dispose());
    rigMeshes.forEach(rm => { if (!rm.part) (rm.mesh.material as MeshBasicMaterial).dispose(); });
    releaseSharedMaterials(sharedKeys);
    wardrobes.forEach(w => { w.materials.forEach(m => m.dispose()); finishDetails(w.body); finishDetails(w.headwear); });
    seats.forEach(seat => { finishDetails(seat.body); seat.materials.forEach(m => m.dispose()); });
    proxies.forEach(p => p.geometry.dispose()); proxyMaterial.dispose();
  };

  // Rest pose until the first write.
  return { group, ids, meshes: rigMeshes.map(rm => rm.mesh), anchors, proxies, write, setEyeState, commit, census, wardrobe, dispose };
}
