import { useEffect, useState, useSyncExternalStore } from 'react';
import { KEY_ID } from '../../services/agentPassport';
import { deploymentPin, issuerSnapshot, setPersonalIssuer, watchPassports } from '../../services/passportWallet';
import { space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { TextField } from '../common/Field';
import { Toggle } from '../common/Toggle';

const confirmation = 'I confirmed this fingerprint with the verifier outside Agora.';
const consequences = 'This profile will stop accepting passports from the current issuer. Saved copies and group memberships stay here.';

export function PassportIssuer({ onDirty }: { onDirty?: (dirty: boolean) => void } = {}) {
  const { colors } = useTheme();
  const current = useSyncExternalStore(watchPassports, issuerSnapshot);
  const [, retry] = useState(0);
  const [intent, setIntent] = useState<'change' | 'remove' | null>(null);
  const [candidate, setCandidate] = useState('');
  const [confirmed, setConfirmed] = useState(false);
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const [reviewed, setReviewed] = useState(current);
  const pin = KEY_ID.test(current) ? current : '';
  const dirty = Boolean(candidate || intent || confirmed);
  useEffect(() => { onDirty?.(dirty); }, [dirty, onDirty]);

  const reset = () => {
    setCandidate(''); setConfirmed(false); setIntent(null); setError(''); setMessage('');
  };
  // Never carry consent across an external issuer change, even when the
  // change is a removal and the input would otherwise stay mounted.
  useEffect(() => {
    if (current === reviewed) return;
    reset();
    setReviewed(current);
    if (dirty) setError('The issuer setting changed. Review the current setting before trying again.');
  }, [current, reviewed, dirty]);

  const save = (value: string) => {
    try {
      setPersonalIssuer(value, reviewed);
      reset();
      setReviewed(value);
      setMessage(value ? 'Trusted for passport checks on this profile.' : 'Issuer trust removed from this profile.');
    } catch {
      setError('Could not update the issuer. Check storage access and the current fingerprint, then retry.');
    }
  };
  const editing = intent !== 'remove' && (!pin || intent === 'change');
  const invalid = Boolean(candidate) && !KEY_ID.test(candidate);
  const canConfirm = Boolean(candidate) && !invalid && candidate !== pin && current === reviewed;
  const summary = current === 'unavailable' ? 'Issuer storage unavailable'
    : current === 'invalid' ? (deploymentPin ? 'Invalid organization fingerprint' : 'Invalid saved fingerprint')
    : deploymentPin ? 'Organization issuer' : pin ? 'Personally trusted issuer' : 'No trusted issuer';

  return <details style={{ fontSize: textSize.caption, lineHeight: 1.5, overflowWrap: 'anywhere' }}>
    <summary style={{ cursor: 'pointer', color: colors.text }}>{summary}</summary>
    <div style={{ display: 'grid', gap: space.md, marginTop: space.md }}>
      {pin && <div>Current fingerprint<br /><code>{pin}</code></div>}
      {current === 'unavailable' ? <>
        <div role="alert">Can’t read this profile’s issuer setting. Passport checks are unavailable. Allow local storage and retry.</div>
        <Button colors={colors} size="small" flashSuccess={false} onClick={() => retry(n => n + 1)}>Retry issuer check</Button>
      </> : <>
        {current === 'invalid' && <div role="alert">{deploymentPin
          ? 'Passport checks are disabled. Ask your administrator to correct the issuer fingerprint.'
          : 'Passport checks are disabled. Choose a valid fingerprint or clear this setting.'}</div>}
        <div>Trust applies to all groups in this profile. Permagent checks the signature. You rely on the issuer to meet the agent’s owner in person.</div>
        {deploymentPin ? <div>Your organization manages this setting.</div> : <>
          {pin && intent && <div>{consequences}</div>}
          {editing && <>
            <TextField label="Trusted issuer fingerprint" value={candidate} spellCheck={false} autoComplete="off" placeholder="sha256:…"
              description="Get the full fingerprint directly from an independent verifier who can revoke passports."
              error={invalid ? 'Use sha256: followed by 43 letters, digits, dashes or underscores.'
                : pin && candidate === pin ? 'This issuer is already trusted.' : undefined}
              onChange={event => { setCandidate(event.target.value.trim()); setConfirmed(false); setError(''); setMessage(''); }} />
            {candidate && !invalid && <div>Check every character<br /><code>{candidate}</code></div>}
            <div><Toggle label={confirmation} on={confirmed} onChange={setConfirmed}
              disabled={!canConfirm} />{' '}{confirmation}</div>
          </>}
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md }}>
            {intent === 'remove' ? <Button colors={colors} size="small" flashSuccess={false}
              disabled={current !== reviewed} onClick={() => save('')}>Confirm removal</Button>
              : pin && !intent ? <Button colors={colors} size="small" flashSuccess={false}
                onClick={() => { reset(); setIntent('change'); }}>Change issuer</Button>
              : <Button colors={colors} size="small" disabled={!confirmed || !canConfirm}
                flashSuccess={false} onClick={() => save(candidate)}>{pin ? 'Replace trusted issuer' : 'Trust on this profile'}</Button>}
            {dirty ? <Button colors={colors} size="small" flashSuccess={false} onClick={reset}>Cancel</Button>
              : current && <Button colors={colors} size="small" flashSuccess={false}
                onClick={() => { reset(); setIntent('remove'); }}>{pin ? 'Stop trusting this issuer' : 'Clear invalid setting'}</Button>}
          </div>
        </>}
      </>}
      {error && <div role="alert">{error}</div>}
      {message && <div role="status">{message}</div>}
    </div>
  </details>;
}
