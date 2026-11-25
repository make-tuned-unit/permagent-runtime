/**
 * Settings -> Agents with agent health, as the SHIPPED AgentsPanel renders it
 * over a fixture roster: one row per derived state (healthy, late, failing,
 * off, paused, never run, plus an older daemon that sends no health).
 *
 * The panel talks to the daemon through `fetch`; here `fetch` answers the two
 * agent routes from the fixture and refuses everything else, so the page
 * cannot reach a service. Ids are prefixed `agent-health-`.
 */
import { useState } from 'react';
import { useTheme } from '../src/styles/useTheme';
import { AgentsPanel } from '../src/components/settings/agents/AgentsPanel';
import { healthRoster } from '../src/components/settings/agents/agentHealthFixture';
import type { Screen } from './screens';

const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });

/** Installed when THIS screen mounts, so no other harness screen gets a patched
 *  `fetch` or a planted credential. The panel refuses to send anything from an
 *  unpaired browser; the stand-in credential is never transmitted, because
 *  `fetch` answers from the fixture and refuses everything else. */
function installFixtureDaemon(): true {
  try { localStorage.setItem('permagent-daemon-token', 'harness-fixture-credential'); } catch { /* storage blocked */ }
  const realFetch = window.fetch.bind(window);
  window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, window.location.href);
    if (url.pathname === '/api/agents/roster') return json(healthRoster(Date.now()));
    if (/^\/api\/agents\/[^/]+\/work/.test(url.pathname)) {
      return json({
        activity: { attribution: 'actor_exact_match', status: 'ok', items: [], truncated: false },
        goals: { status: 'ok', items: [], truncated: false },
        spend: { status: 'ok', items: [], truncated: false },
        scheduled_jobs: { status: 'ok', items: [], truncated: false },
      });
    }
    if (url.origin === window.location.origin && !url.pathname.startsWith('/api/')) return realFetch(input, init);
    return new Response('refused by the harness', { status: 404 });
  }) as typeof window.fetch;
  return true;
}

function Scene() {
  const { colors } = useTheme();
  useState(installFixtureDaemon);
  return (
    <div style={{ background: colors.bg, minHeight: '100vh', padding: 24, boxSizing: 'border-box' }}>
      <div style={{ maxWidth: 760, margin: '0 auto' }}>
        <AgentsPanel goto={() => {}} />
      </div>
    </div>
  );
}

export const BUILT_AGENT_HEALTH: Record<string, Screen> = {
  'agent-health-list': { name: 'Agents list with health, one row per state', render: () => <Scene /> },
};
