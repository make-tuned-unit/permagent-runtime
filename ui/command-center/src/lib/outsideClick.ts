/**
 * Dismiss a transient layer (a menu, a popover, a tray, a picker) when the
 * user clicks outside it — on the completed click, not the press (C6;
 * validation report T9, WCAG 2.5.2 Pointer Cancellation: "the down-event of
 * the pointer is not used to execute any part of the function").
 *
 * A primary click dismisses only when the press went DOWN outside AND came
 * UP outside: so a press can still be abandoned by releasing back inside, and
 * a drag that began inside the layer — selecting text in its filter field,
 * then releasing over the scrim — never dismisses it. The down- and up-events
 * only record where the pointer was; the dismissal happens on the click.
 *
 * A press that is cancelled (`pointercancel`), or a non-primary press, clears
 * the record, so a stale press can never dismiss on a later synthetic click.
 *
 * A secondary click (`contextmenu`) outside dismisses too, as a native menu
 * does when you right-click elsewhere.
 *
 * Capture phase: it runs even when the surface that was clicked stops
 * propagation.
 */
export function listenOutsideClick(
  isInside: (target: Node) => boolean,
  onOutside: (event: MouseEvent) => void,
  doc: Document = document,
): () => void {
  const outside = (event: Event) => !(event.target instanceof Node) || !isInside(event.target);
  let downOutside = false;
  let upOutside = false;
  const reset = () => { downOutside = false; upOutside = false; };
  // Only a primary press can start a dismissing click: a right/middle press
  // never fires `click`, so its flag would linger and dismiss on a later
  // synthetic click (element.click(), keyboard activation).
  const down = (event: Event) => {
    if ((event as MouseEvent).button) { reset(); return; }
    downOutside = outside(event); upOutside = false;
  };
  const up = (event: Event) => { upOutside = outside(event); };
  const click = (event: MouseEvent) => {
    if (downOutside && upOutside && outside(event)) onOutside(event);
    downOutside = false;
    upOutside = false;
  };
  const context = (event: MouseEvent) => { reset(); if (outside(event)) onOutside(event); };
  doc.addEventListener('pointerdown', down, true);
  doc.addEventListener('mousedown', down, true);
  doc.addEventListener('pointerup', up, true);
  doc.addEventListener('mouseup', up, true);
  doc.addEventListener('click', click, true);
  doc.addEventListener('pointercancel', reset, true);
  doc.addEventListener('contextmenu', context, true);
  return () => {
    doc.removeEventListener('pointerdown', down, true);
    doc.removeEventListener('mousedown', down, true);
    doc.removeEventListener('pointerup', up, true);
    doc.removeEventListener('mouseup', up, true);
    doc.removeEventListener('click', click, true);
    doc.removeEventListener('pointercancel', reset, true);
    doc.removeEventListener('contextmenu', context, true);
  };
}
