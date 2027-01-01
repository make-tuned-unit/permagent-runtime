export interface BrowserNavigationRequest {
  url: string;
  requestId: string;
  deadlineUnixMs: number;
}

export interface BrowserNavigationPayload {
  url?: unknown;
  request_id?: unknown;
  deadline_unix_ms?: unknown;
  remote_audit?: unknown;
}

/** Remote work can be approved downstairs while someone is using this Mac. */
export function mayShowMobileRequest(state: {
  activePanel: string;
  goalDetail: unknown;
  overlayBlockingBrowser: number;
}, view: Document): boolean {
  // The last meeting stays selected for Back even when the current panel
  // is Home. Goal detail, modal reviews and editable elements take priority.
  return view.visibilityState === 'visible' && state.activePanel === 'chat' &&
    !state.goalDetail && !state.overlayBlockingBrowser &&
    !view.querySelector('[aria-modal="true"], [data-follow-controls="paused"]') &&
    !view.activeElement?.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"]');
}

/** A failed native pane can leave a pending ID in the store after the hub
 * has timed out. Respect a live claim without having to clear someone else's. */
export function browserHasNavigation(state: {
  pendingBrowserNavigationRequestId: string | null;
  pendingBrowserNavigationDeadlineUnixMs: number | null;
}, now = Date.now()): boolean {
  const deadline = state.pendingBrowserNavigationDeadlineUnixMs;
  return !!state.pendingBrowserNavigationRequestId && (deadline == null || deadline > now);
}

export function parseBrowserNavigationPayload(payload: BrowserNavigationPayload): BrowserNavigationRequest | null {
  if (typeof payload.url !== 'string' || !/^https?:\/\//i.test(payload.url)) return null;
  if (payload.remote_audit !== undefined && typeof payload.remote_audit !== 'boolean') return null;
  if (typeof payload.request_id !== 'string' || payload.request_id.length === 0) return null;
  if (!Number.isSafeInteger(payload.deadline_unix_ms) || (payload.deadline_unix_ms as number) <= 0) return null;
  return {
    url: payload.url,
    requestId: payload.request_id,
    deadlineUnixMs: payload.deadline_unix_ms as number,
  };
}

export function isCurrentBrowserNavigation(
  requestId: string,
  deadlineUnixMs: number,
  pendingRequestId: string | null,
  pendingDeadlineUnixMs: number | null,
  now: number,
): boolean {
  return requestId === pendingRequestId
    && deadlineUnixMs === pendingDeadlineUnixMs
    && now < deadlineUnixMs;
}

export async function canStartBrowserNavigation(
  requestId: string,
  deadlineUnixMs: number,
  now: () => number,
  isCurrent: () => boolean,
  isPending: (requestId: string) => Promise<boolean>,
): Promise<boolean> {
  if (now() >= deadlineUnixMs || !isCurrent()) return false;
  try {
    if (!(await isPending(requestId))) return false;
  } catch {
    return false;
  }
  return now() < deadlineUnixMs && isCurrent();
}

/**
 * Serializes live navigation events and rejects expired/replayed or superseded
 * requests before they reach the browser store. The claim callback asks the
 * daemon whether the matching request slot is still open; the deadline is the
 * same absolute deadline enforced by the route.
 */
export class BrowserNavigationDispatcher {
  private latestRequestId: string | null = null;

  constructor(private readonly deps: {
    now: () => number;
    isPending: (requestId: string) => Promise<boolean>;
    canShowRemoteAudit?: () => boolean;
    open: (url: string, requestId: string, deadlineUnixMs: number) => boolean;
    reject: (requestId: string, reason: string) => Promise<void>;
  }) {}

  isCurrent(request: BrowserNavigationRequest): boolean {
    return this.latestRequestId === request.requestId && this.deps.now() < request.deadlineUnixMs;
  }

  async dispatch(payload: BrowserNavigationPayload): Promise<'invalid' | 'expired' | 'superseded' | 'refused' | 'opened'> {
    const request = parseBrowserNavigationPayload(payload);
    if (!request) return 'invalid';
    if (this.deps.now() >= request.deadlineUnixMs) return 'expired';
    const mayOpen = () => payload.remote_audit !== true || this.deps.canShowRemoteAudit?.() === true;
    const admitted = mayOpen();
    // A remote request that cannot open must not replace a local navigation.
    if (admitted) this.latestRequestId = request.requestId;

    let pending = false;
    try {
      pending = await this.deps.isPending(request.requestId);
    } catch {
      return 'expired';
    }
    // The owner may have intervened while we checked the request slot.
    if (pending && this.deps.now() < request.deadlineUnixMs && (!admitted || !mayOpen())) {
      await this.deps.reject(request.requestId, 'The Mac is in use or following is paused.');
      return 'refused';
    }
    if (!pending || !this.isCurrent(request)) {
      if (pending && this.latestRequestId !== request.requestId) {
        await this.deps.reject(request.requestId, 'A newer browser navigation replaced this request.');
        return 'superseded';
      }
      return 'expired';
    }

    if (!this.deps.open(request.url, request.requestId, request.deadlineUnixMs)) {
      await this.deps.reject(request.requestId, 'No Build browser workspace is available.');
      return 'refused';
    }
    return 'opened';
  }
}
