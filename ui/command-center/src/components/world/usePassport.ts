import { useEffect, useState, useSyncExternalStore } from 'react';
import type { PassportClaims, PassportTarget } from '../../services/agentPassport';
import { checkPassport, passportPin, savedPassport, watchPassports } from '../../services/passportWallet';

export const passportError = (error: unknown) => error instanceof Error && error.constructor === Error
  ? error.message : 'Could not check this document. Check the JSON, issuer and storage access.';

export function usePassport({ groupId, agentId, deviceKeyId }: PassportTarget, presented?: string | null) {
  const pin = useSyncExternalStore(watchPassports, passportPin);
  const [revision, refresh] = useState(0);
  const [outcome, setOutcome] = useState<{ source: string; claims?: PassportClaims; error?: string }>();
  useEffect(() => watchPassports(() => refresh(n => n + 1)), []);
  let source = presented;
  try { if (source === undefined) source = savedPassport(groupId); }
  catch { source = ''; }
  useEffect(() => {
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (pin && source) {
      const packet = source;
      void checkPassport(packet, { groupId, agentId, deviceKeyId }).then(claims => {
        if (!active) return;
        setOutcome({ source: packet, claims });
        timer = setTimeout(() => {
          setOutcome({ source: packet, error: 'Status expired. Request a signed refresh.' });
        }, Math.max(0, claims.expiresAt - Date.now()));
      }).catch(error => { if (active) setOutcome({ source: packet, error: passportError(error) }); });
    } else setOutcome(undefined);
    return () => { active = false; clearTimeout(timer); };
  }, [source, revision, pin, agentId, groupId, deviceKeyId]);
  const result = source && outcome?.source === source ? outcome : null;
  const c = result?.claims;
  const claims = c && c.issuerKeyId === pin && c.deviceKeyId === deviceKeyId && c.groupId === groupId
    && c.agentId === agentId && c.expiresAt > Date.now() ? c : null;
  return { pin, source, claims, error: result?.error };
}
