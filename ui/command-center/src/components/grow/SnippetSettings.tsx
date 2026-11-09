/**
 * The analytics snippet's version and its two per-site opt-ins.
 *
 * Snippet v3 collects device class, viewport, Core Web Vitals, JS errors and
 * engagement time for every site. Rage/dead clicks and `identify` are the
 * owner's choice per site (Grow redesign, decision 3): the daemon bakes them
 * into the snippet it serves, so a change reaches the site only when the
 * snippet (or the install brief) is re-copied and deployed. The panel says so
 * rather than implying the toggle took effect on the live site.
 */

import { useCallback, useState } from 'react';
import { space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { apiFetch } from '../../lib/api';
import { SUMMARY_CLASS, growLabel } from './growChrome';
import type { FirstPartySetup, SnippetOptionsView } from './growTypes';

type Setup = FirstPartySetup & SnippetOptionsView;
type OptionKey = 'frustrationClicks' | 'identify';

const OPTIONS: { key: OptionKey; label: string; help: string }[] = [
  {
    key: 'frustrationClicks',
    label: 'Rage and dead clicks',
    help: 'Elements people click repeatedly, or that do nothing when clicked. Named by tag and '
      + 'aria-label or data-* attribute, never by the text on the page.',
  },
  {
    key: 'identify',
    label: 'identify()',
    help: 'Lets the site attach its own hashed user id to later pageviews and events, so '
      + 'retention can be measured. Emails and phone numbers are refused.',
  },
];

export function SnippetSettings({
  colors, projectId, setup, onChanged,
}: {
  colors: ThemeColors;
  projectId: string;
  setup: Setup;
  /** The re-baked setup (new snippet and brief) after a change. */
  onChanged: (setup: Setup) => void;
}) {
  const [saving, setSaving] = useState<OptionKey | null>(null);
  const [changed, setChanged] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const toggle = useCallback((key: OptionKey, on: boolean) => {
    setSaving(key);
    setError(null);
    apiFetch<Setup>(
      `/api/projects/${encodeURIComponent(projectId)}/analytics/first_party/options`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ [key]: on }),
      },
    )
      .then((s) => {
        onChanged(s);
        setChanged(true);
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setSaving(null));
  }, [projectId, onChanged]);

  const version = setup.snippetVersion ?? null;
  return (
    <details data-testid="snippet-settings">
      <summary className={SUMMARY_CLASS} style={growLabel(colors)}>
        {version ? `Snippet v${version} · settings` : 'Snippet settings'}
      </summary>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm, marginTop: space.sm }}>
        <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
          {version
            ? `Serving snippet v${version}. It reports device class, viewport, Core Web Vitals, JS errors and time on page for every site; these two are per-site opt-ins.`
            : 'These two are per-site opt-ins.'}
        </div>
        {OPTIONS.map((o) => (
          <label
            key={o.key}
            style={{ display: 'flex', gap: space.sm, alignItems: 'flex-start', fontSize: textSize.micro, color: colors.text }}
          >
            <input
              type="checkbox"
              role="switch"
              aria-label={o.label}
              checked={!!setup[o.key]}
              disabled={saving !== null}
              onChange={(e) => toggle(o.key, e.target.checked)}
            />
            <span>
              <span style={{ fontWeight: 600 }}>{o.label}</span>
              <span style={{ color: colors.textDim }}>{` — ${o.help}`}</span>
            </span>
          </label>
        ))}
        {changed && (
          <div data-testid="snippet-settings-redeploy" style={{ fontSize: textSize.micro, color: colors.warning }}>
            Re-copy the snippet (or the install brief) and redeploy the site for this to take effect.
          </div>
        )}
        {error && (
          <div style={{ fontSize: textSize.micro, color: colors.danger }}>{error}</div>
        )}
      </div>
    </details>
  );
}
