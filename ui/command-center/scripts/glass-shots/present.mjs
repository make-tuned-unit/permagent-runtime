#!/usr/bin/env node
// Presentation set for the owner: node present.mjs <phase-dir> <before-dir> <out-dir>
// Each panel is a 1280x800 shot (downscaled from the 2x capture) with a small
// label; pairs are 2560x800, the three-way is 3840x800. Fake fixture data only.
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
const F = (b, t, id) => [shot(path.join(phase, 'faithful'), b, t, id), 'Direction 1: faithful'];
const U = (b, t, id) => [shot(path.join(phase, 'full'), b, t, id), 'Direction 2: full glass'];
const B = (b, t, id) => [shot(before, b, t, id), 'Before'];
await sheet('01-home-dark-faithful-vs-full.png', [F('dark', 'dark', 'home'), U('dark', 'dark', 'home')]);
await sheet('02-home-silver-faithful-vs-full.png', [F('bright', 'silver', 'home'), U('bright', 'silver', 'home')]);
await sheet('03-settings-dark-faithful-vs-full.png', [F('dark', 'dark', 'settings-preferences'), U('dark', 'dark', 'settings-preferences')]);
await sheet('04-settings-silver-faithful-vs-full.png', [F('bright', 'silver', 'settings-preferences'), U('bright', 'silver', 'settings-preferences')]);
await sheet('05-home-aurora-faithful-vs-full.png', [F('dark', 'aurora', 'home'), U('dark', 'aurora', 'home')]);
await sheet('06-home-dark-before-faithful-full.png', [B('dark', 'dark', 'home'), F('dark', 'dark', 'home'), U('dark', 'dark', 'home')]);
await sheet('07-home-dark-on-bright-wallpaper-faithful-vs-full.png', [F('bright', 'dark', 'home'), U('bright', 'dark', 'home')]);
await sheet('08-full-reduce-transparency-vs-increase-contrast.png', [
  [shot(path.join(phase, 'full-reduce-transparency'), 'dark', 'dark', 'home'), 'Full glass + Reduce Transparency'],
  [shot(path.join(phase, 'full-increase-contrast'), 'dark', 'dark', 'home'), 'Full glass + Increase Contrast'],
]);
