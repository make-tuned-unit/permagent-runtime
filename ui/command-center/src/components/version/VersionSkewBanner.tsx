import { useState, type CSSProperties } from 'react';
import { versionBannerState, type VersionSkew } from '../../lib/version';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { textSize } from '../../styles/tokens';

/**
 * Non-blocking banner surfaced when the desktop app and daemon versions drift.
 * Minor skew = amber advisory; major skew = red warning (likely incompatible
 * API surface). Patch/match/unknown render nothing. Dismissible per session.
 * The show/severity/message decision lives in versionBannerState (pure, tested).
 */
export function VersionSkewBanner({ skew }: { skew: VersionSkew | null }) {
  // The banner's own severity palette is fixed (it must read the same in every
  // theme); `colors` is here only to satisfy the button primitive's contract,
  // and every visible colour below still comes from `fg`.
  const { colors } = useTheme();
  const [dismissed, setDismissed] = useState(false);

  const state = versionBannerState(skew);
  if (!state || dismissed) return null;

  const major = state.severity === 'major';
  const tone = major ? colors.danger : colors.warning;
  const fg = major ? colors.danger : colors.warningText;
  const border = tone;

  return (
    <div
      role="status"
      className="flex items-center justify-between gap-3 px-3 py-1.5 text-xs font-mono"
      style={{ flexShrink: 0, background: colors.surface, boxShadow: `inset 3px 0 0 ${tone}`, color: fg, borderBottom: `1px solid ${border}` }}
    >
      <span className="truncate">{state.message}</span>
      <Button size="legacy"
        colors={colors}
        variant="bare"
        type="button"
        onClick={() => setDismissed(true)}
        className="shrink-0 opacity-70 hover:opacity-100"
        aria-label="Dismiss version notice"
        style={{
          '--pa-btn-fg': fg,
          '--pa-btn-bg-hover': 'transparent',
          '--pa-btn-pad': '0',
          fontSize: textSize.caption,
        } as CSSProperties}
      >
        ✕
      </Button>
    </div>
  );
}
