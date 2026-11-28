import { describe, expect, it } from 'vitest';
import { BoxGeometry, Group, Mesh, MeshStandardMaterial, Vector3 } from 'three';
import { attemptWalk, getAgoraColliders, registerAgoraCollision, registerForumCollision } from './walkCollision';
function box(x:number,y:number,z:number,w:number,h:number,d:number,name='Stone') {
  const material=new MeshStandardMaterial();material.name=name;
  const mesh=new Mesh(new BoxGeometry(w,h,d),material);mesh.position.set(x,y,z);mesh.updateMatrixWorld(true);return mesh;
}
describe('grounded forum exploration',()=>{
  it('walks on a surface and blocks leaving its edge',()=>{
    const floor=box(0,-.1,0,4,.2,4),feet=new Vector3(0,0,0);
    expect(attemptWalk(feet,.2,0,[floor])).toBe(true);expect(feet.y).toBeCloseTo(0);
    feet.x=1.95;expect(attemptWalk(feet,.2,0,[floor])).toBe(false);
  });
  it('stops against walls and does not tunnel through them',()=>{
    const floor=box(0,-.1,0,10,.2,10),wall=box(0,1,-.5,3,2,.1),feet=new Vector3(0,0,0);
    expect(attemptWalk(feet,0,-.25,[floor,wall])).toBe(false);
    expect(feet.z).toBe(0);
  });
  it('climbs stair-height changes but rejects a high ledge',()=>{
    const floor=box(0,-.1,0,10,.2,10),step=box(0,.0675,-.5,2,.135,1);
    const feet=new Vector3(0,0,.1);
    expect(attemptWalk(feet,0,-.2,[floor,step])).toBe(true);expect(feet.y).toBeCloseTo(.135);
    const high=box(0,.6,-1.5,2,1.2,1);feet.set(0,0,-.9);
    expect(attemptWalk(feet,0,-.2,[floor,high])).toBe(false);
  });
  it('does not treat the water material as a walkable floor',()=>{
    const water=box(0,-.05,0,4,.1,4,'Water');
    expect(attemptWalk(new Vector3(),.2,0,[water])).toBe(false);
  });
});

it('walks the Agora floor in world coordinates and retains the hidden garden for return', () => {
  const garden=new Group(), room=new Group();
  garden.add(box(0,-.1,0,8,.2,8));
  room.position.set(-39,0,-39);
  room.rotation.y=Math.PI/4;
  room.add(box(0,-.1,0,8,.2,8));
  const releaseGarden=registerForumCollision(garden), releaseRoom=registerAgoraCollision(room);
  try {
    const visitor=new Vector3(-39,0,-39);
    expect(attemptWalk(visitor,.1,0)).toBe(false);
    expect(attemptWalk(visitor,.1,0,getAgoraColliders())).toBe(true);
    releaseRoom();
    expect(getAgoraColliders()).toHaveLength(0);
    expect(attemptWalk(new Vector3(),.1,0)).toBe(true);
  } finally {
    releaseRoom();releaseGarden();
    for(const group of [room,garden])group.traverse(mesh=>{
      if(mesh instanceof Mesh){
        mesh.geometry.dispose();
        const materials=Array.isArray(mesh.material) ? mesh.material : [mesh.material];
        materials.forEach(material=>material.dispose());
      }
    });
  }
});
