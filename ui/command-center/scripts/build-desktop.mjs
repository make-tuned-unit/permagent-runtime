// The native custom protocol mounts the UI at / and the paired daemon serves it at /ui/.
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const vite = fileURLToPath(new URL('../node_modules/vite/bin/vite.js', import.meta.url));
const nativeEnv = {
  ...process.env,
  TAURI_ENV_PLATFORM: process.env.TAURI_ENV_PLATFORM || process.platform,
};
const browserEnv = { ...process.env, VITE_DAEMON_URL: '', VITE_API_BASE_URL: '' };
delete browserEnv.TAURI_ENV_PLATFORM;

for (const [directory, env] of [['dist', nativeEnv], ['dist-browser', browserEnv]]) {
  const result = spawnSync(process.execPath, [vite, 'build', '--outDir', directory], {
    cwd: root, env, stdio: 'inherit',
  });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
