import { useState, useEffect, useRef, useId, type CSSProperties } from 'react';
import { FiEye, FiEyeOff } from 'react-icons/fi';
import { api } from '../../lib/api';
import type { SecretSourcesResponse } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import type { ProviderInfo } from '../../lib/store';
import { font, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { DetailModal } from '../common/DetailModal';
import { IconButton } from '../common/IconButton';
import { Select, TextField } from '../common/Field';
import { ModelFreshness } from './ModelFreshness';
import { describeCheck, describeFailure, describeRejection, friendlyCheckError, TONE_COLOR, type CheckTone } from './providerCheck';
import {
  REFERENCE_HINTS,
  SOURCE_KINDS,
  backendBlockedReason,
  buildSpec,
  findKeySource,
  keyStatusMessage,
  kindForKey,
  type SourceKind,
} from './secretSource';

interface Props {
  provider: ProviderInfo;
  onClose: () => void;
  /** Where each key is read from. Fetched once by the parent so the card badge
   *  and this modal cannot disagree. Undefined while it is still loading, or
   *  when the daemon predates the secret-source routes. */
  secretSources?: SecretSourcesResponse;
  /** Ask the parent to re-fetch after a source change. */
  onSourcesChanged?: () => void;
}

export function ConfigureProviderModal({
  provider,
  onClose,
  secretSources,
  onSourcesChanged,
}: Props) {
  const { colors } = useTheme();
  const setDefaultProvider = useCommandCenter(s => s.setDefaultProvider);
  const titleId = useId();

  const secretKey = provider.configKeys.find(k => k.secret);
  const sourceEntry = findKeySource(secretSources?.keys, secretKey?.name ?? '');
  const storedKind = kindForKey(sourceEntry, secretSources?.defaultSource ?? 'keychain');
  // 'file' and 'invalid' are real states the daemon can report but not choices
  // this picker offers; both land on the keychain row so the control always has
  // a selected option, and the status line below says what is actually going on.
  const initialKind: SourceKind =
    storedKind === 'onepassword' || storedKind === 'bitwarden' ? storedKind : 'keychain';

  const [sourceKind, setSourceKind] = useState<SourceKind>(initialKind);
  const [reference, setReference] = useState(sourceEntry?.reference ?? '');
  const [sourceTest, setSourceTest] = useState<{ ok: boolean; message: string } | null>(null);
  const [testingSource, setTestingSource] = useState(false);
  const [apiKey, setApiKey] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [selectedModel, setSelectedModel] = useState(provider.defaultModel);
  const [models, setModels] = useState<string[]>(provider.knownModels);
  const unpricedModels = new Set((provider.discoveredModels ?? []).filter(m => !m.priced).map(m => m.id));
  const [modelsLoading, setModelsLoading] = useState(false);
  const [modelsError, setModelsError] = useState(false);
  const [reloadModels, setReloadModels] = useState(0);
  const [saving, setSaving] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [setAsDefault, setSetAsDefault] = useState(!provider.isDefault);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<{ tone: CheckTone; text: string } | null>(null);
  const [saved, setSaved] = useState(false);
  const [rejected, setRejected] = useState(false);

  const usesManager = sourceKind !== 'keychain';
  // What the daemon currently has, in the same shape buildSpec produces, so
  // "did the user change anything?" is one comparison. `null` means no explicit
  // source, i.e. the default. An `invalid` stored spec keeps its raw text here
  // so switching away from it registers as a change.
  const storedSpec =
    storedKind === 'keychain' || storedKind === 'file' ? null : (sourceEntry?.reference ?? null);
  const storedStatus = keyStatusMessage(sourceEntry);
  const built = buildSpec(sourceKind, reference);
  const newKey = usesManager ? '' : apiKey.trim();
  const newSpec = 'spec' in built && built.spec !== storedSpec ? built.spec ?? '' : '';
  const hasNew = !!(newKey || newSpec);
  const blockedReason = usesManager
    ? backendBlockedReason(secretSources?.backends, sourceKind)
    : null;

  // "Save anyway" is only for exactly what was rejected.
  useEffect(() => { setRejected(false); }, [apiKey, reference, sourceKind, selectedModel, setAsDefault]);

  // A save that is still running must not go on behind a closed window.
  const closed = useRef(false);
  useEffect(() => {
    closed.current = false;
    return () => { closed.current = true; };
  }, []);
  const close = () => { closed.current = true; onClose(); };

  // The parent may still be fetching sources when this mounts. Adopt them when
  // they land — but never over the top of an edit in progress, or the picker
  // would silently snap back while the user was typing a reference.
  const sourceTouched = useRef(false);
  useEffect(() => {
    if (sourceTouched.current || !secretSources) return;
    setSourceKind(initialKind);
    setReference(sourceEntry?.reference ?? '');
  }, [secretSources, initialKind, sourceEntry?.reference]);

  const firstFieldRef = useRef<HTMLInputElement | HTMLSelectElement | null>(null);

  // Fetch the live model list for configured providers. Handles the rejection
  // (previously an unhandled promise) and drives explicit loading/error state so
  // the select is never silently empty or stuck loading. `knownModels` remains
  // the fallback, so an error still leaves a usable list.
  useEffect(() => {
    if (!provider.isConfigured) return;
    let active = true;
    setModelsLoading(true);
    setModelsError(false);
    api.getProviderModels(provider.name)
      .then(m => { if (active && m.length > 0) setModels(m); })
      .catch(() => { if (active) setModelsError(true); })
      .finally(() => { if (active) setModelsLoading(false); });
    return () => { active = false; };
  }, [provider.name, provider.isConfigured, reloadModels]);

  // Focus: DetailModal moves focus in, traps Tab, closes on Escape (without
  // reaching the Settings view behind it) and returns focus to the opener.
  // This only hands the first field the caret once the panel is up.
  useEffect(() => {
    const raf = requestAnimationFrame(() => { firstFieldRef.current?.focus(); });
    return () => cancelAnimationFrame(raf);
  }, []);

  // Persist a changed SOURCE, then a typed key. A key read from 1Password has
  // no value to type, and the daemon refuses to store one for it (writing a
  // secret nobody reads is the write-side twin of a silent fallback). So the
  // source goes first, and comes back when anything fails: also when only the
  // answer was lost, because then it may have changed.
  const persist = async () => {
    if (!secretKey) return;
    if ('error' in built) throw new Error(built.error);
    const moved = built.spec !== storedSpec;
    // `file` is not a choice here, but a key may be set to it by hand.
    const before = storedKind === 'file' && sourceEntry ? 'file' : storedSpec;
    try {
      if (moved) await api.setSecretSource(secretKey.name, built.spec);
      if (newKey) await api.upsertConfig(secretKey.name, newKey, true);
    } catch (e) {
      const asBefore = !moved
        || await api.setSecretSource(secretKey.name, before).then(() => true, () => false);
      throw new Error(describeFailure(e, asBefore
        ? 'Nothing was changed.'
        : before
          ? `${before} could not be put back. Enter it again.`
          : 'Check where this key is read from.'));
    } finally {
      if (moved) onSourcesChanged?.();
    }
  };

  const save = async (anyway: boolean) => {
    // An external source IS the credential, so a typed key is neither needed
    // nor accepted here.
    if (!usesManager && !newKey && !saved && secretKey && !provider.isConfigured) {
      setError('API key is required');
      return false;
    }

    setSaving(true);
    setError(null);
    setTestResult(null);
    let verdict: ReturnType<typeof describeCheck> | null = null;
    // Test, then store, then make default: what is rejected changes nothing.
    if (hasNew && !anyway) {
      setRejected(false);
      try {
        verdict = describeCheck(await api.checkProvider(provider.name, newKey, newSpec), { saved: true });
      } catch (e) {
        setError(describeRejection(e, provider.isConfigured));
        setRejected(true);
        setSaving(false);
        return false;
      }
    }
    if (closed.current) return false;
    try {
      await persist();
      if (closed.current) return false;
      setApiKey('');
      // `setDefaultProvider` reports failure by resolving `false` rather than
      // throwing, so it needs its own check — the key saved, but the model the
      // user picked is not the one the daemon will use.
      if (setAsDefault && !await setDefaultProvider(provider.name, selectedModel)) {
        setError('Saved the key, but couldn\'t make this the default model.');
        setSaving(false);
        return false;
      }
    } catch (e) {
      setError(friendlyCheckError(e));
      setSaving(false);
      // `false` is the Button contract's "it failed": every failure here is
      // swallowed into `error`, so without it a rejected save would still tick.
      return false;
    }

    setSaving(false);
    if (verdict?.tone === 'warn') {
      // Stored, but not confirmed: stay open so that it can be read.
      setTestResult(verdict);
      setSaved(true);
      setReloadModels(n => n + 1);
    } else if (!closed.current) {
      close();
    }
    return true;
  };

  // Checks what is stored. Something new is checked by saving it.
  const handleTest = async () => {
    setTesting(true);
    setError(null);
    setTestResult(null);
    try {
      setTestResult(describeCheck(await api.checkProvider(provider.name), { keyless: !secretKey }));
      return true;
    } catch (e) {
      setTestResult({ tone: 'error', text: friendlyCheckError(e) });
      return false;
    } finally {
      setTesting(false);
    }
  };

  // Read the candidate reference WITHOUT saving it. "Reference saved" only
  // proves a string reached config.yaml; a typo'd vault path looks identical to
  // a working one until the next time chat needs the key.
  const handleTestSource = async () => {
    if (!secretKey) return false;
    if ('error' in built) {
      setSourceTest({ ok: false, message: built.error });
      return false;
    }
    if (built.spec === null) return false;
    setTestingSource(true);
    setSourceTest(null);
    try {
      const result = await api.testSecretSource(secretKey.name, built.spec);
      setSourceTest(
        result.ok
          ? { ok: true, message: `Resolved${result.maskedValue ? ` — ${result.maskedValue}` : ''}` }
          : { ok: false, message: result.error || 'Could not read that reference.' },
      );
      // A reference that was read and came back unreadable is a failed test,
      // not a completed one — the button must not tick over it.
      return result.ok;
    } catch (e) {
      setSourceTest({ ok: false, message: e instanceof Error ? e.message : 'Test failed.' });
      return false;
    } finally {
      setTestingSource(false);
    }
  };

  const handleRemoveKey = async () => {
    if (!secretKey || removing || saving || testing) return false;
    setRemoving(true);
    setError(null);
    try {
      await api.removeConfig(secretKey.name, true);
      if (!closed.current) close();
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to remove key');
      return false;
    } finally {
      setRemoving(false);
    }
  };

  const resultColor = colors[TONE_COLOR[testResult?.tone ?? 'ok']];

  // C5: on the DetailModal shell — the sheet corner and shadow, the veil
  // scrim, enter AND exit animation, the Tab trap, Escape kept from the
  // Settings view behind it, focus returned to the opener. It hand-rolled all
  // of that (a Tailwind fixed/inset-0 scrim at layer 50, a rounded-xl panel,
  // its own trap) — the modal-shell FRONTIER entry this retires.
  return (
    <DetailModal
      title={`Configure ${provider.displayName}`}
      onClose={close}
      width="min(448px, 92vw)"
      stopEscapePropagation
      footerStyle={{ justifyContent: 'space-between', flexWrap: 'wrap' }}
      footer={<>
          <div className="flex flex-wrap items-center gap-3">
          {!hasNew && <Button size="regular"
            colors={colors}
            variant="ghostOn"
            onClick={handleTest}
            disabled={testing || saving || removing}
            style={{
              '--pa-btn-border': alpha(colors.cyan, 0.302),
              '--pa-btn-border-hover': alpha(colors.cyan, 0.302),
              '--pa-btn-bg-hover': colors.cyanSoft,
            } as CSSProperties}
          >
            {testing ? 'Testing…' : 'Test connection'}
          </Button>}
          {rejected && (
            <Button size="regular"
              colors={colors}
              variant="bare"
              className="hover:underline"
              onClick={() => save(true)}
              disabled={saving || testing || removing}
              style={{
                '--pa-btn-fg': colors.textMuted,
                '--pa-btn-bg-hover': 'transparent',
                '--pa-btn-pad': '0',
              } as CSSProperties}
            >
              Save anyway
            </Button>
          )}
          {/* Hidden while a manager owns the key: there is no stored value to
              remove, and offering the button would imply the reference lives
              in the keychain. */}
          {provider.isConfigured && secretKey && !usesManager && (
            <Button size="legacy"
              colors={colors}
              variant="bare"
              className="hover:underline"
              onClick={handleRemoveKey}
              disabled={removing || saving || testing}
              style={{
                '--pa-btn-fg': colors.danger,
                '--pa-btn-bg-hover': 'transparent',
                '--pa-btn-pad': '0',
              } as CSSProperties}
            >
              {removing ? 'Removing…' : 'Remove key'}
            </Button>
          )}
        </div>
        <div className="flex gap-2">
          <Button size="regular"
            colors={colors}
            onClick={close}
            style={{
              '--pa-btn-fg': colors.textMuted,
              '--pa-btn-fg-hover': colors.text,
              '--pa-btn-border': colors.border,
              '--pa-btn-border-hover': colors.border,
              '--pa-btn-bg-hover': colors.fillHover,
            } as CSSProperties}
          >
            {saved ? 'Done' : 'Cancel'}
          </Button>
          <Button size="regular"
            colors={colors}
            variant="primary"
            onClick={() => save(false)}
            disabled={saving || testing}
            style={{
              '--pa-btn-bg-hover': alpha(colors.cyan, 0.8),
              fontFamily: font.display,
            } as CSSProperties}
          >
            {hasNew && !rejected ? (saving ? 'Testing…' : 'Test & save')
              : saving ? 'Saving...' : hasNew ? 'Test & save' : 'Save'}
          </Button>
        </div>
      </>}
    >
        <div className="space-y-4">
          {secretKey && (
            <div>
              <label htmlFor={`${titleId}-source`} className="block text-xs mb-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>
                Where this key is read from
              </label>
              <Select
                id={`${titleId}-source`}
                wrapperStyle={{ display: 'flex', width: '100%' }}
                value={sourceKind}
                disabled={saving}
                onChange={e => {
                  sourceTouched.current = true;
                  setSourceKind(e.target.value as SourceKind);
                  setSourceTest(null);
                }}
              >
                {SOURCE_KINDS.map(s => (
                  <option key={s.kind} value={s.kind}>{s.label}</option>
                ))}
              </Select>

              {/* A stored source the daemon cannot read. Shown whether or not
                  the user is mid-edit: "configured but broken" is precisely the
                  state that otherwise surfaces as an unexplained provider
                  error three layers away. */}
              {storedStatus && (
                <div
                  className="text-pa-micro mt-1.5 rounded px-2 py-1.5"
                  style={{ color: colors.danger, backgroundColor: alpha(colors.danger, 0.102), border: `1px solid ${alpha(colors.danger, 0.2)}` }}
                >
                  {storedStatus}
                </div>
              )}

              {usesManager && (
                <div className="mt-2 space-y-1.5">
                  {/* Never blocks: a user may be pasting a reference before
                      signing in. It just refuses to imply the manager is ready
                      when it is not. */}
                  {blockedReason && (
                    <div className="text-pa-micro" style={{ fontFamily: font.body, color: colors.danger }}>
                      {blockedReason}
                    </div>
                  )}
                  <TextField
                    id={`${titleId}-reference`}
                    aria-label="Secret reference"
                    type="text"
                    value={reference}
                    readOnly={saving}
                    onChange={e => { sourceTouched.current = true; setReference(e.target.value); setSourceTest(null); }}
                    placeholder={REFERENCE_HINTS[sourceKind].placeholder}
                    style={{ width: '100%' }}
                  />
                  <div className="flex items-center gap-2">
                    <Button
                      colors={colors}
                      variant="ghostOn"
                      type="button"
                      onClick={handleTestSource}
                      disabled={testingSource}
                      size="regular"
                      style={{
                        '--pa-btn-border': alpha(colors.cyan, 0.302),
                        '--pa-btn-border-hover': alpha(colors.cyan, 0.302),
                        '--pa-btn-bg-hover': colors.cyanSoft,
                      } as CSSProperties}
                    >
                      {testingSource ? 'Reading…' : 'Test reference'}
                    </Button>
                    <span className="text-pa-micro" style={{ fontFamily: font.body, color: colors.textMuted }}>
                      {REFERENCE_HINTS[sourceKind].help}
                    </span>
                  </div>
                  {sourceTest && (
                    <div
                      className="text-pa-micro rounded px-2 py-1.5"
                      style={
                        sourceTest.ok
                          ? { color: colors.success, backgroundColor: alpha(colors.success, 0.102) }
                          : { color: colors.danger, backgroundColor: alpha(colors.danger, 0.102) }
                      }
                    >
                      {sourceTest.message}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}

          {secretKey && !usesManager && (
            <div>
              <label htmlFor={`${titleId}-key`} className="block text-xs mb-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>
                {secretKey.description || secretKey.name}
              </label>
              {/* The show/hide toggle sits in the field as its suffix; the
                  group draws the focus ring for the input. */}
              <TextField
                id={`${titleId}-key`}
                ref={firstFieldRef as React.RefObject<HTMLInputElement>}
                type={showKey ? 'text' : 'password'}
                value={apiKey}
                // What is tested is what gets stored. Not `disabled`: it would lose the focus.
                readOnly={saving}
                onChange={e => setApiKey(e.target.value)}
                placeholder={provider.isConfigured ? '(key stored, enter new to replace)' : 'Enter API key'}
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
            <label htmlFor={`${titleId}-model`} className="block text-xs mb-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>Model</label>
            {/* The model choice only takes effect through setDefaultProvider,
                which runs when "Set as default provider" is checked — with it
                unchecked this select silently did nothing, so it disables and
                says why instead. */}
            <Select
              id={`${titleId}-model`}
              wrapperStyle={{ display: 'flex', width: '100%' }}
              ref={secretKey ? undefined : (firstFieldRef as React.RefObject<HTMLSelectElement>)}
              value={selectedModel}
              onChange={e => setSelectedModel(e.target.value)}
              disabled={saving || !setAsDefault || (modelsLoading && models.length === 0)}
            >
              {models.map(m => (
                <option key={m} value={m}>{unpricedModels.has(m) ? `${m} (no price yet)` : m}</option>
              ))}
            </Select>
            {provider.isConfigured && (
              <div className="mt-1.5">
                <ModelFreshness updatedAt={provider.discoveredAt} onRefreshed={() => setReloadModels(n => n + 1)} />
              </div>
            )}
            {modelsLoading && (
              <div className="text-pa-micro mt-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>
                Loading models…
              </div>
            )}
            {!modelsLoading && modelsError && (
              <div className="text-pa-micro mt-1.5 flex items-center gap-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>
                <span>Couldn't refresh the model list{models.length > 0 ? ' — showing known models' : ''}.</span>
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  type="button"
                  className="hover:underline"
                  onClick={() => setReloadModels(n => n + 1)}
                  style={{
                    '--pa-btn-fg': colors.accentText,
                    '--pa-btn-bg-hover': 'transparent',
                    '--pa-btn-pad': '0',
                    fontSize: 'inherit',
                  } as CSSProperties}
                >
                  Retry
                </Button>
              </div>
            )}
            {!modelsLoading && !modelsError && models.length === 0 && (
              <div className="text-pa-micro mt-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>
                No models available. Add a key and save to load this provider's models.
              </div>
            )}
            {!setAsDefault && (
              <div className="text-pa-micro mt-1.5" style={{ fontFamily: font.body, color: colors.textMuted }}>
                Model choice applies only when "Set as default provider" is checked below.
              </div>
            )}
          </div>

          <label className="flex items-center gap-2 text-sm" style={{ fontFamily: font.body, color: colors.textMuted }}>
            <input
              type="checkbox"
              checked={setAsDefault}
              disabled={saving}
              onChange={e => setSetAsDefault(e.target.checked)}
              className="accent-accent"
            />
            Set as default provider
          </label>

          {error && (
            <div
              className="text-xs rounded px-3 py-2"
              style={{ color: colors.danger, backgroundColor: alpha(colors.danger, 0.102), border: `1px solid ${alpha(colors.danger, 0.2)}` }}
            >
              {error}
            </div>
          )}

          {testResult && (
            <div
              className="text-xs rounded px-3 py-2"
              style={{ color: resultColor, backgroundColor: alpha(resultColor, 0.102), border: `1px solid ${alpha(resultColor, 0.2)}` }}
            >
              {testResult.text}
            </div>
          )}
        </div>

    </DetailModal>
  );
}
