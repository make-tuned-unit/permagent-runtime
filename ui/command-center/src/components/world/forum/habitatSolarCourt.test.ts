import { describe, expect, it } from 'vitest';
import { Box3, MathUtils, Mesh, MeshStandardMaterial, Raycaster, ShaderLib, Texture, Vector3 } from 'three';
import { buildHabitatArchitecture } from './HabitatArchitecture';
import { DetailBuilder, finishDetails } from './habitatGeometry';
import { habitatElevation, habitatWalkable } from './habitatLayout';
import { buildArborLamps, buildSolarCrest, TERRACE_PATHS } from './habitatSolarCourt';

function complete<T>(steps: Generator<void, T>) {
  let result = steps.next();
  while (!result.done) result = steps.next();
  return result.value;
}

describe('Solar court', () => {
  it('routes the inlaid paths between the existing obstacles at walking clearance', () => {
    for (const [start, end, from, to] of Object.values(TERRACE_PATHS)) {
      for (let i=0;i<=120;i++) {
        const depth = 8 + i/20;
        const x = MathUtils.lerp(start,end,MathUtils.smoothstep(depth,from,to));
        for (const offset of [-.35,0,.35]) {
          expect(habitatWalkable(x+offset,-depth), `x=${x+offset} z=${-depth}`).toBe(true);
        }
      }
    }
  });

  it('keeps the complete architecture within its batch budget and upgrades the built surfaces in place', () => {
    const maps = Array.from({length: 9}, () => new Texture());
    const { group, materials, applyMaps } = complete(buildHabitatArchitecture());
    const owned = new Set(materials);
    let draws = 0, faces = 0;
    group.traverse(node => {
      if (!(node instanceof Mesh)) return;
      const g = node.geometry;
      faces += (g.index?.count ?? g.attributes.position.count) / 3;
      draws++;
      for (const m of Array.isArray(node.material) ? node.material : [node.material]) owned.add(m);
    });
    try {
      // Baseline before the inlay and rail work: 31 meshes, 203,840 triangles,
      // including the telescope. Count the whole build even outside the frustum.
      expect(draws).toBeLessThanOrEqual(31);
      expect(faces).toBeLessThan(150_000);

      // Probe every board on the two ramps and the level span. The new
      // supports stay below the deck, including where it meets the terrace.
      group.updateMatrixWorld();
      const ray = new Raycaster(new Vector3(),new Vector3(0,-1,0));
      for (let x=1.125;x<7;x+=.25) {
        for (const z of [-3.1,-2.2,-1.3]) {
          ray.ray.origin.set(x, 1.5, z);
          const top = ray.intersectObject(group,true)[0];
          expect(top.point.y).toBeCloseTo(habitatElevation(x,z),2);
        }
      }

      const paving = materials.find(m => m.customProgramCacheKey().startsWith('habitat-solar-court'));
      expect(paving).toBeDefined();
      applyMaps(maps.slice(0, 8));
      expect(materials.every(m => !m.map && !m.normalMap && !m.roughnessMap)).toBe(true);
      applyMaps(maps);
      expect(materials.filter(m => m.map)).toHaveLength(3);
      expect(paving!.map).toBe(maps[3]);
      expect(paving!.normalMap).toBe(maps[4]);
      expect(paving!.roughnessMap).toBe(maps[5]);
      const versions = materials.map(m => m.version);
      applyMaps([...maps]);
      expect(materials.map(m => m.version)).toEqual(versions);

      // Exercise the two stacked hooks against the installed Three shader.
      const shader = {...ShaderLib.standard, uniforms:{}} as Parameters<MeshStandardMaterial["onBeforeCompile"]>[0];
      paving!.onBeforeCompile(shader, undefined as never);
      expect(shader.vertexShader).toContain('vNormalMapUv=vMapUv');
      expect(shader.vertexShader).toContain('vCourtXZ = (modelMatrix');
      expect(shader.fragmentShader).toContain('fwidth(vCourtXZ)');
      expect(shader.fragmentShader).toContain('terracePaths(vCourtXZ');
      expect(shader.fragmentShader).toContain('roughnessFactor = mix');
      expect(shader.fragmentShader).toContain('metalnessFactor = mix');
      expect(shader.fragmentShader).toContain('mix(normal, nonPerturbedNormal');
    } finally {
      finishDetails(group);
      owned.forEach(m => m.dispose());
      maps.forEach(m => m.dispose());
    }
  // Coverage instrumentation makes this whole-build check about ten times slower.
  }, 60_000);

  it('keeps the new overhead objects clear of the walking surface and agent sight lines', () => {
    const finishes = {
      bronze: new MeshStandardMaterial(), glass: new MeshStandardMaterial(),
      glow: new MeshStandardMaterial(), dark: new MeshStandardMaterial(),
    };
    try {
      for (const [make, minY, maxY] of [[buildArborLamps, 2.2, 3.9], [buildSolarCrest, 7.8, 11.9]] as const) {
        const details = new DetailBuilder();
        complete(make(details, finishes));
        const group = details.finish('Court details');
        try {
          const bounds = new Box3().setFromObject(group);
          expect(bounds.isEmpty()).toBe(false);
          expect(bounds.min.y).toBeGreaterThan(minY);
          expect(bounds.max.y).toBeLessThan(maxY);
          expect(group.children.length).toBeLessThanOrEqual(Object.keys(finishes).length);
        } finally { finishDetails(group); }
      }
    } finally { Object.values(finishes).forEach(m => m.dispose()); }
  });

  it('keeps both end profiles of sloping rails with one straight segment', () => {
    const material = new MeshStandardMaterial();
    const details = new DetailBuilder();
    details.tube([[0,0,0],[3,4,0]], .04, material);
    const group = details.finish('Rail');
    try {
      const geometry = (group.children[0] as Mesh).geometry;
      expect(geometry.index!.count / 3).toBe(12);
      const point = new Vector3(), axis = new Vector3(.6,.8,0);
      const ends = [0,0];
      const positions = geometry.getAttribute('position');
      for (let i=0;i<positions.count;i++) {
        point.fromBufferAttribute(positions,i);
        const end = Math.round(point.dot(axis) / 5);
        expect(point.dot(axis)).toBeCloseTo(end * 5, 5);
        expect(point.addScaledVector(axis,-end*5).length()).toBeCloseTo(.04, 5);
        ends[end]++;
      }
      expect(ends).toEqual([7,7]);
    } finally { finishDetails(group); material.dispose(); }
  });
});
