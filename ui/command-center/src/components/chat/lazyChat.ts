import { lazyPanel } from '../common/lazyPanel';

// Share one module between the dock and a chat workspace. Pointer or
// keyboard intent can fetch it early without opening a chat or a session.
const load = async () => ({ default: (await import('./ChatView')).ChatView });
export const LazyChatView = lazyPanel(load);

let preparing: ReturnType<typeof load> | undefined;
export function prepareChat() {
  if (preparing) return;
  preparing = load();
  void preparing.catch(() => { preparing = undefined; });
}
