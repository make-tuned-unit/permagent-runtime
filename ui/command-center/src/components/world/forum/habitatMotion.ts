import { useSyncExternalStore } from 'react';
import { Vector3 } from 'three';
import { ensureForumMotion, getForumMotion, type ForumMotionState } from './ForumInhabitants';
import { habitatElevation, habitatWalkable, HABITAT_STATIONS, stationFor, type Point3 } from './habitatLayout';
import { attemptWalk, getForumStaticColliders } from './walkCollision';
import { getReduceMotion } from '../../../styles/tokens';
import { LOCOMOTION as K } from './agentMotionTokens';
import { baseStep, brakeDistance, filletRoute, gaitFor, newLoco, planStride, restLoco, startStride, stepSpeed, turnStepCount, wrapAngle, type FilletResult, type LocoState } from './agentStride';

const STEP=.5;
/** Planning margin for the start of a segment: the collider radius (walkCollision), not the full 0.47 m planning margin. */
const START_MARGIN=.3;
const key=(x:number,z:number)=>`${x},${z}`;
export function clearHabitatSegment(a:Point3,b:Point3,occupied:readonly Point3[]=[]) {
  const dx=b[0]-a[0],dz=b[2]-a[2],lengthSq=dx*dx+dz*dz;
  for(const other of occupied){
    const t=lengthSq?Math.max(0,Math.min(1,((other[0]-a[0])*dx+(other[2]-a[2])*dz)/lengthSq)):0;
    // A stopped actor may be inside the planning margin already. Permit a
    // route that moves away, while never cutting closer to that neighbour.
    const clearance=Math.min(.84,Math.hypot(a[0]-other[0],a[2]-other[2]));
    if(Math.hypot(a[0]+dx*t-other[0],a[2]+dz*t-other[2])<clearance-1e-6)return false;
  }
  const n=Math.max(1,Math.ceil(Math.hypot(a[0]-b[0],a[2]-b[2])/.15));
  // The start may sit inside the planning margin (walked arcs and brakes graze it by a few cm) as long as it clears the collider radius.
  for(let i=0;i<=n;i++)if(!habitatWalkable(a[0]+(b[0]-a[0])*i/n,a[2]+(b[2]-a[2])*i/n,i===0?START_MARGIN:undefined))return false;
  return true;
}
/** A* over the authored solid footprints, with swept-segment shortcutting. */
export function findHabitatPath(from:Point3,to:Point3,occupied:readonly Point3[]=[]):Point3[] | null {
  const steps=findHabitatPathSteps(from,to,occupied);
  for(;;){const next=steps.next();if(next.done)return next.value;}
}
/** The same search, yielding after every node expansion so background
 *  planners can spread it across tasks (one search can cost tens of ms in a
 *  native WebView). Live user commands use the synchronous wrapper above. */
export function* findHabitatPathSteps(from:Point3,to:Point3,occupied:readonly Point3[]=[]):Generator<void,Point3[] | null,void> {
  if(!habitatWalkable(...[to[0],to[2]] as [number,number]))return null;
  if(occupied.some(p=>Math.hypot(p[0]-to[0],p[2]-to[2])<.84))return null;
  const clear=(a:Point3,b:Point3)=>clearHabitatSegment(a,b,occupied);
  if(clear(from,to))return [[to[0],habitatElevation(to[0],to[2]),to[2]]];
  const nearest=(p:Point3)=>{
    const x=Math.round(p[0]/STEP),z=Math.round(p[2]/STEP);
    const candidates=[];
    for(let dx=-2;dx<=2;dx++)for(let dz=-2;dz<=2;dz++){
      const q:[number,number,number]=[(x+dx)*STEP,0,(z+dz)*STEP];q[1]=habitatElevation(q[0],q[2]);
      if(clear(p,q))candidates.push({x:x+dx,z:z+dz,d:Math.hypot(q[0]-p[0],q[2]-p[2])});
    }
    return candidates.sort((a,b)=>a.d-b.d)[0];
  };
  const start=nearest(from),end=nearest(to);if(!start||!end)return null;
  type Node={x:number;z:number;g:number;f:number;parent?:Node};
  const first:Node={...start,g:0,f:0},open=[first],best=new Map([[key(start.x,start.z),0]]),closed=new Set<string>();
  while(open.length){
    let lowest=0;for(let i=1;i<open.length;i++)if(open[i].f<open[lowest].f)lowest=i;
    const n=open.splice(lowest,1)[0],k=key(n.x,n.z);if(closed.has(k))continue;closed.add(k);
    if(n.x===end.x&&n.z===end.z){
      const points:Point3[]=[[to[0],habitatElevation(to[0],to[2]),to[2]]];let cursor:Node|undefined=n;
      while(cursor){points.unshift([cursor.x*STEP,habitatElevation(cursor.x*STEP,cursor.z*STEP),cursor.z*STEP]);cursor=cursor.parent;}
      const result:Point3[]=[];let anchor=from,i=0;
      while(i<points.length){let furthest=i;while(furthest+1<points.length&&clear(anchor,points[furthest+1]))furthest++;result.push(points[furthest]);anchor=points[furthest];i=furthest+1;}
      return result;
    }
    for(let dx=-1;dx<=1;dx++)for(let dz=-1;dz<=1;dz++){
      if(!dx&&!dz)continue;const x=n.x+dx,z=n.z+dz,nk=key(x,z),g=n.g+Math.hypot(dx,dz);
      if(closed.has(nk)||g>=(best.get(nk)??Infinity))continue;
      if(!clear([n.x*STEP,0,n.z*STEP],[x*STEP,0,z*STEP]))continue;
      best.set(nk,g);open.push({x,z,g,f:g+Math.hypot(x-end.x,z-end.z),parent:n});
    }
    yield;
  }
  return null;
}
export type TravelSource='none'|'user'|'work'|'ambient';
export type TravelState={id:string;label:string;moving:boolean;path:Point3[];destination:Point3|null;blocked:number;replans:number;workArrival:boolean;source:TravelSource;/** Route corners left as planned stops, and the arc radius of each filleted point (speed cap). */stops:Set<Point3>;radius:Map<Point3,number>;/** First point of each arc: the straight leading to it is not speed-capped, the agent slows ahead of it. */arcStarts:Set<Point3>;/** Presentation-facing locomotion state (stride phase, turn, anticipate, heading target). */loco:LocoState};
const travel=new Map<string,TravelState>();
/** Durable user ownership after Stop — ambient/work cannot reclaim until the next *successful* user command. */
const userHold=new Set<string>();
const listeners=new Set<()=>void>();let revision=0;
const publish=()=>{revision++;listeners.forEach(fn=>fn());};

function nearStation(id:string,radius=.55){
  const m=getForumMotion(id),s=stationFor(id);
  return !!m&&Math.hypot(m.x-s.position[0],m.z-s.position[2])<radius;
}

export function initializeHabitatAgent(id:string) {
  const s=stationFor(id),[x,y,z]=s.position,m=ensureForumMotion(id,{x,y,z});
  Object.assign(m,{x,y,z,heading:s.heading,walking:false,strideDistance:0,engaged:'none'});
  userHold.delete(id);
  travel.set(id,{id,label:'At workstation',moving:false,path:[],destination:null,blocked:0,replans:0,workArrival:false,source:'none',stops:new Set(),radius:new Map(),arcStarts:new Set(),loco:newLoco()});
  return m;
}
export function getHabitatTravel(id:string){return travel.get(id);}
export function hasHabitatUserHold(id:string){return userHold.has(id);}
/** Live work may return only when user ownership (hold or active/paused user travel) is absent. */
export function canHabitatWorkReturn(id:string){
  if(userHold.has(id))return false;
  const t=travel.get(id);
  return !(t&&t.source==='user');
}
export function useHabitatTravel(id:string){useSyncExternalStore(fn=>{listeners.add(fn);return()=>listeners.delete(fn);},()=>revision);return travel.get(id);}
function agentObstacles(id:string){
  const points:Point3[]=[];
  for(const s of HABITAT_STATIONS){if(s.id===id)continue;const m=getForumMotion(s.id);if(m)points.push([m.x,m.y,m.z]);}
  return points;
}
/**
 * Issue travel. Priority: user > work > ambient.
 * Default source is always user; callers must pass 'work' or 'ambient' explicitly.
 * A failed user route does not release Stop hold and retains user ownership.
 */
export function commandHabitatAgent(id:string,to:Point3,label='Walking to destination',workArrival=false,source:TravelSource='user') {
  const m=getForumMotion(id);if(!m)return false;
  const current=travel.get(id);
  if(source==='ambient'){
    if(userHold.has(id)||(current&&(current.source==='user'||current.source==='work')))return false;
  }
  if(source==='work'){
    if(!canHabitatWorkReturn(id))return false;
  }
  const path=findHabitatPath([m.x,m.y,m.z],to,agentObstacles(id));
  if(!path){
    if(source==='user'){
      // Failed user route: keep Stop hold; retain user ownership deliberately.
      const next:TravelState={
        id,
        label:'No clear route — choose another place',
        moving:false,
        path:[],
        destination:null,
        blocked:0,
        replans:0,
        workArrival:false,
        source:'user',
        stops:new Set(),radius:new Map(),arcStarts:new Set(),
        loco:newLoco(),
      };
      travel.set(id,next);
      if(m)m.walking=false;
      publish();
    }
    return false;
  }
  if(source==='user')userHold.delete(id);
  // A re-command while walking keeps the stride (phase, speed), or the agent would stutter. A new command clears any heading target.
  const loco=current?.loco&&current.loco.striding?current.loco:newLoco();
  const walking=loco.striding;
  loco.brake=null;loco.headingTarget=null;loco.turnGoal=null;loco.turning=false;loco.lastR=NaN;
  const next:TravelState={id,label,moving:true,path,destination:to,blocked:0,replans:0,workArrival,source,stops:new Set(),radius:new Map(),arcStarts:new Set(),loco};
  travel.set(id,next);
  if(reducedNow()){
    // Reduce Motion: no travel. The path was proven above; the agent relocates and arrival resolves as if it had walked.
    relocate(id,next,m,path);
    return true;
  }
  setRoute(id,next,m,path);
  if(walking)turnWhileWalking(id,next,m);
  publish();
  return true;
}
/** Fillet the route's corners (arcs, slower through them, no stop); a corner that cannot be filleted becomes a planned stop. */
export function setRoute(id:string,t:TravelState,m:ForumMotionState,route:Point3[]):FilletResult{
  const occupied=agentObstacles(id),res=filletRoute([m.x,m.y,m.z],route,(a,b)=>clearHabitatSegment(a,b,occupied),habitatElevation) as FilletResult;
  // filletRoute works in x/z with the terrain's own height; keep the proven route's last point exactly.
  t.path=res.path;t.stops=res.stops;t.radius=res.radius;t.arcStarts=res.arcStarts;lastFillet=res;
  // A tangent point can sit exactly on the agent: drop it, or the first leg has no direction.
  while(t.path.length>1&&!t.stops.has(t.path[0])&&Math.hypot(t.path[0][0]-m.x,t.path[0][2]-m.z)<1e-3)t.path.shift();
  return res;
}
let lastFillet:FilletResult|null=null;
/** Fillet statistics of the most recent route (corners above the fillet threshold, arcs built, planned stops). */
export function getLastHabitatFillet(){return lastFillet;}
/** A route whose first leg turns sharply against the stride in progress: arc out of the current stride, or stop at the next feet-together. */
function turnWhileWalking(id:string,t:TravelState,m:ForumMotionState){
  const l=t.loco,first=t.path[0];if(!first)return;
  const fx=first[0]-m.x,fz=first[2]-m.z,fl=Math.hypot(fx,fz);if(fl<1e-6)return;
  const phi=Math.acos(Math.max(-1,Math.min(1,(l.dirX*fx+l.dirZ*fz)/fl)));
  if(phi<K.filletMinRad)return;
  // The tangent length of the arc is measured from a virtual corner ahead of the agent along its stride direction.
  const occupied=agentObstacles(id),pivotAhead=(len:number):Point3=>{const x=m.x+l.dirX*len,z=m.z+l.dirZ*len;return[x,habitatElevation(x,z),z];};
  for(let r=K.cornerRadiusM;r>=K.cornerMinRadiusM-1e-9;r*=.85){
    const v=pivotAhead(r*Math.tan(phi/2));
    if(!clearHabitatSegment([m.x,m.y,m.z],v,occupied))continue;
    // Only this one corner: the rest of the route was filleted (or marked as a planned stop) when it was set.
    const res=filletRoute([m.x,m.y,m.z],[v,first],(a,b)=>clearHabitatSegment(a,b,occupied),habitatElevation);
    const sane=res.path.every((p,k)=>clearHabitatSegment(k?res.path[k-1]:[m.x,m.y,m.z],p,occupied));
    if(res.fallbacks===0&&res.filleted===1&&sane){
      t.path=[...res.path.slice(0,-1),...t.path];res.radius.forEach((rad,p)=>t.radius.set(p,rad));res.arcStarts.forEach(p=>t.arcStarts.add(p));return;
    }
  }
  // A gentler start corner that cannot be arced is walked through at the walking ease; a sharp one is a planned stop.
  if(phi<=K.turnInPlaceRad)return;
  // Planned stop: finish the stride to feet together, then turn on the spot and go. If that cannot be walked, stop now.
  const stop=stopPointAhead(id,t,m)??([m.x,m.y,m.z] as Point3);
  t.path=[stop,...t.path];t.stops.add(stop);
}
/** The planned-stop point straight ahead: the next feet-together pose, placed so the arrival radius leaves the stride exactly on it. */
function stopPointAhead(id:string,t:TravelState,m:ForumMotionState):Point3|null{
  const l=t.loco,r=(Math.ceil(l.u-1e-6)-l.u)*l.stepM;
  if(r<K.brakeMinM)return [m.x,m.y,m.z]; // already feet together: stop where it stands
  const end=brakeEnd(id,m,l,r+K.arriveM-1e-4);
  return end?[end[0],end[1],end[2]]:null;
}
/** Where a straight brake of r metres would end, or null when it leaves the walkable navmesh, hits a collider or a neighbour. */
function brakeEnd(id:string,m:ForumMotionState,l:LocoState,r:number):Point3|null{
  const probe=new Vector3(m.x,m.y,m.z),n=Math.max(1,Math.ceil(r/.1)),sx=l.dirX*r/n,sz=l.dirZ*r/n;let moved=0;
  for(let i=0;i<n;i++){const bx=probe.x,bz=probe.z;if(!attemptWalk(probe,sx,sz,getForumStaticColliders()))return null;moved+=Math.hypot(probe.x-bx,probe.z-bz);}
  if(moved<r-1e-3)return null;
  const end:Point3=[probe.x,probe.y,probe.z];
  if(!habitatWalkable(end[0],end[2])||!clearHabitatSegment([m.x,m.y,m.z],end,agentObstacles(id)))return null;
  for(const s of HABITAT_STATIONS){if(s.id===id)continue;const o=getForumMotion(s.id);if(o&&Math.hypot(o.x-end[0],o.z-end[2])<.72)return null;}
  return end;
}
/** Reduce Motion relocation (also for an agent already walking when it turns on): resolve arrival at the route's end. */
function relocate(id:string,t:TravelState,m:ForumMotionState,route:readonly Point3[]){
  const end=route[route.length-1],prev=route.length>1?route[route.length-2]:[m.x,m.y,m.z];
  const fx=end[0]-prev[0],fz=end[2]-prev[2];
  m.x=end[0];m.y=end[1];m.z=end[2];m.walking=false;restLoco(t.loco);t.path=[];t.stops.clear();t.radius.clear();t.arcStarts.clear();
  if(!t.workArrival&&Math.hypot(fx,fz)>1e-6)t.loco.headingTarget=Math.atan2(fx,fz);
  resolveArrival(id,t,m);
}
export function stopHabitatAgent(id:string){
  const t=travel.get(id),m=getForumMotion(id);
  userHold.add(id);
  if(t){t.path=[];t.stops.clear();t.radius.clear();t.arcStarts.clear();t.moving=false;t.label='Movement paused';t.destination=null;t.source='user';t.workArrival=false;}
  if(m){m.walking=false;m.engaged='none';}
  if(t&&m)planBrake(id,t,m);else if(t)restLoco(t.loco);
  publish();
}
/** Brake half-step: finish the stride to the next feet-together pose (never more than a step). Dropped if it would leave the navmesh. */
function planBrake(id:string,t:TravelState,m:ForumMotionState){
  const l=t.loco;
  l.turning=false;l.turnGoal=null;l.anticipating=false;l.hold=0;l.headingTarget=null;
  const r=reducedNow()?0:brakeDistance(l);
  if(r>0&&brakeEnd(id,m,l,r)){l.brake={left:r,dirX:l.dirX,dirZ:l.dirZ,v0:l.speed,r0:r};l.nEnd=Math.ceil(l.u-1e-6);}
  else restLoco(l);
}
/** Drop ambient-owned travel without creating a durable user hold. Truthful label by location; a stride in progress is braked out. */
export function clearAmbientHabitatTravel(id:string){
  const t=travel.get(id),m=getForumMotion(id);
  if(!t||t.source!=='ambient')return;
  t.path=[];t.stops.clear();t.radius.clear();t.arcStarts.clear();t.moving=false;t.destination=null;t.source='none';t.workArrival=false;
  t.label=nearStation(id)?'At workstation':'Standing by';
  if(m){m.walking=false;m.engaged='none';}
  if(m)planBrake(id,t,m);else restLoco(t.loco);
  publish();
}
/** Face this yaw: a stationary agent turns toward it (in steps on screen). The heading itself is never assigned. */
export function setHabitatHeadingTarget(id:string,yaw:number){
  const t=travel.get(id),m=getForumMotion(id);
  if(!t||!m||t.loco.striding)return;
  // Already facing it: nothing to turn, so a seated agent that re-asserts its heading every frame still settles.
  if(Math.abs(wrapAngle(yaw-m.heading))<K.turnEps){t.loco.headingTarget=null;return;}
  t.loco.headingTarget=yaw;
}
const feet=new Vector3();
const remainingToStop=(m:{x:number;z:number},t:TravelState)=>{
  let r=0,x=m.x,z=m.z;for(const p of t.path){r+=Math.hypot(p[0]-x,p[2]-z);x=p[0];z=p[2];if(t.stops.has(p))break;}return r;
};
/** Arrival ownership. User/work/ambient travel resolves to none unless an explicit Stop hold remains. */
function resolveArrival(id:string,t:TravelState,m:ForumMotionState){
  t.moving=false;
  restLoco(t.loco);t.stops.clear();t.radius.clear();t.arcStarts.clear();
  if(t.workArrival){
    t.label='At workstation';
    t.loco.headingTarget=stationFor(id).heading;
  }else{
    t.label='Arrived';
  }
  if(!userHold.has(id))t.source='none';
  else t.source='user';
  if(reducedNow())stationaryTurn(m,t,0);
  publish();
}
/** The Reduce Motion flag: the frame driver sets it once per frame; without it (tests, events) it is read directly. */
let reducedFlag:boolean|null=null;
export function setHabitatReducedMotion(v:boolean|null){reducedFlag=v;}
const reducedNow=()=>reducedFlag??getReduceMotion();
/** Rotate the heading toward a yaw at the capped rate (a constant 2.4 rad/s: no proportional tail). Reduce Motion lands it at once. */
function turnToward(m:ForumMotionState,yaw:number,dt:number,instant=false){
  const err=wrapAngle(yaw-m.heading);
  if(instant){m.heading=yaw;return 0;}
  const cap=K.turnRate*dt;
  m.heading+=Math.max(-cap,Math.min(cap,err));
  return wrapAngle(yaw-m.heading);
}
function stationaryTurn(m:ForumMotionState,t:TravelState,dt:number){
  const l=t.loco;
  if(l.headingTarget===null){l.turnGoal=null;return;}
  const target=l.headingTarget;
  if(Math.abs(wrapAngle(target-m.heading))<K.turnEps){l.headingTarget=null;l.turnGoal=null;return;}
  l.turnGoal=target;
  const left=turnToward(m,target,dt,reducedNow());
  if(Math.abs(left)<K.turnEps){l.headingTarget=null;l.turnGoal=null;}
}
export function advanceHabitatAgent(id:string,rawDt:number) {
  const t=travel.get(id),m=getForumMotion(id);if(!m||!t)return;
  m.walking=false;const l=t.loco;
  const dt=Math.min(rawDt,.05);
  if(!t.path.length){
    if(l.brake){advanceBrake(id,t,m,dt);return;}
    l.anticipating=false;stationaryTurn(m,t,dt);return;
  }
  if(reducedNow()){relocate(id,t,m,t.path);return;} // Reduce Motion turned on mid-route
  const style=gaitFor(id),first=t.path[0],dx=first[0]-m.x,dz=first[2]-m.z;
  // The end of this leg of the route: the destination, or a corner that could not be filleted (a planned stop). Tested on the
  // distance left along the route, not on the distance to path[0]: a non-final point can sit within the arrival radius of the end.
  if(remainingToStop(m,t)<K.arriveM){
    let k=0;while(k<t.path.length-1&&!t.stops.has(t.path[k]))k++;
    const legEnd=t.path[k];t.path.splice(0,k+1);
    if(!t.path.length){resolveArrival(id,t,m);return;}
    t.stops.delete(legEnd);l.striding=false;l.speed=0;l.rampT=0;l.lastR=NaN;l.curveV=NaN;l.anticipated=true;return;
  }
  l.headingTarget=null;
  const pace=stationFor(id).pace*style.cadence,yaw=Math.atan2(dx,dz),err=wrapAngle(yaw-m.heading);
  // From a standstill only: turn on the spot when the heading is far off, and let the stepped presentation catch up.
  if(!l.striding&&!l.turning&&Math.abs(err)>K.turnInPlaceRad){
    l.turning=true;l.turnElapsed=0;l.turnHold=turnStepCount(err,K.turnStepMaxRad*style.turnStepScale)*K.turnStepS;l.anticipated=true;l.anticipating=false;
  }
  if(l.turning){
    l.turnGoal=yaw;l.turnElapsed+=dt;
    const left=turnToward(m,yaw,dt);
    if(Math.abs(left)<K.turnEps&&l.turnElapsed>=l.turnHold){l.turning=false;l.turnGoal=null;}
    else return;
  }
  if(!l.striding&&!l.anticipated){
    // Anticipate: hold speed at 0 while the beat plays (not under Reduce Motion).
    l.hold+=dt;l.anticipating=true;
    if(l.hold<K.anticipateS)return;
    l.anticipating=false;l.anticipated=true;
  }
  if(!l.striding)startStride(l);
  const R=remainingToStop(m,t),Rp=Math.max(0,R-K.arriveM+1e-4);
  planStride(l,Rp,baseStep(style),!(Math.abs(R-l.lastR)<=K.replanJumpM));
  // Curvature cap: only while ON an arc; ahead of one the agent decelerates (v^2 <= v_arc^2 + 2 a d).
  let arcR=0,arcDist=0;
  if(t.radius.has(first)&&!t.arcStarts.has(first))arcR=t.radius.get(first)!;
  else{let x=m.x,z=m.z;for(const p of t.path){arcDist+=Math.hypot(p[0]-x,p[2]-z);x=p[0];z=p[2];if(t.stops.has(p))break;if(t.arcStarts.has(p)){arcR=t.radius.get(p)??0;break;}}if(!arcR)arcDist=0;}
  const budget=Math.min(stepSpeed(l,pace,Rp,dt,arcR,arcDist)*dt,Math.max(Rp,1e-4));
  // Follow the route by distance: waypoints are passed exactly (no corner cutting), so the planned stride stays exact.
  let x=m.x,z=m.z,rem=budget,passed=0;
  for(;passed<t.path.length-1&&rem>1e-9;){
    const p=t.path[passed],seg=Math.hypot(p[0]-x,p[2]-z);
    if(seg>rem||t.stops.has(p))break;
    x=p[0];z=p[2];rem-=seg;passed++;
  }
  const q=t.path[passed],qd=Math.hypot(q[0]-x,q[2]-z);
  if(qd>1e-9&&rem>0){const k=Math.min(1,rem/qd);x+=(q[0]-x)*k;z+=(q[2]-z)*k;rem-=Math.min(rem,qd);}
  const consumed=budget-rem,nx=x-m.x,nz=z-m.z;
  const occupied=HABITAT_STATIONS.some(s=>{if(s.id===id)return false;const other=getForumMotion(s.id);return other&&Math.hypot(other.x-m.x-nx,other.z-m.z-nz)<.72;});
  feet.set(m.x,m.y,m.z);
  if(!occupied&&attemptWalk(feet,nx,nz,getForumStaticColliders())){
    m.x=feet.x;m.y=feet.y;m.z=feet.z;m.walking=true;m.strideDistance=(m.strideDistance??0)+consumed;
    if(passed>0)t.path.splice(0,passed);
    l.u+=consumed/l.stepM;l.lastR=R-consumed;
    const ahead=t.path[0],ax=ahead[0]-m.x,az=ahead[2]-m.z,al=Math.hypot(ax,az);
    if(al>1e-9){l.dirX=ax/al;l.dirZ=az/al;}
    m.heading+=wrapAngle(Math.atan2(l.dirX,l.dirZ)-m.heading)*(1-Math.exp(-dt*K.walkEaseRate));t.blocked=0;
  }else{
    // Blocked: the legs wait mid-stride for a short block; a longer one restarts the stride from feet together.
    l.speed=0;l.lastR=NaN;
    t.blocked+=dt;
    if(t.blocked>K.blockGraceS){l.striding=false;l.rampT=0;l.curveV=NaN;}
    if(occupied&&t.destination&&t.blocked>.25&&t.replans<3){
      t.replans++;
      const route=findHabitatPath([m.x,m.y,m.z],t.destination,agentObstacles(id));
      if(route){setRoute(id,t,m,route);t.blocked=0;return;}
    }
    if(t.blocked>3){
      t.moving=false;t.path=[];t.stops.clear();t.radius.clear();t.arcStarts.clear();t.destination=null;t.label='Route occupied — choose another destination';restLoco(l);
      if(userHold.has(id))t.source='user';
      else if(t.source==='ambient')t.source='none';
      publish();
    }
  }
}
/** User Stop: walk out the rest of the stride along the last direction, slowing to the feet-together pose. */
function advanceBrake(id:string,t:TravelState,m:ForumMotionState,dt:number){
  const l=t.loco,b=l.brake!;
  const pace=stationFor(id).pace*gaitFor(id).cadence,step=Math.min(b.left,stepSpeed(l,pace,b.left,dt)*dt),nx=b.dirX*step,nz=b.dirZ*step;
  const occupied=HABITAT_STATIONS.some(s=>{if(s.id===id)return false;const other=getForumMotion(s.id);return other&&Math.hypot(other.x-m.x-nx,other.z-m.z-nz)<.72;});
  feet.set(m.x,m.y,m.z);
  if(occupied||!attemptWalk(feet,nx,nz,getForumStaticColliders())){restLoco(l);return;}
  const moved=Math.hypot(feet.x-m.x,feet.z-m.z);
  m.x=feet.x;m.y=feet.y;m.z=feet.z;m.walking=true;m.strideDistance=(m.strideDistance??0)+moved;
  l.u+=moved/l.stepM;b.left-=moved;
  if(b.left<1e-4)restLoco(l);
}
