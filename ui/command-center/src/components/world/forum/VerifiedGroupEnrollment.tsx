import { useEffect, useMemo, useState } from 'react';
import { Button } from '../../common/Button';
import { Select, TextArea, TextField } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import {
  approveDeviceEnrollment, createDeviceEnrollmentRequest, createVerifiedGroup,
  createCurrentOwnerRosterAttestation,
  deleteVerifiedGroup, exportGroupSetup, exportMemberUpdate, importMemberEnrollment,
  loadVerifiedGroups, revokeDeviceEnrollment, serviceForGroup, storedTrustAssurance,
  type VerifiedGroupRecord,
} from '../../../services/verifiedAgentEnrollment';
import type { MeshRoomController } from './meshRoom';

/** Explicit local group administration; package exchange is manual and out of band. */
export function VerifiedGroupEnrollment({ room }: { room: MeshRoomController }) {
  const { colors } = useTheme();
  const [groups, setGroups] = useState<VerifiedGroupRecord[]>([]);
  const [selectedId, setSelectedId] = useState('');
  const [agentId, setAgentId] = useState('');
  const [setupText, setSetupText] = useState('');
  const [ownerFingerprint, setOwnerFingerprint] = useState('');
  const [issuerFingerprint, setIssuerFingerprint] = useState('');
  const [requestText, setRequestText] = useState('');
  const [requestInput, setRequestInput] = useState('');
  const [memberPackage, setMemberPackage] = useState('');
  const [memberPackageInput, setMemberPackageInput] = useState('');
  const [peerDeviceKeyId, setPeerDeviceKeyId] = useState('');
  const [updateDeviceId, setUpdateDeviceId] = useState('');
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const storageSupported = typeof indexedDB !== 'undefined';
  const selected = useMemo(() => groups.find(group => group.groupId === selectedId) ?? null, [groups, selectedId]);
  const selectablePeers = selected?.members.filter(member => !member.revoked && member.deviceKeyId !== selected.localDeviceKeyId) ?? [];

  const refresh = async (preferredId?: string) => {
    const next = await loadVerifiedGroups();
    setGroups(next);
    const id = preferredId ?? selectedId;
    setSelectedId(next.some(group => group.groupId === id) ? id : next[0]?.groupId ?? '');
  };
  useEffect(() => {
    if (!storageSupported) return;
    let active = true;
    void loadVerifiedGroups().then(next => {
      if (!active) return;
      setGroups(next); setSelectedId(next[0]?.groupId ?? '');
    }).catch(reason => {
      if (active) setError(reason instanceof Error ? reason.message : String(reason));
    });
    return () => { active = false; };
  }, [storageSupported]);

  const run = async (action: () => Promise<void>) => {
    setBusy(true); setError(''); setStatus('');
    try { await action(); } catch (reason) { setError(reason instanceof Error ? reason.message : String(reason)); }
    finally { setBusy(false); }
  };

  return <details className="forum-verified-enrollment">
    <summary>Optional: verified group admission</summary>
    <p>Group-admin-approved device presence. Owner and issuer fingerprints must be compared out of band. The founding administrator controls both signing keys in this milestone; they are not independent identity providers. Each verified reconnect requires a fresh owner signature over this room challenge and the owner’s current local roster. A non-owner profile cannot verify a new session with another non-owner; reconnect with the owner device or import the latest signed member update. If the owner is unavailable, you can continue as an unverified guest for presence only; verified text stays disabled. There is no central revocation lookup. Hardware is not attested, and this grants no compute access.</p>
    {!storageSupported && <p role="status">This browser cannot persist nonextractable device keys in IndexedDB, so verified admission is unavailable here. The unverified guest path remains available.</p>}

    <div className="forum-mesh-actions">
      <label>Stored group
        <Select aria-label="Stored verified group" value={selectedId} onChange={event => { setSelectedId(event.target.value); setPeerDeviceKeyId(''); }}>
          <option value="">No group selected</option>
          {groups.map(group => <option key={group.groupId} value={group.groupId}>{group.localAgentId} · {group.groupId.slice(0, 8)} · epoch {group.membershipEpoch}</option>)}
        </Select>
      </label>
      <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !storageSupported} onClick={() => void run(async () => {
        const created = await createVerifiedGroup(agentId);
        await refresh(created.groupId);
        setSetupText(await exportGroupSetup(created));
        setStatus(`Created a local group for ${created.localAgentId}. Share its public setup package privately with the person enrolling a device.`);
      })}>Create group</Button>
    </div>

    <TextArea label="Public group setup to join" value={setupText} onChange={event => setSetupText(event.target.value)} rows={3} spellCheck={false} />
    <div className="forum-mesh-actions">
      <TextField aria-label="New member agent name or ID" placeholder="New member agent name or ID" value={agentId} onChange={event => setAgentId(event.target.value)} />
      <TextField aria-label="Confirmed owner fingerprint" placeholder="Confirm owner fingerprint out of band" value={ownerFingerprint} onChange={event => setOwnerFingerprint(event.target.value)} />
      <TextField aria-label="Confirmed issuer fingerprint" placeholder="Confirm issuer fingerprint out of band" value={issuerFingerprint} onChange={event => setIssuerFingerprint(event.target.value)} />
      <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !storageSupported || !setupText || !agentId || !ownerFingerprint || !issuerFingerprint} onClick={() => void run(async () => {
        setRequestText(await createDeviceEnrollmentRequest(setupText, agentId, ownerFingerprint, issuerFingerprint));
        setStatus('Created a pending nonextractable device key. Send the request privately to the group administrator; the private key stays in this browser profile.');
      })}>Create device request</Button>
    </div>
    {requestText && <TextArea label="Device enrollment request (share privately)" value={requestText} onChange={event => setRequestText(event.target.value)} rows={3} spellCheck={false} />}
    <TextArea label="Approved package to import" value={memberPackageInput} onChange={event => setMemberPackageInput(event.target.value)} rows={3} spellCheck={false} />
    <div className="forum-mesh-actions">
      <TextField aria-label="Package owner fingerprint" placeholder="Confirm package owner fingerprint out of band" value={ownerFingerprint} onChange={event => setOwnerFingerprint(event.target.value)} />
      <TextField aria-label="Package issuer fingerprint" placeholder="Confirm package issuer fingerprint out of band" value={issuerFingerprint} onChange={event => setIssuerFingerprint(event.target.value)} />
      <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !storageSupported || !memberPackageInput || !ownerFingerprint || !issuerFingerprint} onClick={() => void run(async () => {
        const imported = await importMemberEnrollment(memberPackageInput, ownerFingerprint, issuerFingerprint);
        room.refreshVerifiedState();
        await refresh(imported.groupId); setMemberPackageInput('');
        setStatus('Imported a signed membership package after confirming the pinned owner and issuer fingerprints.');
      })}>Import member package or group update</Button>
    </div>

    {selected && <>
      <p>{storedTrustAssurance(selected)}</p>
      <p>Owner fingerprint: <code>{selected.ownerKeyId}</code><br />Issuer fingerprint: <code>{selected.issuerKeyId}</code></p>
      <div className="forum-mesh-actions">
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
          setSetupText(await exportGroupSetup(selected));
          setStatus('Exported public group setup. The recipient must confirm both fingerprints through a separate trusted channel.');
        })}>Export group setup</Button>
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
          room.leave();
          room.configureVerifiedIdentity(null);
          setPeerDeviceKeyId(''); setStatus('Disconnected. The next room will use the existing unverified guest path.');
        })}>Use guest mode</Button>
      </div>

      {selected.ownerPrivateKey && <>
        <TextArea label="Approve a device request" value={requestInput} onChange={event => setRequestInput(event.target.value)} rows={3} spellCheck={false} />
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !requestInput} onClick={() => void run(async () => {
          const result = await approveDeviceEnrollment(selected, requestInput);
          room.refreshVerifiedState();
          await refresh(result.record.groupId);
          setMemberPackage(result.packageText); setRequestInput('');
          setStatus('Approved a presence-only member and advanced the signed group epoch. Existing members must import an updated package before reconnecting.');
        })}>Approve and export member package</Button>
        <label>Existing member to send the current epoch
          <Select aria-label="Member to update" value={updateDeviceId} onChange={event => setUpdateDeviceId(event.target.value)}>
            <option value="">Select a current member</option>
            {selected.members.filter(member => !member.revoked).map(member => <option key={member.deviceKeyId} value={member.deviceKeyId}>{member.agentId}</option>)}
          </Select>
          <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !updateDeviceId} onClick={() => void run(async () => {
            setMemberPackage(await exportMemberUpdate(selected, updateDeviceId));
            setStatus('Created a device-bound update package with the current signed group epoch. Share it privately with that member.');
          })}>Export member update</Button>
        </label>
        <div>{selected.members.filter(member => member.deviceKeyId !== selected.localDeviceKeyId && !member.revoked).map(member => <div key={member.deviceKeyId}>
          <span>{member.agentId} · {member.deviceKeyId}</span>
          <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
            const updated = await revokeDeviceEnrollment(selected, member.deviceKeyId);
            room.refreshVerifiedState();
            await refresh(updated.groupId); setMemberPackage('');
            setStatus(`Removed ${member.agentId} and advanced the group epoch. Share fresh member update packages with remaining devices.`);
          })}>Remove device and rotate epoch</Button>
        </div>)}</div>
      </>}
      {memberPackage && <TextArea label="Signed member package (share privately)" value={memberPackage} onChange={event => setMemberPackage(event.target.value)} rows={4} spellCheck={false} />}

      {selected.members.filter(member => !member.revoked).length > 1 && <label>Peer device to verify
        <Select aria-label="Peer device to verify" value={peerDeviceKeyId} onChange={event => setPeerDeviceKeyId(event.target.value)}>
          <option value="">Select an enrolled device</option>
          {selectablePeers.map(member => <option key={member.deviceKeyId} value={member.deviceKeyId}>{member.agentId} · {member.deviceKeyId.slice(0, 16)}</option>)}
        </Select>
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !peerDeviceKeyId} onClick={() => void run(async () => {
          const service = await serviceForGroup(selected);
          room.configureVerifiedIdentity({ service, groupId: selected.groupId, invitation: selected.invitation,
            grant: selected.grant, devicePrivateKey: selected.localDevicePrivateKey, peerDeviceKeyId,
            pinAssurance: selected.pinAssurance,
            ...(selected.ownerPrivateKey ? {
              ownerRosterProvider: challenge => createCurrentOwnerRosterAttestation(selected.groupId, challenge),
            } : {}),
          });
          setStatus(selected.ownerPrivateKey
            ? 'Verified mode selected. This owner device can attest its current local roster for each new room.'
            : 'Verified mode selected. The owner-held device must join each new room to attest the current roster; otherwise this session remains unverified.');
        })}>Use verified peer for next room</Button>
      </label>}
      <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
        room.leave();
        room.configureVerifiedIdentity(null);
        await deleteVerifiedGroup(selected.groupId); await refresh();
        setPeerDeviceKeyId(''); setStatus('Deleted this group from this browser profile.');
      })}>Delete this local group</Button>
    </>}
    {status && <p role="status">{status}</p>}
    {error && <p role="alert">{error}</p>}
  </details>;
}
