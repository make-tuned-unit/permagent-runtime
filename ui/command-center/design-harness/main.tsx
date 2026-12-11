/**
 * Meetings design harness entry. Renders ONE static mockup per URL:
 *   /design-harness/index.html?state=live&theme=silver
 * With no `state`, an index of every mockup in both themes.
 *
 * The app's real stylesheet and tokens are loaded, and the real primitives
 * (Button, IconButton, Chip, Field) are mounted. Nothing here talks to a
 * service: every figure and name on screen is invented example content.
 */
import ReactDOM from 'react-dom/client';
import '../src/index.css';
import { font, space, textSize } from '../src/styles/tokens';
import { useTheme } from '../src/styles/useTheme';
import { SCREENS as STATIC } from './screens';
import { BUILT } from './built';
import { REAL } from './real';
import { BUILT_U3 } from './built-u3';
import { BUILT_C2B } from './built-c2b';
import { BUILT_D1 } from './built-d1';
import { BUILT_RAIL } from './built-rail';
import { BUILT_AGENT_HEALTH } from './built-agent-health';

const SCREENS = { ...STATIC, ...BUILT, ...REAL, ...BUILT_U3, ...BUILT_C2B, ...BUILT_D1, ...BUILT_RAIL, ...BUILT_AGENT_HEALTH };

function Index() {
  const { colors } = useTheme();
  return (
    <div style={{ padding: space.huge, fontFamily: font.body, color: colors.text, background: colors.bg, minHeight: '100vh' }}>
      <div style={{ fontSize: textSize.title, fontWeight: 700, marginBottom: space.xl }}>Meetings design harness</div>
      <div style={{ fontSize: textSize.body, color: colors.textMuted, marginBottom: space.huge }}>
        Static mockups for docs/design/MEETINGS_EXPERIENCE_DESIGN_2026-11-18.md. Example content only.
      </div>
      <ul style={{ display: 'grid', gap: space.md, padding: 0, margin: 0, listStyle: 'none' }}>
        {Object.entries(SCREENS).map(([id, s]) => (
          <li key={id} style={{ display: 'flex', gap: space.xxl, fontSize: textSize.body }}>
            <span style={{ width: 240 }}>{s.name}</span>
            <a style={{ color: colors.accentText }} href={`?state=${id}&theme=dark`}>dark</a>
            <a style={{ color: colors.accentText }} href={`?state=${id}&theme=silver`}>light</a>
            <a style={{ color: colors.accentText }} href={`?state=${id}&theme=dark&rt=1`}>dark, reduce transparency</a>
          </li>
        ))}
      </ul>
    </div>
  );
}

function Harness() {
  const id = new URLSearchParams(window.location.search).get('state');
  const screen = id ? SCREENS[id] : undefined;
  if (!screen) return <Index />;
  const Screen = screen.render;
  return <Screen />;
}

ReactDOM.createRoot(document.getElementById('root')!).render(<Harness />);
