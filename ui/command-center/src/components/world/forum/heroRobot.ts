import { BufferGeometry, Group, Material, Mesh, MeshBasicMaterial, MeshPhysicalMaterial, MeshStandardMaterial, Object3D, SphereGeometry } from 'three';
import { createAgentWardrobe } from './agentWardrobe';
import { heroNode, replaceFixedHeroMouth } from './heroRig';
import type { AgentPose } from './agentPose';
import { DetailBuilder, finishDetails, material } from './habitatGeometry';
import { acquireSharedMaterial, cloneHeroAsset, heroEyeColor, heroEyeIntensity, heroIdentity, heroProportionsOf, makeRobotMaterial, releaseSharedMaterials, sharedRobotMaterialCount } from './heroBlueprint';
import { assembleAgentV4, releaseAgentV4Materials } from './agentV4';
import type { OpticShaderBinding } from './heroOptic';

export { sharedRobotMaterialCount };
export const HERO_KIT_URL = `${import.meta.env.BASE_URL}world/garden-hero/hero-kit-v3b.glb?v=e114f28bedaa`;
export const AGENT_V4_KIT_URL = `${import.meta.env.BASE_URL}world/agents-v4/agents-v4.glb?v=3699f61e8261`;
const HERO_MANIFEST_URL = `${import.meta.env.BASE_URL}world/garden-hero/manifest.json`;
const AGENTS_V4_MANIFEST_URL = `${import.meta.env.BASE_URL}world/agents-v4/manifest.json`;

export type WorldAgents = 'v3' | 'v4';
/** Agent kit switch for development only: `?worldAgents=v3` selects the old robots. A stored value is
 * deliberately ignored, so an old experiment in localStorage can never bring them back. Default v4. */
export function getWorldAgents(): WorldAgents {
  try {
    const q = new URLSearchParams(window.location.search).get('worldAgents');
    if (q === 'v3' || q === 'v4') return q;
  } catch { /* no location */ }
  return 'v4';
}
/** A retry asks for a different URL, so it can never join (or reuse the cached failure of) the request that hung. */
export const withKitAttempt = (url: string, attempt: number) => (attempt > 0 ? `${url}${url.includes('?') ? '&' : '?'}retry=${attempt}` : url);
/** The URL of the agent kit the garden currently uses. It changes only after that kit failed or hung, and
 * the portraits and the Agora follow it, so every surface shares the one kit copy that actually loaded. */
let agentKitAttempt = 0;
export const setAgentKitAttempt = (attempt: number) => { agentKitAttempt = attempt; };
export const agentKitUrl = (attempt = agentKitAttempt) => withKitAttempt(getWorldAgents() === 'v4' ? AGENT_V4_KIT_URL : HERO_KIT_URL, attempt);
export const heroKitManifestUrl = () => HERO_MANIFEST_URL;
export const agentsKitManifestUrl = () => AGENTS_V4_MANIFEST_URL;
export function acceptsHeroKitManifestVersion(version: string | undefined) {
  return !!version && (version.startsWith('hero-kit-v1.1') || version.startsWith('hero-kit-v2') || version === 'hero-kit-v3b');
}
export function acceptsAgentsKitManifestVersion(version: string | undefined) {
  return !!version && version.startsWith('agents-kit-v4');
}

export type HeroRobotParts = {
  object: Object3D;
  /** Every material the body uses (shared and per-agent). Release with disposeHeroRobot. */
  materials: Material[];
  /** Materials owned by this robot alone (the Eyes, whose emissive state differs per agent). */
  ownMaterials: Material[];
  sharedKeys: string[];
  geometries: BufferGeometry[];
  wardrobe: ReturnType<typeof createAgentWardrobe>;
  head: Object3D | undefined;
  limbs: (Object3D | undefined)[];
  eyes: Mesh[];
  mouth: Mesh;
  seatedBody: Group;
  seatMaterials: MeshStandardMaterial[];
  /** Pose and state updates for the sculpted face and optional shader. */
  opticBinding?: OpticShaderBinding;
};

export type WorldOpticMode = 'expressive' | 'legacy' | 'shader';
/** Keep the older face renderers available for comparison. */
export function getWorldOpticMode(): WorldOpticMode {
  try {
    const mode = new URLSearchParams(window.location.search).get('worldOptic');
    if (mode === 'shader' || mode === 'legacy') return mode;
  } catch { /* no location during server rendering */ }
  return 'expressive';
}

/** Henry's seated pose and chair. Built for Henry only by the instanced rig (the pivot rig builds it for every robot). */
export function buildSeatedBody() {
  const seatBuilder = new DetailBuilder();
  const seatWood = material('#73543b');
  const seatCeramic = material('#e5decc', .4);
  const seatJoint = material('#354345', .4, .3);
  for (const x of [-.125, .125]) {
    seatBuilder.tube([[x, .68, 0], [x, .50, .31]], .075, seatCeramic);
    seatBuilder.sphere([x, .50, .31], [.08, .075, .08], seatJoint);
    seatBuilder.tube([[x, .50, .31], [x, .12, .37]], .068, seatCeramic);
    seatBuilder.box([x, .065, .43], [.18, .10, .28], seatCeramic);
  }
  for (const side of [-1, 1]) {
    seatBuilder.sphere([side * .29, 1.065, 0], [.10, .10, .10], seatJoint);
    seatBuilder.tube([[side * .29, 1.06, 0], [side * .37, .85, .20]], .072, seatCeramic);
    seatBuilder.sphere([side * .37, .85, .20], [.082, .078, .082], seatJoint);
    seatBuilder.tube([[side * .37, .85, .20], [side * .30, 1.055, .71]], .071, seatCeramic);
    seatBuilder.sphere([side * .30, 1.055, .71], [.072, .045, .055], seatJoint);
    seatBuilder.sphere([side * .30, 1.067, .78], [.103, .041, .10], seatCeramic);
    for (let finger = 0; finger < 4; finger++) seatBuilder.sphere([side * .30 + (finger - 1.5) * .045, 1.06, .867], [.019, .027, .064], seatCeramic);
    seatBuilder.sphere([side * .411, 1.058, .78], [.034, .03, .065], seatCeramic);
  }
  seatBuilder.cylinder([0, .61, -.08], .34, .09, seatWood);
  seatBuilder.box([0, .92, -.30], [.61, .53, .065], seatWood);
  for (const x of [-.24, .24]) for (const z of [-.24, .15]) seatBuilder.cylinder([x, .29, z], .028, .58, seatJoint);
  const seatedBody = seatBuilder.finish('Seated pose and chair');
  seatedBody.visible = false;
  return { body: seatedBody, materials: [seatWood, seatCeramic, seatJoint] as MeshStandardMaterial[] };
}

/**
 * The one hero body builder used by both the World agents and their desk
 * portraits. Identity wardrobe, trim and accessory variants must stay on this
 * seam so the two surfaces cannot drift into different characters again.
 */
export function assembleHeroRobot(scene: Object3D, id: string): HeroRobotParts {
  const object = cloneHeroAsset(scene, 'robot');
  const materials: Material[] = [];
  const ownMaterials: Material[] = [];
  const sharedKeys: string[] = [];
  const perSource = new Map<string, MeshPhysicalMaterial>();
  const geometries: BufferGeometry[] = [];
  const wardrobe = createAgentWardrobe(id);
  object.traverse(object3d => {
    if (!(object3d instanceof Mesh)) return;
    const sourceMaterials = Array.isArray(object3d.material) ? object3d.material : [object3d.material];
    object3d.castShadow = sourceMaterials.some(material => material.name.startsWith('Ceramic'));
    const copy = (source: MeshStandardMaterial) => {
      const ceramicTint = heroIdentity(id).ceramicTint;
      if (!source.name.startsWith('Eyes')) {
        const shared = acquireSharedMaterial(source, ceramicTint, sharedKeys);
        materials.push(shared);
        return shared;
      }
      const key = `${source.uuid}|`;
      const memo = perSource.get(key);
      if (memo) return memo;
      const cloned = makeRobotMaterial(source, ceramicTint);
      materials.push(cloned);
      perSource.set(key, cloned);
      ownMaterials.push(cloned);
      return cloned;
    };
    object3d.material = Array.isArray(object3d.material)
      ? object3d.material.map(material => copy(material as MeshStandardMaterial))
      : copy(object3d.material as MeshStandardMaterial);
  });
  const head = heroNode(object, 'Head');
  object.add(wardrobe.body);
  head?.add(wardrobe.headwear);
  if (head) {
    const mouthGeometry = replaceFixedHeroMouth(head);
    if (mouthGeometry) geometries.push(mouthGeometry);
  }
  const mouth = new Mesh(new SphereGeometry(1, 24, 12), new MeshBasicMaterial({ color: '#b3e4d5' }));
  mouth.name = 'Voice-synchronized mouth';
  mouth.position.set(0, -.085, .307);
  mouth.scale.set(.055, .004, .013);
  head?.add(mouth);

  const { body: seatedBody, materials: seatMaterials } = buildSeatedBody();
  object.add(seatedBody);
  const limbs = ['Arm.L', 'Arm.R', 'Leg.L', 'Leg.R'].map(name => heroNode(object, name));
  const eyes: Mesh[] = [];
  head?.traverse(object3d => {
    if (object3d instanceof Mesh && (object3d.material as MeshStandardMaterial).name?.startsWith('Eyes')) eyes.push(object3d);
  });
  return { object, materials, ownMaterials, sharedKeys, geometries, wardrobe, head, limbs, eyes, mouth, seatedBody, seatMaterials };
}

export function disposeHeroRobot(robot: HeroRobotParts) {
  robot.ownMaterials.forEach(material => {
    if (material instanceof MeshPhysicalMaterial && material.emissiveMap) material.emissiveMap.dispose();
  });
  robot.ownMaterials.forEach(material => material.dispose());
  releaseAgentV4Materials(robot.sharedKeys);
  releaseSharedMaterials(robot.sharedKeys);
  robot.geometries.forEach(geometry => geometry.dispose());
  robot.wardrobe.materials.forEach(material => material.dispose());
  finishDetails(robot.wardrobe.body);
  finishDetails(robot.wardrobe.headwear);
  finishDetails(robot.seatedBody);
  robot.seatMaterials.forEach(material => material.dispose());
  robot.mouth.geometry.dispose();
  (robot.mouth.material as MeshBasicMaterial).dispose();
}

export const heroProportions = heroProportionsOf;

export function setHeroEyeMaterial(robot: HeroRobotParts, id: string, live: boolean, state: string) {
  const eyeColor = heroEyeColor(id);
  const intensity = heroEyeIntensity(id, live, state);
  if (robot.opticBinding) {
    robot.opticBinding.updateState(eyeColor, intensity);
    return;
  }
  robot.materials.forEach(material => {
    if (material instanceof MeshStandardMaterial && material.name.startsWith('Eyes')) {
      material.color.set(eyeColor);
      material.emissive.set(eyeColor);
      material.emissiveIntensity = intensity;
    } else if (material instanceof MeshPhysicalMaterial && material.name.startsWith('Faceplate') && material.emissiveMap) {
      material.emissive.set(eyeColor);
      material.emissiveIntensity = intensity;
    }
  });
}

/** The identity seam for the World and its portraits (the Object3D-tree assembler). */
export function buildHeroRobot(scene: Object3D, id: string): HeroRobotParts {
  if (getWorldAgents() === 'v4' && heroNode(scene, `wardrobe.${id}`)) return assembleAgentV4(scene, id, getWorldOpticMode());
  return assembleHeroRobot(scene, id);
}

/**
 * The pivot-rig adapter: writes an AgentPose onto this robot's joints. The
 * simulation root (position, heading, ring, nameplate, collision) is the
 * caller's; lean and dip are presentation offsets on the robot's own object,
 * so they never move the camera, ring or collision body. Defensive about
 * missing parts (test doubles build robots without joints).
 */
export function applyPoseToPivots(robot: HeroRobotParts, pose: AgentPose) {
  const { object, limbs, head, eyes, mouth, seatedBody } = robot;
  object.position.y = -pose.root.dip;
  object.rotation.x = pose.root.lean;
  object.rotation.z = pose.root.roll;
  if (seatedBody) seatedBody.visible = pose.seated;
  if (limbs) for (let i = 0; i < 4; i++) {
    const limb = limbs[i];
    if (!limb) continue;
    limb.visible = !pose.seated;
    if (i < 2) { limb.rotation.x = pose.arms[i].x; limb.rotation.z = pose.arms[i].z; }
    else { limb.rotation.x = pose.legs[i - 2].x; limb.rotation.z = 0; limb.scale.y = pose.legs[i - 2].lift; }
  }
  if (head) { head.rotation.y = pose.head.yaw; head.rotation.x = pose.head.pitch; head.rotation.z = pose.head.roll; }
  if (robot.opticBinding) robot.opticBinding.updatePose(pose);
  else if (eyes) for (const eye of eyes) { eye.scale.y = pose.eyesY; eye.position.x = pose.eyesX; }
  if (mouth && !robot.opticBinding) {
    const base = object.userData.mouthBaseScale as { x?: number } | undefined;
    const scale = base?.x && base.x > 0 ? base.x / .055 : 1;
    mouth.scale.set(pose.mouth.w * scale, pose.mouth.h * scale, .013);
  }
}
