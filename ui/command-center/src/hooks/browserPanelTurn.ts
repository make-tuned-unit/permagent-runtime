/**
 * Which browser panel answers first when more than one hears the same request.
 *
 * The daemon takes the first answer, and a panel with nothing to show is the
 * quickest to say so. So the panel whose page the user is looking at answers at
 * once, and the others wait long enough for it to have read its page: what they
 * have to say counts only when nobody spoke before them.
 */

/** A page in a window the user can see but is not working in. */
export const UNFOCUSED_TURN_MS = 400;
/** A page in a hidden window or a workspace that is not on screen. */
export const HIDDEN_TURN_MS = 800;
/** No page to answer with. */
export const NO_PAGE_TURN_MS = 1200;

export interface BrowserPanelState {
  hasPage: boolean;
  /** This panel is on the workspace its window shows. */
  shown: boolean;
}

/** The native window's focus. The page of the panel is a webview of its own, so
 *  this document has no DOM focus while the user is working in that page. */
async function windowFocused(): Promise<boolean> {
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    return await getCurrentWindow().isFocused();
  } catch {
    return document.hasFocus();
  }
}

/** Wait for this panel's turn. `panels` is how many the daemon knows to be
 *  listening; alone, there is nobody to wait for. */
export async function waitForPanelTurn(panels: unknown, panel: BrowserPanelState): Promise<void> {
  if (panels === 1) return;
  let wait = 0;
  if (!panel.hasPage) wait = NO_PAGE_TURN_MS;
  else if (!panel.shown || document.visibilityState === 'hidden') wait = HIDDEN_TURN_MS;
  else if (!(await windowFocused())) wait = UNFOCUSED_TURN_MS;
  if (wait) await new Promise((resolve) => setTimeout(resolve, wait));
}
