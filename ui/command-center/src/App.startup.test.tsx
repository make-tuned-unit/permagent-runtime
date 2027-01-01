/** @vitest-environment jsdom */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  getStartupConfig: vi.fn(),
  loadWorkspaces: vi.fn(),
  loadSkills: vi.fn(),
  setActivePanel: vi.fn(),
}));

vi.mock('./lib/api', () => ({
  api: {
    getStartupConfig: mocks.getStartupConfig,
    provisionDictationModel: vi.fn(),
  },
  fileToBase64: vi.fn(),
}));
vi.mock('./lib/store', () => ({
  navigateToTool: vi.fn(),
  useCommandCenter: (selector: (state: Record<string, unknown>) => unknown) => selector({
    activePanel: 'chat',
    activeWorkspaceId: null,
    workspaces: [],
    workspacesLoaded: true,
    workspacesError: false,
    loadWorkspaces: mocks.loadWorkspaces,
    loadSkills: mocks.loadSkills,
    setActivePanel: mocks.setActivePanel,
  }),
}));
// The real themed palette, not a stub: this mock only exists to pin the
// gradient and density, and every surface that renders during startup —
// BootScreen most of all — reads real colour fields off it. A hand-written
// subset silently breaks whenever a component reaches for one more token,
// which is exactly how this test started failing when the splash became
// BootScreen.
vi.mock('./styles/useTheme', async () => {
  const { getThemedColors } = await import('./styles/tokens');
  return {
    useTheme: () => ({
      colors: getThemedColors(),
      gradient: { shell: '#10141f', sidebar: '#0b1020' },
      density: 'comfortable',
      theme: 'silver',
      themePref: 'system',
      reduceMotion: true,
    }),
  };
});
vi.mock('./components/splash/Splash', () => ({
  Splash: ({ onDone }: { onDone: () => void }) => <button data-testid="splash" onClick={onDone}>Start</button>,
}));
vi.mock('./components/wizard/WizardShell', () => ({ WizardShell: () => <div data-testid="wizard">Wizard</div> }));
vi.mock('./components/common/StateBlock', () => ({
  StateBlock: ({ title, detail, onRetry }: { title: string; detail?: string; onRetry?: () => void }) => (
    <div data-testid="state-block">
      <div>{title}</div>
      <div>{detail}</div>
      {onRetry && <button onClick={onRetry}>Try again</button>}
    </div>
  ),
}));
vi.mock('./components/sidebar/Sidebar', () => ({ Sidebar: () => null }));
vi.mock('./components/settings/SettingsView', () => ({ SettingsView: () => null }));
vi.mock('./components/skills/SkillsPanel', () => ({ SkillsPanel: () => null }));
vi.mock('./components/workspaces/WorkspaceRenderer', () => ({ WorkspaceRenderer: () => null }));
vi.mock('./components/workspaces/WorkspaceSaveErrorChip', () => ({ WorkspaceSaveErrorChip: () => null }));
vi.mock('./components/chat/ChatLauncher', () => ({ ChatLauncher: () => null }));
vi.mock('./components/chat/ChatDock', () => ({ ChatDock: () => null }));
vi.mock('./components/voice/VoiceHost', () => ({ VoiceHost: () => null }));
vi.mock('./components/voice/FloatHenryHost', () => ({ FloatHenryHost: () => null }));
vi.mock('./components/voice/VoiceConfirmCard', () => ({ VoiceConfirmCard: () => null }));
vi.mock('./components/goals/GoalDetailModal', () => ({ GoalDetailModalHost: () => null }));
vi.mock('./components/projects/PersonDetailModal', () => ({ PersonDetailModalHost: () => null }));
vi.mock('./components/chat/DropZone', () => ({ DropZone: ({ children }: { children: unknown }) => children }));
vi.mock('./components/notifications/NotificationHost', () => ({ NotificationHost: () => null }));
vi.mock('./components/version/VersionSkewBanner', () => ({ VersionSkewBanner: () => null }));
vi.mock('./hooks/useAppNavigate', () => ({ useAppNavigate: () => undefined }));
vi.mock('./hooks/useVersionSkew', () => ({ useVersionSkew: () => ({}) }));
vi.mock('./lib/repaintOnRegain', () => ({ onRepaintRegain: () => () => {}, forceCompositorRepaint: () => {} }));
vi.mock('./lib/openOnLaunch', () => ({ getOpenOnLaunch: () => 'default', applyOpenOnLaunch: vi.fn() }));
vi.mock('./lib/chatWindow', () => ({ createChatWindow: vi.fn() }));

import App, { classifyStartupConfig } from './App';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  // The boot deadline counts from the page's own origin. A reused test worker's
  // origin can be minutes old in a full serial run, so start each test fresh.
  Object.defineProperty(performance, 'timeOrigin', { value: Date.now(), configurable: true });
  mocks.getStartupConfig.mockReset();
  mocks.loadWorkspaces.mockReset();
  mocks.loadSkills.mockReset();
  mocks.setActivePanel.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

async function enterLoading() {
  act(() => root.render(<App />));
  // Connection starts on first render, without a mandatory logo delay.
  await act(async () => { await Promise.resolve(); });
}

describe('startup config contract', () => {
  it('keeps connection and auth failures out of onboarding', async () => {
    vi.useFakeTimers();
    mocks.getStartupConfig.mockRejectedValue(new Error('daemon unavailable'));
    await enterLoading();
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(container.textContent).toContain("Couldn't reach Permagent's background service");
    expect(container.querySelector('[data-testid="wizard"]')).toBeNull();
  });

  it('says an unpaired browser is unpaired', async () => {
    const { setDaemonTokenError, resetDaemonTokenError } = await import('./lib/daemonAuth');
    setDaemonTokenError('This browser is not paired with the daemon. Pair this device from Settings → Devices.');
    mocks.getStartupConfig.mockRejectedValue(Object.assign(new Error('unpaired'), { status: 401 }));
    await enterLoading();
    // The boot screen itself says so now (one connect loop, QA Q1/Q24 copy).
    const text = container.textContent ?? '';
    expect(text).toContain("This browser isn't paired");
    expect(text).toContain('Settings → Devices');
    expect(text).not.toContain('not a first-run state');
    resetDaemonTokenError();
  });

  it('owns one connect loop: a slow first answer is asked for once', async () => {
    mocks.getStartupConfig.mockReturnValue(new Promise(() => { /* never resolves */ }));
    await enterLoading();
    await act(async () => { await Promise.resolve(); });
    expect(mocks.getStartupConfig).toHaveBeenCalledTimes(1);
  });

  it('keeps malformed config distinct from first-run config', async () => {
    expect(classifyStartupConfig({ config: null })).toBe('malformed');
    expect(classifyStartupConfig({ config: { wizard_complete: 'false' } })).toBe('malformed');
    expect(classifyStartupConfig({ config: {} })).toBe('wizard');
    expect(classifyStartupConfig({ config: { wizard_complete: false } })).toBe('wizard');
    expect(classifyStartupConfig({ config: { wizard_complete: true } })).toBe('app');
  });

  it('shows the invalid-config recovery state instead of onboarding', async () => {
    mocks.getStartupConfig.mockResolvedValue({ config: null });
    await enterLoading();
    expect(container.querySelector('[data-testid="state-block"]')?.textContent).toContain('invalid configuration');
    expect(container.querySelector('[data-testid="wizard"]')).toBeNull();
  });

  it('enters onboarding only for a valid first-run response', async () => {
    mocks.getStartupConfig.mockResolvedValue({ config: { wizard_complete: false } });
    await enterLoading();
    expect(container.querySelector('[data-testid="wizard"]')).not.toBeNull();
  });

  it('enters the app for a completed response and retries successfully', async () => {
    mocks.getStartupConfig
      .mockRejectedValueOnce(new Error('daemon still starting'))
      .mockResolvedValueOnce({ config: { wizard_complete: true } });
    vi.useFakeTimers();
    await enterLoading();
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(container.querySelector('[data-testid="wizard"]')).toBeNull();
    expect(mocks.loadWorkspaces).toHaveBeenCalled();
    expect(mocks.loadSkills).toHaveBeenCalled();
  });
});
