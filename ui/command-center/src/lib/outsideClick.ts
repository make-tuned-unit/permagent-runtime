/**
 * Dismiss a transient layer (a menu, a popover, a tray) when a press outside
 * it COMPLETES — on the click, not on the press (C6; validation report T9,
 * WCAG 2.5.2 Pointer Cancellation: "the down-event of the pointer is not used
 * to execute any part of the function").
 *
 * The down-event only records where the press began. The layer closes on the
 * click that follows, and only if the press both started and ended outside:
 * so a press can still be abandoned by releasing back inside, and a drag that
 * began inside the layer (selecting text in it) never closes it.
 *
 * Capture phase, as the hand-rolled versions were: it runs even when the
 * surface that was clicked stops propagation.
 */
export function listenOutsideClick(
  isInside: (target: Node) => boolean,
  onOutside: (event: MouseEvent) => void,
  doc: Document = document,
): () => void {
  let startedOutside = false;
  const down = (event: Event) => {
    startedOutside = !(event.target instanceof Node) || !isInside(event.target);
  };
  const click = (event: MouseEvent) => {
    const outside = !(event.target instanceof Node) || !isInside(event.target);
    if (startedOutside && outside) onOutside(event);
    startedOutside = false;
  };
  doc.addEventListener('pointerdown', down, true);
  doc.addEventListener('mousedown', down, true);
  doc.addEventListener('click', click, true);
  return () => {
    doc.removeEventListener('pointerdown', down, true);
    doc.removeEventListener('mousedown', down, true);
    doc.removeEventListener('click', click, true);
  };
}
