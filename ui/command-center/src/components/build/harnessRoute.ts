/**
 * What the Build tab's "Permagent" button will actually run on, BEFORE launch.
 *
 * Why (2026-11-06, flow-tests Area 3 B1): the button ran the harness on
 * `openai/gpt-5.4-mini` for a user whose model was `anthropic/claude-haiku-5-5`
 * ("not graduated as a coordinator"), while the launcher still said "routed
 * cheap models" and never named the substitute. The daemon already knows the
 * answer — `GET /config` → `resolved_routes.harness`, the coordinator gate's
 * decision — so the launcher and the statusline read it from there and say,
 * in words, which model starts, what it costs per Mtok, and whether it is the
 * one the user chose.
 */
import { useEffect, useState } from 'react';
import { fmtUsd } from '../../lib/costMeter';
import { api, type ResolvedModelRoute, type ResolvedWorkerRoute } from '../../lib/api';

export interface HarnessLaunchRoute extends ResolvedModelRoute {
  /** `provider/model` the coordinator starts on. */
  runs: string;
  declinedFallback: string | null;
  /** `provider/model` the user's config asked for, when the daemon reports it. */
  requested: string | null;
  /** True when what runs is not what the user chose. */
  differsFromChosen: boolean;
  /** e.g. `$0.75 in / $4.50 out per Mtok`, `local — no per-token price`. */
  price: string;
  /** The daemon's plain-words reason, when the route is not simply the configured one. */
  notice: string | null;
  /** Configured worker roles, one line each: `mechanical: ollama/qwen… (local …)`. */
  workers: string[];
}

// Chat and Harness share model_roles.rs precedence. Either key can
// explicitly disable the override, even when the other key is stale.
export function usesSessionModel(provider: string | null, model: string | null) {
  return [provider, model].some(key => ['session', 'off', 'none'].includes(key?.trim().toLowerCase() ?? ''));
}

const LOCAL_PROVIDERS = new Set(['ollama', 'lmstudio', 'llamacpp', 'local']);

/** Pure: a route's published price per million tokens, in words. */
export function formatPricePerMtok(
  provider: string,
  input: number | null | undefined,
  output: number | null | undefined,
): string {
  const i = typeof input === 'number' && Number.isFinite(input) && input >= 0 ? input : null;
  const o = typeof output === 'number' && Number.isFinite(output) && output >= 0 ? output : null;
  if (i !== null || o !== null) {
    return `${i === null ? 'unknown' : fmtUsd(i)} in / ${o === null ? 'unknown' : fmtUsd(o)} out per Mtok`;
  }
  if (LOCAL_PROVIDERS.has(provider.trim().toLowerCase())) return 'local — no per-token price';
  return 'no published price';
}

function slash(p: string | null | undefined, m: string | null | undefined): string | null {
  const provider = typeof p === 'string' ? p.trim() : '';
  const model = typeof m === 'string' ? m.trim() : '';
  return provider && model ? `${provider}/${model}` : null;
}

/** Pure: read `GET /config` into the launch route, or `null` on a daemon
 *  that predates the coordinator-gate projection. */
export function readHarnessLaunchRoute(cfg: unknown): HarnessLaunchRoute | null {
  const c = cfg as {
    resolved_routes?: Record<string, Partial<ResolvedModelRoute> | undefined>;
    harness_workers?: Partial<ResolvedWorkerRoute>[];
  } | null;
  const h = c?.resolved_routes?.['harness'];
  if (!h || typeof h.provider !== 'string' || typeof h.model !== 'string') return null;
  const runs = slash(h.provider, h.model);
  if (!runs) return null;
  const requested = slash(h.requested_provider, h.requested_model);
  const rawWorkers = c?.harness_workers;
  const workers = (Array.isArray(rawWorkers) ? rawWorkers : [])
    .filter((w): w is ResolvedWorkerRoute =>
      !!w && typeof w.role === 'string' && typeof w.provider === 'string' && typeof w.model === 'string')
    .map((w) => `${w.role}: ${w.provider}/${w.model} (${formatPricePerMtok(w.provider, w.input_usd_per_mtok, w.output_usd_per_mtok)})`);
  return {
    runs,
    provider: h.provider,
    model: h.model,
    source: typeof h.source === 'string' ? h.source : '',
    declinedFallback: typeof h.declined_fallback === 'string' ? h.declined_fallback.trim() || null : null,
    requested,
    // An older daemon without requested_* falls back to its source label.
    differsFromChosen: requested !== null ? requested !== runs : h.source === 'coordinator_fallback',
    price: formatPricePerMtok(h.provider, h.input_usd_per_mtok, h.output_usd_per_mtok),
    notice: typeof h.notice === 'string' && h.notice ? h.notice : null,
    workers,
  };
}

/** Pure: the one line shown beside the Permagent button and in the statusline. */
export function harnessLaunchLine(route: HarnessLaunchRoute): string {
  const base = `starts on ${route.runs} · ${route.price}`;
  if (route.differsFromChosen && route.requested) {
    return `${base} · not your chosen ${route.requested}`;
  }
  return base;
}

/** Pure: the longer tooltip text — line, reason, workers. */
export function harnessLaunchDetail(route: HarnessLaunchRoute): string {
  const lines = [`Coordinator ${harnessLaunchLine(route)}.`];
  if (route.notice) lines.push(route.notice);
  if (route.declinedFallback) lines.push(`Provider switch blocked: ${route.declinedFallback}.`);
  if (route.workers.length > 0) {
    lines.push(`Configured worker roles: ${route.workers.join('; ')}.`);
  } else {
    lines.push('No worker overrides reported.');
  }
  lines.push('Unassigned roles may be routed automatically when work is delegated.');
  return lines.join(' ');
}

/** `GET /config` once per mount (and again whenever `refreshKey` changes, e.g.
 *  after the user saves a new harness model) → the launch route. `null` until
 *  read, or on an old daemon / an unreachable one. */
export function useHarnessLaunchRoute(refreshKey?: number): HarnessLaunchRoute | null {
  const [route, setRoute] = useState<HarnessLaunchRoute | null>(null);
  useEffect(() => {
    let live = true;
    setRoute(null);
    // `Promise.resolve().then` so a missing/mocked `getConfig` rejects
    // instead of throwing inside the effect.
    Promise.resolve()
      .then(() => api.getConfig())
      .then((cfg) => { if (live) setRoute(readHarnessLaunchRoute(cfg)); })
      .catch(() => { /* unreadable config: the launcher keeps its static copy */ });
    return () => { live = false; };
  }, [refreshKey]);
  return route;
}
