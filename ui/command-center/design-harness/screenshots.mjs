// Screenshots of the meetings design harness, plus the two checks a reviewer
// would otherwise do by eye: how many interactive controls the surface under
// review shows, and whether any banned word is on screen.
//
//   node design-harness/screenshots.mjs [outDir]
//
// Needs the harness dev server (see vite.config.mjs). Every request that is
// not to the harness itself is refused and reported: a mockup that reaches
// for a service is a mockup that is not static.
import { chromium } from 'playwright';
import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';

const origin = `http://127.0.0.1:${process.env.HARNESS_PORT || 5317}`;
const outDir = resolve(process.argv[2] || 'design-harness/shots');
mkdirSync(outDir, { recursive: true });

const UPA = ['built-start', 'built-start-options', 'built-live', 'built-live-hint', 'built-live-docked', 'built-live-more', 'built-live-paused', 'built-live-bars', 'built-after-writing', 'built-after', 'built-after-failed', 'built-after-start-failed'];
// REAL-container scenarios (real.tsx): the shipped MeetingRecorder over a mocked recorder.
const REAL = ['rail-recording', 'rail-paused', 'err-mic-refused', 'err-no-mic', 'err-mic-busy', 'err-other-side-refused', 'err-other-side-failed', 'err-single-app', 'err-no-side', 'err-pause-resume', 'err-not-ready', 'err-draft-unwritable', 'err-unknown', 'err-nothing-said', 'hint-other-refused', 'hint-other-failed', 'recovered-slots-full', 'recovered-save-failed', 'resumed-silent'];
const PEOPLE = [
  { entity_uuid: 'e1', canonical_id: 'c1', display_name: 'Samantha Lee', role: 'Finance', company: 'Acme', email: 'sam.lee@example.com' },
  { entity_uuid: 'e2', canonical_id: 'c2', display_name: 'Sam Okoro', role: 'Procurement', company: 'Acme', email: 'sam.o@example.com' },
  { entity_uuid: 'e3', canonical_id: 'c3', display_name: 'Samir Patel', role: 'Data', company: 'Acme', email: 'samir@example.com' },
  { entity_uuid: 'e4', canonical_id: 'c4', display_name: 'Sami Haddad', role: 'Legal', company: 'Acme', email: 'sami@example.com' },
  { entity_uuid: 'e5', canonical_id: 'c5', display_name: 'Samson Clark', role: 'Ops', company: 'Acme', email: 'samson@example.com' },
  { entity_uuid: 'e6', canonical_id: 'c6', display_name: 'Sam Whitby', role: 'Sales', company: 'Acme', email: 'sam.w@example.com' },
];
const PROJECTS = [{ id: 'acme', name: 'Acme renewal', status: 'active' }, { id: 'onb', name: 'Onboarding', status: 'active' }];
const START_STEPS = [['click', '[data-testid="meetings-rail-button"]'], ['wait', 500], ['click', 'button:has-text("Options")'], ['wait', 700], ['fill', 'input[aria-label="Search people to add to this meeting"]', 'Sam'], ['wait', 900]];
const REAL_EXTRA = [
  { id: 'real-start-options', file: 'real-start-options-after-1280x800', w: 1280, h: 800, steps: START_STEPS },
  { id: 'real-start-options', file: 'real-start-options-after-1024x640', w: 1024, h: 640, steps: START_STEPS },
  { id: 'real-start', file: 'real-start-1280x800', w: 1280, h: 800, steps: [['click', '[data-testid="meetings-rail-button"]'], ['wait', 500]] },
  { id: 'real-dock', file: 'real-dock-people-1024x640', w: 1024, h: 640, steps: [['wait', 400], ['click', 'button[aria-label^="More"]'], ['wait', 300], ['click', '[role="menuitem"]:has-text("People")'], ['wait', 900]] },
];
const OPEN_OPTIONS = [['click', '[data-testid="meetings-rail-button"]'], ['wait', 500], ['click', 'button:has-text("Options")'], ['wait', 800]];
const FIX = [
  { id: 'real-dock', file: 'real-dock-people-1024x640', w: 1024, h: 640, steps: [['wait', 400], ['click', 'button[aria-label^="More"]'], ['wait', 300], ['click', '[role="menuitem"]:has-text("People")'], ['wait', 900]] },
  { id: 'real-start-options', file: 'real-start-options-after-1280x800', w: 1280, h: 800, steps: START_STEPS },
  { id: 'real-start-options', file: 'real-start-options-after-1024x640', w: 1024, h: 640, steps: START_STEPS },
  { id: 'real-start-tall', file: 'real-start-tall-1024x640', w: 1024, h: 640, steps: [...OPEN_OPTIONS, ['scrollPopover']] },
  { id: 'real-start-tall', file: 'real-start-tall-top-1024x640', w: 1024, h: 640, steps: OPEN_OPTIONS },
  { id: 'real-start-local', file: 'real-start-local-off', w: 1280, h: 800, steps: OPEN_OPTIONS, settings: { localOnly: false } },
  { id: 'real-start-local', file: 'real-start-local-on', w: 1280, h: 800, steps: OPEN_OPTIONS, settings: { localOnly: true } },
  { id: 'real-start-local', file: 'real-start-local-forced', w: 1280, h: 800, steps: OPEN_OPTIONS, settings: { localOnly: true, overriddenByEnv: true } },
  { id: 'real-start-local', file: 'real-start-local-refused', w: 1280, h: 800, steps: [...OPEN_OPTIONS, ['click', 'button[role="switch"]'], ['wait', 700]], settings: { localOnly: false }, putStatus: 403 },
  { id: 'real-hint-paused-other-refused', file: 'real-hint-paused-other-refused', w: 1280, h: 800, steps: [['wait', 500]] },
  { id: 'built-after-writing', file: 'after-writing', w: 1280, h: 800, steps: [['wait', 300]] },
];
const MORE_STEPS = [['wait', 500], ['click', 'button[aria-label^="More"]'], ['wait', 500]];
const MORE = [
  { id: 'real-rail-recording', file: 'real-live-more-floating-1280x800', w: 1280, h: 800, steps: MORE_STEPS },
  { id: 'real-rail-recording', file: 'real-live-more-floating-1024x640', w: 1024, h: 640, steps: MORE_STEPS },
  { id: 'real-dock', file: 'real-live-more-docked-1280x800', w: 1280, h: 800, steps: MORE_STEPS },
  { id: 'real-dock', file: 'real-live-more-docked-1024x640', w: 1024, h: 640, steps: MORE_STEPS },
];
// Native-recorder states (node C2b): [state id, file name]. The `real-rec-*` ones are the shipped container.
const C2B = [
  ['real-rec-live', 'live-both-tracks'], ['c2b-live-transcript', 'live-transcript'], ['real-rec-far-quiet', 'far-side-quiet'],
  ['real-rec-restarting', 'recorder-restarting'], ['real-rec-no-transcription', 'transcription-unavailable'],
  ['real-rec-no-system-audio', 'no-system-audio'], ['real-rec-paused', 'paused'], ['real-rec-stopped-by-itself', 'stopped-by-itself'], ['real-rec-starting', 'starting'], ['real-rec-meeting-lost', 'meeting-lost'], ['real-rec-paused-after-reload', 'paused-after-reload'],
  ['real-rec-after-backfill', 'after-writing-backfill'], ['c2b-after-ready-backfill', 'after-ready-backfill'],
];
const STATES = process.env.HARNESS_STATES ? process.env.HARNESS_STATES.split(',') : process.env.SET === 'more' || process.env.SET === 'fix' || process.env.SET === 'c2b' || process.env.SET === 'd1' || process.env.SET === 'rail' ? [] : process.env.SET === 'real' ? [] : process.env.SET === 'upa' ? UPA : ['start', 'start-options', 'live', 'live-hint', 'live-docked', 'after-writing', 'after', 'page', 'page-transcript', 'library', 'library-empty'];
// Call detection (node D1c): [state id, file name, selector of the surface under review (default: the first surface)].
const D1 = [
  ['d1-tab-offer', 'tab-offer-first', '[data-surface-kind="tab-strip"]'],
  ['d1-tab-offer-calendar', 'tab-offer-calendar', '[data-surface-kind="tab-strip"]'],
  ['d1-tab-declined', 'tab-declined-note', '[data-surface-kind="tab-strip"]'],
  ['d1-tab-never', 'tab-never-confirmed', '[data-surface-kind="tab-strip"]'],
  ['d1-tab-idle', 'tab-idle-bookmarks-back', '[data-bookmarks-slot]'],
  ['d1-rail-block', 'rail-block-other-tab', '[data-surface-kind="rail-block"]'],
  ['d1-rail-block-app', 'rail-block-zoom', '[data-surface-kind="rail-block"]'],
  ['d1-rail-block-declined', 'rail-block-declined-note', '[data-surface-kind="rail-block"]'],
  ['d1-rail-dot', 'rail-dot-collapsed', '[data-testid="meetings-rail-button"]'],
  ['d1-calendar-line', 'calendar-line', '[data-calendar-line]'],
  ['d1-call-over', 'call-over-hint', '[role="group"][aria-label="Meeting in progress"]'],
  ['d1-countdown', 'tab-closed-countdown', '[role="group"][aria-label="Meeting in progress"]'],
  ['d1-bound-label', 'bound-tab-label', '[role="group"][aria-label="Meeting in progress"]'],
  ['d1-start-rail', 'start-prefilled-rail', '[data-popover="popover"]'],
  ['d1-start-tab', 'start-prefilled-tab', '[data-popover="popover"]'],
  ['d1-settings', 'settings-meetings', '[data-surface="settings"]'],
];
// The rail's one Meetings control (2026-11-23): [state id, file name, steps].
const RAIL_SEL = '[data-testid="meetings-rail"]';
const MIC = '[data-testid="meetings-rail-button"]';
const RAIL = [
  ['rail-collapsed-idle', 'rail-collapsed-idle', []],
  ['rail-collapsed-live', 'rail-collapsed-live', []],
  ['rail-collapsed-paused', 'rail-collapsed-paused', []],
  ['rail-expanded-idle', 'rail-expanded-idle', []],
  ['rail-expanded-live', 'rail-expanded-live', []],
  ['rail-library-open', 'rail-library-open', []],
  ['rail-library-open-collapsed', 'rail-library-open-collapsed', []],
  ['rail-collapsed-idle', 'rail-start-from-collapsed', [['click', MIC], ['wait', 600]]],
  ['rail-expanded-idle', 'rail-start-from-expanded', [['click', MIC], ['wait', 600]]],
  ['rail-collapsed-live', 'rail-live-menu-open', [['wait', 400], ['click', 'button[aria-label^="More"]'], ['wait', 500]]],
];
const THEMES = [['dark', 'dark'], ['silver', 'light']];
// Words the spec bans from the meeting journey's copy (machinery, not meaning).
const BANNED = /\b(queued|regenerate|far side|microphone track|triage|provenance|receipt|orchestrator|chunk|daemon|sovereign|segment|capture[ds]?|pipeline|payload|entity|system audio(?! recording))\b/i;
const CONTROLS = 'button, input, textarea, select, a[href], [role="button"], [role="checkbox"], [role="link"]';

const browser = await chromium.launch({ channel: 'chrome', headless: true });
const report = [];
let failed = false;
try {
  const shots = [];
  for (const state of STATES) for (const [theme, name] of THEMES) shots.push({ state, theme, file: `${state.replace(/^built-/, '')}-${name}.png`, rt: false });
  for (const st of (process.env.HARNESS_RT || '').split(',').filter(Boolean)) for (const [theme, name] of THEMES) shots.push({ state: st, theme, file: `${st}-${name}-reduce-transparency.png`, rt: true });
  if (process.env.SET === 'more') {
    for (const x of MORE) for (const [theme, name] of THEMES) shots.push({ state: x.id, theme, file: `${x.file}-${name}.png`, rt: false, w: x.w, h: x.h, steps: x.steps });
  } else if (process.env.SET === 'fix') {
    for (const x of FIX) for (const [theme, name] of THEMES) shots.push({ state: x.id, theme, file: `${x.file}-${name}.png`, rt: false, w: x.w, h: x.h, steps: x.steps, settings: x.settings, putStatus: x.putStatus });
  } else if (process.env.SET === 'c2b') {
    for (const [state, file] of C2B) for (const [theme, name] of THEMES) shots.push({ state, theme, file: `${file}-${name}.png`, rt: false });
  } else if (process.env.SET === 'd1') {
    for (const [state, file, sel] of D1) for (const [theme, name] of THEMES) shots.push({ state, theme, file: `${file}-${name}.png`, rt: false, sel });
  } else if (process.env.SET === 'rail') {
    for (const [state, file, steps] of RAIL) for (const [theme, name] of THEMES) shots.push({ state, theme, file: `${file}-${name}.png`, rt: false, sel: RAIL_SEL, w: 1000, h: 700, steps });
  } else if (process.env.SET === 'real') {
    for (const k of REAL) for (const [theme, name] of THEMES) shots.push({ state: `real-${k}`, theme, file: `real-${k}-${name}.png`, rt: false });
    for (const x of REAL_EXTRA) for (const [theme, name] of THEMES) shots.push({ state: x.id, theme, file: `${x.file}-${name}.png`, rt: false, w: x.w, h: x.h, steps: x.steps });
  } else if (process.env.SET === 'upa') {
    shots.push({ state: 'built-live', theme: 'dark', file: 'live-dark-reduce-transparency.png', rt: true });
    shots.push({ state: 'built-live', theme: 'silver', file: 'live-light-reduce-transparency.png', rt: true });
  } else if (!process.env.HARNESS_STATES) {
    shots.push({ state: 'live', theme: 'dark', file: 'live-dark-reduce-transparency.png', rt: true });
    shots.push({ state: 'live', theme: 'silver', file: 'live-light-reduce-transparency.png', rt: true });
  }

  for (const shot of shots) {
    const page = await browser.newPage({ viewport: { width: shot.w ?? 1280, height: shot.h ?? 800 }, deviceScaleFactor: 2 });
    const errors = [];
    const refused = [];
    page.on('pageerror', e => errors.push(e.message));
    // A paired-looking browser, so the real api client sends (to the routes below, never out).
    await page.addInitScript(() => { try { localStorage.setItem('permagent-daemon-token', 'a'.repeat(64)); } catch { /* ignore */ } });
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.route('**/*', route => {
      const url = route.request().url();
      if (url.startsWith(origin + '/api/meetings/settings')) {
        if (!shot.settings) return route.fulfill({ status: 404, contentType: 'application/json', body: '{}' });
        if (route.request().method() === 'PUT') return route.fulfill({ status: shot.putStatus ?? 200, contentType: 'application/json', body: JSON.stringify({ ...shot.settings, localOnly: true }) });
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ overriddenByEnv: false, ...shot.settings }) });
      }
      if (url.startsWith(origin + '/api/browser/bookmarks')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ bookmarks: [{ url: 'https://docs.example.com/quote', title: 'Renewal quote', createdAt: '2026-11-01T00:00:00Z' }, { url: 'https://example.com/seats', title: 'Seat usage', createdAt: '2026-11-02T00:00:00Z' }] }) });
      if (url.startsWith(origin + '/api/browser/tab-sets')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ tabSets: [] }) });
      if (url.startsWith(origin + '/api/projects')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(PROJECTS) });
      if (url.startsWith(origin + '/api/people')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(PEOPLE) });
      if (url.startsWith(origin) || url.startsWith('data:')) return route.continue();
      refused.push(url.split('?')[0]);
      return route.abort();
    });
    await page.goto(`${origin}/design-harness/index.html?state=${shot.state}&theme=${shot.theme}${shot.rt ? '&rt=1' : ''}${shot.w ? `&w=${shot.w}&h=${shot.h}` : ''}`);
    const SURFACE = shot.sel ?? '[data-surface], [data-popover="popover"]';
    if (shot.steps) {
      await page.locator('[data-frame]').waitFor({ state: 'visible', timeout: 20000 });
      await page.waitForTimeout(400);
      for (const [kind, a, b] of shot.steps) {
        if (kind === 'click') await page.locator(a).first().click();
        else if (kind === 'fill') await page.locator(a).first().fill(b);
        else if (kind === 'hover') await page.locator(a).first().hover();
        else if (kind === 'focus') await page.locator(a).first().focus();
        else if (kind === 'wait') await page.waitForTimeout(a);
        else if (kind === 'scrollPopover') await page.evaluate(() => { const el = document.querySelector('[data-popover="popover"]'); if (el) el.scrollTop = el.scrollHeight; });
      }
    }
    await page.locator(SURFACE).first().waitFor({ state: 'visible', timeout: 20000 });
    await page.waitForTimeout(shot.state.startsWith('u3-') ? 1500 : shot.state.startsWith('d1-') ? 900 : 400);
    const surface = page.locator(SURFACE).first();
    const controls = await surface.locator(CONTROLS).count();
    const menuItems = await page.locator('[role="menuitem"]').count();
    const popText = (await page.locator('[data-popover]').allInnerTexts()).join(' ');
    const text = (await surface.innerText()) + ' ' + popText;
    const filled = await surface.locator('.pa-btn--primary').count();
    const banned = text.match(BANNED)?.[0] ?? null;
    // Requests the app's own modules made at import time resolve against this
    // server (and 404): anything else left the page.
    await page.locator('[data-frame]').screenshot({ path: resolve(outDir, shot.file) });
    report.push({ file: shot.file, controls, menuItems, filled, banned, errors, refused });
    if (errors.length || refused.length || banned) failed = true;
    await page.close();
  }
} finally {
  await browser.close();
}
console.log(JSON.stringify(report, null, 1));
if (failed) process.exitCode = 1;
