import { font, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import type { HarnessLaunchRoute } from './harnessRoute';

/** Shared by the Build launcher and Settings. Prices apply to the actual
 * coordinator and saved role mappings. A future worker assignment can differ. */
export function HarnessRouteDetails({ route, launcher = false }: { route: HarnessLaunchRoute; launcher?: boolean }) {
  const { colors } = useTheme();
  return (
    <details style={{ marginTop: space.sm, fontFamily: font.body, fontSize: textSize.micro,
      color: colors.textMuted, lineHeight: 1.5, overflowWrap: 'anywhere' }}>
      <summary style={{ color: colors.accentText, cursor: 'pointer' }}>
        {launcher ? 'Routing details' : route.price} · {route.workers.length || 'No'} worker {route.workers.length === 1 ? 'override' : 'overrides'}
      </summary>
      {route.differsFromChosen && route.requested && (
        <div>Requested <span style={{ fontFamily: font.mono }}>{route.requested}</span></div>
      )}
      {route.declinedFallback && <div>Provider switch blocked · {route.declinedFallback}</div>}
      {launcher && route.notice && <div>{route.notice}</div>}
      {route.workers.map(line => <div key={line} style={{ fontFamily: font.mono, color: colors.text }}>{line}</div>)}
      <div>Unassigned roles may be routed automatically when work is delegated.</div>
      <div>Rates are in USD per million tokens. Actual spend depends on usage and billing terms.</div>
    </details>
  );
}
