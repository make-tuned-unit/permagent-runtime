#!/usr/bin/env node
/**
 * Safely validate and install a `permagent-world-aaa-bake.tar.gz` bundle
 * produced on Google Colab into `ui/command-center/public/world/`.
 *
 * Security & contract checks:
 * - Rejects any tar entry with absolute paths, `..`, symlinks, or files outside
 *   the allowed `world/` asset allowlist.
 * - Validates every manifest JSON schema (`hdr-environment.v1`,
 *   `habitat-lightmap.v1`, `campus-lightmap.v1`).
 * - Enforces the 20 MB budget on `solar-forum.glb` and updates
 *   `ui/command-center/src/components/world/forum/assetRevision.ts` when changed.
 *
 * Usage:
 *   node scripts/world/import-colab-bake.mjs <permagent-world-aaa-bake.tar.gz> [--dry-run]
 */
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../..');
const PUBLIC_WORLD = resolve(ROOT, 'ui/command-center/public/world');
const MAX_GLB_BYTES = 20 * 1024 * 1024;

const ALLOWED_PATTERNS = [
  /^world\/env\/(day|night)\/(sky\.hdr|hdr-manifest\.json)$/,
  /^world\/lightmaps\/habitat\/(day-gi|night-gi|contact-ao)\.(webp|png)$/,
  /^world\/lightmaps\/habitat\/manifest\.json$/,
  /^world\/lightmaps\/forum\/(day-gi|night-gi|contact-ao)\.(webp|png)$/,
  /^world\/lightmaps\/forum\/manifest\.json$/,
  /^world\/solar-forum\.glb$/,
  /^world\/garden-crafted\/[a-z0-9_-]+\.glb$/,
  /^previews\/[a-z0-9_-]+\.(png|webp)$/,
];

const argv = process.argv.slice(2);
const dryRun = argv.includes('--dry-run');
const archiveArg = argv.find((a) => !a.startsWith('--'));
if (!archiveArg) {
  console.error('Usage: node scripts/world/import-colab-bake.mjs <bake.tar.gz> [--dry-run]');
  process.exit(1);
}
const archivePath = resolve(archiveArg);
if (!existsSync(archivePath)) {
  console.error(`Archive not found: ${archivePath}`);
  process.exit(1);
}

// 1. Inspect archive entries before extracting anything.
const listing = spawnSync('tar', ['-tvzf', archivePath], { encoding: 'utf8' });
if (listing.status !== 0) {
  console.error('Failed to inspect tar archive:', listing.stderr);
  process.exit(1);
}

const files = [];
for (const line of listing.stdout.split('\n')) {
  if (!line.trim()) continue;
  const mode = line[0];
  // Extract path from tar -tvzf output (after the 8th whitespace column).
  const match = line.match(/^(?:[^\s]+\s+){8}(.+)$/);
  if (!match) continue;
  const rawName = match[1].trim();
  const norm = rawName.replace(/^\.\//, '');
  if (mode === 'd') {
    if (norm.includes('..') || norm.startsWith('/')) {
      console.error(`Refusing unsafe directory entry: ${rawName}`);
      process.exit(1);
    }
    continue;
  }
  if (mode !== '-') {
    console.error(`Refusing non-regular file entry (${mode}): ${rawName}`);
    process.exit(1);
  }
  if (norm.includes('..') || norm.startsWith('/') || norm.includes('\\')) {
    console.error(`Refusing unsafe path entry: ${rawName}`);
    process.exit(1);
  }
  if (!ALLOWED_PATTERNS.some((re) => re.test(norm))) {
    console.error(`Refusing unexpected archive entry outside allowlist: ${norm}`);
    process.exit(1);
  }
  files.push(norm);
}

if (files.length === 0) {
  console.error('Archive contained no recognized baked world files.');
  process.exit(1);
}

const stage = mkdtempSync(join(tmpdir(), 'permagent-colab-import-'));
try {
  const extract = spawnSync('tar', ['-xzf', archivePath, '-C', stage], { encoding: 'utf8' });
  if (extract.status !== 0) {
    console.error('Failed to extract tar archive:', extract.stderr);
    process.exit(1);
  }

  // 2. Validate manifests and budgets.
  const worldFiles = files.filter((f) => f.startsWith('world/'));
  for (const rel of worldFiles) {
    const abs = join(stage, rel);
    if (rel === 'world/solar-forum.glb') {
      const size = statSync(abs).size;
      if (size >= MAX_GLB_BYTES) {
        throw new Error(`solar-forum.glb exceeds 20 MB budget (${size} bytes)`);
      }
    }
    if (rel.endsWith('hdr-manifest.json')) {
      const m = JSON.parse(readFileSync(abs, 'utf8'));
      if (m.schema !== 'permagent.forum.hdr-environment.v1') {
        throw new Error(`Invalid HDR manifest schema in ${rel}: ${m.schema}`);
      }
      if (!existsSync(join(dirname(abs), m.file))) {
        throw new Error(`HDR manifest ${rel} references missing file ${m.file}`);
      }
    }
    if (rel === 'world/lightmaps/habitat/manifest.json') {
      const m = JSON.parse(readFileSync(abs, 'utf8'));
      if (m.schema !== 'permagent.forum.habitat-lightmap.v1') {
        throw new Error(`Invalid habitat lightmap schema: ${m.schema}`);
      }
      for (const key of ['day', 'night', 'ao']) {
        if (!existsSync(join(dirname(abs), m[key]))) {
          throw new Error(`Habitat lightmap manifest missing ${key}: ${m[key]}`);
        }
      }
    }
    if (rel === 'world/lightmaps/forum/manifest.json') {
      const m = JSON.parse(readFileSync(abs, 'utf8'));
      if (m.schema !== 'permagent.forum.campus-lightmap.v1') {
        throw new Error(`Invalid campus lightmap schema: ${m.schema}`);
      }
      for (const key of ['day', 'night', 'ao']) {
        if (!existsSync(join(dirname(abs), m[key]))) {
          throw new Error(`Campus lightmap manifest missing ${key}: ${m[key]}`);
        }
      }
    }
  }

  let installedBytes = 0;
  for (const rel of worldFiles) {
    const src = join(stage, rel);
    const dst = join(PUBLIC_WORLD, rel.slice('world/'.length));
    const size = statSync(src).size;
    installedBytes += size;
    if (!dryRun) {
      mkdirSync(dirname(dst), { recursive: true });
      copyFileSync(src, dst);
    }
    console.log(`${dryRun ? '[dry-run] ' : ''}install ${rel} (${(size / 1024).toFixed(1)} KB)`);
  }

  if (!dryRun && worldFiles.includes('world/solar-forum.glb')) {
    const glbBytes = readFileSync(join(PUBLIC_WORLD, 'solar-forum.glb'));
    const rev = createHash('sha256').update(glbBytes).digest('hex').slice(0, 16);
    const revFile = resolve(ROOT, 'ui/command-center/src/components/world/forum/assetRevision.ts');
    writeFileSync(revFile, `export const FORUM_ASSET_REVISION = ${JSON.stringify(rev)};\n`);
    console.log(`Updated FORUM_ASSET_REVISION -> ${rev}`);
  }

  console.log(
    `${dryRun ? '[dry-run] ' : ''}Verified ${worldFiles.length} asset(s), total ${(installedBytes / (1024 * 1024)).toFixed(2)} MB.`,
  );
} finally {
  rmSync(stage, { recursive: true, force: true });
}
