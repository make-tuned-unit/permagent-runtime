// Local visual QA only. No real credentials, daemon requests or user data.
import React from 'react';
import { createRoot } from 'react-dom/client';
import '../src/index.css';
import { HenryFollowProvider, FollowHenryBar } from '../src/components/dashboard/HenryFollow';
import { Dashboard } from '../src/components/dashboard/Dashboard';
import { DEFAULT_LAYOUT, LEGACY_MORNING_LAYOUT, LEGACY_MORNING_TEMPLATE_LAYOUT } from '../src/components/dashboard/useLayout';
import { useCommandCenter } from '../src/lib/store';
import { setTheme } from '../src/styles/tokens';

const params = new URLSearchParams(location.search);
const empty = params.get('state') === 'empty';
const busy = params.get('state') === 'busy';
const now = new Date().toISOString();
const today = new Date().toLocaleDateString('en-CA');
let layout = structuredClone(params.get('legacy') === 'daemon' ? LEGACY_MORNING_TEMPLATE_LAYOUT : params.has('legacy') ? LEGACY_MORNING_LAYOUT : DEFAULT_LAYOUT);
localStorage.setItem('permagent-daemon-token', 'synthetic-fixture-not-a-credential');
const receipt = params.has('receipt');
const showAudit = params.has('audit') || receipt || params.has('follow');
const syntheticDays = Array.from({length: 30}, (_, i) => ({
  date: new Date(Date.now() - (29 - i) * 86400000).toISOString().slice(0, 10),
  pageviews: 52 + 3 * i + (i * 17) % 57, visitors: 31 + i, events: 120 + i * 4,
}));
if (receipt) {
  localStorage.setItem('permagent-funnel-steps-fixture', '/plans,event:checkout,event:paid');
  localStorage.setItem('permagent-funnel-identity-fixture', 'session');
}
// Every fetch is handled locally, including unrecognized routes and writes.
window.fetch = async (input, init) => {
  const path = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, location.href).pathname;
  const method = init?.method ?? 'GET';
  let data: unknown;
  if (path === '/api/dashboard/layout') {
    if (method === 'PUT') layout = JSON.parse(String(init?.body));
    data = layout;
  } else if (path === '/api/dashboard') data = {
    agent: { name: 'Henry', state: 'idle', active_count: empty ? 0 : 1, summary: '' },
    stats: { sessions_today: 3, sessions_total: 12, memory_count: 20, memory_delta_today: 2 },
    in_flight: [], recent: empty ? [] : Array.from({length: busy ? 12 : 3}, (_, i) => ({ id: `session-${i}`, title: ['Plan the next release', 'Ideas for the garden', 'Review the project brief'][i % 3], name: ['Plan the next release', 'Ideas for the garden', 'Review the project brief'][i % 3], session_type: 'user', state: 'idle', ended_at: now })),
  };
  else if (path === '/api/agent/identity') data = { first_name: 'Henry', display_name: 'Henry', traits: [], tone: 'warm', opening_greeting: '' };
  else if (path === '/api/dashboard/insights') data = {
    todayFocus: { top: null, runnersUp: [] }, watcherInsight: { latest: null, isToday: false },
    overnightDigest: { finished: [], stalledNew: [], newDecisions: [], newMemories: 0, quiet: true },
    fleetKpis: { projectCount: 3, activeGoalCount: empty ? 0 : 1, stalledGoalCount: 0, pendingDecisionCount: empty ? 0 : 8, sessionsToday: 3 },
    stalledPatterns: [], projectHealthGrid: [],
  };
  else if (path === '/api/voice/follow') data = {items: showAudit ? [{
    id: 'synthetic', source: 'phone', project_id: 'fixture', project: 'Cedar', note_id: null,
    goal_id: null, browser: false, report: receipt, created: false,
    status: receipt ? 'completed' : 'running', phase: receipt ? 'Report ready' : 'Reviewing the dependency report',
  }] : []};
  else if (path === '/api/projects/fixture/analytics/first_party/funnel') data = {
    identity: 'session', steps: [{ label: '/plans', sessions: 300 }, { label: 'checkout', sessions: 145 }, { label: 'paid', sessions: 36 }],
    conversionRate: 0.12, excludedNoIdentity: 4, excludedBots: 1,
  };
  else if (path === '/api/voice/briefs') data = { briefs: showAudit ? [{
    id: 'synthetic', source: 'phone', project_id: 'fixture', site_url: 'https://example.org/', approval_id: null, goal_id: null,
    transcript: 'Audit project Cedar for security and performance',
    analytics: receipt ? { days: 30, including_bots: false, event_count: syntheticDays.reduce((sum, d) => sum + d.events, 0),
      pageviews: syntheticDays.reduce((sum, d) => sum + d.pageviews, 0), unique_visitors: 918, daily: syntheticDays,
      vitals: { truncated: false, lcp_ms: { samples: 432, p75: 1820 }, inp_ms: { samples: 393, p75: 114 }, cls: { samples: 412, p75: 0.042 } },
      top_paths: { items: [{name: '/plans', count: 816}, {name: '/checkout', count: 354}], truncated: false } } : null,
    fix_goal_ids: receipt ? ['fixture-goal'] : [],
    goals: receipt ? [{ id: 'fixture-goal', stage: 'review', verified_commit: 'ba2ac9b4'.repeat(5), guard_recheck: 'pending' }] : [],
    plan: { kind: 'guard', project: 'Cedar', create: false, analytics: true, note: null, research: null, goal: null },
    status: receipt ? 'completed' : 'running', expires_at: Date.now() / 1000 + 900,
    steps: receipt ? ['Owner approved.', 'One browser load took 684 ms including tab setup. Open to page commit · 285 ms. Page commit to finish · 399 ms.',
      'Local dependency report · 1 advisory · 1 eligible for a fix request', 'Guard · 1 new fix goal · 0 skipped · 0 failed.']
      : ['Owner approved.', 'Checking the local dependency report.'],
  }] : [] };
  else if (path === '/api/governance/spend') data = {
    runningTotalUsd: 38.75, totalTokens: 504000, sessionCount: 23,
    history: { throughUnixSeconds: Math.floor(Date.now() / 1000), hours:
      [0,0,0,1,2,0,1,3,9,2,2,4,2,2,6,3,7,12,3,4,6,4,2,3].map((calls, hour) => ({
        calls, estimatedCalls: 0, costUsd: calls * .0725, tokens: calls * (730 + hour * 76),
      })) },
    projects: [
      { label: 'Cedar', costUsd: 19.5, tokens: 280000 },
      { label: 'Coastline', costUsd: 12, tokens: 142000 },
      { label: 'Field notes', costUsd: 7.25, tokens: 82000 },
    ],
  };
  else if (path === '/api/agent/workers') data = Object.fromEntries(['Codex', 'Claude Code', 'Gemini'].map((name, i) => [
    name.toLowerCase(), { engine: 'external_cli', available: true, key: name.toLowerCase(), display_name: name,
      starts_by_hour_24h: [
        [0,0,0,0,1,0,1,2,0,0,0,0,1,0,2,1,0,1,3,0,0,0,1,1],
        [0,0,0,0,0,0,0,1,2,0,0,0,0,0,1,0,1,2,0,0,2,0,0,0],
        [0,0,0,0,0,0,1,0,0,0,0,0,0,0,1,0,0,0,0,1,0,0,0,0],
      ][i],
      quota: { source: 'permagent_dispatches', dispatches_24h: [14, 9, 3][i], status: 'ok' } },
  ]));
  else if (path === '/api/decisions') {
    if (params.get('state') === 'error') return new Response('{}', {status: 503});
    data = { items: empty ? [] : Array.from({length: 8}, (_, i) => ({ id: `fixture-decision-${i}`, kind: 'approve_review', headline: busy ? 'Review the accessibility improvements and the updated navigation across the complete project before the next release is published' : 'Review the updated project plan', detail: 'The draft is ready for your review.', created_at: now, status: 'open', payload: {}, tier: 2, goal_id: null, project_id: null })), summary: { total_pending: empty ? 0 : 8, handled_count: 3, goals_in_flight: empty ? 0 : 1, goals_needing_attention: 0, oldest_pending_at: now }, attentionGoals: [] };
  } else if (path === '/api/cards/due') data = empty ? [] : Array.from({length: busy ? 15 : 3}, (_, i) => ({id: `todo-${i}`, title: ['Review the launch checklist', 'Prepare the next design review', 'Send the updated brief'][i % 3], projectId: 'sample', projectName: 'Sample project', columnId: 'todo', columnName: 'To do', dueDate: today, assignedTo: null, updatedAt: now}));
  else if (path === '/api/goals/active') data = {count: empty ? 0 : 1, goals: empty ? [] : [{id: 'fixture-goal', title: 'Prepare the release notes', project_id: 'sample', state: 'in_progress', assigned_to: null, created_at: now, updated_at: now, auto_approve: false}]};
  else if (path === '/api/dashboard/calendar') data = {cells: params.get('calendar') === 'busy' ? [
    {label: 'Design review · navigation and accessibility', value: 'Studio', sub: 'All day'},
    {label: 'Plan the next release', value: 'Work', sub: '9:00 PM'},
    {label: 'Dinner with friends', value: 'Personal', sub: '10:00 PM'},
  ] : []};
  else if (path === '/api/dashboard/card-types') data = [];
  else if (path === '/api/dashboard/templates') data = [];
  else if (path === '/api/onboarding/status') data = {learn_next: [], totals: {used: 8, teachable: 8}};
  else if (path === '/api/brain/graph') data = {nodes: [], edges: []};
  else if (path === '/api/decisions/history') data = {items: [], nextBefore: null};
  else if (path === '/sse-token') data = {token: 'fixture'};
  else return new Response('{}', {status: 404});
  return new Response(JSON.stringify(data), {headers: {'Content-Type': 'application/json'}});
};
// No event socket may reach a daemon from the harness.
window.WebSocket = class { close() {} send() {} } as unknown as typeof WebSocket;
useCommandCenter.setState({activeWorkspaceId: 'home', activePanel: 'chat',
  workspaces: [{ id: 'home', name: 'Home', layoutJson: { type: 'panel', tool: 'dashboard', config: {} }, orderIndex: 0 } as never],
  currentModel: 'fixture-model', agentName: 'Henry', chatResolvedRoute: {provider: 'fixture', model: 'fixture', source: 'default'} as never, loadProviders: async () => {}});
setTheme(params.get('theme') === 'silver' ? 'silver' : 'dark');
const width = Number(params.get('width')) || undefined;
createRoot(document.getElementById('root')!).render(<div style={{height: '100vh', width: width ? Math.min(width, innerWidth) : '100%', margin: 'auto', display: 'flex', flexDirection: 'column', background: params.get('theme') === 'silver' ? '#edf1f7' : '#0b1020'}}><HenryFollowProvider enabled={params.has('follow')}><FollowHenryBar /><Dashboard /></HenryFollowProvider></div>);

// Opt-in rendered geometry probe for Customize → Done acceptance. This only
// observes synthetic DOM boxes; it neither clicks controls nor writes records.
if (params.has('geometry')) {
  const receipt = document.createElement('output');
  receipt.setAttribute('aria-label', 'Home geometry verification');
  receipt.style.cssText = 'position:fixed;bottom:8px;left:8px;z-index:99999;max-width:90vw;padding:8px;background:#fff;color:#111;font:12px monospace;white-space:pre-wrap;pointer-events:none';
  document.body.append(receipt);
  type Box = { id: string; x: number; y: number; width: number; height: number };
  let lastMode = '';
  let transitioned = false;
  let baseline: Box[] | null = null;
  let baselineWidth = 0;
  let timer: ReturnType<typeof setTimeout>;
  const sample = () => {
    const grid = document.querySelector<HTMLElement>('[data-testid="home-grid"]');
    const toggle = document.querySelector<HTMLElement>('[data-testid="dashboard-customize"]');
    if (!grid || !toggle || grid.querySelector('[data-presentation="focused"]')) return;
    const mode = toggle.textContent?.includes('Done') ? 'customize' : 'done';
    const outer = grid.getBoundingClientRect();
    const round = (v: number) => Math.round(v * 10) / 10;
    const boxes = [...grid.querySelectorAll<HTMLElement>('[data-testid^="dashboard-cell-"]')].map(el => {
      const b = el.getBoundingClientRect();
      return { id: el.dataset.testid!.replace('dashboard-cell-', ''), x: round(b.x - outer.x), y: round(b.y - outer.y), width: round(b.width), height: round(b.height) };
    });
    if (!boxes.length || boxes.some(b => b.width === 0)) return;
    if (!baseline || Math.abs(baselineWidth - outer.width) > 1) { baseline = boxes; baselineWidth = outer.width; lastMode = mode; transitioned = false; }
    if (mode !== lastMode) { transitioned = true; lastMode = mode; }
    const mismatches = boxes.filter((b, i) => !baseline![i] || b.id !== baseline![i].id || ['x', 'y', 'width', 'height'].some(k => Math.abs(b[k as keyof Box] as number - (baseline![i][k as keyof Box] as number)) > 1));
    receipt.textContent = `Home geometry: ${!transitioned ? 'baseline' : mismatches.length ? 'FAIL' : 'PASS'} · ${mode}\n${boxes.map(b => `${b.id}: ${b.width}×${b.height} @ ${b.x},${b.y}`).join('\n')}`;
  };
  const observer = new MutationObserver(() => { clearTimeout(timer); timer = setTimeout(sample, 150); });
  observer.observe(document.getElementById('root')!, { childList: true, attributes: true, subtree: true });
  window.addEventListener('resize', sample);
}
