import { expect, it } from 'vitest';
import { Vector3 } from 'three';
import { createAgentPose } from './agentPose';
import { describeMeeting } from './agoraMeeting';
import { buildAgoraTable, notePosition, poseAtTable } from './agoraTableModel';
import { MeshRoomController, type MeshRoomSnapshot, type VerifiedRoomBinding } from './meshRoom';

const local = { name:'June', avatar:'henry' };
const room: MeshRoomSnapshot = { ...new MeshRoomController().getSnapshot(), phase:'connected', peerPresent:true,
  peerLocation:'agora', location:'agora', roomId:'room', trust:'verified', peerAgent:'reader' };
const proof: VerifiedRoomBinding = {
  local: { agentId:'June', deviceKeyId:'a', scopes:['presence'], groupId:'g', computeConsentExpiresAt:null },
  peer: { agentId:'reader', deviceKeyId:'b', scopes:['presence'], groupId:'g', computeConsentExpiresAt:null },
  roomId:'room', sessionId:'room', groupId:'g', peerAgentId:'reader', peerDeviceKeyId:'b', scopes:['presence'],
  pinAssurance:'founder-created', expiresAt:Date.now()+100_000, membershipEpoch:1, localDtlsFingerprint:'local',
  remoteDtlsFingerprint:'remote', assurance:'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested',
};
const cue = { direction:'received', id:'m' } as const;

it('requires a matching live room before displaying a peer or a note', () => {
  for (const change of [{ peerPresent:false }, { location:'forum' }, { peerLocation:'forum' }, { phase:'disconnected' }] as const) {
    expect(describeMeeting({...room,...change},local,proof,false,cue)).toMatchObject({visitor:null,cue:null,working:false});
  }
  for (const change of [{trust:'failed'}, {trust:'verifying'}, {trust:'guest'}, {roomId:'other'}, {peerAgent:'other'}] as const) {
    expect(describeMeeting({...room,...change},local,proof,false,cue)).toMatchObject({visitor:{type:'guest',name:'Friend'},cue:null,working:false});
  }
  expect(describeMeeting(room,local,proof,false,cue)).toMatchObject({visitor:{type:'verified',name:'reader'},cue,working:false});
});

it('represents actual bilateral work separately from offers or a preview', () => {
  for (const phase of ['offered','waiting-peer','running','complete','cancelled','error'] as const) {
    const state = {...room,splitJob:{...room.splitJob,phase}};
    expect(describeMeeting(state,local,proof,true,null).working).toBe(phase === 'running');
    expect(describeMeeting(state,local,null,true,cue).working).toBe(false);
  }
  const idle = new MeshRoomController().getSnapshot();
  expect(describeMeeting(idle,local,null,true,cue,'strix').visitor).toMatchObject({type:'preview',avatar:'strix'});
  expect(describeMeeting(idle,local,null,false,cue).visitor).toBeNull();
});

it('anchors the exchange above the table and stills both agents with reduced motion', () => {
  const table = buildAgoraTable();
  expect(table.group.children.length).toBeLessThanOrEqual(5);
  table.dispose();
  const p = new Vector3();
  for (const direction of [-1,1]) {
    expect(notePosition(p,direction,0).x * direction).toBeGreaterThan(.8);
    expect(notePosition(p,direction,1).y).toBeGreaterThan(1.84);
    expect(notePosition(p,direction,2).x * direction).toBeLessThan(-.8);
    const pose = createAgentPose();
    poseAtTable(pose,direction,true,true,.45,3,true);
    const still = structuredClone(pose);
    poseAtTable(pose,direction,true,false,1.64,9,true);
    expect(pose).toEqual(still);
    poseAtTable(pose,direction,true,false,1.64,9,false);
    expect(pose).not.toEqual(still);
  }
});
