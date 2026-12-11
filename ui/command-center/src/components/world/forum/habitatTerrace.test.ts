import { describe, expect, it } from 'vitest';
import { Mesh, MeshBasicMaterial, Raycaster, Vector3 } from 'three';
import { terraceHullGeometry, terraceSurfaceGeometry } from './habitatTerrace';
import { HABITAT_DECOR, HABITAT_SOLIDS, decorSolidSize, habitatHeight, habitatWalkable, onGardenBridge, onHabitat } from './habitatLayout';

it('matches the authored footprints at obstacle edges, bridge crossings and band boundaries', () => {
  const solids = [
    ...HABITAT_SOLIDS,
    ...HABITAT_DECOR.filter(p => p.solid).map(p => ({ name: p.asset, at: p.position, size: decorSolidSize(p) })),
  ];
  for (const margin of [-.1, 0, .3, .47, .5, .51, 1]) {
    function check(x: number, z: number) {
      const expected = onHabitat(x, z, .8) && !solids.some(s =>
        Math.abs(x - s.at[0]) < s.size[0] / 2 + margin && Math.abs(z - s.at[2]) < s.size[2] / 2 + margin
        && (s.name !== 'water garden' || !onGardenBridge(x, z)));
      if (habitatWalkable(x, z, margin) !== expected) throw new Error(`Walkability differs at (${x}, ${z}) for margin ${margin}`);
    }
    for (const { at: [x, , z], size } of solids) {
      check(x, z);
      for (const sign of [-1, 1]) {
        for (const epsilon of [-1e-8, 0, 1e-8]) {
          check(x + sign * (size[0] / 2 + margin + epsilon), z);
          check(x, z + sign * (size[2] / 2 + margin + epsilon));
        }
      }
    }
    for (let z = -56; z <= 16; z += 4) for (let x = -16; x <= 16; x++) check(x, z);
  }
});

describe('continuous rounded terrace',()=>{
  it('covers the whole walkable footprint at its exact height without protruding corner tiles',()=>{
    const geometry=terraceSurfaceGeometry(),material=new MeshBasicMaterial(),mesh=new Mesh(geometry,material),ray=new Raycaster();
    try{
      const positions=geometry.getAttribute('position');
      for(let i=0;i<positions.count;i++){
        const x=positions.getX(i),y=positions.getY(i),z=positions.getZ(i);
        expect(onHabitat(x,z,-.00001)).toBe(true);expect(y).toBeCloseTo(habitatHeight(z),5);
      }
      for(let z=-27.75;z<16;z+=1.5)for(let x=-15.75;x<16;x+=1.5){
        if(!onHabitat(x,z,.12))continue;
        ray.set(new Vector3(x,15,z),new Vector3(0,-1,0));const hit=ray.intersectObject(mesh)[0];
        expect(hit,`supported surface at ${x},${z}`).toBeDefined();expect(hit.point.y).toBeCloseTo(habitatHeight(z),5);
      }
    }finally{geometry.dispose();material.dispose();}
  });
  it('keeps the architectural hull beneath the accessible garden',()=>{
    const geometry=terraceHullGeometry();
    try{
      const positions=geometry.getAttribute('position');
      for(let i=0;i<positions.count;i++){
        const x=positions.getX(i),y=positions.getY(i),z=positions.getZ(i);
        expect([x,y,z].every(Number.isFinite)).toBe(true);expect(onHabitat(x,z,-.00001)).toBe(true);
        expect(y).toBeLessThanOrEqual(habitatHeight(z)+.00001);
      }
    }finally{geometry.dispose();}
  });
});
