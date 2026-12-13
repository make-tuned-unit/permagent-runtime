/**
 * SurfaceSignal: the decorative layer of a live container. A clipped,
 * pointer-transparent, aria-hidden box holding the pre-painted pieces the
 * motion layer moves or fades (styles/surfaceMotion.css). It is NOT a glass
 * surface and holds no text: the container's own words stay the authoritative
 * explanation. The container must be `position: relative`.
 */
import '../../styles/surfaceMotion.css';

/** `radius` is the container's corner (CSS length), for a signal layer that is not a direct child of the rounded box. */
export function SurfaceSignal({ radius }: { radius?: string }) {
  return (
    <span className="pa-signal" aria-hidden="true" style={radius ? { borderRadius: radius } : undefined}>
      <span className="pa-signal__strip" />
      <span className="pa-signal__edge" />
    </span>
  );
}
