#!/usr/bin/env node
/**
 * Export AGENT_LOOK (world/shared/agentLook.ts) as JSON for the Blender asset lane
 * (assets/world/agents-v4). The runtime table is the single source; the asset
 * scripts read this file and never hold an agent hex of their own.
 *
 * Usage: node scripts/export-agent-look.mjs [output.json]
 * Default output: <repo>/assets/world/agents-v4/agent-look.json
 */
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { build } from 'esbuild';

const here = dirname(fileURLToPath(import.meta.url));
const source = resolve(here, '../src/components/world/shared/agentLook.ts');
const defaultOut = resolve(here, '../../../assets/world/agents-v4/agent-look.json');

/** Bundle the TS table (and its palette import) once, import it, and build the plain JSON payload. */
export async function buildAgentLookExport() {
  const dir = mkdtempSync(join(tmpdir(), 'agent-look-'));
  try {
    const outfile = join(dir, 'agentLook.mjs');
    await build({ entryPoints: [source], bundle: true, format: 'esm', platform: 'node', outfile, logLevel: 'silent' });
    const m = await import(pathToFileURL(outfile).href);
    return {
      version: m.AGENT_LOOK_VERSION,
      source: 'ui/command-center/src/components/world/shared/agentLook.ts',
      order: [...m.AGENT_LOOK_IDS],
      neutrals: { ...m.SHARED_NEUTRALS },
      opticFlags: { ...m.OPTIC_FLAG },
      agents: JSON.parse(JSON.stringify(m.AGENT_LOOK)),
    };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export async function exportAgentLook(outPath = defaultOut) {
  const payload = await buildAgentLookExport();
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, `${JSON.stringify(payload, null, 2)}\n`);
  return { outPath, payload };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const out = process.argv[2] ? resolve(process.argv[2]) : defaultOut;
  const { outPath, payload } = await exportAgentLook(out);
  console.log(`agent-look ${payload.version}: ${payload.order.length} agents -> ${outPath}`);
}
