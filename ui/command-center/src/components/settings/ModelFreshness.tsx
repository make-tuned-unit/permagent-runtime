import { useState, type CSSProperties } from 'react';
import { api } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { font, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

/** "updated 3 h ago" from an RFC 3339 timestamp; null when it cannot be read. */
export function relativeUpdated(iso: string | null | undefined, now: number = Date.now()): string | null {
  if (!iso) return null;
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return null;
  const minutes = Math.max(0, Math.round((now - then) / 60_000));
  if (minutes < 1) return 'updated just now';
  if (minutes < 60) return `updated ${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `updated ${hours} h ago`;
  return `updated ${Math.round(hours / 24)} d ago`;
}

/**
 * The one "when was this model list last fetched, and fetch it again" note.
 * The list itself lives in the provider's stored inventory (see
 * `ProviderInfo.discoveredModels`); this only reports its age and asks the
 * daemon to refresh it.
 */
export function ModelFreshness({ updatedAt, onRefreshed }: { updatedAt?: string | null; onRefreshed?: () => void }) {
  const { colors } = useTheme();
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);

  const refresh = async () => {
    setBusy(true);
    setNote(null);
    try {
      const result = await api.refreshProviderModels();
      if (!result.available) {
        setNote('Refresh is not available yet.');
      } else {
        await loadProviders();
        onRefreshed?.();
      }
    } catch {
      setNote("Couldn't refresh the model list.");
    } finally {
      setBusy(false);
    }
  };

  const age = relativeUpdated(updatedAt);
  return <span
    className="flex items-center gap-1.5"
    data-testid="model-freshness"
    style={{ fontFamily: font.body, fontSize: textSize.micro, color: colors.textMuted }}
  >
    <span>{note ?? age ?? 'not fetched yet'}</span>
    <Button size="legacy"
      colors={colors}
      variant="bare"
      type="button"
      className="hover:underline"
      disabled={busy}
      onClick={() => { void refresh(); }}
      style={{
        '--pa-btn-fg': colors.accentText,
        '--pa-btn-bg-hover': 'transparent',
        '--pa-btn-pad': '0',
        fontSize: 'inherit',
      } as CSSProperties}
    >
      {busy ? 'Refreshing…' : 'Refresh'}
    </Button>
  </span>;
}
