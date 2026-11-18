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

const origin = 'http://127.0.0.1:5317';
const outDir = resolve(process.argv[2] || 'design-harness/shots');
mkdirSync(outDir, { recursive: true });

const UPA = ['built-start', 'built-start-options', 'built-live', 'built-live-hint', 'built-live-docked', 'built-live-more', 'built-live-paused', 'built-live-bars', 'built-after-writing', 'built-after', 'built-after-failed', 'built-after-start-failed'];
const STATES = process.env.SET === 'upa' ? UPA : ['start', 'start-options', 'live', 'live-hint', 'live-docked', 'after-writing', 'after', 'page', 'page-transcript', 'library', 'library-empty'];
const THEMES = [['dark', 'dark'], ['silver', 'light']];
// Words the spec bans from the meeting journey's copy (machinery, not meaning).
const BANNED = /\b(triage|provenance|receipt|orchestrator|chunk|daemon|sovereign|segment|capture[ds]?|pipeline|payload|entity|system audio(?! recording))\b/i;
const CONTROLS = 'button, input, textarea, select, a[href], [role="button"], [role="checkbox"], [role="link"]';

const browser = await chromium.launch({ channel: 'chrome', headless: true });
const report = [];
let failed = false;
try {
  const shots = [];
  for (const state of STATES) for (const [theme, name] of THEMES) shots.push({ state, theme, file: `${state.replace(/^built-/, '')}-${name}.png`, rt: false });
  if (process.env.SET === 'upa') {
    shots.push({ state: 'built-live', theme: 'dark', file: 'live-dark-reduce-transparency.png', rt: true });
    shots.push({ state: 'built-live', theme: 'silver', file: 'live-light-reduce-transparency.png', rt: true });
  } else {
    shots.push({ state: 'live', theme: 'dark', file: 'live-dark-reduce-transparency.png', rt: true });
    shots.push({ state: 'live', theme: 'silver', file: 'live-light-reduce-transparency.png', rt: true });
  }

  for (const shot of shots) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 });
    const errors = [];
    const refused = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.route('**/*', route => {
      const url = route.request().url();
      if (url.startsWith(origin) || url.startsWith('data:')) return route.continue();
      refused.push(url.split('?')[0]);
      return route.abort();
    });
    await page.goto(`${origin}/design-harness/index.html?state=${shot.state}&theme=${shot.theme}${shot.rt ? '&rt=1' : ''}`);
    const SURFACE = '[data-surface], [data-popover="popover"]';
    await page.locator(SURFACE).first().waitFor({ state: 'visible', timeout: 20000 });
    await page.waitForTimeout(400);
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
