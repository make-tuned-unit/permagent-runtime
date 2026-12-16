// npm run build && node scripts/verify-startup-browser.mjs [dist] [chromium|webkit]
// Serve the built browser app from disk. No daemon, profile or live account.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve, sep } from 'node:path';
import { chromium, webkit } from 'playwright';

const dir = resolve(process.argv[2] || 'dist');
const engine = process.argv[3] || 'chromium';
const base = 'http://127.0.0.1:39687/ui/';
const html = await readFile(resolve(dir, 'index.html'), 'utf8');
const entry = html.match(/<script[^>]+src="\/ui\/(assets\/[^"]+\.js)"/)?.[1];
assert.ok(entry, 'Expected the browser build with base /ui/');
const browser = await ({ chromium, webkit })[engine].launch();
try {
  const context = await browser.newContext({ serviceWorkers: 'block' });
  await context.routeWebSocket('**/*', socket => socket.close());
  let failure = 'entry';
  const loaded = new Set();
  await context.route('**/*', async route => {
    const url = route.request().url();
    if (!url.startsWith(base)) return route.abort();
    const file = new URL(url).pathname.slice('/ui/'.length) || 'index.html';
    const path = resolve(dir, file);
    if (!path.startsWith(dir + sep)) return route.abort();
    if (failure === 'entry' && file === entry) return route.abort();
    if (failure === 'app' && /^assets\/App-.*\.js$/.test(file)) return route.abort();
    if (file.endsWith('.js')) loaded.add(file);
    return route.fulfill({ path }).catch(() => route.abort());
  });
  const page = await context.newPage();
  await page.clock.install();
  const screen = page.locator('#pa-launch');
  const reload = screen.getByRole('button', { name: 'Reload window' });
  await page.goto(base);
  await page.clock.fastForward(11000);
  await reload.waitFor();
  assert.match(await screen.innerText(), /longer than expected/);

  failure = 'app';
  await Promise.all([page.waitForEvent('domcontentloaded'), reload.click()]);
  await page.locator('#pa-launch[data-state="failed"]').waitFor();
  await reload.waitFor();
  assert.match(await screen.innerText(), /couldn’t open/);

  failure = null;
  loaded.clear();
  await Promise.all([page.waitForEvent('domcontentloaded'), reload.click()]);
  await page.locator('#pa-launch[data-state="ready"]').waitFor({ state: 'attached' });
  assert.ok(await screen.isHidden());
  await page.locator('#root > *').first().waitFor({ state: 'attached' });
  assert.ok([...loaded].some(file => file.startsWith('assets/App-')));
  for (const file of loaded) {
    assert.doesNotMatch(file, /^assets\/(TerminalManager|SettingsView|ForumAppView|BuildView)-/);
  }
  console.log(`${engine} passed entry failure, app failure and manual recovery (${loaded.size} scripts)`);
} finally {
  await browser.close();
}
