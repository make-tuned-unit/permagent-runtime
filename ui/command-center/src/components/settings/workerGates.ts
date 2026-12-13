/**
 * The worker gate table, in TypeScript.
 *
 * Six workers are OFF by default; each is a plain boolean config key the daemon
 * re-reads on every tick of its loop, so a flip lands at the next tick with no
 * restart. Kept free of React so the copy and the key table are unit-testable.
 *
 * The set mirrors the Rust gate table
 * (`crates/goose/src/agents/self_knowledge/mod.rs::worker_gate`), which pins it
 * from the other side.
 *
 * There used to be a Settings → Features board built on this table: six
 * toggles, each writing one of these keys. It was a SECOND writer of keys the
 * Agents page already writes — the daemon serialises the key it reads on every
 * agent row as `gate.config_key`, and the agent's own page writes THAT — which
 * is exactly the "five places to switch an agent on" the settings surface was
 * consolidated to remove. The board is gone; the table stayed, because it is
 * the app's own record of which key gates which worker and two tests hold it
 * against the Rust side.
 *
 * The Council's seat list moved with it to `agents/agentSettings.tsx`. The
 * legacy Concierge mailbox worker is deliberately omitted from the user roster.
 *
 * The Guard went first, and for its own reason (J8/C7): `strix_enabled` arms
 * live exploit tooling, so it must have exactly ONE writable switch. Its toggle
 * left the board — and the Models pane, which used to write the key a third
 * time — before the board itself went, and `SettingsView.models.test.tsx` still
 * holds Models to neither reading nor writing it. What is true of the Guard by
 * necessity is now true of all six by construction: one key, one switch, on the
 * agent's own page.
 */

export type FeatureKey =
  | 'initiative_enabled'
  | 'playbook_enabled'
  | 'concierge_enabled'
  | 'steward_scan_enabled'
  | 'strix_enabled'
  | 'council_enabled';

export type FeatureRow = {
  key: FeatureKey;
  label: string;
  /** One honest line: what it does, and where its output lands. */
  what: string;
  /** How soon a flip takes effect. Every loop here re-reads the flag per tick. */
  effect: string;
};

/** Row order is the display order. */
export const FEATURE_ROWS: readonly FeatureRow[] = [
  {
    key: 'initiative_enabled',
    label: 'Initiative',
    what: 'Watches your activity for a terminal command you keep repeating and, once you have gone quiet, proposes automating it on the Decision Inbox. It only ever proposes.',
    effect: 'Off by default. Takes effect at the next tick (about a minute), no restart.',
  },
  {
    key: 'playbook_enabled',
    label: 'Decision Playbook',
    what: 'Periodically distills your answered decisions and draft edits into a few provenance-linked hints about how you tend to decide, and recalls them when a roadmap is planned. Hints, never rules.',
    effect: 'Off by default. Takes effect at the next tick, no restart.',
  },
  {
    key: 'concierge_enabled',
    label: 'Concierge',
    what: 'Legacy worker; not exposed as a user-configurable background agent.',
    effect: 'Off by default. Takes effect at the next tick (up to a few hours), no restart.',
  },
  {
    key: 'steward_scan_enabled',
    label: 'Steward git-health',
    what: 'Sweeps one active project per pass for repo hygiene (stale branches, unpushed work, dirty trees) and files proposals only — every cleanup is a Decision-Inbox approval.',
    effect: 'Off by default. Takes effect within about 15 minutes, no restart.',
  },
  {
    key: 'strix_enabled',
    label: 'The Guard (security sweeps)',
    what: 'Sweeps ONE of your own projects per pass — rotating, least-recently-scanned first — for exposed secrets, vulnerable dependencies, injection and access-control weaknesses, and files a security report with a fix plan as a note on that project. It reports only: it never edits code to fix what it found. Needs the external `strix` scanner and Docker, locally or on the host in `strix_docker_ssh`, and each sweep spends your API credits.',
    effect: 'Off by default. Takes effect within about 15 minutes, no restart. The switch and the sweep cadence both live on the Guard\'s own page.',
  },
  {
    key: 'council_enabled',
    label: 'The Council',
    what: 'Briefs every connected chat model on the state of your work, they debate, and a weekly report lands on Home with actions in the Decision Inbox. It spends every seated provider. Approve an action to file it as a board card.',
    effect: 'Off by default. Weekly pass prefers Sunday 22:00 local; a flip takes effect at the next hourly tick, no restart. The chat agent can also convene one on demand once this is on.',
  },
];

export const FEATURE_KEYS: readonly FeatureKey[] = FEATURE_ROWS.map(r => r.key);
