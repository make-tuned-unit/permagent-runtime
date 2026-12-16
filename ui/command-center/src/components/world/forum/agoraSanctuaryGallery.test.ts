import { afterAll, expect, it } from 'vitest';
import { DoubleSide, Mesh, MeshBasicMaterial, Raycaster, Vector3 } from 'three';
import { buildAgoraGallery, buildAgoraLights, buildAgoraSanctuary } from './agoraSanctuaryGeometry';
import { buildAgoraTable, notePosition, poseAtTable, seat, tableZ } from './agoraTableModel';
import { createAgoraLetter, placeAgoraLetter } from './agoraLetter';
import { createAgentPose } from './agentPose';

const court = buildAgoraSanctuary();
const gallery = buildAgoraGallery();
const light = buildAgoraLights(court);
const props = new Mesh(gallery,new MeshBasicMaterial({side:DoubleSide}));
afterAll(() => {
  court.dispose(); gallery.dispose(); light.dispose(); props.material.dispose();
});

it('bounds the gallery and leaves the gate, delegates and letter visible in both camera modes', () => {
  expect(gallery.index!.count/3).toBeLessThan(12500);
  expect(gallery.attributes.position.count).toBe(gallery.attributes.uv.count);
  expect(gallery.attributes.position.array.every(Number.isFinite)).toBe(true);
  const p = new Vector3();
  for (let i=0; i<gallery.attributes.position.count; i++) {
    p.fromBufferAttribute(gallery.attributes.position,i);
    if (!gallery.boundingSphere!.containsPoint(p)) throw new Error('Gallery vertex outside culling volume');
  }
  for (const eye of [new Vector3(0,2.55,-13), new Vector3(1.6,3.45,-17.8)]) {
    const targets = [new Vector3(0,4.77,0),new Vector3(0,1,tableZ)];
    for(const side of [-1,1]) targets.push(new Vector3(seat*side,1.55,tableZ));
    for(let i=0;i<=8;i++) targets.push(notePosition(new Vector3(),1,i*.25).add(new Vector3(0,0,tableZ)));
    for (const target of targets) {
      const delta = target.sub(eye), distance = delta.length();
      expect(new Raycaster(eye,delta.normalize(),0,distance).intersectObject(props)).toHaveLength(0);
    }
  }
});

it('anchors the halos to lanterns and keeps drifting lights clear of the exchange', () => {
  const { position, uv } = light.attributes;
  expect(position.count).toBeLessThan(350);
  expect(uv.count).toBe(position.count);
  let fixtures = 0;
  for(let i=0;i<position.count;i++) {
    if (!uv.getX(i)) { fixtures++; continue; }
    expect(Math.abs(position.getX(i))>3 || position.getY(i)>3.8).toBe(true);
  }
  expect(fixtures).toBe(court.userData.lamps.length);
  expect(fixtures).toBeGreaterThan(20);
});

it.each([-1,1])('hands off a sealed note in direction %s with a static reduced-motion landing', direction => {
  const letter = createAgoraLetter(direction);
  const sender = createAgentPose(), recipient = createAgentPose();
  placeAgoraLetter(letter,direction,0);
  expect(letter.visible).toBe(false);
  placeAgoraLetter(letter,direction,.35);
  expect(letter.visible).toBe(true);
  expect(letter.position.x*direction).toBeGreaterThan(.9);
  poseAtTable(sender,direction,true,true,.35,1,false);
  poseAtTable(recipient,-direction,true,false,.35,1,false);
  const arm = direction>0 ? 0 : 1;
  expect(sender.arms[arm].x).toBeLessThan(-1.8);
  expect(recipient.arms[1-arm].x).toBeCloseTo(-.16);
  placeAgoraLetter(letter,direction,1);
  expect(letter.position.y).toBeGreaterThan(1.95);
  placeAgoraLetter(letter,direction,1.8);
  expect(letter.position.x*direction).toBeLessThan(-.9);
  expect(letter.visible).toBe(true);
  poseAtTable(recipient,-direction,true,false,1.8,2,false);
  expect(recipient.arms[1-arm].x).toBeLessThan(-1.8);
  poseAtTable(recipient,-direction,true,false,1.8,2,true);
  expect(recipient.arms[1-arm].x).toBeCloseTo(-.16);
  placeAgoraLetter(letter,direction,2.4);
  expect(letter.visible).toBe(false);
  letter.geometry.dispose(); letter.material.dispose();
});

it('grounds the pedestal and both seats without blocking pointer events or writing depth', () => {
  const table = buildAgoraTable();
  expect(table.grounding.material.depthWrite).toBe(false);
  expect(new Raycaster(new Vector3(0,3,0),new Vector3(0,-1,0)).intersectObject(table.grounding)).toEqual([]);
  const map = table.grounding.material.map!;
  expect(map.width * map.height).toBeLessThan(12000);
  table.dispose();
});
