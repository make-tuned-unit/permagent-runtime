// @vitest-environment jsdom
import { beforeEach, expect, it } from 'vitest';
import { _resetLastTriggerForTests, lastTrigger } from './lastTrigger';

beforeEach(() => { document.body.innerHTML = '<button id="b"><span id="s">x</span></button><div id="d"></div>'; _resetLastTriggerForTests(); });

it('records the pressed control (the button around the clicked child), without needing focus', () => {
  document.getElementById('s')!.dispatchEvent(new Event('pointerdown', { bubbles: true }));
  expect(lastTrigger()).toBe(document.getElementById('b'));
});
it('records Enter and Space, ignores other keys', () => {
  document.getElementById('b')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
  expect(lastTrigger()).toBeNull();
  document.getElementById('b')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  expect(lastTrigger()).toBe(document.getElementById('b'));
});
it('forgets a stale or detached trigger', () => {
  document.getElementById('b')!.dispatchEvent(new Event('pointerdown', { bubbles: true }));
  expect(lastTrigger(Date.now() + 5000)).toBeNull();
  document.getElementById('b')!.remove();
  expect(lastTrigger()).toBeNull();
});
