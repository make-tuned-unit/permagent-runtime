import { AgentPassport } from './AgentPassport';
import { forgetPassport } from '../../../services/passportWallet';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Button } from '../../common/Button';
import { Select, TextArea, TextField } from '../../common/Field';
import { Toggle } from '../../common/Toggle';
import { useTheme } from '../../../styles/useTheme';
import {
  approveDeviceEnrollment, createDeviceEnrollmentRequest, createVerifiedGroup,
  createCurrentDeviceComputeConsent, createCurrentOwnerRosterAttestation,
  deleteVerifiedGroup, exportGroupSetup, exportMemberUpdate, importMemberEnrollment,
  loadVerifiedGroups, readCurrentComputeAuthorization, revokeDeviceEnrollment, serviceForGroup, setDeviceComputeScope,
  setLocalComputeParticipation, storedTrustAssurance,
  type VerifiedGroupRecord,
} from '../../../services/verifiedAgentEnrollment';
import { validateMeshCheckpointPins, verifyMeshPolicyCheckpoint } from '../../../services/meshCheckpoint';
import type { MeshRoomController } from './meshRoom';
import { MeshRunnerConnection } from './MeshRunnerConnection';

/** Explicit local group administration; package exchange is manual and out of band. */
export function VerifiedGroupEnrollment({ room, request = 0 }: { room: MeshRoomController; request?: number }) {
  const enrollment = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    if (!request || !enrollment.current) return;
    enrollment.current.open = true;
    enrollment.current.querySelector('summary')?.focus();
  }, [request]);
  const { colors } = useTheme();
  const [groups, setGroups] = useState<VerifiedGroupRecord[]>([]);
  const [selectedId, setSelectedId] = useState('');
  const [ownerAgentName, setOwnerAgentName] = useState('');
  const [agentId, setAgentId] = useState('');
  const [setupExport, setSetupExport] = useState('');
  const [setupText, setSetupText] = useState('');
  const [ownerFingerprint, setOwnerFingerprint] = useState('');
  const [issuerFingerprint, setIssuerFingerprint] = useState('');
  const [packageOwnerPin, setPackageOwnerPin] = useState('');
  const [packageIssuerPin, setPackageIssuerPin] = useState('');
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

  const clearExchange = () => {
    setSetupExport(''); setRequestText(''); setRequestInput(''); setMemberPackage('');
    setMemberPackageInput(''); setPeerDeviceKeyId(''); setUpdateDeviceId('');
    setComputeOnApproval(false); setCheckpointWitness(''); setStatus(''); setError('');
    setSetupText(''); setOwnerFingerprint(''); setIssuerFingerprint('');
    setPackageOwnerPin(''); setPackageIssuerPin('');
  };
  const changeGroup = (id: string) => {
    if (id === selectedId) return;
    room.leave();
    room.configureVerifiedIdentity(null);
    clearExchange();
    setSelectedId(id);
  };

  return <details ref={enrollment} className="forum-verified-enrollment">
    <summary>Verified groups</summary>
    <p>Permagent ID uses a key on this device. A group owner approves each device and joins each new room to confirm the roster.</p>
    <ol className="agora-steps">
      <li>Create a group or import the owner’s setup.</li>
      <li>Compare the owner and issuer fingerprints over a separate trusted channel. Exchange the enrollment request and approval privately.</li>
      <li>Select the enrolled peer on both devices before exchanging room codes.</li>
    </ol>
    {!storageSupported && <p role="status">Device keys need browser storage. Open this page in a browser with IndexedDB enabled to join a verified group.</p>}
    {status && <p role="status" className="forum-enrollment-feedback">{status}</p>}
    {error && <p role="alert" className="forum-enrollment-feedback">{error}</p>}
    {groups.length > 0 && <label>Current group
      <Select aria-label="Stored verified group" disabled={busy} value={selectedId} onChange={event => changeGroup(event.target.value)}>
        {groups.map(group => <option key={group.groupId} value={group.groupId}>{group.localAgentId} · {group.groupId.slice(0, 8)}</option>)}
      </Select>
    </label>}
    <details className="forum-enrollment-task" open={selected ? undefined : true}>
      <summary>Create a group</summary>
      <TextField label="Your agent name" value={ownerAgentName} maxLength={128} onChange={event => setOwnerAgentName(event.target.value)} />
      <Button size="small" colors={colors} variant="primary" flashSuccess={false} disabled={busy || !storageSupported || !ownerAgentName.trim()} onClick={() => void run(async () => {
        const created = await createVerifiedGroup(ownerAgentName);
        changeGroup(created.groupId);
        await refresh(created.groupId);
        setSetupExport(await exportGroupSetup(created));
        setStatus(`Created a local group for ${created.localAgentId}. Share the group setup privately to invite a device.`);
      })}>Create group</Button>
    </details>
    {setupExport && <TextArea label="Group setup to share privately" value={setupExport} readOnly rows={3} spellCheck={false} onFocus={event => event.currentTarget.select()} />}
    <details className="forum-enrollment-task">
      <summary>Join a group</summary>
      <p>Ask the owner for the group setup. Confirm both fingerprints with them through a separate trusted channel before requesting access.</p>
      <TextArea label="Public group setup to join" value={setupText} onChange={event => setSetupText(event.target.value)} rows={3} spellCheck={false} />
      <TextField label="New member agent name or ID" value={agentId} maxLength={128} onChange={event => setAgentId(event.target.value)} />
      <TextField label="Confirmed owner fingerprint" value={ownerFingerprint} onChange={event => setOwnerFingerprint(event.target.value)} />
      <TextField label="Confirmed issuer fingerprint" value={issuerFingerprint} onChange={event => setIssuerFingerprint(event.target.value)} />
      <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !storageSupported || !setupText || !agentId || !ownerFingerprint || !issuerFingerprint} onClick={() => void run(async () => {
        setRequestText(await createDeviceEnrollmentRequest(setupText, agentId, ownerFingerprint, issuerFingerprint));
        setStatus('Send the device request privately to the group owner. The signing key stays in this browser.');
      })}>Create device request</Button>
      {requestText && <TextArea label="Device enrollment request (share privately)" value={requestText} readOnly onFocus={event => event.currentTarget.select()} rows={3} spellCheck={false} />}
    </details>
    <details className="forum-enrollment-task">
      <summary>Import a membership update</summary>
      <TextArea label="Approved package to import" value={memberPackageInput} onChange={event => setMemberPackageInput(event.target.value)} rows={3} spellCheck={false} />
      <div className="forum-mesh-actions">
        <TextField label="Package owner fingerprint" value={packageOwnerPin} onChange={event => setPackageOwnerPin(event.target.value)} />
        <TextField label="Package issuer fingerprint" value={packageIssuerPin} onChange={event => setPackageIssuerPin(event.target.value)} />
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !storageSupported || !memberPackageInput || !packageOwnerPin || !packageIssuerPin} onClick={() => void run(async () => {
          const imported = await importMemberEnrollment(memberPackageInput, packageOwnerPin, packageIssuerPin);
          if (imported.groupId !== selectedId) changeGroup(imported.groupId);
          setPackageOwnerPin(imported.ownerKeyId);
          setPackageIssuerPin(imported.issuerKeyId);
          room.refreshVerifiedState();
          await refresh(imported.groupId); setMemberPackageInput('');
          setStatus('Imported a signed membership package after confirming the pinned owner and issuer fingerprints.');
        })}>Import member package or group update</Button>
      </div>
    </details>
    {selected && <>
      <AgentPassport key={selected.groupId + selected.localDeviceKeyId + selected.membershipEpoch}
        target={{ groupId: selected.groupId, agentId: selected.localAgentId, deviceKeyId: selected.localDeviceKeyId }} />
      <details className="forum-enrollment-task"><summary>Group identity</summary>
        <p>{storedTrustAssurance(selected)}</p>
        <dl className="forum-enrollment-keys"><dt>Owner fingerprint</dt><dd>{selected.ownerKeyId}</dd><dt>Issuer fingerprint</dt><dd>{selected.issuerKeyId}</dd></dl>
      </details>
      <div className="forum-mesh-actions">
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
          setSetupExport(await exportGroupSetup(selected));
          setStatus('Exported public group setup. The recipient must confirm both fingerprints through a separate trusted channel.');
        })}>Export group setup</Button>
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
          room.leave();
          room.configureVerifiedIdentity(null);
          setPeerDeviceKeyId(''); setStatus('Disconnected. The next room will use the existing unverified guest path.');
        })}>Use guest mode</Button>
      </div>

      {selected.ownerPrivateKey && <details className="forum-enrollment-task">
        <summary>Manage devices</summary>
        <TextArea label="Approve a device request" value={requestInput} onChange={event => setRequestInput(event.target.value)} rows={3} spellCheck={false} />
        <Toggle on={computeOnApproval} onChange={setComputeOnApproval} label="Also grant compute eligibility to this device" />
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !requestInput} onClick={() => void run(async () => {
          const result = await approveDeviceEnrollment(selected, requestInput, Date.now(), computeOnApproval);
          room.refreshVerifiedState();
          await refresh(result.record.groupId);
          setMemberPackage(result.packageText); setRequestInput('');
          setStatus(`${computeOnApproval ? 'Approved a compute-eligible member' : 'Approved a presence-only member'} and updated the roster. Send the new package to the member and share fresh updates with existing members before they reconnect.`);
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
        <div className="forum-enrollment-devices">{selected.members.filter(member => member.deviceKeyId !== selected.localDeviceKeyId && !member.revoked).map(member => <div key={member.deviceKeyId}>
          <span>{member.agentId} · {member.deviceKeyId.slice(0, 16)} · compute eligibility: {member.scopes.includes('compute') ? 'granted' : 'not granted'}</span>
          <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
            const enabled = !member.scopes.includes('compute');
            const updated = await setDeviceComputeScope(selected, member.deviceKeyId, enabled);
            room.refreshVerifiedState();
            setMemberPackage(await exportMemberUpdate(updated, member.deviceKeyId));
            await refresh(updated.groupId);
            setStatus(`${enabled ? 'Granted' : 'Withdrew'} compute eligibility for ${member.agentId}. Send the signed update to that device. It must import it and opt in before participating.`);
          })}>{member.scopes.includes('compute') ? 'Withdraw compute eligibility' : 'Grant compute eligibility'}</Button>
          <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
            const updated = await revokeDeviceEnrollment(selected, member.deviceKeyId);
            room.refreshVerifiedState();
            await refresh(updated.groupId); setMemberPackage('');
            setStatus(`Removed ${member.agentId} and advanced the group epoch. Share fresh member update packages with remaining devices.`);
          })}>Remove device and rotate epoch</Button>
        </div>)}</div>
      </details>}
      {memberPackage && <TextArea label="Signed member package (share privately)" value={memberPackage} readOnly onFocus={event => event.currentTarget.select()} rows={4} spellCheck={false} />}

      {selected.ownerPrivateKey && <details className="forum-enrollment-task" aria-label="Private group policy checkpoint verification">
        <summary>Blockchain checkpoint</summary>
        <p>Check this roster against a finalized checkpoint. Use the local node, chain ID, contract and publisher you verified separately. Your roster and private proof stay in this browser.</p>
        <div className="forum-mesh-actions">
          <TextField label="Local checkpoint RPC URL" value={checkpointRpcUrl} onChange={event => setCheckpointRpcUrl(event.target.value)} placeholder="http://127.0.0.1:8545" />
          <TextField label="Pinned checkpoint chain ID" value={checkpointChainId} onChange={event => setCheckpointChainId(event.target.value)} placeholder="31337" />
          <TextField label="Pinned checkpoint contract address" value={checkpointContract} onChange={event => setCheckpointContract(event.target.value)} placeholder="0x… contract" />
          <TextField label="Pinned checkpoint publisher address" value={checkpointPublisher} onChange={event => setCheckpointPublisher(event.target.value)} placeholder="0x… publisher" />
        </div>
        <TextArea label="Private roster inclusion witness (JSON)" value={checkpointWitness} onChange={event => setCheckpointWitness(event.target.value)} rows={5} spellCheck={false} />
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || !checkpointContract || !checkpointPublisher || !checkpointWitness} onClick={() => void run(async () => {
          const pins = validateMeshCheckpointPins({
            chainId: checkpointChainId, rpcUrl: checkpointRpcUrl,
            contractAddress: checkpointContract, publisherAddress: checkpointPublisher,
          });
          const result = await verifyMeshPolicyCheckpoint({ record: selected, pins, witnessSource: checkpointWitness });
          setStatus(`Private group policy matched publisher revision ${result.revision} at finalized block ${result.finalizedBlockNumber} (${result.finalizedBlockHash}). The roster and witness stayed on this device.`);
        })}>Check local checkpoint</Button>
      </details>}

      <details className="forum-enrollment-task" aria-label="Local compute participation">
        <summary>Compute participation</summary>
        <strong>Local compute eligibility: {localComputeEligible ? 'granted by the group owner' : 'not granted'}</strong>
        {selected.ownerPrivateKey && <Button size="small" colors={colors} flashSuccess={false} disabled={busy}
          onClick={() => void run(async () => {
            const updated = await setDeviceComputeScope(selected, selected.localDeviceKeyId, !localComputeEligible);
            room.refreshVerifiedState();
            room.leave();
            await refresh(updated.groupId);
            setStatus(updated.members.length > 1
              ? 'Updated this device’s eligibility. Export the current member packages before reconnecting.'
              : 'Updated this device’s eligibility.');
          })}>{localComputeEligible ? 'Withdraw eligibility for this Mac' : 'Grant eligibility to this Mac'}</Button>}
        <p>Local participation consent: {localComputeOptedIn && localComputeConsent
          ? `opted in until ${new Date(localComputeConsent.expiresAt).toLocaleString()}` : 'off'}.</p>
        <Button size="small" colors={colors} flashSuccess={false} disabled={busy || (!localComputeEligible && !localComputeOptedIn)} onClick={() => void run(async () => {
          const withdrawing = localComputeOptedIn;
          const updated = await setLocalComputeParticipation(selected.groupId, !withdrawing);
          if (withdrawing) room.leave();
          await refresh(updated.groupId);
          room.refreshVerifiedState();
          setStatus(withdrawing
            ? 'Local compute consent withdrawn. Reconnect to start a new room.'
            : 'Local compute consent saved for up to 24 hours.');
        })}>{localComputeOptedIn ? 'Withdraw local compute consent' : 'Opt in to local compute participation'}</Button>
        <p>Opting out disconnects this room. Shared inference jobs are still in development.</p>
      </details>
      {localComputeOptedIn && <MeshRunnerConnection key={selected.groupId} room={room} />}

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
            currentComputeAuthorizationProvider: () => readCurrentComputeAuthorization(selected.groupId, peerDeviceKeyId),
            ...(selected.ownerPrivateKey ? {
              ownerRosterProvider: challenge => createCurrentOwnerRosterAttestation(selected.groupId, challenge),
            } : {}),
          });
          setStatus(selected.ownerPrivateKey
            ? 'Verified mode selected. This owner device can attest its current local roster for each new room.'
            : 'Verified mode selected. The owner-held device must join each new room to attest the current roster; otherwise this session remains unverified.');
        })}>Use verified peer for next room</Button>
      </label>}
      <details className="forum-enrollment-task"><summary>Remove this group</summary>
      <p>Deleting the local enrollment removes its device keys from this browser. If this is the owner profile, it also removes the keys used to approve new members.</p>
      <Button size="small" colors={colors} flashSuccess={false} disabled={busy} onClick={() => void run(async () => {
        room.leave();
        room.configureVerifiedIdentity(null);
        await deleteVerifiedGroup(selected.groupId); clearExchange(); await refresh();
        forgetPassport(selected.groupId);
        setPeerDeviceKeyId(''); setStatus('Deleted this group from this browser profile.');
      })}>Delete this local group</Button>
      </details>
    </>}
  </details>;
}
