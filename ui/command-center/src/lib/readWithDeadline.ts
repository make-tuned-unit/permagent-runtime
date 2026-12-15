/** Bound a read even when a provider ignores AbortSignal. Late settlements
 * cannot change the result; callers still guard against newer requests. */
export async function readWithDeadline<T>(
  read: (signal: AbortSignal) => Promise<T>, ms = 20_000, parent?: AbortSignal,
): Promise<T> {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const cancel = () => controller.abort(parent?.reason);
  if (parent?.aborted) throw parent.reason;
  parent?.addEventListener('abort', cancel, { once: true });
  try {
    return await Promise.race([
      Promise.resolve().then(() => {
        controller.signal.throwIfAborted();
        return read(controller.signal);
      }),
      new Promise<never>((_, reject) => {
        controller.signal.addEventListener('abort', () => reject(controller.signal.reason), { once: true });
        timer = setTimeout(() => controller.abort(new Error('The request timed out. Please try again.')), ms);
      }),
    ]);
  } finally {
    clearTimeout(timer);
    parent?.removeEventListener('abort', cancel);
  }
}
