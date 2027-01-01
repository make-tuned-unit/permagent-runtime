import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import { IDENTITY_CHAIN_KEY, IDENTITY_CHITIN_SLUG_KEY, type IdentityChainWire } from '../../config/chain';
import { useTheme } from '../../styles/useTheme';
import { space, textSize } from '../../styles/tokens';
import { Button } from '../common/Button';
import { DeviceEnrollments, enrollmentLabel, useDeviceEnrollments } from '../world/DeviceEnrollments';
import { openIdentityAgora } from '../world/forum/passportRoom';
import { PassportIssuer } from './PassportIssuer';
import { Row, Section, SaveButton, TextInput } from './atoms';

const ADDRESS_RE = /^0x[0-9a-fA-F]{40}$/;
const SLUG_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const ID_RE = /^\d+$/;

interface Fields {
  slug: string;
  sbt: string;
  passport: string;
  owner: string;
  sbtId: string;
  passportId: string;
}

const EMPTY: Fields = { slug: '', sbt: '', passport: '', owner: '', sbtId: '', passportId: '' };

/** Returns an error string, or null when the fields are acceptable to save. */
export function validateIdentityFields(f: Fields): string | null {
  if (f.slug.trim() && !SLUG_RE.test(f.slug.trim())) return 'The chitin.id slug may only use letters, digits, dots, dashes and underscores.';
  const chainFilled = [f.sbt, f.passport, f.owner, f.sbtId, f.passportId].some((v) => v.trim());
  if (!chainFilled) return null;
  if (![f.sbt, f.passport, f.owner].every((v) => ADDRESS_RE.test(v.trim()))) return 'Contract and owner addresses must be 0x followed by 40 hex characters.';
  if (!ID_RE.test(f.sbtId.trim()) || !ID_RE.test(f.passportId.trim())) return 'Token ids must be whole numbers.';
  return null;
}

export function PermagentIdentitySection({ personaDirty = false }: { personaDirty?: boolean }) {
  const { colors } = useTheme();
  const enrollments = useDeviceEnrollments();
  const [legacyOpened, setLegacyOpened] = useState(false);
  const [legacyDirty, setLegacyDirty] = useState(false);
  const [issuerDirty, setIssuerDirty] = useState(false);
  const [missingWorld, setMissingWorld] = useState(false);
  return <>
    <Section title="Permagent ID"
      sub="Your persona name is a display name. Each group enrolls a separate device key in this browser profile. A live room verifies control of a key, not a person’s identity or hardware.">
      <Row label="This device" hint={enrollmentLabel(enrollments.records)}>
        <DeviceEnrollments {...enrollments} />
      </Row>
      <Row label="Agent passports" hint="Choose whose signed statements to trust. In Agora, open Verified groups to request a passport for an enrolled agent.">
        <PassportIssuer onDirty={setIssuerDirty} />
      </Row>
      <Row label="Verified groups" hint="Manage memberships and check live peer verification in Agora.">
        <Button colors={colors} size="regular" flashSuccess={false} disabled={personaDirty || legacyDirty || issuerDirty}
          onClick={() => setMissingWorld(!openIdentityAgora())}>Open Agora</Button>
        {issuerDirty ? <div role="status" style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.sm }}>Finish or cancel your issuer changes before opening Agora.</div>
          : (personaDirty || legacyDirty) && <div role="status" style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.sm }}>Save your {legacyDirty ? 'legacy link' : 'persona'} changes before opening Agora.</div>}
        {missingWorld && <div role="alert" style={{ fontSize: textSize.caption, color: colors.danger, marginTop: space.sm }}>World is missing from your workspaces. Add World to open Agora.</div>}
      </Row>
    </Section>
    <details className="pa-set-details" onToggle={event => { if (event.currentTarget.open) setLegacyOpened(true); }}>
      <summary style={{ cursor: 'pointer', color: colors.textMuted, fontSize: textSize.caption }}>
        Legacy on-chain identity (optional)
      </summary>
      <div style={{ marginTop: space.lg }}>
        {legacyOpened && <OnChainIdentitySection onDirty={setLegacyDirty} />}
      </div>
    </details>
  </>;
}

/** Read legacy settings only on an explicit request. Closing the disclosure
 * retains unsaved edits until the user leaves Persona. */
export function OnChainIdentitySection({ onDirty }: { onDirty?: (dirty: boolean) => void } = {}) {
  const { colors } = useTheme();
  const [f, setF] = useState<Fields>(EMPTY);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [retry, setRetry] = useState(0);
  useEffect(() => { onDirty?.(dirty || saving); }, [dirty, saving, onDirty]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    Promise.all([
      api.readConfig(IDENTITY_CHITIN_SLUG_KEY),
      api.readConfig(IDENTITY_CHAIN_KEY),
    ]).then(([slug, chain]) => {
      if (cancelled) return;
      const c = (chain && typeof chain === 'object' ? chain : {}) as IdentityChainWire;
      setF({
        slug: typeof slug === 'string' ? slug : '',
        sbt: c.sbt_contract ?? '',
        passport: c.passport_contract ?? '',
        owner: c.owner ?? '',
        sbtId: c.sbt_token_id != null ? String(c.sbt_token_id) : '',
        passportId: c.passport_token_id != null ? String(c.passport_token_id) : '',
      });
      setLoaded(true);
    }).catch(() => {
      if (!cancelled) setError('Could not read the legacy settings. Your saved links are unchanged.');
    });
    return () => { cancelled = true; };
  }, [retry]);

  const set = (k: keyof Fields) => (v: string) => { setF((p) => ({ ...p, [k]: v })); setDirty(true); setError(null); };

  const save = async () => {
    const problem = validateIdentityFields(f);
    if (problem) { setError(problem); return; }
    setSaving(true);
    try {
      const chain: IdentityChainWire = f.sbt.trim()
        ? {
            sbt_contract: f.sbt.trim(), passport_contract: f.passport.trim(), owner: f.owner.trim(),
            sbt_token_id: f.sbtId.trim(), passport_token_id: f.passportId.trim(),
          }
        : {};
      await api.upsertConfig('identity_chitin_slug', f.slug.trim());
      await api.upsertConfig('identity_chain', chain);
      setDirty(false);
      void import('../../stores/identityStore')
        .then(({ useIdentityStore }) => useIdentityStore.getState().refresh())
        .catch(() => setError('Links saved. Could not refresh the legacy profile.'));
    } catch {
      setError('Could not save the identity settings.');
    } finally {
      setSaving(false);
    }
  };

  if (!loaded) return error ? <div role="alert">{error}
    <Button size="small" variant="bare" colors={colors} flashSuccess={false}
      onClick={() => { setError(null); setRetry(n => n + 1); }}>Retry</Button>
  </div> : <div role="status">Loading legacy links…</div>;

  return (
    <>
    <Section
      title="Chitin and Base"
      sub="These optional links are separate from Permagent ID. Saving a link allows lookups through Chitin or a Base RPC provider. Clear the fields and save to unlink."
    >
      <Row label="chitin.id slug" hint="The profile name after chitin.id/.">
        <TextInput mono value={f.slug} onChange={set('slug')} placeholder="your-agent" />
      </Row>
      <Row label="Soul token contract" hint="Address of your soulbound token contract on Base.">
        <TextInput mono value={f.sbt} onChange={set('sbt')} placeholder="0x…" />
      </Row>
      <Row label="Soul token id"><TextInput mono value={f.sbtId} onChange={set('sbtId')} /></Row>
      <Row label="Passport contract" hint="Address of your agent passport (registry) contract on Base.">
        <TextInput mono value={f.passport} onChange={set('passport')} placeholder="0x…" />
      </Row>
      <Row label="Passport token id"><TextInput mono value={f.passportId} onChange={set('passportId')} /></Row>
      <Row label="Owner wallet" hint="The address that should own both tokens.">
        <TextInput mono value={f.owner} onChange={set('owner')} placeholder="0x…" />
      </Row>
    </Section>
    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: space.xl, marginBottom: space.huge }}>
      {error && <span role="alert" style={{ fontSize: textSize.caption, color: colors.danger }}>{error}</span>}
      <SaveButton onClick={() => { void save(); }} disabled={!dirty || saving} saving={saving} />
    </div>
    </>
  );
}
