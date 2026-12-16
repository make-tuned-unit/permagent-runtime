import { Button } from '../common/Button';
import { font, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useCommandCenter } from '../../lib/store';
import type { ChatSetupState } from './chatSetupState';

/** Deterministic route to the existing hosted and local model setup controls. */
export async function openChatModelSetup() {
  // The detached Chat webview has its own store and no Settings surface.
  // Reuse the main window's cross-window navigation seam, then surface it.
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window &&
      new URLSearchParams(window.location.search).get('view') === 'chat') {
    const { emit } = await import('@tauri-apps/api/event');
    await emit('app_navigate', { tool_type: 'settings', panel_type: 'overlay', section: 'models' });
    try {
      const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
      const main = await WebviewWindow.getByLabel('main');
      if (main) { await main.show(); await main.setFocus(); }
    } catch { /* navigation was delivered even if focus is unavailable */ }
    return;
  }
  const store = useCommandCenter.getState();
  store.setPendingSettingsSection('models');
  store.setActivePanel('settings');
}

export function ChatSetupCard({ state, onRetry }: { state: Exclude<ChatSetupState, null>; onRetry: () => void }) {
  const { colors } = useTheme();
  const checking = state === 'checking';
  const unavailable = state === 'unavailable';
  const title = checking ? 'Checking model setup…' : unavailable ? 'Couldn’t check the chat model' : 'Choose a chat model';
  const description = unavailable
    ? 'Try again or check your connection in Settings.'
    : 'Use a model on this Mac or connect a provider in Settings.';

  return <div className="flex min-h-0 flex-1 flex-col overflow-y-auto p-4">
    <section
      aria-label="Chat model setup"
      data-testid="chat-setup-card"
      data-state={state}
      style={{ margin: 'auto', width: '100%', maxWidth: 360, padding: space.md, fontFamily: font.body }}
    >
      <h2 role={checking ? 'status' : undefined} style={{ margin: 0, color: colors.text,
        fontFamily: font.display, fontSize: textSize.title, fontWeight: 600, lineHeight: 1.3 }}>{title}</h2>
      {!checking && <p style={{ margin: `${space.sm}px 0 0`, color: colors.textMuted,
        fontSize: textSize.small, lineHeight: 1.5 }}>{description}</p>}
      <div className="flex flex-wrap items-center" style={{ gap: space.md, marginTop: space.xl }}>
        {unavailable && <Button type="button" colors={colors} variant="primary" size="regular" onClick={onRetry}>Retry check</Button>}
        <Button type="button" colors={colors} variant={unavailable || checking ? 'ghost' : 'primary'}
          size="regular" flashSuccess={false} onClick={openChatModelSetup}>Open model setup</Button>
      </div>
    </section>
  </div>;
}
