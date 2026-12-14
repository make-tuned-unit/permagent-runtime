// Live-containers recorder (2026-11-24): videos of the motion layer, the honest
// end states, screenshots in every theme and accessibility mode, and the idle
// proof, all on FIXTURE data against the isolated hub run.sh boots.
//
//   GLASS_SCRIPT=live.mjs run.sh <out-dir> --port N --out-dist D [--only videos|shots|idle] [--scenario a,b]
//
// Nothing here touches production code: the API answers (dashboard, insights,
// decisions, answers, evidence) are served by Playwright routes from the
// `fx` object below, and the events socket is mocked so a decision can arrive
// on cue. Never point this at the owner's hub: port 3001 is refused.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
import { execFileSync } from 'node:child_process';
import { convoBase, toolReq, toolRes } from './surfaces.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const arg = (k, d) => { const i = process.argv.indexOf(`--${k}`); return i < 0 ? d : (process.argv[i + 1]?.startsWith('--') || process.argv[i + 1] === undefined ? true : process.argv[i + 1]); };
const PORT = String(arg('port', '3077'));
const BASE = `http://127.0.0.1:${PORT}`;
if (PORT === '3001') { console.error('Refusing :3001.'); process.exit(2); }
const ROOT = arg('root', `${process.env.HOME}/Developer/.permagent-glass-scratch/root`);
const OUT = path.resolve(String(arg('out', 'live-out')));
const ONLY = arg('only', 'all');
const SCEN = arg('scenario', null);
const W = 1280, H = 800;

function loadPlaywright() {
  const cache = `${process.env.HOME}/Library/Caches/ms-playwright`;
  const installed = fs.existsSync(cache) ? fs.readdirSync(cache).filter(d => d.startsWith('webkit-')).map(d => d.slice(7)) : [];
  const candidates = [process.env.PW_CORE, path.join(here, '../../node_modules/playwright-core'), `${process.env.HOME}/Developer/.permagent-glass-scratch/pw/node_modules/playwright-core`].filter(Boolean);
  for (const dir of candidates) {
    try {
      const rev = JSON.parse(fs.readFileSync(path.join(dir, 'browsers.json'), 'utf8')).browsers.find(b => b.name === 'webkit')?.revision;
      if (rev && installed.includes(rev)) return createRequire(import.meta.url)(dir);
    } catch { /* next */ }
  }
  console.error('No playwright-core matches an installed WebKit.'); process.exit(3);
}
const { webkit } = loadPlaywright();
const token = JSON.parse(fs.readFileSync(path.join(ROOT, 'secrets/daemon_token.json'), 'utf8')).token;
const wait = (ms) => new Promise(r => setTimeout(r, ms));
const ago = (min) => new Date(Date.now() - min * 60_000).toISOString();

// ---- fixtures ------------------------------------------------------------------------------

const DECISIONS = {
  review: () => ({
    id: 'dec-offline', kind: 'approve_review', goal_id: 'goal-offline', project_id: 'proj-harbor', tier: 2,
    headline: 'Offline mode is ready for your review', detail: '', payload: {}, rank: 1, status: 'open',
    answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
    created_at: ago(190), resolved_at: null, goal_title: 'Offline mode for Harbor Notes',
    summary: 'Aria finished offline mode. Harbor Notes now opens your last notes without a connection and syncs when it is back.',
    effects: { approve: 'Marks the goal done and hands the work off.', reject: 'Sends the work back for another attempt.' },
  }),
  shell: () => ({
    id: 'dec-shell', kind: 'tool_approval', goal_id: null, project_id: null, tier: 2,
    headline: 'Allow Aria to run a shell command', detail: '',
    payload: { tool_name: 'developer__shell', arguments: { command: 'rm -rf build/cache && npm run build -- --production' } },
    rank: 2, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
    created_at: ago(42), resolved_at: null,
    summary: 'Aria wants to clear the build cache and rebuild so the export fix can be checked against a clean build. It only touches the build folder inside Harbor Notes.',
  }),
  pick: () => ({
    id: 'dec-pick', kind: 'choice', goal_id: 'goal-offline', project_id: 'proj-harbor', tier: 2,
    headline: 'Pick the export format', detail: '',
    payload: { options: [{ id: 'csv', label: 'Use CSV' }, { id: 'json', label: 'Use JSON' }], default: 'csv' },
    rank: 1, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
    created_at: ago(190), resolved_at: null, goal_title: 'Export for Harbor Notes',
    summary: 'Aria needs to know which format the export should use. CSV opens in any spreadsheet; JSON keeps nesting.',
  }),
  config: () => ({
    id: 'dec-config', kind: 'config_change_proposal', goal_id: null, project_id: null, tier: 2,
    headline: 'Change the autonomy mode', detail: '',
    payload: { key: 'GOOSE_MODE', value: 'auto', rationale: 'Aria asks to run tools without asking each time, to finish the build faster.' },
    rank: 2, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
    created_at: ago(30), resolved_at: null,
  }),
  lantern: () => ({
    id: 'dec-lantern', kind: 'approve_review', goal_id: 'goal-lantern', project_id: 'proj-lantern', tier: 2,
    headline: 'Lantern Cafe opening hours page is ready', detail: '', payload: {}, rank: 3, status: 'open',
    answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
    created_at: ago(8), resolved_at: null, goal_title: 'Opening hours page',
    summary: 'Aria built the opening hours page from the cafe notes.',
  }),
};
const EVIDENCE = {
  'proj-harbor/goal-offline': {
    commits: ['a1b2c3d Add offline cache for notes', '9f8e7d6 Sync queue when back online'], diffstat: ' 3 files changed', files_changed: 3, insertions: 212, deletions: 18,
    worker_summary: 'Added an offline cache and a sync queue. Notes written offline are kept in order and sent when the connection returns.',
    verdict: { evidence_digest: {
      version: 1, goal_id: 'goal-offline', goal_title: 'Offline mode', started_at: ago(200), finished_at: ago(195),
      checks_summary: { passed_count: 4, total_count: 4, tests_run: 412, one_line: 'All 4 automated checks passed (412 tests)' },
      verifier_summary: 'The verifier confirmed offline notes survive a restart and sync once.',
      costs: { cost_usd: 1.42, attempt_count: 1 }, checks: [], diff: { files_changed: 3, insertions: 212, deletions: 18, per_file: [] }, out_of_path_files: [],
      verifier: { status: 'pass', rationale: '', model: 'fixture' },
      independent_review: { decision: 'passed', mode: 'code', one_line: 'An independent reviewer approved the change.', reviewer: 'fixture', reviewer_family: 'x', worker_family: 'y', cross_family: true, source: 'fixture', lenses: [], checked: '', findings: [] },
    } },
  },
};

function makeFx(over = {}) {
  return { running: [], fail: false, decisions: [], digest: [], answer: 'ok', answerDelayMs: 0, answers: [], finance: null, ...over };
}
const session = (id, title, min = 7) => ({ id, title, started_at: ago(min), state: 'thinking', progress: Math.min(0.95, min / 5) });
const FINISHED = [{ id: 'f1', title: 'Weekly inbox scan', projectId: null }];

async function install(ctx, fx) {
  await ctx.route('**/api/dashboard', async route => {
    if (fx.fail) return route.abort('failed');
    const active = fx.running.length;
    return route.fulfill({ json: {
      agent: { name: 'Aria', state: active ? 'thinking' : 'idle', active_count: active, summary: '' },
      stats: { sessions_today: 3, sessions_total: 14, memory_count: 40, memory_delta_today: 0 },
      in_flight: fx.running, recent: [],
    } });
  });
  // Lane D: a fixture conversation for the open chat session, and a reply that is accepted (the answer arrives over the fake session stream).
  await ctx.route(/\/api\/sessions\/[^/?]+(\?.*)?$/, async route => {
    if (route.request().method() !== 'GET' || !fx.convo) return route.continue();
    const r = await route.fetch(); const j = await r.json();
    return route.fulfill({ response: r, json: { ...j, conversation: fx.convo, provider_name: 'fixture', model_config: { model_name: 'fixture-model' } } });
  });
  await ctx.route(/\/sessions\/[^/]+\/reply$/, route => {
    if (!fx.convo) return route.continue();
    const body = JSON.parse(route.request().postData() || '{}'); fx.rid = body.request_id;
    return route.fulfill({ json: { request_id: body.request_id } });
  });
  // The meeting recorder's readiness check, for scenarios that record.
  await ctx.route('**/api/dictation/status', route => (fx.dictation ? route.fulfill({ json: { status: 'available', reason: 'model_available', model: 'base', inference_verified: false } }) : route.continue()));
  // Finance: the board is served from fx.finance (a fixture); null means "not mocked" and the hub answers.
  await ctx.route(/\/api\/finance$/, route => (fx.finance ? route.fulfill({ json: fx.finance }) : route.continue()));
  await ctx.route('**/api/dashboard/insights', route => {
    const open = fx.decisions.filter(d => d.status === 'open');
    return route.fulfill({ json: {
      todayFocus: { top: open[0] ? { kind: 'decision', refId: open[0].id, projectId: open[0].project_id, title: open[0].headline, reason: 'the oldest decision waiting' } : null, runnersUp: [] },
      overnightDigest: { finished: fx.digest, stalledNew: [], newDecisions: [], newMemories: 0, quiet: fx.digest.length === 0 },
      fleetKpis: { projectCount: 3, activeGoalCount: 2, stalledGoalCount: 0, pendingDecisionCount: open.length, sessionsToday: 3 },
      stalledPatterns: [], projectHealthGrid: [],
    } });
  });
  await ctx.route(/\/api\/decisions(\?.*)?$/, route => {
    if (route.request().method() !== 'GET') return route.continue();
    const open = fx.decisions.filter(d => d.status === 'open');
    return route.fulfill({ json: {
      items: open, summary: { total_pending: open.length, handled_count: 0, goals_in_flight: 1, goals_needing_attention: 0, oldest_pending_at: open.at(-1)?.created_at ?? null },
      attentionGoals: [], ownerReviews: [],
    } });
  });
  await ctx.route(/\/api\/decisions\/[^/]+\/answer$/, async route => {
    const id = route.request().url().match(/decisions\/([^/]+)\/answer/)[1];
    fx.answers.push(id);
    if (fx.answerDelayMs) await wait(fx.answerDelayMs);
    const d = fx.decisions.find(x => x.id === id) ?? DECISIONS.review();
    switch (fx.answer) {
      case 'ok': case 'effect_error': {
        const resolved = { ...d, status: 'answered', answer: 'approve', resolved_at: new Date().toISOString() };
        fx.decisions = fx.decisions.filter(x => x.id !== id);
        return route.fulfill({ json: { decision: resolved, effect: fx.answer === 'ok' ? 'Handed off to the Harbor Notes branch.' : null, effectError: fx.answer === 'effect_error' ? 'Export failed: the disk is full.' : null } });
      }
      case 'reviewing': return route.fulfill({ status: 202, json: { decision: d, review: null } });
      case 'refused': return route.fulfill({ status: 422, json: { decision: d, refused: true, reason: 'That change touches a protected path, so it cannot be approved from here.' } });
      case 'conflict': return route.fulfill({ status: 409, contentType: 'text/plain', body: 'Decision already resolved (status: answered)' });
      default: return route.abort('failed');
    }
  });
  await ctx.route(/\/api\/projects\/([^/]+)\/cards\/([^/]+)$/, route => {
    const m = route.request().url().match(/projects\/([^/]+)\/cards\/([^/?]+)/);
    const ev = EVIDENCE[`${m[1]}/${m[2]}`];
    if (!ev) return route.fulfill({ status: 404, json: { error: 'not found' } });
    return route.fulfill({ json: { metadataJson: { dispatch_evidence: ev } } });
  });
}

// The events socket: a mock the scenario can push to. A real connection is never made.
async function mockEvents(page, hub) {
  await page.routeWebSocket(/\/events/, ws => { hub.sockets.push(ws); });
}
const pushEvent = (hub, type) => { for (const s of hub.sockets) try { s.send(JSON.stringify({ type, timestamp: new Date(Date.now() + 1000).toISOString(), payload: {} })); } catch { /* closed */ } };

async function installMaterial(page, theme) {
  const backdrop = theme === 'silver' ? 'bright' : 'dark';
  const img = 'data:image/jpeg;base64,' + fs.readFileSync(path.join(here, 'backdrops', `${backdrop}.jpg`)).toString('base64');
  const light = theme === 'silver';
  await page.evaluate(([img, light]) => {
    const root = document.documentElement;
    root.classList.add('native-vibrancy');
    root.style.background = 'transparent'; document.body.style.background = 'transparent';
    let el = document.getElementById('__glass_backdrop');
    if (!el) { el = document.createElement('div'); el.id = '__glass_backdrop'; document.body.prepend(el); }
    el.style.cssText = `position:fixed;inset:-80px;z-index:-1;pointer-events:none;background:url(${img}) center/cover;filter:blur(34px) saturate(1.9);`;
    let tint = document.getElementById('__glass_tint');
    if (!tint) { tint = document.createElement('div'); tint.id = '__glass_tint'; document.body.prepend(tint); }
    tint.style.cssText = `position:fixed;inset:0;z-index:-1;pointer-events:none;background:${light ? 'rgba(244,246,250,0.52)' : 'rgba(24,26,32,0.46)'};`;
  }, [img, light]);
}

const browser = await webkit.launch();
fs.mkdirSync(OUT, { recursive: true });
const manifest = { when: new Date().toISOString(), sha: process.env.GLASS_SHA || '', videos: [], shots: [], idle: null, notes: [] };

/** A fresh context + page on Home with the fixture `fx`. */
async function open({ theme = 'dark', reduceMotion = false, reduceTransparency = false, contrast = false, video = null, fx, clock = false, material = true }) {
  const t0 = Date.now();
  const ctx = await browser.newContext({
    viewport: { width: W, height: H }, deviceScaleFactor: video ? 1 : 2,
    colorScheme: theme === 'silver' ? 'light' : 'dark',
    ...(reduceMotion ? { reducedMotion: 'reduce' } : {}),
    ...(contrast ? { contrast: 'more' } : {}),
    ...(video ? { recordVideo: { dir: video, size: { width: W, height: H } } } : {}),
  });
  await ctx.addInitScript(([t, th, rm, rt]) => { try {
    localStorage.setItem('permagent-daemon-token', t); localStorage.setItem('permagent-theme', th);
    localStorage.setItem('permagent-reduce-motion', String(rm)); if (rt) localStorage.setItem('permagent-reduce-transparency', 'true');
    localStorage.removeItem('permagent.decisions.held.v1');
  } catch {} }, [token, theme, reduceMotion, reduceTransparency]);
  await install(ctx, fx);
  if (fx.convo) await ctx.addInitScript(() => {
    const Real = window.EventSource; window.__sse = [];
    class Fake { constructor(url) { this.url = url; this.readyState = 1; window.__sse.push(this); setTimeout(() => this.onopen && this.onopen({}), 30); } close() { this.readyState = 2; } addEventListener() {} removeEventListener() {} }
    window.EventSource = function (url, o) { return /\/sessions\/[^/]+\/events/.test(String(url)) ? new Fake(url) : new Real(url, o); };
    window.__pushSSE = (obj) => { for (const s of window.__sse) if (s.readyState === 1 && s.onmessage) s.onmessage({ data: JSON.stringify(obj), lastEventId: '' }); };
  });
  if (fx.mic) await ctx.addInitScript(() => {
    // A silent synthetic microphone: the recorder reaches its real "recording" state without hardware.
    Object.defineProperty(AudioContext.prototype, 'state', { get() { return 'running'; } }); AudioContext.prototype.resume = async () => {}; navigator.mediaDevices.getUserMedia = async () => { const c = new AudioContext(); const d = c.createMediaStreamDestination(); const o = c.createOscillator(); const g = c.createGain(); g.gain.value = 0; o.connect(g); g.connect(d); o.start(); return d.stream; };
  });
  const page = await ctx.newPage();
  const hub = { sockets: [] };
  page.on('pageerror', e => console.log('  pageerror:', String(e).slice(0, 160)));
  page.on('console', m => { if (m.type() === 'error') console.log('  console.error:', m.text().slice(0, 200)); });
  await mockEvents(page, hub);
  if (clock) await page.clock.install();
  await page.goto(`${BASE}/ui/`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(3500);
  for (const re of [/^Done$/, /^Close/, /^Dismiss/]) { const b = page.getByRole('button', { name: re }).first(); if (await b.isVisible().catch(() => false)) await b.click().catch(() => {}); }
  await page.getByRole('button', { name: /^Home\b/ }).first().click({ timeout: 3000 }).catch(() => {});
  if (material) await installMaterial(page, theme);
  await page.waitForTimeout(600);
  return { ctx, page, hub, readyAt: (Date.now() - t0) / 1000 };
}
// fastForward fires each due timer once: a poll lands at once instead of replaying 15 s of frames.
const poll = async (page) => { await page.clock.fastForward(15_000); await page.waitForTimeout(150); };


// ---- finance fixture -------------------------------------------------------------------------
const day = (n) => new Date(Date.now() - n * 86_400_000).toISOString().slice(0, 10);
const LINES = [
  [1, 'Fresh Market', -64.2, 'Groceries'], [2, 'Metro Transit', -3.25, 'Transport'], [3, 'Harbor Cafe', -18.5, 'Dining'], [4, 'Fresh Market', -88.1, 'Groceries'],
  [6, 'Lumen Power', -112.4, 'Utilities'], [7, 'Cinema 9', -26, 'Entertainment'], [9, 'Fresh Market', -71.9, 'Groceries'], [11, 'Metro Transit', -3.25, 'Transport'],
  [13, 'Harbor Cafe', -22.75, 'Dining'], [15, 'Fresh Market', -95, 'Groceries'], [18, 'Rent', -1450, 'Housing'], [21, 'Fresh Market', -58.3, 'Groceries'], [24, 'Metro Transit', -3.25, 'Transport'], [27, 'Harbor Cafe', -31, 'Dining'],
];
function financeBoard(extra = 0) {
  const lines = [...(extra ? [[0, 'Corner Pharmacy', -42.8, 'Health']] : []), ...LINES].map(([d, payee, amount, category]) => ({ id: `t${d}-${payee}-${amount}`, date: day(d), amount, payee, category, account: null, sourceFile: null, createdAt: day(d) }));
  const by = {};
  for (const l of lines) by[l.category] = (by[l.category] ?? 0) + -l.amount;
  const spend = Object.values(by).reduce((a, b) => a + b, 0);
  const daily = spend / 28;
  return {
    polybot: { found: false, paused: false, stale: false, credentialsReady: false }, polybotEnabled: false,
    holdings: { source: 'ledger', openCount: 0, netUnrealized: 0, netRealized: 0, netPnl: 0, trend: [], rows: [] },
    watchlist: [], notes: [], positions: [],
    picker: { reachable: false, baseUrl: 'http://127.0.0.1:8080', scanInProgress: false, paused: false, stale: false }, pickerEnabled: false,
    pickerUniverse: [], picks: [], sellSignals: [], rsiThreshold: 74, dailyPick: null,
    household: { recent: lines, forecast: { daysUsed: 28, spend90d: Math.round(spend * 100) / 100, runRate30d: Math.round(daily * 30 * 100) / 100, runRate90d: Math.round(daily * 90 * 100) / 100,
      byCategory: Object.entries(by).map(([category, amount]) => ({ category, amount: Math.round(amount * 100) / 100 })), recurring: [], method: 'trailing run-rate, not a model' } },
  };
}
const toFinance = async (page) => {
  await page.getByRole('button', { name: /^Finance\b/ }).first().click({ timeout: 4000 });
  await page.waitForTimeout(1500);
};

// ---- scenarios -------------------------------------------------------------------------------

const approveBtn = (page, headline) => page.getByRole('button', { name: new RegExp(`^(Use CSV|Accept work|Allow|Approve)[^:]*: ${headline}`) }).first();
const SCENARIOS = {
  // idle -> running -> stale -> recovered
  lifecycle: {
    fx: () => makeFx({ digest: FINISHED }), clock: true,
    run: async (page, fx) => {
      await page.waitForTimeout(1200);                         // idle
      fx.running = [session('s1', 'Research three cafe POS systems', 3)]; await poll(page); await page.waitForTimeout(1600); // running
      fx.fail = true; await poll(page); await page.waitForTimeout(2200);                                                    // stale
      fx.fail = false; await poll(page); await page.waitForTimeout(1800);                                                   // recovered
    },
  },
  // a decision arriving
  arrive: {
    fx: () => makeFx({ decisions: [DECISIONS.review()], digest: FINISHED }),
    run: async (page, fx, hub) => {
      await page.waitForTimeout(1500);
      fx.decisions = [...fx.decisions, DECISIONS.shell()]; pushEvent(hub, 'decision_created'); await page.waitForTimeout(2200);
    },
  },
  // approve, then Undo
  undo: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()] }),
    run: async (page, fx) => {
      await page.waitForTimeout(1200);
      await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(1900);
      await page.getByRole('button', { name: /^Undo$/ }).click(); await page.waitForTimeout(1500);
    },
  },
  // approve -> receipt on confirmation
  receipt: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()], answer: 'ok' }),
    run: async (page) => {
      await page.waitForTimeout(1000);
      await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(5700); await page.waitForTimeout(2200);
    },
  },
  effect_error: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()], answer: 'effect_error' }),
    run: async (page) => {
      await page.waitForTimeout(1000);
      await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(5700); await page.waitForTimeout(2200);
    },
  },
  reviewing: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()], answer: 'reviewing' }),
    run: async (page) => { await page.waitForTimeout(800); await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(5700); await page.waitForTimeout(1800); },
  },
  refused: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()], answer: 'refused' }),
    run: async (page) => { await page.waitForTimeout(800); await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(5700); await page.waitForTimeout(1800); },
  },
  conflict: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()], answer: 'conflict' }),
    run: async (page) => { await page.waitForTimeout(800); await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(5700); await page.waitForTimeout(1800); },
  },

  // the hero's decision is not repeated: the row says how many MORE are waiting
  'no-duplicate': {
    fx: () => makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell(), DECISIONS.lantern()], digest: FINISHED }),
    run: async (page) => {
      await page.waitForTimeout(1800);
      const hero = (await page.locator('[data-testid="home-hero-headline"]').first().textContent())?.trim();
      const tiles = await page.locator('[data-testid^="waiting-tile-"]').allTextContents();
      const header = (await page.locator('[data-testid="waiting-card"] h3').first().locator('xpath=..').textContent())?.replace(/\s+/g, ' ');
      const dup = tiles.some(t => hero && t.includes(hero));
      manifest.notes.push(`no-duplicate: hero="${hero}" tiles=${tiles.length} duplicate=${dup} header="${header}"`);
      console.log('  no-duplicate', JSON.stringify({ hero, tiles: tiles.length, dup, header }));
      await page.waitForTimeout(1500);
    },
  },
  // a summary opens into its evidence: the hero slab morphs into the review
  evidence: {
    fx: () => makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell()], digest: FINISHED }),
    run: async (page) => {
      await page.waitForTimeout(1500);
      await page.getByRole('button', { name: /^Review: Offline mode/ }).first().click(); await page.waitForTimeout(2200);
      await page.keyboard.press('Escape'); await page.waitForTimeout(1500);
    },
  },
  // Ask Aria about this: the chat opens with a written draft, nothing sent
  ask: {
    fx: () => makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell()], digest: FINISHED }),
    run: async (page) => {
      await page.waitForTimeout(1500);
      await page.getByTestId('ask-agent').first().click(); await page.waitForTimeout(2600);
    },
  },
  // Finance: a changed value crossfades, a new row enters once, a category opens into its lines
  finance: {
    fx: () => makeFx({ finance: financeBoard(0), digest: FINISHED }),
    run: async (page, fx) => {
      await toFinance(page); await page.waitForTimeout(1500);
      // polling proof: the same board again must start no animation at all
      await page.getByRole('button', { name: /^Refresh$/ }).first().click(); await page.waitForTimeout(500);
      const still = await page.evaluate(() => document.getAnimations().filter(a => a.playState === 'running').map(a => `${a.animationName ?? a.transitionProperty ?? a.constructor.name} on ${(a.effect?.target?.className?.toString?.() || a.effect?.target?.tagName || '').slice(0, 50)}`));
      await page.waitForTimeout(1200);
      const settled = await page.evaluate(() => document.getAnimations().filter(a => a.playState === 'running').map(a => `${a.animationName ?? a.transitionProperty ?? a.constructor.name} on ${(a.effect?.target?.className?.toString?.() || a.effect?.target?.tagName || '').slice(0, 50)} dur=${a.effect?.getTiming?.().duration}`));
      manifest.notes.push(`finance identical refresh: running at +0.5s = ${JSON.stringify(still)}; at +1.7s = ${JSON.stringify(settled)}`); console.log('  identical refresh animations:', JSON.stringify(still), 'settled:', JSON.stringify(settled));
      fx.finance = financeBoard(1);
      await page.getByRole('button', { name: /^Refresh$/ }).first().click(); await page.waitForTimeout(2200);
      await page.getByTestId('finance-category-Groceries').click(); await page.waitForTimeout(1800);
      await page.getByTestId('finance-category-Groceries').click(); await page.waitForTimeout(1500);
    },
  },
  // A tool approval is never one click: its tile offers Review only, and Review shows the whole command and the hub's security note.
  'tool-review': {
    fx: () => makeFx({ decisions: [DECISIONS.review(), { ...DECISIONS.shell(), payload: { tool_name: 'developer__shell', arguments: { command: 'rm -rf build/cache && npm run build -- --production' }, security_message: 'This command deletes files. It only touches build/cache inside Harbor Notes.' } }], digest: FINISHED }),
    run: async (page) => {
      await page.waitForTimeout(1800);
      const buttons = await page.locator('[data-testid="waiting-tile-dec-shell"] button').allTextContents();
      const inlineAllow = buttons.some(b => /^(Allow|Approve)/.test(b.trim()));
      manifest.notes.push(`tool-review: tile buttons=${JSON.stringify(buttons)} inlineAllow=${inlineAllow}`); console.log('  tool-review tile buttons:', JSON.stringify(buttons), 'inlineAllow:', inlineAllow);
      if (inlineAllow) process.exitCode = 1;
      await page.getByRole('button', { name: /^Review: Allow Aria to run a shell command/ }).first().click(); await page.waitForTimeout(2400);
      const dialog = await page.locator('[role="dialog"]').first().textContent().catch(() => '');
      const showsCommand = /rm -rf build\/cache/.test(dialog || ''); const showsNote = /deletes files/.test(dialog || '');
      manifest.notes.push(`tool-review: review shows command=${showsCommand} securityNote=${showsNote}`); console.log('  tool-review review shows command:', showsCommand, 'note:', showsNote);
      if (!showsCommand) process.exitCode = 1;
      await page.waitForTimeout(1200);
      await page.keyboard.press('Escape'); await page.waitForTimeout(1200);
    },
  },
  // A settings-change proposal is never one click: its tile offers Review only, and Review says what it would change
  'config-change': {
    fx: () => makeFx({ decisions: [DECISIONS.review(), DECISIONS.config()], digest: FINISHED }),
    run: async (page) => {
      await page.waitForTimeout(1800);
      const buttons = await page.locator('[data-testid="waiting-tile-dec-config"] button').allTextContents();
      const inline = buttons.some(b => !/^Review$/.test(b.trim()));
      manifest.notes.push(`config-change: tile buttons=${JSON.stringify(buttons)} inline=${inline}`); console.log('  config-change tile buttons:', JSON.stringify(buttons), 'inline:', inline);
      if (inline) process.exitCode = 1;
      await page.getByRole('button', { name: /^Review: Change the autonomy mode/ }).first().click(); await page.waitForTimeout(2400);
      const dialog = (await page.locator('[role="dialog"]').first().textContent().catch(() => '')) ?? '';
      console.log('  config-change review shows:', JSON.stringify(dialog.slice(0, 160)));
      await page.waitForTimeout(1200);
      await page.keyboard.press('Escape'); await page.waitForTimeout(1200);
    },
  },
  // Allow is held, then the same decision is answered elsewhere: nothing is sent, and the tile says so
  'answered-elsewhere': {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()], answer: 'ok' }),
    run: async (page, fx, hub) => {
      await page.waitForTimeout(1000);
      await approveBtn(page, 'Pick the export format').click(); await page.waitForTimeout(1600);               // held, Undo showing
      fx.decisions = fx.decisions.filter(d => d.id !== 'dec-pick'); pushEvent(hub, 'decision_resolved'); // answered on another device
      await page.waitForTimeout(2600);
      const text = (await page.locator('[data-testid="waiting-status-dec-pick"]').textContent().catch(() => '')) ?? '';
      await page.waitForTimeout(4200);                                                                  // past the 5 s hold: still nothing sent
      const ok = /Answered elsewhere/.test(text) && fx.answers.length === 0;
      manifest.notes.push(`answered-elsewhere: status="${text.trim()}" answersSent=${fx.answers.length} ok=${ok}`); console.log('  answered-elsewhere status:', JSON.stringify(text.trim()), 'answers sent:', fx.answers.length);
      if (!ok) process.exitCode = 1;
      await page.waitForTimeout(800);
    },
  },
  // the cursor light on a card
  light: {
    fx: () => makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick()] }),
    run: async (page) => {
      await page.waitForTimeout(1000);
      const box = await page.locator('[data-testid="waiting-tile-dec-pick"]').boundingBox();
      await page.mouse.move(box.x - 30, box.y + box.height / 2);
      await page.mouse.move(box.x + 30, box.y + 26, { steps: 8 });
      await page.mouse.move(box.x + box.width - 40, box.y + 30, { steps: 24 });
      await page.mouse.move(box.x + box.width / 2, box.y + box.height - 30, { steps: 18 });
      await page.waitForTimeout(700);
      await page.mouse.move(box.x + box.width + 60, box.y + 10, { steps: 6 });
      await page.waitForTimeout(700);
    },
  },
};


// ---- Lane D scenarios: chat message arrival, a tool call start -> finish ---------------------
const sse = (page, obj) => page.evaluate(o => window.__pushSSE(o), obj);
const frameMsg = (role, content, id = 'srv') => ({ type: 'Message', message: { id, role, created: Math.floor(Date.now() / 1000), content, metadata: { userVisible: true, agentVisible: true } } });
async function sendChat(page, text) {
  const launcher = page.getByRole('button', { name: /^Chat with / }).first();
  if (await launcher.isVisible().catch(() => false)) await launcher.click();
  await page.waitForTimeout(1800);
  const box = page.locator('textarea').last(); await box.click(); await box.pressSequentially(text, { delay: 18 });
  await page.waitForTimeout(300); await page.keyboard.press('Enter'); await page.waitForTimeout(500);
}
const finishTurn = async (page, fx, extra) => {
  fx.convo = [...fx.convo, { id: 'u2', role: 'user', created: Math.floor(Date.now() / 1000) - 5, content: [{ type: 'text', text: fx.sentText }], metadata: { userVisible: true, agentVisible: true } }, ...extra];
  await sse(page, { type: 'Finish', reason: 'stop' });
};
Object.assign(SCENARIOS, {
  'chat-message': {
    fx: () => makeFx({ convo: convoBase(), sentText: 'Yes, please batch the notes and show me the timing.' }),
    run: async (page, fx) => {
      await sendChat(page, fx.sentText);
      await sse(page, { type: 'ActiveRequests', request_ids: [fx.rid] });
      await page.waitForTimeout(900);
      for (const part of ['Done. ', 'I batched the serialisation in groups of 50 ', 'and the export now takes about **310 ms**.']) { await sse(page, frameMsg('assistant', [{ type: 'text', text: part }])); await page.waitForTimeout(700); }
      await finishTurn(page, fx, [{ id: 'a2', role: 'assistant', created: Math.floor(Date.now() / 1000), content: [{ type: 'text', text: 'Done. I batched the serialisation in groups of 50 and the export now takes about **310 ms**.' }], metadata: { userVisible: true, agentVisible: true } }]);
      await page.waitForTimeout(2400);
    },
  },
  // A call parked for the owner's approval says so, and is not "Running" (then the owner allows it and it finishes)
  'chat-approval': {
    fx: () => makeFx({ convo: convoBase(), sentText: 'Clear the build cache and rebuild.' }),
    run: async (page, fx) => {
      await sendChat(page, fx.sentText);
      await sse(page, { type: 'ActiveRequests', request_ids: [fx.rid] });
      await page.waitForTimeout(700);
      await sse(page, frameMsg('assistant', [toolReq('tcC', 'developer__shell', { command: 'rm -rf build/cache && npm run build' })])); await page.waitForTimeout(600);
      await sse(page, frameMsg('assistant', [{ type: 'toolConfirmationRequest', id: 'tcC', toolName: 'developer__shell', arguments: { command: 'rm -rf build/cache && npm run build' }, prompt: null }])); await page.waitForTimeout(2400);
      const card = (await page.locator('[data-testid="tool-call"]').last().textContent()) ?? ''; const state = await page.locator('[data-testid="tool-call"]').last().getAttribute('data-tool-state');
      const ok = /Approval requested/.test(card) && !/Running/.test(card) && state === 'awaiting-approval';
      manifest.notes.push(`chat-approval: card="${card.trim()}" state=${state} ok=${ok}`); console.log('  chat-approval card:', JSON.stringify(card.trim()), state);
      if (!ok) process.exitCode = 1;
      await sse(page, frameMsg('user', [toolRes('tcC', 'build ok')], 'u-res')); await page.waitForTimeout(1800);
      await sse(page, frameMsg('assistant', [{ type: 'text', text: 'Rebuilt.' }])); await page.waitForTimeout(400);
      await finishTurn(page, fx, [{ id: 'a2', role: 'assistant', created: Math.floor(Date.now() / 1000), content: [{ type: 'text', text: 'Rebuilt.' }], metadata: { userVisible: true, agentVisible: true } }]);
      await page.waitForTimeout(1500);
    },
  },
  'chat-tool': {
    fx: () => makeFx({ convo: convoBase(), sentText: 'Run the export profile again after the change.' }),
    run: async (page, fx) => {
      await sendChat(page, fx.sentText);
      await sse(page, { type: 'ActiveRequests', request_ids: [fx.rid] });
      await page.waitForTimeout(700);
      await sse(page, frameMsg('assistant', [{ type: 'text', text: 'Running the profile.' }])); await page.waitForTimeout(900);
      await sse(page, frameMsg('assistant', [toolReq('tcB', 'developer__shell', { command: 'npm run profile -- export' })])); await page.waitForTimeout(2600);   // started: running
      await sse(page, frameMsg('user', [toolRes('tcB', 'export: 312 ms\n  serialize: 88 ms\n  write: 224 ms')], 'u-res')); await page.waitForTimeout(2200); // finished
      await sse(page, frameMsg('assistant', [{ type: 'text', text: 'The export now takes 312 ms.' }])); await page.waitForTimeout(500);
      await finishTurn(page, fx, [
        { id: 'a2', role: 'assistant', created: Math.floor(Date.now() / 1000), content: [{ type: 'text', text: 'Running the profile.' }, toolReq('tcB', 'developer__shell', { command: 'npm run profile -- export' })], metadata: { userVisible: true, agentVisible: true } },
        { id: 'u3', role: 'user', created: Math.floor(Date.now() / 1000), content: [toolRes('tcB', 'export: 312 ms\n  serialize: 88 ms\n  write: 224 ms')], metadata: { userVisible: false, agentVisible: true } },
        { id: 'a3', role: 'assistant', created: Math.floor(Date.now() / 1000), content: [{ type: 'text', text: 'The export now takes 312 ms.' }], metadata: { userVisible: true, agentVisible: true } },
      ]);
      await page.waitForTimeout(2200);
    },
  },
});

async function startMeeting(page) {
  await page.getByRole('button', { name: /^Meetings\b/ }).first().click(); await page.waitForTimeout(900);
  const sel = page.getByLabel('Notes go to').first();
  await sel.selectOption({ index: 1 }).catch(async () => { await sel.selectOption({ index: 0 }).catch(() => {}); });
  await page.waitForTimeout(500);
  await page.getByTestId('meeting-start').click(); await page.waitForTimeout(500);
}
Object.assign(SCENARIOS, {
  'meeting-record': {
    fx: () => makeFx({ dictation: true, mic: true }),
    run: async (page) => {
      await page.reload({ waitUntil: 'domcontentloaded' }); await page.waitForTimeout(4000); await installMaterial(page, 'dark');
      page.on('console', m => console.log('  [console]', m.type(), m.text().slice(0, 160)));
      await startMeeting(page);               // recording starts: the rail dot settles in, the panel enters, a strip crosses its top
      await page.waitForTimeout(3600);
      console.log('  surfaces:', JSON.stringify(await page.evaluate(() => [...document.querySelectorAll('[data-surface],[role=alert]')].map(e => e.textContent.slice(0, 160)))));
      await page.getByRole('button', { name: /^End meeting/ }).first().click();   // recording stops
      await page.waitForTimeout(3200);
    },
  },
});

async function videos() {
  { const c = await browser.newContext(); const p = await c.newPage(); const vt = await p.evaluate(() => 'startViewTransition' in document); await c.close(); manifest.notes.push(`startViewTransition available in this WebKit: ${vt}`); console.log('  startViewTransition available:', vt); }
  const names = SCEN ? String(SCEN).split(',') : Object.keys(SCENARIOS);
  for (const name of names) for (const reduceMotion of [false, true]) {
    const s = SCENARIOS[name]; if (!s) continue;
    const tmp = path.join(OUT, '_video'); fs.mkdirSync(tmp, { recursive: true });
    const fx = s.fx();
    const { ctx, page, hub, readyAt } = await open({ video: tmp, fx, reduceMotion, clock: s.clock });
    try { await s.run(page, fx, hub); } catch (e) { await page.screenshot({ path: path.join(OUT, `fail-${name}.png`) }).catch(() => {}); manifest.notes.push(`${name}${reduceMotion ? ' (reduced)' : ''}: ${String(e.message).split('\n')[0]}`); console.log('  FAIL', name, String(e.message).split('\n')[0]); }
    const vp = await page.video().path();
    await ctx.close();
    const dest = path.join(OUT, 'videos', `${name}.${reduceMotion ? 'reduced' : 'normal'}.webm`);
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    // The recording starts with the page load; keep only the scenario.
    try { execFileSync('ffmpeg', ['-v', 'error', '-y', '-ss', String(Math.max(0, readyAt - 0.2).toFixed(2)), '-i', vp, '-c:v', 'libvpx', '-b:v', '1500k', '-an', dest]); fs.rmSync(vp); }
    catch (e) { fs.renameSync(vp, dest); manifest.notes.push(`${name}: not trimmed (${String(e.message).slice(0, 80)})`); }
    manifest.videos.push(path.relative(OUT, dest)); console.log('  video', dest);
  }
  fs.rmSync(path.join(OUT, '_video'), { recursive: true, force: true });
}

// ---- screenshots -----------------------------------------------------------------------------

async function shoot(page, theme, id) {
  await page.evaluate(() => document.querySelectorAll('*').forEach(e => { if (e.scrollTop > 0) e.scrollTop = 0; }));
  await page.waitForTimeout(350);
  const file = path.join(OUT, 'shots', theme, `${id}.png`);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  await page.screenshot({ path: file });
  manifest.shots.push(path.relative(OUT, file)); console.log('  shot', theme, id);
}
async function shots() {
  for (const theme of ['dark', 'aurora', 'silver']) {
    // resting: running work AND a decision; pending: an approval held; error: the follow-up failed
    let fx = makeFx({ decisions: [DECISIONS.shell(), DECISIONS.pick(), DECISIONS.lantern()], running: [session('s1', 'Research three cafe POS systems', 3)], digest: FINISHED, answer: 'effect_error' });
    let o = await open({ theme, fx });
    await shoot(o.page, theme, 'resting');
    await approveBtn(o.page, 'Pick the export format').click(); await o.page.waitForTimeout(900);
    await shoot(o.page, theme, 'pending');
    await o.page.waitForTimeout(5400); await o.page.waitForTimeout(500);
    await shoot(o.page, theme, 'error-effect');
    await o.ctx.close();
    // the hero in each of its other phases: working, stale, no longer active
    fx = makeFx({ running: [session('s1', 'Research three cafe POS systems', 3)], digest: FINISHED });
    o = await open({ theme, fx, clock: true });
    await o.page.waitForTimeout(300);
    await shoot(o.page, theme, 'hero-working');
    fx.fail = true; await poll(o.page); await o.page.waitForTimeout(600);
    await shoot(o.page, theme, 'error-stale');
    fx.fail = false; fx.running = []; await poll(o.page); await o.page.waitForTimeout(600);
    await shoot(o.page, theme, 'hero-stopped');
    await o.ctx.close();
    // opaque: Reduce Transparency
    fx = makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell()], running: [session('s1', 'Research three cafe POS systems', 3)], digest: FINISHED });
    o = await open({ theme, fx, reduceTransparency: true });
    await shoot(o.page, theme, 'opaque');
    await o.ctx.close();
  }
  // Increase Contrast for Home, and Reduce Transparency on aurora/silver covered above
  for (const theme of ['dark', 'silver']) {
    const fx = makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell()], running: [session('s1', 'Research three cafe POS systems', 3)], digest: FINISHED });
    const o = await open({ theme, fx, contrast: true });
    await shoot(o.page, theme, 'increase-contrast');
    await o.ctx.close();
  }
}


// ---- Phase 3 screenshots: Home and Finance in every theme, plus Increase Contrast ----------------
async function foldProof(page, theme) {
  const f = await page.evaluate(() => {
    const vh = window.innerHeight;
    const tiles = [...document.querySelectorAll('[data-testid^="waiting-tile-"]')];
    const actions = tiles.flatMap(t => [...t.querySelectorAll('button')].map(b => b.getBoundingClientRect()));
    const hero = document.querySelector('[data-testid="home-briefing"]')?.getBoundingClientRect();
    const rows = [...document.querySelectorAll('[data-testid="waiting-card"]')].map(e => e.getBoundingClientRect());
    return { vh, tileActionsBottomMax: actions.length ? Math.max(...actions.map(r => Math.round(r.bottom))) : null, tileActionsTopMin: actions.length ? Math.min(...actions.map(r => Math.round(r.top))) : null, heroBottom: hero ? Math.round(hero.bottom) : null, waitingTop: rows[0] ? Math.round(rows[0].top) : null, waitingBottom: rows[0] ? Math.round(rows[0].bottom) : null, tiles: tiles.length };
  });
  manifest.notes.push(`fold ${theme}: ${JSON.stringify(f)}`); console.log('  fold', theme, JSON.stringify(f));
  return f;
}
async function p3shots() {
  const variants = [['dark', false], ['aurora', false], ['silver', false], ['aurora', true]];
  for (const [theme, contrast] of variants) {
    const tag = contrast ? `${theme}-contrast` : theme;
    let fx = makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell(), DECISIONS.lantern()], running: [session('s1', 'Research three cafe POS systems', 3)], digest: FINISHED });
    let o = await open({ theme, fx, contrast });
    await o.page.waitForTimeout(900);
    await foldProof(o.page, tag);
    await shoot(o.page, tag, 'p3-home');
    await o.ctx.close();
    fx = makeFx({ finance: financeBoard(0), digest: FINISHED });
    o = await open({ theme, fx, contrast });
    await toFinance(o.page);
    await o.page.waitForTimeout(1200);
    await shoot(o.page, tag, 'p3-finance');
    await o.page.getByTestId('finance-category-Groceries').click(); await o.page.waitForTimeout(900);
    await shoot(o.page, tag, 'p3-finance-open');
    await o.ctx.close();
  }
}

// ---- idle proof ------------------------------------------------------------------------------

async function idle(anim, WINDOW_MS, view = 'home') {
  const fx = makeFx({ decisions: [DECISIONS.review(), DECISIONS.shell()], digest: FINISHED, ...(view === 'chat' ? { convo: convoBase() } : {}) });
  const ctx = await browser.newContext({ viewport: { width: W, height: H } });
  const selftest = arg('idle-selftest', false) === true;  // negative control: a deliberate rAF loop must FAIL the assertion
  await ctx.addInitScript(([t, anim, selftest]) => { try { localStorage.setItem('permagent-daemon-token', t); localStorage.setItem('permagent-theme', 'dark'); if (anim !== 'default') localStorage.setItem('permagent-idle-anim', anim); localStorage.removeItem('permagent.decisions.held.v1'); } catch {}
    const w = window; w.__idle = { raf: 0, setInterval: [], setTimeout: 0, rafAt: [], rafStacks: {}, on: false };
    const raf = w.requestAnimationFrame.bind(w); w.requestAnimationFrame = cb => { if (w.__idle.on) { w.__idle.raf++; const st = (new Error().stack || '').split('\n').slice(1, 6).map(l => l.replace(/https?:\/\/[^/]+\/ui\//, '').trim()).join(' <- '); w.__idle.rafStacks[st] = (w.__idle.rafStacks[st] || 0) + 1; } return raf(cb); };
    const si = w.setInterval.bind(w); w.setInterval = (cb, ms, ...a) => { w.__idle.setInterval.push({ ms, during: w.__idle.on, ...(w.__idle.on ? { stack: (new Error().stack || '').split('\n').slice(1, 5).map(l => l.replace(/https?:\/\/[^/]+\/ui\//, '').trim()).join(' <- ') } : {}) }); return si(cb, ms, ...a); };
    const st = w.setTimeout.bind(w); w.setTimeout = (cb, ms, ...a) => { if (w.__idle.on) w.__idle.setTimeout++; return st(cb, ms, ...a); };
    if (selftest) { const loop = () => w.requestAnimationFrame(loop); st(loop, 3000); }
  }, [token, anim, selftest]);
  await install(ctx, fx);
  const page = await ctx.newPage();
  await page.routeWebSocket(/\/events/, () => {});
  await page.goto(`${BASE}/ui/`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(5000);
  await page.getByRole('button', { name: /^Home\b/ }).first().click({ timeout: 3000 }).catch(() => {});
  if (view === 'chat') { const l = page.getByRole('button', { name: /^Chat with / }).first(); if (await l.isVisible().catch(() => false)) await l.click(); }
  if (view === 'meetings') await page.getByRole('button', { name: /^All meetings/ }).first().click();
  await page.waitForTimeout(5000); // settle: past the first-reveal stagger and every entrance
  const sample = () => page.evaluate(() => ({
    animations: document.getAnimations().map(a => ({ name: a.animationName ?? a.transitionProperty ?? a.constructor.name, target: (a.effect?.target?.className?.toString?.() || a.effect?.target?.tagName || '').slice(0, 60), state: a.playState })),
    signals: document.querySelectorAll('[data-signal]').length,
    raf: window.__idle.raf, timeouts: window.__idle.setTimeout,
  }));
  const before = await sample();
  await page.evaluate(() => { window.__idle.on = true; });
  await page.waitForTimeout(WINDOW_MS / 2);
  const mid = await sample();
  await page.waitForTimeout(WINDOW_MS / 2);
  const after = await sample();
  const stats = await page.evaluate(() => window.__idle);
  await ctx.close();
  const running = a => a.animations.filter(x => x.state === 'running');
  manifest.idle = manifest.idle ?? {};
  const idleKey = view === 'home' ? anim : `${view}:${anim}`;
  manifest.idle[idleKey] = {
    windowMs: WINDOW_MS,
    runningAnimationsBefore: running(before).length, runningAnimationsMid: running(mid).length, runningAnimationsAfter: running(after).length,
    runningAnimationDetail: running(after),
    dataSignalElements: after.signals,
    rafCallbacksInWindow: stats.raf, rafSources: stats.rafStacks,
    setIntervalCreatedInWindow: stats.setInterval.filter(x => x.during).length,
    setIntervalsInWindow: stats.setInterval.filter(x => x.during).map(x => ({ ms: x.ms, stack: x.stack })),
    setIntervalCreatedBeforeWindow: stats.setInterval.filter(x => !x.during).map(x => x.ms),
    setTimeoutCallsInWindow: stats.setTimeout,
  };
  console.log('  idle', idleKey, JSON.stringify(manifest.idle[idleKey]));
  assertIdle(idleKey, manifest.idle[idleKey], anim === 'default');
}

/**
 * The idle proof ASSERTS (it used to only measure). At default settings, after
 * settling, a whole window must show: no motion-layer rAF callback, no running
 * animation (at the start, midway or the end) and no `data-signal` element. Any failure is recorded on the manifest entry and
 * makes the run exit non-zero. The opt-in `breathing` look is measured but is
 * allowed to animate, so it is not held to the default's zero.
 */
function assertIdle(key, rec, strict) {
  const failures = [];
  // A frame request from the terminal emulator (xterm, in the TerminalManager chunk) is its own one-off
  // fit/render, not the motion layer: it is listed, not counted. Anything else counts.
  const NOT_MOTION = /TerminalManager-/;
  const motionRaf = Object.entries(rec.rafSources ?? {}).filter(([stack]) => !NOT_MOTION.test(stack));
  const motionRafCount = motionRaf.reduce((n, [, c]) => n + c, 0);
  rec.rafNotCounted = Object.fromEntries(Object.entries(rec.rafSources ?? {}).filter(([stack]) => NOT_MOTION.test(stack)));
  rec.motionRafCallbacksInWindow = motionRafCount;
  if (strict) {
    if (motionRafCount > 0) failures.push(`${motionRafCount} requestAnimationFrame callbacks in the window (${JSON.stringify(Object.fromEntries(motionRaf))})`);
    for (const k of ['runningAnimationsBefore', 'runningAnimationsMid', 'runningAnimationsAfter']) {
      if (rec[k] > 0) failures.push(`${rec[k]} running animations (${k}): ${JSON.stringify(rec.runningAnimationDetail)}`);
    }
    if (rec.dataSignalElements > 0) failures.push(`${rec.dataSignalElements} elements still carry data-signal`);
    // Intervals created inside the window are RECORDED (setIntervalsInWindow, with stacks) but not failed on:
    // the ones seen are useFreshness restarting its 30 s relative-time tick whenever a poll lands (pre-existing,
    // not the motion layer, and it animates nothing).
  }
  rec.asserted = strict;
  rec.pass = failures.length === 0;
  rec.failures = failures;
  if (failures.length) { console.error(`  IDLE FAIL ${key}:\n    - ${failures.join('\n    - ')}`); process.exitCode = 1; }
  else console.log(`  IDLE PASS ${key}${strict ? '' : ' (not asserted: opt-in look)'}`);
}

if (ONLY === 'all' || ONLY === 'videos') await videos();
if (ONLY === 'all' || ONLY === 'shots') await shots();
if (ONLY === 'all' || ONLY === 'p3shots') await p3shots();
if (ONLY === 'idleviews') { await idle('default', Number(arg('idle-ms', 60_000)), 'chat'); await idle('default', Number(arg('idle-ms', 60_000)), 'meetings'); }
if (ONLY === 'all' || ONLY === 'idle') { await idle('default', Number(arg('idle-ms', 60_000))); await idle('breathing', 15_000); }
await browser.close();
const mp = path.join(OUT, 'manifest.json');
let prev = {}; try { prev = JSON.parse(fs.readFileSync(mp, 'utf8')); } catch { /* first run */ }
fs.writeFileSync(mp, JSON.stringify({ ...prev, ...manifest, videos: [...new Set([...(prev.videos ?? []), ...manifest.videos])], shots: [...new Set([...(prev.shots ?? []), ...manifest.shots])], idle: { ...(prev.idle ?? {}), ...(manifest.idle ?? {}) }, notes: [...(prev.notes ?? []), ...manifest.notes] }, null, 1));
console.log(`done -> ${OUT}`);
