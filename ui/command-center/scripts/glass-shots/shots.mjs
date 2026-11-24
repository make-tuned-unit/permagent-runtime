#!/usr/bin/env node
// Liquid Glass screenshot harness: WebKit (the app runs in WKWebView), the real
// built bundle, an ISOLATED hub with fixture data, and a simulated native
// vibrancy material behind a transparent page.
//
//   node shots.mjs --out before --port 3077 [--themes dark,aurora,silver]
//        [--backdrops auto|bright|dark|both] [--only id,id|prefix*] [--mode native|browser]
//        [--include-sensitive] [--base http://127.0.0.1:3077]
//
// Never point this at the owner's hub: port 3001 is refused.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
import { SURFACES, KNOWN_UNCAPTURED } from './surfaces.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const arg = (k, d) => { const i = process.argv.indexOf(`--${k}`); return i < 0 ? d : (process.argv[i + 1]?.startsWith('--') || process.argv[i + 1] === undefined ? true : process.argv[i + 1]); };
const PORT = String(arg('port', '3077'));
const BASE = arg('base', `http://127.0.0.1:${PORT}`);
if (PORT === '3001' || /:3001(\/|$)/.test(String(BASE))) { console.error('Refusing to target :3001 (the owner\'s live hub).'); process.exit(2); }
if (!/^http:\/\/127\.0\.0\.1:/.test(String(BASE))) { console.error('Harness only targets 127.0.0.1 isolated hubs.'); process.exit(2); }
const ROOT = arg('root', `${process.env.HOME}/Developer/.permagent-glass-scratch/root`);
const OUT = path.resolve(String(arg('out', 'before')));
const THEMES = String(arg('themes', 'dark,aurora,silver')).split(',');
const BACKDROP_ARG = String(arg('backdrops', 'auto'));
const MODE = String(arg('mode', 'native'));
const ONLY = arg('only', null);
const SENSITIVE = !!arg('include-sensitive', false);
// Forced accessibility states for the glass look.
const A11Y = String(arg('a11y', 'none')); // none | reduce-transparency | increase-contrast
const W = 1280, H = 800;

// Playwright's WebKit build is pinned per library version; find a library whose
// WebKit revision is installed (repo copy first, then the scratch copy).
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
  console.error(`No playwright-core matches an installed WebKit (${installed.join(', ') || 'none'}). Install playwright-core@1.59.1 into ~/Developer/.permagent-glass-scratch/pw (WebKit 2272) or set PW_CORE.`);
  process.exit(3);
}
const { webkit } = loadPlaywright();
const token = JSON.parse(fs.readFileSync(path.join(ROOT, 'secrets/daemon_token.json'), 'utf8')).token;

const wanted = (id) => {
  if (!ONLY || ONLY === true) return true;
  return String(ONLY).split(',').some(o => o.endsWith('*') ? id.startsWith(o.slice(0, -1)) : id === o);
};
// Pair each theme with a backdrop it would realistically sit on, unless asked for both.
const backdropsFor = (theme) => BACKDROP_ARG === 'both' ? ['dark', 'bright'] : BACKDROP_ARG === 'auto' ? [theme === 'silver' ? 'bright' : 'dark'] : [BACKDROP_ARG];

// The native `sidebar` NSVisualEffectView sits behind the WHOLE window and is
// blurred, saturated and tinted to the window's appearance; the web layer only
// reveals it where it paints transparent. Simulated by a fixed element behind
// the transparent page.
async function installMaterial(page, backdrop, theme) {
  const img = 'data:image/jpeg;base64,' + fs.readFileSync(path.join(here, 'backdrops', `${backdrop}.jpg`)).toString('base64');
  const light = theme === 'silver';
  await page.evaluate(([img, light]) => {
    const root = document.documentElement;
    root.classList.add('native-vibrancy');
    root.style.background = 'transparent';
    document.body.style.background = 'transparent';
    let el = document.getElementById('__glass_backdrop');
    if (!el) { el = document.createElement('div'); el.id = '__glass_backdrop'; document.body.prepend(el); }
    el.style.cssText = `position:fixed;inset:-80px;z-index:-1;pointer-events:none;background:url(${img}) center/cover;filter:blur(34px) saturate(1.9);`;
    let tint = document.getElementById('__glass_tint');
    if (!tint) { tint = document.createElement('div'); tint.id = '__glass_tint'; document.body.prepend(tint); }
    tint.style.cssText = `position:fixed;inset:0;z-index:-1;pointer-events:none;background:${light ? 'rgba(244,246,250,0.52)' : 'rgba(24,26,32,0.46)'};`;
  }, [img, light]);
}

async function resetToHome(page) {
  for (let i = 0; i < 2; i++) await page.keyboard.press('Escape').catch(() => {});
  await page.getByRole('button', { name: /^Home\b/ }).first().click({ timeout: 3000 }).catch(() => {});
  await page.waitForTimeout(300);
  for (const re of [/^Done$/, /^Close/, /^Dismiss/]) { // stray docks/banners
    const b = page.getByRole('button', { name: re }).first();
    if (await b.isVisible().catch(() => false)) await b.click().catch(() => {});
  }
}

async function openPage(ctx, surface) {
  const page = await ctx.newPage(); page.setDefaultTimeout(6000);
  page.on('pageerror', e => console.log('  pageerror:', String(e).slice(0, 140)));
  if (surface.mode === 'wizard') await page.route('**/config/startup', r => r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ config: {} }) }));
  await page.goto(`${BASE}/ui/${surface.url ?? ''}`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(surface.mode ? 2500 : 4500);
  return page;
}

const manifest = { a11y: A11Y, sha: process.env.GLASS_SHA || '', when: new Date().toISOString(), viewport: `${W}x${H}@2x`, mode: MODE, shots: [], skipped: [], notCaptured: KNOWN_UNCAPTURED };
fs.mkdirSync(OUT, { recursive: true });
const browser = await webkit.launch();

for (const theme of THEMES) for (const backdrop of backdropsFor(theme)) {
  const dir = path.join(OUT, `${backdrop}-backdrop`, theme);
  fs.mkdirSync(dir, { recursive: true });
  const newCtx = async (tok) => {
    const ctx = await browser.newContext({ viewport: { width: W, height: H }, deviceScaleFactor: 2, colorScheme: theme === 'silver' ? 'light' : 'dark', ...(A11Y === 'increase-contrast' ? { contrast: 'more' } : {}) });
    await ctx.addInitScript(([t, th, tok, a11y]) => { try { if (tok) localStorage.setItem('permagent-daemon-token', t); localStorage.setItem('permagent-theme', th); if (a11y === 'reduce-transparency') localStorage.setItem('permagent-reduce-transparency', 'true'); } catch {} }, [token, theme, tok, A11Y]);
    // Chat turns cannot really be running on an isolated fixture hub, so the
    // dashboard read gets two in-flight sessions merged in (shape per dashboard.rs).
    if (!process.env.GLASS_NO_RUNNING) await ctx.route('**/api/dashboard', async (route) => {
      try {
        const res = await route.fetch(); const j = await res.json();
        const ago = (m) => new Date(Date.now() - m * 60000).toISOString();
        j.in_flight = [{ id: 'fx-run-1', title: 'Research three cafe POS systems', started_at: ago(7), state: 'thinking', progress: 0.5 }, { id: 'fx-run-2', title: 'Fix the export formatting bug', started_at: ago(23), state: 'thinking', progress: 0.9 }];
        j.agent = { ...j.agent, state: 'thinking', active_count: 2 };
        await route.fulfill({ response: res, json: j });
      } catch { await route.continue(); }
    });
    return ctx;
  };
  const shoot = async (page, s) => {
    if (MODE === 'native') await installMaterial(page, backdrop, theme);
    await page.evaluate(() => document.querySelectorAll('*').forEach(e => { if (e.scrollTop > 0) e.scrollTop = 0; }));
    await page.waitForTimeout(400);
    const file = `${s.id}.png`;
    await page.screenshot({ path: path.join(dir, file) });
    manifest.shots.push({ id: s.id, group: s.group, how: s.how, theme, backdrop, file: `${backdrop}-backdrop/${theme}/${file}` });
    console.log(`  ok ${theme}/${backdrop}/${s.id}`);
  };
  const todo = SURFACES.filter(s => wanted(s.id));
  // Standalone-load surfaces (own URL / stubbed boot) each get a fresh page.
  for (const s of todo.filter(s => s.mode || s.url)) {
    const ctx = await newCtx(s.mode !== 'unpaired');
    try { const page = await openPage(ctx, s); await s.run(page, {}); await shoot(page, s); }
    catch (e) { manifest.skipped.push({ id: s.id, theme, reason: String(e.message).split('\n')[0] }); console.log(`  SKIP ${s.id}: ${String(e.message).split('\n')[0]}`); }
    await ctx.close();
  }
  // In-app surfaces share one page per theme/backdrop.
  const ctx = await newCtx(true);
  const page = await openPage(ctx, {});
  await resetToHome(page);
  for (const s of todo.filter(s => !s.mode && !s.url)) {
    if (s.sensitive && !SENSITIVE) { manifest.skipped.push({ id: s.id, theme, reason: 'sensitive (hostname / keys / pairing); pass --include-sensitive' }); continue; }
    try {
      await resetToHome(page);
      await s.run(page, {});
      await shoot(page, s);
    } catch (e) {
      manifest.skipped.push({ id: s.id, theme, reason: String(e.message).split('\n')[0] });
      console.log(`  SKIP ${s.id}: ${String(e.message).split('\n')[0]}`);
    }
  }
  await ctx.close();
}
await browser.close();
const mp = path.join(OUT, 'manifest.json');
if (arg('merge', false) && fs.existsSync(mp)) { // keep earlier shots this run did not redo
  const old = JSON.parse(fs.readFileSync(mp, 'utf8'));
  const key = (x) => `${x.theme}|${x.backdrop}|${x.id}`; const redone = new Set(manifest.shots.map(key));
  const redoneIds = new Set([...manifest.shots, ...manifest.skipped].map(x => x.id));
  manifest.shots = [...old.shots.filter(x => !redone.has(key(x))), ...manifest.shots];
  manifest.skipped = [...old.skipped.filter(x => !redoneIds.has(x.id)), ...manifest.skipped];
}
fs.writeFileSync(mp, JSON.stringify(manifest, null, 1));
console.log(`done: ${manifest.shots.length} shots, ${manifest.skipped.length} skipped -> ${OUT}`);
