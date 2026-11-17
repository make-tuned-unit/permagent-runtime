import { useCallback, useEffect, useMemo, useState, type CSSProperties } from 'react';
import { FiAlertTriangle, FiCheck, FiKey, FiPlus, FiSettings, FiStar, FiTrash2 } from 'react-icons/fi';
import { api } from '../../lib/api';
import type { SecretSourcesResponse } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import type { ProviderInfo } from '../../lib/store';
import { font, radius, space, textSize, alpha } from '../../styles/tokens';
import { Tooltip } from '../common/Tooltip';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { AddCustomProviderModal } from './AddCustomProviderModal';
import { ConfigureProviderModal } from './ConfigureProviderModal';
import {
  initialProviderTab,
  partitionProviders,
  isKeyless,
  requiredSecretKeyName,
  credentialState,
  type ProviderTab,
} from './providersList';
import { findKeySource, keyStatusMessage } from './secretSource';

export function ProvidersSection() {
  const { colors } = useTheme();
  const providers = useCommandCenter(s => s.providers);
  const providersError = useCommandCenter(s => s.providersError);
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const setDefaultProvider = useCommandCenter(s => s.setDefaultProvider);
  // `config_changed` → refetch. `POST /config/set_provider` and every API-key
  // write land as config writes, so a provider connected from another surface
  // (or by the agent) shows up here without a remount.
  const configRev = useCommandCenter(s => s.configRev);
  const [configuring, setConfiguring] = useState<ProviderInfo | null>(null);
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState<string | null>(null);
  /** Which card is asking "Remove …?" in place, and what it says if that fails. */
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);
  const [removeError, setRemoveError] = useState<{ name: string; message: string } | null>(null);
  /** Which card's "Set as default" failed. The store used to swallow that
   *  error, so the button ticked and the Default badge simply never moved. */
  const [defaultError, setDefaultError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [tab, setTab] = useState<ProviderTab | null>(null);
  const [secretSources, setSecretSources] = useState<SecretSourcesResponse | undefined>();

  const { connected, ready, available } = useMemo(
    () => partitionProviders(providers),
    [providers],
  );
  const activeTab = tab ?? initialProviderTab(connected.length, ready.length);
  const visible = activeTab === 'connected' ? connected : activeTab === 'ready' ? ready : available;

  // Fetched here rather than in the modal so the card badge and the modal
  // cannot disagree about where a key comes from. Failure is silent on purpose:
  // an older daemon has no such route, and every key is then on the keychain —
  // which is exactly what an absent badge means.
  const loadSecretSources = useCallback(() => {
    api.getSecretSources()
      .then(setSecretSources)
      .catch(() => setSecretSources(undefined));
  }, []);

  useEffect(() => { loadSecretSources(); }, [loadSecretSources, configRev]);

  // loadProviders never rejects (it sets providersError internally), so `.finally`
  // is enough to end the loading state; the flag distinguishes failure from empty.
  const load = useCallback(() => {
    setLoading(true);
    Promise.resolve(loadProviders()).finally(() => setLoading(false));
  }, [loadProviders]);

  useEffect(() => { load(); }, [load, configRev]);

  // Only user-defined ("Custom") providers can be removed — built-in ones have
  // no on-disk definition to delete.
  //
  // Destructive, but recoverable with effort (re-add the definition, re-enter
  // the key), so it confirms INLINE on the card rather than in a modal — the
  // card stays on screen so what is about to go is still readable. It used to
  // be an OS dialog, which also meant a failed removal was a `console.error`
  // and a card that simply stayed put, indistinguishable from a cancel.
  const handleRemove = useCallback(async (p: ProviderInfo) => {
    setRemoving(p.name);
    setRemoveError(null);
    try {
      await api.removeCustomProvider(p.name);
      setConfirmRemove(null);
      await loadProviders();
      return true;
    } catch (e) {
      setRemoveError({
        name: p.name,
        message: e instanceof Error ? e.message : String(e),
      });
      // The catch turns the throw into the card's own alert, so `false` is what
      // keeps a refused removal from finishing with a success tick.
      return false;
    } finally {
      setRemoving(null);
    }
  }, [loadProviders]);

  const closeConfigure = useCallback((provider: ProviderInfo) => {
    const wasConfigured = provider.isConfigured;
    setConfiguring(null);
    void Promise.resolve(loadProviders()).then(() => {
      const next = useCommandCenter.getState().providers.find(p => p.name === provider.name);
      if (next?.isConfigured && !wasConfigured) setTab(!isKeyless(next) ? 'connected' : 'ready');
    });
    loadSecretSources();
  }, [loadProviders, loadSecretSources]);

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <p className="text-xs flex-1 basis-60" style={{ fontFamily: font.body, color: colors.textMuted }}>Configure LLM providers and API keys. Connected keys sit on their own tab so the catalogue does not bury them. The default provider is used for new chat sessions.</p>
        <Button
          colors={colors}
          variant="ghostOn"
          type="button"
          className="shrink-0"
          onClick={() => setAdding(true)}
          style={{
            '--pa-btn-border': alpha(colors.cyan, 0.302),
            '--pa-btn-border-hover': alpha(colors.cyan, 0.302),
            '--pa-btn-bg-hover': colors.cyanSoft,
            '--pa-btn-pad': '6px 12px',
            '--pa-btn-radius': `${radius.xs}px`,
          } as CSSProperties}
        >
          {/* `.pa-btn__label` is a plain span and Tailwind's preflight makes
              every svg `display: block`, so an icon handed straight to Button
              stacks on top of its own label. The pairing keeps its own
              inline-flex until the primitive lays its label out. */}
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
            <FiPlus size={11} /> Add custom provider
          </span>
        </Button>
      </div>

      {providers.length > 0 && (
        <div
          role="tablist"
          aria-label="API key lists"
          style={{ display: 'flex', gap: space.xxs, background: colors.bgDeeper, borderRadius: radius.md, padding: space.xxs, width: 'fit-content' }}
        >
          {([
            ['connected', 'Connected', connected.length],
            ['ready', 'Ready to use', ready.length],
            ['providers', 'Providers', available.length],
          ] as const).filter(([id, , count]) => id !== 'ready' || count > 0 || activeTab === 'ready').map(([id, label, count]) => {
            const selected = activeTab === id;
            return (
              // A `role="tab"` inside a tablist: `Button` would flatten the
              // semantics that make this a tab strip at all, so it keeps the
              // element and takes the shared interaction rules through
              // `.pa-btn` instead. Selecting a tab used to look identical to
              // not selecting it right up until the list underneath changed.
              <button
                key={id}
                type="button"
                role="tab"
                className="pa-btn"
                aria-selected={selected}
                data-testid={`providers-tab-${id}`}
                onClick={() => setTab(id)}
                style={{
                  fontSize: textSize.caption, fontFamily: font.body,
                  '--pa-btn-pad': '5px 12px',
                  '--pa-btn-radius': `${radius.sm}px`,
                  '--pa-btn-border': 'transparent',
                  '--pa-btn-border-hover': 'transparent',
                  '--pa-btn-bg': selected ? colors.cyanSoft : 'transparent',
                  '--pa-btn-bg-hover': selected ? colors.cyanSoft : colors.surfaceHi,
                  '--pa-btn-bg-active': selected ? colors.cyanGlow : colors.surface,
                  '--pa-btn-fg': selected ? colors.accentText : colors.textMuted,
                  '--pa-btn-fg-hover': selected ? colors.accentText : colors.text,
                  '--pa-btn-weight': selected ? 600 : 500,
                } as CSSProperties}
              >
                {label} ({count})
              </button>
            );
          })}
        </div>
      )}

      {providers.length === 0 && loading && (
        <div className="text-xs py-4 text-center" style={{ fontFamily: font.mono, color: colors.textMuted }}>Loading providers...</div>
      )}

      {providers.length === 0 && !loading && providersError && (
        <div className="rounded-lg p-4 text-center space-y-2" style={{ backgroundColor: colors.surface, border: `1px solid ${colors.border}` }}>
          <div className="text-xs" style={{ fontFamily: font.body, color: colors.danger }}>Couldn't load providers. Check that the daemon is running.</div>
          <Button
            colors={colors}
            variant="ghostOn"
            type="button"
            onClick={load}
            style={{
              '--pa-btn-border': alpha(colors.cyan, 0.302),
              '--pa-btn-border-hover': alpha(colors.cyan, 0.302),
              '--pa-btn-bg-hover': colors.cyanSoft,
              '--pa-btn-pad': '6px 12px',
              '--pa-btn-radius': `${radius.xs}px`,
            } as CSSProperties}
          >
            Retry
          </Button>
        </div>
      )}

      {providers.length === 0 && !loading && !providersError && (
        <div className="text-xs py-4 text-center" style={{ fontFamily: font.mono, color: colors.textMuted }}>No providers available.</div>
      )}

      <div
        role="tabpanel"
        aria-label={activeTab === 'connected' ? 'Connected providers' : activeTab === 'ready' ? 'Providers ready to use' : 'Available providers'}
      >
      {providers.length > 0 && visible.length === 0 && (
        <div className="text-xs py-4 text-center" style={{ fontFamily: font.body, color: colors.textMuted }}>
          {activeTab === 'connected'
            ? 'No keys connected yet. Open Providers and add one — it moves here.'
            : activeTab === 'ready'
              ? 'No key-free providers are set up.'
              : 'Every listed provider is already set up.'}
        </div>
      )}

      {visible.map(p => {
        // The badge names the SOURCE only when it is not the keychain — the
        // default needs no label, and labelling it would bury the one case
        // worth noticing.
        const keyName = requiredSecretKeyName(p) || (p.configKeys.find(k => k.secret)?.name ?? '');
        // No secret to store (a local runtime): "Connected" would claim a
        // handshake nobody made, so the badge says what is true.
        const keyless = isKeyless(p);
        const sourceEntry = findKeySource(secretSources?.keys, keyName);
        const credentialUnknown = !keyless && credentialState(p, sourceEntry) === 'unknown';
        const sourceProblem = keyStatusMessage(sourceEntry);
        return (
        <div
          key={p.name}
          className="rounded-lg p-4"
          style={{ backgroundColor: colors.surface, border: `1px solid ${colors.border}`, boxShadow: colors.cardShadow }}
        >
          {/* Wraps: in a narrow column (chat docked) the name and three
              badges on one unwrapping line pushed "Connected" off the card. */}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-3 min-w-0">
              <div
                className="w-8 h-8 rounded flex items-center justify-center text-xs uppercase"
                style={{ backgroundColor: colors.cyanSoft, color: colors.accentText, fontFamily: font.display, fontWeight: 700 }}
              >
                {p.displayName.slice(0, 2)}
              </div>
              <div>
                <div className="text-sm" style={{ fontFamily: font.display, fontWeight: 600, color: colors.text }}>{p.displayName}</div>
                <div className="text-[10px]" style={{ fontFamily: font.body, color: colors.textMuted }}>{p.description}</div>
              </div>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {/* Status first on every card so it sits in the same place whatever
                  other chips (source, Default) a card carries. */}
              {p.isConfigured ? (
                keyless ? (
                  <span
                    data-testid={`provider-status-${p.name}`}
                    className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded"
                    style={{ backgroundColor: alpha(colors.textMuted, 0.149), color: colors.textMuted }}
                  >
                    No key needed
                  </span>
                ) : credentialUnknown ? (
                  <span
                    data-testid={`provider-status-${p.name}`}
                    className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded"
                    style={{ backgroundColor: alpha(colors.textMuted, 0.149), color: colors.textMuted }}
                  >
                    Key saved?
                  </span>
                ) : (
                  <span
                    data-testid={`provider-status-${p.name}`}
                    className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded"
                    style={{ backgroundColor: alpha(colors.success, 0.149), color: colors.success }}
                  >
                    <FiCheck size={10} /> Connected
                  </span>
                )
              ) : (
                <span
                  data-testid={`provider-status-${p.name}`}
                  className="text-[10px] px-2 py-0.5 rounded"
                  style={{ backgroundColor: alpha(colors.textMuted, 0.149), color: colors.textMuted }}
                >
                  Not configured
                </span>
              )}
              {sourceEntry && (
                // A chip that only carries an explanation is not focusable on
                // its own, and the adoption note is explicit: give a
                // non-interactive host `tabIndex={0}` or the tip is
                // mouse-only.
                <Tooltip content={sourceProblem ?? `${keyName} is read from ${sourceEntry.label} (${sourceEntry.reference})`}>
                  <span
                    className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded"
                    tabIndex={0}
                    style={
                      sourceProblem
                        ? { backgroundColor: alpha(colors.danger, 0.149), color: colors.danger }
                        : { backgroundColor: alpha(colors.textMuted, 0.149), color: colors.textMuted }
                    }
                  >
                    {sourceProblem ? <FiAlertTriangle size={10} /> : <FiKey size={10} />} {sourceEntry.label}
                  </span>
                </Tooltip>
              )}
              {p.isDefault && (
                <span
                  className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded"
                  style={{ backgroundColor: colors.cyanSoft, color: colors.accentText }}
                >
                  <FiStar size={10} /> Default
                </span>
              )}
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2 mt-3">
            <Button
              colors={colors}
              type="button"
              onClick={() => setConfiguring(p)}
              style={{
                '--pa-btn-fg': colors.textMuted,
                '--pa-btn-fg-hover': colors.text,
                '--pa-btn-border': colors.border,
                '--pa-btn-border-hover': colors.border,
                '--pa-btn-bg-hover': colors.fillHover,
                '--pa-btn-pad': '6px 12px',
                '--pa-btn-radius': `${radius.xs}px`,
              } as CSSProperties}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
                <FiSettings size={11} /> Configure
              </span>
            </Button>
            {p.isConfigured && !p.isDefault && (
              <Button
                colors={colors}
                variant="ghostOn"
                type="button"
                onClick={async () => {
                  setDefaultError(null);
                  const ok = await setDefaultProvider(p.name, p.defaultModel);
                  if (!ok) setDefaultError(p.name);
                  return ok;
                }}
                style={{
                  '--pa-btn-border': alpha(colors.cyan, 0.302),
                  '--pa-btn-border-hover': alpha(colors.cyan, 0.302),
                  '--pa-btn-bg-hover': colors.cyanSoft,
                  '--pa-btn-pad': '6px 12px',
                  '--pa-btn-radius': `${radius.xs}px`,
                } as CSSProperties}
              >
                Set as default
              </Button>
            )}
            {p.providerType === 'Custom' && confirmRemove !== p.name && (
              // Wave A's inline two-step: this arms the confirmation on the
              // card, it does not remove anything, so there is nothing to await
              // and a tick here would claim a removal that has not happened.
              <Button
                colors={colors}
                type="button"
                className="ml-auto"
                flashSuccess={false}
                onClick={() => { setConfirmRemove(p.name); setRemoveError(null); }}
                style={{
                  '--pa-btn-fg': colors.danger,
                  '--pa-btn-border': alpha(colors.danger, 0.302),
                  '--pa-btn-border-hover': alpha(colors.danger, 0.302),
                  '--pa-btn-bg-hover': alpha(colors.danger, 0.102),
                  '--pa-btn-bg-active': alpha(colors.danger, 0.149),
                  '--pa-btn-pad': '6px 12px',
                  '--pa-btn-radius': `${radius.xs}px`,
                } as CSSProperties}
              >
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
                  <FiTrash2 size={11} /> Remove
                </span>
              </Button>
            )}
            {p.providerType === 'Custom' && confirmRemove === p.name && (
              <div className="flex items-center gap-2 ml-auto">
                <Button
                  colors={colors}
                  type="button"
                  onClick={() => { setConfirmRemove(null); setRemoveError(null); }}
                  disabled={removing === p.name}
                  style={{
                    '--pa-btn-fg': colors.textMuted,
                    '--pa-btn-fg-hover': colors.text,
                    '--pa-btn-border': colors.border,
                    '--pa-btn-border-hover': colors.border,
                    '--pa-btn-pad': '6px 12px',
                    '--pa-btn-radius': `${radius.xs}px`,
                  } as CSSProperties}
                >
                  Cancel
                </Button>
                <Button
                  colors={colors}
                  type="button"
                  onClick={() => handleRemove(p)}
                  disabled={removing === p.name}
                  style={{
                    '--pa-btn-fg': colors.danger,
                    '--pa-btn-border': alpha(colors.danger, 0.302),
                    '--pa-btn-border-hover': alpha(colors.danger, 0.302),
                    '--pa-btn-bg-hover': alpha(colors.danger, 0.102),
                    '--pa-btn-bg-active': alpha(colors.danger, 0.149),
                    '--pa-btn-pad': '6px 12px',
                    '--pa-btn-radius': `${radius.xs}px`,
                  } as CSSProperties}
                >
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
                    <FiTrash2 size={11} /> {removing === p.name ? 'Removing…' : 'Remove provider'}
                  </span>
                </Button>
              </div>
            )}
          </div>

          {/* The two-step's own sentence: what removing this actually costs,
              said on the card rather than in a dialog that covers it. */}
          {confirmRemove === p.name && (
            <div className="text-pa-micro mt-2" style={{ fontFamily: font.body, color: colors.textMuted }}>
              Remove {p.displayName}? This deletes its saved configuration — the endpoint,
              the model list and the API key entry. You can add it again later, from scratch.
            </div>
          )}
          {removeError?.name === p.name && (
            <div role="alert" className="text-pa-micro mt-2" style={{ fontFamily: font.body, color: colors.danger }}>
              Couldn't remove {p.displayName} — {removeError.message}
            </div>
          )}
          {defaultError === p.name && (
            <div role="alert" className="text-pa-micro mt-2" style={{ fontFamily: font.body, color: colors.danger }}>
              Couldn't make {p.displayName} the default — the daemon didn't take
              the change. The provider below the badge is still the one in use.
            </div>
          )}

          {/* A configured reference the daemon cannot read. Stated on the card,
              not just inside the modal, because the whole point is that the
              user learns it here instead of from an unexplained provider error
              in the middle of a chat turn. */}
          {sourceProblem && (
            <div className="text-pa-micro mt-2" style={{ fontFamily: font.body, color: colors.danger }}>
              {sourceProblem}
            </div>
          )}
        </div>
        );
      })}
      </div>

      {configuring && (
        <ConfigureProviderModal
          provider={configuring}
          secretSources={secretSources}
          onSourcesChanged={loadSecretSources}
          onClose={() => closeConfigure(configuring)}
        />
      )}

      {adding && (
        <AddCustomProviderModal
          onClose={() => { setAdding(false); loadProviders(); }}
        />
      )}
    </div>
  );
}
