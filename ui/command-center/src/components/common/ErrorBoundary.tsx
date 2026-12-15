// Limit a render failure to the affected view and preserve surrounding work.
import { PanelLoadError } from './lazyPanel';
import { Component, type CSSProperties, type ErrorInfo, type ReactNode } from 'react';
import { control, getThemedColors, space, textSize, font } from '../../styles/tokens';

interface Props {
  /** Human label for what failed, e.g. "the World View". */
  surface?: string;
  children: ReactNode;
  wrapError?: (content: ReactNode) => ReactNode;
}

interface State {
  error: Error | null;
}

export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    // The only trace we get — the daemon has no client error sink yet (#327).
    console.error(`[error-boundary${this.props.surface ? ` ${this.props.surface}` : ''}]`, error, info.componentStack);
  }

  private reset = () => this.setState({ error: null });

  render() {
    if (!this.state.error) return this.props.children;
    const missing = this.state.error instanceof PanelLoadError;
    const what = this.props.surface ?? 'this view';
    const colors = getThemedColors();
    const content = (
      <div role="alert" style={{
        height: '100%', minHeight: 160, overflowY: 'auto', display: 'flex',
        flexDirection: 'column', alignItems: 'center', justifyContent: 'safe center',
        gap: space.md, padding: space.lg, textAlign: 'center',
        fontFamily: font.body, fontSize: textSize.body, color: colors.text,
      }}>
        <strong>{missing ? `Couldn’t load ${what}` : `Couldn’t display ${what}`}</strong>
        {missing && <div style={{ fontSize: textSize.small, color: colors.textMuted, maxWidth: 360 }}>
          Save your work in other panels before reloading this window.
        </div>}
        {/* Keep recovery independent of the notification store and its API client. */}
        <button type="button" className="pa-btn" onClick={missing ? () => window.location.reload() : this.reset}
          style={{
            height: control.regular.height, fontSize: textSize.small,
            '--pa-btn-pad': `0 ${control.regular.padX}px`,
            '--pa-btn-radius': `${control.regular.radius}px`,
            '--pa-btn-border': colors.borderHi,
            '--pa-btn-bg-hover': colors.fillHover,
          } as CSSProperties}>
          {missing ? 'Reload window' : 'Try again'}
        </button>
      </div>
    );
    return this.props.wrapError ? this.props.wrapError(content) : content;
  }
}
