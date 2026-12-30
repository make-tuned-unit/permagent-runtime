import { useState, useEffect, useRef, useId, type CSSProperties } from 'react';
import { FiEye, FiEyeOff } from 'react-icons/fi';
import { api } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { describeCheck, describeRejection, friendlyCheckError, TONE_COLOR, type CheckTone } from './providerCheck';
import { font, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { DetailModal } from '../common/DetailModal';
import { IconButton } from '../common/IconButton';
import { Select, TextArea, TextField } from '../common/Field';
import {
  buildCustomProviderPayload,
  emptyCustomProviderForm,
  ENGINE_OPTIONS,
  type CustomProviderForm,
} from './customProvider';

interface Props {
  onClose: () => void;
}

/** Add a user-defined provider (an OpenAI/Anthropic/Ollama-compatible endpoint
 *  not in the built-in catalog — e.g. a local Ollama/vLLM server or OpenRouter).
 *  Wires POST /config/custom-providers, then runs POST /config/check_provider so
 *  the user learns immediately whether the endpoint is reachable. */
export function AddCustomProviderModal({ onClose }: Props) {
  const { colors } = useTheme();
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const titleId = useId();

  const [f, setF] = useState<CustomProviderForm>(emptyCustomProviderForm);
  const [showKey, setShowKey] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<{ tone: CheckTone; message: string } | null>(null);
  const [created, setCreated] = useState(false);

  const set = <K extends keyof CustomProviderForm>(key: K, value: CustomProviderForm[K]) =>
    setF(prev => ({ ...prev, [key]: value }));

  const firstFieldRef = useRef<HTMLInputElement>(null);

  // Focus: DetailModal moves focus in, traps Tab, closes on Escape (without
  // reaching the Settings view behind it) and returns focus to the opener.
  // This only hands the first field the caret once the panel is up.
  useEffect(() => {
    const raf = requestAnimationFrame(() => { firstFieldRef.current?.focus(); });
    return () => cancelAnimationFrame(raf);
  }, []);

  const handleCreate = async () => {
    const built = buildCustomProviderPayload(f);
    if (!built.ok) {
      setError(built.error);
      setResult(null);
      // Every failure below is swallowed into `error`/`result`, so each one
      // hands back the Button contract's `false` — a provider that was not
      // created, or was created and does not answer, must not tick.
      return false;
    }
    setSubmitting(true);
    setError(null);
    setResult(null);
    let providerName: string;
    try {
      const res = await api.createCustomProvider(built.payload);
      providerName = res.provider_name;
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to create provider');
      setSubmitting(false);
      return false;
    }

    // It has to exist to be checked, so one that is rejected is removed again.
    let passed = true;
    try {
      const { tone, text } = describeCheck(await api.checkProvider(providerName), { saved: true, keyless: !built.payload.requires_auth });
      setResult({ tone, message: `"${built.payload.display_name}" was created. ${text}` });
      setCreated(true);
    } catch (e) {
      passed = false;
      const removed = await api.removeCustomProvider(providerName).then(() => true, () => false);
      setResult({
        tone: 'error',
        message: removed
          ? describeRejection(e, false)
          : `Created, but the check failed: ${friendlyCheckError(e)} Fix it via Configure, or remove it.`,
      });
      setCreated(!removed);
    }
    await loadProviders();
    setSubmitting(false);
    return passed;
  };

  const resultColor = colors[TONE_COLOR[result?.tone ?? 'ok']];
  const labelStyle = { fontFamily: font.body, color: colors.textMuted } as const;

  // C5: on the DetailModal shell (sheet corner, veil scrim, enter and exit,
  // Tab trap, Escape kept from Settings, focus returned) — it carried a
  // literal copy of ConfigureProviderModal's hand-rolled shell; the pair
  // leaves the modal-shell FRONTIER together.
  return (
    <DetailModal
      title="Add custom provider"
      onClose={onClose}
      width="min(448px, 92vw)"
      stopEscapePropagation
      footer={<>
          <Button size="regular"
          colors={colors}
          onClick={onClose}
          style={{
            '--pa-btn-fg': colors.textMuted,
            '--pa-btn-fg-hover': colors.text,
            '--pa-btn-border': colors.border,
            '--pa-btn-border-hover': colors.border,
            '--pa-btn-bg-hover': colors.fillHover,
          } as CSSProperties}
        >
          {created ? 'Done' : 'Cancel'}
        </Button>
        {!created && (
          <Button size="regular"
            colors={colors}
            variant="primary"
            onClick={handleCreate}
            disabled={submitting}
            style={{
              '--pa-btn-bg-hover': alpha(colors.cyan, 0.8),
              fontFamily: font.display,
            } as CSSProperties}
          >
            {submitting ? 'Creating…' : 'Create & test'}
          </Button>
        )}
      </>}
    >
        <p className="text-pa-micro mb-4" style={labelStyle}>
          Connect an OpenAI-, Anthropic-, or Ollama-compatible endpoint that isn't in the built-in list — for example a local Ollama/vLLM server or an OpenRouter key.
        </p>

        <fieldset disabled={submitting || created} className="space-y-4 disabled:opacity-60">
          <div>
            <label htmlFor={`${titleId}-name`} className="block text-xs mb-1.5" style={labelStyle}>Display name</label>
            <TextField
              id={`${titleId}-name`}
              ref={firstFieldRef}
              type="text"
              value={f.displayName}
              onChange={e => set('displayName', e.target.value)}
              placeholder="e.g. Local Llama"
              style={{ width: '100%' }}
            />
          </div>

          <div>
            <label htmlFor={`${titleId}-engine`} className="block text-xs mb-1.5" style={labelStyle}>API format</label>
            <Select
              id={`${titleId}-engine`}
              value={f.engine}
              onChange={e => set('engine', e.target.value as CustomProviderForm['engine'])}
              wrapperStyle={{ display: 'flex', width: '100%' }}
            >
              {ENGINE_OPTIONS.map(o => (
                <option key={o.value} value={o.value}>{o.label}</option>
              ))}
            </Select>
          </div>

          {f.engine === 'openai_compatible' && (
            <div>
              <label htmlFor={`${titleId}-cost-tier`} className="block text-xs mb-1.5" style={labelStyle}>Billing classification</label>
              <Select
                id={`${titleId}-cost-tier`}
                value={f.costTier}
                onChange={e => set('costTier', e.target.value as CustomProviderForm['costTier'])}
                wrapperStyle={{ display: 'flex', width: '100%' }}
              >
                <option value="paid_api">Paid API (default)</option>
                <option value="subscription">Subscription</option>
                <option value="local_free">Self-hosted · no per-token fee</option>
              </Select>
              <p className="text-pa-micro mt-1.5" style={labelStyle}>
                This is an explicit billing declaration, separate from where the endpoint runs. A loopback proxy can still forward to a paid service; choose this only when you control the endpoint and it has no per-token provider fee. The address never changes billing automatically.
              </p>
            </div>
          )}

          <div>
            <label htmlFor={`${titleId}-url`} className="block text-xs mb-1.5" style={labelStyle}>API URL</label>
            <TextField
              id={`${titleId}-url`}
              type="text"
              value={f.apiUrl}
              onChange={e => set('apiUrl', e.target.value)}
              placeholder="https://api.example.com/v1"
              style={{ width: '100%' }}
            />
          </div>

          <label className="flex items-center gap-2 text-sm" style={labelStyle}>
            <input
              type="checkbox"
              checked={f.requiresAuth}
              onChange={e => set('requiresAuth', e.target.checked)}
              className="accent-accent"
            />
            Requires API key
          </label>

          {f.requiresAuth && (
            <div>
              <label htmlFor={`${titleId}-key`} className="block text-xs mb-1.5" style={labelStyle}>API key</label>
              <TextField
                id={`${titleId}-key`}
                type={showKey ? 'text' : 'password'}
                value={f.apiKey}
                onChange={e => set('apiKey', e.target.value)}
                placeholder="Enter API key"
                style={{ width: '100%' }}
                suffix={
                  <IconButton
                    colors={colors}
                    size="small"
                    type="button"
                    onClick={() => setShowKey(!showKey)}
                    label={showKey ? 'Hide API key' : 'Show API key'}
                  >
                    {showKey ? <FiEyeOff size={14} /> : <FiEye size={14} />}
                  </IconButton>
                }
              />
            </div>
          )}

          <div>
            <label htmlFor={`${titleId}-models`} className="block text-xs mb-1.5" style={labelStyle}>Models</label>
            <TextArea
              id={`${titleId}-models`}
              value={f.models}
              onChange={e => set('models', e.target.value)}
              placeholder="One id per line, or comma-separated"
              rows={3}
              style={{ width: '100%' }}
            />
          </div>
        </fieldset>

        {error && (
          <div
            className="text-xs rounded px-3 py-2 mt-4"
            style={{ color: colors.danger, backgroundColor: alpha(colors.danger, 0.102), border: `1px solid ${alpha(colors.danger, 0.2)}` }}
          >
            {error}
          </div>
        )}

        {result && (
          <div
            className="text-xs rounded px-3 py-2 mt-4"
            style={{ color: resultColor, backgroundColor: alpha(resultColor, 0.102), border: `1px solid ${alpha(resultColor, 0.2)}` }}
          >
            {result.message}
          </div>
        )}

    </DetailModal>
  );
}
