import { useEffect, useState } from 'react';
import type { PassportClaims, PassportTarget } from '../../../services/agentPassport';
import { PASSPORT_LIMIT } from '../../../services/agentPassport';
import {
  checkPassport, deploymentPin, forgetPassport, passportPin, requestPassport, savedPassport, savePassport,
} from '../../../services/passportWallet';
import { useTheme } from '../../../styles/useTheme';
import { Button } from '../../common/Button';
import { TextArea } from '../../common/Field';
import { Toggle } from '../../common/Toggle';
import type { MeshRoomController, VerifiedRoomBinding } from './meshRoom';
import { usePassport, passportError as explain } from '../usePassport';
import './AgentPassport.css';

function PassportCard({ claims }: { claims: PassportClaims }) {
  return <article className="passport-book">
    <div><span>Permagent · Agent passport</span><strong><bdi>{claims.agentId}</bdi></strong>
      <span>Owner checked in person</span>
    </div>
    <dl>
      <dt>Witnessed</dt><dd>{new Date(claims.checkedAt).toLocaleDateString()}</dd>
      <dt>Status as of</dt><dd>{new Date(claims.issuedAt).toLocaleString()}</dd>
      <dt>Valid until</dt><dd>{new Date(claims.expiresAt).toLocaleString()}</dd>
    </dl>
    <details><summary>Check the record</summary>
      <dl>{[['Passport ID',claims.id],[deploymentPin ? 'Organization issuer' : 'Personally trusted issuer',claims.issuerKeyId],
        ['Agent key',claims.deviceKeyId],['Group',claims.groupId],['Signed request',claims.requestDigest]].map(([label,value]) =>
        <div key={label}><dt>{label}</dt><dd><code>{value}</code></dd></div>)}</dl>
      <p>Give the passport ID to the issuer to report a problem. This check grants no additional permissions.</p>
    </details>
  </article>;
}

export function AgentPassport({ target }: { target: PassportTarget }) {
  const { colors } = useTheme();
  const { pin, source, claims, error } = usePassport(target);
  const [challenge, setChallenge] = useState('');
  const [consent, setConsent] = useState(false);
  const [signed, setSigned] = useState<Awaited<ReturnType<typeof requestPassport>>>();
  const [input, setInput] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  useEffect(() => { setConsent(false); setSigned(undefined); setChallenge(''); setInput(''); setMessage(''); }, [pin]);
  const run = async (action: () => Promise<void>) => {
    setBusy(true); setMessage('');
    try { await action(); } catch (reason) { setMessage(explain(reason)); }
    finally { setBusy(false); }
  };
  return <details className="forum-enrollment-task">
    <summary>Agent passport · {claims ? 'Owner checked' : 'In-person check'}</summary>
    {claims && <PassportCard claims={claims}/>}
    {error && <p role="alert">{error}</p>}
    {!pin ? <p>Choose a trusted passport issuer in Settings → Persona → Agent passports. A group membership alone proves device control.</p> : <>
      <details open={claims ? undefined : true}>
        <summary>Meet the issuer</summary>
        <p>Ask your verifier for a five-minute challenge. Show them your evidence in person. Never paste an ID document here.</p>
        <TextArea rows={2} spellCheck={false} label="Issuer challenge" maxLength={PASSPORT_LIMIT} value={challenge} disabled={busy}
          onChange={event => { setChallenge(event.target.value); setConsent(false); setSigned(undefined); }} />
        <p>Agent key <code>{target.deviceKeyId}</code></p>
        <p><Toggle on={consent} disabled={busy} onChange={setConsent} label={`I accept responsibility for ${target.agentId} on this device`} />{' '}
          I accept responsibility for <bdi>{target.agentId}</bdi> on this device.</p>
        <Button colors={colors} size="small" disabled={!challenge.trim() || busy || !consent} flashSuccess={false}
          onClick={() => void run(async () => {
            setSigned(await requestPassport(target, challenge)); setConsent(false);
          })}>Sign passport request</Button>
        {signed && <>
          <TextArea rows={2} readOnly spellCheck={false} label="Signed request for the issuer" value={signed.request}
            onFocus={event => event.currentTarget.select()} />
          <p>Compare this entire code on both screens before minting.</p><code>{signed.requestDigest}</code>
        </>}
      </details>
      <TextArea rows={2} spellCheck={false} maxLength={PASSPORT_LIMIT} label="Signed passport or status update" value={input}
        onChange={event => setInput(event.target.value)} disabled={busy}/>
      <Button colors={colors} size="small" disabled={busy || !input.trim()} flashSuccess={false} onClick={() => void run(async () => {
        await savePassport(input, target, signed?.requestDigest);
        setSigned(undefined); setChallenge(''); setInput(''); setMessage('Saved in this profile. Present it only to peers you trust.');
      })}>Check and save</Button>
    </>}
    {source && <Button size="small" colors={colors} variant="bare" flashSuccess={false} disabled={busy}
      onClick={() => void run(async () => { forgetPassport(target.groupId); setMessage('Removed locally. Contact the issuer to revoke it.'); })}>Remove local copy</Button>}
    {message && <p role="status">{message}</p>}
  </details>;
}

export function RoomPassports({ room, proof }: { room: MeshRoomController; proof: VerifiedRoomBinding }) {
  const { colors } = useTheme();
  const [received, receive] = useState<string | null>(null);
  const [notice, setNotice] = useState('');
  const [status, setStatus] = useState('');
  const [message, setMessage] = useState('');
  const local = usePassport(proof.local);
  const peer = usePassport(proof.peer, received);
  useEffect(() => room.subscribePassports(receive), [room]);
  const update = async () => {
    try {
      const claims = await checkPassport(notice, proof.peer);
      if (!room.passportSession(proof, claims.issuerKeyId) || claims.id !== peer.claims?.id)
        throw Error('Check the connected peer and passport ID.');
      receive(notice);
      setStatus('Checked the issuer’s signed status.');
      setNotice('');
    } catch (reason) { setStatus(explain(reason)); }
  };
  const present = async () => {
    try {
      if (!local.source || local.source !== savedPassport(proof.groupId)) throw Error('Check your saved passport again.');
      const claims = await checkPassport(local.source, proof.local);
      if (local.source !== savedPassport(proof.groupId) || claims.issuerKeyId !== passportPin()) throw Error('Passport changed.');
      room.presentPassport(proof, claims.issuerKeyId, local.source);
      setMessage('Sent to this device. Receipt is unconfirmed.');
    } catch (error) { setMessage(explain(error)); }
  };
  const [independent, setIndependent] = useState(false);
  useEffect(() => {
    setIndependent(!!peer.claims && room.passportSession(proof, peer.claims.issuerKeyId));
  }, [room, proof, peer.claims]);
  const shown = peer.claims && independent ? peer.claims : null;
  return <details className="agora-proof">
    <summary>Peer passport · {shown ? 'Owner checked in person' : received ? 'Presented' : 'Not presented'}</summary>
    {shown ? <PassportCard claims={shown}/> : <p>{peer.error || (peer.claims ? 'Issuer is not independent of the room.' :
      'An enrolled device alone cannot establish who is responsible for the agent.')}</p>}
    {received && <details>
      <summary>Check a signed status update</summary>
      <p>Ask the issuer for a fresh status or revocation using the passport ID. Earlier copies may work for up to 24 hours.</p>
      <TextArea label="Peer status from issuer" rows={2} spellCheck={false} value={notice} maxLength={PASSPORT_LIMIT}
        onChange={event => setNotice(event.target.value)}/>
      <Button colors={colors} size="small" disabled={!notice.trim()} flashSuccess={false} onClick={() => void update()}>Check status</Button>
      {status && <p role="status">{status}</p>}
    </details>}
    {local.claims ? <>
      <p>Share your agent key, passport ID, group, acceptance digest and check dates with <bdi>{proof.peer.agentId}</bdi>. They can keep a copy.</p>
      <code>{proof.peer.deviceKeyId}</code>
      <Button colors={colors} size="small" flashSuccess={false} onClick={() => void present()}>Present my passport</Button>
    </> : <p>Manage your own passport under Verified groups.</p>}
    {message && <p role="status">{message}</p>}
  </details>;
}
