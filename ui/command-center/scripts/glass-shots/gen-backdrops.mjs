#!/usr/bin/env node
// Generates the two committed wallpaper stand-ins locally (no downloads):
// bright.jpg (colourful, light) and dark.jpg (deep, moody). 1280x800 JPEG.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
const here = path.dirname(fileURLToPath(import.meta.url));
const cache = `${process.env.HOME}/Library/Caches/ms-playwright`;
const installed = fs.readdirSync(cache).filter(d => d.startsWith('webkit-')).map(d => d.slice(7));
let pw;
for (const dir of [process.env.PW_CORE, path.join(here, '../../node_modules/playwright-core'), `${process.env.HOME}/Developer/.permagent-glass-scratch/pw/node_modules/playwright-core`].filter(Boolean)) {
  try { const r = JSON.parse(fs.readFileSync(path.join(dir, 'browsers.json'), 'utf8')).browsers.find(b => b.name === 'webkit').revision; if (installed.includes(r)) { pw = createRequire(import.meta.url)(dir); break; } } catch {}
}
const noise = `<svg xmlns='http://www.w3.org/2000/svg' width='1280' height='800'><filter id='n'><feTurbulence type='fractalNoise' baseFrequency='.8' numOctaves='2' stitchTiles='stitch'/><feColorMatrix values='0 0 0 0 .5 0 0 0 0 .5 0 0 0 0 .5 0 0 0 .08 0'/></filter><rect width='100%' height='100%' filter='url(#n)'/></svg>`;
const art = {
  bright: `radial-gradient(60% 70% at 18% 22%, #ff7eb3 0%, transparent 60%), radial-gradient(55% 65% at 82% 18%, #ffd36e 0%, transparent 62%), radial-gradient(70% 70% at 70% 88%, #45d0ff 0%, transparent 60%), radial-gradient(50% 60% at 12% 85%, #8f6bff 0%, transparent 60%), linear-gradient(135deg,#ffe3f1,#d9f2ff)`,
  dark: `radial-gradient(55% 65% at 20% 25%, #3a2a78 0%, transparent 62%), radial-gradient(50% 60% at 80% 20%, #0f5a73 0%, transparent 60%), radial-gradient(65% 70% at 65% 90%, #6b1f4f 0%, transparent 62%), radial-gradient(45% 55% at 10% 90%, #123a5c 0%, transparent 60%), linear-gradient(160deg,#0a0d18,#141024)`,
};
const b = await pw.webkit.launch();
const p = await b.newPage({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1 });
for (const [name, bg] of Object.entries(art)) {
  await p.setContent(`<body style="margin:0;width:1280px;height:800px;background:${bg};position:relative"><div style="position:absolute;inset:0;background:url(&quot;data:image/svg+xml;utf8,${encodeURIComponent(noise)}&quot;)"></div></body>`);
  await p.screenshot({ path: path.join(here, 'backdrops', `${name}.jpg`), type: 'jpeg', quality: 80 });
}
await b.close();
