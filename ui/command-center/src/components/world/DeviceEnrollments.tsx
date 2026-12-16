import { useEffect, useState } from 'react';
import { loadVerifiedGroups, type VerifiedGroupRecord } from '../../services/verifiedAgentEnrollment';
import { useTheme } from '../../styles/useTheme';
import { space, textSize } from '../../styles/tokens';
import { usePassport } from './usePassport';
import { Button } from '../common/Button';

/** Enrollment records contain CryptoKeys and signed artifacts. Project to
 * public display fields at the storage boundary and retain only those. */
function publicEnrollment(record: VerifiedGroupRecord) {
  const { groupId, localAgentId, localDeviceKeyId, membershipEpoch, invitation, grant } = record;
  if (![groupId, localAgentId, localDeviceKeyId].every(value => typeof value === 'string' && value.trim())
    || !Number.isSafeInteger(membershipEpoch)) throw new Error('Unreadable group record');
  const member = record.members.find(m => m.deviceKeyId === localDeviceKeyId);
  const consistent = member?.agentId === localAgentId && [invitation, grant].every(claim =>
    claim?.groupId === groupId && claim.agentId === localAgentId && claim.deviceKeyId === localDeviceKeyId
    && claim.membershipEpoch === membershipEpoch && Number.isSafeInteger(claim.expiresAt) && claim.expiresAt > 0 && claim.expiresAt <= 8.64e15);
  return {
    groupId, agent: localAgentId, device: localDeviceKeyId, revision: membershipEpoch,
    origin: record.pinAssurance === 'founder-created' ? 'Created here' : 'Joined here',
    expires: consistent ? Math.min(invitation.expiresAt, grant.expiresAt) : null,
    removed: !member || member.revoked,
  };
}

type Enrollment = ReturnType<typeof publicEnrollment>;
function SavedPassport({ record }: { record: Enrollment }) {
  const { claims, source, error, pin } = usePassport({
    groupId: record.groupId, agentId: record.agent, deviceKeyId: record.device,
  });
  if (!source) return null;
  return <div>{claims ? <>
    <div>Passport · Owner checked in person</div>
    <div>Passport ID <code>{claims.id}</code></div>
    <div>Status expires <time dateTime={new Date(claims.expiresAt).toISOString()}>{new Date(claims.expiresAt).toLocaleString()}</time></div>
  </> : !pin ? 'Passport · No trusted issuer' : error ?? 'Checking saved passport…'}</div>;
}

type Records = 'loading' | 'unavailable' | Enrollment[];

export function useDeviceEnrollments() {
  const [records, setRecords] = useState<Records>('loading');
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let active = true;
    setRecords('loading');
    void loadVerifiedGroups().then(groups => groups.map(publicEnrollment))
      .then(rows => { if (active) setRecords(rows); })
      .catch(() => { if (active) setRecords('unavailable'); });
    return () => { active = false; };
  }, [attempt]);
  return { records, refresh: () => setAttempt(n => n + 1) };
}

export function enrollmentLabel(records: Records) {
  if (records === 'loading') return 'Checking device';
  if (records === 'unavailable') return 'Storage unavailable';
  if (!records.length) return 'No groups';
  return records.length === 1 ? '1 saved group' : `${records.length} saved groups`;
}

export function DeviceEnrollments({ records, refresh }: ReturnType<typeof useDeviceEnrollments>) {
  const { colors } = useTheme();
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!Array.isArray(records)) return;
    const next = records.reduce((soonest, r) => r.expires && r.expires > now ? Math.min(soonest, r.expires) : soonest, Infinity);
    if (!Number.isFinite(next)) return;
    const timer = setTimeout(() => setNow(Date.now()), Math.min(2_147_483_647, Math.max(1, next - Date.now())));
    return () => clearTimeout(timer);
  }, [records, now]);
  return <div style={{ overflowWrap: 'anywhere', fontSize: textSize.caption, lineHeight: 1.5 }}>
    {records === 'loading' ? <span role="status">Reading this device’s saved groups…</span>
      : records === 'unavailable' ? <span role="status">Can’t read group records in this browser profile. Check storage access and retry.</span>
      : !records.length ? <span>To enroll this device, open Verified groups in Agora and create or join a group.</span>
      : records.map(r => {
        const state = r.removed ? 'Removed' : !r.expires ? 'Update needed' : r.expires <= now ? 'Expired' : 'Saved';
        return <details key={r.groupId} style={{ marginTop: space.sm }}>
          <summary style={{ cursor: 'pointer' }}><bdi>{r.agent}</bdi> · {r.groupId.slice(0, 8)} · {state}</summary>
          {state === 'Saved' && <SavedPassport record={r}/>}
          <div>{r.origin} · Revision {r.revision}</div>
          <div>Group ID <code>{r.groupId}</code></div>
          <div>Device key fingerprint <code>{r.device}</code></div>
          {r.expires && <div>Enrollment expiry <time dateTime={new Date(r.expires).toISOString()}>{new Date(r.expires).toLocaleString()}</time></div>}
        </details>;
      })}
    {records !== 'loading' && <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={refresh}>
      {records === 'unavailable' ? 'Retry' : 'Refresh groups'}
    </Button>}
  </div>;
}
