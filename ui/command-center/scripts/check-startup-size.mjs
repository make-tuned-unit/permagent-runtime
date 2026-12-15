// Run after "vite build --manifest". Count each shared chunk once, even
// through cycles. This measures static JS dependencies, not startup time.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { gzipSync } from 'node:zlib';

const dir = resolve(process.argv[2] || 'dist');
const manifest = JSON.parse(readFileSync(resolve(dir, '.vite/manifest.json'), 'utf8'));
const chunks = new Map();

function collect(name, files) {
  const entry = manifest[name];
  assert.ok(entry, `Unknown manifest entry ${name}`);
  if (files.has(entry.file)) return;
  files.add(entry.file);
  for (const key of entry.imports ?? []) collect(key, files);
}

function check(label, roots, limit) {
  const files = new Set();
  collect('index.html', files);
  for (const root of roots) {
    // Several unrelated entry files share the name "index". Allow callers
    // to use the exact module path for those.
    const key = manifest[root] ? root
      : Object.keys(manifest).find(id => manifest[id].name === root && manifest[id].file.endsWith('.js'));
    assert.ok(key, `${root} should be a separate chunk`);
    collect(key, files);
  }
  let bytes = 0;
  let compressed = 0;
  for (const file of files) {
    if (!file.endsWith('.js')) continue;
    if (!chunks.has(file)) {
      const js = readFileSync(resolve(dir, file));
      chunks.set(file, { size: js.length, gzip: gzipSync(js).length });
    }
    const { size, gzip } = chunks.get(file);
    bytes += size;
    compressed += gzip;
  }
  console.log(`${label}  ${bytes} bytes JS  ${compressed} bytes gzip`);
  assert.ok(bytes <= limit, `${label} exceeds ${limit} bytes. Check for eager imports of optional tools.`);
}

// Leave about 10% room above the measured production builds.
check('App shell', ['App'], 875_000);
check('With Dashboard', ['App', 'Dashboard'], 1_200_000);
check('With World', ['App', 'ForumAppView'], 3_250_000);
check('Home with formatted chat', ['App', 'Dashboard', 'ChatView', 'MarkdownContent'], 1_500_000);
// These windows open directly from the entry point, without the main app.
// Budget the requested tool as well as the frame so a delayed import cannot
// hide a regression on the path to a usable pane.
check('Chat window', ['ChatApp'], 675_000);
check('Formatted chat', ['ChatApp', 'MarkdownContent'], 850_000);
check('Detached pane', ['PaneWindowApp'], 235_000);
check('Browser pane', ['PaneWindowApp', 'src/components/browser/index.ts'], 515_000);
check('Terminal pane', ['PaneWindowApp', 'TerminalManager'], 865_000);
check('Floating avatar', ['FloatWidgetApp'], 1_540_000);
