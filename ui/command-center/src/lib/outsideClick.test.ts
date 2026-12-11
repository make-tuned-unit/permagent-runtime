/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { listenOutsideClick } from './outsideClick';

let inside: HTMLElement;
let outside: HTMLElement;
let stop: () => void;
const onOutside = vi.fn();
beforeEach(() => {
  inside = document.createElement('div');
  outside = document.createElement('div');
  document.body.append(inside, outside);
  onOutside.mockReset();
  stop = listenOutsideClick(t => inside.contains(t), onOutside);
});
afterEach(() => { stop(); inside.remove(); outside.remove(); });

const fire = (el: Element, type: string) => el.dispatchEvent(
  type === 'click' || type === 'contextmenu' ? new MouseEvent(type, { bubbles: true }) : new Event(type, { bubbles: true }),
);
/** A press: down on one element, up (and the click) on another. */
const press = (down: Element, up: Element, click: Element = up) => { fire(down, 'pointerdown'); fire(up, 'pointerup'); fire(click, 'click'); };

describe('listenOutsideClick (C6/H2/M5)', () => {
  it('dismisses a click that went down AND came up outside', () => {
    press(outside, outside);
    expect(onOutside).toHaveBeenCalledTimes(1);
  });

  it('does not dismiss on the press alone', () => {
    fire(outside, 'pointerdown');
    expect(onOutside).not.toHaveBeenCalled();
  });

  it('does not dismiss a drag that started inside and was released outside (text selection)', () => {
    // the click of a drag lands on the common ancestor, outside the layer
    press(inside, outside, document.body);
    expect(onOutside).not.toHaveBeenCalled();
  });

  it('does not dismiss a press that started outside and was released inside (abandoned)', () => {
    press(outside, inside, document.body);
    expect(onOutside).not.toHaveBeenCalled();
  });

  it('dismisses on a right-click outside, not inside', () => {
    fire(inside, 'contextmenu');
    expect(onOutside).not.toHaveBeenCalled();
    fire(outside, 'contextmenu');
    expect(onOutside).toHaveBeenCalledTimes(1);
  });

  it('stops listening when stopped', () => {
    stop();
    press(outside, outside);
    expect(onOutside).not.toHaveBeenCalled();
    stop = () => {};
  });
});

describe('listenOutsideClick: stale presses (A3)', () => {
  const down = (el: Element, init: MouseEventInit = {}) => el.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, ...init }));

  it('a right-button press outside leaves nothing behind for a later synthetic click', () => {
    down(outside, { button: 2 });
    fire(outside, 'pointerup');
    fire(outside, 'contextmenu');
    expect(onOutside).toHaveBeenCalledTimes(1); // the context menu itself dismisses
    fire(outside, 'click'); // element.click() / keyboard activation: no press behind it
    expect(onOutside).toHaveBeenCalledTimes(1);
  });

  it('a primary press whose contextmenu fires before the click is forgotten', () => {
    down(outside);
    fire(outside, 'pointerup');
    fire(outside, 'contextmenu');
    onOutside.mockClear();
    fire(outside, 'click');
    expect(onOutside).not.toHaveBeenCalled();
  });

  it('a cancelled pointer leaves nothing behind', () => {
    down(outside);
    fire(outside, 'pointerup');
    fire(outside, 'pointercancel');
    fire(outside, 'click');
    expect(onOutside).not.toHaveBeenCalled();
  });

  it('a non-primary mouse press does not arm a dismissal', () => {
    down(outside, { button: 1 });
    fire(outside, 'pointerup');
    fire(outside, 'click');
    expect(onOutside).not.toHaveBeenCalled();
  });
});

describe('listenOutsideClick: nested popovers (A3)', () => {
  it('a click in the inner layer dismisses neither; a click in the outer only the inner', () => {
    const outer = document.createElement('div');
    const inner = document.createElement('div');
    outer.append(inner);
    document.body.append(outer);
    const outerCb = vi.fn(); const innerCb = vi.fn();
    const stopOuter = listenOutsideClick(t => outer.contains(t), outerCb);
    const stopInner = listenOutsideClick(t => inner.contains(t), innerCb);
    press(inner, inner);
    expect(outerCb).not.toHaveBeenCalled();
    expect(innerCb).not.toHaveBeenCalled();
    press(outer, outer);
    expect(outerCb).not.toHaveBeenCalled();
    expect(innerCb).toHaveBeenCalledTimes(1);
    press(outside, outside);
    expect(outerCb).toHaveBeenCalledTimes(1);
    expect(innerCb).toHaveBeenCalledTimes(2);
    stopOuter(); stopInner(); outer.remove();
  });
});
