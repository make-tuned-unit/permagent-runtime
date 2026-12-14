/** @vitest-environment jsdom
 *
 * Image generation is default-off, and the audit found Settings → Tools had no
 * working switch — so without this the user could only ask the agent to turn
 * it on. The switch re-posts the listed entry with `enabled` flipped.
 */
import { act } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';

const { addExtension } = vi.hoisted(() => ({ addExtension: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: { addExtension } }));

import { ExtensionEnableToggle } from './ExtensionEnableToggle';
import type { ToolExtension } from './SettingsView';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const media: ToolExtension = {
  enabled: false, type: 'platform', name: 'media', display_name: 'Image generation',
  description: 'Make one new image from a text prompt', bundled: true, available_tools: [],
};

let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  host = document.createElement('div'); document.body.appendChild(host); root = createRoot(host);
  addExtension.mockReset().mockResolvedValue('Updated extension media');
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

describe('ExtensionEnableToggle', () => {
  it('turns Image generation on by re-posting its config entry', async () => {
    const onChanged = vi.fn();
    await act(async () => { root.render(<ExtensionEnableToggle ext={media} onChanged={onChanged} />); });
    const sw = host.querySelector('[role="switch"]') as HTMLElement;
    expect(sw.getAttribute('aria-checked')).toBe('false');
    expect(sw.getAttribute('aria-label')).toContain('Image generation');
    await act(async () => { sw.click(); });
    expect(addExtension).toHaveBeenCalledWith({
      name: 'media',
      enabled: true,
      config: {
        type: 'platform', name: 'media', description: 'Make one new image from a text prompt',
        display_name: 'Image generation', bundled: true, available_tools: [],
      },
    });
    expect(onChanged).toHaveBeenCalled();
  });

  it('renders nothing for an extension it does not own', async () => {
    await act(async () => {
      root.render(<ExtensionEnableToggle ext={{ ...media, name: 'developer', display_name: 'Developer' }} onChanged={vi.fn()} />);
    });
    expect(host.querySelector('[role="switch"]')).toBeNull();
  });
});
