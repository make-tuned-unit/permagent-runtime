/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';

vi.mock('../../lib/api', () => ({ apiFetch: vi.fn().mockResolvedValue([]) }));
vi.mock('./PeopleGraphCanvas', () => ({ PeopleGraph: () => <div data-testid="people-network">Your network</div> }));

import { PeopleView } from './PeopleView';
import { useCommandCenter } from '../../lib/store';
import { WorkspaceVisible } from '../../lib/workspaceVisibility';
import type { Person } from '../projects/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  localStorage.removeItem('permagent-people-mode');
  useCommandCenter.getState().closePersonDetail();
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  useCommandCenter.getState().closePersonDetail();
});

const sample: Person = {
  entity_uuid: 'uuid-ex',
  canonical_id: 'person:example-person',
  display_name: 'Example Person',
  role: 'Director of Sales',
  company: null,
  email: null,
  phone: null,
  notes: null,
  last_contact_at: null,
  birthday: null,
  relationship_strength: null,
  how_met: null,
  linkedin: null,
  x_handle: null,
  facebook: null,
  instagram: null,
  personal_site: null,
  photo_url: null,
  find_online_hints: null,
  created_at: 't',
  updated_at: 't',
};

describe('PeopleView', () => {
  it('wears the same ViewHeader as every other tab, with Graph|List as afterTitle', async () => {
    await act(async () => root.render(<PeopleView />));
    expect(container.querySelector('[data-testid="view-header"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="view-title"]')?.textContent).toBe('People');
    const labels = [...container.querySelectorAll('button')].map(b => b.textContent);
    expect(labels).toEqual(expect.arrayContaining(['Graph', 'List']));
    const viewToggle = container.querySelector('[aria-label="People view"]')!;
    expect(viewToggle.querySelector('button[aria-pressed="true"]')?.textContent).toBe('Graph');
    // Graph is the default — the directory search lives in List mode.
    expect(container.textContent).not.toContain('Search people');
  });

  it('opens context first and exposes editable fields on intent', async () => {
    await act(async () => root.render(<PeopleView />));
    expect(container.querySelector('[data-testid="person-detail-panel"]')).toBeNull();

    await act(async () => {
      useCommandCenter.getState().openPersonDetail(null, sample);
    });

    const panel = container.querySelector('[data-testid="person-detail-panel"]');
    expect(panel).toBeTruthy();
    expect(panel!.textContent).toContain('Example Person');
    expect([...panel!.querySelectorAll('button')].some(b => b.textContent === 'Edit fields')).toBe(false);
    expect(panel!.querySelector('#person-contact-fields input')).toBeNull();
    const edit = [...panel!.querySelectorAll('button')].find(b => b.textContent === 'Edit contact fields')!;
    await act(async () => edit.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    const labels = [...panel!.querySelectorAll('label')].map(l => l.textContent ?? '');
    for (const name of ['Photo', 'Role', 'Company', 'Email', 'Phone', 'LinkedIn', 'X', 'Facebook', 'Instagram', 'Site', 'Birthday', 'Last contact', 'Relationship', 'How met', 'Find online', 'Notes']) {
      expect(labels.some(t => t.startsWith(name))).toBe(true);
    }
    const role = [...panel!.querySelectorAll('label')].find(l => l.textContent?.startsWith('Role'))?.querySelector('input') as HTMLInputElement;
    expect(role.value).toBe('Director of Sales');
  });

  it('opens Graph despite a legacy List preference, allows List, and returns to Graph on the next visit', async () => {
    localStorage.setItem('permagent-people-mode', 'list');
    await act(async () => root.render(<PeopleView />));
    expect(container.querySelector('[data-testid="people-network"]')).toBeTruthy();
    const list = [...container.querySelectorAll('button')].find(b => b.textContent === 'List')!;
    expect(list.getAttribute('aria-pressed')).toBe('false');
    await act(async () => list.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(list.getAttribute('aria-pressed')).toBe('true');
    expect(container.querySelector('[data-testid="people-network"]')).toBeNull();
    expect(container.querySelector('input[placeholder="Search people…"]')).toBeTruthy();
    await act(async () => root.render(null));
    await act(async () => root.render(<PeopleView />));
    expect(container.querySelector('[data-testid="people-network"]')).toBeTruthy();
  });

  it('preserves the List search while its workspace is in the background', async () => {
    await act(async () => root.render(<WorkspaceVisible.Provider value><PeopleView /></WorkspaceVisible.Provider>));
    const list = [...container.querySelectorAll('button')].find(b => b.textContent === 'List')!;
    await act(async () => list.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    const search = container.querySelector<HTMLInputElement>('input[placeholder="Search people…"]')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'Mira');
    await act(async () => search.dispatchEvent(new Event('input', { bubbles: true })));
    await act(async () => root.render(<WorkspaceVisible.Provider value={false}><PeopleView /></WorkspaceVisible.Provider>));
    await act(async () => root.render(<WorkspaceVisible.Provider value><PeopleView /></WorkspaceVisible.Provider>));
    expect(container.querySelector<HTMLInputElement>('input[placeholder="Search people…"]')?.value).toBe('Mira');
  });
});
