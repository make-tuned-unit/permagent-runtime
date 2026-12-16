import { expect, it } from 'vitest';
import { PointLight, Vector3 } from 'three';
import { createAgentPose } from './agentPose';
import { baseStep, createGaitSample, gaitFor, measureGaitGeometry } from './agentStride';
import type { AgoraMeeting } from './agoraMeeting';
import { advanceTableMotion, animateDelegate, createTableMotion, delegateFace, illuminateTable, placeDelegate } from './agoraMotion';
import { lamp, notePosition, seat, water } from './agoraTableModel';

const visitor = { type: 'verified', avatar: 'reader', name: 'Reader' } as const;
const pair: AgoraMeeting = { host: { name: 'Henry', avatar: 'henry' }, visitor, working: false, caption: '', cue: null };
const geometry = measureGaitGeometry([undefined, undefined,
  { position: { x: -.125, y: .68 } }, { position: { x: .125, y: .68 } },
], [1, 1, 1], gaitFor('reader'))!;
const step = baseStep(geometry.style);

it('welcomes a visitor briefly, follows the note, then returns to the dial', () => {
  const m = createTableMotion();
  advanceTableMotion(m, pair, .2, false);
  expect(delegateFace(1, true, m)).toBe('greeting');
  expect(delegateFace(-1, true, m)).toBe('intent');
  advanceTableMotion(m, pair, 2, false);
  expect(delegateFace(1, true, m)).toBe('attentive');
  const exchange = { ...pair, working: true, cue: { id: 'letter', direction: 'sent' } } as const;
  advanceTableMotion(m, exchange, .4, false);
  expect(delegateFace(-1, true, m)).toBe('curious');
  advanceTableMotion(m, exchange, 1.7, false);
  expect(delegateFace(-1, true, m)).toBe('greeting');
  advanceTableMotion(m, exchange, .5, false);
  expect(delegateFace(-1, true, m)).toBe('focused');
  advanceTableMotion(m, pair, .1, true);
  expect(delegateFace(-1, true, m)).toBe('attentive');
  expect(delegateFace(1, false, m)).toBe('neutral');
});

it.each(['preview','verified'] as const)('plants the %s partner’s feet on the brass station with two garden strides', type => {
  const m = createTableMotion(), p = new Vector3(), pose = createAgentPose(), gait = createGaitSample();
  let previous = Infinity;
  const swings = new Set<number>();
  const contacts: number[][] = [[],[]];
  for (let frame = 0; frame <= 48; frame++) {
    advanceTableMotion(m, { ...pair, visitor: { ...visitor, type } }, frame ? 1/60 : 0, false);
    placeDelegate(p, -1, m, step);
    animateDelegate(pose,'reader',-1,m,geometry,gait);
    const remaining = Math.hypot(p.x+seat, p.z-.08);
    if (frame === 0) expect(remaining).toBeCloseTo(step*2);
    expect(remaining).toBeLessThanOrEqual(previous);
    previous = remaining;
    expect(p.x).toBeLessThanOrEqual(-seat);
    for (let i=0; i<2; i++) {
      if (pose.legs[i].lift < .99) swings.add(i);
      if (remaining > 0 && remaining < step*2 && gait.contact[i] === 1) {
        contacts[i].push(remaining + geometry.reach * Math.sin(pose.legs[i].x));
      }
    }
  }
  expect(swings.size).toBe(2);
  // The middle stance foot stays over one contact point for half the walk.
  expect(contacts[1].length).toBeGreaterThan(12);
  for (const z of contacts[1]) expect(z).toBeCloseTo(step, 6);
  expect(p.toArray()).toEqual([-seat,.06,.08]);
  expect(pose.legs).toEqual(createAgentPose().legs);
});

it('turns the host first, then answers with a character-specific nod without replaying the arrival for a message', () => {
  const m = createTableMotion(), pose = createAgentPose(), gait = createGaitSample();
  advanceTableMotion(m,pair,.34,false);
  animateDelegate(pose,'henry',1,m,geometry,gait);
  expect(pose.root.yaw).toBeGreaterThan(Math.PI+.5);
  expect(pose.arms[0].x).toBeLessThan(-.95);
  advanceTableMotion(m,pair,.47,false);
  animateDelegate(pose,'reader',-1,m,geometry,gait);
  const readerPitch = pose.head.pitch;
  animateDelegate(pose,'strix',-1,m,geometry,gait);
  expect(readerPitch - pose.head.pitch).toBeGreaterThan(.09);
  advanceTableMotion(m,{ ...pair, cue: { direction: 'sent', id: 'note' } },.04,false);
  expect(m.arrival).toBeCloseTo(.85);
  expect(m.elapsed).toBeCloseTo(.04);
});

it('defers a simultaneous inbound handoff until the sender has arrived, then lights the real note in both directions', () => {
  const m = createTableMotion(), light = new PointLight();
  const message = { ...pair, cue: { direction: 'received', id: 'a' } } as const;
  advanceTableMotion(m,message,.35,false);
  expect(m.elapsed).toBeLessThan(0);
  advanceTableMotion(m,message,.76,false);
  expect(m.elapsed).toBeCloseTo(.35);
  illuminateTable(light,m);
  expect(light.position.distanceTo(notePosition(new Vector3(),-1,.35))).toBeLessThan(1e-6);
  expect(light.color.getHex()).toBe(water);
  advanceTableMotion(m,message,1.88,false);
  expect(m.elapsed).toBeGreaterThan(2.17);
  illuminateTable(light,m);
  expect(light.intensity).toBe(2.7);
  advanceTableMotion(m,{ ...pair, cue: { ...message.cue, direction: 'sent' } },.35,false);
  illuminateTable(light,m);
  expect(light.position.x).toBeGreaterThan(.9);
  expect(light.color.getHex()).toBe(lamp);
});

it('uses the shared dial only for verified work and yields the arms to a live exchange', () => {
  const m = createTableMotion(), pose = createAgentPose(), gait = createGaitSample();
  const working = { ...pair, working: true };
  advanceTableMotion(m, working, 2, false);
  for (const side of [-1,1]) {
    animateDelegate(pose,'reader',side,m,geometry,gait);
    expect(pose.head.pitch).toBeGreaterThan(.14);
    expect(pose.arms[side === 1 ? 0 : 1].x).toBeLessThan(-1);
  }
  advanceTableMotion(m, { ...working, cue: { direction:'sent', id:'a' } }, .35, false);
  animateDelegate(pose,'henry',1,m,geometry,gait);
  expect(pose.arms[0].x).toBeCloseTo(-1.9);
  for (const type of ['guest','preview'] as const) {
    advanceTableMotion(m,{ ...working, visitor:{ ...visitor, type } }, .01, false);
    expect(m.work).toBe(0);
    expect(m.direction).toBe(0);
  }
});

it('settles immediately for reduced motion and never resumes an old walk or toss', () => {
  const m = createTableMotion(), pose = createAgentPose(), gait = createGaitSample();
  const p = new Vector3(), light = new PointLight();
  const meeting = { ...pair, cue: { direction:'received', id:'a' } } as const;
  advanceTableMotion(m,meeting,.29,false);
  for (const dt of [.02, 1]) {
    advanceTableMotion(m,meeting,dt,true);
    animateDelegate(pose,'reader',-1,m,geometry,gait);
    placeDelegate(p,-1,m,step);
    illuminateTable(light,m);
    expect(p.toArray()).toEqual([-seat,.06,.08]);
    expect(light.position.toArray()).toEqual([0,1.43,-.75]);
    expect(pose.legs).toEqual(createAgentPose().legs);
    expect(pose.arms[1].x).toBe(-.16);
  }
  advanceTableMotion(m,meeting,.02,false);
  expect(m.elapsed).toBeGreaterThan(2.5);
  expect(m.arrival).toBeGreaterThan(1);
});
