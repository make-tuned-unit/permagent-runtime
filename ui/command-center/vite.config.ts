// `vitest/config` rather than `vite` so the `test` block below is typed. The
// only reason it exists: the shared analytics client lives in a sibling
// package (ui/analytics-client) and the repo's frontend gates — `npx tsc
// --noEmit` and `npx vitest run` — are run from here. A shared package that
// no gate executes is a shared package nobody can trust.
import { defineConfig } from 'vitest/config';
import { searchForWorkspaceRoot } from 'vite';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { execSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { validateNativeBuildInputs } from './src/lib/nativeBuildInputs';

const isTauri = !!process.env.TAURI_ENV_PLATFORM;

// Build identity for the voice hello. Explicit env wins; otherwise the git
// short SHA (or 'dev' when git is unavailable) and the package version.
function gitShortSha(): string {
  try {
    return execSync('git rev-parse --short HEAD', { stdio: ['ignore', 'pipe', 'ignore'] })
      .toString().trim() || 'dev';
  } catch {
    return 'dev';
  }
}
function packageVersion(): string | undefined {
  try {
    return (JSON.parse(readFileSync(new URL('./package.json', import.meta.url), 'utf8')) as { version?: string }).version;
  } catch {
    return undefined;
  }
}
const buildNumber = process.env.VITE_BUILD_NUMBER
  || process.env.BUILD_NUMBER
  || packageVersion()
  || 'dev';
const gitSha = process.env.VITE_GIT_SHA || gitShortSha();

export default defineConfig({
  // Isolated worktrees can share node_modules without writing caches there.
  cacheDir: process.env.PERMAGENT_UI_CACHE_DIR,
  plugins: [react(), {
    name: 'validate-native-daemon-target',
    apply: 'build',
    configResolved(config) {
      if (!isTauri) return;
      // Includes mode-specific .env files, not just shell exports.
      validateNativeBuildInputs(config.env, {
        root: process.env.PERMAGENT_REVIEW_ROOT,
        port: process.env.PERMAGENT_REVIEW_PORT,
      });
    },
  }],
  // Keep one module instance for React + R3F + Three across optimized deps.
  // Standalone `forum.html` can otherwise load mixed instances and trip
  // Canvas hook context guards (`R3F: Hooks can only be used...`).
  resolve: {
    dedupe: [
      'react',
      'react-dom',
      'three',
      '@react-three/fiber',
      '@react-three/drei',
      '@react-three/postprocessing',
    ],
  },
  // Expose only this explicitly non-secret PERMAGENT flag in addition to
  // Vite's normal VITE_* variables.
  define: {
    'import.meta.env.VITE_BUILD_NUMBER': JSON.stringify(buildNumber),
    'import.meta.env.VITE_GIT_SHA': JSON.stringify(gitSha),
  },
  envPrefix: ['VITE_', 'PERMAGENT_SHORTLIVED_STREAM_TOKEN'],
  base: isTauri ? '/' : '/ui/',
  server: {
    // The shared client is part of this project's test/typecheck boundary.
    // Explicitly allow it when a sparse worktree has no workspace manifest.
    fs: { allow: [searchForWorkspaceRoot(process.cwd()), fileURLToPath(new URL('../analytics-client', import.meta.url))] },
    port: 5273,
    host: '0.0.0.0',
    proxy: {
      '/api': { target: 'http://localhost:3001', changeOrigin: true },
      '/sessions': { target: 'http://localhost:3001', changeOrigin: true },
      '/reply': { target: 'http://localhost:3001', changeOrigin: true },
      '/agent': { target: 'http://localhost:3001', changeOrigin: true },
      '/permagent': { target: 'http://localhost:3001', changeOrigin: true },
      '/events': { target: 'http://localhost:3001', ws: true, changeOrigin: true },
      '/config': { target: 'http://localhost:3001', changeOrigin: true },
      '/status': { target: 'http://localhost:3001', changeOrigin: true },
      // Settings service/gateway status uses daemon HTTP routes, including
      // their subroutes for explicit connect/disconnect actions.
      '/integrations': { target: 'http://localhost:3001', changeOrigin: true },
      '/gateway': { target: 'http://localhost:3001', changeOrigin: true },
      '/tunnel': { target: 'http://localhost:3001', changeOrigin: true },
      // Missing from the proxy list, so under `base: '/ui/'` these fell
      // through to Vite's own handler and 404'd — the Automate tab showed
      // "Couldn't load automations. Unknown error" in `npm run dev`, which
      // reads as a broken daemon rather than a missing proxy entry.
      '/schedule': { target: 'http://localhost:3001', changeOrigin: true },
      '/activity': { target: 'http://localhost:3001', changeOrigin: true },
      '/voice': { target: 'http://localhost:3001', changeOrigin: true },
      // Pairing and stream tokens. Without these a `#claim=` link, or the
      // forum's "Pair this tab" box, POSTed /pair/claim to Vite itself and got
      // a 404 — the :5173 World tab (2026-09-19) could never pair and kept
      // showing "not paired"; /sse-token 404'd the same way for streams.
      '/pair': { target: 'http://localhost:3001', changeOrigin: true },
      '/sse-token': { target: 'http://localhost:3001', changeOrigin: true },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
  },
  test: {
    // Transform the ESM store through Vite so its React resolves through the
    // same dedupe rule as the renderer, including isolated worktree tests.
    server: { deps: { inline: ['zustand'] } },
    include: [
      'src/**/*.{test,spec}.{ts,tsx}',
      '../analytics-client/src/**/*.{test,spec}.ts',
    ],
    // R3-N3: every DOM snapshot records React's useId values renumbered per
    // snapshot (:id1:, :id2:, …), so a case run alone with -t matches the one
    // recorded in a full run. See the file.
    snapshotSerializers: ['./src/test/stableIdSerializer.ts'],
    coverage: {
      provider: 'v8',
      reporter: ['text-summary', 'json-summary', 'lcov'],
      reportsDirectory: 'coverage',
      // An explicit include is what makes the percentage comparable run to
      // run: without it the denominator is only whatever the tests imported.
      // It cannot reach ../analytics-client — coverage globs are resolved
      // under the project root — so that package's sources are executed by
      // the suite above but are not part of this number.
      include: ['src/**/*.{ts,tsx}'],
      exclude: ['**/*.{test,spec}.{ts,tsx}', '**/*.d.ts'],
    },
  },
});
