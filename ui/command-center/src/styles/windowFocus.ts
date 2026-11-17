/**
 * Window focus as an attribute stylesheets can key on (X3; spec §1.1 "Window
 * focus" — glass recedes, selection turns grey and prominent buttons go
 * neutral when a Mac window is not key; §7 "Inactive window").
 *
 * `<html data-inactive="true|false">`, the same 'true'/'false' convention as
 * `data-reduce-motion` / `data-reduce-transparency` / `data-increase-contrast`.
 *
 * Sources, best first:
 *   - the native window's focus (Tauri `onFocusChanged`) once it reports —
 *     DOM `blur` also fires when focus moves into a native child webview (the
 *     in-app browser) while the window itself is still key, so once the
 *     native signal is live, DOM focus/blur no longer decide;
 *   - DOM `focus`/`blur` on window (a browser, tests, before the native
 *     listener is up);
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
  const onFocus = () => { domFocused = true; apply(); };
  const onBlur = () => { domFocused = false; apply(); };
  const onVisibility = () => apply();

  window.addEventListener('focus', onFocus);
  window.addEventListener('blur', onBlur);
  document.addEventListener('visibilitychange', onVisibility);
  apply();

  if ('__TAURI_INTERNALS__' in window) {
    import('@tauri-apps/api/window')
      .then(({ getCurrentWindow }) => getCurrentWindow().onFocusChanged(({ payload }) => {
        nativeFocused = Boolean(payload);
        apply();
      }))
      .then(unlisten => { if (live) unlistenNative = unlisten; else unlisten(); })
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
