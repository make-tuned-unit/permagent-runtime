// Meetings design harness (2026-11-18). Static mockups only: no daemon, no
// audio, no network. NOT imported by the app and not part of any gate.
//
// Run, from ui/command-center:
//   npx vite --config design-harness/vite.config.mjs
//   open http://127.0.0.1:5317/design-harness/index.html
// Screenshots (dev server must be running):
//   node design-harness/screenshots.mjs [outDir]
//
// Same pattern as vite.record-review.config.mjs: the root is the app's own
// directory so the real index.css, Tailwind/PostCSS config, tokens and
// primitives are what render. The daemon URLs point back at this server, so a
// stray request from an imported module can only 404 here; it can never reach
// a running Permagent service.
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';
import { realpathSync } from 'node:fs';
import { tmpdir } from 'node:os';
import react from '@vitejs/plugin-react';

const root = fileURLToPath(new URL('..', import.meta.url));
const PORT = Number(process.env.HARNESS_PORT || 5317);
export const harnessOrigin = `http://127.0.0.1:${PORT}`;
// node_modules is a symlink into another worktree in the lane checkouts: keep
// Vite's dependency cache out of it.
const cacheDir = process.env.PERMAGENT_UI_CACHE_DIR || resolve(tmpdir(), 'permagent-design-harness-vite');
let modules = resolve(root, 'node_modules');
try { modules = realpathSync(modules); } catch { /* not installed: vite will say so */ }

export default {
  root, base: '/', plugins: [react()], clearScreen: false, cacheDir,
  envPrefix: [], envDir: resolve(root, 'design-harness/.no-env'),
  define: {
    'import.meta.env.VITE_DAEMON_URL': JSON.stringify(harnessOrigin),
    'import.meta.env.VITE_API_BASE_URL': JSON.stringify(harnessOrigin),
  },
  resolve: { dedupe: ['react', 'react-dom'] },
  optimizeDeps: { entries: ['design-harness/index.html'] },
  server: {
    host: '127.0.0.1', port: PORT, strictPort: true, open: false,
    hmr: { host: '127.0.0.1', clientPort: PORT },
    fs: { strict: true, allow: [root, cacheDir, modules], deny: ['.env', '.env.*', '*.{crt,pem,key}', '**/.git/**'] },
  },
};
