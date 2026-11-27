/**
 * Rows for the chat model picker: one flat list, one row per model, grouped by
 * who makes it. Pure, so the ordering and de-duplication rules are testable.
 *
 * A row carries the exact provider id that selecting it sends; the id is never
 * shown. See docs/design/CHAT_WIDGET_REVIEW_2026-11-26.md section 1.3.
 */
import type { ProviderInfo } from './store';
import { describeModel } from '../components/settings/modelCatalog';
import { isChatSelectableModel } from './chatModelFilter';
import { groupByVendor, vendorLabel, vendorOf } from './providerGroups';

export type Tier = 'Most capable' | 'Balanced' | 'Fast' | 'Local & private';

export interface ChatModelRow {
  key: string;
  providerName: string;
  model: string;
  label: string;
  vendor: string;
  vendorLabel: string;
  tier: Tier;
  /** "Fast · 200K context · $1 / $5 per M tokens" */
  detail: string;
  custom: boolean;
  local: boolean;
  /** Loose search text: name, vendor, tier. The id is searched but never shown. */
  haystack: string;
}

export interface ChatModelGroup { vendor: string; label: string; rows: ChatModelRow[] }
export interface UnavailableProvider { name: string; label: string; reason: string }
export interface ChatModelList {
  inUse: ChatModelRow | null;
  groups: ChatModelGroup[];
  unavailable: UnavailableProvider[];
}

export const LOCAL_VENDOR = 'local-and-private';
const LOCAL_NAMES = new Set(['ollama', 'lmstudio', 'lm_studio', 'llamaswap', 'llama_swap', 'local']);

export function isLocalProvider(p: ProviderInfo): boolean {
  return p.local === true || p.engine === 'ollama' || LOCAL_NAMES.has(p.name);
}

export function tierOf(id: string, local: boolean): Tier {
  if (local) return 'Local & private';
  const s = id.toLowerCase();
  if (/(opus|fable|reasoner|-pro\b|pro-|\bo[13]\b|thinking)/.test(s)) return 'Most capable';
  if (/(haiku|mini|nano|flash|lite|small|instant)/.test(s)) return 'Fast';
  return 'Balanced';
}

function money(n: number): string {
  return `$${Number.isInteger(n) ? n : n.toFixed(2)}`;
}

function contextWord(n: number): string {
  if (n >= 1_000_000) return `${Math.round(n / 100_000) / 10}M`;
  return `${Math.round(n / 1000)}K`;
}

/** Canonical key: the date pin stripped, so a dated id and its alias are one model. */
export function modelKey(id: string): string {
  return id.toLowerCase().replace(/[-@](\d{8}|\d{4}-\d{2}-\d{2})$/, '').replace(/\./g, '-');
}

function buildRow(p: ProviderInfo, model: string, vendor: string): ChatModelRow {
  const local = isLocalProvider(p);
  const entry = describeModel(model);
  const tier = tierOf(model, local);
  const ctx = p.discoveredModels?.find(m => m.id === model)?.contextLimit
    ?? p.modelContextLimits?.[model] ?? null;
  const price = p.modelPrices?.[model];
  const parts: string[] = [tier];
  if (ctx) parts.push(`${contextWord(ctx)} context`);
  if (price?.longContext && price.contextThreshold) {
    parts.push(`≤${contextWord(price.contextThreshold)} prompt ${money(price.input)} / ${money(price.output)} · >${contextWord(price.contextThreshold)} ${money(price.longContext.input)} / ${money(price.longContext.output)} per M tokens`);
  } else if (price) parts.push(`${price.upperBound ? 'up to ' : ''}${money(price.input)} / ${money(price.output)} per M tokens`);
  else if (!local) parts.push('price not listed');
  const vLabel = local ? 'Local & private' : vendorLabel(vendor);
  return {
    key: `${p.name}\u0000${model}`,
    providerName: p.name,
    model,
    label: entry.label,
    vendor: local ? LOCAL_VENDOR : vendor,
    vendorLabel: vLabel,
    tier,
    detail: parts.join(' · '),
    custom: p.isCustom === true,
    local,
    haystack: `${entry.label} ${vLabel} ${tier} ${model}`.toLowerCase().replace(/[-_.\s@]/g, ''),
  };
}

export function buildChatModelList(
  providers: readonly ProviderInfo[],
  active: { provider: string | null; model: string | null },
  query = '',
): ChatModelList {
  const configured = providers.filter(p => p.isConfigured);
  const activeProvider = configured.find(p => p.name === active.provider);
  const activeVendor = activeProvider
    ? (isLocalProvider(activeProvider) ? LOCAL_VENDOR : vendorOf(activeProvider))
    : null;

  // One row per canonical model. Route preference: native before custom, then
  // the provider in use, then whichever has a published price.
  const best = new Map<string, { row: ChatModelRow; score: number }>();
  const unavailable: UnavailableProvider[] = providers.filter(p => !p.isConfigured).map(p => ({
    name: p.name, label: p.displayName, reason: 'Not set up',
  }));

  for (const group of groupByVendor(configured)) {
    for (const p of group.providers) {
      const models = p.knownModels.filter(isChatSelectableModel);
      if (models.length === 0) {
        unavailable.push({
          name: p.name,
          label: p.displayName,
          reason: isLocalProvider(p) ? 'Not reachable, or no models loaded' : 'No models listed',
        });
        continue;
      }
      for (const model of models) {
        const row = buildRow(p, model, group.vendor);
        const score = (row.custom ? 0 : 4) + (p.name === active.provider ? 2 : 0) + (p.modelPrices?.[model] ? 1 : 0);
        const k = `${row.vendor}\u0000${modelKey(model)}`;
        const prev = best.get(k);
        if (!prev || score > prev.score) best.set(k, { row, score });
      }
    }
  }

  const q = query.trim().toLowerCase().replace(/[-_.\s@]/g, '');
  const all = [...best.values()].map(v => v.row);
  let inUse: ChatModelRow | null = null;
  if (active.provider && active.model && activeProvider) {
    // The accepted route is endpoint-specific. Keep its exact provider even
    // when a native provider offers the same model id.
    inUse = buildRow(activeProvider, active.model, vendorOf(activeProvider));
  }

  const byVendor = new Map<string, ChatModelGroup>();
  for (const r of all.filter(r => !(inUse && !q && r.providerName === inUse.providerName && r.model === inUse.model)
    && (!q || r.haystack.includes(q)))) {
    if (!byVendor.has(r.vendor)) byVendor.set(r.vendor, { vendor: r.vendor, label: r.vendorLabel, rows: [] });
    byVendor.get(r.vendor)!.rows.push(r);
  }
  const groups = [...byVendor.values()];
  for (const g of groups) {
    g.rows.sort((a, b) => describeModel(b.model).rank - describeModel(a.model).rank || a.label.localeCompare(b.label));
  }
  // Active vendor first, then A-Z; Local & private after the cloud vendors.
  const rank = (g: ChatModelGroup) => (g.vendor === activeVendor ? 0 : g.vendor === LOCAL_VENDOR ? 2 : 1);
  groups.sort((a, b) => rank(a) - rank(b) || a.label.localeCompare(b.label));

  return { inUse, groups, unavailable };
}
