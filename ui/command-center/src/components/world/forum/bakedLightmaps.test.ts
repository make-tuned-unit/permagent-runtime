import { describe, expect, it } from 'vitest';
import * as THREE from 'three';
import {
  HABITAT_LIGHTMAP_FRAG_MARKER,
  HABITAT_LIGHTMAP_VERT_MARKER,
  applyCampusLightmaps,
  attachHabitatLightmapShader,
  campusLightmapUrls,
  createHabitatLightmapUniforms,
  disposeHabitatLightmapUniforms,
  habitatLightmapUrls,
  loadCampusLightmapManifest,
  loadHabitatLightmapManifest,
} from './bakedLightmaps';

function fetcherReturning(body: unknown, ok = true): typeof fetch {
  return (async () => ({ ok, json: async () => body })) as unknown as typeof fetch;
}

describe('baked Cycles lightmaps (Habitat and Campus)', () => {
  const validHabitat = {
    schema: 'permagent.forum.habitat-lightmap.v1' as const,
    bounds: { minX: -20, maxX: 20, minZ: -48, maxZ: 20 },
    day: 'day-gi.webp',
    night: 'night-gi.webp',
    ao: 'contact-ao.webp',
    hdrScale: 2.5,
    dayIntensity: 0.9,
    nightIntensity: 1.1,
    aoIntensity: 0.75,
  };

  const validCampus = {
    schema: 'permagent.forum.campus-lightmap.v1' as const,
    day: 'day-gi.webp',
    night: 'night-gi.webp',
    ao: 'contact-ao.webp',
    dayIntensity: 0.95,
    nightIntensity: 1.15,
    aoIntensity: 0.8,
  };

  it('loads valid habitat and campus manifests and builds their URLs', async () => {
    const hab = await loadHabitatLightmapManifest('/ui/', fetcherReturning(validHabitat));
    expect(hab).toEqual(validHabitat);
    expect(habitatLightmapUrls('/ui/', hab!)).toEqual({
      day: '/ui/world/lightmaps/habitat/day-gi.webp',
      night: '/ui/world/lightmaps/habitat/night-gi.webp',
      ao: '/ui/world/lightmaps/habitat/contact-ao.webp',
    });

    const camp = await loadCampusLightmapManifest('/ui/', fetcherReturning(validCampus));
    expect(camp).toEqual(validCampus);
    expect(campusLightmapUrls('/ui/', camp!)).toEqual({
      day: '/ui/world/lightmaps/forum/day-gi.webp',
      night: '/ui/world/lightmaps/forum/night-gi.webp',
      ao: '/ui/world/lightmaps/forum/contact-ao.webp',
    });
  });

  it('treats absent bakes as ordinary null and refuses malformed bounds or path traversal', async () => {
    expect(await loadHabitatLightmapManifest('/ui/', fetcherReturning(null, false))).toBeNull();
    expect(await loadCampusLightmapManifest('/ui/', fetcherReturning(null, false))).toBeNull();
    expect(
      await loadHabitatLightmapManifest(
        '/ui/',
        fetcherReturning({ ...validHabitat, day: '../escape.webp' }),
      ),
    ).toBeNull();
    expect(
      await loadHabitatLightmapManifest(
        '/ui/',
        fetcherReturning({ ...validHabitat, bounds: { minX: 10, maxX: 5, minZ: -10, maxZ: 10 } }),
      ),
    ).toBeNull();
    expect(
      await loadCampusLightmapManifest('/ui/', fetcherReturning({ ...validCampus, ao: 'ao.hdr' })),
    ).toBeNull();
  });

  it('chains Habitat lightmap GLSL idempotently without losing prior onBeforeCompile hooks', () => {
    const material = new THREE.MeshStandardMaterial({ color: '#d4c29a' });
    let priorCalled = 0;
    material.onBeforeCompile = (shader) => {
      priorCalled++;
      shader.vertexShader = '/* prior */\n' + shader.vertexShader;
    };
    material.customProgramCacheKey = () => 'prior-key';

    const uniforms = createHabitatLightmapUniforms();
    try {
      attachHabitatLightmapShader(material, uniforms, 0.9);
      const shader = {
        uniforms: {},
        vertexShader: '#include <begin_vertex>',
        fragmentShader: '#include <lights_fragment_end>',
      } as Parameters<THREE.MeshStandardMaterial['onBeforeCompile']>[0];

      material.onBeforeCompile(shader, undefined as never);
      expect(priorCalled).toBe(1);
      expect(shader.vertexShader).toContain('/* prior */');
      expect(shader.vertexShader).toContain(HABITAT_LIGHTMAP_VERT_MARKER);
      expect(shader.fragmentShader).toContain(HABITAT_LIGHTMAP_FRAG_MARKER);
      expect(shader.uniforms.uHabitatGiMap).toBe(uniforms.uHabitatGiMap);
      expect(shader.uniforms.uHabitatAoMap).toBe(uniforms.uHabitatAoMap);
      expect(material.customProgramCacheKey()).toBe('prior-key:habitat-lm-v1:0.90');

      const onceFrag = shader.fragmentShader;
      material.onBeforeCompile(shader, undefined as never);
      expect(shader.fragmentShader).toBe(onceFrag);

      // Even after real TextureLoader maps replace the uniform slots, disposing
      // the uniform bag must still release the original 1x1 fallback DataTexture.
      let fallbackDisposed = 0;
      uniforms._fallback.addEventListener('dispose', () => { fallbackDisposed++; });
      const loadedGi = new THREE.Texture();
      const loadedAo = new THREE.Texture();
      uniforms.uHabitatGiMap.value = loadedGi;
      uniforms.uHabitatAoMap.value = loadedAo;
      disposeHabitatLightmapUniforms(uniforms);
      expect(fallbackDisposed).toBe(1);
      loadedGi.dispose();
      loadedAo.dispose();
    } finally {
      material.dispose();
    }
  });

  it('binds UV2 campus lightmaps only on meshes carrying uv1 and restores on cleanup', () => {
    const withUv1Geo = new THREE.BoxGeometry(1, 1, 1);
    withUv1Geo.setAttribute('uv1', withUv1Geo.getAttribute('uv').clone());
    const withoutUv1Geo = new THREE.BoxGeometry(1, 1, 1);

    const matWith = new THREE.MeshStandardMaterial({ color: '#cccccc' });
    const matWithout = new THREE.MeshStandardMaterial({ color: '#bbbbbb' });
    const root = new THREE.Group();
    root.add(new THREE.Mesh(withUv1Geo, matWith), new THREE.Mesh(withoutUv1Geo, matWithout));

    const textures = {
      day: new THREE.Texture(),
      night: new THREE.Texture(),
      ao: new THREE.Texture(),
    };
    try {
      const cleanup = applyCampusLightmaps(root, textures, 'night', validCampus);
      expect(matWith.lightMap).toBe(textures.night);
      expect(matWith.lightMap?.channel).toBe(1);
      expect(matWith.lightMapIntensity).toBeCloseTo(validCampus.nightIntensity);
      expect(matWith.aoMap).toBe(textures.ao);
      expect(matWith.aoMap?.channel).toBe(1);
      expect(matWithout.lightMap).toBeNull();
      expect(matWithout.aoMap).toBeNull();

      cleanup();
      expect(matWith.lightMap).toBeNull();
      expect(matWith.aoMap).toBeNull();
    } finally {
      withUv1Geo.dispose();
      withoutUv1Geo.dispose();
      matWith.dispose();
      matWithout.dispose();
      textures.day.dispose();
      textures.night.dispose();
      textures.ao.dispose();
    }
  });
});
