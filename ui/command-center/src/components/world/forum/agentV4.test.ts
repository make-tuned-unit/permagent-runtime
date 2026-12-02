import { readFileSync } from 'node:fs';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { Box3, Mesh, MeshPhysicalMaterial, Object3D, Vector3 } from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { AGENT_LOOK_IDS } from '../shared/agentLook';
import { assembleAgentV4 } from './agentV4';
import { assembleHeroRobot, buildHeroRobot, disposeHeroRobot } from './heroRobot';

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

  it('uses per-agent ceramic tints and builds a face emissive texture', () => {
    const henry = assembleAgentV4(v4Kit, 'henry');
    const strix = assembleAgentV4(v4Kit, 'strix');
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
