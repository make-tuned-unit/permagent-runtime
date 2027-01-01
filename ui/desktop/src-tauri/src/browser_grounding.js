// Permagent in-app-browser grounding logic (#649 / #622).
//
// SINGLE SOURCE OF TRUTH for the JS injected into the child WKWebView to
// (a) snapshot the page's INTERACTIVE elements as stable a11y refs and
// (b) act on a ref (click / type / select). It mirrors the Stagehand /
// Playwright-MCP discipline: ground on a stable `data-permagent-ref`, never a
// pixel; renumber refs on every snapshot; hand back a FRESH snapshot after each
// action so the caller never acts on a stale ref.
//
// This file is injected verbatim by `browser.rs` (via `include_str!`, wrapped in
// an IIFE that calls one function and JSON.stringifies the result) AND is loaded
// verbatim by the vitest+jsdom test `ui/command-center/src/lib/browserGrounding.test.ts`.
// It therefore MUST be plain ES5-ish script that only DEFINES functions — no
// `import`/`export`, no top-level side effects, no trailing call. `document`,
// `window` and `location` are referenced as globals (the page context in the
// webview; the jsdom globals under test).

// http(s) only. The agent must never drive file:// or a custom scheme into the
// webview — the same rail as the navigate route's guard in the daemon.
function __permagentIsWebScheme(protocol) {
  return protocol === 'http:' || protocol === 'https:';
}

// Interactive elements the agent can meaningfully act on. Kept in sync with the
// role/name computation below. querySelectorAll dedupes, so an element matching
// several clauses is listed once, in document (reading) order.
var __PERMAGENT_INTERACTIVE_SELECTOR = [
  'a[href]',
  'button',
  'input:not([type="hidden"])',
  'textarea',
  'select',
  'summary',
  '[contenteditable="true"]',
  '[role="button"]',
  '[role="link"]',
  '[role="checkbox"]',
  '[role="radio"]',
  '[role="switch"]',
  '[role="tab"]',
  '[role="menuitem"]',
  '[role="menuitemcheckbox"]',
  '[role="menuitemradio"]',
  '[role="option"]',
  '[role="combobox"]',
  '[role="searchbox"]',
  '[role="textbox"]',
  '[role="slider"]',
  '[role="spinbutton"]',
  '[onclick]',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

function __permagentClamp(s) {
  s = ('' + s).replace(/\s+/g, ' ').trim();
  return s.length > 120 ? s.slice(0, 117) + '...' : s;
}

// Attribute-based + (when the engine computes layout) geometry-based visibility.
// jsdom does no layout, so the geometry branch is gated on layout actually being
// available — that keeps the walker testable while still filtering offscreen /
// display:none elements in a real browser.
function __permagentHasLayout() {
  return !!(document.body && document.body.getClientRects && document.body.getClientRects().length);
}

function __permagentVisible(el, layoutReady) {
  if (el.closest && el.closest('[hidden], [aria-hidden="true"]')) return false;
  if (el.matches && el.matches(':disabled')) return false;
  var inline = (el.getAttribute && el.getAttribute('style')) || '';
  if (/display\s*:\s*none/i.test(inline) || /visibility\s*:\s*hidden/i.test(inline)) return false;
  if (layoutReady) {
    if (el.getClientRects().length === 0) return false;
    var cs = window.getComputedStyle ? window.getComputedStyle(el) : null;
    if (cs && (cs.display === 'none' || cs.visibility === 'hidden')) return false;
  }
  return true;
}

// Accessible role: explicit ARIA role wins, else derived from the tag/type.
function __permagentRole(el) {
  var explicit = el.getAttribute && el.getAttribute('role');
  if (explicit && explicit.trim()) return explicit.trim();
  var tag = el.tagName.toLowerCase();
  switch (tag) {
    case 'a':
      return el.hasAttribute('href') ? 'link' : 'generic';
    case 'button':
    case 'summary':
      return 'button';
    case 'select':
      return 'combobox';
    case 'textarea':
      return 'textbox';
    case 'input': {
      var type = (el.getAttribute('type') || 'text').toLowerCase();
      if (type === 'checkbox') return 'checkbox';
      if (type === 'radio') return 'radio';
      if (type === 'submit' || type === 'button' || type === 'reset' || type === 'image') return 'button';
      if (type === 'range') return 'slider';
      return 'textbox';
    }
    default:
      return 'generic';
  }
}

// Accessible name, in priority order:
//   aria-label -> aria-labelledby -> <label> -> visible text -> placeholder
//   -> alt -> submit/button value -> title
// (<label> and the input value fallback are additions beyond the base
// aria/text/placeholder/alt/title chain — form controls have no visible text of
// their own, so their <label> or value is the only usable name.)
function __permagentName(el) {
  var t;
  if (el.getAttribute) {
    t = el.getAttribute('aria-label');
    if (t && t.trim()) return __permagentClamp(t);
    var labelledby = el.getAttribute('aria-labelledby');
    if (labelledby) {
      var joined = labelledby
        .split(/\s+/)
        .map(function (id) {
          var r = document.getElementById(id);
          return r ? r.textContent || '' : '';
        })
        .join(' ')
        .trim();
      if (joined) return __permagentClamp(joined);
    }
  }
  if (el.labels && el.labels.length) {
    var labelText = Array.prototype.map
      .call(el.labels, function (l) {
        return l.textContent || '';
      })
      .join(' ')
      .trim();
    if (labelText) return __permagentClamp(labelText);
  }
  // A textarea's textContent is its initial CONTENT (possibly a pasted secret),
  // never its name.
  var text = el.tagName === 'TEXTAREA' ? '' : (el.textContent || '').trim();
  if (text) return __permagentClamp(text);
  if (el.getAttribute) {
    t = el.getAttribute('placeholder');
    if (t && t.trim()) return __permagentClamp(t);
    t = el.getAttribute('alt');
    if (t && t.trim()) return __permagentClamp(t);
  }
  if (el.tagName === 'INPUT') {
    var itype = (el.getAttribute('type') || 'text').toLowerCase();
    if ((itype === 'submit' || itype === 'button' || itype === 'reset') && el.value) {
      return __permagentClamp(el.value);
    }
  }
  if (el.getAttribute) {
    t = el.getAttribute('title');
    if (t && t.trim()) return __permagentClamp(t);
  }
  return '';
}

// Secret-holding fields. A real `<input type=password>` is the easy case; the
// hard ones are a plain text input dressed up as a password box, card/CVC/OTP
// boxes (autocomplete tokens) and fields NAMED like a secret. The agent must
// never type into these (the user enters secrets themselves) and their value is
// never echoed back. Mirrors `desktop/tree.rs::sensitive_label_kind`.
var __PERMAGENT_SENSITIVE_AUTOCOMPLETE = [
  'current-password', 'new-password', 'one-time-code', 'cc-number', 'cc-csc',
  'cc-exp', 'cc-exp-month', 'cc-exp-year', 'cc-name', 'cc-type',
];
var __PERMAGENT_SENSITIVE_PHRASES = [
  ['password'], ['passwd'], ['passcode'], ['passphrase'], ['pin'], ['cvv'], ['cvc'],
  ['security', 'code'], ['card', 'number'], ['credit', 'card'], ['debit', 'card'],
  ['ssn'], ['social', 'security'], ['secret'], ['api', 'key'], ['private', 'key'],
  ['recovery', 'code'], ['verification', 'code'], ['one', 'time', 'code'], ['otp'],
];

// Run-together attribute values (`newpassword`, `cardnumber`, `apikey`) that a
// tokenizer cannot split. Anything ENDING in `password`/`passwd`/`passcode`
// also counts (`userpassword`, `loginpassword`).
var __PERMAGENT_SENSITIVE_ALIASES = [
  'cardnumber', 'cardnum', 'creditcard', 'debitcard', 'apikey', 'securitycode',
  'onetimecode', 'otpcode', 'verificationcode', 'recoverycode', 'privatekey',
  'socialsecurity',
];
// A sensitive word followed by one of these NAMES or DESCRIBES a secret rather
// than holding it (`secret_name`, `password label`, `api key id`).
var __PERMAGENT_META_WORDS = [
  'name', 'label', 'title', 'description', 'id', 'policy', 'rules', 'requirements',
];
// Single-word hits that are weak on their own. Only these may be cancelled by
// the plain-type / plain-autocomplete relief; every phrase or alias hit (card
// number, cvv, otp, verification code, password, api key ...) is strong.
var __PERMAGENT_WEAK_WORDS = ['pin', 'secret'];
// A chat/search composer that merely mentions a secret-ish channel or query.
var __PERMAGENT_COMPOSER_LEADS = [
  'message', 'reply', 'chat', 'send', 'write', 'search', 'find', 'compose',
  'filter',
];

// camelCase and ALLCAPS+Word boundaries become word breaks BEFORE lowercasing:
// `newPassword` -> new password, `APIKey` -> api key, `otpCode` -> otp code.
function __permagentTokens(label) {
  return ('' + label)
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/([A-Z]+)([A-Z][a-z])/g, '$1 $2')
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean);
}

function __permagentLabelIsSensitive(label, hasAddress, plain) {
  var raw = '' + label;
  var toks0 = __permagentTokens(raw);
  // A composer that merely NAMES a channel or contact ("Message #secret") is
  // not a secret field. Only the #/@ mention is dropped; the rest of the label
  // is still checked, so "Send to card number" or "Write the verification
  // code" stay refused.
  var composer = toks0.length && __PERMAGENT_COMPOSER_LEADS.indexOf(toks0[0]) !== -1;
  if (composer) {
    raw = raw.replace(/[#@][A-Za-z0-9_-]+/g, ' ');
  }
  var toks = composer ? __permagentTokens(raw) : toks0;
  for (var t = 0; t < toks.length; t++) {
    var tok = toks[t];
    if (__PERMAGENT_SENSITIVE_ALIASES.indexOf(tok) !== -1) return true;
    // Run-together only: the bare words go through the phrase table below, so
    // `password label` can still be recognised as a name, not a secret.
    if (!/^(password|passwd|passcode)$/.test(tok) && /(password|passwd|passcode)$/.test(tok)) return true;
  }
  for (var p = 0; p < __PERMAGENT_SENSITIVE_PHRASES.length; p++) {
    var phrase = __PERMAGENT_SENSITIVE_PHRASES[p];
    for (var i = 0; i + phrase.length <= toks.length; i++) {
      var ok = true;
      for (var j = 0; j < phrase.length; j++) if (toks[i + j] !== phrase[j]) { ok = false; break; }
      if (!ok) continue;
      var next = toks[i + phrase.length];
      // Only a meta word that ENDS the label right after the phrase ("secret
      // name", "API key id") makes it a name rather than a secret.
      if (next && __PERMAGENT_META_WORDS.indexOf(next) !== -1 && i + phrase.length + 1 === toks.length) continue;
      if (plain && phrase.length === 1 && __PERMAGENT_WEAK_WORDS.indexOf(phrase[0]) !== -1) continue;
      // A composer relieves a weak word only right after "to" ("Reply to Pin").
      if (composer && phrase.length === 1 && __PERMAGENT_WEAK_WORDS.indexOf(phrase[0]) !== -1 && i > 0 && toks[i - 1] === 'to') continue;
      // Indian "PIN code" is a postal code when the form around it is an address
      // form; on its own ("Enter your PIN code") it stays a secret.
      if (phrase.length === 1 && phrase[0] === 'pin' && next === 'code' && hasAddress()) continue;
      return true;
    }
  }
  return false;
}

var __PERMAGENT_ADDRESS_WORDS = [
  'address', 'street', 'city', 'state', 'country', 'zip', 'postal', 'postcode',
  'district', 'town', 'village', 'landmark', 'locality',
];
// An autocomplete token that names an address part. `country` is deliberately
// absent: every checkout form has one, so it says nothing about PIN codes.
var __PERMAGENT_ADDRESS_AUTOCOMPLETE = [
  'postal-code', 'street-address', 'address-line1', 'address-line2', 'address-line3',
  'address-level1', 'address-level2',
];
var __PERMAGENT_PAYMENT_WORDS = ['card', 'cvv', 'cvc', 'expiry', 'expiration', 'expires'];

// Adjacent fields in the same form/fieldset: do they make this an address form?
function __permagentHasAddressContext(el) {
  var box = null;
  if (el.closest) box = el.closest('form') || el.closest('fieldset');
  if (!box || !box.querySelectorAll) return false;
  var peers = box.querySelectorAll('input, select, textarea');
  var tokenHit = false;
  var fieldHits = 0;
  for (var i = 0; i < peers.length; i++) {
    var peer = peers[i];
    if (peer === el || !peer.getAttribute) continue;
    var peerAddr = false;
    var ac = ((peer.getAttribute('autocomplete') || '') + '').toLowerCase().split(/\s+/);
    for (var a = 0; a < ac.length; a++) {
      if (ac[a].indexOf('cc-') === 0) return false; // a payment form
      if (__PERMAGENT_ADDRESS_AUTOCOMPLETE.indexOf(ac[a]) !== -1) { tokenHit = true; peerAddr = true; }
    }
    var names = [peer.getAttribute('name'), peer.getAttribute('id'),
      peer.getAttribute('aria-label'), peer.getAttribute('placeholder')];
    for (var n = 0; n < names.length; n++) {
      if (!names[n]) continue;
      var toks = __permagentTokens(names[n]);
      for (var t = 0; t < toks.length; t++) {
        if (__PERMAGENT_PAYMENT_WORDS.indexOf(toks[t]) !== -1) return false;
        if (__PERMAGENT_ADDRESS_WORDS.indexOf(toks[t]) !== -1) peerAddr = true;
      }
    }
    if (peerAddr) fieldHits++;
  }
  return tokenHit || fieldHits >= 2;
}

// Autocomplete tokens that say "this is plainly not a secret", and input types
// that never hold one. Consulted AFTER the secret tokens above.
var __PERMAGENT_PLAIN_AUTOCOMPLETE = [
  'postal-code', 'street-address', 'address-line1', 'address-line2',
  'address-line3', 'address-level1', 'address-level2', 'country',
  'country-name', 'email', 'username', 'name', 'given-name',
  'family-name', 'organization',
];
// `tel` is in neither list: card, PIN and OTP boxes use it for the keypad.
var __PERMAGENT_PLAIN_TYPES = ['search', 'email', 'url', 'date', 'time'];

function __permagentIsSensitive(el, knownName) {
  var tag = el.tagName.toLowerCase();
  if (tag !== 'input' && tag !== 'textarea') return false;
  var type = ((el.getAttribute && el.getAttribute('type')) || 'text').toLowerCase();
  if (type === 'password') return true;
  var ac = ((el.getAttribute && el.getAttribute('autocomplete')) || '').toLowerCase().split(/\s+/);
  for (var i = 0; i < ac.length; i++) {
    if (__PERMAGENT_SENSITIVE_AUTOCOMPLETE.indexOf(ac[i]) !== -1) return true;
  }
  // The plain relief only cancels the weak single-word hits (`pin`, `secret`);
  // card number, cvv, OTP, verification code, password, API key still refuse.
  var plain = __PERMAGENT_PLAIN_TYPES.indexOf(type) !== -1;
  for (var a = 0; a < ac.length; a++) {
    if (__PERMAGENT_PLAIN_AUTOCOMPLETE.indexOf(ac[a]) !== -1) plain = true;
  }
  var labels = [
    knownName === undefined ? __permagentName(el) : knownName,
    el.getAttribute && el.getAttribute('name'),
    el.getAttribute && el.getAttribute('id'),
    el.getAttribute && el.getAttribute('aria-label'),
    el.getAttribute && el.getAttribute('placeholder'),
  ];
  // Only the ambiguous "PIN code" rule needs neighboring form fields.
  // Scan on demand and never reuse an earlier action's decision.
  var addressContext;
  function hasAddress() {
    if (addressContext === undefined) addressContext = __permagentHasAddressContext(el);
    return addressContext;
  }
  for (var k = 0; k < labels.length; k++) {
    if (labels[k] && __permagentLabelIsSensitive(labels[k], hasAddress, plain)) return true;
  }
  return false;
}

// Current value/state for form controls, so the agent can read what's filled in.
// Passwords are masked; non-form elements return undefined (field omitted).
function __permagentValue(el, knownName) {
  var tag = el.tagName.toLowerCase();
  if (tag === 'input') {
    var type = (el.getAttribute('type') || 'text').toLowerCase();
    if (type === 'checkbox' || type === 'radio') return el.checked ? 'checked' : 'unchecked';
    if (__permagentIsSensitive(el, knownName)) return el.value ? '••••' : '';
    return el.value != null ? String(el.value) : '';
  }
  if (tag === 'textarea' && __permagentIsSensitive(el, knownName)) return el.value ? '••••' : '';
  if (tag === 'textarea' || tag === 'select') {
    return el.value != null ? String(el.value) : '';
  }
  return undefined;
}

// Native-select option data is useful for grounding but can be very large on
// real forms. Bound both per-control and per-page counts, and bound each
// rendered string before it crosses the Rust/agent boundary.
var __PERMAGENT_SELECT_OPTIONS_PER_ELEMENT = 12;
var __PERMAGENT_SELECT_OPTIONS_PER_SNAPSHOT = 60;
var __PERMAGENT_SELECT_OPTION_TEXT_CHARS = 120;

function __permagentOptionText(value) {
  var text = ('' + (value == null ? '' : value)).replace(/\s+/g, ' ').trim();
  return {
    text: text.length > __PERMAGENT_SELECT_OPTION_TEXT_CHARS
      ? text.slice(0, __PERMAGENT_SELECT_OPTION_TEXT_CHARS)
      : text,
    truncated: text.length > __PERMAGENT_SELECT_OPTION_TEXT_CHARS,
  };
}

function __permagentOptionValue(value) {
  // Values are opaque identifiers submitted back to the native control. Do
  // not trim or normalize their whitespace; only cap their length for the
  // snapshot payload.
  var text = '' + (value == null ? '' : value);
  return {
    text: text.length > __PERMAGENT_SELECT_OPTION_TEXT_CHARS
      ? text.slice(0, __PERMAGENT_SELECT_OPTION_TEXT_CHARS)
      : text,
    truncated: text.length > __PERMAGENT_SELECT_OPTION_TEXT_CHARS,
  };
}

function __permagentSelectOptionData(el, remaining) {
  if (el.tagName.toLowerCase() !== 'select') return { options: [], truncated: false };
  var options = el.options || [];
  var limit = Math.min(options.length, __PERMAGENT_SELECT_OPTIONS_PER_ELEMENT, Math.max(0, remaining));
  var result = [];
  for (var i = 0; i < limit; i++) {
    var option = options[i];
    var label = __permagentOptionText(option.label || option.textContent || '');
    var value = __permagentOptionValue(option.value);
    var parent = option.parentElement;
    var disabledByGroup = !!(parent && parent.tagName && parent.tagName.toLowerCase() === 'optgroup' && parent.disabled);
    result.push({
      label: label.text,
      value: value.text,
      label_truncated: label.truncated,
      value_truncated: value.truncated,
      disabled: !!option.disabled || disabledByGroup || !!el.disabled,
      selected: !!option.selected,
    });
  }
  return { options: result, truncated: limit < options.length };
}

// The snapshot GENERATION currently stamped on the document.
//
// Refs are only meaningful within one generation. The webview is shared, but
// `data-permagent-ref` is a global DOM attribute while snapshot bookkeeping is
// per session: session B snapshotting the same tab clears and restamps every
// ref from 0, so session A acting on "ref 3" would silently resolve to B's
// element. The URL guard cannot catch it — same page, same URL. Stamping the
// generation on <html> and requiring a match makes a superseded ref fail loudly
// instead of hitting the wrong element. (#939)
function __permagentGeneration() {
  try {
    return document.documentElement.getAttribute('data-permagent-gen') || '';
  } catch (e) {
    return '';
  }
}

function __permagentStampGeneration(gen) {
  if (typeof gen !== 'string' || !gen) return '';
  try {
    document.documentElement.setAttribute('data-permagent-gen', gen);
    return gen;
  } catch (e) {
    return '';
  }
}

// ── Consequential controls (the browser's copy of the desktop gate) ─────────
//
// A click that buys, sends, deletes, submits or quits must ask the owner, as it
// does on the desktop (crates/goose/.../desktop/consequence.rs). The vocabulary
// below is that classifier's, plus checkout words; `consequence_vectors.json`
// next to this file is asserted by BOTH the Rust and the node tests, so the two
// cannot drift. Matching is by whole word, never substring ("Sendai" is safe).
var __PERMAGENT_CQ_PURCHASE = ['buy', 'purchase', 'pay', 'checkout', 'subscribe', 'donate'];
var __PERMAGENT_CQ_DELETE = ['delete', 'remove', 'erase', 'trash', 'discard', 'destroy', 'uninstall', 'wipe'];
var __PERMAGENT_CQ_SEND = ['send', 'post', 'publish', 'tweet', 'share', 'forward', 'reply'];
var __PERMAGENT_CQ_SUBMIT = ['submit', 'confirm', 'agree', 'accept', 'authorize', 'approve', 'apply', 'allow'];
var __PERMAGENT_CQ_SYSTEM = ['quit', 'logout', 'restart', 'reboot'];

function __permagentHasWord(toks, words) {
  for (var i = 0; i < toks.length; i++) if (words.indexOf(toks[i]) !== -1) return true;
  return false;
}
function __permagentHasPhrase(toks, phrase) {
  for (var i = 0; i + phrase.length <= toks.length; i++) {
    var ok = true;
    for (var j = 0; j < phrase.length; j++) if (toks[i + j] !== phrase[j]) { ok = false; break; }
    if (ok) return true;
  }
  return false;
}

// Class of one label ('' = none). Precedence: purchase > delete > send > submit > system.
function __permagentLabelClass(label) {
  var t = ('' + label).toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);
  if (!t.length) return '';
  var P = __permagentHasPhrase;
  if (__permagentHasWord(t, __PERMAGENT_CQ_PURCHASE) ||
      (__permagentHasWord(t, ['place', 'complete', 'submit', 'confirm']) && __permagentHasWord(t, ['order'])) ||
      P(t, ['order', 'now']) || P(t, ['check', 'out']) || P(t, ['add', 'payment']) || P(t, ['in', 'app', 'purchase'])) {
    return 'desktop_purchase';
  }
  if (__permagentHasWord(t, __PERMAGENT_CQ_DELETE) || P(t, ['move', 'to', 'trash']) || P(t, ['empty', 'trash']) ||
      P(t, ['clear', 'all']) || P(t, ['reset', 'all']) || P(t, ['factory', 'reset'])) {
    return 'desktop_delete';
  }
  if (__permagentHasWord(t, __PERMAGENT_CQ_SEND) || P(t, ['reply', 'all'])) return 'desktop_send';
  if (__permagentHasWord(t, __PERMAGENT_CQ_SUBMIT) || P(t, ['sign', 'in']) || P(t, ['log', 'in']) || P(t, ['i', 'agree'])) {
    return 'desktop_submit';
  }
  if (__permagentHasWord(t, __PERMAGENT_CQ_SYSTEM) || P(t, ['shut', 'down']) || P(t, ['log', 'out']) ||
      P(t, ['sign', 'out']) || P(t, ['force', 'quit'])) {
    return 'desktop_system';
  }
  return '';
}

// Words in a FORM'S ACTION path that make its submit button a purchase / delete.
var __PERMAGENT_CQ_ACTION_PURCHASE = ['checkout', 'pay', 'payment', 'purchase', 'buy', 'order', 'subscribe', 'subscription', 'donate'];
var __PERMAGENT_CQ_ACTION_DELETE = ['delete', 'remove', 'destroy', 'unsubscribe'];

// Roles that hold text or a value. Clicking one focuses, toggles or picks; its
// label names the setting ("Send me news"), not an action.
var __PERMAGENT_VALUE_ROLES = [
  'textbox', 'searchbox', 'combobox', 'slider', 'spinbutton', 'checkbox', 'radio', 'switch', 'option', 'tab',
];
// A custom control with more text than this is an area (a card, a list row), not
// a button: a word deep in its prose says nothing about what a click does.
var __PERMAGENT_CQ_LABEL_CHARS = 80;

// The consequence class of a live element ('' = none): by accessible name,
// aria-label, title, button text / value, and - for a submit control - the
// form's action. Only controls that can be clicked are judged; a SUBMIT-class
// word ("Accept all" on a cookie banner) counts only on a real form submit.
function __permagentConsequence(el, knownName) {
  try {
    var tag = el.tagName.toLowerCase();
    var attr = function (k) { return (el.getAttribute && el.getAttribute(k)) || ''; };
    var type = attr('type').toLowerCase();
    var roleAttr = attr('role').toLowerCase();
    var inputButton = tag === 'input' && ['submit', 'button', 'image', 'reset'].indexOf(type) !== -1;
    var has = function (k) { return !!(el.hasAttribute && el.hasAttribute(k)); };
    var pressable = tag === 'button' || tag === 'a' || tag === 'summary' || inputButton ||
      ['button', 'link', 'menuitem', 'menuitemcheckbox', 'menuitemradio'].indexOf(roleAttr) !== -1;
    // The snapshot also offers any element with a click handler or a tab stop.
    // A rich text editor is one of those only through its tab stop.
    var editor = has('contenteditable') && attr('contenteditable').toLowerCase() !== 'false';
    var custom = !pressable && tag !== 'input' && tag !== 'textarea' && tag !== 'select' &&
      __PERMAGENT_VALUE_ROLES.indexOf(roleAttr) === -1 &&
      (has('onclick') || (!editor && has('tabindex') && attr('tabindex') !== '-1'));
    if (!pressable && !custom) return '';
    var form = el.form || (el.closest && el.closest('form')) || null;
    var isSubmit = inputButton
      ? (type === 'submit' || type === 'image')
      : (tag === 'button' && (type === '' || type === 'submit') && !!form);
    var name = knownName === undefined ? __permagentName(el) : knownName;
    var own = (el.textContent || '').replace(/\s+/g, ' ').trim();
    if (custom && own.length > __PERMAGENT_CQ_LABEL_CHARS) {
      // Keep how an area begins ("Buy now - arrives tomorrow ..."), drop the rest.
      if (name === __permagentClamp(own)) name = '';
      own = own.split(' ').slice(0, 3).join(' ');
    }
    var texts = [name, attr('aria-label'), attr('title')];
    if (inputButton) texts.push(el.value != null ? String(el.value) : '');
    if (own) texts.push(own.slice(0, 120));
    for (var i = 0; i < texts.length; i++) {
      if (!texts[i] || texts.indexOf(texts[i]) !== i) continue;
      var c = __permagentLabelClass(texts[i]);
      if (c === 'desktop_submit' && !isSubmit) continue;
      if (c) return c;
    }
    if (isSubmit && form && form.getAttribute) {
      var action = ('' + (form.getAttribute('action') || '')).toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);
      if (__permagentHasWord(action, __PERMAGENT_CQ_ACTION_DELETE)) return 'desktop_delete';
      if (__permagentHasWord(action, __PERMAGENT_CQ_ACTION_PURCHASE)) return 'desktop_purchase';
    }
    return '';
  } catch (e) {
    return '';
  }
}

// Walk the interactive elements, stamp fresh refs, return the compact list.
// Renumbers from 0 every call (clears prior refs first) so a snapshot always
// supersedes the last — refs are never carried across snapshots.
function __permagentSnapshot(maxEls, gen) {
  var cap = typeof maxEls === 'number' && maxEls > 0 ? maxEls : 150;
  var url = location.href || '';
  if (!__permagentIsWebScheme(location.protocol)) {
    return { url: url, elements: [], truncated: false, status: 'refused_scheme', generation: '' };
  }
  var generation = __permagentStampGeneration(gen);
  var stale = document.querySelectorAll('[data-permagent-ref]');
  for (var s = 0; s < stale.length; s++) stale[s].removeAttribute('data-permagent-ref');
  var staleCq = document.querySelectorAll('[data-permagent-cq]');
  for (var sc = 0; sc < staleCq.length; sc++) staleCq[sc].removeAttribute('data-permagent-cq');

  var nodes = document.querySelectorAll(__PERMAGENT_INTERACTIVE_SELECTOR);
  var layoutReady = __permagentHasLayout();
  var targets = [];
  var elements = [];
  var truncated = false;
  var remainingOptions = __PERMAGENT_SELECT_OPTIONS_PER_SNAPSHOT;
  var n = 0;
  for (var i = 0; i < nodes.length; i++) {
    var el = nodes[i];
    if (!__permagentVisible(el, layoutReady)) continue;
    if (n >= cap) {
      truncated = true;
      break;
    }
    targets.push(el);
    var entry = { ref: n, role: __permagentRole(el), name: __permagentName(el), tag: el.tagName.toLowerCase() };
    var cq = __permagentConsequence(el, entry.name);
    if (cq) entry.consequence = cq;
    var val = __permagentValue(el, entry.name);
    if (val !== undefined && val !== null) entry.value = val;
    if (entry.tag === 'select') {
      var optionData = __permagentSelectOptionData(el, remainingOptions);
      entry.options = optionData.options;
      entry.options_truncated = optionData.truncated;
      remainingOptions = Math.max(0, remainingOptions - optionData.options.length);
    }
    elements.push(entry);
    n++;
  }
  // Finish geometry and label reads before writing any new handles.
  for (var r = 0; r < targets.length; r++) {
    targets[r].setAttribute('data-permagent-ref', String(r));
    if (elements[r].consequence) targets[r].setAttribute('data-permagent-cq', elements[r].consequence);
  }
  return {
    url: url,
    elements: elements,
    truncated: truncated,
    status: 'ok',
    generation: generation,
  };
}

// Real sites listen on the pointer/mouse sequence, not only 'click'. Dispatch
// the sequence, then fire the ONE authoritative activation (native click(),
// which also performs the default action: checkbox toggle, link nav, submit).
function __permagentClick(el) {
  // No `view` — it's optional, and jsdom (and some engines) reject a cross-realm
  // window as the event view. el.click() below fires the authoritative click.
  var opts = { bubbles: true, cancelable: true };
  ['pointerdown', 'mousedown', 'pointerup', 'mouseup'].forEach(function (type) {
    var usePointer = type.indexOf('pointer') === 0 && typeof window.PointerEvent === 'function';
    var ev;
    try {
      ev = usePointer ? new window.PointerEvent(type, opts) : new window.MouseEvent(type, opts);
    } catch (e) {
      ev = new window.MouseEvent(type, opts);
    }
    el.dispatchEvent(ev);
  });
  if (typeof el.click === 'function') {
    el.click();
  } else {
    el.dispatchEvent(new window.MouseEvent('click', opts));
  }
}

// ── What a click did ────────────────────────────────────────────────────────
//
// A page often answers a click later: a request, a timer, a navigation. So the
// document is watched from just before the click, and `browser.rs` asks again
// and again from outside until the page is quiet. Nothing in here waits, which
// keeps the page's own thread free and lets the question outlive a navigation:
// that one takes this script and the watch with it.

function __permagentNow() {
  return window.performance && window.performance.now ? window.performance.now() : Date.now();
}

function __permagentStopWatch() {
  var watch = window.__permagentWatching;
  window.__permagentWatching = undefined;
  if (watch && typeof watch.stop === 'function') watch.stop();
}

// `changed` is true for a document that is itself the change.
function __permagentWatch(changed) {
  __permagentStopWatch();
  var watch = { changed: changed, at: __permagentNow(), url: location.href, leaving: false };
  window.__permagentWatching = watch;
  function mark() {
    watch.changed = true;
    watch.at = __permagentNow();
  }
  function read(records) {
    for (var i = 0; i < records.length; i++) {
      // The refs a snapshot writes are not the page's doing.
      if (records[i].type === 'attributes' && records[i].attributeName && records[i].attributeName.indexOf('data-permagent-') === 0) continue;
      mark();
      return;
    }
  }
  function leave() {
    watch.leaving = true;
  }
  try {
    var observer = new window.MutationObserver(read);
    observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
    // Ticking a box changes the page without touching the document.
    document.addEventListener('input', mark, true);
    document.addEventListener('change', mark, true);
    // A submitted form leaves the old page up, and quiet, until the server answers.
    window.addEventListener('beforeunload', leave);
    watch.flush = function () {
      read(observer.takeRecords());
      if (location.href !== watch.url) {
        watch.url = location.href;
        mark();
      }
    };
    watch.stop = function () {
      observer.disconnect();
      document.removeEventListener('input', mark, true);
      document.removeEventListener('change', mark, true);
      window.removeEventListener('beforeunload', leave);
    };
  } catch (e) {
    // The click matters more than the watch. "Still changing" is the answer
    // that claims nothing.
    leave();
  }
}

// What the watch has seen so far. A document without a watch took the place of
// the one that was clicked.
function __permagentChangeState() {
  if (!window.__permagentWatching) __permagentWatch(true);
  var watch = window.__permagentWatching;
  if (watch.flush) watch.flush();
  return {
    changed: watch.changed,
    quiet_ms: Math.max(0, Math.round(__permagentNow() - watch.at)),
    loading: watch.leaving || document.readyState === 'loading',
  };
}

// Set an input/textarea value through the NATIVE setter so React's controlled
// inputs (which shadow the value property) still observe the change.
function __permagentSetNativeValue(el, value) {
  var proto =
    el.tagName.toLowerCase() === 'textarea'
      ? window.HTMLTextAreaElement.prototype
      : window.HTMLInputElement.prototype;
  var desc = Object.getOwnPropertyDescriptor(proto, 'value');
  if (desc && desc.set) {
    desc.set.call(el, value);
  } else {
    el.value = value;
  }
}

function __permagentType(el, text) {
  if (typeof el.focus === 'function') el.focus();
  var tag = el.tagName.toLowerCase();
  if (tag === 'input' || tag === 'textarea') {
    __permagentSetNativeValue(el, text);
    el.dispatchEvent(new window.Event('input', { bubbles: true }));
    el.dispatchEvent(new window.Event('change', { bubbles: true }));
    return true;
  }
  if (el.isContentEditable) {
    el.textContent = text;
    el.dispatchEvent(new window.Event('input', { bubbles: true }));
    return true;
  }
  if ('value' in el) {
    el.value = text;
    el.dispatchEvent(new window.Event('input', { bubbles: true }));
    return true;
  }
  return false;
}

// Select an <option> by its value OR its visible label. Returns false if nothing
// matched, so the caller can report a structured error instead of silently
// leaving the control unchanged.
function __permagentSelect(el, value) {
  if (el.tagName.toLowerCase() !== 'select') {
    if ('value' in el) {
      el.value = value;
      el.dispatchEvent(new window.Event('change', { bubbles: true }));
      return { ok: true };
    }
    return { ok: false, error: 'element does not expose a selectable value' };
  }
  var options = el.options || [];
  var matches = [];
  for (var i = 0; i < options.length; i++) {
    var o = options[i];
    var label = (o.label || o.textContent || '').replace(/\s+/g, ' ').trim();
    if (o.value === value || label === value) {
      var parent = o.parentElement;
      var disabledByGroup = !!(parent && parent.tagName && parent.tagName.toLowerCase() === 'optgroup' && parent.disabled);
      matches.push({ option: o, index: i, disabled: !!o.disabled || disabledByGroup || !!el.disabled,
        truncated: (o.value === value && o.value.length > __PERMAGENT_SELECT_OPTION_TEXT_CHARS)
          || (label === value && label.length > __PERMAGENT_SELECT_OPTION_TEXT_CHARS) });
    }
  }
  if (matches.length === 0) return { ok: false, error: 'no option matched' };
  if (matches.length > 1) return { ok: false, error: 'option label or value is ambiguous' };
  if (matches[0].disabled) return { ok: false, error: 'matching option is disabled' };
  if (matches[0].truncated) return { ok: false, error: 'matching option exceeds the snapshot text limit' };
  el.selectedIndex = matches[0].index;
  el.dispatchEvent(new window.Event('input', { bubbles: true }));
  el.dispatchEvent(new window.Event('change', { bubbles: true }));
  return { ok: true };
}

// Find a ref and act on it. Always returns a FRESH snapshot on success so the
// caller re-grounds on post-action refs (Playwright-MCP's key discipline).
// A missing ref is a structured error, never a throw.
// `expectedGen` is the generation the caller's refs were stamped in; `nextGen`
// stamps the fresh post-action snapshot. Both may be omitted (older callers),
// in which case the generation check is skipped and behavior is unchanged.
function __permagentAct(args, maxEls, expectedGen, nextGen) {
  if (!__permagentIsWebScheme(location.protocol)) {
    return { ok: false, error: 'refused_scheme: only http(s) pages can be acted on' };
  }
  // Refuse a ref from a superseded snapshot BEFORE touching the page: another
  // session may have restamped these numbers onto different elements. (#939)
  if (typeof expectedGen === 'string' && expectedGen && __permagentGeneration() !== expectedGen) {
    return {
      ok: false,
      error:
        'the page was re-snapshotted since these refs were taken — take a fresh get_page_snapshot before acting',
    };
  }
  var refId = args && args.ref;
  var action = args && args.action;
  var value = args && args.value;
  var el = document.querySelector('[data-permagent-ref="' + refId + '"]');
  if (!el) {
    return {
      ok: false,
      error: 'ref ' + refId + ' not found — the page may have changed; take a fresh get_page_snapshot',
    };
  }
  try {
    // Visibility and editability can change without a navigation or a new
    // generation. Check before even the first pointer or input event.
    var editing = action === 'type' || action === 'select';
    if (!__permagentVisible(el, __permagentHasLayout()) ||
        (el.closest && el.closest('[inert], [aria-disabled="true"]')) ||
        (editing && (el.readOnly || el.getAttribute('aria-readonly') === 'true'))) {
      return {
        ok: false,
        error: 'This control is hidden, disabled or read only. Check the refreshed page.',
        snapshot: __permagentSnapshot(maxEls, nextGen),
      };
    }
    if (action === 'click') {
      // The control may have become consequential since the snapshot the
      // approval gate judged ("Next" turned into "Place order"): refuse it.
      var liveCq = __permagentConsequence(el);
      var snapCq = (el.getAttribute && el.getAttribute('data-permagent-cq')) || '';
      if (liveCq && liveCq !== snapCq) {
        return {
          ok: false,
          error:
            'refused: this control changed since the snapshot and is now a ' + liveCq.replace('desktop_', '') +
            ' action the approval gate has not seen — take a fresh get_page_snapshot and try again',
          snapshot: __permagentSnapshot(maxEls, nextGen),
        };
      }
      __permagentWatch(false);
      __permagentClick(el);
    } else if (action === 'type') {
      if (__permagentIsSensitive(el)) {
        return {
          ok: false,
          error:
            'refused: this looks like a password, card or other secret field — the user must enter secrets themselves',
          snapshot: __permagentSnapshot(maxEls, nextGen),
        };
      }
      // Check the result, exactly as `select` does below. `__permagentType`
      // returns false for an element with no `value` property (a div, a
      // contenteditable, the wrong ref) and the text goes nowhere — but this
      // caller used to discard that and fall through to `{ ok: true }`, so the
      // model was told the typing worked and browser.rs printed "Done". An
      // action that did nothing must never report success.
      var typed = __permagentType(el, value == null ? '' : String(value));
      if (!typed) {
        return {
          ok: false,
          error: 'element does not accept text input (' + el.tagName.toLowerCase() + ')',
          snapshot: __permagentSnapshot(maxEls, nextGen),
        };
      }
    } else if (action === 'select') {
      if (__permagentIsSensitive(el)) {
        return {
          ok: false,
          error:
            'refused: this looks like a password, card or other secret field — the user must enter secrets themselves',
          snapshot: __permagentSnapshot(maxEls, nextGen),
        };
      }
      var selected = __permagentSelect(el, value == null ? '' : String(value));
      if (!selected.ok) {
        var quotedValue = JSON.stringify(String(value == null ? '' : value).slice(0, 120));
        return {
          ok: false,
          error: selected.error + ' for ' + quotedValue,
          snapshot: __permagentSnapshot(maxEls, nextGen),
        };
      }
    } else {
      return { ok: false, error: 'unknown action: ' + action };
    }
  } catch (e) {
    __permagentStopWatch();
    return { ok: false, error: 'action failed: ' + (e && e.message ? e.message : String(e)) };
  }
  return { ok: true, snapshot: __permagentSnapshot(maxEls, nextGen) };
}
