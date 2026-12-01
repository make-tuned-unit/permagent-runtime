import { readFileSync } from 'node:fs';
import type { Object3D } from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';

/** The real hero kit GLB for node tests: geometry, hierarchy and material names are kept; textures (which need a
 * browser decoder) are stripped. */
export async function loadHeroKit(): Promise<Object3D> {
  const bytes = readFileSync(new URL('../../../../public/world/garden-hero/hero-kit-v3b.glb', import.meta.url));
  const size = bytes.readUInt32LE(12), json = JSON.parse(bytes.subarray(20, 20 + size).toString());
  delete json.images; delete json.textures; delete json.samplers;
  const strip = (o: unknown) => { if (o && typeof o === 'object') for (const k of Object.keys(o)) { if (/Texture$/.test(k)) delete (o as Record<string, unknown>)[k]; else strip((o as Record<string, unknown>)[k]); } };
  strip(json.materials);
  const text = Buffer.from(JSON.stringify(json)), padded = Buffer.alloc(Math.ceil(text.length / 4) * 4, 32); text.copy(padded);
  const bin = bytes.subarray(20 + size), header = Buffer.alloc(20); bytes.copy(header, 0, 0, 12);
  header.writeUInt32LE(20 + padded.length + bin.length, 8); header.writeUInt32LE(padded.length, 12); header.writeUInt32LE(0x4e4f534a, 16);
  const fixture = Buffer.concat([header, padded, bin]);
  const gltf = await new GLTFLoader().parseAsync(fixture.buffer.slice(fixture.byteOffset, fixture.byteOffset + fixture.byteLength), '');
  return gltf.scene;
}
