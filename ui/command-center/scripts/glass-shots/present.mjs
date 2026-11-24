#!/usr/bin/env node
// Presentation set for the owner: node present.mjs <phase-dir> <before-dir> <out-dir>
// Each panel is a 1280x800 shot (downscaled from the 2x capture) with a small
// label; N-up sheets are N x 1280 wide, 800 high. Fake fixture data only.
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const sharp = require('sharp');
const [phase, before, out] = process.argv.slice(2).map(p => path.resolve(p));
fs.mkdirSync(out, { recursive: true });
const shot = (dir, backdrop, theme, id) => path.join(dir, `${backdrop}-backdrop`, theme, `${id}.png`);
async function panel(file, label) {
  const svg = `<svg width="1280" height="800" xmlns="http://www.w3.org/2000/svg"><rect x="340" y="760" rx="14" width="${28 + label.length * 8.6}" height="28" fill="rgba(0,0,0,0.62)"/><text x="354" y="779" font-family="-apple-system,Helvetica,Arial" font-size="14" font-weight="600" fill="#fff">${label}</text></svg>`;
  return sharp(file).resize(1280, 800).composite([{ input: Buffer.from(svg) }]).png().toBuffer();
}
async function sheet(name, panels) {
  const bufs = await Promise.all(panels.map(([f, l]) => panel(f, l)));
  await sharp({ create: { width: 1280 * bufs.length, height: 800, channels: 3, background: '#000' } })
    .composite(bufs.map((input, i) => ({ input, left: i * 1280, top: 0 }))).png().toFile(path.join(out, name));
  console.log('wrote', name);
}
const dirs = { faithful: 'Direction 1: faithful', full: 'Direction 2: full glass', bold: 'Direction 3: bold glass' };
const P = (d, b, t, id) => [shot(path.join(phase, d), b, t, id), dirs[d]];
const B = (b, t, id) => [shot(before, b, t, id), 'Before'];
await sheet('01-home-dark-before-faithful-full-bold.png', [B('dark', 'dark', 'home'), P('faithful', 'dark', 'dark', 'home'), P('full', 'dark', 'dark', 'home'), P('bold', 'dark', 'dark', 'home')]);
await sheet('02-home-silver-before-faithful-full-bold.png', [B('bright', 'silver', 'home'), P('faithful', 'bright', 'silver', 'home'), P('full', 'bright', 'silver', 'home'), P('bold', 'bright', 'silver', 'home')]);
await sheet('03-settings-dark-faithful-full-bold.png', ['faithful', 'full', 'bold'].map(d => P(d, 'dark', 'dark', 'settings-preferences')));
await sheet('04-settings-silver-faithful-full-bold.png', ['faithful', 'full', 'bold'].map(d => P(d, 'bright', 'silver', 'settings-preferences')));
await sheet('05-home-aurora-bold.png', [P('bold', 'dark', 'aurora', 'home')]);
await sheet('06-bold-reduce-transparency-vs-increase-contrast.png', [
  [shot(path.join(phase, 'bold-reduce-transparency'), 'dark', 'dark', 'home'), 'Bold + Reduce Transparency'],
  [shot(path.join(phase, 'bold-increase-contrast'), 'dark', 'dark', 'home'), 'Bold + Increase Contrast'],
]);
