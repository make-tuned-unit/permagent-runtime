import { BufferGeometry, Box3, Euler, Matrix4, Mesh, MeshPhysicalMaterial, MeshStandardMaterial, Object3D, Quaternion, Vector3 } from 'three';
import { stationFor } from './habitatLayout';
import { AGENT_LOOK, type AgentLookId } from '../shared/agentLook';
import { cutHeroMouthGeometry, heroNode } from './heroRig';

/**
 * The hero kit's rig, read once per kit scene (design 3, "Instanced rig"). Both assemblers read it:
 * `assembleHeroRobot` (an Object3D tree: portraits and the pivot rig) and `assembleHeroRig` (instanced, all agents).
 *
 * Everything that differs per agent is a row of `HERO_IDENTITY` (data, not branches), so the character redesign
 * (per-agent proportions, materials, optics, Blender garments and props) adds or edits rows. Outfits, props and
 * headwear are NOT part of the blueprint: they stay per-agent meshes (agentWardrobe), never instanced or shared.
 */

export type HeroPivot = 'root' | 'Arm.L' | 'Arm.R' | 'Head' | 'Leg.L' | 'Leg.R';
export const HERO_PIVOTS: readonly HeroPivot[] = ['root', 'Arm.L', 'Arm.R', 'Head', 'Leg.L', 'Leg.R'];

export interface HeroIdentity {
  ceramicTint: string;
  /** Eye colour override; null means the agent's AGENT_LOOK optic hue. */
  eyeColor: string | null;
  proportions: [number, number, number];
  /** Eye emissive intensity when working and live, and otherwise. */
  eyeIntensity: { working: number; rest: number };
}
const BASE_IDENTITY: HeroIdentity = { ceramicTint: '#eee5d0', eyeColor: null, proportions: [1, 1, 1], eyeIntensity: { working: .8, rest: .6 } };
/** One row per agent that differs from the base row. */
export const HERO_IDENTITY: Record<string, Partial<HeroIdentity>> = {
  strix: { ceramicTint: '#a6b0ac', proportions: [1.1, 1.04, 1.05] },
  forecaster: { ceramicTint: '#d3dfe0' },
  picker: { ceramicTint: '#e2d4b5', proportions: [1, .95, 1] },
  reader: { proportions: [.94, 1.02, .96] },
  librarian: { proportions: [1, 1.07, 1] },
};
export function heroIdentity(id: string): HeroIdentity { return { ...BASE_IDENTITY, ...HERO_IDENTITY[id] }; }
/** A fresh array, as the pre-blueprint heroProportions returned (callers may keep or mutate it). */
export const heroProportionsOf = (id: string): [number, number, number] => [...heroIdentity(id).proportions];
/** The optic (eye) colour: the agent's `AGENT_LOOK` optic hue on every rig (never its trim/station colour). */
export const heroEyeColor = (id: string) => heroIdentity(id).eyeColor ?? AGENT_LOOK[id as AgentLookId]?.optic.hue ?? stationFor(id).color;
export function heroEyeIntensity(id: string, live: boolean, state: string) {
  const { working, rest } = heroIdentity(id).eyeIntensity;
  return live && state === 'working' ? working : rest;
}

export function cloneHeroAsset(scene: Object3D, name: string) {
  const original = scene.getObjectByName(name);
  if (!original) throw new Error(`Hero kit missing ${name}`);
  const copy = original.clone(true);
  copy.position.set(0, 0, 0);
  copy.traverse(object => {
    if (object instanceof Mesh) {
      object.castShadow = true;
      object.receiveShadow = true;
    }
  });
  return copy;
}

// ---- Shared, reference-counted robot materials (budget triage 2026-11-30) ----
// Only the Ceramic tint and the Eyes emissive differ between agents, so every other material is one shared instance,
// and the Ceramic is shared per tint. The instanced rig acquires a white Ceramic and tints per instance.
const sharedRobotMaterials = new Map<string, { material: MeshPhysicalMaterial; refs: number }>();
export const sharedRobotMaterialCount = () => sharedRobotMaterials.size;

export function makeRobotMaterial(source: MeshStandardMaterial, ceramicTint: string) {
  const cloned = new MeshPhysicalMaterial({
    name: source.name,
    color: source.color,
    map: source.map,
    normalMap: source.normalMap,
    roughnessMap: source.roughnessMap,
    metalnessMap: source.metalnessMap,
    roughness: source.roughness,
    metalness: source.metalness,
    transparent: source.transparent,
    opacity: source.opacity,
    alphaTest: source.alphaTest,
    side: source.side,
    depthWrite: source.depthWrite,
    depthTest: source.depthTest,
  });
  if (cloned.name.startsWith('Ceramic')) {
    cloned.color.set(ceramicTint);
    cloned.roughness = .28;
    cloned.clearcoat = .34;
    cloned.clearcoatRoughness = .22;
    cloned.ior = 1.46;
  } else if (cloned.name.startsWith('Faceplate')) {
    cloned.color.set('#07141a');
    cloned.roughness = .24;
    cloned.clearcoat = .18;
    cloned.clearcoatRoughness = .3;
  }
  cloned.needsUpdate = true;
  return cloned;
}
/** Acquire the shared material for a source; `keys` collects the registry key for releaseSharedMaterials. */
export function acquireSharedMaterial(source: MeshStandardMaterial, ceramicTint: string, keys: string[]) {
  const key = `${source.uuid}|${source.name.startsWith('Ceramic') ? ceramicTint : ''}`;
  const shared = sharedRobotMaterials.get(key);
  keys.push(key);
  if (shared) { shared.refs++; return shared.material; }
  const material = makeRobotMaterial(source, ceramicTint);
  sharedRobotMaterials.set(key, { material, refs: 1 });
  return material;
}
export function releaseSharedMaterials(keys: string[]) {
  for (const key of keys.splice(0)) {
    const shared = sharedRobotMaterials.get(key);
    if (shared && --shared.refs <= 0) { shared.material.dispose(); sharedRobotMaterials.delete(key); }
  }
}

// ---- The blueprint ----
export interface BlueprintPart {
  name: string;
  pivot: HeroPivot;
  /** Mesh matrix relative to its pivot at rest. */
  local: Matrix4;
  localPosition: Vector3; localQuaternion: Quaternion; localScale: Vector3;
  geometry: BufferGeometry;
  source: MeshStandardMaterial;
  kind: 'ceramic' | 'eyes' | 'shared';
  castShadow: boolean;
  /** The Head eyes mesh: the pose's eyesX / eyesY apply to it only. */
  headEyes: boolean;
  triangles: number;
}
export interface BlueprintPivot { position: Vector3; rotation: Euler; scale: Vector3 }
export interface HeroBlueprint {
  parts: BlueprintPart[];
  pivots: Record<HeroPivot, BlueprintPivot>;
  /** Rest bounds of the whole robot in robot space (before proportions): pick proxies and culling are sized from it. */
  bounds: Box3;
  /** The mouth-cut brass geometry, cut once (id independent), owned by the blueprint. */
  ownedGeometries: BufferGeometry[];
  dispose(): void;
}

const tris = (g: BufferGeometry) => (g.index?.count ?? g.getAttribute('position').count) / 3;

export function buildHeroBlueprint(scene: Object3D): HeroBlueprint {
  const robot = cloneHeroAsset(scene, 'robot');
  if (robot.rotation.x || robot.rotation.y || robot.rotation.z || robot.scale.x !== 1 || robot.scale.y !== 1 || robot.scale.z !== 1) throw new Error('Hero kit robot root must have an identity rest rotation and scale');
  robot.updateMatrixWorld(true);
  const nodes = new Map<HeroPivot, Object3D>([['root', robot]]);
  const pivots = {} as Record<HeroPivot, BlueprintPivot>;
  for (const name of HERO_PIVOTS) {
    const node = name === 'root' ? robot : heroNode(robot, name);
    if (!node) throw new Error(`Hero kit missing ${name}`);
    if (node !== robot && node.parent !== robot) throw new Error(`Hero pivot ${name} must be a direct child of the robot`);
    nodes.set(name, node);
    pivots[name] = { position: node.position.clone(), rotation: node.rotation.clone(), scale: node.scale.clone() };
  }
  const pivotOf = (mesh: Object3D): HeroPivot => {
    for (let node: Object3D | null = mesh; node && node !== robot; node = node.parent) for (const [name, pivot] of nodes) if (name !== 'root' && pivot === node) return name;
    return 'root';
  };
  const ownedGeometries: BufferGeometry[] = [];
  const parts: BlueprintPart[] = [];
  const inverse = new Matrix4(), bounds = new Box3(), restM = new Matrix4(), box = new Box3();
  robot.traverse(node => {
    if (!(node instanceof Mesh)) return;
    const sources = Array.isArray(node.material) ? node.material : [node.material];
    if (sources.length !== 1) throw new Error('Hero kit parts must have exactly one material');
    const source = sources[0] as MeshStandardMaterial, pivot = pivotOf(node);
    const local = inverse.copy(nodes.get(pivot)!.matrixWorld).invert().multiply(node.matrixWorld).clone();
    const part: BlueprintPart = {
      name: node.userData.name ?? node.name, pivot, local,
      localPosition: new Vector3(), localQuaternion: new Quaternion(), localScale: new Vector3(),
      geometry: node.geometry, source,
      kind: source.name.startsWith('Ceramic') ? 'ceramic' : source.name.startsWith('Eyes') ? 'eyes' : 'shared',
      castShadow: source.name.startsWith('Ceramic'),
      headEyes: pivot === 'Head' && source.name.startsWith('Eyes'),
      triangles: 0,
    };
    local.decompose(part.localPosition, part.localQuaternion, part.localScale);
    // The pose's eyesX / eyesY replace the eye mesh's own local x position and y scale, which equals the
    // head-relative decomposition only when the eyes are a direct child of the Head pivot.
    if (part.headEyes && node.parent !== nodes.get('Head')) throw new Error('Hero kit eyes must be a direct child of the Head pivot');
    if (pivot === 'Head' && part.name === 'Head_Brass • brushed hardware') {
      const cut = cutHeroMouthGeometry(node);
      part.geometry = cut; ownedGeometries.push(cut);
    }
    part.triangles = tris(part.geometry);
    part.geometry.computeBoundingBox();
    const rest = pivots[pivot];
    restM.compose(rest.position, new Quaternion().setFromEuler(rest.rotation), rest.scale).multiply(local);
    bounds.union(box.copy(part.geometry.boundingBox!).applyMatrix4(restM));
    parts.push(part);
  });
  return { parts, pivots, bounds, ownedGeometries, dispose() { ownedGeometries.splice(0).forEach(g => g.dispose()); } };
}
