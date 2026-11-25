import { useState, useEffect } from 'react';
import { useCommandCenter, type ProviderInfo } from '../../lib/store';
import { ProviderModelPicker } from '../settings/ProviderModelPicker';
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
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const setDefaultProvider = useCommandCenter(s => s.setDefaultProvider);
  /** The model the daemon refused. `setDefaultProvider` used to swallow the
   *  error, so the menu closed and the label stayed on the old model with
   *  nothing on screen saying the switch had not happened. */
  const { colors } = useTheme();
  const [switchError, setSwitchError] = useState<{ provider: string; model: string } | null>(null);

  // Keep retrying while empty: opening chat during daemon boot left the
  // picker permanently on "no model" (the single fetch failed and nothing
  // re-triggered it). The interval dissolves as soon as providers land.
  useEffect(() => {
    if (providers.length > 0) return;
    loadProviders();
    const id = setInterval(loadProviders, 5000);
    return () => clearInterval(id);
  }, [providers.length, loadProviders]);

  const defaultProvider = providers.find(p => p.isDefault);
  const selectedProvider = defaultProvider?.name ?? null;
  const displayModel = storeModel || defaultProvider?.defaultModel || null;

  const handleSelect = async (providerName: string, model: string) => {
    setSwitchError(null);
    const ok = await setDefaultProvider(providerName, model);
    if (!ok) setSwitchError({ provider: providerName, model });
  };

  return <div>
    <ProviderModelPicker value={{ provider: selectedProvider, model: displayModel }} compact onChange={v => void handleSelect(v.provider, v.model)} aria-label="Choose chat provider and model" />
    {switchError && <div role="alert" className="text-right" style={{ fontSize: textSize.micro, color: colors.danger }}>Couldn't switch to {switchError.provider}/{switchError.model}. Current: {selectedProvider ?? 'default'}/{displayModel ?? 'no model'}.</div>}
  </div>;
}
