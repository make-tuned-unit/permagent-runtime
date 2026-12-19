import { scheduleForumStartup } from './forumStartup';
import { useEffect, useRef, useState } from 'react';
import { useFrame, useThree } from '@react-three/fiber';
import * as THREE from 'three';
import {
  environmentIntensity,
  faceUrls,
  hdrEnvironmentIntensity,
  hdrEnvironmentUrl,
  loadEnvironmentManifest,
  loadHdrEnvironmentManifest,
  type Appearance,
  type HdrEnvironmentManifest,
} from './bakedEnvironment';

type Environment = { target: THREE.WebGLRenderTarget; intensity: number };
type BakedSource =
  | { kind: 'hdr'; texture: THREE.DataTexture; manifest: HdrEnvironmentManifest }
  | { kind: 'cube'; texture: THREE.CubeTexture };
const noop = () => {};

/** Two owned environment targets per Canvas at most. Keep the previous usable
 * map while loading; never regenerate/dispose it merely to leave a workspace. */
export function ForumEnvironment({ appearance, active = true, attempt = 0, request = appearance, onApplied = noop, onFailure = noop }: {
  appearance: Appearance; active?: boolean; attempt?: number; request?: Appearance;
  onApplied?: (appearance: Appearance) => void; onFailure?: (appearance: Appearance) => void;
}) {
  const scene = useThree(state => state.scene);
  const renderer = useThree(state => state.gl);
  const [firstFrame, setFirstFrame] = useState(false);
  const cache = useRef(new Map<Appearance, Environment>());
  const ready = useRef<Appearance | null>(null);
  const reported = useRef<Appearance | null>(null);

  useEffect(() => {
    const previous = scene.environment;
    const previousIntensity = scene.environmentIntensity;
    const owned = cache.current;
    return () => {
      scene.environment = previous;
      scene.environmentIntensity = previousIntensity;
      for (const { target } of owned.values()) target.dispose();
      owned.clear();
    };
  }, [scene, renderer]);

  useEffect(() => {
    ready.current = null;
    reported.current = null;
    if (!active || !firstFrame) return;
    const apply = (environment: Environment) => {
      scene.environment = environment.target.texture;
      scene.environmentIntensity = environment.intensity;
      ready.current = appearance;
    };
    const hit = cache.current.get(appearance);
    if (hit) { apply(hit); return; }
    let cancelled = false;
    let cancelWork = () => {};
    let ownedBaked: BakedSource | null = null;
    let generator: THREE.PMREMGenerator | null = null;
    let expired = false, queued = false;
    const releasePending = () => { ownedBaked?.texture.dispose(); generator?.dispose(); ownedBaked = null; generator = null; };
    const timer = window.setTimeout(() => { expired = true; cancelWork(); releasePending(); onFailure(appearance); }, 5000);
    const current = () => !cancelled && !expired;
    const prepare = (baked: BakedSource | null) => {
      if (queued || !current()) { baked?.texture.dispose(); return; }
      queued = true;
      // The load has settled. Queue time behind other progressive builders
      // is not a network failure. GPU errors still report through the catch
      // below, and cleanup cancels the owned slices on hide or retry.
      window.clearTimeout(timer);
      ownedBaked = baked;
      let phase = 0;
      cancelWork = scheduleForumStartup('ForumEnvironment PMREM', () => {
        if (!current()) return true;
        if (phase++ === 0) {
          try { generator = new THREE.PMREMGenerator(renderer); }
          catch { releasePending(); onFailure(appearance); window.clearTimeout(timer); return true; }
          return false;
        }
        const hidden: THREE.Object3D[] = [];
        let pmrem: THREE.PMREMGenerator | null = null;
        try {
          pmrem = generator!;
          if (!baked) scene.traverse(object => {
            if (object.renderOrder > -100 && (object as THREE.Mesh).isMesh && object.visible) {
              object.visible = false; hidden.push(object);
            }

      });
        const target = baked?.kind === 'hdr'
          ? pmrem.fromEquirectangular(baked.texture)
          : baked?.kind === 'cube'
            ? pmrem.fromCubemap(baked.texture)
            : pmrem.fromScene(scene, 0.04, 0.1, 1200, { size: 64 });
        const intensity = baked?.kind === 'hdr'
          ? hdrEnvironmentIntensity(appearance, baked.manifest)
          : baked?.kind === 'cube'
            ? environmentIntensity(appearance)
            : appearance === 'night' ? 0.35 : 0.6;
        const environment = { target, intensity };
        cache.current.set(appearance, environment);
        apply(environment);
        window.clearTimeout(timer);
      } catch { onFailure(appearance); window.clearTimeout(timer); }
      finally { for (const object of hidden) object.visible = true; releasePending(); }
      return true;
      });
    };
    const startedAt = Date.now();
    let hdrTimer: number | null = null;
    const clearHdrTimer = () => { if (hdrTimer !== null) { window.clearTimeout(hdrTimer); hdrTimer = null; } };
    const loadCube = (manifest: Awaited<ReturnType<typeof loadEnvironmentManifest>>) => {
      clearHdrTimer();
      if (!current()) return;
      if (!manifest) { prepare(null); return; }
      new THREE.CubeTextureLoader().load(faceUrls(import.meta.env.BASE_URL, appearance), texture => {
        texture.colorSpace = THREE.SRGBColorSpace;
        prepare({ kind: 'cube', texture });
      }, undefined, () => prepare(null));
    };
    void Promise.all([
      loadHdrEnvironmentManifest(import.meta.env.BASE_URL, appearance),
      loadEnvironmentManifest(import.meta.env.BASE_URL, appearance),
    ]).then(async ([hdrManifest, cubeManifest]) => {
      if (!current()) return;
      if (!hdrManifest) { loadCube(cubeManifest); return; }
      let hdrSettled = false;
      // If a large HDR download stalls, degrade to the local cubemap before the outer 5s deadline.
      const hdrBudgetMs = Math.min(3500, Math.max(500, 4500 - (Date.now() - startedAt)));
      hdrTimer = window.setTimeout(() => {
        if (hdrSettled || !current()) return;
        hdrSettled = true;
        loadCube(cubeManifest);
      }, hdrBudgetMs);
      try {
        const { HDRLoader } = await import('three/examples/jsm/loaders/HDRLoader.js');
        if (hdrSettled || !current()) return;
        const url = hdrEnvironmentUrl(import.meta.env.BASE_URL, appearance, hdrManifest.file);
        new HDRLoader().load(url, texture => {
          if (hdrSettled || !current()) { texture.dispose(); return; }
          hdrSettled = true;
          clearHdrTimer();
          texture.mapping = THREE.EquirectangularReflectionMapping;
          prepare({ kind: 'hdr', texture, manifest: hdrManifest });
        }, undefined, () => {
          if (hdrSettled || !current()) return;
          hdrSettled = true;
          loadCube(cubeManifest);
        });
      } catch {
        if (hdrSettled || !current()) return;
        hdrSettled = true;
        loadCube(cubeManifest);
      }
    }).catch(() => { if (current()) prepare(null); });
    return () => { cancelled = true; clearHdrTimer(); cancelWork(); releasePending(); window.clearTimeout(timer); };
  }, [scene, renderer, appearance, active, firstFrame, attempt, request, onFailure]);

  useFrame(() => {
    if (active && !firstFrame) { setFirstFrame(true); return; }
    if (!active || ready.current !== appearance || reported.current === appearance) return;
    reported.current = appearance;
    onApplied(appearance);
  });
  return null;
}
