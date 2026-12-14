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
    // Singular, so these only pass through the #-mention composer rule.
    { type: 'text', 'aria-label': 'Message #secret' },
    { type: 'text', 'aria-label': 'Message #api-key' },
    { type: 'text', 'aria-label': 'Reply to @password' },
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

// ── B1: type=tel / plain autocomplete never switch off the strong signals ───

test('type=tel card, PIN, OTP and labelled fields are refused AND masked (B1)', () => {
  for (const attrs of [
    { type: 'tel', 'aria-label': 'Card number' },
    { type: 'tel', name: 'cardNumber' },
    { type: 'tel', autocomplete: 'off', 'aria-label': 'Card number' },
    { type: 'tel', placeholder: 'PIN' },
    { type: 'tel', autocomplete: 'tel', placeholder: 'PIN' },
    { type: 'tel', 'aria-label': 'One-time code' },
    { type: 'tel', 'aria-label': 'OTP' },
    { type: 'tel', 'aria-label': 'Verification code' },
    { type: 'tel', name: 'cvv' },
    { type: 'text', autocomplete: 'tel', 'aria-label': 'Card number' },
    { type: 'search', 'aria-label': 'API key' },
    { type: 'email', 'aria-label': 'Password' },
  ]) {
    const ctx = load(field('input', attrs));
    assert.equal(act(ctx, 'type', '4111').ok, false, JSON.stringify(attrs));
    assert.equal(ctx.__permagentValue(field('input', attrs, '4111')), '••••', JSON.stringify(attrs));
  }
});

test('a genuine phone number field is still allowed (B1)', () => {
  for (const attrs of [
    { type: 'tel', name: 'phone', 'aria-label': 'Phone number' },
    { type: 'tel', autocomplete: 'tel', placeholder: 'Mobile' },
    { type: 'tel', name: 'telephone' },
  ]) {
    const ctx = load(field('input', attrs));
    assert.equal(act(ctx, 'type', '5551234').ok, true, JSON.stringify(attrs));
    assert.equal(ctx.__permagentValue(field('input', attrs, '5551234')), '5551234');
  }
});

test('plain relief cancels only the weak single-word hits (B1)', () => {
  // Weak word + plain type/autocomplete: relieved.
  for (const attrs of [
    { type: 'search', 'aria-label': 'Secret' },
    { type: 'email', 'aria-label': 'PIN' },
    { type: 'text', autocomplete: 'postal-code', 'aria-label': 'PIN' },
  ]) {
    assert.equal(act(load(field('input', attrs)), 'type', 'x').ok, true, JSON.stringify(attrs));
  }
});

// ── S8: tighter label exemptions ────────────────────────────────────────────

test('ambiguous meta words no longer exempt a secret (S8)', () => {
  for (const label of [
    'Card number (type without spaces)', 'PIN (length 4)', 'API key (type or paste)',
    'Secret count', 'Password type', 'Secret name for the new item',
  ]) {
    assert.equal(act(load(field('input', { type: 'text', 'aria-label': label })), 'type', 'x').ok, false, label);
  }
  // A meta word that ends the label right after the phrase still names, not holds.
  for (const label of ['Secret name', 'API key id', 'Password label']) {
    assert.equal(act(load(field('input', { type: 'text', 'aria-label': label })), 'type', 'x').ok, true, label);
  }
});

test('the composer rule checks the whole label (S8)', () => {
  for (const label of [
    'Write the verification code', 'Send to card number', 'Find your API key',
    'Message the password', 'Search password',
  ]) {
    assert.equal(act(load(field('input', { type: 'text', 'aria-label': label })), 'type', 'x').ok, false, label);
  }
  // A mention beside a real secret does not hide it.
  assert.equal(act(load(field('input', { type: 'text', 'aria-label': 'Message #general card number' })), 'type', 'x').ok, false);
});

test('a composer lead relieves a weak word only right after "to"', () => {
  for (const label of ['Reply to Pin']) {
    assert.equal(act(load(field('input', { type: 'text', 'aria-label': label })), 'type', 'x').ok, true, label);
  }
  for (const label of ['Write your PIN', 'Reply with your PIN', 'Send PIN', 'Write secret']) {
    assert.equal(act(load(field('input', { type: 'text', 'aria-label': label })), 'type', 'x').ok, false, label);
  }
});

test('a PIN code needs real address context, not one country field (S8)', () => {
  const formOf = (...fields) => ({ querySelectorAll: () => fields });
  const pin = () => field('input', { type: 'text', name: 'pinCode' });
  const run = (form) => {
    const el = pin();
    el.closest = (sel) => (sel === 'form' ? form : null);
    return act(load(el), 'type', '560001').ok;
  };
  assert.equal(run(formOf(field('input', { name: 'country' }))), false, 'one country field');
  assert.equal(run(formOf(field('input', { name: 'country' }), field('input', { name: 'cardNumber' }))), false);
  assert.equal(run(formOf(field('input', { name: 'city' }), field('input', { name: 'state' }))), true, 'two address fields');
  assert.equal(run(formOf(field('input', { autocomplete: 'street-address' }))), true, 'address autocomplete token');
  assert.equal(
    run(formOf(field('input', { name: 'city' }), field('input', { name: 'state' }), field('input', { autocomplete: 'cc-number' }))),
    false,
    'a payment form is never an address form',
  );
});

// ── consequential controls (the browser's copy of the desktop gate) ─────────

const vectors = JSON.parse(fs.readFileSync(path.join(here, 'consequence_vectors.json'), 'utf8'));

test('the page vocabulary matches the shared vectors the Rust classifier asserts', () => {
  const ctx = load(field('button'));
  for (const [label, cls] of vectors) {
    assert.equal(ctx.__permagentLabelClass(label) || null, cls, label);
  }
});

function control(tag, attrs = {}, text = '', extra = {}) {
  const el = field(tag, attrs);
  el.textContent = text;
  return Object.assign(el, extra);
}

test('a Buy now button, a Delete link and a form submit are consequential; Next is not', () => {
  const ctx = load(field('button'));
  assert.equal(ctx.__permagentConsequence(control('button', {}, 'Buy now')), 'desktop_purchase');
  assert.equal(ctx.__permagentConsequence(control('a', { href: '/x' }, 'Delete account')), 'desktop_delete');
  assert.equal(ctx.__permagentConsequence(control('button', { 'aria-label': 'Place order' }, '')), 'desktop_purchase');
  assert.equal(ctx.__permagentConsequence(control('input', { type: 'submit' }, '', { value: 'Pay now' })), 'desktop_purchase');
  assert.equal(ctx.__permagentConsequence(control('button', { role: 'button' }, 'Next')), '');
  // Text fields are never consequential, whatever they are called.
  assert.equal(ctx.__permagentConsequence(control('input', { type: 'text', 'aria-label': 'Send to' })), '');
});

test('form action and role: a plain submit to /checkout is a purchase', () => {
  const ctx = load(field('button'));
  const form = { getAttribute: (k) => (k === 'action' ? '/cart/checkout' : null) };
  const submit = control('button', { type: 'submit' }, 'Continue', { form });
  assert.equal(ctx.__permagentConsequence(submit), 'desktop_purchase');
  const other = { getAttribute: (k) => (k === 'action' ? '/search' : null) };
  assert.equal(ctx.__permagentConsequence(control('button', { type: 'submit' }, 'Continue', { form: other })), '');
});

test('a cookie "Accept" is not a commit, but a form submit named Accept is', () => {
  const ctx = load(field('button'));
  assert.equal(ctx.__permagentConsequence(control('button', { type: 'button' }, 'Accept all')), '');
  const form = { getAttribute: () => null };
  assert.equal(ctx.__permagentConsequence(control('button', { type: 'submit' }, 'Accept', { form })), 'desktop_submit');
});

test('a control that BECAME consequential after the snapshot refuses the click', () => {
  // Snapshot time: benign. Click time: the page flipped it to "Place order".
  const el = control('button', { 'data-permagent-ref': '0' }, 'Place order');
  const ctx = load(el);
  const r = ctx.__permagentAct({ ref: 0, action: 'click' }, 50, undefined, undefined);
  assert.equal(r.ok, false);
  assert.match(r.error, /^refused: this control changed since the snapshot/);
  // The gate judged it at snapshot time (same class stamped): the click runs.
  const judged = control('button', { 'data-permagent-ref': '0', 'data-permagent-cq': 'desktop_purchase' }, 'Place order');
  const r2 = load(judged).__permagentAct({ ref: 0, action: 'click' }, 50, undefined, undefined);
  assert.equal(r2.ok, true);
});

test('a consequential element carries its class in the snapshot', () => {
  const buy = control('button', {}, 'Buy now');
  const plain = control('button', {}, 'Details');
  const doc = {
    body: { getClientRects: () => [] },
    documentElement: { getAttribute: () => '', setAttribute() {} },
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: (sel) => (sel.includes('data-permagent') ? [] : [buy, plain]),
  };
  const ctx = {
    document: doc,
    location: { protocol: 'https:', href: 'https://shop.test/' },
    window: { HTMLInputElement: { prototype: {} }, HTMLTextAreaElement: { prototype: {} }, Event: class {}, MouseEvent: class {}, getComputedStyle: () => ({ display: 'block', visibility: 'visible' }) },
  };
  vm.createContext(ctx);
  vm.runInContext(src, ctx);
  // Visibility needs real geometry in this fake: stub it.
  vm.runInContext('__permagentVisible = function () { return true; };', ctx);
  const snap = ctx.__permagentSnapshot(50, 'g1');
  assert.equal(snap.elements.length, 2);
  assert.equal(snap.elements[0].consequence, 'desktop_purchase');
  assert.equal(snap.elements[1].consequence, undefined);
});
