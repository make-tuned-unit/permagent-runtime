import React, { lazy, Suspense } from 'react'
import ReactDOM from 'react-dom/client'
import './index.css'

const viewParam = new URLSearchParams(window.location.search).get('view');
// Select the loader before starting the import. Otherwise the production
// bundler can merge branches under the main window's JS and CSS preload list.
function windowRoot() {
  if (viewParam === 'chat') return lazy(() => import('./ChatApp'));
  if (viewParam === 'pane') return lazy(() => import('./PaneWindowApp'));
  if (viewParam === 'float') return lazy(() => import('./FloatWidgetApp'));
  // Developer-only harness views: never reachable in a shipped build.
  if (import.meta.env.DEV && viewParam === 'cyborg-test') return lazy(() => import('./CyborgTest'));
  if (import.meta.env.DEV && viewParam === 'stargate-test') return lazy(() => import('./StargateTest'));
  return lazy(() => import('./App'));
}
const Root = windowRoot();

// Unlike the daemon connection screen, this lives outside the lazy module
// graph. The browser may still have the old entry file during an update.
const launch = document.getElementById('pa-launch');

function WindowReady() {
  React.useLayoutEffect(() => {
    if (launch) {
      launch.dataset.state = 'ready';
      launch.hidden = true;
    }
  }, []);
  return null;
}

class WindowBoundary extends React.Component<React.PropsWithChildren, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch() {
    if (!launch) return;
    launch.dataset.state = 'failed';
    launch.querySelector('span')!.textContent = 'Permagent couldn’t open this window.';
    launch.querySelector('button')!.hidden = false;
    launch.hidden = false;
  }

  render() {
    return this.state.failed ? null : this.props.children;
  }
}

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <WindowBoundary>
      <Suspense fallback={null}>
        <Root />
        <WindowReady />
      </Suspense>
    </WindowBoundary>
  </React.StrictMode>,
)
