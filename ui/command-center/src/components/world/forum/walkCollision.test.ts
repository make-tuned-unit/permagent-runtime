import { describe, expect, it, vi } from 'vitest';
import { BoxGeometry, Group, Mesh, MeshStandardMaterial, Scene, Vector3 } from 'three';
import { attemptWalk, getAgoraColliders, getForumStaticColliders, registerAgoraCollision, registerForumActorCollisions, registerForumCollision } from './walkCollision';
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

it('prunes distant static meshes while keeping side probes and moving actors in range', () => {
  const garden = new Group();
  garden.position.x = 20;
  const floor = box(0, -.1, 0, 8, .2, 8);
  const post = box(.36, 1, .28, .04, 2, .04);
  const distant = box(40, 1, 40, 1, 2, 1);
  distant.name = 'distant';
  garden.add(floor, post, distant);
  const releaseGarden = registerForumCollision(garden);
  const actor = box(40, 1, 0, .1, 2, .5);
  const releaseActor = registerForumActorCollisions([actor]);
  try {
    const distantClone = getForumStaticColliders().find(mesh => mesh.name === 'distant')!;
    const farRaycast = vi.spyOn(distantClone, 'raycast');
    expect(attemptWalk(new Vector3(20, 0, 0), .1, 0)).toBe(false);
    expect(attemptWalk(new Vector3(20, 0, -1), .1, 0)).toBe(true);
    actor.position.set(20.3, 1, -1);
    actor.updateMatrixWorld(true);
    expect(attemptWalk(new Vector3(20, 0, -1), .1, 0)).toBe(false);
    expect(farRaycast).not.toHaveBeenCalled();
  } finally {
    releaseActor();
    releaseGarden();
    for (const mesh of [floor, post, distant, actor]) {
      mesh.geometry.dispose();
      mesh.material.dispose();
    }
  }
});

it('walks the Agora floor in world coordinates and retains the hidden garden for return', () => {
  const garden=new Group(), room=new Group(), scene=new Scene();
  scene.add(garden,room);
  garden.add(box(0,-.1,0,8,.2,8));
  room.position.set(-39,0,-39);
  room.rotation.y=Math.PI/4;
  room.add(box(0,-.1,0,8,.2,8));
  const releaseGarden=registerForumCollision(garden), releaseRoom=registerAgoraCollision(scene,room);
  try {
    const visitor=new Vector3(-39,0,-39);
    expect(attemptWalk(visitor,.1,0)).toBe(false);
    expect(attemptWalk(visitor,.1,0,getAgoraColliders(scene))).toBe(true);
    releaseRoom();
    expect(getAgoraColliders(scene)).toHaveLength(0);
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


it('keeps the first Canvas walkable after leaving an Agora in a second Canvas', () => {
  const sceneA=new Scene(), sceneB=new Scene();
  const floorA=box(0,-.1,0,6,.2,6), floorB=box(0,.2,0,6,.2,6);
  sceneA.add(floorA); sceneB.add(floorB);
  const leaveA=registerAgoraCollision(sceneA,floorA);
  const leaveB=registerAgoraCollision(sceneB,floorB);
  try {
    const feetA=new Vector3(), feetB=new Vector3(0,.3,0);
    expect(attemptWalk(feetA,.1,0,getAgoraColliders(sceneA))).toBe(true);
    expect(attemptWalk(feetB,.1,0,getAgoraColliders(sceneB))).toBe(true);
    expect(feetA.y).toBeCloseTo(0);
    expect(feetB.y).toBeCloseTo(.3);
    leaveB();
    expect(attemptWalk(feetA,.1,0,getAgoraColliders(sceneA))).toBe(true);
    expect(getAgoraColliders(sceneB)).toHaveLength(0);
    expect(feetA.x).toBeCloseTo(.2);
  } finally {
    leaveA(); leaveB();
    for(const floor of [floorA,floorB]){floor.geometry.dispose();floor.material.dispose();}
  }
});
