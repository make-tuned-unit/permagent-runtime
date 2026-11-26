// Surface catalogue for the glass screenshot harness. Each surface is
//   { id, group, how, sensitive?, run: async (page, h) => void }
// `run` starts from a reset state (Home, nothing open) and leaves the surface
// on screen; the harness screenshots afterwards. A throwing `run` is recorded
// as "skipped" in manifest.json with the reason — never silently dropped.
// Navigation is by accessible role/name only, so it survives restyling.

const sb = (page, name) => page.getByRole('button', { name: new RegExp(`^${name}\\b`) }).first();
export const go = async (page, name) => { await sb(page, name).click(); await page.waitForTimeout(1200); };
const clickName = async (page, re, opts = {}) => { await page.getByRole('button', { name: re, ...opts }).first().click(); await page.waitForTimeout(700); };
const clickText = async (page, text) => { await page.getByText(text, { exact: true }).locator('visible=true').first().click(); await page.waitForTimeout(700); };

const settings = (key, label, sensitive) => ({
  id: `settings-${key}`, group: 'Settings', how: `Sidebar Settings, then "${label}" in the Settings rail`, sensitive,
  run: async (p) => { await go(p, 'Settings'); await clickName(p, new RegExp(`^${label}`)); await p.waitForTimeout(800); },
});
const history = (label) => ({
  id: `history-${label.toLowerCase()}`, group: 'History', how: `Sidebar History, then the "${label}" segment`,
  run: async (p) => { await go(p, 'History'); await clickText(p, label); },
});
const grow = (label) => ({
  id: `grow-${label.toLowerCase()}`, group: 'Workspaces', how: `Sidebar Grow, then the "${label}" tab`,
  run: async (p) => { await go(p, 'Grow'); await clickText(p, label); await p.waitForTimeout(800); },
});

// Projects remembers its open project across visits; always start from the list.
const openHarbor = async (p) => {
  await go(p, 'Projects');
  const back = p.getByRole('button', { name: /All Projects/ }).first();
  if (await back.isVisible().catch(() => false)) { await back.click(); await p.waitForTimeout(600); }
  await clickName(p, /^Open project Harbor/); await p.waitForTimeout(1000);
};


// Lane C (local, not committed): Finance with fixture data, stubbing /api/finance.
const FIN_BOARD = () => {
  const d = (n) => { const x = new Date(Date.now() - n * 864e5); return x.toISOString().slice(0, 10); };
  const spend = [42, 18, 96, 12, 130, 55, 23, 210, 38, 64, 17, 88, 45, 120, 31, 27, 73, 56];
  const cats = ['groceries', 'dining', 'transport', 'utilities', 'subscriptions', 'health'];
  return {
    polybot: { found: false, paused: false, stale: false }, polybotEnabled: false,
    holdings: { source: 'ledger', openCount: 3, netUnrealized: 1840.5, netRealized: 420, netPnl: 2260.5,
      trend: [0, 120, 90, 260, 410, 380, 720, 1010, 960, 1400, 1720, 2260.5],
      rows: [
        { id: 'a', symbol: 'ACME', companyName: 'Acme Corp', entryDate: d(80), entryPrice: 41.2, shares: 20, source: 'ledger', last: 58.1, unrealized: 338, unrealizedPct: 41, realized: 0, rsi: 61 },
        { id: 'b', symbol: 'GLOBX', companyName: 'Globex', entryDate: d(60), entryPrice: 112.4, shares: 8, source: 'ledger', last: 140.2, unrealized: 222.4, unrealizedPct: 24.7, realized: 0, rsi: 72 },
        { id: 'c', symbol: 'INIT', companyName: 'Initech', entryDate: d(120), entryPrice: 12, shares: 100, exitDate: d(30), exitPrice: 16.2, source: 'ledger', realized: 420 },
      ] },
    watchlist: [{ id: 'w1', symbol: 'HOOLI', label: 'Hooli', quote: { symbol: 'HOOLI', price: 88.4, change: 1.2, changePercent: 1.4, currency: 'USD', marketClosed: false } }],
    notes: [], positions: [], picker: { reachable: false, baseUrl: 'http://127.0.0.1:8080', scanInProgress: false, paused: false, stale: false },
    pickerEnabled: false, pickerUniverse: [], picks: [], sellSignals: [], rsiThreshold: 74, dailyPick: null,
    household: { recent: spend.map((v, i) => ({ id: 't' + i, date: d(spend.length - i), amount: -v, payee: ['Grocer', 'Cafe', 'Transit', 'Power Co', 'Streamly'][i % 5], category: cats[i % 6], createdAt: d(0) })),
      forecast: { daysUsed: 62, spend90d: 3120, runRate30d: 1480, runRate90d: 1040, byCategory: cats.map((c, i) => ({ category: c, amount: 900 - i * 120 })), recurring: [], method: 'fixture' } },
  };
};
const finStub = (tab) => ({ id: `finance-${tab}-data`, group: 'Workspaces', how: `Finance "${tab}" with fixture board`, run: async (p) => {
  await p.route('**/api/finance', (r) => r.request().method() === 'GET' ? r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(FIN_BOARD()) }) : r.continue());
  await go(p, 'Finance'); await clickName(p, /^Refresh/); await p.waitForTimeout(900); await clickText(p, tab); await p.waitForTimeout(1500);
} });


// Lane D: a fixture conversation (fake names), served by a Playwright route for the open chat session.
const nowS = () => Math.floor(Date.now() / 1000);
const msgT = (role, text, id, ago) => ({ id, role, created: nowS() - ago, content: [{ type: 'text', text }], metadata: { userVisible: true, agentVisible: true } });
export const toolReq = (id, name, args) => ({ type: 'toolRequest', id, toolCall: { status: 'success', value: { name, arguments: args } } });
export const toolRes = (id, text) => ({ type: 'toolResponse', id, toolResult: { status: 'success', value: { content: [{ type: 'text', text }] } } });
export const convoBase = () => [
  msgT('user', 'The Harbor Notes export button feels slow. Can you find out why?', 'c1', 900),
  { ...msgT('assistant', 'I will profile the export and read the handler.', 'c2', 880), content: [
    { type: 'text', text: 'I will profile the export and read the handler.' },
    toolReq('tcA', 'developer__shell', { command: 'npm run profile -- export' }),
  ] },
  { id: 'c3', role: 'user', created: nowS() - 870, content: [toolRes('tcA', 'export: 1840 ms\n  serialize: 1610 ms\n  write: 230 ms')], metadata: { userVisible: false, agentVisible: true } },
  msgT('assistant', 'The export spends **1.6 seconds** serialising every note, one at a time.\n\n- The loop awaits each note before starting the next.\n- Batching them would bring it near 300 ms.\n\nShall I make that change?', 'c4', 860),
];
export const convoStub = async (page, convo) => {
  await page.route(/\/api\/sessions\/[^/?]+(\?.*)?$/, async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const r = await route.fetch(); const j = await r.json();
    return route.fulfill({ response: r, json: { ...j, conversation: convo, provider_name: 'fixture', model_config: { model_name: 'fixture-model' } } });
  });
};
const chatConvo = (extra) => ({ id: extra.id, group: 'Chat', how: extra.how, url: extra.url, run: async (p) => {
  await convoStub(p, convoBase());
  if (extra.url) { await p.reload({ waitUntil: 'domcontentloaded' }); await p.waitForTimeout(3500); } else { await clickName(p, /^Chat with /); }
  await p.getByText('Harbor Notes export button').first().waitFor({ timeout: 8000 }).catch(() => {});
  await p.waitForTimeout(1500);
  if (extra.after) await extra.after(p);
} });

export const SURFACES = [
  finStub('Household'), finStub('Holdings'),
  { id: 'finance-category-selected', group: 'Workspaces', how: 'Finance Household with fixture board, the first category chip selected', run: async (p) => {
      await p.route('**/api/finance', (r) => r.request().method() === 'GET' ? r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(FIN_BOARD()) }) : r.continue());
      await go(p, 'Finance'); await clickName(p, /^Refresh/); await p.waitForTimeout(900); await clickText(p, 'Household'); await p.waitForTimeout(1500);
      await p.getByTestId('finance-category-groceries').click(); await p.waitForTimeout(1200);
  } },
  // Boot / first run
  { id: 'boot-unpaired', group: 'Boot', how: 'Open /ui/ in a browser with no stored token (phone / remote pairing page)', mode: 'unpaired', run: async () => {} },
  { id: 'wizard-welcome', group: 'Boot', how: 'First run: /config/startup lacks wizard_complete (harness stubs the response)', mode: 'wizard', run: async () => {} },
  { id: 'wizard-step-2', group: 'Boot', how: 'Wizard, "Get started" then step 2', mode: 'wizard', run: async (p) => { await clickName(p, /Get started/); } },

  // Workspaces (sidebar rows)
  { id: 'home', group: 'Workspaces', how: 'Sidebar Home (default landing)', run: async () => {} },
  { id: 'home-layouts', group: 'Home overlays', how: 'Home header, "Layouts" popover', run: async (p) => { await clickName(p, /^Layouts/); } },
  { id: 'home-overflow-menu', group: 'Home overlays', how: 'Home header, the three-dot overflow menu', run: async (p) => { await p.locator('[aria-label*="More"], [aria-label*="more"], [aria-haspopup="menu"]').first().click(); await p.waitForTimeout(600); } },
  { id: 'home-customize', group: 'Home overlays', how: 'Home header, "Customize" (edit mode + add-card picker)', run: async (p) => { await clickName(p, /^Customize/); } },
  { id: 'home-empty', group: 'Home states', url: '?glass=home-empty', how: 'Home on a brand-new install (the harness answers /api/dashboard, insights and decisions as empty)', run: async (p) => {
      const json = (j) => (r) => r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(j) });
      await p.route('**/api/dashboard', json({ agent: { name: 'Aria', state: 'idle', active_count: 0, summary: '' }, stats: { sessions_today: 0, sessions_total: 0, memory_count: 0, memory_delta_today: 0 }, in_flight: [], recent: [] }));
      await p.route('**/api/dashboard/insights', json({ todayFocus: { top: null, runnersUp: [] }, overnightDigest: { finished: [], stalledNew: [], newDecisions: [], newMemories: 0, quiet: true }, fleetKpis: { projectCount: 0, activeGoalCount: 0, stalledGoalCount: 0, pendingDecisionCount: 0, sessionsToday: 0 }, stalledPatterns: [], projectHealthGrid: [] }));
      await p.route('**/api/decisions*', json({ decisions: [], total_pending: 0, handled_count: 0, goals_needing_attention: 0, goals_in_flight: 0, oldest_pending_at: null, attention_goals: [] }));
      await p.route('**/api/goals/active', json({ count: 0, goals: [] }));
      await p.reload({ waitUntil: 'domcontentloaded' }); await p.waitForTimeout(4500);
    } },
  { id: 'home-decision-inbox', group: 'Home overlays', how: 'Home, "Review all" on Waiting for you (decision inbox)', run: async (p) => { await clickName(p, /Open the decision inbox/); await p.waitForTimeout(900); } },
  { id: 'goal-detail-modal', group: 'Modals', how: 'Home, open an active goal (GoalDetailModal)', run: async (p) => { await p.getByText('Ship the offline mode for Harbor Notes').first().click(); await p.waitForTimeout(1200); } },
  { id: 'projects', group: 'Workspaces', how: 'Sidebar Projects', run: async (p) => { await go(p, 'Projects'); const back = p.getByRole('button', { name: /All Projects/ }).first(); if (await back.isVisible().catch(() => false)) { await back.click(); await p.waitForTimeout(600); } } },
  { id: 'project-overview', group: 'Workspaces', how: 'Projects, open a project card (Overview tab)', run: async (p) => { await openHarbor(p); } },
  { id: 'project-details', group: 'Workspaces', how: 'Project, "Details" tab', run: async (p) => { await openHarbor(p); await clickText(p, 'Details'); await p.waitForTimeout(800); } },
  { id: 'project-kanban', group: 'Workspaces', how: 'Project, "Kanban" tab', run: async (p) => { await openHarbor(p); await clickText(p, 'Kanban'); await p.waitForTimeout(1200); } },
  { id: 'card-detail-modal', group: 'Modals', how: 'Project Kanban, click a card (CardDetailModal)', run: async (p) => { await openHarbor(p); await clickText(p, 'Kanban'); await p.waitForTimeout(1000); await clickName(p, /^Open card /); await p.waitForTimeout(900); } },
  { id: 'projects-table', group: 'Workspaces', how: '(persists the layout, so keep it after the other project surfaces) Projects, "Table" layout', run: async (p) => { await go(p, 'Projects'); const back = p.getByRole('button', { name: /All Projects/ }).first(); if (await back.isVisible().catch(() => false)) { await back.click(); await p.waitForTimeout(600); } await p.getByText('Table', { exact: true }).locator('visible=true').first().click(); await p.waitForTimeout(1400); } },
  { id: 'people', group: 'Workspaces', how: 'Sidebar People', run: async (p) => { await go(p, 'People'); await p.waitForTimeout(1200); } },
  { id: 'people-list', group: 'Workspaces', how: 'People, "List" segment (directory)', run: async (p) => { await go(p, 'People'); await clickText(p, 'List'); await p.waitForTimeout(800); } },
  { id: 'person-detail-modal', group: 'Modals', how: 'People, List, click a person (PersonDetailModal)', run: async (p) => { await go(p, 'People'); await clickText(p, 'List'); await p.waitForTimeout(800); await p.getByText('Mira Okafor').first().click(); await p.waitForTimeout(1200); } },
  { id: 'build', group: 'Workspaces', how: 'Sidebar Build', run: async (p) => { await go(p, 'Build'); } },
  { id: 'grow-scrolled', group: 'Workspaces', how: 'Grow, Analytics, panel scrolled to the bottom (content must clip at the header, not pass under it)', run: async (p) => { await go(p, 'Grow'); await clickText(p, 'Analytics'); await p.waitForTimeout(800); await p.locator('[role="tabpanel"]').first().evaluate((e) => { e.style.minHeight = '0'; const f = document.createElement('div'); f.style.height = '1200px'; e.appendChild(f); e.scrollTop = 400; }); await p.waitForTimeout(400); } },
  grow('Actions'), grow('Results'), grow('Strategy'), grow('Calendar'), grow('Analytics'),
  { id: 'finance-household', group: 'Workspaces', how: 'Sidebar Finance, "Household" tab', run: async (p) => { await go(p, 'Finance'); await clickText(p, 'Household'); } },
  { id: 'finance-holdings', group: 'Workspaces', how: 'Finance, "Holdings" tab', run: async (p) => { await go(p, 'Finance'); await clickText(p, 'Holdings'); } },
  { id: 'finance-research', group: 'Workspaces', how: 'Finance, "Research" tab', run: async (p) => { await go(p, 'Finance'); await clickText(p, 'Research'); } },
  { id: 'automate-automations', group: 'Workspaces', how: 'Sidebar Automate, "Automations" tab', run: async (p) => { await go(p, 'Automate'); await clickText(p, 'Automations'); } },
  { id: 'automate-activity', group: 'Workspaces', how: 'Automate, "Activity" tab', run: async (p) => { await go(p, 'Automate'); await clickText(p, 'Activity'); } },
  { id: 'automate-skills', group: 'Workspaces', how: 'Automate, "Skills" tab', run: async (p) => { await go(p, 'Automate'); await clickText(p, 'Skills'); } },
  { id: 'world', group: 'Workspaces', how: 'Sidebar World (Solar Forum, WebGL; may render software-only)', run: async (p) => { await go(p, 'World'); await p.waitForTimeout(3500); } },
  { id: 'brain', group: 'Workspaces', how: 'Sidebar Brain', run: async (p) => { await go(p, 'Brain'); await p.waitForTimeout(1500); } },
  { id: 'meeting-start-popover', group: 'Overlays', how: 'Sidebar Meetings row (MeetingStartPopover: pick project, Start)', run: async (p) => { await clickName(p, /^Meetings/); await p.waitForTimeout(900); } },
  { id: 'meetings-library', group: 'Overlays', how: 'Sidebar, the list icon beside the Meetings row ("All meetings", activePanel=meetings)', run: async (p) => { await clickName(p, /^All meetings/); await p.waitForTimeout(1400); } },
  { id: 'meeting-page', group: 'Overlays', how: 'All meetings, open a meeting row (MeetingPage)', run: async (p) => { await clickName(p, /^All meetings/); await p.waitForTimeout(1000); await p.getByText('Weekly product sync').first().click(); await p.waitForTimeout(1500); } },
  history('Sessions'), history('Downloads'), history('Activity'), history('Spend'),
  { id: 'notifications-tray', group: 'Overlays', how: 'Sidebar Notifications (tray)', run: async (p) => { await go(p, 'Notifications'); } },

  // Settings
  settings('preferences', 'Preferences'), settings('agent', 'Persona'), settings('agents', 'Agents'),
  settings('memory', 'Memory'), settings('autonomy', 'Autonomy'), settings('tools', 'Tools'),
  settings('models', 'Models'), settings('keys', 'API keys', true), settings('devices', 'Devices', true),
  settings('services', 'Services'), settings('appearance', 'Appearance'), settings('shortcuts', 'Shortcuts'),
  settings('privacy', 'Privacy', true),

  // Chat
  { id: 'chat-launcher', group: 'Chat', how: 'Floating "Chat with <agent>" button, bottom right (visible on Home)', run: async () => {} },
  { id: 'chat-dock-open', group: 'Chat', how: 'Click "Chat with <agent>" (ChatDock opens at the right)', run: async (p) => { await clickName(p, /^Chat with /); await p.waitForTimeout(1500); } },
  { id: 'chat-dock-session-picker', group: 'Chat', how: 'Chat dock, session picker', run: async (p) => { await clickName(p, /^Chat with /); await p.waitForTimeout(1200); await p.locator('[aria-label*="session" i], [aria-label*="history" i]').first().click(); await p.waitForTimeout(800); } },
  chatConvo({ id: 'chat-conversation', how: 'Chat dock with a conversation: user turn, a finished tool call, an agent reply (fixture session via route)' }),
  chatConvo({ id: 'chat-tool-open', how: 'Chat dock, the finished tool call opened', after: async (p) => { await p.getByRole('button', { name: /Run a command|Shell|command/i }).first().click().catch(() => {}); await p.waitForTimeout(700); } }),
  chatConvo({ id: 'chat-window-conversation', how: 'Detached chat window with the fixture conversation', url: '?view=chat' }),
  { id: 'chat-window', group: 'Chat', how: 'Detached chat window: /ui/?view=chat', url: '?view=chat', run: async (p) => { await p.waitForTimeout(1500); } },
  { id: 'pane-window', group: 'Chat', how: 'Detached pane window: /ui/?view=pane (no pane payload; shows its empty state)', url: '?view=pane', run: async (p) => { await p.waitForTimeout(1200); } },
  // Last: it leaves a meeting recording in the page, so nothing may be shot after it.
  { id: 'meeting-live', group: 'Overlays', how: 'Start a meeting (silent synthetic microphone, transcription readiness stubbed): the live panel floating, rail showing Recording', run: async (p) => {
      await p.route('**/api/dictation/status', (r) => r.fulfill({ json: { status: 'available', reason: 'model_available', model: 'base', inference_verified: false } }));
      await p.addInitScript(() => { Object.defineProperty(AudioContext.prototype, 'state', { get() { return 'running'; } }); AudioContext.prototype.resume = async () => {}; navigator.mediaDevices.getUserMedia = async () => { const c = new AudioContext(); const d = c.createMediaStreamDestination(); const o = c.createOscillator(); const g = c.createGain(); g.gain.value = 0; o.connect(g); g.connect(d); o.start(); return d.stream; }; });
      await p.reload({ waitUntil: 'domcontentloaded' }); await p.waitForTimeout(4000);
      await clickName(p, /^Meetings/); await p.waitForTimeout(700);
      const sel = p.getByLabel('Notes go to').first(); await sel.selectOption({ index: 1 }).catch(() => {});
      await p.getByTestId('meeting-start').click(); await p.waitForTimeout(3500);
  } },
];

export const KNOWN_UNCAPTURED = [
  'Terminal / Browser (Lane D): the Build surface shows their real chrome (tab strips, address bar, status bar) with the native webview/PTY areas in their "Desktop App Required" state.',
  'Toast stack and the activePanel=skills overlay: only reachable through the zustand store / agent events, which the bundle does not expose to the page.',
  'Terminal and Browser panes (terminal/, browser/): native Tauri webviews / PTY, not renderable in a browser.',
  'Call-offer rail and meeting recorder popovers (voice/): need native call detection / microphone.',
  'Provider modals (ConfigureProviderModal, AddCustomProviderModal): reachable from Settings > Models with provider rows; not scripted.',
  'World sub-places (PlacePanel, WorldAppearance, PickerHUD): WebGL; only the World entry view is captured.',
];
