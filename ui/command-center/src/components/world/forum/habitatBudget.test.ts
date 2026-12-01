import { describe, expect, it } from 'vitest';
import { BoxGeometry, BufferGeometry, Float32BufferAttribute, Group, InstancedMesh, Matrix4, Mesh, MeshStandardMaterial, Object3D, PerspectiveCamera } from 'three';
import { buildHabitatPlanting, PLANTING_CELL } from './HabitatPlanting';
import { DetailBuilder } from './habitatGeometry';
import { decorCastsShadow } from './HeroGardenKit';
import { createFoliageLod, FOLIAGE_LOD, thinComponents } from './gardenInstanceLod';
import { buildHeroRobot, disposeHeroRobot, sharedRobotMaterialCount } from './heroRobot';
import { buildHeroBlueprint } from './heroBlueprint';
import { assembleHeroRig, heroFrustum } from './heroRigInstanced';
import { createAgentPose } from './agentPose';
import { loadHeroKit } from './heroKitFixture';
import { ROSTER } from '../agents';

const tris = (g: BufferGeometry) => (g.index?.count ?? g.getAttribute('position').count) / 3;
function run<T>(gen: Generator<void, T>): T { let n = gen.next(); while (!n.done) n = gen.next(); return n.value; }

/** `count` disjoint 2-triangle quads ("leaves"), one component each, spaced along X. */
function leafSoup(count: number, spacing = 1) {
  const pos: number[] = [], idx: number[] = [];
  for (let i = 0; i < count; i++) {
    const b = pos.length / 3;
    const x = i * spacing; pos.push(x, 0, 0, x + .2, 0, 0, x + .2, .2, 0, x, .2, 0);
    idx.push(b, b + 1, b + 2, b, b + 2, b + 3);
  }
  const g = new BufferGeometry();
  g.setAttribute('position', new Float32BufferAttribute(pos, 3));
  g.setIndex(idx);
  return g;
}

// World bible law is < 500k triangles; the 2026-11-30 triage measured 9.68 M at Arrival (day).
// A renderer-level count needs WebGL (not available in vitest), so these guard the structural causes.
describe('habitat frame budget (structural guards)', () => {
  it('planting stays under its triangle budget and is split into culling-sized batches', () => {
    const built = run(buildHabitatPlanting());
    try {
      let total = 0, meshes = 0;
      built.group.traverse(o => {
        if (!(o instanceof Mesh)) return;
        meshes++; o.geometry.computeBoundingSphere();
        total += tris(o.geometry) * (o instanceof InstancedMesh ? o.count : 1);
        // A batch whose bounds span the habitat can never be frustum culled.
        if (!(o instanceof InstancedMesh)) expect(o.geometry.boundingSphere!.radius).toBeLessThan(45);
        expect(o.castShadow).toBe(false);
      });
      expect(total).toBeLessThan(1_250_000); // was 2.47 M
      expect(meshes).toBeGreaterThan(20);
      const leafMeshes = built.group.children.filter(o => o instanceof InstancedMesh) as InstancedMesh[];
      expect(leafMeshes.length).toBeGreaterThan(8);
      for (const m of leafMeshes) { m.computeBoundingSphere(); expect(m.boundingSphere!.radius).toBeLessThan(PLANTING_CELL * 1.5); }
    } finally { built.materials.forEach(m => m.dispose()); }
  }, 60000);

  it('DetailBuilder cells give each batch local bounds', () => {
    const m = new MeshStandardMaterial(), b = new DetailBuilder(10);
    for (let i = 0; i < 40; i++) b.add(new BoxGeometry(1, 1, 1), [(i % 8) * 20, 0, Math.floor(i / 8) * 20], [1, 1, 1], m);
    const group = b.finish('cells');
    expect(group.children.length).toBe(40);
    group.children.forEach(c => { const g = (c as Mesh).geometry; g.computeBoundingSphere(); expect(g.boundingSphere!.radius).toBeLessThan(2); });
  });

  it('shadow casters: shrub branches and ground flowers do not cast; trunks and leaf crowns do', () => {
    expect(decorCastsShadow('shrub', 'shrub_•_hierarchical_woody_structure')).toBe(false);
    expect(decorCastsShadow('flowers', 'x')).toBe(false);
    expect(decorCastsShadow('shrub', 'shrub_•_curled_atlas_leaves')).toBe(true);
    expect(decorCastsShadow('canopy', 'canopy_•_hierarchical_woody_structure')).toBe(true);
  });

  it('foliage thinning keeps every n-th component, enlarged to keep area', () => {
    const soup = leafSoup(90), thin = thinComponents(soup, 3, true)!;
    expect(thin).not.toBeNull();
    expect(tris(thin)).toBe(tris(soup) / 3);
    thin.computeBoundingBox();
    const first = thin.getAttribute('position');
    expect(Math.abs(first.getX(1) - first.getX(0))).toBeCloseTo(.2 * Math.sqrt(3), 5);
    expect(thinComponents(leafSoup(10), 3, true)).toBeNull(); // too few to pay
  });

  it('LOD swaps distant foliage to the thinned twin', () => {
    const mat = new MeshStandardMaterial(); (mat as unknown as { map: object }).map = {};
    const host = new Group(), mesh = new InstancedMesh(leafSoup(90), mat, 8);
    mesh.castShadow = true; mesh.userData.asset = 'shrub'; host.add(mesh);
    for (let i = 0; i < 8; i++) mesh.setMatrixAt(i, new Matrix4().makeTranslation(0, 0, i < 4 ? -5 : -60));
    const lod = createFoliageLod([mesh], { minTriangles: 10 });
    const cam = new PerspectiveCamera(60, 1, .1, 500); cam.lookAt(0, 0, -1);
    lod.update(cam);
    const far = host.children.find(c => c !== mesh) as InstancedMesh;
    expect(mesh.count).toBe(4); expect(far.count).toBe(4);
    expect(lod.trianglesNow()).toBeLessThan(8 * tris(mesh.geometry));
    lod.dispose(); expect(host.children.length).toBe(1);
  });

  it('robots share materials across agents; only the Eyes are per-agent', () => {
    const scene = new Group(), robot = new Object3D(), head = new Group();
    robot.name = 'robot'; head.name = 'Head'; robot.add(head); scene.add(robot);
    for (const name of ['Ceramic • a', 'Brass • b', 'Eyes • c', 'Faceplate • d']) head.add(new Mesh(new BoxGeometry(), Object.assign(new MeshStandardMaterial(), { name })));
    const a = buildHeroRobot(scene, 'henry'), b = buildHeroRobot(scene, 'reader'), c = buildHeroRobot(scene, 'strix');
    const by = (r: typeof a, n: string) => r.materials.find(m => m.name.startsWith(n));
    expect(by(a, 'Brass')).toBe(by(b, 'Brass'));
    expect(by(a, 'Faceplate')).toBe(by(b, 'Faceplate'));
    expect(by(a, 'Ceramic')).toBe(by(b, 'Ceramic'));
    expect(by(a, 'Eyes')).not.toBe(by(b, 'Eyes'));
    expect(by(c, 'Ceramic')).not.toBe(by(a, 'Ceramic'));
    [a, b, c].forEach(disposeHeroRobot);
    expect(sharedRobotMaterialCount()).toBe(0);
  });

  const rows = (mesh: InstancedMesh, zs: number[]) => zs.forEach((z, i) => mesh.setMatrixAt(i, new Matrix4().makeTranslation(0, 0, z)));
  const lookingDown = () => { const c = new PerspectiveCamera(60, 1, .1, 500); c.lookAt(0, 0, -1); return c; };

  it('casters are never hidden per instance: an off-screen tree still shadows the ground in view', () => {
    const mat = new MeshStandardMaterial(); (mat as unknown as { map: object }).map = {};
    const host = new Group(), tree = new InstancedMesh(leafSoup(90, .001), mat, 8);
    tree.castShadow = true; tree.userData.asset = 'shrub'; host.add(tree);
    rows(tree, [-5, -6, -7, -8, 5, 6, 7, 8]); // half behind the camera
    const lod = createFoliageLod([tree], { minTriangles: 10 }); lod.update(lookingDown());
    const far = host.children.find(c => c !== tree) as InstancedMesh;
    expect(tree.count + far.count).toBe(8);
    lod.dispose();
  });

  it('non-casters behind the camera are hidden and the survivors are compacted to the front of the buffer', () => {
    const host = new Group(), flowers = new InstancedMesh(leafSoup(90, .001), new MeshStandardMaterial(), 8);
    flowers.castShadow = false; flowers.userData.asset = 'flowers'; host.add(flowers);
    rows(flowers, [30, 5, 40, 6, 7, 50, 8, 9].map((z, i) => (i % 2 ? -z : z))); // odd indices in front of the camera
    const lod = createFoliageLod([flowers], { minTriangles: 10 }); lod.update(lookingDown());
    expect(flowers.count).toBe(4);
    const m = new Matrix4(), z: number[] = [];
    for (let i = 0; i < 4; i++) { flowers.getMatrixAt(i, m); z.push(m.elements[14]); }
    expect(z.every(v => v !== 0 && v < 0)).toBe(true);
    lod.dispose();
  });

  it('LOD hysteresis: an instance near the far boundary does not flip back and forth', () => {
    const mat = new MeshStandardMaterial(); (mat as unknown as { map: object }).map = {};
    const host = new Group(), shrub = new InstancedMesh(leafSoup(90, .001), mat, 1); shrub.castShadow = true; shrub.userData.asset = 'shrub'; host.add(shrub);
    shrub.setMatrixAt(0, new Matrix4().makeTranslation(0, 0, 0));
    const lod = createFoliageLod([shrub], { minTriangles: 10, minInstances: 1 });
    const far = host.children.find(c => c !== shrub) as InstancedMesh;
    const at = (distance: number) => { const c = new PerspectiveCamera(60, 1, .1, 500); c.position.set(0, 0, distance); lod.update(c); return far.count === 1 ? 'far' : 'near'; };
    const edge = FOLIAGE_LOD.shrub.farDistance;
    expect(at(edge - 3)).toBe('near');
    expect(at(edge + 0.5)).toBe('near');        // inside the hysteresis band: stays near
    expect(at(edge + 6)).toBe('far');
    expect(at(edge - 0.5)).toBe('far');         // back inside the band: stays far
    expect(at(edge - 6)).toBe('near');
    lod.dispose();
  });

  it('LOD tests run in world space: a transformed parent, set after construction, moves the distance decision', () => {
    const mat = new MeshStandardMaterial(); (mat as unknown as { map: object }).map = {};
    const parent = new Group(), shrub = new InstancedMesh(leafSoup(90, .001), mat, 1); shrub.castShadow = true; shrub.userData.asset = 'shrub'; parent.add(shrub);
    shrub.setMatrixAt(0, new Matrix4()); // at the parent's origin
    const lod = createFoliageLod([shrub], { minTriangles: 10, minInstances: 1 });
    const far = parent.children.find(c => c !== shrub) as InstancedMesh;
    const cam = new PerspectiveCamera(60, 1, .1, 500); cam.position.set(0, 0, 5); // 5 m from the origin
    lod.update(cam); expect(far.count).toBe(0);
    parent.position.set(0, 0, -(FOLIAGE_LOD.shrub.farDistance + 20)); // moved far away after construction
    lod.update(cam); expect(far.count).toBe(1);
    parent.position.set(0, 0, 0); lod.update(cam); expect(far.count).toBe(0);
    lod.dispose();
  });
});

// World Phase 1 S4 (design 6): robot draw calls go from about 363 (main + shadow) to about 85 with all twelve in
// view, triangles do not rise. Analytic from the real kit's part and wardrobe census (a renderer trace needs WebGL).
describe('instanced hero rig budget (flag worldRig=instanced)', () => {
  it('cuts robot draw calls with all twelve in view and never raises triangles', async () => {
    const kit = await loadHeroKit(), blueprint = buildHeroBlueprint(kit), ids = ROSTER.map(a => a.id), n = ids.length;
    const rig = assembleHeroRig(blueprint, ids);
    ids.forEach((_, i) => rig.write(i, { x: i * .4, y: 0, z: 0, heading: 0 }, createAgentPose()));
    const everything = new PerspectiveCamera(60, 1, .1, 500); everything.position.set(2, 2, 12); everything.lookAt(2, 1, 0); everything.updateMatrixWorld();
    rig.commit(heroFrustum(everything));
    const census = rig.census();
    const parts = blueprint.parts.length, casters = blueprint.parts.filter(p => p.castShadow).length;
    // Pivot rig: one mesh per part, per robot, in each pass it appears in; wardrobe meshes are the same on both rigs.
    const pivotMain = n * (parts + 1) + rig.wardrobe.meshes, pivotShadow = n * casters + rig.wardrobe.casters;
    const instMain = census.mainCalls + rig.wardrobe.meshes, instShadow = census.shadowCalls + rig.wardrobe.casters;
    expect(census.mainCalls).toBe(parts + 1); expect(census.shadowCalls).toBe(casters);
    expect(instMain + instShadow).toBeLessThan((pivotMain + pivotShadow) / 2.5);
    expect(pivotMain + pivotShadow - (instMain + instShadow)).toBe((n - 1) * (parts + 1 + casters));
    // Triangles: the same robots draw the same parts (plus the 24x12 mouth sphere the pivot rig also draws): equal, not higher.
    const robotTris = blueprint.parts.reduce((t, p) => t + p.triangles, 0), mouthTris = 24 * 12 * 2 - 24 * 2;
    expect(census.mainTriangles).toBe(n * (robotTris + mouthTris));
    expect(census.shadowTriangles).toBe(n * blueprint.parts.filter(p => p.castShadow).reduce((t, p) => t + p.triangles, 0));
    console.info(`robot calls main+shadow: pivot ${pivotMain}+${pivotShadow}=${pivotMain + pivotShadow}, instanced ${instMain}+${instShadow}=${instMain + instShadow} (wardrobe ${rig.wardrobe.meshes} meshes/${rig.wardrobe.casters} casters), robot tris ${n * robotTris}`);
    rig.dispose(); blueprint.dispose();
  });

  it('one robot in view draws one instance of every mesh; robots far outside the view and the shadow throw add nothing', async () => {
    const kit = await loadHeroKit(), blueprint = buildHeroBlueprint(kit), ids = ROSTER.map(a => a.id), rig = assembleHeroRig(blueprint, ids);
    const cam = new PerspectiveCamera(50, 1, .1, 200); cam.position.set(0, 1.5, 10); cam.lookAt(0, 1, 0); cam.updateMatrixWorld();
    ids.forEach((_, i) => rig.write(i, { x: i === 0 ? 0 : 80 + i, y: 0, z: 0, heading: 0 }, createAgentPose()));
    rig.commit(heroFrustum(cam));
    const one = rig.census();
    expect(one.mainCalls).toBe(blueprint.parts.length + 1); // one robot in view: every mesh draws one instance
    expect(one.mainTriangles).toBe(blueprint.parts.reduce((t, p) => t + p.triangles, 0) + 24 * 12 * 2 - 24 * 2);
    expect(one.shadowCalls).toBe(blueprint.parts.filter(p => p.castShadow).length);
    rig.dispose(); blueprint.dispose();
  });
});
