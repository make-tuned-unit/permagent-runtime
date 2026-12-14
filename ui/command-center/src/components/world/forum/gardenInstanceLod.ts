import { BufferGeometry, Float32BufferAttribute, Frustum, InstancedMesh, Matrix4, Sphere, Vector3, type Camera } from 'three';

/**
 * Distance LOD and per-instance culling for the hero kit's instanced garden decor
 * (budget triage 2026-11-30).
 *
 * A habitat-wide InstancedMesh has one bounding sphere over the whole habitat, so
 * three never culls it, and 102 shrubs at 17 k triangles each were drawn in full
 * whether they covered 400 px or 12. Here every instance is classified each frame
 * as near (authored geometry), far (a foliage-thinned copy) or hidden (outside the
 * camera frustum). Hiding is only allowed for meshes that do not cast shadows: an
 * off-screen tree still shadows the ground in view, and the sun is not the camera.
 *
 * The thinned copy keeps every n-th connected leaf/branch component and scales
 * each kept leaf about its centroid by sqrt(n), so the leaf area (and the alpha
 * cut-out coverage) stays the same while the triangle count drops by n.
 */

/** Per-asset thinning. Canopy trees are the scene's silhouettes: thinning them was visible at Overview and saved only ~120k, so they are not thinned. */
export const FOLIAGE_LOD: Record<string, { farDistance: number; leafKeepEvery: number; woodKeepEvery: number }> = {
  shrub: { farDistance: 20, leafKeepEvery: 3, woodKeepEvery: 2 },
};
/** Hysteresis (m) so an instance on a boundary does not flicker between meshes. */
export const FOLIAGE_LOD_HYSTERESIS = 1.5;
/** Cull padding: a fixed margin plus ~6 degrees of angle at the instance's distance. */
export const CULL_PAD = .5;
export const CULL_PAD_PER_METRE = .1;

/** Connected components of a triangle soup, grouped by shared vertex id. */
function components(geometry: BufferGeometry): number[][] {
  const index = geometry.index;
  if (!index) return [];
  const vertices = geometry.getAttribute('position').count;
  const parent = new Int32Array(vertices).map((_, i) => i);
  const find = (x: number): number => { while (parent[x] !== x) { parent[x] = parent[parent[x]]; x = parent[x]; } return x; };
  const triangles = index.count / 3;
  for (let t = 0; t < triangles; t++) {
    const a = index.getX(t * 3), b = index.getX(t * 3 + 1), c = index.getX(t * 3 + 2);
    parent[find(a)] = find(b); parent[find(b)] = find(c);
  }
  const byRoot = new Map<number, number[]>();
  for (let t = 0; t < triangles; t++) {
    const root = find(index.getX(t * 3));
    const list = byRoot.get(root);
    if (list) list.push(t); else byRoot.set(root, [t]);
  }
  return [...byRoot.values()];
}

/**
 * Keep every `keepEvery`-th component (plus any component much larger than the
 * median, such as a trunk), enlarging kept components about their centroid by
 * sqrt(keepEvery) when `scaleKept` is set. Returns null when thinning would not
 * pay (too few components).
 */
export function thinComponents(source: BufferGeometry, keepEvery: number, scaleKept: boolean): BufferGeometry | null {
  const parts = components(source);
  if (parts.length < keepEvery * 8) return null;
  const sizes = parts.map(p => p.length).sort((a, b) => a - b);
  const median = sizes[sizes.length >> 1];
  const position = source.getAttribute('position');
  const attributes = Object.keys(source.attributes);
  const index = source.index!;
  const outIndex: number[] = [];
  const remap = new Map<number, number>();
  const out: Record<string, number[]> = Object.fromEntries(attributes.map(name => [name, [] as number[]]));
  const scale = scaleKept ? Math.sqrt(keepEvery) : 1;
  const centroid = new Vector3();
  let kept = 0;
  parts.forEach((triangles, i) => {
    const trunk = triangles.length > median * 2;
    if (!trunk && i % keepEvery !== 0) return;
    kept++;
    const ids = new Set<number>();
    for (const t of triangles) for (let k = 0; k < 3; k++) ids.add(index.getX(t * 3 + k));
    centroid.set(0, 0, 0);
    ids.forEach(id => centroid.x += position.getX(id) / ids.size);
    ids.forEach(id => centroid.y += position.getY(id) / ids.size);
    ids.forEach(id => centroid.z += position.getZ(id) / ids.size);
    const s = trunk ? 1 : scale;
    for (const t of triangles) for (let k = 0; k < 3; k++) {
      const id = index.getX(t * 3 + k);
      let mapped = remap.get(id);
      if (mapped === undefined) {
        mapped = remap.size; remap.set(id, mapped);
        for (const name of attributes) {
          const attribute = source.getAttribute(name);
          for (let c = 0; c < attribute.itemSize; c++) {
            let value = attribute.getComponent(id, c);
            if (name === 'position' && s !== 1) value = [centroid.x, centroid.y, centroid.z][c] + (value - [centroid.x, centroid.y, centroid.z][c]) * s;
            out[name].push(value);
          }
        }
      }
      outIndex.push(mapped);
    }
  });
  if (!kept) return null;
  const geometry = new BufferGeometry();
  for (const name of attributes) geometry.setAttribute(name, new Float32BufferAttribute(out[name], source.getAttribute(name).itemSize));
  geometry.setIndex(outIndex);
  geometry.computeBoundingBox(); geometry.computeBoundingSphere();
  return geometry;
}

type Tracked = {
  near: InstancedMesh;
  far: InstancedMesh | null;
  matrices: Matrix4[];
  centers: Vector3[];
  radii: number[];
  state: Int8Array; // 0 near, 1 far, 2 hidden, -1 unset
  canHide: boolean;
  farDistance: number;
  local: Sphere;
  worldKey: Float32Array | null;
};

export type FoliageLod = {
  update(camera: Camera): void;
  dispose(): void;
  /** Triangles currently submitted by the tracked meshes (main pass, before shadow). */
  trianglesNow(): number;
};

const lodFor = (mesh: InstancedMesh) => FOLIAGE_LOD[mesh.userData.asset as string];

/**
 * Wraps the InstancedMeshes in `meshes` (already built, matrices set). The near
 * mesh is reused; far twins are created for foliage meshes that thin well and
 * are added next to their near mesh.
 */
export function createFoliageLod(meshes: readonly InstancedMesh[], options: { minInstances?: number; minTriangles?: number } = {}): FoliageLod {
  const minInstances = options.minInstances ?? 6;
  const minTriangles = options.minTriangles ?? 2000;
  const tracked: Tracked[] = [];
  const ownedGeometry: BufferGeometry[] = [];
  const ownedMeshes: InstancedMesh[] = [];
  for (const near of meshes) {
    if (near.count < minInstances) continue;
    const geometry = near.geometry as BufferGeometry;
    const triangles = Math.min(geometry.drawRange.count, geometry.index?.count ?? geometry.getAttribute('position').count) / 3;
    if (triangles < minTriangles) continue;
    const canHide = !near.castShadow;
    let far: InstancedMesh | null = null;
    const config = lodFor(near);
    const wholeGeometry = geometry.drawRange.start === 0 && (geometry.drawRange.count === Infinity || geometry.drawRange.count >= (geometry.index?.count ?? 0));
    if (config && geometry.index && wholeGeometry) {
      const wood = !(near.material as { map?: unknown }).map;
      const thin = thinComponents(geometry, wood ? config.woodKeepEvery : config.leafKeepEvery, !wood);
      if (thin) {
        ownedGeometry.push(thin);
        far = new InstancedMesh(thin, near.material, near.count);
        far.name = `${near.name} (far)`; far.userData = { ...near.userData, lod: 'far' };
        far.castShadow = near.castShadow; far.receiveShadow = near.receiveShadow; far.frustumCulled = true;
        far.count = 0; far.visible = false;
        near.parent?.add(far);
        ownedMeshes.push(far);
      }
    }
    if (!far && !canHide) continue;
    const matrices: Matrix4[] = [], centers: Vector3[] = [], radii: number[] = [];
    geometry.computeBoundingSphere();
    const local = geometry.boundingSphere!;
    for (let i = 0; i < near.count; i++) { const m = new Matrix4(); near.getMatrixAt(i, m); matrices.push(m); centers.push(new Vector3()); radii.push(0); }
    tracked.push({ near, far, matrices, centers, radii, state: new Int8Array(near.count).fill(-1), canHide, farDistance: config?.farDistance ?? Infinity, local, worldKey: null });
  }
  const frustum = new Frustum(), projection = new Matrix4(), sphere = new Sphere(), scratch = new Matrix4();
  const apply = (t: Tracked, mesh: InstancedMesh, wanted: number) => {
    let n = 0;
    for (let i = 0; i < t.state.length; i++) if (t.state[i] === wanted) mesh.setMatrixAt(n++, t.matrices[i]);
    mesh.count = n; mesh.visible = n > 0; mesh.instanceMatrix.needsUpdate = true;
    if (n) mesh.computeBoundingSphere();
  };
  return {
    update(camera) {
      camera.updateMatrixWorld();
      projection.multiplyMatrices(camera.projectionMatrix, camera.matrixWorldInverse);
      frustum.setFromProjectionMatrix(projection);
      const origin = camera.position;
      for (const t of tracked) {
        let changed = false;
        // World-space centres follow the mesh's own world matrix (parents included), read here because the
        // group is not attached when this is built and may be moved later.
        t.near.updateWorldMatrix(true, false);
        const world = t.near.matrixWorld.elements;
        if (!t.worldKey || world.some((v, k) => v !== t.worldKey![k])) {
          t.worldKey = Float32Array.from(world); changed = true;
          for (let i = 0; i < t.matrices.length; i++) {
            scratch.multiplyMatrices(t.near.matrixWorld, t.matrices[i]);
            t.centers[i].copy(t.local.center).applyMatrix4(scratch);
            t.radii[i] = t.local.radius * Math.cbrt(Math.abs(scratch.determinant()));
          }
          t.state.fill(-1);
        }
        for (let i = 0; i < t.state.length; i++) {
          let next = 0;
          if (t.canHide) {
            // Padded: this runs at the same priority as camera updates, and fast mouse-look must not drop edge instances for a frame.
            sphere.set(t.centers[i], t.radii[i] + CULL_PAD + CULL_PAD_PER_METRE * t.centers[i].distanceTo(origin));
            if (!frustum.intersectsSphere(sphere)) next = 2;
          }
          if (next === 0 && t.far) {
            const d = t.centers[i].distanceTo(origin) - t.radii[i];
            const threshold = t.farDistance + (t.state[i] === 1 ? -FOLIAGE_LOD_HYSTERESIS : FOLIAGE_LOD_HYSTERESIS);
            next = d > threshold ? 1 : 0;
          }
          if (next !== t.state[i]) { t.state[i] = next; changed = true; }
        }
        if (!changed) continue;
        apply(t, t.near, 0);
        if (t.far) apply(t, t.far, 1);
      }
    },
    trianglesNow() {
      let n = 0;
      for (const t of tracked) {
        n += t.near.visible ? t.near.count * (Math.min(t.near.geometry.drawRange.count, t.near.geometry.index?.count ?? t.near.geometry.getAttribute('position').count) / 3) : 0;
        if (t.far) n += t.far.visible ? t.far.count * ((t.far.geometry.index?.count ?? 0) / 3) : 0;
      }
      return n;
    },
    dispose() {
      ownedMeshes.forEach(mesh => { mesh.parent?.remove(mesh); mesh.dispose(); });
      ownedGeometry.forEach(g => g.dispose());
    },
  };
}
