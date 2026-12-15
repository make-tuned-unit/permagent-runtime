import { useEffect, useState, type CSSProperties } from 'react';
import { FiZap } from 'react-icons/fi';
import { api, type PacksMapping, type PacksResponse } from '../../lib/api';
import { fmtUsd } from '../../lib/costMeter';
import { useCommandCenter } from '../../lib/store';
import { font, radius, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { openChatModelSetup } from './ChatSetupCard';

export type RoleRoutingVariant = 'banner' | 'compact' | 'settings';

function modelName(mapping: PacksMapping) {
  return mapping.provider?.trim() && mapping.model?.trim() ? `${mapping.provider}/${mapping.model}` : '';
}

function referenceCost(rate: number | undefined) {
  return typeof rate === 'number' && Number.isFinite(rate) && rate >= 0
    ? `${fmtUsd(rate)} reference` : 'Reference price unknown';
}

/** Only Settings can persist a reviewed plan. The smaller prompts simply open
 * that review, including from the detached Chat window. */
export function RoleRoutingPrompt({ variant = 'banner' }: { variant?: RoleRoutingVariant }) {
  const { colors } = useTheme();
  const configRev = useCommandCenter(s => s.configRev);
  const [data, setData] = useState<PacksResponse | null>(null);
  const [dismissed, setDismissed] = useState(false);
  const [applying, setApplying] = useState(false);
  const [loading, setLoading] = useState(true);
  const [retry, setRetry] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    api.getPacks()
      .then(result => { if (active) setData(result); })
      .catch(() => { if (active) setData(null); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [configRev, retry]);

  if (!data) {
    if (loading || variant !== 'settings') return null;
    return (
      <div style={{ color: colors.textMuted, fontSize: textSize.caption, marginBottom: space.xxl }}>
        Worker routing unavailable.{' '}
        <Button size="regular" colors={colors} variant="bare" type="button" onClick={() => setRetry(n => n + 1)}>Retry</Button>
      </div>
    );
  }
  if (variant !== 'settings' && (dismissed || !data.prompt)) return null;

  const review = async () => {
    try {
      await openChatModelSetup();
    } catch {
      setError('Open Settings → Models to review routing.');
    }
  };

  if (variant === 'compact') {
    return (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
        <span style={{ color: colors.textDim, margin: '0 7px' }} aria-hidden="true">·</span>
        <Button size="legacy"
          colors={colors}
          variant="bare"
          type="button"
          className="hover:underline"
          onClick={review}
          style={{
            '--pa-btn-fg': colors.accentText,
            '--pa-btn-bg-hover': 'transparent',
            '--pa-btn-pad': '0',
            fontFamily: font.mono,
            fontSize: textSize.micro,
          } as CSSProperties}
        >
          Review routing
        </Button>
        {error && <span role="alert">{error}</span>}
      </span>
    );
  }

  const card = {
    border: `1px solid ${alpha(colors.cyan, 0.302)}`,
    backgroundColor: alpha(colors.cyan, 0.051),
    borderRadius: radius.md,
    padding: space.xl,
    color: colors.textMuted,
    fontSize: textSize.caption,
    fontFamily: font.body,
    lineHeight: 1.5,
    overflowWrap: 'anywhere',
  } as const;
  if (variant === 'banner') {
    return (
      <div data-testid="role-routing-prompt" className="mx-4 mb-2 flex items-center gap-2 flex-wrap" style={card}>
        <FiZap size={16} style={{ color: colors.accentText }} />
        <span className="flex-1">Compare models for planning, editing and review.</span>
        <Button size="regular" colors={colors} variant="ghostOn" type="button" onClick={review}>Review routing</Button>
        <Button size="regular" colors={colors} variant="bare" type="button" onClick={() => setDismissed(true)}>Not now</Button>
        {error && <span role="alert">{error}</span>}
      </div>
    );
  }

  const { recommendations, considered, estimated_models = [], unknown_models = [], excluded_models = [] } = data.recommendation;
  const pins = new Map(data.configured.map(pin => [pin.role, pin]));
  const choices = new Map(recommendations.map(rec => [rec.role, rec]));
  const roles = [...new Set([...choices.keys(), ...pins.keys()])];
  const expected = recommendations
    .filter(rec => !pins.has(rec.role) && rec.floor_met === true && modelName(rec))
    .map(({ role, provider, model }) => ({ role, provider, model }));
  const canFill = data.can_fill_unconfigured === true && expected.length > 0;

  const apply = async () => {
    if (loading || applying || !canFill) return false;
    setApplying(true);
    setError(null);
    setSaved(null);
    try {
      const { applied } = await api.applyPacks(expected);
      setSaved(applied.length ? `Saved routing for ${applied.map(m => m.role).join(', ')}.` : 'No roles changed.');
      return applied.length > 0;
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not save routing. Review the latest choices and try again.');
      return false;
    } finally {
      setApplying(false);
      // A conflict or partial failure can also mean that the visible map changed.
      useCommandCenter.getState().bumpConfig();
    }
  };

  return (
    <details data-testid="role-routing-prompt" style={{ ...card, marginBottom: space.xxl }}>
      <summary style={{ cursor: 'pointer', color: colors.text, fontWeight: 600 }}>
        Worker routing · {pins.size} saved · {considered.length} {considered.length === 1 ? 'model' : 'models'} compared
      </summary>
      <div style={{ marginBlock: space.md }}>
        Unassigned workers can use automatic routing. Saving a model gives it priority for that role.
        Reference prices combine one million input and one million output tokens in USD. Actual usage varies.
      </div>
      {roles.map(role => {
        const pin = pins.get(role);
        const rec = choices.get(role);
        const candidate = rec && modelName(rec);
        const current = pin && modelName(pin);
        const eligible = candidate && rec?.floor_met === true;
        const label = !candidate ? 'No match' : eligible ? 'Recommended' :
          rec?.floor_met === false ? 'Below requirements' : 'Unverified fit';
        return (
          <div key={role} style={{ borderTop: `1px solid ${colors.border}`, paddingBlock: space.md }}>
            <div style={{ display: 'flex', gap: space.md, flexWrap: 'wrap', alignItems: 'baseline' }}>
              <strong style={{ color: colors.text }}>{role.charAt(0).toUpperCase() + role.slice(1)}</strong>
              {pin && <>
                <span style={{ color: colors.accentText }}>Saved</span>
                <span style={{ color: colors.text, fontFamily: font.mono }}>{current}</span>
              </>}
              {!pin && <span style={{ color: eligible ? colors.accentText : colors.warning }}>{label}</span>}
              {!pin && candidate && <span style={{ color: colors.text, fontFamily: font.mono }}>{candidate}</span>}
              {candidate && rec && (!pin || candidate === current) &&
                <span style={{ marginLeft: 'auto', fontVariantNumeric: 'tabular-nums' }}>{referenceCost(rec.blended_cost_per_mtok)}</span>}
            </div>
            {current && candidate && current !== candidate && rec && <div>
              Alternative · <span style={{ fontFamily: font.mono }}>{candidate}</span> · {referenceCost(rec.blended_cost_per_mtok)}
            </div>}
            {current && candidate && !eligible && <div style={{ color: colors.warning }}>{label}</div>}
            {candidate && estimated_models.includes(candidate) && <div>Estimated from the model family</div>}
            {rec?.reason && (rec.floor_met !== false || !candidate) && <div>{rec.reason}</div>}
            {rec?.warnings?.map(warning => <div key={warning} style={{ color: colors.warning }}>{warning}</div>)}
          </div>
        );
      })}
      {!roles.length && <div>No worker models available for comparison.</div>}
      <details style={{ marginBlock: space.md }}>
        <summary style={{ cursor: 'pointer', color: colors.accentText }}>
          Model coverage · {estimated_models.length} estimated · {unknown_models.length} unscored · {excluded_models.length} excluded
        </summary>
        <div>Compared · {considered.join(', ') || 'None'}</div>
        {!!estimated_models.length && <div>Family estimates · {estimated_models.join(', ')}</div>}
        {!!excluded_models.length && <div>Missing or inconsistent rates or unsupported tools · {excluded_models.join(', ')}</div>}
        {!!unknown_models.length && <div>Missing benchmark data · {unknown_models.join(', ')}</div>}
      </details>
      {!data.can_fill_unconfigured && <div>Update the daemon to save recommendations while preserving overrides.</div>}
      {canFill && <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md, alignItems: 'center' }}>
        <Button size="regular" colors={colors} type="button" variant="ghostOn"
          data-testid="apply-role-routing" onClick={apply} disabled={applying || loading}>
          {applying ? 'Saving…' : `Fill ${expected.length} unconfigured ${expected.length === 1 ? 'role' : 'roles'}`}
        </Button>
        <span>Only {expected.map(m => m.role).join(', ')}</span>
      </div>}
      {error && <div role="alert" style={{ color: colors.danger }}>{error}</div>}
      {saved && <div role="status">{saved}</div>}
    </details>
  );
}
