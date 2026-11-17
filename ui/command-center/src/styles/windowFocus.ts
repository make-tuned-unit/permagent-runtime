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
 *     `document.hasFocus()` is still true) is not the window going inactive.
 *     But once focus is in the frame, the window gets no further `blur` when
 *     the user then leaves the app — the frame's own window takes that one —
 *     so while focus is in a frame `document.hasFocus()` is re-checked on a
 *     short timer (R3), which stops when focus comes back (`focus`), when the
 *     window is seen to go inactive, or on cleanup;
 *   - `visibilitychange`: a hidden document is always inactive.
 * Fail-soft like the Reduce Transparency bridge: outside Tauri the DOM
 * signals are the whole story.
 */

let _started = false;
let _dispose: (() => void) | null = null;

/** How often `document.hasFocus()` is re-checked while focus is inside an
 *  iframe (browser only, R3). */
export const FRAME_FOCUS_RECHECK_MS = 500;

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
  const hasFocus = () => typeof document.hasFocus === 'function' && document.hasFocus();
  let frameRecheck: ReturnType<typeof setInterval> | null = null;
  // Where the frame is the active element but hasFocus() already says no
  // (R2-M1's second case), that answer is not trusted until hasFocus() has
  // been seen true since the blur: only a true -> false change is the
  // window going inactive.
  let frameSeenFocused = false;
  const stopFrameRecheck = () => {
    if (frameRecheck !== null) { clearInterval(frameRecheck); frameRecheck = null; }
  };
  /** Focus is in a frame: the next blur this window sees is not coming. */
  const recheckFrameFocus = () => {
    if (hasFocus()) { frameSeenFocused = true; return; }
    if (!frameSeenFocused) return;
    domFocused = false;
    stopFrameRecheck();
    apply();
  };
  const onFocus = () => { domFocused = true; stopFrameRecheck(); apply(); };
  const onBlur = () => {
    if (inTauri) return;
    domFocused = document.activeElement instanceof HTMLIFrameElement || hasFocus();
    if (!domFocused) stopFrameRecheck();
    else if (frameRecheck === null) {
      frameSeenFocused = hasFocus();
      frameRecheck = setInterval(recheckFrameFocus, FRAME_FOCUS_RECHECK_MS);
    }
    apply();
  };
  const onVisibility = () => {
    if (frameRecheck !== null) recheckFrameFocus();
    apply();
  };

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
    stopFrameRecheck();
    window.removeEventListener('focus', onFocus);
    window.removeEventListener('blur', onBlur);
    document.removeEventListener('visibilitychange', onVisibility);
    unlistenNative?.();
    _started = false;
    _dispose = null;
  };
  return _dispose;
}
