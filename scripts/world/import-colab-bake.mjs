#!/usr/bin/env node
/**
 * Safely validate and install a `permagent-world-aaa-bake.tar.gz` bundle
 * produced on Google Colab into `ui/command-center/public/world/`.
 *
 * Security & contract checks (fail-closed across both BSD/macOS and GNU tar):
 * - Uses `tar -tvzf` mode prefixes to reject ANY non-regular/non-directory
 *   entry (symlinks, hardlinks, devices, FIFOs) and fails closed if line counts
 *   disagree with `tar -tzf`.
 * - Validates every entry path from `tar -tzf` against a strict allowlist
 *   (no absolute paths, no `..`, no backslashes) and extracts ONLY the exact
 *   verified raw entry names.
 * - Validates every manifest JSON schema, safe relative filenames, dimensions,
 *   appearance, and bounds before touching the local filesystem.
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
  lstatSync,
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
const MAX_HDR_BYTES = 12 * 1024 * 1024;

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

function isSafeFilename(file, extensions) {
  if (typeof file !== 'string' || file.length === 0 || file.length > 128) return false;
  if (
    file.includes('..') ||
    file.includes('/') ||
    file.includes('\\') ||
    file.includes(':') ||
    file.includes('?') ||
    file.includes('#')
  ) {
    return false;
  }
  const lower = file.toLowerCase();
  return extensions.some((ext) => lower.endsWith(ext) && lower.length > ext.length);
}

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

// 1. Inspect archive paths (`-tzf`, platform-independent) and file modes (`-tvzf`, fail-closed).
const namesRes = spawnSync('tar', ['-tzf', archivePath], { encoding: 'utf8' });
if (namesRes.status !== 0) {
  console.error('Failed to list tar archive:', namesRes.stderr);
  process.exit(1);
}
const verboseRes = spawnSync('tar', ['-tvzf', archivePath], { encoding: 'utf8' });
if (verboseRes.status !== 0) {
  console.error('Failed to inspect tar archive modes:', verboseRes.stderr);
  process.exit(1);
}

const nameLines = namesRes.stdout.split('\n').filter((l) => l.length > 0);
const verboseLines = verboseRes.stdout.split('\n').filter((l) => l.length > 0);
if (nameLines.length === 0 || nameLines.length !== verboseLines.length) {
  console.error(
    `Refusing archive: entry listing mismatch (names=${nameLines.length}, modes=${verboseLines.length})`,
  );
  process.exit(1);
}

const verifiedEntries = [];
for (let i = 0; i < nameLines.length; i++) {
  const rawName = nameLines[i];
  const vLine = verboseLines[i];
  const mode = vLine[0];
  if (mode !== '-' && mode !== 'd') {
    console.error(`Refusing non-regular file entry (${mode}): ${rawName}`);
    process.exit(1);
  }
  if (vLine.includes(' -> ')) {
    console.error(`Refusing link entry: ${rawName}`);
    process.exit(1);
  }
  const norm = rawName.replace(/^\.\//, '');
  if (norm.includes('..') || norm.startsWith('/') || norm.includes('\\') || norm.includes('\0')) {
    console.error(`Refusing unsafe path entry: ${rawName}`);
    process.exit(1);
  }
  if (mode === 'd' || norm.endsWith('/') || norm === '.' || norm === '') {
    continue;
  }
  if (!ALLOWED_PATTERNS.some((re) => re.test(norm))) {
    console.error(`Refusing unexpected archive entry outside allowlist: ${norm}`);
    process.exit(1);
  }
  verifiedEntries.push({ rawName, norm });
}

if (verifiedEntries.length === 0) {
  console.error('Archive contained no recognized baked world files.');
  process.exit(1);
}

const stage = mkdtempSync(join(tmpdir(), 'permagent-colab-import-'));
try {
  // Extract ONLY the explicitly verified regular-file entries (never unvalidated archive members).
  const extract = spawnSync(
    'tar',
    ['-xzf', archivePath, '-C', stage, '--', ...verifiedEntries.map((e) => e.rawName)],
    { encoding: 'utf8' },
  );
  if (extract.status !== 0) {
    console.error('Failed to extract verified tar entries:', extract.stderr);
    process.exit(1);
  }

  // 2. Validate every extracted file is a real regular file, plus manifest schemas and budgets.
  const worldFiles = verifiedEntries.map((e) => e.norm).filter((f) => f.startsWith('world/'));
  for (const rel of worldFiles) {
    const abs = join(stage, rel);
    const lst = lstatSync(abs);
    if (!lst.isFile() || lst.isSymbolicLink()) {
      throw new Error(`Extracted entry is not a regular file: ${rel}`);
    }
    if (rel === 'world/solar-forum.glb') {
      if (lst.size >= MAX_GLB_BYTES) {
        throw new Error(`solar-forum.glb exceeds 20 MB budget (${lst.size} bytes)`);
      }
    }
    if (rel.endsWith('/sky.hdr')) {
      if (lst.size >= MAX_HDR_BYTES) {
        throw new Error(`${rel} exceeds 12 MB budget (${lst.size} bytes)`);
      }
    }
    if (rel.endsWith('hdr-manifest.json')) {
      const expectedAppearance = rel.includes('/day/') ? 'day' : 'night';
      const m = JSON.parse(readFileSync(abs, 'utf8'));
      if (m.schema !== 'permagent.forum.hdr-environment.v1') {
        throw new Error(`Invalid HDR manifest schema in ${rel}: ${m.schema}`);
      }
      if (m.appearance !== expectedAppearance) {
        throw new Error(`HDR manifest ${rel} appearance mismatch: ${m.appearance}`);
      }
      if (!isSafeFilename(m.file, ['.hdr'])) {
        throw new Error(`HDR manifest ${rel} has unsafe file name: ${String(m.file)}`);
      }
      if (
        !Number.isInteger(m.width) || m.width < 64 || m.width > 8192 ||
        !Number.isInteger(m.height) || m.height < 32 || m.height > 4096
      ) {
        throw new Error(`HDR manifest ${rel} has invalid dimensions`);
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
      const b = m.bounds;
      if (
        !b ||
        typeof b.minX !== 'number' || typeof b.maxX !== 'number' ||
        typeof b.minZ !== 'number' || typeof b.maxZ !== 'number' ||
        !Number.isFinite(b.minX) || !Number.isFinite(b.maxX) ||
        !Number.isFinite(b.minZ) || !Number.isFinite(b.maxZ) ||
        b.maxX <= b.minX || b.maxZ <= b.minZ
      ) {
        throw new Error('Habitat lightmap manifest has invalid bounds');
      }
      for (const key of ['day', 'night', 'ao']) {
        if (!isSafeFilename(m[key], ['.webp', '.png'])) {
          throw new Error(`Habitat lightmap manifest has unsafe ${key}: ${String(m[key])}`);
        }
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
        if (!isSafeFilename(m[key], ['.webp', '.png'])) {
          throw new Error(`Campus lightmap manifest has unsafe ${key}: ${String(m[key])}`);
        }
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
