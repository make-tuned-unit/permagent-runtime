// Offline test for the secret-field refusal in browser_grounding.js. Runs under
// plain `node --test` with a hand-rolled fake DOM (no jsdom needed): the
// refusal paths only touch tagName / getAttribute / value.
//   node --test ui/desktop/src-tauri/src/browser_grounding.sensitive.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const src = fs.readFileSync(path.join(here, 'browser_grounding.js'), 'utf8');

function field(tag, attrs = {}, value = '') {
  const el = {
    tagName: tag.toUpperCase(),
    value,
    labels: [],
    textContent: '',
    getAttribute: (k) => (k in attrs ? attrs[k] : null),
    hasAttribute: (k) => k in attrs,
    matches: () => false,
    closest: () => null,
    setAttribute() {},
    removeAttribute() {},
    focus() {},
    dispatchEvent() { return true; },
    click() {},
    options: [],
    isContentEditable: false,
  };
  return el;
}

function load(el) {
  const doc = {
    body: { getClientRects: () => [] },
    documentElement: { getAttribute: () => '', setAttribute() {} },
    getElementById: () => null,
    querySelector: () => el,
    querySelectorAll: () => [],
  };
  const ctx = {
    document: doc,
    location: { protocol: 'https:', href: 'https://example.test/' },
    window: {
      HTMLInputElement: { prototype: {} },
      HTMLTextAreaElement: { prototype: {} },
      Event: class {},
      MouseEvent: class {},
      getComputedStyle: () => null,
    },
  };
  vm.createContext(ctx);
  vm.runInContext(src, ctx);
  return ctx;
}

const act = (ctx, action, value) =>
  ctx.__permagentAct({ ref: 0, action, value }, 50, undefined, undefined);

test('type=password is refused for type and select', () => {
  const ctx = load(field('input', { type: 'password' }));
  for (const a of ['type', 'select']) {
    const r = act(ctx, a, 'hunter2');
    assert.equal(r.ok, false, a);
    assert.match(r.error, /^refused: .*secret/);
  }
});

test('a text input dressed as a password, card or OTP box is refused', () => {
  const cases = [
    { type: 'text', name: 'user_password' },
    { type: 'text', 'aria-label': 'Card number' },
    { type: 'text', autocomplete: 'cc-csc' },
    { type: 'text', autocomplete: 'one-time-code' },
    { type: 'text', placeholder: 'Enter your PIN' },
  ];
  for (const attrs of cases) {
    const ctx = load(field('input', attrs));
    assert.equal(act(ctx, 'type', 'x').ok, false, JSON.stringify(attrs));
  }
});

test('ordinary fields are not refused', () => {
  for (const attrs of [
    { type: 'text', name: 'email' },
    { type: 'text', 'aria-label': 'Spinning speed' },
    { type: 'text', placeholder: 'Pinterest board' },
    { type: 'search', name: 'q' },
  ]) {
    const ctx = load(field('input', attrs));
    const r = act(ctx, 'type', 'hello');
    assert.equal(r.ok, true, JSON.stringify(attrs) + ' ' + r.error);
  }
});

test('sensitive values are masked in snapshots', () => {
  const ctx = load(field('input', { type: 'text', name: 'cvv' }, '123'));
  assert.equal(ctx.__permagentValue(field('input', { type: 'text', name: 'cvv' }, '123')), '••••');
  assert.equal(ctx.__permagentValue(field('input', { type: 'text', name: 'email' }, 'a@b.c')), 'a@b.c');
});
