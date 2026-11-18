/**
 * The seam between the meetings library's "New meeting" button and the recorder.
 * The library dispatches `permagent:new-meeting` on `window` with
 * `detail.anchor` (an element, a DOMRect, or null). The recorder subscribes here
 * and opens its Start popover there. While anyone is subscribed
 * `window.__permagentNewMeetingListener` is true, so the button can tell a live
 * recorder from none. (To be reconciled with `components/meetings/newMeeting.ts`
 * at merge: same event name and detail shape.)
 */
export const NEW_MEETING_EVENT = 'permagent:new-meeting';

export type NewMeetingAnchor = HTMLElement | DOMRect | null;

declare global {
  interface Window { __permagentNewMeetingListener?: boolean }
}

/** Subscribe to new-meeting requests. Returns the unsubscribe function. */
export function onNewMeetingRequest(handler: (anchor: NewMeetingAnchor) => void): () => void {
  const listener = (e: Event) => handler((e as CustomEvent<{ anchor?: NewMeetingAnchor }>).detail?.anchor ?? null);
  window.addEventListener(NEW_MEETING_EVENT, listener);
  window.__permagentNewMeetingListener = true;
  return () => {
    window.removeEventListener(NEW_MEETING_EVENT, listener);
    window.__permagentNewMeetingListener = false;
  };
}

/** An element-shaped stand-in for a bare rectangle, so a popover can anchor to it. */
export function anchorFromRect(rect: DOMRect): HTMLElement {
  return { getBoundingClientRect: () => rect, contains: () => false, focus: () => {} } as unknown as HTMLElement;
}
