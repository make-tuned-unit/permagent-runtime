import { readFileSync } from 'node:fs';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { Box3, Mesh, MeshPhysicalMaterial, Object3D, Vector3 } from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { AGENT_LOOK_IDS } from '../shared/agentLook';
import { assembleAgentV4 } from './agentV4';
import { applyPoseToPivots, assembleHeroRobot, buildHeroRobot, disposeHeroRobot, getWorldOpticMode, setHeroEyeMaterial } from './heroRobot';
import { createAgentPose } from './agentPose';
import { stepFace, type FaceCue } from './agentFace';
import { MOUTH_SHAPES, type MouthShape } from './mouthVisemes';

async function loadFixture(path: URL): Promise<Object3D> {
  const bytes = readFileSync(path);
  const size = bytes.readUInt32LE(12);
  const json = JSON.parse(bytes.subarray(20, 20 + size).toString());
  delete json.images;
  delete json.textures;
  delete json.samplers;
  const strip = (value: unknown) => {
    if (!value || typeof value !== 'object') return;
    for (const key of Object.keys(value)) {
      if (/Texture$/.test(key)) delete (value as Record<string, unknown>)[key];
      else strip((value as Record<string, unknown>)[key]);
    }
  };
  strip(json.materials);
  const text = Buffer.from(JSON.stringify(json));
  const padded = Buffer.alloc(Math.ceil(text.length / 4) * 4, 32);
  text.copy(padded);
  const bin = bytes.subarray(20 + size);
  const header = Buffer.alloc(20);
  bytes.copy(header, 0, 0, 12);
  header.writeUInt32LE(20 + padded.length + bin.length, 8);
  header.writeUInt32LE(padded.length, 12);
  header.writeUInt32LE(0x4e4f534a, 16);
  const fixture = Buffer.concat([header, padded, bin]);
  const gltf = await new GLTFLoader().parseAsync(fixture.buffer.slice(fixture.byteOffset, fixture.byteOffset + fixture.byteLength), '');
  return gltf.scene;
}

function sourceName(node: Object3D) {
  return node.userData.name ?? node.name;
}

let v4Kit: Object3D;
let v3Kit: Object3D;
beforeAll(async () => {
  v4Kit = await loadFixture(new URL('../../../../public/world/agents-v4/agents-v4.glb', import.meta.url));
  v3Kit = await loadFixture(new URL('../../../../public/world/garden-hero/hero-kit-v3b.glb', import.meta.url));
});
afterAll(() => {
  vi.unstubAllGlobals();
});

describe('assembleAgentV4', () => {
  it('keeps the shader behind the explicit worldOptic=shader query', () => {
    vi.stubGlobal('window', { location: { search: '' } });
    expect(getWorldOpticMode()).toBe('expressive');
    vi.stubGlobal('window', { location: { search: '?worldOptic=legacy' } });
    expect(getWorldOpticMode()).toBe('legacy');
    vi.stubGlobal('window', { location: { search: '?worldOptic=shader' } });
    expect(getWorldOpticMode()).toBe('shader');
    vi.stubGlobal('window', { location: { search: '?worldOptic=shader&worldAgents=v3' } });
    expect(getWorldOpticMode()).toBe('shader');
  });

  it('releases shared ceramics after the last robot and disposes wardrobe once', () => {
    const first = assembleAgentV4(v4Kit, 'reader');
    const second = assembleAgentV4(v4Kit, 'reader');
    const ceramic = first.materials.find(m => m.name.startsWith('Ceramic'))!;
    expect(second.materials.filter(m => m.name.startsWith('Ceramic')).every(m => m === ceramic)).toBe(true);
    const ceramicDisposed = vi.fn();
    const wardrobeDisposed = vi.fn();
    ceramic.addEventListener('dispose', ceramicDisposed);
    first.wardrobe.materials[0].addEventListener('dispose', wardrobeDisposed);
    disposeHeroRobot(first);
    expect(ceramicDisposed).not.toHaveBeenCalled();
    disposeHeroRobot(second);
    expect(ceramicDisposed).toHaveBeenCalledTimes(1);
    expect(wardrobeDisposed).toHaveBeenCalledTimes(1);
    const remounted = assembleAgentV4(v4Kit, 'reader');
    expect(remounted.materials.find(m => m.name.startsWith('Ceramic'))).not.toBe(ceramic);
    disposeHeroRobot(remounted);
  });

  it('keeps pivot names and attaches each wardrobe mesh under its target pivot', () => {
    for (const id of AGENT_LOOK_IDS) {
      const robot = assembleAgentV4(v4Kit, id);
      try {
        expect(robot.head && sourceName(robot.head)).toBe('Head');
        expect(robot.limbs.map(l => sourceName(l!))).toEqual(['Arm.L', 'Arm.R', 'Leg.L', 'Leg.R']);
        const wardrobes: Mesh[] = [];
        robot.object.traverse(node => {
          if (node instanceof Mesh && sourceName(node).startsWith(`${id}.`)) wardrobes.push(node);
        });
        expect(wardrobes.length).toBeGreaterThan(0);
        for (const mesh of wardrobes) {
          const parts = sourceName(mesh).split('.');
          const pivot = parts.slice(1, -1).join('.');
          const expected = pivot === 'root'
            ? 'robot'
            : pivot === 'Loupe' || pivot === 'reader.Loupe'
              ? 'Head'
              : pivot === 'Diptych' || pivot === 'council.Diptych'
                ? 'Arm.L'
                : pivot;
          let node: Object3D | null = mesh;
          let found = false;
          while (node) {
            if (sourceName(node) === expected) { found = true; break; }
            node = node.parent;
          }
          expect(found, `${id} ${sourceName(mesh)} -> ${expected}`).toBe(true);
        }
      } finally {
        disposeHeroRobot(robot);
      }
    }
  });

  it('poses each sculpted face on its visor without redrawing at rest', () => {
    const signatures = new Set<string>();
    for (const id of AGENT_LOOK_IDS) {
      const robot = assembleAgentV4(v4Kit, id);
      const face = robot.head!.getObjectByName('AgentExpression') as Mesh;
      const released = vi.spyOn(face.geometry, 'dispose');
      try {
        expect(robot.mouth.visible).toBe(false);
        expect(robot.ownMaterials).toContain(face.material);
        const attr = face.geometry.getAttribute('position');
        const upload = vi.spyOn(attr, 'needsUpdate', 'set');
        const pose = createAgentPose();
        const binding = robot.opticBinding!;
        const neutral = attr.array.slice();
        signatures.add(neutral.join(','));
        binding.updatePose(pose);
        expect(upload).not.toHaveBeenCalled();
        for (const blink of [0, .5, 1]) {
          pose.eyesY = blink;
          pose.eyesX = .012;
          pose.mouth = { w: .054, h: .04 };
          stepFace(pose.face, 'greeting', .016, false);
          binding.updatePose(pose);
          expect(attr.array.some((n,i) => n !== neutral[i])).toBe(true);
          expect(attr.array.every(Number.isFinite)).toBe(true);
          expect(face.geometry.boundingSphere!.radius).toBeLessThan(.25);
        }
        binding.updatePose(createAgentPose());
        expect(attr.array.every((n,i) => n === neutral[i])).toBe(true);
      } finally {
        disposeHeroRobot(robot);
      }
      expect(released).toHaveBeenCalledTimes(1);
    }
    expect(signatures.size).toBe(AGENT_LOOK_IDS.length);
  });

  it('uses per-agent ceramic tints and supports a legacy emissive texture', () => {
    const henry = assembleAgentV4(v4Kit, 'henry');
    const strix = assembleAgentV4(v4Kit, 'strix', 'legacy');
    try {
      const hCer = henry.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Ceramic')) as MeshPhysicalMaterial;
      const sCer = strix.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Ceramic')) as MeshPhysicalMaterial;
      expect(hCer.color.getHexString()).not.toBe(sCer.color.getHexString());
      const face = strix.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Faceplate')) as MeshPhysicalMaterial;
      expect(face.emissiveMap).toBeTruthy();
      const image = face.emissiveMap?.image as { width?: number } | undefined;
      expect(image?.width ?? 0).toBeGreaterThan(0);
    } finally {
      disposeHeroRobot(henry);
      disposeHeroRobot(strix);
    }
  });

  it.each(AGENT_LOOK_IDS)('%s rests flat, raises and lowers the corners, and articulates through every expression', id => {
    const robot = assembleAgentV4(v4Kit, id);
    try {
      const pose = createAgentPose();
      const face = robot.head!.getObjectByName('AgentExpression') as Mesh;
      const attr = face.geometry.getAttribute('position');
      // Last two patches are the outline and its aperture. Read actual
      // vertices so the test also catches a renderer that ignores the pose.
      const patch = 21 * 5, outline = attr.count - patch * 2, inside = attr.count - patch;
      const sample = (cue: FaceCue, shape: MouthShape) => {
        stepFace(pose.face, cue, 0, true);
        pose.mouth = MOUTH_SHAPES[shape];
        applyPoseToPivots(robot, pose);
        const left = attr.getY(outline);
        const right = attr.getY(inside - 1);
        return {
          rise: (left + right) / 2 - attr.getY(outline + 52),
          opening: attr.getY(inside + 54) - attr.getY(inside + 50),
          width: attr.getX(inside - 1) - attr.getX(outline),
        };
      };
      expect(sample('neutral', 'closed').rise).toBeCloseTo(0, 6);
      expect(sample('greeting', 'closed').rise).toBeGreaterThan(.015);
      expect(sample('concerned', 'closed').rise).toBeLessThan(-.012);
      for (const cue of ['neutral', 'greeting', 'attentive', 'curious', 'listening', 'thinking', 'speaking',
        'emphasis', 'focused', 'studying', 'concerned', 'intent'] as const) {
        expect(sample(cue, 'closed').opening).toBe(0);
        const small = sample(cue, 'small'), round = sample(cue, 'round'), wide = sample(cue, 'wide');
        expect(small.opening).toBeGreaterThan(.007);
        expect(round.width).toBeLessThan(small.width);
        expect(round.opening).toBeGreaterThan(small.opening);
        expect(wide.opening).toBeGreaterThan(round.opening);
        expect(wide.width).toBeGreaterThan(round.width * 1.8);
      }
      pose.face.brow = NaN;
      pose.eyesY = NaN;
      pose.mouth = { w: Infinity, h: NaN };
      applyPoseToPivots(robot, pose);
      expect(attr.array.every(Number.isFinite)).toBe(true);
    } finally {
      disposeHeroRobot(robot);
    }
  });

  it('keeps CanvasTexture and mouth in legacy mode; shader mode is opt-in and suppresses only duplicate mouth drawing', () => {
    const legacy = assembleAgentV4(v4Kit, 'henry', 'legacy');
    const shader = assembleAgentV4(v4Kit, 'henry', 'shader');
    const readerShader = assembleAgentV4(v4Kit, 'reader', 'shader');
    try {
      const legacyFace = legacy.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Faceplate')) as MeshPhysicalMaterial;
      const shaderFace = shader.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Faceplate')) as MeshPhysicalMaterial;
      expect(legacy.opticBinding).toBeUndefined();
      expect(legacyFace.emissiveMap).toBeTruthy();
      expect(legacy.mouth.visible).toBe(true);
      expect(shader.opticBinding).toBeTruthy();
      expect(shaderFace.emissiveMap).toBeNull();
      expect(shaderFace.customProgramCacheKey()).toBe('agent-optic-v1');
      expect(shader.mouth.visible).toBe(false);
      expect(shaderFace.userData.agentOptic).toEqual({ version: 'agent-optic-v1', voiceVisible: false });
      const readerFace = readerShader.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Faceplate')) as MeshPhysicalMaterial;
      const readerPose = createAgentPose(); readerPose.mouth = { w: 0.054, h: 0.04 };
      applyPoseToPivots(readerShader, readerPose);
      expect(readerFace.userData.agentOptic.voiceVisible).toBe(false);
      const glsl = {
        uniforms: {},
        vertexShader: '#include <common>\nvoid main() {\n#include <begin_vertex>\n}',
        fragmentShader: '#include <common>\nvoid main() { vec3 totalEmissiveRadiance = emissive; }',
      };
      shaderFace.onBeforeCompile!(glsl as never, {} as never);
      const pose = createAgentPose();
      pose.eyesX = 0.01; pose.eyesY = 0.4; pose.mouth = { w: 0.054, h: 0.04 };
      expect(() => applyPoseToPivots(shader, pose)).not.toThrow();
      setHeroEyeMaterial(shader, 'henry', true, 'working');
      expect(shaderFace.emissiveIntensity).toBe(0);
      const uniforms = glsl.uniforms as Record<string, { value: unknown }>;
      expect(uniforms.uAgentOpticIntensity.value).toBe(0.8);
      expect(uniforms.uAgentOpticPoseEyeX.value).toBe(0.01);
      expect(uniforms.uAgentOpticPoseEyeY.value).toBe(0.4);
      expect(uniforms.uAgentOpticVoiceVisible.value).toBe(1);
    } finally {
      disposeHeroRobot(legacy);
      disposeHeroRobot(shader);
      disposeHeroRobot(readerShader);
    }
  });

  it('disposes a shader face material once and creates a fresh binding on remount', () => {
    const first = assembleAgentV4(v4Kit, 'henry', 'shader');
    const firstFace = first.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Faceplate')) as MeshPhysicalMaterial;
    const disposed = vi.fn(); firstFace.addEventListener('dispose', disposed);
    expect(firstFace.emissiveMap).toBeNull();
    expect(first.mouth.visible).toBe(false);
    disposeHeroRobot(first);
    expect(disposed).toHaveBeenCalledTimes(1);

    const remounted = assembleAgentV4(v4Kit, 'henry', 'shader');
    const secondFace = remounted.materials.find(m => m instanceof MeshPhysicalMaterial && m.name.startsWith('Faceplate')) as MeshPhysicalMaterial;
    expect(secondFace).not.toBe(firstFace);
    expect(secondFace.userData.agentOptic.version).toBe('agent-optic-v1');
    disposeHeroRobot(remounted);
  });

  it('anchors every mouth to the faceplate in head-local space', () => {
    const worldMouth = new Vector3();
    const worldFaceCenter = new Vector3();
    for (const id of AGENT_LOOK_IDS) {
      const robot = assembleAgentV4(v4Kit, id);
      try {
        expect(robot.head).toBeTruthy();
        const head = robot.head!;
        let faceplate: Mesh | null = null;
        head.traverse(node => {
          if (faceplate || !(node instanceof Mesh)) return;
          const mat = Array.isArray(node.material) ? node.material[0] : node.material;
          if (mat?.name?.startsWith('Faceplate')) faceplate = node;
        });
        expect(faceplate, `${id} missing faceplate`).toBeTruthy();
        const face = faceplate!;
        robot.object.updateMatrixWorld(true);
        face.geometry.computeBoundingBox();
        expect(face.geometry.boundingBox, `${id} missing face bbox`).toBeTruthy();
        const toHead = head.matrixWorld.clone().invert().multiply(face.matrixWorld);
        const headLocalFace = face.geometry.boundingBox!.clone().applyMatrix4(toHead);
        const mouth = robot.mouth.position;
        expect(mouth.x).toBeGreaterThanOrEqual(headLocalFace.min.x - 1e-6);
        expect(mouth.x).toBeLessThanOrEqual(headLocalFace.max.x + 1e-6);
        expect(mouth.y).toBeGreaterThanOrEqual(headLocalFace.min.y - 1e-6);
        expect(mouth.y).toBeLessThanOrEqual(headLocalFace.max.y + 1e-6);
        expect(Math.abs(mouth.z - (headLocalFace.max.z + 0.003))).toBeLessThanOrEqual(0.01);

        let ancestor: Object3D | null = robot.mouth;
        let attachedToHead = false;
        while (ancestor) {
          if (ancestor === head) {
            attachedToHead = true;
            break;
          }
          ancestor = ancestor.parent;
        }
        expect(attachedToHead, `${id} mouth not under head`).toBe(true);

        robot.mouth.getWorldPosition(worldMouth);
        new Box3().setFromObject(face).getCenter(worldFaceCenter);
        expect(worldMouth.distanceTo(worldFaceCenter)).toBeLessThanOrEqual(0.25);
      } finally {
        disposeHeroRobot(robot);
      }
    }
  });
});

describe('buildHeroRobot v3 path', () => {
  it('is unchanged when worldAgents=v3', () => {
    vi.stubGlobal('window', { location: { search: '?worldAgents=v3' }, localStorage: { getItem: () => null } });
    const legacy = assembleHeroRobot(v3Kit, 'henry');
    const flagged = buildHeroRobot(v3Kit, 'henry');
    try {
      expect(flagged.object.children.map(sourceName)).toEqual(legacy.object.children.map(sourceName));
      expect(flagged.materials.map(m => m.name)).toEqual(legacy.materials.map(m => m.name));
      expect(flagged.limbs.map(l => sourceName(l!))).toEqual(legacy.limbs.map(l => sourceName(l!)));
      expect(flagged.eyes.length).toBe(legacy.eyes.length);
      expect(flagged.mouth.position.toArray()).toEqual(legacy.mouth.position.toArray());
    } finally {
      disposeHeroRobot(legacy);
      disposeHeroRobot(flagged);
    }
  });
});
