/** @vitest-environment jsdom
 *
 * Settings tests a new key or reference before it stores it, and says what the
 * test proved.
 */
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const m = vi.hoisted(() => ({
  calls: [] as string[],
  checkProvider: vi.fn(),
  upsertConfig: vi.fn(),
  setSecretSource: vi.fn(),
  setDefaultProvider: vi.fn(),
}));

vi.mock('../../lib/api', () => ({
  api: {
    checkProvider: m.checkProvider,
    upsertConfig: m.upsertConfig,
    setSecretSource: m.setSecretSource,
    getProviderModels: async () => ['acme-swift'],
  },
  apiFetch: vi.fn(async (endpoint: string) => { throw new Error(`unexpected fetch ${endpoint}`); }),
}));
vi.mock('./ModelFreshness', () => ({ ModelFreshness: () => null }));

import { ConfigureProviderModal } from './ConfigureProviderModal';
import { useCommandCenter, type ProviderInfo } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const provider = {
  name: 'acme', displayName: 'Acme AI', defaultModel: 'acme-swift', knownModels: ['acme-swift'],
  isConfigured: true, isDefault: false,
  configKeys: [{ name: 'ACME_API_KEY', required: true, secret: true }],
} as unknown as ProviderInfo;

let container: HTMLDivElement;
let root: Root;
const onClose = vi.fn();

beforeEach(async () => {
  m.calls.length = 0;
  m.checkProvider.mockReset().mockImplementation(async () => { m.calls.push('check'); return { live: true, model: 'acme-swift' }; });
  m.upsertConfig.mockReset().mockImplementation(async (key: string, value: string) => { m.calls.push(`store ${key}=${value}`); });
  m.setSecretSource.mockReset().mockImplementation(async (key: string, source: string | null) => { m.calls.push(`source ${key}=${source}`); });
  m.setDefaultProvider.mockReset().mockImplementation(async () => { m.calls.push('default'); return true; });
  useCommandCenter.setState({ setDefaultProvider: m.setDefaultProvider as never });
  onClose.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () => { root.render(<ConfigureProviderModal provider={provider} onClose={onClose} />); });
});
afterEach(() => { act(() => root.unmount()); container.remove(); });

const text = () => document.body.textContent ?? '';
const button = (label: string) =>
  [...document.body.querySelectorAll('button')].find(b => b.textContent?.trim() === label);
const settle = async () => { for (let i = 0; i < 30; i += 1) await Promise.resolve(); };
const press = async (label: string) => {
  const el = button(label);
  if (!el) throw new Error(`no button ${label}: ${text()}`);
  await act(async () => { el.click(); await settle(); });
};
const chooseSource = async (kind: string) => {
  const source = document.body.querySelector('select') as HTMLSelectElement;
  await act(async () => { source.value = kind; source.dispatchEvent(new Event('change', { bubbles: true })); });
};
const type = async (selector: string, value: string) => {
  const input = document.body.querySelector(selector) as HTMLInputElement;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => { setter.call(input, value); input.dispatchEvent(new Event('input', { bubbles: true })); });
};

describe('ConfigureProviderModal', () => {
  it('tests a typed key, then stores it, then makes the provider the default', async () => {
    await type('input[type="password"]', 'new-key');
    expect(button('Test connection')).toBeUndefined();
    await press('Test & save');
    expect(m.checkProvider).toHaveBeenCalledWith('acme', 'new-key', '');
    expect(m.calls).toEqual(['check', 'store ACME_API_KEY=new-key', 'default']);
    expect(onClose).toHaveBeenCalled();
  });

  it('stores nothing when the key is rejected', async () => {
    m.checkProvider.mockRejectedValue(new Error("Provider 'acme' check failed: The provider rejected this key."));
    await type('input[type="password"]', 'bad-key');
    await press('Test & save');
    expect(m.calls).toEqual([]);
    expect(text()).toContain('The provider rejected this key. Your saved key was not changed.');
    expect(onClose).not.toHaveBeenCalled();
  });

  it('stores the rejected key without a test when the person insists', async () => {
    m.checkProvider.mockRejectedValue(new Error("Provider 'acme' check failed: The provider rejected this key."));
    await type('input[type="password"]', 'bad-key');
    expect(button('Save anyway')).toBeUndefined();
    await press('Test & save');
    await press('Save anyway');
    expect(m.checkProvider).toHaveBeenCalledTimes(1);
    expect(m.calls).toEqual(['store ACME_API_KEY=bad-key', 'default']);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('offers "Save anyway" only for what was rejected', async () => {
    m.checkProvider.mockRejectedValue(new Error("Provider 'acme' check failed: The provider rejected this key."));
    await type('input[type="password"]', 'bad-key');
    await press('Test & save');
    expect(button('Save anyway')).toBeDefined();
    await type('input[type="password"]', 'other-key');
    expect(button('Save anyway')).toBeUndefined();
  });

  it('stores nothing when the window is closed during the test', async () => {
    let answer: (result: unknown) => void = () => {};
    m.checkProvider.mockReturnValue(new Promise(resolve => { answer = resolve; }));
    await type('input[type="password"]', 'new-key');
    await press('Test & save');
    const field = document.body.querySelector<HTMLInputElement>('input[type="password"]')!;
    expect(field.readOnly).toBe(true);
    await press('Cancel');
    await act(async () => { answer({ live: true, model: 'acme-swift' }); await settle(); });
    expect(m.calls).toEqual([]);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('puts the reference back when the typed key cannot be stored', async () => {
    const reference = 'op://Private/Acme/key';
    const secretSources = {
      defaultSource: 'keychain', backends: [],
      keys: [{ key: 'ACME_API_KEY', kind: 'onepassword', label: '1Password', reference }],
    };
    await act(async () => {
      root.render(<ConfigureProviderModal provider={provider} onClose={onClose} secretSources={secretSources} />);
    });
    await chooseSource('keychain');
    m.upsertConfig.mockRejectedValue(new Error('The keychain refused.'));
    await type('input[type="password"]', 'new-key');
    await press('Test & save');
    expect(m.calls).toEqual(['check', 'source ACME_API_KEY=null', `source ACME_API_KEY=${reference}`]);
    expect(text()).toContain('The keychain refused. Nothing was changed.');
    expect(onClose).not.toHaveBeenCalled();
  });

  it('puts the setting back when the answer to its change was lost', async () => {
    m.setSecretSource.mockImplementationOnce(async (key: string, source: string | null) => {
      m.calls.push(`source ${key}=${source}`);
      throw new Error('The connection was lost.');
    });
    await chooseSource('onepassword');
    await type('input[type="text"]', 'op://Private/Acme/key');
    await press('Test & save');
    expect(m.calls).toEqual(['check', 'source ACME_API_KEY=op://Private/Acme/key', 'source ACME_API_KEY=null']);
    expect(text()).toContain('The connection was lost. Nothing was changed.');
    expect(onClose).not.toHaveBeenCalled();
  });

  it('stores a key that could not be confirmed, and stays open to say so', async () => {
    m.checkProvider.mockResolvedValue({ live: false, model: 'acme-swift', models_available: 0, note: 'The provider could not be reached.' });
    await type('input[type="password"]', 'new-key');
    await press('Test & save');
    expect(m.calls).toEqual(['store ACME_API_KEY=new-key', 'default']);
    expect(text()).toContain("Saved, but it couldn't be confirmed live: The provider could not be reached.");
    expect(onClose).not.toHaveBeenCalled();
    expect(button('Done')).toBeDefined();
  });

  it('tests a new password manager reference before using it', async () => {
    await chooseSource('onepassword');
    await type('input[type="text"]', 'op://Private/Acme/key');
    await press('Test & save');
    expect(m.checkProvider).toHaveBeenCalledWith('acme', '', 'op://Private/Acme/key');
    expect(m.calls).toEqual(['check', 'source ACME_API_KEY=op://Private/Acme/key', 'default']);
  });

  it('says what the test of the stored key proved', async () => {
    m.checkProvider.mockResolvedValue({ live: false, model: 'acme-swift', models_available: 0, note: 'The provider offers no list of models.' });
    await press('Test connection');
    expect(text()).toContain("Couldn't be confirmed live: The provider offers no list of models.");
    expect(text()).not.toContain('Saved');
  });
});
