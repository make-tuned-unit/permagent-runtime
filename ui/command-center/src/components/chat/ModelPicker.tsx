import { useState, useEffect } from 'react';
import { api } from '../../lib/api';
import { useCommandCenter, type ProviderInfo } from '../../lib/store';
import { ChatModelPicker } from './ChatModelPicker';
import type { ChatModelRow } from '../../lib/chatModelRows';
import { describeModel } from '../settings/modelCatalog';
import { isChatSelectableModel } from '../../lib/chatModelFilter';
import { groupByVendor } from '../../lib/providerGroups';
import { textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export type PickerModel = {
  /** The exact provider id; this is what selecting the row sends. */
  providerName: string;
  displayName: string;
  model: string;
  /** Group key: a custom entry shares its vendor with the native provider. */
  vendor: string;
  isCustom: boolean;
};

export function filterConfiguredModels(providers: ProviderInfo[], query: string): PickerModel[] {
  const q = query.trim().toLowerCase();
  const configured = providers.filter(p => p.isConfigured);
  const out: PickerModel[] = [];
  // Walk vendor groups so a custom entry's models follow its native provider's
  // instead of landing wherever the daemon listed the id.
  for (const group of groupByVendor(configured)) {
    for (const p of group.providers) {
      for (const model of p.knownModels.filter(isChatSelectableModel)) {
        if (
          !q
          || p.name.toLowerCase().includes(q)
          || p.displayName.toLowerCase().includes(q)
          || model.toLowerCase().includes(q)
        ) {
          out.push({ providerName: p.name, displayName: p.displayName, model, vendor: group.vendor, isCustom: p.isCustom === true });
        }
      }
    }
  }
  return out;
}

export function ModelPicker() {
  const providers = useCommandCenter(s => s.providers);
  const storeModel = useCommandCenter(s => s.currentModel);
  const route = useCommandCenter(s => s.chatResolvedRoute);
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const setChatRoute = useCommandCenter(s => s.setChatRoute);
  const { colors } = useTheme();
  const [switchError, setSwitchError] = useState<{ to: string; still: string } | null>(null);

  // Keep retrying while empty: opening chat during daemon boot left the
  // picker permanently on "no model". The interval dissolves once providers land.
  useEffect(() => {
    if (providers.length > 0) return;
    loadProviders();
    const id = setInterval(loadProviders, 5000);
    return () => clearInterval(id);
  }, [providers.length, loadProviders]);

  // What chat actually runs on: the chat route the daemon resolved (the same
  // one the phone writes), else the global default.
  const defaultProvider = providers.find(p => p.isDefault);
  const active = route?.provider && route?.model
    ? { provider: route.provider, model: route.model }
    : { provider: defaultProvider?.name ?? null, model: storeModel || defaultProvider?.defaultModel || null };

  const handleSelect = async (row: ChatModelRow) => {
    setSwitchError(null);
    const was = describeModel(active.model ?? '').label;
    const ok = await setChatRoute(row.providerName, row.model);
    if (!ok) setSwitchError({ to: row.label, still: was });
  };

  const handleRefresh = async () => {
    const result = await api.refreshProviderModels();
    if (result.available && !result.busy) {
      await loadProviders();
    }
    return result;
  };

  return <div>
    <ChatModelPicker
      providers={providers}
      active={active}
      onSelect={row => void handleSelect(row)}
      onRefresh={handleRefresh}
      aria-label="Choose chat model"
    />
    {switchError && <div role="alert" className="text-right" style={{ fontSize: textSize.micro, color: colors.danger }}>Couldn't switch to {switchError.to}. Still using {switchError.still}.</div>}
  </div>;
}
