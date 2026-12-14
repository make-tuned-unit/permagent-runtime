export interface BrowserNavigationRequest {
  url: string;
  requestId: string;
  deadlineUnixMs: number;
}

export interface BrowserNavigationPayload {
  url?: unknown;
  request_id?: unknown;
  deadline_unix_ms?: unknown;
}

export function parseBrowserNavigationPayload(payload: BrowserNavigationPayload): BrowserNavigationRequest | null {
  if (typeof payload.url !== 'string' || !/^https?:\/\//i.test(payload.url)) return null;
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
    this.latestRequestId = request.requestId;

    let pending = false;
    try {
      pending = await this.deps.isPending(request.requestId);
    } catch {
      return 'expired';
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
