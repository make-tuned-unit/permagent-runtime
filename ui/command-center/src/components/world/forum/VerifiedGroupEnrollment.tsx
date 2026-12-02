import { useEffect, useMemo, useState } from 'react';
import { Button } from '../../common/Button';
import { Select, TextArea, TextField } from '../../common/Field';
import { Toggle } from '../../common/Toggle';
import { useTheme } from '../../../styles/useTheme';
import {
  approveDeviceEnrollment, createDeviceEnrollmentRequest, createVerifiedGroup,
  createCurrentDeviceComputeConsent, createCurrentOwnerRosterAttestation,
  deleteVerifiedGroup, exportGroupSetup, exportMemberUpdate, importMemberEnrollment,
  loadVerifiedGroups, revokeDeviceEnrollment, serviceForGroup, setDeviceComputeScope,
  setLocalComputeParticipation, storedTrustAssurance,
  type VerifiedGroupRecord,
} from '../../../services/verifiedAgentEnrollment';
import { validateMeshCheckpointPins, verifyMeshPolicyCheckpoint } from '../../../services/meshCheckpoint';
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
  const [computeOnApproval, setComputeOnApproval] = useState(false);
  const [checkpointRpcUrl, setCheckpointRpcUrl] = useState('http://127.0.0.1:8545');
  const [checkpointChainId, setCheckpointChainId] = useState('31337');
  const [checkpointContract, setCheckpointContract] = useState('');
  const [checkpointPublisher, setCheckpointPublisher] = useState('');
  const [checkpointWitness, setCheckpointWitness] = useState('');
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const storageSupported = typeof indexedDB !== 'undefined';
  const selected = useMemo(() => groups.find(group => group.groupId === selectedId) ?? null, [groups, selectedId]);
  const selectablePeers = selected?.members.filter(member => !member.revoked && member.deviceKeyId !== selected.localDeviceKeyId) ?? [];
  const localMember = selected?.members.find(member => member.deviceKeyId === selected.localDeviceKeyId && !member.revoked) ?? null;
  const localComputeEligible = !!localMember?.scopes.includes('compute');
  const localComputeConsent = selected?.localComputeParticipation;
  const localComputeOptedIn = !!selected && !!localComputeConsent
    && localComputeConsent.membershipEpoch === selected.membershipEpoch
    && localComputeConsent.expiresAt > Date.now();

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
    <p>Group-admin-approved device presence. Owner and issuer fingerprints must be compared out of band. The founding administrator controls both signing keys in this milestone; they are not independent identity providers. Each verified reconnect requires a fresh owner signature over this room challenge and the owner’s current local roster. A non-owner profile cannot verify a new session with another non-owner; reconnect with the owner device or import the latest signed member update. If the owner is unavailable, you can continue as an unverified guest for presence only; verified text stays disabled. There is no central revocation lookup. Hardware is not attested. Presence verification itself grants no compute access; compute eligibility and local participation require separate consent.</p>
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
        <Toggle on={computeOnApproval} onChange={setComputeOnApproval} label="Also grant compute eligibility to this device" />
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !requestInput} onClick={() => void run(async () => {
          const result = await approveDeviceEnrollment(selected, requestInput, Date.now(), computeOnApproval);
          room.refreshVerifiedState();
          await refresh(result.record.groupId);
          setMemberPackage(result.packageText); setRequestInput('');
          setStatus(`${computeOnApproval ? 'Approved a compute-eligible member' : 'Approved a presence-only member'} and advanced the signed group epoch. Compute eligibility does not start work or send data; the member must import the package and opt in locally. Existing members must import an updated package before reconnecting.`);
          setComputeOnApproval(false);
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
          <span>{member.agentId} · {member.deviceKeyId} · compute eligibility: {member.scopes.includes('compute') ? 'granted' : 'not granted'}</span>
          <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
            const enabled = !member.scopes.includes('compute');
            const updated = await setDeviceComputeScope(selected, member.deviceKeyId, enabled);
            room.refreshVerifiedState();
            setMemberPackage(await exportMemberUpdate(updated, member.deviceKeyId));
            await refresh(updated.groupId);
            setStatus(`${enabled ? 'Granted' : 'Withdrew'} compute eligibility for ${member.agentId}. Share the signed update; they must import it and separately opt in locally. Eligibility alone starts no job, sends no user data, and does not mean the device is contributing.`);
          })}>{member.scopes.includes('compute') ? 'Withdraw compute eligibility' : 'Grant compute eligibility'}</Button>
          <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
            const updated = await revokeDeviceEnrollment(selected, member.deviceKeyId);
            room.refreshVerifiedState();
            await refresh(updated.groupId); setMemberPackage('');
            setStatus(`Removed ${member.agentId} and advanced the group epoch. Share fresh member update packages with remaining devices.`);
          })}>Remove device and rotate epoch</Button>
        </div>)}</div>
      </>}
      {memberPackage && <TextArea label="Signed member package (share privately)" value={memberPackage} onChange={event => setMemberPackage(event.target.value)} rows={4} spellCheck={false} />}

      {selected.ownerPrivateKey && <section aria-label="Private group policy checkpoint verification">
        <strong>Read-only private policy checkpoint</strong>
        <p>Check this local roster and epoch against a publisher root already placed in a local EVM checkpoint contract. Enter the RPC, chain ID, contract, and publisher pins you trust through a separate channel. The witness does not contain or override pins. This makes read-only RPC calls only; it cannot write a checkpoint and does not enable offline admission or revoke stale room sessions. The roster, salt, and private witness stay in this browser.</p>
        <div className="forum-mesh-actions">
          <TextField aria-label="Local checkpoint RPC URL" value={checkpointRpcUrl} onChange={event => setCheckpointRpcUrl(event.target.value)} placeholder="http://127.0.0.1:8545" />
          <TextField aria-label="Pinned checkpoint chain ID" value={checkpointChainId} onChange={event => setCheckpointChainId(event.target.value)} placeholder="31337" />
          <TextField aria-label="Pinned checkpoint contract address" value={checkpointContract} onChange={event => setCheckpointContract(event.target.value)} placeholder="0x… contract" />
          <TextField aria-label="Pinned checkpoint publisher address" value={checkpointPublisher} onChange={event => setCheckpointPublisher(event.target.value)} placeholder="0x… publisher" />
        </div>
        <TextArea label="Private roster inclusion witness (JSON)" value={checkpointWitness} onChange={event => setCheckpointWitness(event.target.value)} rows={5} spellCheck={false} />
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !checkpointContract || !checkpointPublisher || !checkpointWitness} onClick={() => void run(async () => {
          const pins = validateMeshCheckpointPins({
            chainId: checkpointChainId, rpcUrl: checkpointRpcUrl,
            contractAddress: checkpointContract, publisherAddress: checkpointPublisher,
          });
          const result = await verifyMeshPolicyCheckpoint({ record: selected, pins, witnessSource: checkpointWitness });
          setStatus(`Private group policy matched publisher revision ${result.revision} at finalized block ${result.finalizedBlockNumber} (${result.finalizedBlockHash}). This confirms this witness and roster against these manual local pins only; it does not enable offline admission or compute.`);
        })}>Check local checkpoint</Button>
      </section>}

      <section aria-label="Local compute participation">
        <strong>Local compute eligibility: {localComputeEligible ? 'granted by the group owner' : 'not granted'}</strong>
        <p>Local participation consent: {localComputeOptedIn && localComputeConsent
          ? `opted in until ${new Date(localComputeConsent.expiresAt).toLocaleString()}` : 'off'}.</p>
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || (!localComputeEligible && !localComputeOptedIn)} onClick={() => void run(async () => {
          const withdrawing = localComputeOptedIn;
          const updated = await setLocalComputeParticipation(selected.groupId, !withdrawing);
          if (withdrawing) room.leave();
          await refresh(updated.groupId);
          room.refreshVerifiedState();
          setStatus(withdrawing
            ? 'Local compute consent withdrawn and the current room disconnected so its session-bound consent proof cannot remain active. No compute work is running or dispatched by this feature.'
            : 'Local compute consent saved for up to 24 hours. This profile is eligible and opted in, but is not contributing: no worker or task dispatcher is connected.');
        })}>{localComputeOptedIn ? 'Withdraw local compute consent' : 'Opt in to local compute participation'}</Button>
        <p>Owner eligibility and local opt-in are separate. Withdrawing consent disconnects the current verified room so its session-bound opt-in proof cannot remain active. No compute job runs or user data leaves this device through this setting; this build has no Mesh compute worker or dispatch path.</p>
      </section>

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
            computeConsentProvider: challenge => createCurrentDeviceComputeConsent(selected.groupId, challenge),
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
