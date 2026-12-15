/** @vitest-environment jsdom */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

const api = vi.hoisted(() => ({
  getPacks: vi.fn(),
  applyPacks: vi.fn(),
}));

vi.mock('../../lib/api', () => ({ api }));

import { useCommandCenter } from '../../lib/store';
import { RoleRoutingPrompt } from './RoleRoutingPrompt';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  api.getPacks.mockReset();
  api.applyPacks.mockReset();
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe('RoleRoutingPrompt', () => {
  it.each(['banner', 'compact'] as const)('opens Settings from %s without persisting unseen routes', async variant => {
    api.getPacks.mockResolvedValue({
      prompt: true,
      configured: [],
      recommendation: {
        considered: ['anthropic/claude-opus-4-6', 'ollama/qwen3'],
        recommendations: [
          { role: 'orchestrate', provider: 'anthropic', model: 'claude-opus-4-6' },
          { role: 'mechanical', provider: 'ollama', model: 'qwen3' },
        ],
      },
    });

    const navigate = vi.spyOn(useCommandCenter.getState(), 'setPendingSettingsSection');
    const open = vi.spyOn(useCommandCenter.getState(), 'setActivePanel');
    await act(async () => { root.render(<RoleRoutingPrompt variant={variant} />); });
    const button = container.querySelector('button')!;
    expect(button.textContent).toBe('Review routing');
    await act(async () => { button.click(); });
    expect(navigate).toHaveBeenCalledWith('models');
    expect(open).toHaveBeenCalledWith('settings');
    expect(api.applyPacks).not.toHaveBeenCalled();
    vi.restoreAllMocks();
  });

  it('renders nothing when routing is already configured', async () => {
    api.getPacks.mockResolvedValue({
      prompt: false,
      configured: [{ role: 'edit', provider: 'openai', model: 'gpt-5.4' }],
      recommendation: { considered: [], recommendations: [] },
    });

    await act(async () => { root.render(<RoleRoutingPrompt />); });
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });

    expect(container.textContent).toBe('');
  });
});

describe('Worker routing review in Settings', () => {
  const pin = { role: 'edit', provider: 'custom', model: 'editor' };
  const eligible = { role: 'mechanical', provider: 'ollama', model: 'small' };
  const preview = {
    prompt: false,
    can_fill_unconfigured: true,
    configured: [pin],
    recommendation: {
      considered: ['openai/mid', 'ollama/small'],
      unknown_models: ['custom/editor'],
      excluded_models: ['custom/unpriced'],
      estimated_models: ['ollama/small'],
      recommendations: [
        { role: 'edit', provider: 'openai', model: 'mid', floor_met: true, blended_cost_per_mtok: 3.5 },
        { ...eligible, floor_met: true, reason: 'Lowest cost above the threshold', blended_cost_per_mtok: 0 },
        { role: 'review', provider: 'openai', model: 'mid', floor_met: false, warnings: ['Verification may be unreliable'] },
        { role: 'local', provider: '  ', model: 'missing', floor_met: true, reason: 'No on-device model' },
      ],
    },
  };
  const applyButton = () => container.querySelector<HTMLButtonElement>('[data-testid="apply-role-routing"]');

  it('shows pins, candidate evidence and price uncertainty and only sends reviewed eligible triples', async () => {
    api.getPacks.mockResolvedValueOnce(preview).mockResolvedValue({ ...preview, configured: [pin, eligible] });
    api.applyPacks.mockResolvedValue({ applied: [eligible] });
    await act(async () => { root.render(<RoleRoutingPrompt variant="settings" />); });
    await act(async () => { container.querySelector('summary')!.click(); });
    for (const label of ['Saved', 'custom/editor', 'Alternative · openai/mid · $3.50 reference', 'Only mechanical', '$0.00 reference',
      'Reference price unknown', 'Below requirements', 'No on-device model', 'Lowest cost above the threshold',
      'Estimated from the model family', 'Verification may be unreliable', 'Missing benchmark data · custom/editor', 'unsupported tools · custom/unpriced']) {
      expect(container.textContent).toContain(label);
    }
    expect(applyButton()?.textContent).toBe('Fill 1 unconfigured role');
    await act(async () => { applyButton()!.click(); });
    expect(api.applyPacks).toHaveBeenCalledWith([eligible]);
    expect(api.getPacks).toHaveBeenCalledTimes(2);
    expect(applyButton()).toBeNull();
    expect(container.textContent).toContain('Saved routing for mechanical');
  });

  it('displays a stale preview conflict and reloads the map without retrying a write', async () => {
    api.getPacks.mockResolvedValueOnce(preview).mockResolvedValue({ ...preview, configured: [pin, eligible] });
    api.applyPacks.mockRejectedValue(new Error('Recommendations changed'));
    await act(async () => { root.render(<RoleRoutingPrompt variant="settings" />); });
    await act(async () => { applyButton()!.click(); });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('Recommendations changed');
    expect(applyButton()).toBeNull();
    expect(api.applyPacks).toHaveBeenCalledTimes(1);
  });

  it('keeps unguarded older daemon recommendations read-only', async () => {
    api.getPacks.mockResolvedValue({ ...preview, can_fill_unconfigured: undefined, prompt: true });
    await act(async () => { root.render(<RoleRoutingPrompt variant="settings" />); });
    expect(container.textContent).toContain('Update the daemon');
    expect(applyButton()).toBeNull();
  });
});
