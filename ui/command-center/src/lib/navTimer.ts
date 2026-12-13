/** One pending deferred navigation; End (deactivate) cancels it. */
export function createNavTimer() {
  let id: number | null = null;
  return {
    schedule(fn: () => void, ms: number) {
      if (id !== null) window.clearTimeout(id);
      id = window.setTimeout(() => { id = null; fn(); }, ms);
    },
    cancel() { if (id !== null) { window.clearTimeout(id); id = null; } },
  };
}
