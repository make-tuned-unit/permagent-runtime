/** @vitest-environment jsdom */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
vi.mock('../settings/useSettings', () => ({ usePersona: () => ({ data: { display_name: 'Aria' } }) }));
vi.mock('../world/shared/useOrchestratorName', () => ({ useOrchestratorName: () => 'Aria' }));
import { CategoryBreakdown, pctLabel, shareOf } from './FinanceCategories';
import { useCommandCenter } from '../../lib/store';
import { getThemedColors } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement; let root: Root;
beforeEach(() => { host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); });
const cats = [{ category: 'Groceries', amount: 300 }, { category: 'Transport', amount: 100 }, { category: 'Fun', amount: 100 }];
const recent = [
  { id: '1', date: '2026-11-01', payee: 'Market', amount: -40, category: 'Groceries' },
  { id: '2', date: '2026-11-02', payee: 'Bus', amount: -3, category: 'Transport' },
];
const show = (open: string | null, onToggle = vi.fn()) => act(() => root.render(
  <CategoryBreakdown categories={cats} recent={recent} daysUsed={30} open={open} onToggle={onToggle} colors={getThemedColors()} fmt={n => `$${n.toFixed(2)}`} signed={n => `$${n.toFixed(2)}`} />));

it('share and label helpers', () => {
  expect(shareOf(300, 500)).toBeCloseTo(0.6);
  expect(shareOf(5, 0)).toBe(0);
  expect(pctLabel(0.004)).toBe('<1%');
  expect(pctLabel(0.6)).toBe('60%');
});
it('each chip shows its amount, its share of all spend and a magnitude bar', () => {
  show(null);
  const chip = host.querySelector('[data-testid="finance-category-Groceries"]')!;
  expect(chip.textContent).toContain('$300.00');
  expect(chip.textContent).toContain('60%');
  expect((chip.querySelector('[data-testid="category-bar"]') as HTMLElement).style.transform).toBe('scaleX(0.6)');
  expect(host.querySelector('[data-testid="finance-category-evidence"]')).toBeNull();
});
it('opening a chip shows the lines behind it and says what they are', () => {
  const onToggle = vi.fn();
  show('Groceries', onToggle);
  const ev = host.querySelector('[data-testid="finance-category-evidence"]')!;
  expect(ev.textContent).toContain('Market');
  expect(ev.textContent).toContain('30 days of statements');
  expect(host.querySelector('[data-testid="finance-category-Groceries"]')!.getAttribute('aria-expanded')).toBe('true');
  act(() => (host.querySelector('[data-testid="finance-category-Transport"]') as HTMLElement).click());
  expect(onToggle).toHaveBeenCalledWith('Transport');
});
it('a category with no recent lines says so instead of an empty list', () => {
  show('Fun');
  expect(host.querySelector('[data-testid="finance-category-evidence"]')!.textContent).toContain('None of the recent lines');
});
it('Ask about this prefills the chat draft and opens the chat, sending nothing', () => {
  const openChatDock = vi.fn(); const insertChatDraft = vi.fn();
  const store = useCommandCenter.getState();
  vi.spyOn(useCommandCenter, 'getState').mockReturnValue({ ...store, openChatDock, insertChatDraft });
  show('Groceries');
  act(() => (host.querySelector('[data-testid="ask-agent"]') as HTMLElement).click());
  expect(insertChatDraft).toHaveBeenCalledWith(expect.stringContaining('Groceries spending'));
  expect(openChatDock).toHaveBeenCalled();
});
