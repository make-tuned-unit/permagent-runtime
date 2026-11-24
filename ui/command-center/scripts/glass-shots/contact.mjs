#!/usr/bin/env node
// Contact sheet: node contact.mjs <shots-dir> [<other-shots-dir>]
// One dir -> index.html grid per theme. Two dirs -> compare.html (A | B per surface).
import fs from 'node:fs';
import path from 'node:path';
const [a, b] = process.argv.slice(2).map(p => p && path.resolve(p));
if (!a) { console.error('usage: contact.mjs <dir> [<dir2>]'); process.exit(1); }
const man = (d) => JSON.parse(fs.readFileSync(path.join(d, 'manifest.json'), 'utf8'));
const A = man(a), B = b ? man(b) : null;
const esc = s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
const rel = (from, to) => path.relative(from, to);
const out = path.join(a, B ? 'compare.html' : 'index.html');
const themes = [...new Set(A.shots.map(s => s.theme))];
const cell = (s) => {
  const mine = `<figure><a href="${esc(s.file)}"><img loading="lazy" src="${esc(s.file)}"></a><figcaption>${B ? 'A ' : ''}${esc(s.id)}</figcaption></figure>`;
  if (!B) return `<div class="c" data-g="${esc(s.group)}"><div class="how">${esc(s.group)} &middot; ${esc(s.how)}</div>${mine}</div>`;
  const o = B.shots.find(x => x.id === s.id && x.theme === s.theme);
  const other = o ? `<figure><a href="${esc(rel(a, path.join(b, o.file)))}"><img loading="lazy" src="${esc(rel(a, path.join(b, o.file)))}"></a><figcaption>B ${esc(s.id)}</figcaption></figure>` : '<figure class="miss">not in B</figure>';
  return `<div class="c pair" data-g="${esc(s.group)}"><div class="how">${esc(s.group)} &middot; ${esc(s.how)}</div>${mine}${other}</div>`;
};
const html = `<!doctype html><meta charset="utf-8"><title>Glass shots ${esc(path.basename(a))}</title>
<style>:root{color-scheme:dark light}body{font:13px -apple-system,system-ui,sans-serif;margin:16px;background:#14161b;color:#e8eaf0}
h1{font-size:18px}h2{margin-top:28px;border-bottom:1px solid #333;padding-bottom:4px}.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(360px,1fr));gap:14px}
.grid:has(.pair){grid-template-columns:repeat(auto-fill,minmax(720px,1fr))}.c{background:#1c1f26;border-radius:8px;padding:8px}.pair{display:grid;grid-template-columns:1fr 1fr;gap:8px}
.how{grid-column:1/-1;color:#9aa3b2;font-size:11px;margin-bottom:4px}figure{margin:0}img{width:100%;border-radius:4px;display:block}figcaption{font-size:11px;color:#9aa3b2;margin-top:3px}
.miss{color:#c77;padding:20px}.skip{color:#c9a;font-size:12px}nav a{color:#8ab4ff;margin-right:12px}</style>
<h1>Glass screenshots: ${esc(path.basename(a))}${B ? ' vs ' + esc(path.basename(b)) : ''}</h1>
<p>${esc(A.viewport)} &middot; mode ${esc(A.mode)} &middot; ${esc(A.when)} ${A.sha ? '&middot; ' + esc(A.sha) : ''} &middot; ${A.shots.length} shots, ${A.skipped.length} skipped</p>
<nav>${themes.map(t => `<a href="#${t}">${t}</a>`).join('')}</nav>
${themes.map(t => `<h2 id="${t}">${t}</h2><div class="grid">${A.shots.filter(s => s.theme === t).map(cell).join('')}</div>`).join('')}
<h2>Skipped</h2><ul class="skip">${[...new Map(A.skipped.map(s => [s.id, s])).values()].map(s => `<li>${esc(s.id)}: ${esc(s.reason)}</li>`).join('')}</ul>
<h2>Not captured by design</h2><ul class="skip">${A.notCaptured.map(s => `<li>${esc(s)}</li>`).join('')}</ul>`;
fs.writeFileSync(out, html);
console.log('wrote', out);
