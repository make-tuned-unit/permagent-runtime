/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { readConfig, upsertConfig } = vi.hoisted(() => ({
  readConfig: vi.fn(),
  upsertConfig: vi.fn(),
}));

vi.mock('../../lib/api', () => ({ api: { readConfig, upsertConfig } }));
vi.mock('../../stores/identityStore', () => ({
  useIdentityStore: { getState: () => ({ refresh: vi.fn() }) },
}));

vi.mock('../../lib/store', () => ({ navigateToTool: vi.fn(() => false) }));
vi.mock('../../services/verifiedAgentEnrollment', () => ({ loadVerifiedGroups: vi.fn(async () => []) }));

import { OnChainIdentitySection, PermagentIdentitySection } from './OnChainIdentitySection';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  readConfig.mockReset().mockResolvedValue(null);
  upsertConfig.mockReset().mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render() {
  await act(async () => { root.render(<OnChainIdentitySection />); });
  await act(async () => { await Promise.resolve(); });
}

function input(label: string): HTMLInputElement {
  const row = [...container.querySelectorAll('.pa-set-row')]
    .find(el => el.querySelector('.pa-set-row-label')?.textContent?.includes(label));
  const field = row?.querySelector<HTMLInputElement>('input');
  if (!field) throw new Error(`Missing identity input: ${label}`);
  return field;
}

function change(field: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  setter.call(field, value);
  field.dispatchEvent(new Event('input', { bubbles: true }));
}

describe('Settings → Persona → On-chain identity', () => {
  it('writes the opt-in slug and complete contract set through their config keys', async () => {
    await render();
    const address = `0x${'a'.repeat(40)}`;
    act(() => {
      change(input('chitin.id slug'), 'ada.agent');
      change(input('Soul token contract'), address);
      change(input('Soul token id'), '12');
      change(input('Passport contract'), address);
      change(input('Passport token id'), '34');
      change(input('Owner wallet'), address);
    });
    const save = [...container.querySelectorAll('button')].find(b => b.textContent?.includes('Save')) as HTMLButtonElement;
    expect(save.disabled).toBe(false);
    await act(async () => { save.click(); });

    expect(upsertConfig).toHaveBeenNthCalledWith(1, 'identity_chitin_slug', 'ada.agent');
    expect(upsertConfig).toHaveBeenNthCalledWith(2, 'identity_chain', {
      sbt_contract: address, passport_contract: address, owner: address,
      sbt_token_id: '12', passport_token_id: '34',
    });
    expect([...container.querySelectorAll('button')].find(b => b.textContent?.includes('Save'))?.disabled).toBe(true);
  });

  it('rejects malformed contract data before issuing any config write', async () => {
    await render();
    act(() => change(input('chitin.id slug'), 'not a slug'));
    const save = [...container.querySelectorAll('button')].find(b => b.textContent?.includes('Save')) as HTMLButtonElement;
    await act(async () => { save.click(); });

    expect(container.querySelector('[role="alert"]')?.textContent).toContain('slug may only use');
    expect(upsertConfig).not.toHaveBeenCalled();
  });
});

it('shows local enrollment first and only loads legacy settings on request', async () => {
  await act(async () => root.render(<PermagentIdentitySection />));
  expect(container.textContent).toContain('Permagent ID');
  expect(container.textContent).toContain('No groups');
  expect(readConfig).not.toHaveBeenCalled();
  const open = [...container.querySelectorAll('button')].find(b => b.textContent === 'Open Agora')!;
  act(() => open.click());
  expect(container.textContent).toContain('World is missing');
  const disclosure = [...container.querySelectorAll('details')].find(el =>
    el.querySelector('summary')?.textContent?.includes('Legacy on-chain identity'))!;
  await act(async () => {
    disclosure.open = true;
    disclosure.dispatchEvent(new Event('toggle'));
  });
  expect(readConfig).toHaveBeenCalledTimes(2);
  expect(input('chitin.id slug')).toBeTruthy();
});

it('refuses to overwrite existing legacy links after a failed read', async () => {
  readConfig.mockRejectedValueOnce(new Error('unavailable'));
  await render();
  expect(container.textContent).toContain('saved links are unchanged');
  expect(container.querySelector('input')).toBeNull();
  await act(async () => container.querySelector('button')!.click());
  expect(input('chitin.id slug')).toBeTruthy();
  expect(upsertConfig).not.toHaveBeenCalled();
});

describe('Settings → Persona → Agent passports', () => {
  const issuer = 'permagent.passport.v1.issuer';
  const pin = 'sha256:' + 'A'.repeat(43);
  const replacement = 'sha256:' + 'Q'.repeat(43);
  const button = (text: string) => {
    const found = [...container.querySelectorAll('button')].find(b => b.textContent?.includes(text));
    if (!found) throw new Error(`Missing button ${text}`);
    return found;
  };
  const confirm = () => act(() => container.querySelector<HTMLButtonElement>('[role=switch]')!.click());
  const show = async () => {
    await act(async () => root.render(<PermagentIdentitySection />));
    act(() => { container.querySelector('details')!.open = true; });
  };

  beforeEach(() => localStorage.clear());
  afterEach(() => { vi.restoreAllMocks(); localStorage.clear(); });

  it('keeps the current issuer and blocks the Agora shortcut until a replacement is confirmed or cancelled', async () => {
    localStorage.setItem(issuer, pin);
    await show();
    act(() => button('Change issuer').click());
    act(() => change(input('Agent passports'), replacement));
    expect(button('Open Agora').disabled).toBe(true);
    expect(button('Replace trusted issuer').disabled).toBe(true);
    expect(localStorage.getItem(issuer)).toBe(pin);
    confirm();
    act(() => button('Cancel').click());
    expect(localStorage.getItem(issuer)).toBe(pin);
    expect(button('Open Agora').disabled).toBe(false);
    act(() => button('Change issuer').click());
    act(() => change(input('Agent passports'), replacement));
    expect(button('Replace trusted issuer').disabled).toBe(true);
    confirm();
    act(() => button('Replace trusted issuer').click());
    expect(localStorage.getItem(issuer)).toBe(replacement);
    expect(container.textContent).toContain(replacement);
    expect(button('Open Agora').disabled).toBe(false);
  });

  it('cannot clear an issuer changed in another window before the storage event arrives', async () => {
    localStorage.setItem(issuer, pin);
    await show();
    act(() => button('Stop trusting').click());
    expect(localStorage.getItem(issuer)).toBe(pin);
    localStorage.setItem(issuer, replacement);
    act(() => button('Confirm removal').click());
    expect(localStorage.getItem(issuer)).toBe(replacement);
    expect(container.textContent).toContain(replacement);
    expect(container.textContent).toContain('setting changed');
    expect(container.textContent).not.toContain('Confirm removal');
    act(() => button('Stop trusting').click());
    act(() => button('Confirm removal').click());
    expect(localStorage.getItem(issuer)).toBeNull();
    expect(container.textContent).toContain('No trusted issuer');
  });

  it('drops the pending confirmation when another window removes the original issuer', async () => {
    localStorage.setItem(issuer, pin);
    await show();
    act(() => button('Change issuer').click());
    act(() => change(input('Agent passports'), replacement));
    confirm();
    expect(button('Replace trusted issuer').disabled).toBe(false);
    act(() => {
      localStorage.removeItem(issuer);
      window.dispatchEvent(new StorageEvent('storage', { key: issuer, oldValue: pin }));
    });
    expect(input('Agent passports').value).toBe('');
    expect(button('Trust on this profile').disabled).toBe(true);
    expect(button('Open Agora').disabled).toBe(false);
    expect(localStorage.getItem(issuer)).toBeNull();
  });

  it('keeps a failed write visible and allows retry without dropping the old trust setting', async () => {
    localStorage.setItem(issuer, pin);
    await show();
    act(() => button('Change issuer').click());
    act(() => change(input('Agent passports'), replacement));
    confirm();
    vi.spyOn(Storage.prototype, 'setItem').mockImplementationOnce(() => { throw Error('quota'); });
    act(() => button('Replace trusted issuer').click());
    expect(container.textContent).toContain('Could not update');
    expect(input('Agent passports').value).toBe(replacement);
    expect(localStorage.getItem(issuer)).toBe(pin);
    act(() => button('Replace trusted issuer').click());
    expect(localStorage.getItem(issuer)).toBe(replacement);
  });

  it('distinguishes blocked storage from absent trust and recovers without overwriting it', async () => {
    localStorage.setItem(issuer, pin);
    const read = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw Error('blocked'); });
    await show();
    expect(container.textContent).toContain('Issuer storage unavailable');
    expect(container.textContent).not.toContain('No trusted issuer');
    expect(container.querySelector('input')).toBeNull();
    read.mockRestore();
    act(() => button('Retry issuer check').click());
    expect(container.textContent).toContain(pin);
    expect(localStorage.getItem(issuer)).toBe(pin);
  });

  it('does not echo malformed storage, and clears only that setting after confirmation', async () => {
    localStorage.setItem(issuer, 'unexpected-private-data');
    localStorage.setItem('permagent.passport.v1.revoked.example', '1');
    await show();
    expect(container.textContent).toContain('Invalid saved fingerprint');
    expect(container.textContent).not.toContain('unexpected-private-data');
    act(() => button('Clear invalid setting').click());
    act(() => button('Confirm removal').click());
    expect(localStorage.getItem(issuer)).toBeNull();
    expect(localStorage.getItem('permagent.passport.v1.revoked.example')).toBe('1');
  });
});
