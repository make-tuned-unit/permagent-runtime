import { shadowRefreshReasons, shadowRefreshStats } from '../shared/shadowRefreshStats';
import { DirectionalLight, InstancedMesh, Light, Mesh, type Object3D, type Scene } from 'three';

/**
 * Decides, once per main render, whether the sun shadow map must be re-rendered.
 *
 * The habitat's shadow pass re-submits every caster (about 170 calls and 2 M
 * triangles) although only the agents ever move. With `shadowMap.autoUpdate`
 * off, the map is refreshed only when this tracker says something that can
 * change it has changed. It is stale-proof by construction: it looks at the
 * actual casters and lights at render time instead of listening for events, so
 * a new asset, a LOD swap, a lighting switch or a moved robot cannot be missed.
 *
 *   structure   the set of visible shadow casters, their geometry, material,
 *               instance count and instance buffer version     -> immediately
 *   lights      castShadow lights: position, target, shadow camera, map size,
 *               bias                                           -> immediately
 *   motion      each caster's world matrix against the one used for the last
 *               map, in units of one shadow texel (derived from the shadow
 *               camera frustum and map size, 3.7 cm for the sun). Below 4 mm
 *               nothing happens, and the drift accumulates against the last
 *               rendered map, so it cannot grow unnoticed. Under half a texel:
 *               15 Hz (idle sway, typing). Half to one texel (stroll speed):
 *               30 Hz. One texel or more since the last map: this frame.
 */
export const SHADOW_MOTION = {
  /** Absolute floor (m): below this nothing refreshes (further capped at a quarter texel). */
  ignore: 0.004,
  /** Motion under half a texel since the last map: 15 Hz (idle sway, typing). */
  microIntervalMs: 1000 / 15,
  /** Half a texel up to one texel (stroll speed): 30 Hz. One texel or more refreshes at once. */
  strollIntervalMs: 1000 / 30,
  /** Used when no light casts (should not happen while casters exist). */
  fallbackTexel: 0.037,
} as const;

/** World-space size of one shadow-map texel: the smallest across casting lights, from frustum and map size. */
export function shadowTexel(lights: readonly DirectionalLight[]): number {
  let texel = Infinity;
  for (const light of lights) {
    const c = light.shadow.camera as unknown as { left: number; right: number; top: number; bottom: number }, m = light.shadow.mapSize;
    if (m.x > 0 && m.y > 0) texel = Math.min(texel, (c.right - c.left) / m.x, (c.top - c.bottom) / m.y);
  }
  return Number.isFinite(texel) && texel > 0 ? texel : SHADOW_MOTION.fallbackTexel;
}

/** Meshes flagged `userData.dynamicInstances` move their instances without moving the mesh. */
const isDynamic = (mesh: Mesh): boolean => (mesh as InstancedMesh).isInstancedMesh === true && mesh.userData.dynamicInstances === true;
/** Instances the shadow pass draws (a rig may draw more in the shadow pass than in the main pass). */
const shadowCount = (mesh: Mesh): number => typeof mesh.userData.shadowCount === 'number' ? mesh.userData.shadowCount : (mesh as InstancedMesh).count;

const mix = (h: number, n: number) => Math.imul(h ^ (n | 0), 16777619) >>> 0;
const q = (v: number) => Math.round(v * 1000);

export class ShadowDirtyTracker {
  private forced = true;
  private structure = 0;
  private casterCount = -1;
  private lastRenderMs = -Infinity;
  private snapshot = new Map<Object3D, Float32Array>();
  private slotSnapshot = new Map<Object3D, Float32Array>();
  /** Why each refresh happened, for receipts. */
  readonly reasons = { forced: 0, structure: 0, motion: 0, interval: 0 };
  private casters: Mesh[] = [];
  private lights: DirectionalLight[] = [];
  /** Force the next decision to refresh (context restore, explicit invalidation). */
  mark() { this.forced = true; }

  private collect(node: Object3D) {
    if (!node.visible) return;
    if ((node as Mesh).isMesh && node.castShadow) this.casters.push(node as Mesh);
    else if ((node as Light).isLight && (node as DirectionalLight).castShadow) this.lights.push(node as DirectionalLight);
    for (const child of node.children) this.collect(child);
  }

  /** True when the shadow map should be re-rendered for this frame. Commits its baseline when it is. */
  update(scene: Scene, nowMs: number): boolean {
    shadowRefreshStats.decisions++;
    // Matrices must be current before they are compared. three repeats this walk inside render() (it recomposes
    // local matrices again); the duplicate costs about 0.07 ms per frame on the habitat, which we accept.
    scene.updateMatrixWorld();
    this.casters.length = 0; this.lights.length = 0;
    this.collect(scene);
    let hash = 2166136261;
    for (const mesh of this.casters) {
      hash = mix(hash, mesh.id); hash = mix(hash, mesh.geometry.id);
      for (const material of Array.isArray(mesh.material) ? mesh.material : [mesh.material]) { hash = mix(hash, (material as unknown as { id: number }).id); hash = mix(hash, material.version); }
      hash = mix(hash, mesh.geometry.drawRange.count === Infinity ? -1 : mesh.geometry.drawRange.count);
      hash = mix(hash, mesh.geometry.drawRange.start);
      if ((mesh as InstancedMesh).isInstancedMesh) {
        const i = mesh as InstancedMesh;
        // Dynamic instances (the instanced hero rig) rewrite their matrices every frame, so the buffer version says
        // nothing; membership (the count the shadow pass draws) is structure, per-slot motion is measured below.
        if (isDynamic(i)) hash = mix(hash, shadowCount(i));
        else { hash = mix(hash, i.count); hash = mix(hash, i.instanceMatrix.version); }
      }
    }
    for (const light of this.lights) {
      const s = light.shadow, c = s.camera as unknown as { left: number; right: number; top: number; bottom: number; near: number; far: number };
      for (const n of [light.id, q(light.position.x), q(light.position.y), q(light.position.z), q(light.target.position.x), q(light.target.position.y), q(light.target.position.z),
        s.mapSize.x, s.mapSize.y, q(s.bias), q(s.normalBias), q(c.left), q(c.right), q(c.top), q(c.bottom), q(c.near), q(c.far)]) hash = mix(hash, n);
    }
    const changed = this.forced || hash !== this.structure || this.casters.length !== this.casterCount;
    const texel = shadowTexel(this.lights);
    let motion = 0;
    if (!changed) {
      for (const mesh of this.casters) {
        const was = this.snapshot.get(mesh), now = mesh.matrixWorld.elements;
        if (!was) { motion = Infinity; break; }
        // Translation in metres; rotation and scale elements act through the part's own radius
        // (a 2 degree turn moves a 0.3 m forearm 1 cm, not 3.5 cm as a 1 m lever would say).
        const geometry = mesh.geometry; if (!geometry.boundingSphere) geometry.computeBoundingSphere();
        // A part pivoting at one end (arm, leg) swings its far tip: centre offset plus radius, in world scale.
        const bound = geometry.boundingSphere, scale = Math.cbrt(Math.abs(mesh.matrixWorld.determinant()));
        const lever = Math.max(.05, ((bound ? bound.center.length() + bound.radius : 1)) * scale);
        for (let i = 0; i < 15; i++) { const d = Math.abs(now[i] - was[i]) * (i >= 12 ? 1 : lever); if (d > motion) motion = d; }
        if (motion >= texel) break;
        if (isDynamic(mesh)) {
          // Per instance slot, against the matrices of the last map: the same texel tiers and lever arm, with the
          // slot's own scale (the mesh's matrixWorld never changes for an InstancedMesh).
          const slots = this.slotSnapshot.get(mesh), live = (mesh as InstancedMesh).instanceMatrix.array, count = shadowCount(mesh);
          if (!slots || slots.length !== count * 16) { motion = Infinity; break; }
          const reach = (bound ? bound.center.length() + bound.radius : 1) * scale;
          for (let s = 0; s < count && motion < texel; s++) {
            const o = s * 16, sx = Math.hypot(live[o], live[o + 1], live[o + 2]), sy = Math.hypot(live[o + 4], live[o + 5], live[o + 6]), sz = Math.hypot(live[o + 8], live[o + 9], live[o + 10]);
            const arm = Math.max(.05, reach * Math.cbrt(sx * sy * sz));
            for (let i = 0; i < 15; i++) { const d = Math.abs(live[o + i] - slots[o + i]) * (i >= 12 ? 1 : arm); if (d > motion) motion = d; }
          }
          if (motion >= texel) break;
        }
      }
    }
    const interval = motion >= texel * .5 ? SHADOW_MOTION.strollIntervalMs : SHADOW_MOTION.microIntervalMs;
    const refresh = changed || motion >= texel || (motion >= Math.min(SHADOW_MOTION.ignore, texel * .25) && nowMs - this.lastRenderMs >= interval);
    if (!refresh) return false;
    shadowRefreshStats.refreshes++;
    const reason = this.forced ? 'forced' : changed ? 'structure' : motion >= texel ? 'motion' : 'interval';
    this.reasons[reason]++; shadowRefreshReasons[reason]++;
    this.forced = false; this.structure = hash; this.casterCount = this.casters.length; this.lastRenderMs = nowMs;
    // Reuse each caster's buffer; drop entries for casters that left.
    const next = new Map<Object3D, Float32Array>();
    for (const mesh of this.casters) { const buffer = this.snapshot.get(mesh) ?? new Float32Array(16); buffer.set(mesh.matrixWorld.elements); next.set(mesh, buffer); }
    this.snapshot = next;
    const nextSlots = new Map<Object3D, Float32Array>();
    for (const mesh of this.casters) {
      if (!isDynamic(mesh)) continue;
      const count = shadowCount(mesh), buffer = this.slotSnapshot.get(mesh);
      const copy = buffer && buffer.length === count * 16 ? buffer : new Float32Array(count * 16);
      copy.set(((mesh as InstancedMesh).instanceMatrix.array as Float32Array).subarray(0, count * 16)); nextSlots.set(mesh, copy);
    }
    this.slotSnapshot = nextSlots;
    return true;
  }
}
