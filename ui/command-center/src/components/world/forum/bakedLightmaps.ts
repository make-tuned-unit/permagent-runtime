import * as THREE from 'three';
import { isSafeAssetFilename, type Appearance } from './bakedEnvironment';

/**
 * Offline-baked Cycles GI & Contact Ambient Occlusion maps for Permagent World.
 *
 * Produced on GPU (e.g. Google Colab A100/L4 via `scripts/blender/bake_aaa_world.py`)
 * and shipped optionally under `ui/command-center/public/world/lightmaps/`.
 *
 * Every manifest is optional by design: a source checkout or build without bakes
 * renders identically to the unbaked baseline, with zero errors and zero shader
 * recompile stalls.
 */

export type HabitatLightmapBounds = {
  minX: number;
  maxX: number;
  minZ: number;
  maxZ: number;
};

export type HabitatLightmapManifest = {
  schema: 'permagent.forum.habitat-lightmap.v1';
  bounds: HabitatLightmapBounds;
  day: string;
  night: string;
  ao: string;
  hdrScale: number;
  dayIntensity: number;
  nightIntensity: number;
  aoIntensity: number;
};

export type CampusLightmapManifest = {
  schema: 'permagent.forum.campus-lightmap.v1';
  day: string;
  night: string;
  ao: string;
  dayIntensity: number;
  nightIntensity: number;
  aoIntensity: number;
};

const IMAGE_EXTENSIONS = ['.webp', '.png'] as const;

export const HABITAT_LIGHTMAP_VERT_MARKER = '/* habitat baked lightmap v1 */';
export const HABITAT_LIGHTMAP_FRAG_MARKER = '/* habitat baked lightmap frag v1 */';

function clampFinite(value: unknown, min: number, max: number, fallback: number): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, value));
}

export function habitatLightmapPath(base: string): string {
  return `${base}world/lightmaps/habitat/`;
}

export function campusLightmapPath(base: string): string {
  return `${base}world/lightmaps/forum/`;
}

export async function loadHabitatLightmapManifest(
  base: string,
  fetcher?: typeof fetch,
): Promise<HabitatLightmapManifest | null> {
  const runFetch = fetcher ?? (typeof fetch === 'function' ? fetch : null);
  if (!runFetch) return null;
  try {
    const response = await runFetch(`${habitatLightmapPath(base)}manifest.json`, {
      cache: 'force-cache',
    });
    if (!response.ok) return null;
    const raw = (await response.json()) as Partial<HabitatLightmapManifest> | null;
    if (!raw || raw.schema !== 'permagent.forum.habitat-lightmap.v1') return null;
    if (
      !isSafeAssetFilename(raw.day, IMAGE_EXTENSIONS) ||
      !isSafeAssetFilename(raw.night, IMAGE_EXTENSIONS) ||
      !isSafeAssetFilename(raw.ao, IMAGE_EXTENSIONS)
    ) {
      return null;
    }
    const b = raw.bounds;
    if (
      !b ||
      typeof b.minX !== 'number' || !Number.isFinite(b.minX) ||
      typeof b.maxX !== 'number' || !Number.isFinite(b.maxX) ||
      typeof b.minZ !== 'number' || !Number.isFinite(b.minZ) ||
      typeof b.maxZ !== 'number' || !Number.isFinite(b.maxZ) ||
      b.maxX <= b.minX ||
      b.maxZ <= b.minZ
    ) {
      return null;
    }
    return {
      schema: 'permagent.forum.habitat-lightmap.v1',
      bounds: { minX: b.minX, maxX: b.maxX, minZ: b.minZ, maxZ: b.maxZ },
      day: raw.day,
      night: raw.night,
      ao: raw.ao,
      hdrScale: clampFinite(raw.hdrScale, 0.25, 8.0, 2.0),
      dayIntensity: clampFinite(raw.dayIntensity, 0, 2.0, 0.85),
      nightIntensity: clampFinite(raw.nightIntensity, 0, 2.0, 1.0),
      aoIntensity: clampFinite(raw.aoIntensity, 0, 1.5, 0.72),
    };
  } catch {
    return null;
  }
}

export function habitatLightmapUrls(base: string, manifest: HabitatLightmapManifest) {
  const dir = habitatLightmapPath(base);
  return {
    day: `${dir}${manifest.day}`,
    night: `${dir}${manifest.night}`,
    ao: `${dir}${manifest.ao}`,
  };
}

export async function loadCampusLightmapManifest(
  base: string,
  fetcher?: typeof fetch,
): Promise<CampusLightmapManifest | null> {
  const runFetch = fetcher ?? (typeof fetch === 'function' ? fetch : null);
  if (!runFetch) return null;
  try {
    const response = await runFetch(`${campusLightmapPath(base)}manifest.json`, {
      cache: 'force-cache',
    });
    if (!response.ok) return null;
    const raw = (await response.json()) as Partial<CampusLightmapManifest> | null;
    if (!raw || raw.schema !== 'permagent.forum.campus-lightmap.v1') return null;
    if (
      !isSafeAssetFilename(raw.day, IMAGE_EXTENSIONS) ||
      !isSafeAssetFilename(raw.night, IMAGE_EXTENSIONS) ||
      !isSafeAssetFilename(raw.ao, IMAGE_EXTENSIONS)
    ) {
      return null;
    }
    return {
      schema: 'permagent.forum.campus-lightmap.v1',
      day: raw.day,
      night: raw.night,
      ao: raw.ao,
      dayIntensity: clampFinite(raw.dayIntensity, 0, 2.5, 0.9),
      nightIntensity: clampFinite(raw.nightIntensity, 0, 2.5, 1.1),
      aoIntensity: clampFinite(raw.aoIntensity, 0, 1.5, 0.75),
    };
  } catch {
    return null;
  }
}

export function campusLightmapUrls(base: string, manifest: CampusLightmapManifest) {
  const dir = campusLightmapPath(base);
  return {
    day: `${dir}${manifest.day}`,
    night: `${dir}${manifest.night}`,
    ao: `${dir}${manifest.ao}`,
  };
}

export type HabitatLightmapUniforms = {
  uHabitatGiMap: { value: THREE.Texture | null };
  uHabitatAoMap: { value: THREE.Texture | null };
  uHabitatLmBounds: { value: THREE.Vector4 };
  uHabitatGiStrength: { value: number };
  uHabitatAoStrength: { value: number };
  uHabitatGiHdrScale: { value: number };
  readonly _fallback: THREE.DataTexture;
};

/**
 * Shared uniform bag owned by one `HabitatArchitecture` instance. Updating
 * textures or Day/Night strengths mutates `.value` in place without recompiling
 * any WebGL program. Keeps a private handle to the 1x1 fallback `DataTexture`
 * so `disposeHabitatLightmapUniforms` always frees it even after real lightmaps
 * replace `.value`.
 */
export function createHabitatLightmapUniforms(): HabitatLightmapUniforms {
  const fallback = new THREE.DataTexture(new Uint8Array([255, 255, 255, 255]), 1, 1);
  fallback.needsUpdate = true;
  return {
    uHabitatGiMap: { value: fallback },
    uHabitatAoMap: { value: fallback },
    uHabitatLmBounds: { value: new THREE.Vector4(-20, -58, 42, 78) },
    uHabitatGiStrength: { value: 0 },
    uHabitatAoStrength: { value: 0 },
    uHabitatGiHdrScale: { value: 2.0 },
    _fallback: fallback,
  };
}

export function disposeHabitatLightmapUniforms(uniforms: HabitatLightmapUniforms): void {
  uniforms._fallback.dispose();
  uniforms.uHabitatGiMap.value = uniforms._fallback;
  uniforms.uHabitatAoMap.value = uniforms._fallback;
  uniforms.uHabitatGiStrength.value = 0;
  uniforms.uHabitatAoStrength.value = 0;
}

/**
 * Chain world-space Cycles GI + Contact AO sampling onto a `MeshStandardMaterial`
 * without disturbing its existing `onBeforeCompile` (triplanar stone mapping,
 * compass inlay, etc.).
 */
export function attachHabitatLightmapShader(
  material: THREE.MeshStandardMaterial,
  uniforms: HabitatLightmapUniforms,
  giScale = 1.0,
): void {
  const prevCompile = material.onBeforeCompile;
  const prevKey = material.customProgramCacheKey;
  material.onBeforeCompile = (shader, renderer) => {
    prevCompile.call(material, shader, renderer);
    shader.uniforms.uHabitatGiMap = uniforms.uHabitatGiMap;
    shader.uniforms.uHabitatAoMap = uniforms.uHabitatAoMap;
    shader.uniforms.uHabitatLmBounds = uniforms.uHabitatLmBounds;
    shader.uniforms.uHabitatGiStrength = uniforms.uHabitatGiStrength;
    shader.uniforms.uHabitatAoStrength = uniforms.uHabitatAoStrength;
    shader.uniforms.uHabitatGiHdrScale = uniforms.uHabitatGiHdrScale;

    if (!shader.vertexShader.includes(HABITAT_LIGHTMAP_VERT_MARKER)) {
      shader.vertexShader =
        `${HABITAT_LIGHTMAP_VERT_MARKER}\nvarying vec3 vHabitatLmWorldPos;\nvarying vec3 vHabitatLmWorldNormal;\n` +
        shader.vertexShader.replace(
          '#include <begin_vertex>',
          `#include <begin_vertex>
          vHabitatLmWorldPos = (modelMatrix * vec4(position, 1.0)).xyz;
          vHabitatLmWorldNormal = normalize(mat3(modelMatrix) * normal);`,
        );
    }

    if (!shader.fragmentShader.includes(HABITAT_LIGHTMAP_FRAG_MARKER)) {
      const decls = /* glsl */ `${HABITAT_LIGHTMAP_FRAG_MARKER}
uniform sampler2D uHabitatGiMap;
uniform sampler2D uHabitatAoMap;
uniform vec4 uHabitatLmBounds;
uniform float uHabitatGiStrength;
uniform float uHabitatAoStrength;
uniform float uHabitatGiHdrScale;
varying vec3 vHabitatLmWorldPos;
varying vec3 vHabitatLmWorldNormal;
`;
      const applyGlsl = /* glsl */ `
        #include <lights_fragment_end>
        if (uHabitatAoStrength > 0.001 || uHabitatGiStrength > 0.001) {
          vec2 habitatLmUv = (vHabitatLmWorldPos.xz - uHabitatLmBounds.xy) / max(uHabitatLmBounds.zw, vec2(0.001));
          vec2 habitatLmEdge = min(habitatLmUv, 1.0 - habitatLmUv);
          float habitatLmMask = smoothstep(0.0, 0.04, min(habitatLmEdge.x, habitatLmEdge.y));
          float habitatLmUp = smoothstep(-0.35, 0.45, vHabitatLmWorldNormal.y);
          vec2 habitatLmSampleUv = clamp(habitatLmUv, 0.0, 1.0);
          if (uHabitatAoStrength > 0.001) {
            float habitatBakedAo = texture2D(uHabitatAoMap, habitatLmSampleUv).r;
            // Floor at 0.14 so contact occlusion deepens crevices without creating
            // solid-black runs that trip the Metal post-processing guard.
            float habitatAoFactor = mix(1.0, clamp(habitatBakedAo, 0.14, 1.0), uHabitatAoStrength * habitatLmMask);
            reflectedLight.indirectDiffuse *= habitatAoFactor;
            reflectedLight.indirectSpecular *= mix(1.0, habitatAoFactor, 0.7);
          }
          if (uHabitatGiStrength > 0.001) {
            vec3 habitatEncGi = texture2D(uHabitatGiMap, habitatLmSampleUv).rgb;
            vec3 habitatLinGi = habitatEncGi * habitatEncGi * uHabitatGiHdrScale;
            float habitatBounce = mix(0.45, 1.0, habitatLmUp) * uHabitatGiStrength * ${giScale.toFixed(3)} * habitatLmMask;
            reflectedLight.indirectDiffuse += diffuseColor.rgb * habitatLinGi * habitatBounce;
          }
        }
      `;
      shader.fragmentShader =
        decls + shader.fragmentShader.replace('#include <lights_fragment_end>', applyGlsl);
    }
  };
  material.customProgramCacheKey = () =>
    `${prevKey.call(material)}:habitat-lm-v1:${giScale.toFixed(2)}`;
}

export type CampusLightmapTextures = {
  day: THREE.Texture;
  night: THREE.Texture;
  ao: THREE.Texture;
};

/**
 * Bind Cycles-baked UV2 lightmap + AO maps onto every static mesh in a Campus
 * GLB that carries a `uv1` attribute. Returns a cleanup that restores prior
 * material slots cleanly.
 */
export function applyCampusLightmaps(
  root: THREE.Object3D,
  textures: CampusLightmapTextures,
  appearance: Appearance,
  manifest: CampusLightmapManifest,
): () => void {
  const lightMap = appearance === 'night' ? textures.night : textures.day;
  const lightMapIntensity =
    appearance === 'night' ? manifest.nightIntensity : manifest.dayIntensity;
  lightMap.channel = 1;
  textures.ao.channel = 1;

  type Saved = {
    material: THREE.MeshStandardMaterial;
    lightMap: THREE.Texture | null;
    lightMapIntensity: number;
    aoMap: THREE.Texture | null;
    aoMapIntensity: number;
  };
  const saved: Saved[] = [];
  const seen = new Set<THREE.MeshStandardMaterial>();

  root.traverse((obj) => {
    if (!(obj instanceof THREE.Mesh)) return;
    if (!obj.geometry.getAttribute('uv1')) return;
    const mats = Array.isArray(obj.material) ? obj.material : [obj.material];
    for (const mat of mats) {
      if (!(mat instanceof THREE.MeshStandardMaterial) || seen.has(mat)) continue;
      seen.add(mat);
      saved.push({
        material: mat,
        lightMap: mat.lightMap,
        lightMapIntensity: mat.lightMapIntensity,
        aoMap: mat.aoMap,
        aoMapIntensity: mat.aoMapIntensity,
      });
      mat.lightMap = lightMap;
      mat.lightMapIntensity = lightMapIntensity;
      mat.aoMap = textures.ao;
      mat.aoMapIntensity = manifest.aoIntensity;
      mat.needsUpdate = true;
    }
  });

  return () => {
    for (const entry of saved) {
      entry.material.lightMap = entry.lightMap;
      entry.material.lightMapIntensity = entry.lightMapIntensity;
      entry.material.aoMap = entry.aoMap;
      entry.material.aoMapIntensity = entry.aoMapIntensity;
      entry.material.needsUpdate = true;
    }
  };
}
