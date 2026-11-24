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

// ── S3: camelCase and run-together attribute values ─────────────────────────

test('camelCase and run-together names are refused (S3)', () => {
  for (const name of [
    'newPassword', 'userPassword', 'cardNumber', 'cardnumber', 'apiKey', 'apikey',
    'securityCode', 'otpCode', 'APIKey', 'oneTimeCode', 'loginpassword', 'confirmPassword',
  ]) {
    const ctx = load(field('input', { type: 'text', name }));
    assert.equal(act(ctx, 'type', 'x').ok, false, name);
    assert.equal(
      ctx.__permagentValue(field('input', { type: 'text', name }, 'v')),
      '••••',
      name,
    );
  }
});

// ── S2: a sensitive textarea is refused AND masked ──────────────────────────

test('a sensitive textarea value is masked, an ordinary one is not (S2)', () => {
  const ctx = load(field('textarea', { name: 'private_key' }));
  const secret = field('textarea', { name: 'private_key' }, '-----BEGIN KEY-----');
  assert.equal(ctx.__permagentValue(secret), '••••');
  const secretByLabel = field('textarea', { 'aria-label': 'Secret value' }, 'sk-live-abc');
  assert.equal(ctx.__permagentValue(secretByLabel), '••••');
  const empty = field('textarea', { name: 'private_key' }, '');
  assert.equal(ctx.__permagentValue(empty), '');
  const notes = field('textarea', { name: 'notes' }, 'buy milk');
  assert.equal(ctx.__permagentValue(notes), 'buy milk');
  // A pasted secret in the textarea's own text must not become its NAME.
  const pasted = field('textarea', { name: 'notes' }, 'x');
  pasted.textContent = 'sk-live-supersecret';
  assert.doesNotMatch(ctx.__permagentName(pasted), /supersecret/);
  // And typing into the sensitive one is refused.
  assert.equal(act(load(secret), 'type', 'x').ok, false);
});

// ── L1: fewer false positives, still no false negatives ─────────────────────

test('postal PIN code, secret_name, composers and search boxes are not secrets (L1)', () => {
  for (const attrs of [
    { type: 'text', name: 'pincode', autocomplete: 'postal-code' },
    { type: 'text', name: 'secret_name' },
    { type: 'text', 'aria-label': 'Secret name' },
    { type: 'text', 'aria-label': 'Message #secrets' },
    { type: 'text', 'aria-label': 'Message #api-keys' },
    { type: 'search', 'aria-label': 'Search passwords' },
    { type: 'text', 'aria-label': 'Password label' },
  ]) {
    const ctx = load(field('input', attrs));
    const r = act(ctx, 'type', 'hello');
    assert.equal(r.ok, true, JSON.stringify(attrs) + ' ' + r.error);
  }
});

test('a PIN code is postal only among address fields (L1 adjacent labels)', () => {
  const addressForm = {
    querySelectorAll: () => [
      field('input', { type: 'text', name: 'city' }),
      field('input', { type: 'text', 'aria-label': 'Street address' }),
    ],
  };
  for (const attrs of [{ type: 'text', name: 'pinCode' }, { type: 'text', 'aria-label': 'PIN code' }]) {
    const withContext = field('input', attrs);
    withContext.closest = (sel) => (sel === 'form' ? addressForm : null);
    assert.equal(act(load(withContext), 'type', '560001').ok, true, JSON.stringify(attrs));
    // The same field on its own is treated as a secret.
    assert.equal(act(load(field('input', attrs)), 'type', '1234').ok, false, JSON.stringify(attrs));
  }
  const pinOnly = field('input', { type: 'text', 'aria-label': 'PIN' });
  pinOnly.closest = (sel) => (sel === 'form' ? addressForm : null);
  assert.equal(act(load(pinOnly), 'type', '1234').ok, false, 'a bare PIN is never rescued');
});

test('the real thing is still refused after the L1 relaxations', () => {
  for (const attrs of [
    { type: 'password', name: 'secret_name' },
    { type: 'text', autocomplete: 'one-time-code', name: 'pincode' },
    { type: 'text', 'aria-label': 'Enter your PIN' },
    { type: 'text', 'aria-label': 'Enter your PIN code' },
    { type: 'text', 'aria-label': 'Secret' },
    { type: 'text', 'aria-label': 'API key' },
    { type: 'text', placeholder: 'Password' },
    { type: 'text', 'aria-label': 'Card number', autocomplete: 'cc-number' },
  ]) {
    const ctx = load(field('input', attrs));
    assert.equal(act(ctx, 'type', 'x').ok, false, JSON.stringify(attrs));
  }
});
