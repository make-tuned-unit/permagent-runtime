/**
 * "New meeting" from the library. The start popover belongs to the recorder
 * (another node); this is the one seam: the library asks, the recorder answers.
 *
 * The recorder subscribes with `onNewMeeting(handler)`, which opens its start
 * popover anchored to `detail.anchor`. The library shows its New meeting button
 * ONLY while a listener is registered (`hasNewMeetingListener`), so there is
 * never a button that does nothing.
 */
export const NEW_MEETING_EVENT = 'permagent:new-meeting';

let listeners = 0;
const subscribers = new Set<() => void>();

export function hasNewMeetingListener(): boolean { return listeners > 0; }
/** For `useSyncExternalStore`: re-render when a listener registers or leaves. */
export function subscribeNewMeetingListener(cb: () => void): () => void {
  subscribers.add(cb);
  return () => { subscribers.delete(cb); };
}

/** Register the recorder's handler. Returns the unsubscribe function. */
/** An element, or its rectangle (the rail's Record row gives a rectangle). */
export type NewMeetingAnchor = HTMLElement | DOMRect | null;

export function onNewMeeting(handler: (anchor: NewMeetingAnchor) => void): () => void {
  const fn = (e: Event) => handler((e as CustomEvent<{ anchor?: NewMeetingAnchor }>).detail?.anchor ?? null);
  window.addEventListener(NEW_MEETING_EVENT, fn);
  listeners += 1;
  subscribers.forEach(cb => cb());
  return () => {
    window.removeEventListener(NEW_MEETING_EVENT, fn);
    listeners = Math.max(0, listeners - 1);
    subscribers.forEach(cb => cb());
  };
}

/** An element-shaped stand-in for a bare rectangle, so a popover can anchor to it. */
export function anchorFromRect(rect: DOMRect): HTMLElement {
  return { getBoundingClientRect: () => rect, contains: () => false, focus: () => {} } as unknown as HTMLElement;
}

export function requestNewMeeting(anchor?: NewMeetingAnchor): void {
  window.dispatchEvent(new CustomEvent(NEW_MEETING_EVENT, { detail: { anchor: anchor ?? null } }));
}
