/**
 * Enum label tables keyed by a SERVER value must fall back to the raw value:
 * a status or kind this build has never heard of renders as written, never as
 * a blank. Every lookup below is `(TABLE[key] ?? key)`.
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const SRC = fileURLToPath(new URL('..', import.meta.url));
const LOOKUPS: [string, string][] = [
  ['components/dashboard/cards/ProjectHealthGridCard.tsx', 'STATUS_LABEL'],
  ['components/projects/StackPanel.tsx', 'STACK_CATEGORY_LABELS'],
  ['components/projects/ProjectOverview.tsx', 'PROJECT_STATUS_LABEL'],
  ['components/settings/MessagingGatewaysSection.tsx', 'TUNNEL_LABEL'],
  ['components/grow/GrowAnalytics.tsx', 'PROVIDER_LABELS'],
  ['components/grow/AnalyticsConnectionPanel.tsx', 'PROVIDER_LABELS'],
  ['components/world/forum/places/MakerWorkshopPlace.tsx', 'STAGE_LABEL'],
  ['components/automate/RunRoster.tsx', 'KIND_LABEL'],
  ['components/automate/AutomateView.tsx', 'CATEGORY_LABELS'],
  ['components/automate/findingCategories.ts', 'CATEGORY_LABELS'],
  ['components/inbox/InboxPanel.tsx', 'DESTINATION_LABEL'],
  ['components/settings/MemoryFeedPanel.tsx', 'LOCATION_LABEL'],
  ['components/settings/SettingsView.tsx', 'KIND_LABELS'],
  ['components/automate/modelFindingLedger.ts', 'GROUP_LABEL'],
];

describe('label tables keyed by server values fall back to the raw value', () => {
  it.each(LOOKUPS)('%s: %s', (file, table) => {
    const code = readFileSync(SRC + file, 'utf8');
    const uses = [...code.matchAll(new RegExp(String.raw`(?<![\w.])${table}\[([^\]]+)\](?![\w])`, 'g'))];
    expect(uses.length, `${table} lookups`).toBeGreaterThan(0);
    for (const m of uses) {
      const after = code.slice(m.index! + m[0].length, m.index! + m[0].length + 40);
      const before = code.slice(Math.max(0, m.index! - 40), m.index!);
      const guarded = /^\s*\?\?/.test(after) || /\bin\s*$/.test(before) || /(?:&&|\?)\s*$/.test(before);
      expect(guarded, `${file}: ${m[0]} has no ?? fallback`).toBe(true);
    }
  });
});
