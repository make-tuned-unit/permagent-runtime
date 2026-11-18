/**
 * Expand — content that opens by animating its height (rule 5: no pixel
 * heights; the grid 0fr -> 1fr form survives any copy length). Children mount
 * the first time it opens (so a transcript is fetched only when asked for) and
 * stay mounted, hidden from assistive tech while closed.
 */
import { useEffect, useState, type ReactNode } from 'react';
import './meetings.css';

export function Expand({ open, id, children }: { open: boolean; id?: string; children: ReactNode }) {
  const [everOpened, setEverOpened] = useState(open);
  useEffect(() => { if (open) setEverOpened(true); }, [open]);
  return (
    <div id={id} className="ms-expand" data-open={open ? 'true' : 'false'} aria-hidden={!open} {...(!open ? { inert: '' as unknown as boolean } : {})}>
      <div className="ms-expand-inner">{everOpened ? children : null}</div>
    </div>
  );
}
