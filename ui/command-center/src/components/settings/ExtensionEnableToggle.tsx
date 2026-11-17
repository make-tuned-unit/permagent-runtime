/**
 * An enable switch for a Settings → Tools row.
 *
 * The 2026-11-17 audit found Settings → Tools shows an "Enabled"/"Off" label
 * with no control, so a default-off extension could only be switched on by
 * asking the agent. This is the minimal working switch, for the extensions in
 * TOGGLEABLE_EXTENSIONS only — today Image generation (`media`, default off
 * because every call is paid). Widening it to every row is a separate change
 * with its own per-extension decisions (audit P4).
 *
 * It re-posts the entry `GET /config/extensions` returned with `enabled`
 * flipped — the same config entry the daemon's migrations seed — so nothing
 * else about the extension changes. The setting applies to chats started
 * after the flip; a chat already open keeps the extension set it began with.
 */

import { api } from '../../lib/api';
import { Toggle } from '../common/Toggle';
import type { ToolExtension } from './SettingsView';

export const TOGGLEABLE_EXTENSIONS: ReadonlySet<string> = new Set(['media']);

export function ExtensionEnableToggle({ ext, onChanged }: { ext: ToolExtension; onChanged: () => void }) {
  if (!TOGGLEABLE_EXTENSIONS.has(ext.name) || ext.type !== 'platform') return null;
  const name = (ext.display_name ?? '').trim() || ext.name;
  return (
    <Toggle
      on={ext.enabled}
      label={`Enable ${name} (applies to new chats)`}
      onChange={async (next) => {
        await api.addExtension({
          name: ext.name,
          enabled: next,
          config: {
            type: 'platform',
            name: ext.name,
            description: ext.description ?? '',
            display_name: ext.display_name ?? null,
            bundled: ext.bundled ?? true,
            available_tools: ext.available_tools ?? [],
          },
        });
        onChanged();
        return true;
      }}
    />
  );
}
