/**
 * Window focus as an attribute stylesheets can key on (X3; spec §1.1 "Window
 * focus" — glass recedes, selection turns grey and prominent buttons go
 * neutral when a Mac window is not key; §7 "Inactive window").
 *
 * `<html data-inactive="true|false">`, the same 'true'/'false' convention as
 * `data-reduce-motion` / `data-reduce-transparency` / `data-increase-contrast`.
 *
 * Sources, best first:
 *   - the native window's focus (Tauri `onFocusChanged`, seeded from
 *     `isFocused()` once subscribed — the event only reports CHANGES, so a
 *     window that started, or went, unfocused before the listener was up
 *     stayed 'active'; R2-M1). Under Tauri a DOM `blur` is ignored
 *     altogether: it also fires when focus moves into a native child webview
 *     (the in-app browser) or an iframe while the window itself is still key;
 *   - DOM `focus`/`blur` on window (a browser, tests). In a browser, a blur
 *     whose focus went into an iframe (`activeElement` is the frame, or
 *     `document.hasFocus()` is still true) is not the window going inactive;
 *   - `visibilitychange`: a hidden document is always inactive.
 * Fail-soft like the Reduce Transparency bridge: outside Tauri the DOM
 * signals are the whole story.
 */

let _started = false;
let _dispose: (() => void) | null = null;

/** Start the bridge (idempotent). Returns the function that stops it. */
export function initWindowFocusBridge(): () => void {
  if (_started && _dispose) return _dispose;
  if (typeof window === 'undefined' || typeof document === 'undefined') return () => {};
  _started = true;

  let domFocused = typeof document.hasFocus === 'function' ? document.hasFocus() : true;
  let nativeFocused: boolean | null = null;
  let live = true;
  let unlistenNative: (() => void) | null = null;

  const apply = () => {
    const focused = nativeFocused ?? domFocused;
    const active = focused && document.visibilityState !== 'hidden';
    document.documentElement.dataset.inactive = active ? 'false' : 'true';
  };
  const inTauri = '__TAURI_INTERNALS__' in window;
  const onFocus = () => { domFocused = true; apply(); };
  const onBlur = () => {
    if (inTauri) return;
    domFocused = document.activeElement instanceof HTMLIFrameElement
      || (typeof document.hasFocus === 'function' && document.hasFocus());
    apply();
  };
  const onVisibility = () => apply();

  window.addEventListener('focus', onFocus);
  window.addEventListener('blur', onBlur);
  document.addEventListener('visibilitychange', onVisibility);
  apply();

  if (inTauri) {
    import('@tauri-apps/api/window')
      .then(async ({ getCurrentWindow }) => {
        const win = getCurrentWindow();
        const unlisten = await win.onFocusChanged(({ payload }) => {
          nativeFocused = Boolean(payload);
          apply();
        });
        if (!live) { unlisten(); return; }
        unlistenNative = unlisten;
        // Seed (R2-M1): unless an event already reported, ask once.
        const focused = await win.isFocused().catch(() => null);
        if (live && nativeFocused === null && focused !== null) {
          nativeFocused = focused;
          apply();
        }
      })
      .catch(() => { /* no window API: the DOM signals stand */ });
  }

  _dispose = () => {
    live = false;
    window.removeEventListener('focus', onFocus);
    window.removeEventListener('blur', onBlur);
    document.removeEventListener('visibilitychange', onVisibility);
    unlistenNative?.();
    _started = false;
    _dispose = null;
  };
  return _dispose;
}
