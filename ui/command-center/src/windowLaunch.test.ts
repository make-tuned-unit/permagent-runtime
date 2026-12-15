/** @vitest-environment jsdom */
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';

const html = readFileSync(resolve(__dirname, '../index.html'), 'utf8');

// Exercise the actual inline recovery code, with the module entry absent.
function openWindow(view: string, theme = 'dark') {
  vi.useFakeTimers();
  document.documentElement.innerHTML = html;
  const location = { search: '?view=' + view, reload: vi.fn() };
  const storage = { getItem: () => theme };
  for (const script of document.querySelectorAll('script:not([src])')) {
    new Function('window', 'document', 'localStorage', 'location', 'setTimeout', script.textContent!)(
      { location }, document, storage, location, setTimeout,
    );
  }
  const launch = document.getElementById('pa-launch')!;
  return { launch, button: launch.querySelector('button')!, reload: location.reload };
}

afterEach(() => {
  vi.useRealTimers();
  document.documentElement.removeAttribute('style');
  document.documentElement.className = '';
  document.documentElement.innerHTML = '<head></head><body></body>';
});

it.each(['dark', 'aurora', 'silver'])('keeps the %s recovery screen readable with only base CSS', theme => {
  const { launch, button, reload } = openWindow('', theme);
  // The entry stylesheet defaults to a dark body until the theme module runs.
  document.body.style.background = 'rgb(11, 18, 32)';
  vi.advanceTimersByTime(299);
  expect(launch.hidden).toBe(true);
  vi.advanceTimersByTime(1);
  expect(launch.hidden).toBe(false);
  expect(getComputedStyle(launch).backgroundColor).toBe(getComputedStyle(document.documentElement).backgroundColor);
  expect(button.hidden).toBe(true);
  vi.advanceTimersByTime(9700);
  expect(button.hidden).toBe(false);
  expect(reload).not.toHaveBeenCalled();
  button.click();
  expect(reload).toHaveBeenCalledOnce();
});

it('keeps the floating widget transparent until it has content or needs recovery', () => {
  const { launch, button } = openWindow('float');
  vi.advanceTimersByTime(9999);
  expect(launch.hidden).toBe(true);
  for (const node of [document.documentElement, document.body]) {
    expect(getComputedStyle(node).backgroundColor).toBe('rgba(0, 0, 0, 0)');
  }
  vi.advanceTimersByTime(1);
  expect(launch.hidden).toBe(false);
  expect(button.hidden).toBe(false);
  expect(getComputedStyle(launch).backgroundColor).not.toBe('rgba(0, 0, 0, 0)');
});

it.each(['ready', 'failed'])('leaves a %s window alone when the timers fire', state => {
  const { launch } = openWindow('pane');
  launch.dataset.state = state;
  launch.hidden = state === 'ready';
  const saved = launch.outerHTML;
  vi.advanceTimersByTime(11000);
  expect(launch.outerHTML).toBe(saved);
});
