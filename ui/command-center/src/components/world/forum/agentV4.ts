import {
  Box3,
  BufferGeometry,
  CanvasTexture,
  Group,
  Material,
  Matrix4,
  Mesh,
  MeshBasicMaterial,
  MeshPhysicalMaterial,
  MeshStandardMaterial,
  Object3D,
  SphereGeometry,
  SRGBColorSpace,
  Vector2,
  Vector3,
} from 'three';
import type { HeroRobotParts } from './heroRobot';
import { AGENT_LOOK, type AgentLookId, type AgentOptic, type OpticShape } from '../shared/agentLook';
import { acquireSharedMaterial, cloneHeroAsset, heroEyeColor, heroEyeIntensity, heroIdentity, makeRobotMaterial } from './heroBlueprint';
import { opticPose, patchAgentOpticMaterial } from './heroOptic';
import type { WorldOpticMode } from './heroRobot';
import { createAgentExpression } from './agentExpression';
import { heroNode } from './heroRig';

type Ctx2D = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

const ceramicById = new Map<string, { material: MeshPhysicalMaterial; refs: number }>();

function acquireCeramicForAgent(source: MeshStandardMaterial, id: string, tint: string) {
  const hit = ceramicById.get(id);
  if (hit) {
    hit.refs += 1;
    return hit.material;
  }
  const material = makeRobotMaterial(source, tint);
  ceramicById.set(id, { material, refs: 1 });
  return material;
}

function releaseCeramicForAgent(id: string) {
  const hit = ceramicById.get(id);
  if (!hit) return;
  hit.refs -= 1;
  if (hit.refs <= 0) {
    hit.material.dispose();
    ceramicById.delete(id);
  }
}

function roundedRectPath(ctx: Ctx2D, x: number, y: number, w: number, h: number, r: number) {
  const rr = Math.max(0, Math.min(r, Math.min(w, h) * 0.5));
  ctx.beginPath();
  ctx.moveTo(x + rr, y);
  ctx.arcTo(x + w, y, x + w, y + h, rr);
  ctx.arcTo(x + w, y + h, x, y + h, rr);
  ctx.arcTo(x, y + h, x, y, rr);
  ctx.arcTo(x, y, x + w, y, rr);
  ctx.closePath();
}

function fillRoundedRect(ctx: Ctx2D, x: number, y: number, w: number, h: number, r: number) {
  roundedRectPath(ctx, x, y, w, h, r);
  ctx.fill();
}

function strokeCircle(ctx: Ctx2D, x: number, y: number, r: number, width: number) {
  ctx.lineWidth = width;
  ctx.beginPath();
  ctx.arc(x, y, r, 0, Math.PI * 2);
  ctx.stroke();
}

function drawOpticShape(ctx: Ctx2D, shape: OpticShape, center: Vector2, halfW: number, halfH: number, rightEye: boolean, optic: AgentOptic) {
  const { x, y } = center;
  switch (shape) {
    case 'pill':
      fillRoundedRect(ctx, x - halfW, y - halfH, halfW * 2, halfH * 2, Math.min(halfW, halfH));
      break;
    case 'round':
      ctx.beginPath();
      ctx.arc(x, y, Math.min(halfW, halfH), 0, Math.PI * 2);
      ctx.fill();
      if (optic.pupil) {
        ctx.fillStyle = 'rgba(0,0,0,0.65)';
        ctx.beginPath();
        ctx.arc(x, y, Math.min(halfW, halfH) * optic.pupil, 0, Math.PI * 2);
        ctx.fill();
        ctx.fillStyle = '#ffffff';
      }
      break;
    case 'slit':
      fillRoundedRect(ctx, x - halfW, y - Math.max(1, halfH * 0.35), halfW * 2, Math.max(2, halfH * 0.7), halfH * 0.35);
      break;
    case 'square':
      fillRoundedRect(ctx, x - halfW, y - halfH, halfW * 2, halfH * 2, Math.min(halfW, halfH) * (optic.extra?.corner ?? 0.2));
      break;
    case 'ring': {
      const r = Math.min(halfW, halfH);
      strokeCircle(ctx, x, y, r, Math.max(1.5, (optic.ring ?? 0.01) * 220));
      const pupil = (rightEye && optic.extra?.pupilWorking) ? optic.extra.pupilWorking * 220 : (optic.pupil ?? 0.35) * r;
      ctx.beginPath();
      ctx.arc(x, y, Math.max(1.3, pupil), 0, Math.PI * 2);
      ctx.fill();
      break;
    }
    case 'band':
      fillRoundedRect(ctx, x - halfW, y - halfH, halfW * 2, halfH * 2, halfH * 0.4);
      break;
    case 'triad': {
      const r = Math.max(1.8, Math.min(halfW, halfH) * 0.55);
      for (const dx of [-r * 1.5, 0, r * 1.5]) {
        ctx.beginPath();
        ctx.arc(x + dx, y, r, 0, Math.PI * 2);
        ctx.fill();
      }
      break;
    }
    case 'grid': {
      const px = Math.max(2, (optic.extra?.grid?.px ?? 0.03) * 210);
      const gap = Math.max(1.5, (optic.extra?.grid?.gap ?? 0.01) * 210);
      for (let row = -1; row <= 1; row++) for (let col = -1; col <= 1; col++) {
        fillRoundedRect(ctx, x + col * (px + gap) - px * 0.5, y + row * (px + gap) - px * 0.5, px, px, 1.2);
      }
      break;
    }
    case 'ringFill': {
      const r = Math.min(halfW, halfH);
      strokeCircle(ctx, x, y, r, Math.max(1.5, (optic.ring ?? 0.01) * 220));
      const [rest] = optic.extra?.fill ?? [0.5];
      const fill = rightEye ? rest : 0.25;
      const h = r * 2 * Math.min(1, Math.max(0, fill));
      ctx.fillRect(x - r, y + r - h, r * 2, h);
      break;
    }
    case 'orbit': {
      const r = Math.min(halfW, halfH);
      strokeCircle(ctx, x, y, r, Math.max(1.4, (optic.ring ?? 0.008) * 220));
      const orbit = optic.extra?.orbit ?? [0.05, 0.03, 0];
      const or = Math.max(2, orbit[0] * 220);
      const angle = orbit[2] * Math.PI * 2;
      ctx.beginPath();
      ctx.arc(x + Math.cos(angle) * or, y + Math.sin(angle) * or, Math.max(1.8, orbit[1] * 160), 0, Math.PI * 2);
      ctx.fill();
      break;
    }
  }
}

function applyLidCut(ctx: Ctx2D, center: Vector2, halfW: number, halfH: number, lidRest: number) {
  if (lidRest <= 0) return;
  const cut = Math.max(0, Math.min(1, lidRest)) * halfH * 2;
  ctx.clearRect(center.x - halfW - 2, center.y - halfH - 2, halfW * 2 + 4, cut + 2);
}

function createFaceTexture(id: string): CanvasTexture | null {
  const look = AGENT_LOOK[id as AgentLookId];
  if (!look) return null;
  const maybeCanvas = typeof document !== 'undefined'
    ? document.createElement('canvas')
    : (typeof OffscreenCanvas !== 'undefined' ? new OffscreenCanvas(192, 128) : null);
  if (!maybeCanvas) {
    const texture = new CanvasTexture({ width: 192, height: 128 } as unknown as HTMLCanvasElement);
    texture.flipY = false;
    texture.colorSpace = SRGBColorSpace;
    texture.needsUpdate = true;
    return texture;
  }
  maybeCanvas.width = 192;
  maybeCanvas.height = 128;
  const ctx = maybeCanvas.getContext('2d');
  if (!ctx) {
    const texture = new CanvasTexture(maybeCanvas);
    texture.flipY = false;
    texture.colorSpace = SRGBColorSpace;
    texture.needsUpdate = true;
    return texture as unknown as CanvasTexture;
  }

  ctx.fillStyle = '#000000';
  ctx.fillRect(0, 0, maybeCanvas.width, maybeCanvas.height);
  ctx.fillStyle = '#ffffff';
  ctx.strokeStyle = '#ffffff';
  ctx.translate(maybeCanvas.width * 0.5, maybeCanvas.height * 0.5);
  ctx.rotate(-look.optic.slant);

  const px = 220;
  const halfW = Math.max(2, look.optic.w * px);
  const halfH = Math.max(2, look.optic.h * px);
  const offsetX = look.optic.x * px;
  const eyes = offsetX < 1 ? [new Vector2(0, 0)] : [new Vector2(-offsetX, 0), new Vector2(offsetX, 0)];
  eyes.forEach((center, i) => {
    drawOpticShape(ctx, look.optic.shape, center, halfW, halfH, i === 1, look.optic);
    const lid = Array.isArray(look.optic.lidRest) ? (look.optic.lidRest[i] ?? 0) : look.optic.lidRest;
    applyLidCut(ctx, center, halfW, halfH, lid);
  });

  if (look.optic.flags & 1) {
    const y = -(look.optic.extra?.beamY ?? 0.045) * px;
    const half = (look.optic.extra?.beamHalf ?? 0.12) * px;
    const thick = Math.max(1.2, (look.optic.extra?.beamThickness ?? 0.003) * px);
    fillRoundedRect(ctx, -half, y - thick, half * 2, thick * 2, thick);
  }
  if (look.optic.flags & 2) {
    const dot = look.optic.extra?.dot ?? [0, 0, 0.007];
    ctx.beginPath();
    ctx.arc(dot[0] * px, -dot[1] * px, Math.max(1.8, dot[2] * px), 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.setTransform(1, 0, 0, 1, 0, 0);

  const texture = new CanvasTexture(maybeCanvas);
  texture.flipY = false;
  texture.colorSpace = SRGBColorSpace;
  texture.needsUpdate = true;
  return texture as unknown as CanvasTexture;
}

function pivotForWardrobeNode(object: Object3D, nodeName: string) {
  const parts = nodeName.split('.');
  if (parts.length < 3) return null;
  const pivotName = parts.slice(1, -1).join('.');
  if (pivotName === 'root') return object;
  if (pivotName === 'Head' || pivotName === 'Arm.L' || pivotName === 'Arm.R' || pivotName === 'Leg.L' || pivotName === 'Leg.R') {
    return heroNode(object, pivotName);
  }
  if (pivotName === 'Loupe' || pivotName === 'reader.Loupe') return heroNode(object, 'Head');
  if (pivotName === 'Diptych' || pivotName === 'council.Diptych') return heroNode(object, 'Arm.L');
  return null;
}

function faceplateBoundsInHeadSpace(head: Object3D | undefined): Box3 | null {
  if (!head) return null;
  const faceplates: Mesh[] = [];
  head.traverse(node => {
    if (!(node instanceof Mesh)) return;
    const source = Array.isArray(node.material) ? node.material[0] : node.material;
    if (source?.name?.startsWith('Faceplate')) faceplates.push(node);
  });
  const faceplateMesh = faceplates[0];
  if (!faceplateMesh || !faceplateMesh.geometry) return null;
  faceplateMesh.geometry.computeBoundingBox();
  if (!faceplateMesh.geometry.boundingBox) return null;
  head.updateWorldMatrix(true, true);
  faceplateMesh.updateWorldMatrix(true, false);
  const toHead = new Matrix4().copy(head.matrixWorld).invert().multiply(faceplateMesh.matrixWorld);
  return faceplateMesh.geometry.boundingBox.clone().applyMatrix4(toHead);
}

function faceplatePointFromHead(head: Object3D | undefined, point: Vector2): Vector2 {
  if (!head) return new Vector2(point.x, point.y);
  let faceplate: Mesh | undefined;
  head.traverse(node => {
    if (faceplate || !(node instanceof Mesh)) return;
    const source = Array.isArray(node.material) ? node.material[0] : node.material;
    if (source?.name?.startsWith('Faceplate')) faceplate = node;
  });
  if (!faceplate) return new Vector2(point.x, point.y);
  head.updateWorldMatrix(true, true);
  faceplate.updateWorldMatrix(true, false);
  const headPoint = new Vector3(point.x, point.y, 0).applyMatrix4(head.matrixWorld);
  headPoint.applyMatrix4(faceplate.matrixWorld.clone().invert());
  return new Vector2(headPoint.x, headPoint.y);
}

export function assembleAgentV4(scene: Object3D, id: string, opticMode: WorldOpticMode = 'expressive'): HeroRobotParts {
  const object = cloneHeroAsset(scene, 'robot');
  const materials: Material[] = [];
  const ownMaterials: Material[] = [];
  const sharedKeys: string[] = [];
  const geometries: BufferGeometry[] = [];
  let ceramic: MeshPhysicalMaterial | undefined;
  let opticBinding: ReturnType<typeof patchAgentOpticMaterial> | undefined;
  let opticFaceMaterial: MeshPhysicalMaterial | undefined;
  const look = AGENT_LOOK[id as AgentLookId];

  object.traverse(object3d => {
    if (!(object3d instanceof Mesh)) return;
    const source = (Array.isArray(object3d.material) ? object3d.material[0] : object3d.material) as MeshStandardMaterial;
    if (source.name.startsWith('Ceramic')) {
      // One retained reference per robot, shared by all its ceramic meshes.
      const cached = ceramic ??= acquireCeramicForAgent(source, id, heroIdentity(id).ceramicTint);
      object3d.material = cached;
      materials.push(cached);
    } else if (source.name.startsWith('Faceplate')) {
      const face = makeRobotMaterial(source, heroIdentity(id).ceramicTint);
      if (opticMode !== 'legacy' && look) {
        opticFaceMaterial = face;
      } else {
        face.emissiveMap = createFaceTexture(id);
        face.emissive.set(heroEyeColor(id));
        face.emissiveIntensity = heroEyeIntensity(id, false, 'idle');
      }
      face.needsUpdate = true;
      object3d.material = face;
      materials.push(face);
      ownMaterials.push(face);
    } else {
      const shared = acquireSharedMaterial(source, heroIdentity(id).ceramicTint, sharedKeys);
      object3d.material = shared;
      materials.push(shared);
    }
    object3d.castShadow = source.name.startsWith('Ceramic') || object3d.name.endsWith('.cast') || object3d.userData.name?.endsWith('.cast');
    object3d.receiveShadow = true;
  });

  const wardrobeSource = heroNode(scene, `wardrobe.${id}`);
  if (!wardrobeSource) throw new Error(`Hero kit missing wardrobe.${id}`);
  const wardrobeRoot = wardrobeSource.clone(true);
  let paletteSource: MeshStandardMaterial | undefined;
  wardrobeRoot.traverse(node => {
    if (paletteSource || !(node instanceof Mesh)) return;
    paletteSource = (Array.isArray(node.material) ? node.material[0] : node.material) as MeshStandardMaterial;
  });
  const wardrobeMaterial = paletteSource
    ? new MeshPhysicalMaterial({
      name: paletteSource.name,
      color: paletteSource.color,
      map: paletteSource.map,
      roughnessMap: paletteSource.roughnessMap,
      metalnessMap: paletteSource.metalnessMap,
      normalMap: paletteSource.normalMap,
      roughness: paletteSource.roughness,
      metalness: paletteSource.metalness,
      transparent: paletteSource.transparent,
      opacity: paletteSource.opacity,
      alphaTest: paletteSource.alphaTest,
      side: paletteSource.side,
      depthWrite: paletteSource.depthWrite,
      depthTest: paletteSource.depthTest,
      vertexColors: true,
    })
    : new MeshPhysicalMaterial({ name: 'Wardrobe • palette', vertexColors: true });
  // Owned by wardrobe.materials; disposeHeroRobot releases it there.

  wardrobeRoot.updateMatrixWorld(true);
  object.updateMatrixWorld(true);
  const wardrobeMeshes: Mesh[] = [];
  wardrobeRoot.traverse(node => {
    if (node instanceof Mesh) wardrobeMeshes.push(node);
  });
  for (const node of wardrobeMeshes) {
    node.geometry = node.geometry.clone();
    geometries.push(node.geometry);
    node.material = wardrobeMaterial;
    node.castShadow = (node.userData.name ?? node.name).endsWith('.cast');
    node.receiveShadow = true;
    const pivot = pivotForWardrobeNode(object, node.userData.name ?? node.name);
    if (pivot) pivot.attach(node);
  }

  const head = heroNode(object, 'Head');
  const mouth = new Mesh(new SphereGeometry(1, 24, 12), new MeshBasicMaterial({ color: '#b3e4d5' }));
  mouth.name = 'Voice-synchronized mouth';
  const faceplateBounds = faceplateBoundsInHeadSpace(head);
  if (faceplateBounds) {
    const width = Math.max(0.02, faceplateBounds.max.x - faceplateBounds.min.x);
    const height = Math.max(0.02, faceplateBounds.max.y - faceplateBounds.min.y);
    const restWidth = width * 0.35;
    mouth.position.set(
      (faceplateBounds.min.x + faceplateBounds.max.x) * 0.5,
      faceplateBounds.min.y + height * 0.28,
      faceplateBounds.max.z + 0.003,
    );
    mouth.scale.set(restWidth, restWidth * (0.004 / 0.055), restWidth * (0.013 / 0.055));
    object.userData.mouthBaseScale = { x: restWidth, y: restWidth * (0.004 / 0.055), z: restWidth * (0.013 / 0.055) };
  } else {
    mouth.position.set(0, -0.085, 0.307);
    mouth.scale.set(0.055, 0.004, 0.013);
    object.userData.mouthBaseScale = { x: 0.055, y: 0.004, z: 0.013 };
  }
  if (opticMode === 'expressive' && head && opticFaceMaterial && look) {
    const { mesh, binding } = createAgentExpression(id as AgentLookId, heroEyeColor(id), heroEyeIntensity(id, false, 'idle'));
    head.add(mesh);
    geometries.push(mesh.geometry);
    ownMaterials.push(mesh.material);
    materials.push(mesh.material);
    opticBinding = binding;
    mouth.visible = false;
  } else if (opticFaceMaterial && look) {
    const voiceCenter = faceplatePointFromHead(head, new Vector2(mouth.position.x, mouth.position.y));
    const initial = opticPose({ eyesX: 0, eyesY: 1, mouth: { w: 0.05, h: 0.004 } }, look.optic, heroEyeColor(id), heroEyeIntensity(id, false, 'idle'), voiceCenter);
    opticBinding = patchAgentOpticMaterial(opticFaceMaterial, look.optic, initial, id === 'henry');
    mouth.visible = false;
  }
  head?.add(mouth);

  const seatedBody = new Group();
  seatedBody.name = 'Seated pose and chair';
  seatedBody.visible = false;
  object.add(seatedBody);

  const limbs = ['Arm.L', 'Arm.R', 'Leg.L', 'Leg.R'].map(name => heroNode(object, name));
  const wardrobe = { body: new Group(), headwear: new Group(), materials: [wardrobeMaterial] } as HeroRobotParts['wardrobe'];
  const eyes: Mesh[] = [];

  return {
    object,
    materials,
    ownMaterials,
    sharedKeys: ceramic ? sharedKeys.concat(`v4-ceramic:${id}`) : sharedKeys,
    geometries,
    wardrobe,
    head,
    limbs,
    eyes,
    mouth,
    opticBinding,
    seatedBody,
    seatMaterials: [],
  };
}

export function releaseAgentV4Materials(sharedKeys: string[]) {
  for (const key of sharedKeys) {
    if (!key.startsWith('v4-ceramic:')) continue;
    releaseCeramicForAgent(key.slice('v4-ceramic:'.length));
  }
}
