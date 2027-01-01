/**
 * No runtime <style> elements anywhere in production UI code or index.html.
 *
 * Why this gate exists (2026-12-31 desktop regression):
 * Tauri v2 (`tauri-utils` html2.rs) injects a per-load nonce onto any inline
 * `<style>` tag in `index.html` and appends `'nonce-...'` to the `style-src`
 * CSP header. Under W3C CSP Level 2/3 (strictly enforced by macOS WKWebView),
 * the presence of a nonce or hash in `style-src` causes `'unsafe-inline'` to
 * be IGNORED for `<style>` elements. Every runtime `document.createElement('style')`
 * and JSX `<style>` tag was therefore silently dropped in `Permagent.app`
 * (destroying Settings padding/dividers/row-flex, ChatLauncher scroll clearance,
 * Finance centered layout, Grow chrome, meeting motion, World HUD animations,
 * Browser placeholder tinting, and FloatWidget styling) while passing Vite dev
 * and JSDOM Vitest unnoticed.
 *
 * Put rules in static Vite-imported `.css` files (`style-src 'self'`), and
 * pass dynamic values through CSS custom properties (`element.style.setProperty`,
 * which uses CSSOM and is always CSP-safe).
 */

import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = fileURLToPath(new URL('..', import.meta.url));
const INDEX_HTML = fileURLToPath(new URL('../../index.html', import.meta.url));

function sourceFiles(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules') continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) { sourceFiles(full, out); continue; }
    if (!/\.tsx?$/.test(entry)) continue;
    if (/\.(test|spec)\.tsx?$/.test(entry)) continue;
    out.push(full);
  }
  return out;
}

function stripComments(source: string): string {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '))
    .replace(/(^|[^:])\/\/.*$/gm, '$1');
}

describe('CSP-safe stylesheets (no runtime <style> injection)', () => {
  it('has no inline <style> tag in index.html that triggers Tauri style-src nonce lockout', () => {
    const html = readFileSync(INDEX_HTML, 'utf8').replace(/<!--[\s\S]*?-->/g, '');
    expect(html).not.toMatch(/<style[\s>]/i);
  });

  it('creates no runtime <style> elements via DOM API or JSX in production src/', () => {
    const offenders: string[] = [];
    const domRe = /\bcreateElement\s*\(\s*['"`]style['"`]\s*\)/;
    const jsxRe = /<style(?:\s|>)/;
    for (const file of sourceFiles(SRC)) {
      const rel = relative(SRC, file).split(sep).join('/');
      const lines = stripComments(readFileSync(file, 'utf8')).split('\n');
      lines.forEach((line, i) => {
        if (domRe.test(line) || jsxRe.test(line)) {
          offenders.push(`${rel}:${i + 1}  ${line.trim()}`);
        }
      });
    }
    expect(
      offenders,
      'Move styles into a static imported .css file and feed dynamic values via CSS custom properties — runtime <style> tags are blocked by Tauri CSP in desktop builds.',
    ).toEqual([]);
  });
});
