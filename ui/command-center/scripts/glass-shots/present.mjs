#!/usr/bin/env node
// Side-by-side PNGs for showing a design change.
//
//   node present.mjs <out-dir> "<name>.png=<label>@<shots-dir>/<backdrop>/<theme>/<surface-id>  <label>@... " ...
//
//   e.g. node present.mjs out "01-home-dark.png=Before@before/dark/dark/home  After@after/dark/dark/home"
//
// `<shots-dir>` is a run.sh output directory; its screenshots live at
// <shots-dir>/<backdrop>-backdrop/<theme>/<surface-id>.png. Each panel is a
// 1280x800 downscale of the 2x capture with a small label; N panels make an
// N x 1280 by 800 sheet. Fake fixture data only; never commit the output.
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const sharp = require('sharp');
const [outArg, ...sheets] = process.argv.slice(2);
if (!outArg || sheets.length === 0) { console.error('usage: present.mjs <out-dir> "<name>.png=<label>@<dir>/<backdrop>/<theme>/<id> ..."'); process.exit(1); }
const out = path.resolve(outArg);
fs.mkdirSync(out, { recursive: true });
const esc = (s) => s.replace(/[&<>]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[c]));
async function panel(file, label) {
  const svg = `<svg width="1280" height="800" xmlns="http://www.w3.org/2000/svg"><rect x="340" y="760" rx="14" width="${28 + label.length * 8.6}" height="28" fill="rgba(0,0,0,0.62)"/><text x="354" y="779" font-family="-apple-system,Helvetica,Arial" font-size="14" font-weight="600" fill="#fff">${esc(label)}</text></svg>`;
  return sharp(file).resize(1280, 800).composite([{ input: Buffer.from(svg) }]).png().toBuffer();
}
for (const sheet of sheets) {
  const eq = sheet.indexOf('=');
  const name = sheet.slice(0, eq);
  const panels = sheet.slice(eq + 1).trim().split(/\s+/).map(p => {
    const at = p.indexOf('@'); const label = p.slice(0, at).replace(/_/g, ' ');
    const [dir, backdrop, theme, id] = p.slice(at + 1).split('/');
    return [path.join(path.resolve(dir), `${backdrop}-backdrop`, theme, `${id}.png`), label];
  });
  const bufs = await Promise.all(panels.map(([f, l]) => panel(f, l)));
  await sharp({ create: { width: 1280 * bufs.length, height: 800, channels: 3, background: '#000' } })
    .composite(bufs.map((input, i) => ({ input, left: i * 1280, top: 0 }))).png().toFile(path.join(out, name));
  console.log('wrote', name);
}
