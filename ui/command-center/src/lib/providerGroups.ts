/**
 * Group the daemon's provider ids by who makes the models.
 *
 * `/config/providers` returns one row per provider id, so a user-defined entry
 * such as `custom_anthropic_haiku55` (display name "Anthropic - Haiku 5.5") used
 * to get a section of its own beside the native Anthropic one. The daemon now
 * sends `vendor`, `engine` and `is_custom`; this groups on `vendor` and nests the
 * custom entries after the native ones. It only reorders and groups: a row still
 * carries its exact provider id, and that exact id is what selecting it sends.
 *
 * A daemon that predates the fields sends no `vendor`; each provider is then its
 * own group, which is the old behaviour.
 */
import type { ProviderInfo } from './store';

export interface VendorGroup {
  /** Lower-case vendor key: `anthropic`, `openai`, `deepseek`... */
  vendor: string;
  /** What to call the group: the native provider's name, else a tidy vendor name. */
  label: string;
  /** Native providers first, then custom ones, each in the order given. */
  providers: ProviderInfo[];
}

const VENDOR_LABELS: Record<string, string> = {
  anthropic: 'Anthropic',
  openai: 'OpenAI',
  deepseek: 'DeepSeek',
  openrouter: 'OpenRouter',
  google: 'Google',
  xai: 'xAI',
  mistral: 'Mistral',
  groq: 'Groq',
  together: 'Together',
  ollama: 'Ollama',
  moonshot: 'Moonshot',
  zai: 'Z.ai',
  qwen: 'Qwen',
};

export function vendorOf(provider: Pick<ProviderInfo, 'name' | 'vendor'>): string {
  const v = provider.vendor?.trim();
  return (v ? v : provider.name).toLowerCase();
}

export function vendorLabel(vendor: string): string {
  return VENDOR_LABELS[vendor] ?? vendor.charAt(0).toUpperCase() + vendor.slice(1);
}

/** Whether a provider is a user-defined entry nested under its vendor. */
export function isCustomProvider(provider: Pick<ProviderInfo, 'isCustom'>): boolean {
  return provider.isCustom === true;
}

export function groupByVendor(providers: readonly ProviderInfo[]): VendorGroup[] {
  const order: string[] = [];
  const byVendor = new Map<string, ProviderInfo[]>();
  for (const p of providers) {
    const key = vendorOf(p);
    if (!byVendor.has(key)) {
      byVendor.set(key, []);
      order.push(key);
    }
    byVendor.get(key)!.push(p);
  }
  return order.map(vendor => {
    const members = byVendor.get(vendor)!;
    const native = members.filter(p => !isCustomProvider(p));
    const custom = members.filter(isCustomProvider);
    return {
      vendor,
      label: native[0]?.displayName ?? vendorLabel(vendor),
      providers: [...native, ...custom],
    };
  });
}
