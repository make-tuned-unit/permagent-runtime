/**
 * "New meeting" from the library. The start popover belongs to the recorder
 * (another node); this is the one seam: the library asks, the recorder answers.
 * The recorder listens for this event and opens its start popover anchored to
 * `detail.anchor`. Until it does, the button does nothing harmful.
 */
export const NEW_MEETING_EVENT = 'permagent:new-meeting';

export function requestNewMeeting(anchor?: HTMLElement | null): void {
  window.dispatchEvent(new CustomEvent(NEW_MEETING_EVENT, { detail: { anchor: anchor ?? null } }));
}
