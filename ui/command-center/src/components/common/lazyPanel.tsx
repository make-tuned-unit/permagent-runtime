import { lazy, useEffect, useState, type ComponentType } from 'react';

export class PanelLoadError extends Error {}

// React.lazy remembers rejected promises. Remounting the same panel cannot
// recover an asset that was replaced by a newer deployment.
export function lazyPanel<T extends ComponentType<any>>(load: () => Promise<{ default: T }>) {
  return lazy(async () => {
    try {
      return await load();
    } catch {
      throw new PanelLoadError('The panel module could not be loaded.');
    }
  });
}

export function PanelLoading({ name }: { name: string }) {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    const timer = window.setTimeout(() => setSlow(true), 10000);
    return () => window.clearTimeout(timer);
  }, []);
  return (
    <div className="flex h-full flex-col items-center justify-center gap-3 text-sm" role="status">
      <span>Loading {name}…</span>
      {slow && <button className="underline" onClick={() => window.location.reload()}>Reload window</button>}
    </div>
  );
}
